
use std::io::Write;

use serde_json::json;

use crate::k2::{self, ReadLine};
use crate::ocr;

/// 書き出す行の幅の上限（R1 の入力の幅）
const MAX_W: usize = k2::reader::LINE_W;

pub fn run(args: &[String]) -> i32 {
    let (Some(list), Some(out)) = (args.first(), args.get(1)) else {
        eprintln!("使い方: kasane r1data <一覧の txt> <出力フォルダ>");
        return 2;
    };
    let Ok(list) = std::fs::read_to_string(list) else {
        eprintln!("一覧を読めません: {list}");
        return 1;
    };
    let out = std::path::PathBuf::from(out);
    for d in ["agree", "disagree"] {
        if std::fs::create_dir_all(out.join(d)).is_err() {
            eprintln!("出力フォルダを作れません");
            return 1;
        }
    }
    let _ =
        unsafe { windows::Win32::System::Com::CoInitializeEx(None, windows::Win32::System::Com::COINIT_MULTITHREADED) };
    let mut det = match k2::Detector::open() {
        Ok(d) => d,
        Err(e) => {
            eprintln!("K2 を開けません: {e}");
            return 1;
        }
    };
    if !det.can_read() {
        eprintln!("R1 がありません");
        return 1;
    }
    let engine = match ocr::Ocr::new() {
        Ok(e) => e,
        Err(e) => {
            eprintln!("OCR を開けません: {e}");
            return 1;
        }
    };
    let Ok(mut jsonl) = std::fs::OpenOptions::new().create(true).append(true).open(out.join("lines.jsonl")) else {
        eprintln!("lines.jsonl を開けません");
        return 1;
    };
    let paths: Vec<&str> = list.lines().map(str::trim).filter(|l| !l.is_empty()).collect();
    let (mut agree, mut disagree, mut done) = (0usize, 0usize, 0usize);
    let started = std::time::Instant::now();
    for (n, path) in paths.iter().enumerate() {
        let Some((bgra, w, h)) = load(path) else { continue };
        let app = std::path::Path::new(path)
            .ancestors()
            .nth(2)
            .and_then(|p| p.file_name())
            .map(|s| s.to_string_lossy().to_string())
            .unwrap_or_default();
        let stem = format!("{}_{}", app.replace(' ', "_"), std::path::Path::new(path).file_stem().map(|s| s.to_string_lossy()).unwrap_or_default());
        let Ok((lines, _)) = det.detect(&bgra, w, h) else { continue };
        let lines: Vec<_> =
            lines.into_iter().filter(|l| l.score >= k2::MIN_SCORE && l.script == k2::decode::Script::Latin).collect();
        if lines.is_empty() {
            done += 1;
            continue;
        }
        let ask: Vec<ReadLine> = lines.iter().map(ReadLine::of).collect();
        let Ok(readings) = det.read(&bgra, w, h, &ask) else { continue };
        let Ok((_, words)) = engine.read_words(&bgra, w as u32, h as u32) else { continue };
        let words: Vec<&ocr::Word> = words.iter().flatten().collect();
        for (i, (l, r)) in lines.iter().zip(&readings).enumerate() {
            let xs: Vec<f32> = l.quad_window.iter().map(|p| p[0]).collect();
            let ys: Vec<f32> = l.quad_window.iter().map(|p| p[1]).collect();
            let pad = 0.3 * l.x_height_window;
            let (x0, x1) = (xs.iter().copied().fold(f32::MAX, f32::min) - pad, xs.iter().copied().fold(f32::MIN, f32::max) + pad);
            let (y0, y1) = (ys.iter().copied().fold(f32::MAX, f32::min), ys.iter().copied().fold(f32::MIN, f32::max));
            let mut on: Vec<&&ocr::Word> = words
                .iter()
                .filter(|w| {
                    let (cx, cy) = (w.rect.x as f32 + w.rect.w as f32 / 2.0, w.rect.y as f32 + w.rect.h as f32 / 2.0);
                    cx >= x0 && cx < x1 && cy >= y0 && cy < y1
                })
                .collect();
            on.sort_by_key(|w| w.rect.x);
            let ocr_text = squash(&on.iter().map(|w| w.text.as_str()).collect::<Vec<_>>().join(" "));
            let r1_text = squash(&r.text);
            if r1_text.chars().filter(|c| c.is_ascii_alphabetic()).count() < 2 && ocr_text.is_empty() {
                continue;
            }
            let (rgb, cw) = k2::reader::rectify(&bgra, w, h, l.baseline_window, l.x_height_window);
            let same = !r1_text.is_empty()
                && r1_text == ocr_text
                && r1_text.chars().all(|c| c.is_ascii() && !c.is_ascii_control())
                && l.angle_deg.abs() < 2.0;
            let base = serde_json::Map::from_iter([
                ("src".to_string(), json!(path)),
                ("app".to_string(), json!(app)),
                ("xh".to_string(), json!((l.x_height_window * 100.0).round() / 100.0)),
                ("r1".to_string(), json!(r1_text)),
                ("r1_mean".to_string(), json!((r.mean_conf() * 1000.0).round() / 1000.0)),
                ("r1_min".to_string(), json!((r.min_conf() * 1000.0).round() / 1000.0)),
                ("ocr".to_string(), json!(ocr_text)),
            ]);
            if same {
                // 字の位置（窓の x）を、正面の絵の x にする（ほぼ水平の行だけを採っている）
                let s = k2::reader::LINE_H as f32 / (2.15 * l.x_height_window.max(1e-3));
                let b0 = l.baseline_window[0][0];
                let chars: Vec<char> = r.text.chars().collect();
                let col = |k: usize| ((r.xs.get(k).copied().unwrap_or(b0) - b0) * s).max(0.0);
                for (k, (a, b)) in split(&chars, &col, cw).into_iter().enumerate() {
                    let text: String = chars[a..b].iter().collect::<String>().trim().to_string();
                    if text.chars().filter(|c| c.is_ascii_alphabetic()).count() < 2 {
                        continue;
                    }
                    // 切る所は、前後の字の間（字の位置は CTC の山なので、少し左に寄る）
                    let left = if a == 0 { 0 } else { ((col(a - 1) + col(a)) / 2.0) as usize };
                    let right = if b >= chars.len() { cw } else { (((col(b - 1) + col(b)) / 2.0) as usize + 4).min(cw) };
                    if right <= left + 8 || right - left > MAX_W {
                        continue;
                    }
                    let name = format!("agree/{stem}_{i}_{k}.png");
                    if write_png(&out.join(&name), &rgb, cw, left, right) {
                        let mut rec = base.clone();
                        rec.insert("file".into(), json!(name));
                        rec.insert("text".into(), json!(text));
                        rec.insert("w".into(), json!(right - left));
                        let _ = writeln!(jsonl, "{}", serde_json::Value::Object(rec));
                        agree += 1;
                    }
                }
            } else if cw <= MAX_W {
                let name = format!("disagree/{stem}_{i}.png");
                if write_png(&out.join(&name), &rgb, cw, 0, cw) {
                    let mut rec = base.clone();
                    rec.insert("file".into(), json!(name));
                    rec.insert("w".into(), json!(cw));
                    let _ = writeln!(jsonl, "{}", serde_json::Value::Object(rec));
                    disagree += 1;
                }
            }
        }
        done += 1;
        if (n + 1) % 50 == 0 {
            println!(
                "{} / {} 枚（{:.0} 秒）: 一致 {agree} 行、食い違い {disagree} 行",
                n + 1,
                paths.len(),
                started.elapsed().as_secs_f32()
            );
        }
    }
    println!("おわり: {done} 枚、一致 {agree} 行、食い違い {disagree} 行（{:.0} 秒）", started.elapsed().as_secs_f32());
    0
}

