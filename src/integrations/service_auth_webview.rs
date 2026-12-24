use crate::service_auth::Service;

#[derive(Debug)]
pub(crate) struct BrowserCredentials {
    pub(crate) desktop: String,
    pub(crate) mobile_authorization: Option<MobileAuthorization>,
    pub(crate) soundcloud_cookies: Option<String>,
    pub(crate) soundcloud_refresh_token: Option<String>,
    pub(crate) deezer_cookies: Option<String>,
}

#[derive(Debug)]
pub(crate) struct MobileAuthorization {
    pub(crate) code: String,
    pub(crate) verifier: String,
}

/// Helpers shared by every platform backend of the sign-in webview: the
/// service endpoint constants, the login timeouts, the PKCE plumbing, the
/// cookie jar harvesting rules, and the private browser profile lifecycle.
/// Platform modules only contribute the native window and event loop; they
/// call into this module for everything else so both backends stay in
/// behavioral lockstep.
mod shared {
    #[cfg(windows)]
    use std::path::PathBuf;
    use std::{collections::HashMap, time::Duration};
    #[cfg(any(windows, test))]
    use std::{path::Path, time::SystemTime};

    use base64::{Engine as _, engine::general_purpose::URL_SAFE_NO_PAD};
    use sha2::{Digest, Sha256};
    use url::Url;
    use uuid::Uuid;

    use crate::{service_auth::Service, soundcloud_oauth::MOBILE_CLIENT_ID};

    pub(super) const DEEZER_LOGIN_URL: &str =
        "https://www.deezer.com/login?redirect_type=page&redirect_link=%2Faccount%2F";
    pub(super) const DEEZER_COOKIE_URL: &str = "https://www.deezer.com/";
    pub(super) const SOUNDCLOUD_LOGIN_URL: &str = "https://soundcloud.com/signin";
    pub(super) const SOUNDCLOUD_COOKIE_URL: &str = "https://soundcloud.com/";
    pub(super) const SOUNDCLOUD_REFRESH_COOKIE_NAME: &str = "oauth_refresh_token";
    pub(super) const SOUNDCLOUD_MOBILE_COOKIE_URL: &str = "https://api-mobile.soundcloud.com/";
    pub(super) const SOUNDCLOUD_AUTHORIZE_URL: &str = "https://secure.soundcloud.com/authorize";
    pub(super) const SOUNDCLOUD_MOBILE_CLIENT_ID: &str = MOBILE_CLIENT_ID;
    pub(super) const SOUNDCLOUD_MOBILE_REDIRECT_URI: &str = "sc://auth";
    pub(super) const LOGIN_TIMEOUT: Duration = Duration::from_secs(600);
    pub(super) const POLL_INTERVAL: Duration = Duration::from_millis(500);

    pub(super) const COOKIE_CONSENT_REJECTION_SCRIPT: &str =
        include_str!("service_auth_cookie_consent.js");
    /// Deezer only: keeps the Akamai challenge iframe on the initial `sec_cpt`
    /// prefix when HTTP/2 responses rotate the cookie mid-challenge.
    pub(super) const DEEZER_CHALLENGE_COOKIE_SCRIPT: &str =
        include_str!("service_auth_deezer_challenge.js");

    pub(super) fn login_url(service: Service) -> &'static str {
        match service {
            Service::Deezer => DEEZER_LOGIN_URL,
            Service::SoundCloud => SOUNDCLOUD_LOGIN_URL,
        }
    }

    pub(super) fn cookie_url(service: Service) -> &'static str {
        match service {
            Service::Deezer => DEEZER_COOKIE_URL,
            Service::SoundCloud => SOUNDCLOUD_COOKIE_URL,
        }
    }

    pub(super) fn cookie_name(service: Service) -> &'static str {
        match service {
            Service::Deezer => "arl",
            Service::SoundCloud => "oauth_token",
        }
    }

    /// Extracts the rotating SoundCloud refresh cookie from a harvested
    /// soundcloud.com cookie list. The access token cookie is polled
    /// separately because the refresh cookie may appear a moment later.
    pub(super) fn soundcloud_refresh_token<'a>(
        cookies: impl IntoIterator<Item = (&'a str, &'a str)>,
    ) -> Option<String> {
        cookies
            .into_iter()
            .find(|(name, _)| *name == SOUNDCLOUD_REFRESH_COOKIE_NAME)
            .map(|(_, value)| value.trim().to_owned())
            .filter(|value| !value.is_empty())
    }

    pub(super) fn navigation_allowed(raw_url: &str) -> bool {
        Url::parse(raw_url)
            .map(|url| matches!(url.scheme(), "https" | "about"))
            .unwrap_or(false)
    }

    pub(super) fn is_soundcloud_redirect(raw_url: &str) -> bool {
        Url::parse(raw_url)
            .map(|url| url.scheme() == "sc" && url.host_str() == Some("auth"))
            .unwrap_or(false)
    }

    pub(super) fn pkce_pair() -> (String, String) {
        let verifier = format!("{}{}", Uuid::new_v4().simple(), Uuid::new_v4().simple());
        let challenge = URL_SAFE_NO_PAD.encode(Sha256::digest(verifier.as_bytes()));
        (verifier, challenge)
    }

    pub(super) fn soundcloud_authorize_url(challenge: &str, state: &str) -> Result<String, String> {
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

    pub(super) fn soundcloud_authorization_code(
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

    impl Service {
        pub(super) fn display_name(self) -> &'static str {
            match self {
                Self::Deezer => "Deezer",
                Self::SoundCloud => "SoundCloud",
            }
        }
    }

    #[cfg(windows)]
    const PROFILE_CLEANUP_RETRIES: usize = 60;
    #[cfg(windows)]
    const PROFILE_CLEANUP_DELAY: Duration = Duration::from_millis(100);
    #[cfg(any(windows, test))]
    pub(super) const AUTH_PROFILE_PREFIX: &str = "ralgrum-auth-";
    #[cfg(windows)]
    const AUTH_PROFILE_ROOT_DIR_NAME: &str = "auth-profiles";
    // A crashed sign-in cannot run its scheduled cleanup, so the sweep on the
    // next sign-in removes the abandoned profiles instead. The threshold
    // dwarfs the sign-in timeout and cleanup retries, which keeps a live
    // sign-in in another process out of the sweep's reach.
    #[cfg(any(windows, test))]
    pub(super) const AUTH_PROFILE_SWEEP_AGE: Duration = Duration::from_secs(24 * 60 * 60);

    #[cfg(windows)]
    pub(super) fn schedule_profile_cleanup(profile_path: PathBuf) {
        let fallback_path = profile_path.clone();
        let worker = std::thread::Builder::new()
            .name("ralgrum-auth-profile-cleanup".into())
            .spawn(move || cleanup_profile(profile_path));
        if worker.is_err() {
            // The profile is private and uniquely named, so a synchronous
            // best-effort fallback is safe if the process cannot start a worker.
            cleanup_profile(fallback_path);
        }
    }

    #[cfg(windows)]
    fn cleanup_profile(profile_path: PathBuf) {
        std::thread::sleep(PROFILE_CLEANUP_DELAY);
        for attempt in 0..PROFILE_CLEANUP_RETRIES {
            match std::fs::remove_dir_all(&profile_path) {
                Ok(()) => return,
                Err(error) if error.kind() == std::io::ErrorKind::NotFound => return,
                Err(error) if attempt + 1 < PROFILE_CLEANUP_RETRIES => {
                    drop(error);
                    std::thread::sleep(PROFILE_CLEANUP_DELAY);
                }
                Err(_) => return,
            }
        }
    }

    /// Creates the sign-in browser profile under the app-owned cache root.
    #[cfg(windows)]
    pub(super) fn open_auth_profile() -> Result<tempfile::TempDir, std::io::Error> {
        open_auth_profile_in(
            &auth_profile_root(),
            &std::env::temp_dir(),
            SystemTime::now(),
        )
    }

    #[cfg(windows)]
    fn auth_profile_root() -> PathBuf {
        crate::paths::cache_dir().join(AUTH_PROFILE_ROOT_DIR_NAME)
    }

    /// Creates a uniquely named profile directory under `root`, sweeping
    /// `root` and `legacy_root` first so profiles abandoned by crashed
    /// sign-ins do not outlive the next sign-in attempt.
    #[cfg(any(windows, test))]
    pub(super) fn open_auth_profile_in(
        root: &Path,
        legacy_root: &Path,
        now: SystemTime,
    ) -> Result<tempfile::TempDir, std::io::Error> {
        sweep_stale_auth_profiles(legacy_root, now);
        std::fs::create_dir_all(root)?;
        sweep_stale_auth_profiles(root, now);
        tempfile::Builder::new()
            .prefix(AUTH_PROFILE_PREFIX)
            .tempdir_in(root)
    }

    /// Best-effort removal of sign-in profiles under `root` that have been
    /// untouched for AUTH_PROFILE_SWEEP_AGE as of `now`. Only directories
    /// carrying the profile prefix are removed, so unrelated entries and live
    /// sign-ins in other processes always survive.
    #[cfg(any(windows, test))]
    fn sweep_stale_auth_profiles(root: &Path, now: SystemTime) {
        // The sweep is a crash backstop, so an unreadable or missing root
        // simply ends it without failing the sign-in.
        let Ok(entries) = std::fs::read_dir(root) else {
            return;
        };
        for entry in entries.flatten() {
            if !entry
                .file_name()
                .to_string_lossy()
                .starts_with(AUTH_PROFILE_PREFIX)
            {
                continue;
            }
            let stale = entry
                .metadata()
                .ok()
                .filter(|metadata| metadata.is_dir())
                .and_then(|metadata| metadata.modified().ok())
                .and_then(|modified| now.duration_since(modified).ok())
                .is_some_and(|age| age >= AUTH_PROFILE_SWEEP_AGE);
            if stale {
                // A locked entry is retried by the next sign-in's sweep.
                let _ = std::fs::remove_dir_all(entry.path());
            }
        }
    }
}

