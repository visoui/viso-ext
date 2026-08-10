//! Cutting a byte stream into whole MIDI messages.

/// The data bytes a status byte takes, `None` for a system exclusive start
/// (which runs to `F7`) or a byte that starts no message.
pub fn data_len(status: u8) -> Option<usize> {
    Some(match status {
        0x80..=0xBF | 0xE0..=0xEF => 2,
        0xC0..=0xDF => 1,
        0xF1 | 0xF3 => 1,
        0xF2 => 2,
        0xF6 | 0xF8..=0xFF => 0,
        _ => return None,
    })
}

/// Whether `m` is one whole message.
pub fn is_whole(m: &[u8]) -> bool {
    match m.first() {
        Some(0xF0) => {
            m.len() >= 2 && m[m.len() - 1] == 0xF7 && m[1..m.len() - 1].iter().all(|b| *b < 0x80)
        }
        Some(&s) => match data_len(s) {
            Some(n) => m.len() == 1 + n && m[1..].iter().all(|b| *b < 0x80),
            None => false,
        },
        None => false,
    }
}

/// Cuts a raw MIDI byte stream into whole messages: running status filled
/// in, real-time bytes delivered where they fall, system exclusive gathered
/// to its end.
#[derive(Debug, Default)]
pub struct Splitter {
    running: Option<u8>,
    message: Vec<u8>,
    want: usize,
    in_sysex: bool,
}

impl Splitter {
    /// A splitter with no message under way.
    pub fn new() -> Self {
        Self::default()
    }

    /// Takes `bytes`, calling `each` with every message they end.
    pub fn push(&mut self, bytes: &[u8], mut each: impl FnMut(&[u8])) {
        for &b in bytes {
            if b >= 0xF8 {
                each(&[b]);
                continue;
            }
            if self.in_sysex {
                if b == 0xF7 {
                    self.message.push(b);
                    each(&self.message);
                    self.message.clear();
                    self.in_sysex = false;
                    continue;
                }
                if b < 0x80 {
                    self.message.push(b);
                    continue;
                }
                // A status byte ends an unterminated sysex; it is dropped.
                self.message.clear();
                self.in_sysex = false;
            }
            if b == 0xF0 {
                self.running = None;
                self.in_sysex = true;
                self.message.clear();
                self.message.push(b);
                continue;
            }
            if b >= 0x80 {
                self.message.clear();
                self.message.push(b);
                self.want = data_len(b).unwrap_or(0);
                self.running = (b < 0xF0).then_some(b);
                if self.want == 0 {
                    if data_len(b).is_some() {
                        each(&self.message);
                    }
                    self.message.clear();
                }
                continue;
            }
            if self.message.is_empty() {
                let Some(status) = self.running else { continue };
                self.message.push(status);
                self.want = data_len(status).unwrap_or(0);
            }
            self.message.push(b);
            if self.message.len() == 1 + self.want {
                each(&self.message);
                self.message.clear();
            }
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn running_status_real_time_and_sysex_come_out_whole() {
        let mut s = Splitter::new();
        let mut out = Vec::new();
        s.push(
            &[0x90, 60, 100, 62, 0xF8, 90, 0xF0, 1, 2, 0xF7, 0xC0, 5],
            |m| out.push(m.to_vec()),
        );
        assert_eq!(
            out,
            vec![
                vec![0x90, 60, 100],
                vec![0xF8],
                vec![0x90, 62, 90],
                vec![0xF0, 1, 2, 0xF7],
                vec![0xC0, 5],
            ]
        );
        assert!(is_whole(&[0xF8]));
        assert!(!is_whole(&[0xF7]));
    }
}
