//! Dedicated official Codex app-server sessions over local NDJSON pipes.
pub use crate::observation::*;
pub use crate::reset::*;
use crate::{profile::CodexProfile, CodexError, Result};
use serde_json::{json, Value};
use std::collections::VecDeque;
use std::io::{BufRead, BufReader, Read, Write};
use std::path::Path;
use std::process::{Child, Command, Stdio};
use std::sync::mpsc::{sync_channel, Receiver, RecvTimeoutError, SyncSender};
use std::thread;
use std::time::{Duration, Instant};
use switcher_domain::AccountId;

const MAX_FRAME: u64 = 1024 * 1024;
const MAX_UPDATES: usize = 64;

pub struct AppServer {
    child: Child,
    requests: SyncSender<Value>,
    messages: Receiver<Result<Value>>,
    timeout: Duration,
    next_id: u64,
    updates: VecDeque<RateLimits>,
    pub(crate) profile: CodexProfile,
}

impl Drop for AppServer {
    fn drop(&mut self) {
        let _ = self.child.kill();
        let _ = self.child.wait();
    }
}

impl AppServer {
    pub fn spawn(executable: &Path, profile: &CodexProfile, timeout: Duration) -> Result<Self> {
        if !executable.is_absolute() || !profile.home.is_absolute() {
            return Err(CodexError::UnsafePath);
        }
        let mut child = Command::new(executable)
            .arg("app-server")
            .env("CODEX_HOME", &profile.home)
            .stdin(Stdio::piped())
            .stdout(Stdio::piped())
            .stderr(Stdio::null())
            .spawn()?;
        let mut stdin = child.stdin.take().unwrap();
        let mut stdout = BufReader::new(child.stdout.take().unwrap());
        // Keep both blocking pipes off the caller thread. Bound queued messages
        // and frame size even if the child won't read or floods notifications.
        let (requests, rx) = sync_channel::<Value>(2);
        let (tx, messages) = sync_channel(8);
        let mut server = Self {
            child,
            requests,
            messages,
            timeout,
            next_id: 1,
            updates: VecDeque::new(),
            profile: profile.clone(),
        };
        thread::Builder::new().spawn(move || {
            for message in rx {
                if writeln!(stdin, "{message}").is_err() {
                    break;
                }
            }
        })?;
        thread::Builder::new().spawn(move || loop {
            let mut line = Vec::new();
            let frame = stdout.by_ref().take(MAX_FRAME).read_until(b'\n', &mut line);
            if !matches!(frame, Ok(n) if n > 0) {
                break;
            }
            if !line.ends_with(b"\n") {
                let _ = tx.send(Err(CodexError::Protocol));
                break;
            }
            if tx
                .send(serde_json::from_slice(&line).map_err(|_| CodexError::Protocol))
                .is_err()
            {
                break;
            }
        })?;
        let init = server.call(
            "initialize",
            json!({"clientInfo":{"name":"switcher","version":env!("CARGO_PKG_VERSION")}}),
        )?;
        if !init.is_object() {
            return Err(CodexError::Protocol);
        }
        server.send(json!({"jsonrpc":"2.0","method":"initialized"}))?;
        Ok(server)
    }

    fn send(&self, msg: Value) -> Result<()> {
        self.requests
            .try_send(msg)
            .map_err(|_| CodexError::Disconnected)
    }

    fn receive(&self, start: Instant) -> Result<Value> {
        let left = self
            .timeout
            .checked_sub(start.elapsed())
            .ok_or(CodexError::Timeout)?;
        let msg = self.messages.recv_timeout(left).map_err(|e| match e {
            RecvTimeoutError::Disconnected => CodexError::Disconnected,
            RecvTimeoutError::Timeout => CodexError::Timeout,
        })??;
        // Codex also emits envelopes without the optional version marker.
        if !msg.is_object() || msg.get("jsonrpc").is_some_and(|v| v != "2.0") {
            return Err(CodexError::Protocol);
        }
        Ok(msg)
    }

