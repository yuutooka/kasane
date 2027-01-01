
use std::collections::{HashMap, HashSet};
use std::io::Write;
use std::path::{Path, PathBuf};
use std::sync::mpsc::{sync_channel, Receiver};
use std::sync::{Arc, Mutex};
use std::time::{Duration, Instant};

use windows::core::{w, PCWSTR};
use windows::Win32::Foundation::{FILETIME, HWND, LPARAM, LRESULT, WPARAM};
use windows::Win32::Graphics::Gdi::{
    BeginPaint, EndPaint, GetDC, IntersectClipRect, ReleaseDC, SetDIBitsToDevice, BITMAPINFO, BITMAPINFOHEADER,
    DIB_RGB_COLORS, HDC, PAINTSTRUCT,
};
use windows::Win32::System::LibraryLoader::GetModuleHandleW;
use windows::Win32::System::ProcessStatus::{GetProcessMemoryInfo, PROCESS_MEMORY_COUNTERS};
use windows::Win32::System::Threading::{GetCurrentProcess, GetProcessTimes};
use windows::Win32::UI::WindowsAndMessaging::*;

use crate::overlay::{Event, Overlays};
use crate::pipeline::{Readers, Translator};
use crate::tm::Tm;
use crate::trace;

const CLASS: PCWSTR = w!("kasane_replay_target");

/// 1 コマ（DIB のまま持つ。24・32 ビット）。
struct Dib {
    w: i32,
    h: i32,
    bpp: u16,
    top_down: bool,
    data: Vec<u8>,
    /// `data` の中の、画素の始まり
    off: usize,
}

/// 再生するコマ（ファイルと、最初のコマからの時刻 ms）。
struct FrameFile {
    path: PathBuf,
    t_ms: i64,
}

/// 試し用の仮想の画面の左上（環境変数 `KASANE_TEST_AT`、"x,y"）。仮想の画面が無い・つないでいないときは None
/// （試しは今までどおり主画面で流れる。docs/testing-screen.md）。
pub fn test_screen_at() -> Option<String> {
    let v = std::env::var("KASANE_TEST_AT").ok()?;
    let xy: Vec<i32> = v.split(',').filter_map(|x| x.trim().parse().ok()).collect();
    (xy.len() == 2).then(|| format!("{},{}", xy[0], xy[1]))
}

fn arg(args: &[String], name: &str) -> Option<String> {
    args.iter().position(|a| a == name).and_then(|i| args.get(i + 1)).cloned()
}

fn num<T: std::str::FromStr>(args: &[String], name: &str, default: T) -> T {
    arg(args, name).and_then(|v| v.parse().ok()).unwrap_or(default)
}

/// 録画（mp4 など）をそのまま再生する（ffmpeg でコマにする。コマを絵のファイルに書き出さない: 1920x1200 の 30 fps を
/// PNG にすると 1 分で数 GB になる）。`--from 秒`・`--to 秒` で区切り、`--fps` の間でコマにする。
struct VideoSrc {
    path: PathBuf,
    from: f64,
    to: f64,
    fps: f64,
    w: i32,
    h: i32,
}

fn ffmpeg_tool(name: &str) -> String {
    let var = if name == "ffmpeg" { "KASANE_FFMPEG" } else { "KASANE_FFPROBE" };
    std::env::var(var).unwrap_or_else(|_| name.to_string())
}

impl VideoSrc {
    fn open(path: &Path, args: &[String]) -> Option<Result<Self, String>> {
        let ext = path.extension().and_then(|e| e.to_str()).unwrap_or("").to_ascii_lowercase();
        if !path.is_file() || !matches!(ext.as_str(), "mp4" | "mkv" | "mov" | "webm" | "avi") {
            return None;
        }
        Some((|| {
            let out = std::process::Command::new(ffmpeg_tool("ffprobe"))
                .args(["-v", "error", "-select_streams", "v:0", "-show_entries", "stream=width,height:format=duration"])
                .args(["-of", "json"])
                .arg(path)
                .output()
                .map_err(|e| format!("ffprobe を起動できません（PATH か KASANE_FFPROBE）: {e}"))?;
            let v: serde_json::Value =
                serde_json::from_slice(&out.stdout).map_err(|e| format!("ffprobe の出力を読めません: {e}"))?;
            let w = v["streams"][0]["width"].as_i64().ok_or("録画の幅が分かりません")? as i32;
            let h = v["streams"][0]["height"].as_i64().ok_or("録画の高さが分かりません")? as i32;
            let duration: f64 = v["format"]["duration"].as_str().and_then(|d| d.parse().ok()).unwrap_or(0.0);
            let from = num(args, "--from", 0.0f64).max(0.0);
            let to = arg(args, "--to").and_then(|t| t.parse::<f64>().ok()).unwrap_or(duration).min(duration.max(from));
            let fps = num(args, "--fps", 30.0f64).clamp(1.0, 60.0);
            // --size 幅x高さ: 縮めて映す（試し画面 1920x1080 に 1920x1200 の録画を収めるときなど）。偶数にそろえる
            let (w, h) = match arg(args, "--size").and_then(|v| v.split_once('x').map(|(a, b)| (a.parse::<i32>(), b.parse::<i32>()))) {
                Some((Ok(a), Ok(b))) if a > 0 && b > 0 => (a & !1, b & !1),
                _ => (w, h),
            };
            if to <= from {
                return Err(format!("{}: 区切りが空です（--from {from} --to {to}）", path.display()));
            }
            Ok(Self { path: path.to_path_buf(), from, to, fps, w, h })
        })())
    }

    /// コマの並び（時刻だけ。絵は `frames` で ffmpeg から読む）。
    fn list(&self) -> Vec<FrameFile> {
        let n = ((self.to - self.from) * self.fps).floor().max(1.0) as usize;
        (0..n).map(|i| FrameFile { path: self.path.clone(), t_ms: (i as f64 * 1000.0 / self.fps).round() as i64 }).collect()
    }

    /// 1 回り分のコマ（ffmpeg の生の BGRA を 1 コマずつ読む）。
    fn frames(&self) -> Result<impl Iterator<Item = Result<Dib, String>>, String> {
        use std::io::Read;
        let mut child = std::process::Command::new(ffmpeg_tool("ffmpeg"))
            .args(["-v", "error", "-ss", &format!("{:.3}", self.from), "-to", &format!("{:.3}", self.to), "-i"])
            .arg(&self.path)
            .args(["-vf", &format!("fps={},scale={}:{}", self.fps, self.w, self.h), "-pix_fmt", "bgra", "-f", "rawvideo", "-"])
            .stdout(std::process::Stdio::piped())
            .stderr(std::process::Stdio::null())
            .spawn()
            .map_err(|e| format!("ffmpeg を起動できません（PATH か KASANE_FFMPEG）: {e}"))?;
        let mut out = child.stdout.take().ok_or("ffmpeg の出力を受け取れません")?;
        let (w, h) = (self.w, self.h);
        let size = (w * h * 4) as usize;
        let mut done = false;
        Ok(std::iter::from_fn(move || {
            if done {
                return None;
            }
            let mut data = vec![0u8; size];
            match out.read_exact(&mut data) {
                Ok(()) => Some(Ok(Dib { w, h, bpp: 32, top_down: true, data, off: 0 })),
                Err(_) => {
                    done = true;
                    let _ = child.wait();
                    None
                }
            }
        }))
    }
}

