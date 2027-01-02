use std::ffi::OsStr;
use std::process::Command;

pub fn reexec_isolated<K, V, I>(flag: &str, test_name: &str, clear_env: bool, envs: I) -> bool
where
    K: AsRef<OsStr>,
    V: AsRef<OsStr>,
    I: IntoIterator<Item = (K, V)>,
{
    if std::env::var_os(flag).is_some() {
        return false;
    }
    let mut cmd = Command::new(std::env::current_exe().unwrap());
    if clear_env {
        cmd.env_clear();
    }
    cmd.env(flag, "1");
    for (k, v) in envs {
        cmd.env(k, v);
    }
    cmd.args(["--exact", test_name, "--nocapture"]);
    let out = cmd.output().unwrap();
    let stdout = String::from_utf8_lossy(&out.stdout);
    assert!(
        out.status.success() && stdout.contains("1 passed"),
        "isolated test `{test_name}` failed:\nstdout={stdout}\nstderr={}",
        String::from_utf8_lossy(&out.stderr)
    );
    true
}
