//! The settings window: every module and option with an on/off switch. Opens from the tray icon,
//! from the "AWM" Start-menu shortcut (a second launch of awm.exe), or from AWM's own Start.
//! It blooms open from its centre and folds back when closed, like the other AWM cards.
use std::cell::{Cell, RefCell};
use std::ffi::c_void;
use std::mem::zeroed;
use std::sync::atomic::Ordering;

use windows::core::w;
use windows::Win32::Foundation::*;
use windows::Win32::Graphics::Gdi::*;
use windows::Win32::UI::Input::KeyboardAndMouse::{ReleaseCapture, SetCapture};
use windows::Win32::UI::WindowsAndMessaging::*;

use crate::canvas::*;
use crate::config;
use crate::util::*;

const BG: Col = c(32, 32, 32);
const CARD: Col = c(44, 44, 44);
const BORDER: Col = c(74, 74, 74);
const TEXT: Col = c(242, 242, 242);
const DIM: Col = c(150, 150, 150);
const ON: Col = c(236, 236, 236);
const RED: Col = c(214, 62, 54);

const COL_W: f64 = 400.0; // each of the two columns
const PAD: f64 = 20.0; // around the edge, and between the columns
const W: f64 = PAD + COL_W + PAD + COL_W + PAD;
const ROW_H: f64 = 46.0; // rows of a section sit together in one card
const MAIN_H: f64 = 52.0; // a module's own switch, on top of its options
const INDENT: f64 = 14.0; // those stand in a bit
const FLASH_MS: f64 = 900.0; // a switch that is in the way of what was clicked flashes red
const MASTER_H: f64 = 56.0; // the AWM on/off card above the sections
const SEC_GAP: f64 = 12.0; // after each section's card

#[derive(Clone, Copy, PartialEq)]
enum Key {
    Flick,
    Taskbar,
    Start,
    EzImage,
    EzFiles,
    EzGifs,
    EzLinks,
    SmallQs,
    EzEdit,
    EzExpire,
    EzPause,
    Previews,
    Progress,
    Off,
    Hibernate,
    Autostart,
    StartFirst,
    Admin,
    NativeHidden,
}

struct Row {
    key: Key,
    title: &'static str,
    desc: &'static str,
}

/// A card: a module's own switch with its options under it, or just options (`General`).
struct Module {
    main: Option<Row>,
    label: &'static str,
    /// where each screen's taskbar is
    places: bool,
    opts: &'static [Row],
}

const TASKBAR: Module = Module {
    main: Some(Row { key: Key::Taskbar, title: "Taskbar", desc: "AWM's taskbars in place of the Windows ones" }),
    label: "",
    places: true,
    opts: TASKBAR_OPTS,
};
const START: Module = Module { main: Some(Row { key: Key::Start, title: "Start", desc: "Windows key and Start button open AWM's Start" }), label: "", places: false, opts: START_OPTS };
const FLICK: Module = Module { main: Some(Row { key: Key::Flick, title: "Flick windows", desc: "Throw windows to move, maximise or minimise them" }), label: "", places: false, opts: &[] };
const EZ: Module = Module { main: Some(Row { key: Key::EzImage, title: "EZ Image", desc: "Keeps copied images, and a snip button on the taskbar" }), label: "", places: false, opts: EZ_OPTS };
const OTHER: Module = Module { main: None, label: "GENERAL", places: false, opts: GENERAL };
/// The two columns of the window.
const COLUMNS: [&[Module]; 2] = [&[TASKBAR, START, FLICK], &[EZ, OTHER]];

const TASKBAR_OPTS: &[Row] = &[
    Row { key: Key::Previews, title: "Window previews", desc: "Live previews when you hover an app on the taskbar" },
    Row { key: Key::Progress, title: "Progress bars", desc: "Downloads show their progress on the app's underline" },
    Row { key: Key::SmallQs, title: "Small quick settings icons", desc: "Right-click one on the taskbar to change just that" },
    Row { key: Key::NativeHidden, title: "Hide the Windows taskbars", desc: "Keep them out of the way while AWM's are on" },
];
const START_OPTS: &[Row] = &[Row { key: Key::Hibernate, title: "Hibernate button", desc: "Next to Sleep. Turns on hibernation if needed" }];
const EZ_OPTS: &[Row] = &[
    Row { key: Key::EzEdit, title: "Open snips in the editor", desc: "Right after you take one, not for images you copy" },
    Row { key: Key::EzFiles, title: "Keep copied image files", desc: "Copying a .png or .jpg in Explorer adds it too" },
    Row { key: Key::EzGifs, title: "Copy GIFs that move", desc: "Gets the one you copied in a browser, ready to paste" },
    Row { key: Key::EzLinks, title: "Copy media from links", desc: "A link to an image, GIF or video gives you the file" },
    Row { key: Key::EzExpire, title: "Delete after 60 minutes", desc: "Counted from each image's last edit; pinned ones stay" },
    Row { key: Key::EzPause, title: "Pause", desc: "Don't keep copied images for now" },
];
const GENERAL: &[Row] = &[
    Row { key: Key::Autostart, title: "Start with Windows", desc: "Open AWM when you sign in" },
    Row { key: Key::StartFirst, title: "Start before other apps", desc: "Windows opens them one by one: be the first" },
    Row { key: Key::Admin, title: "Run as administrator", desc: "For windows like Task Manager. May ask at every start" },
];

