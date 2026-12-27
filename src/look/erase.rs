//! Erase the original text of one block: background model, text mask, fill. Pure CPU, f32 RGB.
//!
//! Region = text box + pad (>= 0.6 em; a ring closer than ~0.5 em gets contaminated by the glyphs).
//! Mask = (residual to a ring-initialised robust plane) ∪ (colours far more frequent inside the box than in
//! the band around it), cleaned of specks, dilated (1 px for smooth fills, 3 px before neural inpainting).
#![allow(dead_code)]
#![allow(clippy::needless_range_loop)] // 画素の処理は添字で書く方が読みやすい

#[derive(Clone)]
pub struct Rgb {
    pub w: usize,
    pub h: usize,
    pub px: Vec<[f32; 3]>, // B, G, R
}

impl Rgb {
    pub fn from_bgra(w: usize, h: usize, bgra: &[u8]) -> Self {
        Rgb { w, h, px: bgra.chunks(4).map(|p| [p[0] as f32, p[1] as f32, p[2] as f32]).collect() }
    }
    pub fn to_bgra(&self) -> Vec<u8> {
        self.px
            .iter()
            .flat_map(|p| {
                [
                    p[0].round().clamp(0.0, 255.0) as u8,
                    p[1].round().clamp(0.0, 255.0) as u8,
                    p[2].round().clamp(0.0, 255.0) as u8,
                    255,
                ]
            })
            .collect()
    }
    #[inline]
    pub fn at(&self, x: usize, y: usize) -> [f32; 3] {
        self.px[y * self.w + x]
    }
}

#[derive(Clone, Copy, Debug, PartialEq)]
pub enum BgClass {
    /// flat colour or linear gradient: plane is exact
    Flat,
    /// smooth photo / soft shapes: push-pull (membrane-like) interpolation
    Smooth,
    /// stationary grain (noise, fabric, grass seen from afar): push-pull + matched grain
    Grain,
    /// structured texture (foliage, busy art): neural inpainting (async) or a chip
    Structured,
}

pub struct Erased {
    pub out: Rgb,
    pub mask: Vec<u8>,
    pub class: BgClass,
    pub sigma: f32,
    pub plane: [[f32; 3]; 3], // per channel: c0 + c1*x + c2*y (x,y in px)
    pub grain: f32,           // grain std of the band around the text (added back for BgClass::Grain)
    /// 字の色から拾った字の画素（地が平らでなく、面からの外れでは字を拾えないときだけ）
    pub colour: Option<Vec<u8>>,
}

/// Weighted least-squares plane per channel.
fn fit_plane(img: &Rgb, w: &[f32]) -> [[f32; 3]; 3] {
    let mut ata = [[0f64; 3]; 3];
    let mut atb = [[0f64; 3]; 3];
    for y in 0..img.h {
        for x in 0..img.w {
            let wt = w[y * img.w + x] as f64;
            if wt <= 0.0 {
                continue;
            }
            let a = [1.0, x as f64, y as f64];
            let p = img.at(x, y);
            for i in 0..3 {
                for j in 0..3 {
                    ata[i][j] += wt * a[i] * a[j];
                }
                for c in 0..3 {
                    atb[c][i] += wt * a[i] * p[c] as f64;
                }
            }
        }
    }
    let mut out = [[0f32; 3]; 3];
    for c in 0..3 {
        if let Some(s) = solve3(ata, atb[c]) {
            out[c] = [s[0] as f32, s[1] as f32, s[2] as f32];
        }
    }
    out
}

fn solve3(m: [[f64; 3]; 3], b: [f64; 3]) -> Option<[f64; 3]> {
    let det = |m: &[[f64; 3]; 3]| {
        m[0][0] * (m[1][1] * m[2][2] - m[1][2] * m[2][1]) - m[0][1] * (m[1][0] * m[2][2] - m[1][2] * m[2][0])
            + m[0][2] * (m[1][0] * m[2][1] - m[1][1] * m[2][0])
    };
    let d = det(&m);
    if d.abs() < 1e-9 {
        // degenerate (e.g. one row): constant fit
        return if m[0][0] > 0.0 { Some([b[0] / m[0][0], 0.0, 0.0]) } else { None };
    }
    let mut r = [0f64; 3];
    for k in 0..3 {
        let mut mk = m;
        for i in 0..3 {
            mk[i][k] = b[i];
        }
        r[k] = det(&mk) / d;
    }
    Some(r)
}

#[inline]
fn plane_at(p: &[[f32; 3]; 3], x: usize, y: usize) -> [f32; 3] {
    let (x, y) = (x as f32, y as f32);
    [p[0][0] + p[0][1] * x + p[0][2] * y, p[1][0] + p[1][1] * x + p[1][2] * y, p[2][0] + p[2][1] * x + p[2][2] * y]
}

#[inline]
fn dist(a: [f32; 3], b: [f32; 3]) -> f32 {
    ((a[0] - b[0]).powi(2) + (a[1] - b[1]).powi(2) + (a[2] - b[2]).powi(2)).sqrt()
}

fn median(v: &mut [f32]) -> f32 {
    if v.is_empty() {
        return 0.0;
    }
    let k = v.len() / 2;
    v.select_nth_unstable_by(k, |a, b| a.partial_cmp(b).unwrap());
    v[k]
}

/// Inner box (x0,y0,x1,y1) in region coordinates.
pub type Bx = (usize, usize, usize, usize);

pub fn residual_mask(img: &Rgb, inner: Bx) -> (Vec<u8>, [[f32; 3]; 3], f32, Vec<f32>) {
    residual_mask_lines(img, inner, &[inner])
}

/// `residual_mask` に、行の箱 `lines`（範囲の座標）を渡す形。地は、行の真ん中の帯で字のすぐ左右に見えている色
/// （`text_face`）の画素から当てはめる。分からなければ、範囲の縁から当てはめる（前の作り）。縁が別の面に乗っていても
/// （一覧の帯の外の紙・選んだ行の外・ボタンの外）、字の乗っている面が地になる。縁にかかる別の面は字に数えない。
/// 前は、帯より背の高い字の箱（2 行の項目・下に広げた箱）で、帯そのものや帯の外の紙を「字」に数え、字の大きさ・太さ・
/// 縁取りの見立てと、消したあとの色が狂っていた（docs/review-speed-quality-model-2026-11-12.md §8）。
pub fn residual_mask_lines(img: &Rgb, inner: Bx, lines: &[Bx]) -> (Vec<u8>, [[f32; 3]; 3], f32, Vec<f32>) {
    let (w, h) = (img.w, img.h);
    let k = 3usize;
    let ring: Vec<f32> = (0..w * h)
        .map(|i| {
            let (x, y) = (i % w, i / w);
            if x < k || y < k || x >= w - k || y >= h - k {
                1.0
            } else {
                0.0
            }
        })
        .collect();
    let mut pl = fit_plane(img, &ring);
    let mut res: Vec<f32> = (0..w * h).map(|i| dist(img.px[i], plane_at(&pl, i % w, i / w))).collect();
    let mut rr: Vec<f32> = (0..w * h).filter(|&i| ring[i] > 0.0).map(|i| res[i]).collect();
    let mut sigma = (1.4826 * median(&mut rr)).max(1.0);
    let mut thr_bg = (3.0 * sigma).max(12.0);
    // 字のすぐ左右に見えている色が分かれば、それを地にする（縁が別の面に乗っていても、2 つの面にまたがっていても、
    // 字の乗っている面で当てはまる）。分からなければ（模様・写真の上）、縁から当てはめた面のまま
    if let Some(face) = text_face(img, lines) {
        let near: Vec<f32> = img.px.iter().map(|p| if dist(*p, face) < FACE_NEAR { 1.0 } else { 0.0 }).collect();
        pl = fit_plane(img, &near);
        res = (0..w * h).map(|i| dist(img.px[i], plane_at(&pl, i % w, i / w))).collect();
        let mut rr: Vec<f32> = (0..w * h).filter(|&i| near[i] > 0.0).map(|i| res[i]).collect();
        sigma = (1.4826 * median(&mut rr)).max(1.0);
        thr_bg = (3.0 * sigma).max(12.0);
    }
    let wbg: Vec<f32> = res.iter().map(|&r| if r < thr_bg { 1.0 } else { 0.0 }).collect();
    pl = fit_plane(img, &wbg);
    for i in 0..w * h {
        res[i] = dist(img.px[i], plane_at(&pl, i % w, i / w));
    }
    let thr = (3.0 * sigma).max(10.0);
    // 範囲の縁にかかっている、地ではない平らな面（帯の外の紙が字の箱の上下に入っている・隣の面）は字ではない:
    // 縁の画素から、同じ色（`FACE_NEAR` 以内）でつながっている所の残差を 0 にする（あとで縁の近くのしきい値を
    // 下げるときにも拾わない）。字は箱の中にあって縁には届かず、届いても、つながるのは同じ色の所だけ
    for i in flat_from_border(img, &res, thr) {
        res[i] = 0.0;
    }
    let (x0, y0, x1, y1) = inner;
    let (gx0, gy0, gx1, gy1) = (x0.saturating_sub(2), y0.saturating_sub(2), (x1 + 2).min(w), (y1 + 2).min(h));
    let m: Vec<u8> = (0..w * h)
        .map(|i| {
            let (x, y) = (i % w, i / w);
            (x >= gx0 && x < gx1 && y >= gy0 && y < gy1 && res[i] > thr) as u8
        })
        .collect();
    (m, pl, sigma, res)
}

/// 地とみなす色の近さ（`text_face` で選んだ色からの距離）
const FACE_NEAR: f32 = 16.0;

/// 色の並びの中で、いちばん多い色（その近く `FACE_NEAR` の平均）と、その色の近くにある割合。
fn dominant(px: &[[f32; 3]]) -> Option<([f32; 3], f32)> {
    const B: usize = 16;
    if px.len() < 8 {
        return None;
    }
    let bin = |p: [f32; 3]| {
        let q = |v: f32| ((v.max(0.0) / 256.0 * B as f32) as usize).min(B - 1);
        (q(p[0]) * B + q(p[1])) * B + q(p[2])
    };
    let mut hist = vec![0u32; B * B * B];
    px.iter().for_each(|p| hist[bin(*p)] += 1);
    let top = (0..hist.len()).max_by_key(|&i| hist[i])?;
    let mean = |pick: &dyn Fn(&[f32; 3]) -> bool| {
        let (mut s, mut n) = ([0f32; 3], 0f32);
        for p in px.iter().filter(|p| pick(p)) {
            (0..3).for_each(|i| s[i] += p[i]);
            n += 1.0;
        }
        (n > 0.0).then(|| (s.map(|v| v / n), n))
    };
    // いちばん多い升の平均から始めて、近くの画素の平均に 2 回寄せる（升の境目で色が割れていても拾う）
    let (mut c, _) = mean(&|p| bin(*p) == top)?;
    let mut share = 0.0;
    for _ in 0..2 {
        let (m, n) = mean(&|p| dist(*p, c) < FACE_NEAR)?;
        (c, share) = (m, n / px.len() as f32);
    }
    Some((c, share))
}

/// 字の乗っている面の色: 行の箱ごとに、行の高さの真ん中の半分の帯で、箱のすぐ左右（4 px）に見えている色のうち、
/// いちばん多い色。その色が、帯の中（字の間）にも 2 割以上見えているときだけ（左右が別の物のときは決めない）。
/// 左右が取れなければ、帯の中でいちばん多い色（6 割以上のとき）。
pub fn text_face(img: &Rgb, lines: &[Bx]) -> Option<[f32; 3]> {
    const SIDE: usize = 4;
    let (mut side, mut core) = (Vec::new(), Vec::new());
    for &(x0, y0, x1, y1) in lines {
        let (x0, x1, y0, y1) = (x0.min(img.w), x1.min(img.w), y0.min(img.h), y1.min(img.h));
        if x1 <= x0 + 2 || y1 <= y0 + 2 {
            continue;
        }
        let q = (y1 - y0) / 4;
        for y in y0 + q..(y1 - q).max(y0 + q + 1) {
            side.extend((x0.saturating_sub(SIDE)..x0).chain(x1..(x1 + SIDE).min(img.w)).map(|x| img.at(x, y)));
            core.extend((x0..x1).map(|x| img.at(x, y)));
        }
    }
    let near_share = |c: [f32; 3]| core.iter().filter(|p| dist(**p, c) < FACE_NEAR).count() as f32 / core.len().max(1) as f32;
    match dominant(&side) {
        Some((c, share)) if share >= 0.6 && near_share(c) >= 0.2 => Some(c),
        Some(_) => None,
        None => dominant(&core).filter(|&(_, share)| share >= 0.6).map(|(c, _)| c),
    }
}

/// 範囲の縁の画素のうち地でない物（残差が `thr` を超える）から、その画素と同じ色（`FACE_NEAR` 以内）で 4 近傍に
/// つながっている画素。細い物（縁の画素から 12 画素に満たない塊: 縁に届いた字の端・線）は入れない。
fn flat_from_border(img: &Rgb, res: &[f32], thr: f32) -> Vec<usize> {
    let (w, h) = (img.w, img.h);
    let mut seen = vec![false; w * h];
    let mut out = Vec::new();
    let border = (0..w).flat_map(|x| [x, (h - 1) * w + x]).chain((0..h).flat_map(|y| [y * w, y * w + w - 1]));
    for s0 in border {
        if seen[s0] || res[s0] <= thr {
            continue;
        }
        let seed = img.px[s0];
        let mut comp = vec![s0];
        let mut k = 0;
        seen[s0] = true;
        while k < comp.len() {
            let i = comp[k];
            k += 1;
            let (x, y) = (i % w, i / w);
            let mut go = |j: usize| {
                if !seen[j] && res[j] > thr && dist(img.px[j], seed) < FACE_NEAR {
                    seen[j] = true;
                    comp.push(j);
                }
            };
            if x > 0 {
                go(i - 1);
            }
            if x + 1 < w {
                go(i + 1);
            }
            if y > 0 {
                go(i - w);
            }
            if y + 1 < h {
                go(i + w);
            }
        }
        if comp.len() >= 12 {
            out.extend(comp);
        }
    }
    out
}

