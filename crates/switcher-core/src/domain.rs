use crate::DISPLAY_STALE_SECS;
use std::{collections::BTreeMap, fmt, path::PathBuf, str::FromStr};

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

/// Authoritative per-provider metadata shared across launcher, lifecycle, enrollment, and adapters.
#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub struct ProviderSpec {
    pub provider: Provider,
    pub id: &'static str,
    pub display_name: &'static str,
    pub primary_shim: &'static str,
    pub shim_names: &'static [&'static str],
    pub native_dir_rel: &'static str,
    pub auth_env_overrides: &'static [&'static str],
}

const PROVIDER_SPECS: [ProviderSpec; 7] = [
    ProviderSpec {
        provider: Provider::Claude,
        id: "claude",
        display_name: "Claude",
        primary_shim: "claude",
        shim_names: &["claude"],
        native_dir_rel: ".claude",
        auth_env_overrides: &[
            "ANTHROPIC_API_KEY",
            "ANTHROPIC_AUTH_TOKEN",
            "CLAUDE_CODE_OAUTH_TOKEN",
            "CLAUDE_CODE_OAUTH_TOKEN_FILE_DESCRIPTOR",
        ],
    },
    ProviderSpec {
        provider: Provider::Codex,
        id: "codex",
        display_name: "Codex",
        primary_shim: "codex",
        shim_names: &["codex"],
        native_dir_rel: ".codex",
        auth_env_overrides: &["OPENAI_API_KEY", "CODEX_API_KEY"],
    },
    ProviderSpec {
        provider: Provider::Antigravity,
        id: "antigravity",
        display_name: "Antigravity",
        primary_shim: "agy",
        shim_names: &["agy", "antigravity"],
        native_dir_rel: ".config/antigravity",
        auth_env_overrides: &[],
    },
    ProviderSpec {
        provider: Provider::Grok,
        id: "grok",
        display_name: "Grok Build",
        primary_shim: "grok",
        shim_names: &["grok"],
        native_dir_rel: ".config/grok",
        auth_env_overrides: &["GROK_API_KEY", "XAI_API_KEY"],
    },
    ProviderSpec {
        provider: Provider::OpenCode,
        id: "opencode",
        display_name: "OpenCode Go",
        primary_shim: "opencode",
        shim_names: &["opencode"],
        native_dir_rel: ".local/share/opencode",
        auth_env_overrides: &[
            "OPENCODE_AUTH_CONTENT",
            "OPENCODE_GO_API_KEY",
            "OPENCODE_CONFIG",
            "OPENCODE_CONFIG_DIR",
            "OPENCODE_CONFIG_CONTENT",
            "OPENCODE_TEST_HOME",
        ],
    },
    ProviderSpec {
        provider: Provider::Gemini,
        id: "gemini",
        display_name: "Gemini",
        primary_shim: "gemini",
        shim_names: &["gemini"],
        native_dir_rel: ".gemini",
        auth_env_overrides: &[
            "GEMINI_API_KEY",
            "GOOGLE_API_KEY",
            "GOOGLE_APPLICATION_CREDENTIALS",
        ],
    },
    ProviderSpec {
        provider: Provider::Copilot,
        id: "copilot",
        display_name: "Copilot",
        primary_shim: "copilot",
        shim_names: &["copilot"],
        native_dir_rel: ".config/github-copilot",
        auth_env_overrides: &["COPILOT_GITHUB_TOKEN", "GH_TOKEN", "GITHUB_TOKEN"],
    },
];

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

    pub const SPECS: &'static [ProviderSpec; 7] = &PROVIDER_SPECS;

    pub const fn spec(self) -> &'static ProviderSpec {
        match self {
            Self::Claude => &PROVIDER_SPECS[0],
            Self::Codex => &PROVIDER_SPECS[1],
            Self::Antigravity => &PROVIDER_SPECS[2],
            Self::Grok => &PROVIDER_SPECS[3],
            Self::OpenCode => &PROVIDER_SPECS[4],
            Self::Gemini => &PROVIDER_SPECS[5],
            Self::Copilot => &PROVIDER_SPECS[6],
        }
    }

    pub const fn as_str(self) -> &'static str {
        self.spec().id
    }

    pub fn from_argv0(argv0: &std::ffi::OsStr) -> Option<Self> {
        let name = std::path::Path::new(argv0).file_name()?.to_str()?;
        Self::SPECS
            .iter()
            .find(|spec| spec.shim_names.contains(&name))
            .map(|spec| spec.provider)
    }

    pub fn all_shim_names() -> impl Iterator<Item = &'static str> {
        Self::SPECS
            .iter()
            .flat_map(|s| s.shim_names.iter().copied())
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

