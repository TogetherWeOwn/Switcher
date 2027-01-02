mod accounts;
mod management;
use crate::domain::*;
use crate::fs_util::{FileLock, O_NOFOLLOW};
use crate::launch_cache::{self, CachedLaunch, LaunchPayload, StampFiles};
use crate::policy::*;
use crate::sqlite::{self, Connection};
use std::collections::BTreeMap;
use std::fs::{DirBuilder, OpenOptions, Permissions};
use std::os::unix::fs::{DirBuilderExt, OpenOptionsExt, PermissionsExt};
use std::{fmt, io, path::Path};

pub type Result<T> = std::result::Result<T, StateError>;

#[derive(Debug)]
pub enum StateError {
    Conflict {
        expected: Revision,
        actual: Revision,
    },
    WriterBusy,
    NotFound,
    Invalid(&'static str),
    Sqlite(String),
    Io(io::Error),
}

impl fmt::Display for StateError {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self {
            Self::Conflict { expected, actual } => {
                write!(f, "expected revision {}, found {}", expected.0, actual.0)
            }
            Self::WriterBusy => f.write_str("another writer holds the database"),
            Self::NotFound => f.write_str("record not found"),
            Self::Invalid(msg) => f.write_str(msg),
            Self::Sqlite(msg) => f.write_str(msg),
            Self::Io(e) => e.fmt(f),
        }
    }
}
impl std::error::Error for StateError {}
impl From<io::Error> for StateError {
    fn from(e: io::Error) -> Self {
        Self::Io(e)
    }
}
impl From<&'static str> for StateError {
    fn from(e: &'static str) -> Self {
        Self::Invalid(e)
    }
}

fn val(v: impl ToString) -> Option<String> {
    Some(v.to_string())
}
fn flag(b: bool) -> Option<String> {
    val(u8::from(b))
}
fn time(t: Option<Timestamp>) -> Option<String> {
    t.map(|x| x.0.to_string())
}

pub const BOOLEAN_SETTINGS: [&str; 7] = [
    PublicSetting::MergeAccounts.as_str(),
    PublicSetting::CompactAccounts.as_str(),
    PublicSetting::MenuUsageBars.as_str(),
    PublicSetting::AntigravityOtherModels.as_str(),
    PublicSetting::ResetNotifications.as_str(),
    PublicSetting::AutoUseReset.as_str(),
    PublicSetting::AutoSwitchClaude.as_str(),
];

fn settings(db: &Connection) -> Result<BTreeMap<String, String>> {
    db.query("SELECT key,value FROM settings", &[])?
        .into_iter()
        .map(|r| Ok((r.required(0)?.to_owned(), r.required(1)?.to_owned())))
        .collect()
}

fn reconcile_registry(db: &Connection) -> Result<()> {
    for p in Provider::ALL {
        db.execute(
            "INSERT OR IGNORE INTO providers(provider,sort_order)
             VALUES(?,(SELECT coalesce(max(sort_order)+1,0) FROM providers))",
            &[val(p.as_str())],
        )?;
    }
    for setting in PublicSetting::ALL {
        db.execute(
            "INSERT OR IGNORE INTO settings VALUES(?,'false')",
            &[val(setting.as_str())],
        )?;
    }
    Ok(())
}

fn migrate(db: &Connection) -> Result<()> {
    match db.one("PRAGMA user_version", &[])?.number::<i64>(0)? {
        1 => return reconcile_registry(db),
        0 => (),
        _ => return Err(StateError::Invalid("unsupported schema version")),
    }
    for sql in include_str!("schema.sql")
        .split(';')
        .filter(|s| !s.trim().is_empty())
    {
        db.query(sql, &[])?;
    }
    reconcile_registry(db)
}

fn next_global_generation(db: &Connection) -> Result<Revision> {
    Ok(Revision(
        db.one("UPDATE generation SET value=value+1 RETURNING value", &[])?
            .number(0)?,
    ))
}

fn bump(db: &Connection, p: Provider) -> Result<()> {
    db.execute(
        "UPDATE providers SET revision=revision+1 WHERE provider=?",
        &[val(p.as_str())],
    )?;
    Ok(())
}

struct Writer {
    // Drop the SQLite connection before releasing the stamp descriptors.
    db: Connection,
    stamp_files: StampFiles,
}

