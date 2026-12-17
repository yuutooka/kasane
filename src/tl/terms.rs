//! アプリの用語帳と、訳の中の名前をそろえる（設計 docs/design-context-translation-2026-11-19.md §3.1・§7）。
//!
//! - **用語帳**（`Glossary`）: アプリごとの「名前 → 訳」。強いエンジン（DeepL・Azure・Claude・local-quality など、翻訳メモリの
//!   質の段階 3 以上）が前に訳した文から掘る: 名前を含む文の訳に共通して出るかなの並びで、名前の音に近い物（Bruno → ブルーノ）。
//!   訳に英字のまま残っていれば「英語のまま」。強いエンジンの仕事を、軽いエンジンが受け継ぐ。
//! - **名前をそろえる**（`settle_names`）: 名前を知らない軽いエンジン（Marian・小さな LLM）は、同じ名前を文ごとに違う形にし
//!   （Constantine → コンスタンティン・コンスタンティヌス）、ときには別の語にする（2026-11-18: 町の Cursenday → 誕生日、
//!   Sandra → 砂丘）。訳したあとで、名前が英語のまま・音の近いかなになっていれば用語帳の訳に替え、別の語にされていれば
//!   名前を目印（X1…、`mark_names`）にして訳し直す（数の目印と同じ形: `jastyle::mask_numbers`）。
//!
//! はじめから目印にして訳させる形は、測ってやめた（§7）: 名前は正しくなるが、軽いモデルが目印を人と分からず、まわりの訳が
//! 崩れる（「誰がブルーノを連れ去った」→「ブルーノを脱いだのは誰だ」、「Officer Bruno」→「オフィサーブルーノ」）。
use std::collections::{HashMap, HashSet};
use std::ops::Range;

/// 文の中の名前 1 つと、用語帳の訳（英語のままの名前は、名前そのもの）。
#[derive(Clone, Debug, PartialEq)]
pub struct Term {
    pub en: String,
    pub ja: Option<String>,
}

/// アプリの用語帳。
#[derive(Default, Debug)]
pub struct Glossary {
    /// 名前 → 訳（英語のままの名前は、名前そのもの）
    map: HashMap<String, String>,
}

/// 掘るときの決まり: 名前を含む強い訳がこれだけあり、その割合以上の訳に同じかなが出るときだけ載せる。
const MIN_ROWS: usize = 2;
const MIN_SUPPORT: f32 = 0.6;
/// かなの並びの音が名前に近い度合いの下限（子音の骨組みの一致。`sounds_like`）。かなの子音は名前の子音より 1 つまで多くてよい
/// （「Claus」に「サンタクロース」、「Francisco」に「サンフランシスコ」を当てない: 前の語まで含んだ並び）
const MIN_SOUND: f32 = 0.6;
/// 1 つの名前について、1 文の中で替えるかなの並びの数の上限（替えるたびに数え直すので、止まらない場合の歯止め）
const MAX_SETTLE: usize = 16;
/// 用語帳の訳が訳にもうあるとき、残りの名前とみなすかなの並びの音の近さの下限（ふつうの語を名前にしない）
const MIN_SOUND_SURE: f32 = 0.8;
/// 名前とみなせるかなの並びが 2 つ以上あるとき、いちばん近い並びに要る差（僅差なら、どれが名前か決めない）
const MIN_SOUND_GAP: f32 = 0.2;

impl Glossary {
    pub fn len(&self) -> usize {
        self.map.len()
    }

    pub fn get(&self, en: &str) -> Option<&str> {
        self.map.get(en).map(String::as_str)
    }

    /// 載っている語と訳（名前の順。測る用）。
    #[cfg(test)]
    pub fn entries(&self) -> Vec<(&str, &str)> {
        let mut v: Vec<(&str, &str)> = self.map.iter().map(|(k, v)| (k.as_str(), v.as_str())).collect();
        v.sort();
        v
    }

