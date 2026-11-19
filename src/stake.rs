//! 杭（試作）: 字のある行 1 本に打つ小さな見張り（docs/design-stakes-2026-11-15.md §4）。
//!
//! - `plant`: 行の箱の中の字の形を、数の並びにして覚える（横の並び・縦の並び・節ごとの並び）。
//! - `check`: 今の絵の同じ所（±m）を 1 回なめて、形がどれだけ合うか・どれだけずれたか・薄くなったか・
//!   拡大縮小・回転・節（字のまとまり）ごとのずれを出す。
//! - `verdict`: その数から、同じ・色だけ・動いた・字が変わった・消えた などを決める。
//! - `Track`: 数フレームぶんの数から、揺れ（平均が動かない往復）か、まとまった動きかを分ける。
//!
//! まだ本体の流れには入れていない。`kasane bench stakes` と単体の試験から呼ぶ。
//! 入力は明るさの絵（`Gray`。BGRA からは `luma`）。本体のほかの型は使わない。
#![allow(dead_code)]



/// 明るさの絵（1 画素 1 バイト、行ごと）。
pub struct Gray<'a> {
    pub w: usize,
    pub h: usize,
    pub px: &'a [u8],
}

/// BGRA の絵の明るさ（本体の `compare`・`local_shift` と同じ重み）。
pub fn luma(bgra: &[u8]) -> Vec<u8> {
    bgra.chunks_exact(4).map(|p| ((p[0] as u32 * 29 + p[1] as u32 * 150 + p[2] as u32 * 77) >> 8) as u8).collect()
}

/// 字の重みが 0 になる下の端（差の何割より近い画素は地とみなす）
const DEAD: f32 = 0.25;
/// 節にしない小ささ（行の墨の何割未満）
const SEG_MIN_INK: f32 = 0.015;
/// 節のずれを信じる下限（形の一致）
const SEG_GOOD: f32 = 0.7;
/// 探す倍率
const SCALES: [f32; 13] = [0.8, 0.84, 0.88, 0.92, 0.95, 0.975, 1.025, 1.05, 1.08, 1.12, 1.16, 1.2, 1.25];
/// 探す回転（度）
const ROTS: [f32; 12] = [-8.0, -6.0, -4.0, -3.0, -2.0, -1.0, 1.0, 2.0, 3.0, 4.0, 6.0, 8.0];

/// 行の中の、字のまとまり 1 つ（1 字か、つながった数字）。
pub struct Seg {
    /// 行の箱の中の列の範囲
    pub a: usize,
    pub b: usize,
    row: Vec<f32>,
    col: Vec<f32>,
    ink: f32,
}

/// 杭 1 本。
pub struct Stake {
    /// 字の画素にぴったり詰めた箱（絵の座標）
    pub x0: i32,
    pub y0: i32,
    pub nc: usize,
    pub nr: usize,
    /// 打ったときの地の明るさ
    pub g: f32,
    /// 字と地の明るさの差（向きつき。明るい字は正）
    pub c: f32,
    /// 箱の中の字の画素の割合
    f: f32,
    /// 打ったときの「濃さの目安」（`tail`）
    q: f32,
    col: Vec<f32>,
    row: Vec<f32>,
    pub ink: f32,
    pub segs: Vec<Seg>,
    /// 横の並びが平ら（下線・帯）。横のずれは決めない
    pub x_flat: bool,
}

/// どう合ったか。
#[derive(Clone, Copy, Debug, PartialEq)]
pub enum How {
    Shift,
    Scale,
    Rot,
}

/// 1 回の確かめの数。
#[derive(Clone, Debug)]
pub struct Reading {
    /// 行ぜんたいのずれ（小数。見込みのずれを含む）
    pub dx: f32,
    pub dy: f32,
    /// 形の一致（横の並びと縦の並びの小さい方。拡大縮小・回転が見つかれば、それを当てたあとの値）
    pub rho: f32,
    pub rx: f32,
    pub ry: f32,
    /// いちばん合う所と 2 番めの山の差
    pub gap: f32,
    /// 墨の量の比（今 ÷ 打ったとき。見つけた位置で）
    pub r: f32,
    /// 字と地の差の比（今 ÷ 打ったとき。薄くなると下がる）
    pub c: f32,
    /// 地の明るさの変化
    pub dg: f32,
    pub how: How,
    pub scale: f32,
    /// 回転（度）
    pub rot: f32,
    /// 節ごとのずれと一致（dx, dy, 一致）
    pub segs: Vec<(f32, f32, f32)>,
    /// 節から当てはめた行のずれ（節が無ければ dx・dy と同じ）
    pub tx: f32,
    pub ty: f32,
    /// 信じられる節の、縦のずれの幅（最大 − 最小）。1 字ずつ揺れる字で大きい
    pub spread: f32,
    /// 信じられる節の割合
    pub good: f32,
    /// いちばん合う所が探す幅の端にある（もっと遠くへ動いたかもしれない。幅を広げて探し直す）
    pub edge: bool,
}

/// 判定。
#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash)]
pub enum Verdict {
    /// 形も色も同じ
    Same,
    /// 形は同じで、地か字の濃さが変わった
    Colour,
    /// 形は同じで、ずれた
    Moved,
    /// 形は同じで、節ごとにばらばらに揺れている
    Wobble,
    /// 大きさが変わった
    Scaled,
    /// 傾いた
    Rotated,
    /// 薄くなっている途中・出てくる途中（形は合う）
    Fading,
    /// 字が変わった
    Changed,
    /// 消えた
    Gone,
    /// 決められない
    Unsure,
}

fn hist(img: &Gray, x0: usize, y0: usize, x1: usize, y1: usize) -> ([u32; 256], u32) {
    let mut h = [0u32; 256];
    for y in y0..y1 {
        for &v in &img.px[y * img.w + x0..y * img.w + x1] {
            h[v as usize] += 1;
        }
    }
    (h, ((x1 - x0) * (y1 - y0)) as u32)
}

/// 度数の表の、下から q の割合の所の値。
fn quantile(h: &[u32; 256], n: u32, q: f32) -> f32 {
    let target = (q.clamp(0.0, 1.0) * n.saturating_sub(1) as f32).round() as u32;
    let mut acc = 0u32;
    for (v, &c) in h.iter().enumerate() {
        acc += c;
        if acc > target {
            return v as f32;
        }
    }
    255.0
}

/// 明暗を 2 つに分けるしきい（大津の方法）。
fn otsu(h: &[u32; 256], n: u32) -> usize {
    let total: f64 = h.iter().enumerate().map(|(v, &c)| v as f64 * c as f64).sum();
    let (mut w, mut m, mut best, mut at) = (0f64, 0f64, -1f64, 0usize);
    for (v, &c) in h.iter().enumerate() {
        w += c as f64;
        m += v as f64 * c as f64;
        let rest = n as f64 - w;
        if w == 0.0 || rest == 0.0 {
            continue;
        }
        let d = m / w - (total - m) / rest;
        let s = w * rest * d * d;
        if s > best {
            best = s;
            at = v;
        }
    }
    at
}

/// 字の側の、上位 f の割合の中央値が、地から差 c の何倍にあるか（薄くなった・消えたの目安）。
fn tail(h: &[u32; 256], n: u32, g: f32, c: f32, f: f32) -> f32 {
    let f = f.clamp(0.02, 0.7);
    let q = if c > 0.0 { 1.0 - 0.5 * f } else { 0.5 * f };
    (quantile(h, n, q) - g) / c
}

/// 地の明るさ: 箱の中の、地の側（字の割合 f を除いた残り）の中央値。箱の半分より字が多い太い字・アイコンでも
/// 地を取り違えない（ただの中央値だと字の明るさになる）。
fn ground(h: &[u32; 256], n: u32, c: f32, f: f32) -> f32 {
    let rest = 1.0 - f.clamp(0.02, 0.7);
    quantile(h, n, if c > 0.0 { 0.5 * rest } else { 1.0 - 0.5 * rest })
}

