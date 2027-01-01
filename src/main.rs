//! kasane — 画面の英語に日本語訳を重ねて表示する（ライブ版の Google レンズ翻訳を目指す）。
//!
//! カーソルの下の窓で Ctrl+Alt+T を押すと、その窓の英語（UI Automation で読めるもの）を訳して、
//! 元の文字を消した上に和文を重ねる。訳は窓を追いかけ、ほかの窓がかぶさるとその裏に隠れ、
//! マウスを乗せると原文が見える。
//! `kasane selftest` は自前の窓だけで、その動きを自動で確かめる。

mod capture;
mod change;
mod clicks;
mod clip;
mod check;
mod config;
mod engine;
mod evalset;
mod follow_score;
mod geom;
mod gfx;
mod headless;
mod inline_color;
mod judge;
mod k2;
mod keys;
mod lag;
mod lang;
mod learn;
mod local;
#[allow(dead_code)] // 調査の試作を取り込んだもの。M1 で順に使い始める
mod look;
mod map;
mod marian;
mod mixed;
mod net;
mod npu_churn;
mod observe;
mod ocr;
mod overlay;
mod paint;
mod panel;
mod panel_path;
mod picker;
mod pipeline;
mod probe;
mod r1data;
mod replay;
mod rub;
mod screen_reader;
mod selftest;
mod snapshot;
mod spell;
mod stake;
mod stake_keep;
mod stake_bench;
mod stake_report;
mod stake_scroll;
mod stake_shadow;
mod stake_synth;
mod theme;
#[allow(dead_code)]
mod tl;
mod tm;
mod trace;
mod uia;
mod w1data;
mod wgc;

// 配布版にはビルド元の絶対パスを埋め込まず、評価結果の記録には組み立て時のコミットを使う。
const DIST_COMMIT: Option<&str> = option_env!("KASANE_DIST_COMMIT");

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

/// `kasane help`（`--help`・`-h` も）で出す使い方。知らないコマンドのときは標準エラーに出す。
/// コマンドを足したら、ここにも足す（`config`・`render` は自分の `--help` で細かい使い方を出す）。
const USAGE: &str = "\
使い方: kasane [コマンド]

よく使うもの:
  kasane                          常駐して、ホットキーで選んだ窓に訳を重ねる
  kasane --engine <名前>          エンジンを決めて常駐する（deepl・claude・sarashina・azure・local など。
                                  無ければ操作パネルの設定）
  kasane panel [--page <頁>]      操作パネルを開く（--godot で前の Godot のパネル）
  kasane config <list|get|set|unset|path>   設定を見る・変える（kasane config --help）
  kasane check                    この PC で動く用意ができているか（OCR・NPU・モデル・鍵・パネル）
  kasane translate <エンジン> <英文>...     エンジンで訳してみる（英文 1 つが 1 ブロック）
  kasane render <入力> <出力> [--engine 名前] [--settings JSON]   画像・動画を訳す（kasane render --help）
  kasane help                     この使い方を出す（--help・-h も同じ）

調べもの用:
  kasane eval <build|read|label|score>      実画面の物差しを作る・読む・札を付ける・測る
  kasane bench motion [--motion 方式] [--profile 形] [--runs N] [--json]   訳が窓に付いていく遅れを測る
  kasane bench replay <フォルダ> [...]       残したコマを流して読み方を測る
  kasane bench stakes <コマのフォルダ> [...] 杭の判定を測る
  kasane stakes report [記録...] [--app 名前]   杭の影の記録から杭の行を出す
  kasane probe <題名の一部> [--engine 名前] [--secs 15] [--out フォルダ] [--shot 秒]...   窓に重ねて動かし、決めた時刻の絵を残す
  kasane shot <題名の一部> <ファイル.bmp>    窓の絵を BMP に残す
  kasane clip [--fps 6] [--title 題名の一部]   Ctrl+Alt+J で、訳がおかしい所の前後を残す
  kasane clips [--port N] [--no-open]        残した物を見て札を付けるページを開く
  kasane judge                    残した物を、種類ごとの数と新しい順に出す
  kasane judge <画面.bmp>         訳を重ねた画面の絵を、審判の規則で見る
  kasane uia <題名の一部>         窓から UI Automation で読んだ文字を出す
  kasane k2 <題名の一部|BMP>      窓の絵から K2（NPU）で文字の行を見つけて出す
  kasane k2 bench [BMP] [--model ファイル] [--sessions 1,2] [--repeat N] [--all]   K2 の NPU の速さを測る

開発用:
  kasane selftest                 自前の窓で自動テスト
  kasane selftest-capture [出力フォルダ]     自前の窓で取り込みと除外を確かめる
  kasane selftest-target          試験に使う窓を出す
  kasane replay-target <フォルダ> [--fps 30] [--loops 1] [...]   残したコマを映す窓
  kasane w1 <t-2.bmp> <t-1.bmp> <t.bmp> [--dump 前置き]   3 枚の絵を W1（NPU）に流す
  kasane npu-churn [--secs 120] [--threads 4] [--size 1280x720]   NPU（K2・R1・W1）を短命のスレッドから流し続ける（落ちないかの試し）
  kasane r1data <一覧の txt> <出力フォルダ>  実画面から R1 の行の材料を集める
  kasane above <題名の一部>       その窓の手前に開いている、同じアプリの窓を出す
";

/// COM の MTA を、プロセスが終わるまで保つ（返しはしない）。読み手・K2・描き手のスレッドは MTA に入って使い、
/// 終わると抜ける。全部が抜けると MTA が畳まれ、WinRT の部品の DLL が外れるが、windows-rs は部品の作り手
/// （activation factory）を static に覚えたままなので、次に窓に重ねたとき、外れた部品を呼んで落ちた（2026-11-15〜18 の
/// 4 回: FactoryCache の Direct3D11CaptureFramePool・Language、GraphicsCapture.dll_unloaded）
extern "C" fn keep_com() {
    let _ = unsafe { windows::Win32::System::Com::CoIncrementMTAUsage() };
}

/// 試験のプログラムは `main` を通らないので、始まる前に同じことをする（C の実行時の初期化の表に載せる）。無いと、綴りの
/// 確かめなど COM を使う試験のスレッドが終わるたびに MTA が畳まれ、ほかの試験が途中で落ちた（2026-12-24）
#[cfg(test)]
#[used]
#[link_section = ".CRT$XCU"]
static KEEP_COM_IN_TESTS: extern "C" fn() = keep_com;

