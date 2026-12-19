//! Flick: flick a window by its title bar and it knows what you meant.
//!
//!   * flick toward another monitor -> flies over and goes fullscreen there
//!   * flick up                     -> flies up, hits the top edge, goes fullscreen
//!   * flick down                   -> flies down, hits the bottom edge, minimizes
//!
//! The animation never resizes the real window frame by frame. Instead a topmost overlay
//! shows a live DWM thumbnail of the window and only the overlay is moved/scaled (on the
//! GPU, paced to the display's vsync). The real window is parked out of sight meanwhile and
//! put into its final state once, at the end.
use std::collections::VecDeque;
use std::ffi::c_void;
use std::mem::{size_of, zeroed};
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::Mutex;

use windows::core::w;
use windows::Win32::Foundation::*;
use windows::Win32::Graphics::Dwm::*;
use windows::Win32::UI::Input::KeyboardAndMouse::{GetAsyncKeyState, VK_LBUTTON, VK_RBUTTON};
use windows::Win32::UI::WindowsAndMessaging::*;

use crate::config::Cfg;
use crate::util::*;

pub static ENABLED: AtomicBool = AtomicBool::new(true);

pub unsafe extern "system" fn overlay_proc(hwnd: HWND, msg: u32, wp: WPARAM, lp: LPARAM) -> LRESULT {
    match msg {
        WM_NCHITTEST => LRESULT(-1), // HTTRANSPARENT: clicks fall through
        WM_ERASEBKGND => LRESULT(1),
        _ => DefWindowProcW(hwnd, msg, wp, lp),
    }
}

/// The best monitor the flick points at (other than m0), if any is within the cone.
fn pick_target(mons: &[Mon], m0: usize, vx: f64, vy: f64, cone: f64) -> Option<usize> {
    let sp = (vx * vx + vy * vy).sqrt();
    let (ux, uy) = (vx / sp, vy / sp);
    let c0 = &mons[m0].full;
    let (cx, cy) = ((c0.l + c0.r) as f64 / 2.0, (c0.t + c0.b) as f64 / 2.0);
    let mut best = None;
    let mut best_cos = cone;
    for (i, m) in mons.iter().enumerate() {
        if i == m0 {
            continue;
        }
        let dx = (m.full.l + m.full.r) as f64 / 2.0 - cx;
        let dy = (m.full.t + m.full.b) as f64 / 2.0 - cy;
        let dist = (dx * dx + dy * dy).sqrt();
        if dist == 0.0 {
            continue;
        }
        let c = (dx * ux + dy * uy) / dist;
        if c >= best_cos {
            best = Some(i);
            best_cos = c;
        }
    }
    best
}

// ============================================================================
//  Parking the real window (so only the overlay is seen), with a safety net
// ============================================================================
static PARKED: Mutex<Vec<(isize, R, isize)>> = Mutex::new(Vec::new());

unsafe fn hide_real(hwnd: HWND, orig: R, alpha_mode: bool) {
    let mut ex = 0isize;
    if alpha_mode {
        ex = GetWindowLongPtrW(hwnd, GWL_EXSTYLE);
        SetWindowLongPtrW(hwnd, GWL_EXSTYLE, ex | WS_EX_LAYERED.0 as isize);
        let _ = SetLayeredWindowAttributes(hwnd, COLORREF(0), 0, LWA_ALPHA);
    } else {
        let _ = SetWindowPos(
            hwnd,
            None,
            -32000,
            -32000,
            0,
            0,
            SWP_NOSIZE | SWP_NOZORDER | SWP_NOACTIVATE,
        );
    }
    if let Ok(mut p) = PARKED.lock() {
        p.push((hwnd.0 as isize, orig, if alpha_mode { ex } else { -1 }));
    }
}

fn take_parked(hwnd: HWND) -> Option<(isize, R, isize)> {
    PARKED.lock().ok().and_then(|mut p| {
        let i = p.iter().position(|e| e.0 == hwnd.0 as isize)?;
        Some(p.remove(i))
    })
}