/// 地が平らでない所（絵・模様・半透明の帯の上）の字の画素: 行の箱の中で、字の色に近い画素。地を面で当てはめる
/// `residual_mask_lines` は、地が絵だと外れの大きさ（sigma）が大きくなり、字を 1 つも拾えないか、絵を字に数える。
/// 字は 1 つの色で、地よりはっきり明るいか暗い: 箱の中の明るさの 5%・50%・95% の点で、中央から遠い側を字の側とし、
/// その端の 1 割の画素の色の平均を字の色、箱の画素の色の中央値を地の色として、字の色からの距離が 2 色の距離の
/// 0.45 倍より近い画素を字にする。字の側と中央の差が 40 に満たない・字が箱の 3% に満たないか半分を超えるなら None。
pub fn text_colour_mask(img: &Rgb, lines: &[Bx]) -> Option<Vec<u8>> {
    text_colour_mask_with_edge(img, lines, 2)
}

fn text_colour_mask_with_edge(img: &Rgb, lines: &[Bx], horizontal: usize) -> Option<Vec<u8>> {
    let (w, h) = (img.w, img.h);
    let clip = |b: &Bx, pad: usize| (b.0.saturating_sub(pad).min(w), b.1.saturating_sub(pad).min(h), (b.2 + pad).min(w), (b.3 + pad).min(h));
    let luma = |p: [f32; 3]| 0.114 * p[0] + 0.587 * p[1] + 0.299 * p[2];
    let mut px: Vec<[f32; 3]> = Vec::new();
    for b in lines {
        let (x0, y0, x1, y1) = clip(b, 0);
        for y in y0..y1 {
            px.extend((x0..x1).map(|x| img.at(x, y)));
        }
    }
    if px.len() < 64 {
        return None;
    }
    let mut l: Vec<f32> = px.iter().map(|p| luma(*p)).collect();
    l.sort_by(f32::total_cmp);
    let at = |q: f32| l[((l.len() - 1) as f32 * q) as usize];
    let (lo, mid, hi) = (at(0.05), at(0.5), at(0.95));
    let mean = |pick: &dyn Fn(f32) -> bool| {
        let (mut s, mut n) = ([0f32; 3], 0f32);
        for p in px.iter().filter(|p| pick(luma(**p))) {
            (0..3).for_each(|k| s[k] += p[k]);
            n += 1.0;
        }
        s.map(|v| v / n.max(1.0))
    };
    let mut ground = [0f32; 3];
    for k in 0..3 {
        let mut c: Vec<f32> = px.iter().map(|p| p[k]).collect();
        ground[k] = median(&mut c);
    }
    // 字の側の色（明るい側なら上の 1 割、暗い側なら下の 1 割の平均）
    let side = |bright: bool| {
        let edge = if bright { at(0.9) } else { at(0.1) };
        mean(&|v| if bright { v >= edge } else { v <= edge })
    };
    let mut bright = hi - mid >= mid - lo;
    // 明るい側も暗い側も中央から離れている（絵の上: 明るい物・暗い物がどちらもある）ときは、遠い方ではなく、行の
    // 箱のまわりに少ない色の側を字とする。字は箱の中にだけあり、地の絵は箱の外へも続く（動画の上の暗い字幕で、
    // 箱の中に多い明るい黄色の服を字とみなし、字でなく服を消していた。2026-12-16）
    if hi - mid >= 40.0 && mid - lo >= 40.0 {
        let pad = lines.iter().map(|b| b.3.saturating_sub(b.1)).max().unwrap_or(0) / 3;
        let pad = pad.max(4);
        let inside = |x: usize, y: usize| lines.iter().any(|b| (b.0..b.2).contains(&x) && (b.1..b.3).contains(&y));
        let mut ring: Vec<[f32; 3]> = Vec::new();
        for b in lines {
            let (x0, y0, x1, y1) = clip(b, pad);
            for y in y0..y1 {
                for x in x0..x1 {
                    if !inside(x, y) {
                        ring.push(img.at(x, y));
                    }
                }
            }
        }
        if ring.len() >= 64 {
            // 箱の中での割合 − まわりでの割合（字の色ほど大きい）
            let excess = |c: [f32; 3]| {
                let near = 0.45 * dist(c, ground);
                let share = |v: &[[f32; 3]]| v.iter().filter(|p| dist(**p, c) < near).count() as f32 / v.len() as f32;
                share(&px) - share(&ring)
            };
            let (b, d) = (excess(side(true)), excess(side(false)));
            if b != d {
                bright = b > d;
            }
        }
    }
    if (if bright { hi - mid } else { mid - lo }) < 40.0 {
        return None;
    }
    let fg = side(bright);
    let near = 0.45 * dist(fg, ground);
    let mut m = vec![0u8; w * h];
    let (mut area, mut ink) = (0usize, 0usize);
    for b in lines {
        let (_, y0, _, y1) = clip(b, 2);
        let (x0, _, x1, _) = clip(b, horizontal);
        for y in y0..y1 {
            for x in x0..x1 {
                area += 1;
                if m[y * w + x] == 0 && dist(img.at(x, y), fg) < near {
                    m[y * w + x] = 1;
                    ink += 1;
                }
            }
        }
    }
    (ink * 100 >= area * 3 && ink * 2 <= area).then_some(m)
}

/// Colours that are much more frequent inside the box than in the band around it.
pub fn colour_mask(img: &Rgb, inner: Bx) -> Vec<u8> {
    const B: usize = 12;
    let (w, h) = (img.w, img.h);
    let (x0, y0, x1, y1) = inner;
    let bin = |p: [f32; 3]| {
        let q = |v: f32| ((v / 256.0 * B as f32) as usize).min(B - 1);
        (q(p[0]) * B + q(p[1])) * B + q(p[2])
    };
    let mut hin = vec![0f32; B * B * B];
    let mut hout = vec![0f32; B * B * B];
    let mut idx = vec![0usize; w * h];
    let (mut nin, mut nout) = (0f32, 0f32);
    for y in 0..h {
        for x in 0..w {
            let b = bin(img.at(x, y));
            idx[y * w + x] = b;
            if x >= x0 && x < x1 && y >= y0 && y < y1 {
                hin[b] += 1.0;
                nin += 1.0;
            } else {
                hout[b] += 1.0;
                nout += 1.0;
            }
        }
    }
    // 3-tap smoothing along each colour axis
    let smooth = |h: &Vec<f32>| {
        let mut a = h.clone();
        for axis in 0..3 {
            let stride = [B * B, B, 1][axis];
            let src = a.clone();
            for i in 0..B * B * B {
                let c = (i / stride) % B;
                let mut s = src[i];
                let mut n = 1.0;
                if c > 0 {
                    s += src[i - stride];
                    n += 1.0;
                }
                if c + 1 < B {
                    s += src[i + stride];
                    n += 1.0;
                }
                a[i] = s / n;
            }
        }
        a
    };
    let (hin, hout) = (smooth(&hin), smooth(&hout));
    let lik: Vec<f32> = (0..B * B * B)
        .map(|i| {
            let a = hin[i] / nin.max(1.0);
            let b = hout[i] / nout.max(1.0);
            a / (a + 1.5 * b + 1e-6)
        })
        .collect();
    let mut m: Vec<u8> = (0..w * h)
        .map(|i| {
            let (x, y) = (i % w, i / w);
            (x >= x0 && x < x1 && y >= y0 && y < y1 && lik[idx[i]] > 0.85) as u8
        })
        .collect();
    remove_specks(&mut m, w, h, 4);
    m
}

/// `k` x `k` の四角の中の最小（`MAX` なら最大）。`back` なら画素より左・上の `k` 個、そうでなければ右・下の `k` 個を見る。
/// 2 倍ずつ重ねるので、`k` が大きくても軽い（1 画素 1 バイトの並びで、ベクトル化される）。端は、ある所だけを見る。
fn sweep<const MAX: bool>(a: &mut Vec<u8>, tmp: &mut Vec<u8>, w: usize, h: usize, k: usize, back: bool) {
    let pick = |x: u8, y: u8| if MAX { x.max(y) } else { x.min(y) };
    let mut step = |s: usize, len: usize| {
        for (src, dst) in a.chunks_exact(len).zip(tmp.chunks_exact_mut(len)) {
            if s >= len {
                dst.copy_from_slice(src);
            } else if back {
                dst[..s].copy_from_slice(&src[..s]);
                dst[s..].iter_mut().zip(&src[s..]).zip(src).for_each(|((d, &x), &y)| *d = pick(x, y));
            } else {
                dst[len - s..].copy_from_slice(&src[len - s..]);
                dst.iter_mut().zip(src).zip(&src[s..]).for_each(|((d, &x), &y)| *d = pick(x, y));
            }
        }
        std::mem::swap(a, tmp);
    };
    // 横は 1 行ずつ、縦は絵の全体を 1 本の並びとして `w` 個ずつずらす
    for (unit, len) in [(1, w), (w, w * h)] {
        let mut have = 1;
        while have < k {
            let s = have.min(k - have);
            step(s * unit, len);
            have += s;
        }
    }
}

/// 幅が `k` に満たない明るい物と暗い物を、まわりの地の色で置き換えた絵（字の線を除いた地の見立て）。`bright` なら
/// 明るい物を先に除く: 字の線の間の地は、そのまま残る（逆の順だと、字の間の地の方を細い物と見て字の色にする）。
fn without_thin(img: &Rgb, k: usize, bright: bool) -> Rgb {
    let (w, h) = (img.w, img.h);
    let mut out = Rgb { w, h, px: vec![[0.0; 3]; w * h] };
    let mut tmp = vec![0u8; w * h];
    for c in 0..3 {
        let mut a: Vec<u8> = img.px.iter().map(|p| p[c].round().clamp(0.0, 255.0) as u8).collect();
        for (n, max) in [!bright, bright, bright, !bright].into_iter().enumerate() {
            if max {
                sweep::<true>(&mut a, &mut tmp, w, h, k, n % 2 == 1);
            } else {
                sweep::<false>(&mut a, &mut tmp, w, h, k, n % 2 == 1);
            }
        }
        out.px.iter_mut().zip(&a).for_each(|(p, &v)| p[c] = f32::from(v));
    }
    out
}

/// 字の線を除いた地の見立てと、そこからの外れ。面（`fit_plane`）と違い、色の境目・ぼけた絵の上でも地に沿う。
pub struct LocalGround {
    ground: Rgb,
    /// 地の見立てからの外れ（字の線・縁取りで大きく、地では小さい）
    res: Vec<f32>,
    /// 字の外での外れの大きさ（模様の細かさ）
    sigma: f32,
    /// 字の線より太いとみなす幅（px）
    k: usize,
    /// 行の箱の外に見えている色の幅（`k` 列ごとに、左右 2 つ先までの、色ごとの最小と最大）
    around: Vec<[[f32; 3]; 2]>,
}

/// 字の線は、これより細いとみなす（px）。行の箱は字の高さの 1.4 倍ほどで、いちばん太い書体の縦線が大文字の高さの
/// 0.4 倍ほど。
fn stroke_limit(lines: &[Bx]) -> usize {
    let height = lines.iter().map(|b| b.3.saturating_sub(b.1)).max().unwrap_or(0);
    (height * 9 / 20).max(5)
}

/// マスク `m` のうち、字の線（幅の上限 `k`）にしては太い塊（ぎざぎざの縁の 3 px まで）。無ければ空。
fn thick_parts(m: &[u8], w: usize, h: usize, k: usize) -> Vec<u8> {
    let (mut a, mut tmp) = (m.to_vec(), vec![0u8; w * h]);
    // 小さな字は、にじみで線どうしがつながる: 6 px 四方までは塊とみなさない
    let k = (k * 3 / 5).max(6);
    sweep::<false>(&mut a, &mut tmp, w, h, k, false);
    // 端では窓が切れて、線でも残る: 窓が絵の中に収まる所だけ
    for (y, row) in a.chunks_exact_mut(w).enumerate() {
        let keep = if y + k <= h { w.saturating_sub(k - 1) } else { 0 };
        row[keep..].fill(0);
    }
    if a.iter().all(|&v| v == 0) {
        return Vec::new();
    }
    sweep::<true>(&mut a, &mut tmp, w, h, k + 6, true);
    // 左上へ 3 px ずらして、両側に同じだけ広げた形にする
    (0..w * h).map(|i| a[(i / w + 3).min(h - 1) * w + (i % w + 3).min(w - 1)]).collect()
}

/// 字の色（行の箱の中で、面からいちばん外れた画素の平均）と、それに近いとみなす幅（面の色との差の 0.35 倍）。
fn ink_colour(img: &Rgb, res: &[f32], pl: &[[f32; 3]; 3], lines: &[Bx]) -> Option<([f32; 3], f32)> {
    let w = img.w;
    let mut at: Vec<usize> = lines
        .iter()
        .flat_map(|&(x0, y0, x1, y1)| (y0..y1.min(img.h)).flat_map(move |y| y * w + x0.min(w)..y * w + x1.min(w)))
        .collect();
    let k = at.len() * 9 / 10;
    if k == 0 {
        return None;
    }
    at.select_nth_unstable_by(k, |&a, &b| res[a].total_cmp(&res[b]));
    let (mut c, mut far, n) = ([0.0f32; 3], 0.0, (at.len() - k) as f32);
    for &i in &at[k..] {
        (0..3).for_each(|ch| c[ch] += img.px[i][ch] / n);
        far += dist(img.px[i], plane_at(pl, i % w, i / w)) / n;
    }
    Some((c, 0.35 * far))
}

