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
pub fn numbers_kept(src: &str, ja: &str) -> bool {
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

#[cfg(test)]
mod tests {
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
