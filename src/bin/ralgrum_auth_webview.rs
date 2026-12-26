//! Isolated Linux GTK/WebKitGTK sign-in helper process.
//!
//! Both Deezer and SoundCloud use WebKitGTK inside this helper so
//! libwebkit2gtk, libjavascriptcoregtk, libsoup, ICU, and GStreamer stay out
//! of the main `ralgruM` process, and all WebKit memory is returned to the OS
//! as soon as sign-in finishes or is cancelled.

#[cfg(not(target_os = "linux"))]
fn main() {}

#[cfg(target_os = "linux")]
#[path = "../platform/linux_webkit.rs"]
mod linux_webkit;

#[cfg(target_os = "linux")]
#[path = "../integrations/service_auth_webview_shared.rs"]
mod shared;

#[cfg(target_os = "linux")]
fn main() {
    linux_impl::run();
}

#[cfg(target_os = "linux")]
mod linux_impl {
    use std::cell::{Cell, RefCell};
    use std::io::{self, Read as _, Write as _};
    use std::rc::Rc;
    use std::sync::mpsc;
    use std::time::{Duration, Instant};

    use gtk::glib::{self, ControlFlow, Propagation, SourceId};
    use gtk::prelude::*;
    use gtk::{Window as GtkWindow, WindowPosition, WindowType};
    use webkit2gtk::{
        CookieAcceptPolicy, CookieManager, CookieManagerExt, LoadEvent, NavigationPolicyDecision,
        NavigationPolicyDecisionExt, PolicyDecisionExt, PolicyDecisionType, SettingsExt,
        URIRequestExt, UserContentInjectedFrames, UserContentManager, UserContentManagerExt,
        UserScript, UserScriptInjectionTime, WebView as WebKitWebView, WebViewExt,
        WebsiteDataManagerExt,
    };
    use wry::{
        NewWindowResponse, PageLoadEvent, WebView, WebViewBuilder, WebViewBuilderExtUnix,
        WebViewExtUnix,
    };

    use crate::linux_webkit;
    use crate::shared::{
        AuthService, BrowserCredentials, COOKIE_CONSENT_REJECTION_SCRIPT, DEEZER_COOKIE_URL,
        LOGIN_TIMEOUT, MobileAuthorization, POLL_INTERVAL, SOUNDCLOUD_COOKIE_URL,
        SOUNDCLOUD_MOBILE_COOKIE_URL, cookie_name, cookie_url, find_cookie_value,
        format_cookie_header, format_diagnostic_line, format_helper_response,
        is_soundcloud_redirect, login_url, navigation_allowed, pkce_pair, popup_navigation_allowed,
        soundcloud_authorization_code, soundcloud_authorize_url, soundcloud_refresh_token,
    };

    /// WebKitGTK's native Linux user agent advertises an invalid `Version/60.5`
    /// Safari string and triggers bot/browser rejections across both SoundCloud
    /// and Deezer. The AppImage also neutralizes WebKitGTK 2.52's hard-coded
    /// `soundcloud.com` `Chrome/300.0.0.0` quirk so this real macOS Safari user
    /// agent reaches both HTTP requests and `navigator.userAgent`. Keep it in
    /// sync with `SAFARI_PLATFORM_SCRIPT`.
    const WEBVIEW_USER_AGENT: &str = "Mozilla/5.0 (Macintosh; Intel Mac OS X 10_15_7) AppleWebKit/605.1.15 (KHTML, like Gecko) Version/18.6 Safari/605.1.15";
    const MAIN_WINDOW_SIZE: (i32, i32) = (1040, 760);
    const POPUP_WINDOW_SIZE: (i32, i32) = (560, 720);
    const SESSION_TICK_INTERVAL: Duration = Duration::from_millis(100);
    const APP_ICON: &[u8] = include_bytes!("../../assets/app-icon.png");

    /// WebKitGTK reports `Linux x86_64` / `Linux aarch64` even when the user
    /// agent says macOS. Align the JavaScript navigator properties across both
    /// top-level frames and subframes before any page script runs so the
    /// browser fingerprint stays coherent with `WEBVIEW_USER_AGENT`.
    const SAFARI_PLATFORM_SCRIPT: &str = r#"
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

