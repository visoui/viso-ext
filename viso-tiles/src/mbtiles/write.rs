//! The write side of SQLite's file format, for databases built once from
//! sorted rows: pages appended in order, b-trees grown leaf level first,
//! payloads spilling into overflow chains, the schema table and header
//! written last onto page 1.

use std::fs::File;
use std::io::{BufWriter, Seek, SeekFrom, Write};

use crate::{Error, Result};

pub const PAGE_SIZE: usize = 4096;
/// The page holding the byte at 1 GiB, which SQLite keeps for its file
/// locks and never uses.
const LOCK_PAGE: u32 = (1 << 30) / PAGE_SIZE as u32 + 1;
const MBTILES_APPLICATION_ID: u32 = 0x4d50_4258;
const TABLE_LEAF: u8 = 13;
const TABLE_INTERIOR: u8 = 5;
const INDEX_LEAF: u8 = 10;
const INDEX_INTERIOR: u8 = 2;

/// A value to store in a record.
pub enum Field<'a> {
    Integer(i64),
    Text(&'a str),
    Blob(&'a [u8]),
}

pub fn put_varint(mut v: u64, out: &mut Vec<u8>) {
    if v > 0x00ff_ffff_ffff_ffff {
        let mut buf = [0u8; 9];
        buf[8] = v as u8;
        v >>= 8;
        for i in (0..8).rev() {
            buf[i] = (v as u8 & 0x7f) | 0x80;
            v >>= 7;
        }
        out.extend_from_slice(&buf);
        return;
    }
    let mut buf = [0u8; 9];
    let mut n = 0;
    loop {
        buf[n] = (v as u8 & 0x7f) | 0x80;
        n += 1;
        v >>= 7;
        if v == 0 {
            break;
        }
    }
    buf[0] &= 0x7f;
    out.extend(buf[..n].iter().rev());
}

fn varint_len(v: u64) -> usize {
    let mut out = Vec::new();
    put_varint(v, &mut out);
    out.len()
}

/// A record's bytes: the header of serial types, then the values.
pub fn record(fields: &[Field<'_>]) -> Vec<u8> {
    let mut types = Vec::with_capacity(fields.len() * 2);
    let mut body = Vec::new();
    for field in fields {
        match *field {
            Field::Integer(0) => put_varint(8, &mut types),
            Field::Integer(1) => put_varint(9, &mut types),
            Field::Integer(v) => {
                let (serial, bytes) = match v {
                    -128..=127 => (1, 1),
                    -32_768..=32_767 => (2, 2),
                    -8_388_608..=8_388_607 => (3, 3),
                    -2_147_483_648..=2_147_483_647 => (4, 4),
                    -140_737_488_355_328..=140_737_488_355_327 => (5, 6),
                    _ => (6, 8),
                };
                put_varint(serial, &mut types);
                body.extend_from_slice(&v.to_be_bytes()[8 - bytes..]);
            }
            Field::Text(s) => {
                put_varint(13 + 2 * s.len() as u64, &mut types);
                body.extend_from_slice(s.as_bytes());
            }
            Field::Blob(b) => {
                put_varint(12 + 2 * b.len() as u64, &mut types);
                body.extend_from_slice(b);
            }
        }
    }
    // The header's length counts itself.
    let mut header_len = types.len() + 1;
    while types.len() + varint_len(header_len as u64) != header_len {
        header_len = types.len() + varint_len(header_len as u64);
    }
    let mut out = Vec::with_capacity(header_len + body.len());
    put_varint(header_len as u64, &mut out);
    out.extend_from_slice(&types);
    out.extend_from_slice(&body);
    out
}

/// Appends pages in order, numbering them as it goes.
pub struct Pager {
    out: BufWriter<File>,
    next: u32,
}

impl Pager {
    /// Starts a file whose page 1 is written last.
    pub fn new(file: File) -> Result<Pager> {
        let mut out = BufWriter::with_capacity(1 << 20, file);
        out.write_all(&[0u8; PAGE_SIZE])?;
        Ok(Pager { out, next: 2 })
    }

    fn allocate(&mut self) -> Result<u32> {
        if self.next == LOCK_PAGE {
            self.out.write_all(&[0u8; PAGE_SIZE])?;
            self.next += 1;
        }
        let number = self.next;
        self.next += 1;
        Ok(number)
    }

    /// Writes the next page and answers its number.
    fn push(&mut self, page: &[u8]) -> Result<u32> {
        debug_assert_eq!(page.len(), PAGE_SIZE);
        let number = self.allocate()?;
        self.out.write_all(page)?;
        Ok(number)
    }

    /// The local part of `payload` for a cell of a page of `kind`, with
    /// the rest written to an overflow chain whose first page follows.
    fn spill(&mut self, payload: &[u8], table: bool) -> Result<Vec<u8>> {
        let u = PAGE_SIZE;
        let max_local = if table {
            u - 35
        } else {
            (u - 12) * 64 / 255 - 23
        };
        if payload.len() <= max_local {
            return Ok(payload.to_vec());
        }
        let min_local = (u - 12) * 32 / 255 - 23;
        let k = min_local + (payload.len() - min_local) % (u - 4);
        let local = if k <= max_local { k } else { min_local };
        // The chain is written front to back, so each page knows the
        // number of the one after it: they are allocated consecutively.
        let rest = &payload[local..];
        let chunks: Vec<&[u8]> = rest.chunks(u - 4).collect();
        let mut first = 0u32;
        for (i, chunk) in chunks.iter().enumerate() {
            let number = self.allocate()?;
            if i == 0 {
                first = number;
            }
            let next = if i + 1 < chunks.len() {
                if self.next == LOCK_PAGE {
                    self.next + 1
                } else {
                    self.next
                }
            } else {
                0
            };
            let mut page = vec![0u8; u];
            page[0..4].copy_from_slice(&next.to_be_bytes());
            page[4..4 + chunk.len()].copy_from_slice(chunk);
            self.out.write_all(&page)?;
        }
        let mut cell = payload[..local].to_vec();
        cell.extend_from_slice(&first.to_be_bytes());
        Ok(cell)
    }

    /// Writes page 1 — the header and the schema table's one leaf — and
    /// closes the file.
    pub fn finish(mut self, schema_cells: &[Vec<u8>]) -> Result<u64> {
        let pages = self.next - 1;
        let mut page = vec![0u8; PAGE_SIZE];
        write_header(&mut page, pages);
        let leaf = build_page(TABLE_LEAF, 100, schema_cells, 0)
            .ok_or_else(|| Error::format("the schema does not fit page 1"))?;
        page[100..].copy_from_slice(&leaf[100..]);
        self.out.flush()?;
        let mut file = self.out.into_inner().map_err(|e| e.into_error())?;
        file.seek(SeekFrom::Start(0))?;
        file.write_all(&page)?;
        file.sync_all()?;
        Ok(u64::from(pages) * PAGE_SIZE as u64)
    }
}

fn write_header(page: &mut [u8], pages: u32) {
    page[0..16].copy_from_slice(b"SQLite format 3\0");
    page[16..18].copy_from_slice(&(PAGE_SIZE as u16).to_be_bytes());
    page[18] = 1;
    page[19] = 1;
    page[20] = 0;
    page[21] = 64;
    page[22] = 32;
    page[23] = 32;
    let be =
        |page: &mut [u8], at: usize, v: u32| page[at..at + 4].copy_from_slice(&v.to_be_bytes());
    be(page, 24, 1); // file change counter
    be(page, 28, pages);
    be(page, 32, 0); // freelist trunk
    be(page, 36, 0); // freelist pages
    be(page, 40, 1); // schema cookie
    be(page, 44, 4); // schema format
    be(page, 48, 0); // default cache size
    be(page, 52, 0); // no auto-vacuum
    be(page, 56, 1); // UTF-8
    be(page, 60, 0); // user version
    be(page, 64, 0); // incremental vacuum off
    be(page, 68, MBTILES_APPLICATION_ID);
    be(page, 92, 1); // version-valid-for
    be(page, 96, 3_046_000);
}

/// A b-tree page of `kind` holding `cells` (already encoded), header at
/// `at`; `None` when they do not fit.
fn build_page(kind: u8, at: usize, cells: &[Vec<u8>], right: u32) -> Option<Vec<u8>> {
    let interior = kind == TABLE_INTERIOR || kind == INDEX_INTERIOR;
    let header = if interior { 12 } else { 8 };
    let pointers_end = at + header + 2 * cells.len();
    let content: usize = cells.iter().map(Vec::len).sum();
    if pointers_end + content > PAGE_SIZE {
        return None;
    }
    let mut page = vec![0u8; PAGE_SIZE];
    let mut top = PAGE_SIZE;
    for (i, cell) in cells.iter().enumerate() {
        top -= cell.len();
        page[top..top + cell.len()].copy_from_slice(cell);
        let p = at + header + 2 * i;
        page[p..p + 2].copy_from_slice(&(top as u16).to_be_bytes());
    }
    page[at] = kind;
    page[at + 3..at + 5].copy_from_slice(&(cells.len() as u16).to_be_bytes());
    let start = if top == 65_536 { 0 } else { top as u16 };
    page[at + 5..at + 7].copy_from_slice(&start.to_be_bytes());
    if interior {
        page[at + 8..at + 12].copy_from_slice(&right.to_be_bytes());
    }
    Some(page)
}

fn fits(cells: &[Vec<u8>], extra: usize, interior: bool) -> bool {
    let header = if interior { 12 } else { 8 };
    let used: usize = cells.iter().map(|c| c.len() + 2).sum();
    header + used + extra + 2 <= PAGE_SIZE
}

/// Builds a table b-tree from rows given in rowid order.
pub struct TableBuilder {
    cells: Vec<Vec<u8>>,
    last_rowid: i64,
    /// Leaf pages written, with the largest rowid each holds.
    children: Vec<(u32, i64)>,
}

impl TableBuilder {
    pub fn new() -> TableBuilder {
        TableBuilder {
            cells: Vec::new(),
            last_rowid: 0,
            children: Vec::new(),
        }
    }

    pub fn push(&mut self, pager: &mut Pager, rowid: i64, payload: &[u8]) -> Result<()> {
        if rowid <= self.last_rowid && !(self.children.is_empty() && self.cells.is_empty()) {
            return Err(Error::format("rows must come in rowid order"));
        }
        let mut cell = Vec::with_capacity(payload.len().min(PAGE_SIZE) + 18);
        put_varint(payload.len() as u64, &mut cell);
        put_varint(rowid as u64, &mut cell);
        let local = pager.spill(payload, true)?;
        cell.extend_from_slice(&local);
        if !fits(&self.cells, cell.len(), false) {
            self.flush(pager)?;
        }
        self.cells.push(cell);
        self.last_rowid = rowid;
        Ok(())
    }

    fn flush(&mut self, pager: &mut Pager) -> Result<()> {
        if self.cells.is_empty() {
            return Ok(());
        }
        let page = build_page(TABLE_LEAF, 0, &self.cells, 0)
            .ok_or_else(|| Error::format("a row does not fit a page"))?;
        let number = pager.push(&page)?;
        self.children.push((number, self.last_rowid));
        self.cells.clear();
        Ok(())
    }

    /// Writes the interior levels and answers the root page.
    pub fn finish(mut self, pager: &mut Pager) -> Result<u32> {
        self.flush(pager)?;
        if self.children.is_empty() {
            let page = build_page(TABLE_LEAF, 0, &[], 0).expect("an empty page fits");
            return pager.push(&page);
        }
        let mut level = std::mem::take(&mut self.children);
        // A cell is a page number and a key of at most nine bytes; pages
        // share the children evenly, so none is left with only a right
        // pointer.
        let per_page = (PAGE_SIZE - 12) / (4 + 9 + 2) + 1;
        while level.len() > 1 {
            let pages = level.len().div_ceil(per_page);
            let chunk = level.len().div_ceil(pages);
            let mut next = Vec::with_capacity(pages);
            for children in level.chunks(chunk) {
                let (&(right, key), rest) = children.split_last().expect("a chunk has children");
                let cells: Vec<Vec<u8>> = rest
                    .iter()
                    .map(|&(child, key)| {
                        let mut cell = child.to_be_bytes().to_vec();
                        put_varint(key as u64, &mut cell);
                        cell
                    })
                    .collect();
                let page =
                    build_page(TABLE_INTERIOR, 0, &cells, right).expect("interior cells fit");
                next.push((pager.push(&page)?, key));
            }
            level = next;
        }
        Ok(level[0].0)
    }
}

/// Builds an index b-tree from entries given in key order. Unlike a
/// table's, an index's interior cells are entries themselves: one entry
/// rises between each pair of pages.
pub struct IndexBuilder {
    keys: Vec<Vec<u8>>,
}

impl IndexBuilder {
    pub fn new() -> IndexBuilder {
        IndexBuilder { keys: Vec::new() }
    }

    pub fn push(&mut self, payload: Vec<u8>) {
        self.keys.push(payload);
    }

    pub fn finish(self, pager: &mut Pager) -> Result<u32> {
        // Leaf level: (key cells per page), with the separators between.
        let mut cells: Vec<Vec<u8>> = Vec::new();
        let mut pages: Vec<u32> = Vec::new();
        let mut separators: Vec<Vec<u8>> = Vec::new();
        let count = self.keys.len();
        for (i, key) in self.keys.into_iter().enumerate() {
            let mut cell = Vec::with_capacity(key.len() + 2);
            put_varint(key.len() as u64, &mut cell);
            cell.extend_from_slice(&pager.spill(&key, false)?);
            if fits(&cells, cell.len(), false) || cells.is_empty() {
                cells.push(cell);
                continue;
            }
            if i + 1 == count {
                // The last entry cannot rise, with no page after it: the
                // one before it does, and the last starts the last page.
                let previous = cells.pop().expect("a full page has cells");
                let page = build_page(INDEX_LEAF, 0, &cells, 0).expect("leaf cells fit");
                pages.push(pager.push(&page)?);
                separators.push(previous);
                cells.clear();
                cells.push(cell);
            } else {
                let page = build_page(INDEX_LEAF, 0, &cells, 0).expect("leaf cells fit");
                pages.push(pager.push(&page)?);
                cells.clear();
                separators.push(cell);
            }
        }
        let page = build_page(INDEX_LEAF, 0, &cells, 0).expect("leaf cells fit");
        pages.push(pager.push(&page)?);

        // Interior levels: separator i sits between pages i and i + 1.
        while pages.len() > 1 {
            let mut next_pages = Vec::new();
            let mut next_separators = Vec::new();
            let mut cells: Vec<Vec<u8>> = Vec::new();
            for (i, separator) in separators.iter().enumerate() {
                let mut cell = pages[i].to_be_bytes().to_vec();
                cell.extend_from_slice(separator);
                if fits(&cells, cell.len(), true) || cells.is_empty() {
                    cells.push(cell);
                    continue;
                }
                if i + 1 < separators.len() {
                    // Page i closes this interior page; its separator rises.
                    let page = build_page(INDEX_INTERIOR, 0, &cells, pages[i])
                        .expect("interior cells fit");
                    next_pages.push(pager.push(&page)?);
                    next_separators.push(separator.clone());
                    cells.clear();
                } else {
                    // The last separator must not leave the last page empty:
                    // the one before it rises instead.
                    let previous = cells.pop().expect("a full page has cells");
                    let page = build_page(INDEX_INTERIOR, 0, &cells, pages[i - 1])
                        .expect("interior cells fit");
                    next_pages.push(pager.push(&page)?);
                    next_separators.push(previous[4..].to_vec());
                    cells.clear();
                    cells.push(cell);
                }
            }
            let page = build_page(INDEX_INTERIOR, 0, &cells, *pages.last().unwrap())
                .expect("interior cells fit");
            next_pages.push(pager.push(&page)?);
            pages = next_pages;
            separators = next_separators;
        }
        Ok(pages[0])
    }
}

/// A schema-table cell for an object.
pub fn schema_cell(
    rowid: i64,
    kind: &str,
    name: &str,
    table: &str,
    root: u32,
    sql: &str,
) -> Vec<u8> {
    let payload = record(&[
        Field::Text(kind),
        Field::Text(name),
        Field::Text(table),
        Field::Integer(i64::from(root)),
        Field::Text(sql),
    ]);
    let mut cell = Vec::new();
    put_varint(payload.len() as u64, &mut cell);
    put_varint(rowid as u64, &mut cell);
    cell.extend_from_slice(&payload);
    cell
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn varints_match_the_reader() {
        for v in [
            0u64,
            1,
            127,
            128,
            16_383,
            16_384,
            1 << 40,
            u64::MAX >> 8,
            u64::MAX,
        ] {
            let mut out = Vec::new();
            put_varint(v, &mut out);
            let mut at = 0;
            assert_eq!(
                super::super::sqlite::varint(&out, &mut at).unwrap(),
                v,
                "{v}"
            );
            assert_eq!(at, out.len());
        }
    }
}
