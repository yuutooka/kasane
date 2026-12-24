//! 判定器: 表示文（OCR を軸に突き合わせた文）と R1 の読みが違う語の区間ごとに、R1 の側へ替えるかを決める（設定
//! `choose_reading`。標準は切）。R1 の logits で測った尤度の差・辞書・字の形など 22 の特徴のロジスティック回帰。重みは
//! `choose.json`（R1 の版ごとに学習する。学習・検証・替えない決まりは docs/model-next-2026-12-23.md §3）。
use std::collections::HashMap;
use std::ops::Range;
use std::sync::OnceLock;
use unicode_normalization::{char::is_combining_mark, UnicodeNormalization};

/// R1 の字の数（空き ＋ ASCII 95 字 ＋ 〓）
pub const CLASSES: usize = 97;

#[derive(serde::Deserialize)]
struct Model {
    mu: Vec<f64>,
    sd: Vec<f64>,
    w: Vec<f64>,
    th: f64,
}

fn model() -> &'static Model {
    static M: OnceLock<Model> = OnceLock::new();
    M.get_or_init(|| serde_json::from_str(include_str!("choose.json")).expect("choose.json"))
}

/// R1 の 1 語: 文と、`Reading::text` の字の番号の範囲
pub struct Token {
    pub text: String,
    pub range: Range<usize>,
}

/// 替える区間: 表示文の語の範囲と、R1 の語の範囲、替えた後の語（英語の字だけ）
pub struct Swap {
    pub ours: Range<usize>,
    pub theirs: Range<usize>,
    pub words: Vec<String>,
}

pub fn tokens(text: &str) -> Vec<Token> {
    let chars: Vec<char> = text.chars().collect();
    let (mut out, mut i) = (Vec::new(), 0);
    while i < chars.len() {
        if chars[i].is_whitespace() {
            i += 1;
            continue;
        }
        let a = i;
        while i < chars.len() && !chars[i].is_whitespace() {
            i += 1;
        }
        out.push(Token { text: chars[a..i].iter().collect(), range: a..i });
    }
    out
}

fn fold(c: char) -> char {
    match c {
        '\u{2019}' | '\u{2018}' => '\'',
        '\u{201c}' | '\u{201d}' => '"',
        '\u{2013}' | '\u{2014}' => '-',
        '\u{2022}' => '*',
        '\u{b7}' | '\u{2026}' => '.',
        '\u{d7}' => 'x',
        c => c,
    }
}

/// 英数字だけ・小文字
fn an(s: &str) -> Vec<char> {
    s.nfkc()
        .map(|c| if c == '\u{d7}' { 'x' } else { c })
        .flat_map(char::to_lowercase)
        .filter(|c| c.is_alphanumeric())
        .collect()
}

fn key(w: &str) -> Vec<char> {
    let k = an(w);
    if k.is_empty() {
        w.chars().map(fold).collect()
    } else {
        k
    }
}

fn ascii(w: &str) -> String {
    w.chars().map(fold).filter(char::is_ascii).collect::<String>().trim().to_string()
}

fn lev(a: &[char], b: &[char]) -> usize {
    let mut p: Vec<usize> = (0..=b.len()).collect();
    for (i, x) in a.iter().enumerate() {
        let mut d = p[0];
        p[0] = i + 1;
        for (j, y) in b.iter().enumerate() {
            let n = (p[j + 1] + 1).min(p[j] + 1).min(d + usize::from(x != y));
            d = std::mem::replace(&mut p[j + 1], n);
        }
    }
    p[b.len()]
}

