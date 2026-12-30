//! EZ Image's snip: the screen is frozen as the button goes down (`hold`), then you drag out (or click a window
//! for) the part to keep.
//!
//! Built from stacked windows so that nothing big is ever repainted while you move:
//!   base   - the frozen screen, bright; takes the mouse and keyboard
//!   dim    - the frozen screen darkened, with a hole (window region) where the selection is
//!   frame  - a thin white ring round the hole (also just a window region)
//!   label  - "W × H" above the selection
//!   mag    - a small magnifier at the cursor
//! Moving the selection only changes regions and positions, which Windows composites itself.
use std::cell::{Cell, RefCell};
use std::ffi::c_void;
use std::sync::atomic::{AtomicBool, AtomicU32, Ordering};

use windows::core::{w, PCWSTR};
use windows::Win32::Foundation::*;
use windows::Win32::Graphics::Dwm::{DwmFlush, DwmGetWindowAttribute, DWMWA_CLOAKED, DWMWA_EXTENDED_FRAME_BOUNDS};
use windows::Win32::Graphics::Gdi::*;
use windows::Win32::UI::Input::KeyboardAndMouse::*;
use windows::Win32::UI::WindowsAndMessaging::*;

use crate::util::now_ms;

const DIM: f32 = 0.5; // how dark the screen goes outside the selection
const FADE_IN_MS: f64 = 160.0;
const FADE_OUT_MS: f64 = 130.0;
const TIMER: usize = 7;
const MAG_SRC: i32 = 15;
const MAG_ZOOM: i32 = 8;
const MAG: i32 = MAG_SRC * MAG_ZOOM;
const RING: i32 = 2;
const WM_TICK: u32 = WM_APP + 7;

static GEN: AtomicU32 = AtomicU32::new(0);
static PENDING: AtomicBool = AtomicBool::new(false);

struct Snip {
    base: HWND,
    dim: HWND,
    frame: HWND,
    label: HWND,
    mag: HWND,
    vx: i32,
    vy: i32,
    vw: i32,
    vh: i32,
    bright_dc: HDC,
    bright_bmp: HBITMAP,
    bright_px: *mut u8,
    dim_dc: HDC,
    dim_bmp: HBITMAP,
    wins: Vec<RECT>,
    t0: f64,
    out_t: Option<f64>,
    cursor: POINT,
    down: Option<POINT>,
    sel: Option<RECT>,
    hover: Option<RECT>,
    /// where the window highlight is now: it glides from window to window
    glide: Option<[f32; 4]>,
    glide_t: f64,
    /// the hole last cut, so unchanged frames cost nothing
    hole: Option<RECT>,
    label_text: String,
    font: HFONT,
    ticks: u32,
    /// something changed since the last frame
    dirty: bool,
}

/// The screens as they were at one moment, and the windows on them.
struct Shot {
    vx: i32,
    vy: i32,
    vw: i32,
    vh: i32,
    dc: HDC,
    bmp: HBITMAP,
    px: *mut u8,
    wins: Vec<RECT>,
}

impl Shot {
    unsafe fn take() -> Option<Shot> {
        let (vx, vy, vw, vh) = screens();
        leave_out_card();
        let sdc = GetDC(None);
        let (dc, bmp, px) = dib(sdc, vw, vh);
        if !px.is_null() {
            let t = now_ms();
            let to = std::slice::from_raw_parts_mut(px, (vw * vh * 4) as usize);
            match crate::screen::copy(to, vx, vy, vw, vh) {
                Ok(()) => crate::util::log(&format!("ezsnip: screens copied in {:.0} ms", now_ms() - t)),
                Err(e) => {
                    crate::util::log(&format!("ezsnip: screens copied by GDI ({e})"));
                    let _ = BitBlt(dc, 0, 0, vw, vh, Some(sdc), vx, vy, SRCCOPY | CAPTUREBLT);
                }
            }
        }
        ReleaseDC(None, sdc);
        let s = Shot { vx, vy, vw, vh, dc, bmp, px, wins: Vec::new() };
        if px.is_null() {
            crate::util::log("ezsnip: could not copy the screen"); // no memory for it
            s.free();
            return None;
        }
        Some(Shot { wins: window_rects(vx, vy), ..s })
    }

    unsafe fn free(self) {
        let _ = DeleteDC(self.dc);
        let _ = DeleteObject(self.bmp.into());
    }
}

/// Where all the screens together are: x, y, width, height.
unsafe fn screens() -> (i32, i32, i32, i32) {
    (GetSystemMetrics(SM_XVIRTUALSCREEN), GetSystemMetrics(SM_YVIRTUALSCREEN), GetSystemMetrics(SM_CXVIRTUALSCREEN), GetSystemMetrics(SM_CYVIRTUALSCREEN))
}

