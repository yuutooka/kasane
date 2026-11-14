//! 開発用の「おかしい所を残す」道具（`kasane clip`・`kasane clips`）。kasane とは別のプロセスで動く。
//!
//! `kasane clip`: 前に出ている窓を覚え続け、ユーザーが訳がおかしいと思った所で Ctrl+Alt+J を押すと、その前
//! `BEFORE` と後 `AFTER` の絵と、同じ間の kasane の判定の記録（trace.jsonl。文は入っていない）を残す。
//! - 窓だけの絵（訳なし。窓の取り込み）を 1 秒に `fps` 枚、画面の絵（訳あり。見えていたまま）を半分の大きさで
//!   1 秒に 4 枚。どちらも PNG に縮めて覚え、古い物から捨てる
//! - チャットのアプリ（kind_of が chat）と kasane 自身は覚えない
//! - 残す所: `%USERPROFILE%\.kasane\clips\<時刻>_<exe>\`。合計 `MAX_BYTES` を超えたら古い物から消す。PC の外には
//!   出さない（リポジトリにも入れない）
//!
//! `kasane clips`: 残した物を見て、札（遅れる・ずれる・消える…）・印・四角・メモを付けるページを開く。この PC の
//! 中だけ（127.0.0.1）で待ち受ける小さなサーバー。付けた物は各 clip の `annotation.json` に書く。

use std::collections::VecDeque;
use std::io::{BufRead, BufReader, Read, Write};
use std::path::{Path, PathBuf};
use std::sync::mpsc;
use std::sync::{Arc, Mutex};
use std::time::{Duration, Instant, SystemTime, UNIX_EPOCH};

use serde_json::json;
use windows::Win32::Foundation::HWND;
use windows::Win32::UI::Input::KeyboardAndMouse::{RegisterHotKey, MOD_ALT, MOD_CONTROL, MOD_NOREPEAT};
use windows::Win32::UI::WindowsAndMessaging::{
    DispatchMessageW, GetAncestor, GetForegroundWindow, IsIconic, PeekMessageW, TranslateMessage, GA_ROOT, MSG,
    PM_REMOVE, WM_HOTKEY,
};

use crate::geom::Rect;

/// 押す前・押した後に残す長さ
const BEFORE: Duration = Duration::from_secs(5);
const AFTER: Duration = Duration::from_secs(2);
/// 画面の絵（訳あり）の間隔
const SCREEN_EVERY: Duration = Duration::from_millis(250);
/// 残した物の合計の上限
const MAX_BYTES: u64 = 3 * 1024 * 1024 * 1024;
const HOTKEY_FLAG: i32 = 1;

/// 覚えている絵 1 枚（PNG）。
struct Shot {
    /// 窓だけ（訳なし）か、画面（訳あり）か
    raw: bool,
    at: Instant,
    w: u32,
    h: u32,
    png: Vec<u8>,
}

/// 縮める係に渡す絵（RGB）。
struct Job {
    raw: bool,
    at: Instant,
    w: u32,
    h: u32,
    rgb: Vec<u8>,
}

/// 残し場所。
pub fn dir() -> PathBuf {
    crate::panel::dir().join("clips")
}

fn epoch_ms() -> u128 {
    SystemTime::now().duration_since(UNIX_EPOCH).map(|d| d.as_millis()).unwrap_or(0)
}

/// BGRA を RGB に（`half` なら 2x2 を平均して半分の大きさに）。
fn to_rgb(bgra: &[u8], w: u32, h: u32, half: bool) -> (Vec<u8>, u32, u32) {
    let (w, h) = (w as usize, h as usize);
    if !half {
        let rgb = bgra.chunks_exact(4).flat_map(|p| [p[2], p[1], p[0]]).collect();
        return (rgb, w as u32, h as u32);
    }
    let (hw, hh) = (w / 2, h / 2);
    let mut rgb = Vec::with_capacity(hw * hh * 3);
    for y in 0..hh {
        for x in 0..hw {
            for c in [2usize, 1, 0] {
                let at = |dx: usize, dy: usize| bgra[((2 * y + dy) * w + 2 * x + dx) * 4 + c] as u32;
                rgb.push(((at(0, 0) + at(1, 0) + at(0, 1) + at(1, 1) + 2) / 4) as u8);
            }
        }
    }
    (rgb, hw as u32, hh as u32)
}

