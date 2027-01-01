use std::cell::{Cell, RefCell};
use std::collections::BTreeMap;
use std::ffi::OsString;
use std::fs;
use std::io;
use std::os::unix::fs::PermissionsExt;
use std::path::{Path, PathBuf};
use std::rc::Rc;
use std::sync::atomic::{AtomicUsize, Ordering};
use switcher_domain::{
    AccountId, DurationSecs, Observation, Percent, Provider, Timestamp, UsageWindow, WindowKind,
};
use switcher_linux::*;
use switcher_state::StateStore;

#[derive(Clone, Default)]
struct StubClock(Rc<Cell<i64>>);

impl StubClock {
    fn set(&self, time: i64) {
        self.0.set(time);
    }
}

impl Clock for StubClock {
    fn now(&self) -> Timestamp {
        Timestamp(self.0.get())
    }
}

#[derive(Default)]
struct Fixture {
    files: BTreeMap<PathBuf, String>,
    directories: BTreeMap<PathBuf, Vec<OsString>>,
    links: BTreeMap<PathBuf, PathBuf>,
    denied: Vec<PathBuf>,
    calls: Vec<PathBuf>,
}

#[derive(Clone, Default)]
struct StubFs(Rc<RefCell<Fixture>>);

impl StubFs {
    fn file(&self, path: &str, data: impl Into<String>) {
        self.0.borrow_mut().files.insert(path.into(), data.into());
    }

    fn directory(&self, path: &str, entries: &[&str]) {
        self.0
            .borrow_mut()
            .directories
            .insert(path.into(), entries.iter().map(OsString::from).collect());
    }

    fn link(&self, path: &str, target: &str) {
        self.0.borrow_mut().links.insert(path.into(), target.into());
    }

    fn deny(&self, path: &str) {
        self.0.borrow_mut().denied.push(path.into());
    }

    fn query<T: Clone>(
        &self,
        path: &Path,
        lookup: impl FnOnce(&Fixture) -> Option<&T>,
    ) -> io::Result<T> {
        let mut fixture = self.0.borrow_mut();
        fixture.calls.push(path.to_owned());
        if fixture.denied.iter().any(|entry| entry == path) {
            return Err(io::ErrorKind::PermissionDenied.into());
        }
        lookup(&fixture)
            .cloned()
            .ok_or_else(|| io::ErrorKind::NotFound.into())
    }

    fn app_calls(&self) -> usize {
        self.0
            .borrow()
            .calls
            .iter()
            .filter(|path| {
                path.strip_prefix("/proc")
                    .ok()
                    .and_then(|path| path.iter().next())
                    .map_or(path.as_path() == Path::new("/proc"), |name| {
                        name.to_string_lossy().parse::<u32>().is_ok()
                    })
            })
            .count()
    }
}

impl SysFs for StubFs {
    fn read(&self, path: &Path) -> io::Result<String> {
        self.query(path, |f| f.files.get(path))
    }

    fn list(&self, path: &Path) -> io::Result<Vec<OsString>> {
        self.query(path, |f| f.directories.get(path))
    }

    fn read_link(&self, path: &Path) -> io::Result<PathBuf> {
        self.query(path, |f| f.links.get(path))
    }

    fn page_size(&self) -> Option<u64> {
        Some(4096)
    }
}

fn cpu(fs: &StubFs, busy: u64, idle: u64) {
    fs.file(
        "/proc/stat",
        format!("cpu {busy} 0 0 {idle} 0 0 0 0 99 0\ncpu0 0\ncpu1 0\nintr 0\n"),
    );
}

fn process(fs: &StubFs, pid: u32, ticks: u64, start: u64, rss: u64) {
    let line = (3..=24)
        .map(|field| match field {
            3 => "S".into(),
            14 => ticks.to_string(),
            22 => start.to_string(),
            24 => rss.to_string(),
            _ => "0".into(),
        })
        .collect::<Vec<_>>()
        .join(" ");
    fs.file(
        &format!("/proc/{pid}/stat"),
        format!("{pid} (kernel (name)) {line}\n"),
    );
}

