use std::collections::{BTreeMap, BTreeSet};
use std::fs;
use std::os::unix::fs::PermissionsExt;
use std::path::PathBuf;
use std::sync::{
    atomic::{AtomicUsize, Ordering},
    Barrier, Mutex,
};
use std::thread;
use switcher_core::*;
use switcher_core::{SnapshotReader, StateError, StateStore};

fn manual(hold_until: Option<Timestamp>) -> SelectionIntent {
    SelectionIntent::Manual { hold_until }
}

const P: Provider = Provider::Claude;
const NOW: Timestamp = Timestamp(1000);
struct Fixture(PathBuf);

impl Fixture {
    fn new() -> Self {
        static NEXT: AtomicUsize = AtomicUsize::new(0);
        let root = std::env::temp_dir().join(format!(
            "switcher-{}-{}",
            std::process::id(),
            NEXT.fetch_add(1, Ordering::Relaxed)
        ));
        fs::create_dir(&root).unwrap();
        Self(root)
    }
    fn path(&self) -> PathBuf {
        self.0.join("private/state.db")
    }
    fn open(&self) -> StateStore {
        StateStore::open(self.path()).unwrap()
    }
    fn reader(&self) -> SnapshotReader {
        SnapshotReader::open(self.path()).unwrap()
    }
    fn pair(&self) -> (StateStore, Revision) {
        let mut writer = self.open();
        for name in ["a", "b"] {
            add(&mut writer, name);
        }
        let rev = writer.load_provider_state(P).unwrap().revision;
        let rev = writer
            .commit_selection(P, rev, &id("a"), manual(None))
            .unwrap();
        (writer, rev)
    }
}
impl Drop for Fixture {
    fn drop(&mut self) {
        fs::remove_dir_all(&self.0).unwrap();
    }
}
fn id(s: &str) -> AccountId {
    AccountId::new(s).unwrap()
}
fn account(name: &str) -> AccountRecord {
    let mut a = AccountRecord::new(id(name));
    a.email = "same@example.invalid".into();
    a.has_binding = true;
    a.native_account_id = Some(format!("native-{name}"));
    a
}
fn add(writer: &mut StateStore, name: &str) -> Revision {
    writer
        .upsert_account(P, &account(name), Some(&format!("binding-{name}")))
        .unwrap()
}
fn windows() -> Vec<UsageWindow> {
    [
        WindowKind::Weekly,
        WindowKind::Monthly,
        WindowKind::Session,
        WindowKind::Fable,
        WindowKind::ModelSpecific("a\"b'c🦀".into()),
    ]
    .into_iter()
    .enumerate()
    .map(|(i, kind)| UsageWindow {
        kind,
        used_percent: Percent::new(i as u8).unwrap(),
        resets_at: (i > 0).then_some(Timestamp(2000)),
    })
    .collect()
}

#[test]
fn private_database_single_writer_and_read_only_open() {
    let f = Fixture::new();
    assert!(SnapshotReader::open(f.path()).is_err());
    assert!(!f.path().exists());
    let writer = f.open();
    assert_eq!(
        fs::metadata(f.path()).unwrap().permissions().mode() & 0o777,
        0o600
    );
    assert_eq!(
        fs::metadata(f.path().parent().unwrap())
            .unwrap()
            .permissions()
            .mode()
            & 0o777,
        0o700
    );
    assert!(matches!(
        StateStore::open(f.path()),
        Err(StateError::WriterBusy)
    ));
    let mut reader = f.reader();
    for p in Provider::ALL {
        let s = reader.read_selection(p).unwrap();
        assert!(s.active.is_none() && s.revision == Revision(0));
    }
    drop(writer);
    drop(f.open());
}

