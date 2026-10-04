//! 画面の一部の画素を取る（GDI の BitBlt）。M1 の背景の読み取り用。M2 で WGC の窓の取り込みに置き換える。
//!
//! オーバーレイは画面の取り込みから外してあるので（WDA_EXCLUDEFROMCAPTURE）、自分の訳文は写らない。
//! ただし BitBlt は画面に見えているものを写すので、対象の窓がほかの窓に隠れている所は使えない。
//! `visible` で確かめてから取る（隠れている所はどうせ見えないので、見えてから描けばよい）。

use windows::Win32::Foundation::{HWND, POINT};
use windows::Win32::Graphics::Gdi::{
    BitBlt, CreateCompatibleDC, CreateDIBSection, DeleteDC, DeleteObject, GetDC, ReleaseDC, SelectObject, BITMAPINFO,
    BITMAPINFOHEADER, CAPTUREBLT, DIB_RGB_COLORS, SRCCOPY,
};
use windows::Win32::UI::WindowsAndMessaging::{GetAncestor, WindowFromPoint, GA_ROOT};

use crate::geom::Rect;

/// 画面の `r`（物理 px）を BGRA で取る。上から下の行の順。
pub fn grab(r: Rect) -> Option<Vec<u8>> {
    if r.w <= 0 || r.h <= 0 {
        return None;
    }
    unsafe {
        let screen = GetDC(None);
        let mem = CreateCompatibleDC(Some(screen));
        let mut info = BITMAPINFO::default();
        info.bmiHeader.biSize = std::mem::size_of::<BITMAPINFOHEADER>() as u32;
        info.bmiHeader.biWidth = r.w;
        info.bmiHeader.biHeight = -r.h; // 上から下
        info.bmiHeader.biPlanes = 1;
        info.bmiHeader.biBitCount = 32;
        let mut bits = std::ptr::null_mut();
        let out = match CreateDIBSection(Some(mem), &info, DIB_RGB_COLORS, &mut bits, None, 0) {
            Ok(bmp) => {
                let old = SelectObject(mem, bmp.into());
                let ok = BitBlt(mem, 0, 0, r.w, r.h, Some(screen), r.x, r.y, SRCCOPY | CAPTUREBLT).is_ok();
                let px = ok.then(|| std::slice::from_raw_parts(bits as *const u8, (r.w * r.h * 4) as usize).to_vec());
                SelectObject(mem, old);
                let _ = DeleteObject(bmp.into());
                px
            }
            Err(_) => None,
        };
        let _ = DeleteDC(mem);
        ReleaseDC(None, screen);
        out
    }
}

/// 画面の `r` が、対象の窓 `target` で見えているか（中央と四隅の近くを調べる）。
/// オーバーレイはクリック透過なので WindowFromPoint には出てこない。
pub fn visible(target: HWND, r: Rect) -> bool {
    let inset = (r.w.min(r.h) / 6).clamp(1, 6);
    let points = [
        (r.x + r.w / 2, r.y + r.h / 2),
        (r.x + inset, r.y + inset),
        (r.x + r.w - 1 - inset, r.y + inset),
        (r.x + inset, r.y + r.h - 1 - inset),
        (r.x + r.w - 1 - inset, r.y + r.h - 1 - inset),
    ];
    points.iter().all(|&(x, y)| unsafe {
        let h = WindowFromPoint(POINT { x, y });
        !h.is_invalid() && GetAncestor(h, GA_ROOT) == target
    })
}

/// 2 枚の画素（同じ大きさの BGRA）で、どれかの色が 40 以上違う画素の割合。大きさが違えば 1。
pub fn diff_ratio(a: &[u8], b: &[u8]) -> f32 {
    if a.len() != b.len() || a.is_empty() {
        return 1.0;
    }
    let n = a.len() / 4;
    let changed = a
        .as_chunks::<4>()
        .0
        .iter()
        .zip(b.as_chunks::<4>().0)
        .filter(|(p, q)| (0..3).any(|k| (p[k] as i32 - q[k] as i32).abs() > 40))
        .count();
    changed as f32 / n as f32
}
