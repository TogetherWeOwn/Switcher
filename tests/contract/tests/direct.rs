use std::ffi::OsStr;
use std::io::{self, Read, Write};
use std::os::unix::{ffi::OsStrExt, process::ExitStatusExt};
use std::process::{Command, Stdio};

fn probe() -> Command {
    let mut command = Command::new(env!("CARGO_BIN_EXE_switcher-process-probe"));
    command
        .env_clear()
        .stdin(Stdio::piped())
        .stdout(Stdio::piped())
        .stderr(Stdio::piped());
    command
}

#[test]
fn direct_launch_preserves_arguments_streams_and_exit_status() -> io::Result<()> {
    let mut child = probe()
        .args(["two words", ""])
        .arg(OsStr::from_bytes(b"raw\xff"))
        .spawn()?;
    let input: Vec<u8> = (0..=255).collect();
    let mut stdin = child.stdin.take().unwrap();
    stdin.write_all(&input[..17])?;
    stdin.write_all(&input[17..])?;
    drop(stdin);

    let output = child.wait_with_output()?;
    assert_eq!(output.stdout, input);
    assert_eq!(output.stderr, b"two words\0\0raw\xff\0");
    assert_eq!(output.status.code(), Some(37));
    Ok(())
}

#[test]
fn closing_input_immediately_is_repeatable() -> io::Result<()> {
    for _ in 0..2 {
        let output = probe().output()?;
        assert!(output.stdout.is_empty());
        assert!(output.stderr.is_empty());
        assert_eq!(output.status.code(), Some(37));
    }
    Ok(())
}

#[test]
fn cancellation_while_input_is_open_reports_a_signal() -> io::Result<()> {
    let mut child = probe().arg("ready").spawn()?;
    // Wait for the child to run so this cannot pass by killing it before startup.
    let mut marker = [0; 6];
    child.stderr.take().unwrap().read_exact(&mut marker)?;
    assert_eq!(&marker, b"ready\0");
    child.kill()?;
    let status = child.wait()?;
    assert_eq!(status.signal(), Some(9));
    Ok(())
}
