use crate::HarnessName;
use std::env;
use std::ffi::{c_char, c_int, CString, OsStr, OsString};
use std::fmt;
use std::fs::{self, Metadata, OpenOptions};
use std::io::{self, Read};
use std::os::unix::ffi::OsStrExt;
use std::os::unix::fs::{MetadataExt, OpenOptionsExt};
use std::path::{self, Path, PathBuf};

const AT_FDCWD: c_int = -100;
const AT_EACCESS: c_int = 0x200;
const X_OK: c_int = 1;
const O_NONBLOCK: c_int = 0o4000;
const DEFAULT_PATH: &str = "/usr/local/sbin:/usr/local/bin:/usr/sbin:/usr/bin:/sbin:/bin";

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
            return self.validate(configured.to_owned(), path);
        }

        let name = Path::new(argv0)
            .file_name()
            .filter(|name| HarnessName::from_basename(name).is_some())
            .ok_or_else(|| LaunchError::UnknownHarness(argv0.to_owned()))?;
        let alias = match name.as_bytes() {
            b"antigravity" => Some(OsStr::new("agy")),
            b"agy" => Some(OsStr::new("antigravity")),
            _ => None,
        };
        self.search(name, alias, path)
    }

    fn search(
        &self,
        name: &OsStr,
        alias: Option<&OsStr>,
        path: Option<&OsStr>,
    ) -> Result<ResolvedTarget, LaunchError> {
        let mut self_reference = None;
        let mut unusable = None;
        for basename in std::iter::once(name).chain(alias) {
            for dir in search_path(path) {
                let Ok(candidate) = path::absolute(dir.join(basename)) else {
                    continue;
                };
                match self.validate(candidate, path) {
                    Ok(target) => return Ok(target),
                    Err(error @ LaunchError::SelfReference(_)) => {
                        self_reference.get_or_insert(error);
                    }
                    Err(error @ (LaunchError::NotFile(_) | LaunchError::NotExecutable(_))) => {
                        unusable.get_or_insert(error);
                    }
                    Err(_) => {}
                }
            }
        }
        Err(unusable
            .or(self_reference)
            .unwrap_or_else(|| LaunchError::NotFound(PathBuf::from(name))))
    }

    fn validate(
        &self,
        path: PathBuf,
        search: Option<&OsStr>,
    ) -> Result<ResolvedTarget, LaunchError> {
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

        if let Err(source) = check_executable(&path) {
            return Err(match source.kind() {
                io::ErrorKind::PermissionDenied => LaunchError::NotExecutable(path),
                _ => LaunchError::Io { path, source },
            });
        }
        if script_interpreter(&path, search, self.launcher) == Some(self.launcher) {
            return Err(LaunchError::SelfReference(path));
        }
        Ok(ResolvedTarget(path))
    }
}

fn search_path(path: Option<&OsStr>) -> env::SplitPaths<'_> {
    env::split_paths(path.unwrap_or(OsStr::new(DEFAULT_PATH)))
}

fn check_executable(path: &Path) -> io::Result<()> {
    let name = CString::new(path.as_os_str().as_bytes())
        .map_err(|error| io::Error::new(io::ErrorKind::InvalidInput, error))?;
    // SAFETY: name is a live NUL-terminated path. Check execute access as the effective user.
    if unsafe { faccessat(AT_FDCWD, name.as_ptr(), X_OK, AT_EACCESS) } == 0 {
        Ok(())
    } else {
        Err(io::Error::last_os_error())
    }
}

fn script_interpreter(
    path: &Path,
    search: Option<&OsStr>,
    launcher: FileIdentity,
) -> Option<FileIdentity> {
    // Linux parses the shebang from the first 256 bytes. Execute-only files
    // can still be passed to exec when the prefix cannot be read.
    let mut prefix = Vec::new();
    OpenOptions::new()
        .read(true)
        .custom_flags(O_NONBLOCK)
        .open(path)
        .ok()?
        .take(256)
        .read_to_end(&mut prefix)
        .ok()?;
    let line = prefix.strip_prefix(b"#!")?.split(|&b| b == b'\n').next()?;
    let space = |b: &u8| matches!(b, b' ' | b'\t');
    let start = line.iter().position(|b| !space(b))?;
    let line = &line[start..];
    let end = line.iter().position(space).unwrap_or(line.len());
    let interpreter = Path::new(OsStr::from_bytes(&line[..end]));
    let identity = FileIdentity::from(&fs::metadata(interpreter).ok()?);
    if identity == launcher
        || !matches!(
            interpreter.as_os_str().as_bytes(),
            b"/usr/bin/env" | b"/bin/env"
        )
    {
        return Some(identity);
    }
    let arg = &line[end..];
    let first = arg.iter().position(|b| !space(b))?;
    let last = arg.iter().rposition(|b| !space(b))?;
    let arg = &arg[first..=last];
    if arg.iter().any(space) || arg.starts_with(b"-") || arg.contains(&b'=') {
        return None;
    }
    let command = Path::new(OsStr::from_bytes(arg));
    let executable = |path: &Path| {
        let metadata = fs::metadata(path).ok()?;
        (metadata.is_file() && check_executable(path).is_ok())
            .then(|| FileIdentity::from(&metadata))
    };
    if arg.contains(&b'/') {
        return executable(command);
    }
    search_path(search).find_map(|dir| executable(&dir.join(command)))
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn unset_path_searches_standard_linux_directories() {
        let resolver = TargetResolver::for_current_process().unwrap();
        let resolved = resolver.search(OsStr::new("sh"), None, None).unwrap();
        assert!(split_default_path_contains(resolved.path(), "sh"));
    }

    fn split_default_path_contains(target: &Path, name: &str) -> bool {
        [
            "/usr/local/sbin",
            "/usr/local/bin",
            "/usr/sbin",
            "/usr/bin",
            "/sbin",
            "/bin",
        ]
        .into_iter()
        .any(|dir| target == Path::new(dir).join(name))
    }
}
