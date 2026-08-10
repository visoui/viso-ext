//! Windows: the common print dialog (`PrintDlgEx`) for the printer and its
//! settings, then the document as vector content: `Windows.Data.Pdf` renders
//! each chosen page into a Direct2D command list, and `ID2D1PrintControl`
//! sends the pages to the printer's print job, with the dialog's settings
//! converted to the job's print ticket. All of it runs on an STA thread of
//! its own, since the dialog runs a modal loop; the dialog is owned by the
//! caller's active window.

use std::mem::size_of;

use viso_common::Completer;
use windows::Data::Pdf::PdfDocument;
use windows::Storage::Streams::{DataWriter, InMemoryRandomAccessStream};
use windows::Win32::Foundation::{E_FAIL, GlobalFree, HGLOBAL, HMODULE, HWND};
use windows::Win32::Graphics::Direct2D::Common::D2D_SIZE_F;
use windows::Win32::Graphics::Direct2D::{
    D2D1_COLOR_SPACE_SRGB, D2D1_DEVICE_CONTEXT_OPTIONS_NONE, D2D1_FACTORY_TYPE_SINGLE_THREADED,
    D2D1_PRINT_CONTROL_PROPERTIES, D2D1_PRINT_FONT_SUBSET_MODE_DEFAULT, D2D1CreateFactory,
    ID2D1Device, ID2D1DeviceContext, ID2D1Factory1, ID2D1PrintControl,
};
use windows::Win32::Graphics::Direct3D::{
    D3D_DRIVER_TYPE, D3D_DRIVER_TYPE_HARDWARE, D3D_DRIVER_TYPE_WARP,
};
use windows::Win32::Graphics::Direct3D11::{
    D3D11_CREATE_DEVICE_BGRA_SUPPORT, D3D11_SDK_VERSION, D3D11CreateDevice, ID3D11Device,
};
use windows::Win32::Graphics::Dxgi::IDXGIDevice;
use windows::Win32::Graphics::Gdi::{DEVMODEA, DEVMODEW};
use windows::Win32::Graphics::Imaging::{CLSID_WICImagingFactory, IWICImagingFactory};
use windows::Win32::Graphics::Printing::PrintTicket::{
    PTCloseProvider, PTConvertDevModeToPrintTicket, PTOpenProvider, kPTJobScope,
};
use windows::Win32::Storage::Xps::Printing::{
    IPrintDocumentPackageTargetFactory, PrintDocumentPackageTargetFactory,
};
use windows::Win32::System::Com::StructuredStorage::CreateStreamOnHGlobal;
use windows::Win32::System::Com::{
    CLSCTX_INPROC_SERVER, COINIT_APARTMENTTHREADED, COINIT_DISABLE_OLE1DDE, CoCreateInstance,
    CoInitializeEx, CoUninitialize, IStream, STREAM_SEEK_SET,
};
use windows::Win32::System::Memory::{GlobalLock, GlobalUnlock};
use windows::Win32::System::WinRT::Pdf::{IPdfRendererNative, PdfCreateRenderer};
use windows::Win32::UI::Controls::Dialogs::{
    DEVNAMES, PD_ALLPAGES, PD_NOCURRENTPAGE, PD_NOSELECTION, PD_PAGENUMS, PD_RESULT_PRINT,
    PD_USEDEVMODECOPIESANDCOLLATE, PRINTDLGEXW, PRINTPAGERANGE, PrintDlgExW, START_PAGE_GENERAL,
};
use windows::Win32::UI::Input::KeyboardAndMouse::GetActiveWindow;
use windows::Win32::UI::WindowsAndMessaging::{GetDesktopWindow, GetForegroundWindow};
use windows::core::{HSTRING, IUnknown, Interface, PCWSTR};

use crate::{PrintJob, ServiceError, ServiceResult};

/// The most page ranges the dialog takes.
const MAX_RANGES: usize = 32;

/// The resolution Direct2D rasterizes what it cannot print as vectors at,
/// such as transparency some printers lack.
const RASTER_DPI: f32 = 300.0;

pub(crate) fn is_supported() -> bool {
    true
}

