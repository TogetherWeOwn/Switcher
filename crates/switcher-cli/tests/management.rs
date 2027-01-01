use serde_json::Value;
use std::fs;
use std::io::{BufRead, BufReader, Write};
use std::net::TcpListener;
use std::os::unix::fs::symlink;
use std::path::PathBuf;
use std::process::{Child, Command, Stdio};
use switcher_contract::process::ProcessCase;
use switcher_domain::Provider;
use switcher_state::SnapshotReader;

const BIN: &str = env!("CARGO_BIN_EXE_switcher");

struct Instance {
    dir: PathBuf,
    addr: String,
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
    fn new(name: &str) -> Self {
        let mut instance = Self::empty(name);
        instance.start();
        instance
    }

    fn empty(name: &str) -> Self {
        let dir = std::env::temp_dir().join(format!("switcher-cli-{}-{name}", std::process::id()));
        fs::create_dir(&dir).unwrap();
        Self {
            dir,
            addr: String::new(),
            service: None,
        }
    }

    fn command(&self) -> Command {
        let mut command = Command::new(BIN);
        command
            .env_clear()
            .env("SWITCHER_STATE_DB", self.dir.join("state.db"))
            .env("SWITCHER_ADDR", &self.addr)
            .current_dir(&self.dir);
        command
    }

    fn start(&mut self) {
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
        let ready: Value = serde_json::from_str(&line).unwrap();
        self.addr = ready["addr"].as_str().unwrap().into();
        assert_ne!(self.addr, "127.0.0.1:0");
    }

    fn stop(&mut self) {
        self.ok(&["quit", "--yes"]);
        assert!(self.service.take().unwrap().wait().unwrap().success());
    }

