//! 訳の地（architecture-next §17.2）: 元の字を隠す層。和文（透明な地に字だけ）とは別の層にして、背景が変わったら
//! 地だけを作り直す（和文は描き直さない）。
//! - 形（`shape`）: 四角（和文の行の四角まで不透明）・柔らかい縁（元の字の形に沿って、縁を数 px かけて透明へ）・
//!   刷毛（字の並びに沿って塗ったような帯）・札（四角と同じく塗り、和文の行ごとに角のある半透明の札を重ねる。札は
//!   和文の層に描く: look/render.rs）。地を作り直しても形は替えない（替わるときに跳ねないように）
//! - すぐの地（`quick`）: 今の絵の字の所を、周りの地の画素の平均で埋める（積分画像で、毎フレームでも軽い）
//! - じっくりの地（`careful`）: 今の消す処理（面・push-pull・粒）で、最初と同じマスクを埋める
use super::erase::{self, dilate, Bx, Rgb};

/// 地の形（操作パネルで選ぶ）。
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Shape {
    /// 元の字と和文の行の四角を塗る（前の作り）
    Rect,
    /// 元の字の形に沿って塗り、縁を透明へなじませる（標準）
    Soft,
    /// 字の並びに沿って刷毛で塗ったような帯（縁は少し不揃い、行の端は細く）
    Brush,
    /// 札: 地は四角と同じ（元の字と札の四角を不透明に、ぼかさない）。和文の行ごとに、文字の幅ぴったりの角のある
    /// 半透明の札を和文の層に描く（縁なし。白い札に黒い字・黒い札に白い字）
    Slip(Slip),
}

/// 札の色（設定 `slip_tone`）。
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum SlipTone {
    /// 字の色の逆（明るい字なら黒い札、暗い字なら白い札）。字の色は元のまま（標準）
    Auto,
    /// 黒い札に白い字
    Dark,
    /// 白い札に黒い字
    Light,
}

impl SlipTone {
    pub fn from_name(s: &str) -> Option<SlipTone> {
        match s {
            "auto" => Some(SlipTone::Auto),
            "dark" => Some(SlipTone::Dark),
            "light" => Some(SlipTone::Light),
            _ => None,
        }
    }
}

/// 札の設定（`shape = "slip"` のとき）。
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct Slip {
    pub tone: SlipTone,
    /// 札の不透明度（百分率。設定 `slip_opacity` の 0.2〜0.95 を 20〜95 に）
    pub opacity: u8,
}

impl Default for Slip {
    fn default() -> Self {
        Slip { tone: SlipTone::Auto, opacity: 60 }
    }
}

/// 札の黒・白（RGB）。真っ黒・真っ白にはしない（待ちの矩形 look/veil.rs と同じ）。
pub const SLIP_DARK: [u8; 3] = [22, 24, 30];
pub const SLIP_LIGHT: [u8; 3] = [236, 239, 244];

/// 札の色を決める: 黒い札か（true）白い札か、字の色。`fg` と答えの字の色は BGR（0〜255。描き手の字の色と同じ並び）。
/// 自動は字の明るさの逆の札にし、字の色は元のまま。黒・白を選んだときは、字を札と逆の色にする（読めるように）。
pub fn slip_colours(tone: SlipTone, fg: [f32; 3]) -> (bool, [f32; 3]) {
    let luma = (0.0722 * fg[0] + 0.7152 * fg[1] + 0.2126 * fg[2]) / 255.0;
    let to_f = |[r, g, b]: [u8; 3]| [b, g, r].map(f32::from);
    match tone {
        SlipTone::Auto => (luma >= 0.5, fg),
        SlipTone::Dark => (true, to_f(SLIP_LIGHT)),
        SlipTone::Light => (false, to_f(SLIP_DARK)),
    }
}

