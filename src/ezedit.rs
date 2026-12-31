//! EZ Image's editor: a crop box with handles on the picture's edges (applied only when
//! saving), pen, rectangle, line and pixelate in a range of colours with a size slider, an eraser
//! that takes away only what was drawn (also what was drawn an earlier time: it is kept as a layer
//! of its own), rotate, undo/redo and save. Beside the picture is a big dial that turns it to any
//! angle: the upright picture is kept, so turning it again and again never makes it worse. It starts with the tool, colour and sizes used last. Clicking anywhere outside it saves and closes it; its X closes it without
//! saving, and so does Esc (pressed twice when there are edits). It is a window like any app's:
//! it can be minimised (to its icon on the taskbar) and maximised.
//!
//! The image is edited at full resolution; the window shows it scaled to fit, and the wheel
//! zooms in on what the mouse points at, which moves to the middle (middle button or Space + drag
//! moves it, Ctrl+0 fits it again). Strokes are previewed
//! while dragging and drawn into the image when the mouse is let go; they may run past the
//! image's edges, and only what is inside is kept.
use std::cell::RefCell;
use std::rc::Rc;

use windows::core::{w, PCWSTR};
use windows::Win32::Foundation::*;
use windows::Win32::Graphics::Gdi::*;
use windows::Win32::UI::Input::KeyboardAndMouse::*;
use windows::Win32::UI::WindowsAndMessaging::*;

use crate::canvas::{c, make_font, text, Back, Col};
use crate::ezimage;
use crate::popfx;
use crate::util::*;

const BG: Col = c(32, 32, 32);
const WELL: Col = c(22, 22, 22);
const TEXT: Col = c(236, 236, 236);
const DIM: Col = c(150, 150, 150);
const RED: Col = c(196, 66, 58);

/// Shown as two rows.
const COLORS: [Col; 16] = [
    c(255, 255, 255), c(235, 70, 60), c(245, 140, 40), c(250, 205, 40), c(60, 190, 90), c(45, 190, 210), c(50, 130, 240), c(150, 90, 230),
    c(20, 20, 20), c(130, 130, 130), c(145, 30, 35), c(140, 88, 50), c(245, 210, 170), c(25, 105, 55), c(28, 58, 150), c(240, 110, 180),
];
const COLOR_COLS: usize = 8;
/// `Ed::color` for the one of your own (`Ed::own`).
const OWN: usize = COLORS.len();
/// A picture of a few big pixels: what the pixelate button and its size sample show.
const MOSAIC: [Col; 16] = [
    c(120, 185, 235), c(150, 205, 245), c(245, 235, 190), c(135, 195, 240),
    c(95, 150, 200), c(235, 180, 150), c(215, 150, 120), c(105, 165, 215),
    c(70, 120, 85), c(200, 130, 105), c(240, 190, 160), c(85, 145, 95),
    c(45, 90, 60), c(60, 75, 130), c(75, 95, 155), c(55, 105, 70),
];
/// Zoom: up to this many screen pixels per image pixel, and down to this much of the fitted size.
const ZOOM_MAX: f32 = 16.0;
const ZOOM_MIN: f32 = 0.5;
/// Stroke widths in image pixels, however far the view is zoomed.
const SIZE_MIN: f32 = 1.0;
const SIZE_MAX: f32 = 28.0;
/// Eraser widths (image px) per size setting.
const ERASE_MIN: f32 = 6.0;
const ERASE_MAX: f32 = 60.0;
/// Pixelate block sizes (image px) per size setting.
const BLOCK_MIN: f32 = 4.0;
const BLOCK_MAX: f32 = 48.0;
/// The size setting's range in image px for each kind of tool (`Tool::kind`), and the size each
/// has the very first time.
const RANGES: [(f32, f32); 3] = [(SIZE_MIN, SIZE_MAX), (BLOCK_MIN, BLOCK_MAX), (ERASE_MIN, ERASE_MAX)];
const SIZES_START: [f32; 3] = [3.0, 13.0, 22.0];

const PEN: &str = "M7 14c-1.66 0-3 1.34-3 3 0 1.31-1.16 2-2 2 .92 1.22 2.49 2 4 2 2.21 0 4-1.79 4-4 0-1.66-1.34-3-3-3zm13.71-9.37l-1.34-1.34c-.39-.39-1.02-.39-1.41 0L9 12.25 11.75 15l8.96-8.96c.39-.39.39-1.02 0-1.41z";
const RECT_I: &str = "M18 4H6c-1.1 0-2 .9-2 2v12c0 1.1.9 2 2 2h12c1.1 0 2-.9 2-2V6c0-1.1-.9-2-2-2zm0 14H6V6h12v12z";
const LINE_I: &str = "M3.7 21.7L2.3 20.3 20.3 2.3l1.4 1.4z";
const ERASER: &str = "M16.24 3.56l4.95 4.94c.78.79.78 2.05 0 2.84L12 20.53c-1.56 1.56-4.09 1.56-5.66 0L2.81 17c-.78-.79-.78-2.05 0-2.84l10.6-10.6c.79-.78 2.05-.78 2.83 0zM4.22 15.58l3.54 3.53c.78.79 2.04.79 2.83 0l3.53-3.53-4.95-4.95-4.95 4.95z";
const DROPPER: &str = "M20.71 5.63l-2.34-2.34c-.39-.39-1.02-.39-1.41 0l-3.12 3.12-1.93-1.91-1.41 1.41 1.42 1.42L3 16.25V21h4.75l8.92-8.92 1.42 1.42 1.41-1.41-1.92-1.92 3.12-3.12c.4-.4.4-1.03.01-1.42zM6.92 19L5 17.08l8.06-8.06 1.92 1.92L6.92 19z";
const ROTATE: &str = "M15.55 5.55L11 1v3.07C7.06 4.56 4 7.92 4 12s3.05 7.44 7 7.93v-2.02c-2.84-.48-5-2.94-5-5.91s2.16-5.43 5-5.91V10l4.55-4.45zM19.93 11c-.17-1.39-.72-2.73-1.62-3.89l-1.42 1.42c.54.75.88 1.6 1.02 2.47h2.02zM13 17.9v2.02c1.39-.17 2.74-.71 3.9-1.61l-1.44-1.44c-.75.54-1.59.89-2.46 1.03zm3.89-2.42l1.42 1.41c.9-1.16 1.45-2.5 1.62-3.89h-2.02c-.14.87-.48 1.72-1.02 2.48z";
const UNDO: &str = "M12.5 8c-2.65 0-5.05.99-6.9 2.6L2 7v9h9l-3.62-3.62c1.39-1.16 3.16-1.88 5.12-1.88 3.54 0 6.55 2.31 7.6 5.5l2.37-.78C21.08 11.03 17.15 8 12.5 8z";
const REDO: &str = "M18.4 10.6C16.55 8.99 14.15 8 11.5 8c-4.65 0-8.58 3.03-9.96 7.22L3.9 16c1.05-3.19 4.05-5.5 7.6-5.5 1.95 0 3.73.72 5.12 1.88L13 16h9V7l-3.6 3.6z";
const MIN: &str = "M5 11h14v2H5z";
const MAX: &str = "M5 5v14h14V5H5zm12 12H7V7h10v10z";
const RESTORE: &str = "M8 4v4H4v12h12v-4h4V4H8zm6 14H6v-8h8v8zm4-4h-2V8h-6V6h8v8z";
const CLOSE: &str = "M19 6.41L17.59 5 12 10.59 6.41 5 5 6.41 10.59 12 5 17.59 6.41 19 12 13.41 17.59 19 19 17.59 13.41 12z";
const SAVE: &str = "M17 3H5c-1.11 0-2 .9-2 2v14c0 1.1.89 2 2 2h14c1.1 0 2-.9 2-2V7l-4-4zm-5 16c-1.66 0-3-1.34-3-3s1.34-3 3-3 3 1.34 3 3-1.34 3-3 3zm3-10H5V5h10v4z";

#[derive(Clone, Copy, PartialEq, Eq, Hash)]
enum Tool {
    Pen,
    Rect,
    Line,
    Erase,
    Pixel,
}

impl Tool {
    /// Draws in the chosen colour.
    fn paints(self) -> bool {
        !matches!(self, Tool::Erase | Tool::Pixel)
    }

    /// Which of the sizes it goes by.
    fn kind(self) -> usize {
        match self {
            Tool::Pixel => 1,
            Tool::Erase => 2,
            _ => 0,
        }
    }
}

#[derive(Clone, Copy, PartialEq, Eq, Hash)]
enum Btn {
    Tool(Tool),
    Rotate,
    Color(usize),
    /// a colour of your own: opens the picker
    Own,
    /// take a colour from the picture
    Dropper,
    Size,
    Undo,
    Redo,
    Save,
    Copy, // Ctrl+C
    Esc,
    Min,
    Max,
    Close,
}

#[derive(Clone)]
struct Img {
    px: Vec<u32>, // 0xAARRGGBB, straight alpha
    w: i32,
    h: i32,
}

impl Img {
    fn new(bytes: &[u8], w: u32, h: u32) -> Img {
        Img { px: bytes.chunks_exact(4).map(|b| u32::from_le_bytes([b[0], b[1], b[2], b[3]])).collect(), w: w as i32, h: h as i32 }
    }

    fn bytes(&self) -> Vec<u8> {
        self.px.iter().flat_map(|p| p.to_le_bytes()).collect()
    }
}

/// One undo step: the upright image before it, with its clean one (only when the step changed the
/// pixels), how far it was turned, and the crop.
struct Step {
    img: Option<(Img, Rc<Img>)>,
    deg: f32,
    crop: R,
    want: Want,
}

/// The crop as it was chosen: turning the picture makes it smaller where it would have empty
/// corners in it, and gives it back its size when there is room again.
#[derive(Clone, Copy)]
struct Want {
    /// its middle, in the upright picture
    c: (f32, f32),
    size: (f32, f32),
    /// chosen while the picture was (nearly) on its side
    side: bool,
}

/// Between a picture and the same one turned `deg` clockwise (and as big as it needs to be then).
#[derive(Clone, Copy)]
struct Turn {
    /// the upright size, and the turned one
    w: f32,
    h: f32,
    bw: i32,
    bh: i32,
    cos: f32,
    sin: f32,
}

impl Turn {
    fn new(w: i32, h: i32, deg: f32) -> Turn {
        let (sin, cos) = match quarters(deg) {
            Some(q) => [(0.0, 1.0), (1.0, 0.0), (0.0, -1.0), (-1.0, 0.0)][q],
            None => deg.to_radians().sin_cos(),
        };
        let (w, h) = (w as f32, h as f32);
        let size = |a: f32, b: f32| ((a.abs() + b.abs() - 0.01).ceil() as i32).max(1);
        Turn { w, h, bw: size(w * cos, h * sin), bh: size(w * sin, h * cos), cos, sin }
    }

    /// A point of the upright picture, in the turned one.
    fn on(&self, p: (f32, f32)) -> (f32, f32) {
        let (x, y) = (p.0 - self.w / 2.0, p.1 - self.h / 2.0);
        (self.cos * x - self.sin * y + self.bw as f32 / 2.0, self.sin * x + self.cos * y + self.bh as f32 / 2.0)
    }

    /// And back.
    fn off(&self, p: (f32, f32)) -> (f32, f32) {
        let (x, y) = (p.0 - self.bw as f32 / 2.0, p.1 - self.bh as f32 / 2.0);
        (self.cos * x + self.sin * y + self.w / 2.0, self.cos * y - self.sin * x + self.h / 2.0)
    }

    /// How far inside the picture a point of the turned one is (negative: outside).
    fn depth(&self, p: (f32, f32)) -> f32 {
        let (u, v) = self.off(p);
        u.min(self.w - u).min(v).min(self.h - v)
    }
}

/// How many quarter turns an angle is, when it is a whole number of them.
fn quarters(deg: f32) -> Option<usize> {
    let q = (deg / 90.0).round();
    ((deg - q * 90.0).abs() < 1e-3).then(|| q.rem_euclid(4.0) as usize)
}

/// The same angle, from just above -180 to 180.
fn norm(deg: f32) -> f32 {
    let d = deg.rem_euclid(360.0);
    if d > 180.0 { d - 360.0 } else { d }
}

/// The dial being turned.
struct Spin {
    /// the mouse's angle around the dial, and how far it has turned it in all (not yet snapped)
    at: f32,
    deg: f32,
    /// the angle, crop, chosen crop and centre it started with
    from: (f32, R, Want, (f32, f32)),
    /// the upright picture about as big as it is shown: what turns under the mouse
    small: Img,
}

/// What a crop drag holds: edges (left, top, right, bottom), or the whole box.
#[derive(Clone, Copy, PartialEq)]
struct Grab {
    l: bool,
    t: bool,
    r: bool,
    b: bool,
}

const MOVE: Grab = Grab { l: true, t: true, r: true, b: true };

struct CropDrag {
    grab: Grab,
    from: (f32, f32),
    start: R,
    /// a fresh box dragged out from a point outside the old one
    fresh: bool,
}

/// What the wheel is zooming in on, kept while the mouse stays where it is: the spot itself moves
/// away from under the mouse, to the middle.
#[derive(Clone, Copy)]
struct Aim {
    mouse: (i32, i32),
    /// the image point, and where in the window it was at first, at which zoom
    p: (f32, f32),
    at: (f32, f32),
    zoom: f32,
    /// the window's size, zoom and centre it left: anything else that moves the view ends it
    left: (i32, i32, f32, (f32, f32)),
}

/// The colour picker while it is open.
struct Picker {
    /// hue, saturation and brightness, 0..1: kept here because black and grey have no hue
    hsv: (f32, f32, f32),
    grip: Option<Grip>,
    /// the start of a code being typed
    typed: String,
}

/// What of the picker is being dragged: the square, or the bar with the hues.
#[derive(Clone, Copy, PartialEq, Debug)]
enum Grip {
    Square,
    Hue,
}

struct Ed {
    hwnd: HWND,
    id: u64,
    scale: f64,
    img: Img,
    /// the image without what was drawn on it, which the eraser brings back. Pixelated parts are
    /// pixelated here too: erasing over them must not show what they hide
    clean: Rc<Img>,
    /// the image as it was when the eraser went down
    before: Option<Img>,
    /// turned with the dial: how far, and the upright picture and its clean one. `img` and `clean`
    /// are made from those, and whatever is drawn is drawn in those too
    deg: f32,
    up: Option<(Img, Rc<Img>)>,
    spin: Option<Spin>,
    /// when the wheel last turned the dial: its notches are one undo step
    spun: Option<f64>,
    /// what will be kept, in image pixels; applied only when copying or saving
    crop: R,
    want: Want,
    crop_drag: Option<CropDrag>,
    undo: Vec<Step>,
    redo: Vec<Step>,
    tool: Tool,
    /// the last tool that draws in a colour: picking a colour goes back to it
    shape: Tool,
    color: usize,
    /// the colour made with the picker or taken from a picture, if there ever was one
    own: Option<Col>,
    picker: Option<Picker>,
    /// the next click takes the colour under the mouse
    dropper: bool,
    /// 1 = fitted to the window
    zoom: f32,
    /// the image point in the middle of the canvas area (used while the image is bigger than it)
    center: (f32, f32),
    aim: Option<Aim>,
    /// moving the zoomed image: where the mouse went down, and the centre then
    pan: Option<((i32, i32), (f32, f32))>,
    /// the size slider, 0..1: stroke or eraser width, or the pixelate block size
    size: f32,
    /// the slider for each kind of tool (`Tool::kind`), kept while another one is used
    /// (strokes start thin, which would leave pixelated text readable)
    sizes: [f32; 3],
    slider_drag: bool,
    /// the part of the image that is in view, as shown, and the view it was made for
    disp: Vec<u32>,
    disp_for: (R, R),
    dirty_disp: bool,
    /// bumped whenever the shown picture is rebuilt
    gen: u64,
    /// the frame without the moving parts, and what it was drawn for
    base: Vec<u32>,
    base_key: u64,
    /// the dragged points so far (image coordinates)
    drag: Vec<(f32, f32)>,
    /// where the eraser has been
    rubbed: Vec<((f32, f32), (f32, f32))>,
    /// where the mouse is in the window: the eraser shows its size there
    mouse: Option<(i32, i32)>,
    hot: Option<Btn>,
    /// a button just used shows a tick: (button, when)
    done: Option<(Btn, f64)>,
    /// edits since the last save (closing then needs a second click)
    unsaved: bool,
    close_armed: Option<f64>,
    /// maximised: where the window goes back to
    restore: Option<RECT>,
    /// on its way to the taskbar: losing the focus then is not a click somewhere else
    minimizing: bool,
    font: isize,
    font_small: isize,
    tracking: bool,
}

thread_local! {
    static ED: RefCell<Option<Ed>> = const { RefCell::new(None) };
    /// The tool, colour and sizes used last (`brush`), as they are in the settings.
    static LAST: RefCell<String> = const { RefCell::new(String::new()) };
}

pub unsafe fn register(hinst: HINSTANCE) {
    let cls = WNDCLASSW { lpfnWndProc: Some(ed_proc), hInstance: hinst, lpszClassName: w!("AWMEzEdit"), hCursor: LoadCursorW(None, IDC_ARROW).unwrap_or_default(), ..Default::default() };
    RegisterClassW(&cls);
}

fn pad(s: f64) -> i32 {
    (14.0 * s) as i32
}
fn tb_h(s: f64) -> i32 {
    (46.0 * s) as i32
}
/// The strip along the top, with the window's own buttons.
fn top_h(s: f64) -> i32 {
    (34.0 * s) as i32
}
/// The narrowest it opens (dip): the toolbar, with room for the text in it.
const TOOLBAR_W: f64 = 1006.0;
/// The editor opens at most this high (dip); maximised it fills the screen.
const HEIGHT_MAX: f64 = 800.0;
fn cut(a: R, b: R) -> R {
    R { l: a.l.max(b.l), t: a.t.max(b.t), r: a.r.min(b.r), b: a.b.min(b.b) }
}
fn within(r: &R, x: i32, y: i32) -> bool {
    x >= r.l && x < r.r && y >= r.t && y < r.b
}

/// The canvas area inside a w x h editor window.
fn area(w: i32, h: i32, s: f64) -> R {
    let p = pad(s);
    R { l: p, t: top_h(s), r: w - p, b: h - p - tb_h(s) - p / 2 }
}

/// From the upright picture to the one that is shown.
fn turn(e: &Ed) -> Turn {
    match &e.up {
        Some(u) => Turn::new(u.0.w, u.0.h, e.deg),
        None => Turn::new(e.img.w, e.img.h, 0.0),
    }
}

/// The size of the picture as it is turned now.
fn dims(e: &Ed) -> (i32, i32) {
    let t = turn(e);
    (t.bw, t.bh)
}

/// The scale that fits a w x h image in the canvas area, between the dial's two sides (never
/// above 1:1).
fn fit_in(w: i32, h: i32, a: R, s: f64) -> f32 {
    ((a.w() as f32 - 2.0 * DIAL_ROOM * s as f32) / w as f32).min(a.h() as f32 / h as f32).min(1.0)
}

fn fit(e: &Ed, a: R) -> f32 {
    let (w, h) = dims(e);
    fit_in(w, h, a, e.scale)
}

// ---------- the dial ----------

/// Its marks are this long, and the angle beside them this wide (dip).
const MARK: f32 = 18.0;
const ANGLE_W: f32 = 48.0;
/// From the picture (its corners, as it turns) to the marks.
const DIAL_GAP: f32 = 16.0;
/// What it needs on both sides of the picture.
const DIAL_ROOM: f32 = MARK + ANGLE_W + DIAL_GAP;
/// Closer than this (degrees) to a quarter turn, it is one.
const SNAP: f32 = 1.2;

/// A big circle around the picture, of which there is only room for the left and right side: its
/// middle, and the radius up to its marks.
struct Dial {
    c: (f32, f32),
    r: f32,
    a: R,
}

/// The dial in a w x h window. None while the picture, zoomed in, is where it would be.
fn dial(e: &Ed, w: i32, h: i32) -> Option<Dial> {
    let a = area(w, h, e.scale);
    let s = e.scale as f32;
    // (as big at every angle: it must not move under the mouse that turns it)
    let (iw, ih) = e.up.as_ref().map_or((e.img.w, e.img.h), |u| (u.0.w, u.0.h));
    let half = (iw as f32).hypot(ih as f32) / 2.0 * fit_in(iw, ih, a, e.scale);
    let r = (half + DIAL_GAP * s).max(a.h() as f32 * 0.85).min(a.w() as f32 / 2.0 - (MARK + ANGLE_W) * s);
    let (v, _) = view(e, w, h);
    (v.w() as f32 / 2.0 <= r).then_some(Dial { c: ((a.l + a.r) as f32 / 2.0, (a.t + a.b) as f32 / 2.0), r, a })
}

impl Dial {
    /// How much is seen of it at height `y`: it fades away towards the toolbar and the top.
    fn seen(&self, y: f32) -> f32 {
        let to_edge = (self.a.h() as f32 / 2.0 - (y - self.c.1).abs()) / (self.a.h() as f32 * 0.3);
        let t = to_edge.clamp(0.0, 1.0);
        t * t * (3.0 - 2.0 * t)
    }

    fn angle(&self, x: i32, y: i32) -> f32 {
        (y as f32 - self.c.1).atan2(x as f32 - self.c.0).to_degrees()
    }

