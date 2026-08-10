//! `viso-tiles` — map tiles for Viso apps, from archives on disk, archives
//! on a server and tile servers, with a disk cache and offline downloads.
//!
//! - [`Pmtiles`]: PMTiles v3 archives, read from a local file, from bytes
//!   or over HTTP range requests; [`PmtilesWriter`] writes them.
//! - [`Mbtiles`]: MBTiles archives, read straight from the SQLite file;
//!   [`MbtilesWriter`] writes them.
//! - [`XyzSource`]: `{z}/{x}/{y}` URL templates over `viso-net`, kept in a
//!   [`DiskCache`] that honours `ETag`, `Last-Modified` and `max-age`.
//! - [`TileJson`]: TileJSON documents, which describe a tile server.
//! - [`Download`]: a region (a box and a zoom range) fetched from any
//!   source into a PMTiles or MBTiles file, with progress, resumable.
//!
//! ```ignore
//! use viso_tiles::{Pmtiles, TileSource};
//!
//! let map = Pmtiles::open("monaco.pmtiles").await?;
//! println!("{:?} z{}–{}", map.info().format, map.info().min_zoom, map.info().max_zoom);
//! if let Some(mvt) = map.tile(14, 8529, 5974).await? {
//!     decode(mvt);
//! }
//!
//! let client = viso_net::Client::new();
//! let remote = Pmtiles::open_url(&client, "https://example.com/planet.pmtiles").await?;
//! let osm = viso_tiles::XyzSource::new(&client, "https://tile.openstreetmap.org/{z}/{x}/{y}.png")
//!     .cache(viso_tiles::DiskCache::for_app("org", "Example", "Atlas", 512 << 20)?);
//! ```
//!
//! Every source answers [`TileSource::tile`] with a [`Reply`]: a one-shot
//! future that needs no runtime. Nothing blocks the caller's thread: local
//! files are read on the crate's I/O threads, remote ones through
//! `viso-net`'s own, so a UI thread may ask for tiles directly. A reply
//! dropped before its turn skips the read.
//!
//! The SQLite reader and writer behind [`Mbtiles`] are the crate's own: an
//! MBTiles archive needs only the read side of SQLite's file format (the
//! header, b-tree pages, records and overflow chains) and a writer that
//! lays out new files from sorted tiles, a few hundred lines in all, where
//! a SQLite binding would bring C code that cross-compiles poorly for iOS,
//! Android and the web, and pure-Rust engines bring a whole SQL database.
//! Tile data, directories and metadata use gzip, through `miniz_oxide`.

#![forbid(unsafe_code)]

#[cfg(not(all(target_arch = "wasm32", target_os = "unknown")))]
mod cache;
pub mod codec;
mod download;
mod error;
mod file;
mod info;
mod json;
mod lru;
mod mbtiles;
mod pmtiles;
mod run;
mod source;
pub mod tile_id;
mod tilejson;
mod xyz;

#[cfg(not(all(target_arch = "wasm32", target_os = "unknown")))]
pub use cache::{CacheEntry, DiskCache};
pub use codec::Compression;
pub use download::{ArchiveFormat, Download, DownloadProgress, DownloadSummary, Region};
pub use error::{Error, Result};
pub use info::{Bounds, Center, TileFormat, TileInfo, VectorLayer};
pub use mbtiles::{Mbtiles, MbtilesStats, MbtilesWriter};
pub use pmtiles::{
    Entry as PmtilesEntry, Header as PmtilesHeader, Pmtiles, PmtilesWriter, WriteStats,
};
#[cfg(not(all(target_arch = "wasm32", target_os = "unknown")))]
pub use run::block_on;
pub use source::{ArchiveWriter, FnSource, TileSource};
pub use tile_id::{TileRange, tile_coord, tile_id};
pub use tilejson::TileJson;
pub use viso_common::{Reply, ServiceError, ServiceResult};
pub use xyz::{Scheme, XyzSource};
