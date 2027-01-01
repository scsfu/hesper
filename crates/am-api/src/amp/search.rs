//! Apple Music catalog and personal library search. Each resource type has its own cursor.
use super::*;

#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash)]
pub enum SearchSection {
    Top,
    Songs,
    Artists,
    Albums,
    Playlists,
    Stations,
    RadioEpisodes,
    RadioShows,
    Curators,
    Categories,
    RecordLabels,
}

impl SearchSection {
    const RESOURCES: [Self; 10] = [
        Self::Songs,
        Self::Albums,
        Self::Artists,
        Self::Playlists,
        Self::Stations,
        Self::RadioEpisodes,
        Self::RadioShows,
        Self::Curators,
        Self::Categories,
        Self::RecordLabels,
    ];

    const LIBRARY_RESOURCES: [Self; 4] =
        [Self::Songs, Self::Albums, Self::Artists, Self::Playlists];

    fn group(self) -> &'static str {
        match self {
            Self::Top => "top",
            Self::Songs => "song",
            Self::Artists => "artist",
            Self::Albums => "album",
            Self::Playlists => "playlist",
            Self::Stations => "station",
            Self::RadioEpisodes => "radio_episode",
            Self::RadioShows => "radio_show",
            Self::Curators => "curator",
            Self::Categories => "category",
            Self::RecordLabels => "record_label",
        }
    }

    fn resource(self, library: bool) -> Option<&'static str> {
        Some(match (self, library) {
            (Self::Top, _) => return None,
            (Self::Songs, false) => "songs",
            (Self::Artists, false) => "artists",
            (Self::Albums, false) => "albums",
            (Self::Playlists, false) => "playlists",
            (Self::Stations | Self::RadioEpisodes, false) => "stations",
            (Self::RadioShows | Self::Curators | Self::Categories, false) => "apple-curators",
            (Self::RecordLabels, false) => "record-labels",
            (Self::Songs, true) => "library-songs",
            (Self::Artists, true) => "library-artists",
            (Self::Albums, true) => "library-albums",
            (Self::Playlists, true) => "library-playlists",
            (
                Self::Stations
                | Self::RadioEpisodes
                | Self::RadioShows
                | Self::Curators
                | Self::Categories
                | Self::RecordLabels,
                true,
            ) => return None,
        })
    }

    /// AMP returns singular snake_case group keys when `with=serverBubbles` is
    /// sent, and plural kebab-case resource keys otherwise. Accept both.
    fn response_keys(self, library: bool) -> &'static [&'static str] {
        match (self, library) {
            (Self::Top, false) => &["top", "topResults"],
            (Self::Songs, false) => &["song", "songs"],
            (Self::Artists, false) => &["artist", "artists"],
            (Self::Albums, false) => &["album", "albums"],
            (Self::Playlists, false) => &["playlist", "playlists"],
            (Self::Stations, false) => &["station", "stations"],
            (Self::RadioEpisodes, false) => &["radio_episode", "radio-episodes"],
            (Self::RadioShows, false) => &["radio_show", "radio-shows"],
            (Self::Curators, false) => &["curator", "curators", "apple-curators"],
            (Self::Categories, false) => &["category", "activities"],
            (Self::RecordLabels, false) => &["record_label", "record-labels"],
            (Self::Songs, true) => &["library-songs"],
            (Self::Artists, true) => &["library-artists"],
            (Self::Albums, true) => &["library-albums"],
            (Self::Playlists, true) => &["library-playlists"],
            _ => &[],
        }
    }
}

const CATALOG_SEARCH_TYPES: &str =
    "activities,albums,apple-curators,artists,curators,playlists,record-labels,songs,stations";
const CATALOG_SEARCH_WITH: &str = "serverBubbles,lyrics,lyricHighlights,subtitles,naturalLanguage";

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct SearchMedia {
    pub id: String,
    pub title: String,
    pub subtitle: String,
    pub artwork_url: Option<String>,
    pub url: Option<String>,
    /// Both tracks stations and audio streams are playable in-app.
    pub playable: bool,
    /// Forward-only station playback includes finite episodes as well as live radio.
    pub is_stream: bool,
    pub is_live: bool,
    pub browse_target: Option<BrowseCategoryTarget>,
}

