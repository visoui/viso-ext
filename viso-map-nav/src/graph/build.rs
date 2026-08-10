//! Building a routing graph from OpenStreetMap ways, nodes and turn
//! restrictions.
//!
//! The builder takes the ways first, then the coordinates of just the
//! nodes they use (it says which), as a streaming reader meets them in a
//! sorted extract: nodes are needed only once the ways are known, and only
//! some 16 bytes are kept per node.

use std::collections::{HashMap, HashSet};

use super::profile::{Mode, WayAttrs, flags};
use super::turns::{self, Restrictions, SignalDirection};
use super::{Grid, NONE, RouteGraph};
use crate::fmt::Strings;
use crate::geo::{LonLat, to_e7};

/// What a turn restriction passes through between its from and to ways.
#[derive(Clone, Debug, PartialEq, Eq)]
pub enum Via {
    /// The node where the two ways meet.
    Node(i64),
    /// One or more ways, in any order, leading from the from way's end to
    /// the to way's.
    Ways(Vec<i64>),
}

/// A turn restriction relation, by OSM ids.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct OsmRestriction {
    pub from_way: i64,
    pub via: Via,
    pub to_way: i64,
    /// `only_*` rather than `no_*`.
    pub only: bool,
    /// The modes bound, a bit per [`Mode`] (1 car, 2 bike, 4 foot).
    pub modes: u8,
}

struct Way {
    id: i64,
    nodes: std::ops::Range<usize>,
    attrs: u32,
}

/// Collects ways, nodes, barriers and restrictions, then builds a
/// [`RouteGraph`].
///
/// ```ignore
/// let mut b = GraphBuilder::new();
/// for way in ways { if let Some(a) = classify_way(&way.tags) { b.add_way(way.id, &way.nodes, a) } }
/// for node in nodes { if b.needs_node(node.id) { b.set_node(node.id, node.lon, node.lat) } }
/// let graph = b.build();
/// ```
pub struct GraphBuilder {
    ways: Vec<Way>,
    attrs: Vec<WayAttrs>,
    way_nodes: Vec<i64>,
    /// Sorted, once the first node is asked about.
    needed: Option<Vec<i64>>,
    nodes: Vec<(i64, i32, i32)>,
    /// The needed nodes' positions, in `needed` order, when set at once.
    located: Option<Vec<[i32; 2]>>,
    barriers: HashMap<i64, u8>,
    signals: HashMap<i64, SignalDirection>,
    restrictions: Vec<OsmRestriction>,
    left_hand: Option<Box<dyn Fn(LonLat) -> bool>>,
    cell_degrees: f64,
}

impl Default for GraphBuilder {
    fn default() -> Self {
        GraphBuilder::new()
    }
}

impl GraphBuilder {
    pub fn new() -> GraphBuilder {
        GraphBuilder {
            ways: Vec::new(),
            attrs: Vec::new(),
            way_nodes: Vec::new(),
            needed: None,
            nodes: Vec::new(),
            located: None,
            barriers: HashMap::new(),
            signals: HashMap::new(),
            restrictions: Vec::new(),
            left_hand: None,
            cell_degrees: 0.004,
        }
    }

    /// Sets the size of the snapping grid's cells, in degrees; 0.004
    /// (about 400 m north to south) unless set.
    pub fn grid_cell(mut self, degrees: f64) -> Self {
        self.cell_degrees = degrees.clamp(0.0001, 1.0);
        self
    }

    /// Adds a way with what [`classify_way`](super::classify_way) made of
    /// its tags.
    pub fn add_way(&mut self, id: i64, nodes: &[i64], attrs: WayAttrs) {
        if nodes.len() < 2 || !attrs.usable() {
            return;
        }
        let start = self.way_nodes.len();
        self.way_nodes.extend_from_slice(nodes);
        self.attrs.push(attrs);
        self.ways.push(Way {
            id,
            nodes: start..self.way_nodes.len(),
            attrs: (self.attrs.len() - 1) as u32,
        });
        self.needed = None;
    }

