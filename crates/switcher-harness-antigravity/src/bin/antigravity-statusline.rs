use std::io::{self, Read};
use std::time::{SystemTime, UNIX_EPOCH};
use switcher_domain::Timestamp;
use switcher_harness_antigravity::observe::Usage;

fn main() -> io::Result<()> {
    let other = std::env::args_os()
        .nth(1)
        .is_some_and(|a| a == "--other-models");
    let at = Timestamp(
        SystemTime::now()
            .duration_since(UNIX_EPOCH)
            .unwrap_or_default()
            .as_secs() as i64,
    );
    let mut bytes = Vec::new();
    io::stdin().take(262145).read_to_end(&mut bytes)?;
    if bytes.len() > 262144 {
        return Err(io::Error::other("oversized agy payload"));
    }
    println!("{}", Usage::parse(&bytes, at, other)?.status_line());
    Ok(())
}
