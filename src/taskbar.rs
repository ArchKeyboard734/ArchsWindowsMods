//! The custom taskbars. One bar per monitor (each placeable on any edge, resizable and
//! movable like the Windows taskbar), replacing the native ones. Each bar shows:
//!   Start, one button per open window, the mirrored notification-area icons, a network and a
//!   volume icon (with the Mullvad lock on the network icon), and a big clock.
//! Layers = how many icon cells fit across the bar's thickness.
use std::cell::{Cell, RefCell};
use std::collections::HashMap;
use std::ffi::c_void;
use std::mem::{size_of, zeroed};
use std::sync::atomic::{AtomicI32, Ordering};

use windows::core::{w, BOOL, PCWSTR, PWSTR};
use windows::Win32::Foundation::*;
use windows::Win32::Graphics::Dwm::*;
use windows::Win32::Graphics::Gdi::*;
use windows::Win32::System::SystemInformation::{GetLocalTime, GetSystemTimeAsFileTime};
use windows::Win32::System::Threading::{
    GetProcessTimes, OpenProcess, QueryFullProcessImageNameW, TerminateProcess, PROCESS_NAME_WIN32, PROCESS_QUERY_LIMITED_INFORMATION,
    PROCESS_TERMINATE,
};
use windows::Win32::UI::Input::KeyboardAndMouse::{
    keybd_event, ReleaseCapture, SetCapture, TrackMouseEvent, KEYBD_EVENT_FLAGS, KEYEVENTF_KEYUP, TME_LEAVE,
    TRACKMOUSEEVENT, VK_LWIN,
};
use windows::Win32::UI::Shell::*;
use windows::Win32::UI::WindowsAndMessaging::*;

use crate::canvas::*;
use crate::config::{self, Cfg};
use crate::quick::{MenuItem,self, Kind};
use crate::sysinfo::{self, Audio, Net};
use crate::traymirror::{self, TrayIcon};
use crate::util::*;

pub const ID_TOGGLE: usize = 3;
pub const ID_NATIVE: usize = 4;
pub const ID_BAR_BASE: usize = 100; // + monitor*8 + k   (k: 0 = off, 1..=4 = left/top/right/bottom)

/// A closed window's button waits this long before it leaves, in case its app opens another
/// window right away (installers do, page after page): that window then takes the button over.
const GONE_GRACE_MS: f64 = 500.0;
const WM_APPBAR: u32 = WM_APP + 2;
const WM_MOUSELEAVE: u32 = 0x02A3;
const TIMER_TIP: usize = 2;
const TIMER_ANIM: usize = 3;
/// a bar resize taken over from a window's border: follows the mouse until the button is up
const TIMER_GRIP: usize = 4;

const BG: Col = c(27, 27, 27);
const LINE: Col = c(58, 58, 58);
const HOT: Col = c(46, 46, 46);
const TEXT: Col = c(240, 240, 240);
const DIM: Col = c(170, 170, 170);

#[derive(Clone, Copy, PartialEq, Eq, Debug)]
pub enum Edge {
    Left,
    Top,
    Right,
    Bottom,
}

impl Edge {
    fn abe(self) -> u32 {
        self as u32
    }
    fn vertical(self) -> bool {
        matches!(self, Edge::Left | Edge::Right)
    }
    fn name(self) -> &'static str {
        match self {
            Edge::Left => "left",
            Edge::Top => "top",
            Edge::Right => "right",
            Edge::Bottom => "bottom",
        }
    }
    fn parse(s: &str) -> Edge {
        match s.trim() {
            "top" => Edge::Top,
            "right" => Edge::Right,
            "bottom" => Edge::Bottom,
            _ => Edge::Left,
        }
    }
    pub fn from_k(k: usize) -> Edge {
        [Edge::Left, Edge::Top, Edge::Right, Edge::Bottom][(k.max(1) - 1).min(3)]
    }
    /// Direction pointing from the bar into the screen.
    fn inward(self) -> (i32, i32) {
        match self {
            Edge::Left => (1, 0),
            Edge::Right => (-1, 0),
            Edge::Top => (0, 1),
            Edge::Bottom => (0, -1),
        }
    }
}

#[derive(Clone, Copy)]
struct BarCfg {
    mon: usize, // index into monitors() right now (kept up to date from `id`)
    id: u64,    // the monitor it belongs to (Mon::id); 0 = unknown, use `mon`
    edge: Edge,
    thick: i32, // dip, always a whole number of icon columns
    show: u32,  // which parts this bar shows (SHOW_*), chosen in its "Customise taskbar" menu
}

// the parts of a bar that can be shown or hidden
pub const SHOW_START: u32 = 1;
pub const SHOW_APPS: u32 = 2;
pub const SHOW_TRAY: u32 = 4;
pub const SHOW_MEDIA: u32 = 8;
pub const SHOW_NET: u32 = 16;
pub const SHOW_VOL: u32 = 32;
pub const SHOW_CLOCK: u32 = 64;
pub const SHOW_EZ: u32 = 128;
/// Saved with the parts: the setting already knew about EZ Image (older ones get it switched on).
const SHOW_KNOWS_EZ: u32 = 1 << 30;
/// Height of digits and capitals as a share of the font size (Segoe UI), and the gap between the
/// time and the date (dip): the clock is laid out by these.
const CAP: f64 = 0.72;
const CLOCK_GAP: f64 = 6.0;
const SHOW_DEFAULT: u32 = SHOW_START | SHOW_APPS | SHOW_TRAY | SHOW_MEDIA | SHOW_EZ | SHOW_NET | SHOW_VOL | SHOW_CLOCK | SHOW_KNOWS_EZ;
/// The parts in the order the "Customise taskbar" submenu lists them (top of the bar to bottom).
const SHOW_PARTS: [(u32, &str); 8] = [
    (SHOW_START, "Start button"),
    (SHOW_APPS, "App icons"),
    (SHOW_TRAY, "Tray icons"),
    (SHOW_MEDIA, "Media controls"),
    (SHOW_EZ, "EZ Image"),
    (SHOW_NET, "Network"),
    (SHOW_VOL, "Volume"),
    (SHOW_CLOCK, "Clock"),
];
/// Submenu row ids: this plus the part's bit.
const CUSTOM_BASE: usize = 1000;

/// Bars are a whole number of icon columns thick: 1 column = one app icon (two tray icons)
/// across, 2 columns = two app icons (four tray icons).
const MAX_COLS: i32 = 2;

fn snap_thick(dip: i32, cell: i32) -> i32 {
    let cols = ((dip as f64 / cell.max(1) as f64).round() as i32).clamp(1, MAX_COLS);
    cols * cell
}

fn parse_bars(s: &str, default_thick: i32, cell: i32, mon_count: usize) -> Vec<BarCfg> {
    let mut v = Vec::new();
    for part in s.split(',') {
        let f: Vec<&str> = part.split(':').collect();
        if f.len() >= 2 {
            if let Ok(mon) = f[0].trim().parse::<usize>() {
                let thick = f.get(2).and_then(|t| t.trim().parse::<i32>().ok()).unwrap_or(default_thick);
                let tray = f.get(3).map(|t| t.trim() != "0").unwrap_or(true);
                let id = f.get(4).and_then(|t| u64::from_str_radix(t.trim(), 16).ok()).unwrap_or(0);
                // the 6th field holds every part's setting; older settings only had the tray one
                let show = match f.get(5).and_then(|t| u32::from_str_radix(t.trim(), 16).ok()) {
                    Some(m) if m & SHOW_KNOWS_EZ == 0 => m | SHOW_EZ | SHOW_KNOWS_EZ,
                    Some(m) => m,
                    None if tray => SHOW_DEFAULT,
                    None => SHOW_DEFAULT & !SHOW_TRAY,
                };
                v.push(BarCfg { mon, id, edge: Edge::parse(f[1]), thick: snap_thick(thick, cell), show });
            }
        }
    }
    if v.is_empty() {
        for mon in 0..mon_count.max(1) {
            v.push(BarCfg { mon, id: 0, edge: Edge::Left, thick: snap_thick(default_thick, cell), show: SHOW_DEFAULT });
        }
    }
    v
}

fn bars_string(v: &[BarCfg]) -> String {
    v.iter()
        .map(|b| format!("{}:{}:{}:{}:{:x}:{:x}", b.mon, b.edge.name(), b.thick, if b.show & SHOW_TRAY != 0 { 1 } else { 0 }, b.id, b.show))
        .collect::<Vec<_>>()
        .join(",")
}

/// Which monitor (index into `mons`) a saved bar belongs on, if that monitor is connected.
fn resolve_mon(c: &BarCfg, mons: &[Mon]) -> Option<usize> {
    if c.id != 0 {
        mons.iter().position(|m| m.id == c.id)
    } else if c.mon < mons.len() {
        Some(c.mon)
    } else {
        None
    }
}

fn taskbar_pins(paths: impl IntoIterator<Item = String>) -> Vec<String> {
    let mut pins: Vec<String> = Vec::new();
    for path in paths {
        let exe = crate::launcher::resolve(path, None);
        if !pins.iter().any(|p| p.eq_ignore_ascii_case(&exe)) {
            pins.push(exe);
        }
    }
    pins
}

#[test]
fn steam_window_and_old_pin_use_the_client_in_the_same_installation() {
    let temp = std::env::temp_dir().join(format!("AWM Steam test {}", std::process::id()));
    let root = temp.join("Steam");
    std::fs::create_dir(&temp).unwrap();
    std::fs::create_dir(&root).unwrap();
    let client = root.join("steam.exe");
    let helper = root.join(r"bin\cef\cef.win64\SteamWebHelper.exe").to_string_lossy().into_owned();
    assert_eq!(crate::launcher::resolve(helper.clone(), None), helper);
    std::fs::File::create(&client).unwrap();
    let target = client.to_string_lossy().into_owned();
    let other = root.join("other.exe").to_string_lossy().into_owned();
    let window = crate::launcher::resolve(helper.clone(), None);
    let pins = taskbar_pins([helper, other.clone(), target.clone()]);
    std::fs::remove_file(client).unwrap();
    std::fs::remove_dir(root).unwrap();
    std::fs::remove_dir(temp).unwrap();
    assert_eq!(window, target);
    assert_eq!(pins, [target, other]);
}

#[test]
fn newly_identified_helper_keeps_the_first_pin_and_the_other_windows_in_place() {
    let mut sh = Shared {
        pins: vec!["helper.exe".into(), "other.exe".into(), "client.exe".into()],
        order: vec![Item::P("helper.exe".into()), Item::W(8), Item::P("other.exe".into()), Item::P("client.exe".into())],
        ..Shared::default()
    };
    assert!(sh.repair_pin("Helper.exe", "client.exe"));
    assert_eq!(sh.pins, ["client.exe", "other.exe"]);
    assert!(sh.order == [Item::P("client.exe".into()), Item::W(8), Item::P("other.exe".into())]);
    assert!(!sh.repair_pin("Helper.exe", "client.exe"));
}

#[derive(Clone, Copy, PartialEq, Debug)]
enum Hit {
    None,
    Grip,
    Clock,
    Start,
    Win(isize),
    /// A pinned app that isn't running (index into the pin list)
    Pin(usize),
    /// an app just started (not pinned) that has no window yet: its icon with a loading dot
    /// (the launch's id)
    Launch(usize),
    Tray(usize),
    Chevron,
    /// the USB drives button (shown while one is plugged in)
    Usb,
    Wifi,
    Vpn,
    Volume,
    /// now playing, 1-wide bar: the cover (click or flick out for the full controls)
    Media,
    /// now playing, 2-wide bar: play/pause and skip
    MediaPlay,
    MediaNext,
    /// EZ Image: click to snip
    Ez,
}

#[derive(Clone, Copy, PartialEq)]
enum Mode {
    Idle,
    Grip,
    Move,
    Reorder,
    /// dragging a quick-settings part along the bar
    QsDrag,
}

struct Press {
    hit: Hit,
    sx: i32,
    sy: i32,
    double: bool, // the second press of a double-click on a tray icon
}

struct Bar {
    hwnd: HWND,
    cfg: BarCfg,
    rect: R,
    scale: f64,
    hover: Option<Hit>,
    press: Option<Press>,
    mode: Mode,
    tracking: bool,
    scroll: i32,
    last_dock_ms: f64,
    last_move_ms: f64,
    back: Option<Back>,
    fonts: Option<(i32, i32, isize, isize)>, // time px, date px, time font, date font
    drag: Option<Hit>, // the app icon being dragged to a new place
    hov: [f32; 6],     // the gliding hover highlight: l, t, r, b, opacity, corner radius
    logo: f32,         // 0..1: the Start logo fades from white to colour while hovered
    date_w: i32,                 // the date's drawn width (px), measured when painting: the clock is spaced by it
    qs_drag: Option<Qs>,         // the quick-settings part being dragged to a new place
    qs_pos: HashMap<u8, f32>,    // where each quick-settings row is drawn (glides to its place)
    // animation state
    anim: HashMap<isize, Slot>,
    sel: Sel,
    geom: (i32, i32, i32, i32, Edge),
    anim_t: f64,
}

/// Animated state of one app slot (a window, or a pinned app that isn't running).
#[derive(Clone, Default)]
struct Slot {
    x: f32, // current top-left of the cell, bar coordinates
    y: f32,
    w: f32,
    h: f32,
    ul: f32,     // underline presence 0..1 (grows/fades in and out)
    mn: f32,     // 0 = open (white, long) .. 1 = minimised (grey, short); morphs in place
    born: f32,   // new-app sequence 0..1 (dot -> underline); 1 = finished
    appear: f32, // icon slide in from / out to the bar's outer edge, 0..1
    icon: isize,
    letter: char,
    dying: bool,
    pinned: bool,
    from_dot: Option<(f32, f64)>, // just launched from its pin: the selector grows out of the loading dot (x offset, when)
}

/// The selector: one white shape that is a square when it sits on an app, an underline when collapsed.
#[derive(Clone, Copy, Default)]
struct Sel {
    x: f32, // centre of the cell it is on
    y: f32,
    m: f32, // 0 = underline, 1 = square
    a: f32, // opacity
    mn: f32, // collapsed line: 0 = white/long (open app), 1 = grey/short (minimised app)
    side: f32,
    owner: isize,
}

fn mix_col(a: Col, b: Col, t: f32) -> Col {
    let ch = |sh: u32| {
        let (x, y) = (((a >> sh) & 255) as f32, ((b >> sh) & 255) as f32);
        (x + (y - x) * t.clamp(0.0, 1.0)).round() as u32
    };
    (ch(16) << 16) | (ch(8) << 8) | ch(0)
}

fn slot_key(h: Hit) -> Option<isize> {
    match h {
        Hit::Win(w) => Some(w),
        Hit::Pin(i) => Some(-(i as isize) - 1),
        Hit::Launch(id) => Some(-(id as isize) - 1_000_000),
        _ => None,
    }
}

/// Which program a window belongs to. Looked up once, when the window first shows.
#[derive(Clone, Default)]
struct Who {
    path: String, // launch executable used for pinning and window matching
    /// the app ids Windows knows it by: the window's own, and its process's (packaged apps)
    ids: Vec<String>,
    pid: u32,
    started: u64, // when its process started (a FILETIME), 0 = not known
}

impl Who {
    unsafe fn of(hwnd: HWND, path: String) -> Who {
        let mut w = Who { path, ..Who::default() };
        GetWindowThreadProcessId(hwnd, Some(&mut w.pid));
        w.started = process_image(w.pid).and_then(|p| p.1).unwrap_or(0);
        w.ids.extend(window_aumid(hwnd));
        w.ids.extend(process_aumid(w.pid));
        w
    }

    /// The window of a Store app is a frame that belongs to one process for all of them.
    fn framed(&self) -> bool {
        self.path.to_ascii_lowercase().ends_with("\\applicationframehost.exe")
    }

    /// Whether this is a window of `target`: an exe, or `shell:AppsFolder\<app id>`.
    fn is(&self, target: &str) -> bool {
        if target.is_empty() {
            return false;
        }
        if let Some(id) = target.strip_prefix(APPS_FOLDER) {
            if self.ids.iter().any(|x| x.eq_ignore_ascii_case(id)) {
                return true;
            }
            if self.ids.iter().any(|x| x.contains('!')) {
                return false; // known to be another packaged app
            }
        }
        !self.path.is_empty() && same_app_path(&self.path, target)
    }

    /// Whether two windows are of one app.
    fn same(&self, other: &Who) -> bool {
        if self.framed() || other.framed() {
            return self.framed() && other.framed() && self.ids.first().is_some_and(|a| other.ids.first().is_some_and(|b| a.eq_ignore_ascii_case(b)));
        }
        !self.path.is_empty() && same_app_path(&self.path, &other.path)
    }

    /// What starts this app and what a pin of it holds; empty when there is no way to tell.
    fn target(&self) -> String {
        if self.framed() {
            // only packaged apps have a place in the Apps folder
            return self.ids.first().filter(|id| id.contains('!')).map(|id| format!("{APPS_FOLDER}{id}")).unwrap_or_default();
        }
        self.path.clone()
    }
}

const APPS_FOLDER: &str = "shell:AppsFolder\\";

struct Entry {
    hwnd: isize,
    title: String,
    icon: isize,
    icon_at: f64,
    minimized: bool,
    who: Who,
    src: isize,   // the window's own icon handle our copy was made from
    own: bool,    // `icon` is a copy we must destroy (not a shared exe icon)
    /// its window went away at this time: the button stays a moment, in case the app puts up
    /// another window right away (an installer going to its next page)
    gone: Option<f64>,
}

struct Info {
    hwnd: isize,
    title: String,
    icon_at: f64,
    minimized: bool,
    who: Who,
    new_copy: isize, // freshly copied icon, 0 = keep what we have
    src: isize,
}

/// One place on the bar's app list: a pinned app (by its exe path) or an unpinned open window.
#[derive(Clone, PartialEq)]
enum Item {
    P(String),
    W(isize),
}

#[derive(Default)]
struct Shared {
    order: Vec<Item>,
    /// buttons handed from a closed window to its app's new one: (old, new), for the bars
    handovers: Vec<(isize, isize)>,
    pins: Vec<String>,
    pin_icons: Vec<isize>,
    dead_icons: Vec<(isize, f64)>,
    entries: Vec<Entry>,
    active: isize,
    tray: Vec<TrayIcon>,
    audio: Audio,
    net: Net,
    media: crate::media::Snap,
    exe_icons: HashMap<String, (isize, f64)>, // the icon (0 = none found), and when it was looked up
    iconless: Vec<isize>,                     // windows already logged as having no icon
    app_icons: HashMap<isize, AppIcon>,
    last_minute: u16,
    tick: u32,
}

struct Settings {
    enabled: bool,
    native_hidden: bool,
    cell_dip: i32,
    default_thick: i32,
    saved: Vec<BarCfg>,
    /// "Lock the taskbar": no moving or resizing the bars (icons can still be reordered)
    locked: bool,
}

/// The quick-settings parts, which the user can drag into any order.
#[derive(Clone, Copy, PartialEq, Eq, Debug)]
enum Qs {
    Media,
    Ez,
    Net,
    Vol,
}

const QS_DEFAULT: [Qs; 4] = [Qs::Media, Qs::Ez, Qs::Net, Qs::Vol];

impl Qs {
    fn name(self) -> &'static str {
        match self {
            Qs::Media => "media",
            Qs::Ez => "ez",
            Qs::Net => "net",
            Qs::Vol => "vol",
        }
    }
    fn of(h: Hit) -> Option<Qs> {
        match h {
            Hit::Media | Hit::MediaPlay | Hit::MediaNext => Some(Qs::Media),
            Hit::Ez => Some(Qs::Ez),
            Hit::Wifi | Hit::Vpn => Some(Qs::Net),
            Hit::Volume => Some(Qs::Vol),
            _ => None,
        }
    }
}

// ----- small quick settings: as big as a tray icon, and side by side like those -----

fn parse_small(s: &str) -> Vec<Qs> {
    s.split(',').filter_map(|t| QS_DEFAULT.iter().copied().find(|q| q.name() == t.trim())).collect()
}

fn is_small(q: Qs) -> bool {
    QS_SMALL.with(|s| s.borrow().contains(&q))
}

fn set_small(which: &[Qs], small: bool) {
    let names = QS_SMALL.with(|s| {
        let mut s = s.borrow_mut();
        *s = QS_DEFAULT.into_iter().filter(|q| if which.contains(q) { small } else { s.contains(q) }).collect();
        s.iter().map(|q| q.name()).collect::<Vec<_>>().join(",")
    });
    config::ini_set("qs_small", &names);
    kick();
}

pub fn all_small() -> bool {
    QS_DEFAULT.into_iter().all(is_small)
}

pub fn set_all_small(on: bool) {
    set_small(&QS_DEFAULT, on);
}

pub fn small_ez() -> bool {
    is_small(Qs::Ez)
}

pub fn toggle_small_ez() {
    set_small(&[Qs::Ez], !small_ez());
}

/// The rows the quick settings are in, and whether each is one of small icons: those go `across`
/// in a row. Network and volume share a row where there is room (`pairs`).
fn qs_lines(parts: &[Qs], small: impl Fn(Qs) -> bool, pairs: bool, across: usize) -> Vec<(Vec<Qs>, bool)> {
    let mut rows: Vec<(Vec<Qs>, bool)> = Vec::new();
    for &u in parts {
        let two = |q: Qs| matches!(q, Qs::Net | Qs::Vol);
        match rows.last_mut() {
            Some((r, true)) if small(u) && r.len() < across => r.push(u),
            Some((r, false)) if !small(u) && pairs && two(u) && r.len() == 1 && two(r[0]) => r.push(u),
            _ => rows.push((vec![u], small(u))),
        }
    }
    rows
}

#[test]
fn small_quick_settings_share_rows_and_big_ones_stay_as_they_were() {
    let all = QS_DEFAULT;
    let none = |_: Qs| false;
    assert_eq!(qs_lines(&all, none, false, 2).len(), 4);
    let wide = qs_lines(&all, none, true, 4);
    assert!(wide.len() == 3 && wide[2] == (vec![Qs::Net, Qs::Vol], false));
    assert!(qs_lines(&all, |_| true, false, 2) == [(vec![Qs::Media, Qs::Ez], true), (vec![Qs::Net, Qs::Vol], true)]);
    assert!(qs_lines(&all, |_| true, true, 4) == [(all.to_vec(), true)]);
    // a big one in between splits them
    let some = qs_lines(&all, |q| q != Qs::Ez, true, 4);
    assert!(some == [(vec![Qs::Media], true), (vec![Qs::Ez], false), (vec![Qs::Net, Qs::Vol], true)]);
    assert!(parse_small("vol, ez,what") == [Qs::Vol, Qs::Ez] && parse_small("").is_empty());
}

/// The saved order (top of the bar to bottom); parts it misses go where the default has them.
fn parse_qs(s: &str) -> Vec<Qs> {
    let mut v: Vec<Qs> = s.split(',').filter_map(|t| QS_DEFAULT.iter().copied().find(|q| q.name() == t.trim())).collect();
    v.dedup();
    for (i, q) in QS_DEFAULT.iter().enumerate() {
        if !v.contains(q) {
            v.insert(i.min(v.len()), *q);
        }
    }
    v
}

fn qs_order() -> Vec<Qs> {
    QS_ORDER.with(|o| o.borrow().clone())
}

thread_local! {
    static BARS: RefCell<Vec<Bar>> = const { RefCell::new(Vec::new()) };
    static QS_ORDER: RefCell<Vec<Qs>> = RefCell::new(QS_DEFAULT.to_vec());
    static QS_SMALL: RefCell<Vec<Qs>> = const { RefCell::new(Vec::new()) };
    static SH: RefCell<Option<Shared>> = const { RefCell::new(None) };
    static ST: RefCell<Option<Settings>> = const { RefCell::new(None) };
    static INST: Cell<isize> = const { Cell::new(0) };
    // apps started from a pin (or Start) that have no window yet: (exe, when, its windows then)
    static LAUNCHING: RefCell<Vec<Launch>> = const { RefCell::new(Vec::new()) };
    static LAUNCH_ID: Cell<usize> = const { Cell::new(0) };
    // windows a launch just ended in: (window, when). Each bar picks them up for itself
    static LAUNCH_DONE: RefCell<Vec<(isize, f64)>> = const { RefCell::new(Vec::new()) };
    // per window: eased (progress-bar presence 0..1, shown fraction 0..1)
    static PROG_SHOWN: RefCell<HashMap<isize, (f32, f32)>> = RefCell::new(HashMap::new());
    static TIMER: Cell<usize> = const { Cell::new(0) };
    static TIMER2: Cell<usize> = const { Cell::new(0) };
    static SHOW_HOOK: Cell<isize> = const { Cell::new(0) };
    static SIZE_HOOK: Cell<isize> = const { Cell::new(0) };
    static TB_CREATED_MSG: Cell<u32> = const { Cell::new(0) };
    // windows asking for attention (FlashWindow): when it started, and when it was answered
    static ATTN: RefCell<HashMap<isize, (f64, Option<f64>)>> = RefCell::new(HashMap::new());
    static SHELL_MSG: Cell<u32> = const { Cell::new(0) };
}

static NATIVE_ORIG: AtomicI32 = AtomicI32::new(-1);

fn st<T>(f: impl FnOnce(&mut Settings) -> T) -> T {
    ST.with(|s| f(s.borrow_mut().as_mut().unwrap()))
}

fn with_bar<T>(hwnd: HWND, f: impl FnOnce(&mut Bar, &Shared, i32) -> T) -> Option<T> {
    let cell = ST.with(|s| s.try_borrow().ok().and_then(|b| b.as_ref().map(|x| x.cell_dip)))?;
    BARS.with(|b| {
        let mut b = b.try_borrow_mut().ok()?;
        let bar = b.iter_mut().find(|x| x.hwnd == hwnd)?;
        SH.with(|s| {
            let s = s.try_borrow().ok()?;
            Some(f(bar, s.as_ref()?, cell))
        })
    })
}

fn with_bar_only<T>(hwnd: HWND, f: impl FnOnce(&mut Bar) -> T) -> Option<T> {
    BARS.with(|b| {
        let mut b = b.try_borrow_mut().ok()?;
        let bar = b.iter_mut().find(|x| x.hwnd == hwnd)?;
        Some(f(bar))
    })
}

/// "Lock the taskbar" is on: no moving or resizing.
fn locked() -> bool {
    ST.with(|s| s.try_borrow().ok().and_then(|b| b.as_ref().map(|x| x.locked)).unwrap_or(false))
}

fn is_vpn(t: &TrayIcon) -> bool {
    t.exe.contains("mullvad")
}

// ============================================================================
//  Public API
// ============================================================================
pub struct MenuState {
    pub enabled: bool,
    pub native_hidden: bool,
    /// Per monitor: the edge its bar is on, if it has one.
    pub bars: Vec<Option<Edge>>,
}

pub fn menu_state() -> MenuState {
    let (enabled, native_hidden) =
        ST.with(|s| s.try_borrow().ok().and_then(|b| b.as_ref().map(|x| (x.enabled, x.native_hidden)))).unwrap_or((true, true));
    let n = monitors().len();
    let mut bars = vec![None; n];
    BARS.with(|b| {
        if let Ok(b) = b.try_borrow() {
            for bar in b.iter() {
                if bar.cfg.mon < n {
                    bars[bar.cfg.mon] = Some(bar.cfg.edge);
                }
            }
        }
    });
    MenuState { enabled, native_hidden, bars }
}

/// Settings: put monitor `mon`'s bar on an edge (k = 1..=4: left, top, right, bottom) or take
/// it away (k = 0).
pub fn place_bar(mon: usize, k: usize) {
    unsafe { set_bar(mon, k) }
}

pub fn init(inst: HINSTANCE, cfg: &Cfg) {
    unsafe {
        INST.with(|i| i.set(inst.0 as isize));
        let cls = WNDCLASSW {
            lpfnWndProc: Some(tb_proc),
            hInstance: inst,
            lpszClassName: w!("AWMTaskbar"),
            hCursor: LoadCursorW(None, IDC_ARROW).unwrap_or_default(),
            ..zeroed()
        };
        RegisterClassW(&cls);
        TB_CREATED_MSG.with(|m| m.set(RegisterWindowMessageW(w!("TaskbarCreated"))));
        let saved = parse_bars(&cfg.bars, cfg.tb_thickness, cfg.tb_cell, monitors().len());
        ST.with(|s| {
            *s.borrow_mut() = Some(Settings {
                enabled: cfg.taskbar_enabled,
                native_hidden: cfg.native_hidden,
                cell_dip: cfg.tb_cell,
                default_thick: snap_thick(cfg.tb_thickness, cfg.tb_cell),
                saved,
                locked: cfg.tb_locked,
            })
        });
        let mut pins = taskbar_pins(cfg.pins.split('|').map(str::trim).filter(|p| !p.is_empty()).map(str::to_owned));
        if !cfg.pins_imported {
            // first run: start with the apps pinned to the Windows taskbar
            if pins.is_empty() {
                pins = taskbar_pins(crate::startup::windows_pins());
                log(&format!("taskbar: copied {} pins from the Windows taskbar", pins.len()));
                if !pins.is_empty() {
                    save_pins(&pins);
                }
            }
            config::ini_set("pins_imported", "true");
        }
        let mut sh = Shared { pins, ..Shared::default() };
        if sh.follow_updates() && std::env::var_os("AWM_PINS").is_none() {
            save_pins(&sh.pins);
        }
        SH.with(|s| *s.borrow_mut() = Some(sh));
        QS_ORDER.with(|o| *o.borrow_mut() = parse_qs(&cfg.qs_order));
        QS_SMALL.with(|s| *s.borrow_mut() = parse_small(&cfg.qs_small));
        if cfg.taskbar_enabled {
            create_all();
            apply_native();
        }
        let id = SetTimer(None, 0, 250, Some(timer_cb));
        TIMER.with(|t| t.set(id));
        let id2 = SetTimer(None, 0, 30, Some(fg_cb));
        TIMER2.with(|t| t.set(id2));
        // other processes only (AWM's own hosted tray window shares the class name)
        use windows::Win32::UI::Accessibility::SetWinEventHook;
        let hook = SetWinEventHook(EVENT_OBJECT_SHOW, EVENT_OBJECT_SHOW, None, Some(native_shown), 0, 0, WINEVENT_OUTOFCONTEXT | WINEVENT_SKIPOWNPROCESS);
        SHOW_HOOK.with(|h| h.set(hook.0 as isize));
        let hook2 = SetWinEventHook(EVENT_SYSTEM_MOVESIZESTART, EVENT_SYSTEM_MOVESIZESTART, None, Some(sizing_started), 0, 0, WINEVENT_OUTOFCONTEXT | WINEVENT_SKIPOWNPROCESS);
        SIZE_HOOK.with(|h| h.set(hook2.0 as isize));
        // apps asking for attention (FlashWindowEx) are announced to shell hook windows
        let cls = WNDCLASSW { lpfnWndProc: Some(hook_proc), hInstance: inst, lpszClassName: w!("AWMShellHook"), ..zeroed() };
        RegisterClassW(&cls);
        if let Ok(h) = CreateWindowExW(WS_EX_TOOLWINDOW, w!("AWMShellHook"), w!(""), WS_POPUP, 0, 0, 0, 0, None, None, Some(inst), None) {
            SHELL_MSG.with(|m| m.set(RegisterWindowMessageW(w!("SHELLHOOK"))));
            let _ = RegisterShellHookWindow(h);
        }
    }
}

