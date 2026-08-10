//! What OpenStreetMap objects become in the tiles: layers and attributes
//! after the Shortbread schema, so styles written for it work, with the
//! zoom each first shows at.

use crate::mvt::Value;

/// A tile layer, in drawing order.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash, PartialOrd, Ord)]
pub enum Layer {
    Ocean,
    WaterPolygons,
    WaterLines,
    DamPolygons,
    DamLines,
    PierPolygons,
    PierLines,
    Land,
    Sites,
    Buildings,
    StreetPolygons,
    Bridges,
    Streets,
    Aerialways,
    Ferries,
    Boundaries,
    PublicTransport,
    Addresses,
    WaterPolygonsLabels,
    WaterLinesLabels,
    StreetPolygonsLabels,
    StreetLabels,
    StreetLabelsPoints,
    BoundaryLabels,
    PlaceLabels,
    Pois,
}

impl Layer {
    pub const ALL: [Layer; 26] = [
        Layer::Ocean,
        Layer::WaterPolygons,
        Layer::WaterLines,
        Layer::DamPolygons,
        Layer::DamLines,
        Layer::PierPolygons,
        Layer::PierLines,
        Layer::Land,
        Layer::Sites,
        Layer::Buildings,
        Layer::StreetPolygons,
        Layer::Bridges,
        Layer::Streets,
        Layer::Aerialways,
        Layer::Ferries,
        Layer::Boundaries,
        Layer::PublicTransport,
        Layer::Addresses,
        Layer::WaterPolygonsLabels,
        Layer::WaterLinesLabels,
        Layer::StreetPolygonsLabels,
        Layer::StreetLabels,
        Layer::StreetLabelsPoints,
        Layer::BoundaryLabels,
        Layer::PlaceLabels,
        Layer::Pois,
    ];

    pub fn name(self) -> &'static str {
        match self {
            Layer::Ocean => "ocean",
            Layer::WaterPolygons => "water_polygons",
            Layer::WaterLines => "water_lines",
            Layer::DamPolygons => "dam_polygons",
            Layer::DamLines => "dam_lines",
            Layer::PierPolygons => "pier_polygons",
            Layer::PierLines => "pier_lines",
            Layer::Land => "land",
            Layer::Sites => "sites",
            Layer::Buildings => "buildings",
            Layer::StreetPolygons => "street_polygons",
            Layer::Bridges => "bridges",
            Layer::Streets => "streets",
            Layer::Aerialways => "aerialways",
            Layer::Ferries => "ferries",
            Layer::Boundaries => "boundaries",
            Layer::PublicTransport => "public_transport",
            Layer::Addresses => "addresses",
            Layer::WaterPolygonsLabels => "water_polygons_labels",
            Layer::WaterLinesLabels => "water_lines_labels",
            Layer::StreetPolygonsLabels => "streets_polygons_labels",
            Layer::StreetLabels => "street_labels",
            Layer::StreetLabelsPoints => "street_labels_points",
            Layer::BoundaryLabels => "boundary_labels",
            Layer::PlaceLabels => "place_labels",
            Layer::Pois => "pois",
        }
    }

    /// The attributes features of the layer carry, for TileJSON.
    pub fn fields(self) -> &'static [&'static str] {
        match self {
            Layer::Ocean => &[],
            Layer::Buildings => &["dummy"],
            Layer::WaterPolygons | Layer::WaterPolygonsLabels => {
                &["kind", "way_area", "name", "name_en", "name_de"]
            }
            Layer::WaterLines | Layer::WaterLinesLabels => {
                &["kind", "name", "name_en", "name_de", "tunnel", "bridge"]
            }
            Layer::DamPolygons | Layer::DamLines | Layer::PierPolygons | Layer::PierLines => {
                &["kind"]
            }
            Layer::Land | Layer::Sites | Layer::Bridges | Layer::Aerialways => &["kind"],
            Layer::StreetPolygons => &["kind", "rail", "tunnel", "bridge", "service", "surface"],
            Layer::Streets => &[
                "kind",
                "link",
                "rail",
                "tunnel",
                "bridge",
                "oneway",
                "oneway_reverse",
                "tracktype",
                "surface",
                "service",
                "motorcar",
                "bicycle",
                "foot",
                "horse",
                "z_order",
            ],
            Layer::Ferries => &["kind", "name", "name_en", "name_de"],
            Layer::Boundaries => &["admin_level", "maritime", "disputed"],
            Layer::BoundaryLabels => &["admin_level", "way_area", "name", "name_en", "name_de"],
            Layer::PublicTransport => &["kind", "name", "name_en", "name_de", "iata"],
            Layer::Addresses => &["housename", "housenumber"],
            Layer::StreetLabels => &[
                "kind", "name", "name_en", "name_de", "ref", "ref_rows", "ref_cols", "tunnel",
                "bridge", "z_order",
            ],
            Layer::StreetLabelsPoints => &["kind", "ref", "name", "name_en", "name_de"],
            Layer::StreetPolygonsLabels => &["kind", "name", "name_en", "name_de"],
            Layer::PlaceLabels => &[
                "kind",
                "name",
                "name_en",
                "name_de",
                "population",
                "capital",
            ],
            Layer::Pois => &[
                "amenity",
                "leisure",
                "tourism",
                "shop",
                "man_made",
                "historic",
                "emergency",
                "highway",
                "office",
                "name",
                "name_en",
                "name_de",
                "housename",
                "housenumber",
                "cuisine",
                "sport",
                "vending",
                "information",
                "tower:type",
                "religion",
                "denomination",
                "recycling:glass_bottles",
                "recycling:paper",
                "recycling:clothes",
                "recycling:scrap_metal",
                "atm",
            ],
        }
    }

    /// Whether the layer's areas carry their size, `way_area`, in square
    /// metres of the Mercator plane.
    pub fn sized(self) -> bool {
        matches!(self, Layer::WaterPolygons | Layer::WaterPolygonsLabels)
    }

    /// Whether areas of the layer join their neighbours of the same kind
    /// below the top zoom.
    pub fn dissolves(self) -> bool {
        matches!(self, Layer::Ocean | Layer::WaterPolygons | Layer::Land)
    }

    /// Whether features of the layer join end to end at low zooms.
    pub fn merges(self) -> bool {
        matches!(
            self,
            Layer::Streets
                | Layer::StreetLabels
                | Layer::WaterLines
                | Layer::Boundaries
                | Layer::Ferries
        )
    }
}

