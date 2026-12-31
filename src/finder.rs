//! How well a name fits what was typed in Start's search box. Only the matching: which apps there
//! are is up to start.rs, and which of them are used most is up to usage.rs.
//!
//! Every word that was typed has to fit, in any order. A word fits when it can be read as the
//! starts of words in the name ("cs2" is Counter-Strike 2, "vscode" is Visual Studio Code),
//! when it is somewhere in the name, or when it is a slip or two away from it.

/// How good a match is. The lower the better, `group` first. Names in the same group fit about
/// equally well: there the app that is used most goes first, and `tier` only decides after that.
#[derive(Clone, Copy, Debug, PartialEq, Eq, PartialOrd, Ord)]
pub struct Fit {
    pub group: u8,
    pub tier: u16,
}

const fn fit(group: u8, tier: u16) -> Fit {
    Fit { group, tier }
}

/// The names an app can be found by.
pub struct Named<'a> {
    pub name: &'a str,
    /// the name in lower case, as it is
    pub lower: &'a str,
    /// its program's file name without ".exe", lower case ("regedit"); empty when not known
    pub stem: &'a str,
    /// where it comes from ("Steam")
    pub tag: &'a str,
}

/// How well `it` fits the typed text `q`; None when it doesn't.
pub fn fits(q: &str, it: &Named) -> Option<Fit> {
    let q = q.trim().to_lowercase();
    if q == it.lower {
        return Some(fit(0, 0));
    }
    let terms: Vec<&str> = q.split_whitespace().collect();
    let words = words(it.name);
    let spaced = words.join(" ");
    let (mut worst, mut tiers, mut plain, mut any) = (0u8, 0u16, String::new(), false);
    for t in &terms {
        let folded = fold(t);
        // "c++" and "c#" are not "c"
        if folded.is_empty() || t.contains(['+', '#']) {
            if !it.lower.contains(t) {
                // a dash or an ampersand between words says nothing
                if folded.is_empty() && terms.len() > 1 {
                    continue;
                }
                return None;
            }
            any = true;
            worst = worst.max(if it.lower.starts_with(&q) { 1 } else { 3 });
            continue;
        }
        let f = term_fits(&folded, &words, &spaced, it)?;
        any = true;
        worst = worst.max(f.group);
        tiers = tiers.saturating_add(f.tier);
        plain.push_str(&folded);
    }
    if !any {
        return None;
    }
    if plain == words.concat() && !q.contains(['+', '#']) {
        return Some(fit(0, 1));
    }
    // the name itself, as far as it was typed
    if it.lower.starts_with(&q) {
        return Some(fit(1, 0));
    }
    Some(fit(worst, tiers))
}

fn term_fits(q: &str, words: &[String], spaced: &str, it: &Named) -> Option<Fit> {
    let qc: Vec<char> = q.chars().collect();
    let starts = word_starts(&qc, words);
    let stem = fold(it.stem);
    if let Some((at, 0)) = starts {
        return Some(fit(1, if at > 0 && stem != q { 2 } else { 0 }));
    }
    if stem == q {
        return Some(fit(1, 1)); // "cmd" is Command Prompt before it is Git CMD
    }
    if let Some((at, cost)) = starts {
        return Some(fit(2, cost * 2 + u16::from(at > 0)));
    }
    if spaced.contains(q) || it.lower.contains(q) {
        return Some(fit(3, 0));
    }
    if qc.len() >= 2 && stem.starts_with(q) {
        return Some(fit(3, 1));
    }
    if qc.len() >= 3 && it.tag.to_lowercase().starts_with(q) {
        return Some(fit(4, 0)); // "steam" lists every Steam game
    }
    // letters in order, when the first one starts a word
    if qc.len() >= 3 && words.iter().any(|w| w.starts_with(qc[0])) && {
        let mut left = spaced.chars();
        qc.iter().all(|c| left.any(|x| x == *c))
    } {
        return Some(fit(5, 0));
    }
    // a slip or two ("spotofy", "sptoify"): after everything else, fewest slips first
    typo_match(&qc, spaced, typo_allowance(qc.len())).map(|d| fit(6 + d as u8, 0))
}

/// Reads `q` as the starts of words of a name, in order: (the word it begins at, what is wrong
/// with it). 0 = the typed letters follow each other in the name; every word that is passed over,
/// and every word only partly typed before the next one, costs 1.
fn word_starts(q: &[char], words: &[String]) -> Option<(usize, u16)> {
    const NO: u16 = u16::MAX;
    let n = q.len();
    // cost[i]: of reading q[i..] with the words after this one; `begin`: with this one's start
    let mut cost = vec![NO; n + 1];
    cost[n] = 0;
    let mut best: Option<(usize, u16)> = None;
    for (at, w) in words.iter().enumerate().rev() {
        let mut here = vec![NO; n + 1];
        here[n] = 0;
        let forms = [Some(w.clone()), numeral(w)];
        for i in (0..n).rev() {
            let mut c = NO;
            for form in forms.iter().flatten() {
                let len = form.chars().count();
                for (k, _) in form.chars().zip(&q[i..]).enumerate().take_while(|(_, (a, b))| a == *b) {
                    let rest = cost[i + k + 1];
                    let partly = u16::from(k + 1 < len && i + k + 1 < n);
                    c = c.min(rest.saturating_add(partly));
                }
            }
            if i == 0 && c != NO && best.is_none_or(|b| c <= b.1) {
                best = Some((at, c));
            }
            here[i] = c.min(cost[i].saturating_add(1));
        }
        cost = here;
    }
    best
}

