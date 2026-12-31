//! The README's pictures (tests only, none of this is in awm.exe). AWM draws itself, with apps that
//! don't exist. To make them again:
//!
//! ```powershell
//! $env:AWM_PICS = "$PWD\res\readme"; cargo test -- --ignored readme_picture
//! ```
use std::ffi::c_void;

use resvg::{tiny_skia, usvg};
use windows::Win32::Foundation::*;
use windows::Win32::UI::WindowsAndMessaging::*;

use crate::canvas::Back;
use crate::util::R;

/// Everything is drawn as on a screen at 200%, so it is sharp on any screen.
pub const S: f64 = 2.0;

/// Some PCs show another font in place of Segoe UI. The pictures have the real one.
pub unsafe fn segoe() {
    use windows::Win32::Graphics::Gdi::{AddFontResourceExW, FR_PRIVATE};
    for f in [windows::core::w!("C:\\Windows\\Fonts\\segoeui.ttf"), windows::core::w!("C:\\Windows\\Fonts\\segoeuib.ttf")] {
        AddFontResourceExW(f, FR_PRIVATE, None); // (for this process only)
    }
}

/// An SVG as w x h pixels, 0xAARRGGBB with straight alpha.
pub fn draw(svg: &str, w: i32, h: i32) -> Vec<u32> {
    let font = usvg::FontdbResolver::system();
    let tree = usvg::Tree::from_data(svg.as_bytes(), &usvg::Options::default(), &usvg::Resolvers { font: &font, ..Default::default() }).unwrap();
    let mut map = tiny_skia::Pixmap::new(w as u32, h as u32).unwrap();
    let fit = tiny_skia::Transform::from_scale(w as f32 / tree.size().width(), h as f32 / tree.size().height());
    resvg::render(&tree, fit, &mut map.as_mut());
    map.pixels()
        .iter()
        .map(|p| {
            let p = p.demultiply();
            u32::from_be_bytes([p.alpha(), p.red(), p.green(), p.blue()])
        })
        .collect()
}

/// A made-up app's icon, n x n.
pub fn app(name: &str, n: i32) -> Vec<u32> {
    draw(&icon_svg(name), n, n)
}

/// The same as Windows hands icons out.
pub unsafe fn hicon(name: &str, n: i32) -> isize {
    let px = app(name, n);
    CreateIcon(None, n, n, 1, 32, vec![0; (n * n) as usize].as_ptr(), px.as_ptr().cast()).unwrap().0 as isize
}

/// A real window that nobody sees, for what asks Windows about its window.
pub unsafe fn window() -> HWND {
    CreateWindowExW(WS_EX_TOOLWINDOW, windows::core::w!("STATIC"), None, WS_POPUP, 0, 0, 10, 10, None, None, None, None).unwrap()
}

/// How much of pixel (x, y) is inside `r` with round corners.
fn inside(r: R, rad: f32, x: i32, y: i32) -> f32 {
    let (cx, cy) = ((r.l + r.r) as f32 / 2.0, (r.t + r.b) as f32 / 2.0);
    let qx = (x as f32 + 0.5 - cx).abs() - (r.w() as f32 / 2.0 - rad);
    let qy = (y as f32 + 0.5 - cy).abs() - (r.h() as f32 / 2.0 - rad);
    let d = (qx.max(0.0).powi(2) + qy.max(0.0).powi(2)).sqrt() + qx.max(qy).min(0.0) - rad;
    (0.5 - d).clamp(0.0, 1.0)
}

/// Lay `px` (w wide) on `to` at (x, y), cut to the round corners of `clip`.
pub fn lay(to: &Back, px: &[u32], w: i32, (x, y): (i32, i32), clip: R, rad: f32) {
    let cv = to.canvas();
    for (i, p) in px.iter().enumerate() {
        let (px, py) = (x + i as i32 % w, y + i as i32 / w);
        cv.blend(px, py, p & 0xFF_FFFF, (p >> 24) as f32 / 255.0 * inside(clip, rad, px, py));
    }
}

