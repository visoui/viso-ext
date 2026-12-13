//! The platform's share sheet: buttons hand it text, a URL, a file the app
//! writes, all three at once, or a file the user picks, and the line under
//! them says what came of it.

use std::cell::RefCell;
use std::path::PathBuf;
use std::rc::Rc;

use viso::prelude::*;
use viso::ui::{FontSize, Length, StateWriter, TextStyle};
use viso_file_picker::{FileDialog, PickedFile, ServiceError};
use viso_share::ShareSheet;

const TITLE: &str = "viso-share example";

/// What the line under the buttons says, and the cell that redraws it.
struct Status {
    text: String,
    rev: i32,
    cell: State<i32>,
}

type Shared = Rc<RefCell<Status>>;

impl Status {
    fn say(&mut self, w: &mut dyn StateWriter, text: impl Into<String>) {
        self.text = text.into();
        self.rev += 1;
        self.cell.set(w, self.rev);
    }

    fn shared(&mut self, w: &mut dyn StateWriter, result: viso_share::Result<()>) {
        match result {
            Ok(()) => self.say(w, "Share sheet presented."),
            Err(error) => self.say(w, format!("Share failed: {error}")),
        }
    }
}

struct Share;

impl Application for Share {
    fn new(_cx: &mut AppCx) -> Self {
        Share
    }

    fn window_config(&self) -> WindowConfig {
        WindowConfig {
            title: "Share".to_owned(),
            size: (520.0, 430.0),
            ..Default::default()
        }
    }

    fn build(&mut self, cx: &mut BuildCx<'_>) {
        let status: Shared = Rc::new(RefCell::new(Status {
            text: "Ready".to_owned(),
            rev: 0,
            cell: cx.state_of(0),
        }));
        let mut line = None;
        cx.flex(
            FlexStyle {
                axis: Axis::Column,
                gap: 12.0,
                padding: Inset::all(18.0),
                size: Sizing::fill(),
                ..Default::default()
            },
            |cx| {
                words(cx, 24.0, TITLE);
                let s = Rc::clone(&status);
                action(cx, "Share text", move |ev| {
                    let sheet = ShareSheet::new()
                        .set_title(TITLE)
                        .set_subject("Text payload")
                        .add_text("Shared from a Viso app");
                    s.borrow_mut().shared(ev, sheet.share());
                });
                let s = Rc::clone(&status);
                action(cx, "Share URL", move |ev| {
                    let sheet = ShareSheet::new()
                        .set_title(TITLE)
                        .set_subject("URL payload")
                        .add_url("https://viso.im/");
                    s.borrow_mut().shared(ev, sheet.share());
                });
                let s = Rc::clone(&status);
                action(cx, "Share a file", move |ev| match own_file() {
                    Ok(path) => {
                        let sheet = ShareSheet::new()
                            .set_title(TITLE)
                            .set_subject("File payload")
                            .add_file_with_mime_type(path, "text/plain");
                        s.borrow_mut().shared(ev, sheet.share());
                    }
                    Err(error) => s
                        .borrow_mut()
                        .say(ev, format!("Could not write the file: {error}")),
                });
                let s = Rc::clone(&status);
                action(cx, "Share all three", move |ev| match own_file() {
                    Ok(path) => {
                        let sheet = ShareSheet::new()
                            .set_title(TITLE)
                            .set_subject("Mixed payload")
                            .add_text("Shared from a Viso app")
                            .add_url("https://viso.im/")
                            .add_file_with_mime_type(path, "text/plain");
                        s.borrow_mut().shared(ev, sheet.share());
                    }
                    Err(error) => s
                        .borrow_mut()
                        .say(ev, format!("Could not write the file: {error}")),
                });
                let s = Rc::clone(&status);
                action(cx, "Pick a file and share it", move |ev| {
                    s.borrow_mut().say(ev, "Opening the file picker…");
                    let picked = FileDialog::new()
                        .set_title("Pick a file to share")
                        .pick_file();
                    let s = Rc::clone(&s);
                    ev.spawn_then(picked, move |cx, picked| {
                        let mut s = s.borrow_mut();
                        match picked {
                            Ok(file) => match share_picked(&file) {
                                Some(result) => s.shared(cx, result),
                                None => s.say(cx, "The picked file has no path or URI to share."),
                            },
                            Err(ServiceError::Cancelled) => s.say(cx, "Picking was cancelled."),
                            Err(error) => s.say(cx, format!("The file picker failed: {error}")),
                        }
                    });
                });
                line = Some(words(cx, 14.0, "Ready"));
            },
        );
        let line = line.expect("built");
        let cell = status.borrow().cell;
        cx.structure(move |s| {
            s.store.add_structure_hook(line, [cell.id()], move |s, _| {
                s.store.set_text(line, text_of(14.0, &status.borrow().text));
            });
        });
    }
}

/// A button filling the column's width.
fn action(cx: &mut BuildCx<'_>, label: &str, on_click: impl FnMut(&mut EventCx<'_>) + 'static) {
    button(label)
        .size(Sizing {
            width: Length::Fill { weight: 1.0 },
            height: Length::Fixed(40.0),
        })
        .on_click(on_click)
        .build(cx);
}

/// A run of text across the column.
fn words(cx: &mut BuildCx<'_>, size: f32, text: &str) -> NodeId {
    let leaf = cx.leaf(LeafStyle {
        size: Sizing {
            width: Length::Fill { weight: 1.0 },
            height: Length::Fit,
        },
        style: BoxStyle::NONE,
    });
    cx.text_request(leaf, text_of(size, text));
    cx.semantics(leaf, Semantics::role(Role::Label).with_label(text));
    leaf.id()
}

fn text_of(size: f32, text: &str) -> TextRequest {
    TextRequest {
        text: text.to_owned(),
        font_size: FontSize::Fixed(size),
        color: Rgba::new(0.06, 0.07, 0.09, 1.0),
        soft_wrap: true,
        locale: None,
        style: TextStyle::default(),
        spans: Vec::new(),
    }
}

/// Shares what the picker handed back: its path on the desktop, its
/// `content://` URI on Android. iOS and the web hand back the bytes alone.
fn share_picked(file: &PickedFile) -> Option<viso_share::Result<()>> {
    let sheet = ShareSheet::new()
        .set_title(TITLE)
        .set_subject(format!("Picked file: {}", file.name));
    let location = file.location.as_ref()?;
    let sheet = match (location.path(), location.uri()) {
        (Some(path), _) => sheet.add_file(path),
        (None, Some(uri)) => sheet.add_file_uri(uri),
        (None, None) => return None,
    };
    Some(sheet.share())
}

/// Writes the file the app shares of its own.
fn own_file() -> std::io::Result<PathBuf> {
    let path = std::env::temp_dir().join("viso-share-example.txt");
    std::fs::write(&path, "Written by the viso-share example.\n")?;
    Ok(path)
}

fn main() {
    viso::run::<Share>();
}
