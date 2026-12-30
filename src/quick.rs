//! Popups opened from the taskbar: network status, volume, the extended quick-settings panel
//! (pulled out by flicking the network/volume icons) and the hidden-tray-icons grid.
use std::cell::{Cell, RefCell};
use std::ffi::c_void;
use std::mem::zeroed;

use windows::core::w;
use windows::Win32::Foundation::*;
use windows::Win32::Graphics::Gdi::*;
use windows::Win32::UI::Input::KeyboardAndMouse::{ReleaseCapture, SetCapture};
use windows::Win32::UI::WindowsAndMessaging::*;

use crate::canvas::*;
use crate::media;
use crate::sysinfo;
use crate::taskbar::Edge;
use crate::traymirror::{self, TrayIcon};
use crate::util::*;

#[derive(Clone, Copy, PartialEq, Eq, Debug)]
pub enum Kind {
    Network,
    Volume,
    Panel,
    Overflow,
    Menu,
    Media,
    /// the USB drives plugged in, to eject
    Usb,
}

/// A row of the taskbar-styled context menu.
#[derive(Clone)]
pub struct MenuItem {
    pub id: usize,
    pub label: String,
    pub checked: bool,
    pub sep: bool,
    pub danger: bool,
    /// rows of a submenu that opens beside this row when it is hovered
    pub sub: Vec<MenuItem>,
}

impl MenuItem {
    pub fn new(id: usize, label: &str) -> Self {
        MenuItem { id, label: label.to_string(), checked: false, sep: false, danger: false, sub: Vec::new() }
    }
    pub fn sep() -> Self {
        MenuItem { id: 0, label: String::new(), checked: false, sep: true, danger: false, sub: Vec::new() }
    }
    pub fn checked(mut self, v: bool) -> Self {
        self.checked = v;
        self
    }
    pub fn danger(mut self) -> Self {
        self.danger = true;
        self
    }
    /// Hovering this row opens these rows beside it. Clicking one calls the menu's submenu
    /// handler (see [`open_menu_sub`]) and keeps both open, so several can be toggled in a row.
    pub fn with_sub(mut self, rows: Vec<MenuItem>) -> Self {
        self.sub = rows;
        self
    }
}

