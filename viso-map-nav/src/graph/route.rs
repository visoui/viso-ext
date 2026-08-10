//! Fastest routes: A* over the graph's arcs, from a point on one edge to a
//! point on another.
//!
//! The search runs over arcs, not vertices: a state is the arc last
//! travelled, so every turn is costed from the way it is entered and left
//! (its angle, the side traffic keeps to, traffic lights), and a turn
//! restriction is checked against the arc arrived by. Inside a restriction
//! reaching through ways, a state is a node of the restriction automaton,
//! which remembers the run followed so far. The search arrays live in a
//! [`Router`] and are reused between queries; a generation stamp clears
//! them in O(1).

use std::cmp::Reverse;
use std::collections::BinaryHeap;

use super::landmarks::Landmarks;
use super::maneuver::{self, Maneuver};
use super::{Mode, RouteGraph, Snap, turns};
use crate::geo::{Frame, LonLat};

/// The default distance positions are snapped from, in metres.
pub const SNAP_DISTANCE: f64 = 1000.0;

/// From this far off the network, a route gets a walk to or from it.
const WALK_FROM: f64 = 15.0;
/// Closer than this to a vertex, in metres, a start or goal is at it.
const AT_VERTEX: f64 = 0.05;
/// Walking pace, in m/s.
const WALK_SPEED: f64 = 5.0 / 3.6;

const NO_PARENT: u32 = u32::MAX;
/// The parent of a state reached straight from the start.
const FROM_START: u32 = u32::MAX - 1;

/// One edge of a route, as travelled.
#[derive(Clone, Copy, Debug, PartialEq)]
pub struct RouteEdge {
    pub edge: u32,
    /// Travelled against the edge's direction.
    pub reversed: bool,
    /// The first and last point of the route's shape on this edge.
    pub first_point: usize,
    pub last_point: usize,
}

/// A stretch walked off the part of the network a route keeps to: from
/// the position asked about to the route's start, or from its end to the
/// destination, as when a car route ends at the edge of a square closed
/// to cars. Along footpaths where they help, else straight.
#[derive(Clone, Debug, PartialEq)]
pub struct Walk {
    pub points: Vec<LonLat>,
    /// Metres.
    pub distance: f64,
    /// Seconds, at a walking pace.
    pub duration: f64,
}

impl Walk {
    fn straight(from: LonLat, to: LonLat) -> Walk {
        let distance = from.distance(to);
        Walk {
            points: vec![from, to],
            distance,
            duration: distance / WALK_SPEED,
        }
    }
}

/// A route: its shape with distance and time at each point, the edges it
/// takes, and the instructions along it.
#[derive(Clone, Debug, PartialEq)]
pub struct Route {
    pub mode: Mode,
    pub points: Vec<LonLat>,
    /// Metres from the start, at each point.
    pub distances: Vec<f64>,
    /// Seconds from the start, at each point.
    pub times: Vec<f64>,
    pub edges: Vec<RouteEdge>,
    pub maneuvers: Vec<Maneuver>,
    pub start: Snap,
    pub end: Snap,
    /// From the position asked about to the start, where it is more than
    /// a few metres off the network; not counted in the route's distance
    /// or duration.
    pub walk_in: Option<Walk>,
    /// From the end to the destination asked about, likewise.
    pub walk_out: Option<Walk>,
}

impl Route {
    /// Metres.
    pub fn distance(&self) -> f64 {
        self.distances.last().copied().unwrap_or(0.0)
    }

    /// Seconds.
    pub fn duration(&self) -> f64 {
        self.times.last().copied().unwrap_or(0.0)
    }

    /// The position `distance` metres along, and the shape segment it is on.
    pub fn point_at(&self, distance: f64) -> (LonLat, usize) {
        let d = distance.clamp(0.0, self.distance());
        let i = self
            .distances
            .partition_point(|&x| x <= d)
            .clamp(1, self.points.len().max(2) - 1);
        if self.points.len() < 2 {
            return (self.points.first().copied().unwrap_or_default(), 0);
        }
        let (d0, d1) = (self.distances[i - 1], self.distances[i]);
        let t = if d1 > d0 { (d - d0) / (d1 - d0) } else { 0.0 };
        (self.points[i - 1].lerp(self.points[i], t), i - 1)
    }

