//! Persist and revalidate products in a dedicated per-job directory. The
//! host owns the receipt, directory assignment and enclosing journal. A
//! verified product set alone cannot authorize a read or retire a lease.
use super::admission::{checked_private_root, descriptor, fd_mount_id, pin_path};
use super::product::Product;
use super::{check_manifest, Artifact, Receipt};
use anyhow::{ensure, Context, Result};
use rustix::fs::{openat, Mode, OFlags};
use std::collections::BTreeSet;
use std::fs::{self, File, Metadata};
use std::io::{Read, Write};
use std::os::unix::fs::{MetadataExt, PermissionsExt};
use std::path::Path;

type FileIdentity = (u64, u64, u64);

// A synced, immutable file can acquire more allocated blocks later.
// Use a stable allowance for the directory, and a metadata allowance plus
// rounded payload space per file. These are policy units, not an assertion
// about filesystem block size. Refuse any observation outside the grant.
const UNIT: u64 = 4096;

fn file_reserve(length: u64) -> Result<u64> {
    length
        .max(1)
        .div_ceil(UNIT)
        .checked_add(1)
        .and_then(|n| n.checked_mul(UNIT))
        .context("retained product reservation overflow")
}

// Logical staging size is independent of the physical reservation.
pub(super) fn add_payload_bytes(total: u64, length: u64) -> Result<u64> {
    total
        .checked_add(length)
        .context("retained product size overflow")
}

pub(super) fn reservation<'a>(items: impl IntoIterator<Item = &'a Artifact>) -> Result<u64> {
    items.into_iter().try_fold(UNIT, |sum, item| {
        sum.checked_add(file_reserve(item.length)?)
            .context("retained reservation overflow")
    })
}

fn check_allocation(blocks: u64, reserve: u64) -> Result<()> {
    ensure!(
        blocks <= reserve / 512,
        "retained allocation exceeds reservation"
    );
    Ok(())
}

/// Owns the exact bytes that passed validation. A later change on disk
/// cannot affect an existing result or be served through that result.
pub struct Verified {
    products: Vec<Product>,
    files: Vec<FileIdentity>,
}

impl Verified {
    /// Identities follow canonical manifest order. A byte-identical copy
    /// elsewhere is not the file created by this generation.
    pub(super) fn files(&self) -> &[FileIdentity] {
        &self.files
    }

    /// Recompute the same conservative reservation at publication and
    /// recovery. Never return apparent savings to the shared ledger.
    pub(super) fn retained_bytes(&self, root: &Path) -> Result<u64> {
        self.recheck_files(root)?;
        let directory = checked_private_root(root)?;
        check_allocation(pin_path(root)?.metadata()?.blocks(), UNIT)?;
        for (product, expected) in self.products.iter().zip(&self.files) {
            let item = product.info();
            let file = pin_path(&root.join(item.name))?;
            let meta = file.metadata()?;
            ensure!(
                (meta.dev(), meta.ino(), fd_mount_id(&file)?) == *expected
                    && meta.len() == item.length,
                "retained product file replaced"
            );
            check_allocation(meta.blocks(), file_reserve(item.length)?)?;
        }
        ensure!(
            checked_private_root(root)? == directory,
            "retained product directory replaced"
        );
        reservation(self.manifest())
    }

    pub(super) fn recheck_files(&self, root: &Path) -> Result<()> {
        for (product, expected) in self.products.iter().zip(&self.files) {
            let pin = pin_path(&root.join(product.info().name))?;
            let meta = pin.metadata()?;
            ensure!(
                meta.is_file()
                    && meta.nlink() == 1
                    && meta.mode() & 0o7777 == 0o400
                    && meta.len() == product.info().length
                    && (meta.dev(), meta.ino(), fd_mount_id(&pin)?) == *expected,
                "retained product file replaced"
            );
        }
        Ok(())
    }

    pub(super) fn verify_after_grant(
        &self,
        root: &Path,
        receipt: &Receipt,
        charge: u64,
        authorize: impl FnOnce() -> Result<()>,
    ) -> Result<()> {
        authorize()?;
        self.verify_published_files(root, receipt, charge)
    }

