//! Small synchronous adapter for bundled SQLite via `libsqlite3-sys`.
use crate::{Error, Result};
use libsqlite3_sys as ffi;
use std::ffi::{c_int, CStr, CString};
use std::os::unix::ffi::OsStrExt;
use std::path::Path;
use std::ptr;

const ROW: c_int = ffi::SQLITE_ROW;
const DONE: c_int = ffi::SQLITE_DONE;

pub struct Connection(*mut ffi::sqlite3);
struct Statement(*mut ffi::sqlite3_stmt);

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
        self.text(i).ok_or(Error::Invalid("unexpected NULL"))
    }
    pub fn number<T: std::str::FromStr>(&self, i: usize) -> Result<T> {
        self.required(i)?
            .parse()
            .map_err(|_| Error::Invalid("invalid numeric field"))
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
    pub fn open(path: &Path) -> Result<Self> {
        let path = CString::new(path.as_os_str().as_bytes())
            .map_err(|_| Error::Invalid("invalid database path"))?;
        let mut db = ptr::null_mut();
        // SAFETY: The path is NUL-terminated and the output pointer is writable.
        let rc = unsafe {
            ffi::sqlite3_open_v2(
                path.as_ptr(),
                &mut db,
                ffi::SQLITE_OPEN_READWRITE | ffi::SQLITE_OPEN_NOFOLLOW,
                ptr::null(),
            )
        };
        if db.is_null() {
            return Err(Error::Database("cannot allocate connection".into()));
        }
        let db = Self(db);
        db.check(rc)?;
        db.query("PRAGMA busy_timeout = 5000", &[])?;
        Ok(db)
    }

    fn check(&self, rc: c_int) -> Result<()> {
        if rc == 0 {
            return Ok(());
        }
        // SAFETY: The connection owns the message until the next SQLite call.
        let message = unsafe { CStr::from_ptr(ffi::sqlite3_errmsg(self.0)) };
        Err(Error::Database(message.to_string_lossy().into_owned()))
    }

    pub fn query(&self, sql: &str, params: &[Option<String>]) -> Result<Vec<Row>> {
        let mut rows = Vec::new();
        self.visit(sql, params, |row| {
            rows.push(row);
            Ok(())
        })?;
        Ok(rows)
    }

    pub fn visit(
        &self,
        sql: &str,
        params: &[Option<String>],
        mut on_row: impl FnMut(Row) -> Result<()>,
    ) -> Result<()> {
        let sql = CString::new(sql).map_err(|_| Error::Invalid("invalid SQL"))?;
        let mut stmt = ptr::null_mut();
        // SAFETY: SQL is terminated, the connection is live and stmt is an out parameter.
        self.check(unsafe {
            ffi::sqlite3_prepare_v2(self.0, sql.as_ptr(), -1, &mut stmt, ptr::null_mut())
        })?;
        if stmt.is_null() {
            return Err(Error::Invalid("empty SQL"));
        }
        let stmt = Statement(stmt);
        // SAFETY: stmt is live throughout. Bound strings are borrowed from params
        // through finalization (SQLITE_STATIC). Column data is copied before stepping.
        unsafe {
            if ffi::sqlite3_bind_parameter_count(stmt.0) as usize != params.len() {
                return Err(Error::Invalid("parameter count"));
            }
            for (i, value) in params.iter().enumerate() {
                if let Some(text) = value {
                    let len = text
                        .len()
                        .try_into()
                        .map_err(|_| Error::Invalid("value too long"))?;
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
                                return Err(Error::Database("column conversion failed".into()));
                            }
                            let bytes = std::slice::from_raw_parts(
                                p.cast::<u8>(),
                                ffi::sqlite3_column_bytes(stmt.0, i) as usize,
                            );
                            row.push(Some(
                                std::str::from_utf8(bytes)
                                    .map_err(|_| Error::Invalid("invalid UTF-8"))?
                                    .to_owned(),
                            ));
                        }
                        on_row(Row(row))?;
                    }
                    rc => self.check(rc)?,
                }
            }
        }
        Ok(())
    }

    pub fn one(&self, sql: &str, params: &[Option<String>]) -> Result<Row> {
        self.query(sql, params)?
            .pop()
            .ok_or(Error::Invalid("missing database row"))
    }

    pub fn execute(&self, sql: &str, params: &[Option<String>]) -> Result<usize> {
        self.query(sql, params)?;
        // SAFETY: Only this connection has executed the preceding statement.
        Ok(unsafe { ffi::sqlite3_changes(self.0) } as usize)
    }

    pub fn transaction<T>(&mut self, action: impl FnOnce(&Self) -> Result<T>) -> Result<T> {
        self.run_transaction("BEGIN IMMEDIATE", action)
    }

    pub fn snapshot<T>(&self, action: impl FnOnce() -> Result<T>) -> Result<T> {
        self.run_transaction("BEGIN", |_| action())
    }

    fn run_transaction<T>(
        &self,
        begin: &str,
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
        self.query(begin, &[])?;
        let mut guard = Rollback(Some(self));
        let result = action(self)?;
        self.query("COMMIT", &[])?;
        guard.0 = None;
        Ok(result)
    }
}
