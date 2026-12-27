//! 公开动态封面。只下载一次有限长度的 MP4，循环播放不再访问 CDN。
//! 使用独立的 HTTPS 客户端，绝不把 AMP 请求头发送给变体或分片服务器。

use std::collections::HashMap;
use std::fs::{self, File};
use std::io::{self, Read, Write};
use std::path::{Path, PathBuf};
use std::sync::{
    Arc, LazyLock,
    atomic::{AtomicUsize, Ordering},
};
use std::time::{Duration, SystemTime};

use am_core::XdgCacheStore;
use futures_util::{StreamExt, stream};
use parking_lot::Mutex;
use reqwest::{Client, StatusCode, header};
use sha2::{Digest, Sha256};
use tokio::sync::{Semaphore, watch};
use tokio::task::spawn_blocking;
use url::Url;

use crate::editorial_video::{
    MotionArtworkPolicy, parse_motion_hls_master, rank_motion_video_variants,
};
use crate::stream::{
    KeyDirective, MediaByteRange, normalize_cdn_cache_key, parse_hls_media_playlist,
};

const MAX_VARIANTS: usize = 3;
const CACHE_BUDGET: usize = 128 * 1024 * 1024;
const MAX_PLAYLIST: usize = 1024 * 1024;

#[derive(Debug, Clone, Copy, thiserror::Error)]
pub enum MotionError {
    #[error("动态封面下载失败")]
    Download,
    #[error("动态封面格式不支持或分片不完整")]
    InvalidMedia,
    #[error("动态封面超过体积上限")]
    TooLarge,
}

/// 不保留可能含签名的 URL。
impl From<reqwest::Error> for MotionError {
    fn from(_: reqwest::Error) -> Self {
        Self::Download
    }
}

/// 共享压缩字节，解码失败时只淘汰实际命中的变体。
#[derive(Clone)]
pub struct MotionVideo {
    pub bytes: Arc<Vec<u8>>,
    path: Option<PathBuf>,
    // 从缓存恢复时也保留下一候选位置，避免重复下载解码失败的高顺位变体。
    next: usize,
}

impl MotionVideo {
    /// 容器结构正常但 FFmpeg 无法解码首帧时，继续原有的三档预算。
    pub async fn next_variant(&self, url: &str, policy: MotionArtworkPolicy) -> VideoResult {
        if self.next >= MAX_VARIANTS {
            return Err(MotionError::InvalidMedia);
        }
        load_from(url, policy, self.next).await
    }

    pub async fn evict(&self) {
        if let Some(path) = &self.path {
            let _ = tokio::fs::remove_file(path).await;
        }
    }
}

#[derive(Clone, PartialEq, Eq, Hash)]
enum Flight {
    Request(String, MotionArtworkPolicy, usize),
    Variant(String),
}

type VideoResult = Result<MotionVideo, MotionError>;

/// 同桶共享 Master 查找，不同桶若命中同一变体也只下载一次。
/// 只短暂持锁发布接收端；即使最后一个页面离开，发送端仍负责完成落盘。
#[derive(Default)]
struct MotionLoader {
    flights: Mutex<HashMap<Flight, watch::Receiver<Option<VideoResult>>>>,
    // 进程内仅记住最近选中的路径，切回时省去 Master 请求，不持有视频或签名。
    paths: Mutex<HashMap<Flight, (PathBuf, usize)>>,
    dir: Option<PathBuf>,
}

impl MotionLoader {
    async fn shared(
        self: &Arc<Self>,
        key: Flight,
        work: impl Future<Output = VideoResult> + Send + 'static,
    ) -> VideoResult {
        let mut rx = {
            let mut flights = self.flights.lock();
            if let Some(rx) = flights.get(&key).filter(|rx| rx.has_changed().is_ok()) {
                rx.clone()
            } else {
                let (tx, rx) = watch::channel(None);
                flights.insert(key.clone(), rx.clone());
                let loader = self.clone();
                tokio::spawn(async move {
                    let result = work.await;
                    loader.flights.lock().remove(&key);
                    let _ = tx.send(Some(result));
                });
                rx
            }
        };
        rx.changed().await.map_err(|_| MotionError::Download)?;
        rx.borrow_and_update()
            .clone()
            .ok_or(MotionError::Download)?
    }

