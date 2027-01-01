use std::path::PathBuf;
use switcher_continuity::*;
use switcher_domain::*;
use switcher_state::StateStore;

const P: Provider = Provider::Codex;
const NOW: Timestamp = Timestamp(50);
const LIMIT: Failure = Failure::ConfirmedLimit {
    until: Timestamp(100),
};

fn id(name: &str) -> AccountId {
    AccountId::new(name).unwrap()
}

struct Fixture(PathBuf);

impl Fixture {
    fn new() -> Self {
        let path = std::env::temp_dir().join(format!(
            "continuity-{}-{:?}",
            std::process::id(),
            std::thread::current().id()
        ));
        std::fs::create_dir(&path).unwrap();
        Self(path)
    }
    fn open(&self) -> StateStore {
        StateStore::open(self.0.join("state.db")).unwrap()
    }
    fn seed(&self, names: &[&str]) -> (StateStore, ProviderPolicyState) {
        let mut store = self.open();
        for name in names {
            let mut a = AccountRecord::new(id(name));
            a.has_binding = true;
            a.reset_state.banked_reset_available = true;
            store.upsert_account(P, &a, Some(name)).unwrap();
        }
        let rev = store.load_provider_state(P).unwrap().revision;
        store
            .commit_selection(P, rev, &id("a"), false, None)
            .unwrap();
        let state = store.load_provider_state(P).unwrap();
        (store, state)
    }
}
impl Drop for Fixture {
    fn drop(&mut self) {
        std::fs::remove_dir_all(&self.0).unwrap();
    }
}

#[derive(Default)]
struct Harness {
    resumes: Vec<(ChatId, String, AccountId)>,
    keys: Vec<String>,
}
impl OfficialHarness for Harness {
    fn resume_turn(
        &mut self,
        chat: &ChatId,
        turn: &str,
        next: &AccountId,
    ) -> switcher_state::Result<()> {
        self.resumes.push((chat.clone(), turn.into(), next.clone()));
        Ok(())
    }
    fn use_reset(&mut self, attempt: &ResetAttempt) -> Receipt {
        self.keys.push(attempt.idempotency_key.clone());
        Receipt::Unknown
    }
}

fn start(c: &mut ContinuityCoordinator, state: &ProviderPolicyState, thread: &str) -> ChatId {
    let chat = ChatId {
        session: "t3-server".into(),
        thread: thread.into(),
    };
    c.begin(&chat, "msg", state).unwrap();
    c.observe(
        &chat,
        "msg",
        state.revision,
        Identity {
            account: id("a"),
            observed_at: Timestamp(49),
        },
    )
    .unwrap();
    chat
}
fn failure(chat: &ChatId, revision: Revision, failure: Failure) -> Refusal<'_> {
    Refusal {
        chat,
        turn: "msg",
        revision,
        failure,
        now: NOW,
    }
}

#[test]
fn t3_threads_keep_pending_approval_and_turn_identity_across_failover() {
    let fixture = Fixture::new();
    let (mut store, s) = fixture.seed(&["a", "b"]);
    let mut c = ContinuityCoordinator::default();
    let mut harness = Harness::default();
    let first = start(&mut c, &s, "thread1");
    let second = start(&mut c, &s, "thread2");
    let third = start(&mut c, &s, "thread3");
    c.tool(&first, "msg", s.revision, "edit", true).unwrap();
    assert!(c.begin(&first, "next", &s).is_err());
    c.finish(&third, "msg", s.revision, true).unwrap();
    let ends = LocalDayEnds::new();
    assert_eq!(
        c.recover(
            &mut store,
            failure(&second, s.revision, LIMIT),
            &ends,
            &mut harness
        )
        .unwrap(),
        RefusalDecision::Switch(id("b"))
    );
    for chat in [&first, &second, &third] {
        assert_eq!(
            c.recover(
                &mut store,
                failure(chat, s.revision, LIMIT),
                &ends,
                &mut harness
            )
            .unwrap(),
            RefusalDecision::Stale
        );
    }
    assert_eq!(
        harness.resumes,
        vec![(second.clone(), "msg".into(), id("b"))]
    );
    let updated = store.load_provider_state(P).unwrap();
    assert_eq!(updated.active, Some(id("b")));
    assert_eq!(
        updated.account(&id("a")).unwrap().exhausted_until,
        Some(Timestamp(100))
    );
    assert!(c.finish(&second, "msg", s.revision, false).is_err());
    assert!(c.tool(&second, "msg", s.revision, "late", false).is_err());
    let t = c.turn(&second, "msg").unwrap();
    assert_eq!(t.intended_account, id("b"));
    assert_eq!(t.observed_account.as_ref().unwrap().account, id("a"));
    c.observe(
        &second,
        "msg",
        updated.revision,
        Identity {
            account: id("b"),
            observed_at: NOW,
        },
    )
    .unwrap();
    assert_eq!(
        c.turn(&second, "msg")
            .unwrap()
            .observed_account
            .as_ref()
            .unwrap()
            .account,
        id("b")
    );
    assert_eq!(c.turn(&third, "msg").unwrap().state, TurnState::Cancelled);
    assert_eq!(
        c.turn(&first, "msg").unwrap().state,
        TurnState::AwaitingApproval("edit".into())
    );
    assert_eq!(c.turn(&first, "msg").unwrap().intended_account, id("a"));
    c.resolve_approval(&first, "msg", "edit").unwrap();
    assert!(c.resolve_approval(&first, "msg", "edit").is_err());
    assert!(c.tool(&first, "msg", s.revision, "edit", false).is_err());
    c.finish(&first, "msg", s.revision, false).unwrap();
    c.begin(&first, "next", &updated).unwrap();
    assert_eq!(c.turn(&first, "next").unwrap().intended_account, id("b"));
    assert_eq!(c.turn(&first, "msg").unwrap().state, TurnState::Complete);
    assert!(c
        .tool(&first, "next", updated.revision, "edit", false)
        .is_err());
}

