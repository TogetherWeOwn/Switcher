use crate::support::{Fixture, MOCK};
use std::fs;
use std::path::Path;
use std::time::{Duration, Instant};
use switcher_domain::{PlanTier, Timestamp, WindowKind};
use switcher_harness_codex::{app_server::*, profile::CodexProfile, CodexError};

const TIMEOUT: Duration = Duration::from_secs(3);

fn server(profile: &CodexProfile) -> AppServer {
    AppServer::spawn(Path::new(MOCK), profile, TIMEOUT).unwrap()
}

#[test]
fn observed_identity_plan_and_interleaved_update() {
    let f = Fixture::new();
    let p = f.profile("A");
    let mut rpc = server(&p);
    let mut snapshot = rpc.snapshot().unwrap();
    let account = snapshot.account.as_ref().unwrap();
    assert_eq!(account.id.as_deref(), Some("A"));
    assert_eq!(account.email.as_deref(), Some("A@example.invalid"));
    assert_eq!(account.plan, PlanTier::Paid("plus".into()));
    assert_eq!(snapshot.usage.lifetime_tokens, Some(0));
    assert_eq!(snapshot.usage.peak_daily_tokens, None);
    assert_eq!(snapshot.usage.daily_tokens, Some(vec![]));
    let limits = &mut snapshot.limits;
    let windows = limits.windows().collect::<Vec<_>>();
    assert_eq!(windows.len(), 3);
    assert_eq!(windows[0].kind, WindowKind::ModelSpecific("spark".into()));
    assert_eq!(windows[1].kind, WindowKind::Session);
    assert_eq!(windows[1].resets_at, Some(Timestamp(111)));
    assert_eq!(windows[2].kind, WindowKind::Weekly);
    assert_eq!(windows[2].used_percent.get(), 0);
    assert_eq!(
        limits.buckets.as_ref().unwrap()[1]
            .prepaid_balance
            .as_deref(),
        Some("0.00")
    );
    snapshot.apply_update(rpc.next_update().unwrap()).unwrap();
    assert_eq!(snapshot.account.unwrap().plan, PlanTier::Free);
    let limits = &snapshot.limits;
    assert_eq!(limits.plan, Some(PlanTier::Free));
    assert_eq!(limits.windows().count(), 3);
    assert_eq!(limits.windows().nth(1).unwrap().used_percent.get(), 55);
    assert_eq!(limits.resets.available_count, Some(2));
    fs::write(p.home.join("plan"), "free").unwrap();
    assert_eq!(
        rpc.snapshot().unwrap().account.unwrap().plan,
        PlanTier::Free
    );
    fs::write(p.home.join("plan"), "future").unwrap();
    assert_eq!(rpc.read_account().unwrap().unwrap().plan, PlanTier::Unknown);
}

