//! No pseudo-terminals here (the web, bare metal).

use std::io;

use crate::{Command, Size};

pub(crate) struct Pty;
pub(crate) struct Output;

fn unsupported() -> io::Error {
    io::Error::new(
        io::ErrorKind::Unsupported,
        "no pseudo-terminal on this platform",
    )
}

pub(crate) fn spawn(_: &Command, _: Size) -> io::Result<(Pty, Output)> {
    Err(unsupported())
}

impl Pty {
    pub(crate) fn write(&self, _: &[u8]) -> io::Result<()> {
        Err(unsupported())
    }
    pub(crate) fn resize(&self, _: Size) -> io::Result<()> {
        Err(unsupported())
    }
    pub(crate) fn pid(&self) -> u32 {
        0
    }
    pub(crate) fn try_wait(&self) -> io::Result<Option<i32>> {
        Err(unsupported())
    }
    pub(crate) fn wait(&self) -> io::Result<i32> {
        Err(unsupported())
    }
    pub(crate) fn kill(&self) -> io::Result<()> {
        Err(unsupported())
    }
}

impl Output {
    pub(crate) fn read(&mut self, _: &mut [u8]) -> io::Result<usize> {
        Ok(0)
    }
}
