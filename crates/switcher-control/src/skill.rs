use super::*;
use sha2::{Digest, Sha256};
use std::fs;
use std::path::{Path, PathBuf};
use switcher_core::fs_util::{FileLock, StagedFile};

const SKILL: &[u8] = include_bytes!("../../../skill/SKILL.md");

fn hash(bytes: &[u8]) -> String {
    format!("{:x}\n", Sha256::digest(bytes))
}

pub(super) fn manage(action: &str, dir: Option<&str>) -> Result<Value> {
    let dir = match dir {
        Some(dir) if Path::new(dir).is_absolute() => PathBuf::from(dir),
        Some(_) => return Err("skill directory must be absolute".into()),
        None => std::env::var_os("HOME")
            .map(|h| PathBuf::from(h).join(".agents/skills/switcher"))
            .ok_or("specify a skill directory")?,
    };
    if !matches!(action, "inspect" | "install" | "remove") {
        return Err("expected install or remove".into());
    }
    if action == "install" {
        fs::create_dir_all(&dir)?;
    }
    let _lock = match FileLock::lock_exclusive_dir(&dir) {
        Ok(f) => f,
        Err(e) if e.kind() == io::ErrorKind::NotFound && action != "install" => {
            return Ok(json!({"dir": dir, "installed": false, "modified": false}));
        }
        Err(e) => return Err(e.into()),
    };
    let (file, marker) = (dir.join("SKILL.md"), dir.join(".switcher.sha256"));
    let meta = |p: &Path| match p.symlink_metadata() {
        Ok(m) => Ok(Some(m)),
        Err(e) if e.kind() == io::ErrorKind::NotFound => Ok(None),
        Err(e) => Err(e),
    };
    let (fm, mm) = (meta(&file)?, meta(&marker)?);
    let managed = match (&fm, &mm) {
        (Some(f), Some(m)) if f.is_file() && m.is_file() && matches!(m.len(), 64 | 65) => {
            let contents = fs::read(&file)?;
            let recorded = fs::read(&marker)?;
            let recorded = recorded.strip_suffix(b"\n").unwrap_or(&recorded);
            (hash(&contents).trim_end().as_bytes() == recorded).then_some(contents)
        }
        _ => None,
    };
    let modified = (fm.is_some() || mm.is_some()) && managed.is_none();
    let installed = match action {
        "inspect" => fm.is_some(),
        "install" | "remove" if modified => {
            return Err(Error::new(409, "preserved edited or untracked skill"))
        }
        "install" => {
            if managed.as_deref() != Some(SKILL) {
                StagedFile::write(&dir, SKILL, 0o644)?.replace(&file)?;
                StagedFile::write(&dir, hash(SKILL).as_bytes(), 0o644)?.replace(&marker)?;
            }
            true
        }
        "remove" => {
            if managed.is_some() {
                fs::remove_file(&file)?;
                fs::remove_file(&marker)?;
            }
            false
        }
        _ => unreachable!(),
    };
    Ok(json!({"dir": dir, "installed": installed, "modified": modified}))
}
