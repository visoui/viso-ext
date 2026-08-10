//! The build: an OSM PBF file read in three passes (relations, then ways,
//! then nodes, so each pass keeps only what the later ones asked for),
//! then assembled into a routing graph, a search index and vector tiles.
//!
//! Way node lists are held as delta-coded varints and coordinates only
//! for the nodes some kept way uses, so memory follows what the outputs
//! need rather than the size of the file.

use std::collections::HashMap;
use std::io;
use std::path::{Path, PathBuf};
use std::rc::Rc;
use std::time::{Duration, Instant};

use viso_map_nav::{
    Address, GraphBuilder, LonLat, OsmRestriction, Place, SearchBuilder, Via, barrier_modes,
    classify_restriction, classify_way, traffic_signals,
};
use viso_tiles::{
    ArchiveFormat, ArchiveWriter, Bounds, Center, Compression, TileFormat, TileInfo, VectorLayer,
};

use crate::admin::{AreaAddress, AreaInfo, Areas, area_info};
use crate::coast::{join_directed, sea_polygons};
use crate::geom::{
    P, Rect, join_rings, label_point, mercator, point_in_ring, ring_area2, sphere_area, unmercator,
};
use crate::layers::{
    Geo, Layer, Spec, boundary_label, boundary_label_zoom, boundary_spec, is_area, node_specs,
    way_specs,
};
use crate::mvt::Value;
use crate::nodes::{NodeWriter, Nodes};
use crate::pbf::{MemberType, Pbf, Want};
use crate::places::{PlaceInfo, place_info, street_info};
use crate::tiles::{Feature, Fixed, Geometry, PropSets, TileOptions, cut, to_fixed};

/// What to build.
#[derive(Clone, Debug)]
pub struct Options {
    /// Vector tiles, cut this way; none to skip them.
    pub tiles: Option<TileOptions>,
    pub archive: ArchiveFormat,
    pub search: bool,
    pub graph: bool,
    /// Threads decoding the file.
    pub threads: usize,
    /// Bytes node positions may take in memory; past it they go to a
    /// file beside the outputs.
    pub node_memory: usize,
}

impl Default for Options {
    fn default() -> Options {
        let tiles = TileOptions::default();
        Options {
            threads: tiles.threads,
            tiles: Some(tiles),
            archive: ArchiveFormat::Pmtiles,
            search: true,
            graph: true,
            node_memory: 1 << 30,
        }
    }
}

/// What a build made.
#[derive(Clone, Debug, Default)]
pub struct Summary {
    pub nodes: u64,
    pub ways: u64,
    pub relations: u64,
    pub features: u64,
    pub tiles: u64,
    pub places: u64,
    pub graph_vertices: u64,
    pub graph_edges: u64,
    /// Whether node positions went past the memory budget to disk.
    pub nodes_on_disk: bool,
    /// The files written.
    pub outputs: Vec<(PathBuf, u64)>,
    /// How long each step took.
    pub steps: Vec<(&'static str, Duration)>,
}

/// The attribution OpenStreetMap data needs.
pub const ATTRIBUTION: &str = "<a href=\"https://www.openstreetmap.org/copyright\" target=\"_blank\">&copy; OpenStreetMap contributors</a>";

/// Node id lists, delta coded as zigzag varints.
#[derive(Default)]
struct Refs {
    bytes: Vec<u8>,
}

/// Where a node list is in [`Refs`].
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
struct Span {
    at: usize,
    len: u32,
}

impl Refs {
    fn push(&mut self, ids: &[i64]) -> Span {
        let at = self.bytes.len();
        let mut last = 0i64;
        for &id in ids {
            let mut v = crate::proto::zigzag(id.wrapping_sub(last));
            last = id;
            while v >= 0x80 {
                self.bytes.push(v as u8 | 0x80);
                v >>= 7;
            }
            self.bytes.push(v as u8);
        }
        Span {
            at,
            len: ids.len() as u32,
        }
    }

    fn get(&self, span: Span, out: &mut Vec<i64>) {
        out.clear();
        let mut i = span.at;
        let mut last = 0i64;
        for _ in 0..span.len {
            let mut v = 0u64;
            let mut shift = 0;
            loop {
                let b = self.bytes[i];
                i += 1;
                v |= u64::from(b & 0x7f) << shift;
                if b < 0x80 {
                    break;
                }
                shift += 7;
            }
            last = last.wrapping_add(crate::proto::unzigzag(v));
            out.push(last);
        }
    }
}

/// A feature waiting for its way's coordinates.
struct Pending {
    refs: Span,
    layer: Layer,
    geo: Geo,
    min_zoom: u8,
    props: u32,
}

/// An administrative or postcode boundary waiting for its ways.
struct Boundary {
    info: AreaInfo,
    outers: Vec<i64>,
    inners: Vec<i64>,
    /// For a country or state in the tiles, its label's attributes but
    /// its size.
    label: Option<Vec<(&'static str, Value)>>,
}

/// A multipolygon relation waiting for its ways.
struct Multipolygon {
    outers: Vec<i64>,
    inners: Vec<i64>,
    specs: Vec<(Layer, Geo, u8, u32)>,
    place: Option<PlaceInfo>,
}

/// Where a search place is.
enum Locus {
    At(LonLat),
    Way(Span),
    Relation(u32),
}

/// The positions of the file's nodes, by id.
struct Coords(Nodes);

impl Coords {
    fn get(&self, id: i64) -> Option<P> {
        let [lon, lat] = self.0.get(id)?;
        Some(mercator(f64::from(lon) * 1e-7, f64::from(lat) * 1e-7))
    }

