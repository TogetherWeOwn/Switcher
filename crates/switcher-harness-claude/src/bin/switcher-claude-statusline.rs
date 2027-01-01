use std::{env, io, path::PathBuf};
use switcher_harness_claude::observe::filter_status_line;

fn main() -> io::Result<()> {
    let path = env::args_os()
        .nth(1)
        .map(PathBuf::from)
        .ok_or_else(|| io::Error::other("missing snapshot path"))?;
    filter_status_line(&path, io::stdin().lock(), io::stdout().lock())
}
