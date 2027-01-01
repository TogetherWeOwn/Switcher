use super::*;
use local_file::StagedFile;
use sha2::{Digest, Sha256};
use std::fs::{self, File};
use std::os::unix::fs::MetadataExt;
use std::path::{Path, PathBuf};

const SKILL: &[u8] = include_bytes!("../../../skill/SKILL.md");

fn default_dir() -> Result<PathBuf> {
    let home = std::env::var_os("HOME")
        .map(PathBuf::from)
        .ok_or("specify a skill directory")?;
    Ok(home.join(".agents/skills/switcher"))
}

fn hash(bytes: &[u8]) -> String {
    format!("{:x}\n", Sha256::digest(bytes))
}

fn replace(path: &Path, staged: Option<&StagedFile>) -> io::Result<()> {
    match staged {
        Some(staged) => staged.replace(path),
        None => fs::remove_file(path),
    }
}

fn update(
    file: &Path,
    marker: &Path,
    new_file: Option<&StagedFile>,
    new_marker: Option<&StagedFile>,
    previous: Option<&StagedFile>,
) -> io::Result<()> {
    replace(file, new_file)?;
    if let Err(error) = replace(marker, new_marker) {
        replace(file, previous)?;
        return Err(error);
    }
    Ok(())
}

pub(super) fn manage(action: &str, dir: Option<&str>) -> Result<Value> {
    let dir = match dir {
        Some(dir) if Path::new(dir).is_absolute() => PathBuf::from(dir),
        Some(_) => return Err("skill directory must be absolute".into()),
        None => default_dir()?,
    };
    manage_bundled(action, &dir, SKILL)
}

fn manage_bundled(action: &str, dir: &Path, bundled: &[u8]) -> Result<Value> {
    if !matches!(action, "inspect" | "install" | "remove") {
        return Err("expected install or remove".into());
    }
    if action == "install" {
        fs::create_dir_all(dir)?;
    }
    let lock = match File::open(dir) {
        Ok(file) => file,
        Err(error) if error.kind() == io::ErrorKind::NotFound && action != "install" => {
            return Ok(json!({"dir":dir,"installed":false,"modified":false}));
        }
        Err(error) => return Err(error.into()),
    };
    // Keep cooperating services from interleaving their updates to the two files.
    lock.lock()?;
    let file = dir.join("SKILL.md");
    let marker = dir.join(".switcher.sha256");
    let metadata = |path: &Path| match path.symlink_metadata() {
        Ok(meta) => Ok(Some(meta)),
        Err(error) if error.kind() == io::ErrorKind::NotFound => Ok(None),
        Err(error) => Err(error),
    };
    let file_meta = metadata(&file)?;
    let marker_meta = metadata(&marker)?;
    let managed = match (&file_meta, &marker_meta) {
        (Some(f), Some(m)) if f.is_file() && m.is_file() && matches!(m.len(), 64 | 65) => {
            let contents = fs::read(&file)?;
            let recorded = fs::read(&marker)?;
            let recorded = recorded.strip_suffix(b"\n").unwrap_or(&recorded);
            (hash(&contents).trim_end().as_bytes() == recorded).then_some(contents)
        }
        _ => None,
    };
    let modified = (file_meta.is_some() || marker_meta.is_some()) && managed.is_none();
    let previous = || {
        managed
            .as_ref()
            .zip(file_meta.as_ref())
            .map(|(bytes, meta)| StagedFile::write(dir, bytes, meta.mode() & 0o777))
            .transpose()
    };
    let installed = match action {
        "inspect" => file_meta.is_some(),
        "install" | "remove" if modified => {
            return Err(Error::new(409, "preserved edited or untracked skill"))
        }
        "install" => {
            if managed.as_deref() != Some(bundled) {
                let new_file = StagedFile::write(dir, bundled, 0o644)?;
                let new_marker = StagedFile::write(dir, hash(bundled).as_bytes(), 0o644)?;
                update(
                    &file,
                    &marker,
                    Some(&new_file),
                    Some(&new_marker),
                    previous()?.as_ref(),
                )?;
            }
            true
        }
        "remove" => {
            if managed.is_some() {
                update(&file, &marker, None, None, previous()?.as_ref())?;
            }
            false
        }
        _ => unreachable!(),
    };
    Ok(json!({"dir":dir,"installed":installed,"modified":modified}))
}

#[cfg(test)]
mod tests {
    use super::*;
    use local_file::random_hex;

    struct Fixture(PathBuf);

    impl Fixture {
        fn new() -> Self {
            let dir = std::env::temp_dir()
                .join(format!("switcher-skill-{}", random_hex::<16>().unwrap()));
            fs::create_dir(&dir).unwrap();
            Self(dir)
        }
    }

    impl Drop for Fixture {
        fn drop(&mut self) {
            fs::remove_dir_all(&self.0).unwrap();
        }
    }

    #[test]
    fn previously_bundled_skill_can_be_upgraded_downgraded_and_removed() {
        let fixture = Fixture::new();
        let dir = &fixture.0;
        let previous = b"previous bundle";
        let file = dir.join("SKILL.md");
        let marker = dir.join(".switcher.sha256");
        let untracked = dir.join("user.txt");
        fs::write(&untracked, "keep").unwrap();
        fs::write(&file, previous).unwrap();
        fs::write(&marker, hash(previous)).unwrap();
        assert_eq!(
            manage_bundled("inspect", dir, SKILL).unwrap()["modified"],
            false
        );
        for bundle in [SKILL, previous, SKILL] {
            assert_eq!(
                manage_bundled("install", dir, bundle).unwrap()["installed"],
                true
            );
            assert_eq!(fs::read(&file).unwrap(), bundle);
            assert_eq!(fs::read_to_string(&marker).unwrap(), hash(bundle));
        }
        assert_eq!(
            manage_bundled("remove", dir, previous).unwrap()["installed"],
            false
        );
        assert!(!file.exists());
        assert!(!marker.exists());
        assert_eq!(fs::read_to_string(&untracked).unwrap(), "keep");
        assert_eq!(fs::read_dir(dir).unwrap().count(), 1);
    }

    #[test]
    fn failed_marker_publish_rolls_back_install_and_upgrade() {
        for installed in [false, true] {
            let fixture = Fixture::new();
            let dir = &fixture.0;
            let file = dir.join("SKILL.md");
            let marker = dir.join(".switcher.sha256");
            let previous = b"previous bundle";
            let backup = installed.then(|| {
                fs::write(&file, previous).unwrap();
                StagedFile::write(dir, previous, 0o644).unwrap()
            });
            let new_file = StagedFile::write(dir, SKILL, 0o644).unwrap();
            let new_marker = StagedFile::write(dir, hash(SKILL).as_bytes(), 0o644).unwrap();
            // Obstruct the second rename after staging both replacements.
            fs::create_dir(&marker).unwrap();
            assert!(update(
                &file,
                &marker,
                Some(&new_file),
                Some(&new_marker),
                backup.as_ref()
            )
            .is_err());
            drop((backup, new_file, new_marker));
            if installed {
                assert_eq!(fs::read(&file).unwrap(), previous);
            } else {
                assert!(!file.exists());
            }
            assert_eq!(
                fs::read_dir(dir).unwrap().count(),
                if installed { 2 } else { 1 }
            );
            fs::remove_dir(&marker).unwrap();
            if installed {
                fs::write(&marker, hash(previous)).unwrap();
            }
            assert_eq!(
                manage_bundled("install", dir, SKILL).unwrap()["installed"],
                true
            );
            assert_eq!(fs::read(&file).unwrap(), SKILL);
        }
    }
}
