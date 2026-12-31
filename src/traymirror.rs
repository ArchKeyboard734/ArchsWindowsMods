//! Mirrors the real notification-area icons. Explorer keeps them in toolbar controls; we read
//! those (button list, icon handle, tooltip) out of Explorer's memory and, to click an icon,
//! post the mouse click to the real toolbar so Explorer forwards it exactly like normal.
//! This works with the native taskbar hidden.
use std::cell::RefCell;
use std::ffi::c_void;
use std::rc::Rc;

use windows::core::{w, BOOL};
use windows::Win32::Foundation::*;
use windows::Win32::System::Diagnostics::Debug::ReadProcessMemory;
use windows::Win32::System::Memory::*;
use windows::Win32::System::Threading::*;
use windows::Win32::UI::WindowsAndMessaging::*;

use crate::util::class_name;

const TB_BUTTONCOUNT: u32 = 0x0418;
const TB_GETBUTTON: u32 = 0x0417;
const TB_GETITEMRECT: u32 = 0x041D;

#[derive(Clone, PartialEq)]
pub struct TrayIcon {
    pub owner: isize,
    pub uid: u32,
    pub icon: isize,
    pub tip: String,
    pub exe: String,
    pub path: String,
    pub overflow: bool,
    pub system: bool, // owned by Explorer itself (volume, network, ...)
}

/// A little memory in Explorer, where its toolbars put their answers, and the right to read them.
struct Remote {
    pid: u32,
    proc: HANDLE,
    mem: *mut c_void,
}

thread_local! {
    static REMOTE: RefCell<Option<Rc<Remote>>> = const { RefCell::new(None) };
}

impl Remote {
    /// The one for the process that owns `hwnd`. It is kept as long as that Explorer runs: the
    /// icons are read more than once a second, and that is no reason to keep opening Explorer.
    unsafe fn of(hwnd: HWND) -> Option<Rc<Remote>> {
        let mut pid = 0u32;
        GetWindowThreadProcessId(hwnd, Some(&mut pid));
        REMOTE.with(|r| {
            let mut r = r.borrow_mut();
            // (a restarted Explorer can get the same id; the old one's memory can't be read then)
            if !r.as_ref().is_some_and(|x| x.pid == pid && x.read(x.mem, &mut [0u8; 1])) {
                *r = Remote::open(pid).map(Rc::new);
            }
            r.clone()
        })
    }

    unsafe fn open(pid: u32) -> Option<Remote> {
        // only what this needs: AWM never writes in Explorer's memory
        let proc = OpenProcess(PROCESS_VM_OPERATION | PROCESS_VM_READ, false, pid).ok()?;
        let mem = VirtualAllocEx(proc, None, 4096, MEM_COMMIT, PAGE_READWRITE);
        if mem.is_null() {
            let _ = CloseHandle(proc);
            return None;
        }
        Some(Remote { pid, proc, mem })
    }

    unsafe fn read(&self, addr: *const c_void, buf: &mut [u8]) -> bool {
        ReadProcessMemory(self.proc, addr, buf.as_mut_ptr() as *mut c_void, buf.len(), None).is_ok()
    }

    /// Send `msg` to the toolbar with lParam = our scratch buffer in Explorer, then read it back.
    unsafe fn query(&self, tb: HWND, msg: u32, wp: usize, out: &mut [u8]) -> bool {
        let mut res = 0usize;
        let ok = SendMessageTimeoutW(tb, msg, WPARAM(wp), LPARAM(self.mem as isize), SMTO_ABORTIFHUNG, 120, Some(&mut res));
        ok.0 != 0 && res != 0 && self.read(self.mem, out)
    }
}

impl Drop for Remote {
    fn drop(&mut self) {
        unsafe {
            let _ = VirtualFreeEx(self.proc, self.mem, 0, MEM_RELEASE);
            let _ = CloseHandle(self.proc);
        }
    }
}

struct Toolbar {
    hwnd: HWND,
    overflow: bool,
}

