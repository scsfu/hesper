#[cfg(feature = "online")]
use std::collections::HashMap;
#[cfg(feature = "online")]
use std::path::PathBuf;
#[cfg(feature = "online")]
use std::sync::Arc;

#[cfg(feature = "online")]
use am_api::amp::AmpClient;
#[cfg(feature = "online")]
use am_api::auth::KeyringStore;
#[cfg(feature = "online")]
use am_core::XdgCacheStore;
#[cfg(feature = "online")]
use am_ui::window::{MotionRequest, MotionSource, motion_bucket};
use am_ui::{HesperWindow, PalettePair};
#[cfg(feature = "online")]
use am_ui::{decode_thumbnail_rgba_with_palette, palette::extract_playback_artwork};
use gtk4::{gdk, glib, prelude::*};
#[cfg(feature = "online")]
use tracing::warn;

#[cfg(feature = "online")]
use crate::mpris::MprisUpdate;

#[cfg(feature = "online")]
use super::cache::push_cache_summary;
#[cfg(feature = "online")]
use super::types::{QueueTrack, UiUpdate};

/// One transfer to GTK per pending UI request. Installation releases the
/// slot in the window and hands the pixel allocation to GdkMemoryTexture.
pub(super) struct DetailArtwork {
    url: String,
    target_px: u32,
    pub(super) image: am_ui::DecodedRgbaImage,
    pub(super) palette: Option<PalettePair>,
}

impl DetailArtwork {
    fn install(self, win: &HesperWindow) {
        let image = self.image;
        let texture: gdk::Texture = gdk::MemoryTexture::new(
            image.width as i32,
            image.height as i32,
            gdk::MemoryFormat::R8g8b8a8,
            &glib::Bytes::from_owned(image.pixels),
            image.width as usize * 4,
        )
        .upcast();
        win.set_artwork_thumbnail_with_luminance(
            &self.url,
            self.target_px,
            &texture,
            image.luminance,
        );
        if let Some(palette) = self.palette {
            win.set_detail_artwork_palette(&self.url, palette);
        }
    }
}

/// 封面纹理主线程分帧回灌限流器：
/// - 高分辨率详情/Hero 封面（`target_px >= 600`）优先即时注入；
/// - 曲目行小缩略图突发批次按每帧最多 `THUMBNAIL_INSTALLS_PER_FRAME` 张平滑注入，避免冷加载大歌单时单帧涌入几十张 GPU 纹理造成掉帧。
const THUMBNAIL_INSTALLS_PER_FRAME: usize = 4;

#[derive(Clone)]
pub(super) struct ThumbnailInstallPacer {
    win: glib::WeakRef<HesperWindow>,
    state: std::rc::Rc<std::cell::RefCell<ThumbnailInstallQueue>>,
}

#[derive(Default)]
struct ThumbnailInstallQueue {
    pending: std::collections::VecDeque<DetailArtwork>,
    pump_active: bool,
    installed_in_burst: usize,
}

impl ThumbnailInstallPacer {
    pub(super) fn new(win: glib::WeakRef<HesperWindow>) -> Self {
        Self {
            win,
            state: std::rc::Rc::new(std::cell::RefCell::new(ThumbnailInstallQueue::default())),
        }
    }

    pub(super) fn enqueue(&self, art: DetailArtwork, win: &HesperWindow) {
        if art.target_px >= 600 {
            art.install(win);
            return;
        }
        let immediate = {
            let mut q = self.state.borrow_mut();
            if !q.pump_active
                && q.pending.is_empty()
                && q.installed_in_burst < THUMBNAIL_INSTALLS_PER_FRAME
            {
                q.installed_in_burst += 1;
                Some(art)
            } else {
                q.pending.push_back(art);
                None
            }
        };
        if let Some(art) = immediate {
            art.install(win);
        }
        self.ensure_pump();
    }

    fn ensure_pump(&self) {
        let mut q = self.state.borrow_mut();
        if q.pump_active {
            return;
        }
        q.pump_active = true;
        let state = std::rc::Rc::clone(&self.state);
        let win_weak = self.win.clone();
        glib::timeout_add_local(std::time::Duration::from_millis(16), move || {
            let Some(win) = win_weak.upgrade() else {
                let mut q = state.borrow_mut();
                q.pending.clear();
                q.pump_active = false;
                q.installed_in_burst = 0;
                return glib::ControlFlow::Break;
            };
            let mut batch = Vec::with_capacity(THUMBNAIL_INSTALLS_PER_FRAME);
            let more = {
                let mut q = state.borrow_mut();
                for _ in 0..THUMBNAIL_INSTALLS_PER_FRAME {
                    if let Some(item) = q.pending.pop_front() {
                        batch.push(item);
                    } else {
                        break;
                    }
                }
                if q.pending.is_empty() {
                    q.pump_active = false;
                    q.installed_in_burst = 0;
                    false
                } else {
                    true
                }
            };
            for item in batch {
                item.install(&win);
            }
            if more {
                glib::ControlFlow::Continue
            } else {
                glib::ControlFlow::Break
            }
        });
    }
}

