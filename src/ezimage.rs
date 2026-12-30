//! EZ Image: the recent-images store, the clipboard watcher that fills it, and the snip overlay.
//!
//! Images live as PNGs in %APPDATA%\AWM\ezimage, with `index.txt` (one line per image:
//! `id w h hash pinned snip gif`). An image's "last edited" time is its file's modified time. One that
//! was drawn on has a second file: the same picture without the drawings (`under_path`), and a GIF
//! that moves has the GIF itself (`gif_path`; the PNG is its first frame).
//! Copying an image (or an image file or a link to one, unless turned off) adds it; a snip adds it
//! and copies it. An SVG becomes an ordinary picture (see ezsvg).
use std::cell::RefCell;
use std::ffi::c_void;
use std::path::PathBuf;
use std::sync::atomic::{AtomicBool, AtomicU32, AtomicU64, Ordering};
use std::sync::Mutex;
use std::time::{Duration, SystemTime, UNIX_EPOCH};

use windows::core::{w, PCWSTR};
use windows::Win32::Foundation::*;
use windows::Win32::Graphics::Imaging::*;
use windows::Win32::System::Com::*;
use windows::Win32::System::DataExchange::*;
use windows::Win32::System::Memory::*;
use windows::Win32::System::Com::StructuredStorage::{CreateStreamOnHGlobal, GetHGlobalFromStream};
use windows::Win32::System::Ole::{CF_DIB, CF_DIBV5, CF_HDROP, CF_UNICODETEXT};
use windows::Win32::UI::Shell::{DragQueryFileW, HDROP};
use windows::Win32::UI::WindowsAndMessaging::*;

use crate::util::log;

/// The module is on (clipboard watching and the taskbar's scissors button).
pub static ENABLED: AtomicBool = AtomicBool::new(true);
/// Copied image files (Explorer's Ctrl+C on a .png...) are added too.
pub static FILES: AtomicBool = AtomicBool::new(true);
/// A GIF copied in a browser is fetched, so that it moves (see ezgif).
pub static GIFS: AtomicBool = AtomicBool::new(true);
/// Copying a link to an image gets the image (see ezgif).
pub static LINKS: AtomicBool = AtomicBool::new(true);
/// Most images kept (pinned ones aside).
pub static MAX: AtomicU32 = AtomicU32::new(128);
/// Recording is paused: copies are not kept until it is resumed.
pub static PAUSED: AtomicBool = AtomicBool::new(false);
/// A new snip opens in the editor right away (copied images never do).
pub static EDIT_SNIPS: AtomicBool = AtomicBool::new(false);
/// Minutes after its last edit an image is deleted; 0 = never (the default).
pub static EXPIRE_MIN: AtomicU32 = AtomicU32::new(0);

#[derive(Clone)]
pub struct Item {
    pub id: u64,
    pub w: u32,
    pub h: u32,
    pub hash: u64,
    pub pinned: bool,
    pub snip: bool,
    /// a GIF that moves
    pub gif: bool,
}

static ITEMS: Mutex<Vec<Item>> = Mutex::new(Vec::new());
/// The clipboard change we made ourselves (a snip), so the watcher skips it.
static OWN_SEQ: AtomicU32 = AtomicU32::new(0);

pub fn dir() -> PathBuf {
    let base = std::env::var("APPDATA").unwrap_or_else(|_| ".".into());
    PathBuf::from(base).join("AWM").join("ezimage")
}

pub fn path_of(id: u64) -> PathBuf {
    dir().join(format!("{id}.png"))
}

/// An image that was drawn on is kept in two layers: its own file has the drawings in it, ready to
/// use anywhere, and this one is the picture under them, so that they can always be erased. `hash`
/// is the image's: a layer left behind by something else never goes with it.
fn under_path(id: u64, hash: u64) -> PathBuf {
    dir().join(format!("{id}-{hash:x} without drawings.png"))
}

/// The picture under the drawings of a stored image, when there are any.
pub unsafe fn load_under(id: u64) -> Option<(Vec<u8>, u32, u32)> {
    let hash = ITEMS.lock().ok()?.iter().find(|i| i.id == id)?.hash;
    let p = under_path(id, hash);
    p.exists().then(|| load_file(&p.to_string_lossy())).flatten()
}

/// The GIF itself, of an image that is one.
fn gif_path(id: u64) -> PathBuf {
    dir().join(format!("{id}.gif"))
}

fn is_gif(id: u64) -> bool {
    ITEMS.lock().is_ok_and(|g| g.iter().any(|i| i.id == id && i.gif))
}

/// The files there are of an image.
fn files_of(id: u64, hash: Option<u64>) -> Vec<PathBuf> {
    [Some(path_of(id)), Some(gif_path(id)), hash.map(|h| under_path(id, h))].into_iter().flatten().filter(|p| p.exists()).collect()
}

fn delete(it: &Item) {
    for f in files_of(it.id, Some(it.hash)) {
        let _ = std::fs::remove_file(f);
    }
}

/// The images, newest first.
pub fn items() -> Vec<Item> {
    let mut v = ITEMS.lock().map(|g| g.clone()).unwrap_or_default();
    v.sort_by(|a, b| b.id.cmp(&a.id));
    v
}

fn wide(s: &str) -> Vec<u16> {
    s.encode_utf16().chain(std::iter::once(0)).collect()
}

/// The id for a new image: the time in ms, or the next free one when several come at once.
fn new_id() -> u64 {
    static LAST: AtomicU64 = AtomicU64::new(0);
    let now = SystemTime::now().duration_since(UNIX_EPOCH).map(|d| d.as_millis() as u64).unwrap_or(0);
    let next = |last: u64| now.max(last + 1);
    LAST.try_update(Ordering::Relaxed, Ordering::Relaxed, |last| Some(next(last))).map_or(now, next)
}

fn fnv(px: &[u8]) -> u64 {
    let mut h: u64 = 0xcbf29ce484222325;
    for &b in px {
        h ^= b as u64;
        h = h.wrapping_mul(0x100000001b3);
    }
    h
}

// ---------- index ----------

fn load_index() {
    let txt = std::fs::read_to_string(dir().join("index.txt")).unwrap_or_default();
    let mut v = parse_index(&txt);
    v.retain(|i| path_of(i.id).exists());
    v.iter_mut().for_each(|i| i.gif &= gif_path(i.id).exists());
    if let Ok(mut g) = ITEMS.lock() {
        *g = v;
    }
}

/// The images in an index. Each only once: older versions could list one several times, which left
/// holes in the gallery.
fn parse_index(txt: &str) -> Vec<Item> {
    let mut v: Vec<Item> = Vec::new();
    for line in txt.lines() {
        let f: Vec<&str> = line.split_whitespace().collect();
        if f.len() < 6 {
            continue;
        }
        let (Ok(id), Ok(w), Ok(h), Ok(hash)) = (f[0].parse(), f[1].parse(), f[2].parse(), u64::from_str_radix(f[3], 16)) else { continue };
        let (pinned, snip) = (f[4] == "1", f[5] == "1");
        match v.iter_mut().find(|i| i.id == id) {
            Some(i) => i.pinned |= pinned,
            None => v.push(Item { id, w, h, hash, pinned, snip, gif: f.get(6) == Some(&"1") }),
        }
    }
    v
}

