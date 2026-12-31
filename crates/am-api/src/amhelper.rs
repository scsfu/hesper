//! Out-of-process amhelper playback adapter. The helper owns Apple session,
//! rendition selection and FairPlay transport. Hesper owns decoding and audio.

use std::io::{self, Read, Seek, SeekFrom};
use std::process::Stdio;
use std::sync::{Arc, atomic::AtomicBool};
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
}

impl AmhelperBackend {
    pub fn default_backend() -> Result<Self, std::io::Error> {
        let data_dir = am_core::HesperConfig::default_data_dir()?;
        let state_dir = std::env::var_os("HESPER_AMHELPER_STATE_DIR")
            .map(std::path::PathBuf::from)
            .unwrap_or_else(|| data_dir.join("amhelper"));
        let cache_dir = state_dir.join("cache");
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
        let track = response
            .json::<ResolvedTrack>()
            .await
            .map_err(|error| AmhelperError::Http(error.without_url()))?;
        Ok((base_url, track))
    }

    fn make_plan(
        &self,
        id: &str,
        base_url: String,
        track: ResolvedTrack,
        _quality: AudioQualityPriority,
    ) -> Arc<PlaybackPlan> {
        let tier = match track.codec.to_ascii_lowercase().as_str() {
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
        };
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
        let variants = vec![tier];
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
                let start_pts_ms = 0;
                PlaybackInput::new(
                    start_pts_ms,
                    target_ms,
                    Box::new(move |cancel| {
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
                            tokio::spawn(async move {
                                use futures_util::StreamExt;
                                while let Some(chunk) = bytes.next().await {
                                    match chunk {
                                        Ok(chunk)
                                            if sender.send(Ok(chunk.to_vec())).await.is_ok() => {}
                                        Ok(_) => break,
                                        Err(error) => {
                                            let _ = sender
                                                .send(Err(error.without_url().to_string()))
                                                .await;
                                            break;
                                        }
                                    }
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

struct HelperStreamReader {
    receiver: mpsc::Receiver<Result<Vec<u8>, String>>,
    pending: Vec<u8>,
    offset: usize,
    position: u64,
    cancel: Arc<AtomicBool>,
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
            r#"import http.server, json, socketserver, sys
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
  if '/song/' in self.path:
   body=b'ftyp-moof-mdat-stream'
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
        assert!(base_url.starts_with("http://127.0.0.1:"));

        let plan = backend.make_plan(
            "12345",
            base_url,
            track,
            AudioQualityPriority::HiResLossless,
        );
        let input = (plan.input_at)(2_000);
        assert_eq!(input.start_pts_ms, 0);
        assert_eq!(input.post_open_seek_ms, Some(2_000));
        let opened = tokio::task::spawn_blocking(move || {
            let cancel = Arc::new(AtomicBool::new(false));
            let mut reader = (input.open)(cancel).expect("mock stream");
            let mut bytes = Vec::new();
            reader.read_to_end(&mut bytes).expect("read stream");
            bytes
        })
        .await
        .expect("blocking worker");
        assert_eq!(opened, b"ftyp-moof-mdat-stream");

        drop(backend);
        let _ = std::fs::remove_dir_all(root);
    }
}
