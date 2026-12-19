//! EZ Image's gallery (flicked out of the taskbar's scissors) and the full-size viewer.
//!
//! The gallery is a grid of the recent images, newest first. Hovering an image shows its
//! buttons: copy (top left), edit (top right), save to Downloads (bottom left) and delete to
//! the Recycle Bin (bottom right, red). Clicking the image itself opens it full size.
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

const COLS: i32 = 3;
const TILE_W: f64 = 132.0;
const TILE_H: f64 = 96.0;
const GAP: f64 = 8.0;
const PAD: f64 = 12.0;
const HEAD: f64 = 44.0;
const BTN: f64 = 26.0;

const BG: Col = c(32, 32, 32);
const TILE: Col = c(46, 46, 46);
const TEXT: Col = c(236, 236, 236);
const DIM: Col = c(150, 150, 150);
const RED: Col = c(196, 66, 58);

const COPY: &str = "M16 1H4c-1.1 0-2 .9-2 2v14h2V3h12V1zm3 4H8c-1.1 0-2 .9-2 2v14c0 1.1.9 2 2 2h11c1.1 0 2-.9 2-2V7c0-1.1-.9-2-2-2zm0 16H8V7h11v14z";
const EDIT: &str = "M3 17.25V21h3.75L17.81 9.94l-3.75-3.75L3 17.25zM20.71 7.04c.39-.39.39-1.02 0-1.41l-2.34-2.34c-.39-.39-1.02-.39-1.41 0l-1.83 1.83 3.75 3.75 1.83-1.83z";
const DOWN: &str = "M20 12l-1.41-1.41L13 16.17V4h-2v12.17l-5.58-5.59L4 12l8 8 8-8z";
const TRASH: &str = "M6 19c0 1.1.9 2 2 2h8c1.1 0 2-.9 2-2V7H6v12zM19 4h-3.5l-1-1h-5l-1 1H5v2h14V4z";
const CHECK: &str = "M9 16.17L4.83 12l-1.42 1.41L9 19 21 7l-1.41-1.41z";
const SCISSORS: &str = "M9.64 7.64c.23-.5.36-1.05.36-1.64 0-2.21-1.79-4-4-4S2 3.79 2 6s1.79 4 4 4c.59 0 1.14-.13 1.64-.36L10 12l-2.36 2.36C7.14 14.13 6.59 14 6 14c-2.21 0-4 1.79-4 4s1.79 4 4 4 4-1.79 4-4c0-.59-.13-1.14-.36-1.64L12 14l7 7h3v-1L9.64 7.64zM6 8c-1.1 0-2-.89-2-2s.9-2 2-2 2 .89 2 2-.9 2-2 2zm0 12c-1.1 0-2-.89-2-2s.9-2 2-2 2 .89 2 2-.9 2-2 2zm6-7.5c-.28 0-.5-.22-.5-.5s.22-.5.5-.5.5.22.5.5-.22.5-.5.5zM19 3l-6 6 2 2 7-7V3z";
const PIN: &str = "M16 9V4h1c.55 0 1-.45 1-1s-.45-1-1-1H7c-.55 0-1 .45-1 1s.45 1 1 1h1v5c0 1.66-1.34 3-3 3v2h5.97v7l1 1 1-1v-7H19v-2c-1.66 0-3-1.34-3-3z";
const PAUSE: &str = "M6 19h4V5H6v14zm8-14v14h4V5h-4z";
const PLAY: &str = "M8 5v14l11-7z";
const SWEEP: &str = "M15 16h4v2h-4zm0-8h7v2h-7zm0 4h6v2h-6zM3 18c0 1.1.9 2 2 2h6c1.1 0 2-.9 2-2V8H3v10zM14 5h-3l-1-1H6L5 5H2v2h12z";

const WM_THUMBS: u32 = WM_APP + 2;
const TIMER_ANIM: usize = 1;

/// Thumbnails by (image, width, height), straight ARGB.
static THUMBS: Mutex<Option<HashMap<(u64, i32, i32), Vec<u32>>>> = Mutex::new(None);