fn save_index(v: &[Item]) {
    let mut s = String::new();
    for it in v {
        s.push_str(&format!("{} {} {} {:x} {} {} {}\n", it.id, it.w, it.h, it.hash, it.pinned as u8, it.snip as u8, it.gif as u8));
    }
    let _ = std::fs::create_dir_all(dir());
    if let Err(e) = crate::util::write_whole(&dir().join("index.txt"), s.as_bytes()) {
        log(&format!("ezimage: index not saved ({e})"));
    }
}

/// Drop images past the limit (oldest first) and, when expiry is on, the ones not edited for
/// that long. Pinned images stay.
fn prune(v: &mut Vec<Item>) {
    let exp = EXPIRE_MIN.load(Ordering::Relaxed);
    if exp > 0 {
        let cut = SystemTime::now() - Duration::from_secs(exp as u64 * 60);
        v.retain(|it| {
            let edited = std::fs::metadata(path_of(it.id)).and_then(|m| m.modified()).unwrap_or(SystemTime::now());
            let keep = it.pinned || edited >= cut;
            if !keep {
                delete(it);
            }
            keep
        });
    }
    let max = MAX.load(Ordering::Relaxed).max(1) as usize;
    let mut loose: Vec<u64> = v.iter().filter(|i| !i.pinned).map(|i| i.id).collect();
    if loose.len() > max {
        loose.sort();
        let drop: Vec<u64> = loose[..loose.len() - max].to_vec();
        v.iter().filter(|i| drop.contains(&i.id)).for_each(delete);
        v.retain(|i| !drop.contains(&i.id));
    }
}

/// Add straight-alpha BGRA pixels as a new image, in the background. A copy of an image that
/// is already there moves it to the front instead.
pub(crate) fn add(px: Vec<u8>, w: u32, h: u32, snip: bool) {
    if w == 0 || h == 0 || px.len() < (w * h * 4) as usize {
        return;
    }
    let id = new_id();
    std::thread::spawn(move || store(id, px, w, h, snip, None));
}

/// Add a GIF that moves. In the background already: it is there (true) when this returns.
unsafe fn add_gif(id: u64, gif: &[u8]) -> bool {
    load_bytes(gif).is_some_and(|(px, w, h)| store(id, px, w, h, false, Some(gif)))
}

/// Add an image file's content, whatever kind it is. In the background already, like `add_gif`.
unsafe fn add_bytes(id: u64, b: &[u8]) -> bool {
    if crate::ezgif::moves(b) && add_gif(id, b) {
        return true;
    }
    let img = if crate::ezsvg::is(b) { crate::ezsvg::draw(b) } else { load_bytes(b) };
    img.is_some_and(|(px, w, h)| store(id, px, w, h, false, None))
}

fn store(id: u64, px: Vec<u8>, w: u32, h: u32, snip: bool, gif: Option<&[u8]>) -> bool {
    // one at a time: a program can copy the same image a few times at once, and each must see
    // that the one before it is already there
    static ONE: Mutex<()> = Mutex::new(());
    let _one = ONE.lock().unwrap_or_else(|e| e.into_inner());
    unsafe {
        let hash = fnv(gif.unwrap_or(&px));
        let dup = ITEMS.lock().ok().and_then(|g| g.iter().find(|i| i.hash == hash && i.w == w && i.h == h).map(|i| i.id));
        if let Some(old) = dup {
            // already there: bring it to the front under a new id
            let _ = std::fs::rename(path_of(old), path_of(id));
            // (if it has them)
            let _ = std::fs::rename(under_path(old, hash), under_path(id, hash));
            let _ = std::fs::rename(gif_path(old), gif_path(id));
            if let Ok(mut g) = ITEMS.lock() {
                if let Some(it) = g.iter_mut().find(|i| i.id == old) {
                    it.id = id;
                    it.snip |= snip;
                }
                save_index(&g);
            }
            changed();
            if snip {
                snipped(id);
            }
            return true;
        }
        let _ = CoInitializeEx(None, COINIT_MULTITHREADED);
        let _ = std::fs::create_dir_all(dir());
        if let Err(e) = save_png(&path_of(id), &px, w, h) {
            log(&format!("ezimage: save failed: {e:?}"));
            return false;
        }
        if let Some(Err(e)) = gif.map(|b| crate::util::write_whole(&gif_path(id), b)) {
            log(&format!("ezimage: GIF not saved ({e})"));
            let _ = std::fs::remove_file(path_of(id));
            return false;
        }
        if let Ok(mut g) = ITEMS.lock() {
            g.push(Item { id, w, h, hash, pinned: false, snip, gif: gif.is_some() });
            prune(&mut g);
            save_index(&g);
        }
        log(&format!("ezimage: added {id} {w}x{h}{}", if snip { " (snip)" } else if gif.is_some() { " (GIF)" } else { "" }));
        changed();
        if snip {
            snipped(id);
        }
        true
    }
}

const WM_SNIPPED: u32 = WM_APP + 2;
/// A copied GIF or link is there: (its id, the clipboard as it was when it was copied).
const WM_FETCHED: u32 = WM_APP + 3;
/// The link the image with this id came from.
static LINK: Mutex<Option<(u64, String)>> = Mutex::new(None);
/// A video or sound that was copied as a link is there: (the clipboard as it was then).
const WM_MEDIA: u32 = WM_APP + 4;
/// Its file and that link.
static MEDIA: Mutex<Option<(PathBuf, String)>> = Mutex::new(None);

/// Tell the UI thread a snip is saved (it opens in the editor, when that is wanted).
pub fn snipped(id: u64) {
    let h = CLIP_HWND.load(Ordering::Relaxed);
    if h != 0 && EDIT_SNIPS.load(Ordering::Relaxed) {
        unsafe {
            let _ = PostMessageW(Some(HWND(h as *mut c_void)), WM_SNIPPED, WPARAM(id as usize), LPARAM(0));
        }
    }
}

/// Tell the UI thread the list changed (the gallery redraws, the button pulses).
fn changed() {
    let h = CLIP_HWND.load(Ordering::Relaxed);
    if h != 0 {
        unsafe {
            let _ = PostMessageW(Some(HWND(h as *mut c_void)), WM_APP + 1, WPARAM(0), LPARAM(0));
        }
    }
}

// ---------- PNG ----------

pub unsafe fn save_png(path: &std::path::Path, px: &[u8], w: u32, h: u32) -> windows::core::Result<()> {
    let f: IWICImagingFactory = CoCreateInstance(&CLSID_WICImagingFactory, None, CLSCTX_INPROC_SERVER)?;
    let st = f.CreateStream()?;
    let wp = wide(&path.to_string_lossy());
    st.InitializeFromFilename(PCWSTR(wp.as_ptr()), GENERIC_WRITE.0)?;
    encode(&f, &st.into(), px, w, h)
}

