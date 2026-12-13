//! Writing a PMTiles v3 archive: tiles in any order, identical contents
//! stored once, runs of equal neighbours folded into one entry, and leaf
//! directories split off when the root would not fit the first 16 KiB.

use std::collections::HashMap;
use std::collections::hash_map::RandomState;
use std::fs::{self, File};
use std::hash::BuildHasher;
use std::io::{BufWriter, Write};
use std::path::{Path, PathBuf};

use super::format::{Entry, HEAD_BYTES, HEADER_BYTES, Header, encode_directory};
use crate::codec::{self, Compression};
use crate::json::Json;
use crate::{Bounds, Center, Error, Result, TileInfo, tile_id};

/// What a finished archive holds.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub struct WriteStats {
    /// Tiles a lookup finds.
    pub addressed_tiles: u64,
    /// Directory entries pointing at tile data.
    pub tile_entries: u64,
    /// Distinct contents stored.
    pub tile_contents: u64,
    /// Leaf directories written.
    pub leaf_directories: u64,
    pub tile_bytes: u64,
    pub file_bytes: u64,
}

/// Writes a PMTiles archive. Tiles may come in any order; the archive is
/// marked clustered when they came in tile-id order, as a pipeline sorted
/// by [`tile_id`](crate::tile_id()) delivers them. Contents are stored
/// verbatim, compressed as [`TileInfo::tile_compression`] says.
pub struct PmtilesWriter {
    path: PathBuf,
    data_path: PathBuf,
    data: BufWriter<File>,
    data_len: u64,
    entries: Vec<Entry>,
    seen: HashMap<(u64, u64, u32), u64>,
    hashers: (RandomState, RandomState),
    last_id: Option<u64>,
    clustered: bool,
    info: TileInfo,
    extra: Vec<(String, Json)>,
}

impl PmtilesWriter {
    /// Starts an archive at `path` described by `info`: its format, tile
    /// compression, zooms, bounds, center and metadata fields.
    pub fn create(path: impl AsRef<Path>, info: &TileInfo) -> Result<PmtilesWriter> {
        let path = path.as_ref().to_owned();
        let mut data_path = path.clone().into_os_string();
        data_path.push(".tiles.tmp");
        let data_path = PathBuf::from(data_path);
        let data = BufWriter::with_capacity(1 << 20, File::create(&data_path)?);
        Ok(PmtilesWriter {
            path,
            data_path,
            data,
            data_len: 0,
            entries: Vec::new(),
            seen: HashMap::new(),
            hashers: (RandomState::new(), RandomState::new()),
            last_id: None,
            clustered: true,
            info: info.clone(),
            extra: Vec::new(),
        })
    }

    /// Adds a top-level field to the archive's JSON metadata, beside the
    /// ones `info` gives.
    pub fn metadata(&mut self, key: &str, value_json: &str) -> Result<()> {
        let value = Json::parse(value_json).map_err(Error::format)?;
        self.extra.retain(|(k, _)| k != key);
        self.extra.push((key.to_owned(), value));
        Ok(())
    }

    /// Replaces the description the archive was created with, as a
    /// pipeline learns its layers and bounds only at the end.
    pub fn set_info(&mut self, info: &TileInfo) {
        self.info = info.clone();
    }

    /// Adds tile `z/x/y`, stored as given.
    pub fn add_tile(&mut self, z: u8, x: u32, y: u32, data: &[u8]) -> Result<()> {
        let id = tile_id::tile_id(z, x, y)
            .ok_or_else(|| Error::format(format!("tile {z}/{x}/{y} is outside its zoom")))?;
        self.add_tile_id(id, data)
    }

    /// Adds the tile with PMTiles id `id`, stored as given. An empty tile
    /// is left out.
    pub fn add_tile_id(&mut self, id: u64, data: &[u8]) -> Result<()> {
        if data.is_empty() {
            return Ok(());
        }
        if let Some(last) = self.last_id {
            if id == last {
                return Err(Error::format(format!("tile id {id} added twice")));
            }
            if id < last {
                self.clustered = false;
            }
        }
        self.last_id = Some(id);
        let length = u32::try_from(data.len()).map_err(|_| Error::format("tile over 4 GiB"))?;
        let key = (
            self.hashers.0.hash_one(data),
            self.hashers.1.hash_one(data),
            length,
        );
        let offset = match self.seen.get(&key) {
            Some(&offset) => offset,
            None => {
                let offset = self.data_len;
                self.data.write_all(data)?;
                self.data_len += data.len() as u64;
                self.seen.insert(key, offset);
                offset
            }
        };
        // A run of equal neighbours shares one entry.
        if let Some(last) = self.entries.last_mut()
            && last.offset == offset
            && last.length == length
            && last.tile_id + u64::from(last.run_length) == id
        {
            last.run_length += 1;
            return Ok(());
        }
        self.entries.push(Entry {
            tile_id: id,
            offset,
            length,
            run_length: 1,
        });
        Ok(())
    }

