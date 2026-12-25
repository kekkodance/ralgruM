//! `ralgrum://` scheme registration for Linux.
//!
//! Windows registers the scheme in HKCU; Linux registers it through a user
//! `.desktop` entry with `MimeType=x-scheme-handler/ralgrum` and refreshes
//! the desktop database. Everything is best effort so a read-only home or
//! missing desktop tools never block startup.
//!
//! AppImage integrators such as Gear Lever install their own visible launcher
//! entry (for example `ralgrum.desktop`). When another `.desktop` entry
//! already integrates this executable and handles `x-scheme-handler/ralgrum`
//! with a URL argument, no second file is needed and any stale `ralgruM.desktop`
//! is removed. Otherwise `ralgruM.desktop` is written with `NoDisplay=true`
//! pointing at `$APPIMAGE` (not the ephemeral `/tmp/.mount_*` FUSE mount) so
//! `ralgrum://` links work without adding a duplicate shortcut in SteamOS or
//! desktop app launchers.

use std::{
    ffi::OsStr,
    path::{Path, PathBuf},
    process::Command,
};

use crate::diagnostics;

const SCHEME: &str = "ralgrum";
const SCHEME_MIME: &str = "x-scheme-handler/ralgrum";
const DESKTOP_FILE_NAME: &str = "ralgruM.desktop";
const APP_ID: &str = "ralgruM";
const ICON_NAME: &str = "ralgruM";
const ICON_SIZE_DIR: &str = "512x512";
/// Embed the same 512px icon shipped in the Linux AppImage so installation
/// works when the executable is launched outside the repository directory.
const APP_ICON_PNG: &[u8] = include_bytes!("../../assets/app-icon-512.png");

/// The registration content, kept separate from installation so the desktop
/// file text can be unit tested without touching the filesystem.
#[derive(Clone, Debug, Eq, PartialEq)]
struct RegistrationPlan {
    exec_line: String,
    icon: String,
}

impl RegistrationPlan {
    fn for_executable(path: &Path) -> Option<Self> {
        let executable = path.to_str()?.to_owned();
        Some(Self {
            // A bare `%u` field code receives the whole URL including the
            // ralgrum:// scheme as one argument. Prefixing a literal scheme
            // would double it (`ralgrum://ralgrum://open?...`) and the
            // parser would reject the activation.
            exec_line: format!("{} %u", quote_desktop_argument(&executable)),
            icon: ICON_NAME.to_owned(),
        })
    }

    /// Protocol-only desktop entry (`NoDisplay=true`) so `xdg-open` can route
    /// `ralgrum://` URLs without creating a duplicate launcher icon alongside
    /// Gear Lever or system-installed shortcuts.
    fn desktop_file(&self) -> String {
        format!(
            "[Desktop Entry]\n\
             Type=Application\n\
             Name={APP_ID}\n\
             Comment=ralgruM music player\n\
             Exec={}\n\
             Icon={}\n\
             Terminal=false\n\
             NoDisplay=true\n\
             Categories=Audio;AudioVideo;\n\
             MimeType={SCHEME_MIME};\n\
             StartupWMClass={APP_ID}\n",
            self.exec_line, self.icon
        )
    }
}

/// Resolves the stable executable path to register in `.desktop` files.
/// Inside an AppImage, `std::env::current_exe()` points into the temporary
/// `/tmp/.mount_*` FUSE directory that disappears on exit; `$APPIMAGE` holds
/// the real persistent AppImage path on disk.
fn resolve_executable(appimage: Option<&OsStr>, current_exe: Option<&Path>) -> Option<PathBuf> {
    if let Some(appimage) = appimage
        && !appimage.is_empty()
    {
        let path = Path::new(appimage);
        if path.is_absolute() {
            return Some(path.to_path_buf());
        }
    }
    current_exe.map(Path::to_path_buf)
}

/// Quotes one argument of a desktop entry `Exec` line. The spec says
/// arguments containing a reserved character must be quoted by enclosing
/// them in double quotes and escaping double quotes, backticks, dollar
/// signs and backslashes with a preceding backslash.
fn quote_desktop_argument(value: &str) -> String {
    let mut quoted = String::with_capacity(value.len() + 2);
    quoted.push('"');
    for character in value.chars() {
        match character {
            '"' | '`' | '$' | '\\' => {
                quoted.push('\\');
                quoted.push(character);
            }
            character => quoted.push(character),
        }
    }
    quoted.push('"');
    quoted
}