#[derive(Debug, Clone, PartialEq, Eq, Default)]
pub struct CatalogSearchResults {
    pub section_order: Vec<SearchSection>,
    pub songs: Vec<CatalogSong>,
    pub albums: Vec<CatalogCollectionSummary>,
    pub playlists: Vec<CatalogCollectionSummary>,
    pub artists: Vec<LibraryArtistSummary>,
    pub stations: Vec<SearchMedia>,
    pub radio_episodes: Vec<SearchMedia>,
    pub radio_shows: Vec<SearchMedia>,
    pub curators: Vec<SearchMedia>,
    pub categories: Vec<SearchMedia>,
    pub record_labels: Vec<SearchMedia>,
    /// Ordered references into the typed results, as ranked by the service.
    pub top: Vec<(SearchSection, String)>,
    pub next_offsets: HashMap<SearchSection, u32>,
    /// Catalog membership granted by AMP; a missing flag means unknown.
    pub in_library: HashMap<(SearchSection, String), bool>,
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
        let mut results = parse_search_results_json(&json, library, offset, limit)?;
        for episode in &mut results.radio_episodes {
            if episode.url.is_none() {
                episode.url = station_link(storefront, &episode.id, None);
            }
        }
        Ok(results)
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
        (false, _) => CATALOG_SEARCH_TYPES.to_owned(),
        (true, Some(kind)) => kind
            .resource(true)
            .ok_or_else(|| AmpError::Parse("资料库不支持搜索该分类".into()))?
            .to_owned(),
        (true, None) => SearchSection::LIBRARY_RESOURCES
            .iter()
            .filter_map(|kind| kind.resource(true))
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
    } else {
        url.query_pairs_mut()
            .append_pair("with", CATALOG_SEARCH_WITH);
        if let Some(kind) = section {
            url.query_pairs_mut().append_pair("groups", kind.group());
        } else {
            url.query_pairs_mut().append_pair("relate[songs]", "albums");
        }
        if section.is_none_or(|s| s == SearchSection::Albums) {
            url.query_pairs_mut()
                .append_pair("include[albums]", "artists")
                .append_pair("relate[albums]", "artists");
        }
        if section.is_none_or(|s| {
            matches!(
                s,
                SearchSection::Stations | SearchSection::RadioEpisodes | SearchSection::RadioShows
            )
        }) {
            url.query_pairs_mut()
                .append_pair("include[stations]", "radio-show");
        }
    }
    if section.is_none_or(|s| s == SearchSection::Songs) {
        url.query_pairs_mut()
            .append_pair("include[songs]", "artists,albums")
            .append_pair(
                "extend",
                if library {
                    "extendedAssetUrls"
                } else {
                    "extendedAssetUrls,inLibrary"
                },
            );
    } else if !library
        && matches!(
            section,
            Some(SearchSection::Albums | SearchSection::Playlists)
        )
    {
        url.query_pairs_mut().append_pair("extend", "inLibrary");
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
    let sections: &[SearchSection] = if library {
        &SearchSection::LIBRARY_RESOURCES
    } else {
        &SearchSection::RESOURCES
    };
    // JSON object key order is unrelated to the web client's section ranking.
    if !library {
        for field in ["order", "rawOrder"] {
            for key in v["meta"]["results"][field]
                .as_array()
                .into_iter()
                .flatten()
                .filter_map(Value::as_str)
            {
                if let Some(section) = std::iter::once(Top)
                    .chain(SearchSection::RESOURCES)
                    .find(|s| s.response_keys(false).contains(&key))
                    && !out.section_order.contains(&section)
                {
                    out.section_order.push(section);
                }
            }
            if !out.section_order.is_empty() {
                break;
            }
        }
    }
    let has_explicit_curator_group = !library && pages.get("curator").is_some();
    for &kind in sections {
        let keys = kind.response_keys(library);
        let matched: Vec<(&str, &Value)> = keys
            .iter()
            .filter_map(|&key| pages.get(key).map(|page| (key, page)))
            .collect();
        if matched.is_empty() {
            continue;
        }
        // In serverBubbles mode, `category` and `curator` both hold `apple-curators`.
        // Only merge plural `apple-curators` into `curators` when no `curator` group is present
        // (legacy no-`with` responses), and never duplicate across `category` / `radio_show`.
        let pages_for_kind: Vec<(&str, &Value)> = match kind {
            Curators if has_explicit_curator_group => matched
                .into_iter()
                .filter(|(key, _)| *key == "curator")
                .collect(),
            _ => matched,
        };
        let Some(&(primary_key, primary_page)) = pages_for_kind.first() else {
            continue;
        };
        if let Some(next) = page_next_offset(primary_page, offset) {
            out.next_offsets.insert(kind, next);
        }
        let primary_data = primary_page.get("data").and_then(Value::as_array);
        if !library && matches!(kind, Songs | Albums | Playlists) {
            for raw in primary_data.into_iter().flatten() {
                remember_membership(resolve_map_node(v, raw), kind, &mut out);
            }
        }
        match kind {
            Top => continue, // Ranked hits are resolved after all typed pages.
            Songs => {
                out.songs = if library {
                    parse_library_songs_page_json(primary_page, offset, limit)?.items
                } else {
                    primary_data
                        .into_iter()
                        .flatten()
                        .map(|item| parse_song_node(v, item))
                        .collect::<Result<Vec<_>, _>>()?
                }
            }
            Albums | Playlists => {
                let collection = if kind == Albums {
                    CatalogCollectionKind::Album
                } else {
                    CatalogCollectionKind::Playlist
                };
                let items = if library {
                    parse_library_collections_page_json(primary_page, collection, offset, limit)?
                        .items
                } else {
                    parse_collection_array_json(primary_data, collection)
                };
                if kind == Albums {
                    out.albums = items;
                } else {
                    out.playlists = items;
                }
            }
            Artists => {
                out.artists = if library {
                    parse_library_artists_page_json(primary_page, offset, limit)?.items
                } else {
                    primary_data
                        .into_iter()
                        .flatten()
                        .filter_map(parse_catalog_artist_summary)
                        .collect()
                }
            }
            Stations | RadioEpisodes | RadioShows | Curators | Categories | RecordLabels => {
                for (_, page) in pages_for_kind {
                    let data = page.get("data").and_then(Value::as_array);
                    for raw in data.into_iter().flatten() {
                        add_media(v, raw, kind, &mut out);
                        if primary_key == "stations" || kind == Stations {
                            add_related_radio_show(v, raw, &mut out);
                        }
                    }
                }
            }
        }
    }
    if let Some(top) = pages
        .pointer("/top/data")
        .or_else(|| pages.pointer("/topResults/data"))
        .and_then(Value::as_array)
    {
        parse_top(v, top, &mut out);
    }
    Ok(out)
}