#[cfg(feature = "online")]
fn sanitize_url_for_log(raw: &str) -> String {
    let base = raw.split(['?', '#']).next().unwrap_or("");
    let Some((scheme, rest)) = base.split_once("://") else {
        return "<invalid-url>".to_string();
    };
    let (authority, path_part) = match rest.split_once('/') {
        Some((auth, path)) => (auth, format!("/{path}")),
        None => (rest, String::new()),
    };
    let host = authority
        .rsplit_once('@')
        .map(|(_, h)| h)
        .unwrap_or(authority);
    if scheme.trim().is_empty() || host.trim().is_empty() {
        return "<invalid-url>".to_string();
    }
    format!("{scheme}://{host}{path_part}")
}

// All resolution buckets for a URL use the same compressed image, including
// the artist portrait and its blurred counterpart. A completed download lives
// only while there are concurrent consumers, never in the detail cache.
#[cfg(feature = "online")]
type ArtworkDownload = tokio::sync::OnceCell<Option<Arc<Vec<u8>>>>;

#[cfg(feature = "online")]
#[derive(Default)]
pub(super) struct ArtworkSources {
    pub(super) store: Option<Arc<XdgCacheStore>>,
    pub(super) motion_album: std::sync::Mutex<Option<AlbumLookup>>,
    pub(super) downloads: std::sync::Mutex<HashMap<String, std::sync::Weak<ArtworkDownload>>>,
}

#[cfg(feature = "online")]
impl ArtworkSources {
    fn download_slot(&self, url: &str) -> Arc<ArtworkDownload> {
        let mut slots = self.downloads.lock().unwrap_or_else(|e| e.into_inner());
        slots.retain(|_, slot| slot.strong_count() > 0);
        let slot = slots.entry(url.to_owned()).or_default();
        slot.upgrade().unwrap_or_else(|| {
            let download = Arc::new(ArtworkDownload::new());
            *slot = Arc::downgrade(&download);
            download
        })
    }

    async fn cached(&self, url: &str) -> Option<Vec<u8>> {
        let store = self.store.clone()?;
        let url = url.to_owned();
        tokio::task::spawn_blocking(move || {
            // Older thumbnail keys stored the original encoded file too.
            store
                .read_artwork(&url)
                .or_else(|| {
                    [600, 160, 800, 640, 96]
                        .into_iter()
                        .find_map(|size| store.read_artwork(&format!("v3:{size}:{url}")))
                })
                .map(|(bytes, _)| bytes)
        })
        .await
        .ok()
        .flatten()
    }

    async fn download(
        &self,
        amp: &AmpClient<KeyringStore>,
        url: &str,
        slot: &ArtworkDownload,
    ) -> Option<Arc<Vec<u8>>> {
        slot.get_or_init(|| async {
            let Ok(bytes) = amp.download_bytes(url).await else {
                warn!("Artwork download failed for {}", sanitize_url_for_log(url));
                return None;
            };
            let bytes = Arc::new(bytes);
            if let Some(store) = self.store.clone() {
                let url = url.to_owned();
                let bytes = Arc::clone(&bytes);
                let _ =
                    tokio::task::spawn_blocking(move || store.write_artwork(&url, &bytes)).await;
            }
            Some(bytes)
        })
        .await
        .clone()
    }

    pub(super) async fn warm(&self, amp: &AmpClient<KeyringStore>, url: Option<&str>) {
        if let Some(url) = url.map(str::trim).filter(|url| !url.is_empty()) {
            let slot = self.download_slot(url);
            if self.cached(url).await.is_none() {
                let _ = self.download(amp, url, &slot).await;
            }
        }
    }