/// Undo `hide_real`, putting the window back where it was (used for recovery).
unsafe fn unhide_real(hwnd: HWND) {
    if let Some((_, orig, ex)) = take_parked(hwnd) {
        if ex >= 0 {
            let _ = SetLayeredWindowAttributes(hwnd, COLORREF(0), 255, LWA_ALPHA);
            SetWindowLongPtrW(hwnd, GWL_EXSTYLE, ex);
        } else {
            let _ = SetWindowPos(
                hwnd,
                None,
                orig.l,
                orig.t,
                0,
                0,
                SWP_NOSIZE | SWP_NOZORDER | SWP_NOACTIVATE,
            );
        }
    }
}

/// After `place_final` the window already sits where it belongs: only undo the hiding.
unsafe fn unhide_real_keep_pos(hwnd: HWND) {
    if let Some((_, _, ex)) = take_parked(hwnd) {
        if ex >= 0 {
            let _ = SetLayeredWindowAttributes(hwnd, COLORREF(0), 255, LWA_ALPHA);
            SetWindowLongPtrW(hwnd, GWL_EXSTYLE, ex);
        }
    }
}

pub fn restore_all_parked() {
    let all: Vec<isize> = PARKED.lock().map(|p| p.iter().map(|e| e.0).collect()).unwrap_or_default();
    for h in all {
        unsafe { unhide_real(HWND(h as *mut c_void)) };
    }
}

/// Put the (hidden) window into its final state in one call. `restore` is the rect (screen
/// coordinates) it should come back to when un-maximized/restored.
unsafe fn place_final(hwnd: HWND, show_cmd: SHOW_WINDOW_CMD, restore: R) {
    let mut wp: WINDOWPLACEMENT = zeroed();
    wp.length = size_of::<WINDOWPLACEMENT>() as u32;
    if GetWindowPlacement(hwnd, &mut wp).is_err() {
        let _ = ShowWindow(hwnd, show_cmd);
        return;
    }
    // rcNormalPosition is in "workspace" coordinates: learn the offset from where it is now.
    let mut cur = RECT::default();
    let _ = GetWindowRect(hwnd, &mut cur);
    let (ox, oy) = (wp.rcNormalPosition.left - cur.left, wp.rcNormalPosition.top - cur.top);
    wp.rcNormalPosition = RECT {
        left: restore.l + ox,
        top: restore.t + oy,
        right: restore.r + ox,
        bottom: restore.b + oy,
    };
    wp.showCmd = show_cmd.0 as u32;
    wp.flags = WPF_ASYNCWINDOWPLACEMENT;
    let _ = SetWindowPlacement(hwnd, &wp);
}

// ============================================================================
//  Drag tracking and flights
// ============================================================================
struct Drag {
    hwnd: HWND,
    sx: i32,
    sy: i32,
    origin: (i32, i32),
    start_vr: R, // visible frame when the drag began (decides which monitor the flick starts from)
    moved: bool,
    samples: VecDeque<(f64, i32, i32)>,
}

#[derive(Clone, Copy, PartialEq)]
enum Kind {
    Move,
    Bump,
    BumpDown,
}

#[derive(Clone, Copy, PartialEq)]
enum Phase {
    Prep,
    Fly,
    Suck,
    Settle,
}

struct Flight {
    hwnd: HWND,
    kind: Kind,
    target: usize,
    speed: f64,
    phase: Phase,
    start_at: f64,
    size0: (i32, i32),
    // set when the flight actually starts
    wr: R,
    vr: R,
    s: R,
    e: R,
    restore: R,
    scale: bool,
    can_max: bool,
    t0: f64,
    ms: f64,
    suck_to: (f64, f64),
    overlay: HWND,
    thumb: isize,
    src: RECT,
    frames_left: i32,
}

pub struct App {
    cfg: Cfg,
    was_down: bool,
    drag: Option<Drag>,
    flight: Option<Flight>,
    inst: HINSTANCE,
    swap: bool,
}

const SKIP_CLASSES: [&str; 14] = [
    "AWMEzEdit",
    "AWMSnip",
    "AWMGallery",
    "AWMEzView",
    "Progman",
    "WorkerW",
    "Shell_TrayWnd",
    "Shell_SecondaryTrayWnd",
    "FlickOverlay",
    "AWMTaskbar",
    "AWMTip",
    "AWMCard",
    "AWMSubmenu",
    "AWMTray",
];