    /// 強いエンジンの訳（原文, 訳）から掘る。
    pub fn mine(rows: &[(String, String)]) -> Self {
        // 名前 → それを含む行の番号
        let mut rows_of: HashMap<String, Vec<usize>> = HashMap::new();
        // かなの並び（と「・」で分けた部分）→ それを含む行の数（どの名前の行でもない分を引くため）
        let mut kana_rows: HashMap<String, usize> = HashMap::new();
        let mut kana_of: Vec<HashSet<String>> = Vec::with_capacity(rows.len());
        for (i, (src, ja)) in rows.iter().enumerate() {
            let mut seen = HashSet::new();
            for w in words(src) {
                let core = name_core(w);
                if seen.insert(core) && name_candidate(core) {
                    rows_of.entry(core.to_string()).or_default().push(i);
                }
            }
            let kana: HashSet<String> = kana_runs(ja).into_iter().map(|(_, k)| k.to_string()).collect();
            for k in &kana {
                *kana_rows.entry(k.clone()).or_default() += 1;
            }
            kana_of.push(kana);
        }
        let total = rows.len().max(1) as f32;
        let mut map = HashMap::new();
        for (name, idx) in rows_of {
            if idx.len() < MIN_ROWS {
                continue;
            }
            let n = idx.len() as f32;
            // 訳に英字のまま残っている
            let kept = idx.iter().filter(|&&i| word_at(&rows[i].1, &name).is_some()).count() as f32;
            if kept / n >= MIN_SUPPORT {
                map.insert(name.clone(), name);
                continue;
            }
            let mut count: HashMap<&str, usize> = HashMap::new();
            for &i in &idx {
                for k in &kana_of[i] {
                    *count.entry(k.as_str()).or_default() += 1;
                }
            }
            let best = count
                .into_iter()
                .filter_map(|(k, c)| {
                    let support = c as f32 / n;
                    // ほかの行（この名前を含まない行）にもよく出るかな（「アイテム」など）は名前の訳ではない
                    let elsewhere = (kana_rows[k] - c) as f32 / (total - n).max(1.0);
                    let sound = sounds_like(&name, k);
                    (support >= MIN_SUPPORT && sound >= MIN_SOUND && fits(&name, k) && elsewhere < 0.05)
                        .then_some((k, support, sound))
                })
                .max_by(|a, b| (a.1 + a.2).total_cmp(&(b.1 + b.2)).then_with(|| b.0.len().cmp(&a.0.len())));
            if let Some((k, _, _)) = best {
                map.insert(name, k.to_string());
            }
        }
        Self { map }
    }
}

/// 文 `text` の中の、用語帳にある名前（同じ名前は 1 つ）。
pub fn terms_in(text: &str, glossary: &Glossary) -> Vec<Term> {
    let mut out: Vec<Term> = Vec::new();
    for w in words(text) {
        let core = name_core(w);
        if out.iter().any(|t| t.en == core) || !name_shape(core) {
            continue;
        }
        if let Some(ja) = glossary.get(core) {
            out.push(Term { en: core.to_string(), ja: Some(ja.to_string()) });
        }
    }
    out
}

/// `terms` のうち、文 `text` に出る物。
pub fn present(text: &str, terms: &[Term]) -> Vec<Term> {
    let here: HashSet<&str> = words(text).map(name_core).collect();
    terms.iter().filter(|t| here.contains(t.en.as_str())).cloned().collect()
}

