//! HTTP transport for live HLS. The decoder worker owns timing and retries.

use std::time::Duration;

use am_core::{PlaybackError, radio::LiveHlsWindow};
use url::Url;

use crate::{
    amp::HttpClient, editorial_video::parse_hls_attribute_list, radio::parse_live_hls_playlist,
};

/// Keep the resolved media playlist in memory for this playback only.
/// Neither signed URLs nor reqwest errors containing them should reach logs.
pub struct LiveHlsClient {
    http: HttpClient,
    playlist: String,
}

impl LiveHlsClient {
    pub fn new(http: HttpClient, url: String) -> Self {
        Self {
            http,
            playlist: url,
        }
    }

    pub async fn refresh(&mut self) -> Result<LiveHlsWindow, PlaybackError> {
        let mut uri = self.playlist.clone();
        // A master may redirect before supplying relative rendition URLs.
        for _ in 0..3 {
            let (base, bytes) = self.fetch(&uri, 1024 * 1024).await?;
            let body = std::str::from_utf8(&bytes)
                .map_err(|_| invalid_playlist())?
                .trim_start_matches('\u{feff}');
            if let Some(variant) = audio_rendition(body)? {
                uri = base.join(&variant).map_err(|_| invalid_playlist())?.into();
                continue;
            }
            let window = parse_live_hls_playlist(base.as_str(), body);
            if window.segments.is_empty() {
                return Err(invalid_playlist());
            }
            self.playlist = uri;
            return Ok(window);
        }
        Err(invalid_playlist())
    }

    pub async fn download(&self, uri: &str) -> Result<Vec<u8>, PlaybackError> {
        Ok(self.fetch(uri, 16 * 1024 * 1024).await?.1)
    }

    async fn fetch(&self, uri: &str, limit: usize) -> Result<(Url, Vec<u8>), PlaybackError> {
        let mut response = self
            .http
            .get(uri)
            .timeout(Duration::from_secs(10))
            .send()
            .await
            .map_err(|_| PlaybackError::AudioFailure("直播电台网络连接失败".into()))?;
        if !response.status().is_success() {
            return Err(PlaybackError::AudioFailure(format!(
                "直播电台请求失败 (HTTP {})",
                response.status().as_u16()
            )));
        }
        let mut data = Vec::new();
        while let Some(chunk) = response
            .chunk()
            .await
            .map_err(|_| PlaybackError::AudioFailure("直播电台数据传输中断".into()))?
        {
            if chunk.len() > limit - data.len() {
                return Err(PlaybackError::AudioFailure("直播电台响应过大".into()));
            }
            data.extend_from_slice(&chunk);
        }
        if data.is_empty() {
            return Err(PlaybackError::AudioFailure("直播电台响应为空".into()));
        }
        Ok((response.url().clone(), data))
    }
}

fn invalid_playlist() -> PlaybackError {
    PlaybackError::AudioFailure("直播电台 HLS 播放清单无效".into())
}

