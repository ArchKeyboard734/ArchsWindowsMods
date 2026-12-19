//! The tray icon (a red star) and its menu.
use std::ffi::c_void;
use std::mem::{size_of, zeroed};
use std::sync::atomic::{AtomicBool, AtomicIsize, Ordering};

use windows::core::{w, PCWSTR};
use windows::Win32::Foundation::*;
use windows::Win32::UI::Shell::*;
use windows::Win32::UI::WindowsAndMessaging::*;

use crate::config;
use crate::flick;
use crate::taskbar::{self, Edge};

pub static QUIT: AtomicBool = AtomicBool::new(false);
static ICON: AtomicIsize = AtomicIsize::new(0);
const WM_TRAY: u32 = WM_APP + 1;

const ID_FLICK: usize = 1;
const ID_EXIT: usize = 2;
const ID_STARTUP: usize = 5;
const ID_SETTINGS: usize = 6;
const ID_OFF: usize = 7;
static TRAY: AtomicIsize = AtomicIsize::new(0);
/// posted by a second launch of awm.exe: show the settings
pub const WM_SHOW_SETTINGS: u32 = WM_APP + 2;

fn wide(s: &str) -> Vec<u16> {
    s.encode_utf16().chain(std::iter::once(0)).collect()
}

/// AWM's logo (res/awm.svg, compiled into the exe as icon 1; the grey "AWM is off" copy is
/// icon 2) at `size` px, picked by Windows from the sizes the icon file holds.
pub fn logo_icon(size: i32, off: bool) -> HICON {
    unsafe {
        let inst = windows::Win32::System::LibraryLoader::GetModuleHandleW(None).ok().map(|m| HINSTANCE(m.0));
        let id = PCWSTR(if off { 2 } else { 1 } as *const u16);
        match LoadImageW(inst, id, IMAGE_ICON, size, size, LR_DEFAULTCOLOR) {
            Ok(h) => HICON(h.0),
            Err(_) => LoadIconW(None, IDI_APPLICATION).unwrap_or_default(),
        }
    }
}

/// The (red) logo as an icon of `size` px.
pub fn star_icon(size: i32) -> HICON {
    logo_icon(size, false)
}

unsafe fn tray_data(hwnd: HWND, icon: HICON, tip: &str) -> NOTIFYICONDATAW {
    let mut nid: NOTIFYICONDATAW = zeroed();
    nid.cbSize = size_of::<NOTIFYICONDATAW>() as u32;
    nid.hWnd = hwnd;
    nid.uID = 1;
    nid.uFlags = NIF_ICON | NIF_MESSAGE | NIF_TIP;
    nid.uCallbackMessage = WM_TRAY;
    nid.hIcon = icon;
    for (i, c) in tip.encode_utf16().take(127).enumerate() {
        nid.szTip[i] = c;
    }
    nid
}

fn tip_text() -> String {
    if crate::util::awm_off() { "AWM (off)".to_string() } else { "AWM".to_string() }
}

/// Switch AWM off as a whole, or back on. Off: the custom bars go and the Windows taskbars come
/// back, flick, the Start key, clipboard capture and taskbar progress stand down, and parked
/// windows come back. Only the (grey) tray icon stays, to turn it on again. Each module keeps
/// its own setting, so on again brings back exactly what was on.
pub fn set_off(off: bool) {
    if crate::util::awm_off() == off {
        return;
    }
    crate::util::OFF.store(off, Ordering::Relaxed);
    config::ini_set("off", if off { "true" } else { "false" });
    crate::util::log(if off { "AWM switched off" } else { "AWM switched on" });
    if off {
        flick::restore_all_parked();
        crate::progress::stop();
        unsafe { crate::traysvc::stop() };
    } else if config::load().progress {
        crate::progress::start();
    }
    if !off && crate::traysvc::wanted() {
        unsafe { crate::traysvc::start() };
    }
    crate::startup::sync(off);
    taskbar::set_off(off);
    unsafe {
        let hwnd = HWND(TRAY.load(Ordering::Relaxed) as *mut c_void);
        let px = GetSystemMetrics(SM_CXSMICON).max(16);
        let new = logo_icon(px, off);
        let old = ICON.swap(new.0 as isize, Ordering::Relaxed);
        refresh_tray(hwnd);
        let _ = DestroyIcon(HICON(old as *mut c_void));
    }
}

unsafe fn refresh_tray(hwnd: HWND) {
    let icon = HICON(ICON.load(Ordering::Relaxed) as *mut c_void);
    let nid = tray_data(hwnd, icon, &tip_text());
    let _ = Shell_NotifyIconW(NIM_MODIFY, &nid);
}

fn toggle_flick(hwnd: HWND) {
    let on = !flick::ENABLED.fetch_xor(true, Ordering::Relaxed);
    config::ini_set("flick", if on { "true" } else { "false" });
    unsafe { refresh_tray(hwnd) };
}

unsafe fn check(on: bool) -> MENU_ITEM_FLAGS {
    if on {
        MF_STRING | MF_CHECKED
    } else {
        MF_STRING
    }
}

