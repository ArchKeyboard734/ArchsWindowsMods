//! Opening programs, files and links with the rights the user expects them to get.
//!
//! Whatever a program starts gets the rights that program has. So with "Run as administrator" on,
//! every app opened from AWM's bar or Start would silently be an administrator too, the browser
//! included. An elevated AWM therefore has Explorer, which runs as the normal user, open things in
//! its place: through the desktop's automation object, the way Windows documents for this.
//! Only a "Run as administrator" the user picks for an app itself starts it elevated, and Windows
//! asks about that as it always does.
//!
//! What comes with Windows is opened by its full path: a bare name is looked up in the current
//! folder first, where any program could have put a file with that name.
use windows::core::{Interface, Result, BSTR, PCWSTR};
use windows::Win32::System::Com::*;
use windows::Win32::System::SystemInformation::{GetSystemDirectoryW, GetSystemWindowsDirectoryW};
use windows::Win32::System::Variant::VARIANT;
use windows::Win32::UI::Shell::*;
use windows::Win32::UI::WindowsAndMessaging::{AllowSetForegroundWindow, ASFW_ANY, SW_SHOWNORMAL};

fn wide(s: &str) -> Vec<u16> {
    s.encode_utf16().chain(std::iter::once(0)).collect()
}

/// Open a program (with arguments), a file, a folder, a link or a "shell:" target.
pub fn open(file: &str, args: &str) {
    start("open", file, args);
}

/// "Run as administrator" on an app.
pub fn as_admin(file: &str, args: &str) {
    start("runas", file, args);
}

/// Open a program or console that comes with Windows.
pub fn tool(exe: &str, args: &str) {
    open(&system(exe), args);
}

/// Open Explorer: a new window, or with `/select,"file"` the folder that file is in.
pub fn explorer(args: &str) {
    open(&explorer_exe(), args);
}

fn start(verb: &'static str, file: &str, args: &str) {
    if crate::admin::elevated() {
        let (file, args) = (file.to_string(), args.to_string());
        // on a thread of its own: a hanging Explorer must not take the taskbar with it
        std::thread::spawn(move || through_explorer(verb, &file, &args));
        return;
    }
    let (v, f, a) = (wide(verb), wide(file), wide(args));
    let args = if args.is_empty() { PCWSTR::null() } else { PCWSTR(a.as_ptr()) };
    unsafe {
        ShellExecuteW(None, PCWSTR(v.as_ptr()), PCWSTR(f.as_ptr()), args, PCWSTR::null(), SW_SHOWNORMAL);
    }
}

/// Have Explorer open it, and wait until it did. When it can't, nothing is opened (rather than
/// opened as administrator), and this is false.
pub fn through_explorer(verb: &str, file: &str, args: &str) -> bool {
    unsafe {
        let com = CoInitializeEx(None, COINIT_APARTMENTTHREADED).is_ok();
        let mut shell = explorers_shell();
        // just after signing in, the desktop can still be on its way
        for _ in 0..5 {
            if shell.is_ok() {
                break;
            }
            std::thread::sleep(std::time::Duration::from_secs(1));
            shell = explorers_shell();
        }
        let done = shell.and_then(|shell| {
            // the click was on AWM, so AWM is the one that may let the new window come to the front
            let _ = AllowSetForegroundWindow(ASFW_ANY);
            shell.ShellExecute(&BSTR::from(file), &VARIANT::from(args), &VARIANT::default(), &VARIANT::from(verb), &VARIANT::from(SW_SHOWNORMAL.0))
        });
        if com {
            CoUninitialize();
        }
        if let Err(e) = &done {
            crate::util::log(&format!("open: Explorer could not open {file} ({e})"));
        }
        done.is_ok()
    }
}

/// The desktop's own "shell" object, which lives in Explorer.
unsafe fn explorers_shell() -> Result<IShellDispatch2> {
    let windows: IShellWindows = CoCreateInstance(&ShellWindows, None, CLSCTX_LOCAL_SERVER)?;
    let mut hwnd = 0;
    let desktop = windows.FindWindowSW(&VARIANT::from(CSIDL_DESKTOP as i32), &VARIANT::default(), SWC_DESKTOP, &mut hwnd, SWFO_NEEDDISPATCH)?;
    let browser: IShellBrowser = desktop.cast::<IServiceProvider>()?.QueryService(&SID_STopLevelBrowser)?;
    let view: IDispatch = browser.QueryActiveShellView()?.GetItemObject(SVGIO_BACKGROUND)?;
    view.cast::<IShellFolderViewDual>()?.Application()?.cast()
}

/// The full path of a program that comes with Windows.
pub fn system(exe: &str) -> String {
    format!("{}\\{exe}", folder(GetSystemDirectoryW, "C:\\Windows\\System32"))
}

fn explorer_exe() -> String {
    format!("{}\\explorer.exe", folder(GetSystemWindowsDirectoryW, "C:\\Windows"))
}

fn folder(get: unsafe fn(Option<&mut [u16]>) -> u32, usual: &str) -> String {
    let mut buf = [0u16; 260];
    let n = unsafe { get(Some(&mut buf)) } as usize;
    if n > 0 && n < buf.len() { String::from_utf16_lossy(&buf[..n]) } else { usual.into() }
}

#[test]
fn windows_programs_are_found_where_windows_keeps_them() {
    let tools = ["shutdown.exe", "powercfg.exe", "taskmgr.exe", "control.exe", "WindowsPowerShell\\v1.0\\powershell.exe"];
    let consoles = ["eventvwr.msc", "devmgmt.msc", "diskmgmt.msc", "compmgmt.msc"];
    for path in tools.iter().chain(&consoles).map(|f| system(f)).chain([explorer_exe()]) {
        assert!(std::path::Path::new(&path).is_file(), "{path}");
    }
}
