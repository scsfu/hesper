//! 公开动态封面。只下载一次有限长度的 MP4，循环播放不再访问 CDN。
//! 使用独立的 HTTPS 客户端，绝不把 AMP 请求头发送给变体或分片服务器。

use std::fs::{self, File};
use std::io::{self, Read, Write};
use std::path::{Path, PathBuf};
use std::time::{Duration, SystemTime};

use am_core::XdgCacheStore;
use reqwest::{Client, StatusCode, header};
use sha2::{Digest, Sha256};
use tokio::task::spawn_blocking;
use url::Url;

use crate::editorial_video::{
    MotionArtworkPolicy, parse_motion_hls_master, select_motion_video_variant,
};
use crate::stream::{
    KeyDirective, MediaByteRange, normalize_cdn_cache_key, parse_hls_media_playlist,
};

const CACHE_BUDGET: usize = 128 * 1024 * 1024;
const MAX_PLAYLIST: usize = 1024 * 1024;

#[derive(Debug, thiserror::Error)]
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

/// 取消 future 即可终止在途 HTTP 请求。缓存不可用时仍可播放。
pub async fn load_motion_video(url: &str) -> Result<Vec<u8>, MotionError> {
    let path = cache_path(url);
    if let Some(path) = path.clone()
        && let Ok(Ok(data)) = spawn_blocking(move || read_cached(&path)).await
    {
        return Ok(data);
    }

    let http = Client::builder()
        .https_only(true)
        .user_agent("Hesper/0.1 (Linux GTK4 Apple Music Client)")
        .timeout(Duration::from_secs(20))
        .build()?;
    let data = tokio::time::timeout(Duration::from_secs(45), download(&http, url))
        .await
        .map_err(|_| MotionError::Download)??;
    if let Some(path) = path {
        return spawn_blocking(move || {
            let _ = cache_video(&path, &data, CACHE_BUDGET);
            data
        })
        .await
        .map_err(|_| MotionError::Download);
    }
    Ok(data)
}

/// 解码失败时丢弃可能损坏的文件，下次打开页面时重新获取。
pub async fn evict_motion_video(url: &str) {
    if let Some(path) = cache_path(url) {
        let _ = tokio::fs::remove_file(path).await;
    }
}

fn is_mp4(data: &[u8]) -> bool {
    data.len() >= 12 && &data[4..8] == b"ftyp"
}

