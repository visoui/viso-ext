//! Offline regions: every tile of a box over a zoom range, fetched from a
//! source into a PMTiles or MBTiles file. Tiles land in a journal beside
//! the output as they arrive, so a download stopped by a cancel, a crash
//! or a lost network picks up where it was; the archive is written once
//! all of them are in.

use std::future::Future;
use std::path::{Path, PathBuf};
use std::pin::Pin;
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::{Arc, Mutex};
use std::task::{Context, Poll};

use viso_common::{Reply, ServiceResult};

use crate::{Bounds, TileRange, TileSource};

/// The archive a download or a build writes.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub enum ArchiveFormat {
    #[default]
    Pmtiles,
    Mbtiles,
}

impl ArchiveFormat {
    /// The format a file name's extension names: `.mbtiles`, else PMTiles.
    pub fn from_path(path: impl AsRef<Path>) -> ArchiveFormat {
        match path.as_ref().extension().and_then(|e| e.to_str()) {
            Some(ext) if ext.eq_ignore_ascii_case("mbtiles") => ArchiveFormat::Mbtiles,
            _ => ArchiveFormat::Pmtiles,
        }
    }
}

/// A box and the zooms to fetch it at.
#[derive(Clone, Copy, Debug, PartialEq)]
pub struct Region {
    pub bounds: Bounds,
    pub min_zoom: u8,
    pub max_zoom: u8,
}

impl Region {
    /// The tile ranges, zoom by zoom.
    pub fn ranges(&self) -> impl Iterator<Item = TileRange> + use<> {
        let region = *self;
        (region.min_zoom..=region.max_zoom).map(move |z| TileRange::covering(&region.bounds, z))
    }

    /// How many tiles the region covers.
    pub fn tile_count(&self) -> u64 {
        self.ranges().map(|r| r.count()).sum()
    }

    /// Each tile, zoom by zoom, row by row.
    pub fn tiles(&self) -> impl Iterator<Item = (u8, u32, u32)> + use<> {
        self.ranges()
            .flat_map(|range| range.iter().map(move |(x, y)| (range.z, x, y)))
    }
}

/// How far a download has come.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub struct DownloadProgress {
    /// Tiles settled: fetched, or known to be missing.
    pub done: u64,
    pub total: u64,
    /// Bytes of tile data fetched.
    pub bytes: u64,
    /// Tiles the source does not have.
    pub missing: u64,
    /// Tiles that failed after every retry, left for a later start.
    pub failed: u64,
}

/// What a finished download wrote.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct DownloadSummary {
    pub path: PathBuf,
    pub tiles: u64,
    pub missing: u64,
    /// Tiles a previous start had already fetched.
    pub resumed: u64,
    pub tile_bytes: u64,
    pub file_bytes: u64,
}

type ProgressFn = dyn Fn(DownloadProgress) + Send + Sync;

/// A region download, set up; [`Download::start`] runs it.
///
/// ```ignore
/// let region = Region { bounds, min_zoom: 0, max_zoom: 15 };
/// let download = Download::new(source, region, dir.join("monaco.pmtiles"))
///     .concurrency(8)
///     .on_progress(|p| println!("{}/{}", p.done, p.total))
///     .start();
/// let summary = download.await?;
/// ```
#[cfg_attr(all(target_arch = "wasm32", target_os = "unknown"), allow(dead_code))]
pub struct Download {
    source: Arc<dyn TileSource>,
    region: Region,
    path: PathBuf,
    format: ArchiveFormat,
    concurrency: usize,
    retries: u32,
    on_progress: Option<Arc<ProgressFn>>,
}

impl Download {
    /// Fetches `region` from `source` into `path`, as PMTiles unless the
    /// path ends in `.mbtiles`.
    pub fn new(source: Arc<dyn TileSource>, region: Region, path: impl Into<PathBuf>) -> Download {
        let path = path.into();
        Download {
            format: ArchiveFormat::from_path(&path),
            source,
            region,
            path,
            concurrency: 6,
            retries: 3,
            on_progress: None,
        }
    }

