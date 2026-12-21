//! The notification area, hosted by AWM, for Windows 11. From 22H2 Explorer draws its tray in
//! XAML, so the toolbar controls traymirror reads icons from no longer exist. Instead AWM puts
//! up a hidden window of the class apps send their icons to ("Shell_TrayWnd"), kept in front of
//! Explorer's so `Shell_NotifyIcon` finds it first. It keeps a copy of every icon it receives and
//! passes every message on to Explorer's own tray, so Explorer still knows every icon (its
//! notifications and the Windows taskbar keep working, and nothing is lost when AWM stops).
//! When it starts, apps are asked to add their icons again ("TaskbarCreated").
//! Which icons are hidden behind the arrow follows Windows' own setting for each app
//! (Settings > Personalisation > Taskbar > Other system tray icons).
use std::cell::{Cell, RefCell};
use std::ffi::c_void;
use std::mem::zeroed;

use windows::core::{w, PCWSTR};
use windows::Win32::Foundation::*;
use windows::Win32::System::DataExchange::COPYDATASTRUCT;
use windows::Win32::System::Registry::*;
use windows::Win32::System::Threading::*;
use windows::Win32::UI::WindowsAndMessaging::*;

use crate::traymirror::TrayIcon;
use crate::util::*;

/// SHELLTRAYDATA's signature: a WM_COPYDATA with dwData 1 carrying a Shell_NotifyIcon call.
const MAGIC: u32 = 0x3475_3423;
const TIMER: usize = 1;
const TIMER_REANNOUNCE: usize = 2;
// NOTIFYICONDATA flags and states
const NIF_MESSAGE: u32 = 0x1;
const NIF_ICON: u32 = 0x2;
const NIF_TIP: u32 = 0x4;
const NIF_STATE: u32 = 0x8;
const NIF_GUID: u32 = 0x20;
const NIS_HIDDEN: u32 = 0x1;
const NIN_SELECT: u32 = WM_USER;

struct Icon {
    hwnd: isize,
    uid: u32,
    guid: Option<[u8; 16]>,
    msg: u32,
    icon: isize, // AWM's own copy (the app may destroy its handle at any time)
    tip: String,
    version: u32,
    hidden: bool,
    exe: String,
    path: String,
}

thread_local! {
    static HOST: Cell<isize> = const { Cell::new(0) };
    /// test: log every message the stand-in gets
    pub static DEBUG: Cell<bool> = const { Cell::new(false) };
    static ICONS: RefCell<Vec<Icon>> = const { RefCell::new(Vec::new()) };
    /// Windows' per-app "show in the tray" setting: (exe name, promoted), read now and then
    static PROMOTED: RefCell<(f64, Vec<(String, bool)>)> = const { RefCell::new((-1e9, Vec::new())) };
}

pub fn active() -> bool {
    HOST.with(|h| h.get()) != 0
}

fn build() -> u32 {
    unsafe {
        let mut buf = [0u16; 32];
        let mut len = (buf.len() * 2) as u32;
        let r = RegGetValueW(
            HKEY_LOCAL_MACHINE,
            w!("SOFTWARE\\Microsoft\\Windows NT\\CurrentVersion"),
            w!("CurrentBuildNumber"),
            RRF_RT_REG_SZ,
            None,
            Some(buf.as_mut_ptr() as *mut c_void),
            Some(&mut len),
        );
        if r != ERROR_SUCCESS {
            return 0;
        }
        let n = (len as usize / 2).saturating_sub(1).min(buf.len());
        String::from_utf16_lossy(&buf[..n]).trim().parse().unwrap_or(0)
    }
}

/// Whether AWM should host the tray: Windows 11 without the classic tray toolbars.
pub fn wanted() -> bool {
    build() >= 22000 && !crate::traymirror::classic_available()
}

/// Explorer's own taskbar window (never AWM's stand-in).
pub unsafe fn explorer_tray() -> Option<HWND> {
    let me = GetCurrentProcessId();
    let mut h: Option<HWND> = None;
    loop {
        let next = FindWindowExW(None, h, w!("Shell_TrayWnd"), PCWSTR::null()).ok().filter(|x| !x.0.is_null())?;
        let mut pid = 0u32;
        GetWindowThreadProcessId(next, Some(&mut pid));
        if pid != me {
            return Some(next);
        }
        h = Some(next);
    }
}