pub fn shutdown() {
    unsafe {
        let t = TIMER.with(|t| t.replace(0));
        if t != 0 {
            let _ = KillTimer(None, t);
        }
        let t2 = TIMER2.with(|t| t.replace(0));
        if t2 != 0 {
            let _ = KillTimer(None, t2);
        }
        for cell in [&SHOW_HOOK, &SIZE_HOOK] {
            let hook = cell.with(|h| h.replace(0));
            if hook != 0 {
                let _ = windows::Win32::UI::Accessibility::UnhookWinEvent(windows::Win32::UI::Accessibility::HWINEVENTHOOK(hook as *mut c_void));
            }
        }
        quick::close();
        destroy_all();
        crate::progress::stop();
        restore_native();
        crate::hovercard::kill();
    }
}

/// AWM was switched off (the bars go and the Windows taskbars come back) or on again (the bars
/// come back as they were, if the custom taskbars are on).
pub fn set_off(off: bool) {
    unsafe {
        if off {
            destroy_all();
        } else {
            create_all();
        }
        apply_native();
    }
}

pub fn command(id: usize) {
    unsafe {
        match id {
            ID_TOGGLE => {
                let on = !st(|s| s.enabled);
                st(|s| s.enabled = on);
                if on {
                    create_all();
                } else {
                    destroy_all();
                }
                config::ini_set("taskbar", if on { "true" } else { "false" });
                // every bar was taken away before: turning the taskbars on brings one back on
                // the main screen, or "on" would show nothing at all
                if on && !crate::util::awm_off() && BARS.with(|b| b.borrow().is_empty()) {
                    let mons = monitors();
                    let main = mons.iter().position(|m| m.primary).unwrap_or(0);
                    set_bar(main, 4);
                }
                apply_native();
            }
            ID_NATIVE => {
                let v = !st(|s| s.native_hidden);
                st(|s| s.native_hidden = v);
                apply_native();
                config::ini_set("native_hidden", if v { "true" } else { "false" });
            }
            x if x >= ID_BAR_BASE && x < ID_BAR_BASE + 8 * 8 => {
                let rel = x - ID_BAR_BASE;
                set_bar(rel / 8, rel % 8);
            }
            _ => {}
        }
    }
}

// ============================================================================
//  Bars: create / destroy / dock
// ============================================================================
/// Saves the bars. Bars of monitors that are not connected right now are kept, so a monitor
/// that shows up late (or is unplugged for a while) gets its own bar back as it was.
unsafe fn persist() {
    let list: Vec<BarCfg> = if st(|s| s.enabled) {
        let mons = monitors();
        let mut list: Vec<BarCfg> = BARS.with(|b| {
            b.borrow()
                .iter()
                .map(|x| {
                    let mut c = x.cfg;
                    if let Some(m) = mons.get(c.mon) {
                        c.id = m.id;
                    }
                    c
                })
                .collect()
        });
        for c in st(|s| s.saved.clone()) {
            let absent = c.id != 0 && !mons.iter().any(|m| m.id == c.id);
            if absent && !list.iter().any(|x| x.id == c.id && x.edge == c.edge) {
                list.push(c);
            }
        }
        list
    } else {
        st(|s| s.saved.clone())
    };
    st(|s| s.saved = list.clone());
    config::ini_set("bars", &bars_string(&list));
}

/// Makes the live bars match the saved ones on the monitors that are connected now: creates
/// bars for monitors that appeared, removes bars of monitors that went away (their settings stay
/// saved) and re-docks the rest. Runs at start and whenever the set of monitors changes.
unsafe fn reconcile(fallback: bool) {
    if !st(|s| s.enabled) || crate::util::awm_off() {
        return;
    }
    let mons = monitors();
    if mons.is_empty() {
        return;
    }
    // live bars: follow their monitor to its current index, or go away with it
    let live: Vec<(HWND, BarCfg)> = BARS.with(|b| b.borrow().iter().map(|x| (x.hwnd, x.cfg)).collect());
    for (hw, c) in &live {
        match resolve_mon(c, &mons) {
            Some(mi) => {
                with_bar_only(*hw, |b| {
                    b.cfg.mon = mi;
                    b.cfg.id = mons[mi].id;
                });
            }
            None => {
                if let Some(i) = BARS.with(|b| b.borrow().iter().position(|x| x.hwnd == *hw)) {
                    destroy_bar_at(i);
                }
            }
        }
    }
    let mut saved = st(|s| s.saved.clone());
    let had_legacy = saved.iter().any(|c| c.id == 0); // an older ini without monitor ids
    // every saved monitor is gone (new monitors, or a driver that renamed them): go by position.
    // Only as a late fallback, so a monitor that is slow to wake up at boot still gets its own bar.
    let none_known = fallback && !saved.iter().any(|c| c.id != 0 && mons.iter().any(|m| m.id == c.id));
    if none_known && saved.iter().any(|c| c.id != 0) {
        log("taskbar: none of the saved monitors is connected, placing bars by monitor order");
        for c in saved.iter_mut() {
            c.id = 0;
        }
        st(|s| s.saved = saved.clone());
    }
    for c in saved {
        let Some(mi) = resolve_mon(&c, &mons) else { continue };
        let id = mons[mi].id;
        let exists = BARS.with(|b| b.borrow().iter().any(|x| x.cfg.mon == mi && x.cfg.edge == c.edge));
        if !exists {
            create_bar(BarCfg { mon: mi, id, ..c });
        }
    }
    let hws: Vec<HWND> = BARS.with(|b| b.borrow().iter().map(|x| x.hwnd).collect());
    for hw in hws {
        dock(hw, true);
    }
    if none_known || had_legacy {
        persist();
    }
    apply_native();
    refresh();
}

/// Called from the slow timer: re-runs `reconcile` when monitors are added, removed or moved.
unsafe fn watch_monitors() {
    thread_local! {
        static SIG: Cell<u64> = const { Cell::new(0) };
        static TICKS: Cell<u32> = const { Cell::new(0) };
    }
    // 15 s after start, if no saved monitor ever showed up, place the bars by monitor order
    let t = TICKS.with(|t| {
        let v = t.get().saturating_add(1);
        t.set(v);
        v
    });
    if t == 60 && st(|s| s.enabled && !s.saved.is_empty()) && BARS.with(|b| b.borrow().is_empty()) {
        reconcile(true);
    }
    let mut h: u64 = 1469598103934665603;
    for m in monitors() {
        for v in [m.id, m.full.l as u64, m.full.t as u64, m.full.r as u64, m.full.b as u64, m.dpi as u64] {
            h = (h ^ v).wrapping_mul(1099511628211);
        }
    }
    let old = SIG.with(|s| s.replace(h));
    if old != 0 && old != h {
        log("taskbar: monitors changed");
        reconcile(false);
    }
}

unsafe fn create_bar(mut cfg: BarCfg) {
    if let Some(m) = monitors().get(cfg.mon) {
        cfg.id = m.id;
    }
    let inst = HINSTANCE(INST.with(|i| i.get()) as *mut c_void);
    let Ok(hwnd) = CreateWindowExW(
        WS_EX_TOOLWINDOW | WS_EX_TOPMOST | WS_EX_NOACTIVATE,
        w!("AWMTaskbar"),
        w!("AWM Taskbar"),
        WS_POPUP,
        0,
        0,
        100,
        100,
        None,
        None,
        Some(inst),
        None,
    ) else {
        log(&format!("bar for monitor {} could not be created", cfg.mon));
        return;
    };
    log(&format!("bar created: monitor {} edge {} thick {}", cfg.mon, cfg.edge.name(), cfg.thick));
    BARS.with(|b| {
        b.borrow_mut().push(Bar {
            hwnd,
            cfg,
            rect: R::default(),
            scale: 1.0,
            hover: None,
            press: None,
            mode: Mode::Idle,
            tracking: false,
            scroll: 0,
            last_dock_ms: 0.0,
            last_move_ms: 0.0,
            back: None,
            fonts: None,
            drag: None,
            hov: [0.0; 6],
            logo: 0.0,
            qs_drag: None,
            date_w: 0,
            qs_pos: HashMap::new(),
            anim: HashMap::new(),
            sel: Sel::default(),
            geom: (0, 0, 0, 0, Edge::Left),
            anim_t: 0.0,
        })
    });
    let mut abd: APPBARDATA = zeroed();
    abd.cbSize = size_of::<APPBARDATA>() as u32;
    abd.hWnd = hwnd;
    abd.uCallbackMessage = WM_APPBAR;
    SHAppBarMessage(ABM_NEW, &mut abd);
    // files dragged over the bar
    let dt: IDropTarget = BarDrop { hwnd: hwnd.0 as isize }.into();
    if let Err(e) = RegisterDragDrop(hwnd, &dt) {
        log(&format!("taskbar: drop target failed: {e}"));
    }
    dock(hwnd, true);
    let _ = ShowWindow(hwnd, SW_SHOWNOACTIVATE);
}

unsafe fn create_all() {
    reconcile(false);
}

unsafe fn destroy_bar_at(idx: usize) {
    let bar = BARS.with(|b| {
        let mut b = b.borrow_mut();
        if idx < b.len() {
            Some(b.remove(idx))
        } else {
            None
        }
    });
    if let Some(mut bar) = bar {
        let mut abd: APPBARDATA = zeroed();
        abd.cbSize = size_of::<APPBARDATA>() as u32;
        abd.hWnd = bar.hwnd;
        SHAppBarMessage(ABM_REMOVE, &mut abd);
        let _ = KillTimer(Some(bar.hwnd), TIMER_TIP);
        let _ = RevokeDragDrop(bar.hwnd);
        let _ = DestroyWindow(bar.hwnd);
        if let Some(b) = bar.back.as_mut() {
            b.free();
        }
        if let Some((_, _, a, b)) = bar.fonts {
            let _ = DeleteObject(HGDIOBJ(a as *mut c_void));
            let _ = DeleteObject(HGDIOBJ(b as *mut c_void));
        }
    }
}

unsafe fn destroy_all() {
    loop {
        let n = BARS.with(|b| b.borrow().len());
        if n == 0 {
            break;
        }
        destroy_bar_at(n - 1);
    }
}

/// Menu/context action: put the bar of monitor `mon` on an edge (k = 1..=4) or remove it (k = 0).
unsafe fn set_bar(mon: usize, k: usize) {
    let idx = BARS.with(|b| b.borrow().iter().position(|x| x.cfg.mon == mon));
    if k == 0 {
        if let Some(i) = idx {
            destroy_bar_at(i);
        } else {
            st(|s| s.saved.retain(|b| b.mon != mon));
        }
    } else {
        let edge = Edge::from_k(k);
        if !st(|s| s.enabled) {
            st(|s| s.enabled = true);
            config::ini_set("taskbar", "true");
        }
        match idx {
            Some(i) => {
                let hwnd = BARS.with(|b| {
                    let mut b = b.borrow_mut();
                    b[i].cfg.edge = edge;
                    b[i].hwnd
                });
                dock(hwnd, true);
            }
            None => {
                // a monitor that had a bar before gets its old width and tray setting back
                let mons = monitors();
                let prev = mons.get(mon).and_then(|m| st(|s| s.saved.iter().find(|c| c.id == m.id).copied()));
                let thick = prev.map(|c| c.thick).unwrap_or_else(|| st(|s| s.default_thick));
                let show = prev.map(|c| c.show).unwrap_or(SHOW_DEFAULT);
                create_bar(BarCfg { mon, id: 0, edge, thick, show });
            }
        }
    }
    persist();
    apply_native();
}

fn preview_rect(mon: R, edge: Edge, thick_px: i32) -> R {
    match edge {
        Edge::Left => R { l: mon.l, t: mon.t, r: mon.l + thick_px, b: mon.b },
        Edge::Right => R { l: mon.r - thick_px, t: mon.t, r: mon.r, b: mon.b },
        Edge::Top => R { l: mon.l, t: mon.t, r: mon.r, b: mon.t + thick_px },
        Edge::Bottom => R { l: mon.l, t: mon.b - thick_px, r: mon.r, b: mon.b },
    }
}

/// Place the bar's window. `commit` registers the space with Windows (windows resize around it);
/// without it only our own window moves, which is cheap enough to do on every mouse move.
unsafe fn dock(hwnd: HWND, commit: bool) {
    let Some(cfg) = with_bar_only(hwnd, |b| b.cfg) else { return };
    let mons = monitors();
    if mons.is_empty() {
        return;
    }
    let mon = mons.get(cfg.mon).copied().unwrap_or(mons[0]);
    let scale = mon.dpi as f64 / 96.0;
    let thick = (cfg.thick as f64 * scale).round() as i32;
    let r = if commit {
        let mut abd: APPBARDATA = zeroed();
        abd.cbSize = size_of::<APPBARDATA>() as u32;
        abd.hWnd = hwnd;
        abd.uEdge = cfg.edge.abe();
        abd.rc = mon.full.rect();
        SHAppBarMessage(ABM_QUERYPOS, &mut abd);
        match cfg.edge {
            Edge::Left => abd.rc.right = abd.rc.left + thick,
            Edge::Right => abd.rc.left = abd.rc.right - thick,
            Edge::Top => abd.rc.bottom = abd.rc.top + thick,
            Edge::Bottom => abd.rc.top = abd.rc.bottom - thick,
        }
        SHAppBarMessage(ABM_SETPOS, &mut abd);
        R::from(abd.rc)
    } else {
        preview_rect(mon.full, cfg.edge, thick)
    };
    let _ = SetWindowPos(hwnd, Some(HWND_TOPMOST), r.l, r.t, r.w(), r.h(), SWP_NOACTIVATE | SWP_SHOWWINDOW | SWP_NOCOPYBITS);
    with_bar_only(hwnd, |b| {
        b.rect = r;
        b.scale = scale;
        b.last_dock_ms = now_ms();
    });
    let _ = InvalidateRect(Some(hwnd), None, false);
    if !commit {
        let _ = UpdateWindow(hwnd);
    }
}

// ============================================================================
//  The native Windows taskbars
// ============================================================================
unsafe extern "system" fn enum_secondary(h: HWND, lp: LPARAM) -> BOOL {
    if class_name(h) == "Shell_SecondaryTrayWnd" {
        (*(lp.0 as *mut Vec<HWND>)).push(h);
    }
    TRUE
}

unsafe fn native_windows() -> Vec<HWND> {
    let mut v = Vec::new();
    if let Some(h) = crate::traysvc::explorer_tray() {
        v.push(h);
    }
    let _ = EnumWindows(Some(enum_secondary), LPARAM(&mut v as *mut _ as isize));
    v
}

unsafe fn set_native_hidden(hide: bool) {
    if hide && crate::crash::dying() {
        return;
    }
    let mut abd: APPBARDATA = zeroed();
    abd.cbSize = size_of::<APPBARDATA>() as u32;
    let state = SHAppBarMessage(ABM_GETSTATE, &mut abd) as i32;
    let autohide = ABS_AUTOHIDE as i32;
    if hide {
        if NATIVE_ORIG.load(Ordering::Relaxed) < 0 {
            NATIVE_ORIG.store(state, Ordering::Relaxed);
        }
        abd.lParam = LPARAM((state | autohide) as isize);
        SHAppBarMessage(ABM_SETSTATE, &mut abd);
        for h in native_windows() {
            let _ = ShowWindow(h, SW_HIDE);
        }
    } else {
        let orig = NATIVE_ORIG.swap(-1, Ordering::Relaxed);
        if orig >= 0 {
            abd.lParam = LPARAM(orig as isize);
            SHAppBarMessage(ABM_SETSTATE, &mut abd);
        }
        for h in native_windows() {
            let _ = ShowWindow(h, SW_SHOWNA);
        }
    }
}

/// Explorer shows its taskbars again now and then (a tray icon is clicked, the work area changes
/// while a bar is resized): hide them the moment it does, not at the next scan, so they never
/// flash into view.
unsafe extern "system" fn native_shown(_: windows::Win32::UI::Accessibility::HWINEVENTHOOK, _: u32, hwnd: HWND, id_object: i32, _: i32, _: u32, _: u32) {
    // 0 = the window itself; NATIVE_ORIG is set only while AWM keeps them hidden
    if id_object != 0 || hwnd.0.is_null() || NATIVE_ORIG.load(Ordering::Relaxed) < 0 || crate::crash::dying() {
        return;
    }
    if matches!(class_name(hwnd).as_str(), "Shell_TrayWnd" | "Shell_SecondaryTrayWnd") {
        let _ = ShowWindow(hwnd, SW_HIDE);
    }
}

/// A window resized from the edge that touches a bar: its own thin border sits right against the
/// bar's grip, so aiming at the grip often grabs the window instead (and nobody wants a window
/// pulled over the taskbar). The window's resize is cancelled (Esc) and the bar is resized instead.
unsafe extern "system" fn sizing_started(_: windows::Win32::UI::Accessibility::HWINEVENTHOOK, _: u32, hwnd: HWND, id_object: i32, _: i32, _: u32, _: u32) {
    use windows::Win32::UI::Input::KeyboardAndMouse::{GetAsyncKeyState, VK_ESCAPE, VK_LBUTTON};
    if id_object != 0 || hwnd.0.is_null() || locked() || crate::util::awm_off() {
        return;
    }
    if GetAsyncKeyState(VK_LBUTTON.0 as i32) >= 0 {
        log(&format!("sizing: '{}' started without the left button down", window_title(hwnd)));
        return;
    }
    let mut pt = POINT::default();
    let _ = GetCursorPos(&mut pt);
    let target = BARS.with(|b| {
        let b = b.try_borrow().ok()?;
        b.iter().find_map(|bar| {
            let r = bar.rect;
            let reach = (12.0 * bar.scale).round() as i32;
            let (d, along) = match bar.cfg.edge {
                Edge::Left => (pt.x - r.r, pt.y >= r.t && pt.y < r.b),
                Edge::Right => (r.l - 1 - pt.x, pt.y >= r.t && pt.y < r.b),
                Edge::Top => (pt.y - r.b, pt.x >= r.l && pt.x < r.r),
                Edge::Bottom => (r.t - 1 - pt.y, pt.x >= r.l && pt.x < r.r),
            };
            (along && (0..=reach).contains(&d)).then_some((bar.hwnd, bar.cfg.edge))
        })
    });
    let Some((bh, edge)) = target else {
        log(&format!("sizing: '{}' at {},{} is not next to a bar's inner edge", window_title(hwnd), pt.x, pt.y));
        return;
    };
    // only a resize from the window's side that faces the bar (moving it is left alone)
    let lp = (((pt.y & 0xFFFF) << 16) | (pt.x & 0xFFFF)) as isize;
    let mut res = 0usize;
    if SendMessageTimeoutW(hwnd, WM_NCHITTEST, WPARAM(0), LPARAM(lp), SMTO_ABORTIFHUNG, 50, Some(&mut res)).0 == 0 {
        log(&format!("sizing: '{}' did not answer the hit test", window_title(hwnd)));
        return;
    }
    log(&format!("sizing: '{}' at {},{} next to the bar, hit {}", window_title(hwnd), pt.x, pt.y, res));
    let sides: [u32; 3] = match edge {
        Edge::Left => [HTLEFT, HTTOPLEFT, HTBOTTOMLEFT],
        Edge::Right => [HTRIGHT, HTTOPRIGHT, HTBOTTOMRIGHT],
        Edge::Top => [HTTOP, HTTOPLEFT, HTTOPRIGHT],
        Edge::Bottom => [HTBOTTOM, HTBOTTOMLEFT, HTBOTTOMRIGHT],
    };
    if !sides.contains(&(res as u32)) {
        return;
    }
    let _ = PostMessageW(Some(hwnd), WM_KEYDOWN, WPARAM(VK_ESCAPE.0 as usize), LPARAM(1));
    let _ = PostMessageW(Some(hwnd), WM_KEYUP, WPARAM(VK_ESCAPE.0 as usize), LPARAM(0xC000_0001u32 as isize));
    with_bar_only(bh, |bar| {
        bar.mode = Mode::Grip;
        bar.press = Some(Press { hit: Hit::Grip, sx: 0, sy: 0, double: false });
    });
    SetTimer(Some(bh), TIMER_GRIP, 15, None);
}

/// The bar's width changed (it was `before`): app windows that sat against its inner edge, or
/// reached in under it, move that edge along with it, so a window that filled the space next to
/// the bar still does. (Windows does this itself only for maximised windows.)
unsafe fn follow_edge(hwnd: HWND, before: R) {
    use windows::Win32::Graphics::Dwm::{DwmGetWindowAttribute, DWMWA_EXTENDED_FRAME_BOUNDS};
    let Some((after, edge, scale)) = with_bar_only(hwnd, |b| (b.rect, b.cfg.edge, b.scale)) else { return };
    let inner = |r: R| match edge {
        Edge::Left => r.r,
        Edge::Right => r.l,
        Edge::Top => r.b,
        Edge::Bottom => r.t,
    };
    let (old, new) = (inner(before), inner(after));
    if old == new {
        return;
    }
    let slack = (3.0 * scale).round() as i32;
    let wins: Vec<isize> = SH.with(|s| s.try_borrow().ok().and_then(|b| b.as_ref().map(|sh| sh.entries.iter().filter(|e| e.gone.is_none()).map(|e| e.hwnd).collect()))).unwrap_or_default();
    for h in wins {
        let w = HWND(h as *mut c_void);
        if !IsWindowVisible(w).as_bool() || IsIconic(w).as_bool() || IsZoomed(w).as_bool() {
            continue;
        }
        let (mut wr, mut fr) = (RECT::default(), RECT::default());
        if GetWindowRect(w, &mut wr).is_err() || DwmGetWindowAttribute(w, DWMWA_EXTENDED_FRAME_BOUNDS, &mut fr as *mut _ as *mut c_void, size_of::<RECT>() as u32).is_err() {
            continue;
        }
        // beside this bar along its length, with the edge facing it at (or in under) the bar
        let (along, near, far) = match edge {
            Edge::Left => (fr.top < after.b && fr.bottom > after.t, fr.left, fr.right),
            Edge::Right => (fr.top < after.b && fr.bottom > after.t, fr.right, fr.left),
            Edge::Top => (fr.left < after.r && fr.right > after.l, fr.top, fr.bottom),
            Edge::Bottom => (fr.left < after.r && fr.right > after.l, fr.bottom, fr.top),
        };
        let inward = matches!(edge, Edge::Left | Edge::Top);
        let against = (near - old).abs() <= slack;
        // the bar's screen-side edge: a window edge between it and the inner edge is under the bar
        let outer = match edge {
            Edge::Left => before.l,
            Edge::Right => before.r,
            Edge::Top => before.t,
            Edge::Bottom => before.b,
        };
        let under = if inward { near < old && near >= outer - slack } else { near > old && near <= outer + slack };
        let beyond = if inward { far > new + slack * 10 } else { far < new - slack * 10 };
        if !along || !(against || under) || !beyond {
            continue;
        }
        let d = new - near;
        let (mut l, mut t, mut r, mut b) = (wr.left, wr.top, wr.right, wr.bottom);
        match edge {
            Edge::Left => l += d,
            Edge::Right => r += d,
            Edge::Top => t += d,
            Edge::Bottom => b += d,
        }
        let _ = SetWindowPos(w, None, l, t, r - l, b - t, SWP_NOZORDER | SWP_NOACTIVATE | SWP_NOOWNERZORDER);
    }
}

/// Make the native taskbars match the settings (hidden only while custom bars are showing).
unsafe fn apply_native() {
    let hide = st(|s| s.enabled && s.native_hidden) && !crate::util::awm_off() && BARS.with(|b| !b.borrow().is_empty());
    if hide || NATIVE_ORIG.load(Ordering::Relaxed) >= 0 {
        set_native_hidden(hide);
    }
}

/// Open the Start popup from the Windows key, on the bar of the monitor the mouse is on.
/// False if there is no bar to anchor it to.
pub unsafe fn open_start_from_key() -> bool {
    let mut pt = POINT::default();
    let _ = GetCursorPos(&mut pt);
    let mons = monitors();
    let mi = best_monitor(&mons, R { l: pt.x, t: pt.y, r: pt.x + 1, b: pt.y + 1 });
    let hw = BARS.with(|b| {
        let b = b.try_borrow().ok()?;
        b.iter().find(|x| x.cfg.mon == mi).or_else(|| b.first()).map(|x| x.hwnd)
    });
    let Some(hw) = hw else { return false };
    let job = with_bar(hw, |bar, sh, cell| {
        let lay = layout(bar, sh, cell);
        item_rect(&lay, Hit::Start).map(|r| (screen_rect(bar, r), bar.cfg.edge, bar.scale))
    })
    .flatten();
    match job {
        Some((a, e, s)) => {
            crate::start::open(a, e, s);
            true
        }
        None => false,
    }
}

/// Just show the Windows taskbars.
pub unsafe fn show_native() {
    for h in native_windows() {
        let _ = ShowWindow(h, SW_SHOWNA);
    }
}

/// Give the Windows taskbars back (also reachable as `awm.exe --restore`).
pub unsafe fn restore_native() {
    crate::progress::repair();
    if NATIVE_ORIG.load(Ordering::Relaxed) >= 0 {
        set_native_hidden(false);
    } else {
        show_native();
    }
}

// ============================================================================
//  Layout
// ============================================================================
struct Layout {
    items: Vec<(R, Hit)>,
    grip: R,
    clock: R,
    clock_top: i32, // vertical bars: where the time's digits start, relative to clock.t
    clock_gap: f32, // px between the time's digits and the date
    qs_rows: Vec<(Qs, i32)>, // each quick-settings part and where its row starts (along the bar)
    wifi: R,
    vol: R,
    badge: R,
    seps: Vec<R>,
    lines_vis: i32,
    total_lines: i32,
    qs_all: R,
}

fn layout(bar: &Bar, sh: &Shared, cell_dip: i32) -> Layout {
    let s = bar.scale;
    let vertical = bar.cfg.edge.vertical();
    let (cw, ch) = (bar.rect.w(), bar.rect.h());
    let thick = if vertical { cw } else { ch };
    let length = if vertical { ch } else { cw };
    // the resize grip is only a thin strip on the inner edge that overlays the content,
    // so the icons stay centred across the full thickness
    let g = (5.0 * s).round() as i32;
    let cell_min = (cell_dip as f64 * s).round() as i32;
    let usable = thick.max(cell_min);
    let layers = (usable / cell_min).max(1);
    let cell = usable / layers; // square cells
    let off = 0;
    let m = |u0: i32, v0: i32, u1: i32, v1: i32| {
        if vertical {
            R { l: u0, t: v0, r: u1, b: v1 }
        } else {
            R { l: v0, t: u0, r: v1, b: u1 }
        }
    };
    let gap = (8.0 * s).round() as i32;
    let show = bar.cfg.show;
    let on = |bit: u32| show & bit != 0;
    // the clock (vertical bars): as tall as its text, with the same padding below the date as at
    // the sides, and the time the same distance under the speaker icon. clock_top is where the
    // time's digits start, relative to the clock's rect (it can reach up into the volume cell's margin).
    let (clock_len, clock_top, clock_gap) = if !on(SHOW_CLOCK) {
        (0, 0, 0.0)
    } else if vertical {
        let avail = usable as f64 - 4.0 * s;
        let tp = (avail / 2.9).min(30.0 * s).max(12.0);
        let dp = (avail / 3.8).min(13.0 * s).max(9.0);
        // the date gets the same room above and below as at its sides (where that is more)
        let pd = if bar.date_w > 0 { (usable - bar.date_w) as f64 / 2.0 } else { 0.0 };
        let gap = (CLOCK_GAP * s).max(pd);
        let block = CAP * tp + gap + CAP * dp;
        let p = ((usable as f64 - 2.3 * tp) / 2.0).max(4.0 * s).max(pd);
        // starts just under the volume button's cell (never inside it, so the button keeps its own room)
        let top = 3.0 * s;
        ((top + block + p).max(1.0).round() as i32, top.round() as i32, gap as f32)
    } else {
        ((122.0 * s) as i32, 0, (CLOCK_GAP * s) as f32)
    };
    let qcell = (46.0 * s) as i32;
    // side by side when the bar is wide enough for two full-size buttons, otherwise stacked\r
    let side_by_side = vertical && usable >= qcell * 2;
    let (show_net, show_vol) = (on(SHOW_NET), on(SHOW_VOL));
    let qs_len = match (show_net, show_vol) {
        (true, true) => if side_by_side { qcell } else { qcell * 2 },
        (false, false) => 0,
        _ => qcell,
    };
    let tcols = (usable / (24.0 * s).max(1.0) as i32).max(1);
    let tcell = usable / tcols;
    let show_tray = on(SHOW_TRAY);
    let vis: Vec<usize> = if show_tray {
        sh.tray.iter().enumerate().filter(|(_, t)| !t.system && !t.overflow && !is_vpn(t)).map(|(i, _)| i).collect()
    } else {
        Vec::new()
    };
    let has_overflow = show_tray && sh.tray.iter().any(|t| t.overflow && !t.system && !is_vpn(t));
    let has_usb = !sh.net.drives.is_empty();
    let tray_items = vis.len() + has_overflow as usize + has_usb as usize;
    let trows = ((tray_items as i32) + tcols - 1) / tcols;
    let tray_len = trows * tcell;

    let clock = m(off, length - clock_len, off + usable, length);
    let _ = qs_len;
    // quick settings: now playing (while something plays or is paused), EZ Image's scissors,
    // network and volume, one row each in the user's order (dragged into place), above the
    // clock. Network and volume share a row on a wide bar when they are next to each other.
    let media_on = sh.media.active && on(SHOW_MEDIA);
    let ez_on = on(SHOW_EZ) && crate::ezimage::ENABLED.load(std::sync::atomic::Ordering::Relaxed);
    let units: Vec<Qs> = qs_order()
        .into_iter()
        .filter(|u| match u {
            Qs::Media => media_on,
            Qs::Ez => ez_on,
            Qs::Net => show_net,
            Qs::Vol => show_vol,
        })
        .collect();
    let rows = qs_lines(&units, is_small, side_by_side, tcols as usize);
    let row_len = |small: bool| if small { tcell } else { qcell };
    let qs_v1 = length - clock_len;
    let media_v0 = qs_v1 - rows.iter().map(|r| row_len(r.1)).sum::<i32>(); // top of the quick settings
    let (mut wifi, mut vol) = (R::default(), R::default());
    let mut qs_items: Vec<(R, Hit)> = Vec::new();
    let mut qs_rows: Vec<(Qs, i32)> = Vec::new();
    let mut v1 = media_v0;
    for (row, small) in &rows {
        let v0 = v1;
        v1 = v0 + row_len(*small);
        let n = row.len() as i32;
        for (k, u) in row.iter().enumerate() {
            let (u0, u1) = if *small {
                (off + k as i32 * tcell, off + (k as i32 + 1) * tcell) // where a tray icon would be
            } else {
                (off + usable * k as i32 / n, off + usable * (k as i32 + 1) / n)
            };
            let r = m(u0, v0, u1, v1);
            qs_rows.push((*u, v0));
            match u {
                Qs::Net => wifi = r,
                Qs::Vol => vol = r,
                Qs::Ez => qs_items.push((r, Hit::Ez)),
                Qs::Media if side_by_side && !small => {
                    qs_items.push((m(off, v0, off + usable / 2, v1), Hit::MediaPlay));
                    qs_items.push((m(off + usable / 2, v0, off + usable, v1), Hit::MediaNext));
                }
                Qs::Media => qs_items.push((r, Hit::Media)),
            }
        }
    }
    // the network and volume panel opens from both their buttons
    let qs_all = match (wifi.w() > 0, vol.w() > 0) {
        (true, true) => R { l: wifi.l.min(vol.l), t: wifi.t.min(vol.t), r: wifi.r.max(vol.r), b: wifi.b.max(vol.b) },
        (true, false) => wifi,
        _ => vol,
    };
    let (bsz, pad2) = if is_small(Qs::Net) { ((11.0 * s) as i32, 0) } else { ((18.0 * s) as i32, (2.0 * s) as i32) };
    let badge = if wifi.w() > 0 { R { l: wifi.r - bsz - pad2, t: wifi.b - bsz - pad2, r: wifi.r - pad2, b: wifi.b - pad2 } } else { R::default() };
    let tray_v1 = media_v0 - gap;
    let tray_v0 = tray_v1 - tray_len;
    let icon_len = (tray_v0 - gap).max(cell);

    let mut items = Vec::new();
    // Start + windows
    let order: Vec<Hit> = slot_order(sh)
        .into_iter()
        .filter(|h| match h {
            Hit::Start => on(SHOW_START),
            Hit::Win(_) | Hit::Pin(_) | Hit::Launch(_) => on(SHOW_APPS),
            _ => true,
        })
        .collect();
    let n = order.len() as i32;
    let lines_vis = (icon_len / cell).max(1);
    let total_lines = (n + layers - 1) / layers;
    let scroll = bar.scroll.clamp(0, (total_lines - lines_vis).max(0));
    for (i, hit) in order.iter().enumerate() {
        let i = i as i32;
        let line = i / layers - scroll;
        let pos = i % layers;
        if line < 0 || line >= lines_vis {
            continue;
        }
        let r = m(off + pos * cell, line * cell, off + (pos + 1) * cell, (line + 1) * cell);
        items.push((r, *hit));
    }
    // tray grid
    for (k, idx) in vis.iter().enumerate() {
        let (col, row) = (k as i32 % tcols, k as i32 / tcols);
        items.push((m(off + col * tcell, tray_v0 + row * tcell, off + (col + 1) * tcell, tray_v0 + (row + 1) * tcell), Hit::Tray(*idx)));
    }
    if has_overflow {
        let k = vis.len() as i32;
        let (col, row) = (k % tcols, k / tcols);
        items.push((m(off + col * tcell, tray_v0 + row * tcell, off + (col + 1) * tcell, tray_v0 + (row + 1) * tcell), Hit::Chevron));
    }
    if has_usb {
        let k = vis.len() as i32 + has_overflow as i32;
        let (col, row) = (k % tcols, k / tcols);
        items.push((m(off + col * tcell, tray_v0 + row * tcell, off + (col + 1) * tcell, tray_v0 + (row + 1) * tcell), Hit::Usb));
    }
    items.extend(qs_items);
    let grip = match bar.cfg.edge {
        Edge::Left => R { l: cw - g, t: 0, r: cw, b: ch },
        Edge::Right => R { l: 0, t: 0, r: g, b: ch },
        Edge::Top => R { l: 0, t: ch - g, r: cw, b: ch },
        Edge::Bottom => R { l: 0, t: 0, r: cw, b: g },
    };
    let inset = (6.0 * s) as i32;
    let mut seps = Vec::new();
    if show_tray && tray_items > 0 {
        seps.push(m(off + inset, tray_v0 - gap / 2, off + usable - inset, tray_v0 - gap / 2 + 1));
    }
    if !rows.is_empty() || clock_len > 0 {
        seps.push(m(off + inset, media_v0 - gap / 2 + 2, off + usable - inset, media_v0 - gap / 2 + 3));
    }
    Layout { items, grip, clock, clock_top, clock_gap, wifi, vol, badge, seps, lines_vis, total_lines, qs_all, qs_rows }
}

