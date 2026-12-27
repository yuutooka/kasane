use crate::geom::Rect;
use crate::k2::decode::Script;
use crate::ocr;
use serde_json::{json, Value};
use std::collections::{HashMap, HashSet};
use std::io::{BufRead, BufReader, Read, Write};
use std::path::PathBuf;

const SCHEMA: &str = "kasane_eval/0.1";
/// 升の左右に足す幅（x 高さに対する割合）。字の位置はこの幅の中なら、その升の字とみなす
const PAD: f32 = 0.3;

fn dir() -> PathBuf {
    crate::panel::dir().join("eval")
}

pub fn run(args: &[String]) -> i32 {
    let rest = &args[1.min(args.len())..];
    match args.first().map(String::as_str) {
        Some("build") => build(rest),
        Some("read") => read_all(rest),
        Some("label") => label(rest),
        Some("score") => score(rest),
        _ => {
            eprintln!("使い方: kasane eval build [--n 300] | read [--limit N] | label [--port N] | score");
            2
        }
    }
}

// ---------------------------------------------------------------- build

/// ゲームでない窓（ブラウザ・エディタ・チャット・端末・設定）。ほかはゲームとみなす。
const NOT_GAMES: [&str; 16] = [
    "chrome.exe",
    "arc.exe",
    "msedge.exe",
    "firefox.exe",
    "opencode.exe",
    "applicationframehost.exe",
    "steamwebhelper.exe",
    "chatgpt.exe",
    "claude.exe",
    "fleet.exe",
    "idea64.exe",
    "qview.exe",
    "powertoys.settings.exe",
    "discord.exe",
    "overwolf.exe",
    "pwsh.exe",
];

struct Candidate {
    time: u64,
    png: PathBuf,
    id: String,
    texts: HashSet<String>,
}

fn arg<T: std::str::FromStr>(args: &[String], name: &str) -> Option<T> {
    args.iter().position(|a| a == name).and_then(|i| args.get(i + 1)).and_then(|v| v.parse().ok())
}

fn build(args: &[String]) -> i32 {
    let n: usize = arg(args, "--n").unwrap_or(300);
    let learn = crate::panel::dir().join("learn");
    let mut by_app: HashMap<String, Vec<Candidate>> = HashMap::new();
    for app in std::fs::read_dir(&learn).into_iter().flatten().flatten() {
        for day in std::fs::read_dir(app.path()).into_iter().flatten().flatten() {
            for f in std::fs::read_dir(day.path()).into_iter().flatten().flatten() {
                let p = f.path();
                if p.extension().is_none_or(|e| e != "json") {
                    continue;
                }
                let Ok(v) =
                    std::fs::read(&p).map_err(|_| ()).and_then(|b| serde_json::from_slice::<Value>(&b).map_err(|_| ()))
                else {
                    continue;
                };
                let Some(file) = v["frame"]["file"].as_str() else { continue };
                let png = day.path().join(file);
                // 字のある画面だけ（OCR か UIA が何か読んだ）。読んだ文の指紋の組で、同じ画面を見分ける
                let texts: HashSet<String> = ["ocr", "uia"]
                    .iter()
                    .flat_map(|k| v["answers"][k].as_array().into_iter().flatten())
                    .filter_map(|a| a["fp"].as_str().map(str::to_string))
                    .collect();
                if texts.is_empty() || !png.is_file() {
                    continue;
                }
                let app_name = v["app"].as_str().unwrap_or("").to_lowercase();
                by_app.entry(app_name).or_default().push(Candidate {
                    time: v["time"].as_u64().unwrap_or(0),
                    png,
                    id: v["id"].as_str().unwrap_or("").to_string(),
                    texts,
                });
            }
        }
    }
    // アプリごとに、時刻の順で、読んだ文の指紋が前に選んだ物と 8 割以上同じ画面を除く
    let mut pools: Vec<(String, bool, Vec<Candidate>)> = Vec::new();
    for (app, mut cands) in by_app {
        cands.sort_by_key(|c| c.time);
        let mut kept: Vec<Candidate> = Vec::new();
        for c in cands {
            let dup = kept.iter().any(|k| {
                let inter = k.texts.intersection(&c.texts).count();
                inter * 10 >= 8 * k.texts.len().max(c.texts.len())
            });
            if !dup {
                kept.push(c);
            }
        }
        let game = !NOT_GAMES.contains(&app.as_str());
        pools.push((app, game, kept));
    }
    pools.sort_by(|a, b| a.0.cmp(&b.0));
    // 何枚ずつ選ぶか: 1 回りごとに、ゲームは 2 枚・ほかは 1 枚ずつ足す（残りがある間）
    let mut take = vec![0usize; pools.len()];
    let mut total = 0;
    while total < n {
        let mut added = false;
        for (k, (_, game, kept)) in pools.iter().enumerate() {
            for _ in 0..if *game { 2 } else { 1 } {
                if total < n && take[k] < kept.len() {
                    take[k] += 1;
                    total += 1;
                    added = true;
                }
            }
        }
        if !added {
            break;
        }
    }
    let img = dir().join("img");
    if let Err(e) = std::fs::create_dir_all(&img) {
        eprintln!("{} を作れません: {e}", img.display());
        return 1;
    }
    let mut items = Vec::new();
    for ((app, game, kept), &k) in pools.iter().zip(&take) {
        // 時刻の順に、等しい間をあけて k 枚
        for j in 0..k {
            let c = &kept[(j * kept.len()) / k.max(1) + kept.len() / (2 * k.max(1))];
            let name = format!("{}_{}.png", crate::clip::safe(app), c.time);
            if std::fs::copy(&c.png, img.join(&name)).is_err() {
                continue;
            }
            items.push(json!({ "id": c.id, "app": app, "game": game, "file": name }));
        }
        println!("  {app:<32} {}{} 枚（重ならない画面 {}）", if *game { "ゲーム " } else { "" }, k, kept.len());
    }
    let games = items.iter().filter(|i| i["game"].as_bool() == Some(true)).count();
    let set = json!({ "schema": SCHEMA, "items": items });
    if std::fs::write(dir().join("set.json"), serde_json::to_vec_pretty(&set).unwrap_or_default()).is_err() {
        eprintln!("set.json を書けません");
        return 1;
    }
    println!(
        "{} 枚（うちゲーム {games}）を {} に写しました",
        set["items"].as_array().map_or(0, Vec::len),
        img.display()
    );
    0
}

