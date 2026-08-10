//! Routing on small synthetic towns, where the right answer is known.

use super::*;

pub(crate) const COLS: i64 = 8;
pub(crate) const ROWS: i64 = 6;

pub(crate) fn node_id(r: i64, c: i64) -> i64 {
    r * 100 + c + 1
}

pub(crate) fn node_pos(r: i64, c: i64) -> LonLat {
    LonLat::new(7.40 + c as f64 * 0.0013, 43.70 + r as f64 * 0.0009)
}

fn street(name: &str, extra: &[(&str, &str)]) -> WayAttrs {
    let mut tags = vec![("highway", "residential"), ("name", name)];
    tags.extend_from_slice(extra);
    classify_way(&tags).unwrap()
}

/// A grid of residential streets, rows "Row r" west to east and columns
/// "Col c" south to north, with `edit` adding ways.
pub(crate) fn town(edit: impl FnOnce(&mut GraphBuilder)) -> RouteGraph {
    town_with(&[], edit)
}

/// As [`town`], with some rows' tags given.
pub(crate) fn town_with(
    rows: &[(i64, &[(&str, &str)])],
    edit: impl FnOnce(&mut GraphBuilder),
) -> RouteGraph {
    let mut b = GraphBuilder::new().grid_cell(0.002);
    for r in 0..ROWS {
        let nodes: Vec<i64> = (0..COLS).map(|c| node_id(r, c)).collect();
        let extra = rows
            .iter()
            .find(|(row, _)| *row == r)
            .map_or(&[][..], |(_, t)| *t);
        b.add_way(1000 + r, &nodes, street(&format!("Row {r}"), extra));
    }
    for c in 0..COLS {
        let nodes: Vec<i64> = (0..ROWS).map(|r| node_id(r, c)).collect();
        b.add_way(2000 + c, &nodes, street(&format!("Col {c}"), &[]));
    }
    edit(&mut b);
    for r in 0..ROWS {
        for c in 0..COLS {
            let p = node_pos(r, c);
            b.set_node(node_id(r, c), p.lon, p.lat);
        }
    }
    b.build()
}

fn near(r: f64, c: f64) -> LonLat {
    LonLat::new(7.40 + c * 0.0013, 43.70 + r * 0.0009)
}

#[test]
fn a_grid_builds_with_junctions_as_vertices() {
    let g = town(|_| {});
    assert_eq!(g.vertex_count(), (ROWS * COLS) as usize);
    // Each row has COLS - 1 edges, each column ROWS - 1.
    assert_eq!(
        g.edge_count(),
        (ROWS * (COLS - 1) + COLS * (ROWS - 1)) as usize
    );
    let e = g.edge(0);
    assert!((e.length - 105.0).abs() < 2.0, "{}", e.length);
    assert_eq!(e.class, RoadClass::Residential);
}

#[test]
fn straight_routes_follow_the_street() {
    let g = town(|_| {});
    let route = g.route(near(2.0, 0.0), near(2.0, 7.0), Mode::Car).unwrap();
    let expected = node_pos(2, 0).distance(node_pos(2, 7));
    assert!(
        (route.distance() - expected).abs() < 2.0,
        "{} vs {expected}",
        route.distance()
    );
    // 27 km/h.
    assert!((route.duration() - expected / (27.0 / 3.6)).abs() < 2.0);
    assert!(
        route
            .edges
            .iter()
            .all(|e| g.edge(e.edge).name == Some("Row 2"))
    );
    assert_eq!(route.maneuvers.len(), 2);
    assert_eq!(route.maneuvers[0].kind, ManeuverKind::Depart);
    assert_eq!(route.maneuvers[0].instruction(), "Head east on Row 2");
    assert_eq!(route.maneuvers[1].kind, ManeuverKind::Arrive);
}

#[test]
fn snapping_finds_the_nearest_street_and_its_offset() {
    let g = town(|_| {});
    // 30 m north of Row 1, a third of the way between columns 2 and 3.
    let p = LonLat::new(7.40 + 2.33 * 0.0013, 43.70 + 0.0009 + 0.00027);
    let snap = g.snap(p, Mode::Car, 200.0).unwrap();
    assert_eq!(g.edge(snap.edge).name, Some("Row 1"));
    assert!((snap.distance - 30.0).abs() < 1.0, "{}", snap.distance);
    assert!((snap.offset - 0.33 * 105.0).abs() < 2.0, "{}", snap.offset);
    assert!(g.snap(LonLat::new(8.0, 44.0), Mode::Car, 500.0).is_none());
}