unsafe extern "system" fn child_cb(h: HWND, lp: LPARAM) -> BOOL {
    let v = &mut *(lp.0 as *mut Vec<HWND>);
    if class_name(h) == "ToolbarWindow32" {
        v.push(h);
    }
    TRUE
}

unsafe fn toolbars() -> Vec<Toolbar> {
    let mut out = Vec::new();
    let tray = crate::traysvc::explorer_tray().unwrap_or_default();
    if !tray.0.is_null() {
        let mut v: Vec<HWND> = Vec::new();
        let _ = EnumChildWindows(Some(tray), Some(child_cb), LPARAM(&mut v as *mut _ as isize));
        for h in v {
            let parent = GetParent(h).map(|p| class_name(p)).unwrap_or_default();
            if parent == "SysPager" {
                out.push(Toolbar { hwnd: h, overflow: false });
            }
        }
    }
    let ov = FindWindowW(w!("NotifyIconOverflowWindow"), None).unwrap_or_default();
    if !ov.0.is_null() {
        let mut v: Vec<HWND> = Vec::new();
        let _ = EnumChildWindows(Some(ov), Some(child_cb), LPARAM(&mut v as *mut _ as isize));
        for h in v {
            out.push(Toolbar { hwnd: h, overflow: true });
        }
    }
    out
}

pub(crate) unsafe fn exe_name(hwnd: HWND) -> (u32, String, String) {
    let mut pid = 0u32;
    GetWindowThreadProcessId(hwnd, Some(&mut pid));
    let Ok(h) = OpenProcess(PROCESS_QUERY_LIMITED_INFORMATION, false, pid) else { return (pid, String::new(), String::new()) };
    let mut buf = [0u16; 520];
    let mut len = buf.len() as u32;
    let ok = QueryFullProcessImageNameW(h, PROCESS_NAME_WIN32, windows::core::PWSTR(buf.as_mut_ptr()), &mut len).is_ok();
    let _ = CloseHandle(h);
    if !ok {
        return (pid, String::new(), String::new());
    }
    let full = String::from_utf16_lossy(&buf[..len as usize]);
    let name = full.rsplit('\\').next().unwrap_or("").to_ascii_lowercase();
    (pid, name, full)
}

static COPIES: std::sync::Mutex<Option<std::collections::HashMap<isize, isize>>> = std::sync::Mutex::new(None);

/// Explorer's icon handles can be replaced or destroyed at any moment, so draw from our own
/// copies (made once per source handle, dropped when Explorer stops using the handle).
unsafe fn own_copy(src: isize, seen: &mut Vec<isize>) -> isize {
    seen.push(src);
    let mut g = COPIES.lock().unwrap();
    let map = g.get_or_insert_with(Default::default);
    if let Some(c) = map.get(&src) {
        return *c;
    }
    match CopyIcon(HICON(src as *mut c_void)) {
        Ok(h) => {
            map.insert(src, h.0 as isize);
            h.0 as isize
        }
        Err(_) => 0,
    }
}

unsafe fn drop_unseen(seen: &[isize]) {
    let mut g = COPIES.lock().unwrap();
    if let Some(map) = g.as_mut() {
        let dead: Vec<isize> = map.keys().copied().filter(|k| !seen.contains(k)).collect();
        for k in dead {
            if let Some(c) = map.remove(&k) {
                let _ = DestroyIcon(HICON(c as *mut c_void));
            }
        }
    }
}

/// Whether Explorer keeps its tray icons in the classic toolbars (Windows 10, early Windows 11).
pub fn classic_available() -> bool {
    unsafe { toolbars().iter().any(|t| !t.overflow) }
}