/// 違う区間（Python の difflib と同じ決まり: いちばん長い一致を取り、左右を繰り返す）
fn differ(a: &[Vec<char>], b: &[Vec<char>]) -> Vec<(Range<usize>, Range<usize>)> {
    fn longest(a: &[Vec<char>], b: &[Vec<char>], ra: Range<usize>, rb: Range<usize>) -> (usize, usize, usize) {
        let mut best = (ra.start, rb.start, 0);
        let mut run = vec![0usize; b.len() + 1];
        for i in ra.clone() {
            let mut now = vec![0usize; b.len() + 1];
            for j in rb.clone() {
                if a[i] == b[j] {
                    let k = if j > rb.start { run[j] } else { 0 } + 1;
                    now[j + 1] = k;
                    if k > best.2 {
                        best = (i + 1 - k, j + 1 - k, k);
                    }
                }
            }
            run = now;
        }
        best
    }
    let (mut todo, mut same) = (vec![(0..a.len(), 0..b.len())], Vec::new());
    while let Some((ra, rb)) = todo.pop() {
        let (i, j, k) = longest(a, b, ra.clone(), rb.clone());
        if k > 0 {
            same.push((i, j, k));
            todo.push((ra.start..i, rb.start..j));
            todo.push((i + k..ra.end, j + k..rb.end));
        }
    }
    same.sort_unstable();
    same.push((a.len(), b.len(), 0));
    let (mut i, mut j, mut out) = (0, 0, Vec::new());
    for (x, y, k) in same {
        if i < x || j < y {
            out.push((i..x, j..y));
        }
        (i, j) = (x + k, y + k);
    }
    out
}

/// アクセントなどの結合する印を除く（「é」→「e」）
fn unaccented(s: &str) -> String {
    s.nfkd().filter(|c| !is_combining_mark(*c)).collect()
}

fn codes(s: &str) -> Vec<usize> {
    let s = unaccented(&s.replace('\u{2026}', "...").chars().map(fold).collect::<String>());
    let s = s.split_whitespace().collect::<Vec<_>>().join(" ");
    s.chars().map(|c| if (' '..='~').contains(&c) { c as usize - 31 } else { CLASSES - 1 }).collect()
}

/// 時刻ごとの、字の重み exp(logit − その時刻の最大)。使う字の分だけ作る。行の中で Δ を取るので、和で割らなくてよい
/// （割る数は、どの文でも同じだけ効いて打ち消し合う）
struct Weights<'a> {
    logits: &'a [f32],
    top: Vec<f32>,
    cols: Vec<Option<Vec<f64>>>,
}

impl<'a> Weights<'a> {
    fn new(logits: &'a [f32]) -> Self {
        let top = logits.chunks_exact(CLASSES).map(|r| r.iter().copied().fold(f32::MIN, f32::max)).collect();
        Self { logits, top, cols: vec![None; CLASSES] }
    }

    fn need(&mut self, ids: &[usize]) {
        for &c in ids.iter().chain(&[0]) {
            if self.cols[c].is_none() {
                self.cols[c] = Some(
                    self.logits.chunks_exact(CLASSES).zip(&self.top).map(|(r, m)| (r[c] - m).exp() as f64).collect(),
                );
            }
        }
    }

    /// CTC の対数の重み（文どうしの差だけに意味がある）。重みのまま前へ進め、時刻ごとに最大で割る
    fn ctc(&mut self, ids: &[usize]) -> f64 {
        self.need(ids);
        let col = |c: usize| self.cols[c].as_deref().expect("need");
        let n = ids.len();
        let blank = col(0);
        let own: Vec<&[f64]> = ids.iter().map(|&c| col(c)).collect();
        // 2 つ前（前の字）から、間の空きを飛ばして来られるか。同じ字が続くときは飛べない
        let hop: Vec<f64> = (0..n).map(|k| f64::from(k > 0 && ids[k] != ids[k - 1])).collect();
        // b[k]: 字 k の前の空き、c[k + 1]: 字 k（c[0] は番兵）
        let (mut b, mut c) = (vec![0f64; n + 1], vec![0f64; n + 1]);
        let (mut nb, mut nc, mut row) = (b.clone(), c.clone(), vec![0f64; n]);
        let mut log = 0f64;
        for t in 0..self.top.len() {
            let w = blank[t];
            for (r, o) in row.iter_mut().zip(&own) {
                *r = o[t];
            }
            if t == 0 {
                b[0] = w;
                if n > 0 {
                    c[1] = row[0];
                }
            } else {
                let (b0, c0, c1) = (&b[..n], &c[..n], &c[1..=n]);
                let (out, hop, row) = (&mut nc[1..=n], &hop[..n], &row[..n]);
                for k in 0..n {
                    out[k] = (c1[k] + b0[k] + hop[k] * c0[k]) * row[k];
                }
                for ((o, b), c) in nb.iter_mut().zip(&b).zip(&c) {
                    *o = (b + c) * w;
                }
                std::mem::swap(&mut b, &mut nb);
                std::mem::swap(&mut c, &mut nc);
            }
            // 8 時刻ごとに見る（1 時刻で減るのは多くて e^-20 ほど）
            if t % 8 != 7 {
                continue;
            }
            let m = b.iter().chain(&c).copied().fold(0.0, f64::max);
            if m <= 0.0 {
                return f64::NEG_INFINITY;
            }
            // 小さくなりすぎたときだけ割る
            if m < 1e-100 {
                b.iter_mut().chain(&mut c).for_each(|v| *v /= m);
                log += m.ln();
            }
        }
        log + (b[n] + if n > 0 { c[n] } else { 0.0 }).ln()
    }
}

