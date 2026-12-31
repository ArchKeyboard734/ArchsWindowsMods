//! Settings. Defaults live here; overrides come from %APPDATA%\AWM\awm.ini ("key = value")
//! and from environment variables AWM_<KEY> (handy for testing). The tray menu writes the
//! ini back when you change something there.
use std::path::PathBuf;

#[derive(Clone)]
pub struct Cfg {
    // --- flick ---
    pub flick_enabled: bool,
    /// px/s at release. Slower than this is a normal drop.
    pub min_speed: f64,
    /// 0.5 = the flick must be within 60 degrees of a monitor's direction (or of "up"/"down").
    pub cone_cos: f64,
    pub up_fullscreen: bool,
    pub down_minimize: bool,
    /// Flight speed = flick speed x gain, clamped to [fly_min, fly_max] px/s.
    pub fly_gain: f64,
    pub fly_min: f64,
    pub fly_max: f64,
    /// A flight that grows to fullscreen takes between these many ms.
    pub scale_min_ms: f64,
    pub scale_max_ms: f64,
    pub max_speed: f64,
    pub vel_window_ms: f64,
    /// Debug: multiply every animation time (5 = five times slower).
    pub slow: f64,
    /// Debug: hide the real window with alpha 0 instead of parking it off-screen.
    pub hide_alpha: bool,
    // --- taskbar ---
    pub taskbar_enabled: bool,
    /// One entry per bar: "monitor:edge:thickness", comma-separated, monitor 0-based,
    /// e.g. "0:left:112,1:left:112". Empty = one bar on every monitor, on the left.
    pub bars: String,
    /// Pinned apps: full exe paths separated by '|'.
    pub pins: String,
    /// The Windows taskbar's pins were copied (first run only; unpinning all later keeps it empty)
    pub pins_imported: bool,
    /// The taskbar's quick-settings order, top to bottom (media, ez, net, vol).
    pub qs_order: String,
    /// The quick settings that are as small as tray icons ("ez,vol").
    pub qs_small: String,
    /// Default bar thickness in 96-dpi pixels. Layers = how many icon cells fit across it.
    pub tb_thickness: i32,
    /// Smallest icon cell in 96-dpi pixels (cells stretch to fill the bar evenly).
    pub tb_cell: i32,
    /// "Lock the taskbar": the bars cannot be moved or resized.
    pub tb_locked: bool,
    /// Start popup app list: 0 = list, 1 = two columns, 2 = icons only
    pub start_view: i32,
    /// Hide the built-in Windows taskbars while the custom ones are on.
    pub native_hidden: bool,
    // --- modules ---
    /// The Windows key and the Start button open AWM's Start.
    pub start_menu: bool,
    /// Live window previews in the taskbar's hover card.
    pub previews: bool,
    /// Apps' progress (downloads...) on their taskbar underline.
    pub progress: bool,
    /// EZ Image: recent images from the clipboard, and the snip button.
    pub ez_image: bool,
    /// EZ Image also keeps copied image files.
    pub ez_files: bool,
    /// EZ Image fetches GIFs that are copied in a browser, so that they move.
    pub ez_gifs: bool,
    /// Copying a link to an image copies the image.
    pub ez_links: bool,
    /// EZ Image opens a new snip in the editor; off out of the box.
    pub ez_edit: bool,
    /// EZ Image keeps at most this many images.
    pub ez_max: u32,
    /// EZ Image deletes images this many minutes after their last edit; 0 = never.
    pub ez_expire_min: u32,
    /// EZ Image waits this many seconds before a snip, and keeps doing that after one.
    pub ez_delay: u32,
    pub ez_delay_keep: bool,
    /// EZ Image doesn't keep copies for now.
    pub ez_paused: bool,
    /// The editor's last used tool, colour and sizes (see ezedit::brush).
    pub ez_brush: String,
    /// Start offers Hibernate (click twice); off out of the box.
    pub start_hibernate: bool,
    /// "Run as administrator"; off out of the box.
    pub admin: bool,
    /// AWM switched off as a whole (everything back to normal Windows; the tray icon stays)
    pub off: bool,
    /// Start with Windows (kept in the ini too, so it can be put back after a move).
    pub autostart: Option<bool>,
    /// Be the first of the programs that start with Windows; off out of the box.
    pub start_first: bool,
    /// Where to write the debug log (also AWM_LOG).
    pub log: String,
}

