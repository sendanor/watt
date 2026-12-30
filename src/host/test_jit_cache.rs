//! Linux-only experiment for host-owned ephemeral test compilation artifacts.
//! This is not a cache configuration interface for ordinary WATT binaries.
use anyhow::{ensure, Context, Result};
use std::ffi::OsString;
use std::fs::{self, File};
use std::io::{Read, Seek};
use std::os::fd::AsRawFd;
use std::os::unix::fs::MetadataExt;
use std::path::{Path, PathBuf};
use wasmtime::Config;

type Identity = (u64, u64);

fn private_directory(path: &Path, uid: u32) -> Result<Identity> {
    let metadata = fs::symlink_metadata(path)?;
    ensure!(
        path.is_absolute()
            && path.canonicalize()? == path
            && metadata.is_dir()
            && metadata.uid() == uid
            && metadata.mode() & 0o777 == 0o700,
        "test JIT cache directory must be canonical, private and host-owned"
    );
    Ok((metadata.dev(), metadata.ino()))
}

fn maps_only_host_uid(mapping: &str, uid: u32) -> bool {
    let ids = mapping
        .split_whitespace()
        .map(str::parse::<u32>)
        .collect::<std::result::Result<Vec<_>, _>>();
    matches!(ids.as_deref(), Ok([inside, outside, 1]) if *inside == uid && (*outside == 0 || *outside == uid))
}

fn namespace_overflow_owner(uid: u32) -> Option<u32> {
    // A one-id user namespace maps only our active uid to outer root
    // or to the same outer uid, and displays other ancestor owners as
    // the kernel overflow uid. No other identity exists inside that
    // namespace. Never infer this from an owner value alone, or
    // recognize overflow on an ordinary host.
    overflow_owner(
        uid,
        Path::new("/proc/self/uid_map"),
        Path::new("/proc/sys/kernel/overflowuid"),
    )
}

fn overflow_owner(uid: u32, mapping: &Path, overflow: &Path) -> Option<u32> {
    let mapping = fs::read_to_string(mapping).ok()?;
    if !maps_only_host_uid(&mapping, uid) {
        return None;
    }
    let raw = fs::read_to_string(overflow).ok()?;
    let owner = raw.trim().parse::<u32>().ok()?;
    (owner != 0 && owner != uid).then_some(owner)
}

fn trusted_owner(owner: u32, uid: u32, overflow: Option<u32>) -> bool {
    owner == 0 || owner == uid || overflow == Some(owner)
}

fn under_anchor(path: &Path, anchor: &Path) -> bool {
    path != anchor && path.starts_with(anchor)
}

fn above_anchor(parent: &Path, anchor: &Path) -> bool {
    parent != anchor && anchor.starts_with(parent)
}

fn private_home(uid: u32, home: Option<OsString>) -> Result<PathBuf> {
    // This is the host process environment, not WATTLE guest variables.
    // The value alone grants nothing: verify its canonical absolute
    // path, actual owner and exact private permissions.
    let home = home.context("missing private test JIT host home")?;
    let home = PathBuf::from(home);
    private_directory(&home, uid)?;
    Ok(home)
}

// Every path component must be controlled by the process user or root.
// A single-uid root/identity-mapped sandbox may display outer-host ancestor owners
// as its overflow uid; only the trusted outside host controls these.
// A writable sticky parent cannot permit another mapped user to rename
// our owned children. The cache and its control files still require the
// exact active uid, never overflow. A hostile same-uid process or outside
// host is outside the experiment; guests receive no host path grant.
fn trusted_ancestors(path: &Path, uid: u32) -> Result<()> {
    let overflow = namespace_overflow_owner(uid);
    let home = overflow.and_then(|_| std::env::var_os("HOME"));
    check_ancestors(path, uid, overflow, home)
}