    /// On the marks (or close to them, where they can be seen).
    fn hit(&self, x: i32, y: i32, s: f64) -> bool {
        let s = s as f32;
        let d = (x as f32 - self.c.0).hypot(y as f32 - self.c.1) - self.r;
        within(&self.a, x, y) && d > -4.0 * s && d < (MARK + 8.0) * s && self.seen(y as f32) > 0.1
    }

    /// Where the angle is written.
    fn label(&self, s: f64) -> R {
        let l = (self.c.0 + self.r + MARK * s as f32) as i32;
        let half = (12.0 * s) as i32;
        R { l, t: self.c.1 as i32 - half, r: l + (ANGLE_W as f64 * s) as i32, b: self.c.1 as i32 + half }
    }
}

/// The marks are this far apart (degrees): the closest there is room for on a radius of `r` dip.
fn mark_step(r: f32) -> f32 {
    [1.0, 2.0, 5.0].into_iter().find(|d: &f32| d.to_radians() * r >= 9.0).unwrap_or(10.0)
}

unsafe fn draw_dial(e: &Ed, d: &Dial, back: &Back) {
    let cv = back.canvas();
    let s = e.scale as f32;
    let on = e.spin.is_some() || (e.drag.is_empty() && e.crop_drag.is_none() && e.mouse.is_some_and(|m| d.hit(m.0, m.1, e.scale)));
    let step = mark_step(d.r / s);
    let n = (360.0 / step) as i32;
    for i in 0..n {
        let deg = i as f32 * step;
        let (sin, cos) = (deg + e.deg).to_radians().sin_cos();
        let y = d.c.1 + sin * d.r;
        let a = d.seen(y);
        if a <= 0.01 || cos.abs() * d.r > d.a.w() as f32 / 2.0 {
            continue;
        }
        // a longer one every ten degrees, and the one that is at the angle when it is straight
        let long = i % (10.0 / step) as i32 == 0;
        let (from, to) = (d.r + if long { 0.0 } else { 5.0 * s }, d.r + MARK * s - if long { 0.0 } else { 3.0 * s });
        let (col, lw) = if i == 0 { (COLORS[1], 2.5) } else { (c(255, 255, 255), if long { 2.0 } else { 1.5 }) };
        let a = a * if i == 0 { 1.0 } else { (if long { 0.8 } else { 0.4 }) + if on { 0.2 } else { 0.0 } };
        cv.line(d.c.0 + cos * from, d.c.1 + sin * from, d.c.0 + cos * to, d.c.1 + sin * to, lw * s, col, a);
    }
    let r = d.label(e.scale);
    let on = e.deg != 0.0 && e.mouse.is_some_and(|m| within(&r, m.0, m.1));
    text(back.dc, e.font, &angle_text(e.deg), r, if on { c(255, 255, 255) } else { TEXT }, DT_CENTER | DT_VCENTER | DT_SINGLELINE);
}

/// "0°", "-12.5°".
fn angle_text(deg: f32) -> String {
    let d = (deg * 10.0).round() / 10.0;
    format!("{}°", if d == 0.0 { 0.0 } else { d }) // (no "-0")
}

/// Turn the picture to `deg`, as far as how it is shown goes: what is in the middle stays there,
/// and the crop goes along. The image itself comes after that (`remake`).
fn aim_at(e: &mut Ed, deg: f32) {
    let mid = turn(e).off(e.center);
    e.deg = norm(deg);
    let t = turn(e);
    e.center = t.on(mid);
    e.crop = crop_for(&e.want, &t, e.deg);
    e.dirty_disp = true;
}

/// The angle a dial turned to `raw` gives: whole tenths, a quarter turn when it is close to one,
/// and only every 15 degrees with `coarse` (Shift).
fn snapped(raw: f32, coarse: bool) -> f32 {
    let near = (raw / 90.0).round() * 90.0;
    norm(if coarse {
        (raw / 15.0).round() * 15.0
    } else if (raw - near).abs() < SNAP {
        near
    } else {
        (raw * 10.0).round() / 10.0
    })
}

/// The dial is taken hold of, by the mouse at `at` degrees.
fn start_spin(e: &mut Ed, w: i32, h: i32, at: f32) {
    let k = view(e, w, h).1.min(1.0);
    if e.up.is_none() {
        e.up = Some((e.img.clone(), e.clean.clone()));
    }
    let up = &e.up.as_ref().unwrap().0;
    let r = R { l: 0, t: 0, r: ((up.w as f32 * k).round() as i32).max(1), b: ((up.h as f32 * k).round() as i32).max(1) };
    let small = Img { px: shown(up, r, r), w: r.r, h: r.b };
    e.spin = Some(Spin { at, deg: e.deg, from: (e.deg, e.crop, e.want, e.center), small });
}

/// The mouse went on to `at` degrees.
fn spin_to(e: &mut Ed, at: f32, coarse: bool) {
    let Some(s) = e.spin.as_mut() else { return };
    s.deg += norm(at - s.at);
    s.at = at;
    let deg = snapped(s.deg, coarse);
    if deg != e.deg {
        aim_at(e, deg);
    }
}

/// The dial is let go: the image is turned for real.
fn end_spin(e: &mut Ed) {
    let Some(s) = e.spin.take() else { return };
    let (deg, crop, want, _) = s.from;
    e.dirty_disp = true;
    if e.deg == deg {
        (e.crop, e.center) = (crop, s.from.3);
        if deg == 0.0 {
            e.up = None;
        }
        return;
    }
    record(e, Step { img: None, deg, crop, want });
    remake(e);
}

/// Turn it to `deg` at once.
fn spin_at_once(e: &mut Ed, deg: f32) {
    let s = Step { img: None, deg: e.deg, crop: e.crop, want: e.want };
    if e.up.is_none() {
        e.up = Some((e.img.clone(), e.clean.clone()));
    }
    aim_at(e, deg);
    if e.deg != s.deg {
        record(e, s);
    }
    remake(e);
}

/// The wheel turned `d` notches on the dial: a degree each.
fn scroll_dial(e: &mut Ed, d: f32) {
    let now = now_ms();
    let on = e.spun.is_some_and(|t| now - t < 800.0);
    let was = e.deg;
    let deg = if d.abs() >= 1.0 { (e.deg + d.round()).round() } else { ((e.deg + d) * 10.0).round() / 10.0 };
    spin_at_once(e, deg);
    if e.deg != was {
        if on {
            e.undo.pop(); // the step before it goes back to where the wheel began
        }
        e.spun = Some(now);
    }
}

/// Make `img` and `clean` again from the upright picture, at the angle it has now.
fn remake(e: &mut Ed) {
    e.dirty_disp = true;
    if e.deg == 0.0 {
        if let Some(u) = e.up.take() {
            (e.img, e.clean) = u;
        }
    } else if let Some(u) = &e.up {
        e.img = turned(&u.0, e.deg);
        // (nothing drawn: the same picture)
        e.clean = Rc::new(if u.0.px == u.1.px { e.img.clone() } else { turned(&u.1, e.deg) });
    }
}

/// The crop `r` of a picture turned as `t`, as something that can be turned along.
fn want_of(r: R, t: &Turn, deg: f32) -> Want {
    Want { c: t.off(((r.l + r.r) as f32 / 2.0, (r.t + r.b) as f32 / 2.0)), size: (r.w() as f32, r.h() as f32), side: on_side(deg) }
}

fn on_side(deg: f32) -> bool {
    (deg / 90.0).round() as i32 % 2 != 0
}

/// The chosen crop on the picture turned as `t`: around the same spot in it, in the same shape,
/// and as big as it was unless that has empty corners in it.
fn crop_for(want: &Want, t: &Turn, deg: f32) -> R {
    let (w, h) = if on_side(deg) == want.side { want.size } else { (want.size.1, want.size.0) };
    // how far its corners are from its middle, along the upright picture's sides
    let (u, v) = ((w * t.cos.abs() + h * t.sin.abs()) / 2.0, (w * t.sin.abs() + h * t.cos.abs()) / 2.0);
    let k = (want.c.0.min(t.w - want.c.0) / u).min(want.c.1.min(t.h - want.c.1) / v).min(1.0);
    let c = t.on(want.c);
    let e = 0.02;
    let r = R {
        l: ((c.0 - w * k / 2.0 - e).ceil() as i32).max(0),
        t: ((c.1 - h * k / 2.0 - e).ceil() as i32).max(0),
        r: ((c.0 + w * k / 2.0 + e).floor() as i32).min(t.bw),
        b: ((c.1 + h * k / 2.0 + e).floor() as i32).min(t.bh),
    };
    if r.w() < 4 || r.h() < 4 { R { l: 0, t: 0, r: t.bw, b: t.bh } } else { r }
}

/// The colour of a picture at a point in it, between the pixels around that: alpha, and the
/// colours times it.
fn sample(img: &Img, u: f32, v: f32) -> [f32; 4] {
    let (u, v) = ((u - 0.5).clamp(0.0, (img.w - 1) as f32), (v - 0.5).clamp(0.0, (img.h - 1) as f32));
    let (x, y) = (u as i32, v as i32);
    let (fx, fy) = (u - x as f32, v - y as f32);
    let i = (y * img.w + x) as usize;
    let right = (x + 1 < img.w) as usize;
    let down = if y + 1 < img.h { img.w as usize } else { 0 };
    let px = [img.px[i], img.px[i + right], img.px[i + down], img.px[i + down + right]];
    let part = [(1.0 - fx) * (1.0 - fy), fx * (1.0 - fy), (1.0 - fx) * fy, fx * fy];
    if px.iter().all(|p| p >> 24 == 255) {
        let ch = |sh: u32| (0..4).map(|k| ((px[k] >> sh) & 255) as f32 * part[k]).sum::<f32>() * 255.0;
        return [255.0, ch(16), ch(8), ch(0)];
    }
    let mut s = [0f32; 4];
    for (p, q) in px.into_iter().zip(part) {
        let a = (p >> 24) as f32 * q;
        s[0] += a;
        for (i, sh) in [16u32, 8, 0].into_iter().enumerate() {
            s[i + 1] += ((p >> sh) & 255) as f32 * a;
        }
    }
    s
}

/// Fill `w` wide rows with `f(x, y)`, spread over the processor's cores.
fn by_rows(w: i32, h: i32, f: impl Fn(i32, i32) -> u32 + Sync) -> Vec<u32> {
    let mut out = vec![0u32; (w * h) as usize];
    if out.is_empty() {
        return out;
    }
    let n = std::thread::available_parallelism().map_or(1, |n| n.get()).min(8) as i32;
    let rows = (h / n + 1).max(16);
    std::thread::scope(|s| {
        for (i, part) in out.chunks_mut((rows * w) as usize).enumerate() {
            let f = &f;
            s.spawn(move || {
                for (j, p) in part.iter_mut().enumerate() {
                    *p = f(j as i32 % w, i as i32 * rows + j as i32 / w);
                }
            });
        }
    });
    out
}

/// The picture turned `deg` clockwise, see-through around it.
fn turned(img: &Img, deg: f32) -> Img {
    if let Some(q) = quarters(deg) {
        return (0..q).fold(img.clone(), |i, _| rotate(&i));
    }
    let t = Turn::new(img.w, img.h, deg);
    let px = by_rows(t.bw, t.bh, |x, y| {
        let p = (x as f32 + 0.5, y as f32 + 0.5);
        let cov = (t.depth(p) + 0.5).min(1.0);
        if cov <= 0.0 {
            return 0;
        }
        let (u, v) = t.off(p);
        let s = sample(img, u, v);
        let a = (s[0] * cov).round() as u32;
        if a == 0 {
            return 0;
        }
        let ch = |i: usize| (s[i] / s[0]).round().min(255.0) as u32;
        a.min(255) << 24 | ch(1) << 16 | ch(2) << 8 | ch(3)
    });
    Img { px, w: t.bw, h: t.bh }
}

/// The part `vis` of the picture over `vr` while the dial turns it, made from the small one.
fn spinning(small: &Img, t: Turn, vr: R, vis: R, k: f32) -> Vec<u32> {
    let (qx, qy) = (small.w as f32 / t.w, small.h as f32 / t.h);
    by_rows(vis.w().max(0), vis.h().max(0), |x, y| {
        let p = (((x + vis.l - vr.l) as f32 + 0.5) / k, ((y + vis.t - vr.t) as f32 + 0.5) / k);
        let cov = (t.depth(p) * k + 0.5).clamp(0.0, 1.0);
        if cov <= 0.0 {
            return WELL;
        }
        let (u, v) = t.off(p);
        let s = sample(small, u * qx, v * qy);
        let chk = checker(x, y) as f32;
        let ch = |i: usize, sh: u32| {
            let pic = (s[i] + chk * (255.0 - s[0])) / 255.0;
            (pic * cov + ((WELL >> sh) & 255) as f32 * (1.0 - cov)).round().clamp(0.0, 255.0) as u32
        };
        c(ch(1, 16), ch(2, 8), ch(3, 0))
    })
}

/// Zoomed in, there is empty space around the image to move into: with it, it is this many times
/// its size, and always enough to get a corner to the middle of the canvas area.
const ROOM: f32 = 2.0;

/// Where the image is drawn (zoomed in, that can be past the canvas area), and its scale.
fn view(e: &Ed, w: i32, h: i32) -> (R, f32) {
    let a = area(w, h, e.scale);
    let k = fit(e, a) * e.zoom;
    let (iw, ih) = dims(e);
    let (dw, dh) = (((iw as f32 * k).round() as i32).max(1), ((ih as f32 * k).round() as i32).max(1));
    let place = |lo: i32, hi: i32, d: i32, c: f32| {
        let v = hi - lo;
        if e.zoom <= 1.0 {
            lo + (v - d) / 2
        } else {
            // (some of the image stays in sight)
            let room = ((d as f32 * (ROOM - 1.0) / 2.0) as i32).min(v - (28.0 * e.scale) as i32).max(v / 2 + 1);
            (((lo + hi) as f32 / 2.0 - c * k).round() as i32).clamp(hi - d - room, lo + room)
        }
    };
    let (l, t) = (place(a.l, a.r, dw, e.center.0), place(a.t, a.b, dh, e.center.1));
    (R { l, t, r: l + dw, b: t + dh }, k)
}

/// Zoom to `to` times the fitted size, on the image point at (x, y), or the nearest one. Zooming in
/// moves it to the middle, so that also a corner gets there; zooming out goes back the same way.
fn zoom_at(e: &mut Ed, w: i32, h: i32, x: i32, y: i32, to: f32) {
    let a = area(w, h, e.scale);
    let mid = ((a.l + a.r) as f32 / 2.0, (a.t + a.b) as f32 / 2.0);
    let still = (12.0 * e.scale) as i32;
    let same = |m: &Aim| e.zoom > 1.0 && m.left == (w, h, e.zoom, e.center) && (m.mouse.0 - x).abs() <= still && (m.mouse.1 - y).abs() <= still;
    let aim = e.aim.filter(same).unwrap_or_else(|| {
        let (vr, k) = view(e, w, h);
        let p = (((x - vr.l) as f32 / k).clamp(0.0, e.img.w as f32), ((y - vr.t) as f32 / k).clamp(0.0, e.img.h as f32));
        Aim { mouse: (x, y), p, at: (vr.l as f32 + p.0 * k, vr.t as f32 + p.1 * k), zoom: e.zoom.max(1.0), left: (w, h, e.zoom, e.center) }
    });
    let k0 = fit(e, a);
    let to = if (to - 1.0).abs() < 0.03 { 1.0 } else { to };
    e.zoom = to.clamp(ZOOM_MIN, (ZOOM_MAX / k0).max(1.0));
    let k = k0 * e.zoom;
    let off = (aim.zoom / e.zoom).min(1.0);
    e.center = (aim.p.0 + (mid.0 - aim.at.0) * off / k, aim.p.1 + (mid.1 - aim.at.1) * off / k);
    settle(e, w, h);
    e.aim = Some(Aim { left: (w, h, e.zoom, e.center), ..aim });
}

/// Keep the centre at what is really in the middle, so moving on from an edge has no slack.
fn settle(e: &mut Ed, w: i32, h: i32) {
    let a = area(w, h, e.scale);
    let (vr, k) = view(e, w, h);
    e.center = (((a.l + a.r) as f32 / 2.0 - vr.l as f32) / k, ((a.t + a.b) as f32 / 2.0 - vr.t as f32) / k);
}

fn unzoom(e: &mut Ed) {
    e.zoom = 1.0;
    e.center = (e.img.w as f32 / 2.0, e.img.h as f32 / 2.0);
}

/// The toolbar's buttons in a w x h window.
fn toolbar(w: i32, h: i32, s: f64) -> Vec<(R, Btn)> {
    let p = pad(s);
    let bh = tb_h(s);
    let t = h - p - bh;
    let b = (36.0 * s) as i32;
    let gap = (10.0 * s) as i32;
    let mut v = Vec::new();
    let mut x = p;
    let cell = |x: i32, wd: i32| R { l: x, t: t + (bh - b) / 2, r: x + wd, b: t + (bh - b) / 2 + b };
    for tool in [Tool::Pen, Tool::Rect, Tool::Line, Tool::Erase] {
        v.push((cell(x, b), Btn::Tool(tool)));
        x += b;
    }
    x += gap;
    for btn in [Btn::Rotate, Btn::Undo, Btn::Redo] {
        v.push((cell(x, b), btn));
        x += b;
    }
    x += gap;
    // the colours, two rows close together, and pixelate next to them: it is what goes on the
    // picture instead of a colour
    let sw = (22.0 * s) as i32;
    for i in 0..COLORS.len() {
        let (cx, cy) = (x + (i % COLOR_COLS) as i32 * sw, t + (bh - 2 * sw) / 2 + (i / COLOR_COLS) as i32 * sw);
        v.push((R { l: cx, t: cy, r: cx + sw, b: cy + sw }, Btn::Color(i)));
    }
    x += COLOR_COLS as i32 * sw + (4.0 * s) as i32;
    for (i, btn) in [Btn::Own, Btn::Dropper].into_iter().enumerate() {
        let cy = t + (bh - 2 * sw) / 2 + i as i32 * sw;
        v.push((R { l: x, t: cy, r: x + sw, b: cy + sw }, btn));
    }
    x += sw + gap / 2;
    v.push((cell(x, b), Btn::Tool(Tool::Pixel)));
    x += b + gap;
    v.push((cell(x, (120.0 * s) as i32), Btn::Size));
    v.push((cell(w - p - b, b), Btn::Save));
    // the window's own, top right, with close in the corner as in any window
    let bw = (46.0 * s) as i32;
    for (i, btn) in [Btn::Close, Btn::Max, Btn::Min].into_iter().enumerate() {
        let r = w - i as i32 * bw;
        v.push((R { l: r - bw, t: 0, r, b: top_h(s) - (4.0 * s) as i32 }, btn));
    }
    v
}

/// A click on a taskbar, which never takes the focus: it is outside the editor, unless it is on
/// the editor's own icon (`on` is the window clicked). Minimised, it stays as it is.
pub unsafe fn bar_clicked(on: Option<isize>) {
    let h = ED.with(|e| e.try_borrow().ok().and_then(|e| e.as_ref().map(|e| e.hwnd)));
    if h.is_some_and(|h| on != Some(h.0 as isize) && !IsIconic(h).as_bool()) {
        leave();
    }
}

/// Fill the screen (without the taskbar), or go back.
unsafe fn toggle_max(hwnd: HWND) {
    let mut wr = RECT::default();
    let _ = GetWindowRect(hwnd, &mut wr);
    let mons = monitors();
    let work = mons.get(best_monitor(&mons, R { l: wr.left, t: wr.top, r: wr.right, b: wr.bottom })).map(|m| m.work.rect()).unwrap_or(wr);
    let to = ED.with(|e| {
        let mut b = e.borrow_mut();
        let e = b.as_mut()?;
        Some(match e.restore.take() {
            Some(r) => r,
            None => {
                e.restore = Some(wr);
                work
            }
        })
    });
    if let Some(r) = to {
        popfx::moved(hwnd, (r.left, r.top));
        let _ = SetWindowPos(hwnd, None, r.left, r.top, r.right - r.left, r.bottom - r.top, SWP_NOZORDER | SWP_NOACTIVATE);
        kick(hwnd);
    }
}

unsafe fn minimize(hwnd: HWND) {
    ED.with(|e| {
        if let Some(e) = e.borrow_mut().as_mut() {
            e.minimizing = true;
        }
    });
    let _ = ShowWindow(hwnd, SW_MINIMIZE);
}

/// Save the edits (if there are any) and close. False when they could not be saved: it then
/// stays open.
pub unsafe fn leave() -> bool {
    let done = ED.with(|e| {
        let mut b = e.try_borrow_mut().ok()?;
        let e = b.as_mut().filter(|e| !popfx::closing(e.hwnd))?;
        Some((e.hwnd, !e.unsaved || save(e)))
    });
    match done {
        Some((h, true)) => popfx::dismiss(h),
        Some((h, false)) => {
            SetTimer(Some(h), 1, 30, None);
            kick(h);
            return false;
        }
        None => {}
    }
    true
}

/// AWM is quitting: save the edits, with no closing animation to wait for.
pub unsafe fn quitting() {
    ED.with(|e| {
        if let Some(e) = e.borrow().as_ref() {
            remember(e);
        }
        if let Some(e) = e.borrow_mut().as_mut().filter(|e| e.unsaved && !popfx::closing(e.hwnd)) {
            save(e);
        }
    });
}

