//! The routing graph: junctions as vertices, the ways between them as
//! edges with their shape, speeds per mode and direction, names, turn
//! restrictions and barriers, and a grid for finding the edge nearest a
//! position.
//!
//! Vertices are only where ways meet, end, or a barrier or restriction
//! sits; the nodes in between are the edges' shape. Every edge is stored
//! once, and leaves each of its ends as an arc, so a search walks out of a
//! vertex through one contiguous run of arcs.

mod build;
mod landmarks;
mod maneuver;
pub mod profile;
mod route;
mod turns;

use std::path::Path;
use std::sync::OnceLock;

use crate::fmt::{self, FormatError, Reader, Strings, Writer};
use crate::geo::{self, Frame, LonLat};

pub use build::{GraphBuilder, OsmRestriction, Via};
pub use landmarks::Landmarks;
pub use maneuver::{Maneuver, ManeuverKind, Side};
pub use profile::{
    Mode, RoadClass, Tags, WayAttrs, barrier_modes, classify_restriction, classify_way,
    traffic_signals,
};
pub use route::{Route, RouteEdge, Router, SNAP_DISTANCE, SearchStats, Walk};
pub use turns::SignalDirection;

use turns::{Restrictions, TurnTable};

const MAGIC: [u8; 4] = *b"VMNG";
const VERSION: u32 = 2;

/// No name.
pub(crate) const NONE: u32 = u32::MAX;

/// An arc out of a vertex: along an edge, from one of its ends.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct Arc {
    pub head: u32,
    pub edge: u32,
    /// Whether it runs against the edge's own direction, from its end to
    /// its start.
    pub reversed: bool,
}

/// What an edge is, for display and instructions.
#[derive(Clone, Copy, Debug, PartialEq)]
pub struct EdgeInfo<'a> {
    pub from: u32,
    pub to: u32,
    pub length: f64,
    pub class: RoadClass,
    pub name: Option<&'a str>,
    pub reference: Option<&'a str>,
    pub roundabout: bool,
    pub link: bool,
    pub tunnel: bool,
    pub bridge: bool,
    pub toll: bool,
}

/// A position put onto the nearest usable edge.
#[derive(Clone, Copy, Debug, PartialEq)]
pub struct Snap {
    pub edge: u32,
    /// How far along the edge, in metres from its start.
    pub offset: f64,
    /// The point on the edge.
    pub position: LonLat,
    /// From the position asked about, in metres.
    pub distance: f64,
    /// The position asked about.
    pub query: LonLat,
    /// Where a heading was given and the edge runs both ways: whether to
    /// leave against the edge's direction (`Some(true)`) or along it.
    pub direction: Option<bool>,
}

/// The edges near each cell of a grid over the graph.
#[derive(Clone, Debug, Default)]
struct Grid {
    /// Cell size, in degrees × 10⁷.
    cell: i32,
    /// Occupied cells, sorted: x in the high half, y in the low.
    keys: Vec<u64>,
    starts: Vec<u32>,
    edges: Vec<u32>,
}

impl Grid {
    fn key(cx: i32, cy: i32) -> u64 {
        (u64::from(cx as u32) << 32) | u64::from(cy as u32)
    }

    fn cell_of(&self, lon: i32, lat: i32) -> (i32, i32) {
        (lon.div_euclid(self.cell), lat.div_euclid(self.cell))
    }

    fn edges_in(&self, cx: i32, cy: i32) -> &[u32] {
        match self.keys.binary_search(&Grid::key(cx, cy)) {
            Ok(i) => &self.edges[self.starts[i] as usize..self.starts[i + 1] as usize],
            Err(_) => &[],
        }
    }
}

