//! 試験: 消す処理（erase.rs）に渡す文字のマスクは、どの細かさなら足りるか（モデルの `ink` をどう出すかを決める）。
//!
//! 正解の分かる合成の絵を作る: 文字の無い絵（地 + 隣のアイコン・線）と、DirectWrite で描いた文字の被覆率。
//! マスクの作り方ごとに消して、文字の消し残りと、文字でない画素を壊した数を数える。
//! 実行: cargo test --release ink_precision -- --ignored --nocapture
//! （KASANE_INK_DUMP=フォルダ で、場面ごとの絵を PPM で書き出す）
//! 結果と読み方: docs/research-2026-10-23-ink-precision.md
#![allow(clippy::needless_range_loop)]

use super::erase::{self, dilate, touching, Bx, Erased, Hint, Rgb};
use super::render::Painter;

/// 画布（解析する範囲はここから切り出す）
const CW: usize = 480;
const CH: usize = 96;
/// 文字の書式の箱の左上
const AT: (f32, f32) = (48.0, 28.0);

/// 色は R, G, B で書く（Rgb の中は B, G, R）
const fn c(r: f32, g: f32, b: f32) -> [f32; 3] {
    [b, g, r]
}

#[derive(Clone, Copy)]
enum Bg {
    Flat([f32; 3]),
    /// 上から下への線形のグラデーション
    VGrad([f32; 3], [f32; 3]),
    /// 面では表せない滑らかな地（写真のぼけ・光）
    Soft,
    /// 細かい粒（ゲームの板・紙）: 地の色と粒の標準偏差
    Grain([f32; 3], f32),
    /// 斜めの縞（周期 8 px）: 地の色と振れ幅
    Stripes([f32; 3], f32),
    /// 構造のある模様（ゲームの背景）
    Busy,
}

#[derive(Clone, Copy, PartialEq)]
enum Near {
    None,
    /// 字の 4 px 左に、直径 14 px の丸いアイコン
    Icon,
    /// アイコンと、字の 1 px 下の区切り線（アイコンとはつながらない）
    Both,
}

struct Case {
    name: &'static str,
    text: &'static str,
    px: f32,
    bold: bool,
    cleartype: bool,
    fg: [f32; 3],
    outline: Option<[f32; 3]>,
    bg: Bg,
    near: Near,
    /// 文字の箱に隣の物まで入る（UIA の部品の矩形）。false は字にぴったりの箱（OCR・検出器の四辺形）
    loose: bool,
    /// 凹み文字（地に彫り込んだ字）: 字の 1 px 上に暗い影、1 px 下に明るい光の線（影の色, 光の色）
    inset: Option<([f32; 3], [f32; 3])>,
}

const fn case(name: &'static str, text: &'static str, px: f32, fg: [f32; 3], bg: Bg) -> Case {
    Case {
        name,
        text,
        px,
        bold: false,
        cleartype: false,
        fg,
        outline: None,
        bg,
        near: Near::None,
        loose: false,
        inset: None,
    }
}

const ICON: [f32; 3] = c(0.0, 120.0, 215.0);
const LINE: [f32; 3] = c(200.0, 200.0, 200.0);
const WHITE: [f32; 3] = c(255.0, 255.0, 255.0);
const INK: [f32; 3] = c(27.0, 27.0, 27.0);

fn cases() -> Vec<Case> {
    let grad = Bg::VGrad(c(246.0, 248.0, 252.0), c(214.0, 220.0, 230.0));
    vec![
        case("白地・12px", "Save changes before closing?", 12.0, INK, Bg::Flat(WHITE)),
        Case {
            cleartype: true,
            ..case("白地・12px ClearType", "Save changes before closing?", 12.0, INK, Bg::Flat(WHITE))
        },
        case("白地・薄い字 12px", "Last modified yesterday", 12.0, c(138.0, 138.0, 138.0), Bg::Flat(WHITE)),
        Case {
            cleartype: true,
            ..case(
                "暗い地・13px ClearType",
                "Display settings",
                13.0,
                c(232.0, 232.0, 232.0),
                Bg::Flat(c(32.0, 32.0, 32.0)),
            )
        },
        case("グラデーション・14px", "Check for updates", 14.0, c(34.0, 34.0, 34.0), grad),
        case("滑らかな地・16px", "Quick access", 16.0, c(16.0, 16.0, 16.0), Bg::Soft),
        case("粒・16px", "Inventory full", 16.0, c(240.0, 240.0, 240.0), Bg::Grain(c(74.0, 80.0, 88.0), 7.0)),
        Case {
            bold: true,
            ..case("縞・16px 太字", "New quest", 16.0, c(32.0, 32.0, 32.0), Bg::Stripes(c(200.0, 192.0, 176.0), 22.0))
        },
        Case {
            bold: true,
            outline: Some(c(0.0, 0.0, 0.0)),
            ..case("字幕（白字・黒縁）20px", "Press E to open the gate", 20.0, WHITE, Bg::Busy)
        },
        Case { near: Near::Both, ..case("隣の物・字の箱", "Downloads", 12.0, INK, Bg::Flat(WHITE)) },
        Case {
            near: Near::Both, loose: true, ..case("隣の物・部品の箱", "Downloads", 12.0, INK, Bg::Flat(WHITE))
        },
        Case {
            near: Near::Both, loose: true, ..case("隣の物・部品の箱・グラデ", "Downloads", 12.0, INK, grad)
        },
        Case {
            near: Near::Icon,
            loose: true,
            ..case(
                "隣の物・部品の箱・粒",
                "Inventory",
                16.0,
                c(240.0, 240.0, 240.0),
                Bg::Grain(c(74.0, 80.0, 88.0), 7.0),
            )
        },
        Case {
            inset: Some((c(90.0, 90.0, 90.0), c(245.0, 245.0, 245.0))),
            ..case(
                "凹み文字（灰色の地）14px",
                "Control Panel",
                14.0,
                c(120.0, 120.0, 120.0),
                Bg::Flat(c(200.0, 200.0, 200.0)),
            )
        },
        Case {
            bold: true,
            inset: Some((c(50.0, 50.0, 50.0), c(215.0, 215.0, 215.0))),
            ..case(
                "凹み文字（粒の地）16px 太字",
                "Ancient Gate",
                16.0,
                c(85.0, 85.0, 85.0),
                Bg::Grain(c(150.0, 150.0, 150.0), 6.0),
            )
        },
    ]
}