/// 原文 `src` の目印なしの訳 `ja` の中の名前を、用語帳の訳にそろえる。名前ごとに、原文に出る数だけ訳に用語帳の訳がそろって
/// いれば何もしない。足りない分だけ、英語のまま残った所、次に音の近いかなの並び（コンスタンティヌス・ヒルド）を替える
/// （バラムが来た。バラームもいた → 2 つともバラム。ブルーノと Bruno → 2 つともブルーノ）。かなの並びは、名前と決めた並びと
/// 同じ並びを全部替える（軽いモデルは句を 2 度訳すことがある: 原文に 1 つの名前が バラーム … バラーム → バラム … バラム）。
///
/// 替えない並び: ほかの名前の訳。用語帳のほかの名前のほうが近い・同じくらい近い並び。原文にある用語帳に無い名前（文の頭で
/// ない大文字の語）と音が 6 割以上近い並び（Bruno met Brown の ブラウン）。名前とみなせる並びが 2 つ以上あって差が
/// `MIN_SOUND_GAP` より小さいとき（どれが名前か決められない）。用語帳の訳がもう 1 つでもあれば、音がとても近い並びだけ
/// （`MIN_SOUND_SURE`。音が 6 割近いだけのふつうの語まで名前にしない: カルト → エックリー、ブローチ → ブルーノ）。
///
/// 名前が用語帳の訳にも英語にも、替えられる並びにもならなかった（名前を落とした・別の語にした: Sandra → 砂丘。決められない
/// 並びだけがある）なら None（目印にして訳し直す）。英語のままにする名前（訳が名前そのもの）は見ない。
pub fn settle_names(src: &str, ja: &str, terms: &[Term]) -> Option<String> {
    let mut out = ja.to_string();
    let renderings: Vec<&str> = terms.iter().filter_map(|t| t.ja.as_deref()).collect();
    // 原文の語（名前ごとの数を数える）と、文の頭でない大文字の語（用語帳に無い名前も）
    let src_words: Vec<&str> = words(src).map(name_core).collect();
    let proper: Vec<&str> = proper_names(src).into_iter().filter(|w| !terms.iter().any(|o| o.en == *w)).collect();
    for t in terms {
        let Some(r) = t.ja.as_deref().filter(|r| *r != t.en) else { continue };
        let want = src_words.iter().filter(|w| **w == t.en).count().max(1);
        let mut have = out.matches(r).count();
        while have < want {
            let Some(at) = word_at(&out, &t.en) else { break };
            out = splice(&out, at..at + t.en.len(), r);
            have += 1;
        }
        if have < want {
            let floor = if have > 0 { MIN_SOUND_SURE } else { MIN_SOUND };
            // 候補の並び（同じ並びは 1 つに）と音の近さ
            let mut near: Vec<(String, f32)> = Vec::new();
            for (_, k) in kana_runs(&out) {
                if k == r || renderings.contains(&k) || !fits(&t.en, k) || near.iter().any(|(n, _)| n == k) {
                    continue;
                }
                let s = sounds_like(&t.en, k);
                let other_term = terms.iter().any(|o| o.en != t.en && sounds_like(&o.en, k) >= s);
                let other_name = proper.iter().any(|o| *o != t.en && sounds_like(o, k) >= MIN_SOUND);
                if s >= floor && !other_term && !other_name {
                    near.push((k.to_string(), s));
                }
            }
            near.sort_by(|a, b| b.1.total_cmp(&a.1));
            let sure = match near.as_slice() {
                [(k, _)] => Some(k.clone()),
                [(k, s1), (_, s2), ..] if s1 - s2 >= MIN_SOUND_GAP => Some(k.clone()),
                _ => None,
            };
            if let Some(k) = sure {
                // 同じ並びを全部（替えるたびに位置がずれるので、1 つずつ探し直す。替えた所は用語帳の訳なので次は選ばれない）
                for _ in 0..MAX_SETTLE {
                    let Some((at, _)) = kana_runs(&out).into_iter().find(|(_, run)| *run == k) else { break };
                    out = splice(&out, at..at + k.len(), r);
                    have += 1;
                }
            }
        }
        if have == 0 {
            return None;
        }
    }
    Some(out)
}

/// 名前を目印にした文と、目印を戻す物。
#[derive(Clone, Debug)]
pub struct Marked {
    pub text: String,
    mark: char,
    /// 目印の番号 - 1 → 戻す語
    fill: Vec<String>,
}

