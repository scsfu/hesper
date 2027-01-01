//! Out-of-process amhelper playback adapter. The helper owns Apple session,
//! rendition selection and FairPlay transport. Hesper owns decoding and audio.

use std::io::{self, Read, Seek, SeekFrom};
use std::process::Stdio;
use std::sync::{
    Arc,
    atomic::{AtomicBool, AtomicU64, Ordering},
};
use std::time::Duration;

use am_core::backend::{
    BackendError, BackendFuture, OnlineQualityTier, PlaybackBackend, PlaybackInput, PlaybackPlan,
    ResolvePurpose, TrackRequest,
};
use am_core::{AudioQualityPriority, PlaybackError};
use reqwest::Client;
use serde::{Deserialize, Serialize};
use tokio::io::{AsyncBufReadExt, AsyncWriteExt, BufReader};
use tokio::process::{Child, ChildStdin, Command};
use tokio::runtime::Handle;
use tokio::sync::{Mutex, mpsc};

const START_TIMEOUT: Duration = Duration::from_secs(10);
const HELPER_CACHE_LIMIT_BYTES: u64 = 1 << 30;
static CACHE_TEMP_SEQUENCE: AtomicU64 = AtomicU64::new(0);

#[derive(Debug, thiserror::Error)]
pub enum AmhelperError {
    #[error("amhelper executable could not start: {0}")]
    Spawn(#[from] std::io::Error),
    #[error("amhelper startup timed out")]
    StartupTimeout,
    #[error("amhelper returned an invalid startup handshake")]
    InvalidHandshake,
    #[error("amhelper is unhealthy")]
    Unhealthy,
    #[error("amhelper request failed: {0}")]
    Http(#[from] reqwest::Error),
    #[error("amhelper rejected the track: {0}")]
    Rejected(String),
}

#[derive(Clone)]
pub struct AmhelperBackend {
    inner: Arc<AmhelperInner>,
}

struct AmhelperInner {
    executable: String,
    state_dir: String,
    cache_dir: String,
    client: Client,
    process: Mutex<Option<RunningHelper>>,
}

struct RunningHelper {
    child: Child,
    _stdin: ChildStdin,
    base_url: String,
}

#[derive(Serialize)]
#[serde(rename_all = "camelCase")]
struct HelperConfig<'a> {
    state_dir: &'a str,
    cache: &'a str,
}

#[derive(Deserialize)]
struct Handshake {
    port: u16,
    secret: String,
}

#[derive(Deserialize)]
#[serde(rename_all = "camelCase")]
struct ResolvedTrack {
    codec: String,
    sample_rate: u32,
    bit_depth: u8,
    seconds: Option<f64>,
    #[serde(skip)]
    variants: Vec<OnlineQualityTier>,
}

impl AmhelperBackend {
    pub fn default_backend() -> Result<Self, std::io::Error> {
        let data_dir = am_core::HesperConfig::default_data_dir()?;
        let state_dir = std::env::var_os("HESPER_AMHELPER_STATE_DIR")
            .map(std::path::PathBuf::from)
            .unwrap_or_else(|| data_dir.join("amhelper"));
        let cache_dir = am_core::HesperConfig::default_cache_dir()?.join("amhelper");
        std::fs::create_dir_all(&state_dir)?;
        std::fs::create_dir_all(&cache_dir)?;
        #[cfg(unix)]
        {
            use std::os::unix::fs::PermissionsExt;
            std::fs::set_permissions(&state_dir, std::fs::Permissions::from_mode(0o700))?;
            std::fs::set_permissions(&cache_dir, std::fs::Permissions::from_mode(0o700))?;
        }
        let executable =
            std::env::var("HESPER_AMHELPER_BIN").unwrap_or_else(|_| "amhelper".to_owned());
        Ok(Self::new(
            executable,
            state_dir.to_string_lossy().into_owned(),
            cache_dir.to_string_lossy().into_owned(),
        ))
    }