fn modules() -> impl Iterator<Item = &'static Module> {
    COLUMNS.into_iter().flatten()
}

fn module_h(m: &Module, screens: usize) -> f64 {
    let own = if m.main.is_some() { MAIN_H } else { 26.0 };
    own + (m.opts.len() + if m.places { screens.max(1) } else { 0 }) as f64 * ROW_H + SEC_GAP
}

/// The switch that has to be on before `h` does anything, when that is off: AWM's own, or the
/// module's.
fn held_back(h: Hot, on: impl Fn(Key) -> bool) -> Option<Key> {
    if matches!(h, Hot::Close | Hot::Row(Key::Off)) {
        return None;
    }
    if !on(Key::Off) {
        return Some(Key::Off);
    }
    let of = modules().find(|m| match h {
        Hot::Row(k) => m.opts.iter().any(|r| r.key == k),
        _ => m.places,
    })?;
    of.main.as_ref().map(|r| r.key).filter(|k| !on(*k))
}

fn get(k: Key) -> bool {
    match k {
        Key::Flick => crate::flick::ENABLED.load(Ordering::Relaxed),
        Key::Taskbar => crate::taskbar::menu_state().enabled,
        Key::Start => crate::start::ENABLED.load(Ordering::Relaxed),
        Key::EzImage => crate::ezimage::ENABLED.load(Ordering::Relaxed),
        Key::EzFiles => crate::ezimage::FILES.load(Ordering::Relaxed),
        Key::EzGifs => crate::ezimage::GIFS.load(Ordering::Relaxed),
        Key::EzLinks => crate::ezimage::LINKS.load(Ordering::Relaxed),
        Key::EzEdit => crate::ezimage::EDIT_SNIPS.load(Ordering::Relaxed),
        Key::EzExpire => crate::ezimage::EXPIRE_MIN.load(Ordering::Relaxed) > 0,
        Key::EzPause => crate::ezimage::PAUSED.load(Ordering::Relaxed),
        Key::Previews => crate::hovercard::PREVIEWS.load(Ordering::Relaxed),
        Key::Progress => crate::progress::running(),
        Key::Autostart => crate::startup::wanted(),
        Key::StartFirst => crate::startup::first(),
        Key::SmallQs => crate::taskbar::all_small(),
        Key::Admin => crate::admin::WANTED.load(Ordering::Relaxed),
        Key::Off => !crate::util::awm_off(),
        Key::Hibernate => crate::start::HIBERNATE.load(Ordering::Relaxed),
        Key::NativeHidden => crate::taskbar::menu_state().native_hidden,
    }
}

fn toggle(k: Key) {
    let on = !get(k);
    let b = |v: bool| if v { "true" } else { "false" };
    match k {
        Key::Flick => {
            crate::flick::ENABLED.store(on, Ordering::Relaxed);
            config::ini_set("flick", b(on));
        }
        Key::Taskbar => crate::taskbar::command(crate::taskbar::ID_TOGGLE),
        Key::NativeHidden => crate::taskbar::command(crate::taskbar::ID_NATIVE),
        Key::Start => {
            crate::start::ENABLED.store(on, Ordering::Relaxed);
            config::ini_set("start_menu", b(on));
        }
        Key::EzFiles => {
            crate::ezimage::FILES.store(on, Ordering::Relaxed);
            config::ini_set("ez_files", b(on));
        }
        Key::EzGifs => {
            crate::ezimage::GIFS.store(on, Ordering::Relaxed);
            config::ini_set("ez_gifs", b(on));
        }
        Key::EzLinks => {
            crate::ezimage::LINKS.store(on, Ordering::Relaxed);
            config::ini_set("ez_links", b(on));
        }
        Key::EzEdit => {
            crate::ezimage::EDIT_SNIPS.store(on, Ordering::Relaxed);
            config::ini_set("ez_edit", b(on));
        }
        Key::EzExpire => {
            let m = if on { 60 } else { 0 };
            crate::ezimage::EXPIRE_MIN.store(m, Ordering::Relaxed);
            config::ini_set("ez_expire_min", &m.to_string());
        }
        Key::EzPause => crate::ezimage::set_paused(on),
        Key::EzImage => {
            crate::ezimage::ENABLED.store(on, Ordering::Relaxed);
            config::ini_set("ez_image", b(on));
            crate::taskbar::ez_changed();
        }
        Key::Previews => {
            crate::hovercard::PREVIEWS.store(on, Ordering::Relaxed);
            config::ini_set("previews", b(on));
        }
        Key::Progress => {
            if on {
                crate::progress::start();
            } else {
                crate::progress::stop();
            }
            config::ini_set("progress", b(on));
        }
        Key::Admin => crate::admin::set_wanted(on),
        Key::Autostart => {
            crate::startup::set_wanted(on);
            config::ini_set("autostart", b(on));
        }
        Key::SmallQs => crate::taskbar::set_all_small(on),
        Key::StartFirst => {
            crate::startup::set_first(on);
            config::ini_set("start_first", b(on));
        }
        Key::Off => crate::tray::set_off(!on),
        Key::Hibernate => {
            crate::start::HIBERNATE.store(on, Ordering::Relaxed);
            if on {
                crate::start::enable_hibernation();
            }
            config::ini_set("start_hibernate", b(on));
        }
    }
}

