//! Tile lookups and archive writes, timed: `cargo bench -p viso-tiles`.
//!
//! Builds a PMTiles and an MBTiles archive of the same tiles (z0–16 over a
//! box the size of Switzerland, about 600 000 tiles), then times
//! random lookups from a file, from memory and through the async path,
//! and how fast tiles unpack from gzip, Brotli and Zstandard: real vector
//! tiles from `VISO_TILES_PMTILES=region.pmtiles`, else made-up ones.

// The web has no files to time.
#![cfg_attr(all(target_arch = "wasm32", target_os = "unknown"), allow(unused))]

use std::hint::black_box;
use std::path::PathBuf;
use std::time::{Duration, Instant};

use viso_tiles::{
    Bounds, Compression, Mbtiles, MbtilesWriter, Pmtiles, PmtilesWriter, Region, TileFormat,
    TileInfo,
};

fn report(name: &str, count: usize, elapsed: Duration) {
    let per = elapsed.as_secs_f64() * 1e9 / count as f64;
    println!(
        "{name:<44} {per:>10.0} ns/op  ({count} ops, {:.1} ms)",
        elapsed.as_secs_f64() * 1e3
    );
}

/// A small xorshift, so runs repeat.
struct Rng(u64);

impl Rng {
    fn next(&mut self) -> u64 {
        self.0 ^= self.0 << 13;
        self.0 ^= self.0 >> 7;
        self.0 ^= self.0 << 17;
        self.0
    }
}

#[cfg(all(target_arch = "wasm32", target_os = "unknown"))]
fn main() {}

