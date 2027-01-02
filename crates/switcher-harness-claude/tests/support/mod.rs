use std::os::unix::fs::{symlink, DirBuilderExt, PermissionsExt};
use std::{
    env, fs,
    path::{Path, PathBuf},
    process::Command,
    sync::{
        atomic::{AtomicUsize, Ordering},
        OnceLock,
    },
};
use switcher_contract::process::ProcessCase;

pub const SHIM: &str = env!("CARGO_BIN_EXE_switcher-claude");
pub fn clean(command: &mut Command) -> &mut Command {
    command
        .env_remove("ANTHROPIC_API_KEY")
        .env_remove("ANTHROPIC_AUTH_TOKEN")
        .env_remove("CLAUDE_CODE_OAUTH_TOKEN")
        .env_remove("CLAUDE_CONFIG_DIR")
        .env_remove("CLAUDE_CODE_OAUTH_TOKEN_FILE_DESCRIPTOR")
        .env_remove("CLAUDE_SECURESTORAGE_CONFIG_DIR")
}

// Adapter APIs that check the current process environment must run in a
// clean child too. Mutating the test runner environment would race other tests.
pub fn isolated_test() -> bool {
    if env::var_os("SWITCHER_CLAUDE_CLEAN_TEST").is_some() {
        return false;
    }
    let thread = std::thread::current();
    let status = clean(&mut Command::new(env::current_exe().unwrap()))
        .env("SWITCHER_CLAUDE_CLEAN_TEST", "1")
        .args(["--exact", thread.name().unwrap()])
        .status()
        .unwrap();
    assert!(status.success());
    true
}

pub struct Fixture(pub PathBuf);

fn shared_mock_binary() -> &'static Path {
    static BIN: OnceLock<PathBuf> = OnceLock::new();
    BIN.get_or_init(|| {
        let dir = env::temp_dir().join(format!("switcher-claude-bin-{}", std::process::id()));
        let _ = fs::DirBuilder::new().mode(0o700).create(&dir);
        let executable = dir.join("claude");
        fs::write(&executable, include_bytes!("claude")).unwrap();
        fs::set_permissions(&executable, fs::Permissions::from_mode(0o700)).unwrap();
        executable
    })
}

impl Fixture {
    pub fn new() -> Self {
        static NEXT: AtomicUsize = AtomicUsize::new(0);
        let dir = env::temp_dir().join(format!(
            "switcher-claude-{}-{}",
            std::process::id(),
            NEXT.fetch_add(1, Ordering::Relaxed)
        ));
        fs::DirBuilder::new().mode(0o700).create(&dir).unwrap();
        symlink(shared_mock_binary(), dir.join("claude")).unwrap();
        Self(dir)
    }

    pub fn binary(&self) -> PathBuf {
        self.0.join("claude")
    }

    pub fn shim(&self) -> Command {
        let mut cmd = Command::new(SHIM);
        clean(&mut cmd)
            .env_clear()
            .env("HOME", &self.0)
            .env("SWITCHER_SHIM_TARGET", self.binary());
        cmd
    }
}

impl Drop for Fixture {
    fn drop(&mut self) {
        fs::remove_dir_all(&self.0).unwrap();
    }
}

#[test]
fn process_fidelity() {
    let mock = Fixture::new();
    let fixture = mock.0.join("fixture");
    let source = Path::new(env!("CARGO_MANIFEST_DIR"))
        .join("../switcher-contract/src/bin/switcher-contract-fixture.rs");
    assert!(Command::new(option_env!("RUSTC").unwrap_or("rustc"))
        .arg("--edition=2021")
        .arg(source)
        .arg("-o")
        .arg(&fixture)
        .status()
        .unwrap()
        .success());
    for case in [
        ProcessCase::BinaryPipe,
        ProcessCase::EarlyEof,
        ProcessCase::TerminalEof,
        ProcessCase::Cancel,
    ] {
        let mut direct = Command::new(mock.binary());
        clean(&mut direct)
            .env_clear()
            .env("HOME", &mock.0)
            .env("PROBE", &fixture);
        let mut candidate = mock.shim();
        candidate.env("PROBE", &fixture);
        let differences = case.compare(direct, candidate, &mock.0).unwrap();
        assert!(differences.is_empty(), "{case:?} {differences:?}");
    }
}
