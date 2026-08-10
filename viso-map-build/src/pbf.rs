//! A streaming reader for OpenStreetMap PBF files.
//!
//! A file is a run of blobs, each a zlib-compressed block of a few
//! thousand nodes, ways or relations. Opening reads only the blob headers,
//! so any block can be fetched alone; reading decodes blocks on several
//! threads, a window at a time, and hands them over in file order, so
//! memory stays at a few blocks per thread whatever the file's size. In
//! files sorted by type then id (as extracts are), nodes, ways and
//! relations each fill one run of blobs, found by a binary search, so a
//! pass that wants only ways reads only those.

use std::collections::BTreeMap;
use std::fs::File;
use std::io::{self, Read, Seek, SeekFrom};
use std::path::Path;
use std::sync::atomic::{AtomicUsize, Ordering};
use std::sync::{Condvar, Mutex, mpsc};

use crate::proto::{Fields, Packed, ProtoError, unzigzag};

/// The most a blob may hold, by the format.
const MAX_BLOB: usize = 32 << 20;

fn bad(message: &'static str) -> io::Error {
    io::Error::new(io::ErrorKind::InvalidData, message)
}

impl From<ProtoError> for io::Error {
    fn from(e: ProtoError) -> io::Error {
        io::Error::new(io::ErrorKind::InvalidData, e)
    }
}

/// Where a data blob lies.
#[derive(Clone, Copy, Debug)]
struct Blob {
    offset: u64,
    size: u32,
}

/// What the file's header says.
#[derive(Clone, Debug, Default, PartialEq)]
pub struct Header {
    /// West, south, east, north.
    pub bbox: Option<[f64; 4]>,
    /// Sorted by type, then id.
    pub sorted: bool,
    pub required: Vec<String>,
    pub writing_program: Option<String>,
}

/// Which elements a block holds.
#[derive(Clone, Copy, Debug, PartialEq, Eq, PartialOrd, Ord)]
pub enum Kind {
    Nodes,
    Ways,
    Relations,
    Other,
}

/// An opened PBF file.
pub struct Pbf {
    file: Mutex<File>,
    blobs: Vec<Blob>,
    pub header: Header,
    /// The first blob of ways and of relations, in a sorted file.
    bounds: Option<(usize, usize)>,
}

/// Which elements to decode.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub struct Want {
    pub nodes: bool,
    pub ways: bool,
    pub relations: bool,
}

impl Want {
    pub const NODES: Want = Want {
        nodes: true,
        ways: false,
        relations: false,
    };
    pub const WAYS: Want = Want {
        nodes: false,
        ways: true,
        relations: false,
    };
    pub const RELATIONS: Want = Want {
        nodes: false,
        ways: false,
        relations: true,
    };
}

/// A relation member's type.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum MemberType {
    Node,
    Way,
    Relation,
}

/// One decoded block.
#[derive(Default)]
pub struct Block {
    strings: Vec<u8>,
    string_ends: Vec<u32>,
    /// (key, value) string ids.
    tags: Vec<(u32, u32)>,
    pub node_ids: Vec<i64>,
    /// Degrees × 10⁷.
    pub node_lon: Vec<i32>,
    pub node_lat: Vec<i32>,
    /// Each node's tags, as a range of `tags`.
    node_tags: Vec<(u32, u32)>,
    pub way_ids: Vec<i64>,
    way_refs: Vec<i64>,
    way_ref_ends: Vec<u32>,
    way_tags: Vec<(u32, u32)>,
    pub relation_ids: Vec<i64>,
    members: Vec<(i64, MemberType, u32)>,
    member_ends: Vec<u32>,
    relation_tags: Vec<(u32, u32)>,
}

impl Block {
    pub fn string(&self, i: u32) -> &str {
        let i = i as usize;
        let start = if i == 0 {
            0
        } else {
            self.string_ends[i - 1] as usize
        };
        let end = self.string_ends.get(i).copied().unwrap_or(0) as usize;
        std::str::from_utf8(self.strings.get(start..end).unwrap_or(&[])).unwrap_or("")
    }