#[test]
fn metrics_distinguish_cpu_warmup_and_gpu_unavailability_and_only_enumerate_apps_on_demand() {
    let fs = StubFs::default();
    let clock = StubClock::default();
    cpu(&fs, 100, 900);
    fs.file("/proc/meminfo", "MemTotal: 1000 kB\nMemAvailable: 600 kB\n");
    fs.directory("/sys/class/drm", &["card0", "card0-HDMI-A-1"]);
    fs.directory("/proc", &["42", "99", "self"]);
    fs.link("/proc/42/exe", "/opt/agents/example");
    fs.link("/proc/99/exe", "/opt/agents/example");
    process(&fs, 42, 100, 50, 8);
    process(&fs, 99, 150, 100, 2);
    let mut reader = MetricsReader::new(fs.clone(), clock.clone());

    let first = reader.sample(false);
    assert_eq!(first.host.cpu_percent, Reading::WarmingUp);
    assert_eq!(first.host.cores, Some(2));
    assert_eq!(first.host.memory.value().unwrap().used_bytes, 400 * 1024);
    assert_eq!(first.host.memory.value().unwrap().percent(), Some(40.0));
    assert_eq!(first.host.gpu_percent, Reading::Unavailable);
    assert_eq!(first.apps, None);

    clock.set(2);
    cpu(&fs, 125, 975);
    fs.file("/sys/class/drm/card0/device/gpu_busy_percent", "0\n");
    let second = reader.sample(false);
    assert_eq!(second.host.cpu_percent, Reading::Available(25.0));
    assert_eq!(second.host.gpu_percent.value().unwrap().get(), 0);
    assert_eq!(fs.app_calls(), 0);

    let load = reader.sample(true).apps.unwrap().value().unwrap();
    assert_eq!(load.processes, 2);
    assert_eq!(load.apps["example"].resident_bytes, 10 * 4096);
    assert_eq!(load.apps["example"].cpu_percent, None);
    let drm = |ns| {
        format!("drm-driver:\tamdgpu\ndrm-pdev:\t0000:03:00.0\ndrm-client-id:\t12\ndrm-engine-gfx:\t{ns} ns\ndrm-resident-vram:\t64 KiB\n")
    };
    fs.directory("/proc/42/fdinfo", &["3", "4"]);
    for fd in [3, 4] {
        fs.file(&format!("/proc/42/fdinfo/{fd}"), drm(100));
    }

    clock.set(4);
    cpu(&fs, 165, 1035);
    process(&fs, 42, 110, 50, 8);
    // PID 99 was reused. The new process's lifetime ticks must not be added.
    process(&fs, 99, 500, 101, 2);
    let load = reader.sample(true).apps.unwrap().value().unwrap();
    assert_eq!(load.apps["example"].cpu_percent, Some(10.0));
    assert_eq!(load.apps["example"].gpu_memory_bytes, Some(64 * 1024));
    assert_eq!(load.apps["example"].gpu_percent, None);

    clock.set(6);
    cpu(&fs, 190, 1110);
    process(&fs, 42, 115, 50, 8);
    process(&fs, 99, 510, 101, 2);
    for fd in [3, 4] {
        fs.file(&format!("/proc/42/fdinfo/{fd}"), drm(1_000_000_100));
    }
    let load = reader.sample(true).apps.unwrap().value().unwrap();
    assert_eq!(load.apps["example"].cpu_percent, Some(15.0));
    assert_eq!(load.apps["example"].gpu_percent, Some(50.0));

    let calls = fs.app_calls();
    assert_eq!(reader.sample(false).apps, None);
    assert_eq!(reader.sample(false).apps, None);
    assert_eq!(fs.app_calls(), calls);
    assert_eq!(
        reader.sample(true).apps.unwrap().value().unwrap().apps["example"].cpu_percent,
        None
    );
}

#[test]
fn metrics_handle_permission_denials_counter_resets_and_real_proc_readings() {
    let fs = StubFs::default();
    let clock = StubClock::default();
    cpu(&fs, 25, 75);
    fs.deny("/proc/meminfo");
    fs.deny("/proc");
    fs.directory("/sys/class/drm", &["card0"]);
    fs.deny("/sys/class/drm/card0/device/gpu_busy_percent");
    let mut reader = MetricsReader::new(fs.clone(), clock);
    let before = reader.sample(true);
    assert_eq!(before.host.memory, Reading::PermissionDenied);
    assert_eq!(before.host.gpu_percent, Reading::PermissionDenied);
    assert_eq!(before.apps, Some(Reading::PermissionDenied));
    cpu(&fs, 10, 10);
    assert_eq!(reader.sample(false).host.cpu_percent, Reading::WarmingUp);

    let host = MetricsReader::new(LinuxFs, SystemClock).sample(false).host;
    assert!(host.cores.is_some_and(|cores| cores > 0));
    assert!(host.memory.value().is_some_and(|m| m.total_bytes > 0));
}

