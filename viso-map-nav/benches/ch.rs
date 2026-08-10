//! Contraction hierarchies, measured against the crate's A* and ALT on a
//! real graph, to weigh whether the crate should build them:
//! `VISO_MAP_NAV_GRAPH=region.graph cargo bench -p viso-map-nav --bench ch`.
//!
//! The hierarchy here is the textbook one: nodes contracted in order of
//! edge difference with lazy updates, witness searches bounded in settled
//! nodes, and a bidirectional upward query, checked against a plain
//! Dijkstra over the same weights. It is built twice: over junctions,
//! which knows nothing of turns, and over the graph the crate's route
//! search walks, one node per arc and per state inside a restriction
//! through ways, with every turn's cost and restriction on the links
//! between them.

#![cfg_attr(all(target_arch = "wasm32", target_os = "unknown"), allow(unused))]

use std::cmp::Reverse;
use std::collections::BinaryHeap;
use std::hint::black_box;
use std::time::Instant;

use viso_map_nav::{Landmarks, Mode, RouteGraph};

struct Rng(u64);

impl Rng {
    fn below(&mut self, n: usize) -> usize {
        self.0 ^= self.0 << 13;
        self.0 ^= self.0 >> 7;
        self.0 ^= self.0 << 17;
        (self.0 % n as u64) as usize
    }
}

/// Adjacency with weights, per direction.
struct Adjacency {
    out: Vec<Vec<(u32, u32)>>,
    inc: Vec<Vec<(u32, u32)>>,
}

fn adjacency(g: &RouteGraph, mode: Mode) -> Adjacency {
    let n = g.vertex_count();
    let mut out = vec![Vec::new(); n];
    let mut inc = vec![Vec::new(); n];
    for v in 0..n as u32 {
        for a in g.arcs(v) {
            if a.head == v {
                continue;
            }
            if let Some(w) = g.weight(mode, a.edge, a.reversed) {
                add(&mut out[v as usize], a.head, w);
                add(&mut inc[a.head as usize], v, w);
            }
        }
    }
    Adjacency { out, inc }
}

/// The graph of arcs with turns, as the crate's search walks it.
fn turn_adjacency(g: &RouteGraph, mode: Mode) -> Adjacency {
    let (first, succ) = g.turn_graph(mode);
    let n = first.len() - 1;
    let mut out = vec![Vec::new(); n];
    let mut inc = vec![Vec::new(); n];
    for s in 0..n {
        for &(t, w) in &succ[first[s] as usize..first[s + 1] as usize] {
            if t as usize != s {
                add(&mut out[s], t, w);
                add(&mut inc[t as usize], s as u32, w);
            }
        }
    }
    Adjacency { out, inc }
}

fn add(list: &mut Vec<(u32, u32)>, to: u32, w: u32) {
    match list.iter_mut().find(|e| e.0 == to) {
        Some(e) => e.1 = e.1.min(w),
        None => list.push((to, w)),
    }
}

/// Distances with a generation stamp, so each search starts clean in
/// O(1).
struct Dist {
    d: Vec<u32>,
    stamp: Vec<u32>,
    now: u32,
}

impl Dist {
    fn new(n: usize) -> Dist {
        Dist {
            d: vec![u32::MAX; n],
            stamp: vec![0; n],
            now: 0,
        }
    }

    fn reset(&mut self) {
        self.now += 1;
    }

    fn get(&self, v: u32) -> u32 {
        if self.stamp[v as usize] == self.now {
            self.d[v as usize]
        } else {
            u32::MAX
        }
    }

    fn set(&mut self, v: u32, d: u32) {
        self.stamp[v as usize] = self.now;
        self.d[v as usize] = d;
    }
}

struct Hierarchy {
    rank: Vec<u32>,
    up: Vec<Vec<(u32, u32)>>,
    down: Vec<Vec<(u32, u32)>>,
    shortcuts: usize,
}

impl Hierarchy {
    fn heap_bytes(&self) -> usize {
        let lists: usize = self
            .up
            .iter()
            .chain(&self.down)
            .map(|l| l.len() * 8 + 24)
            .sum();
        lists + self.rank.len() * 4
    }
}

const WITNESS_SETTLED: usize = 500;