/// AWM's own tooltips (the "Snip" one is still there, or flying back) stay out of the picture.
pub unsafe fn leave_out_card() {
    if let Ok(h) = FindWindowW(w!("AWMCard"), None) {
        let _ = SetWindowDisplayAffinity(h, WDA_EXCLUDEFROMCAPTURE);
    }
}

thread_local! {
    static SNIP: RefCell<Option<Snip>> = const { RefCell::new(None) };
    static HELD: RefCell<Option<Shot>> = const { RefCell::new(None) };
    /// The snip to open in the editor when the screen is back to normal.
    static AFTER: Cell<Option<u64>> = const { Cell::new(None) };
}

/// A snip button went down: what is on the screens now is what will be snipped, if the button is
/// let go on it too.
pub unsafe fn hold() {
    forget();
    // (with a delay it is what is there when that is over)
    if crate::ezdelay::secs() == 0 && !crate::ezdelay::counting() && SNIP.with(|s| s.borrow().is_none()) {
        let shot = Shot::take();
        HELD.with(|h| *h.borrow_mut() = shot);
    }
}

/// It came to nothing (dragged off the button).
pub unsafe fn forget() {
    if let Some(s) = HELD.with(|h| h.borrow_mut().take()) {
        s.free();
    }
}

pub unsafe fn register(hinst: HINSTANCE) {
    let cross = LoadCursorW(None, IDC_CROSS).unwrap_or_default();
    let classes: [(PCWSTR, unsafe extern "system" fn(HWND, u32, WPARAM, LPARAM) -> LRESULT, HBRUSH); 5] = [
        (w!("AWMSnip"), base_proc, HBRUSH::default()),
        (w!("AWMSnipDim"), dim_proc, HBRUSH::default()),
        (w!("AWMSnipFrame"), def_proc, CreateSolidBrush(COLORREF(0x00ffffff))),
        (w!("AWMSnipLabel"), label_proc, HBRUSH::default()),
        (w!("AWMSnipMag"), mag_proc, HBRUSH::default()),
    ];
    for (name, p, br) in classes {
        let cls = WNDCLASSW { lpfnWndProc: Some(p), hInstance: hinst, lpszClassName: name, hCursor: cross, hbrBackground: br, ..Default::default() };
        RegisterClassW(&cls);
    }
}

unsafe extern "system" fn def_proc(h: HWND, m: u32, wp: WPARAM, lp: LPARAM) -> LRESULT {
    DefWindowProcW(h, m, wp, lp)
}

unsafe fn dib(dc: HDC, w: i32, h: i32) -> (HDC, HBITMAP, *mut u8) {
    let mdc = CreateCompatibleDC(Some(dc));
    let mut bi = BITMAPINFO::default();
    bi.bmiHeader = BITMAPINFOHEADER { biSize: std::mem::size_of::<BITMAPINFOHEADER>() as u32, biWidth: w, biHeight: -h, biPlanes: 1, biBitCount: 32, biCompression: BI_RGB.0, ..Default::default() };
    let mut bits: *mut c_void = std::ptr::null_mut();
    let bmp = CreateDIBSection(Some(dc), &bi, DIB_RGB_COLORS, &mut bits, None, 0).unwrap_or_default();
    SelectObject(mdc, bmp.into());
    (mdc, bmp, bits as *mut u8)
}

unsafe fn layered(cls: PCWSTR, x: i32, y: i32, w: i32, h: i32, input: bool) -> HWND {
    let hinst: HINSTANCE = windows::Win32::System::LibraryLoader::GetModuleHandleW(None).map(|m| m.into()).unwrap_or_default();
    let mut ex = WS_EX_TOPMOST | WS_EX_TOOLWINDOW | WS_EX_LAYERED;
    if !input {
        ex |= WS_EX_TRANSPARENT | WS_EX_NOACTIVATE;
    }
    let h = CreateWindowExW(ex, cls, w!("Snip"), WS_POPUP, x, y, w, h, None, None, Some(hinst), None).unwrap_or_default();
    let _ = SetLayeredWindowAttributes(h, COLORREF(0), 0, LWA_ALPHA);
    h
}