unsafe fn is_caption(hwnd: HWND, x: i32, y: i32) -> bool {
    let lp = (((y & 0xFFFF) << 16) | (x & 0xFFFF)) as isize;
    let mut res = 0usize;
    let ok = SendMessageTimeoutW(
        hwnd,
        WM_NCHITTEST,
        WPARAM(0),
        LPARAM(lp),
        SMTO_ABORTIFHUNG,
        50,
        Some(&mut res),
    );
    ok.0 != 0 && res as u32 == 2 // HTCAPTION
}

impl App {
    pub fn new(cfg: Cfg, inst: HINSTANCE) -> App {
        let swap = unsafe { GetSystemMetrics(SM_SWAPBUTTON) != 0 };
        App { cfg, was_down: false, drag: None, flight: None, inst, swap }
    }

    fn lbutton_down(&self) -> bool {
        let vk = if self.swap { VK_RBUTTON } else { VK_LBUTTON };
        unsafe { GetAsyncKeyState(vk.0 as i32) < 0 }
    }

    /// One iteration of the main loop. Returns true while a flight is running
    /// (the caller then paces itself to the display instead of sleeping).
    pub fn step(&mut self) -> bool {
        if self.flight.is_some() {
            self.step_flight();
            return self.flight.is_some();
        }
        let down = self.lbutton_down();
        let enabled = ENABLED.load(Ordering::Relaxed) && !crate::util::awm_off();
        if self.drag.is_none() && down && !self.was_down && enabled {
            self.begin_drag();
        } else if self.drag.is_some() {
            self.track_drag(down);
        }
        self.was_down = down;
        false
    }

    pub fn polling_wait_ms(&self) -> u32 {
        if self.drag.is_some() {
            3
        } else {
            10
        }
    }

    fn begin_drag(&mut self) {
        unsafe {
            let mut pt = POINT::default();
            if GetCursorPos(&mut pt).is_err() {
                return;
            }
            let under = WindowFromPoint(pt);
            if under.0.is_null() {
                return;
            }
            let hwnd = GetAncestor(under, GA_ROOT);
            if hwnd.0.is_null() || !IsWindowVisible(hwnd).as_bool() {
                return;
            }
            if SKIP_CLASSES.contains(&class_name(hwnd).as_str()) {
                return;
            }
            if !is_caption(hwnd, pt.x, pt.y) {
                return;
            }
            let Some((wr, start_vr)) = get_rects(hwnd) else { return };
            let mut samples = VecDeque::new();
            samples.push_back((now_ms(), pt.x, pt.y));
            self.drag = Some(Drag {
                hwnd,
                sx: pt.x,
                sy: pt.y,
                origin: (wr.l, wr.t),
                start_vr,
                moved: false,
                samples,
            });
        }
    }

    fn track_drag(&mut self, down: bool) {
        let now = now_ms();
        let Some(d) = self.drag.as_mut() else { return };
        unsafe {
            if !IsWindow(Some(d.hwnd)).as_bool() {
                self.drag = None;
                return;
            }
            let mut pt = POINT::default();
            if GetCursorPos(&mut pt).is_ok() {
                d.samples.push_back((now, pt.x, pt.y));
                while d.samples.len() > 2 && now - d.samples[0].0 > 250.0 {
                    d.samples.pop_front();
                }
                if (pt.x - d.sx).abs() + (pt.y - d.sy).abs() > 8 {
                    d.moved = true;
                }
            }
        }
        if !down {
            let d = self.drag.take().unwrap();
            if d.moved {
                self.try_flick(d, now);
            }
        }
    }