#[derive(Clone, Copy, PartialEq)]
enum Hot {
    Row(Key),
    /// a screen's taskbar placement: (monitor, k), k = 0 off, 1..=4 left/top/right/bottom
    Place(usize, usize),
    Close,
}

const PLACES: [&str; 5] = ["Off", "Left", "Top", "Right", "Bottom"];

/// The connected screens, left to right: (monitor index, its rect, main or not).
fn screens() -> Vec<(usize, R, bool)> {
    let mut v: Vec<(usize, R, bool)> = monitors().iter().enumerate().map(|(i, m)| (i, m.full, m.primary)).collect();
    v.sort_by_key(|x| (x.1.l, x.1.t));
    v
}

/// Where each screen's bar is, as a PLACES index.
fn placement(mon: usize) -> usize {
    use crate::taskbar::Edge;
    let st = crate::taskbar::menu_state();
    if !st.enabled {
        return 0;
    }
    match st.bars.get(mon).copied().flatten() {
        Some(Edge::Left) => 1,
        Some(Edge::Top) => 2,
        Some(Edge::Right) => 3,
        Some(Edge::Bottom) => 4,
        None => 0,
    }
}

struct Set {
    hwnd: HWND,
    scale: f64,
    back: Back,
    w: i32,
    h: i32,
    hits: Vec<(R, Hot)>,
    hover: Option<Hot>,
    last: Option<Hot>,
    hov: [f32; 5],
    sw: Vec<(Key, f32)>, // each switch's knob position, gliding to its state
    seg: Vec<(usize, f32)>, // each screen's placement highlight, gliding to its choice
    t: f64,
    flash: Option<(Key, f64)>, // the switch that flashes, and since when
    drag: Option<(i32, i32)>, // header drag: pointer offset from the window's corner
    f_big: isize,
    f_main: isize,
    f_med: isize,
    f_small: isize,
    f_label: isize,
}

thread_local! {
    static SET: RefCell<Option<Set>> = const { RefCell::new(None) };
    static INST: Cell<isize> = const { Cell::new(0) };
}

pub fn init(inst: HINSTANCE) {
    unsafe {
        INST.with(|i| i.set(inst.0 as isize));
        let icon = crate::tray::star_icon(32);
        let cls = WNDCLASSW {
            lpfnWndProc: Some(proc_),
            hInstance: inst,
            lpszClassName: w!("AWMSettings"),
            hCursor: LoadCursorW(None, IDC_ARROW).unwrap_or_default(),
            hIcon: icon,
            hbrBackground: CreateSolidBrush(colorref(BG)),
            ..zeroed()
        };
        RegisterClassW(&cls);
    }
}

fn height_dip() -> f64 {
    let n = monitors().len();
    let tallest = COLUMNS.iter().map(|c| c.iter().map(|m| module_h(m, n)).sum::<f64>()).fold(0.0, f64::max);
    76.0 + MASTER_H + SEC_GAP + tallest + 30.0
}

/// Open the settings (or bring them to the front if they are open).
pub fn open() {
    unsafe {
        if let Some(h) = SET.with(|s| s.borrow().as_ref().map(|x| x.hwnd)) {
            if !crate::popfx::closing(h) {
                let _ = SetForegroundWindow(h);
                return;
            }
        }
        let inst = HINSTANCE(INST.with(|i| i.get()) as *mut c_void);
        let mut pt = POINT::default();
        let _ = GetCursorPos(&mut pt);
        let mons = monitors();
        let mi = best_monitor(&mons, R { l: pt.x, t: pt.y, r: pt.x + 1, b: pt.y + 1 });
        let (mon, dpi) = mons.get(mi).map(|m| (m.work, m.dpi)).unwrap_or((R { l: 0, t: 0, r: 1920, b: 1040 }, 96));
        let scale = dpi.max(96) as f64 / 96.0;
        let (w, h) = ((W * scale).round() as i32, (height_dip() * scale).round() as i32);
        let x = mon.l + (mon.w() - w) / 2;
        let y = (mon.t + (mon.h() - h) / 2).max(mon.t);
        let Ok(hwnd) = CreateWindowExW(WS_EX_LAYERED | WS_EX_APPWINDOW, w!("AWMSettings"), w!("AWM settings"), WS_POPUP, x, y, w, h, None, None, Some(inst), None) else {
            return;
        };
        let big = crate::tray::star_icon(32);
        let small = crate::tray::star_icon(16);
        SendMessageW(hwnd, WM_SETICON, Some(WPARAM(ICON_BIG as usize)), Some(LPARAM(big.0 as isize)));
        SendMessageW(hwnd, WM_SETICON, Some(WPARAM(ICON_SMALL as usize)), Some(LPARAM(small.0 as isize)));
        let px = |v: f64| (v * scale).round() as i32;
        let sw = modules().flat_map(|m| m.main.iter().chain(m.opts)).map(|r| (r.key, if get(r.key) { 1.0 } else { 0.0 })).collect();
        SET.with(|s| {
            *s.borrow_mut() = Some(Set {
                hwnd,
                scale,
                back: Back::new(w, h),
                w,
                h,
                hits: Vec::new(),
                hover: None,
                last: None,
                hov: [0.0; 5],
                sw,
                seg: screens().iter().map(|x| (x.0, placement(x.0) as f32)).collect(),
                t: 0.0,
                flash: None,
                drag: None,
                f_big: make_font(px(22.0), 700),
                f_main: make_font(px(16.0), 700),
                f_med: make_font(px(14.0), 600),
                f_small: make_font(px(12.0), 400),
                f_label: make_font(px(11.0), 700),
            })
        });
        crate::popfx::bloom(hwnd, (x, y), (w as f32 / 2.0, h as f32 / 2.0));
        let _ = ShowWindow(hwnd, SW_SHOW);
        let _ = SetForegroundWindow(hwnd);
    }
}