/// RGB を PNG に（速さ優先の縮め方）。
pub(crate) fn encode(rgb: &[u8], w: u32, h: u32) -> Option<Vec<u8>> {
    let mut out = Vec::new();
    let mut enc = png::Encoder::new(&mut out, w, h);
    enc.set_color(png::ColorType::Rgb);
    enc.set_depth(png::BitDepth::Eight);
    enc.set_compression(png::Compression::Fast);
    enc.set_filter(png::Filter::Sub);
    enc.write_header().ok()?.write_image_data(rgb).ok()?;
    Some(out)
}

/// 窓の題名を残さないよう、残す名前はプロセス名だけ（英数字と . _ - 以外は _）。
pub(crate) fn safe(s: &str) -> String {
    s.chars().map(|c| if c.is_ascii_alphanumeric() || ".-_".contains(c) { c } else { '_' }).collect()
}

/// 覚える窓: `title` があればその題名を含む窓、無ければ前に出ている窓（最上位の窓）。覚えない窓なら理由。
fn target(title: Option<&str>) -> Result<(HWND, String), &'static str> {
    if let Some(part) = title {
        let h = crate::picker::find_by_title(part).ok_or("その題名の窓が見つからない")?;
        if unsafe { IsIconic(h).as_bool() } {
            return Err("窓が最小化されている");
        }
        return Ok((h, crate::picker::process_name(h)));
    }
    let h = unsafe { GetAncestor(GetForegroundWindow(), GA_ROOT) };
    if h.is_invalid() || unsafe { IsIconic(h).as_bool() } {
        return Err("前に出ている窓がない");
    }
    let exe = crate::picker::process_name(h);
    let lower = exe.to_ascii_lowercase();
    if lower.starts_with("kasane") {
        return Err("kasane 自身");
    }
    if crate::pipeline::kind_of(&exe) == "chat" {
        return Err("チャットのアプリ（覚えない）");
    }
    Ok((h, exe))
}