pub(crate) fn print(job: PrintJob, done: Completer<()>) {
    // A window handle is a plain value across threads, though not `Send`.
    let owner = owner().0 as usize;
    let spawned = std::thread::Builder::new()
        .name("viso-print".into())
        .spawn(move || {
            // SAFETY: initializes COM for this new thread; balanced below.
            let init =
                unsafe { CoInitializeEx(None, COINIT_APARTMENTTHREADED | COINIT_DISABLE_OLE1DDE) };
            if let Err(e) = init.ok() {
                return done.complete(Err(failure(e)));
            }
            let result = run(HWND(owner as *mut _), &job);
            // SAFETY: balances the CoInitializeEx above; `run` released
            // every COM object it made.
            unsafe { CoUninitialize() };
            done.complete(result);
        });
    // On failure the closure, and the answer in it, is dropped: cancelled.
    drop(spawned);
}

/// The window the dialog belongs to: the calling thread's active window,
/// else the foreground one.
fn owner() -> HWND {
    // SAFETY: both calls only read the window manager's state.
    let active = unsafe { GetActiveWindow() };
    if active.is_invalid() {
        // SAFETY: as above.
        unsafe { GetForegroundWindow() }
    } else {
        active
    }
}

fn failure(error: windows::core::Error) -> ServiceError {
    ServiceError::Failed(error.message())
}

fn run(owner: HWND, job: &PrintJob) -> ServiceResult<()> {
    let document = load_document(job.pdf()).map_err(failure)?;
    let pages = document.PageCount().map_err(failure)?;
    if pages == 0 {
        return Err(ServiceError::Failed("the document has no pages".into()));
    }
    let settings = show_dialog(owner, pages)
        .map_err(failure)?
        .ok_or(ServiceError::Cancelled)?;
    submit(&document, &settings, job.name()).map_err(failure)
}

/// The document, read by `Windows.Data.Pdf` from an in-memory stream.
fn load_document(pdf: &[u8]) -> windows::core::Result<PdfDocument> {
    let stream = InMemoryRandomAccessStream::new()?;
    let writer = DataWriter::CreateDataWriter(&stream)?;
    writer.WriteBytes(pdf)?;
    writer.StoreAsync()?.join()?;
    writer.FlushAsync()?.join()?;
    writer.DetachStream()?;
    stream.Seek(0)?;
    PdfDocument::LoadFromStreamAsync(&stream)?.join()
}

/// What the user chose in the print dialog.
struct Settings {
    /// The printer's name, nul-terminated.
    printer: Vec<u16>,
    /// The job's print ticket, from the dialog's device mode.
    ticket: IStream,
    /// The pages to print: zero-based, in order.
    pages: Vec<u32>,
}

/// The dialog's device mode and names, freed when dropped.
struct DialogMemory(HGLOBAL, HGLOBAL);

impl Drop for DialogMemory {
    fn drop(&mut self) {
        for handle in [self.0, self.1] {
            if !handle.is_invalid() {
                // SAFETY: the dialog allocated the handle and nothing else
                // holds it once this is dropped.
                let _ = unsafe { GlobalFree(Some(handle)) };
            }
        }
    }
}

/// Shows the print dialog for a document of `pages` pages; none when the
/// user cancelled.
fn show_dialog(owner: HWND, pages: u32) -> windows::core::Result<Option<Settings>> {
    let mut ranges = [PRINTPAGERANGE {
        nFromPage: 1,
        nToPage: pages,
    }; MAX_RANGES];
    let owner = if owner.is_invalid() {
        // SAFETY: only reads the desktop window's handle.
        unsafe { GetDesktopWindow() }
    } else {
        owner
    };
    let mut dialog = PRINTDLGEXW {
        lStructSize: size_of::<PRINTDLGEXW>() as u32,
        hwndOwner: owner,
        Flags: PD_ALLPAGES | PD_USEDEVMODECOPIESANDCOLLATE | PD_NOSELECTION | PD_NOCURRENTPAGE,
        nPageRanges: 1,
        nMaxPageRanges: MAX_RANGES as u32,
        lpPageRanges: ranges.as_mut_ptr(),
        nMinPage: 1,
        nMaxPage: pages,
        nCopies: 1,
        nStartPage: START_PAGE_GENERAL,
        ..Default::default()
    };
    // SAFETY: a fully initialized dialog structure whose page ranges point
    // at `ranges`, which outlives the call.
    unsafe { PrintDlgExW(&mut dialog) }?;
    let memory = DialogMemory(dialog.hDevMode, dialog.hDevNames);
    if dialog.dwResultAction != PD_RESULT_PRINT {
        return Ok(None);
    }
    if memory.0.is_invalid() || memory.1.is_invalid() {
        return Err(E_FAIL.into());
    }
    let printer = printer_name(memory.1)?;
    let ticket = print_ticket(&printer, memory.0)?;
    let pages = if dialog.Flags.contains(PD_PAGENUMS) {
        let count = (dialog.nPageRanges as usize).min(MAX_RANGES);
        chosen_pages(&ranges[..count], pages)
    } else {
        (0..pages).collect()
    };
    Ok(Some(Settings {
        printer,
        ticket,
        pages,
    }))
}