/// フォルダのコマの並び。`clip.json` があればその `raw` のコマ、無ければ名前の順の BMP・PNG を `fps` で。
fn list_frames(dir: &Path, fps: f64) -> Result<Vec<FrameFile>, String> {
    if let Ok(text) = std::fs::read_to_string(dir.join("clip.json")) {
        let v: serde_json::Value = serde_json::from_str(&text).map_err(|e| format!("clip.json を読めません: {e}"))?;
        let mut out: Vec<FrameFile> = v["frames"]
            .as_array()
            .into_iter()
            .flatten()
            .filter(|f| f["kind"] == "raw")
            .filter_map(|f| Some(FrameFile { path: dir.join(f["file"].as_str()?), t_ms: f["t_ms"].as_i64()? }))
            .collect();
        out.sort_by_key(|f| f.t_ms);
        if let Some(t0) = out.first().map(|f| f.t_ms) {
            out.iter_mut().for_each(|f| f.t_ms -= t0);
            return Ok(out);
        }
    }
    let mut names: Vec<PathBuf> = std::fs::read_dir(dir)
        .map_err(|e| format!("{} を開けません: {e}", dir.display()))?
        .flatten()
        .map(|e| e.path())
        .filter(|p| {
            p.extension().and_then(|e| e.to_str()).is_some_and(|e| matches!(e.to_ascii_lowercase().as_str(), "bmp" | "png"))
        })
        .collect();
    names.sort();
    if names.is_empty() {
        return Err(format!("{} にコマ（BMP・PNG）がありません", dir.display()));
    }
    Ok(names
        .into_iter()
        .enumerate()
        .map(|(i, path)| FrameFile { path, t_ms: (i as f64 * 1000.0 / fps.max(1.0)).round() as i64 })
        .collect())
}

fn load(path: &Path) -> Result<Dib, String> {
    let ext = path.extension().and_then(|e| e.to_str()).unwrap_or("").to_ascii_lowercase();
    if ext == "png" {
        return load_png(path);
    }
    let data = std::fs::read(path).map_err(|e| format!("{}: {e}", path.display()))?;
    let u32_at = |i: usize| data.get(i..i + 4).map(|b| u32::from_le_bytes([b[0], b[1], b[2], b[3]]));
    let bad = || format!("{}: 読めない BMP です（24・32 ビットの圧縮なしだけ）", path.display());
    if data.get(..2) != Some(b"BM") {
        return Err(bad());
    }
    let off = u32_at(10).ok_or_else(bad)? as usize;
    let (w, h) = (u32_at(18).ok_or_else(bad)? as i32, u32_at(22).ok_or_else(bad)? as i32);
    let bpp = data.get(28..30).map(|b| u16::from_le_bytes([b[0], b[1]])).ok_or_else(bad)?;
    let compression = u32_at(30).ok_or_else(bad)?;
    let row = ((w.unsigned_abs() as usize * bpp as usize).div_ceil(32)) * 4;
    let ok = w > 0
        && h != 0
        && (bpp == 24 || bpp == 32)
        && (compression == 0 || (compression == 3 && bpp == 32))
        && data.len() >= off + row * h.unsigned_abs() as usize;
    if !ok {
        return Err(bad());
    }
    Ok(Dib { w, h: h.abs(), bpp, top_down: h < 0, data, off })
}

fn load_png(path: &Path) -> Result<Dib, String> {
    let err = |e: String| format!("{}: {e}", path.display());
    let file = std::fs::File::open(path).map_err(|e| err(e.to_string()))?;
    let mut reader = png::Decoder::new(std::io::BufReader::new(file)).read_info().map_err(|e| err(e.to_string()))?;
    let mut px = vec![0u8; reader.output_buffer_size().ok_or_else(|| err("大きすぎます".into()))?];
    let info = reader.next_frame(&mut px).map_err(|e| err(e.to_string()))?;
    let n = match (info.color_type, info.bit_depth) {
        (png::ColorType::Rgb, png::BitDepth::Eight) => 3,
        (png::ColorType::Rgba, png::BitDepth::Eight) => 4,
        other => return Err(err(format!("この形の PNG は読めません: {other:?}"))),
    };
    let (w, h) = (info.width as usize, info.height as usize);
    let mut data = vec![0u8; w * h * 4];
    for (o, p) in data.chunks_exact_mut(4).zip(px.chunks_exact(n)) {
        o.copy_from_slice(&[p[2], p[1], p[0], 255]);
    }
    Ok(Dib { w: w as i32, h: h as i32, bpp: 32, top_down: true, data, off: 0 })
}

unsafe fn blit(dc: HDC, d: &Dib) {
    let mut info = BITMAPINFO::default();
    info.bmiHeader.biSize = std::mem::size_of::<BITMAPINFOHEADER>() as u32;
    info.bmiHeader.biWidth = d.w;
    info.bmiHeader.biHeight = if d.top_down { -d.h } else { d.h };
    info.bmiHeader.biPlanes = 1;
    info.bmiHeader.biBitCount = d.bpp;
    SetDIBitsToDevice(
        dc,
        0,
        0,
        d.w as u32,
        d.h as u32,
        0,
        0,
        0,
        d.h as u32,
        d.data[d.off..].as_ptr() as *const _,
        &info,
        DIB_RGB_COLORS,
    );
}

/// 前のコマと違う所の外接矩形（窓の座標、上から下。x0, y0, x1, y1）。比べられない（大きさ・形が違う）なら None、
/// 同じなら Some(None)。
fn changed_box(a: &Dib, b: &Dib) -> Option<Option<(i32, i32, i32, i32)>> {
    if (a.w, a.h, a.bpp, a.top_down) != (b.w, b.h, b.bpp, b.top_down) {
        return None;
    }
    let bytes = (a.bpp / 8) as usize;
    let row = ((a.w as usize * a.bpp as usize).div_ceil(32)) * 4;
    let (mut x0, mut y0, mut x1, mut y1) = (i32::MAX, i32::MAX, -1, -1);
    for r in 0..a.h as usize {
        let (ra, rb) =
            (&a.data[a.off + r * row..][..a.w as usize * bytes], &b.data[b.off + r * row..][..b.w as usize * bytes]);
        if ra == rb {
            continue;
        }
        let first = ra.iter().zip(rb).position(|(p, q)| p != q).unwrap_or(0) / bytes;
        let last = ra.iter().zip(rb).rposition(|(p, q)| p != q).unwrap_or(0) / bytes;
        let y = if a.top_down { r as i32 } else { a.h - 1 - r as i32 };
        (x0, x1, y0, y1) = (x0.min(first as i32), x1.max(last as i32), y0.min(y), y1.max(y));
    }
    Some((x1 >= 0).then_some((x0, y0, x1 + 1, y1 + 1)))
}