#[test]
fn settings_and_account_fields_survive_reopen() {
    let f = Fixture::new();
    let mut writer = f.open();
    let expected_bool_keys = [
        "merge_accounts",
        "compact_accounts",
        "menu_usage_bars",
        "antigravity_other_models",
        "reset_notifications",
        "auto_use_reset",
        "auto_switch_claude",
    ];
    let initial = writer.get_settings().unwrap();
    let expected_initial: BTreeMap<String, String> = expected_bool_keys
        .into_iter()
        .map(|k| (k.to_owned(), "false".to_owned()))
        .collect();
    assert_eq!(initial, expected_initial);
    assert!(!writer.load_provider_state(P).unwrap().auto_use_reset);
    for key in expected_bool_keys {
        assert!(matches!(
            writer.set_setting(key, "invalid"),
            Err(StateError::Invalid(_))
        ));
        writer.set_setting(key, true).unwrap();
    }
    writer.set_setting("general", "quote ' ;").unwrap();
    let mut a = account("a");
    a.plan_tier = PlanTier::Paid("team".into());
    a.usage = Observation::Stale {
        value: windows(),
        observed_at: NOW,
    };
    a.health = AccountHealth {
        last_success: Some(NOW),
        needs_relogin: true,
        transient_error_until: Some(Timestamp(1100)),
    };
    a.exhausted_until = Some(Timestamp(1400));
    a.refused_until = Some(Timestamp(1500));
    a.manual_hold_until = Some(Timestamp(1600));
    a.auto_switch_cooldown_until = Some(Timestamp(1700));
    a.reset_state = ResetPolicyState {
        pending_reset: true,
        last_auto_reset_at: Some(NOW),
        fable_empty_bank_until: Some(Timestamp(1800)),
        auto_use_override: Some(false),
        auto_use_fable: true,
        banked_reset_available: true,
    };
    a.account_revision = writer.upsert_account(P, &a, Some("one")).unwrap();
    writer
        .upsert_account(Provider::Codex, &account("b"), Some("two"))
        .unwrap();
    assert!(matches!(
        writer.upsert_account(Provider::Codex, &a, Some("three")),
        Err(StateError::Invalid(_))
    ));
    drop(writer);
    let mut writer = f.open();
    let state = writer.load_provider_state(P).unwrap();
    assert!(state.claude_auto_switch && state.auto_use_reset);
    assert_eq!(state.accounts, [a.clone()]);
    let mut expected_after: BTreeMap<String, String> = expected_bool_keys
        .into_iter()
        .map(|k| (k.to_owned(), "true".to_owned()))
        .collect();
    expected_after.insert("general".to_owned(), "quote ' ;".to_owned());
    assert_eq!(writer.get_settings().unwrap(), expected_after);
    assert_eq!(
        writer
            .load_provider_state(Provider::Codex)
            .unwrap()
            .accounts[0]
            .id,
        id("b")
    );
    a.plan_tier = PlanTier::Free;
    writer.upsert_account(P, &a, Some("one")).unwrap();
    assert_eq!(
        writer.load_provider_state(P).unwrap().accounts[0].plan_tier,
        PlanTier::Free
    );
}

#[test]
fn independent_snapshots_survive_service_restart() {
    let f = Fixture::new();
    let (mut w, rev) = f.pair();
    let expected = w
        .commit_selection(P, rev, &id("b"), manual(Some(Timestamp(4600))))
        .unwrap();
    drop(w);
    let mut reader = f.reader();
    let snapshot = reader.read_selection(P).unwrap();
    assert_eq!(snapshot.active, Some(id("b")));
    assert_eq!(snapshot.hand_picked, snapshot.active);
    assert_eq!(snapshot.revision, expected);
    assert_eq!(snapshot.binding_ref.as_deref(), Some("binding-b"));
    assert_eq!(snapshot.manual_hold_until, Some(Timestamp(4600)));
    let mut w = f.open();
    assert_eq!(w.load_provider_state(P).unwrap().hand_picked, Some(id("b")));
    w.commit_selection(P, expected, &id("a"), manual(None))
        .unwrap();
    assert_eq!(reader.read_selection(P).unwrap().active, Some(id("a")));
}

#[test]
fn stale_cas_and_duplicate_pick_change_nothing() {
    let f = Fixture::new();
    let (mut w, rev) = f.pair();
    let prior = w.load_provider_state(P).unwrap();
    let stale = Revision(rev.0 - 1);
    assert!(matches!(
        w.commit_selection(P, stale, &id("b"), manual(None)),
        Err(StateError::Conflict { expected, actual }) if expected == stale && actual == rev
    ));
    assert_eq!(w.load_provider_state(P).unwrap(), prior);
    assert_eq!(
        w.commit_selection(P, rev, &id("a"), manual(None)).unwrap(),
        rev
    );
    assert_eq!(w.load_provider_state(P).unwrap(), prior);
}