#[test]
fn turns_are_named() {
    let g = town(|_| {});
    // East along Row 1, then north up Col 5.
    let route = g.route(near(1.0, 0.5), near(4.0, 5.0), Mode::Car).unwrap();
    let kinds: Vec<_> = route.maneuvers.iter().map(|m| m.kind).collect();
    assert_eq!(
        kinds,
        vec![
            ManeuverKind::Depart,
            ManeuverKind::Left,
            ManeuverKind::Arrive
        ],
        "{:?}",
        route.maneuvers
    );
    let turn = &route.maneuvers[1];
    assert_eq!(turn.name.as_deref(), Some("Col 5"));
    assert_eq!(turn.instruction(), "Turn left onto Col 5");
    assert!(
        (turn.distance - 3.0 * 100.0).abs() < 5.0,
        "{}",
        turn.distance
    );
    assert!(turn.position.distance(node_pos(1, 5)) < 1.0);
}

#[test]
fn oneways_force_a_detour_for_cars_only() {
    // Row 2 one way westbound.
    let g = town_with(&[(2, &[("oneway", "-1")])], |_| {});
    let (from, to) = (near(2.0, 1.0), near(2.0, 6.0));
    let car = g.route(from, to, Mode::Car).unwrap();
    let foot = g.route(from, to, Mode::Foot).unwrap();
    let direct = node_pos(2, 1).distance(node_pos(2, 6));
    assert!((foot.distance() - direct).abs() < 2.0);
    assert!(car.distance() > direct + 150.0, "{}", car.distance());
    // Westbound is fine.
    let back = g.route(to, from, Mode::Car).unwrap();
    assert!((back.distance() - direct).abs() < 2.0);
}

#[test]
fn turn_restrictions_are_obeyed() {
    // No left turn from Row 1 (eastbound) onto Col 4 at their junction.
    let g = town(|b| {
        b.add_restriction(OsmRestriction {
            from_way: 1001,
            via: Via::Node(node_id(1, 4)),
            to_way: 2004,
            only: false,
            modes: 1,
        });
    });
    assert!(g.restriction_count() >= 1);
    let (from, to) = (near(1.0, 0.5), near(2.5, 4.0));
    let car = g.route(from, to, Mode::Car).unwrap();
    let bike = g.route(from, to, Mode::Bike).unwrap();
    let banned = |route: &Route| {
        route.edges.windows(2).any(|w| {
            g.edge(w[0].edge).name == Some("Row 1")
                && g.edge(w[1].edge).name == Some("Col 4")
                && route.points[w[0].last_point].distance(node_pos(1, 4)) < 1.0
        })
    };
    assert!(!banned(&car), "{:?}", car.maneuvers);
    assert!(banned(&bike));
    // The detour costs a turn more than the route without the ban.
    let free = town(|_| {}).route(from, to, Mode::Car).unwrap();
    assert!(
        car.duration() > free.duration() + 1.0,
        "{} {}",
        car.duration(),
        free.duration()
    );

    // Only straight on from Row 1 eastbound at column 2.
    let g = town(|b| {
        b.add_restriction(OsmRestriction {
            from_way: 1001,
            via: Via::Node(node_id(1, 2)),
            to_way: 1001,
            only: true,
            modes: 1,
        });
    });
    let route = g.route(near(1.0, 0.5), near(3.0, 2.0), Mode::Car).unwrap();
    let turned_at_2 = route.edges.windows(2).any(|w| {
        g.edge(w[0].edge).name == Some("Row 1")
            && g.edge(w[1].edge).name != Some("Row 1")
            && route.points[w[0].last_point].distance(node_pos(1, 2)) < 1.0
    });
    assert!(!turned_at_2, "{:?}", route.maneuvers);
    let free = town(|_| {})
        .route(near(1.0, 0.5), near(3.0, 2.0), Mode::Car)
        .unwrap();
    assert!((free.distance() - route.distance()).abs() < 1.0);
}

#[test]
fn barriers_and_access_split_modes() {
    // A bollard mid Col 3, at row 2; a cycleway along the middle of the
    // block between rows 0 and 1.
    let g = town(|b| {
        b.set_barrier(node_id(2, 3), barrier_modes(&[("barrier", "bollard")]));
        let cyc = classify_way(&[("highway", "cycleway")]).unwrap();
        b.add_way(3000, &[node_id(0, 0), 9001, node_id(1, 1)], cyc);
        let p = near(0.5, 0.5);
        b.set_node(9001, p.lon, p.lat);
    });
    // Through the bollard on foot, around it by car.
    let (from, to) = (near(1.0, 3.0), near(3.0, 3.0));
    let foot = g.route(from, to, Mode::Foot).unwrap();
    let car = g.route(from, to, Mode::Car).unwrap();
    assert!((foot.distance() - 200.0).abs() < 3.0, "{}", foot.distance());
    assert!(car.distance() > 400.0, "{}", car.distance());
    // The cycleway is never snapped to by car.
    let s = g.snap(near(0.5, 0.5), Mode::Car, 300.0).unwrap();
    assert_ne!(g.edge(s.edge).class, RoadClass::Cycleway);
    let s = g.snap(near(0.5, 0.5), Mode::Bike, 300.0).unwrap();
    assert_eq!(g.edge(s.edge).class, RoadClass::Cycleway);
}