/// The shortcuts contracting `v` needs: (from, to, weight).
fn shortcuts_for(
    v: u32,
    a: &Adjacency,
    done: &[bool],
    dist: &mut Dist,
    heap: &mut BinaryHeap<Reverse<(u32, u32)>>,
    out: &mut Vec<(u32, u32, u32)>,
) {
    out.clear();
    let outs: Vec<(u32, u32)> = a.out[v as usize]
        .iter()
        .copied()
        .filter(|e| !done[e.0 as usize])
        .collect();
    if outs.is_empty() {
        return;
    }
    let max_out = outs.iter().map(|e| e.1).max().unwrap();
    for &(u, wu) in &a.inc[v as usize] {
        if done[u as usize] {
            continue;
        }
        let limit = wu.saturating_add(max_out);
        dist.reset();
        heap.clear();
        dist.set(u, 0);
        heap.push(Reverse((0, u)));
        let mut settled = 0;
        while let Some(Reverse((d, x))) = heap.pop() {
            if d > dist.get(x) {
                continue;
            }
            if d > limit || settled >= WITNESS_SETTLED {
                break;
            }
            settled += 1;
            for &(y, w) in &a.out[x as usize] {
                if y == v || done[y as usize] {
                    continue;
                }
                let nd = d.saturating_add(w);
                if nd < dist.get(y) {
                    dist.set(y, nd);
                    heap.push(Reverse((nd, y)));
                }
            }
        }
        for &(x, wx) in &outs {
            if x == u {
                continue;
            }
            let via = wu.saturating_add(wx);
            if dist.get(x) > via {
                out.push((u, x, via));
            }
        }
    }
}

fn contract(mut a: Adjacency) -> Hierarchy {
    let n = a.out.len();
    let mut done = vec![false; n];
    let mut deleted = vec![0u32; n];
    let mut dist = Dist::new(n);
    let mut heap = BinaryHeap::new();
    let mut scratch = Vec::new();
    let priority = |v: u32,
                    a: &Adjacency,
                    done: &[bool],
                    deleted: &[u32],
                    dist: &mut Dist,
                    heap: &mut BinaryHeap<Reverse<(u32, u32)>>,
                    scratch: &mut Vec<(u32, u32, u32)>|
     -> i64 {
        shortcuts_for(v, a, done, dist, heap, scratch);
        let degree = a.out[v as usize]
            .iter()
            .chain(&a.inc[v as usize])
            .filter(|e| !done[e.0 as usize])
            .count();
        scratch.len() as i64 - degree as i64 + i64::from(deleted[v as usize])
    };
    let mut queue: BinaryHeap<Reverse<(i64, u32)>> = BinaryHeap::new();
    for v in 0..n as u32 {
        let p = priority(v, &a, &done, &deleted, &mut dist, &mut heap, &mut scratch);
        queue.push(Reverse((p, v)));
    }
    let mut rank = vec![0u32; n];
    let mut next_rank = 0;
    let mut shortcuts = 0;
    let mut edges: Vec<(u32, u32, u32)> = Vec::new();
    for (v, out) in a.out.iter().enumerate().take(n) {
        for &(x, w) in out {
            edges.push((v as u32, x, w));
        }
    }
    while let Some(Reverse((p, v))) = queue.pop() {
        if done[v as usize] {
            continue;
        }
        // Lazy update: contract only if still the cheapest.
        let now = priority(v, &a, &done, &deleted, &mut dist, &mut heap, &mut scratch);
        if let Some(Reverse((next, _))) = queue.peek()
            && now > p
            && now > *next
        {
            queue.push(Reverse((now, v)));
            continue;
        }
        shortcuts_for(v, &a, &done, &mut dist, &mut heap, &mut scratch);
        for &(u, x, w) in &scratch {
            add(&mut a.out[u as usize], x, w);
            add(&mut a.inc[x as usize], u, w);
            edges.push((u, x, w));
            shortcuts += 1;
        }
        done[v as usize] = true;
        rank[v as usize] = next_rank;
        next_rank += 1;
        for &(x, _) in a.out[v as usize].iter().chain(&a.inc[v as usize]) {
            deleted[x as usize] += 1;
        }
    }
    let mut up = vec![Vec::new(); n];
    let mut down = vec![Vec::new(); n];
    for (u, x, w) in edges {
        if rank[x as usize] > rank[u as usize] {
            add(&mut up[u as usize], x, w);
        } else {
            add(&mut down[x as usize], u, w);
        }
    }
    for l in up.iter_mut().chain(down.iter_mut()) {
        l.shrink_to_fit();
    }
    Hierarchy {
        rank,
        up,
        down,
        shortcuts,
    }
}

