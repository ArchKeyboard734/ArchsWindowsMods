//! Shared popup effects. Popups are per-pixel-alpha (layered) windows: Windows only ever shows
//! the finished image handed to `ulw`, so there is never an unpainted (white) frame, and the
//! rounded corners are antialiased. On top of that: cards fly out from behind the taskbar and
//! back in when they close; menus unfold and fold back up.
use std::cell::RefCell;
use std::collections::HashMap;

use windows::core::{w, PCWSTR};
use windows::Win32::Foundation::*;
use windows::Win32::Graphics::Gdi::*;
use windows::Win32::UI::WindowsAndMessaging::*;

use crate::canvas::Back;
use crate::taskbar::Edge;
use crate::util::*;

/// Corner radius of the popups (dip).
pub const RADIUS: f64 = 8.0;

const FLY_MS: f64 = 170.0;
const FLY_BACK_MS: f64 = 140.0;
const UNFOLD_MS: f64 = 150.0;
const FOLD_MS: f64 = 110.0;
/// One animation step never moves on by more than this, however late its timer tick comes: when
/// the thread is busy (Start drawing its icons) the animation slows down instead of jumping.
const MAX_STEP_MS: f64 = 34.0;
/// The animation starts this long after the popup is created (about 2 frames): it is painted
/// in full first, and only then shown.
const DELAY_MS: f64 = 0.0;
const TIMER: usize = 0x4657; // per popup window

#[derive(Clone, Copy)]
enum Mode {
    /// slides between `from` (tucked behind the bar) and `to`, cut off where it is still
    /// behind the bar's inner edge
    Slide { edge: Edge, line: i32, from: (i32, i32), to: (i32, i32) },
    /// a menu: starts as a small circle at `origin` (window coordinates, where it was opened)
    /// and grows into its full rounded shape, its contents fading in
    Bloom { at: (i32, i32), origin: (f32, f32) },
}

#[derive(Clone, Copy)]
struct Anim {
    mode: Mode,
    last: f64,     // time of the last step
    s: f64,        // progress now: 0 = tucked away / folded, 1 = fully open
    closing: bool, // running backwards; the window is destroyed at 0
    running: bool,
    shown: bool, // the delay is over
    ready: f64,  // when it may show: DELAY_MS after its first painted frame (0 = not painted yet)
}

/// The last painted frame of a popup, so animation steps can re-show it without repainting.
struct Frame {
    px: Vec<u32>,
    w: i32,
    h: i32,
    rad: f32,
}

thread_local! {
    // every popup that has an animation, for as long as it exists (so it can animate closed)
    static ANIMS: RefCell<HashMap<isize, Anim>> = RefCell::new(HashMap::new());
    static FRAMES: RefCell<HashMap<isize, Frame>> = RefCell::new(HashMap::new());
    static OUT: RefCell<Option<Back>> = const { RefCell::new(None) };
}

/// The taskbar window that holds `r`, if any (popups sit beside the whole bar, and fly out from
/// behind it).
pub fn bar_rect_at(r: R) -> Option<R> {
    let (cx, cy) = ((r.l + r.r) / 2, (r.t + r.b) / 2);
    unsafe {
        let mut h: Option<HWND> = None;
        loop {
            let next = FindWindowExW(None, h, w!("AWMTaskbar"), PCWSTR::null()).ok()?;
            if next.0.is_null() {
                return None;
            }
            let mut wr = RECT::default();
            if GetWindowRect(next, &mut wr).is_ok() && wr.left <= cx && cx < wr.right && wr.top <= cy && cy < wr.bottom {
                return Some(R { l: wr.left, t: wr.top, r: wr.right, b: wr.bottom });
            }
            h = Some(next);
        }
    }
}

/// The bar's inner edge (the line popups slide out from behind).
pub fn inner_line(edge: Edge, bar: R) -> i32 {
    match edge {
        Edge::Left => bar.r,
        Edge::Right => bar.l,
        Edge::Top => bar.b,
        Edge::Bottom => bar.t,
    }
}

/// Where a w x h popup is when fully tucked behind the bar, on the same line as its final spot
/// (x, y).
pub fn tucked(edge: Edge, bar: R, x: i32, y: i32, w: i32, h: i32) -> (i32, i32) {
    match edge {
        Edge::Left => (bar.r - w, y),
        Edge::Right => (bar.l, y),
        Edge::Top => (x, bar.b - h),
        Edge::Bottom => (x, bar.t),
    }
}