fn mix(a: Col, b: Col, t: f32) -> Col {
    let ch = |sh: u32| {
        let (x, y) = (((a >> sh) & 255) as f32, ((b >> sh) & 255) as f32);
        ((x + (y - x) * t.clamp(0.0, 1.0)).round() as u32) << sh
    };
    ch(16) | ch(8) | ch(0)
}

/// How red a switch is `ms` after a click on something it holds back: three flashes.
fn flash_at(ms: f64) -> f32 {
    if !(0.0..FLASH_MS).contains(&ms) {
        return 0.0;
    }
    (ms / FLASH_MS * 3.0 * std::f64::consts::PI).sin().powi(2) as f32
}

/// A row's switch at the right of `r`: its knob glides, the track brightens as it turns on.
/// `red` (0..1) is how red it flashes. True while it is still moving.
fn switch(sw: &mut Vec<(Key, f32)>, cv: &crate::canvas::Canvas, key: Key, on: bool, r: R, sw_w: i32, sh: i32, fade: f32, red: f32, k: f32, s: f32) -> bool {
    let target = if on { 1.0 } else { 0.0 };
    let mut busy = false;
    let v = match sw.iter_mut().find(|x| x.0 == key) {
        Some(x) => {
            x.1 += (target - x.1) * k;
            if (target - x.1).abs() < 0.01 {
                x.1 = target;
            } else {
                busy = true;
            }
            x.1
        }
        None => target,
    };
    let sl = r.r - (14.0 * s).round() as i32 - sw_w;
    let scy = (r.t + r.b) / 2;
    let track = R { l: sl, t: scy - sh / 2, r: sl + sw_w, b: scy + sh / 2 };
    cv.rrect(track, sh as f32 / 2.0, mix(mix(BG, mix(c(78, 78, 78), ON, v), fade), RED, red), 1.0);
    let kx = sl as f32 + sh as f32 / 2.0 + v * (sw_w - sh) as f32;
    cv.disc(kx, scy as f32, sh as f32 / 2.0 - 3.0 * s, mix(BG, mix(c(196, 196, 196), c(36, 36, 36), v), fade), 1.0);
    busy
}