/// Returns true when a `.desktop` file's `[Desktop Entry]` section already
/// integrates `executable` and handles `x-scheme-handler/ralgrum` with a URL
/// field code (`%u` or `%U`).
fn desktop_entry_handles_scheme(contents: &str, executable: &str) -> bool {
    let mut in_desktop_entry = false;
    let mut exec_value: Option<&str> = None;
    let mut try_exec_value: Option<&str> = None;
    let mut mime_value: Option<&str> = None;
    let mut hidden = false;

    for raw_line in contents.lines() {
        let line = raw_line.trim();
        if line.is_empty() || line.starts_with('#') {
            continue;
        }
        if line.starts_with('[') && line.ends_with(']') {
            if in_desktop_entry {
                break;
            }
            in_desktop_entry = line == "[Desktop Entry]";
            continue;
        }
        if !in_desktop_entry {
            continue;
        }
        let Some((key, value)) = line.split_once('=') else {
            continue;
        };
        let key = key.trim();
        let value = value.trim();
        match key {
            "Exec" => exec_value = Some(value),
            "TryExec" => try_exec_value = Some(value),
            "MimeType" => mime_value = Some(value),
            "Hidden" => hidden = value.eq_ignore_ascii_case("true"),
            _ => {}
        }
    }

    if hidden {
        return false;
    }
    let Some(exec) = exec_value else {
        return false;
    };
    let declares_scheme = mime_value.is_some_and(|mimes| {
        mimes
            .split(';')
            .map(str::trim)
            .any(|mime| mime == SCHEME_MIME)
    });
    if !declares_scheme {
        return false;
    }
    let has_url_arg = exec
        .split_whitespace()
        .any(|token| matches!(token.trim_matches('"'), "%u" | "%U"));
    if !has_url_arg {
        return false;
    }
    let quoted_executable = quote_desktop_argument(executable);
    try_exec_value.is_some_and(|value| value == executable)
        || exec.contains(&quoted_executable)
        || exec
            .split_whitespace()
            .any(|token| token.trim_matches('"') == executable)
}

/// Checks whether another `.desktop` entry (such as Gear Lever's
/// `ralgrum.desktop`) in `applications_dir` already integrates `executable`
/// as a working `ralgrum://` handler.
fn has_external_scheme_handler(applications_dir: &Path, executable: &str) -> bool {
    let Ok(entries) = std::fs::read_dir(applications_dir) else {
        return false;
    };
    for entry in entries.flatten() {
        let name = entry.file_name();
        if name == OsStr::new(DESKTOP_FILE_NAME) {
            continue;
        }
        let path = entry.path();
        if path.extension() != Some(OsStr::new("desktop")) {
            continue;
        }
        let Ok(contents) = std::fs::read_to_string(&path) else {
            continue;
        };
        if desktop_entry_handles_scheme(&contents, executable) {
            return true;
        }
    }
    false
}

/// Removes an outdated `ralgruM.desktop` when an external integrator already
/// provides a full `ralgrum://` handler, returning true if a file was removed.
fn remove_stale_desktop_file(applications_dir: &Path) -> bool {
    let target = applications_dir.join(DESKTOP_FILE_NAME);
    match std::fs::remove_file(&target) {
        Ok(()) => {
            diagnostics::event(
                "INFO",
                format!(
                    "removed redundant Linux protocol desktop entry {}",
                    target.display()
                ),
            );
            true
        }
        Err(error) if error.kind() == std::io::ErrorKind::NotFound => false,
        Err(error) => {
            diagnostics::event(
                "WARN",
                format!(
                    "could not remove redundant Linux protocol desktop entry {}: {error}",
                    target.display()
                ),
            );
            false
        }
    }
}

/// Writes the plan under `$XDG_DATA_HOME` (or `~/.local/share` as the spec
/// fallback). Returns the base directory on success so callers can chain
/// the icon export.
fn install_desktop_file(data_home: &Path, plan: &RegistrationPlan) -> bool {
    let directory = data_home.join("applications");
    if let Err(error) = std::fs::create_dir_all(&directory) {
        diagnostics::event(
            "WARN",
            format!(
                "Linux {SCHEME} protocol registration failed: {directory:?} could not be created: {error}"
            ),
        );
        return false;
    }
    let target = directory.join(DESKTOP_FILE_NAME);
    let temporary = directory.join(format!(".{DESKTOP_FILE_NAME}.tmp"));
    // Write through a temporary file and rename so a crash mid-write never
    // leaves a truncated desktop entry behind.
    if let Err(error) = std::fs::write(&temporary, plan.desktop_file()) {
        diagnostics::event(
            "WARN",
            format!(
                "Linux {SCHEME} protocol registration failed: {temporary:?} could not be written: {error}"
            ),
        );
        return false;
    }
    if let Err(error) = std::fs::rename(&temporary, &target) {
        diagnostics::event(
            "WARN",
            format!(
                "Linux {SCHEME} protocol registration failed: {target:?} could not be installed: {error}"
            ),
        );
        let _ = std::fs::remove_file(&temporary);
        return false;
    }
    true
}

