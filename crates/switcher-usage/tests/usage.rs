use std::fs::{self, OpenOptions};
use std::io::Write;
use std::num::NonZeroUsize;
use std::path::{Path, PathBuf};
use std::sync::atomic::{AtomicUsize, Ordering};
use switcher_domain::{AccountId, Percent, Provider, Timestamp, UsageWindow, WindowKind};
use switcher_usage::*;

struct Temp(PathBuf);

impl Temp {
    fn new() -> Self {
        static NEXT: AtomicUsize = AtomicUsize::new(0);
        loop {
            let path = Path::new("/tmp").join(format!(
                "switcher-usage-{}-{}",
                std::process::id(),
                NEXT.fetch_add(1, Ordering::Relaxed)
            ));
            match fs::create_dir(&path) {
                Ok(()) => return Self(path),
                Err(error) if error.kind() == std::io::ErrorKind::AlreadyExists => (),
                Err(error) => panic!("create temp directory: {error}"),
            }
        }
    }

    fn path(&self, name: &str) -> PathBuf {
        self.0.join(name)
    }

    fn archive(&self) -> Archive {
        Archive::open(self.path("usage.sqlite")).unwrap()
    }
}

impl Drop for Temp {
    fn drop(&mut self) {
        fs::remove_dir_all(&self.0).unwrap();
    }
}

const CODEX_META: &str = r#"{"type":"session_meta","timestamp":"2026-07-14T05:10:00Z","payload":{"id":"fixture-codex","source":"vscode"}}"#;
const CODEX_MODEL: &str = r#"{"type":"turn_context","timestamp":"2026-07-14T05:10:00Z","payload":{"model":"gpt-fixture","instructions":"PRIVATE_PROMPT_MARKER"}}"#;
const CODEX_TURN: &str = r#"{"type":"event_msg","timestamp":"2026-07-14T05:10:01Z","payload":{"type":"token_count","info":{"total_token_usage":{"total_tokens":130},"last_token_usage":{"input_tokens":100,"cached_input_tokens":40,"output_tokens":30,"reasoning_output_tokens":10}}}}"#;
const CODEX_DUP: &str = r#"{"type":"event_msg","timestamp":"2026-07-14T05:10:02Z","payload":{"type":"token_count","info":{"total_token_usage":{"total_tokens":130},"last_token_usage":{"input_tokens":100,"cached_input_tokens":40,"output_tokens":30,"reasoning_output_tokens":10}}}}"#;
const CODEX_NEXT: &str = r#"{"type":"event_msg","timestamp":"2026-07-14T05:10:03Z","payload":{"type":"token_count","info":{"total_token_usage":{"total_tokens":185},"last_token_usage":{"input_tokens":50,"cached_input_tokens":5,"output_tokens":5}}}}"#;
const CLAUDE_TURN: &str = r#"{"type":"assistant","timestamp":"2026-07-15T07:11:12.123-04:00","sessionId":"fixture-claude","requestId":"req","costUSD":0.000123,"message":{"id":"m1","model":"claude-fixture","content":[{"text":"PRIVATE_RESPONSE_MARKER"}],"usage":{"input_tokens":10,"cache_read_input_tokens":30,"cache_creation_input_tokens":20,"output_tokens":5}}}"#;
const CLAUDE_DUP: &str = r#"{"type":"assistant","timestamp":"2026-07-15T11:11:13Z","sessionId":"fixture-claude","requestId":"req","costUSD":0.000123,"message":{"id":"m1","model":"claude-fixture","content":[{"text":"OTHER_PRIVATE_RESPONSE_MARKER"}],"usage":{"input_tokens":10,"cache_read_input_tokens":30,"cache_creation_input_tokens":20,"output_tokens":5}}}"#;
const GROK_TURN: &str = r#"{"timestamp":1784115000.25,"params":{"sessionId":"fixture-grok","update":{"sessionUpdate":"turn_completed","prompt_id":"turn-1","usage":{"costUsdTicks":1000000,"modelUsage":{"grok-a":{"inputTokens":60,"cachedReadTokens":10,"outputTokens":10,"costUsdTicks":300000},"grok-b":{"inputTokens":12,"outputTokens":8},"grok-c":{"inputTokens":35,"cacheCreationTokens":10,"outputTokens":5}}}}}}"#;
const JULY_16: Timestamp = Timestamp(1_784_203_200); // July 16, 2026 12:00 UTC

