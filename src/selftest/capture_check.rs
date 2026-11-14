//! OCR・翻訳とは独立した、本番 WGC / DirectComposition / 除外の実機検証。
//! 自前の窓だけを一時的に最前面に置き、比較する領域だけを保存する。

use std::path::Path;
use std::sync::mpsc;

use super::*;
use crate::look::render::Painted;
use crate::overlay::Cmd;

const MAGENTA: [u8; 4] = [220, 30, 220, 255]; // BGRA

pub fn run(args: &[String]) -> i32 {
    if args.len() > 1 || args.first().is_some_and(|a| a.starts_with('-')) {
        eprintln!("使い方: kasane selftest-capture [出力フォルダ]");
        return 2;
    }
    let parent = Path::new(args.first().map(String::as_str).unwrap_or("target/capture-check"));
    if let Err(e) = std::fs::create_dir_all(parent) {
        eprintln!("保存先を作れません: {e}");
        return 1;
    }
    // 途中で失敗しても、前回の後半の画像を今回の結果に混ぜない。
    let stamp = std::time::SystemTime::now().duration_since(std::time::UNIX_EPOCH).unwrap_or_default().as_millis();
    let dir = parent.join(format!("run-{stamp}-{}", std::process::id()));
    if let Err(e) = std::fs::create_dir(&dir) {
        eprintln!("今回の保存先を作れません: {e}");
        return 1;
    }
    let out = dir.as_path();
    println!("kasane capture check（試験用の窓を一時的に最前面へ。保存先: {}）", out.display());
    let mut rep = Report { rows: Vec::new() };
    if let Err(e) = check(out, &mut rep) {
        rep.check("検証の続行", false, e);
    }
    let passed = rep.rows.iter().filter(|r| r.1).count();
    let report = serde_json::json!({
        "passed": passed, "total": rep.rows.len(), "checks": rep.rows,
        "scope": "self-owned window; production window WGC, desktop BitBlt and DirectComposition overlay; no OCR or translation; no normal-window z-order test"
    });
    if let Err(e) = std::fs::write(out.join("report.json"), serde_json::to_vec_pretty(&report).unwrap()) {
        eprintln!("判定記録を保存できません: {e}");
        return 1;
    }
    println!("結果: {passed}/{} 合格", rep.rows.len());
    i32::from(passed != rep.rows.len())
}

