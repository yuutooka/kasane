//! Deterministic Japanese house style applied to every translation before it is painted and stored.
//! House `Ms` = Microsoft Japanese style (desktop apps, developer tools); `Jtf` = JTF style (web, games, chat).

use super::tmkey::is_label;

#[derive(Clone, Copy, PartialEq, Debug)]
pub enum House {
    Ms,
    Jtf,
}

pub fn house_for(kind: &str) -> House {
    match kind {
        "desktop" | "devtool" => House::Ms,
        _ => House::Jtf,
    }
}

fn is_ja(c: char) -> bool {
    matches!(c, '\u{3040}'..='\u{30ff}' | '\u{3400}'..='\u{4dbf}' | '\u{4e00}'..='\u{9fff}' | '\u{f900}'..='\u{faff}' | '々' | '〆')
}
fn is_kata(c: char) -> bool {
    matches!(c, '\u{30a0}'..='\u{30ff}')
}
fn is_alnum(c: char) -> bool {
    c.is_ascii_alphanumeric()
}

/// -er/-or/-ar loanwords where both MS and JTF write the long vowel (high-confidence subset; MS exceptions such as
/// プロセッサ, コンパイラ, コネクタ are deliberately absent).
const LONG: &[&str] = &[
    "コンピュータ",
    "ユーザ",
    "フォルダ",
    "サーバ",
    "プリンタ",
    "ブラウザ",
    "エディタ",
    "パラメータ",
    "モニタ",
    "ドライバ",
    "フィルタ",
    "アダプタ",
    "マネージャ",
    "プレーヤ",
    "ヘッダ",
    "フッタ",
    "レイヤ",
    "コントローラ",
    "センサ",
    "スキャナ",
    "ポインタ",
    "カウンタ",
    "インストーラ",
    "ビューア",
    "ジェネレータ",
    "シミュレータ",
    "コンバータ",
    "インジケータ",
    "セレクタ",
];

fn add_long_vowels(s: &str) -> String {
    let cs: Vec<char> = s.chars().collect();
    let mut out = String::with_capacity(s.len() + 8);
    let mut i = 0;
    'outer: while i < cs.len() {
        for w in LONG {
            let wc: Vec<char> = w.chars().collect();
            if cs[i..].starts_with(&wc) {
                let after = cs.get(i + wc.len()).copied();
                // a word boundary: not followed by ー or more katakana (ユーザビリティ stays)
                let prev_kata = i > 0 && is_kata(cs[i - 1]);
                if !prev_kata && after.is_none_or(|c| c != 'ー' && !is_kata(c)) {
                    out.push_str(w);
                    out.push('ー');
                    i += wc.len();
                    continue 'outer;
                }
            }
        }
        out.push(cs[i]);
        i += 1;
    }
    out
}

const DATE_UNIT: &[char] = &['年', '月', '日', '時', '分', '秒'];

fn ms_spacing(s: &str) -> String {
    let cs: Vec<char> = s.chars().collect();
    let mut out = String::with_capacity(s.len() + 8);
    for (i, &c) in cs.iter().enumerate() {
        if i > 0 {
            let p = cs[i - 1];
            let date = (p.is_ascii_digit() && DATE_UNIT.contains(&c))
                || (c.is_ascii_digit() && (DATE_UNIT.contains(&p) || p == '前' || p == '後'));
            let pct = p == '%' && is_ja(c);
            if !date && ((is_ja(p) && is_alnum(c)) || ((is_alnum(p) || pct) && is_ja(c))) {
                out.push(' ');
            }
        }
        out.push(c);
    }
    out
}

fn jtf_spacing(s: &str) -> String {
    let cs: Vec<char> = s.chars().collect();
    let mut out = String::with_capacity(s.len());
    for (i, &c) in cs.iter().enumerate() {
        if c == ' ' && i > 0 && i + 1 < cs.len() {
            let (p, n) = (cs[i - 1], cs[i + 1]);
            if (is_ja(p) && is_alnum(n)) || (is_alnum(p) && is_ja(n)) {
                continue;
            }
        }
        out.push(c);
    }
    out
}

/// 訳の中の改行をなくす（改行の位置は描くときに決める。改行が残ると、和文を詰めたあとに行が 1 つ増え、置く位置が
/// ずれる）。英字・数字どうしの間の改行は空白にする。
fn join_lines(t: &str) -> String {
    let mut out = String::with_capacity(t.len());
    for (k, part) in t.split(['\n', '\r']).map(str::trim).filter(|p| !p.is_empty()).enumerate() {
        let latin = |c: Option<char>| c.is_some_and(|c| c.is_ascii_alphanumeric());
        if k > 0 && latin(out.chars().last()) && latin(part.chars().next()) {
            out.push(' ');
        }
        out.push_str(part);
    }
    out
}

pub fn normalize(ja: &str, src: &str, role: &str, house: House) -> String {
    let mut t: String = join_lines(ja.trim())
        .chars()
        .map(|c| match c {
            '\u{ff10}'..='\u{ff19}' | '\u{ff21}'..='\u{ff3a}' | '\u{ff41}'..='\u{ff5a}' => {
                char::from_u32(c as u32 - 0xfee0).unwrap()
            }
            '\u{3000}' => ' ',
            c => c,
        })
        .collect();
    if t.is_empty() {
        return t;
    }
    let src_t = src.trim();
    if is_label(role) {
        let quoted_src = src_t.starts_with(['"', '\'', '\u{201c}']);
        if !quoted_src && t.starts_with(['「', '『', '"']) && t.ends_with(['」', '』', '"']) && t.chars().count() > 2
        {
            let n = t.chars().count();
            t = t.chars().skip(1).take(n - 2).collect();
        }
        if t.ends_with('。') && !src_t.ends_with('.') {
            t.pop();
        }
        // ボタンなどの札は依頼の形にしない（役割を伝えられないエンジンは「保存しないでください」と訳す）。
        // 原文が文（ピリオドで終わる）なら札でも文のまま
        if !src_t.ends_with(['.', '!', '?']) {
            if let Some(stem) = t.strip_suffix("しないでください") {
                t = format!("{stem}しない");
            } else if let Some(stem) = t.strip_suffix("してください") {
                t = format!("{stem}する");
            }
        }
    }
    // 短い札（1〜2 語・大文字だけ・問いや叫びでない）に、訳す側が足した句読点を外す（「CREDITS.」→「クレジット。」、
    // 「GALLERY」→「ギャラリー、」）。OCR の札は役割が分からないので、形で決める。原文の終わりの「.」は OCR の読み違いのことが多い
    let caps_label = src_t.split_whitespace().count() <= 2
        && !src_t.ends_with(['!', '?'])
        && src_t.chars().any(|c| c.is_alphabetic())
        && src_t.chars().filter(|c| c.is_alphabetic()).all(|c| c.is_uppercase());
    if caps_label && t.ends_with(['。', '、']) {
        t.pop();
    }
    if t.ends_with('、') && !src_t.ends_with(',') {
        t.pop();
    }
    if src_t.ends_with("...") || src_t.ends_with('…') {
        for suf in ["...", "…", "・・・", "．．．"] {
            if let Some(x) = t.strip_suffix(suf) {
                t = x.to_string();
                break;
            }
        }
        t.push_str("...");
    }
    t = add_long_vowels(&t).replace("してもよろしいですか", "しますか");
    t = keep_signs(&t, src_t);
    match house {
        House::Ms => {
            t = t.replace('？', "?").replace('！', "!");
            t = t.replace("： ", ":").replace('：', ":");
            // "label:value" -> "label: value" (but not 9:41, C:\, https://)
            let cs: Vec<char> = t.chars().collect();
            let mut u = String::with_capacity(t.len() + 4);
            for (i, &c) in cs.iter().enumerate() {
                u.push(c);
                if c == ':'
                    && i > 0
                    && is_ja(cs[i - 1])
                    && cs.get(i + 1).is_some_and(|&n| n != ' ' && n != '\\' && n != '/')
                {
                    u.push(' ');
                }
            }
            ms_spacing(&u)
        }
        House::Jtf => {
            let cs: Vec<char> = jtf_spacing(&t).chars().collect();
            cs.iter()
                .enumerate()
                .map(|(i, &c)| match c {
                    '?' if i > 0 && is_ja(cs[i - 1]) => '？',
                    '!' if i > 0 && is_ja(cs[i - 1]) => '！',
                    c => c,
                })
                .collect()
        }
    }
}