/// The other way to write a number in a name: "V" for 5 and 5 for "V" (up to 20).
fn numeral(w: &str) -> Option<String> {
    const ROMAN: [&str; 20] =
        ["i", "ii", "iii", "iv", "v", "vi", "vii", "viii", "ix", "x", "xi", "xii", "xiii", "xiv", "xv", "xvi", "xvii", "xviii", "xix", "xx"];
    if let Some(i) = ROMAN.iter().position(|r| *r == w) {
        return Some((i + 1).to_string());
    }
    w.parse::<usize>().ok().filter(|n| (1..=20).contains(n) && !w.starts_with('0')).map(|n| ROMAN[n - 1].to_string())
}

/// A letter as it is compared: lower case, without its accent. None for what is left out.
fn plain(c: char) -> Option<char> {
    Some(match c {
        'à'..='å' | 'ā' | 'ă' | 'ą' => 'a',
        'ç' | 'ć' | 'č' => 'c',
        'ď' | 'đ' => 'd',
        'è'..='ë' | 'ē' | 'ė' | 'ę' | 'ě' => 'e',
        'ğ' => 'g',
        'ì'..='ï' | 'ī' | 'į' | 'ı' => 'i',
        'ł' => 'l',
        'ñ' | 'ń' | 'ň' => 'n',
        'ò'..='ö' | 'ø' | 'ō' | 'ő' => 'o',
        'ř' => 'r',
        'ś' | 'š' | 'ş' | 'ș' => 's',
        'ť' | 'ţ' | 'ț' => 't',
        'ù'..='ü' | 'ū' | 'ů' | 'ű' => 'u',
        'ý' | 'ÿ' => 'y',
        'ź' | 'ż' | 'ž' => 'z',
        // an apostrophe, or an accent that is a character of its own
        '\'' | '’' | '\u{300}'..='\u{36f}' => return None,
        c => c,
    })
}

/// Only the letters and digits of `s`, as they are compared.
pub fn fold(s: &str) -> String {
    s.chars().flat_map(char::to_lowercase).filter_map(plain).filter(|c| c.is_alphanumeric()).collect()
}

/// The words of a name, as they are compared. A new word also starts at a capital ("WizTree")
/// and where letters and digits meet ("TD5").
fn words(name: &str) -> Vec<String> {
    let cs: Vec<char> = name.chars().filter(|c| c.to_lowercase().next().is_some_and(|l| plain(l).is_some())).collect();
    let mut out: Vec<String> = Vec::new();
    let mut new = true;
    for (i, &c) in cs.iter().enumerate() {
        if !c.is_alphanumeric() {
            new = true;
            continue;
        }
        if !new {
            let p = cs[i - 1];
            let before_small = cs.get(i + 1).is_some_and(|n| n.is_lowercase());
            new = p.is_numeric() != c.is_numeric() || (c.is_uppercase() && (p.is_lowercase() || (p.is_uppercase() && before_small)));
        }
        if new {
            out.push(String::new());
            new = false;
        }
        if let Some(w) = out.last_mut() {
            w.extend(c.to_lowercase().filter_map(plain));
        }
    }
    out
}

/// How many typing slips a query of `n` letters may have and still find an app (short queries
/// none: almost everything would match).
fn typo_allowance(n: usize) -> usize {
    match n {
        0..=3 => 0,
        4..=6 => 1,
        7..=10 => 2,
        _ => 3,
    }
}

/// The fewest slips (a letter missing, extra or wrong, or two neighbours swapped) between the
/// query and the start of the name or of one of its words, if within `allow`.
fn typo_match(q: &[char], name: &str, allow: usize) -> Option<usize> {
    if allow == 0 {
        return None;
    }
    let t: Vec<char> = name.chars().collect();
    let mut best = usize::MAX;
    for st in 0..t.len() {
        if st > 0 && t[st - 1] != ' ' {
            continue;
        }
        let end = (st + q.len() + allow).min(t.len());
        best = best.min(prefix_dist(q, &t[st..end]));
        if best <= 1 {
            break; // can't do better without being an exact match, which is caught earlier
        }
    }
    (best <= allow).then_some(best)
}

