//! The Start popup: a search box over every installed app, plus settings, lock, sign out and
//! power options. It replaces the built-in Start menu when the Start button on the bar is clicked.
use std::cell::{Cell, RefCell};
use std::collections::{BTreeMap, HashMap, HashSet};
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
#[derive(Clone, Default)]
enum Ico {
    /// anything the shell can give an icon for: a path, or `shell:AppsFolder\<AppID>`
    Shell(String),
    /// an image file (Steam keeps a small icon per game in its library cache)
    Jpg(String),
    #[default]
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

/// What an entry is (what the Programs and Games filters go by).
#[derive(Clone, Copy, PartialEq, Debug, Default)]
enum Kind {
    #[default]
    Program,
    Game,
    /// a web page or a document: installers leave shortcuts to those too
    Link,
}

#[derive(Clone, Default)]
struct App {
    name: String,
    lname: String,
    /// what to open: a .lnk/.url path, `shell:AppsFolder\<AppID>`, `steam://rungameid/<id>`, ...
    target: String,
    store: bool,
    icon: Ico,
    /// where it comes from ("Steam", "Epic"), shown dimmed at the right of the row
    tag: &'static str,
    kind: Kind,
    /// a shortcut file: when it was last changed
    stamp: u64,
    /// the address a .url or a game opens, lower case
    url: String,
    /// the program it starts (see `plain_path`), if no other entry is a better match for that one
    exe: String,
    /// a game: the folder it is installed in (see `plain_path`)
    dir: String,
}

static APPS: Mutex<Vec<App>> = Mutex::new(Vec::new());
static LAST_SCAN: Mutex<f64> = Mutex::new(-1.0e12);
/// Counts the changes to the app list, so an open Start knows to look again.
static APPS_VER: AtomicUsize = AtomicUsize::new(0);

/// The name Start lists an app under, by what opens it.
pub(crate) fn name_of(target: &str) -> Option<String> {
    APPS.lock().ok()?.iter().find(|a| a.target.eq_ignore_ascii_case(target)).map(|a| a.name.clone())
}

/// Adds `app`, unless it is in the list already. A program takes the place of a web page or
/// document with the same name.
fn add_app(list: &mut Vec<App>, mut app: App) {
    app.lname = app.name.to_lowercase();
    if app.name.is_empty() || app.lname.contains("uninstall") {
        return;
    }
    // (a game's shortcut can have another name than the game: a file name can't have a ":")
    let same = |a: &App| a.lname == app.lname || (app.kind == Kind::Game && !app.url.is_empty() && a.url == app.url);
    match list.iter_mut().find(|a| same(a)) {
        None => list.push(app),
        Some(old) if old.kind == Kind::Link && app.kind != Kind::Link => *old = app,
        Some(old) if !app.url.is_empty() && old.url == app.url && old.dir.is_empty() => {
            old.dir = app.dir;
            // Epic's shortcuts often point to an icon that is gone
            if app.tag == "Epic" && app.icon.key().is_some() {
                old.icon = app.icon;
            }
        }
        Some(_) => {}
    }
}

fn scan_dir(dir: &Path, list: &mut Vec<App>, depth: u32) {
    let Ok(rd) = std::fs::read_dir(dir) else { return };
    for e in rd.flatten() {
        let p = e.path();
        if p.is_dir() {
            if depth < 4 {
                scan_dir(&p, list, depth + 1);
            }
            continue;
        }
        let is = |ext: &str| p.extension().is_some_and(|x| x.eq_ignore_ascii_case(ext));
        if !is("lnk") && !is("url") {
            continue;
        }
        let Some(stem) = p.file_stem().and_then(|s| s.to_str()) else { continue };
        let path = p.to_string_lossy().to_string();
        let changed = e.metadata().and_then(|m| m.modified()).ok().and_then(|t| t.duration_since(std::time::UNIX_EPOCH).ok());
        let mut app = App { name: stem.to_string(), icon: Ico::Shell(path.clone()), stamp: changed.map(|d| d.as_nanos() as u64).unwrap_or(0), target: path, ..App::default() };
        if is("url") {
            // what is in a .lnk takes longer to find out: see read_shortcuts
            if shortcut_info(&app).is_none() {
                keep_info(&app, url_info(&read_text(&p).unwrap_or_default()));
            }
        }
        apply_info(&mut app);
        add_app(list, app);
    }
}

// ----------------------------------------------------------------------------
//  What a shortcut opens: tells games, programs and web pages apart, and which running
//  program belongs to which entry
// ----------------------------------------------------------------------------
/// What is known about a shortcut file.
#[derive(Clone, Default)]
struct Info {
    stamp: u64,
    kind: Kind,
    tag: &'static str,
    url: String,
    exe: String,
    args: bool,
}

/// By path. Kept, so that a shortcut is read only once (and again when it changed).
static INFO: Mutex<BTreeMap<String, Info>> = Mutex::new(BTreeMap::new());

fn shortcut_info(app: &App) -> Option<Info> {
    INFO.lock().ok()?.get(&app.target).filter(|i| i.stamp == app.stamp).cloned()
}

fn keep_info(app: &App, info: Info) {
    if let Ok(mut g) = INFO.lock() {
        g.insert(app.target.clone(), Info { stamp: app.stamp, ..info });
    }
}

fn apply_info(app: &mut App) -> bool {
    let Some(i) = shortcut_info(app) else { return false };
    (app.kind, app.tag, app.url, app.exe) = (i.kind, i.tag, i.url, i.exe);
    i.args
}

/// Steam also sells programs. There is nothing in its files that says so: these are well known.
fn steam_kind(id: &str) -> Kind {
    // Wallpaper Engine, Blender, OBS Studio, Lossless Scaling, Soundpad, Krita, Aseprite, 3DMark
    let programs = ["431960", "365670", "1905180", "993090", "629520", "280680", "431730", "223850"];
    if programs.contains(&id) { Kind::Program } else { Kind::Game }
}

fn url_info(text: &str) -> Info {
    let url = text.lines().find_map(|l| l.trim().strip_prefix("URL=")).unwrap_or("").trim().to_lowercase();
    let (kind, tag) = if let Some(id) = url.strip_prefix("steam://rungameid/") {
        (steam_kind(id), "Steam")
    } else if url.starts_with("com.epicgames.launcher://apps/") {
        (Kind::Game, "Epic")
    } else if ["uplay://launch/", "curseforge://launch-game", "goggalaxy://", "origin2://game/", "battlenet://"].iter().any(|p| url.starts_with(p)) {
        (Kind::Game, "")
    } else if url.starts_with("http:") || url.starts_with("https:") {
        (Kind::Link, "Web")
    } else {
        (Kind::Program, "")
    };
    Info { kind, tag, url, ..Info::default() }
}

/// A path to compare with others: lower case, and without the folder some apps have for each
/// version ("Discord\\app-1.0.9\\Discord.exe").
fn plain_path(p: &str) -> String {
    let version = |c: &str| {
        let c = c.strip_prefix("app-").unwrap_or(c);
        c.contains('.') && c.starts_with(|x: char| x.is_ascii_digit()) && c.chars().all(|x| x.is_ascii_digit() || matches!(x, '.' | '-' | '_'))
    };
    p.to_lowercase().split(['\\', '/']).filter(|c| !version(c)).collect::<Vec<_>>().join("\\")
}

/// "regedit" for "C:\\Windows\\regedit.exe"
fn exe_stem(path: &str) -> &str {
    let file = path.rsplit('\\').next().unwrap_or(path);
    file.rsplit_once('.').map_or(file, |x| x.0)
}

fn lnk_info(link: &str, target: &str, args: &str, windows_games: &HashSet<String>) -> Info {
    let (mut target, args) = (target.to_lowercase(), args.trim().to_lowercase());
    if target.is_empty() {
        // Explorer's own shortcut has no file in it
        let root = std::env::var("SystemRoot").unwrap_or_else(|_| "C:\\Windows".into());
        let exe = if link.to_lowercase().ends_with("\\file explorer.lnk") { plain_path(&format!("{root}\\explorer.exe")) } else { String::new() };
        return Info { exe, ..Info::default() };
    }
    let documents = [".url", ".txt", ".html", ".htm", ".chm", ".pdf", ".rtf", ".md"];
    if documents.iter().any(|x| target.ends_with(x)) {
        return Info { kind: Kind::Link, ..Info::default() };
    }
    // an updater that starts the app: "Update.exe --processStart Discord.exe"
    if let (Some(dir), Some(app)) = (target.strip_suffix("\\update.exe"), args.strip_prefix("--processstart ")) {
        target = format!("{dir}\\{}", app.split(" --").next().unwrap_or(app).trim_matches([' ', '"']));
    }
    let kind = if is_game(&target, &args, windows_games) { Kind::Game } else { Kind::Program };
    // an installer's shortcut only tells where its icon is
    let exe = if target.contains("\\windows\\installer\\") { String::new() } else { plain_path(&target) };
    Info { kind, exe, args: !args.is_empty(), ..Info::default() }
}

fn is_game(exe: &str, args: &str, windows_games: &HashSet<String>) -> bool {
    let folders = ["\\steamapps\\common\\", "\\xboxgames\\", "\\gog games\\", "\\gog galaxy\\games\\", "\\ubisoft game launcher\\games\\", "\\ea games\\", "\\origin games\\"];
    if folders.iter().any(|f| exe.contains(f)) || (exe.contains("\\epic games\\") && !exe.contains("\\launcher\\")) {
        return true;
    }
    // a game launcher told which game to start
    if ["-applaunch ", "steam://rungameid/", "--launch-product="].iter().any(|a| args.contains(a)) {
        return true;
    }
    // Java runs all kinds of things, and these have a game's files next to them, or are in Windows' list
    let programs = ["java", "javaw", "steam", "ubisoftconnect", "upc", "epicgameslauncher", "galaxyclient", "eadesktop", "ealauncher", "origin", "riotclientservices", "battle.net", "battle.net launcher", "robloxstudiobeta"];
    if programs.contains(&exe_stem(exe)) {
        return false;
    }
    let dir = Path::new(exe).parent();
    windows_games.contains(exe) || ["steam_api64.dll", "steam_api.dll", "unityplayer.dll"].iter().any(|f| dir.is_some_and(|d| d.join(f).is_file()))
}

/// The programs Windows itself takes for games (its Game Bar and Game Mode go by this list).
fn windows_games() -> HashSet<String> {
    use windows::core::PWSTR;
    use windows::Win32::System::Registry::*;
    let mut out = HashSet::new();
    unsafe {
        let mut key = HKEY::default();
        if RegOpenKeyExW(HKEY_CURRENT_USER, w!("System\\GameConfigStore\\Children"), Some(0), KEY_READ, &mut key) != ERROR_SUCCESS {
            return out;
        }
        for i in 0..5000u32 {
            let mut name = [0u16; 256];
            let mut nl = name.len() as u32;
            if RegEnumKeyExW(key, i, Some(PWSTR(name.as_mut_ptr())), &mut nl, None, None, None, None) != ERROR_SUCCESS {
                break;
            }
            let mut buf = [0u16; 1024];
            let mut len = (buf.len() * 2) as u32;
            if RegGetValueW(key, PCWSTR(name.as_ptr()), w!("MatchedExeFullPath"), RRF_RT_REG_SZ, None, Some(buf.as_mut_ptr() as *mut c_void), Some(&mut len)) == ERROR_SUCCESS {
                let end = buf.iter().position(|c| *c == 0).unwrap_or(buf.len());
                out.insert(String::from_utf16_lossy(&buf[..end]).to_lowercase());
            }
        }
        let _ = RegCloseKey(key);
    }
    out
}

/// Fills in what is known about every shortcut, and sorts the list. A program several entries
/// start ("Command Prompt" and "Node.js command prompt") belongs to the ones that only start it.
fn settle(list: &mut [App]) {
    let args: Vec<bool> = list.iter_mut().map(|a| if a.stamp != 0 { apply_info(a) } else { false }).collect();
    let mut count: HashMap<String, usize> = HashMap::new();
    for a in list.iter().filter(|a| !a.exe.is_empty()) {
        *count.entry(a.exe.clone()).or_default() += 1;
    }
    for (a, args) in list.iter_mut().zip(args) {
        if args && count.get(&a.exe).is_some_and(|n| *n > 1) {
            a.exe.clear();
        }
    }
    list.sort_by(|a, b| a.lname.cmp(&b.lname));
}

/// Looks into the .lnk shortcuts that are new (on a thread of its own: Windows can take a while
/// for one), then updates the list.
fn read_shortcuts() {
    static RUN: AtomicBool = AtomicBool::new(false);
    if RUN.swap(true, Ordering::SeqCst) {
        return; // it goes on until there are no more
    }
    std::thread::spawn(|| {
        let com = unsafe { CoInitializeEx(None, COINIT_APARTMENTTHREADED) }.is_ok();
        let mut games = None;
        loop {
            let links: Vec<App> = APPS.lock().map(|g| g.iter().filter(|a| a.stamp != 0).cloned().collect()).unwrap_or_default();
            let todo: Vec<App> = links.into_iter().filter(|a| shortcut_info(a).is_none()).collect();
            if todo.is_empty() {
                break;
            }
            let games = games.get_or_insert_with(windows_games);
            for a in &todo {
                let (target, args) = lnk_target_args(&a.target).unwrap_or_default();
                keep_info(a, lnk_info(&a.target, &target, &args, games));
            }
            if let Ok(mut g) = APPS.lock() {
                settle(&mut g);
                APPS_VER.fetch_add(1, Ordering::SeqCst);
            }
        }
        if com {
            unsafe { CoUninitialize() };
        }
        RUN.store(false, Ordering::SeqCst);
    });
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
            let (mut id, mut name, mut dir, mut flags) = (String::new(), String::new(), String::new(), 0u32);
            for line in t.lines() {
                match vdf_pair(line) {
                    Some(("appid", v)) => id = v.to_string(),
                    Some(("name", v)) => name = v.to_string(),
                    Some(("installdir", v)) => dir = v.to_string(),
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
            let dir = if dir.is_empty() { dir } else { plain_path(&lib.join("steamapps\\common").join(dir).to_string_lossy()) };
            let url = format!("steam://rungameid/{id}");
            add_app(list, App { name, target: url.clone(), url, icon, tag: "Steam", kind: steam_kind(&id), dir, ..App::default() });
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
                if json_str(&t, "MainGameAppName").is_some_and(|m| !m.is_empty() && m != app) {
                    continue; // DLC
                }
                // (Unreal Engine is in there too)
                let sorts = t.split_once("\"AppCategories\"").and_then(|x| x.1.split_once(']')).map(|x| x.0);
                let kind = if sorts.is_none_or(|s| s.contains("\"games\"")) { Kind::Game } else { Kind::Program };
                let dir = json_str(&t, "InstallLocation").map(|d| plain_path(&d)).unwrap_or_default();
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
                let target = format!("com.epicgames.launcher://apps/{ns}%3A{item}%3A{app}?action=launch&silent=true");
                add_app(list, App { name, url: target.to_lowercase(), target, icon, tag: "Epic", kind, dir, ..App::default() });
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
            add_app(&mut fresh, a.clone());
        }
        settle(&mut fresh);
        *g = fresh;
        APPS_VER.fetch_add(1, Ordering::SeqCst);
    }
    if let Ok(mut t) = LAST_SCAN.lock() {
        *t = now_ms();
    }
    read_shortcuts();
    spawn_icons();
}

/// Reads the shortcuts and games right away, then (on a background thread) the Store apps, which
/// have no shortcut files.
pub fn preload() {
    rescan_local();
    std::thread::spawn(|| {
        let found = store_apps();
        if let Ok(mut g) = APPS.lock() {
            for (name, id, kind) in found {
                let target = format!("shell:AppsFolder\\{id}");
                add_app(&mut g, App { name, target: target.clone(), store: true, icon: Ico::Shell(target), kind, ..App::default() });
            }
            settle(&mut g);
            APPS_VER.fetch_add(1, Ordering::SeqCst);
        }
        spawn_icons();
    });
}

/// (name, AppID, kind) of every Store app, from the shell's Apps folder.
fn store_apps() -> Vec<(String, String, Kind)> {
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
                    // a game from the Store or Game Pass comes with this file
                    let family = id.split('!').next().unwrap_or("");
                    let game = crate::launcher::package_roots(family).iter().any(|r| r.join("MicrosoftGame.config").is_file());
                    found.push((name, id, if game { Kind::Game } else { Kind::Program }));
                }
            }
        }
        if com {
            CoUninitialize();
        }
    }
    found
}