/// いま映しているコマ（描き直しの知らせが来たら、これを描く）。
static CURRENT: Mutex<Option<Arc<Dib>>> = Mutex::new(None);

unsafe extern "system" fn target_proc(h: HWND, m: u32, wp: WPARAM, lp: LPARAM) -> LRESULT {
    match m {
        WM_PAINT => {
            let mut ps = PAINTSTRUCT::default();
            let dc = BeginPaint(h, &mut ps);
            if let Some(d) = CURRENT.lock().ok().and_then(|c| c.clone()) {
                blit(dc, &d);
            }
            let _ = EndPaint(h, &ps);
            LRESULT(0)
        }
        // 地を塗らない（コマを映す前の白い絵を取り込ませない）
        WM_ERASEBKGND => LRESULT(1),
        WM_DESTROY => {
            PostQuitMessage(0);
            LRESULT(0)
        }
        _ => DefWindowProcW(h, m, wp, lp),
    }
}

/// `kasane replay-target <フォルダ> [--fps 30] [--hold-ms 3000] [--loops 1] [--gap-ms 0] [--tail-ms 1500] [--at x,y]
/// [--top]`: コマを映す窓。最初のコマを `hold` のあいだ映してから（その間に読んで訳を出せる）、記録の間隔で `loops` 回
/// 流し、最後のコマを `tail` のあいだ映して終わる。窓はほかの窓のいちばん後ろに、手前に出さずに置く（`--top` で手前）。
pub fn target(args: &[String]) -> i32 {
    let Some(dir) = args.first().filter(|a| !a.starts_with("--")) else {
        eprintln!("使い方: kasane replay-target <フォルダ> [--fps 30] [--hold-ms 3000] [--loops 1]");
        return 2;
    };
    let video = match VideoSrc::open(Path::new(dir), args) {
        Some(Ok(v)) => Some(Arc::new(v)),
        Some(Err(e)) => {
            eprintln!("{e}");
            return 1;
        }
        None => None,
    };
    let frames = match video.as_ref().map(|v| Ok(v.list())).unwrap_or_else(|| list_frames(Path::new(dir), num(args, "--fps", 30.0))) {
        Ok(f) => f,
        Err(e) => {
            eprintln!("{e}");
            return 1;
        }
    };
    let (hold, gap, tail) = (num(args, "--hold-ms", 3000i64), num(args, "--gap-ms", 0i64), num(args, "--tail-ms", 1500i64));
    let loops = num(args, "--loops", 1usize).max(1);
    let at: Vec<i32> = arg(args, "--at").map(|v| v.split(',').filter_map(|x| x.parse().ok()).collect()).unwrap_or_default();
    let first = match video.as_ref().map_or_else(
        || load(&frames[0].path),
        |v| v.frames().and_then(|mut f| f.next().unwrap_or_else(|| Err("録画のコマを読めません".into()))),
    ) {
        Ok(d) => Arc::new(d),
        Err(e) => {
            eprintln!("{e}");
            return 1;
        }
    };
    let span = frames.last().map_or(0, |f| f.t_ms);
    // (何回り目, コマの番号) の順に、先読みして渡す（読み込みで映す時刻を遅らせない）
    let (tx, rx) = sync_channel::<(i64, Result<Dib, String>)>(3);
    let files: Vec<(PathBuf, i64)> = frames.iter().map(|f| (f.path.clone(), f.t_ms)).collect();
    let video_feed = video.clone();
    std::thread::spawn(move || {
        for l in 0..loops as i64 {
            if let Some(v) = &video_feed {
                // 録画: 回りごとに ffmpeg で頭から読み直す（1 回り目の 1 コマ目は上で読んで映してある）
                let decoded = match v.frames() {
                    Ok(f) => f,
                    Err(e) => {
                        let _ = tx.send((hold + l * (span + gap), Err(e)));
                        return;
                    }
                };
                for ((_, t), d) in files.iter().zip(decoded).skip(usize::from(l == 0)) {
                    if tx.send((hold + l * (span + gap) + t, d)).is_err() {
                        return;
                    }
                }
                continue;
            }
            for (path, t) in files.iter().skip(usize::from(l == 0)) {
                if tx.send((hold + l * (span + gap) + t, load(path))).is_err() {
                    return;
                }
            }
        }
    });
    unsafe {
        windows::Win32::Media::timeBeginPeriod(1);
        let Ok(instance) = GetModuleHandleW(None) else { return 1 };
        let wc = WNDCLASSEXW {
            cbSize: std::mem::size_of::<WNDCLASSEXW>() as u32,
            lpfnWndProc: Some(target_proc),
            hInstance: instance.into(),
            hCursor: LoadCursorW(None, IDC_ARROW).unwrap_or_default(),
            lpszClassName: CLASS,
            ..Default::default()
        };
        RegisterClassExW(&wc);
        if let Ok(mut c) = CURRENT.lock() {
            *c = Some(first.clone());
        }
        let Ok(h) = CreateWindowExW(
            WS_EX_NOACTIVATE,
            CLASS,
            w!("kasane replay target"),
            WS_POPUP,
            at.first().copied().unwrap_or(0),
            at.get(1).copied().unwrap_or(0),
            first.w,
            first.h,
            None,
            None,
            Some(instance.into()),
            None,
        ) else {
            return 1;
        };
        let after = if args.iter().any(|a| a == "--top") { HWND_TOP } else { HWND_BOTTOM };
        let _ = SetWindowPos(h, Some(after), 0, 0, 0, 0, SWP_NOMOVE | SWP_NOSIZE | SWP_NOACTIVATE | SWP_SHOWWINDOW);
        let start = Instant::now();
        // 測りの道具のため: 再生を始める時刻（はじめのコマを `hold` 映したあと。QPC の 100 ns）を、読み手の側
        // （`kasane bench replay`）が渡したファイルに書く。読み手が判定の記録の時計に直して残す（`replay_clock`）
        if let Some(path) = std::env::var_os("KASANE_REPLAY_CLOCK") {
            let _ = std::fs::write(path, (crate::lag::now_100ns() + hold * 10_000).to_string());
        }
        let at_ms = |ms: i64| start + Duration::from_millis(ms.max(0) as u64);
        let mut next = next_frame(&rx);
        let mut end = None;
        let mut msg = MSG::default();
        let dirty_only = std::env::var_os("KASANE_REPLAY_DIRTY").is_some();
        // KASANE_REPLAY_SHOWN=ファイル: コマごとに、再生を始めてからの時刻（ms）と、映すのが遅れた ms を残す（画面の側が止まった
        // のか、読み手が遅れたのかを、あとから分けられる）
        let mut shown = std::env::var_os("KASANE_REPLAY_SHOWN").and_then(|p| std::fs::File::create(p).ok());
        loop {
            while PeekMessageW(&mut msg, None, 0, 0, PM_REMOVE).as_bool() {
                if msg.message == WM_QUIT {
                    return 0;
                }
                let _ = TranslateMessage(&msg);
                DispatchMessageW(&msg);
            }
            let now = Instant::now();
            match &next {
                Some((t, d)) if now >= at_ms(*t) => {
                    // KASANE_REPLAY_DIRTY: 前のコマと違う所だけを描き直す（本物のアプリのように、取り込みの変わった所
                    // = WGC の DirtyRegions が狭くなる。標準は毎コマ窓全体を描き、変わった所は毎コマ窓全体になる）
                    let prev = CURRENT.lock().ok().and_then(|c| c.clone());
                    let part = match (dirty_only, prev) {
                        (true, Some(p)) => changed_box(&p, d),
                        _ => None,
                    };
                    if part != Some(None) {
                        let dc = GetDC(Some(h));
                        if let Some(Some((x0, y0, x1, y1))) = part {
                            IntersectClipRect(dc, x0, y0, x1, y1);
                        }
                        blit(dc, d);
                        ReleaseDC(Some(h), dc);
                    }
                    if let Ok(mut c) = CURRENT.lock() {
                        *c = Some(d.clone());
                    }
                    if let Some(f) = &mut shown {
                        let _ = writeln!(f, "{} {}", t - hold, at_ms(*t).elapsed().as_millis());
                    }
                    next = next_frame(&rx);
                    if next.is_none() {
                        end = Some(Instant::now() + Duration::from_millis(tail.max(0) as u64));
                    }
                }
                None if end.is_none() => end = Some(now + Duration::from_millis(tail.max(0) as u64)),
                _ => {}
            }
            if end.is_some_and(|e| now >= e) {
                let _ = DestroyWindow(h);
                return 0;
            }
            std::thread::sleep(Duration::from_millis(1));
        }
    }
}