#[cfg(not(all(target_arch = "wasm32", target_os = "unknown")))]
fn main() {
    let dir = std::env::temp_dir().join(format!("viso-tiles-bench-{}", std::process::id()));
    std::fs::create_dir_all(&dir).unwrap();
    let region = Region {
        bounds: Bounds {
            west: 5.9,
            south: 45.8,
            east: 10.5,
            north: 47.8,
        },
        min_zoom: 0,
        max_zoom: 16,
    };
    let tiles: Vec<(u8, u32, u32)> = region.tiles().collect();
    let info = TileInfo {
        format: TileFormat::Mvt,
        tile_compression: Compression::None,
        min_zoom: 0,
        max_zoom: 16,
        bounds: Some(region.bounds),
        ..TileInfo::default()
    };
    // Bodies of 200–1200 bytes; one in eight repeats another, as ocean
    // and empty land tiles do.
    let body = |i: usize| -> Vec<u8> {
        let key = if i.is_multiple_of(8) { 0 } else { i };
        let len = 200 + key * 7919 % 1000;
        let mut out = (key as u64).to_le_bytes().to_vec();
        out.extend((0..len).map(|j| (key.wrapping_mul(31) + j) as u8));
        out
    };

    let pm_path: PathBuf = dir.join("bench.pmtiles");
    let start = Instant::now();
    let mut writer = PmtilesWriter::create(&pm_path, &info).unwrap();
    for (i, &(z, x, y)) in tiles.iter().enumerate() {
        writer.add_tile(z, x, y, &body(i)).unwrap();
    }
    let stats = writer.finish().unwrap();
    report("pmtiles write (per tile)", tiles.len(), start.elapsed());
    println!(
        "  {} tiles, {} contents, {} leaf directories, {:.1} MB",
        stats.addressed_tiles,
        stats.tile_contents,
        stats.leaf_directories,
        stats.file_bytes as f64 / 1e6
    );

    let mb_path = dir.join("bench.mbtiles");
    let start = Instant::now();
    let mut writer = MbtilesWriter::create(&mb_path, &info).unwrap();
    for (i, &(z, x, y)) in tiles.iter().enumerate() {
        writer.add_tile(z, x, y, &body(i)).unwrap();
    }
    let stats = writer.finish().unwrap();
    report("mbtiles write (per tile)", tiles.len(), start.elapsed());
    println!(
        "  {} tiles, {:.1} MB",
        stats.tiles,
        stats.file_bytes as f64 / 1e6
    );

    let lookups = 200_000;
    let mut rng = Rng(0x9e37_79b9_7f4a_7c15);
    let picks: Vec<(u8, u32, u32)> = (0..lookups)
        .map(|_| tiles[(rng.next() % tiles.len() as u64) as usize])
        .collect();

    let start = Instant::now();
    let pm = Pmtiles::open_blocking(&pm_path).unwrap();
    report("pmtiles open", 1, start.elapsed());
    // First pass loads leaf directories; the second runs from memory.
    // The whole archive at random: more leaves than the default cache
    // holds, so most lookups decode one.
    for pass in [
        "pmtiles file lookup, random, first pass",
        "pmtiles file lookup, random, 8 MiB leaves",
    ] {
        let start = Instant::now();
        for &(z, x, y) in &picks {
            black_box(pm.raw_tile_blocking(z, x, y).unwrap().unwrap());
        }
        report(pass, lookups, start.elapsed());
    }
    // A map being panned and zoomed: viewports of 6 x 4 tiles, each a
    // step away from the last, at a zoom that wanders.
    let mut walk = Vec::with_capacity(lookups);
    let (mut z, mut fx, mut fy) = (12u8, 0.5f64, 0.5f64);
    let range = |z: u8| viso_tiles::TileRange::covering(&region.bounds, z);
    while walk.len() < lookups {
        match rng.next() % 16 {
            0 if z < 16 => z += 1,
            1 if z > 8 => z -= 1,
            _ => {}
        }
        fx = (fx + (rng.next() % 21) as f64 / 400.0 - 0.025).clamp(0.0, 1.0);
        fy = (fy + (rng.next() % 21) as f64 / 400.0 - 0.025).clamp(0.0, 1.0);
        let r = range(z);
        let cx = r.min_x + ((r.max_x - r.min_x) as f64 * fx) as u32;
        let cy = r.min_y + ((r.max_y - r.min_y) as f64 * fy) as u32;
        for dy in 0..4 {
            for dx in 0..6 {
                let (x, y) = ((cx + dx).min(r.max_x), (cy + dy).min(r.max_y));
                walk.push((z, x, y));
            }
        }
    }
    walk.truncate(lookups);
    let fresh = Pmtiles::open_blocking(&pm_path).unwrap();
    let start = Instant::now();
    for &(z, x, y) in &walk {
        black_box(fresh.raw_tile_blocking(z, x, y).unwrap().unwrap());
    }
    report("pmtiles file lookup, panning map", lookups, start.elapsed());
    // Random over the whole archive with every leaf held in memory.
    pm.set_cache_bytes(64 << 20);
    for &(z, x, y) in &picks {
        black_box(pm.raw_tile_blocking(z, x, y).unwrap());
    }
    let start = Instant::now();
    for &(z, x, y) in &picks {
        black_box(pm.raw_tile_blocking(z, x, y).unwrap().unwrap());
    }
    report(
        "pmtiles file lookup, all leaves cached",
        lookups,
        start.elapsed(),
    );

    let bytes = std::fs::read(&pm_path).unwrap();
    let mem = Pmtiles::from_bytes(bytes).unwrap();
    mem.set_cache_bytes(64 << 20);
    for &(z, x, y) in &picks {
        black_box(mem.raw_tile_blocking(z, x, y).unwrap());
    }
    let start = Instant::now();
    for &(z, x, y) in &picks {
        black_box(mem.raw_tile_blocking(z, x, y).unwrap().unwrap());
    }
    report("pmtiles in-memory lookup, warm", lookups, start.elapsed());
    let start = Instant::now();
    for &(z, x, y) in &picks[..20_000] {
        black_box(viso_tiles::block_on(pm.raw_tile(z, x, y)).unwrap().unwrap());
    }
    report(
        "pmtiles Reply round trip (I/O pool)",
        20_000,
        start.elapsed(),
    );
    let start = Instant::now();
    let replies: Vec<_> = picks[..20_000]
        .iter()
        .map(|&(z, x, y)| pm.raw_tile(z, x, y))
        .collect();
    for reply in replies {
        black_box(viso_tiles::block_on(reply).unwrap().unwrap());
    }
    report("pmtiles Reply, 20 000 in flight", 20_000, start.elapsed());

    let start = Instant::now();
    let mb = Mbtiles::open_blocking(&mb_path).unwrap();
    report("mbtiles open", 1, start.elapsed());
    let start = Instant::now();
    for &(z, x, y) in &walk {
        black_box(mb.raw_tile_blocking(z, x, y).unwrap().unwrap());
    }
    report("mbtiles lookup, panning map", lookups, start.elapsed());
    for pass in [
        "mbtiles lookup, random, first pass",
        "mbtiles lookup, random, second pass",
    ] {
        let start = Instant::now();
        for &(z, x, y) in &picks {
            black_box(mb.raw_tile_blocking(z, x, y).unwrap().unwrap());
        }
        report(pass, lookups, start.elapsed());
    }
    let _ = std::fs::remove_dir_all(dir);
    decoding();
}

