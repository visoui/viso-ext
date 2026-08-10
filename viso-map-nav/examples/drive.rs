//! Drives a route on a real graph with a simulated position, to watch a
//! navigation session: on the route with noisy fixes, then off it at a
//! junction, rerouted, and on to the end.
//!
//! `cargo run --release --example drive -- region.graph lon,lat lon,lat`

use viso_map_nav::{Fix, LonLat, Mode, NavSession, NavState, RouteGraph};

fn lonlat(text: &str) -> LonLat {
    let (a, b) = text.split_once(',').expect("lon,lat");
    LonLat::new(a.parse().expect("lon"), b.parse().expect("lat"))
}

/// A small deterministic jitter, metres.
fn jitter(i: u64) -> (f64, f64) {
    let x = i.wrapping_mul(0x9e37_79b9_7f4a_7c15).rotate_left(17);
    let angle = (x % 360) as f64;
    let r = ((x >> 20) % 80) as f64 / 10.0;
    (angle, r)
}

fn main() {
    let args: Vec<String> = std::env::args().skip(1).collect();
    let [file, from, to] = &args[..] else {
        eprintln!("usage: drive <region.graph> <lon,lat> <lon,lat>");
        std::process::exit(2);
    };
    let graph = RouteGraph::open(file).expect("graph");
    let route = graph
        .route(lonlat(from), lonlat(to), Mode::Car)
        .expect("a route");
    println!(
        "route {:.2} km, {:.1} min, {} maneuvers",
        route.distance() / 1e3,
        route.duration() / 60.0,
        route.maneuvers.len()
    );
    let mut nav = NavSession::new(route.clone());
    let total = route.distance();
    let mut t = 0.0;
    let mut announced = 0;
    let mut counts = [0usize; 4];
    let state_index = |s: NavState| match s {
        NavState::OnRoute => 0,
        NavState::Uncertain => 1,
        NavState::OffRoute => 2,
        NavState::Arrived => 3,
    };
    // Along the first half at 12 m/s, a fix a second, a few metres off.
    let mut along = 0.0;
    while along < total / 2.0 {
        let (p, _) = route.point_at(along);
        let (bearing, r) = jitter(t as u64);
        let u = nav.update(Fix::new(p.offset(bearing, r), t));
        counts[state_index(u.state)] += 1;
        if let Some(a) = &u.announcement {
            announced += 1;
            if announced <= 6 {
                println!("  t={t:5.0}s  {}", a.text);
            }
        }
        along += 12.0;
        t += 1.0;
    }
    let u = nav.update(Fix::new(route.point_at(along).0, t));
    println!(
        "halfway: {:?}, {:.2} km and {:.1} min left, next in {:.0} m; on route {} of {} fixes, {announced} announcements",
        u.state,
        u.remaining_distance / 1e3,
        u.remaining_time / 60.0,
        u.distance_to_next,
        counts[0],
        counts.iter().sum::<usize>()
    );
    // Off the route: straight on at right angles for 40 s.
    let here = route.point_at(along).0;
    let ahead = route.point_at(along + 20.0).0;
    let away = here.bearing(ahead) + 90.0;
    let mut off_at = None;
    for k in 1..=40 {
        t += 1.0;
        let p = here.offset(away, 12.0 * f64::from(k));
        let u = nav.update(Fix::new(p, t));
        if u.state == NavState::OffRoute && off_at.is_none() {
            off_at = Some((k, u.off_distance));
        }
    }
    let (k, d) = off_at.expect("left the route");
    println!("off route after {k} s, {d:.0} m away");
    let p = here.offset(away, 12.0 * 40.0);
    let fix = Fix::new(p, t);
    let start = std::time::Instant::now();
    let rerouted = nav.reroute(&graph, &fix).map(|r| r.distance());
    println!(
        "rerouted in {:.1} ms: {}",
        start.elapsed().as_secs_f64() * 1e3,
        rerouted.map_or("no route".into(), |d| format!("{:.2} km to go", d / 1e3))
    );
    // On to the end of the new route.
    let route = nav.route().clone();
    let mut along = 0.0;
    let mut last = None;
    while along <= route.distance() + 24.0 {
        t += 1.0;
        let u = nav.update(Fix::new(route.point_at(along.min(route.distance())).0, t));
        last = Some(u.state);
        if u.state == NavState::Arrived {
            break;
        }
        along += 12.0;
    }
    println!("end: {:?}", last.expect("updates"));
}
