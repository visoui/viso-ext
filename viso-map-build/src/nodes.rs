//! Node positions by id, for the ways and relations that list nodes by
//! id. Held in memory up to a budget; past it, written to a file sorted by
//! id in fixed pages, with the first id of each page in memory and a
//! bounded cache of pages read back, so memory stays within the budget
//! however many nodes there are.

use std::cell::RefCell;
use std::collections::BinaryHeap;
use std::fs::File;
use std::io::{self, BufReader, BufWriter, Read, Write};
use std::path::{Path, PathBuf};

/// Nodes a page holds.
const PAGE: usize = 256;
/// A node on disk: id, then longitude and latitude in degrees × 10⁷.
const RECORD: usize = 16;
const PAGE_BYTES: usize = PAGE * RECORD;

type Node = (i64, [i32; 2]);

/// Collects node positions as a file gives them, in any order.
pub struct NodeWriter {
    /// Bytes the nodes may take in memory, before and after.
    budget: usize,
    path: PathBuf,
    chunk: Vec<Node>,
    /// Pages written so far, all sorted.
    pages: Option<PageWriter>,
    /// Sorted runs that came out of order with the pages, to merge.
    runs: Vec<PathBuf>,
}

impl NodeWriter {
    /// `scratch` names the file to spill to (and files beside it).
    pub fn new(budget: usize, scratch: PathBuf) -> NodeWriter {
        NodeWriter {
            budget: budget.max(RECORD),
            path: scratch,
            chunk: Vec::new(),
            pages: None,
            runs: Vec::new(),
        }
    }

    /// Makes room for `n` nodes, as far as the budget goes.
    pub fn reserve(&mut self, n: usize) {
        let n = n.min(self.budget / RECORD).saturating_sub(self.chunk.len());
        self.chunk.reserve_exact(n);
    }

    pub fn push(&mut self, id: i64, at: [i32; 2]) -> io::Result<()> {
        if self.chunk.len() == self.chunk.capacity() {
            // Growing by doubling, but never past the budget.
            let room = self.budget / RECORD - self.chunk.len();
            self.chunk
                .reserve_exact(self.chunk.capacity().max(4096).min(room.max(1)));
        }
        self.chunk.push((id, at));
        if self.chunk.len() * RECORD >= self.budget {
            self.spill()?;
        }
        Ok(())
    }

    /// Writes the nodes held out: onto the pages where they follow them,
    /// else as a run of their own.
    fn spill(&mut self) -> io::Result<()> {
        if self.chunk.is_empty() {
            return Ok(());
        }
        if !self.chunk.is_sorted_by_key(|n| n.0) {
            self.chunk.sort_unstable_by_key(|n| n.0);
        }
        if self.pages.is_none() {
            self.pages = Some(PageWriter::create(self.path.clone())?);
        }
        let pages = self.pages.as_mut().unwrap();
        if pages.last.is_none_or(|l| l < self.chunk[0].0) {
            for &(id, at) in &self.chunk {
                pages.push(id, at)?;
            }
        } else {
            let path = with_suffix(&self.path, &format!("run{}", self.runs.len()));
            let mut w = BufWriter::new(File::create(&path)?);
            for &(id, at) in &self.chunk {
                write_record(&mut w, id, at)?;
            }
            w.flush()?;
            self.runs.push(path);
        }
        self.chunk.clear();
        Ok(())
    }

    /// The nodes, ready to look up.
    pub fn finish(mut self) -> io::Result<Nodes> {
        if self.pages.is_none() {
            let mut nodes = std::mem::take(&mut self.chunk);
            if !nodes.is_sorted_by_key(|n| n.0) {
                nodes.sort_unstable_by_key(|n| n.0);
            }
            nodes.dedup_by_key(|n| n.0);
            nodes.shrink_to_fit();
            return Ok(Nodes::Memory(nodes));
        }
        self.spill()?;
        self.chunk = Vec::new();
        let pages = self.pages.take().unwrap();
        let mut disk = pages.finish()?;
        if !self.runs.is_empty() {
            disk = merge(disk, &self.runs, with_suffix(&self.path, "merged"))?;
            for r in &self.runs {
                let _ = std::fs::remove_file(r);
            }
        }
        disk.cache = RefCell::new(Cache::new(self.budget / PAGE_BYTES, disk.firsts.len()));
        Ok(Nodes::Disk(disk))
    }
}