/// 並びの、ばらつき ÷ 平均（字の列は 0.5 を超える。下線・帯のような平らな物は小さい = その向きのずれは決まらない）。
fn variation(v: &[f32]) -> f32 {
    let n = v.len().max(1) as f32;
    let mean = v.iter().sum::<f32>() / n;
    if mean <= 0.0 {
        return 0.0;
    }
    (v.iter().map(|x| (x - mean) * (x - mean)).sum::<f32>() / n).sqrt() / mean
}

/// 横の並びが平らで、横のずれを決められない（下線・帯）とみる、ばらつき ÷ 平均の上限
const FLAT_BELOW: f32 = 0.25;

/// 明るさ → 字の重み（0〜255）の表。地 g から差 c の向きへどれだけ離れたか。
fn lut(g: f32, c: f32) -> [u8; 256] {
    let mut t = [0u8; 256];
    for (v, o) in t.iter_mut().enumerate() {
        let w = ((v as f32 - g) / c).clamp(0.0, 1.0);
        *o = if w < DEAD { 0 } else { (w * 255.0).round() as u8 };
    }
    t
}

/// 絵の四角 [x0, x1) x [y0, y1) の字の重み（行ごと）。
fn mask(img: &Gray, t: &[u8; 256], x0: usize, y0: usize, x1: usize, y1: usize) -> Vec<u8> {
    let mut out = Vec::with_capacity((x1 - x0) * (y1 - y0));
    for y in y0..y1 {
        out.extend(img.px[y * img.w + x0..y * img.w + x1].iter().map(|&v| t[v as usize]));
    }
    out
}

/// 重みの四角（幅 w）の、列 [xa, xb)・行 [ya, yb) の中の、横の並び（列ごとの和）。
fn cols(m: &[u8], w: usize, xa: usize, xb: usize, ya: usize, yb: usize) -> Vec<f32> {
    let mut out = vec![0u32; xb - xa];
    for y in ya..yb {
        for (o, &v) in out.iter_mut().zip(&m[y * w + xa..y * w + xb]) {
            *o += v as u32;
        }
    }
    out.into_iter().map(|v| v as f32 / 255.0).collect()
}

/// 同じ範囲の、縦の並び（行ごとの和）。
fn rows(m: &[u8], w: usize, xa: usize, xb: usize, ya: usize, yb: usize) -> Vec<f32> {
    (ya..yb).map(|y| m[y * w + xa..y * w + xb].iter().map(|&v| v as u32).sum::<u32>() as f32 / 255.0).collect()
}

/// `cur`（`re` より両側 m 長い）の中で、`re` がいちばん合うずれ。(整数のずれ, 一致, 2 番めの山, 小数のずれ)
fn ncc_shift(re: &[f32], cur: &[f32], m: usize) -> (i32, f32, f32, f32) {
    let n = re.len();
    if n == 0 || cur.len() < n + 2 * m {
        return (0, 0.0, 0.0, 0.0);
    }
    let mean = re.iter().sum::<f32>() / n as f32;
    let r: Vec<f32> = re.iter().map(|v| v - mean).collect();
    let rn = r.iter().map(|v| v * v).sum::<f32>().sqrt() + 1e-6;
    let mut sc = vec![0f32; 2 * m + 1];
    for (k, s) in sc.iter_mut().enumerate() {
        let c = &cur[k..k + n];
        let cm = c.iter().sum::<f32>() / n as f32;
        let (mut dot, mut cn) = (0f32, 0f32);
        for (a, b) in r.iter().zip(c) {
            let d = b - cm;
            dot += a * d;
            cn += d * d;
        }
        *s = dot / (rn * (cn.sqrt() + 1e-6));
    }
    let (k, best) = sc.iter().enumerate().fold((0, f32::MIN), |b, (i, &v)| if v > b.1 { (i, v) } else { b });
    let second = sc.iter().enumerate().filter(|(i, _)| i.abs_diff(k) >= 2).map(|(_, &v)| v).fold(-1.0, f32::max);
    let mut frac = 0.0;
    if k > 0 && k < 2 * m {
        frac = refine(&r, cur, k).unwrap_or_else(|| {
            // 傾きが取れないときは、一致の山の放物線
            let (a, b, c) = (sc[k - 1], sc[k], sc[k + 1]);
            let den = a - 2.0 * b + c;
            if den < -1e-9 { 0.5 * (a - c) / den } else { 0.0 }
        });
    }
    (k as i32 - m as i32, best, second, k as f32 - m as f32 + frac)
}

/// 整数のずれ k のまわりで、1 px より細かいずれを、並びの傾きから 2 回の当てはめで出す（1 次元の Lucas–Kanade）。
/// `r` は平均を引いた覚えの並び。今の並びは、明るさの倍率 a を合わせて r ≈ a·cur(k + i + t) とみる。
fn refine(r: &[f32], cur: &[f32], k: usize) -> Option<f32> {
    let n = r.len();
    let at = |p: f32| -> f32 {
        let (i, t) = (p.floor(), p.fract());
        let i = i as isize;
        let get = |j: isize| cur[j.clamp(0, cur.len() as isize - 1) as usize];
        get(i) * (1.0 - t) + get(i + 1) * t
    };
    let mut t = 0f32;
    for _ in 0..2 {
        let base = k as f32 + t;
        let c: Vec<f32> = (0..n).map(|i| at(base + i as f32)).collect();
        let cm = c.iter().sum::<f32>() / n as f32;
        let g: Vec<f32> = (0..n).map(|i| at(base + i as f32 + 0.5) - at(base + i as f32 - 0.5)).collect();
        let (mut cc, mut rc) = (0f32, 0f32);
        for (a, b) in r.iter().zip(&c) {
            cc += (b - cm) * (b - cm);
            rc += a * (b - cm);
        }
        if cc < 1e-6 || rc <= 0.0 {
            return None;
        }
        let a = rc / cc;
        let (mut eg, mut gg) = (0f32, 0f32);
        for ((ri, ci), gi) in r.iter().zip(&c).zip(&g) {
            eg += (ri - a * (ci - cm)) * gi;
            gg += gi * gi;
        }
        if gg < 1e-6 {
            return None;
        }
        t = (t + eg / (a * gg)).clamp(-1.0, 1.0);
    }
    Some(t)
}

/// 並びを s 倍の長さに引き伸ばす（線形の補間）。
fn resample(v: &[f32], s: f32) -> Vec<f32> {
    let n = ((v.len() as f32 * s).round() as usize).max(2);
    (0..n)
        .map(|i| {
            let p = i as f32 * (v.len() - 1) as f32 / (n - 1) as f32;
            let (a, t) = (p.floor() as usize, p.fract());
            v[a] * (1.0 - t) + v[(a + 1).min(v.len() - 1)] * t
        })
        .collect()
}

/// 節を、行の高さの 1〜2.5 倍の幅にそろえる: 細い節は隣とまとめ、太すぎる節（つながった字）は列の谷で切る。
fn chunk(segs: Vec<(usize, usize)>, col: &[f32], h: usize) -> Vec<(usize, usize)> {
    let (lo, hi) = (h.max(6), ((h as f32 * 2.5) as usize).max(12));
    let mut out: Vec<(usize, usize)> = Vec::new();
    for (a, b) in segs {
        match out.last_mut() {
            Some(l) if l.1 - l.0 < lo && b - l.0 <= hi => l.1 = b,
            _ => out.push((a, b)),
        }
    }
    if out.len() > 1 {
        let (l, p) = (out[out.len() - 1], out[out.len() - 2]);
        if l.1 - l.0 < lo && l.1 - p.0 <= hi + lo {
            out.pop();
            out.last_mut().unwrap().1 = l.1;
        }
    }
    let mut res = Vec::new();
    for (mut a, b) in out {
        while b - a > hi {
            let (c0, c1) = (a + lo, (b - lo).min(a + hi));
            if c1 <= c0 {
                break;
            }
            let k = c0 + col[c0..c1].iter().enumerate().fold((0, f32::MAX), |m, (i, &v)| if v < m.1 { (i, v) } else { m }).0;
            res.push((a, k));
            a = k;
        }
        res.push((a, b));
    }
    res
}

