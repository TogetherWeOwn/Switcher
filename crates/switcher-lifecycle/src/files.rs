use crate::{Error, Result};
use serde_json::{json, Value};
use sha2::{Digest, Sha256};
use std::ffi::CString;
use std::fs::{self, DirBuilder, File, OpenOptions};
use std::io::{self, ErrorKind, Read, Write};
use std::os::fd::AsRawFd;
use std::os::unix::ffi::OsStrExt;
use std::os::unix::fs::{symlink, DirBuilderExt, MetadataExt, OpenOptionsExt, PermissionsExt};
use std::path::{Component, Path, PathBuf};

pub(crate) fn path_text(path: &Path) -> Result<&str> {
    path.to_str()
        .filter(|s| !s.contains(char::is_control))
        .filter(|_| {
            path.is_absolute()
                && path
                    .components()
                    .all(|c| !matches!(c, Component::ParentDir))
                && path
                    .components()
                    .collect::<std::path::PathBuf>()
                    .as_os_str()
                    == path.as_os_str()
        })
        .ok_or(Error::Invalid("expected a normalized, absolute UTF-8 path"))
}

pub(crate) fn digest(bytes: &[u8]) -> String {
    format!("{:x}", Sha256::digest(bytes))
}

pub(crate) fn valid_digest(text: &str) -> bool {
    text.len() == 64
        && text
            .bytes()
            .all(|b| b.is_ascii_digit() || matches!(b, b'a'..=b'f'))
}

pub(crate) fn exists_dir(path: &Path, mode: Option<u32>) -> Result<bool> {
    if path == Path::new("/") {
        return Ok(true);
    }
    let parent = path
        .parent()
        .ok_or(Error::Invalid("missing parent directory"))?;
    if !exists_dir(parent, mode)? {
        return Ok(false);
    }
    match path.symlink_metadata() {
        Ok(meta) if meta.is_dir() => Ok(true),
        Ok(_) => Err(Error::Conflict(path.to_owned())),
        Err(error) if error.kind() == ErrorKind::NotFound => {
            let Some(mode) = mode else { return Ok(false) };
            match DirBuilder::new().mode(mode).create(path) {
                Ok(()) => sync_dir(parent)?,
                Err(error) if error.kind() == ErrorKind::AlreadyExists => {
                    if !path.symlink_metadata()?.is_dir() {
                        return Err(Error::Conflict(path.to_owned()));
                    }
                    sync_dir(parent)?;
                }
                Err(error) => return Err(error.into()),
            }
            Ok(true)
        }
        Err(error) => Err(error.into()),
    }
}

pub(crate) fn sync_dir(path: &Path) -> io::Result<()> {
    OpenOptions::new()
        .read(true)
        .custom_flags(libc::O_DIRECTORY | libc::O_NOFOLLOW)
        .open(path)?
        .sync_all()
}

pub(crate) fn open_regular(path: &Path) -> io::Result<File> {
    OpenOptions::new()
        .read(true)
        .custom_flags(libc::O_NOFOLLOW | libc::O_NONBLOCK)
        .open(path)
}

pub(crate) fn read_artifact(path: &Path) -> Result<Vec<u8>> {
    let mut file = open_regular(path)?;
    if !file.metadata()?.is_file() {
        return Err(Error::Invalid("expected a regular Switcher binary"));
    }
    let mut bytes = Vec::new();
    file.read_to_end(&mut bytes)?;
    if bytes.is_empty() {
        return Err(Error::Invalid("expected a nonempty Switcher binary"));
    }
    Ok(bytes)
}

#[derive(Clone, Debug, Eq, PartialEq)]
pub(crate) enum Fingerprint {
    Absent,
    File { sha256: String, mode: u32 },
    Link { sha256: String, target: String },
    Other,
}

impl Fingerprint {
    pub(crate) fn to_json(&self) -> Value {
        match self {
            Self::Absent => Value::Null,
            Self::File { sha256, mode } => json!({"file": sha256, "mode": mode}),
            Self::Link { sha256, target } => json!({"link": target, "sha256": sha256}),
            Self::Other => json!({"other": true}),
        }
    }

