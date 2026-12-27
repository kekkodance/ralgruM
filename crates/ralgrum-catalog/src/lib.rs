pub mod account_session;
pub mod integrations;
pub mod library;
pub mod lyrics;
pub mod search;
pub mod session_protection;

pub use integrations::{service_auth, service_auth_webview, soundcloud_oauth};
pub use ralgrum_core::diagnostics;
pub use ralgrum_core::domain::smart_mix_title;
pub use ralgrum_core::paths;
pub use ralgrum_core::provider_response;
#[cfg(windows)]
pub use ralgrum_core::windows_chrome;

pub(crate) mod app {
    pub(crate) use ralgrum_core::http_client;
}
