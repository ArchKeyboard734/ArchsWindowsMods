//! The Start popup: a search box over every installed app, plus settings, lock, sign out and
//! power options. It replaces the built-in Start menu when the Start button on the bar is clicked.
use std::cell::{Cell, RefCell};
use std::collections::HashMap;
use std::ffi::c_void;
use std::mem::{size_of, zeroed};
use std::os::windows::process::CommandExt;
use std::path::Path;
use std::sync::atomic::{AtomicBool, AtomicUsize, Ordering};
use std::sync::Mutex;

use windows::Win32::UI::Input::KeyboardAndMouse::{keybd_event, TrackMouseEvent, KEYBD_EVENT_FLAGS, KEYEVENTF_KEYUP, TME_LEAVE, TRACKMOUSEEVENT, VK_LWIN};

use windows::core::{w, Interface, PCWSTR};
use windows::Win32::Foundation::*;
use windows::Win32::Graphics::Gdi::*;
use windows::Win32::Storage::FileSystem::FILE_FLAGS_AND_ATTRIBUTES;
use windows::Win32::Graphics::Imaging::*;
use windows::Win32::System::Com::*;
use windows::Win32::UI::Controls::{IImageList, ILD_TRANSPARENT};
use windows::Win32::UI::Shell::Common::ITEMIDLIST;
use windows::Win32::UI::Shell::{BHID_EnumItems, FOLDERID_AppsFolder, IEnumShellItems, IShellItem, SHGetKnownFolderItem, KF_FLAG_DEFAULT, SIGDN, SIGDN_NORMALDISPLAY, SIGDN_PARENTRELATIVEPARSING, IShellItemImageFactory, SHCreateItemFromParsingName, SIIGBF_BIGGERSIZEOK, SIIGBF_ICONONLY, SHGetFileInfoW, SHGetImageList, SHParseDisplayName, ShellExecuteW, SHFILEINFOW, SHGFI_PIDL, SHGFI_SYSICONINDEX, SHIL_EXTRALARGE};
use windows::Win32::UI::WindowsAndMessaging::*;

use crate::canvas::*;
use crate::taskbar::Edge;
use crate::util::*;

const BG: Col = c(32, 32, 32);
const CARD: Col = c(54, 54, 54);
const ACCENT: Col = c(236, 236, 236); // monochrome, like the taskbar
const WM_MOUSELEAVE: u32 = 0x02A3;
const TEXT: Col = c(242, 242, 242);
const DIM: Col = c(158, 158, 158);
const BORDER: Col = c(74, 74, 74);
const RED: Col = c(255, 128, 128);

// ============================================================================
//  The app list: Start Menu shortcuts, Store apps, desktop shortcuts, Steam and Epic games
// ============================================================================
#[derive(Clone)]
enum Ico {
    /// anything the shell can give an icon for: a path, or `shell:AppsFolder\<AppID>`
    Shell(String),
    /// an image file (Steam keeps a small icon per game in its library cache)
    Jpg(String),
    None,
}

impl Ico {
    fn key(&self) -> Option<String> {
        match self {
            Ico::Shell(p) => Some(p.clone()),
            Ico::Jpg(p) => Some(format!("jpg:{p}")),
            Ico::None => None,
        }
    }
}

#[derive(Clone)]
struct App {
    name: String,
    lname: String,
    /// what to open: a .lnk/.url path, `shell:AppsFolder\<AppID>`, `steam://rungameid/<id>`, ...
    target: String,
    store: bool,
    icon: Ico,
    /// where it comes from ("Steam", "Epic"), shown dimmed at the right of the row
    tag: &'static str,
}

static APPS: Mutex<Vec<App>> = Mutex::new(Vec::new());
static LAST_SCAN: Mutex<f64> = Mutex::new(-1.0e12);

/// Find the registered AppsFolder target for an executable inside a Windows package.
/// Package directories contain a version, while the family name is stable across updates.
pub(crate) fn packaged_target(path: &str) -> Option<String> {
    let normalized = path.replace('/', "\\");
    let lower = normalized.to_ascii_lowercase();
    let marker = "\\windowsapps\\";
    let start = lower.find(marker)? + marker.len();
    let folder = normalized[start..].split('\\').next()?;
    let (name, rest) = folder.split_once('_')?;
    let publisher = rest.rsplit('_').next()?;
    if name.is_empty() || publisher.is_empty() || !rest.contains("__") {
        return None;
    }
    let family = format!("{name}_{publisher}!");
    let apps = APPS.lock().ok()?;
    let mut matches = apps.iter().filter(|a| {
        a.store && a.target.strip_prefix("shell:AppsFolder\\")
            .map(|id| id.to_ascii_lowercase().starts_with(&family.to_ascii_lowercase()))
            .unwrap_or(false)
    });
    let target = matches.next()?.target.clone();
    matches.next().is_none().then_some(target)
}

#[test]
fn packaged_target_survives_app_updates_and_rejects_ambiguous_apps() {
    let mut apps = APPS.lock().unwrap();
    let saved = std::mem::take(&mut *apps);
    add_app(&mut apps, "Example".into(), "shell:AppsFolder\\Example_publisher!App".into(), true, Ico::None, "");
    drop(apps);
    let path = r"C:\Program Files\WindowsApps\Example_2.0.0.0_x64__publisher\app\example.exe";
    assert_eq!(packaged_target(path).as_deref(), Some("shell:AppsFolder\\Example_publisher!App"));
    let mut apps = APPS.lock().unwrap();
    add_app(&mut apps, "Other".into(), "shell:AppsFolder\\Example_publisher!Other".into(), true, Ico::None, "");
    drop(apps);
    assert!(packaged_target(path).is_none());
    *APPS.lock().unwrap() = saved;
}

fn add_app(list: &mut Vec<App>, name: String, target: String, store: bool, icon: Ico, tag: &'static str) {
    let lname = name.to_lowercase();
    if name.is_empty() || lname.contains("uninstall") || list.iter().any(|a| a.lname == lname) {
        return;
    }
    list.push(App { name, lname, target, store, icon, tag });
}

fn scan_dir(dir: &Path, list: &mut Vec<App>, depth: u32) {
    let Ok(rd) = std::fs::read_dir(dir) else { return };
    for e in rd.flatten() {
        let p = e.path();
        if p.is_dir() {
            if depth < 4 {
                scan_dir(&p, list, depth + 1);
            }
        } else if p.extension().map(|x| x.eq_ignore_ascii_case("lnk") || x.eq_ignore_ascii_case("url")).unwrap_or(false) {
            if let Some(stem) = p.file_stem().and_then(|s| s.to_str()) {
                let path = p.to_string_lossy().to_string();
                add_app(list, stem.to_string(), path.clone(), false, Ico::Shell(path), "");
            }
        }
    }
}

fn read_text(p: &Path) -> Option<String> {
    std::fs::read(p).ok().map(|b| String::from_utf8_lossy(&b).to_string())
}

/// The quoted tokens of a Valve key-value line: `"name"   "Terraria"` -> ["name", "Terraria"].
fn vdf_pair(line: &str) -> Option<(&str, &str)> {
    let mut it = line.split('"');
    it.next()?;
    let k = it.next()?;
    it.next()?;
    let v = it.next()?;
    Some((k, v))
}

fn steam_root() -> Option<std::path::PathBuf> {
    unsafe {
        let mut buf = [0u16; 520];
        let mut len = (buf.len() * 2) as u32;
        let r = windows::Win32::System::Registry::RegGetValueW(
            windows::Win32::System::Registry::HKEY_CURRENT_USER,
            w!("Software\\Valve\\Steam"),
            w!("SteamPath"),
            windows::Win32::System::Registry::RRF_RT_REG_SZ,
            None,
            Some(buf.as_mut_ptr() as *mut c_void),
            Some(&mut len),
        );
        if r == ERROR_SUCCESS {
            let n = (len as usize / 2).saturating_sub(1).min(buf.len());
            let s = String::from_utf16_lossy(&buf[..n]).replace('/', "\\");
            let p = std::path::PathBuf::from(s);
            if p.is_dir() {
                return Some(p);
            }
        }
    }
    for var in ["ProgramFiles(x86)", "ProgramFiles"] {
        if let Some(b) = std::env::var_os(var) {
            let p = Path::new(&b).join("Steam");
            if p.is_dir() {
                return Some(p);
            }
        }
    }
    None
}

/// Every installed Steam game (all library folders), launched through `steam://rungameid/<id>`.
fn scan_steam(list: &mut Vec<App>) {
    let Some(root) = steam_root() else { return };
    let mut libs = vec![root.clone()];
    if let Some(t) = read_text(&root.join("steamapps").join("libraryfolders.vdf")) {
        for line in t.lines() {
            if let Some(("path", v)) = vdf_pair(line) {
                let p = std::path::PathBuf::from(v.replace("\\\\", "\\"));
                if p.is_dir() && !libs.contains(&p) {
                    libs.push(p);
                }
            }
        }
    }
    let steam_exe = root.join("steam.exe").to_string_lossy().to_string();
    for lib in libs {
        let Ok(rd) = std::fs::read_dir(lib.join("steamapps")) else { continue };
        for e in rd.flatten() {
            let fname = e.file_name().to_string_lossy().to_string();
            if !(fname.starts_with("appmanifest_") && fname.ends_with(".acf")) {
                continue;
            }
            let Some(t) = read_text(&e.path()) else { continue };
            let (mut id, mut name, mut flags) = (String::new(), String::new(), 0u32);
            for line in t.lines() {
                match vdf_pair(line) {
                    Some(("appid", v)) => id = v.to_string(),
                    Some(("name", v)) => name = v.to_string(),
                    Some(("StateFlags", v)) => flags = v.parse().unwrap_or(0),
                    _ => {}
                }
            }
            let tools = ["redistributable", "proton", "steam linux runtime", "steamworks", "steamvr"];
            let low = name.to_lowercase();
            if id.is_empty() || flags & 4 == 0 || tools.iter().any(|x| low.contains(x)) {
                continue;
            }
            // the icon is the one 40-hex-digit .jpg sitting in the game's library-cache folder
            let cache = root.join("appcache").join("librarycache").join(&id);
            let icon = std::fs::read_dir(&cache)
                .ok()
                .and_then(|rd| {
                    rd.flatten().map(|f| f.path()).find(|p| {
                        let st = p.file_stem().and_then(|s| s.to_str()).unwrap_or("");
                        p.extension().map(|x| x.eq_ignore_ascii_case("jpg")).unwrap_or(false) && st.len() == 40 && st.chars().all(|c| c.is_ascii_hexdigit())
                    })
                })
                .map(|p| Ico::Jpg(p.to_string_lossy().to_string()))
                .unwrap_or_else(|| Ico::Shell(steam_exe.clone()));
            add_app(list, name, format!("steam://rungameid/{id}"), false, icon, "Steam");
        }
    }
}

/// The string value of `"key": "value"` in a JSON text (enough for Epic's manifests).
fn json_str(t: &str, key: &str) -> Option<String> {
    let pat = format!("\"{key}\"");
    let at = t.find(&pat)? + pat.len();
    let rest = t[at..].trim_start().strip_prefix(':')?.trim_start().strip_prefix('"')?;
    let mut out = String::new();
    let mut ch = rest.chars();
    while let Some(c) = ch.next() {
        match c {
            '"' => return Some(out),
            '\\' => match ch.next()? {
                'n' => out.push('\n'),
                't' => out.push('\t'),
                'u' => {
                    let hex: String = ch.by_ref().take(4).collect();
                    out.push(u32::from_str_radix(&hex, 16).ok().and_then(char::from_u32).unwrap_or('?'));
                }
                o => out.push(o),
            },
            c => out.push(c),
        }
    }
    None
}

