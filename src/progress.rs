//! Taskbar progress (downloads, file copies, installers): apps report it with
//! ITaskbarList3::SetProgressValue/SetProgressState, which sends it to the window named by the
//! "TaskbandHWND" property of Shell_TrayWnd. AWM puts its own hidden window there, reads the
//! progress, and passes every message on to Explorer's own task band, so Explorer keeps working.
//! On exit the property is put back.
use std::cell::{Cell, RefCell};
use std::collections::HashMap;
use std::mem::zeroed;

use windows::core::{w, PCWSTR};
use windows::Win32::Foundation::*;
use windows::Win32::System::LibraryLoader::GetModuleHandleW;
use windows::Win32::UI::WindowsAndMessaging::*;

use crate::util::*;

const SET_VALUE: u32 = WM_USER + 64;
const SET_STATE: u32 = WM_USER + 65;
/// ITaskbarList3::SetOverlayIcon: wp the window, lp the icon (0 clears it). Discord's red unread
/// badge, Teams' status dot...
const SET_OVERLAY: u32 = WM_USER + 79;
const OVERLAY_IN_MS: f64 = 260.0;
const OVERLAY_OUT_MS: f64 = 180.0;

/// A window's overlay badge: AWM's own copy of the icon, when it appeared, when it was cleared.
struct Ov {
    icon: isize,
    t: f64,
    gone: Option<f64>,
}
pub const TBPF_INDETERMINATE: u32 = 0x1;
pub const TBPF_NORMAL: u32 = 0x2;
pub const TBPF_ERROR: u32 = 0x4;
pub const TBPF_PAUSED: u32 = 0x8;

#[derive(Clone, Copy, Default)]
struct P {
    state: u32,
    value: u64,
}

/// Apps whose progress is ignored. Spotify reports a sliver of progress at start-up that never
/// moves (a long-standing Spotify bug: Explorer's own taskbar shows it too).
const IGNORED: &[&str] = &["spotify.exe"];

fn ignored(win: isize) -> bool {
    let exe = unsafe { crate::taskbar::exe_path(HWND(win as *mut _)) }.to_lowercase();
    IGNORED.iter().any(|n| exe.ends_with(&format!("\\{n}")))
}

fn shown(x: &P) -> bool {
    x.state != 0
}

thread_local! {
    static HWND_: Cell<isize> = const { Cell::new(0) };
    static ORIG: Cell<isize> = const { Cell::new(0) }; // Explorer's own task band
    static PROG: RefCell<HashMap<isize, P>> = RefCell::new(HashMap::new());
    static OVER: RefCell<HashMap<isize, Ov>> = RefCell::new(HashMap::new());
    static LOGGED: RefCell<HashMap<(u32, isize), u32>> = RefCell::new(HashMap::new());
}

fn tray() -> Option<HWND> {
    unsafe { crate::traysvc::explorer_tray() }
}

const PROP: PCWSTR = w!("TaskbandHWND");

/// Explorer's own task band: the window the property names when that is a live Explorer window,
/// else the MSTaskSwWClass window inside the taskbar. (After AWM was killed the property can
/// still name its gone window.)
unsafe fn explorer_band(t: HWND) -> isize {
    let cur = HWND(GetPropW(t, PROP).0);
    if !cur.0.is_null() && IsWindow(Some(cur)).as_bool() {
        let mut buf = [0u16; 64];
        let n = GetClassNameW(cur, &mut buf) as usize;
        if String::from_utf16_lossy(&buf[..n]) != "AWMTaskband" {
            return cur.0 as isize;
        }
    }
    let rebar = FindWindowExW(Some(t), None, w!("ReBarWindow32"), PCWSTR::null()).unwrap_or_default();
    FindWindowExW(Some(rebar), None, w!("MSTaskSwWClass"), PCWSTR::null()).unwrap_or_default().0 as isize
}

/// Put AWM's window in as the receiver (again, e.g. after Explorer restarted).
unsafe fn hook() {
    let me = HWND_.with(|h| h.get());
    let Some(t) = tray() else { return };
    let band = explorer_band(t);
    if band != 0 && band != me {
        ORIG.with(|o| o.set(band));
    }
    let _ = SetPropW(t, PROP, Some(HANDLE(me as *mut _)));
    log(&format!("progress: hooked task band (explorer's was {:#x})", ORIG.with(|o| o.get())));
}

