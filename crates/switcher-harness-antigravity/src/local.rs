//! Only a manual action can change the selected profile. Neither quota
//! observations nor the clock have mutable access to the selection.
use crate::observe::{login_in, usage_in, Usage};
use serde_json::{json, Value};
use std::io;
use std::path::{Path, PathBuf};
use switcher_domain::{AccountId, Timestamp};
use switcher_launch::ResolvedTarget;

#[derive(Clone, Debug, Default, PartialEq, Eq)]
pub enum LocalModeState {
    #[default]
    Unprompted,
    Offered(AccountId),
    Dismissed,
    Enabled {
        multi_account: bool,
    },
    Disabled,
}

#[derive(Clone, Debug, Default)]
pub struct LocalMode {
    state: LocalModeState,
    selected: Option<(AccountId, PathBuf)>,
}

fn denied() -> io::Error {
    io::Error::new(
        io::ErrorKind::PermissionDenied,
        "Antigravity mode does not permit this operation",
    )
}

impl LocalMode {
    pub fn state(&self) -> &LocalModeState {
        &self.state
    }

    /// The caller can persist the prompt decision separately from the account.
    pub fn restore(state: LocalModeState) -> Self {
        Self {
            state,
            selected: None,
        }
    }

    pub fn offer(&mut self, observed: Option<AccountId>) -> bool {
        if let (LocalModeState::Unprompted, Some(account)) = (&self.state, observed) {
            self.state = LocalModeState::Offered(account);
            true
        } else {
            false
        }
    }

    pub fn dismiss(&mut self) -> io::Result<()> {
        if !matches!(self.state, LocalModeState::Offered(_)) {
            return Err(denied());
        }
        self.state = LocalModeState::Dismissed;
        Ok(())
    }

    /// Also available as an explicit action after dismissal or disable.
    pub fn enable(&mut self) {
        if !matches!(self.state, LocalModeState::Enabled { .. }) {
            self.state = LocalModeState::Enabled {
                multi_account: false,
            };
        }
    }

    pub fn disable(&mut self) {
        self.selected = None;
        self.state = LocalModeState::Disabled;
    }

    pub fn set_multi_account(&mut self, enabled: bool) -> io::Result<()> {
        let LocalModeState::Enabled { multi_account } = &mut self.state else {
            return Err(denied());
        };
        *multi_account = enabled;
        if !enabled {
            self.selected = None;
        }
        Ok(())
    }

    fn require_multi(&self) -> io::Result<()> {
        if matches!(
            self.state,
            LocalModeState::Enabled {
                multi_account: true
            }
        ) {
            Ok(())
        } else {
            Err(denied())
        }
    }

    /// Use a separately prepared home, signed in by the official CLI.
    /// Check the observed account before committing a manual choice.
    pub fn manual_select(
        &mut self,
        target: &ResolvedTarget,
        account: AccountId,
        home: &Path,
    ) -> io::Result<()> {
        self.require_multi()?;
        verify(target, &account, home)?;
        self.selected = Some((account, home.into()));
        Ok(())
    }

    pub fn selected(&self) -> Option<(&AccountId, &Path)> {
        self.selected
            .as_ref()
            .map(|(id, home)| (id, home.as_path()))
    }

    pub fn sync(
        &self,
        target: &ResolvedTarget,
        at: Timestamp,
        antigravity_other_models: bool,
    ) -> io::Result<(AccountId, Usage)> {
        if !matches!(self.state, LocalModeState::Enabled { .. }) {
            return Err(denied());
        }
        if let Some((id, home)) = self.selected() {
            return self
                .poll(target, id, home, at, antigravity_other_models)
                .map(|u| (id.clone(), u));
        }
        let id = login_in(target, None)?.ok_or_else(denied)?;
        Ok((id, usage_in(target, None, at, antigravity_other_models)?))
    }

    /// Poll an authorized profile without selecting it or touching the native login.
    pub fn poll(
        &self,
        target: &ResolvedTarget,
        account: &AccountId,
        home: &Path,
        at: Timestamp,
        antigravity_other_models: bool,
    ) -> io::Result<Usage> {
        self.require_multi()?;
        verify(target, account, home)?;
        usage_in(target, Some(home), at, antigravity_other_models)
    }

    /// Apply to the caller's settings document. Leave a custom statusLine
    /// (including disabled hooks) intact. Remove only our own exact entry.
    pub fn configure_status_line(
        &self,
        settings: &mut Value,
        formatter: &Path,
        other: bool,
    ) -> io::Result<bool> {
        let doc = settings
            .as_object_mut()
            .ok_or_else(|| io::Error::other("expected agy settings object"))?;
        let path = formatter
            .to_str()
            .filter(|_| formatter.is_absolute())
            .ok_or_else(|| io::Error::other("expected absolute formatter path"))?;
        let hook = |others| {
            json!({
                "type":"command", "enabled":true, "stack_with_default":true,
                "command":format!("'{}'{}", path.replace('\'', "'\\''"), if others { " --other-models" } else { "" })
            })
        };
        let ours = doc
            .get("statusLine")
            .is_some_and(|h| *h == hook(false) || *h == hook(true));
        match self.state {
            LocalModeState::Enabled { .. } if ours || !doc.contains_key("statusLine") => {
                if doc.get("statusLine") != Some(&hook(other)) {
                    doc.insert("statusLine".into(), hook(other));
                    return Ok(true);
                }
            }
            LocalModeState::Disabled if ours => {
                doc.remove("statusLine");
                return Ok(true);
            }
            _ => (),
        }
        Ok(false)
    }
}

fn verify(target: &ResolvedTarget, account: &AccountId, home: &Path) -> io::Result<()> {
    if !home.is_absolute() || !home.is_dir() {
        return Err(io::Error::new(
            io::ErrorKind::InvalidInput,
            "expected absolute agy profile home",
        ));
    }
    if login_in(target, Some(home))?.as_ref() != Some(account) {
        return Err(io::Error::other("agy profile identity mismatch"));
    }
    Ok(())
}