    pub(crate) fn parse(value: &Value) -> Result<Self> {
        if value.is_null() {
            return Ok(Self::Absent);
        }
        if value["other"].as_bool() == Some(true) {
            return Ok(Self::Other);
        }
        if let (Some(sha256), Some(mode)) = (value["file"].as_str(), value["mode"].as_u64()) {
            if valid_digest(sha256) && mode <= 0o7777 {
                return Ok(Self::File {
                    sha256: sha256.into(),
                    mode: mode as u32,
                });
            }
        }
        if let Some(target) = value["link"].as_str() {
            let link = Node::Link(target.into()).fingerprint();
            if link.to_json() == *value {
                return Ok(link);
            }
        }
        Err(Error::Invalid("invalid file fingerprint"))
    }
}

pub(crate) enum Node {
    Absent,
    File { bytes: Vec<u8>, mode: u32 },
    Link(String),
    Other,
}

impl Node {
    pub(crate) fn file(bytes: impl Into<Vec<u8>>, mode: u32) -> Self {
        Self::File {
            bytes: bytes.into(),
            mode,
        }
    }

    pub(crate) fn read(path: &Path) -> Result<Self> {
        let parent = path
            .parent()
            .ok_or(Error::Invalid("missing parent directory"))?;
        if !exists_dir(parent, None)? {
            return Ok(Self::Absent);
        }
        let metadata = match path.symlink_metadata() {
            Ok(metadata) => metadata,
            Err(error) if error.kind() == ErrorKind::NotFound => return Ok(Self::Absent),
            Err(error) => return Err(error.into()),
        };
        if metadata.is_symlink() {
            return Ok(match fs::read_link(path)?.into_os_string().into_string() {
                Ok(target) => Self::Link(target),
                Err(_) => Self::Other,
            });
        }
        if !metadata.is_file() || metadata.nlink() != 1 {
            return Ok(Self::Other);
        }
        let mut file = open_regular(path)?;
        let opened = file.metadata()?;
        if !opened.is_file()
            || opened.nlink() != 1
            || opened.ino() != metadata.ino()
            || opened.dev() != metadata.dev()
        {
            return Err(Error::Conflict(path.to_owned()));
        }
        let mut bytes = Vec::new();
        file.read_to_end(&mut bytes)?;
        let checked = file.metadata()?;
        if checked.mtime() != opened.mtime()
            || checked.mtime_nsec() != opened.mtime_nsec()
            || checked.ctime() != opened.ctime()
            || checked.ctime_nsec() != opened.ctime_nsec()
            || checked.len() != bytes.len() as u64
        {
            return Err(Error::Conflict(path.to_owned()));
        }
        Ok(Self::file(bytes, opened.mode() & 0o7777))
    }

    pub(crate) fn fingerprint(&self) -> Fingerprint {
        match self {
            Self::Absent => Fingerprint::Absent,
            Self::File { bytes, mode } => Fingerprint::File {
                sha256: digest(bytes),
                mode: *mode,
            },
            Self::Link(target) => Fingerprint::Link {
                sha256: digest(target.as_bytes()),
                target: target.clone(),
            },
            Self::Other => Fingerprint::Other,
        }
    }

    pub(crate) fn json(&self) -> Result<Option<Value>> {
        match self {
            Self::Absent => Ok(None),
            Self::File { bytes, .. } => serde_json::from_slice(bytes)
                .map(Some)
                .map_err(|_| Error::Invalid("invalid lifecycle record")),
            _ => Err(Error::Invalid("unsafe lifecycle record")),
        }
    }
}

pub(crate) fn write_new(path: &Path, bytes: &[u8], mode: u32) -> Result<()> {
    let mut file = OpenOptions::new()
        .write(true)
        .create_new(true)
        .mode(0o600)
        .open(path)?;
    file.write_all(bytes)?;
    file.set_permissions(fs::Permissions::from_mode(mode))?;
    file.sync_all()?;
    Ok(())
}

