//! The read side of SQLite's file format, as much as tile archives need:
//! the header, a write-ahead log left beside the file, table and index
//! b-trees, records, overflow chains and the schema table.

use std::cmp::Ordering;
use std::collections::HashMap;
use std::path::Path;
use std::sync::{Arc, Mutex};

use crate::file::ReadAt;
use crate::lru::Lru;
use crate::{Error, Result};

/// Bytes of pages a database keeps in memory.
const PAGE_CACHE: usize = 2 << 20;

/// A column value.
#[derive(Clone, Debug, PartialEq)]
pub enum Value {
    Null,
    Integer(i64),
    Real(f64),
    Text(String),
    Blob(Vec<u8>),
}

impl Value {
    pub fn as_i64(&self) -> Option<i64> {
        match self {
            Value::Integer(v) => Some(*v),
            Value::Real(v) if v.fract() == 0.0 => Some(*v as i64),
            _ => None,
        }
    }

    pub fn as_text(&self) -> Option<&str> {
        match self {
            Value::Text(s) => Some(s),
            _ => None,
        }
    }

    pub fn into_bytes(self) -> Option<Vec<u8>> {
        match self {
            Value::Blob(b) => Some(b),
            Value::Text(s) => Some(s.into_bytes()),
            _ => None,
        }
    }

    fn class(&self) -> u8 {
        match self {
            Value::Null => 0,
            Value::Integer(_) | Value::Real(_) => 1,
            Value::Text(_) => 2,
            Value::Blob(_) => 3,
        }
    }
}

/// SQLite's order between two values under the BINARY collation.
pub fn compare(a: &Value, b: &Value) -> Ordering {
    match (a, b) {
        (Value::Integer(x), Value::Integer(y)) => x.cmp(y),
        (Value::Integer(x), Value::Real(y)) => (*x as f64).total_cmp(y),
        (Value::Real(x), Value::Integer(y)) => x.total_cmp(&(*y as f64)),
        (Value::Real(x), Value::Real(y)) => x.total_cmp(y),
        (Value::Text(x), Value::Text(y)) => x.as_bytes().cmp(y.as_bytes()),
        (Value::Blob(x), Value::Blob(y)) => x.cmp(y),
        _ => a.class().cmp(&b.class()),
    }
}

#[derive(Clone, Copy, PartialEq, Eq)]
enum Encoding {
    Utf8,
    Utf16Le,
    Utf16Be,
}

/// A database file opened for reading.
pub struct Db {
    file: ReadAt,
    page_size: usize,
    usable: usize,
    page_count: u32,
    encoding: Encoding,
    cache: Mutex<Lru<u32, Arc<[u8]>>>,
    wal: Option<Wal>,
}

/// The committed frames of a write-ahead log: the newest copy of each page.
struct Wal {
    file: ReadAt,
    frames: HashMap<u32, u64>,
}

pub(crate) fn be16(b: &[u8], at: usize) -> Result<u16> {
    b.get(at..at + 2)
        .map(|s| u16::from_be_bytes([s[0], s[1]]))
        .ok_or_else(|| Error::format("page field out of bounds"))
}

pub(crate) fn be32(b: &[u8], at: usize) -> Result<u32> {
    b.get(at..at + 4)
        .map(|s| u32::from_be_bytes([s[0], s[1], s[2], s[3]]))
        .ok_or_else(|| Error::format("page field out of bounds"))
}

/// A SQLite varint at `at`: big-endian, seven bits a byte, the ninth byte
/// whole.
pub(crate) fn varint(b: &[u8], at: &mut usize) -> Result<u64> {
    let mut value = 0u64;
    for i in 0..9 {
        let Some(&byte) = b.get(*at) else {
            return Err(Error::format("varint runs off the page"));
        };
        *at += 1;
        if i == 8 {
            return Ok((value << 8) | u64::from(byte));
        }
        value = (value << 7) | u64::from(byte & 0x7f);
        if byte & 0x80 == 0 {
            return Ok(value);
        }
    }
    unreachable!()
}

