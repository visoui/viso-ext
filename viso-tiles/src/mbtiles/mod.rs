//! MBTiles archives: tiles in a SQLite database, rows counted from the
//! south as TMS does. Read straight from the file — through the tile
//! index, the de-duplicating `map`/`images` layout, or a scan when a file
//! has neither — and written as a fresh database.

mod sqlite;
mod write;

use std::collections::HashMap;
use std::fs::{self, File};
use std::io::{BufWriter, Read, Seek, SeekFrom, Write};
use std::path::{Path, PathBuf};
use std::sync::{Arc, OnceLock};

use viso_common::Reply;

use crate::codec::{self, Compression};
use crate::json::Json;
use crate::{Bounds, Center, Error, Result, TileFormat, TileInfo, TileSource, VectorLayer, run};

use sqlite::{Db, Value};
use write::{Field, IndexBuilder, Pager, TableBuilder, record, schema_cell};

/// An MBTiles archive, opened. Cheap to clone; clones share the file and
/// its page cache.
#[derive(Clone)]
pub struct Mbtiles {
    inner: Arc<Inner>,
}

struct Inner {
    db: Db,
    layout: Layout,
    info: TileInfo,
    metadata: Vec<(String, String)>,
    /// For a file without a tile index: every tile's rowid, read once.
    scanned: OnceLock<std::result::Result<RowIds, String>>,
}

/// Rowids by zoom, column and row.
type RowIds = HashMap<(i64, i64, i64), i64>;

/// Where a table's columns sit in its records.
#[derive(Clone, Copy)]
struct Columns<const N: usize> {
    at: [usize; N],
    /// The column that aliases the rowid, stored as NULL.
    rowid: Option<usize>,
}

enum Layout {
    /// A `tiles` table.
    Flat {
        root: u32,
        columns: Columns<4>,
        index: Option<Index>,
    },
    /// A `tiles` view over `map` (the grid) and `images` (the contents).
    Split {
        map_root: u32,
        map: Columns<4>,
        map_index: Option<Index>,
        images_root: u32,
        images: Columns<2>,
        images_index: Option<Index>,
    },
}

/// An index over a table: its root, and which key column comes where.
struct Index {
    root: u32,
    order: Vec<usize>,
}

fn find_columns<const N: usize>(
    object: &sqlite::SchemaObject,
    names: [&str; N],
) -> Option<Columns<N>> {
    let (columns, rowid) = object.columns();
    let mut at = [0usize; N];
    for (slot, name) in at.iter_mut().zip(names) {
        *slot = columns.iter().position(|c| c == name)?;
    }
    Some(Columns { at, rowid })
}

/// An index on `table` whose leading columns are `names`, in any order.
fn find_index(schema: &[sqlite::SchemaObject], table: &str, names: &[&str]) -> Option<Index> {
    schema
        .iter()
        .filter(|o| o.kind == "index" && o.table.eq_ignore_ascii_case(table) && o.root != 0)
        .find_map(|o| {
            let (columns, _) = o.columns();
            if columns.len() < names.len() {
                return None;
            }
            let order: Option<Vec<usize>> = columns[..names.len()]
                .iter()
                .map(|c| names.iter().position(|n| n == c))
                .collect();
            let order = order?;
            let mut seen = order.clone();
            seen.sort_unstable();
            seen.dedup();
            (seen.len() == names.len()).then_some(Index {
                root: o.root,
                order,
            })
        })
}

impl Mbtiles {
    /// Opens the archive at `path`, reading its schema and metadata on the
    /// crate's I/O threads.
    pub fn open(path: impl AsRef<Path>) -> Reply<Mbtiles> {
        let path = path.as_ref().to_owned();
        run::blocking(move || Mbtiles::open_blocking(&path))
    }

