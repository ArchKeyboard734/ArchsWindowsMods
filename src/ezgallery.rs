//! EZ Image's gallery (flicked out of the taskbar's scissors).
//!
//! It is a grid of the recent images, newest first, each shown whole. Hovering an image shows
//! its buttons: copy (top left), pin (top right), save to Downloads (bottom left) and delete to
//! the Recycle Bin (bottom right, red). Clicking the image itself opens it in the editor.
//! Everything is square: the buttons fill the tile's corners, rounded only towards its middle.
use std::cell::RefCell;
use std::collections::HashMap;
use std::sync::Mutex;

use windows::core::w;
use windows::Win32::Foundation::*;
use windows::Win32::Graphics::Gdi::*;
use windows::Win32::System::Com::{CoInitializeEx, COINIT_MULTITHREADED};
use windows::Win32::UI::Input::KeyboardAndMouse::*;
use windows::Win32::UI::WindowsAndMessaging::*;

use crate::canvas::{c, make_font, text, Back, Col};
use crate::ezimage::{self, Item};
use crate::popfx;
use crate::taskbar::Edge;
use crate::util::*;

/// The gallery's size, as a part of the screen it is on: 85% of a quarter of it (a corner), and
/// one more row of images high.
const PART: f64 = 0.5 * 0.85;
/// Tiles are about this wide (as many as fit, stretched to fill the row), and this much as high.
const TILE_W: f64 = 176.0;
const TILE_ASPECT: f64 = 0.68;
const GAP: f64 = 8.0;
const PAD: f64 = 12.0;
const HEAD: f64 = 44.0;
const BTN: f64 = 28.0;

const BG: Col = c(32, 32, 32);
const TILE: Col = c(46, 46, 46);
const TILE_EDGE: Col = c(110, 110, 110);
const TEXT: Col = c(236, 236, 236);
const DIM: Col = c(150, 150, 150);
const RED: Col = c(196, 66, 58);

const COPY: &str = "M16 1H4c-1.1 0-2 .9-2 2v14h2V3h12V1zm3 4H8c-1.1 0-2 .9-2 2v14c0 1.1.9 2 2 2h11c1.1 0 2-.9 2-2V7c0-1.1-.9-2-2-2zm0 16H8V7h11v14z";
const DOWN: &str = "M20 12l-1.41-1.41L13 16.17V4h-2v12.17l-5.58-5.59L4 12l8 8 8-8z";
const TRASH: &str = "M6 19c0 1.1.9 2 2 2h8c1.1 0 2-.9 2-2V7H6v12zM19 4h-3.5l-1-1h-5l-1 1H5v2h14V4z";
const CHECK: &str = "M9 16.17L4.83 12l-1.42 1.41L9 19 21 7l-1.41-1.41z";
const SCISSORS: &str = "M9.64 7.64c.23-.5.36-1.05.36-1.64 0-2.21-1.79-4-4-4S2 3.79 2 6s1.79 4 4 4c.59 0 1.14-.13 1.64-.36L10 12l-2.36 2.36C7.14 14.13 6.59 14 6 14c-2.21 0-4 1.79-4 4s1.79 4 4 4 4-1.79 4-4c0-.59-.13-1.14-.36-1.64L12 14l7 7h3v-1L9.64 7.64zM6 8c-1.1 0-2-.89-2-2s.9-2 2-2 2 .89 2 2-.9 2-2 2zm0 12c-1.1 0-2-.89-2-2s.9-2 2-2 2 .89 2 2-.9 2-2 2zm6-7.5c-.28 0-.5-.22-.5-.5s.22-.5.5-.5.5.22.5.5-.22.5-.5.5zM19 3l-6 6 2 2 7-7V3z";
const PIN: &str = "M16 9V4h1c.55 0 1-.45 1-1s-.45-1-1-1H7c-.55 0-1 .45-1 1s.45 1 1 1h1v5c0 1.66-1.34 3-3 3v2h5.97v7l1 1 1-1v-7H19v-2c-1.66 0-3-1.34-3-3z";
const UNPIN: &str = "M2 5.27L3.28 4L20 20.72L18.73 22L12.8 16.07V22H11.2V16H6V14L8 12V11.27L2 5.27zM16 12L18 14V16H17.82L8 6.18V4H7V2H17V4H16V12z";
const PAUSE: &str = "M6 19h4V5H6v14zm8-14v14h4V5h-4z";
const PLAY: &str = "M8 5v14l11-7z";
const SWEEP: &str = "M15 16h4v2h-4zm0-8h7v2h-7zm0 4h6v2h-6zM3 18c0 1.1.9 2 2 2h6c1.1 0 2-.9 2-2V8H3v10zM14 5h-3l-1-1H6L5 5H2v2h12z";

const CLOCK: &str = "M15 1H9v2h6V1zm-4 13h2V8h-2v6zm8.03-6.61l1.42-1.42c-.43-.51-.9-.99-1.41-1.41l-1.42 1.42C16.07 4.74 14.12 4 12 4c-4.97 0-9 4.03-9 9s4.02 9 9 9 9-4.03 9-9c0-2.12-.74-4.07-1.97-5.61zM12 20c-3.87 0-7-3.13-7-7s3.13-7 7-7 7 3.13 7 7-3.13 7-7 7z";

const WM_THUMBS: u32 = WM_APP + 2;
const TIMER_ANIM: usize = 1;

