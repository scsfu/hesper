//! Resolve live station play parameters without entering the on-demand queue.
use super::{AmpClient, AmpError, SecretStorage, Value, non_empty_str, normalize_storefront};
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

pub(super) fn is_live_station(item: &Value) -> bool {
    let attrs = &item["attributes"];
    attrs["isLive"] == true
        && attrs["playParams"]["format"] == "stream"
        && non_empty_str(attrs.get("streamingRadioSubType"))
            .is_none_or(|s| !s.eq_ignore_ascii_case("Episode"))
        && non_empty_str(attrs.get("mediaKind")).is_none_or(|k| k.eq_ignore_ascii_case("audio"))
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
    /// Re-fetch the current play parameters on each start. Signed HLS URLs
    /// expire and must not be retained in the queue or persisted on disk.
    pub async fn fetch_live_radio_asset(
        &self,
        storefront: &str,
        station_id: &str,
    ) -> Result<Option<LiveRadioAsset>, AmpError> {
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
        let response = self
            .get_json_for_session(&session, catalog.as_str())
            .await?;
        let station = response
            .pointer("/data/0")
            .ok_or_else(|| AmpError::NotFound(id.into()))?;
        if !is_live_station(station) {
            return Ok(None);
        }
        let catalog_drm = station.pointer("/attributes/playParams/hasDrm");
        if catalog_drm == Some(&Value::Bool(true)) {
            return Err(AmpError::UnsupportedLiveDrm);
        }
        let url = live_assets_url(&self.base_url, station)?;
        let response = self.get_json_for_session(&session, url.as_str()).await?;
        parse_live_asset(&response, catalog_drm).map(Some)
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

        struct ReadOnlyStore;
        impl SecretStorage for ReadOnlyStore {
            async fn load_media_user_token(&self) -> Result<Option<SecretString>, AuthError> {
                Ok(Some(SecretString::new("test")))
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
            for (step, body) in [catalog, asset].into_iter().enumerate() {
                let (mut socket, _) = listener.accept().await.unwrap();
                let mut request = Vec::new();
                while !request.ends_with(b"\r\n\r\n") {
                    request.push(socket.read_u8().await.unwrap());
                }
                let mut line = str::from_utf8(&request).unwrap().split_ascii_whitespace();
                assert_eq!(line.next(), Some("GET"));
                let target = line.next().unwrap();
                if step == 0 {
                    assert_eq!(target, "/v1/catalog/jp/stations/ra.1");
                } else {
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
        let auth = AuthSessionManager::new(Arc::new(developer), Arc::new(ReadOnlyStore));
        let amp = AmpClient::with_base_url(http, Arc::new(auth), base);
        let asset = amp
            .fetch_live_radio_asset("jp", "ra.1")
            .await
            .unwrap()
            .unwrap();
        assert!(!asset.has_drm);
        assert_eq!(asset.url, "https://example.com/playlist.m3u8");
        server.await.unwrap();
    }

    #[test]
    fn permits_live_audio_and_keeps_episodes_video_and_tracks_out() {
        let mut station = json!({"attributes":{"isLive": true, "mediaKind":"audio", "streamingRadioSubType":"Shoutcast", "playParams":{"format":"stream"}}});
        assert!(is_live_station(&station));
        station["attributes"]["mediaKind"] = json!("video");
        assert!(!is_live_station(&station));
        station["attributes"]["mediaKind"] = json!("audio");
        station["attributes"]["streamingRadioSubType"] = json!("Episode");
        assert!(!is_live_station(&station));
        station["attributes"]["streamingRadioSubType"] = Value::Null;
        station["attributes"]["playParams"]["format"] = json!("tracks");
        assert!(!is_live_station(&station));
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