/// The shape a feature takes.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Geo {
    Point,
    Line,
    Area,
    /// A point inside an area, for its label.
    LabelPoint,
}

/// One feature an object yields.
#[derive(Clone, Debug, PartialEq)]
pub struct Spec {
    pub layer: Layer,
    pub geo: Geo,
    pub min_zoom: u8,
    pub props: Vec<(&'static str, Value)>,
}

pub type Tags<'a> = [(&'a str, &'a str)];

fn tag<'a>(tags: &Tags<'a>, key: &str) -> Option<&'a str> {
    tags.iter().find(|(k, _)| *k == key).map(|(_, v)| *v)
}

fn s(v: &str) -> Value {
    Value::Str(v.to_owned())
}

fn names(tags: &Tags, props: &mut Vec<(&'static str, Value)>) {
    for (key, prop) in [
        ("name", "name"),
        ("name:en", "name_en"),
        ("name:de", "name_de"),
    ] {
        if let Some(v) = tag(tags, key).filter(|v| !v.is_empty()) {
            props.push((prop, s(v)));
        }
    }
}

/// Whether a closed way is an area rather than a ring-shaped line.
pub fn is_area(tags: &Tags) -> bool {
    match tag(tags, "area") {
        Some("yes") => return true,
        Some("no") => return false,
        _ => {}
    }
    if tag(tags, "highway").is_some()
        || tag(tags, "barrier").is_some()
        || tag(tags, "railway").is_some()
    {
        return false;
    }
    if matches!(
        tag(tags, "natural"),
        Some("coastline" | "tree_row" | "cliff" | "ridge" | "arete")
    ) {
        return false;
    }
    if matches!(
        tag(tags, "waterway"),
        Some("riverbank" | "dock" | "boatyard" | "dam")
    ) {
        return true;
    }
    if tag(tags, "waterway").is_some() {
        return false;
    }
    if pier_kind(tags).is_some() {
        return true;
    }
    [
        "building",
        "landuse",
        "natural",
        "leisure",
        "amenity",
        "tourism",
        "shop",
        "place",
        "aeroway",
        "man_made",
        "military",
        "historic",
        "area:highway",
        "water",
        "wetland",
    ]
    .iter()
    .any(|k| tag(tags, k).is_some())
}

/// The features a way yields; `area` when it is a closed way that is an
/// area (or a multipolygon's tags).
pub fn way_specs(tags: &Tags, area: bool, out: &mut Vec<Spec>) {
    if area {
        area_specs(tags, out);
    } else {
        line_specs(tags, out);
    }
}

/// A street's kind, whether it is a link, and the zooms it shows from in
/// `streets` and in `street_labels`.
struct StreetKind {
    kind: &'static str,
    link: bool,
    zoom: u8,
    label_zoom: u8,
    rail: bool,
}

fn street_kind(tags: &Tags) -> Option<StreetKind> {
    let road = |kind, link, zoom, label_zoom| StreetKind {
        kind,
        link,
        zoom,
        label_zoom,
        rail: false,
    };
    if let Some(h) = tag(tags, "highway") {
        let k = match h {
            "motorway" => road("motorway", false, 5, 10),
            "motorway_link" => road("motorway", true, 10, 13),
            "trunk" => road("trunk", false, 6, 12),
            "trunk_link" => road("trunk", true, 10, 13),
            "primary" => road("primary", false, 8, 12),
            "primary_link" => road("primary", true, 11, 13),
            "secondary" => road("secondary", false, 9, 13),
            "secondary_link" => road("secondary", true, 11, 13),
            "tertiary" => road("tertiary", false, 10, 13),
            "tertiary_link" => road("tertiary", true, 12, 14),
            "unclassified" => road("unclassified", false, 12, 14),
            "residential" => road("residential", false, 12, 14),
            "busway" => road("busway", false, 12, 14),
            "bus_guideway" => road("bus_guideway", false, 12, 14),
            "living_street" => road("living_street", false, 13, 14),
            "service" => road("service", false, 13, 14),
            "pedestrian" => road("pedestrian", false, 13, 14),
            "track" => road("track", false, 13, 14),
            "footway" => road("footway", false, 13, 14),
            "steps" => road("steps", false, 13, 14),
            "path" => road("path", false, 13, 14),
            "cycleway" => road("cycleway", false, 13, 14),
            "bridleway" => road("bridleway", false, 14, 14),
            "raceway" => road("raceway", false, 13, 14),
            _ => return None,
        };
        return Some(k);
    }
    if let Some(r) = tag(tags, "railway") {
        let service = tag(tags, "service").is_some();
        let (kind, zoom) = match r {
            "rail" => ("rail", if service { 10 } else { 8 }),
            "narrow_gauge" => ("narrow_gauge", if service { 10 } else { 8 }),
            "funicular" => ("funicular", 10),
            "light_rail" => ("light_rail", 10),
            "subway" => ("subway", 10),
            "tram" => ("tram", 10),
            "monorail" => ("monorail", 10),
            _ => return None,
        };
        return Some(StreetKind {
            kind,
            link: false,
            zoom,
            label_zoom: 10,
            rail: true,
        });
    }
    match tag(tags, "aeroway")? {
        "runway" => Some(road("runway", false, 11, 11)),
        "taxiway" => Some(road("taxiway", false, 13, 13)),
        _ => None,
    }
}

fn street_rank(kind: &str) -> i64 {
    match kind {
        "motorway" => 9,
        "trunk" => 8,
        "primary" => 7,
        "secondary" => 6,
        "tertiary" => 5,
        "unclassified" | "residential" | "living_street" => 4,
        "rail" | "light_rail" | "subway" | "narrow_gauge" => 3,
        "pedestrian" | "service" | "busway" | "bus_guideway" => 2,
        _ => 1,
    }
}

/// `tunnel=yes`, `tunnel=building_passage` or `covered=yes`.
fn is_tunnel(tags: &Tags) -> bool {
    matches!(tag(tags, "tunnel"), Some("yes" | "building_passage"))
        || tag(tags, "covered") == Some("yes")
}

fn is_bridge(tags: &Tags) -> bool {
    matches!(
        tag(tags, "bridge"),
        Some(
            "yes"
                | "viaduct"
                | "boardwalk"
                | "cantilever"
                | "covered"
                | "low_water_crossing"
                | "movable"
                | "trestle"
        )
    )
}

/// Access for one kind of traffic: the first of `keys` tagged with a
/// value that says something, as `yes`, `limited` or `no`.
fn access(tags: &Tags, keys: &[&str]) -> Option<&'static str> {
    keys.iter().find_map(|k| match tag(tags, k)? {
        "yes" | "designated" | "permissive" => Some("yes"),
        "customers" | "destination" | "agricultural" | "forestry" | "delivery" | "discouraged"
        | "permit" => Some("limited"),
        "dismount" | "military" | "private" | "no" => Some("no"),
        _ => None,
    })
}

