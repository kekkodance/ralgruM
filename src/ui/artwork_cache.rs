use std::{
    collections::{HashMap, VecDeque},
    fs,
    io::Cursor,
    path::{Path, PathBuf},
    sync::{
        Arc, Mutex,
        atomic::{AtomicU64, Ordering},
    },
    time::{Duration, Instant, SystemTime},
};

use futures::{FutureExt, future::Shared};
use gpui::{
    App, AppContext, Asset, AssetLogger, Entity, Global, Image, ImageAssetLoader, ImageCache,
    ImageCacheError, ImageFormat, RenderImage, Resource, SvgRenderer, Task, WeakEntity, Window,
};
use image::{DynamicImage, Frame, ImageReader, imageops::FilterType};
use reqwest::Client;
use sha2::{Digest, Sha256};
use tokio::{runtime::Runtime, sync::Semaphore, task::AbortHandle};
use tokio_util::sync::CancellationToken;

const ARTWORK_CACHE_DIR: &str = "artwork-v1";
const ARTWORK_CACHE_LIMIT_BYTES: u64 = 256 * 1024 * 1024;
const ARTWORK_MAX_BYTES: u64 = 16 * 1024 * 1024;
// Covers render at up to ~170 logical px (340 physical px at 2x DPI). Capping
// decoded textures to 384 px keeps artwork sharp at HiDPI while shrinking RAM
// and GPU atlas usage across 500x500 provider covers and large local images.
const MAX_DECODED_ARTWORK_DIM: u32 = 384;
const ARTWORK_DOWNLOAD_LIMIT: usize = 8;
const ARTWORK_PRUNE_INTERVAL: Duration = Duration::from_secs(30);
// Search can keep several 64-card carousels mounted at once. The cache must
// retain every mounted cover so one section cannot evict another mid-frame.
const ARTWORK_MEMORY_CACHE_LIMIT: usize = 512;
// Standalone gamescope sessions run on shared CPU/GPU memory alongside games,
// so keep a tighter decoded texture cap and trim further while unfocused.
const ARTWORK_GAMESCOPE_MEMORY_CACHE_LIMIT: usize = 192;
const ARTWORK_GAMESCOPE_INACTIVE_CACHE_LIMIT: usize = 32;

const fn memory_cache_limit(gamescope: bool) -> usize {
    if gamescope {
        ARTWORK_GAMESCOPE_MEMORY_CACHE_LIMIT
    } else {
        ARTWORK_MEMORY_CACHE_LIMIT
    }
}

static TEMP_FILE_COUNTER: AtomicU64 = AtomicU64::new(0);

type ArtworkLoadingTask = Shared<Task<Result<Arc<RenderImage>, ImageCacheError>>>;

enum ArtworkCacheItem {
    Loading(ArtworkLoadingTask),
    Loaded(Result<Arc<RenderImage>, ImageCacheError>),
}

impl ArtworkCacheItem {
    fn get(&mut self) -> Option<Result<Arc<RenderImage>, ImageCacheError>> {
        match self {
            Self::Loading(task) => {
                let result = task.clone().now_or_never()?;
                *self = Self::Loaded(result.clone());
                Some(result)
            }
            Self::Loaded(result) => Some(result.clone()),
        }
    }
}

/// Persistent artwork storage backed by GPUI's in-memory image cache.
///
/// URI resources are downloaded once, validated, and atomically stored on disk.
/// GPUI still performs the final image decode, so disk and network resources use
/// the same image handling and error behavior.
pub(crate) struct ArtworkCache {
    cache_dir: PathBuf,
    runtime: Arc<Runtime>,
    client: Client,
    download_gate: Arc<Semaphore>,
    pruner: Arc<ArtworkPruner>,
    items: HashMap<Resource, ArtworkCacheItem>,
    loading_cancellations: HashMap<Resource, CancellationToken>,
    access_order: LruOrder<Resource>,
}

impl ArtworkCache {
    fn new(cache_dir: PathBuf, runtime: Arc<Runtime>, client: Client) -> Self {
        let pruner = Arc::new(ArtworkPruner::default());
        pruner.request(runtime.clone(), cache_dir.clone());
        Self {
            cache_dir,
            runtime,
            client,
            download_gate: Arc::new(Semaphore::new(ARTWORK_DOWNLOAD_LIMIT)),
            pruner,
            items: HashMap::new(),
            loading_cancellations: HashMap::new(),
            access_order: LruOrder::default(),
        }
    }