/// Open an image from the gallery in the editor (what was in there is saved first).
pub unsafe fn open(id: u64) {
    if !leave() {
        return;
    }
    let Some((bytes, iw, ih)) = ezimage::load_file(&ezimage::path_of(id).to_string_lossy()) else { return };
    let img = Img::new(&bytes, iw, ih);
    // drawn on before: what is under that comes along, so it can still be erased
    let clean = ezimage::load_under(id).filter(|u| (u.1, u.2) == (iw, ih)).map(|u| Img::new(&u.0, iw, ih));
    open_img(id, img, clean);
}

/// Test hook: the editor on a made-up gradient (id 0: nothing to overwrite, and it shows in captures).
pub unsafe fn open_test() {
    let (w, h) = (640u32, 400u32);
    let px = (0..w * h).map(|i| {
        let (x, y) = (i % w, i / w);
        0xFF00_0000 | ((x * 255 / w) << 16) | ((y * 255 / h) << 8) | 160
    }).collect();
    open_img(0, Img { px, w: w as i32, h: h as i32 }, None);
}

unsafe fn open_img(id: u64, img: Img, clean: Option<Img>) {
    let (iw, ih) = (img.w, img.h);
    if let Some(old) = ED.with(|e| e.borrow().as_ref().map(|e| e.hwnd)) {
        let _ = DestroyWindow(old);
    }
    crate::ezgallery::close();
    let mut cur = POINT::default();
    let _ = GetCursorPos(&mut cur);
    if id == 0 {
        cur = POINT { x: 400, y: 400 }; // the test image: on the main screen
    }
    let mons = monitors();
    let mi = best_monitor(&mons, R { l: cur.x, t: cur.y, r: cur.x + 1, b: cur.y + 1 });
    let mon = mons.get(mi).map(|m| m.work).unwrap_or_default();
    let scale = mons.get(mi).map(|m| m.dpi as f64 / 96.0).unwrap_or(1.0).max(1.0);
    // as big as the image needs (up to most of the screen), never narrower than the toolbar
    let (p, bh) = (pad(scale), tb_h(scale));
    let sides = (2.0 * DIAL_ROOM as f64 * scale) as i32;
    let maxw = (mon.w() as f64 * 0.88) as i32 - 2 * p - sides;
    let chrome = top_h(scale) + bh + p + p / 2;
    let maxh = (mon.h() as f64 * 0.86).min(HEIGHT_MAX * scale) as i32 - chrome;
    let k = (maxw as f32 / iw as f32).min(maxh as f32 / ih as f32).min(1.0);
    let toolbar_w = (TOOLBAR_W * scale) as i32;
    // (wide enough for the dial to go around its corners, if the screen is)
    let round = ((iw as f32).hypot(ih as f32) * k) as i32;
    let w = (round + sides).min(maxw + sides).max((iw as f32 * k) as i32 + sides) + 2 * p;
    let w = w.max(toolbar_w).min(mon.w());
    let h = ((ih as f32 * k) as i32 + chrome).max((440.0 * scale) as i32);
    let (x, y) = (mon.l + (mon.w() - w) / 2, mon.t + (mon.h() - h) / 2);
    let hinst: HINSTANCE = windows::Win32::System::LibraryLoader::GetModuleHandleW(None).map(|m| m.into()).unwrap_or_default();
    let Ok(hwnd) = CreateWindowExW(if id == 0 { WS_EX_APPWINDOW | WS_EX_LAYERED | WS_EX_TOPMOST } else { WS_EX_APPWINDOW | WS_EX_LAYERED }, w!("AWMEzEdit"), w!("EZ Image editor"), WS_POPUP, x, y, w, h, None, None, Some(hinst), None) else {
        return;
    };
    if id != 0 {
        let _ = SetWindowDisplayAffinity(hwnd, WDA_EXCLUDEFROMCAPTURE);
    }
    let mut ed = new_ed(hwnd, id, scale, img, clean);
    LAST.with(|l| pick_up(&mut ed, &l.borrow()));
    ED.with(|e| *e.borrow_mut() = Some(ed));
    popfx::bloom(hwnd, (x, y), (w as f32 / 2.0, h as f32 / 2.0));
    let _ = ShowWindow(hwnd, SW_SHOW);
    let _ = SetForegroundWindow(hwnd);
}

/// `clean` is the image without its drawings, when it has any.
unsafe fn new_ed(hwnd: HWND, id: u64, scale: f64, img: Img, clean: Option<Img>) -> Ed {
    let sizes = [0, 1, 2].map(|k| slider_for(k, SIZES_START[k]));
    Ed {
        hwnd,
        id,
        scale,
        deg: 0.0,
        up: None,
        spin: None,
        spun: None,
        crop: full(&img),
        want: want_of(full(&img), &Turn::new(img.w, img.h, 0.0), 0.0),
        zoom: 1.0,
        center: (img.w as f32 / 2.0, img.h as f32 / 2.0),
        aim: None,
        pan: None,
        clean: Rc::new(clean.unwrap_or_else(|| img.clone())),
        before: None,
        img,
        crop_drag: None,
        undo: Vec::new(),
        redo: Vec::new(),
        tool: Tool::Pen,
        shape: Tool::Pen,
        color: 1,
        own: None,
        picker: None,
        dropper: false,
        size: sizes[0],
        sizes,
        slider_drag: false,
        disp: Vec::new(),
        disp_for: (R::default(), R::default()),
        dirty_disp: true,
        gen: 0,
        base: Vec::new(),
        base_key: 0,
        drag: Vec::new(),
        rubbed: Vec::new(),
        mouse: None,
        hot: None,
        done: None,
        unsaved: false,
        close_armed: None,
        restore: None,
        minimizing: false,
        font: make_font((13.0 * scale) as i32, 600),
        font_small: make_font((12.0 * scale) as i32, 400),
        tracking: false,
    }
}

// ---------- a colour of your own ----------

/// The colour that is drawn in.
fn ink(e: &Ed) -> Col {
    COLORS.get(e.color).copied().or(e.own).unwrap_or(COLORS[1])
}

fn hsv_of(col: Col) -> (f32, f32, f32) {
    let [r, g, b] = [16, 8, 0].map(|s| ((col >> s) & 255) as f32 / 255.0);
    let (hi, lo) = (r.max(g).max(b), r.min(g).min(b));
    let d = hi - lo;
    let h = if d == 0.0 {
        0.0
    } else if hi == r {
        ((g - b) / d).rem_euclid(6.0)
    } else if hi == g {
        (b - r) / d + 2.0
    } else {
        (r - g) / d + 4.0
    };
    (h / 6.0, if hi == 0.0 { 0.0 } else { d / hi }, hi)
}

fn of_hsv((h, s, v): (f32, f32, f32)) -> Col {
    let ch = |n: f32| {
        let k = (n + h * 6.0).rem_euclid(6.0);
        ((v - v * s * k.min(4.0 - k).clamp(0.0, 1.0)) * 255.0).round() as u32
    };
    c(ch(5.0), ch(3.0), ch(1.0))
}

/// The picker's parts, above its button: all of it, the square (more colour to the right, brighter
/// to the top), the bar with the hues, and the row with the colour and its code.
fn picker_parts(w: i32, h: i32, s: f64) -> [R; 4] {
    let d = |v: f64| (v * s) as i32;
    let own = toolbar(w, h, s).into_iter().find(|b| b.1 == Btn::Own).map(|b| b.0).unwrap_or_default();
    let (pw, ph) = (d(236.0), d(232.0));
    let b = area(w, h, s).b - d(2.0);
    let l = ((own.l + own.r - pw) / 2).min(w - pad(s) - pw).max(pad(s));
    let all = R { l, t: b - ph, r: l + pw, b };
    let p = d(12.0);
    let square = R { l: l + p, t: all.t + p, r: all.r - p, b: all.t + p + d(146.0) };
    let hue = R { t: square.b + d(10.0), b: square.b + d(24.0), ..square };
    let row = R { t: hue.b + d(10.0), b: all.b - p, ..square };
    [all, square, hue, row]
}

/// (x, y) is on the open picker.
fn on_picker(e: &Ed, w: i32, h: i32, x: i32, y: i32) -> bool {
    e.picker.is_some() && within(&picker_parts(w, h, e.scale)[0], x, y)
}

/// Draw in `col` from now on.
fn use_own(e: &mut Ed, col: Col) {
    e.own = Some(col);
    e.color = OWN;
    take(e, e.shape);
}

fn open_picker(e: &mut Ed) {
    e.dropper = false;
    // (the first time it starts at the colour in use)
    let col = e.own.unwrap_or(ink(e));
    use_own(e, col);
    e.picker = Some(Picker { hsv: hsv_of(col), grip: None, typed: String::new() });
}

/// The mouse went down on the picker, or moved with it down.
fn drag_picker(e: &mut Ed, w: i32, h: i32, x: i32, y: i32, down: bool) {
    let [_, square, hue, _] = picker_parts(w, h, e.scale);
    let Some(p) = e.picker.as_mut() else { return };
    if down {
        // (a bit of slack around the bar, it is not high)
        let m = (4.0 * e.scale) as i32;
        p.grip = if within(&square, x, y) {
            Some(Grip::Square)
        } else if within(&R { l: hue.l - m, t: hue.t - m, r: hue.r + m, b: hue.b + m }, x, y) {
            Some(Grip::Hue)
        } else {
            None
        };
    }
    let part = |v: i32, lo: i32, hi: i32| ((v - lo) as f32 / (hi - 1 - lo) as f32).clamp(0.0, 1.0);
    match p.grip {
        Some(Grip::Square) => (p.hsv.1, p.hsv.2) = (part(x, square.l, square.r), 1.0 - part(y, square.t, square.b)),
        Some(Grip::Hue) => p.hsv.0 = part(x, hue.l, hue.r),
        None => return,
    }
    p.typed.clear();
    let col = of_hsv(p.hsv);
    use_own(e, col);
}

/// A key while the picker is open: a colour code can be typed. False when the key isn't for that.
fn picker_key(e: &mut Ed, key: u16) -> bool {
    let Some(p) = e.picker.as_mut() else { return false };
    let ch = match key {
        k if k == VK_RETURN.0 => {
            e.picker = None;
            return true;
        }
        k if k == VK_BACK.0 => {
            p.typed.pop();
            return true;
        }
        0x30..=0x39 | 0x41..=0x46 => key as u8 as char,
        0x60..=0x69 => (key as u8 - 0x30) as char, // the number pad
        _ => return false,
    };
    p.typed.push(ch);
    if p.typed.len() == 6 {
        let col = u32::from_str_radix(&p.typed, 16).unwrap_or(0);
        p.typed.clear();
        p.hsv = hsv_of(col);
        use_own(e, col);
    }
    true
}

/// The image pixel under the mouse, if it is on the image.
fn pixel_at(e: &Ed, w: i32, h: i32, x: i32, y: i32) -> Option<(i32, i32)> {
    let (vr, k) = view(e, w, h);
    let p = (((x - vr.l) as f32 + 0.5) / k, ((y - vr.t) as f32 + 0.5) / k);
    let p = (p.0.floor() as i32, p.1.floor() as i32);
    (within(&area(w, h, e.scale), x, y) && within(&full(&e.img), p.0, p.1)).then_some(p)
}

/// The colour of an image pixel; none where the picture is see-through.
fn color_at(img: &Img, (x, y): (i32, i32)) -> Option<Col> {
    if !within(&full(img), x, y) {
        return None;
    }
    let p = img.px[(y * img.w + x) as usize];
    (p >> 24 >= 128).then_some(p & 0xFF_FFFF)
}

/// The dropper was clicked at (x, y): beside the picture it stays in hand.
fn drop_at(e: &mut Ed, w: i32, h: i32, x: i32, y: i32) {
    if let Some(col) = pixel_at(e, w, h, x, y).and_then(|p| color_at(&e.img, p)) {
        e.dropper = false;
        use_own(e, col);
    }
}

fn code(col: Col) -> String {
    format!("#{:06X}", col & 0xFF_FFFF)
}

/// All the hues around the middle of `r`, with round corners.
fn rainbow(cv: &crate::canvas::Canvas, r: R, rad: f32) {
    let (cx, cy) = ((r.l + r.r) as f32 / 2.0, (r.t + r.b) as f32 / 2.0);
    let (hw, hh) = (r.w() as f32 / 2.0 - rad, r.h() as f32 / 2.0 - rad);
    for y in r.t..r.b {
        for x in r.l..r.r {
            let (dx, dy) = (x as f32 + 0.5 - cx, y as f32 + 0.5 - cy);
            let out = (dx.abs() - hw).max(0.0).hypot((dy.abs() - hh).max(0.0)) - rad;
            let h = dy.atan2(dx) / std::f32::consts::TAU;
            cv.blend(x, y, of_hsv((h.rem_euclid(1.0), 0.85, 1.0)), (0.5 - out).clamp(0.0, 1.0));
        }
    }
}

unsafe fn draw_picker(e: &Ed, p: &Picker, w: i32, h: i32, back: &Back) {
    let s = e.scale;
    let sf = s as f32;
    let cv = back.canvas();
    let [all, square, hue, row] = picker_parts(w, h, s);
    let col = ink(e);
    let m = (sf.round() as i32).max(1);
    cv.rrect(all, 8.0 * sf, EDGE, 1.0);
    cv.rrect(R { l: all.l + m, t: all.t + m, r: all.r - m, b: all.b - m }, 8.0 * sf - m as f32, BG, 1.0);
    let part = |v: i32, lo: i32, hi: i32| (v - lo) as f32 / (hi - 1 - lo) as f32;
    for y in square.t..square.b {
        for x in square.l..square.r {
            cv.blend(x, y, of_hsv((p.hsv.0, part(x, square.l, square.r), 1.0 - part(y, square.t, square.b))), 1.0);
        }
    }
    for x in hue.l..hue.r {
        cv.fill(R { l: x, r: x + 1, ..hue }, of_hsv((part(x, hue.l, hue.r), 1.0, 1.0)));
    }
    let knob = |x: f32, y: f32, col: Col| {
        cv.disc(x, y, 8.0 * sf, c(0, 0, 0), 0.6);
        cv.disc(x, y, 7.0 * sf, c(255, 255, 255), 1.0);
        cv.disc(x, y, 5.0 * sf, col, 1.0);
    };
    knob(lerp(square.l as f32, square.r as f32, p.hsv.1), lerp(square.b as f32, square.t as f32, p.hsv.2), col);
    knob(lerp(hue.l as f32, hue.r as f32, p.hsv.0), (hue.t + hue.b) as f32 / 2.0, of_hsv((p.hsv.0, 1.0, 1.0)));
    let sw = R { r: row.l + row.h(), ..row };
    cv.rrect(sw, 5.0 * sf, c(120, 120, 120), 1.0);
    cv.rrect(R { l: sw.l + m, t: sw.t + m, r: sw.r - m, b: sw.b - m }, 5.0 * sf - m as f32, col, 1.0);
    let field = R { l: sw.r + (8.0 * s) as i32, r: sw.r + (92.0 * s) as i32, ..row };
    cv.rrect(field, 5.0 * sf, WELL, 1.0);
    let left = DT_LEFT | DT_VCENTER | DT_SINGLELINE;
    let txt = if p.typed.is_empty() { code(col) } else { format!("#{}|", p.typed) };
    text(back.dc, e.font, &txt, R { l: field.l + (10.0 * s) as i32, ..field }, TEXT, left);
    text(back.dc, e.font_small, "or type a code", R { l: field.r + (8.0 * s) as i32, r: all.r, ..row }, DIM, left);
}

/// The pixels around the mouse, big, with the one a click takes in the middle.
unsafe fn draw_loupe(e: &Ed, w: i32, h: i32, (x, y): (i32, i32), back: &Back) {
    const N: i32 = 11;
    let Some(p) = pixel_at(e, w, h, x, y) else { return };
    let s = e.scale;
    let sf = s as f32;
    let cv = back.canvas();
    let cell = (9.0 * s).round() as i32;
    let (m, side, foot) = ((2.0 * s).round() as i32, N * cell, (26.0 * s) as i32);
    let (bw, bh) = (side + 2 * m, side + 2 * m + foot);
    let off = (18.0 * s) as i32;
    // below right of the mouse, or on the other side where there is no room
    let a = area(w, h, s);
    let l = if x + off + bw <= a.r { x + off } else { x - off - bw };
    let t = if y + off + bh <= a.b { y + off } else { y - off - bh };
    cv.rrect(R { l, t, r: l + bw, b: t + bh }, 6.0 * sf, EDGE, 1.0);
    cv.rrect(R { l: l + 1, t: t + 1, r: l + bw - 1, b: t + bh - 1 }, 6.0 * sf - 1.0, BG, 1.0);
    for j in 0..N {
        for i in 0..N {
            let col = color_at(&e.img, (p.0 + i - N / 2, p.1 + j - N / 2)).unwrap_or(WELL);
            let (cl, ct) = (l + m + i * cell, t + m + j * cell);
            cv.fill(R { l: cl, t: ct, r: cl + cell, b: ct + cell }, col);
        }
    }
    let (cl, ct) = (l + m + N / 2 * cell, t + m + N / 2 * cell);
    for (g, col) in [(2, c(0, 0, 0)), (1, c(255, 255, 255))] {
        let r = R { l: cl - g, t: ct - g, r: cl + cell + g, b: ct + cell + g };
        for side in [R { b: r.t + 1, ..r }, R { t: r.b - 1, ..r }, R { r: r.l + 1, ..r }, R { l: r.r - 1, ..r }] {
            cv.fill(side, col);
        }
    }
    let col = color_at(&e.img, p);
    let foot = R { l: l + m, t: t + 2 * m + side, r: l + bw - m, b: t + bh - m };
    let txt = col.map_or("see-through".into(), code);
    let sw = (14.0 * s) as i32;
    if let Some(col) = col {
        let ty = (foot.t + foot.b - sw) / 2;
        let r = R { l: foot.l + (6.0 * s) as i32, t: ty, r: foot.l + (6.0 * s) as i32 + sw, b: ty + sw };
        cv.rrect(r, 3.0 * sf, c(120, 120, 120), 1.0);
        cv.rrect(R { l: r.l + 1, t: r.t + 1, r: r.r - 1, b: r.b - 1 }, 3.0 * sf - 1.0, col, 1.0);
    }
    text(back.dc, e.font_small, &txt, R { l: foot.l + if col.is_some() { (26.0 * s) as i32 } else { (6.0 * s) as i32 }, ..foot }, TEXT, DT_LEFT | DT_VCENTER | DT_SINGLELINE);
}

// ---------- drawing into the image ----------

fn over(dst: u32, col: Col, a: f32) -> u32 {
    let da = (dst >> 24) as f32 / 255.0;
    let oa = a + da * (1.0 - a);
    if oa <= 0.0 {
        return 0;
    }
    let ch = |sh: u32| {
        let s = ((col >> sh) & 255) as f32;
        let d = ((dst >> sh) & 255) as f32;
        (((s * a + d * da * (1.0 - a)) / oa).round() as u32).min(255) << sh
    };
    ((oa * 255.0).round() as u32) << 24 | ch(16) | ch(8) | ch(0)
}

/// How much strokes of radius `r` along the segments cover each pixel of the image, antialiased:
/// the part of the image they are in, and 0..1 for every pixel there.
fn cover(img: &Img, segs: &[((f32, f32), (f32, f32))], r: f32) -> Option<(R, Vec<f32>)> {
    if segs.is_empty() {
        return None;
    }
    let (mut x0, mut y0, mut x1, mut y1) = (f32::MAX, f32::MAX, f32::MIN, f32::MIN);
    for (a, b) in segs {
        x0 = x0.min(a.0).min(b.0);
        y0 = y0.min(a.1).min(b.1);
        x1 = x1.max(a.0).max(b.0);
        y1 = y1.max(a.1).max(b.1);
    }
    let l = ((x0 - r - 1.0).floor() as i32).max(0);
    let t = ((y0 - r - 1.0).floor() as i32).max(0);
    let rr = ((x1 + r + 1.0).ceil() as i32).min(img.w);
    let bb = ((y1 + r + 1.0).ceil() as i32).min(img.h);
    if rr <= l || bb <= t {
        return None;
    }
    let bw = (rr - l) as usize;
    let mut cov = vec![0f32; bw * (bb - t) as usize];
    for (a, b) in segs {
        let (dx, dy) = (b.0 - a.0, b.1 - a.1);
        let len2 = dx * dx + dy * dy;
        let sl = ((a.0.min(b.0) - r - 1.0).floor() as i32).max(l);
        let st = ((a.1.min(b.1) - r - 1.0).floor() as i32).max(t);
        let sr = ((a.0.max(b.0) + r + 1.0).ceil() as i32).min(rr);
        let sb = ((a.1.max(b.1) + r + 1.0).ceil() as i32).min(bb);
        for y in st..sb {
            for x in sl..sr {
                let (px, py) = (x as f32 + 0.5, y as f32 + 0.5);
                let u = if len2 > 0.0 { (((px - a.0) * dx + (py - a.1) * dy) / len2).clamp(0.0, 1.0) } else { 0.0 };
                let (qx, qy) = (a.0 + u * dx - px, a.1 + u * dy - py);
                let d = (qx * qx + qy * qy).sqrt();
                let cv = (r + 0.5 - d).clamp(0.0, 1.0);
                let i = (y - t) as usize * bw + (x - l) as usize;
                if cv > cov[i] {
                    cov[i] = cv;
                }
            }
        }
    }
    Some((R { l, t, r: rr, b: bb }, cov))
}