pub fn start() {
    if crate::util::awm_off() {
        return; // AWM is switched off; tray::set_off starts it again
    }
    unsafe {
        let Ok(m) = GetModuleHandleW(None) else { return };
        let inst = HINSTANCE(m.0);
        let cls = WNDCLASSW { lpfnWndProc: Some(proc_), hInstance: inst, lpszClassName: w!("AWMTaskband"), ..zeroed() };
        RegisterClassW(&cls);
        // a hidden top-level window (it must also get the TaskbarCreated broadcast)
        let Ok(h) = CreateWindowExW(WS_EX_TOOLWINDOW, w!("AWMTaskband"), w!(""), WS_POPUP, 0, 0, 0, 0, None, None, Some(inst), None) else {
            return;
        };
        if crate::admin::elevated() {
            // Windows would keep the messages of normal programs away from an elevated AWM
            for msg in WM_USER + 40..WM_USER + 100 {
                let _ = ChangeWindowMessageFilterEx(h, msg, MSGFLT_ALLOW, None);
            }
        }
        HWND_.with(|x| x.set(h.0 as isize));
        hook();
    }
}

/// Give the task band back to Explorer.
pub fn stop() {
    unsafe {
        let me = HWND_.with(|h| h.replace(0));
        if me == 0 {
            return;
        }
        if let Some(t) = tray() {
            if GetPropW(t, PROP).0 as isize == me {
                let orig = ORIG.with(|o| o.get());
                if orig != 0 {
                    let _ = SetPropW(t, PROP, Some(HANDLE(orig as *mut _)));
                } else {
                    let _ = RemovePropW(t, PROP);
                }
            }
        }
        let _ = DestroyWindow(HWND(me as *mut _));
    }
}

/// After a crash the property may still name AWM's (gone) window: point it back at Explorer's
/// task band (the MSTaskSwWClass window inside the taskbar).
pub fn repair() {
    unsafe {
        let Some(t) = tray() else { return };
        let cur = HWND(GetPropW(t, PROP).0);
        let me = HWND_.with(|h| h.get());
        if cur.0 as isize == me && me != 0 {
            return; // AWM is running and holds it
        }
        let band = explorer_band(t);
        if band != 0 && band != cur.0 as isize {
            let _ = SetPropW(t, PROP, Some(HANDLE(band as *mut _)));
        }
    }
}

/// Progress of window `hwnd`: (state, fraction 0..1). None when it shows none.
pub fn get(hwnd: isize) -> Option<(u32, f32)> {
    PROG.with(|p| {
        let p = p.borrow();
        let x = p.get(&hwnd)?;
        if !shown(x) {
            return None;
        }
        // the value arrives scaled to 0..0xFFFF (SetProgressValue(1, 4) comes in as 0x4000)
        let frac = (x.value as f64 / 65535.0) as f32;
        Some((x.state, frac.clamp(0.0, 1.0)))
    })
}

/// Any window shows progress (the bar keeps animating while one does).
pub fn any() -> bool {
    PROG.with(|p| {
        let mut p = p.borrow_mut();
        p.retain(|h, x| x.state != 0 && unsafe { IsWindow(Some(HWND(*h as *mut _))).as_bool() });
        p.values().any(shown)
    })
}

unsafe extern "system" fn proc_(hwnd: HWND, msg: u32, wp: WPARAM, lp: LPARAM) -> LRESULT {
    static CREATED: std::sync::OnceLock<u32> = std::sync::OnceLock::new();
    let created = *CREATED.get_or_init(|| RegisterWindowMessageW(w!("TaskbarCreated")));
    if msg == created {
        hook();
        return LRESULT(0);
    }
    if msg >= WM_USER && msg < 0x8000 {
        // the first few of each kind of message, per window
        let first = LOGGED.with(|l| {
            let mut l = l.borrow_mut();
            if l.len() >= 500 {
                return false; // any program can send these: the list must not grow forever
            }
            let n = l.entry((msg, wp.0 as isize)).or_insert(0);
            *n += 1;
            *n <= 6
        });
        if first {
            log(&format!("taskband msg WM_USER+{} wp {:#x} lp {:#x}", msg - WM_USER, wp.0, lp.0));
        }
        if (msg == SET_VALUE || msg == SET_STATE) && !ignored(wp.0 as isize) {
            let win = wp.0 as isize;
            PROG.with(|p| {
                let mut p = p.borrow_mut();
                let e = p.entry(win).or_default();
                if msg == SET_VALUE {
                    e.value = lp.0 as u64;
                    if e.state == 0 {
                        e.state = TBPF_NORMAL; // a value without a state means normal progress
                    }
                } else {
                    e.state = lp.0 as u32;
                    if e.state == 0 {
                        e.value = 0;
                    }
                }
            });
            crate::taskbar::kick();
        }
        if msg == SET_OVERLAY {
            set_overlay(wp.0 as isize, lp.0 as isize);
        }
        // everything goes on to Explorer's own task band too
        let orig = ORIG.with(|o| o.get());
        if orig != 0 && orig != hwnd.0 as isize {
            let mut res = 0usize;
            let _ = SendMessageTimeoutW(HWND(orig as *mut _), msg, wp, lp, SMTO_ABORTIFHUNG, 200, Some(&mut res));
            return LRESULT(res as isize);
        }
        return LRESULT(0);
    }
    DefWindowProcW(hwnd, msg, wp, lp)
}

