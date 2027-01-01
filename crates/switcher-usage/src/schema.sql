CREATE TABLE IF NOT EXISTS usage_records (
    computer TEXT NOT NULL,
    provider TEXT NOT NULL,
    record_key TEXT NOT NULL,
    session_key TEXT,
    second INTEGER NOT NULL,
    model TEXT NOT NULL,
    input TEXT NOT NULL,
    cache_read TEXT NOT NULL,
    cache_write TEXT NOT NULL,
    output TEXT NOT NULL,
    reasoning TEXT NOT NULL,
    reported_micros INTEGER,
    PRIMARY KEY (computer, provider, record_key)
) WITHOUT ROWID;
CREATE INDEX IF NOT EXISTS usage_by_time ON usage_records(second);
CREATE TABLE IF NOT EXISTS file_checkpoints (
    computer TEXT NOT NULL,
    provider TEXT NOT NULL,
    device TEXT NOT NULL,
    inode TEXT NOT NULL,
    stamp TEXT NOT NULL,
    size TEXT NOT NULL,
    offset TEXT NOT NULL,
    caught_up INTEGER NOT NULL,
    head TEXT NOT NULL,
    tail TEXT NOT NULL,
    parser TEXT NOT NULL,
    PRIMARY KEY (computer, provider, device, inode)
) WITHOUT ROWID;
CREATE TABLE IF NOT EXISTS quota_samples (
    provider TEXT NOT NULL,
    window TEXT NOT NULL,
    account TEXT NOT NULL,
    observed_at INTEGER NOT NULL,
    used INTEGER,
    resets_at INTEGER,
    PRIMARY KEY (provider, window, account, observed_at)
) WITHOUT ROWID;
CREATE TABLE IF NOT EXISTS quota_events (
    event_key TEXT PRIMARY KEY NOT NULL,
    occurred_at INTEGER NOT NULL,
    provider TEXT NOT NULL,
    account TEXT NOT NULL,
    kind TEXT NOT NULL,
    target TEXT,
    window TEXT
) WITHOUT ROWID;
CREATE INDEX IF NOT EXISTS event_by_time ON quota_events(occurred_at);
PRAGMA user_version=1;