/// 札の四角（取り込んだ範囲の座標。和文の行ごと）。`lines` は和文の行の箱（block::line_boxes。em 箱 + 2 px）。
/// 左右に `pad_x`、上下に `pad_y` だけ広げ、上の札と重なる所は下の札の上端を削る（重なった所が濃くならないように）。
/// 位置は整数の px なので、角も辺もにじまない。
pub fn slip_boxes(lines: &[Bx], w: usize, h: usize, pad_x: usize, pad_y: usize) -> Vec<Bx> {
    let mut out: Vec<Bx> = Vec::with_capacity(lines.len());
    let mut sorted = lines.to_vec();
    sorted.sort_by_key(|b| (b.1, b.0));
    for (x0, y0, x1, y1) in sorted {
        if x1 <= x0 || y1 <= y0 {
            continue;
        }
        let (x0, x1) = (x0.saturating_sub(pad_x), (x1 + pad_x).min(w));
        let mut y0 = y0.saturating_sub(pad_y);
        let y1 = (y1 + pad_y).min(h);
        // 横に重なる、上にある札の下端より下から始める
        for p in &out {
            if p.0 < x1 && x0 < p.2 && p.1 <= y0 && y0 < p.3 {
                y0 = p.3;
            }
        }
        if y0 < y1 && x0 < x1 {
            out.push((x0, y0, x1, y1));
        }
    }
    out
}

/// 地を作り直すのに要る物（最初に描いたときに決める）。座標は取り込んだ範囲（w x h）の中。
#[derive(Clone)]
pub struct Recipe {
    pub(crate) face: Option<erase::ButtonFace>,
    pub oriented: Option<super::oriented::Spec>,
    pub w: usize,
    pub h: usize,
    /// 地の形（0〜255 の不透明度）
    pub shape: Vec<u8>,
    /// 元の字のマスク（1 = 字。作り直すときに埋める所）
    pub mask: Vec<u8>,
    /// 元の文字の箱と、背景を推し量る範囲（じっくりの地は、最初と同じ範囲で消す）
    pub inner: Bx,
    pub analysis: Bx,
    /// 文字の大きさ（px。すぐの地のぼかしの半径を決める）
    pub em: f32,
}

/// 地の形を作る材料。座標は取り込んだ範囲（w x h）の中。
pub struct ShapeInput<'a> {
    pub w: usize,
    pub h: usize,
    /// 元の字のマスク（1 = 字）
    pub mask: &'a [u8],
    pub kind: Shape,
    /// 文字の大きさ（px）
    pub em: f32,
    /// 元の行の箱（刷毛の帯）
    pub lines: &'a [Bx],
    /// 和文の行の四角（四角の形のとき不透明にする）
    pub ja_boxes: &'a [Bx],
    /// 伸ばして描いた和文の外接矩形（四角の形のとき不透明にする）
    pub solid: Option<Bx>,
    /// ほかの行の文字の箱。自分の元の字のほかは透明にする（隣の行の英語を描き戻さない: §17.1）
    pub keep_out: &'a [Bx],
    /// 刷毛の揺らぎの種（同じ文なら同じ形）
    pub seed: u64,
}

/// 地の形（0〜255 の不透明度）。取り込んだ範囲は、訳を伸ばす先・移す先まで含むので字の何倍も広い。元の字と和文の四角の
/// 周りだけを計算する（その外はどの形でも透明）。
pub fn shape(i: &ShapeInput) -> Vec<u8> {
    let (w, h) = (i.w, i.h);
    if matches!(i.kind, Shape::Brush) {
        return shape_in(i); // 刷毛の帯は、行の箱の全体と、範囲の中の座標で決まる揺らぎで描く
    }
    // 四角と札では、和文の四角も不透明にする
    let squares: &[Bx] = if matches!(i.kind, Shape::Soft) { &[] } else { i.ja_boxes };
    let solid = i.solid.filter(|_| !matches!(i.kind, Shape::Soft));
    let marked = bounds(i.mask, w, h).into_iter().chain(squares.iter().copied()).chain(solid);
    let Some(b) = marked.reduce(|a, b| (a.0.min(b.0), a.1.min(b.1), a.2.max(b.2), a.3.max(b.3))) else {
        return vec![0; w * h];
    };
    // 字を太らせる 2 px と、柔らかい縁の幅（四角の縁取り 1 px はこれより狭い）まで
    let reach = 2 + feather(i.em).ceil() as usize + 1;
    let (x0, y0) = (b.0.saturating_sub(reach), b.1.saturating_sub(reach));
    let (x1, y1) = ((b.2 + reach).min(w), (b.3 + reach).min(h));
    if x0 >= x1 || y0 >= y1 {
        return vec![0; w * h];
    }
    let (cw, ch) = (x1 - x0, y1 - y0);
    let local = |b: &Bx| {
        let x = |v: usize| v.clamp(x0, x1) - x0;
        let y = |v: usize| v.clamp(y0, y1) - y0;
        (x(b.0), y(b.1), x(b.2), y(b.3))
    };
    let part = shape_in(&ShapeInput {
        w: cw,
        h: ch,
        mask: &(y0..y1).flat_map(|y| i.mask[y * w + x0..y * w + x1].iter().copied()).collect::<Vec<_>>(),
        ja_boxes: &i.ja_boxes.iter().map(local).collect::<Vec<_>>(),
        solid: i.solid.as_ref().map(local),
        keep_out: &i.keep_out.iter().map(local).collect::<Vec<_>>(),
        ..*i
    });
    let mut out = vec![0; w * h];
    for (y, row) in part.chunks_exact(cw).enumerate() {
        let at = (y + y0) * w + x0;
        out[at..at + cw].copy_from_slice(row);
    }
    out
}

