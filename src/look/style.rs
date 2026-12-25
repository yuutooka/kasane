//! Text style from pixels (OCR path; UIA attributes win when present).
//! Colour from RAW pixels (top 15 % luminance contrast — ClearType fringes have less), vertical metrics from the
//! row profile, slant by shear search, underline as a long run below the baseline, alignment from line edges.
#![allow(clippy::needless_range_loop)]
use super::erase::{Bx, Rgb};

#[derive(Debug, Clone)]
pub struct LineGeom {
    pub top: usize,
    pub bottom: usize,
    pub base: usize,
    pub xtop: usize,
    pub asc: usize,
    pub left: usize,
    pub right: usize,
}

#[derive(Debug, Clone)]
pub struct TextStyle {
    pub fg: [f32; 3],
    pub outline: Option<[f32; 3]>,
    /// "visual em": cap/ascender height / 0.71 (what the eye compares; display fonts read larger)
    pub em: f32,
    pub cap_h: f32,
    pub x_h: f32,
    pub stroke_over_xh: f32,
    pub weight_class: i32, // 300 / 400 / 600 / 700
    pub slant_deg: f32,
    pub italic: bool,
    pub underline: bool,
    pub align: Option<char>, // 'L' 'C' 'R' (needs 2+ lines)
    pub pitch: Option<f32>,
    pub lines: Vec<LineGeom>,
}

#[inline]
fn luma(p: [f32; 3]) -> f32 {
    0.114 * p[0] + 0.587 * p[1] + 0.299 * p[2]
}

fn pct(v: &mut [f32], q: f32) -> f32 {
    if v.is_empty() {
        return 0.0;
    }
    let k = ((v.len() - 1) as f32 * q) as usize;
    v.select_nth_unstable_by(k, |a, b| a.partial_cmp(b).unwrap());
    v[k]
}

/// `ink` = undilated text mask (residual mask) of the region; `bg_at` = background model.
pub fn estimate(img: &Rgb, ink: &[u8], inner: Bx, bg_at: impl Fn(usize, usize) -> [f32; 3]) -> TextStyle {
    estimate_lines(img, ink, inner, &[], bg_at)
}

