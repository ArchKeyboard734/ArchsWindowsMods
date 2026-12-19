//! The hover card: the title (and, for open windows, a live preview) shown when hovering
//! something on the taskbar. One window for all of them, so everything stays fluid: it flies
//! out from behind the bar, morphs (size, place, cross-faded text and preview) when the
//! pointer moves to something else, and flies back in when the pointer leaves.
use std::cell::RefCell;
use std::ffi::c_void;
use std::mem::zeroed;

use windows::core::w;
use windows::Win32::Foundation::*;
use windows::Win32::Graphics::Dwm::*;
use windows::Win32::Graphics::Gdi::*;
use windows::Win32::System::LibraryLoader::GetModuleHandleW;
use windows::Win32::UI::WindowsAndMessaging::*;

use crate::canvas::*;
use crate::popfx;
use crate::taskbar::Edge;
use crate::util::*;

const TIMER: usize = 0x4843;
const FLY_MS: f64 = 160.0;
const FLY_BACK_MS: f64 = 130.0;
const MORPH_MS: f64 = 45.0; // time constant of the size/place morph
const FADE_MS: f64 = 140.0;

const BORDER: Col = c(74, 74, 74);
const BG: Col = c(40, 40, 40);
const TEXT: Col = c(235, 235, 235);

struct Thumb {
    id: isize,
    src: isize,
    sw: i32,
    sh: i32,
}

struct Text {
    s: String,
    with_thumb: bool, // laid out as the title row of a preview (left), else centred
}

struct Card {
    hwnd: HWND,
    scale: f64,
    font: isize,
    edge: Edge,
    line: i32,
    // where it is going
    tgt: (f64, f64, f64, f64),
    // where it is now (morphing towards tgt)
    cur: (f64, f64, f64, f64),
    vis: f64, // 0 = behind the bar, 1 = out
    showing: bool,
    text: Text,
    old_text: Option<Text>,
    thumb: Option<Thumb>,
    old_thumb: Option<Thumb>,
    fade: f64, // cross-fade from the old text/preview to the new, 1 = done
    last: f64,
    ticking: bool,
    // the media card: the title plus previous / play-pause / next buttons. It takes clicks, and
    // stays while the pointer is on it (hiding waits a moment, so the pointer can cross the gap)
    media: bool,
    btns: Vec<(R, u8)>, // window coordinates; 0 previous, 1 play/pause, 2 next
    hot: Option<u8>,
    hide_at: Option<f64>,
}

const MEDIA_GRACE_MS: f64 = 300.0;

thread_local! {
    static CARD: RefCell<Option<Card>> = const { RefCell::new(None) };
}

unsafe fn window() -> Option<HWND> {
    // its own class (the window lists skip it): click-through, except as the media card
    let inst = HINSTANCE(GetModuleHandleW(None).ok()?.0);
    let cls = WNDCLASSW {
        lpfnWndProc: Some(card_proc),
        hInstance: inst,
        lpszClassName: w!("AWMCard"),
        hCursor: LoadCursorW(None, IDC_ARROW).unwrap_or_default(),
        ..zeroed()
    };
    RegisterClassW(&cls); // (fails harmlessly when already registered)
    CreateWindowExW(
        WS_EX_TOOLWINDOW | WS_EX_TOPMOST | WS_EX_NOACTIVATE | WS_EX_TRANSPARENT | WS_EX_LAYERED,
        w!("AWMCard"),
        w!(""),
        WS_POPUP,
        0,
        0,
        1,
        1,
        None,
        None,
        Some(inst),
        None,
    )
    .ok()
}

fn release(t: Option<Thumb>) {
    if let Some(t) = t {
        unsafe {
            let _ = DwmUnregisterThumbnail(t.id);
        }
    }
}

/// Text width/height in px.
unsafe fn measure(font: isize, s: &str) -> (i32, i32) {
    let hdc = GetDC(None);
    let old = SelectObject(hdc, HGDIOBJ(font as *mut c_void));
    let wt: Vec<u16> = s.encode_utf16().collect();
    let mut sz = SIZE::default();
    let _ = GetTextExtentPoint32W(hdc, &wt, &mut sz);
    SelectObject(hdc, old);
    ReleaseDC(None, hdc);
    (sz.cx, sz.cy)
}