    fn cli(&self, args: &[&str], input: &str, code: i32) -> Value {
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

    fn ok(&self, args: &[&str]) -> Value {
        self.cli(args, "", 0)
    }

    fn compare_shim(&self) {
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

#[test]
fn cli_to_sqlite_to_stopped_service_shim() {
    let mut service = Instance::new("e2e");
    let cli = |args: &[&str]| service.ok(args);
    let add = ["add-key", "codex", "--key", "fixture-one"];
    let first = cli(&add);
    let second = service.cli(&["add-key", "codex"], "fixture-two\n", 0);
    let a = first["id"].as_str().unwrap();
    let b = second["id"].as_str().unwrap();
    assert_ne!(a, b);
    assert_eq!(cli(&add)["id"], a);
    service.cli(&["add-key", "codex", "--key", ""], "", 2);
    service.cli(&["add-key", "codex"], " \n", 2);
    let picked = cli(&["use", &a[..12]]);
    assert_eq!(picked["hand_picked"], true);
    assert_eq!(picked, cli(&["use", a]));
    let mut reader = SnapshotReader::open(service.dir.join("state.db")).unwrap();
    let snapshot = reader.read_selection(Provider::Codex).unwrap();
    assert_eq!(snapshot.active.as_ref().unwrap().as_str(), a);
    assert_eq!(snapshot.active, snapshot.hand_picked);
    assert!(!snapshot.binding_ref.unwrap().contains("fixture-one"));
    let status = cli(&["status"]);
    assert!(!status.to_string().contains("fixture-"));
    assert_eq!(status["accounts"][0]["active"], true);
    assert_eq!(
        status["accounts"],
        cli(&["accounts", "--provider", "codex"])
    );
    assert_eq!(
        cli(&["accounts", "--provider", "claude"])
            .as_array()
            .unwrap()
            .len(),
        0
    );
    assert!(service.cli(&["use", "local.invalid"], "", 1)["error"]
        .as_str()
        .unwrap()
        .contains("ambiguous"));
    assert_eq!(cli(&["limit", a, "95"])["reserve_limit"], 95);
    service.cli(&["limit", a, "96"], "", 2);
    assert_eq!(cli(&["limit", a])["reserve_limit"], 95);
    assert_eq!(cli(&["limit", a, "off"])["reserve_limit"], 0);
    let date = Command::new("date")
        .args(["-d", "tomorrow", "+%F"])
        .output()
        .unwrap();
    let date = std::str::from_utf8(&date.stdout).unwrap().trim();
    assert_eq!(cli(&["ends", a, date])["end_date"], date);
    assert_eq!(cli(&["ends", a, "off"])["end_date"], "");
    for (mode, weekly, fable) in [
        ("both", true, true),
        ("weekly", true, false),
        ("fable", false, true),
        ("off", false, false),
    ] {
        let result = cli(&["fable-reset", a, mode]);
        assert_eq!(result["auto_use_fable"], fable);
        assert_eq!(result["auto_use_override"], weekly);
    }
    assert!(cli(&["auto-reset", a, "global"])["auto_use_override"].is_null());
    let inactive = cli(&["inactive", a, "on"]);
    assert_eq!(inactive["inactive"], true);
    assert_eq!(inactive, cli(&["inactive", a, "on"]));
    assert_eq!(
        reader
            .read_selection(Provider::Codex)
            .unwrap()
            .active
            .unwrap()
            .as_str(),
        b
    );
    service.cli(&["use", a], "", 1);
    cli(&["inactive", a, "off"]);
    cli(&["use", first["email"].as_str().unwrap()]);
    let settings = [
        "settings",
        "set",
        "auto_switch_claude=on",
        "merge_accounts=true",
    ];
    assert_eq!(cli(&settings)["merge_accounts"], true);
    let revision = cli(&["status"])["revision"].clone();
    cli(&settings);
    assert_eq!(cli(&["status"])["revision"], revision);
    cli(&["providers", "order", "codex", "grok"]);
    assert_eq!(cli(&["providers", "hide", "codex"])[0]["hidden"], true);
    assert_eq!(cli(&["providers", "show", "codex"])[0]["hidden"], false);
    cli(&["providers", "hide", "grok"]);
    service.cli(&["remove", a], "", 2);
    service.cli(&["quit"], "", 2);
    assert_eq!(cli(&["accounts"]).as_array().unwrap().len(), 2);
    cli(&["remove", a, "--yes"]);
    assert_eq!(cli(&["use", b])["active"], true);
    service.stop();
    service.cli(&["status"], "", 3);
    assert_eq!(
        reader
            .read_selection(Provider::Codex)
            .unwrap()
            .hand_picked
            .unwrap()
            .as_str(),
        b
    );
    service.compare_shim();
    service.start();
    let state = service.ok(&["status"]);
    assert_eq!(state["accounts"][0]["id"], b);
    assert_eq!(state["providers"][1]["id"], "grok");
    assert_eq!(state["providers"][1]["hidden"], true);
    assert_eq!(state["settings"]["merge_accounts"], true);
    service.stop();
}

#[test]
fn login_sessions_end_at_shutdown_but_enrollments_survive() {
    let mut s = Instance::new("login");
    let login = s.ok(&["login", "claude"]);
    let state = login["state"].as_str().unwrap();
    assert_eq!(s.ok(&["login", "status", state])["status"], "pending");
    let complete = s.ok(&["login", "finish", state]);
    assert_eq!(complete["status"], "completed");
    assert_eq!(s.ok(&["login", "finish", state]), complete);
    let other = s.ok(&["login", "codex"]);
    let other = other["state"].as_str().unwrap();
    assert_eq!(s.ok(&["login", "cancel", other])["status"], "cancelled");
    s.cli(&["login", "finish", other], "", 1);
    let pending = s.ok(&["login", "gemini"]);
    let imported = s.ok(&["login", "import", "copilot"]);
    s.stop();
    s.start();
    s.cli(
        &["login", "finish", pending["state"].as_str().unwrap()],
        "",
        1,
    );
    s.cli(&["login", "status", state], "", 1);
    assert_eq!(s.ok(&["login", "import", "copilot"]), imported);
    let accounts = s.ok(&["accounts"]);
    assert_eq!(accounts.as_array().unwrap().len(), 2);
    assert_eq!(accounts[0]["id"], complete["account_id"]);
    s.stop();
}

#[test]
fn managed_skills_preserve_edits_and_untracked_files() {
    let mut s = Instance::new("skill");
    let dir = s.dir.join("my skill");
    let path = dir.join("SKILL.md");
    let dir = dir.to_str().unwrap();
    let install = ["skill", "install", "--dir", dir];
    let remove = ["skill", "remove", "--dir", dir];
    s.ok(&install);
    s.ok(&install);
    assert_eq!(
        fs::read_to_string(&path).unwrap(),
        include_str!("../../../skill/SKILL.md")
    );
    s.ok(&remove);
    assert!(!path.exists());
    s.ok(&remove);
    s.ok(&install);
    fs::write(&path, "my changes").unwrap();
    assert_eq!(s.ok(&["skill", "--dir", dir])["modified"], true);
    s.cli(&install, "", 1);
    s.cli(&remove, "", 1);
    assert_eq!(fs::read_to_string(&path).unwrap(), "my changes");
    fs::write(s.dir.join("SKILL.md"), "untracked").unwrap();
    s.cli(&["skill", "install", "--dir", "."], "", 1);
    assert_eq!(
        fs::read_to_string(s.dir.join("SKILL.md")).unwrap(),
        "untracked"
    );
    s.stop();
}

#[test]
fn registry_and_management_exit_codes() {
    let output = Command::new(BIN).env_clear().arg("help").output().unwrap();
    assert!(output.status.success());
    let help = String::from_utf8(output.stdout).unwrap();
    let mut count = 0;
    for name in include_str!("../../../docs/inventory.tsv")
        .lines()
        .filter_map(|line| line.strip_prefix("command\t"))
        .map(|line| line.split('\t').next().unwrap())
    {
        assert!(
            help.lines()
                .any(|line| line.split_whitespace().next() == Some(name)),
            "missing {name}"
        );
        count += 1;
    }
    assert_eq!(count, 38);
    for (line, code) in [
        ("version", 0),
        ("licenses", 0),
        ("bogus", 2),
        ("status --bad", 2),
        ("use", 2),
        ("reset account", 2),
        ("reset account --yes", 1),
        ("load", 1),
        ("serve --addr 0.0.0.0:0", 2),
        ("settings set wrong=true", 2),
    ] {
        let result = Command::new(BIN)
            .env_clear()
            .arg("--json")
            .args(line.split_whitespace())
            .output()
            .unwrap();
        assert_eq!(result.status.code(), Some(code), "{line} {result:?}");
        let value: Value = serde_json::from_slice(&result.stdout).unwrap();
        if code == 1 {
            assert!(value["error"]
                .as_str()
                .unwrap()
                .contains("not yet implemented"))
        }
    }
}

#[test]
fn waiting_login_streams_each_transition_once() {
    let mut s = Instance::new("waiting");
    let mut waiter = s
        .command()
        .args(["login", "codex", "--wait", "--json"])
        .stdout(Stdio::piped())
        .spawn()
        .unwrap();
    let mut lines = BufReader::new(waiter.stdout.take().unwrap()).lines();
    let pending: Value = serde_json::from_str(&lines.next().unwrap().unwrap()).unwrap();
    assert_eq!(pending["status"], "pending");
    let completed = s.ok(&["login", "finish", pending["state"].as_str().unwrap()]);
    let event: Value = serde_json::from_str(&lines.next().unwrap().unwrap()).unwrap();
    assert_eq!(event, completed);
    assert!(lines.next().is_none());
    assert!(waiter.wait().unwrap().success());
    s.stop();
}

#[test]
fn harness_basenames_bypass_management_even_without_a_database() {
    use std::os::unix::process::CommandExt;
    for name in [
        "codex",
        "claude",
        "agy",
        "antigravity",
        "grok",
        "opencode",
        "gemini",
        "copilot",
    ] {
        let output = Command::new(BIN)
            .arg0(name)
            .env_clear()
            .env("SWITCHER_SHIM_TARGET", "/bin/sh")
            .env("SWITCHER_ADDR", "ignored")
            .env("KEEP", "kept")
            .args([
                "-c",
                r#"printf '%s %s %s %s' "$0" "$KEEP" "$SWITCHER_ADDR" "$1"; exit 42"#,
                name,
                "--json",
            ])
            .output()
            .unwrap();
        assert_eq!(output.status.code(), Some(42));
        assert_eq!(
            output.stdout,
            format!("{name} kept ignored --json").as_bytes()
        );
        assert!(output.stderr.is_empty());
    }
}

#[test]
fn corrupt_database_does_not_block_an_unmanaged_launch() {
    let fixture = Instance::empty("corrupt-shim");
    let db = fixture.dir.join("state.db");
    fs::write(&db, "not a SQLite database").unwrap();
    let real = fixture.dir.join("real");
    fs::create_dir(&real).unwrap();
    symlink("/bin/echo", real.join("codex")).unwrap();
    let shim = fixture.dir.join("codex");
    symlink(BIN, &shim).unwrap();
    let output = Command::new(shim)
        .env_clear()
        .env("SWITCHER_STATE_DB", &db)
        .env("PATH", real)
        .arg("--switcher-test")
        .output()
        .unwrap();
    assert!(output.status.success(), "{output:?}");
    assert_eq!(output.stdout, b"--switcher-test\n");
    assert!(output.stderr.is_empty());
    assert_eq!(fs::read_to_string(db).unwrap(), "not a SQLite database");
}

#[test]
fn disconnect_after_connect_exits_with_service_unavailable() {
    let mut fixture = Instance::new("disconnect");
    fixture.stop();
    let listener = TcpListener::bind("127.0.0.1:0").unwrap();
    fixture.addr = listener.local_addr().unwrap().to_string();
    let server = std::thread::spawn(move || {
        let (socket, _) = listener.accept().unwrap();
        let mut request = BufReader::new(socket);
        let mut line = String::new();
        loop {
            line.clear();
            if request.read_line(&mut line).unwrap() == 0 || line == "\r\n" {
                break;
            }
        }
    });
    fixture.cli(&["status"], "", 3);
    server.join().unwrap();
}