/// 原文の符号つきの数（ゲームの「Money-20」「HP +5」）の符号が訳で落ちていたら戻す（訳すと「お金 20」になり、
/// 減ったのか増えたのか分からなくなる）。符号の前が数字の物（範囲 10-20・日付 2026-10-30）は符号ではないので見ない。
pub(crate) fn keep_signs(t: &str, src: &str) -> String {
    let cs: Vec<char> = src.chars().collect();
    let mut out = t.to_string();
    for i in 0..cs.len() {
        let sign = cs[i];
        if !matches!(sign, '-' | '+' | '\u{2212}')
            || i > 0 && cs[i - 1].is_ascii_digit()
            || sign == '-' && unit_range(&cs, i)
        {
            continue;
        }
        let digits = &cs[i + 1..number_end(&cs, i + 1)];
        if digits.is_empty() {
            continue;
        }
        // 小数や版番号の一部には付けない。複数の候補があるときは語順から符号を推測しない。
        // 「-10 と +10」では、両方の文に残っている逆符号の数を除けば対象を一つに絞れる。
        let unique = |text: &[char]| {
            let (mut found, mut at, mut opposite) = (None, 0, 0);
            while at < text.len() {
                let end = number_end(text, at);
                // 「-5」の符号を「.5」の途中に挿入しない。
                if &text[at..end] == digits && (at == 0 || !matches!(text[at - 1], '.' | '．')) {
                    let before = text[..at].iter().rev().find(|c| !c.is_whitespace());
                    if sign != '+' && matches!(before, Some('+' | '＋')) {
                        opposite += 1;
                    } else if found.replace(at).is_some() {
                        return None;
                    }
                }
                at = end.max(at + 1);
            }
            found.map(|pos| (pos, opposite))
        };
        let Some((pos, count)) = unique(&cs) else { continue };
        let ts: Vec<char> = out.chars().collect();
        let Some((j, matched)) = unique(&ts) else { continue };
        if pos != i + 1 || count != matched {
            continue;
        }
        let before = ts[..j].iter().rev().copied().find(|c| !c.is_whitespace() && !matches!(*c, '$' | '€' | '£' | '¥'));
        if matches!(before, Some('-' | '+' | '\u{2212}' | '\u{ff0d}' | '\u{ff0b}')) {
            continue;
        }
        let mut fixed: String = ts[..j].iter().collect();
        fixed.push(sign);
        fixed.extend(&ts[j..]);
        out = fixed;
    }
    out
}

/// Tokens in the source that must appear verbatim in the translation (placeholders, code, keys, files, numbers with units).
pub fn protected_tokens(src: &str) -> Vec<String> {
    let mut out = Vec::new();
    let cs: Vec<char> = src.chars().collect();
    let mut i = 0;
    while i < cs.len() {
        let c = cs[i];
        let close = match c {
            '{' => Some('}'),
            '`' => Some('`'),
            _ => None,
        };
        if let Some(cl) = close {
            if let Some(j) = cs[i + 1..].iter().position(|&x| x == cl) {
                out.push(cs[i..=i + 1 + j].iter().collect());
                i += j + 2;
                continue;
            }
        }
        if c == '%' && i + 1 < cs.len() {
            // %s %d %1!s! %ld
            let mut j = i + 1;
            while j < cs.len() && (cs[j].is_ascii_alphanumeric() || cs[j] == '!' || cs[j] == '-' || cs[j] == '.') {
                j += 1;
                if cs[j - 1].is_ascii_alphabetic() && cs[j - 1] != 'l' && !(cs.get(j) == Some(&'!')) {
                    break;
                }
            }
            if j > i + 1 && !cs[i - usize::from(i > 0)].is_ascii_digit() {
                out.push(cs[i..j].iter().collect());
            }
            i = j.max(i + 1);
            continue;
        }
        i += 1;
    }
    for w in src.split(|c: char| c.is_whitespace() || c == ',' || c == ';' || c == '(' || c == ')') {
        let w = w.trim_end_matches(['.', '?', '!', ':']);
        let shortcut = w.contains('+') && ["Ctrl", "Alt", "Shift", "Win", "Cmd"].iter().any(|k| w.starts_with(k));
        let file = w.contains('.')
            && w.rsplit('.')
                .next()
                .is_some_and(|e| (2..=5).contains(&e.len()) && e.chars().all(|c| c.is_ascii_alphanumeric()))
            && w.chars().next().is_some_and(|c| c.is_ascii_alphanumeric())
            && !w.chars().all(|c| c.is_ascii_digit() || c == '.');
        let path = w.contains('/') && w.len() > 3 && !w.contains("//") || w.contains('\\') || w.starts_with("http");
        let hex = w.starts_with("0x") && w.len() > 3;
        let code = w.contains("::") || w.contains("()");
        if shortcut || file || path || hex || code {
            out.push(w.trim_matches(['\'', '"']).to_string());
        }
    }
    out.sort();
    out.dedup();
    out
}

