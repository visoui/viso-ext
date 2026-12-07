//! Windows: a tray icon's balloon, which Windows 10 and later show as a
//! toast, under the app's name. The icon sits on a message-only window of
//! the crate's class, made with the first notification on the notifier's
//! thread, and goes with the notifier. One balloon shows at a time: a new
//! notification replaces the one showing, whatever its id. Windows never
//! gates notifications, so the permission stands granted.
//!
//! A balloon has no buttons: its actions are not shown. The tray tells the
//! window when the user clicks the balloon (the notification opened) or it
//! times out or is closed (dismissed), through the thread's message loop,
//! which the notifier's thread runs, as a UI thread does.

use std::cell::{Cell, RefCell};
use std::panic::{AssertUnwindSafe, catch_unwind};
use std::rc::Rc;
use std::sync::Once;

use viso_common::{Reply, ServiceError};
use windows::Win32::Foundation::{HINSTANCE, HWND, LPARAM, LRESULT, WPARAM};
use windows::Win32::System::LibraryLoader::GetModuleHandleW;
use windows::Win32::UI::Shell::{
    NIF_ICON, NIF_INFO, NIF_MESSAGE, NIF_TIP, NIIF_INFO, NIM_ADD, NIM_DELETE, NIM_MODIFY,
    NIN_BALLOONTIMEOUT, NIN_BALLOONUSERCLICK, NOTIFYICONDATAW, Shell_NotifyIconW,
};
use windows::Win32::UI::WindowsAndMessaging::{
    CreateWindowExW, DefWindowProcW, DestroyWindow, HWND_MESSAGE, IDI_APPLICATION, LoadIconW,
    RegisterClassExW, WINDOW_EX_STYLE, WINDOW_STYLE, WM_APP, WNDCLASSEXW,
};
use windows::core::{PCWSTR, w};

use super::wide::copy;
use crate::feed::SYSTEM;
use crate::{Notification, PermissionState, Response};

/// The class of the notifiers' windows.
const CLASS: PCWSTR = w!("VisoLocalNotification");

/// The message the tray tells the window what happened to its icon with.
const CALLBACK: u32 = WM_APP + 1;

/// The balloon showing, and what was told of it.
#[derive(Default)]
struct Balloon {
    id: Option<String>,
    opened: bool,
    dismissed: bool,
}

thread_local! {
    /// The balloons of this thread's notifiers, by their windows.
    static BALLOONS: RefCell<Vec<(HWND, Rc<RefCell<Balloon>>)>> = const { RefCell::new(Vec::new()) };
}

pub(crate) struct System {
    app: String,
    window: Cell<Option<HWND>>,
    /// Whether the icon is in the tray.
    added: Cell<bool>,
    /// The balloon showing, shared with the window's procedure.
    balloon: Rc<RefCell<Balloon>>,
}

impl System {
    pub(crate) fn new(app: &str) -> Self {
        Self {
            app: app.to_owned(),
            window: Cell::new(None),
            added: Cell::new(false),
            balloon: Rc::default(),
        }
    }

    pub(crate) fn notify(&self, notification: Notification) -> Reply<()> {
        let window = match self.window() {
            Ok(window) => window,
            Err(e) => return Reply::err(ServiceError::Failed(e.message())),
        };
        let mut data = icon_data(window);
        data.uFlags = NIF_ICON | NIF_TIP | NIF_INFO | NIF_MESSAGE;
        data.uCallbackMessage = CALLBACK;
        // SAFETY: a stock system icon, shared and never destroyed.
        data.hIcon = unsafe { LoadIconW(None, IDI_APPLICATION) }.unwrap_or_default();
        copy(&mut data.szTip, &self.app);
        copy(&mut data.szInfoTitle, &notification.title);
        copy(&mut data.szInfo, &notification.body);
        data.dwInfoFlags = NIIF_INFO;
        let message = if self.added.get() {
            NIM_MODIFY
        } else {
            NIM_ADD
        };
        // SAFETY: the data is fully initialized and sized by `cbSize`.
        if !unsafe { Shell_NotifyIconW(message, &data) }.as_bool() {
            return Reply::err(ServiceError::Failed(
                "the tray refused the notification".into(),
            ));
        }
        self.added.set(true);
        *self.balloon.borrow_mut() = Balloon {
            id: Some(notification.id),
            ..Balloon::default()
        };
        Reply::ready(Ok(()))
    }

