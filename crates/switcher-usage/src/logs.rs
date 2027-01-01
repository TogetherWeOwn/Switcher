use crate::{MicroUsd, Tokens};
use serde::{de::IgnoredAny, Deserialize, Serialize};
use sha2::{Digest, Sha256};
use switcher_domain::Provider;

#[derive(Default, Deserialize, Serialize)]
pub(crate) struct ScanState {
    model: Option<String>,
    session: Option<String>,
    saw_session_meta: bool,
    fork_anchor_ms: Option<i64>,
}

pub(crate) fn digest(parts: &[&[u8]]) -> String {
    let mut hash = Sha256::new();
    for part in parts {
        hash.update((part.len() as u64).to_be_bytes());
        hash.update(part);
    }
    format!("{:x}", hash.finalize())
}

pub(crate) struct Record {
    pub key: String,
    pub session: Option<String>,
    pub second: i64,
    pub model: String,
    pub tokens: Tokens,
    pub reported: Option<MicroUsd>,
}

#[derive(Clone, Copy)]
struct Instant {
    second: i64,
    nanos: u32,
}

impl Instant {
    fn from_epoch(value: f64, millis: bool) -> Option<Self> {
        let seconds = if millis { value / 1000.0 } else { value };
        if !(0.0..253_402_300_800.0).contains(&seconds) {
            return None;
        }
        let base = seconds.trunc();
        let nanos = ((seconds - base) * 1_000_000_000.0).round() as u32;
        Some(Self {
            second: base as i64 + i64::from(nanos / 1_000_000_000),
            nanos: nanos % 1_000_000_000,
        })
    }

    fn millis(self) -> i64 {
        self.second * 1000 + i64::from(self.nanos / 1_000_000)
    }
}

fn digits(s: &str) -> Option<i32> {
    (!s.is_empty() && s.bytes().all(|b| b.is_ascii_digit()))
        .then(|| s.parse().ok())
        .flatten()
}

fn iso_time(s: &str) -> Option<Instant> {
    let s = s.trim();
    let number = |from, to| digits(s.get(from..to)?);
    let year = number(0, 4)?;
    let month = number(5, 7)?;
    let day = number(8, 10)?;
    let hour = number(11, 13)?;
    let minute = number(14, 16)?;
    let sec = number(17, 19)?;
    if s.get(4..5)? != "-"
        || s.get(7..8)? != "-"
        || !matches!(s.get(10..11)?, "T" | "t")
        || s.get(13..14)? != ":"
        || s.get(16..17)? != ":"
        || hour > 23
        || minute > 59
        || sec > 59
    {
        return None;
    }
    let mut zone = s.get(19..)?;
    let mut nanos = 0;
    if let Some(fraction) = zone.strip_prefix('.') {
        let length = fraction.bytes().take_while(u8::is_ascii_digit).count();
        let precision = length.min(9);
        nanos = digits(&fraction[..precision])? as u32 * 10u32.pow(9 - precision as u32);
        zone = &fraction[length..];
    }
    let offset = match zone.as_bytes() {
        b"" | b"Z" | b"z" => 0,
        [sign @ (b'+' | b'-'), _, _, b':', _, _] => {
            let hours = digits(zone.get(1..3)?)?;
            let minutes = digits(zone.get(4..6)?)?;
            if hours > 23 || minutes > 59 {
                return None;
            }
            (hours * 3600 + minutes * 60) * if *sign == b'+' { 1 } else { -1 }
        }
        _ => return None,
    };
    let days = crate::insights::civil_day(year, month, day)?;
    Some(Instant {
        second: days * 86_400 + i64::from(hour * 3600 + minute * 60 + sec - offset),
        nanos,
    })
}

fn model_name(model: &str) -> Option<&str> {
    (!model.is_empty()
        && model.len() <= 128
        && model
            .bytes()
            .all(|b| b.is_ascii_alphanumeric() || b"-_.:/<>[]@+".contains(&b)))
    .then_some(model)
}

fn id(value: Option<&str>) -> Option<&str> {
    value.filter(|s| !s.is_empty())
}