    pub fn format(mut self, format: ArchiveFormat) -> Self {
        self.format = format;
        self
    }

    /// How many tiles are asked for at once; 6 unless set.
    pub fn concurrency(mut self, n: usize) -> Self {
        self.concurrency = n.max(1);
        self
    }

    /// How many times a failed tile is tried again; 3 unless set.
    pub fn retries(mut self, n: u32) -> Self {
        self.retries = n;
        self
    }

    /// Calls `f` from the download's thread as tiles settle.
    pub fn on_progress(mut self, f: impl Fn(DownloadProgress) + Send + Sync + 'static) -> Self {
        self.on_progress = Some(Arc::new(f));
        self
    }

    /// Starts the download on a thread of its own.
    pub fn start(self) -> DownloadHandle {
        let cancel = Arc::new(AtomicBool::new(false));
        let progress = Arc::new(Mutex::new(DownloadProgress {
            total: self.region.tile_count(),
            ..DownloadProgress::default()
        }));
        let reply = imp::start(self, cancel.clone(), progress.clone());
        DownloadHandle {
            cancel,
            progress,
            reply,
        }
    }
}

/// A running download: a future of its summary, its progress, and a way to
/// stop it. Dropping the handle lets the download run on.
pub struct DownloadHandle {
    cancel: Arc<AtomicBool>,
    progress: Arc<Mutex<DownloadProgress>>,
    reply: Reply<DownloadSummary>,
}

impl DownloadHandle {
    /// Stops asking for tiles; the journal keeps what came, for a later
    /// start of the same download, and the download answers `Cancelled`.
    pub fn cancel(&self) {
        self.cancel.store(true, Ordering::Release);
    }

    pub fn progress(&self) -> DownloadProgress {
        *self.progress.lock().unwrap_or_else(|e| e.into_inner())
    }
}

impl Future for DownloadHandle {
    type Output = ServiceResult<DownloadSummary>;

    fn poll(mut self: Pin<&mut Self>, cx: &mut Context<'_>) -> Poll<Self::Output> {
        Pin::new(&mut self.reply).poll(cx)
    }
}

#[cfg(all(target_arch = "wasm32", target_os = "unknown"))]
mod imp {
    use super::*;
    use viso_common::ServiceError;

    pub fn start(
        _: Download,
        _: Arc<AtomicBool>,
        _: Arc<Mutex<DownloadProgress>>,
    ) -> Reply<DownloadSummary> {
        Reply::err(ServiceError::Unsupported)
    }
}

#[cfg(not(all(target_arch = "wasm32", target_os = "unknown")))]
mod imp {
    use std::collections::HashSet;
    use std::fs::{File, OpenOptions};
    use std::io::{BufReader, BufWriter, Read, Seek, SeekFrom, Write};
    use std::sync::mpsc::{RecvTimeoutError, channel};
    use std::time::Duration;

    use super::*;
    use crate::codec::{self, Compression, crc32};
    use crate::{ArchiveWriter, Error, Result, TileInfo, tile_id};

    const MAGIC: &[u8; 8] = b"VTDLJ001";
    const TILE: u8 = 0;
    const MISSING: u8 = 1;

    pub fn start(
        download: Download,
        cancel: Arc<AtomicBool>,
        progress: Arc<Mutex<DownloadProgress>>,
    ) -> Reply<DownloadSummary> {
        let (completer, reply) = viso_common::reply();
        std::thread::Builder::new()
            .name("viso-tiles-download".into())
            .spawn(move || {
                let result = run(&download, &cancel, &progress);
                completer.complete(result.map_err(Into::into));
            })
            .expect("spawn the download thread");
        reply
    }

    fn journal_path(path: &Path) -> PathBuf {
        let mut name = path.as_os_str().to_owned();
        name.push(".part");
        PathBuf::from(name)
    }