/// Places a w x h card next to `anchor` on the inner side of the bar, kept on the monitor.
fn beside(anchor: R, edge: Edge, w: i32, h: i32, gap: i32) -> (i32, i32) {
    let (x, y) = match edge {
        Edge::Left => (anchor.r + gap, (anchor.t + anchor.b) / 2 - h / 2),
        Edge::Right => (anchor.l - gap - w, (anchor.t + anchor.b) / 2 - h / 2),
        Edge::Top => ((anchor.l + anchor.r) / 2 - w / 2, anchor.b + gap),
        Edge::Bottom => ((anchor.l + anchor.r) / 2 - w / 2, anchor.t - gap - h),
    };
    let mons = monitors();
    match mons.get(best_monitor(&mons, anchor)) {
        Some(m) => (x.clamp(m.full.l, (m.full.r - w).max(m.full.l)), y.clamp(m.full.t, (m.full.b - h).max(m.full.t))),
        None => (x, y),
    }
}

/// Show (or morph to) a card for `anchor` on a bar docked at `edge`: `text`, plus a live
/// preview of `win` when it can be previewed.
/// Window previews in the hover card (off = just the title).
pub static PREVIEWS: std::sync::atomic::AtomicBool = std::sync::atomic::AtomicBool::new(true);

pub fn show(text: &str, win: Option<isize>, anchor: R, edge: Edge, scale: f64) {
    show_card(text, win, false, anchor, edge, scale);
}

/// The media card for the now-playing cover: `text` (title - artist) with previous, play/pause
/// and next buttons that can be clicked.
pub fn show_media(text: &str, anchor: R, edge: Edge, scale: f64) {
    // not while the full media card (opened by clicking the cover) is up
    if crate::quick::open_kind() == Some(crate::quick::Kind::Media) {
        return;
    }
    show_card(text, None, true, anchor, edge, scale);
}