#[test]
fn a_route_along_one_edge_stays_on_it() {
    let g = town(|_| {});
    let route = g.route(near(3.0, 2.2), near(3.0, 2.8), Mode::Foot).unwrap();
    assert_eq!(route.edges.len(), 1);
    assert!(
        (route.distance() - 0.6 * 105.0).abs() < 2.0,
        "{}",
        route.distance()
    );
    let back = g.route(near(3.0, 2.8), near(3.0, 2.2), Mode::Foot).unwrap();
    assert!(back.edges[0].reversed);
    assert!((back.distance() - route.distance()).abs() < 0.5);
}

#[test]
fn roundabouts_count_their_exits() {
    // A roundabout of four nodes in the middle of the block between rows
    // 2–3 and columns 3–4, with spokes from the corners.
    let g = town(|b| {
        let ring = classify_way(&[
            ("highway", "tertiary"),
            ("junction", "roundabout"),
            ("name", "Place"),
        ])
        .unwrap();
        let ids = [9101, 9102, 9103, 9104];
        let (cr, cc) = (2.5, 3.5);
        let spots = [
            (cr - 0.15, cc),
            (cr, cc + 0.15),
            (cr + 0.15, cc),
            (cr, cc - 0.15),
        ];
        for (id, (r, c)) in ids.iter().zip(spots) {
            let p = near(r, c);
            b.set_node(*id, p.lon, p.lat);
        }
        // Anticlockwise: south, east, north, west.
        b.add_way(4000, &[9101, 9102, 9103, 9104, 9101], ring);
        let spoke = |name: &str| street(name, &[]);
        b.add_way(4001, &[node_id(2, 3), 9101], spoke("South spoke"));
        b.add_way(4002, &[node_id(2, 4), 9102], spoke("East spoke"));
        b.add_way(4003, &[node_id(3, 4), 9103], spoke("North spoke"));
        b.add_way(4004, &[node_id(3, 3), 9104], spoke("West spoke"));
    });
    // In by the south spoke, out by the west one: third exit.
    let mut router = g.router();
    let start = g.snap(near(2.15, 3.2), Mode::Car, 50.0).unwrap();
    assert_eq!(g.edge(start.edge).name, Some("South spoke"));
    let end = g.snap(near(2.85, 3.2), Mode::Car, 50.0).unwrap();
    assert_eq!(g.edge(end.edge).name, Some("West spoke"));
    let route = router.route_snapped(start, end, Mode::Car).unwrap();
    let ring = route
        .maneuvers
        .iter()
        .find(|m| matches!(m.kind, ManeuverKind::Roundabout { .. }))
        .unwrap_or_else(|| panic!("{:?}", route.maneuvers));
    assert_eq!(ring.kind, ManeuverKind::Roundabout { exit: 3 });
    assert_eq!(ring.name.as_deref(), Some("West spoke"));
    assert_eq!(
        ring.instruction(),
        "At the roundabout, take the 3rd exit onto West spoke"
    );
}

#[test]
fn ways_with_missing_nodes_split_into_runs() {
    let mut b = GraphBuilder::new();
    let attrs = street("Gap", &[]);
    b.add_way(1, &[1, 2, 3, 4, 5], attrs);
    for (id, c) in [(1, 0.0), (2, 1.0), (4, 3.0), (5, 4.0)] {
        let p = near(0.0, c);
        b.set_node(id, p.lon, p.lat);
    }
    let g = b.build();
    assert_eq!(g.edge_count(), 2);
    assert_eq!(g.vertex_count(), 4);
}

