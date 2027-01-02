use super::*;
use sqlite::Row;

fn timestamp(row: &Row, i: usize) -> Result<Option<Timestamp>> {
    row.optional(i, |r, i| r.number(i).map(Timestamp))
}

fn encode_usage(db: &Connection, windows: &[UsageWindow]) -> Result<String> {
    let mut objects = Vec::with_capacity(windows.len());
    for w in windows {
        let (kind, model) = match &w.kind {
            WindowKind::Session => ("session", None),
            WindowKind::Weekly => ("weekly", None),
            WindowKind::Monthly => ("monthly", None),
            WindowKind::Fable => ("fable", None),
            WindowKind::ModelSpecific(model) => ("model", Some(model.clone())),
        };
        let row = db.one(
            "SELECT json_object('kind', ?, 'model', ?, 'used', CAST(? AS INTEGER),
                                'reset', CAST(? AS INTEGER))",
            &[
                val(kind),
                model,
                val(w.used_percent.get()),
                time(w.resets_at),
            ],
        )?;
        objects.push(row.required(0)?.to_owned());
    }
    Ok(format!("[{}]", objects.join(",")))
}

fn decode_usage(db: &Connection, row: &Row) -> Result<Observation<Vec<UsageWindow>>> {
    let Some(observed_at) = timestamp(row, 16)? else {
        return Ok(Observation::Unknown);
    };
    let mut value = Vec::new();
    for w in db.query(
        "SELECT value->>'kind', value->>'model', value->>'used', value->>'reset' FROM json_each(?)",
        &[val(row.required(15)?)],
    )? {
        let kind = match w.required(0)? {
            "session" => WindowKind::Session,
            "weekly" => WindowKind::Weekly,
            "monthly" => WindowKind::Monthly,
            "fable" => WindowKind::Fable,
            "model" => WindowKind::ModelSpecific(w.required(1)?.into()),
            _ => return Err(StateError::Invalid("invalid window kind")),
        };
        value.push(UsageWindow {
            kind,
            used_percent: Percent::new(w.number(2)?)?,
            resets_at: timestamp(&w, 3)?,
        });
    }
    Ok(if row.flag(17)? {
        Observation::Stale { value, observed_at }
    } else {
        Observation::Current { value, observed_at }
    })
}

pub(super) fn load(db: &Connection, provider: Provider) -> Result<ProviderPolicyState> {
    let mut state = ProviderPolicyState::new(provider);
    let p = db.one(
        "SELECT active_account_id,hand_picked_account_id,revision FROM providers WHERE provider=?",
        &[val(provider.as_str())],
    )?;
    state.active = p.text(0).map(AccountId::new).transpose()?;
    state.hand_picked = p.text(1).map(AccountId::new).transpose()?;
    state.revision = Revision(p.number(2)?);
    let settings = settings(db)?;
    state.claude_auto_switch = settings
        .get("auto_switch_claude")
        .is_some_and(|v| v == "true");
    state.auto_use_reset = settings.get("auto_use_reset").is_some_and(|v| v == "true");
    let rows = db.query(
        "SELECT account_id,email,plan_tier,binding_ref,native_account_id,reserve_limit,
        end_date,inactive,
        exhausted_until,refused_until,manual_hold_until,auto_switch_cooldown_until,
        needs_relogin,
        last_success_at,transient_error_until,usage_json,observed_at,stale,pending_reset,
        last_auto_reset_at,fable_empty_bank_until,auto_use_override,auto_use_fable,
        banked_reset_available,quota_revision,account_revision
        FROM accounts WHERE provider=? ORDER BY sort_order,account_id",
        &[val(provider.as_str())],
    )?;
    for r in rows {
        state.accounts.push(AccountRecord {
            id: AccountId::new(r.required(0)?)?,
            email: r.required(1)?.into(),
            plan_tier: r.text(2).map(PlanTier::from_label).unwrap_or_default(),
            has_binding: r.text(3).is_some(),
            native_account_id: r.text(4).map(String::from),
            reserve: r.optional(5, |r, i| Ok(ReserveLimit::new(r.number(i)?)?))?,
            end_date: r.text(6).map(str::parse).transpose()?,
            inactive: r.flag(7)?,
            exhausted_until: timestamp(&r, 8)?,
            refused_until: timestamp(&r, 9)?,
            manual_hold_until: timestamp(&r, 10)?,
            auto_switch_cooldown_until: timestamp(&r, 11)?,
            health: AccountHealth {
                needs_relogin: r.flag(12)?,
                last_success: timestamp(&r, 13)?,
                transient_error_until: timestamp(&r, 14)?,
            },
            usage: decode_usage(db, &r)?,
            reset_state: ResetPolicyState {
                pending_reset: r.flag(18)?,
                last_auto_reset_at: timestamp(&r, 19)?,
                fable_empty_bank_until: timestamp(&r, 20)?,
                auto_use_override: r.optional(21, Row::flag)?,
                auto_use_fable: r.flag(22)?,
                banked_reset_available: r.flag(23)?,
            },
            quota_revision: Revision(r.number(24)?),
            account_revision: Revision(r.number(25)?),
        });
    }
    Ok(state)
}