/// A `ref` for labels: one line per value, with its line count and
/// longest line.
fn ref_lines(r: &str) -> (String, i64, i64) {
    let lines: Vec<&str> = r
        .split(';')
        .map(str::trim)
        .filter(|l| !l.is_empty())
        .collect();
    let cols = lines.iter().map(|l| l.chars().count()).max().unwrap_or(0);
    (lines.join("\n"), lines.len() as i64, cols as i64)
}

fn line_specs(tags: &Tags, out: &mut Vec<Spec>) {
    let tunnel = is_tunnel(tags);
    let bridge = is_bridge(tags);
    let layer = tag(tags, "layer")
        .and_then(|l| l.parse::<i64>().ok())
        .unwrap_or(0)
        .clamp(-7, 7);

    // Streets, railways and runways.
    if let Some(StreetKind {
        kind,
        link,
        zoom,
        label_zoom,
        rail,
    }) = street_kind(tags)
    {
        let oneway = if rail { None } else { tag(tags, "oneway") };
        let mut props = vec![
            ("kind", s(kind)),
            ("link", Value::Bool(link)),
            ("rail", Value::Bool(rail)),
            ("tunnel", Value::Bool(tunnel)),
            ("bridge", Value::Bool(bridge)),
            (
                "oneway",
                Value::Bool(
                    !rail
                        && (matches!(oneway, Some("yes" | "1" | "true" | "-1"))
                            || (kind == "motorway" && oneway != Some("no"))
                            || tag(tags, "junction") == Some("roundabout")),
                ),
            ),
            ("oneway_reverse", Value::Bool(oneway == Some("-1"))),
        ];
        for key in ["tracktype", "surface", "service"] {
            if let Some(v) = tag(tags, key) {
                props.push((key, s(v)));
            }
        }
        if tag(tags, "highway").is_some() {
            for (prop, keys) in [
                (
                    "motorcar",
                    &["motorcar", "motor_vehicle", "vehicle", "access"][..],
                ),
                ("bicycle", &["bicycle", "vehicle", "access"][..]),
                ("foot", &["foot", "access"][..]),
                ("horse", &["horse", "access"][..]),
            ] {
                if let Some(v) = access(tags, keys) {
                    props.push((prop, s(v)));
                }
            }
        }
        let z_order = layer * 10 + street_rank(kind) + if bridge { 5 } else { 0 }
            - if tunnel { 5 } else { 0 };
        props.push(("z_order", Value::Int(z_order)));
        out.push(Spec {
            layer: Layer::Streets,
            geo: Geo::Line,
            min_zoom: zoom,
            props,
        });
        if tag(tags, "name").is_some() || tag(tags, "ref").is_some() {
            let label_kind = match (link, kind) {
                (true, "motorway") => "motorway_link",
                (true, "trunk") => "trunk_link",
                (true, "primary") => "primary_link",
                (true, "secondary") => "secondary_link",
                (true, _) => "tertiary_link",
                _ => kind,
            };
            let mut props = vec![("kind", s(label_kind))];
            names(tags, &mut props);
            if let Some(r) = tag(tags, "ref") {
                let (r, rows, cols) = ref_lines(r);
                if rows > 0 {
                    props.push(("ref", Value::Str(r)));
                    props.push(("ref_rows", Value::Int(rows)));
                    props.push(("ref_cols", Value::Int(cols)));
                }
            }
            props.push(("tunnel", Value::Bool(tunnel)));
            props.push(("bridge", Value::Bool(bridge)));
            props.push(("z_order", Value::Int(z_order)));
            out.push(Spec {
                layer: Layer::StreetLabels,
                geo: Geo::Line,
                min_zoom: label_zoom,
                props,
            });
        }
        return;
    }

    if let Some(w) = tag(tags, "waterway") {
        let zoom = match w {
            "river" | "canal" => 9,
            "stream" | "ditch" | "drain" => 14,
            "dam" => {
                out.push(Spec {
                    layer: Layer::DamLines,
                    geo: Geo::Line,
                    min_zoom: 12,
                    props: vec![("kind", s("dam"))],
                });
                return;
            }
            _ => return,
        };
        let mut props = vec![("kind", s(w))];
        names(tags, &mut props);
        props.push(("tunnel", Value::Bool(tunnel)));
        props.push(("bridge", Value::Bool(bridge)));
        let named = tag(tags, "name").is_some();
        out.push(Spec {
            layer: Layer::WaterLines,
            geo: Geo::Line,
            min_zoom: zoom,
            props: props.clone(),
        });
        if named {
            out.push(Spec {
                layer: Layer::WaterLinesLabels,
                geo: Geo::Line,
                min_zoom: (zoom + 3).min(14),
                props,
            });
        }
        return;
    }
    if tag(tags, "route") == Some("ferry") {
        let mut props = vec![("kind", s("ferry"))];
        names(tags, &mut props);
        out.push(Spec {
            layer: Layer::Ferries,
            geo: Geo::Line,
            min_zoom: if tag(tags, "motor_vehicle") == Some("no") {
                12
            } else {
                10
            },
            props,
        });
        return;
    }
    if let Some(a) = tag(tags, "aerialway") {
        if matches!(
            a,
            "cable_car"
                | "gondola"
                | "mixed_lift"
                | "chair_lift"
                | "drag_lift"
                | "t-bar"
                | "j-bar"
                | "platter"
                | "rope_tow"
                | "zip_line"
                | "goods"
                | "magic_carpet"
        ) {
            out.push(Spec {
                layer: Layer::Aerialways,
                geo: Geo::Line,
                min_zoom: 12,
                props: vec![("kind", s(if a == "rope_tow" { "rope-tow" } else { a }))],
            });
        }
        return;
    }
    if let Some(kind) = pier_kind(tags) {
        out.push(Spec {
            layer: Layer::PierLines,
            geo: Geo::Line,
            min_zoom: 12,
            props: vec![("kind", s(kind))],
        });
    }
}

