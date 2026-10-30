//! kasane — 画面の英語に日本語訳を重ねて表示する（ライブ版の Google レンズ翻訳を目指す）。
//!
//! カーソルの下の窓で Ctrl+Alt+T を押すと、その窓の英語（UI Automation で読めるもの）を訳して、
//! 元の文字を消した上に和文を重ねる。訳は窓を追いかけ、ほかの窓がかぶさるとその裏に隠れ、
//! マウスを乗せると原文が見える。
//! `kasane selftest` は自前の窓だけで、その動きを自動で確かめる。

mod capture;
mod change;
mod clicks;
mod engine;
mod geom;
mod gfx;
mod k2;
mod learn;
mod local;
#[allow(dead_code)] // 調査の試作を取り込んだもの。M1 で順に使い始める
mod look;
mod map;
mod net;
mod observe;
mod ocr;
mod overlay;
mod paint;
mod panel;
mod picker;
mod pipeline;
mod probe;
mod selftest;
#[allow(dead_code)]
mod tl;
mod tm;
mod trace;
mod uia;
mod wgc;

use std::collections::HashMap;
use std::sync::mpsc::{self, Receiver, TryRecvError};
use std::sync::{Arc, Mutex};
use std::time::{Duration, Instant};

use windows::Win32::UI::HiDpi::{SetProcessDpiAwarenessContext, DPI_AWARENESS_CONTEXT_PER_MONITOR_AWARE_V2};
use windows::Win32::UI::Input::KeyboardAndMouse::{RegisterHotKey, MOD_ALT, MOD_CONTROL, MOD_NOREPEAT};
use windows::Win32::UI::WindowsAndMessaging::{
    DispatchMessageW, GetMessageW, PostQuitMessage, SetTimer, TranslateMessage, MSG, WM_HOTKEY, WM_INPUT, WM_TIMER,
};

use overlay::{Event, Overlays, WM_APP_WAKE};

const HOTKEY_TOGGLE: i32 = 1;
const HOTKEY_REFRESH: i32 = 2;
const HOTKEY_MODE: i32 = 3;

fn main() {
    unsafe {
        // 座標はすべて物理ピクセルで扱う（WGC・DWM と揃える）
        let _ = SetProcessDpiAwarenessContext(DPI_AWARENESS_CONTEXT_PER_MONITOR_AWARE_V2);
    }
    if let Err(e) = overlay::register_class() {
        eprintln!("オーバーレイの窓のクラスを登録できません: {e}");
        std::process::exit(1);
    }
    let args: Vec<String> = std::env::args().skip(1).collect();
    let code = match args.first().map(String::as_str) {
        None => run_app(None),
        Some("--engine") if args.len() == 2 => run_app(Some(&args[1])),
        Some("selftest") => selftest::run(),
        Some("selftest-target") => selftest::target(),
        Some("probe") => probe::run(&args[1..]),
        Some("shot") => probe::shot(&args[1..]),
        Some("panel") => open_panel(),
        Some("uia") if args.len() == 2 => uia_dump(&args[1]),
        Some("k2") if args.len() == 2 => k2_dump(&args[1]),
        Some("translate") if args.len() >= 3 => translate_cli(&args[1], &args[2..]),
        Some(_) => {
            eprintln!(
                "使い方: kasane [--engine deepl|claude|sarashina|local|local-npu|local-quality]   ホットキーで窓を選ぶ（既定は操作パネルの設定、無ければ deepl）\n\
                 \x20      kasane selftest     自前の窓で自動テスト\n\
                 \x20      kasane uia <題名>   題名にその文字を含む窓から UIA で読んだ文字を表示する\n\
                 \x20      kasane k2 <題名>    題名にその文字を含む窓の文字の行を、K2（NPU）で見つけて表示する"
            );
            2
        }
    };
    std::process::exit(code);
}