/// 次に映すコマ（時刻 ms と絵）。読めないコマは飛ばす。もう無ければ None。
fn next_frame(rx: &Receiver<(i64, Result<Dib, String>)>) -> Option<(i64, Arc<Dib>)> {
    loop {
        match rx.recv() {
            Ok((t, Ok(d))) => return Some((t, Arc::new(d))),
            Ok((_, Err(e))) => eprintln!("{e}"),
            Err(_) => return None,
        }
    }
}

/// drop で子プロセスを止める。
struct KillOnDrop(std::process::Child);

impl Drop for KillOnDrop {
    fn drop(&mut self) {
        if matches!(self.0.try_wait(), Ok(None)) {
            let _ = self.0.kill();
            let _ = self.0.wait();
        }
    }
}

fn window_of(pid: u32) -> HWND {
    unsafe {
        let mut h = FindWindowExW(None, None, CLASS, None).unwrap_or_default();
        while !h.is_invalid() {
            let mut owner = 0u32;
            GetWindowThreadProcessId(h, Some(&mut owner));
            if owner == pid {
                return h;
            }
            h = FindWindowExW(None, Some(h), CLASS, None).unwrap_or_default();
        }
        HWND::default()
    }
}

/// このプロセスが使った CPU の時間（秒。ユーザーとカーネルの合計）。
fn cpu_seconds() -> f64 {
    let (mut c, mut e, mut k, mut u) = (FILETIME::default(), FILETIME::default(), FILETIME::default(), FILETIME::default());
    unsafe {
        let _ = GetProcessTimes(GetCurrentProcess(), &mut c, &mut e, &mut k, &mut u);
    }
    let t = |f: FILETIME| ((f.dwHighDateTime as u64) << 32 | f.dwLowDateTime as u64) as f64 / 1e7;
    t(k) + t(u)
}

/// このプロセスのメモリ（MB）: いちばん多かったときの作業セットと、いまのコミット。
fn memory_mb() -> (f64, f64) {
    let mut m = PROCESS_MEMORY_COUNTERS::default();
    unsafe {
        let _ = GetProcessMemoryInfo(GetCurrentProcess(), &mut m, std::mem::size_of::<PROCESS_MEMORY_COUNTERS>() as u32);
    }
    (m.PeakWorkingSetSize as f64 / 1048576.0, m.PagefileUsage as f64 / 1048576.0)
}

fn kv<'a>(detail: &'a str, key: &str) -> Option<&'a str> {
    detail.split_whitespace().find_map(|p| p.strip_prefix(key).and_then(|v| v.strip_prefix('=')))
}

/// `a/b/c`（中央値・9 割・最大）の欄。
fn triple(detail: &str, key: &str) -> Option<[f64; 3]> {
    let mut it = kv(detail, key)?.split('/').map(|v| v.parse::<f64>());
    Some([it.next()?.ok()?, it.next()?.ok()?, it.next()?.ok()?])
}

fn quantile(v: &mut [f64], p: f64) -> f64 {
    if v.is_empty() {
        return 0.0;
    }
    v.sort_by(f64::total_cmp);
    v[((v.len() - 1) as f64 * p).round() as usize]
}

/// オーバーレイが受け付けた表示状態と、再生終了時まで観測した連続非表示時間。
#[derive(Default)]
struct Visibility {
    hidden_since: HashMap<u64, i64>,
    longest: i64,
    returned: usize,
    removed: usize,
}

impl Visibility {
    fn observe(&mut self, event: crate::overlay::MotionEvent) {
        use crate::overlay::MotionEvent::*;
        let (key, t, removed) = match event {
            Pause { key, t, paused: true } => {
                self.hidden_since.entry(key).or_insert(t);
                return;
            }
            Show { key, t, .. } | Pause { key, t, paused: false } => (key, t, false),
            Remove { key, t } => (key, t, true),
            _ => return,
        };
        if let Some(start) = self.hidden_since.remove(&key) {
            self.longest = self.longest.max(t - start);
            if removed {
                self.removed += 1;
            } else {
                self.returned += 1;
            }
        }
    }

    fn report(&self, end: i64) -> serde_json::Value {
        let longest = self.hidden_since.values().map(|start| end - start).max().unwrap_or(0).max(self.longest);
        serde_json::json!({
            "longest_hidden_ms": longest as f64 / 10_000.0,
            "resumed": self.returned, "removed_while_hidden": self.removed, "still_hidden": self.hidden_since.len()
        })
    }
}