#[cfg(windows)]
mod platform {
    use raw_window_handle::{HasWindowHandle, RawWindowHandle, Win32WindowHandle, WindowHandle};
    use std::{
        num::NonZeroIsize,
        sync::{Mutex, OnceLock, mpsc},
        time::{Duration, Instant},
    };
    use uuid::Uuid;

    use windows::{
        Win32::{
            Foundation::{HINSTANCE, HWND, LPARAM, LRESULT, WPARAM},
            Graphics::Gdi::HBRUSH,
            System::Com::{COINIT_APARTMENTTHREADED, CoInitializeEx, CoUninitialize},
            System::LibraryLoader::GetModuleHandleW,
            UI::WindowsAndMessaging::{
                CS_HREDRAW, CS_VREDRAW, CreateWindowExW, DefWindowProcW, DestroyWindow,
                DispatchMessageW, GetSystemMetrics, IDC_ARROW, IsWindow, LoadCursorW, MSG,
                PM_REMOVE, PeekMessageW, RegisterClassW, SM_CXSCREEN, SM_CYSCREEN, SW_SHOW,
                SetForegroundWindow, ShowWindow, TranslateMessage, WINDOW_EX_STYLE, WM_CLOSE,
                WM_DESTROY, WM_QUIT, WNDCLASSW, WS_OVERLAPPEDWINDOW,
            },
        },
        core::w,
    };
    use wry::{WebContext, WebViewBuilder};

    use crate::search::DEEZER_USER_AGENT;

    use super::shared::{
        COOKIE_CONSENT_REJECTION_SCRIPT, DEEZER_CHALLENGE_COOKIE_SCRIPT, DEEZER_COOKIE_URL,
        LOGIN_TIMEOUT, POLL_INTERVAL, SOUNDCLOUD_COOKIE_URL, SOUNDCLOUD_MOBILE_COOKIE_URL,
        cookie_name, cookie_url, is_soundcloud_redirect, login_url, navigation_allowed,
        open_auth_profile, pkce_pair, schedule_profile_cleanup, soundcloud_authorization_code,
        soundcloud_authorize_url, soundcloud_refresh_token,
    };
    use super::{BrowserCredentials, MobileAuthorization, Service};

    struct ComApartment;

    impl ComApartment {
        fn initialize() -> Result<Self, String> {
            let result = unsafe { CoInitializeEx(None, COINIT_APARTMENTTHREADED) };
            if result.is_ok() {
                Ok(Self)
            } else {
                Err(format!(
                    "Could not initialize the sign-in thread COM apartment: {result:?}"
                ))
            }
        }
    }

    impl Drop for ComApartment {
        fn drop(&mut self) {
            // This balances the successful initialization owned by this guard.
            unsafe { CoUninitialize() };
        }
    }

    struct WryComUninitialize;

    impl Drop for WryComUninitialize {
        fn drop(&mut self) {
            // WRY's WebView2 backend calls CoInitializeEx during
            // InnerWebView::new_in_hwnd. The guard is armed only immediately
            // before our known-valid builder calls build, so this balances
            // WRY's nested successful call without touching unrelated threads.
            unsafe { CoUninitialize() };
        }
    }

    struct NativeWindow(HWND);

    impl NativeWindow {
        fn is_open(&self) -> bool {
            unsafe { IsWindow(Some(self.0)).as_bool() }
        }

        fn close(&mut self) -> Result<(), String> {
            if !self.is_open() {
                self.0 = HWND::default();
                return Ok(());
            }
            unsafe { DestroyWindow(self.0) }
                .map_err(|error| format!("Could not close the sign-in window: {error}"))?;
            self.0 = HWND::default();
            Ok(())
        }
    }

    impl Drop for NativeWindow {
        fn drop(&mut self) {
            if self.is_open() {
                unsafe {
                    let _ = DestroyWindow(self.0);
                }
            }
        }
    }