    pub(crate) fn withdraw(&self, id: &str) {
        let showing = self.balloon.borrow().id.as_deref() == Some(id);
        if showing {
            *self.balloon.borrow_mut() = Balloon::default();
            self.remove();
        }
    }

    pub(crate) fn permission(&self) -> Reply<PermissionState> {
        super::ungated()
    }

    pub(crate) fn request_permission(&self) -> Reply<PermissionState> {
        super::ungated()
    }

    fn window(&self) -> windows::core::Result<HWND> {
        if let Some(window) = self.window.get() {
            return Ok(window);
        }
        // SAFETY: the module of the running program.
        let instance: HINSTANCE = unsafe { GetModuleHandleW(None) }?.into();
        register(instance);
        // SAFETY: the class is registered with this instance; a
        // message-only window is never shown and only receives the tray's
        // messages, which its procedure reads.
        let window = unsafe {
            CreateWindowExW(
                WINDOW_EX_STYLE(0),
                CLASS,
                w!("viso-local-notification"),
                WINDOW_STYLE(0),
                0,
                0,
                0,
                0,
                Some(HWND_MESSAGE),
                None,
                Some(instance),
                None,
            )
        }?;
        BALLOONS.with(|b| b.borrow_mut().push((window, self.balloon.clone())));
        self.window.set(Some(window));
        Ok(window)
    }

    /// Take the icon, and with it the balloon, out of the tray.
    fn remove(&self) {
        let Some(window) = self.window.get() else {
            return;
        };
        if self.added.replace(false) {
            // SAFETY: the data names the icon this notifier added.
            let _ = unsafe { Shell_NotifyIconW(NIM_DELETE, &icon_data(window)) };
        }
    }
}

/// Register the windows' class, once for the process.
fn register(instance: HINSTANCE) {
    static ONCE: Once = Once::new();
    ONCE.call_once(|| {
        let class = WNDCLASSEXW {
            cbSize: size_of::<WNDCLASSEXW>() as u32,
            lpfnWndProc: Some(procedure),
            hInstance: instance,
            lpszClassName: CLASS,
            ..Default::default()
        };
        // SAFETY: the class names a procedure of the right signature and
        // a static name. A failure leaves the window to fail to be made.
        unsafe { RegisterClassExW(&class) };
    });
}

/// The windows' procedure: tells what the tray says of the balloon.
unsafe extern "system" fn procedure(
    window: HWND,
    message: u32,
    wparam: WPARAM,
    lparam: LPARAM,
) -> LRESULT {
    if message != CALLBACK {
        // SAFETY: the arguments the system passed.
        return unsafe { DefWindowProcW(window, message, wparam, lparam) };
    }
    // Without a version set, the tray's event is the whole of `lparam`.
    let event = lparam.0 as u32;
    // Nothing may unwind into the system.
    let _ = catch_unwind(AssertUnwindSafe(|| {
        if let Some(response) = respond(window, event) {
            SYSTEM.deliver(response);
        }
    }));
    LRESULT(0)
}

/// The response the tray's `event` on `window`'s balloon stands for, told
/// once: an opened balloon is not also dismissed.
fn respond(window: HWND, event: u32) -> Option<Response> {
    let shared = BALLOONS.with(|b| {
        b.borrow()
            .iter()
            .find(|(w, _)| *w == window)
            .map(|(_, balloon)| balloon.clone())
    })?;
    let mut balloon = shared.borrow_mut();
    let id = balloon.id.clone()?;
    match event {
        NIN_BALLOONUSERCLICK if !balloon.opened => {
            balloon.opened = true;
            Some(Response::Opened { id })
        }
        NIN_BALLOONTIMEOUT if !balloon.opened && !balloon.dismissed => {
            balloon.dismissed = true;
            Some(Response::Dismissed { id })
        }
        _ => None,
    }
}

/// The data naming the notifier's one icon.
fn icon_data(window: HWND) -> NOTIFYICONDATAW {
    NOTIFYICONDATAW {
        cbSize: size_of::<NOTIFYICONDATAW>() as u32,
        hWnd: window,
        uID: 1,
        ..Default::default()
    }
}

impl Drop for System {
    fn drop(&mut self) {
        self.remove();
        if let Some(window) = self.window.take() {
            BALLOONS.with(|b| b.borrow_mut().retain(|(w, _)| *w != window));
            // SAFETY: the message-only window this notifier made, on this
            // thread, as the notifier never leaves it.
            let _ = unsafe { DestroyWindow(window) };
        }
    }
}
