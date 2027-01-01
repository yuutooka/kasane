
use std::ops::{Deref, DerefMut};
use std::process::Child;
use std::time::{Duration, Instant};

use windows::core::{w, PCWSTR};
use windows::Win32::Foundation::{
    CloseHandle, COLORREF, HANDLE, HINSTANCE, HWND, LPARAM, LRESULT, POINT, RECT, WAIT_OBJECT_0, WPARAM,
};
use windows::Win32::Graphics::Gdi::{
    BeginPaint, BitBlt, CreateCompatibleBitmap, CreateCompatibleDC, CreateFontW, CreateSolidBrush, DeleteDC,
    DeleteObject, DrawTextW, EndPaint, ExcludeClipRect, FillRect, GetDC, GetPixel, InvalidateRect, ReleaseDC,
    SelectObject, SetBkMode, CLEARTYPE_QUALITY, CLIP_DEFAULT_PRECIS, DEFAULT_CHARSET, DT_CALCRECT, DT_CENTER, DT_LEFT,
    DT_SINGLELINE, DT_WORDBREAK, FW_NORMAL, OUT_DEFAULT_PRECIS, PAINTSTRUCT, SRCCOPY, TRANSPARENT,
};
use windows::Win32::System::LibraryLoader::GetModuleHandleW;
use windows::Win32::System::Threading::{
    CreateEventW, OpenEventW, ResetEvent, SetEvent, WaitForSingleObject, EVENT_MODIFY_STATE,
    SYNCHRONIZATION_SYNCHRONIZE,
};
use windows::Win32::UI::WindowsAndMessaging::*;

use crate::geom::{self, Rect};
use std::sync::{Arc, Mutex};

use crate::capture;
use crate::overlay::{Event, Overlays};
use crate::pipeline::{Readers, Translator};
use crate::tm::Tm;
use crate::uia::Uia;

pub(crate) mod capture_check;

/// 入力欄とパスワード欄の問い合わせ（設定 `protect_inputs`）が、本物の窓の Edit とパスワード欄を見つける（文字を読む UIA
/// は使わない。塗るのは pipeline の試験 `review_input_disappears_between_dispatch_and_completion` と learn の試験）。
/// 試験用の窓は前に出さない（SW_SHOWNOACTIVATE）。
#[cfg(test)]
#[test]
#[ignore = "opens a private Windows test window; build the release executable first"]
fn inputs_query_finds_the_edit_box_and_the_password_box() {
    unsafe {
        let _ = windows::Win32::UI::HiDpi::SetProcessDpiAwarenessContext(
            windows::Win32::UI::HiDpi::DPI_AWARENESS_CONTEXT_PER_MONITOR_AWARE_V2,
        );
    }
    let exe = std::env::current_exe().unwrap().parent().unwrap().parent().unwrap().join("kasane.exe");
    let child = KillOnDrop(std::process::Command::new(exe).arg("selftest-target").spawn().unwrap());
    let mut target = HWND::default();
    assert!(pump_until(5000, || {
        target = window_of(child.id());
        !target.is_invalid()
    }));
    pump(300);
    let (edit, password) = unsafe {
        let first = FindWindowExW(Some(target), None, w!("Edit"), None).unwrap_or_default();
        (
            window_rect(first),
            window_rect(FindWindowExW(Some(target), Some(first), w!("Edit"), None).unwrap_or_default()),
        )
    };
    assert!(edit.w > 0 && password.w > 0, "試験用の窓に入力欄とパスワード欄が無い");
    let th = target.0 as isize;
    let (found, took) = std::thread::spawn(move || {
        let h = HWND(th as *mut _);
        let uia = Uia::new().unwrap();
        let frame = geom::frame_bounds(h).unwrap();
        let started = Instant::now();
        let found = uia.inputs(h, frame).unwrap();
        let first = started.elapsed();
        // 2 回目からは同じ窓への問い合わせ（実際に繰り返される方）
        let mut again: Vec<_> = (0..9)
            .map(|_| {
                let started = Instant::now();
                uia.inputs(h, frame).unwrap();
                started.elapsed()
            })
            .collect();
        again.sort();
        (found, (first, again[4], again[8]))
    })
    .join()
    .unwrap();
    let covers = |kind: &str, want: Rect| {
        found.iter().any(|(r, k)| {
            let c = geom::clip(*r, want);
            *k == kind && c.w * c.h * 2 >= want.w * want.h
        })
    };
    assert!(covers("input", edit), "入力欄が見つからない: {found:?} ({took:?})");
    assert!(covers("password", password), "パスワード欄が見つからない: {found:?} ({took:?})");
    assert!(
        !found.iter().any(|(r, _)| geom::clip(*r, edit).w == 0 && geom::clip(*r, password).w == 0),
        "ほかの部品まで入力欄とした: {found:?}"
    );
    let ms = |d: std::time::Duration| d.as_secs_f64() * 1000.0;
    println!(
        "inputs query: {} rects, first {:.2} ms, again median {:.2} ms max {:.2} ms",
        found.len(),
        ms(took.0),
        ms(took.1),
        ms(took.2)
    );
}