/// Freeze the screen (as it was when the button went down, see `hold`) and let the user pick what
/// to keep.
pub unsafe fn snip() {
    if SNIP.with(|s| s.borrow().is_some()) {
        return;
    }
    let held = HELD.with(|h| h.borrow_mut().take());
    let held = match held {
        Some(s) if (s.vx, s.vy, s.vw, s.vh) != screens() => {
            s.free(); // a screen came or went meanwhile
            None
        }
        s => s,
    };
    // the snip is of this, whatever moves afterwards
    let Some(shot) = held.or_else(|| Shot::take()) else { return };
    let sdc = GetDC(None);
    let (ddc, dbmp, dpx) = dib(sdc, shot.vw, shot.vh);
    ReleaseDC(None, sdc);
    if dpx.is_null() {
        crate::util::log("ezsnip: could not darken the screen");
        let _ = DeleteDC(ddc);
        let _ = DeleteObject(dbmp.into());
        shot.free();
        return;
    }
    let Shot { vx, vy, vw, vh, dc: bdc, bmp: bbmp, px: bpx, wins } = shot;
    let n = (vw * vh * 4) as usize;
    let (src, dst) = (std::slice::from_raw_parts(bpx, n), std::slice::from_raw_parts_mut(dpx, n));
    let k = ((1.0 - DIM) * 256.0) as u32;
    for i in (0..n).step_by(4) {
        dst[i] = ((src[i] as u32 * k) >> 8) as u8;
        dst[i + 1] = ((src[i + 1] as u32 * k) >> 8) as u8;
        dst[i + 2] = ((src[i + 2] as u32 * k) >> 8) as u8;
        dst[i + 3] = 255;
    }
    let mut cur = POINT::default();
    let _ = GetCursorPos(&mut cur);
    let cursor = POINT { x: cur.x - vx, y: cur.y - vy };
    // bottom to top
    let base = layered(w!("AWMSnip"), vx, vy, vw, vh, true);
    let dim = layered(w!("AWMSnipDim"), vx, vy, vw, vh, false);
    let frame = layered(w!("AWMSnipFrame"), vx, vy, 1, 1, false);
    let label = layered(w!("AWMSnipLabel"), vx, vy, 1, 1, false);
    let mag = layered(w!("AWMSnipMag"), vx, vy, MAG + 2, MAG + 2, false);
    let _ = SetWindowRgn(mag, Some(CreateRoundRectRgn(0, 0, MAG + 3, MAG + 3, 18, 18)), false);
    let font = HFONT(crate::canvas::make_font(14, 600) as *mut c_void);
    let hover = wins.iter().find(|r| inside(r, cursor)).copied();
    SNIP.with(|s| {
        *s.borrow_mut() = Some(Snip {
            base,
            dim,
            frame,
            label,
            mag,
            vx,
            vy,
            vw,
            vh,
            bright_dc: bdc,
            bright_bmp: bbmp,
            bright_px: bpx,
            dim_dc: ddc,
            dim_bmp: dbmp,
            glide: hover.map(|r| [r.left as f32, r.top as f32, r.right as f32, r.bottom as f32]),
            glide_t: now_ms(),
            hover,
            wins,
            t0: now_ms(),
            out_t: None,
            cursor,
            down: None,
            sel: None,
            hole: None,
            label_text: String::new(),
            font,
            ticks: 0,
            dirty: false,
        })
    });
    // the base is the frozen screen itself: it goes up painted and at once (no visible change);
    // then the dim layer fades in over it
    let _ = ShowWindow(base, SW_SHOWNOACTIVATE);
    let _ = UpdateWindow(base);
    let _ = SetLayeredWindowAttributes(base, COLORREF(0), 255, LWA_ALPHA);
    for h in [dim, mag] {
        let _ = ShowWindow(h, SW_SHOWNOACTIVATE);
        let _ = UpdateWindow(h);
    }
    SNIP.with(|s| {
        if let Some(s) = s.borrow_mut().as_mut() {
            apply(s);
        }
    });
    // (after a delay another program has the focus: this takes it all the same, for Esc)
    crate::taskbar::bring_forward(base.0 as isize);
    let _ = SetFocus(Some(base));
    SetTimer(Some(base), TIMER, 30, None); // a fallback; frames come from the ticker
    // a tick every time the screen refreshes: posted messages go ahead of mouse input, so the
    // animation keeps its pace however fast the mouse moves (timers only fire when idle)
    let gen = GEN.fetch_add(1, Ordering::AcqRel) + 1;
    // the last snip's ticker may have left a tick pending that never arrived
    PENDING.store(false, Ordering::Release);
    let hb = base.0 as isize;
    std::thread::spawn(move || unsafe {
        while GEN.load(Ordering::Acquire) == gen {
            if DwmFlush().is_err() {
                std::thread::sleep(std::time::Duration::from_millis(8));
            }
            if !PENDING.swap(true, Ordering::AcqRel) {
                if PostMessageW(Some(HWND(hb as *mut c_void)), WM_TICK, WPARAM(0), LPARAM(0)).is_err() {
                    break;
                }
            }
        }
    });
}

fn inside(r: &RECT, p: POINT) -> bool {
    p.x >= r.left && p.x < r.right && p.y >= r.top && p.y < r.bottom
}

fn norm(a: POINT, b: POINT) -> RECT {
    RECT { left: a.x.min(b.x), top: a.y.min(b.y), right: a.x.max(b.x) + 1, bottom: a.y.max(b.y) + 1 }
}

fn ease(t: f64) -> f64 {
    let t = t.clamp(0.0, 1.0);
    1.0 - (1.0 - t).powi(3)
}