    /// Construct the application artwork cache with release cleanup, without
    /// registering it globally.
    fn new_entity_unregistered(runtime: Arc<Runtime>, cx: &mut App) -> Entity<Self> {
        let cache_dir = crate::paths::cache_dir().join(ARTWORK_CACHE_DIR);
        let client = crate::app::http_client::shared_client();
        let cache = cx.new(|_| Self::new(cache_dir, runtime, client));
        cx.observe_release(&cache, |cache, cx| cache.release(cx))
            .detach();
        cache
    }

    /// Construct the application artwork cache and register it globally so any
    /// element can poll artwork readiness during render.
    pub(crate) fn new_entity(runtime: Arc<Runtime>, cx: &mut App) -> Entity<Self> {
        let cache = Self::new_entity_unregistered(runtime, cx);
        set_global(cx, &cache);
        cache
    }

    fn release(&mut self, cx: &mut App) {
        for (_, cancellation) in self.loading_cancellations.drain() {
            cancellation.cancel();
        }
        for (_, mut item) in self.items.drain() {
            if let Some(Ok(image)) = item.get() {
                cx.drop_image(image, None);
            }
        }
        self.access_order.clear();
    }

    fn load_regular_resource(
        &mut self,
        source: &Resource,
        window: &mut Window,
        cx: &mut App,
    ) -> Option<Result<Arc<RenderImage>, ImageCacheError>> {
        let loader = AssetLogger::<ImageAssetLoader>::load(source.clone(), cx);
        let task = cx.background_executor().spawn(loader).shared();
        self.insert_loading(source.clone(), task, None, window, cx)
    }

    fn insert_loading(
        &mut self,
        source: Resource,
        task: ArtworkLoadingTask,
        cancellation: Option<CancellationToken>,
        window: &mut Window,
        cx: &mut App,
    ) -> Option<Result<Arc<RenderImage>, ImageCacheError>> {
        if let Some(cancellation) = cancellation {
            self.loading_cancellations
                .insert(source.clone(), cancellation);
        }
        self.items
            .insert(source.clone(), ArtworkCacheItem::Loading(task.clone()));
        self.access_order.touch(&source);
        self.trim_memory_cache(Some(&source), window, cx);
        let entity = window.current_view();
        window
            .spawn(cx, async move |cx| {
                let _ = task.await;
                cx.on_next_frame(move |_, cx| cx.notify(entity));
            })
            .detach();
        None
    }

    /// Report whether `source` has finished loading, without starting a new
    /// load and without mutating the cache. Elements that need artwork
    /// readiness (the reveal fade) poll this each render; the ambient img
    /// elements drive the actual loading and promote Loading entries to
    /// Loaded.
    pub(crate) fn is_loaded(&self, source: &Resource) -> bool {
        match self.items.get(source) {
            // A finished load counts as loaded even when it finished with an
            // error: the img element renders nothing for errors either way, so
            // the placeholder beneath it stays visible.
            Some(ArtworkCacheItem::Loading(task)) => task.clone().now_or_never().is_some(),
            Some(ArtworkCacheItem::Loaded(_)) => true,
            None => false,
        }
    }

    fn trim_memory_cache(
        &mut self,
        protected: Option<&Resource>,
        window: &mut Window,
        cx: &mut App,
    ) {
        let limit = memory_cache_limit(crate::platform::is_gamescope_session());
        self.trim_to_limit(limit, protected, window, cx);
    }

    fn trim_to_limit(
        &mut self,
        limit: usize,
        protected: Option<&Resource>,
        window: &mut Window,
        cx: &mut App,
    ) {
        // Evicting a loading URI publishes cancellation explicitly. The
        // detached repaint waiter retains a shared future clone, so dropping
        // the cache item alone would not stop queued or active network work.
        while self.items.len() > limit {
            let Some(victim) = self.access_order.pop_oldest_except(protected) else {
                break;
            };
            if let Some(cancellation) = self.loading_cancellations.remove(&victim) {
                cancellation.cancel();
            }
            if let Some(mut item) = self.items.remove(&victim)
                && let Some(Ok(image)) = item.get()
            {
                cx.drop_image(image, Some(window));
            }
        }
    }