/// 画素ごとに決まる乱数（0..1）
fn hash(x: usize, y: usize, k: u32) -> f32 {
    let mut v =
        (x as u32).wrapping_mul(0x9E37_79B1) ^ (y as u32).wrapping_mul(0x85EB_CA77) ^ k.wrapping_mul(0xC2B2_AE3D);
    v ^= v >> 15;
    v = v.wrapping_mul(0x2C1B_3C6D);
    v ^= v >> 12;
    v = v.wrapping_mul(0x297A_2D39);
    v ^= v >> 15;
    v as f32 / u32::MAX as f32
}

/// 近似の N(0, 1)
fn gauss(x: usize, y: usize) -> f32 {
    (hash(x, y, 1) + hash(x, y, 2) + hash(x, y, 3) + hash(x, y, 4) - 2.0) * 1.732
}

fn bg_at(bg: Bg, x: usize, y: usize) -> [f32; 3] {
    let (fx, fy) = (x as f32, y as f32);
    match bg {
        Bg::Flat(v) => v,
        Bg::VGrad(a, b) => {
            let t = fy / CH as f32;
            [0, 1, 2].map(|k| a[k] + (b[k] - a[k]) * t)
        }
        Bg::Soft => {
            let s = 50.0 * (fx / 29.0 + 0.6).sin() * (fy / 13.0 - 0.4).cos();
            let base = c(196.0, 170.0, 140.0);
            [0, 1, 2].map(|k| base[k] + s * [0.8, 1.0, 1.1][k])
        }
        Bg::Grain(v, s) => {
            let n = s * gauss(x, y);
            v.map(|a| a + n)
        }
        Bg::Stripes(v, a) => {
            let s = a * (std::f32::consts::TAU * (fx + fy) / 8.0).sin();
            v.map(|b| b + s)
        }
        Bg::Busy => {
            let s =
                30.0 * (fx / 5.3).sin() * (fy / 4.1).sin() + 18.0 * ((fx - 2.0 * fy) / 9.0).sin() + 5.0 * gauss(x, y);
            let base = c(120.0, 110.0, 90.0);
            [0, 1, 2].map(|k| base[k] + s * [1.0, 0.9, 0.7][k])
        }
    }
}

/// 解析する範囲に切り出した 1 場面
struct Scene {
    /// 文字の無い絵（地 + 隣の物）
    clean: Rgb,
    /// 文字を重ねた絵（8 bit に丸めてある）
    img: Rgb,
    /// 文字（縁取りを含む）の被覆率の正解（色ごとの最大）
    t: Vec<f32>,
    /// 隣の物（アイコン・線）の画素
    near: Vec<u8>,
    /// 文字の箱（範囲の座標）
    inner: Bx,
    /// 範囲の左上（画布の座標。1/4 の地図の升目を画布に揃えるため）
    org: (usize, usize),
    /// モデルの芯（`text` の ch0）の正解: 行の x 帯（ベースライン〜x 高さ）を左右の端から 0.5 x ずつ縮めた矩形（画布の座標）
    core: (f32, f32, f32, f32),
    /// 芯から復号した四辺形（範囲の座標）: 左右は字の端（縮めた 0.5 x を戻したもの）、上は大文字の高さ、
    /// 下はベースラインから 0.42 x（取り決め 0.2 §3 A の 3）
    quad: (i64, i64, i64, i64),
    /// その四辺形から、字（飾りを含む）が上・下にはみ出す px
    over: (i64, i64),
    /// 画布ぜんぶの絵（8 bit に丸めてある）と、文字（縁取りを含む）の外接の箱（画布の座標）。目で確かめる絵の書き出し用
    canvas: Rgb,
    tight: Bx,
}

fn bbox(t: &[f32], w: usize, thr: f32) -> Bx {
    let (mut x0, mut y0, mut x1, mut y1) = (usize::MAX, usize::MAX, 0, 0);
    for (i, &a) in t.iter().enumerate() {
        if a > thr {
            let (x, y) = (i % w, i / w);
            (x0, y0, x1, y1) = (x0.min(x), y0.min(y), x1.max(x + 1), y1.max(y + 1));
        }
    }
    (x0, y0, x1, y1)
}

