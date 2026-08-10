//! PMTiles v3 archives: one file of tiles found through a header and a
//! tree of compressed directories, read from a local file, from bytes in
//! memory, or over HTTP with range requests.

mod format;
mod writer;

pub use format::{Entry, Header};
pub use writer::{PmtilesWriter, WriteStats};

use std::path::Path;
use std::sync::{Arc, Mutex, RwLock};

use viso_common::Reply;
use viso_net::Client;

use crate::codec;
use crate::file::ReadAt;
use crate::json::Json;
use crate::lru::Lru;
use crate::run;
use crate::{Error, Result, TileInfo, TileSource, tile_id};

use format::{HEAD_BYTES, decode_directory, find_entry};

/// Bytes of decoded leaf directories a reader keeps, unless told: some 80
/// leaves of 4096 entries.
const LEAF_CACHE: usize = 8 << 20;
/// Directories nest no deeper than this in a well-formed archive.
const MAX_DEPTH: usize = 4;

/// A PMTiles archive, opened. Cheap to clone; every clone reads the same
/// archive and shares its directory cache.
///
/// Lookups never block the caller: [`Pmtiles::tile`] reads a local file on
/// the crate's I/O threads and a remote one through `viso-net`, and answers
/// with a [`Reply`].
#[derive(Clone)]
pub struct Pmtiles {
    inner: Arc<Inner>,
}

struct Inner {
    state: RwLock<Arc<State>>,
    info: TileInfo,
    leaves: Mutex<Lru<u64, Arc<Vec<Entry>>>>,
    backend: Backend,
}

/// What a reader learns at open: refreshed if a remote archive changes.
struct State {
    header: Header,
    root: Arc<Vec<Entry>>,
    metadata: String,
}

enum Backend {
    File(ReadAt),
    Bytes(Arc<[u8]>),
    Http(Http),
}

struct Http {
    client: Client,
    url: String,
    etag: Mutex<Option<String>>,
}

impl std::fmt::Debug for Pmtiles {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("Pmtiles")
            .field("header", &self.header())
            .finish_non_exhaustive()
    }
}

impl Pmtiles {
    /// Opens the archive at `path`, reading its header on the crate's I/O
    /// threads.
    pub fn open(path: impl AsRef<Path>) -> Reply<Pmtiles> {
        let path = path.as_ref().to_owned();
        run::blocking(move || Pmtiles::open_blocking(&path))
    }

    /// Opens the archive at `path` on this thread: for tools and tests.
    pub fn open_blocking(path: impl AsRef<Path>) -> Result<Pmtiles> {
        let file = ReadAt::open(path.as_ref())?;
        Pmtiles::start_now(Backend::File(file))
    }

    /// An archive held in memory, as an app bundles or downloads one whole.
    pub fn from_bytes(bytes: impl Into<Arc<[u8]>>) -> Result<Pmtiles> {
        Pmtiles::start_now(Backend::Bytes(bytes.into()))
    }

    /// Opens the archive at `url`, which the server answers with range
    /// requests; every read goes through `client`.
    pub fn open_url(client: &Client, url: impl Into<String>) -> Reply<Pmtiles> {
        let backend = Backend::Http(Http {
            client: client.clone(),
            url: url.into(),
            etag: Mutex::new(None),
        });
        run::spawn(Pmtiles::start(backend))
    }

    fn start_now(backend: Backend) -> Result<Pmtiles> {
        immediate(Pmtiles::start(backend))
    }

    async fn start(backend: Backend) -> Result<Pmtiles> {
        let state = load_state(&backend).await?;
        let info = info_of(&state.header, &state.metadata);
        Ok(Pmtiles {
            inner: Arc::new(Inner {
                state: RwLock::new(Arc::new(state)),
                info,
                leaves: Mutex::new(Lru::new(LEAF_CACHE)),
                backend,
            }),
        })
    }

