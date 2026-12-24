//! R1（英語の行を読む小さいモデル）で 1 行を読む（取り決め §3 の C）。docs/handoff/model/stage1/rec_read.py の写し:
//! 1. 正面に直す: 復号の行のベースライン（窓の px）と x 高さから、ベースラインの 1.55 x 上 〜 0.6 x 下を、高さ 32 px の
//!    正面の絵にする。左右はベースラインの両端。幅は縮めない（長い行はそのまま長い）。
//! 2. 読む: 幅 512 px ごとに R1 を流す。512 px を超える行は、64 px 重ねて 448 px ずつずらした窓で読み、時刻（4 px）ごとに
//!    「窓の端からいちばん遠い窓」の出力をつないで、CTC の貪欲な復号をする。512 px の中の余りは、切り出しの平均の色で埋める。
//!
//! 出力の字は ASCII と `〓`（かな・漢字。R1 v3）。〓 は `look::typeset::is_ja` の範囲なので、`uia::english_line` がそのまま効く。

/// 正面に直した行の高さ・R1 に 1 回で渡す幅・時刻 1 つの幅・窓の重ね
pub const LINE_H: usize = 32;
pub const LINE_W: usize = 512;
const STEP: usize = 4;
const OVERLAP: usize = 64;

/// R1 の出力の字（1 番から。0 番は CTC の空き）。metadata の `kasane.charset`（JSON の文字列）、無ければ ASCII と 〓。
pub fn charset(meta: Option<&str>) -> Vec<char> {
    meta.and_then(|v| serde_json::from_str::<String>(v).ok())
        .map(|s| s.chars().collect())
        .unwrap_or_else(|| (32u8..127).map(char::from).chain(std::iter::once('〓')).collect())
}

/// 窓の絵（BGRA、幅 `w`・高さ `h`）から、ベースライン `base`（左端・右端、窓の px）と x 高さ `xh` の行を、高さ 32 px の
/// 正面の RGB の絵にする。戻り値は (RGB、幅)。
/// 補間は rec_read.py（PIL の AFFINE・BICUBIC）と同じ: a = −1 の 3 次で 4x4 の画素を混ぜ（窓の外の画素は端の画素）、
/// 出力の画素の中心が窓の外なら黒。双線形にすると、本物の窓の 37 行のうち 3 行で字が 1 つ違った（大文字・小文字など）。
pub fn rectify(bgra: &[u8], w: usize, h: usize, base: [[f32; 2]; 2], xh: f32) -> (Vec<u8>, usize) {
    let (dx, dy) = (base[1][0] - base[0][0], base[1][1] - base[0][1]);
    let len = (dx * dx + dy * dy).sqrt().max(1e-6);
    let u = [dx / len, dy / len];
    let n = [-u[1], u[0]];
    let top = [base[0][0] - 1.55 * xh * n[0], base[0][1] - 1.55 * xh * n[1]];
    let s = LINE_H as f32 / (2.15 * xh.max(1e-3));
    let out_w = ((len * s).round() as usize).max(1);
    // PIL の v1 + d (p2 + d (p3 + d p4)) を、4 つの画素の重みにした物
    // （PIL と同じく f64 で。f32 では、字の間が際どい行で空白が 1 つ消えた）
    let weights = |d: f64| {
        let (d2, d3) = (d * d, d * d * d);
        [-d + 2.0 * d2 - d3, 1.0 - 2.0 * d2 + d3, d + d2 - d3, d3 - d2]
    };
    let mut out = vec![0u8; LINE_H * out_w * 3];
    for oy in 0..LINE_H {
        for ox in 0..out_w {
            // 出力 (X, Y) → 入力 = top + (X / s) u + (Y / s) n（画素の中心どうし）
            let (fx, fy) = ((ox as f32 + 0.5) / s, (oy as f32 + 0.5) / s);
            let cx = top[0] + fx * u[0] + fy * n[0];
            let cy = top[1] + fx * u[1] + fy * n[1];
            if !(cx >= 0.0 && cy >= 0.0 && cx < w as f32 && cy < h as f32) {
                continue;
            }
            let (sx, sy) = (cx as f64 - 0.5, cy as f64 - 0.5);
            let (x0, y0) = (sx.floor() as i32, sy.floor() as i32);
            let (wx, wy) = (weights(sx - x0 as f64), weights(sy - y0 as f64));
            let xs = [-1, 0, 1, 2].map(|d| (x0 + d).clamp(0, w as i32 - 1) as usize * 4);
            let mut acc = [0f64; 3];
            for (j, wy) in wy.into_iter().enumerate() {
                let y = (y0 + j as i32 - 1).clamp(0, h as i32 - 1) as usize;
                let row = &bgra[y * w * 4..(y + 1) * w * 4];
                let mut r = [0f64; 3];
                for (x, wx) in xs.into_iter().zip(wx) {
                    r[0] += wx * row[x] as f64;
                    r[1] += wx * row[x + 1] as f64;
                    r[2] += wx * row[x + 2] as f64;
                }
                (0..3).for_each(|c| acc[c] += wy * r[c]);
            }
            let o = (oy * out_w + ox) * 3;
            // BGR → RGB
            (0..3).for_each(|c| out[o + c] = acc[2 - c].clamp(0.0, 255.0) as u8);
        }
    }
    (out, out_w)
}