/// Unpacking speed per compression, over the same tiles.
#[cfg(not(all(target_arch = "wasm32", target_os = "unknown")))]
fn decoding() {
    use viso_tiles::codec;
    let tiles: Vec<Vec<u8>> = match std::env::var("VISO_TILES_PMTILES") {
        Ok(path) => {
            let pm = Pmtiles::open_blocking(&path).unwrap();
            let entries = pm.entries_blocking().unwrap();
            let step = (entries.len() / 3000).max(1);
            entries
                .iter()
                .step_by(step)
                .filter_map(|e| {
                    let (z, x, y) = viso_tiles::tile_coord(e.tile_id);
                    pm.tile_blocking(z, x, y).unwrap()
                })
                .collect()
        }
        Err(_) => {
            let mut rng = Rng(0x9e37_79b9_7f4a_7c15);
            (0..2000)
                .map(|_| {
                    // Commands and small deltas, as vector tiles are made of.
                    (0..20_000)
                        .map(|_| {
                            [9u8, 18, 26, 34][(rng.next() % 4) as usize] + (rng.next() % 7) as u8
                        })
                        .collect()
                })
                .collect()
        }
    };
    let raw: usize = tiles.iter().map(Vec::len).sum();
    println!(
        "decoding {} tiles, {:.1} MB unpacked",
        tiles.len(),
        raw as f64 / 1e6
    );
    let brotli = |t: &[u8]| {
        let mut out = Vec::new();
        let params = brotli::enc::BrotliEncoderParams {
            quality: 9,
            ..Default::default()
        };
        brotli::BrotliCompress(&mut &t[..], &mut out, &params).unwrap();
        out
    };
    let zstd = |t: &[u8]| {
        ruzstd::encoding::compress_to_vec(t, ruzstd::encoding::CompressionLevel::Fastest)
    };
    type Packer<'a> = (&'a str, Compression, &'a dyn Fn(&[u8]) -> Vec<u8>);
    let packers: [Packer; 3] = [
        ("gzip", Compression::Gzip, &|t| codec::gzip(t, 6)),
        ("brotli", Compression::Brotli, &brotli),
        ("zstd", Compression::Zstd, &zstd),
    ];
    for (name, compression, pack) in packers {
        let packed: Vec<Vec<u8>> = tiles.iter().map(|t| pack(t)).collect();
        let size: usize = packed.iter().map(Vec::len).sum();
        let start = Instant::now();
        for p in &packed {
            black_box(codec::decompress(p.clone(), compression).unwrap());
        }
        let took = start.elapsed();
        println!(
            "  {name:<7} {:5.1}% of the size, {:6.0} MB/s unpacked, {:6.1} µs a tile",
            size as f64 * 100.0 / raw as f64,
            raw as f64 / 1e6 / took.as_secs_f64(),
            took.as_secs_f64() * 1e6 / tiles.len() as f64
        );
    }
}
