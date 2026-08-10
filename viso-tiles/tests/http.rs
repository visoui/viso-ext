//! Remote sources over a mock transport: PMTiles through range requests,
//! following an archive replaced on the server, and XYZ tiles through the
//! disk cache, revalidated, remembered missing and served stale offline.

#![cfg(not(all(target_arch = "wasm32", target_os = "unknown")))]

use std::sync::atomic::{AtomicBool, AtomicU32, Ordering};
use std::sync::{Arc, Mutex};

use viso_net::{Client, Method, Mock, Reply};
use viso_tiles::{
    DiskCache, Pmtiles, PmtilesWriter, TileFormat, TileInfo, TileSource, XyzSource, block_on,
};

fn temp(name: &str) -> std::path::PathBuf {
    let dir = std::env::temp_dir().join(format!("viso-tiles-http-{name}-{}", std::process::id()));
    let _ = std::fs::remove_dir_all(&dir);
    std::fs::create_dir_all(&dir).unwrap();
    dir
}

/// An archive of `count` tiles at z12 whose bodies say `version`.
fn archive(dir: &std::path::Path, version: &str, count: u32) -> Vec<u8> {
    let path = dir.join(format!("{version}.pmtiles"));
    let info = TileInfo {
        format: TileFormat::Mvt,
        min_zoom: 12,
        max_zoom: 12,
        tile_compression: viso_tiles::Compression::None,
        ..TileInfo::default()
    };
    let mut writer = PmtilesWriter::create(&path, &info).unwrap();
    for i in 0..count {
        writer
            .add_tile(12, i % 4096, i / 4096, format!("{version}:{i}").as_bytes())
            .unwrap();
    }
    writer.finish().unwrap();
    std::fs::read(path).unwrap()
}

/// The answer of a server with range support to `range` of `file`.
fn ranged(file: &[u8], range: Option<&str>, etag: &str) -> Reply {
    let Some((start, end)) = range
        .and_then(|r| r.strip_prefix("bytes="))
        .and_then(|r| r.split_once('-'))
        .and_then(|(a, b)| Some((a.parse::<usize>().ok()?, b.parse::<usize>().ok()?)))
    else {
        return Reply::new(200)
            .header("ETag", etag)
            .body("application/octet-stream", file.to_vec());
    };
    let end = end.min(file.len() - 1);
    Reply::new(206)
        .header("ETag", etag)
        .header(
            "Content-Range",
            format!("bytes {start}-{end}/{}", file.len()),
        )
        .body("application/octet-stream", file[start..=end].to_vec())
}

#[test]
fn pmtiles_read_through_ranges_and_follow_a_replaced_archive() {
    let dir = temp("pmtiles");
    // Enough tiles for leaf directories, so a lookup takes several reads.
    let first = archive(&dir, "v1", 50_000);
    let second = archive(&dir, "v2", 50_000);
    let replaced = Arc::new(AtomicBool::new(false));
    let files = (Arc::new(first.clone()), Arc::new(second));
    let serving = replaced.clone();
    let mock = Mock::new().on(Method::Get, "/maps/world.pmtiles", move |request| {
        let range = request.headers.get("range");
        if serving.load(Ordering::SeqCst) {
            ranged(&files.1, range, "\"v2\"")
        } else {
            ranged(&files.0, range, "\"v1\"")
        }
    });
    let client = Client::builder().transport(mock.clone()).build();
    let remote = block_on(Pmtiles::open_url(
        &client,
        "https://tiles.test/maps/world.pmtiles",
    ))
    .unwrap();
    assert_eq!(remote.info().format, TileFormat::Mvt);
    assert_eq!(remote.header().addressed_tiles, 50_000);
    assert!(remote.header().leaf_dirs_length > 0);

    let local = Pmtiles::from_bytes(first).unwrap();
    for i in [0u32, 1, 4095, 4096, 31_337, 49_999] {
        let (x, y) = (i % 4096, i / 4096);
        let got = block_on(remote.tile(12, x, y)).unwrap().unwrap();
        assert_eq!(got, format!("v1:{i}").as_bytes());
        assert_eq!(Some(got), local.tile_blocking(12, x, y).unwrap());
    }
    assert_eq!(block_on(remote.tile(12, 100, 4000)).unwrap(), None);
    // Each request asked for a range, none for the whole file.
    let requests = mock.requests();
    assert!(requests.iter().all(|r| r.headers.get("range").is_some()));
    let before = requests.len();
    // Leaf directories come from memory the second time.
    block_on(remote.tile(12, 0, 0)).unwrap();
    assert_eq!(mock.requests().len(), before + 1);

    replaced.store(true, Ordering::SeqCst);
    let got = block_on(remote.tile(12, 7, 3)).unwrap().unwrap();
    assert_eq!(got, format!("v2:{}", 3 * 4096 + 7).as_bytes());
    let _ = std::fs::remove_dir_all(dir);
}

