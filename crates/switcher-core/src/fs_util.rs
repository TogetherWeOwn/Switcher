use std::fs::{self, File, OpenOptions, Permissions, TryLockError};
use std::io::{self, Read, Write};
use std::os::unix::fs::{OpenOptionsExt, PermissionsExt};
use std::path::{Path, PathBuf};

#[cfg(target_arch = "aarch64")]
pub const O_NOFOLLOW: i32 = 0o100000;
#[cfg(not(target_arch = "aarch64"))]
pub const O_NOFOLLOW: i32 = 0o400000;

/// Advisory `flock` guard that always unlocks explicitly in `Drop` before closing the descriptor.
///
/// Explicit unlock prevents a sibling thread's `fork`/`exec` from transiently retaining the lock
/// on an inherited open file description.
pub struct FileLock(File);

impl FileLock {
    /// Open or create a private `0600` lock file (rejecting symlinks) and block until exclusively locked.
    #[allow(clippy::disallowed_methods)]
    pub fn lock_exclusive_file(path: &Path) -> io::Result<Self> {
        let file = open_lock_file(path)?;
        file.lock()?;
        Ok(Self(file))
    }

    /// Open or create a private `0600` lock file (rejecting symlinks) and try to acquire an exclusive lock.
    #[allow(clippy::disallowed_methods)]
    pub fn try_lock_exclusive_file(path: &Path) -> Result<Self, TryLockError> {
        let file = open_lock_file(path).map_err(TryLockError::Error)?;
        file.try_lock()?;
        Ok(Self(file))
    }

    /// Open an existing directory (rejecting symlinks) and block until exclusively locked.
    #[allow(clippy::disallowed_methods)]
    pub fn lock_exclusive_dir(dir: &Path) -> io::Result<Self> {
        let file = OpenOptions::new()
            .read(true)
            .custom_flags(O_NOFOLLOW)
            .open(dir)?;
        file.lock()?;
        Ok(Self(file))
    }
}

impl Drop for FileLock {
    fn drop(&mut self) {
        let _ = self.0.unlock();
    }
}

fn open_lock_file(path: &Path) -> io::Result<File> {
    let file = OpenOptions::new()
        .read(true)
        .write(true)
        .create(true)
        .truncate(false)
        .mode(0o600)
        .custom_flags(O_NOFOLLOW)
        .open(path)?;
    file.set_permissions(Permissions::from_mode(0o600))?;
    Ok(file)
}

pub fn random_bytes(len: usize) -> io::Result<Vec<u8>> {
    let mut bytes = Vec::with_capacity(len);
    File::open("/dev/urandom")?
        .take(len as u64)
        .read_to_end(&mut bytes)?;
    if bytes.len() != len {
        return Err(io::Error::new(
            io::ErrorKind::UnexpectedEof,
            "short urandom read",
        ));
    }
    Ok(bytes)
}

pub fn random_hex<const N: usize>() -> io::Result<String> {
    let bytes = random_bytes(N)?;
    Ok(bytes.iter().map(|b| format!("{b:02x}")).collect())
}

/// Atomically publish rebuildable data without syncing the file or directory.
pub fn atomic_write_cache(path: &Path, contents: &[u8]) -> io::Result<()> {
    let dir = path
        .parent()
        .ok_or_else(|| io::Error::other("missing cache parent"))?;
    let (staged, file) = StagedFile::stage(dir, contents, 0o600)?;
    drop(file);
    staged.rename(path)
}

/// Atomic file publication with explicit `chmod` (immune to restrictive `umask`) and `fsync`.
pub struct StagedFile(Option<PathBuf>);

impl StagedFile {
    pub fn write(dir: &Path, contents: &[u8], mode: u32) -> io::Result<Self> {
        let (staged, file) = Self::stage(dir, contents, mode)?;
        file.sync_all()?;
        Ok(staged)
    }

    fn stage(dir: &Path, contents: &[u8], mode: u32) -> io::Result<(Self, File)> {
        let path = dir.join(format!(".switcher-{}.tmp", random_hex::<16>()?));
        let mut file = OpenOptions::new()
            .mode(mode)
            .write(true)
            .create_new(true)
            .open(&path)?;
        let staged = Self(Some(path));
        file.set_permissions(Permissions::from_mode(mode))?;
        file.write_all(contents)?;
        Ok((staged, file))
    }

    fn rename(mut self, path: &Path) -> io::Result<()> {
        let src = self
            .0
            .as_ref()
            .ok_or_else(|| io::Error::other("staged file already consumed"))?;
        fs::rename(src, path)?;
        self.0 = None;
        Ok(())
    }

    /// Atomically replace `path` with the staged file.
    pub fn replace(self, path: &Path) -> io::Result<()> {
        self.rename(path)?;
        if let Some(parent) = path.parent() {
            if let Ok(dir) = File::open(parent) {
                let _ = dir.sync_all();
            }
        }
        Ok(())
    }

    /// Publish only if `path` does not already exist (fails with `AlreadyExists` otherwise).
    pub fn link(self, path: &Path) -> io::Result<()> {
        let src = self
            .0
            .as_ref()
            .ok_or_else(|| io::Error::other("staged file already consumed"))?;
        fs::hard_link(src, path)?;
        if let Some(parent) = path.parent() {
            if let Ok(dir) = File::open(parent) {
                let _ = dir.sync_all();
            }
        }
        Ok(())
    }
}

impl Drop for StagedFile {
    fn drop(&mut self) {
        if let Some(path) = self.0.take() {
            let _ = fs::remove_file(path);
        }
    }
}
