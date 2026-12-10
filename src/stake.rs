//! 杭（試作）: 字のある行 1 本に打つ小さな見張り（docs/design-stakes-2026-11-15.md §4）。
//!
//! - `plant`: 行の箱の中の字の形を、数の並びにして覚える（横の並び・縦の並び・節ごとの並び）。
//! - `check`: 今の絵の同じ所（±m）を 1 回なめて、形がどれだけ合うか・どれだけずれたか・薄くなったか・
//!   拡大縮小・回転・節（字のまとまり）ごとのずれを出す。
//! - `verdict`: その数から、同じ・色だけ・動いた・字が変わった・消えた などを決める。
//! - `Track`: 数フレームぶんの数から、揺れ（平均が動かない往復）か、まとまった動きかを分ける。
//!
//! まだ本体の流れには入れていない。`kasane bench stakes` と単体の試験から呼ぶ。
//! 入力は明るさの絵（`Gray`）か、取り込んだままの BGRA（`Bgra`。確かめる杭の窓の所だけ明るさに直す。窓全体を
//! 毎コマ直すと 1920x1200 で 2〜6 ms かかる）。本体のほかの型は使わない。
//!
//! 毎コマ全部の杭を確かめなくてよい: 前のコマと同じ見込みの位置で、確かめるときに読む四角（`Stake::reads`）が
//! 取り込みの変わった所（WGC の DirtyRegions）に重ならなければ、答えは前と同じ。飛ばすかは呼ぶ側が決める。
#![allow(dead_code)]

use std::collections::HashMap;

/// 明るさの絵（1 画素 1 バイト、行ごと）。
pub struct Gray<'a> {
    pub w: usize,
    pub h: usize,
    pub px: &'a [u8],
}

/// 取り込んだままの絵（BGRA、行ごと）。
pub struct Bgra<'a> {
    pub w: usize,
    pub h: usize,
    pub px: &'a [u8],
}

/// BGRA の 1 画素の明るさ（本体の `compare`・`local_shift` と同じ重み）。
#[inline]
fn luma1(p: &[u8]) -> u8 {
    ((p[0] as u32 * 29 + p[1] as u32 * 150 + p[2] as u32 * 77) >> 8) as u8
}

/// BGRA の絵の明るさ。
pub fn luma(bgra: &[u8]) -> Vec<u8> {
    bgra.chunks_exact(4).map(luma1).collect()
}

/// BGRA の絵の四角 [x0, x1) x [y0, y1) だけを明るさに直す。
pub(super) fn luma_rect(img: &Bgra, x0: usize, y0: usize, x1: usize, y1: usize) -> Vec<u8> {
    let mut out = Vec::with_capacity((x1 - x0) * (y1 - y0));
    for y in y0..y1 {
        out.extend(img.px[(y * img.w + x0) * 4..(y * img.w + x1) * 4].chunks_exact(4).map(luma1));
    }
    out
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
    row: Sig,
    col: Sig,
    ink: f32,
}

/// 覚えた並びを、平均を引いた形と、その長さ（2 乗の和の平方根）で持つ。重ね合わせのたびに作り直さない。
#[derive(Clone)]
struct Sig {
    r: Vec<f32>,
    /// r の長さ
    n: f32,
    /// r の和（丸めの誤差だけ）
    s: f32,
}

