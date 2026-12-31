//! "Start with Windows": a value under HKCU\...\Run pointing at this exe (no admin needed).
use windows::core::{w, PCWSTR, PWSTR};
use windows::Win32::Foundation::*;
use windows::Win32::System::Registry::*;

const RUN_KEY: PCWSTR = w!("Software\\Microsoft\\Windows\\CurrentVersion\\Run");
const NAME: PCWSTR = w!("AWM");

/// A text in the registry.
pub fn reg_text(root: HKEY, key: PCWSTR, name: PCWSTR) -> Option<String> {
    let mut buf = [0u16; 1024];
    let mut len = (buf.len() * 2) as u32;
    let r = unsafe { RegGetValueW(root, key, name, RRF_RT_REG_SZ, None, Some(buf.as_mut_ptr() as *mut _), Some(&mut len)) };
    (r == ERROR_SUCCESS).then(|| String::from_utf16_lossy(buf.split(|c| *c == 0).next().unwrap_or(&[])))
}

/// A number in the registry.
pub fn reg_number(root: HKEY, key: PCWSTR, name: PCWSTR) -> Option<u32> {
    let (mut v, mut len) = (0u32, 4u32);
    let r = unsafe { RegGetValueW(root, key, name, RRF_RT_REG_DWORD, None, Some(&mut v as *mut u32 as *mut _), Some(&mut len)) };
    (r == ERROR_SUCCESS).then_some(v)
}

/// What the entry starts, if there is one.
fn entry() -> Option<String> {
    reg_text(HKEY_CURRENT_USER, RUN_KEY, NAME)
}

/// One startup entry as it is in the registry.
struct Value {
    name: Vec<u16>, // with its NUL
    kind: REG_VALUE_TYPE,
    data: Vec<u8>,
}

/// The values of a key in the order Windows goes through them, which is the order they were made.
unsafe fn values(key: HKEY) -> Option<Vec<Value>> {
    let mut all = Vec::new();
    loop {
        let mut name = vec![0u16; 16384]; // (as long as a name can be)
        let (mut n, mut kind, mut len) = (name.len() as u32, 0u32, 0u32);
        let at = all.len() as u32;
        match RegEnumValueW(key, at, Some(PWSTR(name.as_mut_ptr())), &mut n, None, Some(&mut kind), None, Some(&mut len)) {
            ERROR_SUCCESS => {}
            ERROR_NO_MORE_ITEMS => return Some(all),
            _ => return None,
        }
        name.truncate(n as usize);
        name.push(0);
        let mut data = vec![0u8; len as usize];
        if RegQueryValueExW(key, PCWSTR(name.as_ptr()), None, None, Some(data.as_mut_ptr()), Some(&mut len)) != ERROR_SUCCESS {
            return None;
        }
        data.truncate(len as usize);
        all.push(Value { name, kind: REG_VALUE_TYPE(kind), data });
    }
}

/// Windows starts these programs one after another, waiting for each: with a few slow ones, AWM's
/// taskbar comes half a minute late. This puts `name` in front, by making the ones before it again
/// one at a time, exactly as they were. False when it isn't in front after that.
fn to_front(key: PCWSTR, name: &str) -> bool {
    unsafe {
        let mut k = HKEY::default();
        if RegOpenKeyExW(HKEY_CURRENT_USER, key, Some(0), KEY_READ | KEY_WRITE, &mut k) != ERROR_SUCCESS {
            return false;
        }
        let is = |v: &Value| String::from_utf16_lossy(&v.name[..v.name.len() - 1]).eq_ignore_ascii_case(name);
        let mut ok = true;
        if let Some(at) = values(k).and_then(|all| all.iter().position(is).map(|i| (all, i))) {
            let (all, i) = at;
            for v in &all[..i] {
                let p = PCWSTR(v.name.as_ptr());
                if RegDeleteValueW(k, p) != ERROR_SUCCESS {
                    continue; // (it stays where it is)
                }
                // it must come back whatever happens
                if !(0..5).any(|_| RegSetValueExW(k, p, None, v.kind, Some(&v.data)) == ERROR_SUCCESS) {
                    crate::util::log(&format!("startup: could not put back {}", String::from_utf16_lossy(&v.name)));
                    ok = false;
                    break;
                }
            }
        }
        ok &= values(k).is_some_and(|all| all.first().is_some_and(is));
        let _ = RegCloseKey(k);
        ok
    }
}