fn main() {
    // ポータブル版: データの置き場所（exe の隣の data）を子のプロセス（操作パネル・llama-server）にも伝える
    if std::env::var_os("KASANE_HOME").is_none() {
        if let Some(data) = panel::portable_data() {
            let _ = std::fs::create_dir_all(&data);
            std::env::set_var("KASANE_HOME", &data);
        }
    }
    unsafe {
        // 座標はすべて物理ピクセルで扱う（WGC・DWM と揃える）
        let _ = SetProcessDpiAwarenessContext(DPI_AWARENESS_CONTEXT_PER_MONITOR_AWARE_V2);
    }
    keep_com();
    let args: Vec<String> = std::env::args().skip(1).collect();
    if args.first().is_some_and(|a| matches!(a.as_str(), "help" | "--help" | "-h")) {
        print!("{USAGE}");
        std::process::exit(0);
    }
    if args.first().is_some_and(|a| a == "render") {
        std::process::exit(headless::run(&args[1..]));
    }
    // NPU を動かす子のプロセス（k2/host.rs。kasane が自分で立てる）
    if args.first().is_some_and(|a| a == "npu-host") {
        std::process::exit(k2::host::serve(&args[1..]));
    }
    if let Err(e) = overlay::register_class() {
        eprintln!("オーバーレイの窓のクラスを登録できません: {e}");
        std::process::exit(1);
    }
    let code = match args.first().map(String::as_str) {
        None => run_app(None),
        Some("--engine") if args.len() == 2 => run_app(Some(&args[1])),
        Some("selftest") => selftest::run(),
        Some("selftest-capture") => selftest::capture_check::run(&args[1..]),
        Some("selftest-target") => selftest::target(),
        Some("bench") if args.get(1).is_some_and(|a| a == "motion") => selftest::motion_bench(&args[2..]),
        Some("bench") if args.get(1).is_some_and(|a| a == "replay") => replay::bench(&args[2..]),
        Some("bench") if args.get(1).is_some_and(|a| a == "stakes") => stake_bench::run(&args[2..]),
        Some("stakes") if args.get(1).is_some_and(|a| a == "report") => stake_report::run(&args[2..]),
        Some("replay-target") => replay::target(&args[1..]),
        Some("eval") => evalset::run(&args[1..]),
        Some("r1data") => r1data::run(&args[1..]),
        Some("probe") => probe::run(&args[1..]),
        // この PC で動く用意ができているか（OCR・NPU・モデル・鍵・パネル）。配った PC で流してもらう
        Some("check") => check::run(),
        // 開発用: 題名で選んだ窓の手前に開いている、同じアプリの窓（設定 follow で自動で重ねる物）
        Some("above") if args.len() == 2 => match picker::find_by_title(&args[1]) {
            Some(t) => {
                let found = picker::windows_above(t);
                println!("{} の手前の同じアプリの窓 {}", picker::describe(t), found.len());
                for h in found {
                    println!("  {}  {:?}", picker::describe(h), geom::frame_bounds(h));
                }
                0
            }
            None => 1,
        },
        Some("shot") => probe::shot(&args[1..]),
        Some("panel") => open_panel(&args[1..]),
        Some("config") => config::run(&args[1..]),
        Some("uia") if args.len() == 2 => uia_dump(&args[1]),
        Some("judge") if args.len() == 2 => judge_file(&args[1]),
        Some("w1") => w1_file(&args[1..]),
        Some("npu-churn") => npu_churn::run(&args[1..]),
        Some("clip") => clip::run(&args[1..]),
        Some("clips") => clip::serve(&args[1..]),
        Some("judge") => judge::report(),
        Some("k2") if args.get(1).is_some_and(|a| a == "bench") => k2_bench(&args[2..]),
        Some("k2") if args.len() == 2 => k2_dump(&args[1]),
        Some("translate") if args.len() >= 3 => translate_cli(&args[1], &args[2..]),
        Some(_) => {
            eprintln!("分からない指定です: kasane {}\n", args.join(" "));
            eprint!("{USAGE}");
            2
        }
    };
    trace::flush();
    std::process::exit(code);
}