    /// Opens the archive at `path` on this thread: for tools and tests.
    pub fn open_blocking(path: impl AsRef<Path>) -> Result<Mbtiles> {
        let db = Db::open(path.as_ref())?;
        let schema = db.schema()?;
        let object = |kind: &str, name: &str| {
            schema
                .iter()
                .find(|o| o.kind == kind && o.name.eq_ignore_ascii_case(name))
        };
        const GRID: [&str; 3] = ["zoom_level", "tile_column", "tile_row"];
        let layout = if let Some(tiles) = object("table", "tiles") {
            Layout::Flat {
                root: tiles.root,
                columns: find_columns(
                    tiles,
                    ["zoom_level", "tile_column", "tile_row", "tile_data"],
                )
                .ok_or_else(|| Error::format("the tiles table lacks its columns"))?,
                index: find_index(&schema, "tiles", &GRID),
            }
        } else if let (Some(map), Some(images)) =
            (object("table", "map"), object("table", "images"))
        {
            Layout::Split {
                map_root: map.root,
                map: find_columns(map, ["zoom_level", "tile_column", "tile_row", "tile_id"])
                    .ok_or_else(|| Error::format("the map table lacks its columns"))?,
                map_index: find_index(&schema, "map", &GRID),
                images_root: images.root,
                images: find_columns(images, ["tile_id", "tile_data"])
                    .ok_or_else(|| Error::format("the images table lacks its columns"))?,
                images_index: find_index(&schema, "images", &["tile_id"]),
            }
        } else {
            return Err(Error::format("no tiles table"));
        };
        let mut metadata = Vec::new();
        if let Some(table) = object("table", "metadata")
            && let Some(columns) = find_columns(table, ["name", "value"])
        {
            db.scan_table(table.root, &mut |_, payload| {
                let values = db.record(payload)?;
                let text = |i: usize| match values.get(i) {
                    Some(Value::Text(s)) => Some(s.clone()),
                    Some(Value::Integer(v)) => Some(v.to_string()),
                    Some(Value::Real(v)) => Some(v.to_string()),
                    _ => None,
                };
                if let (Some(name), Some(value)) = (text(columns.at[0]), text(columns.at[1])) {
                    metadata.push((name, value));
                }
                Ok(true)
            })?;
        }
        let info = info_of(&metadata);
        Ok(Mbtiles {
            inner: Arc::new(Inner {
                db,
                layout,
                info,
                metadata,
                scanned: OnceLock::new(),
            }),
        })
    }

    pub fn info(&self) -> &TileInfo {
        &self.inner.info
    }

    /// The `metadata` table's rows, as stored.
    pub fn metadata(&self) -> &[(String, String)] {
        &self.inner.metadata
    }

    /// Tile `z/x/y` (rows counted from the north, as XYZ tiles are) as
    /// stored.
    pub fn raw_tile(&self, z: u8, x: u32, y: u32) -> Reply<Option<Vec<u8>>> {
        let this = self.clone();
        run::blocking(move || this.raw_tile_blocking(z, x, y))
    }

    /// Tile `z/x/y` unpacked: vector tiles leave their gzip behind.
    pub fn tile(&self, z: u8, x: u32, y: u32) -> Reply<Option<Vec<u8>>> {
        let this = self.clone();
        run::blocking(move || this.tile_blocking(z, x, y))
    }

    /// [`Mbtiles::tile`] on this thread: for tools, tests and benches.
    pub fn tile_blocking(&self, z: u8, x: u32, y: u32) -> Result<Option<Vec<u8>>> {
        match self.raw_tile_blocking(z, x, y)? {
            Some(data) => codec::decompress(data, Compression::Unknown).map(Some),
            None => Ok(None),
        }
    }