    fn load_uri(
        &mut self,
        source: &Resource,
        uri: &str,
        window: &mut Window,
        cx: &mut App,
    ) -> Option<Result<Arc<RenderImage>, ImageCacheError>> {
        let cache_path = cache_path(&self.cache_dir, uri);
        let path_resource = Resource::Path(cache_path.clone().into());
        let path_loader = AssetLogger::<ImageAssetLoader>::load(path_resource, cx);
        let runtime = self.runtime.clone();
        let pruner = self.pruner.clone();
        let client = self.client.clone();
        let download_gate = self.download_gate.clone();
        let cache_dir = self.cache_dir.clone();
        let url = uri.to_owned();
        let probe_path = cache_path.clone();
        let decode_path = cache_path.clone();
        let svg_renderer = cx.svg_renderer();
        let cancellation = CancellationToken::new();
        let download_cancellation = cancellation.clone();
        let future = async move {
            let cached = runtime
                .spawn_blocking(move || disk_cache_candidate(&probe_path))
                .await
                .ok()
                .flatten();
            if cached.is_some() {
                match path_loader.await {
                    Ok(image) => return Ok(image),
                    Err(_) => {
                        let stale_path = decode_path.clone();
                        let _ = runtime
                            .spawn_blocking(move || remove_if_unchanged(&stale_path, cached))
                            .await;
                    }
                }
            }

            let bytes = download_artwork(
                runtime.clone(),
                client,
                download_gate,
                url,
                download_cancellation,
            )
            .await?;
            let image = decode_artwork(runtime.clone(), svg_renderer, bytes.clone()).await?;

            // Persistence is deliberately detached from the render path. The
            // validated render image is ready now; disk writes and pruning must
            // not delay the first paint.
            let persist_runtime = runtime.clone();
            let persistence = runtime.spawn(async move {
                let _ =
                    persist_artwork(persist_runtime, pruner, cache_dir, decode_path, bytes).await;
            });
            drop(persistence);
            Ok(image)
        }
        .boxed();
        let task = cx.background_executor().spawn(future).shared();
        self.insert_loading(source.clone(), task, Some(cancellation), window, cx)
    }
}

impl ImageCache for ArtworkCache {
    fn load(
        &mut self,
        source: &Resource,
        window: &mut Window,
        cx: &mut App,
    ) -> Option<Result<Arc<RenderImage>, ImageCacheError>> {
        if let Some(item) = self.items.get_mut(source) {
            let result = item.get();
            if result.is_some() {
                self.loading_cancellations.remove(source);
            }
            self.access_order.touch(source);
            self.trim_memory_cache(Some(source), window, cx);
            return result;
        }

        match source {
            Resource::Uri(uri) => self.load_uri(source, uri.as_ref(), window, cx),
            Resource::Path(_) | Resource::Embedded(_) => {
                self.load_regular_resource(source, window, cx)
            }
        }
    }
}

struct ArtworkCacheGlobal(WeakEntity<ArtworkCache>);

impl Global for ArtworkCacheGlobal {}

/// Register the shell's artwork cache so any element can poll artwork
/// readiness during render, the same way ambient img elements resolve through
/// the shell's image_cache wrapper.
pub(crate) fn set_global(cx: &mut App, cache: &Entity<ArtworkCache>) {
    cx.set_global(ArtworkCacheGlobal(cache.downgrade()));
}

/// The registered artwork cache, if the shell has mounted one.
pub(crate) fn global_cache(cx: &App) -> Option<Entity<ArtworkCache>> {
    cx.try_global::<ArtworkCacheGlobal>()
        .and_then(|cache| cache.0.upgrade())
}

/// Drops older decoded artwork textures when the main window loses focus in
/// gamescope, returning unified memory to the foreground game while keeping
/// the files warm in the on-disk artwork cache.
pub(crate) fn trim_inactive_global(window: &mut Window, cx: &mut App) {
    if let Some(cache) = global_cache(cx) {
        cache.update(cx, |cache, cx| {
            cache.trim_to_limit(ARTWORK_GAMESCOPE_INACTIVE_CACHE_LIMIT, None, window, cx);
        });
    }
}

#[derive(Debug)]
struct LruOrder<K> {
    entries: VecDeque<K>,
}

impl<K> Default for LruOrder<K> {
    fn default() -> Self {
        Self {
            entries: VecDeque::new(),
        }
    }
}

impl<K: Clone + Eq> LruOrder<K> {
    fn touch(&mut self, key: &K) {
        if let Some(position) = self.entries.iter().position(|entry| entry == key) {
            self.entries.remove(position);
        }
        self.entries.push_back(key.clone());
    }

    fn pop_oldest_except(&mut self, protected: Option<&K>) -> Option<K> {
        let position = self
            .entries
            .iter()
            .position(|entry| protected.is_none_or(|protected| entry != protected))?;
        self.entries.remove(position)
    }

    fn clear(&mut self) {
        self.entries.clear();
    }
}

