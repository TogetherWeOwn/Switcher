use crate::{CodexError, Result};
use serde_json::Value;
use switcher_domain::{Percent, PlanTier, Timestamp, UsageWindow, WindowKind};

#[derive(Clone, Debug, Default, PartialEq, Eq)]
pub struct ObservedAccount {
    pub id: Option<String>,
    pub email: Option<String>,
    pub plan: PlanTier,
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub struct RateLimitBucket {
    pub limit_id: String,
    pub primary: Option<UsageWindow>,
    pub secondary: Option<UsageWindow>,
    pub prepaid_balance: Option<String>,
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub struct ResetCredit {
    pub id: String,
    pub kind: String,
    pub status: String,
    pub expires_at: Option<Timestamp>,
}

#[derive(Clone, Debug, Default, PartialEq, Eq)]
pub struct ResetCreditState {
    pub available_count: Option<u64>,
    pub credits: Option<Vec<ResetCredit>>,
}

#[derive(Clone, Debug, Default, PartialEq, Eq)]
pub struct RateLimits {
    pub account_id: Option<String>,
    pub plan: Option<PlanTier>,
    pub buckets: Option<Vec<RateLimitBucket>>,
    pub resets: ResetCreditState,
}

#[derive(Debug, PartialEq, Eq)]
pub struct AccountUsage {
    pub lifetime_tokens: Option<u64>,
    pub peak_daily_tokens: Option<u64>,
    pub longest_running_turn_sec: Option<u64>,
    pub current_streak_days: Option<u64>,
    pub longest_streak_days: Option<u64>,
    pub daily_tokens: Option<Vec<(String, u64)>>,
}

#[derive(Debug, PartialEq, Eq)]
pub struct AppServerSnapshot {
    pub account: Option<ObservedAccount>,
    pub limits: RateLimits,
    pub usage: AccountUsage,
}

impl AppServerSnapshot {
    pub fn apply_update(&mut self, update: RateLimits) -> Result<()> {
        if let Some(account) = &self.account {
            if account
                .id
                .as_ref()
                .zip(update.account_id.as_ref())
                .is_some_and(|(x, y)| x != y)
            {
                return Err(CodexError::IdentityMismatch);
            }
        }
        self.limits.apply_update(update)?;
        if let (Some(a), Some(tier)) = (&mut self.account, &self.limits.plan) {
            a.plan = tier.clone();
        }
        Ok(())
    }
}

fn plan(label: &str) -> PlanTier {
    match label.to_ascii_lowercase().as_str() {
        "free" => PlanTier::Free,
        "plus"
        | "pro"
        | "team"
        | "business"
        | "enterprise"
        | "edu"
        | "go"
        | "prolite"
        | "promax"
        | "self_serve_business_prolite"
        | "self_serve_business_usage_based"
        | "ent26"
        | "hc_consumption"
        | "law"
        | "finserv"
        | "enterprise_cbp_automation"
        | "enterprise_cbp_usage_based"
        | "edu_plus"
        | "edu_pro"
        | "sci"
        | "sci_plus" => PlanTier::Paid(label.to_owned()),
        _ => PlanTier::Unknown,
    }
}

fn string(value: &Value) -> Option<String> {
    value
        .as_str()
        .filter(|s| !s.trim().is_empty())
        .map(String::from)
}

pub(crate) fn account(v: &Value) -> Result<Option<ObservedAccount>> {
    let a = v.get("account").ok_or(CodexError::Protocol)?;
    if a.is_null() {
        return Ok(None);
    }
    if !a.is_object() {
        return Err(CodexError::Protocol);
    }
    Ok(Some(ObservedAccount {
        id: string(&a["accountId"])
            .or_else(|| string(&a["id"]))
            .or_else(|| string(&v["accountId"])),
        email: string(&a["email"]),
        plan: a["planType"].as_str().map(plan).unwrap_or_default(),
    }))
}

pub(crate) fn usage(v: &Value) -> Result<AccountUsage> {
    let s = &v["summary"];
    if !s.is_object() {
        return Err(CodexError::Protocol);
    }
    let daily_tokens = v["dailyUsageBuckets"]
        .as_array()
        .map(|rows| {
            rows.iter()
                .map(|b| {
                    Ok((
                        string(&b["startDate"]).ok_or(CodexError::Protocol)?,
                        b["tokens"].as_u64().ok_or(CodexError::Protocol)?,
                    ))
                })
                .collect::<Result<_>>()
        })
        .transpose()?;
    Ok(AccountUsage {
        lifetime_tokens: s["lifetimeTokens"].as_u64(),
        peak_daily_tokens: s["peakDailyTokens"].as_u64(),
        longest_running_turn_sec: s["longestRunningTurnSec"].as_u64(),
        current_streak_days: s["currentStreakDays"].as_u64(),
        longest_streak_days: s["longestStreakDays"].as_u64(),
        daily_tokens,
    })
}

fn window(v: &Value, id: &str, fallback: WindowKind) -> Result<Option<UsageWindow>> {
    if v.is_null() || v["usedPercent"].is_null() {
        return Ok(None);
    }
    let percent = v["usedPercent"]
        .as_u64()
        .and_then(|n| u8::try_from(n).ok())
        .and_then(|p| Percent::new(p).ok())
        .ok_or(CodexError::Protocol)?;
    let kind = if id != "codex" {
        WindowKind::ModelSpecific(id.to_owned())
    } else {
        match v["windowDurationMins"].as_i64() {
            Some(300) => WindowKind::Session,
            Some(10080) => WindowKind::Weekly,
            Some(40320..=44640) => WindowKind::Monthly,
            None => fallback,
            _ => return Ok(None),
        }
    };
    Ok(Some(UsageWindow {
        kind,
        used_percent: percent,
        resets_at: v["resetsAt"].as_i64().map(Timestamp),
    }))
}

fn bucket(v: &Value, id: &str) -> Result<RateLimitBucket> {
    if !v.is_object() {
        return Err(CodexError::Protocol);
    }
    Ok(RateLimitBucket {
        limit_id: id.to_owned(),
        primary: window(&v["primary"], id, WindowKind::Session)?,
        secondary: window(&v["secondary"], id, WindowKind::Weekly)?,
        prepaid_balance: string(&v["credits"]["balance"]),
    })
}

impl RateLimits {
    pub fn windows(&self) -> impl Iterator<Item = &UsageWindow> {
        self.buckets
            .iter()
            .flatten()
            .flat_map(|b| b.primary.iter().chain(&b.secondary))
    }

    pub(crate) fn parse(v: &Value) -> Result<Self> {
        if !v.is_object() {
            return Err(CodexError::Protocol);
        }
        let mut buckets = None;
        let mut label = None;
        if let Some(map) = v["rateLimitsByLimitId"].as_object() {
            buckets = Some(
                map.iter()
                    .map(|(id, b)| bucket(b, id))
                    .collect::<Result<Vec<_>>>()?,
            );
            label = v["rateLimitsByLimitId"]["codex"]["planType"].as_str();
        }
        let single = &v["rateLimits"];
        if !single.is_null() {
            let id = single["limitId"].as_str().unwrap_or("codex");
            let list = buckets.get_or_insert_default();
            let legacy = bucket(single, id)?;
            if let Some(known) = list.iter_mut().find(|b| b.limit_id == id) {
                known.primary = known.primary.take().or(legacy.primary);
                known.secondary = known.secondary.take().or(legacy.secondary);
                known.prepaid_balance = known.prepaid_balance.take().or(legacy.prepaid_balance);
            } else {
                list.push(legacy);
            }
            label = label.or_else(|| single["planType"].as_str());
        }
        let summary = &v["rateLimitResetCredits"];
        // The server can cap the detail list independently of availableCount.
        let credits = summary["credits"]
            .as_array()
            .map(|rows| {
                rows.iter()
                    .map(|row| {
                        Ok(ResetCredit {
                            id: string(&row["id"]).ok_or(CodexError::Protocol)?,
                            kind: string(&row["resetType"]).ok_or(CodexError::Protocol)?,
                            status: string(&row["status"]).ok_or(CodexError::Protocol)?,
                            expires_at: row["expiresAt"].as_i64().map(Timestamp),
                        })
                    })
                    .collect::<Result<_>>()
            })
            .transpose()?;
        Ok(Self {
            account_id: string(&v["accountId"]),
            plan: label.map(plan),
            buckets,
            resets: ResetCreditState {
                available_count: summary["availableCount"].as_u64(),
                credits,
            },
        })
    }

    /// A bucket-only notification leaves other buckets and the inventory intact.
    /// A fresh count without a list invalidates any older detail rows.
    pub fn apply_update(&mut self, update: Self) -> Result<()> {
        if self
            .account_id
            .as_ref()
            .zip(update.account_id.as_ref())
            .is_some_and(|(a, b)| a != b)
        {
            return Err(CodexError::IdentityMismatch);
        }
        if self.account_id.is_none() {
            self.account_id = update.account_id;
        }
        if update.plan.is_some() {
            self.plan = update.plan;
        }
        if update.resets.credits.is_some() || update.resets.available_count.is_some() {
            self.resets = update.resets;
        }
        for incoming in update.buckets.into_iter().flatten() {
            let list = self.buckets.get_or_insert_default();
            if let Some(old) = list.iter_mut().find(|b| b.limit_id == incoming.limit_id) {
                if incoming.primary.is_some() {
                    old.primary = incoming.primary;
                }
                if incoming.secondary.is_some() {
                    old.secondary = incoming.secondary;
                }
                if incoming.prepaid_balance.is_some() {
                    old.prepaid_balance = incoming.prepaid_balance;
                }
            } else {
                list.push(incoming);
            }
        }
        Ok(())
    }
}
