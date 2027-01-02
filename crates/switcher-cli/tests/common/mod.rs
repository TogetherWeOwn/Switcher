use serde_json::Value;
use std::ffi::{c_char, c_int, c_short, c_ulong, CStr, OsStr};
use std::fs::{self, File, OpenOptions};
use std::io::{self, BufRead, BufReader, Read, Write};
use std::os::fd::AsRawFd;
use std::os::unix::ffi::OsStrExt;
use std::os::unix::fs::{symlink, OpenOptionsExt, PermissionsExt};
use std::os::unix::process::CommandExt;
use std::path::{Path, PathBuf};
use std::process::{Child, Command, ExitStatus, Stdio};
use std::thread;
use std::time::{Duration, Instant};

pub const BIN: &str = env!("CARGO_BIN_EXE_switcher");

pub struct Instance {
    pub dir: PathBuf,
    pub addr: String,
    service: Option<Child>,
}

impl Drop for Instance {
    fn drop(&mut self) {
        if let Some(mut child) = self.service.take() {
            let _ = child.kill();
            let _ = child.wait();
        }
        fs::remove_dir_all(&self.dir).unwrap();
    }
}

impl Instance {
    pub fn new(name: &str) -> Self {
        let mut instance = Self::empty(name);
        instance.start();
        instance
    }

    pub fn empty(name: &str) -> Self {
        let dir = std::env::temp_dir().join(format!("switcher-cli-{}-{name}", std::process::id()));
        fs::create_dir(&dir).unwrap();
        fs::set_permissions(&dir, fs::Permissions::from_mode(0o700)).unwrap();
        Self {
            dir,
            addr: String::new(),
            service: None,
        }
    }

    pub fn command(&self) -> Command {
        let mut command = Command::new(BIN);
        command
            .env_clear()
            .env("HOME", &self.dir)
            .env("SWITCHER_STATE_DB", self.dir.join("state.db"))
            .env("SWITCHER_ADDR", &self.addr)
            .current_dir(&self.dir);
        let mock = self.dir.join("offline-codex");
        if mock.exists() {
            command.env("SWITCHER_CODEX_BIN", mock);
        }
        let key = self.dir.join("release-key");
        if key.exists() {
            command
                .env("SWITCHER_UPDATE_KEY", key)
                .env("SWITCHER_UPDATE_DIR", self.dir.join("bundle"));
        }
        command
    }

    pub fn start(&mut self) {
        let mut child = self
            .command()
            .args(["serve", "--addr", "127.0.0.1:0", "--json"])
            .stdout(Stdio::piped())
            .spawn()
            .unwrap();
        let mut line = String::new();
        BufReader::new(child.stdout.take().unwrap())
            .read_line(&mut line)
            .unwrap();
        self.service = Some(child);
        let ready: Value = serde_json::from_str(&line)
            .unwrap_or_else(|e| panic!("invalid ready JSON {line:?}: {e}"));
        self.addr = ready["addr"]
            .as_str()
            .unwrap_or_else(|| panic!("expected listening addr, got: {ready}"))
            .into();
        assert_ne!(self.addr, "127.0.0.1:0");
    }

    pub fn stop(&mut self) {
        self.ok(&["quit", "--yes"]);
        assert!(self.service.take().unwrap().wait().unwrap().success());
    }

    pub fn cli(&self, args: &[&str], input: &str, code: i32) -> Value {
        let mut child = self
            .command()
            .args(args)
            .arg("--json")
            .stdin(Stdio::piped())
            .stdout(Stdio::piped())
            .stderr(Stdio::piped())
            .spawn()
            .unwrap();
        child
            .stdin
            .take()
            .unwrap()
            .write_all(input.as_bytes())
            .unwrap();
        let output = child.wait_with_output().unwrap();
        assert_eq!(output.status.code(), Some(code), "{args:?} {output:?}");
        assert!(output.stderr.is_empty(), "{output:?}");
        assert_eq!(output.stdout.iter().filter(|&&b| b == b'\n').count(), 1);
        let value: Value = serde_json::from_slice(&output.stdout).unwrap();
        assert_eq!(value.get("error").is_some(), code != 0);
        value
    }

    pub fn ok(&self, args: &[&str]) -> Value {
        self.cli(args, "", 0)
    }

