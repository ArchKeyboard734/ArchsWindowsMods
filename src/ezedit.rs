//! EZ Image's editor: a crop box with handles on the picture's edges (applied only when
//! saving), pen, rectangle, line and pixelate in a range of colours with a size slider, an eraser
//! that takes away only what was drawn (also what was drawn an earlier time: it is kept as a layer
//! of its own), rotate, undo/redo and save. It starts with the tool, colour and sizes used last. Clicking anywhere outside it saves and closes it; its X closes it without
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

/// One undo step: the image before it, with its clean one (only when the step changed the pixels),
/// and the crop.
struct Step {
    img: Option<(Img, Rc<Img>)>,
    crop: R,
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
    /// what will be kept, in image pixels; applied only when copying or saving
    crop: R,
    crop_drag: Option<CropDrag>,
    undo: Vec<Step>,
    redo: Vec<Step>,
    tool: Tool,
    /// the last tool that draws in a colour: picking a colour goes back to it
    shape: Tool,
    color: usize,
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
const TOOLBAR_W: f64 = 980.0;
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

/// The scale that fits the image in the canvas area (never above 1:1).
fn fit(e: &Ed, a: R) -> f32 {
    (a.w() as f32 / e.img.w as f32).min(a.h() as f32 / e.img.h as f32).min(1.0)
}

/// Zoomed in, there is empty space around the image to move into: with it, it is this many times
/// its size, and always enough to get a corner to the middle of the canvas area.
const ROOM: f32 = 2.0;

/// Where the image is drawn (zoomed in, that can be past the canvas area), and its scale.
fn view(e: &Ed, w: i32, h: i32) -> (R, f32) {
    let a = area(w, h, e.scale);
    let k = fit(e, a) * e.zoom;
    let (dw, dh) = (((e.img.w as f32 * k).round() as i32).max(1), ((e.img.h as f32 * k).round() as i32).max(1));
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
    x += COLOR_COLS as i32 * sw + gap / 2;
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
    let maxw = (mon.w() as f64 * 0.88) as i32 - 2 * p;
    let chrome = top_h(scale) + bh + p + p / 2;
    let maxh = (mon.h() as f64 * 0.86).min(HEIGHT_MAX * scale) as i32 - chrome;
    let k = (maxw as f32 / iw as f32).min(maxh as f32 / ih as f32).min(1.0);
    let toolbar_w = (TOOLBAR_W * scale) as i32;
    let w = ((iw as f32 * k) as i32 + 2 * p).max(toolbar_w).min(mon.w());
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
        crop: full(&img),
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

/// `shown`, with see-through parts over a light checkerboard that starts at `o`.
fn flat(img: &Img, vr: R, vis: R, o: (i32, i32)) -> Vec<u32> {
    let mut px = shown(img, vr, vis);
    let dw = vis.w();
    for (i, p) in px.iter_mut().enumerate() {
        let (x, y) = (i as i32 % dw + vis.l - o.0, i as i32 / dw + vis.t - o.1);
        let pa = *p >> 24;
        if pa == 255 {
            *p &= 0x00FF_FFFF;
        } else {
            let chk: u32 = if ((x / 8) + (y / 8)) % 2 == 0 { 0xC8 } else { 0xF0 };
            let q = *p;
            let mix = |sh: u32| ((((q >> sh) & 255) * pa + chk * (255 - pa)) / 255) << sh;
            *p = mix(16) | mix(8) | mix(0);
        }
    }
    px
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
/// each kind of tool in px ("line 1 3 13 22"). Not that the eraser or pixelate was in use: a new
/// picture has nothing to erase yet.
fn brush(e: &Ed) -> String {
    let mut sizes = e.sizes;
    sizes[e.tool.kind()] = e.size;
    let name = NAMES.iter().find(|n| n.0 == e.shape).map_or("pen", |n| n.1);
    let [a, b, c] = [0, 1, 2].map(|k| px_for(k, sizes[k]));
    format!("{name} {} {a} {b} {c}", e.color)
}

/// Go on with a `brush`. What can't be read in it stays as it is.
fn pick_up(e: &mut Ed, s: &str) {
    let mut f = s.split_whitespace();
    if let Some(n) = f.next().and_then(|n| NAMES.iter().find(|x| x.1 == n)) {
        (e.tool, e.shape) = (n.0, n.0);
    }
    if let Some(c) = f.next().and_then(|c| c.parse().ok()).filter(|c| *c < COLORS.len()) {
        e.color = c;
    }
    for (k, v) in f.take(3).enumerate() {
        if let Some(px) = v.parse::<f32>().ok().filter(|v| v.is_finite()) {
            e.sizes[k] = slider_for(k, px);
        }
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
}

fn edit(e: &mut Ed, f: impl FnOnce(&Img) -> Option<Img>) {
    if let Some(n) = f(&e.img) {
        let old = std::mem::replace(&mut e.img, n);
        let s = Step { img: Some((old, e.clean.clone())), crop: e.crop };
        record(e, s);
        e.dirty_disp = true;
    }
}

/// Undo/redo: put `s` back, and return what it replaced.
fn swap(e: &mut Ed, s: Step) -> Step {
    let img = s.img.map(|(i, c)| (std::mem::replace(&mut e.img, i), std::mem::replace(&mut e.clean, c)));
    if img.is_some() {
        e.dirty_disp = true;
    }
    let crop = std::mem::replace(&mut e.crop, s.crop);
    Step { img, crop }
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
            record(e, Step { img: None, crop: d.start });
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
    let px = flat(&e.img, vr, part, (vis.l, vis.t));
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
    if let Some(old) = e.before.take() {
        if old.px != e.img.px {
            let s = Step { img: Some((old, e.clean.clone())), crop: e.crop };
            record(e, s);
        }
        return;
    }
    if pts.len() < 2 {
        return;
    }
    let (a, b) = (pts[0], *pts.last().unwrap());
    let r = R { l: a.0.min(b.0).round() as i32, t: a.1.min(b.1).round() as i32, r: a.0.max(b.0).round() as i32, b: a.1.max(b.1).round() as i32 };
    let col = COLORS[e.color];
    let rad = width(e) / 2.0;
    match e.tool {
        Tool::Pixel => {
            let block = width(e) as i32;
            if r.w() >= 2 && r.h() >= 2 {
                edit(e, |img| {
                    let mut n = Img { px: img.px.clone(), w: img.w, h: img.h };
                    pixelate(&mut n, r, block);
                    Some(n)
                });
                pixelate(Rc::make_mut(&mut e.clean), r, block);
            }
        }
        Tool::Erase => {} // (done while dragging)
        Tool::Pen => {
            let segs: Vec<_> = pts.windows(2).map(|w| (w[0], w[1])).collect();
            edit(e, |img| {
                let mut n = Img { px: img.px.clone(), w: img.w, h: img.h };
                stroke(&mut n, &segs, rad, col);
                Some(n)
            });
        }
        Tool::Line => edit(e, |img| {
            let mut n = Img { px: img.px.clone(), w: img.w, h: img.h };
            stroke(&mut n, &[(a, b)], rad, col);
            Some(n)
        }),
        Tool::Rect => {
            if r.w() >= 2 && r.h() >= 2 {
                let (l, t, rr, bb) = (r.l as f32, r.t as f32, r.r as f32, r.b as f32);
                let segs = [((l, t), (rr, t)), ((rr, t), (rr, bb)), ((rr, bb), (l, bb)), ((l, bb), (l, t))];
                edit(e, |img| {
                    let mut n = Img { px: img.px.clone(), w: img.w, h: img.h };
                    stroke(&mut n, &segs, rad, col);
                    Some(n)
                });
            }
        }
    }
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
    match b {
        Btn::Tool(t) => take(e, t),
        Btn::Color(i) => {
            e.color = i;
            take(e, e.shape);
        }
        Btn::Size => {}
        Btn::Rotate => {
            // the crop box turns with the picture
            let (h, c) = (e.img.h, e.crop);
            edit(e, |img| Some(rotate(img)));
            e.clean = Rc::new(rotate(&e.clean));
            e.crop = R { l: h - c.b, t: c.l, r: h - c.t, b: c.r };
            e.center = (h as f32 - e.center.1, e.center.0);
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
        e.disp = flat(&e.img, vr, vis, (vis.l, vis.t)); // once, not every frame
        e.disp_for = (vr, vis);
        e.dirty_disp = false;
        e.gen += 1;
    }
    let mut back = Back::new(w, h);
    let cv = back.canvas();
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
        (w, h, e.gen, e.hot, e.tool, e.color, e.size.to_bits(), e.slider_drag, done, (close_armed, e.restore.is_some()), e.undo.is_empty(), e.redo.is_empty()).hash(&mut hs);
        hs.finish()
    };
    if key != e.base_key || e.base.len() != (w * h) as usize {
    // a line around the window, so it stands out from whatever dark thing is behind it
    let bw = ((1.5 * sf).round() as i32).max(1);
    cv.fill(R { l: 0, t: 0, r: w, b: h }, EDGE);
    cv.rrect(R { l: bw, t: bw, r: w - bw, b: h - bw }, popfx::RADIUS as f32 * sf - bw as f32, BG, 1.0);
    cv.rrect(a, 6.0 * sf, WELL, 1.0);
    // the image (transparent parts show a light checkerboard)
    {
        let px = back.px_mut();
        let dw = vis.w().max(0) as usize;
        for y in 0..vis.h().max(0) {
            let i = ((vis.t + y) * w + vis.l) as usize;
            let s = y as usize * dw;
            px[i..i + dw].copy_from_slice(&e.disp[s..s + dw]);
        }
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
                    cv.disc(sx, cy, d, COLORS[e.color], 1.0);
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
    // what is being dragged
    if e.drag.len() >= 2 {
        let to = |p: (f32, f32)| (vr.l as f32 + p.0 * k, vr.t as f32 + p.1 * k);
        let col = COLORS[e.color];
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
            shade(px, w, h, cut(rr, a), 0, 102); // 40% of the colour left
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
    // the eraser: a ring as big as what it takes away, dark and light so it shows on anything
    if let Some((x, y)) = e.mouse.filter(|m| e.tool == Tool::Erase && e.crop_drag.is_none() && e.pan.is_none() && within(&a, m.0, m.1)) {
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
    back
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
                    let slider = toolbar(w, h, e.scale).into_iter().find(|(_, b)| *b == Btn::Size).map(|(r, _)| r);
                    if let Some(sr) = slider.filter(|r| x >= r.l && x < r.r && y >= r.t && y < r.b) {
                        let _ = sr;
                        e.slider_drag = true;
                        e.size = slider_value(e, w, h, x);
                        SetCapture(hwnd);
                    } else if within(&a, x, y) && GetKeyState(VK_SPACE.0 as i32) < 0 {
                        settle(e, w, h);
                        e.pan = Some(((x, y), e.center));
                        SetCapture(hwnd);
                    } else if within(&a, x, y) {
                        let p = ((x - vr.l) as f32 / k, (y - vr.t) as f32 / k);
                        // the crop's handles size it; anywhere else draws
                        if let Some(grab) = crop_hit(e, vr, k, x, y) {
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
                    let busy = !e.drag.is_empty() || e.crop_drag.is_some() || e.slider_drag || e.pan.is_some();
                    // (past the edge of the canvas too: that is where its corners are pointed at)
                    let on_button = toolbar(w, h, e.scale).iter().any(|(r, _)| within(r, p.x, p.y));
                    if !busy && within(&size_area(w, h, e.scale), p.x, p.y) {
                        scroll_size(e, d);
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
                    if e.drag.is_empty() && e.crop_drag.is_none() && !e.slider_drag && within(&area(w, h, e.scale), x, y) {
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
                    let in_canvas = within(&area(w, h, e.scale), p.x, p.y);
                    if e.pan.is_some() || (in_canvas && GetKeyState(VK_SPACE.0 as i32) < 0) {
                        return Some(IDC_SIZEALL);
                    }
                    if !in_canvas {
                        return None; // zoomed in, the picture goes on behind the toolbar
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
        }
    }
}
