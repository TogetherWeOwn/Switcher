use crate::Provider;
use std::collections::BTreeMap;
use std::env;
use std::ffi::{c_char, c_int, CStr, CString, OsStr, OsString};
use std::fs::{self, Metadata, OpenOptions};
use std::io::{self, Read};
use std::os::unix::ffi::OsStrExt;
use std::os::unix::fs::{MetadataExt, OpenOptionsExt};
use std::os::unix::process::CommandExt;
use std::path::{self, Path, PathBuf};
use std::process::Command;

const DEFAULT_PATH: &str = "/usr/local/sbin:/usr/local/bin:/usr/sbin:/usr/bin:/sbin:/bin";

unsafe extern "C" {
    fn faccessat(dirfd: c_int, pathname: *const c_char, mode: c_int, flags: c_int) -> c_int;
}

#[derive(Debug, Default)]
pub struct EnvPatch(BTreeMap<OsString, Option<OsString>>);

impl EnvPatch {
    pub fn apply(&self, command: &mut Command) {
        for (key, value) in &self.0 {
            match value {
                Some(value) => command.env(key, value),
                None => command.env_remove(key),
            };
        }
    }

    pub fn set(&mut self, key: impl Into<OsString>, value: impl Into<OsString>) {
        self.0.insert(key.into(), Some(value.into()));
    }

    pub fn unset(&mut self, key: impl Into<OsString>) {
        self.0.insert(key.into(), None);
    }
}

pub fn replace_process(
    target: &Path,
    args: &[OsString],
    arg0: &OsStr,
    env: &EnvPatch,
) -> io::Error {
    let mut command = Command::new(target);
    command.args(args).arg0(arg0);
    env.apply(&mut command);
    command.exec()
}

fn id(m: &Metadata) -> (u64, u64) {
    (m.dev(), m.ino())
}

// On fallback /proc/self/exe is switcher, but PATH still contains the original
// shim. Reject both identities, including hard links and script interpreters.
#[derive(Clone, Copy)]
struct Launchers {
    binary: (u64, u64),
    shim: Option<(u64, u64)>,
}

impl Launchers {
    fn current() -> Result<Self, String> {
        let binary =
            id(&fs::metadata("/proc/self/exe").map_err(|e| format!("/proc/self/exe: {e}"))?);
        let shim = env::current_exe().ok().and_then(|exe| {
            let dir = exe.parent()?;
            if dir.ends_with("bin") {
                let path = dir.parent()?.join("lib/switcher/switcher-shim");
                if let Ok(meta) = path.metadata() {
                    return Some(id(&meta));
                }
            }
            dir.join("switcher-shim").metadata().ok().map(|m| id(&m))
        });
        Ok(Self { binary, shim })
    }

    fn contains(self, file: (u64, u64)) -> bool {
        file == self.binary || self.shim == Some(file)
    }
}

#[derive(Debug)]
enum TargetError {
    NotFound(PathBuf),
    SelfReference(PathBuf),
    NotRegularFile(PathBuf),
    NotExecutable(PathBuf),
    Io(PathBuf, io::Error),
}

impl TargetError {
    fn into_message(self) -> String {
        match self {
            Self::NotFound(path) => format!("harness target not found: {path:?}"),
            Self::SelfReference(path) => format!("harness target resolves to the shim: {path:?}"),
            Self::NotRegularFile(path) => format!("harness target is not a regular file: {path:?}"),
            Self::NotExecutable(path) => format!("harness target is not executable: {path:?}"),
            Self::Io(path, e) => format!("{path:?}: {e}"),
        }
    }
}

pub fn resolve_target(
    argv0: &OsStr,
    configured: Option<&Path>,
    path: Option<&OsStr>,
) -> Result<PathBuf, String> {
    let launcher = Launchers::current()?;
    if let Some(configured) = configured {
        if !configured.is_absolute() {
            return Err(format!("target path must be absolute: {configured:?}"));
        }
        return validate(launcher, configured.to_owned(), path).map_err(TargetError::into_message);
    }
    let Some(provider) = Provider::from_argv0(argv0) else {
        return Err(format!("unknown harness entry point {argv0:?}"));
    };
    let name = Path::new(argv0).file_name().unwrap();
    let alias = provider
        .spec()
        .shim_names
        .iter()
        .copied()
        .find(|candidate| OsStr::new(candidate) != name)
        .map(OsStr::new);
    search(launcher, name, alias, path)
}

fn search(
    launcher: Launchers,
    name: &OsStr,
    alias: Option<&OsStr>,
    path: Option<&OsStr>,
) -> Result<PathBuf, String> {
    let (mut self_ref, mut unusable) = (None, None);
    for basename in std::iter::once(name).chain(alias) {
        for dir in search_path(path) {
            let bytes = dir.as_os_str().as_bytes();
            let clean = dir.is_absolute()
                && (bytes == b"/"
                    || !bytes[1..]
                        .split(|&b| b == b'/')
                        .any(|part| matches!(part, b"" | b"." | b"..")));
            let mut candidate = dir.join(basename);
            if !clean {
                let Ok(absolute) = path::absolute(candidate) else {
                    continue;
                };
                candidate = absolute;
            }
            match validate(launcher, candidate, path) {
                Ok(target) => return Ok(target),
                Err(err @ TargetError::SelfReference(_)) => {
                    self_ref.get_or_insert(err);
                }
                Err(err @ (TargetError::NotRegularFile(_) | TargetError::NotExecutable(_))) => {
                    unusable.get_or_insert(err);
                }
                Err(_) => (),
            }
        }
    }
    Err(unusable
        .or(self_ref)
        .map(TargetError::into_message)
        .unwrap_or_else(|| format!("harness target not found: {name:?}")))
}