fn show_card(text: &str, win: Option<isize>, media: bool, anchor: R, edge: Edge, scale: f64) {
    if text.is_empty() || crate::quick::menu_open() {
        return;
    }
    let win = win.filter(|_| PREVIEWS.load(std::sync::atomic::Ordering::Relaxed));
    unsafe {
        CARD.with(|cc| {
            let mut cc = cc.borrow_mut();
            if cc.as_ref().map(|c| (c.scale - scale).abs() > 0.001).unwrap_or(false) {
                if let Some(old) = cc.take() {
                    destroy(old);
                }
            }
            if cc.is_none() {
                let Some(hwnd) = window() else { return };
                *cc = Some(Card {
                    hwnd,
                    scale,
                    font: make_font((13.0 * scale).round() as i32, 400),
                    edge,
                    line: 0,
                    tgt: (0.0, 0.0, 0.0, 0.0),
                    cur: (0.0, 0.0, 0.0, 0.0),
                    vis: 0.0,
                    showing: false,
                    text: Text { s: String::new(), with_thumb: false },
                    old_text: None,
                    thumb: None,
                    old_thumb: None,
                    fade: 1.0,
                    last: now_ms(),
                    ticking: false,
                    media: false,
                    btns: Vec::new(),
                    hot: None,
                    hide_at: None,
                });
            }
            let c = cc.as_mut().unwrap();
            let hidden = c.vis <= 0.0;
            let s = scale;
            // the preview: keep the current one when it is the same window
            let src = win.filter(|&w| {
                let h = HWND(w as *mut c_void);
                IsWindow(Some(h)).as_bool() && !IsIconic(h).as_bool()
            });
            let same = match (&c.thumb, src) {
                (Some(t), Some(w)) => t.src == w,
                (None, None) => true,
                _ => false,
            };
            if !same {
                let new = src.and_then(|w| {
                    let id = DwmRegisterThumbnail(c.hwnd, HWND(w as *mut c_void)).ok()?;
                    match DwmQueryThumbnailSourceSize(id) {
                        Ok(sz) if sz.cx > 0 && sz.cy > 0 => Some(Thumb { id, src: w, sw: sz.cx, sh: sz.cy }),
                        _ => {
                            let _ = DwmUnregisterThumbnail(id);
                            None
                        }
                    }
                });
                let prev = std::mem::replace(&mut c.thumb, new);
                release(c.old_thumb.take());
                if hidden {
                    release(prev);
                } else {
                    c.old_thumb = prev; // fades out under the new one
                }
            }
            let with_thumb = c.thumb.is_some();
            // the new size
            let pad = (8.0 * s) as i32;
            let (w, h) = match &c.thumb {
                Some(t) => {
                    let k = (240.0 * s / t.sw as f64).min(150.0 * s / t.sh as f64).min(1.0);
                    let (tw, th) = ((t.sw as f64 * k) as i32, (t.sh as f64 * k) as i32);
                    ((tw + 2 * pad).max((180.0 * s) as i32), (28.0 * s) as i32 + th + pad)
                }
                None if media => {
                    let (tw, th) = measure(c.font, text);
                    let row = (3.0 * 40.0 * s) as i32;
                    let _ = tw;
                    // as wide as the buttons: a longer title is cut off with an ellipsis
                    (row + pad * 2, th + pad + (36.0 * s) as i32 + pad / 2)
                }
                None => {
                    let (tw, th) = measure(c.font, text);
                    ((tw + pad * 2).min((420.0 * s) as i32), th + pad)
                }
            };
            if c.media != media {
                c.media = media;
                c.hot = None;
                // only the media card takes clicks
                let ex = GetWindowLongPtrW(c.hwnd, GWL_EXSTYLE);
                let t = WS_EX_TRANSPARENT.0 as isize;
                SetWindowLongPtrW(c.hwnd, GWL_EXSTYLE, if media { ex & !t } else { ex | t });
            }
            c.hide_at = None;
            let bar = popfx::bar_rect_at(anchor).unwrap_or(anchor);
            // out from the bar's inner edge, not from the item: on a wide bar the item can sit
            // well inside it (a second column), and the card would land on top of the bar
            let mut a = anchor;
            match edge {
                Edge::Left => a.r = a.r.max(bar.r),
                Edge::Right => a.l = a.l.min(bar.l),
                Edge::Top => a.b = a.b.max(bar.b),
                Edge::Bottom => a.t = a.t.min(bar.t),
            }
            let (x, y) = beside(a, edge, w, h, (6.0 * s) as i32);
            c.edge = edge;
            c.line = popfx::inner_line(edge, bar);
            c.tgt = (x as f64, y as f64, w as f64, h as f64);
            if c.text.s != text || c.text.with_thumb != with_thumb || !same {
                let prev = std::mem::replace(&mut c.text, Text { s: text.to_string(), with_thumb });
                c.old_text = if hidden || prev.s.is_empty() { None } else { Some(prev) };
                c.fade = if hidden { 1.0 } else { 0.0 };
            }
            if hidden {
                c.cur = c.tgt; // nothing to morph from: fly straight out in the new shape
                release(c.old_thumb.take());
            }
            c.showing = true;
            let _ = SetWindowPos(c.hwnd, Some(HWND_TOPMOST), 0, 0, 0, 0, SWP_NOMOVE | SWP_NOSIZE | SWP_NOACTIVATE | SWP_SHOWWINDOW);
            start(c);
        });
    }
}

/// Fly the card back now, the media card too (e.g. the cover was clicked).
pub fn hide_now() {
    CARD.with(|cc| {
        if let Some(c) = cc.borrow_mut().as_mut() {
            if c.showing {
                c.showing = false;
                c.hide_at = None;
                start(c);
            }
        }
    });
}

/// Fly the card back behind the bar. The media card waits a moment first, and stays while the
/// pointer is on it (so its buttons can be reached and clicked).
pub fn hide() {
    CARD.with(|cc| {
        if let Some(c) = cc.borrow_mut().as_mut() {
            if c.showing {
                if c.media {
                    if c.hide_at.is_none() {
                        c.hide_at = Some(now_ms() + MEDIA_GRACE_MS);
                        start(c);
                    }
                } else {
                    c.showing = false;
                    start(c);
                }
            }
        }
    });
}

/// The pointer is over the card (where it is now).
unsafe fn pointer_on(c: &Card) -> bool {
    let mut pt = POINT::default();
    let _ = GetCursorPos(&mut pt);
    let mut wr = RECT::default();
    let _ = GetWindowRect(c.hwnd, &mut wr);
    c.vis > 0.0 && pt.x >= wr.left && pt.x < wr.right && pt.y >= wr.top && pt.y < wr.bottom
}

/// The card is on screen (or on its way in or out).
pub fn visible() -> bool {
    CARD.with(|cc| cc.borrow().as_ref().map(|c| c.showing || c.vis > 0.0).unwrap_or(false))
}

/// Remove it at once (shutdown).
pub fn kill() {
    CARD.with(|cc| {
        if let Some(c) = cc.borrow_mut().take() {
            destroy(c);
        }
    });
}