#[test]
fn graphs_round_trip_through_bytes() {
    let g = town(|b| {
        b.add_restriction(OsmRestriction {
            from_way: 1001,
            via: Via::Node(node_id(1, 4)),
            to_way: 2004,
            only: false,
            modes: 1,
        });
    });
    let bytes = g.to_bytes();
    let back = RouteGraph::from_bytes(&bytes).unwrap();
    assert_eq!(back.vertex_count(), g.vertex_count());
    assert_eq!(back.restriction_count(), g.restriction_count());
    let (from, to) = (near(1.0, 1.0), near(3.0, 4.0));
    let a = g.route(from, to, Mode::Car).unwrap();
    let b = back.route(from, to, Mode::Car).unwrap();
    assert_eq!(a.points, b.points);
    // Damage is caught when loading, not in a search.
    let mut bad = bytes.clone();
    let at = bad.len() / 2;
    bad.truncate(at);
    assert!(RouteGraph::from_bytes(&bad).is_err());
    assert!(RouteGraph::from_bytes(b"VMNG").is_err());
}

#[test]
fn landmarks_find_the_same_routes_with_less_search() {
    let g = town_with(&[(2, &[("oneway", "-1")])], |_| {});
    let lm = Landmarks::compute(&g, Mode::Car, 4);
    assert_eq!(lm.landmarks().len(), 4);
    let mut plain = g.router();
    let mut guided = g.router().with_landmarks(&lm);
    for (a, b) in [
        ((0.0, 0.0), (5.0, 7.0)),
        ((2.0, 1.0), (2.0, 6.0)),
        ((5.0, 7.0), (0.3, 0.0)),
    ] {
        let (from, to) = (near(a.0, a.1), near(b.0, b.1));
        let r1 = plain.route(from, to, Mode::Car).unwrap();
        let r2 = guided.route(from, to, Mode::Car).unwrap();
        assert!(
            (r1.duration() - r2.duration()).abs() < 0.01,
            "{} vs {}",
            r1.duration(),
            r2.duration()
        );
        assert!(guided.stats.settled <= plain.stats.settled);
    }
}

#[test]
fn restrictions_through_a_way_bind_only_the_whole_run() {
    // No turn onto Row 2 for cars coming off Row 1 eastbound up the block
    // of Col 4 between them.
    let g = town(|b| {
        b.add_restriction(OsmRestriction {
            from_way: 1001,
            via: Via::Ways(vec![2004]),
            to_way: 1002,
            only: false,
            modes: 1,
        });
    });
    // From either way along Row 1 into the junction, onto either way
    // along Row 2.
    assert_eq!(g.restriction_count(), 4);
    let through = |route: &Route| {
        let names: Vec<_> = route.edges.iter().map(|e| g.edge(e.edge).name).collect();
        names
            .windows(3)
            .any(|w| w == [Some("Row 1"), Some("Col 4"), Some("Row 2")])
            && route
                .points
                .iter()
                .any(|p| p.distance(node_pos(2, 4)) < 1.0)
    };
    let (from, to) = (near(1.0, 0.5), near(2.0, 4.5));
    let free = town(|_| {}).route(from, to, Mode::Car).unwrap();
    assert!(through(&free), "{:?}", free.maneuvers);
    let car = g.route(from, to, Mode::Car).unwrap();
    assert!(!through(&car), "{:?}", car.maneuvers);
    // As fast round the block the other way, one turn earlier.
    assert!(car.duration() >= free.duration() - 0.01);
    assert!(through(&g.route(from, to, Mode::Bike).unwrap()));
    // Up Col 4 from the south, the same turn onto Row 2 is allowed.
    let up = g.route(near(0.5, 4.0), to, Mode::Car).unwrap();
    assert!(
        up.edges
            .windows(2)
            .any(|w| g.edge(w[0].edge).name == Some("Col 4")
                && g.edge(w[1].edge).name == Some("Row 2")),
        "{:?}",
        up.maneuvers
    );
}

#[test]
fn left_turns_cost_more_where_traffic_keeps_right() {
    let right_hand = town(|_| {});
    let left_hand = town(|b| b.left_hand_traffic(|_| true));
    // East along Row 2, then a turn north (left) or south (right).
    let go = |g: &RouteGraph, to: LonLat| g.route(near(2.0, 1.5), to, Mode::Car).unwrap();
    let (north, south) = (near(3.5, 4.0), near(0.5, 4.0));
    let (l, r) = (go(&right_hand, north), go(&right_hand, south));
    assert!((l.distance() - r.distance()).abs() < 1.0);
    assert!(
        l.duration() > r.duration() + 1.0,
        "{} {}",
        l.duration(),
        r.duration()
    );
    let (l2, r2) = (go(&left_hand, north), go(&left_hand, south));
    assert!(r2.duration() > l2.duration() + 1.0);
    assert!((l2.duration() - r.duration()).abs() < 0.01);
    // The time a search reports is the route's.
    let mut router = right_hand.router();
    let (a, b) = (l.start, l.end);
    let t = router.travel_time(&a, &b, Mode::Car).unwrap();
    assert!((t - l.duration()).abs() < 0.05, "{t} {}", l.duration());
}

