use crate::{Archive, Cost, Error, MicroUsd, PricingTable, Result, Tokens};
use std::cmp::Reverse;
use std::collections::{BTreeMap, BTreeSet};
use std::fmt;
use switcher_domain::{Provider, Timestamp};

const DAY: i64 = 86_400;

#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub enum Calendar {
    #[default]
    Utc,
    SystemLocal,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Range {
    Today,
    Days7,
    Days30,
    Days90,
    Days365,
    All,
}

impl Range {
    fn days(self) -> Option<i64> {
        match self {
            Self::Today => Some(1),
            Self::Days7 => Some(7),
            Self::Days30 => Some(30),
            Self::Days90 => Some(90),
            Self::Days365 => Some(365),
            Self::All => None,
        }
    }
}

/// A civil date, stored as its Gregorian day index relative to 1970-01-01.
#[derive(Clone, Copy, Debug, PartialEq, Eq, PartialOrd, Ord)]
pub struct Day(i64);

impl Day {
    pub fn from_ymd(year: i32, month: i32, day: i32) -> Option<Self> {
        civil_day(year, month, day).map(Self)
    }

    pub fn ymd(self) -> (i32, u8, u8) {
        let tm = broken_down(self.0 * DAY, Calendar::Utc).expect("a supported civil date");
        (tm.tm_year + 1900, (tm.tm_mon + 1) as u8, tm.tm_mday as u8)
    }

    fn weekday(self) -> usize {
        (self.0 + 3).rem_euclid(7) as usize
    }
}

impl fmt::Display for Day {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        let (year, month, day) = self.ymd();
        write!(f, "{year:04}-{month:02}-{day:02}")
    }
}

pub(crate) fn civil_day(year: i32, month: i32, day: i32) -> Option<i64> {
    let month_days = match month {
        2 if year % 4 == 0 && (year % 100 != 0 || year % 400 == 0) => 29,
        2 => 28,
        4 | 6 | 9 | 11 => 30,
        1..=12 => 31,
        _ => return None,
    };
    if !(0..=9999).contains(&year) || !(1..=month_days).contains(&day) {
        return None;
    }
    // SAFETY: libc::tm is a C struct of integers and a nullable pointer.
    let mut tm: libc::tm = unsafe { std::mem::zeroed() };
    tm.tm_year = year - 1900;
    tm.tm_mon = month - 1;
    tm.tm_mday = day;
    // SAFETY: tm is initialized and exclusively borrowed.
    let seconds = unsafe { libc::timegm(&mut tm) };
    (tm.tm_year == year - 1900 && tm.tm_mon == month - 1 && tm.tm_mday == day)
        .then_some((seconds as i64).div_euclid(DAY))
}

fn broken_down(second: i64, calendar: Calendar) -> Option<libc::tm> {
    #[allow(clippy::useless_conversion)]
    let time = libc::time_t::try_from(second).ok()?;
    let mut tm = std::mem::MaybeUninit::uninit();
    // SAFETY: time is initialized and libc writes to the provided storage on success.
    unsafe {
        let result = match calendar {
            Calendar::Utc => libc::gmtime_r(&time, tm.as_mut_ptr()),
            Calendar::SystemLocal => libc::localtime_r(&time, tm.as_mut_ptr()),
        };
        (!result.is_null()).then(|| tm.assume_init())
    }
}

fn local_time(second: i64, calendar: Calendar) -> Option<(Day, u8, Timestamp)> {
    let tm = broken_down(second, calendar)?;
    let day = Day::from_ymd(tm.tm_year.checked_add(1900)?, tm.tm_mon + 1, tm.tm_mday)?;
    let hour_start = second.checked_sub(i64::from(tm.tm_min * 60 + tm.tm_sec))?;
    Some((day, tm.tm_hour as u8, Timestamp(hour_start)))
}

#[derive(Clone, Debug, Default, PartialEq, Eq)]
pub struct UsageTotals {
    pub tokens: Tokens,
    pub records: u64,
    pub reported_records: u64,
    pub estimated_records: u64,
    pub unpriced_records: u64,
    pub known_cost: MicroUsd,
    pub unknown_savings_records: u64,
    pub known_cache_savings: MicroUsd,
}

