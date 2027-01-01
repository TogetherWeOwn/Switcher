use crate::{Error, Result};
use serde::Deserialize;
use std::collections::{BTreeMap, HashMap};
use std::io::Read;
use switcher_domain::Provider;

#[derive(Clone, Copy, Debug, Default, PartialEq, Eq, PartialOrd, Ord)]
pub struct MicroUsd(pub i64);

impl MicroUsd {
    pub fn from_dollars(value: f64) -> Option<Self> {
        Self::rounded(value * 1_000_000.0)
    }

    fn rounded(micros: f64) -> Option<Self> {
        let rounded = micros.round();
        // The f64 representation of i64::MAX rounds up to 2^63.
        (rounded.is_finite() && rounded >= i64::MIN as f64 && rounded < i64::MAX as f64)
            .then_some(Self(rounded as i64))
    }

    pub(crate) fn add(self, other: Self) -> Result<Self> {
        self.0.checked_add(other.0).map(Self).ok_or(Error::Overflow)
    }
}

#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub struct Tokens {
    pub input: u64,
    pub cache_read: u64,
    pub cache_write: u64,
    pub output: u64,
    /// Included in output.
    pub reasoning: u64,
}

impl Tokens {
    pub fn processed(self) -> u128 {
        u128::from(self.input)
            + u128::from(self.cache_read)
            + u128::from(self.cache_write)
            + u128::from(self.output)
    }

    pub(crate) fn merge(&mut self, other: Self) -> Result<()> {
        for (total, count) in [
            (&mut self.input, other.input),
            (&mut self.cache_read, other.cache_read),
            (&mut self.cache_write, other.cache_write),
            (&mut self.output, other.output),
            (&mut self.reasoning, other.reasoning),
        ] {
            *total = total.checked_add(count).ok_or(Error::Overflow)?;
        }
        Ok(())
    }
}

/// USD per million tokens, equivalently microdollars per token.
#[derive(Clone, Copy, Debug, Default, PartialEq)]
pub struct ModelRates {
    pub input: Option<f64>,
    pub cache_read: Option<f64>,
    pub cache_write: Option<f64>,
    pub output: Option<f64>,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Cost {
    Reported(MicroUsd),
    Estimated(MicroUsd),
    Unknown,
}

#[derive(Debug, Default)]
pub struct PricingTable {
    pub source: Option<String>,
    specific: HashMap<(Provider, String), ModelRates>,
    models: BTreeMap<String, ModelRates>,
}

fn model_key(model: &str) -> String {
    model
        .split('[')
        .next()
        .unwrap_or("")
        .trim()
        .to_ascii_lowercase()
}

fn valid_rate(rate: Option<f64>) -> Option<f64> {
    rate.filter(|n| n.is_finite() && *n >= 0.0)
}

impl PricingTable {
    pub fn insert(&mut self, provider: Provider, model: &str, rates: ModelRates) {
        self.specific.insert((provider, model_key(model)), rates);
    }

    /// Reads a local LiteLLM price snapshot. The caller supplies its provenance.
    pub fn from_litellm(reader: impl Read, source: impl Into<String>) -> Result<Self> {
        #[derive(Deserialize)]
        struct RawRate {
            input_cost_per_token: Option<serde_json::Value>,
            output_cost_per_token: Option<serde_json::Value>,
            cache_read_input_token_cost: Option<serde_json::Value>,
            cache_creation_input_token_cost: Option<serde_json::Value>,
        }
        let raw: BTreeMap<String, RawRate> = serde_json::from_reader(reader)
            .map_err(|_| Error::Invalid("invalid LiteLLM price snapshot"))?;
        let mut table = Self {
            source: Some(source.into()),
            ..Self::default()
        };
        let rate = |value: Option<serde_json::Value>| {
            valid_rate(value.and_then(|n| n.as_f64()).map(|n| n * 1_000_000.0))
        };
        for (name, raw) in raw {
            if name.contains('[') || name.contains("above_") {
                continue;
            }
            let input = rate(raw.input_cost_per_token);
            let output = rate(raw.output_cost_per_token);
            if input.is_some() && output.is_some() {
                table.models.insert(
                    model_key(&name),
                    ModelRates {
                        input,
                        output,
                        cache_read: rate(raw.cache_read_input_token_cost).or(input),
                        cache_write: rate(raw.cache_creation_input_token_cost).or(input),
                    },
                );
            }
        }
        let mut aliases = BTreeMap::new();
        for (name, &rates) in &table.models {
            if let Some((_, bare)) = name.rsplit_once('/') {
                aliases
                    .entry(bare.to_owned())
                    .and_modify(|candidate| {
                        if *candidate != Some(rates) {
                            *candidate = None;
                        }
                    })
                    .or_insert(Some(rates));
            }
        }
        for (name, rate) in aliases {
            if let Some(rate) = rate {
                table.models.entry(name).or_insert(rate);
            }
        }
        Ok(table)
    }

    pub fn price(
        &self,
        provider: Provider,
        model: &str,
        tokens: Tokens,
        reported: Option<MicroUsd>,
    ) -> (Cost, Option<MicroUsd>) {
        let key = model_key(model);
        let rates = self
            .specific
            .get(&(provider, key.clone()))
            .copied()
            .or_else(|| {
                let bare = key.rsplit('/').next().unwrap_or("");
                if matches!(
                    bare,
                    "" | "synthetic" | "<synthetic>" | "opus" | "sonnet" | "haiku" | "fable"
                ) {
                    return None;
                }
                self.models.get(&key).copied()
            });
        let estimated = rates.and_then(|r| {
            let mut cost = 0.0;
            for (count, rate) in [
                (tokens.input, r.input),
                (tokens.cache_read, r.cache_read),
                (tokens.cache_write, r.cache_write),
                (tokens.output, r.output),
            ] {
                if count > 0 {
                    cost += count as f64 * valid_rate(rate)?;
                }
            }
            MicroUsd::rounded(cost)
        });
        let savings = if tokens.cache_read == 0 {
            Some(MicroUsd(0))
        } else {
            rates.and_then(|r| {
                MicroUsd::rounded(
                    tokens.cache_read as f64 * (valid_rate(r.input)? - valid_rate(r.cache_read)?),
                )
            })
        };
        let cost = reported
            .map(Cost::Reported)
            .or_else(|| estimated.map(Cost::Estimated))
            .unwrap_or(Cost::Unknown);
        (cost, savings)
    }
}
