use std::env;
use std::ffi::{c_int, OsStr, OsString};
use std::fs::{self, DirBuilder};
use std::io;
use std::os::unix::ffi::OsStrExt;
use std::os::unix::fs::{symlink, DirBuilderExt, PermissionsExt};
use std::os::unix::process::ExitStatusExt;
use std::path::{Path, PathBuf};
use std::process::Command;
use std::sync::atomic::{AtomicUsize, Ordering};
use switcher_contract::process::ProcessCase;
use switcher_launch::TargetResolver;
use switcher_launch::{replace_process, CallerOverrides, HarnessName, LaunchError, LaunchPlan};

const SHIM: &str = env!("CARGO_BIN_EXE_switcher-shim");
const TARGET: &str = "SWITCHER_SHIM_TARGET";
const CASES: [ProcessCase; 4] = [
    ProcessCase::BinaryPipe,
    ProcessCase::EarlyEof,
    ProcessCase::TerminalEof,
    ProcessCase::Cancel,
];

#[test]
fn all_harness_names_use_the_original_basename() {
    use HarnessName::*;

    for (name, harness) in [
        ("codex", Codex),
        ("claude", Claude),
        ("agy", Antigravity),
        ("antigravity", Antigravity),
        ("grok", Grok),
        ("opencode", OpenCode),
        ("gemini", Gemini),
        ("copilot", Copilot),
    ] {
        let path = Path::new("/nonexistent").join(name);
        assert_eq!(HarnessName::from_argv0(path.as_os_str()), Some(harness));
    }
    for name in [b"".as_slice(), b"/", b"switcher-shim", b"/path/codex\xff"] {
        assert_eq!(HarnessName::from_argv0(OsStr::from_bytes(name)), None);
    }
    assert_eq!(
        HarnessName::from_argv0(OsStr::from_bytes(b"/raw\xff/codex")),
        Some(Codex)
    );
}

#[test]
fn explicit_and_linked_shims_match_all_four_p01_cases() {
    let temp = TempDir::new_in(&env::temp_dir());
    let fixture = build_contract_fixture(&temp.0);
    let shims = temp.mkdir("shims");
    let real = temp.mkdir("real");
    let cwd = temp.mkdir("caller");
    let codex = shims.join("codex");
    let agy = shims.join("agy");
    symlink(SHIM, &codex).unwrap();
    // Stage the compiled shim on the same filesystem as its hardlink.
    let shim = temp.0.join("switcher-shim");
    fs::copy(SHIM, &shim).unwrap();
    fs::hard_link(shim, &agy).unwrap();
    fs::hard_link(&fixture, real.join("codex")).unwrap();
    fs::hard_link(&fixture, real.join("agy")).unwrap();
    let path = env::join_paths([shims, real]).unwrap();

    for (route, target, resolved) in [
        (Path::new(SHIM), Some(&fixture), fixture.clone()),
        (&codex, None, temp.0.join("real/codex")),
        (&agy, None, temp.0.join("real/agy")),
    ] {
        for case in CASES {
            let mut candidate = command(route);
            candidate.env("PATH", &path);
            if let Some(target) = target {
                candidate.env(TARGET, target);
            }
            let differences = case.compare(command(&resolved), candidate, &cwd).unwrap();
            assert!(
                differences.is_empty(),
                "{route:?} {case:?}: {differences:?}"
            );
        }
    }

    for case in [ProcessCase::BinaryPipe, ProcessCase::Cancel]
        .into_iter()
        .cycle()
        .take(8)
    {
        let mut candidate = command(SHIM);
        candidate.env(TARGET, &fixture);
        let observation = case.observe(candidate, &cwd).unwrap();
        assert_eq!(observation.pid.get(), observation.caller_pid);
        if matches!(case, ProcessCase::Cancel) {
            assert_eq!(observation.status.signal(), Some(15));
            assert!(observation.stdout.is_empty());
            assert!(observation.stderr.is_empty());
        } else {
            assert_eq!(observation.status.code(), Some(37));
            let mut stdout: Vec<u8> = (0..=255).collect();
            stdout.extend_from_slice(b"raw\xff\0");
            stdout.extend_from_slice(cwd.as_os_str().as_bytes());
            stdout.push(0);
            assert_eq!(observation.stdout, stdout);
            assert_eq!(observation.stderr, b"\xff\0");
        }
        assert_group_gone(observation.caller_pid);
    }
}

#[test]
fn explicit_self_reference_is_rejected_through_each_link_type() {
    let exe = env::current_exe().unwrap();
    let temp = TempDir::new_in(exe.parent().unwrap());
    let symlink_path = temp.0.join("symlink");
    let chain = temp.0.join("chain");
    let hardlink = temp.0.join("hardlink");
    symlink(&exe, &symlink_path).unwrap();
    symlink("symlink", &chain).unwrap();
    fs::hard_link(&exe, &hardlink).unwrap();
    let resolver = TargetResolver::for_current_process().unwrap();

    for candidate in [&exe, &symlink_path, &chain, &hardlink] {
        assert!(matches!(
            resolver.resolve_target(OsStr::new("codex"), Some(candidate), None),
            Err(LaunchError::SelfReference(path)) if path == *candidate
        ));
    }
}

