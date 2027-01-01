//! Official CLI probes and the passive agy status-line payload.
use serde_json::Value;
use std::collections::BTreeMap;
use std::io;
use std::path::Path;
use std::process::{Command, Output};
use switcher_domain::{AccountId, Observation, Percent, Timestamp};
use switcher_launch::ResolvedTarget;

fn invalid() -> io::Error {
    io::Error::new(
        io::ErrorKind::InvalidData,
        "invalid Antigravity observation",
    )
}

fn probe(target: &ResolvedTarget, home: Option<&Path>, args: [&str; 2]) -> io::Result<Output> {
    use std::io::Read;
    use std::process::Stdio;
    use std::thread;
    use std::time::{Duration, Instant};

    let mut cmd = Command::new(target.path());
    if let Some(home) = home {
        cmd.env("HOME", home)
            .env("GEMINI_HOME", home.join(".gemini"));
    }
    let mut child = cmd
        .args(args)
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
        let deadline = Instant::now() + Duration::from_secs(10);
        let status = loop {
            if let Some(status) = child.try_wait()? {
                break status;
            }
            if Instant::now() >= deadline {
                let _ = child.kill();
                let _ = child.wait();
                return Err(io::Error::new(
                    io::ErrorKind::TimedOut,
                    "Antigravity probe timed out",
                ));
            }
            thread::sleep(Duration::from_millis(10));
        };
        Ok(Output {
            status,
            stdout: out_handle.join().unwrap_or_default(),
            stderr: err_handle.join().unwrap_or_default(),
        })
    })
}

pub fn login_status(target: &ResolvedTarget) -> io::Result<Option<AccountId>> {
    login_in(target, None)
}

pub(crate) fn login_in(
    target: &ResolvedTarget,
    home: Option<&Path>,
) -> io::Result<Option<AccountId>> {
    let output = probe(target, home, ["login", "--status"])?;
    let login = parse_login(&output.stdout)?;
    if output.status.success() || (output.status.code() == Some(1) && login.is_none()) {
        Ok(login)
    } else {
        Err(io::Error::other("agy login status failed"))
    }
}

pub fn parse_login(bytes: &[u8]) -> io::Result<Option<AccountId>> {
    let raw = std::str::from_utf8(bytes).map_err(|_| invalid())?.trim();
    let account = |s: &str| AccountId::new(s.trim()).map(Some).map_err(|_| invalid());
    if raw.starts_with('{') {
        let v: Value = serde_json::from_slice(bytes).map_err(|_| invalid())?;
        if v["loggedIn"] == false
            || v["signedIn"] == false
            || v["authenticated"] == false
            || v["logged_in"] == false
        {
            return Ok(None);
        }
        return account(
            v["email"]
                .as_str()
                .or_else(|| v["accountId"].as_str())
                .ok_or_else(invalid)?,
        );
    }
    let lower = raw.to_ascii_lowercase();
    if lower.starts_with("not logged in")
        || lower.starts_with("not signed in")
        || lower.starts_with("signed out")
    {
        return Ok(None);
    }
    for prefix in [
        "logged in as ",
        "logged in as: ",
        "signed in as ",
        "signed in as: ",
        "authenticated as ",
        "email: ",
    ] {
        if lower.starts_with(prefix) {
            let email = raw[prefix.len()..]
                .split_whitespace()
                .next()
                .ok_or_else(invalid)?;
            if email.contains('@') {
                return account(email);
            }
        }
    }
    Err(invalid())
}

#[derive(Clone, Debug, Eq, PartialEq)]
pub struct Quota {
    pub used_percent: Percent,
    /// Keep the CLI's RFC 3339 value without guessing a timezone.
    pub reset_time: Option<String>,
    pub resets_at: Option<Timestamp>,
}

#[derive(Clone, Debug, Default, Eq, PartialEq)]
pub struct Group {
    pub five_hour: Observation<Quota>,
    pub weekly: Observation<Quota>,
}

#[derive(Clone, Debug, Default, Eq, PartialEq)]
pub struct Usage {
    pub gemini: Group,
    pub claude_gpt: Group,
    pub other: BTreeMap<String, Observation<Quota>>,
}