/// 語の前後の、英数字でない字を除く
fn core(w: &str) -> &str {
    w.trim_matches(|c: char| !c.is_ascii_alphanumeric())
}

/// 辞書にある語の割合
fn known(text: &str, cache: &mut HashMap<String, bool>) -> f64 {
    let v: Vec<&str> = text.split_whitespace().map(core).filter(|c| !c.is_empty()).collect();
    let mut one = |c: &str| {
        if c.chars().count() < 2 {
            return matches!(c, "a" | "A" | "i" | "I");
        }
        c.chars().all(|c| c.is_ascii_alphabetic() || c == '\'' || c == '-')
            && *cache.entry(c.to_string()).or_insert_with(|| crate::spell::known_as_is(c) == Some(true))
    };
    let n = v.iter().filter(|c| one(c)).count();
    if v.is_empty() {
        0.0
    } else {
        n as f64 / v.len() as f64
    }
}

/// (数字のある語があるか, 語が無いか)
fn shape(text: &str) -> (f64, f64) {
    let mut words = text.split_whitespace().filter(|w| !core(w).is_empty()).peekable();
    (f64::from(words.peek().is_none()), f64::from(words.any(|w| w.chars().any(|c| c.is_ascii_digit()))))
}

/// 整った数（英数字に挟まれていない、数字で始まる並び）
fn numbers(s: &str) -> Vec<String> {
    let c: Vec<char> = s.chars().collect();
    let (mut out, mut i) = (Vec::new(), 0);
    while i < c.len() {
        if !c[i].is_ascii_digit() || (i > 0 && c[i - 1].is_ascii_alphanumeric()) {
            i += 1;
            continue;
        }
        let mut j = i + 1;
        while j < c.len() && (c[j].is_ascii_digit() || ".,/:-".contains(c[j])) {
            j += 1;
        }
        while j > i && j < c.len() && (c[j].is_ascii_alphanumeric() || c[j] == '(') {
            j -= 1;
        }
        if j > i {
            out.push(c[i..j].iter().collect::<String>().trim_matches(|c| ".,/:-".contains(c)).to_string());
        }
        i = j.max(i + 1);
    }
    out
}

/// 表示文の整った数が、R1 の側で消えるか
fn loses_number(f: &str, r: &str) -> bool {
    let mut r = numbers(r);
    numbers(f).into_iter().any(|n| r.iter().position(|m| *m == n).map(|k| r.swap_remove(k)).is_none())
}

fn camel(s: &str) -> f64 {
    let c: Vec<char> = s.chars().collect();
    f64::from(c.windows(2).any(|w| w[0].is_ascii_lowercase() && w[1].is_ascii_uppercase()))
}

fn alike(k: &[char]) -> String {
    let m = |c: &char| match c {
        // 学習のときの表のまま（1 → i が正しい。学習し直すときに直す）
        '0' | '1' => 'o',
        'l' | '|' => 'i',
        '5' => 's',
        '8' => 'b',
        '6' => 'g',
        c => *c,
    };
    k.iter().map(m).collect::<String>().replace("rn", "m")
}

