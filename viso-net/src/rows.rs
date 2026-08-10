//! An ASUN sequence body decoded a row at a time, as its bytes arrive.
//!
//! Text cuts each row out of `[{schema}]:(row),(row),…` with a scanner that
//! keeps its place across chunks, so every byte is read once, and decodes
//! it as `{schema}:(row)`. Binary reads the row count, then decodes each row
//! once its bytes are in: a row cut short is tried again only after the
//! buffer has doubled past it, so a large row costs linear time too. A text
//! body of another shape (a plain array, `[]`) is decoded whole at its end.

use std::collections::VecDeque;
use std::marker::PhantomData;

use crate::{Error, Response, Result};

/// The rows of an ASUN sequence body, `Vec<T>` on the wire, each decoded as
/// soon as its bytes are in ([`Response::asun_rows`]).
pub struct AsunRows<T> {
    response: Response,
    binary: bool,
    buf: Vec<u8>,
    ended: bool,
    text: Text,
    bin: Binary,
    /// A body decoded whole, handed out a row at a time.
    whole: VecDeque<T>,
    /// `{schema}:(row)`, rebuilt for each row.
    scratch: String,
    _rows: PhantomData<fn() -> T>,
}

impl<T> std::fmt::Debug for AsunRows<T> {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("AsunRows")
            .field("response", &self.response)
            .field("binary", &self.binary)
            .finish_non_exhaustive()
    }
}

impl<T> AsunRows<T>
where
    T: for<'de> asun::AsunDecode<'de> + for<'de> asun::AsunDecodeBinary<'de>,
{
    pub(crate) fn new(response: Response) -> AsunRows<T> {
        AsunRows {
            binary: response.content_type() == Some(crate::ASUN_BINARY),
            response,
            buf: Vec::new(),
            ended: false,
            text: Text::default(),
            bin: Binary::default(),
            whole: VecDeque::new(),
            scratch: String::new(),
            _rows: PhantomData,
        }
    }

    /// The next row; `None` once the body has no more.
    pub async fn next(&mut self) -> Result<Option<T>> {
        loop {
            if let Some(row) = self.whole.pop_front() {
                return Ok(Some(row));
            }
            if self.binary {
                match self.bin.next(&self.buf, self.ended).map_err(Error::Body)? {
                    Found::Row(row) => return Ok(Some(row)),
                    Found::More => self.fill().await?,
                    Found::End | Found::Whole => return Ok(None),
                }
                continue;
            }
            match self.text.next(&self.buf, self.ended).map_err(Error::Body)? {
                Found::Row((start, end)) => return self.text_row(start, end).map(Some),
                Found::Whole => {
                    let rows: Vec<T> =
                        asun::decode(utf8(&self.buf)?).map_err(|e| Error::Body(e.to_string()))?;
                    self.buf = Vec::new();
                    self.text.step = Step::Done;
                    if rows.is_empty() {
                        return Ok(None);
                    }
                    self.whole.extend(rows);
                }
                Found::End => return Ok(None),
                Found::More => self.fill().await?,
            }
        }
    }

    /// Appends the body's next chunk, first dropping what is read once it
    /// is at least half the buffer.
    async fn fill(&mut self) -> Result<()> {
        let keep = if self.binary {
            self.bin.at
        } else {
            self.text.keep()
        };
        if keep > 0 && keep * 2 >= self.buf.len() {
            self.buf.drain(..keep);
            if self.binary {
                self.bin.at -= keep;
            } else {
                self.text.shift(keep);
            }
        }
        match self.response.chunk().await? {
            Some(chunk) if self.buf.is_empty() => self.buf = chunk,
            Some(chunk) => self.buf.extend_from_slice(&chunk),
            None => self.ended = true,
        }
        Ok(())
    }

    fn text_row(&mut self, start: usize, end: usize) -> Result<T> {
        let row = utf8(&self.buf[start..end])?;
        self.scratch.clear();
        self.scratch.push_str(&self.text.schema);
        self.scratch.push(':');
        self.scratch.push_str(row);
        asun::decode(&self.scratch).map_err(|e| Error::Body(e.to_string()))
    }
}

fn utf8(bytes: &[u8]) -> Result<&str> {
    std::str::from_utf8(bytes).map_err(|e| Error::Body(e.to_string()))
}

/// What the buffered bytes hold next.
#[derive(Debug, PartialEq, Eq)]
enum Found<R> {
    /// A whole row.
    Row(R),
    /// Nothing yet: the body's next chunk is needed.
    More,
    /// No more rows.
    End,
    /// A body that is not a sequence of rows, read to its end.
    Whole,
}