/// The part of a w x h window at `pos` that is outside the bar (window coordinates).
pub fn outside(edge: Edge, line: i32, pos: (i32, i32), w: i32, h: i32) -> (i32, i32, i32, i32) {
    match edge {
        Edge::Left => ((line - pos.0).max(0), 0, w, h),
        Edge::Right => (0, 0, (line - pos.0).min(w), h),
        Edge::Top => (0, (line - pos.1).max(0), w, h),
        Edge::Bottom => (0, 0, w, (line - pos.1).min(h)),
    }
}

/// Antialiased coverage of pixel (x, y) by a w x h rounded rectangle of radius `rad`.
#[inline]
fn corner_cov(x: i32, y: i32, w: i32, h: i32, rad: f32) -> f32 {
    let (px, py) = (x as f32 + 0.5, y as f32 + 0.5);
    let cx = px.clamp(rad, w as f32 - rad);
    let cy = py.clamp(rad, h as f32 - rad);
    let (dx, dy) = (px - cx, py - cy);
    if dx == 0.0 && dy == 0.0 {
        return 1.0;
    }
    (rad + 0.5 - (dx * dx + dy * dy).sqrt()).clamp(0.0, 1.0)
}

/// Put `px` (w x h, 0x00RRGGBB) on screen as the window's image at `pos`: rounded corners of
/// `rad` px, everything outside `clip` (window coordinates) transparent, `alpha` overall.
pub fn ulw(hwnd: HWND, px: &[u32], w: i32, h: i32, rad: f32, pos: (i32, i32), clip: (i32, i32, i32, i32), alpha: u8) {
    if w <= 0 || h <= 0 || px.len() < (w * h) as usize {
        return;
    }
    OUT.with(|o| {
        let mut o = o.borrow_mut();
        if o.as_ref().map(|b| b.w != w || b.h != h).unwrap_or(true) {
            if let Some(mut old) = o.take() {
                unsafe { old.free() };
            }
            *o = Some(unsafe { Back::new(w, h) });
        }
        let out = o.as_mut().unwrap();
        let dst = out.px_mut();
        let rad = rad.min(w as f32 / 2.0).min(h as f32 / 2.0).max(0.0);
        let ri = rad.ceil() as i32;
        for y in 0..h {
            let row = (y * w) as usize;
            let edge_row = y < ri || y >= h - ri;
            for x in 0..w {
                let i = row + x as usize;
                if x < clip.0 || x >= clip.2 || y < clip.1 || y >= clip.3 {
                    dst[i] = 0;
                    continue;
                }
                let p = px[i] & 0x00FF_FFFF;
                let cov = if edge_row && (x < ri || x >= w - ri) { corner_cov(x, y, w, h, rad) } else { 1.0 };
                dst[i] = if cov >= 1.0 {
                    p | 0xFF00_0000
                } else if cov <= 0.0 {
                    0
                } else {
                    // premultiplied
                    let a = (cov * 255.0).round() as u32;
                    let r = ((p >> 16) & 255) * a / 255;
                    let g = ((p >> 8) & 255) * a / 255;
                    let b = (p & 255) * a / 255;
                    (a << 24) | (r << 16) | (g << 8) | b
                };
            }
        }
        let blend = BLENDFUNCTION { BlendOp: AC_SRC_OVER as u8, BlendFlags: 0, SourceConstantAlpha: alpha, AlphaFormat: AC_SRC_ALPHA as u8 };
        unsafe {
            let _ = UpdateLayeredWindow(
                hwnd,
                None,
                Some(&POINT { x: pos.0, y: pos.1 }),
                Some(&SIZE { cx: w, cy: h }),
                Some(out.dc),
                Some(&POINT { x: 0, y: 0 }),
                COLORREF(0),
                Some(&blend),
                ULW_ALPHA,
            );
        }
    });
}

/// Show a freshly painted frame of a popup (call at the end of its WM_PAINT instead of
/// blitting). Animations re-use the last frame.
pub fn present(hwnd: HWND, back: &Back, scale: f64) {
    FRAMES.with(|f| {
        let mut f = f.borrow_mut();
        let fr = f.entry(hwnd.0 as isize).or_insert_with(|| Frame { px: Vec::new(), w: 0, h: 0, rad: 0.0 });
        fr.px.clear();
        fr.px.extend_from_slice(back.px());
        fr.w = back.w;
        fr.h = back.h;
        fr.rad = (RADIUS * scale) as f32;
    });
    // the delay before showing counts from the first finished frame, not from creation (a
    // slow first paint would otherwise eat the whole animation)
    ANIMS.with(|m| {
        if let Some(a) = m.borrow_mut().get_mut(&(hwnd.0 as isize)) {
            if a.ready == 0.0 {
                a.ready = now_ms() + DELAY_MS;
            }
        }
    });
    compose(hwnd);
}

