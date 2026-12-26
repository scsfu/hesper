//! Song credits use ordered relationships. Resource maps only supply the referenced objects.
use super::{
    AmpClient, AmpError, CatalogSong, SecretStorage, Value, non_empty_str, normalize_storefront,
    parse_song_node, resolve_map_node,
};

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct SongCredits {
    pub song: CatalogSong,
    pub release_date: Option<String>,
    pub groups: Vec<CreditGroup>,
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct CreditGroup {
    pub title: String,
    pub artists: Vec<CreditArtist>,
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct CreditArtist {
    pub name: String,
    pub roles: Vec<String>,
}

impl<S: SecretStorage> AmpClient<S> {
    pub async fn fetch_song_credits(
        &self,
        storefront: &str,
        song_id: &str,
    ) -> Result<SongCredits, AmpError> {
        let id = self.resolve_catalog_song_id(song_id).await?;
        if id.is_empty() || !id.bytes().all(|b| b.is_ascii_digit()) {
            return Err(AmpError::NotFound(id));
        }
        let sf = normalize_storefront(storefront);
        // AMP localizes both the group titles and role names.
        let lang = match am_core::active_language() {
            am_core::ResolvedLanguage::ZhCn => "zh-Hans-CN",
            am_core::ResolvedLanguage::En => "en-US",
        };
        let url = format!(
            "{}/v1/catalog/{sf}/songs/{id}?include=credits&format[resources]=map&platform=web&l={lang}",
            self.base_url
        );
        let json = self.get_json_with_auth(&url, false).await?;
        parse_credits(&json, &id)
    }
}

fn parse_credits(root: &Value, id: &str) -> Result<SongCredits, AmpError> {
    let item = root
        .pointer("/data/0")
        .ok_or_else(|| AmpError::NotFound(id.to_owned()))?;
    let item = resolve_map_node(root, item);
    let song = parse_song_node(root, item)?;
    let release_date = non_empty_str(item.pointer("/attributes/releaseDate")).map(str::to_owned);
    let groups = related(root, item, "credits")
        .filter_map(|group| {
            let title = non_empty_str(group.pointer("/attributes/title"))?.to_owned();
            let artists: Vec<_> = related(root, group, "credit-artists")
                .filter_map(|artist| {
                    let attrs = artist.get("attributes")?;
                    let name = non_empty_str(attrs.get("name"))?.to_owned();
                    let roles = attrs
                        .get("roleNames")
                        .and_then(Value::as_array)
                        .into_iter()
                        .flatten()
                        .filter_map(|role| non_empty_str(Some(role)).map(str::to_owned))
                        .collect();
                    Some(CreditArtist { name, roles })
                })
                .collect();
            (!artists.is_empty()).then_some(CreditGroup { title, artists })
        })
        .collect();
    Ok(SongCredits {
        song,
        release_date,
        groups,
    })
}

fn related<'a>(root: &'a Value, node: &'a Value, key: &str) -> impl Iterator<Item = &'a Value> {
    node.get("relationships")
        .and_then(|rels| rels.get(key))
        .and_then(|rel| rel.get("data"))
        .and_then(Value::as_array)
        .into_iter()
        .flatten()
        .map(|entry| resolve_map_node(root, entry))
}

#[cfg(test)]
mod tests {
    use super::*;
    use serde_json::json;

    #[test]
    fn follows_song_order_and_preserves_multiple_roles_and_repeated_names_across_groups() {
        let data = json!({
            "data": [{"type":"songs","id":"1"}],
            "resources": {
                "songs": {"1": {"id":"1","attributes":{"name":"Song","releaseDate":"2021-06-28"},
                    "relationships":{"credits":{"data":[
                        {"type":"role-categories","id":"4"},
                        {"type":"role-categories","id":"3"},
                        {"type":"role-categories","id":"5"}
                    ]}}}},
                "role-categories": {
                    "3":{"attributes":{"kind":"composer-and-lyrics","title":"作曲和作词"},
                        "relationships":{"credit-artists":{"data":[{"type":"credit-artists","id":"a"}]}}},
                    "4":{"attributes":{"kind":"performer","title":"出演艺人"},
                        "relationships":{"credit-artists":{"data":[{"type":"credit-artists","id":"c"},
                            {"type":"credit-artists","id":"missing"},{"type":"credit-artists","id":"b"}]}}},
                    "5":{"attributes":{"kind":"production-and-engineering","title":"制作和工程"},
                        "relationships":{"credit-artists":{"data":[{"type":"credit-artists","id":"d"}]}}}
                },
                "credit-artists":{
                    "a":{"attributes":{"name":"Sam","roleNames":["作曲家","编曲"]}},
                    "b":{"attributes":{"name":"B"}},
                    "c":{"attributes":{"name":"C","roleNames":["声乐"]}},
                    "d":{"attributes":{"name":"Sam","roleNames":["制作人"]}}
                }
            }
        });
        let credits = parse_credits(&data, "1").unwrap();
        assert_eq!(credits.release_date.as_deref(), Some("2021-06-28"));
        let groups = credits.groups;
        assert_eq!(
            groups.iter().map(|g| g.title.as_str()).collect::<Vec<_>>(),
            ["出演艺人", "作曲和作词", "制作和工程"]
        );
        assert_eq!(groups[0].artists[0].name, "C");
        assert_eq!(groups[0].artists[1].name, "B");
        assert_eq!(groups[1].artists[0].roles, ["作曲家", "编曲"]);
        assert_eq!(groups[2].artists[0].roles, ["制作人"]);
    }

    #[test]
    fn missing_or_incomplete_credits_keep_song_metadata() {
        let mut data =
            json!({"data":[{"id":"1","attributes":{"name":"Song","albumName":"Album"}}]});
        assert!(parse_credits(&data, "1").unwrap().groups.is_empty());
        data["data"][0]["relationships"] = json!({"credits":{"data":[
            {"attributes":{"title":"Empty"},"relationships":{"credit-artists":{"data":[
                {"attributes":{"name":" "}}
            ]}}}
        ]}});
        let credits = parse_credits(&data, "1").unwrap();
        assert!(credits.groups.is_empty());
        assert_eq!(credits.song.album_name, "Album");
    }
}