/// The zero-based pages the one-based, inclusive `ranges` name, in order,
/// within a document of `count` pages.
fn chosen_pages(ranges: &[PRINTPAGERANGE], count: u32) -> Vec<u32> {
    ranges
        .iter()
        .flat_map(|range| {
            let from = range.nFromPage.min(range.nToPage).max(1);
            let to = range.nFromPage.max(range.nToPage).min(count);
            (from..=to).map(|page| page - 1)
        })
        .collect()
}

/// The printer the dialog's `DEVNAMES` names, nul-terminated.
fn printer_name(names: HGLOBAL) -> windows::core::Result<Vec<u16>> {
    // SAFETY: `names` is the dialog's live DEVNAMES block, unlocked below.
    let base = unsafe { GlobalLock(names) } as *const u16;
    if base.is_null() {
        return Err(windows::core::Error::from_thread());
    }
    // SAFETY: the block starts with a DEVNAMES whose device offset counts
    // characters from its start to a nul-terminated name inside it.
    let name = unsafe {
        let offset = (*(base as *const DEVNAMES)).wDeviceOffset as usize;
        let start = base.add(offset);
        let mut len = 0;
        while *start.add(len) != 0 {
            len += 1;
        }
        std::slice::from_raw_parts(start, len + 1).to_vec()
    };
    // SAFETY: balances the lock above.
    let _ = unsafe { GlobalUnlock(names) };
    Ok(name)
}

/// The job-scope print ticket for the dialog's device mode on `printer`,
/// in a memory stream read from its start.
fn print_ticket(printer: &[u16], devmode: HGLOBAL) -> windows::core::Result<IStream> {
    // SAFETY: a growable memory stream, freed with its last reference.
    let stream = unsafe { CreateStreamOnHGlobal(HGLOBAL::default(), true) }?;
    // SAFETY: `printer` is nul-terminated.
    let provider = unsafe { PTOpenProvider(PCWSTR(printer.as_ptr()), 1) }?;
    // SAFETY: `devmode` is the dialog's live DEVMODEW block, unlocked
    // below.
    let mode = unsafe { GlobalLock(devmode) } as *const DEVMODEW;
    let converted = if mode.is_null() {
        Err(windows::core::Error::from_thread())
    } else {
        // SAFETY: a device mode spans its public and driver parts. The
        // function takes the wide device mode, whatever its declared type.
        let converted = unsafe {
            let size = u32::from((*mode).dmSize) + u32::from((*mode).dmDriverExtra);
            PTConvertDevModeToPrintTicket(
                provider,
                size,
                mode as *const DEVMODEA,
                kPTJobScope,
                &stream,
            )
        };
        // SAFETY: balances the lock above.
        let _ = unsafe { GlobalUnlock(devmode) };
        converted
    };
    // SAFETY: the provider opened above, used no more.
    let _ = unsafe { PTCloseProvider(provider) };
    converted?;
    // SAFETY: a live stream.
    unsafe { stream.Seek(0, STREAM_SEEK_SET, None) }?;
    Ok(stream)
}