fn destroy(mut c: Card) {
    release(c.thumb.take());
    release(c.old_thumb.take());
    unsafe {
        let _ = KillTimer(Some(c.hwnd), TIMER);
        let _ = DestroyWindow(c.hwnd);
        let _ = DeleteObject(HGDIOBJ(c.font as *mut c_void));
    }
}

fn start(c: &mut Card) {
    if !c.ticking {
        c.ticking = true;
        c.last = now_ms();
        unsafe {
            SetTimer(Some(c.hwnd), TIMER, 8, Some(tick));
        }
    }
    frame(c);
}

unsafe extern "system" fn tick(_h: HWND, _m: u32, _id: usize, _t: u32) {
    CARD.with(|cc| {
        let Ok(mut b) = cc.try_borrow_mut() else { return };
        let Some(c) = b.as_mut() else { return };
        let now = now_ms();
        let dt = (now - c.last).clamp(0.0, 50.0);
        c.last = now;
        if let Some(t) = c.hide_at {
            if pointer_on(c) {
                c.hide_at = Some(now + MEDIA_GRACE_MS);
            } else if now >= t {
                c.hide_at = None;
                c.showing = false;
            }
        }
        c.vis = if c.showing { (c.vis + dt / FLY_MS).min(1.0) } else { (c.vis - dt / FLY_BACK_MS).max(0.0) };
        let k = 1.0 - (-dt / MORPH_MS).exp();
        let mut settled = true;
        for (cur, tgt) in [(&mut c.cur.0, c.tgt.0), (&mut c.cur.1, c.tgt.1), (&mut c.cur.2, c.tgt.2), (&mut c.cur.3, c.tgt.3)] {
            *cur += (tgt - *cur) * k;
            if (tgt - *cur).abs() < 0.3 {
                *cur = tgt;
            } else {
                settled = false;
            }
        }
        c.fade = (c.fade + dt / FADE_MS).min(1.0);
        if c.fade >= 1.0 {
            c.old_text = None;
            release(c.old_thumb.take());
        }
        if !c.showing && c.vis <= 0.0 {
            // all the way back in
            let _ = KillTimer(Some(c.hwnd), TIMER);
            c.ticking = false;
            release(c.thumb.take());
            release(c.old_thumb.take());
            c.old_text = None;
            c.text.s.clear();
            let _ = ShowWindow(c.hwnd, SW_HIDE);
            return;
        }
        frame(c);
        // the media card keeps ticking while out: its play/pause button follows the player
        if c.showing && c.vis >= 1.0 && settled && c.fade >= 1.0 && !c.media && c.hide_at.is_none() {
            let _ = KillTimer(Some(c.hwnd), TIMER);
            c.ticking = false;
        }
    });
}

