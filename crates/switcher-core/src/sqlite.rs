use crate::{Result, StateError};
use libsqlite3_sys as ffi;
use std::ffi::{c_int, CStr, CString};
use std::os::unix::ffi::OsStrExt;
use std::path::Path;
use std::ptr;

const ROW: c_int = ffi::SQLITE_ROW;
const DONE: c_int = ffi::SQLITE_DONE;

pub struct Connection(*mut ffi::sqlite3);
struct Statement(*mut ffi::sqlite3_stmt);

// SAFETY: Connection uniquely owns a bundled, serialized-mode SQLite handle and never lets a
// prepared Statement escape its synchronous call. Transferring unique ownership across threads
// is safe; concurrent shared access is prevented because Connection is not Sync.
unsafe impl Send for Connection {}

impl Drop for Connection {
    fn drop(&mut self) {
        // SAFETY: All statements are local to query and have already been finalized.
        unsafe {
            ffi::sqlite3_close(self.0);
        }
    }
}

impl Drop for Statement {
    fn drop(&mut self) {
        // SAFETY: This is the unique owner of a successfully prepared statement.
        unsafe {
            ffi::sqlite3_finalize(self.0);
        }
    }
}

pub struct Row(Vec<Option<String>>);

impl Row {
    pub fn text(&self, i: usize) -> Option<&str> {
        self.0[i].as_deref()
    }
    pub fn required(&self, i: usize) -> Result<&str> {
        self.text(i).ok_or(StateError::Invalid("unexpected NULL"))
    }
    pub fn number<T: std::str::FromStr>(&self, i: usize) -> Result<T> {
        self.required(i)?
            .parse()
            .map_err(|_| StateError::Invalid("invalid numeric field"))
    }
    pub fn flag(&self, i: usize) -> Result<bool> {
        match self.required(i)? {
            "1" => Ok(true),
            "0" => Ok(false),
            _ => Err(StateError::Invalid("invalid boolean")),
        }
    }
    pub fn optional<T>(
        &self,
        i: usize,
        parse: impl FnOnce(&Self, usize) -> Result<T>,
    ) -> Result<Option<T>> {
        self.text(i).map(|_| parse(self, i)).transpose()
    }
}

impl Connection {
    pub fn open(path: &Path, read_only: bool) -> Result<Self> {
        let path = CString::new(path.as_os_str().as_bytes())
            .map_err(|_| StateError::Invalid("invalid database path"))?;
        let flags = if read_only {
            ffi::SQLITE_OPEN_READONLY
        } else {
            ffi::SQLITE_OPEN_READWRITE
        };
        let mut db = ptr::null_mut();
        // SAFETY: The path is NUL-terminated and the output pointer is writable.
        let rc = unsafe {
            ffi::sqlite3_open_v2(
                path.as_ptr(),
                &mut db,
                flags | ffi::SQLITE_OPEN_NOFOLLOW,
                ptr::null(),
            )
        };
        if db.is_null() {
            return Err(StateError::Sqlite("cannot allocate connection".into()));
        }
        let db = Self(db);
        db.check(rc)?;
        // SAFETY: db uniquely owns the successfully opened SQLite connection.
        db.check(unsafe { ffi::sqlite3_busy_timeout(db.0, 5000) })?;
        Ok(db)
    }

    fn check(&self, rc: c_int) -> Result<()> {
        if rc == 0 {
            return Ok(());
        }
        // SAFETY: The connection owns the message until the next SQLite call.
        let message = unsafe { CStr::from_ptr(ffi::sqlite3_errmsg(self.0)) };
        Err(StateError::Sqlite(message.to_string_lossy().into_owned()))
    }

    pub fn query(&self, sql: &str, params: &[Option<String>]) -> Result<Vec<Row>> {
        let sql = CString::new(sql).map_err(|_| StateError::Invalid("invalid SQL"))?;
        let mut stmt = ptr::null_mut();
        // SAFETY: SQL is terminated, the connection is live and stmt is an out parameter.
        self.check(unsafe {
            ffi::sqlite3_prepare_v2(self.0, sql.as_ptr(), -1, &mut stmt, ptr::null_mut())
        })?;
        if stmt.is_null() {
            return Err(StateError::Invalid("empty SQL"));
        }
        let stmt = Statement(stmt);
        let mut rows = Vec::new();
        // SAFETY: stmt is live throughout. Bound strings are borrowed from params
        // through finalization (SQLITE_STATIC). Column data is copied before stepping.
        unsafe {
            if ffi::sqlite3_bind_parameter_count(stmt.0) as usize != params.len() {
                return Err(StateError::Invalid("parameter count"));
            }
            for (i, value) in params.iter().enumerate() {
                if let Some(text) = value {
                    let len = text
                        .len()
                        .try_into()
                        .map_err(|_| StateError::Invalid("value too long"))?;
                    self.check(ffi::sqlite3_bind_text(
                        stmt.0,
                        i as c_int + 1,
                        text.as_ptr().cast(),
                        len,
                        None,
                    ))?;
                }
            }
            loop {
                match ffi::sqlite3_step(stmt.0) {
                    DONE => break,
                    ROW => {
                        let mut row = Vec::new();
                        for i in 0..ffi::sqlite3_column_count(stmt.0) {
                            if ffi::sqlite3_column_type(stmt.0, i) == ffi::SQLITE_NULL {
                                row.push(None);
                                continue;
                            }
                            let p = ffi::sqlite3_column_text(stmt.0, i);
                            if p.is_null() {
                                return Err(StateError::Sqlite("column conversion failed".into()));
                            }
                            let bytes = std::slice::from_raw_parts(
                                p.cast::<u8>(),
                                ffi::sqlite3_column_bytes(stmt.0, i) as usize,
                            );
                            row.push(Some(
                                std::str::from_utf8(bytes)
                                    .map_err(|_| StateError::Invalid("invalid UTF-8"))?
                                    .to_owned(),
                            ));
                        }
                        rows.push(Row(row));
                    }
                    rc => self.check(rc)?,
                }
            }
        }
        Ok(rows)
    }

    pub fn one(&self, sql: &str, params: &[Option<String>]) -> Result<Row> {
        self.query(sql, params)?.pop().ok_or(StateError::NotFound)
    }

    pub fn execute(&self, sql: &str, params: &[Option<String>]) -> Result<usize> {
        self.query(sql, params)?;
        // SAFETY: Only this connection has executed the preceding statement.
        Ok(unsafe { ffi::sqlite3_changes(self.0) } as usize)
    }

    pub fn transaction<T>(
        &mut self,
        write: bool,
        action: impl FnOnce(&Self) -> Result<T>,
    ) -> Result<T> {
        struct Rollback<'a>(Option<&'a Connection>);
        impl Drop for Rollback<'_> {
            fn drop(&mut self) {
                if let Some(db) = self.0 {
                    let _ = db.query("ROLLBACK", &[]);
                }
            }
        }
        self.query(if write { "BEGIN IMMEDIATE" } else { "BEGIN" }, &[])?;
        let mut guard = Rollback(Some(self));
        let result = action(self)?;
        self.query("COMMIT", &[])?;
        guard.0 = None;
        Ok(result)
    }
}