    fn state(&self) -> Arc<State> {
        self.inner
            .state
            .read()
            .unwrap_or_else(|e| e.into_inner())
            .clone()
    }

    /// The archive's header.
    pub fn header(&self) -> Header {
        self.state().header.clone()
    }

    /// The archive's JSON metadata, as stored.
    pub fn metadata(&self) -> String {
        self.state().metadata.clone()
    }

    pub fn info(&self) -> &TileInfo {
        &self.inner.info
    }

    /// Sets how many bytes of decoded leaf directories the reader keeps;
    /// 8 MiB unless set. Every clone shares the cache.
    pub fn set_cache_bytes(&self, bytes: usize) {
        self.inner
            .leaves
            .lock()
            .unwrap_or_else(|e| e.into_inner())
            .set_budget(bytes);
    }

    /// Tile `z/x/y` as stored, compressed as
    /// [`TileInfo::tile_compression`] says.
    pub fn raw_tile(&self, z: u8, x: u32, y: u32) -> Reply<Option<Vec<u8>>> {
        self.lookup(z, x, y, false)
    }

    /// Tile `z/x/y` unpacked: protobuf for vector tiles, image bytes for
    /// raster ones. `None` where the archive has no such tile.
    pub fn tile(&self, z: u8, x: u32, y: u32) -> Reply<Option<Vec<u8>>> {
        self.lookup(z, x, y, true)
    }

    fn lookup(&self, z: u8, x: u32, y: u32, unpack: bool) -> Reply<Option<Vec<u8>>> {
        let this = self.clone();
        match self.inner.backend {
            Backend::Http(_) => run::spawn(async move { this.read_tile(z, x, y, unpack).await }),
            _ => run::blocking(move || immediate(this.read_tile(z, x, y, unpack))),
        }
    }

    /// [`Pmtiles::tile`] on this thread, for a local or in-memory archive:
    /// for tools, tests and benches.
    pub fn tile_blocking(&self, z: u8, x: u32, y: u32) -> Result<Option<Vec<u8>>> {
        self.read_blocking(z, x, y, true)
    }

    /// [`Pmtiles::raw_tile`] on this thread, for a local or in-memory archive.
    pub fn raw_tile_blocking(&self, z: u8, x: u32, y: u32) -> Result<Option<Vec<u8>>> {
        self.read_blocking(z, x, y, false)
    }

    fn read_blocking(&self, z: u8, x: u32, y: u32, unpack: bool) -> Result<Option<Vec<u8>>> {
        match self.inner.backend {
            Backend::Http(_) => Err(Error::Unsupported(
                "blocking reads of a remote archive".into(),
            )),
            _ => immediate(self.read_tile(z, x, y, unpack)),
        }
    }

    async fn read_tile(&self, z: u8, x: u32, y: u32, unpack: bool) -> Result<Option<Vec<u8>>> {
        let Some(id) = tile_id::tile_id(z, x, y) else {
            return Ok(None);
        };
        let mut retried = false;
        loop {
            match self.find_and_read(id).await {
                Err(Error::Format(what)) if what == CHANGED && !retried => {
                    retried = true;
                    self.reload().await?;
                }
                Ok(Some(data)) if unpack => {
                    return codec::decompress(data, self.inner.info.tile_compression).map(Some);
                }
                other => return other,
            }
        }
    }

    async fn find_and_read(&self, id: u64) -> Result<Option<Vec<u8>>> {
        let state = self.state();
        let Some((offset, length)) = self.find(&state, id).await? else {
            return Ok(None);
        };
        read(
            &self.inner.backend,
            state.header.tile_data_offset + offset,
            length,
        )
        .await
        .map(Some)
    }