fn scene(p: &Painter, k: &Case) -> Scene {
    let n = CW * CH;
    let weight = if k.bold { 700 } else { 400 };
    let cov = p.coverage(k.text, k.px, weight, k.cleartype, (CW as u32, CH as u32), AT).unwrap();
    let cmax: Vec<f32> = cov.iter().map(|v| v[0].max(v[1]).max(v[2])).collect();
    // 縁取り: 字を 1 px 太らせた被覆率
    let oc: Vec<f32> = if k.outline.is_some() {
        (0..n)
            .map(|i| {
                let (x, y) = ((i % CW) as i64, (i / CW) as i64);
                let mut m = 0f32;
                for dy in -1..=1 {
                    for dx in -1..=1 {
                        let (nx, ny) = (x + dx, y + dy);
                        if nx >= 0 && ny >= 0 && nx < CW as i64 && ny < CH as i64 {
                            m = m.max(cmax[ny as usize * CW + nx as usize]);
                        }
                    }
                }
                m
            })
            .collect()
    } else {
        vec![0.0; n]
    };
    // 凹み文字: 字を 1 px 上へずらした所に影、1 px 下へずらした所に光（字の本体の下に敷く）
    let shifted = |dy: i64| -> Vec<f32> {
        (0..n)
            .map(|i| {
                let (x, y) = ((i % CW) as i64, (i / CW) as i64 + dy);
                if k.inset.is_some() && y >= 0 && y < CH as i64 {
                    cmax[y as usize * CW + x as usize]
                } else {
                    0.0
                }
            })
            .collect()
    };
    let (shadow, light) = (shifted(1), shifted(-1));
    let t: Vec<f32> = (0..n).map(|i| cmax[i].max(oc[i]).max(shadow[i]).max(light[i])).collect();
    let tight = bbox(&t, CW, 0.04);
    // x 帯: 同じ書式で "x" を描いた上端と下端（ベースライン）
    let xc = p.coverage("x", k.px, weight, false, (CW as u32, CH as u32), AT).unwrap();
    let xb = bbox(&xc.iter().map(|v| v[0]).collect::<Vec<_>>(), CW, 0.5);
    let xh = (xb.3 - xb.1) as f32;
    let core = (tight.0 as f32 + 0.5 * xh, xb.1 as f32, tight.2 as f32 - 0.5 * xh, xb.3 as f32);
    // 復号の上下の広げ方（取り決め 0.2 §3 A の 3: 上へ（大文字 / x − 1）x、下へ 0.42 x。大文字の高さは "H" で測る）
    let hc = p.coverage("H", k.px, weight, false, (CW as u32, CH as u32), AT).unwrap();
    let cap_top = bbox(&hc.iter().map(|v| v[0]).collect::<Vec<_>>(), CW, 0.5).1 as f64;
    let quad_bottom = xb.3 as f64 + 0.42 * xh as f64;
    let over = ((cap_top - tight.1 as f64).round() as i64, (tight.3 as f64 - quad_bottom).round() as i64);

    let mut clean: Vec<[f32; 3]> = (0..n).map(|i| bg_at(k.bg, i % CW, i / CW)).collect();
    let mut near = vec![0u8; n];
    let mut near_box = tight;
    if k.near != Near::None {
        let r = 7.0f32;
        let (cx, cy) = (tight.0 as f32 - 4.0 - r, (tight.1 + tight.3) as f32 / 2.0);
        for y in 0..CH {
            for x in 0..CW {
                let d = ((x as f32 + 0.5 - cx).powi(2) + (y as f32 + 0.5 - cy).powi(2)).sqrt();
                let a = (r + 0.5 - d).clamp(0.0, 1.0);
                if a > 0.0 {
                    let i = y * CW + x;
                    clean[i] = [0, 1, 2].map(|c| clean[i][c] + (ICON[c] - clean[i][c]) * a);
                    near[i] = 1;
                    near_box = (near_box.0.min(x), near_box.1.min(y), near_box.2.max(x + 1), near_box.3.max(y + 1));
                }
            }
        }
    }
    if k.near == Near::Both {
        // 線はアイコンとつながらないように、字の 2 px 左から始める
        let y = tight.3 + 1;
        for x in tight.0 - 2..tight.2 + 6 {
            clean[y * CW + x] = LINE;
            near[y * CW + x] = 1;
        }
        near_box = (near_box.0, near_box.1, near_box.2.max(tight.2 + 6), near_box.3.max(y + 1));
    }
    let img: Vec<[f32; 3]> = (0..n)
        .map(|i| {
            let mut v = clean[i];
            if let Some(o) = k.outline {
                v = [0, 1, 2].map(|c| v[c] + (o[c] - v[c]) * oc[i]);
            }
            if let Some((dark, bright)) = k.inset {
                v = [0, 1, 2].map(|c| v[c] + (dark[c] - v[c]) * shadow[i]);
                v = [0, 1, 2].map(|c| v[c] + (bright[c] - v[c]) * light[i]);
            }
            [0, 1, 2].map(|c| cov[i][c] * k.fg[c] + (1.0 - cov[i][c]) * v[c])
        })
        .collect();

    // 箱と、解析する範囲（箱 + 0.6 em。paint.rs と同じ）
    let mut inner = (tight.0 - 1, tight.1 - 1, tight.2 + 1, tight.3 + 1);
    if k.loose {
        inner = (
            inner.0.min(near_box.0 - 1),
            inner.1.min(near_box.1 - 1),
            inner.2.max(near_box.2 + 1),
            inner.3.max(near_box.3 + 1),
        );
    }
    let pad = (0.6 * k.px).round().max(4.0) as usize;
    let a = (inner.0 - pad, inner.1 - pad, (inner.2 + pad).min(CW), (inner.3 + pad).min(CH));
    let (w, h) = (a.2 - a.0, a.3 - a.1);
    let crop = |v: &[[f32; 3]]| Rgb {
        w,
        h,
        px: (0..w * h).map(|i| v[(i / w + a.1) * CW + i % w + a.0].map(|x| x.round().clamp(0.0, 255.0))).collect(),
    };
    let clean = crop(&clean);
    let canvas = Rgb { w: CW, h: CH, px: img.iter().map(|v| v.map(|x| x.round().clamp(0.0, 255.0))).collect() };
    Scene {
        canvas,
        tight,
        img: crop(&img),
        clean,
        t: (0..w * h).map(|i| t[(i / w + a.1) * CW + i % w + a.0]).collect(),
        near: (0..w * h).map(|i| near[(i / w + a.1) * CW + i % w + a.0]).collect(),
        inner: (inner.0 - a.0, inner.1 - a.1, inner.2 - a.0, inner.3 - a.1),
        org: (a.0, a.1),
        core,
        quad: (
            tight.0 as i64 - a.0 as i64,
            cap_top as i64 - a.1 as i64,
            tight.2 as i64 - a.0 as i64,
            quad_bottom.round() as i64 - a.1 as i64,
        ),
        over,
    }
}

