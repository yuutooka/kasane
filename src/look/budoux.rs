//! BudouX (v0.9 model) phrase segmentation for Japanese — a port of budoux/parser.py.
//! The model is the 20 KB `ja.json` shipped with BudouX (Apache-2.0), embedded at build time.
use std::collections::HashMap;
use std::sync::OnceLock;

struct Model {
    // feature name (UW1..TW4) -> key -> score
    f: HashMap<String, HashMap<String, i32>>,
    base: i32,
}

fn model() -> &'static Model {
    static M: OnceLock<Model> = OnceLock::new();
    M.get_or_init(|| {
        let f: HashMap<String, HashMap<String, i32>> =
            serde_json::from_str(include_str!("budoux_ja.json")).expect("budoux model");
        let total: i64 = f.values().flat_map(|m| m.values()).map(|&v| v as i64).sum();
        Model { f, base: (-total / 2) as i32 }
    })
}

/// Indices (in chars) where a new phrase starts, excluding 0.
pub fn boundaries(s: &[char]) -> Vec<usize> {
    let m = model();
    let g = |name: &str, a: usize, b: usize| -> i32 {
        let key: String = s[a..b].iter().collect();
        m.f.get(name).and_then(|t| t.get(&key)).copied().unwrap_or(0)
    };
    let n = s.len();
    let mut out = Vec::new();
    for i in 1..n {
        let mut sc = m.base;
        if i > 2 {
            sc += g("UW1", i - 3, i - 2);
        }
        if i > 1 {
            sc += g("UW2", i - 2, i - 1);
        }
        sc += g("UW3", i - 1, i);
        sc += g("UW4", i, i + 1);
        if i + 1 < n {
            sc += g("UW5", i + 1, i + 2);
        }
        if i + 2 < n {
            sc += g("UW6", i + 2, i + 3);
        }
        if i > 1 {
            sc += g("BW1", i - 2, i);
        }
        sc += g("BW2", i - 1, i + 1);
        if i + 1 < n {
            sc += g("BW3", i, i + 2);
        }
        if i > 2 {
            sc += g("TW1", i - 3, i);
        }
        if i > 1 {
            sc += g("TW2", i - 2, i + 1);
        }
        if i + 1 < n {
            sc += g("TW3", i - 1, i + 2);
        }
        if i + 2 < n {
            sc += g("TW4", i, i + 3);
        }
        if sc > 0 {
            out.push(i);
        }
    }
    out
}

pub fn phrases(text: &str) -> Vec<String> {
    let s: Vec<char> = text.chars().collect();
    let mut out = Vec::new();
    let mut last = 0;
    for b in boundaries(&s).into_iter().chain(std::iter::once(s.len())) {
        out.push(s[last..b].iter().collect());
        last = b;
    }
    out
}