/// 文の中の数字の並び（連続する数字と、その間の `:` `/` `.` `,` `%`）を、左から順に（設計 wave3 §2: 2 人の読みの数を
/// 比べる単位）。空白は飛ばす（「95 / 100」と「95/100」は同じ並び。読み手によって空白の読み方が違う）。並びの始めと
/// 終わりはいつも数字（文の終わりの「43.」は「43」）。字ごとの確からしさ（R1 の読み）を添えて渡すと、並びごとに、
/// 中の数字のいちばん低い確からしさを返す（記号の確からしさは見ない）。
pub fn digit_runs_with(chars: impl IntoIterator<Item = (char, f32)>) -> Vec<(String, f32)> {
    let mut out = Vec::new();
    let (mut run, mut low, mut pending) = (String::new(), 1.0f32, String::new());
    for (c, p) in chars {
        if c.is_whitespace() {
            continue;
        }
        if c.is_ascii_digit() {
            if !run.is_empty() {
                run.push_str(&pending);
            }
            pending.clear();
            run.push(c);
            low = low.min(p);
        } else if !run.is_empty() && matches!(c, ':' | '/' | '.' | ',' | '%') {
            pending.push(c);
        } else if !run.is_empty() {
            out.push((std::mem::take(&mut run), low));
            (low, pending) = (1.0, String::new());
        }
    }
    if !run.is_empty() {
        out.push((run, low));
    }
    out
}

/// `digit_runs_with` の、確からしさの無い版（OCR の読み・訳の文）。
pub fn digit_runs(text: &str) -> Vec<String> {
    digit_runs_with(text.chars().map(|c| (c, 1.0))).into_iter().map(|(r, _)| r).collect()
}

/// 数の順は問わない（日付など）。訳にだけある数は許すが、同じ訳の数を二度は使わない。
pub fn numbers_kept(src: &str, ja: &str) -> bool {
    number_gap(src, ja) == NumberGap::default()
}

/// どこにも無い数を優先し、次に回数の足りない数を比べる。
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq, PartialOrd, Ord)]
pub struct NumberGap {
    pub lost: usize,
    pub fewer: usize,
}

pub fn number_gap(src: &str, ja: &str) -> NumberGap {
    if !src.chars().any(|c| c.is_ascii_digit() || ('０'..='９').contains(&c)) {
        return NumberGap::default();
    }
    let gap = compare_numbers(src, ja);
    if gap == NumberGap::default() {
        return gap;
    }
    // OCR が区切りの前後に空白を挟んだ場合だけ、詰め直して同じ規則で照合する。
    let (a, b) = (repair_number_spacing(src), repair_number_spacing(ja));
    if (a.is_some() || b.is_some())
        && compare_numbers(a.as_deref().unwrap_or(src), b.as_deref().unwrap_or(ja)) == NumberGap::default()
    {
        return NumberGap::default();
    }
    gap
}

fn repair_number_spacing(text: &str) -> Option<String> {
    let mut out = String::new();
    let mut last = 0;
    let mut chars = text.char_indices().peekable();
    let digit = |c: char| c.is_ascii_digit() || ('０'..='９').contains(&c);
    let punctuation = ['.', ',', '．', '，'];
    while let Some((i, c)) = chars.next() {
        // 先頭の 0 を略した小数と「0.5」の照合。箇条書きやファイル名にある点を一律に小数点にしない。
        if matches!(c, '.' | '．')
            && chars.peek().is_some_and(|(_, d)| digit(*d))
            && (i == 0
                || text[..i].ends_with(['$', '-', '−'])
                || text[..i].ends_with(char::is_whitespace) && !text[..i].trim_end().ends_with(digit))
        {
            out.push_str(&text[last..i]);
            out.push('0');
            last = i;
            continue;
        }
        if !matches!(c, ' ' | '　' | '\u{a0}' | '\u{202f}') {
            continue;
        }
        while chars.peek().is_some_and(|(_, c)| matches!(c, ' ' | '　' | '\u{a0}' | '\u{202f}')) {
            chars.next();
        }
        let Some(&(j, _)) = chars.peek() else { break };
        let left = &text[..i];
        let right = &text[j..];
        let near_point = left.ends_with(digit)
            && right.strip_prefix(punctuation).is_some_and(|s| s.trim_start().starts_with(digit))
            || right.starts_with(digit)
                && left.strip_suffix(punctuation).is_some_and(|s| s.trim_end().ends_with(digit));
        // 桁区切りは 3 桁に限る。単に「10 10」を「1010」にしてはいけない。
        let grouped = left.ends_with(digit)
            && right.starts_with(digit)
            && left.chars().rev().take(4).take_while(|&c| digit(c)).count() <= 3
            && right.chars().take(4).take_while(|&c| digit(c)).count() == 3;
        if near_point || grouped {
            out.push_str(&text[last..i]);
            last = j;
        }
    }
    if out.is_empty() {
        return None;
    }
    out.push_str(&text[last..]);
    Some(out)
}

fn compare_numbers(src: &str, ja: &str) -> NumberGap {
    let mut gap = NumberGap::default();
    let mut have = std::collections::HashMap::new();
    for (value, _) in number_values(ja) {
        *have.entry(value).or_insert(0usize) += 1;
    }
    // 09:37 → 9時37分のように部分ごとに照合するが、時刻全体が欠けても損失は 1 件。
    let mut missing = false;
    for (value, continuation) in number_values(src) {
        if !continuation {
            missing = false;
        }
        match have.get_mut(&value) {
            None if !missing => {
                gap.lost += 1;
                missing = true;
            }
            None => {}
            Some(0) => gap.fewer += 1,
            Some(left) => *left -= 1,
        }
    }
    gap
}

/// 桁の語の終わりと 10 の指数。小文字の m、b、t は距離や重さと区別できないので扱わない。
fn scale_at(chars: &[char], end: usize) -> (usize, usize) {
    let mut j = end;
    while chars.get(j).is_some_and(|c| c.is_whitespace()) {
        j += 1;
    }
    match chars.get(j) {
        Some('千') => return (j + 1, 3),
        Some('万') => return (j + 1, 4),
        Some('億') => return (j + 1, 8),
        Some('兆') => return (j + 1, 12),
        _ => {}
    }
    let word: String = chars[j..].iter().take_while(|c| c.is_ascii_alphabetic()).collect();
    let power = match word.as_str() {
        "k" | "K" => 3,
        "M" => 6,
        "B" => 9,
        "T" => 12,
        _ => match word.to_ascii_lowercase().as_str() {
            "thousand" | "thousands" => 3,
            "mn" | "million" | "millions" => 6,
            "bn" | "billion" | "billions" => 9,
            "tn" | "trillion" | "trillions" => 12,
            _ => return (end, 0),
        },
    };
    (j + word.len(), power)
}

/// 浮動小数に丸めず小数点を移す。桁の語がないときは小数や版番号の末尾の 0 も残す。
fn scaled_value(raw: &str, power: usize) -> String {
    let raw = raw.trim_start_matches('0');
    let mut value = if raw.is_empty() || raw.starts_with('.') { format!("0{raw}") } else { raw.to_string() };
    if power == 0 || value.matches('.').count() > 1 {
        return value;
    }
    let pos = value.find('.').unwrap_or(value.len()) + power;
    value.retain(|c| c != '.');
    if pos >= value.len() {
        value.push_str(&"0".repeat(pos - value.len()));
    } else {
        value.insert(pos, '.');
        value.truncate(value.trim_end_matches('0').trim_end_matches('.').len());
    }
    scaled_value(&value, 0)
}

