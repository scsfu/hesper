//! Progressive fetch helpers for detail pages.

use super::*;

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
        let resource = match kind {
            CatalogCollectionKind::Album => "albums",
            CatalogCollectionKind::Playlist => "playlists",
        };
        let include = match kind {
            CatalogCollectionKind::Album => "tracks,artists",
            CatalogCollectionKind::Playlist => "tracks",
        };
        let url = format!(
            "{}/v1/catalog/{sf}/{resource}/{collection_id}?include={include}&include[songs]=artists,albums&limit[tracks]=100&extend=extendedAssetUrls",
            self.base_url
        );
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
        let resource = match kind {
            CatalogCollectionKind::Album => "albums",
            CatalogCollectionKind::Playlist => "playlists",
        };
        let include = match kind {
            CatalogCollectionKind::Album => "tracks,artists,catalog",
            CatalogCollectionKind::Playlist => "tracks,catalog",
        };
        let url = format!(
            "{}/v1/me/library/{resource}/{collection_id}?include={include}&include[albums]=artists&include[library-artists]=catalog&include[library-songs]=artists,catalog&include[songs]=artists,albums&limit[tracks]=100&extend=extendedAssetUrls",
            self.base_url
        );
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
                "{}/v1/catalog/{}/albums/{catalog_id}?include=artists",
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
            }
        }
        on_page(&collection, collection.tracks.len(), true);
        Ok(collection)
    }

    /// Fetch artist catalog and library sections concurrently, publishing the
    /// catalog payload as soon as either request finishes, then publishing the
    /// merged artist detail.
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
        let lang = amp_locale_tag();
        let library_artist_id = library_artist_id.map(str::trim).filter(|id| !id.is_empty());
        let mut catalog_id = catalog_artist_id
            .map(str::trim)
            .filter(|id| !id.is_empty() && id.bytes().all(|byte| byte.is_ascii_digit()))
            .map(ToOwned::to_owned);
        let mut fallback_name = None;
        if catalog_id.is_none()
            && let Some(id) = library_artist_id
        {
            let (artist, _) = self.fetch_library_artist(id).await?;
            fallback_name = Some(artist.name);
            catalog_id = artist.catalog_id;
        }
        let id = catalog_id
            .ok_or_else(|| AmpError::NotFound(library_artist_id.unwrap_or("Artist").to_owned()))?;
        let catalog_url = format!(
            "{}/v1/catalog/{sf}/artists/{id}?views=latest-release,top-songs,full-albums,singles,appears-on-albums&include[songs]=artists,albums&limit[views]=12&extend=extendedAssetUrls,editorialArtwork,artistBio&l={lang}",
            self.base_url
        );
        let library_future = async {
            let mapped_id = if library_artist_id.is_none()
                && self
                    .auth
                    .media_user_token()
                    .await
                    .is_ok_and(|token| token.is_some())
            {
                self.fetch_library_catalog_mapping(
                    LibraryResource::Artists,
                    std::slice::from_ref(&id),
                )
                .await
                .ok()
                .and_then(|mut mapping| mapping.remove(&id))
            } else {
                None
            };
            match library_artist_id.or(mapped_id.as_deref()) {
                Some(library_id) => self
                    .fetch_library_artist_albums(sf, library_id, 100)
                    .await
                    .unwrap_or_default(),
                None => Vec::new(),
            }
        };
        let catalog_future = self.get_json_with_auth(&catalog_url, false);
        tokio::pin!(library_future);
        tokio::pin!(catalog_future);
        let (catalog_json, library_albums) = tokio::select! {
            result = &mut catalog_future => {
                let json = result?;
                let mut partial = parse_catalog_artist_detail_json(&json, &id, Vec::new())?;
                if partial.name == "Unknown Artist"
                    && let Some(name) = fallback_name.as_ref()
                {
                    partial.name.clone_from(name);
                }
                on_progress(&partial);
                (json, library_future.await)
            }
            library_albums = &mut library_future => {
                let json = catalog_future.await?;
                let mut partial = parse_catalog_artist_detail_json(&json, &id, Vec::new())?;
                if partial.name == "Unknown Artist"
                    && let Some(name) = fallback_name.as_ref()
                {
                    partial.name.clone_from(name);
                }
                on_progress(&partial);
                (json, library_albums)
            }
        };
        let mut detail = parse_catalog_artist_detail_json(&catalog_json, &id, library_albums)?;
        if let Some(release) = detail.latest_release.as_mut() {
            release.in_library = self.catalog_album_is_in_library(&release.album.id).await;
        }
        if detail.name == "Unknown Artist"
            && let Some(name) = fallback_name
        {
            detail.name = name;
        }
        on_progress(&detail);
        Ok(detail)
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::auth::{AuthError, DeveloperTokenProvider, SecretString};
    use tokio::io::{AsyncReadExt, AsyncWriteExt};
    use tokio::net::TcpListener;

    struct GuestStore;

    impl SecretStorage for GuestStore {
        async fn load_media_user_token(&self) -> Result<Option<SecretString>, AuthError> {
            Ok(None)
        }

        async fn save_media_user_token(&self, _: &SecretString) -> Result<(), AuthError> {
            unreachable!("read-only test")
        }

        async fn delete_media_user_token(&self) -> Result<(), AuthError> {
            unreachable!("read-only test")
        }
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
                if index == 0 {
                    assert!(target.starts_with("/v1/catalog/us/playlists/pl.1?"));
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

        let http = default_http_client().unwrap();
        let developer = Arc::new(DeveloperTokenProvider::with_custom_endpoints(
            http.clone(),
            &base_url,
            Some("test.dev.jwt".into()),
            None,
        ));
        let auth = Arc::new(AuthSessionManager::new(developer, Arc::new(GuestStore)));
        let amp = AmpClient::with_base_url(http, auth, base_url);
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
}