/// The same in memory.
unsafe fn png(px: &[u8], w: u32, h: u32) -> windows::core::Result<Vec<u8>> {
    let f: IWICImagingFactory = CoCreateInstance(&CLSID_WICImagingFactory, None, CLSCTX_INPROC_SERVER)?;
    let st = CreateStreamOnHGlobal(HGLOBAL::default(), true)?;
    encode(&f, &st, px, w, h)?;
    let mut info = STATSTG::default();
    st.Stat(&mut info, STATFLAG_NONAME)?;
    let g = GetHGlobalFromStream(&st)?;
    let p = GlobalLock(g) as *const u8;
    if p.is_null() {
        return Err(windows::core::Error::from(E_FAIL));
    }
    let b = std::slice::from_raw_parts(p, (info.cbSize as usize).min(GlobalSize(g))).to_vec();
    let _ = GlobalUnlock(g);
    Ok(b)
}

unsafe fn encode(f: &IWICImagingFactory, st: &IStream, px: &[u8], w: u32, h: u32) -> windows::core::Result<()> {
    let enc = f.CreateEncoder(&GUID_ContainerFormatPng, std::ptr::null())?;
    enc.Initialize(st, WICBitmapEncoderNoCache)?;
    let mut frame: Option<IWICBitmapFrameEncode> = None;
    let mut props = None;
    enc.CreateNewFrame(&mut frame, &mut props)?;
    let frame = frame.ok_or_else(|| windows::core::Error::from(E_FAIL))?;
    frame.Initialize(props.as_ref())?;
    frame.SetSize(w, h)?;
    let mut fmt = GUID_WICPixelFormat32bppBGRA;
    frame.SetPixelFormat(&mut fmt)?;
    frame.WritePixels(h, w * 4, &px[..(w * h * 4) as usize])?;
    frame.Commit()?;
    enc.Commit()
}

/// Decode an image file to straight BGRA.
pub unsafe fn load_file(path: &str) -> Option<(Vec<u8>, u32, u32)> {
    let f: IWICImagingFactory = CoCreateInstance(&CLSID_WICImagingFactory, None, CLSCTX_INPROC_SERVER).ok()?;
    let wp = wide(path);
    let dec = f.CreateDecoderFromFilename(PCWSTR(wp.as_ptr()), None, GENERIC_READ, WICDecodeMetadataCacheOnDemand).ok()?;
    decoded(&f, &dec)
}

/// The same for one in memory.
unsafe fn load_bytes(b: &[u8]) -> Option<(Vec<u8>, u32, u32)> {
    let f: IWICImagingFactory = CoCreateInstance(&CLSID_WICImagingFactory, None, CLSCTX_INPROC_SERVER).ok()?;
    let st = f.CreateStream().ok()?;
    st.InitializeFromMemory(b).ok()?;
    decoded(&f, &f.CreateDecoderFromStream(&st, std::ptr::null(), WICDecodeMetadataCacheOnDemand).ok()?)
}

unsafe fn decoded(f: &IWICImagingFactory, dec: &IWICBitmapDecoder) -> Option<(Vec<u8>, u32, u32)> {
    let frame = dec.GetFrame(0).ok()?;
    let conv = f.CreateFormatConverter().ok()?;
    conv.Initialize(&frame, &GUID_WICPixelFormat32bppBGRA, WICBitmapDitherTypeNone, None, 0.0, WICBitmapPaletteTypeCustom).ok()?;
    let (mut w, mut h) = (0u32, 0u32);
    conv.GetSize(&mut w, &mut h).ok()?;
    if w == 0 || h == 0 || (w as u64) * (h as u64) > 100_000_000 {
        return None;
    }
    let mut buf = vec![0u8; (w * h * 4) as usize];
    conv.CopyPixels(std::ptr::null(), w * 4, &mut buf).ok()?;
    Some((buf, w, h))
}

// ---------- clipboard ----------

static CLIP_HWND: std::sync::atomic::AtomicIsize = std::sync::atomic::AtomicIsize::new(0);
const TIMER_RETRY: usize = 1;
const TIMER_EXPIRE: usize = 2;

thread_local! {
    static RETRIES: RefCell<u32> = const { RefCell::new(0) };
}

pub unsafe fn init(hinst: HINSTANCE) {
    let cls = WNDCLASSW { lpfnWndProc: Some(clip_proc), hInstance: hinst, lpszClassName: w!("AWMEzClip"), ..Default::default() };
    RegisterClassW(&cls);
    crate::ezsnip::register(hinst);
    load_index();
    let Ok(h) = CreateWindowExW(WINDOW_EX_STYLE(0), w!("AWMEzClip"), w!(""), WINDOW_STYLE(0), 0, 0, 0, 0, Some(HWND_MESSAGE), None, Some(hinst), None) else { return };
    CLIP_HWND.store(h.0 as isize, Ordering::Relaxed);
    let _ = AddClipboardFormatListener(h);
    SetTimer(Some(h), TIMER_EXPIRE, 60_000, None);
    // expiry also runs once at start, for what aged while AWM was off
    if let Ok(mut g) = ITEMS.lock() {
        let n = g.len();
        prune(&mut g);
        if g.len() != n {
            save_index(&g);
        }
    }
}

/// Something with the "don't keep me" formats (password managers, private clipboard content).
unsafe fn private_content() -> bool {
    let ex = RegisterClipboardFormatW(w!("ExcludeClipboardContentFromMonitorProcessing"));
    let ign = RegisterClipboardFormatW(w!("Clipboard Viewer Ignore"));
    if IsClipboardFormatAvailable(ex).is_ok() || IsClipboardFormatAvailable(ign).is_ok() {
        return true;
    }
    let hist = RegisterClipboardFormatW(w!("CanIncludeInClipboardHistory"));
    if IsClipboardFormatAvailable(hist).is_ok() {
        if let Ok(hd) = GetClipboardData(hist) {
            let p = GlobalLock(HGLOBAL(hd.0)) as *const u32;
            let no = !p.is_null() && *p == 0;
            let _ = GlobalUnlock(HGLOBAL(hd.0));
            return no;
        }
    }
    false
}