fn host(cpu: f64, memory: u64, gpu: Option<u8>) -> HostLoad {
    HostLoad {
        at: Timestamp(10),
        cpu_percent: Reading::Available(cpu),
        cores: Some(4),
        memory: Reading::Available(MemoryUsage {
            used_bytes: memory,
            total_bytes: 100,
        }),
        gpu_percent: gpu.map_or(Reading::Unavailable, |p| {
            Reading::Available(Percent::new(p).unwrap())
        }),
    }
}

#[test]
fn fleet_layout_selects_reporting_peaks_and_keeps_offline_and_waiting_distinct() {
    let peers = [
        Peer {
            id: "host".into(),
            name: "Builder".into(),
            connected: true,
            last_report: Some(PeerReport {
                load: host(85.0, 40, Some(0)),
                received_at: Timestamp(11),
            }),
        },
        Peer {
            id: "waiting".into(),
            name: "New".into(),
            connected: true,
            last_report: None,
        },
        Peer {
            id: "offline".into(),
            name: "Away".into(),
            connected: false,
            last_report: Some(PeerReport {
                load: host(100.0, 100, Some(100)),
                received_at: Timestamp(5),
            }),
        },
    ];
    let local = host(50.0, 70, None);
    let automatic = Fleet::aggregate(
        "Desk",
        local,
        &peers,
        "auto".parse().unwrap(),
        &[],
        Some("host"),
    );
    assert_eq!(automatic.layout, FleetLayout::Rings);
    assert!(automatic.automatic_selection);
    assert!(!automatic.machines[0].selected);
    assert!(automatic.machines[1].selected);
    assert_eq!(
        automatic.machines[2].state,
        MachineState::AwaitingFirstReport
    );
    assert_eq!(
        automatic.machines[3].state,
        MachineState::Disconnected {
            last_seen: Some(Timestamp(5))
        }
    );

    let selection = ["self".into(), "host".into(), "offline".into()];
    assert_eq!(
        Fleet::aggregate("Desk", local, &peers, FleetLayout::Auto, &selection, None).layout,
        FleetLayout::Rows
    );
    let peak = Fleet::aggregate("Desk", local, &peers, FleetLayout::Peak, &selection, None);
    assert_eq!(peak.layout, FleetLayout::Peak);
    assert_eq!(
        peak.peaks.cpu.unwrap(),
        PeakReading {
            machine_id: "host".into(),
            percent: 85.0
        }
    );
    assert_eq!(
        peak.peaks.memory.unwrap(),
        PeakReading {
            machine_id: "self".into(),
            percent: 70.0
        }
    );
    assert_eq!(
        peak.peaks.gpu.unwrap(),
        PeakReading {
            machine_id: "host".into(),
            percent: 0.0
        }
    );
}

#[derive(Clone, Default)]
struct StubBackend {
    acquired: Rc<RefCell<Vec<AwakeOptions>>>,
    released: Rc<Cell<usize>>,
    error: Rc<Cell<Option<InhibitError>>>,
}

struct StubGuard(Rc<Cell<usize>>);

impl Inhibitor for StubGuard {
    fn check(&mut self) -> Result<(), InhibitError> {
        Ok(())
    }
}

impl Drop for StubGuard {
    fn drop(&mut self) {
        self.0.set(self.0.get() + 1);
    }
}

impl PowerBackend for StubBackend {
    type Guard = StubGuard;

    fn acquire(&mut self, options: AwakeOptions) -> Result<Self::Guard, InhibitError> {
        if let Some(error) = self.error.get() {
            return Err(error);
        }
        self.acquired.borrow_mut().push(options);
        Ok(StubGuard(self.released.clone()))
    }
}

struct Temp(PathBuf);

