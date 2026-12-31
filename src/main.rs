//! AWM - Arch's Windows Mods.
//!
//!   flick   - flick a window by its title bar: toward another monitor or up = fullscreen
//!             (smooth, GPU-composited), down = minimize
//!   taskbar - a custom taskbar with as many icon layers as there is room for
//!
//! One tray icon (a red star) controls everything.
#![windows_subsystem = "windows"]

mod admin;
mod canvas;
mod config;
mod crash;
mod ezdelay;
mod ezedit;
mod ezgallery;
mod ezgif;
mod ezimage;
mod ezsnip;
mod ezsvg;
mod finder;
mod flick;
mod hovercard;
mod launcher;
mod media;
mod open;
#[cfg(test)]
mod pictures;
mod popfx;
mod progress;
mod screen;
mod quick;
mod settings;
mod start;
mod startup;
mod sysinfo;
mod traymirror;
mod traysvc;
mod taskbar;
mod tray;
mod usage;
mod usb;
mod util;

use std::sync::atomic::Ordering;

use windows::core::w;
use windows::Win32::Foundation::*;
use windows::Win32::Media::{timeBeginPeriod, timeEndPeriod};
use windows::Win32::System::LibraryLoader::GetModuleHandleW;
use windows::Win32::System::Threading::CreateMutexW;
use windows::Win32::UI::HiDpi::{
    SetProcessDpiAwarenessContext, DPI_AWARENESS_CONTEXT_PER_MONITOR_AWARE_V2,
};
use windows::Win32::UI::WindowsAndMessaging::*;

