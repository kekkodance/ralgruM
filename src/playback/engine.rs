use std::{
    fs::File,
    io::{BufReader, Seek, SeekFrom},
    path::{Path, PathBuf},
    sync::{
        Arc, Mutex,
        atomic::{AtomicBool, Ordering},
        mpsc,
    },
    thread,
    time::Duration,
};

use futures::channel::oneshot;
use ogg::reading::PacketReader;
use opus_decoder::OpusDecoder;
use rodio::cpal::traits::HostTrait;
use rodio::{
    Decoder, DeviceSinkBuilder, MixerDeviceSink, Player, Source, buffer::SamplesBuffer,
    source::SeekError,
};
use tokio_util::sync::CancellationToken;

use crate::diagnostics;

#[cfg(target_os = "linux")]
use super::output_devices::{PULSE_BRIDGE_PCM, move_own_streams_to_sink, sink_for_label};
use super::output_devices::{device_output_name, find_output_device};
use super::progressive::{
    LandedSuffixSource, ProgressiveCompletion, ProgressiveReader, TimelineSeekSession,
    TimelineSuffixState,
};
use super::ramped_gain::RampedGain;
use super::resolver::{AudioFormat, ResolvedAudio, ResolvedProgressiveAudio};
use super::standby::{PreparedSource, ProgressiveSeek, SinkProbe};

pub(crate) type DecodedSource = Box<dyn Source + Send>;

const DEFAULT_STREAM_SAMPLE_RATE: u32 = 48_000;

#[cfg(any(target_os = "linux", test))]
const fn linux_buffer_frames(sample_rate_hz: u32) -> u32 {
    // Keep each ALSA/PipeWire period near 85-93 ms (double-buffered to
    // ~170-186 ms) so non-integer rate ratios against PipeWire's 48 kHz
    // quantum always leave two full quanta of underrun headroom.
    if sample_rate_hz > 96_000 {
        16_384
    } else if sample_rate_hz > 48_000 {
        8_192
    } else {
        4_096
    }
}

fn channel_count(channels: u16) -> rodio::ChannelCount {
    rodio::ChannelCount::new(channels).expect("decoded audio always has at least one channel")
}

fn sample_rate(sample_rate: u32) -> rodio::SampleRate {
    rodio::SampleRate::new(sample_rate).expect("decoded audio always has a non-zero sample rate")
}

#[derive(Default)]
struct DetachableFeedSlot {
    source: Mutex<Option<rodio::queue::SourcesQueueOutput>>,
}

impl DetachableFeedSlot {
    fn has_source(&self) -> bool {
        self.source
            .lock()
            .unwrap_or_else(|poisoned| poisoned.into_inner())
            .is_some()
    }

    fn take_source(&self) -> Option<rodio::queue::SourcesQueueOutput> {
        self.source
            .lock()
            .unwrap_or_else(|poisoned| poisoned.into_inner())
            .take()
    }

    fn store_source(&self, source: rodio::queue::SourcesQueueOutput) {
        *self
            .source
            .lock()
            .unwrap_or_else(|poisoned| poisoned.into_inner()) = Some(source);
    }
}

/// Bridges a `Player`'s queue output into a mixer so an idle paused OS stream
/// can be dropped and reopened later without losing the live decoder position,
/// progressive reader, or armed standby track.
struct DetachableFeed {
    source: Option<rodio::queue::SourcesQueueOutput>,
    slot: Arc<DetachableFeedSlot>,
    sample_in_frame: usize,
}

impl DetachableFeed {
    fn new(source: rodio::queue::SourcesQueueOutput, slot: Arc<DetachableFeedSlot>) -> Self {
        Self {
            source: Some(source),
            slot,
            sample_in_frame: 0,
        }
    }
}

impl Iterator for DetachableFeed {
    type Item = rodio::Sample;

    #[inline]
    fn next(&mut self) -> Option<Self::Item> {
        let source = self.source.as_mut()?;
        let sample = source.next()?;
        let channels = usize::from(source.channels().get());
        self.sample_in_frame = (self.sample_in_frame + 1) % channels;
        Some(sample)
    }
}

impl Source for DetachableFeed {
    #[inline]
    fn current_span_len(&self) -> Option<usize> {
        self.source.as_ref().and_then(Source::current_span_len)
    }

    #[inline]
    fn channels(&self) -> rodio::ChannelCount {
        self.source
            .as_ref()
            .map_or_else(|| channel_count(2), Source::channels)
    }

    #[inline]
    fn sample_rate(&self) -> rodio::SampleRate {
        self.source.as_ref().map_or_else(
            || sample_rate(DEFAULT_STREAM_SAMPLE_RATE),
            Source::sample_rate,
        )
    }

    #[inline]
    fn total_duration(&self) -> Option<Duration> {
        self.source.as_ref().and_then(Source::total_duration)
    }

    #[inline]
    fn try_seek(&mut self, pos: Duration) -> Result<(), SeekError> {
        match self.source.as_mut() {
            Some(source) => source.try_seek(pos),
            None => Err(SeekError::NotSupported {
                underlying_source: std::any::type_name::<Self>(),
            }),
        }
    }
}

impl Drop for DetachableFeed {
    fn drop(&mut self) {
        // Only park the queue back into the slot when the engine still holds a
        // reference to resume it later; a stopped or replaced sink drops cleanly.
        if Arc::strong_count(&self.slot) > 1
            && let Some(mut source) = self.source.take()
        {
            let channels = usize::from(source.channels().get());
            if self.sample_in_frame > 0 && self.sample_in_frame < channels {
                for _ in self.sample_in_frame..channels {
                    if source.next().is_none() {
                        break;
                    }
                }
            }
            self.slot.store_source(source);
        }
    }
}

struct PendingProgressiveReload {
    position: Duration,
    cancellation: Arc<AtomicBool>,
    timeline_cancellation: Option<CancellationToken>,
    suffix_path: Option<PathBuf>,
    suffix_base: Option<Duration>,
    receiver: mpsc::Receiver<Result<(DecodedSource, Option<tempfile::NamedTempFile>), String>>,
}

struct ProgressiveReloadResult {
    source: DecodedSource,
    position: Duration,
    file: Option<tempfile::NamedTempFile>,
    timeline_cancellation: Option<CancellationToken>,
    suffix_base: Option<Duration>,
}

pub(crate) struct SeekCompletion {
    receiver: oneshot::Receiver<()>,
}

impl SeekCompletion {
    pub(crate) async fn wait(self) {
        let _ = self.receiver.await;
    }
}

pub(crate) trait AudioEngine {
    fn load(&mut self, prepared: PreparedSource, volume: f32, playing: bool) -> Option<Duration>;
    fn play(&mut self);
    fn pause(&self);
    fn stop(&mut self);
    fn has_open_stream(&self) -> bool;
    fn release_paused_stream(&mut self) -> bool;
    fn seek(&mut self, position: Duration) -> Result<SeekOutcome, String>;
    fn seek_for_output_restore(&mut self, position: Duration) -> Result<SeekOutcome, String> {
        self.seek(position)
    }
    fn take_seek_completion(&mut self) -> Option<SeekCompletion> {
        None
    }
    fn set_playback_intent(&self, _playing: bool) {}
    fn apply_deferred_seek(&mut self) -> Result<SeekOutcome, String> {
        Ok(SeekOutcome::Deferred)
    }

    /// Live state of the suffix a timeline seek landed on or is fetching,
    /// so the buffering indicator can track what will actually play. None
    /// when no timeline suffix drives playback.
    fn timeline_suffix_state(&self) -> Option<TimelineSuffixState> {
        None
    }
    fn set_transport_gain_target(&self, target: f32);
    fn reset_transport_gain(&self, gain: f32);
    fn transport_gain_settled(&self, target: f32) -> bool;
    fn set_automation_gain_target(&self, target: f32, duration: Duration);
    fn reset_automation_gain(&self, gain: f32);
    fn automation_gain_settled(&self, target: f32) -> bool;
    fn set_volume(&self, volume: f32);
    fn position(&self) -> Duration;
    fn ended(&self) -> bool;
    fn set_output(&mut self, prepared: PreparedOutputSwitch, retire: bool) -> OutputSwitch;
    /// Flags the live stream as having survived a system sleep, so its
    /// teardown is avoided from then on.
    fn mark_stream_slept_through(&mut self);
    fn output_target(&self) -> &AudioOutputTarget;
    fn append_standby(&mut self, prepared: PreparedSource);
    fn skip_to_standby(&mut self);
    fn activate_standby(&mut self);
    fn sink_probe(&self) -> SinkProbe;
    fn sink_empty(&self) -> bool;
    fn owns_probe(&self, probe: &SinkProbe) -> bool;
    /// Stops the engine and releases every ASIO stream it holds, including
    /// the parked ones. Dropping the last stream is what lets the process
    /// unload the ASIO driver so the next open performs the full load that
    /// a fresh app launch does; that is the only way a USB re-enumeration
    /// can be recovered from without a restart.
    fn recycle_for_driver_reload(&mut self);
}

#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub(crate) enum SeekOutcome {
    Applied,
    AppliedStandbyDropped,
    Deferred,
}

/// Output device the engine plays through. Device names are the endpoint
/// names the default host reports, which stay stable on Windows. ASIO
/// driver names come from the registry's ASIO key.
#[derive(Clone, Debug, Eq, PartialEq)]
pub(crate) enum AudioOutputTarget {
    SystemDefault,
    Device(String),
    AsioDriver(String),
}

