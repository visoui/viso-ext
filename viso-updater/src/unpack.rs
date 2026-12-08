//! The archives a Windows and a Linux app update from, read whole: a zip,
//! its entries stored or deflated, and a gzipped ustar tar. Each path is
//! checked to stay inside the archive.

use std::io::Read;

use flate2::read::{DeflateDecoder, GzDecoder};

/// What an archive holds at a path.
#[derive(Debug, Clone, PartialEq, Eq)]
pub(crate) enum Item {
    File {
        data: Vec<u8>,
        executable: bool,
    },
    Directory,
    /// A symbolic link to the path it holds.
    Link(String),
}

/// An archive's entries, by `/`-separated path, in its order.
pub(crate) type Entries = Vec<(String, Item)>;

/// A path that stays inside the directory it is unpacked into: relative,
/// with no `..`, no empty part and no drive.
fn checked(path: &str) -> Result<String, String> {
    let path = path.trim_end_matches('/');
    let fine = !path.is_empty()
        && !path.starts_with('/')
        && !path.contains('\\')
        && !path.contains(':')
        && path
            .split('/')
            .all(|part| !part.is_empty() && part != "." && part != "..");
    if fine {
        Ok(path.to_owned())
    } else {
        Err(format!("the archive holds a path outside it: `{path}`"))
    }
}

fn u16_at(bytes: &[u8], at: usize) -> Option<usize> {
    Some(u16::from_le_bytes(bytes.get(at..at + 2)?.try_into().ok()?) as usize)
}

fn u32_at(bytes: &[u8], at: usize) -> Option<u32> {
    Some(u32::from_le_bytes(bytes.get(at..at + 4)?.try_into().ok()?))
}

/// The entries of the zip `bytes`.
pub(crate) fn zip_entries(bytes: &[u8]) -> Result<Entries, String> {
    let short = || "the zip is cut short".to_owned();
    // The end of the central directory: 22 bytes, and a comment of at most
    // 64 KiB after them.
    let floor = bytes.len().saturating_sub(22 + 0xFFFF);
    let end = (floor..=bytes.len().saturating_sub(22))
        .rev()
        .find(|&at| bytes[at..at + 4] == [0x50, 0x4B, 0x05, 0x06])
        .ok_or("not a zip")?;
    let count = u16_at(bytes, end + 10).ok_or_else(short)?;
    let mut at = u32_at(bytes, end + 16).ok_or_else(short)? as usize;
    let mut entries = Vec::with_capacity(count);
    for _ in 0..count {
        if bytes.get(at..at + 4) != Some(&[0x50, 0x4B, 0x01, 0x02]) {
            return Err(short());
        }
        let made_on_unix = bytes.get(at + 5) == Some(&3);
        let method = u16_at(bytes, at + 10).ok_or_else(short)?;
        let packed = u32_at(bytes, at + 20).ok_or_else(short)? as usize;
        let size = u32_at(bytes, at + 24).ok_or_else(short)? as usize;
        let name_len = u16_at(bytes, at + 28).ok_or_else(short)?;
        let extra = u16_at(bytes, at + 30).ok_or_else(short)?;
        let comment = u16_at(bytes, at + 32).ok_or_else(short)?;
        let attributes = u32_at(bytes, at + 38).ok_or_else(short)?;
        let local = u32_at(bytes, at + 42).ok_or_else(short)? as usize;
        let name = bytes.get(at + 46..at + 46 + name_len).ok_or_else(short)?;
        let name = String::from_utf8_lossy(name).into_owned();
        at += 46 + name_len + extra + comment;

        let mode = if made_on_unix { attributes >> 16 } else { 0 };
        let path = checked(&name)?;
        let item = if name.ends_with('/') {
            Item::Directory
        } else {
            if bytes.get(local..local + 4) != Some(&[0x50, 0x4B, 0x03, 0x04]) {
                return Err(short());
            }
            let start = local
                + 30
                + u16_at(bytes, local + 26).ok_or_else(short)?
                + u16_at(bytes, local + 28).ok_or_else(short)?;
            let raw = bytes.get(start..start + packed).ok_or_else(short)?;
            let data = match method {
                0 => raw.to_vec(),
                8 => {
                    let mut data = Vec::with_capacity(size);
                    DeflateDecoder::new(raw)
                        .read_to_end(&mut data)
                        .map_err(|e| format!("{name}: {e}"))?;
                    data
                }
                other => return Err(format!("{name}: compressed with method {other}")),
            };
            if data.len() != size {
                return Err(format!("{name}: {} bytes, not {size}", data.len()));
            }
            if mode & 0o170000 == 0o120000 {
                Item::Link(String::from_utf8_lossy(&data).into_owned())
            } else {
                Item::File {
                    data,
                    executable: mode & 0o111 != 0,
                }
            }
        };
        entries.push((path, item));
    }
    Ok(entries)
}