#[test]
fn observations_cannot_cross_a_pick_removal_or_reenrollment() {
    let f = Fixture::new();
    let (mut w, rev) = f.pair();
    let old = w.load_provider_state(P).unwrap().accounts[0].account_revision;
    w.commit_selection(P, rev, &id("b"), manual(None)).unwrap();
    let before = w.load_provider_state(P).unwrap();
    assert!(!w
        .record_observation(&id("a"), old, &windows(), NOW)
        .unwrap());
    assert_eq!(w.load_provider_state(P).unwrap(), before);
    let old = before.accounts[0].account_revision;
    w.remove_account(&id("a"), NOW, &LocalDayEnds::new())
        .unwrap();
    let after_remove = w.load_provider_state(P).unwrap();
    assert_eq!(
        after_remove
            .accounts
            .iter()
            .map(|a| a.id.clone())
            .collect::<Vec<_>>(),
        vec![id("b")]
    );
    assert!(!w
        .record_observation(&id("a"), old, &windows(), NOW)
        .unwrap());
    assert_eq!(w.load_provider_state(P).unwrap(), after_remove);
    let new = add(&mut w, "a");
    let after_reenroll = w.load_provider_state(P).unwrap();
    assert!(!w
        .record_observation(&id("a"), old, &windows(), NOW)
        .unwrap());
    assert_eq!(w.load_provider_state(P).unwrap(), after_reenroll);
    assert!(w
        .record_observation(&id("a"), new, &windows(), NOW)
        .unwrap());
    let after_valid = w.load_provider_state(P).unwrap();
    for at in [NOW, Timestamp(999)] {
        assert!(!w.record_observation(&id("a"), new, &[], at).unwrap());
        assert_eq!(w.load_provider_state(P).unwrap(), after_valid);
    }
    let state = w.load_provider_state(P).unwrap();
    assert_eq!(state.hand_picked, Some(id("b")));
    let a = state.account(&id("a")).unwrap();
    assert_eq!(a.quota_revision, Revision(1));
    assert_eq!(a.health.last_success, Some(NOW));
    assert_eq!(
        a.usage,
        Observation::Current {
            value: windows(),
            observed_at: NOW
        }
    );
}

#[test]
fn deactivation_keeps_policy_removal_clears_selection_and_policy() {
    let f = Fixture::new();
    let (mut w, _) = f.pair();
    let today: EndDate = "2026-01-03".parse().unwrap();
    let reserve = Some(ReserveLimit::new(20).unwrap());
    let mut a = w.load_provider_state(P).unwrap().accounts[0].clone();
    let prior = w.load_provider_state(P).unwrap();
    a.reserve = reserve;
    a.end_date = Some("2026-01-02".parse().unwrap());
    assert!(matches!(
        w.save_account_policy(&a, today),
        Err(StateError::Invalid(_))
    ));
    assert_eq!(w.load_provider_state(P).unwrap(), prior);
    a.end_date = Some(today);
    w.save_account_policy(&a, today).unwrap();
    let ends = LocalDayEnds::new();
    w.set_inactive(&id("a"), true, NOW, &ends).unwrap();
    let state = w.load_provider_state(P).unwrap();
    assert_eq!(state.active, Some(id("b")));
    assert_eq!(state.hand_picked, None);
    assert!(state.accounts[0].inactive);
    assert_eq!(state.accounts[0].reserve, reserve);
    assert_eq!(state.accounts[0].end_date, Some(today));
    assert!(matches!(
        w.commit_selection(P, state.revision, &id("a"), manual(None)),
        Err(StateError::NotFound)
    ));
    assert_eq!(w.load_provider_state(P).unwrap(), state);
    w.set_inactive(&id("a"), false, NOW, &ends).unwrap();
    let rev = w.load_provider_state(P).unwrap().revision;
    w.commit_selection(P, rev, &id("a"), manual(None)).unwrap();
    w.remove_account(&id("a"), NOW, &ends).unwrap();
    let state = w.load_provider_state(P).unwrap();
    assert_eq!(state.active, Some(id("b")));
    assert_eq!(state.hand_picked, None);
    assert_eq!(state.accounts.len(), 1);
    w.remove_account(&id("b"), NOW, &ends).unwrap();
    add(&mut w, "a");
    let state = w.load_provider_state(P).unwrap();
    assert_eq!(state.active, None);
    assert_eq!(state.accounts[0].reserve, None);
    assert_eq!(state.accounts[0].end_date, None);
}

