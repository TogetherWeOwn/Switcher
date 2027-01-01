//! Parse only the fields needed for identity and quota. An auth check has no
//! implication for the availability or freshness of post-response windows.
use crate::profile::{atomic_write, Profile, CONFIG_DIR};
use serde_json::{json, Value};
use std::io::{self, Read, Write};
use std::path::{Path, PathBuf};
use std::process::Command;
use switcher_domain::{
    decide_on_observation, AccountRecord, Decision, LocalDayEnds, Percent, Provider, Timestamp,
    UsageWindow, WindowKind,
};
use switcher_launch::ResolvedTarget;
use switcher_state::{StateError, StateStore};

#[derive(Debug, Default, PartialEq, Eq)]
pub struct AuthStatus {
    pub logged_in: Option<bool>,
    pub account_id: Option<String>,
    pub email: Option<String>,
    pub plan: Option<String>,
    pub config_directory: Option<PathBuf>,
}

fn payload(bytes: &[u8]) -> io::Result<Value> {
    serde_json::from_slice::<Value>(bytes)
        .ok()
        .filter(Value::is_object)
        .ok_or_else(|| io::Error::new(io::ErrorKind::InvalidData, "invalid Claude output"))
}

pub fn parse_auth_status(bytes: &[u8]) -> io::Result<AuthStatus> {
    let v = payload(bytes)?;
    let field = |key: &str| {
        v[key]
            .as_str()
            .filter(|s| !s.trim().is_empty())
            .map(String::from)
    };
    Ok(AuthStatus {
        logged_in: v["loggedIn"].as_bool(),
        account_id: field("accountId"),
        email: field("email"),
        plan: field("plan").or_else(|| field("subscriptionType")),
        config_directory: field("configDirectory").map(PathBuf::from),
    })
}

pub fn auth_status(target: &ResolvedTarget, profile: &Profile) -> io::Result<AuthStatus> {
    let dir = profile.checked_dir(std::env::var_os(CONFIG_DIR).as_deref())?;
    let mut command = Command::new(target.path());
    if !matches!(profile, Profile::Native) {
        command.env(CONFIG_DIR, dir);
    }
    let output = run_bounded(
        command.args(["auth", "status", "--json"]),
        std::time::Duration::from_secs(10),
    )?;
    let status = parse_auth_status(&output.stdout)?;
    if !output.status.success()
        && !(output.status.code() == Some(1) && status.logged_in == Some(false))
    {
        return Err(io::Error::other("Claude auth status failed"));
    }
    Ok(status)
}

fn run_bounded(
    command: &mut Command,
    timeout: std::time::Duration,
) -> io::Result<std::process::Output> {
    use std::io::Read;
    use std::process::Stdio;
    use std::thread;
    use std::time::{Duration, Instant};

    let mut child = command
        .stdin(Stdio::null())
        .stdout(Stdio::piped())
        .stderr(Stdio::piped())
        .spawn()?;
    let mut stdout_pipe = child.stdout.take().expect("piped stdout");
    let mut stderr_pipe = child.stderr.take().expect("piped stderr");
    thread::scope(|scope| {
        let out_handle = scope.spawn(move || {
            let mut buf = Vec::new();
            let _ = stdout_pipe.read_to_end(&mut buf);
            buf
        });
        let err_handle = scope.spawn(move || {
            let mut buf = Vec::new();
            let _ = stderr_pipe.read_to_end(&mut buf);
            buf
        });
        let deadline = Instant::now() + timeout;
        let status = loop {
            if let Some(status) = child.try_wait()? {
                break status;
            }
            if Instant::now() >= deadline {
                let _ = child.kill();
                let _ = child.wait();
                return Err(io::Error::new(
                    io::ErrorKind::TimedOut,
                    "Claude auth status timed out",
                ));
            }
            thread::sleep(Duration::from_millis(10));
        };
        Ok(std::process::Output {
            status,
            stdout: out_handle.join().unwrap_or_default(),
            stderr: err_handle.join().unwrap_or_default(),
        })
    })
}

#[derive(Debug, Default, PartialEq, Eq)]
pub struct Windows {
    pub five_hour: Option<UsageWindow>,
    pub seven_day: Option<UsageWindow>,
    pub fable: Option<UsageWindow>,
}

impl Windows {
    pub fn parse(bytes: &[u8]) -> io::Result<Self> {
        let v = payload(bytes)?;
        let limits = v.get("rate_limits").unwrap_or(&v);
        let window = |key: &str, kind| {
            let w = &limits[key];
            let percent = w["used_percentage"].as_f64()?;
            if !(0.0..=100.0).contains(&percent) {
                return None;
            }
            // Never round a partially used bucket up to exhaustion.
            Some(UsageWindow {
                kind,
                used_percent: Percent::new(percent as u8).ok()?,
                resets_at: w["resets_at"].as_i64().map(Timestamp),
            })
        };
        Ok(Self {
            five_hour: window("five_hour", WindowKind::Session),
            seven_day: window("seven_day", WindowKind::Weekly),
            fable: window("fable", WindowKind::Fable)
                .or_else(|| window("seven_day_fable", WindowKind::Fable)),
        })
    }

    /// The caller associates the emitting session with its observed account.
    /// Ignore stale generations and startup ticks without measurements.
    pub fn record(
        &self,
        store: &mut StateStore,
        account: &AccountRecord,
        at: Timestamp,
        ends: &LocalDayEnds,
    ) -> Result<Option<Decision>, StateError> {
        let known: Vec<_> = [&self.five_hour, &self.seven_day, &self.fable]
            .into_iter()
            .flatten()
            .cloned()
            .collect();
        if known.is_empty() {
            return Ok(None);
        }
        let state = store.load_provider_state(Provider::Claude)?;
        if state.account(&account.id).is_none()
            || !store.record_observation(&account.id, account.account_revision, &known, at)?
        {
            return Ok(None);
        }
        let current = store.load_provider_state(Provider::Claude)?;
        Ok(Some(decide_on_observation(&current, at, ends)))
    }

    fn save(&self, path: &Path) -> io::Result<()> {
        let encode = |w: &Option<UsageWindow>| {
            w.as_ref().map(|w| {
                json!({
                    "used_percentage": w.used_percent.get(),
                    "resets_at": w.resets_at.map(|t| t.0),
                })
            })
        };
        let snapshot = json!({"rate_limits": {
            "five_hour": encode(&self.five_hour),
            "seven_day": encode(&self.seven_day),
            "fable": encode(&self.fable),
        }});
        atomic_write(path, &serde_json::to_vec(&snapshot)?)
    }
}

/// A failed or oversized observation must not break the user's own hook.
/// Only the sanitized windows are persisted, never the raw session payload.
pub fn filter_status_line(
    path: &Path,
    mut input: impl Read,
    mut output: impl Write,
) -> io::Result<()> {
    const LIMIT: u64 = 256 * 1024;
    let mut bytes = Vec::new();
    input.by_ref().take(LIMIT + 1).read_to_end(&mut bytes)?;
    if bytes.len() as u64 <= LIMIT {
        if let Ok(windows) = Windows::parse(&bytes) {
            let _ = windows.save(path);
        }
    }
    output.write_all(&bytes)?;
    io::copy(&mut input, &mut output)?;
    Ok(())
}