/// The entries of the gzipped tar `bytes`.
pub(crate) fn tar_gz(bytes: &[u8]) -> Result<Entries, String> {
    let mut tar = Vec::new();
    GzDecoder::new(bytes)
        .read_to_end(&mut tar)
        .map_err(|e| format!("not a gzip: {e}"))?;
    tar_entries(&tar)
}

fn tar_entries(tar: &[u8]) -> Result<Entries, String> {
    let short = || "the tar is cut short".to_owned();
    let text = |field: &[u8]| {
        let end = field.iter().position(|&b| b == 0).unwrap_or(field.len());
        String::from_utf8_lossy(&field[..end]).into_owned()
    };
    let octal = |field: &[u8]| {
        let digits = text(field);
        let digits = digits.trim_matches(|c: char| c == ' ' || c == '\0');
        u64::from_str_radix(if digits.is_empty() { "0" } else { digits }, 8)
            .map_err(|_| "a tar header holds no number".to_owned())
    };
    let mut entries = Vec::new();
    let mut at = 0;
    while let Some(header) = tar.get(at..at + 512) {
        if header.iter().all(|&b| b == 0) {
            break;
        }
        let size = octal(&header[124..136])? as usize;
        let mode = octal(&header[100..108])?;
        let flag = header[156];
        let name = {
            let name = text(&header[..100]);
            let prefix = if &header[257..262] == b"ustar" {
                text(&header[345..500])
            } else {
                String::new()
            };
            if prefix.is_empty() {
                name
            } else {
                format!("{prefix}/{name}")
            }
        };
        let data = tar.get(at + 512..at + 512 + size).ok_or_else(short)?;
        at += 512 + size.div_ceil(512) * 512;
        let item = match flag {
            b'0' | 0 => Item::File {
                data: data.to_vec(),
                executable: mode & 0o111 != 0,
            },
            b'5' => Item::Directory,
            b'2' => Item::Link(text(&header[157..257])),
            // Extended headers and the rest carry nothing to install.
            _ => continue,
        };
        entries.push((checked(&name)?, item));
    }
    Ok(entries)
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::io::Write;

    /// A ustar header of `name`, as `viso package` writes it.
    fn header(name: &str, flag: u8, size: usize, mode: u32) -> [u8; 512] {
        let mut h = [0u8; 512];
        h[..name.len()].copy_from_slice(name.as_bytes());
        let octal = |field: &mut [u8], value: u64| {
            let text = format!("{value:0width$o}", width = field.len() - 1);
            field[..text.len()].copy_from_slice(text.as_bytes());
        };
        octal(&mut h[100..108], u64::from(mode));
        octal(&mut h[124..136], size as u64);
        h[156] = flag;
        h[257..263].copy_from_slice(b"ustar\0");
        h
    }

    #[test]
    fn a_tar_reads_back_its_files_and_their_modes() {
        let mut tar = Vec::new();
        tar.extend_from_slice(&header("app/", b'5', 0, 0o755));
        tar.extend_from_slice(&header("app/run", b'0', 3, 0o755));
        tar.extend_from_slice(b"hi\n");
        tar.extend_from_slice(&[0; 509]);
        tar.extend_from_slice(&header("app/notes", b'0', 0, 0o644));
        tar.extend_from_slice(&[0; 1024]);
        let mut gz = flate2::write::GzEncoder::new(Vec::new(), flate2::Compression::fast());
        gz.write_all(&tar).unwrap();
        let entries = tar_gz(&gz.finish().unwrap()).unwrap();
        assert_eq!(
            entries,
            [
                ("app".into(), Item::Directory),
                (
                    "app/run".into(),
                    Item::File {
                        data: b"hi\n".to_vec(),
                        executable: true
                    }
                ),
                (
                    "app/notes".into(),
                    Item::File {
                        data: Vec::new(),
                        executable: false
                    }
                ),
            ]
        );
        let mut evil = header("../evil", b'0', 0, 0o644).to_vec();
        evil.extend_from_slice(&[0; 1024]);
        assert!(tar_entries(&evil).is_err());
    }

    #[test]
    fn paths_stay_inside_the_archive() {
        for bad in [
            "/etc/passwd",
            "a/../../b",
            "",
            "a//b",
            "C:/x",
            "a\\b",
            "./a",
        ] {
            assert!(checked(bad).is_err(), "{bad}");
        }
        assert_eq!(checked("app/bin/").unwrap(), "app/bin");
    }

    /// A zip of `entries` (name, data, deflated, Unix mode), as `viso
    /// package` writes one.
    fn zip_of(entries: &[(&str, &[u8], bool, u32)]) -> Vec<u8> {
        let mut body = Vec::new();
        let mut central = Vec::new();
        for &(name, data, deflate, mode) in entries {
            let packed = if deflate {
                let mut e =
                    flate2::write::DeflateEncoder::new(Vec::new(), flate2::Compression::best());
                e.write_all(data).unwrap();
                e.finish().unwrap()
            } else {
                data.to_vec()
            };
            let method: u16 = if deflate { 8 } else { 0 };
            let offset = body.len() as u32;
            body.extend_from_slice(&[0x50, 0x4B, 0x03, 0x04, 20, 0, 0, 0]);
            body.extend_from_slice(&method.to_le_bytes());
            body.extend_from_slice(&[0; 8]);
            body.extend_from_slice(&(packed.len() as u32).to_le_bytes());
            body.extend_from_slice(&(data.len() as u32).to_le_bytes());
            body.extend_from_slice(&(name.len() as u16).to_le_bytes());
            body.extend_from_slice(&[0, 0]);
            body.extend_from_slice(name.as_bytes());
            body.extend_from_slice(&packed);

            central.extend_from_slice(&[0x50, 0x4B, 0x01, 0x02, 20, 3, 20, 0, 0, 0]);
            central.extend_from_slice(&method.to_le_bytes());
            central.extend_from_slice(&[0; 8]);
            central.extend_from_slice(&(packed.len() as u32).to_le_bytes());
            central.extend_from_slice(&(data.len() as u32).to_le_bytes());
            central.extend_from_slice(&(name.len() as u16).to_le_bytes());
            central.extend_from_slice(&[0; 8]);
            central.extend_from_slice(&(mode << 16).to_le_bytes());
            central.extend_from_slice(&offset.to_le_bytes());
            central.extend_from_slice(name.as_bytes());
        }
        let mut zip = body;
        let start = zip.len() as u32;
        let count = entries.len() as u16;
        zip.extend_from_slice(&central);
        zip.extend_from_slice(&[0x50, 0x4B, 0x05, 0x06, 0, 0, 0, 0]);
        zip.extend_from_slice(&count.to_le_bytes());
        zip.extend_from_slice(&count.to_le_bytes());
        zip.extend_from_slice(&(central.len() as u32).to_le_bytes());
        zip.extend_from_slice(&start.to_le_bytes());
        zip.extend_from_slice(&[0, 0]);
        zip
    }

    #[test]
    fn a_zip_reads_back_stored_and_deflated_entries() {
        let text = "notes ".repeat(200);
        let zip = zip_of(&[
            ("notes-1.2.0-x86_64/", b"", false, 0o40755),
            ("notes-1.2.0-x86_64/notes.exe", b"MZ", false, 0o100755),
            (
                "notes-1.2.0-x86_64/readme.txt",
                text.as_bytes(),
                true,
                0o100644,
            ),
        ]);
        assert_eq!(
            zip_entries(&zip).unwrap(),
            [
                ("notes-1.2.0-x86_64".into(), Item::Directory),
                (
                    "notes-1.2.0-x86_64/notes.exe".into(),
                    Item::File {
                        data: b"MZ".to_vec(),
                        executable: true
                    }
                ),
                (
                    "notes-1.2.0-x86_64/readme.txt".into(),
                    Item::File {
                        data: text.into_bytes(),
                        executable: false
                    }
                ),
            ]
        );
        assert!(zip_entries(&zip_of(&[("../x", b"", false, 0)])).is_err());
        assert!(zip_entries(&zip[..zip.len() - 30]).is_err());
    }
}