/// d ≈ a + b·x の重みつきの当てはめ。(a, b)
fn fit(x: &[f32], d: &[f32], w: &[f32]) -> (f32, f32) {
    let sw: f32 = w.iter().sum();
    if sw <= 0.0 {
        return (0.0, 0.0);
    }
    let md = w.iter().zip(d).map(|(w, d)| w * d).sum::<f32>() / sw;
    if w.iter().filter(|w| **w > 0.0).count() < 3 {
        return (md, 0.0);
    }
    let mx = w.iter().zip(x).map(|(w, x)| w * x).sum::<f32>() / sw;
    let vx: f32 = w.iter().zip(x).map(|(w, x)| w * (x - mx) * (x - mx)).sum();
    let b = if vx > 1e-6 { w.iter().zip(x).zip(d).map(|((w, x), d)| w * (x - mx) * (d - md)).sum::<f32>() / vx } else { 0.0 };
    (md - b * mx, b)
}

/// 行の箱（大きめでよい。絵の座標 [x0, x1) x [y0, y1)）に杭を打つ。字が見つからなければ None。
pub fn plant(img: &Gray, bx: (i32, i32, i32, i32)) -> Option<Stake> {
    let (x0, y0) = (bx.0.max(0) as usize, bx.1.max(0) as usize);
    let (x1, y1) = ((bx.2.max(0) as usize).min(img.w), (bx.3.max(0) as usize).min(img.h));
    if x1 < x0 + 8 || y1 < y0 + 4 {
        return None;
    }
    let (h, n) = hist(img, x0, y0, x1, y1);
    let t = otsu(&h, n);
    let hi: u32 = h[t + 1..].iter().sum();
    let ink_hi = (hi as f32) < 0.5 * n as f32; // 少ない方が字
    let g0 = quantile(&h, n, 0.5);
    // 字の側の中央値
    let mut hk = [0u32; 256];
    if ink_hi {
        hk[t + 1..].copy_from_slice(&h[t + 1..]);
    } else {
        hk[..=t].copy_from_slice(&h[..=t]);
    }
    let nk: u32 = hk.iter().sum();
    if nk == 0 {
        return None;
    }
    let c = quantile(&hk, nk, 0.5) - g0;
    if c.abs() < 12.0 {
        return None;
    }
    let (bw, bh) = (x1 - x0, y1 - y0);
    let m0 = mask(img, &lut(g0, c), x0, y0, x1, y1);
    let col = cols(&m0, bw, 0, bw, 0, bh);
    let row = rows(&m0, bw, 0, bw, 0, bh);
    let (xa, xb) = (col.iter().position(|v| *v > 0.5)?, col.iter().rposition(|v| *v > 0.5)? + 1);
    let (ya, yb) = (row.iter().position(|v| *v > 0.5)?, row.iter().rposition(|v| *v > 0.5)? + 1);
    // 節: 字の画素のある列の続き
    let col = cols(&m0, bw, xa, xb, ya, yb);
    let ink0: f32 = col.iter().sum();
    let mut runs = Vec::new();
    let mut st = None;
    for (i, v) in col.iter().enumerate() {
        match (st, *v > 0.5) {
            (None, true) => st = Some(i),
            (Some(s), false) => {
                runs.push((s, i));
                st = None;
            }
            _ => {}
        }
    }
    if let Some(s) = st {
        runs.push((s, col.len()));
    }
    runs.retain(|&(a, b)| col[a..b].iter().sum::<f32>() >= SEG_MIN_INK * ink0);
    let (lo, hi) = (runs.first()?.0, runs.last()?.1);
    // 箱を、残った節の範囲に詰める
    let (xa, xb) = (xa + lo, xa + hi);
    let row = rows(&m0, bw, xa, xb, ya, yb);
    let (ra, rb) = (row.iter().position(|v| *v > 0.5)?, row.iter().rposition(|v| *v > 0.5)? + 1);
    let (ya, yb) = (ya + ra, ya + rb);
    let (nc, nr) = (xb - xa, yb - ya);
    if nc < 8 || nr < 4 {
        return None;
    }
    // 詰めた箱で、地・濃さの目安・並びを作り直す（確かめと同じ画素・同じ決め方にする）
    let (tx0, ty0) = (x0 + xa, y0 + ya);
    let (ht, nt) = hist(img, tx0, ty0, tx0 + nc, ty0 + nr);
    let f = (ya..yb).map(|y| m0[y * bw + xa..y * bw + xb].iter().filter(|v| **v > 127).count()).sum::<usize>() as f32
        / (nc * nr) as f32;
    let g = ground(&ht, nt, c, f);
    let m1 = mask(img, &lut(g, c), tx0, ty0, tx0 + nc, ty0 + nr);
    let col = cols(&m1, nc, 0, nc, 0, nr);
    let row = rows(&m1, nc, 0, nc, 0, nr);
    let ink: f32 = col.iter().sum();
    if ink < 24.0 {
        return None;
    }
    let runs = chunk(runs.into_iter().map(|(a, b)| (a - lo, b - lo)).collect(), &col, nr);
    let segs = runs
        .into_iter()
        .map(|(a, b)| {
            let row = rows(&m1, nc, a, b, 0, nr);
            Seg { a, b, ink: row.iter().sum(), col: col[a..b].to_vec(), row }
        })
        .collect();
    let x_flat = variation(&col) < FLAT_BELOW;
    Some(Stake { x0: tx0 as i32, y0: ty0 as i32, nc, nr, g, c, f, q: tail(&ht, nt, g, c, f), col, row, ink, segs, x_flat })
}

/// 窓の重み `w`（幅 ww・高さ wh、真ん中が見込みの位置で両側 m）の中で、杭の形がどこにあるか。
/// (dx, rx, rx2, fx, dy, ry, ry2, fy)。横が平らな杭は、横のずれを 0 に決める。
fn locate(s: &Stake, w: &[u8], ww: usize, wh: usize, m: usize) -> (i32, f32, f32, f32, i32, f32, f32, f32) {
    let mi = m as i32;
    // 1 回め: 窓の全部の並びで、だいたいのずれ
    let dx0 = if s.x_flat { 0 } else { ncc_shift(&s.col, &cols(w, ww, 0, ww, 0, wh), m).0 };
    let (dy0, ..) = ncc_shift(&s.row, &rows(w, ww, 0, ww, 0, wh), m);
    // 2 回め: 見つけた帯の中だけの並びで（上下・左右の隣の字を入れない）
    let (xa, ya) = ((mi + dx0) as usize, (mi + dy0) as usize);
    let (dx, rx, rx2, fx) =
        if s.x_flat { (0, 1.0, 0.0, 0.0) } else { ncc_shift(&s.col, &cols(w, ww, 0, ww, ya, ya + s.nr), m) };
    let (dy, ry, ry2, fy) = ncc_shift(&s.row, &rows(w, ww, xa, xa + s.nc, 0, wh), m);
    (dx, rx, rx2, fx, dy, ry, ry2, fy)
}