impl Writer {
    fn checkpoint_launch_payload(&mut self, path: &Path) -> Option<LaunchPayload> {
        // The cache is optional. Never wait for readers during shutdown.
        self.db.query("PRAGMA busy_timeout=0", &[]).ok()?;
        let row = self.db.one("PRAGMA wal_checkpoint(TRUNCATE)", &[]).ok()?;
        let busy = row.number::<u32>(0).ok()?;
        let log = row.number::<u32>(1).ok()?;
        let checkpointed = row.number::<u32>(2).ok()?;
        if busy != 0 || log != checkpointed {
            return None;
        }

        // Exclude external SQLite writers while pairing the selection and stamp.
        // A commit since TRUNCATE must also leave the WAL empty to qualify.
        self.db
            .transaction(true, |db| {
                Ok(launch_payload(db)
                    .and_then(|payload| payload.before_close(path, &self.stamp_files)))
            })
            .ok()?
    }
}

pub struct StateStore {
    path: std::path::PathBuf,
    writer: Option<Writer>,
    _writer_lock: FileLock,
}

impl StateStore {
    pub fn open(path: impl AsRef<Path>) -> Result<Self> {
        let path = path.as_ref();
        if let Some(parent) = path.parent() {
            DirBuilder::new()
                .recursive(true)
                .mode(0o700)
                .create(parent)?;
        }
        let lock =
            FileLock::try_lock_exclusive_file(&path.with_added_extension("lock")).map_err(|e| {
                match e {
                    std::fs::TryLockError::WouldBlock => StateError::WriterBusy,
                    std::fs::TryLockError::Error(e) => StateError::Io(e),
                }
            })?;
        let file = OpenOptions::new()
            .read(true)
            .write(true)
            .create(true)
            .truncate(false)
            .mode(0o600)
            .custom_flags(O_NOFOLLOW)
            .open(path)?;
        file.set_permissions(Permissions::from_mode(0o600))?;
        let mut db = Connection::open(path, false)?;
        if db.one("PRAGMA journal_mode=WAL", &[])?.required(0)? != "wal" {
            return Err(StateError::Invalid("WAL unavailable"));
        }
        db.query("PRAGMA foreign_keys=ON", &[])?;
        db.transaction(true, migrate)?;
        // A newly migrated user_version may still be visible only in the WAL.
        let _ = db.query("PRAGMA wal_checkpoint(PASSIVE)", &[]);
        let store = Self {
            writer: Some(Writer {
                db,
                stamp_files: StampFiles::writer(file, path),
            }),
            path: path.into(),
            _writer_lock: lock,
        };
        store.refresh_launch_cache();
        Ok(store)
    }

    fn db(&self) -> &Connection {
        &self
            .writer
            .as_ref()
            .expect("writer is present until drop")
            .db
    }

    fn db_mut(&mut self) -> &mut Connection {
        &mut self
            .writer
            .as_mut()
            .expect("writer is present until drop")
            .db
    }

    fn refresh_launch_cache(&self) {
        let writer = self.writer.as_ref().expect("writer is present until drop");
        if LaunchPayload::refresh(&self.path, &writer.stamp_files, || {
            launch_payload(&writer.db)
        })
        .is_none()
        {
            launch_cache::invalidate(&self.path);
        }
    }

    fn write<T>(&mut self, action: impl FnOnce(&Connection) -> Result<T>) -> Result<T> {
        let result = self.db_mut().transaction(true, action)?;
        self.refresh_launch_cache();
        Ok(result)
    }

    pub fn path(&self) -> &Path {
        &self.path
    }
    pub fn binding(&self, id: &AccountId) -> Result<Option<String>> {
        Ok(self
            .db()
            .one(
                "SELECT binding_ref FROM accounts WHERE account_id=?",
                &[val(id.as_str())],
            )?
            .text(0)
            .map(String::from))
    }

    pub fn get_settings(&self) -> Result<BTreeMap<String, String>> {
        settings(self.db())
    }

    pub fn set_setting(&mut self, key: &str, value: impl ToString) -> Result<()> {
        self.set_settings(&[(key, value.to_string())])
    }

    pub fn load_provider_state(&mut self, p: Provider) -> Result<ProviderPolicyState> {
        self.db_mut().transaction(false, |db| accounts::load(db, p))
    }

    pub fn remove_account(
        &mut self,
        id: &AccountId,
        now: Timestamp,
        ends: &LocalDayEnds,
    ) -> Result<()> {
        self.change_status(id, None, now, ends)
    }

    pub fn set_inactive(
        &mut self,
        id: &AccountId,
        inactive: bool,
        now: Timestamp,
        ends: &LocalDayEnds,
    ) -> Result<()> {
        self.change_status(id, Some(inactive), now, ends)
    }

