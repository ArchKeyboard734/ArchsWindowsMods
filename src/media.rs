//! "Now playing": the media session Windows exposes for Spotify, browsers, media players and so
//! on (System Media Transport Controls). A background thread polls the current session and runs
//! the play/pause/skip/seek commands; the taskbar and its popup read snapshots from here.
use std::cell::RefCell;
use std::collections::HashMap;
use std::sync::mpsc::{channel, Sender};
use std::sync::{Arc, Mutex, OnceLock};
use std::time::Duration;

use windows::Media::Control::{
    GlobalSystemMediaTransportControlsSession as Session, GlobalSystemMediaTransportControlsSessionManager as Manager,
    GlobalSystemMediaTransportControlsSessionPlaybackStatus as Status,
};
use windows::Media::MediaPlaybackAutoRepeatMode as RepeatMode;
use windows::Win32::Foundation::{HWND, LPARAM};
use windows::Win32::Graphics::Imaging::*;
use windows::Win32::System::Com::*;
use windows::Win32::UI::WindowsAndMessaging::EnumWindows;
use windows::core::BOOL;
use windows::Win32::System::SystemInformation::GetSystemTimeAsFileTime;
use windows::Win32::System::WinRT::CreateStreamOverRandomAccessStream;

use crate::canvas::*;
use crate::util::*;

/// What the bar needs to know (cheap to copy and compare every tick).
#[derive(Clone, Default, PartialEq)]
pub struct Snap {
    pub active: bool,
    pub playing: bool,
    pub title: String,
    pub artist: String,
    pub app: String,
    pub can_prev: bool,
    pub can_next: bool,
    /// the player lets shuffle / repeat be switched from outside (Spotify does)
    pub can_shuffle: bool,
    pub can_repeat: bool,
    pub shuffle: bool,
    /// 0 off, 1 the current track, 2 the whole list
    pub repeat: u8,
    /// the player's app id as Windows gives it ("Spotify.exe", or a Store app's id)
    pub app_id: String,
    /// changes whenever a new cover arrives
    pub cover_ver: u32,
}

/// One app that has media: there can be several at once, each with controls of its own.
#[derive(Clone, Default, PartialEq)]
pub struct Player {
    /// as Windows gives it ("Spotify.exe", "brave.exe", or a Store app's id)
    pub app_id: String,
    pub playing: bool,
    pub can_prev: bool,
    pub can_next: bool,
}

struct Full {
    snap: Snap,
    cover: Option<Arc<Vec<u32>>>, // COVER x COVER premultiplied BGRA
    pos_s: f64,
    end_s: f64,
    at_ms: f64, // now_ms() when pos_s was sampled
}

pub enum Cmd {
    Toggle,
    Next,
    Prev,
    Seek(f64), // seconds
    Shuffle(bool),
    Repeat(u8), // 0 off, 1 track, 2 list
}

const COVER: i32 = 96;
/// After a play/pause, shuffle or repeat click, the shown state keeps the user's choice this
/// long, even if a poll still reads the player's old state (it takes the player a moment to
/// switch; without this play/pause flickered pause-play-pause).
const HOLD_MS: f64 = 1500.0;

static STATE: Mutex<Option<Full>> = Mutex::new(None);
static PLAYERS: Mutex<Vec<Player>> = Mutex::new(Vec::new());
/// Commands, and the app they are for (empty: the current one).
static TX: OnceLock<Mutex<Sender<(String, Cmd)>>> = OnceLock::new();
// (until, value) of the last play/pause (for each app), shuffle and repeat click
static PLAY_HOLD: Mutex<Vec<(String, Mutex<Option<(f64, bool)>>)>> = Mutex::new(Vec::new());
static SHUF_HOLD: Mutex<Option<(f64, bool)>> = Mutex::new(None);
static REP_HOLD: Mutex<Option<(f64, u8)>> = Mutex::new(None);

