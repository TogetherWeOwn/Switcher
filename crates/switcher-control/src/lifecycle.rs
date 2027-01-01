use super::*;
use ed25519_dalek::{Signature, VerifyingKey};
use std::{env, fs};
use switcher_harness_codex::setup;
use switcher_lifecycle::{
    self as life, AutostartStatus, Confirmation, FilesystemOnly, HandBackManager, InstallPlan,
    UpdateCheck, UpdateManager, UpdateOutcome,
};

impl From<life::Error> for Error {
    fn from(e: life::Error) -> Self {
        Error::new(409, e.to_string())
    }
}

impl Service {
    pub(super) fn lifecycle(&mut self, method: &str, path: &[&str], body: &Value) -> Result<Value> {
        if method == "GET" && env::var_os("HOME").is_none() {
            return match path {
                ["cli-setup"] => {
                    Ok(json!({"codex":"HOME unavailable","model_relay_available":false}))
                }
                ["update"] => {
                    Ok(json!({"version":env!("CARGO_PKG_VERSION"),"status":"HOME unavailable"}))
                }
                ["handback"] => Ok(json!({"handed_back":null,"installed":null})),
                ["autostart"] => Ok(json!({"enabled":null,"status":"HOME unavailable"})),
                _ => Err(missing()),
            };
        }
        if path[0] == "cli-setup" {
            let native = env::var_os("CODEX_HOME")
                .map(PathBuf::from)
                .unwrap_or(self.home()?.join(".codex"));
            if !native.is_absolute() {
                return Err("CODEX_HOME must be absolute".into());
            }
            // The management listener cannot receive model traffic. Select profiles at
            // exec time and never install the legacy /codex/v1 model provider.
            match (method, &path[1..]) {
                ("GET", []) => (),
                ("POST", ["codex", "install" | "reselect"]) => {
                    if matches!(
                        setup::inspect_config(&native)?,
                        setup::ConfigStatus::SwitcherConfigured
                            | setup::ConfigStatus::LegacySwitcherPresent
                    ) {
                        return Err(Error::new(409, "restore or remove legacy Codex routing before enabling managed profiles"));
                    }
                    self.store.set_setting("codex.managed", true)?;
                }
                ("POST", ["codex", "restore"]) => {
                    setup::restore_config(&native)?;
                    self.store.set_setting("codex.managed", false)?;
                }
                ("POST", ["codex", "remove-legacy"]) => setup::remove_legacy(&native)?,
                ("POST", ["codex", "test"]) => return self.test_codex(),
                _ => return Err(missing()),
            }
            let managed = !self
                .store
                .get_settings()?
                .get("codex.managed")
                .is_some_and(|s| s == "false");
            return Ok(
                json!({"codex":format!("{:?}",setup::inspect_config(&native)?),
                "managed_profiles":managed,"model_relay_available":false}),
            );
        }
        let plan = InstallPlan::from_env()?;
        match (method, path) {
            ("GET" | "POST", ["autostart"]) => {
                let status = if method == "GET" {
                    plan.autostart_status()?
                } else {
                    let service: &dyn life::LocalService =
                        if env::var_os("XDG_RUNTIME_DIR").is_some() {
                            &life::SystemdUser
                        } else {
                            &FilesystemOnly
                        };
                    plan.set_autostart(boolean(&body["enabled"])?, service)?
                };
                Ok(
                    json!({"enabled":status==AutostartStatus::Enabled,"status":format!("{status:?}")}),
                )
            }
            ("GET", ["handback"]) => Ok(
                json!({"handed_back":plan.handed_back()?,"installed":plan.manifest()?.is_some()}),
            ),
            ("POST", ["handback"]) => {
                let enabled = boolean(&body["enabled"])?;
                // Never systemctl stop the process holding the transaction journal.
                let mut manager = HandBackManager::new(&plan, &FilesystemOnly);
                if let Some(home) = env::var_os("CODEX_HOME") {
                    manager = manager.with_codex_home(home.into())?;
                }
                let report = if enabled {
                    confirmed(body)?;
                    let state = self.store.load_provider_state(Provider::Codex)?;
                    let selection = if let Some(id) = state.active {
                        if let Ok(home) = self.profile_home(Provider::Codex, &id) {
                            Some(life::CodexSelection::from_profile(id, home)?)
                        } else {
                            None
                        }
                    } else {
                        None
                    };
                    Some(manager.hand_back(Confirmation::Confirmed, selection.as_ref())?)
                } else {
                    manager.reenable(Confirmation::Confirmed)?
                };
                self.store.set_setting("handed_back", enabled)?;
                if enabled {
                    self.remote = Default::default();
                    self.awake.cancel();
                    self.logins.clear();
                }
                Ok(
                    json!({"handed_back":enabled,"login":report.map(|r|format!("{:?}",r.codex_login))}),
                )
            }
            ("GET", ["update"]) => Ok(
                json!({"version":env!("CARGO_PKG_VERSION"),"installed":plan.manifest()?.is_some(),
                "status":if env::var_os("SWITCHER_UPDATE_DIR").is_some() && env::var_os("SWITCHER_UPDATE_KEY").is_some(){"ready to check"}else{"signed update source not configured"}}),
            ),
            ("POST", ["update"] | ["update", "check"]) => {
                if path.len() == 1 {
                    confirmed(body)?
                }
                let configured = |key| {
                    env::var_os(key)
                        .map(PathBuf::from)
                        .filter(|p| p.is_absolute())
                        .ok_or_else(|| {
                            Error::new(
                                409,
                                "configure SWITCHER_UPDATE_DIR and SWITCHER_UPDATE_KEY first",
                            )
                        })
                };
                let dir = configured("SWITCHER_UPDATE_DIR")?;
                let key = fs::read(configured("SWITCHER_UPDATE_KEY")?)?;
                let key = VerifyingKey::from_bytes(
                    key.as_slice()
                        .try_into()
                        .map_err(|_| life::Error::Signature)?,
                )
                .map_err(|_| life::Error::Signature)?;
                let verifier = |m: &[u8], s: &[u8]| {
                    Signature::from_slice(s).is_ok_and(|sig| key.verify_strict(m, &sig).is_ok())
                };
                let manager = UpdateManager::new(&plan, &FilesystemOnly, &verifier);
                let manifest = fs::read(dir.join("manifest.json"))?;
                let signature = fs::read(dir.join("manifest.sig"))?;
                let check = manager.check(&manifest, &signature)?;
                let (available, release) = match check {
                    UpdateCheck::Current(r) => (false, r),
                    UpdateCheck::Available(r) => (true, r),
                };
                let mut installed = false;
                if path.len() == 1 && available {
                    installed = matches!(
                        manager.install(
                            &manifest,
                            &signature,
                            &fs::read(dir.join("switcher"))?,
                            None,
                            |_| {}
                        )?,
                        UpdateOutcome::Installed(_)
                    );
                }
                Ok(
                    json!({"version":release.version,"available":available && !installed,"restart_required":installed,"installed":installed}),
                )
            }
            _ => Err(missing()),
        }
    }
}