    async fn thumbnail(
        &self,
        amp: &AmpClient<KeyringStore>,
        url: &str,
        target_px: u32,
    ) -> Option<(am_ui::DecodedRgbaImage, Option<PalettePair>)> {
        let slot = self.download_slot(url);
        let decode = move |bytes: Arc<Vec<u8>>| {
            tokio::task::spawn_blocking(move || {
                let tint = matches!(
                    target_px,
                    am_ui::COLLECTION_ARTWORK_PX | am_ui::ARTIST_HERO_THUMBNAIL_PX
                );
                decode_thumbnail_rgba_with_palette(&bytes, target_px, tint)
            })
        };
        if let Some(bytes) = self.cached(url).await
            && let Ok(Some(image)) = decode(Arc::new(bytes)).await
        {
            return Some(image);
        }
        // Missing or undecodable disk entry. Fetch one fresh copy for all sizes.
        decode(self.download(amp, url, &slot).await?)
            .await
            .ok()
            .flatten()
    }
}

#[cfg(feature = "online")]
pub(super) fn spawn_artwork_thumbnail_task(
    amp: Arc<AmpClient<KeyringStore>>,
    sources: Arc<ArtworkSources>,
    url: String,
    target_px: u32,
    ui_tx: async_channel::Sender<UiUpdate>,
) {
    tokio::spawn(async move {
        let update = match sources.thumbnail(&amp, &url, target_px).await {
            Some((image, palette)) => UiUpdate::ThumbnailDecoded(DetailArtwork {
                url,
                target_px,
                image,
                palette,
            }),
            None => UiUpdate::ThumbnailFailed { url, target_px },
        };
        let _ = ui_tx.send(update).await;
    });
}

#[cfg(feature = "online")]
pub(super) fn spawn_artwork_task(
    session_id: u64,
    amp: Arc<AmpClient<KeyringStore>>,
    sf_art: String,
    track: QueueTrack,
    cache_store: Option<Arc<XdgCacheStore>>,
    ui_art: async_channel::Sender<UiUpdate>,
    mpris_upd_tx: async_channel::Sender<MprisUpdate>,
) {
    let tid_art = track.id;
    tokio::spawn(async move {
        let resolved_url = match track.artwork_url {
            Some(url) if !url.trim().is_empty() => Some(url),
            _ if am_core::is_live_track_id(&tid_art) => None,
            _ => {
                let effective_id = if tid_art.chars().all(|c| c.is_ascii_digit()) {
                    tid_art.clone()
                } else {
                    amp.resolve_catalog_song_id(&tid_art)
                        .await
                        .unwrap_or_else(|_| tid_art.clone())
                };
                match amp.fetch_catalog_song(&sf_art, &effective_id).await {
                    Ok(song) => song.artwork_url,
                    Err(e) => {
                        warn!(track_id = %tid_art, catalog_id = %effective_id, error = %e, "补查曲目目录封面 URL 失败");
                        None
                    }
                }
            }
        };
        let Some(url) = resolved_url else {
            let _ = ui_art
                .send(UiUpdate::ArtworkCleared {
                    session_id,
                    track_id: tid_art,
                })
                .await;
            return;
        };

        let cached_art = if let Some(store) = cache_store.as_ref() {
            let st = Arc::clone(store);
            let u = url.clone();
            tokio::task::spawn_blocking(move || st.read_artwork(&u))
                .await
                .ok()
                .flatten()
        } else {
            None
        };

        let mut cache_updated = false;
        let mut downloaded_fresh = false;
        let mut resolved_art: Option<(Vec<u8>, Option<PathBuf>)> = if let Some((bytes, path)) =
            cached_art
        {
            Some((bytes, Some(path)))
        } else {
            match amp.download_bytes(&url).await {
                Ok(bytes) => {
                    downloaded_fresh = true;
                    let local_path = if let Some(store) = cache_store.as_ref() {
                        let st = Arc::clone(store);
                        let u = url.clone();
                        let b = bytes.clone();
                        match tokio::task::spawn_blocking(move || st.write_artwork(&u, &b)).await {
                            Ok(Ok(p)) => {
                                cache_updated = true;
                                Some(p)
                            }
                            _ => None,
                        }
                    } else {
                        None
                    };
                    Some((bytes, local_path))
                }
                Err(e) => {
                    warn!(track_id = %tid_art, error = %e, "封面下载失败");
                    None
                }
            }
        };

        let Some((mut bytes, mut local_path)) = resolved_art.take() else {
            let _ = ui_art
                .send(UiUpdate::ArtworkCleared {
                    session_id,
                    track_id: tid_art,
                })
                .await;
            return;
        };

        let bytes_for_palette = bytes.clone();
        let mut palette_res =
            tokio::task::spawn_blocking(move || extract_playback_artwork(&bytes_for_palette)).await;

        // 若命中磁盘缓存但文件损坏无法解码，丢弃坏缓存并发起一次网络重下刷新
        if !downloaded_fresh
            && !matches!(palette_res, Ok(Ok(_)))
            && let Ok(fresh_bytes) = amp.download_bytes(&url).await
        {
            let fresh_local = if let Some(store) = cache_store.as_ref() {
                let st = Arc::clone(store);
                let u = url.clone();
                let b = fresh_bytes.clone();
                match tokio::task::spawn_blocking(move || st.write_artwork(&u, &b)).await {
                    Ok(Ok(p)) => {
                        cache_updated = true;
                        Some(p)
                    }
                    _ => local_path,
                }
            } else {
                local_path
            };
            bytes = fresh_bytes.clone();
            local_path = fresh_local;
            palette_res =
                tokio::task::spawn_blocking(move || extract_playback_artwork(&fresh_bytes)).await;
        }

        let _ = mpris_upd_tx
            .send(MprisUpdate::TrackArtwork {
                track_id: tid_art.clone(),
                local_path,
                remote_url: Some(url),
            })
            .await;

        let (palette_pair, mesh) = match palette_res {
            Ok(Ok((pair, mesh))) => (pair, Some(mesh)),
            Ok(Err(e)) => {
                warn!(track_id = %tid_art, error = %e, "封面取色失败，回退默认色板但保留封面图渲染");
                (PalettePair::default(), None)
            }
            Err(e) => {
                warn!(track_id = %tid_art, error = %e, "封面取色任务异常，回退默认色板");
                (PalettePair::default(), None)
            }
        };

        // GdkTexture is immutable and thread safe. Keep compressed cover
        // decoding off the same GTK thread that animates both page transitions.
        let texture = tokio::task::spawn_blocking(move || {
            gdk::Texture::from_bytes(&glib::Bytes::from_owned(bytes)).map_err(|e| e.to_string())
        })
        .await
        .unwrap_or_else(|e| Err(e.to_string()));
        let _ = ui_art
            .send(UiUpdate::ArtworkLoaded {
                session_id,
                track_id: tid_art,
                texture,
                palette_pair,
                mesh,
            })
            .await;

        if cache_updated {
            push_cache_summary(cache_store.as_ref(), &ui_art).await;
        }
    });
}