unsafe fn paint(p: &mut Set) {
    let s = p.scale as f32;
    let d = |v: f64| (v * p.scale).round() as i32;
    let now = now_ms();
    let dt = if p.t == 0.0 { 16.0 } else { (now - p.t).clamp(0.0, 50.0) } as f32;
    p.t = now;
    let k = |tau: f32| 1.0 - (-dt / tau).exp();
    let mut busy = false;
    let cv = p.back.canvas();
    let dc = p.back.dc;
    cv.fill(R { l: 0, t: 0, r: p.w, b: p.h }, BORDER);
    cv.rrect(R { l: 1, t: 1, r: p.w - 1, b: p.h - 1 }, ((crate::popfx::RADIUS * p.scale) as f32 - 1.0).max(0.0), BG, 1.0);
    p.hits.clear();
    let pad = d(PAD);

    // header: the red star, the name, and a close button
    // AWM's logo, kept loaded at the size it is drawn
    let lsz = d(32.0);
    thread_local! { static LOGO: std::cell::Cell<(i32, isize)> = const { std::cell::Cell::new((0, 0)) }; }
    let logo = LOGO.with(|c| {
        let (z, h) = c.get();
        if z == lsz && h != 0 {
            return h;
        }
        if h != 0 {
            let _ = DestroyIcon(HICON(h as *mut c_void));
        }
        let h = crate::tray::star_icon(lsz).0 as isize;
        c.set((lsz, h));
        h
    });
    let _ = DrawIconEx(dc, pad + d(14.0) - lsz / 2, d(38.0) - lsz / 2, HICON(logo as *mut c_void), lsz, lsz, 0, None, DI_NORMAL);
    let tx = pad + d(38.0);
    text(dc, p.f_big, "AWM", R { l: tx, t: d(18.0), r: p.w - d(60.0), b: d(42.0) }, TEXT, DT_LEFT | DT_BOTTOM | DT_SINGLELINE);
    text(dc, p.f_small, "Arch's Windows Mods", R { l: tx, t: d(42.0), r: p.w - d(60.0), b: d(60.0) }, DIM, DT_LEFT | DT_TOP | DT_SINGLELINE);
    let close = R { l: p.w - pad - d(28.0), t: d(16.0), r: p.w - pad + d(4.0), b: d(48.0) };
    let (cx, cy, cr) = ((close.l + close.r) as f32 / 2.0, (close.t + close.b) as f32 / 2.0, 5.5 * s);
    cv.line(cx - cr, cy - cr, cx + cr, cy + cr, 1.6 * s, TEXT, 1.0);
    cv.line(cx - cr, cy + cr, cx + cr, cy - cr, 1.6 * s, TEXT, 1.0);
    p.hits.push((close, Hot::Close));

    let since = p.flash.map(|f| now - f.1).unwrap_or(FLASH_MS);
    if since >= FLASH_MS {
        p.flash = None;
    }
    busy |= p.flash.is_some();
    let flash = p.flash;
    let red = |key: Key| flash.filter(|f| f.0 == key).map_or(0.0, |_| flash_at(since));
    let awm_on = get(Key::Off);
    let mut y = d(76.0);
    // AWM as a whole, on its own above everything else
    {
        let r = R { l: pad, t: y, r: p.w - pad, b: y + d(MASTER_H) };
        cv.rrect(r, 10.0 * s, CARD, 1.0);
        let sw_w = d(42.0);
        let tr = r.r - d(14.0) - sw_w - d(12.0);
        text(dc, p.f_med, if awm_on { "AWM is on" } else { "AWM is off" }, R { l: r.l + d(14.0), t: r.t + d(8.0), r: tr, b: r.t + d(29.0) }, TEXT, DT_LEFT | DT_BOTTOM | DT_SINGLELINE | DT_END_ELLIPSIS);
        let desc = if awm_on { "Off puts Windows back to normal; every setting is kept" } else { "Windows is back to normal. Turn on to bring AWM back" };
        text(dc, p.f_small, desc, R { l: r.l + d(14.0), t: r.t + d(31.0), r: tr, b: r.b - d(6.0) }, DIM, DT_LEFT | DT_TOP | DT_SINGLELINE | DT_END_ELLIPSIS);
        busy |= switch(&mut p.sw, &cv, Key::Off, awm_on, r, sw_w, d(22.0), 1.0, red(Key::Off), k(55.0), s);
        p.hits.push((r, Hot::Row(Key::Off)));
        y = r.b + d(SEC_GAP);
    }
    // two columns of sections under the AWM card
    let top = y;
    let mut bottom = y;
    for (ci, col) in COLUMNS.iter().enumerate() {
        let cl = pad + ci as i32 * (d(COL_W) + pad);
        let cr = cl + d(COL_W);
        let mut y = top;
        for m in col.iter() {
            let list = if m.places { screens() } else { Vec::new() };
            // what is under a switch that is off fades back, and everything does while AWM is off
            let main_on = m.main.as_ref().is_none_or(|r| get(r.key));
            let fade_main = if awm_on { 1.0 } else { 0.45 };
            let fade = if awm_on && main_on { 1.0 } else { 0.45 };
            if m.main.is_none() {
                text(dc, p.f_label, m.label, R { l: cl + d(4.0), t: y, r: cr, b: y + d(22.0) }, DIM, DT_LEFT | DT_VCENTER | DT_SINGLELINE);
                y += d(26.0);
            }
            let main_h = if m.main.is_some() { d(MAIN_H) } else { 0 };
            let card = R { l: cl, t: y, r: cr, b: y + main_h + d(ROW_H) * (m.opts.len() + list.len()) as i32 };
            cv.rrect(card, 10.0 * s, CARD, 1.0);
            let sw_w = d(36.0);
            let tr = cr - d(14.0) - sw_w - d(12.0);
            if let Some(row) = &m.main {
                let r = R { l: cl, t: y, r: cr, b: y + main_h };
                text(dc, p.f_main, row.title, R { l: r.l + d(14.0), t: r.t + d(5.0), r: tr, b: r.t + d(27.0) }, mix(BG, TEXT, fade_main), DT_LEFT | DT_BOTTOM | DT_SINGLELINE | DT_END_ELLIPSIS);
                text(dc, p.f_small, row.desc, R { l: r.l + d(14.0), t: r.t + d(28.0), r: tr, b: r.b - d(4.0) }, mix(BG, DIM, fade_main), DT_LEFT | DT_TOP | DT_SINGLELINE | DT_END_ELLIPSIS);
                busy |= switch(&mut p.sw, &cv, row.key, main_on, r, sw_w, d(19.0), fade_main, red(row.key), k(55.0), s);
                p.hits.push((r, Hot::Row(row.key)));
                y = r.b;
            }
            let tl = cl + d(14.0) + if m.main.is_some() { d(INDENT) } else { 0 };
            let line = |r: R| {
                if r.t > card.t {
                    cv.fill(R { l: tl, t: r.t, r: r.r - d(14.0), b: r.t + 1 }, c(56, 56, 56));
                }
            };
            // where each screen's taskbar is; "Off" on every screen gives the Windows taskbar back
                for (si, (mon, full, main)) in list.iter().enumerate() {
                    let r = R { l: cl, t: y, r: cr, b: y + d(ROW_H) };
                    line(r);
                    let seg_w = d(44.0);
                    let sl = r.r - d(12.0) - seg_w * 5;
                    let title = if *main { format!("Screen {} (main)", si + 1) } else { format!("Screen {}", si + 1) };
                    text(dc, p.f_med, &title, R { l: tl, t: r.t + d(5.0), r: sl - d(8.0), b: r.t + d(24.0) }, mix(BG, TEXT, fade), DT_LEFT | DT_BOTTOM | DT_SINGLELINE | DT_END_ELLIPSIS);
                    let size = format!("{} \u{00D7} {}", full.w(), full.h());
                    text(dc, p.f_small, &size, R { l: tl, t: r.t + d(25.0), r: sl - d(8.0), b: r.b - d(4.0) }, mix(BG, DIM, fade), DT_LEFT | DT_TOP | DT_SINGLELINE | DT_END_ELLIPSIS);
                    // the choices, and a highlight that glides to the chosen one
                    let cur = placement(*mon) as f32;
                    let pos = match p.seg.iter_mut().find(|x| x.0 == *mon) {
                        Some(x) => {
                            x.1 += (cur - x.1) * k(55.0);
                            if (cur - x.1).abs() < 0.01 {
                                x.1 = cur;
                            } else {
                                busy = true;
                            }
                            x.1
                        }
                        None => {
                            p.seg.push((*mon, cur));
                            cur
                        }
                    };
                    let (st, sb) = (r.t + d(10.0), r.b - d(10.0));
                    cv.rrect(R { l: sl, t: st, r: sl + seg_w * 5, b: sb }, (sb - st) as f32 / 2.0, mix(BG, c(34, 34, 34), fade), 1.0);
                    let hl = sl as f32 + pos * seg_w as f32;
                    cv.rrect(R { l: (hl + 2.0 * s).round() as i32, t: st + d(2.0), r: (hl + seg_w as f32 - 2.0 * s).round() as i32, b: sb - d(2.0) }, (sb - st) as f32 / 2.0 - 2.0 * s, mix(BG, ON, fade), 1.0);
                    for (i, name) in PLACES.iter().enumerate() {
                        let sr = R { l: sl + seg_w * i as i32, t: st, r: sl + seg_w * (i as i32 + 1), b: sb };
                        let near = 1.0 - (pos - i as f32).abs().min(1.0);
                        let col = mix(mix(BG, TEXT, fade), c(30, 30, 30), near);
                        text(dc, p.f_small, name, sr, col, DT_CENTER | DT_VCENTER | DT_SINGLELINE);
                        p.hits.push((sr, Hot::Place(*mon, i)));
                    }
                    y += d(ROW_H);
                }
            for row in m.opts {
                let r = R { l: cl, t: y, r: cr, b: y + d(ROW_H) };
                line(r);
                text(dc, p.f_med, row.title, R { l: tl, t: r.t + d(5.0), r: tr, b: r.t + d(24.0) }, mix(BG, TEXT, fade), DT_LEFT | DT_BOTTOM | DT_SINGLELINE | DT_END_ELLIPSIS);
                text(dc, p.f_small, row.desc, R { l: tl, t: r.t + d(25.0), r: tr, b: r.b - d(4.0) }, mix(BG, DIM, fade), DT_LEFT | DT_TOP | DT_SINGLELINE | DT_END_ELLIPSIS);
                busy |= switch(&mut p.sw, &cv, row.key, get(row.key), r, sw_w, d(19.0), fade, 0.0, k(55.0), s);
                p.hits.push((r, Hot::Row(row.key)));
                y = r.b;
            }
            y += d(SEC_GAP);
        }
        bottom = bottom.max(y);
    }
    let y = bottom;
    text(dc, p.f_small, "Changes apply straight away and are saved.", R { l: pad, t: y, r: p.w - pad, b: y + d(22.0) }, c(110, 110, 110), DT_CENTER | DT_VCENTER | DT_SINGLELINE);

    // the gliding hover highlight
    match p.hover.or(p.last).and_then(|h| p.hits.iter().find(|x| x.1 == h)).map(|x| x.0) {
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
            let want = if p.hover.is_some() { 1.0 } else { 0.0 };
            p.hov[4] += (want - p.hov[4]) * k(60.0);
            if (want - p.hov[4]).abs() < 0.01 {
                p.hov[4] = want;
            } else {
                busy = true;
            }
        }
        None => p.hov[4] = 0.0,
    }
    if p.hov[4] > 0.0 {
        let h = p.hov;
        cv.rrect(R { l: h[0].round() as i32, t: h[1].round() as i32, r: h[2].round() as i32, b: h[3].round() as i32 }, 8.0 * s, c(255, 255, 255), 0.06 * h[4]);
    }
    if busy {
        SetTimer(Some(p.hwnd), 2, 15, None);
    }
    crate::popfx::present(p.hwnd, &p.back, p.scale);
}