    async fn load(
        self: &Arc<Self>,
        http: Client,
        url: String,
        policy: MotionArtworkPolicy,
        start: usize,
    ) -> VideoResult {
        if !policy.should_play_motion() {
            return Err(MotionError::InvalidMedia);
        }
        let master = normalize_cdn_cache_key(&url, None);
        let key = Flight::Request(master.clone(), policy, 0);
        let loader = self.clone();
        self.shared(Flight::Request(master, policy, start), async move {
            let route = loader.paths.lock().get(&key).cloned();
            if let Some((path, next)) = route
                && next > start
                && let Some(mut hit) = cached(Some(path)).await
            {
                hit.next = next;
                return Ok(hit);
            }
            // 快速切歌也只允许有限数量的视频占用网络和压缩数据缓冲。
            static DOWNLOADS: Semaphore = Semaphore::const_new(3);
            let _permit = DOWNLOADS
                .acquire()
                .await
                .map_err(|_| MotionError::Download)?;
            let video = loader.download(&http, &url, policy, start).await?;
            if let Some(path) = &video.path {
                let mut paths = loader.paths.lock();
                if paths.len() >= 256 {
                    paths.clear();
                }
                paths.insert(key, (path.clone(), video.next));
            }
            Ok(video)
        })
        .await
    }

    async fn download(
        self: &Arc<Self>,
        http: &Client,
        url: &str,
        policy: MotionArtworkPolicy,
        start: usize,
    ) -> VideoResult {
        let (base, data) = fetch(http, url, None, &AtomicUsize::new(CACHE_BUDGET)).await?;
        let variants = if data.starts_with(b"#EXTM3U") {
            parse_motion_hls_master(base.as_str(), as_playlist(&data)?)
        } else {
            Vec::new()
        };
        if variants.is_empty() {
            // 直接 MP4 或 Media Playlist 本身就是变体。
            return self.variant(http, url.to_owned(), Some((base, data))).await;
        }

        let mut last = MotionError::InvalidMedia;
        for (index, variant) in rank_motion_video_variants(&variants, policy)
            .into_iter()
            .take(MAX_VARIANTS)
            .enumerate()
            .skip(start)
        {
            match self.variant(http, variant.uri, None).await {
                Ok(mut video) => {
                    video.next = index + 1;
                    return Ok(video);
                }
                Err(error) => {
                    tracing::debug!(candidate = index + 1, %error, "motion variant unavailable");
                    last = error;
                }
            }
        }
        Err(last)
    }

    async fn variant(
        self: &Arc<Self>,
        http: &Client,
        url: String,
        initial: Option<(Url, Vec<u8>)>,
    ) -> VideoResult {
        let normalized = normalize_cdn_cache_key(&url, None);
        let path = self.dir.as_ref().map(|dir| {
            let key = hex::encode(Sha256::digest(normalized.as_bytes()));
            dir.join(format!("{key}.mp4"))
        });
        let http = http.clone();
        self.shared(Flight::Variant(normalized), async move {
            if let Some(video) = cached(path.clone()).await {
                return Ok(video);
            }
            let (base, data) = match initial {
                Some(response) => response,
                None => fetch(&http, &url, None, &AtomicUsize::new(CACHE_BUDGET)).await?,
            };
            let bytes = Arc::new(assemble(&http, base, data).await?);
            if let Some(file) = path.clone() {
                let data = bytes.clone();
                let _ = spawn_blocking(move || cache_video(&file, &data, CACHE_BUDGET)).await;
            }
            Ok(MotionVideo {
                bytes,
                path,
                next: MAX_VARIANTS,
            })
        })
        .await
    }
}

pub async fn load_motion_video(url: &str, policy: MotionArtworkPolicy) -> VideoResult {
    load_from(url, policy, 0).await
}

