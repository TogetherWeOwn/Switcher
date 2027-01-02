//! Rebuildable v1 launch projection. All offsets are absolute, integers little-endian.
//! The database (including its WAL index) remains the authority on every launch.
#![forbid(unsafe_code)]

use crate::fs_util::atomic_write_cache;
use crate::{AccountBinding, AccountId, Provider};
use std::fs::{self, File, OpenOptions};
use std::io::{self, Read};
use std::os::unix::fs::{FileExt, MetadataExt, OpenOptionsExt};
use std::path::{Path, PathBuf};

const MAGIC: &[u8; 8] = b"SWLNCH01";
const FLAGS: usize = 176;
const SLOTS: usize = 180;
const POOL: usize = SLOTS + 8 * Provider::ALL.len();
const LIMIT: usize = 4096;
const _: () = assert!(POOL == 236);

#[derive(Debug, PartialEq, Eq)]
pub enum CachedLaunch {
    Passthrough,
    ProfileDir(PathBuf),
    ManagedHarness(AccountId),
}

fn valid_component(id: &AccountId) -> bool {
    !matches!(id.as_str(), "." | "..") && !id.as_str().contains('/')
}

impl CachedLaunch {
    pub(crate) fn from_binding(p: Provider, id: &AccountId, binding: &str) -> Option<Self> {
        match AccountBinding::parse(binding)? {
            AccountBinding::ProfileDir(path) if path.is_absolute() => Some(Self::ProfileDir(path)),
            AccountBinding::ManagedHarness {
                provider,
                id: bound,
            } if provider == p && bound == *id && valid_component(id) => {
                Some(Self::ManagedHarness(bound))
            }
            _ => None,
        }
    }
}

fn checksum(bytes: &[u8]) -> u32 {
    bytes.iter().fold(0x811c9dc5, |hash, &byte| {
        (hash ^ u32::from(byte)).wrapping_mul(0x01000193)
    })
}

fn sidecar(db: &Path, suffix: &str) -> PathBuf {
    let mut name = db.as_os_str().to_owned();
    name.push(suffix);
    name.into()
}

fn open(path: &Path) -> io::Result<File> {
    // O_NONBLOCK prevents a FIFO substituted for a regular file from hanging launch.
    OpenOptions::new()
        .read(true)
        .custom_flags(libc::O_NOFOLLOW | libc::O_CLOEXEC | libc::O_NONBLOCK)
        .open(path)
}

fn shm_header(file: &File) -> Option<[u8; 48]> {
    let mut bytes = [0; 96];
    file.read_exact_at(&mut bytes, 0).ok()?;
    let (first, second) = bytes.split_first_chunk::<48>()?;
    (first == second).then_some(*first)
}

// Keep the writer's descriptors open until SQLite closes. Closing an independent
// descriptor for either inode can release SQLite's process-wide POSIX locks.
pub(crate) struct StampFiles {
    db: File,
    shm: Option<File>,
}

// Leave the first 16 bytes free so the field offsets match the on-disk format.
struct DbStamp {
    bytes: [u8; FLAGS],
    owner: u32,
}

impl StampFiles {
    pub(crate) fn writer(db: File, path: &Path) -> Self {
        Self {
            db,
            shm: open(&sidecar(path, "-shm")).ok(),
        }
    }

