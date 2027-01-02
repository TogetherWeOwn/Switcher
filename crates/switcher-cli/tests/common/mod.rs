use serde_json::Value;
use std::fs;
use std::io::{BufRead, BufReader, Write};

use std::os::unix::fs::{symlink, PermissionsExt};
use std::path::PathBuf;
use std::process::{Child, Command, Stdio};
use switcher_contract::process::ProcessCase;

pub const BIN: &str = env!("CARGO_BIN_EXE_switcher");

pub struct Instance {
    pub dir: PathBuf,
    pub addr: String,
    service: Option<Child>,
}

impl Drop for Instance {
    fn drop(&mut self) {
        if let Some(mut child) = self.service.take() {
            let _ = child.kill();
            let _ = child.wait();
        }
        fs::remove_dir_all(&self.dir).unwrap();
    }
}

impl Instance {
    pub fn new(name: &str) -> Self {
        let mut instance = Self::empty(name);
        instance.start();
        instance
    }

    pub fn empty(name: &str) -> Self {
        let dir = std::env::temp_dir().join(format!("switcher-cli-{}-{name}", std::process::id()));
        fs::create_dir(&dir).unwrap();
        fs::set_permissions(&dir, fs::Permissions::from_mode(0o700)).unwrap();
        Self {
            dir,
            addr: String::new(),
            service: None,
        }
    }

    pub fn command(&self) -> Command {
        let mut command = Command::new(BIN);
        command
            .env_clear()
            .env("HOME", &self.dir)
            .env("SWITCHER_STATE_DB", self.dir.join("state.db"))
            .env("SWITCHER_ADDR", &self.addr)
            .current_dir(&self.dir);
        let mock = self.dir.join("offline-codex");
        if mock.exists() {
            command.env("SWITCHER_CODEX_BIN", mock);
        }
        let key = self.dir.join("release-key");
        if key.exists() {
            command
                .env("SWITCHER_UPDATE_KEY", key)
                .env("SWITCHER_UPDATE_DIR", self.dir.join("bundle"));
        }
        command
    }

    pub fn start(&mut self) {
        let mut child = self
            .command()
            .args(["serve", "--addr", "127.0.0.1:0", "--json"])
            .stdout(Stdio::piped())
            .spawn()
            .unwrap();
        let mut line = String::new();
        BufReader::new(child.stdout.take().unwrap())
            .read_line(&mut line)
            .unwrap();
        self.service = Some(child);
        let ready: Value = serde_json::from_str(&line)
            .unwrap_or_else(|e| panic!("invalid ready JSON {line:?}: {e}"));
        self.addr = ready["addr"]
            .as_str()
            .unwrap_or_else(|| panic!("expected listening addr, got: {ready}"))
            .into();
        assert_ne!(self.addr, "127.0.0.1:0");
    }

    pub fn stop(&mut self) {
        self.ok(&["quit", "--yes"]);
        assert!(self.service.take().unwrap().wait().unwrap().success());
    }

    pub fn cli(&self, args: &[&str], input: &str, code: i32) -> Value {
        let mut child = self
            .command()
            .args(args)
            .arg("--json")
            .stdin(Stdio::piped())
            .stdout(Stdio::piped())
            .stderr(Stdio::piped())
            .spawn()
            .unwrap();
        child
            .stdin
            .take()
            .unwrap()
            .write_all(input.as_bytes())
            .unwrap();
        let output = child.wait_with_output().unwrap();
        assert_eq!(output.status.code(), Some(code), "{args:?} {output:?}");
        assert!(output.stderr.is_empty(), "{output:?}");
        assert_eq!(output.stdout.iter().filter(|&&b| b == b'\n').count(), 1);
        let value: Value = serde_json::from_slice(&output.stdout).unwrap();
        assert_eq!(value.get("error").is_some(), code != 0);
        value
    }

    pub fn ok(&self, args: &[&str]) -> Value {
        self.cli(args, "", 0)
    }

    pub fn compare_shim(&self) {
        let fixture = self.dir.join("fixture");
        let source = concat!(
            env!("CARGO_MANIFEST_DIR"),
            "/../switcher-contract/src/bin/switcher-contract-fixture.rs"
        );
        assert!(Command::new(option_env!("RUSTC").unwrap_or("rustc"))
            .args(["--edition=2021", source, "-o"])
            .arg(&fixture)
            .status()
            .unwrap()
            .success());
        let shim = self.dir.join("codex");
        symlink(BIN, &shim).unwrap();
        for case in [
            ProcessCase::BinaryPipe,
            ProcessCase::EarlyEof,
            ProcessCase::TerminalEof,
            ProcessCase::Cancel,
        ] {
            let mut candidate = Command::new(&shim);
            candidate
                .env_clear()
                .env("SWITCHER_SHIM_TARGET", &fixture)
                .env("SWITCHER_STATE_DB", self.dir.join("state.db"))
                .env("SWITCHER_ADDR", &self.addr);
            let diffs = case
                .compare(Command::new(&fixture), candidate, &self.dir)
                .unwrap();
            assert!(diffs.is_empty(), "{case:?} {diffs:?}");
        }
        let real = self.dir.join("real");
        fs::create_dir(&real).unwrap();
        symlink("/bin/echo", real.join("codex")).unwrap();
        let output = Command::new(shim)
            .env_clear()
            .env("PATH", real)
            .args(["--help", "--json", "--version", "--addr", "bogus"])
            .output()
            .unwrap();
        assert!(output.status.success());
        assert_eq!(output.stdout, b"--help --json --version --addr bogus\n");
    }
}