/// Strokes in a colour, each pixel covered once (no darker joints where segments overlap).
fn stroke(img: &mut Img, segs: &[((f32, f32), (f32, f32))], r: f32, col: Col) {
    let Some((b, cov)) = cover(img, segs, r) else { return };
    for (n, a) in cov.into_iter().enumerate().filter(|(_, a)| *a > 0.0) {
        let i = ((b.t + n as i32 / b.w()) * img.w + b.l + n as i32 % b.w()) as usize;
        img.px[i] = over(img.px[i], col, a);
    }
}

/// `a` of the way from one colour to another, see-through ones included.
fn mix(from: u32, to: u32, a: f32) -> u32 {
    if a >= 1.0 || from == to {
        return to;
    }
    let (fa, ta) = ((from >> 24) as f32 * (1.0 - a), (to >> 24) as f32 * a);
    if fa + ta <= 0.0 {
        return 0;
    }
    let ch = |sh: u32| ((((from >> sh) & 255) as f32 * fa + ((to >> sh) & 255) as f32 * ta) / (fa + ta)).round().min(255.0) as u32;
    ((fa + ta).round() as u32) << 24 | ch(16) << 16 | ch(8) << 8 | ch(0)
}

/// Bring `clean` back along the segments. False when there was nothing to erase.
fn erase(img: &mut Img, clean: &Img, segs: &[((f32, f32), (f32, f32))], r: f32) -> bool {
    let Some((b, cov)) = cover(img, segs, r) else { return false };
    let mut changed = false;
    for (n, a) in cov.into_iter().enumerate().filter(|(_, a)| *a > 0.0) {
        let i = ((b.t + n as i32 / b.w()) * img.w + b.l + n as i32 % b.w()) as usize;
        let p = mix(img.px[i], clean.px[i], a);
        changed |= p != img.px[i];
        img.px[i] = p;
    }
    changed
}

fn pixelate(img: &mut Img, r: R, block: i32) {
    let r = R { l: r.l.max(0), t: r.t.max(0), r: r.r.min(img.w), b: r.b.min(img.h) };
    let mut by = r.t;
    while by < r.b {
        let mut bx = r.l;
        while bx < r.r {
            let (ex, ey) = ((bx + block).min(r.r), (by + block).min(r.b));
            let mut s = [0u64; 4];
            let mut n = 0u64;
            for y in by..ey {
                for x in bx..ex {
                    let p = img.px[(y * img.w + x) as usize];
                    for (k, sh) in [24u32, 16, 8, 0].iter().enumerate() {
                        s[k] += ((p >> sh) & 255) as u64;
                    }
                    n += 1;
                }
            }
            let avg = ((s[0] / n) as u32) << 24 | ((s[1] / n) as u32) << 16 | ((s[2] / n) as u32) << 8 | (s[3] / n) as u32;
            for y in by..ey {
                for x in bx..ex {
                    img.px[(y * img.w + x) as usize] = avg;
                }
            }
            bx += block;
        }
        by += block;
    }
}

/// `pixelate` for a picture that is shown turned: `r` and its blocks are as they are seen, `img` is
/// the upright one.
fn pixelate_turned(img: &mut Img, t: &Turn, r: R, block: i32) {
    let r = cut(r, R { l: 0, t: 0, r: t.bw, b: t.bh });
    if r.w() <= 0 || r.h() <= 0 {
        return;
    }
    let cols = (r.w() - 1) / block + 1;
    let mut sums = vec![[0u64; 5]; (cols * ((r.h() - 1) / block + 1)) as usize];
    let corners = [(r.l, r.t), (r.r, r.t), (r.l, r.b), (r.r, r.b)].map(|p| t.off((p.0 as f32, p.1 as f32)));
    let ends = |f: fn(&(f32, f32)) -> f32, max: i32| {
        let (lo, hi) = corners.iter().map(f).fold((f32::MAX, f32::MIN), |m, v| (m.0.min(v), m.1.max(v)));
        ((lo.floor() as i32 - 1).max(0), (hi.ceil() as i32 + 1).min(max))
    };
    let (xs, ys) = (ends(|p| p.0, img.w), ends(|p| p.1, img.h));
    let mut cells = Vec::new();
    for y in ys.0..ys.1 {
        for x in xs.0..xs.1 {
            let p = t.on((x as f32 + 0.5, y as f32 + 0.5));
            let (px, py) = (p.0.floor() as i32, p.1.floor() as i32);
            if within(&r, px, py) {
                let i = (y * img.w + x) as usize;
                let cell = ((py - r.t) / block * cols + (px - r.l) / block) as usize;
                let v = img.px[i];
                for (k, sh) in [24u32, 16, 8, 0].into_iter().enumerate() {
                    sums[cell][k] += ((v >> sh) & 255) as u64;
                }
                sums[cell][4] += 1;
                cells.push((i, cell));
            }
        }
    }
    for (i, cell) in cells {
        let s = &sums[cell];
        img.px[i] = [24u32, 16, 8, 0].into_iter().enumerate().map(|(k, sh)| ((s[k] / s[4]) as u32) << sh).sum();
    }
}

fn crop(img: &Img, r: R) -> Option<Img> {
    let r = R { l: r.l.max(0), t: r.t.max(0), r: r.r.min(img.w), b: r.b.min(img.h) };
    if r.w() < 2 || r.h() < 2 {
        return None;
    }
    let mut px = Vec::with_capacity((r.w() * r.h()) as usize);
    for y in r.t..r.b {
        px.extend_from_slice(&img.px[(y * img.w + r.l) as usize..(y * img.w + r.r) as usize]);
    }
    Some(Img { px, w: r.w(), h: r.h() })
}

fn rotate(img: &Img) -> Img {
    // a quarter turn clockwise: (x, y) -> (h - 1 - y, x)
    let (w, h) = (img.w, img.h);
    let mut px = vec![0u32; (w * h) as usize];
    for y in 0..h {
        for x in 0..w {
            px[(x * h + (h - 1 - y)) as usize] = img.px[(y * w + x) as usize];
        }
    }
    Img { px, w: h, h: w }
}

/// The part `vis` of the image drawn over the rectangle `vr`: averaged when that is smaller than
/// the image, sharp pixels (with smooth seams at uneven scales) when it is bigger.
fn shown(img: &Img, vr: R, vis: R) -> Vec<u32> {
    let (dw, dh) = (vis.w().max(0), vis.h().max(0));
    let mut out = vec![0u32; (dw * dh) as usize];
    let (fx, fy) = (img.w as f32 / vr.w() as f32, img.h as f32 / vr.h() as f32);
    if fx < 1.0 || fy < 1.0 {
        // a shown pixel covers at most two image pixels each way: which, and how much of the second
        let spans = |from: i32, n: i32, f: f32, max: i32| -> Vec<(i32, i32, f32)> {
            (from..from + n)
                .map(|i| {
                    let (s0, s1) = (i as f32 * f, (i + 1) as f32 * f);
                    let a = (s0 as i32).min(max - 1);
                    let b = (s1 as i32).min(max - 1);
                    (a, b, if b > a { ((s1 - b as f32) / f).clamp(0.0, 1.0) } else { 0.0 })
                })
                .collect()
        };
        let xs = spans(vis.l - vr.l, dw, fx, img.w);
        for (y, (ya, yb, yf)) in spans(vis.t - vr.t, dh, fy, img.h).into_iter().enumerate() {
            for (x, (xa, xb, xf)) in xs.iter().copied().enumerate() {
                let at = |x: i32, y: i32| img.px[(y * img.w + x) as usize];
                out[y * dw as usize + x] = if xf < 0.004 && yf < 0.004 {
                    at(xa, ya)
                } else {
                    let mut s = [0f32; 4];
                    for (p, q) in [(at(xa, ya), (1.0 - xf) * (1.0 - yf)), (at(xb, ya), xf * (1.0 - yf)), (at(xa, yb), (1.0 - xf) * yf), (at(xb, yb), xf * yf)] {
                        let a = (p >> 24) as f32 * q;
                        s[0] += a;
                        for (i, sh) in [16u32, 8, 0].into_iter().enumerate() {
                            s[i + 1] += ((p >> sh) & 255) as f32 * a;
                        }
                    }
                    if s[0] < 0.5 {
                        0
                    } else {
                        let ch = |i: usize| (s[i] / s[0]).round().min(255.0) as u32;
                        (s[0].round().min(255.0) as u32) << 24 | ch(1) << 16 | ch(2) << 8 | ch(3)
                    }
                };
            }
        }
        return out;
    }
    let (ox, oy) = (vis.l - vr.l, vis.t - vr.t);
    for y in 0..dh {
        let y0 = (((y + oy) as f32 * fy) as i32).min(img.h - 1);
        let y1 = (((y + oy + 1) as f32 * fy) as i32).max(y0 + 1).min(img.h);
        for x in 0..dw {
            let x0 = (((x + ox) as f32 * fx) as i32).min(img.w - 1);
            let x1 = (((x + ox + 1) as f32 * fx) as i32).max(x0 + 1).min(img.w);
            // sample at most 4x4 source pixels per shown pixel: enough to keep it smooth
            let sx = ((x1 - x0) / 4).max(1);
            let sy = ((y1 - y0) / 4).max(1);
            let (mut a, mut r, mut g, mut b, mut n) = (0u32, 0u32, 0u32, 0u32, 0u32);
            let mut yy = y0;
            while yy < y1 {
                let mut xx = x0;
                while xx < x1 {
                    let p = img.px[(yy * img.w + xx) as usize];
                    let pa = p >> 24;
                    a += pa;
                    r += ((p >> 16) & 255) * pa;
                    g += ((p >> 8) & 255) * pa;
                    b += (p & 255) * pa;
                    n += 1;
                    xx += sx;
                }
                yy += sy;
            }
            if a > 0 {
                out[(y * dw + x) as usize] = (a / n) << 24 | (r / a) << 16 | (g / a) << 8 | (b / a);
            }
        }
    }
    out
}

/// The light checkerboard behind see-through parts (every colour of it is the same grey).
fn checker(x: i32, y: i32) -> u32 {
    if ((x / 8) + (y / 8)) % 2 == 0 { 0xC8 } else { 0xF0 }
}

/// `shown`, with see-through parts over a light checkerboard that starts at `o`. Around a picture
/// that is turned (`t`) there is none.
fn flat(img: &Img, vr: R, vis: R, o: (i32, i32), t: Option<Turn>) -> Vec<u32> {
    let around = |x: i32, y: i32| t.is_some_and(|t| {
        let k = vr.w() as f32 / t.bw as f32;
        t.depth(((x - vr.l) as f32 / k + 0.5 / k, (y - vr.t) as f32 / k + 0.5 / k)) * k < 1.5
    });
    let mut px = shown(img, vr, vis);
    let dw = vis.w();
    for (i, p) in px.iter_mut().enumerate() {
        let (x, y) = (i as i32 % dw + vis.l - o.0, i as i32 / dw + vis.t - o.1);
        let pa = *p >> 24;
        if pa == 255 {
            *p &= 0x00FF_FFFF;
        } else {
            let chk = if around(x + o.0, y + o.1) { WELL & 255 } else { checker(x, y) };
            let q = *p;
            let mix = |sh: u32| ((((q >> sh) & 255) * pa + chk * (255 - pa)) / 255) << sh;
            *p = mix(16) | mix(8) | mix(0);
        }
    }
    px
}

/// How the shown picture is turned, when it is.
fn tilt(e: &Ed) -> Option<Turn> {
    (e.deg != 0.0).then(|| turn(e))
}

// ---------- the window ----------

/// The size (whole image px) that a slider value gives a kind of tool, and the other way round.
fn px_for(kind: usize, size: f32) -> f32 {
    let (min, max) = RANGES[kind];
    lerp(min, max, size).round()
}
fn slider_for(kind: usize, px: f32) -> f32 {
    let (min, max) = RANGES[kind];
    ((px - min) / (max - min)).clamp(0.0, 1.0)
}

/// The size of the tool in use, in image px: stroke or eraser width, or the pixelate block.
fn width(e: &Ed) -> f32 {
    px_for(e.tool.kind(), e.size)
}

/// The names the drawing tools have in the settings.
const NAMES: [(Tool, &str); 3] = [(Tool::Pen, "pen"), (Tool::Rect, "rect"), (Tool::Line, "line")];

/// What is remembered for the next picture: the last tool that draws, its colour, and the size of
/// each kind of tool in px ("line 1 3 13 22"), and the colour of your own ("... EB463C"). Not that the eraser or pixelate was in use: a new
/// picture has nothing to erase yet.
fn brush(e: &Ed) -> String {
    let mut sizes = e.sizes;
    sizes[e.tool.kind()] = e.size;
    let name = NAMES.iter().find(|n| n.0 == e.shape).map_or("pen", |n| n.1);
    let [a, b, c] = [0, 1, 2].map(|k| px_for(k, sizes[k]));
    let own = e.own.map_or(String::new(), |c| format!(" {:06X}", c & 0xFF_FFFF));
    format!("{name} {} {a} {b} {c}{own}", e.color)
}

/// Go on with a `brush`. What can't be read in it stays as it is.
fn pick_up(e: &mut Ed, s: &str) {
    let mut f = s.split_whitespace();
    if let Some(n) = f.next().and_then(|n| NAMES.iter().find(|x| x.1 == n)) {
        (e.tool, e.shape) = (n.0, n.0);
    }
    let color = f.next().and_then(|c| c.parse().ok());
    for (k, v) in f.by_ref().take(3).enumerate() {
        if let Some(px) = v.parse::<f32>().ok().filter(|v| v.is_finite()) {
            e.sizes[k] = slider_for(k, px);
        }
    }
    if let Some(c) = f.next().filter(|c| c.len() == 6).and_then(|c| u32::from_str_radix(c, 16).ok()) {
        e.own = Some(c);
    }
    if let Some(c) = color.filter(|c| *c < COLORS.len() || (*c == OWN && e.own.is_some())) {
        e.color = c;
    }
    e.size = e.sizes[e.tool.kind()];
}

/// The `brush` from the settings.
pub fn start_with(s: &str) {
    LAST.with(|l| *l.borrow_mut() = s.to_string());
}

/// Keep what was used in this editor for the next one, also after a restart.
fn remember(e: &Ed) {
    let b = brush(e);
    if LAST.with(|l| l.replace(b.clone())) != b {
        crate::config::ini_set("ez_brush", &b);
    }
}

/// The slider value under x.
fn slider_value(e: &Ed, w: i32, h: i32, x: i32) -> f32 {
    let Some(r) = toolbar(w, h, e.scale).into_iter().find(|(_, b)| *b == Btn::Size).map(|(r, _)| r) else { return e.size };
    let pad = 9.0 * e.scale as f32;
    ((x as f32 - r.l as f32 - pad) / (r.w() as f32 - 2.0 * pad)).clamp(0.0, 1.0)
}

/// Where the wheel changes the size: the slider, with the sample and the number beside it.
fn size_area(w: i32, h: i32, s: f64) -> R {
    let r = toolbar(w, h, s).into_iter().find(|(_, b)| *b == Btn::Size).map(|(r, _)| r).unwrap_or_default();
    R { r: r.r + ((SAMPLE + SIZE_TEXT) as f64 * s) as i32, ..r }
}

/// The wheel turned `d` notches on the size: a pixel each, up is bigger.
fn scroll_size(e: &mut Ed, d: f32) {
    let k = e.tool.kind();
    e.size = if d.abs() >= 1.0 {
        slider_for(k, width(e) + d.round())
    } else {
        // a touchpad turns it in small parts, which add up
        (e.size + d / (RANGES[k].1 - RANGES[k].0)).clamp(0.0, 1.0)
    };
}

fn full(img: &Img) -> R {
    R { l: 0, t: 0, r: img.w, b: img.h }
}

fn record(e: &mut Ed, s: Step) {
    e.undo.push(s);
    // keep at most 30 pixel snapshots (crop steps are tiny)
    if e.undo.iter().filter(|s| s.img.is_some()).count() > 30 {
        if let Some(i) = e.undo.iter().position(|s| s.img.is_some()) {
            e.undo.remove(i);
        }
    }
    e.redo.clear();
    e.unsaved = true;
    e.spun = None;
}

/// Change the picture: `f` gets the upright one, its clean one, and how what is seen is turned.
fn edit(e: &mut Ed, f: impl FnOnce(&mut Img, &mut Rc<Img>, &Turn)) {
    let t = turn(e);
    let (img, clean) = match e.up.as_mut() {
        Some(u) => (&mut u.0, &mut u.1),
        None => (&mut e.img, &mut e.clean),
    };
    let old = (img.clone(), clean.clone());
    f(img, clean, &t);
    let s = Step { img: Some(old), deg: e.deg, crop: e.crop, want: e.want };
    record(e, s);
    remake(e);
}

/// Undo/redo: put `s` back, and return what it replaced.
fn swap(e: &mut Ed, s: Step) -> Step {
    let was = Step { img: None, deg: e.deg, crop: e.crop, want: e.want };
    if s.deg != e.deg && e.up.is_none() {
        e.up = Some((e.img.clone(), e.clean.clone()));
    }
    let img = s.img.map(|n| match e.up.as_mut() {
        Some(u) => std::mem::replace(u, n),
        None => (std::mem::replace(&mut e.img, n.0), std::mem::replace(&mut e.clean, n.1)),
    });
    if s.deg != e.deg {
        aim_at(e, s.deg);
    }
    (e.crop, e.want) = (s.crop, s.want);
    if img.is_some() || e.deg != was.deg {
        remake(e);
    }
    e.spun = None;
    Step { img, ..was }
}

/// The picture as it will be kept: the image cut to the crop.
fn output(e: &Ed) -> Img {
    cropped(e, &e.img)
}

/// What is under the drawings in the `output`, when there are any left in it.
fn output_under(e: &Ed, output: &Img) -> Option<Img> {
    Some(cropped(e, &e.clean)).filter(|u| u.px != output.px)
}

fn cropped(e: &Ed, img: &Img) -> Img {
    Some(e.crop).filter(|c| *c != full(img)).and_then(|c| crop(img, c)).unwrap_or_else(|| img.clone())
}

/// Mix `col` over a rectangle of the frame: `a` of 256 parts (0 = darken to black by 256-a).
fn shade(px: &mut [u32], w: i32, h: i32, r: R, col: Col, a: u32) {
    let (l, t, rr, b) = (r.l.max(0), r.t.max(0), r.r.min(w), r.b.min(h));
    if rr <= l || b <= t {
        return;
    }
    let (cr, cg) = (col & 0xFF00FF, col & 0x00FF00);
    let (ka, kb) = if col == 0 { (a, 0) } else { (256 - a.min(256), a.min(256)) };
    for y in t..b {
        let row = &mut px[(y * w + l) as usize..(y * w + rr) as usize];
        for p in row {
            let rb = (((*p & 0xFF00FF) * ka + cr * kb) >> 8) & 0xFF00FF;
            let g = (((*p & 0x00FF00) * ka + cg * kb) >> 8) & 0x00FF00;
            *p = rb | g;
        }
    }
}

/// The same darkening of what is left out of a picture that is turned, but not of what is around it.
fn dim(px: &mut [u32], w: i32, r: R, t: &Turn, vr: R, k: f32) {
    for y in r.t..r.b {
        for x in r.l..r.r {
            let d = t.depth(((x - vr.l) as f32 / k + 0.5 / k, (y - vr.t) as f32 / k + 0.5 / k)) * k + 0.5;
            if d > 0.0 {
                let a = 256 - (154.0 * d.min(1.0)) as u32;
                let p = &mut px[(y * w + x) as usize];
                *p = ((*p & 0xFF00FF) * a >> 8) & 0xFF00FF | ((*p & 0x00FF00) * a >> 8) & 0x00FF00;
            }
        }
    }
}

/// A long stroke drawn as short pieces, so each piece only touches pixels near the line.
fn seg(cv: &crate::canvas::Canvas, p: (f32, f32), q: (f32, f32), lw: f32, col: Col, a: f32) {
    let len = ((q.0 - p.0).powi(2) + (q.1 - p.1).powi(2)).sqrt();
    let n = (len / (3.0 * lw).max(12.0)).ceil().max(1.0) as i32;
    for i in 0..n {
        let (u, v) = (i as f32 / n as f32, (i + 1) as f32 / n as f32);
        cv.line(p.0 + (q.0 - p.0) * u, p.1 + (q.1 - p.1) * u, p.0 + (q.0 - p.0) * v, p.1 + (q.1 - p.1) * v, lw, col, a);
    }
}

/// The crop box on screen.
fn crop_on_screen(e: &Ed, vr: R, k: f32) -> (f32, f32, f32, f32) {
    let f = |v: i32, o: i32| o as f32 + v as f32 * k;
    (f(e.crop.l, vr.l), f(e.crop.t, vr.t), f(e.crop.r, vr.l), f(e.crop.b, vr.t))
}

/// Which part of the crop box is at (x, y): an edge or corner, the inside, or nothing.
fn crop_hit(e: &Ed, vr: R, k: f32, x: i32, y: i32) -> Option<Grab> {
    let (l, t, r, b) = crop_on_screen(e, vr, k);
    let (x, y) = (x as f32, y as f32);
    let d = 10.0 * e.scale as f32;
    if x < l - d || x > r + d || y < t - d || y > b + d {
        return None;
    }
    let g = Grab { l: (x - l).abs() <= d, t: (y - t).abs() <= d, r: (x - r).abs() <= d, b: (y - b).abs() <= d };
    let g = Grab { l: g.l && !(g.r && (x - r).abs() < (x - l).abs()), r: g.r && !(g.l && (x - l).abs() <= (x - r).abs()), t: g.t && !(g.b && (y - b).abs() < (y - t).abs()), b: g.b && !(g.t && (y - t).abs() <= (y - b).abs()) };
    (g.l || g.t || g.r || g.b).then_some(g)
}

