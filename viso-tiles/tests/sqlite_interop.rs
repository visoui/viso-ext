//! MBTiles files against the system's `sqlite3`: files it writes in each
//! layout read back here, and files written here pass its integrity check
//! and answer its queries. Skipped where no `sqlite3` is installed.

#![cfg(not(all(target_arch = "wasm32", target_os = "unknown")))]

use std::io::Write;
use std::path::{Path, PathBuf};
use std::process::{Command, Stdio};

use viso_tiles::{Bounds, Mbtiles, MbtilesWriter, TileFormat, TileInfo, codec};

fn temp(test: &str, name: &str) -> PathBuf {
    let dir = std::env::temp_dir().join(format!("viso-tiles-{test}-{}", std::process::id()));
    std::fs::create_dir_all(&dir).unwrap();
    let path = dir.join(name);
    let _ = std::fs::remove_file(&path);
    path
}

/// Runs `sql` through `sqlite3` on `path`; `None` without the tool.
fn sqlite(path: &Path, sql: &str) -> Option<String> {
    let mut child = match Command::new("sqlite3")
        .arg(path)
        .stdin(Stdio::piped())
        .stdout(Stdio::piped())
        .stderr(Stdio::piped())
        .spawn()
    {
        Ok(child) => child,
        Err(_) => return None,
    };
    child
        .stdin
        .take()
        .unwrap()
        .write_all(sql.as_bytes())
        .unwrap();
    let out = child.wait_with_output().unwrap();
    assert!(
        out.status.success(),
        "sqlite3: {}",
        String::from_utf8_lossy(&out.stderr)
    );
    Some(String::from_utf8(out.stdout).unwrap())
}

const TILES: &str = "
WITH RECURSIVE seq(i) AS (VALUES(0) UNION ALL SELECT i + 1 FROM seq WHERE i < 2999)
SELECT 12, i % 4096, i / 4096 * 7 + 100, CAST(printf('tile-%d', i) AS BLOB) FROM seq;";

#[test]
fn files_sqlite_writes_read_back_in_every_layout() {
    // A tiles table with the conventional index, small pages for depth.
    let flat = temp("layouts", "flat.mbtiles");
    let sql = format!(
        "PRAGMA page_size=512; VACUUM;
         CREATE TABLE metadata (name text, value text);
         INSERT INTO metadata VALUES ('format', 'pbf'), ('name', 'flat'), ('minzoom', '0'), ('maxzoom', '12');
         CREATE TABLE tiles (zoom_level integer, tile_column integer, tile_row integer, tile_data blob);
         CREATE UNIQUE INDEX tile_index ON tiles (zoom_level, tile_column, tile_row);
         INSERT INTO tiles {TILES}
         INSERT INTO tiles VALUES (3, 1, 2, randomblob(30000));"
    );
    let Some(_) = sqlite(&flat, &sql) else {
        return;
    };
    let archive = Mbtiles::open_blocking(&flat).unwrap();
    assert_eq!(archive.info().format, TileFormat::Mvt);
    assert_eq!(archive.info().name.as_deref(), Some("flat"));
    // Row 100 counted from the south is row 4095 - 100 from the north.
    let y = (1 << 12) - 1 - 100;
    assert_eq!(
        archive.raw_tile_blocking(12, 1234, y).unwrap().unwrap(),
        b"tile-1234"
    );
    assert_eq!(
        archive
            .raw_tile_blocking(3, 1, 7 - 2)
            .unwrap()
            .unwrap()
            .len(),
        30_000
    );
    assert_eq!(archive.raw_tile_blocking(12, 3001, y).unwrap(), None);

    // The same without an index: one scan, then lookups from memory.
    let bare = temp("layouts", "bare.mbtiles");
    sqlite(
        &bare,
        &format!(
            "CREATE TABLE tiles (zoom_level integer, tile_column integer, tile_row integer, tile_data blob);
             INSERT INTO tiles {TILES}"
        ),
    );
    let archive = Mbtiles::open_blocking(&bare).unwrap();
    assert_eq!(
        archive.raw_tile_blocking(12, 77, y).unwrap().unwrap(),
        b"tile-77"
    );
    assert_eq!(archive.raw_tile_blocking(12, 77, y - 1).unwrap(), None);

    // The de-duplicating layout: a view over map and images.
    let split = temp("layouts", "split.mbtiles");
    sqlite(
        &split,
        "CREATE TABLE map (zoom_level INTEGER, tile_column INTEGER, tile_row INTEGER, tile_id TEXT);
         CREATE UNIQUE INDEX map_index ON map (zoom_level, tile_column, tile_row);
         CREATE TABLE images (tile_data blob, tile_id text);
         CREATE UNIQUE INDEX images_id ON images (tile_id);
         CREATE VIEW tiles AS SELECT map.zoom_level AS zoom_level, map.tile_column AS tile_column,
             map.tile_row AS tile_row, images.tile_data AS tile_data
             FROM map JOIN images ON images.tile_id = map.tile_id;
         INSERT INTO images VALUES (CAST('ocean' AS BLOB), 'a'), (CAST('land' AS BLOB), 'b');
         INSERT INTO map VALUES (2, 0, 0, 'a'), (2, 1, 0, 'a'), (2, 2, 0, 'b');",
    );
    let archive = Mbtiles::open_blocking(&split).unwrap();
    assert_eq!(
        archive.raw_tile_blocking(2, 1, 3).unwrap().unwrap(),
        b"ocean"
    );
    assert_eq!(
        archive.raw_tile_blocking(2, 2, 3).unwrap().unwrap(),
        b"land"
    );
    assert_eq!(archive.raw_tile_blocking(2, 3, 3).unwrap(), None);

    // A file in WAL mode whose commits still sit in the log: copied, with
    // its log, while `sqlite3` holds it open, before any checkpoint.
    let wal = temp("layouts", "wal.mbtiles");
    let copy = temp("layouts", "wal-copy.mbtiles");
    sqlite(
        &wal,
        &format!(
            "PRAGMA journal_mode=WAL; PRAGMA wal_autocheckpoint=0;
             CREATE TABLE tiles (zoom_level integer, tile_column integer, tile_row integer, tile_data blob);
             CREATE UNIQUE INDEX tile_index ON tiles (zoom_level, tile_column, tile_row);
             INSERT INTO tiles VALUES (1, 0, 0, CAST('logged' AS BLOB));
             INSERT INTO tiles VALUES (1, 1, 1, CAST('later' AS BLOB));\n.shell cp '{w}' '{c}' && cp '{w}-wal' '{c}-wal'",
            w = wal.display(),
            c = copy.display()
        ),
    );
    assert!(Path::new(&format!("{}-wal", copy.display())).exists());
    let archive = Mbtiles::open_blocking(&copy).unwrap();
    assert_eq!(
        archive.raw_tile_blocking(1, 0, 1).unwrap().unwrap(),
        b"logged"
    );
    assert_eq!(
        archive.raw_tile_blocking(1, 1, 0).unwrap().unwrap(),
        b"later"
    );

    let _ = std::fs::remove_dir_all(flat.parent().unwrap());
}