pub unsafe fn start() {
    if active() {
        return;
    }
    let Ok(m) = windows::Win32::System::LibraryLoader::GetModuleHandleW(None) else { return };
    let inst = HINSTANCE(m.0);
    let cls = WNDCLASSW { lpfnWndProc: Some(proc_), hInstance: inst, lpszClassName: w!("Shell_TrayWnd"), ..zeroed() };
    RegisterClassW(&cls);
    let Ok(h) = CreateWindowExW(WS_EX_TOOLWINDOW | WS_EX_TOPMOST | WS_EX_TRANSPARENT, w!("Shell_TrayWnd"), w!(""), WS_POPUP, 0, 0, 0, 0, None, None, Some(inst), None) else {
        log("traysvc: could not create the tray window");
        return;
    };
    HOST.with(|x| x.set(h.0 as isize));
    keep_in_front(h);
    SetTimer(Some(h), TIMER, 1000, None);
    log("traysvc: hosting the notification area");
    // every app: add your icons again (they now come here first)
    let created = RegisterWindowMessageW(w!("TaskbarCreated"));
    let _ = EnumWindows(Some(announce), LPARAM(created as isize));
    crate::tray::readd(); // AWM's own star
}

unsafe extern "system" fn announce(h: HWND, lp: LPARAM) -> windows::core::BOOL {
    let mut pid = 0u32;
    GetWindowThreadProcessId(h, Some(&mut pid));
    // not AWM's own windows: to them TaskbarCreated means Explorer restarted
    if pid != GetCurrentProcessId() {
        let _ = PostMessageW(Some(h), lp.0 as u32, WPARAM(0), LPARAM(0));
    }
    TRUE
}

/// Stop hosting: apps go back to talking to Explorer, which already has every icon.
pub unsafe fn stop() {
    let h = HOST.with(|x| x.replace(0));
    if h != 0 {
        let _ = DestroyWindow(HWND(h as *mut c_void));
        log("traysvc: stopped");
    }
    ICONS.with(|i| {
        for ic in i.borrow_mut().drain(..) {
            if ic.icon != 0 {
                let _ = DestroyIcon(HICON(ic.icon as *mut c_void));
            }
        }
    });
}

/// First in line for FindWindow("Shell_TrayWnd"), and the same rect and task band as
/// Explorer's (some apps read those off the window they find).
unsafe fn keep_in_front(h: HWND) {
    let mut r = RECT::default();
    let exp = explorer_tray();
    if let Some(e) = exp {
        let _ = GetWindowRect(e, &mut r);
        let band = GetPropW(e, w!("TaskbandHWND"));
        if !band.0.is_null() {
            let _ = SetPropW(h, w!("TaskbandHWND"), Some(band));
        }
    }
    let _ = SetWindowPos(h, Some(HWND_TOPMOST), r.left, r.top, r.right - r.left, r.bottom - r.top, SWP_NOACTIVATE);
}

fn u32_at(b: &[u8], off: usize) -> u32 {
    b.get(off..off + 4).map(|x| u32::from_le_bytes(x.try_into().unwrap())).unwrap_or(0)
}

fn wstr_at(b: &[u8], off: usize, chars: usize) -> String {
    let Some(s) = b.get(off..(off + chars * 2).min(b.len())) else { return String::new() };
    let v: Vec<u16> = s.chunks_exact(2).map(|c| u16::from_le_bytes([c[0], c[1]])).take_while(|&c| c != 0).collect();
    String::from_utf16_lossy(&v)
}

unsafe fn exe_of(hwnd: HWND) -> (String, String) {
    let mut pid = 0u32;
    GetWindowThreadProcessId(hwnd, Some(&mut pid));
    let Ok(h) = OpenProcess(PROCESS_QUERY_LIMITED_INFORMATION, false, pid) else { return (String::new(), String::new()) };
    let mut buf = [0u16; 520];
    let mut len = buf.len() as u32;
    let ok = QueryFullProcessImageNameW(h, PROCESS_NAME_WIN32, windows::core::PWSTR(buf.as_mut_ptr()), &mut len).is_ok();
    let _ = CloseHandle(h);
    if !ok {
        return (String::new(), String::new());
    }
    let full = String::from_utf16_lossy(&buf[..len as usize]);
    (full.rsplit('\\').next().unwrap_or("").to_ascii_lowercase(), full)
}