async fn load_from(url: &str, policy: MotionArtworkPolicy, start: usize) -> VideoResult {
    static LOADER: LazyLock<Arc<MotionLoader>> = LazyLock::new(|| {
        Arc::new(MotionLoader {
            dir: XdgCacheStore::default_xdg()
                .ok()
                .map(|s| s.artwork_dir().join("motion")),
            ..Default::default()
        })
    });
    static HTTP: LazyLock<Result<Client, MotionError>> = LazyLock::new(|| {
        Client::builder()
            .https_only(true)
            .user_agent("Hesper/0.1 (Linux GTK4 Apple Music Client)")
            .connect_timeout(Duration::from_secs(15))
            .read_timeout(Duration::from_secs(30))
            .build()
            .map_err(Into::into)
    });
    LOADER
        .load(HTTP.clone()?, url.to_owned(), policy, start)
        .await
}

async fn cached(path: Option<PathBuf>) -> Option<MotionVideo> {
    let path = path?;
    spawn_blocking(move || {
        let bytes = Arc::new(read_cached(&path).ok()?);
        Some(MotionVideo {
            bytes,
            path: Some(path),
            next: MAX_VARIANTS,
        })
    })
    .await
    .ok()
    .flatten()
}

// 不能只检查 ftyp。错误页面或截断的分片可能拼在有效的 EXT-X-MAP 后面。
fn is_mp4(mut data: &[u8]) -> bool {
    if data.get(4..8) != Some(b"ftyp") {
        return false;
    }
    let (mut moov, mut mdat) = (false, false);
    while !data.is_empty() {
        let Some(header) = data.first_chunk::<8>() else {
            return false;
        };
        let (size, header_len) = match u32::from_be_bytes(header[..4].try_into().unwrap()) {
            0 => (data.len() as u64, 8),
            1 => {
                let Some(extended) = data[8..].first_chunk::<8>() else {
                    return false;
                };
                (u64::from_be_bytes(*extended), 16)
            }
            n => (u64::from(n), 8),
        };
        if size < header_len || size > data.len() as u64 {
            return false;
        }
        moov |= &header[4..] == b"moov" && size > header_len;
        mdat |= &header[4..] == b"mdat" && size > header_len;
        data = &data[size as usize..];
    }
    moov && mdat
}

async fn assemble(http: &Client, base: Url, mut data: Vec<u8>) -> Result<Vec<u8>, MotionError> {
    if data.starts_with(b"#EXTM3U") {
        let playlist = as_playlist(&data)?;
        let media = parse_hls_media_playlist(playlist, base.as_str())
            .map_err(|_| MotionError::InvalidMedia)?;
        if media.segments.len() > 256 || media.segments.iter().any(|s| s.key != KeyDirective::None)
        {
            return Err(MotionError::InvalidMedia);
        }
        data.clear();
        let remaining = AtomicUsize::new(CACHE_BUDGET);
        let init = media
            .init_uri
            .map(|url| (url, media.init_byte_range))
            .into_iter();
        let segments = media.segments.into_iter().map(|s| (s.uri, s.byte_range));
        // buffered 保持输入顺序，包含初始化段在内同时最多四个请求。
        let budget = &remaining;
        let mut parts = stream::iter(init.chain(segments))
            .map(|(url, range)| async move { fetch(http, &url, range.as_ref(), budget).await })
            .buffered(4);
        while let Some(part) = parts.next().await {
            data.extend_from_slice(&part?.1);
        }
    }
    if !is_mp4(&data) {
        return Err(MotionError::InvalidMedia);
    }
    Ok(data)
}

fn as_playlist(data: &[u8]) -> Result<&str, MotionError> {
    if data.len() > MAX_PLAYLIST || !data.starts_with(b"#EXTM3U") {
        return Err(MotionError::InvalidMedia);
    }
    std::str::from_utf8(data).map_err(|_| MotionError::InvalidMedia)
}