/// Put the last frame on screen, placed and cut as the animation (if any) has it now.
fn compose(hwnd: HWND) {
    let key = hwnd.0 as isize;
    // a finished opening animation is no animation: frames then take the plain (fast) path
    let anim = ANIMS.with(|m| m.borrow().get(&key).copied()).filter(|a| !(a.shown && !a.running && !a.closing && a.s >= 1.0));
    draw(hwnd, anim);
}

/// Put the last frame on screen as `anim` has it (None: plainly, where the window is).
fn draw(hwnd: HWND, anim: Option<Anim>) {
    let key = hwnd.0 as isize;
    FRAMES.with(|f| {
        let f = f.borrow();
        let Some(fr) = f.get(&key) else { return };
        let (w, h) = (fr.w, fr.h);
        match anim {
            Some(a) if !a.shown => {
                // still waiting: painted, but fully transparent (it still has to be a real,
                // shown window, or it can't take the focus)
                let at = match a.mode {
                    Mode::Slide { from, .. } => from,
                    Mode::Bloom { at, .. } => at,
                };
                ulw(hwnd, &fr.px, w, h, fr.rad, at, (0, 0, w, h), 0);
            }
            Some(a) => {
                let e = ease(a.s);
                match a.mode {
                    Mode::Slide { edge, line, from, to } => {
                        let pos = (lerp_i(from.0, to.0, e), lerp_i(from.1, to.1, e));
                        ulw(hwnd, &fr.px, w, h, fr.rad, pos, outside(edge, line, pos, w, h), 255);
                    }
                    Mode::Bloom { at, origin } => {
                        let e = e as f32;
                        let r0 = (fr.rad * 0.8).max(3.0);
                        let ox = origin.0.clamp(r0, (w as f32 - r0).max(r0));
                        let oy = origin.1.clamp(r0, (h as f32 - r0).max(r0));
                        let lf = |a: f32, b: f32| a + (b - a) * e;
                        let rect = (lf(ox - r0, 0.0), lf(oy - r0, 0.0), lf(ox + r0, w as f32), lf(oy + r0, h as f32));
                        let ca = (((a.s as f32) - 0.35) / 0.5).clamp(0.0, 1.0);
                        ulw_bloom(hwnd, &fr.px, w, h, at, rect, lf(r0, fr.rad), ca * ca * (3.0 - 2.0 * ca));
                    }
                }
            }
            None => {
                let mut wr = RECT::default();
                unsafe {
                    let _ = GetWindowRect(hwnd, &mut wr);
                }
                ulw(hwnd, &fr.px, w, h, fr.rad, (wr.left, wr.top), (0, 0, w, h), 255);
            }
        }
    });
}

fn ease(s: f64) -> f64 {
    1.0 - (1.0 - s).powi(3) // ease out on the way out, so ease in on the way back
}

fn lerp_i(a: i32, b: i32, t: f64) -> i32 {
    a + ((b - a) as f64 * t).round() as i32
}

/// Start the fly-out of a popup created at its tucked position (see `tucked`). Call before
/// showing the window. The window must be WS_EX_LAYERED and paint through `present`.
pub fn fly(hwnd: HWND, edge: Edge, bar: R, from: (i32, i32), to: (i32, i32)) {
    begin(hwnd, Mode::Slide { edge, line: inner_line(edge, bar), from, to });
}

/// Start the bloom of a menu placed at `at`, growing from `origin` (window coordinates: the
/// point it was opened at). Call before showing it.
pub fn bloom(hwnd: HWND, at: (i32, i32), origin: (f32, f32)) {
    begin(hwnd, Mode::Bloom { at, origin });
}

fn begin(hwnd: HWND, mode: Mode) {
    let a = Anim { mode, last: 0.0, s: 0.0, closing: false, running: true, shown: false, ready: 0.0 };
    ANIMS.with(|m| m.borrow_mut().insert(hwnd.0 as isize, a));
    unsafe {
        // a layered window that has never shown anything gets no paint messages: paint it
        // directly once (its WM_PAINT draws into its own buffer and hands that to `present`)
        let _ = SendMessageW(hwnd, WM_PAINT, None, None);
        SetTimer(Some(hwnd), TIMER, 8, Some(timer_proc));
    }
}