/// Whether two targets (an exe, or an app in the Apps folder) start the same app.
fn same_app_path(a: &str, b: &str) -> bool {
    if a.eq_ignore_ascii_case(b) {
        return true;
    }
    match (a.starts_with(APPS_FOLDER), b.starts_with(APPS_FOLDER)) {
        (true, true) => false,
        (true, false) => crate::launcher::package_target(b).is_some_and(|t| t.eq_ignore_ascii_case(a)),
        (false, true) => crate::launcher::package_target(a).is_some_and(|t| t.eq_ignore_ascii_case(b)),
        _ => crate::launcher::same_program(a, b),
    }
}

/// Index of the pin that starts `path`, if it's pinned.
fn pin_of(sh: &Shared, path: &str) -> Option<usize> {
    if path.is_empty() {
        return None;
    }
    sh.pins.iter().position(|p| same_app_path(p, path))
}

/// What the app area shows, in order: Start, the pinned apps (running ones take their pin's slot),
/// then the remaining open windows.
fn slot_order(sh: &Shared) -> Vec<Hit> {
    let assign = pin_assign(sh);
    let mut order = vec![Hit::Start];
    for it in &sh.order {
        match it {
            Item::P(path) => {
                if let Some(pi) = sh.pins.iter().position(|p| p.eq_ignore_ascii_case(path)) {
                    order.push(match assign[pi] {
                        Some(h) => Hit::Win(h),
                        None => Hit::Pin(pi),
                    });
                }
            }
            Item::W(h) => order.push(Hit::Win(*h)),
        }
    }
    // apps just started from Start (not pinned) that have no window yet
    LAUNCHING.with(|l| {
        for x in l.borrow().iter().filter(|x| !x.pinned) {
            order.push(Hit::Launch(x.id));
        }
    });
    order
}

/// Which open window sits in each pin's slot (the first one running that program).
fn pin_assign(sh: &Shared) -> Vec<Option<isize>> {
    let mut used: Vec<isize> = Vec::new();
    sh.pins
        .iter()
        .map(|p| {
            let w = sh.entries.iter().find(|e| !used.contains(&e.hwnd) && e.who.is(p)).map(|e| e.hwnd);
            if let Some(h) = w {
                used.push(h);
            }
            w
        })
        .collect()
}

/// A slot's place in the order list.
fn item_of(sh: &Shared, h: Hit) -> Option<Item> {
    match h {
        Hit::Pin(i) => sh.pins.get(i).map(|p| Item::P(p.clone())),
        Hit::Win(w) => {
            let assign = pin_assign(sh);
            match assign.iter().position(|a| *a == Some(w)) {
                Some(pi) => Some(Item::P(sh.pins[pi].clone())),
                None => Some(Item::W(w)),
            }
        }
        _ => None,
    }
}

impl Shared {
    // An old pin may only become identifiable once its helper has a live parent.
    // Keep the first slot if both the helper and client were pinned.
    fn repair_pin(&mut self, helper: &str, client: &str) -> bool {
        let Some(i) = self.pins.iter().position(|p| p.eq_ignore_ascii_case(helper)).or_else(|| pin_of(self, helper)) else { return false };
        // another pin of it: the two become one (`i` itself can match too, as an older version)
        let other = self.pins.iter().enumerate().position(|(j, p)| j != i && same_app_path(p, client));
        let first = match other {
            Some(j) => {
                self.pins.remove(i.max(j));
                i.min(j)
            }
            None => i,
        };
        self.pins[first] = client.to_string();
        let mut taken = false;
        self.order.retain_mut(|item| {
            let Item::P(p) = item else { return true };
            if !p.eq_ignore_ascii_case(helper) && !p.eq_ignore_ascii_case(client) {
                return true;
            }
            if taken {
                return false;
            }
            *p = client.to_string();
            taken = true;
            true
        });
        true
    }

    #[cfg(test)]
    fn with_pins(pins: &[&str]) -> Shared {
        let pins: Vec<String> = pins.iter().map(|p| p.to_string()).collect();
        Shared { order: pins.iter().cloned().map(Item::P).collect(), pins, ..Shared::default() }
    }

    /// Apps that update themselves move to a new folder each time: point their pins there. True
    /// if any pin changed.
    fn follow_updates(&mut self) -> bool {
        let moved: Vec<(String, String)> = self.pins.iter().filter_map(|p| Some((p.clone(), crate::launcher::moved_to(p)?))).collect();
        let mut changed = false;
        for (old, new) in moved {
            log(&format!("taskbar: a pinned app moved: {old} -> {new}"));
            changed |= self.repair_pin(&old, &new);
        }
        changed
    }

    /// Keeps the order list in step with the pins and the open windows: pinned apps and
    /// unpinned windows share one list, so they can be mixed freely. Returns true if it changed.
    fn sync_order(&mut self) -> bool {
        let before = self.order.clone();
        let assign = pin_assign(self);
        let taken: Vec<isize> = assign.iter().flatten().copied().collect();
        let pins = self.pins.clone();
        let entries: Vec<isize> = self.entries.iter().map(|e| e.hwnd).collect();
        self.order.retain(|it| match it {
            Item::P(p) => pins.iter().any(|q| q.eq_ignore_ascii_case(p)),
            Item::W(h) => entries.contains(h) && !taken.contains(h),
        });
        for p in &pins {
            if !self.order.iter().any(|it| matches!(it, Item::P(q) if q.eq_ignore_ascii_case(p))) {
                self.order.push(Item::P(p.clone()));
            }
        }
        for h in &entries {
            if !taken.contains(h) && !self.order.iter().any(|it| *it == Item::W(*h)) {
                self.order.push(Item::W(*h));
            }
        }
        self.order != before
    }

    /// The pin list follows the order the pinned apps have on the bar.
    fn rebuild_pins(&mut self) {
        let old: Vec<(String, isize)> = self.pins.iter().cloned().zip(self.pin_icons.iter().copied().chain(std::iter::repeat(0))).collect();
        let pins: Vec<String> = self
            .order
            .iter()
            .filter_map(|it| if let Item::P(p) = it { Some(p.clone()) } else { None })
            .collect();
        self.pin_icons = pins
            .iter()
            .map(|p| old.iter().find(|(q, _)| q.eq_ignore_ascii_case(p)).map(|(_, i)| *i).unwrap_or(0))
            .collect();
        self.pins = pins;
    }
}

fn hit_test(lay: &Layout, sh: &Shared, x: i32, y: i32) -> Hit {
    if !locked() && lay.grip.contains(x, y) {
        return Hit::Grip;
    }
    if sh.tray.iter().any(is_vpn) && lay.badge.contains(x, y) {
        return Hit::Vpn;
    }
    if lay.wifi.contains(x, y) {
        return Hit::Wifi;
    }
    if lay.vol.contains(x, y) {
        return Hit::Volume;
    }
    if lay.clock.contains(x, y) {
        return Hit::Clock;
    }
    for (r, h) in &lay.items {
        if r.contains(x, y) {
            return *h;
        }
    }
    Hit::None
}

fn item_rect(lay: &Layout, h: Hit) -> Option<R> {
    match h {
        Hit::Wifi => Some(lay.wifi),
        Hit::Volume => Some(lay.vol),
        Hit::Vpn => Some(lay.badge),
        Hit::Clock => Some(lay.clock),
        _ => lay.items.iter().find(|(_, x)| *x == h).map(|(r, _)| *r),
    }
}

// ============================================================================
//  Painting
// ============================================================================
struct AppIcon {
    size: i32,
    small: Option<Vec<(Col, f32)>>, // size x size colours and opacities, of an icon bigger than that
    shadow: Vec<(i32, i32, f32)>, // offsets from the icon's top left and opacity
}

unsafe fn app_icon(icon: HICON) -> AppIcon {
    let mut full = 32;
    let mut ii: ICONINFO = zeroed();
    if GetIconInfo(icon, &mut ii).is_ok() {
        let mut bm: BITMAP = zeroed();
        let bmp = if !ii.hbmColor.is_invalid() { ii.hbmColor } else { ii.hbmMask };
        if GetObjectW(bmp.into(), size_of::<BITMAP>() as i32, Some(&mut bm as *mut _ as *mut c_void)) != 0 {
            full = bm.bmWidth.clamp(16, 512);
        }
        if !ii.hbmColor.is_invalid() {
            let _ = DeleteObject(ii.hbmColor.into());
        }
        if !ii.hbmMask.is_invalid() {
            let _ = DeleteObject(ii.hbmMask.into());
        }
    }
    // some apps give their window an icon of 512 pixels: no bigger on the bar than the others
    let size = full.min(GetSystemMetrics(SM_CXICON).max(16));
    // Draw on black and white. The difference is how much background shows through,
    // for both alpha icons and old-style masked icons. GDI's alpha byte isn't reliable.
    let mut back = Back::new(full * 2, full);
    for row in back.px_mut().chunks_exact_mut(2 * full as usize) {
        row[..full as usize].fill(0);
        row[full as usize..].fill(0xffffff);
    }
    let black = DrawIconEx(back.dc, 0, 0, icon, full, full, 0, None, DI_NORMAL);
    let white = DrawIconEx(back.dc, full, 0, icon, full, full, 0, None, DI_NORMAL);
    let _ = GdiFlush();
    let (mut shadow, mut small) = (Vec::new(), None);
    if black.is_ok() && white.is_ok() && !back.px().is_empty() {
        if full > size {
            let px = shrink(back.px(), full as usize, size as usize);
            shadow = icon_shadow(&px, size as usize);
            small = Some(see_through(&px, size as usize));
        } else {
            shadow = icon_shadow(back.px(), size as usize);
        }
    }
    back.free();
    AppIcon { size, small, shadow }
}

/// An icon drawn on black and, next to it, on white: from `full` to `size` pixels, each the
/// average of the ones it covers (DrawIconEx skips pixels, which leaves ragged edges).
fn shrink(px: &[u32], full: usize, size: usize) -> Vec<u32> {
    let r = full as f32 / size as f32;
    // the pixels that new pixel `i` covers, and how much of each
    let covers = |i: usize| {
        let (a, b) = (i as f32 * r, (i + 1) as f32 * r);
        (a as usize..(b.ceil() as usize).min(full)).map(move |j| (j, (b.min(j as f32 + 1.0) - a.max(j as f32)).max(0.0)))
    };
    let mut out = vec![0; 2 * size * size];
    for (i, o) in out.iter_mut().enumerate() {
        let (x, y) = (i % (2 * size), i / (2 * size));
        let left = if x < size { 0 } else { full };
        let (mut sum, mut all) = ([0f32; 3], 0f32);
        for (sy, wy) in covers(y) {
            for (sx, wx) in covers(x % size) {
                let p = px[sy * 2 * full + left + sx];
                for (k, v) in sum.iter_mut().enumerate() {
                    *v += wx * wy * ((p >> (8 * k)) & 255) as f32;
                }
                all += wx * wy;
            }
        }
        *o = (0..3).map(|k| ((sum[k] / all).round() as u32) << (8 * k)).sum();
    }
    out
}

/// The colours and opacities of an icon drawn on black and, next to it, on white.
fn see_through(px: &[u32], size: usize) -> Vec<(Col, f32)> {
    let at = |i: usize| {
        let (b, w) = (px[i], px[i + size]);
        let a = 1.0 - (w & 255).saturating_sub(b & 255) as f32 / 255.0;
        let ch = |sh: u32| if a > 0.0 { (((b >> sh) & 255) as f32 / a).round().min(255.0) as u32 } else { 0 };
        (c(ch(16), ch(8), ch(0)), a)
    };
    (0..size * size).map(|i| at(i / size * 2 * size + i % size)).collect()
}

// A centred two-pixel blur keeps white strokes visible against the white selector.
// Cache only the pixels that won't be covered by the icon when we draw it on top.
fn icon_shadow(pixels: &[u32], size: usize) -> Vec<(i32, i32, f32)> {
    const WEIGHTS: [f32; 5] = [1.0, 4.0, 6.0, 4.0, 1.0];
    let stride = size + 4;
    let mut blur = vec![0.0; stride * stride];
    let alpha = |x: usize, y: usize| {
        let i = y * 2 * size + x;
        1.0 - (pixels[i + size] & 255).saturating_sub(pixels[i] & 255) as f32 / 255.0
    };
    for y in 0..size {
        for x in 0..size {
            let a = alpha(x, y);
            if a == 0.0 {
                continue;
            }
            for (dy, wy) in WEIGHTS.iter().enumerate() {
                for (dx, wx) in WEIGHTS.iter().enumerate() {
                    blur[(y + dy) * stride + x + dx] += a * wy * wx;
                }
            }
        }
    }
    let mut shadow = Vec::new();
    for (i, weight) in blur.into_iter().enumerate() {
        let x = (i % stride) as i32 - 2;
        let y = (i / stride) as i32 - 2;
        if x >= 0 && y >= 0 && x < size as i32 && y < size as i32 && alpha(x as usize, y as usize) == 1.0 {
            continue;
        }
        let opacity = weight * (0.8 / 256.0);
        if opacity > 0.0 {
            shadow.push((x, y, opacity));
        }
    }
    shadow
}

#[test]
fn white_icon_casts_a_soft_shadow_on_white() {
    // A solid white square with transparent margins, like a white app glyph.
    let mut pixels = [0u32; 16 * 16];
    for row in pixels.chunks_exact_mut(16).skip(4).take(8) {
        row[4..12].fill(0xffffffff);
    }
    unsafe {
        let icon = CreateIcon(None, 16, 16, 1, 32, [0xff; 32].as_ptr(), pixels.as_ptr().cast()).unwrap();
        let mut back = Back::new(16, 16);
        back.px_mut().fill(0xffffff);
        draw_app_icon(&back.canvas(), back.dc, &mut HashMap::new(), icon.0 as isize, ' ', 8, 8, 1.0);
        let _ = GdiFlush();
        let row: Vec<_> = back.px()[8 * 16..9 * 16].iter().map(|p| p & 255).collect();
        back.free();
        let _ = DestroyIcon(icon);
        assert_eq!(row[1], 255);
        assert!(row[3] < row[2] && row[2] < 255);
        assert_eq!(row[4], 255);
        assert_eq!(row[12], row[3]);
    }
}

#[test]
fn a_huge_icon_is_as_big_as_the_others() {
    // 512 pixels: red, but see-through in the left quarter
    let mut pixels = vec![0u32; 512 * 512];
    for row in pixels.chunks_exact_mut(512) {
        row[128..].fill(0xffff0000);
    }
    unsafe {
        let icon = CreateIcon(None, 512, 512, 1, 32, vec![0; 512 * 64].as_ptr(), pixels.as_ptr().cast()).unwrap();
        let n = GetSystemMetrics(SM_CXICON);
        let mut back = Back::new(100, 100);
        back.px_mut().fill(0x00ff00);
        assert_eq!(draw_app_icon(&back.canvas(), back.dc, &mut HashMap::new(), icon.0 as isize, ' ', 50, 50, 1.0), n);
        let _ = GdiFlush();
        let row: Vec<u32> = back.px()[50 * 100..51 * 100].iter().map(|p| p & 0xffffff).collect();
        back.free();
        let _ = DestroyIcon(icon);
        let l = (50 - n / 2) as usize;
        let (red, end) = (l + n as usize / 4, l + n as usize);
        assert!(row[red..end].iter().all(|p| *p == 0xff0000), "{row:x?}");
        assert_eq!((row[l], row[end + 3]), (0x00ff00, 0x00ff00)); // what is behind it, also around it
    }
}

/// The square used for both the hover highlight and the selector (so they match).
fn sel_square(r: R, s: f32) -> R {
    let pad = (5.0 * s).round() as i32;
    let side = (r.w().min(r.h()) - 2 * pad).max(8);
    let (cx, cy) = ((r.l + r.r) / 2, (r.t + r.b) / 2);
    R { l: cx - side / 2, t: cy - side / 2, r: cx - side / 2 + side, b: cy - side / 2 + side }
}

/// Moves everything that animates a step towards where it should be: icon positions (so the
/// bar reflows smoothly), icons sliding in from / out to the edge, the new-app dot, the
/// underlines and the selector. Returns true while something is still in motion.
fn animate(bar: &mut Bar, sh: &Shared, lay: &Layout) -> bool {
    let now = now_ms();
    let first = bar.anim_t == 0.0;
    let dt = if first { 16.0 } else { (now - bar.anim_t).clamp(0.0, 50.0) } as f32;
    bar.anim_t = now;
    let geom = (bar.rect.l, bar.rect.t, bar.rect.r, bar.rect.b, bar.cfg.edge);
    let snap = first || geom != bar.geom; // the bar itself moved/resized: don't glide the icons
    bar.geom = geom;
    let (ix, iy) = bar.cfg.edge.inward();
    let out = (-ix as f32, -iy as f32);
    let k = |tau: f32| 1.0 - (-dt / tau).exp();
    let mut busy = false;
    // quick-settings rows glide to a new place when reordered
    for (u, v0) in &lay.qs_rows {
        let t = *v0 as f32;
        let p = bar.qs_pos.entry(*u as u8).or_insert(t);
        let d = t - *p;
        if snap || d.abs() < 0.5 {
            *p = t;
        } else {
            *p += d * k(70.0);
            busy = true;
        }
    }
    let sel_prev = bar.sel;
    // the Start logo turns colourful while hovered
    let lt = if bar.hover == Some(Hit::Start) { 1.0 } else { 0.0 };
    bar.logo += (lt - bar.logo) * k(if lt > 0.5 { 90.0 } else { 160.0 });
    if (lt - bar.logo).abs() < 0.01 {
        bar.logo = lt;
    } else {
        busy = true;
    }

    // launches still loading (until a new window of theirs shows up) and progress bars keep
    // the bar animating
    let mut opened: Vec<isize> = Vec::new();
    LAUNCHING.with(|l| {
        let mut l = l.borrow_mut();
        if l.is_empty() {
            return;
        }
        let ends = launch_windows(&l, &sh.entries);
        let front = sh.entries.iter().find(|e| e.hwnd == sh.active);
        let mut ends = ends.into_iter();
        l.retain(|x| match ends.next().flatten() {
            Some(h) => {
                opened.push(h);
                false
            }
            None => !x.over(now, front),
        });
    });
    LAUNCH_DONE.with(|d| {
        let mut d = d.borrow_mut();
        d.retain(|(_, t)| now - t < 5000.0);
        d.extend(opened.into_iter().map(|h| (h, now)));
    });
    if LAUNCHING.with(|l| !l.borrow().is_empty()) || crate::progress::any() || crate::progress::overlay_busy(now) || attention_busy(now) {
        busy = true;
    }
    PROG_SHOWN.with(|ps| {
        let mut ps = ps.borrow_mut();
        for e in &sh.entries {
            let live = crate::progress::get(e.hwnd);
            if live.is_none() && !ps.contains_key(&e.hwnd) {
                continue;
            }
            let (tp, tv) = match live {
                Some((st, v)) => (1.0, if st == crate::progress::TBPF_INDETERMINATE { 0.0 } else { v }),
                None => (0.0, ps.get(&e.hwnd).map(|x| x.1).unwrap_or(0.0)),
            };
            let x = ps.entry(e.hwnd).or_insert((0.0, tv));
            x.0 += (tp - x.0) * k(110.0);
            x.1 += (tv - x.1) * k(160.0);
            if (tp - x.0).abs() > 0.005 || (tv - x.1).abs() > 0.002 {
                busy = true;
            }
        }
        ps.retain(|h, x| x.0 > 0.005 || crate::progress::get(*h).is_some());
    });

    // 1. everything that is laid out right now
    let mut present: Vec<isize> = Vec::new();
    let mut side = 0.0f32;
    for (r, hit) in &lay.items {
        let Some(key) = slot_key(*hit) else { continue };
        present.push(key);
        let (tx, ty) = (r.l as f32, r.t as f32);
        let (w, h) = (r.w() as f32, r.h() as f32);
        side = w.min(h);
        let entry = if let Hit::Win(wh) = hit { sh.entries.iter().find(|e| e.hwnd == *wh) } else { None };
        let is_win = entry.is_some();
        let pinned = entry.map(|e| sh.pins.iter().any(|p| e.who.is(p))).unwrap_or(!is_win);
        let mut created = false;
        let sl = bar.anim.entry(key).or_insert_with(|| {
            created = true;
            let fresh = !first && ((is_win && !pinned) || matches!(hit, Hit::Launch(_)));
            Slot {
                x: tx + if fresh { out.0 * w } else { 0.0 },
                y: ty + if fresh { out.1 * h } else { 0.0 },
                w,
                h,
                appear: if fresh { 0.0 } else { 1.0 },
                born: if first || !is_win { 1.0 } else { 0.0 },
                ..Slot::default()
            }
        });
        if created && !first {
            // the window of an app launched from its pin: no new-app dot; the loading dot itself
            // turns into the selector (or grows into the underline)
            if let Some(e) = entry {
                if LAUNCH_DONE.with(|d| d.borrow().iter().any(|(h, _)| *h == e.hwnd)) {
                    sl.born = 1.0;
                    sl.ul = 0.0;
                    // it takes over where the launching icon was: no slide-in
                    sl.appear = 1.0;
                    sl.x = tx;
                    sl.y = ty;
                    sl.from_dot = Some((launch_dot_x(now), now));
                }
            }
        }
        sl.dying = false;
        sl.w = w;
        sl.h = h;
        sl.pinned = pinned;
        match hit {
            Hit::Pin(i) => {
                sl.icon = sh.pin_icons.get(*i).copied().unwrap_or(0);
                if sl.icon == 0 {
                    sl.letter = sh.pins.get(*i).and_then(|p| app_name(p).chars().next()).unwrap_or(' ');
                }
            }
            Hit::Launch(id) => {
                let (icon, exe) = LAUNCHING.with(|l| l.borrow().iter().find(|x| x.id == *id).map(|x| (x.icon, x.exe.clone()))).unwrap_or_default();
                sl.icon = icon;
                if icon == 0 {
                    sl.letter = app_name(&exe).chars().next().unwrap_or(' ');
                }
            }
            _ => {
                if let Some(e) = entry {
                    sl.icon = e.icon;
                    sl.letter = e.title.chars().next().unwrap_or(' ');
                }
            }
        }
        // position
        if snap {
            sl.x = tx;
            sl.y = ty;
        } else {
            sl.x += (tx - sl.x) * k(65.0);
            sl.y += (ty - sl.y) * k(65.0);
            if (tx - sl.x).abs() < 0.4 && (ty - sl.y).abs() < 0.4 {
                sl.x = tx;
                sl.y = ty;
            } else {
                busy = true;
            }
        }
        // slide in from the outer edge
        if sl.appear < 1.0 {
            sl.appear += (1.0 - sl.appear) * k(70.0);
            if sl.appear > 0.99 {
                sl.appear = 1.0;
            } else {
                busy = true;
            }
        }
        // new-app sequence: dot, then underline
        if sl.born < 1.0 {
            sl.born = (sl.born + dt / 420.0).min(1.0);
            busy = true;
        }
        // underlines
        let min = entry.map(|e| e.minimized).unwrap_or(false);
        let (cx, cy) = (sl.x + w / 2.0, sl.y + h / 2.0);
        // hidden only while the selector square sits on it; as soon as the selector is a thin
        // line again the app's own underline (white or grey) takes over, same shape and colour
        let covered = sel_prev.a > 0.02
            && ((sel_prev.x - cx).powi(2) + (sel_prev.y - cy).powi(2)).sqrt() < 0.4 * side.max(1.0);
        let tl = if is_win && !covered { 1.0 } else { 0.0 };
        let tm = if is_win && min { 1.0 } else { 0.0 };
        if first {
            sl.ul = tl;
            sl.mn = tm;
        } else if sl.born < 0.8 {
            sl.ul = 1.0; // the dot/underline sequence is drawn instead
            sl.mn = 0.0;
        } else if covered {
            // the selector has taken this underline over (it starts out exactly as it): hide it at
            // once rather than fading, so there are never two lines at the same time
            sl.ul = 0.0;
            sl.mn = tm;
        } else {
            for (cur, t) in [(&mut sl.ul, tl), (&mut sl.mn, tm)] {
                *cur += (t - *cur) * k(85.0);
                if (t - *cur).abs() < 0.01 {
                    *cur = t;
                } else {
                    busy = true;
                }
            }
        }
    }

    // 2. slots that are no longer laid out: a closed window slides out to the edge
    let keys: Vec<isize> = bar.anim.keys().copied().collect();
    for key in keys {
        if present.contains(&key) {
            continue;
        }
        let gone = key > 0 && !sh.entries.iter().any(|e| e.hwnd == key);
        let sl = bar.anim.get_mut(&key).unwrap();
        if gone && !sl.pinned && !snap && sl.icon != 0 {
            sl.dying = true;
            sl.appear += (0.0 - sl.appear) * k(65.0);
            sl.ul += (0.0 - sl.ul) * k(65.0);
            if sl.appear < 0.03 {
                bar.anim.remove(&key);
            } else {
                busy = true;
            }
        } else {
            bar.anim.remove(&key);
        }
    }

    // 3. the selector
    if side > 0.0 {
        bar.sel.side = side;
    }
    let want = sh
        .entries
        .iter()
        .find(|e| e.hwnd == sh.active && !e.minimized)
        .map(|e| e.hwnd)
        .and_then(|h| {
            bar.anim
                .get(&h)
                .filter(|sl| !sl.dying)
                .map(|sl| (h, (sl.x + sl.w / 2.0, sl.y + sl.h / 2.0), sl.born >= 0.8, sl.ul, sl.mn, sl.from_dot.filter(|d| now - d.1 < 1500.0).map(|d| d.0)))
        });
    let owner_ctr = bar.anim.get(&bar.sel.owner).map(|sl| (sl.x + sl.w / 2.0, sl.y + sl.h / 2.0));
    let owner_min = sh.entries.iter().find(|e| e.hwnd == bar.sel.owner).map(|e| e.minimized).unwrap_or(false);
    let mut handoff: Option<(isize, f32)> = None;
    let sel = &mut bar.sel;
    let shown = sel.a > 0.02;
    match want {
        Some((w, ctr, true, ul, mn, dot)) => {
            if let (Some(dx), true) = (dot, sel.owner != w) {
                // just launched: the selector starts as the loading dot (a collapsed line of no
                // length is exactly that dot), right where the dot was, and grows from there
                sel.x = ctr.0 + dx * 18.0 * bar.scale as f32;
                sel.y = ctr.1;
                sel.m = 0.0;
                sel.a = 0.0;
                sel.mn = 0.0;
            } else if !shown || (sel.m < 0.15 && sel.owner != w) {
                // appears out of the app's own underline (same width, colour and opacity, so
                // there's no seam), then grows into the square
                sel.x = ctr.0;
                sel.y = ctr.1;
                sel.m = if first { 1.0 } else { 0.0 };
                sel.a = if first { 1.0 } else { ul };
                sel.mn = if first { 0.0 } else { mn };
            } else {
                sel.x += (ctr.0 - sel.x) * k(55.0);
                sel.y += (ctr.1 - sel.y) * k(55.0);
                if (ctr.0 - sel.x).abs() < 0.4 && (ctr.1 - sel.y).abs() < 0.4 {
                    sel.x = ctr.0;
                    sel.y = ctr.1;
                } else {
                    busy = true;
                }
            }
            sel.owner = w;
            sel.mn += (0.0 - sel.mn) * k(70.0);
            if sel.mn < 0.01 {
                sel.mn = 0.0;
            } else {
                busy = true;
            }
            sel.m += (1.0 - sel.m) * k(60.0);
            sel.a += (1.0 - sel.a) * k(60.0);
            if sel.m > 0.99 {
                sel.m = 1.0;
            } else {
                busy = true;
            }
            if sel.a > 0.99 {
                sel.a = 1.0;
            } else {
                busy = true;
            }
        }
        _ => {
            // nothing to select (or the new app is still being born): collapse into an underline
            // where it is, which then shrinks and fades into the app's own underline
            if shown {
                if let Some(oc) = owner_ctr {
                    sel.x += (oc.0 - sel.x) * k(55.0);
                    sel.y += (oc.1 - sel.y) * k(55.0);
                }
                // if the app is being minimised the collapsing line also turns short and grey
                sel.mn += ((owner_min as i32 as f32) - sel.mn) * k(60.0);
                sel.m += (0.0 - sel.m) * k(50.0);
                if sel.m < 0.01 {
                    // fully a line now, looking exactly like the app's own underline: hand over to
                    // it in the same frame (no fade, no second line growing in under it)
                    sel.m = 0.0;
                    sel.a = 0.0;
                    handoff = Some((sel.owner, sel.mn));
                }
                busy = true;
            }
        }
    }
    if let Some((w, _, _, _, _, Some(_))) = want {
        if let Some(sl) = bar.anim.get_mut(&w) {
            sl.from_dot = None; // used
        }
    }
    if let Some((owner, mn)) = handoff {
        if let Some(sl) = bar.anim.get_mut(&owner) {
            sl.ul = 1.0;
            sl.mn = mn;
        }
    }
    // 4. the hover highlight glides from item to item instead of jumping
    let s = bar.scale as f32;
    let hover_t: Option<([f32; 4], f32)> = bar.hover.and_then(|h| {
        let inset = |r: R, i: i32| [(r.l + i) as f32, (r.t + i) as f32, (r.r - i) as f32, (r.b - i) as f32];
        match h {
            Hit::Start | Hit::Win(_) | Hit::Pin(_) => {
                let r = lay.items.iter().find(|(_, x)| *x == h).map(|(r, _)| *r)?;
                let dr = match slot_key(h).and_then(|k| bar.anim.get(&k)) {
                    Some(sl) => {
                        let off = 1.0 - sl.appear;
                        let l = (sl.x + out.0 * off * sl.w).round() as i32;
                        let t = (sl.y + out.1 * off * sl.h).round() as i32;
                        R { l, t, r: l + r.w(), b: t + r.h() }
                    }
                    None => r,
                };
                let q = sel_square(dr, s);
                Some(([q.l as f32, q.t as f32, q.r as f32, q.b as f32], 6.0 * s))
            }
            Hit::Tray(_) | Hit::Chevron | Hit::Usb => lay.items.iter().find(|(_, x)| *x == h).map(|(r, _)| (inset(*r, 1), 4.0 * s)),
            Hit::Media | Hit::MediaPlay | Hit::MediaNext | Hit::Ez => lay.items.iter().find(|(_, x)| *x == h).map(|(r, _)| (inset(*r, 1), 6.0 * s)),
            Hit::Wifi | Hit::Vpn => Some((inset(lay.wifi, 1), 6.0 * s)),
            Hit::Volume => Some((inset(lay.vol, 1), 6.0 * s)),
            _ => None,
        }
    });
    let hv = &mut bar.hov;
    match hover_t {
        Some((t, rad)) => {
            if hv[4] < 0.02 {
                hv[..4].copy_from_slice(&t);
                hv[5] = rad;
            } else {
                for i in 0..4 {
                    hv[i] += (t[i] - hv[i]) * k(45.0);
                    if (t[i] - hv[i]).abs() < 0.4 {
                        hv[i] = t[i];
                    } else {
                        busy = true;
                    }
                }
                hv[5] += (rad - hv[5]) * k(45.0);
            }
            hv[4] += (1.0 - hv[4]) * k(50.0);
            if hv[4] > 0.99 {
                hv[4] = 1.0;
            } else {
                busy = true;
            }
        }
        None => {
            if hv[4] > 0.0 {
                hv[4] += (0.0 - hv[4]) * k(60.0);
                if hv[4] < 0.02 {
                    hv[4] = 0.0;
                } else {
                    busy = true;
                }
            }
        }
    }
    busy
}