/// Thumbnails by (image, width, height), straight ARGB.
static THUMBS: Mutex<Option<HashMap<(u64, i32, i32), Vec<u32>>>> = Mutex::new(None);

#[derive(Clone, Copy, PartialEq)]
enum Hot {
    Tile(u64, Option<u8>), // the image, and which button (0 copy, 1 pin, 2 download, 3 delete)
    Snip,
    /// the delay before a snip, and whether it stays on after one
    Delay,
    Keep,
    Pause,
    Clear,
    /// the scissors on the taskbar are as small as a tray icon
    Small,
}

/// The header's buttons from right to left, and how wide each is.
const HEADER: [(Hot, f64); 6] = [(Hot::Snip, 30.0), (Hot::Delay, 62.0), (Hot::Keep, 72.0), (Hot::Pause, 30.0), (Hot::Clear, 30.0), (Hot::Small, 30.0)];

struct Tile {
    x: f32,
    y: f32,
    a: f32,     // appear (0..1)
    hover: f32, // its buttons fade in
    dying: bool,
}

/// The grid's measures, in pixels.
#[derive(Clone, Copy)]
struct Lay {
    cols: i32,
    tw: i32,
    th: i32,
    gap: i32,
    pad: i32,
    head: i32,
}

struct Gallery {
    hwnd: HWND,
    scale: f64,
    lay: Lay,
    items: Vec<Item>,
    tiles: HashMap<u64, Tile>,
    hot: Option<Hot>,
    scroll: f32,
    scroll_to: f32,
    /// a button just used shows a tick for a moment: (image, button, when)
    done: Option<(u64, u8, f64)>,
    t: f64,
    font_title: isize,
    font_small: isize,
    /// "Clear all" was clicked once: a second click within a moment clears
    clear_armed: Option<f64>,
    /// pressed on an image: dragging it from here takes it out of the gallery
    press: Option<(u64, i32, i32)>,
    tracking: bool,
}

thread_local! {
    static GAL: RefCell<Option<Gallery>> = const { RefCell::new(None) };
    static CLOSED_AT: RefCell<f64> = const { RefCell::new(0.0) };
}

pub unsafe fn register(hinst: HINSTANCE) {
    let cls = WNDCLASSW { lpfnWndProc: Some(gal_proc), hInstance: hinst, lpszClassName: w!("AWMGallery"), hCursor: LoadCursorW(None, IDC_ARROW).unwrap_or_default(), ..Default::default() };
    RegisterClassW(&cls);
}

pub fn is_open() -> bool {
    GAL.with(|g| g.try_borrow().map(|g| g.is_some()).unwrap_or(false))
}

/// Closed in the last moment (the click that closed it shouldn't open it again).
pub fn just_closed() -> bool {
    CLOSED_AT.with(|t| now_ms() - *t.borrow() < 250.0)
}

/// The grid in a gallery `w` wide.
fn lay_out(w: i32, s: f64) -> Lay {
    let (gap, pad) = ((GAP * s).round() as i32, (PAD * s).round() as i32);
    let room = w - 2 * pad + gap;
    let cols = (room as f64 / (TILE_W * s + gap as f64)).round().max(2.0) as i32;
    let tw = room / cols - gap;
    Lay { cols, tw, th: (tw as f64 * TILE_ASPECT).round() as i32, gap, pad, head: (HEAD * s).round() as i32 }
}

fn content_h(n: usize, l: &Lay) -> i32 {
    let rows = (n as i32 + l.cols - 1) / l.cols;
    l.head + rows * (l.th + l.gap) - l.gap + l.pad
}

/// Where tile `i` sits in the scrolled content (window coordinates before scrolling).
fn tile_pos(i: usize, l: &Lay) -> (f32, f32) {
    let (col, row) = (i as i32 % l.cols, i as i32 / l.cols);
    ((l.pad + col * (l.tw + l.gap)) as f32, (l.head + row * (l.th + l.gap)) as f32)
}

/// Open the gallery beside the bar, flying out from behind it at `anchor` (the scissors).
pub unsafe fn open(anchor: R, edge: Edge, scale: f64) {
    if is_open() {
        close();
        return;
    }
    crate::screen::warm(); // for its Snip button
    let items = ezimage::items();
    let mons = monitors();
    let (mon, screen) = mons.get(best_monitor(&mons, anchor)).map(|m| (m.work, m.full)).unwrap_or((anchor, anchor));
    // always the same size, the shape of the screen, however many images there are
    let w = (screen.w() as f64 * PART).round() as i32;
    let lay = lay_out(w, scale);
    let h = ((screen.h() as f64 * PART).round() as i32 + lay.th + lay.gap).min(mon.h() - (12.0 * scale) as i32);
    let bar = popfx::bar_rect_at(anchor).unwrap_or(anchor);
    let g6 = (6.0 * scale) as i32;
    let (mut x, mut y) = match edge {
        Edge::Left => (bar.r + g6, (anchor.t + anchor.b) / 2 - h / 2),
        Edge::Right => (bar.l - g6 - w, (anchor.t + anchor.b) / 2 - h / 2),
        Edge::Top => ((anchor.l + anchor.r) / 2 - w / 2, bar.b + g6),
        Edge::Bottom => ((anchor.l + anchor.r) / 2 - w / 2, bar.t - g6 - h),
    };
    x = x.clamp(mon.l + g6, (mon.r - w - g6).max(mon.l + g6));
    y = y.clamp(mon.t + g6, (mon.b - h - g6).max(mon.t + g6));
    let (sx, sy) = popfx::tucked(edge, bar, x, y, w, h);
    let hinst: HINSTANCE = windows::Win32::System::LibraryLoader::GetModuleHandleW(None).map(|m| m.into()).unwrap_or_default();
    let Ok(hwnd) = CreateWindowExW(WS_EX_TOOLWINDOW | WS_EX_TOPMOST | WS_EX_LAYERED, w!("AWMGallery"), w!("EZ Image"), WS_POPUP, sx, sy, w, h, None, None, Some(hinst), None) else {
        return;
    };
    // never in a snip of its own
    let _ = SetWindowDisplayAffinity(hwnd, WDA_EXCLUDEFROMCAPTURE);
    GAL.with(|g| *g.borrow_mut() = Some(new_gallery(hwnd, scale, lay, items)));
    request_thumbs(hwnd);
    popfx::fly(hwnd, edge, bar, (sx, sy), (x, y));
    let _ = ShowWindow(hwnd, SW_SHOW);
    let _ = SetForegroundWindow(hwnd);
}

