use crate::logs::{self, Record, ScanState};
use crate::sqlite::{Connection, Row};
use crate::{Error, Result};
use std::fs::{self, File, OpenOptions};
use std::io::{BufRead, BufReader, Read, Seek, SeekFrom};
use std::num::NonZeroUsize;
use std::os::unix::fs::{MetadataExt, OpenOptionsExt, PermissionsExt};
use std::path::{Path, PathBuf};
use switcher_domain::Provider;

const MAX_LINE: usize = 8 * 1024 * 1024;
const BATCH_LINES: NonZeroUsize = NonZeroUsize::new(256).unwrap();
const GUARD_BYTES: u64 = 256;
const APPLICATION_ID: u32 = 0x5357_5553;

/// A supported harness's local log directory.
#[derive(Clone, Debug)]
pub struct LogSource {
    pub provider: Provider,
    pub directory: PathBuf,
}

impl LogSource {
    /// Resolve the native harness locations. Explicit sources can also be supplied.
    pub fn from_home(home: &Path) -> Vec<Self> {
        [
            (Provider::Codex, "CODEX_HOME", ".codex", "sessions"),
            (Provider::Claude, "CLAUDE_CONFIG_DIR", ".claude", "projects"),
            (Provider::Grok, "GROK_HOME", ".grok", "sessions"),
        ]
        .into_iter()
        .map(|(provider, variable, fallback, directory)| Self {
            provider,
            directory: std::env::var_os(variable)
                .filter(|value| !value.is_empty())
                .map(PathBuf::from)
                .unwrap_or_else(|| home.join(fallback))
                .join(directory),
        })
        .collect()
    }
}

#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub struct ImportProgress {
    /// Complete lines processed, including lines with no usage metadata.
    pub scanned_lines: usize,
    pub added_records: usize,
    /// Reached the end of the snapshot or an incomplete final line.
    pub caught_up: bool,
}

impl ImportProgress {
    fn merge(&mut self, step: Self) {
        self.scanned_lines += step.scanned_lines;
        self.added_records += step.added_records;
        self.caught_up = step.caught_up;
    }
}

pub struct Archive(pub(crate) Connection);

pub(crate) fn val(value: impl ToString) -> Option<String> {
    Some(value.to_string())
}

impl Archive {
    /// Opens a standalone database. The parent directory must already exist.
    pub fn open(path: impl AsRef<Path>) -> Result<Self> {
        let path = path.as_ref();
        let file = OpenOptions::new()
            .create(true)
            .write(true)
            .truncate(false)
            .mode(0o600)
            .custom_flags(libc::O_NOFOLLOW | libc::O_NONBLOCK)
            .open(path)?;
        if !file.metadata()?.is_file() {
            return Err(Error::Invalid("usage archive must be a regular file"));
        }
        file.set_permissions(fs::Permissions::from_mode(0o600))?;
        let mut db = Connection::open(path)?;
        db.transaction(|db| {
            let application = db.one("PRAGMA application_id", &[])?.number::<u32>(0)?;
            let version = db.one("PRAGMA user_version", &[])?.number::<u32>(0)?;
            match (application, version) {
                (APPLICATION_ID, 1) => return Ok(()),
                (0, 0) => (),
                _ => return Err(Error::Invalid("unsupported usage archive schema")),
            }
            for sql in include_str!("schema.sql")
                .split(';')
                .filter(|sql| !sql.trim().is_empty())
            {
                db.query(sql, &[])?;
            }
            db.query(&format!("PRAGMA application_id={APPLICATION_ID}"), &[])?;
            Ok(())
        })?;
        if db.one("PRAGMA journal_mode=WAL", &[])?.required(0)? != "wal" {
            return Err(Error::Invalid("WAL unavailable"));
        }
        Ok(Self(db))
    }

