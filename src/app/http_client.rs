use std::{
    sync::{Arc, OnceLock},
    time::Duration,
};

use futures::{AsyncReadExt as _, future::BoxFuture};
use gpui::http_client::{AsyncBody, HttpClient, Inner, Request, Response, Url, http::HeaderValue};
use reqwest::Client;

const DEFAULT_CONNECT_TIMEOUT: Duration = Duration::from_secs(10);
const DEFAULT_REQUEST_TIMEOUT: Duration = Duration::from_secs(30);
const BROWSER_REQUEST_TIMEOUT: Duration = Duration::from_secs(20);
const GPUI_USER_AGENT: &str = "ralgrum-gpui";

/// Shared stateless HTTP/HTTPS client used across subsystems that do not need
/// an isolated cookie jar. `reqwest::Client` is `Arc`-backed, so cloning shares
/// one TLS root-CA configuration, DNS resolver, and HTTP/2 connection pool.
pub(crate) fn shared_client() -> Client {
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
pub(crate) fn shared_https_client() -> Client {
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
pub(crate) fn shared_browser_https_client() -> Client {
    static CLIENT: OnceLock<Client> = OnceLock::new();
    CLIENT
        .get_or_init(|| {
            Client::builder()
                .https_only(true)
                .connect_timeout(DEFAULT_CONNECT_TIMEOUT)
                .timeout(BROWSER_REQUEST_TIMEOUT)
                .pool_max_idle_per_host(4)
                .user_agent(crate::search::DEEZER_USER_AGENT)
                .build()
                .expect("failed to build shared browser HTTPS client")
        })
        .clone()
}

/// Bridges GPUI's `HttpClient` trait onto the shared `reqwest::Client` and
/// Tokio runtime so GPUI image fetches reuse the same TLS/connection pool.
pub(crate) struct GpuiReqwestClient {
    client: Client,
    runtime: tokio::runtime::Handle,
    user_agent: HeaderValue,
}

impl GpuiReqwestClient {
    pub(crate) fn new(runtime: tokio::runtime::Handle) -> Arc<Self> {
        Arc::new(Self {
            client: shared_client(),
            runtime,
            user_agent: HeaderValue::from_static(GPUI_USER_AGENT),
        })
    }
}

impl HttpClient for GpuiReqwestClient {
    fn user_agent(&self) -> Option<&HeaderValue> {
        Some(&self.user_agent)
    }

    fn proxy(&self) -> Option<&Url> {
        None
    }

    fn send(
        &self,
        req: Request<AsyncBody>,
    ) -> BoxFuture<'static, gpui::Result<Response<AsyncBody>>> {
        let client = self.client.clone();
        let runtime = self.runtime.clone();
        Box::pin(async move {
            let (parts, AsyncBody(inner)) = req.into_parts();
            let body_bytes = match inner {
                Inner::Empty => Vec::new(),
                Inner::Bytes(cursor) => {
                    let pos = cursor.position() as usize;
                    let raw = cursor.into_inner();
                    raw[pos.min(raw.len())..].to_vec()
                }
                Inner::AsyncReader(mut reader) => {
                    let mut buf = Vec::new();
                    reader.read_to_end(&mut buf).await?;
                    buf
                }
            };
            let method = reqwest::Method::from_bytes(parts.method.as_str().as_bytes())?;
            let url = parts.uri.to_string();
            let mut has_user_agent = false;
            let mut headers = Vec::with_capacity(parts.headers.len());
            for (name, value) in &parts.headers {
                if name.as_str().eq_ignore_ascii_case("user-agent") {
                    has_user_agent = true;
                }
                headers.push((name.as_str().to_owned(), value.as_bytes().to_vec()));
            }
            if !has_user_agent {
                headers.push(("user-agent".to_owned(), GPUI_USER_AGENT.as_bytes().to_vec()));
            }

            let response = runtime
                .spawn(async move {
                    let mut builder = client.request(method, url);
                    for (name, value) in headers {
                        builder = builder.header(name, value);
                    }
                    if !body_bytes.is_empty() {
                        builder = builder.body(body_bytes);
                    }
                    let resp = builder.send().await?;
                    let status = resp.status().as_u16();
                    let mut resp_headers = Vec::with_capacity(resp.headers().len());
                    for (name, value) in resp.headers() {
                        resp_headers.push((name.as_str().to_owned(), value.as_bytes().to_vec()));
                    }
                    let bytes = resp.bytes().await?.to_vec();
                    Ok::<_, reqwest::Error>((status, resp_headers, bytes))
                })
                .await
                .map_err(std::io::Error::other)??;

            let (status, resp_headers, bytes) = response;
            let mut builder = Response::builder().status(status);
            for (name, value) in resp_headers {
                builder = builder.header(name.as_str(), value.as_slice());
            }
            Ok(builder.body(AsyncBody::from(bytes))?)
        })
    }
}