pub(crate) fn replace(
    path: &Path,
    stage: &Path,
    expected: &Fingerprint,
    next: &Node,
) -> Result<()> {
    let parent = path
        .parent()
        .ok_or(Error::Invalid("missing parent directory"))?;
    let displaced = stage.with_extension("moved");
    if matches!(next, Node::Absent) {
        if Node::read(path)?.fingerprint() != *expected {
            return Err(Error::Conflict(path.to_owned()));
        }
        rename(path, &displaced, libc::RENAME_NOREPLACE)?;
    } else {
        exists_dir(parent, Some(0o700))?;
        match next {
            Node::File { bytes, mode } => write_new(stage, bytes, *mode)?,
            Node::Link(target) => symlink(target, stage)?,
            _ => return Err(Error::Invalid("unsafe replacement")),
        }
        if Node::read(path)?.fingerprint() != *expected {
            return Err(Error::Conflict(path.to_owned()));
        }
        if *expected == Fingerprint::Absent {
            rename(stage, path, libc::RENAME_NOREPLACE).map_err(|error| {
                if error.kind() == ErrorKind::AlreadyExists {
                    Error::Conflict(path.to_owned())
                } else {
                    error.into()
                }
            })?;
            return Ok(sync_dir(parent)?);
        }
        // Only fully staged content reaches this name, which can later hold
        // a displaced file. Recovery can discard partial writes separately.
        rename(stage, &displaced, libc::RENAME_NOREPLACE)?;
        sync_dir(parent)?;
        rename(&displaced, path, libc::RENAME_EXCHANGE)?;
    }
    sync_dir(parent)?;
    if Node::read(&displaced)?.fingerprint() != *expected {
        return Err(Error::Conflict(path.to_owned()));
    }
    remove_if_present(&displaced)?;
    Ok(())
}

pub(crate) fn settle_stage(
    path: &Path,
    stage: &Path,
    before: &Fingerprint,
    after: &Fingerprint,
) -> Result<Option<PathBuf>> {
    remove_if_present(stage)?;
    let displaced = stage.with_extension("moved");
    let owned = |image: &Fingerprint| image == before || image == after;
    let image = Node::read(&displaced)?.fingerprint();
    if image == Fingerprint::Absent || owned(&image) {
        remove_if_present(&displaced)?;
        return Ok(None);
    }
    // Keep an edit which arrived just before the atomic displacement. If an
    // external writer supplied a second edit, keep both files.
    let current = Node::read(path)?.fingerprint();
    if owned(&current) {
        let flags = if current == Fingerprint::Absent {
            libc::RENAME_NOREPLACE
        } else {
            libc::RENAME_EXCHANGE
        };
        match rename(&displaced, path, flags) {
            Ok(()) => {
                sync_dir(path.parent().expect("stage parent"))?;
                let remaining = Node::read(&displaced)?.fingerprint();
                if remaining == Fingerprint::Absent || owned(&remaining) {
                    remove_if_present(&displaced)?;
                    return Ok(Some(path.to_owned()));
                }
            }
            Err(error)
                if matches!(error.kind(), ErrorKind::AlreadyExists | ErrorKind::NotFound) =>
            {
                // Another edit changed the destination before it could be restored.
            }
            Err(error) => return Err(error.into()),
        }
    }
    Ok(Some(displaced))
}

pub(crate) fn remove_if_present(path: &Path) -> io::Result<()> {
    match fs::remove_file(path) {
        Ok(()) => sync_dir(path.parent().expect("stage parent")),
        Err(error) if error.kind() == ErrorKind::NotFound => Ok(()),
        Err(error) => Err(error),
    }
}

#[allow(unsafe_code)]
fn rename(from: &Path, to: &Path, flags: libc::c_uint) -> io::Result<()> {
    let parent = from.parent().expect("rename parent");
    debug_assert_eq!(Some(parent), to.parent());
    let directory = OpenOptions::new()
        .read(true)
        .custom_flags(libc::O_DIRECTORY | libc::O_NOFOLLOW)
        .open(parent)?;
    let from = CString::new(from.file_name().expect("rename name").as_bytes())?;
    let to = CString::new(to.file_name().expect("rename name").as_bytes())?;
    let fd = directory.as_raw_fd();
    // SAFETY: The directory descriptor and both NUL-terminated strings stay
    // live across the syscall. Both filenames refer to the open directory.
    let result = unsafe {
        libc::syscall(
            libc::SYS_renameat2,
            fd,
            from.as_ptr(),
            fd,
            to.as_ptr(),
            flags,
        )
    };
    if result == 0 {
        Ok(())
    } else {
        Err(io::Error::last_os_error())
    }
}

pub(crate) fn json_file(value: &Value) -> Node {
    Node::file(value.to_string().into_bytes(), 0o600)
}
