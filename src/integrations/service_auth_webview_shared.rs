//! Shared constants, OAuth/cookie helpers, and IPC framing used by both the
//! main `ralgruM` binary and the Linux `ralgrum-auth-webview` helper process.

#![allow(dead_code)]

use std::{collections::HashMap, time::Duration};

use base64::{Engine as _, engine::general_purpose::URL_SAFE_NO_PAD};
use serde::{Deserialize, Serialize};
use sha2::{Digest, Sha256};
use url::Url;
use uuid::Uuid;

pub(crate) const SOUNDCLOUD_MOBILE_CLIENT_ID: &str = "SSdQ80vM8nLPhbDBylHl2JFK6ElhBr9B";

pub(crate) const DEEZER_LOGIN_URL: &str =
    "https://www.deezer.com/login?redirect_type=page&redirect_link=%2Faccount%2F";
pub(crate) const DEEZER_COOKIE_URL: &str = "https://www.deezer.com/";
pub(crate) const SOUNDCLOUD_LOGIN_URL: &str = "https://soundcloud.com/signin";
pub(crate) const SOUNDCLOUD_COOKIE_URL: &str = "https://soundcloud.com/";
pub(crate) const SOUNDCLOUD_REFRESH_COOKIE_NAME: &str = "oauth_refresh_token";
pub(crate) const SOUNDCLOUD_MOBILE_COOKIE_URL: &str = "https://api-mobile.soundcloud.com/";
pub(crate) const SOUNDCLOUD_AUTHORIZE_URL: &str = "https://secure.soundcloud.com/authorize";
pub(crate) const SOUNDCLOUD_MOBILE_REDIRECT_URI: &str = "sc://auth";
pub(crate) const LOGIN_TIMEOUT: Duration = Duration::from_secs(600);
pub(crate) const POLL_INTERVAL: Duration = Duration::from_millis(500);

pub(crate) const COOKIE_CONSENT_REJECTION_SCRIPT: &str =
    include_str!("service_auth_cookie_consent.js");
/// Deezer only: keeps the Akamai challenge iframe on the initial `sec_cpt`
/// prefix when HTTP/2 responses rotate the cookie mid-challenge.
pub(crate) const DEEZER_CHALLENGE_COOKIE_SCRIPT: &str =
    include_str!("service_auth_deezer_challenge.js");

pub(crate) const HELPER_BINARY_NAME: &str = "ralgrum-auth-webview";
const RESPONSE_PREFIX: &str = "RALGRUM_AUTH_RESPONSE_V1:";
const DIAG_PREFIX: &str = "RALGRUM_AUTH_DIAG:";

#[derive(Clone, Copy, Debug, Eq, PartialEq, Serialize, Deserialize)]
pub(crate) enum AuthService {
    Deezer,
    SoundCloud,
}

impl AuthService {
    pub(crate) const fn as_arg(self) -> &'static str {
        match self {
            Self::Deezer => "deezer",
            Self::SoundCloud => "soundcloud",
        }
    }

    pub(crate) fn from_arg(value: &str) -> Option<Self> {
        match value.trim().to_ascii_lowercase().as_str() {
            "deezer" => Some(Self::Deezer),
            "soundcloud" => Some(Self::SoundCloud),
            _ => None,
        }
    }

    pub(crate) const fn display_name(self) -> &'static str {
        match self {
            Self::Deezer => "Deezer",
            Self::SoundCloud => "SoundCloud",
        }
    }
}

#[derive(Debug, Eq, PartialEq, Serialize, Deserialize)]
pub(crate) struct BrowserCredentials {
    pub(crate) desktop: String,
    pub(crate) mobile_authorization: Option<MobileAuthorization>,
    pub(crate) soundcloud_cookies: Option<String>,
    pub(crate) soundcloud_refresh_token: Option<String>,
    pub(crate) deezer_cookies: Option<String>,
}

#[derive(Debug, Eq, PartialEq, Serialize, Deserialize)]
pub(crate) struct MobileAuthorization {
    pub(crate) code: String,
    pub(crate) verifier: String,
}

#[derive(Debug, Eq, PartialEq, Serialize, Deserialize)]
pub(crate) enum HelperResponse {
    Ok(BrowserCredentials),
    Err(String),
}

pub(crate) fn format_helper_response(result: &Result<BrowserCredentials, String>) -> String {
    let payload = match result {
        Ok(credentials) => HelperResponse::Ok(BrowserCredentials {
            desktop: credentials.desktop.clone(),
            mobile_authorization: credentials.mobile_authorization.as_ref().map(|mobile| {
                MobileAuthorization {
                    code: mobile.code.clone(),
                    verifier: mobile.verifier.clone(),
                }
            }),
            soundcloud_cookies: credentials.soundcloud_cookies.clone(),
            soundcloud_refresh_token: credentials.soundcloud_refresh_token.clone(),
            deezer_cookies: credentials.deezer_cookies.clone(),
        }),
        Err(error) => HelperResponse::Err(error.clone()),
    };
    let json = serde_json::to_string(&payload).unwrap_or_else(|error| {
        format!(
            "{{\"Err\":\"Failed to serialize sign-in helper response: {}\"}}",
            error.to_string().replace('"', "'")
        )
    });
    format!("{RESPONSE_PREFIX}{json}")
}

pub(crate) fn parse_helper_response(stdout: &str) -> Option<Result<BrowserCredentials, String>> {
    let line = stdout
        .lines()
        .rev()
        .find_map(|line| line.strip_prefix(RESPONSE_PREFIX))?;
    let payload: HelperResponse = serde_json::from_str(line).ok()?;
    Some(match payload {
        HelperResponse::Ok(credentials) => Ok(credentials),
        HelperResponse::Err(error) => Err(error),
    })
}