    /// On release: was it a flick, and what did it mean?
    fn try_flick(&mut self, d: Drag, now: f64) {
        let cfg = self.cfg.clone();
        let last = *d.samples.back().unwrap();
        let first = d
            .samples
            .iter()
            .find(|s| now - s.0 <= cfg.vel_window_ms)
            .copied()
            .unwrap_or(last);
        let dt = (last.0 - first.0) / 1000.0;
        if dt < 0.02 {
            return;
        }
        let mut vx = (last.1 - first.1) as f64 / dt;
        let mut vy = (last.2 - first.2) as f64 / dt;
        let mut sp = (vx * vx + vy * vy).sqrt();
        log(&format!("release speed={sp:.0} vx={vx:.0} vy={vy:.0}"));
        if sp < cfg.min_speed {
            return;
        }
        if sp > cfg.max_speed {
            let k = cfg.max_speed / sp;
            vx *= k;
            vy *= k;
            sp = cfg.max_speed;
        }
        unsafe {
            if IsZoomed(d.hwnd).as_bool() || IsIconic(d.hwnd).as_bool() {
                return;
            }
            let Some((wr, vr)) = get_rects(d.hwnd) else { return };
            if (wr.l - d.origin.0).abs() + (wr.t - d.origin.1).abs() < 12 {
                return; // the window never really moved
            }
            let mons = monitors();
            if mons.is_empty() {
                return;
            }
            // The monitor the window was grabbed on decides where a flick points; the window
            // may already have crossed to the other monitor by the time it is released.
            let m_start = best_monitor(&mons, d.start_vr);
            let m0 = best_monitor(&mons, vr);
            // ...but where the flick motion itself began matters most: after carrying a window
            // over to monitor 2, a flick back toward monitor 1 starts on monitor 2.
            let m_flick = {
                let p = (first.1, first.2);
                best_monitor(&mons, R { l: p.0, t: p.1, r: p.0 + 1, b: p.1 + 1 })
            };
            let picked = pick_target(&mons, m_flick, vx, vy, cfg.cone_cos)
                .or_else(|| if m_start != m_flick { pick_target(&mons, m_start, vx, vy, cfg.cone_cos) } else { None });
            let (kind, target) = if let Some(m1) = picked {
                (Kind::Move, m1)
            } else if cfg.up_fullscreen && -vy / sp >= cfg.cone_cos {
                (Kind::Bump, m0)
            } else if cfg.down_minimize && vy / sp >= cfg.cone_cos {
                (Kind::BumpDown, m0)
            } else {
                return; // a fast drag, but not pointing anywhere
            };
            log(&format!("flick kind={} target={target}", kind as i32));
            self.flight = Some(Flight {
                hwnd: d.hwnd,
                kind,
                target,
                speed: sp,
                phase: Phase::Prep,
                start_at: now + 25.0,
                size0: (vr.w(), vr.h()),
                wr: R::default(),
                vr: R::default(),
                s: R::default(),
                e: R::default(),
                restore: R::default(),
                scale: false,
                can_max: false,
                t0: 0.0,
                ms: 0.0,
                suck_to: (0.0, 0.0),
                overlay: HWND::default(),
                thumb: 0,
                src: RECT::default(),
                frames_left: 0,
            });
        }
    }

    pub fn abort_flight(&mut self) {
        if let Some(f) = self.flight.take() {
            unsafe { Self::cleanup(&f) };
        }
    }

    unsafe fn cleanup(f: &Flight) {
        unhide_real(f.hwnd);
        if f.thumb != 0 {
            let _ = DwmUnregisterThumbnail(f.thumb);
        }
        if !f.overlay.0.is_null() {
            let _ = DestroyWindow(f.overlay);
        }
    }