// ---------------------------------------------------------------- reading

/// PNG を BGRA に（杭の試し `kasane bench stakes --set` も使う）。
pub(crate) fn load_png_bgra(path: &std::path::Path) -> Option<(Vec<u8>, usize, usize)> {
    load_png(path)
}

fn load_png(path: &std::path::Path) -> Option<(Vec<u8>, usize, usize)> {
    let mut dec = png::Decoder::new(BufReader::new(std::fs::File::open(path).ok()?));
    dec.set_transformations(png::Transformations::EXPAND);
    let mut reader = dec.read_info().ok()?;
    let mut buf = vec![0; reader.output_buffer_size()?];
    let info = reader.next_frame(&mut buf).ok()?;
    let ch = match info.color_type {
        png::ColorType::Rgb => 3,
        png::ColorType::Rgba => 4,
        png::ColorType::Grayscale => 1,
        png::ColorType::GrayscaleAlpha => 2,
        _ => return None,
    };
    let bgra = buf[..info.buffer_size()]
        .chunks_exact(ch)
        .flat_map(|p| if ch >= 3 { [p[2], p[1], p[0], 255] } else { [p[0], p[0], p[0], 255] })
        .collect();
    Some((bgra, info.width as usize, info.height as usize))
}

/// K2 が開くまで待つ（最大 60 秒）。
fn wait_k2(px: &[u8], w: usize, h: usize) -> Option<Vec<crate::k2::decode::Line>> {
    crate::k2::start();
    let started = std::time::Instant::now();
    while started.elapsed().as_secs() < 60 {
        if let Some(r) = crate::k2::detect_wait(px, w, h) {
            return r.ok().map(|(l, _)| l);
        }
        std::thread::sleep(std::time::Duration::from_millis(200));
    }
    None
}

/// 1 枚の読み: K2 の英語の行と、3 人の語（文と箱）。
struct Reads {
    lines: Vec<crate::k2::decode::Line>,
    /// A: 窓全体の OCR の語
    a: Vec<ocr::Word>,
    /// B: 行ごとの R1 の読み（`lines` と同じ順）
    b: Vec<Option<crate::k2::Reading>>,
    /// C: 行ごとに切り出して拡大した OCR の語（窓の座標）
    c: Vec<ocr::Word>,
    /// いまの版の読み方（突き合わせのあと）の語
    merged: Vec<ocr::Word>,
}

fn read_image(engine: &ocr::Ocr, px: &[u8], w: usize, h: usize) -> Option<Reads> {
    let found = wait_k2(px, w, h)?;
    let lines: Vec<_> =
        found.into_iter().filter(|l| l.score >= crate::k2::MIN_SCORE && l.script == Script::Latin).collect();
    let (a_lines, a_words) = engine.read_words(px, w as u32, h as u32).ok()?;
    let ask: Vec<crate::k2::ReadLine> = lines.iter().map(crate::k2::ReadLine::of).collect();
    let b: Vec<Option<crate::k2::Reading>> = if ask.is_empty() {
        Vec::new()
    } else {
        match crate::k2::read_wait(px, w, h, &ask) {
            Some(Ok(r)) => r.into_iter().map(Some).collect(),
            _ => vec![None; ask.len()],
        }
    };
    let bounds = Rect { x: 0, y: 0, w: w as i32, h: h as i32 };
    let mut c = Vec::new();
    for l in &lines {
        let core = crate::pipeline::quad_bounds(&l.quad_window);
        let pad = l.x_height_window.max(4.0);
        let roi = crate::geom::clip(
            Rect {
                x: (core.x as f32 - pad) as i32,
                y: (core.y as f32 - 0.6 * pad) as i32,
                w: (core.w as f32 + 2.0 * pad).ceil() as i32,
                h: (core.h as f32 + 1.2 * pad).ceil() as i32,
            },
            bounds,
        );
        if roi.w < 8 || roi.h < 6 {
            continue;
        }
        let k = ((14.0 / l.x_height_window.max(1.0)).ceil() as i32).clamp(1, 4);
        let crop = crate::pipeline::scaled_crop(px, w, roi, k);
        let Ok((_, ws)) = engine.read_words(&crop, (roi.w * k) as u32, (roi.h * k) as u32) else { continue };
        for wd in ws.into_iter().flatten() {
            let r = wd.rect;
            let rect = Rect { x: roi.x + r.x / k, y: roi.y + r.y / k, w: (r.w / k).max(1), h: (r.h / k).max(1) };
            // 切り出しには上下の行の字もかかる。この行の字（中心がこの行の中）だけを取り、重なった行の切り出しで
            // 同じ所をもう一度読んだ語は捨てる（前は「to」が「to to」になり、合っている升まで食い違いに回っていた）
            let (cx, cy) = (rect.x + rect.w / 2, rect.y + rect.h / 2);
            let inside = cx >= core.x && cx < core.x + core.w && cy >= core.y && cy < core.y + core.h;
            let again = c.iter().any(|o: &ocr::Word| {
                let i = crate::geom::clip(o.rect, rect);
                i.w > 0 && i.h > 0 && 2 * i.w * i.h >= rect.w.min(o.rect.w) * rect.h.min(o.rect.h)
            });
            if inside && !again {
                c.push(ocr::Word { text: wd.text, rect, sure: false });
            }
        }
    }
    // いまの版の読み方: 本体と同じ k2_reread（突き合わせ・穴埋め・R1 だけの行）
    let area = bounds;
    let mut memo = crate::pipeline::ReadMemo::default();
    let mut merged: Vec<ocr::Word> = Vec::new();
    match crate::pipeline::k2_reread(engine, px, area, &a_lines, &a_words, &mut memo) {
        Some(r) => {
            match &r.revised {
                Some((_, ws)) => merged.extend(ws.iter().flatten().cloned()),
                None => merged.extend(a_words.iter().flatten().cloned()),
            }
            for l in &r.extra {
                merged.extend(split_line(l));
            }
        }
        None => merged.extend(a_words.iter().flatten().cloned()),
    }
    Some(Reads { lines, a: a_words.into_iter().flatten().collect(), b, c, merged })
}

