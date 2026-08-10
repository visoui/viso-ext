//! The sea, from coastlines: OSM coastline ways run with the land on
//! their left. Within the extract's box they are joined into chains, cut
//! at the box, and closed along its edge with the water kept on the right;
//! closed coastlines are islands, holes in the sea around them.

use crate::geom::{P, Rect, clip_line, point_in_ring, ring_area2};

/// Joins directed ways end to start (never reversed) into chains; closed
/// ones come back with their first point repeated at the end.
pub fn join_directed(mut ways: Vec<Vec<i64>>) -> Vec<Vec<i64>> {
    use std::collections::HashMap;
    ways.retain(|w| w.len() >= 2);
    let mut by_start: HashMap<i64, Vec<usize>> = HashMap::new();
    for (i, w) in ways.iter().enumerate() {
        by_start.entry(w[0]).or_default().push(i);
    }
    let mut used = vec![false; ways.len()];
    let mut has_pred = vec![false; ways.len()];
    for w in &ways {
        if let Some(next) = by_start.get(w.last().unwrap()) {
            for &j in next {
                has_pred[j] = true;
            }
        }
    }
    let mut chains = Vec::new();
    // Chains from ways nothing leads into first, then whatever is left
    // (closed loops).
    let order: Vec<usize> = (0..ways.len())
        .filter(|&i| !has_pred[i])
        .chain(0..ways.len())
        .collect();
    for start in order {
        if used[start] {
            continue;
        }
        used[start] = true;
        let mut chain = ways[start].clone();
        loop {
            let end = *chain.last().unwrap();
            if end == chain[0] {
                break;
            }
            let next = by_start
                .get(&end)
                .and_then(|c| c.iter().copied().find(|&j| !used[j]));
            let Some(j) = next else { break };
            used[j] = true;
            chain.extend_from_slice(&ways[j][1..]);
        }
        chains.push(chain);
    }
    chains
}

/// Where `p`, on the edge of `r`, lies along it, clockwise on screen from
/// the top-left corner.
fn perimeter(p: P, r: &Rect) -> f64 {
    let (w, h) = (r.width(), r.height());
    let eps = 1e-12;
    if (p[1] - r.y0).abs() < eps {
        p[0] - r.x0
    } else if (p[0] - r.x1).abs() < eps {
        w + (p[1] - r.y0)
    } else if (p[1] - r.y1).abs() < eps {
        w + h + (r.x1 - p[0])
    } else {
        2.0 * w + h + (r.y1 - p[1])
    }
}

/// The point at `t` along the edge of `r`.
fn at_perimeter(t: f64, r: &Rect) -> P {
    let (w, h) = (r.width(), r.height());
    let t = t.rem_euclid(2.0 * (w + h));
    if t <= w {
        [r.x0 + t, r.y0]
    } else if t <= w + h {
        [r.x1, r.y0 + (t - w)]
    } else if t <= 2.0 * w + h {
        [r.x1 - (t - w - h), r.y1]
    } else {
        [r.x0, r.y1 - (t - 2.0 * w - h)]
    }
}

/// `p` moved straight onto the nearest edge of `r`.
fn to_edge(p: P, r: &Rect) -> P {
    let d = [p[0] - r.x0, r.x1 - p[0], p[1] - r.y0, r.y1 - p[1]];
    let i = (0..4).min_by(|&a, &b| d[a].total_cmp(&d[b])).unwrap();
    match i {
        0 => [r.x0, p[1]],
        1 => [r.x1, p[1]],
        2 => [p[0], r.y0],
        _ => [p[0], r.y1],
    }
}