#[test]
fn cooldown_is_committed_with_automatic_move() {
    let f = Fixture::new();
    let (mut w, rev) = f.pair();
    let until = NOW.after(AUTO_SWITCH_COOLDOWN_SECS);
    w.commit_auto_switch(P, rev, &id("b"), until).unwrap();
    drop(w);
    let state = f.open().load_provider_state(P).unwrap();
    assert_eq!(state.active, Some(id("b")));
    assert_eq!(state.hand_picked, None);
    assert_eq!(state.accounts[0].auto_switch_cooldown_until, Some(until));
    assert_eq!(state.accounts[1].auto_switch_cooldown_until, None);
}

#[test]
fn concurrent_snapshots_never_mix_revision_identity_and_binding() {
    let f = Fixture::new();
    let (mut writer, base) = f.pair();
    let committed = Mutex::new(BTreeMap::from([(base, "a")]));
    let observed = Mutex::new(Vec::<(Revision, &'static str)>::new());
    let done = std::sync::atomic::AtomicBool::new(false);
    let barrier = Barrier::new(5);
    let mut final_rev = base;
    thread::scope(|scope| {
        for _ in 0..4 {
            scope.spawn(|| {
                let mut reader = f.reader();
                let mut last = base;
                let mut local = Vec::new();
                barrier.wait();
                loop {
                    let s = reader.read_selection(P).unwrap();
                    assert!(s.revision >= last);
                    last = s.revision;
                    let name = match s.active.as_ref().map(AccountId::as_str) {
                        Some("a") => "a",
                        Some("b") => "b",
                        other => panic!("unexpected active selection: {other:?}"),
                    };
                    assert_eq!(s.hand_picked, s.active);
                    assert_eq!(s.binding_ref, Some(format!("binding-{name}")));
                    assert_eq!(s.native_account_id, Some(format!("native-{name}")));
                    local.push((s.revision, name));
                    if done.load(Ordering::Acquire) {
                        break;
                    }
                }
                observed.lock().unwrap().extend(local);
            });
        }
        struct DoneGuard<'a>(&'a std::sync::atomic::AtomicBool);
        impl Drop for DoneGuard<'_> {
            fn drop(&mut self) {
                self.0.store(true, Ordering::Release);
            }
        }
        let _guard = DoneGuard(&done);
        let mut rev = base;
        barrier.wait();
        for i in 1..=200 {
            let name = if i % 2 == 0 { "a" } else { "b" };
            let next = writer
                .commit_selection(P, rev, &id(name), manual(None))
                .unwrap();
            assert!(next > rev);
            committed.lock().unwrap().insert(next, name);
            rev = next;
        }
        final_rev = rev;
    });
    let committed = committed.into_inner().unwrap();
    let seen = observed.into_inner().unwrap();
    let mut distinct = BTreeSet::new();
    for (rev, name) in seen {
        assert_eq!(
            committed.get(&rev),
            Some(&name),
            "revision {rev:?} mismatched committed account"
        );
        distinct.insert(rev);
    }
    assert!(
        distinct.len() > 1,
        "readers only observed a single revision: {distinct:?}"
    );
    let end = f.reader().read_selection(P).unwrap();
    assert_eq!(end.revision, final_rev);
    assert_eq!(end.active, Some(id("a")));
    assert_eq!(end.binding_ref.as_deref(), Some("binding-a"));
}