/// Every tray icon Explorer currently knows (promoted ones, then the hidden/overflow ones).
pub fn scan() -> Vec<TrayIcon> {
    if crate::traysvc::active() {
        return crate::traysvc::scan();
    }
    let mut icons = Vec::new();
    let mut seen: Vec<isize> = Vec::new();
    unsafe {
        for tb in toolbars() {
            let Some(rem) = Remote::of(tb.hwnd) else { continue };
            let mut explorer_pid = 0u32;
            GetWindowThreadProcessId(tb.hwnd, Some(&mut explorer_pid));
            let mut res = 0usize;
            let ok = SendMessageTimeoutW(tb.hwnd, TB_BUTTONCOUNT, WPARAM(0), LPARAM(0), SMTO_ABORTIFHUNG, 120, Some(&mut res));
            if ok.0 == 0 {
                continue;
            }
            for i in 0..res.min(80) {
                let mut btn = [0u8; 32];
                if !rem.query(tb.hwnd, TB_GETBUTTON, i, &mut btn) {
                    continue;
                }
                let state = btn[8];
                if state & 0x08 != 0 {
                    continue; // TBSTATE_HIDDEN
                }
                let data = usize::from_le_bytes(btn[16..24].try_into().unwrap());
                let istr = isize::from_le_bytes(btn[24..32].try_into().unwrap());
                if data == 0 {
                    continue;
                }
                let mut td = [0u8; 32];
                if !rem.read(data as *const c_void, &mut td) {
                    continue;
                }
                let owner = usize::from_le_bytes(td[0..8].try_into().unwrap()) as isize;
                let uid = u32::from_le_bytes(td[8..12].try_into().unwrap());
                let src_icon = usize::from_le_bytes(td[24..32].try_into().unwrap()) as isize;
                // 0 = Explorer's handle can't be used from here; the bar draws a lettered placeholder
                let icon = own_copy(src_icon, &mut seen);
                let mut tip = String::new();
                if istr > 0x10000 {
                    let mut sb = [0u8; 256];
                    if rem.read(istr as *const c_void, &mut sb) {
                        let wv: Vec<u16> = sb.chunks_exact(2).map(|c| u16::from_le_bytes([c[0], c[1]])).take_while(|&c| c != 0).collect();
                        tip = String::from_utf16_lossy(&wv);
                    }
                }
                let ow = HWND(owner as *mut c_void);
                if !IsWindow(Some(ow)).as_bool() {
                    continue; // ghost entry of a process that died without removing its icon
                }
                let (pid, exe, path) = exe_name(ow);
                icons.push(TrayIcon { owner, uid, icon, tip, exe, path, overflow: tb.overflow, system: pid == explorer_pid });
            }
        }
        drop_unseen(&seen);
    }
    icons
}

/// The last left click sent to an icon: (owner, uid, when, pointer x, y), to tell a double-click.
static LAST_LEFT: std::sync::Mutex<(isize, u32, f64, i32, i32)> = std::sync::Mutex::new((0, 0, -1e9, 0, 0));

/// Whether a left press on this icon now is the second half of a double-click: within Windows'
/// double-click time of the last left click sent to the same icon, and near where that was.
pub fn second_press(owner: isize, uid: u32) -> bool {
    let Ok(last) = LAST_LEFT.lock() else { return false };
    let (o, u, t, x, y) = *last;
    if o != owner || u != uid || crate::util::now_ms() - t > unsafe { windows::Win32::UI::Input::KeyboardAndMouse::GetDoubleClickTime() } as f64 {
        return false;
    }
    let mut pt = POINT::default();
    unsafe {
        let _ = GetCursorPos(&mut pt);
        (pt.x - x).abs() <= GetSystemMetrics(SM_CXDOUBLECLK).max(4) && (pt.y - y).abs() <= GetSystemMetrics(SM_CYDOUBLECLK).max(4)
    }
}

fn note_left(owner: isize, uid: u32, double: bool) {
    let mut pt = POINT::default();
    unsafe {
        let _ = GetCursorPos(&mut pt);
    }
    if let Ok(mut last) = LAST_LEFT.lock() {
        // after a double-click the next click starts afresh (a third click is a single one)
        *last = if double { (0, 0, -1e9, 0, 0) } else { (owner, uid, crate::util::now_ms(), pt.x, pt.y) };
    }
}

