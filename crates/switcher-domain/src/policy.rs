use super::*;
use std::cmp::Reverse;

pub const DISPLAY_STALE_SECS: DurationSecs = DurationSecs(300);
pub const TAKEOVER_FRESHNESS_SECS: DurationSecs = DurationSecs(900);
pub const AUTO_RESET_GUARD_SECS: DurationSecs = DurationSecs(300);
pub const FABLE_EMPTY_BANK_WAIT_SECS: DurationSecs = DurationSecs(900);
pub const REFUSED_DURATION_SECS: DurationSecs = DurationSecs(6 * 3600);
pub const TRANSIENT_HOLD_SECS: DurationSecs = DurationSecs(3600);
pub const MANUAL_HOLD_SECS: DurationSecs = DurationSecs(3600);
pub const AUTO_SWITCH_COOLDOWN_SECS: DurationSecs = DurationSecs(600);
pub const AUTO_SWITCH_RETRY_SECS: DurationSecs = DurationSecs(60);
pub const PULL_HEADROOM: u8 = 10;

fn live_windows(account: &AccountRecord, now: Timestamp) -> impl Iterator<Item = &UsageWindow> {
    account
        .usage
        .parts()
        .into_iter()
        .flat_map(|(windows, _)| windows)
        .filter(move |w| w.resets_at.is_none_or(|t| t > now))
}

fn blocked(a: &AccountRecord, now: Timestamp) -> bool {
    a.exhausted_until > Some(now) || a.refused_until > Some(now)
}

pub fn at_reserve_limit(a: &AccountRecord, now: Timestamp) -> bool {
    a.reserve.is_some_and(|limit| {
        live_windows(a, now)
            .any(|w| w.kind.is_limit_window() && 100 - w.used_percent.get() <= limit.get())
    })
}

pub fn is_out_of_usage(a: &AccountRecord, now: Timestamp) -> bool {
    blocked(a, now)
        || (!a.reset_state.pending_reset
            && live_windows(a, now).any(|w| w.kind.spends_account() && w.used_percent.get() == 100))
}

fn eligible(a: &AccountRecord, now: Timestamp) -> bool {
    a.has_binding && !a.inactive && !a.health.needs_relogin && !is_out_of_usage(a, now)
}

pub fn headroom(a: &AccountRecord, now: Timestamp) -> Option<u8> {
    let fresh = |at: Timestamp| at <= now && now <= at.after(TAKEOVER_FRESHNESS_SECS);
    if !eligible(a, now) || !fresh(a.health.last_success?) || !fresh(a.usage.parts()?.1) {
        return None;
    }
    live_windows(a, now)
        .filter(|w| w.kind.spends_account() || w.kind.is_limit_window())
        .map(|w| {
            let reserve = if w.kind.is_limit_window() {
                a.reserve.map_or(0, ReserveLimit::get)
            } else {
                0
            };
            (100 - w.used_percent.get()).saturating_sub(reserve)
        })
        .min()
        .filter(|room| *room > 0)
}

pub fn ending_qualifies(a: &AccountRecord, now: Timestamp, local_day_end: Timestamp) -> bool {
    a.end_date.is_some() && now < local_day_end && headroom(a, now) >= Some(PULL_HEADROOM)
}

fn active_end(a: &AccountRecord, now: Timestamp, ends: &LocalDayEnds) -> Option<EndDate> {
    a.end_date.filter(|date| ends.get(date) > Some(&now))
}