    /// Prep ends: measure, build the overlay, hide the real window.
    unsafe fn start_flight(&mut self) -> bool {
        let cfg = self.cfg.clone();
        let inst = self.inst;
        let Some(f) = self.flight.as_mut() else { return false };
        let hwnd = f.hwnd;
        if !IsWindow(Some(hwnd)).as_bool() || IsZoomed(hwnd).as_bool() || IsIconic(hwnd).as_bool() {
            return false; // the system snapped/maximized it on release: leave it alone
        }
        let Some((wr, vr)) = get_rects(hwnd) else { return false };
        if (vr.w(), vr.h()) != f.size0 {
            return false;
        }
        let mons = monitors();
        let Some(mon) = mons.get(f.target).copied() else { return false };
        let work = mon.work;
        let style = GetWindowLongPtrW(hwnd, GWL_STYLE) as u32;
        f.can_max = style & WS_MAXIMIZEBOX.0 != 0;
        f.scale = f.can_max && f.kind != Kind::BumpDown;
        f.wr = wr;
        f.vr = vr;
        f.s = vr;
        let (vw, vh) = (vr.w(), vr.h());
        let (il, it) = (vr.l - wr.l, vr.t - wr.t);

        // where the window itself (not just its visible part) ends up
        let (cx, cy);
        match f.kind {
            Kind::Move => {
                cx = clamp_span((work.l + work.r - vw) / 2, vw, work.l, work.r);
                cy = clamp_span((work.t + work.b - vh) / 2, vh, work.t, work.b);
            }
            Kind::Bump => {
                cx = clamp_span(vr.l, vw, work.l, work.r);
                cy = work.t;
            }
            Kind::BumpDown => {
                cx = clamp_span(vr.l, vw, work.l, work.r);
                cy = clamp_span(work.b - vh, vh, work.t, work.b);
            }
        }
        let fly_rect = R { l: cx, t: cy, r: cx + vw, b: cy + vh };
        f.e = if f.scale { work } else { fly_rect };
        // restore rect (window-rect coordinates) for "un-fullscreen" / un-minimize
        let rest_vis = if f.kind == Kind::Bump { vr } else { fly_rect };
        f.restore = R {
            l: rest_vis.l - il,
            t: rest_vis.t - it,
            r: rest_vis.l - il + wr.w(),
            b: rest_vis.t - it + wr.h(),
        };
        f.suck_to = ((mon.full.l + mon.full.r) as f64 / 2.0, mon.full.b as f64 + 10.0);

        // flight time follows the flick's speed
        let dist = (((f.e.l - f.s.l) as f64).powi(2) + ((f.e.t - f.s.t) as f64).powi(2))
            .sqrt()
            .max(((f.e.w() - f.s.w()) as f64).abs())
            .max(((f.e.h() - f.s.h()) as f64).abs());
        let v = (f.speed * cfg.fly_gain).max(cfg.fly_min).min(cfg.fly_max);
        let mut ms = (dist / v * 1000.0).max(40.0);
        if f.scale {
            ms = ms.max(cfg.scale_min_ms).min(cfg.scale_max_ms);
        }
        f.ms = ms * cfg.slow;

        // overlay showing a live thumbnail of the window
        let ov = CreateWindowExW(
            WS_EX_TOPMOST | WS_EX_TOOLWINDOW | WS_EX_NOACTIVATE | WS_EX_TRANSPARENT,
            w!("FlickOverlay"),
            w!(""),
            WS_POPUP,
            vr.l,
            vr.t,
            vw,
            vh,
            None,
            None,
            Some(inst),
            None,
        );
        let Ok(ov) = ov else { return false };
        let Ok(thumb) = DwmRegisterThumbnail(ov, hwnd) else {
            let _ = DestroyWindow(ov);
            return false;
        };
        f.overlay = ov;
        f.thumb = thumb;
        f.src = RECT { left: il, top: it, right: il + vw, bottom: it + vh };
        Self::update_thumb(f.thumb, f.src, vw, vh, 255);
        let _ = SetWindowPos(
            ov,
            Some(HWND_TOPMOST),
            vr.l,
            vr.t,
            vw,
            vh,
            SWP_NOACTIVATE | SWP_SHOWWINDOW,
        );
        // let DWM draw the overlay on top of the window before the window is hidden
        let _ = DwmFlush();
        let _ = DwmFlush();
        hide_real(hwnd, wr, cfg.hide_alpha);
        f.t0 = now_ms();
        f.phase = Phase::Fly;
        true
    }

    unsafe fn update_thumb(thumb: isize, src: RECT, w: i32, h: i32, opacity: u8) {
        let props = DWM_THUMBNAIL_PROPERTIES {
            dwFlags: DWM_TNP_RECTDESTINATION
                | DWM_TNP_RECTSOURCE
                | DWM_TNP_VISIBLE
                | DWM_TNP_OPACITY
                | DWM_TNP_SOURCECLIENTAREAONLY,
            rcDestination: RECT { left: 0, top: 0, right: w, bottom: h },
            rcSource: src,
            opacity,
            fVisible: TRUE,
            fSourceClientAreaOnly: FALSE,
        };
        let _ = DwmUpdateThumbnailProperties(thumb, &props);
    }