#[test]
fn path_with_only_the_shim_is_a_self_reference() {
    let temp = TempDir::new_in(&env::temp_dir());
    let codex = temp.0.join("codex");
    symlink("/proc/self/exe", &codex).unwrap();
    let resolver = TargetResolver::for_current_process().unwrap();
    assert!(matches!(
        resolver.resolve_target(codex.as_os_str(), None, Some(temp.0.as_os_str())),
        Err(LaunchError::SelfReference(path)) if path == codex
    ));

    fs::remove_file(&codex).unwrap();
    symlink(SHIM, &codex).unwrap();
    let output = command(&codex).env("PATH", &temp.0).output().unwrap();
    assert_eq!(output.status.code(), Some(1));
    assert!(output.stdout.is_empty());
    assert!(output
        .stderr
        .starts_with(b"switcher-shim: harness target resolves to the shim"));
}

#[test]
fn invalid_targets_return_typed_errors() {
    let temp = TempDir::new_in(&env::temp_dir());
    let resolver = TargetResolver::for_current_process().unwrap();
    let relative = Path::new("bin/codex");
    let missing = temp.0.join("missing");
    let dangling = temp.0.join("dangling");
    let file = temp.0.join("file");
    symlink(&missing, &dangling).unwrap();
    fs::write(&file, "").unwrap();
    fs::set_permissions(&file, fs::Permissions::from_mode(0o644)).unwrap();
    let resolve = |target| resolver.resolve_target(OsStr::new("codex"), Some(target), None);

    assert!(
        matches!(resolve(relative), Err(LaunchError::RelativeTarget(path)) if path == relative)
    );
    for candidate in [&missing, &dangling] {
        assert!(
            matches!(resolve(candidate), Err(LaunchError::NotFound(path)) if path == *candidate)
        );
    }
    assert!(matches!(resolve(&temp.0), Err(LaunchError::NotFile(path)) if path == temp.0));
    assert!(matches!(resolve(&file), Err(LaunchError::NotExecutable(path)) if path == file));
    assert!(matches!(
        resolver.resolve_target(OsStr::new("codex"), None, Some(temp.0.as_os_str())),
        Err(LaunchError::NotFound(path)) if path == Path::new("codex")
    ));
}

#[test]
fn path_search_handles_empty_relative_and_unusable_entries() {
    let temp = TempDir::new_in(&env::temp_dir());
    let linked = temp.0.join("antigravity");
    symlink(SHIM, &linked).unwrap();
    let bin = temp.mkdir("bin");
    let blocked = temp.mkdir("blocked");
    fs::write(blocked.join("antigravity"), b"unusable").unwrap();
    let script = bin.join("antigravity");
    fs::write(&script, b"#!/bin/sh\nprintf '%s\\0%s' \"$0\" \"$1\"\n").unwrap();
    fs::set_permissions(&script, fs::Permissions::from_mode(0o755)).unwrap();
    let output = command(&linked)
        .current_dir(&temp.0)
        .env("PATH", ":blocked:bin")
        .arg("--version")
        .output()
        .unwrap();
    let mut expected = script.as_os_str().as_bytes().to_vec();
    expected.extend_from_slice(b"\0--version");
    assert!(output.status.success(), "{output:?}");
    assert_eq!(output.stdout, expected);
    assert!(output.stderr.is_empty());

    let output = command(&linked)
        .current_dir(&temp.0)
        .env("PATH", ":blocked:bin")
        .env(TARGET, "bin/antigravity")
        .output()
        .unwrap();
    assert_eq!(output.status.code(), Some(1));
    assert!(output.stdout.is_empty());
    assert!(output
        .stderr
        .starts_with(b"switcher-shim: target path must be absolute"));
}

#[test]
fn repeated_shim_processes_leave_only_the_callers_descriptors() {
    let temp = TempDir::new_in(&env::temp_dir());
    let probe = r#"
        [ -z "${SWITCHER_SHIM_TARGET+x}" ] || exit 99
        printf '%s\0' "$KEEP" "$PWD"
        for fd in /proc/$$/fd/*; do
            [ -e "$fd" ] && printf '%s\0' "${fd##*/}"
        done
        exit 37
    "#;
    let direct = command("/bin/sh")
        .current_dir(&temp.0)
        .env("KEEP", OsStr::from_bytes(b"keep\xff"))
        .args(["-c", probe])
        .output()
        .unwrap();
    assert_eq!(direct.status.code(), Some(37), "{direct:?}");
    assert!(direct.stderr.is_empty());
    let mut prefix = b"keep\xff\0".to_vec();
    prefix.extend_from_slice(temp.0.as_os_str().as_bytes());
    prefix.push(0);
    assert!(direct.stdout.starts_with(&prefix), "{direct:?}");
    for _ in 0..8 {
        let output = command(SHIM)
            .current_dir(&temp.0)
            .env(TARGET, "/bin/sh")
            .env("KEEP", OsStr::from_bytes(b"keep\xff"))
            .args(["-c", probe])
            .output()
            .unwrap();
        assert_eq!(output.status.code(), Some(37), "{output:?}");
        assert_eq!(output.stdout, direct.stdout);
        assert!(output.stderr.is_empty());
    }
}