fn remember_membership(item: &Value, kind: SearchSection, out: &mut CatalogSearchResults) {
    if let Some(saved) = item
        .pointer("/attributes/inLibrary")
        .and_then(Value::as_bool)
        && let Some(id) = non_empty_str(item.get("id"))
    {
        out.in_library.insert((kind, id.to_owned()), saved);
    }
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
            Some("playlists") => {
                if !out.playlists.iter().any(|p| p.id == id) {
                    let Some(playlist) =
                        parse_collection_summary(item, CatalogCollectionKind::Playlist)
                    else {
                        continue;
                    };
                    out.playlists.push(playlist);
                }
                Playlists
            }
            Some("stations") => {
                if is_radio_episode(item) {
                    add_media(v, item, RadioEpisodes, out);
                    RadioEpisodes
                } else {
                    add_media(v, item, Stations, out);
                    Stations
                }
            }
            Some("apple-curators") | Some("curators") => {
                if !out.categories.iter().any(|m| m.id == id)
                    && !out.radio_shows.iter().any(|m| m.id == id)
                {
                    add_media(v, item, Curators, out);
                }
                if out.categories.iter().any(|m| m.id == id) {
                    Categories
                } else if out.radio_shows.iter().any(|m| m.id == id) {
                    RadioShows
                } else {
                    Curators
                }
            }
            Some("record-labels") => {
                add_media(v, item, RecordLabels, out);
                RecordLabels
            }
            _ => continue,
        };
        if matches!(kind, Songs | Albums | Playlists) {
            remember_membership(item, kind, out);
        }
        let reference = (kind, id.to_owned());
        if !out.top.contains(&reference) {
            out.top.push(reference);
        }
    }
}

pub(super) fn is_radio_episode(item: &Value) -> bool {
    let attrs = &item["attributes"];
    non_empty_str(attrs.get("episodeNumber")).is_some()
        || attrs["episodeNumber"].is_number()
        || non_empty_str(attrs.get("streamingRadioSubType"))
            .is_some_and(|s| s.eq_ignore_ascii_case("Episode"))
}