unsafe fn new_gallery(hwnd: HWND, scale: f64, lay: Lay, items: Vec<Item>) -> Gallery {
    let mut tiles = HashMap::new();
    for (i, it) in items.iter().enumerate() {
        let (tx, ty) = tile_pos(i, &lay);
        tiles.insert(it.id, Tile { x: tx, y: ty, a: 1.0, hover: 0.0, dying: false });
    }
    Gallery {
        hwnd,
        scale,
        lay,
        items,
        tiles,
        hot: None,
        scroll: 0.0,
        scroll_to: 0.0,
        done: None,
        t: now_ms(),
        font_title: make_font((15.0 * scale) as i32, 600),
        font_small: make_font((12.0 * scale) as i32, 400),
        tracking: false,
        clear_armed: None,
        press: None,
    }
}

pub unsafe fn close() {
    let h = GAL.with(|g| g.borrow().as_ref().map(|g| g.hwnd));
    if let Some(h) = h {
        if !popfx::closing(h) {
            CLOSED_AT.with(|t| *t.borrow_mut() = now_ms());
            popfx::dismiss(h);
        }
    }
}

/// The list changed (a new copy or snip): new images slide in at the front.
pub fn refresh() {
    unsafe {
        let Some((hwnd, lay)) = GAL.with(|g| g.borrow().as_ref().map(|g| (g.hwnd, g.lay))) else { return };
        let items = ezimage::items();
        GAL.with(|g| {
            if let Some(g) = g.borrow_mut().as_mut() {
                for (i, it) in items.iter().enumerate() {
                    let (tx, ty) = tile_pos(i, &lay);
                    g.tiles.entry(it.id).or_insert(Tile { x: tx, y: ty, a: 0.0, hover: 0.0, dying: false });
                }
                for (id, t) in g.tiles.iter_mut() {
                    if !items.iter().any(|i| i.id == *id) {
                        t.dying = true;
                    }
                }
                g.items = items;
                // (fewer images: not scrolled past the last row)
                let mut rc = RECT::default();
                let _ = GetClientRect(hwnd, &mut rc);
                g.scroll_to = g.scroll_to.min(max_scroll(g, rc.bottom));
            }
        });
        request_thumbs(hwnd);
        kick(hwnd);
    }
}

/// An image changed (edited and overwritten): its thumbnail is made again.
pub fn forget_thumb(id: u64) {
    if let Some(m) = THUMBS.lock().unwrap().as_mut() {
        m.retain(|k, _| k.0 != id);
    }
}

/// Make the thumbnails that are missing, in the background; the gallery redraws when they land.
fn request_thumbs(hwnd: HWND) {
    let Some((want, tw, th)) = GAL.with(|g| g.borrow().as_ref().map(|g| (g.items.iter().map(|i| i.id).collect::<Vec<u64>>(), g.lay.tw, g.lay.th))) else { return };
    let missing: Vec<u64> = {
        let m = THUMBS.lock().unwrap();
        want.into_iter().filter(|id| m.as_ref().map(|m| !m.contains_key(&(*id, tw, th))).unwrap_or(true)).collect()
    };
    if missing.is_empty() {
        return;
    }
    let h = hwnd.0 as isize;
    std::thread::spawn(move || unsafe {
        let _ = CoInitializeEx(None, COINIT_MULTITHREADED);
        for (n, id) in missing.into_iter().enumerate() {
            if let Some(px) = ezimage::thumb(id, tw, th) {
                THUMBS.lock().unwrap().get_or_insert_with(HashMap::new).insert((id, tw, th), px);
            }
            if n % 3 == 2 {
                let _ = PostMessageW(Some(HWND(h as *mut _)), WM_THUMBS, WPARAM(0), LPARAM(0));
            }
        }
        let _ = PostMessageW(Some(HWND(h as *mut _)), WM_THUMBS, WPARAM(0), LPARAM(0));
    });
}

unsafe fn kick(hwnd: HWND) {
    SetTimer(Some(hwnd), TIMER_ANIM, 12, None);
    let _ = InvalidateRect(Some(hwnd), None, false);
}

