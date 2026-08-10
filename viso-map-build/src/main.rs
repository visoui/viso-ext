//! `viso-map-build`: builds and inspects Viso map data.

use std::path::{Path, PathBuf};
use std::process::ExitCode;
use std::time::Instant;

use viso_map_build::mvt;
use viso_map_build::pbf::{Pbf, Want};
use viso_map_build::pipeline::{self, Options};
use viso_map_build::tiles::TileOptions;
use viso_map_nav::{Landmarks, LonLat, Mode, RouteGraph, SearchIndex, SearchOptions};
use viso_tiles::{ArchiveFormat, Mbtiles, Pmtiles, TileInfo};

const USAGE: &str = "\
viso-map-build: map data for Viso apps from OpenStreetMap

USAGE:
  viso-map-build build <input.osm.pbf> -o <prefix> [options]
      Writes <prefix>.pmtiles (vector tiles, Shortbread layers),
      <prefix>.search (place search) and <prefix>.graph (routing).
      --min-zoom <z>     lowest tile zoom (0)
      --max-zoom <z>     highest tile zoom (14)
      --threads <n>      worker threads (all cores)
      --node-memory <MiB> memory for node positions before they go to a
                         file beside the outputs (1024)
      --mbtiles          write <prefix>.mbtiles instead of PMTiles
      --no-gzip          store tiles uncompressed
      --no-tiles | --no-search | --no-graph
  viso-map-build inspect <file> [z/x/y] [--check]
      Describes a .pmtiles, .mbtiles, .search, .graph or .osm.pbf file;
      with z/x/y, decodes that tile; with --check, decodes every tile.
  viso-map-build search <file.search> <query> [--near lon,lat] [--limit n]
  viso-map-build route <file.graph> <lon,lat> <lon,lat> [--mode car|bike|foot]
      [--landmarks n] [--edges]

Data © OpenStreetMap contributors, available under the ODbL.";

fn main() -> ExitCode {
    let args: Vec<String> = std::env::args().skip(1).collect();
    let result = match args.first().map(String::as_str) {
        Some("build") => build(&args[1..]),
        Some("inspect") => inspect(&args[1..]),
        Some("search") => search(&args[1..]),
        Some("route") => route(&args[1..]),
        Some("-h" | "--help" | "help") => {
            println!("{USAGE}");
            Ok(())
        }
        _ => Err(USAGE.to_owned()),
    };
    match result {
        Ok(()) => ExitCode::SUCCESS,
        Err(e) => {
            eprintln!("{e}");
            ExitCode::FAILURE
        }
    }
}

/// Positional arguments, and `--flag value` pairs.
type Args<'a> = (Vec<&'a str>, Vec<(&'a str, &'a str)>);

/// Splits `args` into positional ones and `--flag [value]` pairs, where
/// `valued` lists the flags that take a value.
fn parse<'a>(args: &'a [String], valued: &[&str]) -> Result<Args<'a>, String> {
    let (mut positional, mut flags) = (Vec::new(), Vec::new());
    let mut i = 0;
    while i < args.len() {
        let a = args[i].as_str();
        if a.starts_with('-') && a.len() > 1 && a.parse::<f64>().is_err() {
            if valued.contains(&a) {
                let v = args
                    .get(i + 1)
                    .ok_or_else(|| format!("{a} needs a value"))?;
                flags.push((a, v.as_str()));
                i += 1;
            } else {
                flags.push((a, ""));
            }
        } else {
            positional.push(a);
        }
        i += 1;
    }
    Ok((positional, flags))
}

fn flag<'a>(flags: &[(&str, &'a str)], name: &str) -> Option<&'a str> {
    flags.iter().find(|(k, _)| *k == name).map(|(_, v)| *v)
}

fn number<T: std::str::FromStr>(
    flags: &[(&str, &str)],
    name: &str,
    default: T,
) -> Result<T, String> {
    match flag(flags, name) {
        Some(v) => v.parse().map_err(|_| format!("{name}: not a number: {v}")),
        None => Ok(default),
    }
}

fn lonlat(text: &str) -> Result<LonLat, String> {
    let (a, b) = text
        .split_once(',')
        .ok_or_else(|| format!("not lon,lat: {text}"))?;
    let lon = a
        .trim()
        .parse()
        .map_err(|_| format!("not lon,lat: {text}"))?;
    let lat = b
        .trim()
        .parse()
        .map_err(|_| format!("not lon,lat: {text}"))?;
    Ok(LonLat::new(lon, lat))
}

