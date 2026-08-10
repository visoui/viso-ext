//! MIDI ports on the platform's own MIDI service.
//!
//! [`inputs`] and [`outputs`] list the ports; [`open_input`] calls a handler
//! with each message a port receives (on the service's own thread, with a
//! timestamp in nanoseconds of the monotonic clock where the service gives
//! one) until the returned [`Input`] is dropped; [`open_output`] gives an
//! [`Output`] that sends messages. Messages are whole: a channel message, a
//! system message, or a system-exclusive message from `F0` to `F7`.
//!
//! * **macOS, iOS**: CoreMIDI — a client, an input port connected to the
//!   source, an output port sending to the destination.
//! * **Linux**: the ALSA raw MIDI devices (`/dev/snd/midiC*D*`), named from
//!   `/proc/asound`; a reader thread for an input.
//! * **Windows**: the multimedia MIDI API (`midiIn*`, `midiOut*`), short
//!   messages and system exclusive through long buffers.
//! * Elsewhere every list is empty and every open fails.
//!
//! [`Loopback`] is a pair of ports in memory, an output whose messages arrive
//! at its input, for tests.

use std::io;
use std::sync::{Arc, Mutex};

mod os;
pub mod parse;

/// A MIDI port: an input to receive from or an output to send to.
#[derive(Debug, Clone, PartialEq, Eq, Hash)]
pub struct Port {
    /// The service's identity for it, stable while the device stays attached.
    pub id: String,
    /// Its name, as the device or the service gives it.
    pub name: String,
}

/// A message's arrival: when, and its bytes.
pub type OnMessage = Box<dyn FnMut(u64, &[u8]) + Send + 'static>;

/// The ports MIDI can be received from.
pub fn inputs() -> io::Result<Vec<Port>> {
    os::inputs()
}

/// The ports MIDI can be sent to.
pub fn outputs() -> io::Result<Vec<Port>> {
    os::outputs()
}

/// Receives from `port`, calling `on_message` with each message until the
/// returned [`Input`] is dropped.
pub fn open_input(
    port: &Port,
    on_message: impl FnMut(u64, &[u8]) + Send + 'static,
) -> io::Result<Input> {
    Ok(Input {
        _inner: os::open_input(port, Box::new(on_message))?,
    })
}

/// Opens `port` for sending.
pub fn open_output(port: &Port) -> io::Result<Output> {
    Ok(Output {
        inner: OutputKind::Os(os::open_output(port)?),
    })
}

/// An open input; dropping it stops the messages.
pub struct Input {
    _inner: os::Input,
}

/// An open output.
pub struct Output {
    inner: OutputKind,
}

enum OutputKind {
    Os(os::Output),
    Loop(Arc<Mutex<Option<OnMessage>>>),
}

impl Output {
    /// Sends `message`: one whole MIDI message (a system-exclusive one from
    /// `F0` to `F7`). A malformed message is refused.
    pub fn send(&self, message: &[u8]) -> io::Result<()> {
        if !parse::is_whole(message) {
            return Err(io::Error::new(
                io::ErrorKind::InvalidInput,
                "not one whole MIDI message",
            ));
        }
        match &self.inner {
            OutputKind::Os(o) => o.send(message),
            OutputKind::Loop(to) => {
                if let Some(f) = to.lock().expect("loopback lock").as_mut() {
                    f(0, message);
                }
                Ok(())
            }
        }
    }
}

/// An output whose messages arrive at an input: a test double for a device.
pub struct Loopback {
    handler: Arc<Mutex<Option<OnMessage>>>,
}

impl Default for Loopback {
    fn default() -> Self {
        Self::new()
    }
}

impl Loopback {
    /// A loopback with nothing listening yet.
    pub fn new() -> Self {
        Loopback {
            handler: Arc::new(Mutex::new(None)),
        }
    }

    /// Listens on the loopback's input.
    pub fn listen(&self, on_message: impl FnMut(u64, &[u8]) + Send + 'static) {
        *self.handler.lock().expect("loopback lock") = Some(Box::new(on_message));
    }

    /// The loopback's output.
    pub fn output(&self) -> Output {
        Output {
            inner: OutputKind::Loop(Arc::clone(&self.handler)),
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn a_loopback_delivers_whole_messages_and_refuses_broken_ones() {
        let lb = Loopback::new();
        let seen = Arc::new(Mutex::new(Vec::new()));
        let s = Arc::clone(&seen);
        lb.listen(move |_, m| s.lock().unwrap().push(m.to_vec()));
        let out = lb.output();
        out.send(&[0x90, 60, 100]).unwrap();
        out.send(&[0xF0, 0x7E, 0x7F, 0x06, 0x01, 0xF7]).unwrap();
        assert!(
            out.send(&[0x90, 60]).is_err(),
            "a note on lacks its velocity"
        );
        assert!(out.send(&[0xF0, 0x01]).is_err(), "a sysex without its end");
        assert_eq!(seen.lock().unwrap().len(), 2);
    }

    #[test]
    fn listing_the_ports_does_not_fail() {
        assert!(inputs().is_ok());
        assert!(outputs().is_ok());
    }
}
