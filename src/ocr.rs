//! OCR（Windows.Media.Ocr）。UI Automation で読めない文字（ターミナル・ゲーム・画像・独自描画）を、
//! 窓の取り込み画像から読む。
//!
//! 英語のエンジン（en-US が無ければ en-GB）を使う。日本語のエンジンは英語で誤りが多く 5〜6 倍遅い
//! （2026-10-03 実測: en-GB は UI 文字で CER 0〜4.6%、全画面 190 ms）。読んだ行は、同じ段落の行を
//! 幾何でまとめてから翻訳に回す（調査 B: DeepL は OCR 行を先に束ねると 79 → 93 点）。

use windows::core::{Result, HSTRING};
use windows::Globalization::Language;
use windows::Graphics::Imaging::{BitmapPixelFormat, SoftwareBitmap};
use windows::Media::Ocr::OcrEngine;
use windows::Security::Cryptography::CryptographicBuffer;

use crate::geom::Rect;

/// 読んだ 1 行。座標は渡した絵の中の px。
#[derive(Clone, Debug)]
pub struct Line {
    pub text: String,
    pub rect: Rect,
}

pub struct Ocr {
    engine: OcrEngine,
    pub language: String,
}

impl Ocr {
    /// 英語の OCR エンジンを作る。英語が入っていなければエラー。
    pub fn new() -> Result<Self> {
        for tag in ["en-US", "en-GB", "en"] {
            let lang = Language::CreateLanguage(&HSTRING::from(tag))?;
            if OcrEngine::IsLanguageSupported(&lang)? {
                if let Ok(engine) = OcrEngine::TryCreateFromLanguage(&lang) {
                    return Ok(Self { engine, language: tag.to_string() });
                }
            }
        }
        Err(windows::core::Error::new(
            windows::core::HRESULT(0x80004005u32 as i32),
            "英語の OCR が入っていません（設定 > 時刻と言語 > 言語 で英語を追加）",
        ))
    }

    /// BGRA（上から下）の絵を読む。
    pub fn read(&self, bgra: &[u8], w: u32, h: u32) -> Result<Vec<Line>> {
        let max = OcrEngine::MaxImageDimension()?;
        if w == 0 || h == 0 || w > max || h > max {
            return Ok(Vec::new());
        }
        let buffer = CryptographicBuffer::CreateFromByteArray(bgra)?;
        let bitmap = SoftwareBitmap::CreateCopyFromBuffer(&buffer, BitmapPixelFormat::Bgra8, w as i32, h as i32)?;
        let result = self.engine.RecognizeAsync(&bitmap)?.get()?;
        let mut lines = Vec::new();
        for line in result.Lines()? {
            let (mut x0, mut y0, mut x1, mut y1) = (f32::MAX, f32::MAX, f32::MIN, f32::MIN);
            let mut words = Vec::new();
            for word in line.Words()? {
                let r = word.BoundingRect()?;
                x0 = x0.min(r.X);
                y0 = y0.min(r.Y);
                x1 = x1.max(r.X + r.Width);
                y1 = y1.max(r.Y + r.Height);
                words.push(word.Text()?.to_string());
            }
            if words.is_empty() {
                continue;
            }
            let rect = Rect {
                x: x0.floor() as i32,
                y: y0.floor() as i32,
                w: (x1.ceil() - x0.floor()) as i32,
                h: (y1.ceil() - y0.floor()) as i32,
            };
            lines.push(Line { text: words.join(" "), rect });
        }
        Ok(lines)
    }
}