fn lerp(a: f32, b: f32, t: f32) -> f32 {
    a + (b - a) * t
}

/// Draw the app icon or letter tile and return its size for positioning the badge.
unsafe fn draw_app_icon(
    cv: &crate::canvas::Canvas,
    dc: HDC,
    icons: &mut HashMap<isize, AppIcon>,
    icon: isize,
    letter: char,
    cx: i32,
    cy: i32,
    s: f32,
) -> i32 {
    if icon != 0 {
        let handle = HICON(icon as *mut c_void);
        let app = icons.entry(icon).or_insert_with(|| app_icon(handle));
        let (l, t) = (cx - app.size / 2, cy - app.size / 2);
        for &(x, y, a) in &app.shadow {
            cv.blend(l + x, t + y, c(0, 0, 0), a);
        }
        if let Some(px) = &app.small {
            let _ = GdiFlush();
            for (i, &(col, a)) in px.iter().enumerate().filter(|(_, p)| p.1 > 0.0) {
                cv.blend(l + i as i32 % app.size, t + i as i32 / app.size, col, a);
            }
        } else {
            let _ = DrawIconEx(dc, l, t, handle, app.size, app.size, 0, None, DI_NORMAL);
        }
        app.size
    } else {
        let hs = (15.0 * s) as i32;
        let b = R { l: cx - hs, t: cy - hs, r: cx + hs, b: cy + hs };
        cv.rrect(b, 6.0 * s, c(84, 84, 84), 1.0);
        let ch: String = letter.to_uppercase().collect();
        // a font of its own, sized to the square: the clock's grows with the bar's width
        thread_local! { static LETTER: Cell<(i32, isize)> = const { Cell::new((0, 0)) }; }
        let px = (15.0 * s).round() as i32;
        let f = LETTER.with(|l| {
            let (z, f) = l.get();
            if z == px && f != 0 {
                return f;
            }
            if f != 0 {
                let _ = DeleteObject(HGDIOBJ(f as *mut c_void));
            }
            let f = make_font(px, 600);
            l.set((px, f));
            f
        });
        text(dc, f, &ch, b, c(235, 235, 235), DT_CENTER | DT_VCENTER | DT_SINGLELINE);
        (30.0 * s) as i32
    }
}

unsafe fn paint(bar: &mut Bar, sh: &Shared, cell_dip: i32, icons: &mut HashMap<isize, AppIcon>) -> bool {
    let mut ps = PAINTSTRUCT::default();
    let hdc = BeginPaint(bar.hwnd, &mut ps);
    let (cw, ch) = (bar.rect.w().max(1), bar.rect.h().max(1));
    // resources
    if bar.back.as_ref().map(|b| b.w != cw || b.h != ch).unwrap_or(true) {
        if let Some(b) = bar.back.as_mut() {
            b.free();
        }
        bar.back = Some(Back::new(cw, ch));
    }
    let s = bar.scale as f32;
    let mut lay = layout(bar, sh, cell_dip);
    let busy = animate(bar, sh, &lay);
    // quick-settings rows are drawn where they are gliding, not yet where they belong
    for (u, v0) in lay.qs_rows.clone() {
        let d = (bar.qs_pos.get(&(u as u8)).copied().unwrap_or(v0 as f32) - v0 as f32).round() as i32;
        if d == 0 {
            continue;
        }
        let (dx, dy) = if bar.cfg.edge.vertical() { (0, d) } else { (d, 0) };
        let mv = |r: &mut R| {
            if r.w() > 0 {
                *r = R { l: r.l + dx, t: r.t + dy, r: r.r + dx, b: r.b + dy };
            }
        };
        match u {
            Qs::Net => {
                mv(&mut lay.wifi);
                mv(&mut lay.badge);
            }
            Qs::Vol => mv(&mut lay.vol),
            _ => {
                for (r, h) in lay.items.iter_mut() {
                    if Qs::of(*h) == Some(u) {
                        mv(r);
                    }
                }
            }
        }
    }
    // the clock text shrinks to fit a narrow bar
    let avail = lay.clock.w() as f32 - 4.0 * s;
    let narrow = avail < 84.0 * s;
    let date_px = ((avail / if narrow { 3.8 } else { 6.9 }).min(13.0 * s).max(9.0)) as i32;
    // a horizontal bar: the time also fits its height (the digits, the gap and the date, with
    // room above and below), so a 1-wide bar doesn't cut the time off
    let fit_h = if bar.cfg.edge.vertical() {
        f32::MAX
    } else {
        (lay.clock.h() as f32 - 2.0 * 6.0 * s - lay.clock_gap - CAP as f32 * date_px as f32) / CAP as f32
    };
    let time_px = ((avail / 2.9).min(30.0 * s).min(fit_h).max(12.0)) as i32;
    if bar.fonts.map(|f| f.0 != time_px || f.1 != date_px).unwrap_or(true) {
        if let Some((_, _, a, b)) = bar.fonts {
            let _ = DeleteObject(HGDIOBJ(a as *mut c_void));
            let _ = DeleteObject(HGDIOBJ(b as *mut c_void));
        }
        bar.fonts = Some((time_px, date_px, make_font(time_px, 700), make_font(date_px, 600)));
    }
    let (_, _, f_time, f_date) = bar.fonts.unwrap();
    let back = bar.back.as_ref().unwrap();
    let cv = back.canvas();
    let dc = back.dc;

    cv.fill(R { l: 0, t: 0, r: cw, b: ch }, BG);
    // grip line on the inner edge
    let hot_grip = bar.hover == Some(Hit::Grip) || bar.mode == Mode::Grip;
    let gl = lay.grip;
    let line = match bar.cfg.edge {
        Edge::Left => R { l: gl.r - 1, t: gl.t, r: gl.r, b: gl.b },
        Edge::Right => R { l: gl.l, t: gl.t, r: gl.l + 1, b: gl.b },
        Edge::Top => R { l: gl.l, t: gl.b - 1, r: gl.r, b: gl.b },
        Edge::Bottom => R { l: gl.l, t: gl.t, r: gl.r, b: gl.t + 1 },
    };
    cv.fill(line, if hot_grip { c(150, 150, 150) } else { c(62, 62, 62) });
    for sp in &lay.seps {
        cv.fill(*sp, LINE);
    }

    let vpn_icon = sh.tray.iter().find(|t| is_vpn(t));
    // the selector: one white shape, a square on an app, an underline when collapsed
    let (ox, oy) = {
        let (ix, iy) = bar.cfg.edge.inward();
        (-ix as f32, -iy as f32)
    };
    let th = (3.0 * s).round().max(2.0);
    let line_h = th as i32;
    // the gliding hover highlight, drawn first so the selector is always above it
    if bar.hov[4] > 0.0 {
        let h = bar.hov;
        cv.rrect(R { l: h[0].round() as i32, t: h[1].round() as i32, r: h[2].round() as i32, b: h[3].round() as i32 }, h[5], HOT, h[4]);
    }
    if bar.sel.a > 0.0 && bar.sel.side > 0.0 {
        let sl = bar.sel;
        let pad = (5.0 * s).round();
        let sq = (sl.side - 2.0 * pad).max(8.0);
        // collapsed, the selector is exactly the app's underline: long and white for an open app,
        // short and grey for a minimised one, shrinking with its opacity
        let line_w = (lerp(18.0 * s, 7.0 * s, sl.mn) * sl.a).max(th);
        let line_col = mix_col(c(245, 245, 245), c(105, 105, 105), sl.mn * (1.0 - sl.m));
        let line_cy = sl.y + sl.side / 2.0 - 5.0 * s - th / 2.0;
        let (w, h) = (lerp(line_w, sq, sl.m), lerp(th, sq, sl.m));
        let cy = lerp(line_cy, sl.y, sl.m);
        let l = (sl.x - w / 2.0).round() as i32;
        let t = (cy - h / 2.0).round() as i32;
        // an app with a progress bar: the square's bottom edge lifts off the bar, so the bar stays
        // on the dark taskbar in its normal colours (no darkened version on the white square)
        let pp = PROG_SHOWN.with(|p| p.borrow().get(&sl.owner).map(|x| x.0)).unwrap_or(0.0).clamp(0.0, 1.0);
        let lift = ((th + 2.0 * s) * pp * pp * (3.0 - 2.0 * pp) * sl.m).round() as i32;
        cv.rrect(
            R { l, t, r: l + w.round() as i32, b: t + h.round() as i32 - lift },
            lerp(th / 2.0, 6.0 * s, sl.m),
            mix_col(line_col, c(255, 255, 255), sl.m),
            sl.a,
        );
    }
    for (r, hit) in &lay.items {
        let slot = slot_key(*hit).and_then(|k| bar.anim.get(&k));
        // where the cell is drawn right now (it glides and slides, the layout rect is the target)
        let dr = match slot {
            Some(sl) => {
                let off = 1.0 - sl.appear;
                let l = (sl.x + ox * off * sl.w).round() as i32;
                let t = (sl.y + oy * off * sl.h).round() as i32;
                R { l, t, r: l + r.w(), b: t + r.h() }
            }
            None => *r,
        };
        let (cx, cy) = ((dr.l + dr.r) / 2, (dr.t + dr.b) / 2);
        match hit {
            Hit::Start | Hit::Win(_) | Hit::Pin(_) | Hit::Launch(_) => {
                if let Hit::Start = hit {
                    let q = ((dr.w().min(dr.h()) as f32) * 0.19).round() as i32;
                    let gp = (2.0 * s).round().max(1.0) as i32;
                    // hovered, the four panes fade into the classic red, green, blue and yellow
                    let cols = [c(242, 80, 34), c(127, 186, 0), c(0, 164, 239), c(255, 185, 0)];
                    for (i, (dx, dy)) in [(0, 0), (1, 0), (0, 1), (1, 1)].into_iter().enumerate() {
                        let l = cx - q - gp / 2 + dx * (q + gp);
                        let t = cy - q - gp / 2 + dy * (q + gp);
                        cv.fill(R { l, t, r: l + q, b: t + q }, mix_col(c(235, 235, 235), cols[i], bar.logo));
                    }
                } else if let Some(sl) = slot {
                    // asking for attention: a red square flashes behind the icon, then shrinks into the underline
                    if let Hit::Win(h) = hit {
                        let (m, a, _) = attention(*h, now_ms());
                        if a > 0.01 {
                            let pad = 5.0 * s;
                            let sq = (dr.w().min(dr.h()) as f32 - 2.0 * pad).max(8.0);
                            let line_w = (lerp(18.0 * s, 7.0 * s, sl.mn) * sl.ul.max(0.3)).max(th);
                            let line_cy = (dr.b - line_h - (5.0 * s) as i32) as f32 + th / 2.0;
                            let (w, hh) = (lerp(line_w, sq, m), lerp(th, sq, m));
                            let ccy = lerp(line_cy, cy as f32, m);
                            let l = (cx as f32 - w / 2.0).round() as i32;
                            let t = (ccy - hh / 2.0).round() as i32;
                            cv.rrect(R { l, t, r: l + w.round() as i32, b: t + hh.round() as i32 }, lerp(th / 2.0, 6.0 * s, m), ATTN_RED, a);
                        }
                    }
                    // centred in the cell, so it sits dead centre in the selector square
                    let isz = draw_app_icon(&cv, dc, icons, sl.icon, sl.letter, cx, cy, s);
                    // the app's overlay badge (Discord's unread count...) on the icon's bottom-right corner
                    if let Hit::Win(h) = hit {
                        if let Some((ov, sc)) = crate::progress::overlay(*h, now_ms()) {
                            let osz = ((16.0 * s) * sc).round().max(1.0) as i32;
                            let (ox, oy) = (cx + isz / 2 - (6.0 * s) as i32, cy + isz / 2 - (6.0 * s) as i32);
                            let _ = DrawIconEx(dc, ox - osz / 2, oy - osz / 2, HICON(ov as *mut c_void), osz, osz, 0, None, DI_NORMAL);
                        }
                    }
                    // underlines: a new app is a dot that rises from below the icon and widens;
                    // the white line grows/fades in, the grey one is its smaller, faded sibling
                    let by = dr.b - line_h - (5.0 * s) as i32;
                    let white = c(245, 245, 245);
                    if sl.born < 0.8 {
                        let p1 = (sl.born / 0.35).clamp(0.0, 1.0); // the dot rises into place
                        let p2 = ((sl.born - 0.35) / 0.45).clamp(0.0, 1.0); // then widens into the underline
                        let wdt = lerp(th, 18.0 * s, p2 * p2 * (3.0 - 2.0 * p2)) as i32;
                        cv.rrect(
                            R { l: cx - wdt / 2, t: by, r: cx - wdt / 2 + wdt, b: by + line_h },
                            th / 2.0,
                            white,
                            p1.max(0.15),
                        );
                    } else {
                        // one line that grows/fades in and out, and morphs in place between the
                        // open look (white, long) and the minimised look (grey, short)
                        let win = if let Hit::Win(h) = hit { Some(*h) } else { None };
                        let pg = win.and_then(|h| PROG_SHOWN.with(|p| p.borrow().get(&h).copied())).filter(|x| x.0 > 0.005);
                        let now = now_ms();
                        if let (Some((pp, val)), Some(h)) = (pg, win) {
                            // downloading (or other progress): the underline widens into a grey track
                            let st = crate::progress::get(h).map(|x| x.0).unwrap_or(crate::progress::TBPF_NORMAL);
                            draw_progress(&cv, bar, &dr, cx, by, line_h, th, s, sl, pp, val, st, now);
                        } else if sl.ul > 0.01 {
                            let wdt = ((lerp(18.0 * s, 7.0 * s, sl.mn) * sl.ul) as i32).max(line_h);
                            let (am, aa, red) = win.map(|h| attention(h, now)).unwrap_or((0.0, 0.0, 0.0));
                            let col = mix_col(mix_col(white, c(105, 105, 105), sl.mn), ATTN_RED, red);
                            // under a flashing attention square the underline steps aside
                            cv.rrect(R { l: cx - wdt / 2, t: by, r: cx - wdt / 2 + wdt, b: by + line_h }, th / 2.0, col, sl.ul * (1.0 - aa * am));
                        }
                        // started from its pin and still loading: a dot runs left to right where the
                        // underline will be (once the window shows, the dot-to-underline sequence takes over)
                        let loading = match hit {
                            Hit::Pin(i) => sh.pins.get(*i).map(|p| launching(p)).unwrap_or(false),
                            Hit::Launch(_) => true,
                            _ => false,
                        };
                        {
                            if loading {
                                // back and forth, easing at both ends
                                let x = cx as f32 + launch_dot_x(now) * 18.0 * s;
                                let a = 1.0;
                                let l = (x - th / 2.0).round() as i32;
                                cv.rrect(R { l, t: by, r: l + line_h, b: by + line_h }, th / 2.0, white, a);
                            }
                        }
                    }
                }
            }
            Hit::Tray(idx) => {
                if let Some(t) = sh.tray.get(*idx) {
                    let sz = (16.0 * s).round() as i32;
                    if t.icon != 0 {
                        let _ = DrawIconEx(dc, cx - sz / 2, cy - sz / 2, HICON(t.icon as *mut c_void), sz, sz, 0, None, DI_NORMAL);
                    } else {
                        // placeholder: a rounded square with the app's first letter
                        let b = R { l: cx - sz / 2, t: cy - sz / 2, r: cx + sz / 2, b: cy + sz / 2 };
                        cv.rrect(b, 4.0 * s, c(84, 84, 84), 1.0);
                        let name = if t.tip.is_empty() { t.exe.as_str() } else { t.tip.as_str() };
                        let ch: String = name.chars().next().map(|c| c.to_uppercase().to_string()).unwrap_or_default();
                        text(dc, f_date, &ch, b, c(235, 235, 235), DT_CENTER | DT_VCENTER | DT_SINGLELINE);
                    }
                }
            }
            Hit::Chevron => {
                cv.chevron(cx as f32, cy as f32, 14.0 * s, DIM);
            }
            Hit::Usb => {
                cv.usb(cx as f32, cy as f32, 18.0 * s, TEXT);
            }
            Hit::Media => {
                // the cover (or a note when the player gives none); a small badge shows it is paused
                let small = is_small(Qs::Media);
                let side = (if small { 18.0 } else { 32.0 } * s).round() as i32;
                let rad = if small { 3.0 } else { 6.0 } * s;
                let (l, t) = (cx - side / 2, cy - side / 2);
                match crate::media::cover() {
                    Some(px) => crate::media::draw_cover(&cv, &px, sh.media.cover_ver, l, t, side, rad, 1.0),
                    None => {
                        cv.rrect(R { l, t, r: l + side, b: t + side }, rad, c(60, 60, 60), 1.0);
                        crate::media::glyph_note(&cv, cx as f32, cy as f32, side as f32 * 0.62, TEXT);
                    }
                }
                if !sh.media.playing {
                    let br = if small { 5.0 } else { 8.0 } * s;
                    let (bx, by) = ((l + side) as f32 - br * 0.55, (t + side) as f32 - br * 0.55);
                    cv.disc(bx, by, br + if small { 1.0 } else { 1.5 } * s, BG, 1.0);
                    cv.disc(bx, by, br, c(236, 236, 236), 1.0);
                    crate::media::glyph_pause(&cv, bx, by, br * 1.05, BG);
                }
            }
            Hit::MediaPlay => {
                let g = 22.0 * s;
                if sh.media.playing {
                    crate::media::glyph_pause(&cv, cx as f32, cy as f32, g, TEXT);
                } else {
                    crate::media::glyph_play(&cv, cx as f32 + 1.0 * s, cy as f32, g, TEXT);
                }
            }
            Hit::MediaNext => {
                let col = if sh.media.can_next { TEXT } else { DIM };
                crate::media::glyph_skip(&cv, cx as f32, cy as f32, 22.0 * s, 1.0, col);
            }
            Hit::Ez => {
                cv.scissors(cx as f32, cy as f32, if is_small(Qs::Ez) { 15.0 } else { 20.0 } * s, TEXT);
            }
            _ => {}
        }
    }

    // windows that just closed slide out into the edge
    for sl in bar.anim.values().filter(|sl| sl.dying) {
        let off = 1.0 - sl.appear;
        let cx = (sl.x + ox * off * sl.w + sl.w / 2.0).round() as i32;
        let cy = (sl.y + oy * off * sl.h + sl.h / 2.0).round() as i32;
        draw_app_icon(&cv, dc, icons, sl.icon, sl.letter, cx, cy, s);
    }

    // quick-settings icons
    let net = &sh.net;
    let au = &sh.audio;
    let (wx, wy) = (((lay.wifi.l + lay.wifi.r) / 2) as f32, ((lay.wifi.t + lay.wifi.b) / 2) as f32);
    let size = |q: Qs| if is_small(q) { 17.0 } else { 26.0 } * s;
    let gs = size(Qs::Net);
    // (a part hidden in "Customise taskbar" has an empty rect)
    if lay.wifi.w() > 0 {
    if net.wifi_up {
        let lvl = if net.signal > 75 { 3 } else if net.signal > 45 { 2 } else { 1 };
        cv.wifi(wx, wy - 1.0, gs, lvl, TEXT, c(88, 88, 88), false);
    } else if net.eth_up {
        cv.ethernet(wx, wy, gs, TEXT, BG);
    } else {
        cv.wifi(wx, wy - 1.0, gs, 0, DIM, c(70, 70, 70), true);
    }
    if let Some(v) = vpn_icon {
        // the Mullvad tray icon sits on the network icon as a badge: its lock shows the VPN state
        cv.disc(
            ((lay.badge.l + lay.badge.r) / 2) as f32,
            ((lay.badge.t + lay.badge.b) / 2) as f32,
            lay.badge.w() as f32 * 0.62,
            BG,
            1.0,
        );
        let _ = DrawIconEx(dc, lay.badge.l, lay.badge.t, HICON(v.icon as *mut c_void), lay.badge.w(), lay.badge.h(), 0, None, DI_NORMAL);
    }
    }
    if lay.vol.w() > 0 {
    cv.speaker(
        ((lay.vol.l + lay.vol.r) / 2) as f32,
        ((lay.vol.t + lay.vol.b) / 2) as f32,
        size(Qs::Vol),
        au.vol,
        au.muted || !au.has_out,
        TEXT,
    );
    }

    // clock
    let t = GetLocalTime();
    const DAYS: [&str; 7] = ["Sun", "Mon", "Tue", "Wed", "Thu", "Fri", "Sat"];
    const MONTHS: [&str; 12] = ["Jan", "Feb", "Mar", "Apr", "May", "Jun", "Jul", "Aug", "Sep", "Oct", "Nov", "Dec"];
    let time = format!("{}:{:02}", t.wHour, t.wMinute);
    // the longest date that really fits across the bar
    let (day, mon_name) = (DAYS[(t.wDayOfWeek as usize).min(6)], MONTHS[(t.wMonth as usize).clamp(1, 12) - 1]);
    let fits = |s: &str| {
        let old = SelectObject(dc, HGDIOBJ(f_date as *mut c_void));
        let wt: Vec<u16> = s.encode_utf16().collect();
        let mut sz = SIZE::default();
        let _ = GetTextExtentPoint32W(dc, &wt, &mut sz);
        SelectObject(dc, old);
        sz.cx as f32 <= avail
    };
    let options = [
        format!("{day} {:02}-{mon_name}-{:02}", t.wDay, t.wYear % 100),
        format!("{day} {:02}-{mon_name}", t.wDay),
        format!("{:02}-{mon_name}", t.wDay),
        format!("{}/{}", t.wDay, t.wMonth),
    ];
    let date = options.iter().find(|o| fits(o)).unwrap_or(&options[3]).clone();
    let ck = lay.clock;
    if ck.w() > 0 && ck.h() > 0 {
        {
            let vertical = bar.cfg.edge.vertical();
            // placed by the digits' own height (not the font's line box): even padding all round
            let metrics = |f: isize| {
                let old = SelectObject(dc, HGDIOBJ(f as *mut c_void));
                let mut tm = TEXTMETRICW::default();
                let _ = GetTextMetricsW(dc, &mut tm);
                SelectObject(dc, old);
                let em = (tm.tmHeight - tm.tmInternalLeading) as f32;
                (tm.tmAscent as f32, tm.tmHeight, CAP as f32 * em)
            };
            let (asc_t, h_t, cap_t) = metrics(f_time);
            let (asc_d, h_d, cap_d) = metrics(f_date);
            // vertical bars: from the top of the clock's cell; horizontal ones: centred in the bar
            let vis = if vertical { (ck.t + lay.clock_top) as f32 } else { ck.t as f32 + (ck.h() as f32 - (cap_t + lay.clock_gap + cap_d)) / 2.0 };
            let tt = (vis - asc_t + cap_t).round() as i32;
            text(dc, f_time, &time, R { l: ck.l, t: tt, r: ck.r, b: tt + h_t }, c(255, 255, 255), DT_CENTER | DT_TOP | DT_SINGLELINE);
            let dvis = vis + cap_t + lay.clock_gap;
            let dt = (dvis - asc_d + cap_d).round() as i32;
            text(dc, f_date, &date, R { l: ck.l, t: dt, r: ck.r, b: dt + h_d }, DIM, DT_CENTER | DT_TOP | DT_SINGLELINE);
            // remember the date's width: the spacing round it follows (one more frame when it changes)
            let wd: Vec<u16> = date.encode_utf16().collect();
            let old = SelectObject(dc, HGDIOBJ(f_date as *mut c_void));
            let mut sz = SIZE::default();
            let _ = GetTextExtentPoint32W(dc, &wd, &mut sz);
            SelectObject(dc, old);
            if vertical && sz.cx != bar.date_w {
                bar.date_w = sz.cx;
                let _ = InvalidateRect(Some(bar.hwnd), None, false);
            }
        }
    }

    let _ = BitBlt(hdc, 0, 0, cw, ch, Some(dc), 0, 0, SRCCOPY);
    let _ = EndPaint(bar.hwnd, &ps);
    busy
}

// ============================================================================
//  Window list, tray, system state (timer)
// ============================================================================
unsafe extern "system" fn enum_cb(hwnd: HWND, lp: LPARAM) -> BOOL {
    if is_task_window(hwnd) {
        (*(lp.0 as *mut Vec<isize>)).push(hwnd.0 as isize);
    }
    TRUE
}

pub(crate) unsafe fn is_task_window(hwnd: HWND) -> bool {
    if !IsWindowVisible(hwnd).as_bool() {
        return false;
    }
    let ex = GetWindowLongPtrW(hwnd, GWL_EXSTYLE) as u32;
    let app = ex & WS_EX_APPWINDOW.0 != 0;
    if ex & WS_EX_TOOLWINDOW.0 != 0 && !app {
        return false;
    }
    if let Ok(owner) = GetWindow(hwnd, GW_OWNER) {
        if !owner.0.is_null() && !app {
            return false;
        }
    }
    let mut cloaked = 0u32;
    if DwmGetWindowAttribute(hwnd, DWMWA_CLOAKED, &mut cloaked as *mut _ as *mut c_void, 4).is_ok() && cloaked != 0 {
        return false;
    }
    if GetWindowTextLengthW(hwnd) == 0 {
        return false;
    }
    !matches!(
        class_name(hwnd).as_str(),
        "Progman"
            | "WorkerW"
            | "Shell_TrayWnd"
            | "Shell_SecondaryTrayWnd"
            | "Windows.UI.Core.CoreWindow"
            | "FlickOverlay"
            | "AWMTaskbar"
            | "AWMCard"
            | "AWMSubmenu"
            | "AWMSnip"
            | "AWMGallery"
            | "AWMTray"
            | "AWMPopup"
    )
}

unsafe fn window_title(hwnd: HWND) -> String {
    let mut buf = [0u16; 256];
    let n = GetWindowTextW(hwnd, &mut buf);
    String::from_utf16_lossy(&buf[..n.max(0) as usize])
}

unsafe fn query_icon(hwnd: HWND) -> isize {
    for which in [1usize, 2usize, 0usize] {
        let mut res = 0usize;
        let ok = SendMessageTimeoutW(hwnd, WM_GETICON, WPARAM(which), LPARAM(0), SMTO_ABORTIFHUNG, 25, Some(&mut res));
        if ok.0 != 0 && res != 0 {
            return res as isize;
        }
    }
    for idx in [GCLP_HICON, GCLP_HICONSM] {
        let h = GetClassLongPtrW(hwnd, idx);
        if h != 0 {
            return h as isize;
        }
    }
    0
}

