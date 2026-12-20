//! Apple Music catalog and personal library search. Each resource type has its own cursor.
use super::*;

#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash)]
pub enum SearchSection {
    Songs,
    Artists,
    Albums,
    Playlists,
    Stations,
    RadioEpisodes,
    MusicVideos,
}

impl SearchSection {
    // Radio episodes arrive in the stations stream, not as a separate query type.
    const RESOURCES: [Self; 6] = [
        Self::Songs,
        Self::Albums,
        Self::Artists,
        Self::Playlists,
        Self::Stations,
        Self::MusicVideos,
    ];

    fn resource(self, library: bool) -> Option<&'static str> {
        Some(match (self, library) {
            (Self::Songs, false) => "songs",
            (Self::Artists, false) => "artists",
            (Self::Albums, false) => "albums",
            (Self::Playlists, false) => "playlists",
            (Self::MusicVideos, false) => "music-videos",
            (Self::Stations | Self::RadioEpisodes, false) => "stations",
            (Self::Songs, true) => "library-songs",
            (Self::Artists, true) => "library-artists",
            (Self::Albums, true) => "library-albums",
            (Self::Playlists, true) => "library-playlists",
            (Self::MusicVideos, true) => "library-music-videos",
            (Self::Stations | Self::RadioEpisodes, true) => return None,
        })
    }
}

const CATALOG_SEARCH_TYPES: &str = "activities,albums,apple-curators,artists,curators,music-movies,music-videos,playlists,record-labels,songs,stations,tv-episodes,uploaded-videos";

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct SearchMedia {
    pub id: String,
    pub title: String,
    pub subtitle: String,
    pub artwork_url: Option<String>,
    pub url: Option<String>,
    /// Only track-based, on-demand audio stations can enter Hesper's queue.
    pub playable: bool,
}

#[derive(Debug, Clone, PartialEq, Eq, Default)]
pub struct CatalogSearchResults {
    pub songs: Vec<CatalogSong>,
    pub albums: Vec<CatalogCollectionSummary>,
    pub playlists: Vec<CatalogCollectionSummary>,
    pub artists: Vec<LibraryArtistSummary>,
    pub stations: Vec<SearchMedia>,
    pub radio_episodes: Vec<SearchMedia>,
    pub music_videos: Vec<SearchMedia>,
    /// Ordered references into the typed results, as ranked by the service.
    pub top: Vec<(SearchSection, String)>,
    pub next_offsets: HashMap<SearchSection, u32>,
}

impl<S: SecretStorage> AmpClient<S> {
    /// Fetch a mixed overview or a page of one section. Catalog and library
    /// resources share the UI, but library search always needs the user token.
    pub async fn search_page(
        &self,
        storefront: &str,
        term: &str,
        library: bool,
        section: Option<SearchSection>,
        offset: u32,
        limit: u32,
    ) -> Result<CatalogSearchResults, AmpError> {
        let limit = limit.clamp(1, 25);
        let url = search_url(
            &self.base_url,
            storefront,
            term,
            library,
            section,
            offset,
            limit,
        )?;
        let json = self.get_json_with_auth(url.as_str(), library).await?;
        parse_search_results_json(&json, library, offset, limit)
    }
}

fn search_url(
    base: &str,
    storefront: &str,
    term: &str,
    library: bool,
    section: Option<SearchSection>,
    offset: u32,
    limit: u32,
) -> Result<url::Url, AmpError> {
    let path = if library {
        "me/library".to_owned()
    } else {
        format!("catalog/{}", normalize_storefront(storefront))
    };
    let mut url = url::Url::parse(&format!("{base}/v1/{path}/search"))
        .map_err(|e| AmpError::Parse(e.to_string()))?;
    let types = match (library, section) {
        (false, None) => CATALOG_SEARCH_TYPES.to_owned(),
        (_, Some(kind)) => kind
            .resource(library)
            .ok_or_else(|| AmpError::Parse("资料库不支持搜索电台".into()))?
            .to_owned(),
        (true, None) => SearchSection::RESOURCES
            .iter()
            .filter_map(|kind| kind.resource(library))
            .collect::<Vec<_>>()
            .join(","),
    };
    url.query_pairs_mut()
        .append_pair("types", &types)
        .append_pair("term", term)
        .append_pair("limit", &limit.to_string())
        .append_pair("offset", &offset.to_string());
    if library {
        for resource in types.split(',') {
            let relationships = if resource == "library-songs" {
                "artists,catalog"
            } else {
                "catalog"
            };
            url.query_pairs_mut()
                .append_pair(&format!("include[{resource}]"), relationships);
        }
    } else if section.is_none() {
        url.query_pairs_mut().append_pair(
            "with",
            "serverBubbles,lyrics,lyricHighlights,subtitles,naturalLanguage",
        );
        url.query_pairs_mut()
            .append_pair("include[albums]", "artists")
            .append_pair("include[music-videos]", "artists")
            .append_pair("relate[albums]", "artists")
            .append_pair("relate[songs]", "albums");
    }
    if !library
        && section
            .is_none_or(|s| matches!(s, SearchSection::Stations | SearchSection::RadioEpisodes))
    {
        // Radio programs/episodes are exposed through the stations
        // relationship. `radio-shows` is a response resource, not a
        // documented catalog-search `types` value.
        url.query_pairs_mut()
            .append_pair("include[stations]", "radio-show");
    }
    if section.is_none_or(|s| s == SearchSection::Songs) {
        url.query_pairs_mut()
            .append_pair("include[songs]", "artists,albums")
            .append_pair("extend", "extendedAssetUrls");
    }
    Ok(url)
}