fn main() {
    admin::distrust_junctions();
    if std::env::args().nth(1).is_some_and(|a| a == "--svg") {
        return ezsvg::serve(); // (nothing of the rest: another AWM is the taskbar)
    }
    // a crash must never leave the user without a taskbar: record it and give the native ones back
    std::panic::set_hook(Box::new(|info| {
        let msg = format!("PANIC: {info}");
        util::log(&msg);
        if let Some(dir) = std::env::var_os("APPDATA") {
            let p = std::path::Path::new(&dir).join("AWM").join("crash.log");
            let _ = std::fs::write(p, &msg);
        }
        unsafe { taskbar::restore_native() };
    }));
    unsafe {
        let _ = SetProcessDpiAwarenessContext(DPI_AWARENESS_CONTEXT_PER_MONITOR_AWARE_V2);

        // `awm.exe --restore` gives the Windows taskbars back (if AWM ever died while hiding them)
        if std::env::args().any(|a| a == "--restore") {
            taskbar::restore_native();
            return;
        }

        // replacing an AWM (switching "Run as administrator"): let it end first
        admin::wait_for_handoff();

        // single instance
        let mutex = CreateMutexW(None, true, w!("Local\\AWMSingleInstance"));
        if mutex.is_err() || GetLastError() == ERROR_ALREADY_EXISTS {
            // already running: opening AWM again shows its settings
            if let Ok(t) = FindWindowExW(Some(HWND_MESSAGE), None, w!("AWMTray"), None) {
                let _ = windows::Win32::UI::WindowsAndMessaging::AllowSetForegroundWindow(ASFW_ANY);
                let _ = PostMessageW(Some(t), tray::WM_SHOW_SETTINGS, WPARAM(0), LPARAM(0));
            }
            return;
        }

        crash::guard(|what| {
            taskbar::show_native(); // first: whatever goes wrong after this, that is there
            taskbar::restore_native();
            let _ = std::fs::write(config::ini_path().with_file_name("crash.log"), what);
            util::log(what);
            flick::restore_all_parked();
        });
        std::panic::set_hook(Box::new(|info| {
            crash::set_dying();
            util::log(&format!("panic: {info}"));
            flick::restore_all_parked();
            taskbar::restore_native();
        }));

        if std::env::var("AWM_DUMP").is_ok() {
            sysinfo::init();
            std::thread::sleep(std::time::Duration::from_millis(2500));
            for t in traymirror::scan() {
                util::log(&format!(
                    "tray owner={:x} uid={} icon={:x} exe={} path={} overflow={} system={} tip='{}'",
                    t.owner, t.uid, t.icon, t.exe, t.path, t.overflow, t.system, t.tip
                ));
            }
            let n = sysinfo::net();
            util::log(&format!(
                "net wifi={} ssid={} sig={} eth={} bt={}/{} vpn={}/{} '{}'",
                n.wifi_up, n.ssid, n.signal, n.eth_up, n.bt_present, n.bt_connected, n.vpn_known, n.vpn_connected, n.vpn_text
            ));
            let a = sysinfo::audio();
            util::log(&format!("audio out={} vol={} mute={} mic={} micmute={}", a.has_out, a.vol, a.muted, a.has_mic, a.mic_muted));
            return;
        }
        let _ = timeBeginPeriod(1);
        let cfg = config::load();
        let _ = util::LOG_PATH.set(cfg.log.clone());
        admin::WANTED.store(cfg.admin, Ordering::Relaxed);
        util::OFF.store(cfg.off, Ordering::Relaxed); // switched off last time: starts off
        // drag and drop onto the taskbars
        let _ = windows::Win32::System::Ole::OleInitialize(None);
        start::ENABLED.store(cfg.start_menu, Ordering::Relaxed);
        start::HIBERNATE.store(cfg.start_hibernate, Ordering::Relaxed);
        hovercard::PREVIEWS.store(cfg.previews, Ordering::Relaxed);
        if admin::elevate_unasked() {
            return;
        }
        startup::start_with(cfg.start_first);
        let mut at = vec![("start", util::process_ms())];
        let hinst: HINSTANCE = GetModuleHandleW(None).unwrap().into();
        flick::ENABLED.store(cfg.flick_enabled, Ordering::Relaxed);

        // the transparent overlay that shows the flying window
        let ov_cls = WNDCLASSW {
            lpfnWndProc: Some(flick::overlay_proc),
            hInstance: hinst,
            lpszClassName: w!("FlickOverlay"),
            ..std::mem::zeroed()
        };
        RegisterClassW(&ov_cls);

        // Windows 11: AWM hosts the notification area itself (Explorer's is XAML there)
        if !cfg.off && traysvc::wanted() {
            traysvc::start();
        }
        let tray = tray::create(hinst);
        if admin::elevated() {
            admin::allow_messages(tray);
        }
        at.push(("tray", util::process_ms()));
        sysinfo::init();
        quick::init(hinst);
        ezimage::ENABLED.store(cfg.ez_image, Ordering::Relaxed);
        ezimage::FILES.store(cfg.ez_files, Ordering::Relaxed);
        ezimage::GIFS.store(cfg.ez_gifs, Ordering::Relaxed);
        ezimage::LINKS.store(cfg.ez_links, Ordering::Relaxed);
        ezimage::EDIT_SNIPS.store(cfg.ez_edit, Ordering::Relaxed);
        ezimage::PAUSED.store(cfg.ez_paused, Ordering::Relaxed);
        ezimage::MAX.store(cfg.ez_max, Ordering::Relaxed);
        ezimage::EXPIRE_MIN.store(cfg.ez_expire_min, Ordering::Relaxed);
        ezdelay::start_with(cfg.ez_delay, cfg.ez_delay_keep);
        ezimage::init(hinst);
        ezgallery::register(hinst);
        ezedit::register(hinst);
        ezedit::start_with(&cfg.ez_brush);
        at.push(("images", util::process_ms()));
        settings::init(hinst);
        start::init(hinst);
        start::preload();
        media::start();
        start::install_key_hook(hinst);
        at.push(("Start", util::process_ms()));
        taskbar::init(hinst, &cfg);
        at.push(("taskbars", util::process_ms()));
        util::log(&format!("started, ms after the process: {}", at.iter().map(|a| format!("{} {:.0}", a.0, a.1)).collect::<Vec<_>>().join(", ")));
        // what can wait until there is a taskbar
        startup::ensure(cfg.autostart.unwrap_or(true), cfg.off);
        startup::ensure_shortcut();
        admin::remove_old_task();
        if cfg.progress && !cfg.off {
            progress::start(); // receives apps' taskbar progress (downloads etc.)
        }
        // "Run as administrator": come back elevated, if the user lets it
        admin::ask_at_launch();
        let mut app = flick::App::new(cfg, hinst);

        'outer: loop {
            let mut msg = MSG::default();
            while PeekMessageW(&mut msg, None, 0, 0, PM_REMOVE).as_bool() {
                if msg.message == WM_QUIT {
                    break 'outer;
                }
                let _ = TranslateMessage(&msg);
                DispatchMessageW(&msg);
            }
            if tray::QUIT.load(Ordering::Relaxed) {
                break;
            }
            let animating = app.step();
            if !animating {
                // sleep until input or the next poll, whichever comes first
                let _ = MsgWaitForMultipleObjectsEx(None, app.polling_wait_ms(), QS_ALLINPUT, MWMO_INPUTAVAILABLE);
            }
        }

        ezedit::quitting(); // first: nothing after it can lose the edits
        app.abort_flight();
        flick::restore_all_parked();
        traysvc::stop();
        taskbar::shutdown();
        tray::destroy(tray);
        let _ = timeEndPeriod(1);
    }
}
