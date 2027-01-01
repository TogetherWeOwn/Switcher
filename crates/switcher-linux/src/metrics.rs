use crate::Clock;
use std::collections::{BTreeMap, HashMap};
use std::ffi::OsString;
use std::io;
use std::path::{Path, PathBuf};
use std::process::{Command, Stdio};
use std::time::{Duration, Instant};
use switcher_domain::{Percent, Timestamp};

pub trait SysFs {
    fn read(&self, path: &Path) -> io::Result<String>;
    fn list(&self, path: &Path) -> io::Result<Vec<OsString>>;
    fn read_link(&self, path: &Path) -> io::Result<PathBuf>;
    fn page_size(&self) -> Option<u64>;
    fn nvidia_utilization(&self) -> Reading<Percent> {
        Reading::Unavailable
    }
}

#[derive(Clone, Copy, Debug, Default)]
pub struct LinuxFs;

impl SysFs for LinuxFs {
    fn read(&self, path: &Path) -> io::Result<String> {
        Ok(String::from_utf8_lossy(&std::fs::read(path)?).into_owned())
    }

    fn list(&self, path: &Path) -> io::Result<Vec<OsString>> {
        std::fs::read_dir(path)?
            .map(|entry| entry.map(|e| e.file_name()))
            .collect()
    }

    fn read_link(&self, path: &Path) -> io::Result<PathBuf> {
        std::fs::read_link(path)
    }

    fn page_size(&self) -> Option<u64> {
        // SAFETY: sysconf takes a constant selector and does not access caller memory.
        let size = unsafe { libc::sysconf(libc::_SC_PAGESIZE) };
        u64::try_from(size).ok().filter(|n| *n > 0)
    }

    fn nvidia_utilization(&self) -> Reading<Percent> {
        let mut child = match Command::new("nvidia-smi")
            .args([
                "--query-gpu=utilization.gpu",
                "--format=csv,noheader,nounits",
            ])
            .stdin(Stdio::null())
            .stdout(Stdio::piped())
            .stderr(Stdio::null())
            .spawn()
        {
            Ok(child) => child,
            Err(error) => return Reading::from_error(&error),
        };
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
                    return Reading::Unavailable;
                }
            }
        }
        let output = match child.wait_with_output() {
            Ok(output) if output.status.success() => output,
            _ => return Reading::Unavailable,
        };
        String::from_utf8_lossy(&output.stdout)
            .lines()
            .filter_map(percent)
            .max()
            .map_or(Reading::Unavailable, Reading::Available)
    }
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Reading<T> {
    Available(T),
    WarmingUp,
    Unavailable,
    PermissionDenied,
}

impl<T> Reading<T> {
    pub fn value(self) -> Option<T> {
        match self {
            Self::Available(value) => Some(value),
            _ => None,
        }
    }