/// `kasane clip [--fps 6] [--title 題名の一部] [--flag-after 秒 [--once]]`
/// （`--title` で決めた窓だけを覚える。`--flag-after` は試験用: その秒数で印を付け、`--once` なら残して終わる）
pub fn run(args: &[String]) -> i32 {
    let arg = |name: &str| args.iter().position(|a| a == name).and_then(|i| args.get(i + 1)).cloned();
    let fps: u64 = arg("--fps").and_then(|v| v.parse().ok()).unwrap_or(6);
    let title = arg("--title");
    let auto_flag = arg("--flag-after").and_then(|v| v.parse::<f64>().ok()).map(Duration::from_secs_f64);
    let once = args.iter().any(|a| a == "--once");
    let started = Instant::now();
    let mut auto_flagged = false;
    let raw_every = Duration::from_millis(1000 / fps.clamp(1, 30));
    let _ =
        unsafe { windows::Win32::System::Com::CoInitializeEx(None, windows::Win32::System::Com::COINIT_MULTITHREADED) };
    if let Err(e) = unsafe { RegisterHotKey(None, HOTKEY_FLAG, MOD_CONTROL | MOD_ALT | MOD_NOREPEAT, u32::from(b'J')) }
    {
        eprintln!("Ctrl+Alt+J を使えません（ほかのアプリが使っているかもしれません）: {e}");
        return 1;
    }
    println!(
        "kasane clip: 前に出ている窓を覚えています。訳がおかしいと思ったら Ctrl+Alt+J（前 {} 秒・後 {} 秒を残します）。\
         終わるときは Ctrl+C。残し場所: {}",
        BEFORE.as_secs(),
        AFTER.as_secs(),
        dir().display()
    );
    // 縮める係（PNG にするのは別のスレッドで）
    let ring: Arc<Mutex<VecDeque<Shot>>> = Arc::new(Mutex::new(VecDeque::new()));
    let (jobs, rx) = mpsc::channel::<Job>();
    {
        let ring = ring.clone();
        std::thread::spawn(move || {
            for j in rx {
                if let Some(png) = encode(&j.rgb, j.w, j.h) {
                    if let Ok(mut r) = ring.lock() {
                        r.push_back(Shot { raw: j.raw, at: j.at, w: j.w, h: j.h, png });
                    }
                }
            }
        });
    }
    let trace = crate::panel::dir().join("trace.jsonl");
    let mut trace_marks: VecDeque<(Instant, u64)> = VecDeque::new();
    let mut cap: Option<(isize, crate::wgc::WindowCapture, String)> = None;
    let (mut last_raw, mut last_screen, mut last_check, mut last_mark) =
        (None::<Instant>, None::<Instant>, None::<Instant>, None::<Instant>);
    let mut skipping: Option<&'static str> = None;
    // 押した時刻と、そのときの窓（残すのは AFTER たってから）
    let mut flagged: Option<(Instant, u128, String, Rect)> = None;
    let mut msg = MSG::default();
    loop {
        unsafe {
            while PeekMessageW(&mut msg, None, 0, 0, PM_REMOVE).as_bool() {
                if msg.message == WM_HOTKEY && msg.wParam.0 == HOTKEY_FLAG as usize {
                    match (&cap, flagged.is_some()) {
                        (Some((h, _, exe)), false) => {
                            let r = crate::geom::frame_bounds(HWND(*h as *mut _)).unwrap_or_default();
                            flagged = Some((Instant::now(), epoch_ms(), exe.clone(), r));
                            // 端末のベルで知らせる（BEL）
                            println!("  印を付けました（{exe}）。{} 秒後に残します", AFTER.as_secs());
                        }
                        (None, _) => {
                            println!("  いま覚えている窓がありません（{}）", skipping.unwrap_or("窓を待っています"))
                        }
                        (_, true) => println!("  前の印を残している途中です"),
                    }
                }
                let _ = TranslateMessage(&msg);
                DispatchMessageW(&msg);
            }
        }
        let now = Instant::now();
        if auto_flag.is_some_and(|d| now - started >= d) && !auto_flagged && flagged.is_none() {
            if let Some((h, _, exe)) = &cap {
                auto_flagged = true;
                let r = crate::geom::frame_bounds(HWND(*h as *mut _)).unwrap_or_default();
                flagged = Some((now, epoch_ms(), exe.clone(), r));
                println!("  （試験）印を付けました（{exe}）");
            }
        }
        // 前に出ている窓が変わったら、覚え直す（押したあと残すまでは変えない）
        if flagged.is_none() && last_check.is_none_or(|t| now - t >= Duration::from_millis(250)) {
            last_check = Some(now);
            match target(title.as_deref()) {
                Ok((h, exe)) if cap.as_ref().is_none_or(|(c, _, _)| *c != h.0 as isize) => {
                    match crate::wgc::WindowCapture::new(h) {
                        Ok(c) => {
                            println!("  覚えています: {exe}");
                            cap = Some((h.0 as isize, c, exe));
                            skipping = None;
                            if let Ok(mut r) = ring.lock() {
                                r.clear();
                            }
                        }
                        Err(e) => {
                            cap = None;
                            skipping = Some("取り込めない窓");
                            eprintln!("  取り込めません（{exe}）: {e}");
                        }
                    }
                }
                Ok(_) => {}
                Err(why) => {
                    if cap.is_some() || skipping != Some(why) {
                        if cap.take().is_some() {
                            println!("  覚えるのを止めました: {why}");
                        }
                        skipping = Some(why);
                        if let Ok(mut r) = ring.lock() {
                            r.clear();
                        }
                    }
                }
            }
        }
        if let Some((h, c, _)) = cap.as_mut() {
            c.poll();
            if last_raw.is_none_or(|t| now - t >= raw_every) {
                if let Some(f) = c.last() {
                    last_raw = Some(now);
                    let (rgb, w, h) = to_rgb(&f.bgra, f.w, f.h, false);
                    let _ = jobs.send(Job { raw: true, at: now, w, h, rgb });
                }
            }
            if last_screen.is_none_or(|t| now - t >= SCREEN_EVERY) {
                last_screen = Some(now);
                if let Some(r) = crate::geom::frame_bounds(HWND(*h as *mut _)) {
                    if let Some(px) = crate::capture::grab(r) {
                        let (rgb, w, h) = to_rgb(&px, r.w as u32, r.h as u32, true);
                        let _ = jobs.send(Job { raw: false, at: now, w, h, rgb });
                    }
                }
            }
        }
        // kasane の判定の記録の長さを覚えておく（残すとき、その間に書かれた行を切り出す）
        if last_mark.is_none_or(|t| now - t >= Duration::from_millis(500)) {
            last_mark = Some(now);
            trace_marks.push_back((now, std::fs::metadata(&trace).map(|m| m.len()).unwrap_or(0)));
        }
        let keep_from = flagged.as_ref().map_or(now, |f| f.0).checked_sub(BEFORE + Duration::from_millis(500));
        if let Some(from) = keep_from {
            while trace_marks.len() > 1 && trace_marks[1].0 <= from {
                trace_marks.pop_front();
            }
            if let Ok(mut r) = ring.lock() {
                while r.front().is_some_and(|s| s.at < from) {
                    r.pop_front();
                }
            }
        }
        if let Some((at, ms, exe, rect)) = flagged.clone() {
            if now - at >= AFTER + Duration::from_millis(300) {
                let shots: Vec<Shot> = ring.lock().map(|mut r| r.drain(..).collect()).unwrap_or_default();
                let since = trace_marks.front().map_or(0, |m| m.1);
                match save(&shots, at, ms, &exe, rect, &trace, since) {
                    Ok(p) => println!("  残しました: {}", p.display()),
                    Err(e) => eprintln!("  残せません: {e}"),
                }
                flagged = None;
                if once {
                    return 0;
                }
            }
        }
        std::thread::sleep(Duration::from_millis(5));
    }
}

