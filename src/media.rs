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
use windows::Win32::Graphics::Imaging::*;
use windows::Win32::System::Com::*;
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
    /// changes whenever a new cover arrives
    pub cover_ver: u32,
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
}

const COVER: i32 = 96;

static STATE: Mutex<Option<Full>> = Mutex::new(None);
static TX: OnceLock<Mutex<Sender<Cmd>>> = OnceLock::new();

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

/// Sends a command to the media thread. Play/pause flips the shown state straight away.
pub fn send(c: Cmd) {
    if let Cmd::Toggle = c {
        if let Ok(mut g) = STATE.lock() {
            if let Some(f) = g.as_mut() {
                f.pos_s += if f.snap.playing { (now_ms() - f.at_ms) / 1000.0 } else { 0.0 };
                f.at_ms = now_ms();
                f.snap.playing = !f.snap.playing;
            }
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
    if let Some(tx) = TX.get() {
        if let Ok(tx) = tx.lock() {
            let _ = tx.send(c);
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
    let (tx, rx) = channel::<Cmd>();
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
            if let Ok(cmd) = rx.recv_timeout(Duration::from_millis(400)) {
                if let Ok(s) = mgr.GetCurrentSession() {
                    let r = match cmd {
                        Cmd::Toggle => s.TryTogglePlayPauseAsync().and_then(|o| o.join()),
                        Cmd::Next => s.TrySkipNextAsync().and_then(|o| o.join()),
                        Cmd::Prev => s.TrySkipPreviousAsync().and_then(|o| o.join()),
                        Cmd::Seek(sec) => s.TryChangePlaybackPositionAsync((sec * 1e7) as i64).and_then(|o| o.join()),
                    };
                    if let Err(e) = r {
                        log(&format!("media: command failed: {e}"));
                    }
                }
                std::thread::sleep(Duration::from_millis(120)); // let the player update its state
            }
            poll(&mgr, &mut key, &mut cover_tries, &mut ver);
        }
    });
}

unsafe fn poll(mgr: &Manager, key: &mut String, cover_tries: &mut u32, ver: &mut u32) {
    let Ok(s) = mgr.GetCurrentSession() else {
        if let Ok(mut g) = STATE.lock() {
            *g = None;
        }
        key.clear();
        return;
    };
    let app = s.SourceAppUserModelId().map(|h| h.to_string_lossy()).unwrap_or_default();
    let props = s.TryGetMediaPropertiesAsync().and_then(|o| o.join()).ok();
    let title = props.as_ref().and_then(|p| p.Title().ok()).map(|h| h.to_string_lossy()).unwrap_or_default();
    let artist = props.as_ref().and_then(|p| p.Artist().ok()).map(|h| h.to_string_lossy()).unwrap_or_default();
    let pb = s.GetPlaybackInfo().ok();
    let playing = pb.as_ref().and_then(|p| p.PlaybackStatus().ok()) == Some(Status::Playing);
    let ctl = pb.as_ref().and_then(|p| p.Controls().ok());
    let can_next = ctl.as_ref().and_then(|c| c.IsNextEnabled().ok()).unwrap_or(false);
    let can_prev = ctl.as_ref().and_then(|c| c.IsPreviousEnabled().ok()).unwrap_or(false);
    let (pos, end) = timeline(&s, playing);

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
            snap: Snap { active: true, playing, title, artist, app: app_label(&app), can_prev, can_next, cover_ver: *ver },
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
    let h = s * 0.42;
    cv.poly(&[(cx - h * 0.62, cy - h), (cx + h * 0.95, cy), (cx - h * 0.62, cy + h)], col, 1.0);
}

pub fn glyph_pause(cv: &Canvas, cx: f32, cy: f32, s: f32, col: Col) {
    let (bw, bh, gap) = (s * 0.2, s * 0.78, s * 0.14);
    for l in [cx - gap / 2.0 - bw, cx + gap / 2.0] {
        cv.rrect(R { l: l.round() as i32, t: (cy - bh / 2.0).round() as i32, r: (l + bw).round() as i32, b: (cy + bh / 2.0).round() as i32 }, s * 0.05, col, 1.0);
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

/// A music note, for when there is no cover.
pub fn glyph_note(cv: &Canvas, cx: f32, cy: f32, s: f32, col: Col) {
    let r = s * 0.16;
    let (hx, hy) = (cx - s * 0.1, cy + s * 0.22);
    cv.disc(hx, hy, r, col, 1.0);
    let sx = hx + r - s * 0.04;
    cv.line(sx, hy, sx, cy - s * 0.34, s * 0.08, col, 1.0);
    cv.line(sx, cy - s * 0.34, sx + s * 0.22, cy - s * 0.2, s * 0.08, col, 1.0);
}