    fn change_status(
        &mut self,
        id: &AccountId,
        inactive: Option<bool>,
        now: Timestamp,
        ends: &LocalDayEnds,
    ) -> Result<()> {
        self.write(|db| {
            let row = db.one(
                "SELECT provider,inactive FROM accounts WHERE account_id=?",
                &[val(id.as_str())],
            )?;
            let p: Provider = row.required(0)?.parse()?;
            if inactive == Some(row.flag(1)?) {
                return Ok(());
            }
            let state = accounts::load(db, p)?;
            if state.active.as_ref() == Some(id) {
                let next = if p == Provider::Antigravity {
                    None
                } else {
                    select_failover(&state, Some(id), now, ends).next
                };
                db.execute(
                    "UPDATE providers SET active_account_id=?,hand_picked_account_id=NULL
                    WHERE provider=?",
                    &[next.map(|id| id.as_str().to_owned()), val(p.as_str())],
                )?;
            }
            if let Some(inactive) = inactive {
                db.execute(
                    "UPDATE accounts SET inactive=?, account_revision=?,manual_hold_until=NULL,
                    last_success_at=CASE WHEN ?1='0' THEN NULL ELSE last_success_at END
                    WHERE account_id=?",
                    &[
                        flag(inactive),
                        val(next_global_generation(db)?.0),
                        val(id.as_str()),
                    ],
                )?;
            } else {
                db.execute(
                    "DELETE FROM accounts WHERE account_id=?",
                    &[val(id.as_str())],
                )?;
            }
            bump(db, p)
        })
    }

    pub fn commit_selection(
        &mut self,
        p: Provider,
        expected: Revision,
        next: &AccountId,
        intent: SelectionIntent,
    ) -> Result<Revision> {
        let (hand_pick, manual_hold_until) = match intent {
            SelectionIntent::Manual { hold_until } => (true, hold_until),
            SelectionIntent::Automatic => (false, None),
        };
        self.write(|db| {
            let current = check_revision(db, p, expected)?;
            if current.active.as_ref() == Some(next)
                && current.hand_picked.is_some() == hand_pick
                && current.manual_hold_until == manual_hold_until
            {
                return Ok(expected);
            }
            select(db, p, expected, next, hand_pick, manual_hold_until)
        })
    }

    pub fn commit_auto_switch(
        &mut self,
        p: Provider,
        expected: Revision,
        next: &AccountId,
        cooldown_until: Timestamp,
    ) -> Result<Revision> {
        self.write(|db| {
            let previous = check_revision(db, p, expected)?.active;
            let revision = select(db, p, expected, next, false, None)?;
            if let Some(from) = previous.filter(|from| from != next) {
                db.execute(
                    "UPDATE accounts SET auto_switch_cooldown_until=? WHERE account_id=?",
                    &[val(cooldown_until.0), val(from.as_str())],
                )?;
            }
            Ok(revision)
        })
    }
}

impl Drop for StateStore {
    fn drop(&mut self) {
        let payload = self
            .writer
            .as_mut()
            .and_then(|writer| writer.checkpoint_launch_payload(&self.path));
        drop(self.writer.take());
        if payload
            .and_then(|payload| payload.after_close(&self.path))
            .is_none()
        {
            launch_cache::invalidate(&self.path);
        }
    }
}

fn check_revision(db: &Connection, p: Provider, expected: Revision) -> Result<SelectionSnapshot> {
    let current = snapshot(db, p)?;
    if current.revision != expected {
        return Err(StateError::Conflict {
            expected,
            actual: current.revision,
        });
    }
    Ok(current)
}

