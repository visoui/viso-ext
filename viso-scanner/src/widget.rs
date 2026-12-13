//! `CodeScanner`: the camera, a viewfinder over it, an outline round each
//! code it reads, and a `scanned` event for each code that comes into
//! view.
//!
//! Its box holds the camera's picture, covering it, and a drawing over
//! that. A task its node owns runs a [`Scanner`] and hands each scan to the
//! frame, which raises a revision cell; the structure hook on that cell
//! places the codes in the box, reports the new ones and draws the
//! outlines. A code is new when it was out of view for a second.

use std::cell::{Cell, RefCell};
use std::collections::HashMap;
use std::rc::{Rc, Weak};
use std::time::Duration;

use viso::native::{
    NativeValue, RustWidget, StateCells, Value, WidgetEvent, WidgetEvents, WidgetProperty,
};
use viso::render::{
    Border, LineCap, LineJoin, Path, PathCmd, Point as At, Primitive, Quad, Rect, Rgba, Stroke,
};
use viso::ui::{
    BuildCx, Camera, CameraFacing as Facing, Drawing, NodeId, Sizing, StackStyle, StateId,
    StateValue, StructureCx, TaskId, Vec2,
};

use viso::widgets::CameraView;

use crate::code::{Code, Format};
use crate::dsl;
use crate::picture::Picture;
use crate::scanner::{Feed, Options, Scan, Scanner};
use viso_camera::CameraFacing;

/// Its own properties, by place.
pub(crate) static PROPERTIES: [WidgetProperty; 5] = [
    WidgetProperty::new("formats", "List<String>"),
    WidgetProperty::new("facing", "Option<CameraFacing>"),
    WidgetProperty::new("playing", "Bool"),
    WidgetProperty::new("viewfinder", "Bool"),
    WidgetProperty::new("mirror", "Option<Bool>"),
];
const FORMATS: usize = 0;
const FACING: usize = 1;
const PLAYING: usize = 2;
const VIEWFINDER: usize = 3;
const MIRROR: usize = 4;

/// Its own events, by place.
pub(crate) static EVENTS: [WidgetEvent; 1] = [WidgetEvent::new("scanned", "viso::scanner::Code")];
const SCANNED: usize = 0;

/// How long a code is out of view before it is new again.
const AWAY: Duration = Duration::from_secs(1);

/// The viewfinder's side, of the box's shorter one.
const FINDER: f32 = 0.7;

/// Outside the viewfinder.
const DIM: Rgba = Rgba {
    r: 0.0,
    g: 0.0,
    b: 0.0,
    a: 0.45,
};
const BRACKETS: Rgba = Rgba {
    r: 1.0,
    g: 1.0,
    b: 1.0,
    a: 0.95,
};
const OUTLINE: Rgba = Rgba {
    r: 0.2,
    g: 0.86,
    b: 0.48,
    a: 1.0,
};
const INSIDE: Rgba = Rgba {
    r: 0.2,
    g: 0.86,
    b: 0.48,
    a: 0.22,
};

/// A code scanner, once built.
pub struct CodeScanner {
    /// The box its view laid out.
    node: Option<NodeId>,
    /// The stack the camera is built in, below the drawing.
    holder: Option<NodeId>,
    /// The camera's picture.
    picture: Option<NodeId>,
    facing: Facing,
    playing: bool,
    mirror: Option<bool>,
    /// The scanner's task.
    task: Option<TaskId>,
    shown: Rc<RefCell<Shown>>,
}

impl Default for CodeScanner {
    fn default() -> Self {
        Self {
            node: None,
            holder: None,
            picture: None,
            facing: Facing::Back,
            playing: true,
            mirror: None,
            task: None,
            shown: Rc::default(),
        }
    }
}

/// What the scans show, shared by its task, its hook and itself.
#[derive(Default)]
struct Shown {
    formats: Vec<Format>,
    viewfinder: bool,
    mirror: Option<bool>,
    /// The drawing's node.
    overlay: Option<NodeId>,
    events: Option<WidgetEvents>,
    /// Raised by each scan.
    revision: Option<StateId>,
    count: i32,
    /// The newest scan, not yet shown.
    scan: Option<Scan>,
    /// When each code in view was last seen.
    seen: HashMap<(Format, String), Duration>,
    /// The box and the outlines drawn last.
    drawn: Option<(Rect, bool, Vec<[At; 4]>)>,
}