/// "Start before other apps", as chosen in Settings.
static FIRST: std::sync::atomic::AtomicBool = std::sync::atomic::AtomicBool::new(false);

pub fn first() -> bool {
    FIRST.load(std::sync::atomic::Ordering::Relaxed)
}

pub fn start_with(first: bool) {
    FIRST.store(first, std::sync::atomic::Ordering::Relaxed);
}

/// Switched in Settings. Off again, AWM goes to the end; the others keep their order.
pub fn set_first(on: bool) {
    start_with(on);
    if !on && entry().is_some() {
        set_entry(None);
    }
    sync(crate::util::awm_off());
}

fn set_entry(cmd: Option<&str>) {
    unsafe {
        let mut key = HKEY::default();
        if RegOpenKeyExW(HKEY_CURRENT_USER, RUN_KEY, Some(0), KEY_WRITE, &mut key) != ERROR_SUCCESS {
            return;
        }
        if let Some(cmd) = cmd {
            let wide: Vec<u16> = cmd.encode_utf16().chain(std::iter::once(0)).collect();
            let bytes = std::slice::from_raw_parts(wide.as_ptr() as *const u8, wide.len() * 2);
            let _ = RegSetValueExW(key, NAME, None, REG_SZ, Some(bytes));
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
    let Ok(exe) = std::env::current_exe() else { return };
    let want = (wanted() && !off).then(|| format!("\"{}\"", exe.display()));
    // written only when it changes, not at every start
    if entry() != want {
        set_entry(want.as_deref());
    }
    // (every time: another program's installer may have done the same)
    if first() && want.is_some() && !to_front(RUN_KEY, "AWM") {
        crate::util::log("startup: AWM could not be put first");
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

/// The apps pinned to the Windows taskbar, in their order there, as exe paths: for AWM's first
/// run, so its taskbar starts with the same pins. Windows keeps each pin as a shortcut in
/// "User Pinned\TaskBar"; their order is in the Taskband "Favorites" value, which holds the
/// shortcuts' names. Pins without an exe behind them (some Store apps) are left out.
pub fn windows_pins() -> Vec<String> {
    use windows::core::Interface;
    use windows::Win32::System::Com::*;
    use windows::Win32::UI::Shell::*;
    let Ok(appdata) = std::env::var("APPDATA") else { return Vec::new() };
    let dir = std::path::PathBuf::from(appdata).join("Microsoft\\Internet Explorer\\Quick Launch\\User Pinned\\TaskBar");
    let Ok(rd) = std::fs::read_dir(&dir) else { return Vec::new() };
    let mut links: Vec<(String, std::path::PathBuf)> = rd
        .flatten()
        .map(|e| e.path())
        .filter(|p| p.extension().map(|x| x.eq_ignore_ascii_case("lnk")).unwrap_or(false))
        .map(|p| (p.file_name().map(|n| n.to_string_lossy().to_string()).unwrap_or_default(), p))
        .collect();
    // the taskbar's order: where each shortcut's name first appears in "Favorites"
    let fav = favorites_text().to_lowercase();
    links.sort_by_key(|(name, _)| fav.find(&name.to_lowercase()).unwrap_or(usize::MAX));
    let mut pins: Vec<String> = Vec::new();
    unsafe {
        let _ = CoInitializeEx(None, COINIT_APARTMENTTHREADED);
        for (_, lnk) in links {
            let Ok(link) = CoCreateInstance::<_, IShellLinkW>(&ShellLink, None, CLSCTX_INPROC_SERVER) else { continue };
            let Ok(pf) = link.cast::<IPersistFile>() else { continue };
            let p: Vec<u16> = lnk.to_string_lossy().encode_utf16().chain(std::iter::once(0)).collect();
            if pf.Load(PCWSTR(p.as_ptr()), STGM_READ).is_err() {
                continue;
            }
            let mut buf = [0u16; 520];
            if link.GetPath(&mut buf, std::ptr::null_mut(), 0).is_err() {
                continue;
            }
            let n = buf.iter().position(|c| *c == 0).unwrap_or(0);
            let target = String::from_utf16_lossy(&buf[..n]);
            let is_exe = target.to_lowercase().ends_with(".exe");
            if is_exe && std::path::Path::new(&target).exists() && !pins.iter().any(|q| q.eq_ignore_ascii_case(&target)) {
                pins.push(target);
            }
        }
    }
    pins
}

/// HKCU\...\Explorer\Taskband "Favorites" read as UTF-16 text (it is binary, but the pinned
/// shortcuts' file names are in it as UTF-16).
fn favorites_text() -> String {
    unsafe {
        let mut key = HKEY::default();
        if RegOpenKeyExW(HKEY_CURRENT_USER, w!("Software\\Microsoft\\Windows\\CurrentVersion\\Explorer\\Taskband"), Some(0), KEY_READ, &mut key) != ERROR_SUCCESS {
            return String::new();
        }
        let mut len = 0u32;
        let _ = RegQueryValueExW(key, w!("Favorites"), None, None, None, Some(&mut len));
        let mut data = vec![0u8; len as usize];
        let ok = len > 0 && RegQueryValueExW(key, w!("Favorites"), None, None, Some(data.as_mut_ptr()), Some(&mut len)) == ERROR_SUCCESS;
        let _ = RegCloseKey(key);
        if !ok {
            return String::new();
        }
        // read it at both byte alignments, so a name starting at an odd offset is found too
        let text = |b: &[u8]| String::from_utf16_lossy(&b.chunks_exact(2).map(|c| u16::from_le_bytes([c[0], c[1]])).collect::<Vec<u16>>());
        format!("{}\u{0}{}", text(&data), text(data.get(1..).unwrap_or(&[])))
    }
}

#[test]
fn going_first_keeps_every_other_entry_as_it_was() {
    let name = format!("Software\\AWM test {}", std::process::id());
    let wide = |s: &str| s.encode_utf16().chain(std::iter::once(0)).collect::<Vec<u16>>();
    let (path, name) = (wide(&name), name);
    let path = PCWSTR(path.as_ptr());
    let entries: [(&str, REG_VALUE_TYPE, &[u8]); 5] = [
        ("Zeta", REG_SZ, &[b'z', 0, 0, 0]),
        ("Alpha", REG_EXPAND_SZ, &[b'%', 0, b'a', 0, 0, 0]),
        ("Empty", REG_SZ, &[]),
        ("AWM", REG_SZ, &[b'w', 0, 0, 0]),
        ("Last", REG_BINARY, &[1, 2, 3]),
    ];
    let list = |k: HKEY| unsafe { values(k) }.unwrap().into_iter().map(|v| (String::from_utf16_lossy(&v.name[..v.name.len() - 1]), v.kind, v.data)).collect::<Vec<_>>();
    unsafe {
        let mut k = HKEY::default();
        assert_eq!(RegCreateKeyW(HKEY_CURRENT_USER, path, &mut k), ERROR_SUCCESS);
        for (n, kind, data) in entries {
            let _ = RegSetValueExW(k, PCWSTR(wide(n).as_ptr()), None, kind, Some(data));
        }
        let before = list(k);
        let moved = to_front(path, "awm");
        let after = list(k);
        let again = to_front(path, "AWM");
        let same = list(k);
        let missing = to_front(path, "Nobody");
        let untouched = list(k);
        let _ = RegCloseKey(k);
        let _ = RegDeleteKeyW(HKEY_CURRENT_USER, path);
        assert_eq!(before.iter().map(|v| v.0.as_str()).collect::<Vec<_>>(), ["Zeta", "Alpha", "Empty", "AWM", "Last"], "{name}");
        assert!(moved && again && !missing);
        // in front, then the ones that were after it, then the ones it passed
        assert_eq!(after.iter().map(|v| v.0.as_str()).collect::<Vec<_>>(), ["AWM", "Last", "Zeta", "Alpha", "Empty"]);
        assert!(before.iter().all(|v| after.contains(v)));
        assert!(after == same && same == untouched);
    }
}