/// マスクの作り方。「今」は残差 ∪ 色（文字の箱だけが手がかり）。1/4・1/2 はその細かさの升目の地図（升目に見える字の
/// 画素が 1 つでもあれば字）、原寸は画素ごとの地図（数字は被覆率のしきい値）。+2 は 2 px 太らせたもの。
/// 芯は `text` の ch0（x 帯）、四辺形は芯から復号したもの（Scene::quad）。緩めた残差は、しきい値を max(3σ, 10) から
/// max(1.5σ, 6) に下げた残差
const VARIANTS: [&str; 26] = [
    "今（箱だけ）",
    "箱ごと",
    "1/4 だけ",
    "1/2 だけ",
    "原寸だけ",
    "原寸 0.5 だけ",
    "今 ∩ 1/4",
    "今 ∩ 1/4（1 割欠け）",
    "今 ∩ 原寸+2",
    "今 ∩ 原寸+2（1px ずれ）",
    "(今 ∩ 1/4) ∪ 緩めた残差",
    "(今 ∩ 1/2+1) ∪ 1/2",
    "(今 ∩ 原寸+2) ∪ 原寸 0.5",
    "今（1/4 に触れる塊）",
    "今（1/4 に触れる塊・1 割欠け）",
    "今（1/4 に触れる塊）∪ 緩めた残差",
    "同・1 割欠け",
    "今（芯に触れる塊）",
    "今（芯に触れる塊）∪ 芯で緩めた残差",
    "今 ∪ 箱で緩めた残差（モデル無し）",
    "今（四辺形に触れる塊）∪ 四辺形で緩めた残差",
    "同・四辺形 +2px",
    "同・四辺形 −2px",
    "同・四辺形 2px 下へずれ",
    "今（四辺形+2 に触れる塊）∪ 塊の 2px 内で緩めた残差",
    "同・四辺形+2 が 2px 下へずれ",
];

