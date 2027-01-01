use serde_json::{json, Value};
use std::fs;
use std::io::{BufRead, BufReader, Write};
use std::os::unix::fs::{symlink, DirBuilderExt, PermissionsExt};
use std::path::{Path, PathBuf};
use std::process::{Child, ChildStdin, ChildStdout, Command, Stdio};
use std::sync::atomic::{AtomicUsize, Ordering};
use switcher_contract::{
    process::ProcessCase,
    relay::{verify_relay, RelayDifferences},
};
use switcher_domain::{
    at_reserve_limit, AccountId, AccountRecord, Provider, ReserveLimit, Timestamp, WindowKind,
};
use switcher_harness_providers::{
    copilot::{BillingRoute, Copilot, CopilotUsage, CopilotUsers, NativeStore},
    gemini::{Gemini, GeminiEligibility, GeminiEntitlement, GeminiUsage, CONSUMER_CUTOFF},
    grok::{relay, Grok, GrokUsage},
    opencode::{GoUsage, KeyInput, OpenCodeGo},
    AdapterError, HarnessAdapter, Profile, SlashCommand,
};
use switcher_state::{SelectionSnapshot, SnapshotReader, StateStore};

const MOCK: &str = env!("CARGO_BIN_EXE_provider-fixture");
const PROVIDERS: [Provider; 4] = [
    Provider::Grok,
    Provider::OpenCode,
    Provider::Gemini,
    Provider::Copilot,
];

struct Fixture(PathBuf);

impl Fixture {
    fn new() -> Self {
        static NEXT: AtomicUsize = AtomicUsize::new(0);
        let root = loop {
            let path = PathBuf::from(format!(
                "/tmp/switcher-providers-{}-{}",
                std::process::id(),
                NEXT.fetch_add(1, Ordering::Relaxed)
            ));
            match fs::DirBuilder::new().mode(0o700).create(&path) {
                Ok(()) => break path,
                Err(error) if error.kind() == std::io::ErrorKind::AlreadyExists => continue,
                Err(error) => panic!("{error}"),
            }
        };
        fs::create_dir(root.join("official")).unwrap();
        fs::create_dir(root.join("profiles")).unwrap();
        for provider in PROVIDERS {
            fs::copy(MOCK, root.join("official").join(provider.as_str())).unwrap();
        }
        Self(root)
    }

    fn executable(&self, provider: Provider) -> PathBuf {
        self.0.join("official").join(provider.as_str())
    }

    fn profiles(&self) -> PathBuf {
        self.0.join("profiles")
    }

    fn profile<A: HarnessAdapter>(&self, id: &str) -> Profile<A> {
        A::profile(&self.profiles(), AccountId::new(id).unwrap()).unwrap()
    }

    fn db(&self) -> StateStore {
        StateStore::open(self.0.join("state.db")).unwrap()
    }

    fn snapshot(&self, provider: Provider) -> SelectionSnapshot {
        SnapshotReader::open(self.0.join("state.db"))
            .unwrap()
            .read_selection(provider)
            .unwrap()
    }

    fn shim(&self, provider: Provider) -> Command {
        let mut command = Command::new(MOCK);
        command
            .env_clear()
            .env("FIXTURE_ROOT", &self.0)
            .env("FIXTURE_PROVIDER", provider.as_str());
        command
    }
}

impl Drop for Fixture {
    fn drop(&mut self) {
        fs::remove_dir_all(&self.0).unwrap();
    }
}

fn add<A: HarnessAdapter>(db: &mut StateStore, profile: &Profile<A>) {
    let mut account = AccountRecord::new(profile.account().clone());
    account.email = "synthetic@example.test".into();
    account.has_binding = true;
    account.native_account_id = Some(profile.account().as_str().to_owned());
    account.reserve = (A::PROVIDER == Provider::OpenCode).then(|| ReserveLimit::new(20).unwrap());
    db.upsert_account(A::PROVIDER, &account, Some(&profile.binding_ref()))
        .unwrap();
}