/// What a b-tree page is.
#[derive(Clone, Copy, PartialEq, Eq, Debug)]
enum Kind {
    IndexInterior,
    TableInterior,
    IndexLeaf,
    TableLeaf,
}

struct Page {
    data: Arc<[u8]>,
    kind: Kind,
    cells: usize,
    /// Where the cell pointer array starts.
    pointers: usize,
    right: u32,
}

impl Page {
    fn cell(&self, i: usize) -> Result<usize> {
        let at = usize::from(be16(&self.data, self.pointers + 2 * i)?);
        if at >= self.data.len() {
            return Err(Error::format("cell pointer past the page"));
        }
        Ok(at)
    }
}

/// A row's or index entry's payload: the part on its page and where the
/// rest continues.
pub struct Payload {
    page: Arc<[u8]>,
    start: usize,
    local: usize,
    total: usize,
    overflow: u32,
}

impl Db {
    pub fn open(path: &Path) -> Result<Db> {
        let file = ReadAt::open(path)?;
        let mut head = [0u8; 100];
        if file.len() < 100 {
            return Err(Error::format("not a SQLite database"));
        }
        file.read_exact_at(&mut head, 0)?;
        if &head[0..16] != b"SQLite format 3\0" {
            return Err(Error::format("not a SQLite database"));
        }
        let page_size = match be16(&head, 16)? {
            1 => 65_536,
            n if n.is_power_of_two() && n >= 512 => usize::from(n),
            _ => return Err(Error::format("bad page size")),
        };
        let reserved = usize::from(head[20]);
        let usable = page_size - reserved;
        if usable < 480 {
            return Err(Error::format("bad reserved space"));
        }
        let encoding = match be32(&head, 56)? {
            0 | 1 => Encoding::Utf8,
            2 => Encoding::Utf16Le,
            3 => Encoding::Utf16Be,
            _ => return Err(Error::format("bad text encoding")),
        };
        let counted = be32(&head, 28)?;
        let mut page_count = if counted != 0 && be32(&head, 92)? == be32(&head, 24)? {
            counted
        } else {
            (file.len() / page_size as u64) as u32
        };
        let mut wal = None;
        if head[18] == 2 || head[19] == 2 {
            let mut wal_path = path.as_os_str().to_owned();
            wal_path.push("-wal");
            if let Ok(wal_file) = ReadAt::open(Path::new(&wal_path))
                && let Some((frames, count)) = read_wal(&wal_file, page_size)?
            {
                page_count = count;
                wal = Some(Wal {
                    file: wal_file,
                    frames,
                });
            }
        }
        Ok(Db {
            file,
            page_size,
            usable,
            page_count,
            encoding,
            cache: Mutex::new(Lru::new(PAGE_CACHE)),
            wal,
        })
    }

    fn raw_page(&self, number: u32) -> Result<Arc<[u8]>> {
        if number == 0 || number > self.page_count {
            return Err(Error::format(format!(
                "page {number} is not in the database"
            )));
        }
        if let Some(page) = self
            .cache
            .lock()
            .unwrap_or_else(|e| e.into_inner())
            .get(&number)
        {
            return Ok(page);
        }
        let mut buf = vec![0u8; self.page_size];
        match self
            .wal
            .as_ref()
            .and_then(|wal| Some((wal, *wal.frames.get(&number)?)))
        {
            Some((wal, offset)) => wal.file.read_exact_at(&mut buf, offset)?,
            None => self
                .file
                .read_exact_at(&mut buf, u64::from(number - 1) * self.page_size as u64)?,
        }
        let page: Arc<[u8]> = buf.into();
        self.cache.lock().unwrap_or_else(|e| e.into_inner()).insert(
            number,
            page.clone(),
            self.page_size,
        );
        Ok(page)
    }