#[test]
fn partial_limits_never_infer_a_count_or_a_window() {
    let f = Fixture::new();
    let p = f.profile("A");
    let mut rpc = server(&p);
    let path = p.home.join("limits");
    fs::write(
        &path,
        r#"{"rateLimitResetCredits":{"availableCount":2,"credits":null}}"#,
    )
    .unwrap();
    let partial = rpc.read_rate_limits().unwrap();
    assert_eq!(partial.buckets, None);
    assert_eq!(partial.resets.credits, None);
    assert_eq!(partial.resets.available_count, Some(2));
    fs::write(
        &path,
        r#"{"rateLimitsByLimitId":{},"rateLimitResetCredits":{"credits":[]}}"#,
    )
    .unwrap();
    let empty = rpc.read_rate_limits().unwrap();
    assert_eq!(empty.buckets, Some(vec![]));
    assert_eq!(empty.resets.credits, Some(vec![]));
    assert_eq!(empty.resets.available_count, None);
    fs::write(
        &path,
        r#"{"rateLimits":{"primary":{"usedPercent":0,"windowDurationMins":43200}}}"#,
    )
    .unwrap();
    let monthly = rpc.read_rate_limits().unwrap();
    assert_eq!(monthly.windows().count(), 1);
    assert_eq!(monthly.windows().next().unwrap().kind, WindowKind::Monthly);
    assert_eq!(monthly.resets, ResetCreditState::default());
    fs::write(&path, r#"{"rateLimits":{"primary":{"usedPercent":101}}}"#).unwrap();
    assert!(matches!(rpc.read_rate_limits(), Err(CodexError::Protocol)));
}

#[test]
fn route_keeps_intended_and_actual_identity_separate() {
    let f = Fixture::new();
    let p = f.profile("A");
    fs::write(p.home.join("omit-id"), "").unwrap();
    let route = || verify_route(Path::new(MOCK), &p, TIMEOUT).unwrap();
    assert_eq!(route().matches_selection(), Some(true));
    fs::write(p.home.join("auth.json"), "B").unwrap();
    let observed = route();
    assert_eq!(observed.matches_selection(), Some(false));
    assert_eq!(observed.intended.as_str(), "A");
    assert_eq!(observed.observed.unwrap().id.as_deref(), Some("B"));
    fs::write(p.home.join("limits"), "{}").unwrap();
    assert_eq!(route().matches_selection(), None);
}

#[test]
fn hung_initialize_is_bounded() {
    let f = Fixture::new();
    let p = f.profile("A");
    fs::write(p.home.join("stall"), "").unwrap();
    let start = Instant::now();
    assert!(matches!(
        AppServer::spawn(Path::new(MOCK), &p, Duration::from_millis(100)),
        Err(CodexError::Timeout)
    ));
    assert!(start.elapsed() < TIMEOUT);
}

fn attempt() -> ResetAttempt<'static> {
    ResetAttempt {
        idempotency_key: "attempt-1",
        native_account_id: "A",
        credit_id: "one",
        kind: "codexRateLimits",
        authorization: Authorization::Confirmed,
    }
}

#[test]
fn duplicate_click_and_second_confirmation() {
    let f = Fixture::new();
    let p = f.profile("A");
    let mut rpc = server(&p);
    let receipt = rpc.consume_reset_credit(attempt()).unwrap();
    assert_eq!(receipt.outcome, ResetOutcome::Reset);
    assert_eq!(rpc.consume_reset_credit(attempt()).unwrap(), receipt);
    assert_eq!(
        rpc.verify_reset(&receipt).unwrap().usage_decreased,
        Some(true)
    );
    let mut second = ResetAttempt {
        idempotency_key: "attempt-2",
        credit_id: "two",
        authorization: Authorization::Unconfirmed,
        ..attempt()
    };
    assert!(matches!(
        rpc.consume_reset_credit(second),
        Err(CodexError::UnauthorizedReset)
    ));
    second.authorization = Authorization::Confirmed;
    assert_eq!(
        rpc.consume_reset_credit(second).unwrap().outcome,
        ResetOutcome::Reset
    );
    assert_eq!(
        fs::read_to_string(p.home.join("requests")).unwrap(),
        "attempt-1\nattempt-2\n"
    );
    assert_eq!(
        rpc.read_rate_limits().unwrap().resets.available_count,
        Some(0)
    );
}

#[test]
fn lost_receipt_reuses_persisted_key_after_restart() {
    let f = Fixture::new();
    let p = f.profile("A");
    fs::write(p.home.join("drop"), "").unwrap();
    assert!(matches!(
        server(&p).consume_reset_credit(attempt()),
        Err(CodexError::ReceiptUnknown)
    ));
    let mut rpc = server(&p);
    for other in [
        ResetAttempt {
            idempotency_key: "replacement",
            ..attempt()
        },
        ResetAttempt {
            credit_id: "two",
            ..attempt()
        },
    ] {
        assert!(matches!(
            rpc.consume_reset_credit(other),
            Err(CodexError::AttemptConflict)
        ));
    }
    let pending = pending_reset(&p).unwrap().unwrap();
    assert_eq!(pending.idempotency_key, "attempt-1");
    assert_eq!(pending.native_account_id, "A");
    let recovered = rpc
        .consume_reset_credit(ResetAttempt {
            idempotency_key: &pending.idempotency_key,
            credit_id: &pending.credit_id,
            kind: &pending.kind,
            native_account_id: &pending.native_account_id,
            authorization: Authorization::Confirmed,
        })
        .unwrap();
    assert_eq!(pending_reset(&p).unwrap(), None);
    assert_eq!(recovered.outcome, ResetOutcome::AlreadyRedeemed);
    assert_eq!(
        rpc.verify_reset(&recovered).unwrap().usage_decreased,
        Some(true)
    );
    assert_eq!(
        server(&p).consume_reset_credit(attempt()).unwrap(),
        recovered
    );
    assert_eq!(
        fs::read_to_string(p.home.join("requests")).unwrap(),
        "attempt-1\nattempt-1\n"
    );
    assert_eq!(
        rpc.read_rate_limits().unwrap().resets.available_count,
        Some(1)
    );
}