    impl HasWindowHandle for NativeWindow {
        fn window_handle(&self) -> Result<WindowHandle<'_>, raw_window_handle::HandleError> {
            let handle = Win32WindowHandle::new(
                NonZeroIsize::new(self.0.0 as isize)
                    .ok_or(raw_window_handle::HandleError::Unavailable)?,
            );
            Ok(unsafe { WindowHandle::borrow_raw(RawWindowHandle::Win32(handle)) })
        }
    }

    unsafe extern "system" fn window_proc(
        hwnd: HWND,
        message: u32,
        wparam: WPARAM,
        lparam: LPARAM,
    ) -> LRESULT {
        match message {
            WM_CLOSE => {
                let _ = unsafe { DestroyWindow(hwnd) };
                LRESULT(0)
            }
            WM_DESTROY => LRESULT(0),
            _ => unsafe { DefWindowProcW(hwnd, message, wparam, lparam) },
        }
    }

    pub(crate) async fn login(service: Service) -> Result<BrowserCredentials, String> {
        let (result_tx, result_rx) = tokio::sync::oneshot::channel();
        let thread_name = format!("ralgrum-auth-{}", service.display_name());
        std::thread::Builder::new()
            .name(thread_name)
            .spawn(move || {
                // WRY initializes WebView2 as an STA and pumps this thread's
                // message queue while creating the environment and controller.
                // A fresh thread avoids reusing a Tokio blocking worker whose
                // apartment may already be MTA. The lock still prevents two
                // native windows from overlapping.
                let result = {
                    let _login_guard = login_lock()
                        .lock()
                        .unwrap_or_else(|poisoned| poisoned.into_inner());
                    match ComApartment::initialize() {
                        Ok(_com_apartment) => run_login(service),
                        Err(error) => Err(error),
                    }
                };
                let _ = result_tx.send(result);
            })
            .map_err(|error| format!("Could not start the sign-in window thread: {error}"))?;
        result_rx
            .await
            .map_err(|_| "The sign-in window thread stopped unexpectedly.".to_owned())?
    }

    fn login_lock() -> &'static Mutex<()> {
        static LOGIN_LOCK: OnceLock<Mutex<()>> = OnceLock::new();
        LOGIN_LOCK.get_or_init(|| Mutex::new(()))
    }

    fn run_login(service: Service) -> Result<BrowserCredentials, String> {
        drain_pending_quit_messages();
        let mut wry_com_uninitialize = None;
        let (width, height, title) = match service {
            Service::Deezer => (560, 720, "Sign in to Deezer\0"),
            Service::SoundCloud => (1040, 760, "Sign in to SoundCloud\0"),
        };
        let title: Vec<u16> = title.encode_utf16().collect();
        let instance = unsafe { GetModuleHandleW(None) }
            .map(HINSTANCE::from)
            .map_err(|error| format!("Could not locate the application module: {error}"))?;
        let class = WNDCLASSW {
            style: CS_HREDRAW | CS_VREDRAW,
            lpfnWndProc: Some(window_proc),
            hInstance: instance,
            hCursor: unsafe { LoadCursorW(None, IDC_ARROW) }.unwrap_or_default(),
            hbrBackground: HBRUSH::default(),
            lpszClassName: w!("RalgrumAuthWebView"),
            ..Default::default()
        };
        unsafe { RegisterClassW(&class) };
        let x = unsafe { (GetSystemMetrics(SM_CXSCREEN) - width) / 2 };
        let y = unsafe { (GetSystemMetrics(SM_CYSCREEN) - height) / 2 };
        let hwnd = unsafe {
            CreateWindowExW(
                WINDOW_EX_STYLE::default(),
                class.lpszClassName,
                windows::core::PCWSTR(title.as_ptr()),
                WS_OVERLAPPEDWINDOW,
                x,
                y,
                width,
                height,
                None,
                None,
                Some(instance),
                None,
            )
        }
        .map_err(|error| format!("Could not create the sign-in window: {error}"))?;
        crate::windows_chrome::apply_app_window_chrome(hwnd);
        let mut window = NativeWindow(hwnd);
        let data_dir = open_auth_profile()
            .map_err(|error| format!("Could not create the private browser profile: {error}"))?;
        let profile_path = data_dir.path().to_owned();
        let mut context = WebContext::new(Some(profile_path.clone()));
        let (redirect_tx, redirect_rx) = mpsc::channel();
        let mut webview = None;
        let result = (|| -> Result<BrowserCredentials, String> {
            let webview_builder = WebViewBuilder::new_with_web_context(&mut context)
                .with_url(login_url(service))
                .with_user_agent(DEEZER_USER_AGENT)
                .with_focused(true)
                .with_initialization_script_for_main_only(COOKIE_CONSENT_REJECTION_SCRIPT, false);
            let webview_builder = if matches!(service, Service::Deezer) {
                webview_builder
                    .with_initialization_script_for_main_only(DEEZER_CHALLENGE_COOKIE_SCRIPT, false)
            } else {
                webview_builder
            };
            let webview_builder = webview_builder.with_navigation_handler(move |raw_url| {
                if is_soundcloud_redirect(&raw_url) {
                    let _ = redirect_tx.send(raw_url);
                    return false;
                }
                navigation_allowed(&raw_url)
            });
            // These builder methods only populate attributes and cannot set
            // WebViewBuilder::error. NativeWindow is a live Win32 handle, so
            // build is guaranteed to enter WRY's WebView2 backend, whose first
            // operation is its STA CoInitializeEx call.
            wry_com_uninitialize = Some(WryComUninitialize);
            let built_webview = webview_builder
                .build(&window)
                .map_err(|error| format!("Could not initialize WebView2: {error}"))?;
            webview = Some(built_webview);
            unsafe {
                let _ = ShowWindow(hwnd, SW_SHOW);
                let _ = SetForegroundWindow(hwnd);
            }
            webview
                .as_ref()
                .expect("WebView was just initialized")
                .focus()
                .map_err(|error| format!("Could not focus the sign-in window: {error}"))?;

            let started = Instant::now();
            let mut next_poll = Instant::now();
            let desktop = loop {
                if started.elapsed() >= LOGIN_TIMEOUT {
                    return Err(format!("{} sign-in timed out.", service.display_name()));
                }
                if !window.is_open() {
                    return Err(format!("{} sign-in was cancelled.", service.display_name()));
                }
                if Instant::now() >= next_poll {
                    next_poll = Instant::now() + POLL_INTERVAL;
                    if let Some(value) = webview
                        .as_ref()
                        .expect("WebView was just initialized")
                        .cookies_for_url(cookie_url(service))
                        .map_err(|error| format!("Could not inspect the sign-in session: {error}"))?
                        .into_iter()
                        .find(|cookie| cookie.name() == cookie_name(service))
                        .map(|cookie| cookie.value().trim().to_owned())
                        .filter(|value| !value.is_empty())
                    {
                        break value;
                    }
                }
                pump_one_message(service, &window)?;
            };

            let mobile_authorization = if service == Service::SoundCloud {
                let (verifier, challenge) = pkce_pair();
                let state = Uuid::new_v4().simple().to_string();
                webview
                    .as_ref()
                    .expect("WebView was just initialized")
                    .load_url(&soundcloud_authorize_url(&challenge, &state)?)
                    .map_err(|error| {
                        format!("Could not open SoundCloud mobile authorization: {error}")
                    })?;
                Some(loop {
                    if started.elapsed() >= LOGIN_TIMEOUT {
                        return Err("SoundCloud mobile authorization timed out.".into());
                    }
                    if !window.is_open() {
                        return Err("SoundCloud sign-in was cancelled.".into());
                    }
                    if let Ok(redirect) = redirect_rx.try_recv() {
                        break MobileAuthorization {
                            code: soundcloud_authorization_code(&redirect, &state)?,
                            verifier,
                        };
                    }
                    pump_one_message(service, &window)?;
                })
            } else {
                None
            };

            let soundcloud_refresh_token = if service == Service::SoundCloud {
                let cookies = webview
                    .as_ref()
                    .expect("WebView was just initialized")
                    .cookies_for_url(SOUNDCLOUD_COOKIE_URL)
                    .map_err(|error| {
                        format!("Could not preserve the SoundCloud refresh session: {error}")
                    })?;
                soundcloud_refresh_token(
                    cookies.iter().map(|cookie| (cookie.name(), cookie.value())),
                )
            } else {
                None
            };

            let deezer_cookies = if service == Service::Deezer {
                // The ARL is captured separately in the loop above, so every
                // other deezer.com cookie joins the persistent jar here.
                let cookies = webview
                    .as_ref()
                    .expect("WebView was just initialized")
                    .cookies_for_url(DEEZER_COOKIE_URL)
                    .map_err(|error| {
                        format!("Could not preserve the Deezer sign-in session: {error}")
                    })?;
                let value = cookies
                    .into_iter()
                    .filter_map(|cookie| {
                        let name = cookie.name().trim();
                        let value = cookie.value().trim();
                        let keep = !name.is_empty()
                            && !value.is_empty()
                            && !name.eq_ignore_ascii_case("arl");
                        keep.then(|| format!("{name}={value}"))
                    })
                    .collect::<Vec<_>>()
                    .join("; ");
                (!value.is_empty()).then_some(value)
            } else {
                None
            };
            let soundcloud_cookies = if service == Service::SoundCloud {
                let cookies = webview
                    .as_ref()
                    .expect("WebView was just initialized")
                    .cookies_for_url(SOUNDCLOUD_MOBILE_COOKIE_URL)
                    .map_err(|error| {
                        format!("Could not preserve the SoundCloud sign-in session: {error}")
                    })?;
                let value = cookies
                    .into_iter()
                    .filter_map(|cookie| {
                        let name = cookie.name().trim();
                        let value = cookie.value().trim();
                        (!name.is_empty() && !value.is_empty()).then(|| format!("{name}={value}"))
                    })
                    .collect::<Vec<_>>()
                    .join("; ");
                (!value.is_empty()).then_some(value)
            } else {
                None
            };
            Ok(BrowserCredentials {
                desktop,
                mobile_authorization,
                soundcloud_cookies,
                soundcloud_refresh_token,
                deezer_cookies,
            })
        })();

        // Retain the exact unique profile path until WebView2, its context, and
        // the host HWND have all gone away, then remove it on a delayed retry
        // worker. This also runs for build, focus, timeout, cancellation, and
        // cookie errors.
        drop(webview);
        drop(context);
        let profile_path = data_dir.keep();
        let close_result = window.close();
        drop(window);
        drop(wry_com_uninitialize);
        schedule_profile_cleanup(profile_path);

        match result {
            Err(error) => Err(error),
            Ok(credentials) => close_result.map(|_| credentials),
        }
    }

    fn drain_pending_quit_messages() {
        let mut message = MSG::default();
        while unsafe { PeekMessageW(&mut message, None, WM_QUIT, WM_QUIT, PM_REMOVE) }.as_bool() {}
    }

    fn pump_one_message(service: Service, window: &NativeWindow) -> Result<(), String> {
        if !window.is_open() {
            return Err(format!("{} sign-in was cancelled.", service.display_name()));
        }
        let mut message = MSG::default();
        if unsafe { PeekMessageW(&mut message, None, 0, 0, PM_REMOVE) }.as_bool() {
            if message.message == WM_QUIT {
                return Err(format!("{} sign-in was cancelled.", service.display_name()));
            }
            unsafe {
                let _ = TranslateMessage(&message);
                DispatchMessageW(&message);
            }
        } else {
            std::thread::sleep(Duration::from_millis(10));
        }
        if !window.is_open() {
            return Err(format!("{} sign-in was cancelled.", service.display_name()));
        }
        Ok(())
    }
}