/// 語の箱の無い行を、空白で語に分ける（字数で幅を割る）。
fn split_line(l: &ocr::Line) -> Vec<ocr::Word> {
    let n = l.text.chars().count().max(1) as f32;
    let mut out = Vec::new();
    let mut at = 0usize;
    for part in l.text.split(' ') {
        let len = part.chars().count();
        if len > 0 {
            let x0 = l.rect.x + (l.rect.w as f32 * at as f32 / n) as i32;
            let x1 = l.rect.x + (l.rect.w as f32 * (at + len) as f32 / n) as i32;
            out.push(ocr::Word {
                text: part.to_string(),
                rect: Rect { x: x0, w: (x1 - x0).max(1), ..l.rect },
                sure: false,
            });
        }
        at += len + 1;
    }
    out
}

/// 比べるための形: 空白を除き、小文字に。曲がった引用符・ダッシュは ASCII に寄せる。
pub fn norm(t: &str) -> String {
    t.chars()
        .filter(|c| !c.is_whitespace())
        .map(|c| match c {
            '\u{2018}' | '\u{2019}' => '\'',
            '\u{201c}' | '\u{201d}' => '"',
            '\u{2013}' | '\u{2014}' => '-',
            c => c,
        })
        .flat_map(char::to_lowercase)
        .collect()
}

/// 升（x の区間、K2 の行の上下）に入る語の文（左から、空白で）。語の中心が区間に入る物。
fn words_in(ws: &[ocr::Word], x0: f32, x1: f32, top: i32, bottom: i32) -> String {
    let mut hit: Vec<&ocr::Word> = ws
        .iter()
        .filter(|w| {
            let cx = w.rect.x as f32 + w.rect.w as f32 / 2.0;
            let cy = w.rect.y + w.rect.h / 2;
            cx >= x0 && cx < x1 && cy >= top && cy < bottom
        })
        .collect();
    hit.sort_by_key(|w| w.rect.x);
    hit.iter().map(|w| w.text.as_str()).collect::<Vec<_>>().join(" ")
}

/// R1 の読みのうち、x の区間に入る字（空白を除いて前後を詰めた文）。
fn r1_in(r: &crate::k2::Reading, x0: f32, x1: f32) -> String {
    let s: String = r.text.chars().zip(&r.xs).filter(|(_, &x)| x >= x0 && x < x1).map(|(c, _)| c).collect();
    s.trim().to_string()
}

/// R1 の読みを空白で語に分けた、字の x の区間（字の位置の左右 0.5 x 高さ）。
fn r1_spans(r: &crate::k2::Reading, xh: f32) -> Vec<(f32, f32)> {
    let chars: Vec<char> = r.text.chars().collect();
    let mut out = Vec::new();
    let mut i = 0;
    while i < chars.len().min(r.xs.len()) {
        if chars[i].is_whitespace() {
            i += 1;
            continue;
        }
        let s = i;
        while i < chars.len().min(r.xs.len()) && !chars[i].is_whitespace() {
            i += 1;
        }
        out.push((r.xs[s] - 0.5 * xh, r.xs[i - 1] + 0.5 * xh));
    }
    out
}

/// 1 枚の升を作る: K2 の英語の行ごとに、行に乗る A の語（升は語の箱を左右 PAD x 広げた区間）と、A の語の無い所の
/// R1 の語（升は R1 の字の区間）。升ごとに 3 人の読み。
fn slots(rd: &Reads) -> Vec<Value> {
    let mut out = Vec::new();
    for (li, l) in rd.lines.iter().enumerate() {
        let core = crate::pipeline::quad_bounds(&l.quad_window);
        let xh = l.x_height_window.max(1.0);
        let (top, bottom) = (core.y - (0.3 * xh) as i32, core.y + core.h + (0.3 * xh) as i32);
        let on_line = |w: &ocr::Word| {
            let cy = w.rect.y + w.rect.h / 2;
            let cx = w.rect.x + w.rect.w / 2;
            cy >= top && cy < bottom && cx >= core.x - xh as i32 && cx < core.x + core.w + xh as i32
        };
        let mut spans: Vec<(f32, f32)> =
            rd.a.iter()
                .filter(|w| on_line(w))
                .map(|w| (w.rect.x as f32 - PAD * xh, (w.rect.x + w.rect.w) as f32 + PAD * xh))
                .collect();
        if let Some(Some(r)) = rd.b.get(li) {
            for (s0, s1) in r1_spans(r, xh) {
                let mid = (s0 + s1) / 2.0;
                if !spans.iter().any(|&(a0, a1)| mid >= a0 && mid < a1) {
                    spans.push((s0, s1));
                }
            }
        }
        spans.sort_by(|a, b| a.0.total_cmp(&b.0));
        // 隣と重なる所は真ん中で切る（字の位置がどちらの升にも入らないように）
        for i in 1..spans.len() {
            if spans[i].0 < spans[i - 1].1 {
                let m = (spans[i].0 + spans[i - 1].1) / 2.0;
                (spans[i - 1].1, spans[i].0) = (m, m);
            }
        }
        // kasane が訳さないコードの行（ターミナル・エディタ）は数えない
        let line_text: Vec<&str> = rd.a.iter().filter(|w| on_line(w)).map(|w| w.text.as_str()).collect();
        if ocr::looks_like_code(&line_text.join(" ")) {
            continue;
        }
        let mut ws = Vec::new();
        for &(x0, x1) in &spans {
            let a = words_in(&rd.a, x0, x1, top, bottom);
            let b = rd.b.get(li).and_then(Option::as_ref).map(|r| r1_in(r, x0, x1)).unwrap_or_default();
            let c = words_in(&rd.c, x0, x1, top, bottom);
            if a.is_empty() && b.is_empty() && c.is_empty() {
                continue;
            }
            let (na, nb, nc) = (norm(&a), norm(&b), norm(&c));
            // 3 人が同じなら正解（A が読み落とした所は、B と C が同じなら正解）。2 人が同じなら、その読みを正解とみなす
            // （auto2: 根拠が 2 人。A と C はどちらも Windows の OCR なので、同じ読み違いをしうる）。ほかは人が選ぶ
            let how = if (na == nb && nb == nc && !na.is_empty()) || (na.is_empty() && !nb.is_empty() && nb == nc) {
                "auto"
            } else if (!na.is_empty() && (na == nb || na == nc)) || (!nb.is_empty() && nb == nc) {
                "auto2"
            } else {
                "todo"
            };
            let label = match how {
                "todo" => Value::Null,
                _ if !na.is_empty() && (na == nb || na == nc) => Value::String(a.clone()),
                _ => Value::String(c.clone()),
            };
            ws.push(json!({ "x": [x0.round(), x1.round()], "a": a, "b": b, "c": c, "label": label, "how": how }));
        }
        if !ws.is_empty() {
            out.push(json!({
                "rect": [core.x, core.y, core.w, core.h], "xh": (xh * 10.0).round() / 10.0,
                "base": l.baseline_window, "slots": ws,
            }));
        }
    }
    out
}