fn pier_kind(tags: &Tags) -> Option<&'static str> {
    match tag(tags, "man_made")? {
        "pier" => Some("pier"),
        "breakwater" => Some("breakwater"),
        "groyne" => Some("groyne"),
        _ => None,
    }
}

/// `land` kinds, with their zoom.
fn land_kind(tags: &Tags) -> Option<(&'static str, u8)> {
    if let Some(l) = tag(tags, "landuse") {
        return Some(match l {
            "forest" => ("forest", 7),
            "residential" => ("residential", 10),
            "commercial" => ("commercial", 10),
            "retail" => ("retail", 10),
            "industrial" => ("industrial", 10),
            "farmland" => ("farmland", 10),
            "grass" => ("grass", 11),
            "meadow" => ("meadow", 11),
            "orchard" => ("orchard", 11),
            "vineyard" => ("vineyard", 11),
            "plant_nursery" => ("plant_nursery", 11),
            "greenhouse_horticulture" => ("greenhouse_horticulture", 11),
            "cemetery" => ("cemetery", 13),
            "garages" => ("garages", 10),
            "railway" => ("railway", 11),
            "landfill" => ("landfill", 11),
            "brownfield" => ("brownfield", 11),
            "greenfield" => ("greenfield", 11),
            "farmyard" => ("farmyard", 11),
            "allotments" => ("allotments", 11),
            "village_green" => ("village_green", 11),
            "recreation_ground" => ("recreation_ground", 11),
            "quarry" => ("quarry", 11),
            "religious" => ("religious", 13),
            "flowerbed" => ("flowerbed", 14),
            _ => return None,
        });
    }
    if let Some(n) = tag(tags, "natural") {
        return Some(match n {
            "wood" => ("forest", 7),
            "scrub" => ("scrub", 11),
            "heath" => ("heath", 11),
            "grassland" => ("grassland", 11),
            "sand" => ("sand", 10),
            "beach" => ("beach", 10),
            "bare_rock" => ("bare_rock", 11),
            "scree" => ("scree", 11),
            "shingle" => ("shingle", 11),
            "wetland" => (
                match tag(tags, "wetland") {
                    Some("swamp") => "swamp",
                    Some("bog") => "bog",
                    Some("string_bog") => "string_bog",
                    Some("wet_meadow") => "wet_meadow",
                    Some("marsh") => "marsh",
                    Some("reedbed") => "reedbed",
                    _ => "swamp",
                },
                11,
            ),
            _ => return None,
        });
    }
    if let Some(l) = tag(tags, "leisure") {
        return Some(match l {
            "park" => ("park", 11),
            "garden" => ("garden", 11),
            "golf_course" => ("golf_course", 11),
            "miniature_golf" => ("miniature_golf", 11),
            "playground" => ("playground", 11),
            "pitch" => ("pitch", 13),
            "dog_park" => ("dog_park", 13),
            _ => return None,
        });
    }
    if tag(tags, "amenity") == Some("grave_yard") {
        return Some(("grave_yard", 13));
    }
    None
}