/// The value to show: the user's recent choice while it holds, else what the player reports.
/// The hold ends early once the player agrees.
fn held<T: Copy + PartialEq>(hold: &Mutex<Option<(f64, T)>>, reported: T) -> T {
    let Ok(mut g) = hold.lock() else { return reported };
    match *g {
        Some((until, v)) if now_ms() < until && v != reported => v,
        _ => {
            *g = None;
            reported
        }
    }
}

/// The same for whether `app` plays.
fn held_play(app: &str, reported: bool) -> bool {
    let Ok(g) = PLAY_HOLD.lock() else { return reported };
    g.iter().find(|h| h.0 == app).map_or(reported, |h| held(&h.1, reported))
}

fn hold_play(app: &str, playing: bool) {
    if let Ok(mut g) = PLAY_HOLD.lock() {
        g.retain(|h| h.0 != app);
        g.push((app.to_string(), Mutex::new(Some((now_ms() + HOLD_MS, playing)))));
    }
}

/// Whether the app Windows calls `id` in its media controls is the program `exe`, or one of its
/// windows' app ids.
fn owns(id: &str, exe: &str, ids: &[String]) -> bool {
    if id.is_empty() {
        return false;
    }
    if ids.iter().any(|x| x.eq_ignore_ascii_case(id)) {
        return true;
    }
    let file = |p: &str| p.rsplit(['\\', '/']).next().unwrap_or("").to_ascii_lowercase();
    let (name, exe) = (file(id), file(exe));
    let Some(stem) = exe.strip_suffix(".exe").filter(|s| !s.is_empty()) else { return false };
    if id.contains('!') {
        return false; // a Store app: only by its id
    }
    if name.ends_with(".exe") {
        return name == exe;
    }
    // "Chrome", "MSEdge", "Brave.UserData.Profile1"
    if name.split('.').next() == Some(stem) {
        return true;
    }
    // Firefox and its relatives go by a number made from where they are installed
    name.len() > 8 && name.chars().all(|c| c.is_ascii_hexdigit()) && ["firefox", "zen", "librewolf", "waterfox", "floorp"].contains(&stem)
}

/// The app id under which a program (its exe and app ids) has media now, playing or paused.
pub fn player_of(exe: &str, ids: &[String]) -> Option<String> {
    PLAYERS.lock().ok()?.iter().find(|p| owns(&p.app_id, exe, ids)).map(|p| p.app_id.clone())
}

pub fn player(app_id: &str) -> Option<Player> {
    PLAYERS.lock().ok()?.iter().find(|p| p.app_id == app_id).cloned()
}

/// The next repeat setting, in Spotify's order: off, the whole list, this track, off.
pub fn next_repeat(r: u8) -> u8 {
    match r {
        0 => 2,
        2 => 1,
        _ => 0,
    }
}

pub fn snap() -> Snap {
    STATE.lock().ok().and_then(|g| g.as_ref().map(|f| f.snap.clone())).unwrap_or_default()
}

pub fn cover() -> Option<Arc<Vec<u32>>> {
    STATE.lock().ok().and_then(|g| g.as_ref().and_then(|f| f.cover.clone()))
}

/// (position, length) in seconds, the position running on between polls while playing.
pub fn position() -> (f64, f64) {
    STATE
        .lock()
        .ok()
        .and_then(|g| {
            g.as_ref().map(|f| {
                let run = if f.snap.playing { (now_ms() - f.at_ms) / 1000.0 } else { 0.0 };
                let p = f.pos_s + run;
                (if f.end_s > 0.0 { p.min(f.end_s) } else { p }.max(0.0), f.end_s)
            })
        })
        .unwrap_or((0.0, 0.0))
}

/// Sends a command for the current player to the media thread. Play/pause flips the shown state
/// straight away.
pub fn send(c: Cmd) {
    let app = snap().app_id;
    send_to(&app, c);
}