/// Close a popup: it flies back behind the bar (or folds up) and is destroyed at the end.
/// Popups without an animation are destroyed straight away. Calling it again while it is
/// already closing does nothing.
pub fn dismiss(hwnd: HWND) {
    let started = ANIMS.with(|m| {
        let mut m = m.borrow_mut();
        match m.get_mut(&(hwnd.0 as isize)) {
            Some(a) if a.closing => Some(false),
            Some(a) if !a.shown => None, // never seen: just go
            Some(a) => {
                a.closing = true;
                a.running = true;
                a.last = now_ms();
                Some(true)
            }
            None => None,
        }
    });
    unsafe {
        match started {
            Some(true) => {
                SetTimer(Some(hwnd), TIMER, 8, Some(timer_proc));
            }
            Some(false) => {}
            None => {
                let _ = DestroyWindow(hwnd);
            }
        }
    }
}

/// True while the popup is animating closed (it should ignore input then).
pub fn closing(hwnd: HWND) -> bool {
    ANIMS.with(|m| m.borrow().get(&(hwnd.0 as isize)).map(|a| a.closing).unwrap_or(false))
}

unsafe extern "system" fn timer_proc(hwnd: HWND, _m: u32, _id: usize, _t: u32) {
    step(hwnd);
}

/// Forget a popup that is being destroyed.
pub fn forget(hwnd: HWND) {
    ANIMS.with(|m| m.borrow_mut().remove(&(hwnd.0 as isize)));
    FRAMES.with(|f| f.borrow_mut().remove(&(hwnd.0 as isize)));
}

fn step(hwnd: HWND) {
    let key = hwnd.0 as isize;
    let Some(mut a) = ANIMS.with(|m| m.borrow().get(&key).copied()).filter(|a| a.running) else {
        unsafe {
            let _ = KillTimer(Some(hwnd), TIMER);
        }
        return;
    };
    let now = now_ms();
    if !a.shown {
        if a.ready == 0.0 || now < a.ready {
            return; // not painted yet, or painted and waiting
        }
        a.shown = true;
        a.last = now;
    }
    let slide = matches!(a.mode, Mode::Slide { .. });
    let dt = (now - a.last).clamp(0.0, MAX_STEP_MS);
    a.last = now;
    a.s = if a.closing {
        (a.s - dt / if slide { FLY_BACK_MS } else { FOLD_MS }).max(0.0)
    } else {
        (a.s + dt / if slide { FLY_MS } else { UNFOLD_MS }).min(1.0)
    };
    let done = if a.closing { a.s <= 0.0 } else { a.s >= 1.0 };
    a.running = !done;
    ANIMS.with(|m| m.borrow_mut().insert(key, a));
    unsafe {
        if done {
            let _ = KillTimer(Some(hwnd), TIMER);
            if a.closing {
                let _ = DestroyWindow(hwnd);
                return;
            }
        }
    }
    if done {
        // the last step puts the popup exactly on its spot, drawn plainly (as every later frame
        // is). Skipping it would leave the window wherever the step before had put it: part-way
        // out, half behind the bar.
        let pos = match a.mode {
            Mode::Slide { to, .. } => to,
            Mode::Bloom { at, .. } => at,
        };
        FRAMES.with(|f| {
            if let Some(fr) = f.borrow().get(&key) {
                ulw(hwnd, &fr.px, fr.w, fr.h, fr.rad, pos, (0, 0, fr.w, fr.h), 255);
            }
        });
        return;
    }
    draw(hwnd, Some(a));
}

/// Antialiased coverage of pixel (x, y) by the rounded rectangle `r` (l, t, r, b) of radius `rad`.
#[inline]
fn rr_cov(x: i32, y: i32, r: (f32, f32, f32, f32), rad: f32) -> f32 {
    let (px, py) = (x as f32 + 0.5, y as f32 + 0.5);
    let (il, ir) = (r.0 + rad, r.2 - rad);
    let (it, ib) = (r.1 + rad, r.3 - rad);
    let cx = if il <= ir { px.clamp(il, ir) } else { (r.0 + r.2) / 2.0 };
    let cy = if it <= ib { py.clamp(it, ib) } else { (r.1 + r.3) / 2.0 };
    let d = ((px - cx).powi(2) + (py - cy).powi(2)).sqrt();
    (rad + 0.5 - d).clamp(0.0, 1.0)
}

