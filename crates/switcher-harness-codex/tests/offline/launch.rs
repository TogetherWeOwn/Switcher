use crate::support::{selection, Fixture, MOCK};
use serde_json::{json, Value};
use std::fs;
use std::io::{BufRead, BufReader, Write};
use std::os::unix::fs::symlink;
use std::path::Path;
use std::process::{Child, ChildStdin, Command, Stdio};
use std::sync::{mpsc, Mutex};
use std::thread;
use std::time::Duration;
use switcher_contract::process::ProcessCase;
use switcher_domain::{AccountId, AccountRecord, Provider};
use switcher_harness_codex::{profile::*, CodexError};
use switcher_state::StateStore;

#[test]
fn profiles_share_user_assets_but_isolate_logins() {
    let f = Fixture::new();
    for dir in ["skills", "sessions", "rules", "approvals"] {
        fs::create_dir(f.native.join(dir)).unwrap();
    }
    let assets = [
        "config.toml",
        "history.jsonl",
        "skills/a",
        "sessions/chat",
        "rules/allow",
        "approvals/tool",
    ];
    for name in assets {
        fs::write(f.native.join(name), "# original").unwrap();
    }
    fs::write(f.native.join("auth.json"), "native").unwrap();
    let a = f.profile("A");
    let b = f.profile("B");
    for name in assets {
        assert_eq!(fs::read_to_string(a.home.join(name)).unwrap(), "# original");
        fs::write(a.home.join(name), "# edited").unwrap();
        assert_eq!(fs::read_to_string(b.home.join(name)).unwrap(), "# edited");
        assert_eq!(fs::read_to_string(f.native.join(name)).unwrap(), "# edited");
    }
    for (home, id) in [(&a.home, "A"), (&b.home, "B"), (&f.native, "native")] {
        assert_eq!(fs::read_to_string(home.join("auth.json")).unwrap(), id);
    }
}

#[test]
fn default_explicit_and_conflicting_homes() {
    let f = Fixture::new();
    let mut snapshot = selection("A");
    let prepare = |s: &switcher_state::SelectionSnapshot, caller: Option<&Path>| {
        prepare_launch_env_in(s, caller, &f.profiles, &f.native)
            .unwrap()
            .strategy
    };
    assert!(matches!(
        prepare(&snapshot, Some(&f.native)),
        CodexHomeStrategy::Managed(_)
    ));
    assert!(matches!(
        prepare(&snapshot, Some(&f.profiles.join("A"))),
        CodexHomeStrategy::Managed(_)
    ));
    let other = f.root.join("caller");
    let err = prepare_launch_env_in(&snapshot, Some(&other), &f.profiles, &f.native).unwrap_err();
    assert!(matches!(err,CodexError::CallerHomeConflict(c) if c.caller==other));
    assert!(!other.exists());
    snapshot.active = None;
    snapshot.binding_ref = None;
    assert_eq!(prepare(&snapshot, None), CodexHomeStrategy::Default);
    assert_eq!(
        prepare(&snapshot, Some(&other)),
        CodexHomeStrategy::Caller(other)
    );
}

#[test]
fn reject_escaping_profiles_and_foreign_links() {
    let f = Fixture::new();
    let prepare = |id| prepare_launch_env_in(&selection(id), None, &f.profiles, &f.native);
    for id in ["..", "../escape", "a/b", "/tmp"] {
        assert!(matches!(prepare(id), Err(CodexError::InvalidSelection)));
    }
    let a = f.profile("A");
    symlink(&a.home, f.profiles.join("B")).unwrap();
    assert!(matches!(prepare("B"), Err(CodexError::UnsafePath)));
    fs::remove_file(a.home.join("auth.json")).unwrap();
    symlink(f.native.join("auth.json"), a.home.join("auth.json")).unwrap();
    assert!(matches!(prepare("A"), Err(CodexError::UnsafePath)));
}

fn installation(f: &Fixture) -> StateStore {
    fs::create_dir(f.root.join("official")).unwrap();
    fs::copy(MOCK, f.root.join("official/codex")).unwrap();
    let mut db = StateStore::open(f.root.join("state.db")).unwrap();
    for id in ["A", "B"] {
        let p = f.profile(id);
        let mut a = AccountRecord::new(p.account);
        a.has_binding = true;
        a.native_account_id = p.native_account_id;
        db.upsert_account(Provider::Codex, &a, Some(id)).unwrap();
    }
    select(&mut db, "A");
    db
}

fn select(db: &mut StateStore, id: &str) {
    let rev = db.load_provider_state(Provider::Codex).unwrap().revision;
    db.commit_selection(
        Provider::Codex,
        rev,
        &AccountId::new(id).unwrap(),
        true,
        None,
    )
    .unwrap();
}

fn command(f: &Fixture, binary: &Path) -> Command {
    let mut cmd = Command::new(binary);
    cmd.env_clear()
        .env("HOME", &f.root)
        .env("MOCK_SHIM_ROOT", &f.root);
    cmd
}