/// 「10%-20%」「30 fps - 60 fps」のように同じ単位を挟むハイフンは範囲記号。
fn unit_range(chars: &[char], dash: usize) -> bool {
    let unit_char =
        |c: char| c.is_ascii_alphabetic() || matches!(c, '%' | '％' | '°' | '℃' | '度' | '秒' | '分' | '円');
    let mut left = chars[..dash].iter().rev().copied().skip_while(|c| c.is_whitespace()).peekable();
    let mut unit = Vec::new();
    while left.peek().is_some_and(|c| unit_char(*c)) {
        unit.push(left.next().unwrap());
    }
    if unit.is_empty() || !left.find(|c| !c.is_whitespace()).is_some_and(|c| c.is_ascii_digit()) {
        return false;
    }
    let mut right = chars[dash + 1..].iter().copied().skip_while(|c| c.is_whitespace()).peekable();
    if !right.peek().is_some_and(|c| c.is_ascii_digit()) {
        return false;
    }
    right
        .skip_while(|c| c.is_ascii_digit() || matches!(c, '.' | ','))
        .skip_while(|c| c.is_whitespace())
        .take_while(|c| unit_char(*c))
        .eq(unit.into_iter().rev())
}

/// 「7-10」「2026-12-26」の区切りは負号ではない。-$10 や $-10 も読む。
fn negative(chars: &[char], start: usize) -> bool {
    let pos = chars[..start].iter().rposition(|c| !c.is_whitespace() && !matches!(*c, '$' | '€' | '£' | '¥'));
    let Some(i) = pos else { return false };
    match chars[i] {
        '−' => true,
        '-' => {
            !chars[..i].iter().rev().find(|c| !c.is_whitespace()).is_some_and(|c| c.is_ascii_digit())
                && !unit_range(chars, i)
        }
        _ => false,
    }
}

/// 先頭の 0 を略した小数の点か。単独の数・金額・符号・明確な単位は初回から小数で照合する。
/// 「v.5」「...5」や OCR が離した「1 .5」の点はここでは数に含めない。
fn fraction_at(chars: &[char], dot: usize) -> bool {
    if !matches!(chars.get(dot), Some('.' | '．')) || !chars.get(dot + 1).is_some_and(char::is_ascii_digit) {
        return false;
    }
    if dot > 0 {
        match chars[dot - 1] {
            '$' | '€' | '£' | '¥' | '-' | '−' | '+' | '(' | '[' | '（' => return true,
            c if c.is_whitespace() => {}
            _ => return false,
        }
    }
    let left = chars[..dot].iter().rev().find(|c| !c.is_whitespace());
    if left.is_some_and(char::is_ascii_digit) {
        return false;
    }
    let end = dot + 1 + chars[dot + 1..].iter().take_while(|c| c.is_ascii_digit()).count();
    let tail = &chars[end..];
    if left.is_none() && tail.iter().all(|c| c.is_whitespace()) {
        return true;
    }
    if matches!(tail.first(), Some('%' | '°' | '℃' | '秒' | '円')) || scale_at(chars, end).1 > 0 {
        return true;
    }
    let word: String =
        tail.iter().skip_while(|c| c.is_whitespace()).take_while(|c| c.is_ascii_alphabetic()).collect();
    matches!(word.to_ascii_lowercase().as_str(), "s" | "ms" | "second" | "seconds")
}

/// 桁と符号を含めた値、時刻・日付の続きか。英語・日本語とも同じ規則で読む。
fn number_values(text: &str) -> Vec<(String, bool)> {
    let chars: Vec<char> = text
        .chars()
        .map(|c| match c {
            '！'..='～' => char::from_u32(c as u32 - 0xfee0).unwrap(),
            _ => c,
        })
        .collect();
    let mut out: Vec<(String, bool)> = Vec::new();
    let (mut i, mut previous_end, mut previous_power) = (0, 0, 0);
    while i < chars.len() {
        if !chars[i].is_ascii_digit() && !fraction_at(&chars, i) {
            i += 1;
            continue;
        }
        let start = i;
        let mut num = String::new();
        while i < chars.len() {
            let next_digit = chars.get(i + 1).is_some_and(|c| c.is_ascii_digit());
            match chars[i] {
                c if c.is_ascii_digit() => num.push(c),
                '.' if next_digit => num.push('.'),
                ',' if chars[i + 1..].iter().take_while(|c| c.is_ascii_digit()).count() == 3 => {}
                // OCR が序数を「1 5th」と分けた場合だけつなぐ。別々の 1 と 5 は消費しない。
                ' ' if next_digit
                    && matches!(chars.get(i + 2..i + 4), Some(['s', 't'] | ['n', 'd'] | ['r', 'd'] | ['t', 'h'])) => {}
                _ => break,
            }
            i += 1;
        }
        let (end, power) = scale_at(&chars, i);
        let mut value = scaled_value(&num, power);
        i = end;
        // 3億5000万、-1万5000 のように、桁が小さくなる場合は同じ数。
        let joined = || {
            let a = out.last()?.0.parse::<i128>().ok()?;
            let b = value.parse::<i128>().ok()?;
            if a < 0 {
                a.checked_sub(b)
            } else {
                a.checked_add(b)
            }
        };
        if let Some(total) = (start == previous_end && previous_power > power).then(joined).flatten() {
            out.last_mut().unwrap().0 = total.to_string();
        } else {
            if negative(&chars, start) {
                value.insert(0, '-');
            }
            let continuation = start > 1 && matches!(chars[start - 1], ':' | '/') && chars[start - 2].is_ascii_digit();
            out.push((value, continuation));
        }
        previous_end = end;
        previous_power = power;
    }
    out
}

/// `i` から始まる数（数字と、間の「:/.,」）の終わり。数字で始まらなければ `i`。
fn number_end(chars: &[char], mut i: usize) -> usize {
    while i < chars.len()
        && (chars[i].is_ascii_digit()
            || (i > 0
                && chars[i - 1].is_ascii_digit()
                && matches!(chars[i], ':' | '/' | '.' | ',')
                && chars.get(i + 1).is_some_and(|c| c.is_ascii_digit())))
    {
        i += 1;
    }
    i
}

/// 画面の札によく出る 1〜2 語の英語の、決まった訳（2026-11-16: 軽い翻訳モデルが札の語を文の語として訳した:
/// 「Dismiss」→「解雇」、「No」→「違う」、「Settings」→「舞台設定」）。意味が場面で変わる語（Save・Restart）は
/// 入れない。Load は、1 語だけの札を「負荷」と訳すことが多かった（2027-01-01）ので、どちらの意味でも読める「ロード」にする。
/// 大文字・小文字と、終わりの「:」「?」「!」「.」は見ない。当たらなければ None
pub fn ui_label(text: &str) -> Option<&'static str> {
    const LABELS: [(&str, &str); 28] = [
        ("yes", "はい"),
        ("no", "いいえ"),
        ("cancel", "キャンセル"),
        ("close", "閉じる"),
        ("dismiss", "閉じる"),
        ("back", "戻る"),
        ("go back", "戻る"),
        ("next", "次へ"),
        ("previous", "前へ"),
        ("quit", "終了"),
        ("exit", "終了"),
        ("quit game", "ゲームを終了"),
        ("exit game", "ゲームを終了"),
        ("settings", "設定"),
        ("options", "オプション"),
        ("continue", "続ける"),
        ("resume", "再開"),
        ("new game", "ニューゲーム"),
        ("load", "ロード"),
        ("load game", "ゲームをロード"),
        ("skip", "スキップ"),
        ("retry", "もう一度"),
        ("try again", "もう一度"),
        ("help", "ヘルプ"),
        ("credits", "クレジット"),
        ("apply", "適用"),
        ("confirm", "確認"),
        ("main menu", "メインメニュー"),
    ];
    let key = text.trim().trim_end_matches([':', '?', '!', '.', ' ']).to_lowercase();
    LABELS.iter().find(|(en, _)| *en == key).map(|(_, ja)| *ja)
}