#[test]
fn corrupt_database_is_an_error_not_an_empty_selection() {
    let f = Fixture::new();
    fs::create_dir(f.path().parent().unwrap()).unwrap();
    let data = b"invalid database header";
    fs::write(f.path(), data).unwrap();
    assert!(SnapshotReader::open(f.path()).is_err());
    assert!(StateStore::open(f.path()).is_err());
    assert_eq!(fs::read(f.path()).unwrap(), data);
}

#[test]
fn antigravity_requires_an_explicit_new_pick_after_deactivation() {
    let f = Fixture::new();
    let mut w = f.open();
    let p = Provider::Antigravity;
    for name in ["a", "b"] {
        w.upsert_account(p, &account(name), Some(name)).unwrap();
    }
    let rev = w.load_provider_state(p).unwrap().revision;
    let rev = w.commit_selection(p, rev, &id("a"), manual(None)).unwrap();
    let before = w.load_provider_state(p).unwrap();
    assert!(matches!(
        w.commit_auto_switch(p, rev, &id("b"), NOW),
        Err(StateError::Invalid(_))
    ));
    assert_eq!(w.load_provider_state(p).unwrap(), before);
    w.set_inactive(&id("a"), true, NOW, &LocalDayEnds::new())
        .unwrap();
    let state = w.load_provider_state(p).unwrap();
    assert_eq!(state.active, None);
    assert_eq!(state.hand_picked, None);
    w.commit_selection(p, state.revision, &id("b"), manual(None))
        .unwrap();
    assert_eq!(f.reader().read_selection(p).unwrap().active, Some(id("b")));
}

#[test]
fn successful_observation_clears_health_and_pending_reset_and_invalidates_old_policy() {
    let f = Fixture::new();
    let mut w = f.open();
    let mut a = account("a");
    a.reset_state.pending_reset = true;
    a.health.transient_error_until = Some(Timestamp(4100));
    a.health.needs_relogin = true;
    let generation = w.upsert_account(P, &a, Some("binding")).unwrap();
    let before = w.load_provider_state(P).unwrap();
    assert!(before.accounts[0].reset_state.pending_reset);
    assert!(before.accounts[0].health.needs_relogin);
    assert_eq!(
        before.accounts[0].health.transient_error_until,
        Some(Timestamp(4100))
    );
    assert!(w
        .record_observation(&id("a"), generation, &[], NOW)
        .unwrap());
    let after_obs = w.load_provider_state(P).unwrap();
    assert!(matches!(
        w.commit_selection(P, before.revision, &id("a"), manual(None)),
        Err(StateError::Conflict { .. })
    ));
    assert!(matches!(
        w.upsert_account(P, &before.accounts[0], Some("old")),
        Err(StateError::Invalid(_))
    ));
    let state = w.load_provider_state(P).unwrap();
    assert_eq!(state, after_obs);
    let a = &state.accounts[0];
    assert_eq!(
        a.health,
        AccountHealth {
            last_success: Some(NOW),
            ..Default::default()
        }
    );
    assert!(!a.reset_state.pending_reset);
    assert_eq!(
        a.usage,
        Observation::Current {
            value: vec![],
            observed_at: NOW
        }
    );
}

#[test]
fn launch_snapshot_tracks_routing_flags_and_relogin_gate() {
    let f = Fixture::new();
    let mut w = f.open();
    let mut relogin = account("relogin");
    relogin.health.needs_relogin = true;
    w.upsert_account(P, &relogin, Some("profile:/tmp/relogin"))
        .unwrap();
    let before = w.load_provider_state(P).unwrap();
    assert!(matches!(
        w.commit_selection(P, before.revision, &id("relogin"), manual(None)),
        Err(StateError::NotFound)
    ));
    assert_eq!(w.load_provider_state(P).unwrap(), before);

    add(&mut w, "ready");
    let rev = w.load_provider_state(P).unwrap().revision;
    w.commit_selection(P, rev, &id("ready"), manual(None))
        .unwrap();
    let mut reader = f.reader();
    let snap = reader.read_launch_snapshot(P).unwrap();
    assert!(!snap.handed_back);
    assert!(snap.codex_managed);
    assert_eq!(snap.agy_mode, AntigravityMode::Unprompted);
    assert!(!snap.agy_mode.allows_multi_switch());
    assert_eq!(snap.selection.active, Some(id("ready")));

    w.set_settings(&[
        ("handed_back", "true".into()),
        ("codex.managed", "false".into()),
        ("agy.mode", "multi".into()),
    ])
    .unwrap();
    let snap = reader.read_launch_snapshot(P).unwrap();
    assert!(snap.handed_back);
    assert!(!snap.codex_managed);
    assert_eq!(snap.agy_mode, AntigravityMode::Multi);
    assert!(snap.agy_mode.allows_multi_switch());
}