fn add_media(root: &Value, raw: &Value, kind: SearchSection, out: &mut CatalogSearchResults) {
    use SearchSection::*;
    let item = resolve_map_node(root, raw);
    let target = match kind {
        Stations if is_radio_episode(item) => RadioEpisodes,
        other => other,
    };
    let dest = match target {
        Stations => &mut out.stations,
        RadioEpisodes => &mut out.radio_episodes,
        RadioShows => &mut out.radio_shows,
        Curators => &mut out.curators,
        Categories => &mut out.categories,
        RecordLabels => &mut out.record_labels,
        Top | Songs | Artists | Albums | Playlists => return,
    };
    if let Some(media) = parse_media(root, item, target)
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
        add_media(root, node, SearchSection::RadioShows, out);
    }
}

fn parse_media(root: &Value, item: &Value, section: SearchSection) -> Option<SearchMedia> {
    let attrs = item.get("attributes")?;
    let id = non_empty_str(item.get("id"))?.to_owned();
    let item_type = non_empty_str(item.get("type"));
    let catalog = item
        .pointer("/relationships/catalog/data/0")
        .map(|node| resolve_map_node(root, node))
        .and_then(|c| c.get("attributes"));
    let raw = non_empty_str(attrs.get("url"))
        .or_else(|| non_empty_str(catalog.and_then(|a| a.get("url"))));
    let browse_target = if section == SearchSection::RadioShows {
        radio_discovery::show_target(raw, &id)
    } else if item_type == Some("apple-curators") {
        Some(BrowseCategoryTarget::Curator(id.clone()))
    } else {
        None
    };
    let url = raw.and_then(radio_discovery::music_url);
    let station = matches!(
        section,
        SearchSection::Stations | SearchSection::RadioEpisodes
    ) && matches!(item_type, None | Some("stations"));
    let is_stream = station && is_station_stream(item);
    Some(SearchMedia {
        id,
        title: non_empty_str(attrs.get("name"))?.to_owned(),
        subtitle: non_empty_str(attrs.get("artistName"))
            .or_else(|| non_empty_str(attrs.get("stationProviderName")))
            .or_else(|| non_empty_str(attrs.get("showHostName")))
            .or_else(|| non_empty_str(attrs.get("shortName")))
            .unwrap_or_default()
            .to_owned(),
        artwork_url: extract_item_artwork_url(root, item, 600),
        url,
        playable: is_stream || (station && is_playable_on_demand_station(item)),
        is_stream,
        is_live: is_stream && attrs["isLive"] == true,
        browse_target,
    })
}

#[cfg(test)]
mod tests {
    use super::*;
    use SearchSection::*;
    use serde_json::json;

    #[test]
    fn catalog_section_order_tracks_server_ranking_and_falls_back_to_raw_order() {
        let parse = |meta| {
            parse_search_results_json(
                &json!({"results":{}, "meta":{"results":meta}}),
                false,
                0,
                10,
            )
            .unwrap()
            .section_order
        };
        assert_eq!(
            parse(
                json!({"order":["top","radio_episode","music_video","station","station"],"rawOrder":["station","radio_episode"]})
            ),
            [Top, RadioEpisodes, Stations]
        );
        assert_eq!(
            parse(json!({"order":["station","radio_episode"]})),
            [Stations, RadioEpisodes]
        );
        assert_eq!(
            parse(json!({"rawOrder":["artists","radio-episodes","stations"]})),
            [Artists, RadioEpisodes, Stations]
        );
        assert!(parse(json!({})).is_empty());
    }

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
        assert_eq!(q["with"], CATALOG_SEARCH_WITH);
        assert_eq!(q["extend"], "extendedAssetUrls,inLibrary");
        assert_eq!(q["include[stations]"], "radio-show");
        assert_eq!(q["types"], CATALOG_SEARCH_TYPES);
        assert!(!q["types"].contains("video"));
        assert!(!q["types"].contains("movie"));
        assert!(!q["types"].contains("tv-episodes"));
        assert!(!q.contains_key("include[music-videos]"));
        assert!(!q.contains_key("groups"));

        let library = url(true, None);
        assert_eq!(library.path(), "/v1/me/library/search");
        let q: HashMap<_, _> = library.query_pairs().collect();
        assert_eq!(
            q["types"],
            "library-songs,library-albums,library-artists,library-playlists"
        );
        assert_eq!(q["include[library-songs]"], "artists,catalog");
        assert!(!q.contains_key("with"));
        assert!(!q.contains_key("include[stations]"));