fn load_json(name: &str) -> Option<Value> {
    serde_json::from_slice(&std::fs::read(dir().join(name)).ok()?).ok()
}

fn save_json(name: &str, v: &Value) -> bool {
    let tmp = dir().join(format!("{name}.tmp"));
    std::fs::write(&tmp, serde_json::to_vec(v).unwrap_or_default()).is_ok()
        && std::fs::rename(&tmp, dir().join(name)).is_ok()
}

fn read_all(args: &[String]) -> i32 {
    let Some(set) = load_json("set.json") else {
        eprintln!("先に kasane eval build");
        return 1;
    };
    let limit: usize = arg(args, "--limit").unwrap_or(usize::MAX);
    // 人が選んだ升は残す（同じ絵・同じ行・同じ升の区間）
    let mut kept: HashMap<String, Value> = HashMap::new();
    if let Some(old) = load_json("labels.json") {
        for it in old["items"].as_array().into_iter().flatten() {
            for (li, l) in it["lines"].as_array().into_iter().flatten().enumerate() {
                for s in l["slots"].as_array().into_iter().flatten() {
                    if s["how"] == "user" || s["how"] == "not_text" {
                        kept.insert(slot_key(it["file"].as_str().unwrap_or(""), &l["rect"], &s["x"], li), s.clone());
                    }
                }
            }
        }
    }
    let engine = match ocr::Ocr::new() {
        Ok(e) => e,
        Err(e) => {
            eprintln!("OCR を使えません: {e}");
            return 1;
        }
    };
    let mut items = Vec::new();
    let (mut n_auto, mut n_todo, mut n_kept) = (0, 0, 0);
    let started = std::time::Instant::now();
    for (i, it) in set["items"].as_array().into_iter().flatten().take(limit).enumerate() {
        let file = it["file"].as_str().unwrap_or("");
        let Some((px, w, h)) = load_png(&dir().join("img").join(file)) else { continue };
        let Some(rd) = read_image(&engine, &px, w, h) else {
            eprintln!("  {file}: K2 か OCR で読めません");
            continue;
        };
        let mut lines = slots(&rd);
        for (li, l) in lines.iter_mut().enumerate() {
            let rect = l["rect"].clone();
            for s in l["slots"].as_array_mut().into_iter().flatten() {
                if let Some(k) = kept.get(&slot_key(file, &rect, &s["x"], li)) {
                    s["label"] = k["label"].clone();
                    s["how"] = k["how"].clone();
                    n_kept += 1;
                } else if s["how"] != "todo" {
                    n_auto += 1;
                } else {
                    n_todo += 1;
                }
            }
        }
        let mut item = it.clone();
        item["w"] = json!(w);
        item["h"] = json!(h);
        item["lines"] = Value::Array(lines);
        items.push(item);
        if (i + 1) % 10 == 0 {
            println!("  {} 枚（{:.0} 秒）", i + 1, started.elapsed().as_secs_f64());
        }
    }
    let out = json!({ "schema": SCHEMA, "items": items });
    if !save_json("labels.json", &out) {
        eprintln!("labels.json を書けません");
        return 1;
    }
    println!(
        "{} 枚を読みました: 3 人が合った升 {n_auto}、人が選ぶ升 {n_todo}、前に選んだ升 {n_kept}（{:.0} 秒）",
        out["items"].as_array().map_or(0, Vec::len),
        started.elapsed().as_secs_f64()
    );
    println!("食い違った升を選ぶ: kasane eval label");
    0
}

fn slot_key(file: &str, rect: &Value, x: &Value, line: usize) -> String {
    // 行の位置は 4 px 刻み、升の区間は 4 px 刻み（読み直しで 1〜2 px ずれても同じ升）
    let q = |v: &Value| v.as_f64().map_or(0, |f| (f / 4.0).round() as i64);
    let r = rect.as_array().map(|a| a.iter().take(2).map(q).collect::<Vec<_>>()).unwrap_or_default();
    let x = x.as_array().map(|a| a.iter().map(q).collect::<Vec<_>>()).unwrap_or_default();
    let _ = line;
    format!("{file}|{r:?}|{x:?}")
}

// ---------------------------------------------------------------- label

const PAGE: &str = include_str!("evalset_page.html");

fn respond(s: &mut std::net::TcpStream, status: &str, kind: &str, body: &[u8]) {
    let head = format!(
        "HTTP/1.1 {status}\r\nContent-Type: {kind}\r\nContent-Length: {}\r\nCache-Control: no-store\r\nConnection: close\r\n\r\n",
        body.len()
    );
    let _ = s.write_all(head.as_bytes());
    let _ = s.write_all(body);
}

