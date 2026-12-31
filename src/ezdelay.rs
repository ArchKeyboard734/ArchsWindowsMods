//! EZ Image's snip delay: a countdown before the screen is frozen, long enough to open a menu or
//! hover something first. It is set in the gallery, and is used up by one snip unless "Keep" is on.
use std::cell::RefCell;
use std::sync::atomic::{AtomicBool, AtomicU32, Ordering};

use windows::core::w;
use windows::Win32::Foundation::*;
use windows::Win32::Graphics::Gdi::*;
use windows::Win32::UI::WindowsAndMessaging::*;

use crate::canvas::{c, make_font, text, Back};
use crate::util::{best_monitor, monitors, now_ms, R};

/// Seconds between asking for a snip and the screen being frozen; 0 = at once.
static DELAY: AtomicU32 = AtomicU32::new(0);
/// The delay stays on after a snip.
static KEEP: AtomicBool = AtomicBool::new(false);

pub const MAX: u32 = 60;
/// What clicking goes through.
const STEPS: [u32; 4] = [0, 3, 5, 10];
const TIMER: usize = 1;

struct Count {
    hwnd: HWND,
    end: f64,
    secs: u32,
    scale: f64,
    at: (i32, i32),
    font: isize,
}

thread_local! {
    static COUNT: RefCell<Option<Count>> = const { RefCell::new(None) };
}

pub fn start_with(secs: u32, keep: bool) {
    DELAY.store(secs.min(MAX), Ordering::Relaxed);
    KEEP.store(keep, Ordering::Relaxed);
}

pub fn secs() -> u32 {
    DELAY.load(Ordering::Relaxed)
}

pub fn keep() -> bool {
    KEEP.load(Ordering::Relaxed)
}

pub fn set(secs: u32) {
    let secs = secs.min(MAX);
    if DELAY.swap(secs, Ordering::Relaxed) != secs {
        crate::config::ini_set("ez_delay", &secs.to_string());
    }
}

pub fn toggle_keep() {
    let on = !KEEP.fetch_xor(true, Ordering::Relaxed);
    crate::config::ini_set("ez_delay_keep", if on { "true" } else { "false" });
}

/// The delay a click changes `secs` to.
pub fn next(secs: u32) -> u32 {
    STEPS.into_iter().find(|s| *s > secs).unwrap_or(0)
}

/// The delay after `notches` of the wheel (up is longer).
pub fn scrolled(secs: u32, notches: i32) -> u32 {
    (secs as i32 + notches).clamp(0, MAX as i32) as u32
}

pub fn label(secs: u32) -> String {
    if secs == 0 { "Off".into() } else { format!("{secs} s") }
}

pub fn counting() -> bool {
    COUNT.with(|c| c.borrow().is_some())
}

/// Stop the countdown; false when there was none.
pub unsafe fn cancel() -> bool {
    let Some(c) = COUNT.with(|c| c.borrow_mut().take()) else { return false };
    let _ = DestroyWindow(c.hwnd);
    let _ = DeleteObject(HGDIOBJ(c.font as *mut _));
    true
}

/// Count down on the screen the mouse is on, then snip.
pub unsafe fn start(secs: u32) {
    cancel();
    crate::screen::warm();
    let hinst: HINSTANCE = windows::Win32::System::LibraryLoader::GetModuleHandleW(None).map(|m| m.into()).unwrap_or_default();
    let cls = WNDCLASSW { lpfnWndProc: Some(proc_), hInstance: hinst, lpszClassName: w!("AWMSnipDelay"), ..Default::default() };
    RegisterClassW(&cls); // (fails harmlessly when already registered)
    let mut p = POINT::default();
    let _ = GetCursorPos(&mut p);
    let mons = monitors();
    let Some(m) = mons.get(best_monitor(&mons, R { l: p.x, t: p.y, r: p.x + 1, b: p.y + 1 })) else { return crate::ezsnip::snip() };
    let scale = m.dpi.max(96) as f64 / 96.0;
    // it is only looked at: clicks go through to what is under it
    let ex = WS_EX_TOPMOST | WS_EX_TOOLWINDOW | WS_EX_LAYERED | WS_EX_TRANSPARENT | WS_EX_NOACTIVATE;
    let Ok(hwnd) = CreateWindowExW(ex, w!("AWMSnipDelay"), w!("Snip"), WS_POPUP, 0, 0, 1, 1, None, None, Some(hinst), None) else { return crate::ezsnip::snip() };
    let _ = SetWindowDisplayAffinity(hwnd, WDA_EXCLUDEFROMCAPTURE);
    let (w, _) = size(scale);
    let at = ((m.work.l + m.work.r - w) / 2, m.work.t + (24.0 * scale) as i32);
    let count = Count { hwnd, end: now_ms() + secs as f64 * 1000.0, secs, scale, at, font: make_font((16.0 * scale) as i32, 600) };
    show(&count);
    COUNT.with(|c| *c.borrow_mut() = Some(count));
    let _ = ShowWindow(hwnd, SW_SHOWNOACTIVATE);
    SetTimer(Some(hwnd), TIMER, 30, None);
}