fn ease_to(cur: &mut f32, to: f32, k: f32) -> bool {
    let d = to - *cur;
    if d.abs() < 0.004 * to.abs().max(1.0) {
        *cur = to;
        false
    } else {
        *cur += d * k;
        true
    }
}

/// Advance the animations; true while anything still moves.
fn step(g: &mut Gallery) -> bool {
    let now = now_ms();
    let dt = (now - g.t).clamp(0.0, 50.0) as f32;
    g.t = now;
    let k = |tau: f32| 1.0 - (-dt / tau).exp();
    let mut busy = false;
    let order: Vec<u64> = g.items.iter().map(|i| i.id).collect();
    for (id, t) in g.tiles.iter_mut() {
        let (tx, ty) = match order.iter().position(|x| x == id) {
            Some(i) => tile_pos(i, &g.lay),
            None => (t.x, t.y),
        };
        busy |= ease_to(&mut t.x, tx, k(70.0));
        busy |= ease_to(&mut t.y, ty, k(70.0));
        busy |= ease_to(&mut t.a, if t.dying { 0.0 } else { 1.0 }, k(60.0));
        let hov = matches!(g.hot, Some(Hot::Tile(h, _)) if h == *id);
        busy |= ease_to(&mut t.hover, if hov { 1.0 } else { 0.0 }, k(50.0));
    }
    g.tiles.retain(|_, t| !(t.dying && t.a < 0.01));
    busy |= ease_to(&mut g.scroll, g.scroll_to, k(60.0));
    if let Some(t) = g.clear_armed {
        if now - t < 2600.0 {
            busy = true;
        } else {
            g.clear_armed = None;
        }
    }
    if let Some((_, _, t)) = g.done {
        if now - t > 900.0 {
            g.done = None;
        }
        busy = true;
    }
    busy
}

fn max_scroll(g: &Gallery, h: i32) -> f32 {
    (content_h(g.items.len(), &g.lay) - h).max(0) as f32
}

/// The buttons of a tile at (x, y), in its corners: copy, pin, download, delete.
fn buttons(x: i32, y: i32, l: &Lay, s: f64) -> [R; 4] {
    let b = (BTN * s).round() as i32;
    let (r, m) = (x + l.tw, y + l.th);
    [(x, y), (r - b, y), (x, m - b), (r - b, m - b)].map(|(l, t)| R { l, t, r: l + b, b: t + b })
}

/// Button `k`'s square, rounded only at the corner that points to the middle of the tile.
fn corner_fill(cv: &crate::canvas::Canvas, r: R, k: usize, rad: f32, col: Col, a: f32) {
    for y in r.t..r.b {
        for x in r.l..r.r {
            // how far in from the inner corner's two sides
            let dx = if k % 2 == 0 { r.r - x } else { x - r.l + 1 } as f32 - 0.5;
            let dy = if k < 2 { r.b - y } else { y - r.t + 1 } as f32 - 0.5;
            let cov = if dx < rad && dy < rad { (rad + 0.5 - ((rad - dx).powi(2) + (rad - dy).powi(2)).sqrt()).clamp(0.0, 1.0) } else { 1.0 };
            cv.blend(x, y, col, a * cov);
        }
    }
}

/// Where the header's buttons are.
fn header(w: i32, l: &Lay, s: f64) -> [(R, Hot); 6] {
    let h = (30.0 * s) as i32;
    let t = (l.head - h) / 2;
    let mut r = w - l.pad;
    HEADER.map(|(hot, wd)| {
        let b = R { l: r - (wd * s) as i32, t, r, b: t + h };
        r = b.l - (4.0 * s) as i32;
        (b, hot)
    })
}

fn hit(g: &Gallery, px: i32, py: i32, w: i32) -> Option<Hot> {
    let s = g.scale;
    let Lay { tw, th, head, .. } = g.lay;
    if let Some((_, hb)) = header(w, &g.lay, s).into_iter().find(|b| b.0.contains(px, py)) {
        return Some(hb);
    }
    let (px, py) = (px as f32, py as f32);
    if py < head as f32 {
        return None;
    }
    for it in &g.items {
        let Some(t) = g.tiles.get(&it.id) else { continue };
        let (x, y) = (t.x, t.y - g.scroll);
        if px >= x && px < x + tw as f32 && py >= y && py < y + th as f32 {
            let (ix, iy) = (px as i32, py as i32);
            let btn = buttons(x.round() as i32, y.round() as i32, &g.lay, s).iter().position(|r| ix >= r.l && ix < r.r && iy >= r.t && iy < r.b).map(|i| i as u8);
            return Some(Hot::Tile(it.id, btn));
        }
    }
    None
}

unsafe fn paint(g: &mut Gallery) {
    let mut rc = RECT::default();
    let _ = GetClientRect(g.hwnd, &mut rc);
    let mut back = render(g, rc.right, rc.bottom);
    popfx::present(g.hwnd, &back, g.scale);
    back.free();
}