fn with_set<T>(f: impl FnOnce(&mut Set) -> T) -> Option<T> {
    SET.with(|s| s.try_borrow_mut().ok().and_then(|mut b| b.as_mut().map(f)))
}

fn redraw() {
    with_set(|p| unsafe { paint(p) });
}

/// Something was changed from elsewhere (the tray menu): show it, if the window is open.
pub fn refresh() {
    redraw();
}

fn xy(lp: LPARAM) -> (i32, i32) {
    ((lp.0 & 0xFFFF) as i16 as i32, ((lp.0 >> 16) & 0xFFFF) as i16 as i32)
}

unsafe extern "system" fn proc_(hwnd: HWND, msg: u32, wp: WPARAM, lp: LPARAM) -> LRESULT {
    if crate::popfx::closing(hwnd) && matches!(msg, WM_LBUTTONDOWN | WM_LBUTTONUP | WM_KEYDOWN | WM_MOUSEMOVE) {
        return LRESULT(0);
    }
    match msg {
        WM_ERASEBKGND => DefWindowProcW(hwnd, msg, wp, lp),
        WM_PAINT => {
            let mut ps = PAINTSTRUCT::default();
            let _ = BeginPaint(hwnd, &mut ps);
            redraw();
            let _ = EndPaint(hwnd, &ps);
            LRESULT(0)
        }
        WM_TIMER => {
            let _ = KillTimer(Some(hwnd), wp.0);
            redraw();
            LRESULT(0)
        }
        WM_KEYDOWN => {
            if wp.0 == 0x1B {
                crate::popfx::dismiss(hwnd);
            }
            LRESULT(0)
        }
        m if m == WM_APP + 0x78 => {
            // test: save what the window draws (its own pixels only) as a PNG next to the log
            SET.with(|s| {
                if let Some(p) = s.borrow().as_ref() {
                    let px: Vec<u8> = p.back.px().iter().flat_map(|&c| [(c & 0xFF) as u8, (c >> 8 & 0xFF) as u8, (c >> 16 & 0xFF) as u8, 255]).collect();
                    if let Some(dir) = crate::util::log_path().as_deref().and_then(|log| std::path::Path::new(log).parent()) {
                        let _ = crate::ezimage::save_png(&dir.join("settings-test.png"), &px, p.w as u32, p.h as u32);
                    }
                }
            });
            LRESULT(0)
        }
        WM_MOUSEMOVE => {
            let (x, y) = xy(lp);
            let moving = with_set(|p| {
                if let Some((ox, oy)) = p.drag {
                    let mut pt = POINT::default();
                    let _ = GetCursorPos(&mut pt);
                    crate::popfx::moved(p.hwnd, (pt.x - ox, pt.y - oy));
                    return true;
                }
                let h = p.hits.iter().find(|h| h.0.contains(x, y)).map(|h| h.1);
                if h != p.hover {
                    p.hover = h;
                    if h.is_some() {
                        p.last = h;
                    }
                    let mut tme = TRACKMOUSEEVENT { cbSize: size_of::<TRACKMOUSEEVENT>() as u32, dwFlags: TME_LEAVE, hwndTrack: p.hwnd, dwHoverTime: 0 };
                    let _ = TrackMouseEvent(&mut tme);
                }
                false
            })
            .unwrap_or(false);
            if !moving {
                redraw();
            }
            LRESULT(0)
        }
        0x02A3 => {
            // WM_MOUSELEAVE
            with_set(|p| p.hover = None);
            redraw();
            LRESULT(0)
        }
        WM_LBUTTONDOWN => {
            let (x, y) = xy(lp);
            let hit = with_set(|p| p.hits.iter().find(|h| h.0.contains(x, y)).map(|h| h.1)).flatten();
            if let Some(key) = hit.and_then(|h| held_back(h, get)) {
                // greyed out: show what has to be switched on first
                with_set(|p| p.flash = Some((key, now_ms())));
                redraw();
                return LRESULT(0);
            }
            match hit {
                Some(Hot::Close) => crate::popfx::dismiss(hwnd),
                Some(Hot::Row(k)) => {
                    toggle(k);
                    redraw();
                }
                Some(Hot::Place(mon, k)) => {
                    crate::taskbar::place_bar(mon, k);
                    redraw();
                }
                None => {
                    // anywhere else drags the window
                    with_set(|p| {
                        let mut wr = RECT::default();
                        let _ = GetWindowRect(p.hwnd, &mut wr);
                        let mut pt = POINT::default();
                        let _ = GetCursorPos(&mut pt);
                        p.drag = Some((pt.x - wr.left, pt.y - wr.top));
                        SetCapture(p.hwnd);
                    });
                }
            }
            LRESULT(0)
        }
        WM_LBUTTONUP => {
            with_set(|p| {
                if p.drag.take().is_some() {
                    let _ = ReleaseCapture();
                }
            });
            LRESULT(0)
        }
        WM_DESTROY => {
            crate::popfx::forget(hwnd);
            let p = SET.with(|s| s.try_borrow_mut().ok().and_then(|mut b| b.take()));
            if let Some(mut p) = p {
                p.back.free();
                for f in [p.f_big, p.f_main, p.f_med, p.f_small, p.f_label] {
                    let _ = DeleteObject(HGDIOBJ(f as *mut c_void));
                }
            }
            LRESULT(0)
        }
        _ => DefWindowProcW(hwnd, msg, wp, lp),
    }
}