/// Copies the shipped app icon into the hicolor icon theme so `Icon=ralgruM`
/// resolves on desktops that do not inspect the executable directory.
fn install_icon(data_home: &Path) {
    let target = data_home
        .join("icons")
        .join("hicolor")
        .join(ICON_SIZE_DIR)
        .join("apps")
        .join(format!("{ICON_NAME}.png"));
    if let Err(error) = std::fs::create_dir_all(target.parent().unwrap_or(&target)) {
        diagnostics::event(
            "WARN",
            format!(
                "Linux {SCHEME} icon installation failed: {} could not be created: {error}",
                target.parent().unwrap_or(&target).display()
            ),
        );
        return;
    }
    if let Err(error) = std::fs::write(&target, APP_ICON_PNG) {
        diagnostics::event(
            "WARN",
            format!(
                "Linux {SCHEME} icon installation failed: embedded icon could not be written to {}: {error}",
                target.display()
            ),
        );
    }
}

/// Refreshes the MIME application database so the new handler is picked up
/// without a re-login. The tool is optional on minimal installs, so a
/// missing binary is fine; the desktop environment rescans on demand too.
fn refresh_desktop_database(data_home: &Path) {
    let applications = data_home.join("applications");
    let status = Command::new("update-desktop-database")
        .arg(&applications)
        .stdout(std::process::Stdio::null())
        .stderr(std::process::Stdio::null())
        .status();
    if let Err(error) = status {
        diagnostics::event(
            "INFO",
            format!("update-desktop-database is not available: {error}"),
        );
    }
}

/// `$XDG_DATA_HOME` per the basedir spec, falling back to `~/.local/share`
/// when the variable is unset. The `dirs` crate already implements the
/// fallback, including its requirement that an unset or relative XDG value
/// is ignored.
fn data_home() -> Option<PathBuf> {
    let home = dirs::data_dir()?;
    if home.as_os_str().is_empty() {
        return None;
    }
    Some(home)
}