fn area_specs(tags: &Tags, out: &mut Vec<Spec>) {
    let water_kind = match (
        tag(tags, "natural"),
        tag(tags, "landuse"),
        tag(tags, "waterway"),
    ) {
        (Some("water"), _, _) => Some(match tag(tags, "water") {
            Some("river") => "river",
            Some("reservoir") => "reservoir",
            Some("basin") => "basin",
            Some("canal") => "canal",
            Some("dock") => "dock",
            _ => "water",
        }),
        (Some("glacier"), _, _) => Some("glacier"),
        (_, Some("reservoir"), _) => Some("reservoir"),
        (_, Some("basin"), _) => Some("basin"),
        (_, _, Some("riverbank")) => Some("river"),
        (_, _, Some("dock")) => Some("dock"),
        (_, _, Some("canal")) => Some("canal"),
        _ => None,
    };
    if let Some(kind) = water_kind {
        let mut props = vec![("kind", s(kind))];
        names(tags, &mut props);
        out.push(Spec {
            layer: Layer::WaterPolygons,
            geo: Geo::Area,
            min_zoom: if matches!(kind, "dock" | "canal") {
                10
            } else {
                4
            },
            props: props.clone(),
        });
        if tag(tags, "name").is_some() {
            out.push(Spec {
                layer: Layer::WaterPolygonsLabels,
                geo: Geo::LabelPoint,
                min_zoom: 10,
                props,
            });
        }
    }
    if let Some((kind, zoom)) = land_kind(tags) {
        out.push(Spec {
            layer: Layer::Land,
            geo: Geo::Area,
            min_zoom: zoom,
            props: vec![("kind", s(kind))],
        });
    }
    let site = match (
        tag(tags, "amenity"),
        tag(tags, "landuse"),
        tag(tags, "military"),
    ) {
        (
            Some(
                a @ ("university" | "hospital" | "prison" | "parking" | "school" | "college"
                | "bicycle_parking"),
            ),
            _,
            _,
        ) => Some(a),
        _ if tag(tags, "leisure") == Some("sports_centre") => Some("sports_centre"),
        (_, Some("military"), _) => Some("military"),
        (_, Some("construction"), _) => Some("construction"),
        (_, _, Some("danger_area")) => Some("danger_area"),
        _ => None,
    };
    if let Some(kind) = site {
        let kind: &'static str = match kind {
            "university" => "university",
            "hospital" => "hospital",
            "prison" => "prison",
            "parking" => "parking",
            "school" => "school",
            "college" => "college",
            "bicycle_parking" => "bicycle_parking",
            "military" => "military",
            "sports_centre" => "sports_centre",
            "construction" => "construction",
            _ => "danger_area",
        };
        out.push(Spec {
            layer: Layer::Sites,
            geo: Geo::Area,
            min_zoom: 14,
            props: vec![("kind", s(kind))],
        });
    }
    if tag(tags, "building").is_some_and(|b| b != "no") {
        out.push(Spec {
            layer: Layer::Buildings,
            geo: Geo::Area,
            min_zoom: 14,
            props: vec![("dummy", Value::Int(1))],
        });
    }
    let street_area = match (
        tag(tags, "area:highway").or_else(|| tag(tags, "highway")),
        tag(tags, "area:aeroway"),
    ) {
        (Some("pedestrian"), _) => Some(("pedestrian", 14)),
        (Some("service"), _) => Some(("service", 14)),
        (_, Some("runway")) => Some(("runway", 11)),
        (_, Some("taxiway")) => Some(("taxiway", 13)),
        _ => None,
    };
    if let Some((kind, zoom)) = street_area {
        let mut props = vec![
            ("kind", s(kind)),
            ("rail", Value::Bool(false)),
            ("tunnel", Value::Bool(is_tunnel(tags))),
            ("bridge", Value::Bool(is_bridge(tags))),
        ];
        for key in ["service", "surface"] {
            if let Some(v) = tag(tags, key) {
                props.push((key, s(v)));
            }
        }
        out.push(Spec {
            layer: Layer::StreetPolygons,
            geo: Geo::Area,
            min_zoom: zoom,
            props,
        });
        if tag(tags, "name").is_some() {
            let mut props = vec![("kind", s(kind))];
            names(tags, &mut props);
            out.push(Spec {
                layer: Layer::StreetPolygonsLabels,
                geo: Geo::LabelPoint,
                min_zoom: 14,
                props,
            });
        }
    }
    if tag(tags, "man_made") == Some("bridge") {
        out.push(Spec {
            layer: Layer::Bridges,
            geo: Geo::Area,
            min_zoom: 12,
            props: vec![("kind", s("bridge"))],
        });
    }
    if let Some(kind) = pier_kind(tags) {
        out.push(Spec {
            layer: Layer::PierPolygons,
            geo: Geo::Area,
            min_zoom: 12,
            props: vec![("kind", s(kind))],
        });
    }
    if tag(tags, "waterway") == Some("dam") {
        out.push(Spec {
            layer: Layer::DamPolygons,
            geo: Geo::Area,
            min_zoom: 12,
            props: vec![("kind", s("dam"))],
        });
    }
    // Areas that are also points of interest, stations or places get
    // their label point, and an address one where they are none of those.
    if !point_specs(tags, Geo::LabelPoint, out) {
        address(tags, Geo::LabelPoint, out);
    }
}

/// The features a node yields.
pub fn node_specs(tags: &Tags, out: &mut Vec<Spec>) {
    if tag(tags, "highway") == Some("motorway_junction") {
        let mut props = vec![("kind", s("motorway_junction"))];
        if let Some(r) = tag(tags, "ref") {
            props.push(("ref", s(r)));
        }
        names(tags, &mut props);
        out.push(Spec {
            layer: Layer::StreetLabelsPoints,
            geo: Geo::Point,
            min_zoom: 12,
            props,
        });
    }
    if !point_specs(tags, Geo::Point, out) {
        address(tags, Geo::Point, out);
    }
}

