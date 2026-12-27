use std::{fmt, future::Future, pin::Pin, sync::Arc, time::Duration};

use reqwest::StatusCode;
use tokio::{fs::File, io::AsyncWrite};
use tokio_util::sync::CancellationToken;

use crate::{
    progressive::{ProgressiveWriter, TimelineSeekSession, startup_bytes},
    retry::{RequestClass, RetryClass, classify_status},
};

pub type BackendFuture<'a, T> = Pin<Box<dyn Future<Output = T> + Send + 'a>>;

#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub enum AudioFormat {
    Flac,
    Mp3,
    Wav,
    Aiff,
    OggVorbis,
    OggOpus,
    Aac,
    M4a,
}

impl AudioFormat {
    /// Map a file extension back to the audio format it stores.
    pub fn from_extension(extension: &str) -> Option<Self> {
        Some(match extension.trim().to_ascii_lowercase().as_str() {
            "flac" => Self::Flac,
            "mp3" => Self::Mp3,
            "wav" => Self::Wav,
            "aiff" | "aif" | "aifc" => Self::Aiff,
            "ogg" => Self::OggVorbis,
            "opus" => Self::OggOpus,
            "aac" => Self::Aac,
            "m4a" | "mp4" => Self::M4a,
            _ => return None,
        })
    }

    pub const fn label(self) -> &'static str {
        match self {
            Self::Flac => "FLAC",
            Self::Mp3 => "MP3",
            Self::Wav => "WAV",
            Self::Aiff => "AIFF/AIFC",
            Self::OggVorbis => "Ogg Vorbis",
            Self::OggOpus => "Ogg Opus",
            Self::Aac => "AAC/ADTS",
            Self::M4a => "M4A/MP4 AAC",
        }
    }

    pub const fn extension(self) -> &'static str {
        match self {
            Self::Flac => "flac",
            Self::Mp3 => "mp3",
            Self::Wav => "wav",
            Self::Aiff => "aiff",
            Self::OggVorbis => "ogg",
            Self::OggOpus => "opus",
            Self::Aac => "aac",
            Self::M4a => "m4a",
        }
    }

    pub const fn mime_type(self) -> &'static str {
        match self {
            Self::Flac => "audio/flac",
            Self::Mp3 => "audio/mpeg",
            Self::Wav => "audio/wav",
            Self::Aiff => "audio/aiff",
            Self::OggVorbis => "audio/ogg",
            Self::OggOpus => "audio/ogg; codecs=opus",
            Self::Aac => "audio/aac",
            Self::M4a => "audio/mp4",
        }
    }

    /// Snap a measured average bitrate to the codec's nominal delivery tier.
    /// Container overhead makes a cached 160 kbps AAC stream measure slightly
    /// higher, so the UI reports the tier the provider actually served.
    pub fn nominal_bitrate(self, bitrate: u32) -> u32 {
        let (tiers, tolerance): (&[u32], u32) = match self {
            Self::Mp3 => (&[64, 128, 320], 4),
            Self::M4a | Self::Aac => (&[64, 96, 128, 160, 192, 256, 320], 8),
            _ => return bitrate,
        };
        tiers
            .iter()
            .copied()
            .find(|tier| bitrate.abs_diff(*tier) <= tolerance)
            .unwrap_or(bitrate)
    }
}

#[derive(Clone, Copy, Debug, Default, PartialEq)]
pub struct ProgressUpdate {
    pub downloaded: u64,
    pub total: Option<u64>,
    pub buffered_fraction: Option<f32>,
    pub completed: bool,
}

impl ProgressUpdate {
    pub const fn bytes(downloaded: u64, total: Option<u64>) -> Self {
        Self {
            downloaded,
            total,
            buffered_fraction: None,
            completed: false,
        }
    }

    pub fn buffered(downloaded: u64, fraction: f32) -> Self {
        Self {
            downloaded,
            total: None,
            buffered_fraction: fraction.is_finite().then_some(fraction.clamp(0.0, 1.0)),
            completed: false,
        }
    }