fn size(s: f64) -> (i32, i32) {
    ((132.0 * s) as i32, (44.0 * s) as i32)
}

unsafe fn show(c: &Count) {
    let mut b = draw(c.scale, c.font, c.end - now_ms(), c.secs);
    let (w, h) = (b.w, b.h);
    crate::popfx::ulw(c.hwnd, b.px(), w, h, h as f32 / 2.0, c.at, (0, 0, w, h), 255);
    b.free();
}

/// A ring that runs out, and the seconds left.
unsafe fn draw(s: f64, font: isize, left: f64, secs: u32) -> Back {
    use std::f32::consts::PI;
    let (w, h) = size(s);
    let sf = s as f32;
    let b = Back::new(w, h);
    let cv = b.canvas();
    cv.fill(R { l: 0, t: 0, r: w, b: h }, c(74, 74, 74));
    cv.rrect(R { l: 1, t: 1, r: w - 1, b: h - 1 }, h as f32 / 2.0 - 1.0, c(32, 32, 32), 1.0);
    let (cx, cy, r) = (h as f32 / 2.0 + 2.0 * sf, h as f32 / 2.0, 11.0 * sf);
    cv.arc(cx, cy, r, 3.0 * sf, 0.0, PI, c(255, 255, 255), 0.18);
    let part = (left / (secs as f64 * 1000.0)).clamp(0.0, 1.0) as f32;
    if part > 0.0 {
        // from the top, clockwise
        cv.arc(cx, cy, r, 3.0 * sf, 1.5 * PI - PI * part, PI * part, c(255, 255, 255), 1.0);
    }
    let txt = format!("Snip in {}", (left / 1000.0).ceil().max(1.0) as u32);
    text(b.dc, font, &txt, R { l: h, t: 0, r: w - (8.0 * s) as i32, b: h }, c(236, 236, 236), DT_LEFT | DT_VCENTER | DT_SINGLELINE);
    b
}

unsafe extern "system" fn proc_(hwnd: HWND, msg: u32, wp: WPARAM, lp: LPARAM) -> LRESULT {
    if msg == WM_TIMER && wp.0 == TIMER {
        let over = COUNT.with(|c| c.borrow().as_ref().filter(|c| c.hwnd == hwnd).map(|c| {
            show(c);
            now_ms() >= c.end
        }));
        if over == Some(true) {
            cancel();
            crate::ezsnip::snip();
            if !keep() {
                set(0);
            }
        }
        return LRESULT(0);
    }
    DefWindowProcW(hwnd, msg, wp, lp)
}

#[test]
fn clicking_and_scrolling_go_through_the_delays() {
    let mut v = vec![0];
    for _ in 0..4 {
        v.push(next(*v.last().unwrap()));
    }
    assert_eq!(v, [0, 3, 5, 10, 0]);
    assert_eq!((next(4), next(12)), (5, 0));
    assert_eq!((scrolled(0, -1), scrolled(0, 2), scrolled(59, 5)), (0, 2, 60));
    assert_eq!((label(0), label(7)), ("Off".into(), "7 s".into()));
}

/// Not a check but a look: `cargo test -- --ignored pictures` draws the countdown to %AWM_PICS%.
#[test]
#[ignore]
fn pictures_of_the_countdown() {
    let Ok(dir) = std::env::var("AWM_PICS") else { return };
    unsafe {
        let _ = windows::Win32::System::Com::CoInitializeEx(None, windows::Win32::System::Com::COINIT_MULTITHREADED);
        let f = make_font(32, 600);
        let mut b = draw(2.0, f, 6400.0, 10);
        crate::ezedit::save_picture(&dir, "countdown", &b);
        b.free();
    }
}
