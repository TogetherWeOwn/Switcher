use serde_json::Value;
use std::ffi::{c_char, c_int, c_short, c_ulong, CStr, OsStr};
use std::fs::{self, File, OpenOptions};
use std::io::{self, BufRead, BufReader, Read, Write};
use std::os::fd::AsRawFd;
use std::os::unix::ffi::OsStrExt;
use std::os::unix::fs::{symlink, OpenOptionsExt, PermissionsExt};
use std::os::unix::process::{CommandExt, ExitStatusExt};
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
        if self.dir.join("offline-codex").exists() {
            command.env("SWITCHER_CODEX_BIN", self.dir.join("offline-codex"));
        }
        if self.dir.join("release-key").exists() {
            command
                .env("SWITCHER_UPDATE_KEY", self.dir.join("release-key"))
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
            .unwrap_or_else(|| panic!("expected addr: {ready}"))
            .into();
        let parsed: std::net::SocketAddr = self
            .addr
            .parse()
            .unwrap_or_else(|e| panic!("invalid listening addr {:?}: {e}", self.addr));
        assert!(parsed.ip().is_loopback() && parsed.port() != 0);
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
        assert_eq!(
            value.get("error").is_some_and(Value::is_string),
            code != 0,
            "{value}"
        );
        value
    }

    pub fn ok(&self, args: &[&str]) -> Value {
        self.cli(args, "", 0)
    }

    #[allow(dead_code)]
    pub fn compare_shim(&self) {
        let shim = self.dir.join("codex");
        symlink(BIN, &shim).unwrap();
        self.compare_shim_binary(&shim);
    }

    /// Return the compiled probe for further environment comparisons.
    pub fn compare_shim_binary(&self, shim: &Path) -> PathBuf {
        let (fixture, src) = (self.dir.join("fixture"), self.dir.join("fixture.rs"));
        fs::write(&src, FIXTURE_SRC).unwrap();
        assert!(Command::new(option_env!("RUSTC").unwrap_or("rustc"))
            .args(["--edition=2021"])
            .arg(&src)
            .arg("-o")
            .arg(&fixture)
            .status()
            .unwrap()
            .success());
        for case in 0..4u8 {
            let direct = observe(case, Command::new(&fixture), &self.dir).unwrap();
            let (same_pid, tty, stdout, stderr, status) = &direct;
            assert!(*same_pid, "case {case}");
            assert_eq!(*tty, case == 2, "case {case}");
            if case == 3 {
                assert_eq!(status.signal(), Some(15));
                assert!(stdout.is_empty() && stderr.is_empty());
            } else {
                let mut expected = Vec::new();
                if case == 0 {
                    expected.extend(0..=255);
                }
                expected.extend_from_slice(b"raw\xff\0");
                expected.extend_from_slice(self.dir.as_os_str().as_bytes());
                expected.push(0);
                assert_eq!(stdout, &expected, "case {case}");
                assert_eq!(stderr, b"\xff\0", "case {case}");
                assert_eq!(status.code(), Some(37), "case {case}");
            }
            let mut cand = Command::new(shim);
            cand.env_clear()
                .env("SWITCHER_SHIM_TARGET", &fixture)
                .env("SWITCHER_STATE_DB", self.dir.join("state.db"))
                .env("SWITCHER_ADDR", &self.addr);
            let got = observe(case, cand, &self.dir).unwrap();
            assert_eq!(direct, got, "case {case}");
        }
        let real = self.dir.join("real");
        fs::create_dir(&real).unwrap();
        symlink(&fixture, real.join(shim.file_name().unwrap())).unwrap();
        let output = Command::new(shim)
            .env_clear()
            .env("SWITCHER_STATE_DB", self.dir.join("state.db"))
            .env("PATH", real)
            .args(["--help", "--json", "--version", "--addr", "bogus"])
            .output()
            .unwrap();
        assert!(output.status.success(), "{output:?}");
        assert!(output.stderr.is_empty(), "{output:?}");
        assert_eq!(output.stdout, b"--help\0--json\0--version\0--addr\0bogus\0");
        fixture
    }
}