/// Outcome of switching the engine to another output target.
#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub(crate) enum OutputSwitch {
    /// The front source was re-created at the same position, or nothing
    /// was playing to begin with.
    SourceRestored,
    /// The stream moved, but the front buffer could not be re-created, for
    /// example while its download is still in flight.
    SourceLost,
}

#[derive(Clone)]
pub(crate) struct OutputReloadSpec {
    path: PathBuf,
    format: AudioFormat,
    position: Duration,
}

pub(crate) struct PreparedOutputSwitch {
    stream: MixerDeviceSink,
    source: Option<DecodedSource>,
    position: Duration,
    target: AudioOutputTarget,
}

pub(crate) struct OpenOutputSwitch {
    stream: MixerDeviceSink,
    position: Duration,
    target: AudioOutputTarget,
}

impl OpenOutputSwitch {
    pub(crate) fn new_reused(
        stream: MixerDeviceSink,
        position: Duration,
        target: AudioOutputTarget,
    ) -> Self {
        Self {
            stream,
            position,
            target,
        }
    }

    pub(crate) fn finish(self, source: Option<DecodedSource>) -> PreparedOutputSwitch {
        PreparedOutputSwitch {
            stream: self.stream,
            source,
            position: self.position,
            target: self.target,
        }
    }
}

impl OutputReloadSpec {
    pub(crate) fn position(&self) -> Duration {
        self.position
    }
}

impl PreparedOutputSwitch {
    pub(crate) fn position(&self) -> Duration {
        self.position
    }
}

pub(crate) struct RodioEngine {
    stream: Option<MixerDeviceSink>,
    /// Streams replaced after a system wake. A slept-through ASIO session
    /// can crash inside its own teardown when the driver is wedged, so the
    /// wake path parks the old stream here instead of dropping it.
    retired_streams: Vec<MixerDeviceSink>,
    /// Sinks that fed a parked, slept-through stream. Dropping a sink
    /// signals its mixer to finish, and that final drain runs on the wedged
    /// driver's callback thread, which can crash the process.
    retired_sinks: Vec<Arc<Player>>,
    /// True while the current stream has survived a system sleep. Any
    /// replacement then parks it instead of dropping it, wake-driven or
    /// not, because its teardown can crash inside the wedged driver.
    stream_slept_through: bool,
    sink: Arc<Player>,
    feed_slot: Option<Arc<DetachableFeedSlot>>,
    preferred_stream_rate: rodio::SampleRate,
    retained_files: Vec<tempfile::NamedTempFile>,
    progressive_seek: Option<ProgressiveSeek>,
    standby_progressive_seek: Option<ProgressiveSeek>,
    front_reopen: Option<(PathBuf, AudioFormat)>,
    standby_reopen: Option<(PathBuf, AudioFormat)>,
    position_base: Duration,
    pending_progressive_reload: Option<PendingProgressiveReload>,
    pending_seek_completion: Option<SeekCompletion>,
    pending_position: Option<Duration>,
    active_timeline_cancellation: Option<CancellationToken>,
    /// Timeline position of the landed suffix the sink is playing, when a
    /// timeline seek superseded the front buffer.
    active_suffix: Option<Duration>,
    /// The most recently landed suffix buffer. Seeks inside its span rebuild
    /// a decoder from it locally instead of fetching the range again.
    landed_suffix: Option<LandedSuffixSource>,
    playback_intent: Arc<AtomicBool>,
    transport_gain: Arc<RampedGain>,
    automation_gain: Arc<RampedGain>,
    output_target: AudioOutputTarget,
}

impl Drop for RodioEngine {
    fn drop(&mut self) {
        self.feed_slot = None;
        if !matches!(self.output_target, AudioOutputTarget::AsioDriver(_))
            && let Some(stream) = self.stream.as_mut()
        {
            stream.log_on_drop(false);
        }
        if matches!(self.output_target, AudioOutputTarget::AsioDriver(_)) {
            // A stream that slept through a system sleep is wedged: its
            // driver object is poisoned, and dropping its callbacks can
            // fault inside the driver. Keep parked streams parked; they
            // only die with the process. A healthy stream's COM release
            // must run on the owner thread that created it, or the
            // Apartment-threaded driver DLL wedges for the whole process.
            let mut streams = Vec::new();
            if !self.stream_slept_through {
                if let Some(stream) = self.stream.take() {
                    streams.push(stream);
                }
                streams.append(&mut self.retired_streams);
                crate::playback::asio_thread::drop_asio_streams(streams);
            }
        }
    }
}

/// Set when the ASIO driver asked the host to reset or resynchronize, which
/// happens when a system sleep invalidates its session. The playback poll
/// drains this and triggers the wake recovery path.
pub(crate) static ASIO_DRIVER_RESET: std::sync::atomic::AtomicBool =
    std::sync::atomic::AtomicBool::new(false);

impl RodioEngine {
    pub(crate) fn new(output_target: AudioOutputTarget) -> Result<Self, String> {
        let stream = Self::open_output_stream(&output_target)?;
        #[cfg(windows)]
        Self::register_driver_reset_listener();
        let (stream, sink) = if matches!(output_target, AudioOutputTarget::AsioDriver(_)) {
            let sink = Arc::new(Player::connect_new(stream.mixer()));
            (Some(stream), sink)
        } else {
            // Probe succeeded; drop the idle stream until audio actually loads
            // so the OS audio server does not keep an empty playback node awake.
            let mut stream = stream;
            stream.log_on_drop(false);
            drop(stream);
            let (sink, _queue) = Player::new();
            (None, Arc::new(sink))
        };
        Ok(Self {
            stream,
            retired_streams: Vec::new(),
            retired_sinks: Vec::new(),
            stream_slept_through: false,
            sink,
            feed_slot: None,
            preferred_stream_rate: sample_rate(DEFAULT_STREAM_SAMPLE_RATE),
            retained_files: Vec::new(),
            progressive_seek: None,
            standby_progressive_seek: None,
            front_reopen: None,
            standby_reopen: None,
            position_base: Duration::ZERO,
            pending_progressive_reload: None,
            pending_seek_completion: None,
            pending_position: None,
            active_timeline_cancellation: None,
            active_suffix: None,
            landed_suffix: None,
            playback_intent: Arc::new(AtomicBool::new(false)),
            transport_gain: Arc::new(RampedGain::default()),
            automation_gain: Arc::new(RampedGain::default()),
            output_target,
        })
    }

    fn ensure_stream_ready(&mut self, preferred_rate: rodio::SampleRate) {
        if matches!(self.output_target, AudioOutputTarget::AsioDriver(_)) {
            return;
        }
        #[cfg(target_os = "linux")]
        if let Some(stream) = self.stream.as_ref()
            && stream.config().sample_rate() == preferred_rate
        {
            return;
        }
        #[cfg(not(target_os = "linux"))]
        {
            let _ = preferred_rate;
            if self.stream.is_some() {
                return;
            }
        }
        if let Some(mut old) = self.stream.take() {
            old.log_on_drop(false);
            drop(old);
        }
        #[cfg(target_os = "linux")]
        let open =
            |target: &AudioOutputTarget| Self::open_output_stream_for_rate(target, preferred_rate);
        #[cfg(not(target_os = "linux"))]
        let open = |target: &AudioOutputTarget| Self::open_output_stream(target);
        match open(&self.output_target) {
            Ok(stream) => self.stream = Some(stream),
            Err(error) if matches!(self.output_target, AudioOutputTarget::Device(_)) => {
                diagnostics::event(
                    "WARN",
                    format!(
                        "the selected output could not be reopened, using the system default: {error}"
                    ),
                );
                if let Ok(stream) = open(&AudioOutputTarget::SystemDefault) {
                    self.output_target = AudioOutputTarget::SystemDefault;
                    self.stream = Some(stream);
                }
            }
            Err(error) => {
                diagnostics::event(
                    "WARN",
                    format!("audio output stream could not be reopened: {error}"),
                );
            }
        }
    }

    fn release_idle_stream(&mut self) {
        if self.stream_slept_through
            || matches!(self.output_target, AudioOutputTarget::AsioDriver(_))
        {
            return;
        }
        self.feed_slot = None;
        let (idle_sink, _queue) = Player::new();
        idle_sink.set_volume(self.sink.volume());
        self.sink = Arc::new(idle_sink);
        if let Some(mut stream) = self.stream.take() {
            stream.log_on_drop(false);
            drop(stream);
        }
    }

    fn resume_parked_stream(&mut self) {
        if self.stream.is_some() || matches!(self.output_target, AudioOutputTarget::AsioDriver(_)) {
            return;
        }
        let Some(slot) = self.feed_slot.clone() else {
            return;
        };
        if !slot.has_source() {
            return;
        }
        self.ensure_stream_ready(self.preferred_stream_rate);
        let Some(stream) = self.stream.as_ref() else {
            return;
        };
        if let Some(queue) = slot.take_source() {
            stream.mixer().add(DetachableFeed::new(queue, slot));
        }
    }

    fn connect_new_sink(&mut self, preferred_rate: rodio::SampleRate) -> Arc<Player> {
        self.preferred_stream_rate = preferred_rate;
        self.feed_slot = None;
        self.ensure_stream_ready(preferred_rate);
        if let Some(stream) = self.stream.as_ref() {
            if matches!(self.output_target, AudioOutputTarget::AsioDriver(_)) {
                Arc::new(Player::connect_new(stream.mixer()))
            } else {
                let (sink, queue) = Player::new();
                let slot = Arc::new(DetachableFeedSlot::default());
                stream.mixer().add(DetachableFeed::new(queue, slot.clone()));
                self.feed_slot = Some(slot);
                Arc::new(sink)
            }
        } else {
            let (sink, _queue) = Player::new();
            Arc::new(sink)
        }
    }

