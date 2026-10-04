//! Translation-memory keys.
//! - `exact_key`: what a TM row is stored and looked up under (scoped by app and role class).
//! - `template` / `template_ja` / `fill`: numbers become slots, so "3 new messages" and "12 new messages" share one row.
//! - `skeleton` + `similarity`: OCR-tolerant lookup (l/I/1, O/0, rn/m ...), always verified against the stored exact key.

use unicode_normalization::UnicodeNormalization;

const LABEL_ROLES: &[&str] = &[
    "button", "menuitem", "menubar", "tab", "link", "checkbox", "radio", "toggle", "heading", "title", "header", "edit",
];

pub fn is_label(role: &str) -> bool {
    LABEL_ROLES.contains(&role)
}

/// NFKC, unify quotes/dashes, drop Win32 access-key '&', collapse whitespace, and for labels drop a trailing
/// "..." / "…" / ":" (the renderer re-adds the source's own suffix).
pub fn normalize_src(role: &str, text: &str) -> String {
    let mut s: String = text.nfkc().collect();
    s = s
        .replace(['\u{2018}', '\u{2019}'], "'")
        .replace(['\u{201c}', '\u{201d}'], "\"")
        .replace(['\u{2013}', '\u{2014}'], "-");
    // "&File" -> "File", "Fish && Chips" -> "Fish & Chips"
    let mut t = String::with_capacity(s.len());
    let mut it = s.chars().peekable();
    while let Some(c) = it.next() {
        if c == '&' {
            if it.peek() == Some(&'&') {
                it.next();
                t.push('&');
            }
            continue;
        }
        t.push(c);
    }
    let mut s = t.split_whitespace().collect::<Vec<_>>().join(" ");
    if is_label(role) {
        for suf in ["...", "…", ":"] {
            if let Some(x) = s.strip_suffix(suf) {
                s = x.trim_end().to_string();
            }
        }
    }
    s
}

/// `app` should be the process name (e.g. "code.exe"); the same English can mean different things in different apps.
pub fn exact_key(app: &str, role: &str, text: &str) -> String {
    let class = if is_label(role) { "L" } else { "T" };
    format!("{}\u{1f}{}\u{1f}{}", app.to_lowercase(), class, normalize_src(role, text))
}

/// Replace number tokens (45, 1,234, 2.4.1, 9:12, 0x80070005) with ⟦0⟧, ⟦1⟧ ...
pub fn template(text: &str) -> (String, Vec<String>) {
    let cs: Vec<char> = text.chars().collect();
    let (mut out, mut slots, mut i) = (String::new(), Vec::new(), 0);
    while i < cs.len() {
        // not inside a word, a placeholder ({0}, %1) or an identifier
        let starts_word = i == 0 || !(cs[i - 1].is_alphanumeric() || matches!(cs[i - 1], '{' | '%' | '_'));
        if cs[i].is_ascii_digit() && starts_word {
            let mut j = i;
            if cs[i] == '0' && i + 1 < cs.len() && (cs[i + 1] == 'x' || cs[i + 1] == 'X') {
                j = i + 2;
                while j < cs.len() && cs[j].is_ascii_hexdigit() {
                    j += 1;
                }
            } else {
                while j < cs.len()
                    && (cs[j].is_ascii_digit()
                        || (matches!(cs[j], '.' | ',' | ':') && j + 1 < cs.len() && cs[j + 1].is_ascii_digit()))
                {
                    j += 1;
                }
            }
            // a number glued to letters ("mp3", "x64", "4K") is part of a word, not a slot
            if j < cs.len() && cs[j].is_alphabetic() && cs[j].is_ascii() {
                out.extend(&cs[i..j]);
            } else {
                out.push_str(&format!("⟦{}⟧", slots.len()));
                slots.push(cs[i..j].iter().collect());
            }
            i = j;
        } else {
            out.push(cs[i]);
            i += 1;
        }
    }
    (out, slots)
}

/// Make a stored translation reusable: each slot value must occur exactly once in the Japanese.
pub fn template_ja(ja: &str, slots: &[String]) -> Option<String> {
    let mut t = ja.to_string();
    // longest first so "12" inside "2026/12" does not steal "2"
    let mut order: Vec<usize> = (0..slots.len()).collect();
    order.sort_by_key(|&k| std::cmp::Reverse(slots[k].len()));
    for k in order {
        if t.matches(slots[k].as_str()).count() != 1 {
            return None;
        }
        t = t.replacen(slots[k].as_str(), &format!("⟦{k}⟧"), 1);
    }
    Some(t)
}