/// What AWM drew itself: GDI leaves the alpha at 0.
pub fn solid(b: &Back) -> Vec<u32> {
    b.px().iter().map(|p| p | 0xFF00_0000).collect()
}

/// Save it; outside the round corners of `parts` it is see-through.
pub fn save(name: &str, b: &Back, parts: &[R], rad: f32) {
    let Ok(dir) = std::env::var("AWM_PICS") else { return };
    let px: Vec<u8> = b
        .px()
        .iter()
        .enumerate()
        .flat_map(|(i, p)| {
            let (x, y) = (i as i32 % b.w, i as i32 / b.w);
            let a = parts.iter().map(|r| inside(*r, rad, x, y)).fold(0.0, f32::max);
            (p & 0xFF_FFFF | ((a * 255.0).round() as u32) << 24).to_le_bytes()
        })
        .collect();
    std::fs::create_dir_all(&dir).unwrap();
    unsafe {
        use windows::Win32::System::Com::*;
        let _ = CoInitializeEx(None, COINIT_MULTITHREADED);
        crate::ezimage::save_png(&std::path::Path::new(&dir).join(format!("{name}.png")), &px, b.w as u32, b.h as u32).unwrap();
    }
}

/// DrawIconEx, n x n around (x, y).
pub unsafe fn put_icon(b: &Back, icon: isize, x: i32, y: i32, n: i32) {
    let _ = DrawIconEx(b.dc, x - n / 2, y - n / 2, HICON(icon as *mut c_void), n, n, 0, None, DI_NORMAL);
}

/// The dusk behind the taskbars and Start, as a part of an SVG: w x h at (x, y).
pub fn dusk(x: i32, y: i32, w: i32, h: i32) -> String {
    let (wf, hf) = (w as f32, h as f32);
    let hill = |top: f32, sway: f32, col: &str| {
        format!(
            r#"<path d="M0 {a} C{b} {c} {d} {e} {f} {g} S{j} {k} {w} {a} V{h} H0z" fill="{col}"/>"#,
            a = hf * top, b = wf * 0.2, c = hf * (top - sway), d = wf * 0.35, e = hf * (top + sway), f = wf * 0.55, g = hf * top, j = wf * 0.85, k = hf * (top - sway * 1.4)
        )
    };
    format!(
        r##"<svg x="{x}" y="{y}" width="{w}" height="{h}" viewBox="0 0 {w} {h}"><defs><linearGradient id="dusk" x1="0" y1="0" x2="0.3" y2="1"><stop offset="0" stop-color="#1d2b53"/><stop offset="0.55" stop-color="#5a4a86"/><stop offset="1" stop-color="#d9798a"/></linearGradient></defs><rect width="{w}" height="{h}" fill="url(#dusk)"/><circle cx="{sx}" cy="{sy}" r="{sr}" fill="#ffd9b0" fill-opacity="0.85"/>{a}{b}{c}</svg>"##,
        sx = wf * 0.74, sy = hf * 0.6, sr = wf.min(hf) * 0.075,
        a = hill(0.7, 0.07, "#4b3f74"), b = hill(0.8, 0.05, "#352f5c"), c = hill(0.9, 0.04, "#221f42"),
    )
}

