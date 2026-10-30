//! Paint the Japanese of one translated block into a transparent premultiplied surface (kasane: the text layer of a
//! block; the ground that hides the original text is a separate layer, look/ground.rs, architecture-next §17.2).
//!
//! The glyphs sit on a transparent surface, so D2D draws them with grey anti-aliasing (ClearType needs opaque
//! destination pixels). Outside the original text the app's live pixels keep showing under the Japanese.
use windows::core::*;
use windows::Win32::Graphics::Direct2D::Common::*;
use windows::Win32::Graphics::Direct2D::*;
use windows::Win32::Graphics::DirectWrite::*;
use windows_numerics::Vector2;

pub struct Block<'a> {
    /// surface size (px)
    pub w: usize,
    pub h: usize,
    pub layout: &'a IDWriteTextLayout,
    pub origin: Vector2, // layout origin in surface px (baseline already snapped by the caller)
    pub fg: D2D1_COLOR_F,
    pub text: &'a str,         // the layout's text (for per-script anti-aliasing)
    pub latin_cleartype: bool, // Latin/digit runs: match the original's AA (only takes effect on an opaque surface)
    pub ja_cleartype: bool,    // Japanese runs: false by default (user preferred grey AA for kanji/kana)
    pub outline: Option<(D2D1_COLOR_F, f32)>,
    pub runs: &'a [(DWRITE_TEXT_RANGE, D2D1_COLOR_F, bool)], // colour runs (links): range, colour, underline
}

/// The Japanese line boxes (x0, y0, x1, y1), 2 px larger than the glyphs' em box (the rect ground shape paints them).
/// 行の箱は行送りの高さがあり、上下の行の文字（g・y の下に伸びる部分など）にかかる。塗るのは文字の高さ（em 箱。行の
/// 中央にある）だけにする。行の高さいっぱいに塗ると、上の行のブロックが消した文字を、元の画素で描き戻してしまう
pub fn line_boxes(b: &Block) -> Result<Vec<(usize, usize, usize, usize)>> {
    let (w, h) = (b.w, b.h);
    unsafe {
        let mut cnt = 0u32;
        let _ = b.layout.HitTestTextRange(0, u32::MAX / 2, 0.0, 0.0, None, &mut cnt);
        let mut hm = vec![DWRITE_HIT_TEST_METRICS::default(); cnt as usize];
        b.layout.HitTestTextRange(0, u32::MAX / 2, 0.0, 0.0, Some(&mut hm), &mut cnt)?;
        let mut em = 0.0f32;
        let _ = b.layout.GetFontSize(0, &mut em, None);
        Ok(hm[..cnt as usize]
            .iter()
            .map(|r| {
                let half = if em > 0.0 { (0.55 * em).min(r.height / 2.0) } else { r.height / 2.0 };
                let mid = b.origin.Y + r.top + r.height / 2.0;
                let x0 = (b.origin.X + r.left - 2.0).floor().max(0.0) as usize;
                let y0 = (mid - half - 2.0).floor().max(0.0) as usize;
                let x1 = ((b.origin.X + r.left + r.width + 2.0).ceil() as usize).min(w);
                let y1 = ((mid + half + 2.0).ceil() as usize).min(h);
                (x0, y0, x1, y1)
            })
            .collect())
    }
}

/// Draw the block's Japanese into `dc` (cleared to transparent).
pub fn paint(dc: &ID2D1DeviceContext, b: &Block) -> Result<()> {
    unsafe {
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
