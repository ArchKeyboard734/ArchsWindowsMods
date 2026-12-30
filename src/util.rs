//! Small shared helpers: logging, timing, rectangles, monitors.
use std::ffi::c_void;
use std::io::Write;
use std::mem::{size_of, zeroed};
use std::sync::OnceLock;

use windows::core::BOOL;
use windows::Win32::Foundation::*;
use windows::Win32::Graphics::Dwm::*;
use windows::Win32::Graphics::Gdi::*;
use windows::Win32::System::Performance::{QueryPerformanceCounter, QueryPerformanceFrequency};
use windows::Win32::UI::HiDpi::{GetDpiForMonitor, MDT_EFFECTIVE_DPI};
use windows::Win32::UI::WindowsAndMessaging::*;

/// Log file from the ini (`log = path`); AWM_LOG wins.
pub static LOG_PATH: OnceLock<String> = OnceLock::new();

/// AWM is switched off as a whole: every module stands down (see tray::set_off).
pub static OFF: std::sync::atomic::AtomicBool = std::sync::atomic::AtomicBool::new(false);

pub fn awm_off() -> bool {
    OFF.load(std::sync::atomic::Ordering::Relaxed)
}

const LOG_MAX: u64 = 1 << 20;

/// Write a file in one go: whatever happens halfway (a crash, a full disk), the old contents are
/// still there.
pub fn write_whole(path: &std::path::Path, data: &[u8]) -> std::io::Result<()> {
    let mut tmp = path.as_os_str().to_owned();
    tmp.push(".new");
    let done = std::fs::File::create(&tmp)
        .and_then(|mut f| f.write_all(data).and_then(|_| f.sync_all()))
        .and_then(|_| std::fs::rename(&tmp, path));
    if done.is_err() {
        let _ = std::fs::remove_file(&tmp);
    }
    done
}

/// Where the log goes, when one is asked for. An AWM that runs as administrator could write to any
/// file, and any program can change that setting: it only ever uses awm.log in its own folder.
pub fn log_path() -> Option<String> {
    let path = std::env::var("AWM_LOG").ok().or_else(|| LOG_PATH.get().cloned()).filter(|p| !p.is_empty())?;
    Some(if crate::admin::elevated() { crate::config::ini_path().with_file_name("awm.log").display().to_string() } else { path })
}

pub fn log(msg: &str) {
    if let Some(path) = log_path() {
        // it is only for looking into problems: one old file is kept, and the new one starts over
        if std::fs::metadata(&path).is_ok_and(|m| m.len() > LOG_MAX) {
            let _ = std::fs::rename(&path, format!("{path}.old"));
        }
        if let Ok(mut f) = std::fs::OpenOptions::new().create(true).append(true).open(path) {
            let _ = writeln!(f, "{msg}");
        }
    }
}

pub fn now_ms() -> f64 {
    static FREQ: OnceLock<f64> = OnceLock::new();
    let f = *FREQ.get_or_init(|| unsafe {
        let mut f = 0i64;
        let _ = QueryPerformanceFrequency(&mut f);
        f as f64
    });
    let mut c = 0i64;
    unsafe {
        let _ = QueryPerformanceCounter(&mut c);
    }
    c as f64 * 1000.0 / f
}

/// How long ago this process was started.
pub fn process_ms() -> f64 {
    use windows::Win32::System::SystemInformation::GetSystemTimeAsFileTime;
    use windows::Win32::System::Threading::{GetCurrentProcess, GetProcessTimes};
    let (mut born, mut a, mut b, mut c) = (FILETIME::default(), FILETIME::default(), FILETIME::default(), FILETIME::default());
    unsafe {
        if GetProcessTimes(GetCurrentProcess(), &mut born, &mut a, &mut b, &mut c).is_err() {
            return 0.0;
        }
        let t = |f: FILETIME| ((f.dwHighDateTime as u64) << 32 | f.dwLowDateTime as u64) as f64;
        (t(GetSystemTimeAsFileTime()) - t(born)) / 10_000.0
    }
}

pub fn lerp(a: f64, b: f64, p: f64) -> f64 {
    a + (b - a) * p
}

pub fn clamp_span(p: i32, size: i32, lo: i32, hi: i32) -> i32 {
    if size >= hi - lo {
        lo
    } else {
        p.min(hi - size).max(lo)
    }
}

#[derive(Clone, Copy, Debug, Default, PartialEq)]
pub struct R {
    pub l: i32,
    pub t: i32,
    pub r: i32,
    pub b: i32,
}

impl R {
    pub fn w(&self) -> i32 {
        self.r - self.l
    }
    pub fn h(&self) -> i32 {
        self.b - self.t
    }
    pub fn from(rc: RECT) -> R {
        R { l: rc.left, t: rc.top, r: rc.right, b: rc.bottom }
    }
    pub fn rect(&self) -> RECT {
        RECT { left: self.l, top: self.t, right: self.r, bottom: self.b }
    }
    pub fn contains(&self, x: i32, y: i32) -> bool {
        x >= self.l && x < self.r && y >= self.t && y < self.b
    }
}

