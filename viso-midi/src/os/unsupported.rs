//! No MIDI service here: nothing listed, nothing opens.

use std::io;

use crate::{OnMessage, Port};

pub(crate) struct Input;
pub(crate) struct Output;

fn unsupported() -> io::Error {
    io::Error::new(
        io::ErrorKind::Unsupported,
        "no MIDI service on this platform",
    )
}

pub(crate) fn inputs() -> io::Result<Vec<Port>> {
    Ok(Vec::new())
}

pub(crate) fn outputs() -> io::Result<Vec<Port>> {
    Ok(Vec::new())
}

pub(crate) fn open_input(_: &Port, _: OnMessage) -> io::Result<Input> {
    Err(unsupported())
}

pub(crate) fn open_output(_: &Port) -> io::Result<Output> {
    Err(unsupported())
}

impl Output {
    pub(crate) fn send(&self, _: &[u8]) -> io::Result<()> {
        Err(unsupported())
    }
}
