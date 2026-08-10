//! A small made-up town, written as a PBF file and built end to end: tiles
//! read back and decoded, places searched, routes found.

use std::path::PathBuf;

use viso_map_build::geom::{mercator, point_in_ring};
use viso_map_build::mvt::{self, Shape};
use viso_map_build::pbf::write::{self, Node, Relation, Way};
use viso_map_build::pipeline::{self, Options};
use viso_map_build::tiles::TileOptions;
use viso_map_nav::{LonLat, Mode, NavSession, NavState, RouteGraph, SearchIndex, SearchOptions};
use viso_tiles::{Pmtiles, TileFormat, tile_id::lat_to_y, tile_id::lon_to_x};

const LON: f64 = 7.42;
const LAT: f64 = 43.73;
const STEP: f64 = 0.002;

fn grid_id(row: i64, col: i64) -> i64 {
    100 + row * 10 + col
}

fn town() -> Vec<u8> {
    let mut nodes = Vec::new();
    for row in 0..5 {
        for col in 0..5 {
            nodes.push((
                grid_id(row, col),
                LON + col as f64 * STEP,
                LAT + row as f64 * STEP,
                Vec::new(),
            ));
        }
    }
    // A café and a bus stop beside the streets; a buoy out at sea.
    nodes.push((
        1,
        LON + 0.0011,
        LAT + 0.0021,
        vec![
            ("amenity", "cafe"),
            ("name", "Café du Port"),
            ("addr:street", "Rue B"),
            ("addr:housenumber", "3"),
        ],
    ));
    nodes.push((
        2,
        LON + 0.0041,
        LAT + 0.0039,
        vec![("highway", "bus_stop"), ("name", "Gare")],
    ));
    nodes.push((3, LON + 0.004, LAT - 0.004, vec![("seamark:type", "buoy")]));
    nodes.push((
        4,
        LON + 0.004,
        LAT + 0.0045,
        vec![
            ("place", "town"),
            ("name", "Portville"),
            ("population", "5000"),
        ],
    ));
    // An exit off a motorway east of the town.
    nodes.push((
        5,
        LON + 0.006,
        LAT + 0.006,
        vec![
            ("highway", "motorway_junction"),
            ("ref", "3"),
            ("name", "Portville-Est"),
        ],
    ));
    // The corners of the country, the town and its old quarter.
    let corners = [
        (40, -0.01, -0.01, 0.02, 0.02),
        (44, -0.0005, -0.0005, 0.0085, 0.0085),
        (48, -0.0005, -0.0005, 0.0085, 0.003),
    ];
    for (id, x0, y0, x1, y1) in corners {
        for (k, (dx, dy)) in [(x0, y0), (x1, y0), (x1, y1), (x0, y1)].iter().enumerate() {
            nodes.push((id + k as i64, LON + dx, LAT + dy, Vec::new()));
        }
    }
    // The coast, south of the town, running east with the land on its left.
    nodes.push((10, LON - 0.001, LAT - 0.001, Vec::new()));
    nodes.push((11, LON + 0.009, LAT - 0.001, Vec::new()));
    // A park: a ring of two ways, with a pond inside.
    let park = [
        (20, 0.0005, 0.0005),
        (21, 0.0015, 0.0005),
        (22, 0.0015, 0.0015),
        (23, 0.0005, 0.0015),
    ];
    for (id, dx, dy) in park {
        nodes.push((id, LON + dx, LAT + dy, Vec::new()));
    }
    let pond = [
        (30, 0.0009, 0.0009),
        (31, 0.0011, 0.0009),
        (32, 0.0011, 0.0011),
        (33, 0.0009, 0.0011),
    ];
    for (id, dx, dy) in pond {
        nodes.push((id, LON + dx, LAT + dy, Vec::new()));
    }
    nodes.sort_by_key(|n| n.0);
    let nodes: Vec<Node> = nodes
        .iter()
        .map(|(id, lon, lat, tags)| Node {
            id: *id,
            lon: *lon,
            lat: *lat,
            tags,
        })
        .collect();

    let names = ["Rue A", "Rue B", "Rue C", "Rue D", "Rue E"];
    let avenues = ["Avenue 1", "Avenue 2", "Avenue 3", "Avenue 4", "Avenue 5"];
    let rows: Vec<Vec<i64>> = (0..5)
        .map(|r| (0..5).map(|c| grid_id(r, c)).collect())
        .collect();
    let cols: Vec<Vec<i64>> = (0..5)
        .map(|c| (0..5).map(|r| grid_id(r, c)).collect())
        .collect();
    let row_tags: Vec<[(&str, &str); 2]> = names
        .iter()
        .map(|n| [("highway", "residential"), ("name", *n)])
        .collect();
    let col_tags: Vec<[(&str, &str); 2]> = avenues
        .iter()
        .map(|n| [("highway", "tertiary"), ("name", *n)])
        .collect();
    let mut ways = Vec::new();
    for r in 0..5 {
        ways.push(Way {
            id: 1000 + r as i64,
            refs: &rows[r],
            tags: &row_tags[r],
        });
    }
    for c in 0..5 {
        ways.push(Way {
            id: 2000 + c as i64,
            refs: &cols[c],
            tags: &col_tags[c],
        });
    }
    let coast = [10, 11];
    ways.push(Way {
        id: 3000,
        refs: &coast,
        tags: &[("natural", "coastline")],
    });
    let (park_a, park_b, pond_ring) = ([20, 21, 22], [22, 23, 20], [30, 31, 32, 33, 30]);
    ways.push(Way {
        id: 3001,
        refs: &park_a,
        tags: &[],
    });
    ways.push(Way {
        id: 3002,
        refs: &park_b,
        tags: &[],
    });
    ways.push(Way {
        id: 3003,
        refs: &pond_ring,
        tags: &[("natural", "water"), ("name", "Bassin")],
    });
    let rings = [
        [40, 41, 42, 43, 40],
        [44, 45, 46, 47, 44],
        [48, 49, 50, 51, 48],
    ];
    for (k, ring) in rings.iter().enumerate() {
        ways.push(Way {
            id: 4000 + k as i64,
            refs: ring,
            tags: &[],
        });
    }
    let relations = [
        Relation {
            id: 5000,
            members: &[(1, 3001, "outer"), (1, 3002, "outer"), (1, 3003, "inner")],
            tags: &[
                ("type", "multipolygon"),
                ("leisure", "park"),
                ("name", "Jardin Central"),
            ],
        },
        Relation {
            id: 5001,
            members: &[(1, 4000, "outer")],
            tags: &[
                ("type", "boundary"),
                ("boundary", "administrative"),
                ("admin_level", "2"),
                ("name", "Testland"),
            ],
        },
        Relation {
            id: 5002,
            members: &[(1, 4001, "outer")],
            tags: &[
                ("type", "boundary"),
                ("boundary", "administrative"),
                ("admin_level", "8"),
                ("name", "Portville"),
            ],
        },
        Relation {
            id: 5003,
            members: &[(1, 4002, "outer")],
            tags: &[
                ("type", "boundary"),
                ("boundary", "administrative"),
                ("admin_level", "10"),
                ("name", "Vieux Port"),
            ],
        },
        Relation {
            id: 5004,
            members: &[(1, 4001, "outer")],
            tags: &[
                ("type", "boundary"),
                ("boundary", "postal_code"),
                ("postal_code", "98000"),
            ],
        },
    ];
    write::file(&nodes, &ways, &relations, 7)
}