/// Read what was just copied. Returns false if the clipboard was busy (try again shortly).
unsafe fn grab(hwnd: HWND) -> bool {
    if !ENABLED.load(Ordering::Relaxed) || PAUSED.load(Ordering::Relaxed) || crate::util::awm_off() {
        return true;
    }
    let seq = GetClipboardSequenceNumber();
    if seq == OWN_SEQ.load(Ordering::Relaxed) {
        return true;
    }
    let has_dib = IsClipboardFormatAvailable(CF_DIB.0 as u32).is_ok() || IsClipboardFormatAvailable(CF_DIBV5.0 as u32).is_ok();
    let has_files = FILES.load(Ordering::Relaxed) && IsClipboardFormatAvailable(CF_HDROP.0 as u32).is_ok();
    // (just a link: a file or a picture beside it says more)
    let has_text = LINKS.load(Ordering::Relaxed) && !has_dib && IsClipboardFormatAvailable(CF_HDROP.0 as u32).is_err() && IsClipboardFormatAvailable(CF_UNICODETEXT.0 as u32).is_ok();
    if !has_dib && !has_files && !has_text {
        return true;
    }
    if OpenClipboard(Some(hwnd)).is_err() {
        return false;
    }
    if private_content() {
        let _ = CloseClipboard();
        return true;
    }
    let mut files: Vec<String> = Vec::new();
    let mut img: Option<(Vec<u8>, u32, u32)> = None;
    let mut gif = None;
    let (mut link, mut media) = (None, None);
    if has_text {
        let t = copied_text().unwrap_or_default();
        (link, media) = (crate::ezgif::link(&t), crate::ezgif::media_link(&t));
    } else if has_dib {
        if GIFS.load(Ordering::Relaxed) {
            gif = copied_html().and_then(|h| crate::ezgif::address(&h));
        }
        let fmt = if IsClipboardFormatAvailable(CF_DIBV5.0 as u32).is_ok() { CF_DIBV5 } else { CF_DIB };
        if let Ok(hd) = GetClipboardData(fmt.0 as u32) {
            let g = HGLOBAL(hd.0);
            let p = GlobalLock(g) as *const u8;
            if !p.is_null() {
                let n = GlobalSize(g);
                img = parse_dib(std::slice::from_raw_parts(p, n));
                let _ = GlobalUnlock(g);
            }
        }
    } else if let Ok(hd) = GetClipboardData(CF_HDROP.0 as u32) {
        let drop = HDROP(hd.0);
        let n = DragQueryFileW(drop, u32::MAX, None);
        for i in 0..n.min(16) {
            let mut buf = [0u16; 1024];
            let len = DragQueryFileW(drop, i, Some(&mut buf)) as usize;
            let p = String::from_utf16_lossy(&buf[..len]);
            let lower = p.to_lowercase();
            if [".png", ".jpg", ".jpeg", ".bmp", ".gif", ".webp", ".tif", ".tiff", ".ico", ".heic", ".avif", ".svg"].iter().any(|e| lower.ends_with(e)) {
                files.push(p);
            }
        }
    }
    let _ = CloseClipboard();
    if let Some(url) = media.filter(|_| link.is_none()) {
        std::thread::spawn(move || unsafe {
            let _ = CoInitializeEx(None, COINIT_MULTITHREADED);
            let Some(file) = crate::ezgif::fetch_media(&url, &dir().join("links")) else { return };
            if let Ok(mut m) = MEDIA.lock() {
                *m = Some((file, url));
            }
            let h = HWND(CLIP_HWND.load(Ordering::Relaxed) as *mut c_void);
            let _ = PostMessageW(Some(h), WM_MEDIA, WPARAM(0), LPARAM(seq as isize));
        });
    } else if let Some(url) = link {
        std::thread::spawn(move || unsafe {
            let _ = CoInitializeEx(None, COINIT_MULTITHREADED);
            let id = new_id();
            if crate::ezgif::fetch_link(&url).is_some_and(|b| add_bytes(id, &b)) {
                if let Ok(mut l) = LINK.lock() {
                    *l = Some((id, url));
                }
                let h = HWND(CLIP_HWND.load(Ordering::Relaxed) as *mut c_void);
                let _ = PostMessageW(Some(h), WM_FETCHED, WPARAM(id as usize), LPARAM(seq as isize));
            }
        });
    } else if let Some(url) = gif {
        // the one that moves, and else the frame that was copied
        std::thread::spawn(move || unsafe {
            let _ = CoInitializeEx(None, COINIT_MULTITHREADED);
            let id = new_id();
            if crate::ezgif::fetch(&url).is_some_and(|b| add_gif(id, &b)) {
                let h = HWND(CLIP_HWND.load(Ordering::Relaxed) as *mut c_void);
                let _ = PostMessageW(Some(h), WM_FETCHED, WPARAM(id as usize), LPARAM(seq as isize));
            } else if let Some((px, w, h)) = img {
                add(px, w, h, false);
            }
        });
    } else if let Some((px, w, h)) = img {
        add(px, w, h, false);
    }
    if !files.is_empty() {
        std::thread::spawn(move || unsafe {
            let _ = CoInitializeEx(None, COINIT_MULTITHREADED);
            for f in files.iter().take(8) {
                let small = |f: &str| std::fs::metadata(f).is_ok_and(|m| m.len() <= crate::ezgif::MAX as u64);
                if f.to_lowercase().ends_with(".gif") && small(f) {
                    if std::fs::read(f).is_ok_and(|b| crate::ezgif::moves(&b) && add_gif(new_id(), &b)) {
                        continue;
                    }
                }
                if f.to_lowercase().ends_with(".svg") {
                    if std::fs::metadata(f).is_ok_and(|m| m.len() <= crate::ezsvg::MAX as u64) {
                        let _ = std::fs::read(f).is_ok_and(|b| add_bytes(new_id(), &b));
                    }
                    continue;
                }
                if let Some((px, w, h)) = load_file(f) {
                    add(px, w, h, false);
                }
            }
        });
    }
    true
}

/// The text on the (open) clipboard, unless it is longer than a link can be.
unsafe fn copied_text() -> Option<String> {
    let hd = GetClipboardData(CF_UNICODETEXT.0 as u32).ok()?;
    let g = HGLOBAL(hd.0);
    let p = GlobalLock(g) as *const u16;
    if p.is_null() {
        return None;
    }
    let b = std::slice::from_raw_parts(p, (GlobalSize(g) / 2).min(8192));
    let s = b.iter().position(|c| *c == 0).map(|n| String::from_utf16_lossy(&b[..n]));
    let _ = GlobalUnlock(g);
    s
}

/// The "HTML Format" on the (open) clipboard: what a browser puts beside an image it copies.
unsafe fn copied_html() -> Option<String> {
    let hd = GetClipboardData(RegisterClipboardFormatW(w!("HTML Format"))).ok()?;
    let g = HGLOBAL(hd.0);
    let p = GlobalLock(g) as *const u8;
    if p.is_null() {
        return None;
    }
    let b = std::slice::from_raw_parts(p, GlobalSize(g).min(1 << 20));
    let s = String::from_utf8_lossy(b.split(|c| *c == 0).next().unwrap_or(b)).into_owned();
    let _ = GlobalUnlock(g);
    Some(s)
}