fn write_lines(path: &Path, lines: &[&str]) {
    fs::write(path, format!("{}\n", lines.join("\n"))).unwrap();
}

fn append(path: &Path, contents: &str) {
    OpenOptions::new()
        .append(true)
        .open(path)
        .unwrap()
        .write_all(contents.as_bytes())
        .unwrap();
}

fn all(archive: &Archive, table: &PricingTable) -> Insights {
    archive
        .insights(Range::All, JULY_16, Calendar::Utc, table)
        .unwrap()
}

#[test]
fn codex_resumes_committed_batches_and_keeps_archived_totals_after_rotation_and_deletion() {
    let temp = Temp::new();
    let live = temp.path("rollout.jsonl");
    let rotated = temp.path("rotated.jsonl");
    let copy = temp.path("copy.jsonl");
    write_lines(
        &live,
        &[CODEX_META, CODEX_MODEL, CODEX_TURN, CODEX_DUP, CODEX_NEXT],
    );
    {
        let mut archive = temp.archive();
        let step = archive
            .import_step(
                "local",
                Provider::Codex,
                &live,
                NonZeroUsize::new(3).unwrap(),
            )
            .unwrap();
        assert_eq!(
            step,
            ImportProgress {
                scanned_lines: 3,
                added_records: 1,
                caught_up: false
            }
        );
        assert_eq!(
            all(&archive, &PricingTable::default())
                .totals
                .tokens
                .processed(),
            130
        );
    }
    fs::rename(&live, &rotated).unwrap();
    fs::copy(&rotated, &copy).unwrap();
    let mut archive = temp.archive();
    let step = archive
        .import_file("local", Provider::Codex, &rotated)
        .unwrap();
    assert_eq!(
        step,
        ImportProgress {
            scanned_lines: 2,
            added_records: 1,
            caught_up: true
        }
    );
    assert_eq!(
        archive
            .import_file("local", Provider::Codex, &copy)
            .unwrap()
            .added_records,
        0
    );
    assert_eq!(
        archive
            .import_file("local", Provider::Codex, &rotated)
            .unwrap()
            .scanned_lines,
        0
    );

    // Copy/truncate rotation can rewrite an existing inode. An old checkpoint
    // must not skip the new prefix, even when the replacement file is larger.
    let replacement_meta = CODEX_META.replace("fixture-codex", "new-session");
    write_lines(
        &rotated,
        &[
            &replacement_meta,
            CODEX_MODEL,
            CODEX_TURN,
            CODEX_DUP,
            CODEX_NEXT,
            CODEX_DUP,
            CODEX_DUP,
            CODEX_DUP,
            CODEX_DUP,
        ],
    );
    assert_eq!(
        archive
            .import_file("local", Provider::Codex, &rotated)
            .unwrap()
            .added_records,
        2
    );

    fs::remove_file(rotated).unwrap();
    fs::remove_file(copy).unwrap();
    drop(archive);
    let archived = all(&temp.archive(), &PricingTable::default());
    assert_eq!(archived.totals.records, 4);
    assert_eq!(
        archived.totals.tokens,
        Tokens {
            input: 210,
            cache_read: 90,
            cache_write: 0,
            output: 70,
            reasoning: 20,
        }
    );
    assert_eq!(archived.sessions, 2);
    for entry in fs::read_dir(&temp.0).unwrap() {
        let bytes = fs::read(entry.unwrap().path()).unwrap();
        let text = String::from_utf8_lossy(&bytes);
        assert!(!text.contains("PRIVATE_PROMPT_MARKER"));
        assert!(!text.contains("fixture-codex"));
    }
}