use std::mem::size_of;
use windows::Win32::UI::Input::KeyboardAndMouse::{TrackMouseEvent, TME_LEAVE, TRACKMOUSEEVENT};

/// Shows the settings for half a second: `cargo test -- --ignored the_settings_can_be_minimised`.
#[test]
#[ignore]
fn the_settings_can_be_minimised() {
    unsafe {
        let wait = |ms: f64| {
            let end = now_ms() + ms;
            let mut m = MSG::default();
            while now_ms() < end {
                while PeekMessageW(&mut m, None, 0, 0, PM_REMOVE).as_bool() {
                    DispatchMessageW(&m);
                }
                std::thread::sleep(std::time::Duration::from_millis(2));
            }
        };
        init(windows::Win32::System::LibraryLoader::GetModuleHandleW(None).unwrap().into());
        open();
        let hwnd = SET.with(|s| s.borrow().as_ref().unwrap().hwnd);
        wait(400.0);
        let at = || {
            let mut r = RECT::default();
            let _ = GetWindowRect(hwnd, &mut r);
            (r.left, r.top, r.right, r.bottom, IsIconic(hwnd).as_bool())
        };
        let before = at();
        let _ = ShowWindow(hwnd, SW_MINIMIZE);
        let small = at();
        wait(200.0);
        let later = at();
        redraw();
        let drawn = at();
        let _ = ShowWindow(hwnd, SW_RESTORE);
        wait(100.0);
        let back = at();
        let _ = DestroyWindow(hwnd);
        println!("{before:?}\n{small:?}\n{later:?}\n{drawn:?}\n{back:?}");
        assert!(small.4 && later.4 && drawn.4 && drawn.0 < -30000);
        assert_eq!(back, before);
    }
}