/// Typed persisted account binding parsed at the storage boundary.
#[derive(Clone, Debug, Eq, PartialEq)]
pub enum AccountBinding {
    ProfileDir(PathBuf),
    ManagedHarness { provider: Provider, id: AccountId },
    SimulatedLocal(String),
}

impl AccountBinding {
    pub fn parse(raw: &str) -> Option<Self> {
        if let Some(path) = raw.strip_prefix("profile:") {
            return (!path.is_empty()).then(|| Self::ProfileDir(PathBuf::from(path)));
        }
        if let Some(rest) = raw.strip_prefix("harness:") {
            let (provider, id) = rest.split_once(':')?;
            let provider: Provider = provider.parse().ok()?;
            let id = AccountId::new(id).ok()?;
            return Some(Self::ManagedHarness { provider, id });
        }
        if let Some(rest) = raw.strip_prefix("local:") {
            return (!rest.is_empty()).then(|| Self::SimulatedLocal(rest.to_owned()));
        }
        None
    }

    pub fn is_launchable(&self) -> bool {
        matches!(self, Self::ProfileDir(_) | Self::ManagedHarness { .. })
    }

    pub fn is_simulated(&self) -> bool {
        matches!(self, Self::SimulatedLocal(_))
    }
}

/// Persisted Antigravity operating mode. Only `Multi` enables multi-account switching.
#[derive(Clone, Copy, Debug, Default, Eq, PartialEq)]
pub enum AntigravityMode {
    #[default]
    Unprompted,
    Local,
    Multi,
    Disabled,
    Dismissed,
}

impl AntigravityMode {
    pub fn from_setting(raw: Option<&str>) -> Self {
        match raw {
            Some("multi") => Self::Multi,
            Some("local") => Self::Local,
            Some("disabled") => Self::Disabled,
            Some("dismissed") => Self::Dismissed,
            _ => Self::Unprompted,
        }
    }

    pub const fn as_str(self) -> &'static str {
        match self {
            Self::Unprompted => "unprompted",
            Self::Local => "local",
            Self::Multi => "multi",
            Self::Disabled => "disabled",
            Self::Dismissed => "dismissed",
        }
    }

    pub const fn allows_multi_switch(self) -> bool {
        matches!(self, Self::Multi)
    }
}

/// Public boolean settings owned by the management API, CLI, and web UI.
#[derive(Clone, Copy, Debug, Eq, PartialEq, Hash)]
pub enum PublicSetting {
    MergeAccounts,
    CompactAccounts,
    MenuUsageBars,
    AntigravityOtherModels,
    ResetNotifications,
    AutoUseReset,
    AutoSwitchClaude,
}

impl PublicSetting {
    pub const ALL: [Self; 7] = [
        Self::MergeAccounts,
        Self::CompactAccounts,
        Self::MenuUsageBars,
        Self::AntigravityOtherModels,
        Self::ResetNotifications,
        Self::AutoUseReset,
        Self::AutoSwitchClaude,
    ];

    pub const fn as_str(self) -> &'static str {
        match self {
            Self::MergeAccounts => "merge_accounts",
            Self::CompactAccounts => "compact_accounts",
            Self::MenuUsageBars => "menu_usage_bars",
            Self::AntigravityOtherModels => "antigravity_other_models",
            Self::ResetNotifications => "reset_notifications",
            Self::AutoUseReset => "auto_use_reset",
            Self::AutoSwitchClaude => "auto_switch_claude",
        }
    }

    pub const fn invalidates_policy(self) -> bool {
        matches!(self, Self::AutoSwitchClaude | Self::AutoUseReset)
    }
}

impl FromStr for PublicSetting {
    type Err = &'static str;
    fn from_str(key: &str) -> Result<Self, Self::Err> {
        Self::ALL
            .into_iter()
            .find(|s| s.as_str() == key)
            .ok_or("unknown setting")
    }
}

/// Explicit selection intent separating manual picks from automatic failover.
#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub enum SelectionIntent {
    Manual { hold_until: Option<Timestamp> },
    Automatic { departing_cooldown: Timestamp },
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