/// 数と単位だけの行か（訳さずに残す: ゲームの数値の欄「45/min」「x2」「12.5 s」「+15 HP」）。数字があり、字は単位らしい
/// 短い語（4 字以下）が 1 つだけ。「45/min」を訳して「451分」と描いていた。
pub fn looks_like_value(text: &str) -> bool {
    let t = text.trim();
    if !t.chars().any(|c| c.is_ascii_digit()) {
        return false;
    }
    let words: Vec<&str> = t.split(|c: char| !c.is_ascii_alphabetic()).filter(|w| !w.is_empty()).collect();
    words.len() <= 1
        && words.iter().all(|w| w.len() <= 4)
        && t.chars().all(|c| c.is_ascii_alphanumeric() || " .,:/%+-*()~".contains(c) || c == '×')
}

/// コマンド・パス・コードだけの行か（訳さずに残す。ターミナルでよく出る）。
pub fn looks_like_code(text: &str) -> bool {
    let t = text.trim();
    // シェルのプロンプト
    let prompt = t.starts_with("PS ") && t.contains(":\\")
        || t.starts_with("$ ")
        || t.starts_with("> ")
        || t.starts_with("C:\\")
        || t.starts_with("~/")
        || t.starts_with("./");
    // コンパイラの診断の左の溝（「   | ^^^^^ help: …」「42 | let x = …」）
    let gutter = t.starts_with('|')
        || t.split_once('|').is_some_and(|(n, _)| !n.is_empty() && n.trim().chars().all(|c| c.is_ascii_digit()));
    if prompt || gutter {
        return true;
    }
    // コードらしい形: 行末が ; { }、または () :: => -> == != を含む
    if t.ends_with([';', '{', '}']) || ["()", "::", "=>", "->", "==", "!="].iter().any(|p| t.contains(p)) {
        return true;
    }
    let total = t.chars().filter(|c| !c.is_whitespace()).count().max(1);
    let symbols = t.chars().filter(|c| "{}[]=<>|&*#$\\/_`~^%@".contains(*c)).count();
    let words = t.split_whitespace().count();
    // コードの記号が多いか、空白の無い長い塊（パス・URL・識別子）だけ
    symbols * 100 >= total * 15 || (words <= 2 && total >= 16 && t.contains(['/', '\\', '_', '.', '=']))
}

/// Windows の OCR が 1 行を 2 つに分けた所をつなぐ（引用符・省略記号のあとの広めの空白で分けることがある:
/// 「I can't...」と「remember a thing.」）。同じ行の高さで、右の切れ端が小文字で始まるか、左が「,」「...」で
/// 終わり、隙間が行の高さの 2 倍以内のとき。右が大文字で始まる切れ端（同じ行に並んだ札・メニュー）はつながない。
/// 戻り値はつないだ行と、つないだ数。
pub fn join_row_continuations(lines: Vec<Line>) -> (Vec<Line>, usize) {
    let mut sorted = lines;
    sorted.sort_by_key(|l| (l.rect.y + l.rect.h / 2, l.rect.x));
    let mut out: Vec<Line> = Vec::new();
    let mut joined = 0;
    for l in sorted {
        let next = out.iter_mut().rev().take(8).find(|a| {
            let overlap = (a.rect.y + a.rect.h).min(l.rect.y + l.rect.h) - a.rect.y.max(l.rect.y);
            let h = a.rect.h.min(l.rect.h).max(1);
            let gap = l.rect.x - (a.rect.x + a.rect.w);
            let first = l.text.trim_start_matches(['"', '\'', '\u{201c}', '\u{2018}', '(']).chars().next();
            let prev = a.text.trim_end();
            let cont = first.is_some_and(char::is_lowercase)
                || prev.ends_with(',')
                || prev.ends_with("...")
                || prev.ends_with('\u{2026}');
            overlap * 10 >= h * 6 && gap >= 0 && gap <= 2 * a.rect.h.max(l.rect.h) && cont
        });
        match next {
            Some(a) => {
                a.text = format!("{} {}", a.text.trim_end(), l.text.trim_start());
                a.rect = union(a.rect, l.rect);
                joined += 1;
            }
            None => out.push(l),
        }
    }
    (out, joined)
}

