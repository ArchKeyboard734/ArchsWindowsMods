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

const COL_W: f64 = 400.0; // each of the two columns
const PAD: f64 = 20.0; // around the edge, and between the columns
const W: f64 = PAD + COL_W + PAD + COL_W + PAD;
const ROW_H: f64 = 46.0; // rows of a section sit together in one card
const MASTER_H: f64 = 56.0; // the AWM on/off card above the sections
const SEC_GAP: f64 = 12.0; // after each section's card

#[derive(Clone, Copy, PartialEq)]
enum Key {
    Flick,
    Taskbar,
    Start,
    EzImage,
    EzFiles,
    EzEdit,
    EzExpire,
    EzPause,
    Previews,
    Progress,
    Off,
    Hibernate,
    Autostart,
    Admin,
    NativeHidden,
}

struct Row {
    key: Key,
    title: &'static str,
    desc: &'static str,
    /// only matters while the taskbar module is on
    needs_taskbar: bool,
}

const MODULES: &[Row] = &[
    Row { key: Key::Taskbar, title: "Taskbar", desc: "AWM's taskbars in place of the Windows ones", needs_taskbar: false },
    Row { key: Key::Flick, title: "Flick windows", desc: "Throw windows to move, maximise or minimise them", needs_taskbar: false },
    Row { key: Key::Start, title: "Start", desc: "Windows key and Start button open AWM's Start", needs_taskbar: false },
    Row { key: Key::EzImage, title: "EZ Image", desc: "Keeps copied images, and a snip button on the taskbar", needs_taskbar: false },
];
const TASKBAR_OPTS: &[Row] = &[
    Row { key: Key::Previews, title: "Window previews", desc: "Live previews when you hover an app on the taskbar", needs_taskbar: true },
    Row { key: Key::Progress, title: "Progress bars", desc: "Downloads show their progress on the app's underline", needs_taskbar: true },
    Row { key: Key::NativeHidden, title: "Hide the Windows taskbars", desc: "Keep them out of the way while AWM's are on", needs_taskbar: true },
];
const START_OPTS: &[Row] = &[Row { key: Key::Hibernate, title: "Hibernate button", desc: "Next to Sleep in Start (click twice). Turns hibernation on in Windows if needed", needs_taskbar: false }];
const EZ_OPTS: &[Row] = &[
    Row { key: Key::EzEdit, title: "Open snips in the editor", desc: "Right after you take one; images you copy only go in the gallery", needs_taskbar: false },
    Row { key: Key::EzFiles, title: "Keep copied image files", desc: "Copying a .png or .jpg in Explorer adds it too", needs_taskbar: false },
    Row { key: Key::EzExpire, title: "Delete after 60 minutes", desc: "Counted from each image's last edit; pinned ones stay", needs_taskbar: false },
    Row { key: Key::EzPause, title: "Pause", desc: "Don't keep copied images for now", needs_taskbar: false },
];
const GENERAL: &[Row] = &[
    Row { key: Key::Autostart, title: "Start with Windows", desc: "Open AWM when you sign in", needs_taskbar: false },
    Row { key: Key::Admin, title: "Run as administrator", desc: "So AWM can handle admin windows like Task Manager", needs_taskbar: false },
];

fn sections() -> [(&'static str, &'static [Row]); 5] {
    [("MODULES", MODULES), ("TASKBAR", TASKBAR_OPTS), ("START", START_OPTS), ("EZ IMAGE", EZ_OPTS), ("GENERAL", GENERAL)]
}

/// What a column holds, top to bottom.
#[derive(Clone, Copy)]
enum Block {
    Rows(&'static str, &'static [Row]),
    /// where each screen's taskbar is
    Places,
}