#[cfg(any(windows, target_os = "linux"))]
pub(crate) use platform::login;

#[cfg(not(any(windows, target_os = "linux")))]
pub(crate) async fn login(_service: Service) -> Result<BrowserCredentials, String> {
    Err("Embedded service sign-in is currently supported only on Windows and Linux.".into())
}

#[cfg(target_os = "linux")]
mod platform {
    use std::cell::RefCell;
    use std::sync::mpsc;
    use std::time::Instant;

    use gtk::glib::{self, ControlFlow, Propagation, SourceId};
    use gtk::prelude::*;
    use gtk::{Window as GtkWindow, WindowPosition, WindowType};
    use wry::{PageLoadEvent, WebView, WebViewBuilder, WebViewBuilderExtUnix, WebViewExtUnix};

    use crate::platform::gtk_host;

    use super::shared::{
        COOKIE_CONSENT_REJECTION_SCRIPT, DEEZER_CHALLENGE_COOKIE_SCRIPT, DEEZER_COOKIE_URL,
        LOGIN_TIMEOUT, POLL_INTERVAL, SOUNDCLOUD_COOKIE_URL, SOUNDCLOUD_MOBILE_COOKIE_URL,
        cookie_name, cookie_url, is_soundcloud_redirect, login_url, navigation_allowed, pkce_pair,
        soundcloud_authorization_code, soundcloud_authorize_url, soundcloud_refresh_token,
    };
    use super::{BrowserCredentials, MobileAuthorization, Service};

    /// SoundCloud's DataDome challenge rejects WebKitGTK's native user agent
    /// and the hard-coded `Chrome/300.0.0.0` quirk WebKit applies to
    /// `soundcloud.com`. The AppImage build removes that quirk from the
    /// bundled WebKit, so this Safari user agent reaches both the HTTP
    /// requests and `navigator.userAgent`. Keep it in sync with the platform
    /// reported by `SOUNDCLOUD_SAFARI_SPOOF_SCRIPT`.
    const SOUNDCLOUD_USER_AGENT: &str = "Mozilla/5.0 (Macintosh; Intel Mac OS X 10_15_7) AppleWebKit/605.1.15 (KHTML, like Gecko) Version/18.6 Safari/605.1.15";

    /// WebKitGTK reports `Linux x86_64` even when the user agent says
    /// macOS. DataDome compares the two, so make the JavaScript platform
    /// match the user agent before any page script runs. The vendor and
    /// touch-point values are already what Safari reports, but setting them
    /// explicitly keeps the fingerprint coherent if WebKit changes.
    const SOUNDCLOUD_SAFARI_SPOOF_SCRIPT: &str = r#"
(() => {
  try {
    Object.defineProperty(Navigator.prototype, 'platform', {
      get: () => 'MacIntel',
      configurable: true
    });
  } catch (_) {}
  try {
    Object.defineProperty(Navigator.prototype, 'vendor', {
      get: () => 'Apple Computer, Inc.',
      configurable: true
    });
  } catch (_) {}
  try {
    Object.defineProperty(Navigator.prototype, 'maxTouchPoints', {
      get: () => 0,
      configurable: true
    });
  } catch (_) {}
  try {
    delete Navigator.prototype.oscpu;
  } catch (_) {}
})();
"#;

