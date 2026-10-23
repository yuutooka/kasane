//! Paint one translated block into a premultiplied surface (kasane: one DComp surface per block).
//!
//! Patch alpha = 255 on (original text mask dilated 2 px) ∪ (Japanese line boxes + 2 px), 1 px feather, 0 elsewhere:
//! - ClearType needs opaque destination pixels under the glyphs (D2D falls back to grey AA over transparent ones);
//! - outside the text the app's live pixels keep showing (hover highlights etc. are not frozen by our patch).
use super::erase::{dilate, Rgb};
use windows::core::*;
use windows::Win32::Graphics::Direct2D::Common::*;
use windows::Win32::Graphics::Direct2D::*;
use windows::Win32::Graphics::DirectWrite::*;
use windows::Win32::Graphics::Dxgi::Common::*;
use windows_numerics::Vector2;

pub struct Block<'a> {
    pub erased: &'a Rgb, // erased region (same size as the surface)
    pub mask: &'a [u8],  // undilated or 1-px-dilated text mask of the original
    pub layout: &'a IDWriteTextLayout,
    pub origin: Vector2, // layout origin in surface px (baseline already snapped by the caller)
    pub fg: D2D1_COLOR_F,
    pub text: &'a str,         // the layout's text (for per-script anti-aliasing)
    pub latin_cleartype: bool, // Latin/digit runs: match the original's AA (compose::looks_cleartype)
    pub ja_cleartype: bool,    // Japanese runs: false by default (user preferred grey AA for kanji/kana)
    pub outline: Option<(D2D1_COLOR_F, f32)>,
    pub runs: &'a [(DWRITE_TEXT_RANGE, D2D1_COLOR_F, bool)], // colour runs (links): range, colour, underline
    /// kasane: this rectangle (x0, y0, x1, y1) is fully opaque too (translations that spill below their box)
    pub solid: Option<(usize, usize, usize, usize)>,
}

/// Premultiplied BGRA patch: erased pixels with the alpha described above.
pub fn patch_pixels(b: &Block) -> Result<Vec<u8>> {
    let (w, h) = (b.erased.w, b.erased.h);
    let mut a = dilate(b.mask, w, h, 2);
    // Japanese line boxes (+2 px)
    unsafe {
        let mut n = 0u32;
        let _ = b.layout.GetLineMetrics(None, &mut n);
        let len = {
            let mut tm = DWRITE_TEXT_METRICS::default();
            b.layout.GetMetrics(&mut tm)?;
            tm.lineCount
        };
        let _ = len;
        let mut cnt = 0u32;
        let _ = b.layout.HitTestTextRange(0, u32::MAX / 2, 0.0, 0.0, None, &mut cnt);
        let mut hm = vec![DWRITE_HIT_TEST_METRICS::default(); cnt as usize];
        b.layout.HitTestTextRange(0, u32::MAX / 2, 0.0, 0.0, Some(&mut hm), &mut cnt)?;
        // 行の箱は行送りの高さがあり、上下の行の文字（g・y の下に伸びる部分など）にかかる。
        // 塗るのは文字の高さ（em 箱。行の中央にある）だけにする。行の高さいっぱいに塗ると、
        // 上の行のブロックが消した文字を、元の画素で描き戻してしまう
        let mut em = 0.0f32;
        let _ = b.layout.GetFontSize(0, &mut em, None);
        for r in &hm[..cnt as usize] {
            let half = if em > 0.0 { (0.55 * em).min(r.height / 2.0) } else { r.height / 2.0 };
            let mid = b.origin.Y + r.top + r.height / 2.0;
            let x0 = (b.origin.X + r.left - 2.0).floor().max(0.0) as usize;
            let y0 = (mid - half - 2.0).floor().max(0.0) as usize;
            let x1 = ((b.origin.X + r.left + r.width + 2.0).ceil() as usize).min(w);
            let y1 = ((mid + half + 2.0).ceil() as usize).min(h);
            for y in y0..y1 {
                for x in x0..x1 {
                    a[y * w + x] = 1;
                }
            }
        }
    }
    if let Some((x0, y0, x1, y1)) = b.solid {
        for y in y0..y1.min(h) {
            for x in x0..x1.min(w) {
                a[y * w + x] = 1;
            }
        }
    }
    // 1 px feather: border pixels of the opaque set get half alpha outside
    let outer = dilate(&a, w, h, 1);
    let mut px = vec![0u8; w * h * 4];
    for i in 0..w * h {
        let alpha = if a[i] != 0 {
            1.0
        } else if outer[i] != 0 {
            0.5
        } else {
            0.0
        };
        let p = b.erased.px[i];
        for c in 0..3 {
            px[i * 4 + c] = (p[c].clamp(0.0, 255.0) * alpha).round() as u8; // premultiplied
        }
        px[i * 4 + 3] = (alpha * 255.0).round() as u8;
    }
    Ok(px)
}