/// One Shell_NotifyIcon call. `n` is its NOTIFYICONDATA, in the 32-bit-handle form the shell
/// sends between processes: hWnd 4, uID 8, uFlags 12, uCallbackMessage 16, hIcon 20, szTip 24,
/// dwState 280, dwStateMask 284, uVersion 800, guidItem 936.
unsafe fn on_notify(op: u32, n: &[u8]) -> bool {
    let hwnd = u32_at(n, 4) as isize;
    let uid = u32_at(n, 8);
    let flags = u32_at(n, 12);
    let guid = n.get(936..952).filter(|_| flags & NIF_GUID != 0).map(|g| <[u8; 16]>::try_from(g).unwrap()).filter(|g| g.iter().any(|&x| x != 0));
    ICONS.with(|icons| {
        let mut icons = icons.borrow_mut();
        let pos = icons.iter().position(|i| match (guid, i.guid) {
            (Some(g), Some(h)) => g == h,
            _ => i.hwnd == hwnd && i.uid == uid,
        });
        let apply = |ic: &mut Icon| {
            if flags & NIF_MESSAGE != 0 {
                ic.msg = u32_at(n, 16);
            }
            if flags & NIF_ICON != 0 {
                if ic.icon != 0 {
                    let _ = DestroyIcon(HICON(ic.icon as *mut c_void));
                }
                let src = u32_at(n, 20) as isize;
                ic.icon = if src != 0 { CopyIcon(HICON(src as *mut c_void)).map(|h| h.0 as isize).unwrap_or(0) } else { 0 };
            }
            if flags & NIF_TIP != 0 {
                ic.tip = wstr_at(n, 24, 128);
            }
            if flags & NIF_STATE != 0 && u32_at(n, 284) & NIS_HIDDEN != 0 {
                ic.hidden = u32_at(n, 280) & NIS_HIDDEN != 0;
            }
        };
        match op {
            0 | 1 => {
                // NIM_ADD / NIM_MODIFY (an add for one already known updates it)
                match pos {
                    Some(p) => apply(&mut icons[p]),
                    None if op == 0 => {
                        let (exe, path) = exe_of(HWND(hwnd as *mut c_void));
                        let mut ic = Icon { hwnd, uid, guid, msg: 0, icon: 0, tip: String::new(), version: 0, hidden: false, exe, path };
                        apply(&mut ic);
                        icons.push(ic);
                    }
                    None => return false,
                }
                true
            }
            2 => {
                // NIM_DELETE
                if let Some(p) = pos {
                    let ic = icons.remove(p);
                    if ic.icon != 0 {
                        let _ = DestroyIcon(HICON(ic.icon as *mut c_void));
                    }
                }
                pos.is_some()
            }
            4 => {
                // NIM_SETVERSION
                if let Some(p) = pos {
                    icons[p].version = u32_at(n, 800);
                }
                pos.is_some()
            }
            _ => pos.is_some(),
        }
    })
}