    fn tags_of<'a>(&'a self, range: (u32, u32), out: &mut Vec<(&'a str, &'a str)>) {
        out.clear();
        for &(k, v) in &self.tags[range.0 as usize..range.1 as usize] {
            out.push((self.string(k), self.string(v)));
        }
    }

    pub fn node_count(&self) -> usize {
        self.node_ids.len()
    }

    /// Node `i`'s tags into `out`.
    pub fn node_tags<'a>(&'a self, i: usize, out: &mut Vec<(&'a str, &'a str)>) {
        self.tags_of(self.node_tags[i], out);
    }

    pub fn node_has_tags(&self, i: usize) -> bool {
        let (a, b) = self.node_tags[i];
        a < b
    }

    pub fn way_count(&self) -> usize {
        self.way_ids.len()
    }

    pub fn way_refs(&self, i: usize) -> &[i64] {
        let start = if i == 0 {
            0
        } else {
            self.way_ref_ends[i - 1] as usize
        };
        &self.way_refs[start..self.way_ref_ends[i] as usize]
    }

    pub fn way_tags<'a>(&'a self, i: usize, out: &mut Vec<(&'a str, &'a str)>) {
        self.tags_of(self.way_tags[i], out);
    }

    pub fn relation_count(&self) -> usize {
        self.relation_ids.len()
    }

    /// Relation `i`'s members: id, type and role.
    pub fn members(&self, i: usize) -> impl Iterator<Item = (i64, MemberType, &str)> + '_ {
        let start = if i == 0 {
            0
        } else {
            self.member_ends[i - 1] as usize
        };
        self.members[start..self.member_ends[i] as usize]
            .iter()
            .map(move |&(id, t, role)| (id, t, self.string(role)))
    }

    pub fn relation_tags<'a>(&'a self, i: usize, out: &mut Vec<(&'a str, &'a str)>) {
        self.tags_of(self.relation_tags[i], out);
    }

    /// Decodes a PrimitiveBlock.
    fn decode(data: &[u8], want: Want) -> io::Result<Block> {
        let mut b = Block::default();
        let mut groups = Vec::new();
        let mut granularity = 100i64;
        let (mut lat_offset, mut lon_offset) = (0i64, 0i64);
        for field in Fields::new(data) {
            let (n, v) = field?;
            match n {
                1 => {
                    for s in Fields::new(v.bytes()) {
                        let (k, s) = s?;
                        if k == 1 {
                            b.strings.extend_from_slice(s.bytes());
                            b.string_ends.push(b.strings.len() as u32);
                        }
                    }
                }
                2 => groups.push(v.bytes()),
                17 => granularity = v.varint() as i64,
                19 => lat_offset = v.varint() as i64,
                20 => lon_offset = v.varint() as i64,
                _ => {}
            }
        }
        // Nanodegrees to degrees × 10⁷.
        let coord = |offset: i64, raw: i64| ((offset + granularity * raw) / 100) as i32;
        let strings = b.string_ends.len() as u32;
        let check = |s: u64| -> io::Result<u32> {
            if s < u64::from(strings) {
                Ok(s as u32)
            } else {
                Err(bad("string index out of range"))
            }
        };
        for group in groups {
            for field in Fields::new(group) {
                let (n, v) = field?;
                match n {
                    1 if want.nodes => {
                        let (mut id, mut lat, mut lon) = (0i64, 0i64, 0i64);
                        let mut keys = Vec::new();
                        let mut vals = Vec::new();
                        for f in Fields::new(v.bytes()) {
                            let (k, v) = f?;
                            match k {
                                1 => id = v.sint(),
                                2 => keys = Packed::new(v.bytes()).collect(),
                                3 => vals = Packed::new(v.bytes()).collect(),
                                8 => lat = v.sint(),
                                9 => lon = v.sint(),
                                _ => {}
                            }
                        }
                        let start = b.tags.len() as u32;
                        for (k, v) in keys.iter().zip(&vals) {
                            b.tags.push((check(*k)?, check(*v)?));
                        }
                        b.node_ids.push(id);
                        b.node_lat.push(coord(lat_offset, lat));
                        b.node_lon.push(coord(lon_offset, lon));
                        b.node_tags.push((start, b.tags.len() as u32));
                    }
                    2 if want.nodes => {
                        b.decode_dense(v.bytes(), &coord, lat_offset, lon_offset, strings)?
                    }
                    3 if want.ways => {
                        let (mut id, mut keys, mut vals) = (0i64, Vec::new(), Vec::new());
                        let mut refs: &[u8] = &[];
                        for f in Fields::new(v.bytes()) {
                            let (k, v) = f?;
                            match k {
                                1 => id = v.varint() as i64,
                                2 => keys = Packed::new(v.bytes()).collect(),
                                3 => vals = Packed::new(v.bytes()).collect(),
                                8 => refs = v.bytes(),
                                _ => {}
                            }
                        }
                        let mut r = 0i64;
                        for d in Packed::new(refs) {
                            r += unzigzag(d);
                            b.way_refs.push(r);
                        }
                        b.way_ref_ends.push(b.way_refs.len() as u32);
                        let start = b.tags.len() as u32;
                        for (k, v) in keys.iter().zip(&vals) {
                            b.tags.push((check(*k)?, check(*v)?));
                        }
                        b.way_ids.push(id);
                        b.way_tags.push((start, b.tags.len() as u32));
                    }
                    4 if want.relations => {
                        let (mut id, mut keys, mut vals) = (0i64, Vec::new(), Vec::new());
                        let (mut roles, mut ids, mut types): (Vec<u64>, &[u8], Vec<u64>) =
                            (Vec::new(), &[], Vec::new());
                        for f in Fields::new(v.bytes()) {
                            let (k, v) = f?;
                            match k {
                                1 => id = v.varint() as i64,
                                2 => keys = Packed::new(v.bytes()).collect(),
                                3 => vals = Packed::new(v.bytes()).collect(),
                                8 => roles = Packed::new(v.bytes()).collect(),
                                9 => ids = v.bytes(),
                                10 => types = Packed::new(v.bytes()).collect(),
                                _ => {}
                            }
                        }
                        let mut m = 0i64;
                        for ((d, t), role) in Packed::new(ids).zip(&types).zip(&roles) {
                            m += unzigzag(d);
                            let t = match t {
                                0 => MemberType::Node,
                                1 => MemberType::Way,
                                _ => MemberType::Relation,
                            };
                            b.members.push((m, t, check(*role)?));
                        }
                        b.member_ends.push(b.members.len() as u32);
                        let start = b.tags.len() as u32;
                        for (k, v) in keys.iter().zip(&vals) {
                            b.tags.push((check(*k)?, check(*v)?));
                        }
                        b.relation_ids.push(id);
                        b.relation_tags.push((start, b.tags.len() as u32));
                    }
                    _ => {}
                }
            }
        }
        Ok(b)
    }

    fn decode_dense(
        &mut self,
        bytes: &[u8],
        coord: &dyn Fn(i64, i64) -> i32,
        lat_offset: i64,
        lon_offset: i64,
        strings: u32,
    ) -> io::Result<()> {
        let (mut ids, mut lats, mut lons, mut kv): (&[u8], &[u8], &[u8], &[u8]) =
            (&[], &[], &[], &[]);
        for f in Fields::new(bytes) {
            let (k, v) = f?;
            match k {
                1 => ids = v.bytes(),
                8 => lats = v.bytes(),
                9 => lons = v.bytes(),
                10 => kv = v.bytes(),
                _ => {}
            }
        }
        let (mut id, mut lat, mut lon) = (0i64, 0i64, 0i64);
        let has_tags = !kv.is_empty();
        let mut kv = Packed::new(kv);
        for ((d_id, d_lat), d_lon) in Packed::new(ids)
            .zip(Packed::new(lats))
            .zip(Packed::new(lons))
        {
            id += unzigzag(d_id);
            lat += unzigzag(d_lat);
            lon += unzigzag(d_lon);
            self.node_ids.push(id);
            self.node_lat.push(coord(lat_offset, lat));
            self.node_lon.push(coord(lon_offset, lon));
            let start = self.tags.len() as u32;
            if has_tags {
                while let Some(k) = kv.next() {
                    if k == 0 {
                        break;
                    }
                    let v = kv.next().ok_or(bad("dense tags end mid-pair"))?;
                    if k >= u64::from(strings) || v >= u64::from(strings) {
                        return Err(bad("string index out of range"));
                    }
                    self.tags.push((k as u32, v as u32));
                }
            }
            self.node_tags.push((start, self.tags.len() as u32));
        }
        Ok(())
    }
}