/// A packed DIB (header, masks/colour table, pixels) to top-down straight BGRA.
fn parse_dib(b: &[u8]) -> Option<(Vec<u8>, u32, u32)> {
    if b.len() < 40 {
        return None;
    }
    let rd32 = |o: usize| u32::from_le_bytes([b[o], b[o + 1], b[o + 2], b[o + 3]]);
    let hsize = rd32(0) as usize;
    let w = rd32(4) as i32;
    let hraw = rd32(8) as i32;
    let bits = u16::from_le_bytes([b[14], b[15]]);
    let comp = rd32(16);
    let used = rd32(32) as usize;
    if hsize < 40 || w <= 0 || hraw == 0 || !(bits == 24 || bits == 32) || !(comp == 0 || comp == 3) {
        return None;
    }
    let (h, bottom_up) = (hraw.unsigned_abs(), hraw > 0);
    let w = w as u32;
    // the sizes are the copying app's word: anything too big to be a picture is left alone (the
    // same limit as for files), so nothing below can overflow
    if w as u64 * h as u64 > 100_000_000 {
        return None;
    }
    let mut off = hsize + if comp == 3 && hsize == 40 { 12 } else { 0 } + used * 4;
    let stride = (w as usize * bits as usize).div_ceil(32) * 4;
    // some apps put the pixels right after a V5 header without counting the masks
    if b.len() < off + stride * h as usize {
        off = hsize;
    }
    if b.len() < off + stride * h as usize {
        return None;
    }
    let mut out = vec![0u8; (w * h * 4) as usize];
    let mut any_alpha = false;
    for y in 0..h as usize {
        let sy = if bottom_up { h as usize - 1 - y } else { y };
        let row = &b[off + sy * stride..];
        for x in 0..w as usize {
            let o = (y * w as usize + x) * 4;
            if bits == 32 {
                out[o..o + 4].copy_from_slice(&row[x * 4..x * 4 + 4]);
                any_alpha |= row[x * 4 + 3] != 0;
            } else {
                out[o..o + 3].copy_from_slice(&row[x * 3..x * 3 + 3]);
                out[o + 3] = 255;
            }
        }
    }
    if bits == 32 && !any_alpha {
        for a in out.iter_mut().skip(3).step_by(4) {
            *a = 255;
        }
    }
    Some((out, w, h))
}

#[test]
fn clipboard_images_with_impossible_sizes_are_ignored() {
    let dib = |w: i32, h: i32, px: usize| {
        let mut b = vec![0u8; 40 + px];
        b[0] = 40;
        b[4..8].copy_from_slice(&w.to_le_bytes());
        b[8..12].copy_from_slice(&h.to_le_bytes());
        b[14] = 32;
        b
    };
    assert_eq!(parse_dib(&dib(2, 2, 16)).map(|x| (x.0.len(), x.1, x.2)), Some((16, 2, 2)));
    assert!(parse_dib(&dib(2, 2, 15)).is_none());
    assert!(parse_dib(&dib(1 << 27, 1, 64)).is_none()); // 32 bits of row length used to wrap to 0
    assert!(parse_dib(&dib(65536, 65536, 64)).is_none());
    assert!(parse_dib(&dib(2, i32::MIN, 64)).is_none());
}

#[test]
fn an_image_is_listed_once_however_often_it_is_in_the_index() {
    let v = parse_index("9 75 98 ab 0 0\n9 75 98 ab 1 0\nnonsense\n9 75 98 ab 0 0\n8 75 98 ab 0 1\n");
    let got: Vec<_> = v.iter().map(|i| (i.id, i.pinned, i.snip)).collect();
    assert_eq!(got, [(9, true, false), (8, false, true)]);
}

#[test]
fn images_that_come_at_once_get_ids_of_their_own() {
    let all: Vec<_> = (0..8).map(|_| std::thread::spawn(|| (0..500).map(|_| new_id()).collect::<Vec<_>>())).collect();
    let ids: Vec<u64> = all.into_iter().flat_map(|t| t.join().unwrap()).collect();
    assert_eq!(ids.iter().collect::<std::collections::HashSet<_>>().len(), 4000);
}

#[test]
fn an_edited_image_replaces_the_stored_one_even_if_that_was_deleted_meanwhile() {
    let root = std::env::temp_dir().join(format!("AWM ezimage test {}", std::process::id()));
    std::env::set_var("APPDATA", &root);
    std::fs::create_dir_all(dir()).unwrap();
    unsafe {
        let _ = CoInitializeEx(None, COINIT_MULTITHREADED);
        save_png(&path_of(7), &[255; 4 * 6], 3, 2).unwrap();
        ITEMS.lock().unwrap().push(Item { id: 7, w: 3, h: 2, hash: 0, pinned: true, snip: true, gif: false });
        let px = [10, 20, 30, 255, 40, 50, 60, 255];
        assert!(overwrite(7, &px, 2, 1, None));
        let again = load_file(&path_of(7).to_string_lossy()).unwrap();
        // drawn on: what is under it is kept with it, until nothing is drawn on it any more
        let files = || std::fs::read_dir(dir()).unwrap().count();
        let (under, drawn, more) = ([1u8, 2, 3, 0, 5, 6, 7, 255], [9u8; 8], [8u8; 8]);
        let n = files();
        assert!(load_under(7).is_none());
        assert!(overwrite(7, &drawn, 2, 1, Some(&under)));
        assert_eq!((load_under(7), files()), (Some((under.to_vec(), 2, 1)), n + 1));
        assert!(overwrite(7, &more, 2, 1, Some(&under)));
        assert_eq!((load_under(7), files()), (Some((under.to_vec(), 2, 1)), n + 1));
        assert_eq!(load_file(&path_of(7).to_string_lossy()).unwrap().0, more);
        // copied a few times at once: there is one of it
        let copies: Vec<_> = (0..6).map(|_| (new_id(), more)).map(|(id, px)| std::thread::spawn(move || store(id, px.to_vec(), 1, 2, false, None))).collect();
        copies.into_iter().for_each(|t| assert!(t.join().unwrap()));
        assert_eq!((items().len(), files()), (2, n + 2));
        delete(&items()[0]); // (not `remove`: nothing of a test belongs in the Recycle Bin)
        ITEMS.lock().unwrap().retain(|i| i.id == 7);
        assert_eq!((items().len(), items()[0].id, files()), (1, 7, n + 1));
        // a GIF is kept whole, once, and what is edited is another image
        let gif = crate::ezgif::made_up(2);
        assert!(add_gif(new_id(), &gif) && add_gif(new_id(), &gif));
        let it = items()[0].clone();
        assert_eq!((it.gif, it.w, it.h, items().len(), files()), (true, 2, 1, 2, n + 3));
        assert_eq!(std::fs::read(file_for(it.id).0).unwrap(), gif);
        assert_eq!(load_file(&path_of(it.id).to_string_lossy()).unwrap().0, [0, 0, 255, 255, 0, 0, 255, 255]);
        assert!(overwrite(it.id, &more, 2, 1, None));
        assert!(items().len() == 3 && !items()[0].gif && is_gif(it.id) && gif_path(it.id).exists());
        ITEMS.lock().unwrap().clear();
        load_index();
        assert!(items().len() == 3 && is_gif(it.id));
        for i in items().iter().filter(|i| i.id != 7) {
            delete(i);
        }
        ITEMS.lock().unwrap().retain(|i| i.id == 7);
        assert_eq!(files(), n + 1);
        // it goes when the image does
        delete(&items()[0]);
        assert_eq!(files(), n - 1);
        assert!(overwrite(7, &more, 2, 1, Some(&under)));
        assert!(overwrite(7, &px, 2, 1, None));
        assert!(load_under(7).is_none() && files() == n);
        let kept = items();
        // deleted while the editor has it open
        std::fs::remove_file(path_of(7)).unwrap();
        ITEMS.lock().unwrap().clear();
        assert!(overwrite(7, &px, 2, 1, None));
        let back = (items().len(), path_of(7).is_file());
        // nowhere to write it: says so
        std::fs::remove_dir_all(&root).unwrap();
        let lost = overwrite(7, &px, 2, 1, Some(&px));
        ITEMS.lock().unwrap().clear();
        assert_eq!(again, (px.to_vec(), 2, 1));
        assert_eq!((kept.len(), kept[0].w, kept[0].h, kept[0].pinned), (1, 2, 1, true));
        assert_eq!(back, (1, true));
        assert!(!lost);
    }
}