/// The same for the app `app`.
pub fn send_to(app: &str, c: Cmd) {
    if let Cmd::Toggle = c {
        let mut now = None;
        if let Some(p) = PLAYERS.lock().ok().as_mut().and_then(|g| g.iter_mut().find(|p| p.app_id == app)) {
            p.playing = !p.playing;
            now = Some(p.playing);
        }
        if let Ok(mut g) = STATE.lock() {
            if let Some(f) = g.as_mut().filter(|f| f.snap.app_id == app) {
                f.pos_s += if f.snap.playing { (now_ms() - f.at_ms) / 1000.0 } else { 0.0 };
                f.at_ms = now_ms();
                f.snap.playing = now.unwrap_or(!f.snap.playing);
                now = Some(f.snap.playing);
            }
        }
        if let Some(playing) = now {
            hold_play(app, playing);
        }
    }
    if let Cmd::Seek(s) = c {
        if let Ok(mut g) = STATE.lock() {
            if let Some(f) = g.as_mut() {
                f.pos_s = s;
                f.at_ms = now_ms();
            }
        }
    }
    // shuffle / repeat show the new state at once (and keep it while the player catches up)
    if let Cmd::Shuffle(on) = c {
        if let Ok(mut h) = SHUF_HOLD.lock() {
            *h = Some((now_ms() + HOLD_MS, on));
        }
        if let Ok(mut g) = STATE.lock() {
            if let Some(f) = g.as_mut() {
                f.snap.shuffle = on;
            }
        }
    }
    if let Cmd::Repeat(r) = c {
        if let Ok(mut h) = REP_HOLD.lock() {
            *h = Some((now_ms() + HOLD_MS, r));
        }
        if let Ok(mut g) = STATE.lock() {
            if let Some(f) = g.as_mut() {
                f.snap.repeat = r;
            }
        }
    }
    if let Some(tx) = TX.get() {
        if let Ok(tx) = tx.lock() {
            let _ = tx.send((app.to_string(), c));
        }
    }
}

/// Bring the player to the front (a click on its cover or title): its window, restored if it
/// is minimised. With no window (Spotify closed to its tray icon) Windows is asked to open it.
pub fn open_player() {
    let id = snap().app_id;
    if id.is_empty() {
        return;
    }
    // the program: "Spotify.exe" as is; a Store app or a short id ("Chrome") by its name
    let last = id.rsplit('\\').next().unwrap_or(&id).to_ascii_lowercase();
    let exe = if last.ends_with(".exe") { last } else { app_label(&id).to_ascii_lowercase() + ".exe" };
    struct Find {
        exe: String,
        found: isize,
    }
    unsafe extern "system" fn each(h: HWND, lp: LPARAM) -> BOOL {
        let f = &mut *(lp.0 as *mut Find);
        if crate::taskbar::is_task_window(h) && crate::traymirror::exe_name(h).1 == f.exe {
            f.found = h.0 as isize;
            return BOOL(0); // found: stop
        }
        BOOL(1)
    }
    let mut f = Find { exe, found: 0 };
    unsafe {
        let _ = EnumWindows(Some(each), LPARAM(&mut f as *mut _ as isize));
        if f.found != 0 {
            crate::taskbar::bring_forward(f.found);
        } else if f.exe == "spotify.exe" {
            crate::sysinfo::open_uri("spotify:");
        } else if id.contains('!') {
            crate::sysinfo::open_uri(&format!("shell:AppsFolder\\{id}"));
        }
    }
}

pub fn fmt_time(s: f64) -> String {
    let s = s.max(0.0) as u64;
    if s >= 3600 {
        format!("{}:{:02}:{:02}", s / 3600, (s / 60) % 60, s % 60)
    } else {
        format!("{}:{:02}", s / 60, s % 60)
    }
}

/// A readable name for the app that owns the session ("Spotify.exe" -> "Spotify").
fn app_label(id: &str) -> String {
    let id = id.rsplit('!').next().unwrap_or(id);
    let id = id.rsplit('\\').next().unwrap_or(id);
    let id = id.strip_suffix(".exe").or_else(|| id.strip_suffix(".EXE")).unwrap_or(id);
    let id = id.rsplit('.').next().unwrap_or(id);
    let mut c = id.chars();
    match c.next() {
        Some(f) if id.chars().all(|x| x.is_ascii_hexdigit()) && id.len() > 8 => {
            let _ = f;
            "Browser".to_string()
        }
        Some(f) => f.to_uppercase().collect::<String>() + c.as_str(),
        None => String::new(),
    }
}

