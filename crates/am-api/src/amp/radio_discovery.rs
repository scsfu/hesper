//! Radio includes playable catalog media and editorial destinations. Only
//! station resources may enter the live or on-demand playback paths.
use super::*;
use url::Url;

fn music_url(raw: &str) -> Option<String> {
    let mut url = Url::parse(raw).ok()?;
    if url.scheme() != "https"
        || url.host_str() != Some("music.apple.com")
        || !url.username().is_empty()
        || url.password().is_some()
        || url.port().is_some()
    {
        return None;
    }
    url.set_query(None);
    url.set_fragment(None);
    Some(url.into())
}

pub(super) fn media_kind(node: &Value, resource: &str) -> Option<DiscoveryItemKind> {
    let attrs = &node["attributes"];
    let url = music_url(non_empty_str(attrs.get("url"))?)?;
    match resource {
        "stations" | "radio-episodes"
            if attrs["isLive"] != true
                && (resource == "radio-episodes" || search::is_radio_episode(node)) =>
        {
            Some(DiscoveryItemKind::RadioEpisode(url))
        }
        "apple-curators" | "radio-shows" => Some(DiscoveryItemKind::RadioShow(url)),
        _ => None,
    }
}

// Older editorial cards reference iTunes rooms. Translate only the two
// known routes, using the public collection ID and discarding all other fields.
fn destination(link: &Value) -> Option<String> {
    let raw = non_empty_str(link.get("url"))?;
    let url = Url::parse(raw).ok()?;
    if url.host_str() != Some("itunes.apple.com") {
        return music_url(raw);
    }
    if url.scheme() != "https" {
        return None;
    }
    let id = extract_query_param(raw, "fcId")?;
    if !id.bytes().all(|b| b.is_ascii_digit()) {
        return None;
    }
    let (country, route) = if url.path() == "/WebObjects/MZStore.woa/wa/viewMultiRoom" {
        (extract_query_param(raw, "cc")?, "multi-room")
    } else {
        let mut segments = url.path_segments()?;
        let country = segments.next()?;
        if segments.next()? != "collection" {
            return None;
        }
        (country.to_owned(), "room")
    };
    if country.len() != 2 || !country.bytes().all(|b| b.is_ascii_alphabetic()) {
        return None;
    }
    Some(format!("https://music.apple.com/{country}/{route}/{id}"))
}

pub(super) fn links(node: &Value) -> impl Iterator<Item = DiscoveryItem> + '_ {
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
            let url = destination(link)?;
            let title = if is_show {
                non_empty_str(attrs.get("designTag"))
            } else {
                None
            }
            .or_else(|| non_empty_str(link.get("label")))?;
            Some(DiscoveryItem {
                id: url.clone(),
                kind: if is_show {
                    DiscoveryItemKind::RadioShow(url)
                } else {
                    DiscoveryItemKind::RadioLink(url)
                },
                title: title.to_owned(),
                subtitle: String::new(),
                artwork_url: extract_best_artwork_url(attrs),
                has_portrait_artwork: false,
                has_wide_artwork: false,
                song: None,
                is_library: false,
            })
        })
}

pub(super) fn supplement_live(shelves: &mut Vec<DiscoveryShelf>, stations: Vec<SearchMedia>) {
    let items: Vec<_> = stations
        .into_iter()
        .filter(|s| s.is_live)
        .map(|s| DiscoveryItem {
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
                    "isLive":true,"mediaKind":"audio","playParams":{"format":"stream","hasDrm":true}
                }}}
            }
        });
        let shelves = parse_editorial_groupings_map_json(&root, true);
        assert_eq!(
            shelves.iter().map(|s| s.id.as_str()).collect::<Vec<_>>(),
            ["live", "shows", "explore"]
        );
        assert_eq!(shelves[0].items[0].kind, DiscoveryItemKind::LiveStation);
        assert_eq!(shelves[1].items[0].title, "Example Show");
        assert_eq!(
            shelves[1].items[0].kind,
            DiscoveryItemKind::RadioShow("https://music.apple.com/us/multi-room/123".into())
        );
        assert_eq!(shelves[2].items.len(), 1);
        assert_eq!(
            shelves[2].items[0].kind,
            DiscoveryItemKind::RadioLink("https://music.apple.com/us/room/9".into())
        );
    }

    #[test]
    fn fm_supplement_keeps_only_live_audio_and_follows_the_hero() {
        let results = search::parse_search_results_json(&json!({"results":{"station":{"data":[
            {"id":"ra.fm","type":"stations","attributes":{"name":"FM","isLive":true,"playParams":{"format":"stream"}}},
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
    }
}