/// 字の芯（面からいちばん外れた画素）のすぐ外（2〜3 px）が、ほとんど面から外れているか。縁取り・光る字は、どの字のまわりも
/// 囲まれる。地の色の帯は、行の一部にだけかかる。
fn wrapped(res: &[f32], sigma: f32, w: usize, h: usize, lines: &[Bx]) -> bool {
    let low = (3.0 * sigma).max(8.0);
    let mut inside = Vec::new();
    for &(x0, y0, x1, y1) in lines {
        (y0..y1.min(h)).for_each(|y| inside.extend_from_slice(&res[y * w + x0.min(w)..y * w + x1.min(w)]));
    }
    if inside.is_empty() {
        return false;
    }
    let k = inside.len() * 24 / 25;
    let top = *inside.select_nth_unstable_by(k, f32::total_cmp).1;
    if top < 4.0 * low {
        return false;
    }
    let mut core = vec![0u8; w * h];
    for &(x0, y0, x1, y1) in lines {
        for i in (y0..y1.min(h)).flat_map(|y| y * w + x0.min(w)..y * w + x1.min(w)) {
            core[i] = u8::from(res[i] > 0.6 * top);
        }
    }
    let (near, wide) = (widen(&core, w, h, 1), widen(&core, w, h, 3));
    let (mut n, mut off) = (0usize, 0usize);
    for i in (0..w * h).filter(|&i| wide[i] != 0 && near[i] == 0) {
        (n, off) = (n + 1, off + usize::from(res[i] > low));
    }
    off * 100 >= n * 85
}

/// 行の箱 `lines` の字が、地より明るいか暗いかを決めて、地を見立てる。明るい物を除いた絵と暗い物を除いた絵のうち、
/// 箱の中と、箱のすぐ上下の色が近い方が地（字は箱の中にだけある）。どちらとも言えなければ None。
pub fn local_ground(img: &Rgb, lines: &[Bx]) -> Option<LocalGround> {
    let k = stroke_limit(lines);
    // 行の箱のまわりだけを見る（字はそこにしか無い。広い絵で時間を使わない）
    let (left, right) = (lines.iter().map(|b| b.0).min()?, lines.iter().map(|b| b.2).max()?);
    let (top, bottom) = (lines.iter().map(|b| b.1).min()?, lines.iter().map(|b| b.3).max()?);
    let (wx, wy) = (left.saturating_sub(2 * k), top.saturating_sub(2 * k));
    let (w, h) = ((right + 2 * k).min(img.w).checked_sub(wx)?, (bottom + 2 * k).min(img.h).checked_sub(wy)?);
    if w < 2 * k || h < k + 4 {
        return None;
    }
    let full = img;
    let img = &Rgb { w, h, px: (wy..wy + h).flat_map(|y| &full.px[y * full.w + wx..][..w]).copied().collect() };
    let mut boxed = vec![false; w * h];
    for &(x0, y0, x1, y1) in lines {
        let (x0, x1) = ((x0 - wx).min(w), (x1 - wx).min(w));
        (y0 - wy..(y1 - wy).min(h)).for_each(|y| boxed[y * w + x0..y * w + x1].fill(true));
    }
    let (left, right) = (left - wx, (right - wx).min(w));
    // 列の束ごとに、箱の中の平均と箱の外の平均の差（場所によって色の違う地でも比べられる）。箱の外の全部との差と、
    // 上と下のうち近い方との差の 2 つ
    let last = (0..h).rev().find(|&y| boxed[y * w..(y + 1) * w].contains(&true))?;
    let gap = |g: &Rgb| {
        let (mut sum, mut n) = ([0.0f32; 2], 0u32);
        for from in (left..right).step_by(k) {
            // 箱の中・箱の下・箱の上（と行の間）
            let mut part = [([0f32; 3], 0f32); 3];
            for y in 0..h {
                for x in from..(from + k).min(right) {
                    let m = &mut part[if boxed[y * w + x] { 0 } else { 1 + usize::from(y < last) }];
                    (0..3).for_each(|c| m.0[c] += g.at(x, y)[c]);
                    m.1 += 1.0;
                }
            }
            let mean = |m: ([f32; 3], f32)| (m.1 >= 8.0).then(|| m.0.map(|v| v / m.1));
            let [inside, below, above] = part;
            let around = ([0, 1, 2].map(|c| below.0[c] + above.0[c]), below.1 + above.1);
            if let (Some(inside), Some(around)) = (mean(inside), mean(around)) {
                let near = [below, above].into_iter().filter_map(mean).map(|m| dist(inside, m)).reduce(f32::min);
                let all = dist(inside, around);
                (sum[0], sum[1], n) = (sum[0] + all, sum[1] + near.unwrap_or(all), n + 1);
            }
        }
        (n > 0).then(|| sum.map(|v| v / n as f32))
    };
    let sides = [true, false].map(|bright| without_thin(img, k, bright));
    let (a, b) = (gap(&sides[0])?, gap(&sides[1])?);
    // 近い方で先に決める: 箱のすぐ下に色の違う帯があると、全部との差では、帯の色を字の下の地と取り違える（黒い帯の上の
    // 白い札で、札の方を「明るい字」とみなし、消した所に帯の黒がにじんだ）。それで決まらなければ、全部との差
    let clear = |i: usize| (a[i] - b[i]).abs() >= (0.2 * a[i].max(b[i])).max(2.0);
    let by = [1, 0].into_iter().find(|&i| clear(i))?;
    let (a, b) = (a[by], b[by]);
    let [bright, dark] = sides;
    let ground = if b < a { dark } else { bright };
    let columns = full.w.div_ceil(k);
    let mut around = vec![[[f32::MAX; 3], [f32::MIN; 3]]; columns];
    for i in (0..w * h).filter(|&i| !boxed[i]) {
        let at = (i % w + wx) / k;
        for span in &mut around[at.saturating_sub(2)..(at + 3).min(columns)] {
            (0..3).for_each(|c| (span[0][c], span[1][c]) = (span[0][c].min(img.px[i][c]), span[1][c].max(img.px[i][c])));
        }
    }
    let near: Vec<f32> = img.px.iter().zip(&ground.px).map(|(p, g)| dist(*p, *g)).collect();
    let mut out: Vec<f32> = (0..w * h).filter(|&i| !boxed[i]).map(|i| near[i]).collect();
    // 見た範囲の外は、絵がそのまま地
    let (mut whole, mut res) = (full.clone(), vec![0.0; full.px.len()]);
    for y in 0..h {
        let at = (y + wy) * full.w + wx;
        whole.px[at..at + w].copy_from_slice(&ground.px[y * w..(y + 1) * w]);
        res[at..at + w].copy_from_slice(&near[y * w..(y + 1) * w]);
    }
    Some(LocalGround { sigma: 1.4826 * median(&mut out), res, k, around, ground: whole })
}

/// 字のマスクの塊のうち、地に見える所がこの分の 1 に満たなければ、塊は丸ごと字とみなす。
const MINOR: usize = 3;

impl LocalGround {
    /// `m`（字のマスク）のうち、字ではなく地の画素: 字の線より太い塊の中にあり、地の見立てと同じ色で、その色が行の箱の
    /// 外にも見えている所（太い字の縁取りがつながった塊は、箱の外に無い色なので字のまま）。`ink` は字の色: 地の見立てが
    /// 字の色に近い所は、極太の字の線の幅の広い所なので、字のまま。
    pub fn ground_in(&self, img: &Rgb, m: &[u8], ink: Option<([f32; 3], f32)>, thin: bool) -> Vec<bool> {
        let (w, h) = (img.w, img.h);
        let thick = thick_parts(m, w, h, self.k);
        let low = (3.0 * self.sigma).max(8.0);
        let outside = |i: usize| {
            let [lo, hi] = self.around[i % w / self.k];
            (0..3).all(|c| self.ground.px[i][c] >= lo[c] - 12.0 && self.ground.px[i][c] <= hi[c] + 12.0)
        };
        // ごくなめらかな地なら、色の境目に沿った細い線も外せる（`thin`。字のまわりが面に乗っているときは、字のにじみ）
        let line = thin && self.sigma < 3.0;
        let paper = |i: usize| ink.is_none_or(|(c, reach)| dist(self.ground.px[i], c) > reach);
        let mut out: Vec<bool> =
            (0..thick.len()).map(|i| m[i] != 0 && self.res[i] < low && paper(i) && (line || thick[i] != 0) && outside(i)).collect();
        // 塊のうち、わずかな所だけが地に見えるのは、字のにじみ: 帯や下地なら、塊の多くが地
        if out.contains(&true) {
            each_piece(m, w, h, |piece| {
                if piece.iter().filter(|&&i| out[i]).count() * MINOR < piece.len() {
                    piece.iter().for_each(|&i| out[i] = false);
                } else if !thin {
                    // 平らな地に置いた、行の高さの 3 倍も無い印（アイコン・2 文字ほどの強調の色）は、欠けて残るより、行と
                    // 一緒に消す
                    let (l, r) = piece.iter().fold((w, 0), |(l, r), &i| (l.min(i % w), r.max(i % w)));
                    if r - l < self.k * 6 {
                        piece.iter().for_each(|&i| out[i] = false);
                    }
                }
            });
        }
        out
    }
}

impl LocalGround {
    /// なめらかな地か（細かい模様・粒の地では、模様も地の見立てから外れるので、画素ごとの外れを当てにしない）
    fn smooth(&self) -> bool {
        self.sigma < 6.0
    }

    /// 字のマスク `m` のまわりを囲む縁取り・影を足す。2 px ずつ外を見て、その 8 割以上が地の見立てから外れていれば
    /// 縁取りとみなす（字にたまたま接した地の模様は、字のまわりの一部だけにある）。
    fn add_outline(&self, m: &mut [u8], w: usize, h: usize) {
        let low = (3.0 * self.sigma).max(8.0);
        for _ in 0..(self.k / 5).clamp(1, 5) {
            let wide = dilate(m, w, h, 2);
            let ring: Vec<usize> = (0..w * h).filter(|&i| wide[i] != 0 && m[i] == 0).collect();
            let off: Vec<usize> = ring.iter().copied().filter(|&i| self.res[i] > low).collect();
            if off.len() * 10 < ring.len() * 8 {
                return;
            }
            off.into_iter().for_each(|i| m[i] = 1);
        }
    }
}

/// Remove 8-connected components smaller than `min` px.
pub fn remove_specks(m: &mut [u8], w: usize, h: usize, min: usize) {
    let mut seen = vec![false; w * h];
    let mut stack = Vec::new();
    let mut comp = Vec::new();
    for s in 0..w * h {
        if m[s] == 0 || seen[s] {
            continue;
        }
        comp.clear();
        stack.push(s);
        seen[s] = true;
        while let Some(i) = stack.pop() {
            comp.push(i);
            let (x, y) = ((i % w) as i64, (i / w) as i64);
            for dy in -1..=1 {
                for dx in -1..=1 {
                    let (nx, ny) = (x + dx, y + dy);
                    if nx < 0 || ny < 0 || nx >= w as i64 || ny >= h as i64 {
                        continue;
                    }
                    let j = ny as usize * w + nx as usize;
                    if m[j] != 0 && !seen[j] {
                        seen[j] = true;
                        stack.push(j);
                    }
                }
            }
        }
        if comp.len() < min {
            for &i in &comp {
                m[i] = 0;
            }
        }
    }
}

/// Disk dilation with radius r (separable square for r=1, disk otherwise).
pub fn dilate(m: &[u8], w: usize, h: usize, r: usize) -> Vec<u8> {
    if r == 0 {
        return m.to_vec();
    }
    // 円の各段は途切れない横の並び: 縦に `dy` 離れた段の、左右への広がり
    let reach: Vec<usize> = (0..=r).map(|dy| (0..=r).rev().find(|dx| dx * dx + dy * dy <= r * r + r).unwrap_or(0)).collect();
    let mut out = vec![0u8; w * h];
    for y in 0..h {
        let row = &m[y * w..(y + 1) * w];
        let mut x = 0;
        while let Some(from) = (x..w).find(|&x| row[x] != 0) {
            let to = (from..w).find(|&x| row[x] == 0).unwrap_or(w);
            for v in y.saturating_sub(r)..(y + r + 1).min(h) {
                let reach = reach[v.abs_diff(y)];
                out[v * w + from.saturating_sub(reach)..v * w + (to + reach).min(w)].fill(1);
            }
            x = to;
        }
    }
    out
}

