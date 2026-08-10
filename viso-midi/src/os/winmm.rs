//! The Windows multimedia MIDI API: `midiIn*` with a callback for an input,
//! `midiOutShortMsg` and long buffers for an output.

use std::io;
use std::sync::Mutex;

use windows::Win32::Media::Audio::{
    CALLBACK_FUNCTION, HMIDIIN, HMIDIOUT, MIDIHDR, MIDIINCAPSW, MIDIOUTCAPSW, midiInAddBuffer,
    midiInClose, midiInGetDevCapsW, midiInGetNumDevs, midiInOpen, midiInPrepareHeader, midiInReset,
    midiInStart, midiInStop, midiInUnprepareHeader, midiOutClose, midiOutGetDevCapsW,
    midiOutGetNumDevs, midiOutLongMsg, midiOutOpen, midiOutPrepareHeader, midiOutShortMsg,
    midiOutUnprepareHeader,
};
use windows::Win32::Media::{MM_MIM_DATA, MM_MIM_LONGDATA, MMSYSERR_NOERROR};

use crate::parse::{Splitter, data_len};
use crate::{OnMessage, Port};

fn check(r: u32) -> io::Result<()> {
    if r == MMSYSERR_NOERROR {
        Ok(())
    } else {
        Err(io::Error::other(format!("MIDI error {r}")))
    }
}

fn name(chars: &[u16]) -> String {
    let end = chars.iter().position(|&c| c == 0).unwrap_or(chars.len());
    String::from_utf16_lossy(&chars[..end])
}

pub(crate) fn inputs() -> io::Result<Vec<Port>> {
    // SAFETY: plain queries into a local caps struct.
    let n = unsafe { midiInGetNumDevs() };
    let mut out = Vec::new();
    for i in 0..n {
        let mut caps = MIDIINCAPSW::default();
        if unsafe {
            midiInGetDevCapsW(
                i as usize,
                &mut caps,
                std::mem::size_of::<MIDIINCAPSW>() as u32,
            )
        } == MMSYSERR_NOERROR
        {
            out.push(Port {
                id: format!("in:{i}"),
                name: name(&{ caps.szPname }),
            });
        }
    }
    Ok(out)
}

pub(crate) fn outputs() -> io::Result<Vec<Port>> {
    // SAFETY: plain queries into a local caps struct.
    let n = unsafe { midiOutGetNumDevs() };
    let mut out = Vec::new();
    for i in 0..n {
        let mut caps = MIDIOUTCAPSW::default();
        if unsafe {
            midiOutGetDevCapsW(
                i as usize,
                &mut caps,
                std::mem::size_of::<MIDIOUTCAPSW>() as u32,
            )
        } == MMSYSERR_NOERROR
        {
            out.push(Port {
                id: format!("out:{i}"),
                name: name(&{ caps.szPname }),
            });
        }
    }
    Ok(out)
}

fn index(port: &Port, prefix: &str) -> io::Result<u32> {
    port.id
        .strip_prefix(prefix)
        .and_then(|i| i.parse().ok())
        .ok_or_else(|| io::Error::new(io::ErrorKind::NotFound, "no such MIDI port"))
}

const SYSEX_BUFFER: usize = 4096;

struct Receiver {
    splitter: Splitter,
    on_message: OnMessage,
}

pub(crate) struct Input {
    handle: HMIDIIN,
    receiver: *mut Mutex<Receiver>,
    header: Box<MIDIHDR>,
    _buffer: Box<[u8; SYSEX_BUFFER]>,
}

// SAFETY: the receiver is reached only under its mutex; the handle may be
// used from any thread.
unsafe impl Send for Input {}

unsafe extern "system" fn callback(
    handle: HMIDIIN,
    msg: u32,
    instance: usize,
    param1: usize,
    param2: usize,
) {
    // SAFETY: `instance` is the input's receiver, alive until the device is
    // closed, which waits out the callbacks.
    let receiver = unsafe { &*(instance as *const Mutex<Receiver>) };
    let Ok(mut r) = receiver.lock() else { return };
    let r = &mut *r;
    let now = param2 as u64 * 1_000_000;
    let on = &mut r.on_message;
    if msg == MM_MIM_DATA {
        let bytes = (param1 as u32).to_le_bytes();
        let len = data_len(bytes[0]).map_or(1, |n| n + 1);
        r.splitter.push(&bytes[..len], |m| on(now, m));
    } else if msg == MM_MIM_LONGDATA {
        // SAFETY: param1 is the header handed back, its buffer valid.
        let header = unsafe { &mut *(param1 as *mut MIDIHDR) };
        let data = unsafe {
            std::slice::from_raw_parts(
                header.lpData.0 as *const u8,
                header.dwBytesRecorded as usize,
            )
        };
        r.splitter.push(data, |m| on(now, m));
        // Hand the buffer back for the next system exclusive; a reset
        // returns it empty, and it is not queued again then.
        if header.dwBytesRecorded > 0 {
            header.dwBytesRecorded = 0;
            // SAFETY: the header is still prepared and its buffer boxed.
            unsafe { midiInAddBuffer(handle, header, std::mem::size_of::<MIDIHDR>() as u32) };
        }
    }
}

