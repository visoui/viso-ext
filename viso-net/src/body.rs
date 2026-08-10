//! What a request sends: nothing, bytes held, or parts sent one after
//! another — bytes, and files read only as they go — and the multipart
//! form made of such parts.

use std::collections::hash_map::RandomState;
use std::fs::File;
use std::hash::BuildHasher;
use std::io::{self, Read, Seek, SeekFrom};
use std::path::{Path, PathBuf};
use std::sync::Arc;

use crate::Error;

/// What a request sends.
#[derive(Clone, Debug, Default)]
pub enum Body {
    #[default]
    Empty,
    /// Bytes held in memory, shared by each try.
    Bytes(Arc<[u8]>),
    /// Parts sent one after another, a file read as it goes.
    Parts(Arc<[Part]>),
}

/// A part of a [`Body::Parts`].
#[derive(Clone, Debug)]
pub enum Part {
    Bytes(Arc<[u8]>),
    /// The first `length` bytes of the file at `path`.
    File {
        path: PathBuf,
        length: u64,
    },
}

impl Part {
    fn len(&self) -> u64 {
        match self {
            Part::Bytes(bytes) => bytes.len() as u64,
            Part::File { length, .. } => *length,
        }
    }
}

impl Body {
    /// The file at `path`, as long as it is now.
    pub fn file(path: impl Into<PathBuf>) -> io::Result<Body> {
        let path = path.into();
        let length = std::fs::metadata(&path)?.len();
        Ok(Body::Parts(Arc::new([Part::File { path, length }])))
    }

    /// The bytes it sends, where they are all held.
    pub fn bytes(&self) -> Option<&[u8]> {
        match self {
            Body::Bytes(bytes) => Some(bytes),
            _ => None,
        }
    }

    pub fn len(&self) -> u64 {
        match self {
            Body::Empty => 0,
            Body::Bytes(bytes) => bytes.len() as u64,
            Body::Parts(parts) => parts.iter().map(Part::len).sum(),
        }
    }

    pub fn is_empty(&self) -> bool {
        self.len() == 0
    }

    /// Whether it reads a file as it goes.
    pub fn has_file(&self) -> bool {
        matches!(self, Body::Parts(parts) if parts.iter().any(|p| matches!(p, Part::File { .. })))
    }

    /// A reader of it from the start.
    pub fn reader(&self) -> BodyReader {
        BodyReader {
            parts: match self {
                Body::Empty => Arc::new([]),
                Body::Bytes(bytes) => Arc::new([Part::Bytes(bytes.clone())]),
                Body::Parts(parts) => parts.clone(),
            },
            part: 0,
            at: 0,
            file: None,
        }
    }

    /// All of it, read into memory: for a mock, or a transport that cannot
    /// stream.
    pub fn to_vec(&self) -> io::Result<Vec<u8>> {
        if let Some(bytes) = self.bytes() {
            return Ok(bytes.to_vec());
        }
        let mut all = Vec::with_capacity(self.len().min(1 << 20) as usize);
        self.reader().read_to_end(&mut all)?;
        Ok(all)
    }
}

/// Reads a [`Body`] through, part after part; a file is opened as it is
/// come to, and must still be as long as it was.
pub struct BodyReader {
    parts: Arc<[Part]>,
    /// The part reading, and how far into it.
    part: usize,
    at: u64,
    file: Option<File>,
}

impl BodyReader {
    /// Goes back, or on, to `offset` from the start: to send it again.
    pub fn seek(&mut self, offset: u64) -> io::Result<()> {
        let mut start = 0;
        for (i, part) in self.parts.iter().enumerate() {
            if offset < start + part.len() || i + 1 == self.parts.len() {
                self.part = i;
                self.at = offset.saturating_sub(start).min(part.len());
                self.file = None;
                return Ok(());
            }
            start += part.len();
        }
        self.part = 0;
        self.at = 0;
        self.file = None;
        Ok(())
    }
}

impl Read for BodyReader {
    fn read(&mut self, buffer: &mut [u8]) -> io::Result<usize> {
        if buffer.is_empty() {
            return Ok(0);
        }
        while let Some(part) = self.parts.get(self.part) {
            let left = part.len() - self.at;
            if left == 0 {
                self.part += 1;
                self.at = 0;
                self.file = None;
                continue;
            }
            let want = buffer
                .len()
                .min(usize::try_from(left).unwrap_or(usize::MAX));
            let n = match part {
                Part::Bytes(bytes) => {
                    let from = self.at as usize;
                    buffer[..want].copy_from_slice(&bytes[from..from + want]);
                    want
                }
                Part::File { path, .. } => {
                    if self.file.is_none() {
                        let mut file = File::open(path)?;
                        file.seek(SeekFrom::Start(self.at))?;
                        self.file = Some(file);
                    }
                    let n = self
                        .file
                        .as_mut()
                        .map_or(Ok(0), |f| f.read(&mut buffer[..want]))?;
                    if n == 0 {
                        return Err(io::Error::new(
                            io::ErrorKind::UnexpectedEof,
                            format!("{} is shorter than it was", path.display()),
                        ));
                    }
                    n
                }
            };
            self.at += n as u64;
            return Ok(n);
        }
        Ok(0)
    }
}

/// A `multipart/form-data` body: fields of text, and files, sent as the
/// browser sends a form.
pub struct Form {
    boundary: String,
    parts: Vec<Part>,
    /// What is being put together before it joins `parts`.
    head: Vec<u8>,
    error: Option<Error>,
}

impl Default for Form {
    fn default() -> Form {
        Form::new()
    }
}

impl Form {
    pub fn new() -> Form {
        // Random keys for each `RandomState`: a boundary no body repeats.
        let random = || RandomState::new().hash_one(0u8);
        Form::with_boundary(format!("viso-{:016x}{:016x}", random(), random()))
    }