impl Marked {
    /// 訳の目印（全角も）を名前の訳に戻す（和文どうしの間の空白は詰める）。目印が 1 つでも欠けた・余った訳は None。
    pub fn restore(&self, ja: &str) -> Option<String> {
        let full = char::from_u32(self.mark as u32 + 0xfee0).unwrap_or(self.mark);
        let digit = |c: char| match c {
            '0'..='9' => Some(c as usize - '0' as usize),
            '\u{ff10}'..='\u{ff19}' => Some(c as usize - 0xff10),
            _ => None,
        };
        let cs: Vec<(usize, char)> = ja.char_indices().collect();
        let mut found: Vec<(Range<usize>, usize)> = Vec::new();
        let mut i = 0;
        while i < cs.len() {
            let (at, c) = cs[i];
            if (c == self.mark || c == full) && cs.get(i + 1).and_then(|&(_, d)| digit(d)).is_some() {
                let (mut j, mut n) = (i + 1, 0usize);
                while let Some(d) = cs.get(j).and_then(|&(_, d)| digit(d)) {
                    n = n * 10 + d;
                    j += 1;
                }
                if n == 0 || n > self.fill.len() {
                    return None;
                }
                found.push((at..cs.get(j).map_or(ja.len(), |&(e, _)| e), n));
                i = j;
                continue;
            }
            i += 1;
        }
        let mut seen = vec![0usize; self.fill.len()];
        for (_, n) in &found {
            seen[n - 1] += 1;
        }
        if seen.iter().any(|&c| c != 1) {
            return None;
        }
        let mut out = ja.to_string();
        for (r, n) in found.into_iter().rev() {
            out = splice(&out, r, &self.fill[n - 1]);
        }
        Some(out)
    }
}

/// 文の中の名前（`terms` の英語）を、1 つずつ目印（X1・X2…。文に同じ形があれば Z・Q）に置き換える。所有の 's は残す
/// （Bruno's case → X1's case）。名前が無ければ None。
pub fn mark_names(text: &str, terms: &[Term]) -> Option<Marked> {
    let chars: Vec<char> = text.chars().collect();
    let taken = |m: char| chars.windows(2).any(|w| w[0] == m && w[1].is_ascii_digit());
    let mark = ['X', 'Z', 'Q'].into_iter().find(|m| !taken(*m))?;
    let is_word = |c: char| c.is_ascii_alphabetic() || matches!(c, '\'' | '\u{2019}' | '-');
    let (mut out, mut fill) = (String::new(), Vec::new());
    let mut i = 0;
    while i < chars.len() {
        if !is_word(chars[i]) {
            out.push(chars[i]);
            i += 1;
            continue;
        }
        let start = i;
        while i < chars.len() && is_word(chars[i]) {
            i += 1;
        }
        let w: String = chars[start..i].iter().collect();
        let core = name_core(&w);
        match terms.iter().find(|t| t.en == core).filter(|_| !core.is_empty()) {
            Some(t) => {
                // 芯の前後（引用符・ハイフン・'s）はそのまま
                let at = w.find(core).unwrap_or(0);
                fill.push(t.ja.clone().unwrap_or_else(|| t.en.clone()));
                out.push_str(&w[..at]);
                out.push(mark);
                out.push_str(&fill.len().to_string());
                out.push_str(&w[at + core.len()..]);
            }
            None => out.push_str(&w),
        }
    }
    (!fill.is_empty()).then_some(Marked { text: out, mark, fill })
}

/// 文の英字の語（英字・アポストロフィ・ハイフンの並び）。
fn words(text: &str) -> impl Iterator<Item = &str> {
    text.split(|c: char| !(c.is_ascii_alphabetic() || matches!(c, '\'' | '\u{2019}' | '-')))
        .filter(|w| w.chars().any(|c| c.is_ascii_alphabetic()))
}

/// 語から名前の芯を取り出す: 前後の記号と、終わりの所有の 's（Bruno's → Bruno）を外す。
fn name_core(w: &str) -> &str {
    let w = w.trim_matches(|c: char| !c.is_ascii_alphabetic());
    w.strip_suffix("'s").or_else(|| w.strip_suffix("\u{2019}s")).unwrap_or(w)
}

/// 名前の形をしているか: 大文字で始まる 3 字以上の英字（全部大文字は略語なので除く。I'm・I'll は名前でない）。
fn name_shape(w: &str) -> bool {
    w.chars().filter(|c| c.is_ascii_alphabetic()).count() >= 3
        && w.chars().next().is_some_and(|c| c.is_ascii_uppercase())
        && w.chars().any(|c| c.is_ascii_lowercase())
        && w.chars().all(|c| c.is_ascii_alphabetic() || matches!(c, '\'' | '-'))
        && !w.starts_with("I'")
}