    fn from_error(error: &io::Error) -> Self {
        match error.kind() {
            io::ErrorKind::PermissionDenied => Self::PermissionDenied,
            _ => Self::Unavailable,
        }
    }
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct MemoryUsage {
    pub used_bytes: u64,
    pub total_bytes: u64,
}

impl MemoryUsage {
    pub fn percent(self) -> Option<f64> {
        ratio(self.used_bytes.min(self.total_bytes), self.total_bytes)
    }
}

#[derive(Clone, Copy, Debug, PartialEq)]
pub struct HostLoad {
    pub at: Timestamp,
    pub cpu_percent: Reading<f64>,
    pub cores: Option<usize>,
    pub memory: Reading<MemoryUsage>,
    pub gpu_percent: Reading<Percent>,
}

#[derive(Clone, Debug, Default, PartialEq)]
pub struct AppLoad {
    pub processes: usize,
    /// Share of all host CPU cores.
    pub cpu_percent: Option<f64>,
    pub resident_bytes: u64,
    pub gpu_percent: Option<f64>,
    pub gpu_memory_bytes: Option<u64>,
}

#[derive(Clone, Debug, Default, PartialEq)]
pub struct AppsLoad {
    pub processes: usize,
    pub apps: BTreeMap<String, AppLoad>,
}

#[derive(Clone, Debug, PartialEq)]
pub struct LoadSample {
    pub host: HostLoad,
    /// None means app detail was not requested.
    pub apps: Option<Reading<AppsLoad>>,
}

#[derive(Clone, Copy)]
struct CpuTicks {
    busy: u64,
    total: u64,
    cores: usize,
}

struct Process {
    started: u64,
    ticks: u64,
    resident: u64,
    name: String,
}

#[derive(Default)]
struct AppSnapshot {
    at: Option<Timestamp>,
    cpu: Option<CpuTicks>,
    processes: HashMap<u32, Process>,
    clients: BTreeMap<(String, String), GpuClient>,
}

#[derive(Default)]
struct GpuClient {
    name: String,
    engines: BTreeMap<String, Engine>,
    memory: Option<u64>,
    legacy_memory: Option<u64>,
}

#[derive(Default)]
struct Engine {
    ns: Option<u64>,
    cycles: Option<u64>,
    total_cycles: Option<u64>,
    capacity: Option<u64>,
}

pub struct MetricsReader<F, C> {
    fs: F,
    clock: C,
    previous_cpu: Option<CpuTicks>,
    previous_apps: AppSnapshot,
}

impl<F: SysFs, C: Clock> MetricsReader<F, C> {
    pub fn new(fs: F, clock: C) -> Self {
        Self {
            fs,
            clock,
            previous_cpu: None,
            previous_apps: AppSnapshot::default(),
        }
    }

    /// The caller decides when to sample. Passing false never opens a process file or lists /proc.
    pub fn sample(&mut self, app_details: bool) -> LoadSample {
        let at = self.clock.now();
        let cpu = read_parsed(&self.fs, "/proc/stat", parse_cpu);
        let cpu_percent = match cpu {
            Reading::Available(current) => self
                .previous_cpu
                .and_then(|previous| {
                    ratio(
                        current.busy.checked_sub(previous.busy)?,
                        current.total.checked_sub(previous.total)?,
                    )
                })
                .map_or(Reading::WarmingUp, Reading::Available),
            Reading::PermissionDenied => Reading::PermissionDenied,
            _ => Reading::Unavailable,
        };
        let current = cpu.value();
        self.previous_cpu = current;
        let host = HostLoad {
            at,
            cpu_percent,
            cores: current.map(|c| c.cores).filter(|&n| n > 0),
            memory: read_parsed(&self.fs, "/proc/meminfo", parse_memory),
            gpu_percent: gpu(&self.fs),
        };
        let apps = if app_details {
            Some(self.apps(at, current))
        } else {
            self.previous_apps = AppSnapshot::default();
            None
        };
        LoadSample { host, apps }
    }