/// Where the text scanner is in the body's grammar.
#[derive(Debug, Default, Clone, Copy, PartialEq, Eq)]
enum Step {
    /// Before the `[`, a byte-order mark allowed.
    #[default]
    Head,
    /// After the `[`: a `{` opens the schema.
    Open,
    Schema,
    /// After the schema, before its `]`.
    Close,
    Colon,
    /// Before the first row, or the end.
    First,
    Row,
    /// After a row: a `,` or the end.
    Sep,
    /// After a `,`: a row.
    Next,
    /// Not a sequence of rows: read whole.
    Whole,
    Done,
}

/// Where the text scanner is inside a token.
#[derive(Debug, Default, Clone, Copy, PartialEq, Eq)]
enum Lex {
    #[default]
    Code,
    /// A `/` that may open a comment.
    Slash,
    Comment,
    /// A `*` in a comment, which may close it.
    Star,
    Str,
    /// A `\` in a quoted string.
    Escape,
}

/// The text scanner, which keeps its place across chunks.
#[derive(Debug, Default)]
struct Text {
    step: Step,
    lex: Lex,
    /// The next byte to read.
    at: usize,
    /// Where the schema or row being read starts.
    mark: usize,
    depth: u32,
    /// The schema's text, `{…}`.
    schema: String,
}

impl Text {
    /// The bytes before this are read and may go.
    fn keep(&self) -> usize {
        match self.step {
            Step::Schema | Step::Row => self.mark,
            // A body read whole needs all of it.
            Step::Head | Step::Open | Step::Whole => 0,
            _ => self.at,
        }
    }

    fn shift(&mut self, by: usize) {
        self.at -= by;
        self.mark = self.mark.saturating_sub(by);
    }

    /// The next row's bytes, `start..end`.
    fn next(
        &mut self,
        buf: &[u8],
        ended: bool,
    ) -> std::result::Result<Found<(usize, usize)>, String> {
        while self.at < buf.len() {
            if self.step == Step::Whole {
                self.at = buf.len();
                break;
            }
            let i = self.at;
            let byte = buf[i];
            self.at += 1;
            match self.lex {
                Lex::Comment => {
                    if byte == b'*' {
                        self.lex = Lex::Star;
                    }
                    continue;
                }
                Lex::Star => {
                    self.lex = match byte {
                        b'/' => Lex::Code,
                        b'*' => Lex::Star,
                        _ => Lex::Comment,
                    };
                    continue;
                }
                Lex::Str => {
                    self.lex = match byte {
                        b'\\' => Lex::Escape,
                        b'"' => Lex::Code,
                        _ => Lex::Str,
                    };
                    continue;
                }
                Lex::Escape => {
                    self.lex = Lex::Str;
                    continue;
                }
                Lex::Slash => {
                    self.lex = Lex::Code;
                    if byte == b'*' {
                        self.lex = Lex::Comment;
                        continue;
                    }
                    // A plain `/` is text inside a value, and nothing outside.
                    if !matches!(self.step, Step::Schema | Step::Row) {
                        return Err(unexpected(b'/', self.step));
                    }
                }
                Lex::Code => {}
            }
            if byte == b'/' {
                self.lex = Lex::Slash;
                continue;
            }
            match self.step {
                Step::Whole | Step::Done => {}
                Step::Schema | Step::Row => match byte {
                    b'"' => self.lex = Lex::Str,
                    b'(' | b'[' | b'{' => self.depth += 1,
                    b')' | b']' | b'}' => {
                        self.depth -= 1;
                        if self.depth == 0 {
                            let (start, end) = (self.mark, i + 1);
                            if self.step == Step::Schema {
                                self.schema = std::str::from_utf8(&buf[start..end])
                                    .map_err(|e| e.to_string())?
                                    .to_owned();
                                self.step = Step::Close;
                            } else {
                                self.step = Step::Sep;
                                return Ok(Found::Row((start, end)));
                            }
                        }
                    }
                    _ => {}
                },
                _ if matches!(byte, b' ' | b'\t' | b'\r' | b'\n') => {}
                Step::Head if i < 3 && byte == BOM[i] && buf[..i] == BOM[..i] => {}
                Step::Head if byte == b'[' => self.step = Step::Open,
                Step::Head => self.step = Step::Whole,
                Step::Open if byte != b'{' => self.step = Step::Whole,
                Step::Open | Step::First | Step::Next => {
                    let opens = if self.step == Step::Open { b'{' } else { b'(' };
                    if byte != opens {
                        return Err(unexpected(byte, self.step));
                    }
                    self.step = if opens == b'{' {
                        Step::Schema
                    } else {
                        Step::Row
                    };
                    self.mark = i;
                    self.depth = 1;
                }
                Step::Close if byte == b']' => self.step = Step::Colon,
                Step::Colon if byte == b':' => self.step = Step::First,
                Step::Sep if byte == b',' => self.step = Step::Next,
                Step::Close | Step::Colon | Step::Sep => return Err(unexpected(byte, self.step)),
            }
        }
        if !ended {
            return Ok(Found::More);
        }
        match (self.step, self.lex) {
            (Step::Whole, _) => Ok(Found::Whole),
            (Step::Head, Lex::Code) => Err("the body is empty".to_owned()),
            (Step::First | Step::Sep | Step::Done, Lex::Code) => {
                self.step = Step::Done;
                Ok(Found::End)
            }
            (Step::Open, Lex::Code) => Ok(Found::Whole),
            _ => Err("the body ends inside a row".to_owned()),
        }
    }
}

