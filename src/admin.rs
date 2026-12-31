//! "Run as administrator": AWM elevated can move, minimise and restore admin windows (Task
//! Manager and the like), which Windows blocks for normal programs.
//!
//! Windows asks (UAC) when it is switched on, and again whenever AWM starts. That is on purpose.
//! Up to 0.4.0 AWM made a sign-in task that started it elevated without asking, but awm.exe is in
//! a folder every program can write to: whatever replaced the file would have been an
//! administrator at the next sign-in. It is also what malware does to stay on a PC, and Defender
//! removed AWM for it.
//!
//! awm.ini, the environment and AWM's folder are just as open to every program. So what an
//! elevated AWM finds there never decides which program it starts itself or which file it writes
//! (see also open.rs and util::log_path).
use std::ffi::c_void;
use std::mem::{size_of_val, zeroed};
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::OnceLock;

use windows::core::{w, BSTR, PCWSTR};
use windows::Win32::Foundation::*;
use windows::Win32::Security::*;
use windows::Win32::System::Com::*;
use windows::Win32::System::Registry::HKEY_LOCAL_MACHINE;
use windows::Win32::System::SystemServices::PROCESS_MITIGATION_REDIRECTION_TRUST_POLICY;
use windows::Win32::System::TaskScheduler::{ITaskService, TaskScheduler};
use windows::Win32::System::Threading::*;
use windows::Win32::System::Variant::VARIANT;
use windows::Win32::UI::Shell::*;
use windows::Win32::UI::WindowsAndMessaging::*;

/// The setting, as saved.
pub static WANTED: AtomicBool = AtomicBool::new(false);

fn wide(s: &str) -> Vec<u16> {
    s.encode_utf16().chain(std::iter::once(0)).collect()
}

/// This process runs elevated.
pub fn elevated() -> bool {
    static IS: OnceLock<bool> = OnceLock::new();
    *IS.get_or_init(|| rights(TokenElevation).is_some_and(|e| e != 0))
}

/// One of the numbers Windows keeps about what this process may do.
fn rights(class: TOKEN_INFORMATION_CLASS) -> Option<u32> {
    unsafe {
        let mut tok = HANDLE::default();
        OpenProcessToken(GetCurrentProcess(), TOKEN_QUERY, &mut tok).ok()?;
        let (mut v, mut got) = (0u32, 0u32);
        let ok = GetTokenInformation(tok, class, Some(&mut v as *mut _ as *mut c_void), size_of_val(&v) as u32, &mut got).is_ok();
        let _ = CloseHandle(tok);
        ok.then_some(v)
    }
}

/// First thing in an elevated AWM: from here on it doesn't follow a folder that a normal program
/// made point somewhere else (a junction). What AWM saves in its own folder could otherwise be
/// sent to a protected one.
pub fn distrust_junctions() {
    if !elevated() {
        return;
    }
    let mut p = PROCESS_MITIGATION_REDIRECTION_TRUST_POLICY::default();
    p.Anonymous.Flags = 1; // EnforceRedirectionTrust
    // (a Windows that is too old for this says no, and nothing changes)
    let _ = unsafe { SetProcessMitigationPolicy(ProcessRedirectionTrustPolicy, &p as *const _ as *const c_void, size_of_val(&p)) };
}

/// Start AWM again, elevated (UAC asks) or as a normal program, handing over to it: it waits
/// for this one to end. False when it didn't start (the prompt was declined).
fn relaunch(as_admin: bool) -> bool {
    let Ok(exe) = std::env::current_exe() else { return false };
    let exe = exe.display().to_string();
    let args = format!("--handoff {}", std::process::id());
    if !as_admin {
        let ok = crate::open::through_explorer("open", &exe, &args);
        crate::util::log(&format!("admin: relaunch as a normal program: {}", if ok { "started" } else { "failed" }));
        return ok;
    }
    let (file, params) = (wide(&exe), wide(&args));
    unsafe {
        let mut sei: SHELLEXECUTEINFOW = zeroed();
        sei.cbSize = size_of_val(&sei) as u32;
        sei.fMask = SEE_MASK_NOASYNC;
        sei.lpVerb = w!("runas");
        sei.lpFile = PCWSTR(file.as_ptr());
        sei.lpParameters = PCWSTR(params.as_ptr());
        sei.nShow = SW_SHOWNORMAL.0;
        let ok = ShellExecuteExW(&mut sei).is_ok();
        crate::util::log(&format!("admin: relaunch elevated: {}", if ok { "started" } else { "declined" }));
        ok
    }
}

