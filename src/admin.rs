//! "Run as administrator": AWM elevated can move, minimise and restore admin windows (Task
//! Manager and the like), which Windows blocks for normal programs.
//!
//! Switching it on relaunches AWM through the UAC prompt. Once elevated, AWM starts with Windows
//! through a scheduled task set to "highest privileges" (so there is no prompt at each sign-in)
//! in place of the usual Run entry.
use std::ffi::c_void;
use std::mem::{size_of, zeroed};
use std::sync::atomic::{AtomicBool, Ordering};

use windows::core::{w, PCWSTR};
use windows::Win32::Foundation::*;
use windows::Win32::Security::*;
use windows::Win32::System::Threading::*;
use windows::Win32::UI::Shell::*;
use windows::Win32::UI::WindowsAndMessaging::*;

/// The setting, as saved.
pub static WANTED: AtomicBool = AtomicBool::new(false);

const TASK: &str = "AWM (as administrator)";

fn wide(s: &str) -> Vec<u16> {
    s.encode_utf16().chain(std::iter::once(0)).collect()
}

/// This process runs elevated.
pub fn elevated() -> bool {
    unsafe {
        let mut tok = HANDLE::default();
        if OpenProcessToken(GetCurrentProcess(), TOKEN_QUERY, &mut tok).is_err() {
            return false;
        }
        let mut e: TOKEN_ELEVATION = zeroed();
        let mut got = 0u32;
        let ok = GetTokenInformation(tok, TokenElevation, Some(&mut e as *mut _ as *mut c_void), size_of::<TOKEN_ELEVATION>() as u32, &mut got).is_ok();
        let _ = CloseHandle(tok);
        ok && e.TokenIsElevated != 0
    }
}

/// Start AWM again, elevated (UAC asks) or as a normal program, handing over to it: it waits
/// for this one to end. False when it didn't start (the prompt was declined).
pub fn relaunch(as_admin: bool) -> bool {
    let Ok(exe) = std::env::current_exe() else { return false };
    let args = format!("--handoff {}", std::process::id());
    // also as a file: a launch through Explorer carries no arguments
    if let Some(p) = handoff_file() {
        let _ = std::fs::write(&p, std::process::id().to_string());
    }
    unsafe {
        if as_admin {
            let file = wide(&exe.display().to_string());
            let params = wide(&args);
            let mut sei: SHELLEXECUTEINFOW = zeroed();
            sei.cbSize = size_of::<SHELLEXECUTEINFOW>() as u32;
            sei.fMask = SEE_MASK_NOASYNC;
            sei.lpVerb = w!("runas");
            sei.lpFile = PCWSTR(file.as_ptr());
            sei.lpParameters = PCWSTR(params.as_ptr());
            sei.nShow = SW_SHOWNORMAL.0;
            let ok = ShellExecuteExW(&mut sei).is_ok();
            crate::util::log(&format!("admin: relaunch elevated: {}", if ok { "started" } else { "declined" }));
            ok
        } else {
            // a program started by Explorer runs as a normal (not elevated) one
            let file = wide("explorer.exe");
            let params = wide(&exe.display().to_string());
            let r = ShellExecuteW(None, w!("open"), PCWSTR(file.as_ptr()), PCWSTR(params.as_ptr()), PCWSTR::null(), SW_SHOWNORMAL);
            let ok = r.0 as isize > 32;
            crate::util::log(&format!("admin: relaunch as a normal program: {}", if ok { "started" } else { "failed" }));
            ok
        }
    }
}

fn handoff_file() -> Option<std::path::PathBuf> {
    Some(std::path::Path::new(&std::env::var_os("APPDATA")?).join("AWM").join("handoff"))
}

/// The AWM being replaced (`--handoff <pid>`, or the hand-off file written in the last 20 s):
/// wait (up to 15 s) for it to end before starting.
pub fn wait_for_handoff() {
    let mut pid: Option<u32> = None;
    let mut args = std::env::args();
    while let Some(a) = args.next() {
        if a == "--handoff" {
            pid = args.next().and_then(|p| p.parse::<u32>().ok());
        }
    }
    if let Some(p) = handoff_file() {
        let fresh = std::fs::metadata(&p).ok().and_then(|m| m.modified().ok()).and_then(|t| t.elapsed().ok()).map(|e| e.as_secs() < 20).unwrap_or(false);
        if pid.is_none() && fresh {
            pid = std::fs::read_to_string(&p).ok().and_then(|s| s.trim().parse().ok());
        }
        let _ = std::fs::remove_file(&p);
    }
    let Some(pid) = pid.filter(|p| *p != std::process::id()) else { return };
    unsafe {
        if let Ok(h) = OpenProcess(PROCESS_SYNCHRONIZE, false, pid) {
            crate::util::log(&format!("admin: waiting for the AWM being replaced ({pid})"));
            WaitForSingleObject(h, 15000);
            let _ = CloseHandle(h);
        }
    }
}

/// Run schtasks.exe hidden and wait for it. True when it succeeded.
fn schtasks(args: &str) -> bool {
    let mut cmd = std::process::Command::new("schtasks.exe");
    use std::os::windows::process::CommandExt;
    cmd.raw_arg(args).creation_flags(0x0800_0000); // CREATE_NO_WINDOW
    matches!(cmd.status(), Ok(s) if s.success())
}

