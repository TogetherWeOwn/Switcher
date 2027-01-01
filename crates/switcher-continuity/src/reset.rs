use super::*;
use serde_json::{json, Value};

const JOURNAL: &str = "continuity.reset_attempts.v1";

#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub enum Authorization {
    Unconfirmed,
    Confirmed,
    Automatic,
}

#[derive(Clone, Debug)]
pub struct ResetAttempt {
    pub attempt_id: String,
    pub idempotency_key: String,
    pub provider: Provider,
    pub account: AccountId,
    pub credit_id: String,
    pub kind: ResetKind,
    pub authorization: Authorization,
    pub account_revision: Revision,
    pub quota_revision: Revision,
}

#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub enum Receipt {
    Unknown,
    Redeemed,
    AlreadyRedeemed,
    Rejected,
}

impl Receipt {
    fn label(self) -> &'static str {
        match self {
            Self::Unknown => "pending",
            Self::Redeemed => "redeemed",
            Self::AlreadyRedeemed => "already_redeemed",
            Self::Rejected => "rejected",
        }
    }

    fn read(value: &Value) -> Result<Self> {
        match value["receipt"].as_str() {
            Some("pending") => Ok(Self::Unknown),
            Some("redeemed") => Ok(Self::Redeemed),
            Some("already_redeemed") => Ok(Self::AlreadyRedeemed),
            Some("rejected") => Ok(Self::Rejected),
            _ => Err("invalid reset receipt".into()),
        }
    }
}

fn journal(store: &StateStore) -> Result<Vec<Value>> {
    let settings = store.get_settings()?;
    serde_json::from_str(settings.get(JOURNAL).map_or("[]", String::as_str))
        .map_err(|_| "invalid reset journal".into())
}

impl ResetAttempt {
    fn binding(&self) -> Value {
        json!({
            "attempt": self.attempt_id, "key": self.idempotency_key,
            "provider": self.provider.as_str(), "account": self.account.as_str(),
            "credit": self.credit_id, "kind": match self.kind {
                ResetKind::Weekly => "weekly", ResetKind::Fable => "fable"
            },
            "account_revision": self.account_revision.0, "quota_revision": self.quota_revision.0,
            "automatic": self.authorization == Authorization::Automatic
        })
    }
}

impl ContinuityCoordinator {
    /// The official harness adapter must check native identity, availability
    /// and expiry of the exact displayed credit before consuming it. An
    /// unknown outcome blocks new spends until an authoritative receipt.
    pub fn spend(
        &mut self,
        store: &mut StateStore,
        attempt: &ResetAttempt,
        now: Timestamp,
        harness: &mut impl OfficialHarness,
    ) -> Result<Receipt> {
        if attempt.authorization == Authorization::Unconfirmed
            || [
                &attempt.attempt_id,
                &attempt.idempotency_key,
                &attempt.credit_id,
            ]
            .iter()
            .any(|s| s.trim().is_empty() || s.len() > 256 || s.contains(char::is_control))
        {
            return Err("unconfirmed or invalid reset".into());
        }
        let mut entries = journal(store)?;
        let binding = attempt.binding();
        for entry in &entries {
            let b = &entry["binding"];
            let receipt = Receipt::read(entry)?;
            if b == &binding {
                return Ok(receipt);
            }
            if b["attempt"] == attempt.attempt_id || b["key"] == attempt.idempotency_key {
                return Err("reset attempt or key conflict".into());
            }
            if b["provider"] == attempt.provider.as_str()
                && b["account"] == attempt.account.as_str()
            {
                if receipt == Receipt::Unknown
                    || (receipt != Receipt::Rejected && b["credit"] == attempt.credit_id)
                {
                    return Err("pending reset or spent credit".into());
                }
                if attempt.authorization == Authorization::Automatic && b["automatic"] == true {
                    let at = Timestamp(entry["at"].as_i64().ok_or("invalid reset time")?);
                    if now < at.after(AUTO_RESET_GUARD_SECS) {
                        return Err("automatic reset cooldown".into());
                    }
                }
            }
        }
        let state = store.load_provider_state(attempt.provider)?;
        let account = state.account(&attempt.account).ok_or("unknown account")?;
        let policy = &account.reset_state;
        if !matches!(state.provider, Provider::Claude | Provider::Codex)
            || account.inactive
            || !account.has_binding
            || account.health.needs_relogin
            || account.account_revision != attempt.account_revision
            || account.quota_revision != attempt.quota_revision
            || policy.pending_reset
            || !policy.banked_reset_available
        {
            return Err("stale or ineligible reset".into());
        }
        // Bind all waiting threads for this refusal to the same spend.
        let mut holds = self
            .chats
            .values_mut()
            .filter_map(|chat| chat.turns.get_mut(&chat.current))
            .filter(|t| {
                t.provider == state.provider
                    && t.intended_account == account.id
                    && t.revision == state.revision
            })
            .filter_map(|t| match &mut t.state {
                TurnState::AwaitingReset {
                    kind,
                    until,
                    attempt_id,
                } if *kind == attempt.kind && *until > now && attempt_id.is_none() => {
                    Some(attempt_id)
                }
                _ => None,
            })
            .peekable();
        if attempt.authorization == Authorization::Automatic
            && (holds.peek().is_none()
                || state.active.as_ref() != Some(&account.id)
                || !policy.can_auto_reset(attempt.kind, state.auto_use_reset, now))
        {
            return Err("automatic reset disabled".into());
        }
        entries.push(json!({"binding":binding, "receipt": Receipt::Unknown.label(), "at":now.0}));
        // This transaction commits before handing control to the adapter.
        store.set_setting(JOURNAL, Value::Array(entries))?;
        for slot in holds {
            *slot = Some(attempt.attempt_id.clone());
        }
        let receipt = harness.use_reset(attempt);
        self.acknowledge(store, attempt, receipt)
    }