/// 分片共用同一体积预算，重定向后以实际响应地址解析相对路径。
async fn fetch(
    http: &Client,
    url: &str,
    range: Option<&MediaByteRange>,
    remaining: &AtomicUsize,
) -> Result<(Url, Vec<u8>), MotionError> {
    let mut request = http.get(url);
    if let Some(range) = range {
        if range.length > remaining.load(Ordering::Relaxed) as u64 {
            return Err(MotionError::TooLarge);
        }
        let last = range
            .length
            .checked_sub(1)
            .and_then(|n| range.offset.checked_add(n))
            .ok_or(MotionError::InvalidMedia)?;
        request = request.header(header::RANGE, format!("bytes={}-{last}", range.offset));
    }
    let mut response = request.send().await?.error_for_status()?;
    if range.is_some() && response.status() != StatusCode::PARTIAL_CONTENT {
        return Err(MotionError::InvalidMedia);
    }
    if response
        .content_length()
        .is_some_and(|len| len > remaining.load(Ordering::Relaxed) as u64)
    {
        return Err(MotionError::TooLarge);
    }
    let mut data = Vec::new();
    while let Some(chunk) = response.chunk().await? {
        remaining
            .try_update(Ordering::Relaxed, Ordering::Relaxed, |n| {
                n.checked_sub(chunk.len())
            })
            .map_err(|_| MotionError::TooLarge)?;
        data.extend_from_slice(&chunk);
    }
    if data.is_empty() || range.is_some_and(|r| r.length != data.len() as u64) {
        return Err(MotionError::InvalidMedia);
    }
    Ok((response.url().clone(), data))
}

fn read_cached(path: &Path) -> io::Result<Vec<u8>> {
    let file = File::open(path)?;
    let mut data = Vec::new();
    (&file)
        .take(CACHE_BUDGET as u64 + 1)
        .read_to_end(&mut data)?;
    if data.len() > CACHE_BUDGET || !is_mp4(&data) {
        return Err(io::ErrorKind::InvalidData.into());
    }
    // mtime 记录最近命中，跨进程重启仍保留 LRU 顺序。
    let _ = file.set_modified(SystemTime::now());
    Ok(data)
}

fn cache_video(path: &Path, data: &[u8], budget: usize) -> io::Result<()> {
    if data.len() > budget {
        return Ok(());
    }
    let dir = path.parent().ok_or(io::ErrorKind::InvalidInput)?;
    fs::create_dir_all(dir)?;
    // 同一目录的淘汰与发布在同一把文件锁内完成。即便上次写入中途退出，
    // 残留的唯一临时文件也会被下次写入回收。
    let lock = File::open(dir)?;
    lock.lock()?;
    let tmp = dir.join("video.tmp");
    let _ = fs::remove_file(&tmp);
    let mut entries = Vec::new();
    let mut total = data.len() as u64;
    for entry in fs::read_dir(dir)? {
        let entry = entry?;
        let candidate = entry.path();
        if candidate == path {
            // 并发重复写入及损坏文件替换只占一份预算。
            fs::remove_file(candidate)?;
        } else if candidate.extension().is_some_and(|ext| ext == "mp4") {
            let meta = entry.metadata()?;
            total = total.saturating_add(meta.len());
            entries.push((meta.modified()?, candidate, meta.len()));
        }
    }
    entries.sort_unstable();
    for (_, old, size) in entries {
        if total <= budget as u64 {
            break;
        }
        fs::remove_file(old)?;
        total -= size;
    }
    let mut file = File::create_new(&tmp)?;
    let result = file.write_all(data).and_then(|()| fs::rename(&tmp, path));
    if result.is_err() {
        let _ = fs::remove_file(tmp);
    }
    result
}

#[cfg(test)]
mod tests {
    use super::*;
    use am_core::config::generate_random_device_id;
    use tokio::io::{AsyncBufReadExt, AsyncWriteExt, BufReader};
    use tokio::net::TcpListener;

    const INIT: &str = "\0\0\0\x0cftypisom\0\0\0\x0cmoovinit";
    const MP4: &str = "\0\0\0\x0cftypisom\0\0\0\x0cmoovinit\0\0\0\x0cmdatdata";

