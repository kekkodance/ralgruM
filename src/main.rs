#![cfg_attr(windows, windows_subsystem = "windows")]

mod app;
mod cache;
mod context_menu;
mod domain;
mod downloads;
mod i18n;
mod integrations;
mod library;
mod lyrics;
mod murglar_backend;
mod platform;
mod playback;
mod plugins;
mod provider_response;
mod search;
mod settings;
mod shell;
mod ui;
mod updater;

pub(crate) use app::{
    account_session, diagnostics, entity_navigation, navigation_state, paths, settings_transfer,
    window_state,
};
pub(crate) use domain::smart_mix_title;
pub(crate) use integrations::{discord, service_auth, service_auth_webview, soundcloud_oauth};
#[cfg(target_os = "linux")]
pub(crate) use platform::linux_window;
pub(crate) use platform::{browser_link, external_url, media_control, tray};
#[cfg(windows)]
pub(crate) use platform::{windows_chrome, windows_protocol, windows_taskbar};
pub(crate) use ui::{
    app_button, app_tooltip, artwork_cache, artwork_reveal, assets, browser_scroll,
    browser_scroll_cursor, collection_detail, collection_empty, dialog_layout, drag_cursor,
    empty_state, motion, music_ui, playing_indicator, tab_keyboard, theme, toast,
};

use std::sync::Arc;

use gpui::{App, TitlebarOptions, WindowOptions, prelude::*, px, size};
use gpui_component::Root;
use gpui_platform::application;
use reqwest_client::ReqwestClient;
use tokio::runtime::Builder;

use assets::AppAssets;
use playback::AudioCache;
use settings::{AccountState, SettingsView};
use shell::RalgrumApp;

#[cfg(windows)]
fn start_browser_link_pump(
    cx: &mut App,
    shell: gpui::WeakEntity<RalgrumApp>,
    mut events: futures::channel::mpsc::UnboundedReceiver<
        platform::windows_browser_link::BrowserLinkEvent,
    >,
) {
    use futures::StreamExt as _;

    cx.spawn(async move |cx| {
        while let Some(event) = events.next().await {
            let alive = cx.update(|cx| match event {
                platform::windows_browser_link::BrowserLinkEvent::Restore => {
                    tray::restore_main_window(cx);
                    true
                }
                platform::windows_browser_link::BrowserLinkEvent::Open(entity) => shell
                    .update(cx, |app, cx| {
                        tray::restore_main_window(cx);
                        app.open_browser_link(entity, cx)
                    })
                    .is_ok(),
            });
            if !alive {
                break;
            }
        }
    })
    .detach();
}

#[cfg(target_os = "linux")]
fn start_browser_link_pump(
    cx: &mut App,
    shell: gpui::WeakEntity<RalgrumApp>,
    mut events: futures::channel::mpsc::UnboundedReceiver<
        platform::linux_instance::BrowserLinkEvent,
    >,
) {
    use futures::StreamExt as _;

    cx.spawn(async move |cx| {
        while let Some(event) = events.next().await {
            let alive = cx.update(|cx| match event {
                platform::linux_instance::BrowserLinkEvent::Restore => {
                    tray::restore_main_window(cx);
                    true
                }
                platform::linux_instance::BrowserLinkEvent::Open(entity) => shell
                    .update(cx, |app, cx| {
                        tray::restore_main_window(cx);
                        app.open_browser_link(entity, cx)
                    })
                    .is_ok(),
            });
            if !alive {
                break;
            }
        }
    })
    .detach();
}