    /// Imports an existing directory tree. A missing harness directory is empty.
    pub fn import_source(&mut self, computer: &str, source: &LogSource) -> Result<ImportProgress> {
        validate(computer, source.provider)?;
        let mut result = ImportProgress {
            caught_up: true,
            ..ImportProgress::default()
        };
        let mut directories = vec![source.directory.clone()];
        while let Some(directory) = directories.pop() {
            let entries = match fs::read_dir(&directory) {
                Ok(entries) => entries,
                Err(error) if error.kind() == std::io::ErrorKind::NotFound => continue,
                Err(error) => return Err(error.into()),
            };
            for entry in entries {
                let entry = entry?;
                let kind = entry.file_type()?;
                if kind.is_dir() {
                    directories.push(entry.path());
                } else if kind.is_file() {
                    let path = entry.path();
                    let accepted = if source.provider == Provider::Grok {
                        entry.file_name() == "updates.jsonl"
                    } else {
                        path.extension().is_some_and(|ext| ext == "jsonl")
                    };
                    if accepted {
                        match self.import_file(computer, source.provider, &path) {
                            Ok(progress) => result.merge(progress),
                            Err(Error::Io(error))
                                if error.kind() == std::io::ErrorKind::NotFound => {}
                            Err(error) => return Err(error),
                        }
                    }
                }
            }
        }
        Ok(result)
    }

    pub fn import_file(
        &mut self,
        computer: &str,
        provider: Provider,
        path: &Path,
    ) -> Result<ImportProgress> {
        validate(computer, provider)?;
        let mut file = open_log(path)?;
        let limit = file.metadata()?.len();
        let mut result = ImportProgress::default();
        while !result.caught_up {
            result.merge(self.batch(computer, provider, &mut file, limit, BATCH_LINES)?);
        }
        Ok(result)
    }

    /// Commits at most `budget` complete lines together with their checkpoint.
    pub fn import_step(
        &mut self,
        computer: &str,
        provider: Provider,
        path: &Path,
        budget: NonZeroUsize,
    ) -> Result<ImportProgress> {
        validate(computer, provider)?;
        let mut file = open_log(path)?;
        let limit = file.metadata()?.len();
        self.batch(computer, provider, &mut file, limit, budget)
    }

    fn batch(
        &mut self,
        computer: &str,
        provider: Provider,
        file: &mut File,
        limit: u64,
        budget: NonZeroUsize,
    ) -> Result<ImportProgress> {
        self.0.transaction(|db| {
            let meta = file.metadata()?;
            let limit = limit.min(meta.len());
            let modified = format!("{}:{}", meta.mtime(), meta.mtime_nsec());
            let stamp = format!("{modified}/{}:{}", meta.ctime(), meta.ctime_nsec());
            let key = [val(computer), val(provider.as_str()), val(meta.dev()), val(meta.ino())];
            let cached = db.query(
                "SELECT stamp,size,offset,caught_up,head,tail,parser FROM file_checkpoints
                 WHERE computer=? AND provider=? AND device=? AND inode=?", &key,
            )?.pop();
            let mut state = ScanState::default();
            let mut offset = 0;
            if let Some(row) = cached {
                let saved_size = row.number::<u64>(1)?;
                let saved_offset = row.number::<u64>(2)?;
                let saved_stamp = row.required(0)?;
                let unchanged = saved_stamp == stamp && saved_size == meta.len();
                let same_content_time = saved_stamp.split_once('/').is_some_and(|(mtime, _)| mtime == modified);
                if unchanged && row.number::<u8>(3)? == 1 && saved_size == limit {
                    return Ok(ImportProgress { caught_up: true, ..ImportProgress::default() });
                }
                if saved_offset <= limit && (same_content_time || meta.len() > saved_size)
                    && guards(file, saved_offset)? == (row.required(4)?.to_owned(), row.required(5)?.to_owned())
                {
                    offset = saved_offset;
                    state = serde_json::from_str(row.required(6)?)
                        .map_err(|_| Error::Invalid("invalid archived parser state"))?;
                }
            }
            let mut result = ImportProgress::default();
            file.seek(SeekFrom::Start(offset))?;
            let mut reader = BufReader::new((&mut *file).take(limit - offset));
            let mut line = Vec::new();
            while result.scanned_lines < budget.get() && offset < limit {
                let (length, complete) = read_line(&mut reader, &mut line)?;
                if !complete {
                    result.caught_up = true;
                    break;
                }
                offset += length;
                result.scanned_lines += 1;
                for record in logs::parse(&line, provider, &mut state) {
                    result.added_records += store(db, computer, provider, record)?;
                }
            }
            result.caught_up |= offset >= limit;
            let (head, tail) = guards(file, offset)?;
            let after = file.metadata()?;
            if after.len() < meta.len() || (after.len() == meta.len() &&
                (after.mtime(), after.mtime_nsec()) != (meta.mtime(), meta.mtime_nsec()))
            {
                return Err(Error::Invalid("log changed during import"));
            }
            let mut params = key.to_vec();
            params.extend([
                val(stamp), val(meta.len()), val(offset),
                val(u8::from(result.caught_up && limit == meta.len())), val(head), val(tail),
                val(serde_json::to_string(&state).map_err(|_| Error::Invalid("invalid parser state"))?),
            ]);
            db.execute(
                "INSERT INTO file_checkpoints VALUES(?,?,?,?,?,?,?,?,?,?,?)
                 ON CONFLICT(computer,provider,device,inode) DO UPDATE SET
                 stamp=excluded.stamp,size=excluded.size,offset=excluded.offset,
                 caught_up=excluded.caught_up,head=excluded.head,tail=excluded.tail,parser=excluded.parser",
                &params,
            )?;
            Ok(result)
        })
    }

