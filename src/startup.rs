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

/// "Start with Windows" as chosen in Settings: on out of the box.
static WANTED: std::sync::atomic::AtomicBool = std::sync::atomic::AtomicBool::new(true);

pub fn wanted() -> bool {
    WANTED.load(std::sync::atomic::Ordering::Relaxed)
}

/// At launch: follow the setting (on unless switched off in Settings), pointing the entry at
/// this exe in case AWM moved.
pub fn ensure(wanted: bool, off: bool) {
    WANTED.store(wanted, std::sync::atomic::Ordering::Relaxed);
    sync(off);
}

/// Switched in Settings.
pub fn set_wanted(on: bool) {
    WANTED.store(on, std::sync::atomic::Ordering::Relaxed);
    sync(crate::util::awm_off());
}

/// While AWM is switched off it doesn't start with Windows; switched back on, it does again.
pub fn sync(off: bool) {
    let on = wanted() && !off;
    if on || is_enabled() {
        set(on);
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
