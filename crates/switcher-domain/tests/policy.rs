use switcher_domain::*;
use WindowKind::*;

const NOW: Timestamp = Timestamp(10_000);
fn at(seconds: i64) -> Timestamp {
    NOW.after(DurationSecs(seconds))
}
fn id(name: &str) -> AccountId {
    AccountId::new(name).unwrap()
}
fn date(day: u8) -> EndDate {
    format!("2026-03-{day:02}").parse().unwrap()
}
fn ends() -> LocalDayEnds {
    [(date(1), at(1)), (date(2), at(82801))].into()
}
fn window(kind: WindowKind, used: u8) -> UsageWindow {
    UsageWindow {
        kind,
        used_percent: Percent::new(used).unwrap(),
        resets_at: None,
    }
}
fn usage(windows: Vec<UsageWindow>) -> Observation<Vec<UsageWindow>> {
    Observation::Current {
        value: windows,
        observed_at: NOW,
    }
}
fn account(name: &str, used: u8) -> AccountRecord {
    let mut a = AccountRecord::new(id(name));
    a.has_binding = true;
    a.plan_tier = PlanTier::Paid("pro".into());
    a.usage = usage(vec![window(Weekly, used)]);
    a.observe_health(HealthSignal::Success, NOW);
    a
}
fn state(accounts: Vec<AccountRecord>) -> ProviderPolicyState {
    let mut s = ProviderPolicyState::new(Provider::Claude);
    s.active = Some(accounts[0].id.clone());
    s.accounts = accounts;
    s
}
fn reserve(n: u8) -> Option<ReserveLimit> {
    Some(ReserveLimit::new(n).unwrap())
}

#[test]
fn validated_ids_percentages_and_plans() {
    for (p, name) in Provider::ALL.into_iter().zip([
        "claude",
        "codex",
        "antigravity",
        "grok",
        "opencode",
        "gemini",
        "copilot",
    ]) {
        assert_eq!(name.parse(), Ok(p));
        assert_eq!(p.as_str(), name);
    }
    assert!(AccountId::new("   ").is_err());
    for n in 0..=u8::MAX {
        assert_eq!(Percent::new(n).is_ok(), n <= 100);
        assert_eq!(ReserveLimit::new(n).is_ok(), (1..=95).contains(&n));
    }
    assert_eq!(
        ReserveLimit::PRESETS.map(ReserveLimit::get),
        [10, 20, 30, 50]
    );
    for label in ["Free", "claude_free"] {
        assert!(PlanTier::from_label(label).is_free());
    }
    assert!(!PlanTier::from_label("notfree").is_free());
    assert!(!PlanTier::Unknown.is_free());
    assert!(!PlanTier::Unknown.is_proven_paid());
    assert!(PlanTier::from_label("team").is_proven_paid());
}

#[test]
fn calendar_validity_and_setting_horizon() {
    for input in [
        "1999-12-31",
        "2201-01-01",
        "2100-02-29",
        "2027-04-31",
        "2027-01-00",
        "2027-13-01",
        "2027-1-01",
        "2027-01-01Z",
        "2027-0é-1",
    ] {
        assert!(input.parse::<EndDate>().is_err(), "{input}");
    }
    for input in ["2000-02-29", "2200-12-31"] {
        assert_eq!(input.parse::<EndDate>().unwrap().to_string(), input);
    }
    for (input, ok) in [
        ("2026-03-01", false),
        ("2026-03-02", true),
        ("2036-03-02", true),
        ("2036-03-03", false),
    ] {
        assert_eq!(
            input
                .parse::<EndDate>()
                .unwrap()
                .check_settable(date(2))
                .is_ok(),
            ok
        );
    }
}

#[test]
fn reserve_and_exhaustion_use_distinct_windows() {
    let mut a = account("a", 0);
    for (kind, limit, spends) in [
        (Session, false, true),
        (Weekly, true, true),
        (Monthly, true, false),
        (Fable, false, true),
        (ModelSpecific("x".into()), false, false),
    ] {
        for used in [79, 80, 81, 100] {
            a.usage = usage(vec![window(kind.clone(), used)]);
            a.reserve = None;
            assert!(!at_reserve_limit(&a, NOW));
            a.reserve = reserve(20);
            assert_eq!(at_reserve_limit(&a, NOW), limit && used >= 80);
            assert_eq!(is_out_of_usage(&a, NOW), spends && used == 100);
        }
    }
}

