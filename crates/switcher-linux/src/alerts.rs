use crate::Clock;
use serde::{Deserialize, Serialize};
use std::io;
use std::process::{Command, Stdio};
use switcher_domain::{AccountId, Observation, Provider, Timestamp, UsageWindow, WindowKind};
use switcher_state::{Result as StateResult, StateError, StateStore};

const ALERT_KEY: &str = "linux_window_reset_alerts";
const CATCH_UP_SECS: i64 = 86_400;
const LOOK_AHEAD_SECS: i64 = 30 * 86_400;
const ROLLOVER_LEAD_SECS: i64 = 120;

#[derive(Clone, Debug, PartialEq, Eq)]
pub struct ResetAlert {
    pub provider: Provider,
    pub account: AccountId,
    pub window: WindowKind,
    pub resets_at: Timestamp,
    pub evidence: ResetEvidence,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum ResetEvidence {
    /// The scheduled time elapsed. Refresh the harness observation to check quota.
    ScheduledTimeOnly,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum NotifyError {
    PermissionDenied,
    Unavailable,
    DeliveryFailed,
}

pub trait ResetNotifier {
    fn notify(&mut self, alert: &ResetAlert) -> Result<(), NotifyError>;
}

#[derive(Default)]
pub struct DesktopNotifier;

impl ResetNotifier for DesktopNotifier {
    fn notify(&mut self, alert: &ResetAlert) -> Result<(), NotifyError> {
        let label: String = window_label(&alert.window)
            .chars()
            .filter(|c| !c.is_control())
            .take(128)
            .collect();
        let body = format!(
            "{} · {} reached its reported reset time. Refresh usage to check quota.",
            alert.provider.as_str(),
            label
                .replace('&', "&amp;")
                .replace('<', "&lt;")
                .replace('>', "&gt;")
        );
        let output = Command::new("notify-send")
            .args([
                "--app-name=Switcher",
                "--",
                "Usage window reset time",
                &body,
            ])
            .stdin(Stdio::null())
            .output()
            .map_err(|error| match error.kind() {
                io::ErrorKind::NotFound => NotifyError::Unavailable,
                io::ErrorKind::PermissionDenied => NotifyError::PermissionDenied,
                _ => NotifyError::DeliveryFailed,
            })?;
        if output.status.success() {
            return Ok(());
        }
        let error = String::from_utf8_lossy(&output.stderr).to_ascii_lowercase();
        Err(
            if error.contains("accessdenied") || error.contains("permission denied") {
                NotifyError::PermissionDenied
            } else {
                NotifyError::DeliveryFailed
            },
        )
    }
}

fn window_label(window: &WindowKind) -> &str {
    match window {
        WindowKind::Session => "Session",
        WindowKind::Weekly => "Weekly",
        WindowKind::Monthly => "Monthly",
        WindowKind::Fable => "Fable",
        WindowKind::ModelSpecific(label) => label,
    }
}

#[derive(Clone, Debug, Deserialize, Eq, Ord, PartialEq, PartialOrd, Serialize)]
struct Entry {
    at: i64,
    provider: String,
    account: String,
    window: String,
}

impl Entry {
    fn from_parts(
        provider: Provider,
        account: &AccountId,
        kind: &WindowKind,
        at: Timestamp,
    ) -> Self {
        Self {
            at: at.0,
            provider: provider.as_str().to_owned(),
            account: account.as_str().to_owned(),
            window: match kind {
                WindowKind::ModelSpecific(model) => format!("model:{model}"),
                other => window_label(other).to_owned(),
            },
        }
    }

    fn alert(&self) -> StateResult<ResetAlert> {
        let window = match self.window.as_str() {
            "Session" => WindowKind::Session,
            "Weekly" => WindowKind::Weekly,
            "Monthly" => WindowKind::Monthly,
            "Fable" => WindowKind::Fable,
            model => WindowKind::ModelSpecific(
                model
                    .strip_prefix("model:")
                    .ok_or(StateError::Invalid("invalid reset alert window"))?
                    .to_owned(),
            ),
        };
        Ok(ResetAlert {
            provider: self.provider.parse()?,
            account: AccountId::new(&self.account)?,
            window,
            resets_at: Timestamp(self.at),
            evidence: ResetEvidence::ScheduledTimeOnly,
        })
    }
}

#[derive(Default, Deserialize, Serialize)]
struct Ledger {
    pending: Vec<Entry>,
    delivered: Vec<Entry>,
    #[serde(default)]
    observed: Vec<Observed>,
}

#[derive(Deserialize, Serialize)]
struct Observed {
    provider: String,
    account: String,
    at: i64,
}

pub struct ResetAlertEngine<C> {
    clock: C,
    enabled: bool,
    ledger: Ledger,
}

impl<C: Clock> ResetAlertEngine<C> {
    pub fn new(clock: C, enabled: bool) -> Self {
        Self {
            clock,
            enabled,
            ledger: Ledger::default(),
        }
    }

    pub fn set_enabled(&mut self, enabled: bool) {
        self.enabled = enabled;
        if !enabled {
            self.ledger.pending.clear();
            self.ledger.observed.clear();
        }
    }

    pub fn restore(clock: C, enabled: bool, state: &StateStore) -> StateResult<Self> {
        let mut engine = Self::new(clock, enabled);
        if let Some(raw) = state.get_settings()?.remove(ALERT_KEY) {
            engine.ledger = serde_json::from_str(&raw)
                .map_err(|_| StateError::Invalid("invalid reset alert ledger"))?;
            for entry in engine.ledger.pending.iter().chain(&engine.ledger.delivered) {
                entry.alert()?;
            }
            engine.ledger.pending.sort_unstable();
            engine.ledger.pending.dedup();
            engine.ledger.delivered.sort_unstable();
            engine.ledger.delivered.dedup();
        }
        engine.set_enabled(enabled);
        engine.prune();
        Ok(engine)
    }

    pub fn save(&self, state: &mut StateStore) -> StateResult<()> {
        state.set_setting(
            ALERT_KEY,
            serde_json::to_string(&self.ledger)
                .map_err(|_| StateError::Invalid("could not save reset alert ledger"))?,
        )
    }

    /// Reconcile an account's latest window list. A missing or stale observation
    /// leaves an already scheduled alert intact.
    pub fn observe(
        &mut self,
        provider: Provider,
        account: &AccountId,
        observation: &Observation<Vec<UsageWindow>>,
    ) {
        self.prune();
        let Observation::Current {
            value: windows,
            observed_at,
        } = observation
        else {
            return;
        };
        if !self.enabled {
            return;
        }
        if let Some(previous) =
            self.ledger.observed.iter_mut().find(|entry| {
                entry.provider == provider.as_str() && entry.account == account.as_str()
            })
        {
            if observed_at.0 < previous.at {
                return;
            }
            previous.at = observed_at.0;
        } else {
            self.ledger.observed.push(Observed {
                provider: provider.as_str().to_owned(),
                account: account.as_str().to_owned(),
                at: observed_at.0,
            });
        }
        let now = self.clock.now();
        let current: Vec<_> = windows
            .iter()
            .map(|w| Entry::from_parts(provider, account, &w.kind, w.resets_at.unwrap_or(now)))
            .collect();
        self.ledger.pending.retain(|entry| {
            if entry.provider != provider.as_str() || entry.account != account.as_str() {
                return true;
            }
            current.iter().any(|next| {
                next == entry
                    || (next.window == entry.window
                        && next.at > entry.at
                        && observed_at.0 >= entry.at.saturating_sub(ROLLOVER_LEAD_SECS))
            })
        });
        for window in windows {
            if let Some(at) = window.resets_at.filter(|at| {
                let lead = at.0.saturating_sub(observed_at.0);
                lead >= 0
                    && at.0.saturating_sub(now.0) <= LOOK_AHEAD_SECS
                    && now.0.saturating_sub(at.0) < CATCH_UP_SECS
            }) {
                let entry = Entry::from_parts(provider, account, &window.kind, at);
                if !self.ledger.delivered.contains(&entry) && !self.ledger.pending.contains(&entry)
                {
                    self.ledger.pending.push(entry);
                }
            }
        }
        self.ledger.pending.sort_unstable();
    }

    pub fn remove_account(&mut self, provider: Provider, account: &AccountId) {
        self.ledger.observed.retain(|entry| {
            entry.provider != provider.as_str() || entry.account != account.as_str()
        });
        self.ledger.pending.retain(|entry| {
            entry.provider != provider.as_str() || entry.account != account.as_str()
        });
    }

    fn prune(&mut self) {
        let cutoff = self.clock.now().0.saturating_sub(CATCH_UP_SECS);
        self.ledger.pending.retain(|entry| entry.at > cutoff);
        self.ledger.delivered.retain(|entry| entry.at > cutoff);
    }

    pub fn next_due_at(&self) -> Option<Timestamp> {
        self.ledger.pending.first().map(|entry| Timestamp(entry.at))
    }

    /// Successful deliveries are acknowledged. Failed deliveries remain eligible
    /// for retry during the catch-up interval.
    pub fn dispatch(
        &mut self,
        notifier: &mut impl ResetNotifier,
    ) -> Vec<(ResetAlert, Result<(), NotifyError>)> {
        self.prune();
        let now = self.clock.now().0;
        let mut delivered = Vec::new();
        self.ledger.pending.retain(|entry| {
            if entry.at > now {
                return true;
            }
            if self.ledger.delivered.contains(entry) {
                return false;
            }
            let Ok(alert) = entry.alert() else {
                return false;
            };
            let result = notifier.notify(&alert);
            delivered.push((alert, result));
            if result.is_ok() {
                self.ledger.delivered.push(entry.clone());
            }
            result.is_err()
        });
        delivered
    }
}