fn address(tags: &Tags, geo: Geo, out: &mut Vec<Spec>) {
    let mut props = Vec::new();
    if let Some(n) = tag(tags, "addr:housenumber") {
        props.push(("housenumber", s(n)));
    }
    if let Some(n) = tag(tags, "addr:housename") {
        props.push(("housename", s(n)));
    }
    if !props.is_empty() {
        out.push(Spec {
            layer: Layer::Addresses,
            geo,
            min_zoom: 14,
            props,
        });
    }
}

/// Adds the place, public transport and point of interest features of
/// an object; answers whether there was a point of interest.
fn point_specs(tags: &Tags, geo: Geo, out: &mut Vec<Spec>) -> bool {
    // Places.
    if let Some(p) = tag(tags, "place") {
        let capital = tag(tags, "capital");
        let settlement = matches!(p, "city" | "town" | "village" | "hamlet");
        let kind = match capital {
            Some("yes" | "2") if settlement => "capital",
            Some("4") if settlement => "state_capital",
            _ => p,
        };
        // The zoom it shows from, and the population it is taken to
        // have where none is tagged.
        let (zoom, population) = match p {
            "city" => (6, 100_000),
            "town" => (7, 5000),
            "village" => (10, 100),
            "hamlet" => (10, 50),
            "suburb" => (10, 1000),
            "quarter" => (10, 500),
            "neighbourhood" => (10, 100),
            "isolated_dwelling" | "farm" => (10, 5),
            "island" | "locality" => (10, 0),
            "islet" | "square" => (14, 0),
            _ => (0, 0),
        };
        let zoom = if kind == p { zoom } else { 4 };
        if zoom > 0 && tag(tags, "name").is_some() {
            let mut props = vec![("kind", s(kind))];
            names(tags, &mut props);
            let pop = tag(tags, "population")
                .and_then(|v| v.replace([',', ' ', '.'], "").parse::<i64>().ok())
                .unwrap_or(population);
            props.push(("population", Value::Int(pop)));
            if let Some(c) = capital {
                props.push(("capital", s(c)));
            }
            out.push(Spec {
                layer: Layer::PlaceLabels,
                geo,
                min_zoom: zoom,
                props,
            });
        }
    }

    // Public transport.
    let transport = match (
        tag(tags, "railway"),
        tag(tags, "highway"),
        tag(tags, "amenity"),
        tag(tags, "aeroway"),
    ) {
        (Some(r @ ("station" | "halt")), _, _, _) => {
            Some((if r == "station" { "station" } else { "halt" }, 13))
        }
        (Some("tram_stop"), _, _, _) => Some(("tram_stop", 14)),
        (_, Some("bus_stop"), _, _) => Some(("bus_stop", 14)),
        (_, _, Some("bus_station"), _) => Some(("bus_station", 13)),
        (_, _, Some("ferry_terminal"), _) => Some(("ferry_terminal", 12)),
        (_, _, _, Some("aerodrome")) => Some(("aerodrome", 11)),
        (_, _, _, Some("helipad")) => Some(("helipad", 13)),
        _ if tag(tags, "aerialway") == Some("station") => Some(("aerialway_station", 13)),
        _ => None,
    };
    if let Some((kind, zoom)) = transport {
        let mut props = vec![("kind", s(kind))];
        names(tags, &mut props);
        if let Some(code) = tag(tags, "iata") {
            props.push(("iata", s(code)));
        }
        out.push(Spec {
            layer: Layer::PublicTransport,
            geo,
            min_zoom: zoom,
            props,
        });
        return false;
    }

    // Points of interest.
    const KEYS: [&str; 9] = [
        "amenity",
        "leisure",
        "tourism",
        "shop",
        "man_made",
        "historic",
        "emergency",
        "highway",
        "office",
    ];
    let mut props: Vec<(&'static str, Value)> = Vec::new();
    for key in KEYS {
        if let Some(v) = tag(tags, key) {
            let interesting = match key {
                "amenity" => {
                    !matches!(
                        v,
                        "parking_space"
                            | "bench"
                            | "waste_basket"
                            | "grave_yard"
                            | "school"
                            | "hospital"
                            | "university"
                            | "college"
                            | "parking"
                            | "prison"
                            | "bicycle_parking"
                    ) || geo == Geo::Point
                }
                "leisure" => {
                    matches!(
                        v,
                        "playground"
                            | "sports_centre"
                            | "stadium"
                            | "swimming_pool"
                            | "fitness_centre"
                            | "water_park"
                            | "marina"
                            | "golf_course"
                            | "miniature_golf"
                            | "dog_park"
                            | "picnic_table"
                            | "ice_rink"
                            | "sauna"
                            | "beach_resort"
                            | "bowling_alley"
                            | "amusement_arcade"
                            | "escape_game"
                            | "hackerspace"
                            | "park"
                            | "garden"
                    ) && (geo == Geo::Point || tag(tags, "name").is_some())
                }
                "man_made" => matches!(
                    v,
                    "tower"
                        | "lighthouse"
                        | "windmill"
                        | "watermill"
                        | "water_tower"
                        | "obelisk"
                        | "observatory"
                        | "telescope"
                        | "crane"
                        | "communications_tower"
                        | "chimney"
                        | "surveillance"
                        | "cross"
                        | "mast"
                        | "wastewater_plant"
                        | "water_well"
                        | "water_works"
                ),
                "historic" => matches!(
                    v,
                    "battlefield"
                        | "monument"
                        | "memorial"
                        | "castle"
                        | "fort"
                        | "ruins"
                        | "archaeological_site"
                        | "wayside_cross"
                        | "wayside_shrine"
                        | "manor"
                        | "palace"
                        | "city_gate"
                        | "building"
                        | "church"
                        | "tomb"
                ),
                "emergency" => matches!(
                    v,
                    "phone" | "fire_hydrant" | "defibrillator" | "ambulance_station"
                ),
                "highway" => matches!(v, "emergency_access_point"),
                _ => true,
            };
            if interesting {
                props.push((key, s(v)));
            }
        }
    }
    if props.is_empty() {
        return false;
    }
    names(tags, &mut props);
    for (key, prop) in [
        ("addr:housename", "housename"),
        ("addr:housenumber", "housenumber"),
        ("cuisine", "cuisine"),
        ("sport", "sport"),
        ("vending", "vending"),
        ("information", "information"),
        ("tower:type", "tower:type"),
        ("religion", "religion"),
        ("denomination", "denomination"),
    ] {
        if let Some(v) = tag(tags, key) {
            props.push((prop, s(v)));
        }
    }
    let amenity = tag(tags, "amenity");
    let flags: &[&'static str] = match amenity {
        Some("recycling") => &[
            "recycling:glass_bottles",
            "recycling:paper",
            "recycling:clothes",
            "recycling:scrap_metal",
        ],
        Some("bank") => &["atm"],
        _ => &[],
    };
    for &key in flags {
        props.push((key, Value::Bool(tag(tags, key) == Some("yes"))));
    }
    out.push(Spec {
        layer: Layer::Pois,
        geo,
        min_zoom: 14,
        props,
    });
    true
}

/// The features a boundary line yields at `admin_level`.
pub fn boundary_spec(admin_level: u8, maritime: bool, disputed: bool) -> Option<Spec> {
    let zoom = match admin_level {
        2 => 0,
        4 => 7,
        _ => return None,
    };
    Some(Spec {
        layer: Layer::Boundaries,
        geo: Geo::Line,
        min_zoom: zoom,
        props: vec![
            ("admin_level", Value::Int(i64::from(admin_level))),
            ("maritime", Value::Bool(maritime)),
            ("disputed", Value::Bool(disputed)),
        ],
    })
}

/// The attributes of a country's or state's label, but its size, if
/// `tags` (a boundary relation's) are one's.
pub fn boundary_label(tags: &Tags) -> Option<Vec<(&'static str, Value)>> {
    if tag(tags, "boundary") != Some("administrative") || tag(tags, "name").is_none() {
        return None;
    }
    let level = match tag(tags, "admin_level")? {
        "2" => 2,
        "4" => 4,
        _ => return None,
    };
    let mut props = vec![("admin_level", Value::Int(level))];
    names(tags, &mut props);
    Some(props)
}

/// The zoom a country's (`admin_level` 2) or state's label shows from, by
/// its area in km².
pub fn boundary_label_zoom(admin_level: u8, km2: f64) -> u8 {
    match (admin_level, km2) {
        (2, a) if a >= 2e6 => 2,
        (_, a) if a >= 7e5 => 3,
        (_, a) if a >= 1e5 => 4,
        _ => 5,
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn specs(tags: &[(&str, &str)], area: bool) -> Vec<Spec> {
        let mut out = Vec::new();
        way_specs(tags, area, &mut out);
        out
    }

    #[test]
    fn objects_land_in_their_layers() {
        let s = specs(
            &[
                ("highway", "primary"),
                ("name", "Boulevard Albert Ier"),
                ("bridge", "yes"),
            ],
            false,
        );
        assert_eq!(
            s.iter().map(|s| s.layer).collect::<Vec<_>>(),
            [Layer::Streets, Layer::StreetLabels]
        );
        assert_eq!(s[0].min_zoom, 8);
        assert!(s[0].props.contains(&("bridge", Value::Bool(true))));
        assert!(
            s[1].props
                .contains(&("name", Value::Str("Boulevard Albert Ier".into())))
        );
        let rail = specs(&[("railway", "rail")], false);
        assert_eq!(rail[0].props[0], ("kind", Value::Str("rail".into())));
        assert_eq!(rail.len(), 1);
        let b = specs(&[("building", "yes"), ("addr:housenumber", "7")], true);
        assert_eq!(
            b.iter().map(|s| s.layer).collect::<Vec<_>>(),
            [Layer::Buildings, Layer::Addresses]
        );
        let park = specs(&[("leisure", "park"), ("name", "Jardin Exotique")], true);
        assert_eq!(park[0].layer, Layer::Land);
        assert_eq!(park[1].layer, Layer::Pois);
        assert_eq!(park[1].geo, Geo::LabelPoint);
        let lake = specs(&[("natural", "water"), ("name", "Lac")], true);
        assert_eq!(
            lake.iter().map(|s| s.layer).collect::<Vec<_>>(),
            [Layer::WaterPolygons, Layer::WaterPolygonsLabels]
        );
        assert!(is_area(&[("building", "yes")]));
        assert!(!is_area(&[("highway", "residential")]));
        assert!(is_area(&[("highway", "pedestrian"), ("area", "yes")]));
        let mut out = Vec::new();
        node_specs(&[("amenity", "cafe"), ("name", "Café de Paris")], &mut out);
        assert_eq!(out[0].layer, Layer::Pois);
        out.clear();
        node_specs(
            &[
                ("place", "city"),
                ("name", "Monaco"),
                ("capital", "yes"),
                ("population", "38,367"),
            ],
            &mut out,
        );
        assert_eq!(out[0].min_zoom, 4);
        assert!(out[0].props.contains(&("population", Value::Int(38367))));
        out.clear();
        node_specs(&[("highway", "bus_stop"), ("name", "Casino")], &mut out);
        assert_eq!(out[0].layer, Layer::PublicTransport);
        assert!(boundary_spec(2, false, false).is_some());
        assert!(boundary_spec(8, false, false).is_none());
    }

    fn prop<'a>(spec: &'a Spec, key: &str) -> Option<&'a Value> {
        spec.props.iter().find(|(k, _)| *k == key).map(|(_, v)| v)
    }

    #[test]
    fn streets_follow_the_schema() {
        let link = specs(
            &[
                ("highway", "motorway_link"),
                ("ref", "A 1;E 25"),
                ("oneway", "-1"),
                ("access", "private"),
                ("bicycle", "designated"),
                ("tunnel", "culvert"),
            ],
            false,
        );
        assert_eq!(prop(&link[0], "kind"), Some(&s("motorway")));
        assert_eq!(prop(&link[0], "link"), Some(&Value::Bool(true)));
        assert_eq!(prop(&link[0], "oneway"), Some(&Value::Bool(true)));
        assert_eq!(prop(&link[0], "oneway_reverse"), Some(&Value::Bool(true)));
        assert_eq!(prop(&link[0], "tunnel"), Some(&Value::Bool(false)));
        assert_eq!(prop(&link[0], "motorcar"), Some(&s("no")));
        assert_eq!(prop(&link[0], "bicycle"), Some(&s("yes")));
        assert_eq!(prop(&link[0], "foot"), Some(&s("no")));
        let label = &link[1];
        assert_eq!(label.layer, Layer::StreetLabels);
        assert_eq!(label.min_zoom, 13);
        assert_eq!(prop(label, "kind"), Some(&s("motorway_link")));
        assert_eq!(prop(label, "ref"), Some(&s("A 1\nE 25")));
        assert_eq!(prop(label, "ref_rows"), Some(&Value::Int(2)));
        assert_eq!(prop(label, "ref_cols"), Some(&Value::Int(4)));
        let rail = specs(&[("railway", "rail"), ("service", "yard")], false);
        assert_eq!(rail[0].min_zoom, 10);
        assert_eq!(prop(&rail[0], "oneway"), Some(&Value::Bool(false)));
        assert!(prop(&rail[0], "motorcar").is_none());
        let square = specs(
            &[
                ("highway", "pedestrian"),
                ("area", "yes"),
                ("name", "Place"),
            ],
            true,
        );
        assert_eq!(
            square.iter().map(|s| s.layer).collect::<Vec<_>>(),
            [Layer::StreetPolygons, Layer::StreetPolygonsLabels]
        );
        let runway = specs(&[("area:aeroway", "runway")], true);
        assert_eq!(
            (runway[0].layer, runway[0].min_zoom),
            (Layer::StreetPolygons, 11)
        );
        let groyne = specs(&[("man_made", "groyne")], false);
        assert_eq!(prop(&groyne[0], "kind"), Some(&s("groyne")));
    }

    #[test]
    fn points_follow_the_schema() {
        let mut out = Vec::new();
        node_specs(
            &[
                ("highway", "motorway_junction"),
                ("ref", "12"),
                ("name", "Croix de Gasperich"),
            ],
            &mut out,
        );
        assert_eq!(
            (out[0].layer, out[0].min_zoom),
            (Layer::StreetLabelsPoints, 12)
        );
        assert_eq!(prop(&out[0], "ref"), Some(&s("12")));
        out.clear();
        node_specs(
            &[("place", "city"), ("name", "Ville"), ("capital", "4")],
            &mut out,
        );
        assert_eq!(prop(&out[0], "kind"), Some(&s("state_capital")));
        assert_eq!(prop(&out[0], "population"), Some(&Value::Int(100_000)));
        assert_eq!(out[0].min_zoom, 4);
        out.clear();
        node_specs(&[("place", "hamlet"), ("name", "Hameau")], &mut out);
        assert_eq!(out[0].min_zoom, 10);
        assert_eq!(prop(&out[0], "population"), Some(&Value::Int(50)));
        // A point of interest is not an address again.
        out.clear();
        node_specs(
            &[
                ("amenity", "bank"),
                ("atm", "yes"),
                ("addr:housenumber", "1"),
            ],
            &mut out,
        );
        assert_eq!(
            out.iter().map(|s| s.layer).collect::<Vec<_>>(),
            [Layer::Pois]
        );
        assert_eq!(prop(&out[0], "atm"), Some(&Value::Bool(true)));
        out.clear();
        node_specs(&[("aeroway", "aerodrome"), ("iata", "LUX")], &mut out);
        assert_eq!(prop(&out[0], "iata"), Some(&s("LUX")));
        let building = specs(&[("building", "yes"), ("addr:housenumber", "2")], true);
        assert_eq!(prop(&building[0], "dummy"), Some(&Value::Int(1)));
        assert_eq!(building[1].layer, Layer::Addresses);
    }

    #[test]
    fn countries_and_states_are_labelled_by_size() {
        let label = boundary_label(&[
            ("boundary", "administrative"),
            ("admin_level", "2"),
            ("name", "Lëtzebuerg"),
            ("name:de", "Luxemburg"),
        ])
        .unwrap();
        assert_eq!(label[0], ("admin_level", Value::Int(2)));
        assert!(label.contains(&("name_de", s("Luxemburg"))));
        assert!(boundary_label(&[("boundary", "administrative"), ("admin_level", "8")]).is_none());
        assert_eq!(boundary_label_zoom(2, 9.9e6), 2);
        assert_eq!(boundary_label_zoom(4, 9.9e6), 3);
        assert_eq!(boundary_label_zoom(2, 2.6e3), 5);
        assert_eq!(boundary_label_zoom(4, 2e5), 4);
    }
}