/// Draw the block into `dc` (a DComp surface's context after BeginDraw + offset transform, cleared to transparent).
pub fn paint(dc: &ID2D1DeviceContext, b: &Block) -> Result<()> {
    let (w, h) = (b.erased.w as u32, b.erased.h as u32);
    let px = patch_pixels(b)?;
    unsafe {
        let props = D2D1_BITMAP_PROPERTIES1 {
            pixelFormat: D2D1_PIXEL_FORMAT {
                format: DXGI_FORMAT_B8G8R8A8_UNORM,
                alphaMode: D2D1_ALPHA_MODE_PREMULTIPLIED,
            },
            dpiX: 96.0,
            dpiY: 96.0,
            ..Default::default()
        };
        let bmp = dc.CreateBitmap(D2D_SIZE_U { width: w, height: h }, Some(px.as_ptr() as *const _), w * 4, &props)?;
        dc.DrawImage(&bmp, None, None, D2D1_INTERPOLATION_MODE_NEAREST_NEIGHBOR, D2D1_COMPOSITE_MODE_SOURCE_OVER);
        let fb = dc.CreateSolidColorBrush(&b.fg, None)?;
        let clear = dc.CreateSolidColorBrush(&D2D1_COLOR_F { r: 0.0, g: 0.0, b: 0.0, a: 0.0 }, None)?;
        let scripts = script_runs(b.text);
        if let Some((oc, rad)) = b.outline {
            // game-style outline: 16 offset copies (what many engines do); grey AA for the outline
            let ob = dc.CreateSolidColorBrush(&oc, None)?;
            dc.SetTextAntialiasMode(D2D1_TEXT_ANTIALIAS_MODE_GRAYSCALE);
            for k in 0..16 {
                let t = k as f32 / 16.0 * std::f32::consts::TAU;
                dc.DrawTextLayout(
                    Vector2 { X: b.origin.X + rad * t.cos(), Y: b.origin.Y + rad * t.sin() },
                    b.layout,
                    &ob,
                    D2D1_DRAW_TEXT_OPTIONS_NONE,
                );
            }
        }
        // one pass per anti-aliasing mode: this pass's script in its colours, the other script transparent
        let passes: Vec<(bool, Option<bool>)> = if b.latin_cleartype == b.ja_cleartype {
            vec![(b.latin_cleartype, None)]
        } else {
            vec![(b.latin_cleartype, Some(false)), (b.ja_cleartype, Some(true))]
        };
        for (ct, only_ja) in passes {
            for (r, ja) in &scripts {
                if only_ja.is_none_or(|o| o == *ja) {
                    b.layout.SetDrawingEffect(&fb, *r)?;
                }
            }
            for (r, c, ul) in b.runs {
                let br = dc.CreateSolidColorBrush(c, None)?;
                b.layout.SetDrawingEffect(&br, *r)?;
                if *ul {
                    b.layout.SetUnderline(true, *r)?;
                }
            }
            if let Some(o) = only_ja {
                for (r, ja) in &scripts {
                    if *ja != o {
                        b.layout.SetDrawingEffect(&clear, *r)?;
                    }
                }
            }
            dc.SetTextAntialiasMode(if ct {
                D2D1_TEXT_ANTIALIAS_MODE_CLEARTYPE
            } else {
                D2D1_TEXT_ANTIALIAS_MODE_GRAYSCALE
            });
            dc.DrawTextLayout(b.origin, b.layout, &fb, D2D1_DRAW_TEXT_OPTIONS_NONE);
        }
    }
    Ok(())
}

/// Baseline snapping at fractional DPI: shift the origin so the first baseline lands on a whole pixel.
pub fn snap_origin(origin: Vector2, first_baseline: f32) -> Vector2 {
    let b = origin.Y + first_baseline;
    Vector2 { X: origin.X, Y: origin.Y + (b.round() - b) }
}

/// UTF-16 ranges of Japanese vs other runs.
pub fn script_runs(t: &str) -> Vec<(DWRITE_TEXT_RANGE, bool)> {
    let mut out: Vec<(DWRITE_TEXT_RANGE, bool)> = Vec::new();
    let mut pos = 0u32;
    for ch in t.chars() {
        let ja = super::typeset::is_ja(ch);
        let n = ch.len_utf16() as u32;
        match out.last_mut() {
            Some((r, j)) if *j == ja => r.length += n,
            _ => out.push((DWRITE_TEXT_RANGE { startPosition: pos, length: n }, ja)),
        }
        pos += n;
    }
    out
}
