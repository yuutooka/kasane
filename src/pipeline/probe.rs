//! ずれの当たりを素早く付ける（2026-12-11）。
//!
//! 見張りの `find_shift_in` は、候補（縦横 ±48 px を近い順に約 9,400 か所、その先は縦）ごとに、文字の箱の全体を
//! 間引いた画素（段落 1 つで数万点）で比べる。外れの候補は違う画素が 2% を超えるまで比べるので、字の多いページの
//! 段落では 1 候補 40〜180 µs かかり、30 px 動いたのを見つけるだけで 0.4 秒、見つからなければ 0.4〜2 秒かかって
//! いた（その間、全部の訳が止まる: docs/follow-cost-2026-12-11.md）。
//!
//! ここでは、文字の箱に散らした目印の点（字の画素、最大 64 点）だけを候補ごとに比べ、目印が合った候補だけを
//! `fit_at`（`find_shift_in` と同じ比べ方）で確かめる。候補の順は `find_shift_in` と同じなので、見つかったずれは
//! `find_shift_in` が 1 px 単位で見つけるずれと同じ（目印が合わずに飛ばした候補が、全体では合うことがあれば別:
//! そのときは見つからないか、後ろの候補になる）。見つからなければ None を返し、見張りはいままでの探し方に任せる
//! （端数の位置に描かれた字・遠くの横のずれ）。

use super::{fit_at, ink_ratio, ring_offsets, MIN_INK, SHIFT_XY};
use crate::geom::{clip, Rect};

/// 目印の点の数の上限と、当たりを付けるのに要る数
const MARKS: usize = 64;
const MIN_MARKS: usize = 12;
/// 字の画素とみなす、箱の明るさの中央値（地）との差
const MARK_CONTRAST: i32 = 60;
/// 目印で当たりを付ける箱の面積の下限（px²）。`pays`
const MIN_AREA: i32 = 10_000;

/// 目印で当たりを付けるのが得な箱か。外れたときの目印の比べは、候補が 1 万か所ほどあるので、箱が小さくても
/// 1 つ 3〜4 ms かかる（揺れるメニューの項目 74x13〜215x35 px で測った）。いままでの探し方（`find_shift_in`）は
/// 候補 1 つの比べが箱の面積にほぼ比例するので、小さな箱ではそちらのほうが速い。字の多いページの段落（400x40 px
/// より大きい）では、いままでの探し方が 30〜60 px の動きを見つけるだけで 0.4〜0.6 秒かかっていた
pub(super) fn pays(at: Rect) -> bool {
    at.w * at.h >= MIN_AREA
}

fn luma(p: &[u8]) -> i32 {
    (p[0] as i32 * 29 + p[1] as i32 * 150 + p[2] as i32 * 77) >> 8
}

/// 文字の箱の画素 `sample`（幅 `w`・高さ `h`、BGRA）に散らした目印の点（箱の中の x, y と、`sample` の中の位置）。
/// 箱を 8x8 に割り、それぞれでいちばん地から離れた字の画素を 1 つ（`find_shift_in` と同じく 3x2 に間引いた点から）。
fn marks(sample: &[u8], w: usize, h: usize) -> Vec<(i32, i32, usize)> {
    let mut hist = [0u32; 256];
    let mut n = 0u32;
    for y in (0..h).step_by(2) {
        for x in (0..w).step_by(3) {
            let i = (y * w + x) * 4;
            hist[luma(&sample[i..i + 3]) as usize] += 1;
            n += 1;
        }
    }
    let mut acc = 0;
    let Some(ground) = (0..256).find(|&k| {
        acc += hist[k];
        acc * 2 >= n
    }) else {
        return Vec::new();
    };
    let ground = ground as i32;
    let mut out = Vec::with_capacity(MARKS);
    for row in 0..8 {
        for col in 0..8 {
            let (y0, y1) = (row * h / 8, (row + 1) * h / 8);
            let (x0, x1) = (col * w / 8, (col + 1) * w / 8);
            let mut best: Option<(i32, usize, usize)> = None;
            for y in (y0 + y0 % 2..y1).step_by(2) {
                for x in (x0 + (3 - x0 % 3) % 3..x1).step_by(3) {
                    let i = (y * w + x) * 4;
                    let d = (luma(&sample[i..i + 3]) - ground).abs();
                    if d > MARK_CONTRAST && best.is_none_or(|(b, _, _)| d > b) {
                        best = Some((d, x, y));
                    }
                }
            }
            if let Some((_, x, y)) = best {
                out.push((x as i32, y as i32, (y * w + x) * 4));
            }
        }
    }
    // 続けて比べる目印が箱の中で離れるように並べ替える（近い目印は外れの候補でも一緒に合いやすい）
    let n = out.len();
    let step = [7usize, 5, 3].into_iter().find(|&k| n % k != 0).unwrap_or(1);
    (0..n).map(|k| out[k * step % n]).collect()
}