/// The AWM being replaced (`--handoff <pid>`): wait (up to 15 s) for it to end before starting.
pub fn wait_for_handoff() {
    let mut args = std::env::args().skip_while(|a| a != "--handoff").skip(1);
    let Some(pid) = args.next().and_then(|p| p.parse::<u32>().ok()).filter(|p| *p != std::process::id()) else { return };
    unsafe {
        if let Ok(h) = OpenProcess(PROCESS_SYNCHRONIZE, false, pid) {
            WaitForSingleObject(h, 15000);
            let _ = CloseHandle(h);
        }
    }
}

/// The setting is on, but this AWM is a normal program. One that another AWM started leaves it at
/// that: where elevating doesn't work, AWM would be starting itself over and over.
fn should_elevate() -> bool {
    WANTED.load(Ordering::Relaxed) && !elevated() && !std::env::args().any(|a| a == "--handoff" || a == "--no-elevate")
}

/// Windows is set to give an administrator's programs more rights without asking (the lowest UAC
/// setting).
fn never_asks() -> bool {
    let key = w!("SOFTWARE\\Microsoft\\Windows\\CurrentVersion\\Policies\\System");
    rights(TokenElevationType) == Some(TokenElevationTypeLimited.0 as u32)
        && crate::startup::reg_number(HKEY_LOCAL_MACHINE, key, w!("ConsentPromptBehaviorAdmin")) == Some(0)
}

/// Before the bars are there: when Windows won't ask, come back elevated right away, instead of
/// showing the bars twice. True when the elevated one is on its way and this one has to end.
pub fn elevate_unasked() -> bool {
    should_elevate() && never_asks() && relaunch(true)
}

/// Once AWM is up: ask to come back elevated. The bars are there and work while the prompt waits
/// for an answer; declined, AWM carries on as it is.
pub fn ask_at_launch() {
    if !should_elevate() {
        return;
    }
    std::thread::spawn(|| {
        unsafe {
            let _ = CoInitializeEx(None, COINIT_APARTMENTTHREADED);
        }
        if relaunch(true) {
            crate::tray::quit();
        }
    });
}

/// Switched in Settings.
pub fn set_wanted(on: bool) {
    if on == WANTED.swap(on, Ordering::Relaxed) {
        return;
    }
    crate::config::ini_set("admin", if on { "true" } else { "false" });
    if on == elevated() {
        return;
    }
    if !on {
        // (not on this thread: it waits for Explorer)
        std::thread::spawn(|| {
            if relaunch(false) {
                crate::tray::quit();
            }
        });
    } else if relaunch(true) {
        crate::tray::quit();
    } else {
        // declined: the setting stays off
        crate::config::ini_set("admin", "false");
        WANTED.store(false, Ordering::Relaxed);
    }
}

/// The sign-in task AWM made up to 0.4.0 (see above) goes as soon as AWM may remove it.
pub fn remove_old_task() {
    const TASK: &str = "AWM (as administrator)";
    if !elevated() || !std::path::Path::new(&crate::open::system("Tasks")).join(TASK).exists() {
        return;
    }
    let removed = unsafe {
        CoCreateInstance::<_, ITaskService>(&TaskScheduler, None, CLSCTX_INPROC_SERVER).and_then(|tasks| {
            let none = VARIANT::default();
            tasks.Connect(&none, &none, &none, &none)?;
            tasks.GetFolder(&BSTR::from("\\"))?.DeleteTask(&BSTR::from(TASK), 0)
        })
    };
    crate::util::log(&format!("admin: the old sign-in task: {}", removed.map_or_else(|e| format!("not removed ({e})"), |_| "removed".into())));
}

/// Windows keeps the messages of normal programs away from an elevated one. These still get to
/// the tray window: a second launch, which asks this one to show its settings, and relaunch.ps1,
/// which asks it to quit. And to every window: Explorer telling that it made a new taskbar.
pub fn allow_messages(tray: HWND) {
    unsafe {
        for msg in [crate::tray::WM_SHOW_SETTINGS, crate::tray::WM_QUIT_AWM] {
            let _ = ChangeWindowMessageFilterEx(tray, msg, MSGFLT_ALLOW, None);
        }
        let _ = ChangeWindowMessageFilter(RegisterWindowMessageW(w!("TaskbarCreated")), MSGFLT_ADD);
    }
}
