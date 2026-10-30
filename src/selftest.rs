
use std::ops::{Deref, DerefMut};
use std::process::Child;
use std::time::{Duration, Instant};

use windows::core::{w, PCWSTR};
use windows::Win32::Foundation::{
    CloseHandle, COLORREF, HANDLE, HINSTANCE, HWND, LPARAM, LRESULT, RECT, WAIT_OBJECT_0, WPARAM,
};
use windows::Win32::Graphics::Gdi::{
    BeginPaint, BitBlt, CreateCompatibleBitmap, CreateCompatibleDC, CreateFontW, CreateSolidBrush, DeleteDC,
    DeleteObject, DrawTextW, EndPaint, ExcludeClipRect, FillRect, GetDC, GetPixel, InvalidateRect, ReleaseDC,
    SelectObject, SetBkMode, CLEARTYPE_QUALITY, CLIP_DEFAULT_PRECIS, DEFAULT_CHARSET, DT_CENTER, DT_LEFT, DT_WORDBREAK,
    FW_NORMAL, OUT_DEFAULT_PRECIS, PAINTSTRUCT, SRCCOPY, TRANSPARENT,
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
/// GDI で描く英文のずれ（px）。試験から EV_SHIFT で、ずらす・戻すを切り替える（窓の中身だけが動く）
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
        let Ok(h) = CreateWindowExW(
            WS_EX_LEFT,
            TARGET_CLASS,
            w!("kasane selftest target"),
            WS_OVERLAPPEDWINDOW,
            260,
            220,
            900,
            560,
            None,
            None,
            Some(instance.into()),
            None,
        ) else {
            return 1;
        };
        add_controls(h, instance.into());
        let _ = ShowWindow(h, SW_SHOWNOACTIVATE);
        SetTimer(Some(h), 1, 10, None);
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
            let bg = CreateSolidBrush(COLORREF(TARGET_BG));
            FillRect(dc, &r, bg);
            let _ = DeleteObject(bg.into());
            if band != 0 {
                // 字のある所から離れた所で白黒が入れ替わる四角（窓全体が止まらない）
                let br =
                    CreateSolidBrush(COLORREF(if (since / BAND_EVERY_MS) % 2 == 0 { 0x00202020 } else { 0x00f8f8f8 }));
                FillRect(dc, &busy_rect(h), br);
                let _ = DeleteObject(br.into());
            }
            SetBkMode(dc, TRANSPARENT);
            let old = SelectObject(dc, font.into());
            let mut text: Vec<u16> = GDI_TEXT.encode_utf16().collect();
            let (dx, dy) = if SHIFTED.load(std::sync::atomic::Ordering::Relaxed) {
                content_shift(h)
            } else if AT_EDGE.load(std::sync::atomic::Ordering::Relaxed) {
                edge_shift(h)
            } else {
                (0, 0)
            };
            r.left += 24 + dx;
            r.top += 24 + dy;
            DrawTextW(dc, &mut text, &mut r, DT_LEFT | DT_WORDBREAK);
            SelectObject(dc, old);
            let _ = DeleteObject(font.into());
            let _ = EndPaint(h, &ps);
            LRESULT(0)
        }
        WM_TIMER => {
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
                let _ = SetWindowPos(h, Some(HWND_TOP), 0, 0, 0, 0, SWP_NOMOVE | SWP_NOSIZE | SWP_NOACTIVATE);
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

/// オーバーレイが画面の矩形 `r` に描いている割合。オーバーレイの窓そのものを窓の取り込みで撮って、
/// 透明でない画素を数える（画面がロック中でも、ほかの窓が重なっていても確かめられる）。
/// 対象の窓とオーバーレイをそれぞれ窓の取り込みで撮って重ね、BMP で保存する（見た目の確認用）。
pub(crate) fn snapshot(ovs: &Overlays, t: HWND, ov: HWND, path: &std::path::Path) {
    ovs.set_excluded_from_capture(t, false);
    pump(220);
    let (th, ovh) = (t.0 as isize, ov.0 as isize);
    let shot = std::thread::spawn(move || {
        let _ = unsafe {
            windows::Win32::System::Com::CoInitializeEx(None, windows::Win32::System::Com::COINIT_MULTITHREADED)
        };
        let mut base = crate::wgc::WindowCapture::new(HWND(th as *mut _)).ok()?;
        let mut top = crate::wgc::WindowCapture::new(HWND(ovh as *mut _)).ok()?;
        let b = base.latest()?;
        let (w, h, origin) = (b.w, b.h, b.origin);
        let mut px = b.bgra.clone();
        let o = top.latest()?;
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
        let _ = std::fs::write(path, f);
    }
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
        pump(300);
        let label = window_rect(FindWindowExW(Some(t), None, w!("Static"), None).unwrap_or_default());
        let cancel = window_rect(FindWindowExW(Some(t), None, w!("Button"), w!("Cancel")).unwrap_or_default());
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
            fit: crate::panel::Fit { extend: false, wrap: false, ..standard.fit },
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
                frame.crop(label).ok_or_else(|| format!("ラベルが絵の外 {:?} / {:?}", label, frame.bounds()))
            })
            .join()
            .unwrap_or_else(|_| Err("取り込みのスレッドが落ちた".into()));
            match wgc_label {
                Ok(px) => {
                    let d = capture::diff_ratio(&px, &baseline);
                    rep.check(
                        "窓の取り込みの位置",
                        d < 0.01,
                        format!("画面から読んだラベルとの違い {:.1}%", d * 100.0),
                    );
                }
                Err(why) => {
                    rep.check("窓の取り込みの位置", false, why);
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
        // 取り込みから外すと、画面の画素には対象そのものが写る（背景はここから読む）
        if screen_ok {
            let excluded = capture::grab(label).unwrap_or_default();
            let d = capture::diff_ratio(&excluded, &baseline);
            rep.check("取り込みから外れる", d < 0.01, format!("重ねる前との違い {:.1}%", d * 100.0));
        } else {
            rep.skip("取り込みから外れる", "画面の画素が読めない");
        }

        // マウスを乗せると原文が見え、外すと訳に戻る
        ovs.set_fake_cursor(t, Some((label.x + label.w / 2, label.y + label.h / 2)));
        pump(250);
        let on = overlay_coverage(&ovs, t, ov, label);
        ovs.set_fake_cursor(t, Some((-30000, -30000)));
        pump(250);
        let off = overlay_coverage(&ovs, t, ov, label);
        rep.check(
            "マウスで原文が見える",
            (0.0..0.01).contains(&on) && off > 0.05,
            format!("乗せると訳の絵 {:.1}%、外すと {:.0}%", on * 100.0, off * 100.0),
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
        rep.check(
            "かぶさった窓",
            geom::is_above(cover, ov) && geom::is_above(ov, t),
            "かぶさった窓 > オーバーレイ > 対象",
        );
        if screen_ok {
            ovs.set_excluded_from_capture(t, false);
            pump(220);
            let covered = screen_px(cancel.x + cancel.w * 3 / 4, cancel.y + cancel.h / 2);
            ovs.set_excluded_from_capture(t, !crate::panel::options().capture);
            rep.check(
                "かぶさった所は訳も隠れる",
                near(covered, COVER_BG),
                format!("{covered:06x}（かぶさった窓の色 {COVER_BG:06x}）"),
            );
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
        rep.check(
            "対象が前面へ",
            always == 5,
            format!("{always}/5 回、ずっと対象の上（対象が前に出た {rose} 回、下に潜った {fell} 回）"),
        );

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
