//! What an archive or source says about its tiles.

use crate::Compression;
use crate::json::Json;

/// A box on the map, in degrees.
#[derive(Clone, Copy, Debug, PartialEq)]
pub struct Bounds {
    pub west: f64,
    pub south: f64,
    pub east: f64,
    pub north: f64,
}

impl Bounds {
    /// The whole Web Mercator world.
    pub const WORLD: Bounds = Bounds {
        west: -180.0,
        south: -85.051_128_78,
        east: 180.0,
        north: 85.051_128_78,
    };

    /// Reads `west,south,east,north`.
    pub fn parse(text: &str) -> Option<Bounds> {
        let v: Vec<f64> = text
            .split(',')
            .map(|p| p.trim().parse().ok())
            .collect::<Option<_>>()?;
        Bounds::from_slice(&v)
    }

    fn from_slice(v: &[f64]) -> Option<Bounds> {
        match *v {
            [west, south, east, north] if west <= east && south <= north => Some(Bounds {
                west,
                south,
                east,
                north,
            }),
            _ => None,
        }
    }

    pub fn contains(&self, lon: f64, lat: f64) -> bool {
        (self.west..=self.east).contains(&lon) && (self.south..=self.north).contains(&lat)
    }
}

/// Where a map of the tiles should open.
#[derive(Clone, Copy, Debug, PartialEq)]
pub struct Center {
    pub lon: f64,
    pub lat: f64,
    pub zoom: f64,
}

/// What the tiles hold.
#[derive(Clone, Debug, PartialEq, Eq, Default)]
pub enum TileFormat {
    /// Mapbox Vector Tiles (protobuf).
    Mvt,
    Png,
    Jpeg,
    Webp,
    Avif,
    /// A format named but not known here.
    Other(String),
    #[default]
    Unknown,
}

impl TileFormat {
    /// The format an MBTiles `format` value or a file extension names.
    pub fn from_name(name: &str) -> TileFormat {
        match name.trim().to_ascii_lowercase().as_str() {
            "pbf"
            | "mvt"
            | "vector"
            | "application/x-protobuf"
            | "application/vnd.mapbox-vector-tile" => TileFormat::Mvt,
            "png" | "image/png" => TileFormat::Png,
            "jpg" | "jpeg" | "image/jpeg" => TileFormat::Jpeg,
            "webp" | "image/webp" => TileFormat::Webp,
            "avif" | "image/avif" => TileFormat::Avif,
            "" => TileFormat::Unknown,
            other => TileFormat::Other(other.to_owned()),
        }
    }

    /// The name MBTiles metadata uses for it.
    pub fn name(&self) -> &str {
        match self {
            TileFormat::Mvt => "pbf",
            TileFormat::Png => "png",
            TileFormat::Jpeg => "jpg",
            TileFormat::Webp => "webp",
            TileFormat::Avif => "avif",
            TileFormat::Other(name) => name,
            TileFormat::Unknown => "",
        }
    }

    /// The format whose magic bytes `data` starts with.
    pub fn sniff(data: &[u8]) -> TileFormat {
        match data {
            [0x89, b'P', b'N', b'G', ..] => TileFormat::Png,
            [0xff, 0xd8, 0xff, ..] => TileFormat::Jpeg,
            [
                b'R',
                b'I',
                b'F',
                b'F',
                _,
                _,
                _,
                _,
                b'W',
                b'E',
                b'B',
                b'P',
                ..,
            ] => TileFormat::Webp,
            [
                _,
                _,
                _,
                _,
                b'f',
                b't',
                b'y',
                b'p',
                b'a',
                b'v',
                b'i',
                b'f',
                ..,
            ] => TileFormat::Avif,
            _ => TileFormat::Unknown,
        }
    }

    pub(crate) fn from_pmtiles(byte: u8) -> TileFormat {
        match byte {
            1 => TileFormat::Mvt,
            2 => TileFormat::Png,
            3 => TileFormat::Jpeg,
            4 => TileFormat::Webp,
            5 => TileFormat::Avif,
            _ => TileFormat::Unknown,
        }
    }