impl Sig {
    fn of(v: &[f32]) -> Sig {
        let mean = v.iter().sum::<f32>() / v.len().max(1) as f32;
        let r: Vec<f32> = v.iter().map(|x| x - mean).collect();
        let n = dot8(&r, &r).sqrt() + 1e-6;
        let s = r.iter().sum();
        Sig { r, n, s }
    }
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
    /// 打ったときの「濃さの目安」（`tail`。字の側の真ん中と、濃い方の半分の真ん中）
    q: [f32; 2],
    col: Vec<f32>,
    row: Vec<f32>,
    colz: Sig,
    rowz: Sig,
    pub ink: f32,
    pub segs: Vec<Seg>,
    /// 横の並びが平ら（下線・帯）。横のずれは決めない
    pub x_flat: bool,
    /// 縦の並びが平ら（縦の棒・枠の線）。縦のずれは決めない（並びに形が無く、一致を測れない: 同じ絵でも一致 0 と出て
    /// 「字が変わった」と言っていた）
    pub y_flat: bool,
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
    /// 行の一致の山の鋭さ（山の高さ − まわりの平均）÷ まわりのばらつき（MOSSE の PSR）。横と縦の小さい方
    pub psr: f32,
    /// 節の一致の、いちばん悪い値・2 番めに悪い値・平均（節が無ければ 1）。1 節だけ替わった字は、行の一致が
    /// 高いままでも、いちばん悪い値が下がる
    pub seg_min: f32,
    pub seg_2nd: f32,
    pub seg_mean: f32,
    /// いちばん合わない節の番号
    pub seg_worst: usize,
    /// 拡大縮小を探した（探す窓の外の余白まで読んだ）
    pub scale_searched: bool,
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
    /// 形が崩れたが、行の全体が違うとまでは言えない（帯・大きさの探しの外れ・物が乗る）: 隠さずに読み直す。
    /// （行の形は合い、1 つの節だけ合わないときは、判定は動き方の種類のままで、`one_chunk_off` の印を別に立てる）
    Doubt,
    /// 字が変わった（行の全体が違う）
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

/// 字の側（上位 f の割合）の 2 つの点が、地から差 c の何倍にあるか（薄くなった・消えたの目安）: 字の側の真ん中
/// （上から f/2）と、濃い方の半分の真ん中（上から f/4）。
fn tail(h: &[u32; 256], n: u32, g: f32, c: f32, f: f32) -> [f32; 2] {
    let f = f.clamp(0.02, 0.7);
    let at = |k: f32| (quantile(h, n, if c > 0.0 { 1.0 - k * f } else { k * f }) - g) / c;
    [at(0.5), at(0.25)]
}

/// 字と地の差の比（今 ÷ 打ったとき）。一様に薄くなる・色が変わるときは、字の側のどの点も同じ割合で動く。2 つの点が
/// 食い違うのは箱の中身の形が変わったとき（細い行が端数だけ縦にずれて字の割合が減る: 真ん中の点が地に落ちて「消えた」
/// と言っていた。箱に少しだけ濃い物が入る: 濃い方の点だけが 2.8 倍に動いて「色だけ」と言っていた）なので、1 に近い方
/// （変わっていないと言う方）を使う。
fn contrast(now: [f32; 2], planted: [f32; 2]) -> f32 {
    let r = |i: usize| if planted[i] > 0.0 { now[i] / planted[i] } else { 1.0 };
    let (a, b) = (r(0), r(1));
    if (a - 1.0).abs() <= (b - 1.0).abs() {
        a
    } else {
        b
    }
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
/// 縦の並びが平らとみる上限。長い字の行の縦の並びはなめらかで、ばらつき ÷ 平均が 0.035 まで下がる（物差しの絵の
/// 700 px の行）ので、形がまったく無い物（箱を縦に貫く棒: 0）だけにする
const Y_FLAT_BELOW: f32 = 0.01;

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

/// 8 本の足し込みに分けた内積（足す順を変えて、自動でベクトルの命令にできる形）。
#[inline]
fn dot8(a: &[f32], b: &[f32]) -> f32 {
    let mut acc = [0f32; 8];
    let (ca, cb) = (a.chunks_exact(8), b.chunks_exact(8));
    let (ra, rb) = (ca.remainder(), cb.remainder());
    for (x, y) in ca.zip(cb) {
        for i in 0..8 {
            acc[i] += x[i] * y[i];
        }
    }
    let mut s = acc.iter().sum::<f32>();
    for (x, y) in ra.iter().zip(rb) {
        s += x * y;
    }
    s
}

/// 重ね合わせの山。
#[derive(Clone, Copy, Debug, Default)]
struct Peak {
    /// 整数のずれ（真ん中 = 見込みの位置からの）
    k: i32,
    /// いちばん合う所の一致
    best: f32,
    /// 山から 2 以上離れた所の、いちばん高い一致
    second: f32,
    /// 小数のずれ（`frac` でなければ k のまま）
    at: f32,
    /// 山の鋭さ: （山 − まわりの平均）÷ まわりのばらつき。まわり = 山から 2 以上離れた所
    psr: f32,
}

/// 同点とみる一致の差。足す順による丸めの誤差（1e-6 ほど）より大きく、本当の山どうしの差より十分小さい
const TIE: f32 = 1e-4;

/// `cur`（覚えた並びより両側 m 長い）の中で、覚えた並びがいちばん合うずれ（正規化した相関）。
/// - 今の並びの和と 2 乗の和は、ずらすたびになめ直さず、差し引きで（Lewis 1995 の和の表と同じ考え）。内積は 8 本に分ける。
/// - 誤差の幅で並んだ山は、見込みの位置（真ん中）に近い方を選ぶ（丸めの違いだけで隣の位置を選ぶと、止まった行が
///   毎コマ 1 px 近く動いたと言う。2026-11-20 の研究 §1.4 の 1）。
/// - `frac` のときだけ、山で 1 回の Lucas–Kanade の当てはめをして 1 px より細かいずれを出す（粗い当たりでは使わない）。
fn ncc_shift(sig: &Sig, cur: &[f32], m: usize, frac: bool) -> Peak {
    let n = sig.r.len();
    if n == 0 || cur.len() < n + 2 * m {
        return Peak::default();
    }
    let ns = 2 * m + 1;
    let mut buf = [0f32; 64];
    let mut big = Vec::new();
    let sc: &mut [f32] = if ns <= buf.len() {
        &mut buf[..ns]
    } else {
        big.resize(ns, 0f32);
        &mut big
    };
    let (mut sum, mut sum2) = (0f64, 0f64);
    for &v in &cur[..n] {
        sum += v as f64;
        sum2 += v as f64 * v as f64;
    }
    for (k, s) in sc.iter_mut().enumerate() {
        if k > 0 {
            let (out, inn) = (cur[k - 1] as f64, cur[k + n - 1] as f64);
            sum += inn - out;
            sum2 += inn * inn - out * out;
        }
        let cn2 = (sum2 - sum * sum / n as f64).max(0.0) as f32;
        // 覚えた並びは平均を引いてあるので、今の並びの平均を引く分は Σr（丸めの誤差だけ）× 平均
        let dot = dot8(&sig.r, &cur[k..k + n]) - (sum / n as f64) as f32 * sig.s;
        *s = if cn2 > 1e-9 { dot / (sig.n * (cn2.sqrt() + 1e-6)) } else { 0.0 };
    }
    let best = sc.iter().fold(f32::MIN, |a, &v| a.max(v));
    let k = (0..ns).filter(|&i| sc[i] >= best - TIE).min_by_key(|&i| (i.abs_diff(m), i)).unwrap_or(m);
    let (mut second, mut side, mut side2, mut nside) = (-1f32, 0f32, 0f32, 0f32);
    for (i, &v) in sc.iter().enumerate() {
        if i.abs_diff(k) >= 2 {
            second = second.max(v);
            side += v;
            side2 += v * v;
            nside += 1.0;
        }
    }
    let psr = if nside >= 3.0 {
        let mean = side / nside;
        (sc[k] - mean) / ((side2 / nside - mean * mean).max(0.0).sqrt() + 0.01)
    } else {
        0.0
    };
    let mut t = 0.0;
    if frac && k > 0 && k < 2 * m {
        t = refine(&sig.r, cur, k).unwrap_or_else(|| {
            // 傾きが取れないときは、一致の山の放物線
            let (a, b, c) = (sc[k - 1], sc[k], sc[k + 1]);
            let den = a - 2.0 * b + c;
            if den < -1e-9 {
                0.5 * (a - c) / den
            } else {
                0.0
            }
        });
    }
    let ki = k as i32 - m as i32;
    Peak { k: ki, best: sc[k], second, at: ki as f32 + t, psr }
}

/// 整数のずれ k の所で、1 px より細かいずれを、並びの傾きから 1 回の当てはめで出す（1 次元の Lucas–Kanade。
/// 傾きは両隣の差の半分で、補間した並びは作らない。2 回めの当てはめは、合成の場面でずれの当たりを変えなかった）。
/// `r` は平均を引いた覚えの並び。今の並びは、明るさの倍率 a を合わせて r ≈ a·cur(k + i + t) とみる。
fn refine(r: &[f32], cur: &[f32], k: usize) -> Option<f32> {
    let n = r.len();
    let last = cur.len() - 1;
    let c = &cur[k..k + n];
    let cm = c.iter().sum::<f32>() / n as f32;
    let (mut cc, mut rc) = (0f32, 0f32);
    for (ri, ci) in r.iter().zip(c) {
        let b = ci - cm;
        cc += b * b;
        rc += ri * b;
    }
    if cc < 1e-6 || rc <= 0.0 {
        return None;
    }
    let a = rc / cc;
    let (mut eg, mut gg) = (0f32, 0f32);
    for (i, (ri, ci)) in r.iter().zip(c).enumerate() {
        let j = k + i;
        let g = 0.5 * (cur[(j + 1).min(last)] - cur[j.saturating_sub(1)]);
        eg += (ri - a * (ci - cm)) * g;
        gg += g * g;
    }
    if gg < 1e-6 {
        return None;
    }
    Some((eg / (a * gg)).clamp(-1.0, 1.0))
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
            let k = c0
                + col[c0..c1].iter().enumerate().fold((0, f32::MAX), |m, (i, &v)| if v < m.1 { (i, v) } else { m }).0;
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
    let b = if vx > 1e-6 {
        w.iter().zip(x).zip(d).map(|((w, x), d)| w * (x - mx) * (d - md)).sum::<f32>() / vx
    } else {
        0.0
    };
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
            Seg { a, b, ink: row.iter().sum(), col: Sig::of(&col[a..b]), row: Sig::of(&row) }
        })
        .collect();
    let x_flat = variation(&col) < FLAT_BELOW;
    let y_flat = variation(&row) < Y_FLAT_BELOW;
    Some(Stake {
        x0: tx0 as i32,
        y0: ty0 as i32,
        nc,
        nr,
        g,
        c,
        f,
        q: tail(&ht, nt, g, c, f),
        colz: Sig::of(&col),
        rowz: Sig::of(&row),
        col,
        row,
        ink,
        segs,
        x_flat,
        y_flat,
    })
}

/// 窓の重み `w`（幅 ww・高さ wh、真ん中が見込みの位置で両側 m）の中で、杭の形がどこにあるか（横・縦の山）。
/// 横が平らな杭は横のずれを、縦が平らな杭は縦のずれを 0 に決める（その向きの一致は測れないので 1 とする）。
fn locate(s: &Stake, w: &[u8], ww: usize, wh: usize, m: usize) -> (Peak, Peak) {
    let mi = m as i32;
    let flat = Peak { k: 0, best: 1.0, second: 0.0, at: 0.0, psr: f32::INFINITY };
    // 1 回め: 窓の全部の並びで、だいたいのずれ（整数だけ）
    let dx0 = if s.x_flat { 0 } else { ncc_shift(&s.colz, &cols(w, ww, 0, ww, 0, wh), m, false).k };
    let dy0 = if s.y_flat { 0 } else { ncc_shift(&s.rowz, &rows(w, ww, 0, ww, 0, wh), m, false).k };
    // 2 回め: 見つけた帯の中だけの並びで（上下・左右の隣の字を入れない）
    let (xa, ya) = ((mi + dx0) as usize, (mi + dy0) as usize);
    let px = if s.x_flat { flat } else { ncc_shift(&s.colz, &cols(w, ww, 0, ww, ya, ya + s.nr), m, true) };
    let py = if s.y_flat { flat } else { ncc_shift(&s.rowz, &rows(w, ww, xa, xa + s.nc, 0, wh), m, true) };
    (px, py)
}

/// 拡大縮小のとき、狭い探す窓より外に読む幅（各辺。`scale_search`）。
fn scale_padding(length: usize) -> usize {
    (0.14 * length as f32).ceil() as usize + 1
}