#[test]
fn v1_reopen_reconciles_missing_providers_and_settings() {
    let f = Fixture::new();
    drop(f.open());
    {
        let db = switcher_core::sqlite::Connection::open(&f.path(), false).unwrap();
        db.execute("DELETE FROM providers WHERE provider='copilot'", &[])
            .unwrap();
        db.execute("DELETE FROM settings WHERE key='reset_notifications'", &[])
            .unwrap();
    }
    let w = f.open();
    let providers: BTreeSet<String> = w
        .providers()
        .unwrap()
        .into_iter()
        .map(|(p, _, _)| p.as_str().to_owned())
        .collect();
    let expected_providers: BTreeSet<String> = [
        "claude",
        "codex",
        "antigravity",
        "grok",
        "opencode",
        "gemini",
        "copilot",
    ]
    .into_iter()
    .map(str::to_owned)
    .collect();
    assert_eq!(providers, expected_providers);
    assert_eq!(
        w.get_settings()
            .unwrap()
            .get("reset_notifications")
            .map(String::as_str),
        Some("false")
    );
}

#[test]
fn file_lock_unlocks_on_drop_and_staged_file_sets_mode() {
    let f = Fixture::new();
    let lock_path = f.0.join("guard.lock");
    {
        let _guard = FileLock::try_lock_exclusive_file(&lock_path).unwrap();
        assert!(FileLock::try_lock_exclusive_file(&lock_path).is_err());
    }
    let _reacquired = FileLock::try_lock_exclusive_file(&lock_path).unwrap();
    let dst = f.0.join("exec.bin");
    let script = b"#!/bin/sh\necho ok\n";
    StagedFile::write(&f.0, script, 0o755)
        .unwrap()
        .replace(&dst)
        .unwrap();
    assert_eq!(fs::read(&dst).unwrap(), script);
    assert_eq!(
        fs::metadata(&dst).unwrap().permissions().mode() & 0o777,
        0o755
    );
}

#[test]
fn provider_shims_and_account_bindings_parse_independently() {
    for (shim, expected) in [
        ("claude", Provider::Claude),
        ("codex", Provider::Codex),
        ("agy", Provider::Antigravity),
        ("antigravity", Provider::Antigravity),
        ("grok", Provider::Grok),
        ("opencode", Provider::OpenCode),
        ("gemini", Provider::Gemini),
        ("copilot", Provider::Copilot),
    ] {
        assert_eq!(
            Provider::from_argv0(std::ffi::OsStr::new(shim)),
            Some(expected)
        );
    }
    assert!(AccountBinding::parse("profile:/tmp/a")
        .unwrap()
        .is_launchable());
    assert!(AccountBinding::parse("harness:codex:acc1")
        .unwrap()
        .is_launchable());
    assert!(AccountBinding::parse("local:key:abc")
        .unwrap()
        .is_simulated());
}