/// Installs or refreshes the `ralgrum://` handler.
pub(crate) fn sync_registration() {
    let appimage = std::env::var_os("APPIMAGE");
    let current_exe = std::env::current_exe().ok();
    let Some(executable) = resolve_executable(appimage.as_deref(), current_exe.as_deref()) else {
        diagnostics::event(
            "WARN",
            format!("Linux {SCHEME} protocol registration skipped: executable path unavailable"),
        );
        return;
    };
    let Some(executable_str) = executable.to_str() else {
        diagnostics::event(
            "WARN",
            format!("Linux {SCHEME} protocol registration skipped: executable path is not UTF-8"),
        );
        return;
    };
    let Some(data_home) = data_home() else {
        return;
    };
    let applications_dir = data_home.join("applications");
    if has_external_scheme_handler(&applications_dir, executable_str) {
        if remove_stale_desktop_file(&applications_dir) {
            refresh_desktop_database(&data_home);
        }
        return;
    }
    let Some(plan) = RegistrationPlan::for_executable(&executable) else {
        return;
    };
    if !install_desktop_file(&data_home, &plan) {
        return;
    }
    install_icon(&data_home);
    refresh_desktop_database(&data_home);
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn prefers_appimage_path_over_ephemeral_mount_executable() {
        let resolved = resolve_executable(
            Some(OsStr::new("/home/steamos/AppImages/ralgrum.appimage")),
            Some(Path::new("/tmp/.mount_ralgruCcjBhG/usr/bin/ralgruM")),
        );
        assert_eq!(
            resolved.as_deref(),
            Some(Path::new("/home/steamos/AppImages/ralgrum.appimage"))
        );

        let fallback = resolve_executable(None, Some(Path::new("/usr/bin/ralgruM")));
        assert_eq!(fallback.as_deref(), Some(Path::new("/usr/bin/ralgruM")));

        let relative_ignored = resolve_executable(
            Some(OsStr::new("relative/ralgrum.appimage")),
            Some(Path::new("/usr/bin/ralgruM")),
        );
        assert_eq!(
            relative_ignored.as_deref(),
            Some(Path::new("/usr/bin/ralgruM"))
        );
    }

    #[test]
    fn plan_quotes_executable_paths_with_spaces() {
        let plan =
            RegistrationPlan::for_executable(Path::new("/opt/ralgruM App/bin/ralgruM")).unwrap();
        assert_eq!(plan.exec_line, r#""/opt/ralgruM App/bin/ralgruM" %u"#);
    }

    #[test]
    fn plan_escapes_reserved_characters() {
        assert_eq!(
            quote_desktop_argument(r#"C:\weird"path`$x"#),
            r#""C:\\weird\"path\`\$x""#
        );
    }

    #[test]
    fn desktop_file_sets_nodisplay_and_scheme_keys() {
        let plan = RegistrationPlan::for_executable(Path::new("/usr/bin/ralgruM")).unwrap();
        let desktop = plan.desktop_file();
        assert!(desktop.contains("[Desktop Entry]\n"));
        assert!(desktop.contains("NoDisplay=true\n"));
        assert!(desktop.contains("MimeType=x-scheme-handler/ralgrum;\n"));
        assert!(desktop.contains("StartupWMClass=ralgruM\n"));
        assert!(desktop.contains("Categories=Audio;AudioVideo;\n"));
        assert!(desktop.contains("Terminal=false\n"));
        assert!(desktop.contains("Name=ralgruM\n"));
        assert!(desktop.contains("Comment=ralgruM music player\n"));
        assert!(desktop.contains("Icon=ralgruM\n"));
        assert!(desktop.contains(r#"Exec="/usr/bin/ralgruM" %u"#));
        assert_eq!(plan.icon, "ralgruM");
    }

    #[test]
    fn recognizes_gear_lever_entry_only_when_it_passes_url_argument() {
        let appimage = "/home/steamos/AppImages/ralgrum.appimage";
        let with_url_arg = "\
[Desktop Entry]
Type=Application
Name=ralgruM
TryExec=/home/steamos/AppImages/ralgrum.appimage
Exec=env DESKTOPINTEGRATION=1 /home/steamos/AppImages/ralgrum.appimage %u
MimeType=x-scheme-handler/ralgrum;
";
        assert!(desktop_entry_handles_scheme(with_url_arg, appimage));

        let without_url_arg = "\
[Desktop Entry]
Type=Application
Name=ralgruM
TryExec=/home/steamos/AppImages/ralgrum.appimage
Exec=env DESKTOPINTEGRATION=1 /home/steamos/AppImages/ralgrum.appimage
MimeType=x-scheme-handler/ralgrum;
";
        assert!(!desktop_entry_handles_scheme(without_url_arg, appimage));

        let hidden_entry = "\
[Desktop Entry]
Type=Application
Hidden=true
TryExec=/home/steamos/AppImages/ralgrum.appimage
Exec=/home/steamos/AppImages/ralgrum.appimage %u
MimeType=x-scheme-handler/ralgrum;
";
        assert!(!desktop_entry_handles_scheme(hidden_entry, appimage));
    }

    #[test]
    fn skips_and_removes_redundant_desktop_file_when_external_handler_exists() {
        let dir = tempfile::tempdir().unwrap();
        let apps = dir.path().join("applications");
        std::fs::create_dir_all(&apps).unwrap();
        let appimage = "/home/steamos/AppImages/ralgrum.appimage";
        std::fs::write(
            apps.join("ralgrum.desktop"),
            format!(
                "[Desktop Entry]\nType=Application\nTryExec={appimage}\nExec=env DESKTOPINTEGRATION=1 {appimage} %u\nMimeType=x-scheme-handler/ralgrum;\n"
            ),
        )
        .unwrap();
        std::fs::write(
            apps.join(DESKTOP_FILE_NAME),
            "[Desktop Entry]\nName=ralgruM\n",
        )
        .unwrap();

        assert!(has_external_scheme_handler(&apps, appimage));
        assert!(remove_stale_desktop_file(&apps));
        assert!(!apps.join(DESKTOP_FILE_NAME).exists());
    }

    #[test]
    fn non_utf8_executable_paths_are_rejected() {
        use std::os::unix::ffi::OsStrExt;
        let path = std::ffi::OsStr::from_bytes(b"/usr/bin/ralgr\xFFm");
        assert!(RegistrationPlan::for_executable(Path::new(path)).is_none());
    }

    #[test]
    fn scheme_constants_are_stable() {
        assert_eq!(SCHEME, "ralgrum");
        assert_eq!(DESKTOP_FILE_NAME, "ralgruM.desktop");
    }
}