/// 2 つの矩形を囲む矩形。
pub fn union(a: Rect, b: Rect) -> Rect {
    let (x0, y0) = (a.x.min(b.x), a.y.min(b.y));
    let (x1, y1) = ((a.x + a.w).max(b.x + b.w), (a.y + a.h).max(b.y + b.h));
    Rect { x: x0, y: y0, w: x1 - x0, h: y1 - y0 }
}

/// 同じ段落の行をまとめる（調査 B の ocrgroup.py と同じ規則に、揃え方を足した）:
/// 同じ列（左端・中心・右端のどれかの差が 0.6 行高以内）、次の行が 1.45 行高以内に始まる、前の行が文で終わって
/// いない（終わっていても、次が小文字で始まるか、前がハイフン・カンマで終わるなら続き）。
/// 中央・右揃え（ゲームの対話・字幕・選択肢）は左端がそろわないので、左端だけで見ると 1 行ずつ別の文になり、
/// 行ごとに訳して大きさも地もばらばらになっていた（architecture-next §17・M6）。ただし中央揃えで並んだメニューの
/// 項目をつながないよう、中央・右だけでそろうときは、続きの印があるか、前の行が 5 語以上で文で終わっていないこと。
pub fn group(lines: &[Line]) -> Vec<Vec<Line>> {
    let mut sorted: Vec<&Line> = lines.iter().collect();
    sorted.sort_by_key(|l| (l.rect.y, l.rect.x));
    let mut groups: Vec<Vec<Line>> = Vec::new();
    for l in sorted {
        let h = l.rect.h as f32;
        let mut placed = false;
        for g in groups.iter_mut() {
            let last = g.last().expect("groups are never empty");
            let (a, b) = (last.rect, l.rect);
            let dy = (b.y - a.y) as f32;
            let lh = a.h.max(b.h) as f32;
            let near = |p: i32, q: i32| ((p - q).abs() as f32) <= 0.6 * lh;
            let left = near(a.x, b.x);
            // 中心の差（2 倍の座標で比べる）
            let centre = ((2 * a.x + a.w - 2 * b.x - b.w).abs() as f32) <= 1.2 * lh;
            let right = near(a.x + a.w, b.x + b.w);
            let prev = last.text.trim_end();
            let ends = prev.ends_with(['.', '!', '?', ':']) && !prev.ends_with("...");
            let cont = l.text.chars().next().is_some_and(|c| c.is_lowercase()) || prev.ends_with(['-', ',']);
            // 1〜2 語の行（名前・見出し・ラベル）のあとに大文字で始まる行が来たら別の文（チャットの名前と本文）
            let label = prev.split_whitespace().count() <= 2 && !cont;
            let column = left || ((centre || right) && (cont || prev.split_whitespace().count() >= 5));
            if column && !label && dy > 0.0 && dy <= 1.45 * lh + 4.0 && (!ends || cont) && (h - lh).abs() <= 0.35 * lh {
                g.push(l.clone());
                placed = true;
                break;
            }
        }
        if !placed {
            groups.push(vec![l.clone()]);
        }
    }
    groups.sort_by_key(|g| (g[0].rect.y / 40, g[0].rect.x));
    groups
}

/// Web ページの OCR では、リンク色などの書式境界で同じ見た目の行が複数の枠に分かれることがある。
/// 近接して同じ高さにある枠を先に一行へまとめ、その後に折り返し行を段落化する。
pub fn group_web(lines: &[Line]) -> Vec<Vec<Line>> {
    let mut sorted: Vec<&Line> = lines.iter().collect();
    sorted.sort_by_key(|l| (l.rect.y, l.rect.x));
    let mut rows: Vec<Line> = Vec::new();
    for line in sorted {
        let row = rows.iter_mut().rev().find(|row| {
            let overlap = (row.rect.y + row.rect.h).min(line.rect.y + line.rect.h) - row.rect.y.max(line.rect.y);
            let min_h = row.rect.h.min(line.rect.h).max(1);
            let gap = line.rect.x - (row.rect.x + row.rect.w);
            overlap * 2 >= min_h && gap >= 0 && gap <= row.rect.h.max(line.rect.h) * 2
        });
        if let Some(row) = row {
            append_inline(&mut row.text, &line.text);
            let x0 = row.rect.x.min(line.rect.x);
            let y0 = row.rect.y.min(line.rect.y);
            let x1 = (row.rect.x + row.rect.w).max(line.rect.x + line.rect.w);
            let y1 = (row.rect.y + row.rect.h).max(line.rect.y + line.rect.h);
            row.rect = Rect { x: x0, y: y0, w: x1 - x0, h: y1 - y0 };
        } else {
            rows.push(line.clone());
        }
    }
    group(&rows)
}