unsafe fn render(g: &Gallery, w: i32, h: i32) -> Back {
    let s = g.scale;
    let sf = s as f32;
    let Lay { tw, th, pad, head, .. } = g.lay;
    let back = Back::new(w, h);
    let cv = back.canvas();
    cv.fill(R { l: 0, t: 0, r: w, b: h }, BG);
    // tiles (under the header, which stays put while the grid scrolls)
    let thumbs = THUMBS.lock().unwrap();
    for it in &g.items.clone() {
        let Some(t) = g.tiles.get(&it.id) else { continue };
        draw_tile(&cv, it.id, t, g, tw, th, thumbs.as_ref());
        if it.gif && t.a > 0.5 {
            // which ones move: in the middle of the bottom, between the buttons
            let (x, b) = (t.x.round() as i32 + tw / 2, (t.y - g.scroll).round() as i32 + th - (6.0 * s) as i32);
            let r = R { l: x - (15.0 * s) as i32, t: b - (17.0 * s) as i32, r: x + (15.0 * s) as i32, b };
            cv.rrect(r, 4.0 * sf, c(0, 0, 0), 0.7);
            text(back.dc, g.font_small, "GIF", r, TEXT, DT_CENTER | DT_VCENTER | DT_SINGLELINE);
        }
    }
    // tiles on their way out
    for (id, t) in g.tiles.iter().filter(|(_, t)| t.dying) {
        draw_tile(&cv, *id, t, g, tw, th, thumbs.as_ref());
    }
    drop(thumbs);
    cv.fill(R { l: 0, t: 0, r: w, b: head }, BG);
    let n = g.items.len();
    text(back.dc, g.font_title, "EZ Image", R { l: pad, t: 0, r: w, b: head }, TEXT, DT_LEFT | DT_VCENTER | DT_SINGLELINE);
    let armed = g.clear_armed.map(|t| now_ms() - t < 2500.0).unwrap_or(false);
    let count = if armed {
        "Click again to clear".to_string()
    } else if g.hot == Some(Hot::Delay) {
        "Snip delay: click or scroll".to_string()
    } else if g.hot == Some(Hot::Keep) {
        "Keep the delay after a snip".to_string()
    } else if g.hot == Some(Hot::Small) {
        "Small icon on the taskbar".to_string()
    } else if ezimage::PAUSED.load(std::sync::atomic::Ordering::Relaxed) {
        "paused".to_string()
    } else if n == 1 {
        "1 image".to_string()
    } else {
        format!("{n} images")
    };
    let buttons = header(w, &g.lay, s);
    text(back.dc, g.font_small, &count, R { l: pad + (78.0 * s) as i32, t: 0, r: buttons[5].0.l - (6.0 * s) as i32, b: head }, if armed { RED } else { DIM }, DT_LEFT | DT_VCENTER | DT_SINGLELINE | DT_END_ELLIPSIS);
    let paused = ezimage::PAUSED.load(std::sync::atomic::Ordering::Relaxed);
    let delay = crate::ezdelay::secs();
    for (r, hb) in buttons {
        if hb == Hot::Clear && armed {
            cv.rrect(r, 6.0 * sf, RED, 0.9);
        } else if g.hot == Some(hb) {
            cv.rrect(r, 6.0 * sf, c(255, 255, 255), 0.1);
        }
        let (mid, b) = ((r.t + r.b) as f32 / 2.0, r.h() as f32);
        let left = DT_LEFT | DT_VCENTER | DT_SINGLELINE;
        match hb {
            Hot::Delay => {
                let col = if delay > 0 { TEXT } else { DIM };
                cv.path_icon(CLOCK, r.l as f32 + b / 2.0, mid, 18.0 * sf, col, 1.0);
                text(back.dc, g.font_small, &crate::ezdelay::label(delay), R { l: r.l + (29.0 * s) as i32, ..r }, col, left);
            }
            Hot::Keep => {
                // a small switch
                let on = crate::ezdelay::keep();
                let (l, tw, th) = (r.l + (7.0 * s) as i32, (26.0 * s) as i32, (14.0 * s) as i32);
                let t = mid.round() as i32 - th / 2;
                cv.rrect(R { l, t, r: l + tw, b: t + th }, th as f32 / 2.0, if on { TEXT } else { c(78, 78, 78) }, 1.0);
                let kx = if on { l + tw - th / 2 } else { l + th / 2 };
                cv.disc(kx as f32, t as f32 + th as f32 / 2.0, th as f32 / 2.0 - 2.5 * sf, if on { c(36, 36, 36) } else { c(196, 196, 196) }, 1.0);
                text(back.dc, g.font_small, "Keep", R { l: l + tw + (6.0 * s) as i32, ..r }, if on { TEXT } else { DIM }, left);
            }
            Hot::Small => {
                // small scissors in the corner of where big ones would be
                let on = crate::taskbar::small_ez();
                let col = if on { TEXT } else { DIM };
                let (cx, q) = ((r.l + r.r) as f32 / 2.0, 9.0 * sf);
                let o = R { l: (cx - q) as i32, t: (mid - q) as i32, r: (cx + q) as i32, b: (mid + q) as i32 };
                let m = (1.5 * sf).round() as i32;
                cv.rrect(o, 4.0 * sf, col, 1.0);
                cv.rrect(R { l: o.l + m, t: o.t + m, r: o.r - m, b: o.b - m }, 4.0 * sf - m as f32, if on { c(70, 70, 70) } else { c(32, 32, 32) }, 1.0);
                cv.path_icon(SCISSORS, cx, mid, 11.0 * sf, col, 1.0);
            }
            _ => {
                let icon = match hb {
                    Hot::Snip => SCISSORS,
                    Hot::Clear => SWEEP,
                    _ if paused => PLAY,
                    _ => PAUSE,
                };
                cv.path_icon(icon, (r.l + r.r) as f32 / 2.0, mid, 18.0 * sf, TEXT, 1.0);
            }
        }
    }
    if n == 0 {
        text(back.dc, g.font_small, "Copy an image or snip one, and it shows up here", R { l: pad, t: head, r: w - pad, b: h - pad / 2 }, DIM, DT_CENTER | DT_VCENTER | DT_SINGLELINE);
    }
    // scroll position
    let ms = max_scroll(g, h);
    if ms > 0.0 {
        let track = (h - head - pad) as f32;
        let len = (track * h as f32 / (h as f32 + ms)).max(24.0 * sf);
        let y0 = head as f32 + (track - len) * (g.scroll / ms);
        cv.rrect(R { l: w - (5.0 * s) as i32, t: y0 as i32, r: w - (2.0 * s) as i32, b: (y0 + len) as i32 }, 1.5 * sf, c(255, 255, 255), 0.25);
    }
    back
}