/// 訳さずに英語のまま残す名前か: 札が 1 語だけで（英字とアポストロフィ・ハイフン、3 字以上）、英語の綴りの辞書に
/// 無い語（2026-11-18: 町の名前「Cursenday」を軽い翻訳モデルが「…誕生日」、人の名前「Lacie」を「レース」と訳した）。
/// 辞書が使えなければ false。辞書の 2 語をつないだ 1 語（`joined_words`）は名前でなく画面の見出し・項目として訳す
pub fn keep_as_name(text: &str) -> bool {
    let t = text.trim().trim_end_matches(['.', ':', '!', '?']);
    let word = t.split_whitespace().count() == 1
        && t.chars().filter(|c| c.is_ascii_alphabetic()).count() >= 3
        && t.chars().all(|c| c.is_ascii_alphabetic() || c == '\'' || c == '-')
        && t.chars().next().is_some_and(|c| c.is_ascii_uppercase());
    word && crate::spell::known(&t.to_lowercase()) == Some(false) && !joined_words(t)
}

fn joined_words(t: &str) -> bool {
    if t.len() < 8 || !t.chars().all(|c| c.is_ascii_alphabetic()) {
        return false;
    }
    let all_upper = t.chars().all(|c| c.is_ascii_uppercase());
    if !all_upper && t.chars().skip(1).any(|c| c.is_ascii_uppercase()) {
        return false;
    }
    let w = t.to_ascii_lowercase();
    (3..=w.len() - 3).any(|i| crate::spell::known(&w[..i]) == Some(true) && crate::spell::known(&w[i..]) == Some(true))
}

/// 数を目印に置き換えた文（訳す側が数を落とした・変えたときに訳し直す用。2026-11-16: 軽いモデル fugumt が
/// 「205752 and 205857 are …」の数を落とし、訳が捨てられて段落ごと英語のまま残った）。数（数字と、間の「:/.,」）を
/// 1 つずつ `X1`・`X2`… にする（軽いモデルは X1 をそのまま写す。「#1」は「1 番」に変えた）。元の文に同じ形の語が
/// あれば、文字を Z・Q に替える。数が無ければ None。戻り値は（置き換えた文, 目印の文字, 数の並び）
pub fn mask_numbers(src: &str) -> Option<(String, char, Vec<String>)> {
    let chars: Vec<char> = src.chars().collect();
    let taken = |m: char| chars.windows(2).any(|w| w[0] == m && w[1].is_ascii_digit());
    let mark = ['X', 'Z', 'Q'].into_iter().find(|m| !taken(*m))?;
    let (mut out, mut nums) = (String::new(), Vec::new());
    let mut i = 0;
    while i < chars.len() {
        let fraction = fraction_at(&chars, i);
        let end = number_end(&chars, i + usize::from(fraction));
        if end == i {
            out.push(chars[i]);
            i += 1;
            continue;
        }
        // 訳し直すときだけ、明確な桁の語も数と一緒に保護する。M や K は単位にもなるので訳し手に残す。
        let raw: String = if fraction {
            format!("0.{}", chars[i + 1..end].iter().collect::<String>())
        } else {
            chars[i..end].iter().collect()
        };
        let (after, power) = scale_at(&chars, end);
        let long_scale = chars[end..after].iter().filter(|c| c.is_ascii_alphabetic()).count() >= 6;
        let value = raw.replace(',', "");
        if long_scale && !raw.contains([':', '/']) && raw.matches('.').count() <= 1
            && raw.split(',').skip(1).all(|s| s.split('.').next().unwrap().len() == 3)
        {
            let (places, suffix) = match power {
                12 => (12, "兆"),
                9 => (8, "億"),
                6 => (4, "万"),
                _ => (3, "千"),
            };
            nums.push(format!("{}{suffix}", scaled_value(&value, power - places)));
            i = after;
        } else {
            nums.push(raw);
            i = end;
        }
        out.push(mark);
        out.push_str(&nums.len().to_string());
    }
    (!nums.is_empty()).then_some((out, mark, nums))
}

/// `mask_numbers` の目印を、訳 `ja` の中で元の数に戻す。目印が 1 つでも欠けた・余った訳は None（全角の目印も読む）。
pub fn unmask_numbers(ja: &str, mark: char, nums: &[String]) -> Option<String> {
    let (out, seen) = unmask(ja, mark, nums)?;
    seen.iter().all(|&c| c == 1).then_some(out)
}

/// `unmask_numbers` と同じ。ただし、目印が欠けた・2 回出た訳も、残った目印を数に戻して返す（ほかに良い訳が無いときに
/// 比べる: `number_gap`）。数に戻せない目印（番号の無い `X`・知らない番号）が残る訳は None。
pub fn unmask_some_numbers(ja: &str, mark: char, nums: &[String]) -> Option<String> {
    let (out, seen) = unmask(ja, mark, nums)?;
    let full = char::from_u32(mark as u32 + 0xfee0).unwrap_or(mark);
    let bare = |t: &str| t.chars().filter(|c| *c == mark || *c == full).count();
    let back: usize = seen.iter().sum();
    // 戻した数は字を足さないので、目印の字が残っていれば、番号の落ちた目印
    (back > 0 && bare(ja) == back && bare(&out) == 0).then_some(out)
}

/// 目印を数に戻した訳と、目印ごとの出た回数。知らない番号があれば None。
fn unmask(ja: &str, mark: char, nums: &[String]) -> Option<(String, Vec<usize>)> {
    let full = char::from_u32(mark as u32 + 0xfee0).unwrap_or(mark);
    let chars: Vec<char> = ja.chars().collect();
    let digit = |c: char| match c {
        '0'..='9' => Some(c as u32 - '0' as u32),
        '\u{ff10}'..='\u{ff19}' => Some(c as u32 - 0xff10),
        _ => None,
    };
    let (mut out, mut seen) = (String::new(), vec![0usize; nums.len()]);
    let mut i = 0;
    while i < chars.len() {
        if (chars[i] == mark || chars[i] == full) && chars.get(i + 1).and_then(|c| digit(*c)).is_some() {
            let mut j = i + 1;
            let mut n = 0usize;
            while let Some(d) = chars.get(j).and_then(|c| digit(*c)) {
                n = n * 10 + d as usize;
                j += 1;
            }
            if n == 0 || n > nums.len() {
                return None;
            }
            seen[n - 1] += 1;
            out.push_str(&nums[n - 1]);
            i = j;
            continue;
        }
        out.push(chars[i]);
        i += 1;
    }
    Some((out, seen))
}