    pub fn add_restriction(&mut self, restriction: OsmRestriction) {
        self.restrictions.push(restriction);
    }

    pub fn way_count(&self) -> usize {
        self.ways.len()
    }

    /// The ids of the nodes the ways use, sorted.
    pub fn required_nodes(&mut self) -> &[i64] {
        self.needed.get_or_insert_with(|| {
            let mut ids = self.way_nodes.clone();
            ids.sort_unstable();
            ids.dedup();
            ids
        })
    }

    /// Whether node `id` is used by a way added so far.
    pub fn needs_node(&mut self, id: i64) -> bool {
        self.required_nodes().binary_search(&id).is_ok()
    }

    /// The position of node `id`.
    pub fn set_node(&mut self, id: i64, lon: f64, lat: f64) {
        self.nodes.push((id, to_e7(lon), to_e7(lat)));
    }

    /// Sets the position of every needed node at once from `locate`,
    /// asked in id order, as a reader holding all coordinates does
    /// instead of [`set_node`](Self::set_node).
    pub fn locate_nodes(&mut self, mut locate: impl FnMut(i64) -> Option<LonLat>) {
        let needed = self.required_nodes();
        let mut at = Vec::with_capacity(needed.len());
        for &id in needed {
            at.push(locate(id).map_or([i32::MIN; 2], |p| [to_e7(p.lon), to_e7(p.lat)]));
        }
        self.located = Some(at);
    }

    /// Marks node `id` as a barrier stopping `modes`, as
    /// [`barrier_modes`](super::barrier_modes) answers.
    pub fn set_barrier(&mut self, id: i64, modes: u8) {
        if modes != 0 {
            self.barriers.insert(id, modes);
        }
    }

    /// Marks node `id` as holding traffic lights, as
    /// [`traffic_signals`](super::traffic_signals) answers.
    pub fn set_signal(&mut self, id: i64, direction: SignalDirection) {
        self.signals.insert(id, direction);
    }

    /// Says where traffic keeps to the left, by position; everywhere else
    /// it keeps to the right. Turns across the oncoming lanes cost more.
    pub fn left_hand_traffic(&mut self, inside: impl Fn(LonLat) -> bool + 'static) {
        self.left_hand = Some(Box::new(inside));
    }