/// The app id Windows groups a window under (System.AppUserModel.ID), if it has one.
unsafe fn window_aumid(hwnd: HWND) -> Option<String> {
    use windows::Win32::System::Com::StructuredStorage::PropVariantToStringAlloc;
    use windows::Win32::UI::Shell::PropertiesSystem::{IPropertyStore, SHGetPropertyStoreForWindow};
    let store: IPropertyStore = SHGetPropertyStoreForWindow(hwnd).ok()?;
    let key = PROPERTYKEY { fmtid: windows::core::GUID::from_u128(0x9F4C2855_9F79_4B39_A8D0_E1D42DE1D5F3), pid: 5 };
    let v = store.GetValue(&key).ok()?;
    let p = PropVariantToStringAlloc(&v).ok()?;
    let s = p.to_string().ok();
    windows::Win32::System::Com::CoTaskMemFree(Some(p.0 as *const c_void));
    s.filter(|s| !s.is_empty())
}

/// The app id of a packaged app's process. Its windows don't always carry one of their own.
unsafe fn process_aumid(pid: u32) -> Option<String> {
    use windows::Win32::Storage::Packaging::Appx::GetApplicationUserModelId;
    let h = OpenProcess(PROCESS_QUERY_LIMITED_INFORMATION, false, pid).ok()?;
    let mut buf = [0u16; 256];
    let mut len = buf.len() as u32;
    let r = GetApplicationUserModelId(h, &mut len, Some(PWSTR(buf.as_mut_ptr())));
    let _ = CloseHandle(h);
    (r == ERROR_SUCCESS && len > 1).then(|| String::from_utf16_lossy(&buf[..len as usize - 1]))
}

pub(crate) unsafe fn exe_path(hwnd: HWND) -> String {
    let mut pid = 0u32;
    GetWindowThreadProcessId(hwnd, Some(&mut pid));
    process_image(pid).map(|p| p.0).unwrap_or_default()
}

pub(crate) unsafe fn process_image(pid: u32) -> Option<(String, Option<u64>)> {
    let h = OpenProcess(PROCESS_QUERY_LIMITED_INFORMATION, false, pid).ok()?;
    let mut buf = [0u16; 520];
    let mut len = buf.len() as u32;
    let ok = QueryFullProcessImageNameW(h, PROCESS_NAME_WIN32, PWSTR(buf.as_mut_ptr()), &mut len).is_ok();
    let (mut c, mut e, mut k, mut u) = (FILETIME::default(), FILETIME::default(), FILETIME::default(), FILETIME::default());
    let created = GetProcessTimes(h, &mut c, &mut e, &mut k, &mut u).ok()
        .map(|_| (c.dwHighDateTime as u64) << 32 | c.dwLowDateTime as u64);
    let _ = CloseHandle(h);
    ok.then(|| (String::from_utf16_lossy(&buf[..len as usize]), created))
}

unsafe extern "system" fn timer_cb(_h: HWND, _m: u32, _id: usize, _t: u32) {
    watch_monitors();
    refresh();
    keep_on_top();
}

/// The shell only tells us when a fullscreen app comes and goes, and it misses some (coming
/// back to a borderless game from the other screen, say). So every tick, both ways: a bar goes
/// behind a fullscreen window in front on its monitor, and back on top once there is none.
unsafe fn keep_on_top() {
    let mons = monitors();
    let fg = GetForegroundWindow();
    let mut fg_r = RECT::default();
    let fg_ok = !fg.0.is_null()
        && !matches!(
            class_name(fg).as_str(),
            "AWMPopup" | "AWMSubmenu" | "AWMSnip" | "AWMGallery" | "AWMTaskbar" | "AWMCard" | "FlickOverlay" | "Progman" | "WorkerW" | "Shell_TrayWnd" | "Shell_SecondaryTrayWnd"
        )
        && GetWindowRect(fg, &mut fg_r).is_ok();
    let hwnds: Vec<(HWND, usize)> = BARS.with(|b| match b.try_borrow() {
        Ok(b) => b.iter().map(|x| (x.hwnd, x.cfg.mon)).collect(),
        Err(_) => Vec::new(),
    });
    for (hw, mi) in hwnds {
        let topmost = GetWindowLongW(hw, GWL_EXSTYLE) as u32 & WS_EX_TOPMOST.0 != 0;
        let full = fg_ok
            && mons.get(mi).map_or(false, |m| {
                fg_r.left <= m.full.l && fg_r.top <= m.full.t && fg_r.right >= m.full.r && fg_r.bottom >= m.full.b
            });
        if full == topmost {
            let after = if full { HWND_BOTTOM } else { HWND_TOPMOST };
            let _ = SetWindowPos(hw, Some(after), 0, 0, 0, 0, SWP_NOMOVE | SWP_NOSIZE | SWP_NOACTIVATE);
        }
    }
}

/// The selected app's window, or -1 when the foreground is one of our own popups/bars
/// (clicking those shouldn't deselect anything).
unsafe fn current_fg() -> isize {
    let fg_win = GetForegroundWindow();
    if fg_win.0.is_null() {
        return 0;
    }
    if matches!(
        class_name(fg_win).as_str(),
        "AWMPopup" | "AWMSubmenu" | "AWMSnip" | "AWMGallery" | "AWMTaskbar" | "AWMCard" | "FlickOverlay" | "Shell_TrayWnd" | "Shell_SecondaryTrayWnd"
    ) {
        return -1;
    }
    GetAncestor(fg_win, GA_ROOTOWNER).0 as isize
}

/// Fast path: notice a change of the selected app within a few frames, so the selector
/// starts gliding immediately instead of waiting for the next full refresh.
unsafe extern "system" fn fg_cb(_h: HWND, _m: u32, _id: usize, _t: u32) {
    let fg = current_fg();
    let changed = SH.with(|s| match s.try_borrow_mut() {
        Ok(mut b) => match b.as_mut() {
            Some(sh) => {
                let mut ch = false;
                if fg != -1 && sh.active != fg {
                    sh.active = fg;
                    attention_off(fg);
                    ch = true;
                }
                // minimised / restored (e.g. by a flick) shows up immediately too
                for e in sh.entries.iter_mut() {
                    let m = IsIconic(HWND(e.hwnd as *mut c_void)).as_bool();
                    if m != e.minimized {
                        e.minimized = m;
                        ch = true;
                    }
                }
                ch
            }
            None => false,
        },
        Err(_) => false,
    });
    if changed {
        // a fullscreen app may have come to the front (or gone): the bars follow at once
        keep_on_top();
        redraw_all();
    }
}

/// Tells Start which app is used, once for every time it comes to the front. Only when it stays
/// there for a moment: not what Alt+Tab passes on its way.
fn note_use(fg: isize) {
    thread_local! {
        /// (the window in front, since when, Start knows)
        static FRONT: Cell<(isize, f64, bool)> = const { Cell::new((0, 0.0, true)) };
    }
    if fg == -1 {
        return; // one of our own popups: whatever is under it is still the one that is used
    }
    let (win, since, told) = FRONT.get();
    if win != fg {
        FRONT.set((fg, now_ms(), false));
    } else if !told && now_ms() - since > 3000.0 {
        FRONT.set((win, since, true));
        let target = SH.with(|s| {
            s.try_borrow().ok().and_then(|b| {
                let who = &b.as_ref()?.entries.iter().find(|e| e.hwnd == win)?.who;
                Some(who.ids.iter().find(|id| id.contains('!')).map_or_else(|| who.path.clone(), |id| format!("{APPS_FOLDER}{id}")))
            })
        });
        if let Some(t) = target.filter(|t| !t.is_empty()) {
            crate::start::in_front(&t);
        }
    }
}

unsafe fn refresh() {
    if BARS.with(|b| b.try_borrow().map(|b| b.is_empty()).unwrap_or(true)) {
        return;
    }
    let tick = SH.with(|s| {
        s.try_borrow_mut().ok().and_then(|mut b| {
            b.as_mut().map(|x| {
                x.tick = x.tick.wrapping_add(1);
                x.tick
            })
        })
    });
    let Some(tick) = tick else { return };
    // 1. what we already know about icons
    let known: HashMap<isize, (isize, f64, isize, Who)> = SH
        .with(|s| {
            s.try_borrow().ok().and_then(|b| {
                b.as_ref().map(|sh| sh.entries.iter().map(|e| (e.hwnd, (e.icon, e.icon_at, e.src, e.who.clone()))).collect())
            })
        })
        .unwrap_or_default();
    // 2. query other processes with no borrow held
    let mut wins: Vec<isize> = Vec::new();
    let _ = EnumWindows(Some(enum_cb), LPARAM(&mut wins as *mut _ as isize));
    let now = now_ms();
    let fg = current_fg();
    let mut infos = Vec::new();
    let mut resolved = Vec::new();
    for h in wins {
        let hw = HWND(h as *mut c_void);
        let (icon, mut at, mut src, mut who) = known.get(&h).cloned().unwrap_or((0, 0.0, 0, Who::default()));
        let mut new_copy = 0isize;
        if icon == 0 || now - at > 5000.0 {
            // Windows' own icon handles can be destroyed or swapped by the app at any time,
            // so keep a private copy instead of holding on to theirs.
            let q = query_icon(hw);
            if q != 0 && q != src {
                if let Ok(cp) = CopyIcon(HICON(q as *mut c_void)) {
                    new_copy = cp.0 as isize;
                    src = q;
                }
            }
            at = now;
        }
        if who.path.is_empty() {
            let image = exe_path(hw);
            let path = crate::launcher::resolve(image.clone(), Some(hw));
            if !path.eq_ignore_ascii_case(&image) {
                resolved.push((image, path.clone()));
            }
            who = Who::of(hw, path);
        } else if who.framed() && who.ids.is_empty() {
            who.ids.extend(window_aumid(hw)); // a Store app's frame gets its id a moment after it shows
        }
        infos.push(Info { hwnd: h, title: window_title(hw), icon_at: at, minimized: IsIconic(hw).as_bool(), who, new_copy, src });
    }
    let tray = if tick % 3 == 1 { Some(traymirror::scan()) } else { None };
    let audio = sysinfo::audio();
    let net = sysinfo::net();
    if st(|s| s.enabled && s.native_hidden) && !crate::crash::dying() {
        for h in native_windows() {
            if IsWindowVisible(h).as_bool() {
                let _ = ShowWindow(h, SW_HIDE);
            }
        }
    }
    // 3. apply
    let changed = SH.with(|s| match s.try_borrow_mut() {
        Ok(mut b) => b
            .as_mut()
            .map(|sh| {
                let mut repaired = false;
                for (helper, client) in &resolved {
                    repaired |= sh.repair_pin(helper, client);
                }
                if tick % 20 == 5 {
                    repaired |= sh.follow_updates();
                }
                if repaired && std::env::var_os("AWM_PINS").is_none() {
                    save_pins(&sh.pins);
                }
                let mut ch = sh.apply(infos, fg, tray, audio, net) || repaired;
                let m = crate::media::snap();
                if m != sh.media {
                    sh.media = m;
                    ch = true;
                }
                ch
            })
            .unwrap_or(false),
        Err(_) => false,
    });
    note_use(fg);
    // buttons handed from a closed window to its successor keep their place and animation
    let handovers = SH.with(|s| s.try_borrow_mut().ok().and_then(|mut b| b.as_mut().map(|sh| std::mem::take(&mut sh.handovers)))).unwrap_or_default();
    if !handovers.is_empty() {
        BARS.with(|b| {
            if let Ok(mut b) = b.try_borrow_mut() {
                for bar in b.iter_mut() {
                    for &(old, new) in &handovers {
                        if let Some(sl) = bar.anim.remove(&old) {
                            bar.anim.insert(new, sl);
                        }
                        if bar.sel.owner == old {
                            bar.sel.owner = new;
                        }
                    }
                }
            }
        });
    }
    if changed {
        BARS.with(|b| {
            if let Ok(b) = b.try_borrow() {
                for bar in b.iter() {
                    let _ = InvalidateRect(Some(bar.hwnd), None, false);
                }
            }
        });
    }
}

impl Shared {
    unsafe fn apply(&mut self, infos: Vec<Info>, fg: isize, tray: Option<Vec<TrayIcon>>, audio: Audio, net: Net) -> bool {
        self.flush_dead_icons();
        let mut changed = fg != -1 && self.active != fg;
        if fg != -1 {
            self.active = fg;
        }
        if let Some(mut t) = tray {
            // Explorer's icon handle can't always be used from here: fall back to the app's own exe icon
            for ic in t.iter_mut() {
                if ic.icon == 0 && !ic.path.is_empty() {
                    ic.icon = self.exe_icon_small(&ic.path);
                }
            }
            if t != self.tray {
                self.tray = t;
                changed = true;
            }
        }
        if audio != self.audio {
            self.audio = audio;
            changed = true;
        }
        if net != self.net {
            self.net = net;
            changed = true;
        }
        let old = std::mem::take(&mut self.entries);
        let mut entries: Vec<Entry> = Vec::new();
        let now = now_ms();
        for mut e in old {
            if infos.iter().any(|x| x.hwnd == e.hwnd) {
                e.gone = None;
                entries.push(e);
            } else if e.gone.map(|g| now - g < GONE_GRACE_MS).unwrap_or(true) {
                // just closed: kept for a moment (see `gone`)
                e.gone.get_or_insert(now);
                entries.push(e);
            } else {
                if e.own && e.icon != 0 {
                    self.retire_icon(e.icon);
                }
                changed = true;
            }
        }
        for inf in &infos {
            if !entries.iter().any(|e| e.hwnd == inf.hwnd) {
                // the same program's window that just closed: this one takes over its button
                let heir = entries.iter_mut().find(|e| e.gone.is_some() && e.who.same(&inf.who));
                if let Some(e) = heir {
                    let old = e.hwnd;
                    e.hwnd = inf.hwnd;
                    e.who = inf.who.clone();
                    e.gone = None;
                    for it in self.order.iter_mut() {
                        if *it == Item::W(old) {
                            *it = Item::W(inf.hwnd);
                        }
                    }
                    if self.active == old {
                        self.active = inf.hwnd;
                    }
                    self.handovers.push((old, inf.hwnd));
                    changed = true;
                    continue;
                }
                entries.push(Entry {
                    hwnd: inf.hwnd,
                    title: inf.title.clone(),
                    icon: 0,
                    icon_at: 0.0,
                    minimized: inf.minimized,
                    who: Who::default(),
                    src: 0,
                    own: false,
                    gone: None,
                });
                changed = true;
            }
        }
        for e in entries.iter_mut() {
            let Some(inf) = infos.iter().find(|x| x.hwnd == e.hwnd) else { continue }; // lingering
            if inf.new_copy != 0 {
                if e.own && e.icon != 0 {
                    self.retire_icon(e.icon);
                }
                e.icon = inf.new_copy;
                e.own = true;
                changed = true;
            }
            e.src = inf.src;
            if e.who.path != inf.who.path || e.who.ids != inf.who.ids {
                changed = true;
            }
            e.who = inf.who.clone();
            // a Store app (Windows Settings, Calculator, ...) lives in a frame window of
            // ApplicationFrameHost, which has no icon: the app's own logo, by its app id
            if e.icon == 0 && e.who.framed() {
                let ic = self.frame_icon(&e.who);
                if ic != 0 {
                    e.icon = ic;
                    e.own = false;
                    changed = true;
                }
            }
            // no icon of its own (yet): fall back to the program's icon
            if e.icon == 0 && !e.who.path.is_empty() && !e.who.framed() {
                let ic = self.exe_icon(&e.who.path);
                if ic != 0 {
                    e.icon = ic;
                    e.own = false;
                    changed = true;
                }
            }
            e.icon_at = inf.icon_at;
            if inf.minimized != e.minimized {
                e.minimized = inf.minimized;
                changed = true;
            }
            e.title = inf.title.clone();
        }
        if self.tick % 20 == 2 {
            self.iconless.retain(|h| entries.iter().any(|e| e.hwnd == *h));
            for e in entries.iter().filter(|e| e.icon == 0) {
                if !self.iconless.contains(&e.hwnd) {
                    self.iconless.push(e.hwnd);
                    log(&format!("window without icon: '{}' path='{}' src={:x}", e.title, e.who.path, e.src));
                }
            }
        }
        self.entries = entries;
        if self.sync_order() {
            changed = true;
        }
        let pins = self.pins.clone();
        let pin_icons: Vec<isize> = pins.iter().map(|p| self.exe_icon(p)).collect();
        if pin_icons != self.pin_icons {
            self.pin_icons = pin_icons;
            changed = true;
        }
        let t = GetLocalTime();
        if t.wMinute != self.last_minute {
            self.last_minute = t.wMinute;
            changed = true;
        }
        changed
    }

    /// An icon we no longer use is destroyed a bit later: a closing window's icon is still
    /// drawn while it slides out.
    fn retire_icon(&mut self, icon: isize) {
        self.dead_icons.push((icon, now_ms()));
    }

    unsafe fn flush_dead_icons(&mut self) {
        let now = now_ms();
        let mut keep = Vec::new();
        for (ic, t) in std::mem::take(&mut self.dead_icons) {
            if now - t > 1000.0 {
                self.app_icons.remove(&ic);
                let _ = DestroyIcon(HICON(ic as *mut c_void));
            } else {
                keep.push((ic, t));
            }
        }
        self.dead_icons = keep;
    }

    /// An icon looked up before. One that wasn't found is asked for again after a while: the app
    /// may have been in the middle of an update.
    fn cached_icon(&self, key: &str) -> Option<isize> {
        self.exe_icons.get(key).filter(|(i, t)| *i != 0 || now_ms() - t < ICON_RETRY_MS).map(|x| x.0)
    }

    unsafe fn exe_icon_small(&mut self, exe: &str) -> isize {
        let key = format!("small:{exe}");
        if let Some(i) = self.cached_icon(&key) {
            return i;
        }
        let p: Vec<u16> = exe.encode_utf16().chain(std::iter::once(0)).collect();
        let mut small = HICON::default();
        let n = ExtractIconExW(PCWSTR(p.as_ptr()), 0, None, Some(&mut small), 1);
        let h = if n > 0 { small.0 as isize } else { 0 };
        self.exe_icons.insert(key, (h, now_ms()));
        h
    }

    unsafe fn frame_icon(&mut self, who: &Who) -> isize {
        let Some(id) = who.ids.first() else { return 0 };
        let key = format!("aumid:{id}");
        if let Some(i) = self.cached_icon(&key) {
            return i;
        }
        let h = crate::start::appsfolder_icon(id);
        self.exe_icons.insert(key, (h, now_ms()));
        h
    }

    unsafe fn exe_icon(&mut self, exe: &str) -> isize {
        if let Some(i) = self.cached_icon(exe) {
            return i;
        }
        let mut large = HICON::default();
        if is_exe(exe) {
            let p = wz(exe);
            ExtractIconExW(PCWSTR(p.as_ptr()), 0, Some(&mut large), None, 1);
        }
        // not a program, or one without an icon of its own: what Explorer shows for it
        let h = if large.0.is_null() { crate::start::target_icon(exe) } else { large.0 as isize };
        self.exe_icons.insert(exe.to_string(), (h, now_ms()));
        h
    }
}

const ICON_RETRY_MS: f64 = 10_000.0;

/// A program's file, rather than a link (steam://...), a shortcut or an app in the Apps folder.
fn is_exe(target: &str) -> bool {
    target.to_ascii_lowercase().ends_with(".exe") && !target.contains("://") && !target.starts_with(APPS_FOLDER)
}

// ============================================================================
//  Actions
// ============================================================================
enum Act {
    None,
    Start(R, Edge, f64),
    Activate(isize),
    WinMenu(isize, Option<String>, String), // window, its pin, what starts it (see Who::target)
    PinMenu(String),
    LaunchMenu(usize),
    Launch(String),
    TrayClick(isize, u32, bool),
    TrayDouble(isize, u32),
    Popup(Kind, R, Edge, f64, Vec<TrayIcon>),
    BarMenu(usize, bool), // monitor, opened from the clock
    StartMenu(R, Edge, f64),
    VolMenu,
    NetMenu,
    MediaMenu(R, Edge, f64),
    MediaCmd(u8),
    Snip,
    Gallery(R, Edge, f64),
    Commit,
    SavePins,
    SaveQs,
}

fn screen_rect(bar: &Bar, r: R) -> R {
    R { l: r.l + bar.rect.l, t: r.t + bar.rect.t, r: r.r + bar.rect.l, b: r.b + bar.rect.t }
}

fn action_for(bar: &Bar, sh: &Shared, lay: &Layout, h: Hit, right: bool) -> Act {
    let sr = |r: R| screen_rect(bar, r);
    match (h, right) {
        (Hit::Start, false) => Act::Start(sr(item_rect(lay, Hit::Start).unwrap_or_default()), bar.cfg.edge, bar.scale),
        (Hit::Win(w), false) => Act::Activate(w),
        (Hit::Win(w), true) => {
            let e = sh.entries.iter().find(|e| e.hwnd == w);
            let pin = e.and_then(|e| sh.pins.iter().find(|p| e.who.is(p))).cloned();
            Act::WinMenu(w, pin, e.map(|e| e.who.target()).unwrap_or_default())
        }
        (Hit::Pin(i), false) => sh.pins.get(i).map(|p| Act::Launch(p.clone())).unwrap_or(Act::None),
        (Hit::Pin(i), true) => {
            let Some(p) = sh.pins.get(i) else { return Act::None };
            let id = LAUNCHING.with(|l| l.borrow().iter().find(|x| x.pinned && same_app_path(&x.exe, p)).map(|x| x.id));
            id.map(Act::LaunchMenu).unwrap_or_else(|| Act::PinMenu(p.clone()))
        }
        (Hit::Launch(id), true) => Act::LaunchMenu(id),
        (Hit::Tray(i), r) => sh.tray.get(i).map(|t| Act::TrayClick(t.owner, t.uid, r)).unwrap_or(Act::None),
        (Hit::Vpn, r) => sh.tray.iter().find(|t| is_vpn(t)).map(|t| Act::TrayClick(t.owner, t.uid, r)).unwrap_or(Act::None),
        (Hit::Chevron, false) => {
            let icons: Vec<TrayIcon> = sh.tray.iter().filter(|t| t.overflow && !t.system && !is_vpn(t)).cloned().collect();
            let a = item_rect(lay, Hit::Chevron).unwrap_or_default();
            Act::Popup(Kind::Overflow, sr(a), bar.cfg.edge, bar.scale, icons)
        }
        (Hit::Usb, _) => {
            let a = item_rect(lay, Hit::Usb).unwrap_or_default();
            Act::Popup(Kind::Usb, sr(a), bar.cfg.edge, bar.scale, Vec::new())
        }
        (Hit::Wifi, false) => Act::Popup(Kind::Network, sr(lay.wifi), bar.cfg.edge, bar.scale, Vec::new()),
        (Hit::Volume, false) => Act::Popup(Kind::Volume, sr(lay.vol), bar.cfg.edge, bar.scale, Vec::new()),
        (Hit::Start, true) => Act::StartMenu(sr(item_rect(lay, Hit::Start).unwrap_or_default()), bar.cfg.edge, bar.scale),
        (Hit::Volume, true) => Act::VolMenu,
        (Hit::Wifi, true) => Act::NetMenu,
        (Hit::None, true) | (Hit::Chevron, true) => Act::BarMenu(bar.cfg.mon, false),
        (Hit::Clock, true) => Act::BarMenu(bar.cfg.mon, true),
        (Hit::Ez, false) => Act::Snip,
        (Hit::Ez, true) => Act::Gallery(sr(item_rect(lay, Hit::Ez).unwrap_or_default()), bar.cfg.edge, bar.scale),
        (Hit::MediaPlay, false) => Act::MediaCmd(0),
        (Hit::MediaNext, false) => Act::MediaCmd(1),
        (Hit::Media | Hit::MediaPlay | Hit::MediaNext, true) => Act::MediaMenu(sr(item_rect(lay, h).unwrap_or_default()), bar.cfg.edge, bar.scale),
        (Hit::Media, false) => Act::Popup(Kind::Media, sr(item_rect(lay, h).unwrap_or_default()), bar.cfg.edge, bar.scale, Vec::new()),
        _ => Act::None,
    }
}