fn draw_tile(cv: &crate::canvas::Canvas, id: u64, t: &Tile, g: &Gallery, tw: i32, th: i32, thumbs: Option<&HashMap<(u64, i32, i32), Vec<u32>>>) {
    let s = g.scale;
    let sf = s as f32;
    let (x, y) = (t.x.round() as i32, (t.y - g.scroll).round() as i32);
    if t.a <= 0.01 {
        return;
    }
    // shrinks a little as it appears or goes
    let sh = ((1.0 - t.a) * 0.08 * tw as f32) as i32;
    let r = R { l: x + sh, t: y + sh, r: x + tw - sh, b: y + th - sh };
    cv.rrect(r, 0.0, TILE, t.a);
    if let Some(px) = thumbs.and_then(|m| m.get(&(id, tw, th))) {
        for j in 0..th {
            for i in 0..tw {
                let p = px[(j * tw + i) as usize];
                cv.blend(x + i, y + j, p & 0x00FF_FFFF, (p >> 24) as f32 / 255.0 * t.a);
            }
        }
    }
    let bw = ((1.5 * sf).round() as i32).max(1);
    for e in [R { b: r.t + bw, ..r }, R { t: r.b - bw, ..r }, R { t: r.t + bw, b: r.b - bw, r: r.l + bw, ..r }, R { t: r.t + bw, b: r.b - bw, l: r.r - bw, ..r }] {
        for yy in e.t..e.b {
            for xx in e.l..e.r {
                cv.blend(xx, yy, TILE_EDGE, t.a);
            }
        }
    }
    let pinned = g.items.iter().any(|i| i.id == id && i.pinned);
    let hb = match g.hot {
        Some(Hot::Tile(h, b)) if h == id => b,
        _ => None,
    };
    // black on white, delete white on red. They fade in on hover; a pinned image always shows its pin
    for (k, r) in buttons(x, y, &g.lay, s).into_iter().enumerate() {
        let a = if k == 1 && pinned { t.a } else { t.hover * t.a };
        if a <= 0.01 {
            continue;
        }
        let hot = hb == Some(k as u8);
        let (fill, ink) = match (k == 3, hot) {
            (true, false) => (c(215, 45, 40), c(255, 255, 255)),
            (true, true) => (c(245, 75, 68), c(255, 255, 255)),
            (false, false) => (c(255, 255, 255), c(0, 0, 0)),
            (false, true) => (c(205, 205, 205), c(0, 0, 0)),
        };
        corner_fill(cv, r, k, 9.0 * sf, fill, a);
        let done = matches!(g.done, Some((d, b, _)) if d == id && b as usize == k);
        let icon = match k {
            _ if done => CHECK,
            0 => COPY,
            1 if pinned && t.hover > 0.5 => UNPIN,
            1 => PIN,
            2 => DOWN,
            _ => TRASH,
        };
        cv.path_icon(icon, (r.l + r.r) as f32 / 2.0, (r.t + r.b) as f32 / 2.0, 17.0 * sf, ink, a);
    }
}

unsafe fn act(hot: Hot) {
    match hot {
        Hot::Snip => {
            close();
            crate::ezimage::snip();
        }
        Hot::Delay => crate::ezdelay::set(crate::ezdelay::next(crate::ezdelay::secs())),
        Hot::Keep => crate::ezdelay::toggle_keep(),
        Hot::Small => crate::taskbar::toggle_small_ez(),
        Hot::Pause => {
            ezimage::set_paused(!ezimage::PAUSED.load(std::sync::atomic::Ordering::Relaxed));
            refresh();
        }
        Hot::Clear => {
            let armed = GAL.with(|g| g.borrow().as_ref().and_then(|g| g.clear_armed).map(|t| now_ms() - t < 2500.0).unwrap_or(false));
            if armed {
                ezimage::clear_unpinned();
                GAL.with(|g| {
                    if let Some(g) = g.borrow_mut().as_mut() {
                        g.clear_armed = None;
                    }
                });
            } else {
                GAL.with(|g| {
                    if let Some(g) = g.borrow_mut().as_mut() {
                        g.clear_armed = Some(now_ms());
                    }
                });
            }
            refresh();
        }
        Hot::Tile(id, Some(1)) => {
            let on = ezimage::items().iter().any(|i| i.id == id && i.pinned);
            ezimage::set_pinned(id, !on);
            refresh();
        }
        Hot::Tile(id, Some(0)) => {
            if ezimage::copy_image(id) {
                mark_done(id, 0);
            }
        }
        Hot::Tile(id, Some(2)) => {
            if ezimage::download(id) {
                mark_done(id, 2);
            }
        }
        Hot::Tile(id, Some(3)) => {
            ezimage::remove(id);
            refresh();
        }
        Hot::Tile(id, _) => crate::ezedit::open(id),
    }
}