unsafe extern "system" fn proc_(hwnd: HWND, msg: u32, wp: WPARAM, lp: LPARAM) -> LRESULT {
    if DEBUG.with(|d| d.get()) && !matches!(msg, WM_TIMER | WM_COPYDATA) {
        log(&format!("traysvc: msg {msg:#x} wp {:#x} lp {:#x}", wp.0, lp.0));
    }
    let exp = explorer_tray();
    let forward = |m: u32, w: WPARAM, l: LPARAM| -> LRESULT {
        let mut res = 0usize;
        if let Some(e) = exp {
            let _ = SendMessageTimeoutW(e, m, w, l, SMTO_ABORTIFHUNG, 1500, Some(&mut res));
        }
        LRESULT(res as isize)
    };
    match msg {
        WM_COPYDATA => {
            let cds = &*(lp.0 as *const COPYDATASTRUCT);
            if std::env::var_os("AWM_TRAY_DEBUG").is_some() || DEBUG.with(|d| d.get()) {
                let b = if cds.lpData.is_null() { &[][..] } else { std::slice::from_raw_parts(cds.lpData as *const u8, cds.cbData as usize) };
                log(&format!("traysvc: copydata kind {} size {} magic {:#x} op {} hwnd {:#x} flags {:#x}", cds.dwData, cds.cbData, u32_at(b, 0), u32_at(b, 4), u32_at(b, 12), u32_at(b, 20)));
            }
            let mine = if cds.dwData == 1 && !cds.lpData.is_null() && cds.cbData >= 8 + 24 {
                let b = std::slice::from_raw_parts(cds.lpData as *const u8, cds.cbData as usize);
                (u32_at(b, 0) == MAGIC).then(|| on_notify(u32_at(b, 4), &b[8..]))
            } else {
                None
            };
            // Explorer gets every call too (appbars, icon rects, balloons...)
            let res = forward(msg, wp, lp);
            if mine.is_some() {
                crate::taskbar::kick();
            }
            match mine {
                Some(true) => LRESULT(1),
                _ => res,
            }
        }
        WM_TIMER if wp.0 == TIMER => {
            keep_in_front(hwnd);
            // icons of apps that went away without removing them
            ICONS.with(|i| {
                i.borrow_mut().retain(|ic| {
                    let alive = IsWindow(Some(HWND(ic.hwnd as *mut c_void))).as_bool();
                    if !alive && ic.icon != 0 {
                        let _ = DestroyIcon(HICON(ic.icon as *mut c_void));
                    }
                    alive
                })
            });
            LRESULT(0)
        }
        m if m == RegisterWindowMessageW(w!("TaskbarCreated")) => {
            // Explorer (re)started: back in front of its new tray, then ask the apps again
            // (some will have added their icons to Explorer's first)
            keep_in_front(hwnd);
            SetTimer(Some(hwnd), TIMER_REANNOUNCE, 600, None);
            LRESULT(0)
        }
        WM_TIMER if wp.0 == TIMER_REANNOUNCE => {
            let _ = KillTimer(Some(hwnd), TIMER_REANNOUNCE);
            let created = RegisterWindowMessageW(w!("TaskbarCreated"));
            let _ = EnumWindows(Some(announce), LPARAM(created as isize));
            LRESULT(0)
        }
        // anything else apps send the taskbar goes on to Explorer's
        m if m >= WM_USER || m == WM_COMMAND => forward(msg, wp, lp),
        _ => DefWindowProcW(hwnd, msg, wp, lp),
    }
}

/// Windows' "show this icon on the taskbar" setting per app (Windows 11 keeps it in
/// HKCU\Control Panel\NotifyIconSettings). Read at most every few seconds.
fn promoted(exe: &str) -> bool {
    let now = now_ms();
    PROMOTED.with(|p| {
        let mut p = p.borrow_mut();
        if now - p.0 > 4000.0 {
            p.0 = now;
            p.1 = unsafe { read_promoted() };
        }
        // an app Windows has no setting for yet shows (as a newly added icon does)
        p.1.iter().find(|(e, _)| e == exe).map(|x| x.1).unwrap_or(true)
    })
}

unsafe fn read_promoted() -> Vec<(String, bool)> {
    let mut out = Vec::new();
    let mut key = HKEY::default();
    if RegOpenKeyExW(HKEY_CURRENT_USER, w!("Control Panel\\NotifyIconSettings"), Some(0), KEY_READ, &mut key) != ERROR_SUCCESS {
        return out;
    }
    for i in 0..256u32 {
        let mut name = [0u16; 64];
        let mut nl = name.len() as u32;
        if RegEnumKeyExW(key, i, Some(windows::core::PWSTR(name.as_mut_ptr())), &mut nl, None, None, None, None) != ERROR_SUCCESS {
            break;
        }
        let sub = String::from_utf16_lossy(&name[..nl as usize]);
        let subw: Vec<u16> = sub.encode_utf16().chain(Some(0)).collect();
        let mut path = [0u16; 520];
        let mut pl = (path.len() * 2) as u32;
        if RegGetValueW(key, PCWSTR(subw.as_ptr()), w!("ExecutablePath"), RRF_RT_REG_SZ, None, Some(path.as_mut_ptr() as *mut c_void), Some(&mut pl)) != ERROR_SUCCESS {
            continue;
        }
        let p = String::from_utf16_lossy(&path[..(pl as usize / 2).saturating_sub(1).min(path.len())]);
        let exe = p.rsplit('\\').next().unwrap_or("").to_ascii_lowercase();
        let mut v = 0u32;
        let mut vl = 4u32;
        let shown = RegGetValueW(key, PCWSTR(subw.as_ptr()), w!("IsPromoted"), RRF_RT_REG_DWORD, None, Some(&mut v as *mut u32 as *mut c_void), Some(&mut vl)) == ERROR_SUCCESS && v != 0;
        out.push((exe, shown));
    }
    let _ = RegCloseKey(key);
    out
}