    pub(crate) fn supports_standby_sample_rate(&self, rate: rodio::SampleRate) -> bool {
        #[cfg(target_os = "linux")]
        {
            if let Some(stream) = self.stream.as_ref() {
                stream.config().sample_rate() == rate
            } else if self
                .feed_slot
                .as_deref()
                .is_some_and(DetachableFeedSlot::has_source)
            {
                self.preferred_stream_rate == rate
            } else {
                true
            }
        }
        #[cfg(not(target_os = "linux"))]
        {
            let _ = rate;
            true
        }
    }

    pub(crate) fn has_pending_seek(&self) -> bool {
        self.pending_progressive_reload.is_some() || self.pending_position.is_some()
    }

    /// Registers the process-global ASIO driver message listener exactly
    /// once; the driver invokes it from its own thread when it needs a reset
    /// or resync, such as after a system sleep.
    #[cfg(windows)]
    fn register_driver_reset_listener() {
        static REGISTER: std::sync::Once = std::sync::Once::new();
        REGISTER.call_once(|| {
            rodio::cpal::on_driver_message(std::sync::Arc::new(|message| match message {
                rodio::cpal::AsioDriverMessage::ResetRequest
                | rodio::cpal::AsioDriverMessage::ResyncRequest => {
                    ASIO_DRIVER_RESET.store(true, std::sync::atomic::Ordering::SeqCst);
                }
            }));
        });
    }

    fn open_output_stream(target: &AudioOutputTarget) -> Result<MixerDeviceSink, String> {
        #[cfg(target_os = "linux")]
        {
            Self::open_output_stream_for_rate(target, sample_rate(DEFAULT_STREAM_SAMPLE_RATE))
        }
        #[cfg(not(target_os = "linux"))]
        match target {
            AudioOutputTarget::SystemDefault => Self::open_default_output_stream(),
            AudioOutputTarget::Device(name) => Self::open_device_output_stream(name),
            AudioOutputTarget::AsioDriver(name) => Self::open_asio_output_stream(name),
        }
    }

    #[cfg(target_os = "linux")]
    fn open_output_stream_for_rate(
        target: &AudioOutputTarget,
        preferred_rate: rodio::SampleRate,
    ) -> Result<MixerDeviceSink, String> {
        match target {
            AudioOutputTarget::SystemDefault => {
                Self::open_default_output_stream_for_rate(preferred_rate)
            }
            AudioOutputTarget::Device(name) => Self::open_linux_sink_stream(name, preferred_rate),
            AudioOutputTarget::AsioDriver(name) => Self::open_asio_output_stream(name),
        }
    }

    #[cfg(target_os = "linux")]
    fn open_default_output_stream_for_rate(
        preferred_rate: rodio::SampleRate,
    ) -> Result<MixerDeviceSink, String> {
        // Match the track's native sample rate so rodio bypasses its scalar
        // linear resampler and lets PipeWire handle native clock switching or
        // SIMD sinc resampling.
        DeviceSinkBuilder::from_default_device()
            .and_then(|builder| {
                builder
                    .with_sample_rate(preferred_rate)
                    .with_buffer_size(rodio::cpal::BufferSize::Fixed(linux_buffer_frames(
                        preferred_rate.get(),
                    )))
                    .with_error_callback(log_output_stream_error)
                    .open_sink_or_fallback()
            })
            .or_else(|_| DeviceSinkBuilder::open_default_sink())
            .map_err(|_| "No usable audio output device was found".to_string())
    }

    #[cfg(not(target_os = "linux"))]
    fn open_default_output_stream() -> Result<MixerDeviceSink, String> {
        DeviceSinkBuilder::open_default_sink()
            .map_err(|_| "No usable audio output device was found".to_string())
    }

    /// Opens the picker's device entry. Other platforms enumerate CPAL
    /// endpoints; Linux routes through the sound server, since its ALSA card
    /// PCMs are owned by PipeWire and cannot be opened directly.
    #[cfg(not(target_os = "linux"))]
    fn open_device_output_stream(name: &str) -> Result<MixerDeviceSink, String> {
        let device = find_output_device(name)
            .ok_or_else(|| format!("The audio output device \"{name}\" is not available"))?;
        DeviceSinkBuilder::from_device(device)
            .and_then(|builder| {
                builder
                    .with_error_callback(log_output_stream_error)
                    .open_sink_or_fallback()
            })
            .map_err(|_| format!("The audio output device \"{name}\" could not be opened"))
    }

    /// Opens the PulseAudio ALSA bridge, then moves this process's new
    /// stream onto the chosen sink. Routing through pipewire-pulse keeps the
    /// system default sink untouched. The bridge PCM is used because the
    /// session manager owns the hardware PCMs; a direct card open would
    /// either fail or bypass the sink selection.
    #[cfg(target_os = "linux")]
    fn open_linux_sink_stream(
        name: &str,
        preferred_rate: rodio::SampleRate,
    ) -> Result<MixerDeviceSink, String> {
        let sink = sink_for_label(name)
            .ok_or_else(|| format!("The audio output device \"{name}\" is not available"))?;
        let bridge = find_output_device(PULSE_BRIDGE_PCM).ok_or_else(|| {
            "The PulseAudio ALSA bridge is not available for the selected output".to_owned()
        })?;
        let stream = DeviceSinkBuilder::from_device(bridge)
            .and_then(|builder| {
                builder
                    .with_sample_rate(preferred_rate)
                    .with_buffer_size(rodio::cpal::BufferSize::Fixed(linux_buffer_frames(
                        preferred_rate.get(),
                    )))
                    .with_error_callback(log_output_stream_error)
                    .open_sink_or_fallback()
            })
            .map_err(|_| format!("The audio output device \"{name}\" could not be opened"))?;
        if let Err(error) = move_own_streams_to_sink(&sink.name) {
            // Dropping the stream removes the sink input that could not be
            // routed, so the caller's system-default fallback opens cleanly.
            drop(stream);
            return Err(format!(
                "The audio output device \"{name}\" could not be selected: {error}"
            ));
        }
        crate::diagnostics::event(
            "INFO",
            format!(
                "audio output \"{name}\" is routed to sink \"{}\"",
                sink.name
            ),
        );
        Ok(stream)
    }

    /// Opens a stream through the named ASIO driver, logging the driver's
    /// default output config once it is live. The lookup loads and
    /// initializes drivers, and ASIO keeps a single driver loaded per
    /// process, so a different live ASIO stream makes the lookup fail; the
    /// caller then keeps the previous stream.
    fn open_asio_output_stream(name: &str) -> Result<MixerDeviceSink, String> {
        // The open runs on the dedicated ASIO owner thread: the MiniFuse
        // driver is an Apartment-threaded COM server that only loads from a
        // COM-initialized thread and only releases cleanly on the thread
        // that created it. The config is logged from the same request so no
        // other thread ever touches the driver enumeration while a session
        // is live: a concurrent load attempt poisons the process-global
        // driver state and the fresh session never advances.
        crate::playback::asio_thread::open_asio_stream_logged(name)
    }

    /// A complete file can be decoded for a device switch without changing
    /// the ordinary seek path used by a standby track.
    pub(crate) fn output_reload_spec(&self) -> Option<OutputReloadSpec> {
        let (path, format) = match self.progressive_seek.as_ref() {
            Some(seek) if seek.completion.is_complete() => (seek.path.clone(), seek.format),
            Some(_) => return None,
            None => self.front_reopen.clone()?,
        };
        Some(OutputReloadSpec {
            path,
            format,
            position: self.reported_position(),
        })
    }

    fn reload_front_source(spec: &OutputReloadSpec) -> Option<DecodedSource> {
        if spec.format == AudioFormat::OggOpus {
            // rodio cannot decode Ogg Opus, so the hand decoder rebuilds
            // the buffer and discards samples up to the position.
            let mut samples = Self::opus(&spec.path).ok()?;
            discard_decoder_samples(&mut samples, spec.position, None).ok()?;
            return Some(Box::new(samples));
        }
        Self::decoder_at(&spec.path, spec.format, spec.position).ok()
    }

    pub(crate) fn decode_output_reload(reload: Option<OutputReloadSpec>) -> Option<DecodedSource> {
        reload.as_ref().and_then(Self::reload_front_source)
    }

    /// ASIO initialization and teardown stay on the UI thread for drivers
    /// that require the same thread for both operations. The decoder is
    /// prepared separately on a worker while this stream stays on the UI.
    pub(crate) fn open_asio_output_switch(
        target: AudioOutputTarget,
        reload: Option<&OutputReloadSpec>,
    ) -> Result<OpenOutputSwitch, String> {
        let AudioOutputTarget::AsioDriver(name) = &target else {
            return Err("The selected output is not an ASIO driver".into());
        };
        let stream = Self::open_asio_output_stream(name)?;
        Ok(OpenOutputSwitch {
            stream,
            position: reload.map_or(Duration::ZERO, |spec| spec.position),
            target,
        })
    }

    /// Takes the current stream out of the engine for reuse as the target
    /// of a switch. A freshly rebuilt wake engine already owns a live ASIO
    /// session on the selected driver; opening a second one against the
    /// same process-global driver shares its buffers and races the parked
    /// first session's callbacks, leaving both dead at 0:00. Reusing the
    /// live stream keeps exactly one session per driver.
    pub(crate) fn take_stream_for_switch(&mut self) -> Option<MixerDeviceSink> {
        self.stream.take()
    }

