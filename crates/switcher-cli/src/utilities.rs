use super::*;
use std::io::{BufRead, BufReader, Read};
use std::process::{Command, Stdio};
use switcher_lifecycle::{FilesystemOnly, InstallPlan, LocalService, SystemdUser};

pub(super) fn install(cmd: &str, args: &[&str]) -> Result<Value> {
    let exe = env::current_exe().map_err(failure)?;
    if cmd == "install-cli" {
        let dir = match args {
            [] => InstallPlan::from_env()
                .map_err(failure)?
                .binary()
                .parent()
                .unwrap()
                .to_owned(),
            ["--dir", dir] => PathBuf::from(dir),
            _ => return Err(usage("expected install-cli [--dir DIR]")),
        };
        std::fs::create_dir_all(&dir).map_err(failure)?;
        let link = dir.join("switcher");
        if link.canonicalize().ok().as_ref() != Some(&exe) {
            std::os::unix::fs::symlink(&exe, &link).map_err(failure)?;
        }
        return Ok(json!({"path":link}));
    }
    let remove = cmd == "uninstall";
    if !matches!(
        (remove, args),
        (false, [] | ["--files-only"])
            | (
                true,
                ["--yes"] | ["--yes", "--files-only"] | ["--files-only", "--yes"]
            )
    ) {
        return Err(usage(
            "expected install [--files-only] or uninstall --yes [--files-only]",
        ));
    }
    let plan = InstallPlan::from_env().map_err(failure)?;
    let service: &dyn LocalService =
        if args.contains(&"--files-only") || env::var_os("XDG_RUNTIME_DIR").is_none() {
            &FilesystemOnly
        } else {
            &SystemdUser
        };
    if remove {
        let report = plan.uninstall(service).map_err(failure)?;
        Ok(json!({"preserved":report.preserved,"installed":false}))
    } else {
        plan.install(&exe, service).map_err(failure)?;
        Ok(json!({"installed":true,"binary":plan.binary(),"shims":plan.shim_dir()}))
    }
}

pub(super) fn open(addr: SocketAddr, compact: bool, json: bool) -> Result<Value> {
    let url = format!("http://{addr}/{}", if compact { "compact" } else { "" });
    let graphical = env::var_os("DISPLAY").is_some() || env::var_os("WAYLAND_DISPLAY").is_some();
    let opened = graphical && !json;
    if opened
        && !Command::new("xdg-open")
            .arg(&url)
            .status()
            .map_err(failure)?
            .success()
    {
        return Err(failure("could not open browser"));
    }
    Ok(json!({"url":url,"opened":opened}))
}

pub(super) fn start(addr: SocketAddr) -> Result<Value> {
    if addr.port() != 0 && commands::invoke(addr, "status", &[]).is_ok() {
        return Ok(json!({"addr":addr.to_string(),"status":"running"}));
    }
    let mut child = Command::new(env::current_exe().map_err(failure)?)
        .args(["serve", "--json", "--addr", &addr.to_string()])
        .stdin(Stdio::null())
        .stdout(Stdio::piped())
        .stderr(Stdio::null())
        .spawn()
        .map_err(failure)?;
    let mut line = String::new();
    BufReader::new(child.stdout.take().unwrap())
        .read_line(&mut line)
        .map_err(failure)?;
    let value: Value = serde_json::from_str(&line).map_err(failure)?;
    if value["event"] != "listening" {
        let _ = child.wait();
        return Err(failure(value["error"].as_str().unwrap_or("startup failed")));
    }
    Ok(value)
}

pub(super) fn statusline(other: bool) -> Result<Value> {
    use std::time::{SystemTime, UNIX_EPOCH};
    use switcher_domain::Timestamp;
    let mut input = vec![];
    std::io::stdin()
        .take(1024 * 1024 + 1)
        .read_to_end(&mut input)
        .map_err(failure)?;
    if input.len() > 1024 * 1024 {
        return Err(usage("status payload too large"));
    }
    if input.is_empty() {
        return Ok(json!(""));
    }
    let at = Timestamp(
        SystemTime::now()
            .duration_since(UNIX_EPOCH)
            .map_err(failure)?
            .as_secs() as i64,
    );
    let usage =
        switcher_harness_antigravity::observe::Usage::parse(&input, at, other).map_err(failure)?;
    Ok(json!(usage.status_line()))
}
