//! 訳文の縁取り（字の外側の別の色の縁）を付けるか・何色か・どれだけの太さかの決まり。
//!
//! 見立て（元の字に縁があるか）は style.rs の `detect_outline`。ここはそれを描く側の決まりに直す:
//! - 設定 `outline`（panel.rs の `Outline`）: auto は見立てのとおり、ただし読みにくくなる所では付けない。
//!   none は付けない。always は見立てが無くても、字と逆の明るさの細い縁を付ける。
//! - 太さは字の大きさ（em）で決める。大きな字で細すぎず、小さな字で太すぎない。
//! - 色は [B, G, R]（Rgb と同じ並び。0〜255）。
use crate::panel::Outline;

/// 縁の太さ（片側。px）: em の 6 %。1 px 以上、4 px 以下（16 方向にずらして重ねる描き方で、4 px を超えると縁が波打つ）
const WIDTH_PER_EM: f32 = 0.06;
const WIDTH_MIN: f32 = 1.0;
const WIDTH_MAX: f32 = 4.0;
/// 元に縁が無いのに付ける縁（always）は、細くする: em の 4 %（1〜3 px）
const SYNTH_PER_EM: f32 = 0.04;
const SYNTH_MAX: f32 = 3.0;

/// 字の色と縁の色の明るさの比（WCAG のコントラスト比）の下限。これより近いと、縁が字を引き立てず、
/// 色相が違っても（黄と緑）縁が字の輪郭を濁らせて、かえって読みにくい
pub const MIN_FILL_EDGE: f32 = 2.0;
/// 字の色と地の明るさの比が、これ以上なら、縁が無くても読める（WCAG の通常の文字の基準 AA）
pub const READABLE: f32 = 4.5;
/// 地が平らと見る、残差の標準偏差（erase.rs の `residual_mask` の σ）の上限。これより荒い地（絵・模様）では、
/// 字の中心の地の色が字のどこでも当てはまるとは限らないので、縁を残す
pub const FLAT_SIGMA: f32 = 10.0;

/// sRGB（0〜255）の 1 成分を線形の光の量（0〜1）にする
fn linear(v: f32) -> f32 {
    let c = (v / 255.0).clamp(0.0, 1.0);
    if c <= 0.04045 {
        c / 12.92
    } else {
        ((c + 0.055) / 1.055).powf(2.4)
    }
}

/// 相対輝度（0〜1。WCAG）。色は [B, G, R]
pub fn luminance(c: [f32; 3]) -> f32 {
    0.0722 * linear(c[0]) + 0.7152 * linear(c[1]) + 0.2126 * linear(c[2])
}

/// 2 色の明るさの比（1〜21。WCAG のコントラスト比）。色は [B, G, R]
pub fn contrast(a: [f32; 3], b: [f32; 3]) -> f32 {
    let (la, lb) = (luminance(a), luminance(b));
    (la.max(lb) + 0.05) / (la.min(lb) + 0.05)
}

/// 縁の太さ（px）。`em` は描く和文の em（px）。`synthetic` は、元に縁が無いのに付ける縁（always）
pub fn width(em: f32, synthetic: bool) -> f32 {
    if !em.is_finite() {
        return WIDTH_MIN;
    }
    if synthetic {
        (em * SYNTH_PER_EM).clamp(WIDTH_MIN, SYNTH_MAX)
    } else {
        (em * WIDTH_PER_EM).clamp(WIDTH_MIN, WIDTH_MAX)
    }
}

/// 字と逆の明るさの縁の色: 明るい字には黒、暗い字には白（字との比が高い方）
pub fn opposite(fill: [f32; 3]) -> [f32; 3] {
    if contrast(fill, [0.0; 3]) >= contrast(fill, [255.0; 3]) {
        [0.0; 3]
    } else {
        [255.0; 3]
    }
}

/// 見立てた縁の色 `detected`（無ければ None）と、字の色 `fill`・地の色 `bg`・地の荒さ `sigma` から、
/// 描く縁の色を決める（None なら縁を付けない）。
pub fn choose(mode: Outline, fill: [f32; 3], detected: Option<[f32; 3]>, bg: [f32; 3], sigma: f32) -> Option<[f32; 3]> {
    match mode {
        Outline::None => None,
        Outline::Auto => {
            let edge = detected?;
            if contrast(fill, edge) < MIN_FILL_EDGE {
                return None;
            }
            // 平らな地で、縁が無くても読める色なら付けない（IDE の一覧の緑の字など。縁は重く見えるだけ）
            if sigma <= FLAT_SIGMA && contrast(fill, bg) >= READABLE {
                return None;
            }
            Some(edge)
        }
        Outline::Always => {
            // 見立てた縁があって字と見分けがつくなら、それを使う（元の見た目に近い）。無ければ逆の明るさ
            Some(detected.filter(|&e| contrast(fill, e) >= MIN_FILL_EDGE).unwrap_or_else(|| opposite(fill)))
        }
    }
}

/// `choose` の結果に、描く太さ（px）を添える。`detected` が無くて always で付けるときは細い縁
pub fn plan(
    mode: Outline,
    fill: [f32; 3],
    detected: Option<[f32; 3]>,
    bg: [f32; 3],
    sigma: f32,
    em: f32,
) -> Option<([f32; 3], f32)> {
    let colour = choose(mode, fill, detected, bg, sigma)?;
    let synthetic = detected.is_none_or(|e| e != colour);
    Some((colour, width(em, synthetic)))
}

#[cfg(test)]
mod tests {
    use super::*;

    const fn c(r: f32, g: f32, b: f32) -> [f32; 3] {
        [b, g, r]
    }
    const BLACK: [f32; 3] = [0.0; 3];
    const WHITE: [f32; 3] = [255.0; 3];