/// 操作パネル（Godot、panel/）を開く。Godot は PATH の `godot`（Steam 版を起動する godot.cmd）を使う。
fn open_panel() -> i32 {
    use std::os::windows::process::CommandExt;
    let dir =
        std::env::var("KASANE_PANEL").unwrap_or_else(|_| concat!(env!("CARGO_MANIFEST_DIR"), "\\panel").to_string());
    const CREATE_NO_WINDOW: u32 = 0x0800_0000;
    match std::process::Command::new("cmd")
        .args(["/c", "godot", "--path", &dir])
        .creation_flags(CREATE_NO_WINDOW)
        .stdout(std::process::Stdio::null())
        .stderr(std::process::Stdio::null())
        .spawn()
    {
        Ok(_) => 0,
        Err(e) => {
            eprintln!("操作パネルを開けません（{dir}）: {e}");
            1
        }
    }
}

/// エンジンで訳してみる（確認用）。英文 1 つが 1 ブロック。
fn translate_cli(name: &str, texts: &[String]) -> i32 {
    let started = std::time::Instant::now();
    let mut engine = match engine::create(name) {
        Ok(e) => e,
        Err(e) => {
            eprintln!("{e}");
            return 1;
        }
    };
    let ready = started.elapsed().as_secs_f64() * 1000.0;
    let req = engine::Request {
        process: "kasane.exe".into(),
        title: "kasane translate".into(),
        kind: "desktop",
        blocks: texts
            .iter()
            .enumerate()
            .map(|(i, t)| engine::ReqBlock {
                id: i as u32 + 1,
                role: if t.split_whitespace().count() <= 3 { "button" } else { "text" },
                text: t.clone(),
                max: None,
                ctx: false,
                ja: None,
            })
            .collect(),
    };
    let sent = std::time::Instant::now();
    let mut first: Option<f64> = None;
    let result = engine.translate(&req, &mut |ids, ja, draft| {
        let ms = sent.elapsed().as_secs_f64() * 1000.0;
        first.get_or_insert(ms);
        let role = req.blocks.iter().find(|b| ids.contains(&b.id)).map(|b| b.role).unwrap_or("text");
        let fixed = tl::jastyle::normalize(ja, "", role, tl::jastyle::house_for(req.kind));
        println!("  {ids:?} {}{fixed}（{ms:.0} ms）", if draft { "下訳: " } else { "" });
    });
    let total = sent.elapsed().as_secs_f64() * 1000.0;
    match result {
        Ok(()) => {
            println!(
                "{}: 準備 {ready:.0} ms、最初の訳 {:.0} ms、全部 {total:.0} ms",
                engine.name(),
                first.unwrap_or(total)
            );
            0
        }
        Err(e) => {
            eprintln!("{}: {e}", engine.name());
            1
        }
    }
}

/// 題名に `part` を含む窓から、UIA で読める文字を表示する（読み取りの確認用）。
/// BMP（24・32 ビット。`kasane shot` が書く物）を、上から下の BGRA にする。
fn read_bmp(path: &str) -> Option<(Vec<u8>, usize, usize)> {
    let b = std::fs::read(path).ok()?;
    let u32at = |i: usize| u32::from_le_bytes([b[i], b[i + 1], b[i + 2], b[i + 3]]);
    let (offset, w, h, bpp) =
        (u32at(10) as usize, u32at(18) as i32, u32at(22) as i32, u16::from_le_bytes([b[28], b[29]]));
    let (w, top_down, h) = (w as usize, h < 0, h.unsigned_abs() as usize);
    let bytes = bpp as usize / 8;
    if bytes != 3 && bytes != 4 {
        return None;
    }
    let stride = (w * bytes).div_ceil(4) * 4;
    let mut out = vec![255u8; w * h * 4];
    for y in 0..h {
        let src = offset + stride * if top_down { y } else { h - 1 - y };
        for x in 0..w {
            out[(y * w + x) * 4..(y * w + x) * 4 + 3].copy_from_slice(b.get(src + x * bytes..src + x * bytes + 3)?);
        }
    }
    Some((out, w, h))
}