    /// The login state machine for one sign-in window, owned by the shared
    /// GTK thread. The `wry::WebView` and GTK window are `!Send`, so they live
    /// in a thread-local cell and only the thread that created them touches
    /// them.
    struct LoginSession {
        service: Service,
        started: Instant,
        next_poll: Instant,
        webview: WebView,
        window: GtkWindow,
        /// Set when the user closes the GTK window, mirroring the Windows
        /// backend's `IsWindow` check. The delete handler keeps the closure
        /// capture-free so it never borrows the session it reports on.
        closed: bool,
        /// Set once the harvested cookie has been observed, so the final
        /// cookie-jar reads run exactly once even if a timer fires again.
        finished: bool,
        /// The SoundCloud mobile PKCE step, advancing on each poll tick.
        mobile: MobileStep,
        mobile_authorization: Option<MobileAuthorization>,
        redirect_receiver: mpsc::Receiver<String>,
        desktop_cookie: Option<String>,
        result: Option<Result<BrowserCredentials, String>>,
    }

    thread_local! {
        /// The active session on the GTK thread. There is at most one live
        /// sign-in per process because `login` is serialized by a mutex, and
        /// the outcome travels over `RESULT_SENDER` before the session is
        /// dropped, so `Take` never finds an occupied slot mid-flight.
        static SESSION: RefCell<Option<LoginSession>> = const { RefCell::new(None) };
        /// Delivers the completed credentials of the active session to the
        /// awaiting login task. Created by `login` before the window is built
        /// and consumed exactly once by `finish_session`. Keeping the sender
        /// here instead of polling a staged value means a busy GTK thread
        /// cannot be mistaken for a stopped one, and an outcome cannot be
        /// dropped between a poll and the next one.
        static RESULT_SENDER: RefCell<Option<mpsc::Sender<Result<BrowserCredentials, String>>>> =
            const { RefCell::new(None) };
        /// The timer source of the active session, so the teardown closure
        /// can detach it from the main loop. Only read while the session is
        /// alive, which is the same lifetime as the source.
        static TIMER: RefCell<Option<SourceId>> = const { RefCell::new(None) };
    }

    /// The SoundCloud mobile PKCE step of the login state machine. Deezer
    /// sessions skip it entirely, so the enum only matters for SoundCloud.
    enum MobileStep {
        NotStarted,
        Navigating { verifier: String, state: String },
        Done,
    }

    /// Lets the cross-origin reCAPTCHA frame keep its cookies.
    ///
    /// WebKitGTK defaults to `NoThirdParty`, so cookies set by the
    /// `google.com` reCAPTCHA frame are dropped. Deezer gates its login
    /// handshake behind that challenge, and without the frame's cookies the
    /// challenge can restart or stall. ITP is already off by default on
    /// WebKitGTK, but disable it explicitly so a future default cannot
    /// override the policy.
    fn allow_login_challenge_cookies(webview: &WebView) {
        use webkit2gtk::{
            CookieAcceptPolicy, CookieManagerExt as _, WebViewExt as _, WebsiteDataManagerExt as _,
        };

        let Some(data_manager) = webview.webview().website_data_manager() else {
            crate::diagnostics::event(
                "WARN",
                "sign-in webview has no WebKit data manager; cookie policy unchanged",
            );
            return;
        };
        data_manager.set_itp_enabled(false);
        let Some(cookie_manager) = data_manager.cookie_manager() else {
            crate::diagnostics::event(
                "WARN",
                "sign-in webview has no WebKit cookie manager; cookie policy unchanged",
            );
            return;
        };
        cookie_manager.set_accept_policy(CookieAcceptPolicy::Always);
        crate::diagnostics::event(
            "INFO",
            "sign-in webview allows third-party cookies for the login challenge",
        );
    }

    /// Runs one step of the login state machine on the GTK thread. Called by
    /// a glib timeout source every POLL_INTERVAL, mirroring the Windows
    /// backend's message-pump cadence: check the clock, check the window,
    /// poll the cookie, then advance the flow.
    fn tick_session() -> ControlFlow {
        let outcome = SESSION.with(|session| {
            let mut session = session.borrow_mut();
            let Some(session) = session.as_mut() else {
                // No live session means the timeout belongs to a finished
                // login that has not been detached yet; stop ticking.
                return ControlFlow::Break;
            };
            if session.result.is_some() {
                return ControlFlow::Break;
            }
            if session.started.elapsed() >= LOGIN_TIMEOUT {
                session.result = Some(Err(format!(
                    "{} sign-in timed out.",
                    session.service.display_name()
                )));
                crate::diagnostics::event(
                    "WARN",
                    format!(
                        "sign-in webview timed out service={}",
                        session.service.display_name()
                    ),
                );
                return ControlFlow::Break;
            }
            if session.closed {
                session.result = Some(Err(format!(
                    "{} sign-in was cancelled.",
                    session.service.display_name()
                )));
                crate::diagnostics::event(
                    "INFO",
                    format!(
                        "sign-in webview cancelled service={}",
                        session.service.display_name()
                    ),
                );
                return ControlFlow::Break;
            }
            if Instant::now() < session.next_poll {
                return ControlFlow::Continue;
            }
            session.next_poll = Instant::now() + POLL_INTERVAL;
            if session.desktop_cookie.is_none() && poll_desktop_cookie(session).is_none() {
                return ControlFlow::Continue;
            }
            if session.service == Service::SoundCloud {
                match pump_mobile_authorization(session) {
                    Some(()) => {}
                    None => return ControlFlow::Continue,
                }
            }
            harvest_cookie_jars(session);
            ControlFlow::Break
        });
        if matches!(outcome, ControlFlow::Break) {
            finish_session();
        }
        outcome
    }

    /// Polls the service's main session cookie. Returns Some when the cookie
    /// exists and None while the user is still signing in.
    fn poll_desktop_cookie(session: &mut LoginSession) -> Option<()> {
        let cookies = match session.webview.cookies_for_url(cookie_url(session.service)) {
            Ok(cookies) => cookies,
            Err(error) => {
                crate::diagnostics::event(
                    "WARN",
                    format!(
                        "sign-in cookie inspection failed service={}: {error}",
                        session.service.display_name()
                    ),
                );
                session.result = Some(Err(format!(
                    "Could not inspect the sign-in session: {error}"
                )));
                return Some(());
            }
        };
        let value = cookies
            .into_iter()
            .find(|cookie| cookie.name() == cookie_name(session.service))
            .map(|cookie| cookie.value().trim().to_owned())
            .filter(|value| !value.is_empty());
        match value {
            Some(value) => {
                crate::diagnostics::event(
                    "INFO",
                    format!(
                        "sign-in cookie observed service={}",
                        session.service.display_name()
                    ),
                );
                session.desktop_cookie = Some(value);
                Some(())
            }
            None => None,
        }
    }