    /// Takes the retained playback buffer files out of the engine. The
    /// suspend teardown drops the engine, which would delete the temp files
    /// backing the in-flight track and leave the wake reload a dangling
    /// path. The caller keeps them alive until the wake install adopted
    /// them into the rebuilt engine.
    pub(crate) fn take_retained_files(&mut self) -> Vec<tempfile::NamedTempFile> {
        std::mem::take(&mut self.retained_files)
    }

    /// Takes ownership of playback buffer files rescued across a system
    /// sleep, keeping them alive with the engine that plays from them.
    pub(crate) fn adopt_retained_files(&mut self, files: Vec<tempfile::NamedTempFile>) {
        for file in files {
            self.retain_playback_file(file);
        }
    }

    /// Removes every stream from the engine for the system-suspend teardown,
    /// so their COM release can run on the ASIO owner thread before the OS
    /// freezes all threads. The engine stays usable as a paused shell.
    pub(crate) fn take_asio_streams_for_suspend(&mut self) -> Vec<MixerDeviceSink> {
        let mut streams = std::mem::take(&mut self.retired_streams);
        if let Some(stream) = self.stream.take() {
            streams.push(stream);
        }
        streams
    }

    /// WASAPI stream opening and decoder positioning can block, so callers
    /// prepare both on a background worker.
    pub(crate) fn prepare_output_switch(
        target: AudioOutputTarget,
        reload: Option<OutputReloadSpec>,
    ) -> Result<PreparedOutputSwitch, String> {
        let position = reload.as_ref().map_or(Duration::ZERO, |spec| spec.position);
        let source = Self::decode_output_reload(reload);
        #[cfg(target_os = "linux")]
        let preferred_rate = source.as_ref().map_or_else(
            || sample_rate(DEFAULT_STREAM_SAMPLE_RATE),
            |decoded| decoded.sample_rate(),
        );
        #[cfg(target_os = "linux")]
        let open_stream = |requested: &AudioOutputTarget| {
            Self::open_output_stream_for_rate(requested, preferred_rate)
        };
        #[cfg(not(target_os = "linux"))]
        let open_stream = Self::open_output_stream;
        let (stream, target) = match open_stream(&target) {
            Ok(stream) => (stream, target),
            Err(error) if matches!(target, AudioOutputTarget::Device(_)) => {
                diagnostics::event(
                    "WARN",
                    format!(
                        "the selected output could not be opened, using the system default: {error}"
                    ),
                );
                (
                    open_stream(&AudioOutputTarget::SystemDefault)?,
                    AudioOutputTarget::SystemDefault,
                )
            }
            Err(error) => return Err(error),
        };
        Ok(PreparedOutputSwitch {
            stream,
            source,
            position,
            target,
        })
    }

    /// Move through an unrelated WASAPI endpoint before opening another
    /// ASIO stream. Some interfaces cannot open ASIO while their own WASAPI
    /// endpoint is still active, and two ASIO drivers cannot coexist.
    pub(crate) fn prepare_asio_bridge(
        driver_name: &str,
        current_device: Option<&str>,
        reload: Option<OutputReloadSpec>,
    ) -> Result<PreparedOutputSwitch, String> {
        let host = rodio::cpal::default_host();
        let devices = host
            .output_devices()
            .map_err(|error| format!("An ASIO bridge output could not be listed: {error}"))?;
        for device in devices {
            let Some(name) = device_output_name(&device) else {
                continue;
            };
            if current_device == Some(name.as_str())
                || asio_endpoint_matches_driver(&name, driver_name)
            {
                continue;
            }
            let stream = DeviceSinkBuilder::from_device(device).and_then(|builder| {
                builder
                    .with_error_callback(log_output_stream_error)
                    .open_sink_or_fallback()
            });
            if let Ok(stream) = stream {
                let position = reload.as_ref().map_or(Duration::ZERO, |spec| spec.position);
                let source = reload.as_ref().and_then(Self::reload_front_source);
                return Ok(PreparedOutputSwitch {
                    stream,
                    source,
                    position,
                    target: AudioOutputTarget::Device(name),
                });
            }
        }
        if current_device.is_none() {
            return Self::prepare_output_switch(AudioOutputTarget::SystemDefault, reload);
        }
        Err("No independent audio output is available to release the current device before opening ASIO".into())
    }

    fn wrap_source(&self, source: DecodedSource) -> DecodedSource {
        Box::new(crate::plugins::minimeters::tap::wrap(
            self.automation_gain.wrap(self.transport_gain.wrap(source)),
        ))
    }

    fn decoder(path: &Path, format: AudioFormat) -> Result<Decoder<BufReader<File>>, String> {
        let file = File::open(path)
            .map_err(|error| format!("The playback buffer could not be opened: {error}"))?;
        let byte_len = file
            .metadata()
            .map_err(|error| format!("The playback buffer could not be inspected: {error}"))?
            .len();
        Decoder::builder()
            .with_data(BufReader::with_capacity(64 * 1024, file))
            .with_byte_len(byte_len)
            .with_hint(format.extension())
            .with_mime_type(format.mime_type())
            .build()
            .map_err(|error| format!("Could not decode {} audio: {error}", format.label()))
    }

    fn decoder_at(
        path: &Path,
        format: AudioFormat,
        position: Duration,
    ) -> Result<DecodedSource, String> {
        let mut decoder = Self::decoder(path, format)?;
        if format == AudioFormat::M4a {
            discard_decoder_samples(&mut decoder, position, None)?;
        } else {
            decoder
                .try_seek(position)
                .map_err(|error| format!("This stream could not seek to that position: {error}"))?;
        }
        Ok(Box::new(decoder))
    }

    fn decoder_at_with_cancellation(
        path: &Path,
        format: AudioFormat,
        position: Duration,
        cancellation: &AtomicBool,
    ) -> Result<DecodedSource, String> {
        let mut decoder = Self::decoder(path, format)?;
        if format == AudioFormat::M4a {
            discard_decoder_samples(&mut decoder, position, Some(cancellation))?;
        } else {
            decoder
                .try_seek(position)
                .map_err(|error| format!("This stream could not seek to that position: {error}"))?;
        }
        Ok(Box::new(decoder))
    }

    fn progressive_decoder_at_with_cancellation(
        path: &Path,
        format: AudioFormat,
        position: Duration,
        completion: &ProgressiveCompletion,
        cancellation: &AtomicBool,
    ) -> Result<DecodedSource, String> {
        if cancellation.load(Ordering::Acquire) {
            return Err("Playback request cancelled".into());
        }
        let reader = completion
            .open_reader(path)
            .map_err(|error| format!("The playback buffer could not be opened: {error}"))?;
        let total = reader.total();
        // The local seek's binary search must stay inside the flushed frontier.
        // Telling symphonia the full file size makes its seek probes read past
        // the frontier, where the progressive reader blocks on its wait and
        // races the ongoing front download with fallback range fetches.
        let available = completion.written();
        let mut builder = Decoder::builder()
            .with_data(reader)
            .with_hint(format.extension())
            .with_mime_type(format.mime_type());
        let byte_len = total.map(|total| total.min(available));
        if let Some(byte_len) = byte_len {
            builder = builder.with_byte_len(byte_len);
        }
        let mut decoder = builder
            .build()
            .map_err(|error| format!("Could not decode {} audio: {error}", format.label()))?;
        if cancellation.load(Ordering::Acquire) {
            return Err("Playback request cancelled".into());
        }
        decoder
            .try_seek(position)
            .map_err(|error| format!("This stream could not seek to that position: {error}"))?;
        Ok(Box::new(decoder))
    }

    fn opus(path: &Path) -> Result<SamplesBuffer, String> {
        let file = File::open(path)
            .map_err(|error| format!("The playback buffer could not be opened: {error}"))?;
        let mut packets = PacketReader::new(BufReader::new(file));
        let head = packets
            .read_packet_expected()
            .map_err(|error| format!("Could not decode Ogg Opus audio: {error}"))?;
        if head.data.len() < 19 || &head.data[..8] != b"OpusHead" {
            return Err("Could not decode Ogg Opus audio: invalid OpusHead".into());
        }
        let channels = usize::from(head.data[9]);
        let pre_skip = usize::from(u16::from_le_bytes([head.data[10], head.data[11]]));
        let gain = i16::from_le_bytes([head.data[16], head.data[17]]);
        if gain != 0 {
            return Err("Could not decode Ogg Opus audio: output gain is unsupported".into());
        }
        let tags = packets
            .read_packet_expected()
            .map_err(|error| format!("Could not decode Ogg Opus audio: {error}"))?;
        if !tags.data.starts_with(b"OpusTags") {
            return Err("Could not decode Ogg Opus audio: invalid OpusTags".into());
        }
        let mut decoder = OpusDecoder::new(48_000, channels)
            .map_err(|error| format!("Could not decode Ogg Opus audio: {error}"))?;
        let mut samples = Vec::with_capacity(120 * 48_000 * channels);
        let mut decoded = vec![0.0; OpusDecoder::MAX_FRAME_SIZE_48K * channels];
        let mut decoded_frames = 0;
        while let Some(packet) = packets
            .read_packet()
            .map_err(|error| format!("Could not decode Ogg Opus audio: {error}"))?
        {
            let frames = decoder
                .decode_float(&packet.data, &mut decoded, false)
                .map_err(|error| format!("Could not decode Ogg Opus audio: {error}"))?;
            let start_frames = pre_skip.saturating_sub(decoded_frames).min(frames);
            decoded_frames += frames;
            samples.extend_from_slice(&decoded[start_frames * channels..frames * channels]);
        }
        Ok(SamplesBuffer::new(
            channel_count(channels as u16),
            sample_rate(48_000),
            samples,
        ))
    }

