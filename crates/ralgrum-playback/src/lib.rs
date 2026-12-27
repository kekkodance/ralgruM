pub mod asio_drivers;
pub mod asio_thread;
pub mod audio_tap;
pub mod cache;
pub mod deezer_extension;
pub mod download_variant;
pub mod engine;
pub mod fade;
pub mod listen_history;
pub mod output_devices;
pub mod progress;
pub mod ramped_gain;
pub mod resolve_limiter;
pub mod resolve_source_cache;
pub mod resolver;
pub mod soundcloud_hls;
pub mod standby;
pub mod state;
pub mod track_info;

pub use ralgrum_core::diagnostics;
pub use ralgrum_core::library_models as library;
pub use ralgrum_core::media_backend::MediaCredentials;
pub use ralgrum_core::media_source;
pub use ralgrum_core::paths;
pub use ralgrum_core::progressive;
pub use ralgrum_core::provider_response;
pub use ralgrum_core::retry;
pub use ralgrum_core::search_models as search;
#[cfg(windows)]
pub use ralgrum_core::windows_chrome;

pub(crate) mod app {
    pub(crate) use ralgrum_core::http_client;
}

#[cfg(target_os = "linux")]
pub(crate) mod platform {
    pub(crate) use ralgrum_core::linux_allocator;
}

pub(crate) mod plugins {
    pub(crate) mod minimeters {
        pub(crate) use crate::audio_tap as tap;
    }
}

#[allow(unused_imports)]
pub(crate) mod playback {
    pub(crate) use crate::*;
}

pub use automation_bridge::*;
mod automation_bridge {
    pub use crate::cache::{
        AudioCache, CACHED_DOWNLOAD_INVALID, CachedDownload, LIMITS_MB, Overview,
    };
    pub use crate::deezer_extension::{
        ExtensionObserverKey, duplicate_retry_delay, should_extend_at_tail,
    };
    pub use crate::download_variant::{
        DownloadChoice, DownloadVariant, collection_download_availability,
        deezer_collection_download_choices, selection_order, soundcloud_download_prefers_hls,
    };
    pub use crate::listen_history::ListenHistorySignal;
    pub use crate::media_source::{AudioFormat, DownloadOutput, ProgressCallback, ProgressUpdate};
    pub use crate::progress::PlaybackProgress;
    pub use crate::resolver::{ResolvedSource, StreamResolver};
    pub use crate::state::{
        ContentPreferences, DeezerFlowKind, ExtensionApply, PlaybackContext, PlaybackProvider,
        PlaybackState, PlaybackStatus, PlaybackTrack, PreviousAction, QueueExtensionTicket,
        RepeatMode, RightSidebar, VolumeIconLevel,
    };
    pub use crate::track_info::{ResolvedTrackInfo, TrackInfoProbe, describe_track_info};
}