fn check_ancestors(
    path: &Path,
    uid: u32,
    overflow: Option<u32>,
    home: Option<OsString>,
) -> Result<()> {
    let anchor = if overflow.is_some() {
        let home = private_home(uid, home)?;
        ensure!(
            under_anchor(path, &home),
            "test JIT cache must be under the private host home in a mapped namespace"
        );
        Some(home)
    } else {
        None
    };
    for parent in path.ancestors().skip(1) {
        let metadata = fs::symlink_metadata(parent)?;
        let ancestor_overflow = overflow.filter(|_| {
            anchor
                .as_ref()
                .is_some_and(|home| above_anchor(parent, home))
        });
        ensure!(
            metadata.is_dir() && trusted_owner(metadata.uid(), uid, ancestor_overflow),
            "test JIT cache parent has an untrusted owner"
        );
        ensure!(
            metadata.mode() & 0o022 == 0 || metadata.mode() & 0o1000 != 0,
            "test JIT cache parent is writable without sticky protection"
        );
    }
    Ok(())
}

fn private_file(path: &Path, uid: u32, expected: &[u8]) -> Result<File> {
    let metadata = fs::symlink_metadata(path)?;
    ensure!(
        metadata.is_file()
            && metadata.uid() == uid
            && metadata.mode() & 0o777 == 0o600
            && metadata.nlink() == 1
            && metadata.len() == expected.len() as u64,
        "invalid private test JIT cache control file"
    );
    open_control(path, &metadata, expected)
}

fn open_control(path: &Path, metadata: &fs::Metadata, expected: &[u8]) -> Result<File> {
    let (file, opened) =
        File::open(path).and_then(|file| file.metadata().map(|opened| (file, opened)))?;
    ensure!(
        opened.dev() == metadata.dev() && opened.ino() == metadata.ino(),
        "test JIT cache control file changed while opening"
    );
    read_control(file, expected)
}

fn read_control(mut file: File, expected: &[u8]) -> Result<File> {
    let mut actual = Vec::new();
    file.by_ref()
        .take(expected.len() as u64 + 1)
        .read_to_end(&mut actual)?;
    ensure!(
        actual == expected,
        "test JIT cache control file does not match this run"
    );
    file.rewind()?;
    Ok(file)
}

fn cache_toml(modules: &Path) -> Result<String> {
    let path = modules.to_str().context("non-UTF-8 test JIT cache path")?;
    serde_json::to_string(path)
        .map(|quoted| format!("[cache]\ndirectory = {quoted}\n"))
        .map_err(Into::into)
}

fn configuration(root: &Path, token: &str, uid: u32) -> Result<(File, Identity, Identity)> {
    ensure!(
        token.len() == 64
            && token
                .bytes()
                .all(|b| b.is_ascii_digit() || (b'a'..=b'f').contains(&b)),
        "missing or invalid test JIT run token"
    );
    let root_identity = private_directory(root, uid)?;
    trusted_ancestors(root, uid)?;
    let modules = root.join("modules");
    let modules_identity = private_directory(&modules, uid)?;
    let marker = format!("watt-test-jit-v1\n{token}\n");
    private_file(&root.join("owner"), uid, marker.as_bytes())?;
    // Accept only this run's module directory, not arbitrary Wasmtime
    // configuration (including its default or a different existing cache).
    let expected = cache_toml(&modules)?;
    let config = root.join("config.toml");
    let file = private_file(&config, uid, expected.as_bytes())?;
    verify_directories(
        root,
        uid,
        (root_identity, modules_identity),
        "test JIT cache directory changed while validating",
    )
    .map(|()| (file, root_identity, modules_identity))
}

fn verify_directories(
    root: &Path,
    uid: u32,
    expected: (Identity, Identity),
    message: &'static str,
) -> Result<()> {
    ensure!(
        private_directory(root, uid)? == expected.0
            && private_directory(&root.join("modules"), uid)? == expected.1,
        message
    );
    Ok(())
}