/// What the list shows. The apps are copies, not places in the app list: that list is read again
/// in the background, and a place in it would then be another app.
#[derive(Default)]
struct Found {
    apps: Vec<App>,
    /// this many at the top are the recently used ones, put before the whole list
    recent: usize,
    /// how many there are in All, Programs and Games
    counts: [usize; 3],
}

const FILTERS: [&str; 3] = ["All", "Programs", "Games"];

fn search(q: &str, only: u8, cols: usize) -> Found {
    let known = crate::usage::known();
    APPS.lock().map(|apps| find(&apps, q, only, cols, &known)).unwrap_or_default()
}

fn kind_of(a: &App, known: &crate::usage::Known) -> Kind {
    match known.games.get(&a.lname) {
        Some(true) => Kind::Game,
        Some(false) => Kind::Program,
        None => a.kind,
    }
}

/// The apps that fit `q`, best first; of those that fit equally well, the one that was used most
/// lately. With nothing typed: all of them by name, after a few that were used most lately.
/// `only`: 0 = everything, 1 = programs, 2 = games. `cols`: how many fit next to each other.
fn find(apps: &[App], q: &str, only: u8, cols: usize, known: &crate::usage::Known) -> Found {
    let q = q.trim();
    let used = |a: &App| known.scores.get(&a.lname).copied().unwrap_or(0.0);
    let mut counts = [0; 3];
    let mut hits: Vec<(crate::finder::Fit, f64, App)> = Vec::new();
    for a in apps {
        let kind = kind_of(a, known);
        let mut fit = crate::finder::Fit { group: 0, tier: 0 };
        if !q.is_empty() {
            let named = crate::finder::Named { name: &a.name, lower: &a.lname, stem: exe_stem(&a.exe), tag: a.tag };
            let Some(f) = crate::finder::fits(q, &named) else { continue };
            fit = f;
            if kind == Kind::Link {
                fit.group += 2; // a program's web page is rarely what is looked for
            }
        }
        counts[0] += 1;
        let own = match kind {
            Kind::Program => 1,
            Kind::Game => 2,
            Kind::Link => 0,
        };
        if own > 0 {
            counts[own] += 1;
        }
        if only == 0 || own == only as usize {
            hits.push((fit, used(a), App { kind, ..a.clone() }));
        }
    }
    if q.is_empty() {
        let mut all: Vec<App> = hits.iter().map(|h| h.2.clone()).collect();
        let mut top: Vec<_> = hits.into_iter().filter(|h| h.1 > 0.0).collect();
        top.sort_by(|a, b| b.1.total_cmp(&a.1).then_with(|| a.2.lname.cmp(&b.2.lname)));
        // whole rows of them, and only above a list that is too long to see at a glance
        let cols = cols.max(1);
        let room = (4usize.div_ceil(cols) * cols).max(cols);
        let n = if all.len() > room * 3 { top.len().min(room) / cols * cols } else { 0 };
        let mut list: Vec<App> = top.into_iter().take(n).map(|h| h.2).collect();
        list.append(&mut all);
        return Found { apps: list, recent: n, counts };
    }
    hits.sort_by(|a, b| {
        (a.0.group.cmp(&b.0.group)).then(b.1.total_cmp(&a.1)).then(a.0.tier.cmp(&b.0.tier)).then_with(|| a.2.lname.cmp(&b.2.lname))
    });
    Found { apps: hits.into_iter().map(|h| h.2).collect(), recent: 0, counts }
}