    unsafe fn set_overlay_rect(f: &Flight, l: f64, t: f64, r: f64, b: f64, opacity: u8) {
        let (l, t, r, b) = (l.round() as i32, t.round() as i32, r.round() as i32, b.round() as i32);
        let (w, h) = ((r - l).max(1), (b - t).max(1));
        let _ = SetWindowPos(
            f.overlay,
            None,
            l,
            t,
            w,
            h,
            SWP_NOACTIVATE | SWP_NOZORDER | SWP_NOOWNERZORDER,
        );
        Self::update_thumb(f.thumb, f.src, w, h, opacity);
    }

    fn step_flight(&mut self) {
        unsafe {
            let _ = DwmFlush(); // pace to the display
            let now = now_ms();
            let slow = self.cfg.slow;
            let phase = self.flight.as_ref().unwrap().phase;

            if phase == Phase::Prep {
                if now < self.flight.as_ref().unwrap().start_at {
                    return;
                }
                if !self.start_flight() {
                    self.abort_flight();
                }
                return;
            }

            let f = self.flight.as_mut().unwrap();
            if !IsWindow(Some(f.hwnd)).as_bool() || now - f.t0 > 5000.0 {
                self.abort_flight();
                return;
            }
            match f.phase {
                Phase::Fly => {
                    let t = ((now - f.t0) / f.ms).min(1.0);
                    // starts at the flick's speed and eases into the landing;
                    // the downward flick keeps its speed so it hits the edge hard
                    let p = if f.kind == Kind::BumpDown { t } else { 1.0 - (1.0 - t).powi(2) };
                    Self::set_overlay_rect(
                        f,
                        lerp(f.s.l as f64, f.e.l as f64, p),
                        lerp(f.s.t as f64, f.e.t as f64, p),
                        lerp(f.s.r as f64, f.e.r as f64, p),
                        lerp(f.s.b as f64, f.e.b as f64, p),
                        255,
                    );
                    if t >= 1.0 {
                        if f.kind == Kind::BumpDown {
                            f.phase = Phase::Suck;
                            f.t0 = now;
                            f.ms = 130.0 * slow;
                        } else {
                            Self::land(f);
                            f.phase = Phase::Settle;
                            f.frames_left = 6;
                        }
                    }
                }
                Phase::Suck => {
                    // minimize: shrink and fade toward the taskbar edge
                    let t = ((now - f.t0) / f.ms).min(1.0);
                    let p = t * t;
                    let (cx, cy) = f.suck_to;
                    let sc = lerp(1.0, 0.2, p);
                    let (w, h) = (f.e.w() as f64 * sc, f.e.h() as f64 * sc);
                    let (mx, my) = (
                        lerp((f.e.l + f.e.r) as f64 / 2.0, cx, p),
                        lerp((f.e.t + f.e.b) as f64 / 2.0, cy, p),
                    );
                    Self::set_overlay_rect(
                        f,
                        mx - w / 2.0,
                        my - h / 2.0,
                        mx + w / 2.0,
                        my + h / 2.0,
                        (255.0 * (1.0 - p)) as u8,
                    );
                    if t >= 1.0 {
                        Self::land(f);
                        f.phase = Phase::Settle;
                        f.frames_left = 2;
                    }
                }
                Phase::Settle => {
                    f.frames_left -= 1;
                    if f.frames_left <= 0 {
                        let f = self.flight.take().unwrap();
                        Self::cleanup(&f);
                    }
                }
                Phase::Prep => {}
            }
        }
    }

    /// The flight is over: put the real window into its final state (once).
    unsafe fn land(f: &Flight) {
        let hwnd = f.hwnd;
        match f.kind {
            Kind::BumpDown => {
                place_final(hwnd, SW_SHOWMINNOACTIVE, f.restore);
                unhide_real_keep_pos(hwnd);
            }
            _ if f.scale => {
                place_final(hwnd, SW_SHOWMAXIMIZED, f.restore);
                unhide_real_keep_pos(hwnd);
            }
            _ => {
                // not maximizable: just move it to where it flew to
                let (il, it) = (f.vr.l - f.wr.l, f.vr.t - f.wr.t);
                take_parked(hwnd);
                let _ = SetWindowPos(
                    hwnd,
                    None,
                    f.e.l - il,
                    f.e.t - it,
                    0,
                    0,
                    SWP_NOSIZE | SWP_NOZORDER | SWP_NOACTIVATE,
                );
            }
        }
    }
}