fn build(args: &[String]) -> Result<(), String> {
    let (pos, flags) = parse(
        args,
        &[
            "-o",
            "--output",
            "--min-zoom",
            "--max-zoom",
            "--threads",
            "--node-memory",
        ],
    )?;
    let [input] = pos[..] else {
        return Err(USAGE.to_owned());
    };
    let output = flag(&flags, "-o")
        .or(flag(&flags, "--output"))
        .ok_or("build needs -o <prefix>")?;
    let defaults = TileOptions::default();
    let tile_options = TileOptions {
        min_zoom: number(&flags, "--min-zoom", 0)?,
        max_zoom: number(&flags, "--max-zoom", 14)?,
        threads: number(&flags, "--threads", defaults.threads)?.max(1),
        gzip: flag(&flags, "--no-gzip").is_none(),
        ..defaults
    };
    if tile_options.min_zoom > tile_options.max_zoom || tile_options.max_zoom > 16 {
        return Err("zooms must satisfy min <= max <= 16".to_owned());
    }
    let options = Options {
        threads: tile_options.threads,
        tiles: flag(&flags, "--no-tiles").is_none().then_some(tile_options),
        archive: if flag(&flags, "--mbtiles").is_some() {
            ArchiveFormat::Mbtiles
        } else {
            ArchiveFormat::Pmtiles
        },
        search: flag(&flags, "--no-search").is_none(),
        graph: flag(&flags, "--no-graph").is_none(),
        node_memory: number(&flags, "--node-memory", 1024usize)?.max(1) << 20,
    };
    let start = Instant::now();
    let summary = pipeline::build(Path::new(input), Path::new(output), &options, &mut |step| {
        eprintln!("[{:7.2}s] {step}", start.elapsed().as_secs_f64());
    })
    .map_err(|e| format!("{input}: {e}"))?;
    println!(
        "read {} nodes, {} ways, {} relations; {} features, {} tiles, {} places, graph {} vertices / {} edges",
        summary.nodes,
        summary.ways,
        summary.relations,
        summary.features,
        summary.tiles,
        summary.places,
        summary.graph_vertices,
        summary.graph_edges
    );
    if summary.nodes_on_disk {
        println!("  node positions went to disk");
    }
    for (step, took) in &summary.steps {
        println!("  {step:<10} {:8.2}s", took.as_secs_f64());
    }
    for (path, bytes) in &summary.outputs {
        println!("  wrote {} ({})", path.display(), size(*bytes));
    }
    println!("  total      {:8.2}s", start.elapsed().as_secs_f64());
    Ok(())
}

fn size(bytes: u64) -> String {
    match bytes {
        b if b >= 1 << 30 => format!("{:.2} GiB", b as f64 / f64::from(1u32 << 30)),
        b if b >= 1 << 20 => format!("{:.2} MiB", b as f64 / f64::from(1u32 << 20)),
        b if b >= 1 << 10 => format!("{:.1} KiB", b as f64 / 1024.0),
        b => format!("{b} B"),
    }
}

