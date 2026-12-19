//! The API-provider registry and the [`ApiProvider`] trait.
//!
//! This module keeps a process-global map from `api` name to provider.
//! Callers can register, look up, clear, or unregister providers by source id.
//! Tests use source ids to isolate and tear down temporary providers.

use std::collections::HashMap;
use std::sync::{Arc, Mutex, OnceLock};

pub use sawyer_runtime_interfaces::ApiProvider;

struct Registered {
    provider: Arc<dyn ApiProvider>,
    source_id: Option<String>,
}

fn registry() -> &'static Mutex<HashMap<String, Registered>> {
    static REG: OnceLock<Mutex<HashMap<String, Registered>>> = OnceLock::new();
    REG.get_or_init(|| Mutex::new(HashMap::new()))
}

fn lock() -> std::sync::MutexGuard<'static, HashMap<String, Registered>> {
    // A poisoned registry mutex means a prior holder panicked; recover the map
    // rather than cascading the panic, since the map itself is still valid.
    registry().lock().unwrap_or_else(|p| p.into_inner())
}

/// Register a provider under its `api()` key, replacing any existing entry.
pub fn register_api_provider(provider: Arc<dyn ApiProvider>) {
    register_api_provider_with_source(provider, None);
}

/// Register with a `source_id` so a group of providers can be removed together
/// via [`unregister_api_providers`].
pub fn register_api_provider_with_source(
    provider: Arc<dyn ApiProvider>,
    source_id: Option<String>,
) {
    let api = provider.api().to_string();
    lock().insert(
        api,
        Registered {
            provider,
            source_id,
        },
    );
}

/// Look up the provider registered for `api`.
pub fn get_api_provider(api: &str) -> Option<Arc<dyn ApiProvider>> {
    lock().get(api).map(|r| r.provider.clone())
}

/// Remove every provider registered with the given `source_id`.
pub fn unregister_api_providers(source_id: &str) {
    lock().retain(|_, entry| entry.source_id.as_deref() != Some(source_id));
}

/// Remove all registered providers.
pub fn clear_api_providers() {
    lock().clear();
}
