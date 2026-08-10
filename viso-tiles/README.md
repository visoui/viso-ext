# viso-tiles

[![crates.io](https://img.shields.io/crates/v/viso-tiles.svg)](https://crates.io/crates/viso-tiles)
[![docs.rs](https://docs.rs/viso-tiles/badge.svg)](https://docs.rs/viso-tiles)
[![license](https://img.shields.io/crates/l/viso-tiles.svg)](#license)

Map tiles for a Viso app: PMTiles and MBTiles archives on disk, PMTiles on
a server through range requests, XYZ tile servers with a disk cache,
TileJSON, and offline downloads of a region into an archive. The crate only
fetches and stores tile bytes; drawing them is the map view's work.

```rust
use viso_tiles::{Pmtiles, TileSource};

let map = Pmtiles::open("monaco.pmtiles").await?;
let info = map.info();
println!("{:?}, z{}-{}, {:?}", info.format, info.min_zoom, info.max_zoom, info.bounds);
if let Some(mvt) = map.tile(14, 8529, 5973).await? {
    // decoded vector tile bytes
}

let client = viso_net::Client::new();
let remote = Pmtiles::open_url(&client, "https://example.com/planet.pmtiles").await?;
let osm = viso_tiles::XyzSource::new(&client, "https://tile.openstreetmap.org/{z}/{x}/{y}.png")
    .cache(viso_tiles::DiskCache::for_app("org", "Example", "Atlas", 512 << 20)?);
```

Every source implements `TileSource`: `info()` describes it (format, tile
compression, zooms, bounds, center, attribution, vector layers) and
`tile(z, x, y)` answers with a `Reply<Option<Vec<u8>>>`, a future that needs
no runtime, decompressed; `raw_tile` answers the bytes as stored. `None`
means the source has no such tile. Nothing blocks the calling thread: local
files are read on the crate's few I/O threads, newest request first, and
remote sources go through `viso-net`. A reply dropped before its turn skips
the read, so a map that scrolled on does not wait for tiles it no longer
shows.

| Source | Reads | Notes |
|---|---|---|
| `Pmtiles` | PMTiles v3 from a file, from bytes, or over HTTP `Range` | leaf directories cached (8 MiB unless `set_cache_bytes`); a remote archive replaced on the server (its `ETag` changed) is reopened once; servers without range support work, reading the whole file |
| `Mbtiles` | MBTiles from the SQLite file, WAL included | the `tiles` table with or without `tile_index`, and the `map`/`images` layout; TMS rows flipped |
| `XyzSource` | `{z}/{x}/{y}`, `{-y}`, `{q}` (quadkey), `{s}` subdomains, several templates | `DiskCache` honours `Cache-Control`, `Expires`, `ETag` and `Last-Modified`, revalidates stale tiles, remembers missing ones, and serves a stale tile when the server is unreachable |
| `TileJson` | TileJSON documents | `XyzSource::from_tilejson` |
| `FnSource` | a closure | for generated tiles and tests |

`PmtilesWriter` and `MbtilesWriter` write archives from tiles in any order,
spooled to a temporary file beside the output; the PMTiles writer stores
repeated tiles once and coalesces runs, as the format allows.

## Offline regions

```rust
let region = viso_tiles::Region { bounds, min_zoom: 0, max_zoom: 16 };
let download = viso_tiles::Download::new(source, region, dir.join("monaco.pmtiles"))
    .concurrency(8)
    .on_progress(|p| println!("{}/{} tiles", p.done, p.total))
    .start();
let summary = download.await?;
```

Tiles land in a journal (`<file>.part`) as they arrive; a download cancelled,
killed or cut off by the network resumes from it when started again with
the same region and file. Once every tile is in, the archive (PMTiles, or
MBTiles for a `.mbtiles` path) is written and the journal removed. Downloads
are not available on the web.

## The SQLite reader

MBTiles archives are read and written by the crate's own code for SQLite's
file format: an archive needs only the header, b-tree pages, records and
overflow chains to be read, and sorted tiles to be laid out, where a SQLite
binding would bring C that cross-compiles poorly for iOS, Android and the
web. The tests check files written by `sqlite3` read back, and files written
here pass `PRAGMA integrity_check`.

## Compression

Tiles and PMTiles directories may be gzip, Brotli or Zstandard compressed
(`Compression`), and `tile` answers them unpacked; MBTiles and XYZ tiles
are recognised as gzip or Zstandard by their first bytes. Every stream
stops at 256 MiB unpacked, gzip's CRC and Zstandard's checksum are checked,
and a truncated stream is an error, not a short tile. The writers compress
with gzip only.

The decoders are pure Rust, so the crate still cross-compiles for iOS,
Android and the web without C: deflate is `miniz_oxide`, Brotli
`brotli-decompressor` (the decoder of the `brotli` crate, `forbid(unsafe)`
in its default build) and Zstandard `ruzstd`. Codecs are standards-heavy
and security-sensitive, where a proven implementation beats a new one;
these two are the established pure-Rust decoders, small and without C or
platform code, so the crate depends on them rather than carrying decoders
of its own.

## Platforms

macOS, iOS, Android, Windows and Linux. On the web (`wasm32-unknown-unknown`)
`Pmtiles` over HTTP or from bytes, `XyzSource` (without a disk cache) and
`TileJson` work; files, the cache and downloads do not.

## Benchmarks

`cargo bench -p viso-tiles` builds a PMTiles and an MBTiles archive of
600 000 tiles and times lookups, then unpacking tiles from each
compression (real vector tiles from `VISO_TILES_PMTILES=region.pmtiles`).
Over 1,909 Luxembourg tiles (41 MB unpacked), release build on an Apple
laptop:

| | size | unpacked | a tile |
|---|---|---|---|
| gzip (level 6) | 71.7% | 327 MB/s | 66 µs |
| Brotli (quality 9) | 69.6% | 221 MB/s | 97 µs |
| Zstandard (`ruzstd`'s fastest encoder) | 83.0% | 735 MB/s | 29 µs |

## Installation

```toml
[dependencies]
viso-tiles = "0.1"
```

## License

Licensed under either of [Apache License, Version 2.0](LICENSE-APACHE) or
[MIT license](LICENSE-MIT) at your option.

Unless you explicitly state otherwise, any contribution intentionally submitted
for inclusion in this crate by you, as defined in the Apache-2.0 license, shall
be dual licensed as above, without any additional terms or conditions.