    /// Where the content of tile `id` lies within the tile data.
    async fn find(&self, state: &State, id: u64) -> Result<Option<(u64, u64)>> {
        let mut dir = state.root.clone();
        for _ in 0..MAX_DEPTH {
            let Some(entry) = find_entry(&dir, id) else {
                return Ok(None);
            };
            if entry.run_length > 0 {
                return Ok(Some((entry.offset, u64::from(entry.length))));
            }
            dir = self
                .leaf(state, entry.offset, u64::from(entry.length))
                .await?;
        }
        Err(Error::format("directories nest too deep"))
    }

    async fn leaf(&self, state: &State, offset: u64, length: u64) -> Result<Arc<Vec<Entry>>> {
        let key = state.header.leaf_dirs_offset + offset;
        let cached = self
            .inner
            .leaves
            .lock()
            .unwrap_or_else(|e| e.into_inner())
            .get(&key);
        if let Some(dir) = cached {
            return Ok(dir);
        }
        let bytes = read(&self.inner.backend, key, length).await?;
        let dir = Arc::new(decode_directory(&codec::decompress(
            bytes,
            state.header.internal_compression,
        )?)?);
        self.inner
            .leaves
            .lock()
            .unwrap_or_else(|e| e.into_inner())
            .insert(key, dir.clone(), dir.len() * std::mem::size_of::<Entry>());
        Ok(dir)
    }

    /// Reads the header again after a remote archive changed under us.
    async fn reload(&self) -> Result<()> {
        if let Backend::Http(http) = &self.inner.backend {
            *http.etag.lock().unwrap_or_else(|e| e.into_inner()) = None;
        }
        let state = load_state(&self.inner.backend).await?;
        self.inner
            .leaves
            .lock()
            .unwrap_or_else(|e| e.into_inner())
            .clear();
        *self.inner.state.write().unwrap_or_else(|e| e.into_inner()) = Arc::new(state);
        Ok(())
    }

    /// Every directory entry pointing at tile data, in tile-id order, for a
    /// local or in-memory archive.
    pub fn entries_blocking(&self) -> Result<Vec<Entry>> {
        if let Backend::Http(_) = self.inner.backend {
            return Err(Error::Unsupported("listing a remote archive".into()));
        }
        let state = self.state();
        let mut out = Vec::new();
        let mut stack: Vec<(Arc<Vec<Entry>>, usize)> = vec![(state.root.clone(), 0)];
        while let Some((dir, depth)) = stack.pop() {
            for entry in dir.iter().rev() {
                if entry.run_length > 0 {
                    out.push(*entry);
                } else if depth + 1 < MAX_DEPTH {
                    let leaf = immediate(self.leaf(&state, entry.offset, u64::from(entry.length)))?;
                    stack.push((leaf, depth + 1));
                } else {
                    return Err(Error::format("directories nest too deep"));
                }
            }
        }
        out.sort_unstable_by_key(|e| e.tile_id);
        Ok(out)
    }

    /// The content one entry points at, as stored, for a local or
    /// in-memory archive.
    pub fn read_entry_blocking(&self, entry: &Entry) -> Result<Vec<u8>> {
        if let Backend::Http(_) = self.inner.backend {
            return Err(Error::Unsupported(
                "blocking reads of a remote archive".into(),
            ));
        }
        let offset = self.state().header.tile_data_offset + entry.offset;
        immediate(read(&self.inner.backend, offset, u64::from(entry.length)))
    }
}

impl TileSource for Pmtiles {
    fn info(&self) -> &TileInfo {
        &self.inner.info
    }

    fn tile(&self, z: u8, x: u32, y: u32) -> Reply<Option<Vec<u8>>> {
        Pmtiles::tile(self, z, x, y)
    }

    fn raw_tile(&self, z: u8, x: u32, y: u32) -> Reply<Option<Vec<u8>>> {
        Pmtiles::raw_tile(self, z, x, y)
    }
}

const CHANGED: &str = "the remote archive changed";