fn main() {
    #[cfg(target_os = "linux")]
    platform::linux_allocator::configure_startup();
    if updater::helper::dispatch() {
        return;
    }
    let update_confirmation = updater::helper::confirmation_id();
    diagnostics::init();
    diagnostics::event("INFO", "startup begin");
    let update_handoff_error = updater::helper::take_last_error();
    #[cfg(target_os = "linux")]
    platform::linux_protocol::sync_registration();
    #[cfg(windows)]
    windows_protocol::sync_registration();
    let raw_browser_link =
        browser_link::find_browser_link_arg(&std::env::args().collect::<Vec<_>>());
    if raw_browser_link.is_some()
        && raw_browser_link
            .as_deref()
            .and_then(browser_link::parse_ralgrum_url)
            .is_none()
    {
        diagnostics::event("WARN", "ignored invalid browser link argument");
    }
    #[cfg(windows)]
    let mut browser_launch = platform::windows_browser_link::prepare(raw_browser_link.clone());
    #[cfg(windows)]
    if matches!(
        &browser_launch,
        platform::windows_browser_link::BrowserLinkLaunch::Forwarded
            | platform::windows_browser_link::BrowserLinkLaunch::Unavailable
    ) {
        if matches!(
            &browser_launch,
            platform::windows_browser_link::BrowserLinkLaunch::Forwarded
        ) {
            diagnostics::event("INFO", "secondary launch forwarded to running app");
        } else {
            diagnostics::event("ERROR", "single-instance startup unavailable");
        }
        return;
    }
    #[cfg(target_os = "linux")]
    let mut browser_launch = platform::linux_instance::prepare(raw_browser_link.clone());
    #[cfg(target_os = "linux")]
    if matches!(
        &browser_launch,
        platform::linux_instance::BrowserLinkLaunch::Forwarded
            | platform::linux_instance::BrowserLinkLaunch::Unavailable
    ) {
        if matches!(
            &browser_launch,
            platform::linux_instance::BrowserLinkLaunch::Forwarded
        ) {
            diagnostics::event("INFO", "secondary launch forwarded to running app");
        } else {
            diagnostics::event("ERROR", "single-instance startup unavailable");
        }
        return;
    }
    #[cfg(not(any(windows, target_os = "linux")))]
    let mut initial_browser_links = raw_browser_link
        .as_deref()
        .and_then(browser_link::parse_ralgrum_url)
        .into_iter()
        .collect::<Vec<_>>();
    eprintln!("ralgruM GPUI starting");
    let http_client = Arc::new(
        ReqwestClient::user_agent("ralgrum-gpui").expect("failed to create image HTTP client"),
    );
    application()
        .with_assets(AppAssets)
        .with_http_client(http_client)
        .run(move |cx: &mut App| {
            diagnostics::event("INFO", "GPUI application callback entered");
            #[cfg(any(windows, target_os = "linux"))]
            browser_launch.install_owner(cx);
            #[cfg(any(windows, target_os = "linux"))]
            let mut initial_browser_links = browser_launch.take_initial();
            #[cfg(any(windows, target_os = "linux"))]
            let browser_events = browser_launch.take_events();
            let device_identity = murglar_backend::load_current_user();
            let account_session = account_session::SessionStore::load_current_user();
            let app_settings = navigation_state::SettingsStore::load_current_user();
            let language = app_settings
                .as_ref()
                .map(|store| store.settings().language)
                .unwrap_or_default();
            i18n::set_language(language);
            let mut plugin_startup_errors = Vec::new();
            let plugin_settings = plugins::PluginStore::load_current_user().map(|store| {
                let (store, errors) = plugins::prepare_startup(store);
                plugin_startup_errors = errors;
                store
            });
            let restore_window = app_settings
                .as_ref()
                .map(|store| store.settings().restore_window)
                .unwrap_or_else(|_| navigation_state::AppSettings::default().restore_window);
            let window_state = window_state::WindowStateStore::load_current_user();
            gpui_component::init(cx);
            context_menu::init(cx);
            theme::configure_component_theme(cx);

            let runtime = Arc::new(
                Builder::new_multi_thread()
                    .worker_threads(std::cmp::min(
                        std::thread::available_parallelism()
                            .map(|p| p.get())
                            .unwrap_or(4),
                        4,
                    ))
                    .enable_all()
                    .build()
                    .expect("failed to start async runtime"),
            );
            let displays = cx
                .displays()
                .into_iter()
                .map(|display| window_state::StartupDisplay {
                    bounds: display.bounds(),
                    id: display.id(),
                })
                .collect::<Vec<_>>();
            let saved_state = window_state
                .as_ref()
                .and_then(window_state::WindowStateStore::saved);
            let bounds = window_state::startup_bounds(restore_window, saved_state, &displays, cx);
            cx.open_window(
                WindowOptions {
                    window_bounds: Some(bounds),
                    display_id: window_state::display_id_for(
                        restore_window,
                        saved_state,
                        &displays,
                    ),
                    app_id: Some("ralgruM".into()),
                    inactive_frame_interval: platform::is_gamescope_session()
                        .then_some(std::time::Duration::from_millis(500)),
                    titlebar: Some(TitlebarOptions {
                        title: Some(platform::MAIN_WINDOW_TITLE.into()),
                        appears_transparent: true,
                        ..Default::default()
                    }),
                    app_owns_titlebar_drag: true,
                    #[cfg(target_os = "linux")]
                    window_decorations: Some(gpui::WindowDecorations::Client),
                    window_min_size: Some(size(px(900.), px(620.))),
                    ..Default::default()
                },
                move |window, cx| {
                    diagnostics::event("INFO", "main window construction begin");
                    let account = cx.new(|_| AccountState::new(device_identity, account_session));
                    let cache_dir = paths::cache_dir().join("audio-v1");
                    let saved = app_settings.as_ref().map_or_else(
                        |_| navigation_state::AppSettings::default(),
                        |store| store.settings().clone(),
                    );
                    let cache = AudioCache::new(cache_dir, saved.audio_cache_limit_mb);
                    let plugin_startup = plugin_settings.as_ref().ok().cloned();
                    let cleanup_cache = cache.clone();
                    let cleanup_task = runtime.spawn(async move {
                        if let Err(error) = cleanup_cache.purge_partial_prefetch().await {
                            diagnostics::event(
                                "WARN",
                                format!("audio cache prefetch cleanup failed: {error}"),
                            );
                        }
                    });
                    drop(cleanup_task);
                    let settings = cx.new(|cx| {
                        SettingsView::new(
                            account.clone(),
                            runtime.clone(),
                            app_settings,
                            plugin_settings,
                            cache.clone(),
                            window,
                            cx,
                        )
                    });
                    settings.update(cx, |settings, cx| {
                        settings.fetch_startup_profile(cx);
                        settings.start_soundcloud_refresh(cx);
                    });
                    let window_state = cx.new(|cx| {
                        window_state::WindowStateManager::new(
                            settings.clone(),
                            window_state,
                            window,
                            cx,
                        )
                    });
                    let view = cx.new(|cx| {
                        RalgrumApp::new(
                            settings.clone(),
                            account,
                            runtime.clone(),
                            window_state.clone(),
                            window,
                            cx,
                        )
                    });
                    if let Some(error) = update_handoff_error {
                        toast::push_global(
                            cx,
                            toast::ToastKind::Error,
                            "Update was not installed",
                            Some(error.into()),
                        );
                    }
                    tray::install(cx, window, view.downgrade());
                    #[cfg(target_os = "linux")]
                    platform::linux_window::apply_window_icon(window, cx);
                    #[cfg(target_os = "linux")]
                    platform::linux_power::install(cx, view.downgrade());
                    for entity in initial_browser_links.drain(..) {
                        view.update(cx, |app, cx| app.open_browser_link(entity, cx));
                    }
                    #[cfg(any(windows, target_os = "linux"))]
                    if let Some(events) = browser_events {
                        start_browser_link_pump(cx, view.downgrade(), events);
                    }
                    let view_on_close = view.downgrade();
                    window.on_window_should_close(cx, move |window, cx| {
                        view_on_close
                            .update(cx, |app, cx| app.should_close(window, cx))
                            .unwrap_or(true)
                    });
                    let initially_active = window.is_window_active();
                    playing_indicator::set_window_active(cx, initially_active);
                    if !initially_active && platform::is_gamescope_session() {
                        view.update(cx, |app, cx| app.set_background_ui_suspended(true, cx));
                    }
                    view.update(cx, |_, cx| {
                        cx.observe_window_activation(window, |app, window, cx| {
                            let active = window.is_window_active();
                            playing_indicator::set_window_active(cx, active);
                            if active {
                                app.set_background_ui_suspended(false, cx);
                            } else if platform::is_gamescope_session() {
                                app.set_background_ui_suspended(true, cx);
                                artwork_cache::trim_inactive_global(window, cx);
                            }
                            if !active {
                                #[cfg(target_os = "linux")]
                                cx.background_executor()
                                    .spawn(async {
                                        platform::linux_allocator::trim_unused_heap();
                                    })
                                    .detach();
                            }
                            window.refresh();
                        })
                        .detach();
                    });
                    diagnostics::event("INFO", "main window construction complete");
                    #[cfg(target_os = "linux")]
                    {
                        let timer_executor = cx.background_executor().clone();
                        cx.background_executor()
                            .spawn(async move {
                                timer_executor
                                    .timer(std::time::Duration::from_secs(5))
                                    .await;
                                platform::linux_allocator::trim_unused_heap();
                            })
                            .detach();
                    }
                    let root = cx.new(|cx| Root::new(view, window, cx));
                    if let Some(store) = plugin_startup.as_ref() {
                        plugins::activate_enabled(store, cx);
                    }
                    for error in plugin_startup_errors.drain(..) {
                        toast::push_global(
                            cx,
                            toast::ToastKind::Error,
                            "Plugin could not be enabled",
                            Some(error.into()),
                        );
                    }
                    if let Some(id) = update_confirmation {
                        updater::helper::confirm(id);
                    }
                    root
                },
            )
            .unwrap();
            cx.activate(true);
            diagnostics::event("INFO", "GPUI application activated");
            #[cfg(windows)]
            if let Err(error) = playback::resolver::preview_klickaud_verification_if_requested() {
                diagnostics::event(
                    "WARN",
                    format!("klickaud preview unavailable reason={error}"),
                );
            }
        });
}