impl RustWidget for CodeScanner {
    fn build(&mut self, cx: &mut BuildCx<'_>, node: NodeId, events: &WidgetEvents) {
        if !OFFERED_ONLY.get() {
            viso_camera::install();
        }
        self.node = Some(node);
        let revision = cx.state(StateValue::Int(0));
        {
            let mut shown = self.shown.borrow_mut();
            shown.viewfinder = true;
            shown.events = Some(events.clone());
            shown.revision = Some(revision);
        }
        let (mut holder, mut overlay) = (None, None);
        cx.stack(
            StackStyle {
                size: Sizing::fill(),
                ..StackStyle::default()
            },
            |cx| {
                holder = Some(
                    cx.stack(
                        StackStyle {
                            size: Sizing::fill(),
                            ..StackStyle::default()
                        },
                        |cx| {
                            let handle = self.view().build(cx);
                            self.picture = handle.node(cx);
                        },
                    )
                    .id(),
                );
                overlay = Some(
                    cx.drawing(
                        Sizing::fill(),
                        Drawing::new(Vec::new(), Vec2::new(0.0, 0.0)),
                    )
                    .id(),
                );
            },
        );
        self.holder = holder;
        self.shown.borrow_mut().overlay = overlay;
        let shared: Weak<RefCell<Shown>> = Rc::downgrade(&self.shown);
        cx.structure(|s| {
            s.store.add_structure_hook(node, [revision], move |s, _| {
                if let Some(shown) = shared.upgrade() {
                    shown.borrow_mut().show(s);
                }
            });
            self.listen(s);
        });
    }

    fn set(&mut self, cx: &mut StructureCx<'_>, property: usize, value: &Value) {
        let flag = || value.as_int().map(|n| n != 0);
        match property {
            FORMATS => {
                let formats: Vec<Format> = Vec::<String>::from_value(value)
                    .unwrap_or_default()
                    .iter()
                    .filter_map(|name| Format::from_name(name))
                    .collect();
                if formats != self.shown.borrow().formats {
                    self.shown.borrow_mut().formats = formats;
                    self.listen(cx);
                }
            }
            FACING => {
                let facing = match value.as_int() {
                    Some(0) => Facing::Front,
                    Some(2) => Facing::External,
                    _ => Facing::Back,
                };
                if facing != self.facing {
                    self.facing = facing;
                    self.camera(cx);
                }
            }
            PLAYING => {
                self.playing = flag().unwrap_or(true);
                if let Some(picture) = self.picture {
                    let mut playback = cx.store.playback(picture).unwrap_or_default();
                    playback.playing = self.playing;
                    cx.store.set_playback(picture, playback);
                }
            }
            VIEWFINDER => {
                self.shown.borrow_mut().viewfinder = flag().unwrap_or(true);
                self.shown.borrow_mut().drawn = None;
                self.redraw(cx);
            }
            MIRROR => {
                let mirror = flag();
                if mirror != self.mirror {
                    self.mirror = mirror;
                    self.shown.borrow_mut().mirror = mirror;
                    self.camera(cx);
                }
            }
            _ => {}
        }
    }
}

impl CodeScanner {
    /// Builds the camera its properties name in place of the one before.
    fn camera(&mut self, cx: &mut StructureCx<'_>) {
        let Some(holder) = self.holder else { return };
        let kids: Vec<NodeId> = cx.store.arena().children(holder).collect();
        let mut scratch = Vec::new();
        for kid in kids {
            cx.store.free_tree(kid, &mut *cx.effects, &mut scratch);
        }
        let mut b =
            BuildCx::with_parent(cx.store, cx.states, cx.bindings, holder).with_lists(cx.lists);
        let handle = self.view().build(&mut b);
        self.picture = handle.node(&b);
    }

    /// The camera its properties name.
    fn view(&self) -> CameraView {
        let view = viso::widgets::camera_view(Camera::facing(self.facing))
            .size(Sizing::fill())
            .playing(self.playing)
            .label("Code scanner");
        match self.mirror {
            Some(mirror) => view.mirror(mirror),
            None => view,
        }
    }

