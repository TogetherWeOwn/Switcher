//! Empirical counterexample replays from Switcher's formal verification models.
//!
//! Each test executes a TLC counterexample step by step against the real Rust
//! implementation and asserts the invariant that the model says is violated.
//! Tests are marked `#[ignore]` so baseline CI stays green while unfixed
//! findings remain runnable and fail deterministically under `-- --ignored`.

use std::fs;
use std::path::PathBuf;
use std::sync::atomic::{AtomicUsize, Ordering};
use switcher_core::{
    AccountId, AccountRecord, LocalDayEnds, Percent, Provider, SnapshotReader, StateError,
    StateStore, Timestamp, UsageWindow, WindowKind,
};

struct Fixture(PathBuf);

impl Fixture {
    fn new(name: &str) -> Self {
        static NEXT: AtomicUsize = AtomicUsize::new(0);
        let root = std::env::temp_dir().join(format!(
            "switcher-fv-core-{}-{}-{name}",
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
}

impl Drop for Fixture {
    fn drop(&mut self) {
        let _ = fs::remove_dir_all(&self.0);
    }
}

fn account(id: &str) -> AccountRecord {
    let mut a = AccountRecord::new(AccountId::new(id).unwrap());
    a.email = format!("{id}@example.invalid");
    a.has_binding = true;
    a.native_account_id = Some(format!("native-{id}"));
    a
}

#[test]
#[ignore = "confirmed formal-verification finding (AccountSelection / NoDeletedAccountResurrection): stale upsert_account resurrects a deleted account"]
fn f1_stale_upsert_resurrects_deleted_account() {
    let f = Fixture::new("f1");
    let mut store = f.open();
    let a1 = AccountId::new("a1").unwrap();
    let a2 = AccountId::new("a2").unwrap();
    store
        .upsert_account(Provider::Codex, &account("a1"), Some("binding-a1"))
        .unwrap();
    store
        .upsert_account(Provider::Codex, &account("a2"), Some("binding-a2"))
        .unwrap();
    let rev = store.load_provider_state(Provider::Codex).unwrap().revision;
    store
        .commit_selection(Provider::Codex, rev, &a1, true, None)
        .unwrap();

    // Step 1: worker snapshots primary a1 for an edit.
    let stale_snapshot = store
        .load_provider_state(Provider::Codex)
        .unwrap()
        .account(&a1)
        .unwrap()
        .clone();

    // Step 2: remove primary a1 and fail over to standby a2.
    store
        .remove_account(&a1, Timestamp(1000), &LocalDayEnds::default())
        .unwrap();
    let after_remove = store.load_provider_state(Provider::Codex).unwrap();
    assert!(after_remove.account(&a1).is_none());
    assert_eq!(after_remove.active.as_ref(), Some(&a2));

    // Step 3: stale save submits the pre-delete snapshot to upsert_account.
    // Invariant NoDeletedAccountResurrection: stale update must fail, never recreate a1.
    let res = store.upsert_account(Provider::Codex, &stale_snapshot, Some("binding-a1"));
    assert!(
        matches!(
            res,
            Err(StateError::Invalid(_) | StateError::Conflict { .. })
        ),
        "stale upsert_account resurrected deleted account a1"
    );
    let after_stale = store.load_provider_state(Provider::Codex).unwrap();
    assert!(after_stale.account(&a1).is_none());
    assert_eq!(after_stale.active, Some(a2));
}

#[test]
#[ignore = "confirmed formal-verification finding (AccountSelection / ActiveAccountHealthy): upsert_account with needs_relogin leaves active account selected"]
fn f3_active_account_marked_needs_relogin_remains_selected() {
    let f = Fixture::new("f3");
    let mut store = f.open();
    let a1 = AccountId::new("a1").unwrap();
    store
        .upsert_account(Provider::Codex, &account("a1"), Some("binding-a1"))
        .unwrap();
    let rev = store.load_provider_state(Provider::Codex).unwrap().revision;
    store
        .commit_selection(Provider::Codex, rev, &a1, true, None)
        .unwrap();

    // Step 1: upsert_account marks the currently active account needs_relogin = true.
    let mut updated = store
        .load_provider_state(Provider::Codex)
        .unwrap()
        .account(&a1)
        .unwrap()
        .clone();
    updated.health.needs_relogin = true;
    store
        .upsert_account(Provider::Codex, &updated, Some("binding-a1"))
        .unwrap();

    // Invariant ActiveAccountHealthy: launch snapshot must not keep a needs_relogin account active.
    assert!(
        store
            .load_provider_state(Provider::Codex)
            .unwrap()
            .account(&a1)
            .unwrap()
            .health
            .needs_relogin
    );
    let snap = f.reader().read_launch_snapshot(Provider::Codex).unwrap();
    assert!(
        snap.selection.active.is_none()
            && snap.selection.hand_picked.is_none()
            && snap.selection.binding_ref.is_none(),
        "launch snapshot kept needs_relogin account a1 active"
    );
}

#[test]
#[ignore = "confirmed formal-verification finding (AccountSelection / NoStaleObsAfterFailover): record_observation accepts pre-failover observation"]
fn f5_pre_failover_observation_accepted_by_core() {
    let f = Fixture::new("f5");
    let mut store = f.open();
    let a1 = AccountId::new("a1").unwrap();
    let a2 = AccountId::new("a2").unwrap();
    store
        .upsert_account(Provider::Codex, &account("a1"), Some("binding-a1"))
        .unwrap();
    store
        .upsert_account(Provider::Codex, &account("a2"), Some("binding-a2"))
        .unwrap();
    let rev = store.load_provider_state(Provider::Codex).unwrap().revision;
    store
        .commit_selection(Provider::Codex, rev, &a1, true, None)
        .unwrap();

    // Step 1: worker captures standby a2's account_revision before failover.
    let pre_failover_rev = store
        .load_provider_state(Provider::Codex)
        .unwrap()
        .account(&a2)
        .unwrap()
        .account_revision;

    // Step 2: remove primary a1, failing over active selection to a2.
    store
        .remove_account(&a1, Timestamp(1000), &LocalDayEnds::default())
        .unwrap();
    assert_eq!(
        store.load_provider_state(Provider::Codex).unwrap().active,
        Some(a2.clone())
    );

    // Step 3: core record_observation receives the pre-failover revision for a2.
    let before = store.load_provider_state(Provider::Codex).unwrap();
    let accepted = store
        .record_observation(
            &a2,
            pre_failover_rev,
            &[UsageWindow {
                kind: WindowKind::Weekly,
                used_percent: Percent::new(40).unwrap(),
                resets_at: Some(Timestamp(2000)),
            }],
            Timestamp(1001),
        )
        .unwrap();
    assert!(
        !accepted,
        "core record_observation accepted a pre-failover observation after failover to a2"
    );
    assert_eq!(store.load_provider_state(Provider::Codex).unwrap(), before);
    let current_rev = before.account(&a2).unwrap().account_revision;
    assert!(store
        .record_observation(
            &a2,
            current_rev,
            &[UsageWindow {
                kind: WindowKind::Weekly,
                used_percent: Percent::new(40).unwrap(),
                resets_at: Some(Timestamp(2000)),
            }],
            Timestamp(1002),
        )
        .unwrap());
}
