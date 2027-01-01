//! Offline baseline for comparing a direct Linux launch with a future shim.

use std::io::{self, Write};
use std::os::unix::ffi::OsStrExt;
use std::process::ExitCode;

fn main() -> io::Result<ExitCode> {
    // Linux arguments cannot contain NUL, so even empty arguments are unambiguous.
    let mut err = io::stderr().lock();
    for arg in std::env::args_os().skip(1) {
        err.write_all(arg.as_bytes())?;
        err.write_all(&[0])?;
    }
    io::copy(&mut io::stdin().lock(), &mut io::stdout().lock())?;
    Ok(ExitCode::from(37))
}