/// Whether AWM is receiving apps' progress right now.
pub fn running() -> bool {
    HWND_.with(|h| h.get()) != 0
}

/// An app set (icon != 0) or cleared its taskbar button's overlay badge.
unsafe fn set_overlay(win: isize, icon: isize) {
    let now = now_ms();
    // the app may free its icon as soon as the call returns: keep a copy of it
    let copy = if icon != 0 { CopyIcon(HICON(icon as *mut _)).map(|h| h.0 as isize).unwrap_or(0) } else { 0 };
    OVER.with(|o| {
        let mut o = o.borrow_mut();
        if copy != 0 {
            match o.get_mut(&win) {
                // a new badge on one already showing (an unread count going up): swapped in place
                Some(x) if x.gone.is_none() => {
                    let _ = DestroyIcon(HICON(x.icon as *mut _));
                    x.icon = copy;
                }
                _ => {
                    if let Some(old) = o.insert(win, Ov { icon: copy, t: now, gone: None }) {
                        let _ = DestroyIcon(HICON(old.icon as *mut _));
                    }
                }
            }
        } else if let Some(x) = o.get_mut(&win) {
            if x.gone.is_none() {
                x.gone = Some(now);
            }
        }
    });
    crate::taskbar::kick();
}

/// `win`'s overlay badge right now: the icon and its scale (it pops in with a little overshoot,
/// and shrinks away when cleared).
pub fn overlay(win: isize, now: f64) -> Option<(isize, f32)> {
    OVER.with(|o| {
        let o = o.borrow();
        let x = o.get(&win)?;
        let p = ((now - x.t) / OVERLAY_IN_MS).clamp(0.0, 1.0);
        // ease out with a slight overshoot (back-out)
        let k = 1.70158;
        let q = p - 1.0;
        let grow = 1.0 + (k + 1.0) * q * q * q + k * q * q;
        let shrink = x.gone.map(|g| 1.0 - ((now - g) / OVERLAY_OUT_MS).clamp(0.0, 1.0)).unwrap_or(1.0);
        let shrink = shrink * shrink * (3.0 - 2.0 * shrink);
        let sc = (grow * shrink) as f32;
        (sc > 0.01).then_some((x.icon, sc))
    })
}

/// Some badge is still popping in or shrinking away (the bar keeps animating); drops cleared
/// ones and those of closed windows.
pub fn overlay_busy(now: f64) -> bool {
    OVER.with(|o| {
        let mut o = o.borrow_mut();
        o.retain(|h, x| {
            let keep = unsafe { IsWindow(Some(HWND(*h as *mut _))).as_bool() } && x.gone.map(|g| now - g < OVERLAY_OUT_MS + 50.0).unwrap_or(true);
            if !keep {
                unsafe {
                    let _ = DestroyIcon(HICON(x.icon as *mut _));
                }
            }
            keep
        });
        o.values().any(|x| now - x.t < OVERLAY_IN_MS + 50.0 || x.gone.is_some())
    })
}

/// As if window `hwnd` had reported this progress (for the README's pictures).
#[cfg(test)]
pub fn pretend(hwnd: isize, frac: f32) {
    PROG.with(|p| p.borrow_mut().insert(hwnd, P { state: TBPF_NORMAL, value: (frac * 65535.0) as u64 }));
}