/// Lets the icon's app (and Explorer, which passes the click on) bring a window to the front:
/// AWM had the user's click, so it may hand that right on. Without this an app that opens its
/// window on a click often can't, and the window stays behind or only flashes.
pub(crate) unsafe fn allow_front(owner: isize) {
    let mut pid = 0u32;
    GetWindowThreadProcessId(HWND(owner as *mut c_void), Some(&mut pid));
    if pid != 0 {
        let _ = AllowSetForegroundWindow(pid);
    }
    if let Some(tray) = crate::traysvc::explorer_tray() {
        let mut epid = 0u32;
        GetWindowThreadProcessId(tray, Some(&mut epid));
        if epid != 0 && epid != pid {
            let _ = AllowSetForegroundWindow(epid);
        }
    }
}

/// Click an icon like a real user would: post the mouse messages to Explorer's toolbar.
pub fn click(owner: isize, uid: u32, right: bool) -> bool {
    if !right {
        note_left(owner, uid, false);
    }
    if crate::traysvc::active() {
        return crate::traysvc::click(owner, uid, right);
    }
    let msgs: &[(u32, usize)] = if right {
        &[(WM_MOUSEMOVE, 0), (WM_RBUTTONDOWN, 0x0002), (WM_RBUTTONUP, 0)]
    } else {
        &[(WM_MOUSEMOVE, 0), (WM_LBUTTONDOWN, 0x0001), (WM_LBUTTONUP, 0)]
    };
    unsafe { post_to_button(owner, uid, msgs) }
}

/// The second half of a double-click (the first went out as a click): what Explorer's toolbar
/// gets from a real double-click, so it passes WM_LBUTTONDBLCLK on to the app. Apps like
/// SteelSeries GG open their window only on that.
pub fn double_click(owner: isize, uid: u32) -> bool {
    note_left(owner, uid, true);
    if crate::traysvc::active() {
        return crate::traysvc::double_click(owner, uid);
    }
    unsafe { post_to_button(owner, uid, &[(WM_MOUSEMOVE, 0), (WM_LBUTTONDBLCLK, 0x0001), (WM_LBUTTONUP, 0)]) }
}

/// Posts mouse messages (message, wParam) to the middle of the icon's button in Explorer's
/// toolbar, which hands them on to the app as it does real clicks.
unsafe fn post_to_button(owner: isize, uid: u32, msgs: &[(u32, usize)]) -> bool {
    allow_front(owner);
    {
        for tb in toolbars() {
            let Some(rem) = Remote::of(tb.hwnd) else { continue };
            let mut res = 0usize;
            let ok = SendMessageTimeoutW(tb.hwnd, TB_BUTTONCOUNT, WPARAM(0), LPARAM(0), SMTO_ABORTIFHUNG, 120, Some(&mut res));
            if ok.0 == 0 {
                continue;
            }
            for i in 0..res.min(80) {
                let mut btn = [0u8; 32];
                if !rem.query(tb.hwnd, TB_GETBUTTON, i, &mut btn) {
                    continue;
                }
                let data = usize::from_le_bytes(btn[16..24].try_into().unwrap());
                if data == 0 {
                    continue;
                }
                let mut td = [0u8; 32];
                if !rem.read(data as *const c_void, &mut td) {
                    continue;
                }
                let o = usize::from_le_bytes(td[0..8].try_into().unwrap()) as isize;
                let u = u32::from_le_bytes(td[8..12].try_into().unwrap());
                if o != owner || u != uid {
                    continue;
                }
                let mut rc = [0u8; 16];
                if !rem.query(tb.hwnd, TB_GETITEMRECT, i, &mut rc) {
                    return false;
                }
                let l = i32::from_le_bytes(rc[0..4].try_into().unwrap());
                let t = i32::from_le_bytes(rc[4..8].try_into().unwrap());
                let r = i32::from_le_bytes(rc[8..12].try_into().unwrap());
                let b = i32::from_le_bytes(rc[12..16].try_into().unwrap());
                let (x, y) = ((l + r) / 2, (t + b) / 2);
                let lp = LPARAM((((y & 0xFFFF) << 16) | (x & 0xFFFF)) as isize);
                for &(m, wp) in msgs {
                    let _ = PostMessageW(Some(tb.hwnd), m, WPARAM(wp), lp);
                }
                return true;
            }
        }
    }
    false
}
