//! The PMTiles v3 layout: the 127-byte header and the directories, lists
//! of tile entries stored as varint columns.

use crate::{Bounds, Center, Compression, Error, Result, TileFormat};

/// The bytes a reader fetches first: the header and, by the format's
/// promise, the whole root directory.
pub const HEAD_BYTES: usize = 16_384;
pub const HEADER_BYTES: usize = 127;

/// The header of a PMTiles v3 archive.
#[derive(Clone, Debug, PartialEq)]
pub struct Header {
    pub root_dir_offset: u64,
    pub root_dir_length: u64,
    pub metadata_offset: u64,
    pub metadata_length: u64,
    pub leaf_dirs_offset: u64,
    pub leaf_dirs_length: u64,
    pub tile_data_offset: u64,
    pub tile_data_length: u64,
    /// Tiles a lookup can find, runs counted out.
    pub addressed_tiles: u64,
    /// Entries in all directories that point at tile data.
    pub tile_entries: u64,
    /// Distinct tile contents stored.
    pub tile_contents: u64,
    /// Whether tile data lies in tile-id order.
    pub clustered: bool,
    pub internal_compression: Compression,
    pub tile_compression: Compression,
    pub tile_type: TileFormat,
    pub min_zoom: u8,
    pub max_zoom: u8,
    pub bounds: Bounds,
    pub center: Center,
}

fn e7(v: f64) -> i32 {
    (v * 1e7).round().clamp(i32::MIN as f64, i32::MAX as f64) as i32
}

impl Header {
    pub fn decode(bytes: &[u8]) -> Result<Header> {
        if bytes.len() < HEADER_BYTES || &bytes[0..7] != b"PMTiles" {
            return Err(Error::format("not a PMTiles archive"));
        }
        if bytes[7] != 3 {
            return Err(Error::Unsupported(format!("PMTiles version {}", bytes[7])));
        }
        let u64_at = |at: usize| u64::from_le_bytes(bytes[at..at + 8].try_into().unwrap());
        let i32_at =
            |at: usize| f64::from(i32::from_le_bytes(bytes[at..at + 4].try_into().unwrap())) / 1e7;
        Ok(Header {
            root_dir_offset: u64_at(8),
            root_dir_length: u64_at(16),
            metadata_offset: u64_at(24),
            metadata_length: u64_at(32),
            leaf_dirs_offset: u64_at(40),
            leaf_dirs_length: u64_at(48),
            tile_data_offset: u64_at(56),
            tile_data_length: u64_at(64),
            addressed_tiles: u64_at(72),
            tile_entries: u64_at(80),
            tile_contents: u64_at(88),
            clustered: bytes[96] == 1,
            internal_compression: Compression::from_pmtiles(bytes[97]),
            tile_compression: Compression::from_pmtiles(bytes[98]),
            tile_type: TileFormat::from_pmtiles(bytes[99]),
            min_zoom: bytes[100],
            max_zoom: bytes[101],
            bounds: Bounds {
                west: i32_at(102),
                south: i32_at(106),
                east: i32_at(110),
                north: i32_at(114),
            },
            center: Center {
                zoom: f64::from(bytes[118]),
                lon: i32_at(119),
                lat: i32_at(123),
            },
        })
    }

    pub fn encode(&self) -> [u8; HEADER_BYTES] {
        let mut out = [0u8; HEADER_BYTES];
        out[0..7].copy_from_slice(b"PMTiles");
        out[7] = 3;
        let fields = [
            self.root_dir_offset,
            self.root_dir_length,
            self.metadata_offset,
            self.metadata_length,
            self.leaf_dirs_offset,
            self.leaf_dirs_length,
            self.tile_data_offset,
            self.tile_data_length,
            self.addressed_tiles,
            self.tile_entries,
            self.tile_contents,
        ];
        for (i, v) in fields.iter().enumerate() {
            out[8 + i * 8..16 + i * 8].copy_from_slice(&v.to_le_bytes());
        }
        out[96] = u8::from(self.clustered);
        out[97] = self.internal_compression.pmtiles();
        out[98] = self.tile_compression.pmtiles();
        out[99] = self.tile_type.pmtiles();
        out[100] = self.min_zoom;
        out[101] = self.max_zoom;
        let b = &self.bounds;
        for (i, v) in [b.west, b.south, b.east, b.north].into_iter().enumerate() {
            out[102 + i * 4..106 + i * 4].copy_from_slice(&e7(v).to_le_bytes());
        }
        out[118] = self.center.zoom.clamp(0.0, 255.0) as u8;
        out[119..123].copy_from_slice(&e7(self.center.lon).to_le_bytes());
        out[123..127].copy_from_slice(&e7(self.center.lat).to_le_bytes());
        out
    }
}

/// One directory entry: a run of tiles sharing one stored content, or,
/// with no run, a leaf directory.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct Entry {
    pub tile_id: u64,
    /// From the tile data section, or the leaf directory section.
    pub offset: u64,
    pub length: u32,
    /// How many consecutive tile ids share the content; 0 for a leaf.
    pub run_length: u32,
}

#[inline]
pub(crate) fn read_varint(bytes: &[u8], at: &mut usize) -> Result<u64> {
    if let Some(&b) = bytes.get(*at)
        && b < 0x80
    {
        *at += 1;
        return Ok(u64::from(b));
    }
    read_varint_long(bytes, at)
}