fn mark_done(id: u64, b: u8) {
    let h = GAL.with(|g| {
        let mut g = g.borrow_mut();
        let g = g.as_mut()?;
        g.done = Some((id, b, now_ms()));
        Some(g.hwnd)
    });
    if let Some(h) = h {
        unsafe { kick(h) };
    }
}

unsafe extern "system" fn gal_proc(hwnd: HWND, msg: u32, wp: WPARAM, lp: LPARAM) -> LRESULT {
    let xy = |lp: LPARAM| ((lp.0 & 0xffff) as i16 as i32, ((lp.0 >> 16) & 0xffff) as i16 as i32);
    match msg {
        WM_PAINT => {
            let mut ps = PAINTSTRUCT::default();
            let _ = BeginPaint(hwnd, &mut ps);
            let _ = EndPaint(hwnd, &ps);
            GAL.with(|g| {
                if let Ok(mut b) = g.try_borrow_mut() {
                    if let Some(g) = b.as_mut() {
                        paint(g);
                    }
                }
            });
            LRESULT(0)
        }
        WM_TIMER if wp.0 == TIMER_ANIM => {
            let busy = GAL.with(|g| g.borrow_mut().as_mut().map(step).unwrap_or(false));
            let _ = InvalidateRect(Some(hwnd), None, false);
            if !busy {
                let _ = KillTimer(Some(hwnd), TIMER_ANIM);
            }
            LRESULT(0)
        }
        m if m == WM_THUMBS => {
            let _ = InvalidateRect(Some(hwnd), None, false);
            LRESULT(0)
        }
        WM_MOUSEMOVE => {
            if popfx::closing(hwnd) {
                return LRESULT(0);
            }
            let (x, y) = xy(lp);
            // pressed on an image and moved: drag it out as a PNG file
            let drag = GAL.with(|g| {
                let mut b = g.borrow_mut();
                let g = b.as_mut()?;
                let (id, px, py) = g.press?;
                if wp.0 & 1 == 0 {
                    g.press = None;
                    return None;
                }
                if (x - px).abs() + (y - py).abs() > (6.0 * g.scale) as i32 {
                    g.press = None;
                    return Some(id);
                }
                None
            });
            if let Some(id) = drag {
                ezimage::drag_out(hwnd, id);
                return LRESULT(0);
            }
            let mut rc = RECT::default();
            let _ = GetClientRect(hwnd, &mut rc);
            let changed = GAL.with(|g| {
                let mut b = g.borrow_mut();
                let Some(g) = b.as_mut() else { return false };
                if !g.tracking {
                    let mut tme = TRACKMOUSEEVENT { cbSize: std::mem::size_of::<TRACKMOUSEEVENT>() as u32, dwFlags: TME_LEAVE, hwndTrack: hwnd, dwHoverTime: 0 };
                    let _ = TrackMouseEvent(&mut tme);
                    g.tracking = true;
                }
                let h = hit(g, x, y, rc.right);
                let ch = h != g.hot;
                g.hot = h;
                ch
            });
            if changed {
                kick(hwnd);
            }
            LRESULT(0)
        }
        0x02A3 => {
            // WM_MOUSELEAVE
            GAL.with(|g| {
                if let Some(g) = g.borrow_mut().as_mut() {
                    g.hot = None;
                    g.tracking = false;
                }
            });
            kick(hwnd);
            LRESULT(0)
        }
        WM_LBUTTONDOWN => {
            let (x, y) = xy(lp);
            let mut rc = RECT::default();
            let _ = GetClientRect(hwnd, &mut rc);
            let on = GAL.with(|g| {
                let mut b = g.borrow_mut();
                let g = b.as_mut()?;
                let on = hit(g, x, y, rc.right);
                g.press = match on {
                    Some(Hot::Tile(id, None)) => Some((id, x, y)),
                    _ => None,
                };
                on
            });
            if on == Some(Hot::Snip) {
                crate::ezsnip::hold(); // what is on the screen now is what gets snipped
            }
            LRESULT(0)
        }
        WM_LBUTTONUP => {
            if popfx::closing(hwnd) {
                return LRESULT(0);
            }
            let (x, y) = xy(lp);
            let mut rc = RECT::default();
            let _ = GetClientRect(hwnd, &mut rc);
            let (h, press) = GAL.with(|g| {
                let mut b = g.borrow_mut();
                let Some(g) = b.as_mut() else { return (None, None) };
                (hit(g, x, y, rc.right), g.press.take())
            });
            match h {
                // an image opens only when it was pressed here too (not dragged out)
                Some(Hot::Tile(id, None)) if press.map(|p| p.0) != Some(id) => {}
                Some(h) => act(h),
                None => {}
            }
            crate::ezsnip::forget();
            kick(hwnd);
            LRESULT(0)
        }
        WM_MOUSEWHEEL => {
            let d = ((wp.0 >> 16) & 0xffff) as i16 as f32;
            let mut rc = RECT::default();
            let _ = GetClientRect(hwnd, &mut rc);
            if GAL.with(|g| g.borrow().as_ref().is_some_and(|g| g.hot == Some(Hot::Delay))) {
                // a second a notch (a touchpad's small parts: one each)
                crate::ezdelay::set(crate::ezdelay::scrolled(crate::ezdelay::secs(), if d.abs() < 120.0 { d.signum() } else { d / 120.0 } as i32));
                kick(hwnd);
                return LRESULT(0);
            }
            GAL.with(|g| {
                if let Some(g) = g.borrow_mut().as_mut() {
                    let ms = max_scroll(g, rc.bottom);
                    g.scroll_to = (g.scroll_to - d / 120.0 * (g.lay.th + g.lay.gap) as f32).clamp(0.0, ms);
                }
            });
            kick(hwnd);
            LRESULT(0)
        }
        WM_KEYDOWN if wp.0 as u16 == VK_ESCAPE.0 => {
            close();
            LRESULT(0)
        }
        WM_ACTIVATE => {
            // clicked elsewhere: fly back in (but not for our own editor)
            if wp.0 & 0xffff == 0 {
                let other = HWND(lp.0 as *mut _);
                if crate::util::class_name(other) != "AWMEzEdit" {
                    close();
                }
            }
            LRESULT(0)
        }
        WM_DESTROY => {
            GAL.with(|g| {
                if let Some(g) = g.borrow_mut().take() {
                    let _ = DeleteObject(HGDIOBJ(g.font_title as *mut _));
                    let _ = DeleteObject(HGDIOBJ(g.font_small as *mut _));
                }
            });
            popfx::forget(hwnd);
            LRESULT(0)
        }
        _ => DefWindowProcW(hwnd, msg, wp, lp),
    }
}

