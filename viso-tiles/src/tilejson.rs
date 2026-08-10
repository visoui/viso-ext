//! TileJSON: the JSON document that describes a tile server — its URL
//! templates, zooms, bounds, attribution and vector layers.

use viso_common::Reply;
use viso_net::Client;

use crate::json::Json;
use crate::{Error, Result, Scheme, TileInfo, run};

/// A TileJSON document, read.
#[derive(Clone, Debug, PartialEq)]
pub struct TileJson {
    /// Tile URL templates, resolved against the document's own URL.
    pub tiles: Vec<String>,
    pub scheme: Scheme,
    /// The rest of what it says, as a source's description.
    pub info: TileInfo,
    /// The document as fetched.
    pub json: String,
}

impl TileJson {
    /// Reads a document; relative tile URLs resolve against `base`, the
    /// URL it came from.
    pub fn parse(text: &str, base: Option<&str>) -> Result<TileJson> {
        let json = Json::parse(text).map_err(Error::format)?;
        let tiles = json
            .get("tiles")
            .and_then(Json::as_array)
            .ok_or_else(|| Error::format("TileJSON without tiles"))?
            .iter()
            .filter_map(Json::as_str)
            .map(|t| match base {
                Some(base) => resolve(base, t),
                None => t.to_owned(),
            })
            .collect::<Vec<_>>();
        if tiles.is_empty() {
            return Err(Error::format("TileJSON lists no tile URLs"));
        }
        let scheme = match json.get("scheme").and_then(Json::as_str) {
            Some("tms") => Scheme::Tms,
            _ => Scheme::Xyz,
        };
        let mut info = TileInfo::default();
        info.merge_json(&json);
        if info.format == crate::TileFormat::Unknown && !info.vector_layers.is_empty() {
            info.format = crate::TileFormat::Mvt;
        }
        Ok(TileJson {
            tiles,
            scheme,
            info,
            json: text.to_owned(),
        })
    }

    /// Fetches and reads the document at `url`.
    pub fn fetch(client: &Client, url: impl Into<String>) -> Reply<TileJson> {
        let client = client.clone();
        let url = url.into();
        run::spawn(async move {
            let response = client.get(&url).send().await?;
            let text = response.text().await?;
            TileJson::parse(&text, Some(&url))
        })
    }

    /// A document describing tiles at `tiles` with `info`.
    pub fn new(tiles: Vec<String>, info: TileInfo) -> TileJson {
        let mut tilejson = TileJson {
            tiles,
            scheme: Scheme::Xyz,
            info,
            json: String::new(),
        };
        tilejson.json = tilejson.to_text();
        tilejson
    }

    /// The document as TileJSON 3.0.0 text.
    pub fn to_text(&self) -> String {
        let mut json = self.info.to_json();
        if let Json::Object(pairs) = &mut json {
            pairs.insert(0, ("tilejson".into(), Json::String("3.0.0".into())));
            pairs.insert(
                1,
                (
                    "tiles".into(),
                    Json::Array(self.tiles.iter().cloned().map(Json::String).collect()),
                ),
            );
            if self.scheme == Scheme::Tms {
                pairs.push(("scheme".into(), Json::String("tms".into())));
            }
        }
        json.to_text()
    }
}

/// `path` resolved against the URL `base`.
fn resolve(base: &str, path: &str) -> String {
    if path.contains("://") {
        return path.to_owned();
    }
    let (scheme, rest) = base.split_once("://").unwrap_or(("https", base));
    if let Some(stripped) = path.strip_prefix("//") {
        return format!("{scheme}://{stripped}");
    }
    let authority_end = rest.find('/').unwrap_or(rest.len());
    let (authority, base_path) = rest.split_at(authority_end);
    if path.starts_with('/') {
        return format!("{scheme}://{authority}{path}");
    }
    let base_path = base_path.split(['?', '#']).next().unwrap_or("");
    let dir = base_path.rfind('/').map_or("/", |i| &base_path[..=i]);
    format!("{scheme}://{authority}{dir}{path}")
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::TileFormat;

    #[test]
    fn documents_read_and_resolve() {
        let text = r#"{
            "tilejson": "3.0.0",
            "tiles": ["tiles/{z}/{x}/{y}.pbf", "https://b.test/{z}/{x}/{y}.pbf"],
            "minzoom": 0, "maxzoom": 14,
            "bounds": [7.4, 43.7, 7.5, 43.8],
            "center": [7.42, 43.73, 12],
            "attribution": "© OpenStreetMap contributors",
            "vector_layers": [{"id": "streets", "fields": {"kind": "String"}, "minzoom": 5}]
        }"#;
        let tj = TileJson::parse(text, Some("https://a.test/maps/monaco.json?v=1")).unwrap();
        assert_eq!(tj.tiles[0], "https://a.test/maps/tiles/{z}/{x}/{y}.pbf");
        assert_eq!(tj.info.max_zoom, 14);
        assert_eq!(tj.info.format, TileFormat::Mvt);
        assert_eq!(tj.info.center.unwrap().zoom, 12.0);
        assert_eq!(tj.info.vector_layers[0].min_zoom, Some(5));
        let again = TileJson::parse(&tj.to_text(), None).unwrap();
        assert_eq!(again.tiles, tj.tiles);
        assert_eq!(again.info.bounds, tj.info.bounds);
        assert_eq!(
            resolve("https://a.test/x/y.json", "/t/{z}"),
            "https://a.test/t/{z}"
        );
        assert_eq!(resolve("https://a.test", "t/{z}"), "https://a.test/t/{z}");
    }
}
