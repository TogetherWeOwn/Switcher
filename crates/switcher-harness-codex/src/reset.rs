use crate::{
    app_server::{AppServer, RateLimits},
    files,
    profile::CodexProfile,
    CodexError, Result,
};
use serde_json::{json, Value};
use std::time::{SystemTime, UNIX_EPOCH};
use switcher_domain::WindowKind;

#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub enum Authorization {
    Unconfirmed,
    Confirmed,
    AutomationOptIn,
}

/// The caller retains one stable key per logical confirmation, including
/// duplicate clicks and retries. The adapter never mints a replacement key.
#[derive(Clone, Copy, Debug)]
pub struct ResetAttempt<'a> {
    pub idempotency_key: &'a str,
    pub native_account_id: &'a str,
    pub credit_id: &'a str,
    pub kind: &'a str,
    pub authorization: Authorization,
}

#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub enum ResetOutcome {
    Reset,
    AlreadyRedeemed,
    NoCredit,
    NothingToReset,
}

#[derive(Debug, PartialEq, Eq)]
pub struct ResetReceipt {
    pub idempotency_key: String,
    pub outcome: ResetOutcome,
    account_id: String,
    before: [Option<u8>; 2],
}

impl ResetReceipt {
    fn parse(key: &str, entry: &Value) -> Result<Self> {
        let outcome = match entry["outcome"].as_str() {
            Some("reset") => ResetOutcome::Reset,
            Some("alreadyRedeemed") => ResetOutcome::AlreadyRedeemed,
            Some("noCredit") => ResetOutcome::NoCredit,
            Some("nothingToReset") => ResetOutcome::NothingToReset,
            _ => return Err(CodexError::ReceiptUnknown),
        };
        Ok(Self {
            idempotency_key: key.to_owned(),
            outcome,
            account_id: entry["account"]
                .as_str()
                .ok_or(CodexError::AttemptConflict)?
                .to_owned(),
            before: serde_json::from_value(entry["before"].clone())
                .map_err(|_| CodexError::AttemptConflict)?,
        })
    }
}

fn percentages(limits: &RateLimits) -> [Option<u8>; 2] {
    let mut values = [None, None];
    for window in limits.windows() {
        match window.kind {
            WindowKind::Session => values[0] = Some(window.used_percent.get()),
            WindowKind::Weekly => values[1] = Some(window.used_percent.get()),
            _ => (),
        }
    }
    values
}

#[derive(Debug)]
pub struct ResetVerification {
    pub limits: RateLimits,
    /// None when no previously used window can be compared.
    pub usage_decreased: Option<bool>,
}

const JOURNAL: &str = ".switcher-resets.json";

fn entries(saved: Option<&str>) -> Result<Value> {
    let journal: Value =
        serde_json::from_str(saved.unwrap_or("{}")).map_err(|_| CodexError::AttemptConflict)?;
    if !journal.is_object() {
        return Err(CodexError::AttemptConflict);
    }
    Ok(journal)
}

#[derive(Debug, PartialEq, Eq)]
pub struct PendingReset {
    pub idempotency_key: String,
    pub native_account_id: String,
    pub credit_id: String,
    pub kind: String,
}

/// Read the durable attempt after a caller crash without authorizing any work.
pub fn pending_reset(profile: &CodexProfile) -> Result<Option<PendingReset>> {
    let saved = files::read(&profile.home.join(JOURNAL))?;
    let journal = entries(saved.as_deref())?;
    for (key, value) in journal.as_object().unwrap() {
        if value["outcome"].is_null() {
            let field = |name: &str| {
                value[name]
                    .as_str()
                    .map(String::from)
                    .ok_or(CodexError::AttemptConflict)
            };
            return Ok(Some(PendingReset {
                idempotency_key: key.clone(),
                native_account_id: field("account")?,
                credit_id: field("credit")?,
                kind: field("kind")?,
            }));
        }
    }
    Ok(None)
}