#[test]
fn only_complete_append_records_are_processed_and_unchanged_files_are_skipped() {
    let temp = Temp::new();
    let path = temp.path("assistant.jsonl");
    let (first, last) = CLAUDE_TURN.split_at(CLAUDE_TURN.len() / 2);
    fs::write(&path, first).unwrap();
    let mut archive = temp.archive();
    assert_eq!(
        archive
            .import_file("local", Provider::Claude, &path)
            .unwrap()
            .scanned_lines,
        0
    );
    assert_eq!(
        archive
            .import_file("local", Provider::Claude, &path)
            .unwrap()
            .scanned_lines,
        0
    );
    append(&path, &format!("{last}\n{CLAUDE_DUP}\n"));
    let scan = archive
        .import_file("local", Provider::Claude, &path)
        .unwrap();
    assert_eq!((scan.scanned_lines, scan.added_records), (2, 1));
    assert_eq!(
        archive
            .import_file("local", Provider::Claude, &path)
            .unwrap()
            .scanned_lines,
        0
    );

    // An oversized or malformed line is skipped without losing the next good line.
    let second = CLAUDE_TURN.replace("m1", "m2");
    append(
        &path,
        &format!("{}\n{{malformed\n{second}\n", "x".repeat(8 * 1024 * 1024)),
    );
    let scan = archive
        .import_file("local", Provider::Claude, &path)
        .unwrap();
    assert_eq!((scan.scanned_lines, scan.added_records), (3, 1));
    fs::remove_file(path).unwrap();
    drop(archive);
    assert_eq!(
        all(&temp.archive(), &PricingTable::default())
            .totals
            .total_cost(),
        Some(MicroUsd(246))
    );
    let bytes = fs::read(temp.path("usage.sqlite")).unwrap();
    assert!(!String::from_utf8_lossy(&bytes).contains("PRIVATE_RESPONSE_MARKER"));
}

#[test]
fn three_harness_formats_and_independent_price_and_token_totals() {
    let temp = Temp::new();
    let codex = temp.path("codex.jsonl");
    let claude = temp.path("claude.jsonl");
    let grok_dir = temp.path("grok");
    fs::create_dir(&grok_dir).unwrap();
    write_lines(&codex, &[CODEX_META, CODEX_MODEL, CODEX_TURN]);
    write_lines(&claude, &[CLAUDE_TURN, CLAUDE_DUP]);
    write_lines(&grok_dir.join("updates.jsonl"), &[GROK_TURN, GROK_TURN]);
    write_lines(
        &grok_dir.join("unrelated.jsonl"),
        &[&GROK_TURN.replace("turn-1", "turn-2")],
    );
    let mut archive = temp.archive();
    assert_eq!(
        archive
            .import_file("desk", Provider::Codex, &codex)
            .unwrap()
            .added_records,
        1
    );
    assert_eq!(
        archive
            .import_file("laptop", Provider::Claude, &claude)
            .unwrap()
            .added_records,
        1
    );
    let source = LogSource {
        provider: Provider::Grok,
        directory: grok_dir,
    };
    assert_eq!(
        archive
            .import_source("laptop", &source)
            .unwrap()
            .added_records,
        3
    );
    assert_eq!(
        archive
            .import_source("laptop", &source)
            .unwrap()
            .scanned_lines,
        0
    );

    let unknown = all(&archive, &PricingTable::default());
    assert_eq!(unknown.totals.total_cost(), None);
    assert_eq!(unknown.totals.known_cost, MicroUsd(223));
    assert_eq!(unknown.totals.unpriced_records, 1);
    assert_eq!(unknown.totals.cache_savings(), None);
    assert_eq!(
        unknown.by_model[&("grok", "grok-a".to_owned())].total_cost(),
        Some(MicroUsd(30))
    );
    assert_eq!(
        unknown.by_model[&("grok", "grok-b".to_owned())].total_cost(),
        Some(MicroUsd(23))
    );
    assert_eq!(
        unknown.by_model[&("grok", "grok-c".to_owned())].total_cost(),
        Some(MicroUsd(47))
    );

    let snapshot = br#"{
        "openai/gpt-fixture":{"input_cost_per_token":0.000002,"output_cost_per_token":0.000005,"cache_read_input_token_cost":0.0000005},
        "claude-fixture":{"input_cost_per_token":0.000003,"output_cost_per_token":0.000015,"cache_read_input_token_cost":0.0000003},
        "grok-a":{"input_cost_per_token":0.000001,"output_cost_per_token":0.000002,"cache_read_input_token_cost":0.0000002}
    }"#;
    let table = PricingTable::from_litellm(&snapshot[..], "test snapshot").unwrap();
    let report = all(&archive, &table);
    // Codex: 60*2 + 40*.5 + 30*5 = 290 µUSD. Claude and Grok report 123 and 100.
    assert_eq!(report.totals.total_cost(), Some(MicroUsd(513)));
    assert_eq!(report.totals.tokens.processed(), 325);
    assert_eq!(report.totals.tokens.reasoning, 10);
    assert_eq!(report.totals.estimated_records, 1);
    assert_eq!(report.totals.reported_records, 4);
    // Cache savings: 40*1.5 + 30*2.7 + 10*.8.
    assert_eq!(report.totals.cache_savings(), Some(MicroUsd(149)));
    assert_eq!(report.by_computer["desk"].tokens.processed(), 130);
    assert_eq!(report.by_computer["laptop"].tokens.processed(), 195);
    assert_eq!(report.by_provider["grok"].tokens.processed(), 130);
    assert_eq!(report.by_month[&(2026, 7)].records, 5);
    assert_eq!(report.sessions, 3);
    assert_eq!(report.pricing_source.as_deref(), Some("test snapshot"));
    assert_eq!(report.busiest_day, Day::from_ymd(2026, 7, 15));
}

