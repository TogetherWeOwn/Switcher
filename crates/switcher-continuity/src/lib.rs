#![forbid(unsafe_code)]
//! Single-writer event coordination. Message content and tool execution stay
//! with the official harness. Only stable session, turn and effect IDs cross here.
pub mod relay;
mod reset;
pub use relay::{ByteIdenticalRelay, PassiveObserver};
pub use reset::*;

use std::collections::{HashMap, HashSet};
use switcher_domain::*;
use switcher_state::{Result, StateStore};

#[derive(Clone, Debug, Eq, PartialEq, Hash)]
pub struct ChatId {
    pub session: String,
    pub thread: String,
}

#[derive(Clone, Debug, Eq, PartialEq)]
pub struct Identity {
    pub account: AccountId,
    pub observed_at: Timestamp,
}

#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub enum Failure {
    ConfirmedLimit { until: Timestamp },
    Throttled,
    Transient,
    IncompleteStream,
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub enum TurnState {
    Running,
    AwaitingApproval(String),
    AwaitingReset {
        kind: ResetKind,
        until: Timestamp,
        attempt_id: Option<String>,
    },
    Failed(Failure),
    Cancelled,
    Complete,
}

#[derive(Debug)]
pub struct Turn {
    pub provider: Provider,
    pub observed_revision: Option<Revision>,
    pub intended_account: AccountId,
    pub observed_account: Option<Identity>,
    pub state: TurnState,
    pub revision: Revision,
    effects: bool,
    resumed: bool,
}

#[derive(Default)]
struct Chat {
    turns: HashMap<String, Turn>,
    tools: HashSet<String>,
    current: String,
}

#[derive(Default)]
pub struct ContinuityCoordinator {
    chats: HashMap<ChatId, Chat>,
    failovers: HashMap<Provider, Failover>,
}

struct Failover {
    from: AccountId,
    to: AccountId,
    before: Revision,
    after: Revision,
}

/// Only a control instruction for an existing harness turn. The harness must
/// preserve its history and originate any subsequent provider attempt.
pub trait OfficialHarness {
    fn resume_turn(&mut self, chat: &ChatId, turn: &str, account: &AccountId) -> Result<()>;
    fn use_reset(&mut self, attempt: &ResetAttempt) -> Receipt;
}

impl ContinuityCoordinator {
    /// A duplicate delivery never replaces a turn or its pending approval.
    pub fn begin(&mut self, id: &ChatId, turn: &str, state: &ProviderPolicyState) -> Result<()> {
        let active = state
            .active
            .as_ref()
            .and_then(|id| state.account(id))
            .filter(|a| a.has_binding && !a.inactive && !a.health.needs_relogin)
            .ok_or("no usable active account")?;
        if id.session.is_empty() || id.thread.is_empty() || turn.is_empty() {
            return Err("missing chat or turn id".into());
        }
        let chat = self.chats.entry(id.clone()).or_default();
        if chat.turns.contains_key(turn)
            || chat.turns.get(&chat.current).is_some_and(|t| {
                matches!(
                    t.state,
                    TurnState::Running
                        | TurnState::AwaitingApproval(_)
                        | TurnState::AwaitingReset { .. }
                )
            })
        {
            return Err("turn already exists or chat busy".into());
        }
        chat.current = turn.into();
        chat.turns.insert(
            turn.into(),
            Turn {
                provider: state.provider,
                observed_revision: None,
                intended_account: active.id.clone(),
                observed_account: None,
                state: TurnState::Running,
                revision: state.revision,
                effects: false,
                resumed: false,
            },
        );
        Ok(())
    }

    pub fn turn(&self, id: &ChatId, turn: &str) -> Option<&Turn> {
        self.chats.get(id)?.turns.get(turn)
    }

    fn current(&mut self, id: &ChatId, turn: &str) -> Result<&mut Chat> {
        self.chats
            .get_mut(id)
            .filter(|c| c.current == turn)
            .ok_or("unknown or superseded turn".into())
    }

    /// Associate evidence with the actual attempt, including after a resume.
    pub fn observe(
        &mut self,
        id: &ChatId,
        turn: &str,
        revision: Revision,
        identity: Identity,
    ) -> Result<()> {
        let t = self.current(id, turn)?.turns.get_mut(turn).unwrap();
        if revision != t.revision
            || !matches!(t.state, TurnState::Running | TurnState::AwaitingApproval(_))
            || t.observed_revision == Some(revision)
                && t.observed_account
                    .as_ref()
                    .is_some_and(|old| old.observed_at >= identity.observed_at)
        {
            return Err("stale observation".into());
        }
        t.observed_revision = Some(revision);
        t.observed_account = Some(identity);
        Ok(())
    }