impl AppServer {
    pub fn consume_reset_credit(&mut self, attempt: ResetAttempt<'_>) -> Result<ResetReceipt> {
        let key = attempt.idempotency_key;
        if attempt.authorization == Authorization::Unconfirmed
            || attempt.kind != "codexRateLimits"
            || key.trim().is_empty()
            || key.len() > 256
            || attempt.credit_id.trim().is_empty()
            || self.profile.native_account_id.as_deref() != Some(attempt.native_account_id)
        {
            return Err(CodexError::UnauthorizedReset);
        }
        let _guard = files::lock(&self.profile.home)?;
        let path = self.profile.home.join(JOURNAL);
        let mut saved = files::read(&path)?;
        let mut journal = entries(saved.as_deref())?;
        let entries = journal.as_object().unwrap();
        let retry = if let Some(entry) = entries.get(key) {
            if entry["account"] != attempt.native_account_id
                || entry["credit"] != attempt.credit_id
                || entry["kind"] != attempt.kind
            {
                return Err(CodexError::AttemptConflict);
            }
            if !entry["outcome"].is_null() {
                return ResetReceipt::parse(key, entry);
            }
            true
        } else {
            if entries.values().any(|e| {
                e["outcome"].is_null()
                    || (e["credit"] == attempt.credit_id
                        && matches!(e["outcome"].as_str(), Some("reset" | "alreadyRedeemed")))
            }) {
                return Err(CodexError::AttemptConflict);
            }
            false
        };
        let (account, limits) = self.identity_and_limits()?;
        if account.and_then(|a| a.id).as_deref() != Some(attempt.native_account_id) {
            return Err(CodexError::IdentityMismatch);
        }
        // A pending attempt may already have consumed the displayed credit.
        // Rechecking availability in that case would prevent receipt recovery.
        if !retry {
            let now = SystemTime::now()
                .duration_since(UNIX_EPOCH)
                .map_err(|_| CodexError::UnauthorizedReset)?
                .as_secs() as i64;
            if limits.resets.available_count == Some(0)
                || !limits.resets.credits.iter().flatten().any(|c| {
                    c.id == attempt.credit_id
                        && c.kind == attempt.kind
                        && c.status == "available"
                        && c.expires_at.is_none_or(|t| t.0 > now)
                })
            {
                return Err(CodexError::UnauthorizedReset);
            }
            journal[key] = json!({
                "account":attempt.native_account_id,
                "credit":attempt.credit_id,
                "kind":attempt.kind,
                "before":percentages(&limits),
                "outcome":null
            });
            let pending = journal.to_string();
            files::replace(&path, saved.as_deref(), Some(&pending))?;
            saved = Some(pending);
        }
        let reply = match self.call(
            "account/rateLimitResetCredit/consume",
            json!({"idempotencyKey":key,"creditId":attempt.credit_id}),
        ) {
            Ok(reply) => reply,
            // A method/parameter rejection on the first attempt happened before
            // execution. Never clear a pending earlier attempt on a retry.
            Err(e @ CodexError::Rpc(-32601 | -32602)) if !retry => {
                journal.as_object_mut().unwrap().remove(key);
                files::replace(&path, saved.as_deref(), Some(&journal.to_string()))?;
                return Err(e);
            }
            Err(_) => return Err(CodexError::ReceiptUnknown),
        };
        journal[key]["outcome"] = reply["outcome"].clone();
        let receipt = ResetReceipt::parse(key, &journal[key])?;
        files::replace(&path, saved.as_deref(), Some(&journal.to_string()))
            .map_err(|_| CodexError::ReceiptUnknown)?;
        Ok(receipt)
    }

    /// Independent, fresh evidence. A decrease alone cannot establish its cause.
    pub fn verify_reset(&mut self, receipt: &ResetReceipt) -> Result<ResetVerification> {
        let (account, limits) = self.identity_and_limits()?;
        if account.and_then(|a| a.id).as_ref() != Some(&receipt.account_id) {
            return Err(CodexError::IdentityMismatch);
        }
        let mut usage_decreased = None;
        for (old, new) in receipt.before.into_iter().zip(percentages(&limits)) {
            if let (Some(old), Some(new)) = (old, new) {
                if old > 0 {
                    usage_decreased = Some(usage_decreased.unwrap_or(false) || new < old);
                }
            }
        }
        Ok(ResetVerification {
            limits,
            usage_decreased,
        })
    }
}
