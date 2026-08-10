//! CoreMIDI: a client, an input port connected to a source, an output port
//! sending to a destination.

use std::ffi::{CStr, c_char, c_void};
use std::io;
use std::sync::{Mutex, OnceLock};

use crate::parse::Splitter;
use crate::{OnMessage, Port};

type OSStatus = i32;
type MIDIObjectRef = u32;
type MIDIClientRef = u32;
type MIDIPortRef = u32;
type MIDIEndpointRef = u32;
type CFStringRef = *const c_void;
type ItemCount = usize;
type MIDIReadProc = extern "C" fn(*const MIDIPacketList, *mut c_void, *mut c_void);

#[repr(C)]
struct MIDIPacketList {
    num_packets: u32,
    // The packets follow, each `MIDIPacket`, laid out by `MIDIPacketNext`.
}

const PACKET_HEADER: usize = 8 + 2; // timeStamp (u64) + length (u16)

#[link(name = "CoreMIDI", kind = "framework")]
unsafe extern "C" {
    fn MIDIClientCreate(
        name: CFStringRef,
        notify: *const c_void,
        refcon: *mut c_void,
        out: *mut MIDIClientRef,
    ) -> OSStatus;
    fn MIDIInputPortCreate(
        client: MIDIClientRef,
        name: CFStringRef,
        read: MIDIReadProc,
        refcon: *mut c_void,
        out: *mut MIDIPortRef,
    ) -> OSStatus;
    fn MIDIOutputPortCreate(
        client: MIDIClientRef,
        name: CFStringRef,
        out: *mut MIDIPortRef,
    ) -> OSStatus;
    fn MIDIPortConnectSource(
        port: MIDIPortRef,
        source: MIDIEndpointRef,
        refcon: *mut c_void,
    ) -> OSStatus;
    fn MIDIPortDisconnectSource(port: MIDIPortRef, source: MIDIEndpointRef) -> OSStatus;
    fn MIDIPortDispose(port: MIDIPortRef) -> OSStatus;
    fn MIDIGetNumberOfSources() -> ItemCount;
    fn MIDIGetSource(i: ItemCount) -> MIDIEndpointRef;
    fn MIDIGetNumberOfDestinations() -> ItemCount;
    fn MIDIGetDestination(i: ItemCount) -> MIDIEndpointRef;
    fn MIDIObjectGetStringProperty(
        obj: MIDIObjectRef,
        property: CFStringRef,
        out: *mut CFStringRef,
    ) -> OSStatus;
    fn MIDIObjectGetIntegerProperty(
        obj: MIDIObjectRef,
        property: CFStringRef,
        out: *mut i32,
    ) -> OSStatus;
    fn MIDIPacketListInit(list: *mut MIDIPacketList) -> *mut u8;
    fn MIDIPacketListAdd(
        list: *mut MIDIPacketList,
        size: usize,
        cur: *mut u8,
        time: u64,
        n: usize,
        data: *const u8,
    ) -> *mut u8;
    fn MIDISend(port: MIDIPortRef, dest: MIDIEndpointRef, list: *const MIDIPacketList) -> OSStatus;
    fn MIDISendSysex(request: *mut MIDISysexSendRequest) -> OSStatus;
    static kMIDIPropertyDisplayName: CFStringRef;
    static kMIDIPropertyUniqueID: CFStringRef;
}

#[repr(C)]
struct MIDISysexSendRequest {
    destination: MIDIEndpointRef,
    data: *const u8,
    bytes_to_send: u32,
    complete: u8,
    reserved: [u8; 3],
    completion_proc: Option<extern "C" fn(*mut MIDISysexSendRequest)>,
    completion_ref_con: *mut c_void,
}

#[link(name = "CoreFoundation", kind = "framework")]
unsafe extern "C" {
    fn CFStringCreateWithCString(alloc: *const c_void, s: *const c_char, enc: u32) -> CFStringRef;
    fn CFStringGetCString(s: CFStringRef, buf: *mut c_char, len: isize, enc: u32) -> u8;
    fn CFRelease(obj: *const c_void);
}

const UTF8: u32 = 0x0800_0100;

fn check(status: OSStatus) -> io::Result<()> {
    if status == 0 {
        Ok(())
    } else {
        Err(io::Error::other(format!("CoreMIDI error {status}")))
    }
}

/// A CFString of `s`, released when dropped.
struct CfString(CFStringRef);

impl CfString {
    fn new(s: &CStr) -> Self {
        // SAFETY: `s` is a NUL-terminated UTF-8 string; the result is owned.
        CfString(unsafe { CFStringCreateWithCString(std::ptr::null(), s.as_ptr(), UTF8) })
    }
}

