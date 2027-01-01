//! Explicit native-home setup. Profile selection never implicitly installs a listener route.
use crate::{files, CodexError, Result};
use serde_json::{json, Value};
use std::ops::Range;
use std::path::Path;
use switcher_domain::AccountId;

const SELECT: &str = "model_provider = \"switcher\"\n";
const HEADER: &str = "[model_providers.switcher]";
const MARK: &str = "# switcher-codex-v1 ";
const LEGACY_BACKUP: &str = ".switcher-legacy.json";

fn provider(port: u16) -> String {
    format!("{HEADER}\nname = \"Switcher\"\nbase_url = \"http://127.0.0.1:{port}/codex/v1\"\nwire_api = \"responses\"\nrequires_openai_auth = true\n")
}

#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub enum AuthStore {
    File,
    Keyring,
    Auto,
    Unknown,
}

#[derive(Debug, Eq, PartialEq)]
pub enum HandBack {
    PreserveExisting,
    Eligible(AccountId),
    NoSelection,
    NoInstallation,
    Ineligible(AuthStore),
}

/// Eligibility only. Never opens, copies or replaces a login.
pub fn hand_back(home: &Path, selected: Option<&AccountId>) -> Result<HandBack> {
    if !home.try_exists()? {
        return Ok(HandBack::NoInstallation);
    }
    if files::regular(&home.join("auth.json"))? {
        return Ok(HandBack::PreserveExisting);
    }
    let store = auth_store(home)?;
    if store != AuthStore::File {
        return Ok(HandBack::Ineligible(store));
    }
    Ok(selected
        .cloned()
        .map_or(HandBack::NoSelection, HandBack::Eligible))
}

pub(crate) fn auth_store(home: &Path) -> Result<AuthStore> {
    let text = files::read(&home.join("config.toml"))?.unwrap_or_default();
    Ok(Layout::parse(&text)?.store)
}

#[derive(Debug, PartialEq, Eq)]
pub enum ConfigStatus {
    Clean,
    SwitcherConfigured,
    AlternateProviderSelected(String),
    LegacySwitcherPresent,
}

/// Stored as a single TOML comment adjoining the owned block. The undo record
/// and the edit therefore commit in the same rename, even during reselect.
#[derive(Debug, PartialEq, Eq)]
pub struct ConfigBackup {
    pub previous_selector: Option<String>,
    pub created_file: bool,
}

impl ConfigBackup {
    fn marker(&self) -> String {
        format!(
            "{MARK}{}\n",
            json!([self.previous_selector, self.created_file])
        )
    }

    fn parse(line: &str) -> Result<Self> {
        let value: Value =
            serde_json::from_str(&line[MARK.len()..]).map_err(|_| CodexError::ConfigConflict)?;
        let backup = Self {
            previous_selector: value[0].as_str().map(String::from),
            created_file: value[1].as_bool().ok_or(CodexError::ConfigConflict)?,
        };
        if backup.marker() != line {
            return Err(CodexError::ConfigConflict);
        }
        if let Some(s) = &backup.previous_selector {
            literal(s)?;
        }
        Ok(backup)
    }
}

struct Layout {
    selector: Option<Range<usize>>,
    store: AuthStore,
    block: Option<Range<usize>>,
    backup: Option<ConfigBackup>,
}

fn literal(s: &str) -> Result<&str> {
    let quote = s
        .chars()
        .next()
        .filter(|c| matches!(c, '"' | '\''))
        .ok_or(CodexError::ConfigConflict)?;
    s[1..]
        .strip_suffix(quote)
        .filter(|v| !v.contains([quote, '\\', '\n', '\r']))
        .ok_or(CodexError::ConfigConflict)
}

// Group multiline values before looking for headers or root assignments.
// Keep the original byte ranges, including comments and line endings.
fn statements(text: &str) -> Result<Vec<&str>> {
    let mut lines = Vec::new();
    let mut start = 0;
    let mut brackets = Vec::new();
    let mut quote: Option<(u8, bool)> = None;
    let bytes = text.as_bytes();
    let mut i = 0;
    while i < bytes.len() {
        let b = bytes[i];
        if let Some((delimiter, multiline)) = quote {
            if delimiter == b'"' && b == b'\\' {
                i += 2;
                continue;
            }
            if b == b'\n' && !multiline {
                return Err(CodexError::ConfigConflict);
            }
            if b == delimiter {
                if !multiline {
                    quote = None;
                } else if bytes[i..].starts_with(&[b; 3]) {
                    i += 2;
                    while bytes.get(i + 1) == Some(&b) {
                        i += 1;
                    }
                    quote = None;
                }
            }
        } else {
            match b {
                b'#' => {
                    i += bytes[i..]
                        .iter()
                        .position(|&x| x == b'\n')
                        .unwrap_or(bytes.len() - i);
                    continue;
                }
                b'"' | b'\'' => {
                    let triple = bytes[i..].starts_with(&[b; 3]);
                    if triple {
                        i += 2;
                    }
                    quote = Some((b, triple));
                }
                b'[' => brackets.push(b']'),
                b'{' => brackets.push(b'}'),
                b']' | b'}' if brackets.pop() != Some(b) => return Err(CodexError::ConfigConflict),
                b'\n' if brackets.is_empty() => {
                    lines.push(&text[start..=i]);
                    start = i + 1;
                }
                _ => (),
            }
        }
        i += 1;
    }
    if quote.is_some() || !brackets.is_empty() {
        return Err(CodexError::ConfigConflict);
    }
    if start < text.len() {
        lines.push(&text[start..]);
    }
    Ok(lines)
}