    pub fn new(
        executable: impl Into<String>,
        state_dir: impl Into<String>,
        cache_dir: impl Into<String>,
    ) -> Self {
        Self {
            inner: Arc::new(AmhelperInner {
                executable: executable.into(),
                state_dir: state_dir.into(),
                cache_dir: cache_dir.into(),
                client: Client::builder()
                    .connect_timeout(Duration::from_secs(3))
                    .build()
                    .expect("valid reqwest client configuration"),
                process: Mutex::new(None),
            }),
        }
    }

    async fn ensure_helper(&self) -> Result<String, AmhelperError> {
        let mut process = self.inner.process.lock().await;
        if let Some(running) = process.as_mut() {
            if running.child.try_wait()?.is_none()
                && tokio::time::timeout(
                    Duration::from_secs(2),
                    self.inner
                        .client
                        .get(format!("{}/health", running.base_url))
                        .send(),
                )
                .await
                .is_ok_and(|result| result.is_ok_and(|response| response.status().is_success()))
            {
                return Ok(running.base_url.clone());
            }
            let _ = running.child.kill().await;
            let _ = running.child.wait().await;
            *process = None;
        }

        let mut child = Command::new(&self.inner.executable)
            .stdin(Stdio::piped())
            .stdout(Stdio::piped())
            .stderr(Stdio::null())
            .kill_on_drop(true)
            .spawn()?;
        let mut stdin = child.stdin.take().ok_or(AmhelperError::InvalidHandshake)?;
        let stdout = child.stdout.take().ok_or(AmhelperError::InvalidHandshake)?;
        let config = serde_json::to_vec(&HelperConfig {
            state_dir: &self.inner.state_dir,
            cache: &self.inner.cache_dir,
        })
        .map_err(|_| AmhelperError::InvalidHandshake)?;
        stdin.write_all(&config).await?;
        stdin.write_all(b"\n").await?;
        stdin.flush().await?;

        let mut line = String::new();
        let read = tokio::time::timeout(START_TIMEOUT, BufReader::new(stdout).read_line(&mut line))
            .await
            .map_err(|_| AmhelperError::StartupTimeout)??;
        if read == 0 {
            return Err(AmhelperError::InvalidHandshake);
        }
        let handshake: Handshake =
            serde_json::from_str(&line).map_err(|_| AmhelperError::InvalidHandshake)?;
        if handshake.port == 0
            || handshake.secret.len() != 32
            || !handshake
                .secret
                .bytes()
                .all(|byte| byte.is_ascii_hexdigit())
        {
            return Err(AmhelperError::InvalidHandshake);
        }
        let base_url = format!("http://127.0.0.1:{}/{}", handshake.port, handshake.secret);
        let health = tokio::time::timeout(
            Duration::from_secs(2),
            self.inner.client.get(format!("{base_url}/health")).send(),
        )
        .await
        .map_err(|_| AmhelperError::Unhealthy)?
        .map_err(|error| AmhelperError::Http(error.without_url()))?;
        if !health.status().is_success() {
            return Err(AmhelperError::Unhealthy);
        }
        *process = Some(RunningHelper {
            child,
            _stdin: stdin,
            base_url: base_url.clone(),
        });
        Ok(base_url)
    }

    /// The token endpoint validates that the helper has a native Apple account
    /// session without moving its credentials into Hesper.
    pub async fn has_session(&self) -> Result<bool, AmhelperError> {
        let base_url = self.ensure_helper().await?;
        let response = tokio::time::timeout(
            Duration::from_secs(3),
            self.inner.client.get(format!("{base_url}/token")).send(),
        )
        .await
        .map_err(|_| AmhelperError::Unhealthy)?
        .map_err(|error| AmhelperError::Http(error.without_url()))?;
        Ok(response.status().is_success())
    }