    /// Reserve an effect once across the whole chat, before executing it.
    pub fn tool(
        &mut self,
        id: &ChatId,
        turn: &str,
        revision: Revision,
        call: &str,
        approval: bool,
    ) -> Result<()> {
        let chat = self.current(id, turn)?;
        let t = chat.turns.get_mut(turn).unwrap();
        if t.revision != revision
            || t.state != TurnState::Running
            || call.is_empty()
            || !chat.tools.insert(call.into())
        {
            return Err("duplicate or blocked tool call".into());
        }
        t.effects = true;
        if approval {
            t.state = TurnState::AwaitingApproval(call.into());
        }
        Ok(())
    }

    pub fn resolve_approval(&mut self, id: &ChatId, turn: &str, call: &str) -> Result<()> {
        let t = self.current(id, turn)?.turns.get_mut(turn).unwrap();
        if !matches!(&t.state, TurnState::AwaitingApproval(c) if c == call) {
            return Err("no matching approval".into());
        }
        t.state = TurnState::Running;
        Ok(())
    }

    pub fn finish(
        &mut self,
        id: &ChatId,
        turn: &str,
        revision: Revision,
        cancelled: bool,
    ) -> Result<()> {
        let t = self.current(id, turn)?.turns.get_mut(turn).unwrap();
        if t.revision != revision
            || (t.state != TurnState::Running
                && !(cancelled
                    && matches!(
                        t.state,
                        TurnState::AwaitingApproval(_) | TurnState::AwaitingReset { .. }
                    )))
        {
            return Err("turn closed or awaiting approval".into());
        }
        t.state = if cancelled {
            TurnState::Cancelled
        } else {
            TurnState::Complete
        };
        Ok(())
    }

    /// Call after the original response has been forwarded. Ambiguous work,
    /// mismatched evidence and unrelated failures never trigger a retry.
    pub fn recover(
        &mut self,
        store: &mut StateStore,
        event: Refusal<'_>,
        ends: &LocalDayEnds,
        harness: &mut impl OfficialHarness,
    ) -> Result<RefusalDecision> {
        let Refusal {
            chat: id,
            turn,
            revision,
            failure,
            now,
        } = event;
        let t = self
            .chats
            .get_mut(id)
            .filter(|chat| chat.current == turn)
            .and_then(|chat| chat.turns.get_mut(turn))
            .ok_or("unknown or superseded turn")?;
        if t.state != TurnState::Running || t.revision != revision {
            return Ok(RefusalDecision::Stale);
        }
        t.state = TurnState::Failed(failure);
        let Failure::ConfirmedLimit { until } = failure else {
            return Ok(RefusalDecision::PassThrough);
        };
        let Some(identity) = &t.observed_account else {
            return Ok(RefusalDecision::Stale);
        };
        if t.observed_revision != Some(revision)
            || identity.account != t.intended_account
            || identity.observed_at > now
            || until <= now
        {
            return Ok(RefusalDecision::Stale);
        }
        let provider = t.provider;
        let state = store.load_provider_state(provider)?;
        let decision = decide_on_confirmed_limit(&state, &identity.account, revision, now, ends);
        let (next, committed) = match decision {
            RefusalDecision::HoldForReset(kind) => {
                if t.effects || t.resumed {
                    return Ok(RefusalDecision::PassThrough);
                }
                t.state = TurnState::AwaitingReset {
                    kind,
                    until,
                    attempt_id: None,
                };
                return Ok(decision);
            }
            RefusalDecision::Switch(next) => {
                let after = store.commit_exhaustion_and_failover(
                    provider,
                    &identity.account,
                    until,
                    revision,
                    &next,
                )?;
                self.failovers.insert(
                    provider,
                    Failover {
                        from: identity.account.clone(),
                        to: next.clone(),
                        before: revision,
                        after,
                    },
                );
                (next, after)
            }
            RefusalDecision::Stale => {
                // A sibling thread may already have committed this same
                // transition. Never adopt an unrelated or superseded pick.
                let Some(change) = self.failovers.get(&provider).filter(|change| {
                    change.before == revision
                        && change.after == state.revision
                        && change.from == identity.account
                        && state.active.as_ref() == Some(&change.to)
                        && state
                            .account(&change.from)
                            .is_some_and(|a| a.exhausted_until > Some(now))
                }) else {
                    return Ok(decision);
                };
                (change.to.clone(), change.after)
            }
            RefusalDecision::PassThrough => return Ok(decision),
        };
        if t.effects || t.resumed {
            return Ok(RefusalDecision::PassThrough);
        }
        t.intended_account = next.clone();
        t.revision = committed;
        t.resumed = true;
        harness.resume_turn(id, turn, &next)?;
        t.state = TurnState::Running;
        Ok(RefusalDecision::Switch(next))
    }
}

pub struct Refusal<'a> {
    pub chat: &'a ChatId,
    pub turn: &'a str,
    pub revision: Revision,
    pub failure: Failure,
    pub now: Timestamp,
}
