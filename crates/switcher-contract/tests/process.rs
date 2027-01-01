use std::os::unix::ffi::OsStrExt;
use std::os::unix::process::ExitStatusExt;
use std::path::Path;
use std::process::Command;
use std::time::{Duration, Instant};

use switcher_contract::process::{ProcessCase, ProcessDifference};
use switcher_contract::ByteDifference;

const FIXTURE: &str = env!("CARGO_BIN_EXE_switcher-contract-fixture");
const CASES: [ProcessCase; 4] = [
    ProcessCase::BinaryPipe,
    ProcessCase::EarlyEof,
    ProcessCase::TerminalEof,
    ProcessCase::Cancel,
];

fn cwd() -> &'static Path {
    Path::new(concat!(env!("CARGO_MANIFEST_DIR"), "/tests"))
}

fn direct() -> Command {
    let mut command = Command::new(FIXTURE);
    command.env_clear();
    command
}

fn shell(script: &str) -> Command {
    let mut command = Command::new("/bin/sh");
    command
        .env_clear()
        .args(["-c", script, "launcher", FIXTURE]);
    command
}

#[test]
fn direct_execution_observes_fixture_contract() {
    for case in CASES {
        let result = case.observe(direct(), cwd()).unwrap();
        assert_eq!(result.pid.get(), result.caller_pid, "{case:?}");
        assert_eq!(
            result.stdin_is_terminal,
            matches!(case, ProcessCase::TerminalEof)
        );

        if matches!(case, ProcessCase::Cancel) {
            assert_eq!(result.status.signal(), Some(15));
            assert!(result.stdout.is_empty());
            assert!(result.stderr.is_empty());
            continue;
        }

        let mut output: Vec<u8> = match case {
            ProcessCase::BinaryPipe => (0..=255).collect(),
            _ => Vec::new(),
        };
        output.extend_from_slice(b"raw\xff\0");
        output.extend_from_slice(cwd().canonicalize().unwrap().as_os_str().as_bytes());
        output.push(0);
        assert_eq!(result.stdout, output, "{case:?}");
        assert_eq!(result.stderr, b"\xff\0", "{case:?}");
        assert_eq!(result.status.code(), Some(37), "{case:?}");
    }
}

#[test]
fn exec_preserves_process_contract_across_repeated_invocations() {
    for case in CASES.into_iter().cycle().take(CASES.len() * 3) {
        let differences = case
            .compare(direct(), shell(r#"exec "$@""#), cwd())
            .unwrap();
        assert!(differences.is_empty(), "{case:?}: {differences:?}");
    }
}

#[test]
fn detects_one_changed_stdout_byte() {
    let mut candidate = direct();
    candidate.arg("--mutate-stdout");
    let differences = ProcessCase::BinaryPipe
        .compare(direct(), candidate, cwd())
        .unwrap();
    assert_eq!(
        differences,
        [ProcessDifference::Stdout(ByteDifference::Changed {
            offset: 0,
            sent: 0,
            received: 1
        })]
    );
}

#[test]
fn detects_extra_stderr() {
    let mut candidate = direct();
    candidate.arg("--extra-stderr");
    let differences = ProcessCase::BinaryPipe
        .compare(direct(), candidate, cwd())
        .unwrap();
    assert_eq!(
        differences,
        [ProcessDifference::Stderr(ByteDifference::Extra {
            offset: 2,
            received: b'!'
        })]
    );
}

#[test]
fn detects_altered_exit_code() {
    let mut candidate = direct();
    candidate.arg("--alter-exit");
    let differences = ProcessCase::BinaryPipe
        .compare(direct(), candidate, cwd())
        .unwrap();
    assert!(matches!(
        differences.as_slice(),
        [ProcessDifference::ExitStatus { direct, candidate }]
            if direct.code() == Some(37) && candidate.code() == Some(38)
    ));
}

#[test]
fn detects_surviving_target_when_wrapper_drops_sigterm() {
    let differences = ProcessCase::Cancel
        .compare(direct(), shell(r#""$@"; exit $?"#), cwd())
        .unwrap();
    // The wrapper has the same signal status as the direct launch. Its target
    // survived long enough to write the marker when the caller closed stdin.
    assert_eq!(
        differences,
        [
            ProcessDifference::PidPreserved {
                direct: true,
                candidate: false
            },
            ProcessDifference::Stdout(ByteDifference::Extra {
                offset: 0,
                received: b'r'
            }),
            ProcessDifference::Stderr(ByteDifference::Extra {
                offset: 0,
                received: 255
            }),
        ]
    );
}

#[test]
fn successful_observation_kills_descendants_with_closed_pipes() {
    let result = ProcessCase::EarlyEof
        .observe(
            shell(
                r#"
                /bin/sleep 10 </dev/null >/dev/null 2>&1 &
                printf '%s 0\n%s\n' "$$" "$!"
                "#,
            ),
            cwd(),
        )
        .unwrap();
    assert!(result.status.success());
    let pid = std::str::from_utf8(&result.stdout)
        .unwrap()
        .trim()
        .parse::<u32>()
        .unwrap();
    let stat = format!("/proc/{pid}/stat");
    let deadline = Instant::now() + Duration::from_secs(1);
    loop {
        match std::fs::read_to_string(&stat) {
            Err(error) if error.kind() == std::io::ErrorKind::NotFound => return,
            Ok(stat) if stat.rsplit_once(") ").unwrap().1.starts_with('Z') => return,
            result => {
                assert!(result.is_ok(), "{result:?}");
            }
        }
        if Instant::now() >= deadline {
            let _ = Command::new("/bin/kill")
                .arg("-KILL")
                .arg(pid.to_string())
                .status();
            panic!("comparison left descendant {pid} running");
        }
        std::thread::sleep(Duration::from_millis(5));
    }
}
