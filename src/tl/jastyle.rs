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

#[cfg(test)]
mod tests {
    use super::*;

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
    }

    #[test]
    fn width_spacing_long_vowels() {
        assert_eq!(normalize("Wi-Fiに接続", "", "button", House::Ms), "Wi-Fi に接続");
        assert_eq!(normalize("保存しないでください", "Don't Save", "button", House::Ms), "保存しない");
        assert_eq!(normalize("再起動してください", "Restart", "menuitem", House::Ms), "再起動する");
        assert_eq!(normalize("保存しないでください。", "Please don't save.", "button", House::Ms), "保存しないでください。");
        assert_eq!(normalize("ＵＳＢメモリ", "", "text", House::Ms), "USB メモリ");
        // 訳の中の改行はなくす（英字どうしの間は空白）
        assert_eq!(normalize("嵐が甲板を襲い、\n船は沈み始めた。", "", "text", House::Ms), "嵐が甲板を襲い、船は沈み始めた。");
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