unsafe fn perform(act: Act, hwnd: HWND) {
    match act {
        Act::None => {}
        Act::Gallery(anchor, edge, scale) => {
            hide_tip();
            if !crate::ezgallery::just_closed() {
                crate::ezgallery::open(anchor, edge, scale);
            }
        }
        Act::Snip => {
            hide_tip();
            crate::ezimage::snip();
        }
        Act::MediaCmd(c) => crate::media::send(if c == 0 { crate::media::Cmd::Toggle } else { crate::media::Cmd::Next }),
        Act::Commit => {
            let before = with_bar_only(hwnd, |b| b.rect);
            dock(hwnd, true);
            persist();
            if let Some(before) = before {
                follow_edge(hwnd, before);
            }
        }
        Act::Start(anchor, edge, scale) => {
            if !crate::start::ENABLED.load(std::sync::atomic::Ordering::Relaxed) {
                crate::start::open_native();
            } else if !crate::start::just_closed() {
                crate::start::open(anchor, edge, scale);
            }
        }
        Act::Activate(h) => {
            let w = HWND(h as *mut c_void);
            let fg_win = GetForegroundWindow();
            let fg = if fg_win.0.is_null() {
                0
            } else if matches!(class_name(fg_win).as_str(), "AWMTaskbar" | "AWMCard") {
                // a click on the bar can take the focus from AWM's own windows (never from another
                // program's): the one that had it is still the one in front
                SH.with(|s| s.try_borrow().ok().and_then(|b| b.as_ref().map(|sh| sh.active))).unwrap_or(0)
            } else {
                GetAncestor(fg_win, GA_ROOTOWNER).0 as isize
            };
            if IsIconic(w).as_bool() {
                let _ = ShowWindow(w, SW_RESTORE);
                let _ = SetForegroundWindow(w);
            } else if fg == h {
                minimize(w);
            } else {
                let _ = SetForegroundWindow(w);
            }
        }
        Act::TrayClick(o, u, right) => {
            traymirror::click(o, u, right);
        }
        Act::TrayDouble(o, u) => {
            traymirror::double_click(o, u);
        }
        Act::Popup(kind, anchor, edge, scale, icons) => {
            if kind == Kind::Media {
                crate::hovercard::hide_now(); // the full card replaces the hover one
            }
            if quick::just_closed(kind) {
                return;
            }
            quick::open(kind, anchor, edge, scale, icons);
        }
        Act::SaveQs => {
            let s: Vec<&str> = qs_order().iter().map(|q| q.name()).collect();
            config::ini_set("qs_order", &s.join(","));
        }
        Act::SavePins => {
            if let Some(l) = SH.with(|s| s.try_borrow().ok().and_then(|b| b.as_ref().map(|sh| sh.pins.clone()))) {
                save_pins(&l);
            }
        }
        Act::Launch(path) => {
            if let Some(target) = path.starts_with(APPS_FOLDER).then(|| path.clone()).or_else(|| crate::launcher::package_target(&path)) {
                launch_store(&target, 0);
            } else {
                let path = crate::launcher::moved_to(&path).unwrap_or(path);
                launch_process(&path, Some(&path), 0);
            }
        }
        Act::LaunchMenu(id) => {
            let info = LAUNCHING.with(|l| l.borrow().iter().find(|x| x.id == id).map(|x| (x.exe.clone(), x.pinned, x.process != 0)));
            if let Some((path, pinned, can_cancel)) = info {
                let mut items = Vec::new();
                if !path.is_empty() {
                    items.push(MenuItem::new(1, if pinned { "Unpin from taskbar" } else { "Pin to taskbar" }));
                }
                if can_cancel {
                    items.push(MenuItem::new(2, "Cancel startup").danger());
                }
                if !items.is_empty() {
                    show_menu(hwnd, items, Box::new(move |cmd| unsafe {
                        match cmd {
                            1 => {
                                toggle_pin(&path);
                                let is_pinned = is_pinned(&path);
                                LAUNCHING.with(|l| {
                                    if let Some(x) = l.borrow_mut().iter_mut().find(|x| x.id == id) { x.pinned = is_pinned; }
                                });
                                redraw_all();
                            }
                            2 => cancel_launch(id),
                            _ => {}
                        }
                    }));
                }
            }
        }
        Act::PinMenu(path) => {
            let mut items = vec![MenuItem::new(1, &app_name(&path))];
            if is_exe(&path) {
                items.push(MenuItem::new(3, "Run as administrator"));
                items.push(MenuItem::new(4, "Open file location"));
            }
            items.push(MenuItem::sep());
            items.push(MenuItem::new(2, "Unpin from taskbar"));
            show_menu(
                hwnd,
                items,
                Box::new(move |cmd| unsafe {
                    match cmd {
                        1 => perform(Act::Launch(path.clone()), hwnd),
                        2 => unpin(&path),
                        3 => crate::open::as_admin(&path, ""),
                        4 => crate::open::explorer(&format!("/select,\"{path}\"")),
                        _ => {}
                    }
                }),
            );
        }
        Act::WinMenu(h, pin, path) => {
            let w = HWND(h as *mut c_void);
            let can_pin = !path.is_empty();
            let same: Vec<isize> = SH
                .with(|s| {
                    let b = s.try_borrow().ok()?;
                    let sh = b.as_ref()?;
                    let me = &sh.entries.iter().find(|e| e.hwnd == h)?.who;
                    Some(sh.entries.iter().filter(|e| e.hwnd == h || e.who.same(me)).map(|e| e.hwnd).collect())
                })
                .unwrap_or_else(|| vec![h]);
            let mons = monitors();
            let here = get_rects(w).map(|(r, _)| best_monitor(&mons, r)).unwrap_or(0);
            let mut items = Vec::new();
            if can_pin {
                items.push(MenuItem::new(107, &app_name(&path))); // starts another one, like the Windows taskbar
                if is_exe(&path) {
                    items.push(MenuItem::new(108, "Open file location"));
                }
                items.push(match &pin {
                    Some(_) => MenuItem::new(104, "Unpin from taskbar"),
                    None => MenuItem::new(105, "Pin to taskbar"),
                });
                items.push(MenuItem::sep());
            }
            items.push(MenuItem::new(100, "Restore"));
            items.push(MenuItem::new(101, "Minimize"));
            items.push(MenuItem::new(102, "Maximize"));
            for (mi, _) in mons.iter().enumerate().filter(|(mi, _)| *mi != here) {
                items.push(MenuItem::new(120 + mi, &format!("Move to monitor {}", mi + 1)));
            }
            items.push(MenuItem::sep());
            items.push(MenuItem::new(103, if same.len() > 1 { "Close this window" } else { "Close window" }).danger());
            if same.len() > 1 {
                items.push(MenuItem::new(109, &format!("Close all {} windows", same.len())).danger());
            }
            items.push(MenuItem::new(106, "Kill").danger());
            show_menu(
                hwnd,
                items,
                Box::new(move |cmd| unsafe {
                    match cmd {
                        100 => {
                            let _ = ShowWindow(w, SW_RESTORE);
                            let _ = SetForegroundWindow(w);
                        }
                        101 => {
                            minimize(w);
                        }
                        102 => {
                            let _ = ShowWindow(w, SW_MAXIMIZE);
                            let _ = SetForegroundWindow(w);
                        }
                        103 => {
                            let _ = PostMessageW(Some(w), WM_CLOSE, WPARAM(0), LPARAM(0));
                        }
                        104 => {
                            if let Some(p) = &pin {
                                unpin(p);
                            }
                        }
                        105 => pin_add(&path),
                        106 => {
                            // hard-kill the window's whole process (never AWM itself)
                            let pid = app_pid(w);
                            if pid != 0 && pid != std::process::id() {
                                if let Ok(hp) = OpenProcess(PROCESS_TERMINATE, false, pid) {
                                    let _ = TerminateProcess(hp, 1);
                                    let _ = CloseHandle(hp);
                                }
                            } else if pid == 0 {
                                // a suspended Store app: its window can still be told to close
                                let _ = PostMessageW(Some(w), WM_CLOSE, WPARAM(0), LPARAM(0));
                            }
                        }
                        107 => perform(Act::Launch(path.clone()), hwnd),
                        108 => crate::open::explorer(&format!("/select,\"{path}\"")),
                        109 => {
                            for x in &same {
                                let _ = PostMessageW(Some(HWND(*x as *mut c_void)), WM_CLOSE, WPARAM(0), LPARAM(0));
                            }
                        }
                        120..=135 => move_to_monitor(w, cmd - 120),
                        _ => {}
                    }
                }),
            );
        }
        Act::BarMenu(mon, from_clock) => {
            // (width is set by dragging the bar's inner edge, the position by dragging the bar)
            let show = with_bar_only(hwnd, |b| b.cfg.show).unwrap_or(SHOW_DEFAULT);
            let is_locked = locked();
            let mut items = Vec::new();
            if from_clock {
                items.push(MenuItem::new(50, "Adjust date/time"));
                items.push(MenuItem::sep());
            }
            // what this bar shows: toggled right in the submenu, which stays open
            let parts = SHOW_PARTS.iter().map(|(bit, name)| MenuItem::new(CUSTOM_BASE + *bit as usize, name).checked(show & bit != 0)).collect();
            items.push(MenuItem::new(10, "Customise taskbar").with_sub(parts));
            items.push(MenuItem::new(19, "Lock the taskbar").checked(is_locked));
            items.push(MenuItem::sep());
            items.push(MenuItem::new(60, "Cascade windows"));
            items.push(MenuItem::new(61, "Show windows stacked"));
            items.push(MenuItem::new(62, "Show windows side by side"));
            items.push(MenuItem::new(63, "Show the desktop"));
            items.push(MenuItem::sep());
            items.push(MenuItem::new(64, "Task Manager"));
            items.push(MenuItem::sep());
            items.push(MenuItem::new(9, "Hide this taskbar").danger());
            // monitors that have no taskbar can get one back from here
            let n = monitors().len();
            let missing: Vec<usize> = (0..n)
                .filter(|m| !BARS.with(|b| b.try_borrow().map(|b| b.iter().any(|x| x.cfg.mon == *m)).unwrap_or(true)))
                .collect();
            for m in missing {
                items.push(MenuItem::new(20 + m, &format!("Show a taskbar on monitor {}", m + 1)));
            }
            show_menu_sub(
                hwnd,
                items,
                Box::new(move |cmd| unsafe {
                    match cmd {
                        9 => set_bar(mon, 0),
                        20..=39 => set_bar(cmd - 20, 1),
                        19 => {
                            let v = !locked();
                            st(|s| s.locked = v);
                            config::ini_set("tb_locked", if v { "true" } else { "false" });
                        }
                        50 => sysinfo::open_uri("ms-settings:dateandtime"),
                        60..=62 => arrange(mon, (cmd - 60) as u8),
                        63 => win_combo(b'D'),
                        64 => crate::open::tool("taskmgr.exe", ""),
                        _ => {}
                    }
                }),
                // a part ticked on or off in "Customise taskbar": the bar re-lays itself out at once
                Box::new(move |id| unsafe {
                    if id >= CUSTOM_BASE {
                        let bit = (id - CUSTOM_BASE) as u32;
                        with_bar_only(hwnd, |b| b.cfg.show ^= bit);
                        persist();
                        let _ = InvalidateRect(Some(hwnd), None, false);
                    }
                }),
            );
        }
        Act::StartMenu(anchor, edge, scale) => {
            // the Win+X menu
            let items = vec![
                MenuItem::new(1, "Apps and Features"),
                MenuItem::new(2, "Power Options"),
                MenuItem::new(3, "Event Viewer"),
                MenuItem::new(4, "System"),
                MenuItem::new(5, "Device Manager"),
                MenuItem::new(6, "Network Connections"),
                MenuItem::new(7, "Disk Management"),
                MenuItem::new(8, "Computer Management"),
                MenuItem::new(9, "Windows PowerShell"),
                MenuItem::new(10, "Windows PowerShell (Admin)"),
                MenuItem::sep(),
                MenuItem::new(11, "Task Manager"),
                MenuItem::new(12, "Settings"),
                MenuItem::new(13, "File Explorer"),
                MenuItem::new(14, "Search"),
                MenuItem::new(15, "Run"),
                MenuItem::sep(),
                MenuItem::new(16, "Desktop"),
            ];
            show_menu(
                hwnd,
                items,
                Box::new(move |cmd| unsafe {
                    match cmd {
                        1 => sysinfo::open_uri("ms-settings:appsfeatures"),
                        2 => sysinfo::open_uri("ms-settings:powersleep"),
                        3 => crate::open::tool("eventvwr.msc", ""),
                        4 => sysinfo::open_uri("ms-settings:about"),
                        5 => crate::open::tool("devmgmt.msc", ""),
                        6 => crate::open::tool("control.exe", "ncpa.cpl"),
                        7 => crate::open::tool("diskmgmt.msc", ""),
                        8 => crate::open::tool("compmgmt.msc", ""),
                        9 => crate::open::tool(POWERSHELL, ""),
                        10 => crate::open::as_admin(&crate::open::system(POWERSHELL), ""),
                        11 => crate::open::tool("taskmgr.exe", ""),
                        12 => sysinfo::open_uri("ms-settings:"),
                        13 => crate::open::explorer(""),
                        14 => crate::start::open(anchor, edge, scale),
                        15 => win_combo(b'R'),
                        16 => win_combo(b'D'),
                        _ => {}
                    }
                }),
            );
        }
        Act::VolMenu => {
            let muted = SH.with(|s| s.try_borrow().ok().and_then(|b| b.as_ref().map(|sh| sh.audio.muted))).unwrap_or(false);
            let items = vec![
                MenuItem::new(1, "Open Volume mixer"),
                MenuItem::new(2, "Sound settings"),
                MenuItem::new(3, "Sounds"),
                MenuItem::sep(),
                MenuItem::new(4, if muted { "Unmute" } else { "Mute" }),
                MenuItem::sep(),
                small_item(Qs::Vol),
            ];
            show_menu(
                hwnd,
                items,
                Box::new(move |cmd| unsafe {
                    match cmd {
                        1 => crate::open::tool("sndvol.exe", ""),
                        2 => sysinfo::open_uri("ms-settings:sound"),
                        3 => crate::open::tool("control.exe", "mmsys.cpl,,2"),
                        SMALL_ID => set_small(&[Qs::Vol], !is_small(Qs::Vol)),
                        4 => {
                            sysinfo::toggle_mute();
                            refresh();
                            redraw_all();
                        }
                        _ => {}
                    }
                }),
            );
        }
        Act::NetMenu => {
            let items = vec![
                MenuItem::new(1, "Network & Internet settings"),
                MenuItem::new(2, "Open Network Connections"),
                MenuItem::new(3, "Wi-Fi settings"),
                MenuItem::sep(),
                small_item(Qs::Net),
            ];
            show_menu(
                hwnd,
                items,
                Box::new(move |cmd| {
                    match cmd {
                        1 => sysinfo::open_uri("ms-settings:network"),
                        2 => crate::open::tool("control.exe", "ncpa.cpl"),
                        3 => sysinfo::open_uri("ms-settings:network-wifi"),
                        SMALL_ID => set_small(&[Qs::Net], !is_small(Qs::Net)),
                        _ => {}
                    }
                }),
            );
        }
        Act::MediaMenu(anchor, edge, scale) => {
            crate::hovercard::hide_now();
            show_menu(
                hwnd,
                vec![MenuItem::new(1, "Show the player"), MenuItem::sep(), small_item(Qs::Media)],
                Box::new(move |cmd| match cmd {
                    1 => quick::open(Kind::Media, anchor, edge, scale, Vec::new()),
                    SMALL_ID => set_small(&[Qs::Media], !is_small(Qs::Media)),
                    _ => {}
                }),
            );
        }
    }
}

/// Minimise a window, also one that has no button for it or doesn't want to.
unsafe fn minimize(w: HWND) {
    let _ = ShowWindow(w, SW_MINIMIZE);
    if !IsIconic(w).as_bool() && IsWindowVisible(w).as_bool() {
        let _ = ShowWindow(w, SW_FORCEMINIMIZE);
    }
}

/// "Small icon" in the menu of a quick setting.
const SMALL_ID: usize = 90;

fn small_item(q: Qs) -> MenuItem {
    MenuItem::new(SMALL_ID, "Small icon").checked(is_small(q))
}

/// Opens the taskbar-styled context menu at the pointer; `cb` gets the chosen item's id.
unsafe fn show_menu(hwnd: HWND, items: Vec<MenuItem>, cb: Box<dyn FnOnce(usize)>) {
    let mut pt = POINT::default();
    let _ = GetCursorPos(&mut pt);
    let scale = with_bar_only(hwnd, |b| b.scale).unwrap_or(1.0);
    quick::open_menu(items, (pt.x, pt.y), scale, cb);
}

unsafe fn show_menu_sub(hwnd: HWND, items: Vec<MenuItem>, cb: Box<dyn FnOnce(usize)>, sub_cb: Box<dyn Fn(usize)>) {
    let mut pt = POINT::default();
    let _ = GetCursorPos(&mut pt);
    let scale = with_bar_only(hwnd, |b| b.scale).unwrap_or(1.0);
    quick::open_menu_sub(items, (pt.x, pt.y), scale, cb, sub_cb);
}

fn save_pins(pins: &[String]) {
    config::ini_set("pins", &pins.join("|"));
}

unsafe fn redraw_all() {
    BARS.with(|b| {
        if let Ok(b) = b.try_borrow() {
            for bar in b.iter() {
                let _ = InvalidateRect(Some(bar.hwnd), None, false);
            }
        }
    });
}

/// Moves the dragged app icon to where `to` is. Pinned apps reorder the pin list, the other open
/// windows reorder among themselves. Returns the dragged icon's (possibly new) identity.
fn reorder(from: Hit, to: Hit) -> Hit {
    SH.with(|s| {
        let Ok(mut b) = s.try_borrow_mut() else { return from };
        let Some(sh) = b.as_mut() else { return from };
        let (Some(a), Some(t)) = (item_of(sh, from), item_of(sh, to)) else { return from };
        let (Some(ia), Some(it)) = (sh.order.iter().position(|x| *x == a), sh.order.iter().position(|x| *x == t)) else {
            return from;
        };
        if ia == it {
            return from;
        }
        let moved = sh.order.remove(ia);
        sh.order.insert(it, moved);
        sh.rebuild_pins();
        match (from, &a) {
            (Hit::Pin(_), Item::P(p)) => sh.pins.iter().position(|q| q.eq_ignore_ascii_case(p)).map(Hit::Pin).unwrap_or(from),
            _ => from,
        }
    })
}

unsafe fn pin_add(path: &str) {
    let list = SH.with(|s| {
        s.try_borrow_mut().ok().and_then(|mut b| {
            b.as_mut().map(|sh| {
                if !sh.pins.iter().any(|p| p.eq_ignore_ascii_case(path)) {
                    // the window that was right-clicked keeps its place and becomes the pinned slot
                    let spot = sh.order.iter().position(|it| match it {
                        Item::W(h) => sh.entries.iter().any(|e| e.hwnd == *h && e.who.is(path)),
                        _ => false,
                    });
                    sh.pins.push(path.to_string());
                    match spot {
                        Some(i) => sh.order[i] = Item::P(path.to_string()),
                        None => sh.order.push(Item::P(path.to_string())),
                    }
                    sh.sync_order();
                    sh.rebuild_pins();
                }
                sh.pins.clone()
            })
        })
    });
    if let Some(l) = list {
        save_pins(&l);
        refresh();
        redraw_all();
    }
}

/// Unpin the pin that holds `pin`. By what it holds, not its place: a menu can stay open while
/// the pins move.
unsafe fn unpin(pin: &str) {
    let list = SH.with(|s| {
        s.try_borrow_mut().ok().and_then(|mut b| {
            b.as_mut().map(|sh| {
                if let Some(i) = pin_of(sh, pin) {
                    let path = sh.pins[i].clone();
                    // a running window stays where it is, just unpinned
                    let win = pin_assign(sh)[i];
                    if let Some(pos) = sh.order.iter().position(|it| matches!(it, Item::P(p) if p.eq_ignore_ascii_case(&path))) {
                        match win {
                            Some(h) => sh.order[pos] = Item::W(h),
                            None => {
                                sh.order.remove(pos);
                            }
                        }
                    }
                    sh.pins.remove(i);
                    sh.sync_order();
                    sh.rebuild_pins();
                }
                sh.pins.clone()
            })
        })
    });
    if let Some(l) = list {
        save_pins(&l);
        refresh();
        redraw_all();
    }
}


// ============================================================================
//  Helpers for the right-click menus
// ============================================================================
fn wz(s: &str) -> Vec<u16> {
    s.encode_utf16().chain(std::iter::once(0)).collect()
}

/// The process to end for a window. A Store app's frame belongs to the process that hosts every
/// Store app's: the app's own is the one behind the window inside it (0 when there is none, so
/// the others are never taken down with it).
unsafe fn app_pid(w: HWND) -> u32 {
    let mut host = 0u32;
    GetWindowThreadProcessId(w, Some(&mut host));
    if class_name(w) != "ApplicationFrameWindow" {
        return host;
    }
    let mut inner: Option<HWND> = None;
    while let Ok(c) = FindWindowExW(Some(w), inner, PCWSTR::null(), PCWSTR::null()) {
        if c.0.is_null() {
            break;
        }
        let mut pid = 0u32;
        GetWindowThreadProcessId(c, Some(&mut pid));
        if pid != 0 && pid != host {
            return pid;
        }
        inner = Some(c);
    }
    0
}

const POWERSHELL: &str = "WindowsPowerShell\\v1.0\\powershell.exe";

/// Presses Win+<key> (marked so our own Windows-key hook lets it through untouched).
unsafe fn win_combo(vk: u8) {
    let m = crate::start::MAGIC;
    keybd_event(VK_LWIN.0 as u8, 0, KEYBD_EVENT_FLAGS(0), m);
    keybd_event(vk, 0, KEYBD_EVENT_FLAGS(0), m);
    keybd_event(vk, 0, KEYEVENTF_KEYUP, m);
    keybd_event(VK_LWIN.0 as u8, 0, KEYEVENTF_KEYUP, m);
}

/// An exe's display name ("Brave Browser" for brave.exe), from its version info.
fn app_name(path: &str) -> String {
    thread_local! { static NAMES: RefCell<HashMap<String, String>> = RefCell::new(HashMap::new()); }
    if let Some(n) = NAMES.with(|m| m.borrow().get(path).cloned()) {
        return n;
    }
    if !is_exe(path) {
        // Start knows it by name (once it has read its list: ask again until then)
        if let Some(n) = crate::start::name_of(path) {
            NAMES.with(|m| m.borrow_mut().insert(path.to_string(), n.clone()));
            return n;
        }
        if let Some(id) = path.strip_prefix(APPS_FOLDER) {
            // "Microsoft.WindowsCalculator_8wekyb3d8bbwe!App"
            return id.split('_').next().and_then(|n| n.rsplit('.').next()).unwrap_or(id).to_string();
        }
    }
    let stem = path.rsplit(['\\', '/']).next().unwrap_or(path);
    let stem = stem.strip_suffix(".exe").or_else(|| stem.strip_suffix(".EXE")).unwrap_or(stem);
    let mut name = {
        let mut c = stem.chars();
        c.next().map(|f| f.to_uppercase().collect::<String>() + c.as_str()).unwrap_or_default()
    };
    unsafe {
        use windows::Win32::Storage::FileSystem::{GetFileVersionInfoSizeW, GetFileVersionInfoW, VerQueryValueW};
        let wp = wz(path);
        let size = GetFileVersionInfoSizeW(PCWSTR(wp.as_ptr()), None);
        if size > 0 {
            let mut buf = vec![0u8; size as usize];
            if GetFileVersionInfoW(PCWSTR(wp.as_ptr()), None, size, buf.as_mut_ptr() as *mut c_void).is_ok() {
                let mut langs: Vec<String> = Vec::new();
                let mut p: *mut c_void = std::ptr::null_mut();
                let mut n = 0u32;
                let q = wz("\\VarFileInfo\\Translation");
                if VerQueryValueW(buf.as_ptr() as *const c_void, PCWSTR(q.as_ptr()), &mut p, &mut n).as_bool() && n >= 4 {
                    let t = std::slice::from_raw_parts(p as *const u16, (n / 2) as usize);
                    for pair in t.chunks(2) {
                        if pair.len() == 2 {
                            langs.push(format!("{:04x}{:04x}", pair[0], pair[1]));
                        }
                    }
                }
                langs.extend(["040904b0".to_string(), "040904e4".to_string(), "000004b0".to_string()]);
                for l in langs {
                    let q = wz(&format!("\\StringFileInfo\\{l}\\FileDescription"));
                    if VerQueryValueW(buf.as_ptr() as *const c_void, PCWSTR(q.as_ptr()), &mut p, &mut n).as_bool() && n > 1 {
                        let s = String::from_utf16_lossy(std::slice::from_raw_parts(p as *const u16, n as usize));
                        let s = s.trim_end_matches('\0').trim().to_string();
                        if !s.is_empty() {
                            name = s;
                            break;
                        }
                    }
                }
            }
        }
    }
    NAMES.with(|m| m.borrow_mut().insert(path.to_string(), name.clone()));
    name
}

/// The open (not minimised) task windows that are mostly on monitor `mon`.
unsafe fn windows_on(mon: usize) -> Vec<HWND> {
    let hs: Vec<isize> = SH.with(|s| s.try_borrow().ok().and_then(|b| b.as_ref().map(|sh| sh.entries.iter().map(|e| e.hwnd).collect())).unwrap_or_default());
    let mons = monitors();
    hs.into_iter()
        .map(|h| HWND(h as *mut c_void))
        .filter(|w| IsWindowVisible(*w).as_bool() && !IsIconic(*w).as_bool())
        .filter(|w| get_rects(*w).map(|(r, _)| best_monitor(&mons, r) == mon).unwrap_or(false))
        .collect()
}

/// Cascade (0), stack (1) or put side by side (2) the windows on one monitor, like the Windows
/// taskbar's menu does.
unsafe fn arrange(mon: usize, how: u8) {
    let Some(m) = monitors().get(mon).copied() else { return };
    let kids = windows_on(mon);
    if kids.is_empty() {
        return;
    }
    for w in &kids {
        if IsZoomed(*w).as_bool() {
            let _ = ShowWindow(*w, SW_RESTORE);
        }
    }
    let rc = m.work.rect();
    match how {
        0 => {
            CascadeWindows(None, MDITILE_SKIPDISABLED, Some(&rc), Some(&kids));
        }
        1 => {
            TileWindows(None, MDITILE_HORIZONTAL, Some(&rc), Some(&kids));
        }
        _ => {
            TileWindows(None, MDITILE_VERTICAL, Some(&rc), Some(&kids));
        }
    }
}

/// Moves a window to another monitor, keeping its relative place and size (and maximised state).
unsafe fn move_to_monitor(w: HWND, target: usize) {
    let mons = monitors();
    let Some(t) = mons.get(target).map(|m| m.work) else { return };
    if IsIconic(w).as_bool() {
        let _ = ShowWindow(w, SW_RESTORE);
    }
    let was_max = IsZoomed(w).as_bool();
    if was_max {
        let _ = ShowWindow(w, SW_RESTORE);
    }
    let Some((wr, _)) = get_rects(w) else { return };
    let s = mons[best_monitor(&mons, wr)].work;
    let fx = (wr.l - s.l) as f64 / s.w().max(1) as f64;
    let fy = (wr.t - s.t) as f64 / s.h().max(1) as f64;
    let (ww, wh) = (wr.w().min(t.w()), wr.h().min(t.h()));
    let x = (t.l + (fx * t.w() as f64) as i32).clamp(t.l, t.r - ww);
    let y = (t.t + (fy * t.h() as f64) as i32).clamp(t.t, t.b - wh);
    let _ = SetWindowPos(w, None, x, y, ww, wh, SWP_NOZORDER | SWP_NOACTIVATE);
    if was_max {
        let _ = ShowWindow(w, SW_MAXIMIZE);
    }
    let _ = SetForegroundWindow(w);
}
fn xy(lp: LPARAM) -> (i32, i32) {
    ((lp.0 & 0xFFFF) as i16 as i32, ((lp.0 >> 16) & 0xFFFF) as i16 as i32)
}

// ============================================================================
//  Tooltip
// ============================================================================
unsafe fn hide_tip() {
    crate::hovercard::hide(); // flies back behind the bar
}

/// A tooltip or window preview is on screen (the next one then shows without the delay).
unsafe fn tip_visible() -> bool {
    crate::hovercard::visible()
}

/// A live preview of a window next to its taskbar button, like the Windows taskbar's thumbnails.
/// False when the window can't be previewed (minimised), so the caller shows a plain tooltip.
/// When its app has media (`player`), the controls for that are under the title.
unsafe fn show_peek(win: isize, title: &str, player: Option<String>, anchor: R, edge: Edge, scale: f64) -> bool {
    match player {
        Some(p) => crate::hovercard::show_playing(title, win, p, anchor, edge, scale),
        None => crate::hovercard::show(title, Some(win), anchor, edge, scale),
    }
    true
}

unsafe fn show_tip(txt: &str, anchor: R, edge: Edge, scale: f64) {
    crate::hovercard::show(txt, None, anchor, edge, scale);
}

// ============================================================================
//  The bar's window procedure
// ============================================================================
enum Mv {
    None,
    Preview,
    MoveTo(usize, Edge),
    Reorder(Hit, Hit),
    QsMove(Qs, Qs),
    Panel(R, Edge, f64),
    Media(R, Edge, f64),
    Gallery(R, Edge, f64),
}