/// Prefer a default audio rendition, then an audio-only variant. An ordinary
/// media playlist has no rendition to follow.
fn audio_rendition(body: &str) -> Result<Option<String>, PlaybackError> {
    let mut lines = body.lines().map(str::trim).filter(|line| !line.is_empty());
    if lines.next() != Some("#EXTM3U") {
        return Err(invalid_playlist());
    }
    let mut audio = None;
    let mut variant = None;
    let mut pending_bandwidth = None;
    for line in lines {
        if line.starts_with("#EXT-X-SESSION-KEY:") {
            return Err(PlaybackError::UnsupportedLiveDrm);
        }
        if let Some(raw) = line.strip_prefix("#EXT-X-MEDIA:") {
            let attrs = parse_hls_attribute_list(raw);
            if attrs.iter().any(|(k, v)| k == "TYPE" && v == "AUDIO")
                && (audio.is_none() || attrs.iter().any(|(k, v)| k == "DEFAULT" && v == "YES"))
                && let Some((_, uri)) = attrs.into_iter().find(|(k, v)| k == "URI" && !v.is_empty())
            {
                audio = Some(uri);
            }
        } else if let Some(raw) = line.strip_prefix("#EXT-X-STREAM-INF:") {
            let attrs = parse_hls_attribute_list(raw);
            let video = attrs.iter().any(|(k, v)| {
                k == "RESOLUTION"
                    || k == "VIDEO"
                    || (k == "CODECS"
                        && ["avc", "hvc", "hev", "av01", "vp09", "dvh"]
                            .iter()
                            .any(|codec| v.contains(codec)))
            });
            pending_bandwidth = (!video).then(|| {
                attrs
                    .iter()
                    .find(|(k, _)| k == "BANDWIDTH")
                    .and_then(|(_, v)| v.parse::<u64>().ok())
                    .unwrap_or(0)
            });
        } else if !line.starts_with('#')
            && let Some(rate) = pending_bandwidth.take()
            && variant.is_none_or(|(best, _)| rate > best)
        {
            variant = Some((rate, line));
        }
    }
    Ok(audio.or_else(|| variant.map(|(_, uri)| uri.to_owned())))
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn master_selects_default_audio_or_best_audio_only_variant() {
        let master = "#EXTM3U
#EXT-X-STREAM-INF:BANDWIDTH=64000
low.m3u8
#EXT-X-STREAM-INF:BANDWIDTH=128000,CODECS=\"mp4a.40.2\"
high.m3u8
#EXT-X-STREAM-INF:BANDWIDTH=900000,CODECS=\"avc1.42E01E,mp4a.40.2\"
video.m3u8";
        assert_eq!(
            audio_rendition(master).unwrap().as_deref(),
            Some("high.m3u8")
        );
        let master = format!(
            "{master}\n#EXT-X-MEDIA:TYPE=AUDIO,URI=\"a.m3u8\"\n#EXT-X-MEDIA:TYPE=AUDIO,DEFAULT=YES,URI=\"b.m3u8?x=1,2\""
        );
        assert_eq!(
            audio_rendition(&master).unwrap().as_deref(),
            Some("b.m3u8?x=1,2")
        );
        assert_eq!(audio_rendition("#EXTM3U\n#EXTINF:3,\na.aac"), Ok(None));
    }

    #[test]
    fn rejects_invalid_or_protected_master_even_after_selecting_audio() {
        assert!(audio_rendition("<html>").is_err());
        let body =
            "#EXTM3U\n#EXT-X-MEDIA:TYPE=AUDIO,URI=\"a.m3u8\"\n#EXT-X-SESSION-KEY:METHOD=SAMPLE-AES";
        assert_eq!(
            audio_rendition(body),
            Err(PlaybackError::UnsupportedLiveDrm)
        );
    }

    #[tokio::test]
    async fn resolves_redirected_master_and_refreshes_media_only() {
        use tokio::{
            io::{AsyncBufReadExt, AsyncWriteExt, BufReader},
            net::TcpListener,
        };
        let listener = TcpListener::bind("127.0.0.1:0").await.unwrap();
        let root = format!("http://{}", listener.local_addr().unwrap());
        let server = tokio::spawn(async move {
            for (path, status, body) in [
                ("/master", "302 Found\r\nLocation: /radio/master.m3u8", ""),
                (
                    "/radio/master.m3u8",
                    "200 OK",
                    "#EXTM3U\n#EXT-X-STREAM-INF:BANDWIDTH=64000\nmedia/low.m3u8",
                ),
                (
                    "/radio/media/low.m3u8",
                    "200 OK",
                    "#EXTM3U\n#EXTINF:3,\n../first.aac",
                ),
                (
                    "/radio/media/low.m3u8",
                    "200 OK",
                    "#EXTM3U\n#EXT-X-MEDIA-SEQUENCE:1\n#EXTINF:3,\nsecond.aac",
                ),
                ("/empty", "200 OK", ""),
                ("/error?private=1", "503 Unavailable", ""),
            ] {
                let (mut socket, _) = listener.accept().await.unwrap();
                let mut request = String::new();
                BufReader::new(&mut socket)
                    .read_line(&mut request)
                    .await
                    .unwrap();
                assert_eq!(request.split_whitespace().nth(1), Some(path));
                let reply = format!(
                    "HTTP/1.1 {status}\r\nConnection: close\r\nContent-Length: {}\r\n\r\n{body}",
                    body.len()
                );
                socket.write_all(reply.as_bytes()).await.unwrap();
            }
        });
        let http = HttpClient::builder().no_proxy().build().unwrap();
        let mut hls = LiveHlsClient::new(http, format!("{root}/master"));
        assert_eq!(
            hls.refresh().await.unwrap().segments[0].uri,
            format!("{root}/radio/first.aac")
        );
        assert_eq!(
            hls.refresh().await.unwrap().segments[0].uri,
            format!("{root}/radio/media/second.aac")
        );
        assert!(hls.download(&format!("{root}/empty")).await.is_err());
        let err = hls
            .download(&format!("{root}/error?private=1"))
            .await
            .unwrap_err()
            .to_string();
        assert!(err.contains("503") && !err.contains("private"));
        server.await.unwrap();
    }
}
