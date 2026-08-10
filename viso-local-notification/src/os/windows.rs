//! Windows: a tray icon's balloon, which Windows 10 and later show as a
//! toast, under the app's name. The icon sits on a message-only window
//! made with the first notification on the notifier's thread, and goes
//! with the notifier. One balloon shows at a time: a new notification
//! replaces the one showing, whatever its id. Windows never gates
//! notifications, so the permission stands granted.

use std::cell::{Cell, RefCell};

use viso_common::{Reply, ServiceError};
use windows::Win32::Foundation::HWND;
use windows::Win32::UI::Shell::{
    NIF_ICON, NIF_INFO, NIF_TIP, NIIF_INFO, NIM_ADD, NIM_DELETE, NIM_MODIFY, NOTIFYICONDATAW,
    Shell_NotifyIconW,
};
use windows::Win32::UI::WindowsAndMessaging::{
    CreateWindowExW, DestroyWindow, HWND_MESSAGE, IDI_APPLICATION, LoadIconW, WINDOW_EX_STYLE,
    WINDOW_STYLE,
};
use windows::core::w;

use super::wide::copy;
use crate::{Notification, PermissionState};

pub(crate) struct System {
    app: String,
    window: Cell<Option<HWND>>,
    /// Whether the icon is in the tray.
    added: Cell<bool>,
    /// The id of the balloon showing.
    current: RefCell<Option<String>>,
}

impl System {
    pub(crate) fn new(app: &str) -> Self {
        Self {
            app: app.to_owned(),
            window: Cell::new(None),
            added: Cell::new(false),
            current: RefCell::new(None),
        }
    }

    pub(crate) fn notify(&self, notification: Notification) -> Reply<()> {
        let window = match self.window() {
            Ok(window) => window,
            Err(e) => return Reply::err(ServiceError::Failed(e.message())),
        };
        let mut data = icon_data(window);
        data.uFlags = NIF_ICON | NIF_TIP | NIF_INFO;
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
        *self.current.borrow_mut() = Some(notification.id);
        Reply::ready(Ok(()))
    }

    pub(crate) fn withdraw(&self, id: &str) {
        if self.current.borrow().as_deref() == Some(id) {
            self.current.borrow_mut().take();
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
        // SAFETY: "STATIC" is a system class; a message-only window is never
        // shown and only receives the tray's messages.
        let window = unsafe {
            CreateWindowExW(
                WINDOW_EX_STYLE(0),
                w!("STATIC"),
                w!("viso-local-notification"),
                WINDOW_STYLE(0),
                0,
                0,
                0,
                0,
                Some(HWND_MESSAGE),
                None,
                None,
                None,
            )
        }?;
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
            // SAFETY: the message-only window this notifier made, on this
            // thread, as the notifier never leaves it.
            let _ = unsafe { DestroyWindow(window) };
        }
    }
}
