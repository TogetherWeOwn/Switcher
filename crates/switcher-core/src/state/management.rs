use super::*;

impl StateStore {
    /// A persistent change cursor, including deletions and non-policy settings.
    pub fn revision(&self) -> Result<Revision> {
        let row = self.db().one(
            "SELECT sum(revision) + (SELECT value FROM generation) FROM providers",
            &[],
        )?;
        Ok(Revision(row.number(0)?))
    }

    pub fn set_settings(&mut self, values: &[(&str, String)]) -> Result<()> {
        let changed = self.db_mut().transaction(true, |db| {
            let mut changed = false;
            let mut policy = false;
            for (key, value) in values {
                let parsed = key.parse::<PublicSetting>().ok();
                if key.is_empty()
                    || (parsed.is_some() && !matches!(value.as_str(), "true" | "false"))
                {
                    return Err(StateError::Invalid("invalid setting"));
                }
                if db.execute(
                    "INSERT INTO settings VALUES(?,?)
                    ON CONFLICT(key) DO UPDATE SET value=excluded.value
                    WHERE settings.value<>excluded.value",
                    &[val(key), val(value)],
                )? != 0
                {
                    changed = true;
                    policy |= parsed.is_some_and(PublicSetting::invalidates_policy);
                }
            }
            if policy {
                db.execute("UPDATE providers SET revision=revision+1", &[])?;
            } else if changed {
                next_global_generation(db)?;
            }
            Ok(changed)
        })?;
        if changed {
            self.refresh_launch_cache();
        }
        Ok(())
    }

    pub fn providers(&self) -> Result<Vec<(Provider, bool, Revision)>> {
        self.db()
            .query(
                "SELECT provider,hidden,revision FROM providers ORDER BY sort_order",
                &[],
            )?
            .into_iter()
            .map(|r| Ok((r.required(0)?.parse()?, r.flag(1)?, Revision(r.number(2)?))))
            .collect()
    }

    pub fn set_hidden(&mut self, provider: Provider, hidden: bool) -> Result<()> {
        if self.db().execute(
            "UPDATE providers SET hidden=?1,revision=revision+1 WHERE provider=?2 AND hidden<>?1",
            &[flag(hidden), val(provider.as_str())],
        )? != 0
        {
            self.refresh_launch_cache();
        }
        Ok(())
    }

    /// Keep unspecified providers in their existing relative order.
    pub fn order_providers(&mut self, first: &[Provider]) -> Result<()> {
        let mut order = first.to_vec();
        for (p, _, _) in self.providers()? {
            if !first.contains(&p) {
                order.push(p);
            }
        }
        if first.is_empty() || order.len() != Provider::ALL.len() {
            return Err(StateError::Invalid(
                "expected a nonempty order without duplicates",
            ));
        }
        self.write(|db| {
            for (index, p) in order.iter().enumerate() {
                db.execute(
                    "UPDATE providers SET sort_order=?1,revision=revision+1
                     WHERE provider=?2 AND sort_order<>?1",
                    &[val(index), val(p.as_str())],
                )?;
            }
            Ok(())
        })
    }

    /// Lookup needs no policy, usage history or binding material.
    pub fn account_identities(&self) -> Result<Vec<(Provider, AccountId, String)>> {
        self.db()
            .query("SELECT provider,account_id,email FROM accounts", &[])?
            .into_iter()
            .map(|r| {
                Ok((
                    r.required(0)?.parse()?,
                    AccountId::new(r.required(1)?)?,
                    r.required(2)?.to_owned(),
                ))
            })
            .collect()
    }

    pub fn account_for_binding(&self, p: Provider, binding: &str) -> Result<Option<AccountId>> {
        self.db()
            .query(
                "SELECT account_id FROM accounts WHERE provider=? AND binding_ref=?",
                &[val(p.as_str()), val(binding)],
            )?
            .first()
            .map(|r| Ok(AccountId::new(r.required(0)?)?))
            .transpose()
    }

    /// Change the editable fields together without reading or replacing a binding.
    pub fn save_account_policy(&mut self, a: &AccountRecord, today: EndDate) -> Result<()> {
        self.write(|db| {
            let row = db.one(
                "SELECT provider,end_date FROM accounts WHERE account_id=? AND account_revision=?",
                &[val(a.id.as_str()), val(a.account_revision.0)],
            )?;
            let end = a.end_date.map(|d| d.to_string());
            if row.text(1) != end.as_deref() {
                if let Some(day) = a.end_date {
                    day.check_settable(today)?;
                }
            }
            db.execute(
                "UPDATE accounts SET reserve_limit=?,end_date=?,auto_use_override=?,
                        auto_use_fable=?,account_revision=? WHERE account_id=?",
                &[
                    a.reserve.map(|v| v.get().to_string()),
                    end,
                    a.reset_state.auto_use_override.and_then(flag),
                    flag(a.reset_state.auto_use_fable),
                    val(next_global_generation(db)?.0),
                    val(a.id.as_str()),
                ],
            )?;
            bump(db, row.required(0)?.parse()?)
        })
    }
}