pub(super) fn configure(config: &mut Config) -> Result<()> {
    let root = std::env::var_os("WATT_TEST_JIT_CACHE_DIR");
    let token = std::env::var("WATT_TEST_JIT_CACHE_TOKEN");
    // Process metadata identifies the active host user without an unsafe
    // libc call or an external command in every invocation.
    configure_run(config, root, token, fs::metadata("/proc/self"))
}

fn configure_run(
    config: &mut Config,
    root: Option<OsString>,
    token: std::result::Result<String, std::env::VarError>,
    process: std::io::Result<fs::Metadata>,
) -> Result<()> {
    let root = root.context("missing test JIT cache")?;
    let token = token.context("missing test JIT run token")?;
    let uid = process?.uid();
    let root = Path::new(&root);
    let (file, root_identity, modules_identity) = configuration(root, &token, uid)?;
    attach_cache(config, root, uid, &file, (root_identity, modules_identity))
}

fn attach_cache(
    config: &mut Config,
    root: &Path,
    uid: u32,
    file: &File,
    expected: (Identity, Identity),
) -> Result<()> {
    // Pass the already-verified file descriptor, not a path that would
    // allow a second, unchecked lookup of the control file.
    let path = format!("/proc/self/fd/{}", file.as_raw_fd());
    // Wasmtime 48 enables caching only when a Cache is attached. Its
    // configuration accepts a directory, without the older enabled key.
    let cache = wasmtime::Cache::from_file(Some(Path::new(&path)))?;
    let modules = root.join("modules");
    // Wasmtime canonicalizes its directory then loads from that path. An
    // FD would not anchor its later lookup, but reject any observed path
    // replacement while loading the verified configuration.
    let changed = "test JIT cache directory changed while loading";
    ensure!(cache.directory() == &modules, changed);
    verify_directories(root, uid, expected, changed).map(|()| {
        config.cache(Some(cache));
    })
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::os::unix::ffi::OsStringExt;
    use std::os::unix::fs::PermissionsExt;

    #[test]
    fn only_a_single_root_or_identity_uid_mapping_allows_unmapped_ancestors() {
        assert!(maps_only_host_uid("1000 0 1\n", 1000));
        assert!(!maps_only_host_uid("0 0 4294967295\n", 0));
        assert!(maps_only_host_uid("1000 1000 1", 1000));
        assert!(!maps_only_host_uid("1000 1001 1", 1000));
        assert!(!maps_only_host_uid("1000 1000 2", 1000));
        assert!(!maps_only_host_uid("1000 0 1\n1001 1001 1", 1000));
        assert!(!maps_only_host_uid("1000 0 1 trailing", 1000));
        assert!(!maps_only_host_uid("1001 0 1", 1000));
        assert!(!trusted_owner(65534, 1000, None));
        assert!(trusted_owner(65534, 1000, Some(65534)));
        assert!(!trusted_owner(42, 1000, Some(65534)));
        let anchor = Path::new("/home/agent");
        assert!(under_anchor(Path::new("/home/agent/private/cache"), anchor));
        assert!(!under_anchor(Path::new("/home/agent"), anchor));
        assert!(!under_anchor(Path::new("/tmp/cache"), anchor));
        assert!(!under_anchor(Path::new("/home/agent-other/cache"), anchor));
        assert!(above_anchor(Path::new("/home"), anchor));
        assert!(!above_anchor(anchor, anchor));
        assert!(!above_anchor(Path::new("/home/agent/private"), anchor));
        assert!(!above_anchor(Path::new("/tmp"), anchor));
    }

    fn fixture_parent(uid: u32) -> PathBuf {
        if namespace_overflow_owner(uid).is_some() {
            let home = private_home(uid, std::env::var_os("HOME")).expect("private mapped HOME");
            let outside = std::env::temp_dir()
                .canonicalize()
                .expect("resolve test parent")
                .join("outside-home");
            if !under_anchor(&outside, &home) {
                assert!(trusted_ancestors(&outside, uid).is_err());
            }
            home
        } else {
            std::env::temp_dir()
                .canonicalize()
                .expect("resolve test parent")
        }
    }

    fn write_private(path: &Path, bytes: &[u8]) {
        fs::write(path, bytes).expect("write private control");
        fs::set_permissions(path, fs::Permissions::from_mode(0o600))
            .expect("set control permissions");
    }

    fn check_namespace_files(root: &Path, uid: u32) {
        let missing = root.join("absent");
        let mapping = root.join("uid_map");
        let overflow = root.join("overflowuid");
        assert_eq!(overflow_owner(uid, &mapping, &overflow), None);
        write_private(&mapping, format!("{uid} 0 1\n").as_bytes());
        assert_eq!(overflow_owner(uid, &mapping, &overflow), None);
        write_private(&overflow, b"invalid");
        assert_eq!(overflow_owner(uid, &mapping, &overflow), None);
        write_private(&overflow, b"0");
        assert_eq!(overflow_owner(uid, &mapping, &overflow), None);
        let unmapped = uid.wrapping_add(1).max(1);
        write_private(&overflow, unmapped.to_string().as_bytes());
        assert_eq!(overflow_owner(uid, &mapping, &overflow), Some(unmapped));
        let bad_home = Some(missing.clone().into_os_string());
        assert!(check_ancestors(root, uid, Some(unmapped), None).is_err());
        assert!(check_ancestors(root, uid, Some(unmapped), bad_home).is_err());
        assert!(trusted_ancestors(&missing.join("child"), uid).is_err());
        let dangling = root.join("dangling");
        std::os::unix::fs::symlink(&missing, &dangling).expect("create dangling link");
        assert!(private_directory(&dangling, uid).is_err());
    }

    fn check_incomplete_requests(root: &Path, token: &str) {
        let missing = root.join("absent");
        let mut engine = Config::new();
        let dir = || Some(root.as_os_str().to_owned());
        let host = || fs::metadata("/proc/self");
        assert_eq!(
            configure_run(&mut engine, None, Ok(token.to_owned()), host())
                .unwrap_err()
                .to_string(),
            "missing test JIT cache"
        );
        assert_eq!(
            configure_run(
                &mut engine,
                dir(),
                Err(std::env::VarError::NotPresent),
                host()
            )
            .unwrap_err()
            .to_string(),
            "missing test JIT run token"
        );
        assert!(configure_run(
            &mut engine,
            dir(),
            Ok(token.to_owned()),
            fs::metadata(&missing)
        )
        .is_err());
        assert!(configure_run(&mut engine, dir(), Ok(token.to_owned()), host()).is_err());
    }

    fn check_control_failures(
        root: &Path,
        owner: &Path,
        config: &Path,
        pinned: (Identity, Identity),
        uid: u32,
    ) {
        let missing = root.join("absent");
        let mut engine = Config::new();
        let owner_meta = fs::symlink_metadata(owner).expect("inspect marker");
        assert!(open_control(&missing, &owner_meta, b"").is_err());
        assert_eq!(
            open_control(config, &owner_meta, b"")
                .unwrap_err()
                .to_string(),
            "test JIT cache control file changed while opening"
        );
        // Reading a directory fails. A closed stream reads EOF but cannot rewind.
        let directory = File::open(root).expect("open directory");
        assert!(read_control(directory, b"").is_err());
        let (reader, writer) =
            std::os::unix::net::UnixStream::pair().expect("create nonseekable stream");
        drop(writer);
        let stream = File::from(std::os::fd::OwnedFd::from(reader));
        assert!(read_control(stream, b"").is_err());
        let invalid = File::open(owner).expect("open non-TOML marker");
        assert!(attach_cache(&mut engine, root, uid, &invalid, pinned).is_err());
        assert!(verify_directories(&missing, uid, pinned, "missing root").is_err());

        // A verified descriptor from another private run must not attach,
        // even when both sets of pinned directories are still intact.
        let other = root.join("other-run");
        let modules = other.join("modules");
        for dir in [&other, &modules] {
            fs::create_dir(dir).expect("create alternate cache directory");
            fs::set_permissions(dir, fs::Permissions::from_mode(0o700))
                .expect("protect alternate cache directory");
        }
        let token = "b".repeat(64);
        write_private(
            &other.join("owner"),
            format!("watt-test-jit-v1\n{token}\n").as_bytes(),
        );
        write_private(
            &other.join("config.toml"),
            cache_toml(&modules)
                .expect("encode alternate directory")
                .as_bytes(),
        );
        let (file, _, _) = configuration(&other, &token, uid).expect("verify alternate run");
        verify_directories(root, uid, pinned, "expected run changed").expect("intact original run");
        let error = attach_cache(&mut engine, root, uid, &file, pinned).unwrap_err();
        assert_eq!(
            error.to_string(),
            "test JIT cache directory changed while loading"
        );
    }

    #[test]
    fn only_a_private_exact_run_configuration_is_accepted() {
        // The helper uses a newly reserved directory even if a stale
        // directory has the same process ID.
        let uid = fs::metadata("/proc/self")
            .expect("read test process owner")
            .uid();
        // A nonmatching identity cannot qualify for the one-UID exception.
        // Verify its portable fallback without creating anything there.
        let other = uid.wrapping_add(1);
        assert_eq!(namespace_overflow_owner(other), None);
        assert_eq!(
            fixture_parent(other),
            std::env::temp_dir()
                .canonicalize()
                .expect("resolve test parent")
        );
        let temp = fixture_parent(uid);
        let root = (0..1000)
            .map(|n| temp.join(format!("watt-jit-control-{}-{n}", std::process::id())))
            .find(|path| fs::create_dir(path).is_ok())
            .expect("reserve private JIT configuration fixture");
        struct Cleanup(PathBuf);
        impl Drop for Cleanup {
            fn drop(&mut self) {
                let _ = fs::remove_dir_all(&self.0);
            }
        }
        let _owned = Cleanup(root.clone());
        fs::set_permissions(&root, fs::Permissions::from_mode(0o700))
            .expect("set fixture permissions");
        let modules = root.join("modules");
        fs::create_dir(&modules).expect("create fixture directory");
        fs::set_permissions(&modules, fs::Permissions::from_mode(0o700))
            .expect("set fixture permissions");
        let token = "a".repeat(64);
        check_namespace_files(&root, uid);
        check_incomplete_requests(&root, &token);
        let owner = root.join("owner");
        write_private(&owner, format!("watt-test-jit-v1\n{token}\n").as_bytes());
        let config = root.join("config.toml");
        let text = format!(
            "[cache]\ndirectory = {}\n",
            serde_json::to_string(modules.to_str().unwrap()).expect("encode module directory")
        );
        write_private(&config, text.as_bytes());
        let (mut verified, root_identity, modules_identity) =
            configuration(&root, &token, uid).expect("verify private run configuration");
        assert_eq!(
            private_directory(&root, uid).expect("verify run root"),
            root_identity
        );
        assert_eq!(
            private_directory(&modules, uid).expect("verify modules directory"),
            modules_identity
        );
        let pinned = (root_identity, modules_identity);
        check_control_failures(&root, &owner, &config, pinned, uid);
        let path = format!("/proc/self/fd/{}", verified.as_raw_fd());
        let parsed =
            wasmtime::CacheConfig::from_file(Some(Path::new(&path))).expect("parse pinned config");
        assert_eq!(parsed.directory(), Some(&modules));
        let mut checked = String::new();
        verified
            .read_to_string(&mut checked)
            .expect("read rewound config");
        assert_eq!(checked, text);
        assert!(configuration(&root, &"b".repeat(64), uid).is_err());
        assert!(configuration(&root, "invalid", uid).is_err());
        // A right-sized token must still be lowercase hexadecimal.
        let upper = "A".repeat(64);
        let reason = configuration(&root, &upper, uid).unwrap_err();
        assert_eq!(reason.to_string(), "missing or invalid test JIT run token");
        assert!(configuration(&root, &token, uid.wrapping_add(1)).is_err());

        fs::set_permissions(&modules, fs::Permissions::from_mode(0o755))
            .expect("set fixture permissions");
        assert!(configuration(&root, &token, uid).is_err());
        fs::set_permissions(&modules, fs::Permissions::from_mode(0o700))
            .expect("set fixture permissions");
        let nested = root.join("untrusted-parent");
        fs::create_dir(&nested).expect("create fixture directory");
        fs::set_permissions(&nested, fs::Permissions::from_mode(0o777))
            .expect("set fixture permissions");
        let child = nested.join("private-child");
        fs::create_dir(&child).expect("create fixture directory");
        fs::set_permissions(&child, fs::Permissions::from_mode(0o700))
            .expect("set fixture permissions");
        assert!(trusted_ancestors(&child, uid).is_err());
        assert_eq!(
            configuration(&child, &token, uid).unwrap_err().to_string(),
            "test JIT cache parent is writable without sticky protection"
        );
        // A mismatched UID cannot qualify for the one-UID exception.
        // On a root-run test the parent is still trusted as root, but
        // its writable mode must independently deny this path.
        let reason = trusted_ancestors(&child, other).unwrap_err();
        let expected = [
            "test JIT cache parent has an untrusted owner",
            "test JIT cache parent is writable without sticky protection",
        ];
        assert_eq!(reason.to_string(), expected[usize::from(uid == 0)]);

        fs::set_permissions(&nested, fs::Permissions::from_mode(0o1777))
            .expect("set fixture permissions");
        trusted_ancestors(&child, uid).expect("allow sticky parent");
        write_private(&config, b"[cache]\nenabled = true\n");
        assert!(configuration(&root, &token, uid).is_err());
        write_private(&config, text.as_bytes());
        let moved = root.join("moved");
        fs::rename(&modules, &moved).expect("move pinned module directory");
        assert!(verify_directories(&root, uid, pinned, "missing modules").is_err());
        fs::create_dir(&modules).expect("replace module directory");
        fs::set_permissions(&modules, fs::Permissions::from_mode(0o700))
            .expect("make replacement private");
        assert_eq!(
            verify_directories(&root, uid, pinned, "replaced")
                .unwrap_err()
                .to_string(),
            "replaced"
        );
        fs::remove_dir(&modules).expect("remove replacement");
        fs::rename(&moved, &modules).expect("restore pinned directory");
        let hardlink = root.join("config-hardlink");
        fs::hard_link(&config, &hardlink).expect("link private config");
        assert!(configuration(&root, &token, uid).is_err());
        fs::remove_file(&hardlink).expect("unlink fixture");
        let non_utf8 = root.join(OsString::from_vec(vec![0xff]));
        for folder in [&non_utf8, &non_utf8.join("modules")] {
            fs::create_dir(folder).expect("create non-UTF-8 directory");
            fs::set_permissions(folder, fs::Permissions::from_mode(0o700))
                .expect("make non-UTF-8 directory private");
        }
        write_private(
            &non_utf8.join("owner"),
            format!("watt-test-jit-v1\n{token}\n").as_bytes(),
        );
        let refused = configuration(&non_utf8, &token, uid);
        assert_eq!(
            refused.unwrap_err().to_string(),
            "non-UTF-8 test JIT cache path"
        );
        fs::remove_file(&owner).expect("unlink fixture");
        std::os::unix::fs::symlink(&config, &owner).expect("link owner marker");
        assert!(configuration(&root, &token, uid).is_err());
    }
}