    fn page(&self, number: u32) -> Result<Page> {
        let data = self.raw_page(number)?;
        let at = if number == 1 { 100 } else { 0 };
        let kind = match data[at] {
            2 => Kind::IndexInterior,
            5 => Kind::TableInterior,
            10 => Kind::IndexLeaf,
            13 => Kind::TableLeaf,
            other => return Err(Error::format(format!("page {number} has type {other}"))),
        };
        let interior = matches!(kind, Kind::IndexInterior | Kind::TableInterior);
        let cells = usize::from(be16(&data, at + 3)?);
        let pointers = at + if interior { 12 } else { 8 };
        if pointers + 2 * cells > self.usable {
            return Err(Error::format("cell pointers overrun the page"));
        }
        let right = if interior { be32(&data, at + 8)? } else { 0 };
        Ok(Page {
            data,
            kind,
            cells,
            pointers,
            right,
        })
    }

    /// The payload of a cell whose payload starts at `start`.
    fn payload(&self, page: &Page, start: usize, total: usize) -> Result<Payload> {
        let u = self.usable;
        let max_local = match page.kind {
            Kind::TableLeaf | Kind::TableInterior => u - 35,
            _ => (u - 12) * 64 / 255 - 23,
        };
        let (local, overflow) = if total <= max_local {
            (total, 0)
        } else {
            let min_local = (u - 12) * 32 / 255 - 23;
            let k = min_local + (total - min_local) % (u - 4);
            let local = if k <= max_local { k } else { min_local };
            (local, be32(&page.data, start + local)?)
        };
        if start + local > u {
            return Err(Error::format("cell runs past the page"));
        }
        Ok(Payload {
            page: page.data.clone(),
            start,
            local,
            total,
            overflow,
        })
    }

    /// The whole payload, its overflow chain followed.
    pub fn read_payload(&self, payload: &Payload) -> Result<Vec<u8>> {
        let mut out = Vec::with_capacity(payload.total);
        out.extend_from_slice(&payload.page[payload.start..payload.start + payload.local]);
        let mut next = payload.overflow;
        let mut hops = 0usize;
        while out.len() < payload.total {
            if next == 0 || hops > self.page_count as usize {
                return Err(Error::format("overflow chain ends early"));
            }
            let page = self.raw_page(next)?;
            let take = (payload.total - out.len()).min(self.usable - 4);
            out.extend_from_slice(&page[4..4 + take]);
            next = be32(&page, 0)?;
            hops += 1;
        }
        Ok(out)
    }

    /// The values of a record.
    pub fn record(&self, payload: &Payload) -> Result<Vec<Value>> {
        let bytes = self.read_payload(payload)?;
        self.decode_record(&bytes, usize::MAX)
    }

    /// The first `columns` values of a record, read from the page alone
    /// when they lie there.
    pub fn record_prefix(&self, payload: &Payload, columns: usize) -> Result<Vec<Value>> {
        let local = &payload.page[payload.start..payload.start + payload.local];
        match self.decode_record(local, columns) {
            Ok(values) => Ok(values),
            Err(_) if payload.local < payload.total => {
                let bytes = self.read_payload(payload)?;
                self.decode_record(&bytes, columns)
            }
            Err(error) => Err(error),
        }
    }

    fn decode_record(&self, bytes: &[u8], columns: usize) -> Result<Vec<Value>> {
        let mut at = 0;
        let header_len = varint(bytes, &mut at)? as usize;
        if header_len > bytes.len() {
            return Err(Error::format("record header past its payload"));
        }
        let mut types = Vec::new();
        while at < header_len && types.len() < columns {
            types.push(varint(bytes, &mut at)?);
        }
        let mut body = header_len;
        let mut values = Vec::with_capacity(types.len());
        for serial in types {
            let size = match serial {
                0 | 8 | 9 | 10 | 11 => 0,
                1..=4 => serial as usize,
                5 => 6,
                6 | 7 => 8,
                n if n % 2 == 0 => ((n - 12) / 2) as usize,
                n => ((n - 13) / 2) as usize,
            };
            let field = bytes
                .get(body..body + size)
                .ok_or_else(|| Error::format("record field past its payload"))?;
            body += size;
            values.push(match serial {
                0 | 10 | 11 => Value::Null,
                8 => Value::Integer(0),
                9 => Value::Integer(1),
                1..=6 => {
                    let mut v: i64 = if field[0] & 0x80 != 0 { -1 } else { 0 };
                    for &b in field {
                        v = (v << 8) | i64::from(b);
                    }
                    Value::Integer(v)
                }
                7 => Value::Real(f64::from_bits(u64::from_be_bytes(
                    field.try_into().unwrap(),
                ))),
                n if n % 2 == 0 => Value::Blob(field.to_vec()),
                _ => Value::Text(self.text(field)),
            });
        }
        Ok(values)
    }