// ============================================================================
//  The media thread
// ============================================================================
pub fn start() {
    let (tx, rx) = channel::<(String, Cmd)>();
    let _ = TX.set(Mutex::new(tx));
    std::thread::spawn(move || unsafe {
        let _ = CoInitializeEx(None, COINIT_MULTITHREADED);
        let mgr = loop {
            match Manager::RequestAsync().and_then(|op| op.join()) {
                Ok(m) => break m,
                Err(e) => {
                    log(&format!("media: no session manager ({e}), retrying"));
                    std::thread::sleep(Duration::from_secs(10));
                }
            }
        };
        let mut key = String::new();
        let mut cover_tries = 0u32;
        let mut ver = 0u32;
        loop {
            if let Ok((app, cmd)) = rx.recv_timeout(Duration::from_millis(400)) {
                let of_app = sessions(&mgr).into_iter().find(|s| app_id(s) == app);
                if let Some(s) = of_app.or_else(|| mgr.GetCurrentSession().ok().filter(|_| app.is_empty())) {
                    let r = match cmd {
                        Cmd::Toggle => s.TryTogglePlayPauseAsync().and_then(|o| o.join()),
                        Cmd::Next => s.TrySkipNextAsync().and_then(|o| o.join()),
                        Cmd::Prev => s.TrySkipPreviousAsync().and_then(|o| o.join()),
                        Cmd::Seek(sec) => s.TryChangePlaybackPositionAsync((sec * 1e7) as i64).and_then(|o| o.join()),
                        Cmd::Shuffle(on) => s.TryChangeShuffleActiveAsync(on).and_then(|o| o.join()),
                        Cmd::Repeat(r) => s
                            .TryChangeAutoRepeatModeAsync(match r {
                                1 => RepeatMode::Track,
                                2 => RepeatMode::List,
                                _ => RepeatMode::None,
                            })
                            .and_then(|o| o.join()),
                    };
                    if let Err(e) = r {
                        log(&format!("media: command failed: {e}"));
                    }
                }
                std::thread::sleep(Duration::from_millis(120)); // let the player update its state
            }
            poll_players(&mgr);
            poll(&mgr, &mut key, &mut cover_tries, &mut ver);
        }
    });
}

fn sessions(mgr: &Manager) -> Vec<Session> {
    mgr.GetSessions().map(|v| v.into_iter().collect()).unwrap_or_default()
}

fn app_id(s: &Session) -> String {
    s.SourceAppUserModelId().map(|h| h.to_string_lossy()).unwrap_or_default()
}

fn poll_players(mgr: &Manager) {
    let mut now: Vec<Player> = Vec::new();
    for s in sessions(mgr) {
        let app_id = app_id(&s);
        let Ok(pb) = s.GetPlaybackInfo() else { continue };
        let status = pb.PlaybackStatus().unwrap_or(Status::Closed);
        if app_id.is_empty() || matches!(status, Status::Closed | Status::Stopped) {
            continue;
        }
        let ctl = pb.Controls().ok();
        let p = Player {
            playing: held_play(&app_id, status == Status::Playing),
            can_prev: ctl.as_ref().and_then(|c| c.IsPreviousEnabled().ok()).unwrap_or(false),
            can_next: ctl.as_ref().and_then(|c| c.IsNextEnabled().ok()).unwrap_or(false),
            app_id,
        };
        // (one app can have two: the one that plays counts)
        match now.iter_mut().find(|q| q.app_id == p.app_id) {
            Some(q) if p.playing && !q.playing => *q = p,
            Some(_) => {}
            None => now.push(p),
        }
    }
    if let Ok(mut g) = PLAYERS.lock() {
        *g = now;
    }
}