    fn verify_published_files(&self, root: &Path, receipt: &Receipt, charge: u64) -> Result<()> {
        // The authority callback may block. Authenticate the actual bytes
        // and original inodes again after it returns, before publication.
        let manifest = self.manifest().cloned().collect::<Vec<_>>();
        let current = verify(
            root,
            receipt,
            &manifest,
            receipt.identity.limits.output_bytes,
        )?;
        ensure!(
            current.files == self.files && current.retained_bytes(root)? == charge,
            "retained product identity or allocation changed before publication"
        );
        Ok(())
    }

    pub(super) fn into_products(self) -> Vec<Product> {
        self.products
    }
    pub fn manifest(&self) -> impl Iterator<Item = &Artifact> {
        self.products.iter().map(Product::info)
    }

    pub fn get(&self, name: &str) -> Result<&[u8]> {
        self.products
            .iter()
            .find(|product| product.info().name == name)
            .context("unknown retained artifact")?
            .verified()
    }
}

// A name can appear after the empty-directory check. Never truncate it.
fn create_product(directory: &File, item: &Artifact, bytes: &[u8]) -> Result<FileIdentity> {
    let mut file = File::from(openat(
        directory,
        item.name,
        OFlags::CREATE | OFlags::EXCL | OFlags::WRONLY | OFlags::NOFOLLOW | OFlags::CLOEXEC,
        Mode::RUSR | Mode::WUSR,
    )?);
    file.write_all(bytes)?;
    file.set_permissions(fs::Permissions::from_mode(0o400))?;
    file.sync_all()?;
    let meta = file.metadata()?;
    Ok((meta.dev(), meta.ino(), fd_mount_id(&file)?))
}

/// The operator provisions a new empty directory per ticket, outside
/// project trees. Create each fixed product once and leave partial state for
/// reconciliation on failure. The enclosing journal is the publication
/// point, so no reader may discover products by enumerating the store.
pub fn seal(
    root: &Path,
    receipt: &Receipt,
    products: &[(Artifact, &[u8])],
    output_bytes: u64,
) -> Result<Verified> {
    let manifest: Vec<_> = products.iter().map(|(item, _)| item.clone()).collect();
    check_manifest(receipt, &manifest, output_bytes)?;
    for (item, bytes) in products {
        item.verify_bytes(bytes)?;
    }
    let identity = checked_private_root(root)?;
    let parent = root.parent().context("missing product parent")?;
    let parent_id = checked_private_root(parent)?;
    let parent_fd = File::open(descriptor(&pin_path(parent)?))?;
    let directory = File::open(descriptor(&pin_path(root)?))?;
    ensure!(
        file_id(&parent_fd.metadata()?) == parent_id
            && file_id(&directory.metadata()?) == identity
            && fd_mount_id(&directory)? == fd_mount_id(&parent_fd)?
            && fs::read_dir(descriptor(&directory))?.next().is_none(),
        "expected a fresh private product directory"
    );
    let mut created = Vec::with_capacity(products.len());
    for (item, bytes) in products {
        created.push(create_product(&directory, item, bytes)?);
    }
    directory.sync_all()?;
    parent_fd.sync_all()?;
    let result = verify(root, receipt, &manifest, output_bytes)?;
    ensure!(
        result.files == created,
        "retained artifact replaced during sealing"
    );
    ensure!(
        checked_private_root(parent)? == parent_id && checked_private_root(root)? == identity,
        "retained product root changed during sealing"
    );
    Ok(result)
}

/// Read only finalized files beneath an operator-owned, private directory.
/// All metadata and the aggregate output allowance are checked first. Do
/// not infer expected artifacts from the observed directory.
pub fn verify(
    root: &Path,
    receipt: &Receipt,
    manifest: &[Artifact],
    output_bytes: u64,
) -> Result<Verified> {
    check_manifest(receipt, manifest, output_bytes)?;
    let identity = checked_private_root(root)?;
    let directory = File::open(descriptor(&pin_path(root)?))?;
    let owner = directory.metadata()?.uid();
    let mount = fd_mount_id(&directory)?;
    let check_inventory = || -> Result<()> {
        ensure!(
            checked_private_root(root)? == identity && file_id(&directory.metadata()?) == identity,
            "retained product directory changed"
        );
        let mut wanted: BTreeSet<_> = manifest.iter().map(|item| item.name).collect();
        for entry in fs::read_dir(descriptor(&directory))? {
            let name = entry?.file_name();
            ensure!(
                name.to_str().is_some_and(|name| wanted.remove(name)),
                "unexpected retained product file"
            );
        }
        ensure!(wanted.is_empty(), "missing retained product file");
        Ok(())
    };
    check_inventory()?;
    let mut products = Vec::with_capacity(manifest.len());
    let mut files = Vec::with_capacity(manifest.len());
    for item in manifest {
        let (product, identity) = read_product(&directory, owner, mount, item)?;
        products.push(product);
        files.push(identity);
    }
    check_inventory()?;
    let result = Verified { products, files };
    result.recheck_files(root)?;
    Ok(result)
}

