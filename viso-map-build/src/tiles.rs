//! Cutting features into vector tiles: per zoom, each feature simplified
//! once for that zoom, then clipped to every tile it touches, with small
//! areas and lines left out below the top zoom and street and river
//! pieces joined back into long lines.

use std::collections::HashMap;
use std::sync::atomic::{AtomicUsize, Ordering};
use std::sync::{Condvar, Mutex};

use crate::geom::{
    P, Rect, clip_line, clip_ring, point_in_ring, ring_area2, simplify, simplify_ring,
};
use crate::layers::Layer;
use crate::mvt::{EXTENT, Shape, TileWriter, Value};
use viso_tiles::{tile_coord, tile_id};

/// A point stored compactly: the unit square in 2³² steps, a centimetre
/// or so.
pub type Fixed = [u32; 2];

const SCALE: f64 = 4_294_967_296.0;

#[inline]
pub fn to_fixed(p: P) -> Fixed {
    [
        (p[0].clamp(0.0, 1.0) * SCALE).min(SCALE - 1.0) as u32,
        (p[1].clamp(0.0, 1.0) * SCALE).min(SCALE - 1.0) as u32,
    ]
}

#[inline]
pub fn from_fixed(f: Fixed) -> P {
    [f64::from(f[0]) / SCALE, f64::from(f[1]) / SCALE]
}

/// A feature's shape.
#[derive(Clone, Debug, PartialEq)]
pub enum Geometry {
    Point(Fixed),
    Line(Vec<Fixed>),
    /// Rings, each outer ring (positive area, y down) followed by its holes.
    Polygon(Vec<Vec<Fixed>>),
}

/// A feature to tile.
#[derive(Clone, Debug)]
pub struct Feature {
    pub layer: Layer,
    pub min_zoom: u8,
    /// Index into the property sets.
    pub props: u32,
    pub geometry: Geometry,
    /// The corners of its box: least x and y, greatest x and y.
    pub bbox: [Fixed; 2],
}

impl Feature {
    pub fn new(layer: Layer, min_zoom: u8, props: u32, geometry: Geometry) -> Feature {
        let mut bbox = [[u32::MAX; 2], [0; 2]];
        let mut add = |p: &Fixed| {
            bbox[0] = [bbox[0][0].min(p[0]), bbox[0][1].min(p[1])];
            bbox[1] = [bbox[1][0].max(p[0]), bbox[1][1].max(p[1])];
        };
        match &geometry {
            Geometry::Point(p) => add(p),
            Geometry::Line(l) => l.iter().for_each(add),
            Geometry::Polygon(r) => r.iter().flatten().for_each(add),
        }
        Feature {
            layer,
            min_zoom,
            props,
            geometry,
            bbox,
        }
    }

    /// Its box in the unit square.
    pub fn rect(&self) -> Rect {
        let (a, b) = (from_fixed(self.bbox[0]), from_fixed(self.bbox[1]));
        Rect {
            x0: a[0],
            y0: a[1],
            x1: b[0],
            y1: b[1],
        }
    }
}