/// 表示文の語 `ours`（左から）と R1 の読みから、R1 の側へ替える区間を決める。
pub fn swaps(ours: &[&str], text: &str, conf: &[f32], logits: &[f32]) -> Vec<Swap> {
    let theirs = tokens(text);
    if ours.is_empty() || theirs.is_empty() || logits.is_empty() {
        return Vec::new();
    }
    let ops = differ(
        &ours.iter().map(|w| key(w)).collect::<Vec<_>>(),
        &theirs.iter().map(|w| key(&w.text)).collect::<Vec<_>>(),
    );
    if ops.is_empty() {
        return Vec::new();
    }
    let mut cache = HashMap::new();
    let line = ours.join(" ");
    let (af, ar) = (an(&line), an(text));
    let agree = 1.0 - lev(&ar, &af) as f64 / af.len().max(ar.len()).max(1) as f64;
    let log = |v: f32| (v.max(1e-4) as f64).ln();
    let sure = conf.iter().map(|&c| log(c)).sum::<f64>() / conf.len().max(1) as f64;
    let low = conf.iter().filter(|&&c| c < 0.6).count() as f64 / conf.len().max(1) as f64;
    let mut base: Option<(Weights, f64)> = None;
    let mut out = Vec::new();
    for (i, j) in ops {
        let words: Vec<String> = theirs[j.clone()].iter().map(|w| ascii(&w.text)).filter(|w| !w.is_empty()).collect();
        let (f, r) = (ours[i.clone()].join(" "), words.join(" "));
        let japanese = theirs[j.clone()].iter().any(|w| w.text.contains('\u{3013}'));
        let (kf, kr) = (an(&f), an(&r));
        // 記号だけの違い・R1 が日本語や模様としか読まない所・整った数が消える所は替えない
        if kr.is_empty() && (kf.is_empty() || japanese) || loses_number(&f, &r) {
            continue;
        }
        // アクセントだけの違いは替えない（R1 の字の表は ASCII だけで、「Unité」を「Unite」としか読めない）
        if kf != kr && an(&unaccented(&f)) == kr {
            continue;
        }
        // 英字 2 字未満の挿入（アイコンを読んだ「M+」）は入れない（穴埋めと同じ決まり）
        if i.is_empty() && r.chars().filter(|c| c.is_alphabetic()).count() < 2 && !r.chars().any(|c| c.is_ascii_digit())
        {
            continue;
        }
        let n = f.chars().count().max(r.chars().count()).max(1) as f64;
        let ((f3, f2), (r3, r2)) = (shape(&f), shape(&r));
        let c: Vec<f64> =
            theirs[j.clone()].iter().flat_map(|w| conf[w.range.clone()].iter().map(|&c| log(c))).collect();
        let m = model();
        let term = |k: usize, v: f64| (v - m.mu[k]) / m.sd[k] * m.w[k];
        let rest = m.w[m.mu.len()]
            + [
                (5, f2),
                (6, r2),
                (7, f3),
                (8, r3),
                (9, f64::from(f.chars().any(|c| c as u32 > 127))),
                (10, f64::from(japanese)),
                (11, lev(&kf, &kr) as f64 / kf.len().max(kr.len()).max(1) as f64),
                (12, camel(&r)),
                (13, camel(&f)),
                (14, f64::from(alike(&kf) == alike(&kr))),
                (15, sure),
                (16, low),
                (17, agree),
                (20, c.iter().copied().fold(0.0, f64::min)),
                (21, c.iter().sum::<f64>() / c.len().max(1) as f64),
            ]
            .iter()
            .map(|&(k, v)| term(k, v))
            .sum::<f64>();
        // 尤度の差と、辞書にある語の割合（表示文 f1・R1 r1）の分
        let gain = |d: f64| term(0, d.clamp(-5.0, 40.0) / 10.0) + term(1, (d / n).clamp(-2.0, 10.0) / 3.0);
        let words_of = |f1: f64, r1: f64| {
            term(2, f1) + term(3, r1) + term(4, f1 * r1) + term(18, (1.0 - f1) * r1) + term(19, f1 * (1.0 - r1))
        };
        // f1・r1 は 0〜1 で、式はそれぞれに 1 次なので、両端の 4 つが上下の限り
        let ends = [words_of(0.0, 0.0), words_of(0.0, 1.0), words_of(1.0, 0.0), words_of(1.0, 1.0)];
        let (lo, hi) = (ends.iter().copied().fold(f64::MAX, f64::min), ends.iter().copied().fold(f64::MIN, f64::max));
        let line_at = (m.th / (1.0 - m.th)).ln();
        // 尤度と辞書がどう出ても替えないなら、どちらも確かめない
        let most = gain(-1e3).max(gain(1e3)).max(gain(40.0)).max(gain(-5.0));
        if m.w[0] >= 0.0 && m.w[1] >= 0.0 && rest + most + hi < line_at {
            continue;
        }
        let (p, base) = base.get_or_insert_with(|| {
            let mut p = Weights::new(logits);
            let b = p.ctc(&codes(&line));
            (p, b)
        });
        let alt = [&ours[..i.start], &words.iter().map(String::as_str).collect::<Vec<_>>()[..], &ours[i.end..]]
            .concat()
            .join(" ");
        let a = p.ctc(&codes(&alt));
        let z = rest + gain(if a == f64::NEG_INFINITY { -5.0 } else { (a - *base).min(1e6) });
        // 辞書がどう出ても同じなら、辞書は引かない
        let take = if z + lo >= line_at {
            true
        } else if z + hi < line_at {
            false
        } else {
            z + words_of(known(&f, &mut cache), known(&r, &mut cache)) >= line_at
        };
        if take {
            out.push(Swap { ours: i, theirs: j, words });
        }
    }
    out
}