    /// Seconds from the start to `distance` metres along.
    pub fn time_at(&self, distance: f64) -> f64 {
        if self.points.len() < 2 {
            return 0.0;
        }
        let d = distance.clamp(0.0, self.distance());
        let i = self
            .distances
            .partition_point(|&x| x <= d)
            .clamp(1, self.points.len() - 1);
        let (d0, d1) = (self.distances[i - 1], self.distances[i]);
        let t = if d1 > d0 { (d - d0) / (d1 - d0) } else { 0.0 };
        self.times[i - 1] + (self.times[i] - self.times[i - 1]) * t
    }
}

/// How much work the last search did, for measuring.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub struct SearchStats {
    pub settled: u32,
    pub pushed: u32,
    /// States settled, then reached again sooner.
    pub reopened: u32,
}

/// Searches for routes on one graph, keeping its arrays between queries.
pub struct Router<'g> {
    graph: &'g RouteGraph,
    /// Per state: arcs, then restriction states, then the goal.
    dist: Vec<u32>,
    parent: Vec<u32>,
    /// The generation a state's distance was set in, and was settled in.
    seen: Vec<u32>,
    done: Vec<u32>,
    /// Per vertex: the lower bound to the goal, and the generation it is
    /// for, so a bound is worked out once per vertex and search.
    bound: Vec<u32>,
    bound_seen: Vec<u32>,
    /// Per vertex: the time it was left at, for modes whose turns cost
    /// nothing, where leaving a vertex once is enough.
    left: Vec<u32>,
    left_seen: Vec<u32>,
    generation: u32,
    heap: BinaryHeap<Reverse<(u32, u32)>>,
    /// The arc the goal was reached by.
    goal_arc: u32,
    /// Start arcs that begin right at their far vertex: leaving it costs
    /// no turn, as nothing was travelled to turn from.
    fresh: [u32; 2],
    landmarks: Option<&'g Landmarks>,
    /// What the last search did.
    pub stats: SearchStats,
}

/// The goal, as the search sees it.
struct Goal {
    frame: Frame,
    /// Entering the goal edge along it (at its start) and against it (at
    /// its end): the vertex, and the cost from there to the goal.
    from_start: Option<(u32, u32)>,
    from_end: Option<(u32, u32)>,
    /// The arcs entering it so, and whether the goal is right where they
    /// enter, so getting to that vertex is enough.
    along: u32,
    against: u32,
    at_start: bool,
    at_end: bool,
    /// Metres per ms at the mode's top speed, for the bound.
    speed: f64,
}