/// 窓の絵（題名の一部、または BMP のファイル）から K2（NPU）で行を見つけて表示する（M8 の確認用）。
fn k2_dump(part: &str) -> i32 {
    let image = if part.to_ascii_lowercase().ends_with(".bmp") {
        match read_bmp(part) {
            Some(i) => Some(i),
            None => {
                eprintln!("BMP を読めません: {part}");
                return 1;
            }
        }
    } else {
        None
    };
    let target = if image.is_none() {
        let Some(t) = picker::find_by_title(part) else {
            eprintln!("題名に「{part}」を含む窓が見つかりません");
            return 1;
        };
        Some(t)
    } else {
        None
    };
    let _ =
        unsafe { windows::Win32::System::Com::CoInitializeEx(None, windows::Win32::System::Com::COINIT_MULTITHREADED) };
    let started = std::time::Instant::now();
    let mut det = match k2::Detector::open() {
        Ok(d) => d,
        Err(e) => {
            eprintln!("K2 を開けません: {e}");
            return 1;
        }
    };
    println!("K2: {}（{:.2} s）", det.about(), started.elapsed().as_secs_f32());
    let (bgra, w, h) = match (image, target) {
        (Some(i), _) => i,
        (None, Some(t)) => {
            let mut cap = match wgc::WindowCapture::new(t) {
                Ok(c) => c,
                Err(e) => {
                    eprintln!("取り込めません: {e}");
                    return 1;
                }
            };
            let Some(frame) = cap.latest() else {
                eprintln!("絵が届きません");
                return 1;
            };
            (frame.bgra.clone(), frame.w as usize, frame.h as usize)
        }
        (None, None) => return 1,
    };
    // 1 回目は温め
    let _ = det.detect(&bgra, w, h);
    match det.detect(&bgra, w, h) {
        Ok((lines, t)) => {
            let shown: Vec<_> = lines.iter().filter(|l| l.score >= k2::MIN_SCORE).collect();
            println!(
                "{w}x{h}: タイル {} 枚、NPU {:.1} ms、復号 {:.1} ms。行 {}（点数 ≥ {} は {}）",
                t.tiles,
                t.npu_ms,
                t.decode_ms,
                lines.len(),
                k2::MIN_SCORE,
                shown.len()
            );
            for l in shown {
                let q = l.quad_window;
                println!(
                    "  {:<8} {:.2}  ({:.0}, {:.0})-({:.0}, {:.0})  x {:.1} px  {:+.1}°{}",
                    l.script.name(),
                    l.score,
                    q[0][0],
                    q[0][1],
                    q[2][0],
                    q[2][1],
                    l.x_height_window,
                    l.angle_deg,
                    if l.stitched { "  つないだ" } else { "" }
                );
            }
            0
        }
        Err(e) => {
            eprintln!("K2 で見つけられません: {e}");
            1
        }
    }
}

fn uia_dump(part: &str) -> i32 {
    let Some(h) = picker::find_by_title(part) else {
        eprintln!("題名に「{part}」を含む窓が見つかりません");
        return 1;
    };
    let Some(frame) = geom::frame_bounds(h) else { return 1 };
    let uia = match uia::Uia::new() {
        Ok(u) => u,
        Err(e) => {
            eprintln!("UI Automation を使えません: {e}");
            return 1;
        }
    };
    match uia.scan(h, frame) {
        Ok(scan) => {
            println!("{} から {} 個（{:.0} ms）", picker::describe(h), scan.blocks.len(), scan.ms);
            if std::env::var_os("KASANE_DEBUG").is_some() {
                println!("  文書 {:?}", scan.documents);
                println!("  OCR から外す所 {:?}", scan.covered);
            }
            for b in &scan.blocks {
                let r = b.bounds();
                let font = b
                    .font
                    .as_ref()
                    .map(|f| format!(" {} {:.1}pt w{}", f.family, f.size_pt, f.weight))
                    .unwrap_or_default();
                println!(
                    "  {:<8} {:>5},{:<5} {:>4}x{:<4} {}行{}  {}",
                    b.role,
                    r.x,
                    r.y,
                    r.w,
                    r.h,
                    b.lines.len(),
                    font,
                    b.text
                );
                if std::env::var_os("KASANE_DEBUG").is_some() {
                    for l in &b.lines {
                        println!("             行 {},{} {}x{}", l.x, l.y, l.w, l.h);
                    }
                }
            }
            0
        }
        Err(e) => {
            eprintln!("読み取りに失敗しました: {e}");
            1
        }
    }
}

