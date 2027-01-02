use super::*;
use std::time::{SystemTime, UNIX_EPOCH};

pub(super) fn now() -> Timestamp {
    Timestamp(
        SystemTime::now()
            .duration_since(UNIX_EPOCH)
            .unwrap_or_default()
            .as_secs() as i64,
    )
}

fn today(time: Timestamp) -> Result<EndDate> {
    let seconds = time.0 as libc::time_t;
    let mut local = std::mem::MaybeUninit::uninit();
    // SAFETY: localtime_r writes one tm to the supplied storage on success.
    let date = unsafe {
        if libc::localtime_r(&seconds, local.as_mut_ptr()).is_null() {
            return Err(Error::new(500, "local time unavailable"));
        }
        local.assume_init()
    };
    Ok(format!(
        "{:04}-{:02}-{:02}",
        date.tm_year + 1900,
        date.tm_mon + 1,
        date.tm_mday
    )
    .parse()?)
}

pub(super) fn day_ends(state: &ProviderPolicyState) -> Result<LocalDayEnds> {
    state
        .accounts
        .iter()
        .filter_map(|a| a.end_date)
        .map(|day| {
            let (year, month, day_of_month) = day.ymd();
            // SAFETY: zero is a valid initial value for all fields of Linux tm.
            let mut date: libc::tm = unsafe { std::mem::zeroed() };
            date.tm_year = i32::from(year) - 1900;
            date.tm_mon = i32::from(month) - 1;
            date.tm_mday = i32::from(day_of_month) + 1;
            date.tm_isdst = -1;
            // SAFETY: mktime normalizes this initialized local date, including month rollover.
            let time = unsafe { libc::mktime(&mut date) };
            if time == -1 {
                return Err(Error::new(500, "invalid local day boundary"));
            }
            Ok((day, Timestamp(time)))
        })
        .collect()
}

pub(super) fn window(w: &UsageWindow) -> Value {
    let (kind, model) = match &w.kind {
        WindowKind::Session => ("session", None),
        WindowKind::Weekly => ("weekly", None),
        WindowKind::Monthly => ("monthly", None),
        WindowKind::Fable => ("fable", None),
        WindowKind::ModelSpecific(m) => ("model", Some(m)),
    };
    json!({
        "kind": kind, "model": model, "used_percent": w.used_percent.get(),
        "resets_at": w.resets_at.map(|t| t.0)
    })
}

fn view(
    store: &StateStore,
    settings: &std::collections::BTreeMap<String, String>,
    s: &ProviderPolicyState,
    a: &AccountRecord,
    time: Timestamp,
) -> Result<Value> {
    let credit = settings
        .get(&format!("credit.{}", a.id.as_str()))
        .filter(|v| !v.is_empty());
    let ready = store
        .binding(&a.id)?
        .is_some_and(|b| b.starts_with("profile:") || b.starts_with("harness:"));
    let usage = a.usage.parts().map(|(windows, at)| {
        json!({
            "observed_at": at.0,
            "stale": matches!(a.usage.display(time), Observation::Stale { .. }),
            "windows": windows.iter().map(window).collect::<Vec<_>>()
        })
    });
    let reserve = a.reserve.map_or(0, ReserveLimit::get);
    let plan = match &a.plan_tier {
        PlanTier::Free => Some("free"),
        PlanTier::Paid(name) => Some(name.as_str()),
        PlanTier::Unknown => None,
    };
    Ok(json!({
        "credit_id":credit, "profile_ready":ready,
        "id": a.id.as_str(), "email": a.email, "provider": s.provider.as_str(),
        "active": s.active.as_ref() == Some(&a.id),
        "hand_picked": s.hand_picked.as_ref() == Some(&a.id),
        "inactive": a.inactive, "manual_hold_until": a.manual_hold_until.map(|t| t.0),
        "reserve": reserve, "reserve_limit": reserve,
        "end_date": a.end_date.map(|d| d.to_string()).unwrap_or_default(),
        "auto_use_override": a.reset_state.auto_use_override,
        "auto_use_fable": a.reset_state.auto_use_fable,
        "banked_reset_available": a.reset_state.banked_reset_available,
        "usage": usage, "plan": plan, "needs_relogin": a.health.needs_relogin,
        "account_revision": a.account_revision.0, "quota_revision": a.quota_revision.0,
        "provider_revision": s.revision.0
    }))
}