/// 押した時刻 `at`（`ms` はそのときの UNIX 時刻）の前後の絵と記録を、新しい clip のフォルダに書く。
fn save(
    shots: &[Shot],
    at: Instant,
    ms: u128,
    exe: &str,
    rect: Rect,
    trace: &Path,
    since: u64,
) -> std::io::Result<PathBuf> {
    let d = dir().join(format!("{ms}_{}", safe(exe)));
    std::fs::create_dir_all(&d)?;
    let rel = |t: Instant| {
        t.checked_duration_since(at).map_or_else(|| -((at - t).as_millis() as i64), |x| x.as_millis() as i64)
    };
    let lo = -(BEFORE.as_millis() as i64);
    let hi = AFTER.as_millis() as i64 + 300;
    let mut frames = Vec::new();
    let (mut nraw, mut nscreen) = (0, 0);
    for s in shots.iter().filter(|s| (lo..=hi).contains(&rel(s.at))) {
        let name = if s.raw {
            nraw += 1;
            format!("raw_{:03}.png", nraw - 1)
        } else {
            nscreen += 1;
            format!("screen_{:03}.png", nscreen - 1)
        };
        std::fs::write(d.join(&name), &s.png)?;
        frames.push(json!({ "file": name, "kind": if s.raw { "raw" } else { "screen" }, "t_ms": rel(s.at), "w": s.w, "h": s.h }));
    }
    // kasane の判定の記録: 覚え始めた所から今までに書かれた行（記録が切り替わっていたら頭から）
    let mut lines = 0;
    if let Ok(mut f) = std::fs::File::open(trace) {
        let len = f.metadata().map(|m| m.len()).unwrap_or(0);
        let from = if since <= len { since } else { 0 };
        let mut buf = Vec::new();
        use std::io::Seek;
        if f.seek(std::io::SeekFrom::Start(from)).is_ok() && f.read_to_end(&mut buf).is_ok() {
            lines = buf.iter().filter(|&&b| b == b'\n').count();
            std::fs::write(d.join("trace.jsonl"), &buf)?;
        }
    }
    let settings: serde_json::Value = std::fs::read_to_string(crate::panel::dir().join("settings.json"))
        .ok()
        .and_then(|s| serde_json::from_str(&s).ok())
        .unwrap_or_default();
    let pick = |k: &str| settings.get(k).cloned().unwrap_or_default();
    let info = json!({
        "app": exe,
        "kind": crate::pipeline::kind_of(exe),
        "window": [rect.x, rect.y, rect.w, rect.h],
        "flag_epoch_ms": ms as u64,
        "before_ms": BEFORE.as_millis() as u64,
        "after_ms": AFTER.as_millis() as u64,
        "frames": frames,
        "trace_lines": lines,
        "settings": json!({ "engine": pick("engine"), "mode": pick("mode"), "motion": pick("motion"), "all_out": pick("all_out"), "k2": pick("k2") }),
    });
    std::fs::write(d.join("clip.json"), serde_json::to_string_pretty(&info).unwrap_or_default())?;
    trim();
    Ok(d)
}