    /// The journal's first bytes: what it is, and which region it holds,
    /// so a start for another region does not reuse it.
    fn journal_header(region: &Region) -> Vec<u8> {
        let mut out = MAGIC.to_vec();
        let b = region.bounds;
        for v in [b.west, b.south, b.east, b.north] {
            out.extend_from_slice(&v.to_le_bytes());
        }
        out.push(region.min_zoom);
        out.push(region.max_zoom);
        out
    }

    struct Record {
        z: u8,
        x: u32,
        y: u32,
        kind: u8,
        data: Vec<u8>,
    }

    /// The next whole record, or `None` at the end or at a torn tail.
    fn read_record(reader: &mut impl Read) -> Option<Record> {
        let mut head = [0u8; 14];
        reader.read_exact(&mut head).ok()?;
        let len = u32::from_le_bytes(head[10..14].try_into().unwrap()) as usize;
        if len > crate::codec::INFLATE_LIMIT {
            return None;
        }
        let mut data = vec![0u8; len];
        reader.read_exact(&mut data).ok()?;
        let mut crc = [0u8; 4];
        reader.read_exact(&mut crc).ok()?;
        (u32::from_le_bytes(crc) == crc32(&data)).then(|| Record {
            z: head[0],
            x: u32::from_le_bytes(head[1..5].try_into().unwrap()),
            y: u32::from_le_bytes(head[5..9].try_into().unwrap()),
            kind: head[9],
            data,
        })
    }

    fn write_record(
        out: &mut impl Write,
        z: u8,
        x: u32,
        y: u32,
        kind: u8,
        data: &[u8],
    ) -> Result<()> {
        let mut head = [0u8; 14];
        head[0] = z;
        head[1..5].copy_from_slice(&x.to_le_bytes());
        head[5..9].copy_from_slice(&y.to_le_bytes());
        head[9] = kind;
        head[10..14].copy_from_slice(&(data.len() as u32).to_le_bytes());
        out.write_all(&head)?;
        out.write_all(data)?;
        out.write_all(&crc32(data).to_le_bytes())?;
        Ok(())
    }

    /// Opens the journal, keeping the whole records of an earlier start of
    /// the same region and cutting off a torn tail; answers the tiles it
    /// already holds.
    fn open_journal(
        path: &Path,
        region: &Region,
        progress: &mut DownloadProgress,
    ) -> Result<(File, HashSet<u64>)> {
        let header = journal_header(region);
        let mut done = HashSet::new();
        if let Ok(file) = File::open(path) {
            let mut reader = BufReader::new(file);
            let mut found = vec![0u8; header.len()];
            if reader.read_exact(&mut found).is_ok() && found == header {
                let mut valid = header.len() as u64;
                while let Some(record) = read_record(&mut reader) {
                    valid += 14 + record.data.len() as u64 + 4;
                    if let Some(id) = tile_id::tile_id(record.z, record.x, record.y)
                        && done.insert(id)
                    {
                        progress.done += 1;
                        if record.kind == MISSING {
                            progress.missing += 1;
                        } else {
                            progress.bytes += record.data.len() as u64;
                        }
                    }
                }
                let file = OpenOptions::new().read(true).write(true).open(path)?;
                file.set_len(valid)?;
                let mut file = file;
                file.seek(SeekFrom::End(0))?;
                return Ok((file, done));
            }
        }
        let mut file = File::create(path)?;
        file.write_all(&header)?;
        Ok((file, done))
    }