/// The hosted icons, as traymirror reports them.
pub fn scan() -> Vec<TrayIcon> {
    ICONS.with(|i| {
        i.borrow()
            .iter()
            .filter(|ic| !ic.hidden && unsafe { IsWindow(Some(HWND(ic.hwnd as *mut c_void))).as_bool() })
            .map(|ic| TrayIcon {
                owner: ic.hwnd,
                uid: ic.uid,
                icon: ic.icon,
                tip: ic.tip.clone(),
                exe: ic.exe.clone(),
                path: ic.path.clone(),
                overflow: !promoted(&ic.exe),
                system: false,
            })
            .collect()
    })
}

/// Click a hosted icon: tell its app the way the taskbar does (the mouse messages it asked for,
/// at the pointer, which is where its menu then opens).
pub fn click(owner: isize, uid: u32, right: bool) -> bool {
    let Some((hwnd, msg, version)) = ICONS.with(|i| i.borrow().iter().find(|ic| ic.hwnd == owner && ic.uid == uid).map(|ic| (ic.hwnd, ic.msg, ic.version))) else {
        return false;
    };
    if msg == 0 {
        return false;
    }
    unsafe {
        let h = HWND(hwnd as *mut c_void);
        let mut pid = 0u32;
        GetWindowThreadProcessId(h, Some(&mut pid));
        // its menu or window may come to the front
        let _ = AllowSetForegroundWindow(pid);
        let mut pt = POINT::default();
        let _ = GetCursorPos(&mut pt);
        let events: &[u32] = match (right, version >= 4) {
            (false, true) => &[WM_MOUSEMOVE, WM_LBUTTONDOWN, WM_LBUTTONUP, NIN_SELECT],
            (true, true) => &[WM_MOUSEMOVE, WM_RBUTTONDOWN, WM_RBUTTONUP, WM_CONTEXTMENU],
            (false, false) => &[WM_MOUSEMOVE, WM_LBUTTONDOWN, WM_LBUTTONUP],
            (true, false) => &[WM_MOUSEMOVE, WM_RBUTTONDOWN, WM_RBUTTONUP],
        };
        for &ev in events {
            let (w, l) = if version >= 4 {
                (((pt.y as u16 as usize) << 16) | pt.x as u16 as usize, ((uid as usize & 0xFFFF) << 16) | ev as usize)
            } else {
                (uid as usize, ev as usize)
            };
            let _ = PostMessageW(Some(h), msg, WPARAM(w), LPARAM(l as isize));
        }
    }
    true
}

/// The second half of a double-click on a hosted icon (the first went out as a click): what a
/// real double-click on the taskbar sends the app.
pub fn double_click(owner: isize, uid: u32) -> bool {
    let Some((hwnd, msg, version)) = ICONS.with(|i| i.borrow().iter().find(|ic| ic.hwnd == owner && ic.uid == uid).map(|ic| (ic.hwnd, ic.msg, ic.version))) else {
        return false;
    };
    if msg == 0 {
        return false;
    }
    unsafe {
        let h = HWND(hwnd as *mut c_void);
        crate::traymirror::allow_front(hwnd);
        let mut pt = POINT::default();
        let _ = GetCursorPos(&mut pt);
        let events: &[u32] = if version >= 4 { &[WM_LBUTTONDBLCLK, WM_LBUTTONUP, NIN_SELECT] } else { &[WM_LBUTTONDBLCLK, WM_LBUTTONUP] };
        for &ev in events {
            let (w, l) = if version >= 4 {
                (((pt.y as u16 as usize) << 16) | pt.x as u16 as usize, ((uid as usize & 0xFFFF) << 16) | ev as usize)
            } else {
                (uid as usize, ev as usize)
            };
            let _ = PostMessageW(Some(h), msg, WPARAM(w), LPARAM(l as isize));
        }
    }
    true
}

/// For the log: what is hosted right now.
pub fn describe() -> String {
    ICONS.with(|i| {
        let i = i.borrow();
        let names: Vec<String> = i.iter().map(|ic| format!("{}{}", ic.exe, if ic.hidden { " (hidden)" } else { "" })).collect();
        format!("{} icons: {}", i.len(), names.join(", "))
    })
}