fn inspect(args: &[String]) -> Result<(), String> {
    let (pos, flags) = parse(args, &[])?;
    let Some(&file) = pos.first() else {
        return Err(USAGE.to_owned());
    };
    let tile = pos.get(1).map(|t| {
        let v: Vec<u32> = t.split('/').filter_map(|p| p.parse().ok()).collect();
        match v[..] {
            [z, x, y] => Ok((z as u8, x, y)),
            _ => Err(format!("not z/x/y: {t}")),
        }
    });
    let path = PathBuf::from(file);
    let name = path.to_string_lossy().to_ascii_lowercase();
    let err = |e: &dyn std::fmt::Display| format!("{file}: {e}");
    if name.ends_with(".pbf") {
        let pbf = Pbf::open(&path).map_err(|e| err(&e))?;
        println!("{:?}, {} blobs", pbf.header, pbf.blob_count());
        for (kind, want) in [
            ("nodes", Want::NODES),
            ("ways", Want::WAYS),
            ("relations", Want::RELATIONS),
        ] {
            let mut n = 0;
            pbf.for_each(want, 8, |b| {
                n += b.node_count() + b.way_count() + b.relation_count()
            })
            .map_err(|e| err(&e))?;
            println!("{kind}: {n}");
        }
    } else if name.ends_with(".search") {
        let index = SearchIndex::open(&path).map_err(|e| err(&e))?;
        println!(
            "{} places, {} words, {} in memory",
            index.len(),
            index.word_count(),
            size(index.heap_bytes() as u64)
        );
    } else if name.ends_with(".graph") {
        let g = RouteGraph::open(&path).map_err(|e| err(&e))?;
        println!(
            "{} vertices, {} edges, {} turn restrictions, {} in memory, box {:?}",
            g.vertex_count(),
            g.edge_count(),
            g.restriction_count(),
            size(g.heap_bytes() as u64),
            g.bbox()
        );
    } else {
        let archive = Archive::open(&path).map_err(|e| err(&e))?;
        let info = archive.info();
        println!(
            "{:?} tiles, {:?}, zoom {}–{}, bounds {:?}",
            info.format, info.tile_compression, info.min_zoom, info.max_zoom, info.bounds
        );
        println!(
            "layers: {}",
            info.vector_layers
                .iter()
                .map(|l| l.id.as_str())
                .collect::<Vec<_>>()
                .join(", ")
        );
        if let Some(t) = tile {
            let (z, x, y) = t?;
            let data = archive
                .tile(z, x, y)
                .map_err(|e| err(&e))?
                .ok_or(format!("no tile {z}/{x}/{y}"))?;
            println!("tile {z}/{x}/{y}: {}", size(data.len() as u64));
            let layers = mvt::decode(&data).map_err(|e| err(&e))?;
            for l in layers {
                let names: Vec<&str> = l
                    .features
                    .iter()
                    .filter_map(|f| f.str("name"))
                    .take(5)
                    .collect();
                println!(
                    "  {:<22} {:>6} features  {}",
                    l.name,
                    l.features.len(),
                    names.join(" · ")
                );
            }
        } else {
            let check = flag(&flags, "--check").is_some();
            let mut per_zoom = [(0u64, 0u64, 0u64); 32];
            let mut layer_features: std::collections::BTreeMap<String, u64> = Default::default();
            let mut largest = (0usize, (0u8, 0u32, 0u32));
            archive
                .each(&mut |z, x, y, data| {
                    let e = &mut per_zoom[z as usize];
                    e.0 += 1;
                    e.1 += data.len() as u64;
                    if data.len() > largest.0 {
                        largest = (data.len(), (z, x, y));
                    }
                    if check {
                        let layers = mvt::decode(&data).map_err(|e| format!("{z}/{x}/{y}: {e}"))?;
                        for l in layers {
                            e.2 += l.features.len() as u64;
                            *layer_features.entry(l.name).or_default() += l.features.len() as u64;
                        }
                    }
                    Ok(())
                })
                .map_err(|e| err(&e))?;
            for (z, (n, bytes, features)) in per_zoom.iter().enumerate().filter(|(_, e)| e.0 > 0) {
                print!("  z{z:<2} {n:>8} tiles {:>11}", size(*bytes));
                if check {
                    print!(" {features:>9} features");
                }
                println!();
            }
            let (l, (z, x, y)) = largest;
            println!("  largest tile {z}/{x}/{y}: {}", size(l as u64));
            if check {
                println!("  every tile decodes; features per layer:");
                for (name, n) in layer_features {
                    println!("    {name:<22} {n:>9}");
                }
            }
        }
    }
    Ok(())
}

/// A tile archive of either kind, read blocking.
enum Archive {
    Pmtiles(Pmtiles),
    Mbtiles(Mbtiles),
}

impl Archive {
    fn open(path: &Path) -> viso_tiles::Result<Archive> {
        Ok(match ArchiveFormat::from_path(path) {
            ArchiveFormat::Mbtiles => Archive::Mbtiles(Mbtiles::open_blocking(path)?),
            ArchiveFormat::Pmtiles => Archive::Pmtiles(Pmtiles::open_blocking(path)?),
        })
    }

    fn info(&self) -> &TileInfo {
        match self {
            Archive::Pmtiles(p) => p.info(),
            Archive::Mbtiles(m) => m.info(),
        }
    }

    fn tile(&self, z: u8, x: u32, y: u32) -> viso_tiles::Result<Option<Vec<u8>>> {
        match self {
            Archive::Pmtiles(p) => p.tile_blocking(z, x, y),
            Archive::Mbtiles(m) => m.tile_blocking(z, x, y),
        }
    }

