//! EZ Image's editor: a crop box with handles on the picture's edges (applied only when
//! copying or saving), pen, rectangle, line and pixelate in a few colours with a size slider, rotate, undo/redo, copy, and "Save as new" / "Overwrite".
//!
//! The image is edited at full resolution; the window shows it scaled to fit. Strokes are
//! previewed while dragging and drawn into the image when the mouse is let go.
use std::cell::RefCell;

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

const COLORS: [Col; 6] = [c(255, 255, 255), c(20, 20, 20), c(235, 70, 60), c(250, 200, 40), c(60, 190, 90), c(50, 130, 240)];
/// Stroke widths on screen (dip); in the image they are this divided by the view scale.
const SIZE_MIN: f32 = 2.0;
const SIZE_MAX: f32 = 28.0;
/// Pixelate block sizes (image px) per size setting.
const BLOCK_MIN: f32 = 4.0;
const BLOCK_MAX: f32 = 48.0;

const PEN: &str = "M7 14c-1.66 0-3 1.34-3 3 0 1.31-1.16 2-2 2 .92 1.22 2.49 2 4 2 2.21 0 4-1.79 4-4 0-1.66-1.34-3-3-3zm13.71-9.37l-1.34-1.34c-.39-.39-1.02-.39-1.41 0L9 12.25 11.75 15l8.96-8.96c.39-.39.39-1.02 0-1.41z";
const RECT_I: &str = "M18 4H6c-1.1 0-2 .9-2 2v12c0 1.1.9 2 2 2h12c1.1 0 2-.9 2-2V6c0-1.1-.9-2-2-2zm0 14H6V6h12v12z";
const LINE_I: &str = "M3.7 21.7L2.3 20.3 20.3 2.3l1.4 1.4z";
const GRID: &str = "M20 2H4c-1.1 0-2 .9-2 2v16c0 1.1.9 2 2 2h16c1.1 0 2-.9 2-2V4c0-1.1-.9-2-2-2zM8 20H4v-4h4v4zm0-6H4v-4h4v4zm0-6H4V4h4v4zm6 12h-4v-4h4v4zm0-6h-4v-4h4v4zm0-6h-4V4h4v4zm6 12h-4v-4h4v4zm0-6h-4v-4h4v4zm0-6h-4V4h4v4z";
const ROTATE: &str = "M15.55 5.55L11 1v3.07C7.06 4.56 4 7.92 4 12s3.05 7.44 7 7.93v-2.02c-2.84-.48-5-2.94-5-5.91s2.16-5.43 5-5.91V10l4.55-4.45zM19.93 11c-.17-1.39-.72-2.73-1.62-3.89l-1.42 1.42c.54.75.88 1.6 1.02 2.47h2.02zM13 17.9v2.02c1.39-.17 2.74-.71 3.9-1.61l-1.44-1.44c-.75.54-1.59.89-2.46 1.03zm3.89-2.42l1.42 1.41c.9-1.16 1.45-2.5 1.62-3.89h-2.02c-.14.87-.48 1.72-1.02 2.48z";
const UNDO: &str = "M12.5 8c-2.65 0-5.05.99-6.9 2.6L2 7v9h9l-3.62-3.62c1.39-1.16 3.16-1.88 5.12-1.88 3.54 0 6.55 2.31 7.6 5.5l2.37-.78C21.08 11.03 17.15 8 12.5 8z";
const REDO: &str = "M18.4 10.6C16.55 8.99 14.15 8 11.5 8c-4.65 0-8.58 3.03-9.96 7.22L3.9 16c1.05-3.19 4.05-5.5 7.6-5.5 1.95 0 3.73.72 5.12 1.88L13 16h9V7l-3.6 3.6z";
const COPY: &str = "M16 1H4c-1.1 0-2 .9-2 2v14h2V3h12V1zm3 4H8c-1.1 0-2 .9-2 2v14c0 1.1.9 2 2 2h11c1.1 0 2-.9 2-2V7c0-1.1-.9-2-2-2zm0 16H8V7h11v14z";
const CLOSE: &str = "M19 6.41L17.59 5 12 10.59 6.41 5 5 6.41 10.59 12 5 17.59 6.41 19 12 13.41 17.59 19 19 17.59 13.41 12z";
const CHECK: &str = "M9 16.17L4.83 12l-1.42 1.41L9 19 21 7l-1.41-1.41z";