#[test]
fn only_confirmed_limit_changes_selection_and_prior_effect_prevents_resume() {
    let fixture = Fixture::new();
    let (mut store, s) = fixture.seed(&["a", "b"]);
    let mut c = ContinuityCoordinator::default();
    let mut harness = Harness::default();
    for reason in [
        Failure::Throttled,
        Failure::Transient,
        Failure::IncompleteStream,
        LIMIT,
    ] {
        let chat = start(&mut c, &s, &format!("{reason:?}"));
        if reason == LIMIT {
            c.tool(&chat, "msg", s.revision, "background", false)
                .unwrap();
        }
        assert_eq!(
            c.recover(
                &mut store,
                failure(&chat, s.revision, reason),
                &LocalDayEnds::new(),
                &mut harness
            )
            .unwrap(),
            RefusalDecision::PassThrough
        );
        assert_eq!(
            c.turn(&chat, "msg").unwrap().state,
            TurnState::Failed(reason)
        );
        assert_eq!(
            store.load_provider_state(P).unwrap().active,
            Some(if reason == LIMIT { id("b") } else { id("a") })
        );
    }
    assert!(harness.resumes.is_empty());
}

#[test]
fn inactive_alternative_and_superseded_revision_cannot_resume() {
    let fixture = Fixture::new();
    let (mut store, s) = fixture.seed(&["a", "b"]);
    let mut c = ContinuityCoordinator::default();
    let mut harness = Harness::default();
    let ends = LocalDayEnds::new();
    let chat = start(&mut c, &s, "old");
    store.set_inactive(&id("b"), true, NOW, &ends).unwrap();
    assert_eq!(
        c.recover(
            &mut store,
            failure(&chat, s.revision, LIMIT),
            &ends,
            &mut harness
        )
        .unwrap(),
        RefusalDecision::Stale
    );
    let s = store.load_provider_state(P).unwrap();
    let chat = start(&mut c, &s, "fresh");
    assert_eq!(
        c.recover(
            &mut store,
            failure(&chat, s.revision, LIMIT),
            &ends,
            &mut harness
        )
        .unwrap(),
        RefusalDecision::PassThrough
    );
    assert!(harness.resumes.is_empty());
}

fn reset(s: &ProviderPolicyState) -> ResetAttempt {
    let a = s.account(&id("a")).unwrap();
    ResetAttempt {
        attempt_id: "click".into(),
        idempotency_key: "stable".into(),
        provider: P,
        account: id("a"),
        credit_id: "displayed".into(),
        kind: ResetKind::Weekly,
        authorization: Authorization::Confirmed,
        account_revision: a.account_revision,
        quota_revision: a.quota_revision,
    }
}