    pub(crate) fn visit_records(
        &self,
        since: i64,
        until: i64,
        visit: impl FnMut(Row) -> Result<()>,
    ) -> Result<()> {
        self.0.visit(
            "SELECT computer,provider,session_key,second,model,input,cache_read,cache_write,output,
                    reasoning,reported_micros
             FROM usage_records WHERE second BETWEEN ? AND ?",
            &[val(since), val(until)],
            visit,
        )
    }
}

fn open_log(path: &Path) -> Result<File> {
    let file = OpenOptions::new()
        .read(true)
        .custom_flags(libc::O_NOFOLLOW | libc::O_NONBLOCK)
        .open(path)?;
    if !file.metadata()?.is_file() {
        return Err(Error::Invalid("usage log must be a regular file"));
    }
    Ok(file)
}

fn validate(computer: &str, provider: Provider) -> Result<()> {
    if computer.is_empty() || computer.len() > 128 || computer.chars().any(char::is_control) {
        return Err(Error::Invalid("invalid computer identifier"));
    }
    if !matches!(
        provider,
        Provider::Codex | Provider::Claude | Provider::Grok
    ) {
        return Err(Error::Invalid("provider has no supported session log"));
    }
    Ok(())
}

fn guards(file: &mut File, offset: u64) -> Result<(String, String)> {
    let size = offset.min(GUARD_BYTES);
    let mut buffer = vec![0; size as usize];
    file.seek(SeekFrom::Start(0))?;
    file.read_exact(&mut buffer)?;
    let head = logs::digest(&[&buffer]);
    file.seek(SeekFrom::Start(offset - size))?;
    file.read_exact(&mut buffer)?;
    Ok((head, logs::digest(&[&buffer])))
}

fn read_line(reader: &mut impl BufRead, line: &mut Vec<u8>) -> Result<(u64, bool)> {
    let mut length = 0;
    line.clear();
    loop {
        let buffer = reader.fill_buf()?;
        if buffer.is_empty() {
            return Ok((length, false));
        }
        let newline = buffer.iter().position(|&b| b == b'\n');
        let consumed = newline.map_or(buffer.len(), |i| i + 1);
        length += consumed as u64;
        if length <= MAX_LINE as u64 {
            line.extend_from_slice(&buffer[..consumed]);
        } else {
            line.clear();
        }
        reader.consume(consumed);
        if newline.is_some() {
            return Ok((length, true));
        }
    }
}

fn store(db: &Connection, computer: &str, provider: Provider, record: Record) -> Result<usize> {
    let t = record.tokens;
    db.execute(
        "INSERT INTO usage_records VALUES(?,?,?,?,?,?,?,?,?,?,?,?)
         ON CONFLICT(computer,provider,record_key) DO NOTHING",
        &[
            val(computer),
            val(provider.as_str()),
            val(record.key),
            record.session,
            val(record.second),
            val(record.model),
            val(t.input),
            val(t.cache_read),
            val(t.cache_write),
            val(t.output),
            val(t.reasoning),
            record.reported.and_then(|m| val(m.0)),
        ],
    )
}