    /// Advances the SoundCloud mobile PKCE step: navigates to the authorize
    /// URL on the first poll after the desktop cookie appears, then watches
    /// for the `sc://auth` redirect. Returns Some once the authorization code
    /// is captured (or failed) and None while the step is still pending.
    fn pump_mobile_authorization(session: &mut LoginSession) -> Option<()> {
        match std::mem::replace(&mut session.mobile, MobileStep::Done) {
            MobileStep::NotStarted => {
                let (verifier, challenge) = pkce_pair();
                let state = uuid::Uuid::new_v4().simple().to_string();
                let url = match soundcloud_authorize_url(&challenge, &state) {
                    Ok(url) => url,
                    Err(error) => {
                        session.result = Some(Err(error));
                        return Some(());
                    }
                };
                if let Err(error) = session.webview.load_url(&url) {
                    session.result = Some(Err(format!(
                        "Could not open SoundCloud mobile authorization: {error}"
                    )));
                    return Some(());
                }
                session.mobile = MobileStep::Navigating { verifier, state };
                None
            }
            MobileStep::Navigating { verifier, state } => {
                let Ok(redirect) = session.redirect_receiver.try_recv() else {
                    session.mobile = MobileStep::Navigating { verifier, state };
                    return None;
                };
                match soundcloud_authorization_code(&redirect, &state) {
                    Ok(code) => {
                        session.mobile_authorization = Some(MobileAuthorization { code, verifier });
                        Some(())
                    }
                    Err(error) => {
                        session.result = Some(Err(error));
                        Some(())
                    }
                }
            }
            MobileStep::Done => Some(()),
        }
    }

    /// Reads the final cookie jars, mirroring the Windows backend: every
    /// deezer.com cookie except the separately harvested ARL for Deezer,
    /// and the mobile API cookie jar for SoundCloud. Replaces the
    /// `MobileStep` enum mid-flight so the session fields line up; called
    /// only once per login.
    fn harvest_cookie_jars(session: &mut LoginSession) {
        session.finished = true;
        let desktop = match session.desktop_cookie.take() {
            Some(value) => value,
            None => {
                session.result = Some(Err(format!(
                    "{} sign-in was cancelled.",
                    session.service.display_name()
                )));
                return;
            }
        };
        let deezer_cookies = if session.service == Service::Deezer {
            // The ARL is captured separately in the loop above, so every
            // other deezer.com cookie joins the persistent jar here.
            let cookies = match session.webview.cookies_for_url(DEEZER_COOKIE_URL) {
                Ok(cookies) => cookies,
                Err(error) => {
                    session.result = Some(Err(format!(
                        "Could not preserve the Deezer sign-in session: {error}"
                    )));
                    return;
                }
            };
            let value = cookies
                .into_iter()
                .filter_map(|cookie| {
                    let name = cookie.name().trim();
                    let value = cookie.value().trim();
                    let keep =
                        !name.is_empty() && !value.is_empty() && !name.eq_ignore_ascii_case("arl");
                    keep.then(|| format!("{name}={value}"))
                })
                .collect::<Vec<_>>()
                .join("; ");
            (!value.is_empty()).then_some(value)
        } else {
            None
        };
        let soundcloud_cookies = if session.service == Service::SoundCloud {
            let cookies = match session
                .webview
                .cookies_for_url(SOUNDCLOUD_MOBILE_COOKIE_URL)
            {
                Ok(cookies) => cookies,
                Err(error) => {
                    session.result = Some(Err(format!(
                        "Could not preserve the SoundCloud sign-in session: {error}"
                    )));
                    return;
                }
            };
            let value = cookies
                .into_iter()
                .filter_map(|cookie| {
                    let name = cookie.name().trim();
                    let value = cookie.value().trim();
                    (!name.is_empty() && !value.is_empty()).then(|| format!("{name}={value}"))
                })
                .collect::<Vec<_>>()
                .join("; ");
            (!value.is_empty()).then_some(value)
        } else {
            None
        };
        let soundcloud_refresh_token = if session.service == Service::SoundCloud {
            let cookies = match session.webview.cookies_for_url(SOUNDCLOUD_COOKIE_URL) {
                Ok(cookies) => cookies,
                Err(error) => {
                    session.result = Some(Err(format!(
                        "Could not preserve the SoundCloud refresh session: {error}"
                    )));
                    return;
                }
            };
            soundcloud_refresh_token(cookies.iter().map(|cookie| (cookie.name(), cookie.value())))
        } else {
            None
        };
        session.result = Some(Ok(BrowserCredentials {
            desktop,
            mobile_authorization: session.mobile_authorization.take(),
            soundcloud_cookies,
            soundcloud_refresh_token,
            deezer_cookies,
        }));
    }

    /// Stops the timer, stages the result for pickup, and schedules window
    /// destruction and profile cleanup. Runs on the GTK thread from the
    /// timer callback (or a teardown closure) after the state machine has
    /// produced an outcome.
    fn finish_session() {
        if let Some(timer) = TIMER.with(|timer| timer.borrow_mut().take()) {
            // Removing the source from inside its own callback is legal in
            // glib: the source is detached from the context and will not
            // fire again even though this callback is still on its stack.
            timer.remove();
        }
        let session = SESSION.with(|session| session.borrow_mut().take());
        let Some(mut session) = session else {
            return;
        };
        let service = session.service.display_name();
        match session.result.as_ref() {
            Some(Ok(_)) => crate::diagnostics::event(
                "INFO",
                format!("sign-in webview completed service={service}"),
            ),
            Some(Err(error)) => crate::diagnostics::event(
                "WARN",
                format!("sign-in webview failed service={service}: {error}"),
            ),
            None => crate::diagnostics::event(
                "WARN",
                format!("sign-in webview finished without a result service={service}"),
            ),
        }
        RESULT_SENDER.with(|sender| {
            let sender = sender.borrow_mut().take();
            if let Some(sender) = sender {
                let outcome = session.result.take().unwrap_or_else(|| {
                    Err(format!(
                        "{} sign-in finished without a result.",
                        session.service.display_name()
                    ))
                });
                let _ = sender.send(outcome);
            }
        });
        // Tear down the view before its native parent window.
        drop(session.webview);
        session.window.close();
        drop(session.window);
    }

