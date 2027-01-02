//! Linux keep-awake inhibitor and host/per-app load readings from /proc and /sys.
use super::*;
use std::collections::{BTreeMap, HashMap};
use std::io::Read;
use std::os::fd::AsRawFd;
use std::os::unix::process::CommandExt;
use std::path::Path;
use std::process::{Child, ChildStdin, Command, Stdio};
use std::time::{Duration, Instant};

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
enum AwakeState {
    Idle,
    Holding(Option<Timestamp>, AwakeOptions),
    Released(&'static str),
    Failed(&'static str),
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
    state: AwakeState,
    battery: Option<(Percent, bool)>,
}

impl Default for AwakeController {
    fn default() -> Self {
        Self {
            guard: None,
            state: AwakeState::Idle,
            battery: None,
        }
    }
}

impl AwakeController {
    fn start(&mut self, until: Option<Timestamp>, options: AwakeOptions) -> AwakeState {
        if let Some(reason) = self.end_reason(until, options) {
            self.release(AwakeState::Released(reason));
            return self.state;
        }
        match acquire_inhibit(options) {
            Ok(guard) => {
                self.guard = Some(guard);
                self.state = AwakeState::Holding(until, options);
                self.tick();
                self.state
            }
            Err(e) => {
                if self.guard.is_some() {
                    return AwakeState::Failed(e);
                }
                self.release(AwakeState::Failed(e));
                self.state
            }
        }
    }

    pub(super) fn tick(&mut self) {
        if let AwakeState::Holding(until, options) = self.state {
            if let Some(reason) = self.end_reason(until, options) {
                self.release(AwakeState::Released(reason));
            } else if self
                .guard
                .as_mut()
                .is_some_and(|g| !matches!(g.child.try_wait(), Ok(None)))
            {
                self.release(AwakeState::Failed("BackendFailed"));
            }
        }
    }

    pub(super) fn cancel(&mut self) {
        self.release(AwakeState::Released("Cancelled"));
    }

    fn release(&mut self, state: AwakeState) {
        self.guard = None;
        self.state = state;
    }

    fn end_reason(
        &mut self,
        until: Option<Timestamp>,
        options: AwakeOptions,
    ) -> Option<&'static str> {
        if until.is_some_and(|u| now() >= u) {
            return Some("Expired");
        }
        self.battery = read_battery();
        self.battery
            .zip(options.battery_cutoff)
            .filter(|((p, on_bat), floor)| *on_bat && *p <= *floor)
            .map(|_| "BatteryCutoff")
    }
}

fn acquire_inhibit(options: AwakeOptions) -> std::result::Result<SystemdGuard, &'static str> {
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
            io::ErrorKind::PermissionDenied => "PermissionDenied",
            io::ErrorKind::NotFound => "Unavailable",
            _ => "BackendFailed",
        })?;
    let (Some(input), Some(mut output)) = (child.stdin.take(), child.stdout.take()) else {
        stop_child(&mut child);
        return Err("BackendFailed");
    };
    let mut pfd = libc::pollfd {
        fd: output.as_raw_fd(),
        events: libc::POLLIN,
        revents: 0,
    };
    // SAFETY: pfd points to one initialized entry for the live stdout fd.
    let ready = unsafe { libc::poll(&mut pfd, 1, 3000) };
    if ready <= 0 {
        drop(input);
        stop_child(&mut child);
        return Err(if ready == 0 {
            "StartupTimedOut"
        } else {
            "BackendFailed"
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
    let mut diag = String::new();
    if let Some(stderr) = child.stderr.take() {
        let _ = stderr.take(4096).read_to_string(&mut diag);
    }
    let d = diag.to_ascii_lowercase();
    Err(
        if [
            "access denied",
            "not authorized",
            "permission denied",
            "authentication required",
        ]
        .iter()
        .any(|p| d.contains(p))
        {
            "PermissionDenied"
        } else if [
            "failed to connect",
            "no such file",
            "not been booted",
            "serviceunknown",
        ]
        .iter()
        .any(|p| d.contains(p))
        {
            "Unavailable"
        } else {
            "BackendFailed"
        },
    )
}

fn stop_child(child: &mut Child) {
    // SAFETY: child owns its process group and has not been reaped.
    unsafe { libc::kill(-(child.id() as i32), libc::SIGKILL) };
    let _ = child.wait();
}

#[derive(Clone, Copy)]
struct CpuTicks {
    busy: u64,
    total: u64,
    cores: usize,
}

#[derive(Default)]
struct GpuEngine {
    ns: Option<u64>,
    capacity: Option<u64>,
    cycles: Option<u64>,
    total_cycles: Option<u64>,
}

#[derive(Default)]
struct GpuClient {
    name: String,
    engines: BTreeMap<String, GpuEngine>,
}

fn read_drm_clients(root: &Path, name: &str, clients: &mut BTreeMap<(String, String), GpuClient>) {
    let Ok(fds) = std::fs::read_dir(root.join("fdinfo")) else {
        return;
    };
    for entry in fds.flatten() {
        let fname = entry.file_name();
        if !fname
            .to_str()
            .is_some_and(|s| !s.is_empty() && s.bytes().all(|b| b.is_ascii_digit()))
        {
            continue;
        }
        let Ok(raw) = std::fs::read_to_string(entry.path()) else {
            continue;
        };
        let (mut id, mut dev, mut driver) = ("", "", "");
        let mut client = GpuClient {
            name: name.to_owned(),
            engines: BTreeMap::new(),
        };
        for (k, v) in raw.lines().filter_map(|l| l.split_once(':')) {
            let v = v.trim();
            match k {
                "drm-client-id" => id = v,
                "drm-pdev" => dev = v,
                "drm-driver" => driver = v,
                _ => {
                    let mut parts = v.split_ascii_whitespace();
                    let Some(n) = parts.next().and_then(|s| s.parse::<u64>().ok()) else {
                        continue;
                    };
                    let unit = parts.next();
                    if let Some(e) = k.strip_prefix("drm-engine-capacity-") {
                        client.engines.entry(e.to_owned()).or_default().capacity = Some(n.max(1));
                    } else if let Some(e) =
                        k.strip_prefix("drm-engine-").filter(|_| unit == Some("ns"))
                    {
                        client.engines.entry(e.to_owned()).or_default().ns = Some(n);
                    } else if let Some(e) = k.strip_prefix("drm-cycles-") {
                        client.engines.entry(e.to_owned()).or_default().cycles = Some(n);
                    } else if let Some(e) = k.strip_prefix("drm-total-cycles-") {
                        client.engines.entry(e.to_owned()).or_default().total_cycles = Some(n);
                    }
                }
            }
        }
        if !id.is_empty() && !driver.is_empty() && !client.engines.is_empty() {
            let scope = if dev.is_empty() {
                root.to_string_lossy().into_owned()
            } else {
                dev.to_owned()
            };
            clients.entry((scope, id.to_owned())).or_insert(client);
        }
    }
}

fn gpu_delta(now: &GpuClient, old: &GpuClient, elapsed_ns: Option<f64>) -> Option<f64> {
    now.engines
        .iter()
        .filter_map(|(k, cur)| {
            let prev = old.engines.get(k)?;
            let ns = || {
                Some(
                    (cur.ns?.checked_sub(prev.ns?)? as f64 * 100.0
                        / (elapsed_ns? * cur.capacity.unwrap_or(1) as f64))
                        .min(100.0),
                )
            };
            let cyc = || {
                ratio(
                    cur.cycles?.checked_sub(prev.cycles?)?,
                    cur.total_cycles?.checked_sub(prev.total_cycles?)?,
                )
            };
            ns().or_else(cyc)
        })
        .reduce(f64::max)
}

#[derive(Default)]
pub(super) struct MetricsReader {
    prev_cpu: Option<CpuTicks>,
    prev_apps_cpu: Option<CpuTicks>,
    prev_procs: HashMap<u32, (u64, u64, String)>,
    prev_gpu: BTreeMap<(String, String), GpuClient>,
    prev_gpu_at: Option<Instant>,
}

type HostSample = (
    Option<f64>,
    Option<usize>,
    Option<f64>,
    Option<Percent>,
    Option<CpuTicks>,
);

impl MetricsReader {
    fn sample_host(&mut self, clear_apps: bool) -> HostSample {
        if clear_apps {
            self.prev_apps_cpu = None;
            self.prev_procs.clear();
            self.prev_gpu.clear();
            self.prev_gpu_at = None;
        }
        let current = read_text("/proc/stat").and_then(|s| parse_cpu(&s));
        let cpu = current.and_then(|c| {
            let p = self.prev_cpu?;
            ratio(c.busy.checked_sub(p.busy)?, c.total.checked_sub(p.total)?)
        });
        self.prev_cpu = current;
        let mem = read_text("/proc/meminfo").and_then(|s| parse_memory(&s));
        (
            cpu,
            current.map(|c| c.cores).filter(|&n| n > 0),
            mem,
            read_gpu(),
            current,
        )
    }

    fn sample_apps(&mut self) -> Option<Vec<Value>> {
        self.sample_apps_in(Path::new("/proc"), Instant::now())
    }

    fn sample_apps_in(&mut self, proc_root: &Path, now_instant: Instant) -> Option<Vec<Value>> {
        let current_cpu = self.sample_host(false).4;
        let mut pids: Vec<_> = std::fs::read_dir(proc_root)
            .ok()?
            .filter_map(|e| e.ok().map(|e| e.file_name()))
            .collect();
        pids.sort_unstable();
        let elapsed = current_cpu
            .zip(self.prev_apps_cpu)
            .and_then(|(n, o)| n.total.checked_sub(o.total));
        // SAFETY: sysconf takes a constant selector.
        let page_size = u64::try_from(unsafe { libc::sysconf(libc::_SC_PAGESIZE) })
            .ok()
            .filter(|n| *n > 0)
            .unwrap_or(0);
        let (mut next_procs, mut clients, mut apps) = (
            HashMap::new(),
            BTreeMap::new(),
            BTreeMap::<String, (usize, Option<f64>, Option<f64>, u64)>::new(),
        );
        for entry in pids {
            let Some(pid) = entry.to_str().and_then(|s| s.parse::<u32>().ok()) else {
                continue;
            };
            let root = proc_root.join(&entry);
            let Ok(stat) = std::fs::read_to_string(root.join("stat")) else {
                continue;
            };
            let Some((started, ticks, resident, mut name)) = parse_process(&stat, page_size) else {
                continue;
            };
            if let Ok(exe) = std::fs::read_link(root.join("exe")) {
                if let Some(f) = exe.file_name() {
                    let s = f.to_string_lossy();
                    name = plain_name(s.strip_suffix(" (deleted)").unwrap_or(&s));
                }
            }
            if name.is_empty() {
                continue;
            }
            read_drm_clients(&root, &name, &mut clients);
            let app = apps.entry(name.clone()).or_default();
            app.0 += 1;
            app.3 = app.3.saturating_add(resident);
            if let Some(pct) = self
                .prev_procs
                .get(&pid)
                .filter(|(st, _, n)| *st == started && *n == name)
                .and_then(|(_, old_t, _)| ratio(ticks.checked_sub(*old_t)?, elapsed?))
            {
                app.1 = Some((app.1.unwrap_or(0.0) + pct).min(100.0));
            }
            next_procs.insert(pid, (started, ticks, name));
        }
        let elapsed_ns = self
            .prev_gpu_at
            .map(|t| now_instant.saturating_duration_since(t).as_secs_f64() * 1e9)
            .filter(|ns| *ns > 0.0);
        for (key, client) in &clients {
            if let Some(pct) = self
                .prev_gpu
                .get(key)
                .filter(|old| old.name == client.name)
                .and_then(|old| gpu_delta(client, old, elapsed_ns))
            {
                let app = apps.entry(client.name.clone()).or_default();
                app.2 = Some((app.2.unwrap_or(0.0) + pct).min(100.0));
            }
        }
        self.prev_apps_cpu = current_cpu;
        self.prev_procs = next_procs;
        self.prev_gpu = clients;
        self.prev_gpu_at = Some(now_instant);
        Some(
            apps.into_iter()
                .filter(|(_, (_, cpu, gpu, rss))| {
                    *rss > 0 || cpu.is_some_and(|p| p > 0.0) || gpu.is_some_and(|p| p > 0.0)
                })
                .map(|(name, (processes, cpu, gpu, resident_bytes))| {
                    json!({"name": name, "cpu": cpu, "gpu": gpu, "processes": processes, "resident_bytes": resident_bytes})
                })
                .collect(),
        )
    }
}

impl Service {
    pub(super) fn linux(&mut self, method: &str, path: &[&str], body: &Value) -> Result<Value> {
        let settings = self.store.get_settings()?;
        let name = settings
            .get("system.device")
            .map_or("This computer", String::as_str);
        match (method, path) {
            ("GET" | "POST" | "PATCH", ["awake"]) => self.power(method, body),
            ("PUT", ["system", "device"]) => self.device("system.device", body),
            ("GET", ["system", "apps"] | ["system", "fleet", "apps"]) => {
                let apps = self.metrics.sample_apps();
                Ok(if path.len() == 3 {
                    json!({"local": {"name": name, "apps": apps}, "apps": [], "reporting_peers": 0})
                } else {
                    json!({"apps": apps})
                })
            }
            ("GET", ["system"] | ["system", "fleet"]) => {
                let (cpu, cores, memory, gpu, _) = self.metrics.sample_host(true);
                let local = json!({
                    "name": name, "id": "self", "cpu": cpu, "cores": cores,
                    "memory": memory, "gpu": gpu.map(Percent::get), "at": now().0,
                });
                Ok(if path.len() == 1 {
                    local
                } else {
                    json!({
                        "local": local, "hosts": [], "automatic": true,
                        "peaks": {"cpu": cpu, "memory": memory, "gpu": gpu.map(|p| f64::from(p.get()))},
                    })
                })
            }
            _ => Err(missing()),
        }
    }

    fn power(&mut self, method: &str, body: &Value) -> Result<Value> {
        self.awake.tick();
        let held = match self.awake.state {
            AwakeState::Holding(until, opts) => Some((until, opts)),
            _ => None,
        };
        let mut opts = held.map_or(self.awake_options, |(_, o)| o);
        let state = if method == "GET" {
            self.awake.state
        } else {
            let enabled = body
                .get("enabled")
                .map(boolean)
                .transpose()?
                .unwrap_or(method == "POST" || held.is_some());
            if let Some(v) = body.get("display_sleep") {
                opts.allow_display_sleep = boolean(v)?;
            }
            if let Some(v) = body.get("lid") {
                opts.keep_on_lid_close = boolean(v)?;
            }
            if let Some(v) = body.get("battery") {
                opts.battery_cutoff = (!v.is_null())
                    .then(|| {
                        Percent::new(
                            serde_json::from_value(v.clone())
                                .map_err(|_| Error::from("invalid battery threshold"))?,
                        )
                        .map_err(Error::from)
                    })
                    .transpose()?;
            }
            let until = if let Some(v) = body.get("seconds") {
                Some(now().after(DurationSecs(
                    v.as_i64().filter(|s| *s > 0).ok_or("invalid duration")?,
                )))
            } else if let Some(v) = body.get("until") {
                Some(Timestamp(
                    v.as_i64()
                        .filter(|t| *t > now().0)
                        .ok_or("invalid deadline")?,
                ))
            } else if method == "PATCH" {
                held.and_then(|(u, _)| u)
            } else {
                None
            };
            if enabled {
                self.awake.start(until, opts)
            } else {
                self.awake.cancel();
                self.awake.state
            }
        };
        if let AwakeState::Failed(e) = state {
            if method != "GET" {
                return Err(Error::new(409, format!("systemd inhibitor: {e}")));
            }
        }
        self.awake_options = opts;
        let (label, until) = match state {
            AwakeState::Holding(u, _) => ("holding".into(), u.map(|t| t.0)),
            AwakeState::Idle => ("Idle".into(), None),
            AwakeState::Released(r) => (format!("Released({r})"), None),
            AwakeState::Failed(e) => (format!("Failed({e})"), None),
        };
        Ok(json!({
            "display_sleep": opts.allow_display_sleep, "lid": opts.keep_on_lid_close,
            "battery_cutoff": opts.battery_cutoff.map(Percent::get),
            "enabled": matches!(state, AwakeState::Holding(..)), "state": label,
            "until": until, "battery": self.awake.battery.map(|(p, _)| p.get()),
        }))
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
    let (mut ticks, mut count) = ([0u64; 8], 0);
    for (out, f) in ticks.iter_mut().zip(values) {
        *out = f.parse().ok()?;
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
    let kb = |k| {
        s.lines().find_map(|l| {
            let mut f = l.strip_prefix(k)?.split_ascii_whitespace();
            let v = f.next()?.parse::<u64>().ok()?;
            (f.next()? == "kB").then_some(v)
        })
    };
    let total = kb("MemTotal:").filter(|&n| n > 0)?;
    ratio(total.saturating_sub(kb("MemAvailable:")?).min(total), total)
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

fn parse_process(s: &str, page_size: u64) -> Option<(u64, u64, u64, String)> {
    let (name, fields) = s.split_once('(')?.1.rsplit_once(')')?;
    let f: Vec<_> = fields.split_ascii_whitespace().take(22).collect();
    let get = |n: usize| f.get(n - 3).copied();
    let ticks = get(14)?
        .parse::<u64>()
        .ok()?
        .checked_add(get(15)?.parse().ok()?)?;
    Some((
        get(22)?.parse().ok()?,
        ticks,
        get(24)?
            .parse::<u64>()
            .unwrap_or(0)
            .saturating_mul(page_size),
        plain_name(name),
    ))
}

fn read_gpu() -> Option<Percent> {
    let (mut peak, mut nv_present, mut nv_awake) = (None, false, false);
    for entry in std::fs::read_dir("/sys/class/drm").ok()?.flatten() {
        if !entry
            .file_name()
            .to_str()
            .is_some_and(|n| numeric_suffix(n, "card"))
        {
            continue;
        }
        let dev = entry.path().join("device");
        let suspended = read_text(dev.join("power/runtime_status"))
            .as_deref()
            .map(str::trim)
            == Some("suspended");
        if read_text(dev.join("vendor")).as_deref().map(str::trim) == Some("0x10de") {
            nv_present = true;
            nv_awake |= !suspended;
        }
        if suspended {
            if dev.join("gpu_busy_percent").exists() {
                peak = peak.max(Percent::new(0).ok());
            }
        } else if let Some(t) = read_text(dev.join("gpu_busy_percent")) {
            peak = peak.max(percent(&t));
        }
    }
    if peak.is_none() && nv_present {
        if !nv_awake {
            return Percent::new(0).ok();
        }
        let mut cmd = Command::new("nvidia-smi");
        cmd.args([
            "--query-gpu=utilization.gpu",
            "--format=csv,noheader,nounits",
        ]);
        let mut p = harness::Process::spawn(cmd, false).ok()?;
        let deadline = Instant::now() + Duration::from_secs(1);
        while Instant::now() < deadline {
            match p.poll().ok()? {
                Some(true) => {
                    return String::from_utf8_lossy(&p.output)
                        .lines()
                        .filter_map(percent)
                        .max()
                }
                Some(false) => return None,
                None => std::thread::sleep(Duration::from_millis(10)),
            }
        }
    }
    peak
}

fn read_battery() -> Option<(Percent, bool)> {
    let (mut lowest, mut discharging, mut charger) = (None::<Percent>, false, false);
    for entry in std::fs::read_dir("/sys/class/power_supply").ok()?.flatten() {
        let dir = entry.path();
        let field = |n| read_text(dir.join(n));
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
    lowest.map(|p| (p, discharging && !charger))
}

#[cfg(test)]
mod tests {
    use super::*;
    use proptest::prelude::*;

    // BUG-31: Per-app metrics report DRM GPU utilization from /proc/<pid>/fdinfo bounded in [0, 100].
    proptest! {
        #![proptest_config(ProptestConfig {
            cases: 32,
            failure_persistence: None,
            ..ProptestConfig::default()
        })]

        #[test]
        fn prop_bug31_drm_gpu_fdinfo_parser_and_bounded_delta(
            client_id in 1u64..10_000,
            prev_ns in 0u64..10_000_000_000,
            delta_ns in 10_000_000u64..10_000_000_000,
            capacity in 1u64..=8,
            elapsed_ms in 100u64..=2_000,
            prev_cyc in 0u64..1_000_000,
            delta_cyc in 1u64..1_000_000,
            delta_tot in 1u64..2_000_000,
            use_cycles in any::<bool>(),
        ) {
            let proc_dir = std::env::temp_dir().join(format!(
                "switcher-bug31-{}",
                switcher_core::fs_util::random_hex::<8>().unwrap()
            ));
            let pid_dir = proc_dir.join("4242");
            let fdinfo = pid_dir.join("fdinfo");
            std::fs::create_dir_all(&fdinfo).unwrap();
            // Minimal valid /proc/<pid>/stat with 24+ fields and rss=100 pages.
            std::fs::write(
                pid_dir.join("stat"),
                "4242 (renderer) S 1 1 1 0 -1 0 0 0 0 0 10 5 0 0 20 0 1 0 100 0 100 0\n",
            )
            .unwrap();

            let format_entry = |ns: u64, cyc: u64, tot: u64| {
                if use_cycles {
                    format!(
                        "pos:\t0\ndrm-driver:\tamdgpu\ndrm-pdev:\t0000:01:00.0\ndrm-client-id:\t{client_id}\ndrm-cycles-gfx:\t{cyc}\ndrm-total-cycles-gfx:\t{tot}\n"
                    )
                } else {
                    format!(
                        "pos:\t0\ndrm-driver:\ti915\ndrm-pdev:\t0000:00:02.0\ndrm-client-id:\t{client_id}\ndrm-engine-render:\t{ns} ns\ndrm-engine-capacity-render:\t{capacity}\n"
                    )
                }
            };

            let t0 = Instant::now();
            let t1 = t0 + Duration::from_millis(elapsed_ms);
            let mut reader = MetricsReader::default();

            std::fs::write(fdinfo.join("3"), format_entry(prev_ns, prev_cyc, 1_000_000)).unwrap();
            let first = reader.sample_apps_in(&proc_dir, t0).unwrap();
            prop_assert_eq!(first.len(), 1);
            prop_assert!(first[0]["gpu"].is_null());

            std::fs::write(
                fdinfo.join("3"),
                format_entry(
                    prev_ns.saturating_add(delta_ns),
                    prev_cyc.saturating_add(delta_cyc),
                    1_000_000u64.saturating_add(delta_tot),
                ),
            )
            .unwrap();
            let second = reader.sample_apps_in(&proc_dir, t1).unwrap();
            let _ = std::fs::remove_dir_all(&proc_dir);

            prop_assert_eq!(second.len(), 1);
            prop_assert_eq!(&second[0]["name"], "renderer");
            let pct = second[0]["gpu"].as_f64().expect("gpu must be populated");
            prop_assert!(pct.is_finite() && (0.0..=100.0).contains(&pct), "pct={}", pct);
            let expected = if use_cycles {
                (delta_cyc as f64 * 100.0 / delta_tot as f64).min(100.0)
            } else {
                let elapsed_ns = elapsed_ms as f64 * 1e6;
                (delta_ns as f64 * 100.0 / (elapsed_ns * capacity as f64)).min(100.0)
            };
            prop_assert!((pct - expected).abs() < 1e-4, "pct={} expected={}", pct, expected);
        }
    }
}