/// Draw the card as it is now and put it on screen.
fn frame(c: &mut Card) {
    let s = c.scale;
    let (w, h) = (c.cur.2.round().max(2.0) as i32, c.cur.3.round().max(2.0) as i32);
    let fin = (c.cur.0.round() as i32, c.cur.1.round() as i32);
    let tuck = match c.edge {
        Edge::Left => (c.line - w, fin.1),
        Edge::Right => (c.line, fin.1),
        Edge::Top => (fin.0, c.line - h),
        Edge::Bottom => (fin.0, c.line),
    };
    let e = 1.0 - (1.0 - c.vis).powi(3);
    let pos = (tuck.0 + ((fin.0 - tuck.0) as f64 * e).round() as i32, tuck.1 + ((fin.1 - tuck.1) as f64 * e).round() as i32);
    let clip = popfx::outside(c.edge, c.line, pos, w, h);
    let rad = (8.0 * s) as f32;
    unsafe {
        let mut back = Back::new(w, h);
        let cv = back.canvas();
        cv.fill(R { l: 0, t: 0, r: w, b: h }, BORDER);
        cv.rrect(R { l: 1, t: 1, r: w - 1, b: h - 1 }, (rad - 1.0).min(h as f32 / 2.0 - 1.0).max(0.0), BG, 1.0);
        let pad = (8.0 * s) as i32;
        let title_h = (28.0 * s) as i32;
        let media = c.media;
        let row_h = (36.0 * s) as i32;
        let place = |t: &Text| {
            if media {
                (R { l: pad, t: 0, r: w - pad, b: h - row_h - pad / 2 }, DT_CENTER | DT_VCENTER | DT_SINGLELINE | DT_END_ELLIPSIS)
            } else if t.with_thumb {
                (R { l: pad, t: 0, r: w - pad, b: title_h }, DT_LEFT | DT_VCENTER | DT_SINGLELINE | DT_END_ELLIPSIS)
            } else {
                (R { l: 0, t: 0, r: w, b: h }, DT_CENTER | DT_VCENTER | DT_SINGLELINE | DT_END_ELLIPSIS)
            }
        };
        if let Some(t) = &c.old_text {
            let (r, f) = place(t);
            text_alpha(&back, c.font, &t.s, r, f, 1.0 - c.fade as f32);
        }
        let (r, f) = place(&c.text);
        text_alpha(&back, c.font, &c.text.s, r, f, if c.old_text.is_some() { c.fade as f32 } else { 1.0 });
        c.btns.clear();
        if media {
            // previous, play/pause, next: centred under the title
            let snap = crate::media::snap();
            let bw = (40.0 * s) as i32;
            let (y0, y1) = (h - row_h - pad / 2, h - pad / 2);
            let x0 = w / 2 - bw * 3 / 2;
            let g = (20.0 * s) as f32;
            for i in 0..3u8 {
                let r = R { l: x0 + bw * i as i32, t: y0, r: x0 + bw * (i as i32 + 1), b: y1 };
                if c.hot == Some(i) {
                    cv.rrect(R { l: r.l + 2, t: r.t + 2, r: r.r - 2, b: r.b - 2 }, (6.0 * s) as f32, crate::canvas::c(255, 255, 255), 0.1);
                }
                let (fx, fy) = ((r.l + r.r) as f32 / 2.0, (r.t + r.b) as f32 / 2.0);
                let on = match i {
                    0 => snap.can_prev,
                    2 => snap.can_next,
                    _ => true,
                };
                let col = if on { TEXT } else { crate::canvas::c(110, 110, 110) };
                match i {
                    0 => crate::media::glyph_skip(&cv, fx, fy, g, -1.0, col),
                    1 if snap.playing => crate::media::glyph_pause(&cv, fx, fy, g, col),
                    1 => crate::media::glyph_play(&cv, fx + 1.0 * s as f32, fy, g, col),
                    _ => crate::media::glyph_skip(&cv, fx, fy, g, 1.0, col),
                }
                c.btns.push((r, i));
            }
        }
        popfx::ulw(c.hwnd, back.px(), w, h, rad, pos, clip, 255);
        back.free();
        // the live previews sit on top, cut where the card is still behind the bar
        let area = R { l: pad, t: title_h, r: w - pad, b: h - pad };
        let fade = c.fade;
        let has_old = c.old_thumb.is_some();
        if let Some(t) = &c.thumb {
            place_thumb(t, area, clip, if has_old { fade } else { 1.0 });
        }
        if let Some(t) = &c.old_thumb {
            place_thumb(t, area, clip, 1.0 - fade);
        }
    }
}

/// Fit thumbnail `t` into `area`, cut to `clip` (window coordinates), at `op` opacity.
unsafe fn place_thumb(t: &Thumb, area: R, clip: (i32, i32, i32, i32), op: f64) {
    let (aw, ah) = ((area.r - area.l) as f64, (area.b - area.t) as f64);
    let mut props = DWM_THUMBNAIL_PROPERTIES { dwFlags: DWM_TNP_VISIBLE | DWM_TNP_RECTDESTINATION | DWM_TNP_RECTSOURCE | DWM_TNP_OPACITY, ..zeroed() };
    if aw < 4.0 || ah < 4.0 {
        props.fVisible = FALSE;
        let _ = DwmUpdateThumbnailProperties(t.id, &props);
        return;
    }
    let k = (aw / t.sw as f64).min(ah / t.sh as f64);
    let (dw, dh) = (t.sw as f64 * k, t.sh as f64 * k);
    let (dl, dt) = (area.l as f64 + (aw - dw) / 2.0, area.t as f64 + (ah - dh) / 2.0);
    // cut to the visible part, cutting the source by the same amount
    let (l, tp) = (dl.max(clip.0 as f64), dt.max(clip.1 as f64));
    let (r, b) = ((dl + dw).min(clip.2 as f64), (dt + dh).min(clip.3 as f64));
    if r - l < 1.0 || b - tp < 1.0 {
        props.fVisible = FALSE;
        let _ = DwmUpdateThumbnailProperties(t.id, &props);
        return;
    }
    props.rcDestination = RECT { left: l.round() as i32, top: tp.round() as i32, right: r.round() as i32, bottom: b.round() as i32 };
    props.rcSource = RECT {
        left: ((l - dl) / k).round() as i32,
        top: ((tp - dt) / k).round() as i32,
        right: ((r - dl) / k).round() as i32,
        bottom: ((b - dt) / k).round() as i32,
    };
    props.opacity = (op.clamp(0.0, 1.0) * 255.0).round() as u8;
    props.fVisible = TRUE;
    let _ = DwmUpdateThumbnailProperties(t.id, &props);
}

