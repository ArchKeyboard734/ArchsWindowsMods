//! A window can belong to a renderer that can't start the app on its own.
//! Keep the launch executable as the taskbar identity, even after the app exits.
use std::cell::RefCell;
use std::collections::HashMap;
use std::path::{Path, PathBuf};

use windows::Win32::Foundation::{CloseHandle, HWND};
use windows::Win32::System::Diagnostics::ToolHelp::*;
use windows::Win32::UI::WindowsAndMessaging::GetWindowThreadProcessId;

fn compact(s: &str) -> String {
    s.chars().filter(|c| !matches!(c, ' ' | '-' | '_' | '.')).map(|c| c.to_ascii_lowercase()).collect()
}

// Only inspect processes with helper roles. A browser, editor or game started
// by another app must still get its own pin.
fn helper_prefix(exe: &Path) -> Option<String> {
    if !exe.extension()?.eq_ignore_ascii_case("exe") {
        return None;
    }
    let stem = compact(exe.file_stem()?.to_str()?);
    ["webhelper", "browserhelper", "cefhelper", "uihelper", "helper", "browsersubprocess",
     "cefsubprocess", "subprocess", "qtwebengineprocess", "renderer", "webviewhost", "webview2", "webview"]
        .iter().find_map(|suffix| stem.strip_suffix(suffix).map(str::to_owned))
}

fn install_dirs(exe: &Path) -> impl Iterator<Item = &Path> {
    exe.ancestors().skip(1).take(6).take_while(|dir| {
        let Some(name) = dir.file_name().and_then(|n| n.to_str()) else { return false };
        !matches!(name.to_ascii_lowercase().as_str(),
            "program files" | "program files (x86)" | "windowsapps" | "windows" | "system32" |
            "users" | "appdata" | "local" | "roaming" | "programdata" | "common files" |
            "desktop" | "downloads" | "temp" | "steamapps")
    })
}

fn related(helper: &Path, candidate: &Path) -> bool {
    let Some(dir) = candidate.parent() else { return false };
    if helper_prefix(candidate).is_some() || !candidate.extension().is_some_and(|ext| ext.eq_ignore_ascii_case("exe")) {
        return false;
    }
    // The launcher normally sits above the helper. Also allow sibling folders
    // when the common directory carries the launcher's own name.
    let name = compact(candidate.file_stem().and_then(|n| n.to_str()).unwrap_or(""));
    install_dirs(helper).any(|p| {
        p.as_os_str().eq_ignore_ascii_case(dir.as_os_str()) ||
            (p.file_name().and_then(|s| s.to_str()).is_some_and(|s| compact(s) == name)
                && install_dirs(candidate).any(|q| q.as_os_str().eq_ignore_ascii_case(p.as_os_str())))
    })
}

// One snapshot when a new helper window appears, never on a paint or animation tick.
// Check start times as an exited parent's PID can have been reused.
unsafe fn parent_client(hwnd: HWND, helper: &Path) -> Option<String> {
    let mut pid = 0;
    GetWindowThreadProcessId(hwnd, Some(&mut pid));
    let snapshot = CreateToolhelp32Snapshot(TH32CS_SNAPPROCESS, 0).ok()?;
    let mut entry = PROCESSENTRY32W { dwSize: std::mem::size_of::<PROCESSENTRY32W>() as u32, ..Default::default() };
    let mut parents = HashMap::new();
    let mut ok = Process32FirstW(snapshot, &mut entry);
    while ok.is_ok() {
        parents.insert(entry.th32ProcessID, entry.th32ParentProcessID);
        ok = Process32NextW(snapshot, &mut entry);
    }
    let _ = CloseHandle(snapshot);
    let (actual, Some(mut born)) = crate::taskbar::process_image(pid)? else { return None };
    if !actual.eq_ignore_ascii_case(helper.to_str()?) {
        return None;
    }
    for _ in 0..6 {
        pid = *parents.get(&pid)?;
        let (image, Some(created)) = crate::taskbar::process_image(pid)? else { return None };
        if created > born {
            return None;
        }
        let path = Path::new(&image);
        if helper_prefix(path).is_none() {
            return (related(helper, path) && path.is_file()).then_some(image);
        }
        born = created;
    }
    None
}