/// 原文の、文の頭でない名前の形の語（Bruno met Brown → Brown も。文の頭の語は名前か分からないので入れない: Bring Bruno）。
fn proper_names(src: &str) -> Vec<&str> {
    let mut out = Vec::new();
    let mut start = true;
    for tok in src.split_whitespace() {
        for w in words(tok) {
            let core = name_core(w);
            if !start && name_shape(core) {
                out.push(core);
            }
            start = false;
        }
        if tok.ends_with(['.', '!', '?', ':', '"', '\u{201c}', '\u{2026}', '\u{2022}']) {
            start = true;
        }
    }
    out
}

/// 用語帳を掘るときの名前の候補: 名前の形で、小文字にすると辞書に無い（固有名詞。辞書が知っている London・Simon も入る）。
fn name_candidate(w: &str) -> bool {
    name_shape(w) && crate::spell::known(&w.to_lowercase()) == Some(false)
}

/// 文のかなの並び（位置と、並びそのもの・「・」で分けた部分。1 字だけの物は除く）。
fn kana_runs(ja: &str) -> Vec<(usize, &str)> {
    let kata = |c: char| matches!(c, '\u{30a1}'..='\u{30fa}' | 'ー' | '・');
    let mut out = Vec::new();
    let mut push = |start: usize, end: usize| {
        let run = &ja[start..end];
        let lead = run.len() - run.trim_start_matches('・').len();
        let run = run.trim_matches('・');
        if run.chars().count() < 2 {
            return;
        }
        let base = start + lead;
        out.push((base, run));
        if run.contains('・') {
            let mut at = base;
            for part in run.split('・') {
                if part.chars().count() >= 2 {
                    out.push((at, part));
                }
                at += part.len() + '・'.len_utf8();
            }
        }
    };
    let mut start = None;
    for (i, c) in ja.char_indices() {
        match (kata(c), start) {
            (true, None) => start = Some(i),
            (false, Some(s)) => {
                push(s, i);
                start = None;
            }
            _ => {}
        }
    }
    if let Some(s) = start {
        push(s, ja.len());
    }
    out
}

/// 訳の中の英字の語 `w` の位置（語の境目で。最初の物）。
fn word_at(ja: &str, w: &str) -> Option<usize> {
    ja.match_indices(w).map(|(i, _)| i).find(|&i| {
        let before = ja[..i].chars().last();
        let after = ja[i + w.len()..].chars().next();
        !before.is_some_and(|c| c.is_ascii_alphabetic()) && !after.is_some_and(|c| c.is_ascii_alphabetic())
    })
}

/// `s` の `r` を `rep` に替える。替える物が和文で始まる（終わる）なら、前（後ろ）の和文との間の空白 1 つを詰める
/// （軽いモデルは目印・英字の前後に空白を置く:「まで X1 の」→「までナンシーの」）。
fn splice(s: &str, r: Range<usize>, rep: &str) -> String {
    let ja = |c: char| c >= '\u{3000}';
    let (mut before, mut after) = (&s[..r.start], &s[r.end..]);
    if rep.chars().next().is_some_and(ja) && before.ends_with(' ') {
        let b = &before[..before.len() - 1];
        if b.chars().last().is_none_or(ja) {
            before = b;
        }
    }
    if rep.chars().last().is_some_and(ja) && after.starts_with(' ') {
        let a = &after[1..];
        if a.chars().next().is_none_or(ja) {
            after = a;
        }
    }
    format!("{before}{rep}{after}")
}

/// かなの並び `kana` が、名前 `en` の訳として長さが合うか（子音が名前より 1 つまで多い）。
fn fits(en: &str, kana: &str) -> bool {
    kana_skeleton(kana).len() <= en_skeleton(en).len() + 1
}

