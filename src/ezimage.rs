//! EZ Image: the recent-images store, the clipboard watcher that fills it, and the snip overlay.
//!
//! Images live as PNGs in %APPDATA%\AWM\ezimage, with `index.txt` (one line per image:
//! `id w h hash pinned snip`). An image's "last edited" time is its file's modified time. One that
//! was drawn on has a second file: the same picture without the drawings (`under_path`).
//! Copying an image (or an image file, unless turned off) adds it; a snip adds it and copies it.
use std::cell::RefCell;
use std::ffi::c_void;
use std::path::PathBuf;
use std::sync::atomic::{AtomicBool, AtomicU32, Ordering};
use std::sync::Mutex;
use std::time::{Duration, SystemTime, UNIX_EPOCH};

use windows::core::{w, PCWSTR};
use windows::Win32::Foundation::*;
use windows::Win32::Graphics::Imaging::*;
use windows::Win32::System::Com::*;
use windows::Win32::System::DataExchange::*;
use windows::Win32::System::Memory::*;
use windows::Win32::System::Ole::{CF_DIB, CF_DIBV5, CF_HDROP};
use windows::Win32::UI::Shell::{DragQueryFileW, HDROP};
use windows::Win32::UI::WindowsAndMessaging::*;

use crate::util::log;

/// The module is on (clipboard watching and the taskbar's scissors button).
pub static ENABLED: AtomicBool = AtomicBool::new(true);
/// Copied image files (Explorer's Ctrl+C on a .png...) are added too.
pub static FILES: AtomicBool = AtomicBool::new(true);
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