/// The window in front is of the program (or `shell:AppsFolder\\<id>`) `target`, and has been for a
/// moment: the entry in the list that starts it counts as used.
pub(crate) fn in_front(target: &str) {
    let Ok(apps) = APPS.lock() else { return };
    let name = entry_of(&apps, target).map(|a| a.lname.clone());
    drop(apps);
    if let Some(n) = name {
        crate::usage::used(&n);
    }
}

fn entry_of<'a>(apps: &'a [App], target: &str) -> Option<&'a App> {
    if target.to_lowercase().starts_with("shell:") {
        return apps.iter().find(|a| a.target.eq_ignore_ascii_case(target));
    }
    let path = plain_path(target);
    let inside = |dir: &str| !dir.is_empty() && path.strip_prefix(dir).is_some_and(|r| r.starts_with('\\'));
    let stem = crate::finder::fold(exe_stem(&path));
    apps.iter()
        .find(|a| !a.exe.is_empty() && a.exe == path)
        .or_else(|| apps.iter().find(|a| inside(&a.dir)))
        // an installer's shortcut doesn't tell what it starts: then by its name
        .or_else(|| apps.iter().find(|a| a.exe.is_empty() && a.stamp != 0 && a.kind != Kind::Link && !stem.is_empty() && crate::finder::fold(&a.name) == stem))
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
        names.sort_by_key(|n| std::cmp::Reverse(n.split('_').nth(1).and_then(crate::launcher::version)));
        for full in &names {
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
    Only(u8), // which apps to show: a place in FILTERS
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
    results: Vec<App>,
    recent: usize,      // see Found
    counts: [usize; 3], // see Found
    only: u8,           // a place in FILTERS; back to All each time Start opens
    apps_ver: usize, // the app list `results` was made from (see APPS_VER)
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
        let exe = wide(&crate::open::system("powercfg.exe"));
        ShellExecuteW(None, w!("runas"), PCWSTR(exe.as_ptr()), w!("/hibernate on"), PCWSTR::null(), SW_HIDE);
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
    let view = crate::config::load().start_view.clamp(0, 2) as u8;
    let cols = list_cols(view, w, scale);
    let apps_ver = APPS_VER.load(Ordering::SeqCst);
    let found = search("", 0, cols);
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
        apps_ver,
        results: found.apps,
        recent: found.recent,
        counts: found.counts,
        only: 0,
        sel: 0,
        first: 0,
        rows_vis: 8,
        rects: Vec::new(),
        hover: None,
        cur: None,
        view,
        cols,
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
        text(dc, p.f_med, ["Search apps", "Search programs", "Search games"][p.only as usize % 3], tbox, DIM, DT_LEFT | DT_VCENTER | DT_SINGLELINE);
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

    // header: what is shown, and the three view toggles on the right ------------------------
    let list_top = sb.b + d(32.0);
    let list_bot = bar_top - chips_h - d(4.0);
    let head = R { l: pad, t: sb.b + d(6.0), r: p.w - pad, b: list_top - d(4.0) };
    let mut l = head.l;
    for (i, name) in FILTERS.iter().enumerate() {
        // while searching: how many of each there are
        let label = if p.query.trim().is_empty() { name.to_string() } else { format!("{name} {}", p.counts[i]) };
        let r = R { l, r: l + text_width(dc, p.f_small, &label) + d(16.0), ..head };
        let on = p.only as usize == i;
        if on {
            cv.rrect(r, d(5.0) as f32, CARD, 1.0);
        }
        text(dc, p.f_small, &label, r, if on { TEXT } else { DIM }, DT_CENTER | DT_VCENTER | DT_SINGLELINE);
        p.rects.push((r, A::Only(i as u8)));
        l = r.r + d(2.0);
    }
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
    let cols = list_cols(p.view, p.w, p.scale);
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
        let line = R { l: pad, t: list_top, r: p.w - pad, b: list_top + d(40.0) };
        text(dc, p.f_med, ["No apps found", "No programs found", "No games found"][p.only as usize % 3], line, DIM, DT_CENTER | DT_VCENTER | DT_SINGLELINE);
        if p.only != 0 && p.counts[0] > 0 {
            let more = format!("Press Enter to see {} in All", p.counts[0]);
            text(dc, p.f_small, &more, R { t: line.b - d(8.0), b: line.b + d(16.0), ..line }, DIM, DT_CENTER | DT_VCENTER | DT_SINGLELINE);
        }
    }
    {
        let cw = (p.w - pad * 2) / cols as i32;
        for k in 0..p.rows_vis {
            let pos = p.first + k;
            let Some(app) = p.results.get(pos) else { break };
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
                let tag = if pos < p.recent { "Recent" } else { app.tag };
                if p.view == 0 && !tag.is_empty() {
                    let tw = text_width(dc, p.f_small, tag);
                    text(dc, p.f_small, tag, R { l: name_r - tw, t: cell.t, r: name_r, b: cell.b }, DIM, DT_RIGHT | DT_VCENTER | DT_SINGLELINE);
                    name_r -= tw + d(10.0);
                }
                let font = p.f_name;
                text(dc, font, &app.name, R { l: cell.l + d(5.0) + isz + d(9.0), t: cell.t, r: name_r, b: cell.b }, TEXT, DT_LEFT | DT_VCENTER | DT_SINGLELINE | DT_END_ELLIPSIS);
            }
            p.rects.push((cell, A::App(pos)));
        }
        // a line between the recently used apps and the whole list
        if p.recent > p.first && p.recent < p.first + p.rows_vis {
            let y = list_top + ((p.recent - p.first) / cols) as i32 * row_h;
            cv.fill(R { l: pad + d(5.0), t: y, r: p.w - pad - d(5.0), b: y + 1 }, BORDER);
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
fn shutdown(args: &[&str]) {
    let _ = std::process::Command::new(crate::open::system("shutdown.exe")).args(args).creation_flags(0x0800_0000).spawn();
}

unsafe fn launch(app: &App) {
    crate::usage::used(&app.lname);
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
            let _ = windows::Win32::System::Shutdown::LockWorkStation();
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
            shutdown(&["/l"]);
        }
        A::Restart => {
            dismiss_me(hwnd);
            shutdown(&["/r", "/t", "0"]);
        }
        A::Shutdown => {
            dismiss_me(hwnd);
            shutdown(&["/s", "/t", "0"]);
        }
        A::View(_) | A::Only(_) | A::Search => {}
    }
}