impl Layout {
    fn selected<'a>(&self, text: &'a str) -> Option<&'a str> {
        self.selector.clone().map(|r| &text[r.start + 1..r.end - 1])
    }

    // Only operate on unambiguous single-line root selectors and complete,
    // recognized tables. Reject uncertain ownership instead of rewriting TOML.
    fn parse(text: &str) -> Result<Self> {
        let conflict = CodexError::ConfigConflict;
        let mut layout = Self {
            selector: None,
            store: AuthStore::File,
            block: None,
            backup: None,
        };
        let mut root = true;
        let mut offset = 0;
        let mut marker = None;
        let mut table = None;
        let mut store_seen = false;
        for line in statements(text)? {
            let start = offset;
            offset += line.len();
            let trimmed = line.trim();
            if line.starts_with(MARK) {
                if marker.replace(start).is_some() {
                    return Err(conflict);
                }
                layout.backup = Some(ConfigBackup::parse(line)?);
            }
            if trimmed.is_empty() || trimmed.starts_with('#') {
                continue;
            }
            if trimmed.starts_with('[') {
                root = false;
                if let Some(at) = table.take() {
                    layout.block = Some(at..start);
                }
                let header = trimmed.split('#').next().unwrap().trim();
                if header == HEADER {
                    if layout.block.is_some() {
                        return Err(conflict);
                    }
                    table = Some(start);
                } else if header.contains("model_providers")
                    && (header.contains("switcher") || header.contains('\\'))
                {
                    return Err(conflict);
                }
                continue;
            }
            if !root {
                continue;
            }
            let Some((key, value)) = line.split_once('=') else {
                return Err(conflict);
            };
            let key = key.trim();
            if key.contains('\\') || key.starts_with("model_providers") {
                return Err(conflict);
            }
            let key = key.trim_matches(['"', '\'']);
            if !matches!(key, "model_provider" | "cli_auth_credentials_store") {
                continue;
            }
            let token = value.split('#').next().unwrap().trim();
            let name = literal(token)?;
            if key == "model_provider" {
                let at = offset - value.trim_start().len();
                if layout.selector.replace(at..at + token.len()).is_some() {
                    return Err(conflict);
                }
            } else {
                if store_seen {
                    return Err(conflict);
                }
                store_seen = true;
                layout.store = match name {
                    "file" => AuthStore::File,
                    "keyring" => AuthStore::Keyring,
                    "auto" => AuthStore::Auto,
                    _ => AuthStore::Unknown,
                };
            }
        }
        if let Some(at) = table {
            layout.block = Some(at..offset);
        }
        if let Some(range) = &mut layout.block {
            let block = &text[range.clone()];
            let port = block
                .split_once("http://127.0.0.1:")
                .and_then(|(_, s)| s.split_once('/'))
                .and_then(|(p, _)| p.parse::<u16>().ok())
                .filter(|p| *p > 0)
                .ok_or(CodexError::ConfigConflict)?;
            let mut expected = provider(port);
            if block.starts_with(&format!("{HEADER}\r\n")) {
                expected = expected.replace('\n', "\r\n");
            }
            let tail = block
                .strip_prefix(&expected)
                .ok_or(CodexError::ConfigConflict)?;
            if tail
                .lines()
                .any(|s| !s.trim().is_empty() && !s.trim_start().starts_with('#'))
            {
                return Err(conflict);
            }
            range.end = range.start + expected.len();
            if let Some(at) = marker {
                if port != 8787
                    || at == 0
                    || at >= range.start
                    || !text[..at].ends_with('\n')
                    || text[at..range.start] != layout.backup.as_ref().unwrap().marker()
                {
                    return Err(conflict);
                }
                // Keep a separator when the user appended a section and the
                // original content did not end in a newline.
                range.start = if !text[..at - 1].ends_with('\n')
                    && range.end < text.len()
                    && !text[range.end..].starts_with('\n')
                {
                    at
                } else {
                    at - 1
                };
            }
        } else if marker.is_some() || layout.selected(text) == Some("switcher") {
            return Err(conflict);
        }
        Ok(layout)
    }
}