impl Record {
    fn new(model: &str, time: Instant, tokens: Tokens, reported: Option<MicroUsd>) -> Option<Self> {
        if tokens.processed() == 0 && reported.is_none() {
            return None;
        }
        Some(Self {
            key: digest(&[
                &time.second.to_be_bytes(),
                &time.nanos.to_be_bytes(),
                model.as_bytes(),
                &tokens.input.to_be_bytes(),
                &tokens.cache_read.to_be_bytes(),
                &tokens.cache_write.to_be_bytes(),
                &tokens.output.to_be_bytes(),
                &tokens.reasoning.to_be_bytes(),
                &reported.map(|cost| cost.0).unwrap_or(-1).to_be_bytes(),
            ]),
            session: None,
            second: time.second,
            model: model_name(model)?.to_owned(),
            tokens,
            reported,
        })
    }

    fn identify(mut self, session: Option<&str>, identity: Option<&[&[u8]]>) -> Self {
        self.session = session.map(str::to_owned);
        self.key = match identity {
            Some(parts) => digest(parts),
            None => digest(&[session.unwrap_or("").as_bytes(), self.key.as_bytes()]),
        };
        self
    }
}

#[derive(Default, Deserialize)]
#[serde(default)]
struct CodexUsage {
    input_tokens: u64,
    cached_input_tokens: u64,
    cache_write_input_tokens: u64,
    output_tokens: u64,
    reasoning_output_tokens: u64,
    total_tokens: u64,
}

impl CodexUsage {
    fn signature(&self) -> String {
        digest(&[
            &self.input_tokens.to_be_bytes(),
            &self.cached_input_tokens.to_be_bytes(),
            &self.cache_write_input_tokens.to_be_bytes(),
            &self.output_tokens.to_be_bytes(),
            &self.reasoning_output_tokens.to_be_bytes(),
            &self.total_tokens.to_be_bytes(),
        ])
    }

    fn tokens(&self) -> Tokens {
        Tokens {
            input: self
                .input_tokens
                .saturating_sub(self.cached_input_tokens)
                .saturating_sub(self.cache_write_input_tokens),
            cache_read: self.cached_input_tokens,
            cache_write: self.cache_write_input_tokens,
            output: self.output_tokens,
            reasoning: self.reasoning_output_tokens.min(self.output_tokens),
        }
    }
}

#[derive(Deserialize)]
struct CodexLine<'a> {
    #[serde(rename = "type")]
    kind: &'a str,
    timestamp: &'a str,
    #[serde(borrow)]
    payload: CodexPayload<'a>,
}

#[derive(Deserialize)]
struct CodexPayload<'a> {
    #[serde(rename = "type")]
    kind: Option<&'a str>,
    id: Option<&'a str>,
    session_id: Option<&'a str>,
    model: Option<&'a str>,
    forked_from_id: Option<&'a str>,
    #[serde(borrow)]
    source: Option<CodexSource<'a>>,
    info: Option<CodexInfo>,
}

#[derive(Deserialize)]
#[serde(untagged)]
enum CodexSource<'a> {
    Spawn {
        #[serde(borrow)]
        subagent: CodexSubagent<'a>,
    },
    Other(IgnoredAny),
}

#[derive(Deserialize)]
struct CodexSubagent<'a> {
    #[serde(borrow)]
    thread_spawn: CodexSpawn<'a>,
}

#[derive(Deserialize)]
struct CodexSpawn<'a> {
    parent_thread_id: &'a str,
}

#[derive(Deserialize)]
struct CodexInfo {
    total_token_usage: Option<CodexUsage>,
    last_token_usage: Option<CodexUsage>,
}

