//! The container the crate's files share: a magic, a version and a table
//! of tagged sections, each holding little-endian arrays or varint
//! streams. Sections start on 8-byte boundaries, so arrays could be viewed
//! in place.
//!
//! ```text
//! magic [4] | version u32 | sections u32 | (tag [4], offset u64, len u64)*
//! ```

use std::fmt;

/// Why a file could not be read.
#[derive(Clone, Debug, PartialEq, Eq)]
pub enum FormatError {
    /// Not a file of this kind.
    Magic,
    /// Written by a newer version of the crate.
    Version(u32),
    /// A section the file must have is not there.
    Missing(&'static str),
    /// The bytes contradict themselves.
    Corrupt(&'static str),
}

impl fmt::Display for FormatError {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self {
            FormatError::Magic => write!(f, "not a file of this kind"),
            FormatError::Version(v) => write!(f, "written by a newer version (format {v})"),
            FormatError::Missing(tag) => write!(f, "section {tag} is missing"),
            FormatError::Corrupt(what) => write!(f, "corrupt: {what}"),
        }
    }
}

impl std::error::Error for FormatError {}

pub type Result<T> = std::result::Result<T, FormatError>;

/// Collects sections, then writes them out.
pub(crate) struct Writer {
    magic: [u8; 4],
    version: u32,
    sections: Vec<([u8; 4], Vec<u8>)>,
}

impl Writer {
    pub fn new(magic: [u8; 4], version: u32) -> Writer {
        Writer {
            magic,
            version,
            sections: Vec::new(),
        }
    }

    pub fn section(&mut self, tag: &[u8; 4], bytes: Vec<u8>) {
        self.sections.push((*tag, bytes));
    }

    pub fn u32s(&mut self, tag: &[u8; 4], values: &[u32]) {
        let mut out = Vec::with_capacity(values.len() * 4);
        for v in values {
            out.extend_from_slice(&v.to_le_bytes());
        }
        self.section(tag, out);
    }

    pub fn i32s(&mut self, tag: &[u8; 4], values: &[i32]) {
        let mut out = Vec::with_capacity(values.len() * 4);
        for v in values {
            out.extend_from_slice(&v.to_le_bytes());
        }
        self.section(tag, out);
    }

    pub fn u16s(&mut self, tag: &[u8; 4], values: &[u16]) {
        let mut out = Vec::with_capacity(values.len() * 2);
        for v in values {
            out.extend_from_slice(&v.to_le_bytes());
        }
        self.section(tag, out);
    }

    pub fn finish(self) -> Vec<u8> {
        let head = 12 + self.sections.len() * 20;
        let mut offset = head.next_multiple_of(8);
        let mut table = Vec::with_capacity(self.sections.len());
        for (tag, bytes) in &self.sections {
            table.push((*tag, offset, bytes.len()));
            offset = (offset + bytes.len()).next_multiple_of(8);
        }
        let mut out = Vec::with_capacity(offset);
        out.extend_from_slice(&self.magic);
        out.extend_from_slice(&self.version.to_le_bytes());
        out.extend_from_slice(&(self.sections.len() as u32).to_le_bytes());
        for (tag, offset, len) in &table {
            out.extend_from_slice(tag);
            out.extend_from_slice(&(*offset as u64).to_le_bytes());
            out.extend_from_slice(&(*len as u64).to_le_bytes());
        }
        for ((_, bytes), (_, offset, _)) in self.sections.iter().zip(&table) {
            out.resize(*offset, 0);
            out.extend_from_slice(bytes);
        }
        out.resize(offset, 0);
        out
    }
}

/// A file's sections, found.
pub(crate) struct Reader<'a> {
    bytes: &'a [u8],
    table: Vec<([u8; 4], usize, usize)>,
}

impl<'a> Reader<'a> {
    pub fn new(bytes: &'a [u8], magic: [u8; 4], max_version: u32) -> Result<Reader<'a>> {
        if bytes.len() < 12 || bytes[..4] != magic {
            return Err(FormatError::Magic);
        }
        let version = u32::from_le_bytes(bytes[4..8].try_into().unwrap());
        if version > max_version {
            return Err(FormatError::Version(version));
        }
        let count = u32::from_le_bytes(bytes[8..12].try_into().unwrap()) as usize;
        if 12 + count * 20 > bytes.len() {
            return Err(FormatError::Corrupt("section table"));
        }
        let mut table = Vec::with_capacity(count);
        for i in 0..count {
            let at = 12 + i * 20;
            let tag: [u8; 4] = bytes[at..at + 4].try_into().unwrap();
            let offset = u64::from_le_bytes(bytes[at + 4..at + 12].try_into().unwrap());
            let len = u64::from_le_bytes(bytes[at + 12..at + 20].try_into().unwrap());
            if offset
                .checked_add(len)
                .is_none_or(|end| end > bytes.len() as u64)
            {
                return Err(FormatError::Corrupt("section past the end"));
            }
            table.push((tag, offset as usize, len as usize));
        }
        Ok(Reader { bytes, table })
    }

    pub fn get(&self, tag: &[u8; 4]) -> Option<&'a [u8]> {
        self.table
            .iter()
            .find(|(t, _, _)| t == tag)
            .map(|&(_, offset, len)| &self.bytes[offset..offset + len])
    }

