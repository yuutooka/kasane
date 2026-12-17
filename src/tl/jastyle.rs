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
fn keep_signs(t: &str, src: &str) -> String {
    let cs: Vec<char> = src.chars().collect();
    let mut out = t.to_string();
    for i in 0..cs.len() {
        let sign = cs[i];
        if !matches!(sign, '-' | '+' | '\u{2212}') || i > 0 && cs[i - 1].is_ascii_digit() {
            continue;
        }
        let digits: String = cs[i + 1..].iter().take_while(|c| c.is_ascii_digit()).collect();
        if digits.is_empty() || cs.get(i + 1 + digits.len()).is_some_and(|c| c.is_ascii_digit()) {
            continue;
        }
        // 訳の中の同じ数（前後が数字でない所）。前に符号があれば済み
        let ts: Vec<char> = out.chars().collect();
        let n = digits.chars().count();
        let at = (0..ts.len().saturating_sub(n - 1)).find(|&j| {
            ts[j..j + n].iter().copied().eq(digits.chars())
                && !(j > 0 && ts[j - 1].is_ascii_digit())
                && !ts.get(j + n).is_some_and(|c| c.is_ascii_digit())
        });
        let Some(j) = at else { continue };
        let before = if j > 0 { Some(ts[j - 1]) } else { None };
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

/// 訳が原文の数を変えていないか（設計 wave3 §2: 訳す側が数を変えた・落とした訳は描かない）。原文の数字の並びの数
/// （3 桁ごとの「,」は外し、`:` `/` `.` で分け、頭の 0 は外す: 「09:37」→ 9・37）が、どれも訳の中にある（同じ数だけ）か。
/// 並ぶ順は見ない（日付・時刻は和文で順が変わる: 「Nov 14, 2026」→「2026年11月14日」、「09:37」→「9時37分」）。
/// 訳にだけある数（月の名前が数になる）はかまわない。全角の数字・記号は半角にしてから比べる。
/// 桁の語で言い換えた数は、値で比べる（「3 billion」→「30億」、「150k」→「15万」、「1.5 million」→「150万」: 前は
/// 「3」が訳に無いとみなして、正しい訳を捨て、英語のまま残していた。2026-12-07 の Web ページの見出し）。
pub fn numbers_kept(src: &str, ja: &str) -> bool {
    let (scaled, rest) = scaled_numbers(src);
    if scaled.is_empty() {
        return digits_kept(src, ja) || values_kept(src, ja);
    }
    // 桁の語の付いた数は値で（「3 billion」→「3万」は、数字の並びでは「3」が残って見える）、ほかの数はこれまでどおり
    // 数字の並びで比べる（OCR が「15th」を「1 5th」と読んでも、並びなら「15」になる。値で比べると 1 と 5 になり、
    // 段落ごと訳を捨てていた: 2026-12-07 の Web ページ）
    let mut have = number_values(ja).0;
    let values_ok = scaled.into_iter().all(|n| match have.iter().position(|h| *h == n) {
        Some(i) => {
            have.swap_remove(i);
            true
        }
        None => false,
    });
    values_ok && digits_kept(&rest, ja)
}

/// 英語の桁の語の付いた数の値（`number_values` の決まり）と、その数を除いた残りの文。
fn scaled_numbers(src: &str) -> (Vec<i128>, String) {
    let chars: Vec<char> = src.chars().collect();
    let unit_en = |w: &str| match w {
        "k" | "K" | "thousand" | "thousands" => Some(1e3),
        "M" | "mn" | "million" | "millions" => Some(1e6),
        "B" | "bn" | "billion" | "billions" => Some(1e9),
        "T" | "tn" | "trillion" | "trillions" => Some(1e12),
        _ => None,
    };
    let (mut values, mut rest) = (Vec::new(), String::new());
    let mut i = 0;
    while i < chars.len() {
        if !chars[i].is_ascii_digit() || (i > 0 && (chars[i - 1].is_ascii_digit() || chars[i - 1] == '.')) {
            rest.push(chars[i]);
            i += 1;
            continue;
        }
        let start = i;
        let mut j = i;
        while j < chars.len()
            && (chars[j].is_ascii_digit()
                || (matches!(chars[j], ',' | '.') && chars.get(j + 1).is_some_and(|c| c.is_ascii_digit())))
        {
            j += 1;
        }
        let num: String = chars[start..j].iter().filter(|c| **c != ',').collect();
        let mut k = j;
        while k < chars.len() && chars[k] == ' ' {
            k += 1;
        }
        let word: String = chars[k..].iter().take_while(|c| c.is_ascii_alphabetic()).collect();
        match (num.parse::<f64>(), unit_en(&word)) {
            (Ok(n), Some(u)) => {
                values.push((n * u).round() as i128);
                i = k + word.chars().count();
            }
            _ => {
                rest.extend(&chars[start..j]);
                i = j;
            }
        }
    }
    (values, rest)
}

/// `numbers_kept` の、数字の並びで比べる方。
fn digits_kept(src: &str, ja: &str) -> bool {
    fn numbers(text: &str) -> Vec<String> {
        let half: String = text
            .chars()
            .map(|c| match c {
                '\u{ff10}'..='\u{ff19}' | '\u{ff0c}' | '\u{ff0e}' | '\u{ff0f}' | '\u{ff1a}' | '\u{ff05}' => {
                    char::from_u32(c as u32 - 0xfee0).unwrap()
                }
                c => c,
            })
            .collect();
        let mut out = Vec::new();
        for run in digit_runs(&half) {
            let cs: Vec<char> = run.chars().collect();
            // 3 桁ごとの「,」（後ろにちょうど 3 桁の数字が続く物）は外す
            let joined: String = (0..cs.len())
                .filter(|&i| {
                    !(cs[i] == ','
                        && cs[i + 1..].iter().take_while(|c| c.is_ascii_digit()).count() == 3)
                })
                .map(|i| cs[i])
                .collect();
            for n in joined.split(|c: char| !c.is_ascii_digit()).filter(|n| !n.is_empty()) {
                let t = n.trim_start_matches('0');
                out.push(if t.is_empty() { "0".to_string() } else { t.to_string() });
            }
        }
        out
    }
    let mut have = numbers(ja);
    numbers(src).into_iter().all(|n| match have.iter().position(|h| *h == n) {
        Some(i) => {
            have.swap_remove(i);
            true
        }
        None => false,
    })
}

/// `numbers_kept` の、値で比べる方: 原文の数の値（英語の桁の語 k・thousand・million・mn・M・billion・bn・B・
/// trillion・tn を掛けた値）が、どれも訳の数の値（千・万・億・兆を掛け、「3億5000万」のように続く物は足した値）に
/// ある（同じ数だけ）か。
fn values_kept(src: &str, ja: &str) -> bool {
    let mut have = number_values(ja).0;
    let want = number_values(src).0;
    !want.is_empty()
        && want.into_iter().all(|n| match have.iter().position(|h| *h == n) {
            Some(i) => {
                have.swap_remove(i);
                true
            }
            None => false,
        })
}

/// 文の中の数の値（桁の語・桁の字を掛けた値。小数は値にしてから整数に丸める）と、英語の桁の語があったか。
fn number_values(text: &str) -> (Vec<i128>, bool) {
    let half: Vec<char> = text
        .chars()
        .map(|c| match c {
            '\u{ff10}'..='\u{ff19}' | '\u{ff0c}' | '\u{ff0e}' => char::from_u32(c as u32 - 0xfee0).unwrap(),
            c => c,
        })
        .collect();
    let unit_ja = |c: char| match c {
        '千' => Some(1e3),
        '万' => Some(1e4),
        '億' => Some(1e8),
        '兆' => Some(1e12),
        _ => None,
    };
    let unit_en = |w: &str| match w {
        "k" | "K" | "thousand" | "thousands" => Some(1e3),
        // 小文字 1 字の m・b・t は単位（メートル・トン）のことが多いので、桁の語とみなさない
        "M" | "mn" | "million" | "millions" => Some(1e6),
        "B" | "bn" | "billion" | "billions" => Some(1e9),
        "T" | "tn" | "trillion" | "trillions" => Some(1e12),
        _ => None,
    };
    let mut out: Vec<i128> = Vec::new();
    let mut scaled = false;
    // 和文の「3億5000万」: 前の桁の字のすぐあとに続く、より小さい桁の数は足す
    let mut acc: Option<(f64, f64, usize)> = None; // (値, 最後の桁, 終わった位置)
    let mut i = 0;
    while i < half.len() {
        if !half[i].is_ascii_digit() {
            i += 1;
            continue;
        }
        let start = i;
        let mut num = String::new();
        let mut dot = false;
        while i < half.len() {
            let c = half[i];
            if c.is_ascii_digit() {
                num.push(c);
            } else if c == ',' && half[i + 1..].iter().take_while(|c| c.is_ascii_digit()).count() == 3 {
                // 3 桁ごとの「,」
            } else if c == '.' && !dot && half.get(i + 1).is_some_and(|c| c.is_ascii_digit()) {
                dot = true;
                num.push('.');
            } else {
                break;
            }
            i += 1;
        }
        let Ok(n) = num.parse::<f64>() else { continue };
        // 桁の字・桁の語（空白をはさんでよい）
        let mut j = i;
        while j < half.len() && half[j] == ' ' {
            j += 1;
        }
        let mut unit = 1.0;
        if let Some(u) = half.get(i).copied().and_then(unit_ja) {
            unit = u;
            i += 1;
        } else {
            let word: String = half[j..].iter().take_while(|c| c.is_ascii_alphabetic()).collect();
            if let Some(u) = unit_en(&word) {
                unit = u;
                scaled = true;
                i = j + word.chars().count();
            }
        }
        let value = n * unit;
        match acc {
            Some((total, last, end)) if end == start && unit < last => acc = Some((total + value, unit, i)),
            Some((total, _, _)) => {
                out.push(total.round() as i128);
                acc = Some((value, unit, i));
            }
            None => acc = Some((value, unit, i)),
        }
    }
    if let Some((total, _, _)) = acc {
        out.push(total.round() as i128);
    }
    (out, scaled)
}

/// 画面の札によく出る 1〜2 語の英語の、決まった訳（2026-11-16: 軽い翻訳モデルが札の語を文の語として訳した:
/// 「Dismiss」→「解雇」、「No」→「違う」、「Settings」→「舞台設定」）。意味が場面で変わる語（Save・Restart・Load）は
/// 入れない。大文字・小文字と、終わりの「:」「?」「!」「.」は見ない。当たらなければ None
pub fn ui_label(text: &str) -> Option<&'static str> {
    const LABELS: [(&str, &str); 26] = [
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
        if !chars[i].is_ascii_digit() {
            out.push(chars[i]);
            i += 1;
            continue;
        }
        let start = i;
        while i < chars.len()
            && (chars[i].is_ascii_digit()
                || (matches!(chars[i], ':' | '/' | '.' | ',')
                    && chars.get(i + 1).is_some_and(|c| c.is_ascii_digit())))
        {
            i += 1;
        }
        nums.push(chars[start..i].iter().collect::<String>());
        out.push(mark);
        out.push_str(&nums.len().to_string());
    }
    (!nums.is_empty()).then_some((out, mark, nums))
}

/// `mask_numbers` の目印を、訳 `ja` の中で元の数に戻す。目印が 1 つでも欠けた・余った訳は None（全角の目印も読む）。
pub fn unmask_numbers(ja: &str, mark: char, nums: &[String]) -> Option<String> {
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
    seen.iter().all(|&c| c == 1).then_some(out)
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