/// GDI text at an opacity: drawn white on black into a scratch buffer, then blended in.
unsafe fn text_alpha(back: &Back, font: isize, s: &str, r: R, flags: DRAW_TEXT_FORMAT, a: f32) {
    if a <= 0.01 || s.is_empty() {
        return;
    }
    let mut tmp = Back::new(back.w, back.h);
    tmp.canvas().fill(R { l: 0, t: 0, r: back.w, b: back.h }, c(0, 0, 0));
    text(tmp.dc, font, s, r, c(255, 255, 255), flags);
    let cv = back.canvas();
    let px = tmp.px();
    for y in r.t.max(0)..r.b.min(back.h) {
        for x in r.l.max(0)..r.r.min(back.w) {
            let p = px[(y * back.w + x) as usize];
            let m = ((p >> 16) & 255).max((p >> 8) & 255).max(p & 255);
            if m > 0 {
                cv.blend(x, y, TEXT, m as f32 / 255.0 * a);
            }
        }
    }
    tmp.free();
}

/// The card's window: click-through (HTTRANSPARENT) except as the media card, whose buttons
/// work without taking the focus.
unsafe extern "system" fn card_proc(hwnd: HWND, msg: u32, wp: WPARAM, lp: LPARAM) -> LRESULT {
    let media = || CARD.with(|cc| cc.try_borrow().ok().and_then(|b| b.as_ref().map(|c| c.media && c.showing)).unwrap_or(false));
    let at = || ((lp.0 & 0xFFFF) as i16 as i32, ((lp.0 >> 16) & 0xFFFF) as i16 as i32);
    match msg {
        WM_NCHITTEST => {
            if media() {
                LRESULT(1) // HTCLIENT
            } else {
                LRESULT(-1) // HTTRANSPARENT
            }
        }
        WM_MOUSEACTIVATE => LRESULT(MA_NOACTIVATE as isize),
        WM_MOUSEMOVE => {
            let (x, y) = at();
            CARD.with(|cc| {
                if let Ok(mut b) = cc.try_borrow_mut() {
                    if let Some(c) = b.as_mut() {
                        c.hot = c.btns.iter().find(|b| b.0.contains(x, y)).map(|b| b.1);
                        start(c);
                    }
                }
            });
            use windows::Win32::UI::Input::KeyboardAndMouse::{TrackMouseEvent, TME_LEAVE, TRACKMOUSEEVENT};
            let mut tme = TRACKMOUSEEVENT { cbSize: std::mem::size_of::<TRACKMOUSEEVENT>() as u32, dwFlags: TME_LEAVE, hwndTrack: hwnd, dwHoverTime: 0 };
            let _ = TrackMouseEvent(&mut tme);
            LRESULT(0)
        }
        0x02A3 => {
            // WM_MOUSELEAVE: off the card (back onto the bar shows it again from there)
            CARD.with(|cc| {
                if let Ok(mut b) = cc.try_borrow_mut() {
                    if let Some(c) = b.as_mut() {
                        c.hot = None;
                    }
                }
            });
            hide();
            LRESULT(0)
        }
        WM_LBUTTONDOWN => {
            let (x, y) = at();
            let hit = CARD.with(|cc| cc.try_borrow().ok().and_then(|b| b.as_ref().and_then(|c| c.btns.iter().find(|b| b.0.contains(x, y)).map(|b| b.1))));
            match hit {
                Some(0) => crate::media::send(crate::media::Cmd::Prev),
                Some(1) => crate::media::send(crate::media::Cmd::Toggle),
                Some(2) => crate::media::send(crate::media::Cmd::Next),
                _ => {}
            }
            LRESULT(0)
        }
        _ => DefWindowProcW(hwnd, msg, wp, lp),
    }
}