/// `shape` の計算。範囲（w x h）の全部の画素を見る。
fn shape_in(i: &ShapeInput) -> Vec<u8> {
    let (w, h) = (i.w, i.h);
    // 元の字は、どの形でも縁の混ざった画素まで必ず塗る（地を作り直す範囲と同じ 2 px。四角の縁取りと、隣の箱から
    // 保護する自分の字の周囲にも使う）
    let own = dilate(i.mask, w, h, 2);
    let mut a: Vec<f32> = match i.kind {
        // 札は、札の四角（`ja_boxes` に札の四角が来る）を不透明にする。札の下は地の色で塗った面になる
        Shape::Rect | Shape::Slip(_) => {
            let mut m = own.clone();
            for b in i.ja_boxes.iter().chain(i.solid.as_ref()) {
                fill_box(&mut m, w, h, *b);
            }
            // 1 px だけ半分の濃さで縁取る（前の作りと同じ）。札は縁なし（札の外に薄い縁を出さない）
            let outer = if matches!(i.kind, Shape::Slip(_)) { m.clone() } else { dilate(&m, w, h, 1) };
            (0..w * h)
                .map(|k| {
                    if m[k] != 0 {
                        1.0
                    } else if outer[k] != 0 {
                        0.5
                    } else {
                        0.0
                    }
                })
                .collect()
        }
        Shape::Soft => soft(&own, w, h, i.em),
        Shape::Brush => {
            let mut a = brush(w, h, i.lines, i.em, i.seed);
            // 帯から出た字（g・y の下・大きな記号）も覆う
            for (x, s) in a.iter_mut().zip(soft(&own, w, h, i.em)) {
                *x = x.max(s);
            }
            a
        }
    };
    for &(x0, y0, x1, y1) in i.keep_out {
        for y in y0..y1.min(h) {
            for x in x0..x1.min(w) {
                if own[y * w + x] == 0 {
                    a[y * w + x] = 0.0;
                }
            }
        }
    }
    a.iter().map(|v| (v.clamp(0.0, 1.0) * 255.0).round() as u8).collect()
}

/// 柔らかい縁の幅（px）。
fn feather(em: f32) -> f32 {
    (0.30 * em).clamp(7.0, 18.0)
}

fn fill_box(m: &mut [u8], w: usize, h: usize, (x0, y0, x1, y1): Bx) {
    for y in y0..y1.min(h) {
        for x in x0..x1.min(w) {
            m[y * w + x] = 1;
        }
    }
}

fn soft(own: &[u8], w: usize, h: usize, em: f32) -> Vec<f32> {
    let feather = feather(em);
    distance(own, w, h, feather + 1.0)
        .into_iter()
        .map(|d| {
            let t = (d / feather).min(1.0);
            1.0 - t * t * (3.0 - 2.0 * t)
        })
        .collect()
}

/// `core` の画素からの距離（px、`cap` で打ち切り）。前後 2 回なめる面取りの距離（縦横 1、斜め 1.41）。
fn distance(core: &[u8], w: usize, h: usize, cap: f32) -> Vec<f32> {
    let mut d: Vec<f32> = core.iter().map(|&c| if c != 0 { 0.0 } else { cap }).collect();
    const DIAG: f32 = std::f32::consts::SQRT_2;
    for y in 0..h {
        for x in 0..w {
            let i = y * w + x;
            let mut v = d[i];
            if x > 0 {
                v = v.min(d[i - 1] + 1.0);
            }
            if y > 0 {
                v = v.min(d[i - w] + 1.0);
                if x > 0 {
                    v = v.min(d[i - w - 1] + DIAG);
                }
                if x + 1 < w {
                    v = v.min(d[i - w + 1] + DIAG);
                }
            }
            d[i] = v;
        }
    }
    for y in (0..h).rev() {
        for x in (0..w).rev() {
            let i = y * w + x;
            let mut v = d[i];
            if x + 1 < w {
                v = v.min(d[i + 1] + 1.0);
            }
            if y + 1 < h {
                v = v.min(d[i + w] + 1.0);
                if x + 1 < w {
                    v = v.min(d[i + w + 1] + DIAG);
                }
                if x > 0 {
                    v = v.min(d[i + w - 1] + DIAG);
                }
            }
            d[i] = v;
        }
    }
    d
}