#[test]
fn prices_distinguish_partial_rates_reported_zero_and_missing_model() {
    let mut table = PricingTable::default();
    table.insert(
        Provider::Claude,
        "test-model",
        ModelRates {
            input: Some(0.0),
            ..ModelRates::default()
        },
    );
    let t = Tokens {
        input: 100,
        ..Tokens::default()
    };
    assert_eq!(
        table.price(Provider::Claude, "Test-Model[1m]", t, None),
        (Cost::Estimated(MicroUsd(0)), Some(MicroUsd(0)))
    );
    assert_eq!(
        table.price(Provider::Codex, "test-model", t, None).0,
        Cost::Unknown
    );
    assert_eq!(
        table
            .price(
                Provider::Claude,
                "test-model",
                Tokens { output: 1, ..t },
                None
            )
            .0,
        Cost::Unknown
    );
    assert_eq!(
        table
            .price(Provider::Grok, "unpriced", t, Some(MicroUsd(0)))
            .0,
        Cost::Reported(MicroUsd(0))
    );
}

#[test]
fn calendar_ranges_activity_and_matched_period_comparisons() {
    let temp = Temp::new();
    let path = temp.path("days.jsonl");
    let days = [
        "2025-01-01",
        "2025-10-01",
        "2026-02-01",
        "2026-05-01",
        "2026-06-08",
        "2026-06-16",
        "2026-06-17",
        "2026-07-06",
        "2026-07-09",
        "2026-07-14",
        "2026-07-15",
        "2026-07-16",
        "2026-07-17",
    ];
    let lines: Vec<_> = days
        .iter()
        .enumerate()
        .map(|(i, day)| {
            CLAUDE_TURN
                .replace("2026-07-15T07:11:12.123-04:00", &format!("{day}T08:00:00Z"))
                .replace("m1", &format!("message-{i}"))
        })
        .collect();
    write_lines(&path, &lines.iter().map(String::as_str).collect::<Vec<_>>());
    let mut archive = temp.archive();
    archive
        .import_file("desk", Provider::Claude, &path)
        .unwrap();
    for (range, expected) in [
        (Range::Today, 1),
        (Range::Days7, 3),
        (Range::Days30, 6),
        (Range::Days90, 9),
        (Range::Days365, 11),
        (Range::All, 12),
    ] {
        let report = archive
            .insights(range, JULY_16, Calendar::Utc, &PricingTable::default())
            .unwrap();
        assert_eq!(report.totals.records, expected, "{range:?}");
    }
    let report = all(&archive, &PricingTable::default());
    assert_eq!(report.streaks.current_days, 3);
    assert_eq!(report.streaks.longest_days, 3);
    assert_eq!(report.streaks.longest_from, Day::from_ymd(2026, 7, 14));
    assert_eq!(report.by_hour_of_day[8].records, 12);
    assert_eq!(report.heatmap[3][8], 130); // two Thursdays
    assert_eq!(report.comparisons.this_week.totals.records, 3);
    assert_eq!(report.comparisons.last_week.totals.records, 2);
    assert_eq!(report.comparisons.this_month.totals.records, 5);
    assert_eq!(report.comparisons.last_month.totals.records, 2);
}

