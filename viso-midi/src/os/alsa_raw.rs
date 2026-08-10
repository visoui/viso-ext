//! The ALSA raw MIDI devices: `/dev/snd/midiC<card>D<device>`, read on a
//! thread for an input and written for an output, named from `/proc/asound`.

use std::fs::{File, OpenOptions};
use std::io::{self, Read, Write};
use std::os::fd::AsRawFd;
use std::os::unix::fs::OpenOptionsExt;
use std::sync::Arc;
use std::sync::atomic::{AtomicBool, Ordering};
use std::thread::JoinHandle;

use crate::parse::Splitter;
use crate::{OnMessage, Port};

/// The raw MIDI devices present, with their names.
fn devices() -> io::Result<Vec<Port>> {
    let mut out = Vec::new();
    let dir = match std::fs::read_dir("/dev/snd") {
        Ok(d) => d,
        Err(e) if e.kind() == io::ErrorKind::NotFound => return Ok(out),
        Err(e) => return Err(e),
    };
    for entry in dir.flatten() {
        let file = entry.file_name();
        let Some(name) = file.to_str() else { continue };
        let Some(rest) = name.strip_prefix("midiC") else {
            continue;
        };
        let Some((card, device)) = rest.split_once('D') else {
            continue;
        };
        let (Ok(card), Ok(device)) = (card.parse::<u32>(), device.parse::<u32>()) else {
            continue;
        };
        let label = std::fs::read_to_string(format!("/proc/asound/card{card}/midi{device}"))
            .ok()
            .and_then(|s| s.lines().next().map(str::to_owned))
            .or_else(|| {
                std::fs::read_to_string(format!("/proc/asound/card{card}/id"))
                    .ok()
                    .map(|s| s.trim().to_owned())
            })
            .unwrap_or_else(|| format!("MIDI {card}:{device}"));
        out.push(Port {
            id: format!("/dev/snd/{name}"),
            name: label,
        });
    }
    out.sort_by(|a, b| a.id.cmp(&b.id));
    Ok(out)
}

pub(crate) fn inputs() -> io::Result<Vec<Port>> {
    devices()
}

pub(crate) fn outputs() -> io::Result<Vec<Port>> {
    devices()
}

pub(crate) struct Input {
    stop: Arc<AtomicBool>,
    thread: Option<JoinHandle<()>>,
}

pub(crate) fn open_input(port: &Port, mut on_message: OnMessage) -> io::Result<Input> {
    let mut file = OpenOptions::new()
        .read(true)
        .custom_flags(libc::O_NONBLOCK)
        .open(&port.id)?;
    let stop = Arc::new(AtomicBool::new(false));
    let halt = Arc::clone(&stop);
    let thread = std::thread::Builder::new()
        .name("viso-midi".into())
        .spawn(move || {
            let mut splitter = Splitter::new();
            let mut buf = [0u8; 1024];
            let fd = file.as_raw_fd();
            while !halt.load(Ordering::Relaxed) {
                let mut poll = libc::pollfd {
                    fd,
                    events: libc::POLLIN,
                    revents: 0,
                };
                // SAFETY: one valid pollfd; a 100 ms timeout so a stop is seen.
                let ready = unsafe { libc::poll(&mut poll, 1, 100) };
                if ready <= 0 {
                    continue;
                }
                match file.read(&mut buf) {
                    Ok(0) => break,
                    Ok(n) => {
                        let now = monotonic_ns();
                        splitter.push(&buf[..n], |m| on_message(now, m));
                    }
                    Err(e) if e.kind() == io::ErrorKind::WouldBlock => {}
                    Err(_) => break,
                }
            }
        })?;
    Ok(Input {
        stop,
        thread: Some(thread),
    })
}

fn monotonic_ns() -> u64 {
    let mut ts = libc::timespec {
        tv_sec: 0,
        tv_nsec: 0,
    };
    // SAFETY: a valid out-pointer.
    unsafe { libc::clock_gettime(libc::CLOCK_MONOTONIC, &mut ts) };
    ts.tv_sec as u64 * 1_000_000_000 + ts.tv_nsec as u64
}

impl Drop for Input {
    fn drop(&mut self) {
        self.stop.store(true, Ordering::Relaxed);
        if let Some(t) = self.thread.take() {
            let _ = t.join();
        }
    }
}

pub(crate) struct Output {
    file: File,
}

pub(crate) fn open_output(port: &Port) -> io::Result<Output> {
    Ok(Output {
        file: OpenOptions::new().write(true).open(&port.id)?,
    })
}

impl Output {
    pub(crate) fn send(&self, message: &[u8]) -> io::Result<()> {
        (&self.file).write_all(message)
    }
}
