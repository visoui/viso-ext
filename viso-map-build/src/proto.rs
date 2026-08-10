//! Protocol Buffers on the wire, both ways: the few message shapes OSM
//! PBF files and vector tiles use.

/// Reads the fields of one message.
#[derive(Clone)]
pub struct Fields<'a> {
    bytes: &'a [u8],
    at: usize,
}

/// A field's value.
#[derive(Clone, Copy, Debug, PartialEq)]
pub enum Value<'a> {
    Varint(u64),
    Fixed64(u64),
    Bytes(&'a [u8]),
    Fixed32(u32),
}

impl<'a> Value<'a> {
    pub fn varint(self) -> u64 {
        match self {
            Value::Varint(v) | Value::Fixed64(v) => v,
            Value::Fixed32(v) => u64::from(v),
            Value::Bytes(_) => 0,
        }
    }

    pub fn sint(self) -> i64 {
        unzigzag(self.varint())
    }

    pub fn bytes(self) -> &'a [u8] {
        match self {
            Value::Bytes(b) => b,
            _ => &[],
        }
    }

    pub fn str(self) -> &'a str {
        std::str::from_utf8(self.bytes()).unwrap_or("")
    }
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct ProtoError(pub &'static str);

impl std::fmt::Display for ProtoError {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        write!(f, "protobuf: {}", self.0)
    }
}

impl std::error::Error for ProtoError {}

#[inline]
pub fn unzigzag(v: u64) -> i64 {
    ((v >> 1) as i64) ^ -((v & 1) as i64)
}

#[inline]
pub fn zigzag(v: i64) -> u64 {
    ((v << 1) ^ (v >> 63)) as u64
}

#[inline]
pub fn read_varint(bytes: &[u8], at: &mut usize) -> Result<u64, ProtoError> {
    let mut value = 0u64;
    let mut shift = 0;
    loop {
        let b = *bytes
            .get(*at)
            .ok_or(ProtoError("varint runs past the end"))?;
        *at += 1;
        value |= u64::from(b & 0x7f) << shift;
        if b < 0x80 {
            return Ok(value);
        }
        shift += 7;
        if shift > 63 {
            return Err(ProtoError("varint too long"));
        }
    }
}

impl<'a> Fields<'a> {
    pub fn new(bytes: &'a [u8]) -> Fields<'a> {
        Fields { bytes, at: 0 }
    }

    /// The next field and its value.
    pub fn next_field(&mut self) -> Option<Result<(u32, Value<'a>), ProtoError>> {
        if self.at >= self.bytes.len() {
            return None;
        }
        Some(self.read())
    }

    fn read(&mut self) -> Result<(u32, Value<'a>), ProtoError> {
        let key = read_varint(self.bytes, &mut self.at)?;
        let field = (key >> 3) as u32;
        let value = match key & 7 {
            0 => Value::Varint(read_varint(self.bytes, &mut self.at)?),
            1 => {
                let b = self
                    .bytes
                    .get(self.at..self.at + 8)
                    .ok_or(ProtoError("fixed64 past the end"))?;
                self.at += 8;
                Value::Fixed64(u64::from_le_bytes(b.try_into().unwrap()))
            }
            2 => {
                let len = read_varint(self.bytes, &mut self.at)? as usize;
                let end = self
                    .at
                    .checked_add(len)
                    .ok_or(ProtoError("length overflows"))?;
                let b = self
                    .bytes
                    .get(self.at..end)
                    .ok_or(ProtoError("field past the end"))?;
                self.at = end;
                Value::Bytes(b)
            }
            5 => {
                let b = self
                    .bytes
                    .get(self.at..self.at + 4)
                    .ok_or(ProtoError("fixed32 past the end"))?;
                self.at += 4;
                Value::Fixed32(u32::from_le_bytes(b.try_into().unwrap()))
            }
            _ => return Err(ProtoError("unknown wire type")),
        };
        Ok((field, value))
    }
}

impl<'a> Iterator for Fields<'a> {
    type Item = Result<(u32, Value<'a>), ProtoError>;

    fn next(&mut self) -> Option<Self::Item> {
        self.next_field()
    }
}

/// The varints of a packed field.
pub struct Packed<'a> {
    bytes: &'a [u8],
    at: usize,
}

impl<'a> Packed<'a> {
    pub fn new(bytes: &'a [u8]) -> Packed<'a> {
        Packed { bytes, at: 0 }
    }
}

impl Iterator for Packed<'_> {
    type Item = u64;

    #[inline]
    fn next(&mut self) -> Option<u64> {
        if self.at >= self.bytes.len() {
            return None;
        }
        read_varint(self.bytes, &mut self.at).ok()
    }
}

/// Writes a message.
#[derive(Default)]
pub struct Writer {
    pub buf: Vec<u8>,
}

impl Writer {
    pub fn new() -> Writer {
        Writer::default()
    }

    #[inline]
    pub fn raw_varint(&mut self, mut v: u64) {
        while v >= 0x80 {
            self.buf.push(v as u8 | 0x80);
            v >>= 7;
        }
        self.buf.push(v as u8);
    }

    pub fn varint(&mut self, field: u32, v: u64) {
        self.raw_varint(u64::from(field) << 3);
        self.raw_varint(v);
    }

    pub fn bytes(&mut self, field: u32, b: &[u8]) {
        self.raw_varint(u64::from(field) << 3 | 2);
        self.raw_varint(b.len() as u64);
        self.buf.extend_from_slice(b);
    }

    pub fn fixed64(&mut self, field: u32, v: u64) {
        self.raw_varint(u64::from(field) << 3 | 1);
        self.buf.extend_from_slice(&v.to_le_bytes());
    }

    pub fn fixed32(&mut self, field: u32, v: u32) {
        self.raw_varint(u64::from(field) << 3 | 5);
        self.buf.extend_from_slice(&v.to_le_bytes());
    }

    pub fn packed(&mut self, field: u32, values: impl IntoIterator<Item = u64>) {
        let mut inner = Writer::new();
        for v in values {
            inner.raw_varint(v);
        }
        if !inner.buf.is_empty() {
            self.bytes(field, &inner.buf);
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn messages_round_trip() {
        let mut w = Writer::new();
        w.varint(1, 300);
        w.bytes(2, b"hello");
        w.packed(3, [1, 2, 300, zigzag(-5)]);
        w.fixed64(4, 7);
        w.fixed32(5, 9);
        let mut f = Fields::new(&w.buf);
        assert_eq!(f.next_field().unwrap().unwrap(), (1, Value::Varint(300)));
        assert_eq!(f.next_field().unwrap().unwrap().1.str(), "hello");
        let (n, v) = f.next_field().unwrap().unwrap();
        assert_eq!(n, 3);
        let p: Vec<u64> = Packed::new(v.bytes()).collect();
        assert_eq!(p, vec![1, 2, 300, 9]);
        assert_eq!(unzigzag(p[3]), -5);
        assert_eq!(f.next_field().unwrap().unwrap(), (4, Value::Fixed64(7)));
        assert_eq!(f.next_field().unwrap().unwrap(), (5, Value::Fixed32(9)));
        assert!(f.next_field().is_none());
        assert!(Fields::new(&[0x0a, 5, 1]).next_field().unwrap().is_err());
    }
}