async fn load_state(backend: &Backend) -> Result<State> {
    let total = match backend {
        Backend::File(file) => Some(file.len()),
        Backend::Bytes(bytes) => Some(bytes.len() as u64),
        Backend::Http(_) => None,
    };
    let head_len = total.map_or(HEAD_BYTES as u64, |t| t.min(HEAD_BYTES as u64));
    let head = read(backend, 0, head_len).await?;
    let header = Header::decode(&head)?;
    let root_end = header.root_dir_offset + header.root_dir_length;
    let root_bytes = if root_end <= head.len() as u64 {
        head[header.root_dir_offset as usize..root_end as usize].to_vec()
    } else {
        read(backend, header.root_dir_offset, header.root_dir_length).await?
    };
    let root = decode_directory(&codec::decompress(root_bytes, header.internal_compression)?)?;
    let metadata = if header.metadata_length == 0 {
        String::new()
    } else {
        let bytes = read(backend, header.metadata_offset, header.metadata_length).await?;
        String::from_utf8(codec::decompress(bytes, header.internal_compression)?)
            .map_err(|_| Error::format("metadata is not UTF-8"))?
    };
    Ok(State {
        header,
        root: Arc::new(root),
        metadata,
    })
}

fn info_of(header: &Header, metadata: &str) -> TileInfo {
    let mut info = TileInfo {
        format: header.tile_type.clone(),
        tile_compression: header.tile_compression,
        min_zoom: header.min_zoom,
        max_zoom: header.max_zoom,
        bounds: Some(header.bounds),
        center: Some(header.center),
        ..TileInfo::default()
    };
    if let Ok(json) = Json::parse(metadata) {
        let format = info.format.clone();
        info.merge_json(&json);
        // The header names the format; metadata only describes it.
        info.format = format;
        info.min_zoom = header.min_zoom;
        info.max_zoom = header.max_zoom;
        info.bounds = Some(header.bounds);
        info.center = Some(header.center);
    }
    info
}

/// `length` bytes from `offset` of the archive.
async fn read(backend: &Backend, offset: u64, length: u64) -> Result<Vec<u8>> {
    match backend {
        Backend::File(file) => {
            if offset + length > file.len() {
                return Err(Error::format("a directory points past the end of the file"));
            }
            Ok(file.read_vec(offset, length as usize)?)
        }
        Backend::Bytes(bytes) => bytes
            .get(offset as usize..(offset + length) as usize)
            .map(<[u8]>::to_vec)
            .ok_or_else(|| Error::format("a directory points past the end of the archive")),
        Backend::Http(http) => http.read(offset, length).await,
    }
}

impl Http {
    async fn read(&self, offset: u64, length: u64) -> Result<Vec<u8>> {
        if length == 0 {
            return Ok(Vec::new());
        }
        let range = format!("bytes={}-{}", offset, offset + length - 1);
        let response = self
            .client
            .get(&self.url)
            .header("Range", range)
            .send()
            .await?;
        let status = response.status();
        let etag = response.header("etag").map(str::to_owned);
        if let Some(etag) = etag {
            let mut known = self.etag.lock().unwrap_or_else(|e| e.into_inner());
            match known.as_deref() {
                None => *known = Some(etag),
                Some(seen) if seen != etag => return Err(Error::format(CHANGED)),
                _ => {}
            }
        }
        let body = response.bytes().await?;
        match status {
            206 if body.len() as u64 >= length => {
                let mut body = body;
                body.truncate(length as usize);
                Ok(body)
            }
            // A server without range support sends the whole file.
            200 if body.len() as u64 >= offset + length => {
                Ok(body[offset as usize..(offset + length) as usize].to_vec())
            }
            200 if offset == 0 => Ok(body),
            _ => Err(Error::format(format!(
                "the server answered {status} with {} bytes for {length} at {offset}",
                body.len()
            ))),
        }
    }
}