#[test]
fn what_is_greyed_out_points_at_the_switch_that_is_off() {
    let off = |keys: &'static [Key]| move |k: Key| !keys.contains(&k);
    let row = Hot::Row;
    // all on: nothing is held back
    for m in modules() {
        for r in m.main.iter().chain(m.opts) {
            assert!(held_back(row(r.key), off(&[])).is_none());
        }
    }
    // a module off: its options, not itself, and not the others
    let ez = off(&[Key::EzImage]);
    assert!(held_back(row(Key::EzLinks), ez) == Some(Key::EzImage) && held_back(row(Key::EzImage), ez).is_none() && held_back(row(Key::Previews), ez).is_none());
    let tb = off(&[Key::Taskbar]);
    assert!(held_back(Hot::Place(0, 1), tb) == Some(Key::Taskbar) && held_back(row(Key::NativeHidden), tb) == Some(Key::Taskbar) && held_back(row(Key::Admin), tb).is_none());
    // AWM off: everything but its own switch
    let awm = off(&[Key::Off, Key::Taskbar]);
    assert!([row(Key::Previews), row(Key::Taskbar), row(Key::Admin), Hot::Place(1, 0)].into_iter().all(|h| held_back(h, awm) == Some(Key::Off)));
    assert!(held_back(row(Key::Off), awm).is_none() && held_back(Hot::Close, awm).is_none());
    // every option is there once
    let mut all: Vec<Key> = modules().flat_map(|m| m.main.iter().chain(m.opts)).map(|r| r.key).collect();
    let n = all.len();
    all.dedup();
    assert_eq!((n, all.len()), (18, 18));
    assert!(flash_at(0.0) == 0.0 && flash_at(150.0) > 0.99 && flash_at(300.0) < 0.01 && flash_at(FLASH_MS) == 0.0);
}

/// Not a check but a look: `cargo test -- --ignored pictures` draws the settings to %AWM_PICS%.
#[test]
#[ignore]
fn pictures_of_the_settings() {
    let Ok(dir) = std::env::var("AWM_PICS") else { return };
    unsafe {
        let _ = windows::Win32::System::Com::CoInitializeEx(None, windows::Win32::System::Com::COINIT_MULTITHREADED);
        let (w, h) = (W as i32, height_dip() as i32);
        let sw = modules().flat_map(|m| m.main.iter().chain(m.opts)).map(|r| (r.key, if get(r.key) { 1.0 } else { 0.0 })).collect();
        let font = |px, weight| make_font(px, weight);
        let mut p = Set {
            hwnd: HWND::default(),
            scale: 1.0,
            back: Back::new(w, h),
            w,
            h,
            hits: Vec::new(),
            hover: None,
            last: None,
            hov: [0.0; 5],
            sw,
            seg: Vec::new(),
            t: 0.0,
            flash: None,
            drag: None,
            f_big: font(22, 700),
            f_main: font(16, 700),
            f_med: font(14, 600),
            f_small: font(12, 400),
            f_label: font(11, 700),
        };
        paint(&mut p);
        crate::ezedit::save_picture(&dir, "settings", &p.back);
        crate::ezimage::ENABLED.store(false, Ordering::Relaxed);
        for x in p.sw.iter_mut().filter(|x| x.0 == Key::EzImage) {
            x.1 = 0.0;
        }
        p.flash = Some((Key::EzImage, now_ms() - 150.0));
        paint(&mut p);
        crate::ezedit::save_picture(&dir, "settings-flash", &p.back);
        crate::ezimage::ENABLED.store(true, Ordering::Relaxed);
    }
}