fn quota(account: &str) -> QuotaKey {
    QuotaKey {
        provider: Provider::Codex,
        account: AccountId::new(account).unwrap(),
        window: WindowKind::Weekly,
    }
}

fn sample(archive: &mut Archive, key: &QuotaKey, at: i64, percent: u8, reset: Option<i64>) {
    archive
        .record_quota(
            key,
            Timestamp(at),
            Some(&UsageWindow {
                kind: key.window.clone(),
                used_percent: Percent::new(percent).unwrap(),
                resets_at: reset.map(Timestamp),
            }),
        )
        .unwrap();
}

#[test]
fn forecast_distinguishes_zero_burn_missing_room_and_projected_depletion() {
    let temp = Temp::new();
    let mut archive = temp.archive();
    let a = quota("one");
    let b = quota("two");
    let now = 1_000_000;
    sample(&mut archive, &a, now - 86_400, 60, Some(now + 20_000));
    sample(&mut archive, &a, now, 60, Some(now + 20_000));
    sample(&mut archive, &b, now - 86_400, 70, None);
    sample(&mut archive, &b, now, 70, None);
    for (days, burn) in [
        (ForecastDays::One, BurnWindow::Hours1),
        (ForecastDays::Seven, BurnWindow::Hours3),
        (ForecastDays::Thirty, BurnWindow::Hours6),
        (ForecastDays::One, BurnWindow::Hours24),
    ] {
        let forecast = archive
            .forecast(Timestamp(now), days, burn, &[a.clone(), b.clone()])
            .unwrap();
        assert_eq!(forecast.pools[0].remaining, Some(70));
        assert_eq!(forecast.pools[0].burn_per_hour, Some(0.0));
        assert_eq!(forecast.pools[0].depletion, Depletion::Unknown);
    }

    sample(&mut archive, &a, now - 3600, 60, Some(now + 20_000));
    sample(&mut archive, &b, now - 3600, 70, None);
    sample(&mut archive, &a, now, 70, Some(now + 20_000));
    let forecast = archive
        .forecast(
            Timestamp(now),
            ForecastDays::One,
            BurnWindow::Hours1,
            &[a.clone(), b.clone(), b.clone()],
        )
        .unwrap();
    let pool = &forecast.pools[0];
    assert_eq!(
        (pool.accounts, pool.remaining, pool.burn_per_hour),
        (2, Some(60), Some(10.0))
    );
    assert_eq!(pool.depletion, Depletion::At(Timestamp(now + 6 * 3600)));
    assert_eq!(pool.next_reported_reset, Some(Timestamp(now + 20_000)));

    let missing = archive
        .forecast(
            Timestamp(now),
            ForecastDays::One,
            BurnWindow::Hours1,
            &[a.clone(), b, quota("missing")],
        )
        .unwrap();
    assert_eq!(missing.pools[0].observed_remaining, 60);
    assert_eq!(missing.pools[0].remaining, None);
    assert_eq!(missing.pools[0].depletion, Depletion::Unknown);

    let passed = archive
        .forecast(
            Timestamp(now + 20_000),
            ForecastDays::One,
            BurnWindow::Hours1,
            &[a],
        )
        .unwrap();
    assert_eq!(passed.pools[0].remaining, None);
    assert_eq!(passed.pools[0].depletion, Depletion::Unknown);
}