/// 入力欄の問い合わせが答えない窓（重ねたあとでアプリが固まった）でも、入力欄の保護（`protect_inputs`）のために読み取り
/// が止まったままにならない: 問い合わせを諦めたら、塗らずに読み、手元のエンジン（mock）で訳して描く。固まっている窓には
/// はじめから重ねない（overlay.rs）ので、重ねてから固まらせ、そのあとで読み始める。試験用の窓は前に出さない。
#[cfg(test)]
#[test]
#[ignore = "opens a private Windows test window; build the release executable first"]
fn a_hung_window_is_still_read_and_translated() {
    use windows::Win32::UI::HiDpi::{SetProcessDpiAwarenessContext, DPI_AWARENESS_CONTEXT_PER_MONITOR_AWARE_V2};
    unsafe {
        let _ = SetProcessDpiAwarenessContext(DPI_AWARENESS_CONTEXT_PER_MONITOR_AWARE_V2);
        let _ = windows::Win32::System::Com::CoInitializeEx(None, windows::Win32::System::Com::COINIT_MULTITHREADED);
    }
    crate::overlay::register_class().unwrap();
    crate::panel::set_options(crate::panel::Options {
        capture: true,
        peek: false,
        mode: crate::panel::Mode::Always,
        ..Default::default()
    });
    assert!(crate::panel::protect_inputs() && crate::panel::uia().is_none());
    const HANG_MS: u64 = 20_000;
    let exe = std::env::current_exe().unwrap().parent().unwrap().parent().unwrap().join("kasane.exe");
    let child = KillOnDrop(
        std::process::Command::new(exe)
            .args(["selftest-target", "--hang-ms", &HANG_MS.to_string(), "--hang-after-ms", "1500"])
            .spawn()
            .unwrap(),
    );
    let mut target = HWND::default();
    assert!(pump_until(5000, || {
        target = window_of(child.id());
        !target.is_invalid()
    }));
    let hung =
        |t: HWND| unsafe { SendMessageTimeoutW(t, WM_NULL, WPARAM(0), LPARAM(0), SMTO_ABORTIFHUNG, 200, None).0 == 0 };
    let translator = Translator::start("mock").unwrap();
    let mut readers = Readers::new(translator, Arc::new(Mutex::new(Tm::in_memory())));
    let mut ovs = Overlays::new();
    // 出た直後の窓は、まだ応答しないことがある（固まっている窓には重ねない）
    assert!(pump_until(1000, || !hung(target)), "試験用の窓が応答しない");
    ovs.start(target);
    wait_event(&mut ovs, 3000, |e| match e {
        Event::Ready { .. } => Some(Ok(())),
        Event::Failed { reason, .. } => Some(Err(reason.clone())),
        _ => None,
    })
    .expect("重ねられない（3 秒）")
    .expect("重ねられない");
    assert!(!hung(target), "重ね終える前に固まった（試験の段取りが遅い）");
    assert!(pump_until(4000, || hung(target)), "試験用の窓が固まらない");
    let from = crate::trace::recent(1).last().map_or(0, |e| e.t_ms);
    let started = Instant::now();
    readers.start(target, ovs.feeder(target).unwrap());
    let mut seen: Vec<(&'static str, u64)> = Vec::new();
    let shown = pump_until(12_000, || {
        let _ = ovs.drain();
        for e in crate::trace::recent(2000).into_iter().filter(|e| e.t_ms > from) {
            if matches!(e.code, "inputs_first" | "inputs_error" | "inputs_unreachable" | "inputs_back" | "ocr" | "show")
                && !seen.iter().any(|(c, t)| *c == e.code && *t == e.t_ms)
            {
                seen.push((e.code, e.t_ms));
            }
        }
        seen.iter().any(|(c, _)| *c == "show")
    });
    let still_hung = hung(target);
    let at = |code: &str| seen.iter().find(|(c, _)| *c == code).map(|(_, t)| t - from);
    let errors = seen.iter().filter(|(c, _)| *c == "inputs_error").count();
    println!(
        "hung window: {:.1} s after attach | first query answer {:?} ms, errors {errors}, gave up at {:?} ms, \
         first OCR {:?} ms, first show {:?} ms, still hung {still_hung}",
        started.elapsed().as_secs_f64(),
        at("inputs_first"),
        at("inputs_unreachable"),
        at("ocr"),
        at("show"),
    );
    readers.stop(target.0 as isize);
    ovs.stop(target);
    assert!(shown, "固まった窓で訳が出ない: {seen:?}");
    assert!(still_hung, "訳が出る前に窓が戻った（試験になっていない）");
    assert!(at("inputs_unreachable").is_some(), "問い合わせを諦めていない: {seen:?}");
    assert!(at("inputs_back").is_none());
}

/// 再翻訳: 出している訳を残したまま翻訳エンジンに頼み直し、違う訳が届いた文だけを、その場で替える。待つ間は待ちの印を
/// 出し、訳せなかったら、印だけを消して前の訳を残す。
#[cfg(test)]
#[test]
#[ignore = "opens a private Windows test window; build the release executable first"]
fn retranslating_swaps_only_the_changed_text_in_place() {
    use windows::Win32::UI::HiDpi::{SetProcessDpiAwarenessContext, DPI_AWARENESS_CONTEXT_PER_MONITOR_AWARE_V2};
    /// 試験用の窓の 2 か所にある文（直に描いた行とラベル）
    const TEXT: &str = CONTROL_TEXTS[0];
    unsafe {
        let _ = SetProcessDpiAwarenessContext(DPI_AWARENESS_CONTEXT_PER_MONITOR_AWARE_V2);
        let _ = windows::Win32::System::Com::CoInitializeEx(None, windows::Win32::System::Com::COINIT_MULTITHREADED);
    }
    crate::overlay::register_class().unwrap();
    // 重ねた訳と待ちの印を画面の画素で確かめるので、画面の取り込みに写す。印は再翻訳のときに初めて出す: 白い窓なので、
    // 頼み直した文の地を見て黒寄りになる（白寄りのままなら見えない）
    let options = |pending| crate::panel::Options {
        mode: crate::panel::Mode::Always,
        peek: false,
        capture: true,
        pending,
        pending_tone: crate::look::veil::ToneSetting::Light,
        pending_tone_auto: true,
        ..Default::default()
    };
    crate::panel::set_options(options(false));
    let shift = unsafe { CreateEventW(None, true, false, EV_SHIFT) }.unwrap();
    let exe = std::env::current_exe().unwrap().parent().unwrap().parent().unwrap().join("kasane.exe");
    let child = KillOnDrop(std::process::Command::new(exe).arg("selftest-target").spawn().unwrap());
    let mut t = HWND::default();
    assert!(pump_until(5000, || {
        t = window_of(child.id());
        unsafe { IsWindowVisible(t).as_bool() }
    }));
    let key = t.0 as isize;
    let mut readers = Readers::new(Translator::start("mock").unwrap(), Arc::new(Mutex::new(Tm::in_memory())));
    let mut ovs = Overlays::new();
    ovs.start(t);
    let ready = wait_event(&mut ovs, 3000, |e| match e {
        Event::Ready { .. } => Some(Ok(())),
        Event::Failed { reason, .. } => Some(Err(reason.clone())),
        _ => None,
    });
    assert_eq!(ready, Some(Ok(())), "重ねられない");
    readers.start(t, ovs.feeder(t).unwrap());
    // オーバーレイに出ている数（訳と待ちの印）を見ながら待つ。返すのは、いちばん少ないとき・多いとき・今の数
    let watch = |ovs: &mut Overlays, ms: u64, now: usize, until: &mut dyn FnMut(&Overlays, usize, Duration) -> bool| {
        let (mut seen, mut since) = ((now, now, now), Instant::now());
        let ok = pump_until(ms, || {
            for e in ovs.drain() {
                if let Event::Shown { count, .. } = e {
                    if count != seen.2 {
                        since = Instant::now();
                    }
                    seen = (seen.0.min(count), seen.1.max(count), count);
                }
            }
            until(ovs, seen.2, since.elapsed())
        });
        (ok, seen)
    };
    let rest = Duration::from_millis(1500);
    let (ok, (_, _, shown)) = watch(&mut ovs, 12_000, 0, &mut |_, n, still| n >= CONTROL_TEXTS.len() && still > rest);
    assert!(ok, "訳が出そろわない（{shown}）");
    let drawn = ovs.uploads(t);

    let dict = std::env::temp_dir().join(format!("kasane-again-{}.json", std::process::id()));
    std::fs::write(&dict, format!(r#"{{"{TEXT}": "無題への変更を残しますか?"}}"#)).unwrap();
    std::env::set_var("KASANE_MOCK_DICT", &dict);
    std::env::set_var("KASANE_MOCK_DELAY_MS", "1500");
    let area = geom::frame_bounds(t).unwrap();
    let before = capture::grab(area).unwrap();
    // 画面 `px`（`area` を写した物）の、画面の座標 (x, y) の色
    let pixel = |px: &[u8], x: i32, y: i32| {
        let i = ((y - area.y) * area.w + x - area.x) as usize * 4;
        [px[i], px[i + 1], px[i + 2]]
    };
    let share = |at: Rect, hit: &dyn Fn(i32, i32) -> bool| {
        let spots = (at.y..at.y + at.h).flat_map(|y| (at.x..at.x + at.w).map(move |x| (x, y)));
        spots.filter(|&(x, y)| hit(x, y)).count() as f32 / (at.w * at.h) as f32
    };
    // `at` と、そこから `by` だけずれた所の、色が `over` より違う画素の割合
    let differ = |a: &[u8], b: &[u8], at: Rect, by: (i32, i32), over: u8| {
        share(at, &|x, y| {
            let (p, q) = (pixel(a, x, y), pixel(b, x + by.0, y + by.1));
            (0..3).any(|k| p[k].abs_diff(q[k]) > over)
        })
    };
    let label = window_rect(unsafe { FindWindowExW(Some(t), None, w!("Static"), None) }.unwrap());
    let mut waiting = Vec::new();
    crate::panel::set_options(options(true));
    let from = Instant::now();
    readers.retranslate(key);
    let (ok, seen) = watch(&mut ovs, 6000, shown, &mut |o, n, still| {
        if n > shown && still.as_millis() > 400 && waiting.is_empty() {
            waiting = capture::grab(area).unwrap();
        }
        o.uploads(t) > drawn
    });
    let took = from.elapsed().as_millis();
    assert!(ok, "訳が替わらない");
    let (ok, after) = watch(&mut ovs, 4000, seen.2, &mut |_, n, still| n == shown && still > rest);
    println!("retranslate: {shown} shown, while waiting {}..{}, swapped after {took} ms, then {}", seen.0, seen.1, after.2);
    assert!(seen.0 >= shown && after.0 >= shown, "待つ間に訳が消えた: {seen:?} {after:?}");
    assert!(seen.1 > shown, "待ちの印が出ない");
    assert!(ok, "待ちの印が残った: {after:?}");
    assert!(!waiting.is_empty());
    // 薄い印が重なっても、訳の字はそのまま読める（色の差は、印の濃さの分まで）
    let hidden = differ(&before, &waiting, area, (0, 0), 64);
    assert!(hidden < 0.002, "待つ間、訳が隠れた（{:.1} %）", hidden * 100.0);
    // 元の文より長い訳にも、印が見える（白い地が暗くなった画素を数える）
    let marked = share(label, &|x, y| {
        let (p, q) = (pixel(&before, x, y), pixel(&waiting, x, y));
        (0..3).all(|k| p[k] > 200 && p[k].saturating_sub(q[k]) > 16)
    });
    println!("the label's mark covers {:.0} % of the label", marked * 100.0);
    assert!(marked > 0.1, "長い訳の印が見えない（{:.1} %）", marked * 100.0);
    assert_eq!(ovs.uploads(t), drawn + 2, "替えるのは「{TEXT}」の 2 か所だけ");

    std::env::set_var("KASANE_MOCK_FAIL", "1");
    readers.retranslate(key);
    let (marked, _) = watch(&mut ovs, 4000, shown, &mut |_, n, still| n > shown && still.as_millis() > 300);
    // 待つ間に中身が動くと、印は訳と一緒に動く（直に描いた行。次の読み直しを待たない）
    let s = geom::scale(t);
    let px = |v: f32| (v * s).round() as i32;
    let client = geom::client_on_screen(t).unwrap();
    let lines = Rect { x: client.x + px(20.0), y: client.y + px(24.0), w: px(280.0), h: px(76.0) };
    let by = content_shift(t);
    let resting = capture::grab(area).unwrap();
    let _ = unsafe { SetEvent(shift) };
    let mut moved = 1.0;
    let followed = pump_until(700, || {
        moved = differ(&resting, &capture::grab(area).unwrap(), lines, by, 16);
        moved < 0.02
    });
    let (ok, failed) = watch(&mut ovs, 6000, shown, &mut |_, n, still| n == shown && still > rest);
    println!("after a failure: {failed:?}");
    for name in ["KASANE_MOCK_FAIL", "KASANE_MOCK_DICT", "KASANE_MOCK_DELAY_MS"] {
        std::env::remove_var(name);
    }
    let _ = std::fs::remove_file(&dict);
    assert!(marked && ok && failed.0 >= shown, "訳せなかったあと: {failed:?}");
    assert!(followed, "中身が {by:?} 動いても、印が訳に付いてこない（{:.1} % が違う）", moved * 100.0);
    assert_eq!(ovs.uploads(t), drawn + 2);
    readers.stop(key);
    ovs.stop(t);
}

/// なぞった所だけ訳す（設定 `rub`）: 何も選ばないうちは訳さず、なぞった段落だけに訳が出て、もう一度なぞると消える。
#[cfg(test)]
#[test]
#[ignore = "opens a private Windows test window; build the release executable first"]
fn rubbing_translates_only_that_paragraph() {
    use windows::Win32::UI::HiDpi::{SetProcessDpiAwarenessContext, DPI_AWARENESS_CONTEXT_PER_MONITOR_AWARE_V2};
    unsafe {
        let _ = SetProcessDpiAwarenessContext(DPI_AWARENESS_CONTEXT_PER_MONITOR_AWARE_V2);
        let _ = windows::Win32::System::Com::CoInitializeEx(None, windows::Win32::System::Com::COINIT_MULTITHREADED);
    }
    let exe = std::env::current_exe().unwrap().parent().unwrap().parent().unwrap().join("kasane.exe");
    let child = KillOnDrop(std::process::Command::new(exe).arg("selftest-target").spawn().unwrap());
    let mut t = HWND::default();
    assert!(pump_until(5000, || {
        t = window_of(child.id());
        !t.is_invalid()
    }));
    let key = t.0 as isize;
    let mut readers = Readers::new(Translator::start("mock").unwrap(), Arc::new(Mutex::new(Tm::in_memory())));
    crate::overlay::register_class().unwrap();
    let mut ovs = Overlays::new();
    let attach = |ovs: &mut Overlays, readers: &mut Readers| {
        ovs.start(t);
        readers.start_rub(t, ovs.feeder(t).unwrap());
        let ready = wait_event(ovs, 3000, |e| match e {
            Event::Ready { .. } => Some(Ok(())),
            Event::Failed { reason, .. } => Some(Err(reason.clone())),
            _ => None,
        });
        assert_eq!(ready, Some(Ok(())), "重ねられない");
    };
    attach(&mut ovs, &mut readers);
    // 出している訳の、元の字の所（消した字の形を囲む箱。画面の座標）
    let shown = |r: &Readers| {
        let ink = |g: &crate::pipeline::GroundShot| {
            let on = || (0..g.mask.len()).filter(|&i| g.mask[i] != 0).map(|i| ((i % g.w) as i32, (i / g.w) as i32));
            let (x0, x1) = (on().map(|p| p.0).min().unwrap_or(0), on().map(|p| p.0).max().unwrap_or(0));
            let (y0, y1) = (on().map(|p| p.1).min().unwrap_or(0), on().map(|p| p.1).max().unwrap_or(0));
            Rect { x: g.rect.x + x0, y: g.rect.y + y0, w: x1 - x0 + 1, h: y1 - y0 + 1 }
        };
        r.dump_ground(key).unwrap_or_default().iter().map(ink).collect::<Vec<_>>()
    };
    let wait = |r: &Readers, ovs: &mut Overlays, ms: u64, want: &dyn Fn(usize) -> bool| {
        let from = Instant::now();
        // 150 ms おきに聞く（続けて聞くと、読み取りの係が返事だけで手一杯になり、描く番が来ない）
        let mut asked = Instant::now() - Duration::from_secs(1);
        let ok = pump_until(ms, || {
            let _ = ovs.drain();
            if asked.elapsed() < Duration::from_millis(150) {
                return false;
            }
            asked = Instant::now();
            want(shown(r).len())
        });
        (ok, from.elapsed().as_millis())
    };
    // 選ばないうちは出ない（読めるだけの時間を待つ）
    assert!(!wait(&readers, &mut ovs, 4000, &|n| n > 0).0, "なぞる前に訳が出た");
    // 窓全体にすれば出る（読めていることの確かめ。どこに段落があるかも、ここで知る）
    readers.whole(key);
    assert!(wait(&readers, &mut ovs, 8000, &|n| n >= 2).0, "窓全体でも訳が出ない");
    pump_until(1500, || false);
    let all = shown(&readers);
    println!("whole window: {all:?}");
    readers.stop(key);
    ovs.stop(t);
    pump_until(1500, || {
        let _ = ovs.drain();
        !ovs.is_on(t)
    });
    let from = Instant::now();
    attach(&mut ovs, &mut readers);
    let r = all[0];
    let stroke = || (0..40).map(|i| (r.x + r.w / 5 + r.w * 3 / 5 * (i % 10) / 9, r.y + r.h / 2 + i % 5 - 2)).collect::<Vec<_>>();
    readers.rub(key, stroke());
    let (ok, _) = wait(&readers, &mut ovs, 8000, &|n| n > 0);
    let first = from.elapsed().as_millis();
    assert!(ok, "なぞっても訳が出ない");
    pump_until(2500, || false);
    let one = shown(&readers);
    assert_eq!(one.len(), 1, "なぞった段落だけのはず: {one:?}");
    assert!(crate::rub::mostly_on(one[0], r), "{one:?} / {r:?}");
    assert_eq!(readers.picked(key), Some(1));
    readers.rub(key, stroke());
    let (ok, off) = wait(&readers, &mut ovs, 1500, &|n| n == 0);
    assert!(ok, "もう一度なぞっても消えない");
    pump_until(2000, || false);
    assert_eq!(shown(&readers).len(), 0, "消えた訳が戻った");
    assert_eq!(readers.picked(key), Some(0));
    readers.rub(key, stroke());
    let (ok, again) = wait(&readers, &mut ovs, 3000, &|n| n > 0);
    println!("first {first} ms (attach + read), off {off} ms, again {again} ms");
    assert!(ok);
    readers.stop(key);
    ovs.stop(t);
}

#[cfg(test)]
#[test]
#[ignore = "opens a private Windows test window; build the release executable first"]
fn ground_replacement_preserves_coverage() {
    use crate::look::render::Painted;
    use crate::overlay::Cmd;
    use windows::Win32::UI::HiDpi::{SetProcessDpiAwarenessContext, DPI_AWARENESS_CONTEXT_PER_MONITOR_AWARE_V2};
    unsafe {
        let _ = SetProcessDpiAwarenessContext(DPI_AWARENESS_CONTEXT_PER_MONITOR_AWARE_V2);
        let _ = windows::Win32::System::Com::CoInitializeEx(None, windows::Win32::System::Com::COINIT_MULTITHREADED);
    }
    crate::overlay::register_class().unwrap();
    crate::panel::set_options(crate::panel::Options {
        capture: true, peek: false, mode: crate::panel::Mode::Always, ..Default::default()
    });
    let exe = std::env::current_exe().unwrap().parent().unwrap().parent().unwrap().join("kasane.exe");
    let child = KillOnDrop(std::process::Command::new(exe).arg("selftest-target").spawn().unwrap());
    let mut target = HWND::default();
    assert!(pump_until(5000, || { target = window_of(child.id()); !target.is_invalid() }));
    let mut ovs = Overlays::new();
    ovs.start(target);
    let overlay = wait_event(&mut ovs, 5000, |ev| match ev {
        Event::Ready { overlay, .. } => Some(HWND(*overlay as *mut _)),
        _ => None,
    }).expect("overlay did not become ready");
    ovs.set_excluded_from_capture(target, false);
    ovs.set_fake_cursor(target, Some((-1000, -1000)));
    let feed = ovs.feeder(target).unwrap();
    let tile = |channel: usize| {
        let mut pixels = vec![0; 64 * 32 * 4];
        for (i, p) in pixels.chunks_exact_mut(4).enumerate() {
            let alpha = if i % 64 < 32 { 255 } else { 128 };
            p[channel] = alpha;
            p[3] = alpha;
        }
        pixels
    };
    let painted = Painted { w: 64, h: 32, pixels: vec![0; 64 * 32 * 4], ground: tile(2),
        recipe: None, spilled: false, fit: String::new(), look: None, ink: Vec::new() };
    let at = Rect { x: 64, y: 64, w: 64, h: 32 };
    assert!(feed.send(Cmd::Show { key: 1, x: at.x, y: at.y, painted, hover: at, top: false, container: 0 }));
    let mut cap = crate::wgc::WindowCapture::new(overlay).unwrap();
    let origin = geom::frame_bounds(target).unwrap();
    let sample = |img: &crate::wgc::Frame| {
        let px = img.crop(Rect { x: origin.x + at.x + 16, y: origin.y + at.y + 16, w: 33, h: 1 }).unwrap();
        [<[u8; 4]>::try_from(&px[..4]).unwrap(), px[128..132].try_into().unwrap()]
    };
    assert!(pump_until(4000, || {
        cap.poll() && cap.last().is_some_and(|img| sample(img)[0][2] >= 253)
    }), "the opaque red ground was never visible");
    assert!(feed.send(Cmd::Ground { key: 1, w: 64, h: 32, pixels: tile(0) }));
    let mut lowest = [255u8; 2];
    let mut highest_edge = 0;
    let mut saw_blue = false;
    pump_until(600, || {
        if cap.poll() {
            let [core, edge] = sample(cap.last().unwrap());
            lowest = [lowest[0].min(core[3]), lowest[1].min(edge[3])];
            highest_edge = highest_edge.max(edge[3]);
            saw_blue |= core[0] >= 253 && edge[0] >= 126;
        }
        false
    });
    ovs.stop(target);
    println!("ground replacement: core alpha min {}, edge alpha {}..{}, new colour seen {saw_blue}", lowest[0], lowest[1], highest_edge);
    assert!(saw_blue && lowest[0] >= 253 && lowest[1] >= 126 && highest_edge <= 130);
}

const TARGET_CLASS: PCWSTR = w!("kasane_selftest_target");
const COVER_CLASS: PCWSTR = w!("kasane_selftest_cover");
const EV_HANG: PCWSTR = w!("Local\\kasane_selftest_hang");
const EV_RAISE: PCWSTR = w!("Local\\kasane_selftest_raise");
const EV_SHIFT: PCWSTR = w!("Local\\kasane_selftest_shift");
const EV_EDGE: PCWSTR = w!("Local\\kasane_selftest_edge");
const EV_ANIMATE: PCWSTR = w!("Local\\kasane_selftest_animate");
/// 地が動き続ける帯に描く英文（3D の場面の上の HUD の代わり）と、字が少しずつ出る英文（ゲームの対話の代わり）
const HUD_TEXT: &str = "Your health is low";
const TYPED_TEXT: &str = "The door is locked from the inside";
/// 中央揃えで 2 行に分かれた 1 つの文（ゲームの対話の代わり。M6: 行ごとでなく 1 つにまとめて訳す）
const PARAGRAPH_LINES: [&str; 2] = ["The storm swept the deck as you held on,", "and the old ship began to sink."];
/// 帯の地の色を変える間（ms）と、字が 1 字ずつ出る間（ms）
const BAND_EVERY_MS: u64 = 60;
const TYPE_EVERY_MS: u64 = 60;
/// 対象の窓に GDI で直接描く英文（UIA からは読めない。OCR で読む）。
const GDI_TEXT: &str =
    "kasane selftest target\n\nSave changes to Untitled?\nInventory full\nThe quick brown fox jumps over the lazy dog.";
/// 対象が固まる長さ（ms）。
const HANG_MS: u64 = 4000;
/// 対象の窓とかぶさる窓の地の色（COLORREF = 0x00BBGGRR）。
const TARGET_BG: u32 = 0x00f4f4f4;
const COVER_BG: u32 = 0x00703020;

// ---- 対象の窓（子プロセス） ----

static mut EVENTS: (HANDLE, HANDLE, HANDLE, HANDLE, HANDLE) = (
    HANDLE(std::ptr::null_mut()),
    HANDLE(std::ptr::null_mut()),
    HANDLE(std::ptr::null_mut()),
    HANDLE(std::ptr::null_mut()),
    HANDLE(std::ptr::null_mut()),
);
/// 地が動き続ける帯（EV_ANIMATE で 0 → 1 → 2 → 3 → 0 と進める）: 0 = 無し、1 = HUD の英文、2 = 字が少しずつ出る英文、
/// 3 = 中央揃えの 2 行の文
static BAND: std::sync::atomic::AtomicU8 = std::sync::atomic::AtomicU8::new(0);
/// 帯を始めた時刻（帯の地の色と、出す字の数を決める）
static BAND_SINCE: std::sync::Mutex<Option<Instant>> = std::sync::Mutex::new(None);

/// 帯の矩形（窓の中身の座標）: 左、中身の高さの 47% の所。入力欄（右）と部品（62% より下）にかからない。
/// 字の上下にも地がある高さにする（背景を推し量る範囲が帯の外の窓の地にかからないように）
fn band_rect(h: HWND) -> RECT {
    let mut c = RECT::default();
    unsafe {
        let _ = GetClientRect(h, &mut c);
    }
    let s = geom::scale(h);
    let top = (c.bottom as f32 * 0.47) as i32;
    RECT { left: 16, top, right: 16 + (300.0 * s) as i32, bottom: top + (44.0 * s) as i32 }
}

/// 帯の中の英文の上端（帯の上からの px。14 px の字が帯の高さの中ほどに来る）
fn band_text_top(h: HWND) -> i32 {
    (14.0 * geom::scale(h)).round() as i32
}

/// 帯が出ている間、白黒が入れ替わり続ける四角（窓の中身の右上。字のある所から離す）: 窓全体が止まらない
fn busy_rect(h: HWND) -> RECT {
    let mut c = RECT::default();
    unsafe {
        let _ = GetClientRect(h, &mut c);
    }
    let s = geom::scale(h);
    let (size, gap) = ((48.0 * s) as i32, (16.0 * s) as i32);
    RECT { left: c.right - gap - size, top: gap, right: c.right - gap, bottom: gap + size }
}
/// 動きの試し（`kasane bench motion`）: GDI の英文を、決まった速さで上下にスクロールし続ける。1 回り 3 秒
/// （1 秒下へ動き、0.5 秒止まり、1 秒上へ戻り、0.5 秒止まる）。描くたびに時刻（lag::now_100ns）と位置を記録に書く
struct Scroll {
    speed: f64,
    start: Instant,
    log: std::fs::File,
    /// 動きの種類（`triangle`・`wheel`・`jerky`・`wobble`・`appear`）
    profile: String,
    /// 窓の隅で四角が明滅し続ける（ゲームのように、窓全体が落ち着かない）
    busy: bool,
    /// 字を 1/4 px 単位の位置に置く（ゲームの字は端数の位置に描かれ、動くたびに縁の濃さが変わる）
    subpixel: bool,
    /// 人間らしい動き（`wheel`・`jerky`）: 1 ms ごとの位置（決まった種から作る。無ければ行き来）
    path: Option<Vec<f32>>,
}

/// 動く英文の行の数（GDI_TEXT の空でない行）
pub const SCROLL_LINES: usize = 4;

/// 動きの試しで、英文の下に足す行の数（`--rows N`。いっしょに動く。窓に入る分だけ描く）: 大きな窓・多い行での重さを見る
static EXTRA_ROWS: std::sync::atomic::AtomicUsize = std::sync::atomic::AtomicUsize::new(0);

/// 足す行の置き場所（中身の左上から）。`area` は使える幅と高さ、`cell` は 1 行の幅と行送り。上の段から順に、縦に並べる
fn extra_rows(n: usize, area: (i32, i32), cell: (i32, i32)) -> Vec<(i32, i32)> {
    let (cols, rows) = ((area.0 / cell.0).max(0), (area.1 / cell.1).max(0));
    (0..cols).flat_map(|c| (0..rows).map(move |r| (c * cell.0, r * cell.1))).take(n).collect()
}

/// `appear` で現れる文（回ごと・行ごとに違う文。24 回で 1 巡）
const APPEAR_TEXTS: [&str; 24] = [
    "Open the northern gate",
    "Collect three blue crystals",
    "The merchant has new wares",
    "Return to the village elder",
    "Your inventory is almost full",
    "A storm is coming from the east",
    "Defeat the guardian to proceed",
    "New skill unlocked: Quick Step",
    "Talk to the blacksmith",
    "The bridge has collapsed",
    "Find the hidden key",
    "Rest at the campfire to recover",
    "The door is locked from inside",
    "Bring the letter to the captain",
    "A new quest is available",
    "Your weapon needs repairs",
    "The tavern opens at night",
    "Follow the river to the mill",
    "Someone left a note for you",
    "The guards are changing shifts",
    "Gold earned this week",
    "Press any key to continue",
    "The ship leaves at dawn",
    "Check the board for new jobs",
];

/// `type` で 1 秒に打つ字の数
const TYPE_CPS: f64 = 50.0;
/// `fade` で字が地から濃くなるまでの秒
const FADE_S: f64 = 0.25;

/// 行が現れる場面（`appear`・`type`・`fade`）か
fn is_scene(profile: &str) -> bool {
    matches!(profile, "appear" | "type" | "fade")
}

impl Scroll {
    /// 始めてから `t` 秒に出きっている行（ビット）と、何回り目か、行ごとの出かた（0 = まだ無い、1 = 出きった）。
    /// 1 回り 3 秒で、2.8 秒で全部消える:
    /// - `appear`: 0.5 秒から 0.6 秒おきに 1 行ずつ、一度に現れる
    /// - `type`: 0.2 秒から 0.5 秒おきに 1 行ずつ、1 秒に `TYPE_CPS` 字ずつ打たれる（ゲームの会話の字送り）
    /// - `fade`: 0.5 秒から 0.6 秒おきに 1 行ずつ、`FADE_S` 秒で地から濃くなる（メニュー・通知のふわっと出る動き）
    ///
    /// ほかの動きは、いつも全部の行が出きっている
    fn shown(&self, t: f64) -> (u8, u32, [f32; SCROLL_LINES]) {
        if self.profile == "exit2" {
            // 上の 2 行だけ（訳が 2 つのとき）
            return (0b11, 0, [1.0, 1.0, 0.0, 0.0]);
        }
        if !is_scene(&self.profile) {
            return ((1 << SCROLL_LINES) - 1, 0, [1.0; SCROLL_LINES]);
        }
        if t < 0.0 {
            return (0, 0, [0.0; SCROLL_LINES]);
        }
        let (cycle, p) = ((t / SCROLL_PERIOD_S) as u32, t.rem_euclid(SCROLL_PERIOD_S));
        let mut prog = [0.0f32; SCROLL_LINES];
        for (j, v) in prog.iter_mut().enumerate() {
            if p >= 2.8 {
                break;
            }
            let len = APPEAR_TEXTS[(cycle as usize * SCROLL_LINES + j) % APPEAR_TEXTS.len()].chars().count();
            *v = match self.profile.as_str() {
                "type" => {
                    let typed = ((p - 0.2 - 0.5 * j as f64) * TYPE_CPS).floor().max(0.0) as usize;
                    typed.min(len) as f32 / len as f32
                }
                "fade" => ((p - 0.5 - 0.6 * j as f64) / FADE_S).clamp(0.0, 1.0) as f32,
                _ => f32::from(u8::from(p >= 0.5 + 0.6 * j as f64)),
            };
        }
        let mask = (0..SCROLL_LINES).filter(|&j| prog[j] >= 1.0).fold(0u8, |m, j| m | (1 << j));
        (mask, cycle, prog)
    }

    /// 始めてから `t` 秒の、行ごとのずれ（横, 縦 px）。`wobble` は行ごとに別の向き・速さで揺れる（ゲームのメニューの
    /// 各項目が別々に揺れる場面の代わり。速さ 160 なら振れ幅 24 px、いちばん速い所で 120〜160 px/s）。ほかの動きは
    /// 全部の行が同じだけ縦に動く
    fn offsets(&self, t: f64) -> [(f64, f64); SCROLL_LINES] {
        if t < 0.0 || is_scene(&self.profile) {
            return [(0.0, 0.0); SCROLL_LINES];
        }
        if self.profile.starts_with("exit") {
            // 上へ `EXIT_MAX` まで動いて戻る: いちばん上の行は窓の中身の上端から出て隠れ、ほかの行は見えたまま
            let p = t.rem_euclid(SCROLL_PERIOD_S);
            let y = if p < 1.5 { (self.speed * p).min(EXIT_MAX) } else { (EXIT_MAX - self.speed * (p - 1.5)).max(0.0) };
            return [(0.0, -y); SCROLL_LINES];
        }
        if self.profile == "wobble" {
            let a = self.speed * 0.15;
            // (横の振れ幅, 縦の振れ幅, 周波数 Hz, 位相)。始めは 0 から動き出すよう、位相の分を引く
            let w = |ax: f64, ay: f64, f: f64, p: f64| {
                let s = (std::f64::consts::TAU * f * t + p).sin() - p.sin();
                (ax * s, ay * s)
            };
            return [
                w(a, 0.0, 0.8, 0.0),
                w(0.0, 0.4 * a, 1.1, 1.0),
                w(0.8 * a, 0.3 * a, 0.6, 2.0),
                w(-1.2 * a, 0.0, 0.9, 3.0),
            ];
        }
        let y = match &self.path {
            Some(p) => p.get((t * 1000.0) as usize).or(p.last()).map_or(0.0, |y| *y as f64),
            None => scroll_y(t, self.speed) as f64,
        };
        [(0.0, y); SCROLL_LINES]
    }
}

/// 動きの種類の位置（1 ms ごと、`secs` 秒ぶん。0〜`SCROLL_MAX` px）。`seed` が同じなら同じ動き。
/// - `wheel`: ホイールのように、間合いも段数もばらばらにぐっと動いて、すっと止まる（なめらかスクロールの指数の
///   近づき方、τ = 70 ms）。ときどき向きを変え、ときどき 0.4〜1.2 秒止まる
/// - `jerky`: 速さが 80〜400 ms ごとに急に変わる（−2〜2 倍の速さ、4 回に 1 回は止まる）。端では跳ね返る
pub(crate) fn scroll_path(profile: &str, speed: f64, seed: u64, secs: f64) -> Option<Vec<f32>> {
    let mut x = seed.wrapping_mul(0x9E37_79B9_7F4A_7C15) | 1;
    let mut rand = move || {
        x ^= x << 13;
        x ^= x >> 7;
        x ^= x << 17;
        (x >> 11) as f64 / (1u64 << 53) as f64
    };
    let n = (secs * 1000.0) as usize;
    let mut out = Vec::with_capacity(n);
    match profile {
        "wheel" => {
            let (mut target, mut y, mut next, mut dir) = (0.0f64, 0.0f64, 0.0f64, 1.0f64);
            let notch = (speed * 0.3).max(8.0);
            for ms in 0..n {
                let t = ms as f64 / 1000.0;
                if t >= next {
                    if rand() < 0.2 {
                        dir = -dir;
                    }
                    let notches = if rand() < 0.7 {
                        1.0
                    } else if rand() < 0.7 {
                        2.0
                    } else {
                        3.0
                    };
                    target += dir * notch * notches;
                    if !(0.0..=SCROLL_MAX).contains(&target) {
                        target = target.clamp(0.0, SCROLL_MAX);
                        dir = -dir;
                    }
                    next = t + if rand() < 0.7 { 0.04 + 0.18 * rand() } else { 0.4 + 0.8 * rand() };
                }
                y += (target - y) * (1.0 - (-0.001f64 / 0.07).exp());
                out.push(y as f32);
            }
        }
        "steps" => {
            // ゲームのチャットの履歴のように、ホイール 1 段ごとに一度に跳ぶ（1 段 42.3 px、1〜3 段）。0.3〜0.9 秒おき。
            // `--subpixel` と使うと、跳んだ先が 1/4 px 単位の端数の位置になる
            let (mut y, mut next, mut dir) = (0.0f64, 0.3f64, 1.0f64);
            for ms in 0..n {
                let t = ms as f64 / 1000.0;
                if t >= next {
                    if rand() < 0.25 {
                        dir = -dir;
                    }
                    y += dir * 42.3 * (1.0 + (rand() * 3.0).floor());
                    if !(0.0..=SCROLL_MAX).contains(&y) {
                        y = y.clamp(0.0, SCROLL_MAX);
                        dir = -dir;
                    }
                    next = t + 0.3 + 0.6 * rand();
                }
                out.push(y as f32);
            }
        }
        "jerky" => {
            let (mut y, mut v, mut next) = (0.0f64, 0.0f64, 0.0f64);
            for ms in 0..n {
                let t = ms as f64 / 1000.0;
                if t >= next {
                    v = if rand() < 0.25 { 0.0 } else { (rand() * 2.0 - 1.0) * speed * 2.0 };
                    next = t + 0.08 + 0.32 * rand();
                }
                y += v * 0.001;
                if y < 0.0 {
                    (y, v) = (-y, -v);
                }
                if y > SCROLL_MAX {
                    (y, v) = (2.0 * SCROLL_MAX - y, -v);
                }
                out.push(y as f32);
            }
        }
        _ => return None,
    }
    Some(out)
}

/// 人間らしい動きの下へのずれの上限（px。下のボタンにかからない）
const SCROLL_MAX: f64 = 160.0;
/// `exit` で上へずらす量（px）: いちばん上の行（窓の中身の上端から 24 px）だけが上端から出きる
const EXIT_MAX: f64 = 60.0;
static SCROLL: Mutex<Option<Scroll>> = Mutex::new(None);
/// 行ごとのずれ（1/4 px 単位）
static SCROLL_OFFS: Mutex<[(i32, i32); SCROLL_LINES]> = Mutex::new([(0, 0); SCROLL_LINES]);
/// 見えている行（ビット）と、何回り目か（`appear`）
static SCROLL_SHOWN: Mutex<(u8, u32, [f32; SCROLL_LINES])> =
    Mutex::new(((1 << SCROLL_LINES) - 1, 0, [1.0; SCROLL_LINES]));
/// スクロールの 1 回り（秒）
pub const SCROLL_PERIOD_S: f64 = 3.0;

/// 始めてから `t` 秒の、英文の下へのずれ（px）。
pub fn scroll_y(t: f64, speed: f64) -> i32 {
    if t < 0.0 {
        return 0;
    }
    // 1 回り 3 秒: 1.5 秒のうちに下へ `SCROLL_MAX` まで動いて止まり、次の 1.5 秒で戻って止まる。振れ幅は速さに
    // よらない（速さ × 1 秒にすると、速いときに英文が窓の下のボタンの所まで行き、絵が壊れて追えなくなった）
    let p = t.rem_euclid(SCROLL_PERIOD_S);
    let y = if p < 1.5 { (speed * p).min(SCROLL_MAX) } else { (SCROLL_MAX - speed * (p - 1.5)).max(0.0) };
    y.round() as i32
}

/// 1 行を 4 倍の大きさで描いて、なめらかに縮めて `at` に写す（字を 1/4 px 単位の位置に置く。`phase` は 1/4 px 単位の
/// 端数）。ゲームの字は端数の位置に描かれ、動くたびに縁の濃さが変わる（7 Days のチャットの履歴）。
unsafe fn draw_quarter(
    back: windows::Win32::Graphics::Gdi::HDC,
    text: &mut [u16],
    at: (i32, i32),
    phase: (i32, i32),
    pitch: i32,
    h: HWND,
    color: COLORREF,
) {
    use windows::Win32::Graphics::Gdi::{SetStretchBltMode, SetTextColor, StretchBlt, ANTIALIASED_QUALITY, HALFTONE};
    let font = CreateFontW(
        -(14.0 * 4.0 * geom::scale(h)).round() as i32,
        0,
        0,
        0,
        FW_NORMAL.0 as i32,
        0,
        0,
        0,
        DEFAULT_CHARSET,
        OUT_DEFAULT_PRECIS,
        CLIP_DEFAULT_PRECIS,
        ANTIALIASED_QUALITY,
        0,
        w!("Segoe UI"),
    );
    let big = CreateCompatibleDC(Some(back));
    let old_font = SelectObject(big, font.into());
    let mut m = RECT::default();
    DrawTextW(big, text, &mut m, DT_LEFT | DT_SINGLELINE | DT_CALCRECT);
    let (w4, h4) = ((m.right / 4 + 2) * 4, (pitch + 1) * 4);
    let bmp = CreateCompatibleBitmap(back, w4, h4);
    let old_bmp = SelectObject(big, bmp.into());
    let bg = CreateSolidBrush(COLORREF(TARGET_BG));
    FillRect(big, &RECT { left: 0, top: 0, right: w4, bottom: h4 }, bg);
    let _ = DeleteObject(bg.into());
    SetBkMode(big, TRANSPARENT);
    SetTextColor(big, color);
    let mut r = RECT { left: phase.0, top: phase.1, right: w4, bottom: h4 };
    DrawTextW(big, text, &mut r, DT_LEFT | DT_SINGLELINE);
    SetStretchBltMode(back, HALFTONE);
    let _ = StretchBlt(back, at.0, at.1, w4 / 4, h4 / 4, Some(big), 0, 0, w4, h4, SRCCOPY);
    SelectObject(big, old_bmp);
    let _ = DeleteObject(bmp.into());
    SelectObject(big, old_font);
    let _ = DeleteObject(font.into());
    let _ = DeleteDC(big);
}

/// GDI で描く英文のずれ（px）。試験から EV_SHIFT で、ずらす・戻すを切り替える（窓の中身だけが動く）
/// 出てから固まる長さ（ms。`selftest-target --hang-ms N --hang-after-ms M`。0 なら固まらない）
static HANG_AT_START_MS: std::sync::atomic::AtomicU64 = std::sync::atomic::AtomicU64::new(0);
static SHIFTED: std::sync::atomic::AtomicBool = std::sync::atomic::AtomicBool::new(false);
/// GDI で描く英文を上へずらして、最初の行の上半分を窓の中身の外へ出す（EV_EDGE で切り替える）
static AT_EDGE: std::sync::atomic::AtomicBool = std::sync::atomic::AtomicBool::new(false);

/// 中身をずらす量（px）: 斜め。動きの段が縦横 ±48 px の中で探すので、その中に収める
fn content_shift(h: HWND) -> (i32, i32) {
    let s = geom::scale(h);
    ((24.0 * s).round() as i32, (12.0 * s).round() as i32)
}

/// 端へのスクロールの量（px）: 上へ。最初の行（窓の中身の上から 24 px）の上半分ほどが窓の中身の外へ出る
fn edge_shift(h: HWND) -> (i32, i32) {
    (0, -(24 + (9.0 * geom::scale(h)).round() as i32))
}

pub fn target() -> i32 {
    // 動きの試し: `selftest-target --scroll 速さ --start-after ms --log ファイル`
    let args: Vec<String> = std::env::args().skip(2).collect();
    let arg = |name: &str| args.iter().position(|a| a == name).and_then(|i| args.get(i + 1)).cloned();
    if let (Some(speed), Some(log)) = (arg("--scroll").and_then(|v| v.parse::<f64>().ok()), arg("--log")) {
        let after = Duration::from_millis(arg("--start-after").and_then(|v| v.parse().ok()).unwrap_or(5000));
        let seed = arg("--seed").and_then(|v| v.parse().ok()).unwrap_or(1);
        let profile = arg("--profile").unwrap_or_else(|| "triangle".into());
        let path = scroll_path(&profile, speed, seed, 120.0);
        let rows = arg("--rows").and_then(|v| v.parse().ok()).unwrap_or(0);
        EXTRA_ROWS.store(rows, std::sync::atomic::Ordering::Relaxed);
        if let Ok(mut f) = std::fs::File::create(log) {
            use std::io::Write;
            let start_100ns = crate::lag::now_100ns() + after.as_nanos() as i64 / 100;
            let _ = writeln!(f, "start {start_100ns} {speed}");
            if let Ok(mut s) = SCROLL.lock() {
                let busy = args.iter().any(|a| a == "--busy");
                let subpixel = args.iter().any(|a| a == "--subpixel");
                *s = Some(Scroll { speed, start: Instant::now() + after, log: f, profile, busy, subpixel, path });
            }
            unsafe {
                windows::Win32::Media::timeBeginPeriod(1);
            }
        }
    }
    unsafe {
        let open = |name| OpenEventW(SYNCHRONIZATION_SYNCHRONIZE | EVENT_MODIFY_STATE, false, name).unwrap_or_default();
        EVENTS = (open(EV_HANG), open(EV_RAISE), open(EV_SHIFT), open(EV_EDGE), open(EV_ANIMATE));
        let Ok(instance) = GetModuleHandleW(None) else { return 1 };
        let wc = WNDCLASSEXW {
            cbSize: std::mem::size_of::<WNDCLASSEXW>() as u32,
            lpfnWndProc: Some(target_proc),
            hInstance: instance.into(),
            hCursor: LoadCursorW(None, IDC_ARROW).unwrap_or_default(),
            lpszClassName: TARGET_CLASS,
            ..Default::default()
        };
        RegisterClassExW(&wc);
        // 試し用の仮想の画面があれば、その上に出す（KASANE_TEST_AT。無ければ主画面の 260,220）
        let origin = crate::replay::test_screen_at()
            .and_then(|v| {
                let xy: Vec<i32> = v.split(',').filter_map(|x| x.parse().ok()).collect();
                (xy.len() == 2).then(|| (xy[0] + 60, xy[1] + 60))
            })
            .unwrap_or((260, 220));
        // 窓の大きさ（`--size 幅x高さ`。動きの試し）
        let size = arg("--size")
            .and_then(|v| v.split_once('x').and_then(|(w, h)| Some((w.parse().ok()?, h.parse().ok()?))))
            .unwrap_or((900, 560));
        let Ok(h) = CreateWindowExW(
            WS_EX_LEFT,
            TARGET_CLASS,
            w!("kasane selftest target"),
            WS_OVERLAPPEDWINDOW,
            origin.0,
            origin.1,
            size.0,
            size.1,
            None,
            None,
            Some(instance.into()),
            None,
        ) else {
            return 1;
        };
        // 足した行と重なるので、部品は置かない
        if EXTRA_ROWS.load(std::sync::atomic::Ordering::Relaxed) == 0 {
            add_controls(h, instance.into());
        }
        // 独立診断からの起動時だけ、親が native crash で終了しても最前面の窓を残さない。
        if let Some(pid) = arg("--parent-pid").and_then(|v| v.parse::<u32>().ok()) {
            use windows::Win32::System::Threading::{OpenProcess, INFINITE, PROCESS_SYNCHRONIZE};
            let Ok(parent) = OpenProcess(PROCESS_SYNCHRONIZE, false, pid) else { return 1 };
            let (handle, target) = (parent.0 as isize, h.0 as isize);
            std::thread::spawn(move || {
                let parent = HANDLE(handle as *mut _);
                if WaitForSingleObject(parent, INFINITE) == WAIT_OBJECT_0 {
                    let _ = PostMessageW(Some(HWND(target as *mut _)), WM_CLOSE, WPARAM(0), LPARAM(0));
                }
                let _ = CloseHandle(parent);
            });
        }
        let _ = ShowWindow(h, SW_SHOWNOACTIVATE);
        SetTimer(Some(h), 1, 10, None);
        if let Some(ms) = arg("--hang-ms").and_then(|v| v.parse::<u64>().ok()) {
            HANG_AT_START_MS.store(ms, std::sync::atomic::Ordering::Relaxed);
            let after = arg("--hang-after-ms").and_then(|v| v.parse::<u32>().ok()).unwrap_or(500);
            SetTimer(Some(h), 2, after, None);
        }
        let mut msg = MSG::default();
        while GetMessageW(&mut msg, None, 0, 0).as_bool() {
            let _ = TranslateMessage(&msg);
            DispatchMessageW(&msg);
        }
    }
    0
}

/// UIA で読める英語の部品（ラベル・ボタン・チェックボックス）。下半分の左側に置く
/// （上の画素の確認に使う場所とは重ならない）。
pub const CONTROL_TEXTS: [&str; 5] =
    ["Save changes to Untitled?", "Save", "Don't Save", "Cancel", "Don't show this again"];

unsafe fn add_controls(parent: HWND, instance: HINSTANCE) {
    let mut c = RECT::default();
    let _ = GetClientRect(parent, &mut c);
    let s = geom::scale(parent);
    let px = |v: f32| (v * s).round() as i32;
    let font = CreateFontW(
        -px(12.0),
        0,
        0,
        0,
        FW_NORMAL.0 as i32,
        0,
        0,
        0,
        DEFAULT_CHARSET,
        OUT_DEFAULT_PRECIS,
        CLIP_DEFAULT_PRECIS,
        CLEARTYPE_QUALITY,
        0,
        w!("Segoe UI"),
    );
    let y0 = (c.bottom as f32 * 0.62) as i32;
    let items: [(PCWSTR, PCWSTR, u32, i32, i32, i32); 5] = [
        (w!("STATIC"), w!("Save changes to Untitled?"), 0, px(24.0), y0, px(260.0)),
        (w!("BUTTON"), w!("Save"), BS_PUSHBUTTON as u32, px(24.0), y0 + px(34.0), px(88.0)),
        (w!("BUTTON"), w!("Don't Save"), BS_PUSHBUTTON as u32, px(120.0), y0 + px(34.0), px(88.0)),
        (w!("BUTTON"), w!("Cancel"), BS_PUSHBUTTON as u32, px(216.0), y0 + px(34.0), px(88.0)),
        (w!("BUTTON"), w!("Don't show this again"), BS_AUTOCHECKBOX as u32, px(24.0), y0 + px(72.0), px(220.0)),
    ];
    // ユーザーが打った文字の代わり: 入力欄（UIA の Edit）。読まない・訳さない（OCR でも）。右の中ほどに置く
    // （ほかの訳が右・下へ伸ばす所にかからないように）
    let edit_x = (c.right as f32 * 0.6) as i32;
    let edit_y = (c.bottom as f32 * 0.42) as i32;
    if let Ok(ctl) = CreateWindowExW(
        WS_EX_CLIENTEDGE,
        w!("EDIT"),
        w!("Typed by the user"),
        WS_CHILD | WS_VISIBLE,
        edit_x,
        edit_y,
        px(220.0),
        px(26.0),
        Some(parent),
        None,
        Some(instance),
        None,
    ) {
        SendMessageW(ctl, WM_SETFONT, Some(WPARAM(font.0 as usize)), Some(LPARAM(1)));
    }
    // パスワード欄（UIA の Edit で IsPassword）。入力欄のすぐ下。伏せ字で見える
    if let Ok(ctl) = CreateWindowExW(
        WS_EX_CLIENTEDGE,
        w!("EDIT"),
        w!("Not a real secret"),
        WS_CHILD | WS_VISIBLE | WINDOW_STYLE(ES_PASSWORD as u32),
        edit_x,
        edit_y + px(34.0),
        px(220.0),
        px(26.0),
        Some(parent),
        None,
        Some(instance),
        None,
    ) {
        SendMessageW(ctl, WM_SETFONT, Some(WPARAM(font.0 as usize)), Some(LPARAM(1)));
    }
    for (class, text, style, x, y, w) in items {
        if let Ok(ctl) = CreateWindowExW(
            WINDOW_EX_STYLE(0),
            class,
            text,
            WS_CHILD | WS_VISIBLE | WINDOW_STYLE(style),
            x,
            y,
            w,
            px(26.0),
            Some(parent),
            None,
            Some(instance),
            None,
        ) {
            SendMessageW(ctl, WM_SETFONT, Some(WPARAM(font.0 as usize)), Some(LPARAM(1)));
        }
    }
}

unsafe extern "system" fn target_proc(h: HWND, m: u32, w: WPARAM, l: LPARAM) -> LRESULT {
    match m {
        WM_PAINT => {
            let mut ps = PAINTSTRUCT::default();
            let dc = BeginPaint(h, &mut ps);
            let mut r = RECT::default();
            let _ = GetClientRect(h, &mut r);
            // UIA からは読めない文字（OCR で読む）。ふつうの UI と同じくらいの大きさで描く
            let font = CreateFontW(
                -(14.0 * geom::scale(h)).round() as i32,
                0,
                0,
                0,
                FW_NORMAL.0 as i32,
                0,
                0,
                0,
                DEFAULT_CHARSET,
                OUT_DEFAULT_PRECIS,
                CLIP_DEFAULT_PRECIS,
                CLEARTYPE_QUALITY,
                0,
                w!("Segoe UI"),
            );
            // 地が動き続ける帯と、その上の英文。別の絵に描いてから 1 回で写し、窓の地を塗るときは帯を除く
            // （ゲームと同じく、描きかけの帯が取り込まれないように）
            let band = BAND.load(std::sync::atomic::Ordering::Relaxed);
            let since = BAND_SINCE.lock().ok().and_then(|t| *t).map_or(0, |t| t.elapsed().as_millis() as u64);
            if band != 0 {
                let b = band_rect(h);
                let (bw, bh) = (b.right - b.left, b.bottom - b.top);
                let mem = CreateCompatibleDC(Some(dc));
                let bmp = CreateCompatibleBitmap(dc, bw, bh);
                let old_bmp = SelectObject(mem, bmp.into());
                // 地: 色が少しずつ大きく変わり続ける（BAND_EVERY_MS ごとに 8 ずつ、165〜245 を行き来する。
                // 3D の場面の代わり。模様の地は Windows の OCR がばらばらに読むので、一様な色にする）
                let phase = ((since / BAND_EVERY_MS) as i32 * 8).rem_euclid(160);
                let v = (165 + if phase < 80 { phase } else { 160 - phase }) as u32;
                let br = CreateSolidBrush(COLORREF(v | (v.saturating_sub(10) << 8) | (v.saturating_sub(25) << 16)));
                FillRect(mem, &RECT { left: 0, top: 0, right: bw, bottom: bh }, br);
                let _ = DeleteObject(br.into());
                SetBkMode(mem, TRANSPARENT);
                let old_font = SelectObject(mem, font.into());
                if band == 3 {
                    // 中央揃えの 2 行（ゲームの対話と同じく、行送りは字の高さの 1.15 倍ほどに詰める）
                    let s = geom::scale(h);
                    let (top, pitch) = ((5.0 * s) as i32, (16.0 * s).round() as i32);
                    for (k, text) in PARAGRAPH_LINES.iter().enumerate() {
                        let mut line: Vec<u16> = text.encode_utf16().collect();
                        let y = top + k as i32 * pitch;
                        let mut tr = RECT { left: 0, top: y, right: bw, bottom: y + pitch + 4 };
                        DrawTextW(mem, &mut line, &mut tr, DT_CENTER);
                    }
                } else {
                    let line = if band == 1 {
                        HUD_TEXT.to_string()
                    } else {
                        TYPED_TEXT.chars().take((since / TYPE_EVERY_MS) as usize + 1).collect()
                    };
                    let mut line: Vec<u16> = line.encode_utf16().collect();
                    let mut tr = RECT { left: 8, top: band_text_top(h), right: bw, bottom: bh };
                    DrawTextW(mem, &mut line, &mut tr, DT_LEFT);
                }
                SelectObject(mem, old_font);
                let _ = BitBlt(dc, b.left, b.top, bw, bh, Some(mem), 0, 0, SRCCOPY);
                SelectObject(mem, old_bmp);
                let _ = DeleteObject(bmp.into());
                let _ = DeleteDC(mem);
                let _ = ExcludeClipRect(dc, b.left, b.top, b.right, b.bottom);
            }
            // 裏で描いてから 1 回で写す（描きかけの絵が取り込みに写らないように: 動きの試しで、地だけ塗って字がまだの
            // 絵を取り込み、訳が一斉に隠れた）。帯の所は、窓の dc の切り抜きで写さない
            let (cw, chh) = (r.right - r.left, r.bottom - r.top);
            let back = CreateCompatibleDC(Some(dc));
            let back_bmp = CreateCompatibleBitmap(dc, cw, chh);
            let old_back = SelectObject(back, back_bmp.into());
            let bg = CreateSolidBrush(COLORREF(TARGET_BG));
            FillRect(back, &r, bg);
            let _ = DeleteObject(bg.into());
            if band != 0 {
                // 字のある所から離れた所で白黒が入れ替わる四角（窓全体が止まらない）
                let br =
                    CreateSolidBrush(COLORREF(if (since / BAND_EVERY_MS) % 2 == 0 { 0x00202020 } else { 0x00f8f8f8 }));
                FillRect(back, &busy_rect(h), br);
                let _ = DeleteObject(br.into());
            }
            SetBkMode(back, TRANSPARENT);
            let old = SelectObject(back, font.into());
            let mut text: Vec<u16> = GDI_TEXT.encode_utf16().collect();
            let (dx, dy) = if SHIFTED.load(std::sync::atomic::Ordering::Relaxed) {
                content_shift(h)
            } else if AT_EDGE.load(std::sync::atomic::Ordering::Relaxed) {
                edge_shift(h)
            } else {
                (0, 0)
            };
            let scrolling = SCROLL.lock().is_ok_and(|s| s.is_some());
            let offs = SCROLL_OFFS.lock().map(|o| *o).unwrap_or_default();
            let (mask, cycle, prog) = SCROLL_SHOWN.lock().map(|s| *s).unwrap_or_default();
            let (profile, busy, since_start, subpixel) = SCROLL
                .lock()
                .ok()
                .and_then(|s| {
                    s.as_ref().map(|s| (s.profile.clone(), s.busy, s.start.elapsed().as_millis() as u64, s.subpixel))
                })
                .unwrap_or_default();
            if busy {
                // 字から離れた隅で、60 ms ごとに白黒が入れ替わる四角（窓全体が落ち着かない）
                let br = CreateSolidBrush(COLORREF(if (since_start / BAND_EVERY_MS) % 2 == 0 {
                    0x00202020
                } else {
                    0x00f8f8f8
                }));
                FillRect(back, &busy_rect(h), br);
                let _ = DeleteObject(br.into());
            }
            r.left += 24 + dx;
            r.top += 24 + dy;
            if scrolling {
                // 動きの試し: 行ごとに、その行のずれで描く（行送りは字の高さ）
                let mut probe: Vec<u16> = "Ag".encode_utf16().collect();
                let mut m = RECT::default();
                DrawTextW(back, &mut probe, &mut m, DT_LEFT | DT_CALCRECT);
                let pitch = m.bottom - m.top;
                let mut slot = 0;
                for (k, line) in GDI_TEXT.split('\n').enumerate() {
                    if line.is_empty() {
                        continue;
                    }
                    let j = slot.min(SCROLL_LINES - 1);
                    let (qx, qy) = offs[j];
                    let (ox, oy) = (qx.div_euclid(4), qy.div_euclid(4));
                    slot += 1;
                    if prog[j] <= 0.0 {
                        continue;
                    }
                    let line = if is_scene(&profile) {
                        APPEAR_TEXTS[(cycle as usize * SCROLL_LINES + j) % APPEAR_TEXTS.len()]
                    } else {
                        line
                    };
                    // 打たれている途中は頭の字だけ、ふわっと出る途中は地との間の色で
                    let n = line.chars().count();
                    let line: String = if profile == "type" {
                        line.chars().take((n as f32 * prog[j]).round() as usize).collect()
                    } else {
                        line.to_string()
                    };
                    let a = if profile == "fade" { prog[j] } else { 1.0 };
                    let mix = |shift: u32| (((TARGET_BG >> shift) & 0xff) as f32 * (1.0 - a)).round() as u32;
                    windows::Win32::Graphics::Gdi::SetTextColor(
                        back,
                        COLORREF(mix(0) | (mix(8) << 8) | (mix(16) << 16)),
                    );
                    let mut one: Vec<u16> = line.encode_utf16().collect();
                    let top = r.top + k as i32 * pitch + oy;
                    if subpixel {
                        let color = COLORREF(mix(0) | (mix(8) << 8) | (mix(16) << 16));
                        let phase = (qx.rem_euclid(4), qy.rem_euclid(4));
                        draw_quarter(back, &mut one, (r.left + ox, top), phase, pitch, h, color);
                    } else {
                        let mut lr = RECT { left: r.left + ox, top, right: r.right + ox, bottom: top + pitch };
                        DrawTextW(back, &mut one, &mut lr, DT_LEFT | DT_SINGLELINE);
                    }
                    windows::Win32::Graphics::Gdi::SetTextColor(back, COLORREF(0));
                }
                // 足した行は、最後の行と同じずれで動く。下へ動いても窓に残るよう、動く分（200 px）を空けておく
                let (qx, qy) = offs[SCROLL_LINES - 1];
                let first = (r.left + qx.div_euclid(4), r.top + 6 * pitch + qy.div_euclid(4));
                let area = (cw - 48, chh - 48 - 6 * pitch - 200);
                let extra = EXTRA_ROWS.load(std::sync::atomic::Ordering::Relaxed);
                for (i, (x, y)) in extra_rows(extra, area, (14 * pitch, pitch * 7 / 4)).into_iter().enumerate() {
                    let line = format!("{} ({})", APPEAR_TEXTS[i % APPEAR_TEXTS.len()], i + 1);
                    let mut one: Vec<u16> = line.encode_utf16().collect();
                    let (x, y) = (first.0 + x, first.1 + y);
                    let mut lr = RECT { left: x, top: y, right: x + 14 * pitch, bottom: y + pitch };
                    DrawTextW(back, &mut one, &mut lr, DT_LEFT | DT_SINGLELINE);
                }
            } else {
                DrawTextW(back, &mut text, &mut r, DT_LEFT | DT_WORDBREAK);
            }
            SelectObject(back, old);
            let _ = DeleteObject(font.into());
            let _ = BitBlt(dc, 0, 0, cw, chh, Some(back), 0, 0, SRCCOPY);
            SelectObject(back, old_back);
            let _ = DeleteObject(back_bmp.into());
            let _ = DeleteDC(back);
            let _ = EndPaint(h, &ps);
            if let Ok(mut s) = SCROLL.lock() {
                if let Some(s) = s.as_mut() {
                    use std::io::Write;
                    let xy: Vec<String> =
                        offs.iter().map(|(x, y)| format!("{} {}", *x as f32 / 4.0, *y as f32 / 4.0)).collect();
                    let _ = writeln!(s.log, "{} {} {mask} {cycle}", crate::lag::now_100ns(), xy.join(" "));
                }
            }
            LRESULT(0)
        }
        WM_TIMER if w.0 == 2 => {
            // 出て、描き終えたあとで固まる（UIA が答えない窓の代わり。応答なしの窓に差し替わらないよう ghosting は切る）
            let _ = KillTimer(Some(h), 2);
            windows::Win32::UI::WindowsAndMessaging::DisableProcessWindowsGhosting();
            std::thread::sleep(Duration::from_millis(HANG_AT_START_MS.load(std::sync::atomic::Ordering::Relaxed)));
            LRESULT(0)
        }
        WM_TIMER => {
            let scrolled = SCROLL.lock().ok().and_then(|s| {
                s.as_ref().map(|s| {
                    let t = Instant::now().checked_duration_since(s.start).map_or(-1.0, |d| d.as_secs_f64());
                    // 1/4 px 単位にする（端数の位置に置かないときは px にそろえる）
                    let q = |v: f64| if s.subpixel { (v * 4.0).round() as i32 } else { v.round() as i32 * 4 };
                    let offs = s.offsets(t).map(|(x, y)| (q(x), q(y)));
                    (offs, s.shown(t), s.busy)
                })
            });
            if let Some((offs, shown, busy)) = scrolled {
                if busy {
                    let b = busy_rect(h);
                    let _ = InvalidateRect(Some(h), Some(&b), false);
                }
                let changed = SCROLL_OFFS.lock().is_ok_and(|mut o| std::mem::replace(&mut *o, offs) != offs)
                    | SCROLL_SHOWN.lock().is_ok_and(|mut s| std::mem::replace(&mut *s, shown) != shown);
                if changed {
                    // 英文の所だけを、地を消さずに描き直す（窓全体を消して描くと、取り込みに描きかけの絵が写り、
                    // 動かないボタンの訳まで隠れた）
                    let mut c = RECT::default();
                    let _ = GetClientRect(h, &mut c);
                    let area = RECT { bottom: (c.bottom as f32 * 0.6) as i32, ..c };
                    let _ = InvalidateRect(Some(h), Some(&area), false);
                }
            }
            let (hang, raise, shift, edge, animate) = EVENTS;
            if !animate.is_invalid() && WaitForSingleObject(animate, 0) == WAIT_OBJECT_0 {
                let _ = ResetEvent(animate);
                let next = (BAND.load(std::sync::atomic::Ordering::Relaxed) + 1) % 4;
                BAND.store(next, std::sync::atomic::Ordering::Relaxed);
                if let Ok(mut t) = BAND_SINCE.lock() {
                    *t = Some(Instant::now());
                }
                let _ = InvalidateRect(Some(h), None, true);
            } else if BAND.load(std::sync::atomic::Ordering::Relaxed) != 0 {
                let (b, busy) = (band_rect(h), busy_rect(h));
                let _ = InvalidateRect(Some(h), Some(&b), false);
                let _ = InvalidateRect(Some(h), Some(&busy), false);
            }
            if !hang.is_invalid() && WaitForSingleObject(hang, 0) == WAIT_OBJECT_0 {
                let _ = ResetEvent(hang);
                std::thread::sleep(Duration::from_millis(HANG_MS));
            }
            if !raise.is_invalid() && WaitForSingleObject(raise, 0) == WAIT_OBJECT_0 {
                let _ = ResetEvent(raise);
                // ユーザーが対象を選ぶ代わりなので、非アクティブのまま順序だけ変えるのではなく
                // activation も要求する。OS が拒否した場合は overlay の追従失敗と区別できるよう記録する。
                let activated = SetForegroundWindow(h).as_bool();
                let positioned = SetWindowPos(h, Some(HWND_TOP), 0, 0, 0, 0, SWP_NOMOVE | SWP_NOSIZE | SWP_NOACTIVATE);
                if !activated || positioned.is_err() {
                    println!(
                        "    対象の前面要求: activated={activated} position={positioned:?} foreground={:?}",
                        GetForegroundWindow()
                    );
                }
            }
            if !shift.is_invalid() && WaitForSingleObject(shift, 0) == WAIT_OBJECT_0 {
                let _ = ResetEvent(shift);
                SHIFTED.fetch_xor(true, std::sync::atomic::Ordering::Relaxed);
                let _ = InvalidateRect(Some(h), None, true);
            }
            if !edge.is_invalid() && WaitForSingleObject(edge, 0) == WAIT_OBJECT_0 {
                let _ = ResetEvent(edge);
                AT_EDGE.fetch_xor(true, std::sync::atomic::Ordering::Relaxed);
                let _ = InvalidateRect(Some(h), None, true);
            }
            LRESULT(0)
        }
        WM_DESTROY => {
            PostQuitMessage(0);
            LRESULT(0)
        }
        _ => DefWindowProcW(h, m, w, l),
    }
}

// ---- テストの本体 ----

unsafe extern "system" fn cover_proc(h: HWND, m: u32, w: WPARAM, l: LPARAM) -> LRESULT {
    if m == WM_PAINT {
        let mut ps = PAINTSTRUCT::default();
        let dc = BeginPaint(h, &mut ps);
        let mut r = RECT::default();
        let _ = GetClientRect(h, &mut r);
        let br = CreateSolidBrush(COLORREF(COVER_BG));
        FillRect(dc, &r, br);
        let _ = DeleteObject(br.into());
        let _ = EndPaint(h, &ps);
        return LRESULT(0);
    }
    DefWindowProcW(h, m, w, l)
}

struct Report {
    rows: Vec<(String, bool, String)>,
}

impl Report {
    fn check(&mut self, name: &str, ok: bool, detail: impl Into<String>) -> bool {
        let detail = detail.into();
        println!("  {} {:<20} {}", if ok { "✓" } else { "✗" }, name, detail);
        self.rows.push((name.into(), ok, detail));
        ok
    }

    /// 確かめられなかった項目（合否に数えない）。
    fn skip(&mut self, name: &str, why: &str) {
        println!("  － {name:<20} 省略: {why}");
    }
}

fn pump(ms: u64) {
    pump_until(ms, || false);
}

/// メッセージを回しながら `done` を待つ。間に合えば true。
pub(crate) fn pump_until(ms: u64, mut done: impl FnMut() -> bool) -> bool {
    let end = Instant::now() + Duration::from_millis(ms);
    let mut msg = MSG::default();
    loop {
        unsafe {
            while PeekMessageW(&mut msg, None, 0, 0, PM_REMOVE).as_bool() {
                let _ = TranslateMessage(&msg);
                DispatchMessageW(&msg);
            }
        }
        if done() {
            return true;
        }
        if Instant::now() >= end {
            return false;
        }
        std::thread::sleep(Duration::from_millis(1));
    }
}

/// `pick` が拾う知らせを待つ。
fn wait_event<T>(ovs: &mut Overlays, ms: u64, mut pick: impl FnMut(&Event) -> Option<T>) -> Option<T> {
    let mut got = None;
    pump_until(ms, || {
        for e in ovs.drain() {
            if got.is_none() {
                got = pick(&e);
            }
        }
        got.is_some()
    });
    got
}

fn window_rect(h: HWND) -> Rect {
    let mut r = RECT::default();
    unsafe {
        let _ = GetWindowRect(h, &mut r);
    }
    Rect { x: r.left, y: r.top, w: r.right - r.left, h: r.bottom - r.top }
}

fn fits(ov: HWND, t: HWND) -> bool {
    geom::frame_bounds(t).is_some_and(|f| window_rect(ov) == f)
}

fn screen_px(x: i32, y: i32) -> u32 {
    unsafe {
        let dc = GetDC(None);
        let c = GetPixel(dc, x, y);
        ReleaseDC(None, dc);
        c.0
    }
}

fn channels(c: u32) -> [i32; 3] {
    [(c & 0xff) as i32, ((c >> 8) & 0xff) as i32, ((c >> 16) & 0xff) as i32]
}

fn near(a: u32, b: u32) -> bool {
    channels(a).iter().zip(channels(b)).all(|(x, y)| (x - y).abs() <= 3)
}

/// 調べる用: 対象より手前にある、見えている窓を上から並べる（題名とクラスだけ）。
fn print_windows_above(t: HWND, ov: HWND) {
    unsafe {
        let mut h = GetTopWindow(None).unwrap_or_default();
        let mut n = 0;
        while !h.is_invalid() && h != t && n < 40 {
            if IsWindowVisible(h).as_bool() {
                let tag = if h == ov { " ← オーバーレイ" } else { "" };
                let ex = GetWindowLongW(h, GWL_EXSTYLE) as u32;
                let owner = GetWindow(h, GW_OWNER).unwrap_or_default();
                let mut r = RECT::default();
                let _ = GetWindowRect(h, &mut r);
                println!(
                    "      上: {}{} topmost={} ex={ex:#x} owner={:?} {} rect=({},{},{},{})",
                    crate::picker::describe(h),
                    tag,
                    ex & WS_EX_TOPMOST.0 != 0,
                    owner.0,
                    crate::picker::process_name(h),
                    r.left,
                    r.top,
                    r.right,
                    r.bottom
                );
                n += 1;
            }
            h = GetWindow(h, GW_HWNDNEXT).unwrap_or_default();
        }
        println!("      （ここまでが対象より上。対象 = {}）", crate::picker::describe(t));
    }
}

/// 合否を決めた時点の前景・重なり・当たり判定。後から前景が変わっても基準画像の状態を追える。
fn window_context(t: HWND, ov: HWND, cover: Option<HWND>, area: Rect) -> String {
    use std::fmt::Write;
    let mut out = format!("      time_100ns={} area={area:?}\n", crate::lag::now_100ns());
    unsafe {
        for (name, h) in [
            ("target", t),
            ("overlay", ov),
            ("cover", cover.unwrap_or_default()),
            ("foreground", GetForegroundWindow()),
        ] {
            if h.is_invalid() {
                continue;
            }
            let ex = GetWindowLongW(h, GWL_EXSTYLE) as u32;
            let _ = writeln!(
                out,
                "      {name}: {h:?} valid={} visible={} iconic={} topmost={} ex={ex:#x} owner={:?} rect={:?} {}",
                IsWindow(Some(h)).as_bool(),
                IsWindowVisible(h).as_bool(),
                IsIconic(h).as_bool(),
                ex & WS_EX_TOPMOST.0 != 0,
                GetWindow(h, GW_OWNER).unwrap_or_default(),
                window_rect(h),
                crate::picker::describe(h)
            );
        }
        if !ov.is_invalid() {
            let _ = writeln!(out, "      z: overlay>target={}", geom::is_above(ov, t));
        }
        if let Some(c) = cover {
            let _ =
                writeln!(out, "      z: cover>overlay={} target>cover={}", geom::is_above(c, ov), geom::is_above(t, c));
        }
        if area.w > 0 && area.h > 0 {
            for (name, x) in
                [("left", area.x + area.w / 4), ("center", area.x + area.w / 2), ("right", area.x + area.w * 3 / 4)]
            {
                let p = POINT { x, y: area.y + area.h / 2 };
                let hit = WindowFromPoint(p);
                let root = GetAncestor(hit, GA_ROOT);
                let _ = writeln!(
                    out,
                    "      hit {name} ({},{}): {hit:?} root={root:?} {}",
                    p.x,
                    p.y,
                    crate::picker::describe(root)
                );
            }
        }
    }
    out
}

fn diagnose_windows(stage: &str, t: HWND, ov: HWND, cover: Option<HWND>, area: Rect) {
    println!("    診断 {stage}:\n{}", window_context(t, ov, cover, area));
    print_windows_above(t, ov);
}

/// 失敗に使った画素そのものを保存する。再取り込みや除外切替で判定時の状態を変えない。
fn save_failure_pixels(stage: &str, area: Rect, images: &[(&str, &[u8])]) {
    let Some(dir) = std::env::var_os("KASANE_SNAPSHOT") else { return };
    if area.w <= 0 || area.h <= 0 {
        return;
    }
    let dir = std::path::PathBuf::from(dir).join(format!(
        "failure-{stage}-{}-{}",
        std::process::id(),
        crate::lag::now_100ns()
    ));
    let saved = (|| -> Result<(), String> {
        std::fs::create_dir_all(&dir).map_err(|e| e.to_string())?;
        for &(name, bgra) in images {
            if bgra.len() != area.w as usize * area.h as usize * 4 {
                return Err(format!("{name}: 画素数 {} が {area:?} と合わない", bgra.len()));
            }
            let file = std::fs::File::create(dir.join(format!("{name}.png"))).map_err(|e| e.to_string())?;
            let mut encoder = png::Encoder::new(file, area.w as u32, area.h as u32);
            encoder.set_color(png::ColorType::Rgb);
            encoder.set_depth(png::BitDepth::Eight);
            let mut writer = encoder.write_header().map_err(|e| e.to_string())?;
            let rgb: Vec<u8> = bgra.as_chunks::<4>().0.iter().flat_map(|p| [p[2], p[1], p[0]]).collect();
            writer.write_image_data(&rgb).map_err(|e| e.to_string())?;
        }
        Ok(())
    })();
    match saved {
        Ok(()) => println!("      比較画像: {}", dir.display()),
        Err(e) => println!("      比較画像を保存できません: {e}"),
    }
}

/// オーバーレイが画面の矩形 `r` に描いている割合。オーバーレイの窓そのものを窓の取り込みで撮って、
/// 透明でない画素を数える（画面がロック中でも、ほかの窓が重なっていても確かめられる）。
/// 対象の窓とオーバーレイをそれぞれ窓の取り込みで撮って重ね、BMP で保存する（見た目の確認用）。
pub(crate) fn snapshot(ovs: &Overlays, t: HWND, ov: HWND, path: &std::path::Path) -> bool {
    ovs.set_excluded_from_capture(t, false);
    pump(220);
    let (th, ovh) = (t.0 as isize, ov.0 as isize);
    let shot = std::thread::spawn(move || {
        let _ = unsafe {
            windows::Win32::System::Com::CoInitializeEx(None, windows::Win32::System::Com::COINIT_MULTITHREADED)
        };
        let why = |what: &str| eprintln!("表示画像: {what}");
        let mut base = crate::wgc::WindowCapture::new(HWND(th as *mut _)).inspect_err(|e| why(&format!("窓を取り込めない {e}"))).ok()?;
        let mut top = crate::wgc::WindowCapture::new(HWND(ovh as *mut _)).inspect_err(|e| why(&format!("訳の層を取り込めない {e}"))).ok()?;
        let b = base.latest().or_else(|| { why("窓の絵が届かない"); None })?;
        let (w, h, origin) = (b.w, b.h, b.origin);
        let mut px = b.bgra.clone();
        let o = top.latest().or_else(|| { why("訳の層の絵が届かない"); None })?;
        let bounds = Rect { x: origin.0, y: origin.1, w: w as i32, h: h as i32 };
        if let Some(over) = o.crop(bounds) {
            // オーバーレイは premultiplied: 下 × (1 − a) + 上
            for (d, s) in px.as_chunks_mut::<4>().0.iter_mut().zip(over.as_chunks::<4>().0) {
                let a = s[3] as u32;
                for k in 0..3 {
                    d[k] = ((d[k] as u32 * (255 - a)) / 255 + s[k] as u32).min(255) as u8;
                }
            }
        }
        Some((w, h, px))
    })
    .join()
    .ok()
    .flatten();
    ovs.set_excluded_from_capture(t, !crate::panel::options().capture);
    if let Some((w, h, px)) = shot {
        let mut f = Vec::with_capacity(54 + px.len());
        f.extend_from_slice(b"BM");
        f.extend_from_slice(&(54 + px.len() as u32).to_le_bytes());
        f.extend_from_slice(&0u32.to_le_bytes());
        f.extend_from_slice(&54u32.to_le_bytes());
        f.extend_from_slice(&40u32.to_le_bytes());
        f.extend_from_slice(&(w as i32).to_le_bytes());
        f.extend_from_slice(&(-(h as i32)).to_le_bytes());
        f.extend_from_slice(&1u16.to_le_bytes());
        f.extend_from_slice(&32u16.to_le_bytes());
        f.extend_from_slice(&[0u8; 24]);
        f.extend_from_slice(&px);
        return std::fs::write(path, f).is_ok();
    }
    false
}

fn overlay_coverage(ovs: &Overlays, t: HWND, ov: HWND, r: Rect) -> f32 {
    // 取り込みから外したままだと撮れないので、撮る間だけ戻す
    ovs.set_excluded_from_capture(t, false);
    pump(220);
    let ovh = ov.0 as isize;
    let px = std::thread::spawn(move || {
        let _ = unsafe {
            windows::Win32::System::Com::CoInitializeEx(None, windows::Win32::System::Com::COINIT_MULTITHREADED)
        };
        let mut cap = crate::wgc::WindowCapture::new(HWND(ovh as *mut _)).ok()?;
        cap.latest()?.crop(r)
    })
    .join()
    .ok()
    .flatten();
    ovs.set_excluded_from_capture(t, !crate::panel::options().capture);
    let Some(px) = px else { return -1.0 };
    let n = (px.len() / 4).max(1);
    let drawn =
        px.as_chunks::<4>().0.iter().filter(|p| p[3] > 16 || p[0] as u32 + p[1] as u32 + p[2] as u32 > 24).count();
    drawn as f32 / n as f32
}

/// `r` の中のオーバーレイの不透明度の平均（0〜1。撮れなければ −1）。
fn overlay_alpha(ovs: &Overlays, t: HWND, ov: HWND, r: Rect) -> f32 {
    ovs.set_excluded_from_capture(t, false);
    pump(220);
    let ovh = ov.0 as isize;
    let px = std::thread::spawn(move || {
        let _ = unsafe {
            windows::Win32::System::Com::CoInitializeEx(None, windows::Win32::System::Com::COINIT_MULTITHREADED)
        };
        let mut cap = crate::wgc::WindowCapture::new(HWND(ovh as *mut _)).ok()?;
        cap.latest()?.crop(r)
    })
    .join()
    .ok()
    .flatten();
    ovs.set_excluded_from_capture(t, !crate::panel::options().capture);
    let Some(px) = px else { return -1.0 };
    let n = (px.len() / 4).max(1);
    px.as_chunks::<4>().0.iter().map(|p| p[3] as f32 / 255.0).sum::<f32>() / n as f32
}

/// 動きの段が、そのずれ（`want` = "dx=.. dy=.. "）で訳をずらしたと記録したか（訳ごと・入れ物ごとのどちらでも）。
fn slid_by(want: &str) -> bool {
    crate::trace::recent(400)
        .iter()
        .any(|e| matches!(e.code, "scroll_move" | "scroll_container") && e.detail.starts_with(want))
}

fn ms_since(t: Instant) -> f64 {
    t.elapsed().as_secs_f64() * 1000.0
}

/// オーバーレイと読み取りのスレッドを始めて、オーバーレイの準備を待つ。
fn start_overlay(ovs: &mut Overlays, readers: &mut Readers, t: HWND) -> Result<(HWND, f64), String> {
    ovs.start(t);
    if let Some(feeder) = ovs.feeder(t) {
        readers.start(t, feeder);
    }
    wait_event(ovs, 3000, |e| match e {
        Event::Ready { overlay, ms, .. } => Some(Ok((HWND(*overlay as *mut _), *ms))),
        Event::Failed { reason, .. } => Some(Err(reason.clone())),
        _ => None,
    })
    .unwrap_or_else(|| Err("3 秒たっても返事がない".into()))
}

pub fn run() -> i32 {
    println!("kasane selftest（自前の窓だけを使います。数秒のあいだ試験用の窓が出ます）");
    let mut rep = Report { rows: Vec::new() };
    unsafe {
        let hang = CreateEventW(None, true, false, EV_HANG).expect("CreateEventW");
        let raise = CreateEventW(None, true, false, EV_RAISE).expect("CreateEventW");
        let shift = CreateEventW(None, true, false, EV_SHIFT).expect("CreateEventW");
        let edge = CreateEventW(None, true, false, EV_EDGE).expect("CreateEventW");
        let animate = CreateEventW(None, true, false, EV_ANIMATE).expect("CreateEventW");
        let instance = GetModuleHandleW(None).expect("GetModuleHandleW");
        let wc = WNDCLASSEXW {
            cbSize: std::mem::size_of::<WNDCLASSEXW>() as u32,
            lpfnWndProc: Some(cover_proc),
            hInstance: instance.into(),
            lpszClassName: COVER_CLASS,
            ..Default::default()
        };
        RegisterClassExW(&wc);

        // テストがどう終わっても（途中で落ちても）試験用の窓のプロセスは片付ける
        let mut child = KillOnDrop(
            std::process::Command::new(std::env::current_exe().expect("current_exe"))
                .arg("selftest-target")
                .spawn()
                .expect("failed to start the target process"),
        );
        let pid = child.id();
        let mut t = HWND::default();
        let found = pump_until(5000, || {
            t = window_of(pid);
            !t.is_invalid()
        });
        if !rep.check("対象の窓", found, if found { "出た" } else { "5 秒たっても出ない" }) {
            return finish(rep, child, hang, raise, None);
        }
        // 試験開始時だけ前面へ。常時最前面にはせず、後の重なり・z 順の試験は通常の窓で行う。
        let _ = ShowWindow(t, SW_RESTORE);
        let _ = SetForegroundWindow(t);
        pump(300);
        let label = window_rect(FindWindowExW(Some(t), None, w!("Static"), None).unwrap_or_default());
        let cancel = window_rect(FindWindowExW(Some(t), None, w!("Button"), w!("Cancel")).unwrap_or_default());
        let baseline_context = window_context(t, HWND::default(), None, label);
        let baseline = capture::grab(label).unwrap_or_default();
        // 画面がロック中などで画面の画素が読めないと、全部黒になる（画面の画素で確かめる項目は省略する）
        let screen_ok = baseline.as_chunks::<4>().0.iter().any(|p| p[0] | p[1] | p[2] != 0);
        if !screen_ok {
            println!("  （画面の画素が読めません。ロック中かもしれません。画面で確かめる項目は省略します）");
        }

        // 翻訳は決まった訳を返す Mock、翻訳メモリはメモリの中だけ（ユーザーのファイルには書かない）
        let translator = match Translator::start("mock") {
            Ok(t) => t,
            Err(why) => {
                rep.check("翻訳の準備", false, why);
                return finish(rep, child, hang, raise, None);
            }
        };
        let mut readers = Readers::new(translator, Arc::new(Mutex::new(Tm::in_memory())));
        // 吹き出しの試験のため、はじめは「伸ばさない」設定にする（縮めるのは標準どおり）。あとで標準に戻し、
        // 同じ訳が空いている所へ伸ばしてその場に描かれることも確かめる
        let standard = crate::panel::options();
        crate::panel::set_options(crate::panel::Options {
            fit: crate::panel::Fit {
                extend: false,
                wrap: false,
                fallback: crate::panel::Fallback::Note,
                ..standard.fit
            },
            ..standard.clone()
        });
        let mut ovs = Overlays::new();
        // ホットキーを押す時にはツールチップ（最前面の小さな窓）が出ていることが多いので、それを再現しておく
        let f0 = geom::frame_bounds(t).unwrap_or_default();
        let tooltip = CreateWindowExW(
            WS_EX_TOPMOST | WS_EX_TOOLWINDOW | WS_EX_NOACTIVATE,
            COVER_CLASS,
            w!("kasane selftest tooltip"),
            WS_POPUP,
            f0.x + f0.w - 260,
            f0.y + 60,
            180,
            28,
            None,
            None,
            Some(instance.into()),
            None,
        )
        .ok();
        if let Some(tip) = tooltip {
            let _ = ShowWindow(tip, SW_SHOWNOACTIVATE);
        }
        pump(100);
        let above_before = GetWindow(t, GW_HWNDPREV).unwrap_or_default();
        let started = Instant::now();
        let (ov, ms) = match start_overlay(&mut ovs, &mut readers, t) {
            Ok(v) => v,
            Err(why) => {
                rep.check("作成", false, why);
                return finish(rep, child, hang, raise, None);
            }
        };
        rep.check("作成", true, format!("{ms:.0} ms"));
        pump(200);
        rep.check("owner", GetWindow(ov, GW_OWNER).unwrap_or_default() == t, "対象の窓が owner");
        rep.check("位置", fits(ov, t), format!("{:?}", window_rect(ov)));

        // UI Automation で対象の部品の文字が読める（本番と同じく別のスレッドで）
        let th = t.0 as isize;
        let scan = std::thread::spawn(move || {
            let h = HWND(th as *mut _);
            let uia = Uia::new().map_err(|e| e.to_string())?;
            uia.scan(h, geom::frame_bounds(h).unwrap_or_default()).map_err(|e| e.to_string())
        })
        .join()
        .unwrap_or_else(|_| Err("読み取りのスレッドが落ちた".into()));
        match scan {
            Ok(scan) => {
                let f = geom::frame_bounds(t).unwrap_or_default();
                let missing: Vec<&str> = crate::selftest::CONTROL_TEXTS
                    .iter()
                    .copied()
                    .filter(|want| {
                        !scan.blocks.iter().any(|b| {
                            let r = b.bounds();
                            b.text == *want
                                && r.x >= f.x
                                && r.y >= f.y
                                && r.x + r.w <= f.x + f.w
                                && r.y + r.h <= f.y + f.h
                        })
                    })
                    .collect();
                rep.check(
                    "UIA で文字が読める",
                    missing.is_empty(),
                    if missing.is_empty() {
                        format!("{} 個（{:.0} ms）", scan.blocks.len(), scan.ms)
                    } else {
                        format!("読めなかった: {missing:?}")
                    },
                );
            }
            Err(why) => {
                rep.check("UIA で文字が読める", false, why);
            }
        }
        // 入力欄とパスワード欄の場所だけの問い合わせ（設定 `protect_inputs`。文字を読む UIA が切でも動く）
        let inputs = std::thread::spawn(move || {
            let h = HWND(th as *mut _);
            let uia = Uia::new().map_err(|e| e.to_string())?;
            let started = Instant::now();
            let found = uia.inputs(h, geom::frame_bounds(h).unwrap_or_default()).map_err(|e| e.to_string())?;
            Ok::<_, String>((found, started.elapsed()))
        })
        .join()
        .unwrap_or_else(|_| Err("問い合わせのスレッドが落ちた".into()));
        let first_edit = FindWindowExW(Some(t), None, w!("Edit"), None).unwrap_or_default();
        let edit_box = window_rect(first_edit);
        let password_box = window_rect(FindWindowExW(Some(t), Some(first_edit), w!("Edit"), None).unwrap_or_default());
        let has = |found: &[(Rect, &str)], kind: &str, want: Rect| {
            found.iter().any(|(r, k)| {
                let c = geom::clip(*r, want);
                *k == kind && want.w > 0 && c.w * c.h * 2 >= want.w * want.h
            })
        };
        match inputs {
            Ok((found, took)) => rep.check(
                "入力欄とパスワード欄の場所",
                has(&found, "input", edit_box) && has(&found, "password", password_box),
                format!("{} 個（{:.1} ms）", found.len(), took.as_secs_f64() * 1000.0),
            ),
            Err(why) => rep.check("入力欄とパスワード欄の場所", false, why),
        };
        // もとから上にあった窓が消えていれば（ツールチップなど）比べない
        let still_there = !above_before.is_invalid() && IsWindow(Some(above_before)).as_bool();
        // 窓の取り込み（WGC）の絵の位置が画面と合う: 切り出したラベルが、画面から読んだラベルと同じ
        if screen_ok {
            let th = t.0 as isize;
            let wgc_label = std::thread::spawn(move || {
                let _ = windows::Win32::System::Com::CoInitializeEx(
                    None,
                    windows::Win32::System::Com::COINIT_MULTITHREADED,
                );
                let mut cap = crate::wgc::WindowCapture::new(HWND(th as *mut _)).map_err(|e| e.to_string())?;
                let frame = cap.latest().ok_or("絵が届かない")?;
                let px =
                    frame.crop(label).ok_or_else(|| format!("ラベルが絵の外 {:?} / {:?}", label, frame.bounds()))?;
                Ok::<_, String>((px, frame.bounds(), frame.time))
            })
            .join()
            .unwrap_or_else(|_| Err("取り込みのスレッドが落ちた".into()));
            match wgc_label {
                Ok((px, bounds, time)) => {
                    let d = capture::diff_ratio(&px, &baseline);
                    if !rep.check(
                        "窓の取り込みの位置",
                        d < 0.01,
                        format!("画面から読んだラベルとの違い {:.1}%", d * 100.0),
                    ) {
                        println!(
                            "    基準の取り込み時:\n{baseline_context}    WGC: bounds={bounds:?} time_100ns={time}"
                        );
                        diagnose_windows("capture-position", t, ov, tooltip, label);
                        save_failure_pixels(
                            "capture-position",
                            label,
                            &[("baseline-desktop", &baseline), ("window", &px)],
                        );
                    }
                }
                Err(why) => {
                    rep.check("窓の取り込みの位置", false, why);
                    println!("    基準の取り込み時:\n{baseline_context}");
                    diagnose_windows("capture-position", t, ov, tooltip, label);
                }
            }
        } else {
            rep.skip("窓の取り込みの位置", "画面の画素が読めない");
        }
        let z_ok = geom::is_above(ov, t) && (!still_there || geom::is_above(above_before, ov));
        if !rep.check("z 順（作成時）", z_ok, "対象のすぐ上（もとから上にあった窓より下）") {
            print_windows_above(t, ov);
        }
        if let Some(tip) = tooltip {
            let _ = DestroyWindow(tip);
        }

        // 訳が出る（部品 5 つ: ラベル・ボタン 3 つ・チェックボックス）
        let shown = wait_event(&mut ovs, 8000, |e| match e {
            Event::Shown { count, .. } if *count >= CONTROL_TEXTS.len() => Some(*count),
            _ => None,
        });
        rep.check(
            "訳が出る",
            shown.is_some(),
            match shown {
                Some(n) => format!("{n} 個（選んでから {:.0} ms）", ms_since(started)),
                None => "8 秒たっても 5 個そろわない".into(),
            },
        );

        // 画面の見た目（読むのは自前の窓の中の画素だけ）
        let d = overlay_coverage(&ovs, t, ov, label);
        rep.check("訳が重なる", d > 0.05, format!("ラベルの {:.0}% に訳の絵", d * 100.0));
        let c = geom::client_on_screen(t).unwrap_or_default();
        let s = geom::scale(t);
        let empty =
            Rect { x: c.x + (30.0 * s) as i32, y: c.y + c.h * 2 / 5, w: (40.0 * s) as i32, h: (40.0 * s) as i32 };
        let d = overlay_coverage(&ovs, t, ov, empty);
        rep.check("訳の外は透ける", (0.0..0.001).contains(&d), format!("何もない所の {:.1}% に絵", d * 100.0));
        // GDI で描いた文字（UIA からは読めない）にも、OCR で訳が重なる
        let gdi = Rect { x: c.x + 24, y: c.y + 24, w: (420.0 * s) as i32, h: (5.0 * 20.0 * s) as i32 };
        let ocr_started = Instant::now();
        let mut d = 0.0;
        while ocr_started.elapsed() < Duration::from_secs(8) {
            d = overlay_coverage(&ovs, t, ov, gdi);
            if d > 0.05 {
                break;
            }
            pump(300);
        }
        rep.check(
            "OCR の文字も訳す",
            d > 0.05,
            format!("GDI で描いた文字の {:.0}% に訳の絵（{:.0} ms）", d * 100.0, ms_since(ocr_started)),
        );
        // 入力欄の文字（ユーザーが打った文字）は、OCR で読めても訳さない
        let edit = FindWindowExW(Some(t), None, w!("Edit"), None).map(window_rect).unwrap_or_default();
        let d = overlay_coverage(&ovs, t, ov, edit);
        rep.check(
            "入力欄は訳さない",
            edit.w > 0 && (0.0..0.01).contains(&d),
            format!("入力欄の {:.1}% に訳の絵", d * 100.0),
        );
        let first_edit = FindWindowExW(Some(t), None, w!("Edit"), None).unwrap_or_default();
        let password = window_rect(FindWindowExW(Some(t), Some(first_edit), w!("Edit"), None).unwrap_or_default());
        let d = overlay_coverage(&ovs, t, ov, password);
        rep.check(
            "パスワード欄は訳さない",
            password.w > 0 && (0.0..0.01).contains(&d),
            format!("パスワード欄の {:.1}% に訳の絵", d * 100.0),
        );
        // 取り込みから外すと、画面の画素には対象そのものが写る（背景はここから読む）
        if screen_ok {
            // overlay_coverage は除外を非同期で戻す。適用と DWM の更新より前に BitBlt すると、
            // 訳が写った直前の画像を読み、除外の不具合と取り違える。
            let applied = pump_until(1000, || ovs.feeder(t).is_some_and(|f| f.capture_safe()));
            pump(220);
            let excluded = capture::grab(label).unwrap_or_default();
            let d = capture::diff_ratio(&excluded, &baseline);
            if !rep.check(
                "取り込みから外れる",
                applied && d < 0.01,
                format!("適用 {applied}、重ねる前との違い {:.1}%", d * 100.0),
            ) {
                println!("    基準の取り込み時:\n{baseline_context}");
                diagnose_windows("capture-exclusion", t, ov, None, label);
                println!("      除外の適用済みフラグ: {:?}", ovs.feeder(t).map(|f| f.capture_safe()));
                save_failure_pixels(
                    "capture-exclusion",
                    label,
                    &[("baseline-desktop", &baseline), ("excluded-desktop", &excluded)],
                );
            }
        } else {
            rep.skip("取り込みから外れる", "画面の画素が読めない");
        }

        // 見せ方「訳を重ねる」では、マウスを乗せると原文が見え、外すと訳に戻る（標準の「常に重ねる」では変わらない）
        let before_hover = crate::panel::options();
        crate::panel::set_options(crate::panel::Options { mode: crate::panel::Mode::Replace, ..before_hover.clone() });
        ovs.set_fake_cursor(t, Some((label.x + label.w / 2, label.y + label.h / 2)));
        pump(250);
        let on = overlay_coverage(&ovs, t, ov, label);
        ovs.set_fake_cursor(t, Some((-30000, -30000)));
        pump(250);
        let off = overlay_coverage(&ovs, t, ov, label);
        crate::panel::set_options(before_hover);
        rep.check(
            "マウスで原文が見える",
            (0.0..0.01).contains(&on) && off > 0.05,
            format!("乗せると訳の絵 {:.1}%、外すと {:.0}%", on * 100.0, off * 100.0),
        );

        // 「常に重ねる」で設定 `peek` なら、乗せてすぐは訳のまま、待つと地が薄くなって原文がうっすら見え、外すと戻る
        let before_peek = crate::panel::options();
        crate::panel::set_options(crate::panel::Options {
            mode: crate::panel::Mode::Always,
            peek: true,
            peek_after_ms: 900,
            ..before_peek.clone()
        });
        ovs.set_fake_cursor(t, Some((label.x + label.w / 2, label.y + label.h / 2)));
        pump(60);
        let early = overlay_alpha(&ovs, t, ov, label);
        pump(1100);
        let peeking = overlay_alpha(&ovs, t, ov, label);
        ovs.set_fake_cursor(t, Some((-30000, -30000)));
        pump(450);
        let back = overlay_alpha(&ovs, t, ov, label);
        crate::panel::set_options(before_peek);
        rep.check(
            "乗せて待つと原文がうっすら",
            early > 0.05 && peeking < early * 0.75 && peeking > early * 0.2 && back > early * 0.9,
            format!("乗せてすぐ {:.2}、待つと {:.2}、外すと {:.2}（訳の不透明度の平均）", early, peeking, back),
        );

        // 枠に入らない訳は、マウスを乗せると吹き出しで見える
        // （Mock の訳は、右の空いている所まで使っても元の 1 行に入らない長さ。吹き出しはその下に出る）
        let first = Rect { x: c.x + 24, y: c.y + 24, w: (160.0 * s) as i32, h: (14.0 * s) as i32 };
        let under = Rect { x: c.x + 30, y: first.y + first.h, w: (200.0 * s) as i32, h: (40.0 * s) as i32 };
        ovs.set_fake_cursor(t, Some((first.x + 20, first.y + first.h / 2)));
        pump(300);
        let with = overlay_coverage(&ovs, t, ov, under);
        ovs.set_fake_cursor(t, Some((-30000, -30000)));
        pump(300);
        let without = overlay_coverage(&ovs, t, ov, under);
        rep.check(
            "入らない訳は吹き出しで",
            with - without > 0.15,
            format!("乗せると下の {:.0}%、外すと {:.0}% に絵", with * 100.0, without * 100.0),
        );
        // 標準の設定（縮める・右へ伸ばす・下へ伸ばすを同時に探す）に戻すと、同じ訳は吹き出しにせず、空いている
        // 所へ伸ばしてその場に描く（吹き出しは描き直しで消え、次に読んだときに描き直される）
        let before = overlay_coverage(&ovs, t, ov, first);
        crate::panel::set_options(standard.clone());
        readers.restyle_all();
        let mut after = before;
        let placed = pump_until(5000, || {
            ovs.drain();
            after = overlay_coverage(&ovs, t, ov, first);
            after > before + 0.05
        });
        ovs.set_fake_cursor(t, Some((first.x + 20, first.y + first.h / 2)));
        pump(300);
        let with = overlay_coverage(&ovs, t, ov, under);
        ovs.set_fake_cursor(t, Some((-30000, -30000)));
        pump(300);
        let without = overlay_coverage(&ovs, t, ov, under);
        rep.check(
            "入らない訳は伸ばしてその場に",
            placed && with - without <= 0.15,
            format!(
                "文の所の絵 {:.0}% → {:.0}%、乗せると下の {:.0}%（外すと {:.0}%）",
                before * 100.0,
                after * 100.0,
                with * 100.0,
                without * 100.0
            ),
        );
        // 見た目の確認用: KASANE_SNAPSHOT=フォルダ を付けると、対象の窓に訳を重ねた絵を保存する
        if let Some(dir) = std::env::var_os("KASANE_SNAPSHOT") {
            let dir = std::path::PathBuf::from(dir);
            snapshot(&ovs, t, ov, &dir.join("plain.bmp"));
            ovs.set_fake_cursor(t, Some((first.x + 20, first.y + first.h / 2)));
            pump(300);
            snapshot(&ovs, t, ov, &dir.join("note_hover.bmp"));
            ovs.set_fake_cursor(t, Some((label.x + label.w / 2, label.y + label.h / 2)));
            pump(300);
            snapshot(&ovs, t, ov, &dir.join("label_hover.bmp"));
            ovs.set_fake_cursor(t, Some((-30000, -30000)));
            pump(300);
        }

        // やり直し（Ctrl+Alt+R）: 出している訳を全部消して、翻訳メモリから描き直す
        ovs.drain();
        let before = ovs.uploads(t);
        readers.refresh(t.0 as isize);
        let redrawn = pump_until(5000, || {
            ovs.drain();
            ovs.uploads(t) >= before + CONTROL_TEXTS.len() as u64
        });
        let d = overlay_coverage(&ovs, t, ov, label);
        rep.check(
            "やり直し",
            redrawn && d > 0.05,
            format!("貼り直し {} 回、ラベルの {:.0}% に訳の絵", ovs.uploads(t) - before, d * 100.0),
        );

        // 再翻訳: 出している訳を残したまま頼み直し、違う訳が届いた文だけを貼り替える
        ovs.drain();
        let before = ovs.uploads(t);
        let dict = std::env::temp_dir().join(format!("kasane-selftest-{}.json", std::process::id()));
        let _ = std::fs::write(&dict, format!(r#"{{"{}": "無題への変更を残しますか?"}}"#, CONTROL_TEXTS[0]));
        std::env::set_var("KASANE_MOCK_DICT", &dict);
        readers.retranslate(t.0 as isize);
        let mut least = 1f32;
        let swapped = pump_until(5000, || {
            ovs.drain();
            least = least.min(overlay_coverage(&ovs, t, ov, label));
            ovs.uploads(t) > before
        });
        pump(600);
        ovs.drain();
        std::env::remove_var("KASANE_MOCK_DICT");
        let _ = std::fs::remove_file(&dict);
        let pasted = ovs.uploads(t) - before;
        rep.check(
            "再翻訳",
            swapped && least > 0.05 && pasted < CONTROL_TEXTS.len() as u64,
            format!("貼り替え {pasted} 回、その間のラベルは少なくとも {:.0}% に訳の絵", least * 100.0),
        );

        // Cancel ボタンの右半分にかぶさる窓
        let cover = CreateWindowExW(
            WS_EX_TOOLWINDOW | WS_EX_NOACTIVATE,
            COVER_CLASS,
            w!("kasane selftest cover"),
            WS_POPUP,
            cancel.x + cancel.w / 2,
            cancel.y - 10,
            cancel.w / 2 + 160,
            cancel.h + 20,
            None,
            None,
            Some(instance.into()),
            None,
        )
        .expect("cover window");
        let _ = ShowWindow(cover, SW_SHOWNOACTIVATE);
        let _ = SetWindowPos(cover, Some(HWND_TOP), 0, 0, 0, 0, SWP_NOMOVE | SWP_NOSIZE | SWP_NOACTIVATE);
        pump(200);
        if !rep.check(
            "かぶさった窓",
            geom::is_above(cover, ov) && geom::is_above(ov, t),
            "かぶさった窓 > オーバーレイ > 対象",
        ) {
            diagnose_windows("cover-order", t, ov, Some(cover), cancel);
        }
        if screen_ok {
            ovs.set_excluded_from_capture(t, false);
            pump(220);
            let covered = screen_px(cancel.x + cancel.w * 3 / 4, cancel.y + cancel.h / 2);
            if !rep.check(
                "かぶさった所は訳も隠れる",
                near(covered, COVER_BG),
                format!("{covered:06x}（かぶさった窓の色 {COVER_BG:06x}）"),
            ) {
                diagnose_windows("cover-pixels", t, ov, Some(cover), cancel);
                if let Some(px) = capture::grab(cancel) {
                    save_failure_pixels("cover-pixels", cancel, &[("desktop", &px)]);
                }
            }
            ovs.set_excluded_from_capture(t, !crate::panel::options().capture);
        } else {
            rep.skip("かぶさった所は訳も隠れる", "画面の画素が読めない");
        }

        // 対象が前面に出る（ユーザーがクリックしたときの代わり）
        let (mut always, mut rose, mut fell) = (0, 0, 0);
        for _ in 0..5 {
            let _ = SetWindowPos(cover, Some(HWND_TOP), 0, 0, 0, 0, SWP_NOMOVE | SWP_NOSIZE | SWP_NOACTIVATE);
            pump(80);
            let _ = SetEvent(raise);
            let (mut raised, mut broken) = (false, false);
            pump_until(500, || {
                if !raised && geom::is_above(t, cover) {
                    raised = true;
                }
                if raised && !geom::is_above(ov, t) {
                    broken = true;
                }
                raised && broken
            });
            rose += raised as i32;
            fell += broken as i32;
            if raised && !broken {
                always += 1;
            }
        }
        if !rep.check(
            "対象が前面へ",
            always == 5,
            format!("{always}/5 回、ずっと対象の上（対象が前に出た {rose} 回、下に潜った {fell} 回）"),
        ) {
            diagnose_windows("target-raised", t, ov, Some(cover), cancel);
        }

        // 移動と大きさ
        ovs.drain();
        let uploads_before = ovs.uploads(t);
        let f = geom::frame_bounds(t).unwrap_or_default();
        let start = Instant::now();
        let _ = SetWindowPos(t, None, f.x + 120, f.y + 60, 0, 0, SWP_NOSIZE | SWP_NOZORDER | SWP_NOACTIVATE);
        let ok = pump_until(1000, || fits(ov, t));
        rep.check("移動に追従", ok, format!("{:.1} ms", ms_since(start)));
        let moved = window_rect(FindWindowExW(Some(t), None, w!("Static"), None).unwrap_or_default());
        let d = overlay_coverage(&ovs, t, ov, moved);
        rep.check("移動しても訳が付いてくる", d > 0.05, format!("ラベルの {:.0}% に訳の絵", d * 100.0));
        // 窓の中での位置は変わらないので、描き直さない（読み直しを 2 回ぶん待って、貼った回数が増えないこと）
        pump(1100);
        ovs.drain();
        let after = ovs.uploads(t);
        rep.check("動かしても描き直さない", after == uploads_before, format!("貼った回数 {uploads_before} → {after}"));
        // 窓は動かず、中身（GDI で描いた英文）だけが斜めに動く: 訳は描き直さずに付いてくる（動きの段の縦横の型合わせ。
        // 読み直しても同じ所に付けられるが、それより前に、隠さずにずらしたことを判定の記録で確かめる）
        ovs.drain();
        let uploads_before = ovs.uploads(t);
        let (dx, dy) = content_shift(t);
        let c = geom::client_on_screen(t).unwrap_or_default();
        let line = Rect { x: c.x + 24 + dx, y: c.y + 24 + dy, w: (160.0 * s) as i32, h: (14.0 * s) as i32 };
        let _ = SetEvent(shift);
        let want = format!("dx={dx} dy={dy} ");
        let slid = pump_until(1500, || slid_by(&want));
        pump(300);
        ovs.drain();
        let d = overlay_coverage(&ovs, t, ov, line);
        let after = ovs.uploads(t);
        rep.check(
            "中身が斜めに動いても付いてくる",
            slid && d > 0.05 && after == uploads_before,
            format!(
                "ずらした {}、動いた先の {:.0}% に訳の絵、貼った回数 {uploads_before} → {after}",
                if slid { "はい" } else { "いいえ" },
                d * 100.0
            ),
        );
        // 元に戻す（戻るのも同じく付いてくる。次の試験のために落ち着くまで待つ）
        let _ = SetEvent(shift);
        pump(800);
        // 中身が上へスクロールして、最初の行の上半分が見えている範囲（窓の中身）の外へ出る: 訳は端で切れて残り、
        // 外（題名の帯）には描かない（入れ物の外枠で切る）
        ovs.drain();
        let uploads_before = ovs.uploads(t);
        let (_, ey) = edge_shift(t);
        let c = geom::client_on_screen(t).unwrap_or_default();
        let (lw, lh) = ((160.0 * s) as i32, (8.0 * s) as i32);
        let inside = Rect { x: c.x + 24, y: c.y, w: lw, h: lh };
        let outside = Rect { x: c.x + 24, y: c.y - lh, w: lw, h: lh };
        let _ = SetEvent(edge);
        let want = format!("dx=0 dy={ey} ");
        let edge_slid = pump_until(1500, || slid_by(&want));
        pump(300);
        ovs.drain();
        let din = overlay_coverage(&ovs, t, ov, inside);
        let dout = overlay_coverage(&ovs, t, ov, outside);
        let after = ovs.uploads(t);
        rep.check(
            "端で切れても付いてくる",
            edge_slid && din > 0.05 && dout < 0.01 && after == uploads_before,
            format!(
                "ずらした {}、中の {:.0}% と外の {:.1}% に訳の絵、貼った回数 {uploads_before} → {after}",
                if edge_slid { "はい" } else { "いいえ" },
                din * 100.0,
                dout * 100.0
            ),
        );
        let _ = SetEvent(edge);
        pump(800);
        // 地が動き続ける帯（窓全体が止まらない: ゲームの代わり）の上の英文も訳し、地が変わり続けても隠さない
        // （architecture-next §17.1: ブロックごとに止まったかを見る。字の画素だけで比べ、地だけなら描き直す）
        let c = geom::client_on_screen(t).unwrap_or_default();
        let b = band_rect(t);
        let band = Rect { x: c.x + b.left, y: c.y + b.top, w: b.right - b.left, h: b.bottom - b.top };
        let hud = Rect { x: band.x + 8, y: band.y + band_text_top(t), w: (110.0 * s) as i32, h: (14.0 * s) as i32 };
        let _ = SetEvent(animate);
        let hud_started = Instant::now();
        let mut d = 0.0;
        while hud_started.elapsed() < Duration::from_secs(8) {
            d = overlay_coverage(&ovs, t, ov, hud);
            if d > 0.05 {
                break;
            }
            pump(300);
        }
        let hud_ms = ms_since(hud_started);
        // 出たあとも隠れず、地が変わるのに合わせて描き直す（貼った回数が増える）
        ovs.drain();
        let uploads_before = ovs.uploads(t);
        let mut kept = Vec::new();
        for _ in 0..3 {
            pump(400);
            kept.push((overlay_coverage(&ovs, t, ov, hud) * 100.0).round());
        }
        ovs.drain();
        let redrawn = ovs.uploads(t) - uploads_before;
        rep.check(
            "地が動き続けても訳す",
            d > 0.05 && kept.iter().all(|k| *k > 5.0) && redrawn > 0,
            format!(
                "{hud_ms:.0} ms で {:.0}% に訳の絵、そのあと {kept:?}%、地に合わせて貼り直し {redrawn} 回",
                d * 100.0
            ),
        );
        // 字が少しずつ出る英文（ゲームの対話。地も動き続ける）: 出ている途中の文は訳さず、出きってから訳す
        let from = crate::trace::recent(1).last().map_or(0, |e| e.t_ms);
        let _ = SetEvent(animate);
        let f = geom::frame_bounds(t).unwrap_or_default();
        let band_rel = Rect { x: band.x - f.x, y: band.y - f.y, ..band };
        let full = TYPED_TEXT.chars().count() as u32;
        let typed_started = Instant::now();
        let mut shown: Vec<u32> = Vec::new();
        while typed_started.elapsed() < Duration::from_secs(12) {
            shown = crate::trace::recent(400)
                .into_iter()
                .filter(|e| e.t_ms > from && e.code == "show")
                .filter(|e| e.rect.is_some_and(|r| geom::clip(r, band_rel).w > 0 && geom::clip(r, band_rel).h > 0))
                .map(|e| e.chars)
                .collect();
            if shown.iter().any(|&n| n + 4 >= full) {
                break;
            }
            pump(200);
        }
        let partial = shown.iter().filter(|&&n| n + 4 < full).count();
        rep.check(
            "字が少しずつ出る文は出きってから",
            partial == 0 && shown.iter().any(|&n| n + 4 >= full),
            format!("描いた {:?} 字（全部で {full} 字、{:.0} ms）", shown, ms_since(typed_started)),
        );
        // 中央揃えで 2 行に分かれた 1 つの文（行送りは詰まっている）: 行ごとでなく 1 つにまとめて読み、1 つの訳として
        // 描く（M6。行ごとに訳すと、大きさと地がばらばらになり、上の行の和文が下の行にかかる）。OCR が 1 回だけ行の
        // 一部を読み落とすと、その回は行ごとに分かれることがある（中心がそろわない）。次に読めたときに 1 つにまとまり、
        // 行ごとの訳が片付けば合格
        let from = crate::trace::recent(1).last().map_or(0, |e| e.t_ms);
        let _ = SetEvent(animate);
        let joined = PARAGRAPH_LINES.join(" ").chars().count() as u32;
        let in_band = |e: &crate::trace::Event| {
            e.rect.is_some_and(|r| geom::clip(r, band_rel).w > 0 && geom::clip(r, band_rel).h > 0)
        };
        let para_started = Instant::now();
        let (mut drawn, mut removed) = (Vec::new(), Vec::new());
        let whole = |v: &[u32]| v.iter().any(|&n| n + 4 >= joined);
        let pieces = |v: &[u32]| v.iter().filter(|&&n| n + 4 < joined).copied().collect::<Vec<u32>>();
        while para_started.elapsed() < Duration::from_secs(10) {
            let recent: Vec<_> =
                crate::trace::recent(400).into_iter().filter(|e| e.t_ms > from && in_band(e)).collect();
            drawn = recent.iter().filter(|e| matches!(e.code, "show" | "note")).map(|e| e.chars).collect::<Vec<u32>>();
            removed = recent
                .iter()
                .filter(|e| matches!(e.code, "replaced_by_new" | "gone"))
                .map(|e| e.chars)
                .collect::<Vec<u32>>();
            let mut left = pieces(&drawn);
            left.retain(|n| !removed.contains(n));
            if whole(&drawn) && left.is_empty() {
                break;
            }
            pump(200);
        }
        let mut left = pieces(&drawn);
        left.retain(|n| !removed.contains(n));
        rep.check(
            "中央揃えの 2 行は 1 つの訳",
            whole(&drawn) && left.is_empty(),
            format!(
                "描いた {drawn:?} 字（2 行で {joined} 字）、行ごとの訳 {:?} のうち残った {left:?}（{:.0} ms）",
                pieces(&drawn),
                ms_since(para_started)
            ),
        );
        let _ = SetEvent(animate); // 帯を片付ける
        pump(1200);
        let start = Instant::now();
        let _ = SetWindowPos(t, None, 0, 0, f.w + 160, f.h + 90, SWP_NOMOVE | SWP_NOZORDER | SWP_NOACTIVATE);
        let ok = pump_until(1000, || fits(ov, t));
        rep.check("大きさに追従", ok, format!("{:.1} ms", ms_since(start)));

        // 最小化と復元
        let _ = ShowWindowAsync(t, SW_SHOWMINNOACTIVE);
        let ok = pump_until(1500, || !IsWindowVisible(ov).as_bool());
        rep.check("最小化で隠れる", ok, "");
        let _ = ShowWindowAsync(t, SW_SHOWNOACTIVATE);
        let ok = pump_until(1500, || IsWindowVisible(ov).as_bool() && fits(ov, t));
        rep.check("元に戻すと出る", ok && geom::is_above(ov, t), "位置も z 順も元どおり");

        // 解除と再開
        ovs.stop(t);
        let ended = wait_event(&mut ovs, 2000, |e| match e {
            Event::Ended { reason, .. } => Some(*reason),
            _ => None,
        });
        readers.stop(t.0 as isize);
        rep.check("解除", ended.is_some() && !IsWindow(Some(ov)).as_bool(), ended.unwrap_or("返事なし"));
        let ov = match start_overlay(&mut ovs, &mut readers, t) {
            Ok((ov, ms)) => {
                rep.check("再開", geom::is_above(ov, t), format!("{ms:.0} ms"));
                ov
            }
            Err(why) => {
                rep.check("再開", false, why);
                return finish(rep, child, hang, raise, Some(cover));
            }
        };

        // 対象が固まる
        let _ = SetEvent(hang);
        pump(300);
        let mut worst = 0.0f64;
        let mut answered = 0;
        for id in 0..5 {
            let start = Instant::now();
            ovs.ping(t, id);
            if wait_event(&mut ovs, 1000, |e| matches!(e, Event::Pong { id: got, .. } if *got == id).then_some(()))
                .is_some()
            {
                answered += 1;
                worst = worst.max(ms_since(start));
            }
        }
        rep.check(
            "対象が固まっても応答",
            answered == 5 && worst < 100.0,
            format!("{answered}/5 回、最大 {worst:.1} ms"),
        );
        let back = pump_until(HANG_MS + 3000, || {
            SendMessageTimeoutW(t, WM_NULL, WPARAM(0), LPARAM(0), SMTO_ABORTIFHUNG, 100, None).0 != 0
        });
        rep.check("固まったあとも重なる", back && IsWindowVisible(ov).as_bool() && geom::is_above(ov, t), "");

        // 閉じる
        let start = Instant::now();
        let _ = PostMessageW(Some(t), WM_CLOSE, WPARAM(0), LPARAM(0));
        let ended = wait_event(&mut ovs, 2000, |e| match e {
            Event::Ended { reason, .. } => Some(*reason),
            _ => None,
        });
        rep.check(
            "閉じると片付く",
            ended.is_some() && !IsWindow(Some(ov)).as_bool(),
            format!("{}（{:.0} ms）", ended.unwrap_or("返事なし"), ms_since(start)),
        );
        readers.stop(t.0 as isize);
        drop(ovs);
        let exited = pump_until(3000, || matches!(child.try_wait(), Ok(Some(_))));
        rep.check("対象のプロセスが終わる", exited, "");
        finish(rep, child, hang, raise, Some(cover))
    }
}

/// 動きの試し（開発用）: 試験用の窓の英文を決まった速さで上下にスクロールさせ、本番と同じ経路で訳を重ね、訳が字に
/// どれだけ遅れて付いていくかを測る。窓が描いた位置（記録）と、オーバーレイが動かした記録から計算した訳の位置を、窓が
/// 描いた時刻ごとに比べる。2 行目の「見え方」は、目に付く所の数（`follow_score`: 等速の間の訳の速さの揺れと、
/// 止まった後の行き過ぎの分け方・戻り方）。
/// `kasane bench motion [--motion smooth|predict|flow|jump|leap] [--profile triangle|steps|wheel|jerky] [--all-out]
/// [--size 幅x高さ] [--rows N]（窓の大きさと、いっしょに動く行を足す数: 重い画面） [--speed 160] [--cycles 4] [--runs N]（N 回流して中央値） [--json]（数を 1 行の JSON でも出す）`
pub fn motion_bench(args: &[String]) -> i32 {
    use crate::overlay::MotionEvent;
    let arg = |name: &str| args.iter().position(|a| a == name).and_then(|i| args.get(i + 1)).cloned();
    if let Some(n) = arg("--runs").and_then(|v| v.parse::<usize>().ok()).filter(|n| *n > 1) {
        return motion_runs(args, n);
    }
    let motion =
        arg("--motion").as_deref().and_then(crate::panel::Motion::from_name).unwrap_or(crate::panel::Motion::Smooth);
    let all_out = args.iter().any(|a| a == "--all-out");
    let speed: f64 = arg("--speed").and_then(|v| v.parse().ok()).unwrap_or(160.0);
    let cycles: f64 = arg("--cycles").and_then(|v| v.parse().ok()).unwrap_or(4.0);
    let profile = arg("--profile").unwrap_or_else(|| "triangle".into());
    let seed = arg("--seed").unwrap_or_else(|| "1".into());
    let wait_ms = 6000u64;
    let log = std::env::temp_dir().join(format!("kasane_motion_{}.txt", std::process::id()));
    // `--capture`: 訳を画面の取り込みに写す（試しの間の画面を録って、訳の見た目を確かめる）
    let capture = args.iter().any(|a| a == "--capture") || crate::panel::options().capture;
    // `--fine`: 小さな動きも追う（設定 `fine_motion`）
    let fine_motion = args.iter().any(|a| a == "--fine") || crate::panel::options().fine_motion;
    crate::panel::set_options(crate::panel::Options {
        motion,
        all_out,
        capture,
        fine_motion,
        ..crate::panel::options()
    });
    crate::lag::apply_all_out(all_out);
    if let Ok(mut g) = crate::overlay::MOTION_LOG.lock() {
        *g = Some(Vec::new());
    }
    let child = std::process::Command::new(std::env::current_exe().expect("current_exe"))
        .args(["selftest-target", "--scroll", &speed.to_string(), "--start-after", &wait_ms.to_string()])
        .args(["--profile", &profile, "--seed", &seed])
        .args(args.iter().filter(|a| *a == "--busy" || *a == "--subpixel"))
        .args(["--size", "--rows"].iter().filter_map(|n| arg(n).map(|v| [n.to_string(), v])).flatten())
        .arg("--log")
        .arg(&log)
        .spawn();
    let Ok(child) = child else {
        eprintln!("試験用の窓を出せません");
        return 1;
    };
    let child = KillOnDrop(child);
    let pid = child.id();
    let mut t = HWND::default();
    if !pump_until(5000, || {
        t = window_of(pid);
        !t.is_invalid()
    }) {
        eprintln!("試験用の窓が出ません");
        return 1;
    }
    let translator = match Translator::start("mock") {
        Ok(t) => t,
        Err(why) => {
            eprintln!("翻訳の準備ができません: {why}");
            return 1;
        }
    };
    let mut readers = Readers::new(translator, Arc::new(Mutex::new(Tm::in_memory())));
    let mut ovs = Overlays::new();
    let ov = match start_overlay(&mut ovs, &mut readers, t) {
        Ok((ov, _)) => ov,
        Err(why) => {
            eprintln!("オーバーレイを出せません: {why}");
            return 1;
        }
    };
    pump(wait_ms + (cycles * SCROLL_PERIOD_S * 1000.0) as u64 + 300);
    // 英文の所（窓の中身の上半分）を、オーバーレイの座標で
    let client = geom::client_on_screen(t).unwrap_or_default();
    let ovr = window_rect(ov);
    // （行を足したときは、中身の全部が英文）
    let text_h = if arg("--rows").is_some() { client.h } else { client.h / 2 };
    let text_bottom = (client.y + text_h - ovr.y) as f32;
    readers.stop(t.0 as isize);
    ovs.stop(t);
    drop(child);
    let events = crate::overlay::MOTION_LOG.lock().ok().and_then(|mut g| g.take()).unwrap_or_default();
    // 窓が描いた記録
    let text = std::fs::read_to_string(&log).unwrap_or_default();
    let _ = std::fs::remove_file(&log);
    let mut lines = text.lines();
    let Some(start) = lines.next().and_then(|l| l.split_whitespace().nth(1)).and_then(|v| v.parse::<i64>().ok()) else {
        eprintln!("窓の記録がありません");
        return 1;
    };
    // 窓が描いた記録: 時刻と、行ごとの (横, 縦) のずれ
    type Offs = [(f32, f32); SCROLL_LINES];
    // 1 行: 時刻・行ごとの (横, 縦)・見えている行（ビット）・何回り目か
    let rows: Vec<(i64, Offs, u8)> = lines
        .filter_map(|l| {
            let v: Vec<f64> = l.split_whitespace().filter_map(|x| x.parse().ok()).collect();
            if v.len() < 1 + 2 * SCROLL_LINES {
                return None;
            }
            let mut o = [(0.0, 0.0); SCROLL_LINES];
            for (j, slot) in o.iter_mut().enumerate() {
                *slot = (v[1 + 2 * j] as f32, v[2 + 2 * j] as f32);
            }
            Some((v[0] as i64, o, v.get(1 + 2 * SCROLL_LINES).map_or(0xff, |m| *m as u8)))
        })
        .collect();
    let samples: Vec<(i64, Offs)> = rows.iter().map(|r| (r.0, r.1)).collect();
    if is_scene(&profile) {
        return appear_report(&profile, &rows, &events, start, text_bottom, all_out);
    }
    let offset = |j: usize, t: i64| samples.iter().take_while(|s| s.0 <= t).last().map_or((0.0, 0.0), |s| s.1[j]);
    let key_of = |e: &MotionEvent| match *e {
        MotionEvent::Show { key, .. }
        | MotionEvent::Glide { key, .. }
        | MotionEvent::Pause { key, .. }
        | MotionEvent::Remove { key, .. } => Some(key),
        MotionEvent::Container { .. } => None,
    };
    let time_of = |e: &MotionEvent| match *e {
        MotionEvent::Show { t, .. }
        | MotionEvent::Glide { t, .. }
        | MotionEvent::Container { t, .. }
        | MotionEvent::Pause { t, .. }
        | MotionEvent::Remove { t, .. } => t,
    };
    // 動き始める前に出ていた、英文の所の訳: (訳, 出した時刻, 入れ物, 入れ物の中の位置, そのときの入れ物の位置)。
    // 上から順に英文の行に当てる
    let mut originals: Vec<(u64, i64, u32, (f32, f32), (f32, f32))> = events
        .iter()
        .filter_map(|e| match *e {
            MotionEvent::Show { t, key, container, rel, origin } if t < start && rel.1 + origin.1 < text_bottom => {
                Some((key, t, container, rel, origin))
            }
            _ => None,
        })
        .collect();
    originals.sort_by(|a, b| (a.3 .1 + a.4 .1).total_cmp(&(b.3 .1 + b.4 .1)));
    let reshows = events
        .iter()
        .filter(
            |e| matches!(e, MotionEvent::Show { t, rel, origin, .. } if *t >= start && rel.1 + origin.1 < text_bottom),
        )
        .count();
    if originals.is_empty() {
        eprintln!("動き始める前に訳が出ませんでした（{} 件の記録）", events.len());
        return 1;
    }
    type G = (i64, crate::overlay::Curve, crate::overlay::Curve);
    // 時刻 `at` に見えていた訳の位置（隠している・片付けたなら None）= 入れ物の位置 + 入れ物の中の位置
    // 時刻 `cut` までの記録で決まっていた動きの、時刻 `at` の位置。`at` をずっと先にすると、そのときに訳を止めるつもり
    // だった所（kasane がそのときに知っていた字の行き先）
    let pos_by = |key: u64, container: u32, rel: (f32, f32), origin: (f32, f32), cut: i64, at: i64| {
        let (mut glide, mut cglide, mut hidden): (Option<G>, Option<G>, bool) = (None, None, false);
        for e in events.iter().filter(|e| time_of(e) <= cut) {
            match *e {
                MotionEvent::Container { t, id, x, y } if id == container => cglide = Some((t, x, y)),
                _ if key_of(e) != Some(key) => {}
                MotionEvent::Glide { t, x, y, .. } => glide = Some((t, x, y)),
                MotionEvent::Pause { paused, .. } => hidden = paused,
                MotionEvent::Remove { .. } => return None,
                _ => {}
            }
        }
        if hidden {
            return None;
        }
        let at_glide = |(t0, x, y): G| {
            let s = (at - t0) as f64 / 1e7;
            (x.at(s), y.at(s))
        };
        let (bx, by) = glide.map_or(rel, at_glide);
        let (cx, cy) = cglide.map_or(origin, at_glide);
        Some((cx + bx, cy + by))
    };
    let pos = |key: u64, container: u32, rel: (f32, f32), origin: (f32, f32), at: i64| -> Option<(f32, f32)> {
        pos_by(key, container, rel, origin, at, at)
    };
    let (mut moving, mut stopped, mut overshoot, mut seen, mut all) = (Vec::new(), Vec::new(), 0f32, 0usize, 0usize);
    // 訳ごとの、見えていた回数と見た回数（上から順）
    let mut per = vec![(0usize, 0usize); originals.len()];
    // 止まっている間の、動いていた向きに対する差（負 = 字より手前に残っている）
    let mut behind: Vec<f32> = Vec::new();
    // 1 回の合成のあいだの動きの、字との差（px）
    let mut jerks: Vec<f32> = Vec::new();
    // (時刻, 行, 訳の位置, 訳の基準 = 出した位置 − 出したときの行のずれ)
    let mut lagged: Vec<(i64, usize, (f32, f32), (f32, f32))> = Vec::new();
    let sub = |a: (f32, f32), b: (f32, f32)| (a.0 - b.0, a.1 - b.1);
    let len = |a: (f32, f32)| a.0.hypot(a.1);
    // 5 ms ごとに見る（窓は字が動いたときだけ描くので、描いた時刻だけでは止まっている間を見られない）
    let end = start + (cycles * SCROLL_PERIOD_S * 1e7) as i64;
    for at in (start..end).step_by(50_000) {
        for (rank, &(key, show_t, container, rel, origin)) in originals.iter().enumerate() {
            let j = rank.min(SCROLL_LINES - 1);
            let shown = (rel.0 + origin.0, rel.1 + origin.1);
            let base = sub(shown, offset(j, show_t));
            all += 1;
            per[rank].1 += 1;
            let Some(p) = pos(key, container, rel, origin, at) else { continue };
            seen += 1;
            per[rank].0 += 1;
            let o = offset(j, at);
            let err = sub(p, (base.0 + o.0, base.1 + o.1));
            // 動いている: 50 ms 前から字の位置が変わった。止まっている間は、その前に動いていた向きに字より先にいる量
            // （正 = 行き過ぎ、負 = 手前に残っている）も見る
            if o != offset(j, at - 500_000) {
                moving.push(len(err));
            } else {
                stopped.push(len(err));
                let d = sub(o, offset(j, at - 4_000_000));
                if len(d) > 0.0 {
                    let along = (err.0 * d.0 + err.1 * d.1) / len(d);
                    overshoot = overshoot.max(along);
                    behind.push(along);
                }
            }
            lagged.push((at, j, p, base));
            // がくつき: 1 回の合成（1/60 秒）のあいだの動きが、字の動きとどれだけ違うか（px）。位置の差が同じでも、
            // 訳が急に向きや速さを変えると大きくなる
            let before = at - 166_667;
            if let Some(q0) = pos(key, container, rel, origin, before) {
                let (o0, o1) = (offset(j, before), offset(j, at));
                let step_err = sub(sub(p, q0), sub(o1, o0));
                jerks.push(len(step_err));
            }
        }
    }
    // 遅れ（ms）: 訳の位置が、何 ms 前の字の位置にいちばん近いか
    let lag_ms = (0..=80)
        .map(|k| k * 5)
        .map(|ms| {
            let d = ms as i64 * 10_000;
            let e: f32 = lagged
                .iter()
                .map(|&(at, j, p, base)| {
                    let o = offset(j, at - d);
                    len(sub(p, (base.0 + o.0, base.1 + o.1)))
                })
                .sum();
            (ms, e / lagged.len().max(1) as f32)
        })
        .min_by(|a, b| a.1.total_cmp(&b.1))
        .map_or(0, |m| m.0);
    let q = |v: &mut Vec<f32>| -> String {
        if v.is_empty() {
            return "-".into();
        }
        v.sort_by(f32::total_cmp);
        let at = |p: f32| v[((v.len() - 1) as f32 * p).round() as usize];
        format!("{:.0}/{:.0}/{:.0}", at(0.5), at(0.9), v[v.len() - 1])
    };
    if std::env::var_os("KASANE_BENCH_DUMP").is_some() {
        for e in &events {
            println!("  {:8.3} {e:?}", (time_of(e) - start) as f64 / 1e7);
        }
        for s in samples.iter().step_by(10) {
            println!("  文 {:8.3} {:?}", (s.0 - start) as f64 / 1e7, s.1);
        }
    }
    let glides = events.iter().filter(|e| matches!(e, MotionEvent::Glide { .. })).count();
    let hides = events.iter().filter(|e| matches!(e, MotionEvent::Pause { paused: true, .. })).count();
    println!(
        "motion={} all_out={} {profile} speed={speed:.0}px/s: 見えていた {:.0}% | 動いている間の差 {} px | 止まった後の差 {} px | \
         行き過ぎ {overshoot:.0} px・止まった後の向きつきの差の平均 {:+.1} px | 遅れ {lag_ms} ms | がくつき {} px/コマ | 動かした {glides} 回・隠した {hides} 回・出し直し {reshows} 回（訳 {} 個、上から見えていた {}%）",
        motion.name(),
        u8::from(all_out),
        seen as f32 / all.max(1) as f32 * 100.0,
        q(&mut moving),
        q(&mut stopped),
        behind.iter().sum::<f32>() / behind.len().max(1) as f32,
        q(&mut jerks),
        originals.len(),
        per.iter().map(|(s, a)| format!("{:.0}", *s as f32 / (*a).max(1) as f32 * 100.0)).collect::<Vec<_>>().join("/")
    );
    // 見え方（`follow_score`）: 1/240 秒ごとに字と訳の位置を並べて、等速の間の速さの揺れと、止まった後の訳の動きを見る
    let fine = 166_667 / 4;
    let (mut judder, mut stops) = (crate::follow_score::Judder::default(), Vec::new());
    for (rank, &(key, show_t, container, rel, origin)) in originals.iter().enumerate() {
        let j = rank.min(SCROLL_LINES - 1);
        let base = sub((rel.0 + origin.0, rel.1 + origin.1), offset(j, show_t));
        let mut tr = crate::follow_score::Track {
            step_s: fine as f32 / 1e7,
            per_frame: 4,
            src: vec![],
            ovl: vec![],
            aim: vec![],
        };
        for at in (start..end).step_by(fine as usize) {
            tr.src.push(offset(j, at));
            tr.ovl.push(pos(key, container, rel, origin, at).map(|p| sub(p, base)));
            tr.aim.push(pos_by(key, container, rel, origin, at, at + 100_000_000).map(|p| sub(p, base)));
        }
        judder.add(crate::follow_score::judder(&tr));
        stops.extend(crate::follow_score::stops(&tr));
    }
    let pct = |v: &[f32], p: f32| -> f32 {
        let mut s: Vec<f32> = v.iter().copied().filter(|x| x.is_finite()).collect();
        s.sort_by(f32::total_cmp);
        s.get(((s.len().max(1) - 1) as f32 * p).round() as usize).copied().unwrap_or(f32::NAN)
    };
    let of = |f: fn(&crate::follow_score::Stop) -> f32| stops.iter().map(f).collect::<Vec<f32>>();
    let over = of(|s| s.overshoot);
    let after = of(|s| s.after_know);
    let know: Vec<f32> = stops.iter().filter_map(|s| s.know_s).collect();
    let settle: Vec<f32> = stops.iter().filter_map(|s| s.settle_s).collect();
    let rev = of(|s| s.reversals as f32);
    let m = serde_json::json!({
        "motion": motion.name(),
        "profile": profile,
        "speed": speed,
        "seen_pct": seen as f32 / all.max(1) as f32 * 100.0,
        "moving_p90": pct(&moving, 0.9),
        "stopped_p90": pct(&stopped, 0.9),
        "overshoot_max": overshoot,
        "lag_ms": lag_ms,
        "jerk_p90": pct(&jerks, 0.9),
        "jerk_max": pct(&jerks, 1.0),
        "glides": glides,
        "texts": originals.len(),
        "reshows": reshows,
        "judder_p50_pct": pct(&judder.changes, 0.5) * 100.0,
        "judder_p90_pct": pct(&judder.changes, 0.9) * 100.0,
        "judder_max_pct": pct(&judder.changes, 1.0) * 100.0,
        "judder_over_pct": judder.over_s / judder.steady_s.max(1e-3) * 100.0,
        "steady_s": judder.steady_s,
        "stops": stops.len(),
        "stop_lead_p50": pct(&of(|s| s.lead), 0.5),
        "stop_overshoot_p50": pct(&over, 0.5),
        "stop_overshoot_max": pct(&over, 1.0),
        "know_ms_p50": pct(&know, 0.5) * 1000.0,
        "unknown": stops.len() - know.len(),
        "before_know_p50": pct(&of(|s| s.before_know), 0.5),
        "after_know_p50": pct(&after, 0.5),
        "after_know_max": pct(&after, 1.0),
        "settle_ms_p50": pct(&settle, 0.5) * 1000.0,
        "settle_ms_p90": pct(&settle, 0.9) * 1000.0,
        "unsettled": stops.len() - settle.len(),
        "reversals_mean": rev.iter().sum::<f32>() / rev.len().max(1) as f32,
        "reversals_max": pct(&rev, 1.0),
        "return_speed_max": pct(&of(|s| s.return_speed), 1.0),
    });
    println!("{}", view_line(&m));
    if args.iter().any(|a| a == "--json") {
        println!("motion_json={m}");
    }
    0
}

/// 「見え方」の行（`follow_score` の数。回の中央値にも使う）。
fn view_line(m: &serde_json::Value) -> String {
    let g = |k: &str| m[k].as_f64().unwrap_or(f64::NAN);
    format!(
        "  見え方: 等速の間の速さの揺れ（字の速さに対して）{:.0}/{:.0}/{:.0}%・半分を超えた時間 {:.0}%（等速 {:.1} 秒） | \
         止まり {:.0} 回: 止まった時の先 {:+.0} px・行き過ぎ {:.0}/{:.0} px（知るまで {:.0} ms〔知らない {:.0}〕・\
         知った時に越えていた {:.1} px・知った後に越えた {:.1}/{:.1} px）・落ち着くまで {:.0}/{:.0} ms\
         （落ち着かない {:.0}）・行き来 平均 {:.1} 回（最大 {:.0}）・戻る速さ 最大 {:.0} px/秒",
        g("judder_p50_pct"),
        g("judder_p90_pct"),
        g("judder_max_pct"),
        g("judder_over_pct"),
        g("steady_s"),
        g("stops"),
        g("stop_lead_p50"),
        g("stop_overshoot_p50"),
        g("stop_overshoot_max"),
        g("know_ms_p50"),
        g("unknown"),
        g("before_know_p50"),
        g("after_know_p50"),
        g("after_know_max"),
        g("settle_ms_p50"),
        g("settle_ms_p90"),
        g("unsettled"),
        g("reversals_mean"),
        g("reversals_max"),
        g("return_speed_max"),
    )
}

/// `kasane bench motion --runs N`: 同じ試しを N 回、別々のプロセスで流し、回ごとの行と、数ごとの中央値を出す
/// （同じ版でも、最大の数は回ごとに 9 と 13 のように揺れる）。
fn motion_runs(args: &[String], n: usize) -> i32 {
    let mut rest = Vec::new();
    let mut it = args.iter();
    while let Some(a) = it.next() {
        if a == "--runs" {
            it.next();
        } else if a != "--json" {
            rest.push(a.clone());
        }
    }
    let mut runs: Vec<serde_json::Value> = Vec::new();
    for i in 1..=n {
        let out = std::process::Command::new(std::env::current_exe().expect("current_exe"))
            .args(["bench", "motion"])
            .args(&rest)
            .arg("--json")
            .output();
        let Ok(out) = out else {
            eprintln!("{i} 回目の試しを始められません");
            return 1;
        };
        for l in String::from_utf8_lossy(&out.stdout).lines() {
            if let Some(j) = l.strip_prefix("motion_json=") {
                if let Ok(v) = serde_json::from_str(j) {
                    runs.push(v);
                }
            } else if l.starts_with("motion=") || l.starts_with("  見え方") {
                println!("[{i}/{n}] {l}");
            }
        }
    }
    let Some(first) = runs.first().and_then(|r| r.as_object()) else {
        eprintln!("どの回も結果が出ませんでした");
        return 1;
    };
    let mut med = serde_json::Map::new();
    for (k, v) in first {
        if !(v.is_number() || v.is_null()) {
            med.insert(k.clone(), v.clone());
            continue;
        }
        let mut xs: Vec<f64> = runs.iter().filter_map(|r| r[k].as_f64()).collect();
        xs.sort_by(f64::total_cmp);
        let mid = match xs.len() {
            0 => serde_json::Value::Null,
            l if l % 2 == 1 => xs[l / 2].into(),
            l => ((xs[l / 2 - 1] + xs[l / 2]) / 2.0).into(),
        };
        med.insert(k.clone(), mid);
    }
    let med = serde_json::Value::Object(med);
    let g = |k: &str| med[k].as_f64().unwrap_or(f64::NAN);
    println!(
        "中央値（{} 回）: 動いている間の差 p90 {:.0} px・止まった後の差 p90 {:.0} px・行き過ぎ {:.0} px・遅れ {:.0} ms・\
         がくつき p90/最大 {:.0}/{:.0} px/コマ",
        runs.len(),
        g("moving_p90"),
        g("stopped_p90"),
        g("overshoot_max"),
        g("lag_ms"),
        g("jerk_p90"),
        g("jerk_max"),
    );
    println!("{}", view_line(&med));
    0
}

/// 行が現れる場面（`appear`・`type`・`fade`）の結果: 行が出きってから、訳が描かれるまで。英文の所に訳を描くたびに、
/// それまでに出きってまだ訳の無い行（同じ回り）を、その訳で描けたとする（続く行は段落にまとまり、1 回の描き直しで
/// 2 行ぶん描くことがある）。消えるまでに描かれなければ「描けなかった」。どの行も描けなかった訳（出きる前の途中の文を
/// 訳した・同じ所を描き直した）は「余分」に数える。
fn appear_report(
    profile: &str,
    rows: &[(i64, [(f32, f32); SCROLL_LINES], u8)],
    events: &[crate::overlay::MotionEvent],
    start: i64,
    text_bottom: f32,
    all_out: bool,
) -> i32 {
    use crate::overlay::MotionEvent;
    // 行が出きった時刻と、その回りの行が消えた時刻
    let mut appeared: Vec<(i64, i64)> = Vec::new();
    let (mut prev, mut open) = (0u8, 0usize);
    for &(t, _, mask) in rows.iter().filter(|r| r.0 >= start) {
        if mask == 0 && prev != 0 {
            for a in &mut appeared[open..] {
                a.1 = t;
            }
            open = appeared.len();
        }
        appeared.extend((0..SCROLL_LINES).filter(|&j| mask & !prev & (1 << j) != 0).map(|_| (t, i64::MAX)));
        prev = mask;
    }
    let mut shows: Vec<i64> = events
        .iter()
        .filter_map(|e| match *e {
            MotionEvent::Show { t, rel, origin, .. } if t >= start && rel.1 + origin.1 < text_bottom => Some(t),
            _ => None,
        })
        .collect();
    shows.sort_unstable();
    let mut used = vec![false; shows.len()];
    let mut lat = Vec::new();
    let mut covered = vec![false; appeared.len()];
    for (i, &ts) in shows.iter().enumerate() {
        for (k, &(ta, tv)) in appeared.iter().enumerate() {
            if !covered[k] && ta <= ts && ts < tv {
                covered[k] = true;
                used[i] = true;
                lat.push((ts - ta) as f32 / 10_000.0);
            }
        }
    }
    let missed = covered.iter().filter(|c| !**c).count();
    lat.sort_by(f32::total_cmp);
    let at = |p: f32| lat.get(((lat.len().max(1) - 1) as f32 * p).round() as usize).copied().unwrap_or(0.0);
    println!(
        "{profile} all_out={}: 出きった行 {}・描いた {}・描けなかった {missed}・余分 {} | 出きってから描くまで {:.0}/{:.0}/{:.0} ms（中央値/9 割/最大）",
        u8::from(all_out),
        appeared.len(),
        lat.len(),
        used.iter().filter(|u| !**u).count(),
        at(0.5),
        at(0.9),
        lat.last().copied().unwrap_or(0.0)
    );
    0
}

/// drop で子プロセスを止める。
struct KillOnDrop(Child);

impl Drop for KillOnDrop {
    fn drop(&mut self) {
        if matches!(self.0.try_wait(), Ok(None)) {
            let _ = self.0.kill();
            let _ = self.0.wait();
        }
    }
}

impl Deref for KillOnDrop {
    type Target = Child;
    fn deref(&self) -> &Child {
        &self.0
    }
}

impl DerefMut for KillOnDrop {
    fn deref_mut(&mut self) -> &mut Child {
        &mut self.0
    }
}

/// 自分が起動した試験用のプロセスの窓（前の回の残りを拾わない）。
fn window_of(pid: u32) -> HWND {
    unsafe {
        let mut h = FindWindowExW(None, None, TARGET_CLASS, None).unwrap_or_default();
        while !h.is_invalid() {
            let mut owner = 0u32;
            GetWindowThreadProcessId(h, Some(&mut owner));
            if owner == pid {
                return h;
            }
            h = FindWindowExW(None, Some(h), TARGET_CLASS, None).unwrap_or_default();
        }
        HWND::default()
    }
}

fn finish(rep: Report, child: KillOnDrop, hang: HANDLE, raise: HANDLE, cover: Option<HWND>) -> i32 {
    unsafe {
        if let Some(c) = cover {
            let _ = DestroyWindow(c);
        }
        let _ = CloseHandle(hang);
        let _ = CloseHandle(raise);
    }
    drop(child);
    let passed = rep.rows.iter().filter(|r| r.1).count();
    println!("結果: {passed}/{} 合格", rep.rows.len());
    if passed == rep.rows.len() {
        0
    } else {
        1
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    /// 足した行は、頼んだ数まで、使える所に入る分だけ、重ならずに並ぶ
    #[test]
    fn extra_rows_fit_and_do_not_overlap() {
        let at = extra_rows(50, (1000, 300), (300, 30));
        assert_eq!(at.len(), 30, "3 列 x 10 行まで");
        assert!(at.iter().all(|&(x, y)| x + 300 <= 1000 && y + 30 <= 300));
        assert!(at.iter().enumerate().all(|(i, a)| at[..i].iter().all(|b| a != b)));
        assert_eq!(extra_rows(4, (1000, 300), (300, 30)), [(0, 0), (0, 30), (0, 60), (0, 90)]);
        assert!(extra_rows(4, (100, -20), (300, 30)).is_empty(), "狭い窓には足さない");
    }
}