#[cfg(test)]
mod tests {
    #[test]
    fn unknown_one_word_names_stay_english() {
        if crate::spell::known("church").is_none() {
            return;
        }
        assert!(super::keep_as_name("Cursenday"));
        assert!(!super::keep_as_name("Church"));
        assert!(!super::keep_as_name("Settings"));
        assert!(!super::keep_as_name("Astro Hospital"));
        assert!(!super::keep_as_name("ok"));
        // 辞書の 2 語をつないだ見出し・項目は訳す。途中に大文字がある製品の名前と、短い名前は残す
        assert!(!super::keep_as_name("KEYBINDINGS"));
        assert!(!super::keep_as_name("Keybindings"));
        assert!(super::keep_as_name("FancyZones"));
        assert!(super::keep_as_name("Kirell"));
    }

    #[test]
    fn numbers_are_masked_and_restored() {
        let (m, mark, nums) =
            super::mask_numbers("Yes. 205752 and 205857 are screenshots, just 7-10% at 09:37.").expect("numbers");
        assert_eq!(m, "Yes. X1 and X2 are screenshots, just X3-X4% at X5.");
        assert_eq!((mark, nums.len()), ('X', 5));
        let ja = "はい。X1 と X2 はスクリーンショットで、X5 に X3〜X4% だけ。";
        assert_eq!(
            super::unmask_numbers(ja, mark, &nums).as_deref(),
            Some("はい。205752 と 205857 はスクリーンショットで、09:37 に 7〜10% だけ。")
        );
        assert!(super::numbers_kept("Yes. 205752 and 205857 are screenshots, just 7-10% at 09:37.", &super::unmask_numbers(ja, mark, &nums).unwrap()));
        // 目印が欠けた・2 回出た訳は戻さない
        assert_eq!(super::unmask_numbers("はい。X1 だけ。", mark, &nums), None);
        assert_eq!(super::mask_numbers("Model X1 has 3 slots").map(|m| m.1), Some('Z'));
        assert_eq!(super::mask_numbers("No numbers here"), None);
    }

    use super::*;

    #[test]
    fn digit_runs_are_compared_in_order() {
        // 2 人の読み（OCR と R1）の数を比べる単位
        assert_eq!(digit_runs("Willpower : 95 / 100"), ["95/100"]);
        assert_eq!(digit_runs("Willpower : 95/100"), digit_runs("Willpower : 95 / 100"));
        assert_ne!(digit_runs("Willpower : SS / IEIEI"), digit_runs("Willpower : 95 / 100"));
        assert_eq!(digit_runs("P.M. 09:37 Residential Area"), ["09:37"]);
        assert_eq!(digit_runs("P.M. 09:37 Residential Area"), digit_runs("P.M. 09:37 Residential Area"));
        assert_ne!(digit_runs("1,200 G"), digit_runs("1.200 G"));
        assert_eq!(digit_runs("Increases damage by 1 after each selection."), ["1"]);
        assert_eq!(digit_runs("Drunk Point : 43."), ["43"]);
        assert_eq!(digit_runs("Lv 3 of 10, 50%"), ["3", "10,50"]);
        assert!(digit_runs("No numbers here: just words.").is_empty());
        // 確からしさは、並びの中の数字のいちばん低い物
        let r = digit_runs_with("9:5 a".chars().zip([0.9, 0.1, 0.4, 0.95, 0.2]));
        assert_eq!(r, [("9:5".to_string(), 0.4)]);
    }

    #[test]
    fn retry_keeps_scale_words_with_their_values() {
        let src = "1.5 million views and 120 comments";
        let (masked, mark, nums) = mask_numbers(src).unwrap();
        assert_eq!(masked, "X1 views and X2 comments");
        let ja = unmask_numbers("X2件のコメントとX1回の再生", mark, &nums).unwrap();
        assert_eq!(ja, "120件のコメントと150万回の再生");
        assert!(numbers_kept(src, &ja));
        assert_eq!(mask_numbers("1.6 million views").unwrap().2, ["160万"]);
        assert_eq!(mask_numbers("3 billion and 5 m").unwrap().2, ["30億", "5"]);
    }

    #[test]
    fn translations_must_keep_the_numbers() {
        assert!(numbers_kept("Willpower : 95 / 100", "意志力 : 95 / 100"));
        assert!(numbers_kept("P.M. 09:37 Residential Area", "午後9時37分 住宅街"));
        assert!(numbers_kept("Updated Nov 14, 2026", "2026年11月14日に更新"));
        assert!(numbers_kept("Costs 1,200 G", "１２００ G かかる"));
        assert!(numbers_kept("No numbers", "数は無い"));
        // 時刻が落ちた・数が変わった・桁が変わった
        assert!(!numbers_kept("P.M. 09:37 Residential Area", "午後 住宅街"));
        assert!(!numbers_kept("Willpower : 95 / 100", "意志力 : 59 / 100"));
        assert!(!numbers_kept("Costs 1,200 G", "120 G かかる"));
        assert!(!numbers_kept("Increases damage by 1 after each selection.", "選ぶたびにダメージが増える。"));
        // 桁の語で言い換えた数は、値で比べる
        assert!(numbers_kept("3 billion people in 190+ counties have access", "190以上の国の30億人が利用できる"));
        assert!(numbers_kept("150k Relationships", "15万件の関係"));
        assert!(numbers_kept("1.5 million downloads", "150万ダウンロード"));
        assert!(numbers_kept("10,000+ Resources", "1万件以上のリソース"));
        assert!(numbers_kept("Revenue of 350 million", "3億5000万の収益"));
        assert!(!numbers_kept("3 billion people", "3万人"));
        assert!(!numbers_kept("150k Relationships", "150件の関係"));
        assert!(numbers_kept("Walk 5 m to the left", "左へ5メートル歩く"));
        // 桁の語の数は値で、ほかの数は並びで（OCR が「15th」を「1 5th」と読んだ）
        assert!(numbers_kept(
            "takes place on October 1 5th, accessible to 3 billion people in October of 2020",
            "10月15日に行われ、2020年10月には30億人が利用できるように"
        ));
        assert!(!numbers_kept("on October 15th, 3 billion people", "10月16日に、30億人"));
    }