    async fn server() -> (TcpListener, String, Client) {
        let listener = TcpListener::bind("127.0.0.1:0").await.unwrap();
        let url = format!("http://{}/master.m3u8", listener.local_addr().unwrap());
        let client = Client::builder()
            .no_proxy()
            .timeout(Duration::from_secs(5))
            .build()
            .unwrap();
        (listener, url, client)
    }

    async fn request(listener: &TcpListener) -> (tokio::net::TcpStream, String, String) {
        let (mut socket, _) = tokio::time::timeout(Duration::from_secs(5), listener.accept())
            .await
            .unwrap()
            .unwrap();
        let mut lines = BufReader::new(&mut socket).lines();
        let first = lines.next_line().await.unwrap().unwrap();
        let path = first.split_whitespace().nth(1).unwrap().to_owned();
        let mut range = String::new();
        while let Some(line) = lines.next_line().await.unwrap() {
            if line.is_empty() {
                break;
            }
            if let Some(r) = line.to_ascii_lowercase().strip_prefix("range: bytes=") {
                range = r.to_owned();
            }
        }
        (socket, path, range)
    }

    async fn receive(listener: &TcpListener, path: &str) -> (tokio::net::TcpStream, String) {
        let (socket, actual, range) = request(listener).await;
        assert_eq!(actual, path);
        (socket, range)
    }

    async fn reply(mut socket: tokio::net::TcpStream, status: u16, body: &str) {
        let response = format!(
            "HTTP/1.1 {status} Test\r\nContent-Length: {}\r\nConnection: close\r\n\r\n{body}",
            body.len()
        );
        socket.write_all(response.as_bytes()).await.unwrap();
    }

    async fn serve(listener: &TcpListener, path: &str, status: u16, body: &str) {
        let (socket, range) = receive(listener, path).await;
        assert!(range.is_empty());
        reply(socket, status, body).await;
    }

    #[test]
    fn disk_lru_refreshes_hits_and_enforces_total_budget() {
        assert_eq!(CACHE_BUDGET, 128 * 1024 * 1024);
        let store = XdgCacheStore::at(
            std::env::temp_dir().join(format!("hesper-motion-{}", generate_random_device_id())),
        );
        let dir = store.artwork_dir().join("motion");
        let (a, b, c) = (dir.join("a.mp4"), dir.join("b.mp4"), dir.join("c.mp4"));
        let bytes = MP4.as_bytes();
        let budget = 2 * bytes.len();
        for (path, secs) in [(&a, 1), (&b, 2)] {
            cache_video(path, bytes, budget).unwrap();
            File::open(path)
                .unwrap()
                .set_modified(SystemTime::UNIX_EPOCH + Duration::from_secs(secs))
                .unwrap();
        }
        assert_eq!(read_cached(&a).unwrap(), bytes);
        cache_video(&c, bytes, budget).unwrap();
        assert!(a.exists() && c.exists() && !b.exists());
        assert_eq!(store.stats().artwork_bytes, budget as u64);

        cache_video(&c, bytes, budget).unwrap();
        assert!(a.exists(), "replacing a file must not evict another entry");
        let oversized = vec![0; budget + 1];
        cache_video(&b, &oversized, budget).unwrap();
        assert!(!b.exists());
        assert_eq!(store.clear_media_cache().unwrap().artwork_files, 2);
        assert!(!dir.exists());
        fs::remove_dir(store.root_dir()).unwrap();
    }