/// Prints the chosen pages of `document` as a job named `name`.
fn submit(document: &PdfDocument, settings: &Settings, name: &str) -> windows::core::Result<()> {
    let d3d = d3d_device()?;
    let dxgi: IDXGIDevice = d3d.cast()?;
    // SAFETY: plain factory creation with default options.
    let factory: ID2D1Factory1 =
        unsafe { D2D1CreateFactory(D2D1_FACTORY_TYPE_SINGLE_THREADED, None) }?;
    // SAFETY: a live DXGI device.
    let device: ID2D1Device = unsafe { factory.CreateDevice(&dxgi) }?;
    // SAFETY: a live Direct2D device.
    let context = unsafe { device.CreateDeviceContext(D2D1_DEVICE_CONTEXT_OPTIONS_NONE) }?;
    // SAFETY: plain in-process COM object creation on this STA thread.
    let wic: IWICImagingFactory =
        unsafe { CoCreateInstance(&CLSID_WICImagingFactory, None, CLSCTX_INPROC_SERVER) }?;
    // SAFETY: as above.
    let targets: IPrintDocumentPackageTargetFactory = unsafe {
        CoCreateInstance(
            &PrintDocumentPackageTargetFactory,
            None,
            CLSCTX_INPROC_SERVER,
        )
    }?;
    let job_name = HSTRING::from(name);
    // SAFETY: nul-terminated names; no output stream, so the job goes to
    // the printer; the ticket stream is live.
    let target = unsafe {
        targets.CreateDocumentPackageTargetForPrintJob(
            PCWSTR(settings.printer.as_ptr()),
            &job_name,
            None::<&IStream>,
            &settings.ticket,
        )
    }?;
    let properties = D2D1_PRINT_CONTROL_PROPERTIES {
        fontSubset: D2D1_PRINT_FONT_SUBSET_MODE_DEFAULT,
        rasterDPI: RASTER_DPI,
        colorSpace: D2D1_COLOR_SPACE_SRGB,
    };
    // SAFETY: live factory and target; the properties outlive the call.
    let control = unsafe { device.CreatePrintControl(&wic, &target, Some(&properties)) }?;
    // SAFETY: a live DXGI device.
    let renderer = unsafe { PdfCreateRenderer(&dxgi) }?;
    for &index in &settings.pages {
        add_page(document, index, &renderer, &context, &control)?;
    }
    // SAFETY: a live print control; closing submits the job.
    unsafe { control.Close() }
}

/// Draws page `index` into a command list and adds it to the job, at the
/// page's own size.
fn add_page(
    document: &PdfDocument,
    index: u32,
    renderer: &IPdfRendererNative,
    context: &ID2D1DeviceContext,
    control: &ID2D1PrintControl,
) -> windows::core::Result<()> {
    let page = document.GetPage(index)?;
    let size = page.Size()?;
    let page_object: IUnknown = page.cast()?;
    // SAFETY: a live device context; the command list it records into is
    // its target only while this page draws.
    unsafe {
        let list = context.CreateCommandList()?;
        context.SetTarget(&list);
        context.BeginDraw();
        let rendered = renderer.RenderPageToDeviceContext(&page_object, context, None);
        let ended = context.EndDraw(None, None);
        context.SetTarget(None);
        rendered?;
        ended?;
        list.Close()?;
        control.AddPage(
            &list,
            D2D_SIZE_F {
                width: size.Width,
                height: size.Height,
            },
            None::<&IStream>,
            None,
            None,
        )
    }
}

/// A Direct3D device Direct2D can draw with: the GPU's, else WARP's.
fn d3d_device() -> windows::core::Result<ID3D11Device> {
    let create = |driver: D3D_DRIVER_TYPE| {
        let mut device = None;
        // SAFETY: `device` outlives the call, which fills it on success.
        unsafe {
            D3D11CreateDevice(
                None,
                driver,
                HMODULE::default(),
                D3D11_CREATE_DEVICE_BGRA_SUPPORT,
                None,
                D3D11_SDK_VERSION,
                Some(&mut device),
                None,
                None,
            )
        }
        .and_then(|()| device.ok_or_else(|| E_FAIL.into()))
    };
    create(D3D_DRIVER_TYPE_HARDWARE).or_else(|_| create(D3D_DRIVER_TYPE_WARP))
}