pub fn inspect_config(home: &Path) -> Result<ConfigStatus> {
    let text = files::read(&home.join("config.toml"))?.unwrap_or_default();
    let layout = Layout::parse(&text)?;
    if layout.block.is_some() && layout.backup.is_none() {
        return Ok(ConfigStatus::LegacySwitcherPresent);
    }
    Ok(match layout.selected(&text) {
        Some("switcher") => ConfigStatus::SwitcherConfigured,
        Some(p) => ConfigStatus::AlternateProviderSelected(p.to_owned()),
        None => ConfigStatus::Clean,
    })
}

pub fn install_config(home: &Path) -> Result<ConfigBackup> {
    install(home, false)
}
pub fn reselect_switcher(home: &Path) -> Result<ConfigBackup> {
    install(home, true)
}
pub use install_config as setup_codex_config;
pub use reselect_switcher as reselect;
pub use restore_config as restore_codex_config;

fn install(home: &Path, reselect: bool) -> Result<ConfigBackup> {
    files::directory(home)?;
    let _guard = files::lock(home)?;
    let path = home.join("config.toml");
    let old = files::read(&path)?;
    let mut text = old.clone().unwrap_or_default();
    let layout = Layout::parse(&text)?;
    if let Some(range) = layout.block {
        let backup = layout.backup.ok_or(CodexError::ConfigConflict)?;
        if layout
            .selector
            .clone()
            .is_some_and(|r| &text[r] == "\"switcher\"")
        {
            return Ok(backup);
        }
        if !reselect {
            return Err(CodexError::ConfigConflict);
        }
        text.replace_range(range, "");
    }
    let previous_selector = if let Some(range) = layout.selector {
        let token = text[range.clone()].to_owned();
        text.replace_range(range, "\"switcher\"");
        Some(token)
    } else {
        text.insert_str(0, SELECT);
        None
    };
    let backup = ConfigBackup {
        previous_selector,
        created_file: old.is_none(),
    };
    text.push('\n');
    text.push_str(&backup.marker());
    text.push_str(&provider(8787));
    Layout::parse(&text)?;
    files::replace(&path, old.as_deref(), Some(&text))?;
    Ok(backup)
}

pub fn restore_config(home: &Path) -> Result<()> {
    remove(home, false)
}
pub fn remove_legacy(home: &Path) -> Result<()> {
    remove(home, true)
}

fn remove(home: &Path, legacy: bool) -> Result<()> {
    if !home.try_exists()? {
        return Ok(());
    }
    let _guard = files::lock(home)?;
    let path = home.join("config.toml");
    let Some(old) = files::read(&path)? else {
        return Ok(());
    };
    let layout = Layout::parse(&old)?;
    let Some(range) = layout.block.clone() else {
        return Ok(());
    };
    if legacy && layout.backup.is_some() {
        return Ok(());
    }
    if !legacy && layout.backup.is_none() {
        return Err(CodexError::ConfigConflict);
    }
    let mut text = old.clone();
    text.replace_range(range, "");
    if layout.selected(&old) == Some("switcher") {
        let selector = layout.selector.unwrap();
        if let Some(previous) = layout
            .backup
            .as_ref()
            .and_then(|b| b.previous_selector.as_ref())
        {
            text.replace_range(selector, previous);
        } else {
            let start = text[..selector.start].rfind('\n').map_or(0, |i| i + 1);
            let selection_line = if text[start..].starts_with(SELECT) {
                SELECT
            } else if legacy && text[start..].starts_with("model_provider = \"switcher\"\r\n") {
                "model_provider = \"switcher\"\r\n"
            } else {
                return Err(CodexError::ConfigConflict);
            };
            text.replace_range(start..start + selection_line.len(), "");
        }
    }
    Layout::parse(&text)?;
    if legacy {
        let path = home.join(LEGACY_BACKUP);
        let saved = files::read(&path)?;
        let record = json!([old, text]).to_string();
        if saved.as_ref().is_some_and(|s| s != &record) {
            return Err(CodexError::ConfigConflict);
        }
        files::replace(&path, saved.as_deref(), Some(&record))?;
    }
    let delete = text.is_empty() && layout.backup.is_some_and(|b| b.created_file);
    files::replace(&path, Some(&old), (!delete).then_some(text.as_str()))
}

/// Roll back an explicit legacy cleanup only if the cleaned file still matches.
pub fn restore_legacy(home: &Path) -> Result<()> {
    let _guard = files::lock(home)?;
    let backup = home.join(LEGACY_BACKUP);
    let Some(saved) = files::read(&backup)? else {
        return Ok(());
    };
    let (before, after): (String, String) =
        serde_json::from_str(&saved).map_err(|_| CodexError::ConfigConflict)?;
    let path = home.join("config.toml");
    let current = files::read(&path)?;
    if current.as_ref() != Some(&before) {
        files::replace(&path, Some(&after), Some(&before))?;
    }
    files::replace(&backup, Some(&saved), None)
}