/// 杭を、今の絵で確かめる。`m` は探す幅（px）、`pred` は見込みのずれ（前のフレームまでに分かっているずれ）。
/// 探す範囲が絵からはみ出すときは None。
pub fn check(img: &Gray, s: &Stake, m: usize, pred: (i32, i32)) -> Option<Reading> {
    let mi = m as i32;
    let (wx0, wy0) = (s.x0 + pred.0 - mi, s.y0 + pred.1 - mi);
    let (ww, wh) = (s.nc + 2 * m, s.nr + 2 * m);
    if wx0 < 0 || wy0 < 0 || wx0 as usize + ww > img.w || wy0 as usize + wh > img.h {
        return None;
    }
    let (wx0, wy0) = (wx0 as usize, wy0 as usize);
    // 地と濃さの目安: 杭の箱の中の明るさから（ある位置 (bx, by) の箱で）
    let look_at = |bx: usize, by: usize| {
        let (h, n) = hist(img, bx, by, bx + s.nc, by + s.nr);
        let g = ground(&h, n, s.c, s.f);
        (g, if s.q > 0.0 { tail(&h, n, g, s.c, s.f) / s.q } else { 1.0 })
    };
    // まず見込みの位置で。形を探したあと、見つけた位置で測り直す（大きく動いたとき、見込みの位置は字の無い隙間の
    // ことがあり、そこで測ると「薄くなった・消えた」と取り違える: 1 コマ 15 px のスクロールで起きた）
    let (mut g, mut e) = look_at(wx0 + m, wy0 + m);
    let mut t = lut(g, s.c * e.clamp(0.15, 1.5));
    let mut w = mask(img, &t, wx0, wy0, wx0 + ww, wy0 + wh);
    let mut found = locate(s, &w, ww, wh, m);
    let (g2, e2) = look_at(wx0 + (mi + found.0) as usize, wy0 + (mi + found.4) as usize);
    if (e2.clamp(0.15, 1.5) - e.clamp(0.15, 1.5)).abs() > 0.25 || (g2 - g).abs() > 0.25 * s.c.abs() {
        t = lut(g2, s.c * e2.clamp(0.15, 1.5));
        w = mask(img, &t, wx0, wy0, wx0 + ww, wy0 + wh);
        found = locate(s, &w, ww, wh, m);
    }
    (g, e) = (g2, e2);
    let (dx, rx, rx2, fx, dy, ry, ry2, fy) = found;
    let (xa, ya) = ((mi + dx) as usize, (mi + dy) as usize);
    let r = rows(&w, ww, xa, xa + s.nc, ya, ya + s.nr).iter().sum::<f32>() / s.ink.max(1.0);
    let mut out = Reading {
        dx: fx + pred.0 as f32,
        dy: fy + pred.1 as f32,
        rho: rx.min(ry),
        rx,
        ry,
        gap: (rx - rx2).min(ry - ry2),
        r,
        c: e,
        dg: g - s.g,
        how: How::Shift,
        scale: 1.0,
        rot: 0.0,
        segs: Vec::new(),
        tx: fx + pred.0 as f32,
        ty: fy + pred.1 as f32,
        spread: 0.0,
        good: 0.0,
        edge: (!s.x_flat && dx.unsigned_abs() as usize == m) || dy.unsigned_abs() as usize == m,
    };
    // 節ごとのずれ
    let ms = 2usize;
    for sg in &s.segs {
        let (lo, hi) = (xa + sg.a, xa + sg.b);
        let (l2, h2) = (lo.saturating_sub(ms), (hi + ms).min(ww));
        let (d1, r1, _, f1) = ncc_shift(&sg.row, &rows(&w, ww, l2, h2, 0, wh), m);
        let (mut f2, mut r2) = (0.0, 1.0);
        if lo >= ms && hi + ms <= ww {
            let y = (mi + d1) as usize;
            let (_, rr, _, ff) = ncc_shift(&sg.col, &cols(&w, ww, lo - ms, hi + ms, y, y + s.nr), ms);
            (f2, r2) = (ff, rr);
        }
        out.segs.push((f2 + dx as f32 + pred.0 as f32, f1 + pred.1 as f32, r1.min(r2)));
    }
    // 節のずれを、行の上の位置 x の直線 a + b·x に当てはめる。横の傾き b は大きさの変化（幅が 1+b 倍）、縦の傾き b は
    // 傾き（回転）、縦の直線からの残りは 1 字ずつの揺れ。1 枚の絵の中で、動き方の種類を分ける手がかり
    let (mut sx, mut sy, mut ngood) = (0f32, 0f32, 0usize);
    if !out.segs.is_empty() {
        let xc: Vec<f32> = s.segs.iter().map(|g| (g.a + g.b) as f32 / 2.0 - s.nc as f32 / 2.0).collect();
        let wg: Vec<f32> = s.segs.iter().zip(&out.segs).map(|(g, o)| if o.2 > SEG_GOOD { g.ink } else { 0.0 }).collect();
        ngood = out.segs.iter().filter(|o| o.2 > SEG_GOOD).count();
        out.good = ngood as f32 / out.segs.len() as f32;
        if ngood > 0 {
            let dys: Vec<f32> = out.segs.iter().map(|o| o.1).collect();
            let (ax, bx) = fit(&xc, &out.segs.iter().map(|o| o.0).collect::<Vec<_>>(), &wg);
            let (ay, by) = fit(&xc, &dys, &wg);
            (out.tx, out.ty, sx, sy) = (ax, ay, bx, by);
            if ngood >= 3 {
                let sw: f32 = wg.iter().sum();
                let ms: f32 = xc.iter().zip(&dys).zip(&wg).map(|((x, d), w)| w * (d - ay - by * x).powi(2)).sum::<f32>() / sw;
                // 揺れの幅の目安: 残りの RMS の 2 倍（±1 px の揺れで 1 前後）
                out.spread = 2.0 * ms.sqrt();
            }
        }
    }
    let nc = s.nc as f32;
    // 節が言う、行の端から端までの大きさの違い・上がり下がり（px）
    let (seg_grow, seg_rise) = if ngood >= 2 { (sx * nc, sy * nc) } else { (0.0, 0.0) };
    // 端に山があるときは、拡大縮小・回転で説明しない（幅の外へ動いただけのことが多い。15 px のスクロールを、幅 12 の中で
    // 「回転」と言っていた）
    if !out.edge && (rx.min(ry) < 0.9 || seg_grow.abs() >= 2.0) {
        scale_search(img, s, &t, m, (wx0, wy0, ww, wh), &mut out);
    }
    if !out.edge && out.how == How::Shift && (rx >= 0.85 || (rx >= 0.6 && seg_rise.abs() >= 2.0)) && (ry < 0.93 || seg_rise.abs() >= 2.0) {
        // 回転を探す: 列ごとに縦へずらして（傾けて）縦の並びを作り直す。候補の点の山を放物線でならして、1 度より細かく
        let score = |dg: f32| -> f32 {
            if dg == 0.0 {
                return ry;
            }
            let tan = dg.to_radians().tan();
            let sh: Vec<i32> = (0..ww).map(|x| (tan * (x as f32 - ww as f32 / 2.0)).round() as i32).collect();
            let k = sh.iter().map(|v| v.abs()).max().unwrap_or(0) as usize;
            let mut rw = vec![0u32; wh + 2 * k];
            for y in 0..wh {
                for (x, &v) in w[y * ww..(y + 1) * ww].iter().enumerate() {
                    rw[(k as i32 - sh[x]) as usize + y] += v as u32;
                }
            }
            let rw: Vec<f32> = rw[k..k + wh].iter().map(|v| *v as f32 / 255.0).collect();
            ncc_shift(&s.row, &rw, m).1
        };
        let mut pts: Vec<(f32, f32)> = ROTS.iter().chain(&[0.0]).map(|&d| (d, score(d))).collect();
        pts.sort_by(|a, b| a.0.total_cmp(&b.0));
        let i = (0..pts.len()).max_by(|&a, &b| pts[a].1.total_cmp(&pts[b].1)).unwrap_or(0);
        let (mut deg, best) = pts[i];
        if i > 0 && i + 1 < pts.len() {
            // 3 点を通る放物線の頂点（間隔がそろっていなくてよい形）
            let ((x0, y0), (x1, y1), (x2, y2)) = (pts[i - 1], pts[i], pts[i + 1]);
            let den = (x0 - x1) * (x0 - x2) * (x1 - x2);
            let a = (x2 * (y1 - y0) + x1 * (y0 - y2) + x0 * (y2 - y1)) / den;
            let b = (x2 * x2 * (y0 - y1) + x1 * x1 * (y2 - y0) + x0 * x0 * (y1 - y2)) / den;
            if a < 0.0 {
                deg = (-b / (2.0 * a)).clamp(x0, x2);
            }
        }
        // 傾いたと言うのは、行の端から端の上がり下がりが 1.5 px 以上のときだけ（短い札の 2 度は、端数の位置のにじみと同じ）
        if best > ry + 0.05 && deg.to_radians().tan().abs() * nc >= 1.5 {
            out.how = How::Rot;
            out.rot = deg;
            out.rho = rx.min(best);
        }
    }
    Some(out)
}