#[inline]
fn mix(a: u32, b: u32, t: f32) -> u32 {
    let ch = |s: u32| {
        let (x, y) = (((a >> s) & 255) as f32, ((b >> s) & 255) as f32);
        ((x + (y - x) * t).round() as u32) << s
    };
    ch(16) | ch(8) | ch(0)
}

/// A menu's frame during its bloom: only the rounded rectangle `rect` (window coordinates) of
/// radius `rad` shows, with a 1px border along its edge; inside, the menu's own pixels fade in
/// (`ca`) over its plain background.
fn ulw_bloom(hwnd: HWND, px: &[u32], w: i32, h: i32, pos: (i32, i32), rect: (f32, f32, f32, f32), rad: f32, ca: f32) {
    const BG: u32 = 0x20_20_20;
    const BORDER: u32 = 0x4A_4A_4A;
    if w <= 0 || h <= 0 || px.len() < (w * h) as usize {
        return;
    }
    let rad = rad.min((rect.2 - rect.0) / 2.0).min((rect.3 - rect.1) / 2.0).max(0.0);
    let inner = (rect.0 + 1.0, rect.1 + 1.0, rect.2 - 1.0, rect.3 - 1.0);
    let irad = (rad - 1.0).max(0.0);
    let mut img = vec![0u32; (w * h) as usize];
    let (y0, y1) = ((rect.1.floor() as i32).max(0), (rect.3.ceil() as i32).min(h));
    let (x0, x1) = ((rect.0.floor() as i32).max(0), (rect.2.ceil() as i32).min(w));
    for y in y0..y1 {
        for x in x0..x1 {
            let i = (y * w + x) as usize;
            let a = rr_cov(x, y, rect, rad);
            if a <= 0.0 {
                continue;
            }
            let fill = mix(BG, px[i] & 0x00FF_FFFF, ca);
            let col = mix(BORDER, fill, rr_cov(x, y, inner, irad));
            // the caller's ulw would mask again: hand it premultiplied-free colour + coverage
            img[i] = col | (((a * 255.0).round() as u32) << 24);
        }
    }
    // straight to the window (ulw's own corner mask is for full frames)
    OUT.with(|o| {
        let mut o = o.borrow_mut();
        if o.as_ref().map(|b| b.w != w || b.h != h).unwrap_or(true) {
            if let Some(mut old) = o.take() {
                unsafe { old.free() };
            }
            *o = Some(unsafe { Back::new(w, h) });
        }
        let out = o.as_mut().unwrap();
        let dst = out.px_mut();
        for (d, s) in dst.iter_mut().zip(img.iter()) {
            let a = s >> 24;
            *d = if a == 255 {
                *s
            } else if a == 0 {
                0
            } else {
                let r = ((s >> 16) & 255) * a / 255;
                let g = ((s >> 8) & 255) * a / 255;
                let b = (s & 255) * a / 255;
                (a << 24) | (r << 16) | (g << 8) | b
            };
        }
        let blend = BLENDFUNCTION { BlendOp: AC_SRC_OVER as u8, BlendFlags: 0, SourceConstantAlpha: 255, AlphaFormat: AC_SRC_ALPHA as u8 };
        unsafe {
            let _ = UpdateLayeredWindow(
                hwnd,
                None,
                Some(&POINT { x: pos.0, y: pos.1 }),
                Some(&SIZE { cx: w, cy: h }),
                Some(out.dc),
                Some(&POINT { x: 0, y: 0 }),
                COLORREF(0),
                Some(&blend),
                ULW_ALPHA,
            );
        }
    });
}

/// The window was dragged to `pos` (screen): keep its animation and frame there.
pub fn moved(hwnd: HWND, pos: (i32, i32)) {
    ANIMS.with(|m| {
        if let Some(a) = m.borrow_mut().get_mut(&(hwnd.0 as isize)) {
            match &mut a.mode {
                Mode::Slide { from, to, .. } => {
                    *from = pos;
                    *to = pos;
                }
                Mode::Bloom { at, .. } => *at = pos,
            }
        }
    });
    // once the opening animation is over, frames go where the window is: move the window too
    unsafe {
        let _ = SetWindowPos(hwnd, None, pos.0, pos.1, 0, 0, SWP_NOSIZE | SWP_NOZORDER | SWP_NOACTIVATE);
    }
    compose(hwnd);
}