fn cache_path(cache_dir: &Path, url: &str) -> PathBuf {
    let mut digest = Sha256::new();
    digest.update(url.as_bytes());
    let digest = digest.finalize();
    let filename = digest
        .iter()
        .map(|byte| format!("{byte:02x}"))
        .collect::<String>();
    cache_dir.join(format!("{filename}.image"))
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
struct CacheFingerprint {
    size: u64,
    modified: SystemTime,
}

fn cache_fingerprint(path: &Path) -> Option<CacheFingerprint> {
    let metadata = fs::metadata(path).ok()?;
    if !metadata.is_file() {
        return None;
    }
    Some(CacheFingerprint {
        size: metadata.len(),
        modified: metadata.modified().ok()?,
    })
}

fn disk_cache_candidate(path: &Path) -> Option<CacheFingerprint> {
    match cache_fingerprint(path) {
        Some(fingerprint) if fingerprint.size <= ARTWORK_MAX_BYTES => Some(fingerprint),
        Some(fingerprint) => {
            remove_if_unchanged(path, Some(fingerprint));
            None
        }
        None => None,
    }
}

fn remove_if_unchanged(path: &Path, expected: Option<CacheFingerprint>) {
    if expected.is_some() && cache_fingerprint(path) == expected {
        let _ = fs::remove_file(path);
    }
}

/// Download the artwork bytes for `url`, running the request on `runtime`.
///
/// The request must run on the Tokio runtime: the artwork loading task is
/// polled by GPUI's background executor, which provides no Tokio reactor,
/// and reqwest's timeout timers panic when polled outside one. Every other
/// network path in the app routes through the runtime the same way.
async fn download_artwork(
    runtime: Arc<Runtime>,
    client: Client,
    download_gate: Arc<Semaphore>,
    url: String,
    cancellation: CancellationToken,
) -> Result<Vec<u8>, ImageCacheError> {
    let task = runtime.spawn(async move {
        let _permit = download_gate
            .acquire_owned()
            .await
            .map_err(|_| "artwork download gate closed".to_owned())?;
        let response = client
            .get(&url)
            .header(reqwest::header::USER_AGENT, "ralgrum-gpui-artwork")
            .send()
            .await
            .map_err(|error| error.to_string())?;
        if !response.status().is_success() {
            return Err(format!("artwork request returned {}", response.status()));
        }
        if response
            .content_length()
            .is_some_and(|length| length > ARTWORK_MAX_BYTES)
        {
            return Err("artwork response is too large".to_owned());
        }

        let mut response = response;
        let mut bytes = Vec::new();
        while let Some(chunk) = response.chunk().await.map_err(|error| error.to_string())? {
            if bytes.len() as u64 + chunk.len() as u64 > ARTWORK_MAX_BYTES {
                return Err("artwork response is too large".to_owned());
            }
            bytes.extend_from_slice(&chunk);
        }
        Ok(bytes)
    });
    let _abort_on_drop = AbortOnDrop(task.abort_handle());
    tokio::select! {
        biased;
        _ = cancellation.cancelled() => Err(image_error("artwork download cancelled")),
        result = task => result
            .map_err(|_| image_error("artwork download stopped unexpectedly"))?
            .map_err(image_error),
    }
}

/// Tokio detaches a spawned task when its JoinHandle is dropped. Tie the
/// request lifetime to the GPUI loading future so cache eviction really stops
/// queued or active network work.
struct AbortOnDrop(AbortHandle);

impl Drop for AbortOnDrop {
    fn drop(&mut self) {
        self.0.abort();
    }
}

async fn decode_artwork(
    runtime: Arc<Runtime>,
    svg_renderer: SvgRenderer,
    bytes: Vec<u8>,
) -> Result<Arc<RenderImage>, ImageCacheError> {
    runtime
        .spawn_blocking(move || decode_artwork_bytes(bytes, svg_renderer))
        .await
        .map_err(|_| image_error("artwork image decoder stopped unexpectedly"))?
}

fn decode_artwork_bytes(
    bytes: Vec<u8>,
    svg_renderer: SvgRenderer,
) -> Result<Arc<RenderImage>, ImageCacheError> {
    let format = supported_image_format(&bytes)
        .ok_or_else(|| image_error("artwork response is not a supported image"))?;
    match format {
        ImageFormat::Jpeg => decode_static_artwork_bytes(&bytes, image::ImageFormat::Jpeg),
        ImageFormat::Png => decode_static_artwork_bytes(&bytes, image::ImageFormat::Png),
        ImageFormat::Webp => {
            let webp = image::codecs::webp::WebPDecoder::new(Cursor::new(&bytes))
                .map_err(|error| image_error(format!("creating artwork decoder: {error}")))?;
            if webp.has_animation() {
                return Image::from_bytes(format, bytes)
                    .to_image_data(svg_renderer)
                    .map_err(|error| ImageCacheError::Other(Arc::new(error)));
            }
            decode_static_artwork_from_decoder(webp)
        }
        _ => Image::from_bytes(format, bytes)
            .to_image_data(svg_renderer)
            .map_err(|error| ImageCacheError::Other(Arc::new(error))),
    }
}

fn decode_static_artwork_bytes(
    bytes: &[u8],
    format: image::ImageFormat,
) -> Result<Arc<RenderImage>, ImageCacheError> {
    let decoder = ImageReader::with_format(Cursor::new(bytes), format)
        .into_decoder()
        .map_err(|error| image_error(format!("creating artwork decoder: {error}")))?;
    decode_static_artwork_from_decoder(decoder)
}

fn decode_static_artwork_from_decoder(
    mut decoder: impl image::ImageDecoder,
) -> Result<Arc<RenderImage>, ImageCacheError> {
    let orientation = decoder
        .orientation()
        .map_err(|error| image_error(format!("reading artwork orientation: {error}")))?;
    let mut decoded = DynamicImage::from_decoder(decoder)
        .map_err(|error| image_error(format!("decoding artwork image: {error}")))?;
    decoded.apply_orientation(orientation);
    if decoded.width() > MAX_DECODED_ARTWORK_DIM || decoded.height() > MAX_DECODED_ARTWORK_DIM {
        decoded = decoded.resize(
            MAX_DECODED_ARTWORK_DIM,
            MAX_DECODED_ARTWORK_DIM,
            FilterType::CatmullRom,
        );
    }
    let mut data = decoded.into_rgba8();
    for pixel in data.as_chunks_mut::<4>().0 {
        pixel.swap(0, 2);
    }
    Ok(Arc::new(RenderImage::new([Frame::new(data)])))
}

async fn persist_artwork(
    runtime: Arc<Runtime>,
    pruner: Arc<ArtworkPruner>,
    cache_dir: PathBuf,
    cache_path: PathBuf,
    bytes: Vec<u8>,
) -> Result<(), String> {
    tokio::fs::create_dir_all(&cache_dir)
        .await
        .map_err(|error| error.to_string())?;
    write_atomically(&cache_path, &bytes).await?;
    pruner.request(runtime, cache_dir);
    Ok(())
}

fn supported_image_format(bytes: &[u8]) -> Option<ImageFormat> {
    match image::guess_format(bytes).ok()? {
        image::ImageFormat::Jpeg => Some(ImageFormat::Jpeg),
        image::ImageFormat::Png => Some(ImageFormat::Png),
        image::ImageFormat::WebP => Some(ImageFormat::Webp),
        _ => None,
    }
}

fn image_error(message: impl Into<String>) -> ImageCacheError {
    std::io::Error::other(message.into()).into()
}

async fn write_atomically(path: &Path, bytes: &[u8]) -> Result<(), String> {
    let temporary_path = temporary_path(path);
    if let Err(error) = tokio::fs::write(&temporary_path, bytes).await {
        let _ = tokio::fs::remove_file(&temporary_path).await;
        return Err(error.to_string());
    }

    match tokio::fs::rename(&temporary_path, path).await {
        Ok(()) => Ok(()),
        Err(error) if path.exists() => {
            let _ = tokio::fs::remove_file(&temporary_path).await;
            let _ = error;
            Ok(())
        }
        Err(error) => {
            let _ = tokio::fs::remove_file(&temporary_path).await;
            Err(error.to_string())
        }
    }
}

fn temporary_path(path: &Path) -> PathBuf {
    let counter = TEMP_FILE_COUNTER.fetch_add(1, Ordering::Relaxed);
    let filename = path
        .file_name()
        .and_then(|filename| filename.to_str())
        .unwrap_or("artwork.image");
    path.with_file_name(format!(".{filename}.{}-{counter}.tmp", std::process::id()))
}

#[derive(Debug, Clone)]
struct CacheFile {
    path: PathBuf,
    size: u64,
    modified: SystemTime,
}

fn is_cache_file(path: &Path) -> bool {
    !path
        .extension()
        .is_some_and(|extension| extension.eq_ignore_ascii_case("tmp"))
}

fn files_to_prune(mut files: Vec<CacheFile>, limit: u64) -> Vec<PathBuf> {
    let mut total = files
        .iter()
        .map(|file| file.size)
        .fold(0_u64, u64::saturating_add);
    files.sort_by(|left, right| {
        left.modified
            .cmp(&right.modified)
            .then_with(|| left.path.cmp(&right.path))
    });

    let mut removed = Vec::new();
    for file in files {
        if total <= limit {
            break;
        }
        total = total.saturating_sub(file.size);
        removed.push(file.path);
    }
    removed
}

fn prune_cache_dir(cache_dir: &Path, limit: u64) -> Result<(), String> {
    let entries = match fs::read_dir(cache_dir) {
        Ok(entries) => entries,
        Err(error) if error.kind() == std::io::ErrorKind::NotFound => return Ok(()),
        Err(error) => return Err(error.to_string()),
    };
    let mut files = Vec::new();
    for entry in entries {
        let entry = entry.map_err(|error| error.to_string())?;
        let path = entry.path();
        let metadata = entry.metadata().map_err(|error| error.to_string())?;
        if !metadata.is_file() || !is_cache_file(&path) {
            continue;
        }
        files.push(CacheFile {
            path,
            size: metadata.len(),
            modified: metadata.modified().unwrap_or(SystemTime::UNIX_EPOCH),
        });
    }

    for path in files_to_prune(files, limit) {
        match fs::remove_file(path) {
            Ok(()) => {}
            Err(error) if error.kind() == std::io::ErrorKind::NotFound => {}
            Err(error) => return Err(error.to_string()),
        }
    }
    Ok(())
}

#[derive(Default)]
struct ArtworkPruner {
    state: Mutex<ArtworkPrunerState>,
}

#[derive(Default)]
struct ArtworkPrunerState {
    running: bool,
    requested: bool,
    last_run: Option<Instant>,
}

impl ArtworkPruner {
    fn request(self: &Arc<Self>, runtime: Arc<Runtime>, cache_dir: PathBuf) {
        let should_start = {
            let mut state = self.state.lock().unwrap_or_else(|error| error.into_inner());
            state.requested = true;
            if state.running {
                false
            } else {
                state.running = true;
                true
            }
        };
        if !should_start {
            return;
        }

        let pruner = self.clone();
        let task = runtime.clone().spawn(async move {
            loop {
                let delay = {
                    let state = pruner
                        .state
                        .lock()
                        .unwrap_or_else(|error| error.into_inner());
                    artwork_prune_delay(state.last_run.map(|last_run| last_run.elapsed()))
                };
                if !delay.is_zero() {
                    tokio::time::sleep(delay).await;
                }
                {
                    let mut state = pruner
                        .state
                        .lock()
                        .unwrap_or_else(|error| error.into_inner());
                    state.requested = false;
                }
                let directory = cache_dir.clone();
                let result = runtime
                    .spawn_blocking(move || prune_cache_dir(&directory, ARTWORK_CACHE_LIMIT_BYTES))
                    .await;
                match result {
                    Ok(Ok(())) => {}
                    Ok(Err(error)) => crate::diagnostics::event(
                        "WARN",
                        format!("artwork cache cleanup failed: {error}"),
                    ),
                    Err(_) => crate::diagnostics::event(
                        "WARN",
                        "artwork cache cleanup worker stopped unexpectedly",
                    ),
                }

                let repeat = {
                    let mut state = pruner
                        .state
                        .lock()
                        .unwrap_or_else(|error| error.into_inner());
                    state.last_run = Some(Instant::now());
                    if state.requested {
                        true
                    } else {
                        state.running = false;
                        false
                    }
                };
                if !repeat {
                    break;
                }
            }
        });
        drop(task);
    }
}

fn artwork_prune_delay(elapsed_since_last_run: Option<Duration>) -> Duration {
    elapsed_since_last_run
        .and_then(|elapsed| ARTWORK_PRUNE_INTERVAL.checked_sub(elapsed))
        .unwrap_or_default()
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn cache_path_uses_sha256_url_key() {
        let path = cache_path(Path::new("cache"), "https://example.test/artwork.jpg");
        assert_eq!(
            path,
            PathBuf::from(
                "cache/92f1985235143b3546238c25ca066d7a0382f83566a30848b17c11242bf99086.image"
            )
        );
    }

    #[test]
    fn repeated_artwork_prunes_are_rate_limited() {
        assert_eq!(artwork_prune_delay(None), Duration::ZERO);
        assert_eq!(
            artwork_prune_delay(Some(Duration::from_secs(5))),
            Duration::from_secs(25)
        );
        assert_eq!(
            artwork_prune_delay(Some(ARTWORK_PRUNE_INTERVAL)),
            Duration::ZERO
        );
    }

    #[test]
    fn pruning_removes_oldest_files_until_under_limit() {
        let files = vec![
            CacheFile {
                path: PathBuf::from("old"),
                size: 4,
                modified: SystemTime::UNIX_EPOCH,
            },
            CacheFile {
                path: PathBuf::from("middle"),
                size: 6,
                modified: SystemTime::UNIX_EPOCH + std::time::Duration::from_secs(1),
            },
            CacheFile {
                path: PathBuf::from("new"),
                size: 5,
                modified: SystemTime::UNIX_EPOCH + std::time::Duration::from_secs(2),
            },
        ];
        assert_eq!(
            files_to_prune(files, 10),
            [PathBuf::from("old"), PathBuf::from("middle")]
        );
    }

    #[test]
    fn temporary_suffix_is_not_a_cache_file() {
        assert!(!is_cache_file(Path::new("cache/.artwork.image.1.tmp")));
        assert!(is_cache_file(Path::new("cache/artwork.image")));
    }

    #[test]
    fn temporary_paths_are_process_unique() {
        let path = Path::new("cache/artwork.image");
        let first = temporary_path(path);
        let second = temporary_path(path);
        assert_ne!(first, second);
        assert!(
            first
                .file_name()
                .and_then(|name| name.to_str())
                .is_some_and(|name| name.contains(&std::process::id().to_string()))
        );
    }

    #[test]
    fn lru_touch_refreshes_recency_without_duplicates() {
        let mut order = LruOrder::default();
        order.touch(&"first");
        order.touch(&"second");
        order.touch(&"first");

        assert_eq!(order.pop_oldest_except(None), Some("second"));
        assert_eq!(order.pop_oldest_except(None), Some("first"));
        assert_eq!(order.pop_oldest_except(None), None);
    }

    #[test]
    fn lru_protects_requested_entry_when_selecting_victim() {
        let mut order = LruOrder::default();
        order.touch(&"oldest");
        order.touch(&"middle");
        order.touch(&"newest");

        assert_eq!(order.pop_oldest_except(Some(&"oldest")), Some("middle"));
        assert_eq!(order.pop_oldest_except(Some(&"oldest")), Some("newest"));
        assert_eq!(order.pop_oldest_except(Some(&"oldest")), None);
    }

    #[test]
    fn lru_trim_keeps_entries_at_the_configured_cap() {
        let mut order = LruOrder::default();
        for key in 0..5 {
            order.touch(&key);
        }

        let cap = 2;
        let protected = 4;
        let mut evicted = Vec::new();
        while order.entries.len() > cap {
            evicted.push(order.pop_oldest_except(Some(&protected)).unwrap());
        }

        assert_eq!(evicted, [0, 1, 2]);
        assert_eq!(order.entries.into_iter().collect::<Vec<_>>(), [3, 4]);
    }

    #[test]
    fn memory_limit_keeps_all_search_preview_artwork_resident() {
        const SEARCH_PREVIEW_SECTIONS: usize = 4;
        const DOUBLE_BUFFERED_FRAMES: usize = 2;
        let required = crate::music_ui::CAROUSEL_STABLE_CARD_LIMIT
            * SEARCH_PREVIEW_SECTIONS
            * DOUBLE_BUFFERED_FRAMES;

        assert!(ARTWORK_MEMORY_CACHE_LIMIT >= required);
    }

    #[test]
    fn stale_fingerprint_does_not_remove_replacement() {
        let directory = tempfile::tempdir().unwrap();
        let path = directory.path().join("artwork.image");
        fs::write(&path, b"old").unwrap();
        let fingerprint = cache_fingerprint(&path);
        fs::write(&path, b"new replacement").unwrap();
        remove_if_unchanged(&path, fingerprint);
        assert!(path.exists());
    }

    #[test]
    fn supported_image_format_accepts_only_configured_rasters() {
        let mut png = std::io::Cursor::new(Vec::new());
        image::DynamicImage::new_rgba8(1, 1)
            .write_to(&mut png, image::ImageFormat::Png)
            .unwrap();
        assert_eq!(
            supported_image_format(png.get_ref()),
            Some(ImageFormat::Png)
        );
        assert_eq!(
            supported_image_format(b"<svg xmlns=\"http://www.w3.org/2000/svg\">"),
            None
        );
        assert_eq!(supported_image_format(b"not an image"), None);
    }

    #[test]
    fn incomplete_raster_is_deferred_to_the_final_decoder() {
        // Format detection rejects unsupported data up front, while the final
        // GPUI decoder validates complete raster bytes exactly once.
        assert_eq!(
            supported_image_format(&[0x89, 0x50, 0x4e, 0x47, 0x0d, 0x0a, 0x1a, 0x0a]),
            Some(ImageFormat::Png)
        );
        assert_eq!(
            supported_image_format(b"<svg xmlns=\"http://www.w3.org/2000/svg\">"),
            None
        );
    }

    #[test]
    fn artwork_download_serves_a_reactorless_poller() {
        use std::io::{Read as _, Write as _};
        use std::net::TcpListener;

        // The artwork loading task is polled by GPUI's background executor,
        // which has no Tokio reactor; a download that polls reqwest directly
        // panics with "there is no reactor running". The download must
        // satisfy its reactor requirement by hopping onto the runtime.
        let mut png = std::io::Cursor::new(Vec::new());
        image::DynamicImage::new_rgba8(1, 1)
            .write_to(&mut png, image::ImageFormat::Png)
            .unwrap();
        let png = png.into_inner();

        let listener = TcpListener::bind("127.0.0.1:0").unwrap();
        let address = listener.local_addr().unwrap();
        let expected = png.clone();
        let server = std::thread::spawn(move || {
            let (mut socket, _) = listener.accept().unwrap();
            let mut request = Vec::new();
            let mut buffer = [0u8; 1024];
            loop {
                let read = socket.read(&mut buffer).unwrap();
                if read == 0 {
                    break;
                }
                request.extend_from_slice(&buffer[..read]);
                if request.windows(4).any(|window| window == b"\r\n\r\n") {
                    break;
                }
            }
            let headers = format!(
                "HTTP/1.1 200 OK\r\nContent-Length: {}\r\nConnection: close\r\n\r\n",
                expected.len()
            );
            socket.write_all(headers.as_bytes()).unwrap();
            socket.write_all(&expected).unwrap();
        });

        let runtime = Arc::new(Runtime::new().unwrap());
        let client = Client::builder()
            .user_agent("ralgrum-gpui-artwork")
            .connect_timeout(Duration::from_secs(10))
            .timeout(Duration::from_secs(30))
            .build()
            .unwrap();
        let url = format!("http://{address}/cover.png");
        let download_gate = Arc::new(Semaphore::new(ARTWORK_DOWNLOAD_LIMIT));

        let downloaded = futures::executor::block_on(async move {
            download_artwork(
                runtime,
                client,
                download_gate,
                url,
                CancellationToken::new(),
            )
            .await
        });

        server.join().unwrap();
        assert_eq!(downloaded.unwrap(), png);
    }

    #[test]
    fn artwork_download_cancellation_stops_a_queued_request() {
        let runtime = Arc::new(Runtime::new().unwrap());
        let client = Client::new();
        let download_gate = Arc::new(Semaphore::new(0));
        let cancellation = CancellationToken::new();
        cancellation.cancel();

        let started = std::time::Instant::now();
        let result = futures::executor::block_on(download_artwork(
            runtime,
            client,
            download_gate,
            "http://127.0.0.1:9/never-started".into(),
            cancellation,
        ));

        assert!(result.is_err());
        assert!(started.elapsed() < Duration::from_secs(1));
    }

    #[test]
    fn gamescope_uses_tighter_artwork_memory_limit() {
        assert_eq!(memory_cache_limit(false), ARTWORK_MEMORY_CACHE_LIMIT);
        assert_eq!(
            memory_cache_limit(true),
            ARTWORK_GAMESCOPE_MEMORY_CACHE_LIMIT
        );
        const {
            assert!(ARTWORK_GAMESCOPE_INACTIVE_CACHE_LIMIT < ARTWORK_GAMESCOPE_MEMORY_CACHE_LIMIT);
            assert!(ARTWORK_GAMESCOPE_MEMORY_CACHE_LIMIT < ARTWORK_MEMORY_CACHE_LIMIT);
        }
    }

    #[test]
    fn decode_static_artwork_caps_oversized_images_and_swizzles_bgra() {
        let mut oversized = image::RgbaImage::new(800, 400);
        for pixel in oversized.pixels_mut() {
            *pixel = image::Rgba([0x12, 0x34, 0x56, 0xff]);
        }
        let mut png = Cursor::new(Vec::new());
        DynamicImage::ImageRgba8(oversized)
            .write_to(&mut png, image::ImageFormat::Png)
            .unwrap();

        let render = decode_static_artwork_bytes(png.get_ref(), image::ImageFormat::Png).unwrap();
        let size = render.size(0);
        assert_eq!(size.width.0, MAX_DECODED_ARTWORK_DIM as i32);
        assert_eq!(size.height.0, (MAX_DECODED_ARTWORK_DIM / 2) as i32);
        let bytes = render.as_bytes(0).unwrap();
        assert_eq!(&bytes[..4], &[0x56, 0x34, 0x12, 0xff]);
    }

    #[test]
    fn decode_static_artwork_keeps_small_images_at_native_size() {
        let small = image::RgbaImage::from_pixel(128, 96, image::Rgba([0xaa, 0xbb, 0xcc, 0xff]));
        let mut png = Cursor::new(Vec::new());
        DynamicImage::ImageRgba8(small)
            .write_to(&mut png, image::ImageFormat::Png)
            .unwrap();

        let render = decode_static_artwork_bytes(png.get_ref(), image::ImageFormat::Png).unwrap();
        let size = render.size(0);
        assert_eq!(size.width.0, 128);
        assert_eq!(size.height.0, 96);
    }
}
