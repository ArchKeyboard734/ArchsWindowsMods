//! EZ Image's GIFs, and images that are copied as a link. Copying a GIF in a browser only copies the
//! frame it shows, with the address it came from beside it: the moving one is fetched from there,
//! once, right after the copy. So is the image when what is copied is just a link to one. Nothing
//! else is ever fetched, only an https address that says it is an image, and without cookies.
use std::time::{Duration, Instant};

use windows::core::{Result, HSTRING};
use windows::Foundation::Uri;
use windows::Storage::Streams::{Buffer, DataReader, InputStreamOptions};
use windows::Web::Http::Filters::{HttpBaseProtocolFilter, HttpCookieUsageBehavior};
use windows::Web::Http::{HttpClient, HttpCompletionOption};

/// Bigger ones stay a picture that doesn't move, and so do ones that take longer than this.
pub const MAX: usize = 64 << 20;
const PATIENCE: Duration = Duration::from_secs(20);

/// The address of the GIF in what a browser put on the clipboard ("HTML Format"), if it is one
/// image and that is a GIF.
pub fn address(html: &str) -> Option<String> {
    let lower = html.to_ascii_lowercase(); // (as long as `html`)
    let (i, tag) = lower.match_indices("<img").next()?;
    if lower[i + tag.len()..].contains("<img") {
        return None; // a piece of a page
    }
    let end = i + lower[i..].find('>')?;
    let mut from = i;
    let at = loop {
        let k = from + lower[from..end].find("src=")?;
        if lower.as_bytes()[k - 1].is_ascii_whitespace() {
            break k + 4; // (not "data-src=")
        }
        from = k + 4;
    };
    let rest = &html[at..end.max(at)];
    let quote = rest.chars().next().filter(|q| matches!(q, '"' | '\''))?;
    // (a ">" is fine inside the quotes)
    let url = html[at + 1..].split(quote).next()?.replace("&amp;", "&");
    let l = url.to_ascii_lowercase();
    let gif = l.contains(".gif") || l.contains("format=gif") || l.contains("fm=gif");
    (gif && l.starts_with("https://") && l.len() < 4096 && !l.contains(|c: char| c.is_whitespace() || c.is_control())).then_some(url)
}

const IMAGES: [&str; 12] = ["png", "jpg", "jpeg", "gif", "webp", "bmp", "svg", "avif", "ico", "tif", "tiff", "heic"];
const MEDIA: [&str; 14] = ["mp4", "webm", "mov", "mkv", "m4v", "avi", "mp3", "wav", "ogg", "ogv", "opus", "m4a", "flac", "aac"];

/// The link in a copied text, if that is all there is and it says it leads to an image. (Fetching
/// any other link could do something: confirm, unsubscribe, use up a sign-in.)
pub fn link(text: &str) -> Option<String> {
    leads_to(text, &IMAGES)
}

/// The same for a video or sound.
pub fn media_link(text: &str) -> Option<String> {
    leads_to(text, &MEDIA)
}

fn leads_to(text: &str, kinds: &[&str]) -> Option<String> {
    let url = text.trim();
    if url.len() > 4096 || url.contains(|c: char| c.is_whitespace() || c.is_control()) {
        return None;
    }
    let l = url.to_ascii_lowercase();
    let rest = l.strip_prefix("https://")?.split('#').next()?;
    let (at, query) = rest.split_once('?').unwrap_or((rest, ""));
    let (host, path) = at.split_once('/')?;
    if host.is_empty() || host.contains('@') {
        return None; // (a name and password in it)
    }
    let named = path.rsplit('/').next()?.rsplit_once('.').is_some_and(|(name, end)| !name.is_empty() && kinds.contains(&end));
    let asked = query.split('&').filter_map(|q| q.split_once('=')).any(|(k, v)| matches!(k, "format" | "fm") && kinds.contains(&v));
    (named || asked).then(|| url.to_string())
}

/// Whether this is a whole GIF with more than one frame.
pub fn moves(b: &[u8]) -> bool {
    frames(b).is_some_and(|n| n > 1)
}