/// 幅 `w`（4 の倍数）を覆う、512 px の窓の左端の並び（rec_read.py の `windows`）。
pub fn windows(w: usize) -> Vec<usize> {
    if w <= LINE_W {
        return vec![0];
    }
    let mut v: Vec<usize> = (0..w - LINE_W).step_by(LINE_W - OVERLAP).collect();
    v.push(w - LINE_W);
    v.sort_unstable();
    v.dedup();
    v
}

/// 正面に直した行（RGB、幅 `cw`）を、512 px の窓の R1 の入力（[3, 32, 512] の RGB/255）の並びにする。窓の左端も返す。
pub fn inputs(crop: &[u8], cw: usize) -> (Vec<Vec<f32>>, Vec<usize>) {
    let n = (crop.len() / 3).max(1);
    let mut fill = [0u64; 3];
    for p in crop.chunks_exact(3) {
        (0..3).for_each(|c| fill[c] += p[c] as u64);
    }
    let fill = fill.map(|v| (v / n as u64) as u8);
    let w4 = LINE_W.max(cw.div_ceil(STEP) * STEP);
    let starts = windows(w4);
    let plane = LINE_H * LINE_W;
    let tiles = starts
        .iter()
        .map(|&s| {
            let mut t = vec![0f32; 3 * plane];
            let inside = cw.saturating_sub(s).min(LINE_W);
            for y in 0..LINE_H {
                let row = &crop[(y * cw + s) * 3..(y * cw + s + inside) * 3];
                for (x, p) in row.chunks_exact(3).enumerate() {
                    (0..3).for_each(|c| t[c * plane + y * LINE_W + x] = p[c] as f32 / 255.0);
                }
                for x in inside..LINE_W {
                    (0..3).for_each(|c| t[c * plane + y * LINE_W + x] = fill[c] as f32 / 255.0);
                }
            }
            t
        })
        .collect();
    (tiles, starts)
}

/// 窓ごとの出力（[字の数, 128] の logits。並びは [字][時刻]）を、時刻ごとに「窓の端からいちばん遠い窓」の物でつなぎ、
/// CTC の貪欲な復号をする。戻り値は文と、字ごとの確からしさと、字ごとの位置（正面に直した行の px。字が出た時刻の
/// 続きの真ん中 × 時刻 1 つの幅 `STEP`。設計 wave3 §1: 出力の列 × 入力の幅 ÷ 列の数）。
pub fn decode(outs: &[Vec<f32>], starts: &[usize], classes: usize, charset: &[char]) -> (String, Vec<f32>, Vec<f32>) {
    let steps = LINE_W / STEP;
    let total = starts.last().map_or(steps, |s| s / STEP + steps);
    let (mut text, mut conf, mut prev) = (String::new(), Vec::<f32>::new(), 0usize);
    // 字ごとの、出た時刻の始めと終わり
    let mut span: Vec<(usize, usize)> = Vec::new();
    for t in 0..total {
        let Some((k, o)) = window_at(outs, starts, t) else { continue };
        let logit = |c: usize| o[c * steps + k];
        let best = (0..classes).fold(0, |b, c| if logit(c) > logit(b) { c } else { b });
        let m = logit(best);
        let sum: f32 = (0..classes).map(|c| (logit(c) - m).exp()).sum();
        let p = 1.0 / sum;
        if best != prev && best != 0 {
            if let Some(ch) = charset.get(best - 1) {
                text.push(*ch);
                conf.push(p);
                span.push((t, t));
            }
        } else if best == prev && best != 0 {
            if let Some(c) = conf.last_mut() {
                *c = c.max(p);
            }
            if let Some(s) = span.last_mut() {
                s.1 = t;
            }
        }
        prev = best;
    }
    let cols = span.into_iter().map(|(a, b)| (a + b + 1) as f32 / 2.0 * STEP as f32).collect();
    (text, conf, cols)
}