/// The two columns of the window.
fn columns() -> [Vec<Block>; 2] {
    [
        vec![Block::Rows("MODULES", MODULES), Block::Rows("TASKBAR", TASKBAR_OPTS), Block::Rows("START", START_OPTS)],
        vec![Block::Places, Block::Rows("EZ IMAGE", EZ_OPTS), Block::Rows("GENERAL", GENERAL)],
    ]
}

fn block_rows(b: Block) -> usize {
    match b {
        Block::Rows(_, rows) => rows.len(),
        Block::Places => monitors().len().max(1),
    }
}

fn get(k: Key) -> bool {
    match k {
        Key::Flick => crate::flick::ENABLED.load(Ordering::Relaxed),
        Key::Taskbar => crate::taskbar::menu_state().enabled,
        Key::Start => crate::start::ENABLED.load(Ordering::Relaxed),
        Key::EzImage => crate::ezimage::ENABLED.load(Ordering::Relaxed),
        Key::EzFiles => crate::ezimage::FILES.load(Ordering::Relaxed),
        Key::EzEdit => crate::ezimage::EDIT_SNIPS.load(Ordering::Relaxed),
        Key::EzExpire => crate::ezimage::EXPIRE_MIN.load(Ordering::Relaxed) > 0,
        Key::EzPause => crate::ezimage::PAUSED.load(Ordering::Relaxed),
        Key::Previews => crate::hovercard::PREVIEWS.load(Ordering::Relaxed),
        Key::Progress => crate::progress::running(),
        Key::Autostart => crate::startup::wanted(),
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
    drag: Option<(i32, i32)>, // header drag: pointer offset from the window's corner
    f_big: isize,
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
    let col = |c: &Vec<Block>| c.iter().map(|b| 26.0 + block_rows(*b) as f64 * ROW_H + SEC_GAP).sum::<f64>();
    let tallest = columns().iter().map(col).fold(0.0, f64::max);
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
        let sw = sections().iter().flat_map(|s| s.1.iter()).map(|r| (r.key, if get(r.key) { 1.0 } else { 0.0 })).collect();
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
                drag: None,
                f_big: make_font(px(22.0), 700),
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

/// A row's switch at the right of `r`: its knob glides, the track brightens as it turns on.
/// True while it is still moving.
fn switch(sw: &mut Vec<(Key, f32)>, cv: &crate::canvas::Canvas, key: Key, on: bool, r: R, sw_w: i32, sh: i32, fade: f32, k: f32, s: f32) -> bool {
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
    cv.rrect(track, sh as f32 / 2.0, mix(BG, mix(c(78, 78, 78), ON, v), fade), 1.0);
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

    let tb_on = get(Key::Taskbar);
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
        busy |= switch(&mut p.sw, &cv, Key::Off, awm_on, r, sw_w, d(22.0), 1.0, k(55.0), s);
        p.hits.push((r, Hot::Row(Key::Off)));
        y = r.b + d(SEC_GAP);
    }
    // two columns of sections under the AWM card
    let top = y;
    let mut bottom = y;
    for (ci, col) in columns().iter().enumerate() {
        let cl = pad + ci as i32 * (d(COL_W) + pad);
        let cr = cl + d(COL_W);
        let mut y = top;
        for block in col {
            match *block {
                Block::Rows(label, rows) => {
                    text(dc, p.f_label, label, R { l: cl + d(4.0), t: y, r: cr, b: y + d(22.0) }, DIM, DT_LEFT | DT_VCENTER | DT_SINGLELINE);
                    y += d(26.0);
                    let card = R { l: cl, t: y, r: cr, b: y + d(ROW_H) * rows.len() as i32 };
                    cv.rrect(card, 10.0 * s, CARD, 1.0);
                    for (ri, row) in rows.iter().enumerate() {
                        let r = R { l: cl, t: y, r: cr, b: y + d(ROW_H) };
                        if ri > 0 {
                            cv.fill(R { l: r.l + d(14.0), t: r.t, r: r.r - d(14.0), b: r.t + 1 }, c(56, 56, 56));
                        }
                        let on = get(row.key);
                        // options that only matter with the taskbar on fade back while it is off
                        // and everything does while AWM itself is off
                        let fade = if !awm_on || (row.needs_taskbar && !tb_on) { 0.45 } else { 1.0 };
                        let tcol = mix(BG, TEXT, fade);
                        let dcol = mix(BG, DIM, fade);
                        let sw_w = d(36.0);
                        let tr = r.r - d(14.0) - sw_w - d(12.0);
                        text(dc, p.f_med, row.title, R { l: r.l + d(14.0), t: r.t + d(5.0), r: tr, b: r.t + d(24.0) }, tcol, DT_LEFT | DT_BOTTOM | DT_SINGLELINE | DT_END_ELLIPSIS);
                        text(dc, p.f_small, row.desc, R { l: r.l + d(14.0), t: r.t + d(25.0), r: tr, b: r.b - d(4.0) }, dcol, DT_LEFT | DT_TOP | DT_SINGLELINE | DT_END_ELLIPSIS);
                        busy |= switch(&mut p.sw, &cv, row.key, on, r, sw_w, d(19.0), fade, k(55.0), s);
                        p.hits.push((r, Hot::Row(row.key)));
                        y += d(ROW_H);
                    }
                }
                Block::Places => {
                    // where each screen's taskbar is; "Off" on every screen gives the Windows
                    // taskbar back, and picking an edge brings an AWM one back
                    let fade = if awm_on { 1.0 } else { 0.45 };
                    text(dc, p.f_label, "WHERE THE TASKBARS ARE", R { l: cl + d(4.0), t: y, r: cr, b: y + d(22.0) }, DIM, DT_LEFT | DT_VCENTER | DT_SINGLELINE);
                    y += d(26.0);
                    let list = screens();
                    let card = R { l: cl, t: y, r: cr, b: y + d(ROW_H) * list.len().max(1) as i32 };
                    cv.rrect(card, 10.0 * s, CARD, 1.0);
                    for (si, (mon, full, main)) in list.iter().enumerate() {
                        let r = R { l: cl, t: y, r: cr, b: y + d(ROW_H) };
                        if si > 0 {
                            cv.fill(R { l: r.l + d(14.0), t: r.t, r: r.r - d(14.0), b: r.t + 1 }, c(56, 56, 56));
                        }
                        let seg_w = d(44.0);
                        let sl = r.r - d(12.0) - seg_w * 5;
                        let title = if *main { format!("Screen {} (main)", si + 1) } else { format!("Screen {}", si + 1) };
                        text(dc, p.f_med, &title, R { l: r.l + d(14.0), t: r.t + d(5.0), r: sl - d(8.0), b: r.t + d(24.0) }, mix(BG, TEXT, fade), DT_LEFT | DT_BOTTOM | DT_SINGLELINE | DT_END_ELLIPSIS);
                        let size = format!("{} \u{00D7} {}", full.w(), full.h());
                        text(dc, p.f_small, &size, R { l: r.l + d(14.0), t: r.t + d(25.0), r: sl - d(8.0), b: r.b - d(4.0) }, mix(BG, DIM, fade), DT_LEFT | DT_TOP | DT_SINGLELINE | DT_END_ELLIPSIS);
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
                }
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
                    let log = crate::util::LOG_PATH.get().cloned().unwrap_or_default();
                    if let Some(dir) = std::path::Path::new(&log).parent().filter(|_| !log.is_empty()) {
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
            match hit {
                Some(Hot::Close) => crate::popfx::dismiss(hwnd),
                Some(Hot::Row(k)) => {
                    toggle(k);
                    redraw();
                }
                Some(Hot::Place(mon, k)) => {
                    if !crate::util::awm_off() {
                        crate::taskbar::place_bar(mon, k);
                    }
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
                for f in [p.f_big, p.f_med, p.f_small, p.f_label] {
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