fn select(db: &mut StateStore, provider: Provider, id: &str) {
    let revision = db.load_provider_state(provider).unwrap().revision;
    db.commit_selection(provider, revision, &AccountId::new(id).unwrap(), true, None)
        .unwrap();
}

struct Terminal {
    child: Child,
    input: ChildStdin,
    output: BufReader<ChildStdout>,
}

impl Terminal {
    fn open(mut command: Command) -> Self {
        let mut child = command
            .stdin(Stdio::piped())
            .stdout(Stdio::piped())
            .spawn()
            .unwrap();
        Self {
            input: child.stdin.take().unwrap(),
            output: BufReader::new(child.stdout.take().unwrap()),
            child,
        }
    }

    fn send(&mut self, line: &str) {
        writeln!(self.input, "{line}").unwrap();
        self.input.flush().unwrap();
    }

    fn slash(&mut self, command: SlashCommand) -> String {
        command.write_to(&mut self.input).unwrap();
        self.read()
    }

    fn read(&mut self) -> String {
        let mut line = String::new();
        assert_ne!(
            self.output.read_line(&mut line).unwrap(),
            0,
            "unexpected EOF"
        );
        line.trim_end().to_owned()
    }

    fn finish(mut self) {
        self.send("/exit");
        assert!(self.child.wait().unwrap().success());
    }
}

impl Drop for Terminal {
    fn drop(&mut self) {
        let _ = self.child.kill();
        let _ = self.child.wait();
    }
}

fn confirm_device(command: Command) {
    let mut terminal = Terminal::open(command);
    assert_eq!(terminal.read(), "device verification code");
    terminal.send("confirm");
    assert!(terminal.child.wait().unwrap().success());
}

