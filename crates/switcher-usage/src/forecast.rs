use crate::archive::val;
use crate::logs::digest;
use crate::{Archive, Error, Result};
use std::collections::{BTreeMap, BTreeSet};
use switcher_domain::{AccountId, Percent, Provider, Timestamp, UsageWindow, WindowKind};

#[derive(Clone, Debug, PartialEq, Eq)]
pub struct QuotaKey {
    pub provider: Provider,
    pub account: AccountId,
    pub window: WindowKind,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum ForecastDays {
    One,
    Seven,
    Thirty,
}

impl ForecastDays {
    fn seconds(self) -> i64 {
        86_400
            * match self {
                Self::One => 1,
                Self::Seven => 7,
                Self::Thirty => 30,
            }
    }
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum BurnWindow {
    Hours1,
    Hours3,
    Hours6,
    Hours24,
}

impl BurnWindow {
    fn hours(self) -> i64 {
        match self {
            Self::Hours1 => 1,
            Self::Hours3 => 3,
            Self::Hours6 => 6,
            Self::Hours24 => 24,
        }
    }
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Depletion {
    Unknown,
    At(Timestamp),
    BeyondHorizon,
}

#[derive(Clone, Debug, PartialEq)]
pub struct PoolForecast {
    pub provider: Provider,
    pub window: WindowKind,
    pub accounts: usize,
    /// Sum of percentage points, available when every account has an observation.
    pub remaining: Option<u64>,
    pub observed_remaining: u64,
    pub observed_accounts: usize,
    pub burn_per_hour: Option<f64>,
    pub depletion: Depletion,
    pub next_reported_reset: Option<Timestamp>,
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub enum QuotaEventKind {
    Switch { to: AccountId },
    Limit { window: WindowKind },
    Reset { window: WindowKind },
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub struct QuotaEvent {
    pub at: Timestamp,
    pub provider: Provider,
    pub account: AccountId,
    pub kind: QuotaEventKind,
}

#[derive(Clone, Debug, PartialEq)]
pub struct Forecast {
    pub since: Timestamp,
    pub through: Timestamp,
    pub horizon: Timestamp,
    pub burn_window: BurnWindow,
    pub pools: Vec<PoolForecast>,
    pub events: Vec<QuotaEvent>,
    pub history: Vec<QuotaHistory>,
}

#[derive(Clone, Debug, PartialEq)]
pub struct QuotaHistory {
    pub key: QuotaKey,
    pub samples: Vec<QuotaSample>,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct QuotaSample {
    pub observed_at: Timestamp,
    pub used_percent: Option<Percent>,
    pub resets_at: Option<Timestamp>,
}

fn window_id(kind: &WindowKind) -> String {
    match kind {
        WindowKind::Session => "session".to_owned(),
        WindowKind::Weekly => "weekly".to_owned(),
        WindowKind::Monthly => "monthly".to_owned(),
        WindowKind::Fable => "fable".to_owned(),
        WindowKind::ModelSpecific(model) => format!("model:{model}"),
    }
}

fn window_from_id(id: &str) -> Result<WindowKind> {
    Ok(match id {
        "session" => WindowKind::Session,
        "weekly" => WindowKind::Weekly,
        "monthly" => WindowKind::Monthly,
        "fable" => WindowKind::Fable,
        _ => WindowKind::ModelSpecific(
            id.strip_prefix("model:")
                .ok_or(Error::Invalid("unknown quota window"))?
                .to_owned(),
        ),
    })
}

impl Archive {
    /// Records a harness observation. Supply None to record missing data explicitly.
    pub fn record_quota(
        &mut self,
        key: &QuotaKey,
        at: Timestamp,
        window: Option<&UsageWindow>,
    ) -> Result<()> {
        if window.is_some_and(|w| w.kind != key.window) {
            return Err(Error::Invalid("quota window does not match key"));
        }
        self.0.execute(
            "INSERT INTO quota_samples VALUES(?,?,?,?,?,?)
             ON CONFLICT(provider,window,account,observed_at) DO UPDATE SET
             used=excluded.used,resets_at=excluded.resets_at",
            &[
                val(key.provider.as_str()),
                val(window_id(&key.window)),
                val(key.account.as_str()),
                val(at.0),
                window.and_then(|w| val(w.used_percent.get())),
                window.and_then(|w| w.resets_at).and_then(|t| val(t.0)),
            ],
        )?;
        Ok(())
    }

    pub fn record_event(&mut self, event: &QuotaEvent) -> Result<()> {
        let (kind, target, window) = match &event.kind {
            QuotaEventKind::Switch { to } => ("switch", Some(to.as_str()), None),
            QuotaEventKind::Limit { window } => ("limit", None, Some(window_id(window))),
            QuotaEventKind::Reset { window } => ("reset", None, Some(window_id(window))),
        };
        let key = digest(&[
            &event.at.0.to_be_bytes(),
            event.provider.as_str().as_bytes(),
            event.account.as_str().as_bytes(),
            kind.as_bytes(),
            target.unwrap_or("").as_bytes(),
            window.as_deref().unwrap_or("").as_bytes(),
        ]);
        self.0.execute(
            "INSERT INTO quota_events VALUES(?,?,?,?,?,?,?) ON CONFLICT(event_key) DO NOTHING",
            &[
                val(key),
                val(event.at.0),
                val(event.provider.as_str()),
                val(event.account.as_str()),
                val(kind),
                target.map(str::to_owned),
                window,
            ],
        )?;
        Ok(())
    }

    pub fn events(&self, since: Timestamp, until: Timestamp) -> Result<Vec<QuotaEvent>> {
        self.0
            .query(
                "SELECT occurred_at,provider,account,kind,target,window FROM quota_events
             WHERE occurred_at BETWEEN ? AND ? ORDER BY occurred_at,event_key",
                &[val(since.0), val(until.0)],
            )?
            .into_iter()
            .map(|row| {
                let kind = match row.required(3)? {
                    "switch" => QuotaEventKind::Switch {
                        to: AccountId::new(row.required(4)?)?,
                    },
                    "limit" => QuotaEventKind::Limit {
                        window: window_from_id(row.required(5)?)?,
                    },
                    "reset" => QuotaEventKind::Reset {
                        window: window_from_id(row.required(5)?)?,
                    },
                    _ => return Err(Error::Invalid("unknown quota event")),
                };
                Ok(QuotaEvent {
                    at: Timestamp(row.number(0)?),
                    provider: row.required(1)?.parse()?,
                    account: AccountId::new(row.required(2)?)?,
                    kind,
                })
            })
            .collect()
    }

    /// The caller supplies the currently eligible accounts and expected windows.
    /// Projection holds the observed rate constant and assumes no future replenishment.
    pub fn forecast(
        &self,
        now: Timestamp,
        days: ForecastDays,
        burn: BurnWindow,
        members: &[QuotaKey],
    ) -> Result<Forecast> {
        self.0
            .snapshot(|| self.forecast_in_snapshot(now, days, burn, members))
    }

    fn forecast_in_snapshot(
        &self,
        now: Timestamp,
        days: ForecastDays,
        burn: BurnWindow,
        members: &[QuotaKey],
    ) -> Result<Forecast> {
        let since = Timestamp(now.0.saturating_sub(days.seconds()));
        let horizon = Timestamp(now.0.saturating_add(days.seconds()));
        let burn_start = now.0.saturating_sub(burn.hours() * 3600);
        let mut pools = BTreeMap::<_, PoolForecast>::new();
        let mut seen = BTreeSet::new();
        let mut history = Vec::new();
        for member in members {
            let window = window_id(&member.window);
            let group = (member.provider.as_str(), window.clone());
            if !seen.insert((group.clone(), member.account.as_str())) {
                continue;
            }
            let pool = pools.entry(group).or_insert_with(|| PoolForecast {
                provider: member.provider,
                window: member.window.clone(),
                accounts: 0,
                remaining: Some(0),
                observed_remaining: 0,
                observed_accounts: 0,
                burn_per_hour: Some(0.0),
                depletion: Depletion::Unknown,
                next_reported_reset: None,
            });
            let samples: Vec<QuotaSample> = self.0.query(
                "SELECT observed_at,used,resets_at FROM quota_samples WHERE provider=?1 AND window=?2
                 AND account=?3 AND observed_at <= ?5 AND (observed_at > ?4 OR observed_at = (
                   SELECT max(observed_at) FROM quota_samples WHERE provider=?1 AND window=?2
                   AND account=?3 AND observed_at <= ?4
                 )) ORDER BY observed_at",
                &[val(member.provider.as_str()), val(window), val(member.account.as_str()), val(since.0), val(now.0)],
            )?.into_iter().map(|row| {
                Ok(QuotaSample {
                    observed_at: Timestamp(row.number(0)?),
                    used_percent: row.optional(1, |r, i| Ok(Percent::new(r.number(i)?)?))?,
                    resets_at: row.optional(2, |r, i| r.number(i).map(Timestamp))?,
                })
            }).collect::<Result<_>>()?;
            pool.accounts += 1;
            let sample = samples
                .last()
                .filter(|s| s.resets_at.is_none_or(|t| t > now));
            if let Some(used) = sample.and_then(|s| s.used_percent) {
                pool.observed_accounts += 1;
                pool.observed_remaining += u64::from(100 - used.get());
            }
            if let Some(reset) = sample.and_then(|s| s.resets_at) {
                pool.next_reported_reset =
                    Some(pool.next_reported_reset.map_or(reset, |t| t.min(reset)));
            }
            let baseline = samples.partition_point(|sample| sample.observed_at.0 <= burn_start);
            pool.burn_per_hour = pool
                .burn_per_hour
                .zip(burn_rate(
                    &samples[baseline.saturating_sub(1)..],
                    burn_start,
                    burn.hours(),
                ))
                .map(|(pool, account)| pool + account);
            history.push(QuotaHistory {
                key: member.clone(),
                samples: samples
                    .into_iter()
                    .filter(|sample| sample.observed_at >= since)
                    .collect(),
            });
        }
        for pool in pools.values_mut() {
            pool.remaining =
                (pool.accounts == pool.observed_accounts).then_some(pool.observed_remaining);
            if let Some((remaining, rate)) =
                pool.remaining.zip(pool.burn_per_hour.filter(|r| *r > 0.0))
            {
                let seconds = (remaining as f64 / rate * 3600.0).ceil();
                pool.depletion = if seconds > days.seconds() as f64 {
                    Depletion::BeyondHorizon
                } else {
                    Depletion::At(Timestamp(now.0.saturating_add(seconds as i64)))
                };
            }
        }
        Ok(Forecast {
            since,
            through: now,
            horizon,
            burn_window: burn,
            pools: pools.into_values().collect(),
            events: self.events(since, now)?,
            history,
        })
    }
}

fn burn_rate(samples: &[QuotaSample], start: i64, hours: i64) -> Option<f64> {
    if samples.len() < 2 || samples.first()?.observed_at.0 > start {
        return None;
    }
    let mut consumed = 0.0;
    for pair in samples.windows(2) {
        let (before, after) = (&pair[0], &pair[1]);
        let (a, b) = (before.used_percent?.get(), after.used_percent?.get());
        // A reset crossing can hide consumption on both sides of the reset.
        if before.resets_at.is_some_and(|t| t <= after.observed_at) || b < a {
            return None;
        }
        let end = after.observed_at.0;
        let begin = before.observed_at.0;
        // Interpolate the first interval if it straddles the requested start.
        let share = end.saturating_sub(begin.max(start)) as f64 / end.saturating_sub(begin) as f64;
        consumed += f64::from(b - a) * share;
    }
    Some(consumed / hours as f64)
}