unsafe fn poll(mgr: &Manager, key: &mut String, cover_tries: &mut u32, ver: &mut u32) {
    let Ok(s) = mgr.GetCurrentSession() else {
        if let Ok(mut g) = STATE.lock() {
            *g = None;
        }
        key.clear();
        return;
    };
    let app = app_id(&s);
    let props = s.TryGetMediaPropertiesAsync().and_then(|o| o.join()).ok();
    let title = props.as_ref().and_then(|p| p.Title().ok()).map(|h| h.to_string_lossy()).unwrap_or_default();
    let artist = props.as_ref().and_then(|p| p.Artist().ok()).map(|h| h.to_string_lossy()).unwrap_or_default();
    let pb = s.GetPlaybackInfo().ok();
    let playing = pb.as_ref().and_then(|p| p.PlaybackStatus().ok()) == Some(Status::Playing);
    let ctl = pb.as_ref().and_then(|p| p.Controls().ok());
    let can_next = ctl.as_ref().and_then(|c| c.IsNextEnabled().ok()).unwrap_or(false);
    let can_prev = ctl.as_ref().and_then(|c| c.IsPreviousEnabled().ok()).unwrap_or(false);
    let can_shuffle = ctl.as_ref().and_then(|c| c.IsShuffleEnabled().ok()).unwrap_or(false);
    let can_repeat = ctl.as_ref().and_then(|c| c.IsRepeatEnabled().ok()).unwrap_or(false);
    let shuffle = pb.as_ref().and_then(|p| p.IsShuffleActive().ok()).and_then(|r| r.Value().ok()).unwrap_or(false);
    let repeat = match pb.as_ref().and_then(|p| p.AutoRepeatMode().ok()).and_then(|r| r.Value().ok()) {
        Some(RepeatMode::Track) => 1,
        Some(RepeatMode::List) => 2,
        _ => 0,
    };
    let (shuffle, repeat) = (held(&SHUF_HOLD, shuffle), held(&REP_HOLD, repeat));
    let (pos, end) = timeline(&s, playing);
    let playing = held_play(&app, playing);

    let k = format!("{app}|{title}|{artist}");
    let new_track = k != *key;
    if new_track {
        *key = k;
        *cover_tries = 0;
    }
    // the cover often arrives a moment after the title, so keep asking for a few polls
    let mut new_cover = None;
    let have = !new_track && STATE.lock().ok().map(|g| g.as_ref().map(|f| f.cover.is_some()).unwrap_or(false)).unwrap_or(false);
    if !have && *cover_tries < 8 {
        *cover_tries += 1;
        if let Some(px) = props.as_ref().and_then(|p| load_cover(p)) {
            new_cover = Some(Arc::new(px));
            *cover_tries = 99;
        }
    }
    if let Ok(mut g) = STATE.lock() {
        let old_cover = if new_track { None } else { g.as_ref().and_then(|f| f.cover.clone()) };
        let cover = new_cover.clone().or(old_cover);
        if new_cover.is_some() || new_track {
            *ver = ver.wrapping_add(1);
        }
        *g = Some(Full {
            snap: Snap {
                active: true,
                playing,
                title,
                artist,
                app: app_label(&app),
                can_prev,
                can_next,
                can_shuffle,
                can_repeat,
                shuffle,
                repeat,
                app_id: app.clone(),
                cover_ver: *ver,
            },
            cover,
            pos_s: pos,
            end_s: end,
            at_ms: now_ms(),
        });
    }
}

/// Position and length in seconds; the position is brought up to now when the player only
/// reported it a while ago.
unsafe fn timeline(s: &Session, playing: bool) -> (f64, f64) {
    let Ok(tl) = s.GetTimelineProperties() else { return (0.0, 0.0) };
    let start = tl.StartTime().map(|t| t.duration).unwrap_or(0);
    let end = tl.EndTime().map(|t| t.duration).unwrap_or(0);
    let mut pos = tl.Position().map(|t| t.duration).unwrap_or(0) - start;
    if playing {
        if let Ok(at) = tl.LastUpdatedTime() {
            let ft = GetSystemTimeAsFileTime();
            let now = ((ft.dwHighDateTime as i64) << 32) | ft.dwLowDateTime as i64;
            let since = now - at.universal_time;
            if since > 0 && since < 10 * 3600 * 10_000_000 {
                pos += since;
            }
        }
    }
    let len = (end - start).max(0) as f64 / 1e7;
    let p = pos.max(0) as f64 / 1e7;
    (if len > 0.0 { p.min(len) } else { p }, len)
}