    #[test]
    fn broken_number_spacing_and_ranges_keep_their_values() {
        for (src, right) in [
            ("v1 .7. 2", "バージョン1.7.2"),
            ("Price 19. 99", "価格19.99"),
            ("19.99", "１９． ９９ドル"),
            ("1, 200 points", "1200ポイント"),
            ("1 200 points", "1,200ポイント"),
            ("Wait .5 seconds", "0.5秒待つ"),
            ("10% - 20%", "10〜20%"),
            ("30 fps - 60 fps", "30〜60 fps"),
            ("5 km - 10 km", "5〜10キロ"),
        ] {
            assert!(numbers_kept(src, right), "{src} -> {right}");
        }
        for (src, wrong) in [
            ("19. 99", "20.00"),
            ("v1 .7. 2", "1.7.3"),
            ("10 10", "1010"),
            ("10. 5", "10.5万"),
            ("10% - 20%", "10%〜30%"),
            ("Temperature: - 10 degrees", "気温は+10度"),
            ("1. 2 million views, 120 comments", "120万回再生"),
        ] {
            assert!(!numbers_kept(src, wrong), "{src} -> {wrong}");
        }
        assert_eq!(keep_signs("10〜20%", "10%-20%"), "10〜20%");
    }

    #[test]
    fn decimal_without_leading_zero_is_not_an_integer() {
        for (src, ja) in [
            (".5", "0.5"),
            ("Wait .5 seconds", "0.5秒待つ"),
            ("Wait .25 hours", "0.25時間待つ"),
            (". 5 items", ".5個"),
            ("−.5°C", "-0.5度"),
            ("$.50", "0.50ドル"),
            ("(.5 million)", "50万"),
            ("－．５", "−0.5"),
            ("v.5", "第5版"),
            ("1 .5", "1.5"),
        ] {
            assert!(numbers_kept(src, ja), "{src} -> {ja}");
        }
        for (src, ja) in [(".5", "5"), ("Wait .5 seconds", "5秒待つ"), ("5", ".5"), ("-.5", "0.5"), ("$.50", "50ドル")] {
            assert!(!numbers_kept(src, ja), "{src} -> {ja}");
        }
        assert_eq!(keep_signs(".5", "-5"), ".5");
        assert_eq!(mask_numbers("Cost $.5 or .5 million").unwrap().2, ["0.5", "50万"]);
    }

    #[test]
    fn scales_signs_and_repeated_values_must_each_match_once() {
        for (src, wrong) in [
            ("10 dollars", "10万ドル"),
            ("10 dollars", "10 万ドル"),
            ("−10 degrees", "＋10度"),
            ("-10°C", "10℃"),
            ("-$10", "10ドル"),
            ("1.2 million views and 120 comments", "120万回再生"),
            ("1.2 million views and 1200000 comments", "120万回再生"),
            ("1.5 million views", "160万回再生"),
            ("1.5000001 million", "150万"),
            ("1.5 dollars", "1.5万ドル"),
            ("10/10", "10"),
        ] {
            assert!(!numbers_kept(src, wrong), "{src} -> {wrong}");
        }
        for (src, right) in [
            ("1.2 million views and 120 comments", "120件のコメントと120万回再生"),
            ("1.6 Million views", "１６０万回再生"),
            ("-1.5 million", "−150万"),
            ("-10 degrees", "－１０度"),
            ("-$10", "−10ドル"),
            ("7-10%", "7〜10％"),
            ("2026-12-26", "2026年12月26日"),
            ("09:37", "9時37分"),
        ] {
            assert!(numbers_kept(src, right), "{src} -> {right}");
        }
    }

    #[test]
    fn decimals_and_versions_are_whole_numbers_for_comparison() {
        for (src, wrong) in [
            ("Version 1.7", "バージョン1.8"),
            ("v1.7", "v1.6.7"),
            ("v1.7.2", "v1.2.7"),
            ("2.2x", "2.4倍"),
            ("Price 19.99", "価格20.00"),
            ("Price 20", "価格19.99"),
            ("Price 1.20", "価格20.1"),
            ("10,000 users on 1.7", "1.8 の利用者は1万人"),
        ] {
            assert!(!numbers_kept(src, wrong), "{src} -> {wrong}");
            assert_eq!(number_gap(src, wrong).lost, 1, "{src} -> {wrong}");
        }
        assert!(numbers_kept("v1.7.2 for 19.99", "１９．９９で v１．７．２"));
        assert!(numbers_kept("10,000 users on 1.7", "1.7 の利用者は1万人"));
    }

    #[test]
    fn the_translation_with_the_closer_numbers_wins() {
        let gap = |lost, fewer| NumberGap { lost, fewer };
        let save = "Savegames: Your 1.6 savegames will load on 1.7, and 1.7 saves also work if you go back to 1.6.";
        assert_eq!(number_gap(save, "1.6 のセーブは 1.7 で読め、1.7 のセーブも 1.6 に戻して使えます。"), gap(0, 0));
        // 1 回にまとめた訳は、後半を落とした訳より合っている
        assert_eq!(number_gap(save, "1.6 のセーブは 1.7 で読め、1.6 に戻しても使えます。"), gap(0, 1));
        assert_eq!(number_gap(save, "Savegames: 1.6のSavegameは1.7でロードされる。"), gap(0, 2));
        assert_eq!(number_gap(save, "セーブデータは新しい版でロードされる。"), gap(4, 0));
        let stress = "In our stress tests, a late-game colony ran at 2.2x better performance on 1.7 compared to 1.6, \
            and a modpack with 1500 mods (!) went from 14 minutes to 6 minutes to load.";
        assert_eq!(number_gap(stress, "1.6.7よりも2.2倍で動作し、1500 modsは14分から6分にロードされました。"), gap(2, 0));
        assert_eq!(number_gap(stress, "1.7 は 1.6 の 2.2 倍で動き、1500 個の mod は 14 分から 6 分になりました。"), gap(0, 0));
        // 時刻・桁の語・3 桁ごとの「,」は、書き方が変わっても同じ数
        assert_eq!(number_gap("From 09:37 to 10:00, 3 times", "9時37分から10時まで"), gap(2, 0));
        assert_eq!(number_gap("10,000 users and 3 billion views in 7 days", "1万人と30億回の再生"), gap(1, 0));
        assert_eq!(number_gap("Willpower : 95 / 100", "意志力 : 59 / 100"), gap(1, 0));
        assert_eq!(number_gap("At 09:37, 9 people", "9時37分に人が"), gap(0, 1));
        assert!(gap(0, 9) < gap(1, 0));
    }

    #[test]
    fn a_partly_kept_mask_is_still_restored_for_comparison() {
        let (m, mark, nums) = mask_numbers("Your 1.6 saves load on 1.7, and 1.7 saves work on 1.6.").unwrap();
        assert_eq!(m, "Your X1 saves load on X2, and X3 saves work on X4.");
        assert_eq!(unmask_some_numbers("X1 のセーブは Ｘ2 で動く。", mark, &nums).as_deref(), Some("1.6 のセーブは 1.7 で動く。"));
        assert_eq!(unmask_numbers("X1 のセーブは X2 で動く。", mark, &nums), None);
        // 番号の無い目印・知らない番号・目印の無い訳は使わない
        assert_eq!(unmask_some_numbers("X1 のセーブは X で動く。", mark, &nums), None);
        assert_eq!(unmask_some_numbers("X1 のセーブは X9 で動く。", mark, &nums), None);
        assert_eq!(unmask_some_numbers("セーブは動く。", mark, &nums), None);
    }