    fn with_boundary(boundary: String) -> Form {
        Form {
            boundary,
            parts: Vec::new(),
            head: Vec::new(),
            error: None,
        }
    }

    /// Adds the field `name` with `value`.
    pub fn text(mut self, name: &str, value: impl AsRef<str>) -> Self {
        self.start(name, None, None);
        self.head.extend_from_slice(value.as_ref().as_bytes());
        self.head.extend_from_slice(b"\r\n");
        self
    }

    /// Adds `bytes` as a file named `file_name`, of `content_type`.
    pub fn bytes(
        mut self,
        name: &str,
        file_name: &str,
        content_type: &str,
        bytes: impl Into<Vec<u8>>,
    ) -> Self {
        self.start(name, Some(file_name), Some(content_type));
        self.head.extend_from_slice(&bytes.into());
        self.head.extend_from_slice(b"\r\n");
        self
    }

    /// Adds the file at `path`, of `content_type`, read only as it is sent.
    pub fn file(mut self, name: &str, path: impl AsRef<Path>, content_type: &str) -> Self {
        let path = path.as_ref();
        let length = match std::fs::metadata(path) {
            Ok(meta) => meta.len(),
            Err(error) => {
                self.error
                    .get_or_insert(Error::Body(format!("{}: {error}", path.display())));
                return self;
            }
        };
        let file_name = path.file_name().map(|n| n.to_string_lossy().into_owned());
        self.start(
            name,
            Some(file_name.as_deref().unwrap_or("file")),
            Some(content_type),
        );
        self.flush();
        self.parts.push(Part::File {
            path: path.to_owned(),
            length,
        });
        self.head.extend_from_slice(b"\r\n");
        self
    }

    /// A part's boundary and fields.
    fn start(&mut self, name: &str, file_name: Option<&str>, content_type: Option<&str>) {
        let head = &mut self.head;
        head.extend_from_slice(b"--");
        head.extend_from_slice(self.boundary.as_bytes());
        head.extend_from_slice(b"\r\nContent-Disposition: form-data; name=\"");
        head.extend_from_slice(quoted(name).as_bytes());
        head.push(b'"');
        if let Some(file_name) = file_name {
            head.extend_from_slice(b"; filename=\"");
            head.extend_from_slice(quoted(file_name).as_bytes());
            head.push(b'"');
        }
        if let Some(content_type) = content_type {
            head.extend_from_slice(b"\r\nContent-Type: ");
            head.extend_from_slice(content_type.replace(['\r', '\n'], "").as_bytes());
        }
        head.extend_from_slice(b"\r\n\r\n");
    }

    fn flush(&mut self) {
        if !self.head.is_empty() {
            let bytes = std::mem::take(&mut self.head);
            self.parts.push(Part::Bytes(bytes.into()));
        }
    }

    /// Its media type, and the body.
    pub(crate) fn finish(mut self) -> Result<(String, Body), Error> {
        if let Some(error) = self.error.take() {
            return Err(error);
        }
        self.head.extend_from_slice(b"--");
        self.head.extend_from_slice(self.boundary.as_bytes());
        self.head.extend_from_slice(b"--\r\n");
        self.flush();
        let content_type = format!("multipart/form-data; boundary={}", self.boundary);
        let body = match self.parts.as_slice() {
            [Part::Bytes(bytes)] => Body::Bytes(bytes.clone()),
            _ => Body::Parts(self.parts.into()),
        };
        Ok((content_type, body))
    }
}

/// A name in a part's fields, as the browser escapes it.
fn quoted(name: &str) -> String {
    name.replace('"', "%22")
        .replace('\r', "%0D")
        .replace('\n', "%0A")
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn a_form_is_sent_as_the_browser_sends_one() {
        let dir = std::env::temp_dir().join(format!("viso-net-form-{}", std::process::id()));
        std::fs::create_dir_all(&dir).unwrap();
        let path = dir.join("a.txt");
        std::fs::write(&path, "file body").unwrap();
        let (content_type, body) = Form::with_boundary("B".into())
            .text("title", "Hi \"there\"")
            .bytes("raw", "r.bin", "application/octet-stream", *b"\x00\x01")
            .file("doc", &path, "text/plain")
            .finish()
            .unwrap();
        assert_eq!(content_type, "multipart/form-data; boundary=B");
        assert!(body.has_file());
        let sent = body.to_vec().unwrap();
        let expected = "--B\r\nContent-Disposition: form-data; name=\"title\"\r\n\r\nHi \"there\"\r\n\
            --B\r\nContent-Disposition: form-data; name=\"raw\"; filename=\"r.bin\"\r\nContent-Type: application/octet-stream\r\n\r\n\x00\x01\r\n\
            --B\r\nContent-Disposition: form-data; name=\"doc\"; filename=\"a.txt\"\r\nContent-Type: text/plain\r\n\r\nfile body\r\n\
            --B--\r\n";
        assert_eq!(String::from_utf8(sent.clone()).unwrap(), expected);
        assert_eq!(body.len(), sent.len() as u64);
        // Read again from anywhere, as a re-send does.
        let mut reader = body.reader();
        for offset in [0, 5, 120, sent.len() as u64 - 3] {
            reader.seek(offset).unwrap();
            let mut rest = Vec::new();
            reader.read_to_end(&mut rest).unwrap();
            assert_eq!(rest, &sent[offset as usize..], "from {offset}");
        }
        std::fs::write(&path, "short").unwrap();
        assert!(body.to_vec().is_err());
        std::fs::remove_dir_all(&dir).unwrap();
        assert!(matches!(
            Form::new().file("x", dir.join("gone"), "a/b").finish(),
            Err(Error::Body(_))
        ));
    }
}