fn append_inline(out: &mut String, text: &str) {
    let text = text.trim();
    if text.is_empty() {
        return;
    }
    let attaches_left = text.starts_with(['.', ',', ';', ':', '!', '?', '%', ')', ']', '}', '\'', '’', '”']);
    if !out.is_empty() && !attaches_left && !out.ends_with(['-', '‐', '‑']) {
        out.push(' ');
    }
    out.push_str(text);
}

/// ターミナルの行をまとめる。ターミナルの出力は 1 行 1 件のログが多いので、折り返された行だけをつなぐ:
/// 同じ列で次の行がすぐ下にあり、前の行が見えている中でいちばん長い行の 6 割以上あって文で終わっていないか、
/// 次の行が小文字で始まるか、前の行がハイフン・カンマで終わるとき。
pub fn group_wrapped(lines: &[Line]) -> Vec<Vec<Line>> {
    let widest = lines.iter().map(|l| l.rect.w).max().unwrap_or(0) as f32;
    let mut groups: Vec<Vec<Line>> = Vec::new();
    let mut sorted: Vec<&Line> = lines.iter().collect();
    sorted.sort_by_key(|l| (l.rect.y, l.rect.x));
    for l in sorted {
        if let Some(g) = groups.last_mut() {
            let last = g.last().expect("groups are never empty");
            let lh = last.rect.h.max(l.rect.h) as f32;
            let dy = (l.rect.y - last.rect.y) as f32;
            let same_column = ((last.rect.x - l.rect.x).abs() as f32) <= 0.6 * lh;
            let prev = last.text.trim_end();
            let ends = prev.ends_with(['.', '!', '?', ':']) && !prev.ends_with("...");
            let wrapped = last.rect.w as f32 >= 0.6 * widest && !ends;
            let cont = l.text.chars().next().is_some_and(|c| c.is_lowercase()) || prev.ends_with(['-', ',']);
            if same_column && dy > 0.0 && dy <= 1.45 * lh + 4.0 && (wrapped || cont) {
                g.push(l.clone());
                continue;
            }
        }
        groups.push(vec![l.clone()]);
    }
    groups
}

/// まとめた行をつなげた文。行末のハイフンで切れた単語はつなぐ（Whisper- / ing → Whispering）。
pub fn join(group: &[Line]) -> String {
    let mut out = String::new();
    for l in group {
        let t = l.text.trim();
        if out.ends_with('-') && t.chars().next().is_some_and(|c| c.is_lowercase()) {
            out.pop();
            out.push_str(t);
        } else {
            if !out.is_empty() {
                out.push(' ');
            }
            out.push_str(t);
        }
    }
    out
}

#[cfg(test)]
mod tests {
    #[test]
    fn numbers_with_a_unit_are_not_translated() {
        for t in ["45/min", "x2", "12.5 s", "+15 HP", "100%", "3 / 10", "1,200 G"] {
            assert!(looks_like_value(t), "{t}");
        }
        for t in ["Level 5 boss", "Max Energy", "Save 2 files", "Wave 3 of 10"] {
            assert!(!looks_like_value(t), "{t}");
        }
    }

    use super::*;