/// 拡大縮小を探す: 覚えた並びを s 倍に引き伸ばして、いちばん合う s。窓は、伸びたぶんだけ広げて取り直す。
fn scale_search(img: &Gray, s: &Stake, t: &[u8; 256], m: usize, win: (usize, usize, usize, usize), out: &mut Reading) {
    let (wx0, wy0, ww, wh) = win;
    let (ex, ey) = ((0.14 * s.nc as f32).ceil() as usize + 1, (0.14 * s.nr as f32).ceil() as usize + 1);
    let (a0, b0) = (wx0.saturating_sub(ex), wy0.saturating_sub(ey));
    let (a1, b1) = ((wx0 + ww + ex).min(img.w), (wy0 + wh + ey).min(img.h));
    let (w2w, w2h) = (a1 - a0, b1 - b0);
    let w2 = mask(img, t, a0, b0, a1, b1);
    let col2 = cols(&w2, w2w, 0, w2w, 0, w2h);
    let row2 = rows(&w2, w2w, 0, w2w, 0, w2h);
    let mut pts: Vec<(f32, f32)> = Vec::new();
    for &sc in &SCALES {
        let rc: Vec<f32> = resample(&s.col, sc).into_iter().map(|v| v * sc).collect();
        let rr: Vec<f32> = resample(&s.row, sc).into_iter().map(|v| v * sc).collect();
        // 大きさの違いが 2 px に満たない倍率は探さない（小さな札では、端数の位置で描かれた字のにじみと区別がつかない:
        // 46 px の札を 0.975 倍と言っていた）
        if (sc - 1.0).abs() * s.nc as f32 * 1.0 < 2.0 {
            continue;
        }
        if rc.len() + 2 > col2.len() || rr.len() + 2 > row2.len() {
            continue;
        }
        let (ox, oy) = ((col2.len() - rc.len()) / 2, (row2.len() - rr.len()) / 2);
        let (mm, mr) = (m.min(ox), m.min(oy));
        if mm < 1 || mr < 1 {
            continue;
        }
        let (_, r1, ..) = ncc_shift(&rc, &col2[ox - mm..ox + rc.len() + mm], mm);
        let (_, r2, ..) = ncc_shift(&rr, &row2[oy - mr..oy + rr.len() + mr], mr);
        pts.push((sc, r1.min(r2)));
    }
    let Some(i) = (0..pts.len()).max_by(|&a, &b| pts[a].1.total_cmp(&pts[b].1)) else { return };
    let (mut sc, rho) = pts[i];
    // 隣の倍率と続いていれば、3 点の放物線で倍率を細かく
    if i > 0 && i + 1 < pts.len() && pts[i + 1].0 - pts[i - 1].0 < 0.1 {
        let ((x0, y0), (x1, y1), (x2, y2)) = (pts[i - 1], pts[i], pts[i + 1]);
        let den = (x0 - x1) * (x0 - x2) * (x1 - x2);
        let a = (x2 * (y1 - y0) + x1 * (y0 - y2) + x0 * (y2 - y1)) / den;
        let b = (x2 * x2 * (y0 - y1) + x1 * x1 * (y2 - y0) + x0 * x0 * (y1 - y2)) / den;
        if a < 0.0 {
            sc = (-b / (2.0 * a)).clamp(x0, x2);
        }
    }
    // 縮んだ字は縦の並びが短く粗いので、一致は 0.8 前後に留まる。大きく良くなったときは 0.75 から受け入れる
    if (rho >= 0.85 && rho > out.rho + 0.05) || (rho >= 0.75 && rho > out.rho + 0.15) {
        out.how = How::Scale;
        out.scale = sc;
        out.rho = rho;
    }
}

/// 1 回の確かめの数から判定する（最初の版のしきい。docs/design-stakes-2026-11-15.md §4.3 を、試した数で直した物）。
pub fn verdict(r: &Reading) -> Verdict {
    if r.c < 0.15 || (r.rho < 0.5 && r.r < 0.2) {
        return Verdict::Gone;
    }
    // 山が探す幅の端にあり、形がそこそこ合う: もっと遠くへ動いたのかもしれない（幅を広げて見直す）
    if r.edge && (0.6..0.9).contains(&r.rho) {
        return Verdict::Unsure;
    }
    match r.how {
        How::Scale => return Verdict::Scaled,
        How::Rot => return Verdict::Rotated,
        How::Shift => {}
    }
    let moved = r.tx.abs() >= 0.5 || r.ty.abs() >= 0.5;
    // 薄くなった字は、字の重みの縁が変わるぶん形の一致が下がる（差が 3 割で 0.8 前後）。形の線を下げて見る
    let faded = r.c < 0.85;
    if r.rho >= 0.8 || (r.good >= 0.75 && r.rho >= 0.7) || (faded && r.rho >= 0.7) {
        if r.spread >= 1.0 && r.good >= 0.5 {
            return Verdict::Wobble;
        }
        if moved {
            return if r.gap >= 0.03 || r.rho >= 0.9 { Verdict::Moved } else { Verdict::Unsure };
        }
        if r.rho >= 0.9 || faded {
            // 1 枚では、薄くなる途中と、色が一度変わった（乗せた・暗幕）は分けられない。どちらも「色だけ」で、
            // 差の比 c が続けて一方へ動くか（`Track::fading`）で、出てくる途中・消えていく途中を分ける
            return if r.c < 0.85 || r.c > 1.2 || r.dg.abs() > 12.0 { Verdict::Colour } else { Verdict::Same };
        }
        return Verdict::Unsure;
    }
    if r.rho < 0.6 && r.r > 0.3 && r.r < 3.0 {
        return Verdict::Changed;
    }
    Verdict::Unsure
}

/// 動き方（数コマぶんを見て）。訳をどう動かすかは、これで決める（1 コマの判定では決めない）。
#[derive(Clone, Copy, Debug, PartialEq)]
pub enum Motion {
    /// 止まっている
    Still,
    /// 小さな往復（行ごと、または 1 字ずつ。行の高さの 15% か 2 px まで）: 追わずに平均の位置に置く
    Wobble { amp: f32 },
    /// 大きな往復（跳ね）: 平均に置くとずれが見えるので、今の位置に付いていく（向きの変わり目を越えて先読みしない）
    Bounce { amp: f32 },
    /// まとまって流れている（px / 秒）: 速さで先読みして付いていく
    Travel { vx: f32, vy: f32 },
    /// 大きさが一方へ変わった・変わり続けている（最近の倍率）: 訳の層を同じ倍率で伸ばし、落ち着いたら組み直す
    Resize { scale: f32 },
    /// 大きさが行き来する（脈打つ）: 平均の大きさのまま置く
    Pulse { amp: f32 },
    /// 傾いた・傾き続けている（最近の度）: 訳の層を同じだけ回す
    Turn { deg: f32 },
    /// 薄くなっていく（dir < 0）・濃くなっていく（dir > 0）: 訳も同じだけ薄く・濃く。消えたら片付け、出きったら読む
    Fade { dir: f32 },
}