impl Temp {
    fn new() -> Self {
        static NEXT: AtomicUsize = AtomicUsize::new(0);
        loop {
            let path = Path::new("/tmp").join(format!(
                "switcher-linux-{}-{}",
                std::process::id(),
                NEXT.fetch_add(1, Ordering::Relaxed)
            ));
            match fs::create_dir(&path) {
                Ok(()) => return Self(path),
                Err(error) if error.kind() == io::ErrorKind::AlreadyExists => (),
                Err(error) => panic!("create temp directory: {error}"),
            }
        }
    }

    fn state(&self) -> StateStore {
        StateStore::open(self.0.join("state.sqlite")).unwrap()
    }
}

impl Drop for Temp {
    fn drop(&mut self) {
        fs::remove_dir_all(&self.0).unwrap();
    }
}

#[test]
fn timed_holds_cancel_restart_expire_and_restore_the_original_deadline_across_update() {
    let temp = Temp::new();
    let mut state = temp.state();
    let clock = StubClock::default();
    clock.set(100);
    let fs = StubFs::default();
    let backend = StubBackend::default();
    let mut controller = AwakeController::new(backend.clone(), fs.clone(), clock.clone());
    let options = AwakeOptions {
        keep_on_lid_close: true,
        allow_display_sleep: true,
        battery_cutoff: None,
    };
    let duration = HoldDuration::For(DurationSecs(60));
    assert_eq!(
        controller.start(duration, options).state,
        AwakeState::Holding(HoldIntent {
            until: Some(Timestamp(160)),
            options
        })
    );
    assert_eq!(
        controller.cancel().state,
        AwakeState::Released(HoldEnd::Cancelled)
    );
    assert_eq!(backend.released.get(), 1);
    clock.set(120);
    assert_eq!(
        controller.start(duration, options).state,
        AwakeState::Holding(HoldIntent {
            until: Some(Timestamp(180)),
            options
        })
    );
    assert!(controller.release_for_update(&mut state).unwrap());
    assert_eq!(backend.released.get(), 2);
    drop(controller);
    drop(state);

    clock.set(130);
    let mut state = temp.state();
    let mut restored = AwakeController::new(backend.clone(), fs.clone(), clock.clone());
    assert_eq!(
        restored.restore_after_update(&mut state).unwrap().state,
        AwakeState::Holding(HoldIntent {
            until: Some(Timestamp(180)),
            options
        })
    );
    assert_eq!(
        backend.acquired.borrow().as_slice(),
        [options, options, options]
    );
    clock.set(179);
    assert!(matches!(restored.tick().state, AwakeState::Holding(_)));
    clock.set(180);
    assert_eq!(
        restored.tick().state,
        AwakeState::Released(HoldEnd::Expired)
    );
    assert_eq!(backend.released.get(), 3);
    let mut other = AwakeController::new(backend, fs, clock);
    assert_eq!(
        other.restore_after_update(&mut state).unwrap().state,
        AwakeState::Idle
    );
}

#[test]
fn battery_cutoff_is_inclusive_and_missing_batteries_and_denials_are_typed() {
    let clock = StubClock::default();
    let fs = StubFs::default();
    let backend = StubBackend::default();
    let mut controller = AwakeController::new(backend.clone(), fs.clone(), clock);
    let options = AwakeOptions::default();
    let state = controller.start(HoldDuration::Indefinite, options);
    assert_eq!(state.battery, Reading::Unavailable);
    assert!(matches!(state.state, AwakeState::Holding(_)));
    fs.directory("/sys/class/power_supply", &["AC", "BAT0", "mouse"]);
    fs.file("/sys/class/power_supply/AC/type", "Mains");
    fs.file("/sys/class/power_supply/AC/online", "0");
    fs.file("/sys/class/power_supply/BAT0/type", "Battery");
    fs.file("/sys/class/power_supply/BAT0/status", "Discharging");
    fs.file("/sys/class/power_supply/BAT0/capacity", "11");
    fs.file("/sys/class/power_supply/mouse/type", "Battery");
    fs.file("/sys/class/power_supply/mouse/scope", "Device");
    fs.file("/sys/class/power_supply/mouse/capacity", "1");
    assert!(matches!(controller.tick().state, AwakeState::Holding(_)));
    fs.file("/sys/class/power_supply/BAT0/capacity", "10");
    assert_eq!(
        controller.tick().state,
        AwakeState::Released(HoldEnd::BatteryCutoff)
    );
    assert_eq!(backend.released.get(), 1);

    fs.deny("/sys/class/power_supply/BAT0/capacity");
    backend.error.set(Some(InhibitError::PermissionDenied));
    let state = controller.start(HoldDuration::Indefinite, options);
    assert_eq!(state.battery, Reading::PermissionDenied);
    assert_eq!(
        state.state,
        AwakeState::Failed(InhibitError::PermissionDenied)
    );
    assert_eq!(backend.acquired.borrow().len(), 1);
}