/// The cover art, centre-cropped to a square and scaled to COVER x COVER.
unsafe fn load_cover(p: &windows::Media::Control::GlobalSystemMediaTransportControlsSessionMediaProperties) -> Option<Vec<u32>> {
    let thumb = p.Thumbnail().ok()?;
    let stream = thumb.OpenReadAsync().and_then(|o| o.join()).ok()?;
    let istream: IStream = CreateStreamOverRandomAccessStream(&stream).ok()?;
    let f: IWICImagingFactory = CoCreateInstance(&CLSID_WICImagingFactory, None, CLSCTX_INPROC_SERVER).ok()?;
    let dec = f.CreateDecoderFromStream(&istream, std::ptr::null(), WICDecodeMetadataCacheOnDemand).ok()?;
    let frame = dec.GetFrame(0).ok()?;
    let (mut w, mut h) = (0u32, 0u32);
    frame.GetSize(&mut w, &mut h).ok()?;
    if w == 0 || h == 0 {
        return None;
    }
    let side = w.min(h);
    let clip = f.CreateBitmapClipper().ok()?;
    let rect = WICRect { X: ((w - side) / 2) as i32, Y: ((h - side) / 2) as i32, Width: side as i32, Height: side as i32 };
    clip.Initialize(&frame, &rect).ok()?;
    let sc = f.CreateBitmapScaler().ok()?;
    sc.Initialize(&clip, COVER as u32, COVER as u32, WICBitmapInterpolationModeFant).ok()?;
    let conv = f.CreateFormatConverter().ok()?;
    conv.Initialize(&sc, &GUID_WICPixelFormat32bppPBGRA, WICBitmapDitherTypeNone, None, 0.0, WICBitmapPaletteTypeCustom).ok()?;
    let mut buf = vec![0u32; (COVER * COVER) as usize];
    let bytes = std::slice::from_raw_parts_mut(buf.as_mut_ptr() as *mut u8, buf.len() * 4);
    conv.CopyPixels(std::ptr::null(), (COVER * 4) as u32, bytes).ok()?;
    Some(buf)
}

// ============================================================================
//  Drawing
// ============================================================================
/// Area-average the cover down to t x t, as straight ARGB.
fn resample(src: &[u32], t: i32) -> Vec<u32> {
    let n = COVER;
    let r = n as f32 / t as f32;
    let mut out = vec![0u32; (t * t) as usize];
    for dy in 0..t {
        let (y0, y1) = (dy as f32 * r, (dy + 1) as f32 * r);
        for dx in 0..t {
            let (x0, x1) = (dx as f32 * r, (dx + 1) as f32 * r);
            let (mut a, mut rr, mut g, mut b, mut ws) = (0f32, 0f32, 0f32, 0f32, 0f32);
            for sy in (y0.floor() as i32)..(y1.ceil() as i32).min(n) {
                let wy = (y1.min(sy as f32 + 1.0) - y0.max(sy as f32)).max(0.0);
                for sx in (x0.floor() as i32)..(x1.ceil() as i32).min(n) {
                    let w = wy * (x1.min(sx as f32 + 1.0) - x0.max(sx as f32)).max(0.0);
                    let px = src[(sy * n + sx) as usize];
                    a += w * (px >> 24) as f32;
                    rr += w * ((px >> 16) & 255) as f32;
                    g += w * ((px >> 8) & 255) as f32;
                    b += w * (px & 255) as f32;
                    ws += w;
                }
            }
            if ws <= 0.0 || a <= 0.0 {
                continue;
            }
            let alpha = a / ws;
            let un = |v: f32| ((v / ws) * 255.0 / alpha).round().clamp(0.0, 255.0) as u32;
            out[(dy * t + dx) as usize] = ((alpha.round().clamp(0.0, 255.0) as u32) << 24) | (un(rr) << 16) | (un(g) << 8) | un(b);
        }
    }
    out
}