fn drag_crop(e: &mut Ed, p: (f32, f32)) {
    let Some(d) = e.crop_drag.as_ref() else { return };
    let (w, h) = (e.img.w, e.img.h);
    let min = 4;
    let s = d.start;
    let (dx, dy) = ((p.0 - d.from.0).round() as i32, (p.1 - d.from.1).round() as i32);
    let n = if d.fresh {
        let (ax, ay) = (d.from.0.round() as i32, d.from.1.round() as i32);
        let (bx, by) = (p.0.round() as i32, p.1.round() as i32);
        R { l: ax.min(bx), t: ay.min(by), r: ax.max(bx).max(ax.min(bx) + 1), b: ay.max(by).max(ay.min(by) + 1) }
    } else if d.grab == MOVE {
        let dx = dx.clamp(-s.l, w - s.r);
        let dy = dy.clamp(-s.t, h - s.b);
        R { l: s.l + dx, t: s.t + dy, r: s.r + dx, b: s.b + dy }
    } else {
        let g = d.grab;
        R {
            l: if g.l { (s.l + dx).clamp(0, s.r - min) } else { s.l },
            t: if g.t { (s.t + dy).clamp(0, s.b - min) } else { s.t },
            r: if g.r { (s.r + dx).clamp(s.l + min, w) } else { s.r },
            b: if g.b { (s.b + dy).clamp(s.t + min, h) } else { s.b },
        }
    };
    e.crop = R { l: n.l.clamp(0, w), t: n.t.clamp(0, h), r: n.r.clamp(0, w), b: n.b.clamp(0, h) };
}

fn end_crop(e: &mut Ed) {
    if let Some(d) = e.crop_drag.take() {
        if e.crop.w() < 4 || e.crop.h() < 4 {
            e.crop = d.start; // a click, not a box
        } else if e.crop != d.start {
            record(e, Step { img: None, deg: e.deg, crop: d.start, want: e.want });
            e.want = want_of(e.crop, &turn(e), e.deg);
        }
    }
}

/// The cursor for a crop grab.
fn grab_cursor(g: Grab) -> PCWSTR {
    match (g.l || g.r, g.t || g.b) {
        _ if g == MOVE => IDC_SIZEALL,
        (true, true) if (g.l && g.t) || (g.r && g.b) => IDC_SIZENWSE,
        (true, true) => IDC_SIZENESW,
        (true, false) => IDC_SIZEWE,
        (false, true) => IDC_SIZENS,
        _ => IDC_ARROW,
    }
}

/// Erase from where the eraser was to `p` (image coordinates), in a w x h window. It goes into the
/// image right away, and only the part of the view it touched is made again.
fn erase_to(e: &mut Ed, w: i32, h: i32, p: (f32, f32)) {
    if e.before.is_none() {
        e.before = Some(e.img.clone());
    }
    let from = e.drag.last().copied().unwrap_or(p);
    e.drag = vec![p];
    if e.up.is_some() {
        e.rubbed.push((from, p));
    }
    let rad = width(e) / 2.0;
    let (vr, k) = view(e, w, h);
    let vis = cut(vr, area(w, h, e.scale));
    if !erase(&mut e.img, &e.clean, &[(from, p)], rad) || e.dirty_disp || e.disp_for != (vr, vis) {
        return; // nothing to show, or all of it is made again anyway
    }
    // (a shown pixel can mix in the image pixels next to it)
    let m = rad + 2.0;
    let at = |v: f32, o: i32| o as f32 + v * k;
    let part = R {
        l: at(from.0.min(p.0) - m, vr.l).floor() as i32 - 1,
        t: at(from.1.min(p.1) - m, vr.t).floor() as i32 - 1,
        r: at(from.0.max(p.0) + m, vr.l).ceil() as i32 + 1,
        b: at(from.1.max(p.1) + m, vr.t).ceil() as i32 + 1,
    };
    let part = cut(part, vis);
    if part.w() <= 0 || part.h() <= 0 {
        return;
    }
    let px = flat(&e.img, vr, part, (vis.l, vis.t), tilt(e));
    let n = part.w() as usize;
    for (y, row) in (part.t..part.b).zip(px.chunks_exact(n)) {
        let i = ((y - vis.t) * vis.w() + part.l - vis.l) as usize;
        e.disp[i..i + n].copy_from_slice(row);
        if e.base.len() == (w * h) as usize {
            let i = (y * w + part.l) as usize;
            e.base[i..i + n].copy_from_slice(row);
        }
    }
}

fn commit_drag(e: &mut Ed) {
    let pts = std::mem::take(&mut e.drag);
    let rubbed = std::mem::take(&mut e.rubbed);
    let rad = width(e) / 2.0;
    if let Some(old) = e.before.take() {
        if old.px == e.img.px {
        } else if e.up.is_some() {
            // the same again on the upright one
            edit(e, |img, clean, t| {
                let segs: Vec<_> = rubbed.iter().map(|s| (t.off(s.0), t.off(s.1))).collect();
                erase(img, clean, &segs, rad);
            });
        } else {
            let s = Step { img: Some((old, e.clean.clone())), deg: e.deg, crop: e.crop, want: e.want };
            record(e, s);
        }
        return;
    }
    if pts.len() < 2 {
        return;
    }
    let (a, b) = (pts[0], *pts.last().unwrap());
    let r = R { l: a.0.min(b.0).round() as i32, t: a.1.min(b.1).round() as i32, r: a.0.max(b.0).round() as i32, b: a.1.max(b.1).round() as i32 };
    let col = ink(e);
    let segs: Vec<_> = match e.tool {
        Tool::Erase => return, // (done while dragging)
        Tool::Pixel | Tool::Rect if r.w() < 2 || r.h() < 2 => return,
        Tool::Pixel => {
            let block = width(e) as i32;
            edit(e, |img, clean, t| {
                for i in [img, Rc::make_mut(clean)] {
                    if (t.cos, t.sin) == (1.0, 0.0) {
                        pixelate(i, r, block);
                    } else {
                        pixelate_turned(i, t, r, block);
                    }
                }
            });
            return;
        }
        Tool::Pen => pts.windows(2).map(|w| (w[0], w[1])).collect(),
        Tool::Line => vec![(a, b)],
        Tool::Rect => {
            let (l, t, rr, bb) = (r.l as f32, r.t as f32, r.r as f32, r.b as f32);
            vec![((l, t), (rr, t)), ((rr, t), (rr, bb)), ((rr, bb), (l, bb)), ((l, bb), (l, t))]
        }
    };
    edit(e, |img, _, t| {
        let segs: Vec<_> = segs.iter().map(|s| (t.off(s.0), t.off(s.1))).collect();
        stroke(img, &segs, rad, col);
    });
}

/// Switch to a tool.
fn take(e: &mut Ed, t: Tool) {
    e.sizes[e.tool.kind()] = e.size;
    e.size = e.sizes[t.kind()];
    e.tool = t;
    if t.paints() {
        e.shape = t;
    }
}

/// Put the edited picture in the gallery in place of the one that was opened, and on the
/// clipboard, ready to paste.
unsafe fn save(e: &mut Ed) -> bool {
    end_spin(e);
    if e.id != 0 {
        let o = output(e);
        let bytes = o.bytes();
        let under = output_under(e, &o).map(|u| u.bytes());
        if !ezimage::overwrite(e.id, &bytes, o.w as u32, o.h as u32, under.as_deref()) {
            e.done = Some((Btn::Save, now_ms()));
            return false;
        }
        ezimage::copy_pixels(&bytes, o.w as u32, o.h as u32);
    }
    e.unsaved = false; // (the test picture has no file)
    true
}

unsafe fn press(e: &mut Ed, b: Btn) {
    if e.before.is_some() {
        commit_drag(e); // a key while erasing: that ends there
    }
    end_spin(e);
    // the picker and the dropper are put away by anything that goes on with something else
    if b == Btn::Esc && (e.dropper || e.picker.is_some()) {
        (e.dropper, e.picker) = (false, None);
        return;
    }
    let open = (e.dropper, e.picker.is_some());
    if !matches!(b, Btn::Undo | Btn::Redo | Btn::Copy | Btn::Size) {
        (e.dropper, e.picker) = (false, None);
    }
    match b {
        Btn::Tool(t) => take(e, t),
        Btn::Own if !open.1 => open_picker(e),
        Btn::Own => {}
        Btn::Dropper => e.dropper = !open.0,
        Btn::Color(i) => {
            e.color = i;
            take(e, e.shape);
        }
        Btn::Size => {}
        Btn::Rotate => {
            // the crop box turns with the picture
            let (h, c) = (e.img.h, e.crop);
            spin_at_once(e, e.deg + 90.0);
            e.crop = R { l: h - c.b, t: c.l, r: h - c.t, b: c.r };
        }
        Btn::Undo => {
            if let Some(s) = e.undo.pop() {
                let cur = swap(e, s);
                e.redo.push(cur);
                e.unsaved = true;
            }
        }
        Btn::Redo => {
            if let Some(s) = e.redo.pop() {
                let cur = swap(e, s);
                e.undo.push(cur);
                e.unsaved = true;
            }
        }
        Btn::Copy => {
            let o = output(e);
            ezimage::copy_pixels(&o.bytes(), o.w as u32, o.h as u32);
            e.done = Some((b, now_ms()));
        }
        Btn::Save => {
            if !popfx::closing(e.hwnd) && save(e) {
                popfx::dismiss(e.hwnd);
            }
        }
        Btn::Min | Btn::Max => {} // (the window procedure does these: they move the window)
        Btn::Close => {
            if !popfx::closing(e.hwnd) {
                popfx::dismiss(e.hwnd);
            }
        }
        Btn::Esc => {
            // unsaved edits: the first Esc asks, the second closes
            let armed = e.close_armed.map(|t| now_ms() - t < 2500.0).unwrap_or(false);
            if e.unsaved && !armed {
                e.close_armed = Some(now_ms());
            } else if !popfx::closing(e.hwnd) {
                popfx::dismiss(e.hwnd);
            }
        }
    }
}

unsafe fn paint(e: &mut Ed) {
    if IsIconic(e.hwnd).as_bool() {
        return; // nothing to see, and it has no size now
    }
    let mut rc = RECT::default();
    let _ = GetClientRect(e.hwnd, &mut rc);
    let mut back = render(e, rc.right, rc.bottom);
    popfx::present(e.hwnd, &back, e.scale);
    back.free();
}

/// A few big pixels filling `r`, `bs` across.
fn mosaic(cv: &crate::canvas::Canvas, r: R, bs: i32) {
    let bs = bs.max(1);
    let (mut y, mut j) = (r.t, 0);
    while y < r.b {
        let (mut x, mut i) = (r.l, 0);
        while x < r.r {
            cv.fill(cut(R { l: x, t: y, r: x + bs, b: y + bs }, r), MOSAIC[(j % 4) * 4 + i % 4]);
            x += bs;
            i += 1;
        }
        y += bs;
        j += 1;
    }
}

unsafe fn render(e: &mut Ed, w: i32, h: i32) -> Back {
    let s = e.scale;
    let sf = s as f32;
    let (vr, k) = view(e, w, h);
    let a = area(w, h, s);
    let vis = cut(vr, a);
    if e.dirty_disp || e.disp_for != (vr, vis) {
        e.disp = match &e.spin {
            Some(s) => spinning(&s.small, turn(e), vr, vis, k),
            None => flat(&e.img, vr, vis, (vis.l, vis.t), tilt(e)), // once, not every frame
        };
        e.disp_for = (vr, vis);
        e.dirty_disp = false;
        e.gen += 1;
    }
    let mut back = Back::new(w, h);
    let cv = back.canvas();
    // the image (transparent parts show a light checkerboard)
    let picture = |px: &mut [u32]| {
        let dw = vis.w().max(0) as usize;
        for y in 0..vis.h().max(0) {
            let i = ((vis.t + y) * w + vis.l) as usize;
            let s = y as usize * dw;
            px[i..i + dw].copy_from_slice(&e.disp[s..s + dw]);
        }
    };
    // everything that stays put while dragging is drawn once and kept; a frame is then a copy
    // of it plus the few lines that move (the old way redrew every icon and every shape per pixel
    // on each mouse move)
    let now = now_ms();
    let tb = toolbar(w, h, s);
    let close_armed = e.close_armed.map(|t| now - t < 2500.0).unwrap_or(false);
    let key = {
        use std::hash::{Hash, Hasher};
        let mut hs = std::collections::hash_map::DefaultHasher::new();
        let done = e.done.filter(|(_, t)| now - t < 900.0).map(|(b, _)| b);
        // (while the dial turns it, the picture is not in there: only that is drawn again)
        (w, h, if e.spin.is_some() { None } else { Some(e.gen) }, e.hot, e.tool, (e.color, e.own, e.dropper), e.size.to_bits(), e.slider_drag, done, (close_armed, e.restore.is_some()), e.undo.is_empty(), e.redo.is_empty()).hash(&mut hs);
        hs.finish()
    };
    if key != e.base_key || e.base.len() != (w * h) as usize {
    // a line around the window, so it stands out from whatever dark thing is behind it
    let bw = ((1.5 * sf).round() as i32).max(1);
    cv.fill(R { l: 0, t: 0, r: w, b: h }, EDGE);
    cv.rrect(R { l: bw, t: bw, r: w - bw, b: h - bw }, popfx::RADIUS as f32 * sf - bw as f32, BG, 1.0);
    cv.rrect(a, 6.0 * sf, WELL, 1.0);
    if e.spin.is_none() {
        picture(back.px_mut());
    }
    // toolbar
    for (r, b) in &tb {
        let (cx, cy) = ((r.l + r.r) as f32 / 2.0, (r.t + r.b) as f32 / 2.0);
        let hot = e.hot == Some(*b);
        let isz = 18.0 * sf;
        let rad = 6.0 * sf;
        let sel = match b {
            Btn::Tool(t) => *t == e.tool,
            _ => false,
        };
        match b {
            Btn::Color(i) => {
                // square swatches; every one has a light outline so black shows on the dark bar
                let half = |v: f32| R { l: (cx - v).round() as i32, t: (cy - v).round() as i32, r: (cx + v).round() as i32, b: (cy + v).round() as i32 };
                let on = *i == e.color && e.tool.paints();
                let sz = if on { 8.0 * sf } else if hot { 10.5 * sf } else { 9.5 * sf };
                if on {
                    cv.rrect(half(11.0 * sf), 5.0 * sf, c(255, 255, 255), 1.0);
                    cv.rrect(half(9.0 * sf), 4.0 * sf, BG, 1.0);
                } else {
                    cv.rrect(half(sz), 4.0 * sf, c(120, 120, 120), 1.0);
                }
                cv.rrect(half(if on { sz } else { sz - sf }), 3.0 * sf, COLORS[*i], 1.0);
            }
            Btn::Own => {
                let half = |v: f32| R { l: (cx - v).round() as i32, t: (cy - v).round() as i32, r: (cx + v).round() as i32, b: (cy + v).round() as i32 };
                let on = e.color == OWN && e.tool.paints();
                if on {
                    cv.rrect(half(11.0 * sf), 5.0 * sf, c(255, 255, 255), 1.0);
                    cv.rrect(half(9.0 * sf), 4.0 * sf, BG, 1.0);
                }
                rainbow(&cv, half(if on { 8.0 * sf } else if hot { 10.5 * sf } else { 9.5 * sf }), 4.0 * sf);
                if let Some(col) = e.own {
                    cv.rrect(half(6.5 * sf), 2.5 * sf, BG, 1.0);
                    cv.rrect(half(5.5 * sf), 2.0 * sf, col, 1.0);
                }
            }
            Btn::Dropper => {
                if e.dropper || hot {
                    cv.rrect(*r, 5.0 * sf, c(255, 255, 255), if e.dropper { 0.24 } else { 0.12 });
                }
                cv.path_icon(DROPPER, cx, cy, 16.0 * sf, TEXT, 1.0);
            }
            Btn::Tool(Tool::Pixel) => {
                if sel {
                    cv.rrect(*r, rad, c(255, 255, 255), 1.0);
                    let m = (2.0 * sf).round() as i32;
                    cv.rrect(R { l: r.l + m, t: r.t + m, r: r.r - m, b: r.b - m }, rad - m as f32, BG, 1.0);
                } else if hot {
                    cv.rrect(*r, rad, c(255, 255, 255), 0.12);
                }
                let bs = (6.5 * sf).round() as i32;
                let (l, t) = (cx.round() as i32 - 2 * bs, cy.round() as i32 - 2 * bs);
                mosaic(&cv, R { l, t, r: l + 4 * bs, b: t + 4 * bs }, bs);
            }
            Btn::Size => {
                // a slider: the track, the filled part, the knob, and the size it gives at the end
                let pad = 9.0 * sf;
                let (x0, x1) = (r.l as f32 + pad, r.r as f32 - pad);
                let kx = x0 + (x1 - x0) * e.size;
                let th = 4.0 * sf;
                let track = |a: f32, b: f32| R { l: a.round() as i32, t: (cy - th / 2.0).round() as i32, r: b.round() as i32, b: (cy + th / 2.0).round() as i32 };
                cv.rrect(track(x0, x1), th / 2.0, c(255, 255, 255), 0.18);
                cv.rrect(track(x0, kx), th / 2.0, c(255, 255, 255), 0.85);
                let kr = if hot || e.slider_drag { 7.5 * sf } else { 6.5 * sf };
                cv.disc(kx, cy, kr, c(255, 255, 255), 1.0);
                // the stroke it gives, as big as at 100%, beside the slider: clear of the picture
                // and the crop box
                let sx = r.r as f32 + SAMPLE * sf / 2.0;
                if e.tool == Tool::Pixel {
                    let m = 14.0 * sf;
                    let rr = R { l: (sx - m) as i32, t: (cy - m) as i32, r: (sx + m) as i32, b: (cy + m) as i32 };
                    mosaic(&cv, rr, lerp(3.0 * sf, 14.0 * sf, e.size).round() as i32);
                } else if e.tool == Tool::Erase {
                    // (a real one can be bigger than there is room for)
                    let d = lerp(4.0, 17.0, e.size) * sf;
                    cv.disc(sx, cy, d, TEXT, 1.0);
                    cv.disc(sx, cy, d - 1.5 * sf, BG, 1.0);
                } else {
                    let d = width(e) / 2.0;
                    cv.disc(sx, cy, d + sf, c(120, 120, 120), 1.0);
                    cv.disc(sx, cy, d, ink(e), 1.0);
                }
                let l = r.r + (SAMPLE * sf) as i32;
                text(back.dc, e.font_small, &format!("{} px", width(e)), R { l, t: r.t, r: l + (SIZE_TEXT * sf) as i32, b: r.b }, TEXT, DT_CENTER | DT_VCENTER | DT_SINGLELINE);
            }
            Btn::Min | Btn::Max | Btn::Close => {
                if hot {
                    let (col, al) = if *b == Btn::Close { (RED, 1.0) } else { (c(255, 255, 255), 0.12) };
                    cv.rrect(*r, 0.0, col, al); // (the window's round corner cuts it)
                }
                let icon = match b {
                    Btn::Min => MIN,
                    Btn::Max if e.restore.is_some() => RESTORE,
                    Btn::Max => MAX,
                    _ => CLOSE,
                };
                cv.path_icon(icon, cx, cy, 16.0 * sf, TEXT, 1.0);
            }
            _ => {
                if *b == Btn::Save {
                    cv.rrect(*r, rad, c(255, 255, 255), if hot { 0.24 } else { 0.14 });
                } else if sel {
                    cv.rrect(*r, rad, c(255, 255, 255), 0.16);
                } else if hot {
                    cv.rrect(*r, rad, c(255, 255, 255), 0.08);
                }
                let off = match b {
                    Btn::Undo => e.undo.is_empty(),
                    Btn::Redo => e.redo.is_empty(),
                    _ => false,
                };
                let icon = match b {
                    Btn::Tool(Tool::Pen) => PEN,
                    Btn::Tool(Tool::Rect) => RECT_I,
                    Btn::Tool(Tool::Line) => LINE_I,
                    Btn::Tool(Tool::Erase) => ERASER,
                    Btn::Rotate => ROTATE,
                    Btn::Undo => UNDO,
                    Btn::Redo => REDO,
                    _ => SAVE,
                };
                cv.path_icon(icon, cx, cy, isz, if off { c(100, 100, 100) } else { TEXT }, 1.0);
            }
        }
    }
        e.base.clear();
        e.base.extend_from_slice(back.px());
        e.base_key = key;
    } else {
        back.px_mut().copy_from_slice(&e.base);
    }
    if e.spin.is_some() {
        picture(back.px_mut());
    }
    // what is being dragged
    if e.drag.len() >= 2 {
        let to = |p: (f32, f32)| (vr.l as f32 + p.0 * k, vr.t as f32 + p.1 * k);
        let col = ink(e);
        let lw = width(e) * k;
        let (a0, b0) = (to(e.drag[0]), to(*e.drag.last().unwrap()));
        let (l, t, r, b) = (a0.0.min(b0.0), a0.1.min(b0.1), a0.0.max(b0.0), a0.1.max(b0.1));
        match e.tool {
            Tool::Pen => {
                for wnd in e.drag.windows(2) {
                    let (p, q) = (to(wnd[0]), to(wnd[1]));
                    cv.line(p.0, p.1, q.0, q.1, lw, col, 1.0);
                }
            }
            Tool::Line => seg(&cv, a0, b0, lw, col, 1.0),
            Tool::Erase => {} // (already in the image)
            Tool::Rect => {
                for (p, q) in [((l, t), (r, t)), ((r, t), (r, b)), ((r, b), (l, b)), ((l, b), (l, t))] {
                    seg(&cv, p, q, lw, col, 1.0);
                }
            }
            Tool::Pixel => {
                cv.rrect(R { l: l as i32, t: t as i32, r: r as i32, b: b as i32 }, 0.0, c(255, 255, 255), 0.15);
                for (p, q) in [((l, t), (r, t)), ((r, t), (r, b)), ((r, b), (l, b)), ((l, b), (l, t))] {
                    cv.line(p.0, p.1, q.0, q.1, 1.5 * sf, c(255, 255, 255), 0.95);
                }
            }
            }
        // only what lands on the picture stays: everything around it is put back
        let px = back.px_mut();
        for y in 0..h {
            let row = (y * w) as usize..((y + 1) * w) as usize;
            let (l, r) = if y >= vis.t && y < vis.b { (vis.l.max(0) as usize, vis.r.max(vis.l).max(0) as usize) } else { (0, 0) };
            let (dst, src) = (&mut px[row.clone()], &e.base[row]);
            dst[..l].copy_from_slice(&src[..l]);
            dst[r..].copy_from_slice(&src[r..]);
        }
    }
    // the crop: what is left out goes dark, and the box has handles on its corners and edges.
    // All straight, so it is plain rectangle fills: cheap enough for every mouse move
    {
        let (l, t, r, b) = crop_on_screen(e, vr, k);
        let (li, ti, ri, bi) = (l.round() as i32, t.round() as i32, r.round() as i32, b.round() as i32);
        let px = back.px_mut();
        for rr in [R { l: vr.l, t: vr.t, r: vr.r, b: ti }, R { l: vr.l, t: bi, r: vr.r, b: vr.b }, R { l: vr.l, t: ti, r: li, b: bi }, R { l: ri, t: ti, r: vr.r, b: bi }] {
            match e.deg != 0.0 {
                false => shade(px, w, h, cut(rr, a), 0, 102), // 40% of the colour left
                true => dim(px, w, cut(rr, a), &turn(e), vr, k),
            }
        }
        let white = c(255, 255, 255);
        if e.crop_drag.is_some() {
            // thirds, while the box is being sized
            for i in 1..3 {
                let fx = li + (ri - li) * i / 3;
                let fy = ti + (bi - ti) * i / 3;
                shade(px, w, h, cut(R { l: fx, t: ti, r: fx + 1, b: bi }, a), white, 90);
                shade(px, w, h, cut(R { l: li, t: fy, r: ri, b: fy + 1 }, a), white, 90);
            }
        }
        let bw = ((1.5 * sf).round() as i32).max(1);
        for rr in [R { l: li, t: ti, r: ri, b: ti + bw }, R { l: li, t: bi - bw, r: ri, b: bi }, R { l: li, t: ti, r: li + bw, b: bi }, R { l: ri - bw, t: ti, r: ri, b: bi }] {
            shade(px, w, h, cut(rr, a), white, 245);
        }
        // corner brackets and edge bars, inside the box so they never leave the image
        let (hl, hw) = ((16.0 * sf) as i32, ((4.0 * sf).round() as i32).max(2));
        let mut bars = vec![
            R { l: li, t: ti, r: li + hl, b: ti + hw },
            R { l: li, t: ti, r: li + hw, b: ti + hl },
            R { l: ri - hl, t: ti, r: ri, b: ti + hw },
            R { l: ri - hw, t: ti, r: ri, b: ti + hl },
            R { l: li, t: bi - hw, r: li + hl, b: bi },
            R { l: li, t: bi - hl, r: li + hw, b: bi },
            R { l: ri - hl, t: bi - hw, r: ri, b: bi },
            R { l: ri - hw, t: bi - hl, r: ri, b: bi },
        ];
        let (mx, my) = ((li + ri) / 2, (ti + bi) / 2);
        if ri - li > 4 * hl {
            bars.push(R { l: mx - hl / 2, t: ti, r: mx + hl / 2, b: ti + hw });
            bars.push(R { l: mx - hl / 2, t: bi - hw, r: mx + hl / 2, b: bi });
        }
        if bi - ti > 4 * hl {
            bars.push(R { l: li, t: my - hl / 2, r: li + hw, b: my + hl / 2 });
            bars.push(R { l: ri - hw, t: my - hl / 2, r: ri, b: my + hl / 2 });
        }
        for rr in bars {
            shade(px, w, h, cut(rr, a), white, 256);
        }
    }
    let dial = dial(e, w, h);
    if let Some(d) = &dial {
        draw_dial(e, d, &back);
    }
    // the eraser: a ring as big as what it takes away, dark and light so it shows on anything
    if let Some((x, y)) = e.mouse.filter(|m| e.tool == Tool::Erase && !e.dropper && !on_picker(e, w, h, m.0, m.1) && e.crop_drag.is_none() && e.pan.is_none() && e.spin.is_none() && within(&a, m.0, m.1) && (!e.drag.is_empty() || !on_dial(e, dial.as_ref(), m.0, m.1))) {
        let r = (width(e) / 2.0 * k).max(2.0 * sf);
        let n = (r as i32).clamp(24, 160);
        let at = |i: i32| {
            let t = i as f32 / n as f32 * std::f32::consts::TAU;
            (x as f32 + r * t.cos(), y as f32 + r * t.sin())
        };
        for (lw, col) in [(3.0 * sf, c(0, 0, 0)), (1.5 * sf, c(255, 255, 255))] {
            for (p, q) in (0..n).map(|i| (at(i), at(i + 1))) {
                if [p, q].iter().all(|p| within(&a, p.0 as i32, p.1 as i32)) {
                    cv.line(p.0, p.1, q.0, q.1, lw, col, 1.0);
                }
            }
        }
    }
    // the image's size and zoom, or what just happened
    let done = e.done.filter(|(_, t)| now - t < 900.0).map(|(b, _)| b);
    let msg = if close_armed {
        "Not saved: Esc again to discard".to_string()
    } else if done == Some(Btn::Save) {
        "Could not save".to_string()
    } else if done == Some(Btn::Copy) {
        "Copied".to_string()
    } else { format!("{} × {}  ·  {}%", e.crop.w(), e.crop.h(), (k * 100.0).round()) };
    let last_tool = tb.iter().filter(|(_, b)| *b == Btn::Size).map(|(r, _)| r.r).max().unwrap_or(0);
    let first_right = tb.iter().filter(|(_, b)| *b == Btn::Save).map(|(r, _)| r.l).next().unwrap_or(w);
    let tr = tb.first().map(|(r, _)| *r).unwrap_or_default();
    text(back.dc, e.font_small, &msg, R { l: last_tool + ((SAMPLE + SIZE_TEXT) as f64 * s) as i32, t: tr.t, r: first_right - (8.0 * s) as i32, b: tr.b }, if close_armed || done == Some(Btn::Save) { RED } else { DIM }, DT_CENTER | DT_VCENTER | DT_SINGLELINE | DT_END_ELLIPSIS);
    if let Some(p) = &e.picker {
        draw_picker(e, p, w, h, &back);
    }
    if let Some(m) = e.mouse.filter(|_| e.dropper && e.pan.is_none()) {
        draw_loupe(e, w, h, m, &back);
    }
    back
}