fn validate(
    launcher: Launchers,
    path: PathBuf,
    search: Option<&OsStr>,
) -> Result<PathBuf, TargetError> {
    let meta = fs::metadata(&path).map_err(|e| {
        if e.kind() == io::ErrorKind::NotFound {
            TargetError::NotFound(path.clone())
        } else {
            TargetError::Io(path.clone(), e)
        }
    })?;
    if launcher.contains(id(&meta)) {
        return Err(TargetError::SelfReference(path));
    }
    if !meta.is_file() {
        return Err(TargetError::NotRegularFile(path));
    }
    if let Err(e) = check_executable(&path) {
        return Err(if e.kind() == io::ErrorKind::PermissionDenied {
            TargetError::NotExecutable(path)
        } else {
            TargetError::Io(path, e)
        });
    }
    if script_interpreter(&path, search, launcher).is_some_and(|file| launcher.contains(file)) {
        return Err(TargetError::SelfReference(path));
    }
    Ok(path)
}

fn search_path(path: Option<&OsStr>) -> env::SplitPaths<'_> {
    env::split_paths(path.unwrap_or(OsStr::new(DEFAULT_PATH)))
}

fn check_executable(path: &Path) -> io::Result<()> {
    let bytes = path.as_os_str().as_bytes();
    let mut buf = [0u8; 512];
    let owned;
    let name = if bytes.len() < buf.len() {
        buf[..bytes.len()].copy_from_slice(bytes);
        CStr::from_bytes_with_nul(&buf[..=bytes.len()])
            .map_err(|e| io::Error::new(io::ErrorKind::InvalidInput, e))?
    } else {
        owned = CString::new(bytes).map_err(|e| io::Error::new(io::ErrorKind::InvalidInput, e))?;
        owned.as_c_str()
    };
    // SAFETY: name is a live NUL-terminated path; AT_FDCWD=-100, X_OK=1, AT_EACCESS=0x200.
    if unsafe { faccessat(-100, name.as_ptr(), 1, 0x200) } == 0 {
        Ok(())
    } else {
        Err(io::Error::last_os_error())
    }
}

fn script_interpreter(
    path: &Path,
    search: Option<&OsStr>,
    launcher: Launchers,
) -> Option<(u64, u64)> {
    let mut file = OpenOptions::new()
        .read(true)
        .custom_flags(0o4000)
        .open(path)
        .ok()?;
    let mut buf = [0u8; 256];
    let mut len = 0;
    while len < buf.len() {
        match file.read(&mut buf[len..]) {
            Ok(0) => break,
            Ok(n) => len += n,
            Err(e) if e.kind() == io::ErrorKind::Interrupted => continue,
            Err(_) => return None,
        }
        if len >= 2 && &buf[..2] != b"#!" {
            return None;
        }
    }
    if len < 2 {
        return None;
    }
    let line = buf[2..len].split(|&b| b == b'\n').next()?;
    let space = |b: &u8| matches!(b, b' ' | b'\t');
    let line = &line[line.iter().position(|b| !space(b))?..];
    let end = line.iter().position(space).unwrap_or(line.len());
    let interp = Path::new(OsStr::from_bytes(&line[..end]));
    let ident = id(&fs::metadata(interp).ok()?);
    if launcher.contains(ident)
        || !matches!(interp.as_os_str().as_bytes(), b"/usr/bin/env" | b"/bin/env")
    {
        return Some(ident);
    }
    let arg = &line[end..];
    let arg = &arg[arg.iter().position(|b| !space(b))?..=arg.iter().rposition(|b| !space(b))?];
    if arg.iter().any(space) || arg.starts_with(b"-") || arg.contains(&b'=') {
        return None;
    }
    let command = Path::new(OsStr::from_bytes(arg));
    let exec = |p: &Path| {
        let m = fs::metadata(p).ok()?;
        (m.is_file() && check_executable(p).is_ok()).then(|| id(&m))
    };
    if arg.contains(&b'/') {
        return exec(command);
    }
    search_path(search).find_map(|dir| exec(&dir.join(command)))
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn unset_path_searches_standard_linux_directories() {
        let launcher = Launchers::current().unwrap();
        let resolved = search(launcher, OsStr::new("sh"), None, None).unwrap();
        let expected_dirs = [
            "/usr/local/sbin",
            "/usr/local/bin",
            "/usr/sbin",
            "/usr/bin",
            "/sbin",
            "/bin",
        ];
        assert!(
            expected_dirs
                .iter()
                .any(|dir| resolved == Path::new(dir).join("sh")),
            "resolved={resolved:?}"
        );
        assert!(check_executable(&resolved).is_ok());
    }
}