#[derive(Clone, Copy)]
pub struct Mon {
    pub full: R,
    pub work: R,
    pub primary: bool,
    pub dpi: u32,
    /// Stable identity of the physical monitor (a hash of its device-interface id), so settings
    /// follow the screen even when Windows enumerates the monitors in another order.
    pub id: u64,
}

fn fnv(s: &[u16]) -> u64 {
    let mut h: u64 = 0xcbf2_9ce4_8422_2325;
    for &c in s.iter().take_while(|c| **c != 0) {
        let c = if (b'A' as u16..=b'Z' as u16).contains(&c) { c + 32 } else { c };
        h ^= c as u64;
        h = h.wrapping_mul(0x0100_0000_01b3);
    }
    h.max(1)
}

/// The monitor's device-interface id (like "\\?\DISPLAY#GSM5B7F#5&..."), hashed; cached per
/// device name + rectangle because this is called often.
unsafe fn monitor_id(dev: &[u16; 32], rect: R) -> u64 {
    use std::collections::HashMap;
    use std::sync::Mutex;
    type Key = ([u16; 32], (i32, i32, i32, i32));
    static CACHE: Mutex<Option<HashMap<Key, u64>>> = Mutex::new(None);
    let key = (*dev, (rect.l, rect.t, rect.r, rect.b));
    if let Some(v) = CACHE.lock().ok().and_then(|g| g.as_ref().and_then(|m| m.get(&key).copied())) {
        return v;
    }
    let mut dd: DISPLAY_DEVICEW = zeroed();
    dd.cb = size_of::<DISPLAY_DEVICEW>() as u32;
    let id = if EnumDisplayDevicesW(windows::core::PCWSTR(dev.as_ptr()), 0, &mut dd, 1).as_bool() && dd.DeviceID[0] != 0 {
        fnv(&dd.DeviceID)
    } else {
        fnv(dev)
    };
    if let Ok(mut g) = CACHE.lock() {
        g.get_or_insert_with(HashMap::new).insert(key, id);
    }
    id
}

unsafe extern "system" fn enum_mon(hm: HMONITOR, _: HDC, _: *mut RECT, lp: LPARAM) -> BOOL {
    let v = &mut *(lp.0 as *mut Vec<Mon>);
    let mut mx: MONITORINFOEXW = zeroed();
    mx.monitorInfo.cbSize = size_of::<MONITORINFOEXW>() as u32;
    if GetMonitorInfoW(hm, &mut mx as *mut MONITORINFOEXW as *mut MONITORINFO).as_bool() {
        let mi = mx.monitorInfo;
        let (mut dx, mut dy) = (96u32, 96u32);
        let _ = GetDpiForMonitor(hm, MDT_EFFECTIVE_DPI, &mut dx, &mut dy);
        let full = R::from(mi.rcMonitor);
        v.push(Mon {
            full,
            work: R::from(mi.rcWork),
            primary: mi.dwFlags & 1 != 0,
            dpi: dx,
            id: monitor_id(&mx.szDevice, full),
        });
    }
    TRUE
}

/// All monitors, primary first, then left-to-right.
pub fn monitors() -> Vec<Mon> {
    let mut v: Vec<Mon> = Vec::new();
    unsafe {
        let _ = EnumDisplayMonitors(None, None, Some(enum_mon), LPARAM(&mut v as *mut _ as isize));
    }
    v.sort_by_key(|m| (!m.primary, m.full.l, m.full.t));
    v
}

/// Monitor with the most overlap with `r` (nearest centre if it overlaps none).
pub fn best_monitor(mons: &[Mon], r: R) -> usize {
    let (cx, cy) = ((r.l + r.r) as f64 / 2.0, (r.t + r.b) as f64 / 2.0);
    let mut best = 0;
    let mut best_area = -1i64;
    let mut best_dist = f64::MAX;
    for (i, m) in mons.iter().enumerate() {
        let ow = r.r.min(m.full.r) - r.l.max(m.full.l);
        let oh = r.b.min(m.full.b) - r.t.max(m.full.t);
        let area = if ow > 0 && oh > 0 { ow as i64 * oh as i64 } else { 0 };
        let d = (cx - (m.full.l + m.full.r) as f64 / 2.0).powi(2)
            + (cy - (m.full.t + m.full.b) as f64 / 2.0).powi(2);
        if area > best_area || (area == 0 && best_area == 0 && d < best_dist) {
            best = i;
            best_area = area;
            best_dist = d;
        }
    }
    best
}

/// Window rect and the "visible" rect (Windows 10 windows have invisible resize borders).
pub unsafe fn get_rects(hwnd: HWND) -> Option<(R, R)> {
    let mut wr = RECT::default();
    GetWindowRect(hwnd, &mut wr).ok()?;
    let mut vr = RECT::default();
    if DwmGetWindowAttribute(
        hwnd,
        DWMWA_EXTENDED_FRAME_BOUNDS,
        &mut vr as *mut _ as *mut c_void,
        size_of::<RECT>() as u32,
    )
    .is_err()
    {
        vr = wr;
    }
    Some((R::from(wr), R::from(vr)))
}

pub unsafe fn class_name(hwnd: HWND) -> String {
    let mut buf = [0u16; 64];
    let n = GetClassNameW(hwnd, &mut buf);
    String::from_utf16_lossy(&buf[..n.max(0) as usize])
}