thread_local! {
    static SCALED: RefCell<HashMap<(u32, i32), Vec<u32>>> = RefCell::new(HashMap::new());
}

/// Draws the cover as a t x t square with rounded corners at (x, y), faded to `alpha`.
pub fn draw_cover(cv: &Canvas, cover: &[u32], ver: u32, x: i32, y: i32, t: i32, rad: f32, alpha: f32) {
    if t <= 0 {
        return;
    }
    SCALED.with(|sc| {
        let mut sc = sc.borrow_mut();
        if !sc.contains_key(&(ver, t)) {
            if sc.len() > 8 {
                sc.clear();
            }
            sc.insert((ver, t), resample(cover, t));
        }
        let img = &sc[&(ver, t)];
        let h = t as f32 / 2.0;
        let rad = rad.min(h);
        for j in 0..t {
            for i in 0..t {
                let px = img[(j * t + i) as usize];
                let a = (px >> 24) as f32 / 255.0;
                if a <= 0.0 {
                    continue;
                }
                // rounded-corner coverage
                let qx = ((i as f32 + 0.5) - h).abs() - (h - rad);
                let qy = ((j as f32 + 0.5) - h).abs() - (h - rad);
                let d = (qx.max(0.0).powi(2) + qy.max(0.0).powi(2)).sqrt() + qx.max(qy).min(0.0) - rad;
                let cov = (0.5 - d).clamp(0.0, 1.0);
                if cov > 0.0 {
                    cv.blend(x + i, y + j, px & 0x00FF_FFFF, a * cov * alpha);
                }
            }
        }
    });
}

/// Play triangle centred on (cx, cy), `s` = overall size.
pub fn glyph_play(cv: &Canvas, cx: f32, cy: f32, s: f32, col: Col) {
    glyph_play_a(cv, cx, cy, s, col, 1.0);
}

/// The play triangle at opacity `a` (for cross-fading with pause).
pub fn glyph_play_a(cv: &Canvas, cx: f32, cy: f32, s: f32, col: Col, a: f32) {
    let h = s * 0.42;
    cv.poly(&[(cx - h * 0.62, cy - h), (cx + h * 0.95, cy), (cx - h * 0.62, cy + h)], col, a);
}

pub fn glyph_pause(cv: &Canvas, cx: f32, cy: f32, s: f32, col: Col) {
    glyph_pause_a(cv, cx, cy, s, col, 1.0);
}

/// The pause bars at opacity `a`.
pub fn glyph_pause_a(cv: &Canvas, cx: f32, cy: f32, s: f32, col: Col, a: f32) {
    let (bw, bh, gap) = (s * 0.2, s * 0.78, s * 0.14);
    for l in [cx - gap / 2.0 - bw, cx + gap / 2.0] {
        cv.rrect(R { l: l.round() as i32, t: (cy - bh / 2.0).round() as i32, r: (l + bw).round() as i32, b: (cy + bh / 2.0).round() as i32 }, s * 0.05, col, a);
    }
}

/// Skip to next (`dir` = 1) or previous (`dir` = -1): a triangle and a bar.
pub fn glyph_skip(cv: &Canvas, cx: f32, cy: f32, s: f32, dir: f32, col: Col) {
    let h = s * 0.36;
    let tip = cx + dir * h * 0.75;
    let back = cx - dir * h * 0.85;
    cv.poly(&[(back, cy - h), (tip, cy), (back, cy + h)], col, 1.0);
    let bw = s * 0.13;
    let bl = if dir > 0.0 { tip } else { tip - bw };
    cv.rrect(R { l: bl.round() as i32, t: (cy - h).round() as i32, r: (bl + bw).round() as i32, b: (cy + h).round() as i32 }, s * 0.04, col, 1.0);
}