#[test]
fn each_window_expires_at_its_own_reset() {
    let mut a = account("a", 0);
    a.reserve = reserve(10);
    let mut w = window(Weekly, 100);
    w.resets_at = Some(at(1));
    a.usage = usage(vec![
        w,
        window(Session, 92),
        window(Monthly, 80),
        window(ModelSpecific("x".into()), 100),
    ]);
    assert!(is_out_of_usage(&a, NOW) && at_reserve_limit(&a, NOW));
    assert!(!is_out_of_usage(&a, at(1)) && !at_reserve_limit(&a, at(1)));
    assert_eq!(headroom(&a, at(1)), Some(8));
    a.usage = usage(vec![window(ModelSpecific("x".into()), 0)]);
    assert_eq!(headroom(&a, NOW), None);
    a.usage = usage(vec![window(Fable, 0), window(Monthly, 90)]);
    assert_eq!(headroom(&a, NOW), None);
}

#[test]
fn pending_reset_masks_usage_but_not_explicit_blocks() {
    let mut a = account("a", 100);
    a.reset_state.pending_reset = true;
    assert!(!is_out_of_usage(&a, NOW));
    a.exhausted_until = Some(at(1));
    assert!(is_out_of_usage(&a, NOW));
    assert!(!is_out_of_usage(&a, at(1)));
    a.refused_until = Some(at(2));
    assert!(is_out_of_usage(&a, at(1)));
}

#[test]
fn stale_display_is_still_eligible_for_takeover() {
    let mut a = account("a", 90);
    assert!(matches!(
        a.usage.display(at(300)),
        Observation::Current { .. }
    ));
    assert!(matches!(
        a.usage.display(at(301)),
        Observation::Stale { .. }
    ));
    assert_eq!(headroom(&a, at(900)), Some(10));
    assert_eq!(headroom(&a, at(901)), None);
    a.health.last_success = Some(at(901));
    assert_eq!(headroom(&a, at(901)), None);
    a.health.last_success = None;
    assert_eq!(headroom(&a, NOW), None);
}

#[test]
fn launch_preserves_usable_selection_and_skips_each_unusable_account() {
    let mut s = state(vec![account("b", 50), account("a", 80)]);
    s.active = Some(id("a"));
    s.accounts[1].reserve = reserve(20);
    assert_eq!(select_initial_or_fallback(&s, NOW, &ends()), s.active);
    for case in 0..6 {
        let mut s = s.clone();
        let a = &mut s.accounts[1];
        match case {
            0 => a.has_binding = false,
            1 => a.inactive = true,
            2 => a.health.needs_relogin = true,
            3 => a.exhausted_until = Some(at(1)),
            4 => a.refused_until = Some(at(1)),
            _ => a.usage = usage(vec![window(Session, 100)]),
        }
        assert_eq!(headroom(a, NOW), None);
        assert_eq!(select_initial_or_fallback(&s, NOW, &ends()), Some(id("b")));
        s.accounts[0].inactive = true;
        assert_eq!(select_initial_or_fallback(&s, NOW, &ends()), None);
    }
}

#[test]
fn fallback_buckets_and_downgrade_are_independent_of_room() {
    let mut s = state(vec![
        account("old", 0),
        account("rf", 90),
        account("rp", 90),
        account("free", 0),
        account("unknown", 97),
        account("paid", 0),
    ]);
    s.accounts[1].reserve = reserve(10);
    s.accounts[1].plan_tier = PlanTier::Free;
    s.accounts[2].reserve = reserve(10);
    s.accounts[3].plan_tier = PlanTier::Free;
    s.accounts[4].plan_tier = PlanTier::Unknown;
    s.accounts[4].usage = Observation::Unknown;
    for (i, downgrade) in [(4, false), (5, false), (3, true), (2, true), (1, true)] {
        let result = select_failover(&s, s.active.as_ref(), NOW, &ends());
        assert_eq!(
            result,
            FailoverOutcome {
                next: Some(s.accounts[i].id.clone()),
                downgrade
            }
        );
        s.accounts[i].inactive = true;
    }
    assert_eq!(
        select_failover(&s, s.active.as_ref(), NOW, &ends()).next,
        None
    );
    s.accounts[0].plan_tier = PlanTier::Free;
    s.accounts[3].inactive = false;
    assert!(!select_failover(&s, s.active.as_ref(), NOW, &ends()).downgrade);
}

