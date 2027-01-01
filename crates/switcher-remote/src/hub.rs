//! T3 management operations. No arbitrary HTTP request representation crosses
//! the harness boundary. Mount only behind local management authentication.
use serde_json::{json, Value};
use switcher_domain::{AccountId, Provider, UsageWindow, WindowKind};
use switcher_state::{StateError, StateStore};

#[derive(Debug)]
pub enum HubError {
    UnknownRoute,
    Forbidden,
    Unavailable,
    State(StateError),
}

impl From<StateError> for HubError {
    fn from(e: StateError) -> Self {
        Self::State(e)
    }
}

pub trait OfficialHarness {
    fn quota(
        &mut self,
        provider: Provider,
        account: &AccountId,
    ) -> Result<Vec<UsageWindow>, HubError>;
}

/// Binding references come exclusively from the host's local registry.
/// StateStore requires the unchanged reference for a full record update.
pub struct ManagementHub<'a> {
    pub store: &'a mut StateStore,
    pub bindings: &'a std::collections::HashMap<AccountId, String>,
    pub harness: &'a mut dyn OfficialHarness,
}

impl ManagementHub<'_> {
    pub fn handle(&mut self, method: &str, path: &str, body: &Value) -> Result<Value, HubError> {
        let query = match (method, path) {
            ("GET", "/v0/management/auth-files") => {
                let files = self.store.account_identities()?.into_iter().map(|(provider, id, email)|
                    json!({"provider":provider.as_str(), "id":id.as_str(), "email":email})).collect::<Vec<_>>();
                return Ok(json!({"files":files}));
            }
            ("POST", "/v0/management/reset-quota") => false,
            ("POST", "/v0/management/api-call") => true,
            _ => return Err(HubError::UnknownRoute),
        };
        let fields = body.as_object().ok_or(HubError::Forbidden)?;
        if fields.len() != 1 + usize::from(query) || (query && body["operation"] != "quota") {
            return Err(HubError::Forbidden);
        }
        let (provider, id, _) = self
            .store
            .account_identities()?
            .into_iter()
            .find(|(_, id, _)| body["account_id"] == id.as_str())
            .ok_or(HubError::Forbidden)?;
        let state = self.store.load_provider_state(provider)?;
        let account = state.account(&id).ok_or(HubError::Unavailable)?;
        if query {
            if account.inactive || !account.has_binding || account.health.needs_relogin {
                return Err(HubError::Unavailable);
            }
            let windows = self.harness.quota(provider, &id)?.into_iter().map(|w| {
                let kind = match &w.kind {
                    WindowKind::Weekly => "weekly",
                    WindowKind::Monthly => "monthly",
                    WindowKind::Session => "session",
                    WindowKind::Fable => "fable",
                    WindowKind::ModelSpecific(model) => model.as_str(),
                };
                json!({"kind":kind, "used_percent":w.used_percent.get(), "resets_at":w.resets_at.map(|t|t.0)})
            }).collect::<Vec<_>>();
            return Ok(json!({"windows":windows}));
        }
        if account.exhausted_until.is_some() {
            let binding = self.bindings.get(&id).ok_or(HubError::Unavailable)?;
            if self.store.account_for_binding(provider, binding)?.as_ref() != Some(&id) {
                return Err(HubError::Unavailable);
            }
            let mut updated = account.clone();
            updated.exhausted_until = None;
            self.store
                .upsert_account(provider, &updated, Some(binding))?;
        }
        Ok(json!({"account_id":id.as_str(),"local_exhaustion_cleared":true}))
    }
}