    /// Decodes fully resolved audio into a source that can be appended to a
    /// sink later without further work. The standby path runs this on a
    /// blocking worker while the current track keeps playing.
    pub(crate) fn decode(audio: ResolvedAudio) -> Result<PreparedSource, String> {
        let path = audio.path.clone();
        let format = audio.format;
        if audio.format == AudioFormat::OggOpus {
            let decoded = Self::opus(&audio.path)?;
            let duration = decoded.total_duration().or(audio.duration);
            return Ok(
                PreparedSource::new(decoded, duration, audio.file).with_output_reopen(path, format)
            );
        }
        let decoded = Self::decoder(&audio.path, audio.format)?;
        let duration = decoded.total_duration().or(audio.duration);
        // A resolved M4A buffer is a fragmented MP4 concatenation whose
        // decoder reports a zero duration, so a sink seek clamps the target
        // to zero and silently restarts the track. The download already
        // finished before the source was prepared, so arming it with a
        // completed-buffer reload keeps seeks on an auto-advanced track on
        // the same discard path a finished progressive download uses.
        if audio.format == AudioFormat::M4a {
            return Ok(PreparedSource::new(decoded, duration, audio.file)
                .with_output_reopen(path.clone(), format)
                .with_progressive_seek(ProgressiveSeek {
                    path,
                    format: audio.format,
                    completion: ProgressiveCompletion::for_completed_buffer(audio.format),
                    timeline_seek_session: None,
                }));
        }
        Ok(PreparedSource::new(decoded, duration, audio.file).with_output_reopen(path, format))
    }

    pub(crate) fn decode_progressive(
        audio: ResolvedProgressiveAudio,
    ) -> Result<PreparedSource, String> {
        if audio.format == AudioFormat::OggOpus {
            let decoded = ProgressiveOpus::new(audio.reader, audio.duration)?;
            let duration = decoded.total_duration().or(audio.duration);
            return Ok(PreparedSource::new(decoded, duration, audio.file));
        }
        let path = audio.file.path().to_owned();
        let completion = audio.reader.completion();
        let mut builder = Decoder::builder()
            .with_data(audio.reader)
            .with_hint(audio.format.extension())
            .with_mime_type(audio.format.mime_type());
        if let Some(total) = audio.total {
            builder = builder.with_byte_len(total);
        }
        let decoded = builder
            .build()
            .map_err(|error| format!("Could not decode {} audio: {error}", audio.format.label()))?;
        let duration = decoded.total_duration().or(audio.duration);
        // Every source reaching this point decodes through the shared
        // progressive reader, which blocks at the downloaded frontier. A
        // sink seek parses the stream through that reader, so any target
        // past the frontier would stall the audio thread and freeze the
        // interface until the download catches up. Route every live source
        // through the deferred reload instead: seeks issued while the
        // buffer is still downloading are queued, and once the file is
        // complete a fresh decoder is positioned at the requested spot.
        // Fragmented MP4 keeps its sample count in movie fragments instead
        // of the movie header, so the decoder reports a zero total
        // duration; the reload positions such files by discarding samples
        // because rodio clamps byte seeks to that zero duration, which
        // silently restarts the track.
        let progressive_seek = ProgressiveSeek {
            path,
            format: audio.format,
            completion,
            timeline_seek_session: audio.timeline_seek_session,
        };
        Ok(PreparedSource::new(decoded, duration, audio.file)
            .with_progressive_seek(progressive_seek))
    }

    fn install_progressive_source(
        &mut self,
        source: DecodedSource,
        position: Duration,
        file: Option<tempfile::NamedTempFile>,
        resume_after: Option<bool>,
        timeline_cancellation: Option<CancellationToken>,
    ) -> bool {
        let timeline_reload = timeline_cancellation.is_some();
        replace_active_timeline_cancellation(
            &mut self.active_timeline_cancellation,
            timeline_cancellation,
        );
        // A timeline reload replaces the front buffer with a suffix; any
        // other install goes back to playing a whole-file decoder.
        self.active_suffix = timeline_reload.then_some(position);
        let standby_dropped = self.sink.len() > 1;
        if standby_dropped {
            discard_progressive_seek(&mut self.standby_progressive_seek);
            self.standby_reopen = None;
        }
        let should_pause = should_pause_after_seek(resume_after, self.sink.is_paused());
        let volume = self.sink.volume();
        self.sink.stop();
        if self.stream_slept_through {
            self.retired_sinks.push(self.sink.clone());
        }
        let sink = self.connect_new_sink(source.sample_rate());
        sink.set_volume(volume);
        sink.append(self.wrap_source(source));
        if should_pause {
            sink.pause();
        } else {
            sink.play();
        }
        self.sink = sink;
        self.position_base = position;
        self.pending_position = None;
        if let Some(file) = file {
            self.retain_playback_file(file);
        }
        standby_dropped
    }

    /// Buffer paths the live seek state still opens by name. Completed
    /// buffer seeks and M4A reloads reopen these paths to build a fresh
    /// decoder, so dropping the owning temp file would make every later
    /// seek fail with an unopenable playback buffer.
    fn live_seek_paths(&self) -> [Option<&Path>; 5] {
        [
            self.progressive_seek
                .as_ref()
                .map(|seek| seek.path.as_path()),
            self.standby_progressive_seek
                .as_ref()
                .map(|seek| seek.path.as_path()),
            self.front_reopen.as_ref().map(|(path, _)| path.as_path()),
            self.standby_reopen.as_ref().map(|(path, _)| path.as_path()),
            self.landed_suffix
                .as_ref()
                .map(|suffix| suffix.path.as_path()),
        ]
    }

    fn retain_playback_file(&mut self, file: tempfile::NamedTempFile) {
        self.retained_files.push(file);
        while self.retained_files.len() > 2 {
            let live = self.live_seek_paths();
            let Some(index) = self
                .retained_files
                .iter()
                .take(self.retained_files.len() - 1)
                .position(|file| live.iter().flatten().all(|path| file.path() != *path))
            else {
                break;
            };
            self.retained_files.remove(index);
        }
    }

    fn cancel_pending_progressive_reload(&mut self) {
        cancel_active_timeline_cancellation(&mut self.active_timeline_cancellation);
        self.pending_seek_completion.take();
        if let Some(pending) = self.pending_progressive_reload.take() {
            pending.cancellation.store(true, Ordering::Release);
            if let Some(cancellation) = pending.timeline_cancellation {
                cancellation.cancel();
            }
            if self.playback_intent.load(Ordering::Acquire) {
                self.sink.play();
            }
        }
        self.pending_position = None;
    }

    fn schedule_progressive_reload(&mut self, position: Duration) -> Result<(), String> {
        let (mut path, format, completion, timeline_seek_session, complete) = {
            let progressive_seek = self
                .progressive_seek
                .as_ref()
                .ok_or_else(|| "The progressive source is unavailable".to_string())?;
            (
                progressive_seek.path.clone(),
                progressive_seek.format,
                progressive_seek.completion.clone(),
                progressive_seek.timeline_seek_session.clone(),
                progressive_seek.completion.is_complete(),
            )
        };
        // Only reuse a suffix whose owning file has reached the engine. A
        // pending timeline worker still owns its temp file and cancelling
        // that worker could delete the path before the local decoder opens.
        let landed = timeline_seek_session
            .as_ref()
            .and_then(|session| session.landed_suffix(position))
            .filter(|suffix| {
                !complete
                    && suffix.completion.is_usable()
                    && self
                        .retained_files
                        .iter()
                        .any(|file| file.path() == suffix.path)
            });
        let retained_timeline = landed.as_ref().and_then(|suffix| {
            take_reused_suffix_cancellation(
                &suffix.path,
                self.landed_suffix.as_ref(),
                &mut self.active_timeline_cancellation,
                self.pending_progressive_reload.as_mut(),
            )
        });
        self.cancel_pending_progressive_reload();
        let mut completion = completion;
        let mut seek_target = position;
        let suffix_base = landed.as_ref().map(|suffix| suffix.base);
        let suffix_path = if let Some(landed) = landed {
            // The suffix buffer keeps its own completion and byte frontier.
            // An MP3 suffix is a raw frame stream whose decoder timeline
            // restarts at zero, so its target is relative to the suffix
            // base; FLAC frames keep their original numbers, so the
            // rebased seek table already lands the absolute target.
            completion = landed.completion.clone();
            if format == AudioFormat::Mp3 {
                seek_target = position.saturating_sub(landed.base);
            }
            path = landed.path.clone();
            self.landed_suffix = Some(landed);
            true
        } else {
            self.landed_suffix = None;
            false
        };
        if !suffix_path
            && !timeline_seek_session
                .as_ref()
                .is_some_and(|session| session.can_seek_from_front(position))
            && !complete
            && let Some(timeline_seek_session) = timeline_seek_session
        {
            return self.schedule_timeline_reload(timeline_seek_session, position);
        }
        let cancellation = Arc::new(AtomicBool::new(false));
        let worker_cancellation = cancellation.clone();
        let suffix_source_path = suffix_path.then_some(path.clone());
        let (sender, receiver) = mpsc::sync_channel(1);
        let (completion_sender, completion_receiver) = oneshot::channel();
        self.sink.pause();
        let spawn_result = thread::Builder::new()
            .name("ralgrum-progressive-seek".into())
            .spawn(move || {
                let result = if complete {
                    Self::decoder_at_with_cancellation(
                        &path,
                        format,
                        position,
                        &worker_cancellation,
                    )
                } else {
                    Self::progressive_decoder_at_with_cancellation(
                        &path,
                        format,
                        seek_target,
                        &completion,
                        &worker_cancellation,
                    )
                };
                let _ = sender.send(result.map(|source| (source, None)));
                let _ = completion_sender.send(());
            });
        if spawn_result.is_err() {
            if let Some(cancellation) = retained_timeline {
                cancellation.cancel();
            }
            if self.playback_intent.load(Ordering::Acquire) {
                self.sink.play();
            }
            return Err("The playback seek worker could not be started".to_string());
        }
        self.pending_position = Some(position);
        self.pending_seek_completion = Some(SeekCompletion {
            receiver: completion_receiver,
        });
        self.pending_progressive_reload = Some(PendingProgressiveReload {
            position,
            cancellation,
            timeline_cancellation: retained_timeline,
            suffix_path: suffix_source_path,
            suffix_base,
            receiver,
        });
        Ok(())
    }