    fn run(
        download: &Download,
        cancel: &AtomicBool,
        shared: &Mutex<DownloadProgress>,
    ) -> Result<DownloadSummary> {
        let journal = journal_path(&download.path);
        let mut progress = *shared.lock().unwrap_or_else(|e| e.into_inner());
        let (file, done) = open_journal(&journal, &download.region, &mut progress)?;
        let resumed = progress.done;
        let mut out = BufWriter::new(file);
        let publish = |progress: &DownloadProgress| {
            *shared.lock().unwrap_or_else(|e| e.into_inner()) = *progress;
            if let Some(f) = &download.on_progress {
                f(*progress);
            }
        };
        publish(&progress);

        let (sender, results) = channel::<((u8, u32, u32), Result<Option<Vec<u8>>>)>();
        let mut pending = download
            .region
            .tiles()
            .filter(|&(z, x, y)| tile_id::tile_id(z, x, y).is_some_and(|id| !done.contains(&id)));
        let mut in_flight = 0usize;
        let mut exhausted = false;
        loop {
            while !exhausted && in_flight < download.concurrency && !cancel.load(Ordering::Acquire)
            {
                let Some((z, x, y)) = pending.next() else {
                    exhausted = true;
                    break;
                };
                in_flight += 1;
                let source = download.source.clone();
                let sender = sender.clone();
                let retries = download.retries;
                crate::run::detach(async move {
                    let mut attempt = 0u32;
                    let result = loop {
                        match source.raw_tile(z, x, y).await {
                            Ok(data) => break Ok(data),
                            Err(error) if attempt < retries => {
                                let _ = error;
                                attempt += 1;
                                viso_net::sleep(Duration::from_millis(400 << attempt)).await;
                            }
                            Err(error) => break Err(Error::from(error)),
                        }
                    };
                    let _ = sender.send(((z, x, y), result));
                });
            }
            if in_flight == 0 {
                break;
            }
            let ((z, x, y), result) = match results.recv_timeout(Duration::from_millis(200)) {
                Ok(message) => message,
                Err(RecvTimeoutError::Timeout) => {
                    if cancel.load(Ordering::Acquire) {
                        break;
                    }
                    continue;
                }
                Err(RecvTimeoutError::Disconnected) => break,
            };
            in_flight -= 1;
            match result {
                Ok(Some(data)) => {
                    write_record(&mut out, z, x, y, TILE, &data)?;
                    progress.done += 1;
                    progress.bytes += data.len() as u64;
                }
                Ok(None) => {
                    write_record(&mut out, z, x, y, MISSING, &[])?;
                    progress.done += 1;
                    progress.missing += 1;
                }
                Err(Error::Cancelled) => progress.failed += 1,
                Err(_) => progress.failed += 1,
            }
            publish(&progress);
        }
        out.flush()?;
        drop(out);
        if cancel.load(Ordering::Acquire) {
            return Err(Error::Cancelled);
        }
        if progress.failed > 0 {
            return Err(Error::format(format!(
                "{} tiles failed; start the download again to fetch them",
                progress.failed
            )));
        }
        let (tiles, tile_bytes, file_bytes) = write_archive(download, &journal)?;
        let _ = std::fs::remove_file(&journal);
        Ok(DownloadSummary {
            path: download.path.clone(),
            tiles,
            missing: progress.missing,
            resumed,
            tile_bytes,
            file_bytes,
        })
    }

    /// The journal's tiles into the archive.
    fn write_archive(download: &Download, journal: &Path) -> Result<(u64, u64, u64)> {
        let source = download.source.info();
        let vector = source.format.is_vector();
        let info = TileInfo {
            min_zoom: download.region.min_zoom.max(source.min_zoom),
            max_zoom: download
                .region
                .max_zoom
                .min(source.max_zoom.max(download.region.min_zoom)),
            bounds: Some(download.region.bounds),
            center: None,
            tile_compression: if vector {
                Compression::Gzip
            } else {
                Compression::None
            },
            ..source.clone()
        };
        let temp = {
            let mut name = download.path.as_os_str().to_owned();
            name.push(".tmp");
            PathBuf::from(name)
        };
        let mut writer = ArchiveWriter::create(&temp, download.format, &info)?;
        let mut reader = BufReader::new(File::open(journal)?);
        let mut header = vec![0u8; journal_header(&download.region).len()];
        reader.read_exact(&mut header)?;
        let mut seen = HashSet::new();
        let (mut tiles, mut bytes) = (0u64, 0u64);
        while let Some(record) = read_record(&mut reader) {
            if record.kind != TILE {
                continue;
            }
            let Some(id) = tile_id::tile_id(record.z, record.x, record.y) else {
                continue;
            };
            if !seen.insert(id) {
                continue;
            }
            let data = if vector && !codec::is_gzip(&record.data) {
                codec::gzip(&record.data, 6)
            } else {
                record.data
            };
            bytes += data.len() as u64;
            tiles += 1;
            writer.add_tile(record.z, record.x, record.y, &data)?;
        }
        let file_bytes = writer.finish()?;
        std::fs::rename(&temp, &download.path)?;
        Ok((tiles, bytes, file_bytes))
    }
}