/// A routing graph, loaded.
pub struct RouteGraph {
    vlon: Vec<i32>,
    vlat: Vec<i32>,
    /// Bits 0–2: the modes a barrier stops; traffic lights.
    vflags: Vec<u8>,
    first_out: Vec<u32>,
    arc_head: Vec<u32>,
    /// `edge << 1 | reversed`.
    arc_ref: Vec<u32>,
    edge_from: Vec<u32>,
    edge_to: Vec<u32>,
    /// Decimetres.
    length: Vec<u32>,
    /// km/h per mode and direction: `[car, car back, bike, bike back,
    /// foot, foot back]`.
    speeds: Vec<[u8; 6]>,
    class: Vec<u8>,
    flags: Vec<u16>,
    name: Vec<u32>,
    reference: Vec<u32>,
    /// Where each edge's inner points start in the shape pool; one more
    /// than there are edges.
    shape_start: Vec<u32>,
    shape_lon: Vec<i32>,
    shape_lat: Vec<i32>,
    names: Strings,
    restrictions: Restrictions,
    grid: Grid,
    /// Derived at load: the restrictions as an automaton over arcs.
    turns: TurnTable,
    /// Derived at load: the bearing each edge leaves its start with, and
    /// its end with going back, in 256ths of a turn.
    bearings: Vec<[u8; 2]>,
    /// Derived on first use: travel time in ms per edge and direction.
    weights: [OnceLock<Vec<u32>>; 3],
    max_speed: [u8; 3],
}

impl std::fmt::Debug for RouteGraph {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("RouteGraph")
            .field("vertices", &self.vertex_count())
            .field("edges", &self.edge_count())
            .field("restrictions", &self.restrictions.len())
            .finish()
    }
}

impl RouteGraph {
    pub fn vertex_count(&self) -> usize {
        self.vlon.len()
    }

    pub fn edge_count(&self) -> usize {
        self.length.len()
    }

    pub fn restriction_count(&self) -> usize {
        self.restrictions.len()
    }

    /// The vertex arc `arc` (`edge << 1 | reversed`) leads to.
    #[inline]
    pub(crate) fn head(&self, arc: u32) -> u32 {
        let e = (arc >> 1) as usize;
        if arc & 1 == 0 {
            self.edge_to[e]
        } else {
            self.edge_from[e]
        }
    }

    /// Whether traffic lights stand at `v`.
    pub fn has_signal(&self, v: u32) -> bool {
        self.vflags[v as usize] & turns::SIGNAL_VERTEX != 0
    }

    pub fn vertex(&self, v: u32) -> LonLat {
        LonLat::from_e7(self.vlon[v as usize], self.vlat[v as usize])
    }