/// 合計が上限を超えたら、古い clip から消す。
fn trim() {
    let Ok(read) = std::fs::read_dir(dir()) else { return };
    let size = |p: &Path| -> u64 {
        std::fs::read_dir(p).map(|r| r.flatten().filter_map(|e| e.metadata().ok()).map(|m| m.len()).sum()).unwrap_or(0)
    };
    let mut clips: Vec<(String, u64, PathBuf)> = read
        .flatten()
        .filter(|e| e.path().is_dir())
        .map(|e| (e.file_name().to_string_lossy().to_string(), size(&e.path()), e.path()))
        .collect();
    clips.sort_by(|a, b| a.0.cmp(&b.0)); // 名前の頭が時刻なので、名前の順 = 古い順
    let mut total: u64 = clips.iter().map(|c| c.1).sum();
    for (_, n, p) in clips {
        if total <= MAX_BYTES {
            break;
        }
        if std::fs::remove_dir_all(&p).is_ok() {
            total -= n;
        }
    }
}

// ---- 見るページ（kasane clips） ----

const PAGE: &str = include_str!("clip_view.html");

/// clip の名前・ファイルの名前として受け付けるか（フォルダの外へ出られないように）。
fn plain(s: &str) -> bool {
    !s.is_empty() && !s.starts_with('.') && s.chars().all(|c| c.is_ascii_alphanumeric() || "._-".contains(c))
}

fn respond(stream: &mut std::net::TcpStream, status: &str, kind: &str, body: &[u8]) {
    let head = format!(
        "HTTP/1.1 {status}\r\nContent-Type: {kind}\r\nContent-Length: {}\r\nCache-Control: no-store\r\nConnection: close\r\n\r\n",
        body.len()
    );
    let _ = stream.write_all(head.as_bytes());
    let _ = stream.write_all(body);
}

/// 残した clip の一覧（新しい順）。
fn list() -> serde_json::Value {
    let mut out: Vec<serde_json::Value> = std::fs::read_dir(dir())
        .map(|r| {
            r.flatten()
                .filter(|e| e.path().join("clip.json").exists())
                .filter_map(|e| {
                    let name = e.file_name().to_string_lossy().to_string();
                    let info: serde_json::Value =
                        serde_json::from_str(&std::fs::read_to_string(e.path().join("clip.json")).ok()?).ok()?;
                    let note: serde_json::Value = std::fs::read_to_string(e.path().join("annotation.json"))
                        .ok()
                        .and_then(|s| serde_json::from_str(&s).ok())
                        .unwrap_or_default();
                    Some(json!({ "name": name, "info": info, "annotation": note }))
                })
                .collect()
        })
        .unwrap_or_default();
    out.sort_by(|a, b| b["name"].as_str().cmp(&a["name"].as_str()));
    json!(out)
}