fn shortcut_client(helper: &Path, prefix: &str) -> Option<String> {
    let folders: Vec<_> = install_dirs(helper).filter_map(|p| p.file_name()?.to_str().map(compact)).collect();
    let targets = crate::start::shortcut_exes(|name| {
        let name = compact(name);
        (!prefix.is_empty() && name == prefix) || folders.contains(&name)
    });
    unique_client(helper, targets.into_iter().filter(|target| Path::new(target).is_file()))
}

fn unique_client(helper: &Path, targets: impl Iterator<Item = String>) -> Option<String> {
    let mut found: Option<String> = None;
    for target in targets {
        let path = Path::new(&target);
        if path.as_os_str().eq_ignore_ascii_case(helper.as_os_str()) {
            return None; // the helper itself has a shortcut
        }
        if !related(helper, path) {
            continue;
        }
        if found.as_ref().is_some_and(|old| !old.eq_ignore_ascii_case(&target)) {
            return None;
        }
        found.get_or_insert(target);
    }
    found
}

/// Recover a saved pin without a running process, including portable apps with
/// no Start link (e.g. Foo\bin\FooWebHelper.exe and Foo\Foo.exe).
fn offline_client(helper: &Path, prefix: &str) -> Option<String> {
    if !prefix.is_empty() {
        for dir in install_dirs(helper) {
            let cef_root = helper.ancestors().nth(4) == Some(dir)
                && helper.ancestors().nth(2)?.ends_with(r"bin\cef");
            if compact(dir.file_name()?.to_str()?) == prefix || cef_root {
                let client = dir.join(format!("{prefix}.exe"));
                if client.is_file() {
                    return Some(client.to_string_lossy().into_owned());
                }
            }
        }
    }
    shortcut_client(helper, prefix)
}

pub fn resolve(path: String, hwnd: Option<HWND>) -> String {
    let exe = Path::new(&path);
    let Some(prefix) = helper_prefix(exe) else { return path };
    hwnd.and_then(|h| unsafe { parent_client(h, exe) })
        .or_else(|| offline_client(exe, &prefix))
        .unwrap_or(path)
}

// ---------------------------------------------------------------- apps that update themselves
// Packaged (Store) apps live in "WindowsApps\Name_<version>_x64__Publisher", and Squirrel apps
// (Discord, Slack...) in "app-<version>". Both get a new folder with every update, so a path
// saved before one stops existing after it.

/// A path inside a Windows package: its family ("Name_Publisher") and the file's path within it.
struct Packaged {
    family: String,
    suffix: String,
}

fn packaged(path: &str) -> Option<Packaged> {
    const MARK: &str = "\\windowsapps\\";
    let path = path.replace('/', "\\");
    let start = path.to_ascii_lowercase().find(MARK)? + MARK.len();
    let (folder, suffix) = path[start..].split_once('\\')?;
    let (name, rest) = folder.split_once('_')?;
    let publisher = rest.rsplit('_').next()?;
    if name.is_empty() || publisher.is_empty() || suffix.is_empty() || !rest.contains("__") {
        return None;
    }
    Some(Packaged { family: format!("{name}_{publisher}"), suffix: suffix.to_string() })
}

/// "19.39161.7.0" as numbers, so 1.10 is newer than 1.9.
pub fn version(s: &str) -> Option<Vec<u64>> {
    s.split(['.', '-']).map(|n| n.parse().ok()).collect()
}

/// The version of a Squirrel app folder ("app-1.0.9001").
fn squirrel_version(folder: &str) -> Option<Vec<u64>> {
    let (pre, v) = folder.split_at_checked(4)?;
    pre.eq_ignore_ascii_case("app-").then(|| version(v)).flatten().filter(|v| v.len() > 1)
}

/// The path with its version left out: the same for every version of one program, and different
/// for any other program.
fn versionless(path: &str) -> Option<String> {
    if let Some(p) = packaged(path) {
        return Some(format!("{}\\{}", p.family, p.suffix).to_ascii_lowercase());
    }
    let mut found = false;
    let parts: Vec<&str> = path
        .split(['\\', '/'])
        .map(|c| if squirrel_version(c).is_some() { found = true; "app-*" } else { c })
        .collect();
    found.then(|| parts.join("\\").to_ascii_lowercase())
}