#[test]
fn process_cases_compare_direct_and_exec_with_profile_patch() {
    let f = Fixture::new();
    let _db = installation(&f);
    for case in [
        ProcessCase::BinaryPipe,
        ProcessCase::EarlyEof,
        ProcessCase::TerminalEof,
        ProcessCase::Cancel,
    ] {
        let mut direct = command(&f, &f.root.join("official/codex"));
        direct.env("CODEX_HOME", f.profiles.join("A"));
        assert!(case
            .compare(direct, command(&f, Path::new(MOCK)), &f.root)
            .unwrap()
            .is_empty());
    }
}

// T3 owns its own stdio. The observer never consumes messages on this channel.
struct Client {
    child: Child,
    stdin: Mutex<ChildStdin>,
    replies: mpsc::Receiver<Value>,
}

impl Client {
    fn spawn(f: &Fixture) -> Self {
        let mut child = command(f, Path::new(MOCK))
            .arg("app-server")
            .stdin(Stdio::piped())
            .stdout(Stdio::piped())
            .spawn()
            .unwrap();
        let stdin = Mutex::new(child.stdin.take().unwrap());
        let stdout = child.stdout.take().unwrap();
        let (sender, replies) = mpsc::channel();
        thread::spawn(move || {
            for line in BufReader::new(stdout).lines() {
                if sender
                    .send(serde_json::from_str(&line.unwrap()).unwrap())
                    .is_err()
                {
                    break;
                }
            }
        });
        let client = Self {
            child,
            stdin,
            replies,
        };
        client.send(json!({"id":1,"method":"initialize","params":{"clientInfo":{"name":"offline-t3","version":"1"}}}));
        assert_eq!(client.receive()["id"], 1);
        client.send(json!({"method":"initialized"}));
        client
    }

    fn send(&self, msg: Value) {
        send(&self.stdin, msg);
    }
    fn receive(&self) -> Value {
        self.replies.recv_timeout(Duration::from_secs(3)).unwrap()
    }
}

fn send(pipe: &Mutex<ChildStdin>, mut msg: Value) {
    msg["jsonrpc"] = json!("2.0");
    writeln!(pipe.lock().unwrap(), "{msg}").unwrap();
}
impl Drop for Client {
    fn drop(&mut self) {
        let _ = self.child.kill();
        let _ = self.child.wait();
    }
}

#[test]
fn t3_threads_keep_identity_and_pending_approval_while_a_new_process_selects_b() {
    let f = Fixture::new();
    let mut db = installation(&f);
    let running = Client::spawn(&f);
    running.send(json!({"id":2,"method":"thread/start","params":{"name":"first"}}));
    assert_eq!(running.receive()["result"]["account"], "A");
    running.send(json!({"id":3,"method":"turn/start","params":{"threadId":"first"}}));
    assert_eq!(running.receive()["result"]["turn"]["status"], "inProgress");
    let approval = running.receive();
    assert_eq!(approval["method"], "item/commandExecution/requestApproval");
    select(&mut db, "B");
    assert_eq!(
        db.load_provider_state(Provider::Codex)
            .unwrap()
            .active
            .unwrap()
            .as_str(),
        "B"
    );

    let pipe = &running.stdin;
    thread::scope(|s| {
        for id in [4, 5] {
            s.spawn(move||send(pipe,json!({"id":id,"method":"thread/start","params":{"name":format!("thread-{id}")}})));
        }
    });
    let mut ids = Vec::new();
    for _ in 0..2 {
        let response = running.receive();
        ids.push(response["id"].as_u64().unwrap());
        assert_eq!(response["result"]["pid"], running.child.id());
        assert_eq!(response["result"]["account"], "A");
        assert_eq!(response["result"]["pending"], true);
    }
    ids.sort();
    assert_eq!(ids, [4, 5]);
    let fresh = Client::spawn(&f);
    for (client, id) in [(&fresh, "B"), (&running, "A")] {
        client.send(json!({"id":6,"method":"account/read","params":{}}));
        assert_eq!(client.receive()["result"]["account"]["accountId"], id);
    }
    running.send(json!({"id":approval["id"],"result":{"decision":"accept"}}));
    let finished = running.receive();
    assert_eq!(finished["method"], "turn/completed");
    assert_eq!(finished["params"]["threadId"], "first");
    assert_eq!(finished["params"]["account"], "A");
}

#[test]
fn fresh_installation_can_create_the_first_chat_through_either_home() {
    let f = Fixture::new();
    let a = f.profile("A");
    fs::create_dir_all(a.home.join("sessions/2027/01")).unwrap();
    fs::write(a.home.join("sessions/2027/01/thread"), "first").unwrap();
    let b = f.profile("B");
    assert_eq!(
        fs::read_to_string(b.home.join("sessions/2027/01/thread")).unwrap(),
        "first"
    );
}
