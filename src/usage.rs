//! What Start remembers about the apps in its list: how much each was used lately, and which of
//! them the user moved to Games or Programs by hand. It is kept in %APPDATA%\AWM\start.txt and
//! goes nowhere else. Only apps in Start's list are in there, by the name they have in it.
use std::collections::HashMap;
use std::path::PathBuf;
use std::sync::Mutex;
use std::time::{SystemTime, UNIX_EPOCH};

/// A use counts half after this many seconds, so what is used now beats what was used a lot once.
const HALF_LIFE: f64 = 5.0 * 24.0 * 3600.0;
/// Going back and forth between two apps is one use of each.
const ONE_USE: u64 = 10 * 60;
/// What a use from weeks ago is worth: nothing.
const FORGOTTEN: f64 = 0.02;

#[derive(Default, PartialEq, Debug)]
struct Mem {
    /// lower-case name -> (score, when that was the score)
    uses: HashMap<String, (f64, u64)>,
    /// lower-case name -> it is a game
    games: HashMap<String, bool>,
}

struct Kept {
    mem: Mem,
    /// false when the file is there but could not be read: then it isn't written over either
    save: bool,
}

static KEPT: Mutex<Option<Kept>> = Mutex::new(None);

fn now() -> u64 {
    SystemTime::now().duration_since(UNIX_EPOCH).map(|d| d.as_secs()).unwrap_or(0)
}

fn path() -> PathBuf {
    crate::config::ini_path().with_file_name("start.txt")
}

fn faded(score: f64, at: u64, now: u64) -> f64 {
    score * 0.5f64.powf(now.saturating_sub(at) as f64 / HALF_LIFE)
}

impl Mem {
    fn parse(text: &str) -> Mem {
        let mut m = Mem::default();
        for line in text.lines() {
            let mut f = line.splitn(4, '\t');
            match (f.next(), f.next(), f.next(), f.next()) {
                (Some("used"), Some(score), Some(at), Some(name)) if !name.is_empty() => {
                    if let (Ok(score), Ok(at)) = (score.parse::<f64>(), at.parse()) {
                        if score.is_finite() && score > 0.0 {
                            m.uses.insert(name.to_string(), (score, at));
                        }
                    }
                }
                (Some("kind"), Some(kind), Some(name), None) if !name.is_empty() => {
                    m.games.insert(name.to_string(), kind == "game");
                }
                _ => {}
            }
        }
        m
    }

    fn text(&self, now: u64) -> String {
        let mut lines: Vec<String> = self
            .uses
            .iter()
            .filter(|(_, (score, at))| faded(*score, *at, now) >= FORGOTTEN)
            .map(|(name, (score, at))| format!("used\t{score:.4}\t{at}\t{name}\n"))
            .chain(self.games.iter().map(|(name, game)| format!("kind\t{}\t{name}\n", if *game { "game" } else { "program" })))
            .collect();
        lines.sort();
        lines.concat()
    }

    /// Counts a use; false when it belongs to one that was counted already.
    fn count(&mut self, name: &str, now: u64) -> bool {
        let e = self.uses.entry(name.to_string()).or_insert((0.0, 0));
        // (a time in the future: the clock was set back)
        if e.0 > 0.0 && e.1 <= now && now - e.1 < ONE_USE {
            return false;
        }
        *e = (faded(e.0, e.1, now) + 1.0, now);
        true
    }
}

fn with<T>(f: impl FnOnce(&mut Mem) -> T) -> Option<T> {
    let mut g = KEPT.lock().ok()?;
    let k = g.get_or_insert_with(|| match std::fs::read(path()) {
        Ok(b) => Kept { mem: Mem::parse(&String::from_utf8_lossy(&b)), save: true },
        Err(e) => {
            let new = e.kind() == std::io::ErrorKind::NotFound;
            if !new {
                crate::util::log(&format!("start: could not read what is used most ({e})"));
            }
            Kept { mem: Mem::default(), save: new }
        }
    });
    Some(f(&mut k.mem))
}

/// Write it down, away from the thread that draws everything: a disk can take its time.
fn save() {
    std::thread::spawn(|| {
        static WRITING: Mutex<()> = Mutex::new(());
        let _one = WRITING.lock();
        let text = KEPT.lock().ok().and_then(|g| g.as_ref().filter(|k| k.save).map(|k| k.mem.text(now())));
        let Some(text) = text else { return };
        let path = path();
        if let Some(dir) = path.parent() {
            let _ = std::fs::create_dir_all(dir);
        }
        if let Err(e) = crate::util::write_whole(&path, text.as_bytes()) {
            crate::util::log(&format!("start: what is used most was not saved ({e})"));
        }
    });
}

/// The app was opened, or used for a moment.
pub fn used(name: &str) {
    if with(|m| m.count(name, now())).unwrap_or(false) {
        save();
    }
}

/// Take the app off the recently used ones.
pub fn forget(name: &str) {
    if with(|m| m.uses.remove(name).is_some()).unwrap_or(false) {
        save();
    }
}

/// Move the app to Games or to Programs, whatever AWM took it for.
pub fn set_game(name: &str, game: bool) {
    with(|m| m.games.insert(name.to_string(), game));
    save();
}

/// What is known at this moment, to put a list in order with.
#[derive(Default)]
pub struct Known {
    pub scores: HashMap<String, f64>,
    pub games: HashMap<String, bool>,
}

pub fn known() -> Known {
    let now = now();
    with(|m| Known {
        scores: m.uses.iter().map(|(n, (s, at))| (n.clone(), faded(*s, *at, now))).filter(|x| x.1 >= FORGOTTEN).collect(),
        games: m.games.clone(),
    })
    .unwrap_or_default()
}

#[test]
fn recent_use_beats_a_lot_of_use_long_ago() {
    let day = 24 * 3600;
    let mut m = Mem::default();
    for d in 0..10 {
        assert!(m.count("old", 1000 + d * day));
    }
    let now = 1000 + 40 * day;
    assert!(m.count("new", now - 60));
    assert!(!m.count("new", now), "the same use");
    let score = |m: &Mem, n: &str| faded(m.uses[n].0, m.uses[n].1, now);
    assert!(score(&m, "new") > score(&m, "old"));
    // twice today beats once today
    assert!(m.count("twice", now - 3600) && m.count("twice", now));
    assert!(score(&m, "twice") > score(&m, "new"));
}

#[test]
fn it_is_read_back_as_it_was_written() {
    let mut m = Mem::default();
    m.count("visual studio code", 5000);
    m.games.insert("wallpaper engine".into(), false);
    m.games.insert("osu!".into(), true);
    let text = m.text(5000);
    assert_eq!(Mem::parse(&text), m);
    assert_eq!(Mem::parse("junk\nused\tx\t1\ta\nused\tNaN\t1\ta\nused\t1\nkind\n\n"), Mem::default());
    // what is long forgotten isn't kept
    assert!(!m.text(5000 + 365 * 24 * 3600).contains("visual"));
}