    fn notification(&mut self, msg: &Value) -> Result<()> {
        let method = msg["method"].as_str().ok_or(CodexError::Protocol)?;
        if method == "account/rateLimits/updated" {
            if self.updates.len() == MAX_UPDATES {
                return Err(CodexError::Protocol);
            }
            self.updates.push_back(RateLimits::parse(&msg["params"])?);
        }
        Ok(())
    }

    pub(crate) fn call(&mut self, method: &str, params: Value) -> Result<Value> {
        let id = self.next_id;
        self.next_id += 1;
        let start = Instant::now();
        self.send(json!({"jsonrpc":"2.0","id":id,"method":method,"params":params}))?;
        let response = self.response(id, start);
        // Never allow a late response to be attributed to a subsequent call.
        if matches!(
            response,
            Err(CodexError::Protocol | CodexError::Timeout | CodexError::Disconnected)
        ) {
            let _ = self.child.kill();
            let _ = self.child.wait();
        }
        response
    }

    fn response(&mut self, id: u64, start: Instant) -> Result<Value> {
        loop {
            let msg = self.receive(start)?;
            if msg.get("id").is_none() {
                self.notification(&msg)?;
                continue;
            }
            if msg["id"] != id
                || msg.get("method").is_some()
                || msg.get("error").is_some() == msg.get("result").is_some()
            {
                return Err(CodexError::Protocol);
            }
            if let Some(error) = msg.get("error") {
                return Err(CodexError::Rpc(
                    error["code"].as_i64().ok_or(CodexError::Protocol)?,
                ));
            }
            return msg.get("result").cloned().ok_or(CodexError::Protocol);
        }
    }

    pub fn next_update(&mut self) -> Result<RateLimits> {
        let start = Instant::now();
        loop {
            if let Some(update) = self.updates.pop_front() {
                return Ok(update);
            }
            let msg = self.receive(start)?;
            if msg.get("id").is_some() {
                return Err(CodexError::Protocol);
            }
            self.notification(&msg)?;
        }
    }

    pub fn read_account(&mut self) -> Result<Option<ObservedAccount>> {
        account(&self.call("account/read", json!({"refreshToken":false}))?)
    }

    pub fn read_rate_limits(&mut self) -> Result<RateLimits> {
        RateLimits::parse(&self.call("account/rateLimits/read", json!({}))?)
    }

    pub fn read_usage(&mut self) -> Result<AccountUsage> {
        usage(&self.call("account/usage/read", json!({}))?)
    }

    pub(crate) fn identity_and_limits(&mut self) -> Result<(Option<ObservedAccount>, RateLimits)> {
        let mut account = self.read_account()?;
        let limits = self.read_rate_limits()?;
        if let Some(a) = account.as_mut() {
            if a.id
                .as_ref()
                .zip(limits.account_id.as_ref())
                .is_some_and(|(x, y)| x != y)
            {
                return Err(CodexError::IdentityMismatch);
            }
            if a.id.is_none() {
                a.id.clone_from(&limits.account_id);
            }
            if let Some(tier) = &limits.plan {
                a.plan = tier.clone();
            }
        }
        Ok((account, limits))
    }

    pub fn snapshot(&mut self) -> Result<AppServerSnapshot> {
        let (account, limits) = self.identity_and_limits()?;
        Ok(AppServerSnapshot {
            account,
            limits,
            usage: self.read_usage()?,
        })
    }
}

#[derive(Debug)]
pub struct RouteObservation {
    pub intended: AccountId,
    pub expected_native_id: Option<String>,
    pub observed: Option<ObservedAccount>,
}

impl RouteObservation {
    pub fn matches_selection(&self) -> Option<bool> {
        Some(self.expected_native_id.as_ref()? == self.observed.as_ref()?.id.as_ref()?)
    }
}

/// Explicit reachability probe through the configured harness. A successful
/// account and quota read does not establish that a model turn will succeed.
pub fn verify_route(
    executable: &Path,
    profile: &CodexProfile,
    timeout: Duration,
) -> Result<RouteObservation> {
    let mut server = AppServer::spawn(executable, profile, timeout)?;
    let (observed, _) = server.identity_and_limits()?;
    Ok(RouteObservation {
        intended: profile.account.clone(),
        expected_native_id: profile.native_account_id.clone(),
        observed,
    })
}