pub(crate) fn format_diagnostic_line(level: &str, message: &str) -> String {
    let sanitized = message.replace(['\r', '\n'], " ");
    format!("{DIAG_PREFIX}{level}:{sanitized}")
}

pub(crate) fn parse_diagnostic_line(line: &str) -> Option<(&'static str, &str)> {
    let rest = line.strip_prefix(DIAG_PREFIX)?;
    let (level, message) = rest.split_once(':')?;
    let normalized = match level {
        "INFO" => "INFO",
        "WARN" => "WARN",
        "ERROR" => "ERROR",
        _ => "INFO",
    };
    Some((normalized, message))
}

pub(crate) fn login_url(service: AuthService) -> &'static str {
    match service {
        AuthService::Deezer => DEEZER_LOGIN_URL,
        AuthService::SoundCloud => SOUNDCLOUD_LOGIN_URL,
    }
}

pub(crate) fn cookie_url(service: AuthService) -> &'static str {
    match service {
        AuthService::Deezer => DEEZER_COOKIE_URL,
        AuthService::SoundCloud => SOUNDCLOUD_COOKIE_URL,
    }
}

pub(crate) fn cookie_name(service: AuthService) -> &'static str {
    match service {
        AuthService::Deezer => "arl",
        AuthService::SoundCloud => "oauth_token",
    }
}

pub(crate) fn find_cookie_value<'a>(
    cookies: impl IntoIterator<Item = (&'a str, &'a str)>,
    expected_name: &str,
) -> Option<String> {
    cookies
        .into_iter()
        .find(|(name, _)| *name == expected_name)
        .map(|(_, value)| value.trim().to_owned())
        .filter(|value| !value.is_empty())
}

pub(crate) fn format_cookie_header<'a>(
    cookies: impl IntoIterator<Item = (&'a str, &'a str)>,
    skip_case_insensitive: Option<&str>,
) -> Option<String> {
    let value = cookies
        .into_iter()
        .filter_map(|(name, value)| {
            let name = name.trim();
            let value = value.trim();
            let skip =
                skip_case_insensitive.is_some_and(|excluded| name.eq_ignore_ascii_case(excluded));
            let valid = !name.is_empty()
                && !value.is_empty()
                && !skip
                && !name.chars().any(char::is_control)
                && !value.chars().any(char::is_control);
            valid.then(|| format!("{name}={value}"))
        })
        .collect::<Vec<_>>()
        .join("; ");
    (!value.is_empty()).then_some(value)
}

/// Extracts the rotating SoundCloud refresh cookie from a harvested
/// soundcloud.com cookie list. The access token cookie is polled
/// separately because the refresh cookie may appear a moment later.
pub(crate) fn soundcloud_refresh_token<'a>(
    cookies: impl IntoIterator<Item = (&'a str, &'a str)>,
) -> Option<String> {
    find_cookie_value(cookies, SOUNDCLOUD_REFRESH_COOKIE_NAME)
}

pub(crate) fn navigation_allowed(raw_url: &str) -> bool {
    Url::parse(raw_url)
        .map(|url| matches!(url.scheme(), "https" | "about"))
        .unwrap_or(false)
}

/// Popup windows opened by OAuth SDKs often start at an empty URL or
/// `about:blank` before the opener assigns `popup.location`. Subsequent
/// navigations inside the popup are still filtered by `navigation_allowed`.
pub(crate) fn popup_navigation_allowed(raw_url: &str) -> bool {
    raw_url.trim().is_empty() || navigation_allowed(raw_url)
}

pub(crate) fn is_soundcloud_redirect(raw_url: &str) -> bool {
    Url::parse(raw_url)
        .map(|url| url.scheme() == "sc" && url.host_str() == Some("auth"))
        .unwrap_or(false)
}

pub(crate) fn pkce_pair() -> (String, String) {
    let verifier = format!("{}{}", Uuid::new_v4().simple(), Uuid::new_v4().simple());
    let challenge = URL_SAFE_NO_PAD.encode(Sha256::digest(verifier.as_bytes()));
    (verifier, challenge)
}

pub(crate) fn soundcloud_authorize_url(challenge: &str, state: &str) -> Result<String, String> {
    let mut url = Url::parse(SOUNDCLOUD_AUTHORIZE_URL).map_err(|error| error.to_string())?;
    url.query_pairs_mut()
        .append_pair("client_id", SOUNDCLOUD_MOBILE_CLIENT_ID)
        .append_pair("redirect_uri", SOUNDCLOUD_MOBILE_REDIRECT_URI)
        .append_pair("response_type", "code")
        .append_pair("code_challenge", challenge)
        .append_pair("code_challenge_method", "S256")
        .append_pair("state", state)
        .append_pair("scope", "non-expiring")
        .append_pair("display", "popup");
    Ok(url.into())
}

pub(crate) fn soundcloud_authorization_code(
    raw_url: &str,
    expected_state: &str,
) -> Result<String, String> {
    let url = Url::parse(raw_url).map_err(|_| "SoundCloud returned an invalid redirect.")?;
    let parameters = url.query_pairs().collect::<HashMap<_, _>>();
    if parameters.get("state").map(|value| value.as_ref()) != Some(expected_state) {
        return Err("SoundCloud returned an invalid mobile authorization state.".into());
    }
    parameters
        .get("code")
        .map(|value| value.trim().to_owned())
        .filter(|value| !value.is_empty())
        .ok_or_else(|| "SoundCloud did not return a mobile authorization code.".into())
}