    /// Runs a scanner for its formats in place of the one before, in a
    /// task its node owns.
    fn listen(&mut self, cx: &mut StructureCx<'_>) {
        let Some(node) = self.node else { return };
        if let Some(task) = self.task.take() {
            cx.store.cancel_task(task);
        }
        let formats = self.shown.borrow().formats.clone();
        let shown = Rc::downgrade(&self.shown);
        self.task = cx.store.spawn_task_with(node, move |acx| {
            Box::pin(async move {
                let options = Options::new()
                    .formats(&formats)
                    .cameras(!OFFERED_ONLY.get());
                let mut scanner = Scanner::start(options);
                FEEDS.with_borrow_mut(|feeds| feeds.push(scanner.feed()));
                loop {
                    let scan = scanner.next().await;
                    let shown = shown.upgrade()?;
                    let mut shown = shown.borrow_mut();
                    shown.scan = Some(scan);
                    shown.count = shown.count.wrapping_add(1);
                    if let Some(revision) = shown.revision {
                        acx.set(revision, StateValue::Int(shown.count));
                    }
                }
            })
        });
    }

    /// Draws again what it shows, as a property changed.
    fn redraw(&self, cx: &mut StructureCx<'_>) {
        self.shown.borrow_mut().show(cx);
    }
}

impl Shown {
    /// Places the newest scan's codes in the box, reports the new ones and
    /// draws them.
    fn show(&mut self, s: &mut StructureCx<'_>) {
        let Some(overlay) = self.overlay else { return };
        let bounds = s.store.bounds(overlay);
        if bounds.w <= 0.0 || bounds.h <= 0.0 {
            return;
        }
        let finder = self.viewfinder.then(|| finder(bounds.w, bounds.h));
        let mut outlines: Vec<[At; 4]> = Vec::new();
        if let Some(scan) = self.scan.take() {
            let mirror = self
                .mirror
                .unwrap_or(scan.facing == Some(CameraFacing::Front));
            let place = Placing::new(&scan, bounds, mirror);
            let mut fresh: Vec<Code> = Vec::new();
            for code in &scan.codes {
                let corners = code.corners.map(|p| place.at(p.x, p.y));
                let (cx, cy) = corners
                    .iter()
                    .fold((0.0, 0.0), |(x, y), p| (x + p.x / 4.0, y + p.y / 4.0));
                if finder.is_some_and(|f| !inside(f, cx, cy)) {
                    continue;
                }
                outlines.push(corners);
                let key = (code.format, code.text.clone());
                let last = self.seen.insert(key, scan.time);
                if last.is_none_or(|last| scan.time.saturating_sub(last) > AWAY) {
                    fresh.push(code.clone());
                }
            }
            self.seen
                .retain(|_, at| scan.time.saturating_sub(*at) <= AWAY);
            if let Some(events) = self.events.clone() {
                for code in fresh {
                    let cells: &mut dyn StateCells = &mut *s.states;
                    events.fire(cells, SCANNED, dsl::Code::from(&code).into_value());
                }
            }
        } else if let Some((_, _, drawn)) = &self.drawn {
            // A property changed: the outlines stay where they were.
            outlines.clone_from(drawn);
        }
        let now = (bounds, self.viewfinder, outlines);
        if self.drawn.as_ref() == Some(&now) {
            return;
        }
        s.store
            .set_drawing(overlay, drawing(bounds, finder, &now.2));
        self.drawn = Some(now);
    }
}

thread_local! {
    /// Whether the scanners read only the pictures offered them.
    static OFFERED_ONLY: Cell<bool> = const { Cell::new(false) };
    /// What offers each scanner of this thread's views pictures.
    static FEEDS: RefCell<Vec<Feed>> = const { RefCell::new(Vec::new()) };
}

/// Has every `CodeScanner` mounted from now on read only the pictures
/// [`offer`] hands it, showing no camera: for a test.
pub(crate) fn offered_only() {
    OFFERED_ONLY.set(true);
}

/// Hands `picture`, captured at `time`, to every `CodeScanner` reading.
pub(crate) fn offer(picture: &Picture<'_>, time: Duration) {
    FEEDS.with_borrow_mut(|feeds| feeds.retain(|feed| feed.offer(picture, time)));
}

/// Maps a scan's picture onto the box it covers, as the camera's picture
/// does, mirrored where the picture shows mirrored.
struct Placing {
    scale: f32,
    x: f32,
    y: f32,
    width: f32,
    mirror: bool,
}

impl Placing {
    fn new(scan: &Scan, bounds: Rect, mirror: bool) -> Self {
        let (w, h) = (scan.width.max(1) as f32, scan.height.max(1) as f32);
        let scale = (bounds.w / w).max(bounds.h / h);
        Self {
            scale,
            x: (bounds.w - w * scale) / 2.0,
            y: (bounds.h - h * scale) / 2.0,
            width: bounds.w,
            mirror,
        }
    }