/// 次の照合を始める位置。訳を描く位置とは独立に、最後に確かめた平行移動から見積もる。
#[derive(Default)]
pub struct SearchPrediction {
    offset: (f32, f32),
    observed_at: Option<f32>,
    velocity: (f32, f32),
    interval: f32,
}

impl SearchPrediction {
    pub fn centre(&self, t: f32) -> (i32, i32) {
        let elapsed = t - self.observed_at.unwrap_or(t);
        // 1 コマ抜けるところまでは経過時間で補う。長く見失ったら最後の実測位置から探す。
        let dt = if elapsed > 0.0 && elapsed <= 2.01 * self.interval { elapsed } else { 0.0 };
        // 最も広い探索（±24 px）でも元の位置を探せる範囲に留める。
        let axis = |pos: f32, speed: f32| (pos + (speed * dt).clamp(-24.0, 24.0)).round() as i32;
        (axis(self.offset.0, self.velocity.0), axis(self.offset.1, self.velocity.1))
    }

    pub fn missed(&mut self) {
        self.observed_at = None;
        self.velocity = (0.0, 0.0);
    }

    pub fn observe(&mut self, t: f32, r: &Reading, verdict: Verdict, motion: Motion) {
        if r.how != How::Shift || !matches!(verdict, Verdict::Same | Verdict::Colour | Verdict::Moved | Verdict::Wobble) {
            self.missed();
            return;
        }
        self.interval = t - self.observed_at.unwrap_or(t);
        self.velocity = match (verdict, motion) {
            (Verdict::Moved, Motion::Travel { vx, vy }) if self.interval > 0.0 => {
                // 履歴で向きを確かめ、速さは直近の観測間隔から取る。静止していた時間で動き出しを薄めない。
                let axis = |delta: f32, speed: f32| {
                    let recent = delta / self.interval;
                    if recent * speed > 0.0 { recent } else { 0.0 }
                };
                (axis(r.tx - self.offset.0, vx), axis(r.ty - self.offset.1, vy))
            }
            _ => (0.0, 0.0),
        };
        self.offset = (r.tx, r.ty);
        self.observed_at = Some(t);
    }
}

/// 1 コマぶんの数。
#[derive(Clone, Copy)]
struct Sample {
    t: f32,
    tx: f32,
    ty: f32,
    spread: f32,
    scale: f32,
    rot: f32,
    c: f32,
}

/// 杭 1 本の、最近の数（動き方を分ける）。
pub struct Track {
    hist: Vec<Sample>,
    /// 行の高さ（px。小さな往復と跳ねを分ける）
    nr: f32,
}

/// 動き方を見る長さ（秒）
const TRACK_SPAN: f32 = 1.0;

impl Track {
    pub fn new(nr: usize) -> Self {
        Track { hist: Vec::new(), nr: nr as f32 }
    }

    pub fn push(&mut self, t: f32, r: &Reading) {
        let (scale, rot) = match r.how {
            How::Scale => (r.scale, 0.0),
            How::Rot => (1.0, r.rot),
            How::Shift => (1.0, 0.0),
        };
        let (tx, ty) = match (r.how, self.hist.last()) {
            (How::Shift, _) | (_, None) => (r.tx, r.ty),
            (_, Some(p)) => (p.tx, p.ty),
        };
        self.hist.push(Sample { t, tx, ty, spread: r.spread, scale, rot, c: r.c });
        let from = t - TRACK_SPAN;
        self.hist.retain(|h| h.t >= from);
    }

    /// 最近の平均の位置（揺れているときに訳を置く所）。
    pub fn anchor(&self) -> (f32, f32) {
        let n = self.hist.len().max(1) as f32;
        (self.hist.iter().map(|h| h.tx).sum::<f32>() / n, self.hist.iter().map(|h| h.ty).sum::<f32>() / n)
    }

    pub fn placement(&self, motion: Motion, tx: f32, ty: f32) -> (f32, f32) {
        match motion {
            Motion::Wobble { .. } => self.anchor(),
            _ => (tx, ty),
        }
    }