    fn schedule_timeline_reload(
        &mut self,
        session: Arc<dyn TimelineSeekSession>,
        position: Duration,
    ) -> Result<(), String> {
        self.cancel_pending_progressive_reload();
        let request = session.request(position)?;
        let timeline_cancellation = request.cancellation.clone();
        let format = request.format;
        let intra_segment = request.intra_segment_offset;
        let startup = request.startup;
        let cancellation = Arc::new(AtomicBool::new(false));
        let worker_cancellation = cancellation.clone();
        let (sender, receiver) = mpsc::sync_channel(1);
        let (completion_sender, completion_receiver) = oneshot::channel();
        self.sink.pause();
        let spawn_result = thread::Builder::new()
            .name("ralgrum-timeline-seek".into())
            .spawn(move || {
                let result: Result<(DecodedSource, Option<tempfile::NamedTempFile>), String> =
                    (|| {
                        let startup = startup.recv().map_err(|_| {
                            "The timeline seek worker stopped unexpectedly".to_string()
                        })??;
                        // A session that lands its fragment before the
                        // target reports the exact discard once the
                        // fetch completes; otherwise the request already
                        // carried the intra-segment offset.
                        let intra_segment = startup.intra_segment_offset.unwrap_or(intra_segment);
                        let mut decoder = Decoder::builder()
                            .with_data(startup.reader)
                            .with_hint(format.extension())
                            .with_mime_type(format.mime_type())
                            .build()
                            .map_err(|error| {
                                format!("Could not decode {} audio: {error}", format.label())
                            })?;
                        discard_decoder_samples(
                            &mut decoder,
                            intra_segment,
                            Some(&worker_cancellation),
                        )?;
                        Ok((Box::new(decoder) as DecodedSource, Some(startup.file)))
                    })();
                let _ = sender.send(result);
                let _ = completion_sender.send(());
            });
        if spawn_result.is_err() {
            timeline_cancellation.cancel();
            if self.playback_intent.load(Ordering::Acquire) {
                self.sink.play();
            }
            return Err("The timeline seek worker could not be started".to_string());
        }
        self.pending_position = Some(position);
        self.pending_seek_completion = Some(SeekCompletion {
            receiver: completion_receiver,
        });
        self.pending_progressive_reload = Some(PendingProgressiveReload {
            position,
            cancellation,
            timeline_cancellation: Some(timeline_cancellation),
            suffix_path: None,
            suffix_base: None,
            receiver,
        });
        Ok(())
    }

    fn take_progressive_reload_result(
        &mut self,
    ) -> Result<Option<ProgressiveReloadResult>, String> {
        let result = match self.pending_progressive_reload.as_ref() {
            Some(pending) => pending.receiver.try_recv(),
            None => return Ok(None),
        };
        match result {
            Ok(Ok(source)) => {
                let pending = self
                    .pending_progressive_reload
                    .take()
                    .expect("pending progressive reload disappeared");
                self.pending_position = None;
                self.pending_seek_completion.take();
                // Keep the landed suffix for local rebuilds as its writer
                // continues to extend the flushed range.
                if pending.suffix_path.is_none()
                    && pending.timeline_cancellation.is_some()
                    && let Some(session) = self
                        .progressive_seek
                        .as_ref()
                        .and_then(|seek| seek.timeline_seek_session.clone())
                {
                    self.landed_suffix = session.landed_suffix(pending.position);
                }
                Ok(Some(ProgressiveReloadResult {
                    source: source.0,
                    position: pending.position,
                    file: source.1,
                    timeline_cancellation: pending.timeline_cancellation,
                    suffix_base: pending.suffix_base,
                }))
            }
            Ok(Err(error)) => {
                self.pending_seek_completion.take();
                if let Some(pending) = self.pending_progressive_reload.take() {
                    if let Some(cancellation) = pending.timeline_cancellation {
                        cancellation.cancel();
                    }
                    if self.playback_intent.load(Ordering::Acquire) {
                        self.sink.play();
                    }
                }
                self.pending_position = None;
                // The failed fetch superseded any landed suffix, so the
                // indicator can no longer trust the session's counters.
                self.active_suffix = None;
                self.landed_suffix = None;
                Err(error)
            }
            Err(mpsc::TryRecvError::Empty) => Ok(None),
            Err(mpsc::TryRecvError::Disconnected) => {
                self.pending_seek_completion.take();
                if let Some(pending) = self.pending_progressive_reload.take() {
                    if let Some(cancellation) = pending.timeline_cancellation {
                        cancellation.cancel();
                    }
                    if self.playback_intent.load(Ordering::Acquire) {
                        self.sink.play();
                    }
                }
                self.pending_position = None;
                self.active_suffix = None;
                self.landed_suffix = None;
                Err("The playback seek worker stopped unexpectedly".into())
            }
        }
    }

    fn reported_position(&self) -> Duration {
        reported_position_with_pending(
            self.pending_position,
            self.position_base,
            self.sink.get_pos(),
        )
    }
}

pub(crate) fn asio_endpoint_matches_driver(device: &str, driver: &str) -> bool {
    let device = device.to_ascii_lowercase();
    driver
        .to_ascii_lowercase()
        .split(|character: char| !character.is_ascii_alphanumeric())
        .any(|word| {
            word.len() >= 5
                && !matches!(word, "driver" | "audio" | "sound" | "device")
                && device.contains(word)
        })
}

pub(crate) fn log_output_stream_error(error: rodio::cpal::StreamError) {
    diagnostics::event("WARN", format!("audio output stream error: {error}"));
}

fn cancel_active_timeline_cancellation(active: &mut Option<CancellationToken>) {
    if let Some(cancellation) = active.take() {
        cancellation.cancel();
    }
}

fn replace_active_timeline_cancellation(
    active: &mut Option<CancellationToken>,
    replacement: Option<CancellationToken>,
) {
    cancel_active_timeline_cancellation(active);
    *active = replacement;
}

fn take_reused_suffix_cancellation(
    path: &Path,
    landed: Option<&LandedSuffixSource>,
    active: &mut Option<CancellationToken>,
    pending: Option<&mut PendingProgressiveReload>,
) -> Option<CancellationToken> {
    if let Some(pending) = pending
        && pending.suffix_path.as_deref() == Some(path)
    {
        return pending.timeline_cancellation.take();
    }
    if landed.is_some_and(|suffix| suffix.path == path) {
        return active.take();
    }
    None
}

fn reported_position(base: Duration, sink_position: Duration) -> Duration {
    base.saturating_add(sink_position)
}

fn reported_position_with_pending(
    pending: Option<Duration>,
    base: Duration,
    sink_position: Duration,
) -> Duration {
    pending.unwrap_or_else(|| reported_position(base, sink_position))
}

fn should_pause_after_seek(resume_after: Option<bool>, current_paused: bool) -> bool {
    resume_after.map_or(current_paused, |resume| !resume)
}

fn discard_decoder_samples<D>(
    decoder: &mut D,
    position: Duration,
    cancellation: Option<&AtomicBool>,
) -> Result<(), String>
where
    D: Source<Item = f32>,
{
    let target_samples = position
        .as_nanos()
        .saturating_mul(u128::from(decoder.sample_rate().get()))
        .saturating_mul(u128::from(decoder.channels().get()))
        / 1_000_000_000;
    let target_samples = u64::try_from(target_samples).unwrap_or(u64::MAX);
    for index in 0..target_samples {
        if index % 4096 == 0 && cancellation.is_some_and(|flag| flag.load(Ordering::Acquire)) {
            return Err("Playback request cancelled".into());
        }
        if decoder.next().is_none() {
            break;
        }
    }
    Ok(())
}

fn discard_progressive_seek(progressive_seek: &mut Option<ProgressiveSeek>) {
    if let Some(progressive_seek) = progressive_seek.take() {
        progressive_seek.completion.clear_pending_seek();
    }
}

struct ProgressiveOpus {
    packets: Option<PacketReader<ProgressiveReader>>,
    decoder: OpusDecoder,
    channels: rodio::ChannelCount,
    pre_skip: usize,
    decoded_frames: usize,
    samples: Vec<f32>,
    cursor: usize,
    duration: Option<Duration>,
}