/// 既定の翻訳エンジン（操作パネルの設定も、起動のときの指定も無いとき）。
const DEFAULT_ENGINE: &str = "deepl";

/// 操作パネルとのやり取りを見る間隔（ms）。
const TICK_MS: u32 = 250;

struct App {
    overlays: Overlays,
    readers: pipeline::Readers,
    names: HashMap<isize, String>,
    translator: pipeline::Translator,
    tm: Arc<Mutex<tm::Tm>>,
    /// 最後に見た設定ファイルの更新時刻と、最後に実行したパネルの頼みごとの番号
    settings_seen: Option<std::time::SystemTime>,
    command_seen: Option<u64>,
    /// 切り替え中のエンジン（名前と、準備ができたら結果が届く口）
    switching: Option<(String, Receiver<Result<pipeline::EngineHandle, String>>)>,
    /// 最後のエンジンの切り替えの失敗
    engine_error: Option<String>,
    status_written: Option<(String, Instant)>,
}

/// `engine`: 起動のときに指定したエンジン（無ければ操作パネルの設定、それも無ければ DeepL）。
fn run_app(engine: Option<&str>) -> i32 {
    // 開発用: KASANE_NO_HOTKEY があればホットキーを登録しない（ほかの kasane が動いている間に、操作パネルとの
    // やり取りだけ試す）
    let hotkeys = std::env::var_os("KASANE_NO_HOTKEY").is_none();
    if hotkeys {
        unsafe {
            if let Err(e) = RegisterHotKey(None, HOTKEY_TOGGLE, MOD_CONTROL | MOD_ALT | MOD_NOREPEAT, u32::from(b'T')) {
                eprintln!("Ctrl+Alt+T を登録できません（ほかのアプリが使っているかもしれません）: {e}");
                return 1;
            }
            if let Err(e) = RegisterHotKey(None, HOTKEY_REFRESH, MOD_CONTROL | MOD_ALT | MOD_NOREPEAT, u32::from(b'R'))
            {
                eprintln!("Ctrl+Alt+R を登録できません（やり直しは使えません）: {e}");
            }
            if let Err(e) = RegisterHotKey(None, HOTKEY_MODE, MOD_CONTROL | MOD_ALT | MOD_NOREPEAT, u32::from(b'M')) {
                eprintln!("Ctrl+Alt+M を登録できません（見せ方の切り替えは操作パネルで）: {e}");
            }
        }
    }
    let settings_seen = panel::settings_mtime();
    panel::set_options(panel::load_options());
    let engine_name = engine.map(str::to_string).or_else(panel::engine).unwrap_or_else(|| DEFAULT_ENGINE.into());
    let translator = match pipeline::Translator::start(&engine_name) {
        Ok(t) => t,
        Err(e) => {
            eprintln!("翻訳エンジン {engine_name} を使えません: {e}");
            return 1;
        }
    };
    let tm = Arc::new(Mutex::new(tm::Tm::open()));
    println!(
        "kasane: 訳したい窓にカーソルを置いて Ctrl+Alt+T（もう一度で解除）、やり直しは Ctrl+Alt+R。翻訳は {}、翻訳メモリ {} 件。終了は Ctrl+C。",
        translator.engine(),
        tm.lock().map(|t| t.len()).unwrap_or(0)
    );
    let mut app = App {
        overlays: Overlays::new(),
        readers: pipeline::Readers::new(translator.clone(), tm.clone()),
        names: HashMap::new(),
        translator,
        tm,
        settings_seen,
        // 起動前に置かれていた頼みごとは実行しない
        command_seen: panel::command().map(|(id, _)| id),
        switching: None,
        engine_error: None,
        status_written: None,
    };
    app.write_status(true);
    // 訳している窓の上で右ボタンをダブルクリックしても、やり直し（Ctrl+Alt+R と同じ）
    let mut clicks = if hotkeys {
        clicks::RightDoubleClick::install()
            .inspect_err(|e| eprintln!("右のダブルクリックのやり直しは使えません: {e}"))
            .ok()
    } else {
        None
    };
    let mut msg = MSG::default();
    unsafe {
        SetTimer(None, 0, TICK_MS, None);
        while GetMessageW(&mut msg, None, 0, 0).as_bool() {
            match msg.message {
                WM_INPUT => {
                    if let Some(target) = clicks.as_mut().and_then(|c| c.on_input(msg.lParam, msg.time)) {
                        app.refresh_target(target);
                    }
                    DispatchMessageW(&msg);
                }
                WM_HOTKEY if msg.wParam.0 == HOTKEY_TOGGLE as usize => app.toggle_under_cursor(),
                WM_HOTKEY if msg.wParam.0 == HOTKEY_REFRESH as usize => app.refresh_under_cursor(),
                WM_HOTKEY if msg.wParam.0 == HOTKEY_MODE as usize => app.next_mode(),
                WM_APP_WAKE => app.report(),
                WM_TIMER if msg.hwnd.is_invalid() => app.tick(),
                _ => {
                    let _ = TranslateMessage(&msg);
                    DispatchMessageW(&msg);
                }
            }
        }
    }
    app.write_status(false);
    0
}