/// 時刻 `t` を受け持つ窓（窓の端からいちばん遠い物）と、その窓の中の時刻
fn window_at<'a>(outs: &'a [Vec<f32>], starts: &[usize], t: usize) -> Option<(usize, &'a Vec<f32>)> {
    let steps = LINE_W / STEP;
    let own = starts.iter().zip(outs).filter_map(|(&s, o)| {
        let k = t.checked_sub(s / STEP).filter(|k| *k < steps)?;
        Some((k.min(steps - 1 - k), k, o))
    });
    own.max_by_key(|(d, _, _)| *d).map(|(_, k, o)| (k, o))
}

/// 窓をつないだ logits（時刻 × 字）。時刻ごとの窓の選び方は `decode` と同じ。
pub fn merged(outs: &[Vec<f32>], starts: &[usize], classes: usize) -> Vec<f32> {
    let steps = LINE_W / STEP;
    let total = starts.last().map_or(steps, |s| s / STEP + steps);
    let mut out = Vec::with_capacity(total * classes);
    for (k, o) in (0..total).filter_map(|t| window_at(outs, starts, t)) {
        out.extend((0..classes).map(|c| o[c * steps + k]));
    }
    out
}

/// 正面に直した行の x（px）を、窓の絵の座標の、ベースラインの上の点の x に戻す（`rectify` の逆）。
pub fn window_x(base: [[f32; 2]; 2], xh: f32, x: f32) -> f32 {
    let (dx, dy) = (base[1][0] - base[0][0], base[1][1] - base[0][1]);
    let len = (dx * dx + dy * dy).sqrt().max(1e-6);
    let s = LINE_H as f32 / (2.15 * xh.max(1e-3));
    base[0][0] + x / s * dx / len
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn long_lines_are_read_in_overlapping_windows() {
        // rec_read.py と同じ: 512 ずつ、重ね 64（448 ずつ）、最後は右端に合わせる
        assert_eq!(windows(512), vec![0]);
        assert_eq!(windows(1000), vec![0, 448, 488]);
        assert_eq!(windows(1400), vec![0, 448, 888]);
    }

    #[test]
    fn ctc_merges_repeats_and_drops_blanks() {
        // 字の数 3（0 = 空き、1 = 'a'、2 = 'b'）、時刻 128。a a 空き a b b → "aab"
        let steps = LINE_W / STEP;
        let mut o = vec![0f32; 3 * steps];
        let seq = [1, 1, 0, 1, 2, 2];
        for t in 0..steps {
            let c = seq.get(t).copied().unwrap_or(0);
            o[c * steps + t] = 5.0;
        }
        let (text, conf, cols) = decode(&[o], &[0], 3, &['a', 'b']);
        assert_eq!(text, "aab");
        assert_eq!(conf.len(), 3);
        assert!(conf.iter().all(|c| *c > 0.9));
        // 字の位置: 時刻 0〜1・3・4〜5 の真ん中 × 4 px
        assert_eq!(cols, vec![4.0, 14.0, 20.0]);
        // 窓の座標へ: x 高さ 10 の水平な行（1 px = 21.5 / 32 窓の px）、左端 100
        let x = window_x([[100.0, 40.0], [300.0, 40.0]], 10.0, 32.0);
        assert!((x - 121.5).abs() < 1e-3);
    }

    #[test]
    fn a_level_line_is_cut_from_the_baseline_up() {
        // 幅 100・高さ 60 の白い絵の、y 20〜39 だけ黒い帯。ベースライン y 40、x 高さ 10 → 上へ 15.5 px・下へ 6 px を 32 px に
        let (w, h) = (100, 60);
        let mut bgra = vec![255u8; w * h * 4];
        for y in 20..40 {
            for x in 0..w {
                bgra[(y * w + x) * 4..(y * w + x) * 4 + 3].copy_from_slice(&[0, 0, 0]);
            }
        }
        let (rgb, cw) = rectify(&bgra, w, h, [[10.0, 40.0], [90.0, 40.0]], 10.0);
        // 幅は 80 px × 32 / 21.5
        assert_eq!(cw, (80.0f32 * 32.0 / 21.5).round() as usize);
        // 上の端（y 24.5 の辺り）は帯の中で黒、下の端（y 46 の辺り）は白
        assert!(rgb[(2 * cw + cw / 2) * 3] < 30);
        assert!(rgb[(30 * cw + cw / 2) * 3] > 220);
        // 512 px の窓 1 つに収まり、余りは平均の色で埋まる
        let (tiles, starts) = inputs(&rgb, cw);
        assert_eq!((tiles.len(), starts), (1, vec![0]));
        assert_eq!(tiles[0].len(), 3 * LINE_H * LINE_W);
    }
}