/// Games installed through the Epic Games launcher.
fn scan_epic(list: &mut Vec<App>) {
    let Some(pd) = std::env::var_os("ProgramData") else { return };
    let Ok(rd) = std::fs::read_dir(Path::new(&pd).join("Epic\\EpicGamesLauncher\\Data\\Manifests")) else { return };
    for e in rd.flatten() {
        if e.path().extension().map(|x| x.eq_ignore_ascii_case("item")).unwrap_or(false) {
            if let Some(t) = read_text(&e.path()) {
                let (Some(name), Some(app), Some(ns), Some(item)) =
                    (json_str(&t, "DisplayName"), json_str(&t, "AppName"), json_str(&t, "CatalogNamespace"), json_str(&t, "CatalogItemId"))
                else {
                    continue;
                };
                if json_str(&t, "MainGameAppName").map(|m| m != app).unwrap_or(false) {
                    continue; // DLC
                }
                let icon = match (json_str(&t, "InstallLocation"), json_str(&t, "LaunchExecutable")) {
                    (Some(dir), Some(exe)) => {
                        let p = Path::new(&dir).join(exe.replace('/', "\\"));
                        if p.exists() {
                            Ico::Shell(p.to_string_lossy().to_string())
                        } else {
                            Ico::None
                        }
                    }
                    _ => Ico::None,
                };
                add_app(list, name, format!("com.epicgames.launcher://apps/{ns}%3A{item}%3A{app}?action=launch&silent=true"), false, icon, "Epic");
            }
        }
    }
}

/// Everything that is a file on disk: Start Menu and desktop shortcuts, Steam, Epic.
fn scan_local() -> Vec<App> {
    let mut list = Vec::new();
    for var in ["ProgramData", "APPDATA"] {
        if let Some(base) = std::env::var_os(var) {
            scan_dir(&Path::new(&base).join("Microsoft\\Windows\\Start Menu\\Programs"), &mut list, 0);
        }
    }
    for (var, sub) in [("USERPROFILE", "Desktop"), ("PUBLIC", "Desktop")] {
        if let Some(base) = std::env::var_os(var) {
            scan_dir(&Path::new(&base).join(sub), &mut list, 3);
        }
    }
    scan_steam(&mut list);
    scan_epic(&mut list);
    list
}

/// Re-reads the shortcut folders and game libraries (cheap), keeping the Store apps we already have.
fn rescan_local() {
    let mut fresh = scan_local();
    if let Ok(mut g) = APPS.lock() {
        for a in g.iter().filter(|a| a.store) {
            add_app(&mut fresh, a.name.clone(), a.target.clone(), true, a.icon.clone(), "");
        }
        fresh.sort_by(|a, b| a.lname.cmp(&b.lname));
        *g = fresh;
    }
    if let Ok(mut t) = LAST_SCAN.lock() {
        *t = now_ms();
    }
    spawn_icons();
}

/// Reads the shortcuts and games right away, then (on a background thread) the Store apps, which
/// have no shortcut files.
pub fn preload() {
    rescan_local();
    std::thread::spawn(|| {
        let found = store_apps();
        if let Ok(mut g) = APPS.lock() {
            for (name, id) in found {
                let target = format!("shell:AppsFolder\\{id}");
                add_app(&mut g, name, target.clone(), true, Ico::Shell(target), "");
            }
            g.sort_by(|a, b| a.lname.cmp(&b.lname));
        }
        spawn_icons();
    });
}

/// (name, AppID) of every Store app, from the shell's Apps folder.
fn store_apps() -> Vec<(String, String)> {
    let mut found = Vec::new();
    unsafe {
        let com = CoInitializeEx(None, COINIT_APARTMENTTHREADED).is_ok();
        let items: windows::core::Result<IEnumShellItems> =
            SHGetKnownFolderItem::<IShellItem>(&FOLDERID_AppsFolder, KF_FLAG_DEFAULT, None)
                .and_then(|folder| folder.BindToHandler(None, &BHID_EnumItems));
        if let Ok(items) = items {
            let text = |item: &IShellItem, form: SIGDN| {
                let p = item.GetDisplayName(form).ok()?;
                let s = p.to_string().ok();
                CoTaskMemFree(Some(p.0 as *const c_void));
                s
            };
            loop {
                let mut next = [None];
                let mut got = 0u32;
                if items.Next(&mut next, Some(&mut got)).is_err() || got == 0 {
                    break;
                }
                let Some(item) = next[0].take() else { break };
                let (Some(name), Some(id)) = (text(&item, SIGDN_NORMALDISPLAY), text(&item, SIGDN_PARENTRELATIVEPARSING)) else { continue };
                // a "!" marks a packaged (Store) app; the rest have shortcut files
                if id.contains('!') {
                    found.push((name, id));
                }
            }
        }
        if com {
            CoUninitialize();
        }
    }
    found
}

/// Indices into the app list that match `q`, best matches first.
fn search(q: &str) -> Vec<usize> {
    let Ok(apps) = APPS.lock() else { return Vec::new() };
    let q = q.trim().to_lowercase();
    if q.is_empty() {
        return (0..apps.len()).collect();
    }
    let spaced = format!(" {q}");
    let first = q.chars().next().unwrap_or(' ');
    let qlen = q.chars().count();
    let qc: Vec<char> = q.chars().collect();
    let allow = typo_allowance(qlen);
    let mut hits: Vec<(u8, usize)> = Vec::new();
    for (i, a) in apps.iter().enumerate() {
        let score = if a.lname.starts_with(&q) {
            0
        } else if a.lname.contains(&spaced) {
            1
        } else if a.lname.contains(&q) {
            2
        } else if qlen >= 3 && !a.tag.is_empty() && a.tag.to_lowercase().starts_with(&q) {
            3 // "steam" lists every Steam game
        } else if qlen >= 2 && a.lname.split_whitespace().any(|wd| wd.starts_with(first)) && {
            // letters in order, starting at a word ("vsc" finds "Visual Studio Code")
            let mut it = a.lname.chars();
            q.chars().all(|ch| it.any(|x| x == ch))
        } {
            4
        } else if let Some(d) = typo_match(&qc, &a.lname, allow) {
            5 + d as u8 // a slip or two ("spotofy", "sptoify", "chrme"): after every exact match, fewest slips first
        } else {
            continue;
        };
        hits.push((score, i));
    }
    hits.sort_by(|a, b| a.0.cmp(&b.0).then_with(|| apps[a.1].lname.cmp(&apps[b.1].lname)));
    hits.into_iter().map(|(_, i)| i).collect()
}

/// How many typing slips a query of `n` letters may have and still find an app (short queries
/// none: almost everything would match).
fn typo_allowance(n: usize) -> usize {
    match n {
        0..=3 => 0,
        4..=6 => 1,
        7..=10 => 2,
        _ => 3,
    }
}

/// The fewest slips (a letter missing, extra or wrong, or two neighbours swapped) between the
/// query and the start of the name or of one of its words, if within `allow`.
fn typo_match(q: &[char], name: &str, allow: usize) -> Option<usize> {
    if allow == 0 {
        return None;
    }
    let t: Vec<char> = name.chars().collect();
    let mut best = usize::MAX;
    for st in 0..t.len() {
        if st > 0 && !matches!(t[st - 1], ' ' | '-' | '_' | '(' | '.' | ':') {
            continue;
        }
        let end = (st + q.len() + allow).min(t.len());
        best = best.min(prefix_dist(q, &t[st..end]));
        if best == 1 {
            break; // can't do better without being an exact match, which is caught earlier
        }
    }
    (best <= allow).then_some(best)
}

/// Edit distance (with swaps of neighbouring letters) from `q` to the closest start of `t`.
fn prefix_dist(q: &[char], t: &[char]) -> usize {
    let m = t.len();
    let mut pp = vec![0usize; m + 1]; // row i-2
    let mut p: Vec<usize> = (0..=m).collect(); // row i-1
    let mut c = vec![0usize; m + 1]; // row i
    for i in 1..=q.len() {
        c[0] = i;
        for j in 1..=m {
            let cost = usize::from(q[i - 1] != t[j - 1]);
            let mut v = (p[j] + 1).min(c[j - 1] + 1).min(p[j - 1] + cost);
            if i > 1 && j > 1 && q[i - 1] == t[j - 2] && q[i - 2] == t[j - 1] {
                v = v.min(pp[j - 2] + 1);
            }
            c[j] = v;
        }
        std::mem::swap(&mut pp, &mut p);
        std::mem::swap(&mut p, &mut c);
    }
    // p is the last row: the distance from q to each start t[..j]; the closest one counts
    p.into_iter().min().unwrap_or(usize::MAX)
}

fn wide(s: &str) -> Vec<u16> {
    s.encode_utf16().chain(std::iter::once(0)).collect()
}

// ============================================================================
//  Icons: loaded on a background thread (the shell can take a while per icon), scaled with WIC
//  to 48x48, then area-averaged down to the exact pixel size the row needs.
// ============================================================================
const ISRC: i32 = 48;
/// key -> ISRC*ISRC premultiplied BGRA pixels (empty when no icon could be made)
static PIX: Mutex<Option<HashMap<String, Vec<u32>>>> = Mutex::new(None);
static PIX_VER: AtomicUsize = AtomicUsize::new(0);
static ICON_RUN: AtomicBool = AtomicBool::new(false);
static ICON_AGAIN: AtomicBool = AtomicBool::new(false);

fn spawn_icons() {
    if ICON_RUN.swap(true, Ordering::SeqCst) {
        ICON_AGAIN.store(true, Ordering::SeqCst);
        return;
    }
    std::thread::spawn(|| unsafe {
        let com = CoInitializeEx(None, COINIT_APARTMENTTHREADED).is_ok();
        loop {
            ICON_AGAIN.store(false, Ordering::SeqCst);
            let todo: Vec<(String, Ico)> = {
                let have = PIX.lock().ok().and_then(|g| g.as_ref().map(|m| m.keys().cloned().collect::<std::collections::HashSet<_>>())).unwrap_or_default();
                let mut seen = std::collections::HashSet::new();
                APPS.lock()
                    .map(|g| g.iter().filter_map(|a| a.icon.key().map(|k| (k, a.icon.clone()))).filter(|(k, _)| !have.contains(k) && seen.insert(k.clone())).collect())
                    .unwrap_or_default()
            };
            for (key, ico) in todo {
                let px = load_icon(&ico).unwrap_or_default();
                if let Ok(mut g) = PIX.lock() {
                    g.get_or_insert_with(HashMap::new).insert(key, px);
                }
                PIX_VER.fetch_add(1, Ordering::SeqCst);
            }
            if !ICON_AGAIN.load(Ordering::SeqCst) {
                break;
            }
        }
        ICON_RUN.store(false, Ordering::SeqCst);
        if com {
            CoUninitialize();
        }
        // a rescan that raced with the exit above
        if ICON_AGAIN.load(Ordering::SeqCst) {
            spawn_icons();
        }
    });
}

/// The shell's 48px icon for a path or `shell:` item.
unsafe fn shell_icon(path: &str) -> Option<HICON> {
    let wp = wide(path);
    let mut pidl: *mut ITEMIDLIST = std::ptr::null_mut();
    SHParseDisplayName(PCWSTR(wp.as_ptr()), None, &mut pidl, 0, None).ok()?;
    let mut sfi: SHFILEINFOW = zeroed();
    let r = SHGetFileInfoW(PCWSTR(pidl as *const u16), FILE_FLAGS_AND_ATTRIBUTES(0), Some(&mut sfi), size_of::<SHFILEINFOW>() as u32, SHGFI_PIDL | SHGFI_SYSICONINDEX);
    CoTaskMemFree(Some(pidl as *const c_void));
    if r == 0 {
        return None;
    }
    let il: IImageList = SHGetImageList(SHIL_EXTRALARGE as i32).ok()?;
    il.GetIcon(sfi.iIcon, ILD_TRANSPARENT.0 as u32).ok()
}