impl App {
    /// やり直し（右ボタンのダブルクリック）: その窓を訳していれば、その窓だけ。
    fn refresh_target(&mut self, target: isize) {
        if self.readers.targets().contains(&target) {
            println!("やり直します（右のダブルクリック）");
            self.readers.refresh(target);
        }
    }

    /// やり直し: カーソルの下の窓を訳していればその窓、そうでなければ訳しているすべての窓。
    fn refresh_under_cursor(&mut self) {
        let under = picker::window_under_cursor().map(|h| h.0 as isize);
        let targets = self.readers.targets();
        match under.filter(|h| targets.contains(h)) {
            Some(t) => self.readers.refresh(t),
            None => targets.into_iter().for_each(|t| self.readers.refresh(t)),
        }
    }

    fn toggle_under_cursor(&mut self) {
        let Some(target) = picker::window_under_cursor() else {
            println!("カーソルの下に窓がありません");
            return;
        };
        if self.overlays.is_on(target) {
            self.overlays.stop(target);
            return;
        }
        let name = picker::describe(target);
        if let Err(why) = picker::check(target) {
            println!("{name} には重ねられません: {why}");
            return;
        }
        self.names.insert(target.0 as isize, name);
        self.overlays.start(target);
        if let Some(feeder) = self.overlays.feeder(target) {
            self.readers.start(target, feeder);
        }
    }

    fn report(&mut self) {
        for e in self.overlays.drain() {
            let name = self.names.get(&e.target()).cloned().unwrap_or_default();
            match e {
                Event::Ready { ms, .. } => println!("{name} に重ねました（{ms:.0} ms）"),
                Event::Failed { target, reason } => {
                    println!("{name} に重ねられません: {reason}");
                    self.readers.stop(target);
                    self.names.remove(&target);
                }
                Event::Ended { target, reason } => {
                    println!("{name} から外しました（{reason}）");
                    self.readers.stop(target);
                    self.names.remove(&target);
                }
                Event::Pong { .. } | Event::Shown { .. } => {}
            }
        }
    }