#[allow(dead_code)]
const FIXTURE_SRC: &str = r#"
use std::{env, io::{self, IsTerminal, Read, Write}, os::unix::ffi::OsStrExt, process::ExitCode};
fn main() -> io::Result<ExitCode> {
    let arg = env::args_os().nth(1).expect("probe arg");
    let mut out = io::stdout().lock();
    if arg == "--help" {
        for arg in env::args_os().skip(1) {
            out.write_all(arg.as_bytes())?;
            out.write_all(b"\0")?;
        }
        return Ok(ExitCode::SUCCESS);
    }
    if arg == "--dump-env" {
        // Environment order is unspecified. Preserve duplicate entries and raw bytes.
        let mut vars: Vec<_> = env::vars_os().collect();
        vars.sort();
        for (key, value) in vars {
            out.write_all(key.as_bytes())?;
            out.write_all(b"=")?;
            out.write_all(value.as_bytes())?;
            out.write_all(b"\0")?;
        }
        return Ok(ExitCode::SUCCESS);
    }
    writeln!(out, "{} {}", std::process::id(), u8::from(io::stdin().is_terminal()))?;
    out.flush()?;
    let mut input = Vec::new();
    io::stdin().read_to_end(&mut input)?;
    for chunk in [input.as_slice(), arg.as_bytes(), b"\0", env::current_dir()?.as_os_str().as_bytes(), b"\0"] {
        out.write_all(chunk)?;
    }
    io::stderr().lock().write_all(b"\xff\0")?;
    Ok(ExitCode::from(37))
}
"#;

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

#[allow(dead_code)]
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
        let slave = CStr::from_ptr(name.as_ptr());
        Ok((
            master,
            open(Path::new(OsStr::from_bytes(slave.to_bytes())))?,
        ))
    }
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

struct Guard(Option<Child>);

impl Guard {
    fn child_mut(&mut self) -> &mut Child {
        self.0.as_mut().expect("child already reaped")
    }

    fn try_wait(&mut self) -> io::Result<Option<ExitStatus>> {
        let Some(child) = self.0.as_mut() else {
            return Ok(None);
        };
        if let Some(status) = child.try_wait()? {
            self.0 = None;
            return Ok(Some(status));
        }
        Ok(None)
    }
}

impl Drop for Guard {
    fn drop(&mut self) {
        if let Some(mut child) = self.0.take() {
            // SAFETY: child owns its process group and has not been reaped yet.
            unsafe { kill(-(child.id() as c_int), 9) };
            let _ = child.wait();
        }
    }
}

#[allow(dead_code)]
type Obs = (bool, bool, Vec<u8>, Vec<u8>, ExitStatus);

#[allow(dead_code)]
fn observe(case: u8, mut cmd: Command, cwd: &Path) -> io::Result<Obs> {
    cmd.arg(OsStr::from_bytes(b"raw\xff"))
        .current_dir(cwd)
        .stdout(Stdio::piped())
        .stderr(Stdio::piped())
        .process_group(0);
    let mut pty = if case == 2 {
        let (m, s) = open_pty()?;
        cmd.stdin(s);
        Some(m)
    } else {
        cmd.stdin(Stdio::piped());
        None
    };
    let mut child = Guard(Some(cmd.spawn()?));
    drop(cmd);
    let deadline = Instant::now() + Duration::from_secs(5);
    let caller_pid = child.child_mut().id();
    let mut stdin = child.child_mut().stdin.take();
    if case == 1 {
        drop(stdin.take());
    }
    let mut out = BufReader::new(Timed(child.child_mut().stdout.take().unwrap(), deadline));
    let mut err = Timed(child.child_mut().stderr.take().unwrap(), deadline);
    thread::scope(|s| {
        let err_h = s.spawn(|| {
            let mut v = Vec::new();
            err.read_to_end(&mut v)?;
            Ok::<_, io::Error>(v)
        });
        let mut hdr = String::new();
        out.by_ref().take(32).read_line(&mut hdr)?;
        let (pid_s, tty_s) = hdr.trim_end().split_once(' ').unwrap();
        let (same_pid, tty) = (pid_s.parse::<u32>().unwrap() == caller_pid, tty_s == "1");
        let wait = |c: &mut Guard| -> io::Result<ExitStatus> {
            while Instant::now() < deadline {
                if let Some(st) = c.try_wait()? {
                    return Ok(st);
                }
                thread::sleep(Duration::from_millis(1));
            }
            Err(io::Error::new(io::ErrorKind::TimedOut, "fixture exit"))
        };
        match case {
            3 => {
                // SAFETY: caller_pid is the spawned child's pid.
                unsafe { kill(caller_pid as c_int, 15) };
            }
            0 => {
                stdin
                    .take()
                    .unwrap()
                    .write_all(&(0..=255).collect::<Vec<_>>())?;
            }
            2 => {
                pty.as_mut().unwrap().write_all(b"\x04")?;
            }
            _ => (),
        }
        let mut stdout = Vec::new();
        out.read_to_end(&mut stdout)?;
        let stderr = err_h.join().unwrap()?;
        drop(stdin);
        let status = wait(&mut child)?;
        Ok((same_pid, tty, stdout, stderr, status))
    })
}