#[test]
fn ordinary_drop_releases_indefinite_holds_without_creating_update_intent() {
    let temp = Temp::new();
    let mut state = temp.state();
    let backend = StubBackend::default();
    let fs = StubFs::default();
    let clock = StubClock::default();
    {
        let mut controller = AwakeController::new(backend.clone(), fs.clone(), clock.clone());
        assert!(matches!(
            controller
                .start(HoldDuration::Indefinite, AwakeOptions::default())
                .state,
            AwakeState::Holding(HoldIntent { until: None, .. })
        ));
    }
    assert_eq!(backend.released.get(), 1);
    let mut restarted = AwakeController::new(backend, fs, clock);
    assert_eq!(
        restarted.restore_after_update(&mut state).unwrap().state,
        AwakeState::Idle
    );
}

#[test]
fn systemd_command_backend_detects_permission_denial_and_releases_a_pipe_held_guard() {
    let temp = Temp::new();
    let helper = temp.0.join("inhibit-fixture");
    let denied = temp.0.join("denied");
    fs::write(
        &denied,
        "#!/bin/sh\necho 'Failed to inhibit: Access denied' >&2\nexit 1\n",
    )
    .unwrap();
    fs::set_permissions(&denied, fs::Permissions::from_mode(0o700)).unwrap();
    assert!(matches!(
        SystemdInhibit::at(denied).acquire(AwakeOptions::default()),
        Err(InhibitError::PermissionDenied)
    ));
    assert!(matches!(
        SystemdInhibit::at(temp.0.join("missing")).acquire(AwakeOptions::default()),
        Err(InhibitError::Unavailable)
    ));
    let released = temp.0.join("released");
    fs::write(&helper, format!("#!/bin/sh\n[ \"$1\" = '--what=sleep:idle:handle-lid-switch' ] || exit 2\nshift 4\n\"$@\"\ntouch '{}'\n", released.display())).unwrap();
    fs::set_permissions(&helper, fs::Permissions::from_mode(0o700)).unwrap();
    let mut guard = SystemdInhibit::at(helper)
        .acquire(AwakeOptions {
            keep_on_lid_close: true,
            ..AwakeOptions::default()
        })
        .unwrap();
    assert_eq!(guard.check(), Ok(()));
    assert!(!released.exists());
    drop(guard);
    assert!(released.exists());
}

#[derive(Default)]
struct Notifications {
    alerts: Vec<ResetAlert>,
    fail: bool,
}

impl ResetNotifier for Notifications {
    fn notify(&mut self, alert: &ResetAlert) -> Result<(), NotifyError> {
        if self.fail {
            return Err(NotifyError::PermissionDenied);
        }
        self.alerts.push(alert.clone());
        Ok(())
    }
}

fn windows(at: i64, reset: i64, used: u8) -> Observation<Vec<UsageWindow>> {
    Observation::Current {
        observed_at: Timestamp(at),
        value: vec![UsageWindow {
            kind: WindowKind::Weekly,
            used_percent: Percent::new(used).unwrap(),
            resets_at: Some(Timestamp(reset)),
        }],
    }
}