    /// Tiles added so far.
    pub fn len(&self) -> usize {
        self.entries.len()
    }

    pub fn is_empty(&self) -> bool {
        self.entries.is_empty()
    }

    /// Writes the directories, metadata and header, and moves the tile data
    /// in behind them.
    pub fn finish(mut self) -> Result<WriteStats> {
        self.data.flush()?;
        let mut entries = std::mem::take(&mut self.entries);
        if !self.clustered {
            entries.sort_unstable_by_key(|e| e.tile_id);
            entries = fold_runs(entries);
        }
        let addressed: u64 = entries.iter().map(|e| u64::from(e.run_length)).sum();
        let (root, leaves, leaf_count) = directories(&entries)?;
        let metadata = codec::gzip(self.metadata_json().as_bytes(), 9);

        let root_offset = HEADER_BYTES as u64;
        let metadata_offset = root_offset + root.len() as u64;
        let leaf_offset = metadata_offset + metadata.len() as u64;
        let data_offset = leaf_offset + leaves.len() as u64;
        let info = &self.info;
        let bounds = info.bounds.unwrap_or(Bounds::WORLD);
        let center = info.center.unwrap_or(Center {
            lon: (bounds.west + bounds.east) / 2.0,
            lat: (bounds.south + bounds.north) / 2.0,
            zoom: f64::from(info.min_zoom),
        });
        let header = Header {
            root_dir_offset: root_offset,
            root_dir_length: root.len() as u64,
            metadata_offset,
            metadata_length: metadata.len() as u64,
            leaf_dirs_offset: leaf_offset,
            leaf_dirs_length: leaves.len() as u64,
            tile_data_offset: data_offset,
            tile_data_length: self.data_len,
            addressed_tiles: addressed,
            tile_entries: entries.len() as u64,
            tile_contents: self.seen.len() as u64,
            clustered: self.clustered,
            internal_compression: Compression::Gzip,
            tile_compression: match info.tile_compression {
                Compression::Unknown if info.format.is_vector() => Compression::Gzip,
                Compression::Unknown => Compression::None,
                other => other,
            },
            tile_type: info.format.clone(),
            min_zoom: info.min_zoom,
            max_zoom: info.max_zoom,
            bounds,
            center,
        };

        let mut out = BufWriter::with_capacity(1 << 20, File::create(&self.path)?);
        out.write_all(&header.encode())?;
        out.write_all(&root)?;
        out.write_all(&metadata)?;
        out.write_all(&leaves)?;
        let mut data = File::open(&self.data_path)?;
        std::io::copy(&mut data, &mut out)?;
        out.flush()?;
        #[cfg_attr(
            all(target_arch = "wasm32", target_os = "unknown"),
            allow(clippy::drop_non_drop)
        )]
        drop(data);
        let _ = fs::remove_file(&self.data_path);
        Ok(WriteStats {
            addressed_tiles: addressed,
            tile_entries: entries.len() as u64,
            tile_contents: self.seen.len() as u64,
            leaf_directories: leaf_count,
            tile_bytes: self.data_len,
            file_bytes: data_offset + self.data_len,
        })
    }

    fn metadata_json(&self) -> String {
        let mut json = self.info.to_json();
        if let Json::Object(pairs) = &mut json {
            // The header holds these.
            pairs.retain(|(k, _)| {
                !matches!(k.as_str(), "minzoom" | "maxzoom" | "bounds" | "center")
            });
            for (key, value) in &self.extra {
                pairs.retain(|(k, _)| k != key);
                pairs.push((key.clone(), value.clone()));
            }
        }
        json.to_text()
    }
}

impl Drop for PmtilesWriter {
    fn drop(&mut self) {
        let _ = fs::remove_file(&self.data_path);
    }
}

fn fold_runs(entries: Vec<Entry>) -> Vec<Entry> {
    let mut out: Vec<Entry> = Vec::with_capacity(entries.len());
    for entry in entries {
        if let Some(last) = out.last_mut()
            && last.offset == entry.offset
            && last.length == entry.length
            && last.tile_id + u64::from(last.run_length) == entry.tile_id
        {
            last.run_length += entry.run_length;
            continue;
        }
        out.push(entry);
    }
    out
}