#[cold]
fn read_varint_long(bytes: &[u8], at: &mut usize) -> Result<u64> {
    let mut value = 0u64;
    let mut shift = 0;
    loop {
        let Some(&b) = bytes.get(*at) else {
            return Err(Error::format("varint runs past the directory"));
        };
        *at += 1;
        if shift == 63 && b > 1 {
            return Err(Error::format("varint overflows"));
        }
        value |= u64::from(b & 0x7f) << shift;
        if b & 0x80 == 0 {
            return Ok(value);
        }
        shift += 7;
        if shift > 63 {
            return Err(Error::format("varint overflows"));
        }
    }
}

pub(crate) fn write_varint(mut value: u64, out: &mut Vec<u8>) {
    while value >= 0x80 {
        out.push(value as u8 | 0x80);
        value >>= 7;
    }
    out.push(value as u8);
}

/// Reads an uncompressed directory.
pub fn decode_directory(bytes: &[u8]) -> Result<Vec<Entry>> {
    let mut at = 0;
    let n = read_varint(bytes, &mut at)? as usize;
    if n > bytes.len() {
        return Err(Error::format("directory claims more entries than it holds"));
    }
    let mut entries = vec![
        Entry {
            tile_id: 0,
            offset: 0,
            length: 0,
            run_length: 0
        };
        n
    ];
    let mut last = 0u64;
    for entry in entries.iter_mut() {
        last = last
            .checked_add(read_varint(bytes, &mut at)?)
            .ok_or_else(|| Error::format("tile id overflows"))?;
        entry.tile_id = last;
    }
    for entry in entries.iter_mut() {
        entry.run_length = read_varint(bytes, &mut at)? as u32;
    }
    for entry in entries.iter_mut() {
        entry.length = read_varint(bytes, &mut at)? as u32;
    }
    for i in 0..n {
        let v = read_varint(bytes, &mut at)?;
        entries[i].offset = if v == 0 && i > 0 {
            entries[i - 1].offset + u64::from(entries[i - 1].length)
        } else {
            v.wrapping_sub(1)
        };
    }
    Ok(entries)
}

/// Writes a directory, uncompressed; `entries` sorted by tile id.
pub fn encode_directory(entries: &[Entry]) -> Vec<u8> {
    let mut out = Vec::with_capacity(entries.len() * 6 + 8);
    write_varint(entries.len() as u64, &mut out);
    let mut last = 0u64;
    for entry in entries {
        write_varint(entry.tile_id - last, &mut out);
        last = entry.tile_id;
    }
    for entry in entries {
        write_varint(u64::from(entry.run_length), &mut out);
    }
    for entry in entries {
        write_varint(u64::from(entry.length), &mut out);
    }
    for (i, entry) in entries.iter().enumerate() {
        if i > 0 && entry.offset == entries[i - 1].offset + u64::from(entries[i - 1].length) {
            out.push(0);
        } else {
            write_varint(entry.offset + 1, &mut out);
        }
    }
    out
}

/// The entry that covers `tile_id`: a run holding it, or the leaf
/// directory whose range it falls in.
pub fn find_entry(entries: &[Entry], tile_id: u64) -> Option<Entry> {
    let after = entries.partition_point(|e| e.tile_id <= tile_id);
    let entry = *entries.get(after.checked_sub(1)?)?;
    if entry.run_length == 0 || tile_id - entry.tile_id < u64::from(entry.run_length) {
        Some(entry)
    } else {
        None
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn headers_round_trip() {
        let header = Header {
            root_dir_offset: 127,
            root_dir_length: 25,
            metadata_offset: 152,
            metadata_length: 247,
            leaf_dirs_offset: 399,
            leaf_dirs_length: 0,
            tile_data_offset: 399,
            tile_data_length: 69_092,
            addressed_tiles: 85,
            tile_entries: 84,
            tile_contents: 80,
            clustered: true,
            internal_compression: Compression::Gzip,
            tile_compression: Compression::Gzip,
            tile_type: TileFormat::Mvt,
            min_zoom: 0,
            max_zoom: 3,
            bounds: Bounds {
                west: -180.0,
                south: -85.0,
                east: 180.0,
                north: 85.0,
            },
            center: Center {
                lon: 0.0,
                lat: 0.0,
                zoom: 0.0,
            },
        };
        assert_eq!(Header::decode(&header.encode()).unwrap(), header);
    }

    #[test]
    fn directories_round_trip_and_find() {
        let entries = vec![
            Entry {
                tile_id: 0,
                offset: 0,
                length: 100,
                run_length: 1,
            },
            Entry {
                tile_id: 1,
                offset: 100,
                length: 50,
                run_length: 3,
            },
            Entry {
                tile_id: 9,
                offset: 0,
                length: 100,
                run_length: 1,
            },
            Entry {
                tile_id: 20,
                offset: 4000,
                length: 7,
                run_length: 0,
            },
        ];
        let bytes = encode_directory(&entries);
        assert_eq!(decode_directory(&bytes).unwrap(), entries);
        assert_eq!(find_entry(&entries, 3).map(|e| e.offset), Some(100));
        assert_eq!(find_entry(&entries, 4), None);
        assert_eq!(find_entry(&entries, 9).map(|e| e.length), Some(100));
        assert_eq!(find_entry(&entries, 1_000).map(|e| e.run_length), Some(0));
        assert!(decode_directory(&bytes[..bytes.len() - 1]).is_err());
    }
}