pub(crate) fn open_input(port: &Port, on_message: OnMessage) -> io::Result<Input> {
    let id = index(port, "in:")?;
    let receiver = Box::into_raw(Box::new(Mutex::new(Receiver {
        splitter: Splitter::new(),
        on_message,
    })));
    let mut handle = HMIDIIN::default();
    // SAFETY: the callback and its instance stay valid until close.
    let r = unsafe {
        midiInOpen(
            &mut handle,
            id,
            Some(callback as *const () as usize),
            Some(receiver as usize),
            CALLBACK_FUNCTION,
        )
    };
    if let Err(e) = check(r) {
        // SAFETY: never handed to an open device.
        drop(unsafe { Box::from_raw(receiver) });
        return Err(e);
    }
    let mut buffer = Box::new([0u8; SYSEX_BUFFER]);
    let mut header = Box::new(MIDIHDR {
        lpData: windows::core::PSTR(buffer.as_mut_ptr()),
        dwBufferLength: SYSEX_BUFFER as u32,
        ..Default::default()
    });
    let size = std::mem::size_of::<MIDIHDR>() as u32;
    // SAFETY: the header and buffer are boxed and outlive the device.
    unsafe {
        check(midiInPrepareHeader(handle, &mut *header, size))?;
        check(midiInAddBuffer(handle, &mut *header, size))?;
        check(midiInStart(handle))?;
    }
    Ok(Input {
        handle,
        receiver,
        header,
        _buffer: buffer,
    })
}

impl Drop for Input {
    fn drop(&mut self) {
        let size = std::mem::size_of::<MIDIHDR>() as u32;
        // SAFETY: stopping and resetting returns the buffer; closing waits
        // out the callbacks, so the receiver is unreachable after.
        unsafe {
            midiInStop(self.handle);
            midiInReset(self.handle);
            midiInUnprepareHeader(self.handle, &mut *self.header, size);
            midiInClose(self.handle);
            drop(Box::from_raw(self.receiver));
        }
    }
}

pub(crate) struct Output {
    handle: HMIDIOUT,
}

// SAFETY: a MIDI out handle may be used from any thread.
unsafe impl Send for Output {}

pub(crate) fn open_output(port: &Port) -> io::Result<Output> {
    let id = index(port, "out:")?;
    let mut handle = HMIDIOUT::default();
    // SAFETY: a valid out-pointer and no callback.
    check(unsafe { midiOutOpen(&mut handle, id, None, None, Default::default()) })?;
    Ok(Output { handle })
}

impl Output {
    pub(crate) fn send(&self, message: &[u8]) -> io::Result<()> {
        if message[0] != 0xF0 {
            let mut word = [0u8; 4];
            word[..message.len()].copy_from_slice(message);
            // SAFETY: the handle is open.
            return check(unsafe { midiOutShortMsg(self.handle, u32::from_le_bytes(word)) });
        }
        let mut data = message.to_vec();
        let mut header = MIDIHDR {
            lpData: windows::core::PSTR(data.as_mut_ptr()),
            dwBufferLength: data.len() as u32,
            ..Default::default()
        };
        let size = std::mem::size_of::<MIDIHDR>() as u32;
        // SAFETY: the header and data live until unprepared, which fails
        // with "still playing" until the device is done with them.
        unsafe {
            check(midiOutPrepareHeader(self.handle, &mut header, size))?;
            check(midiOutLongMsg(self.handle, &header, size))?;
            while midiOutUnprepareHeader(self.handle, &mut header, size) != MMSYSERR_NOERROR {
                std::thread::sleep(std::time::Duration::from_millis(1));
            }
        }
        Ok(())
    }
}

impl Drop for Output {
    fn drop(&mut self) {
        // SAFETY: owned here, closed once.
        unsafe { midiOutClose(self.handle) };
    }
}
