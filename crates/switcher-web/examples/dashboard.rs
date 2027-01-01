use std::net::TcpListener;
use switcher_control::Service;
use switcher_state::StateStore;

fn main() -> Result<(), Box<dyn std::error::Error>> {
    let path = std::env::args_os()
        .nth(1)
        .ok_or("supply a test database path")?;
    let store = StateStore::open(&path)?;
    let listener = TcpListener::bind("127.0.0.1:0")?;
    eprintln!("Open http://{}/", listener.local_addr()?);
    switcher_control::serve(
        listener,
        Service::new(store),
        switcher_control::LocalToken::load_or_create(path.as_ref())?,
    )?;
    Ok(())
}