    /// [`Mbtiles::raw_tile`] on this thread.
    pub fn raw_tile_blocking(&self, z: u8, x: u32, y: u32) -> Result<Option<Vec<u8>>> {
        if z > 30 || x >= 1 << z || y >= 1 << z {
            return Ok(None);
        }
        let row = i64::from((1u32 << z) - 1 - y);
        let key = [i64::from(z), i64::from(x), row];
        let db = &self.inner.db;
        match &self.inner.layout {
            Layout::Flat {
                root,
                columns,
                index,
            } => {
                let Some(rowid) = self.rowid(*root, columns, index.as_ref(), key)? else {
                    return Ok(None);
                };
                let values = self.row(*root, rowid)?;
                Ok(column(values, columns, 3, rowid).and_then(Value::into_bytes))
            }
            Layout::Split {
                map_root,
                map,
                map_index,
                images_root,
                images,
                images_index,
            } => {
                let Some(rowid) = self.rowid(*map_root, map, map_index.as_ref(), key)? else {
                    return Ok(None);
                };
                let Some(tile_id) = column(self.row(*map_root, rowid)?, map, 3, rowid) else {
                    return Ok(None);
                };
                let image_rowid = match images_index {
                    Some(index) => {
                        match db.index_find(index.root, std::slice::from_ref(&tile_id))? {
                            Some(entry) => entry.last().and_then(Value::as_i64),
                            None => None,
                        }
                    }
                    None => {
                        let mut found = None;
                        db.scan_table(*images_root, &mut |rowid, payload| {
                            let values = db.record_prefix(payload, images.at[0] + 1)?;
                            if column(values, images, 0, rowid).as_ref() == Some(&tile_id) {
                                found = Some(rowid);
                                return Ok(false);
                            }
                            Ok(true)
                        })?;
                        found
                    }
                };
                let Some(image_rowid) = image_rowid else {
                    return Ok(None);
                };
                let values = self.row(*images_root, image_rowid)?;
                Ok(column(values, images, 1, image_rowid).and_then(Value::into_bytes))
            }
        }
    }

    fn row(&self, root: u32, rowid: i64) -> Result<Vec<Value>> {
        let db = &self.inner.db;
        let payload = db
            .table_row(root, rowid)?
            .ok_or_else(|| Error::format("an index points at a missing row"))?;
        db.record(&payload)
    }

    /// The rowid of the grid row `key` (zoom, column, TMS row).
    fn rowid(
        &self,
        root: u32,
        columns: &Columns<4>,
        index: Option<&Index>,
        key: [i64; 3],
    ) -> Result<Option<i64>> {
        let db = &self.inner.db;
        if let Some(index) = index {
            let probe: Vec<Value> = index
                .order
                .iter()
                .map(|&i| Value::Integer(key[i]))
                .collect();
            return Ok(db
                .index_find(index.root, &probe)?
                .and_then(|entry| entry.last().and_then(Value::as_i64)));
        }
        let scanned = self.inner.scanned.get_or_init(|| {
            let mut rows = HashMap::new();
            let last = columns.at[..3].iter().copied().max().unwrap_or(0) + 1;
            db.scan_table(root, &mut |rowid, payload| {
                let values = db.record_prefix(payload, last)?;
                let get =
                    |i: usize| column(values.clone(), columns, i, rowid).and_then(|v| v.as_i64());
                if let (Some(z), Some(x), Some(y)) = (get(0), get(1), get(2)) {
                    rows.insert((z, x, y), rowid);
                }
                Ok(true)
            })
            .map_err(|e| e.to_string())?;
            Ok(rows)
        });
        match scanned {
            Ok(rows) => Ok(rows.get(&(key[0], key[1], key[2])).copied()),
            Err(error) => Err(Error::format(error.clone())),
        }
    }

    /// Each tile as `(z, x, y)` in XYZ rows, in the order the file holds
    /// them, until `visit` answers `false`.
    pub fn for_each_tile_blocking(
        &self,
        visit: &mut dyn FnMut(u8, u32, u32, Vec<u8>) -> Result<bool>,
    ) -> Result<()> {
        let db = &self.inner.db;
        let (root, columns) = match &self.inner.layout {
            Layout::Flat { root, columns, .. } => (*root, *columns),
            Layout::Split { map_root, map, .. } => (*map_root, *map),
        };
        db.scan_table(root, &mut |rowid, payload| {
            let values = db.record_prefix(
                payload,
                columns.at[..3].iter().copied().max().unwrap_or(0) + 1,
            )?;
            let get =
                |i: usize| column(values.clone(), &columns, i, rowid).and_then(|v| v.as_i64());
            let (Some(z), Some(x), Some(row)) = (get(0), get(1), get(2)) else {
                return Ok(true);
            };
            if !(0..=30).contains(&z) || row < 0 || row >= 1 << z || x < 0 || x >= 1 << z {
                return Ok(true);
            }
            let (z, x) = (z as u8, x as u32);
            let y = (1u32 << z) - 1 - row as u32;
            match self.raw_tile_blocking(z, x, y)? {
                Some(data) => visit(z, x, y, data),
                None => Ok(true),
            }
        })
    }
}

