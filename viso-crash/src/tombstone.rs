//! Android's tombstone, the protobuf `debuggerd` writes of a native crash,
//! and an ANR's traces, read for a report.

/// What a tombstone says.
#[derive(Debug, Clone, PartialEq)]
pub(crate) struct Tombstone {
    /// The signal and its code, the fault's address, the abort's message:
    /// `SIGSEGV (SEGV_MAPERR), fault addr 0x0`.
    pub(crate) message: String,
    /// The crashed thread's name.
    pub(crate) thread: Option<String>,
    /// Its frames, as `debuggerd` writes them.
    pub(crate) backtrace: String,
}

/// A protobuf field's value.
enum Field<'a> {
    Varint(u64),
    Bytes(&'a [u8]),
    Fixed,
}

/// The fields of a protobuf message, until one does not read.
struct Fields<'a>(&'a [u8]);

impl<'a> Fields<'a> {
    fn varint(&mut self) -> Option<u64> {
        let mut value = 0u64;
        for shift in (0..64).step_by(7) {
            let (&byte, rest) = self.0.split_first()?;
            self.0 = rest;
            value |= u64::from(byte & 0x7f) << shift;
            if byte & 0x80 == 0 {
                return Some(value);
            }
        }
        None
    }
}

impl<'a> Iterator for Fields<'a> {
    type Item = (u64, Field<'a>);

    fn next(&mut self) -> Option<Self::Item> {
        let key = self.varint()?;
        let value = match key & 7 {
            0 => Field::Varint(self.varint()?),
            1 | 5 => {
                let len = if key & 7 == 1 { 8 } else { 4 };
                self.0 = self.0.get(len..)?;
                Field::Fixed
            }
            2 => {
                let len = usize::try_from(self.varint()?).ok()?;
                let bytes = self.0.get(..len)?;
                self.0 = &self.0[len..];
                Field::Bytes(bytes)
            }
            _ => return None,
        };
        Some((key >> 3, value))
    }
}

fn text(bytes: &[u8]) -> String {
    String::from_utf8_lossy(bytes).into_owned()
}

/// A frame of a tombstone's backtrace, as `debuggerd` writes it.
fn frame(number: usize, bytes: &[u8]) -> String {
    let (mut pc, mut function, mut offset, mut file, mut build) = (0, None, 0, None, None);
    for (field, value) in Fields(bytes) {
        match (field, value) {
            (1, Field::Varint(v)) => pc = v,
            (4, Field::Bytes(b)) if !b.is_empty() => function = Some(text(b)),
            (5, Field::Varint(v)) => offset = v,
            (6, Field::Bytes(b)) => file = Some(text(b)),
            (8, Field::Bytes(b)) if !b.is_empty() => build = Some(text(b)),
            _ => {}
        }
    }
    let mut line = format!(
        "#{number:02} pc {pc:016x}  {}",
        file.as_deref().unwrap_or("<unknown>")
    );
    if let Some(function) = function {
        line.push_str(&format!(" ({function}+{offset})"));
    }
    if let Some(build) = build {
        line.push_str(&format!(" (BuildId: {build})"));
    }
    line
}

/// What the tombstone `bytes` says of the crash.
pub(crate) fn read(bytes: &[u8]) -> Option<Tombstone> {
    let (mut tid, mut signal, mut abort) = (None, None, None);
    let mut threads = Vec::new();
    for (field, value) in Fields(bytes) {
        match (field, value) {
            (6, Field::Varint(v)) => tid = Some(v),
            (10, Field::Bytes(b)) => signal = Some(b),
            (14, Field::Bytes(b)) if !b.is_empty() => abort = Some(text(b)),
            // `map<uint32, Thread>`: each entry a key and a value.
            (16, Field::Bytes(entry)) => {
                let thread = Fields(entry).find_map(|(f, v)| match (f, v) {
                    (2, Field::Bytes(thread)) => Some(thread),
                    _ => None,
                });
                threads.extend(thread);
            }
            _ => {}
        }
    }
    let (mut name, mut code, mut fault) = (String::new(), String::new(), None);
    for (field, value) in Fields(signal?) {
        match (field, value) {
            (2, Field::Bytes(b)) => name = text(b),
            (4, Field::Bytes(b)) => code = text(b),
            (9, Field::Varint(v)) => fault = Some(v),
            _ => {}
        }
    }
    let mut message = name;
    if !code.is_empty() {
        message.push_str(&format!(" ({code})"));
    }
    if let Some(fault) = fault {
        message.push_str(&format!(", fault addr {fault:#x}"));
    }
    if let Some(abort) = abort {
        message.push_str(&format!(": {abort}"));
    }
    let crashed = threads.into_iter().find(|thread| {
        Fields(thread).any(|(f, v)| matches!((f, v), (1, Field::Varint(id)) if Some(id) == tid))
    });
    let (mut thread, mut frames) = (None, Vec::new());
    for (field, value) in crashed.map(Fields).into_iter().flatten() {
        match (field, value) {
            (2, Field::Bytes(b)) => thread = Some(text(b)),
            (4, Field::Bytes(b)) => frames.push(frame(frames.len(), b)),
            _ => {}
        }
    }
    Some(Tombstone {
        message,
        thread,
        backtrace: frames.join("\n"),
    })
}

/// The main thread's part of an ANR's traces: from its `"main"` line to
/// the blank line ending it.
pub(crate) fn anr_main_thread(traces: &str) -> Option<String> {
    let start = traces.find("\n\"main\"")? + 1;
    let rest = &traces[start..];
    let end = rest.find("\n\n").unwrap_or(rest.len());
    Some(rest[..end].to_owned())
}

#[cfg(test)]
mod tests {
    use super::*;