    pub fn build(mut self) -> RouteGraph {
        self.required_nodes();
        let needed = self.needed.take().unwrap_or_default();
        let count = needed.len();
        let pos = |id: i64| needed.binary_search(&id).ok();

        // Positions, by place in `needed`.
        self.nodes.sort_unstable_by_key(|n| n.0);
        self.nodes.dedup_by_key(|n| n.0);
        let mut lon = vec![0i32; count];
        let mut lat = vec![0i32; count];
        let mut known = vec![false; count];
        for &(id, x, y) in &self.nodes {
            if let Some(p) = pos(id) {
                lon[p] = x;
                lat[p] = y;
                known[p] = true;
            }
        }
        self.nodes = Vec::new();
        if let Some(at) = self.located.take().filter(|at| at.len() == count) {
            for (p, [x, y]) in at.into_iter().enumerate() {
                if x != i32::MIN {
                    lon[p] = x;
                    lat[p] = y;
                    known[p] = true;
                }
            }
        }

        // Junctions: nodes shared by ways or used twice by one, the ends of
        // runs of known nodes, barriers and restriction vias.
        let mut uses = vec![0u8; count];
        let mut vertex = vec![false; count];
        let mut way_pos: Vec<u32> = Vec::with_capacity(self.way_nodes.len());
        for way in &self.ways {
            let refs = &self.way_nodes[way.nodes.clone()];
            let mut prev_known = false;
            for (i, &id) in refs.iter().enumerate() {
                let p = pos(id).expect("every way node is needed");
                way_pos.push(p as u32);
                uses[p] = uses[p].saturating_add(1);
                let here = known[p];
                if here && (i == 0 || i == refs.len() - 1 || !prev_known) {
                    vertex[p] = true;
                }
                if !here && prev_known {
                    let q = way_pos[way_pos.len() - 2] as usize;
                    vertex[q] = true;
                }
                prev_known = here;
            }
        }
        for p in 0..count {
            if uses[p] >= 2 {
                vertex[p] = true;
            }
        }
        let mut vflags_by_pos: HashMap<usize, u8> = HashMap::new();
        for (&id, &modes) in &self.barriers {
            if let Some(p) = pos(id) {
                vertex[p] = true;
                *vflags_by_pos.entry(p).or_default() |= modes & 7;
            }
        }
        for r in &self.restrictions {
            if let Via::Node(id) = r.via
                && let Some(p) = pos(id)
            {
                vertex[p] = true;
            }
        }
        let signal_at: HashMap<usize, SignalDirection> = self
            .signals
            .iter()
            .filter_map(|(&id, &d)| Some((pos(id)?, d)))
            .collect();

        // Vertices in Z order, so neighbours sit near each other in memory.
        let mut order: Vec<usize> = (0..count).filter(|&p| vertex[p] && known[p]).collect();
        order.sort_unstable_by_key(|&p| morton(lon[p], lat[p]));
        let mut vid = vec![u32::MAX; count];
        for (v, &p) in order.iter().enumerate() {
            vid[p] = v as u32;
        }
        let n = order.len();
        let vlon: Vec<i32> = order.iter().map(|&p| lon[p]).collect();
        let vlat: Vec<i32> = order.iter().map(|&p| lat[p]).collect();
        let mut vflags = vec![0u8; n];
        for (&p, &f) in &vflags_by_pos {
            if vid[p] != u32::MAX {
                vflags[vid[p] as usize] |= f;
            }
        }
        for &p in signal_at.keys() {
            if vid[p] != u32::MAX {
                vflags[vid[p] as usize] |= turns::SIGNAL_VERTEX;
            }
        }
        drop(order);

        // Edges between consecutive vertices of each run.
        let mut e_from = Vec::new();
        let mut e_to = Vec::new();
        let mut e_len = Vec::new();
        let mut e_speeds = Vec::new();
        let mut e_class = Vec::new();
        let mut e_flags = Vec::new();
        let mut e_name = Vec::new();
        let mut e_ref = Vec::new();
        let mut shape_start = vec![0u32];
        let mut shape_lon = Vec::new();
        let mut shape_lat = Vec::new();
        let mut names = Strings::new();
        let mut name_ids: HashMap<String, u32> = HashMap::new();
        let mut name_id = |s: &Option<String>, names: &mut Strings| match s {
            Some(s) => *name_ids.entry(s.clone()).or_insert_with(|| names.push(s)),
            None => NONE,
        };
        let mut way_edges: HashMap<i64, Vec<u32>> = HashMap::new();
        let mut restricted_ways: HashSet<i64> = HashSet::new();
        for r in &self.restrictions {
            restricted_ways.extend([r.from_way, r.to_way]);
            if let Via::Ways(ways) = &r.via {
                restricted_ways.extend(ways.iter().copied());
            }
        }
        let mut at = 0usize;
        for way in &self.ways {
            let positions = &way_pos[at..at + way.nodes.len()];
            at += way.nodes.len();
            let attrs = &self.attrs[way.attrs as usize];
            let name = name_id(&attrs.name, &mut names);
            let reference = name_id(&attrs.reference, &mut names);
            let mut start: Option<u32> = None;
            let mut inner: Vec<(i32, i32)> = Vec::new();
            // Traffic lights inside the edge: metres along, and direction.
            let mut lights: Vec<(f64, SignalDirection)> = Vec::new();
            let mut length = 0.0f64;
            let mut last: Option<usize> = None;
            for &p in positions {
                let p = p as usize;
                if !known[p] {
                    start = None;
                    inner.clear();
                    lights.clear();
                    length = 0.0;
                    last = None;
                    continue;
                }
                if last == Some(p) {
                    continue;
                }
                if let Some(q) = last {
                    length +=
                        LonLat::from_e7(lon[q], lat[q]).distance(LonLat::from_e7(lon[p], lat[p]));
                }
                last = Some(p);
                if vid[p] == u32::MAX {
                    if start.is_some() {
                        inner.push((lon[p], lat[p]));
                        if let Some(&d) = signal_at.get(&p) {
                            lights.push((length, d));
                        }
                    }
                    continue;
                }
                let v = vid[p];
                if let Some(a) = start
                    && !(a == v && inner.is_empty())
                {
                    let e = e_len.len() as u32;
                    e_from.push(a);
                    e_to.push(v);
                    e_len.push((length * 10.0).round().min(f64::from(u32::MAX)) as u32);
                    let mut speeds = [0u8; 6];
                    for m in 0..3 {
                        speeds[m * 2] = attrs.speeds[m][0];
                        speeds[m * 2 + 1] = attrs.speeds[m][1];
                    }
                    if let Some(minutes) = attrs.ferry_minutes {
                        // The timetable, not a speed, sets a ferry's pace.
                        let kmh = (length / 1000.0 / (f64::from(minutes) / 60.0))
                            .round()
                            .clamp(1.0, 250.0) as u8;
                        for s in &mut speeds {
                            if *s > 0 {
                                *s = kmh;
                            }
                        }
                    }
                    e_speeds.push(speeds);
                    e_class.push(attrs.class.map_or(0, |c| c as u8));
                    let mut f = attrs.flags();
                    for &(at, d) in &lights {
                        f |= match d {
                            SignalDirection::Forward => turns::SIGNAL_FORWARD,
                            SignalDirection::Backward => turns::SIGNAL_BACKWARD,
                            // Lights stand before the junction they guard.
                            SignalDirection::Both if at > length * 0.6 => turns::SIGNAL_FORWARD,
                            SignalDirection::Both if at < length * 0.4 => turns::SIGNAL_BACKWARD,
                            SignalDirection::Both => turns::SIGNAL_FORWARD | turns::SIGNAL_BACKWARD,
                        };
                    }
                    e_flags.push(f);
                    e_name.push(name);
                    e_ref.push(reference);
                    for &(x, y) in &inner {
                        shape_lon.push(x);
                        shape_lat.push(y);
                    }
                    shape_start.push(shape_lon.len() as u32);
                    if restricted_ways.contains(&way.id) {
                        way_edges.entry(way.id).or_default().push(e);
                    }
                }
                start = Some(v);
                inner.clear();
                lights.clear();
                length = 0.0;
            }
        }
        drop(way_pos);
        let m = e_len.len();
        if let Some(inside) = self.left_hand.take() {
            for e in 0..m {
                let v = e_from[e] as usize;
                if inside(LonLat::from_e7(vlon[v], vlat[v])) {
                    e_flags[e] |= turns::LEFT_HAND;
                }
            }
        }

        // Restrictions, onto runs of arcs along the edges of their ways.
        let mut restrictions = Restrictions::new();
        let edges_of = |way: i64| way_edges.get(&way).map_or(&[][..], |e| e.as_slice());
        // Arcs of `way` arriving at `v`, or leaving it, by edges not in
        // `skip`.
        let arcs_at = |way: i64, v: u32, arriving: bool, skip: &[u32]| -> Vec<u32> {
            let mut out = Vec::new();
            for &e in edges_of(way) {
                if skip.contains(&e) {
                    continue;
                }
                let (a, b) = (e_from[e as usize], e_to[e as usize]);
                if (arriving && b == v) || (!arriving && a == v) {
                    out.push(e << 1);
                }
                if (arriving && a == v) || (!arriving && b == v) {
                    out.push(e << 1 | 1);
                }
            }
            out
        };
        for r in &self.restrictions {
            let (head, via_arcs, tail): (u32, Vec<u32>, u32) = match &r.via {
                Via::Node(id) => {
                    let Some(p) = pos(*id) else { continue };
                    if vid[p] == u32::MAX {
                        continue;
                    }
                    (vid[p], Vec::new(), vid[p])
                }
                Via::Ways(ways) => {
                    let via: Vec<u32> = ways.iter().flat_map(|&w| edges_of(w)).copied().collect();
                    let ends = |way: i64| -> HashSet<u32> {
                        edges_of(way)
                            .iter()
                            .flat_map(|&e| [e_from[e as usize], e_to[e as usize]])
                            .collect()
                    };
                    let Some(path) =
                        via_path(&via, &e_from, &e_to, &ends(r.from_way), &ends(r.to_way))
                    else {
                        continue;
                    };
                    (path.0, path.1, path.2)
                }
            };
            let skip: Vec<u32> = via_arcs.iter().map(|a| a >> 1).collect();
            let froms = arcs_at(r.from_way, head, true, &skip);
            let tos = arcs_at(r.to_way, tail, false, &skip);
            let mut run = Vec::with_capacity(via_arcs.len() + 2);
            for &from in &froms {
                for &to in &tos {
                    run.clear();
                    run.push(from);
                    run.extend_from_slice(&via_arcs);
                    run.push(to);
                    restrictions.push(&run, r.only, r.modes & 7);
                }
            }
        }
        restrictions.normalize();

        // Arcs, both ways along every edge.
        let mut degree = vec![0u32; n + 1];
        for e in 0..m {
            degree[e_from[e] as usize] += 1;
            degree[e_to[e] as usize] += 1;
        }
        let mut first_out = vec![0u32; n + 1];
        for v in 0..n {
            first_out[v + 1] = first_out[v] + degree[v];
        }
        let mut fill = first_out.clone();
        let mut arc_head = vec![0u32; m * 2];
        let mut arc_ref = vec![0u32; m * 2];
        for e in 0..m {
            let (a, b) = (e_from[e] as usize, e_to[e] as usize);
            let i = fill[a] as usize;
            arc_head[i] = b as u32;
            arc_ref[i] = (e as u32) << 1;
            fill[a] += 1;
            let i = fill[b] as usize;
            arc_head[i] = a as u32;
            arc_ref[i] = (e as u32) << 1 | 1;
            fill[b] += 1;
        }

        // The main network, per mode: its largest part where every vertex
        // reaches every other, through one-ways and not past barriers.
        // Routes start and end only on edges both entered from it and left
        // into it.
        for mode in Mode::ALL {
            let speed = |e: usize, back: bool| e_speeds[e][mode.index() * 2 + usize::from(back)];
            let allowed = |v: usize, arc: usize| {
                vflags[v] & mode.bit() == 0
                    && speed((arc_ref[arc] >> 1) as usize, arc_ref[arc] & 1 != 0) > 0
            };
            let (component, sizes) = strongly_connected(n, &first_out, &arc_head, allowed);
            let main = (0..sizes.len()).max_by_key(|&c| sizes[c]).unwrap_or(0) as u32;
            let in_main = |v: u32| component.get(v as usize) == Some(&main);
            let bit = flags::OFF_MAIN_CAR << mode.index();
            for e in 0..m {
                let (fwd, bwd) = (speed(e, false) > 0, speed(e, true) > 0);
                let (a, b) = (e_from[e], e_to[e]);
                let enter = (fwd && in_main(a)) || (bwd && in_main(b));
                let leave = (fwd && in_main(b)) || (bwd && in_main(a));
                if (fwd || bwd) && !(enter && leave) {
                    e_flags[e] |= bit;
                }
            }
        }

        // The snapping grid: each edge in every cell its segments' boxes
        // touch.
        let cell = (self.cell_degrees * 1e7).round() as i32;
        let mut grid = Grid {
            cell,
            ..Grid::default()
        };
        let mut pairs: Vec<(u64, u32)> = Vec::new();
        for e in 0..m {
            let mut pts = Vec::with_capacity(2 + (shape_start[e + 1] - shape_start[e]) as usize);
            pts.push((vlon[e_from[e] as usize], vlat[e_from[e] as usize]));
            for k in shape_start[e] as usize..shape_start[e + 1] as usize {
                pts.push((shape_lon[k], shape_lat[k]));
            }
            pts.push((vlon[e_to[e] as usize], vlat[e_to[e] as usize]));
            for w in pts.windows(2) {
                let (x0, y0) = grid.cell_of(w[0].0.min(w[1].0), w[0].1.min(w[1].1));
                let (x1, y1) = grid.cell_of(w[0].0.max(w[1].0), w[0].1.max(w[1].1));
                for cx in x0..=x1 {
                    for cy in y0..=y1 {
                        pairs.push((Grid::key(cx, cy), e as u32));
                    }
                }
            }
        }
        pairs.sort_unstable();
        pairs.dedup();
        grid.starts.push(0);
        for (i, &(key, e)) in pairs.iter().enumerate() {
            if i == 0 || pairs[i - 1].0 != key {
                if i > 0 {
                    grid.starts.push(grid.edges.len() as u32);
                }
                grid.keys.push(key);
            }
            grid.edges.push(e);
        }
        if !grid.keys.is_empty() {
            grid.starts.push(grid.edges.len() as u32);
        }

        RouteGraph {
            vlon,
            vlat,
            vflags,
            first_out,
            arc_head,
            arc_ref,
            edge_from: e_from,
            edge_to: e_to,
            length: e_len,
            speeds: e_speeds,
            class: e_class,
            flags: e_flags,
            name: e_name,
            reference: e_ref,
            shape_start,
            shape_lon,
            shape_lat,
            names,
            restrictions,
            grid,
            turns: Default::default(),
            bearings: Vec::new(),
            weights: Default::default(),
            max_speed: [0; 3],
        }
        .derive()
    }
}