/// 描いたときの文字の箱の画素 `sample`（画面の `at` の所）が、今の絵 `img` のどこへ動いたか: `find_shift_in` の
/// 1 px 単位の探し方（縦横 ±SHIFT_XY を近い順 → `far` なら縦だけを見えている範囲の高さまで）を、目印の点で
/// 当たりを付けてから確かめる形。見つからなければ None（`find_shift_in` に任せる）。
pub(super) fn probe_shift(
    img: &crate::wgc::Frame,
    at: Rect,
    sample: &[u8],
    area: Rect,
    far: bool,
) -> Option<(i32, i32)> {
    let (w, h) = (at.w as usize, at.h as usize);
    if w < 8 || h < 4 || sample.len() < w * h * 4 || ink_ratio(&sample[..w * h * 4]) < MIN_INK {
        return None;
    }
    let marks = marks(sample, w, h);
    if marks.len() < MIN_MARKS {
        return None;
    }
    let bounds = clip(area, img.bounds());
    let iw = img.w as usize;
    // 目印の 3 分の 1 を超えて違えば外れ（比べた目印の半分を超えて違ったら、そこで外れ: 外れの候補は数点で決まる）。
    // 見えている目印が半分に満たなければ比べない
    let (allowed, unseen_max) = (marks.len() / 3, marks.len() - marks.len().div_ceil(2));
    let hits = |(dx, dy): (i32, i32)| -> bool {
        let (mut seen, mut unseen, mut bad) = (0usize, 0usize, 0usize);
        for &(x, y, s) in &marks {
            let (gx, gy) = (at.x + dx + x, at.y + dy + y);
            if gx < bounds.x || gy < bounds.y || gx >= bounds.x + bounds.w || gy >= bounds.y + bounds.h {
                unseen += 1;
                if unseen > unseen_max {
                    return false;
                }
                continue;
            }
            seen += 1;
            let i = ((gy - img.origin.1) as usize * iw + (gx - img.origin.0) as usize) * 4;
            let (a, b) = (&sample[s..s + 3], &img.bgra[i..i + 3]);
            if (0..3).any(|k| (a[k] as i32 - b[k] as i32).abs() > 40) {
                bad += 1;
                if bad > allowed || (bad >= 4 && bad * 2 > seen) {
                    return false;
                }
            }
        }
        seen * 2 >= marks.len()
    };
    let check = |d: (i32, i32)| hits(d) && matches!(fit_at(img, at, sample, area, d, (0, 0)), Some(Ok(())));
    if let Some(&d) = ring_offsets().iter().find(|&&d| check(d)) {
        return Some(d);
    }
    if far {
        for d in SHIFT_XY + 1..area.h.max(1) {
            for c in [(0, d), (0, -d)] {
                if check(c) {
                    return Some(c);
                }
            }
        }
    }
    None
}

#[cfg(test)]
mod tests {
    use super::*;