/// 升の行を切り出した PNG（行の上下に 0.8 x 高さ、左右に 3 x 高さ。升を赤い枠で囲む。高さ 96 px ほどに拡大）。
fn crop_png(item: &Value, line: &Value, slot: &Value) -> Option<Vec<u8>> {
    let (px, w, h) = load_png(&dir().join("img").join(item["file"].as_str()?))?;
    let r: Vec<i64> = line["rect"].as_array()?.iter().filter_map(Value::as_i64).collect();
    let xh = line["xh"].as_f64()? as f32;
    let x: Vec<f64> = slot["x"].as_array()?.iter().filter_map(Value::as_f64).collect();
    let (ix, iy, iw, ih) = (r[0] as i32, r[1] as i32, r[2] as i32, r[3] as i32);
    let pad_y = (0.8 * xh) as i32;
    let pad_x = (3.0 * xh) as i32;
    let roi = crate::geom::clip(
        Rect { x: ix - pad_x, y: iy - pad_y, w: iw + 2 * pad_x, h: ih + 2 * pad_y },
        Rect { x: 0, y: 0, w: w as i32, h: h as i32 },
    );
    let k = ((96.0 / roi.h.max(1) as f32).round() as i32).clamp(1, 6);
    let big = crate::pipeline::scaled_crop(&px, w, roi, k);
    let (bw, bh) = ((roi.w * k) as usize, (roi.h * k) as usize);
    let mut rgb: Vec<u8> = big.chunks_exact(4).flat_map(|p| [p[2], p[1], p[0]]).collect();
    let (x0, x1) = (((x[0] as i32 - roi.x) * k).max(0) as usize, (((x[1] as i32 - roi.x) * k) as usize).min(bw - 1));
    let (y0, y1) = (((iy - roi.y) * k).max(0) as usize, (((iy + ih - roi.y) * k) as usize).min(bh - 1));
    for t in 0..2 {
        for xx in x0..=x1 {
            for yy in [y0.saturating_sub(t), (y1 + t).min(bh - 1)] {
                rgb[(yy * bw + xx) * 3..(yy * bw + xx) * 3 + 3].copy_from_slice(&[255, 40, 40]);
            }
        }
        for yy in y0..=y1 {
            for xx in [x0.saturating_sub(t), (x1 + t).min(bw - 1)] {
                rgb[(yy * bw + xx) * 3..(yy * bw + xx) * 3 + 3].copy_from_slice(&[255, 40, 40]);
            }
        }
    }
    crate::clip::encode(&rgb, bw as u32, bh as u32)
}

/// 人が選ぶ升の目標の数（無作為に選んだ一部で、食い違った升ぜんぶの誤りの割合を推し量る）
const SAMPLE: usize = 400;

fn fnv(t: &str) -> u64 {
    t.bytes().fold(0xcbf29ce484222325u64, |h, b| (h ^ b as u64).wrapping_mul(0x100000001b3))
}

/// 人が選ぶ升の並び: 鍵の指紋の順（決まった無作為の順）で、ゲームとそれ以外を 2 対 1 に交ぜる。この順に選べば、
/// 選んだ升は食い違った升ぜんぶからの無作為の抜き取りになる（飛ばした升は数えない）。
fn todo_list(labels: &Value) -> Value {
    let (mut games, mut others) = (Vec::new(), Vec::new());
    let mut done = 0;
    for (ii, it) in labels["items"].as_array().into_iter().flatten().enumerate() {
        let game = it["game"].as_bool() == Some(true);
        for (li, l) in it["lines"].as_array().into_iter().flatten().enumerate() {
            for (si, s) in l["slots"].as_array().into_iter().flatten().enumerate() {
                match s["how"].as_str() {
                    Some("todo") => {
                        let key = format!("{ii}.{li}.{si}");
                        let h = fnv(&format!("{}|{key}", it["file"].as_str().unwrap_or("")));
                        let row = json!({ "key": key, "app": it["app"], "a": s["a"], "b": s["b"], "c": s["c"] });
                        if game {
                            games.push((h, row))
                        } else {
                            others.push((h, row))
                        }
                    }
                    Some("user") | Some("not_text") => done += 1,
                    _ => {}
                }
            }
        }
    }
    games.sort_by_key(|g| g.0);
    others.sort_by_key(|g| g.0);
    let (mut g, mut o) = (games.into_iter().map(|x| x.1), others.into_iter().map(|x| x.1));
    let mut out = Vec::new();
    loop {
        let (a, b, c) = (g.next(), g.next(), o.next());
        if a.is_none() && b.is_none() && c.is_none() {
            break;
        }
        out.extend([a, b, c].into_iter().flatten());
    }
    json!({ "todo": out, "done": done, "target": SAMPLE })
}

fn parse_key(k: &str) -> Option<(usize, usize, usize)> {
    let v: Vec<usize> = k.split('.').filter_map(|p| p.parse().ok()).collect();
    (v.len() == 3).then(|| (v[0], v[1], v[2]))
}

fn label(args: &[String]) -> i32 {
    let Some(labels) = load_json("labels.json") else {
        eprintln!("先に kasane eval read");
        return 1;
    };
    let labels = std::sync::Arc::new(std::sync::Mutex::new(labels));
    let port: u16 = arg(args, "--port").unwrap_or(0);
    let listener = match std::net::TcpListener::bind(("127.0.0.1", port)) {
        Ok(l) => l,
        Err(e) => {
            eprintln!("待ち受けられません: {e}");
            return 1;
        }
    };
    let url = format!("http://127.0.0.1:{}/", listener.local_addr().map(|a| a.port()).unwrap_or(0));
    println!(
        "kasane eval: {url} を開きます（この PC の中だけ）。終わるときは Ctrl+C。選んだ物はすぐ labels.json に書きます"
    );
    if !args.iter().any(|a| a == "--no-open") {
        let _ = std::process::Command::new("cmd").args(["/C", "start", "", &url]).spawn();
    }
    for stream in listener.incoming().flatten() {
        let labels = labels.clone();
        std::thread::spawn(move || handle(stream, &labels));
    }
    0
}

