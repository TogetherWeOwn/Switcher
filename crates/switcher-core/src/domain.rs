use crate::DISPLAY_STALE_SECS;
use std::{collections::BTreeMap, fmt, str::FromStr};

#[derive(Clone, Copy, Debug, Eq, PartialEq, Hash)]
pub enum Provider {
    Claude,
    Codex,
    Antigravity,
    Grok,
    OpenCode,
    Gemini,
    Copilot,
}

impl Provider {
    pub const ALL: [Self; 7] = [
        Self::Claude,
        Self::Codex,
        Self::Antigravity,
        Self::Grok,
        Self::OpenCode,
        Self::Gemini,
        Self::Copilot,
    ];

    pub const fn as_str(self) -> &'static str {
        match self {
            Self::Claude => "claude",
            Self::Codex => "codex",
            Self::Antigravity => "antigravity",
            Self::Grok => "grok",
            Self::OpenCode => "opencode",
            Self::Gemini => "gemini",
            Self::Copilot => "copilot",
        }
    }

    pub fn from_argv0(argv0: &std::ffi::OsStr) -> Option<Self> {
        let name = std::path::Path::new(argv0).file_name()?;
        Some(match name.as_encoded_bytes() {
            b"codex" => Self::Codex,
            b"claude" => Self::Claude,
            b"agy" | b"antigravity" => Self::Antigravity,
            b"grok" => Self::Grok,
            b"opencode" => Self::OpenCode,
            b"gemini" => Self::Gemini,
            b"copilot" => Self::Copilot,
            _ => return None,
        })
    }
}

impl FromStr for Provider {
    type Err = &'static str;
    fn from_str(id: &str) -> Result<Self, Self::Err> {
        Self::ALL
            .into_iter()
            .find(|p| p.as_str() == id)
            .ok_or("unknown provider")
    }
}

#[derive(Clone, Debug, Eq, PartialEq, Hash, Ord, PartialOrd)]
pub struct AccountId(String);

impl AccountId {
    pub fn new(id: impl Into<String>) -> Result<Self, &'static str> {
        let id = id.into();
        if id.trim().is_empty() || id.contains('\0') {
            return Err("invalid account id");
        }
        Ok(Self(id))
    }

    pub fn as_str(&self) -> &str {
        &self.0
    }
}

#[derive(Clone, Copy, Debug, Default, PartialEq, Eq, PartialOrd, Ord)]
pub struct Revision(pub u64);

#[derive(Clone, Copy, Debug, PartialEq, Eq, PartialOrd, Ord)]
pub struct Timestamp(pub i64);

#[derive(Clone, Copy, Debug, PartialEq, Eq, PartialOrd, Ord)]
pub struct DurationSecs(pub i64);

impl Timestamp {
    pub fn after(self, duration: DurationSecs) -> Self {
        Self(self.0.saturating_add(duration.0))
    }
}

#[derive(Clone, Copy, Debug, PartialEq, Eq, PartialOrd, Ord)]
pub struct Percent(u8);

impl Percent {
    pub fn new(value: u8) -> Result<Self, &'static str> {
        (value <= 100)
            .then_some(Self(value))
            .ok_or("percent must be 0..=100")
    }

    pub fn get(self) -> u8 {
        self.0
    }
}

#[derive(Clone, Copy, Debug, PartialEq, Eq, PartialOrd, Ord)]
pub struct ReserveLimit(u8);

impl ReserveLimit {
    pub fn new(value: u8) -> Result<Self, &'static str> {
        (1..=95)
            .contains(&value)
            .then_some(Self(value))
            .ok_or("reserve must be 1..=95")
    }

    pub fn get(self) -> u8 {
        self.0
    }
}

#[derive(Clone, Debug, Default, PartialEq, Eq)]
pub enum PlanTier {
    Free,
    Paid(String),
    #[default]
    Unknown,
}

impl PlanTier {
    pub fn from_label(label: &str) -> Self {
        match label.trim().to_ascii_lowercase().as_str() {
            "" | "unknown" => Self::Unknown,
            name if name == "free" || name.ends_with("_free") => Self::Free,
            _ => Self::Paid(label.to_owned()),
        }
    }

    pub fn is_free(&self) -> bool {
        matches!(self, Self::Free)
    }
    pub fn is_proven_paid(&self) -> bool {
        matches!(self, Self::Paid(_))
    }
}

#[derive(Clone, Copy, Debug, PartialEq, Eq, PartialOrd, Ord)]
pub struct EndDate(u16, u8, u8);

impl FromStr for EndDate {
    type Err = &'static str;
    fn from_str(date: &str) -> Result<Self, Self::Err> {
        const INVALID: &str = "invalid end date";
        if date.len() != 10
            || !date.bytes().enumerate().all(|(i, b)| {
                if matches!(i, 4 | 7) {
                    b == b'-'
                } else {
                    b.is_ascii_digit()
                }
            })
        {
            return Err(INVALID);
        }
        let year = date[..4].parse().map_err(|_| INVALID)?;
        let month = date[5..7].parse().map_err(|_| INVALID)?;
        let day = date[8..].parse().map_err(|_| INVALID)?;
        let days = match month {
            2 if year % 4 == 0 && (year % 100 != 0 || year % 400 == 0) => 29,
            2 => 28,
            4 | 6 | 9 | 11 => 30,
            1..=12 => 31,
            _ => return Err(INVALID),
        };
        if !(2000..=2200).contains(&year) || !(1..=days).contains(&day) {
            return Err(INVALID);
        }
        Ok(Self(year, month, day))
    }
}