#[cfg(feature = "online")]
pub(super) enum MotionJob {
    Play(MotionRequest),
    Preload { track_id: String, target_px: u32 },
}

#[cfg(feature = "online")]
impl MotionJob {
    pub(super) fn track_id(&self) -> Option<&str> {
        match self {
            Self::Play(MotionRequest {
                source: MotionSource::Lyrics { track_id },
                ..
            })
            | Self::Preload { track_id, .. } => Some(track_id),
            _ => None,
        }
    }
}

/// 只保留当前专辑的短期查询结果，让预热和歌词页共用一次 AMP 请求。
#[cfg(feature = "online")]
pub(super) struct AlbumLookup {
    key: String,
    created: std::time::Instant,
    url: Arc<tokio::sync::OnceCell<Option<String>>>,
}

#[cfg(feature = "online")]
impl ArtworkSources {
    fn motion_url_slot(&self, key: String) -> Arc<tokio::sync::OnceCell<Option<String>>> {
        let mut slot = self.motion_album.lock().unwrap_or_else(|e| e.into_inner());
        if let Some(lookup) = slot.as_ref()
            && lookup.key == key
            && lookup.created.elapsed() < std::time::Duration::from_secs(300)
        {
            return lookup.url.clone();
        }
        let url = Arc::new(tokio::sync::OnceCell::new());
        *slot = Some(AlbumLookup {
            key,
            created: std::time::Instant::now(),
            url: url.clone(),
        });
        url
    }
}

#[cfg(feature = "online")]
fn motion_policy(target_px: u32, hdr: bool) -> am_api::editorial_video::MotionArtworkPolicy {
    use am_api::editorial_video::{MotionArtworkPolicy, MotionCodecs};
    let decoders = am_audio::motion_decoders();
    MotionArtworkPolicy {
        target_px: motion_bucket(target_px),
        hdr,
        supported: MotionCodecs {
            av1: decoders.av1,
            vp9: decoders.vp9,
            hevc: decoders.hevc,
            h264: decoders.h264,
        },
        ..Default::default()
    }
}

