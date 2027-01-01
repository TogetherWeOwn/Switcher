use std::env;
use std::io::{self, IsTerminal, Read, Write};
use std::os::unix::ffi::OsStrExt;
use std::process::ExitCode;

fn main() -> io::Result<ExitCode> {
    let mut args = env::args_os().skip(1);
    let mut argument = args.next().expect("probe argument");
    let control = match argument.to_str() {
        Some("--mutate-stdout" | "--extra-stderr" | "--alter-exit") => {
            let probe = args.next().expect("probe argument");
            Some(std::mem::replace(&mut argument, probe))
        }
        _ => None,
    };
    assert!(args.next().is_none(), "expected one probe argument");
    let cwd = env::current_dir()?;

    let mut stdout = io::stdout().lock();
    writeln!(
        stdout,
        "{} {}",
        std::process::id(),
        u8::from(io::stdin().is_terminal())
    )?;
    stdout.flush()?;

    let mut input = Vec::new();
    io::stdin().read_to_end(&mut input)?;
    if control
        .as_deref()
        .is_some_and(|arg| arg == "--mutate-stdout")
    {
        input[0] ^= 1;
    }
    stdout.write_all(&input)?;
    stdout.write_all(argument.as_bytes())?;
    stdout.write_all(b"\0")?;
    stdout.write_all(cwd.as_os_str().as_bytes())?;
    stdout.write_all(b"\0")?;
    stdout.flush()?;

    let mut stderr = io::stderr().lock();
    stderr.write_all(b"\xff\0")?;
    if control
        .as_deref()
        .is_some_and(|arg| arg == "--extra-stderr")
    {
        stderr.write_all(b"!")?;
    }
    Ok(ExitCode::from(
        if control.as_deref().is_some_and(|arg| arg == "--alter-exit") {
            38
        } else {
            37
        },
    ))
}
