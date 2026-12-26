use crate::service_auth::Service;

#[path = "service_auth_webview_shared.rs"]
mod webview_shared;

#[cfg(windows)]
pub(crate) use webview_shared::MobileAuthorization;
pub(crate) use webview_shared::{BrowserCredentials, SOUNDCLOUD_MOBILE_CLIENT_ID};

impl From<Service> for webview_shared::AuthService {
    fn from(service: Service) -> Self {
        match service {
            Service::Deezer => Self::Deezer,
            Service::SoundCloud => Self::SoundCloud,
        }
    }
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
    #[cfg(any(windows, test))]
    use std::{
        path::Path,
        time::{Duration, SystemTime},
    };

    #[cfg(windows)]
    use crate::service_auth::Service;

    #[cfg(windows)]
    pub(super) use super::webview_shared::{
        COOKIE_CONSENT_REJECTION_SCRIPT, DEEZER_COOKIE_URL, LOGIN_TIMEOUT, POLL_INTERVAL,
        SOUNDCLOUD_COOKIE_URL, SOUNDCLOUD_MOBILE_COOKIE_URL,
    };
    #[cfg(any(windows, test))]
    pub(super) use super::webview_shared::{
        DEEZER_CHALLENGE_COOKIE_SCRIPT, is_soundcloud_redirect, navigation_allowed, pkce_pair,
        soundcloud_authorization_code, soundcloud_authorize_url, soundcloud_refresh_token,
    };

