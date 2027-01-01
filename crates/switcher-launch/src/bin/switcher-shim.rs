use std::env;
use std::path::Path;
use std::process::ExitCode;
use switcher_launch::{replace_process, CallerOverrides, HarnessName, LaunchPlan, TargetResolver};

// Configuration for the standalone shim prototype.
const TARGET: &str = "SWITCHER_SHIM_TARGET";

fn main() -> ExitCode {
    let error = match launch() {
        Ok(never) => match never {},
        Err(error) => error,
    };
    eprintln!("switcher-shim: {error}");
    ExitCode::FAILURE
}

fn launch() -> Result<std::convert::Infallible, Box<dyn std::error::Error>> {
    let mut args = env::args_os();
    let argv0 = args.next().unwrap_or_default();
    let configured = env::var_os(TARGET);
    let path = env::var_os("PATH");
    let target = TargetResolver::for_current_process()?.resolve_target(
        &argv0,
        configured.as_deref().map(Path::new),
        path.as_deref(),
    )?;
    let mut overrides = CallerOverrides {
        arg0: HarnessName::from_argv0(&argv0).map(|_| argv0),
        ..Default::default()
    };
    if configured.is_some() {
        overrides.env.unset(TARGET);
    }
    Err(replace_process(&LaunchPlan {
        target,
        args: args.collect(),
        overrides,
    })
    .into())
}
