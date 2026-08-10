//! Route and search queries, timed: `cargo bench -p viso-map-nav`.
//!
//! Runs on a generated town (a grid of streets with arterials and one-way
//! pairs) and a generated gazetteer, and on real files when given:
//! `VISO_MAP_NAV_GRAPH=region.graph VISO_MAP_NAV_SEARCH=region.search`, as
//! `viso-map-build` writes them.

use std::hint::black_box;
use std::time::{Duration, Instant};

use viso_map_nav::{
    GraphBuilder, Landmarks, LonLat, Mode, Place, RouteGraph, SearchBuilder, SearchIndex,
    SearchOptions, Snap, classify_way,
};

struct Rng(u64);

impl Rng {
    fn next(&mut self) -> u64 {
        self.0 ^= self.0 << 13;
        self.0 ^= self.0 >> 7;
        self.0 ^= self.0 << 17;
        self.0
    }

    fn below(&mut self, n: usize) -> usize {
        (self.next() % n as u64) as usize
    }
}

fn ms(d: Duration) -> f64 {
    d.as_secs_f64() * 1e3
}

/// A grid town of `n` × `n` junctions 100 m apart.
fn grid_town(n: i64) -> RouteGraph {
    let mut b = GraphBuilder::new();
    let id = |r: i64, c: i64| r * 100_000 + c + 1;
    let tags = |r: i64| -> Vec<(&'static str, &'static str)> {
        if r % 10 == 0 {
            vec![("highway", "primary"), ("maxspeed", "70")]
        } else if r % 10 == 5 {
            vec![("highway", "secondary"), ("oneway", "yes")]
        } else {
            vec![("highway", "residential")]
        }
    };
    for r in 0..n {
        let nodes: Vec<i64> = (0..n).map(|c| id(r, c)).collect();
        b.add_way(r + 1, &nodes, classify_way(&tags(r)).unwrap());
        let nodes: Vec<i64> = (0..n).map(|c| id(c, r)).collect();
        b.add_way(1_000_000 + r, &nodes, classify_way(&tags(r)).unwrap());
    }
    for r in 0..n {
        for c in 0..n {
            b.set_node(id(r, c), 6.0 + c as f64 * 0.0013, 49.5 + r as f64 * 0.0009);
        }
    }
    b.build()
}

fn bench_routes(name: &str, g: &RouteGraph, mode: Mode, count: usize) {
    let bbox = g.bbox();
    let mut rng = Rng(0x2545_f491_4f6c_dd1d);
    let mut pairs: Vec<(Snap, Snap)> = Vec::new();
    while pairs.len() < count {
        let mut pick = || {
            let v = rng.below(g.vertex_count()) as u32;
            g.snap(g.vertex(v), mode, 200.0)
        };
        if let (Some(a), Some(b)) = (pick(), pick()) {
            pairs.push((a, b));
        }
    }
    let _ = bbox;
    println!(
        "{name}: {} vertices, {} edges, {:.1} MB in memory",
        g.vertex_count(),
        g.edge_count(),
        g.heap_bytes() as f64 / 1e6
    );
    let mut router = g.router();
    // Warm the weights and the arrays.
    let _ = router.travel_time(&pairs[0].0, &pairs[0].1, mode);
    let start = Instant::now();
    let (mut settled, mut found, mut length) = (0u64, 0usize, 0.0);
    let mut exact = Vec::with_capacity(pairs.len());
    for (a, b) in &pairs {
        let t = router.travel_time(a, b, mode);
        if let Some(t) = t {
            found += 1;
            black_box(t);
        }
        exact.push(t);
        settled += u64::from(router.stats.settled);
    }
    let plain = start.elapsed();
    let start = Instant::now();
    for (a, b) in pairs.iter().take(count / 4) {
        if let Some(r) = router.route_snapped(*a, *b, mode) {
            length += r.distance();
            black_box(r.maneuvers.len());
        }
    }
    let full = start.elapsed();
    println!(
        "  A*      {:>8.3} ms/query, {:>8.0} settled, {found}/{count} found; with shape and maneuvers {:.3} ms (mean {:.1} km)",
        ms(plain) / count as f64,
        settled as f64 / count as f64,
        ms(full) / (count / 4) as f64,
        length / 1000.0 / (count / 4) as f64
    );
    for k in [8usize, 16] {
        let start = Instant::now();
        let lm = Landmarks::compute(g, mode, k);
        let prep = start.elapsed();
        let mut alt = g.router().with_landmarks(&lm);
        let start = Instant::now();
        let mut settled = 0u64;
        let mut times = Vec::with_capacity(pairs.len());
        for (a, b) in &pairs {
            times.push(black_box(alt.travel_time(a, b, mode)));
            settled += u64::from(alt.stats.settled);
        }
        let took = start.elapsed();
        // Against plain A*: the same time, or within the bounds' rounding.
        let (mut same, mut worst) = (0, 0.0f64);
        for (x, y) in exact.iter().zip(&times) {
            match (x, y) {
                (Some(x), Some(y)) => {
                    same += usize::from((x - y).abs() < 1e-6);
                    worst = worst.max(y - x);
                }
                (None, None) => same += 1,
                _ => worst = f64::INFINITY,
            }
        }
        println!(
            "  ALT-{k:<3} {:>8.3} ms/query, {:>8.0} settled; landmarks {:.0} ms, {:.1} MB; {same}/{count} as A*, worst {worst:.1} s over",
            ms(took) / count as f64,
            settled as f64 / count as f64,
            ms(prep),
            lm.heap_bytes() as f64 / 1e6
        );
    }
}