impl Default for Cfg {
    fn default() -> Self {
        Cfg {
            flick_enabled: true,
            min_speed: 1500.0,
            cone_cos: 0.5,
            up_fullscreen: true,
            down_minimize: true,
            fly_gain: 1.4,
            fly_min: 3000.0,
            fly_max: 14000.0,
            scale_min_ms: 150.0,
            scale_max_ms: 260.0,
            max_speed: 9000.0,
            vel_window_ms: 90.0,
            slow: 1.0,
            hide_alpha: false,
            taskbar_enabled: true,
            bars: String::new(),
            pins: String::new(),
            pins_imported: false,
            qs_order: String::new(),
            qs_small: String::new(),
            tb_thickness: 112,
            tb_cell: 48,
            native_hidden: true,
            tb_locked: false,
            start_view: 0,
            start_menu: true,
            previews: true,
            progress: true,
            ez_image: true,
            ez_files: true,
            ez_gifs: true,
            ez_links: true,
            ez_edit: false,
            ez_max: 128,
            ez_expire_min: 0,
            ez_delay: 0,
            ez_delay_keep: false,
            ez_paused: false,
            ez_brush: String::new(),
            start_hibernate: false,
            admin: false,
            off: false,
            autostart: None,
            start_first: false,
            log: String::new(),
        }
    }
}

pub fn ini_path() -> PathBuf {
    let base = std::env::var("APPDATA").unwrap_or_else(|_| ".".into());
    PathBuf::from(base).join("AWM").join("awm.ini")
}

fn parse_bool(v: &str) -> bool {
    matches!(v.to_ascii_lowercase().as_str(), "1" | "true" | "yes" | "on")
}

impl Cfg {
    fn apply(&mut self, k: &str, v: &str) {
        let f = v.parse::<f64>().ok();
        let b = parse_bool(v);
        match k {
            "flick" => self.flick_enabled = b,
            "min_speed" => f.map(|x| self.min_speed = x).unwrap_or(()),
            "cone_cos" => f.map(|x| self.cone_cos = x).unwrap_or(()),
            "up_fullscreen" => self.up_fullscreen = b,
            "down_minimize" => self.down_minimize = b,
            "fly_gain" => f.map(|x| self.fly_gain = x).unwrap_or(()),
            "fly_min" => f.map(|x| self.fly_min = x).unwrap_or(()),
            "fly_max" => f.map(|x| self.fly_max = x).unwrap_or(()),
            "scale_min_ms" => f.map(|x| self.scale_min_ms = x).unwrap_or(()),
            "scale_max_ms" => f.map(|x| self.scale_max_ms = x).unwrap_or(()),
            "max_speed" => f.map(|x| self.max_speed = x).unwrap_or(()),
            "vel_window_ms" => f.map(|x| self.vel_window_ms = x).unwrap_or(()),
            "slow" => f.map(|x| self.slow = x).unwrap_or(()),
            "hide_alpha" => self.hide_alpha = b,
            "taskbar" => self.taskbar_enabled = b,
            "bars" => self.bars = v.to_string(),
            "pins" => self.pins = v.to_string(),
            "pins_imported" => self.pins_imported = b,
            "qs_order" => self.qs_order = v.to_string(),
            "qs_small" => self.qs_small = v.to_string(),
            "tb_thickness" => f.map(|x| self.tb_thickness = x as i32).unwrap_or(()),
            "tb_cell" => f.map(|x| self.tb_cell = (x as i32).max(24)).unwrap_or(()),
            "native_hidden" => self.native_hidden = b,
            "tb_locked" => self.tb_locked = b,
            "start_view" => f.map(|x| self.start_view = (x as i32).clamp(0, 2)).unwrap_or(()),
            "start_menu" => self.start_menu = b,
            "previews" => self.previews = b,
            "progress" => self.progress = b,
            "ez_image" => self.ez_image = b,
            "ez_files" => self.ez_files = b,
            "ez_gifs" => self.ez_gifs = b,
            "ez_links" => self.ez_links = b,
            "ez_edit" => self.ez_edit = b,
            "ez_delay" => f.map(|x| self.ez_delay = x.clamp(0.0, crate::ezdelay::MAX as f64) as u32).unwrap_or(()),
            "ez_delay_keep" => self.ez_delay_keep = b,
            "ez_paused" => self.ez_paused = b,
            "ez_brush" => self.ez_brush = v.to_string(),
            "start_hibernate" => self.start_hibernate = b,
            "admin" => self.admin = b,
            "off" => self.off = b,
            "ez_max" => f.map(|x| self.ez_max = (x as u32).clamp(1, 1000)).unwrap_or(()),
            "ez_expire_min" => f.map(|x| self.ez_expire_min = x.max(0.0) as u32).unwrap_or(()),
            "autostart" => self.autostart = Some(b),
            "start_first" => self.start_first = b,
            "log" => self.log = v.to_string(),
            _ => {}
        }
    }
}