    /// The arcs out of `v`, whether or not a mode may use them.
    pub fn arcs(&self, v: u32) -> impl Iterator<Item = Arc> + '_ {
        let range = self.first_out[v as usize] as usize..self.first_out[v as usize + 1] as usize;
        range.map(move |i| Arc {
            head: self.arc_head[i],
            edge: self.arc_ref[i] >> 1,
            reversed: self.arc_ref[i] & 1 != 0,
        })
    }

    /// Whether a barrier at `v` stops `mode`.
    pub fn blocks(&self, v: u32, mode: Mode) -> bool {
        self.vflags[v as usize] & mode.bit() != 0
    }

    pub fn edge(&self, e: u32) -> EdgeInfo<'_> {
        let i = e as usize;
        let flags = self.flags[i];
        let name = |id: u32| {
            (id != NONE)
                .then(|| self.names.get(id))
                .filter(|s| !s.is_empty())
        };
        EdgeInfo {
            from: self.edge_from[i],
            to: self.edge_to[i],
            length: f64::from(self.length[i]) / 10.0,
            class: RoadClass::from_u8(self.class[i]),
            name: name(self.name[i]),
            reference: name(self.reference[i]),
            roundabout: flags & profile::flags::ROUNDABOUT != 0,
            link: flags & profile::flags::LINK != 0,
            tunnel: flags & profile::flags::TUNNEL != 0,
            bridge: flags & profile::flags::BRIDGE != 0,
            toll: flags & profile::flags::TOLL != 0,
        }
    }

    /// The speed `mode` travels `e` at, in km/h, along it or against it;
    /// 0 where it may not.
    pub fn speed(&self, mode: Mode, e: u32, reversed: bool) -> u8 {
        self.speeds[e as usize][mode.index() * 2 + usize::from(reversed)]
    }

    /// The time `mode` takes over all of `e`, in ms, or `None` where it
    /// may not travel it that way.
    #[inline]
    pub fn weight(&self, mode: Mode, e: u32, reversed: bool) -> Option<u32> {
        let w = self.weights(mode)[(e as usize) << 1 | usize::from(reversed)];
        (w != u32::MAX).then_some(w)
    }

    /// Travel times per edge and direction, indexed `edge << 1 | reversed`;
    /// `u32::MAX` where `mode` may not go.
    pub(crate) fn weights(&self, mode: Mode) -> &[u32] {
        self.weights[mode.index()].get_or_init(|| {
            let mut w = Vec::with_capacity(self.length.len() * 2);
            let signal = u64::from(turns::signal_delay(mode));
            for ((len, speeds), flags) in self.length.iter().zip(&self.speeds).zip(&self.flags) {
                for (dir, light) in [turns::SIGNAL_FORWARD, turns::SIGNAL_BACKWARD]
                    .into_iter()
                    .enumerate()
                {
                    let kmh = speeds[mode.index() * 2 + dir];
                    w.push(if kmh == 0 {
                        u32::MAX
                    } else {
                        // dm / (km/h) → ms: 0.1 m × 3600 / km/h × 1000 / 1000.
                        let run = (u64::from(*len) * 360 + u64::from(kmh) / 2) / u64::from(kmh);
                        let wait = if flags & light != 0 { signal } else { 0 };
                        (run + wait).min(u64::from(u32::MAX - 1)) as u32
                    });
                }
            }
            w
        })
    }

    /// The fastest any edge lets `mode` go, km/h.
    pub fn max_speed(&self, mode: Mode) -> u8 {
        self.max_speed[mode.index()]
    }

    /// The shape of `e`, from its start to its end, or the other way.
    pub fn edge_points(&self, e: u32, reversed: bool) -> Vec<LonLat> {
        let i = e as usize;
        let mut points =
            Vec::with_capacity((self.shape_start[i + 1] - self.shape_start[i]) as usize + 2);
        self.push_edge_points(e, reversed, &mut points);
        points
    }

    pub(crate) fn push_edge_points(&self, e: u32, reversed: bool, out: &mut Vec<LonLat>) {
        let i = e as usize;
        let inner = self.shape_start[i] as usize..self.shape_start[i + 1] as usize;
        let ends = [self.edge_from[i], self.edge_to[i]];
        let inner_points = inner.map(|k| LonLat::from_e7(self.shape_lon[k], self.shape_lat[k]));
        if reversed {
            out.push(self.vertex(ends[1]));
            let rev: Vec<LonLat> = inner_points.collect();
            out.extend(rev.into_iter().rev());
            out.push(self.vertex(ends[0]));
        } else {
            out.push(self.vertex(ends[0]));
            out.extend(inner_points);
            out.push(self.vertex(ends[1]));
        }
    }

    /// The turn, in degrees (positive right), from arriving by arc `inc`
    /// to leaving by arc `out`, both `edge << 1 | reversed`.
    #[inline]
    pub(crate) fn turn_degrees(&self, inc: u32, out: u32) -> f64 {
        let back = inc ^ 1;
        let arrive = self.bearings[(back >> 1) as usize][(back & 1) as usize].wrapping_add(128);
        let leave = self.bearings[(out >> 1) as usize][(out & 1) as usize];
        f64::from(leave.wrapping_sub(arrive) as i8) * (360.0 / 256.0)
    }

    /// Whether `mode` may turn from arc `from` onto arc `to` at the vertex
    /// between them, by the restrictions at that vertex alone.
    pub(crate) fn turn_allowed(&self, from: u32, to: u32, mode: Mode) -> bool {
        self.turns.allows(self.turns.arc_node(from), to, mode)
    }

    /// Whether more than two of the ways meeting at `v` are open to
    /// `mode`, one way or the other: a junction, where turns cost time.
    #[inline]
    pub(crate) fn is_junction(&self, v: u32, weights: &[u32]) -> bool {
        let lo = self.first_out[v as usize] as usize;
        let hi = self.first_out[v as usize + 1] as usize;
        if hi - lo <= 2 {
            return false;
        }
        let mut open = 0;
        for &r in &self.arc_ref[lo..hi] {
            if weights[r as usize] != u32::MAX || weights[(r ^ 1) as usize] != u32::MAX {
                open += 1;
                if open > 2 {
                    return true;
                }
            }
        }
        false
    }

    /// The time, in ms, `mode` spends passing the vertex between arcs
    /// `from` and `to`, beyond the edges' own: traffic lights, a turn at a
    /// junction, or turning back at a dead end.
    pub(crate) fn transition_cost(&self, mode: Mode, from: u32, to: u32) -> u32 {
        let v = self.head(from);
        let mut cost = if self.has_signal(v) {
            turns::signal_delay(mode)
        } else {
            0
        };
        if to == from ^ 1 {
            cost += turns::u_turn_cost(mode);
        } else if self.is_junction(v, self.weights(mode)) {
            cost += self.angle_cost(mode, from, to);
        }
        cost
    }

    /// What turning from arc `from` onto arc `to` at a junction costs, in
    /// ms, by its angle; going on round a roundabout is free.
    #[inline]
    pub(crate) fn angle_cost(&self, mode: Mode, from: u32, to: u32) -> u32 {
        let (f, t) = (
            self.flags[(from >> 1) as usize],
            self.flags[(to >> 1) as usize],
        );
        if f & t & profile::flags::ROUNDABOUT != 0 {
            return 0;
        }
        turns::turn_cost(mode, self.turn_degrees(from, to), f & turns::LEFT_HAND != 0)
    }

    /// The edge nearest `pos` that `mode` may travel, within `max_distance`
    /// metres.
    pub fn snap(&self, pos: LonLat, mode: Mode, max_distance: f64) -> Option<Snap> {
        self.snap_inner(pos, None, mode, max_distance)
    }

    /// As [`snap`](Self::snap), preferring edges running along `heading`
    /// (degrees from north) over nearer ones across it, as for a vehicle
    /// already moving.
    pub fn snap_heading(
        &self,
        pos: LonLat,
        heading: f64,
        mode: Mode,
        max_distance: f64,
    ) -> Option<Snap> {
        self.snap_inner(pos, Some(heading), mode, max_distance)
    }

    fn snap_inner(
        &self,
        pos: LonLat,
        heading: Option<f64>,
        mode: Mode,
        max_distance: f64,
    ) -> Option<Snap> {
        if self.grid.cell == 0 || self.length.is_empty() {
            return None;
        }
        let frame = Frame::new(pos);
        let (lon, lat) = pos.to_e7();
        let (cx, cy) = self.grid.cell_of(lon, lat);
        let cell_degrees = f64::from(self.grid.cell) * 1e-7;
        let cell_metres =
            cell_degrees * geo::METRES_PER_DEGREE * pos.lat.to_radians().cos().max(0.05);
        let island = profile::flags::OFF_MAIN_CAR << mode.index();
        let rings = (max_distance / cell_metres).ceil() as i32 + 1;
        // (score, edge, segment, t, distance)
        let mut best: Option<(f64, u32, usize, f64, f64, Option<bool>)> = None;
        let mut seen = std::collections::HashSet::new();
        let mut points = Vec::new();
        for r in 0..=rings {
            if let Some(b) = &best
                && b.0 <= (f64::from(r) - 1.0).max(0.0) * cell_metres
            {
                break;
            }
            for dx in -r..=r {
                for dy in -r..=r {
                    if dx.abs() != r && dy.abs() != r {
                        continue;
                    }
                    for &e in self.grid.edges_in(cx + dx, cy + dy) {
                        if !seen.insert(e) {
                            continue;
                        }
                        let i = e as usize;
                        let fwd = self.speeds[i][mode.index() * 2] > 0;
                        let bwd = self.speeds[i][mode.index() * 2 + 1] > 0;
                        if !(fwd || bwd) || self.flags[i] & island != 0 {
                            continue;
                        }
                        points.clear();
                        self.push_edge_points(e, false, &mut points);
                        let p = (0.0, 0.0);
                        let mut prev = frame.project(points[0]);
                        for (s, q) in points[1..].iter().enumerate() {
                            let next = frame.project(*q);
                            let hit = geo::project_on_segment(p, prev, next);
                            let mut score = hit.distance;
                            let mut direction = None;
                            if let Some(h) = heading {
                                let along = (next.0 - prev.0).atan2(next.1 - prev.1).to_degrees();
                                let off_fwd = if fwd {
                                    geo::turn_angle(h, along).abs()
                                } else {
                                    360.0
                                };
                                let off_bwd = if bwd {
                                    geo::turn_angle(h, along + 180.0).abs()
                                } else {
                                    360.0
                                };
                                let off = off_fwd.min(off_bwd);
                                // Up to 40 m for a road running across.
                                score += off.min(180.0) / 180.0 * 40.0;
                                direction = Some(off_bwd < off_fwd);
                            }
                            if hit.distance <= max_distance
                                && best.as_ref().is_none_or(|b| score < b.0)
                            {
                                best = Some((score, e, s, hit.t, hit.distance, direction));
                            }
                            prev = next;
                        }
                    }
                }
            }
        }
        let (_, e, segment, t, distance, direction) = best?;
        let points = self.edge_points(e, false);
        let mut offset: f64 = points[..=segment]
            .windows(2)
            .map(|w| w[0].distance(w[1]))
            .sum();
        offset += points[segment].distance(points[segment + 1]) * t;
        let position = points[segment].lerp(points[segment + 1], t);
        Some(Snap {
            edge: e,
            offset,
            position,
            distance,
            query: pos,
            direction,
        })
    }

    /// The graph a route search for `mode` walks, spelled out: per search
    /// state (an arc, `edge << 1 | reversed`, then the states inside
    /// restrictions through ways), its successors with what moving on
    /// costs, the next arc's time and the turn's together. For measuring
    /// other route searches over the same costs.
    #[doc(hidden)]
    pub fn turn_graph(&self, mode: Mode) -> (Vec<u32>, Vec<(u32, u32)>) {
        let arcs = self.edge_count() as u32 * 2;
        let states = arcs + self.turns.extra_states() as u32;
        let weights = self.weights(mode);
        let mut first = Vec::with_capacity(states as usize + 1);
        let mut out = Vec::new();
        for s in 0..states {
            first.push(out.len() as u32);
            let (node, arrived) = if s < arcs {
                (self.turns.arc_node(s), s)
            } else {
                self.turns.extra_node(s - arcs)
            };
            if weights[arrived as usize] == u32::MAX {
                continue;
            }
            let v = self.head(arrived);
            if self.blocks(v, mode) {
                continue;
            }
            let lo = self.first_out[v as usize] as usize;
            let hi = self.first_out[v as usize + 1] as usize;
            let back = arrived ^ 1;
            let (mut open, mut onward) = (0, false);
            for &r in &self.arc_ref[lo..hi] {
                let w = weights[r as usize] != u32::MAX;
                if w || weights[(r ^ 1) as usize] != u32::MAX {
                    open += 1;
                }
                onward |= w && r != back;
            }
            let signal = if self.has_signal(v) {
                turns::signal_delay(mode)
            } else {
                0
            };
            for &r in &self.arc_ref[lo..hi] {
                let w = weights[r as usize];
                if w == u32::MAX || (r == back && onward) || !self.turns.allows(node, r, mode) {
                    continue;
                }
                let turn = if r == back {
                    turns::u_turn_cost(mode)
                } else if open > 2 {
                    self.angle_cost(mode, arrived, r)
                } else {
                    0
                };
                let next = self.turns.next(node, r).map_or(r, |k| arcs + k);
                out.push((next, signal + turn + w));
            }
        }
        first.push(out.len() as u32);
        (first, out)
    }

    /// A router: search state for routes on this graph, kept between
    /// queries.
    pub fn router(&self) -> Router<'_> {
        Router::new(self)
    }

    /// The fastest route for `mode` between two positions, each snapped to
    /// the nearest usable edge within 1 km.
    pub fn route(&self, from: LonLat, to: LonLat, mode: Mode) -> Option<Route> {
        self.router().route(from, to, mode)
    }

    /// The memory the graph takes, in bytes.
    pub fn heap_bytes(&self) -> usize {
        let v = self.vlon.len() * 9 + self.first_out.len() * 4;
        let a = self.arc_head.len() * 8;
        let e = self.length.len() * (4 * 6 + 6 + 1 + 2);
        let s = self.shape_lon.len() * 8;
        let g = self.grid.keys.len() * 12 + self.grid.edges.len() * 4;
        let w: usize = self
            .weights
            .iter()
            .filter_map(|w| w.get())
            .map(|w| w.len() * 4)
            .sum();
        v + a
            + e
            + s
            + g
            + w
            + self.names.heap_bytes()
            + self.restrictions.arcs.len() * 4
            + self.restrictions.kinds.len() * 5
            + self.turns.heap_bytes()
            + self.bearings.len() * 2
    }

    /// The box the graph covers.
    pub fn bbox(&self) -> geo::BBox {
        let mut b = geo::BBox::EMPTY;
        for v in 0..self.vertex_count() as u32 {
            b.extend(self.vertex(v));
        }
        b
    }

    pub fn open(path: impl AsRef<Path>) -> std::io::Result<RouteGraph> {
        let bytes = std::fs::read(path)?;
        RouteGraph::from_bytes(&bytes)
            .map_err(|e| std::io::Error::new(std::io::ErrorKind::InvalidData, e))
    }

    pub fn to_bytes(&self) -> Vec<u8> {
        let mut w = Writer::new(MAGIC, VERSION);
        w.i32s(b"VLON", &self.vlon);
        w.i32s(b"VLAT", &self.vlat);
        w.section(b"VFLG", self.vflags.clone());
        w.u32s(b"FOUT", &self.first_out);
        w.u32s(b"AHED", &self.arc_head);
        w.u32s(b"AREF", &self.arc_ref);
        w.u32s(b"EFRM", &self.edge_from);
        w.u32s(b"ETO_", &self.edge_to);
        w.u32s(b"ELEN", &self.length);
        w.section(b"ESPD", self.speeds.iter().flatten().copied().collect());
        w.section(b"ECLS", self.class.clone());
        w.u16s(b"EFLG", &self.flags);
        w.u32s(b"ENAM", &self.name);
        w.u32s(b"EREF", &self.reference);
        w.u32s(b"SSTA", &self.shape_start);
        w.i32s(b"SLON", &self.shape_lon);
        w.i32s(b"SLAT", &self.shape_lat);
        self.names.write(&mut w, b"NSTR", b"NIDX");
        w.u32s(b"RSTA", &self.restrictions.starts);
        w.u32s(b"RARC", &self.restrictions.arcs);
        w.section(b"RKND", self.restrictions.kinds.clone());
        w.i32s(b"GCEL", &[self.grid.cell]);
        let mut keys = Vec::with_capacity(self.grid.keys.len() * 8);
        for k in &self.grid.keys {
            keys.extend_from_slice(&k.to_le_bytes());
        }
        w.section(b"GKEY", keys);
        w.u32s(b"GSTA", &self.grid.starts);
        w.u32s(b"GEDG", &self.grid.edges);
        w.finish()
    }

    pub fn from_bytes(bytes: &[u8]) -> fmt::Result<RouteGraph> {
        let r = Reader::new(bytes, MAGIC, VERSION)?;
        let corrupt = FormatError::Corrupt;
        let speeds_raw = r.section(b"ESPD")?;
        if !speeds_raw.len().is_multiple_of(6) {
            return Err(corrupt("speeds"));
        }
        let restrictions = Restrictions {
            starts: r.u32s(b"RSTA")?,
            arcs: r.u32s(b"RARC")?,
            kinds: r.section(b"RKND")?.to_vec(),
        };
        let keys_raw = r.section(b"GKEY")?;
        if !keys_raw.len().is_multiple_of(8) {
            return Err(corrupt("grid"));
        }
        let graph = RouteGraph {
            vlon: r.i32s(b"VLON")?,
            vlat: r.i32s(b"VLAT")?,
            vflags: r.section(b"VFLG")?.to_vec(),
            first_out: r.u32s(b"FOUT")?,
            arc_head: r.u32s(b"AHED")?,
            arc_ref: r.u32s(b"AREF")?,
            edge_from: r.u32s(b"EFRM")?,
            edge_to: r.u32s(b"ETO_")?,
            length: r.u32s(b"ELEN")?,
            speeds: speeds_raw.as_chunks::<6>().0.to_vec(),
            class: r.section(b"ECLS")?.to_vec(),
            flags: r.u16s(b"EFLG")?,
            name: r.u32s(b"ENAM")?,
            reference: r.u32s(b"EREF")?,
            shape_start: r.u32s(b"SSTA")?,
            shape_lon: r.i32s(b"SLON")?,
            shape_lat: r.i32s(b"SLAT")?,
            names: Strings::read(&r, b"NSTR", b"NIDX")?,
            restrictions,
            grid: Grid {
                cell: *r.i32s(b"GCEL")?.first().ok_or(corrupt("grid"))?,
                keys: keys_raw
                    .as_chunks::<8>()
                    .0
                    .iter()
                    .map(|c| u64::from_le_bytes(*c))
                    .collect(),
                starts: r.u32s(b"GSTA")?,
                edges: r.u32s(b"GEDG")?,
            },
            turns: TurnTable::default(),
            bearings: Vec::new(),
            weights: Default::default(),
            max_speed: [0; 3],
        };
        graph.validate()?;
        Ok(graph.derive())
    }

    /// Checks every index the searches follow, so a damaged file fails
    /// here and not in a search.
    fn validate(&self) -> fmt::Result<()> {
        let corrupt = FormatError::Corrupt;
        let n = self.vlon.len();
        let m = self.length.len();
        if self.vlat.len() != n || self.vflags.len() != n || self.first_out.len() != n + 1 {
            return Err(corrupt("vertex arrays"));
        }
        if self.first_out[0] != 0
            || self.first_out.windows(2).any(|w| w[0] > w[1])
            || *self.first_out.last().unwrap() as usize != self.arc_head.len()
            || self.arc_ref.len() != self.arc_head.len()
        {
            return Err(corrupt("arcs"));
        }
        if self.arc_head.iter().any(|&h| h as usize >= n)
            || self.arc_ref.iter().any(|&r| (r >> 1) as usize >= m)
        {
            return Err(corrupt("arc targets"));
        }
        for col in [&self.edge_from, &self.edge_to, &self.name, &self.reference] {
            if col.len() != m {
                return Err(corrupt("edge arrays"));
            }
        }
        if self.speeds.len() != m
            || self.class.len() != m
            || self.flags.len() != m
            || self.shape_start.len() != m + 1
        {
            return Err(corrupt("edge arrays"));
        }
        if self
            .edge_from
            .iter()
            .chain(&self.edge_to)
            .any(|&v| v as usize >= n)
        {
            return Err(corrupt("edge ends"));
        }
        let names = self.names.len() as u32;
        if self
            .name
            .iter()
            .chain(&self.reference)
            .any(|&s| s != NONE && s >= names)
        {
            return Err(corrupt("edge names"));
        }
        if self.shape_start[0] != 0
            || self.shape_start.windows(2).any(|w| w[0] > w[1])
            || *self.shape_start.last().unwrap() as usize != self.shape_lon.len()
            || self.shape_lat.len() != self.shape_lon.len()
        {
            return Err(corrupt("shapes"));
        }
        let rs = &self.restrictions;
        if rs.starts.len() != rs.kinds.len() + 1
            || rs.starts.first() != Some(&0)
            || rs.starts.windows(2).any(|w| w[0] >= w[1])
            || *rs.starts.last().unwrap() as usize != rs.arcs.len()
            || rs.arcs.iter().any(|&a| (a >> 1) as usize >= m)
        {
            return Err(corrupt("restrictions"));
        }
        let g = &self.grid;
        if g.cell <= 0
            || g.starts.len() != g.keys.len() + 1
            || g.starts.first() != Some(&0)
            || g.starts.windows(2).any(|w| w[0] > w[1])
            || *g.starts.last().unwrap() as usize != g.edges.len()
            || g.keys.windows(2).any(|w| w[0] >= w[1])
            || g.edges.iter().any(|&e| e as usize >= m)
        {
            return Err(corrupt("grid"));
        }
        Ok(())
    }

    /// Fills in what is derived from the stored arrays.
    fn derive(mut self) -> RouteGraph {
        self.turns = TurnTable::new(&self.restrictions, self.length.len() * 2);
        let mut points = Vec::new();
        let mut bearings = Vec::with_capacity(self.length.len());
        for e in 0..self.length.len() as u32 {
            points.clear();
            self.push_edge_points(e, false, &mut points);
            let leave = |pts: &mut dyn Iterator<Item = LonLat>| -> u8 {
                let first = pts.next().unwrap_or_default();
                let mut last = first;
                for p in pts {
                    last = p;
                    if first.distance(p) >= 10.0 {
                        break;
                    }
                }
                (first.bearing(last) / 360.0 * 256.0).round() as u32 as u8
            };
            bearings.push([
                leave(&mut points.iter().copied()),
                leave(&mut points.iter().rev().copied()),
            ]);
        }
        self.bearings = bearings;
        for mode in Mode::ALL {
            let i = mode.index() * 2;
            self.max_speed[mode.index()] = self
                .speeds
                .iter()
                .map(|s| s[i].max(s[i + 1]))
                .max()
                .unwrap_or(0)
                .max(1);
        }
        self
    }
}

#[cfg(test)]
pub(crate) mod tests;