    pub fn compare_shim(&self) {
        let fixture = self.dir.join("fixture");
        let src = self.dir.join("fixture.rs");
        fs::write(&src, FIXTURE_SRC).unwrap();
        assert!(Command::new(option_env!("RUSTC").unwrap_or("rustc"))
            .args(["--edition=2021"])
            .arg(&src)
            .arg("-o")
            .arg(&fixture)
            .status()
            .unwrap()
            .success());
        let shim = self.dir.join("codex");
        symlink(BIN, &shim).unwrap();
        for case in [
            Case::BinaryPipe,
            Case::EarlyEof,
            Case::TerminalEof,
            Case::Cancel,
        ] {
            let direct = observe(case, Command::new(&fixture), &self.dir).unwrap();
            let mut cand = Command::new(&shim);
            cand.env_clear()
                .env("SWITCHER_SHIM_TARGET", &fixture)
                .env("SWITCHER_STATE_DB", self.dir.join("state.db"))
                .env("SWITCHER_ADDR", &self.addr);
            let candidate = observe(case, cand, &self.dir).unwrap();
            assert_eq!(
                direct.pid == direct.caller_pid,
                candidate.pid == candidate.caller_pid,
                "{case:?} pid"
            );
            assert_eq!(direct.tty, candidate.tty, "{case:?} tty");
            assert_eq!(direct.stdout, candidate.stdout, "{case:?} stdout");
            assert_eq!(direct.stderr, candidate.stderr, "{case:?} stderr");
            assert_eq!(direct.status, candidate.status, "{case:?} status");
        }
        let real = self.dir.join("real");
        fs::create_dir(&real).unwrap();
        symlink("/bin/echo", real.join("codex")).unwrap();
        let output = Command::new(shim)
            .env_clear()
            .env("PATH", real)
            .args(["--help", "--json", "--version", "--addr", "bogus"])
            .output()
            .unwrap();
        assert!(output.status.success());
        assert_eq!(output.stdout, b"--help --json --version --addr bogus\n");
    }
}

const FIXTURE_SRC: &str = r#"
use std::{env, io::{self, IsTerminal, Read, Write}, os::unix::ffi::OsStrExt, process::ExitCode};
fn main() -> io::Result<ExitCode> {
    let mut args = env::args_os().skip(1);
    let arg = args.next().expect("probe arg");
    assert!(args.next().is_none());
    let cwd = env::current_dir()?;
    let mut out = io::stdout().lock();
    writeln!(out, "{} {}", std::process::id(), u8::from(io::stdin().is_terminal()))?;
    out.flush()?;
    let mut input = Vec::new();
    io::stdin().read_to_end(&mut input)?;
    out.write_all(&input)?;
    out.write_all(arg.as_bytes())?;
    out.write_all(b"\0")?;
    out.write_all(cwd.as_os_str().as_bytes())?;
    out.write_all(b"\0")?;
    out.flush()?;
    io::stderr().lock().write_all(b"\xff\0")?;
    Ok(ExitCode::from(37))
}
"#;

#[derive(Clone, Copy, Debug)]
enum Case {
    BinaryPipe,
    EarlyEof,
    TerminalEof,
    Cancel,
}

struct Obs {
    pid: u32,
    caller_pid: u32,
    tty: bool,
    stdout: Vec<u8>,
    stderr: Vec<u8>,
    status: ExitStatus,
}

#[repr(C)]
struct PollFd {
    fd: c_int,
    events: c_short,
    revents: c_short,
}

unsafe extern "C" {
    fn grantpt(fd: c_int) -> c_int;
    fn unlockpt(fd: c_int) -> c_int;
    fn ptsname_r(fd: c_int, buf: *mut c_char, len: usize) -> c_int;
    fn kill(pid: c_int, signal: c_int) -> c_int;
    fn poll(fds: *mut PollFd, count: c_ulong, timeout: c_int) -> c_int;
}

fn open_pty() -> io::Result<(File, File)> {
    let open = |p: &Path| {
        OpenOptions::new()
            .read(true)
            .write(true)
            .custom_flags(0o400)
            .open(p)
    };
    let master = open(Path::new("/dev/ptmx"))?;
    let mut name = [0; 128];
    // SAFETY: master is a valid PTY fd and name has 128 writable bytes.
    unsafe {
        if grantpt(master.as_raw_fd()) != 0 || unlockpt(master.as_raw_fd()) != 0 {
            return Err(io::Error::last_os_error());
        }
        let err = ptsname_r(master.as_raw_fd(), name.as_mut_ptr(), name.len());
        if err != 0 {
            return Err(io::Error::from_raw_os_error(err));
        }
    }
    // SAFETY: ptsname_r wrote a NUL-terminated path into name.
    let slave_path = unsafe { CStr::from_ptr(name.as_ptr()) };
    Ok((
        master,
        open(Path::new(OsStr::from_bytes(slave_path.to_bytes())))?,
    ))
}