/// The files there are of an image.
fn files_of(id: u64, hash: Option<u64>) -> Vec<PathBuf> {
    [Some(path_of(id)), hash.map(|h| under_path(id, h))].into_iter().flatten().filter(|p| p.exists()).collect()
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

fn now_id() -> u64 {
    SystemTime::now().duration_since(UNIX_EPOCH).map(|d| d.as_millis() as u64).unwrap_or(0)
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
    let mut v = Vec::new();
    for line in txt.lines() {
        let f: Vec<&str> = line.split_whitespace().collect();
        if f.len() < 6 {
            continue;
        }
        let (Ok(id), Ok(w), Ok(h), Ok(hash)) = (f[0].parse(), f[1].parse(), f[2].parse(), u64::from_str_radix(f[3], 16)) else { continue };
        if !path_of(id).exists() {
            continue;
        }
        v.push(Item { id, w, h, hash, pinned: f[4] == "1", snip: f[5] == "1" });
    }
    if let Ok(mut g) = ITEMS.lock() {
        *g = v;
    }
}

fn save_index(v: &[Item]) {
    let mut s = String::new();
    for it in v {
        s.push_str(&format!("{} {} {} {:x} {} {}\n", it.id, it.w, it.h, it.hash, it.pinned as u8, it.snip as u8));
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
    std::thread::spawn(move || unsafe {
        let hash = fnv(&px);
        let id = now_id();
        let dup = ITEMS.lock().ok().and_then(|g| g.iter().find(|i| i.hash == hash && i.w == w && i.h == h).map(|i| i.id));
        if let Some(old) = dup {
            // already there: bring it to the front under a new id
            let _ = std::fs::rename(path_of(old), path_of(id));
            let _ = std::fs::rename(under_path(old, hash), under_path(id, hash)); // (if it has one)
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
            return;
        }
        let _ = CoInitializeEx(None, COINIT_MULTITHREADED);
        let _ = std::fs::create_dir_all(dir());
        if let Err(e) = save_png(&path_of(id), &px, w, h) {
            log(&format!("ezimage: save failed: {e:?}"));
            return;
        }
        if let Ok(mut g) = ITEMS.lock() {
            g.push(Item { id, w, h, hash, pinned: false, snip });
            prune(&mut g);
            save_index(&g);
        }
        log(&format!("ezimage: added {id} {w}x{h}{}", if snip { " (snip)" } else { "" }));
        changed();
        if snip {
            snipped(id);
        }
    });
}

const WM_SNIPPED: u32 = WM_APP + 2;

/// Tell the UI thread a snip is saved (it opens in the editor, when that is wanted).
fn snipped(id: u64) {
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
    let enc = f.CreateEncoder(&GUID_ContainerFormatPng, std::ptr::null())?;
    enc.Initialize(&st, WICBitmapEncoderNoCache)?;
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
    if !has_dib && !has_files {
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
    if has_dib {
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
            if [".png", ".jpg", ".jpeg", ".bmp", ".gif", ".webp", ".tif", ".tiff", ".ico", ".heic"].iter().any(|e| lower.ends_with(e)) {
                files.push(p);
            }
        }
    }
    let _ = CloseClipboard();
    if let Some((px, w, h)) = img {
        add(px, w, h, false);
    }
    if !files.is_empty() {
        std::thread::spawn(move || unsafe {
            let _ = CoInitializeEx(None, COINIT_MULTITHREADED);
            for f in files.iter().take(8) {
                if let Some((px, w, h)) = load_file(f) {
                    add(px, w, h, false);
                    std::thread::sleep(Duration::from_millis(2)); // distinct ids
                }
            }
        });
    }
    true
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
fn an_edited_image_replaces_the_stored_one_even_if_that_was_deleted_meanwhile() {
    let root = std::env::temp_dir().join(format!("AWM ezimage test {}", std::process::id()));
    std::env::set_var("APPDATA", &root);
    std::fs::create_dir_all(dir()).unwrap();
    unsafe {
        let _ = CoInitializeEx(None, COINIT_MULTITHREADED);
        save_png(&path_of(7), &[255; 4 * 6], 3, 2).unwrap();
        ITEMS.lock().unwrap().push(Item { id: 7, w: 3, h: 2, hash: 0, pinned: true, snip: true });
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

/// Put BGRA pixels on the clipboard (as a 32-bit DIB) without the watcher re-adding them.
pub unsafe fn copy_pixels(px: &[u8], w: u32, h: u32) {
    let hwnd = HWND(CLIP_HWND.load(Ordering::Relaxed) as *mut c_void);
    let stride = (w * 4) as usize;
    let size = 40 + stride * h as usize;
    let Ok(g) = GlobalAlloc(GMEM_MOVEABLE, size) else { return };
    let p = GlobalLock(g) as *mut u8;
    if p.is_null() {
        let _ = GlobalFree(Some(g));
        return;
    }
    let dst = std::slice::from_raw_parts_mut(p, size);
    dst[..40].fill(0);
    dst[0..4].copy_from_slice(&40u32.to_le_bytes());
    dst[4..8].copy_from_slice(&(w as i32).to_le_bytes());
    dst[8..12].copy_from_slice(&(h as i32).to_le_bytes()); // bottom-up: what every app reads
    dst[12..14].copy_from_slice(&1u16.to_le_bytes());
    dst[14..16].copy_from_slice(&32u16.to_le_bytes());
    for y in 0..h as usize {
        let src = &px[(h as usize - 1 - y) * stride..][..stride];
        dst[40 + y * stride..40 + (y + 1) * stride].copy_from_slice(src);
    }
    let _ = GlobalUnlock(g);
    if OpenClipboard(Some(hwnd)).is_ok() {
        let _ = EmptyClipboard();
        if SetClipboardData(CF_DIB.0 as u32, Some(HANDLE(g.0))).is_err() {
            let _ = GlobalFree(Some(g));
        }
        let _ = CloseClipboard();
        OWN_SEQ.store(GetClipboardSequenceNumber(), Ordering::Relaxed);
    } else {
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
            crate::ezedit::open(wp.0 as u64);
            LRESULT(0)
        }
        _ => DefWindowProcW(hwnd, msg, wp, lp),
    }
}

/// Freeze the screen and let the user pick what to keep (see ezsnip).
pub unsafe fn snip() {
    crate::ezsnip::snip();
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

/// Put a stored image on the clipboard.
pub unsafe fn copy_image(id: u64) -> bool {
    match load_file(&path_of(id).to_string_lossy()) {
        Some((px, w, h)) => {
            copy_pixels(&px, w, h);
            true
        }
        None => false,
    }
}

/// Save a copy of a stored image in Downloads ("EZ Image 2026-12-18 161502.png").
pub fn download(id: u64) -> bool {
    let base = std::env::var("USERPROFILE").unwrap_or_else(|_| ".".into());
    let dir = PathBuf::from(base).join("Downloads");
    let st = unsafe { windows::Win32::System::SystemInformation::GetLocalTime() };
    let stem = format!("EZ Image {:04}-{:02}-{:02} {:02}{:02}{:02}", st.wYear, st.wMonth, st.wDay, st.wHour, st.wMinute, st.wSecond);
    let mut dst = dir.join(format!("{stem}.png"));
    let mut n = 2;
    while dst.exists() {
        dst = dir.join(format!("{stem} ({n}).png"));
        n += 1;
    }
    std::fs::copy(path_of(id), dst).is_ok()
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

/// Drag a stored image out (into a chat, a folder, an editor...) as its PNG file. Blocks until
/// the drop; must be called while the mouse button is down.
pub unsafe fn drag_out(hwnd: HWND, id: u64) {
    use windows::Win32::System::Com::IDataObject;
    use windows::Win32::UI::Shell::{IShellItem, SHCreateItemFromParsingName, SHDoDragDrop, BHID_DataObject};
    let _ = windows::Win32::System::Ole::OleInitialize(None);
    let wp = wide(&path_of(id).to_string_lossy());
    let Ok(item) = SHCreateItemFromParsingName::<_, _, IShellItem>(PCWSTR(wp.as_ptr()), None) else { return };
    let Ok(data) = item.BindToHandler::<_, IDataObject>(None, &BHID_DataObject) else { return };
    let _ = SHDoDragDrop(Some(hwnd), &data, None, windows::Win32::System::Ole::DROPEFFECT_COPY);
}

/// Replace a stored image with edited pixels; its "last edited" time is now. `under` is the same
/// picture without what was drawn on it, when there is something drawn (see `under_path`).
pub unsafe fn overwrite(id: u64, px: &[u8], w: u32, h: u32, under: Option<&[u8]>) -> bool {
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
            None => g.push(Item { id, w, h, hash, pinned: false, snip: false }),
        }
        save_index(&g);
    }
    changed();
    true
}