#[test]
fn pmtiles_read_from_servers_without_range_support() {
    let dir = temp("whole");
    let file = Arc::new(archive(&dir, "w", 300));
    let serving = file.clone();
    let mock = Mock::new().on(Method::Get, "/a.pmtiles", move |_| {
        Reply::new(200).body("application/octet-stream", serving.to_vec())
    });
    let client = Client::builder().transport(mock).build();
    let remote = block_on(Pmtiles::open_url(&client, "https://tiles.test/a.pmtiles")).unwrap();
    assert_eq!(
        block_on(remote.tile(12, 299, 0)).unwrap().unwrap(),
        b"w:299"
    );
    let _ = std::fs::remove_dir_all(dir);
}

#[test]
fn xyz_tiles_cache_revalidate_and_survive_outages() {
    let dir = temp("xyz");
    let cache = DiskCache::open(dir.join("cache"), 64 << 20).unwrap();
    let hits = Arc::new(AtomicU32::new(0));
    let offline = Arc::new(AtomicBool::new(false));
    let conditional = Arc::new(Mutex::new(Vec::new()));
    let (count, down, seen) = (hits.clone(), offline.clone(), conditional.clone());
    let mock = Mock::new()
        .on(Method::Get, "/3/1/2.png", move |request| {
            count.fetch_add(1, Ordering::SeqCst);
            if down.load(Ordering::SeqCst) {
                return Reply::new(503);
            }
            let tag = request.headers.get("if-none-match").map(str::to_owned);
            seen.lock().unwrap().push(tag.clone());
            match tag.as_deref() {
                Some("\"t1\"") => Reply::new(304)
                    .header("Cache-Control", "max-age=0")
                    .header("ETag", "\"t1\""),
                _ => Reply::new(200)
                    .header("Cache-Control", "max-age=0")
                    .header("ETag", "\"t1\"")
                    .body("image/png", b"png-bytes".to_vec()),
            }
        })
        .on(Method::Get, "/3/1/3.png", |_| {
            Reply::new(200)
                .header("Cache-Control", "max-age=3600")
                .body("image/png", b"fresh".to_vec())
        });
    let client = Client::builder().transport(mock.clone()).build();
    let source = XyzSource::new(&client, "https://tiles.test/{z}/{x}/{y}.png").cache(cache.clone());
    assert_eq!(source.info().format, TileFormat::Png);

    assert_eq!(
        block_on(source.tile(3, 1, 2)).unwrap().unwrap(),
        b"png-bytes"
    );
    stored(&cache, "https://tiles.test/3/1/2.png");
    // Stale at once: asked again with the tag, answered 304, body from disk.
    assert_eq!(
        block_on(source.tile(3, 1, 2)).unwrap().unwrap(),
        b"png-bytes"
    );
    assert_eq!(
        *conditional.lock().unwrap(),
        vec![None, Some("\"t1\"".to_owned())]
    );

    // Fresh for an hour: the second ask never reaches the server.
    assert_eq!(block_on(source.tile(3, 1, 3)).unwrap().unwrap(), b"fresh");
    stored(&cache, "https://tiles.test/3/1/3.png");
    let before = mock.requests().len();
    assert_eq!(block_on(source.tile(3, 1, 3)).unwrap().unwrap(), b"fresh");
    assert_eq!(mock.requests().len(), before);

    // Missing tiles: 404 is an answer, not an error.
    assert_eq!(block_on(source.tile(3, 0, 0)).unwrap(), None);
    // Outside the zooms the source serves, nothing is asked.
    let before = mock.requests().len();
    let capped = source.clone().zooms(0, 2);
    assert_eq!(block_on(capped.tile(3, 1, 2)).unwrap(), None);
    assert_eq!(mock.requests().len(), before);

    // The server down: the stale tile beats none.
    offline.store(true, Ordering::SeqCst);
    assert_eq!(
        block_on(source.tile(3, 1, 2)).unwrap().unwrap(),
        b"png-bytes"
    );
    assert!(hits.load(Ordering::SeqCst) >= 3);

    // A fresh source over the same cache directory sees the stored tile.
    let reopened = DiskCache::open(dir.join("cache"), 64 << 20).unwrap();
    let again = XyzSource::new(&client, "https://tiles.test/{z}/{x}/{y}.png").cache(reopened);
    let before = mock.requests().len();
    assert_eq!(block_on(again.tile(3, 1, 3)).unwrap().unwrap(), b"fresh");
    assert_eq!(mock.requests().len(), before);
    let _ = std::fs::remove_dir_all(dir);
}

/// Waits for the cache write a fetch of `url` left behind.
fn stored(cache: &DiskCache, url: &str) {
    let deadline = std::time::Instant::now() + std::time::Duration::from_secs(5);
    while !cache
        .get(url)
        .unwrap()
        .is_some_and(|e| e.etag.is_some() || !e.body.is_empty())
    {
        assert!(
            std::time::Instant::now() < deadline,
            "{url} never reached the cache"
        );
        std::thread::sleep(std::time::Duration::from_millis(2));
    }
}
