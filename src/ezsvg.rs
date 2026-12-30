//! EZ Image's SVGs: drawn to an ordinary picture, which can then be edited and pasted anywhere.
//!
//! One from the web can be anything, and AWM is the taskbar: drawing happens in a short-lived AWM
//! of its own (`awm.exe --svg`, the SVG on its input and the pixels on its output), so one that is
//! broken, or never finishes, takes nothing with it.
use std::io::{Read, Write};
use std::time::{Duration, Instant};

use resvg::{tiny_skia, usvg};

/// Bigger files are left alone.
pub const MAX: usize = 16 << 20;
const PATIENCE: Duration = Duration::from_secs(20);
/// The longest side it is drawn at. An SVG is sharp at any size and many say they are tiny (an
/// icon of 24 x 24): those are drawn bigger, and huge ones smaller.
const SIDE: (f32, f32) = (1024.0, 4096.0);

/// Whether these are the bytes of an SVG.
pub fn is(b: &[u8]) -> bool {
    let b = b.strip_prefix(b"\xEF\xBB\xBF").unwrap_or(b);
    let head = String::from_utf8_lossy(&b[..b.len().min(4096)]).to_ascii_lowercase();
    head.trim_start().starts_with('<') && head.contains("<svg") && !head.contains("<html")
}

/// Draw an SVG: straight BGRA with its size.
fn render(svg: &[u8]) -> Option<(Vec<u8>, u32, u32)> {
    let font = usvg::FontdbResolver::system(); // (for the text in it)
    let resolvers = usvg::Resolvers {
        image_href: usvg::ImageHrefResolver {
            // only pictures that are inside it: it must not get at the files on this PC
            resolve_string: Box::new(|_, _, _| None),
            ..Default::default()
        },
        font: &font,
    };
    let tree = usvg::Tree::from_data(svg, &usvg::Options::default(), &resolvers).ok()?;
    let size = tree.size();
    let long = size.width().max(size.height());
    let k = long.clamp(SIDE.0, SIDE.1) / long;
    let px = |v: f32| ((v * k).round() as u32).clamp(1, SIDE.1 as u32);
    let (w, h) = (px(size.width()), px(size.height()));
    let mut map = tiny_skia::Pixmap::new(w, h)?;
    let fit = tiny_skia::Transform::from_scale(w as f32 / size.width(), h as f32 / size.height());
    resvg::render(&tree, fit, &mut map.as_mut());
    let bgra = map.pixels().iter().flat_map(|p| {
        let p = p.demultiply();
        [p.blue(), p.green(), p.red(), p.alpha()]
    });
    Some((bgra.collect(), w, h))
}

/// `awm.exe --svg`: all that this process does.
pub fn serve() {
    use windows::Win32::System::Diagnostics::Debug::{SetErrorMode, SEM_NOGPFAULTERRORBOX};
    unsafe { SetErrorMode(SEM_NOGPFAULTERRORBOX) }; // (a broken one is not worth a crash report)
    let mut svg = Vec::new();
    if std::io::stdin().take(MAX as u64).read_to_end(&mut svg).is_err() {
        return;
    }
    let Some((px, w, h)) = render(&svg) else { return };
    let mut out = std::io::stdout().lock();
    let _ = out.write_all(&[w.to_le_bytes(), h.to_le_bytes()].concat()).and_then(|_| out.write_all(&px)).and_then(|_| out.flush());
}

/// Draw an SVG in a process of its own. Not for the UI thread.
pub fn draw(svg: &[u8]) -> Option<(Vec<u8>, u32, u32)> {
    if svg.len() > MAX || !is(svg) {
        return None;
    }
    let got = with(&std::env::current_exe().ok()?, svg);
    if got.is_none() {
        crate::util::log(&format!("ezsvg: could not draw it ({} bytes)", svg.len()));
    }
    got
}

