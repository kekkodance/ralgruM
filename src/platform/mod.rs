pub(crate) mod browser_link;
pub(crate) mod external_url;
pub(crate) mod media_control;
pub(crate) mod tray;

/// Caption of the main application window. KWin scripting matches on it.
pub(crate) const MAIN_WINDOW_TITLE: &str = "ralgruM";
/// Caption of the detached lyrics/queue window. It must stay distinct from
/// the main window so KWin scripts can target either one.
pub(crate) const POPOUT_WINDOW_TITLE: &str = "ralgruM Popout";

#[cfg(target_os = "linux")]
pub(crate) mod gtk_host;
#[cfg(any(target_os = "linux", test))]
pub(crate) mod linux_allocator;
#[cfg(target_os = "linux")]
pub(crate) mod linux_instance;
#[cfg(target_os = "linux")]
pub(crate) mod linux_power;
#[cfg(target_os = "linux")]
pub(crate) mod linux_protocol;
#[cfg(target_os = "linux")]
pub(crate) mod linux_webkit;
#[cfg(target_os = "linux")]
pub(crate) mod linux_window;
#[cfg(windows)]
pub(crate) mod windows_browser_link;
#[cfg(windows)]
pub(crate) mod windows_chrome;
#[cfg(windows)]
pub(crate) mod windows_protocol;
#[cfg(windows)]
pub(crate) mod windows_taskbar;

/// Returns true when the current Linux session is a standalone gamescope
/// session (such as SteamOS VR "launch an app" or Game Mode) rather than a
/// desktop environment. Nested Plasma sessions on SteamOS inherit
/// `XDG_SESSION_DESKTOP=gamescope` and `DESKTOP_SESSION=gamescope-wayland`
/// while setting `XDG_CURRENT_DESKTOP=KDE` and `KDE_FULL_SESSION=true`, so
/// only `XDG_CURRENT_DESKTOP` and `KDE_FULL_SESSION` are consulted.
#[cfg(any(target_os = "linux", test))]
pub(crate) fn is_gamescope_only_session(
    xdg_current_desktop: Option<&str>,
    kde_full_session: Option<&str>,
) -> bool {
    if kde_full_session.is_some_and(|value| !value.trim().is_empty()) {
        return false;
    }
    let Some(current) = xdg_current_desktop else {
        return false;
    };
    let mut parts = current
        .split([':', ';'])
        .map(str::trim)
        .filter(|part| !part.is_empty())
        .peekable();
    parts.peek().is_some() && parts.all(|part| part.eq_ignore_ascii_case("gamescope"))
}

/// Returns true when running inside a standalone Linux gamescope session.
/// Cached once per process because session desktop variables stay fixed
/// across renders.
pub(crate) fn is_gamescope_session() -> bool {
    #[cfg(target_os = "linux")]
    {
        static CACHED: std::sync::OnceLock<bool> = std::sync::OnceLock::new();
        *CACHED.get_or_init(|| {
            is_gamescope_only_session(
                std::env::var("XDG_CURRENT_DESKTOP").ok().as_deref(),
                std::env::var("KDE_FULL_SESSION").ok().as_deref(),
            )
        })
    }
    #[cfg(not(target_os = "linux"))]
    {
        false
    }
}

#[cfg(test)]
mod tests {
    use super::is_gamescope_only_session;

    #[test]
    fn detects_gamescope_only_sessions_without_rejecting_nested_plasma() {
        assert!(is_gamescope_only_session(Some("gamescope"), None));
        assert!(is_gamescope_only_session(Some("GAMESCOPE"), Some("")));
        assert!(is_gamescope_only_session(Some("gamescope:gamescope"), None));
        assert!(!is_gamescope_only_session(Some("KDE"), Some("true")));
        assert!(!is_gamescope_only_session(Some("KDE"), None));
        assert!(!is_gamescope_only_session(Some("gamescope"), Some("true")));
        assert!(!is_gamescope_only_session(Some("ubuntu:GNOME"), None));
        assert!(!is_gamescope_only_session(None, None));
        assert!(!is_gamescope_only_session(Some(""), None));
    }
}