    /// Builds the window, webview, and timer on the GTK thread. Every step
    /// after the host starts runs there, keeping all GTK and WebKitGTK
    /// objects on the thread that owns the default main context. The
    /// `result_sender` is parked in `RESULT_SENDER` once the session is live;
    /// `finish_session` uses it to deliver the single outcome.
    fn run_login(
        handle: gtk_host::GtkHostHandle,
        service: Service,
        result_sender: mpsc::Sender<Result<BrowserCredentials, String>>,
    ) -> Result<(), String> {
        let (ready_sender, ready_receiver) = mpsc::channel::<Result<(), String>>();
        handle.submit(move || {
            crate::diagnostics::event(
                "INFO",
                format!(
                    "sign-in webview constructing service={} display={} wayland={} dmabuf_disabled={}",
                    service.display_name(),
                    std::env::var("XDG_SESSION_TYPE").unwrap_or_else(|_| "unknown".into()),
                    std::env::var_os("WAYLAND_DISPLAY").is_some(),
                    std::env::var("WEBKIT_DISABLE_DMABUF_RENDERER")
                        .unwrap_or_else(|_| "unset".into()),
                ),
            );
            crate::diagnostics::event(
                "INFO",
                "sign-in webview will use an ephemeral WebKit context",
            );
            let (redirect_sender, redirect_receiver) = mpsc::channel();
            let (width, height, title) = match service {
                Service::Deezer => (560, 720, "Sign in to Deezer"),
                Service::SoundCloud => (1040, 760, "Sign in to SoundCloud"),
            };
            crate::diagnostics::event("INFO", "sign-in webview creating GTK window");
            let window = GtkWindow::new(WindowType::Toplevel);
            window.set_title(title);
            window.set_default_size(width, height);
            window.set_position(WindowPosition::Center);
            window.set_resizable(true);
            let container = gtk::Box::new(gtk::Orientation::Vertical, 0);
            window.add(&container);
            crate::diagnostics::event("INFO", "sign-in webview GTK window ready");
            window.connect_delete_event(|_, _| {
                // Record the cancellation without borrowing the session; the
                // tick reads the flag on its next poll.
                SESSION.with(|session| {
                    if let Some(session) = session.borrow_mut().as_mut() {
                        session.closed = true;
                    }
                });
                Propagation::Proceed
            });
            // WebKitGTK's native user agent is Safari-like and matches the
            // engine. Deezer's edge bot challenge checks that the UA agrees
            // with navigator.vendor, navigator.platform, and the JavaScript
            // APIs the engine actually exposes. Forcing a Chrome UA here
            // produced a fingerprint no real Chrome has, so the challenge
            // never completed. Windows keeps the Chrome UA because WebView2
            // really is Chromium.
            //
            // SoundCloud is the exception: DataDome's slider rejects the
            // native WebKitGTK UA. The AppImage neutralizes WebKit's
            // soundcloud.com Chrome/300 quirk so this real Safari UA is used
            // over HTTP and in JavaScript, and the script below makes the
            // platform match it.
            let builder = WebViewBuilder::new()
                .with_incognito(true)
                .with_focused(true)
                .with_on_page_load_handler(|event, url| {
                    let event = match event {
                        PageLoadEvent::Started => "started",
                        PageLoadEvent::Finished => "finished",
                    };
                    crate::diagnostics::event(
                        "INFO",
                        format!("sign-in webview page event={event} url={url}"),
                    );
                })
                .with_initialization_script_for_main_only(COOKIE_CONSENT_REJECTION_SCRIPT, false)
                .with_navigation_handler(move |raw_url| {
                    if is_soundcloud_redirect(&raw_url) {
                        let _ = redirect_sender.send(raw_url);
                        return false;
                    }
                    navigation_allowed(&raw_url)
                });
            let builder = if matches!(service, Service::SoundCloud) {
                crate::diagnostics::event(
                    "INFO",
                    "sign-in webview using the macOS Safari user agent for SoundCloud",
                );
                builder
                    .with_user_agent(SOUNDCLOUD_USER_AGENT)
                    .with_initialization_script_for_main_only(
                        SOUNDCLOUD_SAFARI_SPOOF_SCRIPT,
                        true,
                    )
            } else {
                crate::diagnostics::event(
                    "INFO",
                    "sign-in webview using the WebKitGTK native user agent",
                );
                builder
                    .with_initialization_script_for_main_only(DEEZER_CHALLENGE_COOKIE_SCRIPT, false)
            };
            crate::diagnostics::event("INFO", "sign-in webview builder ready");
            crate::diagnostics::event(
                "INFO",
                format!(
                    "sign-in webview creating WebKitGTK view service={}",
                    service.display_name()
                ),
            );
            let webview = match builder.build_gtk(&container) {
                Ok(webview) => webview,
                Err(error) => {
                    crate::diagnostics::event(
                        "ERROR",
                        format!(
                            "sign-in webview WebKitGTK initialization failed service={}: {error}",
                            service.display_name()
                        ),
                    );
                    let _ =
                        ready_sender.send(Err(format!("Could not initialize WebKitGTK: {error}")));
                    return;
                }
            };
            let _ = webview.focus();
            allow_login_challenge_cookies(&webview);
            if let Err(error) = webview.load_url(login_url(service)) {
                crate::diagnostics::event(
                    "ERROR",
                    format!(
                        "sign-in webview initial navigation failed service={}: {error}",
                        service.display_name()
                    ),
                );
                let _ =
                    ready_sender.send(Err(format!("Could not open the sign-in page: {error}")));
                return;
            }
            let _ = webview.evaluate_script_with_callback("navigator.userAgent", |user_agent| {
                crate::diagnostics::event(
                    "INFO",
                    format!("sign-in webview user agent={user_agent}"),
                );
            });
            window.show_all();
            window.present();
            crate::diagnostics::event(
                "INFO",
                format!(
                    "sign-in webview presented service={}",
                    service.display_name()
                ),
            );
            let session = LoginSession {
                service,
                started: Instant::now(),
                next_poll: Instant::now(),
                webview,
                window,
                closed: false,
                finished: false,
                mobile: if service == Service::SoundCloud {
                    MobileStep::NotStarted
                } else {
                    MobileStep::Done
                },
                mobile_authorization: None,
                redirect_receiver,
                desktop_cookie: None,
                result: None,
            };
            SESSION.with(|cell| {
                *cell.borrow_mut() = Some(session);
            });
            // A glib timeout drives the poll cadence; it must not capture the
            // session (only the thread-local does) because the source would
            // then own a second path to the data the tick borrows.
            let timer = glib::timeout_add_local(POLL_INTERVAL, tick_session);
            TIMER.with(|cell| {
                *cell.borrow_mut() = Some(timer);
            });
            RESULT_SENDER.with(|cell| {
                *cell.borrow_mut() = Some(result_sender);
            });
            let _ = ready_sender.send(Ok(()));
        });
        ready_receiver
            .recv()
            .map_err(|_| "The GTK host thread stopped unexpectedly.".to_string())?
    }

    pub(crate) async fn login(service: Service) -> Result<BrowserCredentials, String> {
        crate::diagnostics::event(
            "INFO",
            format!(
                "sign-in requested service={} display={} wayland={}",
                service.display_name(),
                std::env::var("XDG_SESSION_TYPE").unwrap_or_else(|_| "unknown".into()),
                std::env::var_os("WAYLAND_DISPLAY").is_some(),
            ),
        );
        let host = gtk_host::spawn()?;
        let (result_sender, result_receiver) = mpsc::channel();
        run_login(host, service, result_sender)?;
        // Wait off the async runtime for the GTK thread to send the single
        // outcome. A closed channel means the host died before the state
        // machine produced a result; timeouts are impossible here because the
        // user may take the full login window to finish.
        tokio::task::spawn_blocking(move || result_receiver.recv())
            .await
            .map_err(|error| format!("The sign-in window thread stopped unexpectedly: {error}"))?
            .map_err(|_| "The GTK host thread stopped unexpectedly.".to_string())?
    }
}

#[cfg(test)]
mod tests {
    use std::collections::HashMap;
    use std::path::{Path, PathBuf};
    use std::time::SystemTime;

    use url::Url;

    use super::shared::{
        AUTH_PROFILE_PREFIX, AUTH_PROFILE_SWEEP_AGE, DEEZER_CHALLENGE_COOKIE_SCRIPT,
        is_soundcloud_redirect, navigation_allowed, open_auth_profile_in, pkce_pair,
        soundcloud_authorization_code, soundcloud_authorize_url, soundcloud_refresh_token,
    };

