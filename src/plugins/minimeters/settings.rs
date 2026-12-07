use std::{
    fs,
    io::{self, Write},
    path::{Path, PathBuf},
    sync::{
        Mutex, OnceLock, RwLock,
        atomic::{AtomicU64, Ordering},
    },
};

use serde::{Deserialize, Serialize};

const FILE_NAME: &str = "minimeters_plugin.json";

#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub(super) struct Settings {
    version: u32,
    pub(super) open_on_startup: bool,
}

impl Default for Settings {
    fn default() -> Self {
        Self {
            version: 1,
            open_on_startup: false,
        }
    }
}

impl Settings {
    pub(super) fn load_or_create() -> Result<Self, String> {
        if let Some(settings) = loaded_current() {
            return Ok(settings);
        }
        let _guard = PERSIST_LOCK
            .get_or_init(|| Mutex::new(()))
            .lock()
            .unwrap_or_else(|poisoned| poisoned.into_inner());
        if let Some(settings) = loaded_current() {
            return Ok(settings);
        }
        let path = settings_path()?;
        let (settings, needs_create) = match fs::read(&path) {
            Ok(bytes) => (decode(&bytes)?, false),
            Err(error) if error.kind() == io::ErrorKind::NotFound => (Self::default(), true),
            Err(error) => return Err(format!("MiniMeters settings could not be read: {error}")),
        };
        settings.validate()?;
        if needs_create {
            settings.persist_unlocked()?;
        }
        set_current(settings.clone());
        Ok(settings)
    }

    pub(super) fn begin_background_persist(&self) -> u64 {
        set_current(self.clone());
        SAVE_REVISION.fetch_add(1, Ordering::AcqRel).wrapping_add(1)
    }

    pub(super) fn persist_revision(&self, revision: u64) -> Result<bool, String> {
        let _guard = PERSIST_LOCK
            .get_or_init(|| Mutex::new(()))
            .lock()
            .unwrap_or_else(|poisoned| poisoned.into_inner());
        if SAVE_REVISION.load(Ordering::Acquire) != revision {
            return Ok(false);
        }
        self.persist_unlocked()?;
        Ok(true)
    }

    pub(super) fn revision_is_current(revision: u64) -> bool {
        SAVE_REVISION.load(Ordering::Acquire) == revision
    }

    fn persist_unlocked(&self) -> Result<(), String> {
        self.validate()?;
        let path = settings_path()?;
        let parent = path
            .parent()
            .ok_or("MiniMeters settings path has no parent directory")?;
        fs::create_dir_all(parent)
            .map_err(|error| format!("MiniMeters settings could not be saved: {error}"))?;
        let bytes = serde_json::to_vec_pretty(self)
            .map_err(|error| format!("MiniMeters settings could not be encoded: {error}"))?;
        let temporary = parent.join(format!(
            ".{FILE_NAME}.{}.tmp",
            uuid::Uuid::new_v4().simple()
        ));
        let result = (|| -> io::Result<()> {
            let mut file = fs::OpenOptions::new()
                .write(true)
                .create_new(true)
                .open(&temporary)?;
            file.write_all(&bytes)?;
            file.sync_all()?;
            replace_file(&temporary, &path)
        })();
        if result.is_err() {
            let _ = fs::remove_file(&temporary);
        }
        result.map_err(|error| format!("MiniMeters settings could not be saved: {error}"))?;
        Ok(())
    }

    fn validate(&self) -> Result<(), String> {
        if self.version != 1 {
            return Err(format!(
                "MiniMeters settings use unsupported version {}",
                self.version
            ));
        }
        Ok(())
    }
}

/// The startup preference, falling back to the default (off) if the settings
/// file cannot be read.
pub(super) fn open_on_startup() -> bool {
    match Settings::load_or_create() {
        Ok(settings) => settings.open_on_startup,
        Err(error) => {
            crate::diagnostics::event("WARN", format!("MiniMeters settings load failed: {error}"));
            false
        }
    }
}

fn loaded_current() -> Option<Settings> {
    CURRENT.get().map(|current| {
        current
            .read()
            .unwrap_or_else(|poisoned| poisoned.into_inner())
            .clone()
    })
}

fn set_current(settings: Settings) {
    let initial = settings.clone();
    *CURRENT
        .get_or_init(|| RwLock::new(initial))
        .write()
        .unwrap_or_else(|poisoned| poisoned.into_inner()) = settings;
}

fn settings_path() -> Result<PathBuf, String> {
    crate::paths::config_dir()
        .map(|directory| directory.join(FILE_NAME))
        .ok_or_else(|| "The ralgruM configuration directory is unavailable".into())
}

/// Accept a UTF-8 byte-order mark so settings saved by Windows editors still
/// load instead of being treated as corrupt.
fn decode(bytes: &[u8]) -> Result<Settings, String> {
    let bytes = bytes.strip_prefix(b"\xEF\xBB\xBF").unwrap_or(bytes);
    serde_json::from_slice(bytes)
        .map_err(|error| format!("MiniMeters settings are invalid: {error}"))
}

static CURRENT: OnceLock<RwLock<Settings>> = OnceLock::new();
static PERSIST_LOCK: OnceLock<Mutex<()>> = OnceLock::new();
static SAVE_REVISION: AtomicU64 = AtomicU64::new(0);

#[cfg(windows)]
fn replace_file(from: &Path, to: &Path) -> io::Result<()> {
    use std::os::windows::ffi::OsStrExt;
    use windows_sys::Win32::Storage::FileSystem::{MOVEFILE_REPLACE_EXISTING, MoveFileExW};

    let from: Vec<u16> = from.as_os_str().encode_wide().chain(Some(0)).collect();
    let to: Vec<u16> = to.as_os_str().encode_wide().chain(Some(0)).collect();
    if unsafe { MoveFileExW(from.as_ptr(), to.as_ptr(), MOVEFILE_REPLACE_EXISTING) } == 0 {
        Err(io::Error::last_os_error())
    } else {
        Ok(())
    }
}

#[cfg(not(windows))]
fn replace_file(from: &Path, to: &Path) -> io::Result<()> {
    fs::rename(from, to)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn does_not_open_on_startup_by_default() {
        assert!(!Settings::default().open_on_startup);
    }

    #[test]
    fn rejects_unknown_versions() {
        let settings = Settings {
            version: 2,
            open_on_startup: false,
        };
        assert!(settings.validate().is_err());
    }

    #[test]
    fn settings_round_trip_through_json() {
        let settings = Settings {
            version: 1,
            open_on_startup: false,
        };
        let encoded = serde_json::to_vec(&settings).unwrap();
        assert_eq!(
            serde_json::from_slice::<Settings>(&encoded).unwrap(),
            settings
        );
    }

    #[test]
    fn utf8_bom_is_tolerated() {
        let settings = Settings {
            version: 1,
            open_on_startup: false,
        };
        let mut encoded = b"\xEF\xBB\xBF".to_vec();
        encoded.extend(serde_json::to_vec(&settings).unwrap());

        assert_eq!(decode(&encoded).unwrap(), settings);
    }
}