#[test]
fn the_grid_fills_its_width_and_every_button_is_in_its_tile() {
    for (w, s) in [(816, 1.0), (1088, 1.25), (1632, 2.0), (580, 1.0)] {
        let l = lay_out(w, s);
        let right = l.pad + l.cols * (l.tw + l.gap) - l.gap;
        assert!(right <= w - l.pad && right > w - l.pad - l.cols);
        assert_eq!(tile_pos(l.cols as usize, &l), (l.pad as f32, (l.head + l.th + l.gap) as f32));
        let [a, b, c, d] = buttons(0, 0, &l, s);
        assert_eq!((a.l, a.t, b.r, b.t, c.l, c.b, d.r, d.b), (0, 0, l.tw, 0, 0, l.th, l.tw, l.th));
        assert!(a.r < b.l && a.b < c.t);
    }
}

#[test]
fn the_header_has_room_for_its_buttons_beside_the_title() {
    // (the narrowest: a 1366 wide screen at 125%)
    for (w, s) in [(816, 1.0), (580, 1.0), (580, 1.25), (1632, 2.0)] {
        let b = header(w, &lay_out(w, s), s);
        assert!(b.windows(2).all(|p| p[1].0.r < p[0].0.l));
        assert!(b[5].0.l as f64 >= (12.0 + 78.0 + 60.0) * s, "{w} at {s}: {:?}", b[5].0);
    }
}

/// Not a check but a look: `cargo test -- --ignored pictures` draws the gallery to %AWM_PICS%.
#[test]
#[ignore]
fn pictures_of_the_gallery() {
    let Ok(dir) = std::env::var("AWM_PICS") else { return };
    unsafe {
        let _ = CoInitializeEx(None, COINIT_MULTITHREADED);
        let lay = lay_out(816, 1.0);
        let (w, h) = (816, 459 + lay.th + lay.gap);
        let items: Vec<Item> = [(1600, 900), (300, 900), (900, 200), (400, 400), (40, 30), (1080, 1920), (700, 500), (2000, 300), (500, 340), (640, 640)]
            .iter()
            .enumerate()
            .map(|(i, (w, h))| Item { id: i as u64 + 1, w: *w, h: *h, hash: 0, pinned: i == 1 || i == 3, snip: false, gif: i == 3 || i == 5 })
            .collect();
        for it in &items {
            let k = (lay.tw as f32 / it.w as f32).min(lay.th as f32 / it.h as f32).min(1.0);
            let (iw, ih) = ((it.w as f32 * k) as i32, (it.h as f32 * k) as i32);
            let px: Vec<u32> = (0..iw * ih).map(|i| 0xFF00_0000 | crate::canvas::c((i % iw * 255 / iw) as u32, (i / iw * 255 / ih) as u32, it.id as u32 * 25)).collect();
            THUMBS.lock().unwrap().get_or_insert_with(HashMap::new).insert((it.id, lay.tw, lay.th), ezimage::centered(&px, iw, ih, lay.tw, lay.th));
        }
        let mut g = new_gallery(HWND::default(), 1.0, lay, items);
        g.hot = Some(Hot::Tile(1, Some(1)));
        g.tiles.get_mut(&1).unwrap().hover = 1.0;
        g.tiles.get_mut(&4).unwrap().hover = 1.0;
        let mut b = render(&g, w, h);
        crate::ezedit::save_picture(&dir, "gallery", &b);
        b.free();
        crate::ezdelay::start_with(5, true);
        g.hot = Some(Hot::Delay);
        let mut b = render(&g, w, h);
        crate::ezedit::save_picture(&dir, "gallery_delay", &b);
        b.free();
    }
}