/// 英語の名前とかなの並びの音の近さ（0〜1）: どちらも子音の骨組み（k・s・t・n…）にして、編集距離で比べる。
/// 「Simon」と「サイモン」は s m n どうしで 1.0。かなの「ン」は n、長音・小さいかな・母音は数えない。
pub fn sounds_like(en: &str, kana: &str) -> f32 {
    let a = en_skeleton(en);
    let b = kana_skeleton(kana);
    if a.is_empty() || b.is_empty() {
        return 0.0;
    }
    let d = levenshtein(&a, &b) as f32;
    1.0 - d / a.len().max(b.len()) as f32
}

fn en_skeleton(en: &str) -> Vec<char> {
    let s: Vec<char> = en.to_lowercase().chars().filter(|c| c.is_ascii_alphabetic()).collect();
    let mut out: Vec<char> = Vec::new();
    let mut i = 0;
    while i < s.len() {
        let next = s.get(i + 1).copied();
        let (c, step) = match (s[i], next) {
            ('c', Some('h')) | ('t', Some('h')) | ('s', Some('h')) | ('p', Some('h')) | ('g', Some('h')) => (
                match s[i] {
                    'c' => 't',
                    'p' => 'f',
                    'g' => '-',
                    _ => 's',
                },
                2,
            ),
            ('c', Some('k')) => ('k', 2),
            ('c', Some('e' | 'i' | 'y')) => ('s', 1),
            ('c' | 'k' | 'q', _) => ('k', 1),
            ('g', Some('e' | 'i' | 'y')) => ('z', 1),
            ('j' | 'z', _) => ('z', 1),
            ('l' | 'r', _) => ('r', 1),
            ('v' | 'b', _) => ('b', 1),
            ('x', _) => {
                out.push('k');
                ('s', 1)
            }
            ('y', _) if i > 0 => ('-', 1),
            (c, _) if "aeiou".contains(c) => ('-', 1),
            (c, _) => (c, 1),
        };
        if c != '-' && out.last() != Some(&c) {
            out.push(c);
        }
        i += step;
    }
    out
}

fn kana_skeleton(kana: &str) -> Vec<char> {
    let mut out: Vec<char> = Vec::new();
    for c in kana.chars() {
        let k = match c {
            'カ' | 'キ' | 'ク' | 'ケ' | 'コ' => 'k',
            'ガ' | 'ギ' | 'グ' | 'ゲ' | 'ゴ' => 'g',
            'サ' | 'シ' | 'ス' | 'セ' | 'ソ' => 's',
            'ザ' | 'ジ' | 'ズ' | 'ゼ' | 'ゾ' | 'ヂ' | 'ヅ' => 'z',
            'タ' | 'テ' | 'ト' | 'チ' | 'ツ' => 't',
            'ダ' | 'デ' | 'ド' => 'd',
            'ナ' | 'ニ' | 'ヌ' | 'ネ' | 'ノ' | 'ン' => 'n',
            'ハ' | 'ヒ' | 'ヘ' | 'ホ' => 'h',
            'フ' => 'f',
            'バ' | 'ビ' | 'ブ' | 'ベ' | 'ボ' | 'ヴ' => 'b',
            'パ' | 'ピ' | 'プ' | 'ペ' | 'ポ' => 'p',
            'マ' | 'ミ' | 'ム' | 'メ' | 'モ' => 'm',
            'ヤ' | 'ユ' | 'ヨ' => 'y',
            'ラ' | 'リ' | 'ル' | 'レ' | 'ロ' => 'r',
            'ワ' | 'ウ' if out.is_empty() => 'w',
            _ => '-',
        };
        if k != '-' && out.last() != Some(&k) {
            out.push(k);
        }
    }
    out
}

fn levenshtein(a: &[char], b: &[char]) -> usize {
    let mut prev: Vec<usize> = (0..=b.len()).collect();
    for (i, ca) in a.iter().enumerate() {
        let mut cur = vec![i + 1; b.len() + 1];
        for (j, cb) in b.iter().enumerate() {
            cur[j + 1] = (prev[j] + usize::from(ca != cb)).min(prev[j + 1] + 1).min(cur[j] + 1);
        }
        prev = cur;
    }
    prev[b.len()]
}

