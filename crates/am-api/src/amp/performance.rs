//! Progressive fetch helpers for detail pages.

use super::*;

const ARTIST_OPTIONAL_TIMEOUT: Duration = Duration::from_millis(2500);

impl<S: SecretStorage> AmpClient<S> {
    /// Fetch a complete catalog collection while publishing each relationship
    /// page. `start` is the page's index in the accumulated result. The final
    /// callback carries an empty page so post-pagination metadata can be applied
    /// without rebuilding the list rows.
    pub async fn fetch_catalog_collection_progressive<F>(
        &self,
        storefront: &str,
        kind: CatalogCollectionKind,
        collection_id: &str,
        mut on_page: F,
    ) -> Result<CatalogCollection, AmpError>
    where
        F: FnMut(&CatalogCollection, usize, bool),
    {
        let sf = normalize_storefront(storefront);
        let mut url = self.catalog_collection_url(sf, kind, collection_id);
        url.push_str("&limit[tracks]=100");
        let json = self.get_json_with_auth(&url, false).await?;
        let mut collection = parse_catalog_collection_json(&json, kind, collection_id)?;
        on_page(&collection, 0, false);

        let mut next = collection_tracks_next(&json).map(ToOwned::to_owned);
        let mut visited = HashSet::new();
        while let Some(path) = next.take() {
            if !path.starts_with("/v1/") || visited.len() >= 10_000 || !visited.insert(path.clone())
            {
                return Err(AmpError::Parse(
                    "Collection pagination returned an invalid or repeated cursor".into(),
                ));
            }
            let url = collection_tracks_page_url(&self.base_url, &path, false)?;
            let page = self.get_json_with_auth(url.as_str(), false).await?;
            let start = collection.tracks.len();
            let items = page
                .get("data")
                .and_then(Value::as_array)
                .ok_or_else(|| AmpError::Parse("Collection page omitted its data array".into()))?;
            collection.tracks.extend(
                items
                    .iter()
                    .map(|item| parse_song_node(&page, item))
                    .collect::<Result<Vec<_>, _>>()?,
            );
            next = non_empty_str(page.get("next")).map(ToOwned::to_owned);
            on_page(&collection, start, false);
        }

        if let Some(album) = collection.album.as_mut() {
            for track in &mut collection.tracks {
                track.album_id.get_or_insert_with(|| collection.id.clone());
                if track.artists.is_empty() && track.artist_name == collection.subtitle {
                    track.artists.clone_from(&album.artists);
                }
            }
            album.in_library = self.catalog_album_is_in_library(&collection.id).await;
        }
        on_page(&collection, collection.tracks.len(), true);
        Ok(collection)
    }

    /// Fetch a complete library collection while publishing each page. All
    /// parsed pages are kept in the returned collection for unchanged playback
    /// and write semantics.
    pub async fn fetch_library_collection_progressive<F>(
        &self,
        storefront: &str,
        kind: CatalogCollectionKind,
        collection_id: &str,
        mut on_page: F,
    ) -> Result<CatalogCollection, AmpError>
    where
        F: FnMut(&CatalogCollection, usize, bool),
    {
        let mut url = self.library_collection_url(kind, collection_id);
        url.push_str("&limit[tracks]=100");
        let json = self.get_json_with_auth(&url, true).await?;
        let mut collection = parse_library_collection_json(&json, kind, collection_id)?;
        let raw_tracks = json
            .pointer("/data/0/relationships/tracks/data")
            .and_then(Value::as_array)
            .map(Vec::as_slice);
        self.backfill_library_songs_artwork(storefront, raw_tracks, &mut collection.tracks)
            .await;
        if collection.artwork_url.is_none() {
            collection.artwork_url = collection
                .tracks
                .iter()
                .find_map(|track| track.artwork_url.clone());
        }
        on_page(&collection, 0, false);

        let mut next = collection_tracks_next(&json).map(ToOwned::to_owned);
        let mut visited = HashSet::new();
        while let Some(path) = next.take() {
            if !path.starts_with("/v1/") || visited.len() >= 10_000 || !visited.insert(path.clone())
            {
                return Err(AmpError::Parse(
                    "Library collection pagination returned an invalid or repeated cursor".into(),
                ));
            }
            let url = collection_tracks_page_url(&self.base_url, &path, true)?;
            let page = self.get_json_with_auth(url.as_str(), true).await?;
            let start = collection.tracks.len();
            let items = page
                .get("data")
                .and_then(Value::as_array)
                .ok_or_else(|| AmpError::Parse("Library collection page omitted data".into()))?;
            let mut tracks = items
                .iter()
                .map(|item| parse_library_song_node(&page, resolve_map_node(&page, item)))
                .collect::<Result<Vec<_>, _>>()?;
            self.backfill_library_songs_artwork(storefront, Some(items), &mut tracks)
                .await;
            collection.tracks.extend(tracks);
            next = non_empty_str(page.get("next")).map(ToOwned::to_owned);
            on_page(&collection, start, false);
        }

        if let Some(album) = collection.album.as_mut()
            && (album.catalog_track_count.is_none()
                || album.artists.is_empty()
                || collection.artwork_url.is_none())
            && let Some(catalog_id) = album.catalog_id.as_deref()
        {
            let url = format!(
                "{}/v1/catalog/{}/albums/{catalog_id}?include=artists&extend=editorialVideo",
                self.base_url,
                normalize_storefront(storefront)
            );
            if let Ok(catalog) = self.get_json_with_auth(&url, false).await
                && let Some(item) = catalog.pointer("/data/0")
            {
                let item = resolve_map_node(&catalog, item);
                if collection.artwork_url.is_none() {
                    collection.artwork_url = extract_item_artwork_url(&catalog, item, 600);
                }
                let parsed = parse_album_detail(&catalog, item, false);
                album.catalog_track_count =
                    parsed.catalog_track_count.or(album.catalog_track_count);
                if !parsed.artists.is_empty() {
                    album.artists = parsed.artists;
                }
                album.release_date = parsed.release_date.or_else(|| album.release_date.take());
                album.copyright = parsed.copyright.or_else(|| album.copyright.take());
                album.year = parsed.year.or_else(|| album.year.take());
                album.genre = parsed.genre.or_else(|| album.genre.take());
                album.artwork_color = parsed.artwork_color.or_else(|| album.artwork_color.take());
                if album.motion_artwork_url.is_none() {
                    album.motion_artwork_url = parsed.motion_artwork_url;
                }
            }
        }
        on_page(&collection, collection.tracks.len(), true);
        Ok(collection)
    }