/// The compressed root directory, the leaf directories behind it and how
/// many leaves there are: everything in the root while it fits the first
/// 16 KiB with the header, else leaves grown until the root does.
fn directories(entries: &[Entry]) -> Result<(Vec<u8>, Vec<u8>, u64)> {
    let limit = HEAD_BYTES - HEADER_BYTES;
    let root = codec::gzip(&encode_directory(entries), 9);
    if root.len() <= limit {
        return Ok((root, Vec::new(), 0));
    }
    let mut leaf_size = 4096usize.max(entries.len() / 3500);
    loop {
        let mut leaves = Vec::new();
        let mut root_entries = Vec::new();
        for chunk in entries.chunks(leaf_size) {
            let leaf = codec::gzip(&encode_directory(chunk), 9);
            root_entries.push(Entry {
                tile_id: chunk[0].tile_id,
                offset: leaves.len() as u64,
                length: leaf.len() as u32,
                run_length: 0,
            });
            leaves.extend_from_slice(&leaf);
        }
        let root = codec::gzip(&encode_directory(&root_entries), 9);
        if root.len() <= limit {
            return Ok((root, leaves, root_entries.len() as u64));
        }
        leaf_size = leaf_size + leaf_size / 5;
    }
}

#[cfg(all(test, not(all(target_arch = "wasm32", target_os = "unknown"))))]
mod tests {
    use super::*;
    use crate::pmtiles::Pmtiles;
    use crate::{TileFormat, TileSource};

    fn temp(name: &str) -> PathBuf {
        let dir = std::env::temp_dir().join(format!("viso-tiles-{}", std::process::id()));
        fs::create_dir_all(&dir).unwrap();
        dir.join(name)
    }

    fn info() -> TileInfo {
        TileInfo {
            format: TileFormat::Mvt,
            tile_compression: Compression::Gzip,
            min_zoom: 0,
            max_zoom: 8,
            name: Some("test".into()),
            ..TileInfo::default()
        }
    }

    #[test]
    fn an_archive_round_trips_with_runs_and_duplicates() {
        let path = temp("round.pmtiles");
        let mut writer = PmtilesWriter::create(&path, &info()).unwrap();
        let ocean = codec::gzip(b"ocean", 6);
        for z in 0..=4u8 {
            let n = 1u32 << z;
            for id in tile_id::tile_id(z, 0, 0).unwrap()
                ..tile_id::tile_id(z, 0, 0).unwrap() + u64::from(n * n)
            {
                let (_, x, y) = tile_id::tile_coord(id);
                if x % 3 == 0 {
                    writer.add_tile_id(id, &ocean).unwrap();
                } else {
                    writer
                        .add_tile_id(id, &codec::gzip(format!("{z}/{x}/{y}").as_bytes(), 6))
                        .unwrap();
                }
            }
        }
        writer
            .metadata(
                "vector_layers",
                r#"[{"id":"water","fields":{"kind":"String"}}]"#,
            )
            .unwrap();
        let stats = writer.finish().unwrap();
        assert_eq!(stats.addressed_tiles, 1 + 4 + 16 + 64 + 256);
        assert!(stats.tile_entries < stats.addressed_tiles);

        let archive = Pmtiles::open_blocking(&path).unwrap();
        assert!(archive.header().clustered);
        assert_eq!(archive.info().name.as_deref(), Some("test"));
        assert_eq!(archive.info().vector_layers[0].id, "water");
        assert_eq!(archive.tile_blocking(4, 1, 7).unwrap().unwrap(), b"4/1/7");
        assert_eq!(archive.tile_blocking(4, 3, 7).unwrap().unwrap(), b"ocean");
        assert_eq!(archive.tile_blocking(5, 0, 0).unwrap(), None);
        let reply = TileSource::tile(&archive, 2, 1, 1);
        assert_eq!(crate::run::block_on(reply).unwrap().unwrap(), b"2/1/1");
        fs::remove_file(path).unwrap();
    }

    #[test]
    fn a_big_archive_splits_into_leaves() {
        let path = temp("leaves.pmtiles");
        let mut writer = PmtilesWriter::create(&path, &info()).unwrap();
        // Out of order: every other tile first.
        let ids: Vec<u64> = (0..60_000u64).map(|i| 1000 + i * 2).collect();
        for &id in ids.iter().rev() {
            writer.add_tile_id(id, &id.to_le_bytes()).unwrap();
        }
        let stats = writer.finish().unwrap();
        assert!(stats.leaf_directories > 1);
        let archive = Pmtiles::open_blocking(&path).unwrap();
        assert!(!archive.header().clustered);
        for &id in ids.iter().step_by(997) {
            let (z, x, y) = tile_id::tile_coord(id);
            assert_eq!(
                archive.raw_tile_blocking(z, x, y).unwrap().unwrap(),
                id.to_le_bytes()
            );
            let (z, x, y) = tile_id::tile_coord(id + 1);
            assert_eq!(archive.raw_tile_blocking(z, x, y).unwrap(), None);
        }
        assert_eq!(archive.entries_blocking().unwrap().len(), ids.len());
        fs::remove_file(path).unwrap();
    }
}
