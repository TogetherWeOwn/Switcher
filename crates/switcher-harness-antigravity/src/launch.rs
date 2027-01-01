use crate::local::LocalMode;
use std::ffi::{OsStr, OsString};
use std::path::Path;
use switcher_launch::{
    CallerOverrides, HarnessName, LaunchError, LaunchPlan, ResolvedTarget, TargetResolver,
};

pub fn discover(
    argv0: &OsStr,
    configured: Option<&Path>,
    path: Option<&OsStr>,
) -> Result<ResolvedTarget, LaunchError> {
    if HarnessName::from_argv0(argv0) != Some(HarnessName::Antigravity) {
        return Err(LaunchError::UnknownHarness(argv0.to_owned()));
    }
    TargetResolver::for_current_process()?.resolve_target(argv0, configured, path)
}

pub fn has_explicit_profile(args: &[OsString]) -> bool {
    args.iter().take_while(|a| *a != "--").any(|a| {
        matches!(
            a.as_encoded_bytes().split(|b| *b == b'=').next(),
            Some(b"--gemini-dir" | b"--app-data-dir")
        )
    })
}

pub fn env_patch(home: &Path, args: &[OsString]) -> switcher_launch::EnvPatch {
    let mut env = switcher_launch::EnvPatch::default();
    if !has_explicit_profile(args) {
        env.set("HOME", home);
        env.set("GEMINI_HOME", home.join(".gemini"));
    }
    env
}

/// No injected flags, status probes, or session-bus changes. An explicit ACP
/// profile belongs to the caller, even with a manual terminal selection.
pub fn plan(
    mode: &LocalMode,
    target: ResolvedTarget,
    argv0: OsString,
    args: Vec<OsString>,
) -> LaunchPlan {
    let mut overrides = CallerOverrides {
        arg0: Some(argv0),
        ..Default::default()
    };
    if let Some((_, home)) = mode.selected() {
        overrides.env = env_patch(home, &args);
    }
    LaunchPlan {
        target,
        args,
        overrides,
    }
}