/// 刷毛: 行ごとに、字の並びに沿った帯を 1 本。縁は少しうねり（上と下で別に）、行の端は筆の入りと抜けのように
/// 細くなる。派手にしない（うねりは帯の高さの 1 割ほど、縁は 1.5 px でなじませる）。
fn brush(w: usize, h: usize, lines: &[Bx], em: f32, seed: u64) -> Vec<f32> {
    let mut a = vec![0.0f32; w * h];
    let mut rng = seed | 1;
    let mut phase = || {
        rng ^= rng << 13;
        rng ^= rng >> 7;
        rng ^= rng << 17;
        (rng % 6283) as f32 / 1000.0
    };
    for &(x0, y0, x1, y1) in lines {
        if x1 <= x0 || y1 <= y0 {
            continue;
        }
        let (p1, p2, p3, p4) = (phase(), phase(), phase(), phase());
        let cy = (y0 + y1) as f32 / 2.0;
        let half = (y1 - y0) as f32 * 0.55 + 0.08 * em;
        let (left, right) = (x0 as f32 - 0.35 * em, x1 as f32 + 0.35 * em);
        let taper = (0.7 * em).max(4.0);
        let xs = (left.floor().max(0.0) as usize)..(right.ceil() as usize).min(w);
        for x in xs {
            let fx = x as f32;
            // 端からの距離で細くする（入りと抜け）
            let end = ((fx - left).min(right - fx) / taper).clamp(0.0, 1.0);
            let thick = half * (0.35 + 0.65 * end.sqrt());
            let wave = |p: f32, q: f32| 0.07 * (fx / (1.9 * em) + p).sin() + 0.04 * (fx / (0.7 * em) + q).sin();
            let (top, bottom) = (thick * (1.0 + wave(p1, p2)), thick * (1.0 + wave(p3, p4)));
            let mid = cy + 0.04 * half * (fx / (3.1 * em) + p1).sin();
            let ys = ((mid - top - 2.0).floor().max(0.0) as usize)..((mid + bottom + 2.0).ceil() as usize).min(h);
            for y in ys {
                let dy = y as f32 + 0.5 - mid;
                let edge = if dy < 0.0 { top + dy } else { bottom - dy };
                let v = (edge / 1.5 + 0.5).clamp(0.0, 1.0);
                let k = y * w + x;
                a[k] = a[k].max(v);
            }
        }
    }
    a
}

/// すぐの地の色: `px`（BGRA、w x h）の、`m` の所（元の字とその縁）を、周りの地（`m` の外）の画素の平均で埋める。
/// 箱の中の、`m` の外の画素の和 ÷ 数（どちらも積分画像で O(1)）。箱は 2 px から始め、地の画素が箱の 4 分の 1 に
/// なるまで倍にする（字の縁はすぐ隣の地で、字の真ん中は広く。広い箱だけで均すと、模様の地に煙のような跡が残る）。
/// 広げるのは `r` の 4 倍まで（それでも足りなければ、地の画素が 1 つでもあればよい）。`m` の外は今の絵のまま。
pub fn quick(px: &[u8], w: usize, h: usize, m: &[u8], r: usize) -> Rgb {
    let mut out = Rgb::from_bgra(w, h, px);
    interpolate(px, w, h, m, r, |_| true, |i, colour| out.px[i] = colour);
    out
}