    fn points(&self, ids: &[i64]) -> Vec<P> {
        let mut out: Vec<P> = ids.iter().filter_map(|&id| self.get(id)).collect();
        out.dedup();
        out
    }
}

fn spec_parts(spec: Spec, props: &mut PropSets) -> (Layer, Geo, u8, u32) {
    (spec.layer, spec.geo, spec.min_zoom, props.id(spec.props))
}

fn lonlat(p: P) -> LonLat {
    let (lon, lat) = unmercator(p);
    LonLat::new(lon, lat)
}

fn timed<T>(
    steps: &mut Vec<(&'static str, Duration)>,
    name: &'static str,
    work: impl FnOnce() -> T,
) -> T {
    let t = Instant::now();
    let r = work();
    steps.push((name, t.elapsed()));
    r
}

/// Builds map data from the PBF file `input` into `<prefix>.pmtiles` (or
/// `.mbtiles`), `<prefix>.search` and `<prefix>.graph`, telling `progress`
/// what it is doing.
pub fn build(
    input: &Path,
    prefix: &Path,
    options: &Options,
    progress: &mut dyn FnMut(&str),
) -> io::Result<Summary> {
    let mut summary = Summary::default();
    let threads = options.threads.max(1);
    let pbf = Pbf::open(input)?;
    let tiles = options.tiles.is_some();

    let mut props = PropSets::default();
    let mut graph = options.graph.then(GraphBuilder::new);
    let mut multipolygons: Vec<Multipolygon> = Vec::new();
    // Ways the relations need: multipolygon members, and boundary lines
    // with the lowest admin level of the relations they bound.
    let mut member_ways: HashMap<i64, Option<Span>> = HashMap::new();
    let mut boundary_ways: HashMap<i64, (u8, bool)> = HashMap::new();
    // Areas, for addresses and the side of the road traffic keeps to.
    let mut boundaries: Vec<Boundary> = Vec::new();
    let want_areas = options.search || options.graph;

    progress("reading relations");
    let mut steps = std::mem::take(&mut summary.steps);
    timed(&mut steps, "relations", || {
        pbf.for_each(Want::RELATIONS, threads, |b| {
            let mut tags: Vec<(&str, &str)> = Vec::new();
            for i in 0..b.relation_count() {
                summary.relations += 1;
                tags.clear();
                b.relation_tags(i, &mut tags);
                let kind = tags.iter().find(|(k, _)| *k == "type").map(|(_, v)| *v);
                if (want_areas || tiles)
                    && matches!(kind, Some("boundary" | "multipolygon"))
                    && let Some(info) = area_info(&tags)
                {
                    let label = tiles.then(|| boundary_label(&tags)).flatten();
                    if !want_areas && label.is_none() {
                        continue;
                    }
                    let (mut outers, mut inners) = (Vec::new(), Vec::new());
                    for (id, t, role) in b.members(i) {
                        if t == MemberType::Way {
                            if role == "inner" {
                                inners.push(id);
                            } else {
                                outers.push(id);
                            }
                            member_ways.insert(id, None);
                        }
                    }
                    boundaries.push(Boundary {
                        info,
                        outers,
                        inners,
                        label,
                    });
                }
                match kind {
                    Some("restriction")
                    | Some("restriction:motorcar")
                    | Some("restriction:bicycle") => {
                        let Some(graph) = graph.as_mut() else {
                            continue;
                        };
                        let Some((only, modes)) = classify_restriction(tags.as_slice()) else {
                            continue;
                        };
                        let (mut from, mut to) = (Vec::new(), Vec::new());
                        let (mut via_node, mut via_ways, mut bad) = (None, Vec::new(), false);
                        for (id, t, role) in b.members(i) {
                            match (role, t) {
                                ("from", MemberType::Way) => from.push(id),
                                ("to", MemberType::Way) => to.push(id),
                                ("via", MemberType::Node) => bad |= via_node.replace(id).is_some(),
                                ("via", MemberType::Way) => via_ways.push(id),
                                ("via", _) => bad = true,
                                _ => {}
                            }
                        }
                        let via = match (via_node, via_ways.is_empty()) {
                            (Some(n), true) => Via::Node(n),
                            (None, false) => Via::Ways(via_ways),
                            _ => continue,
                        };
                        // Several from ways (`no_entry`) or to ways
                        // (`no_exit`) are each a restriction; an `only_*`
                        // names one of each.
                        if bad
                            || from.is_empty()
                            || to.is_empty()
                            || (only && from.len() * to.len() > 1)
                        {
                            continue;
                        }
                        for &from_way in &from {
                            for &to_way in &to {
                                graph.add_restriction(OsmRestriction {
                                    from_way,
                                    via: via.clone(),
                                    to_way,
                                    only,
                                    modes,
                                });
                            }
                        }
                    }
                    Some("multipolygon") if tiles || options.search => {
                        let rest: Vec<(&str, &str)> =
                            tags.iter().copied().filter(|(k, _)| *k != "type").collect();
                        let mut specs = Vec::new();
                        if tiles {
                            let mut out = Vec::new();
                            way_specs(&rest, true, &mut out);
                            specs = out.into_iter().map(|s| spec_parts(s, &mut props)).collect();
                        }
                        let place = if options.search {
                            place_info(&rest)
                        } else {
                            None
                        };
                        if specs.is_empty() && place.is_none() {
                            continue;
                        }
                        let (mut outers, mut inners) = (Vec::new(), Vec::new());
                        for (id, t, role) in b.members(i) {
                            if t != MemberType::Way {
                                continue;
                            }
                            if role == "inner" {
                                inners.push(id)
                            } else {
                                outers.push(id)
                            }
                            member_ways.insert(id, None);
                        }
                        multipolygons.push(Multipolygon {
                            outers,
                            inners,
                            specs,
                            place,
                        });
                    }
                    Some("boundary") if tiles => {
                        let tag = |k: &str| tags.iter().find(|(t, _)| *t == k).map(|(_, v)| *v);
                        let disputed = tag("boundary") == Some("disputed");
                        if tag("boundary") != Some("administrative") && !disputed {
                            continue;
                        }
                        // A dispute without a level marks the lines; the
                        // countries' and states' own relations give it.
                        let level = match tag("admin_level").and_then(|l| l.parse::<u8>().ok()) {
                            Some(l) if boundary_spec(l, false, false).is_some() => l,
                            None if disputed => u8::MAX,
                            _ => continue,
                        };
                        for (id, t, _) in b.members(i) {
                            if t == MemberType::Way {
                                let e = boundary_ways.entry(id).or_insert((level, disputed));
                                e.0 = e.0.min(level);
                                e.1 |= disputed;
                            }
                        }
                    }
                    _ => {}
                }
            }
        })
    })?;

    progress("reading ways");
    let mut refs = Refs::default();
    let mut pending: Vec<Pending> = Vec::new();
    let mut coast: Vec<Span> = Vec::new();
    let mut seeds: Vec<(PlaceInfo, Locus)> = Vec::new();
    let mut streets: Vec<(PlaceInfo, Span)> = Vec::new();
    let mut specs: Vec<Spec> = Vec::new();
    timed(&mut steps, "ways", || {
        pbf.for_each(Want::WAYS, threads, |b| {
            let mut tags: Vec<(&str, &str)> = Vec::new();
            for i in 0..b.way_count() {
                summary.ways += 1;
                let id = b.way_ids[i];
                let nodes = b.way_refs(i);
                if nodes.len() < 2 {
                    continue;
                }
                tags.clear();
                b.way_tags(i, &mut tags);
                if let Some(graph) = graph.as_mut()
                    && let Some(attrs) = classify_way(tags.as_slice())
                {
                    graph.add_way(id, nodes, attrs);
                }
                let mut span = None;
                let mut span_of = |refs: &mut Refs| *span.get_or_insert_with(|| refs.push(nodes));
                if let Some(slot) = member_ways.get_mut(&id) {
                    *slot = Some(span_of(&mut refs));
                }
                if tags.is_empty() {
                    continue;
                }
                let closed = nodes.len() >= 4 && nodes[0] == nodes[nodes.len() - 1];
                let area = closed && is_area(&tags);
                if tiles {
                    if tags.contains(&("natural", "coastline")) {
                        coast.push(span_of(&mut refs));
                    }
                    specs.clear();
                    way_specs(&tags, area, &mut specs);
                    if let Some(&(level, disputed)) = boundary_ways.get(&id) {
                        let disputed = disputed || tags.contains(&("disputed", "yes"));
                        let maritime = tags.iter().any(|t| {
                            matches!(
                                *t,
                                ("maritime", "yes")
                                    | ("natural", "coastline")
                                    | ("boundary_type", "maritime")
                            )
                        });
                        specs.extend(boundary_spec(level, maritime, disputed));
                    }
                    for spec in specs.drain(..) {
                        let (layer, geo, min_zoom, p) = spec_parts(spec, &mut props);
                        pending.push(Pending {
                            refs: span_of(&mut refs),
                            layer,
                            geo,
                            min_zoom,
                            props: p,
                        });
                    }
                }
                if options.search {
                    if let Some(info) = street_info(&tags) {
                        streets.push((info, span_of(&mut refs)));
                    } else if let Some(info) = place_info(&tags) {
                        seeds.push((info, Locus::Way(span_of(&mut refs))));
                    }
                }
            }
        })
    })?;
    member_ways.shrink_to_fit();
    drop(boundary_ways);
    // Without the search, boundaries only say where traffic keeps left,
    // or label countries and states.
    if !options.search {
        boundaries.retain(|b| b.info.left_hand || b.label.is_some());
    }

    // Every node's position: nearly all are some way's, and holding them
    // all costs less than finding the needed ones first. A graph alone
    // takes just its own.
    progress("reading nodes");
    let all = tiles || options.search;
    let estimate = if all { pbf.estimate(Want::NODES) } else { 0 };
    // A graph alone still needs the nodes of the boundaries kept.
    let mut boundary_nodes: Vec<i64> = Vec::new();
    if !all {
        let mut ids = Vec::new();
        for b in &boundaries {
            for w in b.outers.iter().chain(&b.inners) {
                if let Some(Some(span)) = member_ways.get(w) {
                    refs.get(*span, &mut ids);
                    boundary_nodes.extend_from_slice(&ids);
                }
            }
        }
        boundary_nodes.sort_unstable();
        boundary_nodes.dedup();
    }
    let mut writer = NodeWriter::new(options.node_memory, with_extension(prefix, "nodes"));
    writer.reserve(estimate);
    let mut failed: io::Result<()> = Ok(());
    let mut features: Vec<Feature> = Vec::new();
    timed(&mut steps, "nodes", || {
        let mut out: Vec<Spec> = Vec::new();
        pbf.for_each(Want::NODES, threads, |b| {
            let mut tags: Vec<(&str, &str)> = Vec::new();
            let mut keep = |id: i64, at: [i32; 2]| {
                if failed.is_ok() {
                    failed = writer.push(id, at);
                }
            };
            if all {
                for i in 0..b.node_count() {
                    keep(b.node_ids[i], [b.node_lon[i], b.node_lat[i]]);
                }
            } else if let Some(g) = graph.as_mut() {
                for i in 0..b.node_count() {
                    let id = b.node_ids[i];
                    if boundary_nodes.binary_search(&id).is_ok() {
                        keep(id, [b.node_lon[i], b.node_lat[i]]);
                    }
                    if g.needs_node(id) {
                        g.set_node(
                            id,
                            f64::from(b.node_lon[i]) * 1e-7,
                            f64::from(b.node_lat[i]) * 1e-7,
                        );
                    }
                }
            }
            summary.nodes += b.node_count() as u64;
            for i in 0..b.node_count() {
                if !b.node_has_tags(i) {
                    continue;
                }
                let id = b.node_ids[i];
                let (flon, flat) = (
                    f64::from(b.node_lon[i]) * 1e-7,
                    f64::from(b.node_lat[i]) * 1e-7,
                );
                tags.clear();
                b.node_tags(i, &mut tags);
                if let Some(g) = graph.as_mut() {
                    g.set_barrier(id, barrier_modes(tags.as_slice()));
                    if let Some(d) = traffic_signals(tags.as_slice()) {
                        g.set_signal(id, d);
                    }
                }
                if tiles {
                    out.clear();
                    node_specs(&tags, &mut out);
                    let at = to_fixed(mercator(flon, flat));
                    for spec in out.drain(..) {
                        let (layer, _, min_zoom, p) = spec_parts(spec, &mut props);
                        features.push(Feature::new(layer, min_zoom, p, Geometry::Point(at)));
                    }
                }
                if options.search
                    && let Some(info) = place_info(&tags)
                {
                    seeds.push((info, Locus::At(LonLat::new(flon, flat))));
                }
            }
        })
    })?;
    failed?;
    let coords = Coords(writer.finish()?);
    summary.nodes_on_disk = coords.0.on_disk();
    if all && let Some(g) = graph.as_mut() {
        g.locate_nodes(|id| {
            let [x, y] = coords.0.get(id)?;
            Some(LonLat::new(f64::from(x) * 1e-7, f64::from(y) * 1e-7))
        });
    }

    // Boundaries from their member ways: the areas, and the labels of
    // countries and states whose every way is in the file.
    let mut labels: Vec<(f64, Feature)> = Vec::new();
    let areas = timed(&mut steps, "boundaries", || {
        let mut areas = Areas::new();
        let mut ids = Vec::new();
        let mut rings_of = |members: &[i64]| -> (Vec<Vec<P>>, bool) {
            let mut lists = Vec::new();
            let mut whole = true;
            for w in members {
                if let Some(Some(span)) = member_ways.get(w) {
                    refs.get(*span, &mut ids);
                    lists.push(ids.clone());
                } else {
                    whole = false;
                }
            }
            let (rings, left) = join_rings(lists);
            let rings = rings
                .iter()
                .map(|r| coords.points(r))
                .filter(|r| r.len() >= 3)
                .collect();
            (rings, whole && left == 0)
        };
        for b in boundaries.drain(..) {
            let (outers, outer_whole) = rings_of(&b.outers);
            let (inners, inner_whole) = rings_of(&b.inners);
            if let Some(mut label) = b.label
                && outer_whole
                && inner_whole
                && !outers.is_empty()
            {
                let polygon = assemble_polygon(outers.clone(), inners.clone());
                let area: f64 = polygon.iter().map(|r| sphere_area(r)).sum::<f64>().abs();
                let hectares = (area / 1e4).round();
                label.push(("way_area", Value::Float(hectares)));
                let p = props.id(label);
                let at = Geometry::Point(to_fixed(polygon_label(&polygon)));
                let zoom = boundary_label_zoom(b.info.level, area / 1e6);
                labels.push((hectares, Feature::new(Layer::BoundaryLabels, zoom, p, at)));
            }
            if options.search || b.info.left_hand {
                let mut rings = outers;
                rings.extend(inners);
                areas.add(b.info, &rings);
            }
        }
        Rc::new(areas)
    });

    if let Some(mut g) = graph.take() {
        progress("building the routing graph");
        if areas.has_left_hand() {
            let areas = Rc::clone(&areas);
            g.left_hand_traffic(move |p| areas.left_hand_at(mercator(p.lon, p.lat)));
        }
        let path = with_extension(prefix, "graph");
        let graph = timed(&mut steps, "graph", || g.build());
        summary.graph_vertices = graph.vertex_count() as u64;
        summary.graph_edges = graph.edge_count() as u64;
        let bytes = graph.to_bytes();
        std::fs::write(&path, &bytes)?;
        summary.outputs.push((path, bytes.len() as u64));
    }

    // Multipolygons from their member ways, for the tiles and the search.
    let ring_of = |ids: &[i64]| -> Vec<P> { coords.points(ids) };
    let polygons: Vec<Vec<Vec<P>>> = timed(&mut steps, "areas", || {
        let rings = |members: &[i64]| -> Vec<Vec<P>> {
            let mut lists = Vec::new();
            for w in members {
                if let Some(Some(span)) = member_ways.get(w) {
                    let mut v = Vec::new();
                    refs.get(*span, &mut v);
                    lists.push(v);
                }
            }
            let (rings, _) = join_rings(lists);
            rings
                .iter()
                .map(|r| ring_of(r))
                .filter(|r| r.len() >= 3)
                .collect()
        };
        multipolygons
            .iter()
            .map(|mp| assemble_polygon(rings(&mp.outers), rings(&mp.inners)))
            .collect()
    });
    drop(member_ways);

    if options.search {
        progress("building the search index");
        for (k, mp) in multipolygons.iter_mut().enumerate() {
            if let Some(info) = mp.place.take() {
                seeds.push((info, Locus::Relation(k as u32)));
            }
        }
        let seeds = std::mem::take(&mut seeds);
        let streets = std::mem::take(&mut streets);
        let (index_bytes, places) = timed(&mut steps, "search", || {
            let mut ids = Vec::new();
            let mut located: Vec<(PlaceInfo, LonLat)> =
                Vec::with_capacity(seeds.len() + streets.len());
            for (info, locus) in seeds {
                let at = match locus {
                    Locus::At(p) => Some(p),
                    Locus::Way(span) => {
                        refs.get(span, &mut ids);
                        let pts = ring_of(&ids);
                        let closed = ids.len() >= 4 && ids.first() == ids.last();
                        way_label(&pts, closed).map(lonlat)
                    }
                    Locus::Relation(k) => {
                        let p = &polygons[k as usize];
                        (!p.is_empty()).then(|| lonlat(polygon_label(p)))
                    }
                };
                if let Some(at) = at {
                    located.push((info, at));
                }
            }
            located.extend(cluster_streets(streets, &refs, &ring_of));
            // The areas around each place give what its tags do not; the
            // nearest settlement stands in for a city no boundary names.
            // Places share few distinct sets of areas: each set is kept
            // once.
            let mut around: Vec<u32> = Vec::with_capacity(located.len());
            let mut sets: Vec<AreaAddress> = Vec::new();
            let mut set_ids: HashMap<[u32; 5], u32> = HashMap::new();
            for (info, at) in &mut located {
                let ids = areas.address_ids(mercator(at.lon, at.lat));
                let id = *set_ids.entry(ids).or_insert_with(|| {
                    sets.push(areas.address(ids));
                    (sets.len() - 1) as u32
                });
                if info.city.is_none() {
                    info.city.clone_from(&sets[id as usize].city);
                }
                around.push(id);
            }
            drop(set_ids);
            name_cities(&mut located);
            let count = located.len();
            let mut builder = SearchBuilder::new();
            for ((info, position), set) in located.into_iter().zip(around) {
                let area = &sets[set as usize];
                let is_settlement = info
                    .category
                    .is_some_and(|c| c.starts_with("place=") && c != "place=address");
                // A settlement's own name in its address says nothing, nor
                // does the postcode at its centre, one of the several it
                // spans.
                let part = |p: Option<Box<str>>| {
                    p.filter(|p| !is_settlement || *p != info.name)
                        .map(String::from)
                };
                let city = part(info.city);
                let address = Address {
                    street: info.street.map(String::from),
                    housenumber: info.housenumber.map(String::from),
                    postcode: (!is_settlement)
                        .then(|| info.postcode.or(area.postcode.clone()))
                        .flatten()
                        .map(String::from),
                    district: part(area.district.clone()).filter(|d| city.as_ref() != Some(d)),
                    city,
                    region: part(area.region.clone()),
                    country: part(area.country.clone()),
                };
                builder.add(Place {
                    name: info.name.into(),
                    other_names: info.other_names.into_iter().map(String::from).collect(),
                    category: info.category.map(str::to_owned),
                    position,
                    importance: info.importance,
                    address,
                });
            }
            (builder.build().to_bytes(), count)
        });
        summary.places = places as u64;
        let path = with_extension(prefix, "search");
        std::fs::write(&path, &index_bytes)?;
        summary.outputs.push((path, index_bytes.len() as u64));
    }
    drop(seeds);
    drop(streets);

    let mut data_box = Rect::EMPTY;
    if tiles {
        progress("assembling features");
        timed(&mut steps, "assemble", || {
            let mut ids = Vec::new();
            let mut last: Option<(Span, Vec<P>)> = None;
            for p in pending.drain(..) {
                if last.as_ref().is_none_or(|l| l.0 != p.refs) {
                    refs.get(p.refs, &mut ids);
                    last = Some((p.refs, ring_of(&ids)));
                }
                let pts = &last.as_ref().unwrap().1;
                if let Some(g) = way_geometry(pts, p.geo) {
                    let mut id = p.props;
                    if p.layer.sized() {
                        let area = closed_ring(pts).map_or(0.0, |r| ring_area2(&r).abs() / 2.0);
                        id = with_size(&mut props, id, area);
                    }
                    features.push(Feature::new(p.layer, p.min_zoom, id, g));
                }
            }
            for (mp, polygon) in multipolygons.iter().zip(&polygons) {
                if polygon.is_empty() {
                    continue;
                }
                for &(layer, geo, min_zoom, mut p) in &mp.specs {
                    if layer.sized() {
                        let area = polygon.iter().map(|r| ring_area2(r)).sum::<f64>() / 2.0;
                        p = with_size(&mut props, p, area.abs());
                    }
                    let g = if geo == Geo::Area {
                        Geometry::Polygon(
                            polygon
                                .iter()
                                .map(|r| r.iter().map(|p| to_fixed(*p)).collect())
                                .collect(),
                        )
                    } else {
                        Geometry::Point(to_fixed(polygon_label(polygon)))
                    };
                    features.push(Feature::new(layer, min_zoom, p, g));
                }
            }
            // The sea, from the coastlines, within the extract's box.
            if !coast.is_empty() {
                let lists: Vec<Vec<i64>> = coast
                    .iter()
                    .map(|s| {
                        let mut v = Vec::new();
                        refs.get(*s, &mut v);
                        v
                    })
                    .collect();
                let chains: Vec<Vec<P>> = join_directed(lists)
                    .iter()
                    .map(|c| ring_of(c))
                    .filter(|c| c.len() >= 2)
                    .collect();
                let r = match pbf.header.bbox {
                    Some([w, s, e, n]) => {
                        let (a, b) = (mercator(w, n), mercator(e, s));
                        Rect {
                            x0: a[0],
                            y0: a[1],
                            x1: b[0],
                            y1: b[1],
                        }
                    }
                    // Without a box in the header, the box of every node.
                    None => {
                        let (mut w, mut s, mut e, mut n) = (i32::MAX, i32::MAX, i32::MIN, i32::MIN);
                        let _ = coords.0.for_each(|[x, y]| {
                            (w, e, s, n) = (w.min(x), e.max(x), s.min(y), n.max(y));
                        });
                        let (a, b) = (
                            mercator(f64::from(w) * 1e-7, f64::from(n) * 1e-7),
                            mercator(f64::from(e) * 1e-7, f64::from(s) * 1e-7),
                        );
                        Rect {
                            x0: a[0],
                            y0: a[1],
                            x1: b[0],
                            y1: b[1],
                        }
                    }
                };
                let ocean = props.id(Vec::new());
                for polygon in sea_polygons(&chains, &r) {
                    let rings = polygon
                        .iter()
                        .map(|r| r.iter().map(|p| to_fixed(*p)).collect())
                        .collect();
                    features.push(Feature::new(
                        Layer::Ocean,
                        0,
                        ocean,
                        Geometry::Polygon(rings),
                    ));
                }
            }
            // Country and state labels largest first.
            labels.sort_by(|a, b| b.0.total_cmp(&a.0));
            features.extend(labels.drain(..).map(|(_, f)| f));
            features.shrink_to_fit();
            order_features(&mut features, &props);
            for f in &features {
                data_box.union(&f.rect());
            }
        });
    }
    summary.features = features.len() as u64;
    drop(pending);
    drop(polygons);
    drop(multipolygons);
    drop(refs);
    drop(coords);

    if let Some(tile_options) = &options.tiles {
        progress("cutting tiles");
        let ext = match options.archive {
            ArchiveFormat::Pmtiles => "pmtiles",
            ArchiveFormat::Mbtiles => "mbtiles",
        };
        let path = with_extension(prefix, ext);
        let bounds = match pbf.header.bbox {
            Some([west, south, east, north]) => Bounds {
                west,
                south,
                east,
                north,
            },
            None if !data_box.is_empty() => {
                let (west, north) = unmercator([data_box.x0, data_box.y0]);
                let (east, south) = unmercator([data_box.x1, data_box.y1]);
                Bounds {
                    west,
                    south,
                    east,
                    north,
                }
            }
            None => Bounds::WORLD,
        };
        let info = tile_info(prefix, &bounds, tile_options, &features);
        let mut writer =
            ArchiveWriter::create(&path, options.archive, &info).map_err(io::Error::other)?;
        let count = timed(&mut steps, "tiles", || {
            cut(&features, &props, tile_options, |z, x, y, bytes| {
                writer.add_tile(z, x, y, &bytes)
            })
        })
        .map_err(io::Error::other)?;
        drop(features);
        let size = timed(&mut steps, "archive", || writer.finish()).map_err(io::Error::other)?;
        summary.tiles = count;
        summary.outputs.push((path, size));
    }
    summary.steps = steps;
    Ok(summary)
}

fn with_extension(prefix: &Path, ext: &str) -> PathBuf {
    let mut s = prefix.as_os_str().to_owned();
    s.push(".");
    s.push(ext);
    PathBuf::from(s)
}

/// The geometry a way's points make as `geo`.
fn way_geometry(pts: &[P], geo: Geo) -> Option<Geometry> {
    let fixed = |pts: &[P]| -> Vec<Fixed> { pts.iter().map(|p| to_fixed(*p)).collect() };
    match geo {
        Geo::Line => (pts.len() >= 2).then(|| Geometry::Line(fixed(pts))),
        Geo::Area => {
            let mut ring = closed_ring(pts)?;
            if ring_area2(&ring) < 0.0 {
                ring.reverse();
            }
            Some(Geometry::Polygon(vec![fixed(&ring)]))
        }
        Geo::Point | Geo::LabelPoint => way_label(pts, true).map(|p| Geometry::Point(to_fixed(p))),
    }
}

/// A closed way's points without the closing repeat, if they make a ring.
fn closed_ring(pts: &[P]) -> Option<Vec<P>> {
    let mut ring = pts.to_vec();
    if ring.len() > 1 && ring.first() == ring.last() {
        ring.pop();
    }
    (ring.len() >= 3 && ring_area2(&ring) != 0.0).then_some(ring)
}

/// Where a way's label goes: inside it when closed, else halfway along.
fn way_label(pts: &[P], closed: bool) -> Option<P> {
    if closed && let Some(ring) = closed_ring(pts) {
        return Some(label_point(&ring, &[]));
    }
    halfway(pts)
}

fn halfway(pts: &[P]) -> Option<P> {
    let len: f64 = pts
        .windows(2)
        .map(|w| ((w[1][0] - w[0][0]).powi(2) + (w[1][1] - w[0][1]).powi(2)).sqrt())
        .sum();
    let mut left = len / 2.0;
    for w in pts.windows(2) {
        let d = ((w[1][0] - w[0][0]).powi(2) + (w[1][1] - w[0][1]).powi(2)).sqrt();
        if d >= left && d > 0.0 {
            let t = left / d;
            return Some([
                w[0][0] + (w[1][0] - w[0][0]) * t,
                w[0][1] + (w[1][1] - w[0][1]) * t,
            ]);
        }
        left -= d;
    }
    pts.first().copied()
}

/// Outer rings turned clockwise on screen, each followed by the holes
/// inside it, turned the other way.
fn assemble_polygon(outers: Vec<Vec<P>>, inners: Vec<Vec<P>>) -> Vec<Vec<P>> {
    let mut outers: Vec<(f64, Vec<P>)> = outers
        .into_iter()
        .map(|mut r| {
            let a = ring_area2(&r);
            if a < 0.0 {
                r.reverse();
            }
            (a.abs(), r)
        })
        .filter(|(a, _)| *a > 0.0)
        .collect();
    // Smallest first, so a hole goes to the tightest ring around it.
    outers.sort_by(|a, b| a.0.total_cmp(&b.0));
    let mut holes: Vec<Vec<Vec<P>>> = vec![Vec::new(); outers.len()];
    for mut inner in inners {
        if ring_area2(&inner) > 0.0 {
            inner.reverse();
        }
        if let Some(k) = outers.iter().position(|(_, o)| {
            point_in_ring(inner[0], o) || point_in_ring(inner[inner.len() / 2], o)
        }) {
            holes[k].push(inner);
        }
    }
    let mut out = Vec::new();
    for ((_, o), h) in outers.into_iter().zip(holes).rev() {
        out.push(o);
        out.extend(h);
    }
    out
}

/// A property set with `way_area` added: `area` of the unit square, in m²
/// of the Mercator plane at the equator's scale.
fn with_size(props: &mut PropSets, id: u32, area: f64) -> u32 {
    const SIDE: f64 = 2.0 * std::f64::consts::PI * 6_378_137.0;
    let mut set = props.get(id).to_vec();
    set.push(("way_area", Value::Float((area * SIDE * SIDE).round())));
    props.id(set)
}

/// Puts features in layer order, and within a layer as the schema sorts
/// it: labels of larger areas and places of more people first, streets by
/// `z_order` (drawn upwards) and their labels the other way round (placed
/// first); otherwise as they came.
fn order_features(features: &mut [Feature], props: &PropSets) {
    let rank: Vec<f64> = (0..props.len() as u32)
        .map(|id| {
            props
                .get(id)
                .iter()
                .find_map(|(k, v)| match (*k, v) {
                    ("way_area", Value::Float(a)) => Some(-a),
                    ("population", Value::Int(n)) => Some(-(*n as f64)),
                    ("z_order", Value::Int(z)) => Some(*z as f64),
                    _ => None,
                })
                .unwrap_or(0.0)
        })
        .collect();
    let key = |f: &Feature| {
        let r = rank[f.props as usize];
        (
            f.layer,
            if f.layer == Layer::StreetLabels {
                -r
            } else {
                r
            },
        )
    };
    let mut order: Vec<u32> = (0..features.len() as u32).collect();
    order.sort_by(|&a, &b| {
        let (ka, kb) = (key(&features[a as usize]), key(&features[b as usize]));
        ka.0.cmp(&kb.0).then(ka.1.total_cmp(&kb.1))
    });
    // Moved into place cycle by cycle: `order[k]` is the feature that
    // belongs at `k`.
    for start in 0..order.len() {
        if order[start] as usize == start || order[start] == u32::MAX {
            continue;
        }
        let mut k = start;
        loop {
            let from = order[k] as usize;
            order[k] = u32::MAX;
            if from == start {
                break;
            }
            features.swap(k, from);
            k = from;
        }
    }
}

/// The label point of a polygon's largest ring.
fn polygon_label(polygon: &[Vec<P>]) -> P {
    // Rings come largest first.
    let outer = &polygon[0];
    let holes: Vec<Vec<P>> = polygon[1..]
        .iter()
        .take_while(|r| ring_area2(r) < 0.0)
        .cloned()
        .collect();
    label_point(outer, &holes)
}

/// Streets of one name close together, as one place each: the middle of
/// its longest piece.
fn cluster_streets(
    streets: Vec<(PlaceInfo, Span)>,
    refs: &Refs,
    points: &impl Fn(&[i64]) -> Vec<P>,
) -> Vec<(PlaceInfo, LonLat)> {
    // Pieces within about 300 m count as one street.
    const GAP: f64 = 300.0 / 40_075_016.0;
    let mut ids = Vec::new();
    let mut pieces: Vec<(PlaceInfo, Vec<P>, Rect)> = Vec::with_capacity(streets.len());
    for (info, span) in streets {
        refs.get(span, &mut ids);
        let pts = points(&ids);
        if pts.len() >= 2 {
            let r = Rect::of(&pts);
            pieces.push((info, pts, r));
        }
    }
    pieces.sort_by(|a, b| a.0.name.cmp(&b.0.name).then(a.2.x0.total_cmp(&b.2.x0)));
    let mut out = Vec::new();
    let mut i = 0;
    while i < pieces.len() {
        let mut j = i;
        while j < pieces.len() && pieces[j].0.name == pieces[i].0.name {
            j += 1;
        }
        // Union pieces whose boxes come within the gap, sweeping by x.
        let group = &pieces[i..j];
        let mut parent: Vec<usize> = (0..group.len()).collect();
        fn find(parent: &mut [usize], mut a: usize) -> usize {
            while parent[a] != a {
                parent[a] = parent[parent[a]];
                a = parent[a];
            }
            a
        }
        for (a, ga) in group.iter().enumerate() {
            let ra = ga.2;
            for (b, gb) in group.iter().enumerate().skip(a + 1) {
                let rb = gb.2;
                if rb.x0 > ra.x1 + GAP {
                    break;
                }
                if rb.y0 <= ra.y1 + GAP && ra.y0 <= rb.y1 + GAP {
                    let (x, y) = (find(&mut parent, a), find(&mut parent, b));
                    parent[x] = y;
                }
            }
        }
        // Per cluster: its longest piece, that piece's size, the best
        // importance and every other name.
        type Cluster = (usize, f64, f32, Vec<Box<str>>);
        let mut best: HashMap<usize, Cluster> = HashMap::new();
        for (k, piece) in group.iter().enumerate() {
            let root = find(&mut parent, k);
            let len = piece.2.width() + piece.2.height();
            let e = best.entry(root).or_insert((k, -1.0, 0.0, Vec::new()));
            if len > e.1 {
                e.0 = k;
                e.1 = len;
            }
            e.2 = e.2.max(piece.0.importance);
            for o in &piece.0.other_names {
                if !e.3.contains(o) {
                    e.3.push(o.clone());
                }
            }
        }
        let mut found: Vec<_> = best.into_values().collect();
        found.sort_by_key(|f| f.0);
        for (k, _, importance, other_names) in found {
            let (info, pts, _) = &group[k];
            if let Some(p) = halfway(pts) {
                let mut info = info.clone();
                info.importance = importance;
                info.other_names = other_names;
                out.push((info, lonlat(p)));
            }
        }
        i = j;
    }
    out
}

/// Gives places without a city in their address the nearest settlement's
/// name.
fn name_cities(places: &mut [(PlaceInfo, LonLat)]) {
    const CELL: f64 = 0.2;
    let cell = |p: LonLat| ((p.lon / CELL).floor() as i32, (p.lat / CELL).floor() as i32);
    type Settlement = (LonLat, f64, Box<str>);
    let mut grid: HashMap<(i32, i32), Vec<Settlement>> = HashMap::new();
    for (info, at) in places.iter() {
        if info.settlement > 0.0 {
            grid.entry(cell(*at)).or_default().push((
                *at,
                f64::from(info.settlement),
                info.name.clone(),
            ));
        }
    }
    if grid.is_empty() {
        return;
    }
    for (info, at) in places.iter_mut() {
        if info.city.is_some() || info.settlement > 0.0 {
            continue;
        }
        let (cx, cy) = cell(*at);
        let mut best: Option<(f64, &str)> = None;
        for dx in -1..=1 {
            for dy in -1..=1 {
                for (p, reach, name) in grid.get(&(cx + dx, cy + dy)).into_iter().flatten() {
                    let d = at.distance(*p);
                    // Nearer relative to its reach wins: a city beats a
                    // village a little closer.
                    let score = d / reach;
                    if d <= *reach && best.is_none_or(|b| score < b.0) {
                        best = Some((score, name));
                    }
                }
            }
        }
        if let Some((_, name)) = best
            && *name != *info.name
        {
            info.city = Some(name.into());
        }
    }
}

/// The archive's description: Shortbread layers with the fields and zooms
/// they have.
fn tile_info(
    prefix: &Path,
    bounds: &Bounds,
    options: &TileOptions,
    features: &[Feature],
) -> TileInfo {
    let mut min_zoom: HashMap<Layer, u8> = HashMap::new();
    for f in features {
        let z = min_zoom.entry(f.layer).or_insert(f.min_zoom);
        *z = (*z).min(f.min_zoom);
    }
    let vector_layers = Layer::ALL
        .iter()
        .filter_map(|l| {
            let z = *min_zoom.get(l)?;
            Some(VectorLayer {
                id: l.name().to_owned(),
                description: None,
                min_zoom: Some(z.max(options.min_zoom)),
                max_zoom: Some(options.max_zoom),
                fields: l
                    .fields()
                    .iter()
                    .map(|f| ((*f).to_owned(), field_type(f).to_owned()))
                    .collect(),
            })
        })
        .collect();
    let name = prefix.file_name().map(|n| n.to_string_lossy().into_owned());
    TileInfo {
        format: TileFormat::Mvt,
        tile_compression: if options.gzip {
            Compression::Gzip
        } else {
            Compression::None
        },
        min_zoom: options.min_zoom,
        max_zoom: options.max_zoom,
        bounds: Some(*bounds),
        center: Some(Center {
            lon: (bounds.west + bounds.east) / 2.0,
            lat: (bounds.south + bounds.north) / 2.0,
            zoom: f64::from(options.max_zoom.saturating_sub(2).max(options.min_zoom)),
        }),
        name,
        description: Some(
            "Shortbread vector tiles from OpenStreetMap, built by viso-map-build".to_owned(),
        ),
        attribution: Some(ATTRIBUTION.to_owned()),
        version: Some("1.1".to_owned()),
        vector_layers,
        tile_size: 512,
    }
}

fn field_type(field: &str) -> &'static str {
    match field {
        "admin_level" | "population" | "z_order" | "way_area" | "ref_rows" | "ref_cols"
        | "dummy" => "Number",
        "link" | "rail" | "tunnel" | "bridge" | "oneway" | "oneway_reverse" | "maritime"
        | "disputed" | "atm" => "Boolean",
        f if f.starts_with("recycling:") => "Boolean",
        _ => "String",
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn refs_round_trip() {
        let mut r = Refs::default();
        let a = r.push(&[5, 3, 1_000_000_000_000, -7]);
        let b = r.push(&[42]);
        let mut out = Vec::new();
        r.get(a, &mut out);
        assert_eq!(out, [5, 3, 1_000_000_000_000, -7]);
        r.get(b, &mut out);
        assert_eq!(out, [42]);
    }

    #[test]
    fn polygons_take_their_holes() {
        let big = vec![[0.0, 0.0], [0.0, 10.0], [10.0, 10.0], [10.0, 0.0]];
        let small = vec![[20.0, 0.0], [22.0, 0.0], [22.0, 2.0], [20.0, 2.0]];
        let hole = vec![[4.0, 4.0], [6.0, 4.0], [6.0, 6.0], [4.0, 6.0]];
        let p = assemble_polygon(vec![small, big], vec![hole]);
        assert_eq!(p.len(), 3);
        assert!(ring_area2(&p[0]) > 0.0 && (ring_area2(&p[0]) - 200.0).abs() < 1e-9);
        assert!(ring_area2(&p[1]) < 0.0);
        assert!(ring_area2(&p[2]) > 0.0);
        let l = polygon_label(&p);
        assert!(point_in_ring(l, &p[0]) && !point_in_ring(l, &p[1]));
    }

    #[test]
    fn features_take_the_schema_order() {
        let mut props = PropSets::default();
        let small = props.id(vec![("way_area", Value::Float(5.0))]);
        let big = props.id(vec![("way_area", Value::Float(50.0))]);
        let low = props.id(vec![("z_order", Value::Int(-3))]);
        let high = props.id(vec![("z_order", Value::Int(9))]);
        let plain = props.id(Vec::new());
        let at = |x: u32| Geometry::Point([x, x]);
        let mut f = vec![
            Feature::new(Layer::Pois, 14, plain, at(1)),
            Feature::new(Layer::WaterPolygonsLabels, 10, small, at(2)),
            Feature::new(Layer::Streets, 5, high, at(3)),
            Feature::new(Layer::Pois, 14, plain, at(4)),
            Feature::new(Layer::WaterPolygonsLabels, 10, big, at(5)),
            Feature::new(Layer::Streets, 5, low, at(6)),
            Feature::new(Layer::StreetLabels, 5, low, at(7)),
            Feature::new(Layer::StreetLabels, 5, high, at(8)),
        ];
        order_features(&mut f, &props);
        let got: Vec<u32> = f.iter().map(|f| f.bbox[0][0]).collect();
        assert_eq!(got, [6, 3, 5, 2, 8, 7, 1, 4]);
    }

    #[test]
    fn areas_on_the_sphere() {
        // One degree square at the equator: about 12,364 km² on the
        // ellipsoid, a little more on the sphere.
        let ring = [
            mercator(0.0, 1.0),
            mercator(1.0, 1.0),
            mercator(1.0, 0.0),
            mercator(0.0, 0.0),
        ];
        assert!(ring_area2(&ring) > 0.0);
        let a = sphere_area(&ring);
        assert!((a / 1e6 / 12_364.0 - 1.0).abs() < 0.005, "{a}");
        let mut back = ring.to_vec();
        back.reverse();
        assert!((sphere_area(&back) + a).abs() < 1e-3);
    }
}