/// A Store app's own logo file, for `shell:AppsFolder\<Family>!<App>`. The shell's image of a
/// Store app is its logo on an opaque square plate (grey or white corners round a rounded logo),
/// so like the Windows taskbar this takes the logo from the package itself: the transparent
/// ("unplated") version, in the size nearest above ISRC.
fn package_logo(target: &str) -> Option<String> {
    use windows::core::PWSTR;
    use windows::Win32::System::Registry::*;
    const REPO: &str = "Software\\Classes\\Local Settings\\Software\\Microsoft\\Windows\\CurrentVersion\\AppModel\\Repository";
    let (family, app) = target.split_once('\\')?.1.split_once('!')?;
    let mut names = Vec::new();
    unsafe {
        let fw = wide(&format!("{REPO}\\Families\\{family}"));
        let mut key = HKEY::default();
        if RegOpenKeyExW(HKEY_CURRENT_USER, PCWSTR(fw.as_ptr()), Some(0), KEY_READ, &mut key) != ERROR_SUCCESS {
            return None;
        }
        for i in 0..64u32 {
            let mut name = [0u16; 256];
            let mut nl = name.len() as u32;
            if RegEnumKeyExW(key, i, Some(PWSTR(name.as_mut_ptr())), &mut nl, None, None, None, None) != ERROR_SUCCESS {
                break;
            }
            names.push(String::from_utf16_lossy(&name[..nl as usize]));
        }
        let _ = RegCloseKey(key);
        // newest version first; a resource-only package has no such app and is passed over
        for full in names.iter().rev() {
            let pw = wide(&format!("{REPO}\\Packages\\{full}"));
            let mut buf = [0u16; 520];
            let mut len = (buf.len() * 2) as u32;
            if RegGetValueW(HKEY_CURRENT_USER, PCWSTR(pw.as_ptr()), w!("PackageRootFolder"), RRF_RT_REG_SZ, None, Some(buf.as_mut_ptr() as *mut c_void), Some(&mut len)) != ERROR_SUCCESS {
                continue;
            }
            let root = String::from_utf16_lossy(&buf[..(len as usize / 2).saturating_sub(1).min(buf.len())]);
            if let Some(p) = manifest_logo(Path::new(&root), app) {
                return Some(p);
            }
        }
    }
    None
}

/// The best Square44x44Logo file of app `app` in the package at `root` (see package_logo).
fn manifest_logo(root: &Path, app: &str) -> Option<String> {
    let xml = std::fs::read(root.join("AppxManifest.xml")).ok()?;
    let xml = String::from_utf8_lossy(&xml);
    // app ids are matched without regard to case (window app ids are often lowercased)
    let id = format!("id=\"{}\"", app.to_lowercase());
    let mut sect = None;
    for (i, _) in xml.match_indices("<Application ") {
        let rest = &xml[i..];
        if rest[..rest.find('>')?].to_lowercase().contains(&id) {
            let end = rest[1..].find("<Application ").map(|e| e + 1).unwrap_or(rest.len());
            sect = Some(&rest[..end]);
            break;
        }
    }
    let s = sect?;
    let k = s.find("Square44x44Logo=\"")? + "Square44x44Logo=\"".len();
    let rel = &s[k..k + s[k..].find('"')?];
    let file = root.join(rel.replace('/', "\\"));
    let dir = file.parent()?;
    let stem = format!("{}.", file.file_stem()?.to_str()?.to_lowercase());
    let ext = format!(".{}", file.extension().and_then(|e| e.to_str()).unwrap_or("png").to_lowercase());
    // (kind, size distance): unplated target sizes first, then plated ones (transparent around
    // the logo too), then scaled ones, then the bare file; the smallest size at or above ISRC
    let mut best: Option<((u8, i32), std::path::PathBuf)> = None;
    for e in std::fs::read_dir(dir).ok()?.flatten() {
        let name = e.file_name().to_string_lossy().to_lowercase();
        let Some(rest) = name.strip_prefix(&stem) else { continue };
        let q = if rest == &ext[1..] { "" } else if let Some(q) = rest.strip_suffix(&ext) { q } else { continue };
        if q.contains("contrast") || q.contains("lightunplated") || q.contains("theme-light") {
            continue;
        }
        let num = |pre: &str| q.split('_').find_map(|p| p.strip_prefix(pre)).and_then(|n| n.parse::<i32>().ok());
        let (kind, size) = if let Some(n) = num("targetsize-") {
            (if q.contains("altform-unplated") { 0 } else { 1 }, n)
        } else if let Some(n) = num("scale-") {
            (2, 44 * n / 100)
        } else if q.is_empty() {
            (3, 44)
        } else {
            continue;
        };
        let dist = if size >= ISRC { size - ISRC } else { 1000 + ISRC - size };
        if best.as_ref().map(|b| (kind, dist) < b.0).unwrap_or(true) {
            best = Some(((kind, dist), e.path()));
        }
    }
    best.map(|b| b.1.to_string_lossy().into_owned())
}

unsafe fn decode_file(f: &IWICImagingFactory, p: &str) -> Option<IWICBitmapSource> {
    let wp = wide(p);
    let dec = f.CreateDecoderFromFilename(PCWSTR(wp.as_ptr()), None, GENERIC_READ, WICDecodeMetadataCacheOnDemand).ok()?;
    dec.GetFrame(0).ok()?.cast().ok()
}

unsafe fn load_icon(ico: &Ico) -> Option<Vec<u32>> {
    let f: IWICImagingFactory = CoCreateInstance(&CLSID_WICImagingFactory, None, CLSCTX_INPROC_SERVER).ok()?;
    let src: IWICBitmapSource = match ico {
        Ico::Jpg(p) => decode_file(&f, p)?,
        Ico::Shell(p) => {
            if p.to_lowercase().starts_with("shell:appsfolder") {
                if let Some(px) = package_logo(p).and_then(|l| decode_file(&f, &l)).and_then(|s| to_pixels(&f, &s)) {
                    return Some(px);
                }
            }
            // Store apps (Settings, Calculator, ...) have no classic icon, or only a blank
            // placeholder, so for them the shell item's own image comes first
            let classic = || {
                shell_icon(p)
                    .and_then(|h| {
                        let bmp = f.CreateBitmapFromHICON(h);
                        let _ = DestroyIcon(h);
                        bmp.ok().and_then(|b| b.cast::<IWICBitmapSource>().ok())
                    })
                    .and_then(|s| to_pixels(&f, &s))
            };
            let item_image = || -> Option<Vec<u32>> {
                let wp = wide(p);
                let item: IShellItemImageFactory = SHCreateItemFromParsingName(PCWSTR(wp.as_ptr()), None).ok()?;
                let hb = item.GetImage(SIZE { cx: ISRC, cy: ISRC }, SIIGBF_ICONONLY | SIIGBF_BIGGERSIZEOK).ok()?;
                let bmp = f.CreateBitmapFromHBITMAP(hb, HPALETTE::default(), WICBitmapUsePremultipliedAlpha);
                let _ = DeleteObject(hb.into());
                to_pixels(&f, &bmp.ok()?.cast::<IWICBitmapSource>().ok()?)
            };
            return if p.to_lowercase().starts_with("shell:appsfolder") { item_image().or_else(classic) } else { classic().or_else(item_image) };
        }
        Ico::None => return None,
    };
    to_pixels(&f, &src)
}

unsafe fn to_pixels(f: &IWICImagingFactory, src: &IWICBitmapSource) -> Option<Vec<u32>> {
    let sc = f.CreateBitmapScaler().ok()?;
    sc.Initialize(src, ISRC as u32, ISRC as u32, WICBitmapInterpolationModeFant).ok()?;
    let conv = f.CreateFormatConverter().ok()?;
    conv.Initialize(&sc, &GUID_WICPixelFormat32bppPBGRA, WICBitmapDitherTypeNone, None, 0.0, WICBitmapPaletteTypeCustom).ok()?;
    let mut buf = vec![0u32; (ISRC * ISRC) as usize];
    let bytes = std::slice::from_raw_parts_mut(buf.as_mut_ptr() as *mut u8, buf.len() * 4);
    conv.CopyPixels(std::ptr::null(), (ISRC * 4) as u32, bytes).ok()?;
    if buf.iter().all(|p| p >> 24 == 0) {
        return None;
    }
    Some(buf)
}