    #[cfg(windows)]
    pub(super) fn login_url(service: Service) -> &'static str {
        super::webview_shared::login_url(service.into())
    }

    #[cfg(windows)]
    pub(super) fn cookie_url(service: Service) -> &'static str {
        super::webview_shared::cookie_url(service.into())
    }

    #[cfg(windows)]
    pub(super) fn cookie_name(service: Service) -> &'static str {
        super::webview_shared::cookie_name(service.into())
    }

    #[cfg(windows)]
    impl Service {
        pub(super) fn display_name(self) -> &'static str {
            super::webview_shared::AuthService::from(self).display_name()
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

#[cfg(any(target_os = "linux", test))]
fn helper_path_for_executable(exe: &std::path::Path) -> Option<std::path::PathBuf> {
    exe.parent()
        .map(|dir| dir.join(webview_shared::HELPER_BINARY_NAME))
}

#[cfg(target_os = "linux")]
mod platform {
    use std::io::{BufRead as _, BufReader, Read as _};
    use std::path::PathBuf;
    use std::process::{Command, Stdio};

    use super::webview_shared::{AuthService, parse_diagnostic_line, parse_helper_response};
    use super::{BrowserCredentials, Service, helper_path_for_executable};

    fn resolve_helper_binary() -> Result<PathBuf, String> {
        let current_exe = std::env::current_exe()
            .map_err(|error| format!("Could not locate the ralgruM executable: {error}"))?;
        let helper = helper_path_for_executable(&current_exe)
            .ok_or_else(|| "Could not determine the sign-in helper directory.".to_string())?;
        if !helper.is_file() {
            return Err(format!(
                "Sign-in helper binary is missing at {}.",
                helper.display()
            ));
        }
        Ok(helper)
    }

    pub(crate) async fn login(service: Service) -> Result<BrowserCredentials, String> {
        let auth_service = AuthService::from(service);
        crate::diagnostics::event(
            "INFO",
            format!(
                "sign-in requested service={} display={} wayland={}",
                auth_service.display_name(),
                std::env::var("XDG_SESSION_TYPE").unwrap_or_else(|_| "unknown".into()),
                std::env::var_os("WAYLAND_DISPLAY").is_some(),
            ),
        );
        let helper = resolve_helper_binary()?;
        let mut command = Command::new(&helper);
        command
            .arg(auth_service.as_arg())
            .stdin(Stdio::piped())
            .stdout(Stdio::piped())
            .stderr(Stdio::piped());
        // Inside an AppImage, WebKitGTK resolves its helper subprocesses
        // relative to the AppDir working directory.
        if let Some(appdir) = std::env::var_os("APPDIR").filter(|value| !value.is_empty()) {
            command.current_dir(appdir);
        }

        let mut child = command
            .spawn()
            .map_err(|error| format!("Could not launch the sign-in helper: {error}"))?;
        // Keep the stdin write end alive for the duration of `login` so
        // cancelling the future or exiting `ralgruM` closes the pipe and tells
        // the helper to shut down cleanly.
        let stdin_guard = child.stdin.take();
        let mut stdout = child
            .stdout
            .take()
            .ok_or_else(|| "Sign-in helper did not expose stdout.".to_string())?;
        let stderr = child
            .stderr
            .take()
            .ok_or_else(|| "Sign-in helper did not expose stderr.".to_string())?;

        let result = tokio::task::spawn_blocking(move || {
            let stderr_thread = std::thread::Builder::new()
                .name("ralgrum-auth-stderr".into())
                .spawn(move || {
                    let mut last_non_diag = None;
                    for line in BufReader::new(stderr).lines().map_while(Result::ok) {
                        if let Some((level, message)) = parse_diagnostic_line(&line) {
                            crate::diagnostics::event(level, message);
                        } else if !line.trim().is_empty() {
                            last_non_diag = Some(line);
                        }
                    }
                    last_non_diag
                })
                .ok();

            let mut stdout_text = String::new();
            let _ = stdout.read_to_string(&mut stdout_text);
            let status = child.wait();
            let last_stderr = stderr_thread
                .and_then(|handle| handle.join().ok())
                .flatten();

            if let Some(outcome) = parse_helper_response(&stdout_text) {
                return outcome;
            }
            if let Some(stderr_line) = last_stderr {
                crate::diagnostics::event(
                    "ERROR",
                    format!("sign-in helper exited unexpectedly: {stderr_line}"),
                );
            }
            match status {
                Ok(status) => Err(format!(
                    "{} sign-in helper stopped unexpectedly ({status}).",
                    auth_service.display_name()
                )),
                Err(error) => Err(format!(
                    "{} sign-in helper failed: {error}",
                    auth_service.display_name()
                )),
            }
        })
        .await
        .map_err(|error| format!("The sign-in helper task stopped unexpectedly: {error}"))?;

        drop(stdin_guard);
        result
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

    #[test]
    fn helper_ipc_round_trips_credentials_errors_and_diagnostics() {
        use super::helper_path_for_executable;
        use super::webview_shared::{
            AuthService, BrowserCredentials, HELPER_BINARY_NAME, MobileAuthorization,
            format_diagnostic_line, format_helper_response, parse_diagnostic_line,
            parse_helper_response,
        };

        assert_eq!(
            AuthService::from_arg(AuthService::Deezer.as_arg()),
            Some(AuthService::Deezer)
        );
        assert_eq!(
            AuthService::from_arg(AuthService::SoundCloud.as_arg()),
            Some(AuthService::SoundCloud)
        );
        assert_eq!(AuthService::from_arg("unknown"), None);

        let credentials = BrowserCredentials {
            desktop: "token-123".into(),
            mobile_authorization: Some(MobileAuthorization {
                code: "code-456".into(),
                verifier: "verifier-789".into(),
            }),
            soundcloud_cookies: Some("a=1".into()),
            soundcloud_refresh_token: Some("refresh".into()),
            deezer_cookies: Some("sid=xyz".into()),
        };
        let noisy_stdout = format!(
            "gtk warning noise\n{}\n",
            format_helper_response(&Ok(credentials))
        );
        let parsed = parse_helper_response(&noisy_stdout).unwrap().unwrap();
        assert_eq!(parsed.desktop, "token-123");
        assert_eq!(
            parsed
                .mobile_authorization
                .as_ref()
                .map(|m| m.code.as_str()),
            Some("code-456")
        );
        assert_eq!(parsed.deezer_cookies.as_deref(), Some("sid=xyz"));

        let err_stdout = format_helper_response(&Err("Deezer sign-in was cancelled.".into()));
        assert_eq!(
            parse_helper_response(&err_stdout),
            Some(Err("Deezer sign-in was cancelled.".into()))
        );
        assert_eq!(parse_helper_response("no marker here"), None);

        let diag = format_diagnostic_line("WARN", "line one\nline two");
        assert_eq!(
            parse_diagnostic_line(&diag),
            Some(("WARN", "line one line two"))
        );
        assert_eq!(parse_diagnostic_line("plain stderr warning"), None);

        let sibling = helper_path_for_executable(Path::new("/tmp/app/usr/bin/ralgruM")).unwrap();
        assert_eq!(
            sibling,
            Path::new("/tmp/app/usr/bin").join(HELPER_BINARY_NAME)
        );
    }

    #[test]
    fn shared_cookie_and_popup_helpers_filter_invalid_entries() {
        use super::webview_shared::{
            find_cookie_value, format_cookie_header, popup_navigation_allowed,
        };

        assert_eq!(
            find_cookie_value([("sid", "abc"), ("arl", "  secret-arl  ")], "arl"),
            Some("secret-arl".into())
        );
        assert_eq!(find_cookie_value([("arl", "   ")], "arl"), None);

        assert_eq!(
            format_cookie_header(
                [
                    ("arl", "secret"),
                    ("ARL", "secret-upper"),
                    ("sid", " s1 "),
                    ("empty", "   "),
                    ("bad", "val\nue"),
                    ("dzr_uniq_id", "u1"),
                ],
                Some("arl"),
            ),
            Some("sid=s1; dzr_uniq_id=u1".into())
        );
        assert_eq!(format_cookie_header([("arl", "only")], Some("arl")), None);
        assert_eq!(
            format_cookie_header([("oauth_token", "t1"), ("datadome", "d1")], None),
            Some("oauth_token=t1; datadome=d1".into())
        );

        assert!(popup_navigation_allowed(""));
        assert!(popup_navigation_allowed("   "));
        assert!(popup_navigation_allowed("about:blank"));
        assert!(popup_navigation_allowed(
            "https://accounts.google.com/o/oauth2/auth"
        ));
        assert!(!popup_navigation_allowed("http://accounts.google.com/"));
        assert!(!popup_navigation_allowed("javascript:alert(1)"));
        assert!(!popup_navigation_allowed("file:///etc/passwd"));
    }
}