impl<'g> Router<'g> {
    pub fn new(graph: &'g RouteGraph) -> Router<'g> {
        Router {
            graph,
            dist: Vec::new(),
            parent: Vec::new(),
            seen: Vec::new(),
            done: Vec::new(),
            bound: Vec::new(),
            bound_seen: Vec::new(),
            left: Vec::new(),
            left_seen: Vec::new(),
            generation: 0,
            heap: BinaryHeap::new(),
            goal_arc: 0,
            fresh: [u32::MAX; 2],
            landmarks: None,
            stats: SearchStats::default(),
        }
    }

    /// Guides searches with landmark distances as well as straight lines;
    /// the landmarks must be for the mode searched.
    pub fn with_landmarks(mut self, landmarks: &'g Landmarks) -> Self {
        self.landmarks = Some(landmarks);
        self
    }

    /// The fastest route between two positions, each snapped to the
    /// nearest edge of the mode's main network within 1 km, with a walk to
    /// or from where either is off it.
    pub fn route(&mut self, from: LonLat, to: LonLat, mode: Mode) -> Option<Route> {
        let start = self.graph.snap(from, mode, SNAP_DISTANCE)?;
        let end = self.graph.snap(to, mode, SNAP_DISTANCE)?;
        self.route_snapped(start, end, mode)
    }

    /// The fastest route between two snapped positions. A start snapped
    /// with a heading leaves only in the direction it says.
    pub fn route_snapped(&mut self, start: Snap, end: Snap, mode: Mode) -> Option<Route> {
        self.search(&start, &end, mode)?;
        let mut route = self.assemble(start, end, mode, true);
        // The walks' searches do not count in the route's.
        let stats = self.stats;
        if start.distance > WALK_FROM {
            route.walk_in = Some(self.walk(start.query, start.position, mode));
        }
        if end.distance > WALK_FROM {
            route.walk_out = Some(self.walk(end.position, end.query, mode));
        }
        self.stats = stats;
        Some(route)
    }

    /// The travel time of the fastest route, in seconds, without building
    /// the route.
    pub fn travel_time(&mut self, start: &Snap, end: &Snap, mode: Mode) -> Option<f64> {
        self.search(start, end, mode)
            .map(|ms| f64::from(ms) / 1000.0)
    }

    /// A walk between a point on the network and one off it: along paths
    /// where they come closer than a straight line would, else straight.
    fn walk(&mut self, from: LonLat, to: LonLat, mode: Mode) -> Walk {
        let straight = Walk::straight(from, to);
        if mode == Mode::Foot {
            return straight;
        }
        let g = self.graph;
        let (Some(a), Some(b)) = (
            g.snap(from, Mode::Foot, WALK_FROM),
            g.snap(to, Mode::Foot, straight.distance),
        ) else {
            return straight;
        };
        if b.distance + WALK_FROM >= straight.distance || self.search(&a, &b, Mode::Foot).is_none()
        {
            return straight;
        }
        let path = self.assemble(a, b, Mode::Foot, false);
        let distance = a.distance + path.distance() + b.distance;
        if distance > straight.distance * 3.0 {
            return straight;
        }
        let mut points = Vec::with_capacity(path.points.len() + 2);
        points.push(from);
        points.extend_from_slice(&path.points);
        points.push(to);
        points.dedup_by(|x, y| x.distance(*y) < 0.01);
        // The ends are exactly the ones asked for.
        points[0] = from;
        if points.len() < 2 {
            points.push(to);
        }
        let last = points.len() - 1;
        points[last] = to;
        Walk {
            points,
            distance,
            duration: distance / WALK_SPEED,
        }
    }

    fn reset(&mut self) {
        let g = self.graph;
        let states = g.edge_count() * 2 + g.turns.extra_states() + 1;
        if self.dist.len() != states || self.bound.len() != g.vertex_count() {
            self.dist = vec![u32::MAX; states];
            self.parent = vec![NO_PARENT; states];
            self.seen = vec![0; states];
            self.done = vec![0; states];
            self.bound = vec![0; g.vertex_count()];
            self.bound_seen = vec![0; g.vertex_count()];
            self.left = vec![0; g.vertex_count()];
            self.left_seen = vec![0; g.vertex_count()];
            self.generation = 0;
        }
        self.generation = self.generation.wrapping_add(1);
        if self.generation == 0 {
            self.seen.fill(0);
            self.done.fill(0);
            self.bound_seen.fill(0);
            self.left_seen.fill(0);
            self.generation = 1;
        }
        self.heap.clear();
        self.stats = SearchStats::default();
    }

    /// The arc state `s` was reached by.
    fn state_arc(&self, s: u32) -> u32 {
        let arcs = self.graph.edge_count() as u32 * 2;
        if s < arcs {
            s
        } else if (s as usize) < self.dist.len() - 1 {
            self.graph.turns.extra_node(s - arcs).1
        } else {
            self.goal_arc
        }
    }

    /// Runs A* from `start` to `end`; answers the time in ms.
    fn search(&mut self, start: &Snap, end: &Snap, mode: Mode) -> Option<u32> {
        self.reset();
        let g = self.graph;
        let arcs = g.edge_count() as u32 * 2;
        let goal_state = (self.dist.len() - 1) as u32;
        let weights = g.weights(mode);
        let part = |edge: u32, reversed: bool, metres: f64| -> Option<u32> {
            // Right at a vertex, whichever way the edge may be travelled.
            if metres < AT_VERTEX {
                return Some(0);
            }
            let w = weights[(edge as usize) << 1 | usize::from(reversed)];
            if w == u32::MAX {
                return None;
            }
            let len = g.edge(edge).length;
            let fraction = if len > 0.0 {
                (metres / len).clamp(0.0, 1.0)
            } else {
                0.0
            };
            Some((f64::from(w) * fraction).round() as u32)
        };
        let end_info = g.edge(end.edge);
        let goal = Goal {
            frame: Frame::new(end.position),
            from_start: part(end.edge, false, end.offset).map(|c| (end_info.from, c)),
            from_end: part(end.edge, true, end_info.length - end.offset).map(|c| (end_info.to, c)),
            along: end.edge << 1,
            against: end.edge << 1 | 1,
            at_start: end.offset < AT_VERTEX,
            at_end: end_info.length - end.offset < AT_VERTEX,
            speed: f64::from(g.max_speed(mode)) / 3600.0,
        };
        if goal.from_start.is_none() && goal.from_end.is_none() {
            return None;
        }

        // Out of the start edge, one way or both.
        let info = g.edge(start.edge);
        let along = start.direction != Some(true);
        let against = start.direction != Some(false);
        self.fresh = [
            if info.length - start.offset < AT_VERTEX {
                start.edge << 1
            } else {
                u32::MAX
            },
            if start.offset < AT_VERTEX {
                start.edge << 1 | 1
            } else {
                u32::MAX
            },
        ];
        if along && let Some(c) = part(start.edge, false, info.length - start.offset) {
            self.reach(start.edge << 1, info.to, c, FROM_START, &goal);
        }
        if against && let Some(c) = part(start.edge, true, start.offset) {
            self.reach(start.edge << 1 | 1, info.from, c, FROM_START, &goal);
        }
        // Along the same edge, straight to the goal.
        if start.edge == end.edge {
            let forward = end.offset >= start.offset;
            let direct = if forward {
                along
                    .then(|| part(start.edge, false, end.offset - start.offset))
                    .flatten()
            } else {
                against
                    .then(|| part(start.edge, true, start.offset - end.offset))
                    .flatten()
            };
            if let Some(c) = direct
                && self.relax(goal_state, c, FROM_START, 0)
            {
                self.goal_arc = start.edge << 1 | u32::from(!forward);
            }
        }

        let signal = turns::signal_delay(mode);
        let u_turn = turns::u_turn_cost(mode);
        // Where no turn costs anything and no restriction binds, the way
        // a vertex was reached does not matter: the soonest arrival leaves
        // it, and later ones need not.
        let turn_free = turns::turns_free(mode) && !g.turns.binds(mode);
        while let Some(Reverse((_, s))) = self.heap.pop() {
            let si = s as usize;
            if self.done[si] == self.generation {
                continue;
            }
            self.done[si] = self.generation;
            let d = self.dist[si];
            if s == goal_state {
                return Some(d);
            }
            // The arc arrived by, and the restriction node held.
            let (mut node, arrived) = if s < arcs {
                (g.turns.arc_node(s), s)
            } else {
                g.turns.extra_node(s - arcs)
            };
            let v = g.head(arrived);
            // A goal right at this vertex, which even a barrier there lets
            // a search reach.
            for (entry, arc, at) in [
                (goal.from_start, goal.along, goal.at_start),
                (goal.from_end, goal.against, goal.at_end),
            ] {
                if let Some((vertex, cost)) = entry
                    && at
                    && vertex == v
                    && self.relax(goal_state, d.saturating_add(cost), s, 0)
                {
                    self.goal_arc = arc;
                }
            }
            if g.blocks(v, mode) {
                continue;
            }
            if turn_free {
                let vi = v as usize;
                if self.left_seen[vi] == self.generation && self.left[vi] <= d {
                    continue;
                }
                self.left_seen[vi] = self.generation;
                self.left[vi] = d;
            }
            self.stats.settled += 1;
            let fresh = self.parent[si] == FROM_START && self.fresh.contains(&s);
            if fresh {
                node = 0;
            }
            let lo = g.first_out[v as usize] as usize;
            let hi = g.first_out[v as usize + 1] as usize;
            let back = arrived ^ 1;
            // A junction for this mode, and whether there is a way on
            // other than back.
            let (mut open, mut onward) = (0, false);
            for &r in &g.arc_ref[lo..hi] {
                let out = weights[r as usize] != u32::MAX;
                if out || weights[(r ^ 1) as usize] != u32::MAX {
                    open += 1;
                }
                onward |= out && r != back;
            }
            let junction = open > 2 && !fresh;
            let here = if g.has_signal(v) && !fresh {
                d.saturating_add(signal)
            } else {
                d
            };
            for a in lo..hi {
                let r = g.arc_ref[a];
                let w = weights[r as usize];
                if w == u32::MAX {
                    continue;
                }
                let turn = if fresh {
                    0
                } else if r == back {
                    // Turning back only where the road ends.
                    if onward {
                        continue;
                    }
                    u_turn
                } else if junction {
                    g.angle_cost(mode, arrived, r)
                } else {
                    0
                };
                if !g.turns.allows(node, r, mode) {
                    continue;
                }
                let at = here.saturating_add(turn);
                // Onto the goal edge.
                for (entry, arc, at_vertex) in [
                    (goal.from_start, goal.along, goal.at_start),
                    (goal.from_end, goal.against, goal.at_end),
                ] {
                    if let Some((_, cost)) = entry
                        && r == arc
                        && !at_vertex
                        && self.relax(goal_state, at.saturating_add(cost), s, 0)
                    {
                        self.goal_arc = arc;
                    }
                }
                let next = match g.turns.next(node, r) {
                    Some(k) => arcs + k,
                    None => r,
                };
                self.reach(next, g.arc_head[a], at.saturating_add(w), s, &goal);
            }
        }
        None
    }

    /// Reaching state `state`, at vertex `v`, at time `d`.
    #[inline]
    fn reach(&mut self, state: u32, v: u32, d: u32, parent: u32, goal: &Goal) {
        let s = state as usize;
        if self.seen[s] == self.generation && self.dist[s] <= d {
            return;
        }
        let vi = v as usize;
        // Already left sooner, where that is all that counts.
        if self.left_seen[vi] == self.generation && self.left[vi] <= d {
            return;
        }
        if self.bound_seen[vi] != self.generation {
            self.bound_seen[vi] = self.generation;
            self.bound[vi] = self.lower_bound(v, goal);
        }
        let bound = self.bound[vi];
        self.relax(state, d, parent, bound);
    }

    /// Sets a state's time if it is better; answers whether it was.
    fn relax(&mut self, state: u32, d: u32, parent: u32, bound: u32) -> bool {
        let s = state as usize;
        if self.seen[s] == self.generation && self.dist[s] <= d {
            return false;
        }
        // Landmark bounds are whole seconds, so not quite consistent: a
        // state settled a little early is opened again when a shorter way
        // turns up, which keeps routes the shortest.
        if self.done[s] == self.generation {
            self.done[s] = 0;
            self.stats.reopened += 1;
        }
        self.seen[s] = self.generation;
        self.dist[s] = d;
        self.parent[s] = parent;
        self.stats.pushed += 1;
        self.heap.push(Reverse((d.saturating_add(bound), state)));
        true
    }

    /// A lower bound on the time from `v` to the goal, in ms.
    fn lower_bound(&self, v: u32, goal: &Goal) -> u32 {
        let g = self.graph;
        let (x, y) = goal.frame.project(g.vertex(v));
        // Slightly under the flat distance, which may overstate the great
        // circle one by a hair.
        let mut h = ((x * x + y * y).sqrt() * 0.995 / goal.speed) as u32;
        if let Some(lm) = self.landmarks {
            // Through either end of the goal's edge, and on along it.
            let alt = [goal.from_start, goal.from_end]
                .into_iter()
                .flatten()
                .map(|(at, rest)| lm.lower_bound(v, at).saturating_add(rest))
                .min()
                .unwrap_or(0);
            h = h.max(alt);
        }
        h
    }

    fn assemble(&self, start: Snap, end: Snap, mode: Mode, with_maneuvers: bool) -> Route {
        let g = self.graph;
        // Arcs from the goal back to the start.
        let mut arcs = vec![self.goal_arc];
        let mut s = self.parent[self.dist.len() - 1];
        while s != FROM_START && s != NO_PARENT {
            arcs.push(self.state_arc(s));
            s = self.parent[s as usize];
        }
        arcs.reverse();
        // The first arc is the start edge's partial run, the last the goal
        // edge's; one arc only for a route along a single edge.
        let mut points: Vec<LonLat> = Vec::new();
        let mut speeds: Vec<f64> = Vec::new();
        let mut edges: Vec<RouteEdge> = Vec::new();
        let mut shape = Vec::new();
        // Time spent at vertices and traffic lights, by the point it is
        // paid at.
        let mut waits: Vec<(usize, f64)> = Vec::new();
        let signal = f64::from(turns::signal_delay(mode)) / 1000.0;
        let count = arcs.len();
        // What of each arc is travelled, in metres along it.
        let runs: Vec<(f64, f64)> = arcs
            .iter()
            .enumerate()
            .map(|(i, &arc)| {
                let len = g.edge(arc >> 1).length;
                let travelled = |offset: f64| if arc & 1 != 0 { len - offset } else { offset };
                let from = if i == 0 { travelled(start.offset) } else { 0.0 };
                let to = if i == count - 1 {
                    travelled(end.offset)
                } else {
                    len
                };
                (from, to)
            })
            .collect();
        // A start or goal right at a vertex leaves a piece of nothing,
        // with no turn onto or off it.
        let nothing =
            |i: usize| count > 1 && (i == 0 || i == count - 1) && runs[i].1 - runs[i].0 < AT_VERTEX;
        for (i, &arc) in arcs.iter().enumerate() {
            let e = arc >> 1;
            let reversed = arc & 1 != 0;
            if i > 0 && !nothing(i - 1) && !nothing(i) {
                let cost = g.transition_cost(mode, arcs[i - 1], arc);
                waits.push((points.len().saturating_sub(1), f64::from(cost) / 1000.0));
            }
            let len = g.edge(e).length;
            let (from, to) = runs[i];
            if nothing(i) {
                continue;
            }
            shape.clear();
            g.push_edge_points(e, reversed, &mut shape);
            let piece = slice_polyline(&shape, from, to.max(from));
            let first = points.len().saturating_sub(1);
            let kmh = f64::from(g.speed(mode, e, reversed).max(1));
            for (k, p) in piece.into_iter().enumerate() {
                if k == 0 && !points.is_empty() {
                    continue;
                }
                points.push(p);
                speeds.push(kmh);
            }
            let light = if reversed {
                turns::SIGNAL_BACKWARD
            } else {
                turns::SIGNAL_FORWARD
            };
            if g.flags[e as usize] & light != 0 && len > 0.0 {
                waits.push((
                    points.len().saturating_sub(2),
                    signal * ((to - from) / len).clamp(0.0, 1.0),
                ));
            }
            edges.push(RouteEdge {
                edge: e,
                reversed,
                first_point: first,
                last_point: points.len().saturating_sub(1),
            });
        }
        if points.is_empty() {
            points.push(start.position);
            speeds.push(1.0);
        }
        if points.len() == 1 {
            points.push(points[0]);
            speeds.push(speeds[0]);
        }
        waits.sort_by_key(|w| w.0);
        let mut distances = Vec::with_capacity(points.len());
        let mut times = Vec::with_capacity(points.len());
        let (mut d, mut t) = (0.0, 0.0);
        distances.push(0.0);
        times.push(0.0);
        let mut wait = waits.into_iter().peekable();
        for i in 1..points.len() {
            while let Some(&(at, cost)) = wait.peek() {
                if at > i - 1 {
                    break;
                }
                t += cost;
                wait.next();
            }
            let step = points[i - 1].distance(points[i]);
            d += step;
            t += step / (speeds[i] / 3.6);
            distances.push(d);
            times.push(t);
        }
        // Lights at the very end still count.
        t += wait.map(|w| w.1).sum::<f64>();
        if let Some(last) = times.last_mut() {
            *last = t;
        }
        let mut route = Route {
            mode,
            points,
            distances,
            times,
            edges,
            maneuvers: Vec::new(),
            start,
            end,
            walk_in: None,
            walk_out: None,
        };
        if with_maneuvers {
            route.maneuvers = maneuver::maneuvers(g, &route);
        }
        route
    }
}

/// The part of a polyline between `from` and `to` metres along it.
pub(crate) fn slice_polyline(points: &[LonLat], from: f64, to: f64) -> Vec<LonLat> {
    let mut out = Vec::new();
    let mut walked = 0.0;
    for w in points.windows(2) {
        let len = w[0].distance(w[1]);
        let (a, b) = (walked, walked + len);
        if b >= from && a <= to {
            let t0 = if len > 0.0 {
                ((from - a) / len).clamp(0.0, 1.0)
            } else {
                0.0
            };
            let t1 = if len > 0.0 {
                ((to - a) / len).clamp(0.0, 1.0)
            } else {
                1.0
            };
            if out.is_empty() {
                out.push(w[0].lerp(w[1], t0));
            }
            out.push(w[0].lerp(w[1], t1));
        }
        walked = b;
        if walked > to {
            break;
        }
    }
    if out.is_empty()
        && let Some(&p) = points.last()
    {
        out.push(p);
    }
    out.dedup_by(|a, b| a.distance(*b) < 0.01);
    out
}