/// `estimate` に、読んだ行の箱 `boxes`（1 行に 1 つ。空なら使わない）を渡す形。行の間が詰まっていて、上の行の g・p・y と
/// 下の行の背の高い字が同じ高さに並ぶと、字の画素のある高さが途切れず、前は 2 行を 1 行とみなして字の大きさを 2 倍に
/// 見ていた。行の箱が分かっていれば、箱ごとに、その中の字の画素のある高さを 1 行とする。箱が上下に重なっている所
/// （消すために下へ広げた箱）は、重なりの中で字の画素がいちばん少ない高さで切る。
pub fn estimate_lines(
    img: &Rgb,
    ink: &[u8],
    inner: Bx,
    boxes: &[Bx],
    bg_at: impl Fn(usize, usize) -> [f32; 3],
) -> TextStyle {
    let (w, h) = (img.w, img.h);
    // 取り込み範囲の端では、analysis の右端・下端だけが画面外へ丸められることがある。その場合でも
    // inner は元の座標系のままなので、ここで必ず実画素の範囲に収める。候補領域を広げた Normal 配置でも
    // 文字スタイル推定の添字が取り込み画像の外へ出ないようにする。
    let x0 = inner.0.min(w.saturating_sub(1));
    let y0 = inner.1.min(h.saturating_sub(1));
    let x1 = inner.2.min(w).max(x0 + 1);
    let y1 = inner.3.min(h).max(y0 + 1);
    let inner = (x0, y0, x1, y1);
    // --- colour ---
    let mut lc = Vec::new();
    for y in y0..y1 {
        for x in x0..x1 {
            if ink[y * w + x] != 0 {
                lc.push((luma(img.at(x, y)) - luma(bg_at(x, y))).abs());
            }
        }
    }
    let thr = pct(&mut lc.clone(), 0.85);
    let mut ch: [Vec<f32>; 3] = [vec![], vec![], vec![]];
    for y in y0..y1 {
        for x in x0..x1 {
            let i = y * w + x;
            if ink[i] != 0 && (luma(img.at(x, y)) - luma(bg_at(x, y))).abs() >= thr {
                for c in 0..3 {
                    ch[c].push(img.px[i][c]);
                }
            }
        }
    }
    let mut fg = [pct(&mut ch[0], 0.5), pct(&mut ch[1], 0.5), pct(&mut ch[2], 0.5)];
    // outline: many ink pixels far from fg AND off the bg->fg segment (ClearType fringes stay on it after 3-tap)
    let mut outline = detect_outline(img, ink, inner, fg, &bg_at);
    if let Some(o) = outline {
        // the fill is the colour of the stroke interiors (pixels whose 4 neighbours are ink); swap if needed
        let near = |p: [f32; 3], q: [f32; 3]| (p[0] - q[0]).powi(2) + (p[1] - q[1]).powi(2) + (p[2] - q[2]).powi(2);
        let (mut to_fg, mut to_o) = (0, 0);
        for y in y0.max(1)..y1.min(h - 1) {
            for x in x0.max(1)..x1.min(w - 1) {
                let i = y * w + x;
                if ink[i] != 0 && ink[i - 1] != 0 && ink[i + 1] != 0 && ink[i - w] != 0 && ink[i + w] != 0 {
                    // two pixels deeper still: only true interiors
                    if x >= 2 && x + 2 < w && ink[i - 2] != 0 && ink[i + 2] != 0 {
                        if near(img.px[i], fg) < near(img.px[i], o) {
                            to_fg += 1
                        } else {
                            to_o += 1
                        }
                    }
                }
            }
        }
        if to_o > to_fg {
            outline = Some(fg);
            fg = o;
        }
    }
    // --- lines from the row profile ---
    let rows: Vec<usize> = (0..h).map(|y| (x0..x1).filter(|&x| ink[y * w + x] != 0).count()).collect();
    let mut bands = Vec::new();
    let mut y = 0;
    while y < h {
        if rows[y] > 0 {
            let s = y;
            while y < h && rows[y] > 0 {
                y += 1;
            }
            bands.push((s, y));
        } else {
            y += 1;
        }
    }
    if !boxes.is_empty() {
        let mut spans: Vec<(usize, usize)> = boxes.iter().map(|b| (b.1.min(h), b.3.min(h))).collect();
        spans.sort_unstable();
        for i in 1..spans.len() {
            let (a, z) = (spans[i].0, spans[i - 1].1);
            if a < z {
                // いちばん字の画素の少ない高さ（同じなら真ん中に近い方）
                let mid = (a + z) / 2;
                let cut = (a..z).min_by_key(|&y| (rows[y], y.abs_diff(mid))).unwrap_or(mid);
                (spans[i - 1].1, spans[i].0) = (cut, cut);
            }
        }
        let by_box: Vec<(usize, usize)> = spans
            .into_iter()
            .filter_map(|(a, z)| {
                let first = (a..z).find(|&y| rows[y] > 0)?;
                let last = (a..z).rev().find(|&y| rows[y] > 0)?;
                Some((first, last + 1))
            })
            .collect();
        if !by_box.is_empty() {
            bands = by_box;
        }
    }
    let tallest = bands.iter().map(|(a, b)| b - a).max().unwrap_or(1);
    let mut merged: Vec<(usize, usize)> = Vec::new();
    for (a, b) in bands {
        if let Some(last) = merged.last_mut() {
            if (b - a) * 100 < tallest * 35 && a - last.1 < 4 {
                last.1 = b;
                continue;
            }
        }
        merged.push((a, b));
    }
    // 低すぎる帯（上下の隣の行の文字の端が入ったもの）は行に数えない
    if merged.iter().any(|(a, b)| (b - a) * 100 >= tallest * 35) {
        merged.retain(|(a, b)| (b - a) * 100 >= tallest * 35);
    }
    if merged.is_empty() {
        // 文字の箱の中に文字の画素が無い（箱の外にだけある）: 箱そのものを 1 行とみなす
        merged.push((y0.min(h.saturating_sub(1)), y1.clamp(y0 + 1, h.max(y0 + 1))));
    }
    let lines: Vec<LineGeom> = merged
        .iter()
        .map(|&(a, b)| {
            let prof = &rows[a..b];
            let mx = *prof.iter().max().unwrap() as f32;
            let dense: Vec<usize> = (0..prof.len()).filter(|&i| prof[i] as f32 >= 0.40 * mx).collect();
            let asc = (0..prof.len()).find(|&i| prof[i] as f32 >= 0.06 * mx).unwrap_or(0);
            let cols: Vec<usize> = (x0..x1).filter(|&x| (a..b).any(|y| ink[y * w + x] != 0)).collect();
            LineGeom {
                top: a,
                bottom: b,
                base: a + dense.last().copied().unwrap_or(prof.len() - 1) + 1,
                xtop: a + dense.first().copied().unwrap_or(0),
                asc: a + asc,
                left: *cols.first().unwrap_or(&x0),
                right: cols.last().map(|v| v + 1).unwrap_or(x1),
            }
        })
        .collect();
    // 大きさは、字の高さが真ん中の行で見る（前は 1 行目: 大きな見出しから本文の小さな字へ続く文を 1 つにまとめると、
    // 和文が見出しの大きさになり、枠に入らずに切れた。2026-12-07 の Web ページ）。高さのそろった段落では同じ
    let mut by_cap: Vec<&LineGeom> = lines.iter().collect();
    by_cap.sort_by_key(|l| l.base - l.asc);
    let l0 = by_cap[(by_cap.len() - 1) / 2].clone();
    let cap_h = (l0.base - l0.asc) as f32;
    let x_h = (l0.base - l0.xtop) as f32;
    let em = cap_h / 0.71;
    // --- stroke width: ink area / skeleton length ~ area / (number of horizontal+vertical run starts) ---
    let sw = stroke_width(ink, w, inner);
    let sxh = sw / x_h.max(1.0);
    let weight_class = if sxh < 0.17 {
        300
    } else if sxh < 0.26 {
        400
    } else if sxh < 0.33 {
        600
    } else {
        700
    };
    let slant = slant_deg(ink, w, (x0, l0.top, x1, l0.bottom));
    let n_glyph_cols = l0.right - l0.left;
    let italic = slant >= 8.0 && n_glyph_cols as f32 > 6.0 * em;
    let underline =
        (l0.base..(l0.bottom + 2).min(h)).any(|yy| longest_run(&ink[yy * w + x0..yy * w + x1]) as f32 > 3.0 * em);
    let (align, pitch) = if lines.len() >= 2 {
        let sd = |v: Vec<f32>| {
            let m = v.iter().sum::<f32>() / v.len() as f32;
            (v.iter().map(|a| (a - m).powi(2)).sum::<f32>() / v.len() as f32).sqrt()
        };
        let body = if lines.len() > 2 { &lines[..lines.len() - 1] } else { &lines[..] };
        let sl = sd(lines.iter().map(|l| l.left as f32).collect());
        let sr = if lines.len() > 2 { sd(body.iter().map(|l| l.right as f32).collect()) } else { f32::MAX };
        let sc = sd(lines.iter().map(|l| (l.left + l.right) as f32 / 2.0).collect());
        // 1 行目だけ字下げした段落（両端揃えの本文など）は左揃え。最後の短い行を除くと右端もそろうので、右揃えと取り違える
        let indent = lines[0].left as f32 - lines[1].left as f32;
        let indented = lines.len() > 2 && indent > 0.0 && indent <= 4.0 * em
            && sd(lines[1..].iter().map(|l| l.left as f32).collect()) < 0.15 * em;
        let a = if indented || sl < 0.15 * em || (sl <= sr && sl <= sc) {
            'L'
        } else if sr < sc {
            'R'
        } else {
            'C'
        };
        // 行の送りは 1 行目から最後の行まで（大きさを見る行 `l0` は真ん中の行のことがある）
        let p = (lines.last().unwrap().base - lines[0].base) as f32 / (lines.len() - 1) as f32;
        (Some(a), Some(p))
    } else {
        (None, None)
    };
    TextStyle {
        fg,
        outline,
        em,
        cap_h,
        x_h,
        stroke_over_xh: sxh,
        weight_class,
        slant_deg: slant,
        italic,
        underline,
        align,
        pitch,
        lines,
    }
}