#[test]
fn reset_alerts_catch_up_after_suspend_and_restart_without_repeating_or_claiming_quota() {
    let temp = Temp::new();
    let mut state = temp.state();
    let clock = StubClock::default();
    clock.set(100);
    let account = AccountId::new("one").unwrap();
    {
        let mut engine = ResetAlertEngine::new(clock.clone(), true);
        engine.observe(Provider::Codex, &account, &windows(100, 200, 100));
        assert_eq!(engine.next_due_at(), Some(Timestamp(200)));
        assert!(engine.dispatch(&mut Notifications::default()).is_empty());
        engine.save(&mut state).unwrap();
    }
    clock.set(300);
    let mut engine = ResetAlertEngine::restore(clock.clone(), true, &state).unwrap();
    engine.observe(Provider::Codex, &account, &Observation::Unknown);
    let mut sink = Notifications::default();
    engine.observe(Provider::Codex, &account, &windows(300, 1000, 0));
    assert_eq!(engine.dispatch(&mut sink).len(), 1);
    assert_eq!(sink.alerts[0].evidence, ResetEvidence::ScheduledTimeOnly);
    assert_eq!(sink.alerts[0].resets_at, Timestamp(200));
    assert!(engine.dispatch(&mut sink).is_empty());
    engine.save(&mut state).unwrap();
    let mut restored = ResetAlertEngine::restore(clock.clone(), true, &state).unwrap();
    restored.observe(Provider::Codex, &account, &windows(100, 200, 100));
    assert!(restored.dispatch(&mut sink).is_empty());
    restored.observe(Provider::Codex, &account, &windows(300, 1000, 0));
    clock.set(1000 + 86_400);
    assert!(restored.dispatch(&mut sink).is_empty());
    assert_eq!(sink.alerts.len(), 1);
}

#[test]
fn reset_alert_delivery_can_retry_and_corrected_or_removed_windows_do_not_alert() {
    let clock = StubClock::default();
    let account = AccountId::new("one").unwrap();
    let mut engine = ResetAlertEngine::new(clock.clone(), true);
    engine.observe(Provider::Claude, &account, &windows(0, 900, 0));
    clock.set(100);
    engine.observe(Provider::Claude, &account, &windows(100, 1200, 10));
    assert_eq!(engine.next_due_at(), Some(Timestamp(1200)));
    clock.set(900);
    let mut sink = Notifications {
        fail: true,
        ..Notifications::default()
    };
    assert!(engine.dispatch(&mut sink).is_empty());
    clock.set(1200);
    let denied = engine.dispatch(&mut sink);
    assert_eq!(denied[0].1, Err(NotifyError::PermissionDenied));
    sink.fail = false;
    assert_eq!(engine.dispatch(&mut sink).len(), 1);
    assert!(engine.dispatch(&mut sink).is_empty());
    engine.observe(Provider::Claude, &account, &windows(1200, 1500, 20));
    engine.remove_account(Provider::Claude, &account);
    clock.set(1500);
    assert!(engine.dispatch(&mut sink).is_empty());
}

#[test]
fn inhibitor_pipe_releases_when_its_owner_is_killed() {
    const FIXTURE: &str = "SWITCHER_TEST_INHIBIT_CRASH_FIXTURE";
    if let Some(directory) = std::env::var_os(FIXTURE) {
        let directory = PathBuf::from(directory);
        let _hold = SystemdInhibit::at(directory.join("inhibit-fixture"))
            .acquire(AwakeOptions::default())
            .unwrap();
        fs::write(directory.join("acquired"), "").unwrap();
        std::thread::sleep(std::time::Duration::from_secs(5));
        return;
    }
    let temp = Temp::new();
    let helper = temp.0.join("inhibit-fixture");
    let released = temp.0.join("released");
    fs::write(
        &helper,
        format!(
            "#!/bin/sh\nshift 4\n\"$@\"\ntouch '{}'\n",
            released.display()
        ),
    )
    .unwrap();
    fs::set_permissions(&helper, fs::Permissions::from_mode(0o700)).unwrap();
    let mut child = std::process::Command::new(std::env::current_exe().unwrap())
        .args([
            "--exact",
            "inhibitor_pipe_releases_when_its_owner_is_killed",
        ])
        .env(FIXTURE, &temp.0)
        .stdout(std::process::Stdio::null())
        .spawn()
        .unwrap();
    let wait_for = |path: &Path| {
        let start = std::time::Instant::now();
        while start.elapsed() < std::time::Duration::from_secs(2) {
            if path.exists() {
                return true;
            }
            std::thread::sleep(std::time::Duration::from_millis(10));
        }
        path.exists()
    };
    let acquired = wait_for(&temp.0.join("acquired"));
    child.kill().unwrap();
    assert!(!child.wait().unwrap().success());
    assert!(acquired);
    assert!(wait_for(&released));
}