    #[derive(Clone, Copy, Eq, PartialEq)]
    enum HarvestStep {
        DeezerCookies,
        SoundCloudMobileCookies,
        SoundCloudRefreshCookie,
    }

    enum SessionPhase {
        WaitingDesktopCookie,
        WaitingSoundCloudMobile {
            desktop: String,
            verifier: String,
            state: String,
        },
        Harvesting {
            desktop: String,
            mobile_authorization: Option<MobileAuthorization>,
            soundcloud_cookies: Option<String>,
            soundcloud_refresh_token: Option<String>,
            deezer_cookies: Option<String>,
            step: HarvestStep,
        },
        Done,
    }

    struct LoginSession {
        service: AuthService,
        started: Instant,
        next_poll: Instant,
        webview: WebView,
        window: GtkWindow,
        closed: bool,
        cookie_request_in_flight: bool,
        phase: SessionPhase,
        redirect_receiver: mpsc::Receiver<String>,
        result: Option<Result<BrowserCredentials, String>>,
    }

    enum TickAction {
        None,
        PollDesktopCookie {
            cookie_manager: CookieManager,
            service: AuthService,
        },
        HarvestCookies {
            cookie_manager: CookieManager,
            step: HarvestStep,
        },
        Finish,
    }

    thread_local! {
        static SESSION: RefCell<Option<LoginSession>> = const { RefCell::new(None) };
        static TIMER: RefCell<Option<SourceId>> = const { RefCell::new(None) };
        static POPUP_WINDOWS: RefCell<Vec<GtkWindow>> = const { RefCell::new(Vec::new()) };
        static FINAL_RESULT: RefCell<Option<Result<BrowserCredentials, String>>> =
            const { RefCell::new(None) };
    }

    fn load_window_icon() -> Option<gtk::gdk_pixbuf::Pixbuf> {
        let image = image::load_from_memory(APP_ICON).ok()?.into_rgba8();
        let (width, height) = image.dimensions();
        let bytes = glib::Bytes::from_owned(image.into_raw());
        Some(gtk::gdk_pixbuf::Pixbuf::from_bytes(
            &bytes,
            gtk::gdk_pixbuf::Colorspace::Rgb,
            true,
            8,
            width as i32,
            height as i32,
            (width * 4) as i32,
        ))
    }

    fn emit_diag(level: &str, message: impl AsRef<str>) {
        let mut stderr = io::stderr().lock();
        let _ = writeln!(
            stderr,
            "{}",
            format_diagnostic_line(level, message.as_ref())
        );
    }

    fn write_response(result: &Result<BrowserCredentials, String>) {
        let mut stdout = io::stdout().lock();
        let _ = writeln!(stdout, "{}", format_helper_response(result));
        let _ = stdout.flush();
    }