#[derive(Clone, Copy, PartialEq, Eq, Hash)]
enum Tool {
    Pen,
    Rect,
    Line,
    Pixel,
}

#[derive(Clone, Copy, PartialEq, Eq, Hash)]
enum Btn {
    Tool(Tool),
    Rotate,
    Color(usize),
    Size,
    Undo,
    Redo,
    Copy,
    SaveNew,
    Overwrite,
    Close,
}

struct Img {
    px: Vec<u32>, // 0xAARRGGBB, straight alpha
    w: i32,
    h: i32,
}

impl Img {
    fn bytes(&self) -> Vec<u8> {
        self.px.iter().flat_map(|p| p.to_le_bytes()).collect()
    }
}

/// One undo step: the image before it (only when the step changed the pixels) and the crop.
struct Step {
    img: Option<Img>,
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

struct Ed {
    hwnd: HWND,
    id: u64,
    scale: f64,
    img: Img,
    /// what will be kept, in image pixels; applied only when copying or saving
    crop: R,
    crop_drag: Option<CropDrag>,
    undo: Vec<Step>,
    redo: Vec<Step>,
    tool: Tool,
    color: usize,
    /// the size slider, 0..1: stroke width, or the pixelate block size
    size: f32,
    slider_drag: bool,
    /// the image as shown: scaled to fit the canvas area
    disp: Vec<u32>,
    dw: i32,
    dh: i32,
    dirty_disp: bool,
    /// bumped whenever the shown picture is rebuilt
    gen: u64,
    /// the frame without the moving parts, and what it was drawn for
    base: Vec<u32>,
    base_key: u64,
    /// the dragged points so far (image coordinates)
    drag: Vec<(f32, f32)>,
    hot: Option<Btn>,
    /// a button just used shows a tick: (button, when)
    done: Option<(Btn, f64)>,
    /// edits since the last save (closing then needs a second click)
    unsaved: bool,
    close_armed: Option<f64>,
    font: isize,
    font_small: isize,
    tracking: bool,
}

thread_local! {
    static ED: RefCell<Option<Ed>> = const { RefCell::new(None) };
}

pub unsafe fn register(hinst: HINSTANCE) {
    let cls = WNDCLASSW { lpfnWndProc: Some(ed_proc), hInstance: hinst, lpszClassName: w!("AWMEzEdit"), hCursor: LoadCursorW(None, IDC_ARROW).unwrap_or_default(), ..Default::default() };
    RegisterClassW(&cls);
}

fn pad(s: f64) -> i32 {
    (14.0 * s) as i32
}
fn tb_h(s: f64) -> i32 {
    (44.0 * s) as i32
}

/// The canvas area inside a w x h editor window.
fn area(w: i32, h: i32, s: f64) -> R {
    let p = pad(s);
    R { l: p, t: p, r: w - p, b: h - p - tb_h(s) - p / 2 }
}

/// Where the image is drawn, and its scale (never above 1:1).
fn view(e: &Ed, w: i32, h: i32) -> (R, f32) {
    let a = area(w, h, e.scale);
    let k = (a.w() as f32 / e.img.w as f32).min(a.h() as f32 / e.img.h as f32).min(1.0);
    let (dw, dh) = (((e.img.w as f32 * k).round() as i32).max(1), ((e.img.h as f32 * k).round() as i32).max(1));
    let l = a.l + (a.w() - dw) / 2;
    let t = a.t + (a.h() - dh) / 2;
    (R { l, t, r: l + dw, b: t + dh }, k)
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
    for tool in [Tool::Pen, Tool::Rect, Tool::Line, Tool::Pixel] {
        v.push((cell(x, b), Btn::Tool(tool)));
        x += b;
    }
    x += gap;
    v.push((cell(x, b), Btn::Rotate));
    x += b + gap;
    let sw = (26.0 * s) as i32;
    for i in 0..COLORS.len() {
        v.push((cell(x, sw), Btn::Color(i)));
        x += sw;
    }
    x += gap;
    v.push((cell(x, (120.0 * s) as i32), Btn::Size));
    // right side, right to left
    let mut rx = w - p;
    rx -= b;
    v.push((cell(rx, b), Btn::Close));
    rx -= gap;
    let tw = (92.0 * s) as i32;
    rx -= tw;
    v.push((cell(rx, tw), Btn::Overwrite));
    rx -= tw;
    v.push((cell(rx, tw), Btn::SaveNew));
    rx -= gap + b;
    v.push((cell(rx, b), Btn::Copy));
    rx -= gap + b;
    v.push((cell(rx, b), Btn::Redo));
    rx -= b;
    v.push((cell(rx, b), Btn::Undo));
    v
}

/// Open an image from the gallery in the editor.
pub unsafe fn open(id: u64) {
    let Some((bytes, iw, ih)) = ezimage::load_file(&ezimage::path_of(id).to_string_lossy()) else { return };
    let px: Vec<u32> = bytes.chunks_exact(4).map(|b| u32::from_le_bytes([b[0], b[1], b[2], b[3]])).collect();
    open_img(id, px, iw, ih);
}

/// Test hook: the editor on a made-up gradient (id 0: nothing to overwrite, and it shows in captures).
pub unsafe fn open_test() {
    let (w, h) = (640u32, 400u32);
    let px = (0..w * h).map(|i| {
        let (x, y) = (i % w, i / w);
        0xFF00_0000 | ((x * 255 / w) << 16) | ((y * 255 / h) << 8) | 160
    }).collect();
    open_img(0, px, w, h);
}

unsafe fn open_img(id: u64, px: Vec<u32>, iw: u32, ih: u32) {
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
    let maxh = (mon.h() as f64 * 0.86) as i32 - 2 * p - bh - p / 2;
    let k = (maxw as f32 / iw as f32).min(maxh as f32 / ih as f32).min(1.0);
    let toolbar_w = (980.0 * scale) as i32;
    let w = ((iw as f32 * k) as i32 + 2 * p).max(toolbar_w).min(mon.w());
    let h = ((ih as f32 * k) as i32 + 2 * p + bh + p / 2).max((260.0 * scale) as i32);
    let (x, y) = (mon.l + (mon.w() - w) / 2, mon.t + (mon.h() - h) / 2);
    let hinst: HINSTANCE = windows::Win32::System::LibraryLoader::GetModuleHandleW(None).map(|m| m.into()).unwrap_or_default();
    let Ok(hwnd) = CreateWindowExW(if id == 0 { WS_EX_TOOLWINDOW | WS_EX_LAYERED | WS_EX_TOPMOST } else { WS_EX_TOOLWINDOW | WS_EX_LAYERED }, w!("AWMEzEdit"), w!("EZ Image editor"), WS_POPUP, x, y, w, h, None, None, Some(hinst), None) else {
        return;
    };
    if id != 0 {
        let _ = SetWindowDisplayAffinity(hwnd, WDA_EXCLUDEFROMCAPTURE);
    }
    ED.with(|e| {
        *e.borrow_mut() = Some(Ed {
            hwnd,
            id,
            scale,
            img: Img { px, w: iw as i32, h: ih as i32 },
            crop: R { l: 0, t: 0, r: iw as i32, b: ih as i32 },
            crop_drag: None,
            undo: Vec::new(),
            redo: Vec::new(),
            tool: Tool::Pen,
            color: 2,
            size: 0.2,
            slider_drag: false,
            disp: Vec::new(),
            dw: 0,
            dh: 0,
            dirty_disp: true,
            gen: 0,
            base: Vec::new(),
            base_key: 0,
            drag: Vec::new(),
            hot: None,
            done: None,
            unsaved: false,
            close_armed: None,
            font: make_font((13.0 * scale) as i32, 600),
            font_small: make_font((12.0 * scale) as i32, 400),
            tracking: false,
        })
    });
    popfx::bloom(hwnd, (x, y), (w as f32 / 2.0, h as f32 / 2.0));
    let _ = ShowWindow(hwnd, SW_SHOW);
    let _ = SetForegroundWindow(hwnd);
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

/// Antialiased strokes of radius `r` along the segments, each pixel covered once (no darker
/// joints where segments overlap).
fn stroke(img: &mut Img, segs: &[((f32, f32), (f32, f32))], r: f32, col: Col) {
    if segs.is_empty() {
        return;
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
        return;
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
    for y in t..bb {
        for x in l..rr {
            let a = cov[(y - t) as usize * bw + (x - l) as usize];
            if a > 0.0 {
                let i = (y * img.w + x) as usize;
                img.px[i] = over(img.px[i], col, a);
            }
        }
    }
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

/// Area-averaged copy of the image at `k` (k <= 1).
fn scaled(img: &Img, dw: i32, dh: i32) -> Vec<u32> {
    let mut out = vec![0u32; (dw * dh) as usize];
    let (fx, fy) = (img.w as f32 / dw as f32, img.h as f32 / dh as f32);
    for y in 0..dh {
        let (y0, y1) = ((y as f32 * fy) as i32, (((y + 1) as f32 * fy) as i32).max(y as i32 * 0 + (y as f32 * fy) as i32 + 1).min(img.h));
        for x in 0..dw {
            let (x0, x1) = ((x as f32 * fx) as i32, (((x + 1) as f32 * fx) as i32).max((x as f32 * fx) as i32 + 1).min(img.w));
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

// ---------- the window ----------

/// Stroke width on screen (dip) from the size slider.
fn width(e: &Ed) -> f32 {
    SIZE_MIN + e.size * (SIZE_MAX - SIZE_MIN)
}

/// Pixelate block size (image px) from the size slider.
fn block(e: &Ed) -> i32 {
    (BLOCK_MIN + e.size * (BLOCK_MAX - BLOCK_MIN)).round() as i32
}

/// The slider value under x.
fn slider_value(e: &Ed, w: i32, h: i32, x: i32) -> f32 {
    let Some(r) = toolbar(w, h, e.scale).into_iter().find(|(_, b)| *b == Btn::Size).map(|(r, _)| r) else { return e.size };
    let pad = 9.0 * e.scale as f32;
    ((x as f32 - r.l as f32 - pad) / (r.w() as f32 - 2.0 * pad)).clamp(0.0, 1.0)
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
        let crop = e.crop;
        record(e, Step { img: Some(old), crop });
        e.dirty_disp = true;
    }
}

/// Undo/redo: put `s` back, and return what it replaced.
fn swap(e: &mut Ed, s: Step) -> Step {
    let img = s.img.map(|i| std::mem::replace(&mut e.img, i));
    if img.is_some() {
        e.dirty_disp = true;
    }
    let crop = std::mem::replace(&mut e.crop, s.crop);
    Step { img, crop }
}

/// The picture as it will be kept: the image cut to the crop.
fn output(e: &Ed) -> Img {
    if e.crop == full(&e.img) {
        Img { px: e.img.px.clone(), w: e.img.w, h: e.img.h }
    } else {
        crop(&e.img, e.crop).unwrap_or(Img { px: e.img.px.clone(), w: e.img.w, h: e.img.h })
    }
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

fn commit_drag(e: &mut Ed, k: f32) {
    let pts = std::mem::take(&mut e.drag);
    if pts.len() < 2 {
        return;
    }
    let (a, b) = (pts[0], *pts.last().unwrap());
    let r = R { l: a.0.min(b.0).round() as i32, t: a.1.min(b.1).round() as i32, r: a.0.max(b.0).round() as i32, b: a.1.max(b.1).round() as i32 };
    let col = COLORS[e.color];
    let rad = (width(e) * e.scale as f32 / 2.0 / k).max(0.6);
    match e.tool {
        Tool::Pixel => {
            let block = block(e);
            if r.w() >= 2 && r.h() >= 2 {
                edit(e, |img| {
                    let mut n = Img { px: img.px.clone(), w: img.w, h: img.h };
                    pixelate(&mut n, r, block);
                    Some(n)
                });
            }
        }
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

unsafe fn press(e: &mut Ed, b: Btn) {
    match b {
        Btn::Tool(t) => e.tool = t,
        Btn::Color(i) => {
            e.color = i;
            if e.tool == Tool::Pixel {
                e.tool = Tool::Pen;
            }
        }
        Btn::Size => {}
        Btn::Rotate => {
            // the crop box turns with the picture
            let (h, c) = (e.img.h, e.crop);
            edit(e, |img| Some(rotate(img)));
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
        Btn::SaveNew => {
            let o = output(e);
            let bytes = o.bytes();
            if ezimage::save_to_pictures(&bytes, o.w as u32, o.h as u32).is_some() {
                ezimage::copy_pixels(&bytes, o.w as u32, o.h as u32); // saved and ready to paste
                ezimage::add_pixels(bytes, o.w as u32, o.h as u32);
                e.done = Some((b, now_ms()));
                e.unsaved = false;
            }
        }
        Btn::Overwrite => {
            if e.id == 0 {
                return; // the test picture has no file
            }
            let o = output(e);
            if ezimage::overwrite(e.id, &o.bytes(), o.w as u32, o.h as u32) {
                ezimage::copy_pixels(&o.bytes(), o.w as u32, o.h as u32); // saved and ready to paste
                crate::ezgallery::forget_thumb(e.id);
                e.done = Some((b, now_ms()));
                // the editor now holds what was saved (undo still brings the rest back)
                if e.crop != full(&e.img) {
                    let old = std::mem::replace(&mut e.img, o);
                    let crop = e.crop;
                    record(e, Step { img: Some(old), crop });
                    e.crop = full(&e.img);
                    e.dirty_disp = true;
                }
                e.unsaved = false;
            }
        }
        Btn::Close => {
            // unsaved edits: the first click asks (the button turns red), the second closes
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
    let mut rc = RECT::default();
    let _ = GetClientRect(e.hwnd, &mut rc);
    let (w, h) = (rc.right, rc.bottom);
    let s = e.scale;
    let sf = s as f32;
    let (vr, k) = view(e, w, h);
    if e.dirty_disp || e.dw != vr.w() || e.dh != vr.h() {
        e.disp = scaled(&e.img, vr.w(), vr.h());
        // see-through parts over a light checkerboard, worked out once (not every frame)
        let dw = vr.w();
        for (i, p) in e.disp.iter_mut().enumerate() {
            let (x, y) = (i as i32 % dw, i as i32 / dw);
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
        e.dw = vr.w();
        e.dh = vr.h();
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
        (w, h, e.gen, e.hot, e.tool, e.color, e.size.to_bits(), e.slider_drag, done, close_armed, e.undo.is_empty(), e.redo.is_empty()).hash(&mut hs);
        hs.finish()
    };
    if key != e.base_key || e.base.len() != (w * h) as usize {
    cv.fill(R { l: 0, t: 0, r: w, b: h }, BG);
    let a = area(w, h, s);
    cv.rrect(a, 6.0 * sf, WELL, 1.0);
    // the image (transparent parts show a light checkerboard)
    {
        let px = back.px_mut();
        for y in 0..e.dh {
            let i = ((vr.t + y) * w + vr.l) as usize;
            let s = (y * e.dw) as usize;
            px[i..i + e.dw as usize].copy_from_slice(&e.disp[s..s + e.dw as usize]);
        }
    }
    // toolbar
    for (r, b) in &tb {
        let (cx, cy) = ((r.l + r.r) as f32 / 2.0, (r.t + r.b) as f32 / 2.0);
        let hot = e.hot == Some(*b);
        let done = matches!(e.done, Some((d, t)) if d == *b && now - t < 900.0);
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
                let on = *i == e.color;
                let sz = if on || hot { 8.5 * sf } else { 7.5 * sf };
                if on {
                    cv.rrect(half(sz + 3.0 * sf), 5.0 * sf, c(255, 255, 255), 0.95);
                    cv.rrect(half(sz + 1.5 * sf), 4.0 * sf, BG, 1.0);
                }
                cv.rrect(half(sz), 3.0 * sf, c(120, 120, 120), 1.0);
                cv.rrect(half(sz - 1.0 * sf), 2.5 * sf, COLORS[*i], 1.0);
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
                if e.slider_drag {
                    // the stroke it will give, just above the knob
                    let d = (width(e) * sf / 2.0).max(1.0);
                    if e.tool == Tool::Pixel {
                        let bs = (block(e) as f32 * sf * 0.5).min(20.0 * sf);
                        let rr = R { l: (kx - bs / 2.0) as i32, t: (r.t as f32 - bs - 6.0 * sf) as i32, r: (kx + bs / 2.0) as i32, b: (r.t as f32 - 6.0 * sf) as i32 };
                        cv.rrect(rr, 2.0 * sf, c(255, 255, 255), 0.9);
                    } else {
                        cv.disc(kx, r.t as f32 - d - 6.0 * sf, d, COLORS[e.color], 1.0);
                    }
                }
            }
            Btn::SaveNew | Btn::Overwrite => {
                // one pill for the pair, split in the middle
                let first = *b == Btn::SaveNew;
                let pill = R { l: if first { r.l } else { r.l - 1 }, t: r.t, r: if first { r.r + 1 } else { r.r }, b: r.b };
                cv.rrect(pill, rad, c(255, 255, 255), if hot { 0.16 } else { 0.09 });
                if first {
                    cv.fill(R { l: r.r - 2, t: r.t, r: r.r + 1, b: r.b }, c(56, 56, 56));
                    cv.fill(R { l: r.r, t: r.t + (6.0 * sf) as i32, r: r.r + 1, b: r.b - (6.0 * sf) as i32 }, c(90, 90, 90));
                } else {
                    cv.fill(R { l: r.l - 1, t: r.t, r: r.l + 2, b: r.b }, c(56, 56, 56));
                }
                let label = if done { "Saved" } else if first { "Save as new" } else { "Overwrite" };
                text(back.dc, e.font_small, label, *r, TEXT, DT_CENTER | DT_VCENTER | DT_SINGLELINE);
            }
            _ => {
                if *b == Btn::Close && close_armed {
                    cv.rrect(*r, rad, RED, 0.9);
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
                let icon = if done {
                    CHECK
                } else {
                    match b {
                        Btn::Tool(Tool::Pen) => PEN,
                        Btn::Tool(Tool::Rect) => RECT_I,
                        Btn::Tool(Tool::Line) => LINE_I,
                        Btn::Tool(Tool::Pixel) => GRID,
                        Btn::Rotate => ROTATE,
                        Btn::Undo => UNDO,
                        Btn::Redo => REDO,
                        Btn::Copy => COPY,
                        _ => CLOSE,
                    }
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
        let lw = width(e) * sf;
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
    }
    // the crop: what is left out goes dark, and the box has handles on its corners and edges.
    // All straight, so it is plain rectangle fills: cheap enough for every mouse move
    {
        let (l, t, r, b) = crop_on_screen(e, vr, k);
        let (li, ti, ri, bi) = (l.round() as i32, t.round() as i32, r.round() as i32, b.round() as i32);
        let px = back.px_mut();
        for rr in [R { l: vr.l, t: vr.t, r: vr.r, b: ti }, R { l: vr.l, t: bi, r: vr.r, b: vr.b }, R { l: vr.l, t: ti, r: li, b: bi }, R { l: ri, t: ti, r: vr.r, b: bi }] {
            shade(px, w, h, rr, 0, 102); // 40% of the colour left
        }
        let white = c(255, 255, 255);
        if e.crop_drag.is_some() {
            // thirds, while the box is being sized
            for i in 1..3 {
                let fx = li + (ri - li) * i / 3;
                let fy = ti + (bi - ti) * i / 3;
                shade(px, w, h, R { l: fx, t: ti, r: fx + 1, b: bi }, white, 90);
                shade(px, w, h, R { l: li, t: fy, r: ri, b: fy + 1 }, white, 90);
            }
        }
        let bw = ((1.5 * sf).round() as i32).max(1);
        for rr in [R { l: li, t: ti, r: ri, b: ti + bw }, R { l: li, t: bi - bw, r: ri, b: bi }, R { l: li, t: ti, r: li + bw, b: bi }, R { l: ri - bw, t: ti, r: ri, b: bi }] {
            shade(px, w, h, rr, white, 245);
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
            shade(px, w, h, rr, white, 256);
        }
    }
    // the image's size, and what a click on the close button would lose
    let msg = if close_armed { "Unsaved changes: click again to close".to_string() } else { format!("{} × {}", e.crop.w(), e.crop.h()) };
    let last_tool = tb.iter().filter(|(_, b)| *b == Btn::Size).map(|(r, _)| r.r).max().unwrap_or(0);
    let first_right = tb.iter().filter(|(_, b)| *b == Btn::Undo).map(|(r, _)| r.l).next().unwrap_or(w);
    let tr = tb.first().map(|(r, _)| *r).unwrap_or_default();
    text(back.dc, e.font_small, &msg, R { l: last_tool + (12.0 * s) as i32, t: tr.t, r: first_right - (8.0 * s) as i32, b: tr.b }, if close_armed { RED } else { DIM }, DT_CENTER | DT_VCENTER | DT_SINGLELINE | DT_END_ELLIPSIS);
    let _ = e.font;
    popfx::present(e.hwnd, &back, s);
    back.free();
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
                    e.hot = toolbar(w, h, e.scale).iter().find(|(r, _)| x >= r.l && x < r.r && y >= r.t && y < r.b).map(|(_, b)| *b);
                    if e.crop_drag.is_some() {
                        let (vr, k) = view(e, w, h);
                        let p = ((x - vr.l) as f32 / k, (y - vr.t) as f32 / k);
                        drag_crop(e, (p.0.clamp(0.0, e.img.w as f32), p.1.clamp(0.0, e.img.h as f32)));
                    }
                    if e.slider_drag {
                        e.size = slider_value(e, w, h, x);
                    }
                    if !e.drag.is_empty() {
                        let (vr, k) = view(e, w, h);
                        let mut p = (((x - vr.l) as f32 / k).clamp(0.0, e.img.w as f32), ((y - vr.t) as f32 / k).clamp(0.0, e.img.h as f32));
                        // Shift: lines keep to the 8 directions (and boxes stay square)
                        if GetKeyState(VK_SHIFT.0 as i32) < 0 && matches!(e.tool, Tool::Line | Tool::Rect | Tool::Pixel) {
                            let o = e.drag[0];
                            let (dx, dy) = (p.0 - o.0, p.1 - o.1);
                            if e.tool == Tool::Line {
                                let ang = (dy.atan2(dx) / std::f32::consts::FRAC_PI_4).round() * std::f32::consts::FRAC_PI_4;
                                let len = (dx * dx + dy * dy).sqrt();
                                let (ux, uy) = (ang.cos(), ang.sin());
                                // as long as it can be inside the picture
                                let lim = |u: f32, o: f32, max: f32| if u > 1e-4 { (max - o) / u } else if u < -1e-4 { -o / u } else { f32::MAX };
                                let len = len.min(lim(ux, o.0, e.img.w as f32)).min(lim(uy, o.1, e.img.h as f32));
                                p = (o.0 + ux * len, o.1 + uy * len);
                            } else {
                                let m = dx.abs().max(dy.abs());
                                p = ((o.0 + m * dx.signum()).clamp(0.0, e.img.w as f32), (o.1 + m * dy.signum()).clamp(0.0, e.img.h as f32));
                            }
                        }
                        if e.tool == Tool::Pen {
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
                    // drags may start anywhere on the canvas area (clamped to the image)
                    let a = area(w, h, e.scale);
                    let slider = toolbar(w, h, e.scale).into_iter().find(|(_, b)| *b == Btn::Size).map(|(r, _)| r);
                    if let Some(sr) = slider.filter(|r| x >= r.l && x < r.r && y >= r.t && y < r.b) {
                        let _ = sr;
                        e.slider_drag = true;
                        e.size = slider_value(e, w, h, x);
                        SetCapture(hwnd);
                    } else if x >= a.l && x < a.r && y >= a.t && y < a.b {
                        let p = (((x - vr.l) as f32 / k).clamp(0.0, e.img.w as f32), ((y - vr.t) as f32 / k).clamp(0.0, e.img.h as f32));
                        // the crop's handles size it; anywhere else draws
                        if let Some(grab) = crop_hit(e, vr, k, x, y) {
                            e.crop_drag = Some(CropDrag { grab, from: p, start: e.crop, fresh: false });
                        } else {
                            e.drag = vec![p];
                        }
                        SetCapture(hwnd);
                    }
                }
            });
            LRESULT(0)
        }
        WM_LBUTTONUP => {
            let (x, y) = xy(lp);
            let (w, h) = size();
            let _ = ReleaseCapture();
            ED.with(|e| {
                if let Some(e) = e.borrow_mut().as_mut() {
                    if e.slider_drag {
                        e.slider_drag = false;
                    } else if e.crop_drag.is_some() {
                        end_crop(e);
                    } else if !e.drag.is_empty() {
                        let (_, k) = view(e, w, h);
                        commit_drag(e, k);
                    } else if let Some((_, b)) = toolbar(w, h, e.scale).into_iter().find(|(r, _)| x >= r.l && x < r.r && y >= r.t && y < r.b) {
                        press(e, b);
                        SetTimer(Some(hwnd), 1, 30, None);
                    }
                }
            });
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
                    let (vr, k) = view(e, w, h);
                    let a = area(w, h, e.scale);
                    let in_canvas = p.x >= a.l && p.x < a.r && p.y >= a.t && p.y < a.b;
                    match crop_hit(e, vr, k, p.x, p.y) {
                        Some(g) => Some(grab_cursor(g)),
                        None if in_canvas => Some(IDC_CROSS),
                        None => None,
                    }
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
            let btn = match key {
                k if k == VK_ESCAPE.0 => Some(Btn::Close),
                k if ctrl && k == b'Z' as u16 && shift => Some(Btn::Redo),
                k if ctrl && k == b'Z' as u16 => Some(Btn::Undo),
                k if ctrl && k == b'Y' as u16 => Some(Btn::Redo),
                k if ctrl && k == b'C' as u16 => Some(Btn::Copy),
                k if ctrl && k == b'S' as u16 => Some(Btn::Overwrite),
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
        WM_DESTROY => {
            ED.with(|e| {
                let mut b = e.borrow_mut();
                if b.as_ref().map(|e| e.hwnd == hwnd).unwrap_or(false) {
                    if let Some(e) = b.take() {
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
