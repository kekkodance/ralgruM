//! Linux glibc allocator tuning to avoid per-thread arena fragmentation.
//!
//! On multi-core Linux systems glibc defaults to creating up to 8 arenas per
//! CPU core and dynamically raises its mmap/trim thresholds up to 32 MiB per
//! arena after temporary startup allocations (shader compilation, artwork
//! decoding, HTTP/JSON responses). Capping arenas and thresholds keeps private
//! RSS closer to actual live usage while small allocations still hit glibc's
//! lock-free per-thread tcache.

use std::ffi::OsStr;
use std::time::{Duration, Instant};

#[cfg(all(target_os = "linux", target_env = "gnu"))]
const M_TRIM_THRESHOLD: std::ffi::c_int = -1;
#[cfg(all(target_os = "linux", target_env = "gnu"))]
const M_MMAP_THRESHOLD: std::ffi::c_int = -3;
#[cfg(all(target_os = "linux", target_env = "gnu"))]
const M_ARENA_MAX: std::ffi::c_int = -8;

const DEFAULT_ARENA_MAX: i32 = 2;
const DEFAULT_MMAP_THRESHOLD_BYTES: i32 = 128 * 1024;
const DEFAULT_TRIM_THRESHOLD_BYTES: i32 = 128 * 1024;
const TRIM_COOLDOWN: Duration = Duration::from_secs(5);

#[cfg(all(target_os = "linux", target_env = "gnu"))]
unsafe extern "C" {
    fn mallopt(param: std::ffi::c_int, value: std::ffi::c_int) -> std::ffi::c_int;
    fn malloc_trim(pad: usize) -> std::ffi::c_int;
}

#[derive(Clone, Copy, Debug, Eq, PartialEq)]
struct StartupTuning {
    arena_max: Option<i32>,
    mmap_threshold: Option<i32>,
    trim_threshold: Option<i32>,
}

fn is_env_set(value: Option<&OsStr>) -> bool {
    value.is_some_and(|raw| !raw.is_empty())
}

fn desired_startup_tuning(
    arena_max_env: Option<&OsStr>,
    mmap_threshold_env: Option<&OsStr>,
    trim_threshold_env: Option<&OsStr>,
) -> StartupTuning {
    StartupTuning {
        arena_max: (!is_env_set(arena_max_env)).then_some(DEFAULT_ARENA_MAX),
        mmap_threshold: (!is_env_set(mmap_threshold_env)).then_some(DEFAULT_MMAP_THRESHOLD_BYTES),
        trim_threshold: (!is_env_set(trim_threshold_env)).then_some(DEFAULT_TRIM_THRESHOLD_BYTES),
    }
}

fn should_trim_now(last_trim: Option<Instant>, now: Instant) -> bool {
    last_trim.is_none_or(|previous| now.saturating_duration_since(previous) >= TRIM_COOLDOWN)
}

/// Applies glibc arena and threshold limits at process startup before worker
/// threads spawn. Explicit `MALLOC_*` environment overrides are preserved.
#[cfg(target_os = "linux")]
pub(crate) fn configure_startup() {
    let arena_env = std::env::var_os("MALLOC_ARENA_MAX");
    let mmap_env = std::env::var_os("MALLOC_MMAP_THRESHOLD_");
    let trim_env = std::env::var_os("MALLOC_TRIM_THRESHOLD_");
    let tuning = desired_startup_tuning(
        arena_env.as_deref(),
        mmap_env.as_deref(),
        trim_env.as_deref(),
    );

    #[cfg(target_env = "gnu")]
    unsafe {
        if let Some(arenas) = tuning.arena_max {
            let _ = mallopt(M_ARENA_MAX, arenas);
        }
        if let Some(mmap_bytes) = tuning.mmap_threshold {
            let _ = mallopt(M_MMAP_THRESHOLD, mmap_bytes);
        }
        if let Some(trim_bytes) = tuning.trim_threshold {
            let _ = mallopt(M_TRIM_THRESHOLD, trim_bytes);
        }
    }
    #[cfg(not(target_env = "gnu"))]
    let _ = tuning;
}

/// Returns free pages from glibc arenas to the OS after startup, track
/// downloads, or when the window goes inactive. Rate-limited so rapid events
/// cannot thrash the allocator, and intended to run on a background thread off
/// the UI/audio paths.
#[cfg(target_os = "linux")]
pub(crate) fn trim_unused_heap() {
    use std::sync::Mutex;

    static LAST_TRIM: Mutex<Option<Instant>> = Mutex::new(None);
    let now = Instant::now();
    {
        let Ok(mut guard) = LAST_TRIM.try_lock() else {
            return;
        };
        if !should_trim_now(*guard, now) {
            return;
        }
        *guard = Some(now);
    }

    #[cfg(target_env = "gnu")]
    unsafe {
        let _ = malloc_trim(0);
    }
}

#[cfg(test)]
mod tests {
    use std::ffi::OsStr;
    use std::time::{Duration, Instant};

    use super::{
        DEFAULT_ARENA_MAX, DEFAULT_MMAP_THRESHOLD_BYTES, DEFAULT_TRIM_THRESHOLD_BYTES,
        StartupTuning, TRIM_COOLDOWN, desired_startup_tuning, should_trim_now,
    };

    #[test]
    fn startup_tuning_defaults_all_parameters_when_env_is_unset() {
        assert_eq!(
            desired_startup_tuning(None, None, None),
            StartupTuning {
                arena_max: Some(DEFAULT_ARENA_MAX),
                mmap_threshold: Some(DEFAULT_MMAP_THRESHOLD_BYTES),
                trim_threshold: Some(DEFAULT_TRIM_THRESHOLD_BYTES),
            }
        );
        assert_eq!(
            desired_startup_tuning(Some(OsStr::new("")), None, Some(OsStr::new(""))),
            StartupTuning {
                arena_max: Some(DEFAULT_ARENA_MAX),
                mmap_threshold: Some(DEFAULT_MMAP_THRESHOLD_BYTES),
                trim_threshold: Some(DEFAULT_TRIM_THRESHOLD_BYTES),
            }
        );
    }

    #[test]
    fn startup_tuning_preserves_explicit_env_overrides() {
        assert_eq!(
            desired_startup_tuning(Some(OsStr::new("4")), None, Some(OsStr::new("262144"))),
            StartupTuning {
                arena_max: None,
                mmap_threshold: Some(DEFAULT_MMAP_THRESHOLD_BYTES),
                trim_threshold: None,
            }
        );
    }

    #[test]
    fn heap_trim_cooldown_throttles_back_to_back_calls() {
        let start = Instant::now();
        assert!(should_trim_now(None, start));
        assert!(!should_trim_now(
            Some(start),
            start + TRIM_COOLDOWN - Duration::from_millis(1)
        ));
        assert!(should_trim_now(Some(start), start + TRIM_COOLDOWN));
    }
}