    fn text(&self, field: &[u8]) -> String {
        match self.encoding {
            Encoding::Utf8 => String::from_utf8_lossy(field).into_owned(),
            Encoding::Utf16Le | Encoding::Utf16Be => {
                let units: Vec<u16> = field
                    .as_chunks::<2>()
                    .0
                    .iter()
                    .map(|c| {
                        if self.encoding == Encoding::Utf16Le {
                            u16::from_le_bytes([c[0], c[1]])
                        } else {
                            u16::from_be_bytes([c[0], c[1]])
                        }
                    })
                    .collect();
                String::from_utf16_lossy(&units)
            }
        }
    }

    /// The row with `rowid` in the table rooted at `root`.
    pub fn table_row(&self, root: u32, rowid: i64) -> Result<Option<Payload>> {
        let mut number = root;
        for _ in 0..64 {
            let page = self.page(number)?;
            match page.kind {
                Kind::TableInterior => {
                    // The first cell whose key is at least the rowid.
                    let (mut lo, mut hi) = (0usize, page.cells);
                    while lo < hi {
                        let mid = (lo + hi) / 2;
                        let mut at = page.cell(mid)? + 4;
                        let key = varint(&page.data, &mut at)? as i64;
                        if key < rowid {
                            lo = mid + 1;
                        } else {
                            hi = mid;
                        }
                    }
                    number = if lo == page.cells {
                        page.right
                    } else {
                        be32(&page.data, page.cell(lo)?)?
                    };
                }
                Kind::TableLeaf => {
                    let (mut lo, mut hi) = (0usize, page.cells);
                    while lo < hi {
                        let mid = (lo + hi) / 2;
                        let mut at = page.cell(mid)?;
                        let total = varint(&page.data, &mut at)? as usize;
                        let key = varint(&page.data, &mut at)? as i64;
                        match key.cmp(&rowid) {
                            Ordering::Less => lo = mid + 1,
                            Ordering::Greater => hi = mid,
                            Ordering::Equal => return self.payload(&page, at, total).map(Some),
                        }
                    }
                    return Ok(None);
                }
                _ => return Err(Error::format("an index page inside a table")),
            }
        }
        Err(Error::format("table b-tree too deep"))
    }

    /// Each row of the table rooted at `root`, in rowid order, until `visit`
    /// answers `false`.
    pub fn scan_table(
        &self,
        root: u32,
        visit: &mut dyn FnMut(i64, &Payload) -> Result<bool>,
    ) -> Result<()> {
        self.scan_from(root, visit, 0).map(|_| ())
    }

    fn scan_from(
        &self,
        number: u32,
        visit: &mut dyn FnMut(i64, &Payload) -> Result<bool>,
        depth: usize,
    ) -> Result<bool> {
        if depth > 64 {
            return Err(Error::format("table b-tree too deep"));
        }
        let page = self.page(number)?;
        match page.kind {
            Kind::TableInterior => {
                for i in 0..page.cells {
                    let child = be32(&page.data, page.cell(i)?)?;
                    if !self.scan_from(child, visit, depth + 1)? {
                        return Ok(false);
                    }
                }
                self.scan_from(page.right, visit, depth + 1)
            }
            Kind::TableLeaf => {
                for i in 0..page.cells {
                    let mut at = page.cell(i)?;
                    let total = varint(&page.data, &mut at)? as usize;
                    let rowid = varint(&page.data, &mut at)? as i64;
                    let payload = self.payload(&page, at, total)?;
                    if !visit(rowid, &payload)? {
                        return Ok(false);
                    }
                }
                Ok(true)
            }
            _ => Err(Error::format("an index page inside a table")),
        }
    }

