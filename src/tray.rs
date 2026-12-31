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
use crate::taskbar;

pub static QUIT: AtomicBool = AtomicBool::new(false);

/// End AWM (as Exit does).
pub fn quit() {
    QUIT.store(true, Ordering::Relaxed);
}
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
/// posted by relaunch.ps1: end, a new build takes over
pub const WM_QUIT_AWM: u32 = WM_APP + 3;


/// AWM's logo (res/awm.svg, compiled into the exe as icon 1; the grey "AWM is off" copy is
/// icon 2) at `size` px, picked by Windows from the sizes the icon file holds.
pub fn logo_icon(size: i32, off: bool) -> HICON {
    load_resource_icon(if off { 2 } else { 1 }, size)
}

/// The tray's own logo (res/awm-tray.svg, "AWMa": icon 3; grey "AWM is off" copy: icon 4). Only the
/// tray uses it; everything else (Settings, the exe) shows the plain AWM logo above.
fn tray_icon(size: i32, off: bool) -> HICON {
    load_resource_icon(if off { 4 } else { 3 }, size)
}

fn load_resource_icon(id: usize, size: i32) -> HICON {
    unsafe {
        let inst = windows::Win32::System::LibraryLoader::GetModuleHandleW(None).ok().map(|m| HINSTANCE(m.0));
        match LoadImageW(inst, PCWSTR(id as *const u16), IMAGE_ICON, size, size, LR_DEFAULTCOLOR) {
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
        let new = tray_icon(px, off);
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

/// The tray icon's menu: AWM's own (like the taskbar's menus), with the same switches as the
/// Settings window, which it changes the same way (so both always agree).
unsafe fn show_menu(_hwnd: HWND) {
    use crate::quick::MenuItem;
    let st = taskbar::menu_state();
    let off = crate::util::awm_off();
    let mut items = vec![
        MenuItem::new(ID_OFF, if off { "Turn AWM on" } else { "Turn AWM off" }),
        MenuItem::sep(),
        MenuItem::new(ID_SETTINGS, "Settings"),
    ];
    // while AWM is off its modules can't be used (their settings are kept)
    if !off {
        items.push(MenuItem::sep());
        items.push(MenuItem::new(ID_FLICK, "Flick windows").checked(flick::ENABLED.load(Ordering::Relaxed)));
        items.push(MenuItem::new(taskbar::ID_TOGGLE, "Taskbar").checked(st.enabled));
        items.push(MenuItem::new(taskbar::ID_NATIVE, "Hide the Windows taskbars").checked(st.native_hidden));
    }
    items.push(MenuItem::sep());
    items.push(MenuItem::new(ID_STARTUP, "Start with Windows").checked(crate::startup::wanted()));
    items.push(MenuItem::new(ID_EXIT, "Exit AWM").danger());
    let mut pt = POINT::default();
    let _ = GetCursorPos(&mut pt);
    let mons = crate::util::monitors();
    let mi = crate::util::best_monitor(&mons, crate::util::R { l: pt.x, t: pt.y, r: pt.x + 1, b: pt.y + 1 });
    let scale = mons.get(mi).map(|m| m.dpi.max(96) as f64 / 96.0).unwrap_or(1.0);
    crate::quick::open_menu(items, (pt.x, pt.y), scale, Box::new(|id| command(id)));
}

/// A tray menu choice.
fn command(id: usize) {
    match id {
        ID_FLICK => {
            let on = !flick::ENABLED.fetch_xor(true, Ordering::Relaxed);
            config::ini_set("flick", if on { "true" } else { "false" });
        }
        ID_SETTINGS => crate::settings::open(),
        ID_EXIT => QUIT.store(true, Ordering::Relaxed),
        ID_OFF => set_off(!crate::util::awm_off()),
        ID_STARTUP => {
            let on = !crate::startup::wanted();
            crate::startup::set_wanted(on);
            config::ini_set("autostart", if on { "true" } else { "false" });
        }
        _ => taskbar::command(id),
    }
    crate::settings::refresh();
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
        WM_QUIT_AWM => {
            quit();
            LRESULT(0)
        }
        WM_COMMAND => {
            command(wp.0 & 0xFFFF);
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
    let icon = tray_icon(px, crate::util::awm_off());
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
