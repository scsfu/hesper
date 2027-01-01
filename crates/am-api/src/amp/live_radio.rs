//! Resolve live and finite station streams without entering the tracks queue.
use super::{
    AmpClient, AmpError, BoundAuthSession, SecretStorage, Value, non_empty_str,
    normalize_storefront,
};
use url::Url;

/// The URL can carry a short-lived signature. Keep it out of logs.
#[derive(Clone, PartialEq, Eq)]
pub struct LiveRadioAsset {
    pub url: String,
    pub has_drm: bool,
}

impl std::fmt::Debug for LiveRadioAsset {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("LiveRadioAsset")
            .field("has_drm", &self.has_drm)
            .finish_non_exhaustive()
    }
}

/// The helper resolves its own asset by station ID. Only a clear HLS source
/// needs a signed URL in the application.
pub enum RadioStream {
    Helper,
    ClearHls(String),
}

pub(super) fn is_station_stream(item: &Value) -> bool {
    let attrs = &item["attributes"];
    let params = &attrs["playParams"];
    non_empty_str(params.get("format")).is_some_and(|s| s.eq_ignore_ascii_case("stream"))
        && params["mediaType"] != 1
        && non_empty_str(attrs.get("mediaKind")).is_none_or(|k| k.eq_ignore_ascii_case("audio"))
}

pub(super) fn is_live_station(item: &Value) -> bool {
    item["attributes"]["isLive"] == true && is_station_stream(item)
}

fn live_assets_url(base: &str, station: &Value) -> Result<Url, AmpError> {
    let params = station
        .pointer("/attributes/playParams")
        .and_then(Value::as_object)
        .ok_or_else(|| AmpError::Parse("直播电台缺少 playParams".into()))?;
    let mut url = Url::parse(&format!("{base}/v1/play/assets"))
        .map_err(|e| AmpError::Parse(e.to_string()))?;
    let mut query = url.query_pairs_mut();
    for (key, value) in params {
        if key == "keyFormat" {
            continue;
        }
        match value {
            Value::String(s) => query.append_pair(key, s),
            Value::Bool(_) | Value::Number(_) => query.append_pair(key, &value.to_string()),
            _ => continue,
        };
    }
    if !params.contains_key("id") {
        let id = non_empty_str(station.get("id"))
            .ok_or_else(|| AmpError::Parse("直播电台缺少 ID".into()))?;
        query.append_pair("id", id);
    }
    query.append_pair("keyFormat", "web");
    drop(query);
    Ok(url)
}

fn parse_live_asset(
    response: &Value,
    catalog_drm: Option<&Value>,
) -> Result<LiveRadioAsset, AmpError> {
    let (attrs, url) = response["data"]
        .as_array()
        .into_iter()
        .flatten()
        .filter_map(|asset| asset.get("attributes"))
        .chain(
            response["results"]["assets"]
                .as_array()
                .into_iter()
                .flatten(),
        )
        .filter(|attrs| attrs["preview"] != true && attrs["isPreview"] != true)
        .find_map(|attrs| {
            non_empty_str(attrs.get("hlsUrl"))
                .or_else(|| non_empty_str(attrs.get("url")))
                .map(|url| (attrs, url))
        })
        .ok_or_else(|| AmpError::Parse("直播电台缺少 HLS 地址".into()))?;
    // Web assets can contain only a URL. Require an explicit flag from the
    // station or asset, and never downgrade a protected stream to clear.
    let has_drm = match (catalog_drm, attrs.get("hasDrm")) {
        (Some(Value::Bool(true)), _) | (_, Some(Value::Bool(true))) => true,
        (None | Some(Value::Bool(false)), Some(Value::Bool(false)))
        | (Some(Value::Bool(false)), None) => false,
        _ => return Err(AmpError::Parse("直播电台缺少有效的 hasDrm 标记".into())),
    };
    if !Url::parse(url).is_ok_and(|u| matches!(u.scheme(), "http" | "https") && u.has_host()) {
        return Err(AmpError::Parse("无效的直播电台 HLS 地址".into()));
    }
    Ok(LiveRadioAsset {
        url: url.to_owned(),
        has_drm,
    })
}