    /// The entry of the index rooted at `root` whose first columns equal
    /// `key`, as its values.
    pub fn index_find(&self, root: u32, key: &[Value]) -> Result<Option<Vec<Value>>> {
        let mut number = root;
        for _ in 0..64 {
            let page = self.page(number)?;
            let interior = match page.kind {
                Kind::IndexInterior => true,
                Kind::IndexLeaf => false,
                _ => return Err(Error::format("a table page inside an index")),
            };
            let (mut lo, mut hi) = (0usize, page.cells);
            while lo < hi {
                let mid = (lo + hi) / 2;
                let mut at = page.cell(mid)? + if interior { 4 } else { 0 };
                let total = varint(&page.data, &mut at)? as usize;
                let payload = self.payload(&page, at, total)?;
                let entry = self.record_prefix(&payload, usize::MAX)?;
                let order = key
                    .iter()
                    .zip(&entry)
                    .map(|(a, b)| compare(a, b))
                    .find(|o| o.is_ne())
                    .unwrap_or(Ordering::Equal);
                match order {
                    Ordering::Less => hi = mid,
                    Ordering::Greater => lo = mid + 1,
                    Ordering::Equal => return Ok(Some(entry)),
                }
            }
            if !interior {
                return Ok(None);
            }
            number = if lo == page.cells {
                page.right
            } else {
                be32(&page.data, page.cell(lo)?)?
            };
        }
        Err(Error::format("index b-tree too deep"))
    }

    /// The schema table: `(type, name, table, root page, sql)` per object.
    pub fn schema(&self) -> Result<Vec<SchemaObject>> {
        let mut out = Vec::new();
        self.scan_table(1, &mut |_, payload| {
            let values = self.record(payload)?;
            let text = |i: usize| {
                values
                    .get(i)
                    .and_then(Value::as_text)
                    .unwrap_or("")
                    .to_owned()
            };
            out.push(SchemaObject {
                kind: text(0),
                name: text(1),
                table: text(2),
                root: values.get(3).and_then(Value::as_i64).unwrap_or(0) as u32,
                sql: text(4),
            });
            Ok(true)
        })?;
        Ok(out)
    }
}

/// One object of the schema table.
#[derive(Clone, Debug)]
pub struct SchemaObject {
    pub kind: String,
    pub name: String,
    pub table: String,
    pub root: u32,
    pub sql: String,
}

impl SchemaObject {
    /// The columns a `CREATE TABLE` or `CREATE INDEX` statement lists, in
    /// order, lowercased; for a table, also which one aliases the rowid.
    pub fn columns(&self) -> (Vec<String>, Option<usize>) {
        let sql = &self.sql;
        let Some(open) = sql.find('(') else {
            return (Vec::new(), None);
        };
        let mut depth = 0usize;
        let mut items = Vec::new();
        let mut current = String::new();
        let mut quote: Option<char> = None;
        for c in sql[open + 1..].chars() {
            if let Some(q) = quote {
                current.push(c);
                if c == q {
                    quote = None;
                }
                continue;
            }
            match c {
                '"' | '`' | '\'' => {
                    quote = Some(c);
                    current.push(c);
                }
                '[' => {
                    quote = Some(']');
                    current.push(c);
                }
                '(' => {
                    depth += 1;
                    current.push(c);
                }
                ')' if depth == 0 => break,
                ')' => {
                    depth -= 1;
                    current.push(c);
                }
                ',' if depth == 0 => items.push(std::mem::take(&mut current)),
                c => current.push(c),
            }
        }
        items.push(current);
        let mut names = Vec::new();
        let mut alias = None;
        for item in items {
            let item = item.trim();
            let first = item
                .split_whitespace()
                .next()
                .unwrap_or("")
                .to_ascii_lowercase();
            if matches!(
                first.as_str(),
                "constraint" | "primary" | "unique" | "check" | "foreign" | ""
            ) {
                continue;
            }
            let name = unquote(item);
            let rest = item.to_ascii_lowercase();
            if self.kind == "table"
                && rest.split_whitespace().nth(1) == Some("integer")
                && rest.contains("primary key")
            {
                alias = Some(names.len());
            }
            names.push(name);
        }
        (names, alias)
    }
}