    pub fn motion(&self) -> Motion {
        let h = &self.hist;
        let n = h.len();
        if n < 4 {
            return Motion::Still;
        }
        let k = (n / 3).max(1);
        let mean = |s: &[Sample], f: fn(&Sample) -> f32| s.iter().map(f).sum::<f32>() / s.len() as f32;
        let first_last = |f: fn(&Sample) -> f32| mean(&h[n - k..], f) - mean(&h[..k], f);
        let range = |f: fn(&Sample) -> f32| h.iter().map(f).fold(f32::MIN, f32::max) - h.iter().map(f).fold(f32::MAX, f32::min);
        // 大きさ: 半分以上のコマで 3% 以上違えば、一方へ（伸びた・縮んだ）か、行き来（脈打つ）か
        let (up, down) = (h.iter().filter(|s| s.scale >= 1.03).count(), h.iter().filter(|s| s.scale <= 0.97).count());
        if (up + down) * 3 >= n {
            if up >= 2 && down >= 2 {
                return Motion::Pulse { amp: range(|s| s.scale) / 2.0 };
            }
            let last = h.iter().rev().find(|s| (s.scale - 1.0).abs() >= 0.03).map_or(1.0, |s| s.scale);
            return Motion::Resize { scale: last };
        }
        // 傾き: 半分以上のコマで傾いていれば、同じ向き（傾いた）か、行き来（揺れの一つ）か
        let (cw, ccw) = (h.iter().filter(|s| s.rot >= 1.0).count(), h.iter().filter(|s| s.rot <= -1.0).count());
        if (cw + ccw) * 3 >= n {
            if cw >= 2 && ccw >= 2 {
                return Motion::Wobble { amp: range(|s| s.rot).to_radians().tan().abs() * self.nr };
            }
            let last = h.iter().rev().find(|s| s.rot.abs() >= 1.0).map_or(0.0, |s| s.rot);
            return Motion::Turn { deg: last };
        }
        // 濃さ: はじめと終わりで 0.25 以上違い、途中も同じ向きに動いている
        let dc = first_last(|s| s.c);
        if dc.abs() >= 0.25 {
            let mono = h.windows(2).filter(|p| (p[1].c - p[0].c) * dc.signum() >= -0.03).count();
            if mono * 4 >= (n - 1) * 3 {
                return Motion::Fade { dir: dc.signum() };
            }
        }
        let span = h[n - 1].t - h[0].t;
        let (rx, ry) = (range(|s| s.tx), range(|s| s.ty));
        let spread = mean(h, |s| s.spread);
        let (nx, ny) = (first_last(|s| s.tx), first_last(|s| s.ty));
        let amp = rx.max(ry) / 2.0 + spread / 2.0;
        if rx.max(ry) < 0.75 && spread < 1.0 {
            return Motion::Still;
        }
        // 向きの入れ替わり（大きい方の軸で）
        let f: fn(&Sample) -> f32 = if ry >= rx { |s| s.ty } else { |s| s.tx };
        let mut flips = 0;
        let mut last = 0.0f32;
        for p in h.windows(2) {
            let d = f(&p[1]) - f(&p[0]);
            if d.abs() < 0.2 {
                continue;
            }
            if last != 0.0 && d.signum() != last {
                flips += 1;
            }
            last = d.signum();
        }
        let net = nx.abs().max(ny.abs());
        let small = amp <= (0.15 * self.nr).max(2.0);
        // 両端から離れた極値は、直前まで一方向に動いた字が折り返した証拠。
        // 細かな読みのぶれだけで流れる字を止めないよう、往路・復路の短い方を見る。
        let (start, end) = (f(&h[0]), f(&h[n - 1]));
        let (mut lo, mut hi) = (start, start);
        for sample in h {
            let pos = f(sample);
            lo = lo.min(pos);
            hi = hi.max(pos);
        }
        let returned = (hi - start.max(end)).max(start.min(end) - lo);
        let excursion = rx.max(ry);
        let reversed = returned >= (0.1 * excursion).max(0.75);
        if spread >= 1.0 || flips >= 2 || reversed || (net < 0.35 * excursion + 0.5 && flips >= 1 && span >= 0.3) {
            return if small { Motion::Wobble { amp } } else { Motion::Bounce { amp } };
        }
        if span > 0.0 && net >= 1.0 {
            // 位置を平均したものと同じ組の時刻を使う（コマが抜けても px/秒になる）。
            let dt = first_last(|s| s.t);
            if dt > 0.0 {
                return Motion::Travel { vx: nx / dt, vy: ny / dt };
            }
        }
        Motion::Still
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    /// 決まった乱数（試験用）。
    struct Rng(u64);
    impl Rng {
        fn next(&mut self) -> f32 {
            self.0 = self.0.wrapping_mul(6364136223846793005).wrapping_add(1442695040888963407);
            ((self.0 >> 33) as f32) / (1u64 << 31) as f32
        }
    }

    /// 字もどきの重み（0〜1）: 1 字ごとに、縦・横・斜めの線を 2〜4 本。4 倍の細かさで描いて平均する。
    fn glyphs(w: usize, h: usize, n: usize, seed: u64) -> Vec<f32> {
        let mut rng = Rng(seed);
        let (ss, gh) = (4usize, 24.0f32);
        let mut hi = vec![0u8; w * ss * h * ss];
        let gw = gh * 0.62;
        let x_start = (w as f32 - n as f32 * gw * 1.25) / 2.0;
        for i in 0..n {
            let (gx, gy) = (x_start + i as f32 * gw * 1.25, (h as f32 - gh) / 2.0);
            for _ in 0..2 + (rng.next() * 3.0) as usize {
                let (x0, y0) = (gx + rng.next() * gw, gy + rng.next() * gh);
                let (x1, y1) = match (rng.next() * 3.0) as usize {
                    0 => (x0, gy + rng.next() * gh),
                    1 => (gx + rng.next() * gw, y0),
                    _ => (gx + rng.next() * gw, gy + rng.next() * gh),
                };
                let th = gh * 0.11;
                let steps = 64;
                for k in 0..=steps {
                    let t = k as f32 / steps as f32;
                    let (cx, cy) = (x0 + (x1 - x0) * t, y0 + (y1 - y0) * t);
                    for yy in ((cy - th) * ss as f32) as i32..=((cy + th) * ss as f32) as i32 {
                        for xx in ((cx - th) * ss as f32) as i32..=((cx + th) * ss as f32) as i32 {
                            if xx >= 0 && yy >= 0 && (xx as usize) < w * ss && (yy as usize) < h * ss {
                                hi[yy as usize * w * ss + xx as usize] = 1;
                            }
                        }
                    }
                }
            }
        }
        let mut out = vec![0f32; w * h];
        for y in 0..h {
            for x in 0..w {
                let mut a = 0u32;
                for j in 0..ss {
                    for i in 0..ss {
                        a += hi[(y * ss + j) * w * ss + x * ss + i] as u32;
                    }
                }
                out[y * w + x] = a as f32 / (ss * ss) as f32;
            }
        }
        out
    }

    /// 重みの絵を、真ん中を中心に s 倍・th ラジアン回し、(tx, ty) ずらす（双線形）。
    fn warp(src: &[f32], w: usize, h: usize, s: f32, th: f32, tx: f32, ty: f32) -> Vec<f32> {
        let (cx, cy) = (w as f32 / 2.0, h as f32 / 2.0);
        let (c, sn) = (th.cos(), th.sin());
        let mut out = vec![0f32; w * h];
        for y in 0..h {
            for x in 0..w {
                let (px, py) = (x as f32 - cx - tx, y as f32 - cy - ty);
                let (sx, sy) = ((c * px + sn * py) / s + cx, (-sn * px + c * py) / s + cy);
                if sx < 0.0 || sy < 0.0 || sx >= (w - 1) as f32 || sy >= (h - 1) as f32 {
                    continue;
                }
                let (x0, y0, fx, fy) = (sx as usize, sy as usize, sx.fract(), sy.fract());
                let at = |x: usize, y: usize| src[y * w + x];
                out[y * w + x] = at(x0, y0) * (1.0 - fx) * (1.0 - fy)
                    + at(x0 + 1, y0) * fx * (1.0 - fy)
                    + at(x0, y0 + 1) * (1.0 - fx) * fy
                    + at(x0 + 1, y0 + 1) * fx * fy;
            }
        }
        out
    }

    fn comp(wm: &[f32], bg: f32, ink: f32, alpha: f32) -> Vec<u8> {
        wm.iter().map(|w| (bg + alpha * w.clamp(0.0, 1.0) * (ink - bg)).round().clamp(0.0, 255.0) as u8).collect()
    }

    const W: usize = 360;
    const H: usize = 120;

    fn scene(seed: u64) -> (Vec<f32>, Stake) {
        let wm = glyphs(W, H, 9, seed);
        let px = comp(&wm, 40.0, 220.0, 1.0);
        let s = plant(&Gray { w: W, h: H, px: &px }, (20, 6, W as i32 - 20, H as i32 - 6)).expect("plant");
        (wm, s)
    }

    fn look(px: &[u8], s: &Stake, m: usize) -> Reading {
        check(&Gray { w: W, h: H, px }, s, m, (0, 0)).expect("check")
    }

    #[test]
    fn the_same_picture_is_the_same() {
        for seed in 1..6 {
            let (wm, s) = scene(seed);
            assert!(s.segs.len() >= 3, "segs {}", s.segs.len());
            let r = look(&comp(&wm, 40.0, 220.0, 1.0), &s, 6);
            assert!(r.rho > 0.995 && r.dx.abs() < 0.05 && r.dy.abs() < 0.05, "{r:?}");
            assert_eq!(verdict(&r), Verdict::Same);
        }
    }

    #[test]
    fn shifts_are_found_to_a_fraction_of_a_pixel() {
        let mut worst = 0f32;
        for seed in 1..6 {
            let (wm, s) = scene(seed);
            for &(tx, ty) in &[(3.0, -2.0), (-4.4, 1.3), (0.6, 4.7), (-2.5, -3.5), (5.0, 0.0)] {
                let r = look(&comp(&warp(&wm, W, H, 1.0, 0.0, tx, ty), 40.0, 220.0, 1.0), &s, 7);
                worst = worst.max((r.tx - tx).abs()).max((r.ty - ty).abs());
                assert_eq!(verdict(&r), Verdict::Moved, "{tx} {ty} {r:?}");
            }
        }
        assert!(worst < 0.15, "worst {worst}");
    }

    #[test]
    fn a_new_ground_or_ink_colour_keeps_the_shape() {
        let (wm, s) = scene(3);
        // 地が明るくなった（マウスを乗せた）
        let r = look(&comp(&wm, 90.0, 230.0, 1.0), &s, 4);
        assert!(r.rho > 0.95, "{r:?}");
        assert_eq!(verdict(&r), Verdict::Colour);
        // 暗幕（地も字も暗く、差が 4 割に）
        let r = look(&comp(&wm, 16.0, 88.0, 1.0), &s, 4);
        assert!(r.rho > 0.95 && (r.c - 0.4).abs() < 0.08, "{r:?}");
        assert_eq!(verdict(&r), Verdict::Colour);
    }

    #[test]
    fn fading_reports_the_contrast_and_gone_at_the_end() {
        let (wm, s) = scene(4);
        for &al in &[0.7f32, 0.4, 0.2] {
            let r = look(&comp(&wm, 40.0, 220.0, al), &s, 4);
            assert!((r.c - al).abs() < 0.06 && r.rho > 0.9, "{al} {r:?}");
        }
        let r = look(&comp(&wm, 40.0, 220.0, 0.0), &s, 4);
        assert_eq!(verdict(&r), Verdict::Gone, "{r:?}");
    }

    #[test]
    fn other_text_is_changed() {
        for seed in 1..6 {
            let (_, s) = scene(seed);
            let other = glyphs(W, H, 9, seed + 100);
            let r = look(&comp(&other, 40.0, 220.0, 1.0), &s, 6);
            assert!(r.rho < 0.6, "{r:?}");
            assert_eq!(verdict(&r), Verdict::Changed);
        }
    }

    #[test]
    fn a_wave_over_the_glyphs_is_a_wobble_and_the_line_stays() {
        let (wm, s) = scene(2);
        let mut track = Track::new(s.nr);
        for f in 0..30 {
            let mut wv = vec![0f32; W * H];
            let mut truth = Vec::new();
            for (j, g) in s.segs.iter().enumerate() {
                let d = 2.0 * (f as f32 * 0.5 + j as f32 * 0.7).sin();
                truth.push(d);
                let moved = warp(&wm, W, H, 1.0, 0.0, 0.0, d);
                // 節の間の真ん中で切る
                let lo = if j == 0 { 0 } else { (s.segs[j - 1].b + g.a) / 2 + s.x0 as usize };
                let hi = if j + 1 == s.segs.len() { W } else { (g.b + s.segs[j + 1].a) / 2 + s.x0 as usize };
                for y in 0..H {
                    wv[y * W + lo..y * W + hi].copy_from_slice(&moved[y * W + lo..y * W + hi]);
                }
            }
            let r = look(&comp(&wv, 40.0, 220.0, 1.0), &s, 6);
            for (o, t) in r.segs.iter().zip(&truth) {
                assert!((o.1 - t).abs() < 0.4, "seg {} vs {t}", o.1);
            }
            track.push(f as f32 / 30.0, &r);
        }
        assert!(matches!(track.motion(), Motion::Wobble { amp } if amp > 1.0), "{:?}", track.motion());
        let (ax, ay) = track.anchor();
        assert!(ax.abs() < 0.3 && ay.abs() < 0.7, "{ax} {ay}");
    }

    #[test]
    fn first_clear_reversal_respects_line_height() {
        // 同じ 10 px の往復でも、低い行だけを追い、高い行は平均位置に置く。
        for height in [20, 60] {
            let mut track = Track::new(height);
            for (i, y) in [0.0, -2.0, -4.0, -6.0, -8.0, -10.0, -9.8, -8.0].into_iter().enumerate() {
                track.hist.push(Sample { t: i as f32 / 30.0, tx: 0.0, ty: y, spread: 0.0, scale: 1.0, rot: 0.0, c: 1.0 });
            }
            let motion = track.motion();
            if height == 20 {
                assert!(matches!(motion, Motion::Bounce { .. }));
                assert_eq!(track.placement(motion, 0.0, -8.0).1, -8.0);
            } else {
                assert!(matches!(motion, Motion::Wobble { .. }));
                assert_eq!(track.placement(motion, 0.0, -8.0), track.anchor());
            }
        }
    }

    #[test]
    fn search_uses_elapsed_time_then_holds_at_a_reversal() {
        let (wm, stake) = scene(5);
        let mut reading = look(&comp(&wm, 40.0, 220.0, 1.0), &stake, 4);
        let mut track = Track::new(20);
        let mut search = SearchPrediction::default();
        // 不均等な間隔で右下へ流れる行。最後の観測からの時間で次の探索中心が変わる。
        for t in [0.0, 0.02, 0.07, 0.10] {
            reading.tx = 100.0 * t;
            reading.ty = 200.0 * t;
            track.push(t, &reading);
            search.observe(t, &reading, Verdict::Moved, track.motion());
        }
        assert_eq!(search.centre(0.11), (11, 22));
        assert_eq!(search.centre(0.15), (15, 30));
        assert_eq!(search.centre(1.0), (10, 20));

        reading.tx = 8.0;
        reading.ty = 16.0;
        track.push(0.12, &reading);
        let motion = track.motion();
        assert!(matches!(motion, Motion::Bounce { .. }));
        search.observe(0.12, &reading, Verdict::Moved, motion);
        assert_eq!(search.centre(0.14), (8, 16));
    }

    #[test]
    fn search_keeps_scroll_speed_after_a_long_still_period() {
        let (wm, stake) = scene(5);
        let mut r = look(&comp(&wm, 40.0, 220.0, 1.0), &stake, 4);
        let mut track = Track::new(20);
        let mut search = SearchPrediction::default();
        for i in 0..20 {
            let t = i as f32 / 30.0;
            track.push(t, &r);
            search.observe(t, &r, Verdict::Same, track.motion());
        }
        r.ty = -15.0;
        track.push(20.0 / 30.0, &r);
        search.observe(20.0 / 30.0, &r, Verdict::Moved, track.motion());
        assert_eq!(search.centre(21.0 / 30.0), (0, -30));
    }

    #[test]
    fn uncertain_or_transformed_readings_do_not_move_the_search_origin() {
        let (wm, stake) = scene(5);
        let mut r = look(&comp(&wm, 40.0, 220.0, 1.0), &stake, 4);
        let mut search = SearchPrediction::default();
        let travel = Motion::Travel { vx: 200.0, vy: 0.0 };
        search.observe(0.0, &r, Verdict::Same, Motion::Still);
        r.tx = 4.0;
        search.observe(0.02, &r, Verdict::Moved, travel);
        assert_eq!(search.centre(0.04), (8, 0));
        r.tx = 40.0;
        search.observe(0.04, &r, Verdict::Unsure, travel);
        assert_eq!(search.centre(0.06), (4, 0));
        r.how = How::Scale;
        search.observe(0.06, &r, Verdict::Scaled, Motion::Resize { scale: 1.2 });
        assert_eq!(search.centre(0.08), (4, 0));
        r.how = How::Shift;
        r.tx = 12.0;
        search.observe(0.08, &r, Verdict::Moved, travel);
        assert_eq!(search.centre(0.10), (12, 0));
    }

    #[test]
    fn a_steady_scroll_is_travel() {
        let (wm, s) = scene(5);
        let mut track = Track::new(s.nr);
        let mut pred = (0, 0);
        for f in 0..20 {
            let ty = -(f as f32) * 1.5;
            let px = comp(&warp(&wm, W, H, 1.0, 0.0, 0.0, ty), 40.0, 220.0, 1.0);
            let r = check(&Gray { w: W, h: H, px: &px }, &s, 4, pred).expect("check");
            assert!((r.ty - ty).abs() < 0.4, "{ty} {r:?}");
            pred = (r.tx.round() as i32, r.ty.round() as i32);
            track.push(f as f32 / 30.0, &r);
            if ty < -18.0 {
                break;
            }
        }
        assert!(matches!(track.motion(), Motion::Travel { vy, .. } if (vy + 45.0).abs() < 8.0), "{:?}", track.motion());
    }

    #[test]
    fn scale_and_rotation_are_named() {
        let (wm, s) = scene(1);
        for &sc in &[0.88f32, 1.12, 1.2] {
            let r = look(&comp(&warp(&wm, W, H, sc, 0.0, 0.0, 0.0), 40.0, 220.0, 1.0), &s, 8);
            assert_eq!(verdict(&r), Verdict::Scaled, "{sc} {r:?}");
            assert!((r.scale - sc).abs() < 0.05, "{sc} {r:?}");
        }
        for &dg in &[-4.0f32, 3.0] {
            let r = look(&comp(&warp(&wm, W, H, 1.0, dg.to_radians(), 0.0, 0.0), 40.0, 220.0, 1.0), &s, 8);
            assert_eq!(verdict(&r), Verdict::Rotated, "{dg} {r:?}");
            assert!((r.rot - dg).abs() <= 1.0, "{dg} {r:?}");
        }
    }
}