impl UsageTotals {
    pub fn total_cost(&self) -> Option<MicroUsd> {
        (self.unpriced_records == 0).then_some(self.known_cost)
    }

    pub fn cache_savings(&self) -> Option<MicroUsd> {
        (self.unknown_savings_records == 0).then_some(self.known_cache_savings)
    }

    fn add(&mut self, tokens: Tokens, cost: Cost, savings: Option<MicroUsd>) -> Result<()> {
        self.tokens.merge(tokens)?;
        self.records += 1;
        match cost {
            Cost::Reported(amount) => {
                self.reported_records += 1;
                self.known_cost = self.known_cost.add(amount)?;
            }
            Cost::Estimated(amount) => {
                self.estimated_records += 1;
                self.known_cost = self.known_cost.add(amount)?;
            }
            Cost::Unknown => self.unpriced_records += 1,
        }
        match savings {
            Some(amount) => self.known_cache_savings = self.known_cache_savings.add(amount)?,
            None => self.unknown_savings_records += 1,
        }
        Ok(())
    }
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Period {
    pub from: Day,
    pub through: Day,
    pub totals: UsageTotals,
}

impl Period {
    fn new(from: i64, through: i64) -> Self {
        Self {
            from: Day(from),
            through: Day(through),
            totals: UsageTotals::default(),
        }
    }
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Comparisons {
    pub this_week: Period,
    pub last_week: Period,
    pub this_month: Period,
    pub last_month: Period,
}

#[derive(Clone, Debug, Default, PartialEq, Eq)]
pub struct Streaks {
    pub current_days: u64,
    pub longest_days: u64,
    pub longest_from: Option<Day>,
    pub longest_through: Option<Day>,
}

#[derive(Debug)]
pub struct Insights {
    pub since: Option<Day>,
    pub through: Day,
    pub pricing_source: Option<String>,
    pub totals: UsageTotals,
    pub by_day: BTreeMap<Day, UsageTotals>,
    pub by_day_provider: BTreeMap<(Day, &'static str), UsageTotals>,
    pub by_hour: BTreeMap<Timestamp, UsageTotals>,
    pub by_hour_of_day: [UsageTotals; 24],
    pub by_month: BTreeMap<(i32, u8), UsageTotals>,
    pub by_model: BTreeMap<(&'static str, String), UsageTotals>,
    pub by_provider: BTreeMap<&'static str, UsageTotals>,
    pub by_computer: BTreeMap<String, UsageTotals>,
    /// Monday first, columns are local hours. Cells count processed tokens.
    pub heatmap: [[u128; 24]; 7],
    pub active_days: usize,
    pub sessions: usize,
    pub streaks: Streaks,
    pub busiest_day: Option<Day>,
    pub busiest_hour: Option<Timestamp>,
    pub comparisons: Comparisons,
}

fn comparisons(today: Day) -> Result<Comparisons> {
    let (year, month, day) = today.ymd();
    let month = i32::from(month);
    let this_month = civil_day(year, month, 1).ok_or(Error::Invalid("invalid current month"))?;
    let (prev_year, prev_month) = if month == 1 {
        (year - 1, 12)
    } else {
        (year, month - 1)
    };
    let last_month =
        civil_day(prev_year, prev_month, 1).ok_or(Error::Invalid("invalid previous month"))?;
    let this_week = today.0 - today.weekday() as i64;
    Ok(Comparisons {
        this_week: Period::new(this_week, today.0),
        last_week: Period::new(this_week - 7, today.0 - 7),
        this_month: Period::new(this_month, today.0),
        last_month: Period::new(
            last_month,
            (last_month + i64::from(day) - 1).min(this_month - 1),
        ),
    })
}

impl Archive {
    pub fn insights(
        &self,
        range: Range,
        now: Timestamp,
        calendar: Calendar,
        pricing: &PricingTable,
    ) -> Result<Insights> {
        let (today, _, _) =
            local_time(now.0, calendar).ok_or(Error::Invalid("invalid report time"))?;
        let since = range.days().map(|days| Day(today.0 - days + 1));
        let comparisons = comparisons(today)?;
        let first = since.map_or(i64::MIN, |day| {
            (day.0
                .min(comparisons.last_week.from.0)
                .min(comparisons.last_month.from.0)
                - 2)
                * DAY
        });
        let mut report = Insights {
            since,
            through: today,
            pricing_source: pricing.source.clone(),
            totals: UsageTotals::default(),
            by_day: BTreeMap::new(),
            by_day_provider: BTreeMap::new(),
            by_hour: BTreeMap::new(),
            by_hour_of_day: Default::default(),
            by_month: BTreeMap::new(),
            by_model: BTreeMap::new(),
            by_provider: BTreeMap::new(),
            by_computer: BTreeMap::new(),
            heatmap: [[0; 24]; 7],
            active_days: 0,
            sessions: 0,
            streaks: Streaks::default(),
            busiest_day: None,
            busiest_hour: None,
            comparisons,
        };
        let mut sessions = BTreeSet::new();
        self.visit_records(first, now.0, |row| {
            let Some((day, hour, hour_start)) = local_time(row.number(3)?, calendar) else {
                return Ok(());
            };
            let provider: Provider = row.required(1)?.parse()?;
            let model = row.required(4)?;
            let tokens = Tokens {
                input: row.number(5)?,
                cache_read: row.number(6)?,
                cache_write: row.number(7)?,
                output: row.number(8)?,
                reasoning: row.number(9)?,
            };
            let reported = row.optional(10, |r, i| r.number(i).map(MicroUsd))?;
            let (cost, savings) = pricing.price(provider, model, tokens, reported);
            for period in [
                &mut report.comparisons.this_week,
                &mut report.comparisons.last_week,
                &mut report.comparisons.this_month,
                &mut report.comparisons.last_month,
            ] {
                if (period.from..=period.through).contains(&day) {
                    period.totals.add(tokens, cost, savings)?;
                }
            }
            if since.is_some_and(|start| day < start) || day > today {
                return Ok(());
            }
            let (year, month, _) = day.ymd();
            let provider = provider.as_str();
            let computer = row.required(0)?;
            if let Some(session) = row.text(2) {
                sessions.insert((provider, session.to_owned()));
            }
            for totals in [
                &mut report.totals,
                report.by_day.entry(day).or_default(),
                report.by_day_provider.entry((day, provider)).or_default(),
                report.by_hour.entry(hour_start).or_default(),
                &mut report.by_hour_of_day[usize::from(hour)],
                report.by_month.entry((year, month)).or_default(),
                report
                    .by_model
                    .entry((provider, model.to_owned()))
                    .or_default(),
                report.by_provider.entry(provider).or_default(),
                report.by_computer.entry(computer.to_owned()).or_default(),
            ] {
                totals.add(tokens, cost, savings)?;
            }
            report.heatmap[day.weekday()][usize::from(hour)] += tokens.processed();
            Ok(())
        })?;
        report.sessions = sessions.len();
        report.since = report
            .since
            .or_else(|| report.by_day.keys().next().copied());
        report.busiest_day = peak(&report.by_day);
        report.busiest_hour = peak(&report.by_hour);
        let mut previous = None;
        let mut run = 0;
        for (&day, totals) in &report.by_day {
            if totals.tokens.processed() == 0 {
                continue;
            }
            report.active_days += 1;
            run = if previous == Some(Day(day.0 - 1)) {
                run + 1
            } else {
                1
            };
            if run > report.streaks.longest_days {
                report.streaks.longest_days = run;
                report.streaks.longest_from = Some(Day(day.0 - run as i64 + 1));
                report.streaks.longest_through = Some(day);
            }
            previous = Some(day);
        }
        if previous.is_some_and(|day| day.0 >= today.0 - 1) {
            report.streaks.current_days = run;
        }
        Ok(report)
    }
}

fn peak<K: Copy + Ord>(buckets: &BTreeMap<K, UsageTotals>) -> Option<K> {
    buckets
        .iter()
        .filter(|(_, totals)| totals.tokens.processed() > 0)
        .max_by_key(|(key, totals)| (totals.tokens.processed(), Reverse(**key)))
        .map(|(&key, _)| key)
}