/// Area-average the 48x48 premultiplied source down to t x t, returned as straight ARGB.
fn resample(src: &[u32], t: i32) -> Vec<u32> {
    let n = ISRC as f32;
    let r = n / t as f32;
    let mut out = vec![0u32; (t * t) as usize];
    for dy in 0..t {
        let (y0, y1) = (dy as f32 * r, (dy + 1) as f32 * r);
        for dx in 0..t {
            let (x0, x1) = (dx as f32 * r, (dx + 1) as f32 * r);
            let (mut a, mut rr, mut g, mut b, mut ws) = (0f32, 0f32, 0f32, 0f32, 0f32);
            for sy in (y0.floor() as i32)..(y1.ceil() as i32).min(ISRC) {
                let wy = (y1.min(sy as f32 + 1.0) - y0.max(sy as f32)).max(0.0);
                for sx in (x0.floor() as i32)..(x1.ceil() as i32).min(ISRC) {
                    let w = wy * (x1.min(sx as f32 + 1.0) - x0.max(sx as f32)).max(0.0);
                    let px = src[(sy * ISRC + sx) as usize];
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
    static SCALED: RefCell<HashMap<(String, i32), Vec<u32>>> = RefCell::new(HashMap::new());
}

/// Draws the icon for `key` as a t x t square at (x, y). False when it is not (yet) available.
fn draw_icon(cv: &Canvas, key: &str, x: i32, y: i32, t: i32) -> bool {
    SCALED.with(|sc| {
        let mut sc = sc.borrow_mut();
        let k = (key.to_string(), t);
        if !sc.contains_key(&k) {
            let px = PIX.lock().ok().and_then(|g| g.as_ref().and_then(|m| m.get(key).cloned()));
            match px {
                Some(p) if !p.is_empty() => {
                    sc.insert(k.clone(), resample(&p, t));
                }
                _ => return false,
            }
        }
        let Some(img) = sc.get(&k) else { return false };
        for j in 0..t {
            for i in 0..t {
                let px = img[(j * t + i) as usize];
                let a = (px >> 24) as f32 / 255.0;
                if a > 0.0 {
                    cv.blend(x + i, y + j, px & 0x00FF_FFFF, a);
                }
            }
        }
        true
    })
}

// ============================================================================
//  State
// ============================================================================
#[derive(Clone, Copy, PartialEq)]
enum A {
    App(usize), // position in the results
    Settings,
    Lock,
    SignOut,
    Sleep,
    Hibernate,
    View(u8), // list layout: 0 list, 1 two columns, 2 icons
    Restart,
    Shutdown,
    Search,
}

struct St {
    hwnd: HWND,
    scale: f64,
    back: Back,
    w: i32,
    h: i32,
    query: String,
    caret: usize,  // text cursor, in characters
    anchor: usize, // the other end of the selection (== caret when nothing is selected)
    undo: Vec<(String, usize)>,
    redo: Vec<(String, usize)>,
    typing: bool, // the last edit was typing (a run of typed letters undoes as one step)
    results: Vec<usize>,
    sel: usize,
    first: usize,
    rows_vis: usize,
    rects: Vec<(R, A)>,
    hover: Option<usize>,
    cur: Option<A>, // the option the highlight rests on until another is hovered
    view: u8,
    cols: usize,
    help: Option<A>, // the option under the pointer, explained in the bottom row
    ctx_menu: bool,  // its right-click menu is open (losing focus to it must not close the popup)
    armed: Option<(A, f64)>,
    hov: [f32; 5],
    hov_t: f64,
    follow_sel: bool, // keep the selected row in view (keyboard); off while scrolling with the wheel
    wheel_acc: i32,   // wheel/touchpad delta not yet turned into rows
    rehover: bool,    // after a scroll: pick up the row now under the pointer
    seen: usize, // icon-load counter at the last paint
    f_med: isize,
    f_small: isize,
    f_user: isize,
    f_name: isize,
}

thread_local! {
    static ST: RefCell<Option<St>> = const { RefCell::new(None) };
    static INST: Cell<isize> = const { Cell::new(0) };
    static CLOSED: Cell<f64> = const { Cell::new(-1000.0) };
}

// ----------------------------------------------------------------------------
//  The Windows key: a lone tap opens this popup instead of the built-in Start menu.
//  (Win+<anything> shortcuts are untouched.)
// ----------------------------------------------------------------------------
static WIN_DOWN: AtomicBool = AtomicBool::new(false);
static WIN_OTHER: AtomicBool = AtomicBool::new(false);
pub const MAGIC: usize = 0x4157_4D31; // marks key events we inject ourselves
/// The Start module: the Windows key and the bar's Start button open AWM's Start (off = Windows' own).
pub static ENABLED: AtomicBool = AtomicBool::new(true);
/// The Hibernate button next to Sleep (Settings; off out of the box).
pub static HIBERNATE: AtomicBool = AtomicBool::new(false);

thread_local! {
    /// (when asked, Windows can hibernate)
    static HIB_OK: std::cell::Cell<(f64, bool)> = const { std::cell::Cell::new((-1e9, false)) };
}

/// Hibernate is offered: switched on in Settings, and Windows can hibernate (it can be
/// turned off with powercfg). Asked of Windows at most every few seconds.
fn hibernate_shown() -> bool {
    if !HIBERNATE.load(Ordering::Relaxed) {
        return false;
    }
    let now = now_ms();
    HIB_OK.with(|c| {
        let (t, ok) = c.get();
        if now - t < 5000.0 {
            return ok;
        }
        let ok = unsafe { windows::Win32::System::Power::IsPwrHibernateAllowed() } != 0;
        c.set((now, ok));
        ok
    })
}

/// Hibernation is turned off in Windows (powercfg /hibernate off, or never set up): ask
/// Windows to turn it on. That needs admin, so Windows asks the user first.
pub fn enable_hibernation() {
    unsafe {
        if windows::Win32::System::Power::IsPwrHibernateAllowed() != 0 {
            return;
        }
        crate::util::log("start: asking Windows to turn hibernation on");
        ShellExecuteW(None, w!("runas"), w!("powercfg.exe"), w!("/hibernate on"), PCWSTR::null(), SW_HIDE);
    }
    HIB_OK.with(|c| c.set((-1e9, false))); // look again soon
}

/// Open Windows' own Start menu (a Windows-key tap our hook lets through).
pub fn open_native() {
    unsafe {
        keybd_event(0x5B, 0, KEYBD_EVENT_FLAGS(0), MAGIC);
        keybd_event(0x5B, 0, KEYEVENTF_KEYUP, MAGIC);
    }
}

pub fn is_open() -> bool {
    ST.with(|s| s.try_borrow().map(|b| b.is_some()).unwrap_or(true))
}

unsafe extern "system" fn win_tap_timer(_h: HWND, _m: u32, id: usize, _t: u32) {
    let _ = KillTimer(None, id);
    if !crate::taskbar::open_start_from_key() {
        // no bar to anchor to: let the real Start menu have it
        keybd_event(VK_LWIN.0 as u8, 0, KEYBD_EVENT_FLAGS(0), MAGIC);
        keybd_event(VK_LWIN.0 as u8, 0, KEYEVENTF_KEYUP, MAGIC);
    }
}

unsafe extern "system" fn kbd_proc(code: i32, wp: WPARAM, lp: LPARAM) -> LRESULT {
    if code >= 0 {
        let k = &*(lp.0 as *const KBDLLHOOKSTRUCT);
        if k.dwExtraInfo != MAGIC && ENABLED.load(Ordering::Relaxed) && !crate::util::awm_off() {
            let msg = wp.0 as u32;
            let down = msg == WM_KEYDOWN || msg == WM_SYSKEYDOWN;
            let up = msg == WM_KEYUP || msg == WM_SYSKEYUP;
            if k.vkCode == 0x5B || k.vkCode == 0x5C {
                if down {
                    if !WIN_DOWN.swap(true, Ordering::Relaxed) {
                        WIN_OTHER.store(false, Ordering::Relaxed);
                    }
                } else if up && WIN_DOWN.swap(false, Ordering::Relaxed) && !WIN_OTHER.load(Ordering::Relaxed) {
                    // a lone tap. A dummy key between the press and release stops Windows from
                    // treating it as "open Start".
                    keybd_event(0xE8, 0, KEYBD_EVENT_FLAGS(0), MAGIC);
                    keybd_event(0xE8, 0, KEYEVENTF_KEYUP, MAGIC);
                    if is_open() {
                        SetTimer(None, 0, 1, Some(win_close_timer));
                    } else {
                        SetTimer(None, 0, 1, Some(win_tap_timer));
                    }
                }
            } else if down && WIN_DOWN.load(Ordering::Relaxed) {
                WIN_OTHER.store(true, Ordering::Relaxed);
            }
        }
    }
    CallNextHookEx(None, code, wp, lp)
}

unsafe extern "system" fn win_close_timer(_h: HWND, _m: u32, id: usize, _t: u32) {
    let _ = KillTimer(None, id);
    dismiss();
}

pub unsafe fn install_key_hook(inst: HINSTANCE) {
    match SetWindowsHookExW(WH_KEYBOARD_LL, Some(kbd_proc), Some(inst), 0) {
        Ok(_) => {}
        Err(e) => log(&format!("keyboard hook failed: {e}")),
    }
}

pub fn init(inst: HINSTANCE) {
    unsafe {
        INST.with(|i| i.set(inst.0 as isize));
        let cls = WNDCLASSW {
            lpfnWndProc: Some(start_proc),
            hInstance: inst,
            lpszClassName: w!("AWMStart"),
            hCursor: LoadCursorW(None, IDC_ARROW).unwrap_or_default(),
            // dark, so a moment before the first paint never shows as a white flash
            hbrBackground: CreateSolidBrush(colorref(BG)),
            ..zeroed()
        };
        RegisterClassW(&cls);
    }
}

/// True if the popup was dismissed a moment ago (the click that dismissed it must not re-open it).
pub fn just_closed() -> bool {
    now_ms() - CLOSED.with(|c| c.get()) < 250.0
}

pub fn close() {
    unsafe {
        let hwnd = ST.with(|s| s.try_borrow().ok().and_then(|b| b.as_ref().map(|x| x.hwnd)));
        if let Some(h) = hwnd {
            let _ = DestroyWindow(h);
        }
    }
}

fn with_st<T>(f: impl FnOnce(&mut St) -> T) -> Option<T> {
    ST.with(|s| s.try_borrow_mut().ok().and_then(|mut b| b.as_mut().map(f)))
}

/// Open the popup next to the Start button (`anchor`, screen coordinates).
pub unsafe fn open(anchor: R, edge: Edge, scale: f64) {
    crate::quick::close();
    close();
    // pick up newly installed games and shortcuts (a few milliseconds)
    if now_ms() - LAST_SCAN.lock().map(|t| *t).unwrap_or(0.0) > 20_000.0 {
        rescan_local();
    }
    let inst = HINSTANCE(INST.with(|i| i.get()) as *mut c_void);
    let (w, h) = ((380.0 * scale) as i32, (560.0 * scale) as i32);
    let mons = monitors();
    let mon = mons.get(best_monitor(&mons, anchor)).map(|m| m.full).unwrap_or(R { l: 0, t: 0, r: 1920, b: 1080 });
    let gap = (8.0 * scale) as i32;
    // the whole bar, so the popup sits beside it (not over its second column) and can fly
    // out from behind it
    let bar = crate::popfx::bar_rect_at(anchor).unwrap_or(anchor);
    let (mut x, mut y) = match edge {
        Edge::Left => (bar.r + gap, anchor.t),
        Edge::Right => (bar.l - gap - w, anchor.t),
        Edge::Top => (anchor.l, bar.b + gap),
        Edge::Bottom => (anchor.l, bar.t - gap - h),
    };
    let m = (6.0 * scale) as i32;
    x = x.clamp(mon.l + m, (mon.r - w - m).max(mon.l + m));
    y = y.clamp(mon.t + m, (mon.b - h - m).max(mon.t + m));
    // the fly-out starts tucked behind the bar
    let (sx, sy) = crate::popfx::tucked(edge, bar, x, y, w, h);
    let Ok(hwnd) = CreateWindowExW(WS_EX_TOOLWINDOW | WS_EX_TOPMOST | WS_EX_LAYERED, w!("AWMStart"), w!("AWM start"), WS_POPUP, sx, sy, w, h, None, None, Some(inst), None)
    else {
        return;
    };
    let px = |v: f64| (v * scale).round() as i32;
    let st = St {
        hwnd,
        scale,
        back: Back::new(w, h),
        w,
        h,
        query: String::new(),
        caret: 0,
        anchor: 0,
        undo: Vec::new(),
        redo: Vec::new(),
        typing: false,
        results: search(""),
        sel: 0,
        first: 0,
        rows_vis: 8,
        rects: Vec::new(),
        hover: None,
        cur: None,
        view: crate::config::load().start_view.clamp(0, 2) as u8,
        cols: 1,
        help: None,
        ctx_menu: false,
        armed: None,
        hov: [0.0; 5],
        hov_t: 0.0,
        follow_sel: true,
        wheel_acc: 0,
        rehover: false,
        seen: 0,
        f_med: make_font(px(15.0), 400),
        f_small: make_font(px(12.0), 400),
        f_user: make_font(px(14.0), 600),
        f_name: make_font(px(14.0), 400),
    };
    ST.with(|s| *s.borrow_mut() = Some(st));
    crate::popfx::fly(hwnd, edge, bar, (sx, sy), (x, y));
    let _ = ShowWindow(hwnd, SW_SHOW);
    let _ = UpdateWindow(hwnd); // paint now, before the compositor shows an empty frame
    let _ = SetForegroundWindow(hwnd);
    SetTimer(Some(hwnd), 1, 150, None);
}

// ============================================================================
//  Painting (also rebuilds the hit-test rectangles)
// ============================================================================
unsafe fn text_width(dc: HDC, font: isize, s: &str) -> i32 {
    let old = SelectObject(dc, HGDIOBJ(font as *mut c_void));
    let wt: Vec<u16> = s.encode_utf16().collect();
    let mut sz = SIZE::default();
    let _ = GetTextExtentPoint32W(dc, &wt, &mut sz);
    SelectObject(dc, old);
    sz.cx
}

unsafe fn paint(p: &mut St, hdc: HDC) {
    let s = p.scale as f32;
    let d = |v: f32| (v * s).round() as i32;
    let cv = p.back.canvas();
    let dc = p.back.dc;
    cv.fill(R { l: 0, t: 0, r: p.w, b: p.h }, BORDER);
    // rounded to match the window shape (popfx), with a 1px border following the curve
    cv.rrect(R { l: 1, t: 1, r: p.w - 1, b: p.h - 1 }, ((crate::popfx::RADIUS * p.scale) as f32 - 1.0).max(0.0), BG, 1.0);
    p.rects.clear();
    let pad = d(14.0);
    if let Some((_, t)) = p.armed {
        if now_ms() - t > 3000.0 {
            p.armed = None;
        }
    }

    // search box ----------------------------------------------------------
    let sb = R { l: pad, t: pad, r: p.w - pad, b: pad + d(40.0) };
    cv.rrect(sb, d(8.0) as f32, CARD, 1.0);
    cv.search((sb.l + d(22.0)) as f32, ((sb.t + sb.b) / 2) as f32, d(20.0) as f32, DIM);
    let tx = sb.l + d(42.0);
    let tbox = R { l: tx, t: sb.t, r: sb.r - d(12.0), b: sb.b };
    let (sa, sbn) = sel_range(p);
    let v = qchars(p);
    let wto = |i: usize| -> i32 {
        let s: String = v[..i.min(v.len())].iter().collect();
        if s.is_empty() {
            0
        } else {
            text_width(dc, p.f_med, &s)
        }
    };
    // long text scrolls so the caret stays in view
    let caret_x = wto(p.caret);
    let scroll = (caret_x - (tbox.w() - d(4.0))).max(0);
    let (ct, cb) = (sb.t + d(11.0), sb.b - d(11.0));
    if p.query.is_empty() {
        text(dc, p.f_med, "Search apps", tbox, DIM, DT_LEFT | DT_VCENTER | DT_SINGLELINE);
    } else {
        if sa != sbn {
            let (x0, x1) = ((tx + wto(sa) - scroll).max(tx), (tx + wto(sbn) - scroll).min(tbox.r));
            cv.rrect(R { l: x0, t: ct - d(2.0), r: x1, b: cb + d(2.0) }, 2.0 * s, c(96, 96, 96), 1.0);
        }
        let _ = IntersectClipRect(dc, tbox.l, tbox.t, tbox.r, tbox.b);
        text(dc, p.f_med, &p.query, R { l: tx - scroll, r: tbox.r + 4000, ..tbox }, TEXT, DT_LEFT | DT_VCENTER | DT_SINGLELINE | DT_NOCLIP);
        let _ = SelectClipRgn(dc, None);
    }
    let cx = (tx + caret_x - scroll).min(tbox.r);
    cv.fill(R { l: cx, t: ct, r: cx + d(2.0).max(1), b: cb }, ACCENT);
    p.rects.push((sb, A::Search));

    // bottom: the user row (settings, lock, sign out) and the power options, always shown ------
    let bar_h = d(56.0);
    let chips_h = d(46.0);
    let bar_top = p.h - 1 - bar_h;
    cv.fill(R { l: pad, t: bar_top, r: p.w - pad, b: bar_top + 1 }, BORDER);
    let user = std::env::var("USERNAME").unwrap_or_else(|_| "User".into());
    let av = (d(34.0)) as f32;
    let (acx, acy) = ((pad + d(17.0)) as f32, (bar_top + bar_h / 2) as f32);
    cv.disc(acx, acy, av / 2.0, ACCENT, 1.0);
    let initial: String = user.chars().next().map(|ch| ch.to_uppercase().collect()).unwrap_or_default();
    text(dc, p.f_user, &initial, R { l: acx as i32 - d(17.0), t: acy as i32 - d(17.0), r: acx as i32 + d(17.0), b: acy as i32 + d(17.0) }, c(10, 10, 10), DT_CENTER | DT_VCENTER | DT_SINGLELINE);
    let armed_label = |a: A| match a {
        A::SignOut => Some("Click again to sign out"),
        A::Hibernate => Some("Click again to hibernate"),
        A::Restart => Some("Click again to restart"),
        A::Shutdown => Some("Click again to shut down"),
        _ => None,
    };
    // icon buttons on the right: settings, lock, sign out
    let bsz = d(38.0);
    let btns = [A::Settings, A::Lock, A::SignOut];
    let mut bx = p.w - pad - bsz * btns.len() as i32 - d(2.0) * (btns.len() as i32 - 1);
    let names = R { l: pad + d(44.0), t: bar_top, r: bx - d(8.0), b: bar_top + bar_h };
    // what the row says: a pending confirmation, else what the hovered option does, else the user
    let help = p.help.or(if p.view > 0 { p.cur } else { None }).and_then(|a| help_text(p, a));
    match (p.armed.and_then(|(a, _)| armed_label(a)), help) {
        (Some(t), _) => text(dc, p.f_name, t, names, RED, DT_LEFT | DT_VCENTER | DT_SINGLELINE | DT_END_ELLIPSIS),
        (None, Some(h)) => {
            // up to two lines, centred vertically
            let lines = if text_width(dc, p.f_small, &h) > names.w() { 2 } else { 1 };
            let lh = d(16.0);
            let t = (names.t + names.b) / 2 - lines * lh / 2;
            text(dc, p.f_small, &h, R { l: names.l, t, r: names.r, b: t + lines * lh + 2 }, c(200, 200, 200), DT_LEFT | DT_WORDBREAK | DT_END_ELLIPSIS);
        }
        _ => text(dc, p.f_user, &user, names, TEXT, DT_LEFT | DT_VCENTER | DT_SINGLELINE | DT_END_ELLIPSIS),
    }
    for a in btns {
        let r = R { l: bx, t: bar_top + (bar_h - bsz) / 2, r: bx + bsz, b: bar_top + (bar_h - bsz) / 2 + bsz };
        let (icx, icy, isz) = (((r.l + r.r) / 2) as f32, ((r.t + r.b) / 2) as f32, d(20.0) as f32);
        let armed = p.armed.map(|(x, _)| x) == Some(a);
        let col = if armed { RED } else { TEXT };
        match a {
            A::Settings => cv.gear(icx, icy, isz, col, BG),
            A::Lock => cv.lock(icx, icy, isz, col),
            _ => cv.logout(icx, icy, isz, col),
        }
        p.rects.push((r, a));
        bx += bsz + d(2.0);
    }
    {
        // one rounded group, split into four icon-only segments by thin dividers
        let top = bar_top - chips_h;
        let grp = R { l: pad, t: top + d(2.0), r: p.w - pad, b: top + d(2.0) + d(40.0) };
        let rad = d(8.0) as f32;
        cv.rrect(grp, rad, CARD, 1.0);
        let chips: &[A] = if hibernate_shown() { &[A::Sleep, A::Hibernate, A::Restart, A::Shutdown] } else { &[A::Sleep, A::Restart, A::Shutdown] };
        let n = chips.len() as i32;
        for (i, &a) in chips.iter().enumerate() {
            let i = i as i32;
            let l = grp.l + grp.w() * i / n;
            let r = R { l, t: grp.t, r: grp.l + grp.w() * (i + 1) / n, b: grp.b };
            let armed = p.armed.map(|(x, _)| x) == Some(a);
            if armed {
                // a red segment that keeps the group's outer corners
                let red = c(92, 48, 48);
                cv.rrect(r, if i == 0 || i == n - 1 { rad } else { 0.0 }, red, 1.0);
                if i == 0 {
                    cv.fill(R { l: r.r - d(10.0), ..r }, red);
                } else if i == n - 1 {
                    cv.fill(R { r: r.l + d(10.0), ..r }, red);
                }
            }
            if i > 0 {
                cv.fill(R { l: r.l, t: r.t + d(9.0), r: r.l + 1, b: r.b - d(9.0) }, BG);
            }
            let ic = d(21.0) as f32;
            let col = if armed { RED } else { TEXT };
            let (mx, my) = (((r.l + r.r) / 2) as f32, ((r.t + r.b) / 2) as f32);
            match a {
                A::Sleep => cv.moon(mx, my, ic, col),
                A::Hibernate => cv.snowflake(mx, my, ic, col),
                A::Restart => cv.restart(mx, my, ic, col),
                _ => cv.power(mx, my, ic, col),
            }
            p.rects.push((r, a));
        }
    }

    // header: "All apps" and the three view toggles on the right ------------------------
    let list_top = sb.b + d(32.0);
    let list_bot = bar_top - chips_h - d(4.0);
    let head = R { l: pad, t: sb.b + d(6.0), r: p.w - pad, b: list_top - d(4.0) };
    text(dc, p.f_small, if p.query.trim().is_empty() { "All apps" } else { "Results" }, R { l: head.l + d(4.0), ..head }, DIM, DT_LEFT | DT_VCENTER | DT_SINGLELINE);
    let tw = d(28.0);
    for i in 0..3u8 {
        let l = head.r - (3 - i as i32) * tw - (2 - i as i32) * d(2.0);
        let r = R { l, t: head.t, r: l + tw, b: head.b };
        let on = p.view == i;
        if on {
            cv.rrect(r, d(5.0) as f32, CARD, 1.0);
        }
        let col = TEXT;
        let (mx, my) = (((r.l + r.r) / 2) as f32, ((r.t + r.b) / 2) as f32);
        let lw = 1.6 * s;
        match i {
            0 => {
                for k in -1..=1 {
                    let y = my + k as f32 * 4.5 * s;
                    cv.line(mx - 6.5 * s, y, mx + 6.5 * s, y, lw, col, 1.0);
                }
            }
            1 => {
                for k in -1..=1 {
                    let y = my + k as f32 * 4.5 * s;
                    cv.line(mx - 7.0 * s, y, mx - 1.5 * s, y, lw, col, 1.0);
                    cv.line(mx + 1.5 * s, y, mx + 7.0 * s, y, lw, col, 1.0);
                }
            }
            _ => {
                for (dx, dy) in [(-1, -1), (1, -1), (-1, 1), (1, 1)] {
                    let (qx, qy) = ((mx + dx as f32 * 3.6 * s).round() as i32, (my + dy as f32 * 3.6 * s).round() as i32);
                    let h = (2.6 * s).round() as i32;
                    cv.rrect(R { l: qx - h, t: qy - h, r: qx + h, b: qy + h }, 1.2 * s, col, 1.0);
                }
            }
        }
        p.rects.push((r, A::View(i)));
    }

    // results: a list, two columns, or a grid of icons ------------------------------------
    // icon grid: 32px icons with 5px around each, as many per row as fit (8 at 100%)
    let cols = if p.view == 2 { ((p.w - pad * 2) / d(42.0)).max(1) as usize } else { view_cols(p.view) };
    let row_h = if p.view == 2 { (p.w - pad * 2) / cols as i32 } else { d(30.0) };
    let rows = (((list_bot - list_top) / row_h).max(1)) as usize;
    p.cols = cols;
    p.rows_vis = rows * cols;
    if p.sel >= p.results.len() {
        p.sel = p.results.len().saturating_sub(1);
    }
    // keyboard selection pulls the list along; the wheel scrolls freely
    if p.follow_sel {
        if p.sel < p.first {
            p.first = p.sel / cols * cols;
        }
        if p.sel >= p.first + p.rows_vis {
            p.first = (p.sel / cols + 1 - rows) * cols;
        }
    }
    p.first = (p.first / cols * cols).min(max_first(p));
    p.seen = PIX_VER.load(Ordering::SeqCst);
    if p.results.is_empty() {
        text(dc, p.f_med, "No apps found", R { l: pad, t: list_top, r: p.w - pad, b: list_top + d(40.0) }, DIM, DT_CENTER | DT_VCENTER | DT_SINGLELINE);
    }
    {
        let guard = APPS.lock().ok();
        let apps: &[App] = guard.as_deref().map(|v| v.as_slice()).unwrap_or(&[]);
        let cw = (p.w - pad * 2) / cols as i32;
        for k in 0..p.rows_vis {
            let pos = p.first + k;
            let Some(&ai) = p.results.get(pos) else { break };
            let Some(app) = apps.get(ai) else { break };
            let (col, rw) = ((k % cols) as i32, (k / cols) as i32);
            let l = pad + col * cw;
            let cell = R { l, t: list_top + rw * row_h, r: if col == cols as i32 - 1 { p.w - pad } else { l + cw }, b: list_top + (rw + 1) * row_h };
            let isz = if p.view == 2 { d(32.0) } else { d(20.0) };
            // list views: the same gap left of the icon as above and below it
            let (icx, icy) = if p.view == 2 { ((cell.l + cell.r) / 2, (cell.t + cell.b) / 2) } else { (cell.l + d(5.0) + isz / 2, (cell.t + cell.b) / 2) };
            let drawn = app.icon.key().map(|key| draw_icon(&cv, &key, icx - isz / 2, icy - isz / 2, isz)).unwrap_or(false);
            if !drawn {
                let tile = R { l: icx - isz / 2, t: icy - isz / 2, r: icx - isz / 2 + isz, b: icy - isz / 2 + isz };
                stand_in_icon(&cv, tile, app, s);
            }
            if p.view < 2 {
                let mut name_r = cell.r - d(8.0);
                if p.view == 0 && !app.tag.is_empty() {
                    let tw = text_width(dc, p.f_small, app.tag);
                    text(dc, p.f_small, app.tag, R { l: name_r - tw, t: cell.t, r: name_r, b: cell.b }, DIM, DT_RIGHT | DT_VCENTER | DT_SINGLELINE);
                    name_r -= tw + d(10.0);
                }
                let font = p.f_name;
                text(dc, font, &app.name, R { l: cell.l + d(5.0) + isz + d(9.0), t: cell.t, r: name_r, b: cell.b }, TEXT, DT_LEFT | DT_VCENTER | DT_SINGLELINE | DT_END_ELLIPSIS);
            }
            p.rects.push((cell, A::App(pos)));
        }
    }
    if p.rehover {
        // the list moved under a still pointer: the row it is on now becomes the selection
        p.rehover = false;
        let mut pt = POINT::default();
        if GetCursorPos(&mut pt).is_ok() && ScreenToClient(p.hwnd, &mut pt).as_bool() {
            if let Some((i, (_, a))) = p.rects.iter().enumerate().find(|(_, (r, _))| r.contains(pt.x, pt.y)) {
                if let A::App(pos) = *a {
                    p.hover = Some(i);
                    p.sel = pos;
                    p.cur = Some(*a);
                }
            }
        }
    }
    // scrollbar hint
    if p.results.len() > p.rows_vis {
        let total = p.results.len() as f32;
        let track_h = (list_bot - list_top) as f32;
        let th = (track_h * p.rows_vis as f32 / total).max(d(20.0) as f32);
        let ty = list_top as f32 + (track_h - th) * (p.first as f32 / max_first(p).max(1) as f32).min(1.0);
        cv.rrect(R { l: p.w - d(6.0), t: ty as i32, r: p.w - d(3.0), b: (ty + th) as i32 }, 1.5 * s, c(100, 100, 100), 1.0);
    }

    // gliding highlight: follows the mouse, or the keyboard selection when the mouse is idle
    let now = now_ms();
    let dt = if p.hov_t == 0.0 { 16.0 } else { (now - p.hov_t).clamp(0.0, 50.0) } as f32;
    p.hov_t = now;
    let k = |tau: f32| 1.0 - (-dt / tau).exp();
    let mut busy = false;
    let cur = p.cur;
    let target = cur
        .and_then(|a| p.rects.iter().find(|(_, x)| *x == a).map(|(r, x)| match x {
            // inside the power group the highlight is a pill within the segment
            A::Sleep | A::Hibernate | A::Restart | A::Shutdown => R { l: r.l + d(3.0), t: r.t + d(3.0), r: r.r - d(3.0), b: r.b - d(3.0) },
            _ => *r,
        }))
        .or_else(|| p.rects.iter().find(|(_, a)| *a == A::App(p.sel)).map(|(r, _)| *r));
    match target {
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
        cv.rrect(R { l: h[0].round() as i32, t: h[1].round() as i32, r: h[2].round() as i32, b: h[3].round() as i32 }, d(6.0) as f32, c(255, 255, 255), 0.1 * h[4]);
    }
    if busy {
        SetTimer(Some(p.hwnd), 2, 15, None);
    }
    let _ = hdc;
    crate::popfx::present(p.hwnd, &p.back, p.scale); // layered: shows exactly this frame
}

// ============================================================================
//  Actions
// ============================================================================
fn run_hidden(exe: &str, args: &[&str]) {
    let _ = std::process::Command::new(exe).args(args).creation_flags(0x0800_0000).spawn();
}

unsafe fn launch(app: &App) {
    if app.store {
        crate::taskbar::launch_store(&app.target, launch_icon(app));
    } else {
        let exe = app_exe(app);
        crate::taskbar::launch_process(&app.target, Some(exe.as_deref().unwrap_or(&app.target)), launch_icon(app));
    }
}

unsafe fn perform(a: A, hwnd: HWND, app: Option<App>) {
    match a {
        A::App(_) => {
            dismiss_me(hwnd);
            if let Some(app) = app {
                launch(&app);
            }
        }
        A::Settings => {
            dismiss_me(hwnd);
            crate::sysinfo::open_uri("ms-settings:");
        }
        A::Lock => {
            dismiss_me(hwnd);
            run_hidden("rundll32.exe", &["user32.dll,LockWorkStation"]);
        }
        A::Sleep => {
            dismiss_me(hwnd);
            suspend(false);
        }
        A::Hibernate => {
            dismiss_me(hwnd);
            suspend(true);
        }
        A::SignOut => {
            dismiss_me(hwnd);
            run_hidden("shutdown.exe", &["/l"]);
        }
        A::Restart => {
            dismiss_me(hwnd);
            run_hidden("shutdown.exe", &["/r", "/t", "0"]);
        }
        A::Shutdown => {
            dismiss_me(hwnd);
            run_hidden("shutdown.exe", &["/s", "/t", "0"]);
        }
        A::View(_) | A::Search => {}
    }
}

/// Handle a click or Enter on `a`; returns what to perform once the state borrow is released.
fn activate(p: &mut St, a: A) -> Option<(A, Option<App>)> {
    match a {
        A::View(v) => {
            if p.view != v {
                p.view = v;
                p.follow_sel = true;
                crate::config::ini_set("start_view", &v.to_string());
            }
            None
        }
        A::Search => None,
        A::SignOut | A::Hibernate | A::Restart | A::Shutdown => {
            // these end the session (or power off): the first click only arms them
            let now = now_ms();
            if matches!(p.armed, Some((x, t)) if x == a && now - t < 3000.0) {
                Some((a, None))
            } else {
                p.armed = Some((a, now));
                None
            }
        }
        A::App(pos) => {
            let app = p.results.get(pos).and_then(|&i| APPS.lock().ok().and_then(|g| g.get(i).cloned()));
            Some((a, app))
        }
        other => Some((other, None)),
    }
}

fn retype(p: &mut St) {
    p.results = search(&p.query);
    p.sel = 0;
    p.first = 0;
    p.cur = None;
    p.follow_sel = true;
}

// ============================================================================
//  Window procedure
// ============================================================================
fn xy(lp: LPARAM) -> (i32, i32) {
    ((lp.0 & 0xFFFF) as i16 as i32, ((lp.0 >> 16) & 0xFFFF) as i16 as i32)
}

unsafe extern "system" fn start_proc(hwnd: HWND, msg: u32, wp: WPARAM, lp: LPARAM) -> LRESULT {
    // while it flies back in, it takes no more input
    if crate::popfx::closing(hwnd) && matches!(msg, WM_LBUTTONDOWN | WM_LBUTTONUP | WM_RBUTTONUP | WM_KEYDOWN | WM_CHAR | WM_MOUSEMOVE | WM_MOUSEWHEEL) {
        return LRESULT(0);
    }
    match msg {
        WM_ERASEBKGND => DefWindowProcW(hwnd, msg, wp, lp), // fills with the dark class brush
        WM_PAINT => {
            let mut ps = PAINTSTRUCT::default();
            let hdc = BeginPaint(hwnd, &mut ps);
            with_st(|p| paint(p, hdc));
            let _ = EndPaint(hwnd, &ps);
            LRESULT(0)
        }
        WM_TIMER => {
            if wp.0 == 2 {
                let _ = KillTimer(Some(hwnd), 2);
                let _ = InvalidateRect(Some(hwnd), None, false);
            } else if with_st(|p| p.ctx_menu).unwrap_or(false) && !crate::quick::is_open() {
                // the right-click menu went away without a choice: close too if focus moved on
                with_st(|p| p.ctx_menu = false);
                if GetForegroundWindow() != hwnd {
                    dismiss_me(hwnd);
                }
            } else if with_st(|p| p.seen != PIX_VER.load(Ordering::SeqCst) || p.armed.is_some()).unwrap_or(false) {
                // new icons arrived, or a confirm prompt may have expired
                let _ = InvalidateRect(Some(hwnd), None, false);
            }
            LRESULT(0)
        }
        WM_ACTIVATE => {
            // losing focus closes it, unless the focus went to its own right-click menu
            if (wp.0 & 0xFFFF) == 0 && !with_st(|p| p.ctx_menu).unwrap_or(false) {
                dismiss_me(hwnd);
            }
            LRESULT(0)
        }
        WM_RBUTTONUP => {
            let (x, y) = xy(lp);
            let hit = with_st(|p| p.rects.iter().find(|(r, _)| r.contains(x, y)).map(|(_, a)| *a)).flatten();
            if let Some(A::App(pos)) = hit {
                app_menu(hwnd, pos);
            }
            LRESULT(0)
        }
        WM_MOUSEMOVE => {
            let (x, y) = xy(lp);
            let mut tme = TRACKMOUSEEVENT { cbSize: size_of::<TRACKMOUSEEVENT>() as u32, dwFlags: TME_LEAVE, hwndTrack: hwnd, dwHoverTime: 0 };
            let _ = TrackMouseEvent(&mut tme);
            with_st(|p| {
                p.hover = p.rects.iter().position(|(r, _)| r.contains(x, y));
                p.help = p.hover.and_then(|i| p.rects.get(i)).map(|(_, a)| *a).filter(|a| *a != A::Search);
                if let Some((_, a)) = p.hover.and_then(|i| p.rects.get(i)).copied() {
                    if a != A::Search {
                        p.cur = Some(a);
                        if let A::App(pos) = a {
                            p.sel = pos;
                        }
                    }
                }
            });
            let _ = InvalidateRect(Some(hwnd), None, false);
            LRESULT(0)
        }
        WM_MOUSELEAVE => {
            with_st(|p| p.help = None);
            let _ = InvalidateRect(Some(hwnd), None, false);
            LRESULT(0)
        }
        WM_MOUSEWHEEL => {
            let delta = (wp.0 >> 16) as i16 as i32;
            with_st(|p| {
                // one notch (120) = 3 rows; touchpads send many small deltas, so add them up
                if (p.wheel_acc > 0) != (delta > 0) {
                    p.wheel_acc = 0;
                }
                p.wheel_acc += delta;
                let rows = p.wheel_acc / 40;
                p.wheel_acc -= rows * 40;
                if rows != 0 {
                    let max = max_first(p) as i32;
                    p.first = (p.first as i32 - rows * p.cols as i32).clamp(0, max) as usize;
                    p.follow_sel = false;
                    p.rehover = true;
                }
            });
            let _ = InvalidateRect(Some(hwnd), None, false);
            LRESULT(0)
        }
        WM_LBUTTONDOWN => {
            let (x, y) = xy(lp);
            let todo = with_st(|p| {
                let a = p.rects.iter().find(|(r, _)| r.contains(x, y)).map(|(_, a)| *a)?;
                activate(p, a)
            })
            .flatten();
            if let Some((a, app)) = todo {
                perform(a, hwnd, app);
                return LRESULT(0);
            }
            let _ = InvalidateRect(Some(hwnd), None, false);
            LRESULT(0)
        }
        WM_CHAR => {
            let ch = wp.0 as u32;
            let todo = with_st(|p| {
                let (a, b) = sel_range(p);
                match ch {
                    // Backspace: the selection, else the letter before the caret
                    8 => {
                        if a != b {
                            delete_range(p, a, b);
                        } else if p.caret > 0 {
                            snapshot(p, false);
                            let mut v = qchars(p);
                            v.remove(p.caret - 1);
                            let c = p.caret - 1;
                            set_text(p, v, c);
                        }
                    }
                    // Ctrl+Backspace: the selection, else the word before the caret
                    127 => {
                        if a != b {
                            delete_range(p, a, b);
                        } else {
                            let to = word_left(&qchars(p), p.caret);
                            delete_range(p, to, p.caret);
                        }
                    }
                    1 => {
                        // Ctrl+A
                        p.anchor = 0;
                        p.caret = p.query.chars().count();
                    }
                    3 | 24 => {
                        // Ctrl+C / Ctrl+X: the selection, or everything when nothing is selected
                        let v = qchars(p);
                        let (a, b) = if a == b { (0, v.len()) } else { (a, b) };
                        let s: String = v[a..b].iter().collect();
                        clip_set(p.hwnd, &s);
                        if ch == 24 {
                            delete_range(p, a, b);
                        }
                    }
                    22 => {
                        // Ctrl+V: the first line of the clipboard
                        if let Some(s) = clip_get(p.hwnd) {
                            let line = s.lines().next().unwrap_or("").trim().to_string();
                            replace_sel(p, &line, false);
                        }
                    }
                    26 => undo(p, key_down(0x10)), // Ctrl+Z (Ctrl+Shift+Z redoes)
                    25 => undo(p, true),           // Ctrl+Y
                    13 => return activate(p, A::App(p.sel)),
                    // Ctrl+Shift+Enter (and Ctrl+Enter): run the selected app as administrator
                    10 => {
                        let app = p.results.get(p.sel).and_then(|&i| APPS.lock().ok().and_then(|g| g.get(i).cloned()));
                        if let Some(app) = app {
                            dismiss_me(p.hwnd);
                            launch_admin(&app);
                        }
                    }
                    32.. if ch != 127 => {
                        if let Some(c) = char::from_u32(ch) {
                            replace_sel(p, &c.to_string(), true);
                        }
                    }
                    _ => {}
                }
                None
            })
            .flatten();
            if let Some((a, app)) = todo {
                perform(a, hwnd, app);
                return LRESULT(0);
            }
            let _ = InvalidateRect(Some(hwnd), None, false);
            LRESULT(0)
        }
        WM_KEYDOWN => {
            let vk = wp.0 as u32;
            let (ctrl, shift) = (key_down(0x11), key_down(0x10));
            let has_text = with_st(|p| !p.query.is_empty()).unwrap_or(false);
            match vk {
                0x1B => {
                    // Esc clears the search first, then closes
                    if has_text {
                        with_st(|p| {
                            snapshot(p, false);
                            set_text(p, Vec::new(), 0);
                        });
                    } else {
                        dismiss_me(hwnd);
                        return LRESULT(0);
                    }
                }
                0x2E => {
                    // Delete (Ctrl: the word after the caret)
                    with_st(|p| {
                        let (a, b) = sel_range(p);
                        if a != b {
                            delete_range(p, a, b);
                        } else {
                            let v = qchars(p);
                            let to = if ctrl { word_right(&v, p.caret) } else { (p.caret + 1).min(v.len()) };
                            delete_range(p, p.caret, to);
                        }
                    });
                }
                // with text in the box: Left/Right pick results in a grid of them (with Shift or Ctrl
                // they still move the text cursor; in a one-column list they always do), Home/End
                // move the text cursor (Ctrl+Home/End still jump through the list)
                0x25 | 0x27 if has_text && (ctrl || shift || with_st(|p| p.cols <= 1).unwrap_or(true)) => {
                    with_st(|p| move_caret(p, vk, ctrl, shift));
                }
                0x24 | 0x23 if has_text && !ctrl => {
                    with_st(|p| move_caret(p, vk, false, shift));
                }
                // Tab / Shift+Tab: the next or previous result, in any view
                0x09 => {
                    with_st(|p| {
                        let last = p.results.len().saturating_sub(1);
                        p.hover = None;
                        p.sel = if shift { p.sel.saturating_sub(1) } else { (p.sel + 1).min(last) };
                        p.cur = Some(A::App(p.sel));
                        p.follow_sel = true;
                    });
                }
                0x28 | 0x26 | 0x22 | 0x21 | 0x24 | 0x23 | 0x25 | 0x27 => {
                    with_st(|p| {
                        let last = p.results.len().saturating_sub(1);
                        p.hover = None;
                        p.sel = match vk {
                            0x28 => (p.sel + p.cols).min(last),
                            0x26 => p.sel.saturating_sub(p.cols),
                            0x27 if p.cols > 1 => (p.sel + 1).min(last),
                            0x25 if p.cols > 1 => p.sel.saturating_sub(1),
                            0x25 | 0x27 => p.sel,
                            0x22 => (p.sel + p.rows_vis).min(last),
                            0x21 => p.sel.saturating_sub(p.rows_vis),
                            0x24 => 0,
                            _ => last,
                        };
                        p.cur = Some(A::App(p.sel));
                        p.follow_sel = true;
                    });
                }
                _ => {}
            }
            let _ = InvalidateRect(Some(hwnd), None, false);
            LRESULT(0)
        }
        WM_DESTROY => {
            crate::popfx::forget(hwnd);
            let _ = KillTimer(Some(hwnd), 1);
            let _ = KillTimer(Some(hwnd), 2);
            let st = ST.with(|s| s.try_borrow_mut().ok().and_then(|mut b| b.take()));
            if let Some(mut st) = st {
                CLOSED.with(|c| c.set(now_ms()));
                st.back.free();
                for f in [st.f_med, st.f_small, st.f_user, st.f_name] {
                    let _ = DeleteObject(HGDIOBJ(f as *mut c_void));
                }
            }
            LRESULT(0)
        }
        _ => DefWindowProcW(hwnd, msg, wp, lp),
    }
}

// ============================================================================
//  Helpers for the list layouts, the help line and the power options
// ============================================================================
fn view_cols(view: u8) -> usize {
    match view {
        0 => 1,
        1 => 2,
        _ => 8,
    }
}

/// The furthest the list can scroll (the first shown result), a whole row at a time.
fn max_first(p: &St) -> usize {
    let cols = p.cols.max(1);
    let lines = p.results.len().div_ceil(cols);
    lines.saturating_sub(p.rows_vis / cols) * cols
}

/// What the bottom row says while an option is hovered.
fn help_text(p: &St, a: A) -> Option<String> {
    Some(
        match a {
            A::Settings => "Open Windows Settings",
            A::Lock => "Lock the PC. Your apps stay open",
            A::SignOut => "Sign out of Windows, closing all apps (click twice)",
            A::Sleep => "Sleep: low power, wakes in seconds. Apps stay open",
            A::Hibernate => "Hibernate: saves everything to disk and powers off. Apps stay open (click twice)",
            A::Restart => "Restart the PC, closing all apps (click twice)",
            A::Shutdown => "Turn the PC off, closing all apps (click twice)",
            A::View(0) => "Show apps as a list",
            A::View(1) => "Show apps in two columns",
            A::View(_) => "Show app icons only",
            A::App(pos) if p.view > 0 => {
                let ai = *p.results.get(pos)?;
                let g = APPS.lock().ok()?;
                let app = g.get(ai)?;
                return Some(if app.tag.is_empty() { app.name.clone() } else { format!("{} ({})", app.name, app.tag) });
            }
            _ => return None,
        }
        .to_string(),
    )
}

/// Sleep or hibernate. Asked for directly (rundll32's SetSuspendState hibernates instead of
/// sleeping whenever hibernation is turned on).
fn suspend(hibernate: bool) {
    use windows::Win32::Security::*;
    use windows::Win32::System::Power::SetSuspendState;
    use windows::Win32::System::Threading::{GetCurrentProcess, OpenProcessToken};
    unsafe {
        let mut tok = HANDLE::default();
        if OpenProcessToken(GetCurrentProcess(), TOKEN_ADJUST_PRIVILEGES | TOKEN_QUERY, &mut tok).is_ok() {
            let mut tp = TOKEN_PRIVILEGES { PrivilegeCount: 1, ..zeroed() };
            if LookupPrivilegeValueW(PCWSTR::null(), w!("SeShutdownPrivilege"), &mut tp.Privileges[0].Luid).is_ok() {
                tp.Privileges[0].Attributes = SE_PRIVILEGE_ENABLED;
                let _ = AdjustTokenPrivileges(tok, false, Some(&tp), 0, None, None);
            }
            let _ = CloseHandle(tok);
        }
    }
    std::thread::spawn(move || unsafe {
        if SetSuspendState(hibernate as u8, 0, 0) == 0 {
            log(&format!("{} failed: {:?} (is hibernation turned on?)", if hibernate { "hibernate" } else { "sleep" }, GetLastError()));
        }
    });
}

/// For an app with no icon at all: a fitting symbol on a tile (gear for settings, a prompt for
/// terminals, a folder, a gamepad for games, otherwise a generic app window).
fn stand_in_icon(cv: &Canvas, tile: R, app: &App, s: f32) {
    let n = &app.lname;
    let has = |ws: &[&str]| ws.iter().any(|w| n.contains(w));
    cv.rrect(tile, 6.0 * s, CARD, 1.0);
    let (cx, cy) = (((tile.l + tile.r) / 2) as f32, ((tile.t + tile.b) / 2) as f32);
    let z = tile.w() as f32;
    let lw = (z * 0.07).max(1.3);
    if has(&["setting", "control panel", "config", "options"]) {
        cv.gear(cx, cy, z * 0.62, TEXT, CARD);
    } else if has(&["powershell", "terminal", "command prompt", "cmd", "console", "shell", "bash"]) {
        // >_
        cv.line(cx - z * 0.24, cy - z * 0.14, cx - z * 0.06, cy, lw, TEXT, 1.0);
        cv.line(cx - z * 0.06, cy, cx - z * 0.24, cy + z * 0.14, lw, TEXT, 1.0);
        cv.line(cx + z * 0.02, cy + z * 0.16, cx + z * 0.24, cy + z * 0.16, lw, TEXT, 1.0);
    } else if has(&["explorer", "files", "folder", "documents", "downloads"]) {
        let (l, t, r, b) = (cx - z * 0.3, cy - z * 0.2, cx + z * 0.3, cy + z * 0.24);
        cv.rrect(R { l: l as i32, t: t as i32, r: (cx - z * 0.02) as i32, b: (t + z * 0.14) as i32 }, 2.0 * s, c(200, 200, 200), 1.0);
        cv.rrect(R { l: l as i32, t: (t + z * 0.08) as i32, r: r as i32, b: b as i32 }, 2.5 * s, TEXT, 1.0);
    } else if !app.tag.is_empty() || has(&["game", "play", "launcher"]) {
        // a gamepad
        let r = R { l: (cx - z * 0.32) as i32, t: (cy - z * 0.16) as i32, r: (cx + z * 0.32) as i32, b: (cy + z * 0.18) as i32 };
        cv.rrect(r, z * 0.16, TEXT, 1.0);
        cv.line(cx - z * 0.2, cy, cx - z * 0.08, cy, lw, CARD, 1.0);
        cv.line(cx - z * 0.14, cy - z * 0.06, cx - z * 0.14, cy + z * 0.06, lw, CARD, 1.0);
        cv.disc(cx + z * 0.13, cy - z * 0.03, z * 0.04, CARD, 1.0);
        cv.disc(cx + z * 0.2, cy + z * 0.04, z * 0.04, CARD, 1.0);
    } else if has(&["help", "tips", "get started", "support"]) {
        cv.disc(cx, cy, z * 0.3, TEXT, 1.0);
        cv.line(cx, cy + z * 0.03, cx, cy + z * 0.06, lw * 1.2, CARD, 1.0);
        cv.arc(cx, cy - z * 0.07, z * 0.09, lw * 1.1, -std::f32::consts::PI / 2.0, std::f32::consts::PI * 0.8, CARD, 1.0);
        cv.disc(cx, cy + z * 0.17, lw * 0.7, CARD, 1.0);
    } else {
        // a generic app window
        let r = R { l: (cx - z * 0.3) as i32, t: (cy - z * 0.24) as i32, r: (cx + z * 0.3) as i32, b: (cy + z * 0.24) as i32 };
        cv.rrect(r, 3.0 * s, TEXT, 1.0);
        let inner = R { l: r.l + (lw as i32).max(1), t: r.t + (z * 0.14) as i32, r: r.r - (lw as i32).max(1), b: r.b - (lw as i32).max(1) };
        cv.rrect(inner, 2.0 * s, CARD, 1.0);
    }
}

// ============================================================================
//  Search box editing: caret, selection, word jumps, undo and the clipboard
// ============================================================================
const MAX_QUERY: usize = 100;

fn qchars(p: &St) -> Vec<char> {
    p.query.chars().collect()
}

fn sel_range(p: &St) -> (usize, usize) {
    (p.caret.min(p.anchor), p.caret.max(p.anchor))
}

fn set_text(p: &mut St, v: Vec<char>, caret: usize) {
    let q: String = v.iter().collect();
    let changed = q != p.query;
    p.query = q;
    p.caret = caret.min(v.len());
    p.anchor = p.caret;
    if changed {
        retype(p);
    }
}

/// Remember the text before an edit. A run of typed letters is one undo step.
fn snapshot(p: &mut St, typing: bool) {
    if !(typing && p.typing) {
        p.undo.push((p.query.clone(), p.caret));
        if p.undo.len() > 100 {
            p.undo.remove(0);
        }
    }
    p.typing = typing;
    p.redo.clear();
}

/// Replace the selection (or insert at the caret) with `s`.
fn replace_sel(p: &mut St, s: &str, typing: bool) {
    let mut v = qchars(p);
    let (a, b) = sel_range(p);
    let room = MAX_QUERY.saturating_sub(v.len() - (b - a));
    let ins: Vec<char> = s.chars().filter(|c| !c.is_control()).take(room).collect();
    if a == b && ins.is_empty() {
        return;
    }
    snapshot(p, typing && a == b);
    let n = ins.len();
    v.splice(a..b, ins);
    set_text(p, v, a + n);
}

fn delete_range(p: &mut St, a: usize, b: usize) {
    if a >= b {
        return;
    }
    snapshot(p, false);
    let mut v = qchars(p);
    v.drain(a..b.min(v.len()));
    set_text(p, v, a);
}

fn class(c: char) -> u8 {
    if c.is_whitespace() {
        0
    } else if c.is_alphanumeric() || c == '_' {
        1
    } else {
        2
    }
}

/// Start of the word before `i` (what Ctrl+Left and Ctrl+Backspace go to).
fn word_left(v: &[char], mut i: usize) -> usize {
    while i > 0 && class(v[i - 1]) == 0 {
        i -= 1;
    }
    if i > 0 {
        let k = class(v[i - 1]);
        while i > 0 && class(v[i - 1]) == k {
            i -= 1;
        }
    }
    i
}

/// End of the word after `i` (what Ctrl+Right and Ctrl+Delete go to).
fn word_right(v: &[char], mut i: usize) -> usize {
    let n = v.len();
    if i < n {
        let k = class(v[i]);
        while i < n && class(v[i]) == k && k != 0 {
            i += 1;
        }
    }
    while i < n && class(v[i]) == 0 {
        i += 1;
    }
    i
}

fn undo(p: &mut St, redo: bool) {
    let (from, to) = if redo { (&mut p.redo, &mut p.undo) } else { (&mut p.undo, &mut p.redo) };
    if let Some((q, c)) = from.pop() {
        to.push((p.query.clone(), p.caret));
        p.typing = false;
        let v: Vec<char> = q.chars().collect();
        set_text(p, v, c);
    }
}

fn key_down(vk: u32) -> bool {
    unsafe { (windows::Win32::UI::Input::KeyboardAndMouse::GetKeyState(vk as i32) as u16 & 0x8000) != 0 }
}

/// Caret movement: Left/Right (Ctrl: by word), Home/End; Shift extends the selection.
fn move_caret(p: &mut St, vk: u32, ctrl: bool, shift: bool) {
    let v = qchars(p);
    let (a, b) = sel_range(p);
    let to = match vk {
        0x25 if !shift && !ctrl && a != b => a,
        0x27 if !shift && !ctrl && a != b => b,
        0x25 if ctrl => word_left(&v, p.caret),
        0x27 if ctrl => word_right(&v, p.caret),
        0x25 => p.caret.saturating_sub(1),
        0x27 => (p.caret + 1).min(v.len()),
        0x24 => 0,
        _ => v.len(),
    };
    p.caret = to;
    if !shift {
        p.anchor = to;
    }
    p.typing = false;
}

unsafe fn clip_get(hwnd: HWND) -> Option<String> {
    use windows::Win32::System::DataExchange::*;
    use windows::Win32::System::Memory::*;
    OpenClipboard(Some(hwnd)).ok()?;
    let out = (|| {
        let h = GetClipboardData(13 /* CF_UNICODETEXT */).ok()?;
        let g = HGLOBAL(h.0);
        let ptr = GlobalLock(g) as *const u16;
        if ptr.is_null() {
            return None;
        }
        let mut n = 0;
        while *ptr.add(n) != 0 {
            n += 1;
        }
        let s = String::from_utf16_lossy(std::slice::from_raw_parts(ptr, n));
        let _ = GlobalUnlock(g);
        Some(s)
    })();
    let _ = CloseClipboard();
    out
}

unsafe fn clip_set(hwnd: HWND, s: &str) {
    use windows::Win32::System::DataExchange::*;
    use windows::Win32::System::Memory::*;
    if s.is_empty() || OpenClipboard(Some(hwnd)).is_err() {
        return;
    }
    let _ = EmptyClipboard();
    let w: Vec<u16> = s.encode_utf16().chain(std::iter::once(0)).collect();
    if let Ok(g) = GlobalAlloc(GMEM_MOVEABLE, w.len() * 2) {
        let ptr = GlobalLock(g) as *mut u16;
        if !ptr.is_null() {
            std::ptr::copy_nonoverlapping(w.as_ptr(), ptr, w.len());
            let _ = GlobalUnlock(g);
            if SetClipboardData(13, Some(HANDLE(g.0))).is_err() {
                let _ = GlobalFree(Some(g));
            }
        }
    }
    let _ = CloseClipboard();
}


/// Close the popup with its fly-back animation.
fn dismiss_me(hwnd: HWND) {
    CLOSED.with(|c| c.set(now_ms()));
    crate::popfx::dismiss(hwnd);
}

/// Close the popup (animated), e.g. on a second tap of the Windows key.
pub fn dismiss() {
    let hwnd = ST.with(|s| s.try_borrow().ok().and_then(|b| b.as_ref().map(|x| x.hwnd)));
    if let Some(h) = hwnd {
        dismiss_me(h);
    }
}

// ============================================================================
//  Right-click menu on an app, and running as administrator
// ============================================================================
/// The program a shortcut points to (empty when it isn't a file, e.g. a Store app).
fn lnk_target(path: &str) -> Option<String> {
    use windows::Win32::System::Com::{IPersistFile, STGM_READ};
    use windows::Win32::UI::Shell::{IShellLinkW, ShellLink};
    unsafe {
        let link: IShellLinkW = CoCreateInstance(&ShellLink, None, CLSCTX_INPROC_SERVER).ok()?;
        let pf: IPersistFile = link.cast().ok()?;
        let wp = wide(path);
        pf.Load(PCWSTR(wp.as_ptr()), STGM_READ).ok()?;
        let mut buf = [0u16; 520];
        link.GetPath(&mut buf, std::ptr::null_mut(), 0).ok()?;
        let n = buf.iter().position(|&c| c == 0).unwrap_or(buf.len());
        let s = String::from_utf16_lossy(&buf[..n]);
        (!s.is_empty()).then_some(s)
    }
}

/// Resolve only plausible Start shortcuts for a helper. Loading a shell link can
/// call out to other processes, so never hold the app list lock while doing it.
pub(crate) fn shortcut_exes(matches: impl Fn(&str) -> bool) -> Vec<String> {
    let links: Vec<_> = APPS.lock().map(|apps| apps.iter()
        .filter(|a| a.target.to_ascii_lowercase().ends_with(".lnk") && matches(&a.lname))
        .map(|a| a.target.clone()).collect()).unwrap_or_default();
    links.iter().filter_map(|p| lnk_target(p)).filter(|p| p.to_ascii_lowercase().ends_with(".exe")).collect()
}

/// The .exe behind an app entry, if it has one (what the taskbar pins).
fn app_exe(app: &App) -> Option<String> {
    let t = &app.target;
    let lower = t.to_lowercase();
    let exe = if lower.ends_with(".exe") {
        Some(t.clone())
    } else if lower.ends_with(".lnk") {
        lnk_target(t)
    } else {
        None
    }?;
    (exe.to_lowercase().ends_with(".exe") && Path::new(&exe).exists()).then_some(exe)
}

/// The entry's file on disk (to show in Explorer), if it is one.
fn app_file(app: &App) -> Option<String> {
    let t = &app.target;
    (!app.store && !t.contains("://") && Path::new(t).exists()).then(|| t.clone())
}

unsafe fn launch_admin(app: &App) {
    if app.store || app.target.contains("://") {
        launch(app);
        return;
    }
    let t = wide(&app.target);
    ShellExecuteW(None, w!("runas"), PCWSTR(t.as_ptr()), PCWSTR::null(), PCWSTR::null(), SW_SHOWNORMAL);
}

/// Opens the right-click menu for the app at result position `pos`.
unsafe fn app_menu(hwnd: HWND, pos: usize) {
    let Some((app, scale)) = with_st(|p| {
        let app = p.results.get(pos).and_then(|&i| APPS.lock().ok().and_then(|g| g.get(i).cloned()));
        app.map(|a| (a, p.scale))
    })
    .flatten() else {
        return;
    };
    use crate::quick::MenuItem;
    let exe = app_exe(&app);
    let file = app_file(&app);
    let mut items = vec![MenuItem::new(1, "Open")];
    if !app.store && !app.target.contains("://") {
        items.push(MenuItem::new(2, "Run as administrator"));
    }
    if file.is_some() {
        items.push(MenuItem::new(3, "Open file location"));
    }
    if let Some(e) = &exe {
        items.push(MenuItem::sep());
        items.push(MenuItem::new(4, if crate::taskbar::is_pinned(e) { "Unpin from taskbar" } else { "Pin to taskbar" }));
    }
    let mut pt = POINT::default();
    let _ = GetCursorPos(&mut pt);
    with_st(|p| p.ctx_menu = true);
    crate::quick::open_menu(
        items,
        (pt.x, pt.y),
        scale,
        Box::new(move |id| {
            with_st(|p| p.ctx_menu = false);
            match id {
                1 | 2 | 3 => {
                    dismiss_me(hwnd);
                    match id {
                        1 => launch(&app),
                        2 => launch_admin(&app),
                        _ => {
                            if let Some(f) = &file {
                                let args = wide(&format!("/select,\"{f}\""));
                                ShellExecuteW(None, w!("open"), w!("explorer.exe"), PCWSTR(args.as_ptr()), PCWSTR::null(), SW_SHOWNORMAL);
                            }
                        }
                    }
                }
                4 => {
                    if let Some(e) = &exe {
                        crate::taskbar::toggle_pin(e);
                    }
                    let _ = SetForegroundWindow(hwnd);
                }
                // cancelled with Esc: back to the popup
                0 => {
                    let _ = SetForegroundWindow(hwnd);
                }
                _ => {}
            }
        }),
    );
}

/// The app's icon (the one this list shows) as an HICON, for its taskbar icon while it loads.
/// Kept for the life of AWM, one per app.
unsafe fn launch_icon(app: &App) -> isize {
    thread_local! {
        static MADE: RefCell<HashMap<String, isize>> = RefCell::new(HashMap::new());
    }
    let Some(key) = app.icon.key() else { return 0 };
    if let Some(h) = MADE.with(|m| m.borrow().get(&key).copied()) {
        return h;
    }
    let px = PIX.lock().ok().and_then(|g| g.as_ref().and_then(|m| m.get(&key).cloned())).filter(|p| !p.is_empty());
    let px = match px {
        Some(p) => p,
        None => match load_icon(&app.icon) {
            Some(p) => p,
            None => return 0,
        },
    };
    let h = pixels_icon(&px);
    if h != 0 {
        MADE.with(|m| m.borrow_mut().insert(key, h));
    }
    h
}

/// The logo of the Store app with app id `aumid` as an HICON the size of a normal app icon, for
/// its windows on the taskbar. Kept for the life of AWM, one per app (0 when it has none).
pub fn appsfolder_icon(aumid: &str) -> isize {
    thread_local! {
        static MADE: RefCell<HashMap<String, isize>> = RefCell::new(HashMap::new());
    }
    if let Some(h) = MADE.with(|m| m.borrow().get(aumid).copied()) {
        return h;
    }
    let h = unsafe {
        let _ = CoInitializeEx(None, COINIT_APARTMENTTHREADED);
        load_icon(&Ico::Shell(format!("shell:AppsFolder\\{aumid}"))).map(|px| pixels_icon(&px)).unwrap_or(0)
    };
    MADE.with(|m| m.borrow_mut().insert(aumid.to_string(), h));
    h
}

pub fn target_icon(target: &str) -> isize {
    thread_local! { static MADE: RefCell<HashMap<String, isize>> = RefCell::new(HashMap::new()); }
    if let Some(h) = MADE.with(|m| m.borrow().get(target).copied()) { return h; }
    let h = unsafe { load_icon(&Ico::Shell(target.to_string())).map(|px| pixels_icon(&px)).unwrap_or(0) };
    MADE.with(|m| m.borrow_mut().insert(target.to_string(), h));
    h
}

/// ISRC x ISRC premultiplied BGRA pixels -> a 32-bit HICON the size of a normal app icon (the
/// taskbar draws icons at their own size, so a 48px one would stand out while the app loads).
unsafe fn pixels_icon(px: &[u32]) -> isize {
    let t = GetSystemMetrics(SM_CXICON).clamp(16, ISRC);
    let px = resample(px, t);
    let bi = BITMAPINFO {
        bmiHeader: BITMAPINFOHEADER {
            biSize: size_of::<BITMAPINFOHEADER>() as u32,
            biWidth: t,
            biHeight: -t,
            biPlanes: 1,
            biBitCount: 32,
            biCompression: BI_RGB.0,
            ..zeroed()
        },
        ..zeroed()
    };
    let mut bits: *mut c_void = std::ptr::null_mut();
    let Ok(col) = CreateDIBSection(None, &bi, DIB_RGB_COLORS, &mut bits, None, 0) else { return 0 };
    // resample gives straight alpha already
    std::slice::from_raw_parts_mut(bits as *mut u32, (t * t) as usize).copy_from_slice(&px);
    let mask = CreateBitmap(t, t, 1, 1, None);
    let ii = ICONINFO { fIcon: true.into(), xHotspot: 0, yHotspot: 0, hbmMask: mask, hbmColor: col };
    let h = CreateIconIndirect(&ii).map(|h| h.0 as isize).unwrap_or(0);
    let _ = DeleteObject(col.into());
    let _ = DeleteObject(mask.into());
    h
}