/// (x, y) turns the dial, or puts it back at 0.
fn on_dial(e: &Ed, d: Option<&Dial>, x: i32, y: i32) -> bool {
    d.is_some_and(|d| d.hit(x, y, e.scale) || (e.deg != 0.0 && within(&d.label(e.scale), x, y)))
}

/// Width of the stroke sample beside the size slider (dip).
const SAMPLE: f32 = 40.0;
/// Width of the size in px next to that ("28 px").
const SIZE_TEXT: f32 = 44.0;
const EDGE: Col = c(105, 105, 105);

fn lerp(a: f32, b: f32, t: f32) -> f32 {
    a + (b - a) * t
}

unsafe fn kick(hwnd: HWND) {
    let _ = InvalidateRect(Some(hwnd), None, false);
}

unsafe extern "system" fn ed_proc(hwnd: HWND, msg: u32, wp: WPARAM, lp: LPARAM) -> LRESULT {
    let xy = |lp: LPARAM| ((lp.0 & 0xffff) as i16 as i32, ((lp.0 >> 16) & 0xffff) as i16 as i32);
    let size = || {
        let mut rc = RECT::default();
        let _ = GetClientRect(hwnd, &mut rc);
        (rc.right, rc.bottom)
    };
    match msg {
        WM_PAINT => {
            let mut ps = PAINTSTRUCT::default();
            let _ = BeginPaint(hwnd, &mut ps);
            let _ = EndPaint(hwnd, &ps);
            ED.with(|e| {
                if let Ok(mut b) = e.try_borrow_mut() {
                    if let Some(e) = b.as_mut().filter(|e| e.hwnd == hwnd) {
                        paint(e);
                    }
                }
            });
            LRESULT(0)
        }
        WM_NCHITTEST => {
            // the toolbar's empty space moves the window
            let r = DefWindowProcW(hwnd, msg, wp, lp);
            if r.0 as u32 != HTCLIENT {
                return r;
            }
            let mut p = POINT { x: (lp.0 & 0xffff) as i16 as i32, y: ((lp.0 >> 16) & 0xffff) as i16 as i32 };
            let _ = ScreenToClient(hwnd, &mut p);
            let (w, h) = size();
            let on_bg = ED.with(|e| {
                e.borrow().as_ref().map(|e| {
                    let a = area(w, h, e.scale);
                    let in_canvas = p.x >= a.l && p.x < a.r && p.y >= a.t && p.y < a.b;
                    !in_canvas && !toolbar(w, h, e.scale).iter().any(|(r, _)| p.x >= r.l && p.x < r.r && p.y >= r.t && p.y < r.b)
                })
            });
            if on_bg == Some(true) {
                return LRESULT(HTCAPTION as isize);
            }
            r
        }
        WM_MOVE | WM_SIZE if IsIconic(hwnd).as_bool() => LRESULT(0),
        WM_SIZE => {
            if wp.0 as u32 == SIZE_MAXIMIZED {
                // the taskbar's menu: maximise it our way, which leaves the taskbar visible
                let _ = ShowWindow(hwnd, SW_RESTORE);
                if ED.with(|e| e.try_borrow().is_ok_and(|e| e.as_ref().is_some_and(|e| e.restore.is_none()))) {
                    toggle_max(hwnd);
                }
            }
            kick(hwnd);
            LRESULT(0)
        }
        WM_NCLBUTTONDBLCLK if wp.0 as u32 == HTCAPTION => {
            toggle_max(hwnd);
            LRESULT(0)
        }
        WM_MOVE => {
            let mut wr = RECT::default();
            let _ = GetWindowRect(hwnd, &mut wr);
            popfx::moved(hwnd, (wr.left, wr.top));
            LRESULT(0)
        }
        WM_TIMER if wp.0 == 1 => {
            // ticks fade back (the "saved" label, the armed close button)
            let keep = ED.with(|e| {
                e.borrow().as_ref().map(|e| {
                    let now = now_ms();
                    e.done.map(|(_, t)| now - t < 1000.0).unwrap_or(false) || e.close_armed.map(|t| now - t < 2600.0).unwrap_or(false)
                })
            });
            kick(hwnd);
            if keep != Some(true) {
                let _ = KillTimer(Some(hwnd), 1);
            }
            LRESULT(0)
        }
        WM_MOUSEMOVE => {
            let (x, y) = xy(lp);
            let (w, h) = size();
            ED.with(|e| {
                if let Some(e) = e.borrow_mut().as_mut() {
                    if !e.tracking {
                        let mut tme = TRACKMOUSEEVENT { cbSize: std::mem::size_of::<TRACKMOUSEEVENT>() as u32, dwFlags: TME_LEAVE, hwndTrack: hwnd, dwHoverTime: 0 };
                        let _ = TrackMouseEvent(&mut tme);
                        e.tracking = true;
                    }
                    e.mouse = Some((x, y));
                    e.hot = toolbar(w, h, e.scale).iter().find(|(r, _)| x >= r.l && x < r.r && y >= r.t && y < r.b).map(|(_, b)| *b);
                    if e.crop_drag.is_some() {
                        let (vr, k) = view(e, w, h);
                        let p = ((x - vr.l) as f32 / k, (y - vr.t) as f32 / k);
                        drag_crop(e, (p.0.clamp(0.0, e.img.w as f32), p.1.clamp(0.0, e.img.h as f32)));
                    }
                    if e.slider_drag {
                        e.size = slider_value(e, w, h, x);
                    }
                    drag_picker(e, w, h, x, y, false);
                    if e.spin.is_some() {
                        if let Some(d) = dial(e, w, h) {
                            spin_to(e, d.angle(x, y), GetKeyState(VK_SHIFT.0 as i32) < 0);
                        }
                    }
                    if let Some((from, c0)) = e.pan {
                        let (_, k) = view(e, w, h);
                        e.center = (c0.0 - (x - from.0) as f32 / k, c0.1 - (y - from.1) as f32 / k);
                    }
                    if !e.drag.is_empty() {
                        // free to leave the picture: what is outside it is cut off
                        let (vr, k) = view(e, w, h);
                        let mut p = ((x - vr.l) as f32 / k, (y - vr.t) as f32 / k);
                        // Shift: lines keep to the 8 directions (and boxes stay square)
                        if GetKeyState(VK_SHIFT.0 as i32) < 0 && matches!(e.tool, Tool::Line | Tool::Rect | Tool::Pixel) {
                            let o = e.drag[0];
                            let (dx, dy) = (p.0 - o.0, p.1 - o.1);
                            if e.tool == Tool::Line {
                                let ang = (dy.atan2(dx) / std::f32::consts::FRAC_PI_4).round() * std::f32::consts::FRAC_PI_4;
                                let len = (dx * dx + dy * dy).sqrt();
                                p = (o.0 + ang.cos() * len, o.1 + ang.sin() * len);
                            } else {
                                let m = dx.abs().max(dy.abs());
                                p = (o.0 + m * dx.signum(), o.1 + m * dy.signum());
                            }
                        }
                        if e.tool == Tool::Erase {
                            erase_to(e, w, h, p);
                        } else if e.tool == Tool::Pen {
                            e.drag.push(p);
                        } else if e.drag.len() == 1 {
                            e.drag.push(p);
                        } else {
                            *e.drag.last_mut().unwrap() = p;
                        }
                    }
                }
            });
            kick(hwnd);
            LRESULT(0)
        }
        0x02A3 => {
            ED.with(|e| {
                if let Some(e) = e.borrow_mut().as_mut() {
                    e.hot = None;
                    e.mouse = None;
                    e.tracking = false;
                }
            });
            kick(hwnd);
            LRESULT(0)
        }
        WM_LBUTTONDOWN => {
            let (x, y) = xy(lp);
            let (w, h) = size();
            ED.with(|e| {
                if let Some(e) = e.borrow_mut().as_mut() {
                    let (vr, k) = view(e, w, h);
                    // drags may start anywhere on the canvas area, also beside the image
                    let a = area(w, h, e.scale);
                    let on_picker = on_picker(e, w, h, x, y);
                    if !on_picker && within(&a, x, y) {
                        e.picker = None; // on with the picture (its button closes it by itself)
                    }
                    let slider = toolbar(w, h, e.scale).into_iter().find(|(_, b)| *b == Btn::Size).map(|(r, _)| r);
                    if on_picker {
                        drag_picker(e, w, h, x, y, true);
                        SetCapture(hwnd);
                    } else if let Some(sr) = slider.filter(|r| x >= r.l && x < r.r && y >= r.t && y < r.b) {
                        let _ = sr;
                        e.slider_drag = true;
                        e.size = slider_value(e, w, h, x);
                        SetCapture(hwnd);
                    } else if within(&a, x, y) && GetKeyState(VK_SPACE.0 as i32) < 0 {
                        settle(e, w, h);
                        e.pan = Some(((x, y), e.center));
                        SetCapture(hwnd);
                    } else if e.dropper && within(&a, x, y) {
                        drop_at(e, w, h, x, y);
                    } else if within(&a, x, y) {
                        let p = ((x - vr.l) as f32 / k, (y - vr.t) as f32 / k);
                        // the crop's handles size it, the dial turns it; anywhere else draws
                        let d = dial(e, w, h);
                        if let Some(d) = d.filter(|d| on_dial(e, Some(d), x, y)) {
                            if d.hit(x, y, e.scale) {
                                start_spin(e, w, h, d.angle(x, y));
                            } else {
                                spin_at_once(e, 0.0); // a click on the angle
                            }
                        } else if let Some(grab) = crop_hit(e, vr, k, x, y) {
                            let p = (p.0.clamp(0.0, e.img.w as f32), p.1.clamp(0.0, e.img.h as f32));
                            e.crop_drag = Some(CropDrag { grab, from: p, start: e.crop, fresh: false });
                        } else if e.tool == Tool::Erase {
                            erase_to(e, w, h, p); // (a click erases too)
                        } else {
                            e.drag = vec![p];
                        }
                        SetCapture(hwnd);
                    }
                }
            });
            kick(hwnd);
            LRESULT(0)
        }
        WM_MOUSEWHEEL => {
            let d = ((wp.0 >> 16) & 0xffff) as i16 as f32 / 120.0;
            let mut p = POINT { x: xy(lp).0, y: xy(lp).1 };
            let _ = ScreenToClient(hwnd, &mut p);
            let (w, h) = size();
            ED.with(|e| {
                if let Some(e) = e.borrow_mut().as_mut() {
                    let busy = on_picker(e, w, h, p.x, p.y) || !e.drag.is_empty() || e.crop_drag.is_some() || e.slider_drag || e.pan.is_some() || e.spin.is_some();
                    // (past the edge of the canvas too: that is where its corners are pointed at)
                    let on_button = toolbar(w, h, e.scale).iter().any(|(r, _)| within(r, p.x, p.y));
                    if !busy && within(&size_area(w, h, e.scale), p.x, p.y) {
                        scroll_size(e, d);
                    } else if !busy && on_dial(e, dial(e, w, h).as_ref(), p.x, p.y) {
                        scroll_dial(e, d);
                    } else if !busy && !on_button && within(&R { l: 0, t: 0, r: w, b: h }, p.x, p.y) {
                        let to = e.zoom * 1.2f32.powf(d);
                        zoom_at(e, w, h, p.x, p.y, to);
                    }
                }
            });
            kick(hwnd);
            LRESULT(0)
        }
        WM_MBUTTONDOWN => {
            let (x, y) = xy(lp);
            let (w, h) = size();
            ED.with(|e| {
                if let Some(e) = e.borrow_mut().as_mut() {
                    if !on_picker(e, w, h, x, y) && e.drag.is_empty() && e.crop_drag.is_none() && !e.slider_drag && e.spin.is_none() && within(&area(w, h, e.scale), x, y) {
                        settle(e, w, h);
                        e.pan = Some(((x, y), e.center));
                        SetCapture(hwnd);
                    }
                }
            });
            LRESULT(0)
        }
        WM_MBUTTONUP => {
            let (w, h) = size();
            let panned = ED.with(|e| {
                e.borrow_mut().as_mut().map(|e| {
                    settle(e, w, h);
                    e.pan.take().is_some()
                })
            });
            if panned == Some(true) {
                let _ = ReleaseCapture();
            }
            LRESULT(0)
        }
        WM_LBUTTONUP => {
            let (x, y) = xy(lp);
            let (w, h) = size();
            let _ = ReleaseCapture();
            let mut own = None;
            ED.with(|e| {
                if let Some(e) = e.borrow_mut().as_mut() {
                    if e.slider_drag {
                        e.slider_drag = false;
                    } else if e.picker.as_mut().is_some_and(|p| p.grip.take().is_some()) {
                    } else if e.spin.is_some() {
                        end_spin(e);
                    } else if e.pan.take().is_some() {
                        settle(e, w, h);
                    } else if e.crop_drag.is_some() {
                        end_crop(e);
                    } else if !e.drag.is_empty() {
                        commit_drag(e);
                    } else if let Some((_, b)) = toolbar(w, h, e.scale).into_iter().find(|(r, _)| x >= r.l && x < r.r && y >= r.t && y < r.b) {
                        press(e, b);
                        own = Some(b);
                        SetTimer(Some(hwnd), 1, 30, None);
                    }
                }
            });
            match own {
                Some(Btn::Min) => minimize(hwnd),
                Some(Btn::Max) => toggle_max(hwnd),
                _ => {}
            }
            kick(hwnd);
            LRESULT(0)
        }
        WM_SETCURSOR if (lp.0 & 0xffff) as u32 == HTCLIENT => {
            // the crop box shows which way each part of it drags
            let mut p = POINT::default();
            let _ = GetCursorPos(&mut p);
            let _ = ScreenToClient(hwnd, &mut p);
            let (w, h) = size();
            let cur = ED.with(|e| {
                e.borrow().as_ref().and_then(|e| {
                    if let Some(d) = &e.crop_drag {
                        return Some(grab_cursor(d.grab));
                    }
                    if !e.drag.is_empty() {
                        return Some(IDC_CROSS);
                    }
                    if on_picker(e, w, h, p.x, p.y) {
                        return None;
                    }
                    let in_canvas = within(&area(w, h, e.scale), p.x, p.y);
                    if e.pan.is_some() || (in_canvas && GetKeyState(VK_SPACE.0 as i32) < 0) {
                        return Some(IDC_SIZEALL);
                    }
                    if !in_canvas {
                        return None; // zoomed in, the picture goes on behind the toolbar
                    }
                    if e.dropper {
                        return Some(IDC_CROSS);
                    }
                    if e.spin.is_some() || on_dial(e, dial(e, w, h).as_ref(), p.x, p.y) {
                        return Some(IDC_HAND);
                    }
                    let (vr, k) = view(e, w, h);
                    Some(crop_hit(e, vr, k, p.x, p.y).map(grab_cursor).unwrap_or(IDC_CROSS))
                })
            });
            match cur {
                Some(c) => {
                    SetCursor(LoadCursorW(None, c).ok());
                    LRESULT(1)
                }
                None => DefWindowProcW(hwnd, msg, wp, lp),
            }
        }
        WM_KEYDOWN => {
            let ctrl = GetKeyState(VK_CONTROL.0 as i32) < 0;
            let shift = GetKeyState(VK_SHIFT.0 as i32) < 0;
            let key = wp.0 as u16;
            if ctrl && key == b'0' as u16 {
                ED.with(|e| {
                    if let Some(e) = e.borrow_mut().as_mut() {
                        unzoom(e);
                    }
                });
                kick(hwnd);
                return LRESULT(0);
            }
            if !ctrl && ED.with(|e| e.borrow_mut().as_mut().is_some_and(|e| picker_key(e, key))) {
                kick(hwnd);
                return LRESULT(0);
            }
            let btn = match key {
                k if k == VK_ESCAPE.0 => Some(Btn::Esc),
                k if ctrl && k == b'Z' as u16 && shift => Some(Btn::Redo),
                k if ctrl && k == b'Z' as u16 => Some(Btn::Undo),
                k if ctrl && k == b'Y' as u16 => Some(Btn::Redo),
                k if ctrl && k == b'C' as u16 => Some(Btn::Copy),
                k if ctrl && k == b'S' as u16 => Some(Btn::Save),
                _ => None,
            };
            if let Some(b) = btn {
                ED.with(|e| {
                    if let Some(e) = e.borrow_mut().as_mut() {
                        press(e, b);
                    }
                });
                SetTimer(Some(hwnd), 1, 30, None);
                kick(hwnd);
            }
            LRESULT(0)
        }
        WM_ACTIVATE => {
            // clicked somewhere else (minimising also takes the focus away)
            if wp.0 & 0xffff != 0 {
                ED.with(|e| {
                    if let Ok(mut b) = e.try_borrow_mut() {
                        if let Some(e) = b.as_mut() {
                            e.minimizing = false;
                        }
                    }
                });
            } else if (wp.0 >> 16) & 0xffff == 0 && !IsIconic(hwnd).as_bool() && !ED.with(|e| e.try_borrow().map(|e| e.as_ref().is_some_and(|e| e.minimizing)).unwrap_or(true)) {
                leave();
            }
            LRESULT(0)
        }
        WM_DESTROY => {
            ED.with(|e| {
                let mut b = e.borrow_mut();
                if b.as_ref().map(|e| e.hwnd == hwnd).unwrap_or(false) {
                    if let Some(e) = b.take() {
                        remember(&e);
                        let _ = DeleteObject(HGDIOBJ(e.font as *mut _));
                        let _ = DeleteObject(HGDIOBJ(e.font_small as *mut _));
                    }
                }
            });
            popfx::forget(hwnd);
            LRESULT(0)
        }
        _ => DefWindowProcW(hwnd, msg, wp, lp),
    }
}

