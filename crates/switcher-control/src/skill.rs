use super::*;
use sha2::{Digest, Sha256};
use std::fs::{self, File};
use std::io::Write;
use std::path::{Path, PathBuf};

const SKILL: &[u8] = include_bytes!("../../../skill/SKILL.md");

fn default_dir() -> Result<PathBuf> {
    let home = std::env::var_os("HOME")
        .map(PathBuf::from)
        .ok_or("specify a skill directory")?;
    Ok(home.join(".agents/skills/switcher"))
}

fn matches(path: &Path, expected: &[u8]) -> io::Result<bool> {
    let meta = path.symlink_metadata()?;
    Ok(meta.is_file() && meta.len() == expected.len() as u64 && fs::read(path)? == expected)
}

pub(super) fn manage(action: &str, dir: Option<&str>) -> Result<Value> {
    let dir = match dir {
        Some(dir) if Path::new(dir).is_absolute() => PathBuf::from(dir),
        Some(_) => return Err("skill directory must be absolute".into()),
        None => default_dir()?,
    };
    let file = dir.join("SKILL.md");
    let marker = dir.join(".switcher.sha256");
    let hash = format!("{:x}\n", Sha256::digest(SKILL));
    let exists = file.try_exists()? || file.is_symlink();
    let tracked = marker.try_exists()? || marker.is_symlink();
    let managed = exists && tracked && matches(&file, SKILL)? && matches(&marker, hash.as_bytes())?;
    let modified = (exists || tracked) && !managed;
    let installed = match action {
        "inspect" => exists,
        "install" | "remove" if modified => {
            return Err(Error::new(409, "preserved edited or untracked skill"))
        }
        "install" => {
            if !managed {
                fs::create_dir_all(&dir)?;
                File::create_new(&file)?.write_all(SKILL)?;
                File::create_new(&marker)?.write_all(hash.as_bytes())?;
            }
            true
        }
        "remove" => {
            if managed {
                fs::remove_file(file)?;
                fs::remove_file(marker)?;
            }
            false
        }
        _ => return Err("expected install or remove".into()),
    };
    Ok(json!({"dir":dir,"installed":installed,"modified":modified}))
}