/// What is being edited in the editor's picture: an evening by a lake, 1600 x 900.
pub fn holiday() -> Vec<u32> {
    let pine = |x: i32, y: i32, h: i32, col: &str| {
        let part = |k: f32, w: f32, t: f32| format!("M{} {}L{x} {}L{} {}z", x as f32 - w * h as f32, y as f32 - k * h as f32, y as f32 - t * h as f32, x as f32 + w * h as f32, y as f32 - k * h as f32);
        format!(r##"<path d="{}{}{}" fill="{col}"/>"##, part(0.0, 0.26, 0.55), part(0.27, 0.21, 0.78), part(0.52, 0.15, 1.0))
    };
    let far: String = (0..17).map(|i| pine(20 + i * 38, 610 + (i * 37 % 23), 74 + (i * 53 % 40), "#2a4a52")).collect();
    let near: String = [(60, 880, 330), (190, 905, 250), (1500, 905, 300), (1590, 880, 380)].iter().map(|&(x, y, h)| pine(x, y, h, "#132a30")).collect();
    let svg = format!(
        r##"<svg xmlns="http://www.w3.org/2000/svg" width="1600" height="900" viewBox="0 0 1600 900"><defs>
<linearGradient id="sky" x1="0" y1="0" x2="0" y2="1"><stop offset="0" stop-color="#2b4a80"/><stop offset=".5" stop-color="#c97a86"/><stop offset=".85" stop-color="#ffc58a"/><stop offset="1" stop-color="#ffe0ae"/></linearGradient>
<linearGradient id="lake" x1="0" y1="0" x2="0" y2="1"><stop offset="0" stop-color="#f3b08c"/><stop offset="1" stop-color="#4f6c98"/></linearGradient>
<radialGradient id="glow"><stop offset="0" stop-color="#fff0c4"/><stop offset="1" stop-color="#ffd9a0" stop-opacity="0"/></radialGradient>
<linearGradient id="van" x1="0" y1="0" x2="0" y2="1"><stop offset="0" stop-color="#fff6e6"/><stop offset="1" stop-color="#e9d9bd"/></linearGradient></defs>
<rect width="1600" height="620" fill="url(#sky)"/><circle cx="800" cy="450" r="230" fill="url(#glow)"/><circle cx="800" cy="450" r="58" fill="#fff4d6"/>
<path d="M0 470 180 320 330 430 520 255 700 430 860 330 1040 450 1230 290 1400 410 1600 310V620H0z" fill="#8b7197"/>
<path d="M520 255l60 58-34-4-26 26-24-24-32 10zM1230 290l56 40-30-2-28 24-20-20-26 6z" fill="#f6dcd3"/>
<path d="M0 530 220 430 420 520 640 440 900 540 1180 450 1380 520 1600 440V620H0z" fill="#5b5682"/>
<rect y="585" width="1600" height="180" fill="url(#lake)"/>
<g fill="#fff0c9" fill-opacity=".75"><rect x="742" y="600" width="116" height="6" rx="3"/><rect x="716" y="620" width="168" height="6" rx="3"/><rect x="752" y="640" width="96" height="6" rx="3"/><rect x="728" y="662" width="140" height="6" rx="3"/><rect x="770" y="684" width="60" height="6" rx="3"/></g>
{far}<path d="M0 600C220 590 420 610 640 640 560 690 300 690 0 700z" fill="#2f5148"/>
<path d="M356 560l66-44 66 44z" fill="#4a2c27"/><rect x="368" y="558" width="108" height="66" fill="#7a4b38"/><rect x="384" y="576" width="24" height="22" rx="2" fill="#ffd777"/><rect x="432" y="574" width="26" height="50" rx="2" fill="#46291f"/><rect x="454" y="516" width="13" height="26" fill="#4a2c27"/>
<path d="M0 760C360 700 760 770 1600 720V900H0z" fill="#23423c"/><path d="M1010 900C1040 820 1090 770 1130 742h130c40 40 90 100 110 158z" fill="#6b5f63"/>
<ellipse cx="1190" cy="842" rx="170" ry="16" fill="#10201f" fill-opacity=".6"/><rect x="1062" y="800" width="42" height="46" rx="10" fill="#1b1d22"/><rect x="1276" y="800" width="42" height="46" rx="10" fill="#1b1d22"/>
<path d="M1074 560q8-34 44-34h144q36 0 44 34l14 120v126a14 14 0 0 1-14 14H1074a14 14 0 0 1-14-14V680z" fill="url(#van)"/><path d="M1060 690h260v116a14 14 0 0 1-14 14H1074a14 14 0 0 1-14-14z" fill="#2f9c95"/><rect x="1060" y="684" width="260" height="8" fill="#fff"/>
<path d="M1098 572q2-14 18-14h148q16 0 18 14l10 78H1088z" fill="#33475e"/><path d="M1112 572h60l-26 66h-44z" fill="#fff" fill-opacity=".16"/>
<rect x="1074" y="704" width="22" height="46" rx="7" fill="#e8453c"/><rect x="1284" y="704" width="22" height="46" rx="7" fill="#e8453c"/><rect x="1052" y="796" width="276" height="18" rx="9" fill="#c9ced6"/>
<rect x="1124" y="722" width="132" height="42" rx="6" fill="#fff" stroke="#22262e" stroke-width="3"/><text x="1190" y="754" font-family="Segoe UI" font-weight="700" font-size="31" fill="#22262e" text-anchor="middle">LAKE 42</text>
{near}</svg>"##
    );
    draw(&svg, 1600, 900)
}

fn icon_svg(name: &str) -> String {
    // a round-cornered tile in two colours, with something on it
    let tile = |a: &str, b: &str, on: &str| {
        format!(r##"<defs><linearGradient id="g" x1="0" y1="0" x2="0" y2="1"><stop offset="0" stop-color="{a}"/><stop offset="1" stop-color="{b}"/></linearGradient></defs><rect x="4" y="4" width="56" height="56" rx="14" fill="url(#g)"/>{on}"##)
    };
    let line = r##"fill="none" stroke="#fff" stroke-linecap="round" stroke-linejoin="round""##;
    let on = match name {
        "Files" => r##"<path d="M5 16a5 5 0 0 1 5-5h14l6 7h24a5 5 0 0 1 5 5v26a5 5 0 0 1-5 5H10a5 5 0 0 1-5-5z" fill="#e39d15"/><path d="M5 27h54v22a5 5 0 0 1-5 5H10a5 5 0 0 1-5-5z" fill="#ffd158"/>"##.into(),
        "Web Browser" => r##"<defs><linearGradient id="g" x1="0" y1="0" x2="1" y2="1"><stop offset="0" stop-color="#35d6c0"/><stop offset="1" stop-color="#2368e0"/></linearGradient></defs><circle cx="32" cy="32" r="28" fill="url(#g)"/><path d="M47 17 37 37 17 47 27 27z" fill="#fff"/><circle cx="32" cy="32" r="3.6" fill="#2b86d8"/>"##.into(),
        "Mail" => tile("#4fa3ff", "#1f66dd", r##"<rect x="14" y="19" width="36" height="26" rx="4" fill="#fff"/><path d="M16 22l16 13 16-13" fill="none" stroke="#2f7be6" stroke-width="3.4" stroke-linejoin="round"/>"##),
        "Chat" => tile("#9a7bff", "#6a45e0", r##"<path d="M20 16h24a7 7 0 0 1 7 7v12a7 7 0 0 1-7 7H32l-10 8v-8h-2a7 7 0 0 1-7-7V23a7 7 0 0 1 7-7z" fill="#fff"/><g fill="#7a57ea"><circle cx="23" cy="29" r="3"/><circle cx="32" cy="29" r="3"/><circle cx="41" cy="29" r="3"/></g>"##),
        "Music Player" => tile("#ff5f8f", "#f0503a", &format!(r##"<path d="M26 44V21l19-4v22" {line} stroke-width="4"/><circle cx="21" cy="44" r="5.6" fill="#fff"/><circle cx="40" cy="39" r="5.6" fill="#fff"/>"##)),
        "Code Editor" => tile("#31466f", "#1a2442", r##"<path d="M24 21 13 32l11 11M40 21l11 11-11 11" fill="none" stroke="#74d7ff" stroke-width="4.6" stroke-linecap="round" stroke-linejoin="round"/>"##),
        "Terminal" => tile("#484d57", "#1f2126", r##"<path d="M17 22l10 10-10 10M32 43h15" fill="none" stroke="#9dfb93" stroke-width="4.6" stroke-linecap="round" stroke-linejoin="round"/>"##),
        "Photos" => tile("#ffffff", "#dfe7f2", r##"<circle cx="42" cy="22" r="6" fill="#ffb21c"/><path d="M11 49 25 28l11 14 6-7 11 14z" fill="#2fa66d"/><path d="M11 49 25 28l14 21z" fill="#27885a"/>"##),
        "Calendar" => r##"<rect x="6" y="6" width="52" height="52" rx="12" fill="#fff"/><path d="M6 21v-3A12 12 0 0 1 18 6h28a12 12 0 0 1 12 12v3z" fill="#ea4b4b"/><g fill="#aab3c2"><rect x="15" y="28" width="8" height="7" rx="2"/><rect x="28" y="28" width="8" height="7" rx="2"/><rect x="41" y="28" width="8" height="7" rx="2"/><rect x="15" y="41" width="8" height="7" rx="2"/></g><rect x="28" y="41" width="8" height="7" rx="2" fill="#ea4b4b"/>"##.into(),
        "Notes" => tile("#ffe588", "#ffc83a", r##"<path d="M17 22h30M17 32h30M17 42h18" fill="none" stroke="#9a6b06" stroke-width="4" stroke-linecap="round"/>"##),
        "Downloads" => tile("#3ecf86", "#14935a", &format!(r##"<path d="M32 15v22M22 28l10 10 10-10M18 49h28" {line} stroke-width="5"/>"##)),
        "Calculator" => tile("#5a6a86", "#303b52", r##"<rect x="15" y="14" width="34" height="11" rx="3" fill="#c9f2dd"/><g fill="#fff"><circle cx="19" cy="34" r="3.4"/><circle cx="32" cy="34" r="3.4"/><circle cx="19" cy="46" r="3.4"/><circle cx="32" cy="46" r="3.4"/></g><rect x="41.5" y="30.5" width="7" height="19" rx="3.5" fill="#ff9f2e"/>"##),
        "Weather" => tile("#55b8ff", "#2b7fe0", r##"<circle cx="41" cy="24" r="9" fill="#ffd34d"/><path d="M21 47a8 8 0 0 1 .6-16 11 11 0 0 1 20.8 3A6.6 6.6 0 0 1 43 47z" fill="#fff"/>"##),
        "Maps" => tile("#8fdc8a", "#45ad62", r##"<path d="M4 44 60 26v9L4 53z" fill="#fff" fill-opacity=".75"/><path d="M32 13a11 11 0 0 1 11 11c0 8-11 20-11 20S21 32 21 24a11 11 0 0 1 11-11z" fill="#e8453c"/><circle cx="32" cy="24" r="4.4" fill="#fff"/>"##),
        "Screen Recorder" => tile("#3c3f4a", "#202229", r##"<circle cx="32" cy="32" r="17" fill="none" stroke="#fff" stroke-width="4"/><circle cx="32" cy="32" r="9.5" fill="#f2453d"/>"##),
        "Paint Studio" => tile("#ffffff", "#e6e3f5", r##"<g fill-opacity=".9"><circle cx="25" cy="26" r="11" fill="#ff5a6e"/><circle cx="39" cy="26" r="11" fill="#3fa8ff"/><circle cx="32" cy="39" r="11" fill="#ffc92e"/></g>"##),
        "Cloud Drive" => tile("#eaf4ff", "#c5defb", r##"<path d="M20 45a9.5 9.5 0 0 1 .4-19 13 13 0 0 1 24.8 3.6A7.8 7.8 0 0 1 45 45z" fill="#2f83ea"/>"##),
        "Star Courier" => r##"<defs><linearGradient id="g" x1="0" y1="0" x2="0" y2="1"><stop offset="0" stop-color="#43237f"/><stop offset="1" stop-color="#150b36"/></linearGradient></defs><circle cx="32" cy="32" r="28" fill="url(#g)"/><circle cx="32" cy="32" r="12.5" fill="#ff9d42"/><ellipse cx="32" cy="32" rx="23" ry="6.4" fill="none" stroke="#ffe1a8" stroke-width="3.4" transform="rotate(-22 32 32)"/><path d="M21 28a12.5 12.5 0 0 1 22-1l-22 8z" fill="#ffb765"/><g fill="#fff"><circle cx="17" cy="18" r="1.6"/><circle cx="46" cy="15" r="1.4"/><circle cx="44" cy="50" r="1.6"/></g>"##.into(),
        "Castle of Cats" => tile("#ff9ac1", "#d6538f", r##"<path d="M16 17l11 8h10l11-8v22a16 13 0 0 1-32 0z" fill="#3a2440"/><circle cx="25.5" cy="36" r="3" fill="#ffe08a"/><circle cx="38.5" cy="36" r="3" fill="#ffe08a"/><path d="M30 42h4l-2 2.6z" fill="#ff9ac1"/>"##),
        "Turnip Tycoon" => tile("#9be36c", "#4aa63c", r##"<path d="M32 26c-3-7-10-9-14-9 1 6 7 10 14 9 7 1 13-3 14-9-4 0-11 2-14 9z" fill="#1f7a34"/><path d="M32 25c10 0 16 5 16 12 0 8-9 11-14 17h-4c-5-6-14-9-14-17 0-7 6-12 16-12z" fill="#fff"/><path d="M32 25c10 0 16 5 16 11H16c0-6 6-11 16-11z" fill="#d95fae"/>"##),
        // the notification area
        "tray cloud" => r##"<path d="M17 50a13 13 0 0 1 .6-26 18 18 0 0 1 34 5A11 11 0 0 1 51 50z" fill="#fff"/>"##.into(),
        "tray shield" => format!(r##"<path d="M32 5l23 8v17c0 14-9 24-23 29C18 54 9 44 9 30V13z" fill="#35b46c"/><path d="M21 31l8 9 15-17" {line} stroke-width="6"/>"##),
        "tray headset" => format!(r##"<path d="M12 40V32a20 20 0 0 1 40 0v8" {line} stroke-width="5.5"/><rect x="7" y="35" width="13" height="20" rx="5" fill="#fff"/><rect x="44" y="35" width="13" height="20" rx="5" fill="#fff"/>"##),
        "tray chat" => r##"<path d="M15 9h34a8 8 0 0 1 8 8v22a8 8 0 0 1-8 8H33L20 57V47h-5a8 8 0 0 1-8-8V17a8 8 0 0 1 8-8z" fill="#9a7bff"/><circle cx="50" cy="48" r="11" fill="#f2453d"/>"##.into(),
        "tray sync" => format!(r##"<path d="M52 27A21 21 0 0 0 14 22M12 37a21 21 0 0 0 38 5" {line} stroke-width="6"/><path d="M14 9v14h14M50 55V41H36" {line} stroke-width="6"/>"##),
        "tray drop" => r##"<path d="M32 5s19 21 19 34a19 19 0 0 1-38 0C13 26 32 5 32 5z" fill="#4db5ff"/><path d="M22 39a10 10 0 0 0 9 10" fill="none" stroke="#fff" stroke-width="4" stroke-linecap="round"/>"##.into(),
        _ => panic!("no icon for {name}"),
    };
    format!(r#"<svg xmlns="http://www.w3.org/2000/svg" viewBox="0 0 64 64" width="64" height="64">{on}</svg>"#)
}