#[test]
fn fallback_prefers_qualifying_dates_then_list_order() {
    let mut s = state(vec![
        account("later", 0),
        account("first", 90),
        account("second", 10),
    ]);
    s.active = None;
    s.accounts[0].end_date = Some(date(2));
    s.accounts[1].end_date = Some(date(1));
    s.accounts[2].end_date = Some(date(1));
    assert_eq!(
        select_initial_or_fallback(&s, NOW, &ends()),
        Some(id("first"))
    );
    s.accounts[1].reserve = reserve(1);
    assert_eq!(
        select_initial_or_fallback(&s, NOW, &ends()),
        Some(id("second"))
    );
    assert_eq!(
        select_initial_or_fallback(&s, at(1), &ends()),
        Some(id("later"))
    );
}

#[test]
fn takeover_ranks_tier_end_minimum_room_and_list_order() {
    let mut s = state(vec![
        account("old", 0),
        account("free", 0),
        account("x", 20),
        account("y", 20),
    ]);
    s.accounts[1].plan_tier = PlanTier::Free;
    s.accounts[1].native_account_id = Some("native".into());
    s.accounts[2].plan_tier = PlanTier::Unknown;
    let pick = |s: &ProviderPolicyState| select_takeover(s, &id("old"), false, NOW, &ends());
    assert_eq!(pick(&s), Some(id("x")));
    assert_eq!(
        select_takeover(&s, &id("old"), true, NOW, &ends()),
        Some(id("free"))
    );
    s.accounts[2].usage = usage(vec![window(Session, 0), window(Fable, 70)]);
    assert_eq!(pick(&s), Some(id("y")));
    s.accounts[2].end_date = Some(date(1));
    s.accounts[3].end_date = Some(date(2));
    assert_eq!(pick(&s), Some(id("x")));
    s.accounts[2].auto_switch_cooldown_until = Some(at(1));
    assert_eq!(pick(&s), Some(id("y")));
    assert_eq!(
        select_takeover(&s, &id("old"), false, at(901), &ends()),
        None
    );
}

#[test]
fn ending_pull_requires_earlier_active_paid_date_and_ten_after_reserve() {
    let mut s = state(vec![account("a", 0), account("b", 80)]);
    s.accounts[0].end_date = Some(date(2));
    s.accounts[1].end_date = Some(date(2));
    let pull = |s: &ProviderPolicyState| select_ending_pull(s, &id("a"), false, NOW, &ends());
    assert_eq!(pull(&s), None);
    s.accounts[1].end_date = Some(date(1));
    s.accounts[1].reserve = reserve(11);
    assert_eq!(pull(&s), None);
    s.accounts[1].reserve = reserve(10);
    assert!(ending_qualifies(&s.accounts[1], NOW, at(1)));
    assert!(!ending_qualifies(&s.accounts[1], at(1), at(1)));
    assert_eq!(pull(&s), Some(id("b")));
    assert!(matches!(
        decide_on_observation(&s, NOW, &ends()),
        Decision::Switch {
            reason: SwitchReason::Ending,
            ..
        }
    ));
    assert_eq!(select_ending_pull(&s, &id("a"), true, NOW, &ends()), None);
    s.hand_picked = s.active.clone();
    assert_eq!(pull(&s), None);
    s.hand_picked = None;
    s.accounts[1].auto_switch_cooldown_until = Some(at(1));
    assert_eq!(pull(&s), None);
    s.accounts[1].auto_switch_cooldown_until = None;
    s.accounts[1].plan_tier = PlanTier::Unknown;
    assert_eq!(pull(&s), None);
}