fn with_suffix(path: &Path, suffix: &str) -> PathBuf {
    let mut s = path.as_os_str().to_owned();
    s.push(".");
    s.push(suffix);
    PathBuf::from(s)
}

fn write_record(w: &mut impl Write, id: i64, at: [i32; 2]) -> io::Result<()> {
    let mut b = [0u8; RECORD];
    b[..8].copy_from_slice(&id.to_le_bytes());
    b[8..12].copy_from_slice(&at[0].to_le_bytes());
    b[12..].copy_from_slice(&at[1].to_le_bytes());
    w.write_all(&b)
}

fn read_record(r: &mut impl Read) -> io::Result<Option<Node>> {
    let mut b = [0u8; RECORD];
    match r.read_exact(&mut b) {
        Ok(()) => Ok(Some(decode(&b))),
        Err(e) if e.kind() == io::ErrorKind::UnexpectedEof => Ok(None),
        Err(e) => Err(e),
    }
}

fn decode(b: &[u8]) -> Node {
    let int = |r: std::ops::Range<usize>| i32::from_le_bytes(b[r].try_into().unwrap());
    (
        i64::from_le_bytes(b[..8].try_into().unwrap()),
        [int(8..12), int(12..16)],
    )
}

/// Writes sorted nodes in pages, keeping each page's first id.
struct PageWriter {
    path: PathBuf,
    out: BufWriter<File>,
    page: Vec<Node>,
    firsts: Vec<i64>,
    count: usize,
    last: Option<i64>,
}

impl PageWriter {
    fn create(path: PathBuf) -> io::Result<PageWriter> {
        Ok(PageWriter {
            out: BufWriter::with_capacity(1 << 20, File::create(&path)?),
            path,
            page: Vec::with_capacity(PAGE),
            firsts: Vec::new(),
            count: 0,
            last: None,
        })
    }

    fn push(&mut self, id: i64, at: [i32; 2]) -> io::Result<()> {
        if self.last == Some(id) {
            return Ok(());
        }
        self.last = Some(id);
        self.page.push((id, at));
        self.count += 1;
        if self.page.len() == PAGE {
            self.flush_page()?;
        }
        Ok(())
    }

    fn flush_page(&mut self) -> io::Result<()> {
        if self.page.is_empty() {
            return Ok(());
        }
        self.firsts.push(self.page[0].0);
        for &(id, at) in &self.page {
            write_record(&mut self.out, id, at)?;
        }
        self.page.clear();
        Ok(())
    }

    fn finish(mut self) -> io::Result<Disk> {
        self.flush_page()?;
        self.out.flush()?;
        drop(self.out);
        Ok(Disk {
            file: File::open(&self.path)?,
            path: self.path,
            firsts: self.firsts,
            count: self.count,
            cache: RefCell::new(Cache::new(0, 0)),
        })
    }
}

/// Merges the pages and the runs into new pages.
fn merge(disk: Disk, runs: &[PathBuf], path: PathBuf) -> io::Result<Disk> {
    let mut sources: Vec<BufReader<File>> = vec![BufReader::new(File::open(&disk.path)?)];
    for r in runs {
        sources.push(BufReader::new(File::open(r)?));
    }
    let mut heap = BinaryHeap::new();
    for (k, s) in sources.iter_mut().enumerate() {
        if let Some((id, at)) = read_record(s)? {
            heap.push(std::cmp::Reverse((id, k, at)));
        }
    }
    let mut out = PageWriter::create(path)?;
    while let Some(std::cmp::Reverse((id, k, at))) = heap.pop() {
        out.push(id, at)?;
        if let Some((id, at)) = read_record(&mut sources[k])? {
            heap.push(std::cmp::Reverse((id, k, at)));
        }
    }
    drop(sources);
    drop(disk);
    out.finish()
}

/// Node positions by id.
pub enum Nodes {
    Memory(Vec<Node>),
    Disk(Disk),
}

impl Nodes {
    /// The position of node `id`, degrees × 10⁷.
    #[inline]
    pub fn get(&self, id: i64) -> Option<[i32; 2]> {
        match self {
            Nodes::Memory(n) => n.binary_search_by_key(&id, |n| n.0).ok().map(|i| n[i].1),
            Nodes::Disk(d) => d.get(id),
        }
    }