    pub const fn complete(total: u64) -> Self {
        Self {
            downloaded: total,
            total: Some(total),
            buffered_fraction: Some(1.0),
            completed: true,
        }
    }
}

pub type ProgressCallback = Arc<dyn Fn(ProgressUpdate) + Send + Sync>;

pub trait DownloadOutput: AsyncWrite + Unpin + Send {
    fn set_total_hint(&mut self, total: Option<u64>);

    fn mark_progressive_startup_ready(&mut self) {}

    fn progressive_startup_bytes(&self, _format: AudioFormat, _total: Option<u64>) -> Option<u64> {
        None
    }
}

impl DownloadOutput for File {
    fn set_total_hint(&mut self, _total: Option<u64>) {}
}

#[cfg(any(test, feature = "test-support"))]
impl DownloadOutput for tokio::io::Sink {
    fn set_total_hint(&mut self, _total: Option<u64>) {}
}

impl DownloadOutput for ProgressiveWriter {
    fn set_total_hint(&mut self, total: Option<u64>) {
        self.set_total(total);
    }

    fn mark_progressive_startup_ready(&mut self) {
        self.mark_startup_ready();
    }

    fn progressive_startup_bytes(&self, format: AudioFormat, total: Option<u64>) -> Option<u64> {
        Some(startup_bytes(format, total))
    }
}

#[derive(Debug)]
pub struct PlaybackDownloadError {
    pub message: String,
    pub refresh_source: bool,
}

impl PlaybackDownloadError {
    pub fn media_status(stage: &'static str, status: StatusCode) -> Self {
        let reason = status.canonical_reason().unwrap_or("unknown status");
        Self {
            message: format!(
                "The {stage} media URL was rejected (HTTP {} {reason})",
                status.as_u16()
            ),
            refresh_source: matches!(
                classify_status(status, RequestClass::Media),
                RetryClass::ExpiredMedia
            ),
        }
    }

    pub fn message(message: impl Into<String>) -> Self {
        Self {
            message: message.into(),
            refresh_source: false,
        }
    }
}

impl From<String> for PlaybackDownloadError {
    fn from(message: String) -> Self {
        Self::message(message)
    }
}

impl From<&str> for PlaybackDownloadError {
    fn from(message: &str) -> Self {
        Self::message(message)
    }
}

#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub enum BackendProvider {
    Deezer,
    SoundCloud,
}

#[derive(Clone, Debug)]
pub struct MediaRequest {
    pub provider: BackendProvider,
    pub track_id: String,
    pub title: String,
    pub artist_names: Vec<String>,
    pub album_name: Option<String>,
    pub release_date: Option<String>,
    pub duration_ms: u64,
    pub allow_high_quality: bool,
    pub exact_quality: Option<String>,
    pub include_remote_size: bool,
}

impl MediaRequest {
    pub fn new(
        provider: BackendProvider,
        track_id: impl Into<String>,
        title: impl Into<String>,
        artist_names: Vec<String>,
        album_name: Option<String>,
        release_date: Option<String>,
        duration_ms: u64,
        allow_high_quality: bool,
        exact_quality: Option<String>,
        include_remote_size: bool,
    ) -> Self {
        Self {
            provider,
            track_id: track_id.into(),
            title: title.into(),
            artist_names,
            album_name,
            release_date,
            duration_ms,
            allow_high_quality,
            exact_quality,
            include_remote_size,
        }
    }
}

#[derive(Clone, Debug)]
pub struct BackendFormat {
    pub format: AudioFormat,
    pub format_name: String,
    pub declared_bitrate: Option<u32>,
}

#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub enum BackendProvenance {
    Deezer,
    SoundCloud,
}

/// Distinguishes range fetches for the track the user is listening to from
/// background work like next-track prefetch and library downloads. Playback
/// fetches run unthrottled once the source is resolved; background fetches
/// keep sharing the process-wide request budget.
#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub enum MediaFetchScope {
    Playback,
    Background,
}

