//! Landmarks for A*: travel times to and from a few far-apart vertices,
//! which bound the time between any two vertices from below by the
//! triangle inequality, and guide a search far better than a straight
//! line where roads wind.

use std::cmp::Reverse;
use std::collections::BinaryHeap;

use super::{Mode, RouteGraph};

/// Travel times between every vertex and a set of landmarks, for one mode.
pub struct Landmarks {
    mode: Mode,
    count: usize,
    vertices: Vec<u32>,
    /// Per vertex, the whole seconds from each landmark to it, then from it
    /// to each landmark: one cache line a vertex for 16 landmarks.
    table: Vec<u16>,
}

/// A time not reached.
const UNREACHED: u16 = u16::MAX;

/// Milliseconds as whole seconds, rounded down; times past the range are
/// capped, which only ever lowers a bound.
fn seconds(ms: u32) -> u16 {
    if ms == u32::MAX {
        UNREACHED
    } else {
        (ms / 1000).min(u32::from(UNREACHED) - 1) as u16
    }
}

impl Landmarks {
    /// Picks `count` landmarks spread far apart (each the vertex farthest
    /// from those before it) and measures the times to and from them.
    pub fn compute(graph: &RouteGraph, mode: Mode, count: usize) -> Landmarks {
        let n = graph.vertex_count();
        let count = count.clamp(1, 64);
        let mut vertices = Vec::with_capacity(count);
        let mut table = vec![UNREACHED; n * count * 2];
        if n == 0 {
            return Landmarks {
                mode,
                count,
                vertices,
                table,
            };
        }
        // The nearest landmark's time to each vertex, to pick the next.
        let mut nearest = vec![u32::MAX; n];
        // Start from the main network, not some island the mode can use
        // but not leave, which would hold every landmark.
        let island = super::profile::flags::OFF_MAIN_CAR << mode.index();
        let w = graph.weights(mode);
        let start = (0..n as u32)
            .find(|&v| {
                let (lo, hi) = (
                    graph.first_out[v as usize] as usize,
                    graph.first_out[v as usize + 1] as usize,
                );
                (lo..hi).any(|a| {
                    let r = graph.arc_ref[a];
                    w[r as usize] != u32::MAX && graph.flags[(r >> 1) as usize] & island == 0
                })
            })
            .unwrap_or(0);
        let seed = dijkstra(graph, mode, start, false);
        let mut next = farthest(&seed, None);
        for i in 0..count {
            let forward = dijkstra(graph, mode, next, false);
            let backward = dijkstra(graph, mode, next, true);
            for v in 0..n {
                table[v * count * 2 + i] = seconds(forward[v]);
                table[v * count * 2 + count + i] = seconds(backward[v]);
                // Only vertices both ways reachable are candidates.
                let both = if forward[v] == u32::MAX || backward[v] == u32::MAX {
                    0
                } else {
                    forward[v].min(backward[v])
                };
                nearest[v] = if i == 0 { both } else { nearest[v].min(both) };
            }
            vertices.push(next);
            next = farthest(&nearest, Some(&vertices));
        }
        Landmarks {
            mode,
            count,
            vertices,
            table,
        }
    }

    pub fn mode(&self) -> Mode {
        self.mode
    }

    pub fn landmarks(&self) -> &[u32] {
        &self.vertices
    }

    /// A lower bound on the time from `v` to `t`, in ms.
    #[inline]
    pub fn lower_bound(&self, v: u32, t: u32) -> u32 {
        let k = self.count;
        let row = |x: u32| &self.table[x as usize * 2 * k..(x as usize + 1) * 2 * k];
        let (rv, rt) = (row(v), row(t));
        let mut best = 0u16;
        for i in 0..k {
            // From landmark i: it reaches t no sooner than v plus v to t.
            let (lv, lt) = (rv[i], rt[i]);
            if lv != UNREACHED && lt != UNREACHED {
                best = best.max(lt.saturating_sub(lv));
            }
            // To landmark i: v reaches it no sooner than through t.
            let (vl, tl) = (rv[k + i], rt[k + i]);
            if vl != UNREACHED && tl != UNREACHED {
                best = best.max(vl.saturating_sub(tl));
            }
        }
        // Whole seconds each side of the difference: a second less holds.
        u32::from(best.saturating_sub(1)) * 1000
    }

    /// The memory the tables take, in bytes.
    pub fn heap_bytes(&self) -> usize {
        self.table.len() * 2
    }
}

/// The vertex with the largest finite time, not among `taken`.
fn farthest(times: &[u32], taken: Option<&[u32]>) -> u32 {
    let mut best = (0u32, 0u32);
    for (v, &t) in times.iter().enumerate() {
        if t != u32::MAX && t >= best.1 && taken.is_none_or(|l| !l.contains(&(v as u32))) {
            best = (v as u32, t);
        }
    }
    best.0
}

/// Times from `source` to every vertex, or to `source` from every vertex
/// when `reverse`; turn restrictions and barriers are left out, which only
/// makes the times lower, as bounds must be.
pub(crate) fn dijkstra(graph: &RouteGraph, mode: Mode, source: u32, reverse: bool) -> Vec<u32> {
    let w = graph.weights(mode);
    let mut dist = vec![u32::MAX; graph.vertex_count()];
    let mut heap = BinaryHeap::new();
    dist[source as usize] = 0;
    heap.push(Reverse((0u32, source)));
    while let Some(Reverse((d, v))) = heap.pop() {
        if d > dist[v as usize] {
            continue;
        }
        let lo = graph.first_out[v as usize] as usize;
        let hi = graph.first_out[v as usize + 1] as usize;
        for a in lo..hi {
            let r = graph.arc_ref[a] ^ u32::from(reverse);
            let c = w[r as usize];
            if c == u32::MAX {
                continue;
            }
            let h = graph.arc_head[a] as usize;
            let nd = d.saturating_add(c);
            if nd < dist[h] {
                dist[h] = nd;
                heap.push(Reverse((nd, h as u32)));
            }
        }
    }
    dist
}