#[test]
fn launch_cache_tracks_live_wal_fast_switches_and_final_checkpoint() {
    use launch_cache::{read_launch_cache, CachedLaunch::*};

    let f = Fixture::new();
    let db = f.path();
    let cache = db.with_added_extension("launch");
    let mut store = f.open();
    assert_eq!(read_launch_cache(&db, P), Some(Passthrough));
    assert_eq!(
        cache.metadata().unwrap().permissions().mode() & 0o777,
        0o600
    );
    for (name, binding) in [("a", "profile:/tmp/a"), ("b", "harness:claude:b")] {
        store
            .upsert_account(P, &account(name), Some(binding))
            .unwrap();
    }
    let rev = store.load_provider_state(P).unwrap().revision;
    let rev = store
        .commit_selection(P, rev, &id("a"), manual(None))
        .unwrap();
    let first = fs::read(&cache).unwrap();
    assert_eq!(&first[..8], b"SWLNCH01");
    assert_eq!(&first[8..12], &243u32.to_le_bytes());
    assert_eq!(&first[84..88], &1u32.to_be_bytes());
    assert_eq!(&first[100..104], &1u32.to_le_bytes());
    assert_eq!(&first[180..188], &[1, 0, 236, 0, 6, 0, 0, 0]);
    assert_eq!(&first[236..], b"/tmp/a\0");
    assert_eq!(read_launch_cache(&db, P), Some(ProfileDir("/tmp/a".into())));

    let rev = store.commit_auto_switch(P, rev, &id("b"), NOW).unwrap();
    assert_eq!(read_launch_cache(&db, P), Some(ManagedHarness(id("b"))));
    store
        .commit_selection(P, rev, &id("a"), manual(None))
        .unwrap();
    assert_eq!(read_launch_cache(&db, P), Some(ProfileDir("/tmp/a".into())));
    let mut current = fs::read(&cache).unwrap();
    fs::write(&cache, &first).unwrap();
    assert_eq!(read_launch_cache(&db, P), None);

    current[128..176].copy_from_slice(&first[128..176]);
    let checksum = current[16..].iter().fold(2166136261u32, |hash, &byte| {
        (hash ^ u32::from(byte)).wrapping_mul(16777619)
    });
    current[12..16].copy_from_slice(&checksum.to_le_bytes());
    fs::write(&cache, current).unwrap();
    assert_eq!(read_launch_cache(&db, P), None);

    drop(store);
    assert_eq!(&fs::read(&cache).unwrap()[100..176], &[0; 76]);
    assert_eq!(read_launch_cache(&db, P), Some(ProfileDir("/tmp/a".into())));
}

#[test]
fn launch_cache_requires_a_clean_checkpoint_on_shutdown() {
    use launch_cache::{read_launch_cache, CachedLaunch::ProfileDir};

    let f = Fixture::new();
    let db = f.path();
    let cache = db.with_added_extension("launch");
    let mut store = f.open();
    let rev = store
        .upsert_account(P, &account("a"), Some("profile:/tmp/a"))
        .unwrap();
    store
        .commit_selection(P, rev, &id("a"), manual(None))
        .unwrap();
    drop(store);
    assert_eq!(read_launch_cache(&db, P), Some(ProfileDir("/tmp/a".into())));

    let mut store = f.open();
    store.set_setting("handed_back", true).unwrap();
    // SnapshotReader finishes each read before returning. Hold its underlying
    // kind of read-only transaction open so TRUNCATE cannot reset the WAL.
    let mut reader = sqlite::Connection::open(&db, true).unwrap();
    reader
        .transaction(false, |db| {
            let row = db.one("SELECT value FROM settings WHERE key='handed_back'", &[])?;
            assert_eq!(row.required(0)?, "true");
            assert!(cache.is_file());
            drop(store);
            assert!(!cache.try_exists().unwrap());
            Ok(())
        })
        .unwrap();
    assert_eq!(read_launch_cache(&db, P), None);
}

#[test]
fn launch_cache_rejects_external_commits_and_corrupt_database() {
    use launch_cache::{
        read_launch_cache,
        CachedLaunch::{Passthrough, ProfileDir},
    };

    let f = Fixture::new();
    let db = f.path();
    let mut store = f.open();
    let rev = store
        .upsert_account(P, &account("a"), Some("profile:/tmp/a"))
        .unwrap();
    store
        .commit_selection(P, rev, &id("a"), manual(None))
        .unwrap();
    assert_eq!(read_launch_cache(&db, P), Some(ProfileDir("/tmp/a".into())));
    {
        let other = sqlite::Connection::open(&db, false).unwrap();
        other
            .execute("INSERT INTO settings VALUES('handed_back','true')", &[])
            .unwrap();
        assert_eq!(read_launch_cache(&db, P), None);
    }
    drop(store);
    // Shutdown reloads the external commit after checkpointing it.
    assert_eq!(read_launch_cache(&db, P), Some(Passthrough));

    drop(f.open());
    assert_eq!(read_launch_cache(&db, P), Some(Passthrough));
    {
        let other = sqlite::Connection::open(&db, false).unwrap();
        other
            .execute("DELETE FROM settings WHERE key='handed_back'", &[])
            .unwrap();
    }
    assert_eq!(read_launch_cache(&db, P), None);
    drop(f.open());
    assert_eq!(read_launch_cache(&db, P), Some(ProfileDir("/tmp/a".into())));
    fs::write(&db, "corrupt").unwrap();
    assert_eq!(read_launch_cache(&db, P), None);
}

