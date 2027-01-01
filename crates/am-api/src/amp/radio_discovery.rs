//! Radio includes playable catalog media and editorial destinations. Only
//! station resources may enter the live or on-demand playback paths.
use super::*;
use url::Url;

fn apple_url(raw: &str) -> Option<Url> {
    let mut url = Url::parse(raw).ok()?;
    if url.scheme() != "https"
        || !matches!(url.host_str(), Some("music.apple.com" | "itunes.apple.com"))
        || !url.username().is_empty()
        || url.password().is_some()
        || url.port().is_some()
    {
        return None;
    }
    url.set_fragment(None);
    Some(url)
}

pub(super) fn music_url(raw: &str) -> Option<String> {
    let mut url = apple_url(raw)?;
    url.set_query(None);
    (url.host_str() == Some("music.apple.com")).then(|| url.into())
}

fn numeric_id(id: &str) -> bool {
    !id.is_empty() && id.bytes().all(|b| b.is_ascii_digit())
}

/// Keep the public AMP slug if possible. A queue's live: prefix, private
/// resource IDs and arbitrary URL components must never enter a shared link.
pub fn station_link(storefront: &str, id: &str, raw: Option<&str>) -> Option<String> {
    if let Some(url) = raw.and_then(music_url) {
        return Some(url);
    }
    let id = am_core::live_station_id(id).unwrap_or(id);
    let sf = normalize_storefront(storefront);
    let public_id = numeric_id(id)
        || id.strip_prefix("ra.").is_some_and(|suffix| {
            !suffix.is_empty()
                && suffix
                    .bytes()
                    .all(|b| b.is_ascii_alphanumeric() || matches!(b, b'-' | b'_' | b'.'))
        });
    (public_id && sf.len() == 2 && sf.bytes().all(|b| b.is_ascii_alphabetic()))
        .then(|| format!("https://music.apple.com/{sf}/station/{id}"))
}

pub(super) fn media_kind(node: &Value, resource: &str, id: &str) -> Option<DiscoveryItemKind> {
    let attrs = &node["attributes"];
    let raw = non_empty_str(attrs.get("url"));
    match resource {
        "stations" if attrs["isLive"] != true && is_station_stream(node) => {
            Some(DiscoveryItemKind::RadioEpisodeStream)
        }
        "stations" | "radio-episodes"
            if attrs["isLive"] != true
                && (resource == "radio-episodes" || search::is_radio_episode(node)) =>
        {
            // An episode number alone does not disqualify a tracks station.
            if resource == "stations" && is_playable_on_demand_station(node) {
                Some(DiscoveryItemKind::Station)
            } else {
                Some(DiscoveryItemKind::RadioEpisode(raw.and_then(music_url)))
            }
        }
        "apple-curators" | "radio-shows" => show_target(raw, id)
            .map(DiscoveryItemKind::Browse)
            .or_else(|| raw.and_then(music_url).map(DiscoveryItemKind::RadioLink)),
        _ => None,
    }
}

pub(super) fn show_target(raw: Option<&str>, id: &str) -> Option<BrowseCategoryTarget> {
    raw.and_then(destination)
        .map(|(_, target)| target)
        .or_else(|| numeric_id(id).then(|| BrowseCategoryTarget::Curator(id.to_owned())))
}

// AMP still emits legacy iTunes links. Only public numeric IDs cross the
// navigation boundary. Never forward the link's query to an editorial request.
fn destination(raw: &str) -> Option<(String, BrowseCategoryTarget)> {
    let url = apple_url(raw)?;
    let (country, route, id) = if url.host_str() == Some("itunes.apple.com") {
        let id = extract_query_param(raw, "fcId")?;
        if url.path() == "/WebObjects/MZStore.woa/wa/viewMultiRoom" {
            (extract_query_param(raw, "cc")?, "multi-room", id)
        } else {
            let mut segments = url.path_segments()?;
            let country = segments.next()?;
            if segments.next()? != "collection" {
                return None;
            }
            (country.to_owned(), "room", id)
        }
    } else {
        let mut segments = url.path_segments()?;
        let country = segments.next()?;
        let route = segments.next()?;
        let id = segments.rfind(|s| !s.is_empty())?;
        (country.to_owned(), route, id.to_owned())
    };
    if country.len() != 2 || !country.bytes().all(|b| b.is_ascii_alphabetic()) || !numeric_id(&id) {
        return None;
    }
    let target = match route {
        "room" => BrowseCategoryTarget::Room(id.clone()),
        "multi-room" => BrowseCategoryTarget::RadioShow(id.clone()),
        "curator" => BrowseCategoryTarget::Curator(id.clone()),
        "grouping" if !is_music_videos_grouping(&id) => BrowseCategoryTarget::Grouping(id.clone()),
        _ => return None,
    };
    Some((id, target))
}