#[derive(Clone, Copy, PartialEq)]
enum Hot {
    Tile(u64, Option<u8>), // the image, and which button (0 copy, 1 edit, 2 download, 3 delete, 4 pin)
    Snip,
    Pause,
    Clear,
}

struct Tile {
    x: f32,
    y: f32,
    a: f32,     // appear (0..1)
    hover: f32, // its buttons fade in
    dying: bool,
}

struct Gallery {
    hwnd: HWND,
    scale: f64,
    edge: Edge,
    anchor: R,
    items: Vec<Item>,
    tiles: HashMap<u64, Tile>,
    hot: Option<Hot>,
    hot_glide: f32,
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
    for (name, proc_) in [(w!("AWMGallery"), Some(gal_proc as unsafe extern "system" fn(HWND, u32, WPARAM, LPARAM) -> LRESULT)), (w!("AWMEzView"), Some(view_proc as unsafe extern "system" fn(HWND, u32, WPARAM, LPARAM) -> LRESULT))] {
        let cls = WNDCLASSW { lpfnWndProc: proc_, hInstance: hinst, lpszClassName: name, hCursor: LoadCursorW(None, IDC_ARROW).unwrap_or_default(), ..Default::default() };
        RegisterClassW(&cls);
    }
}

pub fn is_open() -> bool {
    GAL.with(|g| g.try_borrow().map(|g| g.is_some()).unwrap_or(false))
}

/// Closed in the last moment (the click that closed it shouldn't open it again).
pub fn just_closed() -> bool {
    CLOSED_AT.with(|t| now_ms() - *t.borrow() < 250.0)
}

fn dims(scale: f64) -> (i32, i32, i32, i32, i32) {
    let s = scale;
    ((TILE_W * s).round() as i32, (TILE_H * s).round() as i32, (GAP * s).round() as i32, (PAD * s).round() as i32, (HEAD * s).round() as i32)
}

fn content_h(n: usize, scale: f64) -> i32 {
    let (_, th, gap, pad, head) = dims(scale);
    if n == 0 {
        return head + (64.0 * scale) as i32;
    }
    let rows = (n as i32 + COLS - 1) / COLS;
    head + rows * (th + gap) - gap + pad
}

/// Where tile `i` sits in the scrolled content (window coordinates before scrolling).
fn tile_pos(i: usize, scale: f64) -> (f32, f32) {
    let (tw, th, gap, pad, head) = dims(scale);
    let (col, row) = (i as i32 % COLS, i as i32 / COLS);
    ((pad + col * (tw + gap)) as f32, (head + row * (th + gap)) as f32)
}

