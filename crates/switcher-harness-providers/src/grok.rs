//! Grok Build device enrollment, billing-period observations and native sessions.

use crate::{
    json, object, optional, optional_text, AdapterError, HarnessAdapter, Profile, QuotaMeter,
    Result, SlashCommand,
};
use serde_json::{Number, Value};
use std::io;
use std::net::{Shutdown, TcpStream};
use std::path::Path;
use std::process::Command;
use std::thread;
use switcher_domain::{Provider, Timestamp, UsageWindow, WindowKind};

#[derive(Debug)]
pub struct Grok;

impl HarnessAdapter for Grok {
    const PROVIDER: Provider = Provider::Grok;
    const HOME_VARIABLE: Option<&'static str> = Some("GROK_HOME");
    const CLEAR_ENV: &'static [&'static str] = &["GROK_API_KEY", "XAI_API_KEY"];
}

impl Grok {
    pub const USAGE: SlashCommand = SlashCommand("/usage");

    /// Run with the caller's terminal for the device code and sign-in progress.
    pub fn device_login(profile: &Profile<Self>, executable: Option<&Path>) -> Result<Command> {
        let mut command = Self::launch(profile, executable)?;
        command.args(["login", "--device-auth"]);
        Ok(command)
    }

    /// The caller can append native streaming or resume arguments, set stdio,
    /// and exec directly. Never retry interrupted work from inside the adapter.
    pub fn launch(profile: &Profile<Self>, executable: Option<&Path>) -> Result<Command> {
        profile.command(executable)
    }
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub struct GrokUsage {
    pub account: Option<String>,
    pub credits_used: Option<Number>,
    pub credits_total: Option<Number>,
    pub credits_remaining: Option<Number>,
    pub period_starts_at: Option<Timestamp>,
    pub period_ends_at: Option<Timestamp>,
    pub meter: QuotaMeter,
}

impl GrokUsage {
    /// Decode the fields collected from the harness's local /usage report.
    /// Timestamps are Unix seconds. Missing fields are kept as unknown.
    pub fn parse(profile: &Profile<Grok>, input: &[u8]) -> Result<Self> {
        let report = json(input)?;
        let fields = object(&report, "Grok usage")?;
        let account = optional_text(fields, "account")?;
        profile.verify_account(account.as_deref())?;
        let period_starts_at = optional(fields, "period_starts_at", Value::as_i64)?.map(Timestamp);
        let period_ends_at = optional(fields, "period_ends_at", Value::as_i64)?.map(Timestamp);
        if matches!(period_starts_at.zip(period_ends_at), Some((start, end)) if start >= end) {
            return Err(AdapterError::InvalidReport("period_ends_at"));
        }
        let mut meter = QuotaMeter::parse(&report)?;
        if matches!(meter.resets_at.zip(period_ends_at), Some((reset, end)) if reset != end) {
            return Err(AdapterError::InvalidReport("resets_at"));
        }
        meter.resets_at = meter.resets_at.or(period_ends_at);
        Ok(Self {
            account,
            credits_used: optional(fields, "credits_used", credit)?,
            credits_total: optional(fields, "credits_total", credit)?,
            credits_remaining: optional(fields, "credits_remaining", credit)?,
            period_starts_at,
            period_ends_at,
            meter,
        })
    }

    pub fn billing_window(&self) -> Option<UsageWindow> {
        self.meter.window(WindowKind::Monthly)
    }
}

fn credit(value: &Value) -> Option<Number> {
    let number = value.as_number()?;
    (number.as_f64()? >= 0.0).then(|| number.clone())
}

/// Optional transport hook for already connected streams. Usage collection
/// does not depend on this hook. Keep half-closes and never retry either side.
pub fn relay(downstream: TcpStream, upstream: TcpStream) -> io::Result<()> {
    fn forward(mut from: &TcpStream, mut to: &TcpStream) -> io::Result<()> {
        let result = io::copy(&mut from, &mut to).and_then(|_| to.shutdown(Shutdown::Write));
        if result.is_err() {
            let _ = from.shutdown(Shutdown::Both);
            let _ = to.shutdown(Shutdown::Both);
        }
        result
    }

    thread::scope(|scope| {
        let request = scope.spawn(|| forward(&downstream, &upstream));
        let response = forward(&upstream, &downstream);
        request.join().expect("relay thread panicked").and(response)
    })
}