impl StateStore {
    /// Replace the record as a whole. Existing accounts require their current generation.
    pub fn upsert_account(
        &mut self,
        provider: Provider,
        a: &AccountRecord,
        binding_ref: Option<&str>,
    ) -> Result<Revision> {
        if a.has_binding != binding_ref.is_some()
            || binding_ref.is_some_and(|s| s.trim().is_empty())
        {
            return Err(StateError::Invalid("inconsistent binding"));
        }
        let plan = match &a.plan_tier {
            PlanTier::Unknown => None,
            PlanTier::Free => val("free"),
            PlanTier::Paid(name) if PlanTier::from_label(name).is_proven_paid() => val(name),
            _ => return Err(StateError::Invalid("invalid paid plan")),
        };
        self.db.transaction(true, |db| {
            let rev = generation(db)?;
            let usage = a.usage.parts();
            let reset = &a.reset_state;
            let changed = db.execute(
                include_str!("upsert.sql"),
                &[
                    val(a.id.as_str()),
                    val(provider.as_str()),
                    val(&a.email),
                    plan,
                    binding_ref.map(String::from),
                    a.native_account_id.clone(),
                    a.reserve.map(|r| r.get().to_string()),
                    a.end_date.map(|d| d.to_string()),
                    flag(a.inactive),
                    time(a.exhausted_until),
                    time(a.refused_until),
                    time(a.manual_hold_until),
                    time(a.auto_switch_cooldown_until),
                    flag(a.health.needs_relogin),
                    time(a.health.last_success),
                    time(a.health.transient_error_until),
                    usage.map(|(w, _)| encode_usage(db, w)).transpose()?,
                    time(usage.map(|(_, at)| at)),
                    flag(matches!(a.usage, Observation::Stale { .. })),
                    flag(reset.pending_reset),
                    time(reset.last_auto_reset_at),
                    time(reset.fable_empty_bank_until),
                    reset.auto_use_override.and_then(flag),
                    flag(reset.auto_use_fable),
                    flag(reset.banked_reset_available),
                    val(a.quota_revision.0),
                    val(rev.0),
                    val(a.account_revision.0),
                ],
            )?;
            if changed == 0 {
                return Err(StateError::Invalid("wrong provider or stale account"));
            }
            if a.inactive || !a.has_binding {
                db.execute(
                    "UPDATE providers SET active_account_id=NULL,hand_picked_account_id=NULL
                    WHERE active_account_id=?",
                    &[val(a.id.as_str())],
                )?;
            }
            bump(db, provider)?;
            Ok(rev)
        })
    }

    pub fn record_observation(
        &mut self,
        id: &AccountId,
        expected: Revision,
        observation: &[UsageWindow],
        observed_at: Timestamp,
    ) -> Result<bool> {
        self.db.transaction(true, |db| {
            let rows = db.query(
                "UPDATE accounts SET usage_json=?1, observed_at=?2,
                last_success_at=?2, stale=0,
                needs_relogin=0,transient_error_until=NULL,pending_reset=0,
                quota_revision=quota_revision+1
                WHERE account_id=?3 AND account_revision=?4 AND inactive=0
                AND (observed_at IS NULL OR observed_at < ?2)
                AND (last_success_at IS NULL OR last_success_at <= ?2) RETURNING provider",
                &[
                    val(encode_usage(db, observation)?),
                    val(observed_at.0),
                    val(id.as_str()),
                    val(expected.0),
                ],
            )?;
            let Some(row) = rows.first() else {
                return Ok(false);
            };
            bump(db, row.required(0)?.parse()?)?;
            Ok(true)
        })
    }

    pub fn set_reserve_limit(
        &mut self,
        id: &AccountId,
        reserve: Option<ReserveLimit>,
    ) -> Result<()> {
        self.update_policy(id, "reserve_limit", reserve.map(|v| v.get().to_string()))
    }

    pub fn set_end_date(
        &mut self,
        id: &AccountId,
        end: Option<EndDate>,
        today: EndDate,
    ) -> Result<()> {
        if let Some(day) = end {
            day.check_settable(today)?;
        }
        self.update_policy(id, "end_date", end.map(|d| d.to_string()))
    }

    fn update_policy(&mut self, id: &AccountId, column: &str, value: Option<String>) -> Result<()> {
        self.db.transaction(true, |db| {
            let sql = format!(
                "UPDATE accounts SET {column}=?, account_revision=?
                WHERE account_id=? RETURNING provider"
            );
            let row = db.one(&sql, &[value, val(generation(db)?.0), val(id.as_str())])?;
            bump(db, row.required(0)?.parse()?)
        })
    }
}