unsafe extern "system" fn tb_proc(hwnd: HWND, msg: u32, wp: WPARAM, lp: LPARAM) -> LRESULT {
    // test hook: show the launch-loading dot on pin number `wp` (usize::MAX clears it), without
    // starting anything
    if msg == WM_APP + 0x77 {
        if wp.0 == usize::MAX {
            LAUNCHING.with(|l| l.borrow_mut().clear());
            kick();
        } else if wp.0 == usize::MAX - 1 {
            mark_launching("C:\\Windows\\System32\\notepad.exe"); // an unpinned app, not started
        } else if wp.0 == usize::MAX - 6 {
            crate::ezimage::snip();
        } else if wp.0 == usize::MAX - 7 {
            crate::traysvc::start(); // test: host the tray as on Windows 11
        } else if wp.0 == usize::MAX - 8 {
            crate::traysvc::stop();
        } else if wp.0 == usize::MAX - 12 {
            // test: what a first run would copy from the Windows taskbar (changes nothing)
            let p = crate::startup::windows_pins();
            let names: Vec<String> = p.iter().map(|x| x.rsplit('\\').next().unwrap_or(x).to_string()).collect();
            log(&format!("taskbar: Windows pins ({}): {}", p.len(), names.join(", ")));
        } else if wp.0 == usize::MAX - 10 {
            crate::traysvc::DEBUG.with(|d| d.set(!d.get()));
        } else if wp.0 == usize::MAX - 9 {
            log(&format!("traysvc: {}", crate::traysvc::describe()));
        } else if wp.0 == usize::MAX - 5 {
            crate::ezedit::open_test();
        } else if wp.0 == usize::MAX - 4 {
            // EZ Image's gallery, as flicking off the scissors opens it
            let job = with_bar(hwnd, |bar, sh, cell| {
                let lay = layout(bar, sh, cell);
                Some((screen_rect(bar, item_rect(&lay, Hit::Ez)?), bar.cfg.edge, bar.scale))
            })
            .flatten();
            if let Some((r, e, s)) = job {
                crate::ezgallery::open(r, e, s);
            }
        } else if wp.0 == usize::MAX - 3 {
            // the media card for the cover, as hovering it shows it
            let job = with_bar(hwnd, |bar, sh, cell| {
                let lay = layout(bar, sh, cell);
                let r = item_rect(&lay, Hit::Media)?;
                let m = &sh.media;
                Some((format!("{} - {}", m.title, m.artist), screen_rect(bar, r), bar.cfg.edge, bar.scale))
            })
            .flatten();
            if let Some((t, r, e, s)) = job {
                crate::hovercard::show_media(&t, r, e, s);
            }
        } else if wp.0 == usize::MAX - 2 {
            // a launch with no exe known (like a Store app): any window of a process started from now on
            let icon = SH.with(|s| s.try_borrow_mut().ok().and_then(|mut b| b.as_mut().map(|sh| sh.exe_icon("C:\\Windows\\System32\\WindowsPowerShell\\v1.0\\powershell.exe")))).unwrap_or(0);
            mark_launching_app(None, icon);
        } else if let Some(p) = SH.with(|s| s.try_borrow().ok().and_then(|b| b.as_ref().and_then(|sh| sh.pins.get(wp.0).cloned()))) {
            mark_launching(&p);
        }
        return LRESULT(0);
    }
    if msg != 0 && msg == TB_CREATED_MSG.with(|m| m.get()) {
        // Explorer restarted: re-register the bars and hide the new native taskbars again
        let mut abd: APPBARDATA = zeroed();
        abd.cbSize = size_of::<APPBARDATA>() as u32;
        abd.hWnd = hwnd;
        abd.uCallbackMessage = WM_APPBAR;
        SHAppBarMessage(ABM_NEW, &mut abd);
        dock(hwnd, true);
        NATIVE_ORIG.store(-1, Ordering::Relaxed);
        apply_native();
        return LRESULT(0);
    }
    match msg {
        WM_PAINT => {
            let mut icons = SH
                .with(|s| s.try_borrow_mut().ok().and_then(|mut b| b.as_mut().map(|x| std::mem::take(&mut x.app_icons))))
                .unwrap_or_default();
            let painted = with_bar(hwnd, |bar, sh, cell| paint(bar, sh, cell, &mut icons));
            let done = painted.is_some();
            if painted == Some(true) {
                SetTimer(Some(hwnd), TIMER_ANIM, 15, None); // next animation frame
            }
            SH.with(|s| {
                if let Ok(mut b) = s.try_borrow_mut() {
                    if let Some(x) = b.as_mut() {
                        x.app_icons = icons;
                    }
                }
            });
            if !done {
                let _ = ValidateRect(Some(hwnd), None);
            }
            LRESULT(0)
        }
        WM_ERASEBKGND => LRESULT(1),
        WM_TIMER => {
            if wp.0 == TIMER_GRIP {
                // a resize taken over from a window (see sizing_started): the bar doesn't have
                // the mouse, so it follows it from here until the button is let go
                use windows::Win32::UI::Input::KeyboardAndMouse::{GetAsyncKeyState, VK_LBUTTON};
                let gripping = with_bar_only(hwnd, |b| b.mode == Mode::Grip).unwrap_or(false);
                if gripping && GetAsyncKeyState(VK_LBUTTON.0 as i32) < 0 {
                    SendMessageW(hwnd, WM_MOUSEMOVE, None, None);
                } else {
                    let _ = KillTimer(Some(hwnd), TIMER_GRIP);
                    if gripping {
                        SendMessageW(hwnd, WM_LBUTTONUP, None, None);
                    }
                }
                return LRESULT(0);
            }
            if wp.0 == TIMER_ANIM {
                let _ = KillTimer(Some(hwnd), TIMER_ANIM);
                let _ = InvalidateRect(Some(hwnd), None, false);
                return LRESULT(0);
            }
            if wp.0 == TIMER_TIP {
                let _ = KillTimer(Some(hwnd), TIMER_TIP);
                let job = with_bar(hwnd, |bar, sh, cell| {
                    let lay = layout(bar, sh, cell);
                    let h = bar.hover?;
                    let r = item_rect(&lay, h)?;
                    let text = match h {
                        Hit::Start => "Start".to_string(),
                        Hit::Win(w) => sh.entries.iter().find(|e| e.hwnd == w)?.title.clone(),
                        Hit::Pin(i) => app_name(sh.pins.get(i)?),
                        Hit::Clock => {
                            let t = GetLocalTime();
                            const DAYS: [&str; 7] = ["Sunday", "Monday", "Tuesday", "Wednesday", "Thursday", "Friday", "Saturday"];
                            const MONTHS: [&str; 12] =
                                ["January", "February", "March", "April", "May", "June", "July", "August", "September", "October", "November", "December"];
                            format!(
                                "{} {} {} {}",
                                DAYS[(t.wDayOfWeek as usize).min(6)],
                                t.wDay,
                                MONTHS[(t.wMonth as usize).clamp(1, 12) - 1],
                                t.wYear
                            )
                        }
                        Hit::Tray(i) => sh.tray.get(i)?.tip.lines().next().unwrap_or("").to_string(),
                        Hit::Chevron => "Hidden icons".to_string(),
                        Hit::Usb => match sh.net.drives.len() {
                            1 => format!("USB drive ({}:) · click to eject", sh.net.drives[0].letter),
                            n => format!("{n} USB drives · click to eject"),
                        },
                        Hit::Ez => match crate::ezdelay::secs() {
                            _ if crate::ezdelay::counting() => "Click to stop the countdown".to_string(),
                            0 => "Snip · flick out for recent images".to_string(),
                            s => format!("Snip in {s} s · flick out for recent images"),
                        },
                        Hit::Wifi => {
                            if sh.net.wifi_up {
                                format!("{} ({}%)", sh.net.ssid, sh.net.signal)
                            } else if sh.net.eth_up {
                                "Ethernet connected".to_string()
                            } else {
                                "No network".to_string()
                            }
                        }
                        Hit::Vpn => sh.tray.iter().find(|t| is_vpn(t))?.tip.clone(),
                        Hit::Volume => {
                            if sh.audio.muted {
                                "Muted".to_string()
                            } else {
                                format!("Volume {}%", (sh.audio.vol * 100.0).round() as i32)
                            }
                        }
                        Hit::Media | Hit::MediaPlay | Hit::MediaNext => {
                            let m = &sh.media;
                            let what = match (m.title.is_empty(), m.artist.is_empty()) {
                                (true, _) => m.app.clone(),
                                (false, true) => m.title.clone(),
                                (false, false) => format!("{} - {}", m.title, m.artist),
                            };
                            match h {
                                Hit::MediaPlay => format!("{}: {what}", if m.playing { "Pause" } else { "Play" }),
                                Hit::MediaNext => format!("Next: {what}"),
                                _ => what,
                            }
                        }
                        _ => return None,
                    };
                    let sr = screen_rect(bar, r);
                    let win = if let Hit::Win(w) = h {
                        let who = sh.entries.iter().find(|e| e.hwnd == w).map(|e| &e.who);
                        Some((w, who.and_then(|who| crate::media::player_of(&who.path, &who.ids))))
                    } else {
                        None
                    };
                    Some((text, sr, bar.cfg.edge, bar.scale, win, h == Hit::Media, h == Hit::Ez))
                })
                .flatten();
                let on_ez = job.as_ref().is_some_and(|j| j.6);
                if let Some((text, sr, edge, scale, _, true, _)) = job.clone() {
                    // the cover: its title with buttons to pause and skip, which can be clicked
                    crate::hovercard::show_media(&text, sr, edge, scale);
                } else if let Some((text, sr, edge, scale, win, _, _)) = job {
                    // open windows get a live preview; minimised ones and everything else a tooltip
                    if !win.map(|(w, player)| show_peek(w, &text, player, sr, edge, scale)).unwrap_or(false) {
                        show_tip(&text, sr, edge, scale);
                    }
                } else {
                    hide_tip(); // nothing to show here (any more)
                }
                if on_ez {
                    crate::ezsnip::leave_out_card(); // already, for when the scissors are pressed
                }
            }
            LRESULT(0)
        }
        WM_MOUSEMOVE => {
            let (x, y) = xy(lp);
            let mv = with_bar(hwnd, |bar, sh, cell| {
                if !bar.tracking {
                    let mut tme =
                        TRACKMOUSEEVENT { cbSize: size_of::<TRACKMOUSEEVENT>() as u32, dwFlags: TME_LEAVE, hwndTrack: bar.hwnd, dwHoverTime: 0 };
                    let _ = TrackMouseEvent(&mut tme);
                    bar.tracking = true;
                }
                let s = bar.scale;
                let mut pt = POINT::default();
                let _ = GetCursorPos(&mut pt);
                match bar.mode {
                    Mode::Grip => {
                        let px = match bar.cfg.edge {
                            Edge::Left => pt.x - bar.rect.l,
                            Edge::Right => bar.rect.r - pt.x,
                            Edge::Top => pt.y - bar.rect.t,
                            Edge::Bottom => bar.rect.b - pt.y,
                        };
                        let dip = (px as f64 / s).round() as i32;
                        let new = snap_thick(dip, cell); // whole columns only
                        let now = now_ms();
                        if new != bar.cfg.thick && now - bar.last_move_ms > 12.0 {
                            bar.cfg.thick = new;
                            bar.last_move_ms = now;
                            return Mv::Preview;
                        }
                        return Mv::None;
                    }
                    Mode::Move => {
                        let mons = monitors();
                        let probe = R { l: pt.x, t: pt.y, r: pt.x + 1, b: pt.y + 1 };
                        let mi = best_monitor(&mons, probe);
                        let f = mons[mi].full;
                        let d = [pt.x - f.l, pt.y - f.t, f.r - pt.x, f.b - pt.y];
                        let k = (0..4).min_by_key(|i| d[*i]).unwrap();
                        let edge = [Edge::Left, Edge::Top, Edge::Right, Edge::Bottom][k];
                        let now = now_ms();
                        if (mi != bar.cfg.mon || edge != bar.cfg.edge) && now - bar.last_move_ms > 30.0 {
                            // (the BARS list is borrowed here, so the "slot taken?" check happens outside)
                            return Mv::MoveTo(mi, edge);
                        }
                        return Mv::None;
                    }
                    Mode::QsDrag => {
                        // take the place of the part under the pointer; the rows glide
                        let lay = layout(bar, sh, cell);
                        let h = hit_test(&lay, sh, x, y);
                        if let (Some(d), Some(t)) = (bar.qs_drag, Qs::of(h)) {
                            if d != t {
                                return Mv::QsMove(d, t);
                            }
                        }
                        return Mv::None;
                    }
                    Mode::Reorder => {
                        // swap places with the app icon under the pointer; the icons glide to their new spots
                        let lay = layout(bar, sh, cell);
                        let h = hit_test(&lay, sh, x, y);
                        if let Some(d) = bar.drag {
                            if h != d && matches!(h, Hit::Win(_) | Hit::Pin(_)) {
                                return Mv::Reorder(d, h);
                            }
                        }
                        return Mv::None;
                    }
                    Mode::Idle => {}
                }
                if let Some(p) = &bar.press {
                    let (dx, dy) = (x - p.sx, y - p.sy);
                    let dist = ((dx * dx + dy * dy) as f64).sqrt();
                    let p_hit = p.hit;
                    // along the bar, a quick-settings part is dragged to a new place (outward flicks open its panel)
                    if let Some(q) = Qs::of(p.hit) {
                        let (ix, iy) = bar.cfg.edge.inward();
                        let along = if bar.cfg.edge.vertical() { dy } else { dx };
                        if along.abs() as f64 > 12.0 * s && along.abs() > (dx * ix + dy * iy).abs() {
                            bar.mode = Mode::QsDrag;
                            bar.qs_drag = Some(q);
                            bar.press = None;
                            hide_tip();
                            return Mv::None;
                        }
                    }
                    match p.hit {
                        Hit::Media | Hit::MediaPlay | Hit::MediaNext => {
                            let (ix, iy) = bar.cfg.edge.inward();
                            if (dx * ix + dy * iy) as f64 >= 26.0 * s {
                                bar.press = None;
                                let lay = layout(bar, sh, cell);
                                let _ = ReleaseCapture();
                                let a = item_rect(&lay, p_hit).unwrap_or_default();
                                return Mv::Media(screen_rect(bar, a), bar.cfg.edge, bar.scale);
                            }
                        }
                        // flicked off the scissors: the recent images
                        Hit::Ez => {
                            let (ix, iy) = bar.cfg.edge.inward();
                            if (dx * ix + dy * iy) as f64 >= 26.0 * s {
                                bar.press = None;
                                let lay = layout(bar, sh, cell);
                                let _ = ReleaseCapture();
                                let a = item_rect(&lay, Hit::Ez).unwrap_or_default();
                                return Mv::Gallery(screen_rect(bar, a), bar.cfg.edge, bar.scale);
                            }
                        }
                        Hit::Wifi | Hit::Vpn | Hit::Volume => {
                            let (ix, iy) = bar.cfg.edge.inward();
                            if (dx * ix + dy * iy) as f64 >= 26.0 * s {
                                bar.press = None;
                                let lay = layout(bar, sh, cell);
                                let _ = ReleaseCapture();
                                return Mv::Panel(screen_rect(bar, lay.qs_all), bar.cfg.edge, bar.scale);
                            }
                        }
                        Hit::None | Hit::Clock if !locked() => {
                            if dist > 10.0 * s {
                                bar.mode = Mode::Move;
                                bar.press = None;
                            }
                        }
                        // dragging an app icon reorders it
                        Hit::Win(_) | Hit::Pin(_) => {
                            if dist > 7.0 * s {
                                bar.mode = Mode::Reorder;
                                bar.drag = Some(p.hit);
                                bar.press = None;
                                hide_tip();
                            }
                        }
                        // a longer drag from other buttons carries the whole bar
                        Hit::Start | Hit::Tray(_) | Hit::Chevron if !locked() => {
                            if dist > 28.0 * s {
                                bar.mode = Mode::Move;
                                bar.press = None;
                            }
                        }
                        _ => {}
                    }
                    return Mv::None;
                }
                let lay = layout(bar, sh, cell);
                let h = hit_test(&lay, sh, x, y);
                let new = if h == Hit::None { None } else { Some(h) };
                if new != bar.hover {
                    bar.hover = new;
                    if new == Some(Hit::Ez) {
                        crate::screen::warm(); // a snip may be next
                    }
                    let _ = KillTimer(Some(bar.hwnd), TIMER_TIP);
                    // once a tooltip/preview is up, the next one follows the pointer straight away
                    let quick = tip_visible();
                    let tipable = matches!(new, Some(Hit::Start | Hit::Win(_) | Hit::Pin(_) | Hit::Tray(_) | Hit::Chevron | Hit::Usb | Hit::Wifi | Hit::Vpn | Hit::Volume | Hit::Clock | Hit::Media | Hit::MediaPlay | Hit::MediaNext | Hit::Ez));
                    if tipable {
                        // a card already out morphs straight to the new item; otherwise wait a moment
                        SetTimer(Some(bar.hwnd), TIMER_TIP, if quick { 30 } else { 450 }, None);
                    } else if quick {
                        // a gap between items: keep the card a moment, so it can morph to the next
                        SetTimer(Some(bar.hwnd), TIMER_TIP, 150, None);
                    } else {
                        hide_tip();
                    }
                    let _ = InvalidateRect(Some(bar.hwnd), None, false);
                }
                Mv::None
            })
            .unwrap_or(Mv::None);
            match mv {
                Mv::Preview => {
                    let before = with_bar_only(hwnd, |b| b.rect);
                    dock(hwnd, false);
                    if let Some(before) = before {
                        follow_edge(hwnd, before);
                    }
                }
                Mv::QsMove(d, t) => {
                    QS_ORDER.with(|o| {
                        let mut o = o.borrow_mut();
                        if let (Some(_), Some(ti)) = (o.iter().position(|q| *q == d), o.iter().position(|q| *q == t)) {
                            o.retain(|q| *q != d);
                            let at = ti.min(o.len());
                            o.insert(at, d);
                        }
                    });
                    redraw_all();
                }
                Mv::Reorder(from, to) => {
                    let nd = reorder(from, to);
                    with_bar_only(hwnd, |b| b.drag = Some(nd));
                    let _ = InvalidateRect(Some(hwnd), None, false);
                }
                Mv::MoveTo(mi, edge) => {
                    let taken = BARS.with(|b| {
                        b.try_borrow().map(|b| b.iter().any(|o| o.hwnd != hwnd && o.cfg.mon == mi && o.cfg.edge == edge)).unwrap_or(true)
                    });
                    if !taken {
                        let id = monitors().get(mi).map(|m| m.id).unwrap_or(0);
                        with_bar_only(hwnd, |b| {
                            b.cfg.mon = mi;
                            b.cfg.id = id;
                            b.cfg.edge = edge;
                            b.last_move_ms = now_ms();
                        });
                        dock(hwnd, false);
                    }
                }
                Mv::Gallery(anchor, edge, scale) => {
                    crate::ezsnip::forget();
                    hide_tip();
                    if !crate::ezgallery::just_closed() {
                        crate::ezgallery::open(anchor, edge, scale);
                    }
                }
                Mv::Media(anchor, edge, scale) => {
                    crate::hovercard::hide_now();
                    if !quick::just_closed(Kind::Media) {
                        quick::open(Kind::Media, anchor, edge, scale, Vec::new());
                    }
                }
                Mv::Panel(anchor, edge, scale) => {
                    hide_tip();
                    if !quick::just_closed(Kind::Panel) {
                        quick::open(Kind::Panel, anchor, edge, scale, Vec::new());
                    }
                }
                Mv::None => {}
            }
            LRESULT(0)
        }
        WM_MOUSELEAVE => {
            with_bar_only(hwnd, |bar| {
                bar.tracking = false;
                bar.hover = None;
                let _ = KillTimer(Some(bar.hwnd), TIMER_TIP);
                let _ = InvalidateRect(Some(bar.hwnd), None, false);
            });
            hide_tip();
            LRESULT(0)
        }
        WM_SETCURSOR => {
            let (grip, vert, moving) = with_bar_only(hwnd, |b| (b.hover == Some(Hit::Grip) || b.mode == Mode::Grip, b.cfg.edge.vertical(), b.mode == Mode::Move))
                .unwrap_or((false, true, false));
            if grip {
                let cur = LoadCursorW(None, if vert { IDC_SIZEWE } else { IDC_SIZENS }).unwrap_or_default();
                SetCursor(Some(cur));
                return LRESULT(1);
            }
            if moving {
                SetCursor(Some(LoadCursorW(None, IDC_SIZEALL).unwrap_or_default()));
                return LRESULT(1);
            }
            DefWindowProcW(hwnd, msg, wp, lp)
        }
        WM_LBUTTONDOWN => {
            let (x, y) = xy(lp);
            hide_tip();
            let on = with_bar(hwnd, |bar, sh, cell| {
                let lay = layout(bar, sh, cell);
                let h = hit_test(&lay, sh, x, y);
                let double = match h {
                    Hit::Tray(i) => sh.tray.get(i).is_some_and(|t| traymirror::second_press(t.owner, t.uid)),
                    _ => false,
                };
                bar.press = Some(Press { hit: h, sx: x, sy: y, double });
                if h == Hit::Grip {
                    bar.mode = Mode::Grip;
                }
                SetCapture(bar.hwnd);
                h
            });
            if on == Some(Hit::Ez) {
                crate::ezsnip::hold(); // what is on the screen now is what gets snipped
            }
            crate::ezedit::bar_clicked(match on {
                Some(Hit::Win(w)) => Some(w),
                _ => None,
            });
            LRESULT(0)
        }
        WM_LBUTTONUP => {
            let (x, y) = xy(lp);
            let act = with_bar(hwnd, |bar, sh, cell| {
                let _ = ReleaseCapture();
                let mode = bar.mode;
                bar.mode = Mode::Idle;
                let press = bar.press.take();
                if mode == Mode::Reorder {
                    bar.drag = None;
                    return Act::SavePins;
                }
                if mode == Mode::QsDrag {
                    bar.qs_drag = None;
                    return Act::SaveQs;
                }
                if mode != Mode::Idle {
                    return Act::Commit;
                }
                if let Some(p) = press {
                    let lay = layout(bar, sh, cell);
                    let h = hit_test(&lay, sh, x, y);
                    if h == p.hit {
                        if let (true, Hit::Tray(i)) = (p.double, h) {
                            return sh.tray.get(i).map(|t| Act::TrayDouble(t.owner, t.uid)).unwrap_or(Act::None);
                        }
                        return action_for(bar, sh, &lay, h, false);
                    }
                }
                Act::None
            })
            .unwrap_or(Act::None);
            perform(act, hwnd);
            crate::ezsnip::forget();
            LRESULT(0)
        }
        WM_RBUTTONUP | WM_MBUTTONUP => {
            let (x, y) = xy(lp);
            let right = msg == WM_RBUTTONUP;
            let act = with_bar(hwnd, |bar, sh, cell| {
                let lay = layout(bar, sh, cell);
                let h = hit_test(&lay, sh, x, y);
                if !right {
                    // middle-click: a new window of that app
                    let path = match h {
                        Hit::Win(w) => sh.entries.iter().find(|e| e.hwnd == w).map(|e| e.who.target()).unwrap_or_default(),
                        Hit::Pin(i) => sh.pins.get(i).cloned().unwrap_or_default(),
                        _ => String::new(),
                    };
                    return if path.is_empty() { Act::None } else { Act::Launch(path) };
                }
                action_for(bar, sh, &lay, h, true)
            })
            .unwrap_or(Act::None);
            perform(act, hwnd);
            LRESULT(0)
        }
        WM_MOUSEWHEEL => {
            let delta = ((wp.0 >> 16) & 0xFFFF) as i16 as i32;
            let mut pt = POINT { x: (lp.0 & 0xFFFF) as i16 as i32, y: ((lp.0 >> 16) & 0xFFFF) as i16 as i32 };
            let _ = ScreenToClient(hwnd, &mut pt);
            let on_vol = with_bar(hwnd, |bar, sh, cell| {
                let lay = layout(bar, sh, cell);
                if hit_test(&lay, sh, pt.x, pt.y) == Hit::Volume {
                    return Some((sh.audio.vol, screen_rect(bar, lay.vol), bar.cfg.edge, bar.scale));
                }
                let max = (lay.total_lines - lay.lines_vis).max(0);
                bar.scroll = (bar.scroll + if delta > 0 { -1 } else { 1 }).clamp(0, max);
                let _ = InvalidateRect(Some(bar.hwnd), None, false);
                None
            })
            .flatten();
            // the wheel over the speaker changes the volume in 2% steps
            if let Some((v, r, edge, scale)) = on_vol {
                let nv = (((v + if delta > 0 { 0.02 } else { -0.02 }) * 50.0).round() / 50.0).clamp(0.0, 1.0);
                sysinfo::set_volume(nv);
                SH.with(|s| {
                    if let Ok(mut b) = s.try_borrow_mut() {
                        if let Some(sh) = b.as_mut() {
                            sh.audio.vol = nv;
                            if nv > 0.0 {
                                sh.audio.muted = false;
                            }
                        }
                    }
                });
                redraw_all();
                show_tip(&format!("Volume {}%", (nv * 100.0).round() as i32), r, edge, scale);
            }
            LRESULT(0)
        }
        WM_APPBAR => {
            match wp.0 as u32 {
                1 => {
                    // ABN_POSCHANGED: another bar changed, fit around it (not too often)
                    let recent = with_bar_only(hwnd, |b| now_ms() - b.last_dock_ms < 250.0).unwrap_or(true);
                    if !recent {
                        dock(hwnd, true);
                    }
                }
                2 => {
                    // ABN_FULLSCREENAPP: get out of the way of fullscreen apps
                    let after = if lp.0 != 0 { HWND_BOTTOM } else { HWND_TOPMOST };
                    let _ = SetWindowPos(hwnd, Some(after), 0, 0, 0, 0, SWP_NOMOVE | SWP_NOSIZE | SWP_NOACTIVATE);
                }
                _ => {}
            }
            LRESULT(0)
        }
        WM_DISPLAYCHANGE | WM_DPICHANGED => {
            dock(hwnd, true);
            LRESULT(0)
        }
        _ => DefWindowProcW(hwnd, msg, wp, lp),
    }
}

/// Whether `exe` is pinned to the taskbar (for the Start popup's right-click menu).
pub fn is_pinned(exe: &str) -> bool {
    SH.with(|s| s.try_borrow().ok().and_then(|b| b.as_ref().map(|sh| pin_of(sh, exe).is_some())).unwrap_or(false))
}

/// Pin `exe` to the taskbar, or unpin it when it already is.
pub fn toggle_pin(exe: &str) {
    unsafe {
        if is_pinned(exe) {
            unpin(exe);
        } else {
            pin_add(exe);
        }
    }
}

/// EZ Image's list changed.
pub fn ez_changed() {
    crate::ezgallery::refresh();
    kick();
}

/// Repaint the bars (something they show changed, e.g. a window's progress).
pub fn kick() {
    unsafe { redraw_all() }
}

/// An app started from a pin or from Start, until a window of it appears (or it is [`Launch::over`]).
struct Launch {
    exe: String, // what was started: an exe, an app in the Apps folder, a link; empty when not known
    t: f64,
    ft: u64,           // the same moment as a FILETIME, to compare with process start times
    known: Vec<isize>, // the windows that were already open
    id: usize,
    icon: isize,
    pinned: bool,
    process: isize,
}

impl Launch {
    /// Whether a window can come from this launch though it isn't the app that was started: a
    /// launcher opens the program it belongs with, and a link (steam://...) can open anything.
    fn may_open(&self, who: &Who) -> bool {
        if who.started == 0 || who.started < self.ft {
            // an updater that already closed again may have woken its app, which was in the tray
            return self.process != 0 && !self.running() && is_exe(&self.exe) && crate::launcher::same_install(&self.exe, &who.path);
        }
        if self.exe.starts_with(APPS_FOLDER) {
            crate::launcher::in_package_of(&who.path, &self.exe)
        } else if is_exe(&self.exe) {
            crate::launcher::same_install(&self.exe, &who.path)
        } else {
            true
        }
    }

    /// No window of its own is coming any more. An app that only opens once brings its window to
    /// the front instead; and one that shows nothing for long has crashed, or had nothing to show.
    fn over(&self, now: f64, front: Option<&Entry>) -> bool {
        let t = now - self.t;
        if t > LAUNCH_FRONT_MS && !self.running() && front.is_some_and(|e| self.known.contains(&e.hwnd) && e.who.is(&self.exe)) {
            return true;
        }
        t > LAUNCH_SLOW_MS || (t > LAUNCH_GIVE_UP_MS && !self.running())
    }

    /// The process it started is still going, so it may just be slow.
    fn running(&self) -> bool {
        let mut code = 0u32;
        self.process != 0
            && unsafe { windows::Win32::System::Threading::GetExitCodeProcess(HANDLE(self.process as *mut c_void), &mut code) }.is_ok()
            && code == STILL_ACTIVE.0 as u32
    }

    fn pid(&self) -> u32 {
        if self.process == 0 { 0 } else { unsafe { windows::Win32::System::Threading::GetProcessId(HANDLE(self.process as *mut c_void)) } }
    }
}

/// The window each launch ends in, if it has opened: a new one of the app itself, else one that
/// came from it (see [`Launch::may_open`]). Every launch gets to its own app's window first, so
/// none ends in a window another one opened.
fn launch_windows(launches: &[Launch], entries: &[Entry]) -> Vec<Option<isize>> {
    let mut out: Vec<Option<isize>> = vec![None; launches.len()];
    for exact in [true, false] {
        for (i, x) in launches.iter().enumerate() {
            if out[i].is_some() {
                continue;
            }
            let pid = x.pid();
            out[i] = entries
                .iter()
                .filter(|e| e.gone.is_none() && !x.known.contains(&e.hwnd) && !out.contains(&Some(e.hwnd)))
                .find(|e| if exact { e.who.is(&x.exe) || (pid != 0 && e.who.pid == pid) } else { x.may_open(&e.who) })
                .map(|e| e.hwnd);
        }
    }
    out
}

#[test]
fn an_updated_app_keeps_its_pin_and_every_other_pin() {
    let root = std::env::temp_dir().join(format!("AWM pin test {}", std::process::id()));
    for v in ["app-1.0.1", "app-1.0.2"] {
        std::fs::create_dir_all(root.join(v)).unwrap();
    }
    let new = root.join(r"app-1.0.2\Chat.exe").to_string_lossy().into_owned();
    std::fs::File::create(&new).unwrap();
    let old = root.join(r"app-1.0.1\Chat.exe").to_string_lossy().into_owned();
    let (a, b) = (r"C:\Apps\a.exe", r"C:\Apps\b.exe");
    let mut out = Vec::new();
    // the only pin, the last one, one in the middle, and next to a pin of the new version
    for pins in [vec![&old[..]], vec![a, &old], vec![a, &old, b], vec![a, &old, b, &new], vec![&new, a, &old]] {
        let mut sh = Shared::with_pins(&pins);
        let changed = sh.follow_updates();
        let order: Vec<String> = sh.order.iter().map(|x| match x { Item::P(p) => p.clone(), Item::W(_) => String::new() }).collect();
        out.push((changed, sh.pins.clone(), order, sh.follow_updates()));
    }
    std::fs::remove_dir_all(&root).unwrap();
    let n = &new[..];
    for (got, want) in out.iter().zip([vec![n], vec![a, n], vec![a, n, b], vec![a, n, b], vec![n, a]]) {
        assert!(got.0 && !got.3);
        assert_eq!(got.1, want);
        assert_eq!(got.2, want);
    }
}

#[cfg(test)]
mod launch_tests {
    use super::*;

    fn launch(exe: &str, known: &[isize]) -> Launch {
        Launch { exe: exe.into(), t: 0.0, ft: 100, known: known.to_vec(), id: 0, icon: 0, pinned: false, process: 0 }
    }

    fn window(hwnd: isize, path: &str, ids: &[&str], started: u64) -> Entry {
        let who = Who { path: path.into(), ids: ids.iter().map(|s| s.to_string()).collect(), pid: 0, started };
        Entry { hwnd, title: String::new(), icon: 0, icon_at: 0.0, minimized: false, who, src: 0, own: false, gone: None }
    }

    const CHAT: &str = r"C:\Program Files\WindowsApps\OpenAI.Codex_26.1.0.0_x64__pub\app\ChatGPT.exe";

    #[test]
    fn a_store_app_ends_its_launch_with_its_own_window() {
        let l = [launch(r"shell:AppsFolder\OpenAI.Codex_pub!App", &[1])];
        let other = window(2, CHAT, &["OpenAI.Codex_pub!Skydive"], 50);
        let app = window(3, CHAT, &["OpenAI.Codex_pub!App"], 50);
        assert_eq!(launch_windows(&l, &[window(1, CHAT, &["OpenAI.Codex_pub!App"], 50)]), [None]); // was open before
        assert_eq!(launch_windows(&l, &[other, app]), [Some(3)]);
    }

    #[test]
    fn a_launcher_or_a_link_ends_with_what_it_opened() {
        let stub = launch(r"C:\Users\me\AppData\Local\Discord\Update.exe", &[]);
        let chat = |started| window(5, r"C:\Users\me\AppData\Local\Discord\app-1.0.1\Discord.exe", &[], started);
        assert_eq!(launch_windows(&[stub], &[chat(200)]), [Some(5)]);
        assert_eq!(launch_windows(&[launch("steam://rungameid/1", &[])], &[chat(50)]), [None]); // ran already
        assert_eq!(launch_windows(&[launch("steam://rungameid/1", &[])], &[chat(200)]), [Some(5)]);
        assert_eq!(launch_windows(&[launch(r"C:\Program Files\A\a.exe", &[])], &[chat(200)]), [None]);
    }

    #[test]
    fn a_launch_does_not_take_a_window_another_one_opened() {
        let l = [launch("steam://rungameid/1", &[]), launch(r"C:\Apps\Edit\edit.exe", &[])];
        assert_eq!(launch_windows(&l, &[window(7, r"C:\Apps\Edit\edit.exe", &[], 200)]), [None, Some(7)]);
    }

    #[test]
    fn a_launch_that_only_brings_the_app_forward_ends_soon() {
        let exe = r"C:\Apps\Edit\edit.exe";
        let front = window(7, exe, &[], 50);
        assert!(!launch(exe, &[7]).over(LAUNCH_FRONT_MS - 1.0, Some(&front)));
        assert!(launch(exe, &[7]).over(LAUNCH_FRONT_MS + 1.0, Some(&front)));
        assert!(!launch(exe, &[7]).over(LAUNCH_FRONT_MS + 1.0, None));
        assert!(launch(exe, &[]).over(LAUNCH_GIVE_UP_MS + 1.0, None));
    }

    #[test]
    fn store_apps_are_told_apart_though_one_process_hosts_them() {
        let host = r"C:\Windows\System32\ApplicationFrameHost.exe";
        let (calc, clock) = (window(1, host, &["Calc_x!App"], 1), window(2, host, &["Clock_x!App"], 1));
        assert!(calc.who.same(&calc.who.clone()) && !calc.who.same(&clock.who));
        assert!(!window(3, host, &[], 1).who.same(&window(4, host, &[], 1).who));
        assert_eq!(calc.who.target(), r"shell:AppsFolder\Calc_x!App");
        assert!(calc.who.is(r"shell:AppsFolder\calc_x!app") && !clock.who.is(r"shell:AppsFolder\Calc_x!App"));
    }
}

impl Drop for Launch {
    fn drop(&mut self) {
        if self.process != 0 { unsafe { let _ = CloseHandle(HANDLE(self.process as *mut c_void)); } }
    }
}

unsafe fn cancel_launch(id: usize) {
    LAUNCHING.with(|l| {
        let mut launches = l.borrow_mut();
        if let Some(i) = launches.iter().position(|x| x.id == id && x.process != 0) {
            if TerminateProcess(HANDLE(launches[i].process as *mut c_void), 1).is_ok() {
                launches.remove(i);
            }
        }
    });
    redraw_all();
}

#[test]
fn cancelling_a_launch_stops_the_captured_process() {
    use std::os::windows::process::CommandExt;
    let mut child = std::process::Command::new("cmd.exe")
        .args(["/c", "ping -n 30 127.0.0.1 >nul"])
        .creation_flags(0x0800_0000)
        .spawn().unwrap();
    unsafe {
        let process = OpenProcess(PROCESS_TERMINATE | PROCESS_QUERY_LIMITED_INFORMATION, false, child.id()).unwrap();
        LAUNCHING.with(|l| l.borrow_mut().push(Launch {
            exe: "fixture".into(), t: now_ms(), ft: 0, known: Vec::new(), id: usize::MAX,
            icon: 0, pinned: false, process: process.0 as isize,
        }));
        cancel_launch(usize::MAX);
    }
    let status = child.wait().unwrap();
    assert!(!status.success());
    assert!(!LAUNCHING.with(|l| l.borrow().iter().any(|x| x.id == usize::MAX)));
}

/// How things were just before something was started. Starting it can take seconds, and its window
/// may be open (and on the bar) by the time that returns: that one is still its new window.
struct Before {
    known: Vec<isize>,
    ft: u64,
}

impl Before {
    fn now() -> Before {
        let ft = unsafe { GetSystemTimeAsFileTime() };
        let known = SH.with(|s| s.try_borrow().ok().and_then(|b| b.as_ref().map(|sh| sh.entries.iter().map(|e| e.hwnd).collect()))).unwrap_or_default();
        Before { known, ft: (ft.dwHighDateTime as u64) << 32 | ft.dwLowDateTime as u64 }
    }

    /// Hand it to the launch that was added after `previous`.
    fn apply(&self, previous: usize) {
        LAUNCHING.with(|l| {
            if let Some(x) = l.borrow_mut().iter_mut().find(|x| x.id > previous) {
                x.known = self.known.clone();
                x.ft = self.ft;
            }
        });
    }
}

/// Open through the shell and retain the newly created process, when the shell provides one.
pub unsafe fn launch_process(target: &str, exe: Option<&str>, icon: isize) {
    let file = wz(target);
    let before = Before::now();
    if crate::admin::elevated() {
        // Explorer starts it, so that it isn't an administrator as well; there is no process to keep
        crate::open::open(target, "");
        let previous = LAUNCH_ID.with(|id| id.get());
        mark_launching_app(exe, icon);
        before.apply(previous);
        return;
    }
    let mut info: SHELLEXECUTEINFOW = zeroed();
    info.cbSize = size_of::<SHELLEXECUTEINFOW>() as u32;
    info.fMask = SEE_MASK_NOCLOSEPROCESS;
    info.lpVerb = w!("open");
    info.lpFile = PCWSTR(file.as_ptr());
    info.nShow = SW_SHOWNORMAL.0;
    if ShellExecuteExW(&mut info).is_ok() {
        let previous = LAUNCH_ID.with(|id| id.get());
        mark_launching_app(exe, icon);
        before.apply(previous);
        let handle = info.hProcess.0 as isize;
        if handle != 0 {
            LAUNCHING.with(|l| {
                if let Some(x) = l.borrow_mut().iter_mut().find(|x| x.id > previous) { x.process = handle; }
                else { let _ = CloseHandle(info.hProcess); }
            });
        }
    }
}