    #[test]
    fn contrast_ratio_matches_wcag() {
        assert!((contrast(BLACK, WHITE) - 21.0).abs() < 0.01);
        assert!((contrast(WHITE, WHITE) - 1.0).abs() < 1e-4);
        // 並びを入れ替えても同じ
        assert_eq!(
            contrast(c(10.0, 200.0, 30.0), c(250.0, 250.0, 0.0)),
            contrast(c(250.0, 250.0, 0.0), c(10.0, 200.0, 30.0))
        );
        // R と B を取り違えていない（赤は緑より暗く、青はもっと暗い）
        assert!(luminance(c(0.0, 255.0, 0.0)) > luminance(c(255.0, 0.0, 0.0)));
        assert!(luminance(c(255.0, 0.0, 0.0)) > luminance(c(0.0, 0.0, 255.0)));
    }

    #[test]
    fn width_follows_the_em_within_limits() {
        assert_eq!(width(10.0, false), 1.0); // 小さな字: 0.6 → 下限 1 px
        assert_eq!(width(16.0, false), 1.0); // 0.96 → 1 px
        assert!((width(30.0, false) - 1.8).abs() < 1e-5);
        assert_eq!(width(200.0, false), 4.0); // 大きな字: 上限
        assert!(width(100.0, true) <= 3.0 && width(100.0, true) < width(100.0, false));
        assert!(width(f32::NAN, false) >= 1.0);
        // 大きいほど太く（上限まで）
        let mut prev = 0.0;
        for em in (8..120).step_by(4) {
            let w = width(em as f32, false);
            assert!(w >= prev && (1.0..=4.0).contains(&w));
            prev = w;
        }
    }

    #[test]
    fn none_never_outlines_and_auto_needs_a_detection() {
        let (fill, edge, bg) = (WHITE, BLACK, c(90.0, 100.0, 120.0));
        assert_eq!(choose(Outline::None, fill, Some(edge), bg, 30.0), None);
        assert_eq!(choose(Outline::Auto, fill, None, bg, 30.0), None);
        assert_eq!(choose(Outline::Auto, fill, Some(edge), bg, 30.0), Some(edge));
    }

    #[test]
    fn auto_drops_an_edge_that_is_close_to_the_fill_in_lightness() {
        // 黄の字に、緑の縁（色相は違うが明るさが近い）
        let yellow = c(255.0, 235.0, 0.0);
        let green = c(150.0, 220.0, 40.0);
        assert!(contrast(yellow, green) < MIN_FILL_EDGE);
        assert_eq!(choose(Outline::Auto, yellow, Some(green), c(60.0, 60.0, 60.0), 40.0), None);
        // 暗い縁なら付ける
        assert_eq!(choose(Outline::Auto, yellow, Some(c(40.0, 30.0, 0.0)), c(60.0, 60.0, 60.0), 40.0).is_some(), true);
    }

    #[test]
    fn auto_drops_a_dark_edge_on_a_flat_ground_where_the_fill_reads_anyway() {
        // IDE の一覧: 暗い地（30 前後）に緑の字。縁（地とほぼ同じ暗さ）は重く見えるだけ
        let (green, ground) = (c(78.0, 201.0, 106.0), c(31.0, 31.0, 31.0));
        assert!(contrast(green, ground) >= READABLE);
        assert_eq!(choose(Outline::Auto, green, Some(c(10.0, 10.0, 10.0)), ground, 2.0), None);
        // 同じ字でも、地が荒い（絵・模様）なら縁を残す
        assert!(choose(Outline::Auto, green, Some(c(10.0, 10.0, 10.0)), ground, 25.0).is_some());
    }

    #[test]
    fn auto_keeps_a_game_outline_when_the_ground_is_close_in_lightness() {
        // 白字・黒縁、地は明るい空（字との比が低い）: 平らでも縁が要る
        let sky = c(190.0, 215.0, 245.0);
        assert!(contrast(WHITE, sky) < READABLE);
        assert_eq!(choose(Outline::Auto, WHITE, Some(BLACK), sky, 3.0), Some(BLACK));
    }

    #[test]
    fn always_adds_an_opposite_edge_and_keeps_a_usable_detected_one() {
        assert_eq!(choose(Outline::Always, WHITE, None, c(30.0, 30.0, 30.0), 2.0), Some(BLACK));
        assert_eq!(choose(Outline::Always, c(20.0, 20.0, 30.0), None, c(200.0, 200.0, 200.0), 2.0), Some(WHITE));
        // 見立てた縁が使えるならそれ。字と近すぎるなら逆の明るさに替える
        let dark = c(20.0, 20.0, 60.0);
        assert_eq!(choose(Outline::Always, WHITE, Some(dark), BLACK, 2.0), Some(dark));
        assert_eq!(
            choose(Outline::Always, c(250.0, 250.0, 250.0), Some(c(240.0, 240.0, 240.0)), BLACK, 2.0),
            Some(BLACK)
        );
    }

    #[test]
    fn plan_gives_a_thin_edge_only_for_a_synthesised_one() {
        let ground = c(30.0, 30.0, 30.0);
        let (col, w) = plan(Outline::Always, WHITE, None, ground, 2.0, 50.0).unwrap();
        assert_eq!(col, BLACK);
        assert!((w - 2.0).abs() < 1e-5);
        let (_, w) = plan(Outline::Auto, WHITE, Some(BLACK), c(120.0, 120.0, 120.0), 30.0, 50.0).unwrap();
        assert!((w - 3.0).abs() < 1e-5);
        assert_eq!(plan(Outline::None, WHITE, Some(BLACK), ground, 2.0, 50.0), None);
    }
}