/// Column `which` of a row, the rowid standing in for an alias column.
fn column<const N: usize>(
    mut values: Vec<Value>,
    columns: &Columns<N>,
    which: usize,
    rowid: i64,
) -> Option<Value> {
    let at = columns.at[which];
    if columns.rowid == Some(at) {
        return Some(Value::Integer(rowid));
    }
    if at < values.len() {
        Some(values.swap_remove(at))
    } else {
        None
    }
}

impl TileSource for Mbtiles {
    fn info(&self) -> &TileInfo {
        &self.inner.info
    }

    fn tile(&self, z: u8, x: u32, y: u32) -> Reply<Option<Vec<u8>>> {
        Mbtiles::tile(self, z, x, y)
    }

    fn raw_tile(&self, z: u8, x: u32, y: u32) -> Reply<Option<Vec<u8>>> {
        Mbtiles::raw_tile(self, z, x, y)
    }
}

fn info_of(metadata: &[(String, String)]) -> TileInfo {
    let mut info = TileInfo::default();
    let get = |key: &str| {
        metadata
            .iter()
            .find(|(k, _)| k == key)
            .map(|(_, v)| v.as_str())
    };
    if let Some(format) = get("format") {
        info.format = TileFormat::from_name(format);
    }
    info.tile_compression = if info.format.is_vector() {
        Compression::Unknown
    } else {
        Compression::None
    };
    let some = |v: Option<&str>| v.filter(|s| !s.is_empty()).map(str::to_owned);
    info.name = some(get("name"));
    info.description = some(get("description"));
    info.attribution = some(get("attribution"));
    info.version = some(get("version"));
    if let Some(z) = get("minzoom").and_then(|v| v.trim().parse::<f64>().ok()) {
        info.min_zoom = z.clamp(0.0, 30.0) as u8;
    }
    if let Some(z) = get("maxzoom").and_then(|v| v.trim().parse::<f64>().ok()) {
        info.max_zoom = z.clamp(0.0, 30.0) as u8;
    }
    info.bounds = get("bounds").and_then(Bounds::parse);
    if let Some(center) = get("center") {
        let v: Vec<f64> = center
            .split(',')
            .filter_map(|p| p.trim().parse().ok())
            .collect();
        if v.len() >= 2 {
            info.center = Some(Center {
                lon: v[0],
                lat: v[1],
                zoom: v.get(2).copied().unwrap_or(f64::from(info.min_zoom)),
            });
        }
    }
    if let Some(json) = get("json").and_then(|j| Json::parse(j).ok())
        && let Some(layers) = json.get("vector_layers")
    {
        info.vector_layers = VectorLayer::list_from_json(layers);
    }
    info
}

/// What a finished MBTiles file holds.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub struct MbtilesStats {
    pub tiles: u64,
    pub tile_bytes: u64,
    pub file_bytes: u64,
}

/// Writes an MBTiles file. Tiles may come in any order: their contents
/// wait in a spool file beside the output, and the database is laid out
/// at [`MbtilesWriter::finish`], tiles sorted by zoom, column and row, with
/// the conventional `tile_index` over them.
pub struct MbtilesWriter {
    path: PathBuf,
    spool_path: PathBuf,
    spool: BufWriter<File>,
    spool_len: u64,
    /// `(zoom, column, TMS row, spool offset, length)` per tile.
    tiles: Vec<(u8, u32, u32, u64, u32)>,
    info: TileInfo,
    extra: Vec<(String, String)>,
}

impl MbtilesWriter {
    /// Starts an archive at `path` described by `info`.
    pub fn create(path: impl AsRef<Path>, info: &TileInfo) -> Result<MbtilesWriter> {
        let path = path.as_ref().to_owned();
        let mut spool_path = path.clone().into_os_string();
        spool_path.push(".tiles.tmp");
        let spool_path = PathBuf::from(spool_path);
        Ok(MbtilesWriter {
            spool: BufWriter::with_capacity(1 << 20, File::create(&spool_path)?),
            path,
            spool_path,
            spool_len: 0,
            tiles: Vec::new(),
            info: info.clone(),
            extra: Vec::new(),
        })
    }

    /// Adds a `metadata` row beside the ones `info` gives.
    pub fn metadata(&mut self, name: &str, value: &str) {
        self.extra.retain(|(k, _)| k != name);
        self.extra.push((name.to_owned(), value.to_owned()));
    }