const BOM: [u8; 3] = [0xEF, 0xBB, 0xBF];

fn unexpected(byte: u8, step: Step) -> String {
    let wanted = match step {
        Step::Open => "a schema",
        Step::Close => "the schema's `]`",
        Step::Colon => "the `:` after the schema",
        Step::First | Step::Next => "a row",
        Step::Sep => "a `,` between rows",
        _ => "a sequence of rows",
    };
    format!("`{}` where {wanted} was wanted", byte.escape_ascii())
}

/// The binary reader: the row count, then each row as its bytes are in.
#[derive(Debug, Default)]
struct Binary {
    /// The rows left to read, once the count is.
    left: Option<u64>,
    /// Where the next row starts.
    at: usize,
    /// How many bytes from `at` a row needs before it is tried again.
    wait: usize,
}

impl Binary {
    fn next<T>(&mut self, buf: &[u8], ended: bool) -> std::result::Result<Found<T>, String>
    where
        T: for<'de> asun::AsunDecodeBinary<'de>,
    {
        let have = buf.len() - self.at;
        if !ended && have < self.wait {
            return Ok(Found::More);
        }
        let mut decoder = asun::binary::BinaryDecoder::new(&buf[self.at..]);
        let read = match self.left {
            Some(0) if have == 0 => return Ok(Found::End),
            Some(0) if ended => return Err(asun::Error::TrailingBytes.to_string()),
            Some(0) => return Ok(Found::More),
            Some(_) => T::decode_binary(&mut decoder).map(Some),
            None => match decoder.read_u64() {
                Ok(count) if count > asun::DEFAULT_MAX_SEQUENCE_LEN as u64 => {
                    Err(asun::Error::SequenceTooLong)
                }
                Ok(count) => {
                    self.left = Some(count);
                    Ok(None)
                }
                Err(e) => Err(e),
            },
        };
        match read {
            Ok(row) => {
                self.at += have - decoder.remaining();
                self.wait = 0;
                match row {
                    Some(row) => {
                        self.left = self.left.map(|left| left - 1);
                        Ok(Found::Row(row))
                    }
                    None => self.next(buf, ended),
                }
            }
            Err(asun::Error::Eof) if !ended => {
                self.wait = (have * 2).max(have + 1);
                Ok(Found::More)
            }
            Err(e) => Err(e.to_string()),
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn a_text_row_is_found_before_the_body_ends_and_each_byte_read_once() {
        let body = b"[{id,name}]:(1,\"a)b\"),(2,c)";
        let mut text = Text::default();
        // The first row's `)` is not in yet.
        assert_eq!(text.next(&body[..19], false), Ok(Found::More));
        assert_eq!(text.at, 19);
        assert_eq!(text.next(&body[..21], false), Ok(Found::Row((12, 21))));
        assert_eq!(text.schema, "{id,name}");
        assert_eq!(text.next(&body[..], false), Ok(Found::Row((22, 27))));
        assert_eq!(text.next(&body[..], false), Ok(Found::More));
        assert_eq!(text.next(&body[..], true), Ok(Found::End));
    }

    #[test]
    fn a_binary_row_cut_short_waits_for_the_buffer_to_double() {
        let rows: Vec<String> = vec!["x".repeat(100), "y".into()];
        let body = asun::encode_binary(&rows).unwrap();
        let mut bin = Binary::default();
        assert_eq!(bin.next::<String>(&body[..10], false), Ok(Found::More));
        // The count is read; 9 bytes of the row were there.
        assert_eq!((bin.at, bin.wait), (1, 18));
        assert_eq!(bin.next::<String>(&body[..18], false), Ok(Found::More));
        let row = bin.next::<String>(&body, false);
        assert_eq!(row, Ok(Found::Row("x".repeat(100))));
        assert_eq!(bin.next::<String>(&body, false), Ok(Found::Row("y".into())));
        assert_eq!(bin.next::<String>(&body, true), Ok(Found::End));
    }
}