#[derive(Clone, Debug, Eq, PartialEq)]
pub struct BackendCacheIdentity(String);

impl BackendCacheIdentity {
    pub fn new(value: impl Into<String>) -> Self {
        Self(value.into())
    }

    pub fn as_str(&self) -> &str {
        &self.0
    }
}

#[derive(Clone, Debug)]
pub struct BackendSourceMetadata {
    pub format: AudioFormat,
    pub format_name: String,
    pub size: u64,
    pub declared_bitrate: Option<u32>,
    pub duration: Option<Duration>,
    pub timeline: bool,
    pub cacheable: bool,
    pub initial_buffered_fraction: Option<f32>,
    pub deezer_track_id: Option<String>,
    pub provenance: BackendProvenance,
    pub cache_identity: BackendCacheIdentity,
}

pub trait BackendSourceOps: Send + Sync {
    fn metadata(&self) -> BackendSourceMetadata;

    fn timeline_seek_session(
        &self,
        cancellation: CancellationToken,
    ) -> Option<Arc<dyn TimelineSeekSession>>;

    fn read_range<'a>(
        &'a self,
        start: u64,
        end: u64,
        scope: MediaFetchScope,
        cancellation: &'a CancellationToken,
    ) -> BackendFuture<'a, Result<Vec<u8>, PlaybackDownloadError>>;

    fn probe_size<'a>(
        &'a self,
        scope: MediaFetchScope,
        cancellation: &'a CancellationToken,
    ) -> BackendFuture<'a, Option<u64>>;

    fn download<'a>(
        &'a self,
        output: &'a mut dyn DownloadOutput,
        scope: MediaFetchScope,
        cancellation: &'a CancellationToken,
        progress: Option<&'a ProgressCallback>,
    ) -> BackendFuture<'a, Result<(), PlaybackDownloadError>>;
}

#[derive(Clone)]
pub struct BackendSource(Arc<dyn BackendSourceOps>);

impl fmt::Debug for BackendSource {
    fn fmt(&self, formatter: &mut fmt::Formatter<'_>) -> fmt::Result {
        formatter
            .debug_struct("BackendSource")
            .field("metadata", &self.metadata())
            .finish()
    }
}

impl BackendSource {
    pub fn from_ops(ops: Arc<dyn BackendSourceOps>) -> Self {
        Self(ops)
    }

    pub fn metadata(&self) -> BackendSourceMetadata {
        self.0.metadata()
    }

    pub fn is_cacheable(&self) -> bool {
        self.metadata().cacheable
    }

    pub fn timeline_seek_session(
        &self,
        cancellation: CancellationToken,
    ) -> Option<Arc<dyn TimelineSeekSession>> {
        self.0.timeline_seek_session(cancellation)
    }

    pub fn read_range<'a>(
        &'a self,
        start: u64,
        end: u64,
        scope: MediaFetchScope,
        cancellation: &'a CancellationToken,
    ) -> BackendFuture<'a, Result<Vec<u8>, PlaybackDownloadError>> {
        self.0.read_range(start, end, scope, cancellation)
    }

    pub fn probe_size<'a>(
        &'a self,
        scope: MediaFetchScope,
        cancellation: &'a CancellationToken,
    ) -> BackendFuture<'a, Option<u64>> {
        self.0.probe_size(scope, cancellation)
    }

    pub fn download<'a>(
        &'a self,
        output: &'a mut dyn DownloadOutput,
        scope: MediaFetchScope,
        cancellation: &'a CancellationToken,
        progress: Option<&'a ProgressCallback>,
    ) -> BackendFuture<'a, Result<(), PlaybackDownloadError>> {
        self.0.download(output, scope, cancellation, progress)
    }
}

#[derive(Debug)]
pub enum MediaResolveOutcome<T> {
    Source(T),
    Unavailable,
    FallbackToDirect(String),
    RefreshSource(String),
    Cancelled,
    Fatal(String),
}