impl Stake {
    /// 打ったときの数（試しの道具の KASANE_STAKE_DEBUG で出す）。
    pub fn describe(&self) -> String {
        format!(
            "({},{} {}x{}) 地 {:.0} 差 {:.0} 字の割合 {:.2} 濃さの目安 {:.2} 節 {} 平ら {}{}",
            self.x0,
            self.y0,
            self.nc,
            self.nr,
            self.g,
            self.c,
            self.f,
            self.q[0],
            self.segs.len(),
            if self.x_flat { "横" } else { "" },
            if self.y_flat { "縦" } else { "" }
        )
    }

    /// 幅 m・見込みのずれ pred で確かめるときの探す窓（箱 ±m。絵の w・h で切る）。拡大縮小を探さなければ、確かめが読む
    /// のはこの中だけ。
    pub fn window(&self, m: usize, pred: (i32, i32), w: usize, h: usize) -> (usize, usize, usize, usize) {
        let (x, y, m) = (self.x0 + pred.0, self.y0 + pred.1, m as i32);
        let clip = |v: i32, hi: usize| v.clamp(0, hi as i32) as usize;
        (clip(x - m, w), clip(y - m, h), clip(x + self.nc as i32 + m, w), clip(y + self.nr as i32 + m, h))
    }

    /// 幅 m・見込みのずれ pred で確かめるときに読む四角（絵の座標 [x0, x1) x [y0, y1)。拡大縮小を探す余白を含み、
    /// 絵の w・h で切る）。前のコマと同じ m・pred で、この四角の画素が変わっていなければ、確かめの答えも同じ。
    pub fn reads(&self, m: usize, pred: (i32, i32), w: usize, h: usize) -> (usize, usize, usize, usize) {
        let (px, py) = ((m + scale_padding(self.nc)) as i32, (m + scale_padding(self.nr)) as i32);
        let (x, y) = (self.x0 + pred.0, self.y0 + pred.1);
        let clip = |v: i32, hi: usize| v.clamp(0, hi as i32) as usize;
        (clip(x - px, w), clip(y - py, h), clip(x + self.nc as i32 + px, w), clip(y + self.nr as i32 + py, h))
    }
}

/// 行の箱に、取り込んだままの絵から杭を打つ（箱の所だけ明るさに直す）。
pub fn plant_bgra(img: &Bgra, bx: (i32, i32, i32, i32)) -> Option<Stake> {
    let clip = |v: i32, hi: usize| v.clamp(0, hi as i32) as usize;
    let (x0, y0, x1, y1) = (clip(bx.0, img.w), clip(bx.1, img.h), clip(bx.2, img.w), clip(bx.3, img.h));
    if x1 <= x0 || y1 <= y0 {
        return None;
    }
    let px = luma_rect(img, x0, y0, x1, y1);
    let local = Gray { w: x1 - x0, h: y1 - y0, px: &px };
    let mut s = plant(&local, (0, 0, (x1 - x0) as i32, (y1 - y0) as i32))?;
    s.x0 += x0 as i32;
    s.y0 += y0 as i32;
    Some(s)
}

/// 確かめに見せる絵: 明るさに直した絵全体か、取り込んだままの絵。
#[derive(Clone, Copy)]
enum Src<'a> {
    Gray(&'a Gray<'a>),
    Bgra(&'a Bgra<'a>),
}

impl Src<'_> {
    fn size(self) -> (usize, usize) {
        match self {
            Src::Gray(g) => (g.w, g.h),
            Src::Bgra(b) => (b.w, b.h),
        }
    }

    /// 四角 [x0, x1) x [y0, y1) の明るさ（行ごと）。BGRA なら、ここで初めて明るさに直す。
    fn luma(self, x0: usize, y0: usize, x1: usize, y1: usize) -> Vec<u8> {
        match self {
            Src::Gray(g) => {
                let mut out = Vec::with_capacity((x1 - x0) * (y1 - y0));
                for y in y0..y1 {
                    out.extend_from_slice(&g.px[y * g.w + x0..y * g.w + x1]);
                }
                out
            }
            Src::Bgra(b) => luma_rect(b, x0, y0, x1, y1),
        }
    }
}

/// 杭を、取り込んだままの絵で確かめる。明るさに直すのは、探す窓（箱 ±m）と、拡大縮小を探すときだけその余白
/// （`Stake::reads` の四角の中）。答えは、絵全体を明るさに直して `check` したときと同じ。
pub fn check_bgra(img: &Bgra, s: &Stake, m: usize, pred: (i32, i32)) -> Option<Reading> {
    check_src(Src::Bgra(img), s, m, pred)
}

/// 杭を、今の絵で確かめる。`m` は探す幅（px）、`pred` は見込みのずれ（前のフレームまでに分かっているずれ）。
/// 探す範囲が絵からはみ出すときは None。
pub fn check(img: &Gray, s: &Stake, m: usize, pred: (i32, i32)) -> Option<Reading> {
    check_src(Src::Gray(img), s, m, pred)
}

