//! 開発用: 題名で選んだ窓に重ねてしばらく動かし、決めた時刻に「窓 + 訳」の絵を保存する。
//! 実際のアプリ（ブラウザ・ターミナルなど）での見た目と動きを、ホットキーを押さずに確かめる。
//!
//! `kasane probe <題名の一部> [--engine deepl] [--secs 15] [--out フォルダ] [--shot 秒]... [--wheel 秒:段]...`
//! - `--shot 5` で 5 秒後の絵を `フォルダ\t05.bmp` に保存する（何回でも。最後に必ず `end.bmp`）。
//! - `--wheel 6:-3` で 6 秒後に窓の真ん中へホイールを 3 段下に送る（スクロールの確かめ。マウスは動かさない）。

use std::time::{Duration, Instant};

use windows::Win32::Foundation::{HWND, LPARAM, WPARAM};
use windows::Win32::UI::WindowsAndMessaging::{PostMessageW, WM_MOUSEWHEEL};

use crate::overlay::{Event, Overlays};
use crate::{geom, picker, pipeline, selftest, tm};

pub fn run(args: &[String]) -> i32 {
    let mut title = None;
    let mut engine = "deepl".to_string();
    let mut secs = 15.0f64;
    let mut out: Option<std::path::PathBuf> = None;
    let mut shots: Vec<f64> = Vec::new();
    let mut wheels: Vec<(f64, i32)> = Vec::new();
    let mut it = args.iter();
    while let Some(a) = it.next() {
        match a.as_str() {
            "--engine" => engine = it.next().cloned().unwrap_or(engine),
            "--secs" => secs = it.next().and_then(|s| s.parse().ok()).unwrap_or(secs),
            "--out" => out = it.next().map(std::path::PathBuf::from),
            "--shot" => shots.extend(it.next().and_then(|s| s.parse::<f64>().ok())),
            "--wheel" => {
                let w = it
                    .next()
                    .and_then(|s| s.split_once(':'))
                    .and_then(|(t, n)| Some((t.parse().ok()?, n.parse().ok()?)));
                wheels.extend(w);
            }
            _ => title = Some(a.clone()),
        }
    }
    let Some(title) = title else {
        eprintln!("使い方: kasane probe <題名の一部> [--engine deepl] [--secs 15] [--out フォルダ] [--shot 秒]... [--wheel 秒:段]...");
        return 2;
    };
    let Some(t) = picker::find_by_title(&title) else {
        eprintln!("題名に「{title}」を含む窓が見つかりません");
        return 1;
    };
    if let Err(why) = picker::check(t) {
        eprintln!("{} には重ねられません: {why}", picker::describe(t));
        return 1;
    }
    let translator = match pipeline::Translator::start(&engine) {
        Ok(tr) => tr,
        Err(e) => {
            eprintln!("翻訳エンジン {engine} を使えません: {e}");
            return 1;
        }
    };
    if let Some(dir) = &out {
        let _ = std::fs::create_dir_all(dir);
    }
    println!("probe: {}（{} 秒、翻訳 {}）", picker::describe(t), secs, translator.engine());
    let mut ovs = Overlays::new();
    let mut readers = pipeline::Readers::new(translator, std::sync::Arc::new(std::sync::Mutex::new(tm::Tm::open())));
    ovs.start(t);
    if let Some(feeder) = ovs.feeder(t) {
        readers.start(t, feeder);
    }
    let started = Instant::now();
    let mut overlay = HWND::default();
    let mut count = 0usize;
    shots.sort_by(f64::total_cmp);
    let mut shots = shots.into_iter().peekable();
    wheels.sort_by(|a, b| a.0.total_cmp(&b.0));
    let mut wheels = wheels.into_iter().peekable();
    let mut ended = false;
    // 表示の設定（settings.json）も本体と同じように当てはめる（大きさ・見せ方を変えて確かめる用）
    crate::panel::set_options(crate::panel::load_options());
    let mut settings_seen = crate::panel::settings_mtime();
    while started.elapsed() < Duration::from_secs_f64(secs) && !ended {
        selftest::pump_until(50, || false);
        let mtime = crate::panel::settings_mtime();
        if mtime != settings_seen {
            settings_seen = mtime;
            let (new, old) = (crate::panel::load_options(), crate::panel::options());
            if new != old {
                crate::panel::set_options(new.clone());
                if new.scale != old.scale || new.match_original_size != old.match_original_size || new.fit != old.fit {
                    readers.restyle_all();
                }
                println!(
                    "{:6.2}s 設定: 大きさ {:.2}、見せ方 {}",
                    started.elapsed().as_secs_f64(),
                    new.scale,
                    new.mode.name()
                );
            }
        }
        let now = started.elapsed().as_secs_f64();
        for e in ovs.drain() {
            match e {
                Event::Ready { overlay: o, ms, .. } => {
                    overlay = HWND(o as *mut _);
                    println!("{now:6.2}s 重ねました（{ms:.0} ms）");
                }
                Event::Failed { reason, .. } => {
                    println!("{now:6.2}s 重ねられません: {reason}");
                    ended = true;
                }
                Event::Ended { reason, .. } => {
                    println!("{now:6.2}s 外しました（{reason}）");
                    ended = true;
                }
                Event::Shown { count: c, uploads, .. } if c != count => {
                    count = c;
                    println!("{now:6.2}s 訳 {c} 個（貼った回数 {uploads}）");
                }
                _ => {}
            }
        }
        while wheels.peek().is_some_and(|w| w.0 <= now) {
            let (_, notches) = wheels.next().expect("peeked");
            wheel(t, notches);
            println!("{now:6.2}s ホイール {notches} 段");
        }
        while shots.peek().is_some_and(|s| *s <= now) {
            let s = shots.next().expect("peeked");
            if let (Some(dir), false) = (&out, overlay.is_invalid()) {
                selftest::snapshot(&ovs, t, overlay, &dir.join(format!("t{:02}.bmp", s.round() as u32)));
                println!("{now:6.2}s 絵を保存（t{:02}）", s.round() as u32);
            }
        }
    }
    if let (Some(dir), false) = (&out, overlay.is_invalid()) {
        selftest::snapshot(&ovs, t, overlay, &dir.join("end.bmp"));
        println!("絵を保存しました: {}", dir.join("end.bmp").display());
    }
    readers.stop(t.0 as isize);
    ovs.stop(t);
    selftest::pump_until(1000, || ovs.drain().iter().any(|e| matches!(e, Event::Ended { .. })));
    0
}

