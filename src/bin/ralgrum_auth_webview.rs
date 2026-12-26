//! Isolated Linux GTK/WebKitGTK sign-in helper process.
//!
//! Keeping WebKitGTK and wry inside this helper keeps libwebkit2gtk,
//! libjavascriptcoregtk, libsoup, ICU, and GStreamer out of the main `ralgruM`
//! process, and guarantees all WebKit memory is returned to the OS as soon as
//! sign-in finishes or is cancelled.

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
    use std::cell::RefCell;
    use std::io::{self, Read as _, Write as _};
    use std::sync::mpsc;
    use std::time::Instant;

    use gtk::glib::{self, ControlFlow, Propagation, SourceId};
    use gtk::prelude::*;
    use gtk::{Window as GtkWindow, WindowPosition, WindowType};
    use wry::{PageLoadEvent, WebView, WebViewBuilder, WebViewBuilderExtUnix, WebViewExtUnix};

    use crate::linux_webkit;
    use crate::shared::{
        AuthService, BrowserCredentials, COOKIE_CONSENT_REJECTION_SCRIPT,
        DEEZER_CHALLENGE_COOKIE_SCRIPT, DEEZER_COOKIE_URL, LOGIN_TIMEOUT, MobileAuthorization,
        POLL_INTERVAL, SOUNDCLOUD_COOKIE_URL, SOUNDCLOUD_MOBILE_COOKIE_URL, cookie_name,
        cookie_url, format_diagnostic_line, format_helper_response, is_soundcloud_redirect,
        login_url, navigation_allowed, pkce_pair, soundcloud_authorization_code,
        soundcloud_authorize_url, soundcloud_refresh_token,
    };

    /// SoundCloud's DataDome challenge rejects WebKitGTK's native user agent
    /// and the hard-coded `Chrome/300.0.0.0` quirk WebKit applies to
    /// `soundcloud.com`. The AppImage build removes that quirk from the
    /// bundled WebKit, so this Safari user agent reaches both the HTTP
    /// requests and `navigator.userAgent`. Keep it in sync with the platform
    /// reported by `SOUNDCLOUD_SAFARI_SPOOF_SCRIPT`.
    const SOUNDCLOUD_USER_AGENT: &str = "Mozilla/5.0 (Macintosh; Intel Mac OS X 10_15_7) AppleWebKit/605.1.15 (KHTML, like Gecko) Version/18.6 Safari/605.1.15";
    const APP_ICON: &[u8] = include_bytes!("../../assets/app-icon.png");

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

    struct LoginSession {
        service: AuthService,
        started: Instant,
        next_poll: Instant,
        webview: WebView,
        window: GtkWindow,
        closed: bool,
        mobile: MobileStep,
        mobile_authorization: Option<MobileAuthorization>,
        redirect_receiver: mpsc::Receiver<String>,
        desktop_cookie: Option<String>,
        result: Option<Result<BrowserCredentials, String>>,
    }

    thread_local! {
        static SESSION: RefCell<Option<LoginSession>> = const { RefCell::new(None) };
        static TIMER: RefCell<Option<SourceId>> = const { RefCell::new(None) };
        static FINAL_RESULT: RefCell<Option<Result<BrowserCredentials, String>>> =
            const { RefCell::new(None) };
    }

    enum MobileStep {
        NotStarted,
        Navigating { verifier: String, state: String },
        Done,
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

    /// Lets the cross-origin challenge frame keep its cookies.
    fn allow_login_challenge_cookies(webview: &WebView) {
        use webkit2gtk::{
            CookieAcceptPolicy, CookieManagerExt as _, WebViewExt as _, WebsiteDataManagerExt as _,
        };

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
            "sign-in webview allows third-party cookies for the login challenge",
        );
    }

    fn tick_session() -> ControlFlow {
        let outcome = SESSION.with(|session| {
            let mut session = session.borrow_mut();
            let Some(session) = session.as_mut() else {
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
                emit_diag(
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
                emit_diag(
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
            if session.service == AuthService::SoundCloud {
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

    fn poll_desktop_cookie(session: &mut LoginSession) -> Option<()> {
        let cookies = match session.webview.cookies_for_url(cookie_url(session.service)) {
            Ok(cookies) => cookies,
            Err(error) => {
                emit_diag(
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
                emit_diag(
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

    fn harvest_cookie_jars(session: &mut LoginSession) {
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
        let deezer_cookies = if session.service == AuthService::Deezer {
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
        let soundcloud_cookies = if session.service == AuthService::SoundCloud {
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
        let soundcloud_refresh_token = if session.service == AuthService::SoundCloud {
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

    fn finish_session() {
        if let Some(timer) = TIMER.with(|timer| timer.borrow_mut().take()) {
            timer.remove();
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
        let webkit_dmabuf_defaulted = linux_webkit::disable_dmabuf_renderer_if_unset();
        emit_diag(
            "INFO",
            if webkit_dmabuf_defaulted {
                "WebKit DMA-BUF renderer disabled for Linux compatibility"
            } else {
                "WebKit DMA-BUF renderer left at the configured environment value"
            },
        );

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
        let (width, height, title) = match service {
            AuthService::Deezer => (560, 720, "Sign in to Deezer"),
            AuthService::SoundCloud => (1040, 760, "Sign in to SoundCloud"),
        };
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

        let builder = WebViewBuilder::new()
            .with_incognito(true)
            .with_focused(true)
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
            .with_navigation_handler(move |raw_url| {
                if is_soundcloud_redirect(&raw_url) {
                    let _ = redirect_sender.send(raw_url);
                    return false;
                }
                navigation_allowed(&raw_url)
            });
        let builder = if matches!(service, AuthService::SoundCloud) {
            emit_diag(
                "INFO",
                "sign-in webview using the macOS Safari user agent for SoundCloud",
            );
            builder
                .with_user_agent(SOUNDCLOUD_USER_AGENT)
                .with_initialization_script_for_main_only(SOUNDCLOUD_SAFARI_SPOOF_SCRIPT, true)
        } else {
            emit_diag(
                "INFO",
                "sign-in webview using the WebKitGTK native user agent",
            );
            builder.with_initialization_script_for_main_only(DEEZER_CHALLENGE_COOKIE_SCRIPT, false)
        };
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
        let _ = webview.evaluate_script_with_callback("navigator.userAgent", |user_agent| {
            emit_diag("INFO", format!("sign-in webview user agent={user_agent}"));
        });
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
            mobile: if service == AuthService::SoundCloud {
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
        let timer = glib::timeout_add_local(POLL_INTERVAL, tick_session);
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