fn check_src(src: Src, s: &Stake, m: usize, pred: (i32, i32)) -> Option<Reading> {
    let mi = m as i32;
    let (iw, ih) = src.size();
    let (wx0, wy0) = (s.x0 + pred.0 - mi, s.y0 + pred.1 - mi);
    let (ww, wh) = (s.nc + 2 * m, s.nr + 2 * m);
    if wx0 < 0 || wy0 < 0 || wx0 as usize + ww > iw || wy0 as usize + wh > ih {
        return None;
    }
    let (wx0, wy0) = (wx0 as usize, wy0 as usize);
    // 探す窓だけの明るさ（窓の中の座標で見る）
    let wpx = src.luma(wx0, wy0, wx0 + ww, wy0 + wh);
    let img = &Gray { w: ww, h: wh, px: &wpx };
    // 地と濃さの目安: 杭の箱の中の明るさから（ある位置 (bx, by) の箱で）
    let look_at = |bx: usize, by: usize| {
        let (h, n) = hist(img, bx, by, bx + s.nc, by + s.nr);
        let g = ground(&h, n, s.c, s.f);
        (g, contrast(tail(&h, n, g, s.c, s.f), s.q))
    };
    // まず見込みの位置で。形を探したあと、見つけた位置で測り直す（大きく動いたとき、見込みの位置は字の無い隙間の
    // ことがあり、そこで測ると「薄くなった・消えた」と取り違える: 1 コマ 15 px のスクロールで起きた）
    let (mut g, mut e) = look_at(m, m);
    let mut t = lut(g, s.c * e.clamp(0.15, 1.5));
    let mut w = mask(img, &t, 0, 0, ww, wh);
    let mut found = locate(s, &w, ww, wh, m);
    let (g2, e2) = look_at((mi + found.0.k) as usize, (mi + found.1.k) as usize);
    if (e2.clamp(0.15, 1.5) - e.clamp(0.15, 1.5)).abs() > 0.25 || (g2 - g).abs() > 0.25 * s.c.abs() {
        t = lut(g2, s.c * e2.clamp(0.15, 1.5));
        w = mask(img, &t, 0, 0, ww, wh);
        found = locate(s, &w, ww, wh, m);
    }
    (g, e) = (g2, e2);
    let (px, py) = found;
    let (dx, rx, rx2, fx, dy, ry, ry2, fy) = (px.k, px.best, px.second, px.at, py.k, py.best, py.second, py.at);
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
        edge: (!s.x_flat && dx.unsigned_abs() as usize == m) || (!s.y_flat && dy.unsigned_abs() as usize == m),
        psr: px.psr.min(py.psr),
        seg_min: 1.0,
        seg_2nd: 1.0,
        seg_mean: 1.0,
        seg_worst: 0,
        scale_searched: false,
    };
    // 節ごとのずれ
    let ms = 2usize;
    for sg in &s.segs {
        let (lo, hi) = (xa + sg.a, xa + sg.b);
        let (l2, h2) = (lo.saturating_sub(ms), (hi + ms).min(ww));
        let p1 = if s.y_flat {
            Peak { k: 0, best: 1.0, second: 0.0, at: 0.0, psr: f32::INFINITY }
        } else {
            ncc_shift(&sg.row, &rows(&w, ww, l2, h2, 0, wh), m, true)
        };
        let (d1, r1, f1) = (p1.k, p1.best, p1.at);
        let (mut f2, mut r2) = (0.0, 1.0);
        if lo >= ms && hi + ms <= ww {
            let y = (mi + d1) as usize;
            let p2 = ncc_shift(&sg.col, &cols(&w, ww, lo - ms, hi + ms, y, y + s.nr), ms, true);
            (f2, r2) = (p2.at, p2.best);
        }
        out.segs.push((f2 + dx as f32 + pred.0 as f32, f1 + pred.1 as f32, r1.min(r2)));
    }
    // 節のずれを、行の上の位置 x の直線 a + b·x に当てはめる。横の傾き b は大きさの変化（幅が 1+b 倍）、縦の傾き b は
    // 傾き（回転）、縦の直線からの残りは 1 字ずつの揺れ。1 枚の絵の中で、動き方の種類を分ける手がかり
    let (mut sx, mut sy, mut ngood) = (0f32, 0f32, 0usize);
    if !out.segs.is_empty() {
        let xc: Vec<f32> = s.segs.iter().map(|g| (g.a + g.b) as f32 / 2.0 - s.nc as f32 / 2.0).collect();
        let wg: Vec<f32> =
            s.segs.iter().zip(&out.segs).map(|(g, o)| if o.2 > SEG_GOOD { g.ink } else { 0.0 }).collect();
        ngood = out.segs.iter().filter(|o| o.2 > SEG_GOOD).count();
        out.good = ngood as f32 / out.segs.len() as f32;
        let mut by: Vec<f32> = out.segs.iter().map(|o| o.2).collect();
        out.seg_worst = (0..by.len()).min_by(|&a, &b| by[a].total_cmp(&by[b])).unwrap_or(0);
        by.sort_by(|a, b| a.total_cmp(b));
        out.seg_min = by[0];
        out.seg_2nd = *by.get(1).unwrap_or(&by[0]);
        out.seg_mean = by.iter().sum::<f32>() / by.len() as f32;
        if ngood > 0 {
            let dys: Vec<f32> = out.segs.iter().map(|o| o.1).collect();
            let (ax, bx) = fit(&xc, &out.segs.iter().map(|o| o.0).collect::<Vec<_>>(), &wg);
            let (ay, by) = fit(&xc, &dys, &wg);
            (out.tx, out.ty, sx, sy) = (ax, ay, bx, by);
            if ngood >= 3 {
                let sw: f32 = wg.iter().sum();
                let ms: f32 =
                    xc.iter().zip(&dys).zip(&wg).map(|((x, d), w)| w * (d - ay - by * x).powi(2)).sum::<f32>() / sw;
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
        out.scale_searched = true;
        scale_search(src, s, &t, m, (wx0, wy0, ww, wh), &mut out);
    }
    if !out.edge
        && !s.y_flat
        && out.how == How::Shift
        && (rx >= 0.85 || (rx >= 0.6 && seg_rise.abs() >= 2.0))
        && (ry < 0.93 || seg_rise.abs() >= 2.0)
    {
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
            ncc_shift(&s.rowz, &rw, m, false).best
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

/// 入れ物の粗い動きの地図（設計 §4.3 のまとまった動きの手がかり）: 入れ物の四角の中に縦の細い帯を何本か取り、帯ごとに
/// 行ごとの明るさの和を持つ。前に取った物と並べて、中身が縦にどれだけ流れたかを、帯ごとに（その帯と両隣をまとめて）
/// 出す。入れ物の中で 1 つの列だけが流れても、その列の下の帯だけが流れを持つ。行の端の位置は帯ごとに違うので、行の間隔
/// ぶんずれた所と取り違えにくい。杭の確かめの前に、探す所の中心を決めるのに使う。
pub struct Strips {
    /// 取った四角（絵の座標 [x0, x1) x [y0, y1)）
    pub rect: (usize, usize, usize, usize),
    xs: Vec<usize>,
    prof: Vec<Vec<f32>>,
}

/// 帯の幅（px）と本数の上限
const STRIP_W: usize = 8;
const STRIPS: usize = 16;
/// 粗く探すときに足す段の数
const STRIP_Q: usize = 4;

/// 帯 1 本・ずれ 1 つの数（共分散・前の分散・今の分散）
type StripStat = Option<(f32, f32, f32)>;

/// 1 回の比べで使い回す数（粗い並びと、帯・ずれごとの数。粗い方は帯 × ずれの表、細かい方は見た所だけ）
struct StripWork<'a> {
    a: &'a [Vec<f32>],
    b: &'a [Vec<f32>],
    ca: Vec<Vec<f32>>,
    cb: Vec<Vec<f32>>,
    /// 粗く探す幅（粗い段で ±reach）
    reach: i32,
    coarse: Vec<Option<StripStat>>,
    full: HashMap<(usize, i32), StripStat>,
}

impl StripWork<'_> {
    /// 帯 i の、中身が下へ d 段（今の段 j = 前の段 j - d）のときの数。重なる段が 1/3 に満たなければ None
    fn stat(a: &[f32], b: &[f32], d: i32) -> StripStat {
        let n = a.len() as i32;
        let (lo, hi) = (d.max(0), n.min(n + d));
        if hi - lo < (n / 3).max(4) {
            return None;
        }
        let (cur, prev) = (&b[lo as usize..hi as usize], &a[(lo - d) as usize..(hi - d) as usize]);
        // 1 回なめて和を取る（桁落ちしないよう f64 で）
        let (mut sc, mut sp, mut scp, mut scc, mut spp) = (0f64, 0f64, 0f64, 0f64, 0f64);
        for (&c, &p) in cur.iter().zip(prev) {
            let (c, p) = (c as f64, p as f64);
            sc += c;
            sp += p;
            scp += c * p;
            scc += c * c;
            spp += p * p;
        }
        let m = cur.len() as f64;
        let cov = scp - sc * sp / m;
        let (va, vb) = ((spp - sp * sp / m).max(0.0), (scc - sc * sc / m).max(0.0));
        Some((cov as f32, va as f32, vb as f32))
    }

    /// 帯の組 `which` をまとめた一致（-1〜1）。粗い並び（`coarse`）か、そのままの並びで
    fn score(&mut self, which: &[usize], d: i32, coarse: bool) -> Option<f32> {
        let (mut cov, mut va, mut vb) = (0f32, 0f32, 0f32);
        for &i in which {
            let s = if coarse {
                if d.abs() > self.reach {
                    continue;
                }
                let k = i * (2 * self.reach as usize + 1) + (d + self.reach) as usize;
                match self.coarse[k] {
                    Some(s) => s,
                    None => {
                        let s = Self::stat(&self.ca[i], &self.cb[i], d);
                        self.coarse[k] = Some(s);
                        s
                    }
                }
            } else {
                let (a, b) = (&self.a[i], &self.b[i]);
                *self.full.entry((i, d)).or_insert_with(|| Self::stat(a, b, d))
            };
            if let Some((c, x, y)) = s {
                cov += c;
                va += x;
                vb += y;
            }
        }
        (va > 0.0 && vb > 0.0).then(|| cov / (va * vb).sqrt())
    }

    /// 帯の組 `which` の流れの候補（よい順に最大 3 つ）。先に `guess` の ±2 px を見て、いちばん合う所が 0.95 以上なら
    /// それだけ（止まっている・揺れている・同じ速さで流れている。地図の流れは杭が確かめるので、この線は速さのため）
    fn find(&mut self, which: &[usize], guess: &[i32]) -> Vec<(i32, f32)> {
        match self.near(which, guess) {
            Some(b) => vec![b],
            None => self.far(which),
        }
    }

    /// `guess` の ±2 px でいちばん合う所（0.95 以上のときだけ）。先に `guess` そのものを見て、0.995 以上ならそれ
    fn near(&mut self, which: &[usize], guess: &[i32]) -> Option<(i32, f32)> {
        let first = guess
            .iter()
            .filter_map(|&d| self.score(which, d, false).map(|s| (d, s)))
            .max_by(|a, b| a.1.total_cmp(&b.1));
        if let Some(f) = first.filter(|f| f.1 >= 0.995) {
            return Some(f);
        }
        let mut near: Vec<i32> = Vec::new();
        for g in guess {
            for d in g - 2..=g + 2 {
                if !near.contains(&d) {
                    near.push(d);
                }
            }
        }
        let best = near
            .iter()
            .filter_map(|&d| self.score(which, d, false).map(|s| (d, s)))
            .max_by(|a, b| a.1.total_cmp(&b.1).then(b.0.abs().cmp(&a.0.abs())));
        best.filter(|b| b.1 >= 0.95)
    }

    /// 広く探す: 粗い並びで ±(高さの 2/3) を見て、山を 3 つまで細かく見直す（よい順）
    fn far(&mut self, which: &[usize]) -> Vec<(i32, f32)> {
        if self.ca.is_empty() {
            let coarse = |p: &[Vec<f32>]| -> Vec<Vec<f32>> {
                p.iter().map(|v| v.chunks_exact(STRIP_Q).map(|c| c.iter().sum()).collect()).collect()
            };
            (self.ca, self.cb) = (coarse(self.a), coarse(self.b));
            self.coarse = vec![None; self.ca.len() * (2 * self.reach as usize + 1)];
        }
        let reach = self.reach;
        let sc: Vec<(i32, f32)> = (-reach..=reach).filter_map(|d| self.score(which, d, true).map(|s| (d, s))).collect();
        let mut peaks: Vec<(i32, f32)> = (0..sc.len())
            .filter(|&i| (i == 0 || sc[i - 1].1 <= sc[i].1) && (i + 1 == sc.len() || sc[i + 1].1 <= sc[i].1))
            .map(|i| sc[i])
            .collect();
        peaks.sort_by(|a, b| b.1.total_cmp(&a.1));
        let q = STRIP_Q as i32;
        let mut out: Vec<(i32, f32)> = Vec::new();
        for (d, _) in peaks.into_iter().take(3) {
            let best = (d * q - q..=d * q + q)
                .filter_map(|e| self.score(which, e, false).map(|s| (e, s)))
                .max_by(|a, b| a.1.total_cmp(&b.1));
            if let Some(b) = best.filter(|b| out.iter().all(|o| (o.0 - b.0).abs() > 2)) {
                out.push(b);
            }
        }
        out.sort_by(|a, b| b.1.total_cmp(&a.1));
        out
    }
}

impl Strips {
    fn take(img: &Bgra, rect: (usize, usize, usize, usize), xs: Vec<usize>) -> Strips {
        let (_, y0, _, y1) = rect;
        let prof = xs
            .iter()
            .map(|&x| {
                // 明るさの重み（`luma1` と同じ）を 8 画素ぶん足してから割る（1 画素ずつ丸めない。並びの形だけを見る）
                (y0..y1)
                    .map(|y| {
                        let row = &img.px[(y * img.w + x) * 4..(y * img.w + x + STRIP_W) * 4];
                        let mut v = 0u32;
                        for p in row.chunks_exact(4) {
                            v += p[0] as u32 * 29 + p[1] as u32 * 150 + p[2] as u32 * 77;
                        }
                        v as f32 / 256.0
                    })
                    .collect()
            })
            .collect();
        Strips { rect, xs, prof }
    }

    /// 四角 `rect` に帯を取る（幅を等分した区切りの真ん中に、32 px に 1 本・16 本まで）。小さすぎれば None。
    pub fn of(img: &Bgra, rect: (usize, usize, usize, usize)) -> Option<Strips> {
        let (x0, y0, x1, y1) = (rect.0.min(img.w), rect.1.min(img.h), rect.2.min(img.w), rect.3.min(img.h));
        if x1 < x0 + 4 * STRIP_W || y1 < y0 + 16 {
            return None;
        }
        let n = ((x1 - x0) / (4 * STRIP_W)).clamp(1, STRIPS);
        let xs = (0..n).map(|i| x0 + (x1 - x0) * (2 * i + 1) / (2 * n) - STRIP_W / 2).collect();
        Some(Self::take(img, (x0, y0, x1, y1), xs))
    }

    /// 同じ帯を、今の絵で取り直す（絵の大きさが変わって入らなければ None）。
    pub fn again(&self, img: &Bgra) -> Option<Strips> {
        let (x0, y0, x1, y1) = self.rect;
        if x1 > img.w || y1 > img.h || x1 <= x0 || y1 <= y0 {
            return None;
        }
        Some(Self::take(img, self.rect, self.xs.clone()))
    }

    pub fn len(&self) -> usize {
        self.xs.len()
    }

    /// 帯 i の真ん中の x
    pub fn centre(&self, i: usize) -> i32 {
        (self.xs[i] + STRIP_W / 2) as i32
    }

    /// x0..x1 の下にある帯（真ん中が入る物。無ければいちばん近い 1 本）
    pub fn under(&self, x0: i32, x1: i32) -> Vec<usize> {
        let v: Vec<usize> = (0..self.len()).filter(|&i| (x0..x1).contains(&self.centre(i))).collect();
        if !v.is_empty() || self.xs.is_empty() {
            return v;
        }
        let mid = (x0 + x1) / 2;
        vec![(0..self.len()).min_by_key(|&i| (self.centre(i) - mid).abs()).unwrap_or(0)]
    }

    fn work<'a>(&'a self, prev: &'a Strips) -> Option<StripWork<'a>> {
        if prev.rect != self.rect || prev.xs != self.xs {
            return None;
        }
        // 粗く探す幅: 四角の高さの 2/3 まで、256 px まで（それより大きな飛びは頁がめくれたのと同じで、杭が読み直す）
        let rows = self.prof.first().map_or(0, |v| v.len() / STRIP_Q) as i32;
        let reach = (rows * 2 / 3).min(256 / STRIP_Q as i32);
        Some(StripWork {
            a: &prev.prof,
            b: &self.prof,
            ca: Vec::new(),
            cb: Vec::new(),
            reach,
            coarse: Vec::new(),
            full: HashMap::new(),
        })
    }

    /// prev から self への縦の流れ（中身が下へ d px）の候補を、帯を全部まとめて、よい順に最大 3 つ（|d| が四角の高さの
    /// 2/3 まで）。先に `guess` の流れを見て、ほぼ同じ（0.98 以上）ならそれだけを返す。
    pub fn shift_from(&self, prev: &Strips, guess: &[i32]) -> Vec<(i32, f32)> {
        let all: Vec<usize> = (0..self.len()).collect();
        self.work(prev).map_or_else(Vec::new, |mut w| w.find(&all, guess))
    }

    /// 帯ごとの、prev から self への縦の流れと一致（その帯と両隣をまとめて見る。先に、その帯の前の流れ `last[i]` と 0 を
    /// 見る）。字の無い帯は None。
    pub fn steps_from(&self, prev: &Strips, last: &[i32]) -> Vec<Option<(i32, f32)>> {
        let near = self.steps_near(prev, last);
        let todo: Vec<usize> = (0..self.len()).filter(|&i| near[i].is_none()).collect();
        let mut out = near;
        for (i, st) in self.steps_far(prev, &todo) {
            out[i] = st;
        }
        out
    }

    fn around(&self, i: usize) -> Vec<usize> {
        (i.saturating_sub(1)..(i + 2).min(self.len())).collect()
    }

    /// 帯ごとの、前の流れ `last[i]` と 0 の ±2 px の中でいちばん合う流れ（0.95 以上のときだけ。その帯と両隣をまとめて
    /// 見る）。安い。決まらなかった帯は、要るときに `steps_far` で探す
    pub fn steps_near(&self, prev: &Strips, last: &[i32]) -> Vec<Option<(i32, f32)>> {
        let n = self.len();
        let Some(mut w) = self.work(prev) else { return vec![None; n] };
        (0..n).map(|i| w.near(&self.around(i), &[last.get(i).copied().unwrap_or(0), 0])).collect()
    }

    /// 帯 `which` のそれぞれを広く探す（その帯と両隣をまとめて）。字の無い帯は None
    pub fn steps_far(&self, prev: &Strips, which: &[usize]) -> Vec<(usize, Option<(i32, f32)>)> {
        let Some(mut w) = self.work(prev) else { return which.iter().map(|&i| (i, None)).collect() };
        which.iter().map(|&i| (i, w.far(&self.around(i)).first().copied())).collect()
    }
}

/// 拡大縮小を探す: 覚えた並びを s 倍に引き伸ばして、いちばん合う s。窓は、伸びたぶんだけ広げて取り直す。
fn scale_search(src: Src, s: &Stake, t: &[u8; 256], m: usize, win: (usize, usize, usize, usize), out: &mut Reading) {
    let (wx0, wy0, ww, wh) = win;
    let (iw, ih) = src.size();
    let (ex, ey) = (scale_padding(s.nc), scale_padding(s.nr));
    let (a0, b0) = (wx0.saturating_sub(ex), wy0.saturating_sub(ey));
    let (a1, b1) = ((wx0 + ww + ex).min(iw), (wy0 + wh + ey).min(ih));
    let (w2w, w2h) = (a1 - a0, b1 - b0);
    let w2: Vec<u8> = src.luma(a0, b0, a1, b1).into_iter().map(|v| t[v as usize]).collect();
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
        let r1 = ncc_shift(&Sig::of(&rc), &col2[ox - mm..ox + rc.len() + mm], mm, false).best;
        let r2 =
            if s.y_flat { 1.0 } else { ncc_shift(&Sig::of(&rr), &row2[oy - mr..oy + rr.len() + mr], mr, false).best };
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

/// 「1 つの節だけ合わない」とみる、節の一致のいちばん悪い値の上限
const DOUBT_SEG: f32 = 0.7;
/// そのとき、ほかの節（2 番めに悪い節）が合っている下限
const DOUBT_REST: f32 = 0.8;

/// 1 回の確かめの数から判定する（1 コマだけで決める。数コマの続きは `Judge`）。
pub fn verdict(r: &Reading) -> Verdict {
    verdict_after(r, None)
}

/// 前のコマの判定 `prev` を見て判定する。決まりは、合成の正解（`kasane bench stakes --synth --dump`）から深さ 4 の木で
/// 分かれ目を探し（`docs/handoff/stake-verdict/learn.py`）、人が丸めた物（2026-11-21。docs/stakes-stage-0.5-2026-11-20.md）。
/// - 隠すのは強い証拠のときだけ: 消えた（字と地の差がほとんど無い）、または行の全体が違う（字の並び方 = 横の並びが
///   合わず、節もほとんど合わない）。
/// - 形が崩れたが強い証拠ではない: 隠さずに読み直す（`Doubt`）。1 つの節だけ合わないときは `one_chunk_off`。
/// - 「動いた」「色だけ」のしきいには幅（ヒステリシス）を持たせ、しきいの上で毎コマ入れ替わらないようにする
///   （0.5 px の端数のずれ・差の比 0.85 の前後で入れ替わっていた。2026-11-20 の研究 §1.4 の 2）。
fn verdict_after(r: &Reading, prev: Option<Verdict>) -> Verdict {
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
    // 行の全体が違う: 字の並び方（横の並び）が合わず、合う節が 3 割に満たず、2 番めに悪い節も合わない
    if r.rho < 0.6 && r.rx < 0.6 && r.good <= 0.34 && r.seg_2nd < 0.5 && r.r > 0.3 && r.r < 3.0 {
        return Verdict::Changed;
    }
    // 動いた: 前のコマで動いていたら 0.35 px まで動いたまま、止まっていたら 0.65 px から（初めは 0.5 px）
    let step = match prev {
        Some(Verdict::Moved | Verdict::Wobble) => 0.35,
        Some(Verdict::Same | Verdict::Colour) => 0.65,
        _ => 0.5,
    };
    let moved = r.tx.abs() >= step || r.ty.abs() >= step;
    // 色だけ: 前のコマで色だけなら、差の比 0.9〜1.15・地の変化 9 の内に戻るまで色だけ。同じだったら 0.8・1.25・15 を
    // 越えてから（初めは 0.85・1.2・12）
    let (lo, hi, dg) = match prev {
        Some(Verdict::Colour) => (0.9, 1.15, 9.0),
        Some(Verdict::Same) => (0.8, 1.25, 15.0),
        _ => (0.85, 1.2, 12.0),
    };
    let colour = r.c < lo || r.c > hi || r.dg.abs() > dg;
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
            return if colour { Verdict::Colour } else { Verdict::Same };
        }
        return Verdict::Unsure;
    }
    // 形は崩れたが、行の全体が違うとまでは言えない（帯・大きさの探しの外れ・物が乗る）: 隠さずに読み直す
    if r.rho < 0.6 && r.r > 0.3 && r.r < 3.0 {
        return Verdict::Doubt;
    }
    Verdict::Unsure
}