/// The type of the first group in a block's bytes.
fn first_kind(data: &[u8]) -> io::Result<Kind> {
    for field in Fields::new(data) {
        let (n, v) = field?;
        if n == 2
            && let Some(g) = Fields::new(v.bytes()).next()
        {
            let (k, _) = g?;
            return Ok(match k {
                1 | 2 => Kind::Nodes,
                3 => Kind::Ways,
                4 => Kind::Relations,
                _ => Kind::Other,
            });
        }
    }
    Ok(Kind::Other)
}

impl Pbf {
    /// Opens a file and reads its blob headers.
    pub fn open(path: impl AsRef<Path>) -> io::Result<Pbf> {
        let mut file = File::open(path)?;
        let len = file.metadata()?.len();
        let mut blobs = Vec::new();
        let mut header = None;
        let mut at = 0u64;
        let mut head = Vec::new();
        while at < len {
            let mut size = [0u8; 4];
            file.seek(SeekFrom::Start(at))?;
            file.read_exact(&mut size)?;
            let head_len = u32::from_be_bytes(size) as usize;
            if head_len > 64 << 10 {
                return Err(bad("blob header too large"));
            }
            head.resize(head_len, 0);
            file.read_exact(&mut head)?;
            let (mut kind, mut data_size) = ("", 0u64);
            for f in Fields::new(&head) {
                let (n, v) = f?;
                match n {
                    1 => kind = v.str(),
                    3 => data_size = v.varint(),
                    _ => {}
                }
            }
            if data_size as usize > MAX_BLOB {
                return Err(bad("blob too large"));
            }
            let offset = at + 4 + head_len as u64;
            if offset + data_size > len {
                return Err(bad("blob runs past the end of the file"));
            }
            match kind {
                "OSMHeader" => {
                    let mut raw = vec![0u8; data_size as usize];
                    file.read_exact(&mut raw)?;
                    header = Some(parse_header(&unpack(&raw)?)?);
                }
                "OSMData" => blobs.push(Blob {
                    offset,
                    size: data_size as u32,
                }),
                _ => {}
            }
            at = offset + data_size;
        }
        let header = header.ok_or(bad("no OSMHeader blob"))?;
        for feature in &header.required {
            if !matches!(
                feature.as_str(),
                "OsmSchema-V0.6" | "DenseNodes" | "HistoricalInformation"
            ) {
                return Err(io::Error::new(
                    io::ErrorKind::Unsupported,
                    format!("the file requires {feature}, which this reader does not know"),
                ));
            }
        }
        let mut pbf = Pbf {
            file: Mutex::new(file),
            blobs,
            header,
            bounds: None,
        };
        if pbf.header.sorted {
            pbf.bounds = Some((pbf.first_of(Kind::Ways)?, pbf.first_of(Kind::Relations)?));
        }
        Ok(pbf)
    }