fn handle(mut stream: std::net::TcpStream) {
    let mut reader = BufReader::new(match stream.try_clone() {
        Ok(s) => s,
        Err(_) => return,
    });
    let mut line = String::new();
    if reader.read_line(&mut line).is_err() {
        return;
    }
    let mut parts = line.split_whitespace();
    let (method, path) = (parts.next().unwrap_or(""), parts.next().unwrap_or("/").to_string());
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
    let seg: Vec<&str> = path.trim_start_matches('/').split('/').collect();
    match (method, seg.as_slice()) {
        ("GET", [""]) => respond(&mut stream, "200 OK", "text/html; charset=utf-8", PAGE.as_bytes()),
        ("GET", ["api", "clips"]) => respond(&mut stream, "200 OK", "application/json", list().to_string().as_bytes()),
        ("GET", ["clips", name, file]) if plain(name) && plain(file) => {
            match std::fs::read(dir().join(name).join(file)) {
                Ok(b) => {
                    let kind = if file.ends_with(".png") { "image/png" } else { "application/json; charset=utf-8" };
                    respond(&mut stream, "200 OK", kind, &b)
                }
                Err(_) => respond(&mut stream, "404 Not Found", "text/plain", b"not found"),
            }
        }
        ("POST", ["api", "clips", name, "annotation"]) if plain(name) && length <= 2 * 1024 * 1024 => {
            let mut body = vec![0u8; length];
            let ok = reader.read_exact(&mut body).is_ok()
                && serde_json::from_slice::<serde_json::Value>(&body).is_ok()
                && dir().join(name).is_dir()
                && std::fs::write(dir().join(name).join("annotation.json"), &body).is_ok();
            if ok {
                respond(&mut stream, "200 OK", "application/json", b"{\"ok\":true}")
            } else {
                respond(&mut stream, "400 Bad Request", "text/plain", b"could not save")
            }
        }
        _ => respond(&mut stream, "404 Not Found", "text/plain", b"not found"),
    }
}

/// `kasane clips [--port N] [--no-open]`: 見るページを開く（Ctrl+C で止める）。
pub fn serve(args: &[String]) -> i32 {
    let port: u16 =
        args.iter().position(|a| a == "--port").and_then(|i| args.get(i + 1)).and_then(|v| v.parse().ok()).unwrap_or(0);
    let listener = match std::net::TcpListener::bind(("127.0.0.1", port)) {
        Ok(l) => l,
        Err(e) => {
            eprintln!("待ち受けられません: {e}");
            return 1;
        }
    };
    let port = listener.local_addr().map(|a| a.port()).unwrap_or(0);
    let url = format!("http://127.0.0.1:{port}/");
    println!("kasane clips: {url} を開きます（この PC の中だけ）。終わるときは Ctrl+C。残し場所: {}", dir().display());
    if !args.iter().any(|a| a == "--no-open") {
        let _ = std::process::Command::new("cmd").args(["/C", "start", "", &url]).spawn();
    }
    for stream in listener.incoming().flatten() {
        std::thread::spawn(move || handle(stream));
    }
    0
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn halves_and_encodes_frames() {
        // 4x2 の BGRA（左の 2x2 が赤 255、右の 2x2 が青 255）→ 2x1 の RGB
        let mut bgra = vec![0u8; 4 * 2 * 4];
        for y in 0..2 {
            for x in 0..4 {
                let i = (y * 4 + x) * 4;
                bgra[i..i + 4].copy_from_slice(if x < 2 { &[0, 0, 255, 255] } else { &[255, 0, 0, 255] });
            }
        }
        let (rgb, w, h) = to_rgb(&bgra, 4, 2, true);
        assert_eq!((w, h), (2, 1));
        assert_eq!(rgb, vec![255, 0, 0, 0, 0, 255]);
        let png = encode(&rgb, w, h).unwrap();
        assert_eq!(&png[1..4], b"PNG");
    }

    #[test]
    fn only_plain_names_are_served() {
        assert!(plain("1793400000000_flashback.exe"));
        assert!(plain("raw_001.png"));
        assert!(!plain(".."));
        assert!(!plain("..\\x"));
        assert!(!plain("a/b"));
        assert!(!plain(""));
        assert_eq!(safe("7Days Origins.exe"), "7Days_Origins.exe");
    }
}
