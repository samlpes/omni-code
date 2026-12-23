//! OpenAI-compatible endpoint settings. Endpoint rows live in SQLite; their
//! API keys live only in the OS keyring (Keychain, Credential Manager,
//! Secret Service).

use crate::AppState;
use crate::commands::{CmdError, CmdResult};
use omni_agentloop::{ApiAdapter, KeyLookup};
use omni_core::{Endpoint, ProviderId};
use serde::Serialize;
use std::sync::Arc;
use tauri::State;

const KEYRING_SERVICE: &str = "dev.omnicode.desktop";

fn entry(name: &str) -> Result<keyring::Entry, CmdError> {
    keyring::Entry::new(KEYRING_SERVICE, &format!("endpoint:{name}"))
        .map_err(|e| CmdError::Invalid(format!("OS keyring unavailable: {e}")))
}

pub fn key_lookup() -> KeyLookup {
    Arc::new(|name| entry(name).ok()?.get_password().ok())
}

#[derive(Serialize)]
pub struct EndpointView {
    #[serde(flatten)]
    endpoint: Endpoint,
    has_key: bool,
}

#[tauri::command(async)]
pub fn list_endpoints(state: State<'_, AppState>) -> CmdResult<Vec<EndpointView>> {
    let lookup = key_lookup();
    Ok(state
        .store()
        .list_endpoints()?
        .into_iter()
        .map(|endpoint| EndpointView {
            has_key: lookup(&endpoint.name).is_some(),
            endpoint,
        })
        .collect())
}

/// Creates or updates an endpoint. `api_key`: `None` keeps the stored key,
/// an empty string deletes it.
#[tauri::command(async)]
pub fn save_endpoint(
    state: State<'_, AppState>,
    endpoint: Endpoint,
    api_key: Option<String>,
) -> CmdResult<()> {
    let endpoint = Endpoint {
        name: endpoint.name.trim().to_string(),
        base_url: endpoint.base_url.trim().trim_end_matches('/').to_string(),
        models: endpoint
            .models
            .iter()
            .map(|m| m.trim().to_string())
            .filter(|m| !m.is_empty())
            .collect(),
    };
    if !(endpoint.base_url.starts_with("http://") || endpoint.base_url.starts_with("https://")) {
        return Err(CmdError::Invalid(
            "The base URL must start with http:// or https://".into(),
        ));
    }
    if endpoint.models.is_empty() {
        return Err(CmdError::Invalid("Add at least one model id".into()));
    }
    state.store().save_endpoint(&endpoint)?;
    match api_key.as_deref().map(str::trim) {
        Some("") => {
            let _ = entry(&endpoint.name)?.delete_credential();
        }
        Some(key) => entry(&endpoint.name)?
            .set_password(key)
            .map_err(|e| CmdError::Invalid(format!("Could not save the key: {e}")))?,
        None => {}
    }
    state
        .manager
        .set_adapter(Arc::new(ApiAdapter::new(endpoint, key_lookup())));
    Ok(())
}

#[tauri::command(async)]
pub fn remove_endpoint(state: State<'_, AppState>, name: String) -> CmdResult<()> {
    state.store().remove_endpoint(&name)?;
    if let Ok(e) = entry(&name) {
        let _ = e.delete_credential();
    }
    state
        .manager
        .remove_adapter(&ProviderId::OpenAiCompat(name));
    Ok(())
}