/// Open the gallery beside the bar, flying out from behind it at `anchor` (the scissors).
pub unsafe fn open(anchor: R, edge: Edge, scale: f64) {
    if is_open() {
        close();
        return;
    }
    let items = ezimage::items();
    let (tw, _, gap, pad, _) = dims(scale);
    let w = pad * 2 + COLS * tw + (COLS - 1) * gap;
    let mons = monitors();
    let mon = mons.get(best_monitor(&mons, anchor)).map(|m| m.work).unwrap_or(anchor);
    let h = content_h(items.len(), scale).min((mon.h() as f64 * 0.72) as i32);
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
    let mut tiles = HashMap::new();
    for (i, it) in items.iter().enumerate() {
        let (tx, ty) = tile_pos(i, scale);
        tiles.insert(it.id, Tile { x: tx, y: ty, a: 1.0, hover: 0.0, dying: false });
    }
    GAL.with(|g| {
        *g.borrow_mut() = Some(Gallery {
            hwnd,
            scale,
            edge,
            anchor,
            items,
            tiles,
            hot: None,
            hot_glide: 0.0,
            scroll: 0.0,
            scroll_to: 0.0,
            done: None,
            t: now_ms(),
            font_title: make_font((15.0 * scale) as i32, 600),
            font_small: make_font((12.0 * scale) as i32, 400),
            tracking: false,
            clear_armed: None,
            press: None,
        })
    });
    request_thumbs(hwnd, scale);
    popfx::fly(hwnd, edge, bar, (sx, sy), (x, y));
    let _ = ShowWindow(hwnd, SW_SHOW);
    let _ = SetForegroundWindow(hwnd);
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
        let Some((hwnd, scale)) = GAL.with(|g| g.borrow().as_ref().map(|g| (g.hwnd, g.scale))) else { return };
        let items = ezimage::items();
        GAL.with(|g| {
            if let Some(g) = g.borrow_mut().as_mut() {
                for (i, it) in items.iter().enumerate() {
                    let (tx, ty) = tile_pos(i, scale);
                    g.tiles.entry(it.id).or_insert(Tile { x: tx, y: ty, a: 0.0, hover: 0.0, dying: false });
                }
                for (id, t) in g.tiles.iter_mut() {
                    if !items.iter().any(|i| i.id == *id) {
                        t.dying = true;
                    }
                }
                g.items = items;
            }
        });
        request_thumbs(hwnd, scale);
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
fn request_thumbs(hwnd: HWND, scale: f64) {
    let (tw, th, ..) = dims(scale);
    let want: Vec<u64> = GAL.with(|g| g.borrow().as_ref().map(|g| g.items.iter().map(|i| i.id).collect()).unwrap_or_default());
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
            Some(i) => tile_pos(i, g.scale),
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
    (content_h(g.items.len(), g.scale) - h).max(0) as f32
}

/// The buttons of a tile at (x, y): the four corners, then the pin (top middle).
fn buttons(x: f32, y: f32, s: f64) -> [(f32, f32); 5] {
    let (tw, th) = ((TILE_W * s) as f32, (TILE_H * s) as f32);
    let (r, m) = ((BTN * s / 2.0) as f32, (6.0 * s) as f32);
    [(x + m + r, y + m + r), (x + tw - m - r, y + m + r), (x + m + r, y + th - m - r), (x + tw - m - r, y + th - m - r), (x + tw / 2.0, y + m + r)]
}

/// The header buttons, right to left: snip, pause, clear all.
fn header_btn(i: i32, w: i32, s: f64) -> (f32, f32, f32) {
    let (_, _, _, pad, head) = dims(s);
    let b = (30.0 * s) as f32;
    ((w - pad) as f32 - b - i as f32 * (b + 4.0 * s as f32), (head as f32 - b) / 2.0, b)
}

fn hit(g: &Gallery, px: i32, py: i32, w: i32) -> Option<Hot> {
    let s = g.scale;
    let (tw, th, _, pad, head) = dims(s);
    let (px, py) = (px as f32, py as f32);
    for (i, hb) in [Hot::Snip, Hot::Pause, Hot::Clear].into_iter().enumerate() {
        let (bx, by, b) = header_btn(i as i32, w, s);
        if px >= bx && px < bx + b && py >= by && py < by + b {
            return Some(hb);
        }
    }
    if py < head as f32 {
        return None;
    }
    for it in &g.items {
        let Some(t) = g.tiles.get(&it.id) else { continue };
        let (x, y) = (t.x, t.y - g.scroll);
        if px >= x && px < x + tw as f32 && py >= y && py < y + th as f32 {
            let r = (BTN * s / 2.0) as f32 + 2.0;
            let btn = buttons(x, y, s).iter().position(|(cx, cy)| (px - cx).powi(2) + (py - cy).powi(2) <= r * r).map(|i| i as u8);
            return Some(Hot::Tile(it.id, btn));
        }
    }
    None
}

unsafe fn paint(g: &mut Gallery) {
    let mut rc = RECT::default();
    let _ = GetClientRect(g.hwnd, &mut rc);
    let (w, h) = (rc.right, rc.bottom);
    let s = g.scale;
    let sf = s as f32;
    let (tw, th, _, pad, head) = dims(s);
    let mut back = Back::new(w, h);
    let cv = back.canvas();
    cv.fill(R { l: 0, t: 0, r: w, b: h }, BG);
    // tiles (under the header, which stays put while the grid scrolls)
    let thumbs = THUMBS.lock().unwrap();
    for it in &g.items.clone() {
        let Some(t) = g.tiles.get(&it.id) else { continue };
        draw_tile(&cv, it.id, t, g, tw, th, thumbs.as_ref());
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
    } else if ezimage::PAUSED.load(std::sync::atomic::Ordering::Relaxed) {
        "paused".to_string()
    } else if n == 1 {
        "1 image".to_string()
    } else {
        format!("{n} images")
    };
    text(back.dc, g.font_small, &count, R { l: pad + (78.0 * s) as i32, t: 0, r: w, b: head }, if armed { RED } else { DIM }, DT_LEFT | DT_VCENTER | DT_SINGLELINE);
    let paused = ezimage::PAUSED.load(std::sync::atomic::Ordering::Relaxed);
    for (i, (hb, icon)) in [(Hot::Snip, SCISSORS), (Hot::Pause, if paused { PLAY } else { PAUSE }), (Hot::Clear, SWEEP)].into_iter().enumerate() {
        let (bx, by, b) = header_btn(i as i32, w, s);
        let r = R { l: bx as i32, t: by as i32, r: (bx + b) as i32, b: (by + b) as i32 };
        if hb == Hot::Clear && armed {
            cv.rrect(r, 6.0 * sf, RED, 0.9);
        } else if g.hot == Some(hb) {
            cv.rrect(r, 6.0 * sf, c(255, 255, 255), 0.1);
        }
        cv.path_icon(icon, bx + b / 2.0, by + b / 2.0, 18.0 * sf, TEXT, 1.0);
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
    popfx::present(g.hwnd, &back, s);
    back.free();
}

fn draw_tile(cv: &crate::canvas::Canvas, id: u64, t: &Tile, g: &Gallery, tw: i32, th: i32, thumbs: Option<&HashMap<(u64, i32, i32), Vec<u32>>>) {
    let s = g.scale;
    let sf = s as f32;
    let (x, y) = (t.x.round() as i32, (t.y - g.scroll).round() as i32);
    if t.a <= 0.01 {
        return;
    }
    let rad = 6.0 * sf;
    // shrinks a little as it appears or goes
    let sh = ((1.0 - t.a) * 0.08 * tw as f32) as i32;
    let r = R { l: x + sh, t: y + sh, r: x + tw - sh, b: y + th - sh };
    cv.rrect(r, rad, TILE, t.a);
    if let Some(px) = thumbs.and_then(|m| m.get(&(id, tw, th))) {
        let (w2, h2) = (tw as f32 / 2.0, th as f32 / 2.0);
        for j in 0..th {
            let qy = ((j as f32 + 0.5) - h2).abs() - (h2 - rad);
            for i in 0..tw {
                let p = px[(j * tw + i) as usize];
                let a = (p >> 24) as f32 / 255.0;
                if a <= 0.0 {
                    continue;
                }
                let qx = ((i as f32 + 0.5) - w2).abs() - (w2 - rad);
                let d = (qx.max(0.0).powi(2) + qy.max(0.0).powi(2)).sqrt() + qx.max(qy).min(0.0) - rad;
                let cov = (0.5 - d).clamp(0.0, 1.0);
                if cov > 0.0 {
                    cv.blend(x + i, y + j, p & 0x00FF_FFFF, a * cov * t.a);
                }
            }
        }
    }
    let pinned = g.items.iter().any(|i| i.id == id && i.pinned);
    // pinned images always show their pin
    if pinned && t.hover < 0.99 {
        let (px_, py_) = buttons(x as f32, y as f32, s)[4];
        let br = (BTN * s / 2.0) as f32;
        cv.disc(px_, py_, br, c(20, 20, 20), 0.7 * (1.0 - t.hover) * t.a);
        cv.path_icon(PIN, px_, py_, 15.0 * sf, c(255, 255, 255), (1.0 - t.hover) * t.a);
    }
    // the corner buttons fade in on hover
    if t.hover > 0.01 {
        let hb = match g.hot {
            Some(Hot::Tile(h, b)) if h == id => b,
            _ => None,
        };
        let br = (BTN * s / 2.0) as f32;
        for (k, (cx, cy)) in buttons(x as f32, y as f32, s).iter().enumerate() {
            let k = k as u8;
            let hot = hb == Some(k);
            let (fill, fa) = if k == 3 {
                (RED, if hot { 1.0 } else { 0.85 })
            } else if k == 4 && pinned {
                (c(236, 236, 236), 0.95)
            } else {
                (c(20, 20, 20), if hot { 0.9 } else { 0.7 })
            };
            cv.disc(*cx, *cy, br, fill, fa * t.hover * t.a);
            if hot && k != 3 {
                cv.disc(*cx, *cy, br, c(255, 255, 255), 0.12 * t.hover);
            }
            let done = matches!(g.done, Some((d, b, _)) if d == id && b == k);
            let icon = if done {
                CHECK
            } else {
                [COPY, EDIT, DOWN, TRASH, PIN][k as usize]
            };
            let ic = if k == 4 && pinned { c(20, 20, 20) } else { c(255, 255, 255) };
            cv.path_icon(icon, *cx, *cy, 15.0 * sf, ic, t.hover * t.a);
        }
    }
}

unsafe fn act(hot: Hot) {
    match hot {
        Hot::Snip => {
            close();
            crate::ezimage::snip();
        }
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
        Hot::Tile(id, Some(4)) => {
            let on = ezimage::items().iter().any(|i| i.id == id && i.pinned);
            ezimage::set_pinned(id, !on);
            refresh();
        }
        Hot::Tile(id, Some(0)) => {
            if ezimage::copy_image(id) {
                mark_done(id, 0);
            }
        }
        Hot::Tile(id, Some(1)) => crate::ezedit::open(id),
        Hot::Tile(id, Some(2)) => {
            if ezimage::download(id) {
                mark_done(id, 2);
            }
        }
        Hot::Tile(id, Some(3)) => {
            ezimage::remove(id);
            refresh();
        }
        Hot::Tile(id, _) => view(id),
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
            GAL.with(|g| {
                if let Some(g) = g.borrow_mut().as_mut() {
                    g.press = match hit(g, x, y, rc.right) {
                        Some(Hot::Tile(id, None)) => Some((id, x, y)),
                        _ => None,
                    };
                }
            });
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
            LRESULT(0)
        }
        WM_MOUSEWHEEL => {
            let d = ((wp.0 >> 16) & 0xffff) as i16 as f32;
            let mut rc = RECT::default();
            let _ = GetClientRect(hwnd, &mut rc);
            GAL.with(|g| {
                if let Some(g) = g.borrow_mut().as_mut() {
                    let ms = max_scroll(g, rc.bottom);
                    g.scroll_to = (g.scroll_to - d / 120.0 * (TILE_H + GAP) as f32 * g.scale as f32).clamp(0.0, ms);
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
            // clicked elsewhere: fly back in (but not for our own full-size view)
            if wp.0 & 0xffff == 0 {
                let other = HWND(lp.0 as *mut _);
                if !matches!(crate::util::class_name(other).as_str(), "AWMEzView" | "AWMEzEdit") {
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

// ---------- the full-size view ----------

struct View {
    hwnd: HWND,
    px: Vec<u32>,
    w: i32,
    h: i32,
    b: i32, // the white border round the picture (outside it, so no pixel is hidden)
}

thread_local! {
    static VIEW: RefCell<Option<View>> = const { RefCell::new(None) };
}

/// Show an image as big as it is (or as fits the screen), unfolding from its tile.
unsafe fn view(id: u64) {
    let Some((ghwnd, scale, tile)) = GAL.with(|g| {
        g.borrow().as_ref().map(|g| {
            let t = g.tiles.get(&id).map(|t| (t.x, t.y - g.scroll)).unwrap_or((0.0, 0.0));
            (g.hwnd, g.scale, t)
        })
    }) else {
        return;
    };
    let mut gr = RECT::default();
    let _ = GetWindowRect(ghwnd, &mut gr);
    let mons = monitors();
    let mon = mons.get(best_monitor(&mons, R { l: gr.left, t: gr.top, r: gr.right, b: gr.bottom })).map(|m| m.work).unwrap_or_default();
    let m = (24.0 * scale) as i32;
    let Some((px, w, h)) = ezimage::fitted(id, mon.w() - 2 * m, mon.h() - 2 * m) else { return };
    // the same thin white line the editor draws round its crop, so the snip's edge is clear
    // against whatever is behind it
    let b = ((1.5 * scale).round() as i32).max(1);
    let (x, y) = (mon.l + (mon.w() - w) / 2 - b, mon.t + (mon.h() - h) / 2 - b);
    let hinst: HINSTANCE = windows::Win32::System::LibraryLoader::GetModuleHandleW(None).map(|m| m.into()).unwrap_or_default();
    let Ok(hwnd) = CreateWindowExW(WS_EX_TOOLWINDOW | WS_EX_TOPMOST | WS_EX_LAYERED, w!("AWMEzView"), w!("EZ Image"), WS_POPUP, x, y, w + 2 * b, h + 2 * b, None, None, Some(hinst), None) else {
        return;
    };
    let _ = SetWindowDisplayAffinity(hwnd, WDA_EXCLUDEFROMCAPTURE);
    if let Some(old) = VIEW.with(|v| v.borrow_mut().replace(View { hwnd, px, w, h, b })) {
        popfx::dismiss(old.hwnd);
    }
    // unfolds from the middle of the tile it came from
    let (tw, th, ..) = dims(scale);
    let origin = ((gr.left as f32 + tile.0 + tw as f32 / 2.0) - x as f32, (gr.top as f32 + tile.1 + th as f32 / 2.0) - y as f32);
    popfx::bloom(hwnd, (x, y), origin);
    let _ = ShowWindow(hwnd, SW_SHOW);
    let _ = SetForegroundWindow(hwnd);
}

unsafe fn close_view(hwnd: HWND) {
    if !popfx::closing(hwnd) {
        popfx::dismiss(hwnd);
        // back to the gallery
        if let Some(g) = GAL.with(|g| g.borrow().as_ref().map(|g| g.hwnd)) {
            let _ = SetForegroundWindow(g);
        }
    }
}

unsafe extern "system" fn view_proc(hwnd: HWND, msg: u32, wp: WPARAM, lp: LPARAM) -> LRESULT {
    match msg {
        WM_PAINT => {
            let mut ps = PAINTSTRUCT::default();
            let _ = BeginPaint(hwnd, &mut ps);
            let _ = EndPaint(hwnd, &ps);
            VIEW.with(|v| {
                if let Some(v) = v.borrow().as_ref().filter(|v| v.hwnd == hwnd) {
                    let (ww, wh) = (v.w + 2 * v.b, v.h + 2 * v.b);
                    let back = Back::new(ww, wh);
                    let cv = back.canvas();
                    cv.fill(R { l: 0, t: 0, r: ww, b: wh }, c(250, 250, 250));
                    // transparent parts show on the popup grey
                    cv.fill(R { l: v.b, t: v.b, r: v.b + v.w, b: v.b + v.h }, BG);
                    for j in 0..v.h {
                        for i in 0..v.w {
                            let p = v.px[(j * v.w + i) as usize];
                            let a = (p >> 24) as f32 / 255.0;
                            if a > 0.0 {
                                cv.blend(i + v.b, j + v.b, p & 0x00FF_FFFF, a);
                            }
                        }
                    }
                    popfx::present(hwnd, &back, 1.0);
                    let mut back = back;
                    back.free();
                }
            });
            LRESULT(0)
        }
        WM_LBUTTONUP | WM_RBUTTONUP => {
            close_view(hwnd);
            LRESULT(0)
        }
        WM_KEYDOWN if wp.0 as u16 == VK_ESCAPE.0 => {
            close_view(hwnd);
            LRESULT(0)
        }
        WM_ACTIVATE if wp.0 & 0xffff == 0 => {
            if !popfx::closing(hwnd) {
                popfx::dismiss(hwnd);
            }
            // clicked somewhere else entirely: the gallery goes too (back to the gallery keeps it)
            let other = HWND(lp.0 as *mut _);
            let to_ours = !other.0.is_null() && matches!(crate::util::class_name(other).as_str(), "AWMGallery" | "AWMEzEdit");
            if !to_ours {
                close();
            }
            LRESULT(0)
        }
        WM_DESTROY => {
            VIEW.with(|v| {
                let mut v = v.borrow_mut();
                if v.as_ref().map(|x| x.hwnd == hwnd).unwrap_or(false) {
                    *v = None;
                }
            });
            popfx::forget(hwnd);
            LRESULT(0)
        }
        _ => DefWindowProcW(hwnd, msg, wp, lp),
    }
}
