use std::{sync::OnceLock, time::Duration};

use reqwest::Client;

use crate::search_models::DEEZER_USER_AGENT;

const DEFAULT_CONNECT_TIMEOUT: Duration = Duration::from_secs(10);
const DEFAULT_REQUEST_TIMEOUT: Duration = Duration::from_secs(30);
const BROWSER_REQUEST_TIMEOUT: Duration = Duration::from_secs(20);

/// Shared stateless HTTP/HTTPS client used across subsystems that do not need
/// an isolated cookie jar. `reqwest::Client` is `Arc`-backed, so cloning shares
/// one TLS root-CA configuration, DNS resolver, and HTTP/2 connection pool.
pub fn shared_client() -> Client {
    static CLIENT: OnceLock<Client> = OnceLock::new();
    CLIENT
        .get_or_init(|| {
            Client::builder()
                .connect_timeout(DEFAULT_CONNECT_TIMEOUT)
                .timeout(DEFAULT_REQUEST_TIMEOUT)
                .build()
                .expect("failed to build shared HTTP client")
        })
        .clone()
}

/// Shared stateless HTTPS-only client for API and stream callers that enforce TLS.
pub fn shared_https_client() -> Client {
    static CLIENT: OnceLock<Client> = OnceLock::new();
    CLIENT
        .get_or_init(|| {
            Client::builder()
                .https_only(true)
                .connect_timeout(DEFAULT_CONNECT_TIMEOUT)
                .timeout(DEFAULT_REQUEST_TIMEOUT)
                .build()
                .expect("failed to build shared HTTPS client")
        })
        .clone()
}

/// Shared stateless HTTPS-only client configured with the browser user agent
/// used by Deezer and SoundCloud web API callers.
pub fn shared_browser_https_client() -> Client {
    static CLIENT: OnceLock<Client> = OnceLock::new();
    CLIENT
        .get_or_init(|| {
            Client::builder()
                .https_only(true)
                .connect_timeout(DEFAULT_CONNECT_TIMEOUT)
                .timeout(BROWSER_REQUEST_TIMEOUT)
                .pool_max_idle_per_host(4)
                .user_agent(DEEZER_USER_AGENT)
                .build()
                .expect("failed to build shared browser HTTPS client")
        })
        .clone()
}