fn select(
    db: &Connection,
    p: Provider,
    expected: Revision,
    next: &AccountId,
    hand: bool,
    hold: Option<Timestamp>,
) -> Result<Revision> {
    if !hand && p == Provider::Antigravity {
        return Err(StateError::Invalid("Antigravity is manual only"));
    }
    db.one(
        "SELECT 1 FROM accounts WHERE provider=? AND account_id=?
        AND inactive=0 AND needs_relogin=0 AND binding_ref IS NOT NULL",
        &[val(p.as_str()), val(next.as_str())],
    )?;
    let changed = db.execute(
        "UPDATE providers SET active_account_id=?1,hand_picked_account_id=?2,revision=revision+1
        WHERE provider=?3 AND revision=?4",
        &[
            val(next.as_str()),
            hand.then(|| next.as_str().to_owned()),
            val(p.as_str()),
            val(expected.0),
        ],
    )?;
    if changed == 0 {
        return Err(StateError::Conflict {
            expected,
            actual: snapshot(db, p)?.revision,
        });
    }
    db.execute(
        "UPDATE accounts SET account_revision=?,
        manual_hold_until=CASE WHEN account_id=? THEN ? END
        WHERE provider=?",
        &[
            val(next_global_generation(db)?.0),
            val(next.as_str()),
            time(hold),
            val(p.as_str()),
        ],
    )?;
    Ok(Revision(expected.0 + 1))
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub struct SelectionSnapshot {
    pub provider: Provider,
    pub active: Option<AccountId>,
    pub hand_picked: Option<AccountId>,
    pub revision: Revision,
    pub binding_ref: Option<String>,
    pub native_account_id: Option<String>,
    pub manual_hold_until: Option<Timestamp>,
}

fn snapshot(db: &Connection, p: Provider) -> Result<SelectionSnapshot> {
    let row = db.one(
        "SELECT p.active_account_id,p.hand_picked_account_id,p.revision,
        a.binding_ref,a.native_account_id,a.manual_hold_until
        FROM providers p LEFT JOIN accounts a
        ON p.provider=a.provider AND p.active_account_id=a.account_id
        WHERE p.provider=?",
        &[val(p.as_str())],
    )?;
    selection_from_row(&row, p)
}

fn selection_from_row(row: &sqlite::Row, p: Provider) -> Result<SelectionSnapshot> {
    if row.text(0).is_some() && row.text(3).is_none() {
        return Err(StateError::Invalid("missing selection binding"));
    }
    Ok(SelectionSnapshot {
        provider: p,
        active: row.text(0).map(AccountId::new).transpose()?,
        hand_picked: row.text(1).map(AccountId::new).transpose()?,
        revision: Revision(row.number(2)?),
        binding_ref: row.text(3).map(String::from),
        native_account_id: row.text(4).map(String::from),
        manual_hold_until: row.optional(5, |r, i| r.number(i).map(Timestamp))?,
    })
}

/// Consistent launch view for the transparent shim.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct LaunchSnapshot {
    pub handed_back: bool,
    pub codex_managed: bool,
    pub agy_mode: AntigravityMode,
    pub selection: SelectionSnapshot,
}

const LAUNCH_QUERY: &str = "SELECT p.active_account_id,p.hand_picked_account_id,p.revision,
            a.binding_ref,a.native_account_id,a.manual_hold_until,
            (SELECT value FROM settings WHERE key='handed_back'),
            (SELECT value FROM settings WHERE key='codex.managed'),
            (SELECT value FROM settings WHERE key='agy.mode'), p.provider
            FROM providers p LEFT JOIN accounts a
            ON p.provider=a.provider AND p.active_account_id=a.account_id";

fn launch_flags(row: &sqlite::Row) -> (bool, bool, AntigravityMode) {
    (
        row.text(6) == Some("true"),
        row.text(7) != Some("false"),
        AntigravityMode::from_setting(row.text(8)),
    )
}

fn launch_payload(db: &Connection) -> Option<LaunchPayload> {
    let rows = db.query(LAUNCH_QUERY, &[]).ok()?;
    let (handed_back, codex_managed, agy_mode) = launch_flags(rows.first()?);
    let slots = Provider::ALL.map(|p| {
        let row = rows.iter().find(|r| r.text(9) == Some(p.as_str()))?;
        let selection = selection_from_row(row, p).ok()?;
        match selection.active {
            None => Some(CachedLaunch::Passthrough),
            Some(id) => CachedLaunch::from_binding(p, &id, selection.binding_ref.as_deref()?),
        }
    });
    LaunchPayload::new(
        [handed_back, codex_managed, agy_mode.allows_multi_switch()],
        slots,
    )
}

pub struct SnapshotReader(Connection);

impl SnapshotReader {
    pub fn setting(&self, key: &str) -> Result<Option<String>> {
        Ok(self
            .0
            .query("SELECT value FROM settings WHERE key=?", &[val(key)])?
            .first()
            .and_then(|r| r.text(0))
            .map(String::from))
    }
    pub fn open(path: impl AsRef<Path>) -> Result<Self> {
        let db = Connection::open(path.as_ref(), true)?;
        if db.one("PRAGMA user_version", &[])?.number::<i64>(0)? != 1 {
            return Err(StateError::Invalid("unsupported schema version"));
        }
        Ok(Self(db))
    }

    pub fn read_selection(&mut self, p: Provider) -> Result<SelectionSnapshot> {
        self.0.transaction(false, |db| snapshot(db, p))
    }

    /// One SQLite statement keeps routing flags and the selection in the same snapshot.
    pub fn read_launch_snapshot(&mut self, p: Provider) -> Result<LaunchSnapshot> {
        let row = self.0.one(
            &format!("{LAUNCH_QUERY} WHERE p.provider=?"),
            &[val(p.as_str())],
        )?;
        let (handed_back, codex_managed, agy_mode) = launch_flags(&row);
        Ok(LaunchSnapshot {
            handed_back,
            codex_managed,
            agy_mode,
            selection: selection_from_row(&row, p)?,
        })
    }
}