fn check(out: &Path, rep: &mut Report) -> Result<(), String> {
    // 通常のパイプラインでは UIA が MTA を保つ。この独立診断には UIA がないため、
    // WGC の一時スレッドの終了で COM が片付いてしまわないよう、描画終了まで保持する。
    use windows::Win32::System::Com::{CoInitializeEx, CoUninitialize, COINIT_MULTITHREADED};
    unsafe { CoInitializeEx(None, COINIT_MULTITHREADED).ok() }.map_err(|e| e.to_string())?;
    struct Apartment;
    impl Drop for Apartment {
        fn drop(&mut self) {
            unsafe {
                CoUninitialize();
            }
        }
    }
    let _apartment = Apartment;
    let child = KillOnDrop(
        std::process::Command::new(std::env::current_exe().map_err(|e| e.to_string())?)
            .arg("selftest-target")
            .args(["--parent-pid", &std::process::id().to_string()])
            // 親の異常終了でも子のパイプが診断ランナーを待たせない。
            .stdout(std::process::Stdio::null())
            .stderr(std::process::Stdio::null())
            .spawn()
            .map_err(|e| e.to_string())?,
    );
    let mut t = HWND::default();
    if !pump_until(5000, || {
        t = window_of(child.id());
        !t.is_invalid()
    }) {
        return Err("対象の窓が出ません".into());
    }
    unsafe {
        let _ = ShowWindow(t, SW_RESTORE);
        SetWindowPos(t, Some(HWND_TOPMOST), 0, 0, 0, 0, SWP_NOMOVE | SWP_NOSIZE | SWP_SHOWWINDOW)
            .map_err(|e| e.to_string())?;
        let _ = SetForegroundWindow(t);
    }
    pump(350);
    let label = window_rect(unsafe { FindWindowExW(Some(t), None, w!("Static"), None) }.map_err(|e| e.to_string())?);
    if label.w <= 0 || label.h <= 0 || !capture::visible(t, label) {
        return Err("検証するラベルが画面上で見えません。前面の窓・表示領域を確認してください".into());
    }
    println!("  source={t:?}, label={label:?}, scale={:.2}", geom::scale(t));
    let before = desktop(out, "desktop-before", label)?;
    let source = fresh_window(out, "window-before", t, label)?;
    // 黒や単色を基準にして、両方の取り込みが失敗したのに同じと判定しない。
    // STATIC の地は親の TARGET_BG ではなく Windows の部品色。
    use windows::Win32::Graphics::Gdi::{GetSysColor, COLOR_BTNFACE, COLOR_WINDOWTEXT};
    let bg_color = unsafe { GetSysColor(COLOR_BTNFACE) };
    let text_color = unsafe { GetSysColor(COLOR_WINDOWTEXT) };
    let matches = |p: &[u8; 4], c: u32| (0..3).all(|k| p[2 - k].abs_diff((c >> (k * 8)) as u8) <= 3);
    let bg = ratio(&source, |p| matches(p, bg_color));
    let ink = ratio(&source, |p| matches(p, text_color));
    if !rep.check("元の内容", bg_color != text_color && bg > 0.5 && ink > 0.005, format!("地 {bg:.3}, 文字 {ink:.3}"))
    {
        return Err("WGC の基準画像に対象のラベルがありません".into());
    }
    compare(rep, "窓の取り込みの位置", &source, &before);

    // 翻訳パイプラインを通さず、本番と同じオーバーレイに色の印を貼る。
    let mut ovs = Overlays::new();
    ovs.start(t);
    let ready = wait_event(&mut ovs, 3000, |e| match e {
        Event::Ready { overlay, .. } => Some(Ok(HWND(*overlay as *mut _))),
        Event::Failed { reason, .. } => Some(Err(reason.clone())),
        _ => None,
    })
    .ok_or("オーバーレイの準備が間に合いません")??;
    let feeder = ovs.feeder(t).ok_or("オーバーレイが終了しました")?;
    ovs.set_fake_cursor(t, Some((-32000, -32000)));
    let f = geom::frame_bounds(t).ok_or("対象の位置が取れません")?;
    let rel = geom::relative(label, f);
    if !feeder.send(Cmd::Show {
        key: 1,
        x: rel.x,
        y: rel.y,
        hover: rel,
        top: false,
        container: 0,
        painted: Painted {
            w: label.w as u32,
            h: label.h as u32,
            pixels: MAGENTA.repeat((label.w * label.h) as usize),
            ground: Vec::new(),
            recipe: None,
            spilled: false,
            look: None,
            fit: "capture check".into(),
            ink: Vec::new(),
        },
    }) {
        return Err("オーバーレイへ印を送れません".into());
    }
    ovs.set_excluded_from_capture(t, false);
    if !pump_until(2000, || !feeder.capture_safe()) {
        return Err("除外を解除できません".into());
    }
    pump(400); // upload・合成・表示フェードが終わってから比較する
    rep.check("印の重なり順", geom::is_above(ready, t), format!("overlay={ready:?}, target={t:?}"));
    let included = desktop(out, "desktop-included", label)?;
    let seen = ratio(&included, |p| (0..3).all(|k| p[k].abs_diff(MAGENTA[k]) <= 8));
    rep.check("画面に印が写る", seen > 0.98, format!("色の印 {:.1}%", seen * 100.0));
    // 設定を切り替えるたびに新しい WGC セッションを作る。古いキャッシュを基準に合格させない。
    let window = fresh_window(out, "window-included", t, label)?;
    compare(rep, "窓の取り込みに印が混ざらない", &window, &source);

    ovs.set_excluded_from_capture(t, true);
    if !pump_until(2000, || feeder.capture_safe()) {
        return Err("取り込み除外が適用されません".into());
    }
    pump(300);
    let excluded = desktop(out, "desktop-excluded", label)?;
    compare(rep, "画面から印を除外して原文が残る", &excluded, &source);
    let black = ratio(&excluded, |p| p[..3].iter().all(|v| *v < 8));
    println!("  除外後の黒い画素 {:.1}%（原文の文字を含む）", black * 100.0);
    let window = fresh_window(out, "window-excluded", t, label)?;
    compare(rep, "除外後も窓の内容が残る", &window, &source);
    // 除外中に overlay が消えただけなら上の比較も一致してしまう。再表示まで確かめる。
    ovs.set_excluded_from_capture(t, false);
    pump(350);
    let restored = desktop(out, "desktop-restored", label)?;
    let seen = ratio(&restored, |p| (0..3).all(|k| p[k].abs_diff(MAGENTA[k]) <= 8));
    rep.check(
        "除外を戻すと同じ印が写る",
        unsafe { IsWindow(Some(ready)).as_bool() && IsWindowVisible(ready).as_bool() }
            && geom::is_above(ready, t)
            && seen > 0.98,
        format!("色の印 {:.1}%", seen * 100.0),
    );
    // 先に overlay のスレッドを終わらせ、その後に自前の target を閉じる。
    drop(ovs);
    drop(child);
    Ok(())
}