/// 判定から決まる、訳への扱い。
#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash)]
pub enum Act {
    /// そのまま（ずらす・形を変えるを含む）
    Keep,
    /// 隠さずに、その行だけ読み直す
    Read,
    /// 隠して、その行を読み直す
    Hide,
}

/// 行の形は合うのに、1 つの節だけ形が合わない（ほかの節はよく合う）: 一部の字（数が 1 つ・語が 1 つ）が替わったかも
/// しれない。小さな物が乗っただけ・帯の端でも同じ形になるので、隠さずにその行だけ読み直す。合成の正解で、1 節だけ
/// 替わった字のいちばん悪い節は中央値 0.27、同じ字（重ね直し・ざらつき）は下から 5% の点でも 0.80（木の分かれ目 0.744）。
pub fn one_chunk_off(r: &Reading) -> bool {
    r.segs.len() >= 2 && r.seg_min < DOUBT_SEG && r.seg_2nd >= DOUBT_REST
}

impl Verdict {
    /// この判定のコマの位置を、動き方（`Track`）の記録に入れてよいか（形が崩れた・変わった・決められないコマは入れない）。
    pub fn trusts_position(self) -> bool {
        !matches!(self, Verdict::Changed | Verdict::Gone | Verdict::Unsure | Verdict::Doubt)
    }

