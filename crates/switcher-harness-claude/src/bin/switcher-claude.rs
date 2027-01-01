//! Standalone launcher for prepared profiles. Never consumes harness flags.
use std::{env, path::Path};
use switcher_harness_claude::profile::{Profile, CONFIG_DIR};
use switcher_launch::{replace_process, TargetResolver};

fn main() -> Result<(), Box<dyn std::error::Error>> {
    let mut args = env::args_os();
    let argv0 = args.next().unwrap_or_default();
    let target = TargetResolver::for_current_process()?.resolve_target(
        "claude".as_ref(),
        env::var_os("SWITCHER_SHIM_TARGET")
            .as_deref()
            .map(Path::new),
        env::var_os("PATH").as_deref(),
    )?;
    let profile = match (
        env::var_os("SWITCHER_CLAUDE_PROFILE"),
        env::var_os(CONFIG_DIR),
    ) {
        (Some(dir), _) => Profile::Isolated(dir.into()),
        (None, Some(dir)) => Profile::SameStore(dir.into()),
        (None, None) => Profile::Native,
    };
    let mut plan = profile.launch(target, argv0, args.collect())?;
    plan.overrides.env.unset("SWITCHER_SHIM_TARGET");
    plan.overrides.env.unset("SWITCHER_CLAUDE_PROFILE");
    Err(replace_process(&plan).into())
}