fn detect_outline(
    img: &Rgb,
    ink: &[u8],
    inner: Bx,
    fg: [f32; 3],
    bg_at: &impl Fn(usize, usize) -> [f32; 3],
) -> Option<[f32; 3]> {
    let (x0, y0, x1, y1) = inner;
    let w = img.w;
    let (mut s, mut n, mut tot) = ([0f32; 3], 0f32, 0f32);
    for y in y0..y1 {
        for x in x0 + 1..x1 - 1 {
            if ink[y * w + x] == 0 {
                continue;
            }
            tot += 1.0;
            // 3-tap horizontal average folds ClearType fringes back onto the bg->fg segment
            let p = [0, 1, 2].map(|c| (img.at(x - 1, y)[c] + img.at(x, y)[c] + img.at(x + 1, y)[c]) / 3.0);
            let b = bg_at(x, y);
            let v = [fg[0] - b[0], fg[1] - b[1], fg[2] - b[2]];
            let vv = (v[0] * v[0] + v[1] * v[1] + v[2] * v[2]).max(1.0);
            let d = [p[0] - b[0], p[1] - b[1], p[2] - b[2]];
            let t = (d[0] * v[0] + d[1] * v[1] + d[2] * v[2]) / vv;
            let perp = ((d[0] - t * v[0]).powi(2) + (d[1] - t * v[1]).powi(2) + (d[2] - t * v[2]).powi(2)).sqrt();
            if t < -0.15 || perp > 45.0 {
                for c in 0..3 {
                    s[c] += p[c];
                }
                n += 1.0;
            }
        }
    }
    (n > 0.2 * tot).then(|| [s[0] / n, s[1] / n, s[2] / n])
}