/// Interleaves the bits of a position, for a Z-order sort.
fn morton(lon: i32, lat: i32) -> u64 {
    fn spread(v: u32) -> u64 {
        let mut x = u64::from(v);
        x = (x | (x << 16)) & 0x0000_ffff_0000_ffff;
        x = (x | (x << 8)) & 0x00ff_00ff_00ff_00ff;
        x = (x | (x << 4)) & 0x0f0f_0f0f_0f0f_0f0f;
        x = (x | (x << 2)) & 0x3333_3333_3333_3333;
        x = (x | (x << 1)) & 0x5555_5555_5555_5555;
        x
    }
    let x = (lon as u32) ^ 0x8000_0000;
    let y = (lat as u32) ^ 0x8000_0000;
    spread(x) | spread(y) << 1
}

/// The shortest run of `via` edges from a vertex the from way ends at to
/// one the to way starts at: the run's first vertex, its arcs in order,
/// and its last vertex.
fn via_path(
    via: &[u32],
    from: &[u32],
    to: &[u32],
    starts: &HashSet<u32>,
    ends: &HashSet<u32>,
) -> Option<(u32, Vec<u32>, u32)> {
    let mut best: Option<(u32, Vec<u32>, u32)> = None;
    let mut sources: Vec<u32> = via
        .iter()
        .flat_map(|&e| [from[e as usize], to[e as usize]])
        .filter(|v| starts.contains(v))
        .collect();
    sources.sort_unstable();
    sources.dedup();
    for s in sources {
        // Breadth first over the via edges, either way along them.
        let mut came: HashMap<u32, u32> = HashMap::new();
        let mut frontier = vec![s];
        let mut found = None;
        'search: while !frontier.is_empty() {
            let mut next = Vec::new();
            for &v in &frontier {
                for &e in via {
                    let (a, b) = (from[e as usize], to[e as usize]);
                    let arc = if a == v {
                        e << 1
                    } else if b == v {
                        e << 1 | 1
                    } else {
                        continue;
                    };
                    let w = if a == v { b } else { a };
                    if w == s || came.contains_key(&w) {
                        continue;
                    }
                    came.insert(w, arc);
                    if ends.contains(&w) {
                        found = Some(w);
                        break 'search;
                    }
                    next.push(w);
                }
            }
            frontier = next;
        }
        let Some(t) = found else { continue };
        let mut arcs = Vec::new();
        let mut v = t;
        while v != s {
            let arc = came[&v];
            arcs.push(arc);
            let e = (arc >> 1) as usize;
            v = if arc & 1 == 0 { from[e] } else { to[e] };
        }
        arcs.reverse();
        if best.as_ref().is_none_or(|b| arcs.len() < b.1.len()) {
            best = Some((s, arcs, t));
        }
    }
    best
}