#[test]
fn lost_receipt_restart_and_old_ack_cannot_spend_twice_or_clear_new_attempt() {
    let fixture = Fixture::new();
    let (mut store, s) = fixture.seed(&["a"]);
    let mut c = ContinuityCoordinator::default();
    let mut h = Harness::default();
    let mut a = reset(&s);
    a.authorization = Authorization::Unconfirmed;
    assert!(c.spend(&mut store, &a, NOW, &mut h).is_err());
    a.authorization = Authorization::Confirmed;
    for _ in 0..2 {
        assert_eq!(
            c.spend(&mut store, &a, NOW, &mut h).unwrap(),
            Receipt::Unknown
        );
    }
    drop(store);
    let mut store = fixture.open();
    let mut c = ContinuityCoordinator::default();
    assert_eq!(
        c.spend(&mut store, &a, NOW, &mut h).unwrap(),
        Receipt::Unknown
    );
    let mut b = a.clone();
    b.attempt_id = "another".into();
    assert!(c.spend(&mut store, &b, NOW, &mut h).is_err());
    b.idempotency_key = "another-key".into();
    assert!(c.spend(&mut store, &b, NOW, &mut h).is_err());
    b.credit_id = "new".into();
    assert!(c.spend(&mut store, &b, NOW, &mut h).is_err());
    assert!(c.acknowledge(&mut store, &b, Receipt::Redeemed).is_err());
    c.acknowledge(&mut store, &a, Receipt::Redeemed).unwrap();
    assert_eq!(
        c.spend(&mut store, &a, NOW, &mut h).unwrap(),
        Receipt::Redeemed
    );
    b.credit_id = a.credit_id.clone();
    assert!(c.spend(&mut store, &b, NOW, &mut h).is_err());
    b.credit_id = "new".into();
    c.spend(&mut store, &b, NOW, &mut h).unwrap();
    assert_eq!(
        c.acknowledge(&mut store, &a, Receipt::Rejected).unwrap(),
        Receipt::Redeemed
    );
    assert_eq!(
        c.spend(&mut store, &b, NOW, &mut h).unwrap(),
        Receipt::Unknown
    );
    assert_eq!(h.keys, ["stable", "another-key"]);
    assert_eq!(
        store
            .load_provider_state(P)
            .unwrap()
            .account(&id("a"))
            .unwrap()
            .usage,
        Observation::Unknown
    );
}

#[test]
fn auto_spend_checks_opt_in_kind_and_displayed_revision() {
    let fixture = Fixture::new();
    let (mut store, s) = fixture.seed(&["a"]);
    let mut c = ContinuityCoordinator::default();
    let mut h = Harness::default();
    let mut a = reset(&s);
    a.authorization = Authorization::Automatic;
    assert!(c.spend(&mut store, &a, NOW, &mut h).is_err());
    store.set_setting("auto_use_reset", true).unwrap();
    let s = store.load_provider_state(P).unwrap();
    assert!(c.spend(&mut store, &a, NOW, &mut h).is_err());
    let chat = start(&mut c, &s, "reset");
    assert_eq!(
        c.recover(
            &mut store,
            failure(&chat, s.revision, LIMIT),
            &LocalDayEnds::new(),
            &mut h
        )
        .unwrap(),
        RefusalDecision::HoldForReset(ResetKind::Weekly)
    );
    a.kind = ResetKind::Fable;
    assert!(c.spend(&mut store, &a, NOW, &mut h).is_err());
    a.kind = ResetKind::Weekly;
    a.quota_revision.0 += 1;
    assert!(c.spend(&mut store, &a, NOW, &mut h).is_err());
    a.quota_revision.0 -= 1;
    c.spend(&mut store, &a, NOW, &mut h).unwrap();
    assert_eq!(h.keys, ["stable"]);
    assert!(c
        .resume_after_reset(&mut store, &chat, "msg", &a, NOW, &mut h)
        .is_err());
    c.acknowledge(&mut store, &a, Receipt::Redeemed).unwrap();
    assert!(c
        .resume_after_reset(&mut store, &chat, "msg", &a, NOW, &mut h)
        .is_err());
    assert!(store
        .record_observation(
            &a.account,
            a.account_revision,
            &[UsageWindow {
                kind: WindowKind::Weekly,
                used_percent: Percent::new(1).unwrap(),
                resets_at: Some(Timestamp(200))
            }],
            Timestamp(51)
        )
        .unwrap());
    c.resume_after_reset(&mut store, &chat, "msg", &a, Timestamp(52), &mut h)
        .unwrap();
    assert!(c
        .resume_after_reset(&mut store, &chat, "msg", &a, Timestamp(53), &mut h)
        .is_err());
    assert_eq!(h.resumes, [(chat, "msg".into(), id("a"))]);
}

#[test]
fn simultaneous_refusals_share_one_selection_and_resume_distinct_turns_once() {
    use switcher_contract::relay::{verify_relay, RelayDifferences};
    let fixture = Fixture::new();
    let (mut store, s) = fixture.seed(&["a", "b"]);
    let mut c = ContinuityCoordinator::default();
    let mut harness = Harness::default();
    let chats = [start(&mut c, &s, "one"), start(&mut c, &s, "two")];
    for chat in &chats {
        let response = b"HTTP/1.1 429 Too Many Requests\r\nContent-Length: 5\r\n\r\nlimit";
        let diff = verify_relay(chat.thread.as_bytes(), response, |a, b| {
            ByteIdenticalRelay::new(a, b)?.forward(&())
        })
        .unwrap();
        assert_eq!(diff, RelayDifferences::default());
        let decision = c
            .recover(
                &mut store,
                failure(chat, s.revision, LIMIT),
                &LocalDayEnds::new(),
                &mut harness,
            )
            .unwrap();
        assert_eq!(decision, RefusalDecision::Switch(id("b")));
        assert_eq!(
            store.load_provider_state(P).unwrap().revision.0,
            s.revision.0 + 1
        );
    }
    assert_eq!(
        harness.resumes,
        chats.map(|chat| (chat, "msg".into(), id("b")))
    );
}