// Evaluate the single-show tile and the show's own art together. On ties
// prefer the editor's tile. A 4:1 banner is the only option on CN show rails.
pub(super) fn show_cover_url(tile: Option<&Value>, show: &Value) -> Option<String> {
    tile.into_iter()
        .chain([show])
        .flat_map(|attrs| {
            attrs.get("artwork").into_iter().chain(
                attrs["editorialArtwork"]
                    .as_object()
                    .into_iter()
                    .flat_map(|art| art.values()),
            )
        })
        .filter(|art| artwork_obj_is_wide(art))
        .filter_map(|art| {
            let distance = (artwork_obj_aspect_ratio(art)? - 68.0 / 39.0).abs();
            // The CDN's bb mode would return just 800×200 for a 4:1 original.
            let url = format_artwork_url_crop(non_empty_str(art.get("url"))?, 800, 459, "sr")?;
            Some((distance, url))
        })
        .min_by(|a, b| a.0.total_cmp(&b.0))
        .map(|(_, url)| url)
}

pub(super) fn links(node: &Value, hero: bool) -> impl Iterator<Item = DiscoveryItem> + '_ {
    let attrs = &node["attributes"];
    let show = attrs.get("link").map(|link| (link, true));
    let more = attrs["links"]
        .as_array()
        .into_iter()
        .flatten()
        .map(|l| (l, false));
    show.into_iter()
        .chain(more)
        .filter_map(move |(link, is_show)| {
            let raw = non_empty_str(link.get("url"))?;
            let (id, kind) = if let Some((id, target)) = destination(raw) {
                (id, DiscoveryItemKind::Browse(target))
            } else if is_show {
                let url = music_url(raw)?;
                (url.clone(), DiscoveryItemKind::RadioLink(url))
            } else {
                return None;
            };
            let title = if is_show {
                non_empty_str(attrs.get("designTag"))
            } else {
                None
            }
            .or_else(|| non_empty_str(link.get("label")))?;
            let wide = if hero {
                wide_artwork_url(Some(attrs), None)
            } else if is_show {
                show_cover_url(None, attrs)
            } else {
                None
            };
            Some(DiscoveryItem {
                badge: non_empty_str(attrs.get("designBadge")).map(str::to_owned),
                station_url: None,
                id,
                kind,
                title: title.to_owned(),
                subtitle: String::new(),
                has_wide_artwork: wide.is_some(),
                artwork_url: wide.or_else(|| extract_best_artwork_url(attrs)),
                has_portrait_artwork: false,
                song: None,
                is_library: false,
            })
        })
}

impl<S: SecretStorage> AmpClient<S> {
    pub async fn fetch_radio_room(
        &self,
        storefront: &str,
        id: &str,
    ) -> Result<RadioPageData, AmpError> {
        self.fetch_radio_collection(storefront, "rooms", id).await
    }

    pub async fn fetch_radio_show(
        &self,
        storefront: &str,
        id: &str,
    ) -> Result<RadioPageData, AmpError> {
        self.fetch_radio_collection(storefront, "multirooms", id)
            .await
    }