fn quota(bucket: &Value, at: Timestamp) -> Option<Quota> {
    if bucket["disabled"] == true {
        return None;
    }
    let used = if let Some(fraction) = bucket
        .get("remaining_fraction")
        .or_else(|| bucket.get("remainingFraction"))
    {
        let remaining = fraction.as_f64()?;
        if !(0.0..=1.0).contains(&remaining) {
            return None;
        }
        let rounded = ((1.0 - remaining) * 100.0).round() as u8;
        if remaining > 0.0 {
            rounded.min(99)
        } else {
            100
        }
    } else {
        let percent = bucket["used_percent"].as_f64()?;
        if !(0.0..=100.0).contains(&percent) {
            return None;
        }
        percent as u8
    };
    let reset_time = bucket["reset_time"]
        .as_str()
        .or_else(|| bucket["resetTime"].as_str())
        .filter(|s| !s.is_empty() && !s.starts_with("1970-01-01T00:00:00"))
        .map(String::from);
    let resets_at = bucket["resets_at"]
        .as_i64()
        .filter(|n| *n > 0)
        .or_else(|| {
            bucket["reset_in_seconds"]
                .as_i64()
                .filter(|n| *n > 0)
                .and_then(|n| at.0.checked_add(n))
        })
        .map(Timestamp);
    Some(Quota {
        used_percent: Percent::new(used).ok()?,
        reset_time,
        resets_at,
    })
}

impl Usage {
    /// Accept the usage command envelope, its groups, or a status-line quota map.
    pub fn parse(bytes: &[u8], at: Timestamp, antigravity_other_models: bool) -> io::Result<Self> {
        let root: Value = serde_json::from_slice(bytes).map_err(|_| invalid())?;
        if !root.is_object()
            || root.get("status").is_some_and(|s| s != "SUCCESS")
            || root["product"]
                .as_str()
                .is_some_and(|s| !s.eq_ignore_ascii_case("antigravity"))
        {
            return Err(invalid());
        }
        let data = if let Some(command) = root.get("command") {
            if command["name"] != "usage" || !command["data"].is_object() {
                return Err(invalid());
            }
            &command["data"]
        } else {
            &root
        };
        let mut usage = Self::default();
        let mut add = |group: &str, id: &str, bucket: &Value| {
            let Some(value) = quota(bucket, at) else {
                return;
            };
            let observation = Observation::Current {
                value,
                observed_at: at,
            };
            let name = group.to_ascii_lowercase();
            let key = id.to_ascii_lowercase();
            let family = if name.is_empty() { &key } else { &name };
            let window = bucket["window"]
                .as_str()
                .unwrap_or_else(|| key.rsplit('-').next().unwrap_or_default());
            let known = if family.starts_with("gemini") {
                Some(&mut usage.gemini)
            } else if ["claude", "gpt", "3p", "third", "c/g"]
                .iter()
                .any(|prefix| family.starts_with(prefix))
            {
                Some(&mut usage.claude_gpt)
            } else {
                None
            };
            match (known, window) {
                (Some(g), "5h" | "five_hour") => g.five_hour = observation,
                (Some(g), "weekly" | "seven_day") => g.weekly = observation,
                _ if antigravity_other_models
                    && !id.is_empty()
                    && !id.chars().any(char::is_control) =>
                {
                    usage.other.insert(id.into(), observation);
                }
                _ => (),
            }
        };
        if let Some(groups) = data.get("groups") {
            for group in groups.as_array().ok_or_else(invalid)? {
                let name = group["name"]
                    .as_str()
                    .or_else(|| group["displayName"].as_str())
                    .unwrap_or_default();
                if let Some(buckets) = group.get("buckets") {
                    for b in buckets.as_array().ok_or_else(invalid)? {
                        let id = b["id"]
                            .as_str()
                            .or_else(|| b["bucketId"].as_str())
                            .unwrap_or_default();
                        add(name, id, b);
                    }
                }
            }
        } else if let Some(map) = data.get("quota") {
            for (id, bucket) in map.as_object().ok_or_else(invalid)? {
                add("", id, bucket);
            }
        }
        Ok(usage)
    }

    pub fn status_line(&self) -> String {
        let format = |w: &Observation<Quota>| match w.parts() {
            Some((q, _)) => format!("{}%", 100 - q.used_percent.get()),
            None => "Unknown".into(),
        };
        let mut fields = Vec::new();
        for (name, group) in [("Gemini", &self.gemini), ("Claude/GPT", &self.claude_gpt)] {
            fields.push(format!(
                "{name} 5h {} weekly {}",
                format(&group.five_hour),
                format(&group.weekly)
            ));
        }
        for (id, window) in &self.other {
            fields.push(format!("{id} {}", format(window)));
        }
        format!("Remaining | {}", fields.join(" | "))
    }
}

pub(crate) fn usage_in(
    target: &ResolvedTarget,
    home: Option<&Path>,
    at: Timestamp,
    other: bool,
) -> io::Result<Usage> {
    let output = probe(target, home, ["usage", "--json"])?;
    if !output.status.success() {
        return Err(io::Error::other("agy usage failed"));
    }
    Usage::parse(&output.stdout, at, other)
}