fn codex(line: &[u8], state: &mut ScanState) -> Option<Record> {
    let line: CodexLine<'_> = serde_json::from_slice(line).ok()?;
    let time = iso_time(line.timestamp)?;
    let payload = line.payload;
    match line.kind {
        "session_meta" if !state.saw_session_meta => {
            state.saw_session_meta = true;
            state.session = id(payload.id)
                .or_else(|| id(payload.session_id))
                .map(|s| digest(&[s.as_bytes()]));
            let spawned = matches!(payload.source, Some(CodexSource::Spawn { subagent })
                if !subagent.thread_spawn.parent_thread_id.is_empty());
            if id(payload.forked_from_id).is_some() || spawned {
                state.fork_anchor_ms = Some(time.millis());
            }
            None
        }
        "turn_context" => {
            state.model = payload.model.and_then(model_name).map(str::to_owned);
            None
        }
        "event_msg" if payload.kind == Some("token_count") => {
            let info = payload.info?;
            let session = state.session.as_deref()?;
            let record = Record::new(
                state.model.as_deref()?,
                time,
                info.last_token_usage?.tokens(),
                None,
            )?;
            // Forked rollouts replay ancestor events in a rapid startup burst.
            if let Some(anchor) = state.fork_anchor_ms {
                if time.millis() - anchor < 1000 {
                    state.fork_anchor_ms = Some(time.millis());
                    return None;
                }
                state.fork_anchor_ms = None;
            }
            let signature = info
                .total_token_usage
                .filter(|total| total.total_tokens != 0 || total.tokens().processed() != 0)
                .map(|total| total.signature());
            let identity = signature
                .as_ref()
                .map(|sig| [session.as_bytes(), sig.as_bytes()]);
            Some(record.identify(
                Some(session),
                identity.as_ref().map(|parts| parts.as_slice()),
            ))
        }
        _ => None,
    }
}

#[derive(Deserialize)]
#[serde(rename_all = "camelCase")]
struct ClaudeLine<'a> {
    #[serde(rename = "type")]
    kind: &'a str,
    timestamp: &'a str,
    session_id: Option<&'a str>,
    request_id: Option<&'a str>,
    #[serde(rename = "costUSD")]
    cost_usd: Option<serde_json::Value>,
    #[serde(borrow)]
    message: ClaudeMessage<'a>,
}

#[derive(Deserialize)]
struct ClaudeMessage<'a> {
    id: Option<&'a str>,
    model: &'a str,
    usage: ClaudeUsage,
}

#[derive(Default, Deserialize)]
#[serde(default)]
struct ClaudeUsage {
    input_tokens: u64,
    cache_read_input_tokens: u64,
    cache_creation_input_tokens: u64,
    output_tokens: u64,
}

fn claude(line: &[u8]) -> Option<Record> {
    let line: ClaudeLine<'_> = serde_json::from_slice(line).ok()?;
    if line.kind != "assistant" {
        return None;
    }
    let session = id(line.session_id).map(|s| digest(&[s.as_bytes()]));
    let usage = line.message.usage;
    let cost = line
        .cost_usd
        .and_then(|v| v.as_f64())
        .filter(|n| *n >= 0.0)
        .and_then(MicroUsd::from_dollars);
    let record = Record::new(
        line.message.model,
        iso_time(line.timestamp)?,
        Tokens {
            input: usage.input_tokens,
            cache_read: usage.cache_read_input_tokens,
            cache_write: usage.cache_creation_input_tokens,
            output: usage.output_tokens,
            reasoning: 0,
        },
        cost,
    )?;
    let identity = id(line.message.id)
        .map(|msg| [msg.as_bytes(), id(line.request_id).unwrap_or("").as_bytes()]);
    Some(record.identify(
        session.as_deref(),
        identity.as_ref().map(|parts| parts.as_slice()),
    ))
}

#[derive(Deserialize)]
struct GrokLine<'a> {
    timestamp: Option<f64>,
    #[serde(borrow)]
    params: GrokParams<'a>,
}

#[derive(Deserialize)]
#[serde(rename_all = "camelCase")]
struct GrokParams<'a> {
    session_id: Option<&'a str>,
    #[serde(borrow)]
    update: GrokUpdate<'a>,
    #[serde(rename = "_meta")]
    meta: Option<GrokMeta>,
}

#[derive(Deserialize)]
#[serde(rename_all = "camelCase")]
struct GrokMeta {
    agent_timestamp_ms: Option<f64>,
}

#[derive(Deserialize)]
#[serde(rename_all = "camelCase")]
struct GrokUpdate<'a> {
    session_update: &'a str,
    #[serde(rename = "prompt_id")]
    prompt_id: Option<&'a str>,
    usage: GrokUsage,
}

#[derive(Deserialize)]
struct GrokUsage {
    #[serde(flatten)]
    total: GrokTokens,
    #[serde(default, rename = "modelUsage")]
    models: std::collections::BTreeMap<String, GrokTokens>,
}