    fn capture(&self, path: &Path) -> Option<DbStamp> {
        let meta = self.db.metadata().ok()?;
        if !meta.is_file() || meta.len() < 100 {
            return None;
        }
        let mut hdr = [0; 100];
        self.db.read_exact_at(&mut hdr, 0).ok()?;
        if &hdr[..16] != b"SQLite format 3\0" || hdr[60..64] != 1u32.to_be_bytes() {
            return None;
        }

        let mut stamp = [0; FLAGS];
        stamp[16..24].copy_from_slice(&meta.dev().to_le_bytes());
        stamp[24..32].copy_from_slice(&meta.ino().to_le_bytes());
        stamp[32..40].copy_from_slice(&meta.len().to_le_bytes());
        stamp[40..48].copy_from_slice(&meta.mtime().to_le_bytes());
        stamp[48..56].copy_from_slice(&meta.mtime_nsec().to_le_bytes());
        stamp[56..64].copy_from_slice(&meta.ctime().to_le_bytes());
        stamp[64..72].copy_from_slice(&meta.ctime_nsec().to_le_bytes());
        stamp[72..80].copy_from_slice(&hdr[24..32]);
        stamp[80..84].copy_from_slice(&hdr[40..44]);
        stamp[84..88].copy_from_slice(&hdr[60..64]);
        stamp[88..92].copy_from_slice(&hdr[92..96]);

        let wal = sidecar(path, "-wal").symlink_metadata();
        if let Some(shm) = &self.shm {
            let shm_meta = shm.metadata().ok()?;
            let wal = wal.ok()?;
            if !shm_meta.is_file() || shm_meta.len() < 96 || !wal.is_file() {
                return None;
            }
            stamp[100..104].copy_from_slice(&1u32.to_le_bytes());
            stamp[104..112].copy_from_slice(&wal.ino().to_le_bytes());
            stamp[112..120].copy_from_slice(&wal.len().to_le_bytes());
            stamp[120..128].copy_from_slice(&shm_meta.ino().to_le_bytes());
            stamp[128..176].copy_from_slice(&shm_header(shm)?);
        } else {
            match wal {
                Err(e) if e.kind() == io::ErrorKind::NotFound => (),
                Ok(m) if m.is_file() && m.len() == 0 => (),
                _ => return None,
            }
        }
        Some(DbStamp {
            bytes: stamp,
            owner: meta.uid(),
        })
    }
}

fn capture_stamp(db: &Path) -> Option<DbStamp> {
    let file = open(db).ok()?;
    let shm = match open(&sidecar(db, "-shm")) {
        Ok(file) => Some(file),
        Err(e) if e.kind() == io::ErrorKind::NotFound => None,
        _ => return None,
    };
    StampFiles { db: file, shm }.capture(db)
}

/// Pre-encoded flags, slots and string pool retained across the final checkpoint.
pub(crate) struct LaunchPayload(Vec<u8>);

impl LaunchPayload {
    pub(crate) fn new(flags: [bool; 3], slots: [Option<CachedLaunch>; 7]) -> Option<Self> {
        let mut bytes = vec![0; POOL];
        bytes[..8].copy_from_slice(MAGIC);
        bytes[FLAGS..FLAGS + 3].copy_from_slice(&flags.map(u8::from));
        for (i, slot) in slots.iter().enumerate() {
            let base = SLOTS + i * 8;
            let (kind, value) = match slot {
                Some(CachedLaunch::Passthrough) => continue,
                Some(CachedLaunch::ProfileDir(path)) => (1, path.to_str()?.as_bytes()),
                Some(CachedLaunch::ManagedHarness(id)) => (2, id.as_str().as_bytes()),
                None => {
                    bytes[base] = 3;
                    continue;
                }
            };
            let off = bytes.len();
            if value.len() >= LIMIT - off || value.contains(&0) {
                return None;
            }
            bytes[base] = kind;
            bytes[base + 2..base + 4].copy_from_slice(&(off as u16).to_le_bytes());
            bytes[base + 4..base + 6].copy_from_slice(&(value.len() as u16).to_le_bytes());
            bytes.extend_from_slice(value);
            bytes.push(0);
        }
        let len = bytes.len() as u32;
        bytes[8..12].copy_from_slice(&len.to_le_bytes());
        Some(Self(bytes))
    }