#[cfg(test)]
mod tests {
    use super::*;

    fn dictionary() -> bool {
        crate::spell::known("church").is_some()
    }

    fn t(en: &str, ja: &str) -> Term {
        Term { en: en.into(), ja: Some(ja.into()) }
    }

    #[test]
    fn names_sound_like_their_katakana() {
        assert!(sounds_like("Simon", "サイモン") > 0.9);
        assert!(sounds_like("Bruno", "ブルーノ") > 0.9);
        assert!(sounds_like("Constantine", "コンスタンティン") > 0.8);
        assert!(sounds_like("Constantine", "コンスタンティヌス") >= MIN_SOUND);
        assert!(sounds_like("Creasey", "クリーシー") > 0.6);
        assert!(sounds_like("Rebecca", "クリーシー") < 0.5);
        assert!(sounds_like("Cursenday", "タンジョウビ") < 0.5);
        assert!(!fits("Claus", "サンタクロース") && fits("Claus", "クロース"));
    }

    #[test]
    fn names_are_settled_after_translating() {
        let terms = [t("Constantine", "コンスタンティン"), t("Hilde", "ヒルデ"), t("Bruno", "ブルーノ")];
        // ゆれたかな・英語のままの名前は、用語帳の訳に替える
        assert_eq!(
            settle_names("But what about Constantine?", "でも、コンスタンティヌスはどうでしょう?", &terms[..1])
                .as_deref(),
            Some("でも、コンスタンティンはどうでしょう?")
        );
        assert_eq!(
            settle_names("I'm Kirell. This one's Hilde.", "私はキレルです。これはヒルドです", &terms[1..2]).as_deref(),
            Some("私はキレルです。これはヒルデです")
        );
        assert_eq!(
            settle_names(
                "Until it is solved, Bruno is not safe.",
                "解決するまで Bruno の安全は保証できません。",
                &terms[2..]
            )
            .as_deref(),
            Some("解決するまでブルーノの安全は保証できません。")
        );
        // 用語帳の訳がそのままあれば何もしない
        assert_eq!(settle_names("Officer Bruno", "ブルーノ巡査", &terms[2..]).as_deref(), Some("ブルーノ巡査"));
        // 名前と決めた並びは全部替える（軽いモデルが句を 2 度訳して、原文に 1 つの名前が 2 つになっても表記を割らない）
        let balaam = [t("Balaam", "バラム")];
        assert_eq!(
            settle_names(
                "Good. I can keep Balaam hooked if I just say the right things.",
                "その調子じゃバラームを釣り上げられるぞ これでいいと言えば　バラームも",
                &balaam
            )
            .as_deref(),
            Some("その調子じゃバラムを釣り上げられるぞ これでいいと言えば　バラムも")
        );
        assert_eq!(
            settle_names("He seems to be the ton Balaam met.", "トン・バラーム … バラーム", &balaam).as_deref(),
            Some("トン・バラム … バラム")
        );
        // 用語帳の訳があれば、音が少し近いだけのほかの語（カルト・ブローチ）は替えない
        let eckley = [t("Eckley", "エックリー")];
        let src = "developed it into a cult. The cult, led by Henry Eckley";
        assert_eq!(
            settle_names(src, "それをカルトに発展させた。ヘンリー・エックリー", &eckley).as_deref(),
            Some("それをカルトに発展させた。ヘンリー・エックリー")
        );
        assert_eq!(
            settle_names("Did Bruno give you this brooch?", "ブルーノがこのブローチをあげたの?", &terms[2..])
                .as_deref(),
            Some("ブルーノがこのブローチをあげたの?")
        );
        // ほかの名前の訳・ほかの名前のほうが近い並びは替えない
        // （Harlan と ハロード は音が 6 割以上近いが、Harold のほうが近い）
        let two = [t("Harlan", "ハーラン"), t("Harold", "ハロルド")];
        assert_eq!(
            settle_names("Harlan and Harold", "ハーランとハロード", &two).as_deref(),
            Some("ハーランとハロルド")
        );
        assert_eq!(
            settle_names("Harlan and Harold", "ハーレンとハロルド", &two).as_deref(),
            Some("ハーランとハロルド")
        );
        // 名前を別の語にした（落とした）訳は None（目印で訳し直す）
        assert_eq!(settle_names("Who took Constantine away?", "ブルーノを脱いだのは誰だ", &terms[..1]), None);
        // 英語のままにする名前は見ない
        assert_eq!(settle_names("Olli waves.", "手を振る", &[t("Olli", "Olli")]).as_deref(), Some("手を振る"));
    }