    pub fn blob_count(&self) -> usize {
        self.blobs.len()
    }

    /// About how many elements [`for_each`](Self::for_each) meets for
    /// `want`, as writers put some 8000 in a block.
    pub fn estimate(&self, want: Want) -> usize {
        self.range(want).len() * 8000
    }

    fn raw(&self, i: usize) -> io::Result<Vec<u8>> {
        let blob = self.blobs[i];
        let mut raw = vec![0u8; blob.size as usize];
        let mut file = self.file.lock().unwrap_or_else(|e| e.into_inner());
        file.seek(SeekFrom::Start(blob.offset))?;
        file.read_exact(&mut raw)?;
        Ok(raw)
    }

    fn kind(&self, i: usize) -> io::Result<Kind> {
        first_kind(&unpack(&self.raw(i)?)?)
    }

    /// The first blob holding `kind` or a later kind, in a sorted file.
    fn first_of(&self, kind: Kind) -> io::Result<usize> {
        let (mut lo, mut hi) = (0, self.blobs.len());
        while lo < hi {
            let mid = (lo + hi) / 2;
            if self.kind(mid)? < kind {
                lo = mid + 1;
            } else {
                hi = mid;
            }
        }
        Ok(lo)
    }

    /// The blobs that may hold what `want` asks for.
    fn range(&self, want: Want) -> std::ops::Range<usize> {
        let n = self.blobs.len();
        match self.bounds {
            Some((ways, relations)) => {
                let start = if want.nodes {
                    0
                } else if want.ways {
                    ways
                } else {
                    relations
                };
                let end = if want.relations {
                    n
                } else if want.ways {
                    relations
                } else {
                    ways
                };
                start..end.max(start)
            }
            None => 0..n,
        }
    }