/// The shortest time from `s` to `t` through the hierarchy, and the
/// vertices settled.
fn query(h: &Hierarchy, s: u32, t: u32, fwd: &mut Dist, bwd: &mut Dist) -> (Option<u32>, usize) {
    fwd.reset();
    bwd.reset();
    let mut qf = BinaryHeap::new();
    let mut qb = BinaryHeap::new();
    fwd.set(s, 0);
    bwd.set(t, 0);
    qf.push(Reverse((0u32, s)));
    qb.push(Reverse((0u32, t)));
    let mut best = u32::MAX;
    let mut settled = 0;
    loop {
        let kf = qf.peek().map_or(u32::MAX, |r: &Reverse<(u32, u32)>| r.0.0);
        let kb = qb.peek().map_or(u32::MAX, |r: &Reverse<(u32, u32)>| r.0.0);
        if kf.min(kb) >= best {
            break;
        }
        let (q, mine, other, lists) = if kf <= kb {
            (&mut qf, &mut *fwd, &*bwd, &h.up)
        } else {
            (&mut qb, &mut *bwd, &*fwd, &h.down)
        };
        let Reverse((d, v)) = q.pop().unwrap();
        if d > mine.get(v) {
            continue;
        }
        settled += 1;
        let o = other.get(v);
        if o != u32::MAX {
            best = best.min(d + o);
        }
        for &(x, w) in &lists[v as usize] {
            let nd = d + w;
            if nd < mine.get(x) {
                mine.set(x, nd);
                q.push(Reverse((nd, x)));
            }
        }
    }
    ((best != u32::MAX).then_some(best), settled)
}

fn dijkstra(a: &Adjacency, s: u32, t: u32, dist: &mut Dist) -> (Option<u32>, usize) {
    dist.reset();
    let mut q = BinaryHeap::new();
    dist.set(s, 0);
    q.push(Reverse((0u32, s)));
    let mut settled = 0;
    while let Some(Reverse((d, v))) = q.pop() {
        if d > dist.get(v) {
            continue;
        }
        settled += 1;
        if v == t {
            return (Some(d), settled);
        }
        for &(x, w) in &a.out[v as usize] {
            let nd = d + w;
            if nd < dist.get(x) {
                dist.set(x, nd);
                q.push(Reverse((nd, x)));
            }
        }
    }
    (None, settled)
}

/// A hierarchy over arcs with turns: its contraction, size and queries,
/// checked against Dijkstra over the same graph.
#[cfg(not(all(target_arch = "wasm32", target_os = "unknown")))]
fn edge_based(g: &RouteGraph, mode: Mode, rng: &mut Rng) {
    let a = turn_adjacency(g, mode);
    let n = a.out.len();
    let links: usize = a.out.iter().map(Vec::len).sum();
    let start = Instant::now();
    let h = contract(turn_adjacency(g, mode));
    let prep = start.elapsed();
    println!(
        "  edge-based: {n} arc states, {links} turns; contracted in {:.2} s, {} shortcuts, {:.1} MB",
        prep.as_secs_f64(),
        h.shortcuts,
        h.heap_bytes() as f64 / 1e6
    );
    let mut dist = Dist::new(n);
    let mut pairs = Vec::new();
    while pairs.len() < 300 {
        let (s, t) = (rng.below(n) as u32, rng.below(n) as u32);
        if !a.out[s as usize].is_empty() && dijkstra(&a, s, t, &mut dist).0.is_some() {
            pairs.push((s, t));
        }
    }
    let (mut fwd, mut bwd) = (Dist::new(n), Dist::new(n));
    let (mut wrong, mut settled) = (0, 0usize);
    for &(s, t) in &pairs {
        let (c, cs) = query(&h, s, t, &mut fwd, &mut bwd);
        wrong += usize::from(c != dijkstra(&a, s, t, &mut dist).0);
        settled += cs;
    }
    let start = Instant::now();
    for &(s, t) in &pairs {
        black_box(query(&h, s, t, &mut fwd, &mut bwd));
    }
    let ch = start.elapsed().as_secs_f64() * 1e3 / pairs.len() as f64;
    let start = Instant::now();
    for &(s, t) in &pairs {
        black_box(dijkstra(&a, s, t, &mut dist));
    }
    let dj = start.elapsed().as_secs_f64() * 1e3 / pairs.len() as f64;
    println!(
        "  CH (turns)  {ch:7.3} ms/query, {:7.0} settled; {wrong}/{} differ from Dijkstra ({dj:.1} ms)",
        settled as f64 / pairs.len() as f64,
        pairs.len()
    );
}

