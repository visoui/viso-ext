//! What every tile source answers to, and the archive writers behind one
//! name.

use std::path::Path;
use std::sync::Arc;

use viso_common::Reply;

use crate::download::ArchiveFormat;
use crate::{MbtilesWriter, PmtilesWriter, Result, TileInfo};

/// Something that hands out tiles by `z/x/y`, rows counted from the north:
/// an archive, a tile server, or an app's own. A map view takes any.
pub trait TileSource: Send + Sync + 'static {
    /// What the source says about its tiles.
    fn info(&self) -> &TileInfo;

    /// Tile `z/x/y` unpacked — protobuf for vector tiles, image bytes for
    /// raster ones — or `None` where the source has no such tile. The work
    /// runs off the caller's thread.
    fn tile(&self, z: u8, x: u32, y: u32) -> Reply<Option<Vec<u8>>>;

    /// Tile `z/x/y` as the source stores or sends it, compressed as
    /// [`TileInfo::tile_compression`] says: what an archive copies.
    fn raw_tile(&self, z: u8, x: u32, y: u32) -> Reply<Option<Vec<u8>>> {
        self.tile(z, x, y)
    }
}

impl<T: TileSource + ?Sized> TileSource for Arc<T> {
    fn info(&self) -> &TileInfo {
        (**self).info()
    }

    fn tile(&self, z: u8, x: u32, y: u32) -> Reply<Option<Vec<u8>>> {
        (**self).tile(z, x, y)
    }

    fn raw_tile(&self, z: u8, x: u32, y: u32) -> Reply<Option<Vec<u8>>> {
        (**self).raw_tile(z, x, y)
    }
}

impl<T: TileSource + ?Sized> TileSource for Box<T> {
    fn info(&self) -> &TileInfo {
        (**self).info()
    }

    fn tile(&self, z: u8, x: u32, y: u32) -> Reply<Option<Vec<u8>>> {
        (**self).tile(z, x, y)
    }

    fn raw_tile(&self, z: u8, x: u32, y: u32) -> Reply<Option<Vec<u8>>> {
        (**self).raw_tile(z, x, y)
    }
}

type TileFn = dyn Fn(u8, u32, u32) -> Reply<Option<Vec<u8>>> + Send + Sync;

/// A source made of a closure, for tiles an app makes or fetches itself.
pub struct FnSource {
    info: TileInfo,
    tile: Box<TileFn>,
}

impl FnSource {
    pub fn new(
        info: TileInfo,
        tile: impl Fn(u8, u32, u32) -> Reply<Option<Vec<u8>>> + Send + Sync + 'static,
    ) -> FnSource {
        FnSource {
            info,
            tile: Box::new(tile),
        }
    }
}

impl TileSource for FnSource {
    fn info(&self) -> &TileInfo {
        &self.info
    }

    fn tile(&self, z: u8, x: u32, y: u32) -> Reply<Option<Vec<u8>>> {
        (self.tile)(z, x, y)
    }
}

/// A PMTiles or MBTiles writer, as a download or a build picks.
pub enum ArchiveWriter {
    Pmtiles(PmtilesWriter),
    Mbtiles(MbtilesWriter),
}

impl ArchiveWriter {
    pub fn create(
        path: impl AsRef<Path>,
        format: ArchiveFormat,
        info: &TileInfo,
    ) -> Result<ArchiveWriter> {
        Ok(match format {
            ArchiveFormat::Pmtiles => ArchiveWriter::Pmtiles(PmtilesWriter::create(path, info)?),
            ArchiveFormat::Mbtiles => ArchiveWriter::Mbtiles(MbtilesWriter::create(path, info)?),
        })
    }

    /// Adds tile `z/x/y`, stored as given.
    pub fn add_tile(&mut self, z: u8, x: u32, y: u32, data: &[u8]) -> Result<()> {
        match self {
            ArchiveWriter::Pmtiles(w) => w.add_tile(z, x, y, data),
            ArchiveWriter::Mbtiles(w) => w.add_tile(z, x, y, data),
        }
    }

    pub fn set_info(&mut self, info: &TileInfo) {
        match self {
            ArchiveWriter::Pmtiles(w) => w.set_info(info),
            ArchiveWriter::Mbtiles(w) => w.set_info(info),
        }
    }

    /// Finishes the file and answers its size in bytes.
    pub fn finish(self) -> Result<u64> {
        match self {
            ArchiveWriter::Pmtiles(w) => w.finish().map(|s| s.file_bytes),
            ArchiveWriter::Mbtiles(w) => w.finish().map(|s| s.file_bytes),
        }
    }
}