#[test]
fn grok_device_enrollment_streaming_interruption_resume_and_billing() {
    let f = Fixture::new();
    let mut db = f.db();
    let executable = f.executable(Provider::Grok);
    let canceled = f.profile::<Grok>("canceled");
    let mut login = Terminal::open(Grok::device_login(&canceled, Some(&executable)).unwrap());
    assert_eq!(login.read(), "device verification code");
    login.child.kill().unwrap();
    assert!(!login.child.wait().unwrap().success());
    assert!(!canceled.home().join("account").exists());

    for id in ["A", "B"] {
        let profile = f.profile::<Grok>(id);
        confirm_device(Grok::device_login(&profile, Some(&executable)).unwrap());
        add(&mut db, &profile);
    }
    select(&mut db, Provider::Grok, "A");
    let a = Grok::bind(&f.profiles(), &f.snapshot(Provider::Grok)).unwrap();
    let mut first = Terminal::open(f.shim(Provider::Grok));
    let report = first.slash(Grok::USAGE);
    let usage = GrokUsage::parse(&a, report.as_bytes()).unwrap();
    assert_eq!(usage.account.as_deref(), Some("A"));
    assert_eq!(usage.credits_used.unwrap().as_u64(), Some(0));
    assert_eq!(usage.credits_total.unwrap().as_f64(), Some(250.5));
    assert_eq!(usage.period_starts_at, Some(Timestamp(100)));
    assert_eq!(usage.period_ends_at, None);
    assert_eq!(usage.meter.resets_at, None);
    first.send("turn");
    assert_eq!(first.read(), "delta 1 A");

    select(&mut db, Provider::Grok, "B");
    let b = Grok::bind(&f.profiles(), &f.snapshot(Provider::Grok)).unwrap();
    let mut second = Terminal::open(f.shim(Provider::Grok));
    let report = second.slash(Grok::USAGE);
    let usage = GrokUsage::parse(&b, report.as_bytes()).unwrap();
    assert_eq!(usage.account.as_deref(), Some("B"));
    assert_eq!(
        usage.billing_window().unwrap().resets_at,
        Some(Timestamp(300))
    );
    assert!(matches!(
        GrokUsage::parse(&a, report.as_bytes()),
        Err(AdapterError::IdentityMismatch)
    ));
    first.send("finish");
    assert_eq!(first.read(), "delta 2 A");
    first.child.kill().unwrap();
    assert!(!first.child.wait().unwrap().success());
    second.finish();

    let mut command = Grok::launch(&a, Some(&executable)).unwrap();
    command.args(["--resume", "chat-1"]);
    let mut resumed = Terminal::open(command);
    assert_eq!(resumed.read(), "resumed A");
    resumed.finish();
    assert!(!b.home().join("chat-1").exists());

    let unknown = GrokUsage::parse(&a, br#"{"account":"A"}"#).unwrap();
    assert!(unknown.billing_window().is_none());
    assert_eq!(unknown.credits_used, None);
}

#[test]
fn grok_relay_keeps_both_directions_byte_identical() {
    let mut request = b"POST /synthetic HTTP/1.1\r\nAuthorization: synthetic\r\n\r\n".to_vec();
    request.extend((0..=255).cycle().take(4097));
    let mut response = b"HTTP/1.1 200 OK\r\n\r\n".to_vec();
    response.extend((0..=255).rev().cycle().take(4353));
    for (request, response) in [
        (&request[..], &response[..]),
        (&[], &response[..]),
        (&request[..], &[]),
    ] {
        assert_eq!(
            verify_relay(request, response, relay).unwrap(),
            RelayDifferences::default()
        );
    }
}

#[test]
fn opencode_cli_and_web_keys_bind_go_and_apply_domain_reserves() {
    let f = Fixture::new();
    let mut db = f.db();
    let a = f.profile::<OpenCodeGo>("A");
    let b = f.profile::<OpenCodeGo>("B");
    OpenCodeGo::enroll_key(&a, KeyInput::CliArgument("fixture-A")).unwrap();
    let path = a.home().join("data/opencode/auth.json");
    let mut saved: Value = serde_json::from_slice(&fs::read(&path).unwrap()).unwrap();
    saved["other"] = json!({"type": "api", "key": "other-fixture"});
    fs::write(&path, saved.to_string()).unwrap();
    OpenCodeGo::enroll_key(&a, KeyInput::CliStdin(&mut &b"fixture-A\n"[..])).unwrap();
    let updated: Value = serde_json::from_slice(&fs::read(&path).unwrap()).unwrap();
    assert_eq!(updated["other"], saved["other"]);
    assert_eq!(path.metadata().unwrap().permissions().mode() & 0o777, 0o600);

    assert!(matches!(
        OpenCodeGo::enroll_key(&b, KeyInput::Web("")),
        Err(AdapterError::InvalidKey)
    ));
    assert!(!b.home().join("data/opencode/auth.json").exists());
    OpenCodeGo::enroll_key(&b, KeyInput::Web("fixture-B")).unwrap();
    for profile in [&a, &b] {
        let selected = profile.account().as_str();
        add(&mut db, profile);
        select(&mut db, Provider::OpenCode, selected);
        let bound = OpenCodeGo::bind(&f.profiles(), &f.snapshot(Provider::OpenCode)).unwrap();
        let output = f.shim(Provider::OpenCode).output().unwrap();
        assert!(output.status.success());
        let usage = GoUsage::parse(&bound, &output.stdout).unwrap();
        assert_eq!(usage.account.as_deref(), Some(selected));
        let windows = usage.windows().collect::<Vec<_>>();
        assert_eq!(windows.len(), 3);
        assert_eq!(windows[0].kind, WindowKind::Session);
        assert_eq!(windows[0].used_percent.get(), 0);
        assert_eq!(windows[1].kind, WindowKind::Weekly);
        assert_eq!(windows[1].resets_at, Some(Timestamp(200)));
        assert_eq!(windows[2].kind, WindowKind::Monthly);
        assert_eq!(windows[2].resets_at, None);
        let state = db.load_provider_state(Provider::OpenCode).unwrap();
        let revision = state.account(profile.account()).unwrap().account_revision;
        assert!(db
            .record_observation(profile.account(), revision, &windows, Timestamp(100))
            .unwrap());
        let state = db.load_provider_state(Provider::OpenCode).unwrap();
        let account = state.account(profile.account()).unwrap();
        assert!(at_reserve_limit(account, Timestamp(100)));
        assert!(!at_reserve_limit(account, Timestamp(200)));
    }

    let bound = OpenCodeGo::bind(&f.profiles(), &f.snapshot(Provider::OpenCode)).unwrap();
    let negative = f
        .shim(Provider::OpenCode)
        .args(["--model", "opencode/zen"])
        .output()
        .unwrap();
    assert!(negative.status.success());
    assert!(matches!(
        GoUsage::parse(&bound, &negative.stdout),
        Err(AdapterError::WrongProduct)
    ));
    assert!(matches!(
        GoUsage::parse(
            &bound,
            br#"{"product":"OpenCode Go","provider_id":"opencode","account":"B"}"#
        ),
        Err(AdapterError::WrongProduct)
    ));
}

#[test]
fn gemini_tracks_cutoff_and_keeps_project_account_and_quota_groups_distinct() {
    use GeminiEntitlement::*;
    let f = Fixture::new();
    let mut db = f.db();
    let executable = f.executable(Provider::Gemini);
    let a = f.profile::<Gemini>("gemini-A");
    let b = f.profile::<Gemini>("gemini-B");
    for entitlement in [ConsumerIndividual, GoogleAiPro, GoogleAiUltra] {
        assert_eq!(
            entitlement.eligibility(Timestamp(CONSUMER_CUTOFF.0 - 1)),
            GeminiEligibility::Eligible
        );
        assert_eq!(
            entitlement.eligibility(CONSUMER_CUTOFF),
            GeminiEligibility::BlockedByConsumerCutoff
        );
        assert!(matches!(
            Gemini::launch(&a, entitlement, CONSUMER_CUTOFF, Some(&executable)),
            Err(AdapterError::ConsumerCutoff)
        ));
    }
    for entitlement in [Standard, Enterprise, ApiKey] {
        assert_eq!(
            entitlement.eligibility(CONSUMER_CUTOFF),
            GeminiEligibility::Eligible
        );
    }
    let antigravity_home = f.profiles().join("antigravity/gemini-A");
    fs::create_dir_all(&antigravity_home).unwrap();
    fs::write(antigravity_home.join("account"), "same-google-user").unwrap();

    for profile in [&a, &b] {
        let mut terminal = Terminal::open(
            Gemini::launch(profile, Enterprise, CONSUMER_CUTOFF, Some(&executable)).unwrap(),
        );
        let expected = profile.account().as_str();
        assert_eq!(
            terminal.slash(Gemini::AUTH),
            format!("signed in {expected}")
        );
        terminal.finish();
        add(&mut db, profile);
        select(&mut db, Provider::Gemini, expected);
        let mut selected = f.snapshot(Provider::Gemini);
        let bound = Gemini::bind(&f.profiles(), &selected).unwrap();
        selected.provider = Provider::Antigravity;
        assert!(matches!(
            Gemini::bind(&f.profiles(), &selected),
            Err(AdapterError::InvalidSelection)
        ));
        let mut terminal = Terminal::open(f.shim(Provider::Gemini));
        let report = terminal.slash(Gemini::STATS_MODEL);
        let usage = GeminiUsage::parse(&bound, report.as_bytes()).unwrap();
        assert_eq!(usage.account.as_deref(), Some(expected));
        assert_eq!(usage.project, Some(format!("project-{expected}")));
        assert_eq!(usage.entitlement, Some(Enterprise));
        let groups = usage.groups.unwrap();
        assert_eq!(groups["Pro"].models.as_deref().unwrap(), ["gemini-pro"]);
        assert_eq!(groups["Pro"].meter.used_percent.unwrap().get(), 30);
        assert_eq!(groups["Pro"].meter.resets_at, None);
        assert_eq!(groups["Flash"].meter.used_percent.unwrap().get(), 100);
        assert_eq!(groups["Flash"].meter.resets_at, Some(Timestamp(300)));
        assert_eq!(groups["Preview"].meter.used_percent, None);
        terminal.finish();
    }
    assert_eq!(
        fs::read_to_string(antigravity_home.join("account")).unwrap(),
        "same-google-user"
    );
}

#[test]
fn copilot_import_and_switch_hold_a_lease_on_the_same_native_store() {
    let f = Fixture::new();
    let executable = f.executable(Provider::Copilot);
    let home = f.0.join("native-copilot");
    let alias = f.0.join("same-store");
    fs::create_dir(&home).unwrap();
    symlink(&home, &alias).unwrap();
    let store = NativeStore::open(&home).unwrap();
    let alias = NativeStore::open(&alias).unwrap();
    for account in ["native-A", "native-B"] {
        let mut login = store.launch(Some(&executable)).unwrap();
        login.arg("login").env("MOCK_COPILOT_LOGIN", account);
        confirm_device(login);
    }

    let mut session = Terminal::open(store.launch(Some(&executable)).unwrap());
    let users = CopilotUsers::parse(session.slash(Copilot::USER_LIST).as_bytes()).unwrap();
    assert_eq!(users.accounts.len(), 2);
    let imported = store.import_selected(&users).unwrap();
    assert_eq!(imported.account, "native-B");
    assert!(matches!(
        alias.launch(Some(&executable)),
        Err(AdapterError::StoreBusy)
    ));
    assert!(matches!(
        users.verify_selected("native-A"),
        Err(AdapterError::IdentityMismatch)
    ));

    assert_eq!(session.slash(Copilot::USER_SWITCH), "select account");
    session.send("native-A");
    assert_eq!(session.read(), "selected native-A");
    let users = CopilotUsers::parse(session.slash(Copilot::USER_LIST).as_bytes()).unwrap();
    users.verify_selected("native-A").unwrap();
    assert!(matches!(
        imported.verify_selected(&users),
        Err(AdapterError::IdentityMismatch)
    ));
    let report = session.slash(Copilot::USAGE);
    assert!(matches!(
        CopilotUsage::parse_import(&imported, report.as_bytes()),
        Err(AdapterError::IdentityMismatch)
    ));
    let imported = store.import_selected(&users).unwrap();
    assert!(matches!(
        CopilotUsage::parse_import(&imported, report.as_bytes())
            .unwrap()
            .route,
        BillingRoute::Subscription(_)
    ));
    session.finish();

    let mut later = Terminal::open(imported.store.launch(Some(&executable)).unwrap());
    imported
        .verify_selected(&CopilotUsers::parse(later.slash(Copilot::USER_LIST).as_bytes()).unwrap())
        .unwrap();
    later.finish();
}

#[test]
fn copilot_concurrent_profiles_keep_identity_and_separate_billing_sources() {
    let f = Fixture::new();
    let mut db = f.db();
    let executable = f.executable(Provider::Copilot);
    for id in ["A", "B"] {
        let profile = f.profile::<Copilot>(id);
        confirm_device(Copilot::device_login(&profile, Some(&executable)).unwrap());
        add(&mut db, &profile);
    }
    select(&mut db, Provider::Copilot, "A");
    let a = Copilot::bind(&f.profiles(), &f.snapshot(Provider::Copilot)).unwrap();
    let mut first = Terminal::open(f.shim(Provider::Copilot));
    let report = first.slash(Copilot::USAGE);
    let usage = CopilotUsage::parse(&a, report.as_bytes()).unwrap();
    let BillingRoute::Subscription(meters) = usage.route else {
        panic!("expected subscription")
    };
    assert_eq!(meters.chat.unwrap().used_percent.unwrap().get(), 0);
    assert_eq!(meters.completions.unwrap().used_percent.unwrap().get(), 20);
    assert_eq!(
        meters.premium_requests.unwrap().used_percent.unwrap().get(),
        50
    );
    assert_eq!(usage.session.unwrap().premium_requests, Some(2));
    assert!(matches!(
        Copilot::device_login(&a, Some(&executable)),
        Err(AdapterError::StoreBusy)
    ));
    assert!(matches!(
        Copilot::launch(&a, Some(&executable)),
        Err(AdapterError::StoreBusy)
    ));

    select(&mut db, Provider::Copilot, "B");
    let b = Copilot::bind(&f.profiles(), &f.snapshot(Provider::Copilot)).unwrap();
    let mut command = f.shim(Provider::Copilot);
    command.arg("--mock-byok");
    let mut second = Terminal::open(command);
    let report = second.slash(Copilot::USAGE);
    let usage = CopilotUsage::parse(&b, report.as_bytes()).unwrap();
    assert_eq!(usage.account.as_deref(), Some("B"));
    assert_eq!(usage.route, BillingRoute::Byok);
    assert_eq!(usage.session.unwrap().input_tokens, Some(9));
    assert!(matches!(
        CopilotUsage::parse(&a, report.as_bytes()),
        Err(AdapterError::IdentityMismatch)
    ));
    assert_eq!(
        CopilotUsage::parse(&a, first.slash(Copilot::USAGE).as_bytes())
            .unwrap()
            .account
            .as_deref(),
        Some("A")
    );
    second.finish();
    first.finish();
    assert!(Copilot::launch(&a, Some(&executable)).is_ok());
}

#[test]
fn selection_rejects_mismatched_bindings_and_symlinked_profiles() {
    let f = Fixture::new();
    let mut db = f.db();
    let profile = f.profile::<Grok>("A");
    add(&mut db, &profile);
    select(&mut db, Provider::Grok, "A");
    let mut selection = f.snapshot(Provider::Grok);
    let bound = Grok::bind(&f.profiles(), &selection).unwrap();
    assert_eq!(bound.revision(), Some(selection.revision));
    assert_eq!(bound.home(), profile.home());
    selection.binding_ref = Some("harness:grok:B".into());
    assert!(matches!(
        Grok::bind(&f.profiles(), &selection),
        Err(AdapterError::InvalidSelection)
    ));
    assert!(matches!(
        Grok::profile(&f.profiles(), AccountId::new("../B").unwrap()),
        Err(AdapterError::InvalidSelection)
    ));
    symlink(profile.home(), f.profiles().join("grok/B")).unwrap();
    assert!(matches!(
        Grok::profile(&f.profiles(), AccountId::new("B").unwrap()),
        Err(AdapterError::UnsafeProfile)
    ));
}

fn direct_process_case(executable: &Path) -> Command {
    let mut direct = Command::new(executable);
    direct.env_clear().arg("--process-case");
    direct
}

#[test]
fn all_managed_exec_paths_match_p01_process_cases() {
    let f = Fixture::new();
    let mut db = f.db();
    add(&mut db, &f.profile::<Grok>("grok-A"));
    add(&mut db, &f.profile::<OpenCodeGo>("go-A"));
    add(&mut db, &f.profile::<Gemini>("gemini-A"));
    add(&mut db, &f.profile::<Copilot>("copilot-A"));

    for (provider, id) in PROVIDERS
        .into_iter()
        .zip(["grok-A", "go-A", "gemini-A", "copilot-A"])
    {
        select(&mut db, provider, id);
        let executable = f.executable(provider);
        for case in [
            ProcessCase::BinaryPipe,
            ProcessCase::EarlyEof,
            ProcessCase::TerminalEof,
            ProcessCase::Cancel,
        ] {
            let direct = direct_process_case(&executable);
            let mut candidate = f.shim(provider);
            candidate.arg("--process-case");
            let differences = case.compare(direct, candidate, &f.0).unwrap();
            assert!(
                differences.is_empty(),
                "{provider:?} {case:?}: {differences:?}"
            );
        }
    }
}