/// Memory for the clipboard, filled by `f`.
unsafe fn global(size: usize, f: impl FnOnce(&mut [u8])) -> Option<HGLOBAL> {
    let g = GlobalAlloc(GMEM_MOVEABLE, size).ok()?;
    let p = GlobalLock(g) as *mut u8;
    if p.is_null() {
        let _ = GlobalFree(Some(g));
        return None;
    }
    let dst = std::slice::from_raw_parts_mut(p, size);
    dst.fill(0);
    f(dst);
    let _ = GlobalUnlock(g);
    Some(g)
}

/// BGRA pixels as a 32-bit DIB.
unsafe fn dib(px: &[u8], w: u32, h: u32) -> Option<HGLOBAL> {
    let stride = (w * 4) as usize;
    global(40 + stride * h as usize, |dst| {
        dst[0..4].copy_from_slice(&40u32.to_le_bytes());
        dst[4..8].copy_from_slice(&(w as i32).to_le_bytes());
        dst[8..12].copy_from_slice(&(h as i32).to_le_bytes()); // bottom-up: what every app reads
        dst[12..14].copy_from_slice(&1u16.to_le_bytes());
        dst[14..16].copy_from_slice(&32u16.to_le_bytes());
        for y in 0..h as usize {
            let src = &px[(h as usize - 1 - y) * stride..][..stride];
            dst[40 + y * stride..40 + (y + 1) * stride].copy_from_slice(src);
        }
    })
}

/// A file, as copying it in Explorer gives it (a DROPFILES and its path).
unsafe fn file_drop(path: &std::path::Path) -> Option<HGLOBAL> {
    let p: Vec<u8> = wide(&path.to_string_lossy()).into_iter().flat_map(u16::to_le_bytes).collect();
    // (one more NUL after the last path)
    global(20 + p.len() + 2, |dst| {
        dst[0] = 20; // where the paths start
        dst[16] = 1; // they are UTF-16
        dst[20..20 + p.len()].copy_from_slice(&p);
    })
}

/// Put these on the clipboard, without the watcher adding them again.
unsafe fn put(what: &[(u16, HGLOBAL)]) -> bool {
    let hwnd = HWND(CLIP_HWND.load(Ordering::Relaxed) as *mut c_void);
    if OpenClipboard(Some(hwnd)).is_err() {
        for (_, g) in what {
            let _ = GlobalFree(Some(*g));
        }
        return false;
    }
    let _ = EmptyClipboard();
    for (fmt, g) in what {
        if SetClipboardData(*fmt as u32, Some(HANDLE(g.0))).is_err() {
            let _ = GlobalFree(Some(*g));
        }
    }
    let _ = CloseClipboard();
    OWN_SEQ.store(GetClipboardSequenceNumber(), Ordering::Relaxed);
    true
}

/// BGRA pixels as they go on the clipboard. See-through ones go as a PNG too, and the plain picture
/// is on white then: many programs don't look at the transparency in it, and show black there.
unsafe fn as_formats(px: &[u8], w: u32, h: u32) -> Vec<(u16, HGLOBAL)> {
    let px = &px[..(w * h * 4) as usize];
    let mut what = Vec::new();
    let mut flat = None;
    if px.iter().skip(3).step_by(4).any(|a| *a < 255) {
        if let Some(g) = png(px, w, h).ok().and_then(|b| global(b.len(), |dst| dst.copy_from_slice(&b))) {
            what.push((RegisterClipboardFormatW(w!("PNG")) as u16, g));
            flat = Some(on_white(px));
        }
    }
    what.extend(dib(flat.as_deref().unwrap_or(px), w, h).map(|g| (CF_DIB.0, g)));
    what
}

fn on_white(px: &[u8]) -> Vec<u8> {
    let mix = |c: u8, a: u8| ((c as u32 * a as u32 + 255 * (255 - a as u32) + 127) / 255) as u8;
    px.chunks_exact(4).flat_map(|p| [mix(p[0], p[3]), mix(p[1], p[3]), mix(p[2], p[3]), 255]).collect()
}

/// Put BGRA pixels on the clipboard without the watcher re-adding them.
pub unsafe fn copy_pixels(px: &[u8], w: u32, h: u32) {
    let what = as_formats(px, w, h);
    if !what.is_empty() {
        put(&what);
    }
}

#[test]
fn a_see_through_picture_is_copied_as_png_and_on_white() {
    unsafe {
        let _ = CoInitializeEx(None, COINIT_MULTITHREADED);
        let bytes = |g: HGLOBAL| {
            let b = std::slice::from_raw_parts(GlobalLock(g) as *const u8, GlobalSize(g)).to_vec();
            let _ = GlobalUnlock(g);
            let _ = GlobalFree(Some(g));
            b
        };
        let px = [0, 0, 0, 0, 10, 20, 30, 255, 0, 0, 0, 128];
        let what = as_formats(&px, 3, 1);
        assert_eq!(what.len(), 2);
        assert_eq!(load_bytes(&bytes(what[0].1)), Some((px.to_vec(), 3, 1)));
        assert_eq!(parse_dib(&bytes(what[1].1)), Some((vec![255, 255, 255, 255, 10, 20, 30, 255, 127, 127, 127, 255], 3, 1)));
        // an ordinary one is just the picture
        let what = as_formats(&[1, 2, 3, 255], 1, 1);
        assert_eq!(what.len(), 1);
        assert_eq!(parse_dib(&bytes(what[0].1)), Some((vec![1, 2, 3, 255], 1, 1)));
    }
}

/// A text for the clipboard.
unsafe fn text_of(s: &str) -> Option<HGLOBAL> {
    let b: Vec<u8> = wide(s).into_iter().flat_map(u16::to_le_bytes).collect();
    global(b.len(), |dst| dst.copy_from_slice(&b))
}

#[test]
fn a_copied_gif_is_a_file_to_paste() {
    unsafe {
        let path = PathBuf::from("C:\\Ünï\\12.gif");
        let g = file_drop(&path).unwrap();
        let drop = HDROP(g.0);
        assert_eq!(DragQueryFileW(drop, u32::MAX, None), 1);
        let mut buf = [0u16; 64];
        let n = DragQueryFileW(drop, 0, Some(&mut buf)) as usize;
        assert_eq!(String::from_utf16_lossy(&buf[..n]), path.to_string_lossy());
        let _ = GlobalFree(Some(g));
    }
}