fn handle(mut stream: std::net::TcpStream, labels: &std::sync::Mutex<Value>) {
    let mut reader = BufReader::new(match stream.try_clone() {
        Ok(s) => s,
        Err(_) => return,
    });
    let mut line = String::new();
    if reader.read_line(&mut line).is_err() {
        return;
    }
    let mut parts = line.split_whitespace();
    let (method, path) = (parts.next().unwrap_or("").to_string(), parts.next().unwrap_or("/").to_string());
    let mut length = 0usize;
    loop {
        let mut h = String::new();
        if reader.read_line(&mut h).is_err() || h.trim().is_empty() {
            break;
        }
        if let Some(v) = h.to_ascii_lowercase().strip_prefix("content-length:") {
            length = v.trim().parse().unwrap_or(0);
        }
    }
    let (route, query) = path.split_once('?').unwrap_or((path.as_str(), ""));
    match (method.as_str(), route) {
        ("GET", "/") => respond(&mut stream, "200 OK", "text/html; charset=utf-8", PAGE.as_bytes()),
        ("GET", "/api/todo") => {
            let body = labels.lock().map(|l| todo_list(&l).to_string()).unwrap_or_default();
            respond(&mut stream, "200 OK", "application/json", body.as_bytes())
        }
        ("GET", "/crop") => {
            let png = labels.lock().ok().and_then(|l| {
                let (ii, li, si) = parse_key(query.strip_prefix("key=")?)?;
                let it = &l["items"][ii];
                crop_png(it, &it["lines"][li], &it["lines"][li]["slots"][si])
            });
            match png {
                Some(b) => respond(&mut stream, "200 OK", "image/png", &b),
                None => respond(&mut stream, "404 Not Found", "text/plain", b"not found"),
            }
        }
        ("POST", "/api/label") if length <= 4096 => {
            let mut body = vec![0u8; length];
            let ok = reader.read_exact(&mut body).is_ok()
                && serde_json::from_slice::<Value>(&body).ok().is_some_and(|v| {
                    let Some((ii, li, si)) = v["key"].as_str().and_then(parse_key) else { return false };
                    let Ok(mut l) = labels.lock() else { return false };
                    let s = &mut l["items"][ii]["lines"][li]["slots"][si];
                    if s.is_null() {
                        return false;
                    }
                    match v["how"].as_str() {
                        Some("not_text") => {
                            s["label"] = json!("");
                            s["how"] = json!("not_text");
                        }
                        Some("user") => {
                            s["label"] = json!(v["label"].as_str().unwrap_or("").trim());
                            s["how"] = json!("user");
                        }
                        Some("todo") => {
                            s["label"] = Value::Null;
                            s["how"] = json!("todo");
                        }
                        _ => return false,
                    }
                    save_json("labels.json", &l)
                });
            if ok {
                respond(&mut stream, "200 OK", "application/json", b"{\"ok\":true}")
            } else {
                respond(&mut stream, "400 Bad Request", "text/plain", b"bad")
            }
        }
        _ => respond(&mut stream, "404 Not Found", "text/plain", b"not found"),
    }
}

// ---------------------------------------------------------------- score

/// 1 つの升の結果（読み手ごと）。
#[derive(Clone, Copy)]
struct Outcome {
    game: bool,
    /// 読みのどれかに数字がある（数の升）
    number: bool,
    /// 3 人か 2 人が合って正解の決まった升（false なら食い違った升）
    agreed: bool,
    /// 正解がある（合った升か、人が選んだ升）
    labeled: bool,
    wrong: bool,
    /// 正解は字ではない（アイコン・模様・英語でない字）
    want_empty: bool,
    /// 読み手は何も読まなかった
    got_empty: bool,
}

/// 1 枚の正解に、ある読み手の答え（行・升の区間・行の上下 → 文）を当てる。
fn outcomes(item: &Value, answer: &dyn Fn(&Value, f32, f32, i32, i32) -> String) -> Vec<Outcome> {
    let game = item["game"].as_bool() == Some(true);
    let mut out = Vec::new();
    for l in item["lines"].as_array().into_iter().flatten() {
        let r: Vec<i64> =
            l["rect"].as_array().map(|a| a.iter().filter_map(Value::as_i64).collect()).unwrap_or_default();
        if r.len() < 4 {
            continue;
        }
        let xh = l["xh"].as_f64().unwrap_or(10.0) as f32;
        let (top, bottom) = (r[1] as i32 - (0.3 * xh) as i32, (r[1] + r[3]) as i32 + (0.3 * xh) as i32);
        for s in l["slots"].as_array().into_iter().flatten() {
            let x: Vec<f32> = s["x"]
                .as_array()
                .map(|a| a.iter().filter_map(|v| v.as_f64().map(|f| f as f32)).collect())
                .unwrap_or_default();
            if x.len() < 2 {
                continue;
            }
            let how = s["how"].as_str().unwrap_or("");
            let number =
                ["a", "b", "c"].iter().any(|k| s[*k].as_str().is_some_and(|t| t.chars().any(|c| c.is_ascii_digit())));
            let agreed = how == "auto" || how == "auto2";
            let labeled = how != "todo";
            let (got, want) = (norm(&answer(l, x[0], x[1], top, bottom)), norm(s["label"].as_str().unwrap_or("")));
            let wrong = labeled && got != want;
            out.push(Outcome {
                game,
                number,
                agreed,
                labeled,
                wrong,
                want_empty: want.is_empty(),
                got_empty: got.is_empty(),
            });
        }
    }
    out
}