    fn window_title(service: AuthService) -> &'static str {
        match service {
            AuthService::Deezer => "Sign in to Deezer",
            AuthService::SoundCloud => "Sign in to SoundCloud",
        }
    }

    /// Lets cross-origin login and challenge frames keep their cookies.
    fn allow_login_challenge_cookies(webview: &WebView) {
        let Some(data_manager) = webview.webview().website_data_manager() else {
            emit_diag(
                "WARN",
                "sign-in webview has no WebKit data manager; cookie policy unchanged",
            );
            return;
        };
        data_manager.set_itp_enabled(false);
        let Some(cookie_manager) = data_manager.cookie_manager() else {
            emit_diag(
                "WARN",
                "sign-in webview has no WebKit cookie manager; cookie policy unchanged",
            );
            return;
        };
        cookie_manager.set_accept_policy(CookieAcceptPolicy::Always);
        emit_diag(
            "INFO",
            "sign-in webview allows third-party cookies for sign-in flows",
        );
    }

    fn attach_diagnostics(wk: &WebKitWebView, label: &'static str) {
        wk.connect_load_failed(move |_, event, uri, error| {
            let message = error.message();
            let level = if message.to_ascii_lowercase().contains("cancel") {
                "INFO"
            } else {
                "WARN"
            };
            emit_diag(
                level,
                format!("sign-in {label} load failed event={event:?} uri={uri} error={message}"),
            );
            false
        });
        wk.connect_web_process_terminated(move |_, reason| {
            emit_diag(
                "ERROR",
                format!("sign-in {label} web process terminated reason={reason:?}"),
            );
        });
    }

    fn create_popup_webview(
        opener: &WebKitWebView,
        url: &str,
        redirect_sender: mpsc::Sender<String>,
    ) -> Option<WebKitWebView> {
        if !popup_navigation_allowed(url) {
            emit_diag("WARN", format!("sign-in webview blocked popup url={url}"));
            return None;
        }
        emit_diag("INFO", format!("sign-in webview opening popup url={url}"));

        let user_content = UserContentManager::new();
        for script_source in [COOKIE_CONSENT_REJECTION_SCRIPT, SAFARI_PLATFORM_SCRIPT] {
            let script = UserScript::new(
                script_source,
                UserContentInjectedFrames::AllFrames,
                UserScriptInjectionTime::Start,
                &[],
                &[],
            );
            user_content.add_script(&script);
        }

        let popup_webview = WebKitWebView::builder()
            .related_view(opener)
            .user_content_manager(&user_content)
            .build();
        if let Some(settings) = WebViewExt::settings(&popup_webview) {
            settings.set_user_agent(Some(WEBVIEW_USER_AGENT));
            settings.set_enable_webgl(true);
            settings.set_enable_webaudio(true);
            settings.set_enable_page_cache(true);
        }
        attach_diagnostics(&popup_webview, "popup");

        let nav_redirect_sender = redirect_sender.clone();
        popup_webview.connect_decide_policy(move |_, policy_decision, policy_type| {
            if policy_type != PolicyDecisionType::NavigationAction {
                return false;
            }
            let Some(policy) = policy_decision.dynamic_cast_ref::<NavigationPolicyDecision>()
            else {
                return false;
            };
            let Some(uri) = policy
                .navigation_action()
                .and_then(|action| action.request())
                .and_then(|request| request.uri())
            else {
                return false;
            };
            let raw_url = uri.as_str();
            if is_soundcloud_redirect(raw_url) {
                let _ = nav_redirect_sender.send(raw_url.to_owned());
                policy_decision.ignore();
                return true;
            }
            if navigation_allowed(raw_url) {
                policy_decision.use_();
            } else {
                policy_decision.ignore();
            }
            true
        });

        let nested_redirect_sender = redirect_sender;
        popup_webview.connect_create(move |webview, action| {
            let url = action
                .request()
                .and_then(|request| request.uri())
                .map(|uri| uri.as_str().to_owned())
                .unwrap_or_default();
            create_popup_webview(webview, &url, nested_redirect_sender.clone())
                .map(|child| child.upcast::<gtk::Widget>())
        });

        let popup_window = GtkWindow::new(WindowType::Toplevel);
        popup_window.set_title("Sign in");
        popup_window.set_default_size(POPUP_WINDOW_SIZE.0, POPUP_WINDOW_SIZE.1);
        popup_window.set_position(WindowPosition::Center);
        popup_window.set_resizable(true);
        if let Some(icon) = load_window_icon() {
            popup_window.set_icon(Some(&icon));
        }
        let container = gtk::Box::new(gtk::Orientation::Vertical, 0);
        container.pack_start(&popup_webview, true, true, 0);
        popup_window.add(&container);

        let window_for_title = popup_window.clone();
        popup_webview.connect_title_notify(move |webview| {
            if let Some(title) = webview.title() {
                let title = title.trim();
                if !title.is_empty() {
                    window_for_title.set_title(title);
                }
            }
        });

        let window_for_show = popup_window.clone();
        popup_webview.connect_ready_to_show(move |_| {
            window_for_show.show_all();
            window_for_show.present();
        });

        let window_for_close = popup_window.clone();
        popup_webview.connect_close(move |_| {
            window_for_close.close();
        });

        let window_for_destroy = popup_window.clone();
        popup_window.connect_destroy(move |_| {
            POPUP_WINDOWS.with(|windows| {
                windows
                    .borrow_mut()
                    .retain(|entry| entry != &window_for_destroy);
            });
        });

        POPUP_WINDOWS.with(|windows| {
            windows.borrow_mut().push(popup_window);
        });

        Some(popup_webview)
    }

    fn cookie_manager_for(webview: &WebView) -> Option<CookieManager> {
        webview
            .webview()
            .website_data_manager()
            .and_then(|manager| manager.cookie_manager())
    }

    fn harvest_url(step: HarvestStep) -> &'static str {
        match step {
            HarvestStep::DeezerCookies => DEEZER_COOKIE_URL,
            HarvestStep::SoundCloudMobileCookies => SOUNDCLOUD_MOBILE_COOKIE_URL,
            HarvestStep::SoundCloudRefreshCookie => SOUNDCLOUD_COOKIE_URL,
        }
    }

    fn harvest_error_context(step: HarvestStep) -> &'static str {
        match step {
            HarvestStep::DeezerCookies => "Could not preserve the Deezer sign-in session",
            HarvestStep::SoundCloudMobileCookies => {
                "Could not preserve the SoundCloud sign-in session"
            }
            HarvestStep::SoundCloudRefreshCookie => {
                "Could not preserve the SoundCloud refresh session"
            }
        }
    }

    fn execute_tick_action(action: TickAction, from_timer: bool) {
        match action {
            TickAction::None => {}
            TickAction::Finish => finish_session(from_timer),
            TickAction::PollDesktopCookie {
                cookie_manager,
                service,
            } => {
                cookie_manager.cookies(
                    cookie_url(service),
                    None::<&webkit2gtk::gio::Cancellable>,
                    move |result| {
                        let pairs = result.map(|cookies| {
                            cookies
                                .into_iter()
                                .map(|mut cookie| {
                                    (
                                        cookie.name().map(|n| n.to_string()).unwrap_or_default(),
                                        cookie.value().map(|v| v.to_string()).unwrap_or_default(),
                                    )
                                })
                                .collect()
                        });
                        handle_desktop_cookie_result(service, pairs);
                    },
                );
            }
            TickAction::HarvestCookies {
                cookie_manager,
                step,
            } => {
                cookie_manager.cookies(
                    harvest_url(step),
                    None::<&webkit2gtk::gio::Cancellable>,
                    move |result| {
                        let pairs = result.map(|cookies| {
                            cookies
                                .into_iter()
                                .map(|mut cookie| {
                                    (
                                        cookie.name().map(|n| n.to_string()).unwrap_or_default(),
                                        cookie.value().map(|v| v.to_string()).unwrap_or_default(),
                                    )
                                })
                                .collect()
                        });
                        handle_harvest_result(step, pairs);
                    },
                );
            }
        }
    }

    fn tick_session() -> ControlFlow {
        let (flow, action) = SESSION.with(|cell| {
            let mut guard = cell.borrow_mut();
            let Some(session) = guard.as_mut() else {
                return (ControlFlow::Break, TickAction::Finish);
            };
            if session.result.is_some() {
                return (ControlFlow::Break, TickAction::Finish);
            }
            if session.started.elapsed() >= LOGIN_TIMEOUT {
                session.result = Some(Err(format!(
                    "{} sign-in timed out.",
                    session.service.display_name()
                )));
                emit_diag(
                    "WARN",
                    format!(
                        "sign-in webview timed out service={}",
                        session.service.display_name()
                    ),
                );
                return (ControlFlow::Break, TickAction::Finish);
            }
            if session.closed {
                session.result = Some(Err(format!(
                    "{} sign-in was cancelled.",
                    session.service.display_name()
                )));
                emit_diag(
                    "INFO",
                    format!(
                        "sign-in webview cancelled service={}",
                        session.service.display_name()
                    ),
                );
                return (ControlFlow::Break, TickAction::Finish);
            }
            if session.cookie_request_in_flight {
                return (ControlFlow::Continue, TickAction::None);
            }

            let action = match &mut session.phase {
                SessionPhase::WaitingDesktopCookie => {
                    if Instant::now() < session.next_poll {
                        return (ControlFlow::Continue, TickAction::None);
                    }
                    session.next_poll = Instant::now() + POLL_INTERVAL;
                    let Some(cookie_manager) = cookie_manager_for(&session.webview) else {
                        session.result = Some(Err(
                            "Could not inspect the sign-in session: cookie manager unavailable."
                                .into(),
                        ));
                        return (ControlFlow::Break, TickAction::Finish);
                    };
                    session.cookie_request_in_flight = true;
                    TickAction::PollDesktopCookie {
                        cookie_manager,
                        service: session.service,
                    }
                }
                SessionPhase::WaitingSoundCloudMobile { .. } => {
                    let Ok(redirect) = session.redirect_receiver.try_recv() else {
                        return (ControlFlow::Continue, TickAction::None);
                    };
                    let SessionPhase::WaitingSoundCloudMobile {
                        desktop,
                        verifier,
                        state,
                    } = std::mem::replace(&mut session.phase, SessionPhase::Done)
                    else {
                        unreachable!();
                    };
                    match soundcloud_authorization_code(&redirect, &state) {
                        Ok(code) => {
                            let Some(cookie_manager) = cookie_manager_for(&session.webview) else {
                                session.result = Some(Err(
                                    "Could not preserve the SoundCloud sign-in session: cookie manager unavailable."
                                        .into(),
                                ));
                                return (ControlFlow::Break, TickAction::Finish);
                            };
                            session.phase = SessionPhase::Harvesting {
                                desktop,
                                mobile_authorization: Some(MobileAuthorization { code, verifier }),
                                soundcloud_cookies: None,
                                soundcloud_refresh_token: None,
                                deezer_cookies: None,
                                step: HarvestStep::SoundCloudMobileCookies,
                            };
                            session.cookie_request_in_flight = true;
                            TickAction::HarvestCookies {
                                cookie_manager,
                                step: HarvestStep::SoundCloudMobileCookies,
                            }
                        }
                        Err(error) => {
                            session.result = Some(Err(error));
                            return (ControlFlow::Break, TickAction::Finish);
                        }
                    }
                }
                SessionPhase::Harvesting { step, .. } => {
                    let step = *step;
                    let Some(cookie_manager) = cookie_manager_for(&session.webview) else {
                        session.result = Some(Err(format!(
                            "{}: cookie manager unavailable.",
                            harvest_error_context(step)
                        )));
                        return (ControlFlow::Break, TickAction::Finish);
                    };
                    session.cookie_request_in_flight = true;
                    TickAction::HarvestCookies {
                        cookie_manager,
                        step,
                    }
                }
                SessionPhase::Done => return (ControlFlow::Break, TickAction::Finish),
            };
            (ControlFlow::Continue, action)
        });

        execute_tick_action(action, true);
        flow
    }

    fn handle_desktop_cookie_result(
        service: AuthService,
        result: Result<Vec<(String, String)>, glib::Error>,
    ) {
        let mut load_mobile_url: Option<(WebKitWebView, String)> = None;
        let next_action = SESSION.with(|cell| {
            let mut guard = cell.borrow_mut();
            let Some(session) = guard.as_mut() else {
                return TickAction::None;
            };
            session.cookie_request_in_flight = false;
            if session.result.is_some() || session.closed {
                return TickAction::None;
            }
            if !matches!(session.phase, SessionPhase::WaitingDesktopCookie) {
                return TickAction::None;
            }

            let pairs = match result {
                Ok(pairs) => pairs,
                Err(error) => {
                    emit_diag(
                        "WARN",
                        format!(
                            "sign-in cookie inspection failed service={}: {error}",
                            service.display_name()
                        ),
                    );
                    session.result = Some(Err(format!(
                        "Could not inspect the sign-in session: {error}"
                    )));
                    return TickAction::Finish;
                }
            };
            let Some(desktop) = find_cookie_value(
                pairs
                    .iter()
                    .map(|(name, value)| (name.as_str(), value.as_str())),
                cookie_name(service),
            ) else {
                return TickAction::None;
            };

            emit_diag(
                "INFO",
                format!("sign-in cookie observed service={}", service.display_name()),
            );

            match service {
                AuthService::SoundCloud => {
                    let (verifier, challenge) = pkce_pair();
                    let state = uuid::Uuid::new_v4().simple().to_string();
                    match soundcloud_authorize_url(&challenge, &state) {
                        Ok(url) => {
                            session.phase = SessionPhase::WaitingSoundCloudMobile {
                                desktop,
                                verifier,
                                state,
                            };
                            load_mobile_url = Some((session.webview.webview(), url));
                            TickAction::None
                        }
                        Err(error) => {
                            session.result = Some(Err(error));
                            TickAction::Finish
                        }
                    }
                }
                AuthService::Deezer => {
                    let Some(cookie_manager) = cookie_manager_for(&session.webview) else {
                        session.result = Some(Err(
                            "Could not preserve the Deezer sign-in session: cookie manager unavailable."
                                .into(),
                        ));
                        return TickAction::Finish;
                    };
                    session.phase = SessionPhase::Harvesting {
                        desktop,
                        mobile_authorization: None,
                        soundcloud_cookies: None,
                        soundcloud_refresh_token: None,
                        deezer_cookies: None,
                        step: HarvestStep::DeezerCookies,
                    };
                    session.cookie_request_in_flight = true;
                    TickAction::HarvestCookies {
                        cookie_manager,
                        step: HarvestStep::DeezerCookies,
                    }
                }
            }
        });

        if let Some((wk, url)) = load_mobile_url {
            wk.load_uri(&url);
        }
        execute_tick_action(next_action, false);
    }

    fn handle_harvest_result(
        completed_step: HarvestStep,
        result: Result<Vec<(String, String)>, glib::Error>,
    ) {
        let next_action = SESSION.with(|cell| {
            let mut guard = cell.borrow_mut();
            let Some(session) = guard.as_mut() else {
                return TickAction::None;
            };
            session.cookie_request_in_flight = false;
            if session.result.is_some() || session.closed {
                return TickAction::None;
            }
            let pairs = match result {
                Ok(pairs) => pairs,
                Err(error) => {
                    session.result = Some(Err(format!(
                        "{}: {error}",
                        harvest_error_context(completed_step)
                    )));
                    return TickAction::Finish;
                }
            };

            let SessionPhase::Harvesting {
                desktop,
                mobile_authorization,
                soundcloud_cookies,
                soundcloud_refresh_token: sc_refresh,
                deezer_cookies,
                step,
            } = &mut session.phase
            else {
                return TickAction::None;
            };
            if *step != completed_step {
                return TickAction::None;
            }

            match completed_step {
                HarvestStep::DeezerCookies => {
                    *deezer_cookies = format_cookie_header(
                        pairs
                            .iter()
                            .map(|(name, value)| (name.as_str(), value.as_str())),
                        Some("arl"),
                    );
                    session.result = Some(Ok(BrowserCredentials {
                        desktop: std::mem::take(desktop),
                        mobile_authorization: mobile_authorization.take(),
                        soundcloud_cookies: soundcloud_cookies.take(),
                        soundcloud_refresh_token: sc_refresh.take(),
                        deezer_cookies: deezer_cookies.take(),
                    }));
                    session.phase = SessionPhase::Done;
                    TickAction::Finish
                }
                HarvestStep::SoundCloudMobileCookies => {
                    *soundcloud_cookies = format_cookie_header(
                        pairs
                            .iter()
                            .map(|(name, value)| (name.as_str(), value.as_str())),
                        None,
                    );
                    *step = HarvestStep::SoundCloudRefreshCookie;
                    let Some(cookie_manager) = cookie_manager_for(&session.webview) else {
                        session.result = Some(Err(
                            "Could not preserve the SoundCloud refresh session: cookie manager unavailable."
                                .into(),
                        ));
                        return TickAction::Finish;
                    };
                    session.cookie_request_in_flight = true;
                    TickAction::HarvestCookies {
                        cookie_manager,
                        step: HarvestStep::SoundCloudRefreshCookie,
                    }
                }
                HarvestStep::SoundCloudRefreshCookie => {
                    *sc_refresh = soundcloud_refresh_token(
                        pairs
                            .iter()
                            .map(|(name, value)| (name.as_str(), value.as_str())),
                    );
                    session.result = Some(Ok(BrowserCredentials {
                        desktop: std::mem::take(desktop),
                        mobile_authorization: mobile_authorization.take(),
                        soundcloud_cookies: soundcloud_cookies.take(),
                        soundcloud_refresh_token: sc_refresh.take(),
                        deezer_cookies: deezer_cookies.take(),
                    }));
                    session.phase = SessionPhase::Done;
                    TickAction::Finish
                }
            }
        });

        execute_tick_action(next_action, false);
    }

    fn finish_session(called_from_timer: bool) {
        if let Some(timer) = TIMER.with(|timer| timer.borrow_mut().take())
            && !called_from_timer
        {
            timer.remove();
        }
        let popups = POPUP_WINDOWS.with(|windows| std::mem::take(&mut *windows.borrow_mut()));
        for popup in popups {
            popup.close();
        }
        let session = SESSION.with(|session| session.borrow_mut().take());
        let Some(mut session) = session else {
            gtk::main_quit();
            return;
        };
        let service = session.service.display_name();
        match session.result.as_ref() {
            Some(Ok(_)) => emit_diag(
                "INFO",
                format!("sign-in webview completed service={service}"),
            ),
            Some(Err(error)) => emit_diag(
                "WARN",
                format!("sign-in webview failed service={service}: {error}"),
            ),
            None => emit_diag(
                "WARN",
                format!("sign-in webview finished without a result service={service}"),
            ),
        }
        let outcome = session.result.take().unwrap_or_else(|| {
            Err(format!(
                "{} sign-in finished without a result.",
                session.service.display_name()
            ))
        });
        FINAL_RESULT.with(|cell| {
            *cell.borrow_mut() = Some(outcome);
        });
        drop(session.webview);
        session.window.close();
        drop(session.window);
        gtk::main_quit();
    }

    /// Watches stdin for EOF so this helper exits cleanly if the parent
    /// `ralgruM` process quits or cancels the sign-in task.
    fn spawn_parent_exit_watcher() {
        let _ = std::thread::Builder::new()
            .name("ralgrum-auth-parent-watch".into())
            .spawn(|| {
                let mut stdin = io::stdin().lock();
                let mut byte = [0u8; 1];
                while let Ok(count) = stdin.read(&mut byte) {
                    if count == 0 {
                        break;
                    }
                }
                glib::MainContext::default().invoke(|| {
                    SESSION.with(|session| {
                        if let Some(session) = session.borrow_mut().as_mut() {
                            session.closed = true;
                        }
                    });
                });
            });
    }

    pub(super) fn run() {
        let Some(service) = std::env::args()
            .nth(1)
            .as_deref()
            .and_then(AuthService::from_arg)
        else {
            write_response(&Err(
                "Sign-in helper started with an invalid service argument.".into(),
            ));
            return;
        };

        // The WebKit compatibility switches must run before GTK or any other
        // subsystem starts.
        let webkit_dmabuf_defaulted = linux_webkit::disable_dmabuf_renderer_if_unset();
        emit_diag(
            "INFO",
            if webkit_dmabuf_defaulted {
                "WebKit DMA-BUF renderer disabled for Linux compatibility"
            } else {
                "WebKit DMA-BUF renderer left at the configured environment value"
            },
        );
        let gnutls_client_hello_stabilized = linux_webkit::stabilize_gnutls_client_hello_if_unset();
        emit_diag(
            "INFO",
            if gnutls_client_hello_stabilized {
                "GnuTLS ClientHello tickets and extension shuffling disabled for sign-in compatibility"
            } else {
                "GnuTLS TLS priority left at the configured environment value"
            },
        );

        if let Err(error) = gtk::init() {
            emit_diag("ERROR", format!("sign-in helper gtk::init failed: {error}"));
            write_response(&Err(format!("Could not initialize GTK: {error}")));
            return;
        }

        spawn_parent_exit_watcher();

        emit_diag(
            "INFO",
            format!(
                "sign-in webview constructing service={} display={} wayland={} dmabuf_disabled={}",
                service.display_name(),
                std::env::var("XDG_SESSION_TYPE").unwrap_or_else(|_| "unknown".into()),
                std::env::var_os("WAYLAND_DISPLAY").is_some(),
                std::env::var("WEBKIT_DISABLE_DMABUF_RENDERER").unwrap_or_else(|_| "unset".into()),
            ),
        );
        emit_diag(
            "INFO",
            "sign-in webview will use an ephemeral WebKit context",
        );

        let (redirect_sender, redirect_receiver) = mpsc::channel();
        let (width, height) = MAIN_WINDOW_SIZE;
        let title = window_title(service);
        emit_diag("INFO", "sign-in webview creating GTK window");
        let window = GtkWindow::new(WindowType::Toplevel);
        window.set_title(title);
        window.set_default_size(width, height);
        window.set_position(WindowPosition::Center);
        window.set_resizable(true);
        if let Some(icon) = load_window_icon() {
            window.set_icon(Some(&icon));
        }
        let container = gtk::Box::new(gtk::Orientation::Vertical, 0);
        window.add(&container);
        emit_diag("INFO", "sign-in webview GTK window ready");
        window.connect_delete_event(|_, _| {
            SESSION.with(|session| {
                if let Some(session) = session.borrow_mut().as_mut() {
                    session.closed = true;
                }
            });
            Propagation::Proceed
        });

        let nav_redirect_sender = redirect_sender.clone();
        let popup_redirect_sender = redirect_sender;
        let builder = WebViewBuilder::new()
            .with_incognito(true)
            .with_focused(true)
            .with_user_agent(WEBVIEW_USER_AGENT)
            .with_on_page_load_handler(|event, url| {
                let event = match event {
                    PageLoadEvent::Started => "started",
                    PageLoadEvent::Finished => "finished",
                };
                emit_diag(
                    "INFO",
                    format!("sign-in webview page event={event} url={url}"),
                );
            })
            .with_initialization_script_for_main_only(COOKIE_CONSENT_REJECTION_SCRIPT, false)
            .with_initialization_script_for_main_only(SAFARI_PLATFORM_SCRIPT, false)
            .with_navigation_handler(move |raw_url| {
                if is_soundcloud_redirect(&raw_url) {
                    let _ = nav_redirect_sender.send(raw_url);
                    return false;
                }
                navigation_allowed(&raw_url)
            })
            .with_new_window_req_handler(move |url, features| {
                match create_popup_webview(
                    &features.opener.webview,
                    &url,
                    popup_redirect_sender.clone(),
                ) {
                    Some(webview) => NewWindowResponse::Create { webview },
                    None => NewWindowResponse::Deny,
                }
            });

        emit_diag(
            "INFO",
            format!(
                "sign-in webview using macOS Safari user agent service={}",
                service.display_name()
            ),
        );
        emit_diag("INFO", "sign-in webview builder ready");
        emit_diag(
            "INFO",
            format!(
                "sign-in webview creating WebKitGTK view service={}",
                service.display_name()
            ),
        );
        let webview = match builder.build_gtk(&container) {
            Ok(webview) => webview,
            Err(error) => {
                emit_diag(
                    "ERROR",
                    format!(
                        "sign-in webview WebKitGTK initialization failed service={}: {error}",
                        service.display_name()
                    ),
                );
                write_response(&Err(format!("Could not initialize WebKitGTK: {error}")));
                return;
            }
        };
        let _ = webview.focus();
        allow_login_challenge_cookies(&webview);
        let wk = webview.webview();
        attach_diagnostics(&wk, "webview");
        let runtime_logged = Rc::new(Cell::new(false));
        wk.connect_load_changed(move |_, event| {
            if event == LoadEvent::Finished && !runtime_logged.replace(true) {
                glib::idle_add_local_once(|| {
                    SESSION.with(|cell| {
                        if let Some(session) = cell.borrow().as_ref() {
                            let _ = session.webview.evaluate_script_with_callback(
                                "navigator.userAgent + ' | ' + navigator.platform",
                                |runtime| {
                                    emit_diag("INFO", format!("sign-in webview runtime={runtime}"));
                                },
                            );
                        }
                    });
                });
            }
        });
        if let Err(error) = webview.load_url(login_url(service)) {
            emit_diag(
                "ERROR",
                format!(
                    "sign-in webview initial navigation failed service={}: {error}",
                    service.display_name()
                ),
            );
            write_response(&Err(format!("Could not open the sign-in page: {error}")));
            return;
        }
        window.show_all();
        window.present();
        emit_diag(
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
            cookie_request_in_flight: false,
            phase: SessionPhase::WaitingDesktopCookie,
            redirect_receiver,
            result: None,
        };
        SESSION.with(|cell| {
            *cell.borrow_mut() = Some(session);
        });
        let timer = glib::timeout_add_local(SESSION_TICK_INTERVAL, tick_session);
        TIMER.with(|cell| {
            *cell.borrow_mut() = Some(timer);
        });

        gtk::main();

        let outcome = FINAL_RESULT
            .with(|cell| cell.borrow_mut().take())
            .unwrap_or_else(|| {
                Err(format!(
                    "{} sign-in finished without a result.",
                    service.display_name()
                ))
            });
        write_response(&outcome);
    }
}
