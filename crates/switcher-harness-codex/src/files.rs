use crate::{CodexError, Result};
use std::fs::{self, DirBuilder, File, OpenOptions};
use std::io::{ErrorKind, Write};
use std::os::unix::fs::{DirBuilderExt, MetadataExt, OpenOptionsExt};
use std::path::Path;
use std::sync::atomic::{AtomicU64, Ordering};

pub fn directory(path: &Path) -> Result<()> {
    DirBuilder::new().recursive(true).mode(0o700).create(path)?;
    if !path.symlink_metadata()?.is_dir() {
        return Err(CodexError::UnsafePath);
    }
    Ok(())
}

// Advisory lock on the directory survives replacement of the data file.
pub fn lock(dir: &Path) -> Result<File> {
    let file = File::open(dir)?;
    file.lock()?;
    Ok(file)
}

pub fn regular(path: &Path) -> Result<bool> {
    match path.symlink_metadata() {
        Ok(m) if m.is_file() && m.nlink() == 1 => Ok(true),
        Ok(_) => Err(CodexError::UnsafePath),
        Err(e) if e.kind() == ErrorKind::NotFound => Ok(false),
        Err(e) => Err(e.into()),
    }
}

pub fn read(path: &Path) -> Result<Option<String>> {
    if regular(path)? {
        return Ok(Some(fs::read_to_string(path)?));
    }
    Ok(None)
}

/// Caller holds the directory lock. Recheck for external edits immediately before commit.
pub fn replace(path: &Path, old: Option<&str>, new: Option<&str>) -> Result<()> {
    static NEXT: AtomicU64 = AtomicU64::new(0);
    if old == new {
        return Ok(());
    }
    let dir = path.parent().ok_or(CodexError::UnsafePath)?;
    if let Some(data) = new {
        let (temp, mut file) = loop {
            let name = dir.join(format!(
                ".switcher-{}-{}.tmp",
                std::process::id(),
                NEXT.fetch_add(1, Ordering::Relaxed)
            ));
            match OpenOptions::new()
                .create_new(true)
                .write(true)
                .mode(0o600)
                .open(&name)
            {
                Ok(f) => break (name, f),
                Err(e) if e.kind() == ErrorKind::AlreadyExists => continue,
                Err(e) => return Err(e.into()),
            }
        };
        let mut commit = || -> Result<()> {
            file.write_all(data.as_bytes())?;
            file.sync_all()?;
            if read(path)?.as_deref() != old {
                return Err(CodexError::ConfigConflict);
            }
            fs::rename(&temp, path)?;
            Ok(())
        };
        if let Err(e) = commit() {
            let _ = fs::remove_file(temp);
            return Err(e);
        }
    } else {
        if read(path)?.as_deref() != old {
            return Err(CodexError::ConfigConflict);
        }
        fs::remove_file(path)?;
    }
    File::open(dir)?.sync_all()?;
    Ok(())
}