/// Handle a click or Enter on `a`; returns what to perform once the state borrow is released.
fn activate(p: &mut St, a: A) -> Option<(A, Option<App>)> {
    match a {
        A::View(v) => {
            if p.view != v {
                p.view = v;
                relist(p); // another number of recently used apps fits
                p.follow_sel = true;
                crate::config::ini_set("start_view", &v.to_string());
            }
            None
        }
        A::Only(i) => {
            show_only(p, i);
            p.cur = Some(a);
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
        A::App(pos) => match p.results.get(pos).cloned() {
            Some(app) => Some((a, Some(app))),
            None => {
                // Enter with nothing found: maybe it is only filtered out
                if p.only != 0 && p.counts[0] > 0 {
                    show_only(p, 0);
                }
                None
            }
        },
        other => Some((other, None)),
    }
}

fn refill(p: &mut St) {
    p.apps_ver = APPS_VER.load(Ordering::SeqCst);
    let found = search(&p.query, p.only, list_cols(p.view, p.w, p.scale));
    (p.results, p.recent, p.counts) = (found.apps, found.recent, found.counts);
}

fn retype(p: &mut St) {
    refill(p);
    p.sel = 0;
    p.first = 0;
    p.cur = None;
    p.follow_sel = true;
}

/// Switch between everything, programs and games.
fn show_only(p: &mut St, only: u8) {
    p.only = only;
    p.hover = None;
    retype(p);
}

/// The app list changed while Start is open (something was installed or removed): show it, with
/// the same app still selected.
fn relist(p: &mut St) {
    let at = p.results.get(p.sel).map(|a| a.target.clone());
    let was_recent = p.sel < p.recent;
    refill(p);
    // a recently used app is in the list twice: stay on the one that was selected
    let from = if was_recent { 0 } else { p.recent };
    let is = |a: &App| Some(&a.target) == at.as_ref();
    p.sel = p.results.iter().skip(from).position(is).map(|i| i + from).or_else(|| p.results.iter().position(is)).unwrap_or(0);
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
            } else if with_st(|p| p.apps_ver != APPS_VER.load(Ordering::SeqCst)).unwrap_or(false) {
                with_st(relist);
                let _ = InvalidateRect(Some(hwnd), None, false);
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
                        if let Some(app) = p.results.get(p.sel).cloned() {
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
                // Ctrl+Tab / Ctrl+Shift+Tab: everything, programs, games
                0x09 if ctrl => {
                    with_st(|p| {
                        let n = FILTERS.len() as u8;
                        show_only(p, (p.only + if shift { n - 1 } else { 1 }) % n);
                    });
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
/// How many apps are next to each other in a list `w` wide.
fn list_cols(view: u8, w: i32, scale: f64) -> usize {
    let d = |v: f32| (v * scale as f32).round() as i32;
    match view {
        0 => 1,
        1 => 2,
        _ => ((w - d(14.0) * 2) / d(42.0)).max(1) as usize,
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
            A::Only(0) => "Show everything (Ctrl+Tab switches)",
            A::Only(1) => "Show only programs (Ctrl+Tab switches)",
            A::Only(_) => "Show only games (Ctrl+Tab switches)",
            A::App(pos) if p.view > 0 => {
                let app = p.results.get(pos)?;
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
    } else if app.kind == Kind::Game || has(&["game", "play", "launcher"]) {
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
        // never past the end of the data: the program that copied it may have left out the NUL
        let text = std::slice::from_raw_parts(ptr, GlobalSize(g) / 2);
        let s = String::from_utf16_lossy(text.split(|c| *c == 0).next().unwrap_or(&[]));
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
    lnk_target_args(path).map(|x| x.0).filter(|t| !t.is_empty())
}

/// What a shortcut opens, and the arguments it gives it.
fn lnk_target_args(path: &str) -> Option<(String, String)> {
    use windows::Win32::System::Com::{IPersistFile, STGM_READ};
    use windows::Win32::UI::Shell::{IShellLinkW, ShellLink};
    unsafe {
        let link: IShellLinkW = CoCreateInstance(&ShellLink, None, CLSCTX_INPROC_SERVER).ok()?;
        let pf: IPersistFile = link.cast().ok()?;
        let wp = wide(path);
        pf.Load(PCWSTR(wp.as_ptr()), STGM_READ).ok()?;
        let text = |buf: &[u16]| String::from_utf16_lossy(buf.split(|c| *c == 0).next().unwrap_or(&[]));
        let (mut target, mut args) = ([0u16; 520], [0u16; 2048]);
        link.GetPath(&mut target, std::ptr::null_mut(), 0).ok()?;
        let _ = link.GetArguments(&mut args);
        Some((text(&target), text(&args)))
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
    crate::usage::used(&app.lname);
    crate::open::as_admin(&app.target, "");
}

/// Opens the right-click menu for the app at result position `pos`.
unsafe fn app_menu(hwnd: HWND, pos: usize) {
    let Some((app, scale)) = with_st(|p| p.results.get(pos).cloned().map(|a| (a, p.scale))).flatten() else { return };
    use crate::quick::MenuItem;
    // what the taskbar pins: the program, or for a Store app its place in the Apps folder
    let exe = if app.store { Some(app.target.clone()) } else { app_exe(&app) };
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
    // where the filters have it, for when AWM took it for the wrong thing
    let game = app.kind == Kind::Game;
    items.push(MenuItem::sep());
    items.push(MenuItem::new(5, if game { "Move to Programs" } else { "Move to Games" }));
    if crate::usage::known().scores.contains_key(&app.lname) {
        items.push(MenuItem::new(6, "Forget it was used"));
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
                                crate::open::explorer(&format!("/select,\"{f}\""));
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
                5 | 6 => {
                    if id == 5 {
                        crate::usage::set_game(&app.lname, !game);
                    } else {
                        crate::usage::forget(&app.lname);
                    }
                    with_st(relist);
                    let _ = InvalidateRect(Some(hwnd), None, false);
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
    if h != 0 {
        MADE.with(|m| m.borrow_mut().insert(aumid.to_string(), h)); // a miss may only be an app being updated
    }
    h
}

pub fn target_icon(target: &str) -> isize {
    thread_local! { static MADE: RefCell<HashMap<String, isize>> = RefCell::new(HashMap::new()); }
    if let Some(h) = MADE.with(|m| m.borrow().get(target).copied()) { return h; }
    let h = unsafe { load_icon(&Ico::Shell(target.to_string())).map(|px| pixels_icon(&px)).unwrap_or(0) };
    if h != 0 {
        MADE.with(|m| m.borrow_mut().insert(target.to_string(), h));
    }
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

// ============================================================================
//  Tests
// ============================================================================
#[cfg(test)]
fn test_app(name: &str, kind: Kind) -> App {
    App { name: name.into(), lname: name.to_lowercase(), target: format!("C:\\{name}.lnk"), kind, ..App::default() }
}

#[cfg(test)]
fn names(f: &Found) -> Vec<&str> {
    f.apps.iter().map(|a| a.name.as_str()).collect()
}

#[test]
fn of_two_that_fit_the_one_used_lately_is_first() {
    let apps = ["Steam", "Stellaris", "Visual Studio Code", "System Stats", "Best"].map(|n| test_app(n, Kind::Program));
    let mut known = crate::usage::Known::default();
    assert_eq!(names(&find(&apps, "st", 0, 1, &known)), ["Steam", "Stellaris", "System Stats", "Visual Studio Code", "Best"]);
    known.scores = [("visual studio code".to_string(), 1.0), ("stellaris".to_string(), 3.0), ("best".to_string(), 9.0)].into();
    // (but not before the ones that fit better)
    assert_eq!(names(&find(&apps, "st", 0, 1, &known)), ["Stellaris", "Visual Studio Code", "Steam", "System Stats", "Best"]);
    // and what was typed in full is what is meant
    assert_eq!(names(&find(&apps, "steam", 0, 1, &known))[0], "Steam");
}

#[test]
fn programs_and_games_can_be_shown_apart() {
    let apps = [test_app("Steam", Kind::Program), test_app("Stellaris", Kind::Game), test_app("Steam Support", Kind::Link), test_app("Stage", Kind::Program)];
    let mut known = crate::usage::Known::default();
    let all = find(&apps, "st", 0, 1, &known);
    assert_eq!((names(&all), all.counts), (vec!["Stage", "Steam", "Stellaris", "Steam Support"], [4, 2, 1]));
    assert_eq!(names(&find(&apps, "st", 1, 1, &known)), ["Stage", "Steam"]);
    assert_eq!(names(&find(&apps, "", 2, 1, &known)), ["Stellaris"]);
    // moved by hand
    known.games.insert("stage".into(), true);
    assert_eq!(names(&find(&apps, "", 2, 1, &known)), ["Stellaris", "Stage"]);
}

#[test]
fn recently_used_apps_go_above_a_long_list_in_whole_rows() {
    let apps: Vec<App> = (10..60).map(|i| test_app(&format!("App {i}"), Kind::Program)).collect();
    let mut known = crate::usage::Known::default();
    assert_eq!(find(&apps, "", 0, 1, &known).recent, 0);
    known.scores = (20..25).map(|i| (format!("app {i}"), i as f64)).collect();
    let f = find(&apps, "", 0, 1, &known);
    assert_eq!((f.recent, f.apps.len()), (4, 54));
    assert_eq!(names(&f)[..5], ["App 24", "App 23", "App 22", "App 21", "App 10"]);
    assert_eq!(find(&apps, "", 0, 2, &known).recent, 4);
    assert_eq!(find(&apps, "", 0, 8, &known).recent, 0, "not a row of eight yet");
    assert_eq!(find(&apps[..8], "", 0, 1, &known).recent, 0);
    assert_eq!(find(&apps, "app", 0, 1, &known).recent, 0);
}

#[test]
fn a_web_page_does_not_hide_the_program_with_its_name() {
    let web = App { url: "https://www.geeks3d.com/discord/".into(), ..test_app("Discord", Kind::Link) };
    let app = App { target: "C:\\Discord.lnk".into(), ..test_app("Discord", Kind::Program) };
    for order in [[web.clone(), app.clone()], [app, web]] {
        let mut list = Vec::new();
        order.into_iter().for_each(|a| add_app(&mut list, a));
        assert_eq!(list.len(), 1);
        assert!(list[0].kind == Kind::Program && list[0].target == "C:\\Discord.lnk");
    }
    // a game and its shortcut are one, also when a file can't have the game's name
    let game = |name: &str, dir: &str| App { url: "steam://rungameid/1".into(), dir: dir.into(), ..test_app(name, Kind::Game) };
    let mut list = Vec::new();
    add_app(&mut list, game("Game Two", ""));
    add_app(&mut list, game("Game: Two", "g:\\two"));
    assert_eq!((list.len(), list[0].name.as_str(), list[0].dir.as_str()), (1, "Game Two", "g:\\two"));
}

#[test]
fn shortcuts_are_told_apart() {
    let url = |u: &str| {
        let i = url_info(&format!("[InternetShortcut]\r\nIconIndex=0\r\nURL={u}\r\n"));
        (i.kind, i.tag)
    };
    assert_eq!(url("steam://rungameid/440"), (Kind::Game, "Steam"));
    assert_eq!(url("steam://rungameid/431960"), (Kind::Program, "Steam")); // Wallpaper Engine
    assert_eq!(url("com.epicgames.launcher://apps/fn%3A4f%3AFortnite?action=launch"), (Kind::Game, "Epic"));
    assert_eq!(url("https://nodejs.org/"), (Kind::Link, "Web"));
    assert_eq!(url("ms-settings:"), (Kind::Program, ""));

    let known: HashSet<String> = ["c:\\roblox\\robloxplayerbeta.exe".to_string()].into();
    let lnk = |target: &str, args: &str| lnk_info("C:\\x.lnk", target, args, &known);
    assert_eq!(lnk("C:\\Roblox\\RobloxPlayerBeta.exe", "").kind, Kind::Game);
    assert_eq!(lnk("G:\\SteamLibrary\\steamapps\\common\\PEAK\\PEAK.exe", "").kind, Kind::Game);
    assert_eq!(lnk("C:\\Riot Games\\Riot Client\\RiotClientServices.exe", "--launch-product=valorant").kind, Kind::Game);
    assert_eq!(lnk("C:\\Program Files\\Epic Games\\Launcher\\Portal\\EpicGamesLauncher.exe", "").kind, Kind::Program);
    assert_eq!(lnk("C:\\Program Files (x86)\\Steam\\Steam.exe", "").kind, Kind::Program);
    assert_eq!(lnk("C:\\Program Files\\VideoLAN\\VLC\\NEWS.txt", "").kind, Kind::Link);
    assert_eq!(lnk("C:\\D\\Update.exe", "--processStart Discord.exe").exe, "c:\\d\\discord.exe");
    assert_eq!(lnk("C:\\Windows\\Installer\\{1}\\Icon.exe", "").exe, "");
}

#[test]
fn a_running_program_is_matched_to_its_entry() {
    let with = |name: &str, exe: &str, dir: &str, stamp: u64| App { exe: exe.into(), dir: dir.into(), stamp, ..test_app(name, Kind::Program) };
    let store = App { target: "shell:AppsFolder\\Claude_x!Claude".into(), store: true, ..test_app("Claude", Kind::Program) };
    let apps = [with("Discord", "c:\\discord\\discord.exe", "", 1), with("PEAK", "", "g:\\common\\peak", 0), with("OneCommander", "", "", 1), store];
    let of = |t: &str| entry_of(&apps, t).map(|a| a.name.as_str());
    assert_eq!(of("C:\\Discord\\app-1.0.9164\\Discord.exe"), Some("Discord"));
    assert_eq!(of("G:\\common\\PEAK\\bin\\game.exe"), Some("PEAK"));
    assert_eq!(of("G:\\common\\PEAKS\\game.exe"), None);
    assert_eq!(of("C:\\Program Files\\OneCommander\\OneCommander.exe"), Some("OneCommander"));
    assert_eq!(of("shell:appsfolder\\claude_x!claude"), Some("Claude"));
    assert_eq!(of("C:\\Windows\\other.exe"), None);
}

/// Not a check: the README's picture of Start, and of a search that is typed wrong (see pictures.rs).
#[test]
#[ignore]
fn readme_picture_of_start() {
    use crate::pictures::{self, S};
    const QUERY: &str = "claculater";
    let list = [
        "Calculator", "Calendar", "Chat", "Cloud Drive", "Code Editor", "Downloads", "Files", "Mail", "Maps", "Music Player", "Notes", "Paint Studio",
        "Photos", "Screen Recorder", "Terminal", "Weather", "Web Browser",
    ];
    let games = [("Castle of Cats", "Steam"), ("Star Courier", "Steam"), ("Turnip Tycoon", "Epic")];
    let mut apps: Vec<App> = list.iter().map(|n| test_app(n, Kind::Program)).collect();
    apps.extend(games.iter().map(|(n, tag)| App { tag, ..test_app(n, Kind::Game) }));
    apps.sort_by(|a, b| a.lname.cmp(&b.lname));
    for a in &mut apps {
        let px = pictures::app(&a.name, ISRC);
        let pre = |p: u32, sh: u32| (((p >> sh) & 255) * (p >> 24) / 255) << sh;
        let px = px.iter().map(|&p| p & 0xFF00_0000 | pre(p, 16) | pre(p, 8) | pre(p, 0)).collect();
        PIX.lock().unwrap().get_or_insert_with(HashMap::new).insert(a.name.clone(), px);
        a.icon = Ico::Shell(a.name.clone());
    }
    let mut known = crate::usage::Known::default();
    for (i, n) in ["web browser", "music player", "star courier", "code editor"].iter().enumerate() {
        known.scores.insert(n.to_string(), 9.0 - i as f64);
    }
    // the real search, and it finds nothing else
    let found = find(&apps, QUERY, 0, 1, &known);
    assert_eq!(names(&found), ["Calculator"]);
    std::env::set_var("USERNAME", "You");
    let px = |v: f64| (v * S).round() as i32;
    let (w, h) = (px(380.0), px(560.0));
    let gap = px(24.0);
    unsafe {
        pictures::segoe();
        let mut out = Back::new(gap * 3 + w * 2, gap * 2 + h);
        let all = R { l: 0, t: 0, r: out.w, b: out.h };
        let (sw, sh) = ((out.w as f64 / S) as i32, (out.h as f64 / S) as i32);
        let svg = format!(r#"<svg xmlns="http://www.w3.org/2000/svg" width="{sw}" height="{sh}">{}</svg>"#, pictures::dusk(0, 0, sw, sh));
        pictures::lay(&out, &pictures::draw(&svg, out.w, out.h), out.w, (0, 0), all, 0.0);
        for (i, q) in ["", QUERY].into_iter().enumerate() {
            let found = find(&apps, q, 0, 1, &known);
            let end = q.chars().count();
            let mut st = St {
                hwnd: pictures::window(),
                scale: S,
                back: Back::new(w, h),
                w,
                h,
                query: q.into(),
                caret: end,
                anchor: end,
                undo: Vec::new(),
                redo: Vec::new(),
                typing: false,
                apps_ver: 0,
                results: found.apps,
                recent: found.recent,
                counts: found.counts,
                only: 0,
                sel: 0,
                first: 0,
                rows_vis: 8,
                rects: Vec::new(),
                hover: None,
                cur: None,
                view: 0,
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
            for _ in 0..30 {
                paint(&mut st, HDC::default());
                std::thread::sleep(std::time::Duration::from_millis(16));
            }
            let _ = GdiFlush();
            let x = gap + i as i32 * (w + gap);
            let at = R { l: x, t: gap, r: x + w, b: gap + h };
            let rad = (crate::popfx::RADIUS * S) as f32;
            for k in (1..=20).rev() {
                let k = k * 2;
                out.canvas().rrect(R { l: at.l - k, t: at.t - k + 8, r: at.r + k, b: at.b + k + 8 }, rad + k as f32, 0, 0.018);
            }
            pictures::lay(&out, &pictures::solid(&st.back), w, (x, gap), at, rad);
            st.back.free();
        }
        pictures::save("start", &out, &[all], px(10.0) as f32);
        out.free();
    }
}