/// Whether two paths are the same program, whichever version of it each one is from.
pub fn same_program(a: &str, b: &str) -> bool {
    if a.eq_ignore_ascii_case(b) {
        return true;
    }
    let file = |p: &'_ str| p.rsplit(['\\', '/']).next().unwrap_or("").to_ascii_lowercase();
    file(a) == file(b) && versionless(a).is_some_and(|x| versionless(b) == Some(x))
}

/// Whether two programs were installed together (a launcher and what it starts).
pub fn same_install(a: &str, b: &str) -> bool {
    match (packaged(a), packaged(b)) {
        (Some(a), Some(b)) => a.family.eq_ignore_ascii_case(&b.family),
        (None, None) => install_dirs(Path::new(a)).any(|p| install_dirs(Path::new(b)).any(|q| p.as_os_str().eq_ignore_ascii_case(q.as_os_str()))),
        _ => false,
    }
}

/// Whether `path` is in the package of the app `shell:AppsFolder\\<family>!<id>`.
pub fn in_package_of(path: &str, target: &str) -> bool {
    let family = target.rsplit('\\').next().and_then(|id| id.split_once('!')).map(|x| x.0);
    family.is_some_and(|f| packaged(path).is_some_and(|p| p.family.eq_ignore_ascii_case(f)))
}

/// The install folders of a package family for this user, newest version first.
pub fn package_roots(family: &str) -> Vec<PathBuf> {
    use windows::core::{PCWSTR, PWSTR};
    use windows::Win32::Foundation::{ERROR_INSUFFICIENT_BUFFER, ERROR_SUCCESS};
    use windows::Win32::Storage::Packaging::Appx::{GetPackagePathByFullName, GetPackagesByPackageFamily};
    let wide: Vec<u16> = family.encode_utf16().chain(std::iter::once(0)).collect();
    let mut found: Vec<(Vec<u64>, PathBuf)> = Vec::new();
    unsafe {
        let (mut n, mut len) = (0u32, 0u32);
        if GetPackagesByPackageFamily(PCWSTR(wide.as_ptr()), &mut n, None, &mut len, None) != ERROR_INSUFFICIENT_BUFFER || n == 0 {
            return Vec::new();
        }
        let mut names = vec![PWSTR::null(); n as usize];
        let mut buf = vec![0u16; len as usize];
        if GetPackagesByPackageFamily(PCWSTR(wide.as_ptr()), &mut n, Some(names.as_mut_ptr()), &mut len, Some(PWSTR(buf.as_mut_ptr()))) != ERROR_SUCCESS {
            return Vec::new();
        }
        for name in names.iter().take(n as usize) {
            let mut path = [0u16; 1024];
            let mut len = path.len() as u32;
            if GetPackagePathByFullName(PCWSTR(name.0), &mut len, Some(PWSTR(path.as_mut_ptr()))) != ERROR_SUCCESS {
                continue;
            }
            let end = path.iter().position(|c| *c == 0).unwrap_or(path.len());
            let full = name.to_string().unwrap_or_default();
            found.push((full.split('_').nth(1).and_then(version).unwrap_or_default(), PathBuf::from(String::from_utf16_lossy(&path[..end]))));
        }
    }
    found.sort_by(|a, b| b.0.cmp(&a.0));
    found.into_iter().map(|x| x.1).collect()
}

