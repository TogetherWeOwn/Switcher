use crate::support::Fixture;
use std::fs;
use switcher_domain::AccountId;
use switcher_harness_codex::{setup::*, CodexError};

#[test]
fn round_trip_preserves_previous_selection_comments_and_external_edits() {
    let f = Fixture::new();
    let home = &f.native;
    let path = home.join("config.toml");
    let original="# user\nmodel_provider  =  'other'  # keep\n[projects.\"/tmp\"]\ntrust_level = \"trusted\"";
    fs::write(&path, original).unwrap();
    assert_eq!(
        inspect_config(home).unwrap(),
        ConfigStatus::AlternateProviderSelected("other".into())
    );
    let backup = install_config(home).unwrap();
    assert_eq!(install_config(home).unwrap(), backup);
    assert_eq!(reselect_switcher(home).unwrap(), backup);
    assert_eq!(
        inspect_config(home).unwrap(),
        ConfigStatus::SwitcherConfigured
    );
    let managed = fs::read_to_string(&path).unwrap();
    assert!(managed.contains("model_provider  =  \"switcher\"  # keep"));
    let extra = "\n[features]\nexample = true\n";
    fs::write(&path, format!("{managed}{extra}")).unwrap();
    remove_legacy(home).unwrap();
    restore_config(home).unwrap();
    restore_config(home).unwrap();
    assert_eq!(
        fs::read_to_string(path).unwrap(),
        format!("{original}{extra}")
    );
}

#[test]
fn explicit_reselect_remembers_new_choice() {
    let f = Fixture::new();
    let home = &f.native;
    let path = home.join("config.toml");
    install_config(home).unwrap();
    let installed = fs::read_to_string(&path).unwrap();
    fs::write(&path, installed.replacen("\"switcher\"", "\"custom\"", 1)).unwrap();
    assert!(matches!(
        install_config(home),
        Err(CodexError::ConfigConflict)
    ));
    reselect_switcher(home).unwrap();
    assert_eq!(
        inspect_config(home).unwrap(),
        ConfigStatus::SwitcherConfigured
    );
    restore_config(home).unwrap();
    assert_eq!(
        fs::read_to_string(path).unwrap(),
        "model_provider = \"custom\"\n"
    );
}

#[test]
fn interrupted_and_repeated_restore_of_created_config() {
    let f = Fixture::new();
    let home = &f.native;
    let path = home.join("config.toml");
    assert_eq!(inspect_config(home).unwrap(), ConfigStatus::Clean);
    setup_codex_config(home).unwrap();
    fs::write(home.join(".switcher-123-45.tmp"), "partial").unwrap();
    restore_codex_config(home).unwrap();
    restore_codex_config(home).unwrap();
    assert!(!path.exists());
    install_config(home).unwrap();
    restore_config(home).unwrap();
    assert!(!path.exists());
}

#[test]
fn legacy_cleanup_requires_recognized_block_and_can_be_reversed() {
    let f = Fixture::new();
    let home = &f.native;
    let path = home.join("config.toml");
    let original="model_provider = \"switcher\"\n# retain\n[model_providers.switcher]\nname = \"Switcher\"\nbase_url = \"http://127.0.0.1:8787/codex/v1\"\nwire_api = \"responses\"\nrequires_openai_auth = true\n[features]\nfoo = false\n";
    fs::write(&path, original).unwrap();
    assert_eq!(
        inspect_config(home).unwrap(),
        ConfigStatus::LegacySwitcherPresent
    );
    assert!(restore_config(home).is_err());
    remove_legacy(home).unwrap();
    remove_legacy(home).unwrap();
    assert_eq!(
        fs::read_to_string(&path).unwrap(),
        "# retain\n[features]\nfoo = false\n"
    );
    restore_legacy(home).unwrap();
    restore_legacy(home).unwrap();
    assert_eq!(fs::read_to_string(&path).unwrap(), original);
    let changed = original.replace("127.0.0.1", "elsewhere");
    fs::write(&path, &changed).unwrap();
    assert!(remove_legacy(home).is_err());
    assert_eq!(fs::read_to_string(&path).unwrap(), changed);
}

#[test]
fn refuse_to_erase_modified_owned_settings() {
    let f = Fixture::new();
    let path = f.native.join("config.toml");
    install_config(&f.native).unwrap();
    let modified = fs::read_to_string(&path).unwrap() + "custom = true\n";
    fs::write(&path, &modified).unwrap();
    assert!(restore_config(&f.native).is_err());
    assert_eq!(fs::read_to_string(path).unwrap(), modified);
}

#[test]
fn hand_back_is_read_only_and_only_offers_file_storage() {
    let f = Fixture::new();
    let id = AccountId::new("A").unwrap();
    assert_eq!(
        hand_back(&f.root.join("absent"), Some(&id)).unwrap(),
        HandBack::NoInstallation
    );
    assert_eq!(hand_back(&f.native, None).unwrap(), HandBack::NoSelection);
    assert_eq!(
        hand_back(&f.native, Some(&id)).unwrap(),
        HandBack::Eligible(id.clone())
    );
    for (name, store) in [
        ("keyring", AuthStore::Keyring),
        ("auto", AuthStore::Auto),
        ("something", AuthStore::Unknown),
    ] {
        fs::write(
            f.native.join("config.toml"),
            format!("cli_auth_credentials_store = '{name}'\n"),
        )
        .unwrap();
        assert_eq!(
            hand_back(&f.native, Some(&id)).unwrap(),
            HandBack::Ineligible(store)
        );
    }
    fs::write(f.native.join("auth.json"), "existing").unwrap();
    assert_eq!(
        hand_back(&f.native, Some(&id)).unwrap(),
        HandBack::PreserveExisting
    );
    assert_eq!(
        fs::read_to_string(f.native.join("auth.json")).unwrap(),
        "existing"
    );
}

#[test]
fn multiline_values_and_appended_section_survive_restore() {
    let f = Fixture::new();
    let path = f.native.join("config.toml");
    let original = r#"instructions = """
[model_providers.switcher]
model_provider = "inside a string"
"""
args = [
    "a", # comment
    "]",
]
cli_auth_credentials_store = "keyring""#;
    fs::write(&path, original).unwrap();
    install_config(&f.native).unwrap();
    let current = fs::read_to_string(&path).unwrap();
    let section = "[features]\nexample = true\n";
    fs::write(&path, current + section).unwrap();
    restore_config(&f.native).unwrap();
    assert_eq!(
        fs::read_to_string(&path).unwrap(),
        format!("{original}\n{section}")
    );
    assert_eq!(
        hand_back(&f.native, None).unwrap(),
        HandBack::Ineligible(AuthStore::Keyring)
    );
}