/// 窓の真ん中にホイールを送る（PostMessage なので本物のマウスは動かない）。`notches` が負なら下へ。
fn wheel(t: HWND, notches: i32) {
    let Some(f) = geom::frame_bounds(t) else { return };
    let (x, y) = (f.x + f.w / 2, f.y + f.h / 2);
    let delta = (notches * 120) as i16 as u16 as usize;
    unsafe {
        let _ = PostMessageW(
            Some(t),
            WM_MOUSEWHEEL,
            WPARAM(delta << 16),
            LPARAM(((y as u32 as isize & 0xffff) << 16) | (x as u32 as isize & 0xffff)),
        );
    }
}

/// 開発用: 題名で選んだ窓を窓の取り込みで撮って BMP に保存する（`kasane shot <題名の一部> <ファイル>`）。
pub fn shot(args: &[String]) -> i32 {
    let (Some(title), Some(file)) = (args.first(), args.get(1)) else {
        eprintln!("使い方: kasane shot <題名の一部> <ファイル.bmp>");
        return 2;
    };
    let Some(t) = picker::find_by_title(title) else {
        eprintln!("題名に「{title}」を含む窓が見つかりません");
        return 1;
    };
    let _ =
        unsafe { windows::Win32::System::Com::CoInitializeEx(None, windows::Win32::System::Com::COINIT_MULTITHREADED) };
    let mut cap = match crate::wgc::WindowCapture::new(t) {
        Ok(c) => c,
        Err(e) => {
            eprintln!("取り込めません: {e}");
            return 1;
        }
    };
    let Some(f) = cap.latest() else {
        eprintln!("絵が届きません");
        return 1;
    };
    let mut out = Vec::with_capacity(54 + f.bgra.len());
    out.extend_from_slice(b"BM");
    out.extend_from_slice(&(54 + f.bgra.len() as u32).to_le_bytes());
    out.extend_from_slice(&0u32.to_le_bytes());
    out.extend_from_slice(&54u32.to_le_bytes());
    out.extend_from_slice(&40u32.to_le_bytes());
    out.extend_from_slice(&(f.w as i32).to_le_bytes());
    out.extend_from_slice(&(-(f.h as i32)).to_le_bytes());
    out.extend_from_slice(&1u16.to_le_bytes());
    out.extend_from_slice(&32u16.to_le_bytes());
    out.extend_from_slice(&[0u8; 24]);
    out.extend_from_slice(&f.bgra);
    match std::fs::write(file, out) {
        Ok(()) => 0,
        Err(e) => {
            eprintln!("書けません: {e}");
            1
        }
    }
}