fn compare(rep: &mut Report, name: &str, got: &[u8], expected: &[u8]) {
    let diff = capture::diff_ratio(got, expected);
    rep.check(name, diff < 0.01, format!("基準との差 {:.2}%", diff * 100.0));
}

fn ratio(px: &[u8], pred: impl Fn(&[u8; 4]) -> bool) -> f32 {
    let pixels = px.as_chunks::<4>().0;
    if pixels.is_empty() {
        return 0.0;
    }
    pixels.iter().filter(|p| pred(p)).count() as f32 / pixels.len() as f32
}

fn desktop(out: &Path, name: &str, r: Rect) -> Result<Vec<u8>, String> {
    let px = capture::grab(r).ok_or("画面を取り込めません")?;
    save(out, name, &px, r)?;
    Ok(px)
}

fn fresh_window(out: &Path, name: &str, t: HWND, r: Rect) -> Result<Vec<u8>, String> {
    let target = t.0 as isize;
    let (tx, rx) = mpsc::channel();
    std::thread::spawn(move || {
        use windows::Win32::System::Com::{CoInitializeEx, CoUninitialize, COINIT_MULTITHREADED};
        let result = (|| {
            unsafe { CoInitializeEx(None, COINIT_MULTITHREADED).ok() }.map_err(|e| e.to_string())?;
            let result = (|| {
                let mut cap = crate::wgc::WindowCapture::new(HWND(target as *mut _)).map_err(|e| e.to_string())?;
                let f = cap.latest().ok_or("新しいセッションに絵が届きません")?;
                let px = f.crop(r).ok_or_else(|| format!("領域 {r:?} が取り込み {:?} の外", f.bounds()))?;
                Ok::<_, String>((px, f.bounds(), f.time))
            })();
            unsafe {
                CoUninitialize();
            }
            result
        })();
        let _ = tx.send(result);
    });
    let mut result = None;
    if !pump_until(5000, || {
        result = rx.try_recv().ok();
        result.is_some()
    }) {
        return Err("WGC の準備が 5 秒で終わりません".into());
    }
    let (px, bounds, time) = result.unwrap()?;
    println!("  {name}: bounds={bounds:?}, time={time}");
    let metadata = serde_json::json!({
        "target_hwnd": target, "frame_time_100ns": time,
        "crop": {"x": r.x, "y": r.y, "w": r.w, "h": r.h},
        "frame": {"x": bounds.x, "y": bounds.y, "w": bounds.w, "h": bounds.h},
    });
    std::fs::write(out.join(format!("{name}.json")), serde_json::to_vec_pretty(&metadata).unwrap())
        .map_err(|e| e.to_string())?;
    save(out, name, &px, r)?;
    Ok(px)
}

fn save(out: &Path, name: &str, bgra: &[u8], r: Rect) -> Result<(), String> {
    let file = std::fs::File::create(out.join(format!("{name}.png"))).map_err(|e| e.to_string())?;
    let mut encoder = png::Encoder::new(file, r.w as u32, r.h as u32);
    encoder.set_color(png::ColorType::Rgb);
    encoder.set_depth(png::BitDepth::Eight);
    let mut writer = encoder.write_header().map_err(|e| e.to_string())?;
    let rgb: Vec<u8> = bgra.as_chunks::<4>().0.iter().flat_map(|p| [p[2], p[1], p[0]]).collect();
    writer.write_image_data(&rgb).map_err(|e| e.to_string())
}