    fn write(&mut self, path: &Path, stamp: DbStamp) -> Option<()> {
        self.0[16..FLAGS].copy_from_slice(&stamp.bytes[16..]);
        let hash = checksum(&self.0[16..]);
        self.0[12..16].copy_from_slice(&hash.to_le_bytes());
        atomic_write_cache(&path.with_added_extension("launch"), &self.0).ok()
    }

    pub(crate) fn refresh(
        path: &Path,
        files: &StampFiles,
        load: impl FnOnce() -> Option<Self>,
    ) -> Option<Self> {
        // Stamp before reading the projection. A racing commit then invalidates
        // this stamp instead of authorizing old selections under a new stamp.
        files.shm.as_ref()?;
        let stamp = files.capture(path)?;
        let mut payload = load()?;
        if payload.write(path, stamp).is_none() {
            // Retain the projection so close can retry after a transient I/O failure.
            invalidate(path);
        }
        Some(payload)
    }

    pub(crate) fn after_close(&mut self, path: &Path, files: &StampFiles) -> Option<()> {
        let stamp = capture_stamp(path)?;
        // The old WAL index is still readable through our descriptor after unlink.
        // Never re-stamp stale data if an outside writer committed or replaced the DB.
        if self.0[16..32] != stamp.bytes[16..32]
            || self.0[128..176] != shm_header(files.shm.as_ref()?)?
            || (stamp.bytes[100] == 1 && self.0[100..176] != stamp.bytes[100..176])
        {
            return None;
        }
        self.write(path, stamp)
    }
}

pub(crate) fn invalidate(path: &Path) {
    let _ = fs::remove_file(path.with_added_extension("launch"));
}

/// Any miss delegates to SQLite, including bindings requiring a diagnostic.
pub fn read_launch_cache(db: &Path, p: Provider) -> Option<CachedLaunch> {
    let mut file = open(&db.with_added_extension("launch")).ok()?;
    let meta = file.metadata().ok()?;
    let len = usize::try_from(meta.len()).ok()?;
    if !meta.is_file() || meta.mode() & 0o022 != 0 || !(POOL..=LIMIT).contains(&len) {
        return None;
    }
    let mut buf = [0; LIMIT];
    let bytes = &mut buf[..len];
    file.read_exact(bytes).ok()?;
    if &bytes[..8] != MAGIC
        || bytes[8..12] != (len as u32).to_le_bytes()
        || bytes[12..16] != checksum(&bytes[16..]).to_le_bytes()
        || bytes[FLAGS..179].iter().any(|&v| v > 1)
        || bytes[179] != 0
    {
        return None;
    }
    let live = capture_stamp(db)?;
    if meta.uid() != live.owner || bytes[16..FLAGS] != live.bytes[16..] {
        return None;
    }
    if bytes[176] == 1
        || (p == Provider::Codex && bytes[177] == 0)
        || (p == Provider::Antigravity && bytes[178] == 0)
    {
        return Some(CachedLaunch::Passthrough);
    }
    let base = SLOTS + 8 * Provider::ALL.iter().position(|&provider| provider == p)?;
    let slot = &bytes[base..base + 8];
    if slot[1] != 0 || slot[6..8] != [0; 2] {
        return None;
    }
    let off = u16::from_le_bytes([slot[2], slot[3]]) as usize;
    let size = u16::from_le_bytes([slot[4], slot[5]]) as usize;
    if slot[0] == 0 && off == 0 && size == 0 {
        return Some(CachedLaunch::Passthrough);
    }
    if off < POOL || size == 0 || *bytes.get(off + size)? != 0 {
        return None;
    }
    let value = std::str::from_utf8(&bytes[off..off + size]).ok()?;
    match slot[0] {
        1 if !value.contains('\0') && Path::new(value).is_absolute() => {
            Some(CachedLaunch::ProfileDir(value.into()))
        }
        2 => {
            let id = AccountId::new(value).ok()?;
            valid_component(&id).then_some(CachedLaunch::ManagedHarness(id))
        }
        _ => None,
    }
}