    /// Publish the hero, latest release and top songs together, then check
    /// the latest release's library status for the final result.
    pub async fn fetch_artist_detail_progressive<F>(
        &self,
        storefront: &str,
        library_artist_id: Option<&str>,
        catalog_artist_id: Option<&str>,
        mut on_progress: F,
    ) -> Result<ArtistDetail, AmpError>
    where
        F: FnMut(&ArtistDetail),
    {
        let sf = normalize_storefront(storefront);
        let (id, fallback_name) = self
            .resolve_artist_for_detail(library_artist_id, catalog_artist_id)
            .await?;
        let catalog_url = self.catalog_artist_detail_url(sf, &id);
        let catalog_future = self.get_json_with_auth(&catalog_url, false);
        // The aggregate view can serve the preview even if the dedicated
        // ranking is unavailable. Neither path follows the ranking cursor.
        let top_songs_future = tokio::time::timeout(
            ARTIST_OPTIONAL_TIMEOUT,
            self.fetch_artist_top_songs_page(sf, &id, 12, None),
        );
        let (catalog, songs) = tokio::join!(catalog_future, top_songs_future);
        let mut detail = parse_catalog_artist_detail_json(&catalog?, &id)?;
        if let Ok(Ok(page)) = songs
            && !page.tracks.is_empty()
        {
            detail.top_songs = page.tracks;
        }
        if detail.name == "Unknown Artist"
            && let Some(name) = fallback_name
        {
            detail.name = name;
        }
        on_progress(&detail);
        if let Some(release) = detail.latest_release.as_mut() {
            release.in_library = tokio::time::timeout(
                ARTIST_OPTIONAL_TIMEOUT,
                self.catalog_album_is_in_library(&release.album.id),
            )
            .await
            .unwrap_or(false);
        }
        Ok(detail)
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::auth::{AuthError, DeveloperTokenProvider, SecretString};
    use tokio::io::{AsyncReadExt, AsyncWriteExt};
    use tokio::net::TcpListener;

    struct TestStore {
        signed_in: bool,
    }

    impl SecretStorage for TestStore {
        async fn load_media_user_token(&self) -> Result<Option<SecretString>, AuthError> {
            Ok(self.signed_in.then(|| SecretString::new("test")))
        }

        async fn save_media_user_token(&self, _: &SecretString) -> Result<(), AuthError> {
            unreachable!("read-only test")
        }

        async fn delete_media_user_token(&self) -> Result<(), AuthError> {
            unreachable!("read-only test")
        }
    }

    fn test_client(base_url: &str, signed_in: bool) -> AmpClient<TestStore> {
        let http = default_http_client().unwrap();
        let developer = Arc::new(DeveloperTokenProvider::with_custom_endpoints(
            http.clone(),
            base_url,
            Some("test.dev.jwt".into()),
            None,
        ));
        let store = Arc::new(TestStore { signed_in });
        let auth = Arc::new(AuthSessionManager::new(developer, store));
        AmpClient::with_base_url(http, auth, base_url)
    }

    async fn next_request(listener: &TcpListener) -> (tokio::net::TcpStream, String) {
        let (mut socket, _) = listener.accept().await.unwrap();
        let mut request = Vec::new();
        while !request.ends_with(b"\r\n\r\n") {
            request.push(socket.read_u8().await.unwrap());
        }
        let target = str::from_utf8(&request)
            .unwrap()
            .split_ascii_whitespace()
            .nth(1)
            .unwrap();
        (socket, target.to_owned())
    }

    #[tokio::test]
    async fn catalog_collection_streams_first_hundred_page_and_returns_full_snapshot() {
        let listener = TcpListener::bind("127.0.0.1:0").await.unwrap();
        let base_url = format!("http://{}", listener.local_addr().unwrap());
        let next_path = "/v1/catalog/us/playlists/pl.1/tracks?offset=1";
        let server = tokio::spawn(async move {
            let first = serde_json::json!({
                "data": [{
                    "id": "pl.1",
                    "type": "playlists",
                    "attributes": {"name": "Playlist", "curatorName": "Test"},
                    "relationships": {"tracks": {
                        "data": [{"id": "101", "type": "songs", "attributes": {
                            "name": "First", "artistName": "Artist", "durationInMillis": 10
                        }}],
                        "next": next_path
                    }}
                }]
            });
            let second = serde_json::json!({
                "data": [{"id": "102", "type": "songs", "attributes": {
                    "name": "Second", "artistName": "Artist", "durationInMillis": 20
                }}]
            });
            for (index, body) in [first, second].into_iter().enumerate() {
                let (mut socket, target) = next_request(&listener).await;
                if index == 0 {
                    assert!(target.starts_with("/v1/catalog/us/playlists/pl.1?"));
                    assert!(!target.contains("editorialVideo"));
                    assert!(
                        target.contains("limit[tracks]=100")
                            || target.contains("limit%5Btracks%5D=100")
                    );
                } else {
                    assert!(target.starts_with(next_path));
                }
                let body = body.to_string();
                socket
                    .write_all(
                        format!(
                            "HTTP/1.1 200 OK\r\nContent-Type: application/json\r\nContent-Length: {}\r\nConnection: close\r\n\r\n{body}",
                            body.len(),
                        )
                        .as_bytes(),
                    )
                    .await
                    .unwrap();
            }
        });

        let amp = test_client(&base_url, false);
        let mut progress = Vec::new();
        let collection = amp
            .fetch_catalog_collection_progressive(
                "us",
                CatalogCollectionKind::Playlist,
                "pl.1",
                |collection, page_start, complete| {
                    progress.push((page_start, collection.tracks.len(), complete));
                },
            )
            .await
            .unwrap();

        server.await.unwrap();
        assert_eq!(
            collection
                .tracks
                .iter()
                .map(|track| track.id.as_str())
                .collect::<Vec<_>>(),
            ["101", "102"]
        );
        assert_eq!(progress, [(0, 1, false), (1, 2, false), (2, 2, true)]);
    }

    #[tokio::test]
    async fn artist_detail_checks_latest_release_without_loading_saved_albums() {
        let listener = TcpListener::bind("127.0.0.1:0").await.unwrap();
        let amp = test_client(&format!("http://{}", listener.local_addr().unwrap()), true);
        let serve = async {
            loop {
                let (mut socket, target) = next_request(&listener).await;
                let path = target.split('?').next().unwrap();
                let body = match path {
                    "/v1/catalog/us/artists/123" => {
                        assert!(target.contains("artistBio,hero,keyColor"));
                        r#"{"data":[{"id":"123","views":{"latest-release":{"data":[{"id":"42","attributes":{"name":"Latest"}}]}}}]}"#
                    }
                    "/v1/catalog/us/artists/123/view/top-songs" => r#"{"data":[]}"#,
                    "/v1/me/library/artists/r.1" => {
                        r#"{"data":[{"id":"r.1","attributes":{"name":"Artist"},"relationships":{"catalog":{"data":[{"id":"123"}]}}}]}"#
                    }
                    "/v1/me/library/albums" => {
                        r#"{"data":[{"id":"l.1","relationships":{"catalog":{"data":[{"id":"42"}]}}}]}"#
                    }
                    _ => panic!("unexpected artist detail request {path}"),
                };
                let reply = format!(
                    "HTTP/1.1 200 OK\r\nContent-Type: application/json\r\nContent-Length: {}\r\nConnection: close\r\n\r\n{body}",
                    body.len()
                );
                socket.write_all(reply.as_bytes()).await.unwrap();
            }
        };
        let fetch = async {
            let detail = amp
                .fetch_artist_detail("us", None, Some("123"))
                .await
                .unwrap();
            assert!(detail.latest_release.unwrap().in_library);
            let detail = amp
                .fetch_artist_detail_progressive("us", Some("r.1"), None, |preview| {
                    assert_eq!(preview.name, "Artist");
                    assert!(!preview.latest_release.as_ref().unwrap().in_library);
                })
                .await
                .unwrap();
            assert!(detail.latest_release.unwrap().in_library);
        };
        tokio::select! {
            () = serve => unreachable!(),
            () = fetch => {}
        }
    }

    #[tokio::test]
    async fn artist_top_songs_fetches_concurrently_and_publishes_progress() {
        check_artist_preview(Ranking::Available).await;
    }

    #[tokio::test]
    async fn artist_preview_uses_embedded_songs_when_ranking_is_empty_failed_or_stalled() {
        for response in [Ranking::Empty, Ranking::Failed, Ranking::Stalled] {
            check_artist_preview(response).await;
        }
    }

    #[derive(Clone, Copy)]
    enum Ranking {
        Available,
        Empty,
        Failed,
        Stalled,
    }

    async fn check_artist_preview(response: Ranking) {
        let listener = TcpListener::bind("127.0.0.1:0").await.unwrap();
        let base_url = format!("http://{}", listener.local_addr().unwrap());
        let server = tokio::spawn(async move {
            let mut requests = Vec::new();
            for _ in 0..2 {
                requests.push(next_request(&listener).await);
            }

            let top_songs = requests
                .iter()
                .position(|(_, target)| {
                    target.starts_with("/v1/catalog/us/artists/123/view/top-songs?")
                })
                .unwrap();
            let catalog = requests
                .iter()
                .position(|(_, target)| {
                    target.starts_with("/v1/catalog/us/artists/123?")
                        && target.contains("views=latest-release")
                        && target.contains("editorialVideo")
                        && target.contains("platform=web")
                        && target.contains("top-songs")
                })
                .unwrap();

            // Both requests must have reached the server before either reply,
            // proving the visible section is fetched concurrently.
            let replies = [
                (
                    top_songs,
                    serde_json::json!({"next": "/v1/catalog/us/artists/123/view/top-songs?offset=12", "data": [{
                        "id": "song-1",
                        "type": "songs",
                        "attributes": {
                            "name": "Song",
                            "artistName": "Artist",
                            "durationInMillis": 180000
                        }
                    }]}),
                ),
                (
                    catalog,
                    serde_json::json!({"data": [{
                        "id": "123",
                        "type": "artists",
                        "views": {"top-songs": {"data": [{
                            "id": "embedded", "type": "songs",
                            "attributes": {"name": "Fallback", "artistName": "Artist", "durationInMillis": 60000}
                        }]}},
                        "attributes": {
                            "name": "Artist",
                            "editorialVideo": {
                                "motionArtistSingular16x9": {"video": "https://example.com/hero.m3u8"}
                            }
                        }
                    }]}),
                ),
            ];
            // Return the catalog first, reproducing the former incomplete
            // layout while the separate top-songs view was still pending.
            for (index, mut json) in replies.into_iter().rev() {
                if index == top_songs {
                    match response {
                        Ranking::Available => tokio::time::sleep(Duration::from_millis(30)).await,
                        Ranking::Empty => json = serde_json::json!({"data":[]}),
                        Ranking::Failed => {
                            requests[index].0.write_all(b"HTTP/1.1 404 Not Found\r\nContent-Length: 0\r\nConnection: close\r\n\r\n").await.unwrap();
                            continue;
                        }
                        Ranking::Stalled => std::future::pending::<()>().await,
                    }
                }
                let body = json.to_string();
                requests[index]
                    .0
                    .write_all(
                        format!(
                            "HTTP/1.1 200 OK\r\nContent-Type: application/json\r\nContent-Length: {}\r\nConnection: close\r\n\r\n{body}",
                            body.len(),
                        )
                        .as_bytes(),
                    )
                    .await
                    .unwrap();
            }
        });

        let amp = test_client(&base_url, false);
        let mut progress = Vec::new();
        let detail = tokio::time::timeout(
            Duration::from_secs(3),
            amp.fetch_artist_detail_progressive("us", None, Some("123"), |detail| {
                assert_eq!(
                    detail.motion_artwork_url.as_deref(),
                    Some("https://example.com/hero.m3u8")
                );
                progress.push(detail.top_songs.len());
            }),
        )
        .await
        .expect("optional ranking must release the preview within 3 seconds")
        .unwrap();

        if matches!(response, Ranking::Stalled) {
            server.abort();
        } else {
            server.await.unwrap();
        }
        assert_eq!(detail.top_songs.len(), 1);
        assert_eq!(
            detail.top_songs[0].id,
            if matches!(response, Ranking::Available) {
                "song-1"
            } else {
                "embedded"
            }
        );
        assert_eq!(progress, [1]);
    }
}