    #[test]
    fn signs_dropped_from_numbers_are_put_back() {
        assert_eq!(keep_signs("お金20 力を得る", "Money-20 Gain Strength"), "お金-20 力を得る");
        assert_eq!(keep_signs("体力5", "HP+5"), "体力+5");
        // 符号が残っている・範囲や日付・数が訳に無いときはそのまま
        assert_eq!(keep_signs("お金-20", "Money-20"), "お金-20");
        assert_eq!(keep_signs("お金 －20", "Money -20"), "お金 －20");
        assert_eq!(keep_signs("10〜20 件", "10-20 items"), "10〜20 件");
        assert_eq!(keep_signs("2026年10月30日", "2026-10-30"), "2026年10月30日");
        assert_eq!(keep_signs("お金が減った", "Money-20"), "お金が減った");
        // 同じ数字が別の数の一部（120）なら、そこには付けない
        assert_eq!(keep_signs("120 のうち 20", "120 of -20"), "120 のうち -20");
        assert_eq!(keep_signs("気温は - 10度", "Temperature -10"), "気温は - 10度");
        assert_eq!(keep_signs("今は - 10度、昨日は + 10度", "Now -10, yesterday +10"), "今は - 10度、昨日は + 10度");
        assert_eq!(keep_signs("10 と 10", "-10 and +10"), "10 と 10");
        assert_eq!(keep_signs("昨日は+ 10度、今は10度", "Now -10, yesterday +10"), "昨日は+ 10度、今は-10度");
        assert_eq!(keep_signs("昨日は+ 10度", "Now -10, yesterday +10"), "昨日は+ 10度");
        assert_eq!(keep_signs("価格は19.99ドル", "Price -19"), "価格は19.99ドル");
        assert_eq!(keep_signs("気温は10.5度", "Temperature -10.5"), "気温は-10.5度");
        assert_eq!(keep_signs("価格は−$10", "Price -10"), "価格は−$10");
    }

    #[test]
    fn normalizing_twice_changes_nothing() {
        // 翻訳メモリの訳（覚えたときに整えた物）に、いまの規則をもう一度かける
        let cases = [
            ("「保存しないでください」", "Don't Save", "button"),
            ("変更を保存しますか？", "Save changes?", "text"),
            ("サーバ を 再起動する...", "Restart server...", "menuitem"),
            ("設定：オン", "Setting: On", "text"),
            ("１２３ファイルを\n削除しました。", "Deleted 123 files.", "text"),
            ("ダウンロードしてもよろしいですか！", "Download?", "text"),
            ("お金20 力を得る", "Money-20 Gain Strength", "text"),
        ];
        for house in [House::Ms, House::Jtf] {
            for (ja, src, role) in cases {
                let once = normalize(ja, src, role, house);
                assert_eq!(normalize(&once, src, role, house), once, "{ja}");
            }
        }
    }

    #[test]
    fn a_lone_load_is_a_command_not_a_weight() {
        for text in ["Load", "LOAD", "Load..."] {
            assert_eq!(ui_label(text), Some("ロード"), "{text}");
        }
        assert_eq!(ui_label("Load Game"), Some("ゲームをロード"));
        // ほかの語があれば、負荷のこともある
        for text in ["CPU load", "Load average", "Load 1.6 saves on 1.7"] {
            assert_eq!(ui_label(text), None, "{text}");
        }
    }

    #[test]
    fn labels_and_marks() {
        assert_eq!(normalize("「名前を付けて保存...」", "Save As...", "menuitem", House::Ms), "名前を付けて保存...");
        assert_eq!(
            normalize("更新を自動的に確認する。", "Automatically check for updates", "checkbox", House::Ms),
            "更新を自動的に確認する"
        );
        assert_eq!(
            normalize("この項目を完全に削除してもよろしいですか？", "", "text", House::Ms),
            "この項目を完全に削除しますか?"
        );
        assert_eq!(normalize("インベントリがいっぱい!", "", "text", House::Jtf), "インベントリがいっぱい！");
        assert_eq!(normalize("開く…", "Open...", "menuitem", House::Ms), "開く...");
        // OCR の短い大文字の札に、訳す側が足した句読点
        assert_eq!(normalize("クレジット。", "CREDITS.", "line", House::Ms), "クレジット");
        assert_eq!(normalize("ギャラリー、", "GALLERY", "line", House::Ms), "ギャラリー");
        assert_eq!(normalize("終わった。", "All done.", "line", House::Ms), "終わった。");
    }

    #[test]
    fn width_spacing_long_vowels() {
        assert_eq!(normalize("Wi-Fiに接続", "", "button", House::Ms), "Wi-Fi に接続");
        assert_eq!(normalize("保存しないでください", "Don't Save", "button", House::Ms), "保存しない");
        assert_eq!(normalize("再起動してください", "Restart", "menuitem", House::Ms), "再起動する");
        assert_eq!(
            normalize("保存しないでください。", "Please don't save.", "button", House::Ms),
            "保存しないでください。"
        );
        assert_eq!(normalize("ＵＳＢメモリ", "", "text", House::Ms), "USB メモリ");
        // 訳の中の改行はなくす（英字どうしの間は空白）
        assert_eq!(
            normalize("嵐が甲板を襲い、\n船は沈み始めた。", "", "text", House::Ms),
            "嵐が甲板を襲い、船は沈み始めた。"
        );
        assert_eq!(join_lines("Wi-Fi\r\nの設定"), "Wi-Fiの設定");
        assert_eq!(join_lines("Save\nAll"), "Save All");
        assert_eq!(
            normalize("最終確認日時：本日 午前9時41分", "", "text", House::Ms),
            "最終確認日時: 本日 午前9時41分"
        );
        assert_eq!(
            normalize("このフォルダにアクセスする権限がありません。", "", "text", House::Ms),
            "このフォルダーにアクセスする権限がありません。"
        );
        assert_eq!(normalize("ユーザビリティ", "", "text", House::Ms), "ユーザビリティ");
        assert_eq!(normalize("Wi-Fi に接続", "", "button", House::Jtf), "Wi-Fiに接続");
        assert_eq!(normalize("45%完了", "", "text", House::Ms), "45% 完了");
        assert_eq!(normalize("C:\\Users を開く", "", "text", House::Ms), "C:\\Users を開く");
    }

    #[test]
    fn protected() {
        let p = protected_tokens("Failed to load %s: {0} items in report_final.docx (error 0x80070005). Press Ctrl+Shift+P or run `cargo build`.");
        for t in ["%s", "{0}", "report_final.docx", "0x80070005", "Ctrl+Shift+P", "`cargo build`"] {
            assert!(p.contains(&t.to_string()), "{t} missing in {p:?}");
        }
        assert!(protected_tokens("Panics if the new capacity exceeds isize::MAX bytes.")
            .contains(&"isize::MAX".to_string()));
        assert!(protected_tokens("Done 45%").is_empty());
    }
}