fn run(s: &Scene, v: usize) -> Erased {
    let (w, h) = (s.img.w, s.img.h);
    let full = |thr: f32| s.t.iter().map(|&a| (a > thr) as u8).collect::<Vec<u8>>();
    // 画布に揃えた n x n の升目の地図。`drop` 割の升目を（決まった乱数で）取りこぼす
    let grid = |n: usize, drop: f32| {
        let cell = |i: usize| ((i % w + s.org.0) / n, (i / w + s.org.1) / n);
        let mut on = std::collections::HashSet::new();
        for i in 0..w * h {
            let (cx, cy) = cell(i);
            if s.t[i] > 0.1 && hash(cx, cy, 9) >= drop {
                on.insert((cx, cy));
            }
        }
        (0..w * h).map(|i| on.contains(&cell(i)) as u8).collect::<Vec<u8>>()
    };
    let and = |a: &[u8], b: &[u8]| a.iter().zip(b).map(|(x, y)| x & y).collect::<Vec<u8>>();
    let or = |a: &[u8], b: &[u8]| a.iter().zip(b).map(|(x, y)| x | y).collect::<Vec<u8>>();
    // 今のマスク（erase.rs と同じ: 残差 ∪ 色、小さな点を除く）と、残差の値
    let (m_res, _, sigma, res) = erase::residual_mask(&s.img, s.inner);
    let mut today = or(&m_res, &erase::colour_mask(&s.img, s.inner));
    erase::remove_specks(&mut today, w, h, 3);
    let boxed: Vec<u8> = (0..w * h)
        .map(|i| {
            let (x, y) = (i % w, i / w);
            (x >= s.inner.0 && x < s.inner.2 && y >= s.inner.1 && y < s.inner.3) as u8
        })
        .collect();
    let shift =
        |m: &[u8]| -> Vec<u8> { (0..w * h).map(|i| if i % w >= 1 && i / w >= 1 { m[i - w - 1] } else { 0 }).collect() };
    let near_ink = dilate(&full(0.5), w, h, 2);
    // 芯の 1/4 の地図: 升目の中心が芯の矩形に入る升
    let core: Vec<u8> = (0..w * h)
        .map(|i| {
            let (cx, cy) = (((i % w + s.org.0) / 4 * 4 + 2) as f32, ((i / w + s.org.1) / 4 * 4 + 2) as f32);
            let (x0, y0, x1, y1) = s.core;
            (cx >= x0 && cx < x1 && cy >= y0 && cy < y1) as u8
        })
        .collect();
    // `k` の中だけ、残差のしきい値を下げた画素（今は max(3σ, 10)）
    let relax = |k: &[u8]| -> Vec<u8> {
        let low = (1.5 * sigma).max(6.0);
        (0..w * h).map(|i| (k[i] != 0 && res[i] > low) as u8).collect()
    };
    let only = |m: Vec<u8>| erase::erase_with(&s.img, s.inner, 1, Hint::Only(&m));
    match v {
        0 => erase::erase(&s.img, s.inner, 1),
        1 => only(boxed),
        2 => only(grid(4, 0.0)),
        3 => only(grid(2, 0.0)),
        4 => only(full(0.02)),
        5 => only(full(0.5)),
        6 => erase::erase_with(&s.img, s.inner, 1, Hint::Within(&grid(4, 0.0))),
        7 => erase::erase_with(&s.img, s.inner, 1, Hint::Within(&grid(4, 0.1))),
        8 => erase::erase_with(&s.img, s.inner, 1, Hint::Within(&near_ink)),
        9 => erase::erase_with(&s.img, s.inner, 1, Hint::Within(&shift(&near_ink))),
        10 => {
            let q = grid(4, 0.0);
            only(or(&and(&today, &q), &relax(&q)))
        }
        11 => {
            let half = grid(2, 0.0);
            only(or(&and(&today, &dilate(&half, w, h, 1)), &half))
        }
        12 => only(or(&and(&today, &near_ink), &full(0.5))),
        13 | 14 => only(touching(&today, &grid(4, if v == 14 { 0.1 } else { 0.0 }), w, h)),
        15 | 16 => {
            let q = grid(4, if v == 16 { 0.1 } else { 0.0 });
            only(or(&touching(&today, &q, w, h), &relax(&q)))
        }
        17 => only(touching(&today, &core, w, h)),
        18 => only(or(&touching(&today, &core, w, h), &relax(&core))),
        19 => only(or(&today, &relax(&boxed))),
        24 | 25 => {
            // 採る案（本番の Hint::Lines）。25 は四辺形が 2 px 下へずれたとき
            let (x0, y0, x1, y1) = s.quad;
            let dy = if v == 25 { 2 } else { 0 };
            let line = [(x0 as usize, (y0 + dy) as usize, x1 as usize, ((y1 + dy) as usize).min(h))];
            erase::erase_with(&s.img, s.inner, 1, Hint::Lines(&line, 2))
        }
        _ => {
            // 芯から復号した四辺形と、その誤差: 広い・狭い・下へずれた
            let (x0, y0, x1, y1) = s.quad;
            let (x0, y0, x1, y1) = match v {
                21 => (x0 - 2, y0 - 2, x1 + 2, y1 + 2),
                22 => (x0 + 2, y0 + 2, x1 - 2, y1 - 2),
                23 => (x0, y0 + 2, x1, y1 + 2),
                _ => (x0, y0, x1, y1),
            };
            let quad: Vec<u8> = (0..w * h)
                .map(|i| {
                    let (x, y) = ((i % w) as i64, (i / w) as i64);
                    (x >= x0 && x < x1 && y >= y0 && y < y1) as u8
                })
                .collect();
            only(or(&touching(&today, &quad, w, h), &relax(&quad)))
        }
    }
}

struct Score {
    /// 残り率: 文字が透けて残った分（字の濃さの合計に対する %）
    left: f32,
    /// 見える残り: 文字のせいで 10 超ずれた画素の数（10/22 の「うっすら残る」と同じ物差し）
    seen: usize,
    /// 壊した: 字でない画素（被覆率 0）を、元の絵から 10 超ずれた色で埋めた数
    broke: usize,
    /// そのうち隣の物（アイコン・線）の画素
    near: usize,
    /// 字の下の地の埋めの誤差（字の画素での平均）
    under: f32,
    /// 塗り替えた画素（マスク）の数
    area: usize,
}