fn interpolate(
    px: &[u8],
    w: usize,
    h: usize,
    m: &[u8],
    r: usize,
    needs_fill: impl Fn(usize) -> bool,
    mut put: impl FnMut(usize, [f32; 3]),
) {
    // 字のある所の外接矩形だけを、ぼかしの届く幅だけ広げて計算する
    let Some((bx0, by0, bx1, by1)) = bounds(m, w, h) else { return };
    let reach = r.max(2) * 4;
    let (x0, y0) = (bx0.saturating_sub(reach), by0.saturating_sub(reach));
    let (x1, y1) = ((bx1 + reach).min(w), (by1 + reach).min(h));
    let (sw, sh) = (x1 - x0, y1 - y0);
    // 積分画像（1 行・1 列ぶん大きい）: [B, G, R, 数]
    let mut sat = vec![[0f64; 4]; (sw + 1) * (sh + 1)];
    for y in 0..sh {
        let mut row = [0f64; 4];
        for x in 0..sw {
            let i = (y0 + y) * w + x0 + x;
            if m[i] == 0 {
                let p = &px[4 * i..4 * i + 3];
                row[0] += p[0] as f64;
                row[1] += p[1] as f64;
                row[2] += p[2] as f64;
                row[3] += 1.0;
            }
            let above = sat[y * (sw + 1) + x + 1];
            sat[(y + 1) * (sw + 1) + x + 1] =
                [above[0] + row[0], above[1] + row[1], above[2] + row[2], above[3] + row[3]];
        }
    }
    let sum = |ax: usize, ay: usize, bx: usize, by: usize| {
        let at = |x: usize, y: usize| sat[y * (sw + 1) + x];
        let (a, b, c, d) = (at(bx, by), at(ax, by), at(bx, ay), at(ax, ay));
        [a[0] - b[0] - c[0] + d[0], a[1] - b[1] - c[1] + d[1], a[2] - b[2] - c[2] + d[2], a[3] - b[3] - c[3] + d[3]]
    };
    for y in by0..by1 {
        for x in bx0..bx1 {
            let i = y * w + x;
            if m[i] == 0 || !needs_fill(i) {
                continue;
            }
            let (lx, ly) = (x - x0, y - y0);
            let mut rr = 2;
            loop {
                let (ax, ay, bx, by) =
                    (lx.saturating_sub(rr), ly.saturating_sub(rr), (lx + rr + 1).min(sw), (ly + rr + 1).min(sh));
                let s = sum(ax, ay, bx, by);
                let enough = s[3] * 4.0 >= ((bx - ax) * (by - ay)) as f64;
                if s[3] >= 1.0 && (enough || rr * 2 > reach) {
                    put(i, [(s[0] / s[3]) as f32, (s[1] / s[3]) as f32, (s[2] / s[3]) as f32]);
                    break;
                }
                if rr * 2 > reach {
                    break;
                }
                rr *= 2;
            }
        }
    }
    erase::restore_smooth_rows(w, h, (bx0, by0, bx1, by1), m,
        |i| [0, 1, 2].map(|k| f32::from(px[4*i+k])),
        |i, colour| { if needs_fill(i) { put(i, colour); } });
}

/// Confirmed source colours go straight to the layer. Keep them out of the
/// source average so the fallback still produces exactly its usual pixels.
pub(super) fn quick_layer(px: &[u8], r: &Recipe, observed: impl Iterator<Item = (usize, [u8; 3])>) -> Vec<u8> {
    // Work directly in the premultiplied output. The common refresh path needs
    // no full-size floating-point copy for pixels we are leaving untouched.
    let mut mask = dilate(&r.mask, r.w, r.h, 2);
    let mut pixels = vec![0; px.len()];
    let mut set_raw = |i: usize, bgr: [u8; 3]| {
        let alpha = r.shape[i];
        let dest = &mut pixels[4 * i..4 * i + 4];
        dest[..3].copy_from_slice(&bgr.map(|v| ((u32::from(v) * u32::from(alpha) + 127) / 255) as u8));
        dest[3] = alpha;
    };
    for (i, &alpha) in r.shape.iter().enumerate() {
        if alpha != 0 {
            set_raw(i, [px[4 * i], px[4 * i + 1], px[4 * i + 2]]);
        }
    }
    for (i, bgr) in observed {
        mask[i] = 2;
        set_raw(i, bgr);
    }
    let radius = (0.35 * r.em).round().max(2.0) as usize;
    interpolate(
        px,
        r.w,
        r.h,
        &mask,
        radius,
        |i| mask[i] == 1 && r.shape[i] != 0,
        |i, bgr| {
            let alpha = f32::from(r.shape[i]) / 255.0;
            pixels[4 * i..4 * i + 3].copy_from_slice(&bgr.map(|v| (v * alpha).round() as u8));
        },
    );
    pixels
}

/// `m` の立っている画素の外接矩形（無ければ None）。
fn bounds(m: &[u8], w: usize, h: usize) -> Option<Bx> {
    let (mut x0, mut y0, mut x1, mut y1) = (w, h, 0, 0);
    for y in 0..h {
        for x in 0..w {
            if m[y * w + x] != 0 {
                x0 = x0.min(x);
                y0 = y0.min(y);
                x1 = x1.max(x + 1);
                y1 = y1.max(y + 1);
            }
        }
    }
    (x1 > x0).then_some((x0, y0, x1, y1))
}