    /// 白い地に、黒い字もどき（6x10 px の升に 1 px の点をでたらめに散らした模様）を 18 px おきの行に並べたページ
    fn page(pw: usize, ph: usize, seed: u32) -> Vec<u8> {
        let mut px = vec![245u8; pw * ph * 4];
        let mut s = seed;
        let mut rnd = |m: u32| {
            s = s.wrapping_mul(1_103_515_245).wrapping_add(12345);
            (s >> 16) % m
        };
        for row in (10..ph.saturating_sub(20)).step_by(18) {
            let mut x = 10 + rnd(8) as usize;
            while x + 10 < pw {
                for y in row..row + 10 {
                    for xx in x..x + 6 {
                        if rnd(10) < 3 {
                            px[(y * pw + xx) * 4..(y * pw + xx) * 4 + 3].fill(25);
                        }
                    }
                }
                x += 8 + if rnd(6) == 0 { 6 } else { 0 };
            }
        }
        px
    }

    /// ページの (ox, oy) から w x h を切り出した窓の絵（画面の (100, 50) にある）
    fn view(page: &[u8], pw: usize, ox: usize, oy: usize, w: u32, h: u32) -> crate::wgc::Frame {
        let mut bgra = Vec::with_capacity((w * h * 4) as usize);
        for y in 0..h as usize {
            let start = ((oy + y) * pw + ox) * 4;
            bgra.extend_from_slice(&page[start..start + w as usize * 4]);
        }
        crate::wgc::Frame { w, h, bgra, origin: (100, 50), id: 1, time: 0, dirty: None }
    }

    fn crop(img: &crate::wgc::Frame, r: Rect) -> Vec<u8> {
        img.crop(r).unwrap()
    }

    #[test]
    fn finds_the_same_shift_as_the_full_search() {
        let (pw, ph) = (900usize, 1400usize);
        let p = page(pw, ph, 7);
        let before = view(&p, pw, 100, 300, 640, 480);
        let area = before.bounds();
        // 段落 1 つ（4 行）と、1 行の短い箱
        for at in [Rect { x: 160, y: 140, w: 400, h: 70 }, Rect { x: 300, y: 260, w: 120, h: 14 }] {
            let sample = crop(&before, at);
            for (dx, dy) in [(0, 10), (0, -13), (3, 30), (-20, 5), (0, 60), (0, -80), (7, 47)] {
                let after = view(&p, pw, (100 - dx) as usize, (300 - dy) as usize, 640, 480);
                let full = super::super::find_shift_in(&after, at, &sample, area, None, true, true);
                assert_eq!(full, Some((dx, dy)), "full search {at:?} {dx},{dy}");
                assert_eq!(probe_shift(&after, at, &sample, area, true), full, "probe {at:?} {dx},{dy}");
            }
        }
    }

    #[test]
    fn stays_near_unless_asked_to_look_far() {
        let (pw, ph) = (900usize, 1400usize);
        let p = page(pw, ph, 11);
        let before = view(&p, pw, 100, 300, 640, 480);
        let at = Rect { x: 160, y: 300, w: 400, h: 70 };
        let sample = crop(&before, at);
        let after = view(&p, pw, 100, 400, 640, 480);
        assert_eq!(probe_shift(&after, at, &sample, before.bounds(), false), None);
        assert_eq!(probe_shift(&after, at, &sample, before.bounds(), true), Some((0, -100)));
    }

    #[test]
    fn gives_up_when_the_text_is_gone() {
        let (pw, ph) = (900usize, 1400usize);
        let p = page(pw, ph, 3);
        let other = page(pw, ph, 4);
        let before = view(&p, pw, 100, 300, 640, 480);
        let at = Rect { x: 160, y: 140, w: 400, h: 70 };
        let sample = crop(&before, at);
        let after = view(&other, pw, 100, 300, 640, 480);
        assert_eq!(probe_shift(&after, at, &sample, before.bounds(), true), None);
        // 字の少ない箱（地だけ）は当たりを付けない
        let blank = vec![245u8; (at.w * at.h * 4) as usize];
        assert_eq!(probe_shift(&before, at, &blank, before.bounds(), true), None);
    }

    #[test]
    fn only_pays_for_paragraph_sized_boxes() {
        // 揺れるメニューの項目（小さな箱）には使わず、段落には使う
        assert!(!pays(Rect { x: 0, y: 0, w: 74, h: 13 }));
        assert!(!pays(Rect { x: 0, y: 0, w: 215, h: 35 }));
        assert!(pays(Rect { x: 0, y: 0, w: 400, h: 70 }));
    }
}