/// 操作パネルを開いて、待たずに戻る（`kasane panel [--page engine] [--godot]`）。
/// WinUI のパネル（`panel-winui/`）の exe を探して開く。探す順: 環境変数 `KASANE_PANEL` が exe を指していればそれ、
/// いまの exe のフォルダーから親へ探した `panel-winui` の Release、Debug、ビルド元の同じ場所。
/// どれも無ければビルドの仕方を出して、前の Godot のパネルを
/// 開く。`--godot` か、`KASANE_PANEL` が Godot のプロジェクト（project.godot のあるフォルダー）なら Godot のパネル。
/// ほかの引数（`--page engine` など）は WinUI のパネルにそのまま渡す。
fn open_panel(args: &[String]) -> i32 {
    use std::os::windows::process::CommandExt;
    use std::path::{Path, PathBuf};
    const CREATE_NO_WINDOW: u32 = 0x0800_0000;
    let executable = std::env::current_exe().ok();
    let roots = panel_path::app_roots(executable.as_deref());
    let env = std::env::var("KASANE_PANEL").ok().filter(|v| !v.is_empty());
    let godot_dir = env
        .as_deref()
        .filter(|v| Path::new(v).join("project.godot").is_file())
        .map(str::to_string)
        .unwrap_or_else(|| {
            roots
                .iter()
                .map(|root| root.join("panel"))
                .find(|dir| dir.join("project.godot").is_file())
                .unwrap_or_else(|| roots.last().cloned().unwrap_or_default().join("panel"))
                .to_string_lossy()
                .into_owned()
        });
    let open_godot = |why: Option<&str>| -> i32 {
        if let Some(why) = why {
            eprintln!("{why}");
        }
        match std::process::Command::new("cmd")
            .args(["/c", "godot", "--path", &godot_dir])
            .creation_flags(CREATE_NO_WINDOW)
            .stdout(std::process::Stdio::null())
            .stderr(std::process::Stdio::null())
            .spawn()
        {
            Ok(_) => 0,
            Err(e) => {
                eprintln!("操作パネルを開けません（{godot_dir}）: {e}");
                1
            }
        }
    };
    let godot = args.iter().any(|a| a == "--godot")
        || env.as_deref().is_some_and(|v| Path::new(v).join("project.godot").is_file());
    if godot {
        return open_godot(None);
    }
    let exe = env
        .as_deref()
        .filter(|v| v.to_ascii_lowercase().ends_with(".exe"))
        .map(PathBuf::from)
        .filter(|p| p.is_file())
        .or_else(|| panel_path::winui(&roots));
    let Some(exe) = exe else {
        return open_godot(Some(
            "WinUI の操作パネルがビルドされていません。前の Godot のパネルを開きます。\n\
             ビルド: dotnet build panel-winui -c Release -p:Platform=x64",
        ));
    };
    let pass: Vec<&String> = args.iter().filter(|a| *a != "--godot").collect();
    match std::process::Command::new(&exe).args(pass).spawn() {
        Ok(_) => 0,
        Err(e) => open_godot(Some(&format!("WinUI の操作パネルを開けません（{}）: {e}", exe.display()))),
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
    // 元の言語は環境変数 KASANE_SOURCE_LANG（ko・zh-Hans・zh-Hant。無ければ英語）
    let source = std::env::var("KASANE_SOURCE_LANG").ok().and_then(|v| lang::Source::parse(&v)).unwrap_or_default();
    let req = engine::Request {
        process: "kasane.exe".into(),
        title: "kasane translate".into(),
        kind: "desktop",
        context: true,
        source,
        terms: Vec::new(),
        again: 0,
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
fn read_bmp(path: impl AsRef<std::path::Path>) -> Option<(Vec<u8>, usize, usize)> {
    let b = std::fs::read(path).ok()?;
    if b.len() < 54 || &b[..2] != b"BM" {
        return None;
    }
    let u32at = |i: usize| u32::from_le_bytes([b[i], b[i + 1], b[i + 2], b[i + 3]]);
    let (offset, w, h, bpp) =
        (u32at(10) as usize, u32at(18) as i32, u32at(22) as i32, u16::from_le_bytes([b[28], b[29]]));
    let header = u32at(14) as usize;
    if header < 40 || offset < header.checked_add(14)? || w <= 0 || h == 0 || &b[26..28] != [1, 0]
        || !matches!((bpp, u32at(30)), (24 | 32, 0) | (32, 3))
    {
        return None;
    }
    let (w, top_down, h) = (w as usize, h < 0, h.unsigned_abs() as usize);
    let bytes = bpp as usize / 8;
    let stride = w.checked_mul(bytes)?.div_ceil(4).checked_mul(4)?;
    if offset.checked_add(stride.checked_mul(h)?)? > b.len() {
        return None;
    }
    let mut out = vec![255u8; w.checked_mul(h)?.checked_mul(4)?];
    for y in 0..h {
        let src = offset + stride * if top_down { y } else { h - 1 - y };
        for x in 0..w {
            out[(y * w + x) * 4..(y * w + x) * 4 + 3].copy_from_slice(b.get(src + x * bytes..src + x * bytes + 3)?);
        }
    }
    Some((out, w, h))
}

/// K2 の NPU の速さを測る（開発用）。モデルごとに、同じタイルを繰り返し流し、1 回の時間と、いくつかのセッションを
/// 同時に流したときの量（タイル/秒）を出す。
/// `kasane k2 bench [BMP] [--model ファイル] [--sessions 1,2,4] [--repeat 200] [--all]`
/// （`--model` が無ければ置いてある全部の大きさ。`--all` は出力を 5 つとも読む。標準は `text` だけ）
fn k2_bench(args: &[String]) -> i32 {
    let (mut sessions, mut repeat, mut all, mut bmp, mut models) = (vec![1usize, 2], 200usize, false, None, Vec::new());
    let mut it = args.iter();
    while let Some(a) = it.next() {
        match a.as_str() {
            "--sessions" => {
                sessions = it.next().map(|v| v.split(',').filter_map(|n| n.parse().ok()).collect()).unwrap_or_default()
            }
            "--repeat" => repeat = it.next().and_then(|v| v.parse().ok()).unwrap_or(repeat),
            "--model" => models.extend(it.next().map(std::path::PathBuf::from)),
            "--all" => all = true,
            path => bmp = Some(path.to_string()),
        }
    }
    if models.is_empty() {
        models = k2::model_paths();
    }
    let _ =
        unsafe { windows::Win32::System::Com::CoInitializeEx(None, windows::Win32::System::Com::COINIT_MULTITHREADED) };
    let npu = match k2::npu::Npu::open(&models) {
        Ok(n) => n,
        Err(e) => {
            eprintln!("K2 を開けません: {e}");
            return 1;
        }
    };
    println!("K2: {}", npu.about);
    let picture = match bmp.as_deref().map(read_bmp) {
        Some(Some(p)) => Some(p),
        Some(None) => {
            eprintln!("BMP を読めません");
            return 1;
        }
        None => None,
    };
    for (i, m) in npu.models().iter().enumerate() {
        let s = m.shape;
        let outputs: Vec<&str> =
            if all && m.is_trunk() { vec!["text", "widget", "misc", "feat8", "scene"] } else { vec![m.output()] };
        // 入力: BMP の左上のタイル（無ければ灰色の縞。NPU の時間は絵の中身にほぼよらない）
        let mut f32s = vec![0.0f32; s.c * s.w * s.h];
        let mut u8s = vec![0u8; s.c * s.w * s.h];
        match &picture {
            Some((px, w, h)) if s.u8 => k2::tile_input_u8(px, *w, *h, 0, 0, s, &mut u8s),
            Some((px, w, h)) => k2::tile_input(px, *w, *h, 0, 0, s, &mut f32s),
            None => {
                f32s.iter_mut().enumerate().for_each(|(i, v)| *v = ((i / 7) % 13) as f32 / 13.0);
                u8s.iter_mut().enumerate().for_each(|(i, v)| *v = ((i / 7) % 13 * 19) as u8);
            }
        }
        println!("{}（{}x{}{}）", m.name, s.w, s.h, if s.u8 { "、uint8" } else { "" });
        for &n in &sessions {
            let mut ss = match (0..n).map(|_| npu.session(i)).collect::<Result<Vec<_>, _>>() {
                Ok(s) => s,
                Err(e) => {
                    eprintln!("  セッション {n}: 作れません: {e}");
                    continue;
                }
            };
            let run = |s: &mut k2::npu::Session, f: &mut Vec<f32>, b: &mut Vec<u8>| {
                let input = if s.shape().u8 { k2::npu::Input::U8(b) } else { k2::npu::Input::F32(f) };
                let t = std::time::Instant::now();
                let _ = s.run(input, &outputs);
                t.elapsed().as_secs_f32() * 1000.0
            };
            for s in &mut ss {
                for _ in 0..3 {
                    run(s, &mut f32s.clone(), &mut u8s.clone());
                }
            }
            let started = std::time::Instant::now();
            let times: Vec<f32> = std::thread::scope(|scope| {
                let handles: Vec<_> = ss
                    .iter_mut()
                    .map(|s| {
                        let (mut f, mut b, run) = (f32s.clone(), u8s.clone(), &run);
                        scope.spawn(move || (0..repeat).map(|_| run(s, &mut f, &mut b)).collect::<Vec<f32>>())
                    })
                    .collect();
                handles.into_iter().flat_map(|h| h.join().unwrap_or_default()).collect()
            });
            let wall = started.elapsed().as_secs_f32();
            let mut sorted = times.clone();
            sorted.sort_by(f32::total_cmp);
            let at = |q: f32| sorted[((sorted.len() - 1) as f32 * q) as usize];
            let per_s = sorted.len() as f32 / wall;
            // 640x352 の 1 枚ぶんの面積あたりの時間（大きさの違うモデルを比べるため）
            let unit = (s.w * s.h) as f32 / (640.0 * 352.0);
            println!(
                "  セッション {n}: 1 回 中央値 {:.2} ms・90% 点 {:.2} ms・最小 {:.2} ms。全体で {per_s:.0} タイル/秒\
                 （640x352 の 1 枚ぶんあたり {:.2} ms）",
                at(0.5),
                at(0.9),
                at(0.0),
                1000.0 / per_s / unit
            );
        }
    }
    0
}

/// 続いた 3 フレームの BMP を W1（NPU）に流し、字の塊と背景を出す（開発用。watcher.rs の確かめ）。
/// `kasane w1 t-2.bmp t-1.bmp t.bmp [--dump 前置き]`（`--dump` で入力 `.u8` と出力 `.f32` を書く。Python と比べる用）
fn w1_file(args: &[String]) -> i32 {
    let (mut paths, mut dump) = (Vec::new(), None);
    let mut it = args.iter();
    while let Some(a) = it.next() {
        match a.as_str() {
            "--dump" => dump = it.next().cloned(),
            p => paths.push(p.to_string()),
        }
    }
    let Some(frames) = paths.iter().map(|p| read_bmp(p)).collect::<Option<Vec<_>>>().filter(|f| f.len() == 3) else {
        eprintln!("使い方: kasane w1 t-2.bmp t-1.bmp t.bmp [--dump 前置き]（同じ大きさの BMP 3 つ）");
        return 1;
    };
    let (w, h) = (frames[0].1, frames[0].2);
    if frames.iter().any(|f| (f.1, f.2) != (w, h)) {
        eprintln!("3 つの BMP の大きさが違います");
        return 1;
    }
    let _ =
        unsafe { windows::Win32::System::Com::CoInitializeEx(None, windows::Win32::System::Com::COINIT_MULTITHREADED) };
    let mut det = match k2::Detector::open() {
        Ok(d) if d.can_watch() => d,
        Ok(_) => {
            eprintln!(r"W1 がありません（%USERPROFILE%\.kasane\k2\w1_int8_u8.onnx）");
            return 1;
        }
        Err(e) => {
            eprintln!("K2 を開けません: {e}");
            return 1;
        }
    };
    let fit = k2::watcher::Fit::of(w, h);
    let t = std::time::Instant::now();
    let small: Vec<Vec<u8>> = frames.iter().map(|(px, _, _)| k2::watcher::shrink(px, w, h, fit)).collect();
    let shrink_ms = t.elapsed().as_secs_f32() * 1000.0 / 3.0;
    let mut input = k2::watcher::input([&small[0], &small[1], &small[2]]);
    let _ = det.watch(&mut input.clone());
    let t = std::time::Instant::now();
    let out = match det.watch(&mut input) {
        Ok(o) => o,
        Err(e) => {
            eprintln!("W1 で見られません: {e}");
            return 1;
        }
    };
    let run_ms = t.elapsed().as_secs_f32() * 1000.0;
    let got = k2::watcher::decode(&out.data, (fit.cw, fit.ch), fit.scale);
    println!(
        "{w}x{h} → {}x{}（倍率 {:.2}）。縮小 1 枚 {shrink_ms:.1} ms、W1 {run_ms:.2} ms。字の塊 {}",
        fit.cw,
        fit.ch,
        fit.scale,
        got.regions.len()
    );
    for r in &got.regions {
        let b = r.bbox;
        let flow = r.flow.map_or(String::new(), |f| format!("  ずれ ({:+.1}, {:+.1})", f[0], f[1]));
        println!(
            "  {:<10} ({:.0}, {:.0})-({:.0}, {:.0}) 升 {}{flow}{}",
            r.kind.name(),
            b[0],
            b[1],
            b[2],
            b[3],
            r.cells,
            if r.onset { "  動き出し" } else { "" }
        );
    }
    let bg = &got.background;
    println!(
        "背景: 升 {}、変わった {}、動いた {}{}、アニメ {}",
        bg.cells,
        bg.changed_cells,
        bg.moving_cells,
        bg.flow.map_or(String::new(), |f| format!("（ずれ {:+.1}, {:+.1}）", f[0], f[1])),
        bg.animated_cells
    );
    if let Some(p) = dump {
        let floats: Vec<u8> = out.data.iter().flat_map(|v| v.to_le_bytes()).collect();
        if std::fs::write(format!("{p}.u8"), &input).and_then(|_| std::fs::write(format!("{p}.f32"), floats)).is_err() {
            eprintln!("書けません: {p}");
            return 1;
        }
        println!("書いた: {p}.u8（入力 [9, 192, 320]）・{p}.f32（出力 [11, 24, 40]）。content {}x{}", fit.cw, fit.ch);
    }
    0
}

/// 訳を重ねた画面の BMP（スクリーンショット）を、審判の規則で見る（開発用。judge.rs の確かめ）。訳を描いた所は分からないので、
/// K2 が見た日本語の行を「描いた訳」とみなす。
fn judge_file(path: &str) -> i32 {
    let Some((bgra, w, h)) = read_bmp(path) else {
        eprintln!("BMP を読めません: {path}");
        return 1;
    };
    let _ =
        unsafe { windows::Win32::System::Com::CoInitializeEx(None, windows::Win32::System::Com::COINIT_MULTITHREADED) };
    let mut det = match k2::Detector::open() {
        Ok(d) => d,
        Err(e) => {
            eprintln!("K2 を開けません: {e}");
            return 1;
        }
    };
    let (lines, _) = match det.detect(&bgra, w, h) {
        Ok(r) => r,
        Err(e) => {
            eprintln!("K2 で見つけられません: {e}");
            return 1;
        }
    };
    let ask: Vec<k2::ReadLine> = lines.iter().map(k2::ReadLine::of).collect();
    let seen: Vec<judge::Seen> = lines
        .iter()
        .map(|l| {
            let xs = l.quad_window.map(|p| p[0]);
            let ys = l.quad_window.map(|p| p[1]);
            let (x0, x1) = (xs.iter().copied().fold(f32::MAX, f32::min), xs.iter().copied().fold(f32::MIN, f32::max));
            let (y0, y1) = (ys.iter().copied().fold(f32::MAX, f32::min), ys.iter().copied().fold(f32::MIN, f32::max));
            let rect =
                geom::Rect { x: x0 as i32, y: y0 as i32, w: (x1 - x0).ceil() as i32, h: (y1 - y0).ceil() as i32 };
            judge::Seen { rect, script: l.script, score: l.score }
        })
        .collect();
    let shown: Vec<judge::Shown> = seen
        .iter()
        .enumerate()
        .filter(|(_, l)| l.script == k2::decode::Script::Japanese && l.score >= k2::MIN_SCORE)
        .map(|(i, l)| judge::Shown {
            id: i as u64,
            region: geom::expand(l.rect, 4),
            english: false,
            age: std::time::Duration::from_secs(3),
        })
        .collect();
    let mut found = judge::check(&shown, &seen);
    let not_english =
        judge::confirm_english(&mut found, &ask, |a| if det.can_read() { det.read(&bgra, w, h, a).ok() } else { None });
    println!(
        "{w}x{h}: K2 の行 {}（日本語 {} を訳とみなす）。見つけた物 {}（R1 で英語と読めず落とした物 {not_english}）",
        seen.len(),
        shown.len(),
        found.len()
    );
    for f in &found {
        let r = f.rect;
        println!("  {} ({}, {}) {}x{}", f.kind.name(), r.x, r.y, r.w, r.h);
    }
    0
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
            for l in &shown {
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
            // R1 で読む（ベースラインと x 高さも出す。rec_read.py と比べる用）
            if det.can_read() {
                let ask: Vec<k2::ReadLine> = shown.iter().map(|l| k2::ReadLine::of(l)).collect();
                let started = std::time::Instant::now();
                match det.read(&bgra, w, h, &ask) {
                    Ok(rs) => {
                        let runs: usize = rs.iter().map(|r| r.runs).sum();
                        let ms = started.elapsed().as_secs_f32() * 1000.0;
                        let t = std::time::Instant::now();
                        for a in &ask {
                            let (c, cw) = k2::reader::rectify(&bgra, w, h, a.baseline, a.x_height);
                            std::hint::black_box(k2::reader::inputs(&c, cw));
                        }
                        let cut = t.elapsed().as_secs_f32() * 1000.0;
                        println!("R1 で読む: {} 行、R1 {runs} 回、{ms:.1} ms（うち切り出し {cut:.1} ms）", rs.len());
                        for (a, r) in ask.iter().zip(&rs) {
                            let b = a.baseline;
                            println!(
                                "  b {:.1},{:.1},{:.1},{:.1} x {:.2}  {:.2}  {}  (平均 {:.2})",
                                b[0][0],
                                b[0][1],
                                b[1][0],
                                b[1][1],
                                a.x_height,
                                r.min_conf(),
                                r.text,
                                r.mean_conf()
                            );
                        }
                    }
                    Err(e) => eprintln!("R1 で読めません: {e}"),
                }
            }
            // 本体と同じく、窓全体を OCR で読み、読み落としを K2 で拾って読み直す
            let read = match ocr::Ocr::new().and_then(|e| Ok((e.read_words(&bgra, w as u32, h as u32)?, e))) {
                Ok(r) => r,
                Err(e) => {
                    eprintln!("OCR で読めません: {e}");
                    return 1;
                }
            };
            let ((read, words), engine) = read;
            // 本体と同じ共有の検出器で（ONNX Runtime の環境はプロセスに 1 つなので、上の物を閉じてから）
            drop(det);
            k2::start();
            let area = geom::Rect { x: 0, y: 0, w: w as i32, h: h as i32 };
            let started = std::time::Instant::now();
            while started.elapsed().as_secs() < 60 {
                let mut memo = pipeline::ReadMemo::default();
                if let Some(r) = pipeline::k2_reread(&engine, &bgra, area, &read, &words, &mut memo) {
                    // 突き合わせ（設計 wave3 §1）で直した行と語。前の読みと比べて見せる
                    let (read, words) = match r.revised.clone() {
                        Some((l, w)) => {
                            for ((before, after), ws) in read.iter().zip(&l).zip(&w) {
                                let marks: Vec<String> = ws
                                    .iter()
                                    .map(|w| format!("{}{}", w.text, if w.sure { "✓" } else { "?" }))
                                    .collect();
                                if before.text != after.text {
                                    println!(
                                        "  突き合わせ: 「{}」→「{}」  {}",
                                        before.text,
                                        after.text,
                                        marks.join(" ")
                                    );
                                } else {
                                    println!("  突き合わせ: 「{}」  {}", after.text, marks.join(" "));
                                }
                            }
                            (l.into_iter().filter(|l| !l.text.is_empty()).collect::<Vec<_>>(), w)
                        }
                        None => (read.clone(), words.clone()),
                    };
                    let show = |mark: &str, l: &ocr::Line| {
                        println!("  {mark} ({}, {}) {}x{}  {}", l.rect.x, l.rect.y, l.rect.w, l.rect.h, l.text)
                    };
                    read.iter().for_each(|l| show("OCR", l));
                    println!("OCR {} 行。K2 で読み直し: {}", read.len(), r.detail);
                    r.extra.iter().for_each(|l| show("+", l));
                    // 数の突き合わせ（設計 wave3 §2）: OCR と R1 の数字の並びと、確か・不確か
                    for c in &r.numbers {
                        let r1 = c.r1.as_ref().map_or("-".to_string(), |x| {
                            let digits: Vec<String> = x
                                .text
                                .chars()
                                .zip(&x.conf)
                                .filter(|(ch, _)| ch.is_ascii_digit())
                                .map(|(ch, p)| format!("{ch}:{p:.2}"))
                                .collect();
                            format!("{}（最小 {:.2}、数字 {}）", x.text, x.min_conf(), digits.join(" "))
                        });
                        println!(
                            "  数 {:?}  ({}, {}) {}x{}  OCR「{}」{:?}  R1「{r1}」",
                            c.verdict,
                            c.line.x,
                            c.line.y,
                            c.line.w,
                            c.line.h,
                            c.ocr,
                            tl::jastyle::digit_runs(&c.ocr)
                        );
                    }
                    // 位置合わせを見る（KASANE_ALIGN_DEBUG）: 数の行の R1 の字の x と、OCR の語の箱
                    if std::env::var_os("KASANE_ALIGN_DEBUG").is_some() {
                        for c in &r.numbers {
                            let Some(x) = &c.r1 else { continue };
                            let chars: Vec<String> =
                                x.text.chars().zip(&x.xs).map(|(ch, x)| format!("{ch}@{x:.0}")).collect();
                            println!("    R1 {}", chars.join(" "));
                            for w in words.iter().flatten().filter(|w| overlaps_y(w.rect, c.line)) {
                                println!("    OCR {} [{}, {})", w.text, w.rect.x, w.rect.x + w.rect.w);
                            }
                        }
                    }
                    if r.r1_down {
                        println!("  数: R1 で読めなかった回（数を含む短い札は、この回は訳を頼まない）");
                    }
                    // 本体の読み取りと同じ順に: 日本語の所・字の無い所を捨て、切れ端をつなぎ、段落にまとめる
                    let mut kept = Vec::new();
                    for l in read.into_iter().chain(r.extra.clone()) {
                        if pipeline::on_japanese(&r.seen, l.rect) && !pipeline::clearly_english(&l.text) {
                            show("- 日本語の所", &l);
                        } else if r.support.as_deref().is_some_and(|s| pipeline::without_text(s, &l)) {
                            show("- 字の無い所", &l);
                        } else {
                            kept.push(l);
                        }
                    }
                    // 本体と同じく、コード（1 行ずつと、コードの枠のまとまり）は訳さない
                    let code = ocr::code_blocks(&kept, &[]);
                    let mut plain = Vec::new();
                    for (l, c) in kept.into_iter().zip(code) {
                        if c || ocr::looks_like_code(&l.text) {
                            show("- コード", &l);
                        } else {
                            plain.push(l);
                        }
                    }
                    let kept = plain;
                    // 比べる: K2 を使わず、画素の隙間だけでつないだら
                    let (_, alone) = pipeline::join_by_pixels(kept.clone(), &bgra, area);
                    let apart = |a: &ocr::Line, b: &ocr::Line| pipeline::faces_apart(&bgra, area, a, b);
                    let (kept, a) = pipeline::join_on_k2_lines(kept, &r.seen, &apart);
                    let (kept, p) = pipeline::join_by_pixels(kept, &bgra, area);
                    let (kept, b) = ocr::join_row_continuations(kept, &apart);
                    let before = kept.clone();
                    let (kept, layered) = pipeline::drop_hidden_layers(kept, &bgra, area);
                    println!("重なった下の層・二重の読みとして捨てた行 {layered}");
                    for l in before.iter().filter(|l| !kept.iter().any(|k| k.rect == l.rect && k.text == l.text)) {
                        show("- 下の層・二重", l);
                    }
                    println!(
                        "つないだ切れ端 {}（K2 の行 {a}、画素の隙間 {p}、小文字の続き {b}。画素の隙間だけなら {alone}）。段落:",
                        a + p + b
                    );
                    let groups = ocr::group(&kept);
                    for g in &groups {
                        println!("  ¶ {}", ocr::join(g));
                    }
                    // 数を確かめた結果を当てた段落（本体の `apply_ocr` と同じ。数の語を外した札・訳さない文・待つ札）
                    let blocks: Vec<uia::UiaBlock> = groups
                        .iter()
                        .filter(|g| !ocr::value_only(&ocr::join(g)) && !ocr::key_names(&ocr::join(g)))
                        .map(|g| uia::UiaBlock {
                            role: "line",
                            text: ocr::join(g),
                            lines: g.iter().map(|l| l.rect).collect(),
                            font: None,
                            fg: None,
                            bg: None,
                            ocr: true,
                            clip: None,
                            guard: Vec::new(),
                            words: Vec::new(),
                            inline_color: None,
                            hints: Vec::new(),
                        })
                        .collect();
                    let flat: Vec<ocr::Word> = words
                        .iter()
                        .flatten()
                        .cloned()
                        .chain(r.extra.iter().map(|l| ocr::Word { text: l.text.clone(), rect: l.rect, sure: false }))
                        .collect();
                    let (blocks, plan) = pipeline::guard_numbers(blocks, &flat, &r.numbers, r.r1_down);
                    println!(
                        "数を確かめたあと: 数の語を外した札 {}、訳さない文 {}、この回は待つ札 {}。訳す段落:",
                        plan.trimmed,
                        plan.skipped.len(),
                        plan.held.len()
                    );
                    for b in &blocks {
                        let l = b.bounds();
                        let guard: Vec<String> =
                            b.guard.iter().map(|g| format!("({}, {}) {}x{}", g.x, g.y, g.w, g.h)).collect();
                        println!("  ¶ ({}, {}) {}x{}  {}  守る箱 [{}]", l.x, l.y, l.w, l.h, b.text, guard.join(", "));
                    }
                    break;
                }
                std::thread::sleep(std::time::Duration::from_millis(200));
            }
            0
        }
        Err(e) => {
            eprintln!("K2 で見つけられません: {e}");
            1
        }
    }
}

fn overlaps_y(a: geom::Rect, b: geom::Rect) -> bool {
    (a.y + a.h).min(b.y + b.h) - a.y.max(b.y) > a.h.min(b.h) / 2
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
    // 設定 protect_inputs の問い合わせ（入力欄とパスワード欄の場所だけ）。1 回目と、同じ窓へ繰り返したときの速さ
    let mut took = Vec::new();
    let mut inputs = 0;
    for _ in 0..5 {
        let started = std::time::Instant::now();
        match uia.inputs(h, frame) {
            Ok(found) => inputs = found.len(),
            Err(e) => {
                println!("入力欄の問い合わせに失敗: {e}");
                break;
            }
        }
        took.push(started.elapsed().as_secs_f64() * 1000.0);
    }
    if let Some(first) = took.first() {
        let mut again = took[1..].to_vec();
        again.sort_by(f64::total_cmp);
        let median = again.get(again.len() / 2).copied().unwrap_or(*first);
        println!("入力欄とパスワード欄 {inputs} 個（1 回目 {first:.1} ms、繰り返し {median:.1} ms）");
    }
    match uia.scan(h, frame) {
        Ok(scan) => {
            println!("{} から {} 個（{:.0} ms）", picker::describe(h), scan.blocks.len(), scan.ms);
            if std::env::var_os("KASANE_DEBUG").is_some() {
                println!("  文書 {:?}", scan.documents);
                println!("  OCR から外す所 {:?}", scan.covered);
                println!("  入力欄 {:?}", scan.masked);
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

/// 設定にエンジンが無いとき（初めて起動した PC）: DeepL の鍵があれば deepl、無くて local-light のモデルがあれば
/// local-light（鍵なしで訳せる。配る形に同梱する）、どちらも無ければ deepl（使えない理由を操作パネルに出し、訳さずに
/// 動き続ける）。
fn first_engine() -> String {
    if keys::get("DEEPL_API_KEY").is_some() {
        DEFAULT_ENGINE.into()
    } else if local::light_ready() {
        "local-light".into()
    } else {
        DEFAULT_ENGINE.into()
    }
}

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
    /// 自動で重ねた、上に開いた窓（設定 `follow`）と、その下の訳している窓
    auto: HashMap<isize, isize>,
    /// 前の見張りで見つけた、上に開いた窓（2 回続けて見えた窓だけに重ねる: 一瞬で消える窓に次々と重ねない）
    above_seen: Vec<isize>,
    /// 重ねている見本の窓（操作パネルが出す英文の窓。panel::preview）と、パネルがそれを出した番号
    preview: Option<(isize, u64)>,
    /// 見本の窓として信じなかった窓と番号（同じ物を毎回知らせない）
    preview_refused: Option<(isize, u64)>,
    /// なぞった所だけ訳している窓（設定 `rub`）と、最後になぞった時刻
    rubbed: HashMap<isize, Instant>,
}

/// `engine`: 起動のときに指定したエンジン（無ければ操作パネルの設定、それも無ければ DeepL）。
fn run_app(engine: Option<&str>) -> i32 {
    // 開発用: KASANE_NO_HOTKEY があればホットキーを登録しない（ほかの kasane が動いている間に、操作パネルとの
    // やり取りだけ試す）
    let hotkeys = std::env::var_os("KASANE_NO_HOTKEY").is_none();
    if hotkeys {
        unsafe {
            // 前の kasane が落ちた直後は、Windows がその後始末（落ちたときの記録を取る）をしている数秒の間、ホットキーが
            // まだ前のプロセスの物として残る（2026-11-16: 落ちた直後にパネルから起動し直して、ここで止まった）。
            // 15 秒まで待ってから諦める
            let started = Instant::now();
            loop {
                match RegisterHotKey(None, HOTKEY_TOGGLE, MOD_CONTROL | MOD_ALT | MOD_NOREPEAT, u32::from(b'T')) {
                    Ok(()) => break,
                    Err(_) if started.elapsed() < Duration::from_secs(15) => {
                        std::thread::sleep(Duration::from_millis(500));
                    }
                    Err(e) => {
                        eprintln!("Ctrl+Alt+T を登録できません（ほかのアプリが使っているかもしれません）: {e}");
                        return 1;
                    }
                }
            }
            if started.elapsed() > Duration::from_millis(600) {
                println!("Ctrl+Alt+T が空くのを {:.1} 秒待ちました", started.elapsed().as_secs_f32());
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
    // 速さの設定（全力・低遅延）を起動したときにも当てる（前は設定のファイルが変わったときだけで、起動し直すと
    // 「パフォーマンス優先」が入っていても優先度は「ふつう」のままだった）
    crate::lag::apply(&panel::options());
    let engine_name = engine.map(str::to_string).or_else(panel::engine).unwrap_or_else(first_engine);
    // 使えなければ（鍵が無い・モデルが無い）、訳さずに動き続ける。理由は操作パネルに出し、選び直せば切り替わる
    let (translator, engine_error) = match pipeline::Translator::start(&engine_name) {
        Ok(t) => (t, None),
        Err(e) => {
            eprintln!(
                "翻訳エンジン {engine_name} を使えません: {e}。訳さずに動き続けます（操作パネルの「翻訳エンジン」で選び直すか、鍵を入れてください）"
            );
            let reason = format!("{engine_name}: {e}");
            (pipeline::Translator::unavailable(&reason), Some(reason))
        }
    };
    // 低遅延なら、下訳の係を先に立てておく（最初の文までにモデルを読む）
    translator.sync_draft();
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
        engine_error,
        status_written: None,
        auto: HashMap::new(),
        above_seen: Vec::new(),
        preview: None,
        preview_refused: None,
        rubbed: HashMap::new(),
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
    let mut rubbing = clicks::Rubbing::default();
    let mut msg = MSG::default();
    unsafe {
        SetTimer(None, 0, TICK_MS, None);
        while GetMessageW(&mut msg, None, 0, 0).as_bool() {
            match msg.message {
                WM_INPUT => {
                    if let Some(target) = clicks.as_mut().and_then(|c| {
                        let mut targets = None;
                        c.on_input(msg.lParam, msg.time, |target| {
                            targets.get_or_insert_with(|| app.readers.targets()).contains(&target)
                        })
                    }) {
                        app.refresh_target(target);
                    }
                    if let Some(points) = clicks.as_ref().and_then(|_| rubbing.on_input(msg.time)) {
                        app.rub_under_cursor(points);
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
    /// 上に開いた窓も訳す（設定 `follow`）: 選んだ窓の手前に開いた同じアプリの窓（選ぶたびに開く窓・ツールチップ・
    /// メニュー）に自動で重ね、閉じたら外す（閉じた窓は重ね窓が外れたと知らせる）。下の窓を外したら、上の窓も外す。
    /// 設定を切れば、自動で重ねた窓をみな外す。下の窓 1 つにつき 6 つまで。訳は翻訳メモリ（アプリごと）を共にするので、
    /// 同じ文はすぐ出る
    fn follow_popups(&mut self) {
        const MAX_PER_TARGET: usize = 6;
        let on = panel::options().follow;
        let targets = self.readers.targets();
        // 外す: 設定が切れた・下の窓をもう訳していない
        let gone: Vec<isize> =
            self.auto.iter().filter(|(_, parent)| !on || !targets.contains(parent)).map(|(w, _)| *w).collect();
        for w in gone {
            self.auto.remove(&w);
            let h = windows::Win32::Foundation::HWND(w as *mut _);
            if self.overlays.is_on(h) {
                self.overlays.stop(h);
            }
        }
        if !on {
            return;
        }
        // 見本の窓の上に開くのはパネルのメニューなどなので、見本の窓には付いていかない
        let parents: Vec<isize> =
            targets.into_iter().filter(|t| !self.auto.contains_key(t) && !self.rubbed.contains_key(t) && Some(*t) != self.preview.map(|p| p.0)).collect();
        let mut seen_now = Vec::new();
        for parent in parents {
            let ph = windows::Win32::Foundation::HWND(parent as *mut _);
            let have = self.auto.values().filter(|p| **p == parent).count();
            for h in picker::windows_above(ph).into_iter().take(MAX_PER_TARGET.saturating_sub(have)) {
                let w = h.0 as isize;
                seen_now.push(w);
                // 2 回続けて（250 ms 以上）見えた窓だけ
                if !self.above_seen.contains(&w) || self.overlays.is_on(h) || picker::check(h).is_err() {
                    continue;
                }
                let name = format!("{}（上に開いた窓）", picker::describe(h));
                println!("{name} にも重ねます");
                self.names.insert(w, name);
                self.auto.insert(w, parent);
                self.overlays.start(h);
                if let Some(feeder) = self.overlays.feeder(h) {
                    self.readers.start(h, feeder);
                }
            }
        }
        self.above_seen = seen_now;
    }

    /// やり直し（右ボタンのダブルクリック）: その窓を訳していれば、その窓だけ。やり直す前に、その瞬間の状態と
    /// 元の画面を残す（snapshot.rs。書き出しは別のスレッドで、やり直しを待たせない）。
    fn refresh_target(&mut self, target: isize) {
        if self.readers.targets().contains(&target) {
            println!("やり直します（右のダブルクリック）");
            self.readers.snapshot(target);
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

    /// 見本の窓（操作パネルが出す英文の窓。設定を試すために本当に訳す）: パネルが出している間だけ重ね、消えたら外す。
    /// パネルのプロセスの窓なので、ホットキーでは選べない（window_under_cursor が飛ばす）。入り口はここだけ。
    /// パネルは窓を出すたびに番号を変えるので、隠してすぐ出した（その間に重ねが外れた）ときも重ね直す。
    /// 重ねられなかったら、パネルが窓を出し直すまでやり直さない。
    fn follow_preview(&mut self) {
        use windows::Win32::Foundation::HWND;
        use windows::Win32::UI::WindowsAndMessaging::{GetWindowThreadProcessId, IsWindow, IsWindowVisible};
        let seen = panel::preview().filter(|p| {
            let h = HWND(p.hwnd as *mut _);
            unsafe { IsWindow(Some(h)).as_bool() && IsWindowVisible(h).as_bool() }
        });
        // 窓の持ち主を確かめる: HWND は使い回されるので、パネルが落ちて残った preview.json が別のアプリの窓を指して
        // いることがある（選んでいない窓を訳して外へ送らない）。パネルのプロセスの窓だけを信じる
        let want = seen.filter(|p| {
            let h = HWND(p.hwnd as *mut _);
            let mut pid = 0u32;
            unsafe { GetWindowThreadProcessId(h, Some(&mut pid)) };
            let ok = panel::preview_owner_ok(pid, &picker::process_name(h), std::process::id(), p.pid);
            if !ok && self.preview_refused != Some((p.hwnd, p.shown)) {
                println!("見本の窓として知らされた窓が操作パネルの物ではないので、重ねません");
                self.preview_refused = Some((p.hwnd, p.shown));
            }
            ok
        }).map(|p| (p.hwnd, p.shown));
        if want == self.preview {
            return;
        }
        if let Some((old, _)) = self.preview.take() {
            let h = HWND(old as *mut _);
            // 同じ窓を出し直しただけで、まだ重ねていればそのまま（下の is_on で止まる）
            if want.map(|p| p.0) != Some(old) && self.overlays.is_on(h) {
                self.overlays.stop(h);
            }
        }
        self.preview = want;
        let Some((w, _)) = want else { return };
        let h = HWND(w as *mut _);
        if self.overlays.is_on(h) {
            return;
        }
        if let Err(why) = picker::check(h) {
            println!("見本の窓には重ねられません: {why}");
            return;
        }
        println!("見本の窓に重ねます");
        self.names.insert(w, "英文で試す窓（操作パネル）".to_string());
        self.overlays.start(h);
        if let Some(feeder) = self.overlays.feeder(h) {
            self.readers.start(h, feeder);
        }
    }

    /// なぞった（設定 `rub`）: カーソルの下の窓の、なぞった段落だけを訳す。窓全体を訳している窓では何もしない。
    fn rub_under_cursor(&mut self, points: Vec<(i32, i32)>) {
        let Some(target) = picker::window_under_cursor() else { return };
        let key = target.0 as isize;
        if !self.overlays.is_on(target) {
            if picker::check(target).is_err() {
                return;
            }
            self.names.insert(key, format!("{}（なぞった所だけ）", picker::describe(target)));
            self.overlays.start(target);
            if let Some(feeder) = self.overlays.feeder(target) {
                self.readers.start_rub(target, feeder);
            }
        } else if self.readers.picked(key).is_none() {
            return;
        }
        self.rubbed.insert(key, Instant::now());
        self.readers.rub(key, points);
    }

    /// なぞった所だけ訳している窓に、選んだ段落が無くなったら外す（読み続けない）。設定を切ったときも外す。
    fn end_rubs(&mut self) {
        let on = panel::options().rub;
        let ended: Vec<isize> = self
            .rubbed
            .iter()
            .filter(|(w, at)| {
                !on || (at.elapsed() > Duration::from_secs(3) && self.readers.picked(**w).is_none_or(|n| n == 0))
            })
            .map(|(w, _)| *w)
            .collect();
        for w in ended {
            self.rubbed.remove(&w);
            let h = windows::Win32::Foundation::HWND(w as *mut _);
            if self.overlays.is_on(h) {
                self.overlays.stop(h);
            }
        }
    }

    fn toggle_under_cursor(&mut self) {
        let Some(target) = picker::window_under_cursor() else {
            println!("カーソルの下に窓がありません");
            return;
        };
        if self.rubbed.remove(&(target.0 as isize)).is_some() && self.overlays.is_on(target) {
            println!("{} の全体を訳します", picker::describe(target));
            self.readers.whole(target.0 as isize);
            return;
        }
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
                    self.rubbed.remove(&target);
                    self.readers.stop(target);
                    self.names.remove(&target);
                    self.auto.remove(&target);
                }
                Event::Ended { target, reason } => {
                    println!("{name} から外しました（{reason}）");
                    self.rubbed.remove(&target);
                    self.readers.stop(target);
                    self.names.remove(&target);
                    self.auto.remove(&target);
                }
                Event::Pong { .. } | Event::Shown { .. } => {}
            }
        }
    }

    /// 操作パネルとのやり取り: 設定が変わったらエンジンを切り替え、頼みごとを実行し、状態を書く。
    fn tick(&mut self) {
        self.follow_popups();
        self.follow_preview();
        self.end_rubs();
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
                if new.scale != old.scale
                    || new.match_original_size != old.match_original_size
                    || new.tilted_text != old.tilted_text
                    || new.temporal_ground != old.temporal_ground
                    || new.tight_erase != old.tight_erase
                    || new.stake_keep != old.stake_keep
                    || new.fit != old.fit
                    || new.style != old.style
                    || new.shape != old.shape
                    || new.outline != old.outline
                {
                    self.readers.restyle_all();
                }
                if new.mode != old.mode {
                    println!("見せ方: {}", new.mode.label());
                }
                if new.capture != old.capture {
                    self.overlays.set_excluded_all(!new.capture);
                    println!("録画・スクリーンショットに訳を{}", if new.capture { "写します" } else { "写しません" });
                }
                let source_changed = new.source_lang != old.source_lang;
                let inline_color_changed =
                    inline_color::enabled_for(new.inline_color) != inline_color::enabled_for(old.inline_color);
                if source_changed {
                    println!("読む言語: {}", new.source_lang.name());
                }
                // 言語・文中の採色・読み方は OCR 結果から作るため、現在の窓を読み直す。
                if source_changed
                    || inline_color_changed
                    || new.clean_reading != old.clean_reading
                    || new.choose_reading != old.choose_reading
                {
                    self.refresh_all();
                }
            }
            crate::lag::apply(&panel::options());
            // 低遅延の下訳の係を、設定に合わせて立てる・止める（最初の依頼までにモデルを読んでおく）
            self.translator.sync_draft();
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
                    "retranslate" => self.readers.targets().into_iter().for_each(|t| self.readers.retranslate(t)),
                    "clear_tm" => {
                        if let Ok(mut tm) = self.tm.lock() {
                            tm.clear();
                        }
                        println!("翻訳メモリを消しました");
                        self.refresh_all();
                    }
                    "quit" => unsafe { PostQuitMessage(0) },
                    // 操作パネルで API キーを入れた: 設定のエンジンを作り直す（鍵が無くて使えなかった・前の鍵のまま、を直す）
                    "reload_engine" if self.switching.is_none() => {
                        self.settings_seen = panel::settings_mtime();
                        self.switch_engine(panel::engine().unwrap_or_else(first_engine));
                    }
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
        // 読み方についての知らせ（窓の取り込みか OCR が使えない窓。pipeline::read_plan）。「窓の名前: 知らせ」
        let read_notes: Vec<String> = pipeline::read_notes()
            .into_iter()
            .map(|(t, note)| match self.names.get(&t) {
                Some(name) => format!("{name}: {note}"),
                None => note,
            })
            .collect();
        // 訳せない理由: エンジンを読み込めなかった、またはサービスに断られている（鍵・使用量の上限。短い決まった文）
        let trouble = self.engine_error.clone().or_else(|| self.translator.refused().map(str::to_string));
        let state = match (&self.switching, &trouble) {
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
            "message": trouble.unwrap_or_default(),
            "windows": windows,
            "read_notes": read_notes,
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