    fn apps(&mut self, at: Timestamp, cpu: Option<CpuTicks>) -> Reading<AppsLoad> {
        let mut pids = match self.fs.list(Path::new("/proc")) {
            Ok(pids) => pids,
            Err(error) => {
                self.previous_apps = AppSnapshot::default();
                return Reading::from_error(&error);
            }
        };
        pids.sort_unstable();
        let previous = &self.previous_apps;
        let mut current = AppSnapshot {
            at: Some(at),
            cpu,
            ..AppSnapshot::default()
        };
        let elapsed = cpu
            .zip(previous.cpu)
            .and_then(|(now, then)| now.total.checked_sub(then.total));
        let elapsed_ns = previous
            .at
            .and_then(|then| at.0.checked_sub(then.0))
            .filter(|&seconds| seconds > 0)
            .map(|seconds| seconds as f64 * 1_000_000_000.0);
        let page_size = self.fs.page_size();
        let mut load = AppsLoad::default();
        for entry in pids {
            let Some(pid) = entry.to_str().and_then(|s| s.parse::<u32>().ok()) else {
                continue;
            };
            let root = Path::new("/proc").join(entry);
            let Ok(stat) = self.fs.read(&root.join("stat")) else {
                continue;
            };
            let Some(mut process) = parse_process(&stat, page_size) else {
                continue;
            };
            if let Ok(exe) = self.fs.read_link(&root.join("exe")) {
                if let Some(name) = exe.file_name() {
                    let name = name.to_string_lossy();
                    process.name = plain_name(name.strip_suffix(" (deleted)").unwrap_or(&name));
                }
            }
            if process.name.is_empty() {
                continue;
            }
            let app = load.apps.entry(process.name.clone()).or_default();
            app.processes += 1;
            app.resident_bytes = app.resident_bytes.saturating_add(process.resident);
            if let Some(percent) = previous
                .processes
                .get(&pid)
                .filter(|p| p.started == process.started && p.name == process.name)
                .and_then(|p| ratio(process.ticks.checked_sub(p.ticks)?, elapsed?))
            {
                app.cpu_percent = Some((app.cpu_percent.unwrap_or(0.0) + percent).min(100.0));
            }
            load.processes += 1;
            read_clients(&self.fs, &root, &process.name, &mut current.clients);
            current.processes.insert(pid, process);
        }
        for (key, client) in &current.clients {
            let app = load.apps.entry(client.name.clone()).or_default();
            if let Some(memory) = client.memory {
                app.gpu_memory_bytes =
                    Some(app.gpu_memory_bytes.unwrap_or(0).saturating_add(memory));
            }
            let percent = previous
                .clients
                .get(key)
                .filter(|old| old.name == client.name)
                .and_then(|old| gpu_delta(client, old, elapsed_ns));
            if let Some(percent) = percent {
                app.gpu_percent = Some((app.gpu_percent.unwrap_or(0.0) + percent).min(100.0));
            }
        }
        load.apps.retain(|_, app| {
            app.resident_bytes > 0
                || app.cpu_percent.is_some_and(|p| p > 0.0)
                || app.gpu_percent.is_some_and(|p| p > 0.0)
                || app.gpu_memory_bytes.is_some_and(|n| n > 0)
        });
        self.previous_apps = current;
        Reading::Available(load)
    }
}

fn read_parsed<T>(
    fs: &impl SysFs,
    path: &str,
    parse: impl FnOnce(&str) -> Option<T>,
) -> Reading<T> {
    match fs.read(Path::new(path)) {
        Ok(text) => parse(&text).map_or(Reading::Unavailable, Reading::Available),
        Err(error) => Reading::from_error(&error),
    }
}

fn ratio(part: u64, whole: u64) -> Option<f64> {
    (whole > 0).then(|| (part as f64 * 100.0 / whole as f64).min(100.0))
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
        .filter_map(|line| line.split_ascii_whitespace().next())
        .filter(|name| numeric_suffix(name, "cpu"))
        .count();
    Some(CpuTicks {
        busy: total - ticks[3] - ticks[4],
        total,
        cores,
    })
}

fn numeric_suffix(name: &str, prefix: &str) -> bool {
    name.strip_prefix(prefix)
        .is_some_and(|s| !s.is_empty() && s.bytes().all(|b| b.is_ascii_digit()))
}

fn parse_memory(s: &str) -> Option<MemoryUsage> {
    let value = |key| {
        s.lines().find_map(|line| {
            let mut fields = line.strip_prefix(key)?.split_ascii_whitespace();
            let kb = fields.next()?.parse::<u64>().ok()?;
            (fields.next()? == "kB")
                .then(|| kb.checked_mul(1024))
                .flatten()
        })
    };
    let total_bytes = value("MemTotal:").filter(|&n| n > 0)?;
    let used_bytes = total_bytes.saturating_sub(value("MemAvailable:")?);
    Some(MemoryUsage {
        used_bytes,
        total_bytes,
    })
}

fn percent(s: &str) -> Option<Percent> {
    Percent::new(s.trim().parse().ok()?).ok()
}

fn gpu(fs: &impl SysFs) -> Reading<Percent> {
    let root = Path::new("/sys/class/drm");
    let entries = match fs.list(root) {
        Ok(entries) => entries,
        Err(error) => return Reading::from_error(&error),
    };
    let mut peak = None;
    let mut denied = false;
    let mut nvidia_present = false;
    let mut nvidia_awake = false;
    for card in entries {
        if !card
            .to_str()
            .is_some_and(|name| numeric_suffix(name, "card"))
        {
            continue;
        }
        let device = root.join(card).join("device");
        let suspended = fs
            .read(&device.join("power/runtime_status"))
            .as_deref()
            .map(str::trim)
            .ok()
            == Some("suspended");
        if fs
            .read(&device.join("vendor"))
            .as_deref()
            .map(str::trim)
            .ok()
            == Some("0x10de")
        {
            nvidia_present = true;
            nvidia_awake |= !suspended;
        }
        if suspended {
            if fs
                .list(&device)
                .is_ok_and(|fields| fields.iter().any(|name| name == "gpu_busy_percent"))
            {
                peak = peak.max(Percent::new(0).ok());
            }
        } else {
            match fs.read(&device.join("gpu_busy_percent")) {
                Ok(text) => peak = peak.max(percent(&text)),
                Err(error) => denied |= error.kind() == io::ErrorKind::PermissionDenied,
            }
        }
    }
    if peak.is_none() && nvidia_present {
        if !nvidia_awake {
            return Reading::Available(Percent::new(0).expect("zero percent"));
        }
        match fs.nvidia_utilization() {
            Reading::Available(utilization) => return Reading::Available(utilization),
            Reading::PermissionDenied => denied = true,
            _ => (),
        }
    }
    peak.map(Reading::Available).unwrap_or(if denied {
        Reading::PermissionDenied
    } else {
        Reading::Unavailable
    })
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

fn parse_process(s: &str, page_size: Option<u64>) -> Option<Process> {
    let (_, rest) = s.split_once('(')?;
    let (name, fields) = rest.rsplit_once(')')?;
    let fields: Vec<_> = fields.split_ascii_whitespace().take(22).collect();
    let field = |n: usize| fields.get(n - 3).copied();
    let user = field(14)?.parse::<u64>().ok()?;
    let system = field(15)?.parse::<u64>().ok()?;
    Some(Process {
        started: field(22)?.parse().ok()?,
        ticks: user.checked_add(system)?,
        resident: field(24)?
            .parse::<u64>()
            .unwrap_or(0)
            .saturating_mul(page_size.unwrap_or(0)),
        name: plain_name(name),
    })
}

fn read_clients(
    fs: &impl SysFs,
    root: &Path,
    name: &str,
    clients: &mut BTreeMap<(String, String), GpuClient>,
) {
    let fdinfo = root.join("fdinfo");
    let Ok(fds) = fs.list(&fdinfo) else { return };
    for fd in fds {
        if !fd.to_str().is_some_and(|s| numeric_suffix(s, "")) {
            continue;
        }
        let Ok(raw) = fs.read(&fdinfo.join(fd)) else {
            continue;
        };
        let mut client = GpuClient {
            name: name.to_owned(),
            ..GpuClient::default()
        };
        let mut id = "";
        let mut device = "";
        let mut driver = "";
        for (key, value) in raw.lines().filter_map(|line| line.split_once(':')) {
            let value = value.trim();
            match key {
                "drm-client-id" => id = value,
                "drm-pdev" => device = value,
                "drm-driver" => driver = value,
                _ => parse_drm_counter(&mut client, key, value),
            }
        }
        client.memory = client.memory.or(client.legacy_memory);
        // Client IDs are device-local. Without device identity, scope dedupe to this process.
        if !id.is_empty()
            && !driver.is_empty()
            && (!client.engines.is_empty() || client.memory.is_some())
        {
            let scope = if device.is_empty() {
                root.to_string_lossy().into_owned()
            } else {
                device.to_owned()
            };
            clients.entry((scope, id.to_owned())).or_insert(client);
        }
    }
}

fn parse_drm_counter(client: &mut GpuClient, key: &str, value: &str) {
    let mut fields = value.split_ascii_whitespace();
    let Some(n) = fields.next().and_then(|s| s.parse::<u64>().ok()) else {
        return;
    };
    let unit = fields.next();
    if let Some(engine) = key.strip_prefix("drm-engine-capacity-") {
        client
            .engines
            .entry(engine.to_owned())
            .or_default()
            .capacity = Some(n.max(1));
    } else if let Some(engine) = key
        .strip_prefix("drm-engine-")
        .filter(|_| unit == Some("ns"))
    {
        client.engines.entry(engine.to_owned()).or_default().ns = Some(n);
    } else if let Some(engine) = key.strip_prefix("drm-cycles-") {
        client.engines.entry(engine.to_owned()).or_default().cycles = Some(n);
    } else if let Some(engine) = key.strip_prefix("drm-total-cycles-") {
        client
            .engines
            .entry(engine.to_owned())
            .or_default()
            .total_cycles = Some(n);
    } else if key == "drm-memory-vram"
        || key.starts_with("drm-resident-vram")
        || key.starts_with("drm-resident-local")
    {
        let scale = match unit {
            Some("KiB") => 1024,
            Some("MiB") => 1024 * 1024,
            Some("GiB") => 1024 * 1024 * 1024,
            Some("B") | None => 1,
            _ => return,
        };
        let bytes = n.saturating_mul(scale);
        if key == "drm-memory-vram" {
            client.legacy_memory = Some(bytes);
        } else {
            client.memory = Some(client.memory.unwrap_or(0).saturating_add(bytes));
        }
    }
}

fn gpu_delta(now: &GpuClient, old: &GpuClient, elapsed_ns: Option<f64>) -> Option<f64> {
    now.engines
        .iter()
        .filter_map(|(name, engine)| {
            let previous = old.engines.get(name)?;
            let ns = || {
                Some(
                    (engine.ns?.checked_sub(previous.ns?)? as f64 * 100.0
                        / (elapsed_ns? * engine.capacity.unwrap_or(1) as f64))
                        .min(100.0),
                )
            };
            let cycles = || {
                ratio(
                    engine.cycles?.checked_sub(previous.cycles?)?,
                    engine.total_cycles?.checked_sub(previous.total_cycles?)?,
                )
            };
            ns().or_else(cycles)
        })
        .reduce(f64::max)
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct Battery {
    pub percent: Percent,
    pub on_battery: bool,
}

pub fn battery(fs: &impl SysFs) -> Reading<Battery> {
    let root = Path::new("/sys/class/power_supply");
    let entries = match fs.list(root) {
        Ok(entries) => entries,
        Err(error) => return Reading::from_error(&error),
    };
    let mut lowest = None;
    let mut denied = false;
    let mut discharging = false;
    let mut charger = false;
    for entry in entries {
        let dir = root.join(entry);
        let read = |field| fs.read(&dir.join(field));
        match read("type").as_deref().map(str::trim) {
            Ok("Battery")
                if read("scope").as_deref().map(str::trim).ok() != Some("Device")
                    && read("present").as_deref().map(str::trim).ok() != Some("0") =>
            {
                match read("capacity") {
                    Ok(text) => {
                        if let Some(current) = percent(&text) {
                            lowest = Some(lowest.map_or(current, |old: Percent| old.min(current)));
                        }
                    }
                    Err(error) => denied |= error.kind() == io::ErrorKind::PermissionDenied,
                }
                discharging |= read("status").as_deref().map(str::trim).ok() == Some("Discharging");
            }
            Ok("Mains" | "USB" | "USB_C" | "USB_PD" | "Wireless") => {
                charger |= read("online").as_deref().map(str::trim).ok() == Some("1");
            }
            Err(error) => denied |= error.kind() == io::ErrorKind::PermissionDenied,
            _ => (),
        }
    }
    lowest
        .map(|percent| {
            Reading::Available(Battery {
                percent,
                on_battery: discharging && !charger,
            })
        })
        .unwrap_or(if denied {
            Reading::PermissionDenied
        } else {
            Reading::Unavailable
        })
}