/// Activate a packaged application and retain its process only if it was created by this request.
pub unsafe fn launch_store(target: &str, icon: isize) {
    use windows::Win32::System::Com::{CoCreateInstance, CLSCTX_LOCAL_SERVER};
    let Some(id) = target.strip_prefix(APPS_FOLDER) else { return };
    if crate::admin::elevated() {
        return launch_process(target, Some(target), icon);
    }
    let before = Before::now();
    let name = wz(id);
    let pid = CoCreateInstance::<_, IApplicationActivationManager>(&ApplicationActivationManager, None, CLSCTX_LOCAL_SERVER)
        .and_then(|m| m.ActivateApplication(PCWSTR(name.as_ptr()), PCWSTR::null(), AO_NONE));
    let pid = match pid {
        Ok(p) => p,
        Err(e) => {
            // the way Explorer opens it, which also covers what can't be activated directly
            log(&format!("taskbar: {id} could not be activated ({e}); opening it through the shell"));
            launch_process(target, Some(target), icon);
            return;
        }
    };
    let handle = OpenProcess(PROCESS_QUERY_LIMITED_INFORMATION | PROCESS_TERMINATE, false, pid).ok();
    let handle = handle.and_then(|h| {
        if process_image(pid).and_then(|(_, time)| time).is_some_and(|time| time >= before.ft) { Some(h) }
        else { let _ = CloseHandle(h); None }
    });
    let previous = LAUNCH_ID.with(|id| id.get());
    mark_launching_app(Some(target), icon);
    before.apply(previous);
    if let Some(handle) = handle {
        LAUNCHING.with(|l| {
            if let Some(x) = l.borrow_mut().iter_mut().find(|x| x.id > previous) { x.process = handle.0 as isize; }
            else { let _ = CloseHandle(handle); }
        });
    }
}

/// A launch that shows no window of its own by then is dropped, unless its process still runs.
const LAUNCH_GIVE_UP_MS: f64 = 30_000.0;
/// ... and by then even if it does.
const LAUNCH_SLOW_MS: f64 = 120_000.0;
/// Launching an app that is already in front, and still is after this long, opened no new window.
const LAUNCH_FRONT_MS: f64 = 2_000.0;

/// `exe` was just started: its pinned icon (or, unpinned, a temporary icon at the end of the
/// list) shows a loading dot until a new window of it appears.
pub fn mark_launching(exe: &str) {
    mark_launching_app(Some(exe), 0);
}

/// Something was just started: `exe` when known, else (a Store app, a launcher link, ...) any
/// new window from a process started since. `icon` is used when there is no exe to take it from.
pub fn mark_launching_app(exe: Option<&str>, icon: isize) {
    let exe = exe.unwrap_or("");
    let info = SH.with(|s| {
        s.try_borrow_mut().ok().and_then(|mut b| {
            b.as_mut().map(|sh| {
                let running = sh.entries.iter().any(|e| e.gone.is_none() && e.who.is(exe));
                // on its pin only while nothing of it runs; otherwise the new window gets its own icon
                let pinned = !exe.is_empty() && pin_of(sh, exe).is_some() && !running;
                let known: Vec<isize> = sh.entries.iter().map(|e| e.hwnd).collect();
                let ic = if exe.is_empty() { icon } else { unsafe { sh.exe_icon(exe) } };
                (known, pinned, if ic != 0 { ic } else { icon })
            })
        })
    });
    let Some((known, pinned, icon)) = info else { return };
    let id = LAUNCH_ID.with(|c| {
        c.set(c.get() + 1);
        c.get()
    });
    let ft = unsafe { GetSystemTimeAsFileTime() };
    let ft = ((ft.dwHighDateTime as u64) << 32 | ft.dwLowDateTime as u64).saturating_sub(10_000_000); // 1 s of slack
    LAUNCHING.with(|l| {
        let mut l = l.borrow_mut();
        if !exe.is_empty() {
            l.retain(|x| !same_app_path(&x.exe, exe));
        }
        l.push(Launch { exe: exe.to_string(), t: now_ms(), ft, known, id, icon, pinned, process: 0 });
    });
    kick();
}

/// Whether the pinned app `pin` is starting.
fn launching(pin: &str) -> bool {
    LAUNCHING.with(|l| l.borrow().iter().any(|x| x.pinned && same_app_path(&x.exe, pin)))
}

/// A window's progress where its underline is: the underline widens (by `pp`, 0..1) into a
/// grey full-width track with a white bar from the left, and a pulse running towards its end.
#[allow(clippy::too_many_arguments)]
fn draw_progress(cv: &Canvas, _bar: &Bar, dr: &R, cx: i32, by: i32, line_h: i32, th: f32, s: f32, sl: &Slot, pp: f32, val: f32, state: u32, now: f64) {
    use crate::progress::{TBPF_ERROR, TBPF_INDETERMINATE, TBPF_NORMAL, TBPF_PAUSED};
    let e = pp * pp * (3.0 - 2.0 * pp);
    let norm = (lerp(18.0 * s, 7.0 * s, sl.mn) * sl.ul.max(e)).max(th);
    let full = (dr.w() as f32 - 16.0 * s).max(norm);
    let tw = lerp(norm, full, e);
    let l = cx as f32 - tw / 2.0;
    let base = mix_col(c(245, 245, 245), c(105, 105, 105), sl.mn);
    let track = mix_col(base, c(128, 128, 128), e);
    let rr = |a: f32, b: f32, col: Col, alpha: f32| {
        if b - a >= 1.0 && alpha > 0.0 {
            cv.rrect(R { l: a.round() as i32, t: by, r: b.round() as i32, b: by + line_h }, th / 2.0, col, alpha);
        }
    };
    rr(l, l + tw, track, sl.ul.max(e).min(1.0));
    if e < 0.02 {
        return;
    }
    let hi = c(255, 255, 255);
    if state == TBPF_INDETERMINATE {
        // no amount known: a white piece sweeps across
        let seg = tw * 0.3;
        let ph = ((now % 1100.0) / 1100.0) as f32;
        let x0 = l - seg + ph * (tw + seg);
        rr(x0.max(l), (x0 + seg).min(l + tw), hi, e);
        return;
    }
    let fill = match state {
        TBPF_ERROR => c(235, 95, 85),
        TBPF_PAUSED => c(235, 195, 90),
        _ => c(235, 235, 235),
    };
    let fw = (tw * val.clamp(0.0, 1.0)).max(th);
    let end = l + tw;
    if state == TBPF_NORMAL && end - (l + fw) > 4.0 * s {
        // the pulse: a light wash that grows out of the fill into the grey and fades as it goes.
        // It starts at the bar's own left end, under the fill, so only its front edge shows
        let ph = ((now % 1100.0) / 1100.0) as f32;
        let from = l + fw;
        let go = ph * ph * (3.0 - 2.0 * ph) * 0.6 + ph * 0.4;
        let front = from + go * (end - from);
        let fade = (1.0 - ph).powf(1.4);
        rr(l, front.min(end), hi, e * fade * 0.55);
    }
    rr(l, l + fw, fill, e);
}

/// Where the launch-loading dot is now, as a fraction of the underline's width from its centre
/// (-0.5 .. 0.5): back and forth, easing at both ends.
fn launch_dot_x(now: f64) -> f32 {
    let ph = ((now % 720.0) / 720.0) as f32;
    let tri = if ph < 0.5 { ph * 2.0 } else { 2.0 - ph * 2.0 };
    tri * tri * (3.0 - 2.0 * tri) - 0.5
}

// ============================================================================
//  Files dragged over the bar: the app under them comes forward (after a moment) so the file
//  can be dropped into it; dropped on a pinned app that isn't open, the file opens with it.
// ============================================================================
use windows::Win32::System::Com::{IDataObject, DVASPECT_CONTENT, FORMATETC, TYMED_HGLOBAL};
use windows::Win32::System::Ole::{IDropTarget, IDropTarget_Impl, RegisterDragDrop, ReleaseStgMedium, RevokeDragDrop, DROPEFFECT, DROPEFFECT_COPY, DROPEFFECT_NONE};
use windows::Win32::System::SystemServices::MODIFIERKEYS_FLAGS;
use windows::Win32::UI::Shell::{DragQueryFileW, HDROP};

const TIMER_DRAG: usize = 0x4452;
const DRAG_FORWARD_MS: f64 = 500.0;

#[windows::core::implement(IDropTarget)]
struct BarDrop {
    hwnd: isize,
}

thread_local! {
    // (bar, cell under the file, since when, its window already brought forward)
    static DRAG_AT: Cell<Option<(isize, Hit, f64, bool)>> = const { Cell::new(None) };
}

impl IDropTarget_Impl for BarDrop_Impl {
    fn DragEnter(&self, _d: windows::core::Ref<IDataObject>, _k: MODIFIERKEYS_FLAGS, pt: &POINTL, eff: *mut DROPEFFECT) -> windows::core::Result<()> {
        unsafe { drag_over(HWND(self.hwnd as *mut c_void), pt, eff) };
        Ok(())
    }
    fn DragOver(&self, _k: MODIFIERKEYS_FLAGS, pt: &POINTL, eff: *mut DROPEFFECT) -> windows::core::Result<()> {
        unsafe { drag_over(HWND(self.hwnd as *mut c_void), pt, eff) };
        Ok(())
    }
    fn DragLeave(&self) -> windows::core::Result<()> {
        unsafe { drag_end(HWND(self.hwnd as *mut c_void)) };
        Ok(())
    }
    fn Drop(&self, d: windows::core::Ref<IDataObject>, _k: MODIFIERKEYS_FLAGS, pt: &POINTL, eff: *mut DROPEFFECT) -> windows::core::Result<()> {
        unsafe {
            let hwnd = HWND(self.hwnd as *mut c_void);
            let mut effect = DROPEFFECT_NONE;
            if let Some(Hit::Pin(i)) = drag_hit(hwnd, pt) {
                let exe = SH.with(|s| s.try_borrow().ok().and_then(|b| b.as_ref().and_then(|sh| sh.pins.get(i).cloned())));
                if let (Ok(obj), Some(exe)) = (d.ok(), exe) {
                    let files = dropped_files(obj);
                    if !files.is_empty() {
                        let args = files.iter().map(|f| format!("\"{f}\"")).collect::<Vec<_>>().join(" ");
                        crate::open::open(&exe, &args);
                        mark_launching(&exe);
                        effect = DROPEFFECT_COPY;
                    }
                }
            }
            if !eff.is_null() {
                *eff = effect;
            }
            drag_end(hwnd);
        }
        Ok(())
    }
}

unsafe fn drag_hit(hwnd: HWND, pt: &POINTL) -> Option<Hit> {
    let mut p = POINT { x: pt.x, y: pt.y };
    let _ = ScreenToClient(hwnd, &mut p);
    with_bar(hwnd, |bar, sh, cell| {
        let lay = layout(bar, sh, cell);
        hit_test(&lay, sh, p.x, p.y)
    })
}

unsafe fn drag_over(hwnd: HWND, pt: &POINTL, eff: *mut DROPEFFECT) {
    let h = drag_hit(hwnd, pt).unwrap_or(Hit::None);
    let key = hwnd.0 as isize;
    let now = now_ms();
    let state = match DRAG_AT.with(|d| d.get()) {
        Some(s) if s.0 == key && s.1 == h => s,
        _ => (key, h, now, false),
    };
    DRAG_AT.with(|d| d.set(Some(state)));
    // the hover highlight follows the file
    let hov = if matches!(h, Hit::Win(_) | Hit::Pin(_) | Hit::Launch(_)) { Some(h) } else { None };
    let changed = with_bar_only(hwnd, |bar| {
        let c = bar.hover != hov;
        bar.hover = hov;
        c
    })
    .unwrap_or(false);
    if changed {
        hide_tip();
        let _ = InvalidateRect(Some(hwnd), None, false);
        kick();
    }
    SetTimer(Some(hwnd), TIMER_DRAG, 60, Some(drag_timer));
    if !eff.is_null() {
        *eff = if matches!(h, Hit::Pin(_)) { DROPEFFECT_COPY } else { DROPEFFECT_NONE };
    }
}

unsafe extern "system" fn drag_timer(hwnd: HWND, _m: u32, _id: usize, _t: u32) {
    let Some((b, h, t0, done)) = DRAG_AT.with(|d| d.get()) else {
        let _ = KillTimer(Some(hwnd), TIMER_DRAG);
        return;
    };
    if let Hit::Win(w) = h {
        if !done && now_ms() - t0 >= DRAG_FORWARD_MS {
            DRAG_AT.with(|d| d.set(Some((b, h, t0, true))));
            bring_forward(w);
        }
    }
}

unsafe fn drag_end(hwnd: HWND) {
    DRAG_AT.with(|d| d.set(None));
    let _ = KillTimer(Some(hwnd), TIMER_DRAG);
    with_bar_only(hwnd, |bar| bar.hover = None);
    let _ = InvalidateRect(Some(hwnd), None, false);
    kick();
}

/// Bring a window to the front even though AWM isn't the foreground app (during a drag the
/// app the file comes from is).
pub(crate) unsafe fn bring_forward(h: isize) {
    use windows::Win32::System::Threading::{AttachThreadInput, GetCurrentThreadId};
    let w = HWND(h as *mut c_void);
    if IsIconic(w).as_bool() {
        let _ = ShowWindow(w, SW_RESTORE);
    }
    if !SetForegroundWindow(w).as_bool() {
        let fg = GetForegroundWindow();
        let ft = GetWindowThreadProcessId(fg, None);
        let me = GetCurrentThreadId();
        let _ = AttachThreadInput(me, ft, true);
        let _ = BringWindowToTop(w);
        let _ = SetForegroundWindow(w);
        let _ = AttachThreadInput(me, ft, false);
    }
}

/// The paths of the files in a drag (CF_HDROP).
unsafe fn dropped_files(obj: &IDataObject) -> Vec<String> {
    let fmt = FORMATETC { cfFormat: 15, ptd: std::ptr::null_mut(), dwAspect: DVASPECT_CONTENT.0, lindex: -1, tymed: TYMED_HGLOBAL.0 as u32 };
    let Ok(mut med) = obj.GetData(&fmt) else { return Vec::new() };
    let drop = HDROP(med.u.hGlobal.0);
    let n = DragQueryFileW(drop, u32::MAX, None);
    let mut out = Vec::new();
    for i in 0..n {
        let len = DragQueryFileW(drop, i, None) as usize;
        let mut buf = vec![0u16; len + 1];
        DragQueryFileW(drop, i, Some(&mut buf));
        out.push(String::from_utf16_lossy(&buf[..len]));
    }
    ReleaseStgMedium(&mut med);
    out
}

// ============================================================================
//  Attention (an app flashing its taskbar button): the underline flashes red
// ============================================================================
const ATTN_RED: Col = c(235, 95, 85);
const ATTN_FLASH_MS: f64 = 500.0; // one flash: red in and back out
const ATTN_FLASHES: f64 = 5.0; // then it stays red until the app is opened
const ATTN_FADE_MS: f64 = 250.0;
const ATTN_SHRINK_MS: f64 = 380.0; // the last flash shrinking into the underline

unsafe extern "system" fn hook_proc(hwnd: HWND, msg: u32, wp: WPARAM, lp: LPARAM) -> LRESULT {
    let shell = SHELL_MSG.with(|m| m.get());
    if shell != 0 && msg == shell {
        let win = lp.0 as isize;
        match wp.0 as u32 {
            0x8006 => attention_on(win),         // HSHELL_FLASH
            4 | 0x8004 => attention_off(win),    // HSHELL_WINDOWACTIVATED / RUDEAPPACTIVATED
            2 => {
                ATTN.with(|a| a.borrow_mut().remove(&win)); // HSHELL_WINDOWDESTROYED
            }
            _ => {}
        }
        return LRESULT(0);
    }
    DefWindowProcW(hwnd, msg, wp, lp)
}

/// `win` asks for attention (it flashes many times: only the first one starts the sequence).
fn attention_on(win: isize) {
    if win == 0 || unsafe { current_fg() } == win {
        return;
    }
    let now = now_ms();
    let fresh = ATTN.with(|a| {
        let mut a = a.borrow_mut();
        match a.get(&win) {
            Some((_, None)) => false,
            _ => {
                a.insert(win, (now, None));
                true
            }
        }
    });
    if fresh {
        log(&format!("attention: {win:#x}"));
        kick();
    }
}

/// `win` was opened: its red fades back to the normal underline.
fn attention_off(win: isize) {
    let hit = ATTN.with(|a| match a.borrow_mut().get_mut(&win) {
        Some(x) if x.1.is_none() => {
            x.1 = Some(now_ms());
            true
        }
        _ => false,
    });
    if hit {
        kick();
    }
}

/// `win`'s attention look right now: (square, alpha, red). Flashes 1-4 are a red selector-sized
/// square fading in and out behind the icon (square 1); the 5th stays lit and shrinks into the
/// underline (square 1 -> 0) which turns red (red 0 -> 1) and stays so until the app is opened.
fn attention(win: isize, now: f64) -> (f32, f32, f32) {
    ATTN.with(|a| {
        let Some(&(t0, end)) = a.borrow().get(&win) else { return (0.0, 0.0, 0.0) };
        let t = now - t0;
        let last = ATTN_FLASH_MS * (ATTN_FLASHES - 0.5); // the 5th flash at its brightest
        let (sq, al, red) = if t < last {
            (1.0, 0.5 - 0.5 * (t / ATTN_FLASH_MS * std::f64::consts::TAU).cos(), 0.0)
        } else {
            let p = ((t - last) / ATTN_SHRINK_MS).clamp(0.0, 1.0);
            let p = p * p * (3.0 - 2.0 * p);
            (1.0 - p, if p < 1.0 { 1.0 } else { 0.0 }, p)
        };
        let fade = end.map(|e| 1.0 - ((now - e) / ATTN_FADE_MS).clamp(0.0, 1.0)).unwrap_or(1.0);
        (sq as f32, (al * fade) as f32, (red * fade) as f32)
    })
}

/// Whether some underline is still flashing or fading (the bar keeps animating); drops finished ones.
fn attention_busy(now: f64) -> bool {
    ATTN.with(|a| {
        let mut a = a.borrow_mut();
        a.retain(|h, x| {
            let alive = unsafe { IsWindow(Some(HWND(*h as *mut c_void))).as_bool() };
            alive && x.1.map(|e| now - e < ATTN_FADE_MS + 50.0).unwrap_or(true)
        });
        a.values().any(|x| x.1.is_some() || now - x.0 < ATTN_FLASH_MS * ATTN_FLASHES + ATTN_SHRINK_MS + 50.0)
    })
}

/// The README's pictures of the taskbar (see pictures.rs). Not checks: they only draw.
#[cfg(test)]
mod readme {
    use super::*;
    use crate::pictures::{self, S};

    const PANEL: i32 = 330; // everything here is in 96-dpi pixels, drawn S times as big
    const GAP: i32 = 20;
    const TRAY: [&str; 6] = ["tray cloud", "tray shield", "tray headset", "tray chat", "tray sync", "tray drop"];
    const VOLUME: f32 = 0.6;

    #[derive(Clone, Copy, PartialEq)]
    enum Is {
        Pinned,
        Open,
        Front,
        Minimised,
        Loading,
    }

    const APPS: [(&str, Is); 10] = [
        ("Files", Is::Open),
        ("Web Browser", Is::Front),
        ("Mail", Is::Open),
        ("Chat", Is::Open),
        ("Music Player", Is::Minimised),
        ("Code Editor", Is::Open),
        ("Downloads", Is::Loading),
        ("Photos", Is::Pinned),
        ("Notes", Is::Minimised),
        ("Star Courier", Is::Pinned),
    ];

    fn px(v: i32) -> i32 {
        (v as f64 * S) as i32
    }

    fn at(l: i32, t: i32, w: i32, h: i32) -> R {
        R { l: px(l), t: px(t), r: px(l + w), b: px(t + h) }
    }

    fn mid(r: R) -> i32 {
        ((r.t + r.b) as f64 / 2.0 / S) as i32
    }

    /// AWM's bar on the left, two columns wide and `h` high, with these apps: drawn by its own code.
    unsafe fn bar_with(apps: &[(&str, Is)], h: i32) -> (Bar, Shared) {
        let exe = |n: &str| format!("C:\\Demo\\{n}\\{n}.exe");
        let paths: Vec<String> = apps.iter().map(|a| exe(a.0)).collect();
        let mut sh = Shared::with_pins(&paths.iter().map(|p| p.as_str()).collect::<Vec<_>>());
        let mut icons = HashMap::new();
        for (name, is) in apps {
            let n = px(32);
            let icon = pictures::hicon(name, n);
            // (app_icon() goes by this PC's own scaling, which isn't S)
            let mut two = Back::new(n * 2, n);
            for row in two.px_mut().chunks_exact_mut(2 * n as usize) {
                row[n as usize..].fill(0xffffff);
            }
            pictures::put_icon(&two, icon, n / 2, n / 2, n);
            pictures::put_icon(&two, icon, n + n / 2, n / 2, n);
            let _ = GdiFlush();
            icons.insert(icon, AppIcon { size: n, small: None, shadow: icon_shadow(two.px(), n as usize) });
            two.free();
            sh.pin_icons.push(icon);
            if *is == Is::Pinned {
                continue;
            }
            let hwnd = pictures::window().0 as isize;
            let who = Who { path: exe(name), ..Who::default() };
            sh.entries.push(Entry { hwnd, title: name.to_string(), icon, icon_at: 0.0, minimized: *is == Is::Minimised, who, src: 0, own: false, gone: None });
            match is {
                Is::Front => sh.active = hwnd,
                Is::Loading => crate::progress::pretend(hwnd, 0.6),
                _ => {}
            }
        }
        sh.tray = TRAY
            .iter()
            .map(|n| TrayIcon { owner: 0, uid: 0, icon: pictures::hicon(n, px(16)), tip: String::new(), exe: String::new(), path: String::new(), overflow: false, system: false })
            .collect();
        sh.net = Net { wifi_up: true, signal: 80, ..Net::default() };
        sh.audio = Audio { has_out: true, vol: VOLUME, ..Audio::default() };
        sh.media = crate::media::Snap { active: true, playing: true, can_next: true, ..Default::default() };
        let cfg = BarCfg { mon: 0, id: 0, edge: Edge::Left, thick: 2 * 48, show: SHOW_DEFAULT };
        let mut bar = Bar {
            hwnd: pictures::window(),
            rect: R { l: 0, t: 0, r: px(cfg.thick), b: px(h) },
            cfg,
            scale: S,
            hover: None,
            press: None,
            mode: Mode::Idle,
            tracking: false,
            scroll: 0,
            last_dock_ms: 0.0,
            last_move_ms: 0.0,
            back: None,
            fonts: None,
            drag: None,
            hov: [0.0; 6],
            logo: 0.0,
            qs_drag: None,
            date_w: 0,
            qs_pos: HashMap::new(),
            anim: HashMap::new(),
            sel: Sel::default(),
            geom: (0, 0, 0, 0, Edge::Left),
            anim_t: 0.0,
        };
        for _ in 0..40 {
            paint(&mut bar, &sh, 48, &mut icons); // (until everything has slid into place)
            std::thread::sleep(std::time::Duration::from_millis(20));
        }
        let _ = GdiFlush();
        (bar, sh)
    }

    /// Two bars next to each other, each on a screen of its own with its name, and what to look at
    /// as (which of the two, how far down, what it says).
    unsafe fn side_by_side(file: &str, h: i32, bars: [(&Back, &str, &str); 2], notes: &[(usize, i32, String)]) {
        let left = |p: usize| p as i32 * (PANEL + GAP);
        let wide = |p: usize| (bars[p].0.w as f64 / S) as i32;
        let mut svg = String::new();
        for (p, (_, title, sub)) in bars.iter().enumerate() {
            svg += &pictures::dusk(left(p), 0, PANEL, h);
            let x = left(p) + wide(p) + 18;
            svg += &format!(r##"<text x="{x}" y="36" font-size="21" font-weight="600" fill="#fff">{title}</text><text x="{x}" y="56" font-size="13.5" fill="#cfd2ee">{sub}</text>"##);
        }
        for (p, y, s) in notes {
            let x = left(*p) + wide(*p);
            svg += &format!(r##"<path d="M{} {y}h14" stroke="#fff" stroke-width="1.5" stroke-opacity=".7"/><text x="{}" y="{}" font-size="13.5" fill="#fff">{s}</text>"##, x + 4, x + 25, y + 5);
        }
        let w = 2 * PANEL + GAP;
        let svg = format!(r#"<svg xmlns="http://www.w3.org/2000/svg" width="{w}" height="{h}" viewBox="0 0 {w} {h}" font-family="Segoe UI">{svg}</svg>"#);
        let mut out = Back::new(px(w), px(h));
        let all = R { l: 0, t: 0, r: out.w, b: out.h };
        pictures::lay(&out, &pictures::draw(&svg, out.w, out.h), out.w, (0, 0), all, 0.0);
        for (p, b) in bars.iter().enumerate() {
            pictures::lay(&out, &pictures::solid(b.0), b.0.w, (px(left(p)), 0), all, 0.0);
        }
        pictures::save(file, &out, &[0, 1].map(|p| at(left(p), 0, PANEL, h)), px(10) as f32);
        out.free();
    }

    #[test]
    #[ignore]
    fn readme_picture_of_small_quick_settings() {
        const H: i32 = 430;
        unsafe {
            pictures::segoe();
            let draw = |small: &[Qs]| {
                QS_SMALL.with(|s| *s.borrow_mut() = small.to_vec());
                let (bar, sh) = bar_with(&APPS[..5], H);
                let lay = layout(&bar, &sh, 48);
                (bar, lay)
            };
            let ((big, a), (small, b)) = (draw(&[]), draw(&QS_DEFAULT));
            let of = |lay: &Layout, h: Hit| mid(item_rect(lay, h).unwrap());
            // (each row of the app list holds two)
            let more = (b.lines_vis - a.lines_vis) * 2;
            assert!(more > 0);
            let tray = of(&b, Hit::Tray(0));
            let notes = [
                (0, of(&a, Hit::Ez), "Media, snipping, network, volume".to_string()),
                (1, (3 * 48 + tray - 12) / 2, format!("Room for {more} more apps")),
                (1, of(&b, Hit::Ez), "The same four in one row".to_string()),
            ];
            let bars = [(big.back.as_ref().unwrap(), "Normal", "quick settings"), (small.back.as_ref().unwrap(), "Small", "quick settings")];
            side_by_side("small", H, bars, &notes);
        }
    }

    #[test]
    #[ignore]
    fn readme_picture_of_the_taskbars() {
        const H: i32 = 720;
        unsafe {
            pictures::segoe();
            let (bar, sh) = bar_with(&APPS, H);
            let lay = layout(&bar, &sh, 48);

            // ---- the Windows 10 one, drawn after a real one: as wide as it is on the side by default,
            // buttons 48 high with icons of 24, the tray two wide
            let ww = 64;
            let win = Back::new(px(ww), px(H));
            let cv = win.canvas();
            cv.fill(at(0, 0, ww, H), c(16, 16, 16));
            let logo = |v: f32| v * 16.0 * S as f32 / 88.0;
            for pane in [
                [(0.0, 12.4), (36.0, 7.5), (36.0, 42.0), (0.0, 42.0)],
                [(40.0, 6.9), (88.0, 0.0), (88.0, 42.0), (40.0, 42.0)],
                [(0.0, 46.0), (36.0, 46.0), (36.0, 80.5), (0.0, 75.6)],
                [(40.0, 46.0), (88.0, 46.0), (88.0, 88.0), (40.0, 81.1)],
            ] {
                cv.poly(&pane.map(|(x, y)| (px(24) as f32 + logo(x), px(12) as f32 + logo(y))), c(255, 255, 255), 1.0);
            }
            let mut y = 40;
            for (name, is) in &APPS {
                let cell = at(0, y, ww, 48);
                match is {
                    Is::Front => cv.fill(cell, c(62, 62, 62)),
                    Is::Loading => cv.fill(at(0, y, ww * 6 / 10, 48), c(18, 104, 46)),
                    _ => {}
                }
                if *is != Is::Pinned {
                    let short = if *is == Is::Front { 0 } else { 5 };
                    cv.fill(at(0, y + short, 2, 48 - 2 * short), c(118, 185, 237));
                }
                pictures::put_icon(&win, pictures::hicon(name, px(24)), px(ww / 2), px(y + 24), px(24));
                y += 48;
            }
            let _ = GdiFlush();
            let foot = H - 5 - 40 - 38;
            let tray_top = foot - 4 * 24 - 4;
            let (tx, ty) = (|i: i32| px(ww / 2 - 12 + i % 2 * 24), |i: i32| px(tray_top + 12 + i / 2 * 24));
            for (i, n) in TRAY.iter().enumerate() {
                pictures::put_icon(&win, pictures::hicon(n, px(16)), tx(i as i32), ty(i as i32), px(16));
            }
            let _ = GdiFlush();
            let white = c(255, 255, 255);
            cv.wifi(tx(6) as f32, ty(6) as f32, px(14) as f32, 3, white, c(88, 88, 88), false);
            cv.speaker(tx(7) as f32, ty(7) as f32, px(17) as f32, VOLUME, false, white);
            let t = GetLocalTime();
            let small = make_font(px(12), 400);
            for (i, s) in [format!("{}:{:02}", t.wHour, t.wMinute), format!("{:02}/{:02}/{}", t.wDay, t.wMonth, t.wYear)].iter().enumerate() {
                text(win.dc, small, s, at(0, foot + 3 + i as i32 * 16, ww, 16), white, DT_CENTER | DT_VCENTER | DT_SINGLELINE);
            }
            let _ = GdiFlush();
            // (the notifications button, and the strip that shows the desktop)
            let (l, tp) = (px(ww / 2) as f32, px(H - 5 - 20) as f32);
            let k = S as f32;
            let note = [(-7.5, -6.5), (7.5, -6.5), (7.5, 4.5), (2.5, 4.5), (-1.5, 8.0), (-1.5, 4.5), (-7.5, 4.5), (-7.5, -6.5)].map(|(x, y)| (l + x * k, tp + y * k));
            for w in note.windows(2) {
                cv.line(w[0].0, w[0].1, w[1].0, w[1].1, 1.2 * k, white, 1.0);
            }
            cv.fill(R { b: px(H - 5) + 1, ..at(0, H - 5, ww, 1) }, c(70, 70, 70));

            // ---- side by side, with what to look at
            let row = |n: usize| mid(lay.items[n].0);
            let of = |want: Hit| item_rect(&lay, want).map(mid).unwrap();
            let loading = sh.entries.iter().find(|e| e.title == "Downloads").unwrap().hwnd;
            let notes = [
                (0, 40 + 48 + 24, "One column of small icons"),
                (0, tray_top + 48, "Network and volume among the rest"),
                (0, foot + 19, "A small clock"),
                (1, row(3) + 24, "Two columns, bigger icons"),
                (1, of(Hit::Win(loading)) + 19, "Downloads fill up under the icon"),
                (1, (row(10) + 24 + of(Hit::Tray(0)) - 12) / 2, "Room for more apps"),
                (1, of(Hit::Tray(0)) + 12, "Tray icons"),
                (1, of(Hit::MediaPlay), "Pause and skip your music"),
                (1, of(Hit::Ez), "Snip and edit images"),
                (1, of(Hit::Wifi), "Network and volume"),
                (1, mid(lay.clock), "A big clock"),
            ]
            .map(|(p, y, s)| (p, y, s.to_string()));
            let bars = [(&win, "Windows 10", "as wide as it is by default"), (bar.back.as_ref().unwrap(), "AWM", "two columns wide")];
            side_by_side("taskbar", H, bars, &notes);
        }
    }
}