    /// Decodes the blocks `want` needs on `threads` threads and hands them
    /// to `visit` in file order, on the calling thread, while the next ones
    /// decode. At most two blocks per thread are held at once.
    pub fn for_each(
        &self,
        want: Want,
        threads: usize,
        mut visit: impl FnMut(&Block),
    ) -> io::Result<()> {
        let range = self.range(want);
        if range.is_empty() {
            return Ok(());
        }
        let threads = threads.clamp(1, range.len());
        let window = threads * 2;
        let next = AtomicUsize::new(range.start);
        // The first block not yet visited, and whether to stop.
        let gate = (Mutex::new((range.start, false)), Condvar::new());
        let (sender, receiver) = mpsc::channel::<(usize, io::Result<Block>)>();
        std::thread::scope(|s| {
            for _ in 0..threads {
                let sender = sender.clone();
                let (next, gate, end) = (&next, &gate, range.end);
                s.spawn(move || {
                    loop {
                        let i = next.fetch_add(1, Ordering::Relaxed);
                        if i >= end {
                            break;
                        }
                        {
                            let mut g = gate.0.lock().unwrap_or_else(|e| e.into_inner());
                            while !g.1 && i >= g.0 + window {
                                g = gate.1.wait(g).unwrap_or_else(|e| e.into_inner());
                            }
                            if g.1 {
                                break;
                            }
                        }
                        let block = self
                            .raw(i)
                            .and_then(|raw| unpack(&raw))
                            .and_then(|d| Block::decode(&d, want));
                        if sender.send((i, block)).is_err() {
                            break;
                        }
                    }
                });
            }
            drop(sender);
            let mut waiting: BTreeMap<usize, io::Result<Block>> = BTreeMap::new();
            let mut due = range.start;
            let mut result = Ok(());
            'receive: for (i, block) in receiver {
                waiting.insert(i, block);
                while let Some(block) = waiting.remove(&due) {
                    match block {
                        Ok(block) => visit(&block),
                        Err(e) => {
                            result = Err(e);
                            break 'receive;
                        }
                    }
                    due += 1;
                    gate.0.lock().unwrap_or_else(|e| e.into_inner()).0 = due;
                    gate.1.notify_all();
                }
            }
            gate.0.lock().unwrap_or_else(|e| e.into_inner()).1 = true;
            gate.1.notify_all();
            if result.is_ok() && due < range.end {
                result = Err(bad("a block was not read"));
            }
            result
        })
    }
}

/// A blob's bytes, decompressed.
fn unpack(raw: &[u8]) -> io::Result<Vec<u8>> {
    let mut size = 0usize;
    let mut data: Option<(u32, &[u8])> = None;
    for f in Fields::new(raw) {
        let (n, v) = f?;
        match n {
            1 => data = Some((1, v.bytes())),
            2 => size = v.varint() as usize,
            3 => data = Some((3, v.bytes())),
            4 => return Err(io::Error::new(io::ErrorKind::Unsupported, "LZMA blobs")),
            6 => return Err(io::Error::new(io::ErrorKind::Unsupported, "LZ4 blobs")),
            7 => {
                return Err(io::Error::new(
                    io::ErrorKind::Unsupported,
                    "Zstandard blobs",
                ));
            }
            _ => {}
        }
    }
    match data {
        Some((1, bytes)) => Ok(bytes.to_vec()),
        Some((_, bytes)) => {
            let out = viso_tiles::codec::unzlib(bytes, MAX_BLOB.max(size))
                .map_err(|e| io::Error::new(io::ErrorKind::InvalidData, e.to_string()))?;
            if size != 0 && out.len() != size {
                return Err(bad("blob inflates to the wrong size"));
            }
            Ok(out)
        }
        None => Err(bad("blob without data")),
    }
}

fn parse_header(data: &[u8]) -> io::Result<Header> {
    let mut h = Header::default();
    for f in Fields::new(data) {
        let (n, v) = f?;
        match n {
            1 => {
                let mut b = [0i64; 4];
                for g in Fields::new(v.bytes()) {
                    let (k, v) = g?;
                    if (1..=4).contains(&k) {
                        b[k as usize - 1] = v.sint();
                    }
                }
                // left, right, top, bottom, in nanodegrees.
                h.bbox = Some([
                    b[0] as f64 * 1e-9,
                    b[3] as f64 * 1e-9,
                    b[1] as f64 * 1e-9,
                    b[2] as f64 * 1e-9,
                ]);
            }
            4 => h.required.push(v.str().to_owned()),
            5 => {
                if v.str() == "Sort.Type_then_ID" {
                    h.sorted = true;
                }
            }
            16 => h.writing_program = Some(v.str().to_owned()),
            _ => {}
        }
    }
    Ok(h)
}