    pub(crate) fn pmtiles(&self) -> u8 {
        match self {
            TileFormat::Mvt => 1,
            TileFormat::Png => 2,
            TileFormat::Jpeg => 3,
            TileFormat::Webp => 4,
            TileFormat::Avif => 5,
            _ => 0,
        }
    }

    pub fn is_vector(&self) -> bool {
        *self == TileFormat::Mvt
    }
}

/// One layer of vector tiles: its id, the fields its features carry and
/// the zooms it appears at.
#[derive(Clone, Debug, Default, PartialEq)]
pub struct VectorLayer {
    pub id: String,
    pub description: Option<String>,
    pub min_zoom: Option<u8>,
    pub max_zoom: Option<u8>,
    /// Field names with their type or description.
    pub fields: Vec<(String, String)>,
}

impl VectorLayer {
    pub(crate) fn list_from_json(value: &Json) -> Vec<VectorLayer> {
        let Some(layers) = value.as_array() else {
            return Vec::new();
        };
        layers
            .iter()
            .filter_map(|layer| {
                Some(VectorLayer {
                    id: layer.get("id")?.as_str()?.to_owned(),
                    description: layer
                        .get("description")
                        .and_then(Json::as_str)
                        .filter(|s| !s.is_empty())
                        .map(str::to_owned),
                    min_zoom: layer.get("minzoom").and_then(Json::as_f64).map(|z| z as u8),
                    max_zoom: layer.get("maxzoom").and_then(Json::as_f64).map(|z| z as u8),
                    fields: layer
                        .get("fields")
                        .and_then(Json::as_object)
                        .map(|pairs| {
                            pairs
                                .iter()
                                .map(|(k, v)| (k.clone(), v.as_str().unwrap_or("").to_owned()))
                                .collect()
                        })
                        .unwrap_or_default(),
                })
            })
            .collect()
    }

    pub(crate) fn list_to_json(layers: &[VectorLayer]) -> Json {
        Json::Array(
            layers
                .iter()
                .map(|layer| {
                    let mut pairs = vec![("id".to_owned(), Json::String(layer.id.clone()))];
                    if let Some(d) = &layer.description {
                        pairs.push(("description".into(), Json::String(d.clone())));
                    }
                    if let Some(z) = layer.min_zoom {
                        pairs.push(("minzoom".into(), Json::Number(f64::from(z))));
                    }
                    if let Some(z) = layer.max_zoom {
                        pairs.push(("maxzoom".into(), Json::Number(f64::from(z))));
                    }
                    pairs.push((
                        "fields".into(),
                        Json::Object(
                            layer
                                .fields
                                .iter()
                                .map(|(k, v)| (k.clone(), Json::String(v.clone())))
                                .collect(),
                        ),
                    ));
                    Json::Object(pairs)
                })
                .collect(),
        )
    }
}

/// What an archive or source says about its tiles.
#[derive(Clone, Debug, PartialEq)]
pub struct TileInfo {
    pub format: TileFormat,
    /// How tiles are stored; [`TileSource::tile`](crate::TileSource::tile)
    /// unpacks them, [`TileSource::raw_tile`](crate::TileSource::raw_tile)
    /// does not.
    pub tile_compression: Compression,
    pub min_zoom: u8,
    pub max_zoom: u8,
    pub bounds: Option<Bounds>,
    pub center: Option<Center>,
    pub name: Option<String>,
    pub description: Option<String>,
    pub attribution: Option<String>,
    pub version: Option<String>,
    /// The layers of vector tiles, as the archive lists them.
    pub vector_layers: Vec<VectorLayer>,
    /// The tiles' edge in pixels, for raster tiles.
    pub tile_size: u32,
}