/// A window that is in the way of nothing: AWM's tooltips (tucked away behind a bar), the flick
/// overlay, and what AWM leaves out of the picture (the gallery and the editor), where a snip would
/// get what is behind it. Its bars, menus and settings are windows like any other.
fn passed_over(cls: &str, left_out: bool) -> bool {
    cls == "FlickOverlay" || cls == "AWMCard" || (cls.starts_with("AWM") && left_out)
}

#[test]
fn awms_own_windows_can_be_snipped_unless_they_are_not_in_the_picture() {
    for cls in ["AWMSettings", "AWMTaskbar", "AWMStart", "AWMPopup", "Notepad"] {
        assert!(!passed_over(cls, false), "{cls}");
    }
    assert!(passed_over("AWMGallery", true) && passed_over("AWMEzEdit", true) && passed_over("AWMCard", false) && passed_over("FlickOverlay", false));
    assert!(!passed_over("Notepad", true));
}

/// Visible top-level windows, front to back, in overlay coordinates (for click-a-window).
unsafe fn window_rects(vx: i32, vy: i32) -> Vec<RECT> {
    let mut v: Vec<RECT> = Vec::new();
    let mons = crate::util::monitors();
    let mut h = GetTopWindow(None).unwrap_or_default();
    while !h.is_invalid() {
        let style = GetWindowLongW(h, GWL_STYLE) as u32;
        let ex = GetWindowLongW(h, GWL_EXSTYLE) as u32;
        let mut cloaked = 0u32;
        let _ = DwmGetWindowAttribute(h, DWMWA_CLOAKED, &mut cloaked as *mut u32 as *mut c_void, 4);
        let cls = crate::util::class_name(h);
        let mut out = 0u32;
        let left_out = GetWindowDisplayAffinity(h, &mut out).is_ok() && out != WDA_NONE.0;
        let ours = passed_over(&cls, left_out);
        // nor are invisible full-screen overlays other apps keep on top
        let mut wr = RECT::default();
        let _ = GetWindowRect(h, &mut wr);
        let overlay = ex & WS_EX_LAYERED.0 != 0
            && ex & (WS_EX_TOOLWINDOW.0 | WS_EX_NOACTIVATE.0) != 0
            && mons.iter().any(|m| wr.left <= m.full.l && wr.top <= m.full.t && wr.right >= m.full.r && wr.bottom >= m.full.b);
        let covers_all = mons.len() > 1 && mons.iter().all(|m| wr.left <= m.full.l && wr.top <= m.full.t && wr.right >= m.full.r && wr.bottom >= m.full.b);
        // the desktop spans every screen; each screen is offered on its own instead (below)
        let desktop = cls == "Progman" || cls == "WorkerW" || covers_all;
        if !ours && !desktop && !overlay && style & WS_VISIBLE.0 != 0 && style & WS_MINIMIZE.0 == 0 && cloaked == 0 && ex & WS_EX_TRANSPARENT.0 == 0 {
            let mut r = RECT::default();
            if DwmGetWindowAttribute(h, DWMWA_EXTENDED_FRAME_BOUNDS, &mut r as *mut RECT as *mut c_void, 16).is_err() {
                let _ = GetWindowRect(h, &mut r);
            }
            if r.right - r.left > 8 && r.bottom - r.top > 8 {
                v.push(RECT { left: r.left - vx, top: r.top - vy, right: r.right - vx, bottom: r.bottom - vy });
            }
        }
        h = GetWindow(h, GW_HWNDNEXT).unwrap_or_default();
        if v.len() > 300 {
            break;
        }
    }
    // under everything: the bare screen the cursor is on
    for m in &mons {
        v.push(RECT { left: m.full.l - vx, top: m.full.t - vy, right: m.full.r - vx, bottom: m.full.b - vy });
    }
    v
}

/// `p` moved onto a window edge within `d` px of it (the nearest one on each axis).
fn snap(wins: &[RECT], p: POINT, d: i32) -> POINT {
    let (mut q, mut bx, mut by) = (p, d + 1, d + 1);
    for r in wins {
        if p.y >= r.top - d && p.y <= r.bottom + d {
            for e in [r.left, r.right - 1] {
                if (p.x - e).abs() < bx {
                    bx = (p.x - e).abs();
                    q.x = e;
                }
            }
        }
        if p.x >= r.left - d && p.x <= r.right + d {
            for e in [r.top, r.bottom - 1] {
                if (p.y - e).abs() < by {
                    by = (p.y - e).abs();
                    q.y = e;
                }
            }
        }
    }
    q
}