    /// 操作パネルとのやり取り: 設定が変わったらエンジンを切り替え、頼みごとを実行し、状態を書く。
    fn tick(&mut self) {
        // 切り替え中のエンジンの準備ができたか
        if let Some((name, rx)) = &self.switching {
            match rx.try_recv() {
                Ok(Ok(handle)) => {
                    println!("翻訳を {} に切り替えました", handle.engine());
                    self.translator.replace(handle);
                    self.engine_error = None;
                    self.switching = None;
                    // 質の高いエンジンに替えたら、低いエンジンの訳を描き直す（翻訳メモリは段階で選ぶ）
                    self.refresh_all();
                }
                Ok(Err(e)) => {
                    println!("翻訳エンジン {name} を使えません: {e}");
                    self.engine_error = Some(format!("{name}: {e}"));
                    self.switching = None;
                }
                Err(TryRecvError::Empty) => {}
                Err(TryRecvError::Disconnected) => self.switching = None,
            }
        }
        let mtime = panel::settings_mtime();
        if mtime != self.settings_seen {
            // 表示の設定はすぐ当てはめる（文字の大きさ・吹き出しが変われば、出している訳をその場で描き直す）
            let (new, old) = (panel::load_options(), panel::options());
            if new != old {
                panel::set_options(new.clone());
                if new.scale != old.scale || new.fit != old.fit || new.style != old.style || new.shape != old.shape {
                    self.readers.restyle_all();
                }
                if new.mode != old.mode {
                    println!("見せ方: {}", new.mode.label());
                }
                if new.capture != old.capture {
                    self.overlays.set_excluded_all(!new.capture);
                    println!("録画・スクリーンショットに訳を{}", if new.capture { "写します" } else { "写しません" });
                }
            }
            // エンジンは、切り替えの途中でなければ切り替える
            if self.switching.is_none() {
                self.settings_seen = mtime;
                if let Some(name) = panel::engine().filter(|e| e != self.translator.engine()) {
                    self.switch_engine(name);
                }
            }
        }
        if let Some((id, cmd)) = panel::command() {
            if self.command_seen != Some(id) {
                self.command_seen = Some(id);
                match cmd.as_str() {
                    "refresh" => self.refresh_all(),
                    "clear_tm" => {
                        if let Ok(mut tm) = self.tm.lock() {
                            tm.clear();
                        }
                        println!("翻訳メモリを消しました");
                        self.refresh_all();
                    }
                    "quit" => unsafe { PostQuitMessage(0) },
                    other => println!("操作パネルからの知らない頼みごと: {other}"),
                }
            }
        }
        self.write_status(true);
    }

    /// 見せ方を次へ（Ctrl+Alt+M）。操作パネルで選んだ見せ方だけを順に回る。
    fn next_mode(&mut self) {
        let mut o = panel::options();
        let list: Vec<panel::Mode> =
            panel::Mode::ALL.into_iter().filter(|m| o.modes.is_empty() || o.modes.contains(m)).collect();
        let next = match list.iter().position(|m| *m == o.mode) {
            Some(i) => list[(i + 1) % list.len()],
            None => list[0],
        };
        o.mode = next;
        panel::set_options(o);
        panel::save_mode(next);
        self.settings_seen = panel::settings_mtime();
        println!("見せ方: {}", next.label());
    }

    fn refresh_all(&self) {
        for t in self.readers.targets() {
            self.readers.refresh(t);
        }
    }

    /// エンジンを裏で読み込み、準備ができたら差し替える（その間はいまのエンジンで訳し続ける）。
    fn switch_engine(&mut self, name: String) {
        println!("翻訳を {name} に切り替えます…");
        let (tx, rx) = mpsc::channel();
        let n = name.clone();
        let spawned = std::thread::Builder::new().name("kasane-switch".into()).spawn(move || {
            let _ = tx.send(pipeline::Translator::spawn(&n));
        });
        if spawned.is_ok() {
            self.switching = Some((name, rx));
        }
    }

    /// 状態を status.json に書く（変わったとき、変わらなくても 1 秒ごと: パネルは古ければ止まっているとみなす）。
    fn write_status(&mut self, running: bool) {
        let windows: Vec<&String> = self.names.values().collect();
        let state = match (&self.switching, &self.engine_error) {
            (Some(_), _) => "loading",
            (None, Some(_)) => "error",
            _ => "ready",
        };
        let body = serde_json::json!({
            "running": running,
            "pid": std::process::id(),
            "exe": std::env::current_exe().map(|p| p.display().to_string()).unwrap_or_default(),
            "engine": self.translator.engine(),
            "state": state,
            "loading": self.switching.as_ref().map(|(n, _)| n.clone()),
            "mode": panel::mode().name(),
            "message": self.engine_error.clone().unwrap_or_default(),
            "windows": windows,
            "tm": self.tm.lock().map(|t| t.len()).unwrap_or(0),
        });
        let key = body.to_string();
        let due = self.status_written.as_ref().is_none_or(|(k, t)| *k != key || t.elapsed() >= Duration::from_secs(1));
        if due || !running {
            let mut v = body;
            v["updated"] = serde_json::json!(panel::now());
            panel::write("status.json", &v);
            self.status_written = Some((key, Instant::now()));
        }
    }
}