/// 試験: `text` の字が 1 つずつはっきり出る logits（字ごとに 3 時刻: 字・字・空き）
#[cfg(test)]
pub fn peaks(text: &str) -> Vec<f32> {
    let ids = codes(text);
    let mut out = vec![0f32; ids.len() * 3 * CLASSES];
    for (t, row) in out.chunks_exact_mut(CLASSES).enumerate() {
        row[if t % 3 == 2 { 0 } else { ids[t / 3] }] = 12.0;
    }
    out
}

#[cfg(test)]
mod tests {
    use super::*;

    /// 表示文 `ours` の行を R1 が `r1` とはっきり読んだとき、替えた後の行
    fn chosen(ours: &str, r1: &str) -> String {
        let mut words: Vec<&str> = ours.split(' ').collect();
        let swaps = swaps(&words, r1, &vec![0.99; r1.chars().count()], &peaks(r1));
        for s in swaps.iter().rev() {
            words.splice(s.ours.clone(), s.words.iter().map(String::as_str));
        }
        words.join(" ")
    }

    #[test]
    fn a_word_that_differs_only_in_its_accents_is_kept() {
        // R1 の字は ASCII だけで、アクセントのある字は読めない
        assert_eq!(chosen("The Unité screen", "The Unite screen"), "The Unité screen");
        assert_eq!(chosen("a señor and a café, too", "a senor and a cafe, too"), "a señor and a café, too");
        // アクセントのほかも違えば、判定器が決める
        assert_eq!(chosen("The Unlté screen", "The United screen"), "The United screen");
        assert_eq!(chosen("Opcn the door", "Open the door"), "Open the door");
    }

    #[test]
    fn differences_match_difflib() {
        let k = |s: &str| s.split(' ').map(key).collect::<Vec<_>>();
        assert_eq!(differ(&k("a b c d"), &k("a x c d e")), vec![(1..2, 1..2), (4..4, 4..5)]);
        assert_eq!(differ(&k("Win32 _ System ok"), &k("Win32_System ok")), vec![(0..3, 0..1)]);
        assert!(differ(&k("Same, text"), &k("same text.")).is_empty());
    }

    #[test]
    fn whole_numbers_are_kept() {
        assert!(loses_number("at 300 m", "at 30' m"));
        assert!(loses_number("1.7x 100", "1.7x /00"));
        assert!(!loses_number("I .7x", "1.7x"));
        assert!(!loses_number("GA1 Ox", "GA10x"));
        assert_eq!(numbers("(1590, 12a 3-4"), ["1590", "3-4"]);
    }

    #[test]
    fn likelihood_sums_the_paths() {
        // 2 時刻で「a」になる道は、a a・空 a・a 空 の 3 本。重みは最大の字を 1 とする
        let a = codes("a")[0];
        let mut l = vec![-50f32; 2 * CLASSES];
        for t in 0..2 {
            l[t * CLASSES] = 0.25f32.ln();
            l[t * CLASSES + a] = 0.75f32.ln();
        }
        let mut w = Weights::new(&l);
        let (x, y) = (w.ctc(&codes("a")), w.ctc(&[]));
        let want: f64 = (0.75 * 0.75 + 2.0 * 0.25 * 0.75) / (0.25 * 0.25);
        assert!((x - y - want.ln()).abs() < 1e-6, "{x} {y}");
        // 同じ字が続くには間の空きが要る（2 時刻では作れない）
        assert_eq!(w.ctc(&codes("aa")), f64::NEG_INFINITY);
    }
}
