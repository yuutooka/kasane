//! 開発用: 題名で選んだ窓に重ねてしばらく動かし、決めた時刻に「窓 + 訳」の絵を保存する。
//! 実際のアプリ（ブラウザ・ターミナルなど）での見た目と動きを、ホットキーを押さずに確かめる。
//!
//! `kasane probe <題名の一部> [--engine deepl] [--secs 15] [--out フォルダ] [--shot 秒]... [--wheel 秒:段]...`
//! - `--shot 5` で 5 秒後の絵を `フォルダ\t05.bmp` に保存する（何回でも。最後に必ず `end.bmp`）。
//! - `--wheel 6:-3` で 6 秒後に窓の真ん中へホイールを 3 段下に送る（スクロールの確かめ。マウスは動かさない）。
//! - `--ground`（または環境変数 `KASANE_GROUND_DUMP`）で、`end.bmp` と同じ所に `ground.png` も書く: 窓の取り込みと
//!   同じ大きさ・同じ座標の 8 ビットの灰色で、値は描いた地の不透明度（出している訳すべての最大。隠している訳は除く）。
//!   パネルの「背景の形」の見本で、本物の処理が塗った範囲を示すのに使う。同じ所・同じ大きさに `text.png` も書く:
//!   消した元の英語の字のマスク（字 = 255。最初に描いたときのもの）。`erased.png` も書く: 窓の取り込みに、描いた地
//!   だけを重ねた絵（和文の層は描かない。元の字がどう消えたかを、訳す前の絵との差で見る）。`generated.png` も書く:
//!   地のうち、元の画面を写したのでなく kasane が作り出した画素（255）。元の字の所を埋めた画素で、地のほかの所は
//!   元の画面の写し（形はその写しをどこまで重ねるかを決める）。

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
    let mut ground = std::env::var_os("KASANE_GROUND_DUMP").is_some();
    let mut it = args.iter();
    while let Some(a) = it.next() {
        match a.as_str() {
            "--engine" => engine = it.next().cloned().unwrap_or(engine),
            "--secs" => secs = it.next().and_then(|s| s.parse().ok()).unwrap_or(secs),
            "--out" => out = it.next().map(std::path::PathBuf::from),
            "--shot" => shots.extend(it.next().and_then(|s| s.parse::<f64>().ok())),
            "--ground" => ground = true,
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
    crate::lag::apply(&crate::panel::options());
    let mut settings_seen = crate::panel::settings_mtime();
    while started.elapsed() < Duration::from_secs_f64(secs) && !ended {
        selftest::pump_until(50, || false);
        let mtime = crate::panel::settings_mtime();
        if mtime != settings_seen {
            settings_seen = mtime;
            let (new, old) = (crate::panel::load_options(), crate::panel::options());
            if new != old {
                crate::panel::set_options(new.clone());
                if new.scale != old.scale || new.match_original_size != old.match_original_size
                    || new.fit != old.fit
                    || new.outline != old.outline
                    || new.temporal_ground != old.temporal_ground
                    || new.tight_erase != old.tight_erase
                    || new.stake_keep != old.stake_keep
                {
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
        if ground {
            match write_ground(&readers, t, &dir.join("ground.png")) {
                Ok((n, _)) => println!(
                    "地の形・元の字・地だけを重ねた絵・作り出した画素を保存しました（訳 {n} 個）: {}・text.png・erased.png・generated.png",
                    dir.join("ground.png").display()
                ),
                Err(e) => eprintln!("地の形を保存できません: {e}"),
            }
        }
    }
    readers.stop(t.0 as isize);
    ovs.stop(t);
    selftest::pump_until(1000, || ovs.drain().iter().any(|e| matches!(e, Event::Ended { .. })));
    0
}

/// 出している訳の地の形を、窓の取り込みと同じ大きさ・座標の 8 ビットの灰色の PNG に書く（重なる所は大きい方）。
/// 同じフォルダーに、消した元の字のマスク（字 = 255）を `text.png`、窓の取り込みに描いた地だけを重ねた絵を
/// `erased.png` として書く。書いた訳の数を返す。
pub(crate) fn write_ground(readers: &pipeline::Readers, t: HWND, path: &std::path::Path) -> Result<(usize, usize), String> {
    let shots = readers.dump_ground(t.0 as isize).ok_or("読み取りから返事がありません")?;
    // 窓の取り込みの大きさと左上（end.bmp と同じ）
    let th = t.0 as isize;
    let (w, h, origin, base) = std::thread::spawn(move || {
        let _ = unsafe {
            windows::Win32::System::Com::CoInitializeEx(None, windows::Win32::System::Com::COINIT_MULTITHREADED)
        };
        let mut cap = crate::wgc::WindowCapture::new(HWND(th as *mut _)).ok()?;
        let f = cap.latest()?;
        Some((f.w as usize, f.h as usize, f.origin, f.bgra.clone()))
    })
    .join()
    .ok()
    .flatten()
    .ok_or("窓を取り込めません")?;
    let (mut ground, mut text, mut generated) = (vec![0u8; w * h], vec![0u8; w * h], vec![0u8; w * h]);
    let mut restored = vec![0u8; w * h];
    // 窓の取り込みに、描いた地（premultiplied）だけを重ねる: 下 × (1 − a) + 上
    let mut erased = base;
    for g in &shots {
        for &index in &g.restored {
            let x = g.rect.x - origin.0 + (index % g.w) as i32;
            let y = g.rect.y - origin.1 + (index / g.w) as i32;
            if (0..w as i32).contains(&x) && (0..h as i32).contains(&y) {
                restored[y as usize * w + x as usize] = 255;
            }
        }
        for y in 0..g.h {
            let py = g.rect.y - origin.1 + y as i32;
            if py < 0 || py >= h as i32 {
                continue;
            }
            for x in 0..g.w {
                let px = g.rect.x - origin.0 + x as i32;
                if px < 0 || px >= w as i32 {
                    continue;
                }
                let at = py as usize * w + px as usize;
                ground[at] = ground[at].max(g.alpha[y * g.w + x]);
                if g.mask.get(y * g.w + x).is_some_and(|&m| m != 0) {
                    text[at] = 255;
                }
                if g.generated.get(y * g.w + x).is_some_and(|&m| m != 0) && g.alpha[y * g.w + x] != 0 {
                    generated[at] = 255;
                }
                if let Some(p) = g.ground.get((y * g.w + x) * 4..(y * g.w + x) * 4 + 4) {
                    let a = p[3] as u32;
                    for k in 0..3 {
                        let d = &mut erased[at * 4 + k];
                        *d = ((*d as u32 * (255 - a)) / 255 + p[k] as u32).min(255) as u8;
                    }
                }
            }
        }
    }
    let write = |path: &std::path::Path, img: &[u8]| -> Result<(), String> {
        let file = std::fs::File::create(path).map_err(|e| e.to_string())?;
        let mut enc = png::Encoder::new(std::io::BufWriter::new(file), w as u32, h as u32);
        enc.set_color(png::ColorType::Grayscale);
        enc.set_depth(png::BitDepth::Eight);
        let mut wr = enc.write_header().map_err(|e| e.to_string())?;
        wr.write_image_data(img).map_err(|e| e.to_string())
    };
    write(path, &ground)?;
    write(&path.with_file_name("text.png"), &text)?;
    write(&path.with_file_name("generated.png"), &generated)?;
    write(&path.with_file_name("restored.png"), &restored)?;
    let rgb: Vec<u8> = erased.chunks_exact(4).flat_map(|p| [p[2], p[1], p[0]]).collect();
    let file = std::fs::File::create(path.with_file_name("erased.png")).map_err(|e| e.to_string())?;
    let mut enc = png::Encoder::new(std::io::BufWriter::new(file), w as u32, h as u32);
    enc.set_color(png::ColorType::Rgb);
    enc.set_depth(png::BitDepth::Eight);
    enc.write_header().map_err(|e| e.to_string())?.write_image_data(&rgb).map_err(|e| e.to_string())?;
    Ok((shots.len(), restored.iter().filter(|&&v| v != 0).count()))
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