impl ProgressiveOpus {
    fn new(reader: ProgressiveReader, duration: Option<Duration>) -> Result<Self, String> {
        let (packets, channels, pre_skip) = Self::packet_reader(reader)?;
        let channels = channel_count(channels);
        let decoder = OpusDecoder::new(48_000, usize::from(channels.get()))
            .map_err(|error| format!("Could not decode Ogg Opus audio: {error}"))?;
        Ok(Self {
            packets: Some(packets),
            decoder,
            channels,
            pre_skip,
            decoded_frames: 0,
            samples: Vec::new(),
            cursor: 0,
            duration,
        })
    }

    fn packet_reader(
        reader: ProgressiveReader,
    ) -> Result<(PacketReader<ProgressiveReader>, u16, usize), String> {
        let mut packets = PacketReader::new(reader);
        let head = packets
            .read_packet_expected()
            .map_err(|error| format!("Could not decode Ogg Opus audio: {error}"))?;
        if head.data.len() < 19 || &head.data[..8] != b"OpusHead" {
            return Err("Could not decode Ogg Opus audio: invalid OpusHead".into());
        }
        let channels = u16::from(head.data[9]);
        let pre_skip = usize::from(u16::from_le_bytes([head.data[10], head.data[11]]));
        let gain = i16::from_le_bytes([head.data[16], head.data[17]]);
        if gain != 0 {
            return Err("Could not decode Ogg Opus audio: output gain is unsupported".into());
        }
        let tags = packets
            .read_packet_expected()
            .map_err(|error| format!("Could not decode Ogg Opus audio: {error}"))?;
        if !tags.data.starts_with(b"OpusTags") {
            return Err("Could not decode Ogg Opus audio: invalid OpusTags".into());
        }
        Ok((packets, channels, pre_skip))
    }
}

impl Iterator for ProgressiveOpus {
    type Item = f32;

    fn next(&mut self) -> Option<Self::Item> {
        loop {
            if self.cursor < self.samples.len() {
                let sample = self.samples[self.cursor];
                self.cursor += 1;
                return Some(sample);
            }
            self.samples.clear();
            self.cursor = 0;
            let packet = self.packets.as_mut()?.read_packet().ok()??;
            let mut decoded =
                vec![0.0; OpusDecoder::MAX_FRAME_SIZE_48K * usize::from(self.channels.get())];
            let frames = self
                .decoder
                .decode_float(&packet.data, &mut decoded, false)
                .ok()?;
            let start_frames = self
                .pre_skip
                .saturating_sub(self.decoded_frames)
                .min(frames);
            self.decoded_frames += frames;
            self.samples.extend_from_slice(
                &decoded[start_frames * usize::from(self.channels.get())
                    ..frames * usize::from(self.channels.get())],
            );
        }
    }
}

impl Source for ProgressiveOpus {
    fn current_span_len(&self) -> Option<usize> {
        let remaining = self.samples.len().saturating_sub(self.cursor);
        (remaining > 0).then_some(remaining)
    }

    fn channels(&self) -> rodio::ChannelCount {
        self.channels
    }

    fn sample_rate(&self) -> rodio::SampleRate {
        sample_rate(48_000)
    }

    fn total_duration(&self) -> Option<Duration> {
        self.duration
    }

    fn try_seek(&mut self, position: Duration) -> Result<(), SeekError> {
        let target = self
            .duration
            .map_or(position, |duration| position.min(duration));
        let packets = self.packets.take().ok_or_else(|| {
            SeekError::Other(Arc::new(std::io::Error::other(
                "The Ogg Opus stream is unavailable",
            )))
        })?;
        let mut reader = packets.into_inner();
        reader
            .seek(SeekFrom::Start(0))
            .map_err(|error| SeekError::Other(Arc::new(error)))?;
        let (packets, channels, pre_skip) = Self::packet_reader(reader)
            .map_err(|error| SeekError::Other(Arc::new(std::io::Error::other(error))))?;
        let channels = channel_count(channels);
        self.packets = Some(packets);
        self.channels = channels;
        self.pre_skip = pre_skip;
        self.decoded_frames = 0;
        self.samples.clear();
        self.cursor = 0;
        self.decoder = OpusDecoder::new(48_000, usize::from(channels.get())).map_err(|error| {
            SeekError::Other(Arc::new(std::io::Error::other(error.to_string())))
        })?;
        let samples = (target.as_secs_f64() * 48_000.0).floor() as u64 * u64::from(channels.get());
        for _ in 0..samples {
            if self.next().is_none() {
                break;
            }
        }
        Ok(())
    }
}

impl AudioEngine for RodioEngine {
    fn load(&mut self, prepared: PreparedSource, volume: f32, playing: bool) -> Option<Duration> {
        crate::plugins::minimeters::tap::set_paused(false);
        crate::plugins::minimeters::tap::clear();
        self.set_playback_intent(false);
        self.cancel_pending_progressive_reload();
        self.active_suffix = None;
        self.landed_suffix = None;
        discard_progressive_seek(&mut self.progressive_seek);
        discard_progressive_seek(&mut self.standby_progressive_seek);
        self.sink.stop();
        if self.stream_slept_through {
            // Same crash concern as an output switch: dropping the old sink
            // drains it on the slept-through driver's callback thread.
            self.retired_sinks.push(self.sink.clone());
        }
        let source_rate = prepared.sample_rate();
        self.sink = self.connect_new_sink(source_rate);
        self.sink.set_volume(volume);
        self.transport_gain.reset(1.0);
        crate::plugins::minimeters::tap::set_volume(volume);
        self.position_base = Duration::ZERO;
        let duration = prepared.duration();
        self.front_reopen = prepared.output_reopen();
        self.standby_reopen = None;
        let (source, file, progressive_seek) = prepared.into_parts();
        self.sink.append(self.wrap_source(source));
        self.set_playback_intent(playing);
        if playing {
            crate::plugins::minimeters::tap::set_paused(false);
            self.sink.play();
        } else {
            self.sink.pause();
            crate::plugins::minimeters::tap::clear();
            crate::plugins::minimeters::tap::set_paused(true);
        }
        self.progressive_seek = progressive_seek;
        self.retain_playback_file(file);
        duration
    }