impl<S: SecretStorage> AmpClient<S> {
    async fn radio_station(
        &self,
        storefront: &str,
        station_id: &str,
    ) -> Result<(BoundAuthSession, Value), AmpError> {
        let id = station_id.trim();
        if id.is_empty() {
            return Err(AmpError::NotFound("电台 ID 不能为空".into()));
        }
        let sf = normalize_storefront(storefront);
        let mut catalog = Url::parse(&format!("{}/v1/catalog/{sf}/stations", self.base_url))
            .map_err(|e| AmpError::Parse(e.to_string()))?;
        catalog
            .path_segments_mut()
            .map_err(|_| AmpError::Parse("无效的 AMP 地址".into()))?
            .push(id);
        let session = self.auth.bind_session().await?;
        let mut response = self
            .get_json_for_session(&session, catalog.as_str())
            .await?;
        let station = response
            .pointer_mut("/data/0")
            .ok_or_else(|| AmpError::NotFound(id.into()))?;
        Ok((session, station.take()))
    }

    async fn radio_asset(
        &self,
        session: &BoundAuthSession,
        station: &Value,
    ) -> Result<LiveRadioAsset, AmpError> {
        let catalog_drm = station.pointer("/attributes/playParams/hasDrm");
        let url = live_assets_url(&self.base_url, station)?;
        let response = self.get_json_for_session(session, url.as_str()).await?;
        parse_live_asset(&response, catalog_drm)
    }

    pub async fn fetch_live_radio_asset(
        &self,
        storefront: &str,
        station_id: &str,
    ) -> Result<Option<LiveRadioAsset>, AmpError> {
        let (session, station) = self.radio_station(storefront, station_id).await?;
        if !is_live_station(&station) {
            return Ok(None);
        }
        self.radio_asset(&session, &station).await.map(Some)
    }