/// Shuffle: two paths that cross, each ending in an arrowhead on the right.
pub fn glyph_shuffle(cv: &Canvas, cx: f32, cy: f32, s: f32, col: Col) {
    let (l, r) = (cx - s * 0.46, cx + s * 0.3);
    let (t, b) = (cy - s * 0.28, cy + s * 0.28);
    let w = s * 0.1;
    let (k0, k1) = (l + s * 0.2, r - s * 0.2);
    for (y0, y1) in [(b, t), (t, b)] {
        cv.line(l, y0, k0, y0, w, col, 1.0);
        cv.line(k0, y0, k1, y1, w, col, 1.0);
        cv.line(k1, y1, r, y1, w, col, 1.0);
        let a = s * 0.17;
        cv.poly(&[(r - a * 0.2, y1 - a), (r + a * 1.05, y1), (r - a * 0.2, y1 + a)], col, 1.0);
    }
}

/// Repeat: a loop with an arrowhead where it opens; `one` (0..1) fades in a small 1 inside it
/// (repeat this track).
pub fn glyph_repeat(cv: &Canvas, cx: f32, cy: f32, s: f32, one: f32, col: Col) {
    use std::f32::consts::PI;
    let rad = s * 0.38;
    let w = s * 0.1;
    let gap = 0.95; // radians left open at the top right
    let open = -PI / 4.0;
    cv.arc(cx, cy, rad, w, open + PI, PI - gap / 2.0, col, 1.0);
    // the arrowhead at the upper end of the opening, pointing on round the loop
    let e = open - gap / 2.0;
    let (px, py) = (cx + rad * e.cos(), cy + rad * e.sin());
    let (tx, ty) = (-e.sin(), e.cos()); // direction of travel
    let (nx, ny) = (e.cos(), e.sin());
    let a = s * 0.18;
    cv.poly(&[(px + nx * a, py + ny * a), (px + tx * a * 1.25, py + ty * a * 1.25), (px - nx * a, py - ny * a)], col, 1.0);
    if one > 0.0 {
        let h = s * 0.17;
        cv.line(cx + s * 0.02, cy - h, cx + s * 0.02, cy + h, s * 0.09, col, one);
        cv.line(cx + s * 0.02, cy - h, cx - s * 0.08, cy - h + s * 0.08, s * 0.08, col, one);
    }
}

/// A music note, for when there is no cover.
pub fn glyph_note(cv: &Canvas, cx: f32, cy: f32, s: f32, col: Col) {
    let r = s * 0.16;
    let (hx, hy) = (cx - s * 0.1, cy + s * 0.22);
    cv.disc(hx, hy, r, col, 1.0);
    let sx = hx + r - s * 0.04;
    cv.line(sx, hy, sx, cy - s * 0.34, s * 0.08, col, 1.0);
    cv.line(sx, cy - s * 0.34, sx + s * 0.22, cy - s * 0.2, s * 0.08, col, 1.0);
}

#[test]
fn media_belongs_to_the_program_that_plays_it() {
    let brave = r"C:\Program Files\BraveSoftware\Brave-Browser\Application\brave.exe";
    for id in ["brave.exe", "Brave", "Brave.UserData.Profile1", r"C:\x\BRAVE.EXE"] {
        assert!(owns(id, brave, &[]), "{id}");
    }
    for id in ["", "Chrome", "Spotify.exe", "Bravery", "308046B0AF4A39CB", "Some.App_x!Brave"] {
        assert!(!owns(id, brave, &[]), "{id}");
    }
    assert!(owns("SpotifyAB.Music_zp!Spotify", "", &["SpotifyAB.Music_zp!Spotify".into()]));
    assert!(owns("308046B0AF4A39CB", r"C:\Program Files\Mozilla Firefox\firefox.exe", &[]));
    assert!(!owns("Chrome", "", &[]) && !owns("", "", &[]));
}