    /// A protobuf writer, enough for a tombstone.
    #[derive(Default)]
    struct Message(Vec<u8>);

    fn encoded(mut value: u64) -> Vec<u8> {
        let mut out = Vec::new();
        while value >= 0x80 {
            out.push((value as u8 & 0x7f) | 0x80);
            value >>= 7;
        }
        out.push(value as u8);
        out
    }

    impl Message {
        fn varint(mut self, field: u64, value: u64) -> Self {
            self.0.extend(encoded(field << 3));
            self.0.extend(encoded(value));
            self
        }

        fn bytes(mut self, field: u64, bytes: &[u8]) -> Self {
            self.0.extend(encoded(field << 3 | 2));
            self.0.extend(encoded(bytes.len() as u64));
            self.0.extend(bytes);
            self
        }
    }

    #[test]
    fn a_tombstone_names_its_signal_and_the_crashed_thread_s_frames() {
        let frame = |pc: u64, function: &str| {
            Message::default()
                .varint(1, pc)
                .bytes(4, function.as_bytes())
                .varint(5, 24)
                .bytes(6, b"/data/app/notes/lib/arm64/libnotes.so")
                .bytes(8, b"abc123")
                .0
        };
        let crashed = Message::default()
            .varint(1, 4321)
            .bytes(2, b"viso-main")
            .bytes(4, &frame(0x4a5b8, "notes::save"))
            .bytes(4, &frame(0x4a000, ""))
            .0;
        let other = Message::default().varint(1, 99).bytes(2, b"other").0;
        let signal = Message::default()
            .varint(1, 11)
            .bytes(2, b"SIGSEGV")
            .varint(3, 1)
            .bytes(4, b"SEGV_MAPERR")
            .varint(8, 1)
            .varint(9, 0x10)
            .0;
        let bytes = Message::default()
            .varint(1, 3)
            .bytes(2, b"google/sdk/emu:16/abc")
            .varint(5, 4321)
            .varint(6, 4321)
            .bytes(10, &signal)
            .bytes(16, &Message::default().varint(1, 99).bytes(2, &other).0)
            .bytes(16, &Message::default().varint(1, 4321).bytes(2, &crashed).0)
            .0;
        let told = read(&bytes).unwrap();
        assert_eq!(told.message, "SIGSEGV (SEGV_MAPERR), fault addr 0x10");
        assert_eq!(told.thread.as_deref(), Some("viso-main"));
        assert_eq!(
            told.backtrace,
            "#00 pc 000000000004a5b8  /data/app/notes/lib/arm64/libnotes.so (notes::save+24) (BuildId: abc123)\n\
             #01 pc 000000000004a000  /data/app/notes/lib/arm64/libnotes.so (BuildId: abc123)"
        );
        assert_eq!(read(b"\xff"), None);
    }

    #[test]
    fn an_anr_s_main_thread_is_its_part_of_the_traces() {
        let traces = "----- pid 7 -----\n\n\"main\" prio=5 tid=1 Sleeping\n  at java.lang.Thread.sleep\n\n\"other\" tid=2\n";
        assert_eq!(
            anr_main_thread(traces).as_deref(),
            Some("\"main\" prio=5 tid=1 Sleeping\n  at java.lang.Thread.sleep")
        );
    }
}