    /// Re-fetch play parameters on each start. A protected station does not
    /// require a second, independent web asset request before helper playback.
    pub async fn resolve_radio_stream(
        &self,
        storefront: &str,
        station_id: &str,
    ) -> Result<Option<RadioStream>, AmpError> {
        if station_id.trim().is_empty() {
            return Err(AmpError::NotFound("电台 ID 不能为空".into()));
        }
        // A native helper session can resolve a station independently of
        // the library account. Preserve explicit keyring and expiry errors.
        if self.auth.media_user_token().await?.is_none() {
            return Ok(Some(RadioStream::Helper));
        }
        let (session, station) = self.radio_station(storefront, station_id).await?;
        if !is_station_stream(&station) {
            return Ok(None);
        }
        if station["attributes"]["playParams"]["hasDrm"] == true {
            return Ok(Some(RadioStream::Helper));
        }
        let asset = self.radio_asset(&session, &station).await?;
        Ok(Some(if asset.has_drm {
            RadioStream::Helper
        } else {
            RadioStream::ClearHls(asset.url)
        }))
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use serde_json::json;

    #[tokio::test]
    async fn resolves_catalog_play_params_via_get_and_forces_one_web_key_format() {
        use crate::auth::{AuthError, AuthSessionManager, DeveloperTokenProvider, SecretString};
        use std::sync::Arc;
        use tokio::io::{AsyncReadExt, AsyncWriteExt};
        use tokio::net::TcpListener;

        struct ReadOnlyStore(bool);
        impl SecretStorage for ReadOnlyStore {
            async fn load_media_user_token(&self) -> Result<Option<SecretString>, AuthError> {
                Ok(self.0.then(|| SecretString::new("test")))
            }
            async fn save_media_user_token(&self, _: &SecretString) -> Result<(), AuthError> {
                unreachable!()
            }
            async fn delete_media_user_token(&self) -> Result<(), AuthError> {
                unreachable!()
            }
        }

        let listener = TcpListener::bind("127.0.0.1:0").await.unwrap();
        let base = format!("http://{}", listener.local_addr().unwrap());
        let server = tokio::spawn(async move {
            let catalog = json!({"data":[{"id":"ra.1","attributes":{"isLive":true, "playParams":{
                "id":"ra.2","format":"stream","kind":"radioStation",
                "context":"a+b&c", "version":2, "isLibrary":false, "keyFormat":"other"
            }}}]});
            let asset = json!({"data":[{"type":"assets","attributes":{
                "hlsUrl":"https://example.com/playlist.m3u8", "hasDrm":false
            }}]});
            let live = json!({"data":[{"id":"ra.live","attributes":{"isLive":true,
                "playParams":{"format":"stream","hasDrm":true}}}]});
            let episode = json!({"data":[{"id":"ra.ep","attributes":{"isLive":false,
                "streamingRadioSubType":"Episode","playParams":{"format":"stream","hasDrm":true}}}]});
            for (step, body) in [
                catalog.clone(),
                asset.clone(),
                catalog,
                asset,
                live,
                episode,
            ]
            .into_iter()
            .enumerate()
            {
                let (mut socket, _) = listener.accept().await.unwrap();
                let mut request = Vec::new();
                while !request.ends_with(b"\r\n\r\n") {
                    request.push(socket.read_u8().await.unwrap());
                }
                let mut line = str::from_utf8(&request).unwrap().split_ascii_whitespace();
                assert_eq!(line.next(), Some("GET"));
                let target = line.next().unwrap();
                if step == 1 || step == 3 {
                    let url = Url::parse(&format!("http://localhost{target}")).unwrap();
                    assert_eq!(url.path(), "/v1/play/assets");
                    let query: std::collections::HashMap<_, _> = url.query_pairs().collect();
                    assert_eq!(url.query_pairs().count(), 7);
                    assert_eq!(query["keyFormat"], "web");
                    assert_eq!(query["id"], "ra.2");
                    assert_eq!(query["format"], "stream");
                    assert_eq!(query["kind"], "radioStation");
                    assert_eq!(query["context"], "a+b&c");
                    assert_eq!(query["version"], "2");
                    assert_eq!(query["isLibrary"], "false");
                } else {
                    let id = match step {
                        4 => "ra.live",
                        5 => "ra.ep",
                        _ => "ra.1",
                    };
                    assert_eq!(target, format!("/v1/catalog/jp/stations/{id}"));
                }
                let body = body.to_string();
                let response = format!(
                    "HTTP/1.1 200 OK\r\nContent-Type: application/json\r\nContent-Length: {}\r\nConnection: close\r\n\r\n{body}",
                    body.len()
                );
                socket.write_all(response.as_bytes()).await.unwrap();
            }
        });
        let http = reqwest::Client::builder().no_proxy().build().unwrap();
        let developer = DeveloperTokenProvider::with_custom_endpoints(
            http.clone(),
            &base,
            Some("test.dev.jwt".into()),
            None,
        );
        let developer = Arc::new(developer);
        let native_auth =
            AuthSessionManager::new(developer.clone(), Arc::new(ReadOnlyStore(false)));
        let native = AmpClient::with_base_url(http.clone(), Arc::new(native_auth), base.clone());
        assert!(matches!(
            native
                .resolve_radio_stream("jp", "ra.native")
                .await
                .unwrap(),
            Some(RadioStream::Helper)
        ));
        let auth = AuthSessionManager::new(developer, Arc::new(ReadOnlyStore(true)));
        let amp = AmpClient::with_base_url(http, Arc::new(auth), base);
        let asset = amp
            .fetch_live_radio_asset("jp", "ra.1")
            .await
            .unwrap()
            .unwrap();
        assert!(!asset.has_drm);
        assert_eq!(asset.url, "https://example.com/playlist.m3u8");
        assert!(matches!(
            amp.resolve_radio_stream("jp", "ra.1").await.unwrap(),
            Some(RadioStream::ClearHls(url)) if url == asset.url
        ));
        for id in ["ra.live", "ra.ep"] {
            assert!(matches!(
                amp.resolve_radio_stream("jp", id).await.unwrap(),
                Some(RadioStream::Helper)
            ));
        }
        server.await.unwrap();
    }

    #[test]
    fn distinguishes_live_audio_episodes_video_and_tracks() {
        let mut station = json!({"attributes":{"isLive": true, "mediaKind":"audio", "streamingRadioSubType":"Shoutcast", "playParams":{"format":"stream"}}});
        assert!(is_live_station(&station));
        station["attributes"]["mediaKind"] = json!("video");
        assert!(!is_live_station(&station));
        assert!(!is_station_stream(&station));
        station["attributes"]["mediaKind"] = json!("audio");
        station["attributes"]["isLive"] = json!(false);
        station["attributes"]["streamingRadioSubType"] = json!("Episode");
        assert!(!is_live_station(&station));
        assert!(is_station_stream(&station));
        station["attributes"]["playParams"]["mediaType"] = json!(1);
        assert!(!is_station_stream(&station));
        station["attributes"]["playParams"]["mediaType"] = json!(0);
        station["attributes"]["streamingRadioSubType"] = Value::Null;
        station["attributes"]["playParams"]["format"] = json!("tracks");
        assert!(!is_station_stream(&station));
    }

    #[test]
    fn live_asset_uses_explicit_drm_flag_and_skips_previews() {
        for has_drm in [true, false] {
            let asset = parse_live_asset(&json!({"data":[
                {"attributes":{"isPreview":true,"hlsUrl":"https://example.com/preview.m3u8","hasDrm":false}},
                {"type":"assets", "attributes":{"url":"https://example.com/live.m3u8?signature=test","hasDrm":has_drm}}
            ]}), None).unwrap();
            assert_eq!(asset.has_drm, has_drm);
            assert!(asset.url.contains("/live.m3u8"));
            assert!(!format!("{asset:?}").contains("signature"));
        }
    }

    #[test]
    fn web_assets_use_explicit_catalog_drm_and_reject_unknown_flags() {
        let response = json!({"results":{"assets":[
            {"preview":true,"url":"https://example.test/preview.m3u8"},
            {"url":"https://example.test/live.m3u8"}
        ]}});
        for flag in [true, false] {
            let asset = parse_live_asset(&response, Some(&json!(flag))).unwrap();
            assert_eq!(asset.has_drm, flag);
            assert!(asset.url.ends_with("/live.m3u8"));
        }
        assert!(parse_live_asset(&response, None).is_err());
        assert!(parse_live_asset(&response, Some(&json!("false"))).is_err());
        let encrypted =
            json!({"results":{"assets":[{"url":"https://example.test/live.m3u8", "hasDrm":true}]}});
        assert!(
            parse_live_asset(&encrypted, Some(&json!(false)))
                .unwrap()
                .has_drm
        );
    }

    #[test]
    fn malformed_or_missing_drm_flag_never_means_clear() {
        for attrs in [
            json!({"hlsUrl":"https://example.com/live.m3u8"}),
            json!({"hlsUrl":"https://example.com/live.m3u8","hasDrm":"false"}),
            json!({"hlsUrl":"file:///invalid","hasDrm":false}),
            json!({"preview":true,"hlsUrl":"https://example.com/preview.m3u8","hasDrm":false}),
        ] {
            assert!(matches!(
                parse_live_asset(&json!({"data":[{"attributes":attrs}]}), None),
                Err(AmpError::Parse(_))
            ));
        }
    }
}