/// The part being kept right now: the dragged selection, or the window under the cursor.
fn current(s: &Snip) -> Option<RECT> {
    if s.out_t.is_some() {
        return None;
    }
    let glided = s.glide.map(|g| RECT { left: g[0].round() as i32, top: g[1].round() as i32, right: g[2].round() as i32, bottom: g[3].round() as i32 });
    let r = s.sel.or(if s.down.is_none() { glided } else { None })?;
    let r = RECT { left: r.left.max(0), top: r.top.max(0), right: r.right.min(s.vw), bottom: r.bottom.min(s.vh) };
    (r.right > r.left && r.bottom > r.top).then_some(r)
}

/// Bring the windows in line with the state: cut the hole, place the ring, label and magnifier.
unsafe fn apply(s: &mut Snip) {
    let hole = current(s);
    if hole != s.hole {
        s.hole = hole;
        let full = CreateRectRgn(0, 0, s.vw, s.vh);
        match hole {
            Some(r) => {
                let cut = CreateRectRgn(r.left, r.top, r.right, r.bottom);
                CombineRgn(Some(full), Some(full), Some(cut), RGN_DIFF);
                let _ = DeleteObject(cut.into());
                // the ring: a window just round the hole, with its middle cut away
                let (w, h) = (r.right - r.left + 2 * RING, r.bottom - r.top + 2 * RING);
                let ring = CreateRectRgn(0, 0, w, h);
                let inner = CreateRectRgn(RING, RING, w - RING, h - RING);
                CombineRgn(Some(ring), Some(ring), Some(inner), RGN_DIFF);
                let _ = DeleteObject(inner.into());
                let _ = SetWindowPos(s.frame, None, s.vx + r.left - RING, s.vy + r.top - RING, w, h, SWP_NOZORDER | SWP_NOACTIVATE | SWP_SHOWWINDOW);
                let _ = SetWindowRgn(s.frame, Some(ring), true);
            }
            None => {
                let _ = ShowWindow(s.frame, SW_HIDE);
            }
        }
        let _ = SetWindowRgn(s.dim, Some(full), true);
        // the size, while dragging
        match (s.sel, hole) {
            (Some(_), Some(r)) => {
                let txt = format!("{} × {}", r.right - r.left, r.bottom - r.top);
                let (tw, th) = text_size(s, &txt);
                let (pw, ph) = (tw + 16, th + 8);
                let x = r.left.min(s.vw - pw).max(0);
                let y = if r.top - ph - 6 >= 0 { r.top - ph - 6 } else { (r.bottom + 6).min(s.vh - ph) };
                let changed = txt != s.label_text;
                s.label_text = txt;
                let _ = SetWindowPos(s.label, None, s.vx + x, s.vy + y, pw, ph, SWP_NOZORDER | SWP_NOACTIVATE | SWP_SHOWWINDOW);
                let _ = SetWindowRgn(s.label, Some(CreateRoundRectRgn(0, 0, pw + 1, ph + 1, ph, ph)), true);
                if changed {
                    let _ = InvalidateRect(Some(s.label), None, false);
                }
            }
            _ => {
                let _ = ShowWindow(s.label, SW_HIDE);
            }
        }
    }
    // the magnifier sits off the cursor's lower right (flipped near the edges)
    let (cx, cy) = (s.cursor.x, s.cursor.y);
    let x = if cx + 24 + MAG > s.vw { cx - 24 - MAG } else { cx + 24 };
    let y = if cy + 24 + MAG > s.vh { cy - 24 - MAG } else { cy + 24 };
    let _ = SetWindowPos(s.mag, None, s.vx + x, s.vy + y, 0, 0, SWP_NOZORDER | SWP_NOSIZE | SWP_NOACTIVATE);
    let _ = InvalidateRect(Some(s.mag), None, false);
}

unsafe fn text_size(s: &Snip, txt: &str) -> (i32, i32) {
    let dc = GetDC(None);
    let of = SelectObject(dc, s.font.into());
    let w: Vec<u16> = txt.encode_utf16().collect();
    let mut sz = SIZE::default();
    let _ = GetTextExtentPoint32W(dc, &w, &mut sz);
    SelectObject(dc, of);
    ReleaseDC(None, dc);
    (sz.cx, sz.cy)
}