    /// Open the helper's continuous FairPlay-decrypted CMAF stream for a live
    /// station. The returned reader blocks while the station is broadcasting.
    pub fn open_radio_reader(
        &self,
        station_id: &str,
        storefront: &str,
        cancel: Arc<AtomicBool>,
    ) -> Result<Box<dyn am_core::backend::PlaybackReader>, PlaybackError> {
        if station_id.is_empty()
            || !station_id
                .bytes()
                .all(|byte| byte.is_ascii_alphanumeric() || b"._-".contains(&byte))
        {
            return Err(PlaybackError::AudioFailure("直播电台 ID 无效".to_owned()));
        }
        let inner = self.inner.clone();
        let runtime = Handle::current();
        let station_id = station_id.to_owned();
        let storefront = storefront.to_owned();
        runtime.block_on(async move {
            let base_url = self
                .ensure_helper()
                .await
                .map_err(|error| PlaybackError::AudioFailure(error.to_string()))?;
            let mut url = reqwest::Url::parse(&format!("{base_url}/radio/{station_id}.m4a"))
                .map_err(|_| PlaybackError::AudioFailure("直播电台地址无效".to_owned()))?;
            url.query_pairs_mut().append_pair("storefront", &storefront);
            open_stream_reader(inner, url.to_string(), cancel).await
        })
    }

    async fn resolve_track(
        &self,
        id: &str,
        quality: AudioQualityPriority,
        ahead: bool,
    ) -> Result<(String, ResolvedTrack), AmhelperError> {
        if id.is_empty() || !id.bytes().all(|byte| byte.is_ascii_digit()) {
            return Err(AmhelperError::Rejected(
                "track ID must be a numeric catalog ID".to_owned(),
            ));
        }
        let base_url = self.ensure_helper().await?;
        let (kind, max_rate, max_bits) = match quality {
            AudioQualityPriority::DolbyAtmos => ("ec3", 48_000, 24),
            AudioQualityPriority::HiResLossless => ("alac", 192_000, 24),
            AudioQualityPriority::Lossless48k => ("alac", 48_000, 24),
            AudioQualityPriority::HighQualityAac => ("aac", 48_000, 24),
        };
        let response = self
            .inner
            .client
            .get(format!(
                "{base_url}/prepare/{id}?kind={kind}&maxRate={max_rate}&maxBits={max_bits}&ahead={}",
                if ahead { 1 } else { 0 }
            ))
            .send()
            .await
            .map_err(|error| AmhelperError::Http(error.without_url()))?;
        if !response.status().is_success() {
            return Err(AmhelperError::Rejected(format!(
                "HTTP {}",
                response.status()
            )));
        }
        let mut track = response
            .json::<ResolvedTrack>()
            .await
            .map_err(|error| AmhelperError::Http(error.without_url()))?;
        track.variants = self.probe_variants(&base_url, id).await;
        let selected = resolved_tier(&track);
        if !track.variants.contains(&selected) {
            track.variants.push(selected);
        }
        Ok((base_url, track))
    }

    async fn probe_variants(&self, base_url: &str, id: &str) -> Vec<OnlineQualityTier> {
        let (atmos, hires, lossless, aac) = tokio::join!(
            self.probe_variant(base_url, id, "ec3", 48_000),
            self.probe_variant(base_url, id, "alac", 192_000),
            self.probe_variant(base_url, id, "alac", 48_000),
            self.probe_variant(base_url, id, "aac", 48_000),
        );
        [atmos, hires, lossless, aac]
            .into_iter()
            .flatten()
            .collect()
    }

    async fn probe_variant(
        &self,
        base_url: &str,
        id: &str,
        kind: &str,
        max_rate: u32,
    ) -> Option<OnlineQualityTier> {
        let url = format!("{base_url}/find/{id}?kind={kind}&maxRate={max_rate}&maxBits=24");
        let response = self
            .inner
            .client
            .get(url)
            .timeout(Duration::from_secs(3))
            .send()
            .await
            .ok()?;
        if !response.status().is_success() {
            return None;
        }
        let track = response.json::<ResolvedTrack>().await.ok()?;
        let tier = resolved_tier(&track);
        (tier.priority() == probe_priority(kind, max_rate)).then_some(tier)
    }