    /// 1 コマだけで決めるときの扱い（節の印は見ない。数コマの続きは `Judge`、1 コマで節の印も見るのは `act`）。
    pub fn act(self) -> Act {
        match self {
            Verdict::Changed | Verdict::Gone => Act::Hide,
            Verdict::Unsure | Verdict::Doubt => Act::Read,
            _ => Act::Keep,
        }
    }
}

/// 1 コマだけで決めるときの扱い（判定と、1 つの節だけ合わない印）。
pub fn act(r: &Reading, v: Verdict) -> Act {
    match v.act() {
        Act::Keep if one_chunk_off(r) => Act::Read,
        a => a,
    }
}

/// 1 コマの判定と、それを数コマの続きで直した扱い。
#[derive(Clone, Copy, Debug)]
pub struct Call {
    pub verdict: Verdict,
    /// 1 つの節だけ合わない（`one_chunk_off`）か、形が崩れた（`Doubt`）
    pub doubt: bool,
    /// 訳を隠す
    pub hide: bool,
    /// その行を読み直す頼み（読み直して打ち直すまで、次は出さない）
    pub read: bool,
}

/// 杭 1 本の判定を、コマをまたいで見る係（設計 §4.7 の「判定は 2 フレームの多数」）。
/// - 隠すのは、強い証拠（字が変わった・消えた）が 2 コマ続いたとき。
/// - 読み直しを頼むのは、隠すとき・同じ節が 3 コマ続けて合わない（`one_chunk_off`・`Doubt`）とき・「分からない」が
///   3 コマ続いたとき。
///   通り過ぎる小さな物や、戻る波は、合わない節が動くか 1〜2 コマで消えるので頼まない（揺れるメニューの節は、一致が
///   しきいの近くを行き来する。本物の字の替わりは残る）。
/// - 「動いた」「色だけ」のしきいは、前のコマの判定で幅を持たせる（`verdict_after`）。
#[derive(Default)]
pub struct Judge {
    /// 前のコマの判定
    last: Option<Verdict>,
    /// 続けて「字が変わった」「消えた」と言った回数
    strong: u32,
    /// 続けて同じ節で「1 つの節だけ合わない」と言った回数と、その節
    doubt: u32,
    doubt_at: usize,
    /// 続けて「分からない」と言った回数
    unsure: u32,
}