/// Keep `r` (overlay coords): copy it, add it to the gallery, fade out.
unsafe fn finish(r: Option<RECT>) {
    SNIP.with(|s| {
        let mut b = s.borrow_mut();
        let Some(sn) = b.as_mut() else { return };
        if sn.out_t.is_some() {
            return;
        }
        if let Some(r) = r {
            let r = RECT { left: r.left.max(0), top: r.top.max(0), right: r.right.min(sn.vw), bottom: r.bottom.min(sn.vh) };
            let (w, h) = ((r.right - r.left).max(0) as u32, (r.bottom - r.top).max(0) as u32);
            if w >= 2 && h >= 2 {
                let mut px = vec![0u8; (w * h * 4) as usize];
                let src = std::slice::from_raw_parts(sn.bright_px, (sn.vw * sn.vh * 4) as usize);
                for y in 0..h as usize {
                    let so = ((r.top as usize + y) * sn.vw as usize + r.left as usize) * 4;
                    px[y * w as usize * 4..(y + 1) * w as usize * 4].copy_from_slice(&src[so..so + w as usize * 4]);
                }
                for a in px.iter_mut().skip(3).step_by(4) {
                    *a = 255;
                }
                crate::ezimage::copy_pixels(&px, w, h);
                crate::ezimage::add(px, w, h, true);
            }
        }
        sn.out_t = Some(now_ms());
        let _ = ReleaseCapture();
        // the chrome goes at once; the dim fades back out
        for h in [sn.frame, sn.label, sn.mag] {
            let _ = ShowWindow(h, SW_HIDE);
        }
        let full = CreateRectRgn(0, 0, sn.vw, sn.vh);
        let _ = SetWindowRgn(sn.dim, Some(full), true);
    });
}

/// The screen is still fading back: the editor (`id`) opens after that, or the fade would stand
/// still while it does.
pub fn wait_for_fade(id: u64) -> bool {
    let busy = SNIP.with(|s| s.borrow().is_some());
    if busy {
        AFTER.set(Some(id));
    }
    busy
}

unsafe fn close_snip() {
    GEN.fetch_add(1, Ordering::AcqRel);
    PENDING.store(false, Ordering::Release);
    let s = SNIP.with(|s| s.borrow_mut().take());
    if let Some(s) = s {
        let _ = KillTimer(Some(s.base), TIMER);
        for h in [s.mag, s.label, s.frame, s.dim, s.base] {
            let _ = DestroyWindow(h);
        }
        for (dc, bmp) in [(s.bright_dc, s.bright_bmp), (s.dim_dc, s.dim_bmp)] {
            let _ = DeleteDC(dc);
            let _ = DeleteObject(bmp.into());
        }
        let _ = DeleteObject(s.font.into());
    }
    if let Some(id) = AFTER.take() {
        crate::ezimage::snipped(id);
    }
}

/// Not a check but a measurement: `cargo test -- --ignored how_long`. With a full-screen game in
/// front, GDI's copy of it stands still.
#[test]
#[ignore]
fn how_long_a_snip_takes() {
    unsafe {
        let _ = windows::Win32::UI::HiDpi::SetProcessDpiAwarenessContext(windows::Win32::UI::HiDpi::DPI_AWARENESS_CONTEXT_PER_MONITOR_AWARE_V2);
        let (vx, vy, vw, vh) = screens();
        let sdc = GetDC(None);
        let (dc, bmp, px) = dib(sdc, vw, vh);
        let to = std::slice::from_raw_parts_mut(px, (vw * vh * 4) as usize);
        let moved = |a: &[u8], b: &[u8]| a.chunks_exact(4).zip(b.chunks_exact(4)).filter(|(a, b)| a[..3] != b[..3]).count() as f64 * 100.0 / (vw * vh) as f64;
        let mut last: Option<(Vec<u8>, Vec<u8>)> = None;
        for i in 0..5 {
            if i == 1 {
                crate::screen::warm();
            }
            std::thread::sleep(std::time::Duration::from_millis(500));
            let t = now_ms();
            crate::screen::copy(to, vx, vy, vw, vh).unwrap();
            let card_ms = now_ms() - t;
            let card = to.to_vec();
            let t = now_ms();
            let _ = BitBlt(dc, 0, 0, vw, vh, Some(sdc), vx, vy, SRCCOPY | CAPTUREBLT);
            let _ = GdiFlush();
            let gdi_ms = now_ms() - t;
            let gdi = to.to_vec();
            if let Some((c, g)) = &last {
                println!("graphics card {card_ms:.0} ms, moved {:.1}%; GDI {gdi_ms:.0} ms, moved {:.1}%", moved(c, &card), moved(g, &gdi));
            } else {
                println!("graphics card {card_ms:.0} ms (not ready); GDI {gdi_ms:.0} ms");
            }
            last = Some((card, gdi));
        }
        let _ = DeleteDC(dc);
        let _ = DeleteObject(bmp.into());
        ReleaseDC(None, sdc);
    }
}

fn lp_point(lp: LPARAM) -> POINT {
    POINT { x: (lp.0 & 0xffff) as i16 as i32, y: ((lp.0 >> 16) & 0xffff) as i16 as i32 }
}

/// Paint a window's update area from one of the frozen screens (offset by `at`).
unsafe fn blit_from(hwnd: HWND, src: HDC, at: (i32, i32)) {
    let mut ps = PAINTSTRUCT::default();
    let hdc = BeginPaint(hwnd, &mut ps);
    let r = ps.rcPaint;
    let _ = BitBlt(hdc, r.left, r.top, r.right - r.left, r.bottom - r.top, Some(src), r.left + at.0, r.top + at.1, SRCCOPY);
    let _ = EndPaint(hwnd, &ps);
}