    async fn fetch_radio_collection(
        &self,
        storefront: &str,
        resource: &str,
        id: &str,
    ) -> Result<RadioPageData, AmpError> {
        if !numeric_id(id) {
            return Err(AmpError::Parse("无效的广播分类 ID".into()));
        }
        let sf = normalize_storefront(storefront);
        let lang = amp_locale_tag();
        let url = format!(
            "{}/v1/editorial/{sf}/{resource}/{id}?art[url]=c,f&extend=editorialArtwork,uber&format[resources]=map&include[stations]=events,radio-show&omit[resource:artists]=autos&l={lang}&platform=web",
            self.base_url
        );
        let json = self.get_json_with_auth(&url, false).await?;
        Ok(parse_radio_collection(&json))
    }
}

fn banner_artwork(attrs: &Value) -> Option<(String, (u32, u32))> {
    [
        "/uber/masterArt",
        "/editorialArtwork/subscriptionHero",
        "/editorialArtwork/superHeroWide",
        "/editorialArtwork/storeFlowcase",
        "/artwork",
    ]
    .into_iter()
    .filter_map(|path| attrs.pointer(path))
    .filter(|art| artwork_obj_is_wide(art))
    .find_map(|art| {
        let width = u32::try_from(art["width"].as_u64()?).ok()?;
        let height = u32::try_from(art["height"].as_u64()?).ok()?;
        let target_height = (1200.0 * f64::from(height) / f64::from(width)).round() as u32;
        let url = format_artwork_url_wh(non_empty_str(art.get("url"))?, 1200, target_height)?;
        Some((url, (width, height)))
    })
}

fn read_header(page: &mut RadioPageData, attrs: &Value) {
    if page.hero_artwork_url.is_none()
        && let Some((url, size)) = banner_artwork(attrs)
    {
        page.hero_artwork_url = Some(url);
        page.hero_artwork_size = Some(size);
    }
    if page.description.is_none() {
        page.description = ["standard", "short"].into_iter().find_map(|key| {
            attrs["editorialNotes"][key]
                .as_str()
                .and_then(clean_editorial_text)
        });
    }
}

pub(super) fn parse_curator_grouping(root: &Value, id: &str) -> RadioPageData {
    let mut page = RadioPageData {
        shelves: parse_editorial_groupings_map_json(root, true),
        ..Default::default()
    };
    read_header(
        &mut page,
        &root["resources"]["apple-curators"][id]["attributes"],
    );
    if let Some(raw) = root.pointer("/data/0") {
        read_header(&mut page, &resolve_map_node(root, raw)["attributes"]);
    }
    page
}

// A room owns its contents directly. A multiroom orders its shelves through
// children, whose order can differ from the keys in the resources map.
fn parse_radio_collection(root: &Value) -> RadioPageData {
    let mut page = RadioPageData::default();
    let mut seen = HashSet::new();
    for raw in root["data"].as_array().into_iter().flatten() {
        let node = resolve_map_node(root, raw);
        let children = match raw["type"].as_str() {
            Some("rooms") => std::slice::from_ref(raw),
            Some("multirooms") => node["relationships"]["children"]["data"]
                .as_array()
                .map_or(&[][..], Vec::as_slice),
            _ => continue,
        };
        read_header(&mut page, &node["attributes"]);
        for child in children {
            let element = resolve_map_node(root, child);
            let attrs = &element["attributes"];
            // In CN the multiroom introduction is an editorial text element,
            // not an editorialNotes field on the multiroom itself.
            let kind = &attrs["editorialElementKind"];
            if page.description.is_none() && (kind == "404" || kind == 404) {
                page.description = attrs["description"].as_str().and_then(clean_editorial_text);
            }
            if let Some(id) = non_empty_str(child.get("id")) {
                collect_editorial_element(root, id, element, true, &mut seen, &mut page.shelves);
            }
        }
    }
    page
}