#[derive(Clone)]
enum Act {
    Menu(usize),
    Mute,
    Slider,
    Mic,
    Vpn,
    Uri(&'static str),
    MediaPrev,
    MediaToggle,
    MediaNext,
    /// switch shuffle on or off
    MediaShuffle,
    /// step repeat: off, the whole list, this track
    MediaRepeat,
    /// the cover and title: bring the player to the front
    OpenPlayer,
    Seek,
    Tray(isize, u32),
    /// switch to the sound output at this place in the list
    Output(usize),
    /// unfold or fold the list of sound outputs
    OutputMenu,
    /// eject the USB drive with this letter
    Eject(char),
    /// open the USB drive with this letter in Explorer
    Open(char),
    /// Wi-Fi on or off
    Wifi,
    /// the Wi-Fi network at this place in the list: join it, or leave it if it is the current one
    Join(usize),
}

struct Widget {
    r: R,
    act: Act,
}

struct Pop {
    hwnd: HWND,
    kind: Kind,
    scale: f64,
    back: Back,
    w: i32,
    h: i32,
    widgets: Vec<Widget>,
    slider: Option<R>,
    dragging: bool,
    hover: Option<usize>,
    last: Option<usize>, // the widget the highlight rests on until another is hovered
    icons: Vec<TrayIcon>,
    menu: Vec<MenuItem>,
    hov: [f32; 5], // the gliding hover highlight: l, t, r, b, opacity
    hov_t: f64,
    sv: f32,          // the volume the slider shows; eases towards the real one (-1 = not yet drawn)
    knob: f32,        // knob emphasis 0..1 (hover, dragging)
    drag_v: f32,      // the value under the pointer while dragging
    slider_hot: bool, // pointer is over the slider
    seek: Option<R>,  // the media position bar
    seeking: bool,
    seek_v: f32,
    // shuffle / repeat marks as drawn (0..1): they fade in and out instead of popping
    shuf_v: f32,
    rep_v: f32,
    rep1_v: f32,
    play_v: f32, // 1 = the pause bars show (playing), 0 = the play triangle
    f_big: isize,
    f_med: isize,
    f_small: isize,
}

thread_local! {
    static POP: RefCell<Option<Pop>> = const { RefCell::new(None) };
    static INST: Cell<isize> = const { Cell::new(0) };
    static CLOSED: Cell<(Kind, f64)> = const { Cell::new((Kind::Network, -1000.0)) };
    static MENU_CB: RefCell<Option<Box<dyn FnOnce(usize)>>> = const { RefCell::new(None) };
}

const BG: Col = c(32, 32, 32);
const CARD: Col = c(54, 54, 54);
const CARD_HOT: Col = c(70, 70, 70);
/// "on" state: the taskbar is monochrome, so active things are light grey/white, not coloured
const ON: Col = c(236, 236, 236);
const TEXT: Col = c(242, 242, 242);
const DIM: Col = c(158, 158, 158);
const BORDER: Col = c(74, 74, 74);
// VPN shield tints: muted, not neon
const VPN_ON: Col = c(108, 186, 128);
const VPN_OFF: Col = c(204, 108, 104);

// context-menu metrics (dip)
const MENU_ROW: f64 = 26.0;
const MENU_SEP: f64 = 7.0;
const MENU_PAD: f64 = 4.0;
const MENU_TEXT_L: f64 = 28.0;

pub fn init(inst: HINSTANCE) {
    unsafe {
        INST.with(|i| i.set(inst.0 as isize));
        let cls = WNDCLASSW {
            lpfnWndProc: Some(pop_proc),
            hInstance: inst,
            lpszClassName: w!("AWMPopup"),
            hCursor: LoadCursorW(None, IDC_ARROW).unwrap_or_default(),
            // dark, so a moment before the first paint never shows as a white flash
            hbrBackground: CreateSolidBrush(colorref(BG)),
            ..zeroed()
        };
        RegisterClassW(&cls);
    }
    register_sub(inst);
}

/// True if a popup of this kind was dismissed a moment ago (the click that dismissed it must
/// not immediately re-open it).
pub fn just_closed(kind: Kind) -> bool {
    let (k, t) = CLOSED.with(|c| c.get());
    k == kind && now_ms() - t < 250.0
}

/// The kind of popup that is open, if any.
pub fn open_kind() -> Option<Kind> {
    POP.with(|p| p.try_borrow().ok().and_then(|b| b.as_ref().map(|x| x.kind)))
}

/// A context menu is up (hover cards stay away meanwhile).
pub fn menu_open() -> bool {
    POP.with(|p| p.try_borrow().map(|b| b.as_ref().map(|x| x.kind == Kind::Menu).unwrap_or(false)).unwrap_or(false))
}

pub fn is_open() -> bool {
    POP.with(|p| p.try_borrow().map(|b| b.is_some()).unwrap_or(true))
}

pub fn close() {
    unsafe {
        let hwnd = POP.with(|p| p.try_borrow().ok().and_then(|b| b.as_ref().map(|x| x.hwnd)));
        if let Some(h) = hwnd {
            let _ = DestroyWindow(h);
        }
    }
}

/// The network menu's Wi-Fi list: how many networks it shows, and its rows' height (dip).
const WIFI_ROWS: i32 = 5;
const WIFI_ROW_H: i32 = 38;

/// The height (dip) the Wi-Fi list adds to the network menu: none on a PC without Wi-Fi.
fn wifi_list_h() -> i32 {
    if crate::sysinfo::net().wifi_present {
        46 + WIFI_ROWS * WIFI_ROW_H + 8
    } else {
        0
    }
}

thread_local! {
    /// the Wi-Fi switch as just set (Windows takes a moment to report it): (on, when)
    static WIFI_WANT: Cell<Option<(bool, f64)>> = const { Cell::new(None) };
    /// the switch's knob, gliding to its state
    static WIFI_KNOB: Cell<f32> = const { Cell::new(-1.0) };
}

/// Wi-Fi as the switch shows it: as just set for a few seconds (Windows takes a moment to
/// report the change), then as Windows has it.
fn wifi_shown_on(net: &crate::sysinfo::Net) -> bool {
    match WIFI_WANT.with(|w| w.get()) {
        Some((on, t)) if now_ms() - t < 4000.0 && on != net.wifi_on => on,
        _ => net.wifi_on,
    }
}

thread_local! {
    /// the volume menu's output dropdown: (open, how far it has unfolded 0..1)
    static VOL_DROP: Cell<(bool, f32)> = const { Cell::new((false, 0.0)) };
    /// the volume menu grows upwards (its bottom stays put) unless it hangs from a top bar
    static GROW_UP: Cell<bool> = const { Cell::new(true) };
}

const VOL_ROW: i32 = 34; // a row of the output list (dip)

/// The volume menu with its output dropdown unfolded `e` (0..1), in dip:
/// (list height now, slider row top, settings link top, height).
fn volume_layout(e: f32) -> (i32, i32, i32, i32) {
    let n = crate::sysinfo::outputs().len() as i32;
    if n == 0 {
        return (0, 16, 62, 104);
    }
    // the dropdown (12..40), the list under it, then the slider and the link
    let list = ((n * VOL_ROW + 4) as f32 * e).round() as i32;
    let slider = 46 + list;
    let link = slider + 52;
    (list, slider, link, link + 28 + 14)
}

/// The volume menu: unfold or fold its output list a step, and size the window to match
/// (it grows away from the bar). True while it is still moving.
unsafe fn volume_fit(p: &mut Pop) -> bool {
    let (open, mut e) = VOL_DROP.with(|v| v.get());
    let target = if open { 1.0 } else { 0.0 };
    let mut moving = false;
    if e != target {
        e += (target - e) * 0.3;
        if (target - e).abs() < 0.01 {
            e = target;
        } else {
            moving = true;
        }
        VOL_DROP.with(|v| v.set((open, e)));
    }
    resize_to(p, (volume_layout(e).3 as f64 * p.scale).round() as i32);
    moving
}

/// Make the popup `h` px tall, growing away from the bar.
unsafe fn resize_to(p: &mut Pop, h: i32) {
    if h != p.h {
        let mut wr = RECT::default();
        let _ = GetWindowRect(p.hwnd, &mut wr);
        let y = if GROW_UP.with(|u| u.get()) { wr.bottom - h } else { wr.top };
        p.back.free();
        p.back = Back::new(p.w, h);
        p.h = h;
        let _ = SetWindowPos(p.hwnd, None, wr.left, y, p.w, h, SWP_NOZORDER | SWP_NOACTIVATE);
    }
}

/// The USB menu's height (dip) for `n` drives (an empty menu says they are all ejected).
fn usb_h(n: usize) -> f32 {
    (52 + n.max(1) as i32 * USB_ROW + 40) as f32
}

const USB_ROW: i32 = 56;

thread_local! {
    /// the USB menu's height (dip), gliding to fit its drives
    static USB_H: Cell<f32> = const { Cell::new(0.0) };
}

/// The USB menu: glide its height to fit the drives. True while it is still moving.
unsafe fn usb_fit(p: &mut Pop) -> bool {
    let target = usb_h(sysinfo::net().drives.len());
    let mut h = USB_H.with(|v| v.get());
    let moving = (target - h).abs() > 0.5;
    h = if moving { h + (target - h) * 0.3 } else { target };
    USB_H.with(|v| v.set(h));
    resize_to(p, (h as f64 * p.scale).round() as i32);
    moving
}

fn size_dip(kind: Kind, n_icons: usize) -> (i32, i32) {
    match kind {
        Kind::Network => (320, if crate::sysinfo::vpn_installed() { 296 } else { 110 } + wifi_list_h()),
        Kind::Volume => (300, volume_layout(0.0).3),
        Kind::Panel => (332, 262),
        Kind::Menu => (0, 0),
        Kind::Media => (320, 200),
        Kind::Usb => (320, usb_h(crate::sysinfo::net().drives.len()) as i32),
        Kind::Overflow => {
            let cols = n_icons.clamp(1, 6) as i32;
            let rows = ((n_icons as i32) + cols - 1) / cols.max(1);
            (cols * 38 + 20, rows.max(1) * 38 + 20)
        }
    }
}

/// Open a popup next to `anchor` (screen coordinates) of a bar docked at `edge`.
pub unsafe fn open(kind: Kind, anchor: R, edge: Edge, scale: f64, icons: Vec<TrayIcon>) {
    close();
    if kind == Kind::Volume {
        crate::sysinfo::read_outputs();
        VOL_DROP.with(|v| v.set((false, 0.0)));
    }
    GROW_UP.with(|u| u.set(edge != Edge::Top));
    if kind == Kind::Usb {
        USB_H.with(|v| v.set(usb_h(sysinfo::net().drives.len())));
        if let Ok(mut g) = sysinfo::EJECT.lock() {
            *g = None;
        }
    }
    if kind == Kind::Network {
        crate::sysinfo::wifi_scan();
        WIFI_KNOB.with(|k| k.set(-1.0));
    }
    let inst = HINSTANCE(INST.with(|i| i.get()) as *mut c_void);
    let (wd, hd) = size_dip(kind, icons.len());
    let (w, h) = ((wd as f64 * scale) as i32, (hd as f64 * scale) as i32);
    let mons = monitors();
    let mon = mons.get(best_monitor(&mons, anchor)).map(|m| m.full).unwrap_or(R { l: 0, t: 0, r: 1920, b: 1080 });
    let gap = (8.0 * scale) as i32;
    // beside the whole bar (not over its second column), flying out from behind it
    let bar = crate::popfx::bar_rect_at(anchor).unwrap_or(anchor);
    let (mut x, mut y) = match edge {
        Edge::Left => (bar.r + gap, anchor.b - h),
        Edge::Right => (bar.l - gap - w, anchor.b - h),
        Edge::Top => (anchor.l, bar.b + gap),
        Edge::Bottom => (anchor.l, bar.t - gap - h),
    };
    let m = (6.0 * scale) as i32;
    x = x.clamp(mon.l + m, (mon.r - w - m).max(mon.l + m));
    y = y.clamp(mon.t + m, (mon.b - h - m).max(mon.t + m));
    let (sx, sy) = crate::popfx::tucked(edge, bar, x, y, w, h);
    let Ok(hwnd) = CreateWindowExW(
        WS_EX_TOOLWINDOW | WS_EX_TOPMOST | WS_EX_LAYERED,
        w!("AWMPopup"),
        w!("AWM popup"),
        WS_POPUP,
        sx,
        sy,
        w,
        h,
        None,
        None,
        Some(inst),
        None,
    ) else {
        return;
    };
    let px = |v: f64| (v * scale).round() as i32;
    let pop = Pop {
        hwnd,
        kind,
        scale,
        back: Back::new(w, h),
        w,
        h,
        widgets: Vec::new(),
        slider: None,
        dragging: false,
        hover: None,
        last: None,
        icons,
        menu: Vec::new(),
        hov: [0.0; 5],
        hov_t: 0.0,
        sv: -1.0,
        knob: 0.0,
        drag_v: 0.0,
        slider_hot: false,
        seek: None,
        seeking: false,
        seek_v: 0.0,
        shuf_v: -1.0,
        rep_v: -1.0,
        rep1_v: -1.0,
        play_v: -1.0,
        f_big: make_font(px(22.0), 600),
        f_med: make_font(px(15.0), 600),
        f_small: make_font(px(12.0), 400),
    };
    POP.with(|p| *p.borrow_mut() = Some(pop));
    crate::popfx::fly(hwnd, edge, bar, (sx, sy), (x, y));
    let _ = ShowWindow(hwnd, SW_SHOW);
    let _ = UpdateWindow(hwnd); // paint now, before the compositor shows an empty frame
    let _ = SetForegroundWindow(hwnd);
    SetTimer(Some(hwnd), 1, 250, None);
}

/// A context menu in the taskbar's style, opened at screen point `at`. `cb` receives the id of
/// the chosen row (it is dropped unused if the menu is dismissed).
pub unsafe fn open_menu(items: Vec<MenuItem>, at: (i32, i32), scale: f64, cb: Box<dyn FnOnce(usize)>) {
    close();
    // a hover card (title or preview) would sit in the way: it flies back while the menu is up
    crate::hovercard::hide_now();
    let inst = HINSTANCE(INST.with(|i| i.get()) as *mut c_void);
    let px = |v: f64| (v * scale).round() as i32;
    let f_med = make_font(px(13.0), 400);
    // width from the longest label
    let hdc = GetDC(None);
    let old = SelectObject(hdc, HFONT(f_med as *mut c_void).into());
    let mut widest = 0;
    for it in &items {
        let wt: Vec<u16> = it.label.encode_utf16().collect();
        let mut sz = SIZE::default();
        let _ = GetTextExtentPoint32W(hdc, &wt, &mut sz);
        widest = widest.max(sz.cx);
    }
    SelectObject(hdc, old);
    ReleaseDC(None, hdc);
    let arrow = if items.iter().any(|i| !i.sub.is_empty()) { px(18.0) } else { 0 };
    let w = (widest + arrow + px(MENU_TEXT_L + 12.0 + 8.0)).max(px(160.0));
    let h = px(MENU_PAD * 2.0) + items.iter().map(|i| if i.sep { px(MENU_SEP) } else { px(MENU_ROW) }).sum::<i32>();
    let mons = monitors();
    let probe = R { l: at.0, t: at.1, r: at.0 + 1, b: at.1 + 1 };
    let mon = mons.get(best_monitor(&mons, probe)).map(|m| m.full).unwrap_or(R { l: 0, t: 0, r: 1920, b: 1080 });
    let m = px(6.0);
    let x = if at.0 + w + m > mon.r { (at.0 - w).max(mon.l + m) } else { at.0 };
    let y = if at.1 + h + m > mon.b { (at.1 - h).max(mon.t + m) } else { at.1 };
    let Ok(hwnd) = CreateWindowExW(WS_EX_TOOLWINDOW | WS_EX_TOPMOST | WS_EX_LAYERED, w!("AWMPopup"), w!("AWM menu"), WS_POPUP, x, y, w, h, None, None, Some(inst), None)
    else {
        let _ = DeleteObject(HGDIOBJ(f_med as *mut c_void));
        return;
    };
    MENU_CB.with(|c| *c.borrow_mut() = Some(cb));
    let pop = Pop {
        hwnd,
        kind: Kind::Menu,
        scale,
        back: Back::new(w, h),
        w,
        h,
        widgets: Vec::new(),
        slider: None,
        dragging: false,
        hover: None,
        last: None,
        icons: Vec::new(),
        menu: items,
        hov: [0.0; 5],
        hov_t: 0.0,
        sv: -1.0,
        knob: 0.0,
        drag_v: 0.0,
        slider_hot: false,
        seek: None,
        seeking: false,
        seek_v: 0.0,
        shuf_v: -1.0,
        rep_v: -1.0,
        rep1_v: -1.0,
        play_v: -1.0,
        f_big: make_font(px(22.0), 600),
        f_med,
        f_small: make_font(px(12.0), 400),
    };
    POP.with(|p| *p.borrow_mut() = Some(pop));
    crate::popfx::bloom(hwnd, (x, y), ((at.0 - x) as f32, (at.1 - y) as f32));
    let _ = ShowWindow(hwnd, SW_SHOW);
    let _ = UpdateWindow(hwnd); // paint now, before the compositor shows an empty frame
    let _ = SetForegroundWindow(hwnd);
}

fn with_pop<T>(f: impl FnOnce(&mut Pop) -> T) -> Option<T> {
    POP.with(|p| p.try_borrow_mut().ok().and_then(|mut b| b.as_mut().map(f)))
}

// ============================================================================
//  Painting (also rebuilds the widget list used for hit testing)
// ============================================================================
unsafe fn paint(p: &mut Pop, hdc: HDC) {
    let s = p.scale as f32;
    let d = |v: f32| (v * s).round() as i32;
    let fit_busy = match p.kind {
        Kind::Volume => volume_fit(p),
        Kind::Usb => usb_fit(p),
        _ => false,
    };
    let cv = p.back.canvas();
    cv.fill(R { l: 0, t: 0, r: p.w, b: p.h }, BORDER);
    // rounded to match the window shape (popfx), with a 1px border following the curve
    cv.rrect(R { l: 1, t: 1, r: p.w - 1, b: p.h - 1 }, ((crate::popfx::RADIUS * p.scale) as f32 - 1.0).max(0.0), BG, 1.0);
    p.widgets.clear();
    p.slider = None;
    p.seek = None;
    let net = sysinfo::net();
    let audio = sysinfo::audio();
    let dc = p.back.dc;
    let pad = d(16.0);
    let hover = p.hover;

    // helpers ---------------------------------------------------------------
    // (the hover highlight is one overlay that glides between widgets, drawn at the end)
    let is_hot = |_idx: usize| false;
    let now = now_ms();
    let dt = if p.hov_t == 0.0 { 16.0 } else { (now - p.hov_t).clamp(0.0, 50.0) } as f32;
    p.hov_t = now;
    let k = |tau: f32| 1.0 - (-dt / tau).exp();
    let mut busy = fit_busy;
    // the slider knob glides to the volume (closely behind the pointer while dragging)
    let target_v = if p.dragging { p.drag_v } else if audio.muted { 0.0 } else { audio.vol };
    if p.sv < 0.0 {
        p.sv = target_v;
    } else {
        p.sv += (target_v - p.sv) * k(if p.dragging { 28.0 } else { 70.0 });
        if (target_v - p.sv).abs() < 0.0015 {
            p.sv = target_v;
        } else {
            busy = true;
        }
    }
    let knob_t = 0.0; // the knob keeps one look (no change on hover or drag)
    p.knob += (knob_t - p.knob) * k(60.0);
    if (knob_t - p.knob).abs() < 0.01 {
        p.knob = knob_t;
    } else {
        busy = true;
    }
    let (sv, knob) = (p.sv, p.knob);
    let shown_pct = ((if p.dragging { p.drag_v } else { audio.vol }) * 100.0).round() as i32;

    match p.kind {
        Kind::Media => {
            // cover, title, artist and app; the position bar; previous / play-pause / next
            let m = media::snap();
            let cs = d(76.0);
            let cov = R { l: pad, t: pad, r: pad + cs, b: pad + cs };
            match media::cover().filter(|_| m.active) {
                Some(px) => media::draw_cover(&cv, &px, m.cover_ver, cov.l, cov.t, cs, 8.0 * s, 1.0),
                None => {
                    cv.rrect(cov, 8.0 * s, CARD, 1.0);
                    media::glyph_note(&cv, ((cov.l + cov.r) / 2) as f32, ((cov.t + cov.b) / 2) as f32, cs as f32 * 0.55, DIM);
                }
            }
            let tx = cov.r + d(14.0);
            let flags = DT_LEFT | DT_VCENTER | DT_SINGLELINE | DT_END_ELLIPSIS;
            let title = if !m.active {
                "Nothing playing".to_string()
            } else if m.title.is_empty() {
                "Unknown title".to_string()
            } else {
                m.title.clone()
            };
            text(dc, p.f_med, &title, R { l: tx, t: cov.t + d(4.0), r: p.w - pad, b: cov.t + d(28.0) }, TEXT, flags);
            text(dc, p.f_small, &m.artist, R { l: tx, t: cov.t + d(28.0), r: p.w - pad, b: cov.t + d(48.0) }, DIM, flags);
            text(dc, p.f_small, &m.app, R { l: tx, t: cov.t + d(50.0), r: p.w - pad, b: cov.t + d(70.0) }, c(112, 112, 112), flags);
            // the cover and title together are one button: it brings the player to the front
            if m.active && !m.app_id.is_empty() {
                p.widgets.push(Widget { r: R { l: cov.l - d(6.0), t: cov.t - d(6.0), r: p.w - pad + d(6.0), b: cov.b + d(6.0) }, act: Act::OpenPlayer });
            }

            // position
            let (pos, len) = media::position();
            let shown = if p.seeking { p.seek_v as f64 * len } else { pos };
            let prow = R { l: pad, t: cov.b + d(10.0), r: p.w - pad, b: cov.b + d(34.0) };
            let tw = d(44.0);
            let tflags = DT_VCENTER | DT_SINGLELINE;
            text(dc, p.f_small, &media::fmt_time(shown), R { l: prow.l, t: prow.t, r: prow.l + tw, b: prow.b }, DIM, tflags | DT_LEFT);
            let total = if len > 0.0 { media::fmt_time(len) } else { "--:--".to_string() };
            text(dc, p.f_small, &total, R { l: prow.r - tw, t: prow.t, r: prow.r, b: prow.b }, DIM, tflags | DT_RIGHT);
            let track = R { l: prow.l + tw, t: prow.t, r: prow.r - tw, b: prow.b };
            let cy = (track.t + track.b) as f32 / 2.0;
            let (l, r) = (track.l as f32 + 6.0 * s, track.r as f32 - 6.0 * s);
            cv.line(l, cy, r, cy, 4.0 * s, c(66, 66, 66), 1.0);
            if len > 0.0 {
                let x = l + (r - l) * (shown / len).clamp(0.0, 1.0) as f32;
                if x > l + 0.5 {
                    cv.line(l, cy, x, cy, 4.0 * s, ON, 1.0);
                }
                cv.disc(x, cy, 5.5 * s, ON, 1.0);
                p.seek = Some(track);
                p.widgets.push(Widget { r: track, act: Act::Seek });
            }

            // controls
            let ccy = prow.b + d(32.0);
            let mid = p.w / 2;
            let bs = d(44.0);
            for (i, act) in [(-1, Act::MediaPrev), (0, Act::MediaToggle), (1, Act::MediaNext)] {
                let cx = mid + i * d(66.0);
                let br = R { l: cx - bs / 2, t: ccy - bs / 2, r: cx + bs / 2, b: ccy + bs / 2 };
                let enabled = m.active
                    && match act {
                        Act::MediaPrev => m.can_prev,
                        Act::MediaNext => m.can_next,
                        _ => true,
                    };
                let col = if enabled { TEXT } else { c(90, 90, 90) };
                let (fx, fy) = (cx as f32, ccy as f32);
                match act {
                    Act::MediaToggle => {
                        // a rounded square like the other buttons; play and pause cross-fade
                        cv.rrect(br, d(6.0) as f32, if enabled { ON } else { CARD }, 1.0);
                        let g = if enabled { BG } else { c(90, 90, 90) };
                        let t = if m.playing { 1.0 } else { 0.0 };
                        if p.play_v < 0.0 {
                            p.play_v = t;
                        } else {
                            p.play_v += (t - p.play_v) * k(35.0);
                            if (t - p.play_v).abs() < 0.01 {
                                p.play_v = t;
                            } else {
                                busy = true;
                            }
                        }
                        let v = p.play_v;
                        if v > 0.0 {
                            media::glyph_pause_a(&cv, fx, fy, 20.0 * s * (0.8 + 0.2 * v), g, v);
                        }
                        if v < 1.0 {
                            media::glyph_play_a(&cv, fx + 1.5 * s, fy, 22.0 * s * (1.0 - 0.2 * v), g, 1.0 - v);
                        }
                    }
                    Act::MediaPrev => media::glyph_skip(&cv, fx, fy, 20.0 * s, -1.0, col),
                    _ => media::glyph_skip(&cv, fx, fy, 20.0 * s, 1.0, col),
                }
                if enabled {
                    p.widgets.push(Widget { r: br, act });
                }
            }

            // shuffle (far left) and repeat (far right). Off: the plain white glyph; on: a soft
            // round backing and a dot under it, fading in and out. Grey only when the player
            // doesn't let them be switched.
            let can_shuf = m.active && m.can_shuffle;
            let can_rep = m.active && m.can_repeat;
            let targets = [
                (if can_shuf && m.shuffle { 1.0 } else { 0.0 }),
                (if can_rep && m.repeat != 0 { 1.0 } else { 0.0 }),
                (if can_rep && m.repeat == 1 { 1.0 } else { 0.0 }),
            ];
            for (v, t) in [&mut p.shuf_v, &mut p.rep_v, &mut p.rep1_v].into_iter().zip(targets) {
                if *v < 0.0 {
                    *v = t; // first frame: no fade
                } else {
                    *v += (t - *v) * k(60.0);
                    if (t - *v).abs() < 0.01 {
                        *v = t;
                    } else {
                        busy = true;
                    }
                }
            }
            let sb = d(36.0);
            for (dx, act, on, can) in [(-124.0, Act::MediaShuffle, p.shuf_v, can_shuf), (124.0, Act::MediaRepeat, p.rep_v, can_rep)] {
                let cx = mid + d(dx);
                let br = R { l: cx - sb / 2, t: ccy - sb / 2, r: cx + sb / 2, b: ccy + sb / 2 };
                let (fx, fy) = (cx as f32, ccy as f32);
                let col = if can { TEXT } else { c(90, 90, 90) };
                if on > 0.0 {
                    cv.rrect(br, d(6.0) as f32, CARD, on);
                    cv.disc(fx, fy + 12.5 * s, 1.8 * s, ON, on);
                }
                let gy = fy - 1.5 * s * on; // nudged up a little while the dot shows
                match act {
                    Act::MediaShuffle => media::glyph_shuffle(&cv, fx, gy, 18.0 * s, col),
                    _ => media::glyph_repeat(&cv, fx, gy, 18.0 * s, p.rep1_v, col),
                }
                if can {
                    p.widgets.push(Widget { r: br, act });
                }
            }
        }
        Kind::Menu => {
            let pad = d(MENU_PAD as f32);
            let (row_h, sep_h) = (d(MENU_ROW as f32), d(MENU_SEP as f32));
            let mut y = pad;
            let items = p.menu.clone();
            for it in &items {
                if it.sep {
                    let ly = y + sep_h / 2;
                    cv.fill(R { l: pad + d(6.0), t: ly, r: p.w - pad - d(6.0), b: ly + 1 }, BORDER);
                    y += sep_h;
                    continue;
                }
                let row = R { l: pad, t: y, r: p.w - pad, b: y + row_h };
                let idx = p.widgets.len();
                if is_hot(idx) {
                    cv.rrect(row, d(5.0) as f32, CARD_HOT, 1.0);
                }
                if it.checked {
                    cv.check((row.l + d(14.0)) as f32, ((row.t + row.b) / 2) as f32, d(14.0) as f32, TEXT);
                }
                if !it.sub.is_empty() {
                    cv.chevron_right((row.r - d(12.0)) as f32, ((row.t + row.b) / 2) as f32, d(16.0) as f32, DIM);
                }
                let col = if it.danger { c(255, 128, 128) } else { TEXT };
                text(
                    dc,
                    p.f_med,
                    &it.label,
                    R { l: row.l + d(MENU_TEXT_L as f32), t: row.t, r: row.r - d(8.0), b: row.b },
                    col,
                    DT_LEFT | DT_VCENTER | DT_SINGLELINE | DT_END_ELLIPSIS,
                );
                p.widgets.push(Widget { r: row, act: Act::Menu(it.id) });
                y += row_h;
            }
        }
        Kind::Network => {
            let cy = pad + d(22.0);
            let (title, sub) = if net.wifi_up {
                (net.ssid.clone(), format!("Wi-Fi, signal {}%", net.signal))
            } else if net.eth_up {
                ("Ethernet".to_string(), "Connected".to_string())
            } else {
                ("Not connected".to_string(), "No network".to_string())
            };
            if net.wifi_up {
                let lvl = if net.signal > 75 { 3 } else if net.signal > 45 { 2 } else { 1 };
                cv.wifi((pad + d(18.0)) as f32, cy as f32, d(34.0) as f32, lvl, TEXT, c(90, 90, 90), false);
            } else if net.eth_up {
                cv.ethernet((pad + d(18.0)) as f32, cy as f32, d(34.0) as f32, TEXT, BG);
            } else {
                cv.wifi((pad + d(18.0)) as f32, cy as f32, d(34.0) as f32, 0, DIM, c(70, 70, 70), true);
            }
            let tx = pad + d(48.0);
            let tr = p.w - pad;
            text(dc, p.f_med, &title, R { l: tx, t: cy - d(20.0), r: tr, b: cy }, TEXT, DT_LEFT | DT_BOTTOM | DT_SINGLELINE | DT_END_ELLIPSIS);
            text(dc, p.f_small, &sub, R { l: tx, t: cy, r: tr, b: cy + d(20.0) }, DIM, DT_LEFT | DT_TOP | DT_SINGLELINE);
            // Wi-Fi: its switch, and the networks in range
            let wl = wifi_list_h();
            if net.wifi_present {
                let on = wifi_shown_on(&net);
                let target = if on { 1.0 } else { 0.0 };
                let kv = WIFI_KNOB.with(|k| {
                    let mut v = k.get();
                    v = if v < 0.0 { target } else { v + (target - v) * 0.3 };
                    if (target - v).abs() < 0.01 {
                        v = target;
                    } else {
                        busy = true;
                    }
                    k.set(v);
                    v
                });
                // its own row under the connection, so it is clearly about Wi-Fi only (Ethernet
                // stays as it is)
                let lt = d(64.0);
                let wr = R { l: pad, t: lt, r: p.w - pad, b: lt + d(40.0) };
                cv.rrect(wr, d(8.0) as f32, CARD, 1.0);
                let wcy = (wr.t + wr.b) / 2;
                text(dc, p.f_med, "Wi-Fi", R { l: wr.l + d(12.0), t: wr.t, r: wr.r - d(60.0), b: wr.b }, TEXT, DT_LEFT | DT_VCENTER | DT_SINGLELINE);
                let (sw, sh) = (d(40.0), d(22.0));
                let sr = R { l: wr.r - d(10.0) - sw, t: wcy - sh / 2, r: wr.r - d(10.0), b: wcy + sh / 2 };
                let cy = wcy;
                let mixc = |a: Col, b: Col, t: f32| {
                    let ch = |s: u32| ((((a >> s) & 255) as f32 + (((b >> s) & 255) as f32 - ((a >> s) & 255) as f32) * t).round() as u32) << s;
                    ch(16) | ch(8) | ch(0)
                };
                cv.rrect(sr, sh as f32 / 2.0, mixc(c(78, 78, 78), ON, kv), 1.0);
                let kx = sr.l as f32 + sh as f32 / 2.0 + kv * (sw - sh) as f32;
                cv.disc(kx, cy as f32, sh as f32 / 2.0 - 3.0 * s, mixc(c(196, 196, 196), c(36, 36, 36), kv), 1.0);
                p.widgets.push(Widget { r: wr, act: Act::Wifi });
                let top = wr.b + d(6.0);
                if !on {
                    text(dc, p.f_small, "Wi-Fi is off", R { l: pad, t: top, r: p.w - pad, b: top + d(WIFI_ROW_H as f32) }, DIM, DT_CENTER | DT_VCENTER | DT_SINGLELINE);
                } else if net.networks.is_empty() {
                    text(dc, p.f_small, "Looking for networks\u{2026}", R { l: pad, t: top, r: p.w - pad, b: top + d(WIFI_ROW_H as f32) }, DIM, DT_CENTER | DT_VCENTER | DT_SINGLELINE);
                }
                if on {
                    for (i, n) in net.networks.iter().take(WIFI_ROWS as usize).enumerate() {
                        let t = top + i as i32 * d(WIFI_ROW_H as f32);
                        let r = R { l: pad, t, r: p.w - pad, b: t + d(WIFI_ROW_H as f32 - 2.0) };
                        let idx = p.widgets.len();
                        let hot = is_hot(idx);
                        if n.connected {
                            cv.rrect(r, d(6.0) as f32, CARD, 1.0);
                        } else if hot {
                            cv.rrect(r, d(6.0) as f32, CARD_HOT, 1.0);
                        }
                        let rc = (r.t + r.b) / 2;
                        let lvl = if n.signal > 75 { 3 } else if n.signal > 45 { 2 } else { 1 };
                        cv.wifi((r.l + d(18.0)) as f32, rc as f32, d(22.0) as f32, lvl, TEXT, c(90, 90, 90), false);
                        let what = if n.connected {
                            if hot { "Disconnect" } else { "Connected" }
                        } else if !n.profile.is_empty() {
                            if hot { "Connect" } else { "Saved" }
                        } else if n.secured {
                            "Secured"
                        } else {
                            "Open"
                        };
                        let nx = r.l + d(40.0);
                        text(dc, p.f_med, &n.ssid, R { l: nx, t: r.t + d(2.0), r: r.r - d(8.0), b: rc + d(1.0) }, TEXT, DT_LEFT | DT_BOTTOM | DT_SINGLELINE | DT_END_ELLIPSIS);
                        text(dc, p.f_small, what, R { l: nx, t: rc + d(1.0), r: r.r - d(8.0), b: r.b - d(2.0) }, DIM, DT_LEFT | DT_TOP | DT_SINGLELINE | DT_END_ELLIPSIS);
                        p.widgets.push(Widget { r, act: Act::Join(i) });
                    }
                }
            }
            let wl = d(wl as f32);
            // the VPN (Mullvad, when it is installed): its own card, so it is clearly about the VPN
            // and not the internet connection
            let vpn = crate::sysinfo::vpn_installed();
            if vpn {
            let card = R { l: pad, t: d(64.0) + wl, r: p.w - pad, b: d(240.0) + wl };
            cv.rrect(card, d(8.0) as f32, CARD, 1.0);
            let v = &net.vpn;
            let hy = card.t + d(26.0);
            let (scol, status) = if !net.vpn_known {
                (DIM, "Mullvad not found".to_string())
            } else {
                match v.state.as_str() {
                    "connected" => (VPN_ON, "Connected".to_string()),
                    "connecting" => (c(214, 180, 100), "Connecting\u{2026}".to_string()),
                    "disconnecting" => (c(214, 180, 100), "Disconnecting\u{2026}".to_string()),
                    "error" => (VPN_OFF, "Error \u{00B7} blocking traffic".to_string()),
                    "" => (if net.vpn_connected { VPN_ON } else { VPN_OFF }, net.vpn_text.clone()),
                    _ => (VPN_OFF, "Not connected".to_string()),
                }
            };
            cv.shield((card.l + d(22.0)) as f32, hy as f32, d(26.0) as f32, if net.vpn_connected { VPN_ON } else if net.vpn_known { VPN_OFF } else { DIM }, net.vpn_connected);
            let tx = card.l + d(42.0);
            text(dc, p.f_med, "Mullvad VPN", R { l: tx, t: hy - d(19.0), r: card.r - d(100.0), b: hy + d(1.0) }, TEXT, DT_LEFT | DT_BOTTOM | DT_SINGLELINE | DT_END_ELLIPSIS);
            text(dc, p.f_small, &status, R { l: tx, t: hy + d(1.0), r: card.r - d(100.0), b: hy + d(19.0) }, scol, DT_LEFT | DT_TOP | DT_SINGLELINE | DT_END_ELLIPSIS);
            // its own button, named for what it does
            let vb = R { l: card.r - d(96.0), t: hy - d(14.0), r: card.r - d(10.0), b: hy + d(14.0) };
            let idx = p.widgets.len();
            if net.vpn_known {
                cv.rrect(vb, d(6.0) as f32, if is_hot(idx) { c(84, 84, 84) } else { c(62, 62, 62) }, 1.0);
                text(dc, p.f_small, if net.vpn_connected { "Disconnect" } else { "Connect" }, vb, TEXT, DT_CENTER | DT_VCENTER | DT_SINGLELINE);
                p.widgets.push(Widget { r: vb, act: Act::Vpn });
            } else {
                cv.rrect(vb, d(6.0) as f32, if is_hot(idx) { c(84, 84, 84) } else { c(62, 62, 62) }, 1.0);
                text(dc, p.f_small, "Settings", vb, TEXT, DT_CENTER | DT_VCENTER | DT_SINGLELINE);
                p.widgets.push(Widget { r: vb, act: Act::Uri("ms-settings:network-vpn") });
            }
            // the details
            let sep_y = card.t + d(52.0);
            cv.fill(R { l: card.l + d(10.0), t: sep_y, r: card.r - d(10.0), b: sep_y + 1 }, c(52, 52, 52));
            let on = v.state == "connected";
            let dash = "\u{2014}".to_string();
            let place = |city: &str, country: &str| if city.is_empty() { country.to_string() } else if country.is_empty() { city.to_string() } else { format!("{city}, {country}") };
            let entry = v.entry.split(',').next().unwrap_or("").trim();
            let server = if v.host.is_empty() { dash.clone() } else if entry.is_empty() { v.host.clone() } else { format!("{} via {entry}", v.host) };
            let rows: [(&str, String); 4] = [
                (if on { "Location" } else { "Your location" }, { let s = place(&v.city, &v.country); if s.is_empty() { dash.clone() } else { s } }),
                ("Server", if on { server } else { dash.clone() }),
                ("Visible IP", if v.ip.is_empty() { dash.clone() } else { v.ip.clone() }),
                ("Features", if on && !v.features.is_empty() { v.features.join(" \u{00B7} ") } else { dash.clone() }),
            ];
            for (i, (k, val)) in rows.iter().enumerate() {
                let y = sep_y + d(6.0) + i as i32 * d(20.0);
                text(dc, p.f_small, k, R { l: card.l + d(12.0), t: y, r: card.l + d(86.0), b: y + d(20.0) }, DIM, DT_LEFT | DT_VCENTER | DT_SINGLELINE);
                let vr = R { l: card.l + d(86.0), t: y, r: card.r - d(10.0), b: y + d(20.0) };
                if i == 3 {
                    // the features may take two lines
                    let vr2 = R { t: y + d(3.0), b: y + d(54.0), ..vr };
                    text(dc, p.f_small, val, vr2, TEXT, DT_LEFT | DT_TOP | DT_WORDBREAK | DT_END_ELLIPSIS);
                } else {
                    text(dc, p.f_small, val, vr, TEXT, DT_LEFT | DT_VCENTER | DT_SINGLELINE | DT_END_ELLIPSIS);
                }
            }
            }
            let bt = if vpn { d(250.0) } else { d(64.0) } + wl;
            let btn = R { l: pad, t: bt, r: p.w - pad, b: bt + d(34.0) };
            let idx = p.widgets.len();
            cv.rrect(btn, d(6.0) as f32, if is_hot(idx) { CARD_HOT } else { CARD }, 1.0);
            text(dc, p.f_small, "Network settings", btn, TEXT, DT_CENTER | DT_VCENTER | DT_SINGLELINE);
            p.widgets.push(Widget { r: btn, act: Act::Uri("ms-settings:network") });
        }
        Kind::Volume => {
            // where the sound goes: a dropdown above the slider, unfolding into the outputs
            let e = VOL_DROP.with(|v| v.get().1);
            let (list_h, slider_t, link_t, _) = volume_layout(e);
            let outs = crate::sysinfo::outputs();
            if !outs.is_empty() {
                // a slim dropdown with no background of its own (the hover highlight shows it)
                let db = R { l: pad, t: d(12.0), r: p.w - pad, b: d(40.0) };
                let cur = outs.iter().find(|o| o.default).map(|o| o.name.clone()).unwrap_or_else(|| "No output".to_string());
                text(dc, p.f_small, &cur, R { l: db.l + d(12.0), t: db.t, r: db.r - d(34.0), b: db.b }, TEXT, DT_LEFT | DT_VCENTER | DT_SINGLELINE | DT_END_ELLIPSIS);
                cv.chevron_turned((db.r - d(18.0)) as f32, ((db.t + db.b) / 2) as f32, d(14.0) as f32, TEXT, 180.0 * e);
                p.widgets.push(Widget { r: db, act: Act::OutputMenu });
                let lt = d(42.0);
                let cover = lt + d(list_h as f32);
                for (i, o) in outs.iter().enumerate() {
                    let t = lt + d((i as i32 * VOL_ROW) as f32);
                    let r = R { l: pad, t, r: p.w - pad, b: t + d(VOL_ROW as f32 - 2.0) };
                    if r.t >= cover {
                        break; // still folded away
                    }
                    let idx = p.widgets.len();
                    if o.default {
                        cv.check((r.l + d(14.0)) as f32, ((r.t + r.b) / 2) as f32, d(14.0) as f32, TEXT);
                    }
                    if is_hot(idx) {
                        cv.rrect(r, d(6.0) as f32, CARD_HOT, 1.0);
                    }
                    text(dc, p.f_small, &o.name, R { l: r.l + d(30.0), t: r.t, r: r.r - d(8.0), b: r.b }, TEXT, DT_LEFT | DT_VCENTER | DT_SINGLELINE | DT_END_ELLIPSIS);
                    // only rows that have unfolded into view can be picked
                    if e > 0.99 {
                        p.widgets.push(Widget { r, act: Act::Output(i) });
                    }
                }
                // the rest of the menu slides down over the rows still folding away
                cv.fill(R { l: 1, t: cover, r: p.w - 1, b: p.h - d(12.0) }, BG);
            }
            let row = R { l: pad, t: d(slider_t as f32), r: p.w - pad, b: d(slider_t as f32 + 40.0) };
            let ic = R { l: row.l, t: row.t, r: row.l + d(40.0), b: row.b };
            let idx = p.widgets.len();
            if is_hot(idx) {
                cv.rrect(ic, d(6.0) as f32, CARD, 1.0);
            }
            cv.speaker((ic.l + ic.r) as f32 / 2.0, (ic.t + ic.b) as f32 / 2.0, d(30.0) as f32, audio.vol, audio.muted, TEXT);
            p.widgets.push(Widget { r: ic, act: Act::Mute });
            let track = R { l: ic.r + d(8.0), t: row.t, r: row.r - d(44.0), b: row.b };
            draw_slider(&cv, track, sv, s, knob);
            p.slider = Some(track);
            p.widgets.push(Widget { r: track, act: Act::Slider });
            text(dc, p.f_med, &format!("{shown_pct}"), R { l: row.r - d(40.0), t: row.t, r: row.r, b: row.b }, TEXT, DT_RIGHT | DT_VCENTER | DT_SINGLELINE);
            let link = R { l: pad, t: d(link_t as f32), r: p.w - pad, b: d(link_t as f32 + 28.0) };
            let idx = p.widgets.len();
            cv.rrect(link, d(6.0) as f32, if is_hot(idx) { CARD_HOT } else { CARD }, 1.0);
            text(dc, p.f_small, "Sound settings", link, TEXT, DT_CENTER | DT_VCENTER | DT_SINGLELINE);
            p.widgets.push(Widget { r: link, act: Act::Uri("ms-settings:sound") });
        }
        Kind::Usb => {
            text(dc, p.f_med, "USB drives", R { l: pad + d(4.0), t: d(14.0), r: p.w - pad, b: d(44.0) }, TEXT, DT_LEFT | DT_VCENTER | DT_SINGLELINE);
            let ej = sysinfo::EJECT.lock().ok().and_then(|g| g.clone());
            let top = d(52.0);
            if net.drives.is_empty() {
                let r = R { l: pad, t: top, r: p.w - pad, b: top + d(USB_ROW as f32 - 6.0) };
                let msg = match &ej {
                    Some((l, Some(Ok(())))) => format!("{l}: is safe to remove now"),
                    _ => "No USB drives plugged in".to_string(),
                };
                text(dc, p.f_small, &msg, r, DIM, DT_CENTER | DT_VCENTER | DT_SINGLELINE);
            }
            for (i, dr) in net.drives.iter().enumerate() {
                let t = top + d((i as i32 * USB_ROW) as f32);
                let r = R { l: pad, t, r: p.w - pad, b: t + d(USB_ROW as f32 - 6.0) };
                cv.rrect(r, d(8.0) as f32, CARD, 1.0);
                let rc = (r.t + r.b) / 2;
                cv.usb((r.l + d(22.0)) as f32, rc as f32, d(22.0) as f32, TEXT);
                let name = if dr.label.is_empty() { "USB drive".to_string() } else { dr.label.clone() };
                // the eject button
                let b = R { l: r.r - d(78.0), t: rc - d(15.0), r: r.r - d(8.0), b: rc + d(15.0) };
                let ejecting = matches!(&ej, Some((l, None)) if *l == dr.letter);
                let idx = p.widgets.len();
                cv.rrect(b, d(6.0) as f32, if is_hot(idx) && !ejecting { c(96, 96, 96) } else { c(74, 74, 74) }, 1.0);
                text(dc, p.f_small, if ejecting { "Ejecting\u{2026}" } else { "Eject" }, b, TEXT, DT_CENTER | DT_VCENTER | DT_SINGLELINE);
                if !ejecting {
                    p.widgets.push(Widget { r: b, act: Act::Eject(dr.letter) });
                }
                let nx = r.l + d(44.0);
                text(dc, p.f_med, &format!("{name} ({}:)", dr.letter), R { l: nx, t: r.t + d(4.0), r: b.l - d(8.0), b: rc + d(1.0) }, TEXT, DT_LEFT | DT_BOTTOM | DT_SINGLELINE | DT_END_ELLIPSIS);
                let sub = match &ej {
                    Some((l, Some(Err(e)))) if *l == dr.letter => e.clone(),
                    _ => crate::usb::sizes(dr),
                };
                let col = if sub == crate::usb::sizes(dr) { DIM } else { c(255, 150, 140) };
                text(dc, p.f_small, &sub, R { l: nx, t: rc + d(1.0), r: b.l - d(8.0), b: r.b - d(4.0) }, col, DT_LEFT | DT_TOP | DT_SINGLELINE | DT_END_ELLIPSIS);
            }
            // the drive's files
            let n = net.drives.len().max(1) as i32;
            let lt = top + d((n * USB_ROW) as f32) + d(2.0);
            let link = R { l: pad, t: lt, r: p.w - pad, b: lt + d(28.0) };
            if let Some(first) = net.drives.first() {
                let idx = p.widgets.len();
                cv.rrect(link, d(6.0) as f32, if is_hot(idx) { CARD_HOT } else { CARD }, 1.0);
                text(dc, p.f_small, &format!("Open {}:", first.letter), link, TEXT, DT_CENTER | DT_VCENTER | DT_SINGLELINE);
                p.widgets.push(Widget { r: link, act: Act::Open(first.letter) });
            }
        }
        Kind::Panel => {
            let gap = d(8.0);
            let tw = (p.w - pad * 2 - gap * 2) / 3;
            let th = d(76.0);
            let vpn = crate::sysinfo::vpn_installed();
            let tiles: [(&str, String, bool, Act, u8); 6] = [
                (
                    if net.wifi_up { "Wi-Fi" } else { "Network" },
                    if net.wifi_up { net.ssid.clone() } else if net.eth_up { "Ethernet".into() } else { "Offline".into() },
                    net.wifi_up || net.eth_up,
                    Act::Uri("ms-settings:network"),
                    0,
                ),
                ("Microphone", if !audio.has_mic { "None".into() } else if audio.mic_muted { "Muted".into() } else { "On".into() }, audio.has_mic && !audio.mic_muted, Act::Mic, 1),
                if vpn {
                    (
                        "VPN",
                        if net.vpn_known { if net.vpn_connected { "Connected".into() } else { "Off".into() } } else { "Not found".into() },
                        net.vpn_connected,
                        if net.vpn_known { Act::Vpn } else { Act::Uri("ms-settings:network-vpn") },
                        2,
                    )
                } else {
                    // no Mullvad: a shortcut to night light in its place
                    ("Night light", "Settings".into(), false, Act::Uri("ms-settings:nightlight"), 6)
                },
                (
                    "Bluetooth",
                    if !net.bt_present { "None".into() } else if net.bt_connected > 0 { format!("{} connected", net.bt_connected) } else { "On".into() },
                    net.bt_connected > 0,
                    Act::Uri("ms-settings:bluetooth"),
                    3,
                ),
                ("Sound", format!("{}%", (audio.vol * 100.0).round() as i32), false, Act::Uri("ms-settings:sound"), 4),
                ("Settings", "All settings".into(), false, Act::Uri("ms-settings:"), 5),
            ];
            for (i, (label, sub, on, act, glyph)) in tiles.into_iter().enumerate() {
                let (col, row) = ((i % 3) as i32, (i / 3) as i32);
                let r = R { l: pad + col * (tw + gap), t: pad + row * (th + gap), r: pad + col * (tw + gap) + tw, b: pad + row * (th + gap) + th };
                let idx = p.widgets.len();
                let bgc = if on { ON } else if is_hot(idx) { CARD_HOT } else { CARD };
                let fg = if on { c(10, 10, 10) } else { TEXT };
                cv.rrect(r, d(8.0) as f32, bgc, 1.0);
                let (gx, gy, gs) = ((r.l + d(24.0)) as f32, (r.t + d(24.0)) as f32, d(28.0) as f32);
                match glyph {
                    0 => {
                        if net.wifi_up || !net.eth_up {
                            let lvl = if !net.wifi_up { 0 } else if net.signal > 75 { 3 } else if net.signal > 45 { 2 } else { 1 };
                            cv.wifi(gx, gy, gs, lvl, fg, if on { c(150, 150, 150) } else { c(90, 90, 90) }, !net.wifi_up && !net.eth_up);
                        } else {
                            cv.ethernet(gx, gy, gs, fg, bgc);
                        }
                    }
                    1 => cv.mic(gx, gy, gs, audio.mic_muted, fg),
                    // green when connected (darker, on the light tile), red when it is off
                    2 => cv.shield(gx, gy, gs, if on { c(46, 140, 80) } else if net.vpn_known { VPN_OFF } else { fg }, on),
                    3 => cv.bluetooth(gx, gy, gs, fg),
                    6 => cv.moon(gx, gy, gs, fg),
                    4 => cv.speaker(gx, gy, gs, audio.vol, audio.muted, fg),
                    _ => cv.gear(gx, gy, gs, fg, bgc),
                }
                text(dc, p.f_med, label, R { l: r.l + d(8.0), t: r.t + d(40.0), r: r.r - d(6.0), b: r.t + d(58.0) }, fg, DT_LEFT | DT_VCENTER | DT_SINGLELINE | DT_END_ELLIPSIS);
                text(dc, p.f_small, &sub, R { l: r.l + d(8.0), t: r.t + d(57.0), r: r.r - d(6.0), b: r.b - d(2.0) }, if on { c(30, 30, 30) } else { DIM }, DT_LEFT | DT_VCENTER | DT_SINGLELINE | DT_END_ELLIPSIS);
                p.widgets.push(Widget { r, act });
            }
            // volume row
            let row = R { l: pad, t: pad + 2 * (th + gap) + d(6.0), r: p.w - pad, b: pad + 2 * (th + gap) + d(46.0) };
            let ic = R { l: row.l, t: row.t, r: row.l + d(40.0), b: row.b };
            let idx = p.widgets.len();
            if is_hot(idx) {
                cv.rrect(ic, d(6.0) as f32, CARD, 1.0);
            }
            cv.speaker((ic.l + ic.r) as f32 / 2.0, (ic.t + ic.b) as f32 / 2.0, d(30.0) as f32, audio.vol, audio.muted, TEXT);
            p.widgets.push(Widget { r: ic, act: Act::Mute });
            let track = R { l: ic.r + d(8.0), t: row.t, r: row.r - d(10.0), b: row.b };
            draw_slider(&cv, track, sv, s, knob);
            p.slider = Some(track);
            p.widgets.push(Widget { r: track, act: Act::Slider });
        }
        Kind::Overflow => {
            let cols = p.icons.len().clamp(1, 6) as i32;
            let cell = d(38.0);
            for (i, ic) in p.icons.clone().into_iter().enumerate() {
                let (col, row) = (i as i32 % cols, i as i32 / cols);
                let r = R { l: d(10.0) + col * cell, t: d(10.0) + row * cell, r: d(10.0) + (col + 1) * cell, b: d(10.0) + (row + 1) * cell };
                let idx = p.widgets.len();
                if is_hot(idx) {
                    cv.rrect(r, d(6.0) as f32, CARD_HOT, 1.0);
                }
                let sz = d(20.0).max(16);
                let _ = DrawIconEx(dc, (r.l + r.r) / 2 - sz / 2, (r.t + r.b) / 2 - sz / 2, HICON(ic.icon as *mut c_void), sz, sz, 0, None, DI_NORMAL);
                p.widgets.push(Widget { r, act: Act::Tray(ic.owner, ic.uid) });
            }
        }
    }
    // gliding hover highlight: a soft white wash that moves from widget to widget
    match hover.or(p.last).and_then(|i| p.widgets.get(i)).map(|w| w.r) {
        Some(r) => {
            let t = [r.l as f32, r.t as f32, r.r as f32, r.b as f32];
            if p.hov[4] < 0.02 {
                p.hov[..4].copy_from_slice(&t);
            } else {
                for i in 0..4 {
                    p.hov[i] += (t[i] - p.hov[i]) * k(45.0);
                    if (t[i] - p.hov[i]).abs() < 0.4 {
                        p.hov[i] = t[i];
                    } else {
                        busy = true;
                    }
                }
            }
            p.hov[4] += (1.0 - p.hov[4]) * k(50.0);
            if p.hov[4] > 0.99 {
                p.hov[4] = 1.0;
            } else {
                busy = true;
            }
        }
        None => {
            if p.hov[4] > 0.0 {
                p.hov[4] += (0.0 - p.hov[4]) * k(60.0);
                if p.hov[4] < 0.02 {
                    p.hov[4] = 0.0;
                } else {
                    busy = true;
                }
            }
        }
    }
    if p.hov[4] > 0.0 {
        let h = p.hov;
        cv.rrect(
            R { l: h[0].round() as i32, t: h[1].round() as i32, r: h[2].round() as i32, b: h[3].round() as i32 },
            d(6.0) as f32,
            c(255, 255, 255),
            0.1 * h[4],
        );
    }
    if busy {
        SetTimer(Some(p.hwnd), 2, 15, None);
    }
    let _ = hdc;
    crate::popfx::present(p.hwnd, &p.back, p.scale); // layered: shows exactly this frame
}

/// The volume slider: a thin rail, filled white up to the value, and a dark round knob with a
/// white centre that swells on hover and while dragging (`emph` 0..1). Drawn at sub-pixel
/// positions so the knob glides instead of stepping.
fn draw_slider(cv: &Canvas, track: R, v: f32, s: f32, emph: f32) {
    let cy = (track.t + track.b) as f32 / 2.0;
    let (l, r) = ((track.l as f32) + 10.0 * s, (track.r as f32) - 10.0 * s);
    let x = l + (r - l) * v.clamp(0.0, 1.0);
    let w = 4.0 * s;
    cv.line(l, cy, r, cy, w, c(66, 66, 66), 1.0);
    if x > l + 0.5 {
        cv.line(l, cy, x, cy, w, ON, 1.0);
    }
    // a plain round knob, a little bigger while it is held
    let ro = (8.0 + 1.5 * emph) * s;
    cv.disc(x, cy + 1.0 * s, ro + 1.0 * s, c(0, 0, 0), 0.3); // soft shadow
    cv.disc(x, cy, ro, ON, 1.0);
}

fn slider_value(track: R, x: i32, s: f64) -> f32 {
    let (l, r) = (track.l as f64 + 10.0 * s, track.r as f64 - 10.0 * s);
    (((x as f64) - l) / (r - l)).clamp(0.0, 1.0) as f32
}

// ============================================================================
//  Window procedure
// ============================================================================
fn xy(lp: LPARAM) -> (i32, i32) {
    ((lp.0 & 0xFFFF) as i16 as i32, ((lp.0 >> 16) & 0xFFFF) as i16 as i32)
}

enum Do {
    None,
    Act(Act),
}

unsafe extern "system" fn pop_proc(hwnd: HWND, msg: u32, wp: WPARAM, lp: LPARAM) -> LRESULT {
    // while it flies back in, it takes no more input
    if crate::popfx::closing(hwnd) && matches!(msg, WM_LBUTTONDOWN | WM_LBUTTONUP | WM_RBUTTONUP | WM_KEYDOWN | WM_CHAR | WM_MOUSEMOVE | WM_MOUSEWHEEL) {
        return LRESULT(0);
    }
    match msg {
        WM_ERASEBKGND => DefWindowProcW(hwnd, msg, wp, lp), // fills with the dark class brush
        WM_PAINT => {
            let mut ps = PAINTSTRUCT::default();
            let hdc = BeginPaint(hwnd, &mut ps);
            with_pop(|p| paint(p, hdc));
            let _ = EndPaint(hwnd, &ps);
            LRESULT(0)
        }
        WM_TIMER if wp.0 == TRAY_TIMER => {
            let _ = KillTimer(Some(hwnd), TRAY_TIMER);
            dismiss_me(hwnd);
            LRESULT(0)
        }
        WM_TIMER if wp.0 == AIM_TIMER => {
            let _ = KillTimer(Some(hwnd), AIM_TIMER);
            let mut pt = POINT::default();
            let _ = GetCursorPos(&mut pt);
            let mut wr = RECT::default();
            let _ = GetWindowRect(hwnd, &mut wr);
            if pt.x >= wr.left && pt.x < wr.right && pt.y >= wr.top && pt.y < wr.bottom {
                AIM_OFF.with(|a| a.set(true));
                let lp = (((pt.y - wr.top) as u16 as isize) << 16) | (pt.x - wr.left) as u16 as isize;
                let _ = SendMessageW(hwnd, WM_MOUSEMOVE, Some(WPARAM(0)), Some(LPARAM(lp)));
            }
            LRESULT(0)
        }
        WM_TIMER => {
            if wp.0 == 2 {
                let _ = KillTimer(Some(hwnd), 2);
            }
            let _ = InvalidateRect(Some(hwnd), None, false);
            LRESULT(0)
        }
        WM_ACTIVATE => {
            if (wp.0 & 0xFFFF) == 0 {
                // WA_INACTIVE: clicked elsewhere, dismiss
                dismiss_me(hwnd);
            }
            LRESULT(0)
        }
        WM_KEYDOWN => {
            if wp.0 == 0x1B {
                // a menu tells its owner it was cancelled (id 0), so the owner can take focus back
                let cb = MENU_CB.with(|c| c.borrow_mut().take());
                dismiss_me(hwnd);
                if let Some(cb) = cb {
                    cb(0);
                }
            }
            LRESULT(0)
        }
        WM_MOUSEMOVE => {
            let (x, y) = xy(lp);
            with_pop(|p| {
                if p.seeking {
                    if let Some(tr) = p.seek {
                        p.seek_v = seek_value(tr, x, p.scale);
                    }
                } else if p.dragging {
                    if let Some(tr) = p.slider {
                        p.drag_v = slider_value(tr, x, p.scale);
                        sysinfo::set_volume(p.drag_v);
                    }
                } else {
                    p.slider_hot = p.slider.or(p.seek).map(|r| r.contains(x, y)).unwrap_or(false);
                    let h = p.widgets.iter().position(|w| w.r.contains(x, y) && !matches!(w.act, Act::Slider | Act::Seek));
                    p.hover = h;
                    if h.is_some() {
                        p.last = h;
                    }
                }
            });
            // a row with a submenu opens it; any other row closes it (off the menu, it stays)
            let want = with_pop(|p| {
                if p.kind != Kind::Menu {
                    return None;
                }
                let w = p.widgets.get(p.hover?)?;
                let Act::Menu(id) = w.act else { return None };
                let it = p.menu.iter().find(|i| i.id == id)?;
                Some((id, it.sub.clone(), w.r, p.scale))
            })
            .flatten();
            let mut wr = RECT::default();
            let _ = GetWindowRect(hwnd, &mut wr);
            let here = ((wr.left + x) as f32, (wr.top + y) as f32);
            let skip_aim = AIM_OFF.with(|a| a.replace(false));
            let open = sub_parent();
            let switching = open.is_some() && want.as_ref().map(|w| Some(w.0) != open).unwrap_or(true);
            let held = switching && !skip_aim && aiming(wr, here);
            TRAIL.with(|t| {
                let mut t = t.borrow_mut();
                t.push(here);
                if t.len() > 3 {
                    t.remove(0);
                }
            });
            if held {
                // keep the open submenu's row lit, and look again once the pointer rests
                if let Some(pid) = open {
                    with_pop(|p| {
                        let i = p.widgets.iter().position(|w| matches!(w.act, Act::Menu(id) if id == pid));
                        p.hover = i;
                        if i.is_some() {
                            p.last = i;
                        }
                    });
                }
                SetTimer(Some(hwnd), AIM_TIMER, AIM_PAUSE_MS, None);
                let _ = InvalidateRect(Some(hwnd), None, false);
                return LRESULT(0);
            }
            let _ = KillTimer(Some(hwnd), AIM_TIMER);
            match want {
                Some((id, sub, r, scale)) if !sub.is_empty() => {
                    let mut wr = RECT::default();
                    let _ = GetWindowRect(hwnd, &mut wr);
                    let row = R { l: wr.left + r.l, t: wr.top + r.t, r: wr.left + r.r, b: wr.top + r.b };
                    open_sub(id, sub, row, R { l: wr.left, t: wr.top, r: wr.right, b: wr.bottom }, scale);
                }
                Some(_) => close_sub(),
                None => {}
            }
            let _ = InvalidateRect(Some(hwnd), None, false);
            LRESULT(0)
        }
        WM_LBUTTONDOWN | WM_RBUTTONUP => {
            let (x, y) = xy(lp);
            let right = msg == WM_RBUTTONUP;
            let todo = with_pop(|p| {
                for w in &p.widgets {
                    if w.r.contains(x, y) {
                        if let Act::Seek = w.act {
                            if !right {
                                p.seeking = true;
                                SetCapture(p.hwnd);
                                p.seek_v = seek_value(w.r, x, p.scale);
                            }
                            return Do::None;
                        }
                        if let Act::Slider = w.act {
                            if right {
                                return Do::None;
                            }
                            p.dragging = true;
                            SetCapture(p.hwnd);
                            p.drag_v = slider_value(w.r, x, p.scale);
                            sysinfo::set_volume(p.drag_v);
                            return Do::None;
                        }
                        if right && !matches!(w.act, Act::Tray(..)) {
                            return Do::None;
                        }
                        return Do::Act(match &w.act {
                            Act::Tray(o, u) if right => Act::Tray(*o, u | 0x8000_0000),
                            a => a.clone(),
                        });
                    }
                }
                Do::None
            })
            .unwrap_or(Do::None);
            if let Do::Act(a) = todo {
                match a {
                    Act::Menu(id) => {
                        // a row with a submenu only opens it (hovering already does)
                        if with_pop(|p| p.menu.iter().any(|i| i.id == id && !i.sub.is_empty())).unwrap_or(false) {
                            return LRESULT(0);
                        }
                        let cb = MENU_CB.with(|c| c.borrow_mut().take());
                        dismiss_me(hwnd);
                        if let Some(cb) = cb {
                            cb(id);
                        }
                        return LRESULT(0);
                    }
                    Act::Mute => sysinfo::toggle_mute(),
                    Act::Wifi => {
                        let on = wifi_shown_on(&sysinfo::net());
                        WIFI_WANT.with(|w| w.set(Some((!on, now_ms()))));
                        sysinfo::set_wifi(!on);
                    }
                    Act::Join(i) => {
                        if let Some(n) = sysinfo::net().networks.get(i).cloned() {
                            if n.connected {
                                sysinfo::wifi_connect(None);
                            } else if !n.profile.is_empty() {
                                sysinfo::wifi_connect(Some(n.profile));
                            } else {
                                // a new network (it may want a password): Windows' own list
                                sysinfo::open_uri("ms-availablenetworks:");
                                dismiss_me(hwnd);
                            }
                        }
                    }
                    Act::Output(i) => {
                        if let Some(o) = sysinfo::outputs().get(i).filter(|o| !o.default) {
                            sysinfo::set_default_output(&o.id);
                        }
                        // picked: the list folds back up
                        VOL_DROP.with(|v| v.set((false, v.get().1)));
                    }
                    Act::Eject(l) => sysinfo::eject_drive(l),
                    Act::Open(l) => {
                        sysinfo::open_uri(&format!("{l}:\\"));
                        dismiss_me(hwnd);
                    }
                    Act::OutputMenu => VOL_DROP.with(|v| {
                        let (open, e) = v.get();
                        v.set((!open, e));
                    }),
                    Act::Mic => sysinfo::toggle_mic(),
                    Act::Vpn => sysinfo::vpn_toggle(),
                    Act::Uri(u) => {
                        sysinfo::open_uri(u);
                        dismiss_me(hwnd);
                    }
                    Act::Tray(o, u) => {
                        let (rightc, u) = (u & 0x8000_0000 != 0, u & 0x7FFF_FFFF);
                        if rightc {
                            dismiss_me(hwnd);
                            traymirror::click(o, u, true);
                        } else if traymirror::second_press(o, u) {
                            let _ = KillTimer(Some(hwnd), TRAY_TIMER);
                            dismiss_me(hwnd);
                            traymirror::double_click(o, u);
                        } else {
                            // if the app takes the focus meanwhile, the popup closes then
                            traymirror::click(o, u, false);
                            SetTimer(Some(hwnd), TRAY_TIMER, windows::Win32::UI::Input::KeyboardAndMouse::GetDoubleClickTime(), None);
                        }
                    }
                    Act::Slider | Act::Seek => {}
                    Act::MediaPrev => media::send(media::Cmd::Prev),
                    Act::MediaToggle => media::send(media::Cmd::Toggle),
                    Act::MediaNext => media::send(media::Cmd::Next),
                    Act::MediaShuffle => media::send(media::Cmd::Shuffle(!media::snap().shuffle)),
                    Act::MediaRepeat => media::send(media::Cmd::Repeat(media::next_repeat(media::snap().repeat))),
                    Act::OpenPlayer => {
                        dismiss_me(hwnd);
                        media::open_player();
                    }
                }
            }
            let _ = InvalidateRect(Some(hwnd), None, false);
            LRESULT(0)
        }
        WM_LBUTTONUP => {
            with_pop(|p| {
                if p.seeking {
                    p.seeking = false;
                    let _ = ReleaseCapture();
                    let (_, len) = media::position();
                    if len > 0.0 {
                        media::send(media::Cmd::Seek(p.seek_v as f64 * len));
                    }
                }
                if p.dragging {
                    p.dragging = false;
                    let _ = ReleaseCapture();
                }
            });
            LRESULT(0)
        }
        WM_DESTROY => {
            crate::popfx::forget(hwnd);
            let _ = KillTimer(Some(hwnd), 1);
            let _ = KillTimer(Some(hwnd), 2);
            close_sub();
            SUB_CB.with(|c| c.borrow_mut().take());
            MENU_CB.with(|c| c.borrow_mut().take());
            let p = POP.with(|p| p.try_borrow_mut().ok().and_then(|mut b| b.take()));
            if let Some(mut p) = p {
                CLOSED.with(|c| c.set((p.kind, now_ms())));
                p.back.free();
                for f in [p.f_big, p.f_med, p.f_small] {
                    let _ = DeleteObject(HGDIOBJ(f as *mut c_void));
                }
            }
            LRESULT(0)
        }
        _ => DefWindowProcW(hwnd, msg, wp, lp),
    }
}

fn seek_value(track: R, x: i32, s: f64) -> f32 {
    let (l, r) = (track.l as f64 + 6.0 * s, track.r as f64 - 6.0 * s);
    (((x as f64) - l) / (r - l)).clamp(0.0, 1.0) as f32
}

/// Close the popup with its fly-back (or fold-up) animation.
fn dismiss_me(hwnd: HWND) {
    close_sub();
    if let Some(kind) = POP.with(|p| p.try_borrow().ok().and_then(|b| b.as_ref().map(|x| x.kind))) {
        CLOSED.with(|c| c.set((kind, now_ms())));
    }
    crate::popfx::dismiss(hwnd);
}

// ============================================================================
//  Submenus: a row with `sub` rows opens them in a second little menu beside it when hovered.
//  It never takes the focus (the main menu stays active, so it doesn't close), and clicking a
//  row there flips its tick and calls the handler without closing anything.
// ============================================================================
struct Sub {
    hwnd: HWND,
    parent: usize, // id of the main-menu row it belongs to
    scale: f64,
    back: Back,
    w: i32,
    h: i32,
    items: Vec<MenuItem>,
    rows: Vec<(R, usize)>, // row rect, index into items
    hover: Option<usize>,
    hov: [f32; 5],
    hov_t: f64,
    f_med: isize,
}

thread_local! {
    static SUB: RefCell<Option<Sub>> = const { RefCell::new(None) };
    static SUB_DYING: RefCell<Vec<Sub>> = const { RefCell::new(Vec::new()) };
    static SUB_CB: RefCell<Option<std::rc::Rc<dyn Fn(usize)>>> = const { RefCell::new(None) };
}

fn register_sub(inst: HINSTANCE) {
    unsafe {
        let cls = WNDCLASSW {
            lpfnWndProc: Some(sub_proc),
            hInstance: inst,
            lpszClassName: w!("AWMSubmenu"),
            hCursor: LoadCursorW(None, IDC_ARROW).unwrap_or_default(),
            hbrBackground: CreateSolidBrush(colorref(BG)),
            ..zeroed()
        };
        RegisterClassW(&cls);
    }
}

/// [`open_menu`] with a handler for its submenus' rows (it gets the row's id each time one is
/// clicked; the menus stay open).
pub unsafe fn open_menu_sub(items: Vec<MenuItem>, at: (i32, i32), scale: f64, cb: Box<dyn FnOnce(usize)>, sub_cb: Box<dyn Fn(usize)>) {
    open_menu(items, at, scale, cb);
    SUB_CB.with(|c| *c.borrow_mut() = Some(std::rc::Rc::from(sub_cb)));
}

/// Fold the submenu away (if one is open).
fn close_sub() {
    if let Some(old) = SUB.with(|s| s.borrow_mut().take()) {
        let h = old.hwnd;
        SUB_DYING.with(|d| d.borrow_mut().push(old));
        crate::popfx::dismiss(h);
    }
}

fn sub_parent() -> Option<usize> {
    SUB.with(|s| s.borrow().as_ref().map(|x| x.parent))
}

/// The pointer's last few spots on the menu (screen px), for heading-toward-the-submenu.
const AIM_TIMER: usize = 3;
/// After a left click on a tray icon in the overflow popup, it stays up for the double-click
/// time (a second click there makes it a double-click), then closes.
const TRAY_TIMER: usize = 4;
const AIM_PAUSE_MS: u32 = 250;
thread_local! {
    static TRAIL: RefCell<Vec<(f32, f32)>> = const { RefCell::new(Vec::new()) };
    static AIM_OFF: Cell<bool> = const { Cell::new(false) };
}

/// Heading for the open submenu ("menu aim"): the pointer is inside the triangle from where it
/// was a moment ago to the submenu's two near corners, so the rows it crosses on the way don't
/// take the submenu away.
unsafe fn aiming(menu: RECT, p: (f32, f32)) -> bool {
    let Some(sr) = SUB.with(|s| s.borrow().as_ref().map(|x| x.hwnd)).map(|h| {
        let mut r = RECT::default();
        let _ = GetWindowRect(h, &mut r);
        r
    }) else {
        return false;
    };
    let from = TRAIL.with(|t| t.borrow().first().copied());
    let Some(a) = from else { return false };
    // the submenu's side that faces the menu
    let nx = if sr.left >= (menu.left + menu.right) / 2 { sr.left } else { sr.right } as f32;
    let (b, c) = ((nx, sr.top as f32 - 4.0), (nx, sr.bottom as f32 + 4.0));
    let side = |p: (f32, f32), q: (f32, f32), r: (f32, f32)| (q.0 - p.0) * (r.1 - p.1) - (q.1 - p.1) * (r.0 - p.0);
    let (d1, d2, d3) = (side(a, b, p), side(b, c, p), side(c, a, p));
    let neg = d1 < 0.0 || d2 < 0.0 || d3 < 0.0;
    let pos = d1 > 0.0 || d2 > 0.0 || d3 > 0.0;
    !(neg && pos) && (p.0 - a.0).abs() + (p.1 - a.1).abs() > 0.5
}

/// Open `items` beside the main menu's row `row` (screen coordinates).
unsafe fn open_sub(parent: usize, items: Vec<MenuItem>, row: R, menu: R, scale: f64) {
    if sub_parent() == Some(parent) {
        return;
    }
    close_sub();
    let inst = HINSTANCE(INST.with(|i| i.get()) as *mut c_void);
    let px = |v: f64| (v * scale).round() as i32;
    let f_med = make_font(px(13.0), 400);
    let hdc = GetDC(None);
    let old = SelectObject(hdc, HFONT(f_med as *mut c_void).into());
    let mut widest = 0;
    for it in &items {
        let wt: Vec<u16> = it.label.encode_utf16().collect();
        let mut sz = SIZE::default();
        let _ = GetTextExtentPoint32W(hdc, &wt, &mut sz);
        widest = widest.max(sz.cx);
    }
    SelectObject(hdc, old);
    ReleaseDC(None, hdc);
    let w = (widest + px(MENU_TEXT_L + 12.0 + 8.0)).max(px(150.0));
    let h = px(MENU_PAD * 2.0) + items.iter().map(|i| if i.sep { px(MENU_SEP) } else { px(MENU_ROW) }).sum::<i32>();
    let mons = monitors();
    let mon = mons.get(best_monitor(&mons, row)).map(|m| m.full).unwrap_or(R { l: 0, t: 0, r: 1920, b: 1080 });
    let (gap, m) = (px(4.0), px(6.0));
    // to the right of the menu, or to its left when there is no room
    let right = menu.r + gap + w <= mon.r - m;
    let x = if right { menu.r + gap } else { menu.l - gap - w };
    let y = (row.t - px(MENU_PAD)).clamp(mon.t + m, (mon.b - h - m).max(mon.t + m));
    let Ok(hwnd) = CreateWindowExW(
        WS_EX_TOOLWINDOW | WS_EX_TOPMOST | WS_EX_LAYERED | WS_EX_NOACTIVATE,
        w!("AWMSubmenu"),
        w!("AWM submenu"),
        WS_POPUP,
        x,
        y,
        w,
        h,
        None,
        None,
        Some(inst),
        None,
    ) else {
        let _ = DeleteObject(HGDIOBJ(f_med as *mut c_void));
        return;
    };
    SUB.with(|s| {
        *s.borrow_mut() = Some(Sub { hwnd, parent, scale, back: Back::new(w, h), w, h, items, rows: Vec::new(), hover: None, hov: [0.0; 5], hov_t: 0.0, f_med })
    });
    // it grows out of the row it belongs to
    let oy = ((row.t + row.b) / 2 - y) as f32;
    crate::popfx::bloom(hwnd, (x, y), (if right { 0.0 } else { w as f32 }, oy));
    let _ = ShowWindow(hwnd, SW_SHOWNOACTIVATE);
    let _ = UpdateWindow(hwnd);
}

unsafe fn paint_sub(p: &mut Sub) {
    let s = p.scale as f32;
    let d = |v: f32| (v * s).round() as i32;
    let cv = p.back.canvas();
    cv.fill(R { l: 0, t: 0, r: p.w, b: p.h }, BORDER);
    cv.rrect(R { l: 1, t: 1, r: p.w - 1, b: p.h - 1 }, ((crate::popfx::RADIUS * p.scale) as f32 - 1.0).max(0.0), BG, 1.0);
    let dc = p.back.dc;
    let pad = d(MENU_PAD as f32);
    let (row_h, sep_h) = (d(MENU_ROW as f32), d(MENU_SEP as f32));
    let mut y = pad;
    p.rows.clear();
    for (i, it) in p.items.iter().enumerate() {
        if it.sep {
            let ly = y + sep_h / 2;
            cv.fill(R { l: pad + d(6.0), t: ly, r: p.w - pad - d(6.0), b: ly + 1 }, BORDER);
            y += sep_h;
            continue;
        }
        let row = R { l: pad, t: y, r: p.w - pad, b: y + row_h };
        if it.checked {
            cv.check((row.l + d(14.0)) as f32, ((row.t + row.b) / 2) as f32, d(14.0) as f32, TEXT);
        }
        text(
            dc,
            p.f_med,
            &it.label,
            R { l: row.l + d(MENU_TEXT_L as f32), t: row.t, r: row.r - d(8.0), b: row.b },
            TEXT, // unticked rows are just as available: only the tick differs
            DT_LEFT | DT_VCENTER | DT_SINGLELINE | DT_END_ELLIPSIS,
        );
        p.rows.push((row, i));
        y += row_h;
    }
    // the hover highlight glides between rows and fades out when the pointer leaves
    let now = now_ms();
    let dt = if p.hov_t == 0.0 { 16.0 } else { (now - p.hov_t).clamp(0.0, 50.0) } as f32;
    p.hov_t = now;
    let k = |tau: f32| 1.0 - (-dt / tau).exp();
    let mut busy = false;
    match p.hover.and_then(|i| p.rows.iter().find(|r| r.1 == i).map(|r| r.0)) {
        Some(r) => {
            let t = [r.l as f32, r.t as f32, r.r as f32, r.b as f32];
            for j in 0..4 {
                if p.hov[4] < 0.01 {
                    p.hov[j] = t[j];
                } else {
                    p.hov[j] += (t[j] - p.hov[j]) * k(45.0);
                    if (t[j] - p.hov[j]).abs() > 0.3 {
                        busy = true;
                    } else {
                        p.hov[j] = t[j];
                    }
                }
            }
            p.hov[4] += (1.0 - p.hov[4]) * k(50.0);
            if p.hov[4] > 0.99 {
                p.hov[4] = 1.0;
            } else {
                busy = true;
            }
        }
        None => {
            if p.hov[4] > 0.0 {
                p.hov[4] += (0.0 - p.hov[4]) * k(60.0);
                if p.hov[4] < 0.02 {
                    p.hov[4] = 0.0;
                } else {
                    busy = true;
                }
            }
        }
    }
    if p.hov[4] > 0.0 {
        let h = p.hov;
        cv.rrect(R { l: h[0].round() as i32, t: h[1].round() as i32, r: h[2].round() as i32, b: h[3].round() as i32 }, d(6.0) as f32, c(255, 255, 255), 0.1 * h[4]);
    }
    if busy {
        SetTimer(Some(p.hwnd), 2, 15, None);
    }
    crate::popfx::present(p.hwnd, &p.back, p.scale);
}

fn with_sub<T>(hwnd: HWND, f: impl FnOnce(&mut Sub) -> T) -> Option<T> {
    SUB.with(|s| s.try_borrow_mut().ok().and_then(|mut b| b.as_mut().filter(|x| x.hwnd == hwnd).map(f)))
}

unsafe extern "system" fn sub_proc(hwnd: HWND, msg: u32, wp: WPARAM, lp: LPARAM) -> LRESULT {
    if crate::popfx::closing(hwnd) && matches!(msg, WM_LBUTTONDOWN | WM_LBUTTONUP | WM_MOUSEMOVE) {
        return LRESULT(0);
    }
    match msg {
        WM_MOUSEACTIVATE => LRESULT(MA_NOACTIVATE as isize),
        WM_ERASEBKGND => DefWindowProcW(hwnd, msg, wp, lp),
        WM_PAINT => {
            let mut ps = PAINTSTRUCT::default();
            let _ = BeginPaint(hwnd, &mut ps);
            with_sub(hwnd, |p| paint_sub(p));
            let _ = EndPaint(hwnd, &ps);
            LRESULT(0)
        }
        WM_TIMER => {
            if wp.0 == 2 {
                let _ = KillTimer(Some(hwnd), 2);
            }
            let _ = InvalidateRect(Some(hwnd), None, false);
            LRESULT(0)
        }
        WM_MOUSEMOVE => {
            let (x, y) = xy(lp);
            with_sub(hwnd, |p| p.hover = p.rows.iter().find(|r| r.0.contains(x, y)).map(|r| r.1));
            use windows::Win32::UI::Input::KeyboardAndMouse::{TrackMouseEvent, TME_LEAVE, TRACKMOUSEEVENT};
            let mut tme = TRACKMOUSEEVENT { cbSize: std::mem::size_of::<TRACKMOUSEEVENT>() as u32, dwFlags: TME_LEAVE, hwndTrack: hwnd, dwHoverTime: 0 };
            let _ = TrackMouseEvent(&mut tme);
            let _ = InvalidateRect(Some(hwnd), None, false);
            LRESULT(0)
        }
        0x02A3 => {
            // WM_MOUSELEAVE
            with_sub(hwnd, |p| p.hover = None);
            let _ = InvalidateRect(Some(hwnd), None, false);
            LRESULT(0)
        }
        WM_LBUTTONDOWN => {
            let (x, y) = xy(lp);
            let id = with_sub(hwnd, |p| {
                let i = p.rows.iter().find(|r| r.0.contains(x, y)).map(|r| r.1)?;
                let it = p.items.get_mut(i)?;
                it.checked = !it.checked;
                Some((it.id, it.checked))
            })
            .flatten();
            if let Some((id, checked)) = id {
                // the parent menu keeps the new tick too: the submenu is built again from it
                // each time it reopens, and a stale tick there would toggle the wrong way
                if let Some(parent) = sub_parent() {
                    with_pop(|p| {
                        if let Some(row) = p.menu.iter_mut().find(|i| i.id == parent).and_then(|i| i.sub.iter_mut().find(|s| s.id == id)) {
                            row.checked = checked;
                        }
                    });
                }
                if let Some(cb) = SUB_CB.with(|c| c.borrow().clone()) {
                    cb(id);
                }
            }
            let _ = InvalidateRect(Some(hwnd), None, false);
            LRESULT(0)
        }
        WM_DESTROY => {
            crate::popfx::forget(hwnd);
            let _ = KillTimer(Some(hwnd), 2);
            let mine = SUB.with(|s| {
                let mut s = s.borrow_mut();
                if s.as_ref().map(|x| x.hwnd == hwnd).unwrap_or(false) {
                    s.take()
                } else {
                    None
                }
            });
            let gone = mine.or_else(|| {
                SUB_DYING.with(|d| {
                    let mut d = d.borrow_mut();
                    d.iter().position(|x| x.hwnd == hwnd).map(|i| d.remove(i))
                })
            });
            if let Some(mut p) = gone {
                p.back.free();
                let _ = DeleteObject(HGDIOBJ(p.f_med as *mut c_void));
            }
            LRESULT(0)
        }
        _ => DefWindowProcW(hwnd, msg, wp, lp),
    }
}