unsafe extern "system" fn dim_proc(hwnd: HWND, msg: u32, wp: WPARAM, lp: LPARAM) -> LRESULT {
    match msg {
        WM_ERASEBKGND => LRESULT(1),
        WM_PAINT => {
            let dc = SNIP.with(|s| s.borrow().as_ref().map(|s| s.dim_dc));
            match dc {
                Some(dc) => blit_from(hwnd, dc, (0, 0)),
                None => {
                    let _ = DefWindowProcW(hwnd, msg, wp, lp);
                }
            }
            LRESULT(0)
        }
        _ => DefWindowProcW(hwnd, msg, wp, lp),
    }
}

unsafe extern "system" fn label_proc(hwnd: HWND, msg: u32, wp: WPARAM, lp: LPARAM) -> LRESULT {
    match msg {
        WM_ERASEBKGND => LRESULT(1),
        WM_PAINT => {
            let mut ps = PAINTSTRUCT::default();
            let hdc = BeginPaint(hwnd, &mut ps);
            let mut rc = RECT::default();
            let _ = GetClientRect(hwnd, &mut rc);
            let br = CreateSolidBrush(COLORREF(0x00202020));
            FillRect(hdc, &rc, br);
            let _ = DeleteObject(br.into());
            SNIP.with(|s| {
                // nothing to write yet: DrawTextW must never get an empty buffer (it reads it anyway)
                if let Some(s) = s.borrow().as_ref().filter(|s| !s.label_text.is_empty()) {
                    let of = SelectObject(hdc, s.font.into());
                    SetBkMode(hdc, TRANSPARENT);
                    SetTextColor(hdc, COLORREF(0x00ffffff));
                    let mut t: Vec<u16> = s.label_text.encode_utf16().collect();
                    let _ = DrawTextW(hdc, &mut t, &mut rc, DT_CENTER | DT_VCENTER | DT_SINGLELINE);
                    SelectObject(hdc, of);
                }
            });
            let _ = EndPaint(hwnd, &ps);
            LRESULT(0)
        }
        _ => DefWindowProcW(hwnd, msg, wp, lp),
    }
}

unsafe extern "system" fn mag_proc(hwnd: HWND, msg: u32, wp: WPARAM, lp: LPARAM) -> LRESULT {
    match msg {
        WM_ERASEBKGND => LRESULT(1),
        WM_PAINT => {
            let mut ps = PAINTSTRUCT::default();
            let hdc = BeginPaint(hwnd, &mut ps);
            SNIP.with(|s| {
                if let Some(s) = s.borrow().as_ref() {
                    let _ = SetStretchBltMode(hdc, COLORONCOLOR);
                    let _ = StretchBlt(hdc, 1, 1, MAG, MAG, Some(s.bright_dc), s.cursor.x - MAG_SRC / 2, s.cursor.y - MAG_SRC / 2, MAG_SRC, MAG_SRC, SRCCOPY);
                    let pen = CreatePen(PS_SOLID, 1, COLORREF(0x00ffffff));
                    let op = SelectObject(hdc, pen.into());
                    let ob = SelectObject(hdc, GetStockObject(NULL_BRUSH));
                    let c = 1 + MAG_SRC / 2 * MAG_ZOOM;
                    let _ = Rectangle(hdc, c, c, c + MAG_ZOOM, c + MAG_ZOOM);
                    let _ = RoundRect(hdc, 0, 0, MAG + 2, MAG + 2, 18, 18);
                    SelectObject(hdc, op);
                    SelectObject(hdc, ob);
                    let _ = DeleteObject(pen.into());
                }
            });
            let _ = EndPaint(hwnd, &ps);
            LRESULT(0)
        }
        _ => DefWindowProcW(hwnd, msg, wp, lp),
    }
}

unsafe fn with_snip<T>(f: impl FnOnce(&mut Snip) -> T) -> Option<T> {
    SNIP.with(|s| s.borrow_mut().as_mut().map(f))
}

