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
        let (x0, y0, x1, y1) = clip(b, 2);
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
    let ri = r as i64;
    let offs: Vec<(i64, i64)> = (-ri..=ri)
        .flat_map(|dy| (-ri..=ri).map(move |dx| (dx, dy)))
        .filter(|(dx, dy)| dx * dx + dy * dy <= ri * ri + ri)
        .collect();
    let mut out = vec![0u8; w * h];
    for y in 0..h as i64 {
        for x in 0..w as i64 {
            if m[(y * w as i64 + x) as usize] == 0 {
                continue;
            }
            for &(dx, dy) in &offs {
                let (nx, ny) = (x + dx, y + dy);
                if nx >= 0 && ny >= 0 && nx < w as i64 && ny < h as i64 {
                    out[(ny * w as i64 + nx) as usize] = 1;
                }
            }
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
    let luma = |p: [f32; 3]| 0.114 * p[0] + 0.587 * p[1] + 0.299 * p[2];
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
                    s += luma(img.at(x + dx - 1, y + dy - 1));
                }
            }
            let v = luma(img.at(x, y)) - s / 9.0;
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
    let (w, h) = (img.w, img.h);
    let (m_res, pl, sigma, res) = match hint {
        Hint::Lines(lines, _) => residual_mask_lines(img, inner, lines),
        _ => residual_mask(img, inner),
    };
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
            let edge = dilate(&m, w, h, near);
            let low = (1.5 * sigma).max(6.0);
            for i in 0..w * h {
                if edge[i] != 0 && res[i] > low {
                    m[i] = 1;
                }
            }
        }
        m
    };
    let m = dilate(&m, w, h, dil);
    let (grain, cv) = band_texture(img, &m);
    let class = classify(sigma, grain, cv);
    let mut out = fill(img, &m, class, &pl, grain);
    if matches!(hint, Hint::Lines(..) | Hint::Only(_)) {
        restore_smooth_rows(w, h, inner, &m, |i| img.px[i], |i, colour| out.px[i] = colour);
    }
    Erased { out, mask: m, class, sigma, plane: pl, grain }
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

/// The 8-connected components of `m` that overlap `k` somewhere. Unlike cutting `m` pixel by pixel, a glyph
/// stays whole when `k` misses part of it.
pub fn touching(m: &[u8], k: &[u8], w: usize, h: usize) -> Vec<u8> {
    let mut out = vec![0u8; w * h];
    let mut seen = vec![false; w * h];
    let (mut comp, mut stack) = (Vec::new(), Vec::new());
    for s0 in 0..w * h {
        if m[s0] == 0 || seen[s0] {
            continue;
        }
        comp.clear();
        stack.push(s0);
        seen[s0] = true;
        let mut hit = false;
        while let Some(i) = stack.pop() {
            comp.push(i);
            hit |= k[i] != 0;
            let (x, y) = ((i % w) as i64, (i / w) as i64);
            for dy in -1..=1 {
                for dx in -1..=1 {
                    let (nx, ny) = (x + dx, y + dy);
                    if nx >= 0 && ny >= 0 && nx < w as i64 && ny < h as i64 {
                        let j = ny as usize * w + nx as usize;
                        if m[j] != 0 && !seen[j] {
                            seen[j] = true;
                            stack.push(j);
                        }
                    }
                }
            }
        }
        if hit {
            comp.iter().for_each(|&i| out[i] = 1);
        }
    }
    out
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
