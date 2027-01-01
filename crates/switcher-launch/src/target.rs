use crate::HarnessName;
use std::env;
use std::ffi::{c_char, c_int, CString, OsStr, OsString};
use std::fmt;
use std::fs::{self, Metadata};
use std::io;
use std::os::unix::ffi::OsStrExt;
use std::os::unix::fs::MetadataExt;
use std::path::{self, Path, PathBuf};

const AT_FDCWD: c_int = -100;
const AT_EACCESS: c_int = 0x200;
const X_OK: c_int = 1;

unsafe extern "C" {
    fn faccessat(dirfd: c_int, pathname: *const c_char, mode: c_int, flags: c_int) -> c_int;
}

#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub struct FileIdentity {
    pub dev: u64,
    pub ino: u64,
}

impl From<&Metadata> for FileIdentity {
    fn from(metadata: &Metadata) -> Self {
        Self {
            dev: metadata.dev(),
            ino: metadata.ino(),
        }
    }
}

/// An absolute executable path validated against the running shim at resolution time.
#[derive(Debug)]
pub struct ResolvedTarget(PathBuf);

impl ResolvedTarget {
    pub fn path(&self) -> &Path {
        &self.0
    }
}

#[derive(Debug)]
pub enum LaunchError {
    UnknownHarness(OsString),
    RelativeTarget(PathBuf),
    NotFound(PathBuf),
    NotFile(PathBuf),
    NotExecutable(PathBuf),
    SelfReference(PathBuf),
    Io { path: PathBuf, source: io::Error },
}

impl fmt::Display for LaunchError {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self {
            Self::UnknownHarness(argv0) => write!(f, "unknown harness entry point {argv0:?}"),
            Self::RelativeTarget(path) => write!(f, "target path must be absolute: {path:?}"),
            Self::NotFound(path) => write!(f, "harness target not found: {path:?}"),
            Self::NotFile(path) => write!(f, "harness target is not a regular file: {path:?}"),
            Self::NotExecutable(path) => write!(f, "harness target is not executable: {path:?}"),
            Self::SelfReference(path) => write!(f, "harness target resolves to the shim: {path:?}"),
            Self::Io { path, source } => write!(f, "{path:?}: {source}"),
        }
    }
}

impl std::error::Error for LaunchError {
    fn source(&self) -> Option<&(dyn std::error::Error + 'static)> {
        match self {
            Self::Io { source, .. } => Some(source),
            _ => None,
        }
    }
}

pub struct TargetResolver {
    launcher: FileIdentity,
}

impl TargetResolver {
    pub fn for_current_process() -> Result<Self, LaunchError> {
        // The procfs link identifies the running file even after it is moved or unlinked.
        let exe = Path::new("/proc/self/exe");
        let metadata = fs::metadata(exe).map_err(|source| LaunchError::Io {
            path: exe.to_owned(),
            source,
        })?;
        Ok(Self {
            launcher: FileIdentity::from(&metadata),
        })
    }

    /// Prefer the configured path. Otherwise search PATH using the caller-facing basename.
    pub fn resolve_target(
        &self,
        argv0: &OsStr,
        configured: Option<&Path>,
        path: Option<&OsStr>,
    ) -> Result<ResolvedTarget, LaunchError> {
        if let Some(configured) = configured {
            if !configured.is_absolute() {
                return Err(LaunchError::RelativeTarget(configured.to_owned()));
            }
            return self.validate(configured.to_owned());
        }

        let name = Path::new(argv0)
            .file_name()
            .filter(|name| HarnessName::from_basename(name).is_some())
            .ok_or_else(|| LaunchError::UnknownHarness(argv0.to_owned()))?;
        let mut self_reference = None;
        for dir in path.into_iter().flat_map(env::split_paths) {
            let Ok(candidate) = path::absolute(dir.join(name)) else {
                continue;
            };
            match self.validate(candidate) {
                Ok(target) => return Ok(target),
                Err(error @ LaunchError::SelfReference(_)) => {
                    self_reference.get_or_insert(error);
                }
                Err(_) => {}
            }
        }
        Err(self_reference.unwrap_or_else(|| LaunchError::NotFound(PathBuf::from(name))))
    }

    fn validate(&self, path: PathBuf) -> Result<ResolvedTarget, LaunchError> {
        let metadata = fs::metadata(&path).map_err(|source| match source.kind() {
            io::ErrorKind::NotFound => LaunchError::NotFound(path.clone()),
            _ => LaunchError::Io {
                path: path.clone(),
                source,
            },
        })?;
        if FileIdentity::from(&metadata) == self.launcher {
            return Err(LaunchError::SelfReference(path));
        }
        if !metadata.is_file() {
            return Err(LaunchError::NotFile(path));
        }

        let name = CString::new(path.as_os_str().as_bytes()).map_err(|source| LaunchError::Io {
            path: path.clone(),
            source: io::Error::new(io::ErrorKind::InvalidInput, source),
        })?;
        // SAFETY: name is a live NUL-terminated path. Check execute access as the effective user.
        if unsafe { faccessat(AT_FDCWD, name.as_ptr(), X_OK, AT_EACCESS) } != 0 {
            let source = io::Error::last_os_error();
            return Err(match source.kind() {
                io::ErrorKind::PermissionDenied => LaunchError::NotExecutable(path),
                _ => LaunchError::Io { path, source },
            });
        }
        Ok(ResolvedTarget(path))
    }
}