/// 消し残りは、同じマスク・同じ埋め方で文字の無い絵を埋めたもの（blank）との差で測る。埋め方が地の模様を
/// 再現できない分（どのマスクでも出る）は両方に同じだけ入って打ち消し合い、文字のせいの差だけが残る
fn score(s: &Scene, e: &Erased) -> Score {
    let blank = erase::fill(&s.clean, &e.mask, e.class, &e.plane, e.grain);
    let maxabs = |a: [f32; 3], b: [f32; 3]| (0..3).fold(0f32, |m, c| m.max((a[c] - b[c]).abs()));
    let (mut num, mut den) = (0f64, 0f64);
    let (mut seen, mut broke, mut near) = (0, 0, 0);
    let (mut under, mut nu) = (0f64, 0usize);
    for i in 0..s.img.px.len() {
        let t = maxabs(s.img.px[i], s.clean.px[i]);
        let r = maxabs(e.out.px[i], blank.px[i]);
        num += r as f64;
        den += t as f64;
        seen += (r > 10.0) as usize;
        if t >= 6.0 {
            under += maxabs(blank.px[i], s.clean.px[i]) as f64;
            nu += 1;
        } else if s.t[i] == 0.0 && maxabs(blank.px[i], s.clean.px[i]) > 10.0 {
            broke += 1;
            near += s.near[i] as usize;
        }
    }
    Score {
        left: (100.0 * num / den.max(1.0)) as f32,
        seen,
        broke,
        near,
        under: (under / nu.max(1) as f64) as f32,
        area: e.mask.iter().filter(|&&m| m != 0).count(),
    }
}

fn dump(dir: &str, name: &str, s: &Scene, outs: &[Erased]) {
    // 上から: 文字の無い絵、文字を重ねた絵、マスクの作り方ごとの消した絵
    let (w, h) = (s.img.w, s.img.h);
    let rows: Vec<&Rgb> = [&s.clean, &s.img].into_iter().chain(outs.iter().map(|e| &e.out)).collect();
    let mut buf = format!("P6\n{} {}\n255\n", w, h * rows.len()).into_bytes();
    for r in rows {
        for p in &r.px {
            buf.extend([p[2], p[1], p[0]].map(|v| v.round().clamp(0.0, 255.0) as u8));
        }
    }
    let file = name.chars().map(|ch| if ch.is_alphanumeric() { ch } else { '_' }).collect::<String>();
    std::fs::write(format!("{dir}/{file}.ppm"), buf).unwrap();
}

#[test]
#[ignore = "測定（数十秒）。結果は docs/research-2026-10-23-ink-precision.md"]
fn ink_precision() {
    let p = Painter::new().unwrap();
    let dir = std::env::var("KASANE_INK_DUMP").ok();
    let mut table: Vec<(String, String, usize, usize, Vec<Score>)> = Vec::new();
    let mut over = Vec::new();
    for k in cases() {
        let s = scene(&p, &k);
        let outs: Vec<Erased> = (0..VARIANTS.len()).map(|v| run(&s, v)).collect();
        let text = s.img.px.iter().zip(&s.clean.px).filter(|(a, b)| (0..3).any(|c| (a[c] - b[c]).abs() >= 6.0)).count();
        let class = format!("{:?}", outs[0].class);
        table.push((k.name.into(), class, text, s.img.w * s.img.h, outs.iter().map(|e| score(&s, e)).collect()));
        over.push(s.over);
        if let Some(d) = &dir {
            dump(d, k.name, &s, &outs);
        }
    }
    println!("\n## 場面");
    println!("| 場面 | 地の判定（今） | 字の画素 | 範囲の画素 | 復号の四辺形からはみ出す px（上 / 下） |");
    println!("|---|---|---|---|---|");
    for ((name, class, text, all, _), (up, down)) in table.iter().zip(&over) {
        println!("| {name} | {class} | {text} | {all} | {up} / {down} |");
    }
    let head = format!("| 場面 | {} |", VARIANTS.join(" | "));
    let rule = format!("|---|{}", "---|".repeat(VARIANTS.len()));
    let print = |title: &str, f: &dyn Fn(&Score) -> String| {
        println!("\n## {title}\n{head}\n{rule}");
        for (name, _, _, _, sc) in &table {
            println!("| {name} | {} |", sc.iter().map(f).collect::<Vec<_>>().join(" | "));
        }
    };
    print("残り率（%、0 が理想）", &|s| format!("{:.1}", s.left));
    print("見える残り（字の画素の数）", &|s| s.seen.to_string());
    print("壊した（字でない画素の数。括弧内は隣の物）", &|s| {
        if s.near > 0 {
            format!("{} ({})", s.broke, s.near)
        } else {
            s.broke.to_string()
        }
    });
    print("字の下の埋めの誤差（平均、参考）", &|s| format!("{:.1}", s.under));
    print("塗り替えた画素の数", &|s| s.area.to_string());

    // まとめ（作り方ごと。模様の地 = 地の判定が Flat でない場面）
    println!(
        "
## まとめ（全 {} 場面）",
        table.len()
    );
    println!("| 作り方 | 見える残り（計） | 残りが出た場面 | 壊した・隣の物（計） | 壊した・模様の地（計） | 字の下の誤差（平均） | 塗り替えた画素（計） |");
    println!("|---|---|---|---|---|---|---|");
    for (v, name) in VARIANTS.iter().enumerate() {
        let col = || table.iter().map(|r| (&r.1, &r.4[v]));
        let seen: usize = col().map(|(_, s)| s.seen).sum();
        let hit = col().filter(|(_, s)| s.seen > 0).count();
        let near: usize = col().map(|(_, s)| s.near).sum();
        let tex: usize = col().filter(|(c, _)| c.as_str() != "Flat").map(|(_, s)| s.broke - s.near).sum();
        let under = col().map(|(_, s)| s.under).sum::<f32>() / table.len() as f32;
        let area: usize = col().map(|(_, s)| s.area).sum();
        println!("| {name} | {seen} | {hit} | {near} | {tex} | {under:.1} | {area} |");
    }
}