#[test]
fn traffic_lights_hold_cars_up() {
    // Lights at the junction of Row 2 and Col 3, and inside the edge of
    // Row 4 between columns 3 and 4, near column 4.
    let plain = town(|_| {});
    let lit = town(|b| {
        b.set_signal(node_id(2, 3), SignalDirection::Both);
    });
    let (from, to) = (near(2.0, 1.5), near(2.0, 5.5));
    let a = plain.route(from, to, Mode::Car).unwrap();
    let b = lit.route(from, to, Mode::Car).unwrap();
    assert!(
        (b.duration() - a.duration() - 6.0).abs() < 0.1,
        "{} {}",
        a.duration(),
        b.duration()
    );
    let walk = |g: &RouteGraph| g.route(from, to, Mode::Foot).unwrap().duration();
    assert!((walk(&plain) - walk(&lit)).abs() < 0.01);

    let mut builder = GraphBuilder::new().grid_cell(0.002);
    let attrs = street("Lit", &[]);
    builder.add_way(1, &[1, 2, 3, 4], attrs);
    for (id, c) in [(1, 0.0), (2, 0.5), (3, 0.9), (4, 1.0)] {
        let p = near(0.0, c);
        builder.set_node(id, p.lon, p.lat);
    }
    builder.set_signal(3, SignalDirection::Both);
    let g = builder.build();
    assert_eq!(g.edge_count(), 1);
    let east = g
        .route(near(0.0, 0.05), near(0.0, 0.95), Mode::Car)
        .unwrap();
    let west = g
        .route(near(0.0, 0.95), near(0.0, 0.05), Mode::Car)
        .unwrap();
    // Lights near the east end hold up travel towards it.
    assert!(
        east.duration() > west.duration() + 4.0,
        "{} {}",
        east.duration(),
        west.duration()
    );
}

#[test]
fn dead_ends_are_turned_back_at() {
    // A spur east of Row 2's end; start on it heading nowhere else.
    let g = town(|b| {
        b.add_way(5000, &[node_id(2, 7), 9500], street("Spur", &[]));
        let p = near(2.0, 7.6);
        b.set_node(9500, p.lon, p.lat);
    });
    let start = g
        .snap_heading(near(2.0, 7.3), 90.0, Mode::Car, 50.0)
        .unwrap();
    assert_eq!(start.direction, Some(false));
    let end = g.snap(near(2.0, 6.5), Mode::Car, 50.0).unwrap();
    let route = g.router().route_snapped(start, end, Mode::Car).unwrap();
    // Out to the end of the spur and back, paying for the turn.
    assert!(route.distance() > 0.6 * 105.0, "{}", route.distance());
    assert!(route.duration() > route.distance() / (27.0 / 3.6) + 15.0);
}

#[test]
fn snaps_keep_to_the_main_network_and_walk_the_rest() {
    // A service road off Row 0 behind a bollard: cars can reach its far
    // part only through the bollard, so it is not theirs to end on.
    let g = town(|b| {
        let service = classify_way(&[("highway", "service")]).unwrap();
        b.add_way(6000, &[node_id(0, 3), 9600, 9601], service);
        for (id, r) in [(9600, -0.2), (9601, -0.9)] {
            let p = near(r, 3.0);
            b.set_node(id, p.lon, p.lat);
        }
        b.set_barrier(9600, barrier_modes(&[("barrier", "bollard")]));
    });
    let target = near(-0.85, 3.0);
    // Cars get as far as the bollard.
    let car = g.snap(target, Mode::Car, 500.0).unwrap();
    assert!(car.position.distance(near(-0.2, 3.0)) < 1.0, "{car:?}");
    let foot = g.snap(target, Mode::Foot, 500.0).unwrap();
    assert_eq!(g.edge(foot.edge).class, RoadClass::Service);
    let route = g.route(near(3.0, 1.0), target, Mode::Car).unwrap();
    let walk = route.walk_out.as_ref().expect("a walk to the destination");
    // From the bollard down the service road.
    assert!((walk.distance - 65.0).abs() < 2.0, "{}", walk.distance);
    assert_eq!(*walk.points.last().unwrap(), target);
    assert!(walk.points[0].distance(route.end.position) < 0.01);
    assert!(route.walk_in.is_none());
    // Every pair of vertices routes for every mode.
    for mode in Mode::ALL {
        let mut router = g.router();
        for v in [0u32, 7, 20, 47] {
            let to = g.vertex(v);
            assert!(router.route(target, to, mode).is_some(), "{mode:?} to {v}");
        }
    }
}
