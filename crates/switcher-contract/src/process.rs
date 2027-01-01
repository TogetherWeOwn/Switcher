//! Compare commands that ultimately run the `switcher-contract-fixture` binary.

use crate::{compare_bytes, ByteDifference, TIMEOUT};
use std::ffi::{c_char, c_int, c_short, c_ulong, CStr, OsStr};
use std::fs::{File, OpenOptions};
use std::io::{self, BufRead, BufReader, Read, Write};
use std::num::NonZeroU32;
use std::os::fd::AsRawFd;
use std::os::unix::ffi::OsStrExt;
use std::os::unix::fs::OpenOptionsExt;
use std::os::unix::process::CommandExt;
use std::path::Path;
use std::process::{Child, Command, ExitStatus, Stdio};
use std::thread;
use std::time::{Duration, Instant};

const SIGTERM: c_int = 15;
const SIGKILL: c_int = 9;
const O_NOCTTY: c_int = 0o400;
const POLLIN: c_short = 1;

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

#[derive(Clone, Copy, Debug)]
pub enum ProcessCase {
    BinaryPipe,
    EarlyEof,
    TerminalEof,
    Cancel,
}

#[derive(Debug)]
pub struct ProcessObservation {
    pub pid: NonZeroU32,
    pub caller_pid: u32,
    pub stdin_is_terminal: bool,
    pub stdout: Vec<u8>,
    pub stderr: Vec<u8>,
    pub status: ExitStatus,
}

#[derive(Debug, PartialEq, Eq)]
pub enum ProcessDifference {
    PidPreserved {
        direct: bool,
        candidate: bool,
    },
    StdinIsTerminal {
        direct: bool,
        candidate: bool,
    },
    Stdout(ByteDifference),
    Stderr(ByteDifference),
    ExitStatus {
        direct: ExitStatus,
        candidate: ExitStatus,
    },
}

impl ProcessCase {
    /// Append the probe argument and run the command in `cwd` with fixture I/O.
    /// The caller sets up executable resolution and any environment overrides.
    pub fn observe(self, mut command: Command, cwd: &Path) -> io::Result<ProcessObservation> {
        command
            .arg(OsStr::from_bytes(b"raw\xff"))
            .current_dir(cwd)
            .stdout(Stdio::piped())
            .stderr(Stdio::piped())
            .process_group(0);

        let mut terminal = if matches!(self, Self::TerminalEof) {
            let (master, slave) = open_terminal()?;
            command.stdin(slave);
            Some(master)
        } else {
            command.stdin(Stdio::piped());
            None
        };

        let mut child = RunningChild {
            child: command.spawn()?,
            complete: false,
        };
        // Release the parent's copy of the PTY slave.
        drop(command);
        let deadline = Instant::now() + TIMEOUT;
        let caller_pid = child.child.id();
        let mut stdin = child.child.stdin.take();
        if matches!(self, Self::EarlyEof) {
            drop(stdin.take());
        }
        let mut stdout = BufReader::new(TimedReader(child.child.stdout.take().unwrap(), deadline));
        let mut stderr = TimedReader(child.child.stderr.take().unwrap(), deadline);

        thread::scope(|scope| {
            let stderr = scope.spawn(|| read_all(&mut stderr));
            let (pid, stdin_is_terminal) = read_header(&mut stdout)?;
            let status = match self {
                Self::Cancel => {
                    signal(caller_pid as c_int, SIGTERM)?;
                    // Keep the pipe open until the caller dies. A surviving target
                    // will then see EOF and emit the completion bytes.
                    let status = child.wait(deadline)?;
                    drop(stdin);
                    Some(status)
                }
                Self::BinaryPipe => {
                    stdin.unwrap().write_all(&(0..=255).collect::<Vec<_>>())?;
                    None
                }
                Self::EarlyEof => None,
                Self::TerminalEof => {
                    terminal.as_mut().unwrap().write_all(b"\x04")?;
                    None
                }
            };
            let stdout = read_all(&mut stdout)?;
            let stderr = stderr.join().unwrap()?;
            let status = match status {
                Some(status) => status,
                None => child.wait(deadline)?,
            };
            child.complete = true;
            Ok(ProcessObservation {
                pid,
                caller_pid,
                stdin_is_terminal,
                stdout,
                stderr,
                status,
            })
        })
    }