struct Timed<R>(R, Instant);
impl<R: Read + AsRawFd> Read for Timed<R> {
    fn read(&mut self, buf: &mut [u8]) -> io::Result<usize> {
        let mut fd = PollFd {
            fd: self.0.as_raw_fd(),
            events: 1,
            revents: 0,
        };
        loop {
            let rem = self.1.saturating_duration_since(Instant::now());
            if rem.is_zero() {
                return Err(io::Error::new(io::ErrorKind::TimedOut, "fixture output"));
            }
            // SAFETY: fd points to one live PollFd entry.
            let ready = unsafe { poll(&mut fd, 1, rem.as_millis() as c_int + 1) };
            if ready > 0 {
                return self.0.read(buf);
            }
            if ready < 0 && io::Error::last_os_error().kind() != io::ErrorKind::Interrupted {
                return Err(io::Error::last_os_error());
            }
        }
    }
}

struct Guard(Child);
impl Drop for Guard {
    fn drop(&mut self) {
        // SAFETY: child owns its process group and has not been reaped yet.
        unsafe { kill(-(self.0.id() as c_int), 9) };
        let _ = self.0.wait();
    }
}

fn observe(case: Case, mut cmd: Command, cwd: &Path) -> io::Result<Obs> {
    cmd.arg(OsStr::from_bytes(b"raw\xff"))
        .current_dir(cwd)
        .stdout(Stdio::piped())
        .stderr(Stdio::piped())
        .process_group(0);
    let mut pty = if matches!(case, Case::TerminalEof) {
        let (m, s) = open_pty()?;
        cmd.stdin(s);
        Some(m)
    } else {
        cmd.stdin(Stdio::piped());
        None
    };
    let mut child = Guard(cmd.spawn()?);
    drop(cmd);
    let deadline = Instant::now() + Duration::from_secs(5);
    let caller_pid = child.0.id();
    let mut stdin = child.0.stdin.take();
    if matches!(case, Case::EarlyEof) {
        drop(stdin.take());
    }
    let mut out = BufReader::new(Timed(child.0.stdout.take().unwrap(), deadline));
    let mut err = Timed(child.0.stderr.take().unwrap(), deadline);
    thread::scope(|s| {
        let err_h = s.spawn(|| {
            let mut v = Vec::new();
            err.read_to_end(&mut v)?;
            Ok::<_, io::Error>(v)
        });
        let mut hdr = String::new();
        out.by_ref().take(32).read_line(&mut hdr)?;
        let (pid_s, tty_s) = hdr.trim_end().split_once(' ').unwrap();
        let (pid, tty) = (pid_s.parse().unwrap(), tty_s == "1");
        let wait = |c: &mut Guard| -> io::Result<ExitStatus> {
            loop {
                if let Some(st) = c.0.try_wait()? {
                    return Ok(st);
                }
                if Instant::now() >= deadline {
                    return Err(io::Error::new(io::ErrorKind::TimedOut, "fixture exit"));
                }
                thread::sleep(Duration::from_millis(1));
            }
        };
        let status = match case {
            Case::Cancel => {
                // SAFETY: caller_pid is the spawned child's pid.
                unsafe { kill(caller_pid as c_int, 15) };
                let st = wait(&mut child)?;
                drop(stdin);
                Some(st)
            }
            Case::BinaryPipe => {
                stdin.unwrap().write_all(&(0..=255).collect::<Vec<_>>())?;
                None
            }
            Case::EarlyEof => None,
            Case::TerminalEof => {
                pty.as_mut().unwrap().write_all(b"\x04")?;
                None
            }
        };
        let mut stdout = Vec::new();
        out.read_to_end(&mut stdout)?;
        let stderr = err_h.join().unwrap()?;
        let status = match status {
            Some(st) => st,
            None => wait(&mut child)?,
        };
        Ok(Obs {
            pid,
            caller_pid,
            tty,
            stdout,
            stderr,
            status,
        })
    })
}