#[test]
fn reserve_moves_even_with_auto_off_except_manual_only_provider() {
    let mut s = state(vec![account("a", 80), account("b", 0)]);
    s.accounts[0].reserve = reserve(20);
    s.hand_picked = s.active.clone();
    assert_eq!(
        decide_on_observation(&s, NOW, &ends()),
        Decision::Switch {
            next: id("b"),
            reason: SwitchReason::Reserve,
            cooldown_until: at(600)
        }
    );
    s.provider = Provider::Antigravity;
    assert_eq!(decide_on_observation(&s, NOW, &ends()), Decision::Keep);
    assert_eq!(
        decide_on_confirmed_limit(&s, &id("a"), s.revision, NOW, &ends()),
        RefusalDecision::PassThrough
    );
    s.provider = Provider::Claude;
    s.accounts.pop();
    assert_eq!(
        decide_on_observation(&s, NOW, &ends()),
        Decision::RetryAt(at(60))
    );
}

#[test]
fn exhaustion_requires_claude_opt_in_and_respects_cooldown() {
    let mut s = state(vec![account("a", 100), account("b", 0)]);
    assert_eq!(decide_on_observation(&s, NOW, &ends()), Decision::Keep);
    s.claude_auto_switch = true;
    s.accounts[0].reset_state.pending_reset = true;
    assert_eq!(decide_on_observation(&s, NOW, &ends()), Decision::Keep);
    s.accounts[0].reset_state.pending_reset = false;
    s.accounts[0].auto_switch_cooldown_until = Some(at(600));
    assert_eq!(decide_on_observation(&s, at(599), &ends()), Decision::Keep);
    assert!(matches!(
        decide_on_observation(&s, at(600), &ends()),
        Decision::Switch {
            reason: SwitchReason::Exhaustion,
            ..
        }
    ));
    s.provider = Provider::Antigravity;
    assert_eq!(decide_on_observation(&s, at(600), &ends()), Decision::Keep);
}

#[test]
fn manual_pick_at_limit_holds_for_one_hour() {
    let mut s = state(vec![account("a", 80), account("b", 0)]);
    assert_eq!(manual_hold_until(&s.accounts[0], NOW), None);
    s.accounts[0].reserve = reserve(20);
    s.accounts[0].manual_hold_until = manual_hold_until(&s.accounts[0], NOW);
    s.accounts[1] = account("b", 0);
    s.accounts[1].usage = Observation::Current {
        value: vec![window(Session, 0)],
        observed_at: at(3500),
    };
    s.accounts[1].health.last_success = Some(at(3500));
    assert_eq!(decide_on_observation(&s, at(3599), &ends()), Decision::Keep);
    assert!(matches!(
        decide_on_observation(&s, at(3600), &ends()),
        Decision::Switch { .. }
    ));
}

#[test]
fn transient_relogin_and_qualified_refusal_are_distinct() {
    let mut s = state(vec![account("a", 0), account("b", 0)]);
    s.accounts[0].observe_health(HealthSignal::Throttled, NOW);
    assert_eq!(s.accounts[0], account("a", 0));
    s.accounts[0].observe_health(HealthSignal::Transient, NOW);
    assert_eq!(s.accounts[0].health.transient_error_until, Some(at(3600)));
    assert_eq!(select_initial_or_fallback(&s, NOW, &ends()), s.active);
    s.accounts[0].observe_health(HealthSignal::NeedsRelogin, NOW);
    assert_eq!(s.accounts[0].refused_until, None);
    assert_eq!(select_initial_or_fallback(&s, NOW, &ends()), Some(id("b")));
    s.accounts[0].observe_health(HealthSignal::Success, NOW);
    assert_eq!(s.accounts[0], account("a", 0));
    s.accounts[0].observe_health(HealthSignal::QualifiedRefusal, NOW);
    assert!(is_out_of_usage(&s.accounts[0], at(21599)));
    assert!(!is_out_of_usage(&s.accounts[0], at(21600)));
}