impl Drop for CfString {
    fn drop(&mut self) {
        if !self.0.is_null() {
            // SAFETY: owned here, released once.
            unsafe { CFRelease(self.0) };
        }
    }
}

/// The process's CoreMIDI client, made on first use.
fn client() -> io::Result<MIDIClientRef> {
    static CLIENT: OnceLock<Result<MIDIClientRef, i32>> = OnceLock::new();
    let made = CLIENT.get_or_init(|| {
        let name = CfString::new(c"viso-midi");
        let mut client = 0;
        // SAFETY: a valid name and out-pointer; no notification callback.
        let status = unsafe {
            MIDIClientCreate(name.0, std::ptr::null(), std::ptr::null_mut(), &mut client)
        };
        if status == 0 { Ok(client) } else { Err(status) }
    });
    made.map_err(|s| io::Error::other(format!("CoreMIDI client: {s}")))
}

fn port_of(endpoint: MIDIEndpointRef) -> Port {
    let mut name = String::new();
    let mut s: CFStringRef = std::ptr::null();
    // SAFETY: a valid object and out-pointer; the copied string is released.
    if unsafe { MIDIObjectGetStringProperty(endpoint, kMIDIPropertyDisplayName, &mut s) } == 0
        && !s.is_null()
    {
        let mut buf = [0 as c_char; 256];
        // SAFETY: `buf` holds 256 bytes; the string is live until released.
        if unsafe { CFStringGetCString(s, buf.as_mut_ptr(), buf.len() as isize, UTF8) } != 0 {
            // SAFETY: CFStringGetCString wrote a NUL-terminated string.
            name = unsafe { CStr::from_ptr(buf.as_ptr()) }
                .to_string_lossy()
                .into_owned();
        }
        // SAFETY: the copy is owned by the caller of the Get.
        unsafe { CFRelease(s) };
    }
    let mut id = 0i32;
    // SAFETY: a valid object and out-pointer.
    unsafe { MIDIObjectGetIntegerProperty(endpoint, kMIDIPropertyUniqueID, &mut id) };
    Port {
        id: id.to_string(),
        name,
    }
}

pub(crate) fn inputs() -> io::Result<Vec<Port>> {
    // SAFETY: plain CoreMIDI queries.
    Ok((0..unsafe { MIDIGetNumberOfSources() })
        .map(|i| port_of(unsafe { MIDIGetSource(i) }))
        .collect())
}

pub(crate) fn outputs() -> io::Result<Vec<Port>> {
    // SAFETY: plain CoreMIDI queries.
    Ok((0..unsafe { MIDIGetNumberOfDestinations() })
        .map(|i| port_of(unsafe { MIDIGetDestination(i) }))
        .collect())
}

fn find(
    port: &Port,
    count: ItemCount,
    get: unsafe extern "C" fn(ItemCount) -> MIDIEndpointRef,
) -> io::Result<MIDIEndpointRef> {
    for i in 0..count {
        // SAFETY: `i` is below the count CoreMIDI gave.
        let e = unsafe { get(i) };
        if port_of(e).id == port.id {
            return Ok(e);
        }
    }
    Err(io::Error::new(io::ErrorKind::NotFound, "no such MIDI port"))
}

/// What an input's read callback holds: the splitter and the handler.
struct Receiver {
    splitter: Splitter,
    on_message: OnMessage,
}

pub(crate) struct Input {
    port: MIDIPortRef,
    source: MIDIEndpointRef,
    receiver: *mut Mutex<Receiver>,
}

// SAFETY: the receiver is reached only under its mutex.
unsafe impl Send for Input {}

extern "C" fn read(list: *const MIDIPacketList, refcon: *mut c_void, _src: *mut c_void) {
    // SAFETY: `refcon` is the input's receiver, alive until its port is
    // disposed, which waits for the callback.
    let receiver = unsafe { &*(refcon as *const Mutex<Receiver>) };
    let Ok(mut r) = receiver.lock() else { return };
    let r = &mut *r;
    // SAFETY: CoreMIDI hands a valid packet list for the call's length.
    unsafe {
        let n = (*list).num_packets;
        let mut p = (list as *const u8).add(4);
        for _ in 0..n {
            let time = std::ptr::read_unaligned(p as *const u64);
            let len = std::ptr::read_unaligned(p.add(8) as *const u16) as usize;
            let data = std::slice::from_raw_parts(p.add(PACKET_HEADER), len);
            let on = &mut r.on_message;
            r.splitter.push(data, |m| on(host_time_ns(time), m));
            p = p.add(PACKET_HEADER + len);
            // MIDIPacketNext: packets are 4-byte aligned on ARM.
            if cfg!(target_arch = "aarch64") {
                p = ((p as usize + 3) & !3) as *const u8;
            }
        }
    }
}

