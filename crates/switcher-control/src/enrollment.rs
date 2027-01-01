use super::*;
use local_file::random_hex;
use sha2::{Digest, Sha256};

const MAX_CLOSED_LOGINS: usize = 64;

enum Status {
    Pending,
    Complete(AccountId),
    Cancelled,
}

pub(super) struct Login {
    provider: Provider,
    email: Option<String>,
    existing: Option<(AccountId, Revision)>,
    idempotency_key: Option<String>,
    status: Status,
}

impl Login {
    fn view(&self, state: &str) -> Value {
        let (status, id) = match &self.status {
            Status::Pending => ("pending", None),
            Status::Complete(id) => ("completed", Some(id.as_str())),
            Status::Cancelled => ("cancelled", None),
        };
        json!({"state":state,"provider":self.provider.as_str(),"status":status,"account_id":id})
    }
}

impl Service {
    fn enroll(&mut self, p: Provider, email: Option<&str>, binding: &str) -> Result<AccountId> {
        if let Some(id) = self.store.account_for_binding(p, binding)? {
            return Ok(id);
        }
        let id = AccountId::new(random_hex::<16>()?)?;
        let mut a = AccountRecord::new(id.clone());
        a.email = email
            .map(str::to_owned)
            .unwrap_or_else(|| format!("{}-{}@local.invalid", p.as_str(), &id.as_str()[..8]));
        a.has_binding = true;
        self.store.upsert_account(p, &a, Some(binding))?;
        Ok(id)
    }

    pub(super) fn add_key(&mut self, body: &Value) -> Result<Value> {
        let p: Provider = string(&body["provider"])?.parse()?;
        let key = string(&body["key"]).map_err(|_| Error::from("expected a nonempty key"))?;
        // Synthetic identity only. No usable key enters the database or the launch plan.
        let binding = format!("local:key:{:x}", Sha256::digest(key.trim().as_bytes()));
        let id = self.enroll(p, body.get("email").map(string).transpose()?, &binding)?;
        self.account_view(p, &id)
    }

    fn finish(&mut self, state: &str) -> Result<()> {
        let login = self
            .logins
            .get(state)
            .ok_or(Error::new(404, "unknown login"))?;
        let p = login.provider;
        let id = if let Some((id, revision)) = &login.existing {
            let mut s = self.store.load_provider_state(p)?;
            let a = s
                .accounts
                .iter_mut()
                .find(|a| a.id == *id && a.account_revision == *revision)
                .ok_or(Error::new(409, "account changed during login"))?;
            a.has_binding = true;
            a.health.needs_relogin = false;
            self.store
                .upsert_account(p, a, Some(&format!("local:login:{state}")))?;
            id.clone()
        } else {
            let email = login.email.clone();
            self.enroll(p, email.as_deref(), &format!("local:login:{state}"))?
        };
        self.logins.get_mut(state).unwrap().status = Status::Complete(id);
        Ok(())
    }

    fn remember_closed(&mut self, state: &str) {
        self.closed_logins.push_back(state.to_owned());
        if self.closed_logins.len() > MAX_CLOSED_LOGINS {
            let oldest = self.closed_logins.pop_front().unwrap();
            self.logins.remove(&oldest);
        }
    }

    fn start_login(&mut self, body: &Value) -> Result<Value> {
        let provider = string(&body["provider"])?.parse()?;
        let email = body.get("email").map(string).transpose()?;
        let account_id = body
            .get("account_id")
            .map(string)
            .transpose()?
            .map(AccountId::new)
            .transpose()?;
        let key = body.get("idempotency_key").map(string).transpose()?;
        if let Some(key) = key {
            if let Some((state, login)) = self
                .logins
                .iter()
                .find(|(_, login)| login.idempotency_key.as_deref() == Some(key))
            {
                if provider != login.provider
                    || email != login.email.as_deref()
                    || account_id.as_ref() != login.existing.as_ref().map(|(id, _)| id)
                {
                    return Err(Error::new(409, "login idempotency key already used"));
                }
                return Ok(login.view(state));
            }
        }
        let existing = if let Some(id) = account_id {
            let s = self.store.load_provider_state(provider)?;
            let a = s.account(&id).ok_or(StateError::NotFound)?;
            Some((id, a.account_revision))
        } else {
            None
        };
        let login = Login {
            provider,
            existing,
            email: email.map(str::to_owned),
            idempotency_key: key.map(str::to_owned),
            status: Status::Pending,
        };
        let state = random_hex::<16>()?;
        let result = login.view(&state);
        self.logins.insert(state, login);
        Ok(result)
    }

    pub(super) fn login(&mut self, method: &str, path: &[&str], body: &Value) -> Result<Value> {
        let (state, action) = match (method, path) {
            ("POST", ["import"]) => {
                let p: Provider = string(&body["provider"])?.parse()?;
                let email = body.get("email").map(string).transpose()?;
                let binding = format!("local:import:{}", email.unwrap_or("default"));
                let id = self.enroll(p, email, &binding)?;
                return self.account_view(p, &id);
            }
            ("POST", []) if body.get("state").is_none() => return self.start_login(body),
            ("POST", []) => (string(&body["state"])?, string(&body["action"])?),
            ("GET", [state]) => (*state, "poll"),
            ("POST", [state, action]) => (*state, *action),
            ("DELETE", [state]) => (*state, "cancel"),
            _ => return Err(Error::new(404, "unknown login action")),
        };
        let login = self
            .logins
            .get_mut(state)
            .ok_or(Error::new(404, "unknown login"))?;
        match (action, &login.status) {
            ("poll", _) | ("finish", Status::Complete(_)) | ("cancel", Status::Cancelled) => (),
            ("cancel", Status::Pending) => {
                login.status = Status::Cancelled;
                self.remember_closed(state);
            }
            ("finish", Status::Pending) => {
                self.finish(state)?;
                self.remember_closed(state);
            }
            ("cancel" | "finish", _) => return Err(Error::new(409, "login already closed")),
            _ => return Err("unknown login action".into()),
        }
        Ok(self.logins[state].view(state))
    }
}