fn unquote(item: &str) -> String {
    let item = item.trim();
    let mut chars = item.chars();
    match chars.next() {
        Some(q @ ('"' | '`' | '\'')) => item[1..].split(q).next().unwrap_or(""),
        Some('[') => item[1..].split(']').next().unwrap_or(""),
        _ => item
            .split(|c: char| c.is_whitespace() || c == '(')
            .next()
            .unwrap_or(""),
    }
    .to_ascii_lowercase()
}

/// The page of each frame up to the last commit of a valid log, and the
/// database's page count at that commit; `None` for an empty log.
fn read_wal(file: &ReadAt, page_size: usize) -> Result<Option<(HashMap<u32, u64>, u32)>> {
    if file.len() < 32 {
        return Ok(None);
    }
    let header = file.read_vec(0, 32)?;
    let magic = be32(&header, 0)?;
    if magic & !1 != 0x377f_0682 || be32(&header, 8)? as usize != page_size {
        return Ok(None);
    }
    let big = magic & 1 == 1;
    let (salt1, salt2) = (be32(&header, 16)?, be32(&header, 20)?);
    let mut sum = checksum(&header[0..24], (0, 0), big);
    if sum != (be32(&header, 24)?, be32(&header, 28)?) {
        return Ok(None);
    }
    let frame_len = 24 + page_size as u64;
    let mut frames = HashMap::new();
    let mut pending = Vec::new();
    let mut committed = None;
    let mut offset = 32u64;
    while offset + frame_len <= file.len() {
        let frame = file.read_vec(offset, frame_len as usize)?;
        if be32(&frame, 8)? != salt1 || be32(&frame, 12)? != salt2 {
            break;
        }
        sum = checksum(&frame[0..8], sum, big);
        sum = checksum(&frame[24..], sum, big);
        if sum != (be32(&frame, 16)?, be32(&frame, 20)?) {
            break;
        }
        pending.push((be32(&frame, 0)?, offset + 24));
        let size = be32(&frame, 4)?;
        if size != 0 {
            frames.extend(pending.drain(..));
            committed = Some(size);
        }
        offset += frame_len;
    }
    Ok(committed.map(|count| (frames, count)))
}

fn checksum(data: &[u8], (mut s1, mut s2): (u32, u32), big: bool) -> (u32, u32) {
    for pair in data.as_chunks::<8>().0 {
        let word = |b: &[u8]| {
            let b = [b[0], b[1], b[2], b[3]];
            if big {
                u32::from_be_bytes(b)
            } else {
                u32::from_le_bytes(b)
            }
        };
        s1 = s1.wrapping_add(word(&pair[0..4])).wrapping_add(s2);
        s2 = s2.wrapping_add(word(&pair[4..8])).wrapping_add(s1);
    }
    (s1, s2)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn columns_come_from_create_statements() {
        let object = SchemaObject {
            kind: "table".into(),
            name: "tiles".into(),
            table: "tiles".into(),
            root: 2,
            sql: "CREATE TABLE \"tiles\" (id INTEGER PRIMARY KEY, [zoom_level] integer, `tile_column` integer, tile_row integer, tile_data blob, UNIQUE (zoom_level, tile_column))".into(),
        };
        let (columns, alias) = object.columns();
        assert_eq!(
            columns,
            ["id", "zoom_level", "tile_column", "tile_row", "tile_data"]
        );
        assert_eq!(alias, Some(0));
        let index = SchemaObject {
            kind: "index".into(),
            sql: "CREATE UNIQUE INDEX tile_index on tiles (zoom_level, tile_column, tile_row)"
                .into(),
            ..object
        };
        assert_eq!(index.columns().0, ["zoom_level", "tile_column", "tile_row"]);
    }

    #[test]
    fn values_order_like_sqlite() {
        assert_eq!(
            compare(&Value::Integer(2), &Value::Real(2.5)),
            Ordering::Less
        );
        assert_eq!(compare(&Value::Null, &Value::Integer(-5)), Ordering::Less);
        assert_eq!(
            compare(&Value::Text("b".into()), &Value::Blob(vec![0])),
            Ordering::Less
        );
    }
}
