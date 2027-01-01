use std::fs;
use std::path::PathBuf;
use std::sync::atomic::{AtomicUsize, Ordering};
use switcher_domain::{AccountId, Provider, Revision};
use switcher_harness_codex::profile::{prepare_launch_env_in, CodexHomeStrategy, CodexProfile};
use switcher_state::SelectionSnapshot;

pub const MOCK: &str = env!("CARGO_BIN_EXE_mock-codex");

pub struct Fixture {
    pub root: PathBuf,
    pub native: PathBuf,
    pub profiles: PathBuf,
}

pub fn selection(id: &str) -> SelectionSnapshot {
    SelectionSnapshot {
        provider: Provider::Codex,
        active: Some(AccountId::new(id).unwrap()),
        hand_picked: None,
        revision: Revision(1),
        binding_ref: Some(format!("fixture-{id}")),
        native_account_id: Some(id.into()),
        manual_hold_until: None,
    }
}

impl Fixture {
    pub fn new() -> Self {
        static NEXT: AtomicUsize = AtomicUsize::new(0);
        let root = std::env::temp_dir().join(format!(
            "switcher-codex-{}-{}",
            std::process::id(),
            NEXT.fetch_add(1, Ordering::Relaxed)
        ));
        fs::create_dir(&root).unwrap();
        let native = root.join(".codex");
        fs::create_dir(&native).unwrap();
        Self {
            native,
            profiles: root.join("profiles"),
            root,
        }
    }

    pub fn profile(&self, id: &str) -> CodexProfile {
        let binding =
            prepare_launch_env_in(&selection(id), None, &self.profiles, &self.native).unwrap();
        let CodexHomeStrategy::Managed(profile) = binding.strategy else {
            panic!()
        };
        fs::write(profile.home.join(".offline-fixture"), "").unwrap();
        fs::write(profile.home.join("auth.json"), id).unwrap();
        profile
    }
}
impl Drop for Fixture {
    fn drop(&mut self) {
        fs::remove_dir_all(&self.root).unwrap();
    }
}