fn with(exe: &std::path::Path, svg: &[u8]) -> Option<(Vec<u8>, u32, u32)> {
    use std::os::windows::process::CommandExt;
    use std::process::{Command, Stdio};
    const CREATE_NO_WINDOW: u32 = 0x0800_0000;
    let mut p = Command::new(exe).arg("--svg").stdin(Stdio::piped()).stdout(Stdio::piped()).stderr(Stdio::null()).creation_flags(CREATE_NO_WINDOW).spawn().ok()?;
    let (mut to, mut from) = (p.stdin.take()?, p.stdout.take()?);
    let reader = std::thread::spawn(move || {
        let mut all = Vec::new();
        from.read_to_end(&mut all).map(|_| all)
    });
    let end = Instant::now() + PATIENCE;
    let sent = to.write_all(svg); // (it reads all of it before anything else)
    drop(to);
    while matches!(p.try_wait(), Ok(None)) {
        if Instant::now() > end {
            let _ = p.kill();
            let _ = p.wait();
        }
        std::thread::sleep(Duration::from_millis(5));
    }
    let all = reader.join().ok()?.ok()?;
    sent.ok()?;
    picture(&all)
}

/// What came back, if it is whole.
fn picture(all: &[u8]) -> Option<(Vec<u8>, u32, u32)> {
    let side = |i: usize| Some(u32::from_le_bytes(all.get(i..i + 4)?.try_into().ok()?)).filter(|v| (1..=SIDE.1 as u32).contains(v));
    let (w, h) = (side(0)?, side(4)?);
    let px = &all[8..];
    (px.len() == (w * h * 4) as usize).then(|| (px.to_vec(), w, h))
}

#[test]
fn an_svg_is_drawn_big_enough_and_see_through_where_it_is_empty() {
    let (px, w, h) = render(br##"<?xml version="1.0"?><svg xmlns="http://www.w3.org/2000/svg" width="20" height="10"><rect width="10" height="10" fill="#3060C0"/></svg>"##).unwrap();
    assert_eq!((w, h, px.len()), (1024, 512, 1024 * 512 * 4));
    let at = |x: usize, y: usize| &px[(y * 1024 + x) * 4..][..4];
    assert_eq!(at(200, 300), [0xC0, 0x60, 0x30, 255]);
    assert_eq!(at(900, 300)[3], 0);
    // huge, and very thin
    let (_, w, h) = render(br#"<svg xmlns="http://www.w3.org/2000/svg" viewBox="0 0 90000 1"/>"#).unwrap();
    assert_eq!((w, h), (4096, 1));
    assert!(render(b"<svg").is_none() && render(b"").is_none());
}

#[test]
fn an_svg_does_not_get_at_the_files_on_this_pc() {
    let file = std::env::temp_dir().join(format!("awm svg test {}.svg", std::process::id()));
    let red = r#"<svg xmlns="http://www.w3.org/2000/svg" width="8" height="8"><rect width="8" height="8" fill="red"/></svg>"#;
    std::fs::write(&file, red).unwrap();
    let outer = |href: &str| format!(r#"<svg xmlns="http://www.w3.org/2000/svg" width="8" height="8"><image width="8" height="8" href="{href}"/></svg>"#);
    let seen = |href: &str| render(outer(href).as_bytes()).unwrap().0.iter().any(|b| *b != 0);
    let from_disk = seen(&file.to_string_lossy());
    let _ = std::fs::remove_file(&file);
    assert!(!from_disk);
    // (one that is inside it is fine)
    assert!(seen(&format!("data:image/svg+xml,{}", red.replace('"', "'").replace('<', "%3C").replace('>', "%3E"))));
}

#[test]
fn only_an_svg_is_taken_for_one() {
    for yes in ["<svg>", "\u{feff}\n<?xml version='1.0'?>\n<!-- made by hand -->\n<!DOCTYPE svg>\n<SVG width='1'>"] {
        assert!(is(yes.as_bytes()), "{yes}");
    }
    for no in ["", "svg", "a <svg>", "<!doctype html><html><body><svg></svg>", "<?xml version='1.0'?><rss/>", "\u{89}PNG"] {
        assert!(!is(no.as_bytes()), "{no}");
    }
}

#[test]
fn only_a_whole_picture_is_taken_from_the_other_process() {
    let of = |w: u32, h: u32, n: usize| picture(&[&w.to_le_bytes()[..], &h.to_le_bytes(), &vec![7; n]].concat()).map(|p| (p.0.len(), p.1, p.2));
    assert_eq!(of(2, 3, 24), Some((24, 2, 3)));
    assert_eq!([of(2, 3, 23), of(0, 3, 0), of(100_000, 100_000, 8)], [None; 3]);
    assert!(picture(&[1, 0, 0]).is_none());
}
