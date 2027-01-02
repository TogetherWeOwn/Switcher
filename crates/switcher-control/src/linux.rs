//! Linux keep-awake inhibitor and host/per-app load readings from /proc and /sys.
use crate::accounts::now;
use std::collections::{BTreeMap, HashMap};
use std::io::{self, Read};
use std::os::fd::AsRawFd;
use std::os::unix::process::CommandExt;
use std::path::Path;
use std::process::{Child, ChildStdin, Command, Stdio};
use std::time::{Duration, Instant};
use switcher_domain::{DurationSecs, Percent, Timestamp};

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(super) enum HoldDuration {
    Indefinite,
    For(DurationSecs),
    Until(Timestamp),
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(super) struct AwakeOptions {
    pub allow_display_sleep: bool,
    pub keep_on_lid_close: bool,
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
pub(super) struct HoldIntent {
    pub until: Option<Timestamp>,
    pub options: AwakeOptions,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(super) enum HoldEnd {
    Cancelled,
    Expired,
    BatteryCutoff,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(super) enum InhibitError {
    PermissionDenied,
    Unavailable,
    StartupTimedOut,
    BackendFailed,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(super) enum AwakeState {
    Idle,
    Holding(HoldIntent),
    Released(HoldEnd),
    Failed(InhibitError),
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(super) struct Battery {
    pub percent: Percent,
    pub on_battery: bool,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(super) struct AwakeStatus {
    pub state: AwakeState,
    pub battery: Option<Battery>,
}

struct SystemdGuard {
    child: Child,
    input: Option<ChildStdin>,
}

impl Drop for SystemdGuard {
    fn drop(&mut self) {
        drop(self.input.take());
        let _ = self.child.wait();
    }
}

pub(super) struct AwakeController {
    guard: Option<SystemdGuard>,
    status: AwakeStatus,
}

impl Default for AwakeController {
    fn default() -> Self {
        Self {
            guard: None,
            status: AwakeStatus {
                state: AwakeState::Idle,
                battery: None,
            },
        }
    }
}

impl AwakeController {
    pub(super) fn start(&mut self, duration: HoldDuration, options: AwakeOptions) -> AwakeStatus {
        let until = match duration {
            HoldDuration::Indefinite => None,
            HoldDuration::For(d) => Some(now().after(d)),
            HoldDuration::Until(u) => Some(u),
        };
        let intent = HoldIntent { until, options };
        if let Some(reason) = self.end_reason(intent) {
            self.release(AwakeState::Released(reason));
            return self.status;
        }
        match acquire_inhibit(intent.options) {
            Ok(guard) => {
                self.guard = Some(guard);
                self.status.state = AwakeState::Holding(intent);
                self.tick()
            }
            Err(error) => {
                if self.guard.is_some() {
                    return AwakeStatus {
                        state: AwakeState::Failed(error),
                        ..self.status
                    };
                }
                self.release(AwakeState::Failed(error));
                self.status
            }
        }
    }

    pub(super) fn tick(&mut self) -> AwakeStatus {
        if let AwakeState::Holding(intent) = self.status.state {
            if let Some(reason) = self.end_reason(intent) {
                self.release(AwakeState::Released(reason));
            } else if let Some(guard) = self.guard.as_mut() {
                if !matches!(guard.child.try_wait(), Ok(None)) {
                    self.release(AwakeState::Failed(InhibitError::BackendFailed));
                }
            }
        }
        self.status
    }

    pub(super) fn cancel(&mut self) -> AwakeStatus {
        self.release(AwakeState::Released(HoldEnd::Cancelled));
        self.status
    }

    fn release(&mut self, state: AwakeState) {
        self.guard = None;
        self.status.state = state;
    }

    fn end_reason(&mut self, intent: HoldIntent) -> Option<HoldEnd> {
        if intent.until.is_some_and(|until| now() >= until) {
            return Some(HoldEnd::Expired);
        }
        self.status.battery = read_battery();
        self.status
            .battery
            .zip(intent.options.battery_cutoff)
            .filter(|(b, floor)| b.on_battery && b.percent <= *floor)
            .map(|_| HoldEnd::BatteryCutoff)
    }
}

fn acquire_inhibit(options: AwakeOptions) -> Result<SystemdGuard, InhibitError> {
    let mut what = String::from("sleep");
    if !options.allow_display_sleep {
        what.push_str(":idle");
    }
    if options.keep_on_lid_close {
        what.push_str(":handle-lid-switch");
    }
    let mut child = Command::new("systemd-inhibit")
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
        .map_err(|e| match e.kind() {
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
    if !matches!(child.try_wait(), Ok(Some(_))) {
        stop_child(&mut child);
    }
    let mut diagnostic = String::new();
    if let Some(stderr) = child.stderr.take() {
        let _ = stderr.take(4096).read_to_string(&mut diagnostic);
    }
    let d = diagnostic.to_ascii_lowercase();
    Err(
        if [
            "access denied",
            "not authorized",
            "permission denied",
            "authentication required",
            "interactive authentication",
        ]
        .iter()
        .any(|p| d.contains(p))
        {
            InhibitError::PermissionDenied
        } else if [
            "failed to connect",
            "no such file",
            "not been booted",
            "serviceunknown",
        ]
        .iter()
        .any(|p| d.contains(p))
        {
            InhibitError::Unavailable
        } else {
            InhibitError::BackendFailed
        },
    )
}

fn stop_child(child: &mut Child) {
    // SAFETY: the child owns this process group and has not been reaped.
    unsafe { libc::kill(-(child.id() as i32), libc::SIGKILL) };
    let _ = child.wait();
}

pub(super) struct HostLoad {
    pub at: Timestamp,
    pub cpu_percent: Option<f64>,
    pub cores: Option<usize>,
    pub memory_percent: Option<f64>,
    pub gpu_percent: Option<Percent>,
}

#[derive(Default)]
pub(super) struct AppLoad {
    pub processes: usize,
    pub cpu_percent: Option<f64>,
    pub resident_bytes: u64,
    pub gpu_percent: Option<f64>,
}

#[derive(Clone, Copy)]
struct CpuTicks {
    busy: u64,
    total: u64,
    cores: usize,
}

struct ProcEntry {
    started: u64,
    ticks: u64,
    resident: u64,
    name: String,
}

#[derive(Default)]
struct AppSnapshot {
    cpu: Option<CpuTicks>,
    processes: HashMap<u32, ProcEntry>,
}

#[derive(Default)]
pub(super) struct MetricsReader {
    previous_cpu: Option<CpuTicks>,
    previous_apps: AppSnapshot,
}

impl MetricsReader {
    pub(super) fn sample_host(&mut self) -> HostLoad {
        self.previous_apps = AppSnapshot::default();
        self.read_host(now()).0
    }

    pub(super) fn sample_apps(&mut self) -> Option<BTreeMap<String, AppLoad>> {
        let (_, current_cpu) = self.read_host(now());
        let mut pids: Vec<_> = std::fs::read_dir("/proc")
            .ok()?
            .filter_map(|e| e.ok().map(|e| e.file_name()))
            .collect();
        pids.sort_unstable();
        let previous = &self.previous_apps;
        let mut current = AppSnapshot {
            cpu: current_cpu,
            processes: HashMap::new(),
        };
        let elapsed = current_cpu
            .zip(previous.cpu)
            .and_then(|(n, o)| n.total.checked_sub(o.total));
        // SAFETY: sysconf takes a constant selector and does not access caller memory.
        let page_size = u64::try_from(unsafe { libc::sysconf(libc::_SC_PAGESIZE) })
            .ok()
            .filter(|n| *n > 0)
            .unwrap_or(0);
        let mut apps: BTreeMap<String, AppLoad> = BTreeMap::new();
        for entry in pids {
            let Some(pid) = entry.to_str().and_then(|s| s.parse::<u32>().ok()) else {
                continue;
            };
            let root = Path::new("/proc").join(&entry);
            let Ok(stat) = std::fs::read_to_string(root.join("stat")) else {
                continue;
            };
            let Some(mut proc) = parse_process(&stat, page_size) else {
                continue;
            };
            if let Ok(exe) = std::fs::read_link(root.join("exe")) {
                if let Some(name) = exe.file_name() {
                    let name = name.to_string_lossy();
                    proc.name = plain_name(name.strip_suffix(" (deleted)").unwrap_or(&name));
                }
            }
            if proc.name.is_empty() {
                continue;
            }
            let app = apps.entry(proc.name.clone()).or_default();
            app.processes += 1;
            app.resident_bytes = app.resident_bytes.saturating_add(proc.resident);
            if let Some(pct) = previous
                .processes
                .get(&pid)
                .filter(|p| p.started == proc.started && p.name == proc.name)
                .and_then(|p| ratio(proc.ticks.checked_sub(p.ticks)?, elapsed?))
            {
                app.cpu_percent = Some((app.cpu_percent.unwrap_or(0.0) + pct).min(100.0));
            }
            current.processes.insert(pid, proc);
        }
        apps.retain(|_, a| a.resident_bytes > 0 || a.cpu_percent.is_some_and(|p| p > 0.0));
        self.previous_apps = current;
        Some(apps)
    }

    fn read_host(&mut self, at: Timestamp) -> (HostLoad, Option<CpuTicks>) {
        let current = read_text("/proc/stat").and_then(|s| parse_cpu(&s));
        let cpu_percent = current.and_then(|c| {
            let prev = self.previous_cpu?;
            ratio(
                c.busy.checked_sub(prev.busy)?,
                c.total.checked_sub(prev.total)?,
            )
        });
        self.previous_cpu = current;
        let memory_percent = read_text("/proc/meminfo").and_then(|s| parse_memory(&s));
        let host = HostLoad {
            at,
            cpu_percent,
            cores: current.map(|c| c.cores).filter(|&n| n > 0),
            memory_percent,
            gpu_percent: read_gpu(),
        };
        (host, current)
    }
}

fn read_text(path: impl AsRef<Path>) -> Option<String> {
    std::fs::read(path)
        .ok()
        .map(|b| String::from_utf8_lossy(&b).into_owned())
}

fn ratio(part: u64, whole: u64) -> Option<f64> {
    (whole > 0).then(|| (part as f64 * 100.0 / whole as f64).min(100.0))
}

fn percent(s: &str) -> Option<Percent> {
    Percent::new(s.trim().parse().ok()?).ok()
}

fn numeric_suffix(name: &str, prefix: &str) -> bool {
    name.strip_prefix(prefix)
        .is_some_and(|s| !s.is_empty() && s.bytes().all(|b| b.is_ascii_digit()))
}

fn parse_cpu(s: &str) -> Option<CpuTicks> {
    let mut lines = s.lines();
    let mut values = lines.next()?.split_ascii_whitespace();
    if values.next()? != "cpu" {
        return None;
    }
    let mut ticks = [0u64; 8];
    let mut count = 0;
    for (out, field) in ticks.iter_mut().zip(values) {
        *out = field.parse().ok()?;
        count += 1;
    }
    if count < 4 {
        return None;
    }
    let total = ticks.into_iter().try_fold(0u64, u64::checked_add)?;
    let cores = lines
        .filter_map(|l| l.split_ascii_whitespace().next())
        .filter(|n| numeric_suffix(n, "cpu"))
        .count();
    Some(CpuTicks {
        busy: total - ticks[3] - ticks[4],
        total,
        cores,
    })
}

fn parse_memory(s: &str) -> Option<f64> {
    let kb = |key| {
        s.lines().find_map(|line| {
            let mut f = line.strip_prefix(key)?.split_ascii_whitespace();
            let v = f.next()?.parse::<u64>().ok()?;
            (f.next()? == "kB").then_some(v)
        })
    };
    let total = kb("MemTotal:").filter(|&n| n > 0)?;
    let used = total.saturating_sub(kb("MemAvailable:")?);
    ratio(used.min(total), total)
}

fn plain_name(name: &str) -> String {
    name.chars()
        .filter(|c| {
            !c.is_control() && !matches!(*c, '\u{202a}'..='\u{202e}' | '\u{2066}'..='\u{2069}')
        })
        .take(64)
        .collect::<String>()
        .trim()
        .to_owned()
}

fn parse_process(s: &str, page_size: u64) -> Option<ProcEntry> {
    let (_, rest) = s.split_once('(')?;
    let (name, fields) = rest.rsplit_once(')')?;
    let fields: Vec<_> = fields.split_ascii_whitespace().take(22).collect();
    let f = |n: usize| fields.get(n - 3).copied();
    let ticks = f(14)?
        .parse::<u64>()
        .ok()?
        .checked_add(f(15)?.parse().ok()?)?;
    Some(ProcEntry {
        started: f(22)?.parse().ok()?,
        ticks,
        resident: f(24)?.parse::<u64>().unwrap_or(0).saturating_mul(page_size),
        name: plain_name(name),
    })
}

fn read_gpu() -> Option<Percent> {
    let root = Path::new("/sys/class/drm");
    let mut peak = None;
    let mut nvidia_present = false;
    let mut nvidia_awake = false;
    for entry in std::fs::read_dir(root).ok()?.flatten() {
        let name = entry.file_name();
        if !name.to_str().is_some_and(|n| numeric_suffix(n, "card")) {
            continue;
        }
        let device = entry.path().join("device");
        let suspended = read_text(device.join("power/runtime_status"))
            .as_deref()
            .map(str::trim)
            == Some("suspended");
        if read_text(device.join("vendor")).as_deref().map(str::trim) == Some("0x10de") {
            nvidia_present = true;
            nvidia_awake |= !suspended;
        }
        if suspended {
            if device.join("gpu_busy_percent").exists() {
                peak = peak.max(Percent::new(0).ok());
            }
        } else if let Some(text) = read_text(device.join("gpu_busy_percent")) {
            peak = peak.max(percent(&text));
        }
    }
    if peak.is_none() && nvidia_present {
        if !nvidia_awake {
            return Percent::new(0).ok();
        }
        return nvidia_utilization();
    }
    peak
}

fn nvidia_utilization() -> Option<Percent> {
    let mut child = Command::new("nvidia-smi")
        .args([
            "--query-gpu=utilization.gpu",
            "--format=csv,noheader,nounits",
        ])
        .stdin(Stdio::null())
        .stdout(Stdio::piped())
        .stderr(Stdio::null())
        .spawn()
        .ok()?;
    let start = Instant::now();
    loop {
        match child.try_wait() {
            Ok(Some(_)) => break,
            Ok(None) if start.elapsed() < Duration::from_secs(1) => {
                std::thread::sleep(Duration::from_millis(10));
            }
            _ => {
                let _ = child.kill();
                let _ = child.wait();
                return None;
            }
        }
    }
    let output = child.wait_with_output().ok()?;
    if !output.status.success() {
        return None;
    }
    String::from_utf8_lossy(&output.stdout)
        .lines()
        .filter_map(percent)
        .max()
}

fn read_battery() -> Option<Battery> {
    let mut lowest: Option<Percent> = None;
    let mut discharging = false;
    let mut charger = false;
    for entry in std::fs::read_dir("/sys/class/power_supply").ok()?.flatten() {
        let dir = entry.path();
        let field = |name| read_text(dir.join(name));
        match field("type").as_deref().map(str::trim) {
            Some("Battery")
                if field("scope").as_deref().map(str::trim) != Some("Device")
                    && field("present").as_deref().map(str::trim) != Some("0") =>
            {
                if let Some(p) = field("capacity").as_deref().and_then(percent) {
                    lowest = Some(lowest.map_or(p, |o| o.min(p)));
                }
                discharging |= field("status").as_deref().map(str::trim) == Some("Discharging");
            }
            Some("Mains" | "USB" | "USB_C" | "USB_PD" | "Wireless") => {
                charger |= field("online").as_deref().map(str::trim) == Some("1");
            }
            _ => (),
        }
    }
    lowest.map(|percent| Battery {
        percent,
        on_battery: discharging && !charger,
    })
}