    fn make_plan(
        &self,
        id: &str,
        base_url: String,
        track: ResolvedTrack,
        _quality: AudioQualityPriority,
    ) -> Arc<PlaybackPlan> {
        let tier = resolved_tier(&track);
        let (kind, max_rate, max_bits) = match _quality {
            AudioQualityPriority::DolbyAtmos => ("ec3", 48_000, 24),
            AudioQualityPriority::HiResLossless => ("alac", 192_000, 24),
            AudioQualityPriority::Lossless48k => ("alac", 48_000, 24),
            AudioQualityPriority::HighQualityAac => ("aac", 48_000, 24),
        };
        let inner = self.inner.clone();
        let runtime = Handle::current();
        let id = id.to_owned();
        let duration_ms = track
            .seconds
            .unwrap_or_default()
            .max(0.0)
            .mul_add(1000.0, 0.0) as u64;
        let variants = track.variants;
        let cache_dir = std::path::PathBuf::from(&self.inner.cache_dir);
        let cache_name = format!("{id}-{kind}-{max_rate}-{max_bits}.m4a");
        Arc::new(PlaybackPlan {
            id: id.clone(),
            title: None,
            artist: None,
            album: None,
            quality_tier: tier,
            variants,
            input_at: Box::new(move |target_ms| {
                let target_ms = if duration_ms == 0 {
                    target_ms
                } else {
                    target_ms.min(duration_ms.saturating_sub(1))
                };
                let inner = inner.clone();
                let runtime = runtime.clone();
                let base_url = base_url.clone();
                let id = id.clone();
                let kind = kind;
                let max_rate = max_rate;
                let max_bits = max_bits;
                let cache_path = cache_dir.join(&cache_name);
                let start_pts_ms = 0;
                PlaybackInput::new(
                    start_pts_ms,
                    target_ms,
                    Box::new(move |cancel| {
                        if cancel.load(Ordering::Acquire) {
                            return Err(PlaybackError::AudioFailure("stream cancelled".into()));
                        }
                        // /song has no Range or timestamp offset. Keep the first
                        // stream forward-only for fast startup, then use its
                        // complete local copy for subsequent random-access seeks.
                        if let Ok(file) = std::fs::File::open(&cache_path)
                            && file.metadata().is_ok_and(|m| m.is_file() && m.len() > 0)
                        {
                            return Ok(Box::new(file) as Box<dyn am_core::backend::PlaybackReader>);
                        }
                        let request_inner = inner.clone();
                        let request_url = format!(
                            "{base_url}/song/{id}.m4a?kind={kind}&maxRate={max_rate}&maxBits={max_bits}"
                        );
                        let (sender, receiver) = mpsc::channel(4);
                        runtime.block_on(async move {
                            let response =
                                request_inner.client.get(request_url).send().await.map_err(
                                    |error| {
                                        PlaybackError::AudioFailure(error.without_url().to_string())
                                    },
                                )?;
                            if !response.status().is_success() {
                                return Err(PlaybackError::AudioFailure(format!(
                                    "amhelper stream HTTP {}",
                                    response.status()
                                )));
                            }
                            let mut bytes = response.bytes_stream();
                            let temp_path = cache_path.with_extension(format!(
                                "m4a.part-{}-{}",
                                std::process::id(),
                                CACHE_TEMP_SEQUENCE.fetch_add(1, Ordering::Relaxed)
                            ));
                            tokio::spawn(async move {
                                use futures_util::StreamExt;
                                use tokio::io::AsyncWriteExt;
                                let mut file = create_private_cache_file(&temp_path).await.ok();
                                let created = file.is_some();
                                let mut size = 0u64;
                                while let Some(chunk) = bytes.next().await {
                                    let chunk = match chunk {
                                        Ok(chunk) => chunk,
                                        Err(error) => {
                                            let _ = sender
                                                .send(Err(error.without_url().to_string()))
                                                .await;
                                            file = None;
                                            break;
                                        }
                                    };
                                    // A seek may drop the reader while the cache is filling.
                                    let reader_closed =
                                        sender.send(Ok(chunk.to_vec())).await.is_err();
                                    size = size.saturating_add(chunk.len() as u64);
                                    if let Some(cache) = &mut file
                                        && (size > HELPER_CACHE_LIMIT_BYTES
                                            || cache.write_all(&chunk).await.is_err())
                                    {
                                        file = None;
                                    }
                                    if reader_closed && file.is_none() {
                                        break;
                                    }
                                }
                                if let Some(mut cache) = file
                                    && size > 0
                                    && cache.flush().await.is_ok()
                                    && tokio::fs::rename(&temp_path, &cache_path).await.is_ok()
                                {
                                    evict_helper_cache(
                                        cache_path.parent().unwrap_or(&cache_path),
                                        &cache_path,
                                    );
                                } else if created {
                                    let _ = tokio::fs::remove_file(&temp_path).await;
                                }
                            });
                            Ok::<(), PlaybackError>(())
                        })?;
                        Ok(Box::new(HelperStreamReader {
                            receiver,
                            pending: Vec::new(),
                            offset: 0,
                            position: 0,
                            cancel,
                        })
                            as Box<dyn am_core::backend::PlaybackReader>)
                    }),
                )
            }),
        })
    }
}

async fn create_private_cache_file(path: &std::path::Path) -> io::Result<tokio::fs::File> {
    if let Some(parent) = path.parent() {
        tokio::fs::create_dir_all(parent).await?;
    }
    let mut options = tokio::fs::OpenOptions::new();
    options.write(true).create_new(true);
    #[cfg(unix)]
    options.mode(0o600);
    options.open(path).await
}

fn evict_helper_cache(cache_dir: &std::path::Path, keep: &std::path::Path) {
    let mut files = std::fs::read_dir(cache_dir)
        .into_iter()
        .flatten()
        .flatten()
        .filter_map(|entry| {
            let path = entry.path();
            let name = path.file_name()?.to_str()?;
            if !name.ends_with(".m4a") || path == keep {
                return None;
            }
            let metadata = entry.metadata().ok()?;
            metadata
                .is_file()
                .then_some((path, metadata.len(), metadata.modified().ok()))
        })
        .collect::<Vec<_>>();
    let kept_bytes = keep.metadata().map_or(0, |m| m.len());
    let mut total_bytes = kept_bytes + files.iter().map(|(_, len, _)| *len).sum::<u64>();
    files.sort_by_key(|(_, _, modified)| *modified);
    for (path, len, _) in files {
        if total_bytes <= HELPER_CACHE_LIMIT_BYTES {
            break;
        }
        if std::fs::remove_file(path).is_ok() {
            total_bytes = total_bytes.saturating_sub(len);
        }
    }
}

fn resolved_tier(track: &ResolvedTrack) -> OnlineQualityTier {
    match track.codec.to_ascii_lowercase().as_str() {
        "ec3" | "eac3" => OnlineQualityTier::DolbyAtmosEac3 { channels: 0 },
        "alac" if track.sample_rate > 48_000 => OnlineQualityTier::HiResAlac {
            sample_rate_hz: track.sample_rate,
            bit_depth: track.bit_depth,
        },
        "alac" => OnlineQualityTier::LosslessAlac {
            sample_rate_hz: track.sample_rate,
            bit_depth: track.bit_depth,
        },
        _ => OnlineQualityTier::Aac256Fallback,
    }
}

fn probe_priority(kind: &str, max_rate: u32) -> AudioQualityPriority {
    match kind {
        "ec3" => AudioQualityPriority::DolbyAtmos,
        "alac" if max_rate > 48_000 => AudioQualityPriority::HiResLossless,
        "alac" => AudioQualityPriority::Lossless48k,
        _ => AudioQualityPriority::HighQualityAac,
    }
}

struct HelperStreamReader {
    receiver: mpsc::Receiver<Result<Vec<u8>, String>>,
    pending: Vec<u8>,
    offset: usize,
    position: u64,
    cancel: Arc<AtomicBool>,
}

async fn open_stream_reader(
    inner: Arc<AmhelperInner>,
    url: String,
    cancel: Arc<AtomicBool>,
) -> Result<Box<dyn am_core::backend::PlaybackReader>, PlaybackError> {
    let response = inner
        .client
        .get(url)
        .send()
        .await
        .map_err(|error| PlaybackError::AudioFailure(error.without_url().to_string()))?;
    if !response.status().is_success() {
        return Err(PlaybackError::AudioFailure(format!(
            "amhelper radio stream HTTP {}",
            response.status()
        )));
    }
    let mut bytes = response.bytes_stream();
    let (sender, receiver) = mpsc::channel(4);
    tokio::spawn(async move {
        use futures_util::StreamExt;
        while let Some(chunk) = bytes.next().await {
            match chunk {
                Ok(chunk) if sender.send(Ok(chunk.to_vec())).await.is_ok() => {}
                Ok(_) => break,
                Err(error) => {
                    let _ = sender.send(Err(error.without_url().to_string())).await;
                    break;
                }
            }
        }
    });
    Ok(Box::new(HelperStreamReader {
        receiver,
        pending: Vec::new(),
        offset: 0,
        position: 0,
        cancel,
    }))
}

impl Read for HelperStreamReader {
    fn read(&mut self, output: &mut [u8]) -> io::Result<usize> {
        if output.is_empty() {
            return Ok(0);
        }
        while self.offset == self.pending.len() {
            if self.cancel.load(std::sync::atomic::Ordering::Acquire) {
                return Err(io::Error::new(
                    io::ErrorKind::Interrupted,
                    "stream cancelled",
                ));
            }
            match self.receiver.try_recv() {
                Ok(Ok(chunk)) => {
                    self.pending = chunk;
                    self.offset = 0;
                }
                Ok(Err(error)) => return Err(io::Error::other(error)),
                Err(mpsc::error::TryRecvError::Disconnected) => return Ok(0),
                Err(mpsc::error::TryRecvError::Empty) => {
                    std::thread::sleep(Duration::from_millis(10))
                }
            }
        }
        let count = output.len().min(self.pending.len() - self.offset);
        output[..count].copy_from_slice(&self.pending[self.offset..self.offset + count]);
        self.offset += count;
        self.position = self.position.saturating_add(count as u64);
        Ok(count)
    }
}

impl Seek for HelperStreamReader {
    fn seek(&mut self, from: SeekFrom) -> io::Result<u64> {
        match from {
            SeekFrom::Current(0) => Ok(self.position),
            SeekFrom::Start(0) => Err(io::Error::new(
                io::ErrorKind::Unsupported,
                "amhelper stream is forward-only",
            )),
            SeekFrom::End(_) | SeekFrom::Current(_) | SeekFrom::Start(_) => Err(io::Error::new(
                io::ErrorKind::Unsupported,
                "amhelper stream is forward-only",
            )),
        }
    }
}

impl PlaybackBackend for AmhelperBackend {
    fn resolve<'a>(
        &'a self,
        request: TrackRequest<'a>,
        _purpose: ResolvePurpose,
    ) -> BackendFuture<'a, Result<Arc<PlaybackPlan>, BackendError>> {
        Box::pin(async move {
            let (base_url, track) = self
                .resolve_track(request.id, request.quality, false)
                .await
                .map_err(|error| BackendError::Unavailable(error.to_string()))?;
            Ok(self.make_plan(request.id, base_url, track, request.quality))
        })
    }

    fn prefetch<'a>(
        &'a self,
        request: TrackRequest<'a>,
        _remaining_ms: u64,
    ) -> BackendFuture<'a, Option<Arc<PlaybackPlan>>> {
        Box::pin(async move {
            let (base_url, track) = self
                .resolve_track(request.id, request.quality, true)
                .await
                .ok()?;
            Some(self.make_plan(request.id, base_url, track, request.quality))
        })
    }

    fn invalidate<'a>(&'a self, _id: &'a str) -> BackendFuture<'a, ()> {
        Box::pin(async {})
    }
}