/// 縁取りの見立て（style.rs の `detect_outline`）: 縁の無い字（ClearType・グレー、色つき、暗い地・明るい地）を縁取りと
/// 見間違えず、本当の縁取り（白字・黒縁）は見つける。
#[test]
fn outline_detection_has_no_false_positive_on_clean_text() {
    let p = Painter::new().unwrap();
    let dark = Bg::Flat(c(31.0, 31.0, 31.0));
    let cases = [
        ("緑・暗い地・ClearType 13px", c(78.0, 201.0, 106.0), dark, true, 13.0),
        ("緑・暗い地・ClearType 16px", c(78.0, 201.0, 106.0), dark, true, 16.0),
        ("濃い緑・暗い地・ClearType 14px", c(0.0, 220.0, 0.0), dark, true, 14.0),
        ("黄・暗い地・ClearType 14px", c(255.0, 235.0, 0.0), dark, true, 14.0),
        ("赤・暗い地・ClearType 14px", c(255.0, 60.0, 60.0), dark, true, 14.0),
        ("青・暗い地・ClearType 14px", c(70.0, 140.0, 255.0), dark, true, 14.0),
        ("白・暗い地・ClearType 14px", c(240.0, 240.0, 240.0), dark, true, 14.0),
        ("緑・暗い地・グレー 14px", c(78.0, 201.0, 106.0), dark, false, 14.0),
        ("黒・白地・ClearType 14px", INK, Bg::Flat(WHITE), true, 14.0),
        ("青・白地・ClearType 14px", c(0.0, 90.0, 200.0), Bg::Flat(WHITE), true, 14.0),
        ("緑・明るい地・ClearType 14px", c(0.0, 150.0, 40.0), Bg::Flat(c(245.0, 245.0, 245.0)), true, 14.0),
    ];
    let mut wrong = Vec::new();
    for (name, fg, bg, cleartype, px) in cases {
        let k = Case { cleartype, ..case(name, "vcs.xml workspace.xml Cargo.lock", px, fg, bg) };
        let s = scene(&p, &k);
        let (ink, plane, _, _) = erase::residual_mask(&s.img, s.inner);
        let st = super::style::estimate(&s.img, &ink, s.inner, |x, y| {
            [0, 1, 2].map(|k| plane[k][0] + plane[k][1] * x as f32 + plane[k][2] * y as f32)
        });
        println!("{name}: outline={:?} fg={:?}", st.outline, st.fg.map(|v| v as i32));
        if st.outline.is_some() {
            wrong.push(name);
        }
    }
    assert!(wrong.is_empty(), "縁取りと見間違えた: {wrong:?}");

    // 本当の縁取り（白字・黒縁、模様の地）は見つける
    let k = Case {
        bold: true,
        outline: Some(c(0.0, 0.0, 0.0)),
        ..case("字幕（白字・黒縁）20px", "Press E to open the gate", 20.0, WHITE, Bg::Busy)
    };
    let s = scene(&p, &k);
    let (ink, plane, _, _) = erase::residual_mask(&s.img, s.inner);
    let st = super::style::estimate(&s.img, &ink, s.inner, |x, y| {
        [0, 1, 2].map(|k| plane[k][0] + plane[k][1] * x as f32 + plane[k][2] * y as f32)
    });
    let o = st.outline.expect("白字・黒縁の縁を見つけられない");
    assert!(o.iter().all(|&v| v < 90.0) && st.fg.iter().all(|&v| v > 200.0), "outline={o:?} fg={:?}", st.fg);
}

/// 手動: 縁取りの目視用の絵と、`layout_image_case`（paint.rs）に渡す JSON を `KASANE_OUTLINE_CASES=フォルダ` に書く。
/// 絵は合成（元の画面ではない）。JSON の `outline` に auto / none / always を入れて、描き分けを見る。
#[test]
#[ignore = "目視用の絵を書き出す手動検証"]
fn write_outline_cases() {
    let dir = std::env::var("KASANE_OUTLINE_CASES").expect("KASANE_OUTLINE_CASES");
    let p = Painter::new().unwrap();
    let dark = Bg::Flat(c(31.0, 31.0, 31.0));
    let green_edge = c(120.0, 200.0, 60.0);
    // 中間調の平らな地: 白字との比が 4.5 を下回り、縁を残す所（荒い地では、今の見立てが縁を見つけられない）
    let mid = Bg::Flat(c(130.0, 125.0, 115.0));
    let gate = "Press E to open the gate";
    let cases = [
        (
            "ide_green",
            "Cargo.toml",
            "Cargo の設定ファイル",
            Case { cleartype: true, ..case("", "Cargo.toml", 14.0, c(78.0, 201.0, 106.0), dark) },
        ),
        (
            "game_mid_20",
            gate,
            "Eキーで門を開ける",
            Case { bold: true, outline: Some(c(0.0, 0.0, 0.0)), ..case("", gate, 20.0, WHITE, mid) },
        ),
        (
            "game_mid_40",
            gate,
            "Eキーで門を開ける",
            Case { bold: true, outline: Some(c(0.0, 0.0, 0.0)), ..case("", gate, 40.0, WHITE, mid) },
        ),
        (
            "game_dark_flat",
            gate,
            "Eキーで門を開ける",
            Case {
                bold: true,
                outline: Some(c(0.0, 0.0, 0.0)),
                ..case("", gate, 20.0, WHITE, Bg::Grain(c(74.0, 80.0, 88.0), 7.0))
            },
        ),
        (
            "yellow_green",
            "Quest updated",
            "クエストが更新されました",
            Case {
                bold: true,
                outline: Some(green_edge),
                ..case("", "Quest updated", 20.0, c(255.0, 235.0, 0.0), mid)
            },
        ),
        (
            "plain_mid",
            "Inventory full",
            "持ち物がいっぱいです",
            Case { bold: true, ..case("", "Inventory full", 20.0, WHITE, mid) },
        ),
    ];
    for (name, text, ja, k) in cases {
        let s = scene(&p, &k);
        let mut buf = Vec::new();
        for px in &s.canvas.px {
            buf.extend([px[2], px[1], px[0]].map(|v| v as u8));
        }
        let png_path = format!("{dir}/{name}.png");
        let mut enc = png::Encoder::new(std::fs::File::create(&png_path).unwrap(), CW as u32, CH as u32);
        enc.set_color(png::ColorType::Rgb);
        enc.set_depth(png::BitDepth::Eight);
        enc.write_header().unwrap().write_image_data(&buf).unwrap();
        let t = s.tight;
        let json = serde_json::json!({
            "image": png_path,
            "blocks": [{"text": text, "ja": ja, "lines": [[t.0, t.1, t.2 - t.0, t.3 - t.1]]}],
        });
        std::fs::write(format!("{dir}/{name}.json"), serde_json::to_vec_pretty(&json).unwrap()).unwrap();
    }
}