/// The frames in a GIF; None when it isn't one, or is cut off.
fn frames(b: &[u8]) -> Option<u32> {
    if !(b.starts_with(b"GIF87a") || b.starts_with(b"GIF89a")) {
        return None;
    }
    let table = |flags: u8| if flags & 0x80 != 0 { 3usize << ((flags & 7) + 1) } else { 0 };
    // blocks of up to 255 bytes, until an empty one
    let skip = |mut i: usize| loop {
        let n = *b.get(i)? as usize;
        i += n + 1;
        if n == 0 {
            return Some(i);
        }
    };
    let mut i = 13 + table(*b.get(10)?);
    let mut n = 0;
    loop {
        match *b.get(i)? {
            0x21 => i = skip(i + 2)?,
            0x2C => {
                i = skip(i + 11 + table(*b.get(i + 9)?))?;
                n += 1;
            }
            0x3B => return Some(n),
            _ => return None,
        }
    }
}

/// Get the GIF at `url`. Takes as long as that takes: not for the UI thread.
pub fn fetch(url: &str) -> Option<Vec<u8>> {
    match get(url, |b| b.starts_with(&b"GIF8"[..b.len().min(4)])) {
        Ok(b) if moves(&b) => Some(b),
        Ok(b) => {
            crate::util::log(&format!("ezgif: not a moving GIF ({} bytes)", b.len()));
            None
        }
        Err(e) => {
            crate::util::log(&format!("ezgif: not fetched ({e})"));
            None
        }
    }
}

/// The start of a web page.
fn page(b: &[u8]) -> bool {
    let head = String::from_utf8_lossy(&b[..b.len().min(512)]).trim_start().to_ascii_lowercase();
    head.starts_with("<!doctype html") || head.starts_with("<html")
}

/// Videos and sounds: at most this big, and this long to get one.
const MEDIA_MAX: usize = 256 << 20;
const MEDIA_PATIENCE: Duration = Duration::from_secs(180);
/// So many of them are kept: they only have to be there to paste.
const MEDIA_KEPT: usize = 3;

/// What the file of a `media_link` is called, without anything a file name can't have.
fn file_name(url: &str) -> Option<String> {
    let last = url.split(['?', '#']).next()?.rsplit('/').next()?;
    let b = last.as_bytes();
    let mut raw = Vec::new();
    let mut i = 0;
    while i < b.len() {
        let hex = (b[i] == b'%').then(|| b.get(i + 1..i + 3)).flatten().and_then(|h| std::str::from_utf8(h).ok()).and_then(|h| u8::from_str_radix(h, 16).ok());
        raw.push(hex.unwrap_or(b[i]));
        i += if hex.is_some() { 3 } else { 1 };
    }
    let name: String = String::from_utf8_lossy(&raw).chars().map(|c| if c.is_control() || "<>:\"/\\|?*".contains(c) { '_' } else { c }).collect();
    // (asked for with "format=mp4" it may have no ending)
    let (stem, end) = name.rsplit_once('.').map(|(s, e)| (s, e.to_ascii_lowercase())).filter(|(_, e)| MEDIA.contains(&e.as_str()))?;
    let stem: String = stem.trim_matches([' ', '.']).chars().take(100).collect();
    let l = stem.split('.').next().unwrap_or("").trim_end().to_ascii_lowercase();
    let device = matches!(l.as_str(), "con" | "prn" | "aux" | "nul") || (l.len() == 4 && (l.starts_with("com") || l.starts_with("lpt")));
    Some(if stem.is_empty() || device { format!("media_{stem}.{end}") } else { format!("{stem}.{end}") })
}