    pub fn len(&self) -> usize {
        match self {
            Nodes::Memory(n) => n.len(),
            Nodes::Disk(d) => d.count,
        }
    }

    pub fn is_empty(&self) -> bool {
        self.len() == 0
    }

    /// Whether they went to disk.
    pub fn on_disk(&self) -> bool {
        matches!(self, Nodes::Disk(_))
    }

    /// Calls `visit` with every position, in id order.
    pub fn for_each(&self, mut visit: impl FnMut([i32; 2])) -> io::Result<()> {
        match self {
            Nodes::Memory(n) => n.iter().for_each(|&(_, p)| visit(p)),
            Nodes::Disk(d) => {
                let mut r = BufReader::with_capacity(1 << 20, File::open(&d.path)?);
                while let Some((_, at)) = read_record(&mut r)? {
                    visit(at);
                }
            }
        }
        Ok(())
    }
}

/// Nodes in pages on disk.
pub struct Disk {
    path: PathBuf,
    file: File,
    firsts: Vec<i64>,
    count: usize,
    cache: RefCell<Cache>,
}

impl Drop for Disk {
    fn drop(&mut self) {
        let _ = std::fs::remove_file(&self.path);
    }
}

impl Disk {
    fn get(&self, id: i64) -> Option<[i32; 2]> {
        let mut cache = self.cache.borrow_mut();
        // Nodes asked for one after another mostly share a page.
        let page = match cache.last {
            Some((p, _))
                if self.firsts[p as usize] <= id
                    && self
                        .firsts
                        .get(p as usize + 1)
                        .is_none_or(|&next| id < next) =>
            {
                p as usize
            }
            _ => self.firsts.partition_point(|&f| f <= id).checked_sub(1)?,
        };
        let p = cache.page(page as u32, |buf| self.read_page(page, buf));
        let k = p.ids[..p.len].binary_search(&id).ok()?;
        Some(p.at[k])
    }

    fn read_page(&self, page: usize, out: &mut Page) -> io::Result<()> {
        let mut buf = [0u8; PAGE_BYTES];
        let start = (page * PAGE_BYTES) as u64;
        let len = (self.count - page * PAGE).min(PAGE);
        read_at(&self.file, &mut buf[..len * RECORD], start)?;
        for (k, b) in buf[..len * RECORD]
            .as_chunks::<RECORD>()
            .0
            .iter()
            .enumerate()
        {
            let (id, at) = decode(b);
            out.ids[k] = id;
            out.at[k] = at;
        }
        out.len = len;
        Ok(())
    }
}

#[cfg(unix)]
fn read_at(file: &File, buf: &mut [u8], offset: u64) -> io::Result<()> {
    std::os::unix::fs::FileExt::read_exact_at(file, buf, offset)
}

#[cfg(windows)]
fn read_at(file: &File, mut buf: &mut [u8], mut offset: u64) -> io::Result<()> {
    use std::os::windows::fs::FileExt;
    while !buf.is_empty() {
        let n = file.seek_read(buf, offset)?;
        if n == 0 {
            return Err(io::ErrorKind::UnexpectedEof.into());
        }
        buf = &mut buf[n..];
        offset += n as u64;
    }
    Ok(())
}

/// Elsewhere (WASI, the browser) a seek and a read. The file's cursor is
/// shared, so reads take turns.
#[cfg(not(any(unix, windows)))]
fn read_at(mut file: &File, buf: &mut [u8], offset: u64) -> io::Result<()> {
    use std::io::{Read, Seek, SeekFrom};
    static TURN: std::sync::Mutex<()> = std::sync::Mutex::new(());
    let _turn = TURN.lock().unwrap_or_else(|e| e.into_inner());
    file.seek(SeekFrom::Start(offset))?;
    file.read_exact(buf)
}

const NO_SLOT: u32 = u32::MAX;

struct Page {
    ids: [i64; PAGE],
    at: [[i32; 2]; PAGE],
    len: usize,
}

/// Pages read back, evicted by the clock: a page used since the hand last
/// passed is spared once.
struct Cache {
    capacity: usize,
    slots: Vec<Box<Page>>,
    owner: Vec<u32>,
    used: Vec<bool>,
    /// Per page of the file, its slot, or `NO_SLOT`.
    slot_of: Vec<u32>,
    hand: usize,
    /// The page last asked for, and its slot.
    last: Option<(u32, u32)>,
}