/// The ini's text; empty when there is no file yet. An editor may have saved it with a byte order
/// mark, or not as UTF-8: neither may cost anyone their settings.
fn read_ini() -> std::io::Result<String> {
    match std::fs::read(ini_path()) {
        Ok(b) => {
            let s = String::from_utf8(b).unwrap_or_else(|e| e.into_bytes().into_iter().map(char::from).collect());
            Ok(s.strip_prefix('\u{feff}').map(str::to_string).unwrap_or(s))
        }
        Err(e) if e.kind() == std::io::ErrorKind::NotFound => Ok(String::new()),
        Err(e) => Err(e),
    }
}

/// One "key = value" line. A comment starts with ; or #, on its own line or after a value, except
/// where the value is a path: those can have both in them ("C:\C# Tools\...").
fn parse_line(line: &str) -> Option<(String, &str)> {
    let line = line.trim();
    if line.starts_with([';', '#']) {
        return None;
    }
    let (k, v) = line.split_once('=')?;
    let k = k.trim().to_ascii_lowercase();
    let v = if matches!(k.as_str(), "pins" | "log") { v } else { v.split([';', '#']).next().unwrap_or("") };
    Some((k, v.trim()))
}

pub fn load() -> Cfg {
    let mut c = Cfg::default();
    match read_ini() {
        Ok(text) => {
            for (k, v) in text.lines().filter_map(parse_line) {
                c.apply(&k, v);
            }
        }
        Err(e) => crate::util::log(&format!("config: could not read the settings ({e})")),
    }
    for (k, v) in std::env::vars() {
        if let Some(name) = k.strip_prefix("AWM_") {
            c.apply(&name.to_ascii_lowercase(), &v);
        }
    }
    c
}

/// Set one key in the ini (creating the file/folder if needed), keeping other lines as they are.
pub fn ini_set(key: &str, value: &str) {
    let path = ini_path();
    let _ = std::fs::create_dir_all(path.parent().unwrap());
    // a file that is there but can't be read right now must not be replaced by one with a single
    // setting in it
    let text = match read_ini() {
        Ok(t) => t,
        Err(e) => {
            crate::util::log(&format!("config: {key} not saved, the settings can't be read ({e})"));
            return;
        }
    };
    if let Err(e) = crate::util::write_whole(&path, with_key(&text, key, value).as_bytes()) {
        crate::util::log(&format!("config: {key} not saved ({e})"));
    }
}

fn with_key(text: &str, key: &str, value: &str) -> String {
    let mut out: Vec<String> = Vec::new();
    let mut done = false;
    for line in text.lines() {
        let k = line.split('=').next().unwrap_or("").trim().to_ascii_lowercase();
        if k == key && line.contains('=') {
            out.push(format!("{key} = {value}"));
            done = true;
        } else {
            out.push(line.to_string());
        }
    }
    if !done {
        out.push(format!("{key} = {value}"));
    }
    out.join("\n") + "\n"
}

#[test]
fn paths_keep_their_special_characters_and_other_lines_are_left_alone() {
    let pins = r"C:\C# Tools\a;b\My #1 App.exe|D:\x.exe";
    let text = with_key("# mine\nslow = 2 ; debug\npins = old\n", "pins", pins);
    assert_eq!(text, format!("# mine\nslow = 2 ; debug\npins = {pins}\n"));
    let got: Vec<_> = text.lines().filter_map(parse_line).collect();
    assert_eq!(got, [("slow".to_string(), "2"), ("pins".to_string(), pins)]);
    assert_eq!(with_key("", "off", "true"), "off = true\n");
}