pub(super) fn parse_search_results_json(
    v: &Value,
    library: bool,
    offset: u32,
    limit: u32,
) -> Result<CatalogSearchResults, AmpError> {
    use SearchSection::*;
    let pages = &v["results"];
    let mut out = CatalogSearchResults::default();
    for kind in SearchSection::RESOURCES {
        let Some(page) = kind.resource(library).and_then(|key| pages.get(key)) else {
            continue;
        };
        if let Some(next) = page_next_offset(page, offset) {
            out.next_offsets.insert(kind, next);
            if kind == Stations {
                out.next_offsets.insert(RadioEpisodes, next);
            }
        }
        let data = page.get("data").and_then(Value::as_array);
        match kind {
            Songs => {
                out.songs = if library {
                    parse_library_songs_page_json(page, offset, limit)?.items
                } else {
                    parse_search_songs_json(v)?
                }
            }
            Albums | Playlists => {
                let collection = if kind == Albums {
                    CatalogCollectionKind::Album
                } else {
                    CatalogCollectionKind::Playlist
                };
                let items = if library {
                    parse_library_collections_page_json(page, collection, offset, limit)?.items
                } else {
                    parse_collection_array_json(data, collection)
                };
                if kind == Albums {
                    out.albums = items;
                } else {
                    out.playlists = items;
                }
            }
            Artists => {
                out.artists = if library {
                    parse_library_artists_page_json(page, offset, limit)?.items
                } else {
                    data.into_iter()
                        .flatten()
                        .filter_map(parse_catalog_artist_summary)
                        .collect()
                }
            }
            Stations | RadioEpisodes | MusicVideos => {
                for raw in data.into_iter().flatten() {
                    add_media(v, raw, kind, &mut out);
                    if kind == Stations {
                        add_related_radio_show(v, raw, &mut out);
                    }
                }
            }
        }
    }
    // AMP has returned both `radio-episodes` and `radio-shows` shelves in
    // catalog responses over time. They are not documented `types` values
    // for the search endpoint, so accept either response key without adding
    // an unsupported value to the request query.
    if !library {
        for (key, kind) in [("radio-episodes", RadioEpisodes), ("radio-shows", Stations)] {
            if let Some(episodes) = pages
                .pointer(&format!("/{key}/data"))
                .and_then(Value::as_array)
            {
                for episode in episodes {
                    add_media(v, episode, kind, &mut out);
                }
            }
        }
    }
    if let Some(top) = pages.pointer("/top/data").and_then(Value::as_array) {
        parse_top(v, top, &mut out);
    }
    Ok(out)
}

fn parse_top(v: &Value, top: &[Value], out: &mut CatalogSearchResults) {
    use SearchSection::*;
    for raw in top {
        let item = resolve_map_node(v, raw);
        let Some(id) = non_empty_str(item.get("id")) else {
            continue;
        };
        // Top may reference a resource outside its section's first page.
        let kind = match non_empty_str(item.get("type")) {
            Some("songs") => {
                if !out.songs.iter().any(|s| s.id == id) {
                    let Ok(song) = parse_song_node(v, item) else {
                        continue;
                    };
                    out.songs.push(song);
                }
                Songs
            }
            Some("artists") => {
                if !out.artists.iter().any(|a| a.id == id) {
                    let Some(artist) = parse_catalog_artist_summary(item) else {
                        continue;
                    };
                    out.artists.push(artist);
                }
                Artists
            }
            Some("albums") => {
                if !out.albums.iter().any(|a| a.id == id) {
                    let Some(album) = parse_collection_summary(item, CatalogCollectionKind::Album)
                    else {
                        continue;
                    };
                    out.albums.push(album);
                }
                Albums
            }
            _ => continue,
        };
        let reference = (kind, id.to_owned());
        if !out.top.contains(&reference) {
            out.top.push(reference);
        }
    }
}