impl Default for TileInfo {
    fn default() -> TileInfo {
        TileInfo {
            format: TileFormat::Unknown,
            tile_compression: Compression::Unknown,
            min_zoom: 0,
            max_zoom: 22,
            bounds: None,
            center: None,
            name: None,
            description: None,
            attribution: None,
            version: None,
            vector_layers: Vec::new(),
            tile_size: 256,
        }
    }
}

impl TileInfo {
    /// Fills the fields a TileJSON-like object names.
    pub(crate) fn merge_json(&mut self, value: &Json) {
        let text = |key: &str| {
            value
                .get(key)
                .and_then(Json::as_str)
                .filter(|s| !s.is_empty())
                .map(str::to_owned)
        };
        if let Some(name) = text("name") {
            self.name = Some(name);
        }
        if let Some(d) = text("description") {
            self.description = Some(d);
        }
        if let Some(a) = text("attribution") {
            self.attribution = Some(a);
        }
        if let Some(v) = text("version") {
            self.version = Some(v);
        }
        if let Some(z) = value.get("minzoom").and_then(Json::as_f64) {
            self.min_zoom = z.clamp(0.0, 30.0) as u8;
        }
        if let Some(z) = value.get("maxzoom").and_then(Json::as_f64) {
            self.max_zoom = z.clamp(0.0, 30.0) as u8;
        }
        if let Some(bounds) = value.get("bounds") {
            let parsed = match bounds {
                Json::String(s) => Bounds::parse(s),
                Json::Array(items) => {
                    let v: Option<Vec<f64>> = items.iter().map(Json::as_f64).collect();
                    v.and_then(|v| Bounds::from_slice(&v))
                }
                _ => None,
            };
            if parsed.is_some() {
                self.bounds = parsed;
            }
        }
        if let Some(center) = value.get("center") {
            let v: Option<Vec<f64>> = match center {
                Json::String(s) => s.split(',').map(|p| p.trim().parse().ok()).collect(),
                Json::Array(items) => items.iter().map(Json::as_f64).collect(),
                _ => None,
            };
            if let Some([lon, lat, rest @ ..]) = v.as_deref() {
                self.center = Some(Center {
                    lon: *lon,
                    lat: *lat,
                    zoom: rest.first().copied().unwrap_or(f64::from(self.min_zoom)),
                });
            }
        }
        if let Some(format) = text("format") {
            self.format = TileFormat::from_name(&format);
        }
        if let Some(size) = value
            .get("tileSize")
            .or_else(|| value.get("tilesize"))
            .and_then(Json::as_f64)
        {
            self.tile_size = size as u32;
        }
        if let Some(layers) = value.get("vector_layers") {
            self.vector_layers = VectorLayer::list_from_json(layers);
        }
    }

    /// The fields TileJSON shares with archive metadata, as JSON.
    pub(crate) fn to_json(&self) -> Json {
        let mut pairs: Vec<(String, Json)> = Vec::new();
        let mut text = |key: &str, value: &Option<String>| {
            if let Some(v) = value {
                pairs.push((key.into(), Json::String(v.clone())));
            }
        };
        text("name", &self.name);
        text("description", &self.description);
        text("attribution", &self.attribution);
        text("version", &self.version);
        if self.format != TileFormat::Unknown {
            pairs.push(("format".into(), Json::String(self.format.name().into())));
        }
        pairs.push(("minzoom".into(), Json::Number(f64::from(self.min_zoom))));
        pairs.push(("maxzoom".into(), Json::Number(f64::from(self.max_zoom))));
        if let Some(b) = self.bounds {
            pairs.push((
                "bounds".into(),
                Json::Array(
                    [b.west, b.south, b.east, b.north]
                        .map(Json::Number)
                        .to_vec(),
                ),
            ));
        }
        if let Some(c) = self.center {
            pairs.push((
                "center".into(),
                Json::Array([c.lon, c.lat, c.zoom].map(Json::Number).to_vec()),
            ));
        }
        if !self.vector_layers.is_empty() {
            pairs.push((
                "vector_layers".into(),
                VectorLayer::list_to_json(&self.vector_layers),
            ));
        }
        Json::Object(pairs)
    }
}