/// 预热和播放走同一条下载路径；只有可见的播放请求才申请独占解码许可。
#[cfg(feature = "online")]
pub(super) fn spawn_motion_task(
    job: MotionJob,
    amp: Option<Arc<AmpClient<KeyringStore>>>,
    storefront: String,
    album_id: Option<String>,
    cached_url: Option<String>,
    sources: Arc<ArtworkSources>,
    ui_tx: async_channel::Sender<UiUpdate>,
) {
    static DECODER: tokio::sync::Semaphore = tokio::sync::Semaphore::const_new(1);
    tokio::spawn(async move {
        let (source, policy, playback) = match job {
            MotionJob::Play(request) => {
                let output_hdr = match (request.output_hdr, request.connector) {
                    (None, Some(connector)) => tokio::task::spawn_blocking(move || {
                        super::motion_output::output_is_hdr(&connector)
                    })
                    .await
                    .ok()
                    .flatten(),
                    (state, _) => state,
                };
                tracing::debug!(
                    ?output_hdr,
                    hdr_texture = request.hdr_texture,
                    "motion output"
                );
                (
                    request.source,
                    motion_policy(
                        request.target_px,
                        request.hdr_texture && output_hdr == Some(true),
                    ),
                    Some((request.frames, request.cancel, request.pause)),
                )
            }
            MotionJob::Preload {
                track_id,
                target_px,
            } => (
                MotionSource::Lyrics { track_id },
                motion_policy(target_px, false),
                None,
            ),
        };
        let artist = matches!(source, MotionSource::Artist(_));
        let url = match source {
            MotionSource::Artist(url) | MotionSource::Album(url) => url,
            MotionSource::Lyrics { track_id } => {
                if let Some(url) = cached_url {
                    url
                } else if let Some(amp) = amp {
                    let key = match album_id.as_deref().filter(|id| !id.is_empty()) {
                        Some(id) => format!("{storefront}:album:{id}"),
                        None => format!("{storefront}:track:{track_id}"),
                    };
                    let slot = sources.motion_url_slot(key);
                    match slot
                        .get_or_try_init(|| {
                            amp.fetch_album_motion_artwork(
                                &storefront,
                                &track_id,
                                album_id.as_deref(),
                            )
                        })
                        .await
                    {
                        Ok(Some(url)) => url.clone(),
                        Ok(None) => {
                            tracing::debug!("no album editorialVideo, using static artwork");
                            return;
                        }
                        Err(_) => {
                            tracing::debug!("album lookup failed, using static artwork");
                            return;
                        }
                    }
                } else {
                    tracing::debug!("AMP unavailable, using static artwork");
                    return;
                }
            }
        };
        let mut video = match am_api::motion::load_motion_video(&url, policy).await {
            Ok(video) => video,
            Err(err) => {
                tracing::debug!(error = %err, "motion download failed, using static artwork");
                return;
            }
        };
        let store = sources.store.as_ref();
        let Some((frames, cancel, pause)) = playback.filter(|(frames, _, _)| !frames.is_closed())
        else {
            push_cache_summary(store, &ui_tx).await;
            return;
        };
        loop {
            let permit = tokio::select! {
                biased;
                _ = frames.closed() => return,
                Ok(permit) = DECODER.acquire() => permit,
            };
            let bytes = video.bytes.clone();
            let sender = frames.clone();
            let token = cancel.clone();
            let gate = pause.clone();
            let worker = tokio::task::spawn_blocking(move || {
                let _permit = permit;
                let mut presented = false;
                gate.wait_until_resumed();
                let result = am_audio::decode_motion(bytes, token, |frame| {
                    gate.wait_until_resumed();
                    if sender.is_closed() {
                        return false;
                    }
                    presented = true;
                    sender
                        .send_blocking(am_ui::window::MotionVideoFrame::new(
                            frame.pts,
                            frame.width,
                            frame.height,
                            frame.stride,
                            frame.rgba,
                            artist,
                        ))
                        .is_ok()
                });
                (result, presented)
            });
            push_cache_summary(store, &ui_tx).await;
            let presented = match worker.await {
                Ok((Ok(()), _)) => return,
                Ok((Err(err), presented)) => {
                    tracing::debug!(error = %err, "motion decode failed");
                    presented
                }
                Err(_) => {
                    tracing::debug!("motion worker stopped, using static artwork");
                    return;
                }
            };
            video.evict().await;
            // 已开始播放时不能把帧时间戳回拨到零。仅首帧失败时继续顺延。
            if !presented
                && !frames.is_closed()
                && let Ok(next) = video.next_variant(&url, policy).await
            {
                video = next;
                continue;
            }
            tracing::debug!("no playable motion variant, using static artwork");
            push_cache_summary(store, &ui_tx).await;
            return;
        }
    });
}