unsafe extern "system" fn clip_proc(hwnd: HWND, msg: u32, wp: WPARAM, lp: LPARAM) -> LRESULT {
    match msg {
        WM_CLIPBOARDUPDATE => {
            RETRIES.with(|r| *r.borrow_mut() = 0);
            if !grab(hwnd) {
                SetTimer(Some(hwnd), TIMER_RETRY, 60, None);
            }
            LRESULT(0)
        }
        WM_TIMER if wp.0 == TIMER_RETRY => {
            let n = RETRIES.with(|r| {
                *r.borrow_mut() += 1;
                *r.borrow()
            });
            if grab(hwnd) || n >= 10 {
                let _ = KillTimer(Some(hwnd), TIMER_RETRY);
            }
            LRESULT(0)
        }
        WM_TIMER if wp.0 == TIMER_EXPIRE => {
            if EXPIRE_MIN.load(Ordering::Relaxed) > 0 {
                std::thread::spawn(|| {
                    if let Ok(mut g) = ITEMS.lock() {
                        let n = g.len();
                        prune(&mut g);
                        if g.len() != n {
                            save_index(&g);
                        }
                    }
                });
            }
            LRESULT(0)
        }
        m if m == WM_APP + 1 => {
            crate::taskbar::ez_changed();
            LRESULT(0)
        }
        WM_SNIPPED => {
            if !crate::ezsnip::wait_for_fade(wp.0 as u64) {
                crate::ezedit::open(wp.0 as u64);
            }
            LRESULT(0)
        }
        WM_MEDIA => {
            let m = MEDIA.lock().ok().and_then(|mut m| m.take());
            if let Some((file, link)) = m.filter(|_| GetClipboardSequenceNumber() == lp.0 as u32) {
                if let Some(g) = file_drop(&file) {
                    let mut what = vec![(CF_HDROP.0, g)];
                    what.extend(text_of(&link).map(|g| (CF_UNICODETEXT.0, g)));
                    put(&what);
                }
            }
            LRESULT(0)
        }
        WM_FETCHED => {
            // ready to paste, unless something else was copied meanwhile
            let link = LINK.lock().ok().and_then(|mut l| l.take_if(|l| l.0 == wp.0 as u64));
            if GetClipboardSequenceNumber() == lp.0 as u32 {
                copy_with(wp.0 as u64, link.map(|l| l.1).as_deref());
            }
            LRESULT(0)
        }
        _ => DefWindowProcW(hwnd, msg, wp, lp),
    }
}

/// Freeze the screen and let the user pick what to keep (see ezsnip), after the delay if there is
/// one. Asked for again during the countdown, that stops.
pub unsafe fn snip() {
    if crate::ezdelay::cancel() {
        return;
    }
    match crate::ezdelay::secs() {
        0 => crate::ezsnip::snip(),
        secs => crate::ezdelay::start(secs),
    }
}

/// Send files to the Recycle Bin, in one go.
fn recycle(files: &[PathBuf]) -> bool {
    // each NUL terminated, and one more at the end, as SHFileOperation wants
    let mut from: Vec<u16> = files.iter().flat_map(|p| wide(&p.to_string_lossy())).collect();
    from.push(0);
    let mut op = windows::Win32::UI::Shell::SHFILEOPSTRUCTW {
        wFunc: windows::Win32::UI::Shell::FO_DELETE,
        pFrom: PCWSTR(from.as_ptr()),
        fFlags: (windows::Win32::UI::Shell::FOF_ALLOWUNDO
            | windows::Win32::UI::Shell::FOF_NOCONFIRMATION
            | windows::Win32::UI::Shell::FOF_SILENT
            | windows::Win32::UI::Shell::FOF_NOERRORUI).0 as u16,
        ..Default::default()
    };
    files.is_empty() || unsafe { windows::Win32::UI::Shell::SHFileOperationW(&mut op) == 0 }
}

/// Send an image to the Recycle Bin and drop it from the list.
pub fn remove(id: u64) {
    let hash = ITEMS.lock().ok().and_then(|g| g.iter().find(|i| i.id == id).map(|i| i.hash));
    let files = files_of(id, hash);
    if !recycle(&files) {
        for f in &files {
            let _ = std::fs::remove_file(f);
        }
    }
    if let Ok(mut g) = ITEMS.lock() {
        g.retain(|i| i.id != id);
        save_index(&g);
    }
}

/// A `tw` x `th` thumbnail with the whole image in the middle of it, in its own proportions (the
/// rest is see-through), straight ARGB.
pub unsafe fn thumb(id: u64, tw: i32, th: i32) -> Option<Vec<u32>> {
    let (px, w, h) = fitted(&path_of(id).to_string_lossy(), tw, th)?;
    Some(centered(&px, w, h, tw, th))
}

/// `px` (w x h) in the middle of a see-through `tw` x `th` box that it fits in.
pub(crate) fn centered(px: &[u32], w: i32, h: i32, tw: i32, th: i32) -> Vec<u32> {
    let mut out = vec![0u32; (tw * th) as usize];
    let (l, t) = ((tw - w) / 2, (th - h) / 2);
    for y in 0..h {
        let i = ((t + y) * tw + l) as usize;
        out[i..i + w as usize].copy_from_slice(&px[(y * w) as usize..((y + 1) * w) as usize]);
    }
    out
}

/// An image file scaled to fit `mw` x `mh` (never enlarged), straight ARGB, with its size.
unsafe fn fitted(path: &str, mw: i32, mh: i32) -> Option<(Vec<u32>, i32, i32)> {
    let f: IWICImagingFactory = CoCreateInstance(&CLSID_WICImagingFactory, None, CLSCTX_INPROC_SERVER).ok()?;
    let wp = wide(path);
    let dec = f.CreateDecoderFromFilename(PCWSTR(wp.as_ptr()), None, GENERIC_READ, WICDecodeMetadataCacheOnDemand).ok()?;
    let frame = dec.GetFrame(0).ok()?;
    let (mut w, mut h) = (0u32, 0u32);
    frame.GetSize(&mut w, &mut h).ok()?;
    if w == 0 || h == 0 {
        return None;
    }
    let k = (mw as f64 / w as f64).min(mh as f64 / h as f64).min(1.0);
    let (tw, th) = (((w as f64 * k).round() as i32).max(1), ((h as f64 * k).round() as i32).max(1));
    let sc = f.CreateBitmapScaler().ok()?;
    sc.Initialize(&frame, tw as u32, th as u32, WICBitmapInterpolationModeFant).ok()?;
    let conv = f.CreateFormatConverter().ok()?;
    conv.Initialize(&sc, &GUID_WICPixelFormat32bppBGRA, WICBitmapDitherTypeNone, None, 0.0, WICBitmapPaletteTypeCustom).ok()?;
    let mut buf = vec![0u32; (tw * th) as usize];
    let bytes = std::slice::from_raw_parts_mut(buf.as_mut_ptr() as *mut u8, buf.len() * 4);
    conv.CopyPixels(std::ptr::null(), (tw * 4) as u32, bytes).ok()?;
    Some((buf, tw, th))
}