#[test]
fn confirmed_limit_prefers_paid_then_eligible_reset_then_fallback_or_original_error() {
    use RefusalDecision::*;
    let mut s = state(vec![
        account("a", 100),
        account("free", 0),
        account("paid", 90),
    ]);
    s.accounts[1].plan_tier = PlanTier::Free;
    s.accounts[0].reset_state.banked_reset_available = true;
    let decide =
        |s: &ProviderPolicyState| decide_on_confirmed_limit(s, &id("a"), Revision(0), NOW, &ends());
    assert_eq!(decide(&s), Switch(id("paid")));
    s.accounts[2].reserve = reserve(10);
    assert_eq!(decide(&s), Switch(id("free")));
    s.auto_use_reset = true;
    assert_eq!(decide(&s), HoldForReset(ResetKind::Weekly));
    s.accounts[0].reset_state.auto_use_override = Some(false);
    assert_eq!(decide(&s), Switch(id("free")));
    s.accounts[1].inactive = true;
    assert_eq!(decide(&s), Switch(id("paid")));
    s.accounts[2].inactive = true;
    assert_eq!(decide(&s), PassThrough);
    s.auto_use_reset = false;
    s.accounts[0].reset_state.auto_use_override = Some(true);
    assert_eq!(decide(&s), HoldForReset(ResetKind::Weekly));
    s.revision = Revision(1);
    assert_eq!(decide(&s), Stale);
    assert_eq!(
        decide_on_confirmed_limit(&s, &id("paid"), Revision(1), NOW, &ends()),
        Stale
    );
}

#[test]
fn fable_wait_and_auto_reset_guard_are_independent() {
    let mut s = state(vec![account("a", 0)]);
    s.accounts[0].usage = usage(vec![window(Fable, 100)]);
    s.auto_use_reset = true;
    s.accounts[0].reset_state.banked_reset_available = true;
    let decide =
        |s: &ProviderPolicyState, t| decide_on_confirmed_limit(s, &id("a"), s.revision, t, &ends());
    assert_eq!(decide(&s, NOW), RefusalDecision::PassThrough);
    let r = &mut s.accounts[0].reset_state;
    r.auto_use_fable = true;
    r.note_empty_fable_bank(NOW);
    r.last_auto_reset_at = Some(NOW);
    assert!(!r.can_auto_reset(ResetKind::Weekly, true, at(299)));
    assert!(r.can_auto_reset(ResetKind::Weekly, true, at(300)));
    assert_eq!(decide(&s, at(899)), RefusalDecision::PassThrough);
    assert_eq!(
        decide(&s, at(900)),
        RefusalDecision::HoldForReset(ResetKind::Fable)
    );
    s.accounts[0].reset_state.pending_reset = true;
    assert_eq!(decide(&s, at(900)), RefusalDecision::PassThrough);
}

#[test]
fn an_uncertain_refresh_holds_until_success_or_timeout() {
    let mut s = state(vec![account("a", 80), account("b", 0)]);
    s.accounts[0].reserve = reserve(20);
    s.accounts[0].observe_health(HealthSignal::Transient, at(-3599));
    assert_eq!(decide_on_observation(&s, NOW, &ends()), Decision::Keep);
    assert!(matches!(
        decide_on_observation(&s, at(1), &ends()),
        Decision::Switch { .. }
    ));
    s.accounts[0].observe_health(HealthSignal::Success, NOW);
    assert!(matches!(
        decide_on_observation(&s, NOW, &ends()),
        Decision::Switch { .. }
    ));
}

#[test]
fn exhaustion_does_not_follow_unrelated_model_windows() {
    let mut s = state(vec![account("a", 0), account("b", 0)]);
    s.claude_auto_switch = true;
    for kind in [
        Session,
        Weekly,
        Fable,
        Monthly,
        ModelSpecific("model".into()),
    ] {
        s.accounts[0].usage = usage(vec![window(kind.clone(), 100)]);
        let decision = decide_on_observation(&s, NOW, &ends());
        if matches!(kind, Session | Weekly | Fable) {
            assert!(matches!(
                decision,
                Decision::Switch {
                    reason: SwitchReason::Exhaustion,
                    ..
                }
            ));
        } else {
            assert_eq!(decision, Decision::Keep);
        }
    }
}
