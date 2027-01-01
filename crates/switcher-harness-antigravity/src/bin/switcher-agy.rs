//! Safe local by default. A caller can explicitly select a signed-in home
//! for this launch by supplying both SWITCHER_AGY_ACCOUNT and SWITCHER_AGY_HOME.
use std::{env, path::Path};
use switcher_domain::AccountId;
use switcher_harness_antigravity::{launch, local::LocalMode};
use switcher_launch::replace_process;

fn main() -> Result<(), Box<dyn std::error::Error>> {
    let mut args = env::args_os();
    let argv0 = args.next().unwrap_or_default();
    let name = if Path::new(&argv0).file_name() == Some("switcher-agy".as_ref()) {
        "agy".as_ref()
    } else {
        argv0.as_os_str()
    };
    let target = launch::discover(
        name,
        env::var_os("SWITCHER_SHIM_TARGET")
            .as_deref()
            .map(Path::new),
        env::var_os("PATH").as_deref(),
    )?;
    let args: Vec<_> = args.collect();
    let mut mode = LocalMode::default();
    if !launch::has_explicit_profile(&args) {
        match (
            env::var_os("SWITCHER_AGY_ACCOUNT"),
            env::var_os("SWITCHER_AGY_HOME"),
        ) {
            (None, None) => (),
            (Some(id), Some(home)) => {
                let id = AccountId::new(id.to_str().ok_or("invalid agy account")?)?;
                mode.enable();
                mode.set_multi_account(true)?;
                mode.manual_select(&target, id, Path::new(&home))?;
            }
            _ => {
                return Err(
                    "manual selection requires SWITCHER_AGY_ACCOUNT and SWITCHER_AGY_HOME".into(),
                )
            }
        }
    }
    let mut plan = launch::plan(&mode, target, argv0, args);
    plan.overrides.env.unset("SWITCHER_SHIM_TARGET");
    plan.overrides.env.unset("SWITCHER_AGY_ACCOUNT");
    plan.overrides.env.unset("SWITCHER_AGY_HOME");
    Err(replace_process(&plan).into())
}