#[test]
fn caller_overrides_apply_at_exec() {
    const CHILD: &str = "SWITCHER_LAUNCH_TEST_CHILD_CWD";
    if let Some(cwd) = env::var_os(CHILD) {
        let target = TargetResolver::for_current_process()
            .unwrap()
            .resolve_target(OsStr::new("probe"), Some(Path::new("/bin/sh")), None)
            .unwrap();
        let mut overrides = CallerOverrides {
            cwd: Some(cwd.into()),
            arg0: Some(raw(b"name\xff")),
            ..CallerOverrides::default()
        };
        overrides.env.set("INJECT", raw(b"value\xfe"));
        overrides.env.unset("REPLACE");
        overrides.env.set("REPLACE", "new");
        overrides.env.set("REMOVE", "unused");
        overrides.env.unset("REMOVE");
        let probe = r#"
            [ -z "${REMOVE+x}" ] || exit 99
            printf '\n%s\0' "$KEEP" "$INJECT" "$REPLACE" "$0" "$PWD"
            exit 37
        "#;
        panic!(
            "{}",
            replace_process(&LaunchPlan {
                target,
                args: vec!["-c".into(), probe.into()],
                overrides,
            })
        );
    }

    let temp = TempDir::new_in(&env::temp_dir());
    let cwd = temp.mkdir("override");
    let output = command(env::current_exe().unwrap())
        .current_dir(&temp.0)
        .args(["--exact", "caller_overrides_apply_at_exec", "--nocapture"])
        .env(CHILD, &cwd)
        .env("KEEP", raw(b"keep\xff"))
        .env("REPLACE", "old")
        .env("REMOVE", "old")
        .output()
        .unwrap();
    assert_eq!(output.status.code(), Some(37), "{output:?}");
    let mut expected = b"\nkeep\xff\0\nvalue\xfe\0\nnew\0\nname\xff\0\n".to_vec();
    expected.extend_from_slice(cwd.as_os_str().as_bytes());
    expected.push(0);
    assert!(output.stdout.ends_with(&expected), "{output:?}");
    assert!(output.stderr.is_empty());
}

fn raw(bytes: &[u8]) -> OsString {
    OsStr::from_bytes(bytes).to_owned()
}

fn command(program: impl AsRef<OsStr>) -> Command {
    let mut command = Command::new(program);
    command.env_clear();
    command
}

fn build_contract_fixture(dir: &Path) -> PathBuf {
    // Cargo exposes CARGO_BIN_EXE only within the package that owns the binary.
    let source = Path::new(env!("CARGO_MANIFEST_DIR"))
        .join("../switcher-contract/src/bin/switcher-contract-fixture.rs");
    let fixture = dir.join("switcher-contract-fixture");
    let output = Command::new(option_env!("RUSTC").unwrap_or("rustc"))
        .args(["--edition=2021", "--crate-name=switcher_contract_fixture"])
        .arg(source)
        .arg("-o")
        .arg(&fixture)
        .output()
        .unwrap();
    assert!(output.status.success(), "{output:?}");
    fixture
}

fn assert_group_gone(pid: u32) {
    const ESRCH: c_int = 3;
    unsafe extern "C" {
        fn kill(pid: c_int, signal: c_int) -> c_int;
    }
    // SAFETY: Signal 0 queries the dedicated process group without delivering a signal.
    assert_eq!(unsafe { kill(-c_int::try_from(pid).unwrap(), 0) }, -1);
    assert_eq!(io::Error::last_os_error().raw_os_error(), Some(ESRCH));
}

struct TempDir(PathBuf);

impl TempDir {
    fn new_in(parent: &Path) -> Self {
        static ID: AtomicUsize = AtomicUsize::new(0);
        loop {
            let dir = parent.join(format!(
                "switcher-launch-test-{}-{}",
                std::process::id(),
                ID.fetch_add(1, Ordering::Relaxed)
            ));
            match DirBuilder::new().mode(0o700).create(&dir) {
                Ok(()) => return Self(dir.canonicalize().unwrap()),
                Err(error) if error.kind() == io::ErrorKind::AlreadyExists => {}
                Err(error) => panic!("{}: {error}", dir.display()),
            }
        }
    }

    fn mkdir(&self, name: &str) -> PathBuf {
        let path = self.0.join(name);
        fs::create_dir(&path).unwrap();
        path
    }
}

impl Drop for TempDir {
    fn drop(&mut self) {
        fs::remove_dir_all(&self.0).unwrap();
    }
}