fn file_id(meta: &Metadata) -> (u64, u64) {
    (meta.dev(), meta.ino())
}

fn same_file(before: &Metadata, after: &Metadata) -> bool {
    file_id(before) == file_id(after)
        && before.len() == after.len()
        && before.uid() == after.uid()
        && before.mode() == after.mode()
        && before.nlink() == after.nlink()
        && before.mtime() == after.mtime()
        && before.mtime_nsec() == after.mtime_nsec()
        && before.ctime() == after.ctime()
        && before.ctime_nsec() == after.ctime_nsec()
}

fn read_product(
    directory: &File,
    owner: u32,
    mount: u64,
    item: &Artifact,
) -> Result<(Product, FileIdentity)> {
    let pin = || -> Result<File> {
        Ok(File::from(openat(
            directory,
            item.name,
            OFlags::PATH | OFlags::NOFOLLOW | OFlags::CLOEXEC,
            Mode::empty(),
        )?))
    };
    let pinned = pin()?;
    let before = pinned.metadata()?;
    ensure!(
        before.is_file()
            && before.uid() == owner
            && before.mode() & 0o7777 == 0o400
            && before.nlink() == 1
            && before.len() == item.length
            && fd_mount_id(&pinned)? == mount,
        "retained artifact is not a sealed regular file on the expected mount"
    );
    let mut file = File::open(descriptor(&pinned))?;
    ensure!(
        same_file(&before, &file.metadata()?) && fd_mount_id(&file)? == mount,
        "retained artifact changed during opening"
    );
    let size = usize::try_from(item.length)?;
    let mut bytes = Vec::new();
    bytes.try_reserve_exact(size)?;
    bytes.resize(size, 0);
    file.read_exact(&mut bytes)?;
    let mut extra = [0];
    ensure!(
        file.read(&mut extra)? == 0,
        "retained artifact grew during read"
    );
    let current = pin()?;
    ensure!(
        same_file(&before, &file.metadata()?)
            && same_file(&before, &current.metadata()?)
            && fd_mount_id(&current)? == mount,
        "retained artifact changed during read"
    );
    let product = Product::from_manifest(item.clone(), bytes);
    product.verified()?;
    Ok((product, (before.dev(), before.ino(), mount)))
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::build_jobs::{HostLimits, Identity, Limits, Recipe, Scratch, Status};
    use std::fs::{DirBuilder, OpenOptions};
    use std::os::unix::fs::{symlink, DirBuilderExt, OpenOptionsExt};
    use std::path::PathBuf;
    use std::time::Duration;

    const WASM: &[u8] = b"\0asm\x01\0\0\0";

    fn fixture() -> Result<(Scratch, Receipt)> {
        let home = PathBuf::from(std::env::var_os("HOME").context("private HOME")?);
        let uuid = fs::read_to_string("/proc/sys/kernel/random/uuid")?;
        let root = home.join(format!(".watt-products-{}", uuid.trim()));
        DirBuilder::new().mode(0o700).create(&root)?;
        let receipt = Receipt {
            identity: Identity {
                version: 1,
                project: "fixture".into(),
                job: "123-456-0".into(),
                generation: 1,
                recipe: Recipe::Build,
                entry: "main.watt".into(),
                snapshot: "a".repeat(64),
                compiler_sha256: "b".repeat(64),
                os: std::env::consts::OS,
                arch: std::env::consts::ARCH,
                limits: Limits {
                    files: 1,
                    input_bytes: 10,
                    output_bytes: 64,
                    time: Duration::from_secs(1),
                    jobs: 1,
                },
                host_limits: HostLimits::read()?,
            },
            status: Status::Succeeded,
            exit_code: Some(0),
            elapsed: Duration::ZERO,
            queued_for: None,
            error: None,
        };
        Ok((Scratch(root), receipt))
    }

    fn write(path: &Path, bytes: &[u8]) -> Result<()> {
        let mut file = OpenOptions::new()
            .create_new(true)
            .write(true)
            .mode(0o600)
            .open(path)?;
        file.write_all(bytes)?;
        file.set_permissions(fs::Permissions::from_mode(0o400))?;
        Ok(())
    }

    #[test]
    fn retained_reservation_covers_delayed_blocks_without_crediting_shrinkage() -> Result<()> {
        let diagnostic = Product::new("stderr", "application/octet-stream", vec![1; 334]);
        let grant = reservation([diagnostic.info()])?;
        assert_eq!(grant, 12_288);
        for blocks in [1, 9, 1, 0, 16] {
            check_allocation(blocks, file_reserve(334)?)?;
            assert_eq!(reservation([diagnostic.info()])?, grant);
        }
        assert!(check_allocation(17, file_reserve(334)?).is_err());
        assert!(check_allocation(u64::MAX, UNIT).is_err());
        check_allocation(8, UNIT)?;
        assert!(check_allocation(9, UNIT).is_err());
        assert_eq!(file_reserve(0)?, 8192);
        assert_eq!(file_reserve(4096)?, 8192);
        assert_eq!(file_reserve(4097)?, 12_288);
        assert!(file_reserve(u64::MAX).is_err());
        let max = add_payload_bytes(u64::MAX - 334, diagnostic.info().length)?;
        assert_eq!(max, u64::MAX);
        assert_eq!(
            add_payload_bytes(max, 1).unwrap_err().to_string(),
            "retained product size overflow"
        );
        let mut huge = diagnostic.info().clone();
        huge.length = u64::MAX - 8191;
        assert!(reservation([&huge]).is_err());
        Ok(())
    }

    #[test]
    fn sealing_validates_before_writing_and_never_replaces_products() -> Result<()> {
        let (root, receipt) = fixture()?;
        let path = root.0.join("products");
        DirBuilder::new().mode(0o700).create(&path)?;
        let module = Product::new("module.wasm", "application/wasm", WASM.to_vec());
        let rejected = [(module.info().clone(), &b"bad wasm"[..])];
        assert!(seal(&path, &receipt, &rejected, 8).is_err());
        let products = [(module.info().clone(), WASM)];
        assert!(seal(&path, &receipt, &products, 7).is_err());
        assert_eq!(fs::read_dir(&path)?.count(), 0);
        let empty = File::open(&path)?;
        let missing = read_product(
            &empty,
            empty.metadata()?.uid(),
            fd_mount_id(&empty)?,
            module.info(),
        )
        .err()
        .unwrap();
        assert_eq!(
            missing.downcast_ref::<rustix::io::Errno>(),
            Some(&rustix::io::Errno::NOENT)
        );
        // An intervening writer claims the name after we pinned the empty directory.
        let collision = path.join("module.wasm");
        write(&collision, b"prior product")?;
        let original = file_id(&fs::metadata(&collision)?);
        let refused = create_product(&empty, module.info(), WASM).unwrap_err();
        assert_eq!(
            refused.downcast_ref::<rustix::io::Errno>(),
            Some(&rustix::io::Errno::EXIST)
        );
        assert_eq!(fs::read(&collision)?, b"prior product");
        assert_eq!(file_id(&fs::metadata(&collision)?), original);
        fs::remove_file(collision)?;
        let sealed = seal(&path, &receipt, &products, 8)?;
        let file = path.join("module.wasm");
        let before = fs::metadata(&file)?;
        assert_eq!(before.mode() & 0o7777, 0o400);
        assert!(seal(&path, &receipt, &products, 8).is_err());
        assert_eq!(file_id(&before), file_id(&fs::metadata(&file)?));
        drop(sealed);
        let loaded = verify(&path, &receipt, &[module.info().clone()], 8)?;
        assert_eq!(loaded.get("module.wasm")?, WASM);
        Ok(())
    }

    #[test]
    fn final_grant_cannot_substitute_identical_bytes_or_change_a_sealed_file() -> Result<()> {
        let (root, receipt) = fixture()?;
        let path = root.0.join("products");
        DirBuilder::new().mode(0o700).create(&path)?;
        let module = Product::new("module.wasm", "application/wasm", WASM.to_vec());
        let sealed = seal(&path, &receipt, &[(module.info().clone(), WASM)], 8)?;
        let charge = sealed.retained_bytes(&path)?;
        let approve = || Ok(());
        sealed.verify_after_grant(&path, &receipt, charge, approve)?;
        let wrong = sealed.verify_after_grant(&path, &receipt, charge - 1, approve);
        assert!(wrong
            .unwrap_err()
            .to_string()
            .contains("identity or allocation"));
        let file = path.join("module.wasm");
        let saved = root.0.join("original");
        let swapped = sealed.verify_after_grant(&path, &receipt, charge, || {
            fs::rename(&file, &saved)?;
            write(&file, WASM)
        });
        assert!(swapped
            .unwrap_err()
            .to_string()
            .contains("identity or allocation"));
        fs::remove_file(&file)?;
        fs::rename(&saved, &file)?;
        sealed.verify_after_grant(&path, &receipt, charge, approve)?;
        let changed = sealed.verify_after_grant(&path, &receipt, charge, || {
            fs::set_permissions(&file, fs::Permissions::from_mode(0o600))?;
            fs::write(&file, b"tampered")?;
            fs::set_permissions(&file, fs::Permissions::from_mode(0o400))?;
            Ok(())
        });
        assert!(changed.is_err());
        Ok(())
    }

    #[test]
    fn exact_retained_set_is_reverified_into_immutable_bytes() -> Result<()> {
        let (root, receipt) = fixture()?;
        let product = Product::new("module.wasm", "application/wasm", WASM.to_vec());
        let stdout = Product::new("stdout", "application/octet-stream", b"ok".to_vec());
        let manifest = [product.info().clone(), stdout.info().clone()];
        // Aggregate excess must be rejected before attempting to open a root.
        let error = verify(&root.0.join("absent"), &receipt, &manifest, 9)
            .err()
            .context("accepted an over-budget manifest")?;
        assert_eq!(error.to_string(), "artifact manifest exceeds output limit");
        let path = root.0.join("module.wasm");
        write(&path, WASM)?;
        write(&root.0.join("stdout"), b"ok")?;
        let result = verify(&root.0, &receipt, &manifest, 10)?;
        assert!(result.manifest().eq(&manifest));
        assert_eq!(result.get("module.wasm")?, WASM);
        assert_eq!(result.get("stdout")?, b"ok");
        assert!(result.get("stderr").is_err());
        fs::remove_file(&path)?;
        let mut altered = WASM.to_vec();
        altered[7] = 1;
        write(&path, &altered)?;
        assert!(verify(&root.0, &receipt, &manifest, 10).is_err());
        fs::remove_file(&path)?;
        // A digest and Wasm header can match even when the binary is invalid.
        let mut malformed = WASM.to_vec();
        malformed.push(0xff);
        write(&path, &malformed)?;
        let wrong = Product::new("module.wasm", "application/wasm", malformed);
        let invalid = [wrong.info().clone(), stdout.info().clone()];
        assert!(verify(&root.0, &receipt, &invalid, 11).is_err());
        assert_eq!(result.get("module.wasm")?, WASM);
        Ok(())
    }

    #[test]
    fn retained_reader_refuses_extra_links_writable_or_missing_files() -> Result<()> {
        let (root, receipt) = fixture()?;
        let product = Product::new("module.wasm", "application/wasm", WASM.to_vec());
        let manifest = [product.info().clone()];
        let path = root.0.join("module.wasm");
        let extra = root.0.join("extra");
        assert!(verify(&root.0, &receipt, &manifest, 8).is_err());
        write(&path, WASM)?;
        write(&extra, WASM)?;
        assert!(verify(&root.0, &receipt, &manifest, 8).is_err());
        fs::remove_file(&extra)?;

        let (outside, _) = fixture()?;
        let target = outside.0.join("source");
        fs::rename(&path, &target)?;
        symlink(&target, &path)?;
        assert!(verify(&root.0, &receipt, &manifest, 8).is_err());
        fs::remove_file(&path)?;
        fs::hard_link(&target, &path)?;
        assert!(verify(&root.0, &receipt, &manifest, 8).is_err());
        fs::remove_file(&target)?;
        fs::set_permissions(&path, fs::Permissions::from_mode(0o600))?;
        assert!(verify(&root.0, &receipt, &manifest, 8).is_err());
        Ok(())
    }
}