#[test]
fn quota_events_are_idempotent_ordered_and_durable() {
    let temp = Temp::new();
    let a = quota("a");
    let b = quota("b");
    let events = [
        QuotaEvent {
            at: Timestamp(10),
            provider: a.provider,
            account: a.account.clone(),
            kind: QuotaEventKind::Limit {
                window: a.window.clone(),
            },
        },
        QuotaEvent {
            at: Timestamp(20),
            provider: a.provider,
            account: a.account.clone(),
            kind: QuotaEventKind::Switch {
                to: b.account.clone(),
            },
        },
        QuotaEvent {
            at: Timestamp(30),
            provider: a.provider,
            account: a.account,
            kind: QuotaEventKind::Reset { window: a.window },
        },
    ];
    let mut archive = temp.archive();
    for event in events.iter().rev().chain(&events) {
        archive.record_event(event).unwrap();
    }
    drop(archive);
    assert_eq!(
        temp.archive().events(Timestamp(0), Timestamp(40)).unwrap(),
        events
    );
    assert_eq!(
        temp.archive().events(Timestamp(11), Timestamp(29)).unwrap(),
        events[1..2]
    );
}

#[test]
fn codex_fork_copy_does_not_count_ancestor_events_and_distinct_equal_deltas_count() {
    let temp = Temp::new();
    let path = temp.path("fork.jsonl");
    let original = temp.path("original.jsonl");
    write_lines(&original, &[CODEX_META, CODEX_MODEL, CODEX_TURN]);
    let fork = CODEX_META.replace(
        "\"id\":\"fixture-codex\",\"source\":\"vscode\"",
        r#""id":"fork","source":{"subagent":{"thread_spawn":{"parent_thread_id":"fixture-codex"}}}"#,
    );
    let replay = CODEX_TURN.replace("05:10:01Z", "05:10:00.500Z");
    let token_count_1 = CODEX_TURN
        .replace("05:10:01Z", "05:10:03Z")
        .replace("130", "260");
    let token_count_2 = CODEX_TURN
        .replace("05:10:01Z", "05:10:05Z")
        .replace("130", "390");
    write_lines(
        &path,
        &[&fork, CODEX_MODEL, &replay, &token_count_1, &token_count_2],
    );
    let mut archive = temp.archive();
    archive
        .import_file("desk", Provider::Codex, &original)
        .unwrap();
    assert_eq!(
        archive
            .import_file("desk", Provider::Codex, &path)
            .unwrap()
            .added_records,
        2
    );
    assert_eq!(
        all(&archive, &PricingTable::default())
            .totals
            .tokens
            .processed(),
        390
    );
}

#[test]
fn forecast_history_obeys_selected_range_and_explicit_gaps_stay_unknown() {
    let temp = Temp::new();
    let mut archive = temp.archive();
    let key = quota("one");
    let now = 1_000_000;
    sample(&mut archive, &key, now - 2 * 86_400, 10, None);
    sample(&mut archive, &key, now - 3600, 40, None);
    archive
        .record_quota(&key, Timestamp(now - 1800), None)
        .unwrap();
    sample(&mut archive, &key, now, 45, None);
    let forecast = |days| {
        archive
            .forecast(
                Timestamp(now),
                days,
                BurnWindow::Hours1,
                std::slice::from_ref(&key),
            )
            .unwrap()
    };
    let day = forecast(ForecastDays::One);
    assert_eq!(day.history[0].samples.len(), 3);
    assert_eq!(day.history[0].samples[1].used_percent, None);
    assert_eq!(day.pools[0].remaining, Some(55));
    assert_eq!(day.pools[0].burn_per_hour, None);
    assert_eq!(day.pools[0].depletion, Depletion::Unknown);
    assert_eq!(forecast(ForecastDays::Seven).history[0].samples.len(), 4);
}