pub fn metrics(events: &[trace::Event], secs: f64) -> serde_json::Value {
    let count = |code: &str| events.iter().filter(|e| e.code == code).count();
    let minutes = (secs / 60.0).max(1e-6);
    // 訳の寿命: 描いてから（`show` の id）、片付くまで（`gone`・`replaced_by_new` は訳の番号、`retypeset` は前の番号）
    let mut born: HashMap<u64, u64> = HashMap::new();
    let mut lives: Vec<f64> = Vec::new();
    let mut texts: HashSet<u64> = HashSet::new();
    let mut ems: HashMap<u64, Vec<f64>> = HashMap::new();
    // 隠した訳（訳の番号 → 隠した時刻）と、そのあと
    let mut hidden: HashMap<u64, u64> = HashMap::new();
    let mut hidden_ms: Vec<f64> = Vec::new();
    let mut after: HashMap<&str, usize> = HashMap::new();
    let mut reasons: HashMap<String, usize> = HashMap::new();
    // 新しく読んだ欠片と、描けたか・最後に描かなかった理由
    let mut fresh: HashMap<u64, Option<&str>> = HashMap::new();
    let mut shown_pieces: HashSet<u64> = HashSet::new();
    let mut close = |hidden: &mut HashMap<u64, u64>, id: u64, t: u64, how: &'static str| {
        if let Some(t0) = hidden.remove(&id) {
            hidden_ms.push((t - t0) as f64);
            *after.entry(how).or_default() += 1;
        }
    };
    for e in events {
        let id_in = |key: &str| kv(&e.detail, key).and_then(|v| v.parse::<u64>().ok());
        match e.code {
            "new" => {
                fresh.entry(e.key).or_insert(None);
            }
            "show" => {
                texts.insert(e.fp);
                shown_pieces.insert(e.key);
                if let Some(id) = id_in("id") {
                    born.insert(id, e.t_ms);
                }
            }
            "adopt_same" | "note" => {
                shown_pieces.insert(e.key);
            }
            "gone" | "replaced_by_new" => {
                if let Some(t0) = born.remove(&e.key) {
                    lives.push((e.t_ms - t0) as f64);
                }
                close(&mut hidden, e.key, e.t_ms, "removed");
            }
            "retypeset" => {
                if let Some(id) = id_in("previous_id") {
                    if let Some(t0) = born.remove(&id) {
                        lives.push((e.t_ms - t0) as f64);
                    }
                    close(&mut hidden, id, e.t_ms, "retypeset");
                }
            }
            "pause_changed" | "pause_covering" => {
                hidden.entry(e.key).or_insert(e.t_ms);
                let why = if e.code == "pause_covering" {
                    "covering"
                } else if e.detail.starts_with("dx=") {
                    "no_support"
                } else {
                    e.detail.as_str()
                };
                *reasons.entry(why.to_string()).or_default() += 1;
            }
            "resume_same" => close(&mut hidden, e.key, e.t_ms, "resumed"),
            "scroll_move" => close(&mut hidden, e.key, e.t_ms, "moved"),
            "verify_redraw" | "hold_redraw" => {
                if let Some(id) = id_in("id") {
                    close(&mut hidden, id, e.t_ms, "redrawn");
                }
            }
            _ => {}
        }
        if e.stage == trace::Stage::Place {
            if let Some(last) = fresh.get_mut(&e.key) {
                *last = Some(e.code);
            }
        }
        if matches!(e.code, "show" | "verify_redraw" | "hold_redraw") {
            if let Some(em) = kv(&e.detail, "source_em").and_then(|v| v.parse::<f64>().ok()) {
                ems.entry(e.fp).or_default().push(em);
            }
        }
    }
    let never: Vec<Option<&str>> = fresh.iter().filter(|(k, _)| !shown_pieces.contains(k)).map(|(_, v)| *v).collect();
    let mut never_why: HashMap<&str, usize> = HashMap::new();
    for w in &never {
        *never_why.entry(w.unwrap_or("waiting")).or_default() += 1;
    }
    let jitter: Vec<f64> = ems
        .values()
        .filter(|v| v.len() >= 2)
        .map(|v| v.iter().copied().fold(f64::MIN, f64::max) / v.iter().copied().fold(f64::MAX, f64::min).max(1e-6))
        .collect();
    // 遅れの記録（15 秒ごとと、終わるとき）: 中央値の欄は記録どうしの中央値、9 割・最大の欄は大きい方
    let lags: Vec<&str> = events.iter().filter(|e| e.code == "lag").map(|e| e.detail.as_str()).collect();
    let lag = |key: &str| -> serde_json::Value {
        let t: Vec<[f64; 3]> = lags.iter().filter_map(|d| triple(d, key)).collect();
        if t.is_empty() {
            return serde_json::Value::Null;
        }
        let mut p50: Vec<f64> = t.iter().map(|x| x[0]).collect();
        serde_json::json!([
            quantile(&mut p50, 0.5),
            t.iter().map(|x| x[1]).fold(0.0, f64::max),
            t.iter().map(|x| x[2]).fold(0.0, f64::max)
        ])
    };
    let sum = |key: &str| -> f64 { lags.iter().filter_map(|d| kv(d, key)?.parse::<f64>().ok()).sum() };
    let busy: Vec<f64> = lags.iter().filter_map(|d| kv(d, "busy")?.trim_end_matches('%').parse::<f64>().ok()).collect();
    let mut ocr_ms: Vec<f64> =
        events.iter().filter(|e| e.code == "ocr").filter_map(|e| kv(&e.detail, "ms")?.parse().ok()).collect();
    let mut k2_ms: Vec<f64> =
        events.iter().filter(|e| e.code == "k2").filter_map(|e| kv(&e.detail, "npu_ms")?.parse().ok()).collect();
    let shows = count("show");
    let per_min = |n: usize| (n as f64 / minutes * 10.0).round() / 10.0;
    let short = lives.iter().filter(|l| **l < 1000.0).count();
    // 遅れの記録の欄（入れ子のまま 1 つの json! に書くと、マクロの展開の深さの上限に届く）
    let lag = serde_json::json!({
        "records": lags.len(),
        "frames": sum("frames"),
        "tick_ms": lag("tick_ms"),
        "work_ms": lag("work_ms"),
        "busy_pct": if busy.is_empty() { 0.0 } else { busy.iter().sum::<f64>() / busy.len() as f64 },
        "age_ms": lag("age_ms"),
        "wgc_ms": lag("wgc_ms"),
        "readback_ms": lag("readback_ms"),
        "move_age_ms": lag("move_age_ms"),
        "show_ms": lag("show_ms"),
        "stalled_ms": sum("stalled_ms"),
        "painter_raised": sum("painter_raised"),
        // 入力欄とパスワード欄の問い合わせ（設定 `protect_inputs`）の回数と 1 回の時間
        "inputs": sum("inputs"),
        "inputs_ms": lag("inputs_ms"),
    });
    serde_json::json!({
        "secs": (secs * 10.0).round() / 10.0,
        "shows": shows,
        "texts": texts.len(),
        "shows_per_text": if texts.is_empty() { 0.0 } else { (shows as f64 / texts.len() as f64 * 100.0).round() / 100.0 },
        "life_ms_p50": quantile(&mut lives, 0.5),
        "ended": lives.len(),
        "ended_within_1s": short,
        "alive_at_end": born.len(),
        "hides": count("pause_changed") + count("pause_covering"),
        "hides_per_min": per_min(count("pause_changed") + count("pause_covering")),
        "hide_reasons": reasons,
        "hidden_ms_p50": quantile(&mut hidden_ms, 0.5),
        "after_hide": after,
        "holds": count("hold"),
        "stake_keeps": count("stake_keep"),
        "stake_move_hints": count("stake_move_hint"),
        "stake_before_paint": count("stake_before_paint"),
        "moves": count("scroll_move"),
        "container_moves": count("scroll_container"),
        "retypesets": count("retypeset"),
        "redraws": count("verify_redraw") + count("hold_redraw"),
        "replaced": count("replaced_by_new"),
        "gone": count("gone"),
        "new_pieces": fresh.len(),
        "never_shown": never.len(),
        "never_shown_why": never_why,
        "em_jitter_texts": jitter.len(),
        "em_jitter_over_1_15": jitter.iter().filter(|r| **r > 1.15).count(),
        "requests": count("request"),
        "ocr_passes": ocr_ms.len(),
        "ocr_ms_p50": quantile(&mut ocr_ms, 0.5),
        "k2_npu_ms_p50": quantile(&mut k2_ms, 0.5),
        "lag": lag,
    })
}