    /// Replaces the description the archive was created with.
    pub fn set_info(&mut self, info: &TileInfo) {
        self.info = info.clone();
    }

    /// Adds tile `z/x/y` (rows counted from the north), stored as given.
    pub fn add_tile(&mut self, z: u8, x: u32, y: u32, data: &[u8]) -> Result<()> {
        if z > 30 || x >= 1 << z || y >= 1 << z {
            return Err(Error::format(format!(
                "tile {z}/{x}/{y} is outside its zoom"
            )));
        }
        let length = u32::try_from(data.len()).map_err(|_| Error::format("tile over 4 GiB"))?;
        self.spool.write_all(data)?;
        self.tiles
            .push((z, x, (1u32 << z) - 1 - y, self.spool_len, length));
        self.spool_len += data.len() as u64;
        Ok(())
    }

    pub fn len(&self) -> usize {
        self.tiles.len()
    }

    pub fn is_empty(&self) -> bool {
        self.tiles.is_empty()
    }

    /// Lays out the database and removes the spool.
    pub fn finish(mut self) -> Result<MbtilesStats> {
        self.spool.flush()?;
        let mut tiles = std::mem::take(&mut self.tiles);
        tiles.sort_unstable_by_key(|t| (t.0, t.1, t.2));
        if let Some(w) = tiles
            .windows(2)
            .find(|w| (w[0].0, w[0].1, w[0].2) == (w[1].0, w[1].1, w[1].2))
        {
            return Err(Error::format(format!(
                "tile {}/{}/{} added twice",
                w[0].0, w[0].1, w[0].2
            )));
        }
        let mut pager = Pager::new(File::create(&self.path)?)?;
        let mut spool = File::open(&self.spool_path)?;

        let mut metadata = TableBuilder::new();
        for (rowid, (name, value)) in self.metadata_rows().iter().enumerate() {
            let payload = record(&[Field::Text(name), Field::Text(value)]);
            metadata.push(&mut pager, rowid as i64 + 1, &payload)?;
        }
        let metadata_root = metadata.finish(&mut pager)?;

        let mut table = TableBuilder::new();
        let mut index = IndexBuilder::new();
        let mut buf = Vec::new();
        let mut tile_bytes = 0u64;
        for (i, &(z, x, row, offset, length)) in tiles.iter().enumerate() {
            let rowid = i as i64 + 1;
            buf.resize(length as usize, 0);
            spool.seek(SeekFrom::Start(offset))?;
            spool.read_exact(&mut buf)?;
            tile_bytes += u64::from(length);
            let payload = record(&[
                Field::Integer(i64::from(z)),
                Field::Integer(i64::from(x)),
                Field::Integer(i64::from(row)),
                Field::Blob(&buf),
            ]);
            table.push(&mut pager, rowid, &payload)?;
            index.push(record(&[
                Field::Integer(i64::from(z)),
                Field::Integer(i64::from(x)),
                Field::Integer(i64::from(row)),
                Field::Integer(rowid),
            ]));
        }
        let tiles_root = table.finish(&mut pager)?;
        let index_root = index.finish(&mut pager)?;
        let schema = [
            schema_cell(
                1,
                "table",
                "metadata",
                "metadata",
                metadata_root,
                "CREATE TABLE metadata (name text, value text)",
            ),
            schema_cell(
                2,
                "table",
                "tiles",
                "tiles",
                tiles_root,
                "CREATE TABLE tiles (zoom_level integer, tile_column integer, tile_row integer, tile_data blob)",
            ),
            schema_cell(
                3,
                "index",
                "tile_index",
                "tiles",
                index_root,
                "CREATE UNIQUE INDEX tile_index on tiles (zoom_level, tile_column, tile_row)",
            ),
        ];
        let file_bytes = pager.finish(&schema)?;
        // Closed before it is removed, as Windows asks.
        #[cfg_attr(
            all(target_arch = "wasm32", target_os = "unknown"),
            allow(clippy::drop_non_drop)
        )]
        drop(spool);
        let _ = fs::remove_file(&self.spool_path);
        Ok(MbtilesStats {
            tiles: tiles.len() as u64,
            tile_bytes,
            file_bytes,
        })
    }

    fn metadata_rows(&self) -> Vec<(String, String)> {
        let info = &self.info;
        let mut rows: Vec<(String, String)> = Vec::new();
        let mut put = |k: &str, v: String| rows.push((k.to_owned(), v));
        put("name", info.name.clone().unwrap_or_default());
        put("format", info.format.name().to_owned());
        put("minzoom", info.min_zoom.to_string());
        put("maxzoom", info.max_zoom.to_string());
        if let Some(b) = info.bounds {
            put(
                "bounds",
                format!("{},{},{},{}", b.west, b.south, b.east, b.north),
            );
        }
        if let Some(c) = info.center {
            put("center", format!("{},{},{}", c.lon, c.lat, c.zoom));
        }
        for (key, value) in [
            ("description", &info.description),
            ("attribution", &info.attribution),
            ("version", &info.version),
        ] {
            if let Some(v) = value {
                put(key, v.clone());
            }
        }
        put(
            "type",
            if info.format.is_vector() {
                "baselayer"
            } else {
                "overlay"
            }
            .to_owned(),
        );
        if !info.vector_layers.is_empty() {
            let json = Json::Object(vec![(
                "vector_layers".into(),
                VectorLayer::list_to_json(&info.vector_layers),
            )]);
            put("json", json.to_text());
        }
        for (k, v) in &self.extra {
            rows.retain(|(key, _)| key != k);
            rows.push((k.clone(), v.clone()));
        }
        rows
    }
}