/// 誤りの割合の見積もり: 合った升の誤り + 食い違った升の数 × 人が選んだ抜き取りの誤りの割合。
/// 戻り値は（見積もり %、合った升の誤り %、抜き取りの誤り %、抜き取りの数、升の数）
fn estimate(os: &[Outcome]) -> (Option<f64>, Option<f64>, Option<f64>, usize, usize) {
    let agreed: Vec<&Outcome> = os.iter().filter(|o| o.agreed).collect();
    let hard: Vec<&Outcome> = os.iter().filter(|o| !o.agreed).collect();
    let sample: Vec<&&Outcome> = hard.iter().filter(|o| o.labeled).collect();
    let pct = |a: usize, b: usize| (b > 0).then(|| 100.0 * a as f64 / b as f64);
    let agreed_err = agreed.iter().filter(|o| o.wrong).count();
    let sample_err = sample.iter().filter(|o| o.wrong).count();
    let est = if hard.is_empty() {
        pct(agreed_err, agreed.len())
    } else if sample.is_empty() {
        None
    } else {
        let hard_err = hard.len() as f64 * sample_err as f64 / sample.len() as f64;
        Some(100.0 * (agreed_err as f64 + hard_err) / os.len() as f64)
    };
    (est, pct(agreed_err, agreed.len()), pct(sample_err, sample.len()), sample.len(), os.len())
}

fn score(args: &[String]) -> i32 {
    let Some(labels) = load_json("labels.json") else {
        eprintln!("先に kasane eval read");
        return 1;
    };
    let limit: usize = arg(args, "--limit").unwrap_or(usize::MAX);
    let engine = match ocr::Ocr::new() {
        Ok(e) => e,
        Err(e) => {
            eprintln!("OCR を使えません: {e}");
            return 1;
        }
    };
    let names = ["merged", "a_ocr", "b_r1", "c_zoom"];
    let mut all: [Vec<Outcome>; 4] = Default::default();
    let mut per_app: HashMap<String, Vec<Outcome>> = HashMap::new();
    let mut images = 0usize;
    let started = std::time::Instant::now();
    for it in labels["items"].as_array().into_iter().flatten().take(limit) {
        let Some((px, w, h)) = load_png(&dir().join("img").join(it["file"].as_str().unwrap_or(""))) else { continue };
        let Some(rd) = read_image(&engine, &px, w, h) else { continue };
        images += 1;
        // B（R1）は、正解の行と同じ所の K2 の行の読み（読み直しで K2 の行の数・順は変わりうる）
        let r1_for = |l: &Value| -> Option<&crate::k2::Reading> {
            let r: Vec<i64> = l["rect"].as_array()?.iter().filter_map(Value::as_i64).collect();
            let want = Rect { x: r[0] as i32, y: r[1] as i32, w: r[2] as i32, h: r[3] as i32 };
            rd.lines
                .iter()
                .zip(&rd.b)
                .filter_map(|(k, b)| b.as_ref().map(|b| (crate::pipeline::quad_bounds(&k.quad_window), b)))
                .map(|(q, b)| (crate::geom::clip(q, want), b))
                .filter(|(c, _)| c.w > 0 && c.h > 0)
                .max_by_key(|(c, _)| c.w * c.h)
                .map(|(_, b)| b)
        };
        let os = [
            outcomes(it, &|_, x0, x1, t, b| words_in(&rd.merged, x0, x1, t, b)),
            outcomes(it, &|_, x0, x1, t, b| words_in(&rd.a, x0, x1, t, b)),
            outcomes(it, &|l, x0, x1, _, _| r1_for(l).map(|r| r1_in(r, x0, x1)).unwrap_or_default()),
            outcomes(it, &|_, x0, x1, t, b| words_in(&rd.c, x0, x1, t, b)),
        ];
        // KASANE_EVAL_SHOW: 選んだ升で、いまの版の読み方が誤った物を出す（見直し用。文が出るので記録には残さない）
        if std::env::var_os("KASANE_EVAL_SHOW").is_some() {
            let shown = std::cell::RefCell::new(Vec::new());
            outcomes(it, &|l, x0, x1, t, b| {
                let got = words_in(&rd.merged, x0, x1, t, b);
                shown.borrow_mut().push((l["rect"].clone(), x0, got.clone()));
                got
            });
            let mut k = 0;
            for l in it["lines"].as_array().into_iter().flatten() {
                for s in l["slots"].as_array().into_iter().flatten() {
                    let Some((_, _, got)) = shown.borrow().get(k).cloned() else { break };
                    k += 1;
                    let auto = matches!(s["how"].as_str(), Some("auto") | Some("auto2"))
                        && std::env::var("KASANE_EVAL_SHOW").as_deref() == Ok("all");
                    if (s["by"] == "claude" || auto) && norm(&got) != norm(s["label"].as_str().unwrap_or("")) {
                        println!(
                            "  ✗ {}  正解 {:?}  読み {:?}  A {:?} B {:?}",
                            it["file"], s["label"], got, s["a"], s["b"]
                        );
                    }
                }
            }
        }
        per_app.entry(it["app"].as_str().unwrap_or("").to_string()).or_default().extend(os[0].iter().copied());
        for (k, o) in os.into_iter().enumerate() {
            all[k].extend(o);
        }
    }
    let commit = crate::DIST_COMMIT.map(str::to_owned).unwrap_or_else(|| {
        std::process::Command::new("git")
            .args(["rev-parse", "--short", "HEAD"])
            .current_dir(env!("CARGO_MANIFEST_DIR"))
            .output()
            .ok()
            .map(|o| String::from_utf8_lossy(&o.stdout).trim().to_string())
            .unwrap_or_default()
    });
    let f = |v: Option<f64>| v.map_or("    -".to_string(), |p| format!("{p:5.1}"));
    let (n_slots, n_hard) = (all[0].len(), all[0].iter().filter(|o| !o.agreed).count());
    let n_sample = all[0].iter().filter(|o| !o.agreed && o.labeled).count();
    println!(
        "{images} 枚、升 {n_slots}（食い違った升 {n_hard}、うち人が選んだ {n_sample}）。{:.0} 秒",
        started.elapsed().as_secs_f64()
    );
    println!("誤りの見積もり %（合った升の誤り + 食い違った升 × 選んだ升での誤りの割合）");
    println!("読み手      全体   ゲーム  ゲーム外   数の升 | 合った升  選んだ升");
    let mut rec_total = serde_json::Map::new();
    for (k, n) in names.iter().enumerate() {
        let os = &all[k];
        let pick = |p: &dyn Fn(&Outcome) -> bool| os.iter().copied().filter(|o| p(o)).collect::<Vec<_>>();
        let (e_all, e_agreed, e_sample, _, _) = estimate(os);
        let (e_game, ..) = estimate(&pick(&|o| o.game));
        let (e_other, ..) = estimate(&pick(&|o| !o.game));
        let (e_num, ..) = estimate(&pick(&|o| o.number));
        println!(
            "{n:<8} {}  {}  {}    {}  |  {}     {}",
            f(e_all),
            f(e_game),
            f(e_other),
            f(e_num),
            f(e_agreed),
            f(e_sample)
        );
        rec_total.insert(
            n.to_string(),
            json!({ "all": e_all, "game": e_game, "other": e_other, "number": e_num, "agreed": e_agreed, "sample": e_sample }),
        );
    }
    println!("選んだ升での誤りの内訳（字でない物を読んだ・字を読み落とした・読み違えた。選んだ升の数に対する %）:");
    for (k, n) in names.iter().enumerate() {
        let sample: Vec<&Outcome> = all[k].iter().filter(|o| !o.agreed && o.labeled).collect();
        let pct = |p: &dyn Fn(&&Outcome) -> bool| {
            100.0 * sample.iter().filter(|o| p(o)).count() as f64 / sample.len().max(1) as f64
        };
        println!(
            "  {n:<8} {:5.1}  {:5.1}  {:5.1}",
            pct(&|o| o.wrong && o.want_empty),
            pct(&|o| o.wrong && !o.want_empty && o.got_empty),
            pct(&|o| o.wrong && !o.want_empty && !o.got_empty)
        );
    }
    println!("アプリごと（いまの版の読み方。全体の見積もり %・升の数）:");
    let mut apps: Vec<_> = per_app.into_iter().collect();
    apps.sort_by(|a, b| a.0.cmp(&b.0));
    let mut rec_apps = serde_json::Map::new();
    for (app, os) in &apps {
        let (e, _, _, sample, n) = estimate(os);
        println!("  {app:<32} {}  （升 {n}、選んだ {sample}）", f(e));
        rec_apps.insert(app.clone(), json!({ "est": e, "slots": n, "sample": sample }));
    }
    let rec = json!({
        "time": std::time::SystemTime::now().duration_since(std::time::UNIX_EPOCH).map(|d| d.as_secs()).unwrap_or(0),
        "commit": commit, "images": images, "slots": n_slots, "hard": n_hard, "sample": n_sample,
        "total": rec_total, "apps": rec_apps,
    });
    if let Ok(mut f) = std::fs::OpenOptions::new().create(true).append(true).open(dir().join("scores.jsonl")) {
        let _ = writeln!(f, "{rec}");
    }
    0
}