/// The strongly connected component of every vertex, and each
/// component's size, over the arcs `allowed(tail, arc)` keeps (Tarjan's
/// algorithm, without recursion).
fn strongly_connected(
    n: usize,
    first_out: &[u32],
    heads: &[u32],
    allowed: impl Fn(usize, usize) -> bool,
) -> (Vec<u32>, Vec<u32>) {
    const UNSEEN: u32 = u32::MAX;
    let mut index = vec![UNSEEN; n];
    let mut low = vec![0u32; n];
    let mut on_stack = vec![false; n];
    let mut stack: Vec<u32> = Vec::new();
    let mut component = vec![0u32; n];
    let mut sizes: Vec<u32> = Vec::new();
    let mut next = 0u32;
    // (vertex, next arc to look at)
    let mut calls: Vec<(u32, u32)> = Vec::new();
    for root in 0..n as u32 {
        if index[root as usize] != UNSEEN {
            continue;
        }
        calls.push((root, first_out[root as usize]));
        index[root as usize] = next;
        low[root as usize] = next;
        next += 1;
        stack.push(root);
        on_stack[root as usize] = true;
        while let Some(&mut (v, ref mut arc)) = calls.last_mut() {
            let end = first_out[v as usize + 1];
            let mut descended = false;
            while *arc < end {
                let a = *arc as usize;
                *arc += 1;
                if !allowed(v as usize, a) {
                    continue;
                }
                let w = heads[a];
                if index[w as usize] == UNSEEN {
                    index[w as usize] = next;
                    low[w as usize] = next;
                    next += 1;
                    stack.push(w);
                    on_stack[w as usize] = true;
                    calls.push((w, first_out[w as usize]));
                    descended = true;
                    break;
                } else if on_stack[w as usize] {
                    low[v as usize] = low[v as usize].min(index[w as usize]);
                }
            }
            if descended {
                continue;
            }
            calls.pop();
            if let Some(&(parent, _)) = calls.last() {
                low[parent as usize] = low[parent as usize].min(low[v as usize]);
            }
            if low[v as usize] == index[v as usize] {
                let id = sizes.len() as u32;
                let mut size = 0;
                loop {
                    let w = stack
                        .pop()
                        .expect("the component's members are on the stack");
                    on_stack[w as usize] = false;
                    component[w as usize] = id;
                    size += 1;
                    if w == v {
                        break;
                    }
                }
                sizes.push(size);
            }
        }
    }
    (component, sizes)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn components_are_found() {
        // 0 ⇄ 1 → 2 ⇄ 3, and 4 alone.
        let first_out = [0, 1, 3, 4, 5, 5];
        let heads = [1, 0, 2, 3, 2];
        let (component, sizes) = strongly_connected(5, &first_out, &heads, |_, _| true);
        let size: Vec<u32> = component.iter().map(|&c| sizes[c as usize]).collect();
        assert_eq!(size, vec![2, 2, 2, 2, 1]);
        assert_ne!(component[0], component[2]);
        // No way out of vertex 1: every vertex alone.
        let (_, sizes) = strongly_connected(5, &first_out, &heads, |v, _| v != 1);
        assert_eq!(sizes.iter().max(), Some(&2));
    }

    #[test]
    fn z_order_keeps_neighbours_close() {
        assert!(morton(0, 0) < morton(1, 1));
        assert!(morton(-1, -1) < morton(0, 0));
    }
}