// Sort missing or unqualified dates last. min_by_key preserves list order on ties.
fn end_rank(
    a: &AccountRecord,
    room: Option<u8>,
    now: Timestamp,
    ends: &LocalDayEnds,
) -> (bool, Option<EndDate>) {
    let date = active_end(a, now, ends).filter(|_| room >= Some(PULL_HEADROOM));
    (date.is_none(), date)
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub struct FailoverOutcome {
    pub next: Option<AccountId>,
    pub downgrade: bool,
}

pub fn select_failover(
    state: &ProviderPolicyState,
    exclude: Option<&AccountId>,
    now: Timestamp,
    ends: &LocalDayEnds,
) -> FailoverOutcome {
    let next = state
        .accounts
        .iter()
        .filter(|a| Some(&a.id) != exclude && eligible(a, now))
        .min_by_key(|a| {
            let reserved = at_reserve_limit(a, now);
            let free = a.plan_tier.is_free();
            let ending = (!reserved && !free).then(|| end_rank(a, headroom(a, now), now, ends));
            (reserved, free, ending)
        });
    let downgrade = next.is_some_and(|a| {
        at_reserve_limit(a, now)
            || (a.plan_tier.is_free()
                && exclude
                    .and_then(|id| state.account(id))
                    .is_some_and(|old| !old.plan_tier.is_free()))
    });
    FailoverOutcome {
        next: next.map(|a| a.id.clone()),
        downgrade,
    }
}

pub fn select_initial_or_fallback(
    state: &ProviderPolicyState,
    now: Timestamp,
    ends: &LocalDayEnds,
) -> Option<AccountId> {
    state
        .active
        .as_ref()
        .filter(|id| state.account(id).is_some_and(|a| eligible(a, now)))
        .cloned()
        .or_else(|| select_failover(state, None, now, ends).next)
}

fn candidates<'a>(
    state: &'a ProviderPolicyState,
    exclude: &'a AccountId,
    require_native_id: bool,
    now: Timestamp,
) -> impl Iterator<Item = (&'a AccountRecord, u8)> {
    state
        .accounts
        .iter()
        .filter(move |a| {
            a.id != *exclude
                && a.auto_switch_cooldown_until <= Some(now)
                && (!require_native_id
                    || a.native_account_id
                        .as_ref()
                        .is_some_and(|id| !id.trim().is_empty()))
        })
        .filter_map(move |a| Some((a, headroom(a, now)?)))
}

pub fn select_takeover(
    state: &ProviderPolicyState,
    exclude: &AccountId,
    require_native_id: bool,
    now: Timestamp,
    ends: &LocalDayEnds,
) -> Option<AccountId> {
    candidates(state, exclude, require_native_id, now)
        .min_by_key(|(a, room)| {
            (
                a.plan_tier.is_free(),
                end_rank(a, Some(*room), now, ends),
                Reverse(*room),
            )
        })
        .map(|(a, _)| a.id.clone())
}

pub fn select_ending_pull(
    state: &ProviderPolicyState,
    from: &AccountId,
    require_native_id: bool,
    now: Timestamp,
    ends: &LocalDayEnds,
) -> Option<AccountId> {
    let current = state.account(from)?;
    if state.hand_picked.as_ref() == Some(from) || current.auto_switch_cooldown_until > Some(now) {
        return None;
    }
    let current_end = active_end(current, now, ends);
    candidates(state, from, require_native_id, now)
        .filter(|(a, room)| a.plan_tier.is_proven_paid() && *room >= PULL_HEADROOM)
        .filter_map(|(a, _)| Some((a, active_end(a, now, ends)?)))
        .filter(|(_, end)| current_end.is_none_or(|d| *end < d))
        .min_by_key(|(_, date)| *date)
        .map(|(a, _)| a.id.clone())
}