#[cfg(not(all(target_arch = "wasm32", target_os = "unknown")))]
fn main() {
    let Ok(path) = std::env::var("VISO_MAP_NAV_GRAPH") else {
        println!("set VISO_MAP_NAV_GRAPH to a .graph file");
        return;
    };
    let g = RouteGraph::open(&path).expect("read the graph");
    let n = g.vertex_count();
    println!(
        "{path}: {n} vertices, {} edges, {:.1} MB",
        g.edge_count(),
        g.heap_bytes() as f64 / 1e6
    );
    for mode in [Mode::Car, Mode::Foot] {
        let a = adjacency(&g, mode);
        let start = Instant::now();
        let h = contract(adjacency(&g, mode));
        let prep = start.elapsed();
        let up: usize = h.up.iter().map(Vec::len).sum();
        let down: usize = h.down.iter().map(Vec::len).sum();
        println!(
            "{}: contracted in {:.2} s, {} shortcuts, {up} up + {down} down arcs, {:.1} MB",
            mode.name(),
            prep.as_secs_f64(),
            h.shortcuts,
            h.heap_bytes() as f64 / 1e6
        );
        let _ = &h.rank;
        let mut rng = Rng(0x9e37_79b9_7f4a_7c15);
        let mut pairs = Vec::new();
        let mut dist = Dist::new(n);
        while pairs.len() < 300 {
            let (s, t) = (rng.below(n) as u32, rng.below(n) as u32);
            if dijkstra(&a, s, t, &mut dist).0.is_some() {
                pairs.push((s, t));
            }
        }
        let (mut fwd, mut bwd) = (Dist::new(n), Dist::new(n));
        let mut wrong = 0;
        let (mut ch_settled, mut dj_settled) = (0usize, 0usize);
        for &(s, t) in &pairs {
            let (c, cs) = query(&h, s, t, &mut fwd, &mut bwd);
            let (d, ds) = dijkstra(&a, s, t, &mut dist);
            wrong += usize::from(c != d);
            ch_settled += cs;
            dj_settled += ds;
        }
        let time = |f: &mut dyn FnMut(u32, u32)| {
            let start = Instant::now();
            for &(s, t) in &pairs {
                f(s, t);
            }
            start.elapsed().as_secs_f64() * 1e3 / pairs.len() as f64
        };
        let ch = time(&mut |s, t| {
            black_box(query(&h, s, t, &mut fwd, &mut bwd));
        });
        let dj = time(&mut |s, t| {
            black_box(dijkstra(&a, s, t, &mut dist));
        });
        let snaps: Vec<_> = pairs
            .iter()
            .filter_map(|&(s, t)| {
                Some((
                    g.snap(g.vertex(s), mode, 50.0)?,
                    g.snap(g.vertex(t), mode, 50.0)?,
                ))
            })
            .collect();
        let mut router = g.router();
        let start = Instant::now();
        let mut astar_settled = 0u64;
        for (s, t) in &snaps {
            black_box(router.travel_time(s, t, mode));
            astar_settled += u64::from(router.stats.settled);
        }
        let astar = start.elapsed().as_secs_f64() * 1e3 / snaps.len() as f64;
        let start = Instant::now();
        let lm = Landmarks::compute(&g, mode, 16);
        let lm_prep = start.elapsed();
        let mut alt = g.router().with_landmarks(&lm);
        let start = Instant::now();
        let mut alt_settled = 0u64;
        for (s, t) in &snaps {
            black_box(alt.travel_time(s, t, mode));
            alt_settled += u64::from(alt.stats.settled);
        }
        let alt_ms = start.elapsed().as_secs_f64() * 1e3 / snaps.len() as f64;
        let k = pairs.len();
        println!(
            "  CH          {ch:7.3} ms/query, {:7.0} settled; {wrong}/{k} differ from Dijkstra",
            ch_settled as f64 / k as f64
        );
        println!(
            "  Dijkstra    {dj:7.3} ms/query, {:7.0} settled",
            dj_settled as f64 / k as f64
        );
        println!(
            "  A* (turns)  {astar:7.3} ms/query, {:7.0} settled",
            astar_settled as f64 / snaps.len() as f64
        );
        println!(
            "  ALT-16      {alt_ms:7.3} ms/query, {:7.0} settled; landmarks in {:.2} s, {:.1} MB",
            alt_settled as f64 / snaps.len() as f64,
            lm_prep.as_secs_f64(),
            lm.heap_bytes() as f64 / 1e6
        );
        if mode == Mode::Car {
            edge_based(&g, mode, &mut rng);
        }
    }
}

#[cfg(all(target_arch = "wasm32", target_os = "unknown"))]
fn main() {}