/// Writes small PBF files, for tests and fixtures.
pub mod write {
    use crate::proto::{Writer, zigzag};

    pub struct Node<'a> {
        pub id: i64,
        pub lon: f64,
        pub lat: f64,
        pub tags: &'a [(&'a str, &'a str)],
    }

    pub struct Way<'a> {
        pub id: i64,
        pub refs: &'a [i64],
        pub tags: &'a [(&'a str, &'a str)],
    }

    pub struct Relation<'a> {
        pub id: i64,
        /// (type 0 node / 1 way / 2 relation, id, role)
        pub members: &'a [(u8, i64, &'a str)],
        pub tags: &'a [(&'a str, &'a str)],
    }

    fn blob(kind: &str, data: &[u8], out: &mut Vec<u8>) {
        let mut b = Writer::new();
        b.varint(2, data.len() as u64);
        b.bytes(3, &viso_tiles::codec::zlib(data, 6));
        let mut h = Writer::new();
        h.bytes(1, kind.as_bytes());
        h.varint(3, b.buf.len() as u64);
        out.extend_from_slice(&(h.buf.len() as u32).to_be_bytes());
        out.extend_from_slice(&h.buf);
        out.extend_from_slice(&b.buf);
    }

    struct Strings(Vec<String>);

    impl Strings {
        fn id(&mut self, s: &str) -> u64 {
            if let Some(i) = self.0.iter().position(|x| x == s) {
                return i as u64;
            }
            self.0.push(s.to_owned());
            (self.0.len() - 1) as u64
        }
    }

    /// A sorted file of `nodes` (dense), `ways` and `relations`, `per_block`
    /// elements to a block.
    pub fn file(nodes: &[Node], ways: &[Way], relations: &[Relation], per_block: usize) -> Vec<u8> {
        let mut out = Vec::new();
        let mut header = Writer::new();
        header.bytes(4, b"OsmSchema-V0.6");
        header.bytes(4, b"DenseNodes");
        header.bytes(5, b"Sort.Type_then_ID");
        header.bytes(16, b"viso-map-build tests");
        blob("OSMHeader", &header.buf, &mut out);
        let block = |group: Writer, strings: Strings, out: &mut Vec<u8>| {
            let mut st = Writer::new();
            for s in &strings.0 {
                st.bytes(1, s.as_bytes());
            }
            let mut b = Writer::new();
            b.bytes(1, &st.buf);
            b.bytes(2, &group.buf);
            blob("OSMData", &b.buf, out);
        };
        for chunk in nodes.chunks(per_block.max(1)) {
            let mut strings = Strings(vec![String::new()]);
            let mut dense = Writer::new();
            let (mut id, mut lat, mut lon) = (0i64, 0i64, 0i64);
            let mut ids = Vec::new();
            let mut lats = Vec::new();
            let mut lons = Vec::new();
            let mut kv = Vec::new();
            for n in chunk {
                let (la, lo) = ((n.lat * 1e7).round() as i64, (n.lon * 1e7).round() as i64);
                ids.push(zigzag(n.id - id));
                lats.push(zigzag(la - lat));
                lons.push(zigzag(lo - lon));
                id = n.id;
                lat = la;
                lon = lo;
                for (k, v) in n.tags {
                    kv.push(strings.id(k));
                    kv.push(strings.id(v));
                }
                kv.push(0);
            }
            dense.packed(1, ids);
            dense.packed(8, lats);
            dense.packed(9, lons);
            dense.packed(10, kv);
            let mut group = Writer::new();
            group.bytes(2, &dense.buf);
            block(group, strings, &mut out);
        }
        for chunk in ways.chunks(per_block.max(1)) {
            let mut strings = Strings(vec![String::new()]);
            let mut group = Writer::new();
            for w in chunk {
                let mut m = Writer::new();
                m.varint(1, w.id as u64);
                let keys: Vec<u64> = w.tags.iter().map(|(k, _)| strings.id(k)).collect();
                let vals: Vec<u64> = w.tags.iter().map(|(_, v)| strings.id(v)).collect();
                m.packed(2, keys);
                m.packed(3, vals);
                let mut prev = 0;
                m.packed(
                    8,
                    w.refs.iter().map(|&r| {
                        let d = zigzag(r - prev);
                        prev = r;
                        d
                    }),
                );
                group.bytes(3, &m.buf);
            }
            block(group, strings, &mut out);
        }
        for chunk in relations.chunks(per_block.max(1)) {
            let mut strings = Strings(vec![String::new()]);
            let mut group = Writer::new();
            for r in chunk {
                let mut m = Writer::new();
                m.varint(1, r.id as u64);
                let keys: Vec<u64> = r.tags.iter().map(|(k, _)| strings.id(k)).collect();
                let vals: Vec<u64> = r.tags.iter().map(|(_, v)| strings.id(v)).collect();
                m.packed(2, keys);
                m.packed(3, vals);
                let roles: Vec<u64> = r
                    .members
                    .iter()
                    .map(|(_, _, role)| strings.id(role))
                    .collect();
                m.packed(8, roles);
                let mut prev = 0;
                m.packed(
                    9,
                    r.members.iter().map(|&(_, id, _)| {
                        let d = zigzag(id - prev);
                        prev = id;
                        d
                    }),
                );
                m.packed(10, r.members.iter().map(|&(t, _, _)| u64::from(t)));
                group.bytes(4, &m.buf);
            }
            block(group, strings, &mut out);
        }
        out
    }
}

