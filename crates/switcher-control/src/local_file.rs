use std::fs::{self, File, OpenOptions};
use std::io::{self, Read, Write};
use std::os::unix::fs::OpenOptionsExt;
use std::path::{Path, PathBuf};

pub(super) fn random_hex<const N: usize>() -> io::Result<String> {
    let mut bytes = [0; N];
    File::open("/dev/urandom")?.read_exact(&mut bytes)?;
    Ok(bytes.iter().map(|b| format!("{b:02x}")).collect())
}

pub(super) struct StagedFile(PathBuf);

impl StagedFile {
    pub(super) fn write(dir: &Path, contents: &[u8], mode: u32) -> io::Result<Self> {
        let path = dir.join(format!(".switcher-{}.tmp", random_hex::<16>()?));
        let mut file = OpenOptions::new()
            .mode(mode)
            .write(true)
            .create_new(true)
            .open(&path)?;
        let staged = Self(path);
        file.write_all(contents)?;
        file.sync_all()?;
        Ok(staged)
    }

    pub(super) fn replace(&self, path: &Path) -> io::Result<()> {
        fs::rename(&self.0, path)
    }

    pub(super) fn link(&self, path: &Path) -> io::Result<()> {
        fs::hard_link(&self.0, path)
    }
}

impl Drop for StagedFile {
    fn drop(&mut self) {
        let _ = fs::remove_file(&self.0);
    }
}