    /// Run the same case through the direct command and the candidate launcher.
    /// A capture failure is an I/O error. Completed runs report each differing field.
    pub fn compare(
        self,
        direct: Command,
        candidate: Command,
        cwd: &Path,
    ) -> io::Result<Vec<ProcessDifference>> {
        let direct = self.observe(direct, cwd)?;
        let candidate = self.observe(candidate, cwd)?;
        let mut differences = Vec::new();
        let direct_pid = direct.pid.get() == direct.caller_pid;
        let candidate_pid = candidate.pid.get() == candidate.caller_pid;
        if direct_pid != candidate_pid {
            differences.push(ProcessDifference::PidPreserved {
                direct: direct_pid,
                candidate: candidate_pid,
            });
        }
        if direct.stdin_is_terminal != candidate.stdin_is_terminal {
            differences.push(ProcessDifference::StdinIsTerminal {
                direct: direct.stdin_is_terminal,
                candidate: candidate.stdin_is_terminal,
            });
        }
        if let Some(diff) = compare_bytes(&direct.stdout, &candidate.stdout) {
            differences.push(ProcessDifference::Stdout(diff));
        }
        if let Some(diff) = compare_bytes(&direct.stderr, &candidate.stderr) {
            differences.push(ProcessDifference::Stderr(diff));
        }
        if direct.status != candidate.status {
            differences.push(ProcessDifference::ExitStatus {
                direct: direct.status,
                candidate: candidate.status,
            });
        }
        Ok(differences)
    }
}

fn open_terminal() -> io::Result<(File, File)> {
    let open = |path: &Path| {
        OpenOptions::new()
            .read(true)
            .write(true)
            .custom_flags(O_NOCTTY)
            .open(path)
    };
    let master = open(Path::new("/dev/ptmx"))?;
    let fd = master.as_raw_fd();
    let mut name = [0; 128];
    // SAFETY: fd is an open PTY master. name is writable for the supplied length.
    unsafe {
        if grantpt(fd) != 0 || unlockpt(fd) != 0 {
            return Err(io::Error::last_os_error());
        }
        let error = ptsname_r(fd, name.as_mut_ptr(), name.len());
        if error != 0 {
            return Err(io::Error::from_raw_os_error(error));
        }
    }
    // SAFETY: ptsname_r succeeded and wrote a NUL-terminated pathname.
    let slave_path = unsafe { CStr::from_ptr(name.as_ptr()) };
    let slave = open(Path::new(OsStr::from_bytes(slave_path.to_bytes())))?;
    Ok((master, slave))
}

fn read_header(reader: &mut impl BufRead) -> io::Result<(NonZeroU32, bool)> {
    let mut line = String::new();
    reader.take(32).read_line(&mut line)?;
    let invalid = || io::Error::new(io::ErrorKind::InvalidData, "invalid fixture PID/TTY header");
    let (pid, tty) = line
        .strip_suffix('\n')
        .and_then(|line| line.split_once(' '))
        .ok_or_else(invalid)?;
    let pid = pid.parse().map_err(|_| invalid())?;
    let tty = match tty {
        "0" => false,
        "1" => true,
        _ => return Err(invalid()),
    };
    Ok((pid, tty))
}

fn read_all(reader: &mut impl Read) -> io::Result<Vec<u8>> {
    let mut bytes = Vec::new();
    reader.read_to_end(&mut bytes)?;
    Ok(bytes)
}

struct TimedReader<R>(R, Instant);

impl<R: Read + AsRawFd> Read for TimedReader<R> {
    fn read(&mut self, buf: &mut [u8]) -> io::Result<usize> {
        let mut fd = PollFd {
            fd: self.0.as_raw_fd(),
            events: POLLIN,
            revents: 0,
        };
        loop {
            let remaining = self.1.saturating_duration_since(Instant::now());
            if remaining.is_zero() {
                return Err(io::Error::new(io::ErrorKind::TimedOut, "fixture output"));
            }
            // SAFETY: fd is initialized and valid for exactly one poll entry.
            let ready = unsafe { poll(&mut fd, 1, remaining.as_millis() as c_int + 1) };
            if ready > 0 {
                return self.0.read(buf);
            }
            if ready < 0 {
                let error = io::Error::last_os_error();
                if error.kind() != io::ErrorKind::Interrupted {
                    return Err(error);
                }
            }
        }
    }
}

struct RunningChild {
    child: Child,
    complete: bool,
}

impl RunningChild {
    fn wait(&mut self, deadline: Instant) -> io::Result<ExitStatus> {
        loop {
            if let Some(status) = self.child.try_wait()? {
                return Ok(status);
            }
            if Instant::now() >= deadline {
                return Err(io::Error::new(io::ErrorKind::TimedOut, "fixture exit"));
            }
            thread::sleep(Duration::from_millis(1));
        }
    }
}

impl Drop for RunningChild {
    fn drop(&mut self) {
        if !self.complete {
            let _ = signal(-(self.child.id() as c_int), SIGKILL);
            let _ = self.child.wait();
        }
    }
}

fn signal(pid: c_int, signal: c_int) -> io::Result<()> {
    // SAFETY: pid selects the launched child or its dedicated process group.
    if unsafe { kill(pid, signal) } == 0 {
        Ok(())
    } else {
        Err(io::Error::last_os_error())
    }
}