unsafe extern "system" fn base_proc(hwnd: HWND, msg: u32, wp: WPARAM, lp: LPARAM) -> LRESULT {
    match msg {
        WM_ERASEBKGND => LRESULT(1),
        WM_PAINT => {
            let dc = SNIP.with(|s| s.borrow().as_ref().map(|s| s.bright_dc));
            match dc {
                Some(dc) => blit_from(hwnd, dc, (0, 0)),
                None => {
                    let _ = DefWindowProcW(hwnd, msg, wp, lp);
                }
            }
            LRESULT(0)
        }
        m if m == WM_TICK || (m == WM_TIMER && wp.0 == TIMER) => {
            if m == WM_TICK {
                PENDING.store(false, Ordering::Release);
            }
            let done = with_snip(|s| {
                let now = now_ms();
                let fin = ease((now - s.t0) / FADE_IN_MS);
                let fout = s.out_t.map(|t| ease((now - t) / FADE_OUT_MS)).unwrap_or(0.0);
                let a = ((fin * (1.0 - fout)) * 255.0).round() as u8;
                let _ = SetLayeredWindowAttributes(s.dim, COLORREF(0), a, LWA_ALPHA);
                if s.out_t.is_none() {
                    for h in [s.frame, s.label, s.mag] {
                        let _ = SetLayeredWindowAttributes(h, COLORREF(0), a, LWA_ALPHA);
                    }
                }
                // stay above the taskbars (they put themselves back on top now and then), in order
                s.ticks += 1;
                if s.ticks % 16 == 1 {
                    for h in [s.base, s.dim, s.frame, s.label, s.mag] {
                        let _ = SetWindowPos(h, Some(HWND_TOPMOST), 0, 0, 0, 0, SWP_NOMOVE | SWP_NOSIZE | SWP_NOACTIVATE);
                    }
                }
                // the window highlight glides to the window now under the cursor
                let dt = (now - s.glide_t).clamp(0.0, 50.0);
                s.glide_t = now;
                if let Some(t) = s.hover {
                    let t = [t.left as f32, t.top as f32, t.right as f32, t.bottom as f32];
                    let k = (1.0 - (-dt / 28.0).exp()) as f32;
                    let g = s.glide.get_or_insert(t);
                    let mut moved = false;
                    for i in 0..4 {
                        let d = t[i] - g[i];
                        if d.abs() < 0.5 {
                            g[i] = t[i];
                        } else {
                            g[i] += d * k;
                            moved = true;
                        }
                    }
                    s.dirty |= moved;
                }
                // one update per frame, however many mouse moves came in
                if s.dirty && s.out_t.is_none() {
                    s.dirty = false;
                    apply(s);
                }
                matches!(s.out_t, Some(t) if now - t > FADE_OUT_MS + 20.0)
            });
            if done == Some(true) {
                close_snip();
            }
            LRESULT(0)
        }
        WM_MOUSEMOVE => {
            let p = lp_point(lp);
            with_snip(|s| {
                if s.out_t.is_some() {
                    return;
                }
                // Space held while dragging moves the whole selection
                if let (Some(d), true) = (s.down, GetKeyState(VK_SPACE.0 as i32) < 0) {
                    s.down = Some(POINT { x: d.x + p.x - s.cursor.x, y: d.y + p.y - s.cursor.y });
                }
                s.cursor = p;
                if let Some(d) = s.down {
                    if (p.x - d.x).abs() > 3 || (p.y - d.y).abs() > 3 || s.sel.is_some() {
                        // the dragged corner snaps to window edges close by
                        s.sel = Some(norm(d, snap(&s.wins, p, 8)));
                    }
                } else {
                    s.hover = s.wins.iter().find(|r| inside(r, p)).copied();
                    if s.hover.is_none() {
                        s.glide = None;
                    }
                }
                s.dirty = true;
            });
            LRESULT(0)
        }
        WM_LBUTTONDOWN => {
            let p = lp_point(lp);
            SetCapture(hwnd);
            with_snip(|s| {
                s.down = Some(p);
                s.sel = None;
                apply(s);
            });
            LRESULT(0)
        }
        WM_LBUTTONUP => {
            let p = lp_point(lp);
            // a drag keeps what was dragged; a click keeps the window under it (or that screen)
            let keep = SNIP.with(|s| {
                let b = s.borrow();
                let s = b.as_ref()?;
                if let Some(r) = s.sel {
                    return Some(r);
                }
                s.down?;
                s.wins.iter().find(|r| inside(r, p)).copied().or_else(|| {
                    crate::util::monitors().iter().map(|m| RECT { left: m.full.l - s.vx, top: m.full.t - s.vy, right: m.full.r - s.vx, bottom: m.full.b - s.vy }).find(|r| inside(r, p))
                })
            });
            finish(keep);
            LRESULT(0)
        }
        WM_RBUTTONUP => {
            finish(None);
            LRESULT(0)
        }
        WM_KEYDOWN => {
            if wp.0 as u16 == VK_ESCAPE.0 {
                finish(None);
            } else if wp.0 as u16 == VK_RETURN.0 {
                let r = SNIP.with(|s| s.borrow().as_ref().and_then(|s| s.sel));
                finish(r);
            }
            LRESULT(0)
        }
        WM_ACTIVATE if wp.0 & 0xffff == 0 => {
            // something else took over (Alt+Tab, a notification): give up
            finish(None);
            LRESULT(0)
        }
        WM_SETCURSOR => {
            SetCursor(LoadCursorW(None, IDC_CROSS).ok());
            LRESULT(1)
        }
        _ => DefWindowProcW(hwnd, msg, wp, lp),
    }
}