pub fn manual_hold_until(a: &AccountRecord, now: Timestamp) -> Option<Timestamp> {
    (at_reserve_limit(a, now) || is_out_of_usage(a, now)).then(|| now.after(MANUAL_HOLD_SECS))
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum SwitchReason {
    Reserve,
    Exhaustion,
    Ending,
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub enum Decision {
    Keep,
    RetryAt(Timestamp),
    Switch {
        next: AccountId,
        reason: SwitchReason,
        cooldown_until: Timestamp,
    },
}

pub fn decide_on_observation(
    state: &ProviderPolicyState,
    now: Timestamp,
    ends: &LocalDayEnds,
) -> Decision {
    let Some(a) = state.active.as_ref().and_then(|id| state.account(id)) else {
        return Decision::Keep;
    };
    if state.provider == Provider::Antigravity
        || a.manual_hold_until > Some(now)
        || a.auto_switch_cooldown_until > Some(now)
        || a.health.transient_error_until > Some(now)
    {
        return Decision::Keep;
    }
    let reason = if at_reserve_limit(a, now) {
        SwitchReason::Reserve
    } else if state.provider == Provider::Claude
        && state.claude_auto_switch
        && is_out_of_usage(a, now)
    {
        SwitchReason::Exhaustion
    } else {
        SwitchReason::Ending
    };
    let next = match reason {
        SwitchReason::Ending => select_ending_pull(state, &a.id, false, now, ends),
        _ => select_takeover(state, &a.id, false, now, ends),
    };
    match next {
        Some(next) => Decision::Switch {
            next,
            reason,
            cooldown_until: now.after(AUTO_SWITCH_COOLDOWN_SECS),
        },
        None if reason != SwitchReason::Ending => {
            Decision::RetryAt(now.after(AUTO_SWITCH_RETRY_SECS))
        }
        None => Decision::Keep,
    }
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum ResetKind {
    Weekly,
    Fable,
}

impl ResetPolicyState {
    pub fn note_empty_fable_bank(&mut self, now: Timestamp) {
        self.fable_empty_bank_until = Some(now.after(FABLE_EMPTY_BANK_WAIT_SECS));
    }

    pub fn can_auto_reset(&self, kind: ResetKind, global: bool, now: Timestamp) -> bool {
        if self.pending_reset
            || !self.banked_reset_available
            || self
                .last_auto_reset_at
                .is_some_and(|t| now < t.after(AUTO_RESET_GUARD_SECS))
        {
            return false;
        }
        match kind {
            ResetKind::Weekly => self.auto_use_override.unwrap_or(global),
            ResetKind::Fable => self.auto_use_fable && self.fable_empty_bank_until <= Some(now),
        }
    }
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub enum RefusalDecision {
    Stale,
    HoldForReset(ResetKind),
    Switch(AccountId),
    PassThrough,
}

pub fn decide_on_confirmed_limit(
    state: &ProviderPolicyState,
    account_id: &AccountId,
    expected_revision: Revision,
    now: Timestamp,
    ends: &LocalDayEnds,
) -> RefusalDecision {
    if expected_revision != state.revision || state.active.as_ref() != Some(account_id) {
        return RefusalDecision::Stale;
    }
    let Some(a) = state.account(account_id) else {
        return RefusalDecision::Stale;
    };
    if state.provider == Provider::Antigravity {
        return RefusalDecision::PassThrough;
    }
    let outcome = select_failover(state, Some(account_id), now, ends);
    if outcome.downgrade || outcome.next.is_none() {
        let kind = if live_windows(a, now)
            .any(|w| w.kind == WindowKind::Fable && w.used_percent.get() == 100)
        {
            ResetKind::Fable
        } else {
            ResetKind::Weekly
        };
        if a.reset_state
            .can_auto_reset(kind, state.auto_use_reset, now)
        {
            return RefusalDecision::HoldForReset(kind);
        }
    }
    outcome
        .next
        .map_or(RefusalDecision::PassThrough, RefusalDecision::Switch)
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum HealthSignal {
    Throttled,
    Transient,
    NeedsRelogin,
    QualifiedRefusal,
    Success,
}

impl AccountRecord {
    pub fn observe_health(&mut self, signal: HealthSignal, now: Timestamp) {
        match signal {
            HealthSignal::Throttled => (),
            HealthSignal::Transient => {
                self.health.transient_error_until = Some(now.after(TRANSIENT_HOLD_SECS))
            }
            HealthSignal::NeedsRelogin => self.health.needs_relogin = true,
            HealthSignal::QualifiedRefusal => {
                self.refused_until = Some(now.after(REFUSED_DURATION_SECS))
            }
            HealthSignal::Success => {
                self.health = AccountHealth {
                    last_success: Some(now),
                    ..Default::default()
                }
            }
        }
    }
}
