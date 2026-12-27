pub(crate) mod automation;
mod player_bar;
mod queue;
mod queue_list;
mod queue_rows;
mod view;

use queue::{QueueDrag, QueueDragGhost};

pub(crate) use ralgrum_core::{media_source, progressive};
#[cfg(ralgrum_private_backend)]
pub(crate) use ralgrum_core::{media_source::DownloadOutput, retry};
pub(crate) use ralgrum_playback::{
    AudioCache, AudioFormat, CACHED_DOWNLOAD_INVALID, CachedDownload, ContentPreferences,
    DeezerFlowKind, DownloadChoice, DownloadVariant, ExtensionApply, ExtensionObserverKey,
    LIMITS_MB, ListenHistorySignal, Overview, PlaybackContext, PlaybackProgress, PlaybackProvider,
    PlaybackState, PlaybackStatus, PlaybackTrack, PreviousAction, ProgressCallback, ProgressUpdate,
    QueueExtensionTicket, RepeatMode, ResolvedSource, ResolvedTrackInfo, RightSidebar,
    StreamResolver, TrackInfoProbe, VolumeIconLevel, asio_drivers, asio_thread,
    collection_download_availability, deezer_collection_download_choices, deezer_extension,
    describe_track_info, duplicate_retry_delay, engine, fade, listen_history, output_devices,
    resolver, should_extend_at_tail, standby, state,
};

pub(crate) use crate::murglar_backend::MediaCredentials;
pub(crate) use automation::{AutomationDirective, AutomationTransition};
pub(crate) use player_bar::{PlaybackView, PlayerBarMotion, PlayerBarVisual};
pub(crate) use queue::QueuePanel;
pub(crate) use view::{AudioOutputSettings, PlaybackModel};