impl Cache {
    fn new(capacity: usize, pages: usize) -> Cache {
        Cache {
            capacity: capacity.max(1),
            slots: Vec::new(),
            owner: Vec::new(),
            used: Vec::new(),
            slot_of: vec![NO_SLOT; pages],
            hand: 0,
            last: None,
        }
    }

    fn page(&mut self, page: u32, read: impl FnOnce(&mut Page) -> io::Result<()>) -> &Page {
        if let Some((p, s)) = self.last
            && p == page
        {
            return &self.slots[s as usize];
        }
        let slot = match self.slot_of[page as usize] {
            NO_SLOT => {
                let s = if self.slots.len() < self.capacity {
                    self.slots.push(Box::new(Page {
                        ids: [0; PAGE],
                        at: [[0; 2]; PAGE],
                        len: 0,
                    }));
                    self.owner.push(page);
                    self.used.push(false);
                    self.slots.len() - 1
                } else {
                    loop {
                        let h = self.hand;
                        self.hand = (self.hand + 1) % self.slots.len();
                        if !std::mem::replace(&mut self.used[h], false) {
                            self.slot_of[self.owner[h] as usize] = NO_SLOT;
                            break h;
                        }
                    }
                };
                // A page that fails to read finds nothing.
                if read(&mut self.slots[s]).is_err() {
                    self.slots[s].len = 0;
                }
                self.owner[s] = page;
                self.slot_of[page as usize] = s as u32;
                s as u32
            }
            s => {
                self.used[s as usize] = true;
                s
            }
        };
        self.last = Some((page, slot));
        &self.slots[slot as usize]
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn scratch(name: &str) -> PathBuf {
        std::env::temp_dir().join(format!("viso-nodes-{name}-{}", std::process::id()))
    }

    fn check(nodes: &Nodes, ids: &[i64]) {
        for &id in ids {
            assert_eq!(nodes.get(id), Some([id as i32 * 3, -(id as i32)]), "{id}");
        }
        assert_eq!(nodes.get(-5), None);
        assert_eq!(nodes.get(ids.iter().max().unwrap() + 1), None);
    }

    #[test]
    fn small_sets_stay_in_memory() {
        let mut w = NodeWriter::new(1 << 20, scratch("mem"));
        for id in [5i64, 1, 9, 3] {
            w.push(id, [id as i32 * 3, -(id as i32)]).unwrap();
        }
        let nodes = w.finish().unwrap();
        assert!(!nodes.on_disk());
        check(&nodes, &[1, 3, 5, 9]);
    }

    #[test]
    fn large_sets_go_to_disk_sorted_or_not() {
        // Sorted, with gaps: pages follow one another.
        let ids: Vec<i64> = (0..200_000i64).map(|i| i * 3 + 1).collect();
        let path = scratch("sorted");
        let mut w = NodeWriter::new(PAGE_BYTES * 16, path.clone());
        for &id in &ids {
            w.push(id, [id as i32 * 3, -(id as i32)]).unwrap();
        }
        let nodes = w.finish().unwrap();
        assert!(nodes.on_disk());
        assert_eq!(nodes.len(), ids.len());
        check(&nodes, &ids[..5000]);
        check(&nodes, &ids[ids.len() - 3000..]);
        assert_eq!(nodes.get(3), None);
        let mut seen = 0;
        nodes.for_each(|_| seen += 1).unwrap();
        assert_eq!(seen, ids.len());
        drop(nodes);
        assert!(!path.exists());

        // Shuffled: runs merged.
        let mut shuffled = ids.clone();
        let mut x = 12345u64;
        for i in (1..shuffled.len()).rev() {
            x ^= x << 13;
            x ^= x >> 7;
            x ^= x << 17;
            shuffled.swap(i, (x % (i as u64 + 1)) as usize);
        }
        let mut w = NodeWriter::new(PAGE_BYTES * 16, scratch("shuffled"));
        for &id in &shuffled {
            w.push(id, [id as i32 * 3, -(id as i32)]).unwrap();
        }
        let nodes = w.finish().unwrap();
        assert_eq!(nodes.len(), ids.len());
        check(&nodes, &shuffled[..20_000]);
    }
}