    #[tokio::test]
    async fn assembles_concurrent_map_and_explicit_then_implicit_ranges_in_order() {
        let master = r#"#EXTM3U
#EXT-X-STREAM-INF:BANDWIDTH=1500,CODECS="hvc1"
other.m3u8
#EXT-X-STREAM-INF:BANDWIDTH=1000,CODECS="avc1.42e01f"
v/index.m3u8
"#;
        let media = r#"#EXTM3U
#EXT-X-MAP:URI="art.mp4",BYTERANGE="24@0"
#EXTINF:1,
#EXT-X-BYTERANGE:12@24
art.mp4
#EXTINF:1,
#EXT-X-BYTERANGE:12
art.mp4
#EXTINF:1,
#EXT-X-BYTERANGE:12
art.mp4
#EXT-X-ENDLIST
"#;
        let (listener, url, http) = server().await;
        let server = tokio::spawn(async move {
            serve(&listener, "/master.m3u8", 200, master).await;
            serve(&listener, "/v/index.m3u8", 200, media).await;
            // 必须同时提交四个请求才能收到第一份响应，服务器按倒序返回。
            let mut sockets = HashMap::new();
            for _ in 0..4 {
                let (socket, range) = receive(&listener, "/v/art.mp4").await;
                sockets.insert(range, socket);
            }
            for (range, body) in [
                ("48-59", "\0\0\0\x0cmdatlast"),
                ("36-47", "\0\0\0\x0cmdatnext"),
                ("24-35", "\0\0\0\x0cmdatdata"),
                ("0-23", INIT),
            ] {
                reply(sockets.remove(range).unwrap(), 206, body).await;
            }
        });
        let video = Arc::new(MotionLoader::default())
            .load(http, url, MotionArtworkPolicy::default(), 0)
            .await
            .unwrap();
        assert_eq!(
            *video.bytes,
            format!("{MP4}\0\0\0\x0cmdatnext\0\0\0\x0cmdatlast").as_bytes()
        );
        server.await.unwrap();
    }

    const MASTER: &str = "#EXTM3U\n#EXT-X-STREAM-INF:BANDWIDTH=1\n1\n#EXT-X-STREAM-INF:BANDWIDTH=2\n2\n#EXT-X-STREAM-INF:BANDWIDTH=3\n3\n#EXT-X-STREAM-INF:BANDWIDTH=4\n4\n";

    #[tokio::test]
    async fn retries_404_then_invalid_segment_and_uses_third_variant() {
        let (listener, url, http) = server().await;
        let server = tokio::spawn(async move {
            serve(&listener, "/master.m3u8", 200, MASTER).await;
            serve(&listener, "/1", 404, "not found").await;
            serve(
                &listener,
                "/2",
                200,
                "#EXTM3U\n#EXT-X-MAP:URI=\"init\"\nbad\n",
            )
            .await;
            // 两个请求可能以任意顺序抵达。
            for _ in 0..2 {
                let (socket, path, _) = request(&listener).await;
                let body = match path.as_str() {
                    "/init" => INIT,
                    "/bad" => "broken fragment",
                    _ => panic!("unexpected request {path}"),
                };
                reply(socket, 200, body).await;
            }
            serve(&listener, "/3", 200, MP4).await;
        });
        let video = Arc::new(MotionLoader::default())
            .load(http, url, MotionArtworkPolicy::default(), 0)
            .await
            .unwrap();
        assert_eq!(*video.bytes, MP4.as_bytes());
        server.await.unwrap();
    }

    #[tokio::test]
    async fn stops_after_three_failures_without_following_encrypted_segments() {
        let (listener, url, http) = server().await;
        let server = tokio::spawn(async move {
            serve(&listener, "/master.m3u8", 200, MASTER).await;
            serve(&listener, "/1", 403, "forbidden").await;
            serve(&listener, "/2", 200, "#EXTM3U\n#EXT-X-ENDLIST\n").await;
            serve(
                &listener,
                "/3",
                200,
                "#EXTM3U\n#EXT-X-KEY:METHOD=AES-128,URI=\"key\"\nsecret\n",
            )
            .await;
            listener
        });
        let result = Arc::new(MotionLoader::default())
            .load(http, url, MotionArtworkPolicy::default(), 0)
            .await;
        assert!(matches!(result, Err(MotionError::InvalidMedia)));
        let listener = server.await.unwrap();
        assert!(
            tokio::time::timeout(Duration::from_millis(20), listener.accept())
                .await
                .is_err()
        );
    }

