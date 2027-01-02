use super::*;
use std::cmp::Reverse;

pub const DISPLAY_STALE_SECS: DurationSecs = DurationSecs(300);
pub const TAKEOVER_FRESHNESS_SECS: DurationSecs = DurationSecs(900);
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

fn active_end(a: &AccountRecord, now: Timestamp, ends: &LocalDayEnds) -> Option<EndDate> {
    a.end_date.filter(|date| ends.get(date) > Some(&now))
}

#[derive(Clone, Copy, Debug, PartialEq, Eq, PartialOrd, Ord)]
enum EndRank {
    Qualifying(EndDate),
    Unqualified,
}

fn end_rank(a: &AccountRecord, room: Option<u8>, now: Timestamp, ends: &LocalDayEnds) -> EndRank {
    active_end(a, now, ends)
        .filter(|_| room >= Some(PULL_HEADROOM))
        .map_or(EndRank::Unqualified, EndRank::Qualifying)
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