const SYLLABLES: [&str; 24] = [
    "mon", "ta", "ri", "vel", "lo", "ber", "gen", "cha", "pel", "ro", "sa", "lin", "dor", "fe",
    "nau", "ki", "bru", "an", "es", "ville", "burg", "heim", "dorf", "court",
];

fn gazetteer(n: usize) -> SearchIndex {
    let mut rng = Rng(77);
    let cats = [
        "amenity=cafe",
        "amenity=restaurant",
        "shop=bakery",
        "amenity=pharmacy",
        "highway=street",
        "place=village",
    ];
    let mut b = SearchBuilder::new();
    for _ in 0..n {
        let words = 1 + rng.below(3);
        let name: Vec<String> = (0..words)
            .map(|_| {
                let s: String = (0..2 + rng.below(2))
                    .map(|_| SYLLABLES[rng.below(SYLLABLES.len())])
                    .collect();
                let mut c = s.chars();
                c.next()
                    .map(|f| f.to_uppercase().collect::<String>() + c.as_str())
                    .unwrap_or_default()
            })
            .collect();
        let category = cats[rng.below(cats.len())];
        b.add(Place {
            name: name.join(" "),
            other_names: Vec::new(),
            category: Some(category.into()),
            position: LonLat::new(
                5.8 + rng.below(10_000) as f64 * 1e-4,
                49.4 + rng.below(10_000) as f64 * 1e-4,
            ),
            importance: if category == "place=village" {
                0.5
            } else {
                (rng.below(100) as f32) / 400.0
            },
            address: Default::default(),
        });
    }
    b.build()
}

fn bench_search(name: &str, ix: &SearchIndex, queries: &[&str], near: LonLat) {
    println!(
        "{name}: {} places, {} words, {:.1} MB in memory, {:.1} MB on disk",
        ix.len(),
        ix.word_count(),
        ix.heap_bytes() as f64 / 1e6,
        ix.to_bytes().len() as f64 / 1e6
    );
    for (label, options) in [
        ("anywhere", SearchOptions::default()),
        (
            "near a point",
            SearchOptions {
                near: Some(near),
                ..SearchOptions::default()
            },
        ),
    ] {
        let rounds = 20;
        let start = Instant::now();
        let mut hits = 0;
        for _ in 0..rounds {
            for q in queries {
                hits += black_box(ix.search(q, &options)).len();
            }
        }
        let n = rounds * queries.len();
        println!(
            "  {label:<13} {:>8.3} ms/query ({} queries, {:.1} hits each)",
            ms(start.elapsed()) / n as f64,
            queries.len(),
            hits as f64 / n as f64
        );
    }
}

fn main() {
    let start = Instant::now();
    let town = grid_town(250);
    println!("generated town built in {:.0} ms", ms(start.elapsed()));
    bench_routes("generated town, car", &town, Mode::Car, 400);
    bench_routes("generated town, foot", &town, Mode::Foot, 200);

    if let Ok(path) = std::env::var("VISO_MAP_NAV_GRAPH") {
        let start = Instant::now();
        let g = RouteGraph::open(&path).expect("read the graph");
        println!("{path} loaded in {:.0} ms", ms(start.elapsed()));
        for mode in Mode::ALL {
            bench_routes(&format!("{path}, {}", mode.name()), &g, mode, 400);
        }
    }

    let start = Instant::now();
    let ix = gazetteer(200_000);
    println!("generated gazetteer built in {:.0} ms", ms(start.elapsed()));
    let queries = [
        "mon",
        "monta",
        "ri vel",
        "berg",
        "cafe",
        "bakery mon",
        "Montarivel",
        "chapelro",
        "pharm",
        "lo",
    ];
    bench_search("generated gazetteer", &ix, &queries, LonLat::new(6.3, 49.9));

    if let Ok(path) = std::env::var("VISO_MAP_NAV_SEARCH") {
        let start = Instant::now();
        let ix = SearchIndex::open(&path).expect("read the index");
        println!("{path} loaded in {:.0} ms", ms(start.elapsed()));
        let queries = [
            "lux",
            "luxembourg",
            "gare",
            "rue de",
            "cafe",
            "restaurant",
            "pharmacie",
            "esch",
            "boulevard royal",
            "kirchberg",
            "supermarket",
            "bakery",
            "hotel",
            "monte",
            "monaco",
            "casino",
            "port",
            "museum",
        ];
        let centre = std::env::var("VISO_MAP_NAV_NEAR")
            .ok()
            .and_then(|s| {
                let (a, b) = s.split_once(',')?;
                Some(LonLat::new(a.parse().ok()?, b.parse().ok()?))
            })
            .unwrap_or(LonLat::new(6.13, 49.61));
        bench_search(&path, &ix, &queries, centre);
    }
}