    #[tokio::test]
    async fn oversized_variant_skips_to_next_and_decode_retry_keeps_original_budget() {
        let (listener, url, http) = server().await;
        let server = tokio::spawn(async move {
            serve(&listener, "/master.m3u8", 200, MASTER).await;
            serve(
                &listener,
                "/1",
                200,
                "#EXTM3U\n#EXT-X-BYTERANGE:134217729@0\nlarge.mp4\n",
            )
            .await;
            serve(&listener, "/2", 200, MP4).await;
            serve(&listener, "/master.m3u8", 200, MASTER).await;
            serve(&listener, "/3", 200, MP4).await;
        });
        let loader = Arc::new(MotionLoader::default());
        let policy = MotionArtworkPolicy::default();
        let second = loader
            .load(http.clone(), url.clone(), policy, 0)
            .await
            .unwrap();
        assert_eq!(second.next, 2);
        let third = loader.load(http, url, policy, second.next).await.unwrap();
        assert_eq!(third.next, MAX_VARIANTS);
        server.await.unwrap();
    }

    #[tokio::test]
    async fn separate_resolutions_of_one_master_use_distinct_disk_entries() {
        let (listener, url, http) = server().await;
        let server = tokio::spawn(async move {
            for path in ["/small", "/large"] {
                serve(&listener, "/master.m3u8", 200, "#EXTM3U\n#EXT-X-STREAM-INF:RESOLUTION=720x405\nsmall\n#EXT-X-STREAM-INF:RESOLUTION=1080x608\nlarge\n").await;
                serve(&listener, path, 200, MP4).await;
            }
        });
        let dir =
            std::env::temp_dir().join(format!("hesper-motion-{}", generate_random_device_id()));
        let loader = Arc::new(MotionLoader {
            dir: Some(dir.clone()),
            ..Default::default()
        });
        for target_px in [720, 1080, 720, 1080] {
            let policy = MotionArtworkPolicy {
                target_px,
                ..Default::default()
            };
            let video = loader
                .load(http.clone(), url.clone(), policy, 0)
                .await
                .unwrap();
            assert_eq!(*video.bytes, MP4.as_bytes());
        }
        server.await.unwrap();
        assert_eq!(fs::read_dir(&dir).unwrap().count(), 2);
        fs::remove_dir_all(dir).unwrap();
    }

    #[tokio::test]
    async fn detached_download_populates_variant_cache_and_shares_across_buckets() {
        let (listener, url, http) = server().await;
        let dir =
            std::env::temp_dir().join(format!("hesper-motion-{}", generate_random_device_id()));
        let loader = Arc::new(MotionLoader {
            dir: Some(dir.clone()),
            ..Default::default()
        });
        let policy = MotionArtworkPolicy::default();
        let start = |target_px| {
            let (loader, http, url) = (loader.clone(), http.clone(), url.clone());
            tokio::spawn(async move {
                loader
                    .load(
                        http,
                        url,
                        MotionArtworkPolicy {
                            target_px,
                            ..policy
                        },
                        0,
                    )
                    .await
            })
        };
        let first = start(720);
        let master = "#EXTM3U\n#EXT-X-STREAM-INF:BANDWIDTH=1\nv.mp4?expires=1\n";
        serve(&listener, "/master.m3u8", 200, master).await;
        let (socket, _) = receive(&listener, "/v.mp4?expires=1").await;
        first.abort();
        assert!(first.await.is_err());
        let second = start(1080);
        serve(
            &listener,
            "/master.m3u8",
            200,
            &master.replace("expires=1", "expires=2"),
        )
        .await;
        reply(socket, 200, MP4).await;
        let video = second.await.unwrap().unwrap();
        let variant = url.replace("master.m3u8", "v.mp4");
        let path = dir.join(format!(
            "{}.mp4",
            hex::encode(Sha256::digest(variant.as_bytes()))
        ));
        assert_eq!(video.path.as_ref(), Some(&path));
        assert_eq!(read_cached(&path).unwrap(), MP4.as_bytes());
        drop(listener);
        assert_eq!(*start(720).await.unwrap().unwrap().bytes, MP4.as_bytes());
        assert_eq!(fs::read_dir(&dir).unwrap().count(), 1);
        video.evict().await;
        assert!(!path.exists());
        fs::remove_dir(dir).unwrap();
    }
}
