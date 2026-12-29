//! Linux-only experiment for host-owned ephemeral test compilation artifacts.
//! This is not a cache configuration interface for ordinary WATT binaries.
use anyhow::{ensure, Context, Result};
use std::fs::{self, File};
use std::io::{Read, Seek};
use std::os::fd::AsRawFd;
use std::os::unix::fs::MetadataExt;
use std::path::Path;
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
    let mapping = fs::read_to_string("/proc/self/uid_map").ok()?;
    if !maps_only_host_uid(&mapping, uid) {
        return None;
    }
    let raw = fs::read_to_string("/proc/sys/kernel/overflowuid").ok()?;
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

fn private_home(uid: u32) -> Result<std::path::PathBuf> {
    // This is the host process environment, not WATTLE guest variables.
    // The value alone grants nothing: verify its canonical absolute
    // path, actual owner and exact private permissions.
    let home = std::env::var_os("HOME").context("missing private test JIT host home")?;
    let home = std::path::PathBuf::from(home);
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
    let anchor = if overflow.is_some() {
        let home = private_home(uid)?;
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
    let mut file = File::open(path)?;
    let opened = file.metadata()?;
    ensure!(
        opened.dev() == metadata.dev() && opened.ino() == metadata.ino(),
        "test JIT cache control file changed while opening"
    );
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
    let path = modules.to_str().context("non-UTF-8 test JIT cache path")?;
    let expected = format!("[cache]\ndirectory = {}\n", serde_json::to_string(path)?);
    let config = root.join("config.toml");
    let file = private_file(&config, uid, expected.as_bytes())?;
    ensure!(
        private_directory(root, uid)? == root_identity
            && private_directory(&modules, uid)? == modules_identity,
        "test JIT cache directory changed while validating"
    );
    Ok((file, root_identity, modules_identity))
}

pub(super) fn configure(config: &mut Config) -> Result<()> {
    let root = std::env::var_os("WATT_TEST_JIT_CACHE_DIR").context("missing test JIT cache")?;
    let token = std::env::var("WATT_TEST_JIT_CACHE_TOKEN").context("missing test JIT run token")?;
    // On Linux process metadata identifies the active host user without
    // an unsafe libc call or an external command in every invocation.
    let uid = fs::metadata("/proc/self")?.uid();
    let root = Path::new(&root);
    let (file, root_identity, modules_identity) = configuration(root, &token, uid)?;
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
    ensure!(
        cache.directory() == &modules
            && private_directory(root, uid)? == root_identity
            && private_directory(&modules, uid)? == modules_identity,
        "test JIT cache directory changed while loading"
    );
    config.cache(Some(cache));
    Ok(())
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::os::unix::fs::PermissionsExt;
    use std::path::PathBuf;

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

    fn fixture_parent(uid: u32) -> Result<PathBuf> {
        if namespace_overflow_owner(uid).is_some() {
            let home = private_home(uid)?;
            let outside = std::env::temp_dir().canonicalize()?.join("outside-home");
            if !under_anchor(&outside, &home) {
                assert!(trusted_ancestors(&outside, uid).is_err());
            }
            Ok(home)
        } else {
            Ok(std::env::temp_dir().canonicalize()?)
        }
    }

    #[test]
    fn only_a_private_exact_run_configuration_is_accepted() -> Result<()> {
        // The helper uses a newly reserved directory even if a stale
        // directory has the same process ID.
        let uid = fs::metadata("/proc/self")?.uid();
        // A nonmatching identity cannot qualify for the one-UID exception.
        // Verify its portable fallback without creating anything there.
        let other = uid.wrapping_add(1);
        assert_eq!(namespace_overflow_owner(other), None);
        assert_eq!(fixture_parent(other)?, std::env::temp_dir().canonicalize()?);
        let temp = fixture_parent(uid)?;
        let root = (0..1000)
            .map(|n| temp.join(format!("watt-jit-control-{}-{n}", std::process::id())))
            .find(|path| fs::create_dir(path).is_ok())
            .context("reserve private JIT configuration fixture")?;
        struct Cleanup(PathBuf);
        impl Drop for Cleanup {
            fn drop(&mut self) {
                let _ = fs::remove_dir_all(&self.0);
            }
        }
        let _owned = Cleanup(root.clone());
        fs::set_permissions(&root, fs::Permissions::from_mode(0o700))?;
        let modules = root.join("modules");
        fs::create_dir(&modules)?;
        fs::set_permissions(&modules, fs::Permissions::from_mode(0o700))?;
        let token = "a".repeat(64);
        let write_private = |path: &Path, bytes: &[u8]| -> Result<()> {
            fs::write(path, bytes)?;
            fs::set_permissions(path, fs::Permissions::from_mode(0o600))?;
            Ok(())
        };
        let owner = root.join("owner");
        write_private(&owner, format!("watt-test-jit-v1\n{token}\n").as_bytes())?;
        let config = root.join("config.toml");
        let text = format!(
            "[cache]\ndirectory = {}\n",
            serde_json::to_string(modules.to_str().unwrap())?
        );
        write_private(&config, text.as_bytes())?;
        let (mut verified, root_identity, modules_identity) = configuration(&root, &token, uid)?;
        assert_eq!(private_directory(&root, uid)?, root_identity);
        assert_eq!(private_directory(&modules, uid)?, modules_identity);
        let path = format!("/proc/self/fd/{}", verified.as_raw_fd());
        let parsed = wasmtime::CacheConfig::from_file(Some(Path::new(&path)))?;
        assert_eq!(parsed.directory(), Some(&modules));
        let mut checked = String::new();
        verified.read_to_string(&mut checked)?;
        assert_eq!(checked, text);
        assert!(configuration(&root, &"b".repeat(64), uid).is_err());
        assert!(configuration(&root, "invalid", uid).is_err());
        // A right-sized token must still be lowercase hexadecimal.
        let upper = "A".repeat(64);
        let reason = configuration(&root, &upper, uid).unwrap_err();
        assert_eq!(reason.to_string(), "missing or invalid test JIT run token");
        assert!(configuration(&root, &token, uid.wrapping_add(1)).is_err());

        fs::set_permissions(&modules, fs::Permissions::from_mode(0o755))?;
        assert!(configuration(&root, &token, uid).is_err());
        fs::set_permissions(&modules, fs::Permissions::from_mode(0o700))?;
        let nested = root.join("untrusted-parent");
        fs::create_dir(&nested)?;
        fs::set_permissions(&nested, fs::Permissions::from_mode(0o777))?;
        let child = nested.join("private-child");
        fs::create_dir(&child)?;
        fs::set_permissions(&child, fs::Permissions::from_mode(0o700))?;
        assert!(trusted_ancestors(&child, uid).is_err());
        // A mismatched UID cannot qualify for the one-UID exception.
        // On a root-run test the parent is still trusted as root, but
        // its writable mode must independently deny this path.
        let reason = trusted_ancestors(&child, other).unwrap_err();
        let expected = [
            "test JIT cache parent has an untrusted owner",
            "test JIT cache parent is writable without sticky protection",
        ];
        assert_eq!(reason.to_string(), expected[usize::from(uid == 0)]);

        fs::set_permissions(&nested, fs::Permissions::from_mode(0o1777))?;
        trusted_ancestors(&child, uid)?;
        write_private(&config, b"[cache]\nenabled = true\n")?;
        assert!(configuration(&root, &token, uid).is_err());
        write_private(&config, text.as_bytes())?;
        let hardlink = root.join("config-hardlink");
        fs::hard_link(&config, &hardlink)?;
        assert!(configuration(&root, &token, uid).is_err());
        fs::remove_file(&hardlink)?;
        fs::remove_file(&owner)?;
        std::os::unix::fs::symlink(&config, &owner)?;
        assert!(configuration(&root, &token, uid).is_err());
        Ok(())
    }
}
