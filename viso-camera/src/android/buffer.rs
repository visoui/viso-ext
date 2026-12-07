//! The hardware buffer a camera's picture lies in, mapped for the taps:
//! its planes read where they lie when they are NV12 already and upright,
//! else gathered upright into NV12. Mapping planes takes Android 10 (API
//! 29); before it, the taps see nothing.

use std::ffi::{c_char, c_int, c_void};
use std::ptr;
use std::sync::OnceLock;

use viso_handle::ExternalImage;
use viso_media::{CameraFacing, ImageReader, YuvMatrix};

use crate::planes::{Plane, gather_nv12};
use crate::tap::{self, TapFrame, TapPixels};

type AHardwareBuffer = c_void;

/// `AHardwareBuffer_Desc`.
#[repr(C)]
#[derive(Default)]
struct Desc {
    width: u32,
    height: u32,
    layers: u32,
    format: u32,
    usage: u64,
    stride: u32,
    rfu0: u32,
    rfu1: u64,
}

/// `AHardwareBuffer_Plane`.
#[repr(C)]
#[derive(Clone, Copy)]
struct MappedPlane {
    data: *mut c_void,
    pixel_stride: u32,
    row_stride: u32,
}

/// `AHardwareBuffer_Planes`.
#[repr(C)]
struct MappedPlanes {
    count: u32,
    planes: [MappedPlane; 4],
}

/// `AHARDWAREBUFFER_USAGE_CPU_READ_OFTEN`, as the framework's reader makes
/// its buffers.
const CPU_READ_OFTEN: u64 = 3;
const RTLD_NOW: c_int = 2;

unsafe extern "C" {
    fn dlopen(name: *const c_char, flags: c_int) -> *mut c_void;
    fn dlsym(handle: *mut c_void, name: *const c_char) -> *mut c_void;
}

type Describe = unsafe extern "C" fn(*const AHardwareBuffer, *mut Desc);
type LockPlanes =
    unsafe extern "C" fn(*mut AHardwareBuffer, u64, i32, *const c_void, *mut MappedPlanes) -> c_int;
type Unlock = unsafe extern "C" fn(*mut AHardwareBuffer, *mut i32) -> c_int;

/// The buffer calls the taps need, looked up at run time: `lockPlanes`
/// is not there before Android 10.
struct Calls {
    describe: Describe,
    lock_planes: LockPlanes,
    unlock: Unlock,
}

fn calls() -> Option<&'static Calls> {
    static CALLS: OnceLock<Option<Calls>> = OnceLock::new();
    CALLS
        .get_or_init(|| {
            // SAFETY: `libandroid.so` is loaded in every app and stays so;
            // each symbol is given its C signature from the NDK's
            // `hardware_buffer.h`, and a function pointer is the size of the
            // data pointer `dlsym` returns.
            unsafe {
                let library = dlopen(c"libandroid.so".as_ptr(), RTLD_NOW);
                if library.is_null() {
                    return None;
                }
                let symbol = |name: &std::ffi::CStr| {
                    let symbol = dlsym(library, name.as_ptr());
                    (!symbol.is_null()).then_some(symbol)
                };
                Some(Calls {
                    describe: std::mem::transmute::<*mut c_void, Describe>(symbol(
                        c"AHardwareBuffer_describe",
                    )?),
                    lock_planes: std::mem::transmute::<*mut c_void, LockPlanes>(symbol(
                        c"AHardwareBuffer_lockPlanes",
                    )?),
                    unlock: std::mem::transmute::<*mut c_void, Unlock>(symbol(
                        c"AHardwareBuffer_unlock",
                    )?),
                })
            }
        })
        .as_ref()
}

/// Lends the taps the picture `images` shows now, upright, its planes
/// mapped for reading while they look; gathered into `gathered` where they
/// are not NV12 or not upright as they lie.
pub(super) fn hand(images: &ImageReader, facing: CameraFacing, gathered: &mut (Vec<u8>, Vec<u8>)) {
    let Some(ExternalImage::AndroidHardwareBuffer {
        buffer,
        x,
        y,
        width,
        height,
        turns,
        ..
    }) = images.shown().and_then(|frame| frame.native())
    else {
        return;
    };
    let Some(calls) = calls() else {
        return;
    };
    let time = tap::now();
    let mut desc = Desc::default();
    let empty = MappedPlane {
        data: ptr::null_mut(),
        pixel_stride: 0,
        row_stride: 0,
    };
    let mut mapped = MappedPlanes {
        count: 0,
        planes: [empty; 4],
    };
    // SAFETY: the buffer of the image the reader holds while it is shown,
    // which the camera finished writing before handing it over; it is
    // locked for reading around the reads of its planes, each holding the
    // buffer's samples at its strides, and unlocked once.
    unsafe {
        (calls.describe)(buffer, &mut desc);
        if (calls.lock_planes)(buffer, CPU_READ_OFTEN, -1, ptr::null(), &mut mapped) != 0 {
            return;
        }
        if mapped.count >= 3 {
            let size = (desc.width as usize, desc.height as usize);
            let at = (x as usize, y as usize);
            let picture = (width as usize, height as usize);
            let planes = [mapped.planes[0], mapped.planes[1], mapped.planes[2]];
            if let Some((width, height, pixels)) =
                pixels(planes, size, at, picture, turns, gathered)
            {
                tap::hand(&TapFrame {
                    width,
                    height,
                    pixels,
                    time,
                    facing: Some(facing),
                });
            }
        }
        (calls.unlock)(buffer, ptr::null_mut());
    }
}