/// Get the video or sound at a `media_link` as a file in `dir`, which holds nothing but those.
pub fn fetch_media(url: &str, dir: &std::path::Path) -> Option<std::path::PathBuf> {
    static ONE: std::sync::Mutex<()> = std::sync::Mutex::new(());
    let _one = ONE.lock().unwrap_or_else(|e| e.into_inner());
    let name = file_name(url)?;
    let part = dir.join("part");
    let got = std::fs::create_dir_all(dir).and_then(|_| std::fs::File::create(&part)).map_err(windows::core::Error::from).and_then(|mut f| {
        let mut n = 0;
        parts(url, MEDIA_PATIENCE, |b| {
            let first = n == 0;
            n += b.len();
            n <= MEDIA_MAX && !(first && page(b)) && std::io::Write::write_all(&mut f, b).is_ok()
        })?;
        if n == 0 { Err(windows::Win32::Foundation::ERROR_INVALID_DATA.into()) } else { Ok(()) }
    });
    if let Err(e) = got {
        crate::util::log(&format!("ezgif: media not fetched ({e})"));
        let _ = std::fs::remove_file(&part);
        return None;
    }
    keep_newest(dir, MEDIA_KEPT - 1);
    let (stem, end) = name.rsplit_once('.')?;
    let mut to = dir.join(&name);
    let mut n = 2;
    while to.exists() {
        to = dir.join(format!("{stem} ({n}).{end}"));
        n += 1;
    }
    std::fs::rename(&part, &to).ok()?;
    Some(to)
}

/// Delete all but the `n` newest videos and sounds in `dir`.
fn keep_newest(dir: &std::path::Path, n: usize) {
    let Ok(all) = std::fs::read_dir(dir) else { return };
    let ours = |p: &std::path::Path| p.extension().is_some_and(|e| MEDIA.contains(&e.to_string_lossy().as_ref()));
    let mut all: Vec<_> = all.flatten().map(|f| (f.metadata().and_then(|m| m.modified()).ok(), f.path())).filter(|f| ours(&f.1)).collect();
    all.sort_by(|a, b| b.cmp(a));
    for (_, f) in all.into_iter().skip(n) {
        let _ = std::fs::remove_file(f);
    }
}

/// Get whatever is at a `link`, unless it is a page after all.
pub fn fetch_link(url: &str) -> Option<Vec<u8>> {
    get(url, |b| !page(b)).map_err(|e| crate::util::log(&format!("ezgif: link not fetched ({e})"))).ok()
}

/// What an operation gives, unless it isn't there by then.
macro_rules! by {
    ($end:expr, $op:expr) => {{
        let op = $op;
        while op.Status()? == windows::Foundation::AsyncStatus::Started {
            if Instant::now() > $end {
                let _ = op.Cancel();
                return Err(windows::Win32::Foundation::ERROR_TIMEOUT.into());
            }
            std::thread::sleep(Duration::from_millis(5));
        }
        op.GetResults()?
    }};
}

/// `ok` looks at what there is of it so far: false stops it.
fn get(url: &str, ok: impl Fn(&[u8]) -> bool) -> Result<Vec<u8>> {
    let mut all = Vec::new();
    // something else, or too much of it: no need for the rest
    parts(url, PATIENCE, |b| {
        all.extend_from_slice(b);
        all.len() <= MAX && ok(&all)
    })?;
    Ok(all)
}

/// Get what is at `url` and give it to `each` as it comes, until that says false.
fn parts(url: &str, patience: Duration, mut each: impl FnMut(&[u8]) -> bool) -> Result<()> {
    let end = Instant::now() + patience;
    let filter = HttpBaseProtocolFilter::new()?;
    filter.SetAllowUI(false)?; // never a sign-in window
    filter.SetCookieUsageBehavior(HttpCookieUsageBehavior::NoCookies)?;
    let client = HttpClient::Create(&filter)?;
    // (some sites give nothing to a program that doesn't say anything)
    client.DefaultRequestHeaders()?.UserAgent()?.TryParseAdd(&HSTRING::from("Mozilla/5.0"))?;
    let answer = by!(end, client.GetWithOptionAsync(&Uri::CreateUri(&HSTRING::from(url))?, HttpCompletionOption::ResponseHeadersRead)?);
    answer.EnsureSuccessStatusCode()?;
    let stream = by!(end, answer.Content()?.ReadAsInputStreamAsync()?);
    let mut b = Vec::new();
    loop {
        let room = Buffer::Create(1 << 18)?;
        let part = by!(end, stream.ReadAsync(&room, 1 << 18, InputStreamOptions::Partial)?);
        let n = part.Length()? as usize;
        if n == 0 {
            return Ok(());
        }
        b.resize(n, 0);
        DataReader::FromBuffer(&part)?.ReadBytes(&mut b)?;
        if !each(&b) {
            return Err(windows::Win32::Foundation::ERROR_INVALID_DATA.into());
        }
    }
}