/// 空白の続きを 1 つに、前後の空白を除く
fn squash(t: &str) -> String {
    t.split_whitespace().collect::<Vec<_>>().join(" ")
}

/// 字の並びを、正面の絵の幅 `MAX_W` 以内の区間（字の番号の [a, b)）に、空白のところで切る。1 つの語が長すぎれば、その語は捨てる
fn split(chars: &[char], col: &dyn Fn(usize) -> f32, width: usize) -> Vec<(usize, usize)> {
    if width <= MAX_W {
        return vec![(0, chars.len())];
    }
    let limit = MAX_W as f32 - 16.0;
    let mut out = Vec::new();
    let mut start = 0;
    while start < chars.len() {
        let origin = if start == 0 { 0.0 } else { col(start) };
        let mut end = start;
        let mut last_space = None;
        while end < chars.len() && col(end) - origin < limit {
            if chars[end] == ' ' {
                last_space = Some(end);
            }
            end += 1;
        }
        if end >= chars.len() {
            out.push((start, chars.len()));
            break;
        }
        match last_space {
            Some(s) if s > start => {
                out.push((start, s));
                start = s + 1;
            }
            _ => {
                // 1 語が長すぎる: 次の空白まで飛ばす
                start = chars[end..].iter().position(|&c| c == ' ').map(|p| end + p + 1).unwrap_or(chars.len());
            }
        }
    }
    out
}

/// 窓の絵（PNG か BMP）を BGRA にする
fn load(path: &str) -> Option<(Vec<u8>, usize, usize)> {
    if path.to_lowercase().ends_with(".bmp") {
        return crate::read_bmp(path);
    }
    let decoder = png::Decoder::new(std::io::BufReader::new(std::fs::File::open(path).ok()?));
    let mut reader = decoder.read_info().ok()?;
    let mut buf = vec![0; reader.output_buffer_size()?];
    let info = reader.next_frame(&mut buf).ok()?;
    if info.bit_depth != png::BitDepth::Eight {
        return None;
    }
    let ch = match info.color_type {
        png::ColorType::Rgb => 3,
        png::ColorType::Rgba => 4,
        _ => return None,
    };
    let bgra = buf[..info.buffer_size()].chunks_exact(ch).flat_map(|p| [p[2], p[1], p[0], 255]).collect();
    Some((bgra, info.width as usize, info.height as usize))
}

/// RGB の正面の行（高さ 32、幅 `w`）の列 [a, b) を PNG に書く
fn write_png(path: &std::path::Path, rgb: &[u8], w: usize, a: usize, b: usize) -> bool {
    let h = k2::reader::LINE_H;
    let mut cut = Vec::with_capacity((b - a) * h * 3);
    for y in 0..h {
        cut.extend_from_slice(&rgb[(y * w + a) * 3..(y * w + b) * 3]);
    }
    let Some(png) = crate::clip::encode(&cut, (b - a) as u32, h as u32) else { return false };
    std::fs::write(path, png).is_ok()
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn long_lines_are_split_at_spaces_within_the_width() {
        let text: Vec<char> = "alpha beta gamma delta epsilon zeta".chars().collect();
        // 1 字 20 px: 全部で 700 px
        let col = |k: usize| k as f32 * 20.0;
        let parts = split(&text, &col, 700);
        assert!(parts.len() >= 2, "{parts:?}");
        for (a, b) in &parts {
            assert!(col(b.saturating_sub(1)) - col(*a) < MAX_W as f32, "{a}..{b}");
            assert_ne!(text[*a], ' ');
        }
        // 幅に収まる行はそのまま
        assert_eq!(split(&text, &col, 400), vec![(0, text.len())]);
    }
}