    fn line(text: &str, x: i32, y: i32) -> Line {
        Line { text: text.into(), rect: Rect { x, y, w: 300, h: 18 } }
    }

    #[test]
    fn code_lines_are_left_alone() {
        assert!(looks_like_code(r"PS C:\Profiles\example> cargo build --release"));
        assert!(looks_like_code("$ git status"));
        assert!(looks_like_code(r"C:\Profiles\example\dev\kasane\target\release\kasane.exe"));
        assert!(looks_like_code("fn main() { println!(\"{}\", x); }"));
        assert!(!looks_like_code("Compiling kasane v0.1.0 finished in 3.2 s"));
        assert!(looks_like_code("| ^^^^^ help: if this is intentional, prefix it with an underscore: `_count`"));
        assert!(looks_like_code("42 | let count = items.len()"));
        assert!(!looks_like_code("Sizes: small | medium | large"));
        assert!(!looks_like_code("Save changes to Untitled?"));
        assert!(!looks_like_code("Don't show this again"));
    }

    #[test]
    fn terminal_lines_join_only_when_wrapped() {
        let l = |text: &str, x, y, w| Line { text: text.into(), rect: Rect { x, y, w, h: 24 } };
        let lines = vec![
            l("Compiling serde v1.0.210", 120, 0, 288),
            l("Compiling project v0.1.0 (C:\\dev\\project)", 120, 24, 564),
            l("The variable count is never used, so the compiler suggests renaming it", 87, 100, 840),
            l("to _count or removing it. Nothing else needs your attention right now.", 87, 124, 840),
            l("On branch main", 87, 200, 168),
            l("Your branch is ahead of 'origin/main' by 2 commits.", 87, 224, 612),
        ];
        let texts: Vec<String> = group_wrapped(&lines).iter().map(|g| join(g)).collect();
        assert_eq!(texts.len(), 5, "{texts:?}");
        assert!(texts[2].starts_with("The variable count") && texts[2].ends_with("right now."));
        assert_eq!(texts[3], "On branch main");
    }

    #[test]
    fn groups_paragraph_lines_and_keeps_columns_apart() {
        let lines = vec![
            line("The export couldn't be finished because the", 20, 100),
            line("destination folder is read-only.", 20, 122),
            line("Gold: 40", 600, 100),
            line("Choose another folder.", 20, 150),
            line("Toby", 20, 200),
            line("I still need two more potions before we go.", 20, 222),
            line("Whisper-", 20, 300),
            line("ing Woods", 20, 322),
        ];
        let g = group(&lines);
        let texts: Vec<String> = g.iter().map(|g| join(g)).collect();
        assert!(
            texts.contains(&"The export couldn't be finished because the destination folder is read-only.".to_string())
        );
        assert!(texts.contains(&"Gold: 40".to_string()));
        assert!(
            texts.contains(&"Choose another folder.".to_string()),
            "a new sentence after a full stop starts a new unit"
        );
        assert!(texts.contains(&"Whispering Woods".to_string()));
        assert!(texts.contains(&"Toby".to_string()), "a name line stays apart from the message: {texts:?}");
    }

    #[test]
    fn a_line_ocr_split_after_an_ellipsis_is_joined_again() {
        let at = |text: &str, x: i32, w: i32| Line { text: text.into(), rect: Rect { x, y: 100, w, h: 20 } };
        // 「I can't...」と「remember a thing.」: 右が小文字で始まる
        let (lines, n) = join_row_continuations(vec![at("remember a thing.", 160, 150), at("I can't...", 40, 100)]);
        assert_eq!(n, 1);
        assert_eq!(lines[0].text, "I can't... remember a thing.");
        assert_eq!(lines[0].rect, Rect { x: 40, y: 100, w: 270, h: 20 });
        // 同じ行に並んだ札（大文字で始まる）・離れすぎた切れ端はつながない
        assert_eq!(join_row_continuations(vec![at("File", 0, 30), at("Edit", 50, 30)]).1, 0);
        assert_eq!(join_row_continuations(vec![at("Money,", 0, 50), at("and more", 200, 60)]).1, 0);
        // 別の行（高さが重ならない）はつながない
        let below = Line { text: "and so on".into(), rect: Rect { x: 150, y: 130, w: 80, h: 20 } };
        assert_eq!(join_row_continuations(vec![at("Wait,", 40, 100), below]).1, 0);
    }

