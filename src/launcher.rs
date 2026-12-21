//! A window can belong to a renderer that can't start the app on its own.
//! Keep the launch executable as the taskbar identity, even after the app exits.
use std::collections::HashMap;
use std::path::Path;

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

#[cfg(test)]
mod tests {
    use super::*;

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
