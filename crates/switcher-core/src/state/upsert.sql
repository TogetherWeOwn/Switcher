INSERT INTO accounts (
    account_id, provider, email, plan_tier,
    binding_ref, native_account_id, reserve_limit, end_date,
    inactive, exhausted_until, refused_until, manual_hold_until,
    auto_switch_cooldown_until, needs_relogin, last_success_at, transient_error_until,
    usage_json, observed_at, stale, pending_reset,
    last_auto_reset_at, fable_empty_bank_until, auto_use_override, auto_use_fable,
    banked_reset_available, quota_revision, account_revision, sort_order
) VALUES (
    ?1, ?2, ?3, ?4, ?5, ?6, ?7, ?8,
    ?9, ?10, ?11, ?12, ?13, ?14, ?15, ?16,
    ?17, ?18, ?19, ?20, ?21, ?22, ?23, ?24,
    ?25, ?26, ?27,
    (SELECT coalesce(max(sort_order) + 1, 0) FROM accounts WHERE provider = ?2)
) ON CONFLICT(account_id) DO UPDATE SET
    email = excluded.email,
    plan_tier = excluded.plan_tier,
    binding_ref = excluded.binding_ref,
    native_account_id = excluded.native_account_id,
    reserve_limit = excluded.reserve_limit,
    end_date = excluded.end_date,
    inactive = excluded.inactive,
    exhausted_until = excluded.exhausted_until,
    refused_until = excluded.refused_until,
    manual_hold_until = excluded.manual_hold_until,
    auto_switch_cooldown_until = excluded.auto_switch_cooldown_until,
    needs_relogin = excluded.needs_relogin,
    last_success_at = excluded.last_success_at,
    transient_error_until = excluded.transient_error_until,
    usage_json = excluded.usage_json,
    observed_at = excluded.observed_at,
    stale = excluded.stale,
    pending_reset = excluded.pending_reset,
    last_auto_reset_at = excluded.last_auto_reset_at,
    fable_empty_bank_until = excluded.fable_empty_bank_until,
    auto_use_override = excluded.auto_use_override,
    auto_use_fable = excluded.auto_use_fable,
    banked_reset_available = excluded.banked_reset_available,
    account_revision = excluded.account_revision
WHERE accounts.provider = excluded.provider
  AND accounts.account_revision = ?28
  AND accounts.quota_revision = excluded.quota_revision;
