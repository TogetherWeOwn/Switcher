use crate::{battery, Battery, Clock, Reading, SysFs};
use serde_json::{json, Value};
use std::io::{self, Read};
use std::os::fd::AsRawFd;
use std::os::unix::process::CommandExt;
use std::path::PathBuf;
use std::process::{Child, ChildStdin, Command, Stdio};
use switcher_domain::{DurationSecs, Percent, Timestamp};
use switcher_state::{Result as StateResult, StateError, StateStore};

const INTENT_KEY: &str = "linux_awake_update_intent";
const UPDATE_GRACE: i64 = 120;

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum HoldDuration {
    Indefinite,
    For(DurationSecs),
    Until(Timestamp),
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct AwakeOptions {
    pub allow_display_sleep: bool,
    pub keep_on_lid_close: bool,
    /// When running on battery, release at or below this charge.
    pub battery_cutoff: Option<Percent>,
}

impl Default for AwakeOptions {
    fn default() -> Self {
        Self {
            allow_display_sleep: false,
            keep_on_lid_close: false,
            battery_cutoff: Percent::new(10).ok(),
        }
    }
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct HoldIntent {
    pub until: Option<Timestamp>,
    pub options: AwakeOptions,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum HoldEnd {
    Cancelled,
    Expired,
    BatteryCutoff,
    PlannedUpdate,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum InhibitError {
    PermissionDenied,
    Unavailable,
    StartupTimedOut,
    BackendFailed,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum AwakeState {
    Idle,
    Holding(HoldIntent),
    Released(HoldEnd),
    Failed(InhibitError),
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct AwakeStatus {
    pub state: AwakeState,
    pub battery: Reading<Battery>,
}

/// A guard must release its inhibitor when dropped.
pub trait Inhibitor {
    fn check(&mut self) -> Result<(), InhibitError>;
}

pub trait PowerBackend {
    type Guard: Inhibitor;
    fn acquire(&mut self, options: AwakeOptions) -> Result<Self::Guard, InhibitError>;
}

pub struct AwakeController<B: PowerBackend, F, C> {
    backend: B,
    fs: F,
    clock: C,
    guard: Option<B::Guard>,
    status: AwakeStatus,
}

impl<B: PowerBackend, F: SysFs, C: Clock> AwakeController<B, F, C> {
    pub fn new(backend: B, fs: F, clock: C) -> Self {
        Self {
            backend,
            fs,
            clock,
            guard: None,
            status: AwakeStatus {
                state: AwakeState::Idle,
                battery: Reading::Unavailable,
            },
        }
    }

    pub fn status(&self) -> AwakeStatus {
        self.status
    }

    pub fn start(&mut self, duration: HoldDuration, options: AwakeOptions) -> AwakeStatus {
        let now = self.clock.now();
        let until = match duration {
            HoldDuration::Indefinite => None,
            HoldDuration::For(duration) => Some(now.after(duration)),
            HoldDuration::Until(until) => Some(until),
        };
        self.start_intent(HoldIntent { until, options })
    }

    fn start_intent(&mut self, intent: HoldIntent) -> AwakeStatus {
        if let Some(reason) = self.end_reason(intent) {
            self.release(AwakeState::Released(reason));
        } else {
            match self.backend.acquire(intent.options) {
                Ok(guard) => {
                    self.guard = Some(guard);
                    self.status.state = AwakeState::Holding(intent);
                    return self.tick();
                }
                Err(error) => {
                    // A failed settings change leaves an already-held inhibitor in force.
                    if self.guard.is_some() {
                        return AwakeStatus {
                            state: AwakeState::Failed(error),
                            ..self.status
                        };
                    }
                    self.release(AwakeState::Failed(error));
                }
            }
        }
        self.status
    }

    /// Drive this from the application's timer and on resume or power events.
    pub fn tick(&mut self) -> AwakeStatus {
        if let AwakeState::Holding(intent) = self.status.state {
            if let Some(reason) = self.end_reason(intent) {
                self.release(AwakeState::Released(reason));
            } else if let Some(Err(error)) = self.guard.as_mut().map(Inhibitor::check) {
                self.release(AwakeState::Failed(error));
            }
        }
        self.status
    }

    pub fn cancel(&mut self) -> AwakeStatus {
        self.release(AwakeState::Released(HoldEnd::Cancelled));
        self.status
    }

    fn release(&mut self, state: AwakeState) {
        self.guard = None;
        self.status.state = state;
    }

    fn end_reason(&mut self, intent: HoldIntent) -> Option<HoldEnd> {
        if intent.until.is_some_and(|until| self.clock.now() >= until) {
            return Some(HoldEnd::Expired);
        }
        self.status.battery = battery(&self.fs);
        self.status
            .battery
            .value()
            .zip(intent.options.battery_cutoff)
            .filter(|(battery, floor)| battery.on_battery && battery.percent <= *floor)
            .map(|_| HoldEnd::BatteryCutoff)
    }

    /// Saves a one-shot intent, then releases the handle for a planned update.
    pub fn release_for_update(&mut self, state: &mut StateStore) -> StateResult<bool> {
        let AwakeState::Holding(intent) = self.tick().state else {
            return Ok(false);
        };
        state.set_setting(
            INTENT_KEY,
            json!({
                "saved_at": self.clock.now().0,
                "until": intent.until.map(|t| t.0),
                "allow_display_sleep": intent.options.allow_display_sleep,
                "keep_on_lid_close": intent.options.keep_on_lid_close,
                "battery_cutoff": intent.options.battery_cutoff.map(Percent::get),
            })
            .to_string(),
        )?;
        self.release(AwakeState::Released(HoldEnd::PlannedUpdate));
        Ok(true)
    }

    /// Consumes the update intent once. Start and quit normally without invoking this handoff.
    pub fn restore_after_update(&mut self, state: &mut StateStore) -> StateResult<AwakeStatus> {
        let settings = state.get_settings()?;
        let Some(raw) = settings.get(INTENT_KEY).filter(|s| !s.is_empty()) else {
            return Ok(self.status);
        };
        state.set_setting(INTENT_KEY, "")?;
        let value: Value = serde_json::from_str(raw).map_err(|_| invalid_intent())?;
        let saved = value["saved_at"].as_i64().ok_or_else(invalid_intent)?;
        if !(0..=UPDATE_GRACE).contains(&self.clock.now().0.saturating_sub(saved)) {
            return Ok(self.status);
        }
        let flag = |name| value[name].as_bool().ok_or_else(invalid_intent);
        let cutoff = value.get("battery_cutoff").ok_or_else(invalid_intent)?;
        let battery_cutoff = if cutoff.is_null() {
            None
        } else {
            Some(
                cutoff
                    .as_u64()
                    .and_then(|n| u8::try_from(n).ok())
                    .and_then(|n| Percent::new(n).ok())
                    .ok_or_else(invalid_intent)?,
            )
        };
        let until = value.get("until").ok_or_else(invalid_intent)?;
        let until = if until.is_null() {
            None
        } else {
            Some(Timestamp(until.as_i64().ok_or_else(invalid_intent)?))
        };
        Ok(self.start_intent(HoldIntent {
            until,
            options: AwakeOptions {
                allow_display_sleep: flag("allow_display_sleep")?,
                keep_on_lid_close: flag("keep_on_lid_close")?,
                battery_cutoff,
            },
        }))
    }
}

fn invalid_intent() -> StateError {
    StateError::Invalid("invalid keep-awake update intent")
}

/// The inhibit helper acknowledges acquisition, then holds until its stdin reaches EOF.
#[derive(Clone, Debug)]
pub struct SystemdInhibit {
    program: PathBuf,
}

impl Default for SystemdInhibit {
    fn default() -> Self {
        Self {
            program: PathBuf::from("systemd-inhibit"),
        }
    }
}

impl SystemdInhibit {
    pub fn at(program: impl Into<PathBuf>) -> Self {
        Self {
            program: program.into(),
        }
    }
}

pub struct SystemdGuard {
    child: Child,
    input: Option<ChildStdin>,
}

impl Inhibitor for SystemdGuard {
    fn check(&mut self) -> Result<(), InhibitError> {
        match self.child.try_wait() {
            Ok(None) => Ok(()),
            _ => Err(InhibitError::BackendFailed),
        }
    }
}

impl Drop for SystemdGuard {
    fn drop(&mut self) {
        // EOF also releases the lock when the owning process crashes or is killed.
        drop(self.input.take());
        let _ = self.child.wait();
    }
}

impl PowerBackend for SystemdInhibit {
    type Guard = SystemdGuard;

    fn acquire(&mut self, options: AwakeOptions) -> Result<Self::Guard, InhibitError> {
        let mut what = String::from("sleep");
        if !options.allow_display_sleep {
            what.push_str(":idle");
        }
        if options.keep_on_lid_close {
            what.push_str(":handle-lid-switch");
        }
        let mut child = Command::new(&self.program)
            .arg(format!("--what={what}"))
            .args([
                "--mode=block",
                "--who=Switcher",
                "--why=Keep awake",
                "/bin/sh",
                "-c",
                "printf R; exec /bin/cat >/dev/null",
            ])
            .env("LC_ALL", "C")
            .stdin(Stdio::piped())
            .stdout(Stdio::piped())
            .stderr(Stdio::piped())
            .process_group(0)
            .spawn()
            .map_err(|error| match error.kind() {
                io::ErrorKind::PermissionDenied => InhibitError::PermissionDenied,
                io::ErrorKind::NotFound => InhibitError::Unavailable,
                _ => InhibitError::BackendFailed,
            })?;
        let (Some(input), Some(mut output)) = (child.stdin.take(), child.stdout.take()) else {
            stop_child(&mut child);
            return Err(InhibitError::BackendFailed);
        };
        let mut poll_fd = libc::pollfd {
            fd: output.as_raw_fd(),
            events: libc::POLLIN,
            revents: 0,
        };
        // SAFETY: poll_fd points to one initialized entry for the live stdout descriptor.
        let ready = unsafe { libc::poll(&mut poll_fd, 1, 3000) };
        if ready <= 0 {
            drop(input);
            stop_child(&mut child);
            return Err(if ready == 0 {
                InhibitError::StartupTimedOut
            } else {
                InhibitError::BackendFailed
            });
        }
        let mut marker = [0];
        if output.read_exact(&mut marker).is_ok() && marker == *b"R" {
            return Ok(SystemdGuard {
                child,
                input: Some(input),
            });
        }
        drop(input);
        match child.try_wait() {
            Ok(Some(_)) => (),
            _ => stop_child(&mut child),
        }
        let mut diagnostic = String::new();
        if let Some(stderr) = child.stderr.take() {
            let _ = stderr.take(4096).read_to_string(&mut diagnostic);
        }
        let diagnostic = diagnostic.to_ascii_lowercase();
        Err(
            if [
                "access denied",
                "not authorized",
                "permission denied",
                "authentication required",
                "interactive authentication",
            ]
            .iter()
            .any(|part| diagnostic.contains(part))
            {
                InhibitError::PermissionDenied
            } else if [
                "failed to connect",
                "no such file",
                "not been booted",
                "serviceunknown",
            ]
            .iter()
            .any(|part| diagnostic.contains(part))
            {
                InhibitError::Unavailable
            } else {
                InhibitError::BackendFailed
            },
        )
    }
}

fn stop_child(child: &mut Child) {
    // SAFETY: the child owns this process group and has not been reaped.
    unsafe { libc::kill(-(child.id() as i32), libc::SIGKILL) };
    let _ = child.wait();
}