pub fn fill(template_ja: &str, slots: &[String]) -> Option<String> {
    let mut t = template_ja.to_string();
    for (k, v) in slots.iter().enumerate() {
        let tag = format!("⟦{k}⟧");
        if !t.contains(&tag) {
            return None;
        }
        t = t.replace(&tag, v);
    }
    if t.contains('⟦') {
        return None;
    }
    Some(t)
}

/// OCR-tolerant skeleton for candidate lookup.
pub fn skeleton(text: &str) -> String {
    let s: String = text.nfkc().collect::<String>().to_lowercase();
    let s = s.replace("rn", "m").replace("vv", "w").replace("cl", "d");
    s.chars()
        .filter_map(|c| match c {
            '0' => Some('o'),
            '1' | 'i' | '|' | '!' | 'j' => Some('l'),
            '5' => Some('s'),
            '8' => Some('b'),
            'q' => Some('g'),
            c if c.is_alphanumeric() => Some(c),
            _ => None,
        })
        .collect()
}

/// 1 - Levenshtein / max_len over chars.
pub fn similarity(a: &str, b: &str) -> f32 {
    let (a, b): (Vec<char>, Vec<char>) = (a.chars().collect(), b.chars().collect());
    if a.is_empty() && b.is_empty() {
        return 1.0;
    }
    let mut prev: Vec<usize> = (0..=b.len()).collect();
    for i in 1..=a.len() {
        let mut cur = vec![i; b.len() + 1];
        for j in 1..=b.len() {
            let sub = prev[j - 1] + usize::from(a[i - 1] != b[j - 1]);
            cur[j] = sub.min(prev[j] + 1).min(cur[j - 1] + 1);
        }
        prev = cur;
    }
    1.0 - prev[b.len()] as f32 / a.len().max(b.len()) as f32
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn keys() {
        assert_eq!(exact_key("Scribe.exe", "menuitem", "Save &As..."), "scribe.exe\u{1f}L\u{1f}Save As");
        assert_eq!(normalize_src("text", "Don\u{2019}t  save"), "Don't save");
        assert_ne!(
            exact_key("a.exe", "button", "Close"),
            exact_key("a.exe", "header", "Close").replace("\u{1f}L\u{1f}", "\u{1f}T\u{1f}")
        );
    }

    #[test]
    fn templates_round_trip() {
        let (t, s) = template("3 new messages since 9:12 PM");
        assert_eq!(t, "⟦0⟧ new messages since ⟦1⟧ PM");
        let tj = template_ja("午後 9:12 以降の新着メッセージ 3 件", &s).unwrap();
        assert_eq!(tj, "午後 ⟦1⟧ 以降の新着メッセージ ⟦0⟧ 件");
        let (_, s2) = template("12 new messages since 10:05 PM");
        assert_eq!(fill(&tj, &s2).unwrap(), "午後 10:05 以降の新着メッセージ 12 件");
        let (t3, s3) = template("Downloading update 2.4.1 (45%) for x64, error 0x80070005, 1,234 files");
        assert_eq!(t3, "Downloading update ⟦0⟧ (⟦1⟧%) for x64, error ⟦2⟧, ⟦3⟧ files");
        assert_eq!(s3, vec!["2.4.1", "45", "0x80070005", "1,234"]);
        assert_eq!(template("{0} items, %1 left").0, "{0} items, %1 left");
        // ambiguous: the value appears twice in the translation -> do not template
        assert!(template_ja("1 件中 1 件", &["1".to_string()]).is_none());
    }

    #[test]
    fn ocr_skeleton_matches() {
        let a = skeleton("Inventory full! Drop an item to pick up the Iron Sword.");
        let b = skeleton("lnventory fuII! Drop an itern to pick up the lron Sword.");
        assert!(similarity(&a, &b) > 0.95, "{a} vs {b}");
        let c = skeleton("Inventory empty");
        assert!(similarity(&a, &c) < 0.6);
    }
}
