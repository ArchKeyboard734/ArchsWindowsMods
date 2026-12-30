//! A crash must never leave the user without a taskbar. A Rust panic is caught in main.rs; this
//! is for the other kind, where Windows ends the program (memory that isn't there).
use std::ffi::c_void;
use std::sync::atomic::{AtomicBool, AtomicIsize, Ordering};

use windows::core::PCWSTR;
use windows::Win32::Foundation::HANDLE;
use windows::Win32::System::Diagnostics::Debug::{SetUnhandledExceptionFilter, EXCEPTION_POINTERS};
use windows::Win32::System::LibraryLoader::GetModuleHandleW;
use windows::Win32::System::Threading::{CreateEventW, SetEvent, WaitForSingleObject, INFINITE};

static DYING: AtomicBool = AtomicBool::new(false);
static CRASHED: AtomicIsize = AtomicIsize::new(0); // the event that wakes the helper
static DONE: AtomicIsize = AtomicIsize::new(0); // the event it answers with
static CODE: AtomicIsize = AtomicIsize::new(0);
static PLACE: AtomicIsize = AtomicIsize::new(0);

/// AWM is ending because of a crash: nothing may hide the Windows taskbars again.
pub fn dying() -> bool {
    DYING.load(Ordering::Relaxed)
}

pub fn set_dying() {
    DYING.store(true, Ordering::Relaxed);
}

/// Call `last` with what happened when the program crashes, just before Windows ends it.
/// It runs on a thread that is there from the start: the one that crashed can't be relied on.
pub fn guard(last: impl Fn(&str) + Send + 'static) {
    unsafe {
        let event = || CreateEventW(None, true, false, PCWSTR::null()).map(|h| h.0 as isize);
        let (Ok(crashed), Ok(done)) = (event(), event()) else { return };
        CRASHED.store(crashed, Ordering::Release);
        DONE.store(done, Ordering::Release);
        std::thread::spawn(move || {
            WaitForSingleObject(HANDLE(crashed as *mut c_void), INFINITE);
            let base = GetModuleHandleW(None).map(|m| m.0 as isize).unwrap_or(0);
            last(&format!("crash {:08x} at {:x} (awm.exe is at {base:x})", CODE.load(Ordering::Acquire), PLACE.load(Ordering::Acquire)));
            let _ = SetEvent(HANDLE(done as *mut c_void));
        });
        SetUnhandledExceptionFilter(Some(filter));
    }
}

unsafe extern "system" fn filter(info: *const EXCEPTION_POINTERS) -> i32 {
    if !DYING.swap(true, Ordering::AcqRel) {
        if let Some(r) = info.as_ref().and_then(|i| i.ExceptionRecord.as_ref()) {
            CODE.store(r.ExceptionCode.0 as u32 as isize, Ordering::Release);
            PLACE.store(r.ExceptionAddress as isize, Ordering::Release);
        }
        let _ = SetEvent(HANDLE(CRASHED.load(Ordering::Acquire) as *mut c_void));
        // (not for ever: what crashed may hold something the helper needs)
        WaitForSingleObject(HANDLE(DONE.load(Ordering::Acquire) as *mut c_void), 3000);
    }
    0 // EXCEPTION_CONTINUE_SEARCH: on to Windows' own crash report
}

#[test]
fn a_crash_still_runs_the_last_words() {
    use windows::Win32::System::Diagnostics::Debug::{SetErrorMode, SEM_NOGPFAULTERRORBOX};
    const FILE: &str = "AWM_TEST_CRASH";
    if let Ok(file) = std::env::var(FILE) {
        unsafe { SetErrorMode(SEM_NOGPFAULTERRORBOX) }; // (no crash report for this one)
        guard(move |what| std::fs::write(&file, what).unwrap());
        let nowhere = std::hint::black_box(2usize) as *const u16;
        std::hint::black_box(unsafe { nowhere.read_volatile() });
        return;
    }
    let file = std::env::temp_dir().join(format!("awm crash test {}", std::process::id()));
    let end = std::process::Command::new(std::env::current_exe().unwrap())
        .args(["--exact", "crash::a_crash_still_runs_the_last_words"])
        .env(FILE, &file)
        .output()
        .unwrap();
    let said = std::fs::read_to_string(&file).unwrap_or_default();
    let _ = std::fs::remove_file(&file);
    assert!(!end.status.success());
    assert!(said.starts_with("crash c0000005 at "), "{said}");
}