    fn play(&mut self) {
        self.set_playback_intent(true);
        crate::plugins::minimeters::tap::set_paused(false);
        self.resume_parked_stream();
        self.sink.play();
    }
    fn pause(&self) {
        self.set_playback_intent(false);
        self.sink.pause();
        crate::plugins::minimeters::tap::clear();
        crate::plugins::minimeters::tap::set_paused(true);
    }
    fn stop(&mut self) {
        self.set_playback_intent(false);
        crate::plugins::minimeters::tap::set_paused(false);
        self.cancel_pending_progressive_reload();
        self.active_suffix = None;
        self.landed_suffix = None;
        discard_progressive_seek(&mut self.progressive_seek);
        discard_progressive_seek(&mut self.standby_progressive_seek);
        self.front_reopen = None;
        self.standby_reopen = None;
        self.feed_slot = None;
        self.sink.stop();
        self.release_idle_stream();
        crate::plugins::minimeters::tap::clear();
    }
    fn has_open_stream(&self) -> bool {
        self.stream.is_some()
    }
    fn release_paused_stream(&mut self) -> bool {
        if self.stream.is_none()
            || self.stream_slept_through
            || matches!(self.output_target, AudioOutputTarget::AsioDriver(_))
            || !self.sink.is_paused()
            || self.has_pending_seek()
        {
            return false;
        }
        if self.sink.empty() {
            self.release_idle_stream();
            return true;
        }
        let Some(slot) = self.feed_slot.as_ref() else {
            return false;
        };
        if let Some(mut stream) = self.stream.take() {
            stream.log_on_drop(false);
            drop(stream);
        }
        slot.has_source()
    }
    fn seek(&mut self, position: Duration) -> Result<SeekOutcome, String> {
        crate::plugins::minimeters::tap::clear();
        if let Some(progressive_seek) = self.progressive_seek.as_ref() {
            if !progressive_seek.completion.is_complete() {
                // While the buffer is still downloading, a timeline session
                // can land inside its existing prefix or fetch a suffix at
                // the target. Sources without one queue the target until the
                // download completes.
                if progressive_seek.timeline_seek_session.is_some() {
                    self.schedule_progressive_reload(position)?;
                    return Ok(SeekOutcome::Deferred);
                }
                progressive_seek.completion.request_seek(position);
                self.pending_position = Some(position);
                return Ok(SeekOutcome::Deferred);
            }
            // The buffer is complete, so a fresh decoder can be positioned
            // locally instead of fetching anything over the network again.
            progressive_seek.completion.clear_pending_seek();
            if progressive_seek.format == AudioFormat::M4a {
                self.schedule_progressive_reload(position)?;
                return Ok(SeekOutcome::Deferred);
            }
            let decoder =
                Self::decoder_at(&progressive_seek.path, progressive_seek.format, position)?;
            let standby_dropped =
                self.install_progressive_source(decoder, position, None, None, None);
            return Ok(if standby_dropped {
                SeekOutcome::AppliedStandbyDropped
            } else {
                SeekOutcome::Applied
            });
        }
        self.resume_parked_stream();
        if self.stream.is_none() {
            return Err("The audio output is unavailable".into());
        }
        self.sink
            .try_seek(position)
            .map_err(|_| "This stream could not seek to that position".into())
            .map(|_| {
                self.position_base = Duration::ZERO;
                SeekOutcome::Applied
            })
    }
    fn seek_for_output_restore(&mut self, position: Duration) -> Result<SeekOutcome, String> {
        if self
            .progressive_seek
            .as_ref()
            .is_some_and(|seek| seek.completion.is_complete())
        {
            self.schedule_progressive_reload(position)?;
            Ok(SeekOutcome::Deferred)
        } else {
            self.seek(position)
        }
    }
    fn take_seek_completion(&mut self) -> Option<SeekCompletion> {
        self.pending_seek_completion.take()
    }
    fn timeline_suffix_state(&self) -> Option<TimelineSuffixState> {
        let session = self
            .progressive_seek
            .as_ref()?
            .timeline_seek_session
            .as_ref()?;
        let mut state = session.suffix_state()?;
        if let Some(pending) = self.pending_progressive_reload.as_ref() {
            pending.timeline_cancellation.as_ref()?;
            state.pending = true;
            state.base = pending.suffix_base.unwrap_or(pending.position);
        } else {
            // Only report a landed suffix; without one the session's
            // counters describe a fetch the engine no longer plays.
            state.base = self.active_suffix?;
        }
        Some(state)
    }
    fn set_playback_intent(&self, playing: bool) {
        self.playback_intent.store(playing, Ordering::Release);
    }
    fn apply_deferred_seek(&mut self) -> Result<SeekOutcome, String> {
        if let Some(result) = self.take_progressive_reload_result()? {
            let resume_after = self.playback_intent.load(Ordering::Acquire);
            let standby_dropped = self.install_progressive_source(
                result.source,
                result.position,
                result.file,
                Some(resume_after),
                result.timeline_cancellation,
            );
            if let Some(base) = result.suffix_base {
                self.active_suffix = Some(base);
            }
            return Ok(if standby_dropped {
                SeekOutcome::AppliedStandbyDropped
            } else {
                SeekOutcome::Applied
            });
        }
        let Some(progressive_seek) = self.progressive_seek.as_ref() else {
            return Ok(SeekOutcome::Deferred);
        };
        if progressive_seek.timeline_seek_session.is_some() {
            return Ok(SeekOutcome::Deferred);
        }
        if !progressive_seek.completion.is_complete() {
            return Ok(SeekOutcome::Deferred);
        }
        let Some(position) = progressive_seek.completion.take_pending_seek() else {
            return Ok(SeekOutcome::Deferred);
        };
        if progressive_seek.format == AudioFormat::M4a {
            self.schedule_progressive_reload(position)?;
            return Ok(SeekOutcome::Deferred);
        }
        let decoder = Self::decoder_at(&progressive_seek.path, progressive_seek.format, position)?;
        let standby_dropped = self.install_progressive_source(decoder, position, None, None, None);
        Ok(if standby_dropped {
            SeekOutcome::AppliedStandbyDropped
        } else {
            SeekOutcome::Applied
        })
    }
    fn set_transport_gain_target(&self, target: f32) {
        self.transport_gain.set_target(target);
    }
    fn reset_transport_gain(&self, gain: f32) {
        self.transport_gain.reset(gain);
    }
    fn transport_gain_settled(&self, target: f32) -> bool {
        self.transport_gain.is_at_target(target)
    }
    fn set_automation_gain_target(&self, target: f32, duration: Duration) {
        self.automation_gain
            .set_target_with_duration(target, duration);
    }
    fn reset_automation_gain(&self, gain: f32) {
        self.automation_gain.reset(gain);
    }
    fn automation_gain_settled(&self, target: f32) -> bool {
        self.automation_gain.is_at_target(target)
    }
    /// Commits a stream and decoder prepared off the UI thread. The caller
    /// holds the old sink paused while preparing, so its captured position
    /// remains exact and this handoff performs no blocking driver or decode
    /// work on the UI thread.
    fn set_output(&mut self, prepared: PreparedOutputSwitch, retire: bool) -> OutputSwitch {
        let PreparedOutputSwitch {
            stream,
            source,
            position,
            target,
        } = prepared;
        let had_source = !self.sink.empty();
        let restored = had_source && source.is_some();

        // The pending reload workers and the armed standby die with the old
        // sink; their buffers can no longer reach a mixer.
        self.cancel_pending_progressive_reload();
        discard_progressive_seek(&mut self.standby_progressive_seek);
        self.standby_reopen = None;
        self.feed_slot = None;
        self.sink.stop();
        // Tearing down a slept-through ASIO stream can crash inside the
        // wedged driver, so park it instead of dropping it. A wake-driven
        // replacement always parks the old stream; later replacements
        // decide from the tracked flag. The old sink is parked too: its
        // drop would stop the mixer's keep-alive and the final drain runs
        // on the same wedged driver's callback thread.
        let park_old = retire || self.stream_slept_through;
        if park_old {
            if let Some(old) = self.stream.take() {
                self.retired_streams.push(old);
            }
            self.stream = Some(stream);
            self.retired_sinks.push(self.sink.clone());
        } else if let Some(old) = self.stream.take() {
            // A healthy stream's COM release must run on the owner thread,
            // and it must finish before the new stream's session takes over
            // the same driver, or the shared interface state is torn down
            // mid-open and both sessions click or die.
            self.stream = Some(stream);
            #[cfg(target_os = "linux")]
            {
                let mut old = old;
                old.log_on_drop(false);
                drop(old);
            }
            #[cfg(not(target_os = "linux"))]
            if matches!(self.output_target, AudioOutputTarget::AsioDriver(_)) {
                crate::playback::asio_thread::drop_asio_streams(vec![old]);
            } else {
                let mut old = old;
                old.log_on_drop(false);
                drop(old);
            }
        } else {
            self.stream = Some(stream);
        }
        self.stream_slept_through = false;
        self.output_target = target;

        // A wake-recovery install may carry the source while the receiving
        // engine is a freshly rebuilt shell: its sink is empty because the
        // previous session died, not because nothing was playing. Install
        // the source then too.
        let recovered_shell = retire && self.sink.empty();
        if let Some(source) = source.filter(|_| had_source || recovered_shell) {
            // The positioned install recreates the sink on the new stream
            // through the same path a completed-buffer seek uses, rebasing
            // the position probe onto the reloaded source.
            self.install_progressive_source(source, position, None, Some(false), None);
        } else {
            let sink = Arc::new(Player::connect_new(
                self.stream.as_ref().expect("stream present").mixer(),
            ));
            sink.set_volume(self.sink.volume());
            if had_source {
                // The buffer could not be reloaded. Keep the position probe
                // at the captured timeline spot and hold the sink paused so
                // an empty sink is not mistaken for a finished track while
                // the model reloads it on the new device.
                diagnostics::event(
                    "INFO",
                    format!(
                        "audio output switch is reloading an in-flight source at {}ms",
                        position.as_millis()
                    ),
                );
                self.position_base = position;
                sink.pause();
                self.sink = sink;
            } else {
                sink.pause();
                self.sink = sink;
                if !recovered_shell {
                    self.release_idle_stream();
                }
            }
        }
        let label = match &self.output_target {
            AudioOutputTarget::SystemDefault => "the system default".to_owned(),
            AudioOutputTarget::Device(name) | AudioOutputTarget::AsioDriver(name) => {
                format!("\"{name}\"")
            }
        };
        diagnostics::event("INFO", format!("audio output switched to {label}"));
        if had_source && !restored {
            OutputSwitch::SourceLost
        } else {
            OutputSwitch::SourceRestored
        }
    }
    fn mark_stream_slept_through(&mut self) {
        self.stream_slept_through = true;
    }
    fn output_target(&self) -> &AudioOutputTarget {
        &self.output_target
    }
    fn set_volume(&self, volume: f32) {
        self.sink.set_volume(volume);
        crate::plugins::minimeters::tap::set_volume(volume);
    }
    fn position(&self) -> Duration {
        self.reported_position()
    }
    fn ended(&self) -> bool {
        !self.sink.is_paused() && self.sink.empty()
    }
    fn append_standby(&mut self, prepared: PreparedSource) {
        discard_progressive_seek(&mut self.standby_progressive_seek);
        self.standby_reopen = prepared.output_reopen();
        let (source, file, progressive_seek) = prepared.into_parts();
        self.sink.append(self.wrap_source(source));
        self.standby_progressive_seek = progressive_seek;
        self.retain_playback_file(file);
    }

    fn skip_to_standby(&mut self) {
        self.cancel_pending_progressive_reload();
        self.active_suffix = None;
        self.landed_suffix = None;
        self.resume_parked_stream();
        self.sink.skip_one();
    }
    fn activate_standby(&mut self) {
        self.cancel_pending_progressive_reload();
        self.active_suffix = None;
        self.landed_suffix = None;
        discard_progressive_seek(&mut self.progressive_seek);
        self.progressive_seek = self.standby_progressive_seek.take();
        self.front_reopen = self.standby_reopen.take();
        self.position_base = Duration::ZERO;
    }
    fn sink_probe(&self) -> SinkProbe {
        SinkProbe::new(self.sink.clone())
    }
    fn sink_empty(&self) -> bool {
        self.sink.empty()
    }
    fn owns_probe(&self, probe: &SinkProbe) -> bool {
        probe.is_sink(&self.sink)
    }
    fn recycle_for_driver_reload(&mut self) {
        // The full recycle happens by dropping the engine value: its fields
        // drop in declaration order, so every cpal stream (current and
        // retired) removes its audio callback, and the final driver Arc
        // drop performs ASIOExit so the driver fully reloads on the next
        // open. This method exists so non-ASIO engines can stay sound.
        self.stop();
    }
}

#[cfg(test)]
mod tests;