async fn download(http: &Client, url: &str) -> Result<Vec<u8>, MotionError> {
    let mut data = Vec::new();
    let mut base = append(http, url, None, &mut data).await?;
    // 允许直接的 MP4、媒体列表，或 master -> 变体 -> 媒体列表。
    if is_mp4(&data) {
        return Ok(data);
    }
    let mut playlist = as_playlist(&data)?;
    let mut variants = parse_motion_hls_master(base.as_str(), playlist);
    if !variants.is_empty() {
        variants.retain(|variant| {
            variant.codecs.as_ref().is_none_or(|codecs| {
                codecs.split(',').any(|codec| {
                    let name = codec.trim().split('.').next().unwrap_or_default();
                    name.eq_ignore_ascii_case("avc1") || name.eq_ignore_ascii_case("avc3")
                })
            })
        });
        let selected = select_motion_video_variant(&variants, MotionArtworkPolicy::default())
            .ok_or(MotionError::InvalidMedia)?;
        data.clear();
        base = append(http, &selected.uri, None, &mut data).await?;
        if is_mp4(&data) {
            return Ok(data);
        }
        playlist = as_playlist(&data)?;
    }

    let media =
        parse_hls_media_playlist(playlist, base.as_str()).map_err(|_| MotionError::InvalidMedia)?;
    if media.segments.len() > 256 || media.segments.iter().any(|s| s.key != KeyDirective::None) {
        return Err(MotionError::InvalidMedia);
    }
    data.clear();
    if let Some(init) = media.init_uri {
        append(http, &init, media.init_byte_range.as_ref(), &mut data).await?;
    }
    for segment in media.segments {
        append(http, &segment.uri, segment.byte_range.as_ref(), &mut data).await?;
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

/// 直接追加到同一缓冲区，分块检查总量。按重定向后的 URL 解析相对路径。
async fn append(
    http: &Client,
    url: &str,
    range: Option<&MediaByteRange>,
    data: &mut Vec<u8>,
) -> Result<Url, MotionError> {
    let mut request = http.get(url);
    let start = data.len();
    if let Some(range) = range {
        if range.length > (CACHE_BUDGET - start) as u64 {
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
    while let Some(chunk) = response.chunk().await? {
        if chunk.len() > CACHE_BUDGET - data.len() {
            return Err(MotionError::TooLarge);
        }
        data.extend_from_slice(&chunk);
    }
    if data.len() == start || range.is_some_and(|r| r.length != (data.len() - start) as u64) {
        return Err(MotionError::InvalidMedia);
    }
    Ok(response.url().clone())
}

// 使用现有封面缓存的子目录，沿用设置页的体积统计与「清除缓存」。
fn cache_path(url: &str) -> Option<PathBuf> {
    let dir = XdgCacheStore::default_xdg()
        .ok()?
        .artwork_dir()
        .join("motion");
    let key = hex::encode(Sha256::digest(
        normalize_cdn_cache_key(url, None).as_bytes(),
    ));
    Some(dir.join(format!("{key}.mp4")))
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

    #[test]
    fn disk_lru_refreshes_hits_and_enforces_total_budget() {
        assert_eq!(CACHE_BUDGET, 128 * 1024 * 1024);
        let store = XdgCacheStore::at(
            std::env::temp_dir().join(format!("hesper-motion-{}", generate_random_device_id())),
        );
        let dir = store.artwork_dir().join("motion");
        let (a, b, c) = (dir.join("a.mp4"), dir.join("b.mp4"), dir.join("c.mp4"));
        let bytes = b"\0\0\0\x0cftypisom";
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
    async fn assembles_avc_map_and_explicit_then_implicit_ranges() {
        let master = r#"#EXTM3U
#EXT-X-STREAM-INF:BANDWIDTH=1500,CODECS="hvc1"
other.m3u8
#EXT-X-STREAM-INF:BANDWIDTH=1000,CODECS="avc1.42e01f"
v/index.m3u8
"#;
        let media = r#"#EXTM3U
#EXT-X-MAP:URI="art.mp4",BYTERANGE="12@0"
#EXTINF:1,
#EXT-X-BYTERANGE:4@12
art.mp4
#EXTINF:1,
#EXT-X-BYTERANGE:4
art.mp4
#EXT-X-ENDLIST
"#;
        let listener = TcpListener::bind("127.0.0.1:0").await.unwrap();
        let url = format!("http://{}/master.m3u8", listener.local_addr().unwrap());
        let server = tokio::spawn(async move {
            for (path, range, body) in [
                ("/master.m3u8", "", master),
                ("/v/index.m3u8", "", media),
                ("/v/art.mp4", "0-11", "\0\0\0\x0cftypisom"),
                ("/v/art.mp4", "12-15", "moof"),
                ("/v/art.mp4", "16-19", "mdat"),
            ] {
                let (mut socket, _) = listener.accept().await.unwrap();
                let mut lines = BufReader::new(&mut socket).lines();
                let first = lines.next_line().await.unwrap().unwrap();
                assert!(first.starts_with(&format!("GET {path} ")));
                let mut actual_range = String::new();
                while let Some(line) = lines.next_line().await.unwrap() {
                    if line.is_empty() {
                        break;
                    }
                    if let Some(r) = line.to_ascii_lowercase().strip_prefix("range: bytes=") {
                        actual_range = r.to_owned();
                    }
                }
                assert_eq!(actual_range, range);
                let status = if range.is_empty() {
                    "200 OK"
                } else {
                    "206 Partial Content"
                };
                let reply = format!(
                    "HTTP/1.1 {status}\r\nContent-Length: {}\r\nConnection: close\r\n\r\n{body}",
                    body.len()
                );
                socket.write_all(reply.as_bytes()).await.unwrap();
            }
        });
        let http = Client::builder().no_proxy().build().unwrap();
        let result = download(&http, &url).await.unwrap();
        assert_eq!(result, b"\0\0\0\x0cftypisommoofmdat");
        server.await.unwrap();
    }
}