    #[test]
    fn deezer_challenge_script_targets_only_the_akamai_frame() {
        assert!(
            DEEZER_CHALLENGE_COOKIE_SCRIPT
                .contains("location.pathname.indexOf('/pages/akamai.html') !== 0")
        );
        assert!(DEEZER_CHALLENGE_COOKIE_SCRIPT.contains("'sec_cpt='"));
        for hook in [
            "XMLHttpRequest.prototype.send",
            "window.fetch",
            "navigator.sendBeacon",
        ] {
            assert!(
                DEEZER_CHALLENGE_COOKIE_SCRIPT.contains(hook),
                "challenge script is missing the {hook} restoration hook"
            );
        }
    }

    fn history_played_at(value: &serde_json::Value, track_id: u64) -> Option<u64> {
        value
            .get("collection")?
            .as_array()?
            .iter()
            .find(|item| {
                item.get("track_id").and_then(serde_json::Value::as_u64) == Some(track_id)
            })?
            .get("played_at")?
            .as_u64()
    }

    #[test]
    fn navigation_policy_allows_only_https_and_about() {
        assert!(navigation_allowed("https://soundcloud.com/signin"));
        assert!(navigation_allowed("about:blank"));
        assert!(!navigation_allowed("http://soundcloud.com/signin"));
        assert!(!navigation_allowed("file:///C:/secret"));
        assert!(!navigation_allowed("sc://auth?code=x&state=y"));
    }

    #[test]
    fn recognizes_and_validates_soundcloud_redirect() {
        let redirect = "sc://auth?code=authorization-code&state=expected-state";
        assert!(is_soundcloud_redirect(redirect));
        assert_eq!(
            soundcloud_authorization_code(redirect, "expected-state").unwrap(),
            "authorization-code"
        );
        assert!(soundcloud_authorization_code(redirect, "wrong-state").is_err());
        assert!(!is_soundcloud_redirect("sc://other?code=x"));
    }

    #[test]
    fn pkce_values_are_url_safe_and_stateful_authorize_url_is_correct() {
        let (verifier, challenge) = pkce_pair();
        assert_eq!(verifier.len(), 64);
        assert!(!challenge.contains('='));
        let url = Url::parse(&soundcloud_authorize_url(&challenge, "state").unwrap()).unwrap();
        let parameters = url.query_pairs().collect::<HashMap<_, _>>();
        assert_eq!(
            parameters.get("state").map(|value| value.as_ref()),
            Some("state")
        );
        assert_eq!(
            parameters.get("redirect_uri").map(|value| value.as_ref()),
            Some("sc://auth")
        );
    }

    #[test]
    fn soundcloud_refresh_cookie_is_trimmed_and_ignores_other_cookies() {
        assert_eq!(
            soundcloud_refresh_token([
                ("oauth_token", "access"),
                ("oauth_refresh_token", "  refresh-sentinel  "),
            ]),
            Some("refresh-sentinel".into())
        );
        assert_eq!(
            soundcloud_refresh_token([("oauth_token", "access"), ("datadome", "guard")]),
            None
        );
        assert_eq!(
            soundcloud_refresh_token([("oauth_refresh_token", "   ")]),
            None
        );
    }

    #[test]
    fn soundcloud_history_lookup_reads_matching_track_timestamp() {
        let history = serde_json::json!({
            "collection": [
                {"track_id": 41, "played_at": 1_700_000_000},
                {"track_id": 42, "played_at": 1_700_000_123}
            ]
        });

        assert_eq!(history_played_at(&history, 42), Some(1_700_000_123));
        assert_eq!(history_played_at(&history, 99), None);
        assert_eq!(history_played_at(&serde_json::json!({}), 42), None);
    }

    fn abandoned_profile(root: &Path, name: &str) -> PathBuf {
        let path = root.join(name);
        std::fs::create_dir_all(&path).unwrap();
        // Profiles hold authentication state, so each fixture carries a
        // marker file the sweep must remove with the directory.
        std::fs::write(path.join("Cookies"), b"auth-state").unwrap();
        path
    }

    #[test]
    fn profile_creation_places_new_profiles_in_the_app_owned_root() {
        let root = tempfile::tempdir().unwrap();
        let legacy = tempfile::tempdir().unwrap();
        let fresh_root_profile = abandoned_profile(root.path(), "ralgrum-auth-fresh");
        let fresh_legacy_profile = abandoned_profile(legacy.path(), "ralgrum-auth-legacy-fresh");
        let unrelated_dir = abandoned_profile(legacy.path(), "unrelated-dir");
        let prefix_named_file = legacy.path().join("ralgrum-auth-not-a-directory.txt");
        std::fs::write(&prefix_named_file, b"not a profile").unwrap();
        let now = SystemTime::now();

        let profile = open_auth_profile_in(root.path(), legacy.path(), now).unwrap();

        assert!(profile.path().starts_with(root.path()));
        let profile_name = profile.path().file_name().unwrap().to_string_lossy();
        assert!(profile_name.starts_with(AUTH_PROFILE_PREFIX));
        assert!(profile.path().is_dir());
        // Profiles from a live or just finished sign-in, plus unrelated
        // entries, must survive the creation-time sweep.
        assert!(fresh_root_profile.is_dir());
        assert!(fresh_legacy_profile.is_dir());
        assert!(unrelated_dir.is_dir());
        assert!(prefix_named_file.is_file());
    }

    #[test]
    fn sweep_removes_crashed_profiles_and_keeps_unrelated_entries() {
        let root = tempfile::tempdir().unwrap();
        let legacy = tempfile::tempdir().unwrap();
        let crashed_in_root = abandoned_profile(root.path(), "ralgrum-auth-crash");
        let crashed_in_legacy = abandoned_profile(legacy.path(), "ralgrum-auth-old-crash-in-temp");
        let unrelated_dir = abandoned_profile(legacy.path(), "unrelated-dir");
        let prefix_named_file = legacy.path().join("ralgrum-auth-not-a-directory.txt");
        std::fs::write(&prefix_named_file, b"not a profile").unwrap();
        let now = SystemTime::now();

        // A sign-in right after the crash keeps the abandoned profiles
        // because they are too recent for the sweep threshold.
        open_auth_profile_in(root.path(), legacy.path(), now).unwrap();
        assert!(crashed_in_root.is_dir());
        assert!(crashed_in_legacy.is_dir());

        // The next day's sign-in sweeps both the app root and the legacy
        // system temp location while unrelated entries survive.
        let next_day = now + AUTH_PROFILE_SWEEP_AGE;
        let profile = open_auth_profile_in(root.path(), legacy.path(), next_day).unwrap();
        assert!(profile.path().starts_with(root.path()));
        assert!(!crashed_in_root.exists());
        assert!(!crashed_in_legacy.exists());
        assert!(unrelated_dir.is_dir());
        assert!(prefix_named_file.is_file());
    }

    #[test]
    fn profile_creation_tolerates_a_missing_legacy_location() {
        let root = tempfile::tempdir().unwrap();
        let missing_legacy = root.path().join("missing-temp-location");
        let now = SystemTime::now();

        let profile = open_auth_profile_in(root.path(), &missing_legacy, now).unwrap();

        assert!(profile.path().starts_with(root.path()));
    }
}
