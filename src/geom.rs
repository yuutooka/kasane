//! 窓の位置・大きさ・z 順を調べる小道具。座標はすべて物理ピクセル（プロセスは Per-Monitor DPI Aware V2）。

use windows::Win32::Foundation::{HWND, POINT, RECT};
use windows::Win32::Graphics::Dwm::{DwmGetWindowAttribute, DWMWA_CLOAKED, DWMWA_EXTENDED_FRAME_BOUNDS};
use windows::Win32::Graphics::Gdi::ClientToScreen;
use windows::Win32::UI::HiDpi::GetDpiForWindow;
use windows::Win32::UI::WindowsAndMessaging::{GetClientRect, GetTopWindow, GetWindow, GetWindowRect, GW_HWNDNEXT};

#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub struct Rect {
    pub x: i32,
    pub y: i32,
    pub w: i32,
    pub h: i32,
}

impl Rect {
    fn from_win(r: RECT) -> Self {
        Self { x: r.left, y: r.top, w: r.right - r.left, h: r.bottom - r.top }
    }
}

/// 窓の見えている枠（影を除いた外形）。DWM が答えないときは GetWindowRect。
pub fn frame_bounds(h: HWND) -> Option<Rect> {
    let mut r = RECT::default();
    let size = std::mem::size_of::<RECT>() as u32;
    unsafe {
        if DwmGetWindowAttribute(h, DWMWA_EXTENDED_FRAME_BOUNDS, &mut r as *mut _ as *mut _, size).is_ok() {
            return Some(Rect::from_win(r));
        }
        GetWindowRect(h, &mut r).ok()?;
    }
    Some(Rect::from_win(r))
}

/// 窓の中身（クライアント領域）の画面座標。メッセージを送らないので、相手が固まっていても待たされない。
pub fn client_on_screen(h: HWND) -> Option<Rect> {
    let mut r = RECT::default();
    let mut p = POINT::default();
    unsafe {
        GetClientRect(h, &mut r).ok()?;
        if !ClientToScreen(h, &mut p).as_bool() {
            return None;
        }
    }
    Some(Rect { x: p.x, y: p.y, w: r.right, h: r.bottom })
}

/// 窓のいる画面の拡大率（150% なら 1.5）。
pub fn scale(h: HWND) -> f32 {
    match unsafe { GetDpiForWindow(h) } {
        0 => 1.0,
        dpi => dpi as f32 / 96.0,
    }
}

/// DWM に隠されている（別の仮想デスクトップなど）か。
pub fn is_cloaked(h: HWND) -> bool {
    let mut cloaked = 0u32;
    let ok = unsafe { DwmGetWindowAttribute(h, DWMWA_CLOAKED, &mut cloaked as *mut _ as *mut _, 4) };
    ok.is_ok() && cloaked != 0
}

/// a が b より手前にあるか（トップレベルの z 順を上からたどる）。
pub fn is_above(a: HWND, b: HWND) -> bool {
    unsafe {
        let mut h = GetTopWindow(None).unwrap_or_default();
        while !h.is_invalid() {
            if h == a {
                return true;
            }
            if h == b {
                return false;
            }
            h = GetWindow(h, GW_HWNDNEXT).unwrap_or_default();
        }
    }
    false
}