#[derive(Default, Deserialize)]
#[serde(default, rename_all = "camelCase")]
struct GrokTokens {
    input_tokens: u64,
    cached_read_tokens: u64,
    cache_creation_tokens: u64,
    output_tokens: u64,
    reasoning_tokens: u64,
    cost_usd_ticks: Option<u64>,
}

impl GrokTokens {
    fn tokens(&self) -> Tokens {
        Tokens {
            input: self
                .input_tokens
                .saturating_sub(self.cached_read_tokens)
                .saturating_sub(self.cache_creation_tokens),
            cache_read: self.cached_read_tokens,
            cache_write: self.cache_creation_tokens,
            output: self.output_tokens,
            reasoning: self.reasoning_tokens.min(self.output_tokens),
        }
    }
}

fn grok(line: &[u8]) -> Option<Vec<Record>> {
    let line: GrokLine<'_> = serde_json::from_slice(line).ok()?;
    let update = line.params.update;
    if update.session_update != "turn_completed" {
        return None;
    }
    let time = line
        .params
        .meta
        .and_then(|m| m.agent_timestamp_ms)
        .filter(|t| *t > 0.0)
        .and_then(|t| Instant::from_epoch(t, true))
        .or_else(|| {
            line.timestamp
                .filter(|t| *t > 0.0)
                .and_then(|t| Instant::from_epoch(t, t >= 1e12))
        })?;
    let session = id(line.params.session_id).map(|s| digest(&[s.as_bytes()]));
    let record = |model: &str, tokens: Tokens, cost| {
        let identity = id(update.prompt_id)
            .zip(session.as_deref())
            .map(|(prompt, session)| [session.as_bytes(), prompt.as_bytes(), model.as_bytes()]);
        Some(Record::new(model, time, tokens, cost)?.identify(
            session.as_deref(),
            identity.as_ref().map(|parts| parts.as_slice()),
        ))
    };
    let usage = update.usage;
    let to_micros = |ticks: u64| MicroUsd(((u128::from(ticks) + 5000) / 10_000) as i64);
    if usage.models.is_empty() {
        return Some(
            record(
                "grok",
                usage.total.tokens(),
                usage.total.cost_usd_ticks.map(to_micros),
            )
            .into_iter()
            .collect(),
        );
    }
    let explicit = usage.models.values().fold(0u64, |sum, t| {
        sum.saturating_add(t.cost_usd_ticks.unwrap_or(0))
    });
    let missing_weight: u128 = usage
        .models
        .values()
        .filter(|t| t.cost_usd_ticks.is_none())
        .map(|t| u128::from(t.input_tokens) + u128::from(t.output_tokens))
        .sum();
    let pool = usage
        .total
        .cost_usd_ticks
        .filter(|ticks| *ticks >= explicit)
        .map(to_micros);
    // Apportion the reported residual in microdollars, preserving its total.
    let pool = pool
        .map(|cost| {
            i128::from(cost.0)
                - usage
                    .models
                    .values()
                    .filter_map(|t| t.cost_usd_ticks)
                    .map(|ticks| i128::from(to_micros(ticks).0))
                    .sum::<i128>()
        })
        .filter(|remaining| *remaining >= 0);
    let mut weight = 0u128;
    let mut allocated = 0u128;
    Some(
        usage
            .models
            .into_iter()
            .filter_map(|(model, t)| {
                let cost = t.cost_usd_ticks.map(to_micros).or_else(|| {
                    let pool = pool?;
                    if missing_weight == 0 {
                        return None;
                    }
                    weight += u128::from(t.input_tokens) + u128::from(t.output_tokens);
                    let next = (pool as u128).checked_mul(weight)? / missing_weight;
                    let share = MicroUsd((next - allocated) as i64);
                    allocated = next;
                    Some(share)
                });
                record(&model, t.tokens(), cost)
            })
            .collect(),
    )
}

pub(crate) fn parse(line: &[u8], provider: Provider, state: &mut ScanState) -> Vec<Record> {
    match provider {
        Provider::Codex => codex(line, state).into_iter().collect(),
        Provider::Claude => claude(line).into_iter().collect(),
        Provider::Grok => grok(line).unwrap_or_default(),
        _ => Vec::new(),
    }
}