fn add_media(root: &Value, raw: &Value, kind: SearchSection, out: &mut CatalogSearchResults) {
    use SearchSection::*;
    let item = resolve_map_node(root, raw);
    let attrs = &item["attributes"];
    let episode = kind == RadioEpisodes
        || non_empty_str(attrs.get("episodeNumber")).is_some()
        || attrs["episodeNumber"].is_number()
        || non_empty_str(attrs.get("streamingRadioSubType"))
            .is_some_and(|s| s.eq_ignore_ascii_case("Episode"));
    let dest = if kind == MusicVideos {
        &mut out.music_videos
    } else if episode {
        &mut out.radio_episodes
    } else {
        &mut out.stations
    };
    if let Some(media) = parse_media(root, item, kind == Stations && !episode)
        && !dest.iter().any(|m| m.id == media.id)
    {
        dest.push(media);
    }
}

fn add_related_radio_show(root: &Value, raw: &Value, out: &mut CatalogSearchResults) {
    let item = resolve_map_node(root, raw);
    let Some(data) = item.pointer("/relationships/radio-show/data") else {
        return;
    };
    let nodes = data
        .as_array()
        .map_or_else(|| std::slice::from_ref(data), |v| v.as_slice());
    for node in nodes {
        add_media(root, node, SearchSection::Stations, out);
    }
}

fn parse_media(root: &Value, item: &Value, station: bool) -> Option<SearchMedia> {
    let attrs = item.get("attributes")?;
    let catalog = item
        .pointer("/relationships/catalog/data/0")
        .map(|node| resolve_map_node(root, node))
        .and_then(|c| c.get("attributes"));
    let url = non_empty_str(attrs.get("url"))
        .or_else(|| non_empty_str(catalog.and_then(|a| a.get("url"))))
        .and_then(|url| url::Url::parse(url).ok())
        .filter(|url| url.scheme() == "https" && url.host_str() == Some("music.apple.com"))
        .map(Into::into);
    Some(SearchMedia {
        id: non_empty_str(item.get("id"))?.to_owned(),
        title: non_empty_str(attrs.get("name"))?.to_owned(),
        subtitle: non_empty_str(attrs.get("artistName"))
            .or_else(|| non_empty_str(attrs.get("stationProviderName")))
            .unwrap_or_default()
            .to_owned(),
        artwork_url: extract_item_artwork_url(root, item, 600),
        url,
        playable: station && is_playable_on_demand_station(item),
    })
}

#[cfg(test)]
mod tests {
    use super::*;
    use SearchSection::*;
    use serde_json::json;

    #[test]
    fn scopes_and_page_types_are_encoded_independently() {
        let url = |library, section| {
            search_url(
                AMP_API_BASE_URL,
                "us",
                "a + b & 星",
                library,
                section,
                17,
                20,
            )
            .unwrap()
        };
        let catalog = url(false, None);
        assert_eq!(catalog.path(), "/v1/catalog/us/search");
        let q: HashMap<_, _> = catalog.query_pairs().collect();
        assert_eq!(q["term"], "a + b & 星");
        assert_eq!(
            q["with"],
            "serverBubbles,lyrics,lyricHighlights,subtitles,naturalLanguage"
        );
        assert_eq!(q["include[stations]"], "radio-show");
        assert_eq!(
            q["types"],
            "activities,albums,apple-curators,artists,curators,music-movies,music-videos,playlists,record-labels,songs,stations,tv-episodes,uploaded-videos"
        );

        let library = url(true, None);
        assert_eq!(library.path(), "/v1/me/library/search");
        let q: HashMap<_, _> = library.query_pairs().collect();
        assert_eq!(
            q["types"],
            "library-songs,library-albums,library-artists,library-playlists,library-music-videos"
        );
        assert_eq!(q["include[library-songs]"], "artists,catalog");
        assert!(!q.contains_key("with"));
        assert!(!q.contains_key("include[stations]"));

        for (library, section, resource) in [
            (true, Albums, "library-albums"),
            (false, Stations, "stations"),
            (false, RadioEpisodes, "stations"),
            (true, MusicVideos, "library-music-videos"),
        ] {
            let single = url(library, Some(section));
            let q: HashMap<_, _> = single.query_pairs().collect();
            assert_eq!(q["types"], resource);
            assert_eq!(q["offset"], "17");
            assert!(!q.contains_key("with"));
        }
    }