/// じっくりの地の色: 今の消す処理で、最初と同じマスクを、最初と同じ範囲で埋める（範囲の外は今の絵のまま）。
pub fn careful(px: &[u8], r: &Recipe) -> Rgb {
    let mut full = Rgb::from_bgra(r.w, r.h, px);
    let (ax0, ay0, ax1, ay1) = r.analysis;
    let (ax1, ay1) = (ax1.min(r.w), ay1.min(r.h));
    if ax1 <= ax0 || ay1 <= ay0 {
        return full;
    }
    let (aw, ah) = (ax1 - ax0, ay1 - ay0);
    let mut img = Rgb { w: aw, h: ah, px: Vec::with_capacity(aw * ah) };
    let mut mask = Vec::with_capacity(aw * ah);
    for y in ay0..ay1 {
        for x in ax0..ax1 {
            img.px.push(full.px[y * r.w + x]);
            mask.push(r.mask[y * r.w + x]);
        }
    }
    let inner = (
        r.inner.0.saturating_sub(ax0).min(aw),
        r.inner.1.saturating_sub(ay0).min(ah),
        r.inner.2.saturating_sub(ax0).min(aw),
        r.inner.3.saturating_sub(ay0).min(ah),
    );
    let er = erase::erase_with(&img, inner, 0, erase::Hint::Only(&mask));
    for y in 0..ah {
        for x in 0..aw {
            full.px[(y + ay0) * r.w + x + ax0] = er.out.px[y * aw + x];
        }
    }
    full
}

/// Recheck the exposed gaps at their tracked positions against the current
/// capture. Preserve visible surface pixels, even inside the original ink mask.
pub(super) fn button_layer(px: &[u8], r: &Recipe) -> Option<Vec<u8>> {
    let face = r.face.as_ref()?;
    let (ax, ay, _, _) = r.analysis;
    let at = |x, y| {
        let i: usize = 4 * ((ay + y) * r.w + ax + x);
        [f32::from(px[i]), f32::from(px[i + 1]), f32::from(px[i + 2])]
    };
    if !face.confirmed(at) {
        return None;
    }
    let correction = face.gap_correction(at);
    let (x0, y0, x1, y1) = face.area;
    let mut out = vec![0; px.len()];
    for (i, &alpha) in r.shape.iter().enumerate() {
        if alpha == 0 {
            continue;
        }
        let (x, y) = (i % r.w, i / r.w);
        let p = if (ax + x0..ax + x1).contains(&x)
            && (ay + y0..ay + y1).contains(&y)
            && r.mask[i] != 0
            && face.ink_delta(x - ax, y - ay, at) > 3.0
        {
            face.fill_colour(x - ax, y - ay, correction, at).map(|v| v.round() as u8)
        } else {
            [px[4 * i], px[4 * i + 1], px[4 * i + 2]]
        };
        out[4 * i..4 * i + 3].copy_from_slice(&p.map(|v| ((u32::from(v) * u32::from(alpha) + 127) / 255) as u8));
        out[4 * i + 3] = alpha;
    }
    Some(out)
}

/// 地を作り直す（`careful` ならじっくりの地、そうでなければすぐの地）。premultiplied BGRA。
pub fn rebuild(px: &[u8], r: &Recipe, careful_fill: bool) -> Vec<u8> {
    if let Some(spec) = &r.oriented {
        return super::oriented::rebuild(px, r, spec).unwrap_or_default();
    }
    if let Some(layer) = button_layer(px, r) { return layer; }
    let c = if careful_fill {
        careful(px, r)
    } else {
        // 字の縁の混ざった画素も地の平均に入れない
        let m = dilate(&r.mask, r.w, r.h, 2);
        quick(px, r.w, r.h, &m, (0.35 * r.em).round().max(2.0) as usize)
    };
    compose(&c, &r.shape)
}

/// 色 `c` と形 `shape`（0〜255）から、premultiplied BGRA の地の画素。
pub fn compose(c: &Rgb, shape: &[u8]) -> Vec<u8> {
    let mut out = vec![0u8; c.px.len() * 4];
    for (k, (p, &s)) in c.px.iter().zip(shape).enumerate() {
        if s == 0 {
            continue;
        }
        let a = s as f32 / 255.0;
        for ch in 0..3 {
            out[k * 4 + ch] = (p[ch].clamp(0.0, 255.0) * a).round() as u8;
        }
        out[k * 4 + 3] = s;
    }
    out
}