fn stroke_stats(ink: &[u8], w: usize, inner: Bx) -> (usize, usize) {
    let (x0, y0, x1, y1) = inner;
    let (mut area, mut runs) = (0, 0);
    for y in y0..y1 {
        let mut prev = 0;
        for x in x0..x1 {
            let v = ink[y * w + x];
            area += v as usize;
            if v != 0 && prev == 0 {
                runs += 1;
            }
            prev = v;
        }
    }
    let mut vruns = 0;
    for x in x0..x1 {
        let mut prev = 0;
        for y in y0..y1 {
            let v = ink[y * w + x];
            if v != 0 && prev == 0 {
                vruns += 1;
            }
            prev = v;
        }
    }
    // a stroke of width s and length L gives ~L horizontal-or-vertical runs in total; area ~ s*L
    (area, (runs + vruns) / 2)
}

fn longest_run(row: &[u8]) -> usize {
    let (mut best, mut cur) = (0, 0);
    for &v in row {
        cur = if v != 0 { cur + 1 } else { 0 };
        best = best.max(cur);
    }
    best
}

/// Shear that makes the column projection sharpest (sum of squares), -4..21 degrees.
pub fn slant_deg(ink: &[u8], w: usize, b: Bx) -> f32 {
    let (x0, y0, x1, y1) = b;
    let hmid = (y0 + y1) as f32 / 2.0;
    let mut best = (0.0f32, -1.0f64);
    for d in -4..=21 {
        let s = (d as f32).to_radians().tan();
        let mut hist = vec![0f64; (x1 - x0) + (y1 - y0) * 2 + 4];
        let off = (y1 - y0) as f32 + 2.0;
        for y in y0..y1 {
            for x in x0..x1 {
                if ink[y * w + x] != 0 {
                    let c = ((x - x0) as f32 + (y as f32 - hmid) * s + off).round() as usize;
                    let last = hist.len() - 1;
                    hist[c.min(last)] += 1.0;
                }
            }
        }
        let sc: f64 = hist.iter().map(|v| v * v).sum();
        if sc > best.1 {
            best = (d as f32, sc);
        }
    }
    best.0
}