/// Where the program at `path` is now, if an update moved it since the path was saved.
pub fn moved_to(path: &str) -> Option<String> {
    let now = if let Some(p) = packaged(path) {
        if Path::new(path).is_file() {
            return None;
        }
        package_roots(&p.family).into_iter().map(|r| r.join(&p.suffix)).find(|f| f.is_file())
    } else {
        let exe = Path::new(path);
        let folder = exe.ancestors().skip(1).find(|d| d.file_name().and_then(|n| n.to_str()).and_then(squirrel_version).is_some())?;
        let suffix = exe.strip_prefix(folder).ok()?;
        // Squirrel keeps the version before around, and starting that one would run the old app
        std::fs::read_dir(folder.parent()?)
            .ok()?
            .flatten()
            .filter_map(|e| Some((squirrel_version(e.file_name().to_str()?)?, e.path().join(suffix))))
            .filter(|(_, f)| f.is_file())
            .max_by(|a, b| a.0.cmp(&b.0))
            .map(|x| x.1)
    }?;
    let now = now.to_string_lossy().into_owned();
    (!now.eq_ignore_ascii_case(path)).then_some(now)
}

/// The id of the app in a package manifest that starts `suffix` (a path within the package). The
/// first one listed counts: later ones are variants of it, started with other parameters.
fn manifest_app(xml: &str, suffix: &str) -> Option<String> {
    let want = suffix.replace('/', "\\");
    for (i, tag) in xml.match_indices("<Application") {
        let rest = &xml[i + tag.len()..];
        if !rest.starts_with(char::is_whitespace) {
            continue; // <Applications>
        }
        let head = &rest[..rest.find('>')?];
        let attr = |name: &str| {
            head.match_indices(name).find_map(|(k, _)| {
                let after = head[k + name.len()..].trim_start().strip_prefix('=')?.trim_start();
                let quote = after.chars().next().filter(|q| matches!(q, '"' | '\''))?;
                head[..k].ends_with(char::is_whitespace).then(|| after[1..].split(quote).next()).flatten()
            })
        };
        if attr("Executable").is_some_and(|e| e.replace('/', "\\").eq_ignore_ascii_case(&want)) {
            return attr("Id").map(str::to_string);
        }
    }
    None
}

/// The `shell:AppsFolder` target that starts the packaged program at `path` (which may be from a
/// version that is no longer installed).
pub fn package_target(path: &str) -> Option<String> {
    thread_local! {
        // misses are asked again after a while: the app may have been halfway through an update
        static SEEN: RefCell<HashMap<String, (Option<String>, f64)>> = RefCell::new(HashMap::new());
    }
    let p = packaged(path)?;
    let now = crate::util::now_ms();
    if let Some((hit, t)) = SEEN.with(|m| m.borrow().get(path).cloned()) {
        if hit.is_some() || now - t < 10_000.0 {
            return hit;
        }
    }
    let id = package_roots(&p.family).iter().find_map(|root| {
        let xml = std::fs::read(root.join("AppxManifest.xml")).ok()?;
        manifest_app(&String::from_utf8_lossy(&xml), &p.suffix)
    });
    let target = id.map(|id| format!("shell:AppsFolder\\{}!{id}", p.family));
    SEEN.with(|m| m.borrow_mut().insert(path.to_string(), (target.clone(), now)));
    target
}

#[cfg(test)]
mod tests {
    use super::*;

    const OLD: &str = r"C:\Program Files\WindowsApps\Claude_19.1.0.0_x64__publisher\app\claude.exe";

    #[test]
    fn versions_of_one_program_match_and_other_programs_do_not() {
        let new = OLD.replace("19.1.0.0", "20.2.0.0");
        assert!(same_program(OLD, &new));
        assert!(!same_program(OLD, &new.replace("claude.exe", "other.exe")));
        assert!(!same_program(OLD, &new.replace("publisher", "other")));
        let chat = r"C:\Users\me\AppData\Local\Discord\app-1.0.9001\Discord.exe";
        assert!(same_program(chat, &chat.replace("9001", "9010")));
        assert!(!same_program(chat, &chat.replace("Local\\Discord", "Local\\DiscordPTB")));
        // side-by-side versions of a tool are different programs
        assert!(!same_program(r"C:\py\3.11.4\python.exe", r"C:\py\3.12.1\python.exe"));
    }