#[cfg(test)]
mod tests {
    use super::*;

    const W: usize = 80;
    const H: usize = 30;

    /// 地 `ground` に、x 10..60・y 10..20 の 2 px おきの縦線（色 20）の「字」。
    fn picture(ground: u8) -> (Vec<u8>, Vec<u8>) {
        let mut px = vec![0u8; W * H * 4];
        let mut mask = vec![0u8; W * H];
        for y in 0..H {
            for x in 0..W {
                let ink = (10..60).contains(&x) && (10..20).contains(&y) && x % 2 == 0;
                let v = if ink { 20 } else { ground };
                px[(y * W + x) * 4..(y * W + x) * 4 + 4].copy_from_slice(&[v, v, v, 255]);
                mask[y * W + x] = u8::from(ink);
            }
        }
        (px, mask)
    }

    fn input<'a>(mask: &'a [u8], kind: Shape, keep_out: &'a [Bx]) -> ShapeInput<'a> {
        ShapeInput {
            w: W,
            h: H,
            mask,
            kind,
            em: 14.0,
            lines: &[(10, 10, 60, 20)],
            ja_boxes: &[(8, 6, 70, 26)],
            solid: None,
            keep_out,
            seed: 7,
        }
    }

    #[test]
    fn quick_fills_the_text_with_the_ground_around_it() {
        let (px, mask) = picture(200);
        let out = quick(&px, W, H, &dilate(&mask, W, H, 2), 4);
        // 字の所も、字の間も、地の色になる
        for y in 10..20 {
            for x in 10..60 {
                let p = out.px[y * W + x];
                assert!((p[0] - 200.0).abs() < 1.0, "({x}, {y}) = {p:?}");
            }
        }
    }

    #[test]
    fn both_fills_continue_the_button_face_past_thick_letters_near_a_dark_border() {
        let mut mask = vec![0; W * H];
        let face = |x: usize| (145 + x.min(W - 1 - x)) as u8;
        let mut pixels = Vec::new();
        for y in 0..H {
            for x in 0..W {
                let ink = (20..46).contains(&x) && (10..=16).contains(&y);
                mask[y * W + x] = u8::from(ink);
                let v = if ink || y >= 18 { 12 } else { face(x) };
                pixels.extend([v, v, v, 255]);
            }
        }
        let r = Recipe {
            face: None,
            oriented: None,
            w: W,
            h: H,
            shape: vec![255; W * H],
            mask,
            analysis: (0, 0, W, H),
            inner: (12, 7, 54, 18),
            em: 20.0,
        };
        for careful in [false, true] {
            let out = rebuild(&pixels, &r, careful);
            for x in 20..46 {
                assert_eq!(out[4 * (14 * W + x)], face(x), "x={x}, careful={careful}");
            }
            assert_eq!(out[4 * (22 * W + 32)], 12);
        }
    }

    #[test]
    fn every_shape_covers_the_text_and_only_the_rect_covers_the_japanese_boxes() {
        let (_, mask) = picture(200);
        for kind in [Shape::Rect, Shape::Soft, Shape::Brush, Shape::Slip(Slip::default())] {
            let a = shape(&input(&mask, kind, &[]));
            assert!((0..W * H).filter(|&k| mask[k] != 0).all(|k| a[k] == 255), "{kind:?}");
            // 和文の行の四角の隅（字から離れた所）は、四角と札の形だけ塗る
            assert_eq!(a[7 * W + 68] == 255, matches!(kind, Shape::Rect | Shape::Slip(_)), "{kind:?}");
        }
        // 柔らかい縁: 字から離れるほど薄く、遠くは透明
        let a = shape(&input(&mask, Shape::Soft, &[]));
        let (near, mid, far) = (a[5 * W + 30], a[4 * W + 30], a[0 * W + 30]);
        assert!(near > mid && mid > far && far == 0, "{near} {mid} {far}");
        // 字の縁の混ざった画素（地を作り直す 2 px の帯）は必ず覆い、その外から、どちらの端も滑らかに透明へつなぐ。
        // 帯まで透かすと、元の字の輪郭が 1〜2 割残って見えた（2026-11-26）
        let edge: Vec<_> = (0..=9).map(|d| a[(10 - d) * W + 30]).collect();
        assert_eq!((&edge[..3], edge[9]), (&[255, 255, 255][..], 0), "{edge:?}");
        assert!(edge[2..].windows(2).all(|pair| pair[0] > pair[1]), "{edge:?}");
        assert!(edge[2] - edge[3] < edge[4] - edge[5] && edge[8] < edge[4] - edge[5], "{edge:?}");
    }