        for (library, section, expected_types, expected_group) in [
            (true, Albums, "library-albums", None),
            (false, Playlists, CATALOG_SEARCH_TYPES, Some("playlist")),
            (false, Stations, CATALOG_SEARCH_TYPES, Some("station")),
            (
                false,
                RadioEpisodes,
                CATALOG_SEARCH_TYPES,
                Some("radio_episode"),
            ),
            (false, RadioShows, CATALOG_SEARCH_TYPES, Some("radio_show")),
            (false, Curators, CATALOG_SEARCH_TYPES, Some("curator")),
            (false, Categories, CATALOG_SEARCH_TYPES, Some("category")),
            (
                false,
                RecordLabels,
                CATALOG_SEARCH_TYPES,
                Some("record_label"),
            ),
        ] {
            let single = url(library, Some(section));
            let q: HashMap<_, _> = single.query_pairs().collect();
            assert_eq!(q["types"], expected_types);
            assert_eq!(q["offset"], "17");
            assert_eq!(q.get("groups").map(AsRef::as_ref), expected_group);
        }
        assert!(search_url(AMP_API_BASE_URL, "us", "chill", true, Some(Stations), 0, 20).is_err());
    }

    #[test]
    fn catalog_membership_includes_top_only_entries_and_preserves_unknown() {
        let json = json!({"results":{
            "top":{"data":[{"id":"9","type":"albums","attributes":{"name":"Album","inLibrary":true}}]},
            "song":{"data":[
                {"id":"9","type":"songs","attributes":{"name":"Track","artistName":"Artist","inLibrary":false}},
                {"id":"8","type":"songs","attributes":{"name":"Guest","artistName":"Artist"}}
            ]},
            "playlist":{"data":[{"id":"pl.1","type":"playlists","attributes":{"name":"Playlist","inLibrary":true}}]}
        }});
        let page = parse_search_results_json(&json, false, 0, 20).unwrap();
        assert_eq!(
            page.in_library,
            HashMap::from([
                ((Albums, "9".into()), true),
                ((Songs, "9".into()), false),
                ((Playlists, "pl.1".into()), true),
            ])
        );
    }

    #[test]
    fn parses_live_server_bubbles_singular_keys_and_excludes_video_groups() {
        // Sanitized fixture modeled directly after live cn storefront `with=serverBubbles` response.
        let data = json!({"results":{
            "song":{"groupId":"song","next":"/v1/catalog/cn/search?groups=song&offset=20&term=chill&types=activities,albums,apple-curators,artists,curators,playlists,record-labels,songs,stations","data":[
                {"id":"1","type":"songs","attributes":{"name":"Calm Track","artistName":"Artist A","albumName":"Album A"},
                 "relationships":{"albums":{"data":[{"id":"10","type":"albums"}]}}}
            ]},
            "album":{"groupId":"album","data":[
                {"id":"10","type":"albums","attributes":{"name":"Night Album","artistName":"Artist A"}}
            ]},
            "artist":{"groupId":"artist","next":"/v1/catalog/cn/search?groups=artist&offset=21&term=chill","data":[
                {"id":"20","type":"artists","attributes":{"name":"Artist A","genreNames":["Chill"]}}
            ]},
            "playlist":{"groupId":"playlist","next":"/v1/catalog/cn/search?groups=playlist&offset=20&term=chill","data":[
                {"id":"pl.1","type":"playlists","attributes":{"name":"Chill Mix","curatorName":"Apple Music"}}
            ]},
            "station":{"groupId":"station","next":"/v1/catalog/cn/search?groups=station&offset=20&term=chill","data":[
                {"id":"ra.1","type":"stations","attributes":{
                    "name":"Chill Station","isLive":false,"kind":"editorial","mediaKind":"audio",
                    "playParams":{"format":"tracks"},"url":"https://music.apple.com/cn/station/ra.1"
                }}
            ]},
            "radio_episode":{"groupId":"radio_episode","next":"/v1/catalog/cn/search?groups=radio_episode&offset=20&term=chill","data":[
                {"id":"ra.ep1","type":"stations","attributes":{
                    "name":"Ep 1","isLive":false,"kind":"streaming","mediaKind":"audio",
                    "streamingRadioSubType":"Episode","playParams":{"format":"stream"},
                    "url":"https://music.apple.com/cn/station/ra.ep1"
                }}
            ]},
            "radio_show":{"groupId":"radio_show","data":[
                {"id":"1009001","type":"apple-curators","attributes":{
                    "name":"Host Radio","kind":"Show","showHostName":"Host A",
                    "url":"https://music.apple.com/cn/curator/host-radio"
                }}
            ]},
            "curator":{"groupId":"curator","data":[
                {"id":"1468001","type":"curators","attributes":{
                    "name":"Chill Curator","url":"https://music.apple.com/cn/curator/chill-curator"
                }},
                {"id":"1668001","type":"apple-curators","attributes":{
                    "name":"Apple Curator","shortName":"Curated",
                    "url":"https://music.apple.com/cn/curator/apple-curator"
                }}
            ]},
            "category":{"groupId":"category","data":[
                {"id":"1558001","type":"apple-curators","attributes":{
                    "name":"Relax","shortName":"Mood",
                    "url":"https://music.apple.com/cn/curator/relax"
                }}
            ]},
            "record_label":{"groupId":"record_label","data":[
                {"id":"1544001","type":"record-labels","attributes":{
                    "name":"Example Records","url":"https://music.apple.com/cn/label/example-records"
                }}
            ]},
            "music_video":{"groupId":"music_video","data":[
                {"id":"mv.1","type":"music-videos","attributes":{"name":"Ignore MV"}}
            ]},
            "video_extra":{"groupId":"video_extra","data":[
                {"id":"ve.1","type":"tv-episodes","attributes":{"name":"Ignore Video Extra"}}
            ]},
            "top":{"groupId":"top","data":[
                {"id":"1558001","type":"apple-curators","attributes":{"name":"Relax"}},
                {"id":"pl.1","type":"playlists","attributes":{"name":"Chill Mix"}},
                {"id":"pl.top","type":"playlists","attributes":{"name":"Top-Only Mix","curatorName":"Apple Music"}},
                {"id":"ra.1","type":"stations","attributes":{"name":"Chill Station"}},
                {"id":"1","type":"songs","attributes":{"name":"Calm Track"}}
            ]}
        }});
        let r = parse_search_results_json(&data, false, 0, 20).unwrap();
        assert_eq!(r.songs.len(), 1);
        assert_eq!(r.songs[0].album_id.as_deref(), Some("10"));
        assert_eq!(r.albums.len(), 1);
        assert_eq!(r.artists.len(), 1);
        assert_eq!(r.playlists.len(), 2);
        assert_eq!(r.playlists[1].id, "pl.top");
        assert_eq!(r.stations.len(), 1);
        assert!(r.stations[0].playable);
        assert!(r.stations[0].browse_target.is_none());
        assert_eq!(r.radio_episodes.len(), 1);
        assert!(r.radio_episodes[0].playable && r.radio_episodes[0].is_stream);
        assert_eq!(r.radio_shows.len(), 1);
        assert_eq!(r.radio_shows[0].subtitle, "Host A");
        assert_eq!(
            r.radio_shows[0].browse_target,
            Some(BrowseCategoryTarget::Curator("1009001".into()))
        );
        assert_eq!(r.curators.len(), 2);
        assert!(r.curators[0].browse_target.is_none());
        assert_eq!(
            r.curators[1].browse_target,
            Some(BrowseCategoryTarget::Curator("1668001".into()))
        );
        assert_eq!(r.categories.len(), 1);
        assert_eq!(
            r.categories[0].browse_target,
            Some(BrowseCategoryTarget::Curator("1558001".into()))
        );
        assert_eq!(r.record_labels.len(), 1);
        assert_eq!(r.record_labels[0].title, "Example Records");
        assert_eq!(
            r.top,
            [
                (Categories, "1558001".into()),
                (Playlists, "pl.1".into()),
                (Playlists, "pl.top".into()),
                (Stations, "ra.1".into()),
                (Songs, "1".into()),
            ]
        );
        assert_eq!(
            r.next_offsets,
            HashMap::from([
                (Songs, 20),
                (Artists, 21),
                (Playlists, 20),
                (Stations, 20),
                (RadioEpisodes, 20),
            ])
        );
    }

    #[test]
    fn legacy_plural_keys_and_station_splits_remain_supported() {
        let data = json!({"results":{
            "songs":{"next":"/v1/catalog/us/search?offset=24&types=songs","data":[
                {"id":"1","type":"songs","attributes":{"name":"One"}}
            ]},
            "artists":{"data":[{"id":"1","type":"artists","attributes":{"name":"Band"}}]},
            "playlists":{"data":[{"id":"pl.1","type":"playlists","attributes":{"name":"Mix"}}]},
            "apple-curators":{"data":[{"id":"ac.1","type":"apple-curators","attributes":{"name":"Mood"}}]},
            "record-labels":{"data":[{"id":"rl.1","type":"record-labels","attributes":{"name":"Label"}}]},
            "topResults":{"data":[
                {"type":"artists","id":"1"},
                {"type":"albums","id":"3","attributes":{"name":"Top-only"}},
                {"type":"songs","id":"1"}, {"type":"songs","id":"1"},
                {"type":"songs","id":"missing"}, {"type":"playlists","id":"pl.1"}
            ]},
            "stations":{"next":"/v1/catalog/us/search?types=stations&offset=15","data":[
                {"id":"ra.1","attributes":{"name":"Show","episodeNumber":"12","isLive":false}},
                {"id":"ra.2","attributes":{"name":"Tracks","isLive":false,"playParams":{"format":"tracks"}}},
                {"id":"ra.3","attributes":{"name":"Replay","streamingRadioSubType":"Episode"}},
                {"id":"ra.4","attributes":{"name":"Live","isLive":true,"url":"https://music.apple.com/us/station/ra.4"}},
                {"id":"ra.7","attributes":{"name":"Live Audio","isLive":true,"playParams":{"format":"stream"}}}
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
                (Songs, "1".into()),
                (Playlists, "pl.1".into()),
            ]
        );
        assert_eq!(r.albums[0].name, "Top-only");
        assert_eq!(r.songs.len(), 1);
        assert_eq!(r.playlists.len(), 1);
        assert_eq!(r.curators.len(), 1);
        assert_eq!(r.record_labels.len(), 1);
        assert_eq!(r.radio_episodes.len(), 3);
        assert_eq!(r.stations.len(), 3);
        assert!(!r.stations[0].is_live);
        assert!(r.stations[2].is_live && r.stations[2].playable);
        assert!(r.stations[0].playable);
        assert!(!r.stations[1].playable);
        assert!(r.stations[1].url.is_some());
        assert_eq!(r.radio_shows.len(), 1);
        assert_eq!(r.next_offsets, HashMap::from([(Songs, 24), (Stations, 15)]));
    }

    #[test]
    fn library_preserves_navigation_and_playback_ids() {
        let data = json!({"results":{
            "library-songs":{"next":"/v1/me/library/search?offset=7","data":[
                {"id":"i.a","attributes":{"name":"Mapped","playParams":{"catalogId":"42"}},
                 "relationships":{"catalog":{"data":[{"id":"42","relationships":{"albums":{"data":[{"id":"99"}]}}}]}}},
                {"id":"i.b","attributes":{"name":"Personal"},
                 "relationships":{"albums":{"data":[{"id":"l.1"}]}}}
            ]},
            "library-albums":{"data":[{"id":"l.1","attributes":{"name":"Album"},"relationships":{"catalog":{"data":[{"id":"99"}]}}}]},
            "library-playlists":{"data":[{"id":"p.1","attributes":{"name":"Mix"}}]},
            "library-artists":{"data":[{"id":"r.1","attributes":{"name":"Band"},"relationships":{"catalog":{"data":[{"id":"31"}]}}}]},
            "library-music-videos":{"data":[{"id":"v.a","attributes":{"name":"Video"}}]}
        }});
        let r = parse_search_results_json(&data, true, 5, 2).unwrap();
        assert_eq!(r.songs[0].id, "42");
        assert_eq!(r.songs[0].library_id.as_deref(), Some("i.a"));
        assert_eq!(r.songs[0].album_id.as_deref(), Some("99"));
        assert_eq!(r.songs[1].id, "i.b");
        assert_eq!(r.songs[1].album_id.as_deref(), Some("l.1"));
        assert_eq!(r.albums[0].id, "l.1");
        assert_eq!(r.albums[0].catalog_id.as_deref(), Some("99"));
        assert_eq!(r.playlists[0].id, "p.1");
        assert_eq!(r.artists[0].id, "r.1");
        assert_eq!(r.artists[0].catalog_id.as_deref(), Some("31"));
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
        assert_eq!(parsed.stations[0].title, "Radio");
        assert_eq!(parsed.radio_shows[0].title, "Program");
    }
}