/// Put a stored image on the clipboard. A GIF goes as its file, which moves wherever that is pasted;
/// what doesn't take files gets the first frame.
pub unsafe fn copy_image(id: u64) -> bool {
    copy_with(id, None)
}

/// The same, with the link it came from for where only text can be pasted (an address bar).
unsafe fn copy_with(id: u64, link: Option<&str>) -> bool {
    let link = || link.and_then(|l| text_of(l)).map(|g| (CF_UNICODETEXT.0, g));
    let img = load_file(&path_of(id).to_string_lossy());
    if is_gif(id) {
        let Some(file) = file_drop(&gif_path(id)) else { return false };
        let mut what = vec![(CF_HDROP.0, file)];
        what.extend(img.and_then(|(px, w, h)| dib(&px, w, h)).map(|g| (CF_DIB.0, g)));
        what.extend(link());
        return put(&what);
    }
    let Some((px, w, h)) = img else { return false };
    let mut what = as_formats(&px, w, h);
    what.extend(link());
    put(&what)
}

/// The file of an image to give away: the GIF when it is one.
fn file_for(id: u64) -> (PathBuf, &'static str) {
    if is_gif(id) { (gif_path(id), "gif") } else { (path_of(id), "png") }
}

/// Save a copy of a stored image in Downloads ("EZ Image 2026-12-18 161502.png").
pub fn download(id: u64) -> bool {
    let (src, ext) = file_for(id);
    let base = std::env::var("USERPROFILE").unwrap_or_else(|_| ".".into());
    let dir = PathBuf::from(base).join("Downloads");
    let st = unsafe { windows::Win32::System::SystemInformation::GetLocalTime() };
    let stem = format!("EZ Image {:04}-{:02}-{:02} {:02}{:02}{:02}", st.wYear, st.wMonth, st.wDay, st.wHour, st.wMinute, st.wSecond);
    let mut dst = dir.join(format!("{stem}.{ext}"));
    let mut n = 2;
    while dst.exists() {
        dst = dir.join(format!("{stem} ({n}).{ext}"));
        n += 1;
    }
    std::fs::copy(src, dst).is_ok()
}

/// Pause or resume keeping copied images (saved in the settings).
pub fn set_paused(on: bool) {
    PAUSED.store(on, Ordering::Relaxed);
    crate::config::ini_set("ez_paused", if on { "true" } else { "false" });
}

/// Pin an image (pinned ones never expire and don't count towards the limit), or unpin it.
pub fn set_pinned(id: u64, on: bool) {
    if let Ok(mut g) = ITEMS.lock() {
        if let Some(it) = g.iter_mut().find(|i| i.id == id) {
            it.pinned = on;
        }
        save_index(&g);
    }
}

/// Send every image that isn't pinned to the Recycle Bin, in one go.
pub fn clear_unpinned() {
    let gone: Vec<(u64, u64)> = ITEMS.lock().map(|g| g.iter().filter(|i| !i.pinned).map(|i| (i.id, i.hash)).collect()).unwrap_or_default();
    if gone.is_empty() {
        return;
    }
    recycle(&gone.iter().flat_map(|(id, hash)| files_of(*id, Some(*hash))).collect::<Vec<_>>());
    if let Ok(mut g) = ITEMS.lock() {
        g.retain(|i| !gone.iter().any(|(id, _)| *id == i.id));
        save_index(&g);
    }
}

/// Drag a stored image out (into a chat, a folder, an editor...) as its file. Blocks until
/// the drop; must be called while the mouse button is down.
pub unsafe fn drag_out(hwnd: HWND, id: u64) {
    use windows::Win32::System::Com::IDataObject;
    use windows::Win32::UI::Shell::{IShellItem, SHCreateItemFromParsingName, SHDoDragDrop, BHID_DataObject};
    let _ = windows::Win32::System::Ole::OleInitialize(None);
    let wp = wide(&file_for(id).0.to_string_lossy());
    let Ok(item) = SHCreateItemFromParsingName::<_, _, IShellItem>(PCWSTR(wp.as_ptr()), None) else { return };
    let Ok(data) = item.BindToHandler::<_, IDataObject>(None, &BHID_DataObject) else { return };
    let _ = SHDoDragDrop(Some(hwnd), &data, None, windows::Win32::System::Ole::DROPEFFECT_COPY);
}

/// Replace a stored image with edited pixels; its "last edited" time is now. `under` is the same
/// picture without what was drawn on it, when there is something drawn (see `under_path`). A GIF
/// stays as it is: the edited frame of it becomes an image of its own.
pub unsafe fn overwrite(id: u64, px: &[u8], w: u32, h: u32, under: Option<&[u8]>) -> bool {
    let id = if is_gif(id) { new_id() } else { id };
    let hash = fnv(px);
    let old = ITEMS.lock().ok().and_then(|g| g.iter().find(|i| i.id == id).map(|i| i.hash));
    let layer = under_path(id, hash);
    // written beside it first: a failure halfway leaves the picture that was there
    let (tmp, tmp_under) = (dir().join(format!("{id}.new")), dir().join(format!("{id}.under.new")));
    let done = std::thread::scope(|s| {
        // (each takes a while for a big picture: side by side)
        let second = under.map(|u| {
            let to = &tmp_under;
            s.spawn(move || {
                let _ = CoInitializeEx(None, COINIT_MULTITHREADED);
                save_png(to, u, w, h).map_err(|e| e.to_string())
            })
        });
        let first = save_png(&tmp, px, w, h).map_err(|e| e.to_string());
        let second = second.map_or(Ok(()), |t| t.join().unwrap_or_else(|_| Err("stopped halfway".into())));
        first.and(second)
    });
    // the layer goes first, under a name that only fits the new picture: whenever this stops, the
    // picture that is there never gets a layer of another one
    let done = done
        .and_then(|_| if under.is_some() { std::fs::rename(&tmp_under, &layer).map_err(|e| e.to_string()) } else { Ok(()) })
        .and_then(|_| std::fs::rename(&tmp, path_of(id)).map_err(|e| e.to_string()));
    if let Err(e) = done {
        log(&format!("ezimage: {id} not saved ({e})"));
        let _ = std::fs::remove_file(&tmp);
        let _ = std::fs::remove_file(&tmp_under);
        if old != Some(hash) {
            let _ = std::fs::remove_file(&layer);
        }
        return false;
    }
    if let Some(old) = old.filter(|o| *o != hash || under.is_none()) {
        let _ = std::fs::remove_file(under_path(id, old));
    }
    crate::ezgallery::forget_thumb(id);
    if let Ok(mut g) = ITEMS.lock() {
        match g.iter_mut().find(|i| i.id == id) {
            Some(it) => (it.w, it.h, it.hash) = (w, h, hash),
            // it was deleted while it was being edited: the edited one is kept
            None => g.push(Item { id, w, h, hash, pinned: false, snip: false, gif: false }),
        }
        save_index(&g);
    }
    changed();
    true
}