#[test]
fn acknowledgment_is_not_window_verification() {
    let f = Fixture::new();
    let p = f.profile("A");
    fs::write(p.home.join("unchanged"), "").unwrap();
    let mut rpc = server(&p);
    let receipt = rpc.consume_reset_credit(attempt()).unwrap();
    assert_eq!(receipt.outcome, ResetOutcome::Reset);
    assert_eq!(
        rpc.verify_reset(&receipt).unwrap().usage_decreased,
        Some(false)
    );
}

#[test]
fn refuse_spending_on_an_unexpected_account_or_credit() {
    let f = Fixture::new();
    let p = f.profile("A");
    let other = ResetAttempt {
        credit_id: "missing",
        ..attempt()
    };
    assert!(matches!(
        server(&p).consume_reset_credit(other),
        Err(CodexError::UnauthorizedReset)
    ));
    fs::write(p.home.join("auth.json"), "B").unwrap();
    assert!(matches!(
        server(&p).consume_reset_credit(attempt()),
        Err(CodexError::IdentityMismatch)
    ));
    assert!(!p.home.join("requests").exists());
}

#[test]
fn concurrent_confirmations_share_one_durable_receipt() {
    let f = Fixture::new();
    let p = f.profile("A");
    let mut left = server(&p);
    let mut right = server(&p);
    std::thread::scope(|scope| {
        let first = scope.spawn(|| left.consume_reset_credit(attempt()).unwrap());
        let second = scope.spawn(|| right.consume_reset_credit(attempt()).unwrap());
        assert_eq!(first.join().unwrap(), second.join().unwrap());
    });
    assert_eq!(
        fs::read_to_string(p.home.join("requests")).unwrap(),
        "attempt-1\n"
    );
}

#[test]
fn unsupported_consume_is_reported_without_echoing_rpc_diagnostics() {
    let f = Fixture::new();
    let p = f.profile("A");
    fs::write(p.home.join("unsupported"), "").unwrap();
    let err = server(&p).consume_reset_credit(attempt()).unwrap_err();
    assert!(matches!(err, CodexError::Rpc(-32601)));
    assert!(!err.to_string().contains("private"));
    assert_eq!(pending_reset(&p).unwrap(), None);
    assert!(!p.home.join("spent").exists());
}

#[test]
fn wrong_reply_id_cannot_become_identity_evidence() {
    let f = Fixture::new();
    let p = f.profile("A");
    fs::write(p.home.join("wrong-id"), "").unwrap();
    assert!(matches!(
        server(&p).read_account(),
        Err(CodexError::Protocol)
    ));
}

#[test]
fn streamed_count_without_credit_details_invalidates_old_rows() {
    let f = Fixture::new();
    let p = f.profile("A");
    fs::write(p.home.join("event"),r#"{"rateLimits":{"limitId":"codex","primary":{"usedPercent":0}},"rateLimitResetCredits":{"availableCount":1}}"#).unwrap();
    let mut rpc = server(&p);
    let mut limits = rpc.read_rate_limits().unwrap();
    assert_eq!(limits.resets.credits.as_ref().unwrap().len(), 2);
    limits.apply_update(rpc.next_update().unwrap()).unwrap();
    assert_eq!(limits.resets.available_count, Some(1));
    assert_eq!(limits.resets.credits, None);
    assert_eq!(
        limits
            .windows()
            .find(|w| w.kind == WindowKind::Session)
            .unwrap()
            .used_percent
            .get(),
        0
    );
}