/// Runs a lookup over a local file or bytes, whose reads never wait.
pub(crate) fn immediate<T>(future: impl std::future::Future<Output = T>) -> T {
    use std::task::{Context, Poll, Waker};
    let mut future = std::pin::pin!(future);
    match future
        .as_mut()
        .poll(&mut Context::from_waker(Waker::noop()))
    {
        Poll::Ready(value) => value,
        Poll::Pending => unreachable!("a local read waited"),
    }
}

// Read back through the blocking runner, which the web has not.
#[cfg(all(test, not(all(target_arch = "wasm32", target_os = "unknown"))))]
mod tests {
    use super::*;
    use crate::{Bounds, Center, Compression, TileFormat};

    fn brotli(data: &[u8]) -> Vec<u8> {
        let mut out = Vec::new();
        brotli::BrotliCompress(
            &mut &data[..],
            &mut out,
            &brotli::enc::BrotliEncoderParams::default(),
        )
        .unwrap();
        out
    }

    fn zstd(data: &[u8]) -> Vec<u8> {
        ruzstd::encoding::compress_to_vec(data, ruzstd::encoding::CompressionLevel::Fastest)
    }

    /// An archive of three tiles, its directory and metadata packed one
    /// way and its tiles another.
    fn archive(internal: Compression, tiles: Compression) -> Vec<u8> {
        let pack = |c: Compression, data: &[u8]| match c {
            Compression::Brotli => brotli(data),
            Compression::Zstd => zstd(data),
            _ => data.to_vec(),
        };
        let mut data = Vec::new();
        let mut entries = Vec::new();
        for (z, x, y) in [(0, 0, 0), (1, 0, 1), (1, 1, 1)] {
            let body = pack(tiles, format!("tile {z}/{x}/{y} ").repeat(30).as_bytes());
            entries.push(Entry {
                tile_id: crate::tile_id(z, x, y).unwrap(),
                offset: data.len() as u64,
                length: body.len() as u32,
                run_length: 1,
            });
            data.extend_from_slice(&body);
        }
        let root = pack(internal, &format::encode_directory(&entries));
        let metadata = pack(internal, br#"{"name":"packed","vector_layers":[]}"#);
        let at = format::HEADER_BYTES as u64;
        let header = Header {
            root_dir_offset: at,
            root_dir_length: root.len() as u64,
            metadata_offset: at + root.len() as u64,
            metadata_length: metadata.len() as u64,
            leaf_dirs_offset: at + (root.len() + metadata.len()) as u64,
            leaf_dirs_length: 0,
            tile_data_offset: at + (root.len() + metadata.len()) as u64,
            tile_data_length: data.len() as u64,
            addressed_tiles: 3,
            tile_entries: 3,
            tile_contents: 3,
            clustered: true,
            internal_compression: internal,
            tile_compression: tiles,
            tile_type: TileFormat::Mvt,
            min_zoom: 0,
            max_zoom: 1,
            bounds: Bounds::WORLD,
            center: Center {
                lon: 0.0,
                lat: 0.0,
                zoom: 0.0,
            },
        };
        let mut file = header.encode().to_vec();
        file.extend_from_slice(&root);
        file.extend_from_slice(&metadata);
        file.extend_from_slice(&data);
        file
    }

    #[test]
    fn brotli_and_zstd_archives_read() {
        for (internal, tiles) in [
            (Compression::Zstd, Compression::Brotli),
            (Compression::Brotli, Compression::Zstd),
        ] {
            let map = Pmtiles::from_bytes(archive(internal, tiles)).unwrap();
            assert_eq!(map.info().tile_compression, tiles);
            assert_eq!(map.info().name.as_deref(), Some("packed"));
            let tile = crate::block_on(map.tile(1, 1, 1)).unwrap().unwrap();
            assert_eq!(tile, "tile 1/1/1 ".repeat(30).as_bytes());
            assert_eq!(crate::block_on(map.tile(1, 0, 0)).unwrap(), None);
        }
    }
}