    #[test]
    fn catalog_preserves_rank_and_splits_station_streams_without_moving_cursors() {
        let data = json!({"results":{
            "songs":{"next":"/v1/catalog/us/search?offset=24&types=songs","data":[
                {"id":"1","type":"songs","attributes":{"name":"One"}}
            ]},
            "artists":{"data":[{"id":"1","type":"artists","attributes":{"name":"Band"}}]},
            "top":{"data":[
                {"type":"artists","id":"1"},
                {"type":"albums","id":"3","attributes":{"name":"Top-only"}},
                {"type":"songs","id":"1"}, {"type":"songs","id":"1"},
                {"type":"songs","id":"missing"}, {"type":"playlists","id":"pl.1"}
            ]},
            "stations":{"next":"/v1/catalog/us/search?types=stations&offset=15","data":[
                {"id":"ra.1","attributes":{"name":"Show","episodeNumber":"12","isLive":false}},
                {"id":"ra.2","attributes":{"name":"Tracks","isLive":false,"playParams":{"format":"tracks"}}},
                {"id":"ra.3","attributes":{"name":"Replay","streamingRadioSubType":"Episode"}},
                {"id":"ra.4","attributes":{"name":"Live","isLive":true,"url":"https://music.apple.com/us/station/ra.4"}}
            ]},
            "radio-episodes":{"data":[
                {"id":"ra.3","attributes":{"name":"Replay"}},
                {"id":"ra.5","attributes":{"name":"Bonus"}}
            ]},
            "radio-shows":{"data":[
                {"id":"ra.6","attributes":{"name":"Show Shelf","isLive":true,
                    "url":"https://music.apple.com/us/station/ra.6"}}
            ]},
            "music-videos":{"data":[{"id":"5","attributes":{"name":"Video","artistName":"Band","url":"file:///tmp/foo"}}]}
        }});
        let r = parse_search_results_json(&data, false, 0, 25).unwrap();
        assert_eq!(
            r.top,
            [
                (Artists, "1".into()),
                (Albums, "3".into()),
                (Songs, "1".into())
            ]
        );
        assert_eq!(r.albums[0].name, "Top-only");
        assert_eq!(r.songs.len(), 1);
        assert_eq!(r.radio_episodes.len(), 3);
        assert_eq!(r.stations.len(), 3);
        assert!(r.stations[0].playable);
        assert!(!r.stations[1].playable);
        assert!(r.stations[1].url.is_some());
        assert_eq!(r.music_videos[0].subtitle, "Band");
        assert!(r.music_videos[0].url.is_none());
        assert_eq!(
            r.next_offsets,
            HashMap::from([(Songs, 24), (Stations, 15), (RadioEpisodes, 15)])
        );
    }

    #[test]
    fn library_preserves_navigation_and_playback_ids() {
        let data = json!({"results":{
            "library-songs":{"next":"/v1/me/library/search?offset=7","data":[
                {"id":"i.a","attributes":{"name":"Mapped","playParams":{"catalogId":"42"}}},
                {"id":"i.b","attributes":{"name":"Personal"}}
            ]},
            "library-albums":{"data":[{"id":"l.1","attributes":{"name":"Album"},"relationships":{"catalog":{"data":[{"id":"99"}]}}}]},
            "library-playlists":{"data":[{"id":"p.1","attributes":{"name":"Mix"}}]},
            "library-artists":{"data":[{"id":"r.1","attributes":{"name":"Band"},"relationships":{"catalog":{"data":[{"id":"31"}]}}}]},
            "library-music-videos":{"data":[{"id":"v.a","attributes":{"name":"Video"},"relationships":{"catalog":{"data":[{"id":"7","attributes":{"url":"https://music.apple.com/us/music-video/7"}}]}}}]}
        }});
        let r = parse_search_results_json(&data, true, 5, 2).unwrap();
        assert_eq!(r.songs[0].id, "42");
        assert_eq!(r.songs[0].library_id.as_deref(), Some("i.a"));
        assert_eq!(r.songs[1].id, "i.b");
        assert_eq!(r.albums[0].id, "l.1");
        assert_eq!(r.albums[0].catalog_id.as_deref(), Some("99"));
        assert_eq!(r.playlists[0].id, "p.1");
        assert_eq!(r.artists[0].id, "r.1");
        assert_eq!(r.artists[0].catalog_id.as_deref(), Some("31"));
        assert_eq!(
            r.music_videos[0].url.as_deref(),
            Some("https://music.apple.com/us/music-video/7")
        );
        assert_eq!(r.next_offsets, HashMap::from([(Songs, 7)]));
        assert!(r.top.is_empty());
    }

    #[test]
    fn catalog_parses_radio_show_station_relationships() {
        let data = json!({
            "results": {"stations": {"data": [{
                "id": "station.1",
                "type": "stations",
                "attributes": {"name": "Radio"},
                "relationships": {"radio-show": {"data": [
                    {"type": "radio-shows", "id": "show.1"}
                ]}}
            }]}},
            "resources": {"radio-shows": {"show.1": {
                "id": "show.1",
                "type": "radio-shows",
                "attributes": {"name": "Program"}
            }}}
        });
        let parsed = parse_search_results_json(&data, false, 0, 25).unwrap();
        assert_eq!(
            parsed
                .stations
                .iter()
                .map(|item| item.title.as_str())
                .collect::<Vec<_>>(),
            ["Radio", "Program"]
        );
    }
}
