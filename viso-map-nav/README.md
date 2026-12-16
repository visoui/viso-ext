# viso-map-nav

[![crates.io](https://img.shields.io/crates/v/viso-map-nav.svg)](https://crates.io/crates/viso-map-nav)
[![docs.rs](https://docs.rs/viso-map-nav/badge.svg)](https://docs.rs/viso-map-nav)
[![license](https://img.shields.io/crates/l/viso-map-nav.svg)](#license)

Offline place search, routing, turn-by-turn navigation and elevation
profiles for a Viso map app. Everything runs on the device over data built
ahead of time from OpenStreetMap by `viso-map-build`; nothing here draws, and
nothing touches a UI, so the map view and the app decide where calls run.

```rust
use viso_map_nav::{Fix, LonLat, Mode, NavSession, NavState, RouteGraph, SearchIndex, SearchOptions};

let places = SearchIndex::open("monaco.search")?;
let here = LonLat::new(7.4246, 43.7384);
let hits = places.search("cafe", &SearchOptions { near: Some(here), ..Default::default() });

let graph = RouteGraph::open("monaco.graph")?;
let route = graph.route(here, hits[0].position, Mode::Foot).expect("a route");
for m in &route.maneuvers {
    println!("{} ({:.0} m)", m.instruction(), m.distance);
}

let mut nav = NavSession::new(route);
let update = nav.update(Fix::new(here, 0.0));
if update.state == NavState::OffRoute {
    nav.reroute(&graph, &Fix::new(here, 0.0));
}
```

## Search

`SearchIndex::search` takes what the user typed so far. Words are matched
with accents folded and case ignored; the last word is completed when the
query does not end in a space; Han, kana and Hangul characters match one by
one; a word not found is retried within one or two typos. Kinds of place are
asked for in everyday words, in English, French, German, Italian, Spanish,
Dutch and Chinese ("cafe", "Kaffee", "咖啡", "pharmacie"), alone or with a
place ("supermarket fontvieille"). Results rank by how well the words match,
by importance and, with a `near` point, by distance against how far a place
of that kind is worth going for: a café a kilometre or two, a city hundreds.

Each hit carries its `Address`: street and house number, postcode,
district, city, region and country, where known; `to_string()` gives one
line ("Grand-Rue 12, Ville-Haute, 1660 Luxembourg", or "Lëtzebuerg" for a
town). The street, number, postcode, district and city are searched with
the name ("boulangerie limpertsberg", "avenue de la gare esch"); the region
and country are not, so they do not find every place in them.

`SearchBuilder` makes an index from `Place`s. The file is compact: places
are numbered by importance, word lists are varint gaps, streets and area
parts are stored once however many places share them, and a grid finds
places near a point.

## Routing

`RouteGraph` holds the road and path network for cars, bicycles and
walkers: junctions as vertices, the ways between as edges with their shape,
speed per mode and direction, class and names, turn restrictions, barriers
and traffic lights. `GraphBuilder` makes it from OSM ways, nodes and
restriction relations, with `classify_way`, `barrier_modes`,
`traffic_signals` and `classify_restriction` reading their tags (access per
mode, one-ways and contraflow cycling, `maxspeed`, surfaces, ferries with
their timetable, `only_*` and `no_*` restrictions with `except`, through a
node or through one or more ways), and `left_hand_traffic` saying where
traffic keeps left.

`snap` puts a position on the nearest edge the mode may use that lies in
the mode's main network: the largest part where every vertex reaches every
other through its one-ways and past its barriers, so a route can always be
found from and to it. A square closed to cars, a gated estate or a one-way
dead end is left out, and the route ends at its edge instead; a route
whose end points are more than 15 m off the network carries a `walk_in` and
a `walk_out`, along footpaths where they help, so the app can draw the last
stretch.

`Router` finds the fastest route between two points with A* over arcs (the
edge last travelled, in its direction), from a point on one edge to a point
on another, so every turn is costed from the way it is entered and left:

- by its angle, at junctions where more than two ways are open to the
  mode, more for turns across the oncoming lanes (left where traffic keeps
  right, right where it keeps left), nothing going on round a roundabout;
- 20 s for a car turning back at a dead end (U-turns elsewhere are not
  taken, nor halfway along a road);
- 6 s for a car (4 s for a bicycle) at traffic lights at a junction, or
  inside an edge for travel towards the lights' end;
- turn restrictions exactly: a restriction is a run of arcs, and the runs
  make one matching automaton (a trie with failure links), so a search
  holding a node of it knows both whether a step is allowed and where it
  stands next; only states inside a run through ways are extra.

Walking costs no turns, so a walking search leaves each vertex once, as a
search over vertices would. A `Router` keeps its arrays between queries.
`Landmarks` (ALT) narrow the search five to eight times further, at the
cost of memory (whole seconds, 2 bytes a vertex per landmark and direction)
and a fraction of a second to compute when the graph is loaded; see
Benchmarks.

A route carries its shape with distance and time at every point (turns and
lights included), its edges, and `Maneuver`s: depart, continue, slight,
normal and sharp turns, U-turns, forks, ramps and merges, roundabouts with
the exit number, ferries and arrival with the destination's side of the
road, each with English wording for apps that do not word their own.

## Navigation

`NavSession::update` takes position fixes (position, accuracy, heading,
speed, time) and matches each onto the route near the last match, ahead of
it and along the heading, so a fix on a parallel street or an overpass does
not pull the match away. It reports progress, remaining distance and time
at the pace travelled so far, the next maneuver and the distance to it,
announcements early and right before each maneuver, arrival, and leaving the
route once the fixes stay off it beyond the accuracy for a grace period.
`reroute` plans from the fix, along the direction of travel, to the same
destination.

## Elevation

`elevation::profile` samples a line at even spacing over any
`ElevationSource`: SRTM `.hgt` files (`Hgt`, `HgtSet`, zipped or not, 1 and 3
arc-seconds) or Terrarium and Mapbox terrain-RGB PNG tiles (`TerrainTiles`,
decoded by the crate's own PNG reader). Gaps are filled, spikes and stair
steps smoothed, and ascent and descent counted with a threshold so noise
does not add up. `TerrainTiles::tiles_for` and `HgtSet::names_for` say which
tiles a route needs.

## Platforms

Pure Rust, no `unsafe`, one dependency (`miniz_oxide`): macOS, iOS, Android,
Windows, Linux and the web.

## Benchmarks

`cargo bench -p viso-map-nav --bench nav` times route and search queries on
a generated town and gazetteer, and on real files given as
`VISO_MAP_NAV_GRAPH` and `VISO_MAP_NAV_SEARCH`; `--bench ch` measures a
contraction hierarchy against them.

Luxembourg (OSM extract, 177,040 vertices, 225,449 edges, 1,635 turn
restrictions of which 30 through ways, 21.2 MB loaded), 400 random routes
per mode, mean 35–42 km, on an Apple laptop with other work running:

| Mode | A* | ALT-8 | ALT-16 |
|---|---|---|---|
| car | 8.2–9.0 ms, 69,500 settled | 1.9–2.0 ms, 14,700 settled, 5.7 MB | 1.3–1.4 ms, 8,800 settled, 11.3 MB |
| bike | 7.5 ms, 71,400 settled | 2.1–2.2 ms, 16,600 settled | 1.4–1.6 ms, 10,200 settled |
| foot | 8.3 ms, 72,900 settled | 1.2 ms, 9,400 settled | 0.85 ms, 5,500 settled |

Landmarks take 0.15–0.3 s to compute per mode. Routes found with them are
never slower than plain A*'s, and every one of the 1,200 pairs routes:
snapping to the main network leaves no start or goal stranded (with
snapping to any usable edge, 7 of 400 car pairs found no route).

Exact turns cost time: a search over vertices, which took the turn costs
only from the best way into each vertex, answered the same car queries in
3.4 ms with A* (36,550 settled), 1.2 ms with ALT-8 and 1.05 ms with ALT-16.
Searching arcs settles about twice the states for cars and bicycles, which
ALT narrows to 1.2–1.8 times the time; walking, with no turn costs, leaves
each vertex once and costs what it did.

### Why not contraction hierarchies

`--bench ch` builds two hierarchies beside the crate's searches: one over
junctions, which knows no turns, and one over the graph the route search
walks (a node per arc and per state inside a restriction through ways,
every turn's cost and restriction on the links between them), each checked
against Dijkstra over the same costs (no query differed). Measured in one
run per extract, on a laptop busy with other work, so the ratios matter
more than the times:

| Car | Junction CH | Edge-based CH (turns) | ALT-16 (turns) |
|---|---|---|---|
| Luxembourg, contraction | 8.1 s, 13 MB | 25 s, 451,000 nodes, 33 MB | 0.6 s, 11 MB |
| Luxembourg, query | 0.025 ms | 0.035 ms | 3.5 ms |
| Belgium, contraction | 33 s, 137 MB | 209 s, 4.7 million nodes, 349 MB | 3.5 s, 115 MB |
| Belgium, query | 0.06 ms | 0.20 ms | 20 ms |

Walking in Belgium (no turn costs): a junction hierarchy contracts in
207 s into 178 MB and answers in 0.8 ms; ALT-16 answers in 79 ms.

The hierarchy with turns is a hundred times faster to query, but the crate
keeps A* and ALT:

- It is fixed per mode and per weighting: three hierarchies, each minutes
  of contraction at a country's size and more than the graph's own size
  again (349 MB beside a 209 MB graph for Belgium's cars alone), rebuilt
  for any change of costs; A* and ALT can take dearer or closed roads at
  query time (landmark bounds stay valid while costs only rise), and
  landmarks take seconds at load.
- A route request or a reroute while driving needs tens of milliseconds,
  not tens of microseconds: ALT gives a couple of milliseconds across a
  region and some 20 ms across a country on a laptop, a few times that on
  a phone.
- Its gain is in many queries at once, distance matrices or alternatives
  by the hundred, which offline navigation does not ask for.

A hierarchy over arcs is the step to take for continental graphs or
matrices; the bench keeps both kinds measurable against the searches.

## Installation

```toml
[dependencies]
viso-map-nav = "0.2"
```

## License

Licensed under either of [Apache License, Version 2.0](LICENSE-APACHE) or
[MIT license](LICENSE-MIT) at your option.

Unless you explicitly state otherwise, any contribution intentionally submitted
for inclusion in this crate by you, as defined in the Apache-2.0 license, shall
be dual licensed as above, without any additional terms or conditions.
