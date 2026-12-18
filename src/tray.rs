//! The tray icon (a red star) and its menu.
use std::ffi::c_void;
use std::mem::{size_of, zeroed};
use std::sync::atomic::{AtomicBool, AtomicIsize, Ordering};

use windows::core::{w, PCWSTR};
use windows::Win32::Foundation::*;
use windows::Win32::Graphics::Gdi::*;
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
/// posted by a second launch of awm.exe: show the settings
pub const WM_SHOW_SETTINGS: u32 = WM_APP + 2;

fn wide(s: &str) -> Vec<u16> {
    s.encode_utf16().chain(std::iter::once(0)).collect()
}

fn point_in_poly(poly: &[(f64, f64)], x: f64, y: f64) -> bool {
    let mut inside = false;
    let mut j = poly.len() - 1;
    for i in 0..poly.len() {
        let (xi, yi) = poly[i];
        let (xj, yj) = poly[j];
        if (yi > y) != (yj > y) && x < (xj - xi) * (y - yi) / (yj - yi) + xi {
            inside = !inside;
        }
        j = i;
    }
    inside
}

/// Antialiased 5-point star as straight-alpha BGRA, size x size, top-down.
pub fn star_pixels(size: i32, rgb: (u8, u8, u8)) -> Vec<u8> {
    let s = size as f64;
    let (cx, cy) = (s / 2.0, s / 2.0 + s * 0.03);
    let (outer, inner) = (s * 0.48, s * 0.48 * 0.382);
    let poly: Vec<(f64, f64)> = (0..10)
        .map(|k| {
            let a = -std::f64::consts::FRAC_PI_2 + k as f64 * std::f64::consts::PI / 5.0;
            let r = if k % 2 == 0 { outer } else { inner };
            (cx + r * a.cos(), cy + r * a.sin())
        })
        .collect();
    let mut px = vec![0u8; (size * size * 4) as usize];
    const SS: i32 = 4;
    for y in 0..size {
        for x in 0..size {
            let mut hit = 0;
            for sy in 0..SS {
                for sx in 0..SS {
                    let fx = x as f64 + (sx as f64 + 0.5) / SS as f64;
                    let fy = y as f64 + (sy as f64 + 0.5) / SS as f64;
                    if point_in_poly(&poly, fx, fy) {
                        hit += 1;
                    }
                }
            }
            let a = (hit * 255 / (SS * SS)) as u8;
            let i = ((y * size + x) * 4) as usize;
            px[i] = rgb.2;
            px[i + 1] = rgb.1;
            px[i + 2] = rgb.0;
            px[i + 3] = a;
        }
    }
    px
}

/// The red star as an icon of `size` px.
pub fn star_icon(size: i32) -> HICON {
    unsafe { make_star_icon(size, (0xE5, 0x1C, 0x23)) }
}

unsafe fn make_star_icon(size: i32, rgb: (u8, u8, u8)) -> HICON {
    let px = star_pixels(size, rgb);
    let mut bmi: BITMAPINFO = zeroed();
    bmi.bmiHeader.biSize = size_of::<BITMAPINFOHEADER>() as u32;
    bmi.bmiHeader.biWidth = size;
    bmi.bmiHeader.biHeight = -size;
    bmi.bmiHeader.biPlanes = 1;
    bmi.bmiHeader.biBitCount = 32;
    bmi.bmiHeader.biCompression = BI_RGB.0;
    let mut bits: *mut c_void = std::ptr::null_mut();
    let color = CreateDIBSection(None, &bmi, DIB_RGB_COLORS, &mut bits, None, 0).unwrap();
    std::ptr::copy_nonoverlapping(px.as_ptr(), bits as *mut u8, px.len());
    let mask = CreateBitmap(size, size, 1, 1, None);
    let ii = ICONINFO { fIcon: TRUE, xHotspot: 0, yHotspot: 0, hbmMask: mask, hbmColor: color };
    let icon = CreateIconIndirect(&ii).unwrap();
    let _ = DeleteObject(color.into());
    let _ = DeleteObject(mask.into());
    icon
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
    "AWM".to_string()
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
    let _ = AppendMenuW(menu, MF_STRING, ID_SETTINGS, w!("Settings"));
    let _ = AppendMenuW(menu, MF_SEPARATOR, 0, PCWSTR::null());
    let _ = AppendMenuW(menu, check(flick::ENABLED.load(Ordering::Relaxed)), ID_FLICK, w!("Flick windows"));
    let _ = AppendMenuW(menu, check(st.enabled), taskbar::ID_TOGGLE, w!("Custom taskbars"));
    for (mi, cur) in st.bars.iter().enumerate() {
        let sub = CreatePopupMenu().unwrap();
        let off = wide("Off");
        let _ = AppendMenuW(sub, check(cur.is_none()), taskbar::ID_BAR_BASE + mi * 8, PCWSTR(off.as_ptr()));
        for (k, e) in [Edge::Left, Edge::Top, Edge::Right, Edge::Bottom].into_iter().enumerate() {
            let name = wide(e.label());
            let _ = AppendMenuW(sub, check(*cur == Some(e)), taskbar::ID_BAR_BASE + mi * 8 + k + 1, PCWSTR(name.as_ptr()));
        }
        let title = wide(&format!("Taskbar on monitor {}", mi + 1));
        let _ = AppendMenuW(menu, MF_POPUP | MF_STRING, sub.0 as usize, PCWSTR(title.as_ptr()));
    }
    let _ = AppendMenuW(menu, check(st.native_hidden), taskbar::ID_NATIVE, w!("Hide the Windows taskbars"));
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
    let px = GetSystemMetrics(SM_CXSMICON).max(16);
    let icon = make_star_icon(px, (0xE5, 0x1C, 0x23));
    ICON.store(icon.0 as isize, Ordering::Relaxed);
    let nid = tray_data(hwnd, icon, &tip_text());
    let _ = Shell_NotifyIconW(NIM_ADD, &nid);
    hwnd
}

pub unsafe fn destroy(hwnd: HWND) {
    let icon = HICON(ICON.load(Ordering::Relaxed) as *mut c_void);
    let nid = tray_data(hwnd, icon, "");
    let _ = Shell_NotifyIconW(NIM_DELETE, &nid);
    let _ = DestroyIcon(icon);
}