#[test]
fn files_written_here_pass_sqlites_checks() {
    let path = temp("checks", "written.mbtiles");
    let info = TileInfo {
        format: TileFormat::Mvt,
        min_zoom: 0,
        max_zoom: 14,
        name: Some("written".into()),
        bounds: Some(Bounds {
            west: 7.40,
            south: 43.72,
            east: 7.44,
            north: 43.76,
        }),
        ..TileInfo::default()
    };
    let mut writer = MbtilesWriter::create(&path, &info).unwrap();
    let mut count = 0u64;
    for z in 0..=9u8 {
        let n = 1u32 << z;
        for x in (0..n).step_by(z as usize + 1) {
            for y in (0..n).step_by(3) {
                let data = if (x * 31 + y) % 97 == 0 {
                    vec![(x % 200) as u8; 9_000 + (y as usize % 5000)]
                } else {
                    codec::gzip(format!("{z}/{x}/{y}").as_bytes(), 6)
                };
                writer.add_tile(z, x, y, &data).unwrap();
                count += 1;
            }
        }
    }
    writer.finish().unwrap();
    let Some(check) = sqlite(&path, "PRAGMA integrity_check;") else {
        return;
    };
    assert_eq!(check.trim(), "ok");
    let counted = sqlite(&path, "SELECT count(*) FROM tiles;").unwrap();
    assert_eq!(counted.trim(), count.to_string());
    let name = sqlite(&path, "SELECT value FROM metadata WHERE name = 'name';").unwrap();
    assert_eq!(name.trim(), "written");
    // The index answers SQLite's own lookups.
    let plan = sqlite(
        &path,
        "EXPLAIN QUERY PLAN SELECT tile_data FROM tiles WHERE zoom_level = 9 AND tile_column = 10 AND tile_row = 3;",
    )
    .unwrap();
    assert!(plan.contains("tile_index"), "{plan}");
    let length = sqlite(
        &path,
        "SELECT length(tile_data) FROM tiles WHERE zoom_level = 0 AND tile_column = 0 AND tile_row = 0;",
    )
    .unwrap();
    assert_eq!(length.trim(), "9000");
    let _ = std::fs::remove_dir_all(path.parent().unwrap());
}

#[test]
fn every_tile_is_found_whatever_the_count() {
    // Index pages split at every count in turn, including the one where
    // the last entry is the first not to fit a leaf.
    let path = temp("counts", "counts.mbtiles");
    let mut broken_before = None;
    for n in 1..=420u32 {
        let mut writer = MbtilesWriter::create(&path, &TileInfo::default()).unwrap();
        for i in 0..n {
            writer.add_tile(14, 8000 + i, 5000, &[7u8; 20]).unwrap();
        }
        writer.finish().unwrap();
        let archive = Mbtiles::open_blocking(&path).unwrap();
        let mut seen = 0;
        archive
            .for_each_tile_blocking(&mut |_, _, _, _| {
                seen += 1;
                Ok(true)
            })
            .unwrap();
        assert_eq!(seen, n, "{n} tiles");
        for i in [0, n / 2, n - 1] {
            assert!(
                archive.tile_blocking(14, 8000 + i, 5000).unwrap().is_some(),
                "tile {i} of {n}"
            );
        }
        if n == 300 {
            broken_before = sqlite(&path, "PRAGMA integrity_check;");
        }
    }
    if let Some(check) = broken_before {
        assert_eq!(check.trim(), "ok");
    }
    let _ = std::fs::remove_dir_all(path.parent().unwrap());
}