unsafe fn show_menu(hwnd: HWND) {
    let st = taskbar::menu_state();
    let menu = CreatePopupMenu().unwrap();
    let off = crate::util::awm_off();
    let _ = AppendMenuW(menu, MF_STRING, ID_OFF, if off { w!("Turn AWM on") } else { w!("Turn AWM off") });
    let _ = AppendMenuW(menu, MF_SEPARATOR, 0, PCWSTR::null());
    // while AWM is off its modules can't be used (their settings are kept)
    let dim = if off { MF_GRAYED } else { MENU_ITEM_FLAGS(0) };
    let _ = AppendMenuW(menu, MF_STRING, ID_SETTINGS, w!("Settings"));
    let _ = AppendMenuW(menu, MF_SEPARATOR, 0, PCWSTR::null());
    let _ = AppendMenuW(menu, check(flick::ENABLED.load(Ordering::Relaxed)) | dim, ID_FLICK, w!("Flick windows"));
    let _ = AppendMenuW(menu, check(st.enabled) | dim, taskbar::ID_TOGGLE, w!("Custom taskbars"));
    for (mi, cur) in st.bars.iter().enumerate() {
        let sub = CreatePopupMenu().unwrap();
        let off = wide("Off");
        let _ = AppendMenuW(sub, check(cur.is_none()), taskbar::ID_BAR_BASE + mi * 8, PCWSTR(off.as_ptr()));
        for (k, e) in [Edge::Left, Edge::Top, Edge::Right, Edge::Bottom].into_iter().enumerate() {
            let name = wide(e.label());
            let _ = AppendMenuW(sub, check(*cur == Some(e)), taskbar::ID_BAR_BASE + mi * 8 + k + 1, PCWSTR(name.as_ptr()));
        }
        let title = wide(&format!("Taskbar on monitor {}", mi + 1));
        let _ = AppendMenuW(menu, MF_POPUP | MF_STRING | dim, sub.0 as usize, PCWSTR(title.as_ptr()));
    }
    let _ = AppendMenuW(menu, check(st.native_hidden) | dim, taskbar::ID_NATIVE, w!("Hide the Windows taskbars"));
    let _ = AppendMenuW(menu, MF_SEPARATOR, 0, PCWSTR::null());
    let _ = AppendMenuW(menu, check(crate::startup::is_enabled()), ID_STARTUP, w!("Start with Windows"));
    let _ = AppendMenuW(menu, MF_STRING, ID_EXIT, w!("Exit"));

    let mut pt = POINT::default();
    let _ = GetCursorPos(&mut pt);
    let _ = SetForegroundWindow(hwnd);
    let _ = TrackPopupMenu(menu, TPM_RIGHTBUTTON | TPM_BOTTOMALIGN, pt.x, pt.y, Some(0), hwnd, None);
    let _ = PostMessageW(Some(hwnd), WM_NULL, WPARAM(0), LPARAM(0));
    let _ = DestroyMenu(menu);
}

unsafe extern "system" fn tray_proc(hwnd: HWND, msg: u32, wp: WPARAM, lp: LPARAM) -> LRESULT {
    match msg {
        WM_TRAY => {
            match (lp.0 as u32) & 0xFFFF {
                WM_LBUTTONUP => crate::settings::open(),
                WM_RBUTTONUP | WM_CONTEXTMENU => show_menu(hwnd),
                _ => {}
            }
            LRESULT(0)
        }
        WM_SHOW_SETTINGS => {
            crate::settings::open();
            LRESULT(0)
        }
        WM_COMMAND => {
            let id = wp.0 & 0xFFFF;
            match id {
                ID_FLICK => toggle_flick(hwnd),
                ID_SETTINGS => crate::settings::open(),
                ID_EXIT => QUIT.store(true, Ordering::Relaxed),
                ID_OFF => set_off(!crate::util::awm_off()),
                ID_STARTUP => crate::startup::set(!crate::startup::is_enabled()),
                _ => taskbar::command(id),
            }
            LRESULT(0)
        }
        _ => DefWindowProcW(hwnd, msg, wp, lp),
    }
}

/// Create the hidden message window and the red-star tray icon.
pub unsafe fn create(inst: HINSTANCE) -> HWND {
    let cls = WNDCLASSW {
        lpfnWndProc: Some(tray_proc),
        hInstance: inst,
        lpszClassName: w!("AWMTray"),
        ..zeroed()
    };
    RegisterClassW(&cls);
    let hwnd = CreateWindowExW(
        WINDOW_EX_STYLE(0),
        w!("AWMTray"),
        w!("AWM"),
        WINDOW_STYLE(0),
        0,
        0,
        0,
        0,
        Some(HWND_MESSAGE),
        None,
        Some(inst),
        None,
    )
    .unwrap();
    TRAY.store(hwnd.0 as isize, Ordering::Relaxed);
    let px = GetSystemMetrics(SM_CXSMICON).max(16);
    let icon = logo_icon(px, crate::util::awm_off());
    ICON.store(icon.0 as isize, Ordering::Relaxed);
    let nid = tray_data(hwnd, icon, &tip_text());
    let _ = Shell_NotifyIconW(NIM_ADD, &nid);
    hwnd
}

/// Add the star again (to whoever hosts the tray now: AWM itself on Windows 11).
pub fn readd() {
    unsafe {
        let hwnd = HWND(TRAY.load(Ordering::Relaxed) as *mut c_void);
        if hwnd.0.is_null() {
            return;
        }
        let icon = HICON(ICON.load(Ordering::Relaxed) as *mut c_void);
        let nid = tray_data(hwnd, icon, &tip_text());
        let _ = Shell_NotifyIconW(NIM_ADD, &nid);
    }
}

pub unsafe fn destroy(hwnd: HWND) {
    let icon = HICON(ICON.load(Ordering::Relaxed) as *mut c_void);
    let nid = tray_data(hwnd, icon, "");
    let _ = Shell_NotifyIconW(NIM_DELETE, &nid);
    let _ = DestroyIcon(icon);
}