/// A small GIF of `n` frames of 2 x 1.
#[cfg(test)]
pub fn made_up(n: u8) -> Vec<u8> {
    let mut b = b"GIF89a\x02\x00\x01\x00\x80\x00\x00\xFF\x00\x00\x00\x00\xFF".to_vec();
    for i in 0..n {
        b.extend(b"\x21\xF9\x04\x00\x0A\x00\x00\x00");
        // (its pixels: both of colour 0 or both of colour 1)
        b.extend(b"\x2C\x00\x00\x00\x00\x02\x00\x01\x00\x00\x02\x02");
        b.extend(if i % 2 == 0 { [0x04, 0x0A] } else { [0x4C, 0x0A] });
        b.push(0);
    }
    b.push(0x3B);
    b
}

#[test]
fn the_address_of_a_copied_gif_is_found_and_nothing_else_is() {
    let page = |img: &str| format!("Version:0.9\r\nStartHTML:0000000105\r\nSourceURL:https://a.example/x.gif\r\n<html><body>\r\n<!--StartFragment-->{img}<!--EndFragment-->\r\n</body></html>");
    let of = |img: &str| address(&page(img));
    assert_eq!(of(r#"<img src="https://a.example/b/Cat.GIF?x=1&amp;y=2" alt="a > b"/>"#).as_deref(), Some("https://a.example/b/Cat.GIF?x=1&y=2"));
    assert_eq!(of("<IMG class='é' data-src='https://a.example/no.gif' src='https://a.example/i?format=gif'>").as_deref(), Some("https://a.example/i?format=gif"));
    for no in [
        "",
        "<img",
        "<img src=>",
        "<img src=\"",
        "<img alt='.gif'>",
        r#"<img src="https://a.example/b.png">"#,
        r#"<img src="http://a.example/b.gif">"#,
        r#"<img src="file:///C:/b.gif">"#,
        r#"<img src="https://a.example/b c.gif">"#,
        r#"<img src="https://a.example/1.gif"><img src="https://a.example/2.gif">"#,
    ] {
        assert_eq!(of(no), None, "{no}");
    }
}

#[test]
fn a_copied_link_to_an_image_is_found_and_no_other_text_is() {
    for yes in [
        "https://upload.wikimedia.org/wikipedia/commons/9/96/Flag_of_the_United_States_%28DDD-F-416E_specifications%29.svg",
        "https://a.example/b/Cat.JPG?width=20#top",
        "https://a.example/media/abc?format=png&name=large",
    ] {
        assert_eq!(link(&format!("  {yes}\r\n")).as_deref(), Some(yes));
    }
    for no in [
        "",
        "https://a.example/",
        "https://a.example.png",
        "https://a.example/unsubscribe?id=5",
        "https://a.example/login?next=cat.png",
        "https://a.example/.png",
        "https://me:secret@a.example/a.png",
        "http://a.example/a.png",
        "file:///C:/a.png",
        "a.png",
        "see https://a.example/a.png",
        "https://a.example/a.png https://a.example/b.png",
    ] {
        assert_eq!(link(no), None, "{no}");
    }
}

#[test]
fn a_link_to_a_video_or_sound_is_one_and_gets_a_safe_name() {
    assert!(media_link("https://a.example/v/Clip.MP4?dl=1").is_some() && link("https://a.example/v/Clip.MP4?dl=1").is_none());
    assert!(media_link("https://a.example/watch?v=mp4").is_none() && media_link("https://a.example/a.exe").is_none() && media_link("https://a.example/a.png").is_none());
    let name = |u: &str| file_name(&format!("https://a.example/{u}"));
    for (url, want) in [
        ("v/My%20clip.MP4?x=.exe", "My clip.mp4"),
        ("%C3%A9t%C3%A9.webm", "été.webm"),
        ("..%2F..%5Cevil%3A.mp3", "_.._evil_.mp3"),
        ("con.mp4", "media_con.mp4"),
        ("%20.%20.mp4", "media_.mp4"),
        ("100%.ogg", "100%.ogg"),
        ("a.exe%00.mp4", "a.exe_.mp4"),
    ] {
        assert_eq!(name(url).as_deref(), Some(want), "{url}");
    }
    assert_eq!([name("a.mp4.exe"), name("a"), name("")], [None, None, None]);
}

#[test]
fn only_the_newest_videos_stay() {
    let dir = std::env::temp_dir().join(format!("awm media test {}", std::process::id()));
    std::fs::create_dir_all(&dir).unwrap();
    for (i, n) in ["a.mp4", "b.mp3", "c.webm", "d.txt"].iter().enumerate() {
        let f = std::fs::File::create(dir.join(n)).unwrap();
        f.set_modified(std::time::SystemTime::UNIX_EPOCH + Duration::from_secs(1_000_000_000 + i as u64)).unwrap();
    }
    keep_newest(&dir, 2);
    let mut left: Vec<_> = std::fs::read_dir(&dir).unwrap().flatten().map(|f| f.file_name().to_string_lossy().into_owned()).collect();
    left.sort();
    let _ = std::fs::remove_dir_all(&dir);
    assert_eq!(left, ["b.mp3", "c.webm", "d.txt"]);
}

/// Needs the internet: `AWM_LINK=<address> cargo test -- --ignored a_real_link`.
#[test]
#[ignore]
fn a_real_link_is_fetched() {
    let Ok(url) = std::env::var("AWM_LINK") else { return };
    unsafe {
        let _ = windows::Win32::System::Com::CoInitializeEx(None, windows::Win32::System::Com::COINIT_MULTITHREADED);
    }
    let t = Instant::now();
    if let Some(url) = media_link(&url) {
        let dir = std::env::temp_dir().join(format!("awm media {}", std::process::id()));
        let f = fetch_media(&url, &dir).unwrap();
        println!("{} ({} bytes), {:?}", f.display(), std::fs::metadata(&f).unwrap().len(), t.elapsed());
        let _ = std::fs::remove_dir_all(&dir);
        return;
    }
    let b = fetch_link(&link(&url).unwrap()).unwrap();
    println!("{} bytes, svg {}, {:?}", b.len(), crate::ezsvg::is(&b), t.elapsed());
    if let Ok(to) = std::env::var("AWM_LINK_TO") {
        std::fs::write(to, &b).unwrap();
    }
}

#[test]
fn a_gif_moves_when_it_is_whole_and_has_more_than_one_frame() {
    assert_eq!([1, 2, 5].map(|n| frames(&made_up(n))), [Some(1), Some(2), Some(5)]);
    assert!(moves(&made_up(2)) && !moves(&made_up(1)));
    let b = made_up(3);
    assert!((0..b.len()).all(|n| frames(&b[..n]).is_none()));
    assert!(!moves(b"\x89PNG\r\n\x1a\n"));
}

/// Needs the internet: `AWM_GIF=<address> cargo test -- --ignored a_real_gif`.
#[test]
#[ignore]
fn a_real_gif_is_fetched() {
    let Ok(url) = std::env::var("AWM_GIF") else { return };
    unsafe {
        let _ = windows::Win32::System::Com::CoInitializeEx(None, windows::Win32::System::Com::COINIT_MULTITHREADED);
    }
    let t = Instant::now();
    let b = fetch(&url).unwrap();
    println!("{} bytes, {:?} frames, {:?}", b.len(), frames(&b), t.elapsed());
    assert!(moves(&b));
}
