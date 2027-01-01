CREATE TABLE providers (
    provider TEXT PRIMARY KEY,
    active_account_id TEXT,
    hand_picked_account_id TEXT,
    revision INTEGER NOT NULL DEFAULT 0 CHECK(revision >= 0),
    hidden INTEGER NOT NULL DEFAULT 0,
    sort_order INTEGER NOT NULL,
    CHECK(hand_picked_account_id IS NULL OR hand_picked_account_id IS active_account_id),
    FOREIGN KEY(provider, active_account_id) REFERENCES accounts(provider, account_id),
    FOREIGN KEY(provider, hand_picked_account_id) REFERENCES accounts(provider, account_id)
) STRICT;

CREATE TABLE accounts (
    account_id TEXT PRIMARY KEY,
    provider TEXT NOT NULL REFERENCES providers(provider),
    email TEXT NOT NULL,
    plan_tier TEXT,
    binding_ref TEXT,
    native_account_id TEXT,
    reserve_limit INTEGER CHECK(reserve_limit BETWEEN 1 AND 95),
    end_date TEXT,
    inactive INTEGER NOT NULL,
    exhausted_until INTEGER,
    refused_until INTEGER,
    manual_hold_until INTEGER,
    auto_switch_cooldown_until INTEGER,
    needs_relogin INTEGER NOT NULL,
    last_success_at INTEGER,
    transient_error_until INTEGER,
    usage_json TEXT CHECK(json_valid(usage_json)),
    observed_at INTEGER,
    stale INTEGER NOT NULL,
    pending_reset INTEGER NOT NULL,
    last_auto_reset_at INTEGER,
    fable_empty_bank_until INTEGER,
    auto_use_override INTEGER,
    auto_use_fable INTEGER NOT NULL,
    banked_reset_available INTEGER NOT NULL,
    quota_revision INTEGER NOT NULL,
    account_revision INTEGER NOT NULL,
    sort_order INTEGER NOT NULL,
    UNIQUE(provider, account_id),
    CHECK((usage_json IS NULL) = (observed_at IS NULL))
) STRICT;

CREATE TABLE settings (
    key TEXT PRIMARY KEY,
    value TEXT NOT NULL
) STRICT;

CREATE TABLE generation (value INTEGER NOT NULL) STRICT;
INSERT INTO generation VALUES (0);
PRAGMA user_version = 1;