#[cfg(test)]
pub(crate) unsafe fn save_picture(dir: &str, name: &str, b: &Back) {
    let px: Vec<u8> = b.px().iter().flat_map(|p| (p | 0xFF00_0000).to_le_bytes()).collect();
    ezimage::save_png(&std::path::Path::new(dir).join(format!("{name}.png")), &px, b.w as u32, b.h as u32).unwrap();
}

#[cfg(test)]
mod tests {
    use super::*;

    fn gradient(w: i32, h: i32) -> Img {
        Img { px: (0..w * h).map(|i| 0xFF00_0000 | c((i % w * 255 / w) as u32, (i / w * 255 / h) as u32, 160)).collect(), w, h }
    }

    fn ed(w: i32, h: i32) -> Ed {
        unsafe { new_ed(HWND::default(), 0, 1.0, gradient(w, h), None) }
    }

    #[test]
    fn zooming_out_keeps_the_point_under_the_mouse_and_comes_back_to_fitted() {
        let mut e = ed(1600, 1000);
        let (w, h) = (1100, 700);
        let (fitted, _) = view(&e, w, h);
        let at = |e: &Ed| {
            let (v, k) = view(e, w, h);
            ((600 - v.l) as f32 / k, (300 - v.t) as f32 / k)
        };
        zoom_at(&mut e, w, h, 550, 330, 6.0);
        let p = at(&e);
        for _ in 0..6 {
            let to = e.zoom / 1.2;
            zoom_at(&mut e, w, h, 600, 300, to);
            let q = at(&e);
            assert!((p.0 - q.0).abs() < 2.0 && (p.1 - q.1).abs() < 2.0, "{p:?} {q:?}");
        }
        assert!(e.zoom < 2.1);
        zoom_at(&mut e, w, h, 600, 300, 1000.0);
        assert!((view(&e, w, h).1 - ZOOM_MAX).abs() < 0.01);
        zoom_at(&mut e, w, h, 600, 300, 0.0);
        assert_eq!(e.zoom, ZOOM_MIN);
        zoom_at(&mut e, w, h, 600, 300, 1.01);
        assert_eq!((e.zoom, view(&e, w, h).0), (1.0, fitted));
    }

    #[test]
    fn zooming_in_brings_the_spot_under_the_mouse_to_the_middle_on_every_side() {
        for (iw, ih, w, h) in [(1920, 1080, 1645, 800), (1600, 300, 1436, 440), (400, 1000, 936, 800), (300, 200, 936, 440)] {
            let a = area(w, h, 1.0);
            let mid = ((a.l + a.r) as f32 / 2.0, (a.t + a.b) as f32 / 2.0);
            for (fx, fy) in [(0.0, 0.0), (0.5, 0.0), (1.0, 0.0), (0.0, 0.5), (1.0, 0.5), (0.0, 1.0), (0.5, 1.0), (1.0, 1.0), (0.3, 0.8)] {
                let mut e = ed(iw, ih);
                let (v, k) = view(&e, w, h);
                let p = (iw as f32 * fx, ih as f32 * fy);
                let mouse = ((v.l as f32 + p.0 * k).round() as i32, (v.t as f32 + p.1 * k).round() as i32);
                let away = |e: &Ed| {
                    let (v, k) = view(e, w, h);
                    (v.l as f32 + p.0 * k - mid.0).hypot(v.t as f32 + p.1 * k - mid.1)
                };
                let start = away(&e);
                let mut last = start;
                for i in 0..9 {
                    let to = e.zoom * 1.2;
                    // (a hand is never quite still)
                    zoom_at(&mut e, w, h, mouse.0 + i % 3, mouse.1 - i % 2, to);
                    let now = away(&e);
                    assert!(now <= last + 2.0, "{iw}x{ih} {fx},{fy}: {last} then {now}");
                    last = now;
                }
                assert!(last < start * 0.2 + 5.0, "{iw}x{ih} {fx},{fy}: {start} to {last}");
                // and back out the same way
                while e.zoom > 1.0 {
                    let to = e.zoom / 1.2;
                    zoom_at(&mut e, w, h, mouse.0, mouse.1, to);
                    assert!(away(&e) <= start + 3.0);
                }
                assert!(view(&e, w, h).0 == v);
            }
        }
    }

    #[test]
    fn every_corner_can_be_brought_to_the_middle_when_zoomed_in() {
        let (w, h) = (900, 700);
        for (iw, ih) in [(1600, 1000), (3000, 200), (200, 2000), (60, 40)] {
            for zoom in [1.2, 2.0, 1000.0] {
                let mut e = ed(iw, ih);
                let a = area(w, h, 1.0);
                let mid = ((a.l + a.r) / 2, (a.t + a.b) / 2);
                zoom_at(&mut e, w, h, mid.0, mid.1, zoom);
                for (cx, cy) in [(0, 0), (iw, 0), (0, ih), (iw, ih)] {
                    e.center = (cx as f32, cy as f32);
                    settle(&mut e, w, h);
                    let (v, _) = view(&e, w, h);
                    let at = (if cx == 0 { v.l } else { v.r }, if cy == 0 { v.t } else { v.b });
                    assert!((at.0 - mid.0).abs() <= 2 && (at.1 - mid.1).abs() <= 2, "{iw}x{ih} at {zoom}: {at:?}, middle {mid:?}");
                    // as far as it goes, some of it is still there
                    e.center = ((cx * 9 - iw * 4) as f32, (cy * 9 - ih * 4) as f32);
                    settle(&mut e, w, h);
                    let c = cut(view(&e, w, h).0, a);
                    assert!(c.w() > 0 && c.h() > 0);
                }
            }
        }
    }

    #[test]
    fn the_shown_part_is_the_same_as_that_part_of_the_whole() {
        let img = gradient(90, 60);
        for (dw, dh) in [(37, 25), (90, 60), (131, 87), (540, 360)] {
            let vr = R { l: -20, t: -7, r: dw - 20, b: dh - 7 };
            let all = shown(&img, vr, vr);
            let vis = cut(vr, R { l: 0, t: 0, r: 60, b: 40 });
            let part = shown(&img, vr, vis);
            for y in 0..vis.h() {
                for x in 0..vis.w() {
                    assert_eq!(part[(y * vis.w() + x) as usize], all[((y + 7) * dw + x + 20) as usize]);
                }
            }
        }
        assert_eq!(shown(&img, full(&img), full(&img)), img.px.iter().map(|p| *p).collect::<Vec<_>>());
    }

    #[test]
    fn a_stroke_past_the_edge_is_cut_off_there_not_bent_along_it() {
        let mut e = ed(100, 100);
        let before = e.img.px.clone();
        // out over the left edge at y 20, back in at y 80
        e.drag = vec![(50.0, 20.0), (-60.0, 20.0), (-60.0, 80.0), (50.0, 80.0)];
        commit_drag(&mut e);
        let changed = |x: i32, y: i32| e.img.px[(y * 100 + x) as usize] != before[(y * 100 + x) as usize];
        assert!(changed(0, 20) && changed(0, 80) && changed(40, 20));
        assert!(!changed(0, 50) && !changed(3, 40));
        assert_eq!(e.undo.len(), 1);
    }

    #[test]
    fn a_stroke_is_as_wide_in_the_image_at_every_zoom_and_as_it_was_previewed() {
        let (w, h) = (1100, 700);
        for zoom in [ZOOM_MIN, 1.0, 4.0] {
            let mut e = ed(400, 400);
            e.img.px.fill(0xFF00_0000);
            e.color = 0;
            e.size = 1.0;
            zoom_at(&mut e, w, h, 550, 300, zoom);
            assert!(cut(view(&e, w, h).0, area(w, h, 1.0)).t < 280);
            let (v, k) = view(&e, w, h);
            // down the middle of the view, counted across at half its height
            let x = ((550 - v.l) as f32 / k).round();
            e.drag = vec![(x, 0.0), (x, 400.0)];
            let lit = |px: &[u32], w: i32, y: i32, l: i32, r: i32| (l..r).filter(|x| px[(y * w + x) as usize] & 255 > 127).count() as f32;
            let mut b = unsafe { render(&mut e, w, h) };
            let seen = lit(b.px(), w, 280, 550 - 70, 550 + 70);
            unsafe { b.free() };
            commit_drag(&mut e);
            let drawn = lit(&e.img.px, 400, 200, 0, 400);
            assert!((drawn - SIZE_MAX).abs() <= 1.0, "zoom {zoom}: {drawn} px");
            assert!((seen - SIZE_MAX * k).abs() <= 2.0, "zoom {zoom}: previewed {seen}");
        }
    }

    #[test]
    fn a_colour_goes_back_to_the_last_drawing_tool_and_its_size() {
        let mut e = ed(10, 10);
        assert_eq!(width(&e), 3.0);
        e.size = 0.0;
        assert_eq!(width(&e), 1.0);
        e.size = 0.08;
        assert_eq!(width(&e), 3.0);
        unsafe {
            for b in [Btn::Tool(Tool::Line), Btn::Tool(Tool::Pixel), Btn::Tool(Tool::Pixel)] {
                press(&mut e, b);
            }
            assert!(width(&e) > 10.0);
            press(&mut e, Btn::Color(9));
        }
        assert!(e.tool == Tool::Line && e.color == 9 && width(&e) == 3.0);
    }

    #[test]
    fn a_colour_becomes_hue_and_brightness_and_back_exactly() {
        let every = (0..=255u32).step_by(15);
        for r in every.clone() {
            for g in every.clone() {
                for b in every.clone() {
                    assert_eq!(of_hsv(hsv_of(c(r, g, b))), c(r, g, b));
                }
            }
        }
        for col in COLORS {
            assert_eq!(of_hsv(hsv_of(col)), col);
        }
    }

    #[test]
    fn a_colour_of_your_own_is_drawn_in_and_remembered() {
        let (w, h) = (TOOLBAR_W as i32, 600);
        let mut e = ed(200, 100);
        unsafe {
            press(&mut e, Btn::Tool(Tool::Erase));
            press(&mut e, Btn::Own);
        }
        // it starts at the colour that was in use, and draws
        assert!(e.color == OWN && ink(&e) == COLORS[1] && e.tool == Tool::Pen);
        let [_, square, hue, _] = picker_parts(w, h, 1.0);
        // brightest and fullest, then all the way past the end of the hues, then to a third
        drag_picker(&mut e, w, h, square.r - 1, square.t, true);
        drag_picker(&mut e, w, h, square.r + 50, square.t - 50, false);
        e.picker.as_mut().unwrap().grip = None;
        drag_picker(&mut e, w, h, hue.l + 40, hue.t - 40, false);
        assert_eq!(e.picker.as_ref().unwrap().grip, None);
        drag_picker(&mut e, w, h, hue.l + (hue.w() - 1) / 3, hue.t + 2, true);
        let green = ink(&e);
        assert!((green >> 8) & 255 == 255 && (green >> 16) & 255 < 8 && green & 255 < 8, "{green:06x}");
        // black keeps the hue
        drag_picker(&mut e, w, h, square.r - 1, square.b - 1, true);
        assert_eq!(ink(&e), 0);
        drag_picker(&mut e, w, h, square.r - 1, square.t, true);
        assert_eq!(ink(&e), green);
        // a code, on the letters and the number pad; other keys are not for it
        assert!(!picker_key(&mut e, b'Z' as u16));
        for k in [b'1' as u16, 0x62, b'A' as u16, b'F' as u16, VK_BACK.0, b'B' as u16, b'0' as u16, b'9' as u16] {
            assert!(picker_key(&mut e, k));
        }
        assert_eq!(ink(&e), c(0x12, 0xAB, 0x09));
        e.drag = vec![(20.0, 50.0), (180.0, 50.0)];
        commit_drag(&mut e);
        assert_eq!(e.img.px[50 * 200 + 100], 0xFF12_AB09);
        // Esc closes only the picker
        unsafe { press(&mut e, Btn::Esc) };
        assert!(e.picker.is_none() && e.close_armed.is_none());
        assert!(!picker_key(&mut e, b'A' as u16));
        let b = brush(&e);
        assert_eq!(b, "pen 16 3 13 22 12AB09");
        let mut n = ed(10, 10);
        pick_up(&mut n, &b);
        assert!(ink(&n) == c(0x12, 0xAB, 0x09) && brush(&n) == b);
        // another colour in between: it is still there
        unsafe { press(&mut n, Btn::Color(2)) };
        assert_eq!(brush(&n), "pen 2 3 13 22 12AB09");
        unsafe { press(&mut n, Btn::Own) };
        assert_eq!(ink(&n), c(0x12, 0xAB, 0x09));
        // the number of it without the colour itself
        let mut n = ed(10, 10);
        pick_up(&mut n, "pen 16 3 13 22");
        assert_eq!(brush(&n), "pen 1 3 13 22");
    }

    #[test]
    fn the_dropper_takes_the_colour_under_the_mouse_at_any_zoom() {
        let (w, h) = (TOOLBAR_W as i32, 600);
        let mut e = ed(300, 200);
        e.img.px[0] = 0; // see-through
        for zoom in [1.0, 5.0] {
            zoom_at(&mut e, w, h, w / 2, 250, zoom);
            let (vr, k) = view(&e, w, h);
            for p in [(140, 90), (150, 100), (163, 104)] {
                unsafe { press(&mut e, Btn::Dropper) };
                assert!(e.dropper);
                let at = (vr.l + ((p.0 as f32 + 0.5) * k) as i32, vr.t + ((p.1 as f32 + 0.5) * k) as i32);
                drop_at(&mut e, w, h, at.0, at.1);
                assert!(!e.dropper && e.color == OWN);
                assert_eq!(Some(ink(&e)), color_at(&e.img, p));
            }
        }
        // beside the picture, or where it is see-through, there is nothing to take
        unzoom(&mut e);
        let (vr, _) = view(&e, w, h);
        let was = ink(&e);
        unsafe { press(&mut e, Btn::Dropper) };
        drop_at(&mut e, w, h, vr.l - 5, vr.t + 20);
        drop_at(&mut e, w, h, vr.l, vr.t);
        assert!(e.dropper && ink(&e) == was);
        unsafe { press(&mut e, Btn::Esc) };
        assert!(!e.dropper);
    }

    #[test]
    fn the_picker_fits_in_the_smallest_window() {
        for s in [1.0, 1.25, 1.5, 2.0] {
            let (w, h) = ((TOOLBAR_W * s) as i32, (440.0 * s) as i32);
            let a = area(w, h, s);
            let [all, square, hue, row] = picker_parts(w, h, s);
            assert!(all.l >= a.l && all.r <= a.r && all.t >= a.t && all.b <= a.b);
            assert!(square.b < hue.t && hue.b < row.t && row.b < all.b && row.h() >= (20.0 * s) as i32);
        }
    }

    #[test]
    fn the_toolbar_fits_and_nothing_in_it_overlaps() {
        for s in [1.0, 1.25, 1.5, 2.0] {
            let (w, h) = ((TOOLBAR_W * s) as i32, (440.0 * s) as i32);
            let tb = toolbar(w, h, s);
            for (i, (a, _)) in tb.iter().enumerate() {
                let ar = area(w, h, s);
                assert!(a.l >= 0 && a.r <= w && a.t >= 0 && a.b <= h && (a.t >= ar.b || a.b <= ar.t));
                for (b, _) in &tb[i + 1..] {
                    let c = cut(*a, *b);
                    assert!(c.w() <= 0 || c.h() <= 0);
                }
            }
            let end = |b: Btn| tb.iter().find(|x| x.1 == b).unwrap().0;
            assert!(end(Btn::Save).l - end(Btn::Size).r > (((SAMPLE + SIZE_TEXT) as f64 + 180.0) * s) as i32);
            let middle = end(Btn::Size).r;
            assert_eq!(tb.iter().filter(|x| x.0.l > middle && x.0.t > h / 2).count(), 1);
            let close = end(Btn::Close);
            assert!(close.r == w && close.t == 0 && end(Btn::Max).r == close.l && end(Btn::Min).r == end(Btn::Max).l);
        }
    }

    #[test]
    fn the_eraser_takes_away_what_was_drawn_and_nothing_else() {
        let (w, h) = (1100, 700);
        let mut e = ed(200, 100);
        let clean = e.img.px.clone();
        let wipe = |e: &mut Ed| {
            unsafe { press(e, Btn::Tool(Tool::Erase)) };
            e.size = 1.0;
            for p in [(0.0, 50.0), (200.0, 50.0)] {
                erase_to(e, w, h, p);
            }
            commit_drag(e);
        };
        // nothing drawn: nothing happens, not even an undo step
        wipe(&mut e);
        assert!(e.img.px == clean && e.undo.is_empty() && !e.unsaved);
        for t in [Tool::Pen, Tool::Line, Tool::Rect] {
            take(&mut e, t);
            e.drag = vec![(20.0, 40.0), (180.0, 60.0)];
            commit_drag(&mut e);
        }
        let drawn = e.img.px.clone();
        assert!(drawn != clean);
        wipe(&mut e);
        assert!(e.img.px == clean && e.undo.len() == 4 && e.unsaved);
        unsafe {
            press(&mut e, Btn::Undo);
            assert!(e.img.px == drawn);
            press(&mut e, Btn::Redo);
            assert!(e.img.px == clean);
            // a turned picture is turned underneath too, and back again with undo
            press(&mut e, Btn::Undo);
            press(&mut e, Btn::Rotate);
            assert!(e.clean.px == rotate(&gradient(200, 100)).px);
            press(&mut e, Btn::Undo);
        }
        wipe(&mut e);
        assert!(e.img.px == clean);
    }