#[cfg(test)]
mod tests {
    use super::*;

    fn word(t: &str, x: i32) -> ocr::Word {
        ocr::Word { text: t.into(), rect: Rect { x, y: 100, w: 40, h: 16 }, sure: false }
    }

    #[test]
    fn words_are_taken_by_their_centre_and_compared_without_case_or_spaces() {
        let ws = [word("Hello", 100), word("World", 150), word("Elsewhere", 100)];
        assert_eq!(words_in(&ws[..2], 90.0, 145.0, 90, 130), "Hello");
        assert_eq!(words_in(&ws[..2], 90.0, 200.0, 90, 130), "Hello World");
        assert_eq!(norm("Don\u{2019}t  Stop"), norm("don'tstop"));
    }

    #[test]
    fn the_error_is_estimated_from_agreed_slots_and_the_chosen_sample() {
        let item = json!({ "game": true, "lines": [{ "rect": [100, 100, 300, 16], "xh": 10.0, "slots": [
            { "x": [95, 145], "a": "Hello", "label": "Hello", "how": "auto" },
            { "x": [145, 200], "a": "W0rld", "label": "World", "how": "user" },
            { "x": [200, 240], "a": "C", "label": "", "how": "not_text" },
            { "x": [240, 300], "a": "x", "label": null, "how": "todo" },
        ]}]});
        // 内訳: 字でない物を読んだ（「C」）が 1、読み違えた（「World」→ 正解「W0rld」ではなく逆）は 0
        let ws = [word("Hello", 100), word("World", 150), word("C", 205)];
        let os = outcomes(&item, &|_, x0, x1, a, b| words_in(&ws, x0, x1, a, b));
        assert_eq!(os.len(), 4);
        // 合った升 1（誤り 0）、食い違った升 3、うち選んだ 2（誤り 1: 字でない物を読んだ）→ (0 + 3 × 1/2) / 4
        let (est, agreed, sample, n, all) = estimate(&os);
        assert_eq!((agreed, sample, n, all), (Some(0.0), Some(50.0), 2, 4));
        assert!((est.unwrap() - 37.5).abs() < 1e-9);
    }

    #[test]
    fn the_labeling_order_mixes_games_and_others_two_to_one() {
        let slot = |how: &str| json!({ "x": [0, 10], "a": "a", "b": "b", "c": "c", "label": null, "how": how });
        let item = |file: &str, game: bool, n: usize| {
            json!({ "file": file, "app": file, "game": game, "lines": [{ "rect": [0, 0, 10, 10], "xh": 5.0,
                "slots": (0..n).map(|_| slot("todo")).collect::<Vec<_>>() }] })
        };
        let labels = json!({ "items": [item("g", true, 6), item("o", false, 6)] });
        let t = todo_list(&labels);
        let apps: Vec<&str> = t["todo"].as_array().unwrap().iter().map(|r| r["app"].as_str().unwrap()).collect();
        assert_eq!(&apps[..6], ["g", "g", "o", "g", "g", "o"]);
        assert_eq!(apps.len(), 12);
    }
}