/// Property sets, shared by the features that have the same.
#[derive(Default)]
pub struct PropSets {
    sets: Vec<Vec<(&'static str, Value)>>,
    /// The sets by hash.
    ids: HashMap<u64, Vec<u32>>,
    hasher: std::hash::RandomState,
}

impl PropSets {
    pub fn id(&mut self, props: Vec<(&'static str, Value)>) -> u32 {
        use std::hash::BuildHasher;
        let hash = self.hasher.hash_one(&props);
        let ids = self.ids.entry(hash).or_default();
        if let Some(&id) = ids.iter().find(|&&id| self.sets[id as usize] == props) {
            return id;
        }
        let id = self.sets.len() as u32;
        ids.push(id);
        self.sets.push(props);
        id
    }

    pub fn get(&self, id: u32) -> &[(&'static str, Value)] {
        &self.sets[id as usize]
    }

    pub fn len(&self) -> usize {
        self.sets.len()
    }

    pub fn is_empty(&self) -> bool {
        self.sets.is_empty()
    }
}

/// How tiles are cut.
#[derive(Clone, Copy, Debug)]
pub struct TileOptions {
    pub min_zoom: u8,
    pub max_zoom: u8,
    /// Tile units around each tile that features still reach into.
    pub buffer: f64,
    pub threads: usize,
    /// Gzip each tile, as PMTiles and MBTiles vector tiles usually are.
    pub gzip: bool,
}

impl Default for TileOptions {
    fn default() -> TileOptions {
        TileOptions {
            min_zoom: 0,
            max_zoom: 14,
            buffer: 64.0,
            threads: std::thread::available_parallelism().map_or(4, |n| n.get()),
            gzip: true,
        }
    }
}

/// A shape in the unit square.
#[derive(Clone, Debug)]
enum Simple {
    Point(P),
    Lines(Vec<Vec<P>>),
    /// Each outer ring (positive) followed by its holes.
    Polygon(Vec<Vec<P>>),
}

/// The tile units in the unit square at zoom `z`.
fn unit(z: u8) -> f64 {
    1.0 / (f64::from(EXTENT) * f64::from(1u32 << z))
}

/// The shape of `f` simplified for zoom `z`, or nothing when it is too
/// small to see there. Lines of layers that join up are kept however
/// short, so the joined line has no gaps.
fn simplified(f: &Feature, z: u8, top: bool) -> Option<Simple> {
    let units = unit(z);
    // Half a pixel of a 512-pixel tile, a quarter at the top zoom, which is
    // drawn magnified.
    let tolerance = if top { units * 2.0 } else { units * 4.0 };
    match &f.geometry {
        Geometry::Point(p) => Some(Simple::Point(from_fixed(*p))),
        Geometry::Line(l) => {
            let pts: Vec<P> = l.iter().map(|p| from_fixed(*p)).collect();
            let s = simplify(&pts, tolerance);
            if !top && !f.layer.merges() {
                let len: f64 = s.windows(2).map(|w| dist(w[0], w[1])).sum();
                if len < units * 8.0 {
                    return None;
                }
            }
            (s.len() >= 2).then(|| Simple::Lines(vec![s]))
        }
        Geometry::Polygon(rings) if !top && f.layer.dissolves() => {
            // Joined with its neighbours in each tile first, and simplified
            // after: simplified alone, shared edges would no longer match.
            Some(Simple::Polygon(
                rings
                    .iter()
                    .map(|r| r.iter().map(|p| from_fixed(*p)).collect())
                    .collect(),
            ))
        }
        Geometry::Polygon(rings) => {
            let min_area = if top { 0.0 } else { (units * 16.0).powi(2) };
            let mut out: Vec<Vec<P>> = Vec::new();
            let mut outer_kept = false;
            for ring in rings {
                let pts: Vec<P> = ring.iter().map(|p| from_fixed(*p)).collect();
                let area = ring_area2(&pts) / 2.0;
                if area > 0.0 {
                    outer_kept = false;
                    if area < min_area {
                        continue;
                    }
                    let s = simplify_ring(&pts, tolerance);
                    if s.len() >= 3 && ring_area2(&s) > 0.0 {
                        out.push(s);
                        outer_kept = true;
                    }
                } else if outer_kept && -area >= min_area {
                    let s = simplify_ring(&pts, tolerance);
                    if s.len() >= 3 && ring_area2(&s) < 0.0 {
                        out.push(s);
                    }
                }
            }
            (!out.is_empty()).then_some(Simple::Polygon(out))
        }
    }
}

#[inline]
fn dist(a: P, b: P) -> f64 {
    ((b[0] - a[0]).powi(2) + (b[1] - a[1]).powi(2)).sqrt()
}

/// What of `shape` lies in `r`.
fn clip(shape: &Simple, r: &Rect) -> Option<Simple> {
    match shape {
        Simple::Point(p) => (p[0] >= r.x0 && p[0] <= r.x1 && p[1] >= r.y0 && p[1] <= r.y1)
            .then_some(Simple::Point(*p)),
        Simple::Lines(lines) => {
            let mut out = Vec::new();
            for l in lines {
                let b = Rect::of(l);
                if b.x0 >= r.x0 && b.x1 <= r.x1 && b.y0 >= r.y0 && b.y1 <= r.y1 {
                    out.push(l.clone());
                } else if b.intersects(r) {
                    out.extend(clip_line(l, r));
                }
            }
            (!out.is_empty()).then_some(Simple::Lines(out))
        }
        Simple::Polygon(rings) => {
            let mut out = Vec::new();
            let mut keep_holes = false;
            for ring in rings {
                let outer = ring_area2(ring) > 0.0;
                if !outer && !keep_holes {
                    continue;
                }
                let b = Rect::of(ring);
                let c = if b.x0 >= r.x0 && b.x1 <= r.x1 && b.y0 >= r.y0 && b.y1 <= r.y1 {
                    ring.clone()
                } else if b.intersects(r) {
                    clip_ring(ring, r)
                } else {
                    Vec::new()
                };
                let a = if c.len() >= 3 { ring_area2(&c) } else { 0.0 };
                if outer {
                    keep_holes = a > 0.0;
                    if keep_holes {
                        out.push(c);
                    }
                } else if a < 0.0 {
                    out.push(c);
                }
            }
            (!out.is_empty()).then_some(Simple::Polygon(out))
        }
    }
}

/// The tile `x`, `y` of zoom `z` with `pad` around it, in the unit square.
fn tile_rect(z: u8, x: u32, y: u32, pad: f64) -> Rect {
    let n = f64::from(1u32 << z);
    Rect {
        x0: (f64::from(x) - pad) / n,
        y0: (f64::from(y) - pad) / n,
        x1: (f64::from(x) + 1.0 + pad) / n,
        y1: (f64::from(y) + 1.0 + pad) / n,
    }
}

/// A big feature's part in one tile, simplified and clipped.
struct Piece {
    feature: u32,
    shape: Simple,
}

/// Features spanning more tiles than this are simplified once and cut by
/// halving their range again and again; smaller ones are simplified and
/// clipped in each tile they reach, as they are encoded.
const SPLIT_SPAN: u64 = 4;

/// Marks a tile's member as a [`Piece`] rather than a whole feature.
const PIECE: u32 = 1 << 31;

/// Cuts `shape` into the tiles `x0..=x1` × `y0..=y1` it covers by halving
/// the range, each half clipped from the piece before.
#[allow(clippy::too_many_arguments)]
fn split(
    shape: Simple,
    feature: u32,
    z: u8,
    (x0, x1, y0, y1): (u32, u32, u32, u32),
    pad: f64,
    refs: &mut Vec<(u64, u32)>,
    pieces: &mut Vec<Piece>,
) {
    if x0 == x1 && y0 == y1 {
        let Some(shape) = clip(&shape, &tile_rect(z, x0, y0, pad)) else {
            return;
        };
        refs.push((
            tile_id(z, x0, y0).unwrap_or(u64::MAX),
            PIECE | pieces.len() as u32,
        ));
        pieces.push(Piece { feature, shape });
        return;
    }
    let n = f64::from(1u32 << z);
    let halves = if x1 - x0 >= y1 - y0 {
        let mid = x0 + (x1 - x0) / 2;
        [(x0, mid, y0, y1), (mid + 1, x1, y0, y1)]
    } else {
        let mid = y0 + (y1 - y0) / 2;
        [(x0, x1, y0, mid), (x0, x1, mid + 1, y1)]
    };
    for (a, b, c, d) in halves {
        let r = Rect {
            x0: (f64::from(a) - pad) / n,
            y0: (f64::from(c) - pad) / n,
            x1: (f64::from(b) + 1.0 + pad) / n,
            y1: (f64::from(d) + 1.0 + pad) / n,
        };
        if let Some(part) = clip(&shape, &r) {
            split(part, feature, z, (a, b, c, d), pad, refs, pieces);
        }
    }
}

/// Runs `work` over `0..n` in chunks of `chunk` on `threads` threads,
/// answering each chunk's result in order.
fn par_chunks<R: Send>(
    n: usize,
    chunk: usize,
    threads: usize,
    work: impl Fn(std::ops::Range<usize>) -> R + Sync,
) -> Vec<R> {
    let chunks = n.div_ceil(chunk);
    let next = AtomicUsize::new(0);
    let results: Vec<Mutex<Option<R>>> = (0..chunks).map(|_| Mutex::new(None)).collect();
    std::thread::scope(|s| {
        for _ in 0..threads.clamp(1, chunks.max(1)) {
            s.spawn(|| {
                loop {
                    let c = next.fetch_add(1, Ordering::Relaxed);
                    if c >= chunks {
                        break;
                    }
                    let r = work(c * chunk..((c + 1) * chunk).min(n));
                    *results[c].lock().unwrap() = Some(r);
                }
            });
        }
    });
    results
        .into_iter()
        .map(|m| m.into_inner().unwrap().unwrap())
        .collect()
}

/// Cuts `features` into tiles from `min_zoom` to `max_zoom` and hands each
/// tile to `emit`, in tile-id order, from the calling thread. Answers the
/// number of tiles; stops at the first error `emit` answers.
pub fn cut<E>(
    features: &[Feature],
    props: &PropSets,
    options: &TileOptions,
    mut emit: impl FnMut(u8, u32, u32, Vec<u8>) -> Result<(), E>,
) -> Result<u64, E> {
    let threads = options.threads.max(1);
    let pad = options.buffer / f64::from(EXTENT);
    let mut count = 0u64;
    for z in options.min_zoom..=options.max_zoom {
        let top = z == options.max_zoom;
        let n = f64::from(1u32 << z);
        let last = (1u32 << z) - 1;
        let visible: Vec<u32> = (0..features.len() as u32)
            .filter(|&i| features[i as usize].min_zoom <= z)
            .collect();

        // The tiles each feature reaches; big ones simplified and cut up
        // on the way.
        let parts = par_chunks(visible.len(), 1024, threads, |range| {
            let mut refs: Vec<(u64, u32)> = Vec::new();
            let mut pieces: Vec<Piece> = Vec::new();
            for k in range {
                let feature = visible[k];
                let f = &features[feature as usize];
                let b = f.rect();
                let span = |lo: f64, hi: f64| {
                    let a = ((lo - pad / n) * n).floor().clamp(0.0, f64::from(last)) as u32;
                    let b = ((hi + pad / n) * n).floor().clamp(0.0, f64::from(last)) as u32;
                    (a, b)
                };
                let (x0, x1) = span(b.x0, b.x1);
                let (y0, y1) = span(b.y0, b.y1);
                let tiles = u64::from(x1 - x0 + 1) * u64::from(y1 - y0 + 1);
                if tiles > SPLIT_SPAN {
                    if let Some(shape) = simplified(f, z, top) {
                        split(
                            shape,
                            feature,
                            z,
                            (x0, x1, y0, y1),
                            pad,
                            &mut refs,
                            &mut pieces,
                        );
                    }
                } else {
                    for x in x0..=x1 {
                        for y in y0..=y1 {
                            refs.push((tile_id(z, x, y).unwrap_or(u64::MAX), feature));
                        }
                    }
                }
            }
            (refs, pieces)
        });
        let mut refs: Vec<(u64, u32)> = Vec::new();
        let mut pieces: Vec<Piece> = Vec::new();
        for (r, p) in parts {
            let base = pieces.len() as u32;
            refs.extend(
                r.into_iter()
                    .map(|(t, s)| (t, if s & PIECE != 0 { s + base } else { s })),
            );
            pieces.extend(p);
        }
        refs.sort_unstable();
        let mut groups: Vec<std::ops::Range<usize>> = Vec::new();
        let mut i = 0;
        while i < refs.len() {
            let start = i;
            while i < refs.len() && refs[i].0 == refs[start].0 {
                i += 1;
            }
            groups.push(start..i);
        }

        // Tiles encoded in parallel, handed on in order; no thread runs
        // more than a few tiles ahead of the next one due.
        let window = threads * 8;
        let next = AtomicUsize::new(0);
        let gate = (Mutex::new((0usize, false)), Condvar::new());
        let (sender, receiver) = std::sync::mpsc::channel::<(usize, Option<Vec<u8>>)>();
        let mut failed = None;
        std::thread::scope(|s| {
            for _ in 0..threads.min(groups.len().max(1)) {
                let sender = sender.clone();
                let (groups, refs, pieces, next, gate) = (&groups, &refs, &pieces, &next, &gate);
                s.spawn(move || {
                    loop {
                        let g = next.fetch_add(1, Ordering::Relaxed);
                        if g >= groups.len() {
                            break;
                        }
                        {
                            let mut open = gate.0.lock().unwrap_or_else(|e| e.into_inner());
                            while !open.1 && g >= open.0 + window {
                                open = gate.1.wait(open).unwrap_or_else(|e| e.into_inner());
                            }
                            if open.1 {
                                break;
                            }
                        }
                        let members = &refs[groups[g].clone()];
                        let (_, x, y) = tile_coord(members[0].0);
                        let bytes =
                            encode_tile(z, x, y, members, pieces, features, props, options, top);
                        if sender.send((g, bytes)).is_err() {
                            break;
                        }
                    }
                });
            }
            drop(sender);
            let mut waiting: std::collections::BTreeMap<usize, Option<Vec<u8>>> =
                Default::default();
            let mut due = 0;
            'receive: for (g, bytes) in receiver {
                waiting.insert(g, bytes);
                while let Some(bytes) = waiting.remove(&due) {
                    if let Some(bytes) = bytes {
                        let (_, x, y) = tile_coord(refs[groups[due].start].0);
                        if let Err(e) = emit(z, x, y, bytes) {
                            failed = Some(e);
                            break 'receive;
                        }
                        count += 1;
                    }
                    due += 1;
                    gate.0.lock().unwrap_or_else(|e| e.into_inner()).0 = due;
                    gate.1.notify_all();
                }
            }
            gate.0.lock().unwrap_or_else(|e| e.into_inner()).1 = true;
            gate.1.notify_all();
        });
        if let Some(e) = failed {
            return Err(e);
        }
    }
    Ok(count)
}

/// One tile's features, clipped, quantized and encoded.
#[allow(clippy::too_many_arguments)]
fn encode_tile(
    z: u8,
    x: u32,
    y: u32,
    members: &[(u64, u32)],
    pieces: &[Piece],
    features: &[Feature],
    props: &PropSets,
    options: &TileOptions,
    top: bool,
) -> Option<Vec<u8>> {
    let n = f64::from(1u32 << z);
    let extent = f64::from(EXTENT);
    let rect = tile_rect(z, x, y, options.buffer / extent);
    let q = |p: P| -> [i32; 2] {
        [
            ((p[0] * n - f64::from(x)) * extent).round() as i32,
            ((p[1] * n - f64::from(y)) * extent).round() as i32,
        ]
    };
    // Features in their input order, simplified and clipped here unless
    // cut up before.
    let mut order: Vec<(u32, u32)> = members
        .iter()
        .map(|&(_, slot)| {
            (
                if slot & PIECE != 0 {
                    pieces[(slot & !PIECE) as usize].feature
                } else {
                    slot
                },
                slot,
            )
        })
        .collect();
    order.sort_unstable();
    let quantize = |line: &[P]| -> Vec<[i32; 2]> {
        let mut out: Vec<[i32; 2]> = line.iter().map(|p| q(*p)).collect();
        out.dedup();
        out
    };

    // Lines of one layer and property set go together (joined below the
    // top zoom); everything else one feature each.
    type Parts = Vec<((Layer, u32), Vec<Vec<[i32; 2]>>)>;
    let mut lines: Parts = Vec::new();
    let mut line_slot: HashMap<(Layer, u32), usize> = HashMap::new();
    let mut shaped: Vec<(Layer, u32, Shape)> = Vec::new();
    // Rings of areas to join, by layer and property set.
    let mut areas: Parts = Vec::new();
    let mut area_slot: HashMap<(Layer, u32), usize> = HashMap::new();
    for (feature, slot) in order {
        let f = &features[feature as usize];
        let owned;
        let shape = if slot & PIECE != 0 {
            &pieces[(slot & !PIECE) as usize].shape
        } else {
            let Some(s) = simplified(f, z, top).and_then(|s| clip(&s, &rect)) else {
                continue;
            };
            owned = s;
            &owned
        };
        match shape {
            Simple::Point(p) => shaped.push((f.layer, f.props, Shape::Points(vec![q(*p)]))),
            Simple::Lines(parts) => {
                let key = (f.layer, f.props);
                let i = *line_slot.entry(key).or_insert_with(|| {
                    lines.push((key, Vec::new()));
                    lines.len() - 1
                });
                for part in parts {
                    let ip = quantize(part);
                    if ip.len() >= 2 {
                        lines[i].1.push(ip);
                    }
                }
            }
            Simple::Polygon(rings) if !top && f.layer.dissolves() => {
                let key = (f.layer, f.props);
                let i = *area_slot.entry(key).or_insert_with(|| {
                    areas.push((key, Vec::new()));
                    areas.len() - 1
                });
                for ring in rings {
                    let mut ip = quantize(ring);
                    while ip.len() > 1 && ip.first() == ip.last() {
                        ip.pop();
                    }
                    if ip.len() >= 3 && area2_i(&ip) != 0 {
                        areas[i].1.push(ip);
                    }
                }
            }
            Simple::Polygon(rings) => {
                let mut out: Vec<Vec<[i32; 2]>> = Vec::new();
                let mut keep_holes = false;
                for ring in rings {
                    let outer = ring_area2(ring) > 0.0;
                    if !outer && !keep_holes {
                        continue;
                    }
                    let mut ip = quantize(ring);
                    while ip.len() > 1 && ip.first() == ip.last() {
                        ip.pop();
                    }
                    let a = if ip.len() >= 3 { area2_i(&ip) } else { 0 };
                    if outer {
                        keep_holes = a > 0;
                        if keep_holes {
                            out.push(ip);
                        }
                    } else if a < 0 {
                        out.push(ip);
                    }
                }
                if !out.is_empty() {
                    shaped.push((f.layer, f.props, Shape::Polygons(out)));
                }
            }
        }
    }
    for ((layer, p), rings) in areas {
        let polygon = dissolve(rings);
        if !polygon.is_empty() {
            shaped.push((layer, p, Shape::Polygons(polygon)));
        }
    }
    for ((layer, p), mut parts) in lines {
        if parts.is_empty() {
            continue;
        }
        if layer.merges() && !top {
            parts = join_lines(parts);
        }
        shaped.push((layer, p, Shape::Lines(parts)));
    }
    if shaped.is_empty() {
        return None;
    }
    // Layers in drawing order; within one, features as they came.
    shaped.sort_by_key(|(l, _, _)| *l);
    let mut tile = TileWriter::new();
    let mut values: Vec<(&str, Value)> = Vec::new();
    for (layer, p, shape) in &shaped {
        values.clear();
        values.extend(props.get(*p).iter().map(|(k, v)| (*k, v.clone())));
        tile.layer(layer.name()).add(None, shape, &values);
    }
    if tile.is_empty() {
        return None;
    }
    let bytes = tile.encode();
    Some(if options.gzip {
        viso_tiles::codec::gzip(&bytes, 6)
    } else {
        bytes
    })
}

/// Areas of one kind in a tile joined into one: edges two rings share,
/// running opposite ways, cancel, and what is left is walked into rings,
/// then simplified by half a pixel; rings too small to see are left out.
/// Answers outer rings each followed by its holes.
fn dissolve(rings: Vec<Vec<[i32; 2]>>) -> Vec<Vec<[i32; 2]>> {
    type Pt = [i32; 2];
    let mut edges: HashMap<(Pt, Pt), u32> = HashMap::new();
    for r in &rings {
        for i in 0..r.len() {
            let (a, b) = (r[i], r[(i + 1) % r.len()]);
            if a == b {
                continue;
            }
            match edges.get_mut(&(b, a)) {
                Some(c) => {
                    *c -= 1;
                    if *c == 0 {
                        edges.remove(&(b, a));
                    }
                }
                None => *edges.entry((a, b)).or_default() += 1,
            }
        }
    }
    drop(rings);
    let mut left: Vec<(Pt, Pt)> = Vec::with_capacity(edges.len());
    for (e, c) in edges {
        left.extend(std::iter::repeat_n(e, c as usize));
    }
    left.sort_unstable();
    // Outgoing edges by start point, as ranges of `left`, used from the back.
    let mut out_of: HashMap<Pt, (usize, usize)> = HashMap::new();
    let mut i = 0;
    while i < left.len() {
        let start = i;
        while i < left.len() && left[i].0 == left[start].0 {
            i += 1;
        }
        out_of.insert(left[start].0, (start, i));
    }
    let mut take = |p: Pt| -> Option<Pt> {
        let r = out_of.get_mut(&p)?;
        (r.1 > r.0).then(|| {
            r.1 -= 1;
            left[r.1].1
        })
    };
    let mut walked: Vec<Vec<Pt>> = Vec::new();
    let starts: Vec<Pt> = {
        let mut s: Vec<Pt> = left.iter().map(|e| e.0).collect();
        s.dedup();
        s
    };
    for s in starts {
        while let Some(mut cur) = take(s) {
            let mut ring = vec![s];
            while cur != s {
                ring.push(cur);
                match take(cur) {
                    Some(n) => cur = n,
                    None => break,
                }
            }
            if ring.len() >= 3 {
                walked.push(ring);
            }
        }
    }

    // Simplified, and sorted into outer rings and holes.
    const TOLERANCE: f64 = 4.0;
    const MIN_AREA2: i64 = 2 * 16 * 16;
    let mut outers: Vec<(Vec<Pt>, Rect)> = Vec::new();
    let mut holes: Vec<Vec<Pt>> = Vec::new();
    for ring in walked {
        let f: Vec<P> = ring
            .iter()
            .map(|p| [f64::from(p[0]), f64::from(p[1])])
            .collect();
        let mut s: Vec<Pt> = simplify_ring(&f, TOLERANCE)
            .iter()
            .map(|p| [p[0].round() as i32, p[1].round() as i32])
            .collect();
        s.dedup();
        if s.len() < 3 {
            continue;
        }
        let a = area2_i(&s);
        if a >= MIN_AREA2 {
            let r = Rect::of(
                &s.iter()
                    .map(|p| [f64::from(p[0]), f64::from(p[1])])
                    .collect::<Vec<P>>(),
            );
            outers.push((s, r));
        } else if a <= -MIN_AREA2 {
            holes.push(s);
        }
    }
    let mut owned: Vec<Vec<Vec<Pt>>> = vec![Vec::new(); outers.len()];
    for h in holes {
        let p = [f64::from(h[0][0]), f64::from(h[0][1])];
        let inside = outers
            .iter()
            .enumerate()
            .filter(|(_, (o, r))| {
                p[0] >= r.x0 && p[0] <= r.x1 && p[1] >= r.y0 && p[1] <= r.y1 && {
                    let f: Vec<P> = o
                        .iter()
                        .map(|q| [f64::from(q[0]), f64::from(q[1])])
                        .collect();
                    point_in_ring(p, &f)
                }
            })
            .min_by_key(|(_, (o, _))| area2_i(o));
        if let Some((k, _)) = inside {
            owned[k].push(h);
        }
    }
    let mut out = Vec::new();
    for ((o, _), h) in outers.into_iter().zip(owned) {
        out.push(o);
        out.extend(h);
    }
    out
}

/// Twice the signed area of a ring in tile units.
fn area2_i(ring: &[[i32; 2]]) -> i64 {
    let mut a = 0i64;
    for i in 0..ring.len() {
        let (p, q) = (ring[i], ring[(i + 1) % ring.len()]);
        a += i64::from(p[0]) * i64::from(q[1]) - i64::from(q[0]) * i64::from(p[1]);
    }
    a
}

/// Joins lines whose end is another's start.
fn join_lines(mut parts: Vec<Vec<[i32; 2]>>) -> Vec<Vec<[i32; 2]>> {
    if parts.len() < 2 {
        return parts;
    }
    let mut by_start: HashMap<[i32; 2], Vec<usize>> = HashMap::new();
    for (i, p) in parts.iter().enumerate() {
        by_start.entry(p[0]).or_default().push(i);
    }
    let mut used = vec![false; parts.len()];
    let mut has_pred = vec![false; parts.len()];
    for p in &parts {
        if let Some(v) = by_start.get(p.last().unwrap()) {
            for &j in v {
                has_pred[j] = true;
            }
        }
    }
    let order: Vec<usize> = (0..parts.len())
        .filter(|&i| !has_pred[i])
        .chain(0..parts.len())
        .collect();
    let mut out = Vec::new();
    for start in order {
        if used[start] {
            continue;
        }
        used[start] = true;
        let mut line = std::mem::take(&mut parts[start]);
        loop {
            let end = *line.last().unwrap();
            let next = by_start
                .get(&end)
                .and_then(|v| v.iter().copied().find(|&j| !used[j]));
            let Some(j) = next else { break };
            used[j] = true;
            let more = std::mem::take(&mut parts[j]);
            line.extend_from_slice(&more[1..]);
        }
        out.push(line);
    }
    out
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::geom::mercator;
    use crate::mvt::decode;

    #[test]
    fn neighbouring_areas_join() {
        // Two squares sharing an edge, and a third apart with a hole.
        let a = vec![[0, 0], [100, 0], [100, 100], [0, 100]];
        let b = vec![[100, 0], [200, 0], [200, 100], [100, 100]];
        let c = vec![[300, 0], [500, 0], [500, 200], [300, 200]];
        let hole = vec![[350, 50], [350, 150], [450, 150], [450, 50]];
        assert!(area2_i(&a) > 0 && area2_i(&hole) < 0);
        let out = dissolve(vec![a, b, c, hole]);
        assert_eq!(out.len(), 3, "{out:?}");
        assert_eq!(area2_i(&out[0]), 2 * 200 * 100);
        assert_eq!(
            out[0].len(),
            4,
            "the shared edge's corners simplify away: {:?}",
            out[0]
        );
        assert_eq!(area2_i(&out[1]), 2 * 200 * 200);
        assert_eq!(area2_i(&out[2]), -2 * 100 * 100);
        // Too small to see.
        assert!(dissolve(vec![vec![[0, 0], [5, 0], [5, 5], [0, 5]]]).is_empty());
    }

    #[test]
    fn features_cut_into_tiles() {
        let mut props = PropSets::default();
        let road = props.id(vec![("kind", Value::Str("primary".into()))]);
        let none = props.id(Vec::new());
        assert_eq!(props.id(vec![("kind", Value::Str("primary".into()))]), road);
        let a = mercator(7.40, 43.73);
        let b = mercator(7.45, 43.74);
        let c = mercator(7.50, 43.74);
        let square: Vec<Fixed> = [
            mercator(7.42, 43.735),
            mercator(7.43, 43.735),
            mercator(7.43, 43.73),
            mercator(7.42, 43.73),
        ]
        .into_iter()
        .map(to_fixed)
        .collect();
        let features = vec![
            Feature::new(
                Layer::Streets,
                8,
                road,
                Geometry::Line(vec![to_fixed(a), to_fixed(b)]),
            ),
            Feature::new(
                Layer::Streets,
                8,
                road,
                Geometry::Line(vec![to_fixed(b), to_fixed(c)]),
            ),
            Feature::new(Layer::Buildings, 14, none, Geometry::Polygon(vec![square])),
            Feature::new(
                Layer::Pois,
                14,
                none,
                Geometry::Point(to_fixed(mercator(7.425, 43.733))),
            ),
        ];
        assert!(
            ring_area2(&[
                mercator(7.42, 43.735),
                mercator(7.43, 43.735),
                mercator(7.43, 43.73),
                mercator(7.42, 43.73)
            ]) > 0.0
        );
        let mut tiles = HashMap::new();
        let n = cut(
            &features,
            &props,
            &TileOptions {
                min_zoom: 0,
                max_zoom: 14,
                buffer: 64.0,
                threads: 3,
                gzip: false,
            },
            |z, x, y, bytes| {
                assert!(tiles.insert((z, x, y), bytes).is_none());
                Ok::<(), ()>(())
            },
        )
        .unwrap();
        assert_eq!(n as usize, tiles.len());
        // Below zoom 8, nothing.
        assert!(tiles.keys().all(|k| k.0 >= 8));
        // At zoom 10 the two pieces join into one line.
        let (x, y) = ((a[0] * 1024.0) as u32, (a[1] * 1024.0) as u32);
        let t = decode(&tiles[&(10, x, y)]).unwrap();
        assert_eq!(t.len(), 1);
        match &t[0].features[0].shape {
            Shape::Lines(l) => assert_eq!(l.len(), 1, "{l:?}"),
            s => panic!("{s:?}"),
        }
        // The building and the poi at zoom 14, in the tile that holds them.
        let p = mercator(7.425, 43.733);
        let key = (14, (p[0] * 16384.0) as u32, (p[1] * 16384.0) as u32);
        let t = decode(&tiles[&key]).unwrap();
        let names: Vec<&str> = t.iter().map(|l| l.name.as_str()).collect();
        assert!(
            names.contains(&"buildings") && names.contains(&"pois"),
            "{names:?}"
        );
        let building = t.iter().find(|l| l.name == "buildings").unwrap();
        match &building.features[0].shape {
            Shape::Polygons(r) => {
                let f: Vec<[f64; 2]> = r[0]
                    .iter()
                    .map(|p| [f64::from(p[0]), f64::from(p[1])])
                    .collect();
                assert!(ring_area2(&f) > 0.0);
            }
            s => panic!("{s:?}"),
        }
    }
}