    #[test]
    fn web_ocr_merges_inline_runs_before_grouping_paragraphs() {
        let l = |text: &str, x, y, w| Line { text: text.into(), rect: Rect { x, y, w, h: 24 } };
        let lines = vec![
            l("The first known habitation", 100, 100, 250),
            l("of the", 355, 100, 58),
            l("archipelago,", 420, 100, 95),
            l("dates to the", 522, 100, 100),
            l("Upper Paleolithic, with the", 100, 128, 270),
            l("beginning of the", 378, 128, 155),
            l("Japanese Paleolithic.", 542, 128, 210),
        ];
        let groups = group_web(&lines);
        assert_eq!(groups.len(), 1);
        assert_eq!(
            join(&groups[0]),
            "The first known habitation of the archipelago, dates to the Upper Paleolithic, with the beginning of the Japanese Paleolithic."
        );
        assert_eq!(groups[0].len(), 2, "one OCR box per visual line");
    }

    #[test]
    fn web_ocr_does_not_merge_distant_columns() {
        let l = |text: &str, x| Line { text: text.into(), rect: Rect { x, y: 100, w: 100, h: 24 } };
        let groups = group_web(&[l("Left column text", 100), l("Right column text", 500)]);
        assert_eq!(groups.len(), 2);
    }

    #[test]
    fn centred_dialogue_is_one_paragraph_but_centred_menus_are_not() {
        // ゲームの対話（中央揃え、行送り 1.1 行高）。2 行目は小文字で始まる続き、最後の短い行は別の文
        let c = |text: &str, w: i32, y: i32| Line { text: text.into(), rect: Rect { x: 960 - w / 2, y, w, h: 36 } };
        let lines = vec![
            c("You quicken your pace and try to bypass him. As you pass him, he suddenly pushes you away", 1500, 800),
            c("and sprints out of the alley. You got slightly hurt when you were pushed against the wall.", 1460, 840),
            c("Health-20", 150, 880),
            // 中央揃えのメニュー（項目ごとに別）
            c("Return to main menu", 330, 980),
            c("Quit to desktop", 260, 1020),
            c("Load the last saved game", 400, 1060),
        ];
        let texts: Vec<String> = group(&lines).iter().map(|g| join(g)).collect();
        assert!(texts.iter().any(|t| t.starts_with("You quicken") && t.ends_with("against the wall.")), "{texts:?}");
        assert!(texts.contains(&"Health-20".to_string()));
        for item in ["Return to main menu", "Quit to desktop", "Load the last saved game"] {
            assert!(texts.contains(&item.to_string()), "{item}: {texts:?}");
        }
        // 2 つ並んだ選択肢のボタン（どちらも 2 行、中央揃え）: ボタンごとに 1 つ
        let b =
            |text: &str, cx: i32, w: i32, y: i32| Line { text: text.into(), rect: Rect { x: cx - w / 2, y, w, h: 50 } };
        let lines = vec![
            b("Maintaining health is the most", 590, 680, 1010),
            b("important thing.", 590, 360, 1060),
            b("Maintaining health is the most", 1570, 680, 1010),
            b("important thing.", 1570, 360, 1060),
        ];
        let g = group(&lines);
        assert_eq!(g.len(), 2, "{:?}", g.iter().map(|g| join(g)).collect::<Vec<_>>());
        assert!(g.iter().all(|g| join(g) == "Maintaining health is the most important thing."));
    }
}