/// Push-pull hole filling: average down a pyramid with weights, then fill holes coarse-to-fine.
pub fn push_pull(img: &Rgb, hole: &[u8]) -> Rgb {
    struct Lv {
        w: usize,
        h: usize,
        c: Vec<[f32; 3]>,
        a: Vec<f32>,
    }
    let mut lv = vec![Lv {
        w: img.w,
        h: img.h,
        c: img.px.iter().zip(hole).map(|(p, &m)| if m == 0 { *p } else { [0.0; 3] }).collect(),
        a: hole.iter().map(|&m| if m == 0 { 1.0 } else { 0.0 }).collect(),
    }];
    while lv.last().unwrap().w > 1 || lv.last().unwrap().h > 1 {
        let l = lv.last().unwrap();
        let (w2, h2) = (l.w.div_ceil(2), l.h.div_ceil(2));
        let mut c = vec![[0f32; 3]; w2 * h2];
        let mut a = vec![0f32; w2 * h2];
        for y in 0..h2 {
            for x in 0..w2 {
                let mut s = [0f32; 3];
                let mut sa = 0f32;
                for (dx, dy) in [(0, 0), (1, 0), (0, 1), (1, 1)] {
                    let (xx, yy) = ((2 * x + dx).min(l.w - 1), (2 * y + dy).min(l.h - 1));
                    let i = yy * l.w + xx;
                    let wa = l.a[i];
                    sa += wa;
                    for k in 0..3 {
                        s[k] += l.c[i][k] * wa;
                    }
                }
                let i = y * w2 + x;
                if sa > 0.0 {
                    c[i] = [s[0] / sa, s[1] / sa, s[2] / sa];
                }
                a[i] = (sa / 4.0 * 2.0).min(1.0); // a pixel counts as known once half its children are
            }
        }
        lv.push(Lv { w: w2, h: h2, c, a });
    }
    // pull: blend the upsampled coarse level where the fine level is unknown
    for k in (0..lv.len() - 1).rev() {
        let (lo, hi) = lv.split_at_mut(k + 1);
        let fine = &mut lo[k];
        let coarse = &hi[0];
        for y in 0..fine.h {
            for x in 0..fine.w {
                // bilinear sample of the coarse level
                let fx = ((x as f32 + 0.5) / 2.0 - 0.5).max(0.0);
                let fy = ((y as f32 + 0.5) / 2.0 - 0.5).max(0.0);
                let (x0, y0) = (fx as usize, fy as usize);
                let (x1, y1) = ((x0 + 1).min(coarse.w - 1), (y0 + 1).min(coarse.h - 1));
                let (tx, ty) = (fx - x0 as f32, fy - y0 as f32);
                let g = |xx: usize, yy: usize| coarse.c[yy * coarse.w + xx];
                let mut up = [0f32; 3];
                for c in 0..3 {
                    up[c] = g(x0, y0)[c] * (1.0 - tx) * (1.0 - ty)
                        + g(x1, y0)[c] * tx * (1.0 - ty)
                        + g(x0, y1)[c] * (1.0 - tx) * ty
                        + g(x1, y1)[c] * tx * ty;
                }
                let i = y * fine.w + x;
                let a = fine.a[i].min(1.0);
                for c in 0..3 {
                    fine.c[i][c] = fine.c[i][c] * a + up[c] * (1.0 - a);
                }
            }
        }
    }
    let mut out = img.clone();
    for i in 0..img.w * img.h {
        if hole[i] != 0 {
            out.px[i] = lv[0].c[i];
        }
    }
    out
}

/// Small deterministic RNG (xorshift) -> approx. N(0,1) via sum of 4 uniforms.
struct Rng(u32);
impl Rng {
    fn u(&mut self) -> f32 {
        self.0 ^= self.0 << 13;
        self.0 ^= self.0 >> 17;
        self.0 ^= self.0 << 5;
        self.0 as f32 / u32::MAX as f32
    }
    fn n(&mut self) -> f32 {
        (self.u() + self.u() + self.u() + self.u() - 2.0) * 1.732
    }
}

/// High-pass statistics of the band outside the dilated text: grain std and its spatial stationarity.
fn band_texture(img: &Rgb, hole: &[u8]) -> (f32, f32) {
    let (w, h) = (img.w, img.h);
    let far = dilate(hole, w, h, 4);
    // high-pass: pixel minus 3x3 mean (luma)
    let luma: Vec<f32> = img.px.iter().map(|p| 0.114 * p[0] + 0.587 * p[1] + 0.299 * p[2]).collect();
    let mut hp = Vec::new();
    let tile = 8usize;
    let mut tiles: Vec<(f32, f32)> = vec![(0.0, 0.0); w.div_ceil(tile) * h.div_ceil(tile)];
    for y in 1..h - 1 {
        for x in 1..w - 1 {
            if far[y * w + x] != 0 {
                continue;
            }
            let mut s = 0.0;
            for dy in 0..3 {
                for dx in 0..3 {
                    s += luma[(y + dy - 1) * w + x + dx - 1];
                }
            }
            let v = luma[y * w + x] - s / 9.0;
            hp.push(v.abs());
            let t = &mut tiles[(y / tile) * w.div_ceil(tile) + x / tile];
            t.0 += v * v;
            t.1 += 1.0;
        }
    }
    let g = 1.4826 * median(&mut hp) * 1.2;
    let mut tstd: Vec<f32> = tiles.iter().filter(|t| t.1 >= 16.0).map(|t| (t.0 / t.1).sqrt()).collect();
    let mean = tstd.iter().sum::<f32>() / tstd.len().max(1) as f32;
    let var = tstd.iter().map(|v| (v - mean).powi(2)).sum::<f32>() / tstd.len().max(1) as f32;
    let _ = median(&mut tstd);
    (g, var.sqrt() / mean.max(1e-3))
}

pub fn classify(sigma_plane: f32, grain: f32, cv: f32) -> BgClass {
    if sigma_plane < 3.0 {
        BgClass::Flat
    } else if grain < 2.5 {
        BgClass::Smooth
    } else if cv < 0.45 {
        BgClass::Grain
    } else {
        BgClass::Structured
    }
}