#[cfg(all(test, not(all(target_arch = "wasm32", target_os = "unknown"))))]
mod tests {
    use super::*;
    use crate::{FnSource, Mbtiles, Pmtiles, TileFormat, TileInfo, codec};
    use std::sync::atomic::AtomicU64;

    fn region() -> Region {
        Region {
            bounds: Bounds {
                west: 7.40,
                south: 43.72,
                east: 7.44,
                north: 43.76,
            },
            min_zoom: 10,
            max_zoom: 16,
        }
    }

    fn source(calls: Arc<AtomicU64>, fail_after: Option<u64>) -> Arc<dyn TileSource> {
        let info = TileInfo {
            format: TileFormat::Mvt,
            max_zoom: 16,
            ..TileInfo::default()
        };
        Arc::new(FnSource::new(info, move |z, x, y| {
            let n = calls.fetch_add(1, Ordering::SeqCst);
            if fail_after.is_some_and(|limit| n >= limit) {
                return Reply::err(viso_common::ServiceError::Failed("offline".into()));
            }
            if (x + y) % 5 == 0 {
                return Reply::ready(Ok(None));
            }
            Reply::ready(Ok(Some(format!("{z}/{x}/{y}").into_bytes())))
        }))
    }

    #[test]
    fn a_download_resumes_and_writes_both_formats() {
        let dir = std::env::temp_dir().join(format!("viso-tiles-dl-{}", std::process::id()));
        std::fs::create_dir_all(&dir).unwrap();
        let total = region().tile_count();
        assert!(total > 20);

        // The first start loses the network partway.
        let path = dir.join("monaco.pmtiles");
        let calls = Arc::new(AtomicU64::new(0));
        let first = Download::new(source(calls.clone(), Some(total / 2)), region(), &path)
            .concurrency(3)
            .retries(0)
            .start();
        assert!(crate::block_on(first).is_err());
        assert!(!path.exists());

        let seen = Arc::new(Mutex::new(Vec::new()));
        let log = seen.clone();
        let second = Download::new(source(Arc::new(AtomicU64::new(0)), None), region(), &path)
            .on_progress(move |p| log.lock().unwrap().push(p.done))
            .start();
        let summary = crate::block_on(second).unwrap();
        assert_eq!(summary.resumed, total / 2);
        assert_eq!(summary.tiles + summary.missing, total);
        assert_eq!(*seen.lock().unwrap().last().unwrap(), total);
        let archive = Pmtiles::open_blocking(&path).unwrap();
        let range = TileRange::covering(&region().bounds, 16);
        let (x, y) = range.iter().find(|(x, y)| (x + y) % 5 != 0).unwrap();
        assert_eq!(
            archive.tile_blocking(16, x, y).unwrap().unwrap(),
            format!("16/{x}/{y}").as_bytes()
        );
        assert!(codec::is_gzip(
            &archive.raw_tile_blocking(16, x, y).unwrap().unwrap()
        ));

        let mb = dir.join("monaco.mbtiles");
        let third = Download::new(source(Arc::new(AtomicU64::new(0)), None), region(), &mb).start();
        crate::block_on(third).unwrap();
        let archive = Mbtiles::open_blocking(&mb).unwrap();
        assert_eq!(
            archive.tile_blocking(16, x, y).unwrap().unwrap(),
            format!("16/{x}/{y}").as_bytes()
        );
        std::fs::remove_dir_all(dir).unwrap();
    }
}