    #[test]
    fn names_unknown_to_the_glossary_and_close_calls_are_left_alone() {
        let bruno = [t("Bruno", "ブルーノ")];
        // 原文の用語帳に無い名前（Brown）の訳になりうる並びは替えない。どれが Bruno か決められなければ、目印で訳し直す
        assert_eq!(settle_names("Bruno met Brown.", "ブルノはブラウンに会った。", &bruno), None);
        assert_eq!(settle_names("Bruno met Brown.", "彼はブラウンに会った。", &bruno), None);
        // 文の頭の大文字の語（Bring）は名前と見ない
        assert_eq!(
            settle_names("Bring Bruno here.", "ブルノをここに連れてきて。", &bruno).as_deref(),
            Some("ブルーノをここに連れてきて。")
        );
        // 音の近い並びが 2 つあって僅差なら、どちらも替えない
        let lucas = [t("Lucas", "ルーカス")];
        assert_eq!(settle_names("Where is Lucas?", "ルークスとルカスはどこ?", &lucas), None);
    }

    #[test]
    fn a_name_partly_settled_is_settled_everywhere() {
        let balaam = [t("Balaam", "バラム")];
        assert_eq!(
            settle_names("Balaam came. Balaam was there too.", "バラムが来た。バラームもいた。", &balaam).as_deref(),
            Some("バラムが来た。バラムもいた。")
        );
        let bruno = [t("Bruno", "ブルーノ")];
        assert_eq!(
            settle_names("Bruno and Bruno's dog", "ブルーノと Bruno の犬", &bruno).as_deref(),
            Some("ブルーノとブルーノの犬")
        );
        // 用語帳の訳がもうあれば、音がとても近い並びだけ（ブローチは名前にしない）
        assert_eq!(
            settle_names("Bruno gave Bruno's brooch away.", "ブルーノはブローチをあげた", &bruno).as_deref(),
            Some("ブルーノはブローチをあげた")
        );
        // 原文に 1 つなら、もう 1 つの英字（訳に添えた原文）は替えない
        assert_eq!(
            settle_names("Astro Hospital", "アストロ病院(Astro)", &[t("Astro", "アストロ")]).as_deref(),
            Some("アストロ病院(Astro)")
        );
    }

    #[test]
    fn names_are_marked_and_restored() {
        let terms = vec![t("Bruno", "ブルーノ"), t("Olli", "Olli")];
        let m = mark_names("Oi, kiddo. You're here 'bout Bruno's case with Olli, right? Bruno said so.", &terms)
            .expect("names");
        assert_eq!(m.text, "Oi, kiddo. You're here 'bout X1's case with X2, right? X3 said so.");
        assert_eq!(
            m.restore("おい、坊や。X2 と X1 の件で来たんだろ？ Ｘ３ がそう言ってた。").as_deref(),
            Some("おい、坊や。Olli とブルーノの件で来たんだろ？ブルーノがそう言ってた。")
        );
        // 目印が欠けた・余った訳は戻さない
        assert_eq!(m.restore("おい、坊や。誕生日の件で来たんだろ？"), None);
        assert_eq!(m.restore("X1 X1 X2 X3"), None);
        // 文に X1 の形があれば別の字
        let m = mark_names("Model X1 meets Bruno", &terms).unwrap();
        assert_eq!(m.text, "Model X1 meets Z1");
        assert!(mark_names("No names here", &terms).is_none());
        assert_eq!(present("Bruno's friend and Simon", &terms), [t("Bruno", "ブルーノ")]);
    }

}
