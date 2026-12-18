//! "Start with Windows": a value under HKCU\...\Run pointing at this exe (no admin needed).
use windows::core::{w, PCWSTR};
use windows::Win32::Foundation::*;
use windows::Win32::System::Registry::*;

const RUN_KEY: PCWSTR = w!("Software\\Microsoft\\Windows\\CurrentVersion\\Run");
const NAME: PCWSTR = w!("AWM");

pub fn is_enabled() -> bool {
    unsafe {
        let mut key = HKEY::default();
        if RegOpenKeyExW(HKEY_CURRENT_USER, RUN_KEY, Some(0), KEY_READ, &mut key) != ERROR_SUCCESS {
            return false;
        }
        let r = RegQueryValueExW(key, NAME, None, None, None, None);
        let _ = RegCloseKey(key);
        r == ERROR_SUCCESS
    }
}

pub fn set(on: bool) {
    unsafe {
        let mut key = HKEY::default();
        if RegOpenKeyExW(HKEY_CURRENT_USER, RUN_KEY, Some(0), KEY_WRITE, &mut key) != ERROR_SUCCESS {
            return;
        }
        if on {
            if let Ok(exe) = std::env::current_exe() {
                let cmd = format!("\"{}\"", exe.display());
                let wide: Vec<u16> = cmd.encode_utf16().chain(std::iter::once(0)).collect();
                let bytes = std::slice::from_raw_parts(wide.as_ptr() as *const u8, wide.len() * 2);
                let _ = RegSetValueExW(key, NAME, None, REG_SZ, Some(bytes));
            }
        } else {
            let _ = RegDeleteValueW(key, NAME);
        }
        let _ = RegCloseKey(key);
    }
}

/// Point "Start with Windows" at this exe if it is on (or if the ini says it should be, e.g. after
/// AWM moved out of a sandbox whose registry was private).
pub fn ensure(wanted: Option<bool>) {
    if is_enabled() || wanted == Some(true) {
        set(true);
    }
}

/// An "AWM" shortcut in the Start menu (so searching "AWM" finds it; opening it while AWM runs
/// shows the settings).
pub fn ensure_shortcut() {
    use windows::core::Interface;
    use windows::Win32::System::Com::*;
    use windows::Win32::UI::Shell::*;
    let Ok(appdata) = std::env::var("APPDATA") else { return };
    let Ok(exe) = std::env::current_exe() else { return };
    let lnk = std::path::PathBuf::from(appdata).join("Microsoft\\Windows\\Start Menu\\Programs\\AWM.lnk");
    unsafe {
        let _ = CoInitializeEx(None, COINIT_APARTMENTTHREADED);
        let Ok(link) = CoCreateInstance::<_, IShellLinkW>(&ShellLink, None, CLSCTX_INPROC_SERVER) else { return };
        let wz = |s: &str| s.encode_utf16().chain(std::iter::once(0)).collect::<Vec<u16>>();
        // already pointing here? leave it
        if lnk.exists() {
            if let Ok(pf) = link.cast::<IPersistFile>() {
                let p = wz(&lnk.to_string_lossy());
                if pf.Load(PCWSTR(p.as_ptr()), STGM_READ).is_ok() {
                    let mut buf = [0u16; 520];
                    if link.GetPath(&mut buf, std::ptr::null_mut(), 0).is_ok() {
                        let n = buf.iter().position(|c| *c == 0).unwrap_or(0);
                        if String::from_utf16_lossy(&buf[..n]).eq_ignore_ascii_case(&exe.to_string_lossy()) {
                            return;
                        }
                    }
                }
            }
        }
        let e = wz(&exe.to_string_lossy());
        let _ = link.SetPath(PCWSTR(e.as_ptr()));
        let d = wz("AWM - Arch's Windows Mods: settings");
        let _ = link.SetDescription(PCWSTR(d.as_ptr()));
        if let Some(dir) = exe.parent() {
            let wd = wz(&dir.to_string_lossy());
            let _ = link.SetWorkingDirectory(PCWSTR(wd.as_ptr()));
        }
        if let Ok(pf) = link.cast::<IPersistFile>() {
            let p = wz(&lnk.to_string_lossy());
            let _ = pf.Save(PCWSTR(p.as_ptr()), true);
        }
    }
}