#[cfg(all(test, unix))]
mod xdg_path_tests {
    #[test]
    fn default_helper_cache_is_separate_from_persistent_state() {
        let state_dir = am_core::HesperConfig::default_data_dir()
            .expect("XDG data directory")
            .join("amhelper");
        let cache_dir = am_core::HesperConfig::default_cache_dir()
            .expect("XDG cache directory")
            .join("amhelper");
        assert_ne!(cache_dir, state_dir.join("cache"));
        assert!(cache_dir.ends_with("hesper/amhelper"));
    }
}

#[cfg(test)]
mod quality_tests {
    use super::*;

    #[test]
    fn maps_helper_find_results_to_quality_tiers() {
        let alac_hires = ResolvedTrack {
            codec: "alac".into(),
            sample_rate: 96_000,
            bit_depth: 24,
            seconds: None,
            variants: Vec::new(),
        };
        assert_eq!(
            resolved_tier(&alac_hires),
            OnlineQualityTier::HiResAlac {
                sample_rate_hz: 96_000,
                bit_depth: 24,
            }
        );
        let atmos = ResolvedTrack {
            codec: "eac3".into(),
            sample_rate: 48_000,
            bit_depth: 24,
            seconds: None,
            variants: Vec::new(),
        };
        assert_eq!(
            resolved_tier(&atmos),
            OnlineQualityTier::DolbyAtmosEac3 { channels: 0 }
        );
        assert_eq!(
            probe_priority("alac", 48_000),
            AudioQualityPriority::Lossless48k
        );
    }
}