/// What else is known about where the text is (masks are the size of the region, boxes in region coordinates).
/// Measured in docs/research-2026-10-23-ink-precision.md.
#[derive(Clone, Copy)]
pub enum Hint<'a> {
    /// residual ∪ colour inside the box (the box is the only hint)
    None,
    /// the text lines' boxes and a margin `near` (px). Of residual ∪ colour, keep only the 8-connected
    /// components that touch a line box grown by `near` (icons and frames inside a UIA element's box stay), and
    /// within `near` of the kept components lower the residual threshold from max(3σ, 10) to max(1.5σ, 6)
    /// (the faint edge and the outside of an outline sit there; on a textured background 3σ misses them)
    Lines(&'a [Bx], usize),
    /// this mask instead of residual ∪ colour (experiments)
    Only(&'a [u8]),
    /// residual ∪ colour, kept only where this mask is set (experiments: fragile when the mask misses a part)
    Within(&'a [u8]),
    /// residual ∪ colour ∪ this mask (experiments)
    Plus(&'a [u8]),
}

/// Full erase of one region. `inner` = text box inside the region. `dil` = mask dilation radius.
pub fn erase(img: &Rgb, inner: Bx, dil: usize) -> Erased {
    erase_with(img, inner, dil, Hint::None)
}

pub fn erase_with(img: &Rgb, inner: Bx, dil: usize, hint: Hint) -> Erased {
    let first = match hint {
        Hint::Lines(lines, _) => residual_mask_lines(img, inner, lines),
        _ => residual_mask(img, inner),
    };
    erase_from(img, inner, dil, hint, first, None, None)
}

/// `erase_with` に、もう求めてある `residual_mask_lines` の答え（同じ範囲・同じ行の箱）と、あれば地の見立てを渡す形。
fn erase_from(
    img: &Rgb,
    inner: Bx,
    dil: usize,
    hint: Hint,
    first: (Vec<u8>, [[f32; 3]; 3], f32, Vec<f32>),
    seen: Option<LocalGround>,
    limit: Option<&[u8]>,
) -> Erased {
    let (w, h) = (img.w, img.h);
    let (m_res, pl, sigma, res) = first;
    let mut colour = None;
    let mut local = None;
    let mut planar = false;
    // 行の字ではない物（すぐ上下の行の字など）の画素。消さない
    let mut theirs = Vec::new();
    let m = if let Hint::Only(k) = hint {
        k.to_vec()
    } else {
        let m_col = colour_mask(img, inner);
        let mut m: Vec<u8> = m_res.iter().zip(&m_col).map(|(a, b)| a | b).collect();
        match hint {
            Hint::Within(k) => m.iter_mut().zip(k).for_each(|(a, b)| *a &= (*b != 0) as u8),
            Hint::Plus(k) => m.iter_mut().zip(k).for_each(|(a, b)| *a |= (*b != 0) as u8),
            _ => {}
        }
        remove_specks(&mut m, w, h, 3);
        if let Hint::Lines(lines, near) = hint {
            let mut boxes = vec![0u8; w * h];
            for &(x0, y0, x1, y1) in lines {
                for y in y0.saturating_sub(near)..(y1 + near).min(h) {
                    for x in x0.saturating_sub(near)..(x1 + near).min(w) {
                        boxes[y * w + x] = 1;
                    }
                }
            }
            m = touching(&m, &boxes, w, h);
            theirs = other_rows(&mut m, w, h, lines);
            // 地が平らでない（絵・半透明の帯の上）: 面からの外れでは字を拾えないので、字の色からも拾う
            // （模様のある紙・むらのある地の上の字: 面からの外れでは字の一部しか拾えず、「Remaining AP:」がほとんど
            // 消えずに訳の下に残った。Depersonalization 2026-11-18）
            let (mut found, mut area) = (0, 0);
            for b in lines {
                for y in b.1.min(h)..b.3.min(h) {
                    let row = &m_res[y * w + b.0.min(w)..y * w + b.2.min(w)];
                    (found, area) = (found + row.iter().filter(|&&v| v != 0).count(), area + row.len());
                }
            }
            if sigma > 25.0 || found * 200 < area * 3 {
                colour = text_colour_mask(img, lines);
            }
            if let Some(c) = &mut colour {
                let more = other_rows(c, w, h, lines);
                theirs.iter_mut().zip(more).for_each(|(a, b)| *a |= b);
            }
            let found_by_plane = m.clone();
            if let Some(c) = &colour {
                m.iter_mut().zip(c).for_each(|(a, b)| *a |= u8::from(*b != 0));
            }
            // 地が面に乗っていないときだけ、字の線を除いた地を見立てる（平らな地の上の字では要らない）
            planar = sigma < 3.0 && beside_on_plane(img, &m, &pl);
            local = if (planar && thick_parts(&m, w, h, stroke_limit(lines)).is_empty())
                || wrapped(&res, sigma, w, h, lines)
            {
                None
            } else {
                seen.or_else(|| local_ground(img, lines))
            };
            if let Some(g) = &local {
                // 字と取り違えた地の塊（水の色の帯・写真の明るい所）を外す
                let ground = g.ground_in(img, &m, ink_colour(img, &res, &pl, lines), !planar);
                let count = |m: &mut dyn Iterator<Item = bool>| m.filter(|&v| v).count();
                let (bands, all) = (count(&mut ground.iter().copied()), count(&mut m.iter().map(|&v| v != 0)));
                // 面の上の字で、わずかな画素だけが当たるのは、字のにじみ
                if !planar || bands * 50 > all {
                    m.iter_mut().zip(ground).for_each(|(m, ground)| *m &= u8::from(!ground));
                    remove_specks(&mut m, w, h, 3);
                    // 外した塊のまわりは見ていない: 面に乗っているかは、残った字のまわりで見直す
                    planar = false;
                }
            }
            // 縁取り・にじみ: 字のすぐ外で、面からも、地の見立てからも外れている画素を足す。揺れの多い地（水面）では、
            // 細い波も両方から外れるので、面からの外れの境目を上げる
            let smooth = local.as_ref().filter(|g| g.smooth() && !planar);
            let edge = dilate(&m, w, h, near);
            let low = (1.5 * sigma).max(6.0);
            for i in 0..w * h {
                if edge[i] != 0 && res[i] > low && smooth.is_none_or(|g| res[i] > (3.0 * sigma).min(30.0) && g.res[i] > 8.0) {
                    m[i] = 1;
                }
            }
            if let Some(g) = smooth {
                g.add_outline(&mut m, w, h);
            }
            // 色でしか拾えなかった字がある: 面からの外れで拾った画素は字の一部なので、縁まで届くように 1 px 太らせる
            if let Some(c) = &colour {
                let reach = dilate(&found_by_plane, w, h, 1);
                if c.iter().zip(&reach).any(|(&c, &reach)| c != 0 && reach == 0) {
                    m = dilate(&m, w, h, 1);
                }
            }
        }
        m
    };
    let mut m = dilate(&m, w, h, dil);
    if let Hint::Lines(..) = hint {
        // 地の見立てでは、字の線ほどに細い色の帯も外れて見えるので、薄い縁は面の上でだけ足す
        if local.is_none() && planar {
            add_fringe(img, &mut m, |i| plane_at(&pl, i % w, i / w));
        }
        m.iter_mut().zip(&theirs).for_each(|(m, theirs)| *m &= u8::from(*theirs == 0));
    }
    // 試験設定。縁やにじみを足したあとで制限し、最初の塗りと更新時のマスクを一致させる。
    if let Some(limit) = limit {
        for (pixel, &allowed) in m.iter_mut().zip(limit) {
            *pixel &= allowed;
        }
    }
    let (grain, cv) = band_texture(img, &m);
    let mut class = classify(sigma, grain, cv);
    // 面で塗るのは、消す所のすぐ外も面に乗っているときだけ。sigma は面の色に近い画素だけで測るので、色の境目をまたぐ
    // 字・絵の上の字でも小さくなり、境目の向こうへ面の色で字の形を描いていた
    let off_plane = class == BgClass::Flat && !planar && !beside_on_plane(img, &m, &pl);
    if off_plane {
        class = classify(3.0, grain, cv);
    }
    let mut out = fill(img, &m, class, &pl, grain);
    if off_plane {
        plane_blobs(img, &m, &pl, &mut out);
        plane_rows(img, &m, &pl, &mut out);
    }
    if matches!(hint, Hint::Lines(..) | Hint::Only(_)) {
        restore_smooth_rows(w, h, inner, &m, |i| img.px[i], |i, colour| out.px[i] = colour);
    }
    Erased { out, mask: m, class, sigma, plane: pl, grain, colour }
}

/// 行の字を消した結果
pub struct Cleared {
    pub out: Rgb,
    /// 消した画素
    pub mask: Vec<u8>,
    /// 字の画素（縁の薄い所は入れない）
    pub ink: Vec<u8>,
    /// 地の面
    pub plane: [[f32; 3]; 3],
    /// 地の粒の大きさ
    pub sigma: f32,
    /// 陰影のついたボタンの面の上なら、その面
    pub(crate) face: Option<ButtonFace>,
}

/// 行の箱 `lines` の字を消す（訳を描くときの入り口）。`near` は箱から字がはみ出す幅（px）。`button` なら、陰影のついた
/// ボタンの面かどうかも見て、そうなら面の色で消す（見えている行と隙間から、動いているあいだも面の色を取り直せる）。
pub fn clear_lines(img: &Rgb, inner: Bx, lines: &[Bx], near: usize, button: bool) -> Cleared {
    let first = residual_mask_lines(img, inner, lines);
    let (plane, sigma) = (first.1, first.2);
    let mut seen = None;
    if button && lines.len() == 1 {
        if let Some(face) = observed_button_face(img, inner) {
            let (picture, ground) = face.over_a_picture(img, lines, &first.3, &plane, sigma);
            if !picture {
                let (out, mask, ink) = face.erase(img);
                return Cleared { out, mask, ink, plane, sigma, face: Some(face) };
            }
            seen = ground;
        }
    }
    let ink = first.0.clone();
    let er = erase_from(img, inner, 1, Hint::Lines(lines, near), first, seen, None);
    Cleared { out: er.out, mask: er.mask, ink: er.colour.unwrap_or(ink), plane, sigma, face: None }
}

/// 写真や絵の上の OCR 用。別の行の字色に引っ張られないよう、行ごとに周囲を含めて色を見積もる。
/// 字色を絞れない行でも、離れた所までつながった模様を行ごと消さないようにする。
fn ink_limit(img: &Rgb, lines: &[Bx]) -> Vec<u8> {
    let mut seed = vec![0; img.w * img.h];
    for &(x0, y0, x1, y1) in lines {
        let (x1, y1) = (x1.min(img.w), y1.min(img.h));
        if x0 >= x1 || y0 >= y1 {
            continue;
        }
        let pad = (y1 - y0).clamp(4, 16);
        let (l, t) = (x0.saturating_sub(pad), y0.saturating_sub(pad));
        let (r, b) = ((x1 + pad).min(img.w), (y1 + pad).min(img.h));
        let patch = Rgb {
            w: r - l,
            h: b - t,
            px: (t..b).flat_map(|y| img.px[y * img.w + l..y * img.w + r].iter().copied()).collect(),
        };
        // OCR が「chance」の c のように端の一字を落とすことがある。字色の推定は元の箱のまま、
        // はっきり字色と合う画素だけ左右に半文字ほど探す。元の消去候補に無い物は消さない。
        let reach = ((y1 - y0) / 2).clamp(2, 12);
        let ink = text_colour_mask_with_edge(&patch, &[(x0 - l, y0 - t, x1 - l, y1 - t)], reach);
        let extra = if ink.is_some() { reach } else { 0 };
        for y in y0..y1 {
            for x in x0.saturating_sub(extra)..(x1 + extra).min(img.w) {
                if ink.as_ref().is_none_or(|pixels| pixels[(y - t) * patch.w + x - l] != 0) {
                    seed[y * img.w + x] = 1;
                }
            }
        }
    }
    // 色が混ざった字の縁と細い影を残さないための余白。訳の下地の形とは独立。
    dilate(&seed, img.w, img.h, 2)
}

pub fn clear_tight(img: &Rgb, inner: Bx, lines: &[Bx], near: usize) -> Cleared {
    let limit = ink_limit(img, lines);
    let first = residual_mask_lines(img, inner, lines);
    let (plane, sigma) = (first.1, first.2);
    let mut ink = first.0.clone();
    let er = erase_from(img, inner, 1, Hint::Lines(lines, near), first, None, Some(&limit));
    if let Some(colour) = er.colour {
        ink = colour;
    }
    for (pixel, &allowed) in ink.iter_mut().zip(&limit) {
        *pixel &= allowed;
    }
    Cleared { out: er.out, mask: er.mask, ink, plane, sigma, face: None }
}

/// 塊のまわりの画素のうち、面から外れていても面に乗っているとみなす割合（%）。字の端が罫線・ボタンの縁に近いだけの塊。
const BESIDE: usize = 18;

/// 面と、面でない所が混ざった地: 消す所のうち、まわり（2〜3 px 外）が面に乗っている塊は、面の色で塗る（ボタンの縁が
/// 近くの 1 か所で消す所に入っただけの行・色の帯にかからない字）。
fn plane_blobs(img: &Rgb, m: &[u8], pl: &[[f32; 3]; 3], out: &mut Rgb) {
    let (w, h) = (img.w, img.h);
    let inside = widen(m, w, h, 1);
    let mut counted = vec![0u32; w * h];
    let mut id = 0;
    each_piece(m, w, h, |piece| {
        id += 1;
        let (mut n, mut off) = (0usize, 0usize);
        for &i in piece {
            let (x, y) = (i % w, i / w);
            // 塊の中の画素からは、外の画素に新しく届かない
            if x > 0 && y > 0 && x + 1 < w && y + 1 < h && [i - 1, i + 1, i - w, i + w].into_iter().all(|j| m[j] != 0) {
                continue;
            }
            for v in y.saturating_sub(3)..(y + 4).min(h) {
                for u in x.saturating_sub(3)..(x + 4).min(w) {
                    let j = v * w + u;
                    if inside[j] == 0 && counted[j] != id {
                        counted[j] = id;
                        n += 1;
                        off += usize::from(dist(img.px[j], plane_at(pl, u, v)) > 6.0);
                    }
                }
            }
        }
        if n > 0 && off * 100 <= n * BESIDE {
            piece.iter().for_each(|&i| out.px[i] = plane_at(pl, i % w, i / w));
        }
    });
}

/// 面と、面でない所が混ざった地: 左右の端がどちらも面に乗っている短い横の並びは、面の色で埋める（色の境目に接した字で、
/// 境目の向こうの色がにじまない）。
fn plane_rows(img: &Rgb, m: &[u8], pl: &[[f32; 3]; 3], out: &mut Rgb) {
    let w = img.w;
    let on = |x: usize, y: usize| m[y * w + x] == 0 && dist(img.at(x, y), plane_at(pl, x, y)) < 3.0;
    for y in 0..img.h {
        let mut x = 0;
        while x < w {
            if m[y * w + x] == 0 {
                x += 1;
                continue;
            }
            let from = x;
            while x < w && m[y * w + x] != 0 {
                x += 1;
            }
            if from >= 2 && x + 1 < w && x - from <= 64 && [from - 2, from - 1, x, x + 1].into_iter().all(|u| on(u, y)) {
                (from..x).for_each(|u| out.px[y * w + u] = plane_at(pl, u, y));
            }
        }
    }
}

/// `m` を上下左右へ `r` px ずつ（四角く）太らせる。
fn widen(m: &[u8], w: usize, h: usize, r: usize) -> Vec<u8> {
    let (mut a, mut tmp) = (m.to_vec(), vec![0u8; w * h]);
    sweep::<true>(&mut a, &mut tmp, w, h, r + 1, false);
    sweep::<true>(&mut a, &mut tmp, w, h, r + 1, true);
    a
}

/// 消す所 `m` のすぐ外（2〜3 px 離れた画素）が、地の面に乗っているか（面から 6 を超えて外れる画素が 1% に満たない）。
/// JPEG や縮小のにじみは字のすぐ外にだけあるので、その外側（5〜7 px）が面に乗っていてもよい。
fn beside_on_plane(img: &Rgb, m: &[u8], pl: &[[f32; 3]; 3]) -> bool {
    let on = |from: usize, to: usize| {
        let (inside, outside) = (widen(m, img.w, img.h, from), widen(m, img.w, img.h, to));
        let (mut n, mut off) = (0usize, 0usize);
        for i in (0..img.px.len()).filter(|&i| outside[i] != 0 && inside[i] == 0) {
            n += 1;
            off += usize::from(dist(img.px[i], plane_at(pl, i % img.w, i / img.w)) > 6.0);
        }
        off * 100 <= n
    };
    on(1, 3) || on(4, 7)
}

/// 字の薄い縁（縮めた絵・動画のにじみ、混ざった画素の外側）を、消す所 `m` に足す: `m` の 2 px 以内で、地 `ground` から、
/// すぐ近くの字と同じ向きへ 3 を超えてずれている画素。地の模様のずれは、向きが字の色とそろわない。
fn add_fringe(img: &Rgb, m: &mut [u8], ground: impl Fn(usize) -> [f32; 3]) {
    let (w, h) = (img.w, img.h);
    let wide = dilate(m, w, h, 2);
    let off = |i: usize| {
        let (p, g) = (img.px[i], ground(i));
        [p[0] - g[0], p[1] - g[1], p[2] - g[2]]
    };
    let dot = |a: [f32; 3], b: [f32; 3]| a[0] * b[0] + a[1] * b[1] + a[2] * b[2];
    let mut add = Vec::new();
    for i in (0..w * h).filter(|&i| wide[i] != 0 && m[i] == 0) {
        let d = off(i);
        let len = dot(d, d).sqrt();
        if len <= 3.0 {
            continue;
        }
        let (x, y) = (i % w, i / w);
        let mut ink = ([0.0; 3], 0.0);
        for v in y.saturating_sub(3)..(y + 4).min(h) {
            for u in x.saturating_sub(3)..(x + 4).min(w) {
                if m[v * w + u] != 0 {
                    let o = off(v * w + u);
                    let n = dot(o, o);
                    if n > ink.1 {
                        ink = (o, n);
                    }
                }
            }
        }
        let along = dot(d, ink.0) / ink.1.sqrt().max(1.0);
        if along > 3.0 && along > 0.8 * len {
            add.push(i);
        }
    }
    add.into_iter().for_each(|i| m[i] = 1);
}

/// Exposed scanlines and visible gaps on the same button. Coordinates are
/// relative to the analysis crop, so they follow the placement during motion.
#[derive(Clone)]
pub(crate) struct ButtonFace {
    pub area: Bx,
    lower_donor: usize,
    gaps: Vec<(usize, usize)>,
}

fn colour_diff(a: [f32; 3], b: [f32; 3]) -> f32 {
    (a[0] - b[0]).abs().max((a[1] - b[1]).abs()).max((a[2] - b[2]).abs())
}

impl ButtonFace {
    pub fn colour(&self, x: usize, y: usize, pixel: impl Fn(usize, usize) -> [f32; 3]) -> [f32; 3] {
        let top = self.area.1;
        let a = pixel(x, top);
        if self.lower_donor == top {
            return a;
        }
        let b = pixel(x, self.lower_donor);
        let f = (y - top) as f32 / (self.lower_donor - top) as f32;
        [0, 1, 2].map(|k| a[k] + f * (b[k] - a[k]))
    }

    pub fn ink_delta(&self, x: usize, y: usize, pixel: impl Fn(usize, usize) -> [f32; 3]) -> f32 {
        colour_diff(pixel(x, y), self.colour(x, y, pixel))
    }

    // Measure the curvature left over after interpolating vertically between
    // the exposed rows. Only use visible gaps which still agree with the face.
    pub fn gap_correction(&self, pixel: impl Fn(usize, usize) -> [f32; 3] + Copy) -> [f32; 3] {
        let mut offsets = [[0.0_f32; 8]; 3];
        let mut used = 0;
        for &(x, y) in &self.gaps {
            let expected = self.colour(x, y, pixel);
            let neighbours = [(x, y), (x - 1, y), (x + 1, y), (x, y - 1), (x, y + 1)];
            if neighbours.iter().any(|&(u, v)| self.ink_delta(u, v, pixel) > 12.0) {
                continue;
            }
            for k in 0..3 {
                let mean = neighbours.iter().map(|&(u, v)| pixel(u, v)[k]).sum::<f32>() / 5.0;
                offsets[k][used] = mean - expected[k];
            }
            used += 1;
        }
        if used < 3 {
            return [0.0; 3];
        }
        offsets.map(|mut v| {
            v[..used].sort_unstable_by(f32::total_cmp);
            v[used / 2]
        })
    }

    pub fn fill_colour(
        &self,
        x: usize,
        y: usize,
        correction: [f32; 3],
        pixel: impl Fn(usize, usize) -> [f32; 3],
    ) -> [f32; 3] {
        let base = self.colour(x, y, pixel);
        let f = (y - self.area.1) as f32 / (self.area.3 - 1 - self.area.1) as f32;
        let weight = 4.0 * f * (1.0 - f);
        [0, 1, 2].map(|k| (base[k] + weight * correction[k]).clamp(0.0, 255.0))
    }

    /// 面の色から外れる所に、字でなく地が 1% を超えて入っている（色の帯のある絵・写真を、陰影のついたボタンの面と
    /// 取り違えている）か。上と下の行だけを見ると、間に別の色の帯が通っていても面に見える。
    /// 地の見立てを求めたときは、それも返す（消すときに使い回せる）。
    fn over_a_picture(&self, img: &Rgb, lines: &[Bx], res: &[f32], pl: &[[f32; 3]; 3], sigma: f32) -> (bool, Option<LocalGround>) {
        let (x0, y0, x1, y1) = self.area;
        let mut m = vec![0u8; img.px.len()];
        for y in y0..y1 {
            for x in x0..x1 {
                m[y * img.w + x] = u8::from(self.ink_delta(x, y, |u, v| img.at(u, v)) > 12.0);
            }
        }
        if thick_parts(&m, img.w, img.h, stroke_limit(lines)).is_empty()
            || wrapped(res, sigma, img.w, img.h, lines)
        {
            return (false, None);
        }
        let Some(g) = local_ground(img, lines) else { return (false, None) };
        let ground = g.ground_in(img, &m, ink_colour(img, res, pl, lines), true).into_iter().filter(|&v| v).count();
        (ground * 100 > (x1 - x0) * (y1 - y0), Some(g))
    }

    /// 面の上の字を消す: 消した絵・消した画素・字の芯（面から 26 を超えて外れる画素）。面の色と少しだけ違う縁の画素
    /// （12 まで）も、字の色の側へずれていれば消す（残すと、消したあとに字の輪郭がうっすら見える）。
    fn erase(&self, img: &Rgb) -> (Rgb, Vec<u8>, Vec<u8>) {
        let gap = self.gap_correction(|x, y| img.at(x, y));
        let (x0, y0, x1, y1) = self.area;
        let mut out = img.clone();
        let (mut mask, mut ink) = (vec![0u8; img.px.len()], vec![0u8; img.px.len()]);
        for y in y0..y1 {
            for x in x0..x1 {
                let i = y * img.w + x;
                out.px[i] = self.fill_colour(x, y, gap, |u, v| img.at(u, v));
                let delta = colour_diff(img.px[i], out.px[i]);
                (mask[i], ink[i]) = (u8::from(delta > 12.0), u8::from(delta > 26.0));
            }
        }
        add_fringe(img, &mut mask, |i| out.px[i]);
        for i in 0..mask.len() {
            if mask[i] == 0 {
                out.px[i] = img.px[i];
            }
        }
        (out, mask, ink)
    }

    pub fn confirmed(&self, pixel: impl Fn(usize, usize) -> [f32; 3] + Copy) -> bool {
        let (l, top, r, _) = self.area;
        let matches = self.gaps.iter().filter(|&&(x, y)| self.ink_delta(x, y, pixel) <= 12.0).count();
        matches * 4 >= self.gaps.len() * 3
            && [top, self.lower_donor].into_iter().all(|y| smooth_profile(l, r, |x| pixel(x, y)))
            && (l..r).step_by(3).all(|x| colour_diff(pixel(x, top), pixel(x, self.lower_donor)) <= 48.0)
    }
}

fn smooth_profile(l: usize, r: usize, pixel: impl Fn(usize) -> [f32; 3]) -> bool {
    let mut last = pixel(l);
    for x in l + 1..r {
        let p = pixel(x);
        if colour_diff(p, last) > 14.0 {
            return false;
        }
        last = p;
    }
    true
}

pub(super) fn observed_button_face(img: &Rgb, inner: Bx) -> Option<ButtonFace> {
    let (l, t, r, b) = inner;
    let height = b.checked_sub(t)?;
    if !(8..=140).contains(&height) || r.checked_sub(l)? < 16 || r > img.w || b > img.h {
        return None;
    }
    let pad = (height / 4).clamp(2, 12);
    let x0 = l.saturating_sub(pad);
    let x1 = (r + pad).min(img.w);
    let at = |x, y| img.at(x, y);
    let smooth = |y| smooth_profile(x0, x1, |x| at(x, y));
    let lower = b - height / 3..(b + 8).min(img.h);
    let mut tops: Vec<_> = (t.saturating_sub(9)..t + height / 3).filter(|&y| smooth(y)).collect();
    tops.sort_by_key(|&y| y.abs_diff(t.saturating_sub(3)));
    let mut bottoms: Vec<_> = lower.clone().filter(|&y| smooth(y)).collect();
    bottoms.sort_by_key(|&y| y.abs_diff(b));
    for top in tops {
        let agrees = |x, y| colour_diff(at(x, top), at(x, y)) <= 48.0;
        let clear = bottoms.iter().copied().find(|&y| (x0..x1).all(|x| agrees(x, y)));
        // A descender can reach the rim with no clean row underneath. Require
        // exposed colour across all thirds immediately before a hard boundary.
        let bottom = clear.or_else(|| {
            lower.clone().find(|&y| {
                y + 1 < img.h
                    && (x0..x1).step_by(2).all(|x| colour_diff(at(x, top), at(x, y + 1)) > 30.0)
                    && (0..3).all(|part| {
                        let w = x1 - x0;
                        let xs = x0 + part * w / 3..x0 + (part + 1) * w / 3;
                        xs.clone().filter(|&x| agrees(x, y)).count() * 2 >= xs.len()
                    })
            })
        });
        let Some(bottom) = bottom else { continue };
        if bottom <= top + height / 2 {
            continue;
        }
        let mut face =
            ButtonFace { area: (x0, top, x1, bottom + 1), lower_donor: clear.unwrap_or(top), gaps: Vec::new() };
        let mut matches = 0;
        let mut count = 0;
        let mut ink = 0;
        let mut crosses_border = false;
        for y in (top + 1..bottom).step_by(2) {
            let mut exposed = 0;
            for x in (x0..x1).step_by(3) {
                count += 1;
                let delta = face.ink_delta(x, y, at);
                exposed += usize::from(delta <= 12.0);
                ink += usize::from(delta > 26.0);
            }
            if exposed * 10 < (x1 - x0).div_ceil(3) {
                crosses_border = true;
                break;
            }
            matches += exposed;
        }
        if crosses_border || count < 16 || ink < 3 || matches * 100 < count * 52 {
            continue;
        }
        // Distributed witnesses inside the lettering. Require clean neighbours
        // as well, since an antialiased stroke can match by accident.
        let mid = (top + bottom) / 2;
        for part in 0..8 {
            let left = x0 + (x1 - x0) * part / 8;
            let right = x0 + (x1 - x0) * (part + 1) / 8;
            let point = (mid.saturating_sub(height / 6).max(top + 1)..=(mid + height / 6).min(bottom - 1))
                .step_by(2)
                .flat_map(|y| (left.max(x0 + 1)..right.min(x1 - 1)).step_by(2).map(move |x| (x, y)))
                .filter(|&(x, y)| {
                    [(x, y), (x - 1, y), (x + 1, y), (x, y - 1), (x, y + 1)]
                        .into_iter()
                        .all(|(u, v)| face.ink_delta(u, v, at) <= 10.0)
                })
                .min_by_key(|&(x, y)| y.abs_diff(mid) + x.abs_diff((left + right) / 2));
            if let Some(p) = point {
                face.gaps.push(p);
            }
        }
        if face.gaps.len() >= 5 {
            return Some(face);
        }
    }
    None
}

/// On a shaded button an average over a square can draw its dark border into a
/// letter. Copy a nearby exposed row only where it continues the same smooth
/// colour profile across the hole and agrees with both flanks on this row.
pub(super) fn restore_smooth_rows(
    w: usize,
    h: usize,
    area: Bx,
    mask: &[u8],
    pixel: impl Fn(usize) -> [f32; 3],
    mut put: impl FnMut(usize, [f32; 3]),
) {
    let (x0, y0, x1, y1) = area;
    for y in y0..y1.min(h) {
        let mut x = x0;
        while x < x1.min(w) {
            if mask[y * w + x] == 0 {
                x += 1;
                continue;
            }
            let start = x;
            while x < x1.min(w) && mask[y * w + x] != 0 {
                x += 1;
            }
            if start < 2 || x + 1 >= w || x - start > 96 {
                continue;
            }
            let flanks = [start - 2, start - 1, x, x + 1];
            if flanks.iter().any(|&k| mask[y * w + k] != 0) {
                continue;
            }
            let left = pixel(y * w + start - 1);
            let right = pixel(y * w + x);
            // Require smooth samples on both sides, including the two visible
            // neighbours of each endpoint. A strong edge is left to normal fill.
            if dist(left, pixel(y * w + start - 2)) > 5.0 || dist(right, pixel(y * w + x + 1)) > 5.0 {
                continue;
            }
            let donor = [-2isize, 2, -5, 5, -10, 10, -16, 16].into_iter().find_map(|dy| {
                let row = y.checked_add_signed(dy).filter(|&row| row < h)? * w;
                if !flanks.iter().all(|&k| mask[row + k] == 0 && dist(pixel(y * w + k), pixel(row + k)) <= 3.0) {
                    return None;
                }
                (start..=x)
                    .all(|k| mask[row + k] == 0 && dist(pixel(row + k - 1), pixel(row + k)) <= 5.0)
                    .then_some(row)
            });
            if let Some(row) = donor {
                for k in start..x {
                    put(y * w + k, pixel(row + k));
                }
            }
        }
    }
}

/// `m` から、すぐ上下の行の字を外し、外した画素（と、その 1 px 外の縁）を返す。行の箱は下へ広げてあるので、行の間が狭いと、
/// 次の行の字の頭も箱に入る。行の字は、箱の上から 8 割の所（ベースライン）より上に必ずかかるので、そこに届かずに箱の下へ
/// 続く塊は、下の行の物とみなす。上へ続く塊は、箱の上の端にかかるだけで、半分より多くが箱の外にあれば、上の行の物。
fn other_rows(m: &mut [u8], w: usize, h: usize, lines: &[Bx]) -> Vec<u8> {
    let (mut body, mut boxed) = (vec![false; h], vec![false; h]);
    for &(_, y0, _, y1) in lines {
        let tall = y1.saturating_sub(y0);
        // 画面の端で切れた箱は、どこまでが行か分からないので、端まで行の字とする
        let (from, to) = (if y0 == 0 { 0 } else { y0 + tall / 8 }, if y1 >= h { h } else { y0 + tall * 4 / 5 });
        body[from.min(h)..to].fill(true);
        boxed[y0.saturating_sub(1).min(h)..(y1 + 1).min(h)].fill(true);
    }
    let mut theirs = vec![0u8; w * h];
    each_piece(m, w, h, |piece| {
        let (top, bottom) = piece.iter().fold((h, 0), |(t, b), &i| (t.min(i / w), b.max(i / w)));
        if (top..=bottom).any(|y| body[y]) {
            return;
        }
        let above = (top..=bottom).take_while(|&y| !boxed[y]).count();
        let below = !boxed[bottom] || bottom + 1 == h;
        if above * 2 > bottom + 1 - top || (above == 0 && below) {
            piece.iter().for_each(|&i| theirs[i] = 1);
        }
    });
    m.iter_mut().zip(&theirs).for_each(|(m, theirs)| *m &= u8::from(*theirs == 0));
    let mut out = widen(&theirs, w, h, 1);
    out.iter_mut().zip(m.iter()).for_each(|(out, m)| *out &= u8::from(*m == 0));
    out
}

/// The 8-connected components of `m` that overlap `k` somewhere. Unlike cutting `m` pixel by pixel, a glyph
/// stays whole when `k` misses part of it.
pub fn touching(m: &[u8], k: &[u8], w: usize, h: usize) -> Vec<u8> {
    let mut out = vec![0u8; w * h];
    each_piece(m, w, h, |piece| {
        if piece.iter().any(|&i| k[i] != 0) {
            piece.iter().for_each(|&i| out[i] = 1);
        }
    });
    out
}

/// `m` の 8 近傍のつながりを、1 つずつ `see` に渡す（画素の番号の並び）。
fn each_piece(m: &[u8], w: usize, h: usize, mut see: impl FnMut(&[usize])) {
    let mut seen = vec![false; w * h];
    let mut piece = Vec::new();
    for from in 0..w * h {
        if m[from] == 0 || seen[from] {
            continue;
        }
        piece.clear();
        piece.push(from);
        seen[from] = true;
        let mut at = 0;
        while let Some(&i) = piece.get(at) {
            at += 1;
            let (x, y) = (i % w, i / w);
            for v in y.saturating_sub(1)..(y + 2).min(h) {
                for u in x.saturating_sub(1)..(x + 2).min(w) {
                    let j = v * w + u;
                    if m[j] != 0 && !seen[j] {
                        seen[j] = true;
                        piece.push(j);
                    }
                }
            }
        }
        see(&piece);
    }
}

/// Fill the masked pixels the way the background class needs.
pub fn fill(img: &Rgb, m: &[u8], class: BgClass, pl: &[[f32; 3]; 3], grain: f32) -> Rgb {
    let (w, h) = (img.w, img.h);
    match class {
        BgClass::Flat => {
            let mut o = img.clone();
            for i in 0..w * h {
                if m[i] != 0 {
                    o.px[i] = plane_at(pl, i % w, i / w);
                }
            }
            o
        }
        BgClass::Smooth | BgClass::Structured => push_pull(img, m),
        BgClass::Grain => {
            let mut o = push_pull(img, m);
            let mut rng = Rng(0x9e37_79b9);
            for i in 0..w * h {
                if m[i] != 0 {
                    let n = rng.n() * grain;
                    for c in 0..3 {
                        o.px[i][c] += n;
                    }
                }
            }
            o
        }
    }
}

/// How far the background stays free (no other content) left/right of the box, in px, up to `max`.
/// Only meaningful for Flat backgrounds (uses the plane as the reference).
pub fn free_extent(img: &Rgb, pl: &[[f32; 3]; 3], sigma: f32, inner: Bx, max: usize) -> (usize, usize) {
    let (x0, y0, x1, y1) = inner;
    let thr = (3.0 * sigma).max(10.0);
    let col_free = |x: usize| (y0..y1).all(|y| dist(img.at(x, y), plane_at(pl, x, y)) < thr);
    let mut l = 0;
    while l < max && x0 > l && col_free(x0 - l - 1) {
        l += 1;
    }
    let mut r = 0;
    while r < max && x1 + r < img.w && col_free(x1 + r) {
        r += 1;
    }
    (l, r)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn tight_erase_keeps_picture_touching_line_and_clears_ink() {
        let (img, clean, line) = written(
            |x, y| if x >= 290 && y >= 52 { [85.0, 65.0, 45.0] } else { [25.0; 3] },
            [235.0; 3],
            0.0,
            |_, _, _| ([0.0; 3], 0.0),
        );
        let tight = clear_tight(&img, line, &[line], 4);
        let mut letters = 0;
        for (i, px) in img.px.iter().enumerate() {
            let (x, y) = (i % img.w, i / img.w);
            if x > 298 || y > 68 {
                assert_eq!(tight.mask[i], 0);
                assert_eq!(tight.out.px[i], *px);
            }
            if px[0] > 220.0 && clean.px[i][0] < 50.0 {
                letters += 1;
                assert_eq!(tight.mask[i], 1, "{x} {y}");
                assert!(tight.out.px[i][0] < 170.0);
            }
        }
        assert!(letters > 100);
    }

    #[test]
    fn tight_limit_includes_a_missed_first_letter_but_not_a_distant_picture() {
        let mut img = Rgb { w: 108, h: 40, px: vec![[32.0; 3]; 108 * 40] };
        for y in 12..27 {
            for x in [3, 14, 23, 34, 45, 56, 67, 78] {
                img.px[y * 108 + x..y * 108 + x + 3].fill([238.0; 3]);
            }
        }
        let m = ink_limit(&img, &[(23, 10, 83, 30)]);
        assert_eq!(m[18 * 108 + 14], 1);
        assert_eq!(m[18 * 108 + 3], 0);
    }

    #[test]
    fn tight_limit_falls_back_per_line_without_filling_the_gap() {
        let img = Rgb { w: 40, h: 30, px: vec![[90.0; 3]; 1200] };
        let m = ink_limit(&img, &[(0, 0, 20, 8), (12, 20, 40, 30), (8, 9, 8, 15)]);
        assert_eq!(m[0], 1);
        assert_eq!(m[1199], 1);
        assert_eq!(m[14 * 40 + 15], 0);
        assert_eq!(m[4 * 40 + 26], 0);
    }

    #[test]
    fn shaded_button_preserves_gaps_and_tracks_the_current_surface() {
        let (w, h) = (112, 56);
        for (base, ink) in [(38.0, 240.0), (170.0, 8.0)] {
            let mut img = Rgb { w, h, px: vec![[8.0; 3]; w * h] };
            for y in 6..49 {
                for x in 0..w {
                    let gradient = base + x.min(w - 1 - x) as f32 * 0.34 + (y - 6) as f32 * 0.24;
                    let noise = ((x * 7 + y * 3) % 5) as f32 - 2.0;
                    let stroke = (14..41).contains(&y) && (x % 18 < 3 || ((y == 15 || y == 39) && x % 18 < 12));
                    img.px[y * w + x] = [if stroke { ink } else { gradient + noise }; 3];
                }
            }
            let face = observed_button_face(&img, (8, 13, 102, 45)).expect("graded surface");
            let at = |x, y| img.at(x, y);
            assert!(face.confirmed(at));
            assert!(face.ink_delta(43, 25, at) < 12.0, "visible hole");
            assert!(face.ink_delta(37, 25, at) > 26.0, "stroke");
            let recoloured = |x, y| img.at(x, y).map(|v| v + 8.0);
            assert!(face.confirmed(recoloured));
            assert!((face.colour(37, 25, recoloured)[0] - face.colour(37, 25, at)[0] - 8.0).abs() < 0.01);
            let covered = |x, y| if face.gaps.contains(&(x, y)) { [ink; 3] } else { at(x, y) };
            assert!(!face.confirmed(covered));
        }
    }

    #[test]
    fn shaded_face_needs_two_matching_exposed_rows() {
        let mut img = Rgb { w: 80, h: 44, px: vec![[9.0; 3]; 80 * 44] };
        for y in 6..36 {
            for x in 0..80 {
                let letter = (11..32).contains(&y) && (x % 14 < 3);
                img.px[y * 80 + x] = if letter { [12.0; 3] } else { [120.0 + x.min(79 - x) as f32; 3] };
            }
        }
        let rect = (6, 10, 76, 33);
        let face = observed_button_face(&img, rect).unwrap();
        let area = face.area;
        assert!(area.1 <= 11 && area.3 >= 32 && area.1 >= 6 && area.3 <= 36);
        assert_eq!(face.colour(42, 24, |x, y| img.at(x, y)), [157.0; 3]);
        for y in 32..36 {
            img.px[y * 80 + 40] = [12.0; 3];
        }
        assert_eq!(observed_button_face(&img, (6, 10, 76, 37)).unwrap().area.3, 36);
        for pixel in &mut img.px[22 * 80..] {
            pixel[0] += 45.0;
        }
        assert!(observed_button_face(&img, rect).is_none());
    }

    /// `ground` の上に、太さ 4 px の線の「字」（縦線・横線・斜めの線）を `ink` で 1 行に描く。線のすぐ外の 1 px は半分、
    /// その外の 1 px は 3% だけ混ざる（なめらかな縁と、縮めた絵の薄いにじみ）。`bold` は線の太さに足す幅の半分（px）、
    /// `halo` は、線の縁からの距離で決まる光・にじみの色と濃さ。返すのは、描いた絵と、字の無い絵。
    fn written(
        ground: impl Fn(usize, usize) -> [f32; 3],
        ink: [f32; 3],
        bold: f32,
        halo: impl Fn(usize, usize, f32) -> ([f32; 3], f32),
    ) -> (Rgb, Rgb, Bx) {
        let (w, h) = (360usize, 100usize);
        let line = (40usize, 32usize, 296usize, 66usize);
        // 字の線の中心からの距離（1 文字は 32 px 幅、高さは y 36..62）
        let away = |x: usize, y: usize| {
            let (u, v) = (((x - 40) % 32) as f32 + 0.5, y as f32 + 0.5);
            let to = |a: (f32, f32), b: (f32, f32)| {
                let (dx, dy) = (b.0 - a.0, b.1 - a.1);
                let t = (((u - a.0) * dx + (v - a.1) * dy) / (dx * dx + dy * dy)).clamp(0.0, 1.0);
                ((u - a.0 - t * dx).powi(2) + (v - a.1 - t * dy).powi(2)).sqrt()
            };
            let strokes: [&[((f32, f32), (f32, f32))]; 3] = [
                &[((6.0, 38.0), (6.0, 60.0)), ((6.0, 38.0), (22.0, 38.0)), ((6.0, 49.0), (20.0, 49.0))],
                &[((5.0, 60.0), (14.0, 38.0)), ((14.0, 38.0), (23.0, 60.0)), ((9.0, 52.0), (19.0, 52.0))],
                &[((6.0, 38.0), (6.0, 60.0)), ((22.0, 38.0), (22.0, 60.0)), ((6.0, 60.0), (22.0, 60.0))],
            ];
            strokes[(x - 40) / 32 % 3].iter().map(|&(a, b)| to(a, b)).fold(f32::MAX, f32::min)
        };
        let clean: Vec<[f32; 3]> = (0..w * h).map(|i| ground(i % w, i / w).map(f32::round)).collect();
        let px = (0..w * h).map(|i| {
            let (x, y) = (i % w, i / w);
            let d = if (40..296).contains(&x) { away(x, y) - bold } else { f32::MAX };
            let a = if d < 2.0 { 1.0 } else if d < 3.0 { 0.5 } else if d < 4.0 { 0.03 } else { 0.0 };
            let (light, b) = halo(x, y, d - 2.0);
            [0, 1, 2].map(|c| {
                let under = clean[i][c] + b * (light[c] - clean[i][c]);
                (under + a * (ink[c] - under)).round().clamp(0.0, 255.0)
            })
        });
        (Rgb { w, h, px: px.collect() }, Rgb { w, h, px: clean }, line)
    }

    /// 消したあとの絵と、字の無い絵の差（いちばん大きい色）: 8 を超える画素の割合（行の箱の中。%）と、最大
    fn trace(ground: impl Fn(usize, usize) -> [f32; 3], ink: [f32; 3]) -> (f32, f32, bool) {
        left_over(written(ground, ink, 0.0, |_, _, _| ([0.0; 3], 0.0)), true)
    }

    fn left_over((img, clean, line): (Rgb, Rgb, Bx), button: bool) -> (f32, f32, bool) {
        let c = clear_lines(&img, line, &[line], 3, button);
        let (mut n, mut over, mut most) = (0, 0, 0.0f32);
        for y in line.1..line.3 {
            for x in line.0..line.2 {
                let d = colour_diff(c.out.at(x, y), clean.at(x, y));
                (n, over, most) = (n + 1, over + usize::from(d > 8.0), most.max(d));
            }
        }
        (over as f32 * 100.0 / n as f32, most, c.face.is_some())
    }

    /// 斜めに通る光の筋（ぼけた縁）が 2 本ある、なめらかな絵
    fn rays(x: usize, y: usize) -> [f32; 3] {
        let along = x as f32 + 0.9 * y as f32;
        let band = |at: f32, half: f32| (1.0 - ((along - at).abs() - half).max(0.0) / 14.0).clamp(0.0, 1.0);
        let light = band(150.0, 14.0) + 0.7 * band(290.0, 10.0);
        [110.0 + 30.0 * light, 80.0 + 34.0 * light, 45.0 + 30.0 * light]
    }

    #[test]
    fn no_trace_of_the_letters_is_left_where_bands_of_colour_cross_the_line() {
        // 光の筋・水の色の帯のある絵の上の字（2026-12-24、開始の画面の舟の絵）: 筋を字と取り違えて塊ごと塗り直し、
        // また、筋の中の字を筋の外の地の色で塗って、字の形がうっすら残っていた
        for ink in [[250.0; 3], [20.0, 24.0, 30.0]] {
            let (over, most, _) = trace(rays, ink);
            assert!(over < 2.0 && most < 24.0, "字の色 {ink:?}: 8 超 {over:.1}% 最大 {most}");
        }
    }

    /// `written` の行のすぐ下に、同じ字の行をもう 1 つ重ねた絵（消す行の箱に、下の行の字の頭が 4 px 入る）
    fn two_rows(ground: impl Fn(usize, usize) -> [f32; 3], ink: [f32; 3]) -> (Rgb, Rgb, Bx) {
        let (mut img, mut clean, (x0, y0, x1, _)) = written(&ground, ink, 0.0, |_, _, _| ([0.0; 3], 0.0));
        let w = img.w;
        for y in 66..98 {
            for x in 0..w {
                let (now, before) = (img.at(x, y - 32), clean.at(x, y - 32));
                if colour_diff(now, before) > 2.0 {
                    img.px[y * w + x] = now;
                    clean.px[y * w + x] = now;
                }
            }
        }
        (img, clean, (x0, y0, x1, 72))
    }

    #[test]
    fn the_row_right_below_keeps_its_heads() {
        // 行の間の狭い 2 行（「TURN 156/500」と、訳さない「900 AD」）: 上の行だけを消すと、下の行の字の頭が欠けていた
        let hills = |x: usize, y: usize| {
            let light = 14.0 * (x as f32 / 41.0).sin() + 0.12 * y as f32;
            [60.0 + light, 74.0 + 1.2 * light, 96.0 + 0.8 * light]
        };
        for (name, ground) in [("平ら", (|_, _| [16.0, 22.0, 34.0]) as fn(usize, usize) -> [f32; 3]), ("絵", hills)] {
            let (img, clean, line) = two_rows(ground, [236.0; 3]);
            let c = clear_lines(&img, line, &[line], 4, false);
            let lost = |rows: std::ops::Range<usize>| {
                let at = rows.flat_map(|y| (0..img.w).map(move |x| (x, y)));
                at.filter(|&(x, y)| colour_diff(c.out.at(x, y), clean.at(x, y)) > 24.0).count()
            };
            assert!(lost(67..100) == 0, "{name}: 下の行の {} 画素を消した", lost(67..100));
            assert!(lost(0..64) < 20, "{name}: 消す行に {} 画素残った", lost(0..64));
        }
    }

    #[test]
    fn a_dark_band_right_below_a_bright_label_does_not_bleed_in() {
        // 明るい札のすぐ下に黒い帯（「AdChoices」。札の色は途中で少し変わる）: 帯の色を字の下の地と取り違え、
        // 札の白を縁取りとみなして、消した所に帯の黒がにじんでいた
        let label = |x: usize| if x < 150 { [250.0, 247.0, 240.0] } else { [232.0, 230.0, 224.0] };
        let ground = |x: usize, y: usize| if y < 67 { label(x) } else { [32.0; 3] };
        let (mut img, _, (x0, y0, x1, y1)) = written(ground, [66.0; 3], 1.0, |_, _, _| ([0.0; 3], 0.0));
        // 推し量る範囲は、札の上の端から、帯に 19 px 入った所まで
        let cut = 26;
        img.px = img.px[cut * img.w..86 * img.w].to_vec();
        img.h = 86 - cut;
        let line = (x0, y0 - cut, x1, y1 - cut);
        let c = clear_lines(&img, line, &[line], 3, false);
        let label = (line.1..line.3).flat_map(|y| (line.0..line.2).map(move |x| (x, y)));
        let dark = label.filter(|&(x, y)| c.out.at(x, y)[1] < 180.0).count();
        assert!(dark < 20, "消した所の {dark} 画素が黒い");
    }

    #[test]
    fn a_picture_with_even_rows_above_and_below_is_not_a_button() {
        // 上と下の行だけがなめらかで、間に別の色の広がりがある絵: 上下の行から色を作ると、広がりが字と一緒に消える
        let water = |x: usize, y: usize| {
            let (u, v) = ((x as f32 - 168.0) / 52.0, (y as f32 - 48.0) / 14.0);
            let light = ((1.7 - (u * u + v * v).sqrt()) * 1.6).clamp(0.0, 1.0);
            [120.0 + 26.0 * light, 90.0 + 26.0 * light, 50.0 + 24.0 * light]
        };
        let (over, most, button) = trace(water, [250.0; 3]);
        assert!(!button);
        assert!(over < 5.0 && most < 24.0, "8 超 {over:.1}% 最大 {most}");
    }

    #[test]
    fn the_faint_rim_of_the_letters_goes_too_on_an_even_ground() {
        // 平らな地・ゆるい陰影のボタンの面: 薄いにじみ（地と 5 ほどの差）まで消す
        for slope in [0.0, 0.15] {
            let (over, most, button) = trace(|x, y| [60.0 + slope * (x / 4 + y) as f32; 3], [240.0; 3]);
            assert!(button, "陰影 {slope}");
            assert!(over == 0.0 && most <= 3.0, "陰影 {slope}: 8 超 {over:.1}% 最大 {most}");
        }
    }

    #[test]
    fn heavy_letters_beside_an_edge_of_their_own_colour_are_erased_whole() {
        // 白いボタンいっぱいの極太の暗い字（Stick Fight の BACK）: 線が太い所は、外の暗い地と同じ色に見える。下の縁も
        // 消す所に入るが、そのために字まで面の色で塗らなくなると、白い面に灰色の汚れが残る
        let button = |_: usize, y: usize| if (24..71).contains(&y) { [252.0; 3] } else { [58.0; 3] };
        let scene = written(button, [58.0; 3], 4.0, |_, _, _| ([0.0; 3], 0.0));
        let (over, most, _) = left_over(scene, false);
        assert!(over == 0.0, "8 超 {over:.1}% 最大 {most}");
    }

    #[test]
    fn the_light_around_glowing_letters_is_not_the_ground() {
        // 暗い地の上の光る字（Cleanfall）: 光は行の外にも見えるが、どの字のまわりも囲んでいる
        let glow = |_: usize, _: usize, d: f32| ([170.0, 40.0, 160.0], (0.8 - d.max(0.0) / 11.0).clamp(0.0, 1.0));
        let (over, most, _) = left_over(written(|_, _| [12.0, 4.0, 14.0], [250.0; 3], 0.0, glow), true);
        assert!(over < 1.0, "8 超 {over:.1}% 最大 {most}");
    }

    #[test]
    fn the_ripples_of_a_jpeg_beside_the_letters_are_not_a_picture() {
        // 灰色の紙の JPEG: 字のすぐ外 4 px ほどに、地より明るい・暗い点が交じる
        let ripple = |x: usize, y: usize, d: f32| match d {
            d if d < 4.0 && (x * 7 + y * 5) % 11 < 3 => ([255.0; 3], 0.6),
            d if d < 4.0 && (x * 3 + y * 7) % 13 < 3 => ([200.0; 3], 0.3),
            _ => ([0.0; 3], 0.0),
        };
        let (over, most, _) = left_over(written(|_, _| [232.0; 3], [30.0; 3], 0.0, ripple), true);
        assert!(over < 1.0, "8 超 {over:.1}% 最大 {most}");
    }

    #[test]
    fn dilation_fills_a_disc_around_every_pixel() {
        let (w, h) = (41usize, 23usize);
        let mut seed = 7u32;
        let m: Vec<u8> = (0..w * h)
            .map(|_| {
                seed = seed.wrapping_mul(1_103_515_245).wrapping_add(12345);
                u8::from((seed >> 16) % 23 == 0)
            })
            .collect();
        for r in 0..8usize {
            let near = |x: usize, y: usize| {
                let (dx, dy) = ((0..w * h).filter(|&i| m[i] != 0)).map(|i| (x.abs_diff(i % w), y.abs_diff(i / w))).min_by_key(|(dx, dy)| dx * dx + dy * dy).unwrap();
                dx * dx + dy * dy <= r * r + r
            };
            let expect: Vec<u8> = (0..w * h).map(|i| if r == 0 { m[i] } else { u8::from(near(i % w, i / w)) }).collect();
            assert_eq!(dilate(&m, w, h, r), expect, "r={r}");
        }
    }

    #[test]
    fn the_shade_under_a_word_of_code_stays() {
        // 平らな地の上の文の、一部の語だけに敷いた下地（行内のコード）: 字と一緒に消さず、縁まで残す
        let shade = |x: usize, y: usize| if (100..198).contains(&x) && (28..70).contains(&y) { [44.0; 3] } else { [26.0; 3] };
        let (over, most, _) = trace(shade, [235.0; 3]);
        assert!(over < 1.0, "8 超 {over:.1}% 最大 {most}");
    }

    /// 粒のある灰色の地に、白い縦線の「文字」と、線から 2 px の薄い画素（地より 20 明るい: 粒の 3σ より小さく 1.5σ より大きい。縁取りの外側のように、
    /// マスクを 1 px 広げても届かない所）。部品の箱（inner）の中、行の箱の外に青いアイコン
    fn scene() -> (Rgb, Bx, Bx) {
        let (w, h) = (80, 30);
        let mut seed = 12345u32;
        let px = (0..w * h)
            .map(|i| {
                seed = seed.wrapping_mul(1_103_515_245).wrapping_add(12345);
                let n = ((seed >> 16) % 25) as f32 - 12.0;
                let (x, y) = (i % w, i / w);
                let text = (30..60).contains(&x) && (10..20).contains(&y);
                if text && x % 4 == 0 {
                    [255.0; 3]
                } else if text && x % 4 == 2 {
                    [148.0; 3]
                } else if (8..16).contains(&x) && (11..19).contains(&y) {
                    [215.0, 120.0, 0.0]
                } else {
                    [128.0 + n; 3]
                }
            })
            .collect();
        (Rgb { w, h, px }, (6, 8, 62, 22), (29, 9, 61, 21))
    }

    /// 一覧の項目: 明るい紙（230）の上の、少し暗い帯（205。y 10..50）に、暗い縦線の「字」（x 20..80、y 22..42 と、
    /// その下の行の頭が帯の下端まで）。字の箱は帯より背が高く、上下が紙にかかる
    fn bar() -> (Rgb, Bx, Vec<Bx>) {
        let (w, h) = (120, 60);
        let px = (0..w * h)
            .map(|i| {
                let (x, y) = (i % w, i / w);
                let on_bar = (10..50).contains(&y);
                let text = (20..80).contains(&x) && (18..46).contains(&y) && x % 5 < 2;
                if text {
                    [40.0, 45.0, 50.0]
                } else if on_bar {
                    [185.0, 203.0, 213.0]
                } else {
                    [202.0, 222.0, 230.0]
                }
            })
            .collect();
        (Rgb { w, h, px }, (16, 6, 84, 56), vec![(20, 18, 80, 46)])
    }

    #[test]
    fn text_on_a_picture_is_found_by_its_own_colour() {
        // 明るさがばらばらの暗い地（絵）の上の白い「字」: 面の当てはめでは拾えないが、字の色からは拾える
        let (w, h) = (160usize, 40usize);
        let px: Vec<[f32; 3]> = (0..w * h)
            .map(|i| {
                let (x, y) = (i % w, i / w);
                let text = (20..140).contains(&x) && (12..28).contains(&y) && x % 5 < 2;
                if text {
                    [250.0; 3]
                } else {
                    let v = ((x * 37 + y * 91) % 97) as f32 * 1.4;
                    [v + 10.0, v * 0.6 + 20.0, 60.0 - v * 0.3]
                }
            })
            .collect();
        let img = Rgb { w, h, px };
        let glyphs = (12..28).flat_map(|y| (20..140).filter(|x| x % 5 < 2).map(move |x| y * w + x)).count();
        let m = text_colour_mask(&img, &[(18, 10, 142, 30)]).expect("mask");
        assert_eq!(m.iter().filter(|&&v| v != 0).count(), glyphs);
        // 字の無い所では決めない
        assert!(text_colour_mask(&img, &[(0, 0, 160, 8)]).is_none());
    }

    #[test]
    fn dark_text_over_a_picture_with_bright_patches_is_not_taken_for_the_bright_patches() {
        // 動画の上の暗い字幕（2026-12-16、黄色い服と顔の上の「HERE'S TO SENIOR」）: 箱の中は、暗い字・明るい黄色・
        // 中くらいの肌。明るさの中央は肌に寄り、明るい側の方が中央から遠いので、前は黄色を字の色とみなし、字でなく
        // 周りの黄色を消していた（字がそのまま訳の下に残った）。黄色は箱の外にも広がり、字の色は箱の外にほとんど無い
        let (w, h) = (160usize, 40usize);
        let letter = |x: usize, y: usize| (20..140).contains(&x) && (12..28).contains(&y) && x % 6 < 2;
        let px: Vec<[f32; 3]> = (0..w * h)
            .map(|i| {
                let (x, y) = (i % w, i / w);
                let t = ((x * 37 + y * 91) % 11) as f32;
                if letter(x, y) {
                    [25.0 + t, 40.0 + t, 66.0 + t]
                } else if x < 60 {
                    [80.0 + t, 165.0 + t, 230.0]
                } else {
                    [70.0 + t, 85.0 + t, 140.0 + t]
                }
            })
            .collect();
        let img = Rgb { w, h, px };
        let m = text_colour_mask(&img, &[(18, 10, 142, 30)]).expect("mask");
        let (mut on_letters, mut off_letters) = (0, 0);
        for y in 0..h {
            for x in 0..w {
                if m[y * w + x] == 0 {
                    continue;
                }
                if letter(x, y) {
                    on_letters += 1;
                } else {
                    off_letters += 1;
                }
            }
        }
        let letters = (0..w * h).filter(|i| letter(i % w, i / w)).count();
        assert!(on_letters * 10 >= letters * 9, "字 {on_letters}/{letters}");
        assert!(off_letters * 10 <= letters, "字でない所 {off_letters}");
    }

    #[test]
    fn the_ground_is_the_face_beside_the_glyphs_not_the_face_at_the_edge() {
        let (img, inner, lines) = bar();
        let count = |m: &[u8]| m.iter().filter(|&&v| v != 0).count();
        let glyphs = (18..46).flat_map(|y| (20..80).filter(|x| x % 5 < 2).map(move |x| y * 120 + x)).count();
        // 箱だけが手がかりでも（縁は紙、箱の上下も紙）、地は字のすぐ左右の色（帯）になる
        let (m, _, _, _) = residual_mask(&img, inner);
        assert_eq!(count(&m), glyphs);
        // 行の箱を渡す: 字だけが残る。帯の上下の紙も字に数えない
        let (m, plane, _, _) = residual_mask_lines(&img, inner, &lines);
        assert_eq!(count(&m), glyphs);
        let bg = plane_at(&plane, 50, 30);
        assert!(dist(bg, [185.0, 203.0, 213.0]) < 3.0, "{bg:?}");
        // 消したあとの字の所は、帯の色
        let e = erase_with(&img, inner, 1, Hint::Lines(&lines, 2));
        assert!(dist(e.out.at(21, 30), [185.0, 203.0, 213.0]) < 6.0, "{:?}", e.out.at(21, 30));
        assert!(dist(e.out.at(50, 5), [202.0, 222.0, 230.0]) < 1.0);
    }

    #[test]
    fn bright_text_on_a_dark_bar_stays_text_when_the_page_is_bright_too() {
        // 白い紙の上の暗い帯に白い字: 字は紙と同じ色だが、紙とつながっていないので字のまま
        let (mut img, inner, lines) = bar();
        for (i, p) in img.px.iter_mut().enumerate() {
            let (x, y) = (i % 120, i / 120);
            let text = (20..80).contains(&x) && (18..46).contains(&y) && x % 5 < 2;
            *p = if text {
                [250.0; 3]
            } else if (10..50).contains(&y) {
                [60.0, 50.0, 40.0]
            } else {
                [250.0; 3]
            };
        }
        let (m, _, _, _) = residual_mask_lines(&img, inner, &lines);
        let glyphs = (18..46).flat_map(|y| (20..80).filter(|x| x % 5 < 2).map(move |x| y * 120 + x)).count();
        assert_eq!(m.iter().filter(|&&v| v != 0).count(), glyphs);
    }

    #[test]
    fn keeps_what_does_not_touch_the_lines_and_takes_the_faint_edge() {
        let (img, inner, line) = scene();
        let halo = |e: &Erased| {
            let all: Vec<usize> = (0..img.w * img.h)
                .filter(|&i| (30..60).contains(&(i % img.w)) && (10..20).contains(&(i / img.w)) && i % img.w % 4 == 2)
                .collect();
            all.iter().filter(|&&i| e.mask[i] != 0).count() as f32 / all.len() as f32
        };
        let icon = |e: &Erased| (11..19).flat_map(|y| (8..16).map(move |x| y * 80 + x)).any(|i| e.mask[i] != 0);
        // 箱だけが手がかりだと、アイコンも消し、薄い縁は粒に紛れて半分も取れない
        let before = erase(&img, inner, 1);
        assert!(icon(&before));
        assert!(halo(&before) < 0.5, "薄い縁: {}", halo(&before));
        // 行の箱を渡すと、アイコンは残し、薄い縁まで消す
        let after = erase_with(&img, inner, 1, Hint::Lines(&[line], 2));
        assert!(!icon(&after));
        assert!(halo(&after) > 0.9, "薄い縁: {}", halo(&after));
    }
}