fn temp(name: &str) -> PathBuf {
    let dir = std::env::temp_dir().join(format!("viso-map-build-{name}-{}", std::process::id()));
    let _ = std::fs::remove_dir_all(&dir);
    std::fs::create_dir_all(&dir).unwrap();
    dir
}

#[test]
fn a_town_builds_end_to_end() {
    let dir = temp("town");
    let input = dir.join("town.osm.pbf");
    std::fs::write(&input, town()).unwrap();
    let options = Options {
        tiles: Some(TileOptions {
            threads: 3,
            ..TileOptions::default()
        }),
        threads: 3,
        ..Options::default()
    };
    let summary = pipeline::build(&input, &dir.join("town"), &options, &mut |_| {}).unwrap();
    assert_eq!(summary.nodes, 52);
    assert_eq!(summary.relations, 5);
    assert_eq!(summary.outputs.len(), 3);

    // Tiles: the café, the streets, the park with its hole, the sea.
    let tiles = Pmtiles::open_blocking(dir.join("town.pmtiles")).unwrap();
    let info = tiles.info();
    assert_eq!(info.format, TileFormat::Mvt);
    assert_eq!((info.min_zoom, info.max_zoom), (0, 14));
    assert!(
        info.attribution
            .as_deref()
            .unwrap()
            .contains("OpenStreetMap")
    );
    assert!(
        info.vector_layers
            .iter()
            .any(|l| l.id == "streets" && l.fields.iter().any(|f| f.0 == "kind"))
    );
    let (x, y) = (lon_to_x(LON + 0.001, 14), lat_to_y(LAT + 0.001, 14));
    let tile = tiles
        .tile_blocking(14, x, y)
        .unwrap()
        .expect("the town's tile");
    let layers = mvt::decode(&tile).unwrap();
    let layer = |name: &str| {
        layers.iter().find(|l| l.name == name).unwrap_or_else(|| {
            panic!(
                "no {name} in {:?}",
                layers.iter().map(|l| &l.name).collect::<Vec<_>>()
            )
        })
    };
    let pois = layer("pois");
    assert!(
        pois.features
            .iter()
            .any(|f| f.str("name") == Some("Café du Port") && f.str("amenity") == Some("cafe"))
    );
    let streets = layer("streets");
    assert!(
        streets
            .features
            .iter()
            .any(|f| f.str("kind") == Some("residential"))
    );
    assert!(
        layer("street_labels")
            .features
            .iter()
            .any(|f| f.str("name") == Some("Rue B"))
    );
    let park = layer("land")
        .features
        .iter()
        .find(|f| f.str("kind") == Some("park"))
        .expect("the park");
    match &park.shape {
        Shape::Polygons(rings) => assert_eq!(rings.len(), 2, "outer ring and the pond's hole"),
        s => panic!("{s:?}"),
    }
    assert!(
        layer("water_polygons")
            .features
            .iter()
            .any(|f| f.str("name") == Some("Bassin"))
    );
    // The sea lies south of the coast, not north.
    let in_sea = |lon: f64, lat: f64| -> bool {
        let (x, y) = (lon_to_x(lon, 14), lat_to_y(lat, 14));
        let Some(data) = tiles.tile_blocking(14, x, y).unwrap() else {
            return false;
        };
        let m = mercator(lon, lat);
        let p = [
            (m[0] * 16384.0 - f64::from(x)) * 4096.0,
            (m[1] * 16384.0 - f64::from(y)) * 4096.0,
        ];
        mvt::decode(&data)
            .unwrap()
            .iter()
            .filter(|l| l.name == "ocean")
            .flat_map(|l| &l.features)
            .any(|f| match &f.shape {
                Shape::Polygons(rings) => {
                    rings
                        .iter()
                        .filter(|r| {
                            point_in_ring(
                                p,
                                &r.iter()
                                    .map(|q| [f64::from(q[0]), f64::from(q[1])])
                                    .collect::<Vec<_>>(),
                            )
                        })
                        .count()
                        % 2
                        == 1
                }
                _ => false,
            })
    };
    assert!(in_sea(LON + 0.004, LAT - 0.003));
    assert!(!in_sea(LON + 0.004, LAT + 0.003));
    // The motorway exit, and the country's label, sized, where states
    // and towns have none.
    let tile_at = |z: u8, lon: f64, lat: f64| {
        mvt::decode(
            &tiles
                .tile_blocking(z, lon_to_x(lon, z), lat_to_y(lat, z))
                .unwrap()
                .unwrap(),
        )
        .unwrap()
    };
    let exit = tile_at(14, LON + 0.006, LAT + 0.006);
    let exit = exit
        .iter()
        .find(|l| l.name == "street_labels_points")
        .expect("street_labels_points");
    assert_eq!(exit.features[0].str("ref"), Some("3"));
    let low = tile_at(5, LON + 0.005, LAT + 0.005);
    let labels = &low
        .iter()
        .find(|l| l.name == "boundary_labels")
        .expect("boundary_labels")
        .features;
    assert_eq!(labels.len(), 1);
    assert_eq!(labels[0].str("name"), Some("Testland"));
    let hectares = labels[0]
        .props
        .iter()
        .find(|(k, _)| k == "way_area")
        .map(|(_, v)| v.clone());
    match hectares {
        Some(mvt::Value::Float(ha)) => assert!((790.0..820.0).contains(&ha), "{ha}"),
        v => panic!("{v:?}"),
    }
    // Low zooms have the streets joined up.
    let low = mvt::decode(
        &tiles
            .tile_blocking(10, lon_to_x(LON, 10), lat_to_y(LAT, 10))
            .unwrap()
            .unwrap(),
    )
    .unwrap();
    assert!(low.iter().any(|l| l.name == "streets"));

    // Search.
    let index = SearchIndex::open(dir.join("town.search")).unwrap();
    let near = SearchOptions {
        near: Some(LonLat::new(LON, LAT)),
        ..SearchOptions::default()
    };
    let hits = index.search("cafe", &near);
    assert_eq!(hits[0].name, "Café du Port");
    // The café's tags give its street; the boundaries around it its old
    // quarter, postcode, town and country.
    let address = &hits[0].address;
    assert_eq!(address.to_string(), "Rue B 3, Vieux Port, 98000 Portville");
    assert_eq!(address.country.as_deref(), Some("Testland"));
    assert_eq!(
        index.search("cafe vieux port", &near)[0].name,
        "Café du Port"
    );
    assert_eq!(index.search("rue b 98000", &near)[0].name, "Rue B");
    // The town's own node names no town around it, but its country.
    let town = &index.search("portville", &near)[0];
    assert_eq!(town.address.city, None);
    assert_eq!(town.address.to_string(), "Testland");
    assert_eq!(index.search("rue c", &near)[0].name, "Rue C");
    assert_eq!(index.search("jardin", &near)[0].name, "Jardin Central");
    assert_eq!(index.search("portvile", &near)[0].name, "Portville");

    // Routing, and a session along the route.
    let graph = RouteGraph::open(dir.join("town.graph")).unwrap();
    assert_eq!(graph.vertex_count(), 25);
    let from = LonLat::new(LON, LAT);
    let to = LonLat::new(LON + 4.0 * STEP, LAT + 4.0 * STEP);
    let route = graph.route(from, to, Mode::Car).unwrap();
    let straight = from.distance(to);
    assert!(
        route.distance() > straight && route.distance() < straight * 1.5,
        "{} vs {straight}",
        route.distance()
    );
    let mut nav = NavSession::new(route.clone());
    let on = nav.update(viso_map_nav::Fix::new(route.point_at(100.0).0, 0.0));
    assert_eq!(on.state, NavState::OnRoute);
    let mut off = on;
    let here = route.point_at(100.0).0;
    let across = here.bearing(route.point_at(110.0).0) + 90.0;
    for t in 1..8 {
        // Drifting away at right angles, away from any street.
        let p = here.offset(across, 40.0 + 15.0 * t as f64);
        off = nav.update(viso_map_nav::Fix::new(p, t as f64));
    }
    assert_eq!(off.state, NavState::OffRoute);

    // With node positions on disk, every output comes out the same.
    let small = Options {
        node_memory: 1,
        ..options
    };
    let disk = dir.join("disk");
    std::fs::create_dir_all(&disk).unwrap();
    let summary = pipeline::build(&input, &disk.join("town"), &small, &mut |_| {}).unwrap();
    assert!(summary.nodes_on_disk);
    for ext in ["pmtiles", "search", "graph"] {
        let name = format!("town.{ext}");
        let read = |d: &std::path::Path| std::fs::read(d.join(&name)).unwrap();
        assert!(read(&dir) == read(&disk), "{ext} differs");
    }
    assert!(!disk.join("town.nodes").exists());
    let _ = std::fs::remove_dir_all(dir);
}