    /// The place in the box of the picture's texel `(x, y)`.
    fn at(&self, x: f32, y: f32) -> At {
        let shown = x * self.scale + self.x;
        At::new(
            if self.mirror {
                self.width - shown
            } else {
                shown
            },
            y * self.scale + self.y,
        )
    }
}

/// The viewfinder in a box `w` by `h`: a square in its middle.
fn finder(w: f32, h: f32) -> Rect {
    let side = w.min(h) * FINDER;
    Rect {
        x: (w - side) / 2.0,
        y: (h - side) / 2.0,
        w: side,
        h: side,
    }
}

fn inside(r: Rect, x: f32, y: f32) -> bool {
    x >= r.x && x <= r.x + r.w && y >= r.y && y <= r.y + r.h
}

/// The drawing over a box: the viewfinder, dimming round it, and each
/// code's outline.
fn drawing(bounds: Rect, finder: Option<Rect>, outlines: &[[At; 4]]) -> Drawing {
    let (w, h) = (bounds.w, bounds.h);
    let mut out: Vec<Primitive> = Vec::new();
    let quad = |rect: Rect| {
        Primitive::Quad(Quad {
            rect,
            color: DIM,
            radius: 0.0,
            border: Border::NONE,
        })
    };
    if let Some(f) = finder {
        out.push(quad(Rect {
            x: 0.0,
            y: 0.0,
            w,
            h: f.y,
        }));
        out.push(quad(Rect {
            x: 0.0,
            y: f.y + f.h,
            w,
            h: h - f.y - f.h,
        }));
        out.push(quad(Rect {
            x: 0.0,
            y: f.y,
            w: f.x,
            h: f.h,
        }));
        out.push(quad(Rect {
            x: f.x + f.w,
            y: f.y,
            w: w - f.x - f.w,
            h: f.h,
        }));
        let arm = f.w * 0.12;
        let mut stroke = Stroke::new(4.0, BRACKETS);
        stroke.cap = LineCap::Round;
        stroke.join = LineJoin::Round;
        let corners = [
            (f.x, f.y, 1.0, 1.0),
            (f.x + f.w, f.y, -1.0, 1.0),
            (f.x + f.w, f.y + f.h, -1.0, -1.0),
            (f.x, f.y + f.h, 1.0, -1.0),
        ];
        for (x, y, sx, sy) in corners {
            out.push(Primitive::Path(Box::new(Path {
                cmds: vec![
                    PathCmd::MoveTo(At::new(x + sx * arm, y)),
                    PathCmd::LineTo(At::new(x, y)),
                    PathCmd::LineTo(At::new(x, y + sy * arm)),
                ],
                fill: None,
                stroke: Some(stroke),
                shadow: None,
                paint: Default::default(),
            })));
        }
    }
    let mut stroke = Stroke::new(3.0, OUTLINE);
    stroke.join = LineJoin::Round;
    for corners in outlines {
        let mut cmds = vec![PathCmd::MoveTo(corners[0])];
        cmds.extend(corners[1..].iter().map(|&p| PathCmd::LineTo(p)));
        cmds.push(PathCmd::Close);
        out.push(Primitive::Path(Box::new(Path {
            cmds,
            fill: Some(INSIDE),
            stroke: Some(stroke),
            shadow: None,
            paint: Default::default(),
        })));
    }
    Drawing::new(out, Vec2::new(w, h))
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn a_scan_covers_the_box_as_the_picture_does_and_mirrors_with_it() {
        let scan = Scan {
            number: 1,
            codes: Vec::new(),
            width: 1280,
            height: 720,
            facing: None,
            time: Duration::ZERO,
        };
        // A square box shows the picture's middle square.
        let bounds = Rect {
            x: 0.0,
            y: 0.0,
            w: 360.0,
            h: 360.0,
        };
        let place = Placing::new(&scan, bounds, false);
        let middle = place.at(640.0, 360.0);
        assert!((middle.x - 180.0).abs() < 0.01 && (middle.y - 180.0).abs() < 0.01);
        let left = place.at(280.0, 0.0);
        assert!(left.x.abs() < 0.01 && left.y.abs() < 0.01, "{left:?}");
        let mirrored = Placing::new(&scan, bounds, true).at(280.0, 0.0);
        assert!((mirrored.x - 360.0).abs() < 0.01);
        let f = finder(360.0, 640.0);
        assert!((f.w - 252.0).abs() < 0.01 && inside(f, 180.0, 320.0));
        assert!(!inside(f, 10.0, 10.0));
    }
}