/// Mach absolute time in nanoseconds.
fn host_time_ns(t: u64) -> u64 {
    #[repr(C)]
    struct Timebase {
        numer: u32,
        denom: u32,
    }
    unsafe extern "C" {
        fn mach_timebase_info(info: *mut Timebase) -> i32;
    }
    static BASE: OnceLock<(u32, u32)> = OnceLock::new();
    let (n, d) = *BASE.get_or_init(|| {
        let mut tb = Timebase { numer: 1, denom: 1 };
        // SAFETY: a valid out-pointer.
        unsafe { mach_timebase_info(&mut tb) };
        (tb.numer, tb.denom.max(1))
    });
    (u128::from(t) * u128::from(n) / u128::from(d)) as u64
}

pub(crate) fn open_input(port: &Port, on_message: OnMessage) -> io::Result<Input> {
    let client = client()?;
    // SAFETY: a plain query.
    let source = find(port, unsafe { MIDIGetNumberOfSources() }, MIDIGetSource)?;
    let receiver = Box::into_raw(Box::new(Mutex::new(Receiver {
        splitter: Splitter::new(),
        on_message,
    })));
    let name = CfString::new(c"viso-midi in");
    let mut midi_port = 0;
    // SAFETY: the receiver outlives the port (freed after disposal).
    let made = unsafe {
        check(MIDIInputPortCreate(
            client,
            name.0,
            read,
            receiver.cast(),
            &mut midi_port,
        ))
        .and_then(|()| {
            check(MIDIPortConnectSource(
                midi_port,
                source,
                std::ptr::null_mut(),
            ))
        })
    };
    if let Err(e) = made {
        // SAFETY: never handed to a live port.
        drop(unsafe { Box::from_raw(receiver) });
        return Err(e);
    }
    Ok(Input {
        port: midi_port,
        source,
        receiver,
    })
}

impl Drop for Input {
    fn drop(&mut self) {
        // SAFETY: disposing the port waits out its callbacks, so the receiver
        // is unreachable after.
        unsafe {
            MIDIPortDisconnectSource(self.port, self.source);
            MIDIPortDispose(self.port);
            drop(Box::from_raw(self.receiver));
        }
    }
}

pub(crate) struct Output {
    port: MIDIPortRef,
    dest: MIDIEndpointRef,
}

pub(crate) fn open_output(port: &Port) -> io::Result<Output> {
    let client = client()?;
    // SAFETY: a plain query.
    let dest = find(
        port,
        unsafe { MIDIGetNumberOfDestinations() },
        MIDIGetDestination,
    )?;
    let name = CfString::new(c"viso-midi out");
    let mut midi_port = 0;
    // SAFETY: valid arguments and out-pointer.
    check(unsafe { MIDIOutputPortCreate(client, name.0, &mut midi_port) })?;
    Ok(Output {
        port: midi_port,
        dest,
    })
}

impl Output {
    pub(crate) fn send(&self, message: &[u8]) -> io::Result<()> {
        if message.len() > 256 {
            // A long system exclusive goes through the sysex request, which
            // CoreMIDI sends in pieces; wait for it to finish.
            let mut req = MIDISysexSendRequest {
                destination: self.dest,
                data: message.as_ptr(),
                bytes_to_send: message.len() as u32,
                complete: 0,
                reserved: [0; 3],
                completion_proc: None,
                completion_ref_con: std::ptr::null_mut(),
            };
            // SAFETY: the request and its data live until `complete` is set.
            check(unsafe { MIDISendSysex(&mut req) })?;
            // SAFETY: CoreMIDI writes `complete` from its thread.
            while unsafe { std::ptr::read_volatile(&req.complete) } == 0 {
                std::thread::sleep(std::time::Duration::from_millis(1));
            }
            return Ok(());
        }
        let mut buf = [0u8; 512];
        let list = buf.as_mut_ptr().cast::<MIDIPacketList>();
        // SAFETY: `buf` is big enough for one packet of up to 256 bytes.
        unsafe {
            let cur = MIDIPacketListInit(list);
            let cur = MIDIPacketListAdd(list, buf.len(), cur, 0, message.len(), message.as_ptr());
            if cur.is_null() {
                return Err(io::Error::other("MIDI packet list full"));
            }
            check(MIDISend(self.port, self.dest, list))
        }
    }
}

impl Drop for Output {
    fn drop(&mut self) {
        // SAFETY: owned here, disposed once.
        unsafe { MIDIPortDispose(self.port) };
    }
}
