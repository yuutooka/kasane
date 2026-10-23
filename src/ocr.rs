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

/// 同じ段落の行をまとめる（調査 B の ocrgroup.py と同じ規則）:
/// 同じ列（左端の差が 0.6 行高以内）、次の行が 1.45 行高以内に始まる、前の行が文で終わっていない
/// （終わっていても、次が小文字で始まるか、前がハイフン・カンマで終わるなら続き）。
pub fn group(lines: &[Line]) -> Vec<Vec<Line>> {
    let mut sorted: Vec<&Line> = lines.iter().collect();
    sorted.sort_by_key(|l| (l.rect.y, l.rect.x));
    let mut groups: Vec<Vec<Line>> = Vec::new();
    for l in sorted {
        let h = l.rect.h as f32;
        let mut placed = false;
        for g in groups.iter_mut() {
            let last = g.last().expect("groups are never empty");
            let dx = (last.rect.x - l.rect.x).abs() as f32;
            let dy = (l.rect.y - last.rect.y) as f32;
            let lh = last.rect.h.max(l.rect.h) as f32;
            let prev = last.text.trim_end();
            let ends = prev.ends_with(['.', '!', '?', ':']) && !prev.ends_with("...");
            let cont = l.text.chars().next().is_some_and(|c| c.is_lowercase()) || prev.ends_with(['-', ',']);
            // 1〜2 語の行（名前・見出し・ラベル）のあとに大文字で始まる行が来たら別の文（チャットの名前と本文）
            let label = prev.split_whitespace().count() <= 2 && !cont;
            if dx <= 0.6 * lh
                && !label
                && dy > 0.0
                && dy <= 1.45 * lh + 4.0
                && (!ends || cont)
                && (h - lh).abs() <= 0.35 * lh
            {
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
}