    /// Every tile, unpacked.
    fn each(
        &self,
        visit: &mut dyn FnMut(u8, u32, u32, Vec<u8>) -> Result<(), String>,
    ) -> Result<(), String> {
        let unpack = |data: Vec<u8>| -> Result<Vec<u8>, String> {
            if viso_tiles::codec::is_gzip(&data) {
                viso_tiles::codec::gunzip(&data).map_err(|e| e.to_string())
            } else {
                Ok(data)
            }
        };
        match self {
            Archive::Pmtiles(p) => {
                for e in p.entries_blocking().map_err(|e| e.to_string())? {
                    let data = unpack(p.read_entry_blocking(&e).map_err(|e| e.to_string())?)?;
                    for id in e.tile_id..e.tile_id + u64::from(e.run_length) {
                        let (z, x, y) = viso_tiles::tile_coord(id);
                        visit(z, x, y, data.clone())?;
                    }
                }
                Ok(())
            }
            Archive::Mbtiles(m) => {
                let mut failed = None;
                m.for_each_tile_blocking(&mut |z, x, y, data| match unpack(data)
                    .and_then(|d| visit(z, x, y, d))
                {
                    Ok(()) => Ok(true),
                    Err(e) => {
                        failed = Some(e);
                        Ok(false)
                    }
                })
                .map_err(|e| e.to_string())?;
                failed.map_or(Ok(()), Err)
            }
        }
    }
}

fn search(args: &[String]) -> Result<(), String> {
    let (pos, flags) = parse(args, &["--near", "--limit"])?;
    let [file, ref query @ ..] = pos[..] else {
        return Err(USAGE.to_owned());
    };
    let query = query.join(" ");
    let index = SearchIndex::open(file).map_err(|e| format!("{file}: {e}"))?;
    let options = SearchOptions {
        near: flag(&flags, "--near").map(lonlat).transpose()?,
        limit: number(&flags, "--limit", 10)?,
        ..SearchOptions::default()
    };
    let t = Instant::now();
    let hits = index.search(&query, &options);
    let took = t.elapsed();
    for h in &hits {
        let distance = h
            .distance
            .map(|d| format!(" {:.0} m", d))
            .unwrap_or_default();
        println!(
            "{:6.2}  {}  [{}]  {}  ({:.5}, {:.5}){distance}",
            h.score,
            h.name,
            h.category.as_deref().unwrap_or("-"),
            h.address,
            h.position.lon,
            h.position.lat
        );
    }
    println!("{} hits in {:.2} ms", hits.len(), took.as_secs_f64() * 1e3);
    Ok(())
}

fn route(args: &[String]) -> Result<(), String> {
    let (pos, flags) = parse(args, &["--mode", "--landmarks"])?;
    let [file, from, to] = pos[..] else {
        return Err(USAGE.to_owned());
    };
    let mode = Mode::from_name(flag(&flags, "--mode").unwrap_or("car"))
        .ok_or("--mode is car, bike or foot")?;
    let graph = RouteGraph::open(file).map_err(|e| format!("{file}: {e}"))?;
    let landmarks = match number(&flags, "--landmarks", 0usize)? {
        0 => None,
        n => Some(Landmarks::compute(&graph, mode, n)),
    };
    let mut router = graph.router();
    if let Some(l) = &landmarks {
        router = router.with_landmarks(l);
    }
    let t = Instant::now();
    let route = router
        .route(lonlat(from)?, lonlat(to)?, mode)
        .ok_or("no route")?;
    let took = t.elapsed();
    println!(
        "{:.2} km, {:.1} min, {} points, {} edges ({:.2} ms, {} settled)",
        route.distance() / 1e3,
        route.duration() / 60.0,
        route.points.len(),
        route.edges.len(),
        took.as_secs_f64() * 1e3,
        router.stats.settled
    );
    for m in &route.maneuvers {
        println!(
            "  {:7.0} m  {:6.0} s  {}",
            m.distance,
            m.duration,
            m.instruction()
        );
    }
    if flag(&flags, "--edges").is_some() {
        for e in &route.edges {
            let info = graph.edge(e.edge);
            let (a, b) = (e.first_point, e.last_point);
            println!(
                "  edge {:>7} {:?} {:<24} {:7.1} m {:6.1} s  {:.0} km/h",
                e.edge,
                info.class,
                info.name.unwrap_or("-"),
                route.distances[b] - route.distances[a],
                route.times[b] - route.times[a],
                graph.speed(mode, e.edge, e.reversed)
            );
        }
    }
    Ok(())
}