/// Edit distance (with swaps of neighbouring letters) from `q` to the closest start of `t`.
fn prefix_dist(q: &[char], t: &[char]) -> usize {
    let m = t.len();
    let mut pp = vec![0usize; m + 1]; // row i-2
    let mut p: Vec<usize> = (0..=m).collect(); // row i-1
    let mut c = vec![0usize; m + 1]; // row i
    for i in 1..=q.len() {
        c[0] = i;
        for j in 1..=m {
            let cost = usize::from(q[i - 1] != t[j - 1]);
            let mut v = (p[j] + 1).min(c[j - 1] + 1).min(p[j - 1] + cost);
            if i > 1 && j > 1 && q[i - 1] == t[j - 2] && q[i - 2] == t[j - 1] {
                v = v.min(pp[j - 2] + 1);
            }
            c[j] = v;
        }
        std::mem::swap(&mut pp, &mut p);
        std::mem::swap(&mut p, &mut c);
    }
    // p is the last row: the distance from q to each start t[..j]; the closest one counts
    p.into_iter().min().unwrap_or(usize::MAX)
}

#[cfg(test)]
fn group(q: &str, name: &str) -> Option<u8> {
    let lower = name.to_lowercase();
    fits(q, &Named { name, lower: &lower, stem: "", tag: "" }).map(|f| f.group)
}

#[test]
fn names_are_split_where_a_word_starts() {
    assert_eq!(words("WizTree"), ["wiz", "tree"]);
    assert_eq!(words("Bloons TD5"), ["bloons", "td", "5"]);
    assert_eq!(words("UCBrowser"), ["uc", "browser"]);
    assert_eq!(words("Baldur's Gate™ 3"), ["baldurs", "gate", "3"]);
    assert_eq!(words("Pokémon"), ["pokemon"]);
    assert_eq!(words("Cafe\u{301}"), ["cafe"]);
}

#[test]
fn the_ways_to_type_a_name() {
    // as it is, and the start of any of its words
    assert_eq!(group("steam", "Steam"), Some(0));
    assert_eq!(group("ste", "Steam"), Some(1));
    assert_eq!(group("code", "Visual Studio Code"), Some(1));
    assert_eq!(group("tree", "WizTree"), Some(1));
    // without the punctuation and accents, in any order
    assert_eq!(group("repo", "R.E.P.O."), Some(0));
    assert_eq!(group("7zip", "7-Zip File Manager"), Some(1));
    assert_eq!(group("pacman", "PAC-MAN 256"), Some(1));
    assert_eq!(group("pokemon", "Pokémon"), Some(0));
    assert_eq!(group("code visual", "Visual Studio Code"), Some(1));
    // initials, numbers and mixes of them
    assert_eq!(group("cs2", "Counter-Strike 2"), Some(2));
    assert_eq!(group("tf2", "Team Fortress 2"), Some(2));
    assert_eq!(group("btd6", "Bloons TD 6"), Some(2));
    assert_eq!(group("vsc", "Visual Studio Code"), Some(2));
    assert_eq!(group("vscode", "Visual Studio Code"), Some(2));
    assert_eq!(group("gta 5", "Grand Theft Auto V"), Some(2));
    assert_eq!(group("gta5", "Grand Theft Auto V"), Some(2));
    assert_eq!(group("far cry vi", "Far Cry 6"), Some(1));
    // in the middle of a word, and slips
    assert_eq!(group("shop", "Photoshop"), Some(3));
    assert_eq!(group("spotofy", "Spotify"), Some(7));
    assert_eq!(group("visaul code", "Visual Studio Code"), Some(7));
    // and what is something else
    assert_eq!(group("steam", "Spotify"), None);
    assert_eq!(group("visual paint", "Visual Studio Code"), None);
    assert_eq!(group("notepad++", "Notepad"), None);
    assert_eq!(group("notepad++", "Notepad++"), Some(0));
    assert_eq!(group("c++", "Dev-C++"), Some(3));
    assert_eq!(group("c++", "Calculator"), None);
}

#[test]
fn an_app_is_found_by_its_program_and_its_store_too() {
    let of = |q: &str, stem: &str, tag: &str| fits(q, &Named { name: "Registry Editor", lower: "registry editor", stem, tag }).map(|f| f.group);
    assert_eq!(of("regedit", "regedit", ""), Some(1));
    assert_eq!(of("mst", "mstsc", ""), Some(3));
    assert_eq!(of("steam", "", "Steam"), Some(4));
    assert_eq!(of("steam reg", "", "Steam"), Some(4));
    assert_eq!(of("epic", "", "Steam"), None);
    let cmd = |name: &str, stem: &str| fits("cmd", &Named { name, lower: &name.to_lowercase(), stem, tag: "" });
    assert!(cmd("Command Prompt", "cmd") < cmd("Git CMD", "git-cmd"));
}

#[test]
fn odd_input_does_no_harm() {
    for q in ["-", "&", "™", "'", "\u{301}", "a & b", "+", "#", "日本", "İ", &"a".repeat(100)] {
        for name in ["", "-", "日本語", "İstanbul", "A a a a a a a a", "™"] {
            let _ = group(q, name);
        }
    }
    assert_eq!(group("日本", "日本語"), Some(1));
}