    pub fn section(&self, tag: &'static [u8; 4]) -> Result<&'a [u8]> {
        self.get(tag).ok_or(FormatError::Missing(
            std::str::from_utf8(tag).unwrap_or("?"),
        ))
    }

    pub fn u32s(&self, tag: &'static [u8; 4]) -> Result<Vec<u32>> {
        let bytes = self.section(tag)?;
        if !bytes.len().is_multiple_of(4) {
            return Err(FormatError::Corrupt("array length"));
        }
        Ok(bytes
            .as_chunks::<4>()
            .0
            .iter()
            .map(|c| u32::from_le_bytes(*c))
            .collect())
    }

    pub fn i32s(&self, tag: &'static [u8; 4]) -> Result<Vec<i32>> {
        let bytes = self.section(tag)?;
        if !bytes.len().is_multiple_of(4) {
            return Err(FormatError::Corrupt("array length"));
        }
        Ok(bytes
            .as_chunks::<4>()
            .0
            .iter()
            .map(|c| i32::from_le_bytes(*c))
            .collect())
    }

    pub fn u16s(&self, tag: &'static [u8; 4]) -> Result<Vec<u16>> {
        let bytes = self.section(tag)?;
        if !bytes.len().is_multiple_of(2) {
            return Err(FormatError::Corrupt("array length"));
        }
        Ok(bytes
            .as_chunks::<2>()
            .0
            .iter()
            .map(|c| u16::from_le_bytes(*c))
            .collect())
    }
}

#[inline]
pub(crate) fn put_varint(out: &mut Vec<u8>, mut v: u64) {
    while v >= 0x80 {
        out.push(v as u8 | 0x80);
        v >>= 7;
    }
    out.push(v as u8);
}

/// A varint at `*at`, or `None` past the end or at an overlong one.
#[inline]
pub(crate) fn get_varint(bytes: &[u8], at: &mut usize) -> Option<u64> {
    let b = *bytes.get(*at)?;
    *at += 1;
    if b < 0x80 {
        return Some(u64::from(b));
    }
    let mut value = u64::from(b & 0x7f);
    let mut shift = 7;
    loop {
        let b = *bytes.get(*at)?;
        *at += 1;
        value |= u64::from(b & 0x7f) << shift;
        if b < 0x80 {
            return Some(value);
        }
        shift += 7;
        if shift > 63 {
            return None;
        }
    }
}

/// Strings in one pool, addressed by index.
#[derive(Clone, Debug, Default, PartialEq, Eq)]
pub(crate) struct Strings {
    bytes: Vec<u8>,
    /// Start of each string; one more than there are strings.
    starts: Vec<u32>,
}

impl Strings {
    pub fn new() -> Strings {
        Strings {
            bytes: Vec::new(),
            starts: vec![0],
        }
    }

    pub fn push(&mut self, s: &str) -> u32 {
        self.bytes.extend_from_slice(s.as_bytes());
        self.starts.push(self.bytes.len() as u32);
        (self.starts.len() - 2) as u32
    }

    pub fn len(&self) -> usize {
        self.starts.len() - 1
    }

    pub fn get(&self, i: u32) -> &str {
        let i = i as usize;
        match (self.starts.get(i), self.starts.get(i + 1)) {
            // Checked as UTF-8 when read.
            (Some(&a), Some(&b)) => {
                std::str::from_utf8(&self.bytes[a as usize..b as usize]).unwrap_or("")
            }
            _ => "",
        }
    }

    pub fn write(&self, w: &mut Writer, bytes_tag: &[u8; 4], starts_tag: &[u8; 4]) {
        w.section(bytes_tag, self.bytes.clone());
        w.u32s(starts_tag, &self.starts);
    }

    pub fn read(
        r: &Reader<'_>,
        bytes_tag: &'static [u8; 4],
        starts_tag: &'static [u8; 4],
    ) -> Result<Strings> {
        let bytes = r.section(bytes_tag)?.to_vec();
        let starts = r.u32s(starts_tag)?;
        if starts.first() != Some(&0)
            || starts.windows(2).any(|w| w[0] > w[1])
            || *starts.last().unwrap() as usize != bytes.len()
            || std::str::from_utf8(&bytes).is_err()
        {
            return Err(FormatError::Corrupt("string pool"));
        }
        // Every boundary must fall between characters.
        let text = std::str::from_utf8(&bytes).unwrap();
        if starts.iter().any(|&s| !text.is_char_boundary(s as usize)) {
            return Err(FormatError::Corrupt("string pool"));
        }
        Ok(Strings { bytes, starts })
    }

    pub fn heap_bytes(&self) -> usize {
        self.bytes.len() + self.starts.len() * 4
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn sections_round_trip() {
        let mut w = Writer::new(*b"TEST", 2);
        w.u32s(b"AAAA", &[1, 2, 3]);
        w.section(b"BBBB", b"hello".to_vec());
        let mut names = Strings::new();
        names.push("Rue Grimaldi");
        names.push("摩纳哥");
        names.write(&mut w, b"NSTR", b"NIDX");
        let bytes = w.finish();
        assert_eq!(bytes.len() % 8, 0);
        let r = Reader::new(&bytes, *b"TEST", 2).unwrap();
        assert_eq!(r.u32s(b"AAAA").unwrap(), vec![1, 2, 3]);
        assert_eq!(r.section(b"BBBB").unwrap(), b"hello");
        let names = Strings::read(&r, b"NSTR", b"NIDX").unwrap();
        assert_eq!(names.get(1), "摩纳哥");
        assert_eq!(names.len(), 2);
        assert!(matches!(
            Reader::new(&bytes, *b"TEST", 1),
            Err(FormatError::Version(2))
        ));
        assert!(matches!(
            r.section(b"CCCC"),
            Err(FormatError::Missing("CCCC"))
        ));
        let mut out = Vec::new();
        for v in [0u64, 127, 128, 300, u64::MAX] {
            put_varint(&mut out, v);
        }
        let mut at = 0;
        for v in [0u64, 127, 128, 300, u64::MAX] {
            assert_eq!(get_varint(&out, &mut at), Some(v));
        }
        assert_eq!(get_varint(&out, &mut at), None);
    }
}