/// 縁取りの設定が、描いた和文に効く: none は縁なし、auto は原文の縁取りがあって縁が要る所だけ、always は縁の無い字にも付く。
/// 元の絵は合成（白字・黒縁の字幕を、中間調の平らな地と暗い平らな地に置く）。
#[test]
fn outline_setting_changes_the_painted_japanese() {
    use super::ground::Shape;
    use super::render::Source;
    use crate::panel::Outline;
    let p = Painter::new().unwrap();
    let outlined = |bg: Bg, outline: Option<[f32; 3]>, fg: [f32; 3]| {
        let k = Case { bold: true, outline, ..case("", "Press E to open the gate", 20.0, fg, bg) };
        scene(&p, &k)
    };
    // 塗った和文の中の、暗くて不透明な画素の数（縁取りの黒）
    let dark_edge = |s: &Scene, mode: Outline| -> usize {
        let bgra: Vec<u8> = s.canvas.px.iter().flat_map(|q| [q[0] as u8, q[1] as u8, q[2] as u8, 255]).collect();
        let t = s.tight;
        let src = Source {
            pixels: &bgra,
            w: CW,
            h: CH,
            inner: (t.0, t.1, t.2, t.3),
            boxes: &[],
            analysis: (t.0.saturating_sub(12), t.1.saturating_sub(12), (t.2 + 12).min(CW), (t.3 + 12).min(CH)),
            layout: (t.0, t.1, (t.2 + 40).min(CW), t.3),
            source_height: t.3 - t.1,
            ink_em: crate::lang::LATIN_INK_EM,
            placed: false,
            match_original_size: false,
            lines: 1,
            font: None,
            fg: None,
            align: super::typeset::Align::Left,
            scale: 1.0,
            web: false,
            paragraph: false,
            ocr: true,
            outline: mode,
            grow_right: false,
            size: 1.0,
            shrink: None,
            spill: 0,
            spill_right: 0,
            spill_left: 0,
            weights: Default::default(),
            align_known: false,
            keep_out: &[],
            between: (0, usize::MAX),
            shape: Shape::Soft,
            seed: 1,
            force: false,
            family: None,
        };
        let painted = p.paint(&src, "Eキーで門を開ける").unwrap().expect("描けた");
        painted.pixels.chunks_exact(4).filter(|q| q[3] > 200 && q[0].max(q[1]).max(q[2]) < 60).count()
    };
    let mid = outlined(Bg::Flat(c(130.0, 125.0, 115.0)), Some(c(0.0, 0.0, 0.0)), WHITE);
    let dark = outlined(Bg::Flat(c(31.0, 31.0, 31.0)), Some(c(0.0, 0.0, 0.0)), WHITE);
    let plain = outlined(Bg::Flat(c(130.0, 125.0, 115.0)), None, WHITE);
    // 縁が要る（字と地の明るさが近い）原文の縁取りは、auto で付く。none では付かない
    assert!(dark_edge(&mid, Outline::Auto) > 100, "auto: 中間調の地の白字・黒縁には縁が付く");
    assert_eq!(dark_edge(&mid, Outline::None), 0, "none: 縁は付かない");
    // 暗い平らな地の白字は、縁が無くても読める。auto では付けない
    assert_eq!(dark_edge(&dark, Outline::Auto), 0, "auto: 暗い平らな地では付けない");
    // 縁の無い字は、auto では付かず、always では付く
    assert_eq!(dark_edge(&plain, Outline::Auto), 0, "auto: 原文に縁が無ければ付けない");
    assert!(dark_edge(&plain, Outline::Always) > 100, "always: 縁の無い字にも付く");
    assert!(dark_edge(&dark, Outline::Always) > 100, "always: 暗い地でも付く");
}