#[cfg(test)]
mod tests {
    use super::write::*;
    use super::*;

    #[test]
    fn files_read_back_by_kind() {
        let nodes: Vec<Node> = (1..=25)
            .map(|i| Node {
                id: i,
                lon: 7.4 + i as f64 * 0.001,
                lat: 43.7 - i as f64 * 0.0005,
                tags: if i == 3 {
                    &[("amenity", "cafe"), ("name", "Café")]
                } else {
                    &[]
                },
            })
            .collect();
        let ways = [
            Way {
                id: 100,
                refs: &[1, 2, 3],
                tags: &[("highway", "residential")],
            },
            Way {
                id: 101,
                refs: &[3, 4, 25],
                tags: &[("highway", "primary"), ("name", "Bd")],
            },
        ];
        let relations = [Relation {
            id: 900,
            members: &[(1, 100, "from"), (0, 3, "via"), (1, 101, "to")],
            tags: &[("type", "restriction"), ("restriction", "no_left_turn")],
        }];
        let bytes = file(&nodes, &ways, &relations, 10);
        let dir = std::env::temp_dir().join(format!("viso-map-build-pbf-{}", std::process::id()));
        std::fs::create_dir_all(&dir).unwrap();
        let path = dir.join("t.osm.pbf");
        std::fs::write(&path, bytes).unwrap();
        let pbf = Pbf::open(&path).unwrap();
        assert!(pbf.header.sorted);
        assert_eq!(pbf.blob_count(), 3 + 1 + 1);
        assert_eq!(pbf.range(Want::WAYS), 3..4);
        let mut seen = Vec::new();
        pbf.for_each(Want::NODES, 2, |b| {
            let mut tags = Vec::new();
            for i in 0..b.node_count() {
                b.node_tags(i, &mut tags);
                seen.push((b.node_ids[i], b.node_lon[i], b.node_lat[i], tags.len()));
            }
        })
        .unwrap();
        assert_eq!(seen.len(), 25);
        assert_eq!(seen[2], (3, 74_030_000, 436_985_000, 2));
        let mut ways_seen = Vec::new();
        pbf.for_each(Want::WAYS, 3, |b| {
            for i in 0..b.way_count() {
                let mut t = Vec::new();
                b.way_tags(i, &mut t);
                ways_seen.push((
                    b.way_ids[i],
                    b.way_refs(i).to_vec(),
                    t.iter()
                        .map(|(k, v)| format!("{k}={v}"))
                        .collect::<Vec<_>>(),
                ));
            }
        })
        .unwrap();
        assert_eq!(ways_seen[1].0, 101);
        assert_eq!(ways_seen[1].1, vec![3, 4, 25]);
        assert_eq!(ways_seen[1].2, vec!["highway=primary", "name=Bd"]);
        let mut rel = Vec::new();
        pbf.for_each(Want::RELATIONS, 1, |b| {
            for i in 0..b.relation_count() {
                rel.extend(b.members(i).map(|(id, t, role)| (id, t, role.to_owned())));
            }
        })
        .unwrap();
        assert_eq!(rel[1], (3, MemberType::Node, "via".to_owned()));
        std::fs::remove_dir_all(dir).unwrap();
    }
}