    /// Reconcile late evidence without dispatching or changing observed usage.
    pub fn acknowledge(
        &mut self,
        store: &mut StateStore,
        attempt: &ResetAttempt,
        receipt: Receipt,
    ) -> Result<Receipt> {
        let mut entries = journal(store)?;
        let binding = attempt.binding();
        let entry = entries
            .iter_mut()
            .find(|e| e["binding"] == binding)
            .ok_or("unmatched reset receipt")?;
        let existing = Receipt::read(entry)?;
        if existing != Receipt::Unknown || receipt == Receipt::Unknown {
            return Ok(existing);
        }
        entry["receipt"] = json!(receipt.label());
        store.set_setting(JOURNAL, Value::Array(entries))?;
        if receipt == Receipt::Rejected {
            for chat in self.chats.values_mut() {
                let t = chat.turns.get_mut(&chat.current).unwrap();
                if let TurnState::AwaitingReset {
                    until,
                    attempt_id: Some(id),
                    ..
                } = &t.state
                {
                    if id == &attempt.attempt_id {
                        t.state = TurnState::Failed(Failure::ConfirmedLimit { until: *until });
                    }
                }
            }
        }
        Ok(receipt)
    }

    /// Require both an authoritative receipt and fresh harness observations
    /// on the same enrollment before asking the harness to continue a turn.
    pub fn resume_after_reset(
        &mut self,
        store: &mut StateStore,
        chat: &ChatId,
        turn: &str,
        attempt: &ResetAttempt,
        now: Timestamp,
        harness: &mut impl OfficialHarness,
    ) -> Result<()> {
        let t = self.current(chat, turn)?.turns.get_mut(turn).unwrap();
        if !matches!(&t.state, TurnState::AwaitingReset { attempt_id: Some(id), .. } if id == &attempt.attempt_id)
        {
            return Err("turn is not waiting for this reset".into());
        }
        let binding = attempt.binding();
        let entry = journal(store)?
            .into_iter()
            .find(|e| e["binding"] == binding)
            .ok_or("unknown attempt")?;
        if !matches!(
            Receipt::read(&entry)?,
            Receipt::Redeemed | Receipt::AlreadyRedeemed
        ) {
            return Err("unconfirmed redemption".into());
        }
        let state = store.load_provider_state(t.provider)?;
        let account = state
            .account(&t.intended_account)
            .ok_or("missing reset account")?;
        let kind = match attempt.kind {
            ResetKind::Weekly => WindowKind::Weekly,
            ResetKind::Fable => WindowKind::Fable,
        };
        let spent_at = Timestamp(entry["at"].as_i64().ok_or("invalid reset time")?);
        if state.active.as_ref() != Some(&account.id)
            || account.account_revision != attempt.account_revision
            || account.quota_revision <= attempt.quota_revision
            || is_out_of_usage(account, now)
            || !matches!(account.usage.display(now), Observation::Current {value,observed_at}
                if observed_at > spent_at && observed_at <= now && value.iter().any(|w|
                    w.kind == kind && w.used_percent.get() < 100 && w.resets_at.is_none_or(|end| end > now)))
        {
            return Err("missing fresh reset window".into());
        }
        t.resumed = true;
        t.revision = state.revision;
        t.state = TurnState::Failed(Failure::IncompleteStream);
        harness.resume_turn(chat, turn, &t.intended_account)?;
        t.state = TurnState::Running;
        Ok(())
    }
}