/// Sea polygons within `r` from coastline chains (as points): rings, each
/// outer ring (clockwise on screen) followed by its holes.
pub fn sea_polygons(chains: &[Vec<P>], r: &Rect) -> Vec<Vec<Vec<P>>> {
    let mut islands: Vec<Vec<P>> = Vec::new();
    let mut lakes: Vec<Vec<P>> = Vec::new();
    let mut pieces: Vec<Vec<P>> = Vec::new();
    let on_edge = |p: P| {
        let eps = 1e-12;
        (p[0] - r.x0).abs() < eps
            || (p[0] - r.x1).abs() < eps
            || (p[1] - r.y0).abs() < eps
            || (p[1] - r.y1).abs() < eps
    };
    for chain in chains {
        if chain.len() < 2 {
            continue;
        }
        let closed = chain.first() == chain.last() && chain.len() >= 4;
        let inside = chain
            .iter()
            .all(|p| p[0] >= r.x0 && p[0] <= r.x1 && p[1] >= r.y0 && p[1] <= r.y1);
        if closed && inside {
            let ring = chain[..chain.len() - 1].to_vec();
            // Land on the left: an island turns anticlockwise on screen.
            if ring_area2(&ring) < 0.0 {
                islands.push(ring);
            } else {
                lakes.push(ring);
            }
            continue;
        }
        for mut piece in clip_line(chain, r) {
            // A chain cut short by the extract ends inside: carry it to
            // the edge.
            let (first, last) = (piece[0], *piece.last().unwrap());
            if !on_edge(first) {
                piece.insert(0, to_edge(first, r));
            }
            if !on_edge(last) {
                piece.push(to_edge(last, r));
            }
            pieces.push(piece);
        }
    }

    let mut outers: Vec<Vec<P>> = lakes;
    let total = 2.0 * (r.width() + r.height());
    if pieces.is_empty() {
        if !islands.is_empty() {
            outers.push(vec![[r.x0, r.y0], [r.x1, r.y0], [r.x1, r.y1], [r.x0, r.y1]]);
        }
    } else {
        let starts: Vec<f64> = pieces.iter().map(|p| perimeter(p[0], r)).collect();
        let mut used = vec![false; pieces.len()];
        for first in 0..pieces.len() {
            if used[first] {
                continue;
            }
            let mut ring: Vec<P> = Vec::new();
            let mut current = first;
            loop {
                used[current] = true;
                ring.extend_from_slice(&pieces[current]);
                let exit = perimeter(*pieces[current].last().unwrap(), r);
                // The next piece starting clockwise from here, which the
                // water on the right leads to.
                let next = (0..pieces.len())
                    .min_by(|&a, &b| {
                        let da = (starts[a] - exit).rem_euclid(total);
                        let db = (starts[b] - exit).rem_euclid(total);
                        da.total_cmp(&db)
                    })
                    .unwrap();
                let gap = (starts[next] - exit).rem_euclid(total);
                // Corners passed on the way, in order of travel.
                let (w, h) = (r.width(), r.height());
                let mut corners: Vec<(f64, P)> = Vec::new();
                for corner in [0.0, w, w + h, 2.0 * w + h] {
                    let along = (corner - exit).rem_euclid(total);
                    if along > 0.0 && along < gap {
                        corners.push((along, at_perimeter(corner, r)));
                    }
                }
                corners.sort_by(|a, b| a.0.total_cmp(&b.0));
                ring.extend(corners.into_iter().map(|c| c.1));
                if next == first || used[next] {
                    break;
                }
                current = next;
            }
            ring.dedup();
            if ring.len() >= 3 && ring_area2(&ring) > 0.0 {
                outers.push(ring);
            }
        }
    }

    // Islands become holes of the sea around them.
    let mut polygons: Vec<Vec<Vec<P>>> = outers.into_iter().map(|o| vec![o]).collect();
    for island in islands {
        if let Some(p) = polygons
            .iter_mut()
            .find(|p| point_in_ring(island[0], &p[0]))
        {
            p.push(island);
        }
    }
    polygons
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn a_coast_across_the_box_makes_the_sea_on_its_right() {
        // The box 0..10 square (y down). A coast running east has the
        // land on its left, to the north, and the sea to the south.
        let r = Rect {
            x0: 0.0,
            y0: 0.0,
            x1: 10.0,
            y1: 10.0,
        };
        let coast = vec![[-1.0, 5.0], [11.0, 5.0]];
        let sea = sea_polygons(&[coast], &r);
        assert_eq!(sea.len(), 1);
        let ring = &sea[0][0];
        assert!(ring_area2(ring) > 0.0);
        // The southern half: area 50.
        assert!((ring_area2(ring) / 2.0 - 50.0).abs() < 1e-9, "{ring:?}");
        assert!(point_in_ring([5.0, 8.0], ring));
        assert!(!point_in_ring([5.0, 2.0], ring));
        // An island in the sea, anticlockwise on screen.
        let island = vec![[4.0, 7.0], [4.0, 8.0], [6.0, 8.0], [6.0, 7.0], [4.0, 7.0]];
        assert!(ring_area2(&island[..4]) < 0.0);
        let sea = sea_polygons(&[vec![[-1.0, 5.0], [11.0, 5.0]], island], &r);
        assert_eq!(sea[0].len(), 2);
        // A coast cut short inside the box is carried to its edge.
        let sea = sea_polygons(&[vec![[0.5, 5.0], [9.5, 5.0]]], &r);
        assert!((ring_area2(&sea[0][0]) / 2.0 - 50.0).abs() < 1e-9);
    }

    #[test]
    fn ways_join_in_their_direction() {
        let chains = join_directed(vec![
            vec![3, 4],
            vec![1, 2, 3],
            vec![7, 8],
            vec![10, 11, 10],
        ]);
        assert!(chains.contains(&vec![1, 2, 3, 4]));
        assert!(chains.contains(&vec![7, 8]));
        assert!(chains.contains(&vec![10, 11, 10]));
        // Not reversed to fit.
        let chains = join_directed(vec![vec![1, 2], vec![3, 2]]);
        assert_eq!(chains.len(), 2);
    }
}