impl fmt::Display for EndDate {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        write!(f, "{:04}-{:02}-{:02}", self.0, self.1, self.2)
    }
}

impl EndDate {
    pub fn ymd(self) -> (u16, u8, u8) {
        (self.0, self.1, self.2)
    }

    pub fn check_settable(self, today: Self) -> Result<(), &'static str> {
        if self < today || self > Self(today.0 + 10, today.1, today.2) {
            return Err("end date must be today through ten years ahead");
        }
        Ok(())
    }
}

/// First instant of the *next* local day, supplied by a timezone-aware caller.
pub type LocalDayEnds = BTreeMap<EndDate, Timestamp>;

#[derive(Clone, Debug, PartialEq, Eq)]
pub enum WindowKind {
    Session,
    Weekly,
    Monthly,
    Fable,
    ModelSpecific(String),
}

impl WindowKind {
    pub fn is_limit_window(&self) -> bool {
        matches!(self, Self::Weekly | Self::Monthly)
    }
    pub fn spends_account(&self) -> bool {
        matches!(self, Self::Session | Self::Weekly | Self::Fable)
    }
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub struct UsageWindow {
    pub kind: WindowKind,
    pub used_percent: Percent,
    pub resets_at: Option<Timestamp>,
}

#[derive(Clone, Debug, Default, PartialEq, Eq)]
pub enum Observation<T> {
    #[default]
    Unknown,
    Current {
        value: T,
        observed_at: Timestamp,
    },
    Stale {
        value: T,
        observed_at: Timestamp,
    },
}

impl<T> Observation<T> {
    pub fn parts(&self) -> Option<(&T, Timestamp)> {
        match self {
            Self::Unknown => None,
            Self::Current { value, observed_at } | Self::Stale { value, observed_at } => {
                Some((value, *observed_at))
            }
        }
    }

    pub fn display(&self, now: Timestamp) -> Observation<&T> {
        match self.parts() {
            None => Observation::Unknown,
            Some((value, observed_at))
                if matches!(self, Self::Stale { .. })
                    || now > observed_at.after(DISPLAY_STALE_SECS) =>
            {
                Observation::Stale { value, observed_at }
            }
            Some((value, observed_at)) => Observation::Current { value, observed_at },
        }
    }
}

#[derive(Clone, Debug, Default, PartialEq, Eq)]
pub struct AccountHealth {
    pub last_success: Option<Timestamp>,
    pub needs_relogin: bool,
    pub transient_error_until: Option<Timestamp>,
}

#[derive(Clone, Debug, Default, PartialEq, Eq)]
pub struct ResetPolicyState {
    pub pending_reset: bool,
    pub last_auto_reset_at: Option<Timestamp>,
    pub fable_empty_bank_until: Option<Timestamp>,
    pub auto_use_override: Option<bool>,
    pub auto_use_fable: bool,
    pub banked_reset_available: bool,
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub struct AccountRecord {
    pub id: AccountId,
    pub email: String,
    pub plan_tier: PlanTier,
    pub has_binding: bool,
    pub native_account_id: Option<String>,
    pub inactive: bool,
    pub reserve: Option<ReserveLimit>,
    pub end_date: Option<EndDate>,
    pub exhausted_until: Option<Timestamp>,
    pub refused_until: Option<Timestamp>,
    pub manual_hold_until: Option<Timestamp>,
    pub auto_switch_cooldown_until: Option<Timestamp>,
    pub health: AccountHealth,
    pub usage: Observation<Vec<UsageWindow>>,
    pub reset_state: ResetPolicyState,
    pub account_revision: Revision,
    pub quota_revision: Revision,
}

impl AccountRecord {
    pub fn new(id: AccountId) -> Self {
        Self {
            id,
            email: String::new(),
            plan_tier: PlanTier::Unknown,
            has_binding: false,
            native_account_id: None,
            inactive: false,
            reserve: None,
            end_date: None,
            exhausted_until: None,
            refused_until: None,
            manual_hold_until: None,
            auto_switch_cooldown_until: None,
            health: AccountHealth::default(),
            usage: Observation::Unknown,
            reset_state: ResetPolicyState::default(),
            account_revision: Revision(0),
            quota_revision: Revision(0),
        }
    }
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub struct ProviderPolicyState {
    pub provider: Provider,
    pub accounts: Vec<AccountRecord>,
    pub active: Option<AccountId>,
    pub hand_picked: Option<AccountId>,
    pub revision: Revision,
    pub claude_auto_switch: bool,
    pub auto_use_reset: bool,
}

impl ProviderPolicyState {
    pub fn new(provider: Provider) -> Self {
        Self {
            provider,
            accounts: Vec::new(),
            active: None,
            hand_picked: None,
            revision: Revision(0),
            claude_auto_switch: false,
            auto_use_reset: false,
        }
    }

    pub fn account(&self, id: &AccountId) -> Option<&AccountRecord> {
        self.accounts.iter().find(|a| a.id == *id)
    }
}