fn edit(a: &mut AccountRecord, body: &Value) -> Result<()> {
    let fields = body.as_object().ok_or("expected account patch")?;
    if fields.is_empty() {
        return Err("empty account patch".into());
    }
    if fields.contains_key("reserve") && fields.contains_key("reserve_limit") {
        return Err("specify reserve once".into());
    }
    for (key, v) in fields {
        match key.as_str() {
            "reserve_limit" | "reserve" => {
                let n = v
                    .as_u64()
                    .and_then(|n| u8::try_from(n).ok())
                    .ok_or("invalid reserve")?;
                a.reserve = if n == 0 {
                    None
                } else {
                    Some(ReserveLimit::new(n)?)
                };
            }
            "end_date" => {
                a.end_date = if v == "" {
                    None
                } else {
                    Some(string(v)?.parse()?)
                };
            }
            "auto_use_override" => {
                a.reset_state.auto_use_override = if v.is_null() { None } else { Some(boolean(v)?) }
            }
            "auto_use_fable" => a.reset_state.auto_use_fable = boolean(v)?,
            _ => return Err("unknown account setting".into()),
        }
    }
    Ok(())
}

impl Service {
    pub(super) fn state(&mut self) -> Result<Value> {
        let time = now();
        let mut accounts = Vec::new();
        let settings = self.store.get_settings()?;
        for (provider, _, _) in self.store.providers()? {
            let s = self.store.load_provider_state(provider)?;
            for a in &s.accounts {
                accounts.push(view(&self.store, &settings, &s, a, time)?);
            }
        }
        Ok(json!({
            "revision": self.store.revision()?.0, "providers": self.providers()?,
            "accounts": accounts, "settings": self.settings()?
        }))
    }

    pub(super) fn account_view(&mut self, p: Provider, id: &AccountId) -> Result<Value> {
        let s = self.store.load_provider_state(p)?;
        view(
            &self.store,
            &self.store.get_settings()?,
            &s,
            s.account(id).ok_or(StateError::NotFound)?,
            now(),
        )
    }

    fn lookup(&self, query: &str) -> Result<(Provider, AccountId)> {
        let query = query.trim();
        if query.is_empty() {
            return Err("missing account".into());
        }
        let folded = query.to_ascii_lowercase();
        let mut matches = Vec::new();
        for (p, id, email) in self.store.account_identities()? {
            if id.as_str() == query {
                return Ok((p, id));
            }
            let email = email.to_ascii_lowercase();
            let rank = if id.as_str().starts_with(query) {
                1
            } else if email == folded || format!("{}:{email}", p.as_str()) == folded {
                2
            } else if email.contains(&folded) || id.as_str().contains(query) {
                3
            } else {
                continue;
            };
            matches.push((rank, p, id));
        }
        matches.sort_by_key(|m| m.0);
        let mut matches = matches.into_iter();
        let (rank, p, id) = matches.next().ok_or(Error::new(404, "account not found"))?;
        if matches.next().is_some_and(|m| m.0 == rank) {
            return Err(Error::new(
                409,
                "ambiguous account, use a unique ID or provider:email",
            ));
        }
        Ok((p, id))
    }

    pub(super) fn account(
        &mut self,
        method: &str,
        query: &str,
        action: &[&str],
        body: &Value,
    ) -> Result<Value> {
        let (p, id) = self.lookup(query)?;
        let s = self.store.load_provider_state(p)?;
        let a = s.account(&id).ok_or(StateError::NotFound)?;
        let time = now();
        match (method, action) {
            ("POST", ["refresh" | "recheck"]) => return self.refresh(&s, a),
            ("POST", ["use-reset"]) => return self.reset(&s, a, body),
            ("GET", []) => return view(&self.store, &self.store.get_settings()?, &s, a, time),
            ("DELETE", []) => {
                self.store.remove_account(&id, time, &day_ends(&s)?)?;
                return Ok(json!({"removed":id.as_str()}));
            }
            ("POST", ["inactive"]) => {
                self.store
                    .set_inactive(&id, boolean(&body["inactive"])?, time, &day_ends(&s)?)?
            }
            ("POST", ["activate"]) => {
                if a.inactive || !a.has_binding {
                    return Err(Error::new(409, "account inactive or missing binding"));
                }
                if a.health.needs_relogin {
                    return Err(Error::new(409, "account needs relogin"));
                }
                let hold = a
                    .manual_hold_until
                    .filter(|&t| t > time)
                    .or_else(|| manual_hold_until(a, time));
                self.store
                    .commit_selection(p, s.revision, &id, true, hold)?;
                if let Some(from) = s.active.filter(|from| from != &id) {
                    self.archive()?
                        .record_event(&crate::usage::QuotaEvent {
                            provider: p,
                            account: from,
                            at: time,
                            kind: crate::usage::QuotaEventKind::Switch { to: id.clone() },
                        })
                        .map_err(|_| Error::new(500, "usage archive operation failed"))?;
                }
            }
            ("PATCH", []) => {
                let mut changed = a.clone();
                edit(&mut changed, body)?;
                if &changed != a {
                    self.store.save_account_policy(&changed, today(time)?)?;
                }
            }
            _ => return Err(Error::new(404, "unknown account action")),
        }
        self.account_view(p, &id)
    }
}