    #[test]
    fn the_newest_squirrel_version_with_the_program_is_found() {
        let root = std::env::temp_dir().join(format!("AWM update test {}", std::process::id()));
        for v in ["app-1.0.9", "app-1.0.10", "app-1.0.11", "app-data"] {
            std::fs::create_dir_all(root.join(v)).unwrap();
        }
        std::fs::File::create(root.join(r"app-1.0.9\Chat.exe")).unwrap();
        let new = root.join(r"app-1.0.10\Chat.exe").to_string_lossy().into_owned();
        std::fs::File::create(&new).unwrap(); // 1.0.11 is not unpacked yet
        let gone = moved_to(&root.join(r"app-1.0.2\Chat.exe").to_string_lossy());
        let old = moved_to(&root.join(r"app-1.0.9\Chat.exe").to_string_lossy());
        let same = moved_to(&new);
        let other = moved_to(&root.join(r"app-1.0.2\Other.exe").to_string_lossy());
        std::fs::remove_dir_all(&root).unwrap();
        assert_eq!(gone.as_deref(), Some(new.as_str()));
        assert_eq!(old.as_deref(), Some(new.as_str()));
        assert_eq!(same, None);
        assert_eq!(other, None);
    }

    #[test]
    fn a_package_with_several_apps_gives_the_one_the_program_is() {
        let xml = r#"<Package><Applications>
            <Application Id="App" Executable="app/ChatGPT.exe" EntryPoint="x"><Icon/></Application>
            <Application Id="Variant" Executable="app/ChatGPT.exe" uap10:Parameters="--other"/>
            <Application
                Executable='app\tools\Helper.exe' Id='Helper'/>
        </Applications></Package>"#;
        assert_eq!(manifest_app(xml, r"app\chatgpt.exe").as_deref(), Some("App"));
        assert_eq!(manifest_app(xml, r"app\tools\helper.exe").as_deref(), Some("Helper"));
        assert_eq!(manifest_app(xml, r"app\missing.exe"), None);
    }

    #[test]
    fn a_launcher_belongs_with_what_it_installed_but_not_with_its_neighbours() {
        let stub = r"C:\Users\me\AppData\Local\Discord\Update.exe";
        assert!(same_install(stub, r"C:\Users\me\AppData\Local\Discord\app-1.0.9001\Discord.exe"));
        assert!(!same_install(stub, r"C:\Users\me\AppData\Local\Slack\slack.exe"));
        assert!(!same_install(r"C:\Program Files\A\a.exe", r"C:\Program Files\B\b.exe"));
        assert!(same_install(OLD, &OLD.replace("claude.exe", "helper.exe")));
        assert!(in_package_of(OLD, r"shell:AppsFolder\Claude_publisher!Claude"));
        assert!(!in_package_of(OLD, r"shell:AppsFolder\Claude_other!Claude"));
    }

    #[test]
    fn recognises_helpers_but_leaves_standalone_windows_alone() {
        assert_eq!(helper_prefix(Path::new("Studio-WebHelper.EXE")).as_deref(), Some("studio"));
        assert_eq!(helper_prefix(Path::new("QtWebEngineProcess.exe")).as_deref(), Some(""));
        assert_eq!(helper_prefix(Path::new("CefSharp.BrowserSubprocess.exe")).as_deref(), Some("cefsharp"));
        for ordinary in ["Studio.exe", "HelperTools.exe", "browser.exe", "game.exe", "setup.exe"] {
            assert_eq!(helper_prefix(Path::new(ordinary)), None);
        }
    }

    #[test]
    fn a_shortcut_must_identify_one_client_in_the_same_installation() {
        let helper = Path::new(r"D:\Apps\Studio\plugins\QtWebEngineProcess.exe");
        let client = r"D:\Apps\Studio\bin\Studio.exe";
        let pick = |paths: &[&str]| unique_client(helper, paths.iter().map(|s| s.to_string()));
        assert_eq!(pick(&[client, r"d:\apps\studio\BIN\STUDIO.EXE"]).as_deref(), Some(client));
        assert_eq!(pick(&[client, r"D:\Apps\Studio\Editor.exe"]), None);
        assert_eq!(pick(&[r"D:\Apps\Studio2\Studio.exe", r"C:\Windows\explorer.exe"]), None);
        assert_eq!(pick(&[r"D:\Apps\Studio\OtherHelper.exe"]), None);
        assert_eq!(pick(&[client, helper.to_str().unwrap()]), None);
    }
}