/// The picture of `picture` size at `at` in the `size` buffer whose planes
/// are `mapped`, upright: as NV12 where it lies so, else gathered into
/// `gathered`; its size as it shows.
///
/// # Safety
///
/// The planes are mapped, each holding the buffer's samples at its
/// strides, Y at full resolution and Cb and Cr at half.
unsafe fn pixels<'a>(
    [y, cb, cr]: [MappedPlane; 3],
    (buffer_width, buffer_height): (usize, usize),
    (left, top): (usize, usize),
    (width, height): (usize, usize),
    turns: u8,
    gathered: &'a mut (Vec<u8>, Vec<u8>),
) -> Option<(u32, u32, TapPixels<'a>)> {
    let (half_width, half_height) = (buffer_width.div_ceil(2), buffer_height.div_ceil(2));
    if [y, cb, cr]
        .iter()
        .any(|p| p.data.is_null() || p.pixel_stride == 0)
        || buffer_width == 0
        || buffer_height == 0
        || left + width > buffer_width
        || top + height > buffer_height
    {
        return None;
    }
    let extent = |p: &MappedPlane, w: usize, h: usize| {
        (h - 1) * p.row_stride as usize + (w - 1) * p.pixel_stride as usize + 1
    };
    // SAFETY: the caller's contract: each plane holds its samples up to the
    // last of its last row.
    let bytes = |p: &MappedPlane, len: usize| unsafe {
        std::slice::from_raw_parts(p.data.cast_const().cast::<u8>(), len)
    };
    // The cameras' YUV is JFIF's: BT.601 in full range.
    let (matrix, full_range) = (YuvMatrix::Bt601, true);
    let interleaved = cb.pixel_stride == 2
        && cr.pixel_stride == 2
        && cb.row_stride == cr.row_stride
        && cr.data as usize == cb.data as usize + 1;
    if turns.is_multiple_of(4) && interleaved && y.pixel_stride == 1 {
        let (luma_stride, chroma_stride) = (y.row_stride as usize, cb.row_stride as usize);
        let luma = bytes(&y, extent(&y, buffer_width, buffer_height));
        // From the first Cb to the last Cr.
        let chroma = bytes(&cb, extent(&cb, half_width, half_height) + 1);
        let y_plane = tap::rows(luma, top * luma_stride + left, luma_stride, height, width)?;
        let uv = tap::rows(
            chroma,
            top / 2 * chroma_stride + left / 2 * 2,
            chroma_stride,
            height.div_ceil(2),
            width.div_ceil(2) * 2,
        )?;
        return Some((
            width as u32,
            height as u32,
            TapPixels::Nv12 {
                y: y_plane,
                y_stride: luma_stride,
                uv,
                uv_stride: chroma_stride,
                matrix,
                full_range,
            },
        ));
    }
    let plane = |p: &MappedPlane, w: usize, h: usize, (x, y): (usize, usize)| {
        let all = bytes(p, extent(p, w, h));
        let start = y * p.row_stride as usize + x * p.pixel_stride as usize;
        Some(Plane {
            data: all.get(start..)?,
            row_stride: p.row_stride as usize,
            pixel_stride: p.pixel_stride as usize,
        })
    };
    let chroma_at = (left / 2, top / 2);
    let three = [
        plane(&y, buffer_width, buffer_height, (left, top))?,
        plane(&cb, half_width, half_height, chroma_at)?,
        plane(&cr, half_width, half_height, chroma_at)?,
    ];
    let (luma, chroma) = gathered;
    let (shown_width, shown_height) = gather_nv12(three, (width, height), turns, luma, chroma)?;
    Some((
        shown_width as u32,
        shown_height as u32,
        TapPixels::Nv12 {
            y: luma,
            y_stride: shown_width,
            uv: chroma,
            uv_stride: shown_width.div_ceil(2) * 2,
            matrix,
            full_range,
        },
    ))
}