#[test]
fn launch_cache_preserves_routing_gates_and_binding_errors() {
    use launch_cache::{read_launch_cache, CachedLaunch::*};
    let f = Fixture::new();
    let db = f.path();
    let mut store = f.open();
    for (p, name, binding) in [
        (P, "a", "local:unverified"),
        (Provider::Codex, "b", "harness:codex:b"),
        (Provider::Antigravity, "c", "profile:/tmp/c"),
        (Provider::Grok, "d", "harness:codex:d"),
        (Provider::Copilot, "..", "harness:copilot:.."),
    ] {
        store
            .upsert_account(p, &account(name), Some(binding))
            .unwrap();
        let rev = store.load_provider_state(p).unwrap().revision;
        store
            .commit_selection(p, rev, &id(name), manual(None))
            .unwrap();
    }
    assert_eq!(read_launch_cache(&db, P), None);
    assert_eq!(read_launch_cache(&db, Provider::Grok), None);
    assert_eq!(read_launch_cache(&db, Provider::Copilot), None);
    assert_eq!(
        read_launch_cache(&db, Provider::Codex),
        Some(ManagedHarness(id("b")))
    );
    assert_eq!(
        read_launch_cache(&db, Provider::Antigravity),
        Some(Passthrough)
    );
    store
        .set_settings(&[
            ("codex.managed", "false".into()),
            ("agy.mode", "multi".into()),
        ])
        .unwrap();
    assert_eq!(read_launch_cache(&db, Provider::Codex), Some(Passthrough));
    assert_eq!(
        read_launch_cache(&db, Provider::Antigravity),
        Some(ProfileDir("/tmp/c".into()))
    );
    store.set_setting("handed_back", true).unwrap();
    assert_eq!(read_launch_cache(&db, P), Some(Passthrough));
    store.set_setting("handed_back", false).unwrap();
    store
        .remove_account(&id("a"), NOW, &LocalDayEnds::new())
        .unwrap();
    assert_eq!(read_launch_cache(&db, P), Some(Passthrough));
}

#[test]
fn launch_cache_is_optional_and_rejects_invalid_files() {
    use launch_cache::{read_launch_cache, CachedLaunch::Passthrough};
    let f = Fixture::new();
    let db = f.path();
    let cache = db.with_added_extension("launch");
    fs::create_dir_all(&cache).unwrap();
    let mut store = f.open();
    store.set_setting("handed_back", true).unwrap();
    assert_eq!(
        f.reader().setting("handed_back").unwrap().as_deref(),
        Some("true")
    );
    assert_eq!(read_launch_cache(&db, P), None);
    store.set_setting("handed_back", false).unwrap();
    fs::remove_dir(&cache).unwrap();
    drop(store);
    assert_eq!(read_launch_cache(&db, P), Some(Passthrough));
    let wal = db.with_file_name("state.db-wal");
    fs::write(&wal, []).unwrap();
    assert_eq!(read_launch_cache(&db, P), Some(Passthrough));
    fs::write(&wal, "unrecovered").unwrap();
    assert_eq!(read_launch_cache(&db, P), None);
    fs::remove_file(wal).unwrap();
    let mut bytes = fs::read(&cache).unwrap();
    bytes[176] ^= 1;
    fs::write(&cache, bytes).unwrap();
    assert_eq!(read_launch_cache(&db, P), None);
    fs::write(&cache, [0; 4097]).unwrap();
    assert_eq!(read_launch_cache(&db, P), None);
}