#[cfg(all(test, unix))]
mod tests {
    use super::*;
    use std::os::unix::fs::PermissionsExt;

    #[tokio::test]
    async fn mock_helper_resolves_and_streams_over_loopback() {
        let root = std::env::temp_dir().join(format!(
            "hesper-amhelper-test-{}-{}",
            std::process::id(),
            std::time::SystemTime::now()
                .duration_since(std::time::UNIX_EPOCH)
                .expect("clock")
                .as_nanos()
        ));
        std::fs::create_dir_all(&root).expect("temp dir");
        let py_path = root.join("mock_helper.py");
        std::fs::write(
            &py_path,
            r#"import http.server, json, socketserver, sys, time
sys.stdin.readline()
class Handler(http.server.BaseHTTPRequestHandler):
 def do_GET(self):
  if self.path.endswith('/health'):
   self.send_response(200); self.end_headers(); self.wfile.write(b'ok'); return
  if self.path.endswith('/token'):
   self.send_response(200); self.end_headers(); self.wfile.write(b'{"token":"test-only"}'); return
  if '/prepare/' in self.path:
   body=json.dumps({'codec':'alac','sampleRate':96000,'bitDepth':24,'seconds':12}).encode()
   self.send_response(200); self.send_header('Content-Length',str(len(body))); self.end_headers(); self.wfile.write(body); return
  if '/find/' in self.path:
   query=self.path.split('?',1)[1]
   kind=[part[5:] for part in query.split('&') if part.startswith('kind=')][0]
   rate=[int(part[8:]) for part in query.split('&') if part.startswith('maxRate=')][0]
   codec={'ec3':'eac3','alac':'alac','aac':'aac'}[kind]
   sample_rate=96000 if kind == 'alac' and rate > 48000 else 48000
   body=json.dumps({'codec':codec,'sampleRate':sample_rate,'bitDepth':24,'seconds':12}).encode()
   self.send_response(200); self.send_header('Content-Length',str(len(body))); self.end_headers(); self.wfile.write(body); return
  if '/song/' in self.path:
   body=b'ftyp-moof-mdat-stream'
   self.send_response(200); self.send_header('Content-Length',str(len(body))); self.end_headers()
   self.wfile.write(body[:5]); self.wfile.flush(); time.sleep(0.1)
   self.wfile.write(body[5:]); self.wfile.flush(); return
  if '/radio/' in self.path:
   body=b'ftyp-moof-mdat-live'
   self.send_response(200); self.send_header('Content-Length',str(len(body))); self.end_headers()
   self.wfile.write(body); self.wfile.flush(); return
  self.send_response(404); self.end_headers()
 def log_message(self,*args): pass
server=socketserver.TCPServer(('127.0.0.1',0),Handler)
print(json.dumps({'port':server.server_address[1],'secret':'0123456789abcdef0123456789abcdef'}),flush=True)
server.serve_forever()
"#,
        )
        .expect("mock helper script");
        let launcher = root.join("mock-helper");
        std::fs::write(
            &launcher,
            format!("#!/bin/sh\nexec python3 '{}'\n", py_path.display()),
        )
        .expect("launcher");
        let mut permissions = std::fs::metadata(&launcher)
            .expect("metadata")
            .permissions();
        permissions.set_mode(0o700);
        std::fs::set_permissions(&launcher, permissions).expect("permissions");

        let backend = AmhelperBackend::new(
            launcher.to_string_lossy(),
            root.join("state").to_string_lossy(),
            root.join("cache").to_string_lossy(),
        );
        assert!(backend.has_session().await.expect("mock token probe"));
        let (base_url, track) = backend
            .resolve_track("12345", AudioQualityPriority::HiResLossless, false)
            .await
            .expect("mock prepare request");
        assert_eq!(track.codec, "alac");
        assert_eq!(track.sample_rate, 96_000);
        assert_eq!(track.variants.len(), 4);
        assert!(track.variants.contains(&OnlineQualityTier::HiResAlac {
            sample_rate_hz: 96_000,
            bit_depth: 24,
        }));
        assert!(track.variants.contains(&OnlineQualityTier::LosslessAlac {
            sample_rate_hz: 48_000,
            bit_depth: 24,
        }));
        assert!(
            track
                .variants
                .contains(&OnlineQualityTier::DolbyAtmosEac3 { channels: 0 })
        );
        assert!(track.variants.contains(&OnlineQualityTier::Aac256Fallback));
        assert!(base_url.starts_with("http://127.0.0.1:"));

        let radio_backend = backend.clone();
        let radio = tokio::task::spawn_blocking(move || {
            let mut reader = radio_backend
                .open_radio_reader("ra.1", "us", Arc::new(AtomicBool::new(false)))
                .expect("mock radio stream");
            let mut bytes = Vec::new();
            reader.read_to_end(&mut bytes).expect("read radio stream");
            bytes
        })
        .await
        .expect("radio blocking worker");
        assert_eq!(radio, b"ftyp-moof-mdat-live");

        let plan = backend.make_plan(
            "12345",
            base_url,
            track,
            AudioQualityPriority::HiResLossless,
        );
        let input = (plan.input_at)(2_000);
        assert_eq!(input.start_pts_ms, 0);
        assert_eq!(input.post_open_seek_ms, Some(2_000));
        let cache_file = root.join("cache/12345-alac-192000-24.m4a");
        let first_read_cache_file = cache_file.clone();
        let opened = tokio::task::spawn_blocking(move || {
            let cancel = Arc::new(AtomicBool::new(false));
            let mut reader = (input.open)(cancel).expect("mock stream");
            let mut first_bytes = [0; 5];
            reader
                .read_exact(&mut first_bytes)
                .expect("first stream bytes");
            assert_eq!(&first_bytes, b"ftyp-");
            assert!(!first_read_cache_file.exists());
            let mut bytes = first_bytes.to_vec();
            reader.read_to_end(&mut bytes).expect("read stream");
            bytes
        })
        .await
        .expect("blocking worker");
        assert_eq!(opened, b"ftyp-moof-mdat-stream");
        assert_eq!(
            std::fs::read(&cache_file).expect("completed stream cache"),
            opened
        );

        let cached_input = (plan.input_at)(2_000);
        let cached_bytes = tokio::task::spawn_blocking(move || {
            let cancel = Arc::new(AtomicBool::new(false));
            let mut reader = (cached_input.open)(cancel).expect("cached stream");
            assert_eq!(reader.seek(SeekFrom::End(0)).expect("cached length"), 21);
            reader.seek(SeekFrom::Start(5)).expect("random access");
            let mut bytes = [0; 5];
            reader.read_exact(&mut bytes).expect("cached read");
            bytes
        })
        .await
        .expect("cached reader worker");
        assert_eq!(&cached_bytes, b"moof-");

        drop(backend);
        let _ = std::fs::remove_dir_all(root);
    }
}
