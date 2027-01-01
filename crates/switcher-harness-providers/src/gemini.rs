//! Gemini CLI entitlement and grouped model quota.

use crate::{
    json, object, optional_text, AdapterError, HarnessAdapter, Profile, QuotaMeter, Result,
    SlashCommand,
};
use std::collections::BTreeMap;
use std::path::Path;
use std::process::Command;
use switcher_domain::{Provider, Timestamp};

#[derive(Debug)]
pub struct Gemini;

impl HarnessAdapter for Gemini {
    const PROVIDER: Provider = Provider::Gemini;
    const HOME_VARIABLE: Option<&'static str> = Some("GEMINI_CLI_HOME");
}

pub const CONSUMER_CUTOFF: Timestamp = Timestamp(1_781_740_800); // 2026-06-18 UTC

#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub enum GeminiEntitlement {
    ConsumerIndividual,
    GoogleAiPro,
    GoogleAiUltra,
    Standard,
    Enterprise,
    ApiKey,
}

#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub enum GeminiEligibility {
    Eligible,
    BlockedByConsumerCutoff,
}

impl GeminiEntitlement {
    /// Apply the consumer sign-in cutoff. Exact Standard and Enterprise
    /// availability also depends on Google's separate schedule and the account.
    pub fn eligibility(self, at: Timestamp) -> GeminiEligibility {
        if at >= CONSUMER_CUTOFF
            && matches!(
                self,
                Self::ConsumerIndividual | Self::GoogleAiPro | Self::GoogleAiUltra
            )
        {
            GeminiEligibility::BlockedByConsumerCutoff
        } else {
            GeminiEligibility::Eligible
        }
    }

    fn from_label(label: &str) -> Option<Self> {
        Some(match label {
            "Consumer Individual" => Self::ConsumerIndividual,
            "Google AI Pro" => Self::GoogleAiPro,
            "Google AI Ultra" => Self::GoogleAiUltra,
            "Standard" => Self::Standard,
            "Enterprise" => Self::Enterprise,
            "API Key" => Self::ApiKey,
            _ => return None,
        })
    }
}

impl Gemini {
    pub const AUTH: SlashCommand = SlashCommand("/auth");
    pub const STATS_MODEL: SlashCommand = SlashCommand("/stats model");

    /// The official interactive auth selector handles enrollment. Supply the
    /// account's known tier and check it before starting a managed session.
    pub fn launch(
        profile: &Profile<Self>,
        entitlement: GeminiEntitlement,
        at: Timestamp,
        executable: Option<&Path>,
    ) -> Result<Command> {
        if entitlement.eligibility(at) == GeminiEligibility::BlockedByConsumerCutoff {
            return Err(AdapterError::ConsumerCutoff);
        }
        let mut command = profile.command(executable)?;
        if entitlement != GeminiEntitlement::ApiKey {
            command
                .env_remove("GEMINI_API_KEY")
                .env_remove("GOOGLE_API_KEY");
        }
        Ok(command)
    }
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub struct ModelQuotaGroup {
    pub meter: QuotaMeter,
    pub models: Option<Vec<String>>,
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub struct GeminiUsage {
    pub account: Option<String>,
    pub project: Option<String>,
    pub entitlement: Option<GeminiEntitlement>,
    pub groups: Option<BTreeMap<String, ModelQuotaGroup>>,
}

impl GeminiUsage {
    /// Decode quota groups gathered from local /stats model output. A group's
    /// quota belongs to its plan and project, independently of session tokens.
    pub fn parse(profile: &Profile<Gemini>, input: &[u8]) -> Result<Self> {
        let report = json(input)?;
        let fields = object(&report, "Gemini usage")?;
        let account = optional_text(fields, "account")?;
        profile.verify_account(account.as_deref())?;
        let entitlement = optional_text(fields, "entitlement")?
            .map(|label| {
                GeminiEntitlement::from_label(&label)
                    .ok_or(AdapterError::InvalidReport("entitlement"))
            })
            .transpose()?;
        let groups = fields
            .get("groups")
            .filter(|value| !value.is_null())
            .map(|value| {
                object(value, "groups")?
                    .iter()
                    .map(|(name, group)| {
                        if name.trim().is_empty() {
                            return Err(AdapterError::InvalidReport("group name"));
                        }
                        let models = crate::optional(object(group, "group")?, "models", |v| {
                            v.as_array()?
                                .iter()
                                .map(|model| {
                                    model
                                        .as_str()
                                        .filter(|s| !s.trim().is_empty())
                                        .map(str::to_owned)
                                })
                                .collect()
                        })?;
                        Ok((
                            name.clone(),
                            ModelQuotaGroup {
                                meter: QuotaMeter::parse(group)?,
                                models,
                            },
                        ))
                    })
                    .collect::<Result<_>>()
            })
            .transpose()?;
        Ok(Self {
            account,
            project: optional_text(fields, "project")?,
            entitlement,
            groups,
        })
    }
}