    #[test]
    fn drawings_can_still_be_erased_after_saving_and_opening_again() {
        let mut e = ed(200, 100);
        assert!(output_under(&e, &output(&e)).is_none()); // nothing drawn, nothing extra to keep
        e.drag = vec![(20.0, 40.0), (180.0, 60.0)];
        commit_drag(&mut e);
        e.crop = R { l: 10, t: 0, r: 190, b: 90 };
        unsafe { press(&mut e, Btn::Rotate) };
        // twice over: drawn on again the second time
        for _ in 0..2 {
            let img = output(&e);
            let under = output_under(&e, &img).unwrap();
            assert!((under.w, under.h) == (img.w, img.h));
            e = unsafe { new_ed(HWND::default(), 0, 1.0, img, Some(under)) };
            e.drag = vec![(5.0, 5.0), (80.0, 170.0)];
            commit_drag(&mut e);
        }
        unsafe { press(&mut e, Btn::Tool(Tool::Erase)) };
        e.size = 1.0;
        for y in [0.0, 30.0, 60.0, 90.0, 120.0, 150.0, 180.0] {
            for x in [0.0, 90.0] {
                erase_to(&mut e, 1100, 700, (x, y));
            }
        }
        commit_drag(&mut e);
        let left = output(&e);
        assert!(left.px == rotate(&crop(&gradient(200, 100), R { l: 10, t: 0, r: 190, b: 90 }).unwrap()).px);
        assert!(output_under(&e, &left).is_none());
    }

    #[test]
    fn the_wheel_on_the_size_changes_it_a_pixel_at_a_time() {
        let mut e = ed(10, 10);
        for t in [Tool::Pen, Tool::Pixel, Tool::Erase] {
            take(&mut e, t);
            let (min, max) = RANGES[t.kind()];
            e.size = 0.0;
            // all the way up and down again, and no further
            for px in min as i32 + 1..=max as i32 {
                scroll_size(&mut e, 1.0);
                assert_eq!(width(&e), px as f32);
            }
            scroll_size(&mut e, 1.0);
            assert_eq!(width(&e), max);
            scroll_size(&mut e, -3.0);
            assert_eq!(width(&e), max - 3.0);
            for _ in 0..8 {
                scroll_size(&mut e, -0.25);
            }
            assert_eq!(width(&e), max - 5.0);
            scroll_size(&mut e, -100.0);
            assert_eq!(width(&e), min);
        }
        // from the slider to the number, but not over the picture's size or the pixelate button
        for s in [1.0, 1.5] {
            let (w, h) = ((TOOLBAR_W * s) as i32, (440.0 * s) as i32);
            let a = size_area(w, h, s);
            for (r, b) in toolbar(w, h, s) {
                let c = cut(a, r);
                assert_eq!(c.w() > 0 && c.h() > 0, b == Btn::Size);
            }
        }
    }

    #[test]
    fn the_tool_colour_and_sizes_are_there_again_for_the_next_picture() {
        let mut e = ed(10, 10);
        assert_eq!(brush(&e), "pen 1 3 13 22");
        // every size comes back as the same number of px
        for (k, (min, max)) in RANGES.into_iter().enumerate() {
            for px in min as i32..=max as i32 {
                assert_eq!(px_for(k, slider_for(k, px as f32)), px as f32);
            }
        }
        take(&mut e, Tool::Line);
        e.color = 9;
        e.size = slider_for(0, 17.0);
        take(&mut e, Tool::Erase);
        e.size = slider_for(2, 41.0);
        let b = brush(&e);
        assert_eq!(b, "line 9 17 13 41");
        let mut n = ed(10, 10);
        pick_up(&mut n, &b);
        assert!(n.tool == Tool::Line && n.shape == Tool::Line && n.color == 9 && width(&n) == 17.0);
        assert_eq!(brush(&n), b);
        // nothing, or nonsense, in the settings
        for (s, want) in [("", "pen 1 3 13 22"), ("brush 99 x NaN", "pen 1 3 13 22"), ("rect -1 900 0", "rect 1 28 4 22")] {
            let mut n = ed(10, 10);
            pick_up(&mut n, s);
            assert_eq!(brush(&n), want);
        }
    }

    #[test]
    fn erasing_over_a_pixelated_part_does_not_show_what_it_hides() {
        let mut e = ed(200, 100);
        unsafe { press(&mut e, Btn::Tool(Tool::Pixel)) };
        e.drag = vec![(0.0, 0.0), (200.0, 100.0)];
        commit_drag(&mut e);
        let hidden = e.img.px.clone();
        unsafe { press(&mut e, Btn::Color(1)) };
        e.drag = vec![(20.0, 50.0), (180.0, 50.0)];
        commit_drag(&mut e);
        assert!(e.img.px != hidden);
        unsafe { press(&mut e, Btn::Tool(Tool::Erase)) };
        for p in [(0.0, 50.0), (200.0, 50.0)] {
            erase_to(&mut e, 1100, 700, p);
        }
        commit_drag(&mut e);
        assert!(e.img.px == hidden);
    }

    #[test]
    fn what_is_shown_while_erasing_is_the_image_as_it_is_then() {
        let (w, h) = (1100, 700);
        for (iw, ih, zoom) in [(400, 300, 1.0), (400, 300, 3.3), (3000, 2000, 1.0), (3000, 2000, 2.7)] {
            let mut e = ed(iw, ih);
            // (see-through, so the checkerboard is in it)
            e.img.px.iter_mut().for_each(|p| *p &= 0x80FF_FFFF);
            e.clean = Rc::new(e.img.clone());
            let (iw, ih) = (iw as f32, ih as f32);
            e.size = 1.0;
            e.drag = vec![(0.0, 0.0), (iw, ih), (iw, 0.0), (0.0, ih)];
            commit_drag(&mut e);
            zoom_at(&mut e, w, h, 500, 300, zoom);
            unsafe {
                render(&mut e, w, h).free();
                press(&mut e, Btn::Tool(Tool::Erase));
                render(&mut e, w, h).free();
                for p in [(iw * 0.4, ih * 0.4), (iw * 0.5, ih * 0.52), (iw * 0.6, ih * 0.5)] {
                    erase_to(&mut e, w, h, p);
                }
                let mut quick = render(&mut e, w, h);
                e.dirty_disp = true;
                let mut whole = render(&mut e, w, h);
                assert!(quick.px() == whole.px(), "{iw}x{ih} at {zoom}");
                quick.free();
                whole.free();
            }
        }
    }

    #[test]
    fn turning_it_back_gives_the_same_picture_and_crop() {
        let mut e = ed(200, 120);
        let (img, all) = (e.img.px.clone(), e.crop);
        for deg in [3.0, 47.5, -120.0, 90.0, 180.0, 12.3] {
            spin_at_once(&mut e, deg);
            assert_eq!(e.deg, deg);
            assert!(e.up.is_some() && (e.img.w, e.img.h) == dims(&e));
            // no empty corners in what is kept, and as much of it as there can be
            let o = output(&e);
            assert!(o.px.iter().all(|p| p >> 24 == 255), "{deg}");
            assert!(o.w >= 60 && o.h >= 60, "{deg}: {}x{}", o.w, o.h);
        }
        assert_eq!(e.undo.len(), 6);
        spin_at_once(&mut e, 0.0);
        assert!(e.img.px == img && e.crop == all && e.up.is_none());
        // every step back and forth again
        while !e.undo.is_empty() {
            unsafe { press(&mut e, Btn::Undo) };
        }
        assert!(e.img.px == img && e.crop == all && e.deg == 0.0 && e.up.is_none());
        for _ in 0..2 {
            unsafe { press(&mut e, Btn::Redo) };
        }
        assert_eq!(e.deg, 47.5);
        assert!(e.img.px == turned(&gradient(200, 120), 47.5).px);
        // a crop chosen by hand goes round with it, and is itself again after
        let mut e = ed(200, 120);
        e.crop_drag = Some(CropDrag { grab: MOVE, from: (0.0, 0.0), start: e.crop, fresh: false });
        let mine = R { l: 20, t: 30, r: 80, b: 70 };
        e.crop = mine;
        end_crop(&mut e);
        spin_at_once(&mut e, 90.0);
        assert!(e.crop == R { l: 50, t: 20, r: 90, b: 80 });
        assert!(output(&e).px == rotate(&crop(&gradient(200, 120), mine).unwrap()).px);
        spin_at_once(&mut e, 33.0);
        spin_at_once(&mut e, 0.0);
        assert!(e.crop == mine);
    }

    #[test]
    fn a_quarter_turn_is_exact_and_any_other_goes_the_same_way() {
        let img = gradient(90, 50);
        assert!(turned(&img, 90.0).px == rotate(&img).px);
        assert!(turned(&img, -90.0).px == rotate(&rotate(&rotate(&img))).px);
        for deg in [0.0, 10.0, 90.0, 133.0, 180.0, -77.7] {
            let t = Turn::new(90, 50, deg);
            for p in [(0.0, 0.0), (90.0, 0.0), (17.0, 41.0), (45.0, 25.0)] {
                let q = t.on(p);
                assert!(q.0 > -0.6 && q.1 > -0.6 && q.0 < t.bw as f32 + 0.6 && q.1 < t.bh as f32 + 0.6);
                let b = t.off(q);
                assert!((b.0 - p.0).abs() < 0.01 && (b.1 - p.1).abs() < 0.01);
            }
        }
        // just off a quarter turn, it is nearly that
        let (a, b) = (turned(&img, 89.9), rotate(&img));
        let mid = |i: &Img| i.px[(i.h / 2 * i.w + i.w / 2) as usize];
        assert!((0..3).all(|k| ((mid(&a) >> (8 * k) & 255) as i32 - (mid(&b) >> (8 * k) & 255) as i32).abs() < 8));
    }

    #[test]
    fn what_is_drawn_on_a_turned_picture_stays_on_it_and_can_be_erased() {
        let (w, h) = (1100, 700);
        let mut e = ed(200, 100);
        let clean = e.img.px.clone();
        spin_at_once(&mut e, 30.0);
        let (mid, t) = ((e.img.w as f32 / 2.0, e.img.h as f32 / 2.0), turn(&e));
        take(&mut e, Tool::Line);
        e.color = 0;
        e.drag = vec![mid, (mid.0 + 40.0, mid.1)];
        commit_drag(&mut e);
        // level on the screen, so at an angle in the picture
        let end = t.off((mid.0 + 40.0, mid.1));
        spin_at_once(&mut e, 0.0);
        let at = |e: &Ed, p: (f32, f32)| e.img.px[(p.1 as i32 * 200 + p.0 as i32) as usize];
        assert!(at(&e, end) == 0xFFFF_FFFF && at(&e, (100.0, 50.0)) == 0xFFFF_FFFF && end.1 < 40.0);
        // erased while it is turned another way
        spin_at_once(&mut e, -75.0);
        assert!(output_under(&e, &output(&e)).is_some());
        take(&mut e, Tool::Erase);
        e.size = 1.0;
        let t = turn(&e);
        for p in [(100.0, 50.0), end] {
            erase_to(&mut e, w, h, t.on(p));
        }
        commit_drag(&mut e);
        assert!(output_under(&e, &output(&e)).is_none());
        spin_at_once(&mut e, 0.0);
        assert!(e.img.px == clean);
        for _ in 0..3 {
            unsafe { press(&mut e, Btn::Undo) };
        }
        assert!(e.deg == 0.0 && e.img.px != clean); // the line is there again
        // pixelated while turned: nothing of it is left under it either
        spin_at_once(&mut e, 45.0);
        take(&mut e, Tool::Pixel);
        e.size = 1.0;
        e.drag = vec![(0.0, 0.0), (e.img.w as f32, e.img.h as f32)];
        commit_drag(&mut e);
        spin_at_once(&mut e, 0.0);
        for i in [&e.img, &e.clean] {
            let few: std::collections::HashSet<u32> = i.px.iter().copied().collect();
            assert!(few.len() < 60, "{}", few.len());
        }
    }

    #[test]
    fn the_dial_turns_the_picture_with_the_mouse() {
        assert_eq!([snapped(0.9, false), snapped(-89.2, false), snapped(12.34, false), snapped(37.0, true), snapped(190.0, false)], [0.0, -90.0, 12.3, 30.0, -170.0]);
        assert_eq!([0.0, -0.01, 12.3, -90.0].map(angle_text), ["0°", "0°", "12.3°", "-90°"]);
        for (iw, ih, w, h) in [(314, 266, 980, 440), (1920, 1080, 1600, 800), (400, 1000, 980, 800), (60, 40, 980, 440), (3000, 600, 1690, 640)] {
            let mut e = ed(iw, ih);
            let d = dial(&e, w, h).unwrap();
            let a = area(w, h, 1.0);
            let l = d.label(1.0);
            assert!(l.r <= a.r && l.l as f32 >= d.c.0 + d.r, "{iw}x{ih}");
            // on both sides there is something to hold, clear of the crop's handles
            for (side, start) in [(1.0, 0.0), (-1.0, 180.0f32)] {
                let at = |deg: f32| {
                    let (sin, cos) = (start + deg).to_radians().sin_cos();
                    ((d.c.0 + cos * (d.r + 9.0)).round() as i32, (d.c.1 + sin * (d.r + 9.0)).round() as i32)
                };
                let p = at(0.0);
                let (vr, k) = view(&e, w, h);
                assert!(d.hit(p.0, p.1, 1.0) && crop_hit(&e, vr, k, p.0, p.1).is_none(), "{iw}x{ih} {side}");
                start_spin(&mut e, w, h, d.angle(p.0, p.1));
                for deg in 1..=20 {
                    let p = at(deg as f32);
                    spin_to(&mut e, d.angle(p.0, p.1), false);
                    assert!(dial(&e, w, h).unwrap().r == d.r);
                }
                assert!((e.deg - 20.0).abs() < 0.3, "{}", e.deg);
                // what is shown on the way is what it becomes
                let mut going = unsafe { render(&mut e, w, h) };
                end_spin(&mut e);
                let mut done = unsafe { render(&mut e, w, h) };
                let off: u64 = going.px().iter().zip(done.px()).map(|(p, q)| ((p >> 8 & 255) as i64 - (q >> 8 & 255) as i64).unsigned_abs()).sum();
                assert!((off as f64) < 0.6 * (w * h) as f64, "{iw}x{ih}: {}", off as f64 / (w * h) as f64);
                unsafe {
                    going.free();
                    done.free();
                    assert_eq!(e.undo.len(), 1);
                    press(&mut e, Btn::Undo);
                }
                assert!(e.deg == 0.0 && e.up.is_none());
            }
            // taken hold of and put back: nothing happened
            let p = (d.c.0 as i32 + d.r as i32 + 9, d.c.1 as i32);
            start_spin(&mut e, w, h, d.angle(p.0, p.1));
            spin_to(&mut e, 30.0, false);
            spin_to(&mut e, 0.0, false);
            end_spin(&mut e);
            assert!(e.undo.is_empty() && e.up.is_none() && e.crop == full(&e.img));
            // zoomed in, the picture is there
            zoom_at(&mut e, w, h, d.c.0 as i32, d.c.1 as i32, 1000.0);
            assert!(dial(&e, w, h).is_none());
        }
        // the wheel: a degree a notch, all of it one step
        let mut e = ed(100, 80);
        for _ in 0..5 {
            scroll_dial(&mut e, 1.0);
        }
        assert_eq!((e.deg, e.undo.len()), (5.0, 1));
        unsafe { press(&mut e, Btn::Undo) };
        assert_eq!(e.deg, 0.0);
    }

    /// Not a check: the README's picture of the editor (see pictures.rs).
    #[test]
    #[ignore]
    fn readme_picture_of_the_editor() {
        use crate::pictures;
        const S: f64 = 1.6;
        let px = |v: f64| (v * S) as i32;
        let (w, h) = (px(TOOLBAR_W), px(620.0));
        unsafe {
            pictures::segoe();
            let mut e = new_ed(HWND::default(), 0, S, Img { px: pictures::holiday(), w: 1600, h: 900 }, None);
            // the number plate is nobody's business
            press(&mut e, Btn::Tool(Tool::Pixel));
            e.size = slider_for(1, 14.0);
            e.drag = vec![(1118.0, 716.0), (1262.0, 770.0)];
            commit_drag(&mut e);
            // and by hand: a ring around the cabin, with an arrow to it
            press(&mut e, Btn::Tool(Tool::Pen));
            press(&mut e, Btn::Color(1));
            e.size = slider_for(0, 9.0);
            let ring = (0..=80).map(|i| {
                let t = i as f32 / 80.0 * 6.7 - 2.0;
                let r = 1.0 + 0.035 * (2.3 * t).sin() + 0.0009 * i as f32;
                (424.0 + 122.0 * r * t.cos(), 572.0 + 92.0 * r * t.sin())
            });
            let shaft = (0..=30).map(|i| {
                let t = i as f32 / 30.0;
                (800.0 - 226.0 * t, 330.0 + 178.0 * t - 70.0 * (t * std::f32::consts::PI).sin())
            });
            for line in [ring.collect::<Vec<_>>(), shaft.collect(), vec![(590.0, 458.0), (582.0, 482.0), (574.0, 508.0), (600.0, 507.0), (628.0, 502.0)]] {
                e.drag = line;
                commit_drag(&mut e);
            }
            e.crop = R { l: 130, t: 90, r: 1470, b: 850 };
            let mut b = render(&mut e, w, h);
            let _ = GdiFlush();
            pictures::save("editor", &b, &[R { l: 0, t: 0, r: w, b: h }], (popfx::RADIUS * S) as f32);
            b.free();
        }
    }

    /// Not a check but a look: `cargo test -- --ignored pictures` draws the editor to %AWM_PICS%.
    #[test]
    #[ignore]
    fn pictures_of_the_editor() {
        let Ok(dir) = std::env::var("AWM_PICS") else { return };
        unsafe {
            let _ = windows::Win32::System::Com::CoInitializeEx(None, windows::Win32::System::Com::COINIT_MULTITHREADED);
            let (w, h) = (TOOLBAR_W as i32, 600);
            let shot = |e: &mut Ed, name: &str| {
                let mut b = render(e, w, h);
                save_picture(&dir, name, &b);
                b.free();
            };
            let mut e = ed(640, 400);
            e.size = 0.6;
            e.drag = vec![(200.0, 100.0), (-120.0, 120.0), (-120.0, 260.0), (300.0, 280.0)];
            shot(&mut e, "editor-drawing");
            commit_drag(&mut e);
            e.tool = Tool::Pixel;
            e.size = 1.0;
            e.crop = R { l: 60, t: 40, r: 500, b: 400 };
            shot(&mut e, "editor-pixelate");
            e.drag = vec![(100.0, 60.0), (400.0, 200.0)];
            commit_drag(&mut e);
            press(&mut e, Btn::Tool(Tool::Erase));
            e.size = 0.6;
            for p in [(60.0, 300.0), (200.0, 180.0), (260.0, 265.0)] {
                erase_to(&mut e, w, h, p);
            }
            let (v, k) = view(&e, w, h);
            e.mouse = Some((v.l + (260.0 * k) as i32, v.t + (265.0 * k) as i32));
            shot(&mut e, "editor-erasing");
            commit_drag(&mut e);
            zoom_at(&mut e, w, h, 380, 260, 4.0);
            press(&mut e, Btn::Color(15));
            shot(&mut e, "editor-zoomed");
            unzoom(&mut e);
            press(&mut e, Btn::Own);
            let [_, sq, hue, _] = picker_parts(w, h, 1.0);
            drag_picker(&mut e, w, h, hue.l + 120, hue.t + 2, true);
            drag_picker(&mut e, w, h, sq.l + 150, sq.t + 40, true);
            shot(&mut e, "editor-picker");
            press(&mut e, Btn::Dropper);
            e.mouse = Some((w / 2, 200));
            shot(&mut e, "editor-dropper");
            for (n, iw, ih, w, h) in [("small", 314, 266, TOOLBAR_W as i32, 440), ("wide", 1920, 1080, 1600, 800), ("tall", 700, 1000, TOOLBAR_W as i32, 800)] {
                let mut e = ed(iw, ih);
                for deg in [0.0, 12.5] {
                    spin_at_once(&mut e, deg);
                    let mut b = render(&mut e, w, h);
                    save_picture(&dir, &format!("dial-{n}-{deg}"), &b);
                    b.free();
                }
            }
            // how long a frame takes while the dial turns a big picture, and letting it go
            let mut e = ed(3840, 2160);
            let t = std::time::Instant::now();
            start_spin(&mut e, 1600, 800, 0.0);
            let start = t.elapsed();
            let t = std::time::Instant::now();
            for i in 1..=20 {
                spin_to(&mut e, i as f32 * 2.0, false);
                render(&mut e, 1600, 800).free();
            }
            let frame = t.elapsed() / 20;
            let t = std::time::Instant::now();
            end_spin(&mut e);
            println!("3840x2160: start {start:?}, a frame {frame:?}, the end {:?}", t.elapsed());
        }
    }
}

/// Not a check but a measurement: `cargo test -- --ignored how_long`.
#[test]
#[ignore]
fn how_long_the_editor_takes_to_open() {
    unsafe {
        let _ = windows::Win32::System::Com::CoInitializeEx(None, windows::Win32::System::Com::COINIT_MULTITHREADED);
        let (w, h) = (1920u32, 1080u32);
        let px: Vec<u8> = (0..w * h).flat_map(|i| [(i % 251) as u8, (i / w % 253) as u8, (i / 977 % 255) as u8, 255]).collect();
        let path = std::env::temp_dir().join("awm-how-long.png");
        let mut t = crate::util::now_ms();
        let mut lap = |what: &str| {
            let n = crate::util::now_ms();
            println!("{what}: {:.0} ms", n - t);
            t = n;
        };
        ezimage::save_png(&path, &px, w, h).unwrap();
        lap("save");
        let (b, iw, ih) = ezimage::load_file(&path.to_string_lossy()).unwrap();
        lap("load");
        let mut e = new_ed(HWND::default(), 0, 1.0, Img::new(&b, iw, ih), None);
        lap("editor");
        render(&mut e, 1600, 900).free();
        lap("first picture");
        render(&mut e, 1600, 900).free();
        lap("next picture");
        let _ = std::fs::remove_file(path);
    }
}