fn task_exists() -> bool {
    schtasks(&format!("/Query /TN \"{TASK}\""))
}

/// Start with Windows, elevated: the scheduled task. Needs AWM to be elevated already.
fn make_task() -> bool {
    let Ok(exe) = std::env::current_exe() else { return false };
    let user = format!("{}\\{}", std::env::var("USERDOMAIN").unwrap_or_default(), std::env::var("USERNAME").unwrap_or_default());
    let esc = |s: &str| s.replace('&', "&amp;").replace('<', "&lt;").replace('>', "&gt;");
    // the defaults schtasks would give (stop after 3 days, not on battery) don't suit AWM
    let xml = format!(
        r#"<?xml version="1.0" encoding="UTF-16"?>
<Task version="1.2" xmlns="http://schemas.microsoft.com/windows/2004/02/mit/task">
  <Triggers><LogonTrigger><Enabled>true</Enabled><UserId>{u}</UserId></LogonTrigger></Triggers>
  <Principals><Principal id="Author"><UserId>{u}</UserId><LogonType>InteractiveToken</LogonType><RunLevel>HighestAvailable</RunLevel></Principal></Principals>
  <Settings>
    <MultipleInstancesPolicy>IgnoreNew</MultipleInstancesPolicy>
    <DisallowStartIfOnBatteries>false</DisallowStartIfOnBatteries>
    <StopIfGoingOnBatteries>false</StopIfGoingOnBatteries>
    <AllowHardTerminate>true</AllowHardTerminate>
    <StartWhenAvailable>false</StartWhenAvailable>
    <IdleSettings><StopOnIdleEnd>false</StopOnIdleEnd><RestartOnIdle>false</RestartOnIdle></IdleSettings>
    <AllowStartOnDemand>true</AllowStartOnDemand>
    <Enabled>true</Enabled>
    <Hidden>false</Hidden>
    <ExecutionTimeLimit>PT0S</ExecutionTimeLimit>
    <Priority>5</Priority>
  </Settings>
  <Actions Context="Author"><Exec><Command>{e}</Command></Exec></Actions>
</Task>"#,
        u = esc(&user),
        e = esc(&exe.display().to_string())
    );
    let path = std::env::temp_dir().join("awm-task.xml");
    // UTF-16 with its byte-order mark, as the task scheduler expects
    let mut bytes = vec![0xFF, 0xFE];
    for u in xml.encode_utf16() {
        bytes.extend_from_slice(&u.to_le_bytes());
    }
    if std::fs::write(&path, bytes).is_err() {
        return false;
    }
    let ok = schtasks(&format!("/Create /TN \"{TASK}\" /XML \"{}\" /F", path.display()));
    let _ = std::fs::remove_file(&path);
    crate::util::log(&format!("admin: sign-in task {}", if ok { "made" } else { "could not be made" }));
    ok
}

fn remove_task() {
    if task_exists() {
        let ok = schtasks(&format!("/Delete /TN \"{TASK}\" /F"));
        crate::util::log(&format!("admin: sign-in task {}", if ok { "removed" } else { "could not be removed" }));
    }
}

/// How AWM starts with Windows: true when the elevated task takes care of it (the Run entry is
/// then left out). Called whenever the start-with-Windows choice is applied.
pub fn sync_startup(start_with_windows: bool) -> bool {
    let want_task = start_with_windows && WANTED.load(Ordering::Relaxed);
    if !elevated() {
        // can't change the task: keep whatever is there, and use it if it is
        return want_task && task_exists();
    }
    if want_task {
        task_exists() || make_task()
    } else {
        remove_task();
        false
    }
}

/// At launch, before anything else: with the setting on, come back elevated. False when AWM
/// should carry on in this process.
pub fn elevate_at_launch() -> bool {
    if !WANTED.load(Ordering::Relaxed) || elevated() || std::env::args().any(|a| a == "--no-elevate") {
        return false;
    }
    relaunch(true)
}

/// Switched in Settings.
pub fn set_wanted(on: bool) {
    if on == WANTED.load(Ordering::Relaxed) {
        return;
    }
    if on && !elevated() {
        // ask first; declined, the setting stays off
        crate::config::ini_set("admin", "true");
        WANTED.store(true, Ordering::Relaxed);
        if relaunch(true) {
            crate::tray::quit();
        } else {
            crate::config::ini_set("admin", "false");
            WANTED.store(false, Ordering::Relaxed);
        }
        return;
    }
    WANTED.store(on, Ordering::Relaxed);
    crate::config::ini_set("admin", if on { "true" } else { "false" });
    crate::startup::sync(crate::util::awm_off());
    if !on && elevated() {
        // back to a normal program
        if relaunch(false) {
            crate::tray::quit();
        }
    }
}

/// Elevated, let a normal AWM (a second launch, which asks this one to show its settings) still
/// reach the tray window.
pub fn allow_messages(tray: HWND) {
    unsafe {
        let _ = ChangeWindowMessageFilterEx(tray, crate::tray::WM_SHOW_SETTINGS, MSGFLT_ALLOW, None);
    }
}