/// `kasane bench replay <フォルダ> [--loops 1] [--hold-ms 3000] [--tail-ms 1500] [--fps 30] [--all-out] [--judge]
/// [--collect] [--veto off|major|all] [--no-k2] [--auto-display-timing] [--source-lang 言語|auto] [--motion 名前] [--label 名前]
/// [--json ファイル] [--top]`
pub fn bench(args: &[String]) -> i32 {
    let Some(dir) = args.first().filter(|a| !a.starts_with("--")) else {
        eprintln!(
            "使い方: kasane bench replay <フォルダ> [--loops 1] [--all-out] [--low-latency] [--judge] [--collect] [--no-stakes] [--stake-keep] [--auto-display-timing] [--temporal-ground] [--local-light] [--user-settings] [--set 名前=値] [--source-lang 言語|auto] [--snapshot 表示.bmp] [--ground-dir フォルダ] [--json ファイル]"
        );
        return 2;
    };
    let has = |name: &str| args.iter().any(|a| a == name);
    let fps = num(args, "--fps", 30.0);
    let frames = match VideoSrc::open(Path::new(dir), args) {
        Some(v) => v.map(|v| v.list()),
        None => list_frames(Path::new(dir), fps),
    };
    let frames = match frames {
        Ok(f) => f,
        Err(e) => {
            eprintln!("{e}");
            return 1;
        }
    };
    let (hold, gap, tail) = (num(args, "--hold-ms", 3000u64), num(args, "--gap-ms", 0u64), num(args, "--tail-ms", 1500u64));
    let loops = num(args, "--loops", 1u64).max(1);
    let span = frames.last().map_or(0, |f| f.t_ms.max(0) as u64);
    let total = hold + loops * span + (loops - 1) * gap + tail;
    // --user-settings: この PC の settings.json の設定で再生する（使っている人の設定のまま試す。前は、下の旗のほかは
    // いつも標準の設定だった）。--set 名前=値: 設定を 1 つ変える（何度でも。値は JSON として読み、読めなければ文字列。
    // 例 --set fine_motion=false）。どちらかを使うと、--stake-keep などの旗は「入にする」だけの意味になる
    let sets: Vec<(String, serde_json::Value)> = args
        .windows(2)
        .filter(|w| w[0] == "--set")
        .filter_map(|w| w[1].split_once('=').map(|(k, v)| (k.to_string(), v.to_string())))
        .map(|(k, v)| {
            let value = serde_json::from_str(&v).unwrap_or(serde_json::Value::String(v));
            (k, value)
        })
        .collect();
    let custom = has("--user-settings") || !sets.is_empty();
    let d = if custom {
        let mut v = if has("--user-settings") {
            crate::panel::read("settings.json").unwrap_or_else(|| serde_json::json!({}))
        } else {
            serde_json::json!({})
        };
        for (k, value) in &sets {
            v[k.as_str()] = value.clone();
        }
        crate::panel::options_from(Some(&v))
    } else {
        crate::panel::Options::default()
    };
    // 旗: 標準の再生では書いたときだけ入。設定から始めるときは、設定の値か旗
    let flag = |name: &str, base: bool| has(name) || (custom && base);
    let judge = has("--judge");
    crate::panel::set_options(crate::panel::Options {
        // ゲームと同じ読み方: OCR だけ（試験用の窓に UIA で読める物は無い）。入力欄の問い合わせ（`protect_inputs`）は
        // 標準のまま入（配る版と同じ手間を測る。`--set protect_inputs=false` で切れる）
        uia: Some(false),
        all_out: flag("--all-out", d.all_out),
        // --low-latency: 低遅延（lag.rs。全力も入る）
        low_latency: flag("--low-latency", d.low_latency),
        judge,
        // --show-in-capture: 訳を画面の録画（ffmpeg の ddagrab・OBS）に写す（PV・見本の動画を撮るとき）
        capture: judge || has("--show-in-capture"),
        w1_collect: has("--collect"),
        // 杭の影（stake_shadow.rs）を切って、同じ版で入り切りを比べる
        stake_shadow: !has("--no-stakes"),
        stake_keep: flag("--stake-keep", d.stake_keep),
        clean_reading: flag("--clean-reading", d.clean_reading),
        choose_reading: flag("--choose-reading", d.choose_reading),
        read_while_moving: flag("--read-while-moving", d.read_while_moving),
        auto_display_timing: flag("--auto-display-timing", d.auto_display_timing),
        temporal_ground: flag("--temporal-ground", d.temporal_ground),
        k2: !has("--no-k2") && (!custom || d.k2),
        // --source-lang 言語|auto: 読む言語（試験的。lang.rs。標準は英語）
        source_lang: arg(args, "--source-lang")
            .and_then(|v| crate::lang::SourceLang::parse(&v))
            .unwrap_or(d.source_lang),
        w1_veto: match arg(args, "--veto").as_deref() {
            Some("off") => crate::panel::W1Veto::Off,
            Some("major") => crate::panel::W1Veto::Major,
            Some(_) => crate::panel::W1Veto::All,
            None if custom => d.w1_veto,
            None => crate::panel::W1Veto::All,
        },
        motion: arg(args, "--motion").as_deref().and_then(crate::panel::Motion::from_name).unwrap_or(d.motion),
        // --user-look: 見た目と割り付けは、この PC の settings.json のもの（入らない訳の扱い・大きさ・書体・地の形・縁取り）。
        // 使っている人の画面で起きた割り付けを、同じ設定で再生する
        ..if has("--user-look") && !custom {
            let u = crate::panel::load_options();
            crate::panel::Options {
                fit: u.fit,
                scale: u.scale,
                match_original_size: u.match_original_size,
                font: u.font,
                shape: u.shape,
                outline: u.outline,
                ..d
            }
        } else {
            d
        }
    });
    // 設定から始めるとき（--user-settings・--set）は、その設定の全力の入り切り（前は旗だけを見ていて、設定で入れても
    // 間隔が標準のままだった）
    let options = crate::panel::options();
    crate::lag::apply(&options);
    // --engine <名前>: 実機の翻訳器（azure・deepl など。PV・見本の動画を本物の訳で撮るとき。デモの文を送る）
    let named = arg(args, "--engine");
    let engine = named.as_deref().unwrap_or(if has("--local-light") { "local-light" } else { "mock" });
    if engine == "mock" {
        std::env::set_var("KASANE_MOCK", "pseudo");
    }
    let translator = match Translator::start(engine) {
        Ok(t) => t,
        Err(why) => {
            eprintln!("翻訳の準備ができません: {why}");
            return 1;
        }
    };
    // 低遅延なら、下訳の係を先に立てておく（再生の最初の文までにモデルを読む）
    translator.sync_draft();
    let exe = std::env::current_exe().expect("current_exe");
    let mut cmd = std::process::Command::new(exe);
    // 映す側が再生を始める時刻（`replay_clock`）
    let clock = std::env::temp_dir().join(format!("kasane-replay-clock-{}.txt", std::process::id()));
    let _ = std::fs::remove_file(&clock);
    cmd.env("KASANE_REPLAY_CLOCK", &clock);
    cmd.arg("replay-target").arg(dir).args(["--fps", &fps.to_string(), "--hold-ms", &hold.to_string()]);
    cmd.args(["--loops", &loops.to_string(), "--gap-ms", &gap.to_string(), "--tail-ms", &(tail + 4000).to_string()]);
    for name in ["--from", "--to", "--size"] {
        if let Some(v) = arg(args, name) {
            cmd.args([name, v.as_str()]);
        }
    }
    // --at が無ければ、試し用の画面（tools/with-test-screen.ps1 が KASANE_TEST_AT に左上を入れる）。無ければ主画面の左上
    if let Some(at) = arg(args, "--at").or_else(test_screen_at) {
        cmd.args(["--at", &at]);
    }
    if has("--top") {
        cmd.arg("--top");
    }
    let Ok(child) = cmd.spawn() else {
        eprintln!("コマを映す窓を出せません");
        return 1;
    };
    let child = KillOnDrop(child);
    let pid = child.0.id();
    let mut t = HWND::default();
    if !crate::selftest::pump_until(15_000, || {
        t = window_of(pid);
        !t.is_invalid()
    }) {
        eprintln!("コマを映す窓が出ません");
        return 1;
    }
    // 映す窓は、はじめのコマを読み込む間は応答しないことがある（重い録画・PC が忙しいとき）。オーバーレイは 0.2 秒で
    // 応答しない窓には重ねないので、応答するまで待つ（前は「対象の窓が応答しません」で、その回の再生ごと失っていた）
    let responds = |t: HWND| unsafe {
        use windows::Win32::UI::WindowsAndMessaging::{SendMessageTimeoutW, SMTO_ABORTIFHUNG, SMTO_BLOCK, WM_NULL};
        let mut res = 0usize;
        SendMessageTimeoutW(t, WM_NULL, WPARAM(0), LPARAM(0), SMTO_ABORTIFHUNG | SMTO_BLOCK, 200, Some(&mut res)).0 != 0
    };
    if !crate::selftest::pump_until(10_000, || responds(t)) {
        eprintln!("コマを映す窓が応答しません");
        return 1;
    }
    if let Some(play) = std::fs::read_to_string(&clock).ok().and_then(|v| v.trim().parse::<i64>().ok()) {
        let in_ms = (play - crate::lag::now_100ns()) / 10_000;
        crate::trace::record("kasane.exe", 0, crate::trace::Stage::Change, "replay_clock", 0, "", None, format!("play_in_ms={in_ms}"));
    }
    let _ = std::fs::remove_file(&clock);
    let mut readers = Readers::new(translator, Arc::new(Mutex::new(Tm::in_memory())));
    let mut ovs = Overlays::new();
    *crate::overlay::MOTION_LOG.lock().unwrap() = Some(Vec::new());
    ovs.start(t);
    if let Some(feeder) = ovs.feeder(t) {
        readers.start(t, feeder);
    }
    let mut ready = None;
    crate::selftest::pump_until(3000, || {
        for e in ovs.drain() {
            match e {
                Event::Ready { overlay, .. } => ready = Some(Ok(HWND(overlay as *mut _))),
                Event::Failed { reason, .. } => ready = Some(Err(reason)),
                _ => {}
            }
        }
        ready.is_some()
    });
    let overlay = match ready.unwrap_or_else(|| Err("3 秒たっても返事がない".into())) {
        Ok(overlay) => overlay,
        Err(why) => {
            eprintln!("オーバーレイを出せません: {why}");
            return 1;
        }
    };
    let (started, cpu0) = (Instant::now(), cpu_seconds());
    let mut visibility = Visibility::default();
    crate::selftest::pump_until(total, || {
        ovs.drain();
        if let Some(log) = crate::overlay::MOTION_LOG.lock().unwrap().as_mut() {
            log.drain(..).for_each(|e| visibility.observe(e));
        }
        false
    });
    let visibility = {
        let mut guard = crate::overlay::MOTION_LOG.lock().unwrap();
        for event in guard.take().unwrap_or_default() {
            visibility.observe(event);
        }
        visibility.report(crate::lag::now_100ns())
    };
    let (secs, cpu) = (started.elapsed().as_secs_f64(), cpu_seconds() - cpu0);
    let (peak_mb, commit_mb) = memory_mb();
    // NPU を子のプロセスで動かしているなら、その分を足す（k2/host.rs。子は測り始めた後に立つので、CPU は子の全部。
    // 作業セットの最大は足すので、共有の DLL の分だけ多めに出る）
    let npu_host = crate::k2::host_usage();
    let (cpu, peak_mb, commit_mb) = match npu_host {
        Some((c, p, m)) => (cpu + c, peak_mb + p, commit_mb + m),
        None => (cpu, peak_mb, commit_mb),
    };
    let snapshot_failed = arg(args, "--snapshot").is_some_and(|path| {
        !crate::selftest::snapshot(&ovs, t, overlay, Path::new(&path))
    });
    let ground = arg(args, "--ground-dir").map(|dir| {
        let path = Path::new(&dir);
        std::fs::create_dir_all(path).map_err(|e| e.to_string())?;
        crate::probe::write_ground(&readers, t, &path.join("ground.png"))
    });
    // 読み取りを止める（終わるときに、遅れの記録の残りが書かれる）
    readers.stop(t.0 as isize);
    ovs.stop(t);
    drop(child);
    if snapshot_failed {
        eprintln!("再生の表示画像を保存できません");
        return 1;
    }
    let events = trace::recent(10_000);
    let mut m = metrics(&events, secs);
    m["visibility"] = visibility;
    m["engine"] = serde_json::json!(engine);
    match ground {
        Some(Ok((shown, restored))) => {
            m["ground_snapshot"] = serde_json::json!({"placements": shown, "restored_pixels": restored});
        }
        Some(Err(e)) => {
            eprintln!("背景の検証画像を保存できません: {e}");
            return 1;
        }
        None => {}
    }
    m["stake_keep_enabled"] = serde_json::json!(options.stake_keep);
    m["auto_display_timing"] = serde_json::json!(options.auto_display_timing);
    m["temporal_ground_enabled"] = serde_json::json!(options.temporal_ground);
    m["label"] = serde_json::json!(arg(args, "--label").unwrap_or_default());
    m["frames_in_clip"] = serde_json::json!(frames.len());
    m["cpu_cores"] = serde_json::json!((cpu / secs.max(1e-6) * 1000.0).round() / 1000.0);
    m["peak_ws_mb"] = serde_json::json!(peak_mb.round());
    m["commit_mb"] = serde_json::json!(commit_mb.round());
    m["npu_host"] = serde_json::json!(npu_host.map(|(c, p, m)| [(c * 100.0).round() / 100.0, p.round(), m.round()]));
    let lag = &m["lag"];
    let v = &m["visibility"];
    println!(
        "連続非表示の最長 {:.1} ms（再表示 {}・非表示中に消滅 {}・終了時も非表示 {}）",
        v["longest_hidden_ms"].as_f64().unwrap_or_default(), v["resumed"], v["removed_while_hidden"], v["still_hidden"]
    );
    let t3 = |v: &serde_json::Value| match v.as_array() {
        Some(a) => format!("{:.0}/{:.0}/{:.0}", a[0].as_f64().unwrap_or(0.0), a[1].as_f64().unwrap_or(0.0), a[2].as_f64().unwrap_or(0.0)),
        None => "-".into(),
    };
    println!(
        "replay {}: {:.1} 秒 | 見張り 1 フレーム {} ms・読み取りのスレッド {:.0}%・CPU {:.2} コア・メモリ 最大 {:.0} MB | \
         間隔 {} ms・絵の古さ {} ms・ずらすまで {} ms・描くまで {} ms・描き手を上げた {} 回",
        m["label"].as_str().unwrap_or(""),
        secs,
        t3(&lag["work_ms"]),
        lag["busy_pct"].as_f64().unwrap_or(0.0),
        m["cpu_cores"].as_f64().unwrap_or(0.0),
        peak_mb,
        t3(&lag["tick_ms"]),
        t3(&lag["age_ms"]),
        t3(&lag["move_age_ms"]),
        t3(&lag["show_ms"]),
        lag["painter_raised"].as_f64().unwrap_or(0.0),
    );
    println!(
        "  描いた {} 回（文 {} 種、1 文あたり {}）・寿命の中央値 {:.0} ms（終わった {}、うち 1 秒未満 {}、最後まで残った {}）| \
         隠した {} 回 {:?} → {:?} | ずらした {}（入れ物 {}）・待った {} | 組み直し {}・描き直し {}・替わった {}・消えた {} | \
         読んだ文 {}・描けなかった {} {:?} | 大きさの見立てのぶれ {}/{} | OCR {} 回 {:.0} ms・K2 {:.0} ms",
        m["shows"],
        m["texts"],
        m["shows_per_text"],
        m["life_ms_p50"].as_f64().unwrap_or(0.0),
        m["ended"],
        m["ended_within_1s"],
        m["alive_at_end"],
        m["hides"],
        m["hide_reasons"],
        m["after_hide"],
        m["moves"],
        m["container_moves"],
        m["holds"],
        m["retypesets"],
        m["redraws"],
        m["replaced"],
        m["gone"],
        m["new_pieces"],
        m["never_shown"],
        m["never_shown_why"],
        m["em_jitter_over_1_15"],
        m["em_jitter_texts"],
        m["ocr_passes"],
        m["ocr_ms_p50"].as_f64().unwrap_or(0.0),
        m["k2_npu_ms_p50"].as_f64().unwrap_or(0.0),
    );
    if let Some(path) = arg(args, "--json") {
        if let Err(e) = std::fs::write(&path, serde_json::to_string_pretty(&m).unwrap_or_default()) {
            eprintln!("{path} に書けません: {e}");
        }
    }
    0
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::trace::{Event, Stage};

    fn ev(t_ms: u64, stage: Stage, code: &'static str, key: u64, text: &str, detail: &str) -> Event {
        Event {
            t_ms,
            app: "x.exe".into(),
            frame: 0,
            stage,
            code,
            key,
            fp: trace::fingerprint(text),
            chars: text.len() as u32,
            rect: None,
            detail: detail.into(),
        }
    }

    #[test]
    fn metrics_follow_a_translation_from_show_to_removal() {
        let e = vec![
            ev(0, Stage::Fuse, "new", 1, "Save", ""),
            ev(0, Stage::Fuse, "new", 2, "Quit", ""),
            ev(10, Stage::Place, "moving", 2, "Quit", ""),
            ev(100, Stage::Present, "show", 1, "Save", "id=7 s=1.00 source_em=20.00"),
            ev(600, Stage::Motion, "pause_changed", 7, "Save", "no_shift"),
            ev(900, Stage::Fuse, "gone", 7, "Save", "misses=2"),
            ev(1000, Stage::Present, "show", 3, "Save", "id=8 s=1.00 source_em=30.00"),
            ev(1100, Stage::Change, "lag", 0, "", "mode=normal ticks=40 tick_ms=25/30/90 work_ms=3/5/9 busy=12.5% frames=30"),
        ];
        let m = metrics(&e, 60.0);
        assert_eq!((m["shows"].as_u64(), m["texts"].as_u64()), (Some(2), Some(1)));
        assert_eq!(m["life_ms_p50"].as_f64(), Some(800.0));
        assert_eq!((m["ended_within_1s"].as_u64(), m["alive_at_end"].as_u64()), (Some(1), Some(1)));
        assert_eq!(m["hide_reasons"]["no_shift"].as_u64(), Some(1));
        assert_eq!((m["after_hide"]["removed"].as_u64(), m["hidden_ms_p50"].as_f64()), (Some(1), Some(300.0)));
        assert_eq!((m["never_shown"].as_u64(), m["never_shown_why"]["moving"].as_u64()), (Some(1), Some(1)));
        assert_eq!((m["em_jitter_texts"].as_u64(), m["em_jitter_over_1_15"].as_u64()), (Some(1), Some(1)));
        assert_eq!(m["lag"]["work_ms"][0].as_f64(), Some(3.0));
        assert_eq!(m["lag"]["busy_pct"].as_f64(), Some(12.5));
    }

    #[test]
    fn hidden_intervals_end_on_resume_removal_or_replay_end() {
        use crate::overlay::MotionEvent::*;
        let mut v = Visibility::default();
        for e in [Pause { t: 10_000, key: 1, paused: true }, Pause { t: 20_000, key: 1, paused: true },
                  Pause { t: 40_000, key: 1, paused: false }, Pause { t: 50_000, key: 2, paused: true },
                  Remove { t: 65_000, key: 2 }, Pause { t: 70_000, key: 3, paused: true }] {
            v.observe(e);
        }
        assert_eq!(v.report(120_000), serde_json::json!({
            "longest_hidden_ms": 5.0, "resumed": 1, "removed_while_hidden": 1, "still_hidden": 1
        }));
    }

    #[test]
    fn frames_come_from_names_at_a_fixed_rate() {
        let dir = std::env::temp_dir().join(format!("kasane_replay_test_{}", std::process::id()));
        std::fs::create_dir_all(&dir).unwrap();
        for n in ["b.bmp", "a.bmp", "c.txt"] {
            std::fs::write(dir.join(n), b"x").unwrap();
        }
        let f = list_frames(&dir, 20.0).unwrap();
        let names: Vec<_> = f.iter().map(|x| x.path.file_name().unwrap().to_string_lossy().to_string()).collect();
        assert_eq!(names, ["a.bmp", "b.bmp"]);
        assert_eq!(f.iter().map(|x| x.t_ms).collect::<Vec<_>>(), [0, 50]);
        let _ = std::fs::remove_dir_all(&dir);
    }
}