impl Drop for MbtilesWriter {
    fn drop(&mut self) {
        let _ = fs::remove_file(&self.spool_path);
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn temp(name: &str) -> PathBuf {
        let dir = std::env::temp_dir().join(format!("viso-tiles-mb-{}", std::process::id()));
        fs::create_dir_all(&dir).unwrap();
        dir.join(name)
    }

    #[test]
    fn a_written_archive_reads_back() {
        let path = temp("round.mbtiles");
        let info = TileInfo {
            format: TileFormat::Mvt,
            min_zoom: 0,
            max_zoom: 6,
            name: Some("round".into()),
            bounds: Some(Bounds {
                west: 7.4,
                south: 43.7,
                east: 7.5,
                north: 43.8,
            }),
            vector_layers: vec![VectorLayer {
                id: "streets".into(),
                fields: vec![("kind".into(), "String".into())],
                ..VectorLayer::default()
            }],
            ..TileInfo::default()
        };
        let mut writer = MbtilesWriter::create(&path, &info).unwrap();
        let mut expected = Vec::new();
        for z in (0..=6u8).rev() {
            let n = 1u32 << z;
            for x in 0..n {
                for y in (0..n).step_by(3) {
                    let data = if (x + y) % 7 == 0 {
                        // Big enough to overflow several pages.
                        vec![(x % 251) as u8; 20_000 + x as usize]
                    } else {
                        codec::gzip(format!("{z}/{x}/{y}").as_bytes(), 6)
                    };
                    writer.add_tile(z, x, y, &data).unwrap();
                    expected.push((z, x, y, data));
                }
            }
        }
        let stats = writer.finish().unwrap();
        assert_eq!(stats.tiles as usize, expected.len());

        let archive = Mbtiles::open_blocking(&path).unwrap();
        assert_eq!(archive.info().name.as_deref(), Some("round"));
        assert_eq!(archive.info().format, TileFormat::Mvt);
        assert_eq!(archive.info().vector_layers[0].id, "streets");
        assert_eq!(archive.info().bounds.unwrap().west, 7.4);
        for (z, x, y, data) in expected.iter().step_by(7) {
            assert_eq!(
                archive.raw_tile_blocking(*z, *x, *y).unwrap().as_ref(),
                Some(data)
            );
        }
        assert_eq!(archive.tile_blocking(6, 1, 0).unwrap().unwrap(), b"6/1/0");
        assert_eq!(archive.raw_tile_blocking(6, 1, 1).unwrap(), None);
        let mut count = 0;
        archive
            .for_each_tile_blocking(&mut |_, _, _, _| {
                count += 1;
                Ok(true)
            })
            .unwrap();
        assert_eq!(count, expected.len());
        fs::remove_file(path).unwrap();
    }
}