impl Judge {
    /// 隠す・読むへの続き（字が変わった・節が合わない・分からない）を数えている途中か。
    pub fn pending(&self) -> bool {
        self.strong > 0 || self.doubt > 0 || self.unsure > 0
    }

    pub fn step(&mut self, r: &Reading) -> Call {
        let v = verdict_after(r, self.last);
        self.last = Some(v);
        self.strong = if matches!(v, Verdict::Changed | Verdict::Gone) { self.strong + 1 } else { 0 };
        let doubt = v == Verdict::Doubt || (one_chunk_off(r) && v.act() == Act::Keep);
        self.doubt = match doubt {
            true if self.doubt > 0 && r.seg_worst.abs_diff(self.doubt_at) <= 1 => self.doubt + 1,
            true => 1,
            false => 0,
        };
        self.doubt_at = r.seg_worst;
        self.unsure = if v == Verdict::Unsure { self.unsure + 1 } else { 0 };
        let hide = self.strong >= 2;
        let read = hide || self.doubt >= 3 || self.unsure >= 3;
        if read {
            (self.strong, self.doubt, self.unsure) = (0, 0, 0);
        }
        Call { verdict: v, doubt, hide, read }
    }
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
        if r.how != How::Shift || !matches!(verdict, Verdict::Same | Verdict::Colour | Verdict::Moved | Verdict::Wobble)
        {
            self.missed();
            return;
        }
        self.interval = t - self.observed_at.unwrap_or(t);
        self.velocity = match (verdict, motion) {
            (Verdict::Moved, Motion::Travel { vx, vy }) if self.interval > 0.0 => {
                // 履歴で向きを確かめ、速さは直近の観測間隔から取る。静止していた時間で動き出しを薄めない。
                let axis = |delta: f32, speed: f32| {
                    let recent = delta / self.interval;
                    if recent * speed > 0.0 {
                        recent
                    } else {
                        0.0
                    }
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
        let range =
            |f: fn(&Sample) -> f32| h.iter().map(f).fold(f32::MIN, f32::max) - h.iter().map(f).fold(f32::MAX, f32::min);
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
        glyphs_h(w, h, n, seed, 24.0)
    }

    /// 字の高さ gh の字もどき
    fn glyphs_h(w: usize, h: usize, n: usize, seed: u64, gh: f32) -> Vec<f32> {
        let mut rng = Rng(seed);
        let ss = 4usize;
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
    fn other_text_is_not_kept() {
        // 同じ数の字が同じ所に並ぶ別の字: 字もどきは乱数の線なので、節ごとには偶然よく合うことがある（本物の別の行では、
        // 合う節はほとんど無い）。隠すか、少なくとも読み直す
        for seed in 1..6 {
            let (_, s) = scene(seed);
            let other = glyphs(W, H, 9, seed + 100);
            let r = look(&comp(&other, 40.0, 220.0, 1.0), &s, 6);
            assert!(r.rho < 0.6, "{r:?}");
            assert!(matches!(verdict(&r), Verdict::Changed | Verdict::Doubt), "{:?} {r:?}", verdict(&r));
        }
    }

    #[test]
    fn a_different_line_is_changed_and_hidden_on_the_second_frame() {
        // 字の数も並びも違う行（9 字 → 5 字）: 横の並びも節も合わない = 強い証拠。隠すのは 2 コマ続いてから
        for seed in 1..6 {
            let (_, s) = scene(seed);
            let other = comp(&glyphs(W, H, 5, seed + 100), 40.0, 220.0, 1.0);
            let r = look(&other, &s, 6);
            assert_eq!(verdict(&r), Verdict::Changed, "rx {} good {} seg_2nd {} r {}", r.rx, r.good, r.seg_2nd, r.r);
            let mut judge = Judge::default();
            let first = judge.step(&r);
            assert!(!first.hide && !first.read, "{first:?}");
            let second = judge.step(&r);
            assert!(second.hide && second.read, "{second:?}");
        }
    }

    #[test]
    fn one_replaced_chunk_is_read_without_hiding() {
        // 1 つの節だけ別の節の字に替わる（数が 1 つ替わる形）: 隠さず、同じ節が 3 コマ続けて合わなければ読み直す
        let mut n = 0;
        for seed in 1..6 {
            let (wm, s) = scene(seed);
            let (j, k) = (s.segs.len() / 2, 0);
            let mut wv = wm.clone();
            let (ja, jb, ka) = (s.x0 as usize + s.segs[j].a, s.x0 as usize + s.segs[j].b, s.x0 as usize + s.segs[k].a);
            for y in 0..H {
                for x in ja..jb {
                    wv[y * W + x] = wm[y * W + ka + (x - ja)];
                }
            }
            let r = look(&comp(&wv, 40.0, 220.0, 1.0), &s, 4);
            if !one_chunk_off(&r) {
                continue; // 字もどきの節は形が似ることがある
            }
            assert_eq!(act(&r, verdict(&r)), Act::Read, "{r:?}");
            n += 1;
            assert_eq!(r.seg_worst, j, "{r:?}");
            let mut judge = Judge::default();
            let calls: Vec<Call> = (0..3).map(|_| judge.step(&r)).collect();
            assert!(calls.iter().all(|c| !c.hide), "{calls:?}");
            assert_eq!(calls.iter().map(|c| c.read).collect::<Vec<_>>(), [false, false, true], "{calls:?}");
        }
        assert!(n >= 3, "{n}");
    }

    #[test]
    fn a_wobbling_offset_near_half_a_pixel_does_not_flip_moved_and_same() {
        let (wm, s) = scene(4);
        let mut judge = Judge::default();
        let mut flips = 0;
        let mut last = None;
        for f in 0..20 {
            let tx = if f % 2 == 0 { 0.45 } else { 0.58 };
            let r = look(&comp(&warp(&wm, W, H, 1.0, 0.0, tx, 0.0), 40.0, 220.0, 1.0), &s, 4);
            let v = judge.step(&r).verdict;
            flips += usize::from(last.is_some_and(|l| l != v));
            last = Some(v);
        }
        assert!(flips <= 1, "{flips}");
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
                track.hist.push(Sample {
                    t: i as f32 / 30.0,
                    tx: 0.0,
                    ty: y,
                    spread: 0.0,
                    scale: 1.0,
                    rot: 0.0,
                    c: 1.0,
                });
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

    /// 明るさ v の灰色を BGRA に（明るさに直すと v に戻る）。
    fn bgra_of(px: &[u8]) -> Vec<u8> {
        px.iter().flat_map(|&v| [v, v, v, 255]).collect()
    }

    #[test]
    fn checking_the_captured_frame_reads_only_the_window_and_gives_the_same_answer() {
        let (wm, s) = scene(2);
        for (sc, tx, ty) in [(1.0f32, 0.0f32, 0.0f32), (1.0, 2.6, -1.3), (1.12, 0.0, 0.0)] {
            let px = comp(&warp(&wm, W, H, sc, 0.0, tx, ty), 40.0, 220.0, 1.0);
            let b = bgra_of(&px);
            for m in [4usize, 8] {
                let a = check(&Gray { w: W, h: H, px: &px }, &s, m, (1, 0)).expect("gray");
                let c = check_bgra(&Bgra { w: W, h: H, px: &b }, &s, m, (1, 0)).expect("bgra");
                assert_eq!(format!("{a:?}"), format!("{c:?}"));
            }
        }
        // 打つのも同じ
        let px = comp(&wm, 40.0, 220.0, 1.0);
        let b = bgra_of(&px);
        let p = plant_bgra(&Bgra { w: W, h: H, px: &b }, (20, 6, W as i32 - 20, H as i32 - 6)).expect("plant");
        assert_eq!((p.x0, p.y0, p.nc, p.nr, p.segs.len()), (s.x0, s.y0, s.nc, s.nr, s.segs.len()));
    }

    #[test]
    fn pixels_outside_the_read_rectangle_do_not_change_the_answer() {
        let (wm, s) = scene(3);
        let px = comp(&wm, 40.0, 220.0, 1.0);
        let r0 = format!("{:?}", look(&px, &s, 4));
        let (x0, y0, x1, y1) = s.reads(4, (0, 0), W, H);
        let mut out = px.clone();
        for y in 0..H {
            for x in 0..W {
                if !(x0..x1).contains(&x) || !(y0..y1).contains(&y) {
                    out[y * W + x] = 255 - out[y * W + x];
                }
            }
        }
        assert_eq!(format!("{:?}", look(&out, &s, 4)), r0);
    }

    #[test]
    fn equal_peaks_go_to_the_predicted_position() {
        // 2 px ごとに繰り返す並び: ずれ −2・0・+2 が同じだけ合う。見込みの位置（ずれ 0）を選ぶ
        let re: Vec<f32> = (0..8).map(|i| (i % 2) as f32).collect();
        let cur: Vec<f32> = (0..12).map(|i| (i % 2) as f32).collect();
        let p = ncc_shift(&Sig::of(&re), &cur, 2, false);
        assert_eq!((p.k, p.at), (0, 0.0), "{p:?}");
        assert!(p.best > 0.999 && p.second > 0.999, "{p:?}");
        // 少しでも高い山があれば、そちら
        let mut cur2 = cur.clone();
        cur2[0] = 0.02;
        let p = ncc_shift(&Sig::of(&re), &cur2, 2, false);
        assert_ne!(p.k, -2, "{p:?}");
    }

    /// 文の並んだ頁（BGRA）: 行の間隔 `pitch`、行ごとに長さと字の並びが違う。高さ `h` の頁の `top` 行目からを切り出す。
    fn text_page(w: usize, h: usize, pitch: usize, top: i32, seed: u64) -> Vec<u8> {
        let total = 4 * h;
        let mut r = seed;
        let mut rnd = |n: u64| {
            r = r.wrapping_mul(6364136223846793005).wrapping_add(1442695040888963407);
            ((r >> 33) % n) as usize
        };
        let mut ink = vec![false; w * total];
        for line in 0..total / pitch {
            let len = 60 + rnd((w - 100) as u64);
            let mut x = 20;
            while x < 20 + len {
                let gw = 3 + rnd(7);
                let gh = 6 + rnd(6);
                let gy = line * pitch + 4 + rnd(3);
                for y in gy..(gy + gh).min(total) {
                    for xx in x..(x + gw).min(w) {
                        ink[y * w + xx] = true;
                    }
                }
                x += gw + 2 + rnd(6);
            }
        }
        let mut px = vec![0u8; w * h * 4];
        for y in 0..h {
            let sy = (y as i32 + top).rem_euclid(total as i32) as usize;
            for x in 0..w {
                let v = if ink[sy * w + x] { 230 } else { 30 };
                px[(y * w + x) * 4..(y * w + x) * 4 + 4].copy_from_slice(&[v, v, v, 255]);
            }
        }
        px
    }

    #[test]
    fn strips_find_how_far_the_content_scrolled() {
        // 行の間隔（24 px）の倍のずれも、取り違えずに見つける
        let (w, h) = (640usize, 480usize);
        let rect = (0, 60, w, 420);
        for seed in 1..4 {
            let base = text_page(w, h, 24, 100, seed);
            let prev = Strips::of(&Bgra { w, h, px: &base }, rect).expect("strips");
            for d in [0i32, 7, 24, 31, 48, 60, 96, -45, -72, 150] {
                // 中身が下へ d px = 頁の上から d 行前を見る
                let now = text_page(w, h, 24, 100 - d, seed);
                let cur = prev.again(&Bgra { w, h, px: &now }).expect("again");
                let got = cur.shift_from(&prev, &[]);
                assert!(!got.is_empty(), "seed {seed} d {d}");
                assert_eq!(got[0].0, d, "seed {seed} d {d} {got:?}");
                assert!(got[0].1 > 0.95, "seed {seed} d {d} {got:?}");
                // 見込みが合っていれば、それだけ
                assert_eq!(cur.shift_from(&prev, &[d]).len(), 1, "seed {seed} d {d}");
            }
        }
    }

    /// 開発用: KASANE_STRIP_FRAMES=<フォルダ> の続いた 2 コマで、地図の各段の時間を出す
    #[test]
    #[ignore]
    fn strip_timing_on_frames() {
        let Some(dir) = std::env::var_os("KASANE_STRIP_FRAMES") else { return };
        let dir = std::path::PathBuf::from(dir);
        let load = |n: usize| crate::stake_bench::read_frame(&dir.join(format!("frame_{n:04}.bmp"))).expect("frame");
        let (a, w, h) = load(10);
        let (b, _, _) = load(11);
        let rect = (105usize, 94usize, 1884usize.min(w), 1130usize.min(h));
        let t = std::time::Instant::now();
        let mut prev = None;
        let mut cur = None;
        for _ in 0..50 {
            prev = Strips::of(&Bgra { w, h, px: &a }, rect);
            cur = prev.as_ref().unwrap().again(&Bgra { w, h, px: &b });
        }
        let (prev, cur) = (prev.unwrap(), cur.unwrap());
        eprintln!("profiles x2: {:.0} us", t.elapsed().as_secs_f64() * 1e6 / 50.0);
        let last = vec![1; cur.len()];
        let t = std::time::Instant::now();
        let mut near = Vec::new();
        for _ in 0..50 {
            near = cur.steps_near(&prev, &last);
        }
        eprintln!("near: {:.0} us {near:?}", t.elapsed().as_secs_f64() * 1e6 / 50.0);
        let all: Vec<usize> = (0..cur.len()).collect();
        let t = std::time::Instant::now();
        let mut far = Vec::new();
        for _ in 0..10 {
            far = cur.steps_far(&prev, &all);
        }
        eprintln!("far all: {:.0} us {far:?}", t.elapsed().as_secs_f64() * 1e6 / 10.0);
    }

    #[test]
    fn strips_tell_a_scrolling_column_from_a_still_one() {
        // 左の列（x < 320）だけが流れ、右の列は止まっている: 左の帯は流れ、右の帯は 0
        let (w, h) = (640usize, 480usize);
        let rect = (0, 60, w, 420);
        for seed in 1..4 {
            let base = text_page(w, h, 24, 100, seed);
            let prev = Strips::of(&Bgra { w, h, px: &base }, rect).expect("strips");
            for d in [-30i32, 45, 90] {
                let moved = text_page(w, h, 24, 100 - d, seed);
                let mut now = base.clone();
                for y in 0..h {
                    let a = y * w * 4;
                    now[a..a + 320 * 4].copy_from_slice(&moved[a..a + 320 * 4]);
                }
                let cur = prev.again(&Bgra { w, h, px: &now }).expect("again");
                let steps = cur.steps_from(&prev, &vec![0; cur.len()]);
                for (i, st) in steps.iter().enumerate() {
                    let x = cur.centre(i);
                    // 列の境の両隣は、両方の列をまとめて見るので数えない
                    if (x - 320).abs() < 80 {
                        continue;
                    }
                    let want = if x < 320 { d } else { 0 };
                    let Some((got, sc)) = st else { continue };
                    assert_eq!(*got, want, "seed {seed} d {d} strip {i} x {x} {st:?}");
                    assert!(*sc > 0.9, "seed {seed} d {d} strip {i} {st:?}");
                }
                assert!(steps.iter().filter(|s| s.is_some()).count() >= cur.len() / 2, "{steps:?}");
            }
        }
    }
}