/// Stroke width: median over ink pixels of min(horizontal run, vertical run) through the pixel.
pub fn stroke_width(ink: &[u8], w: usize, b: Bx) -> f32 {
    let (x0, y0, x1, y1) = b;
    let (bw, bh) = (x1 - x0, y1 - y0);
    let mut hr = vec![0u16; bw * bh];
    let mut vr = vec![0u16; bw * bh];
    for y in 0..bh {
        let mut x = 0;
        while x < bw {
            if ink[(y + y0) * w + x + x0] == 0 {
                x += 1;
                continue;
            }
            let s = x;
            while x < bw && ink[(y + y0) * w + x + x0] != 0 {
                x += 1;
            }
            for k in s..x {
                hr[y * bw + k] = (x - s) as u16;
            }
        }
    }
    for x in 0..bw {
        let mut y = 0;
        while y < bh {
            if ink[(y + y0) * w + x + x0] == 0 {
                y += 1;
                continue;
            }
            let s = y;
            while y < bh && ink[(y + y0) * w + x + x0] != 0 {
                y += 1;
            }
            for k in s..y {
                vr[k * bw + x] = (y - s) as u16;
            }
        }
    }
    let mut v: Vec<f32> = (0..bw * bh).filter(|&i| hr[i] > 0).map(|i| hr[i].min(vr[i]) as f32).collect();
    pct(&mut v, 0.5)
}

/// ClearType かグレーかの判定。ClearType の縁の画素は、地の色→文字色の線分から色ずれで外れる
/// （グレーの AA はほぼ線分の上に乗る）。スコア 0.06 を境に 22/22 例で正しく分かれた（調査 A）。
pub fn looks_cleartype(img: &Rgb, mask: &[u8], bg: [f32; 3], fg: [f32; 3]) -> (bool, f32) {
    let v = [fg[0] - bg[0], fg[1] - bg[1], fg[2] - bg[2]];
    let vv = (v[0] * v[0] + v[1] * v[1] + v[2] * v[2]).max(1.0);
    let (mut s, mut n) = (0f32, 0f32);
    for (i, &m) in mask.iter().enumerate() {
        if m == 0 {
            continue;
        }
        let p = img.px[i];
        let d = [p[0] - bg[0], p[1] - bg[1], p[2] - bg[2]];
        let t = ((d[0] * v[0] + d[1] * v[1] + d[2] * v[2]) / vv).clamp(0.0, 1.0);
        if !(0.15..=0.85).contains(&t) {
            continue; // 文字に一部だけかかった縁の画素だけが AA の違いを表す
        }
        let off = ((d[0] - t * v[0]).powi(2) + (d[1] - t * v[1]).powi(2) + (d[2] - t * v[2]).powi(2)).sqrt();
        s += off / vv.sqrt();
        n += 1.0;
    }
    let score = s / n.max(1.0);
    (score > 0.06, score)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn estimate_clips_an_inner_box_when_capture_ends_at_the_analysis_edge() {
        // 字の箱は y=6 までを指すが、実際に取り込めた analysis は 5 行だけという、画面端の候補配置を再現する。
        let img = Rgb { w: 8, h: 5, px: vec![[220.0, 220.0, 220.0]; 8 * 5] };
        let mut ink = vec![0; 8 * 5];
        ink[4 * 8 + 3] = 1;
        let style = estimate(&img, &ink, (1, 1, 7, 6), |_, _| [220.0, 220.0, 220.0]);
        assert!(!style.lines.is_empty());
        assert!(style.lines.iter().all(|line| line.bottom <= img.h && line.right <= img.w));
    }
}