pub(super) fn supplement_live(shelves: &mut Vec<DiscoveryShelf>, stations: Vec<SearchMedia>) {
    let items: Vec<_> = stations
        .into_iter()
        .filter(|s| s.is_live)
        .map(|s| DiscoveryItem {
            badge: None,
            station_url: s.url,
            id: s.id,
            kind: DiscoveryItemKind::LiveStation,
            title: s.title,
            subtitle: s.subtitle,
            artwork_url: s.artwork_url,
            has_portrait_artwork: false,
            has_wide_artwork: false,
            song: None,
            is_library: false,
        })
        .collect();
    if !items.is_empty() {
        let after_hero = shelves.iter().take_while(|s| s.is_hero).count();
        shelves.insert(
            after_hero,
            DiscoveryShelf {
                id: "live-fm".into(),
                title: "Live Radio".into(),
                is_hero: false,
                is_wide_hero: false,
                items,
            },
        );
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use serde_json::json;

    #[test]
    fn radio_preserves_live_children_show_cards_and_explore_links_in_tab_order() {
        let root = json!({
            "data":[{"type":"groupings","id":"g"}],
            "resources":{
                "groupings":{"g":{"relationships":{"tabs":{"data":[{"type":"editorial-elements","id":"tab"}]}}}},
                "editorial-elements":{
                    "tab":{"relationships":{"children":{"data":[
                        {"type":"editorial-elements","id":"live"},
                        {"type":"editorial-elements","id":"shows"},
                        {"type":"editorial-elements","id":"explore"}
                    ]}}},
                    "live":{"attributes":{"editorialElementKind":"488"},"relationships":{"children":{"data":[
                        {"id":"tile","attributes":{},"relationships":{"contents":{"data":[{"type":"stations","id":"ra.live"}]}}}
                    ]}}},
                    "shows":{"attributes":{"name":"Hosts","editorialElementKind":"385"},"relationships":{"children":{"data":[
                        {"id":"show","attributes":{"editorialElementKind":"394","designTag":"Example Show",
                            "link":{"url":"https://itunes.apple.com/WebObjects/MZStore.woa/wa/viewMultiRoom?cc=us&fcId=123"}}}
                    ]}}},
                    "explore":{"attributes":{"name":"Explore More","links":[
                        {"label":"Jazz","url":"https://itunes.apple.com/us/collection/jazz/id9?fcId=9"},
                        {"label":"Ignored","url":"https://music.apple.com.example.test/us/room/9"}
                    ]}}
                },
                "stations":{"ra.live":{"type":"stations","id":"ra.live","attributes":{
                    "isLive":true,"mediaKind":"audio","playParams":{"format":"stream","hasDrm":true},
                    "url":"https://music.apple.com/cn/station/example-live/ra.live"
                }}}
            }
        });
        let shelves = parse_editorial_groupings_map_json(&root, true);
        assert_eq!(
            shelves.iter().map(|s| s.id.as_str()).collect::<Vec<_>>(),
            ["live", "shows", "explore"]
        );
        assert_eq!(shelves[0].items[0].kind, DiscoveryItemKind::LiveStation);
        assert_eq!(
            shelves[0].items[0].station_url.as_deref(),
            Some("https://music.apple.com/cn/station/example-live/ra.live")
        );
        assert_eq!(shelves[1].items[0].title, "Example Show");
        assert_eq!(
            shelves[1].items[0].kind,
            DiscoveryItemKind::Browse(BrowseCategoryTarget::RadioShow("123".into()))
        );
        assert_eq!(shelves[2].items.len(), 1);
        assert_eq!(
            shelves[2].items[0].kind,
            DiscoveryItemKind::Browse(BrowseCategoryTarget::Room("9".into()))
        );
    }

    #[test]
    fn radio_show_cards_use_source_dimensions_before_square_cropping() {
        let art = |width, height| {
            json!({
                "width":width, "height":height, "url":"https://example.org/show/{w}x{h}{c}.{f}"
            })
        };
        let root = json!({"resources":{"editorial-elements":{"shelf":{
            "attributes":{"name":"Any localized title","editorialElementKind":"385"},
            "relationships":{"children":{"data":[
                {"id":"link","attributes":{
                    "link":{"url":"https://music.apple.com/cn/multi-room/123","label":"Host"},
                    "artwork":art(1350,1000)
                }},
                {"id":"tile","attributes":{"artwork":art(1600,900)},
                    "relationships":{"contents":{"data":[{"id":"456","type":"radio-shows","attributes":{"name":"Tile"}}]}}},
                {"id":"group","attributes":{"artwork":art(2000,500)},
                    "relationships":{"contents":{"data":[
                        {"id":"789","type":"apple-curators","attributes":{"name":"Program","artwork":art(2040,1170)}},
                        {"id":"790","type":"apple-curators","attributes":{"name":"Square","artwork":art(600,600),
                            "editorialArtwork":{"subscriptionHero":art(2000,500)}}},
                        {"id":"ra.tracks","type":"stations","attributes":{"name":"Station","artwork":art(4320,1080),
                            "isLive":false,"playParams":{"format":"tracks"}}}
                    ]}}}
            ]}}
        }}}});
        let page = dedup_editorial_radio_shelves(parse_editorial_groupings_map_json(&root, true));
        let shelf = &page.shelves[0];
        assert!(!shelf.is_hero);
        assert_eq!(shelf.items.len(), 5);
        for item in &shelf.items[..4] {
            assert!(item.has_wide_artwork);
            assert_eq!(
                item.artwork_url.as_deref(),
                Some("https://example.org/show/800x459sr.jpg")
            );
        }
        assert!(!shelf.items[4].has_wide_artwork);
        for artwork in [
            art(1349, 1000),
            art(1000, 0),
            json!({"url":"https://example.org/show"}),
        ] {
            assert!(show_cover_url(None, &json!({"artwork":artwork})).is_none());
        }
    }

    #[test]
    fn radio_show_art_matches_the_rail_across_tile_and_show_fields() {
        let tile = json!({
            "artwork":{"width":4320,"height":1080,"url":"https://example.org/banner"},
            "editorialArtwork":{
                "storeFlowcase":{"width":1600,"height":900,"url":"https://example.org/tile"},
                "broken":{"width":680,"height":390,"url":"invalid"}
            }
        });
        let show = json!({"editorialArtwork":{
            "anotherWideField":{"width":2040,"height":1170,"url":"https://example.org/show"}
        }});
        assert_eq!(
            show_cover_url(Some(&tile), &show).as_deref(),
            Some("https://example.org/show")
        );
        assert_eq!(
            show_cover_url(None, &tile).as_deref(),
            Some("https://example.org/tile")
        );
        assert_eq!(
            show_cover_url(None, &json!({"artwork":tile["artwork"]})).as_deref(),
            Some("https://example.org/banner")
        );
    }

    #[test]
    fn radio_hero_keeps_badge_description_and_wide_art_after_dedup() {
        let mut root = json!({
            "resources":{"editorial-elements":{"hero":{
                "attributes":{"editorialElementKind":"316"},
                "relationships":{"children":{"data":[{
                    "id":"tile","attributes":{"editorialElementKind":"320",
                        "designBadge":"推荐单集","designTag":"Episode description",
                        "artwork":{"width":4320,"height":1080,"url":"https://example.org/tile/{w}x{h}{c}.{f}"}},
                    "relationships":{"contents":{"data":[{"type":"stations","id":"ra.sample"}]}}
                }]}}
            }},"stations":{"ra.sample":{"type":"stations","id":"ra.sample","attributes":{
                "isLive":false,"name":"Episode","mediaKind":"audio","streamingRadioSubType":"Episode",
                "playParams":{"format":"stream","hasDrm":true},
                "url":"https://music.apple.com/us/station/example/ra.sample?ref=test#part",
                "editorialArtwork":{
                    "superHeroTall":{"width":1680,"height":2240,"url":"https://example.org/tall/{w}x{h}{c}.{f}"},
                    "superHeroWide":{"width":4320,"height":1800,"url":"https://example.org/wide/{w}x{h}{c}.{f}"},
                    "subscriptionHero":{"width":4320,"height":1080,"url":"https://example.org/hero/{w}x{h}{c}.{f}"},
                    "storeFlowcase":{"width":2040,"height":1170,"url":"https://example.org/flow/{w}x{h}{c}.{f}"}
                }
            }}}}
        });
        for (expected, remove) in [
            ("flow", "storeFlowcase"),
            ("hero", "subscriptionHero"),
            ("wide", "superHeroWide"),
            ("tile", "artwork"),
        ] {
            let page =
                dedup_editorial_radio_shelves(parse_editorial_groupings_map_json(&root, true));
            let shelf = &page.shelves[0];
            assert!(shelf.is_hero && shelf.is_wide_hero);
            let item = &shelf.items[0];
            assert_eq!(item.badge.as_deref(), Some("推荐单集"));
            assert_eq!(item.title, "Episode");
            assert_eq!(item.subtitle, "Episode description");
            assert!(item.has_wide_artwork && !item.has_portrait_artwork);
            assert_eq!(
                item.artwork_url,
                Some(format!("https://example.org/{expected}/800x459sr.jpg"))
            );
            assert_eq!(
                item.station_url.as_deref(),
                Some("https://music.apple.com/us/station/example/ra.sample")
            );
            assert_eq!(item.kind, DiscoveryItemKind::RadioEpisodeStream);
            root["resources"]["stations"]["ra.sample"]["attributes"]["editorialArtwork"][remove] =
                Value::Null;
        }
    }

    #[test]
    fn room_links_and_mapped_station_contents_stay_in_app() {
        let node = json!({"attributes":{"links":[
            {"label":"Pop","url":"https://music.apple.com/cn/room/1149214330?ref=test"},
            {"label":"Other","url":"https://itunes.apple.com/cn/collection/example/id7?fcId=7"},
            {"label":"Bad id","url":"https://music.apple.com/cn/room/7%2F8"},
            {"label":"Bad host","url":"https://example.com/cn/room/9"},
            {"label":"Bad scheme","url":"http://itunes.apple.com/cn/collection/a/id1?fcId=1"}
        ]}});
        let cards = links(&node, false).collect::<Vec<_>>();
        assert_eq!(cards.len(), 2);
        assert_eq!(
            cards[0].kind,
            DiscoveryItemKind::Browse(BrowseCategoryTarget::Room("1149214330".into()))
        );
        assert_eq!(
            cards[1].kind,
            DiscoveryItemKind::Browse(BrowseCategoryTarget::Room("7".into()))
        );
        let root = json!({"data":[{"type":"rooms","id":"7"}],"resources":{
            "rooms":{"7":{"attributes":{"title":"Pop","editorialElementKind":"345"},"relationships":{"contents":{"data":[
                {"type":"stations","id":"ra.b"},{"type":"stations","id":"ra.a"},{"type":"stations","id":"ra.b"},
                {"type":"music-videos","id":"video"}
            ]}}}},
            "stations":{
                "ra.a":{"attributes":{"name":"A","isLive":false,"playParams":{"format":"tracks"},"url":"https://music.apple.com/cn/station/pop/ra.a?ref=test"}},
                "ra.b":{"attributes":{"name":"B","isLive":false,"playParams":{"format":"tracks"}}}
            }
        }});
        let page = parse_radio_collection(&root);
        assert!(page.hero_artwork_url.is_none() && page.description.is_none());
        let shelves = page.shelves;
        assert_eq!(shelves.len(), 1);
        assert_eq!(
            shelves[0].items[1].station_url.as_deref(),
            Some("https://music.apple.com/cn/station/pop/ra.a")
        );
        assert_eq!(shelves[0].title, "Pop");
        assert_eq!(
            shelves[0]
                .items
                .iter()
                .map(|item| item.id.as_str())
                .collect::<Vec<_>>(),
            ["ra.b", "ra.a"]
        );
        assert!(
            shelves[0]
                .items
                .iter()
                .all(|item| item.kind == DiscoveryItemKind::Station)
        );
    }

    #[test]
    fn radio_header_prefers_page_metadata_and_uses_the_intro_only_as_a_fallback() {
        let mut root = json!({"data":[{"type":"multirooms","id":"1"}],"resources":{
            "multirooms":{"1":{"attributes":{
                "editorialArtwork":{"subscriptionHero":{"width":4320,"height":1080,"url":"https://example.org/banner/{w}x{h}{c}.{f}"}},
                "editorialNotes":{"standard":"<p>First &amp; second</p>","short":"Short"}
            },"relationships":{"children":{"data":[{"type":"editorial-elements","id":"intro"}]}}}},
            "editorial-elements":{"intro":{"attributes":{"editorialElementKind":"404","description":"<p>Introduction</p>"}}}
        }});
        let page = parse_radio_collection(&root);
        assert_eq!(
            page.hero_artwork_url.as_deref(),
            Some("https://example.org/banner/1200x300bb.jpg")
        );
        assert_eq!(page.description.as_deref(), Some("First & second"));
        assert_eq!(page.hero_artwork_size, Some((4320, 1080)));
        root["resources"]["multirooms"]["1"]["attributes"]["editorialNotes"]["standard"] =
            json!("  ");
        assert_eq!(
            parse_radio_collection(&root).description.as_deref(),
            Some("Short")
        );
        root["resources"]["multirooms"]["1"]["attributes"] = json!({
            "uber":{"masterArt":{"width":4320,"height":1080,"url":"https://example.org/show/{w}x{h}{c}.{f}"}}
        });
        let page = parse_radio_collection(&root);
        assert_eq!(
            page.hero_artwork_url.as_deref(),
            Some("https://example.org/show/1200x300bb.jpg")
        );
        assert_eq!(page.description.as_deref(), Some("Introduction"));
        assert!(page.shelves.is_empty());
    }

    #[test]
    fn curator_header_uses_only_the_requested_curator() {
        let root = json!({"data":[{"type":"groupings","id":"g"}],"resources":{
            "apple-curators":{
                "1":{"attributes":{"editorialNotes":{"standard":"Unrelated host"}}},
                "2":{"attributes":{
                    "editorialNotes":{"short":"Host"},
                    "editorialArtwork":{"superHeroWide":{"width":4320,"height":1800,"url":"https://example.org/host/{w}x{h}{c}.{f}"}}
                }}
            }
        }});
        let page = parse_curator_grouping(&root, "2");
        assert_eq!(page.description.as_deref(), Some("Host"));
        assert_eq!(
            page.hero_artwork_url.as_deref(),
            Some("https://example.org/host/1200x500bb.jpg")
        );
        assert_eq!(page.hero_artwork_size, Some((4320, 1800)));
        assert!(parse_curator_grouping(&root, "3").description.is_none());
    }

    #[test]
    fn multiroom_orders_episode_and_playlist_shelves_and_filters_video() {
        let root = json!({"data":[{"type":"multirooms","id":"1"}],"resources":{
            "multirooms":{"1":{"relationships":{"children":{"data":[
                {"type":"editorial-elements","id":"z"},{"type":"editorial-elements","id":"v"},{"type":"editorial-elements","id":"a"}
            ]}}}},
            "editorial-elements":{
                "a":{"attributes":{"title":"Playlists"},"relationships":{"contents":{"data":[{"type":"playlists","id":"pl.demo","attributes":{"name":"Mix"}}]}}},
                "v":{"attributes":{"title":"Videos"},"relationships":{"contents":{"data":[{"type":"uploaded-videos","id":"video"}]}}},
                "z":{"attributes":{"title":"Episodes"},"relationships":{"contents":{"data":[
                    {"id":"ra.1","type":"stations","attributes":{"name":"Replay","isLive":false,"streamingRadioSubType":"Episode","playParams":{"format":"stream","hasDrm":true}}},
                    {"id":"ra.2","type":"stations","attributes":{"name":"Tracks","episodeNumber":2,"isLive":false,"playParams":{"format":"tracks"}}},
                    {"id":"3","type":"apple-curators","attributes":{"name":"Host","kind":"Show"}}
                ]}}}
            }
        }});
        let shelves = parse_radio_collection(&root).shelves;
        assert_eq!(
            shelves.iter().map(|s| s.title.as_str()).collect::<Vec<_>>(),
            ["Episodes", "Playlists"]
        );
        assert_eq!(
            shelves[0].items[0].kind,
            DiscoveryItemKind::RadioEpisodeStream
        );
        assert_eq!(shelves[0].items[1].kind, DiscoveryItemKind::Station);
        assert_eq!(
            shelves[0].items[2].kind,
            DiscoveryItemKind::Browse(BrowseCategoryTarget::Curator("3".into()))
        );
        assert_eq!(shelves[1].items[0].kind, DiscoveryItemKind::Playlist);
    }

    #[test]
    fn public_station_links_use_the_canonical_amp_url_or_a_safe_catalog_id() {
        let canonical = "https://music.apple.com/us/station/sample/ra.demo";
        assert_eq!(
            station_link("cn", "ra.demo", Some(canonical)).as_deref(),
            Some(canonical)
        );
        for raw in [
            None,
            Some("https://music.apple.com.invalid/us/station/ra.2"),
        ] {
            assert_eq!(
                station_link("cn", &am_core::live_track_id("ra.1"), raw).as_deref(),
                Some("https://music.apple.com/cn/station/ra.1")
            );
        }
        assert_eq!(
            station_link("jp", "123", None).as_deref(),
            Some("https://music.apple.com/jp/station/123")
        );
        for id in ["ra.", "ra.a/../b", "ra.a?ref=x", "i.private", ""] {
            assert!(station_link("us", id, None).is_none());
        }
    }

    #[test]
    fn non_station_episodes_and_missing_or_video_streams_stay_out_of_playback() {
        for (resource, params) in [
            ("radio-episodes", json!({"format":"stream"})),
            ("stations", Value::Null),
            ("stations", json!({"format":"stream","mediaType":1})),
        ] {
            let node = json!({"attributes":{"name":"Replay","isLive":false,
                "streamingRadioSubType":"Episode","playParams":params}});
            assert_eq!(
                media_kind(&node, resource, "ra.1"),
                Some(DiscoveryItemKind::RadioEpisode(None))
            );
        }
    }

    #[test]
    fn search_distinguishes_show_navigation_tracks_and_episode_streams() {
        let page = search::parse_search_results_json(&json!({"results":{
            "radio_show":{"data":[
                {"type":"radio-shows","id":"show.a","attributes":{"name":"A","url":"https://music.apple.com/us/curator/a/123"}},
                {"type":"radio-shows","id":"show.b","attributes":{"name":"B","url":"https://music.apple.com/us/multi-room/456"}}
            ]},
            "radio_episode":{"data":[
                {"type":"stations","id":"ra.1","attributes":{"name":"Tracks","isLive":false,"playParams":{"format":"tracks"}}},
                {"type":"stations","id":"ra.2","attributes":{"name":"Stream","isLive":false,"playParams":{"format":"stream","hasDrm":true}}}
            ]}
        }}),false,0,20).unwrap();
        assert_eq!(
            page.radio_shows[0].browse_target,
            Some(BrowseCategoryTarget::Curator("123".into()))
        );
        assert_eq!(
            page.radio_shows[1].browse_target,
            Some(BrowseCategoryTarget::RadioShow("456".into()))
        );
        assert!(page.radio_episodes[0].playable);
        assert!(!page.radio_episodes[0].is_stream);
        assert!(page.radio_episodes[1].playable && page.radio_episodes[1].is_stream);
        assert!(!page.radio_episodes[1].is_live);
    }

    #[test]
    fn fm_supplement_keeps_only_live_audio_and_follows_the_hero() {
        let results = search::parse_search_results_json(&json!({"results":{"station":{"data":[
            {"id":"ra.fm","type":"stations","attributes":{"name":"FM","isLive":true,"playParams":{"format":"stream"},"url":"https://music.apple.com/cn/station/fm/ra.fm"}},
            {"id":"ra.video","type":"stations","attributes":{"name":"Video","isLive":true,"mediaKind":"video","playParams":{"format":"stream"}}},
            {"id":"ra.mix","type":"stations","attributes":{"name":"Mix","isLive":false,"playParams":{"format":"tracks"}}}
        ]}}}),false,0,25).unwrap();
        let mut shelves = vec![DiscoveryShelf {
            id: "hero".into(),
            title: "Featured".into(),
            is_hero: true,
            is_wide_hero: false,
            items: vec![],
        }];
        supplement_live(&mut shelves, results.stations);
        assert_eq!(shelves[1].items.len(), 1);
        assert_eq!(shelves[1].items[0].id, "ra.fm");
        assert_eq!(shelves[1].items[0].kind, DiscoveryItemKind::LiveStation);
        assert_eq!(
            shelves[1].items[0].station_url.as_deref(),
            Some("https://music.apple.com/cn/station/fm/ra.fm")
        );
    }
}