    #[test]
    fn other_lines_boxes_stay_transparent_but_the_own_text_does_not() {
        let (_, mask) = picture(200);
        // 下半分（y 15 より下）に隣の行の文字の箱
        let keep = [(0, 15, W, H)];
        for kind in [Shape::Rect, Shape::Soft, Shape::Brush, Shape::Slip(Slip::default())] {
            let a = shape(&input(&mask, kind, &keep));
            assert_eq!(a[17 * W + 12], 255, "{kind:?}: 自分の字は塗る");
            assert_eq!(a[17 * W + 65], 0, "{kind:?}: 隣の箱の中は透明");
        }
    }

    #[test]
    fn a_quick_ground_follows_the_new_background_and_careful_matches_the_flat_one() {
        let (px, mask) = picture(120);
        let r = Recipe {
            face: None,
            oriented: None,
            w: W,
            h: H,
            shape: shape(&input(&mask, Shape::Soft, &[])),
            mask: dilate(&mask, W, H, 1),
            inner: (10, 10, 60, 20),
            analysis: (0, 0, W, H),
            em: 14.0,
        };
        for careful_fill in [false, true] {
            let g = rebuild(&px, &r, careful_fill);
            // 字の真ん中の地は、新しい地の色（premultiplied で不透明）
            let k = (15 * W + 30) * 4;
            assert_eq!(g[k + 3], 255);
            assert!((g[k] as i32 - 120).abs() <= 2, "careful={careful_fill}: {}", g[k]);
        }
    }

    #[test]
    fn the_slip_ground_has_no_half_tone_rim() {
        let (_, mask) = picture(200);
        let rect = shape(&input(&mask, Shape::Rect, &[]));
        let slip = shape(&input(&mask, Shape::Slip(Slip::default()), &[]));
        // 四角は 1 px の半分の濃さの縁がある。札は 0 か 255 だけ（角も辺もぼかさない）
        assert!(rect.iter().any(|&v| v != 0 && v != 255));
        assert!(slip.iter().all(|&v| v == 0 || v == 255));
        // 不透明な所は、四角の不透明な所と同じ
        assert!(rect.iter().zip(&slip).all(|(&r, &s)| (r == 255) == (s == 255)));
    }

    #[test]
    fn slips_hug_each_line_and_never_overlap() {
        // 2 行: 上は長く、下は短い。広げると上下が重なる
        let lines = [(20, 30, 60, 44), (10, 10, 90, 24)];
        let s = slip_boxes(&lines, 100, 50, 3, 4);
        // 上から順に、行の幅にそれぞれの余白
        assert_eq!(s[0], (7, 6, 93, 28));
        // 下の札は上の札の下端から（重なった所が濃くならない）。幅は自分の行だけ
        assert_eq!(s[1], (17, 28, 63, 48));
        // 絵の端で止める、空の行は飛ばす
        assert_eq!(slip_boxes(&[(0, 0, 100, 50), (5, 5, 5, 9)], 100, 50, 3, 4), vec![(0, 0, 100, 50)]);
    }

    #[test]
    fn slip_colours_contrast_with_the_letters() {
        let white = [250.0, 250.0, 250.0];
        let ink = [20.0, 20.0, 30.0];
        // 自動: 明るい字には黒い札、暗い字には白い札。字の色はそのまま
        assert_eq!(slip_colours(SlipTone::Auto, white), (true, white));
        assert_eq!(slip_colours(SlipTone::Auto, ink), (false, ink));
        // 黒・白を選ぶと、字は札と逆の色（白い札に黒い字・黒い札に白い字）
        let (dark, fg) = slip_colours(SlipTone::Dark, ink);
        assert!(dark && fg.iter().all(|&c| c > 200.0));
        let (dark, fg) = slip_colours(SlipTone::Light, white);
        assert!(!dark && fg.iter().all(|&c| c < 60.0));
        for name in ["auto", "dark", "light"] {
            assert!(SlipTone::from_name(name).is_some());
        }
        assert_eq!(SlipTone::from_name("red"), None);
    }
}
