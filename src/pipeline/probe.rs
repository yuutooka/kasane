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
//! （遠くの横のずれ）。
//!
//! 端数の位置に描かれた字（縮めて映した画面・ゲーム）は、正しい所でも縁の画素が違い、1 px 単位では合わない。
//! いままでの探し方は 1 px 単位の候補を全部比べ終えてから端数を試すので、字の多いページでは時間切れ
//! （`SEARCH_BUDGET`）になり、動くたびに訳を隠していた（1920x1080 の録画を 1840x1036 に縮めて流すと 1 回に 24〜95 回、
//! 縮めなければ 6〜11 回: 2026-12-25）。目印は端数の位置でもほとんど合うので、目印が合って 1 px 単位では合わなかった所の
//! うち、惜しかった所だけを端数の位置として確かめる（違いの散り方も見る: `lumps`）。

use super::{fit_at, ink_ratio, ring_offsets, MIN_INK, SHIFT_XY};
use crate::geom::{clip, Rect};

/// 目印の点の数の上限と、当たりを付けるのに要る数
const MARKS: usize = 64;
const MIN_MARKS: usize = 12;
/// 字の画素とみなす、箱の明るさの中央値（地）との差
const MARK_CONTRAST: i32 = 60;
/// 端数の位置として確かめる所の数（惜しかった順）
const BETWEEN: usize = 4;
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
/// 当たりを付けてから確かめる形。近くに合う所が無ければ、惜しかった所を端数の位置としても確かめる。見つからなければ
/// None（`find_shift_in` に任せる）。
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
    // 目印は合ったのに 1 px 単位では合わなかった所: 違う画素が許す数を超えるまでに比べた数（多いほど惜しい）と、ずれ
    let near: std::cell::RefCell<Vec<(usize, (i32, i32))>> = Default::default();
    let check = |d: (i32, i32)| -> bool {
        if !hits(d) {
            return false;
        }
        match fit_at(img, at, sample, area, d, (0, 0)) {
            Some(Ok(())) => true,
            // 1 px 以内は入れない: 動いていない字の一部が書き換わっただけでも、隣の画素との間の濃さなら合ってしまう
            Some(Err(n)) if d.0.abs().max(d.1.abs()) > 1 => {
                near.borrow_mut().push((n, d));
                false
            }
            _ => false,
        }
    };
    if let Some(d) = ring_offsets().iter().copied().find(|&d| check(d)) {
        return Some(d);
    }
    let whole = far
        .then(|| (SHIFT_XY + 1..area.h.max(1)).flat_map(|d| [(0, d), (0, -d)]).find(|&d| check(d)))
        .flatten();
    // 端数の位置: 惜しかった所を、隣の画素（縦か横）との間の濃さも同じとみなして確かめる（誤差は 1 px 未満）。1 字だけ違う
    // 行もこの比べ方では合ってしまうので、違いが 1 か所に固まった所は外し、違いがいちばん固まっていない所を選ぶ。遠くに
    // 1 px 単位で合う所があれば、それとも比べる
    let mut near = near.into_inner();
    near.sort_by_key(|&(n, _)| std::cmp::Reverse(n));
    let between = near.into_iter().take(BETWEEN).filter_map(|(_, d)| {
        let f = [(0, 1), (1, 0)].into_iter().find(|&f| matches!(fit_at(img, at, sample, area, d, f), Some(Ok(()))))?;
        let (worst, usual) = lumps(img, at, sample, bounds, d, f);
        (worst < 8 || worst * 2 <= usual * 5 + 8).then_some((worst, d))
    });
    let Some((worst, d)) = between.min_by_key(|&(worst, _)| worst) else { return whole };
    whole.filter(|&d| lumps(img, at, sample, bounds, d, (0, 1)).0 <= worst).or(Some(d))
}

/// `sample` を `(dx, dy)` へ動かした所で、`fit_at` の端数の比べ方（`(fx, fy)`）でも違う画素が、どう散っているか:
/// 16 px 角の升ごとに数えて、いちばん多い升の数と、字のある升の数を並べた 4 分の 3 の所の数。同じ字が端数だけずれた
/// 所では、縁の画素の違いが全体に薄く散る。1 字だけ違う別の行では、その字の升に固まる（「CPU …」と「GPU …」が並ぶ
/// 画面で、訳が下の行へ動いた。2026-12-25）。間引くと 1 字の違いが数画素しか残らないので、全部の画素を見る。
fn lumps(
    img: &crate::wgc::Frame,
    at: Rect,
    sample: &[u8],
    bounds: Rect,
    (dx, dy): (i32, i32),
    (fx, fy): (i32, i32),
) -> (u32, u32) {
    const CELL: usize = 16;
    let v = clip(Rect { x: at.x + dx, y: at.y + dy, ..at }, bounds);
    let (w, iw) = (at.w as usize, img.w as usize);
    let cols = w.div_ceil(CELL);
    // 升ごとの、違う画素の数と、明るさの幅（字があるか）
    let mut cells = vec![(0u32, 255i32, 0i32); cols * (at.h as usize).div_ceil(CELL)];
    let now = |x: i32, y: i32| {
        let i = ((y - img.origin.1) as usize * iw + (x - img.origin.0) as usize) * 4;
        &img.bgra[i..i + 3]
    };
    for y in v.y..v.y + v.h {
        for x in v.x..v.x + v.w {
            let (sx, sy) = ((x - dx - at.x) as usize, (y - dy - at.y) as usize);
            let old = &sample[(sy * w + sx) * 4..][..3];
            let cell = &mut cells[sy / CELL * cols + sx / CELL];
            let l = luma(old);
            (cell.1, cell.2) = (cell.1.min(l), cell.2.max(l));
            let p = now(x, y);
            if (0..3).all(|k| (old[k] as i32 - p[k] as i32).abs() <= 40) {
                continue;
            }
            let mixed = [(x - fx, y - fy), (x + fx, y + fy)].into_iter().any(|(nx, ny)| {
                let inside = (bounds.x..bounds.x + bounds.w).contains(&nx) && (bounds.y..bounds.y + bounds.h).contains(&ny);
                inside
                    && (0..3).all(|k| {
                        let (a, b) = (p[k] as i32, now(nx, ny)[k] as i32);
                        (a.min(b) - 20..=a.max(b) + 20).contains(&(old[k] as i32))
                    })
            });
            cell.0 += u32::from(!mixed);
        }
    }
    let worst = cells.iter().map(|c| c.0).max().unwrap_or(0);
    let mut text: Vec<u32> = cells.iter().filter(|c| c.2 - c.1 > MARK_CONTRAST).map(|c| c.0).collect();
    let at = text.len() * 3 / 4;
    let usual = if text.is_empty() { 0 } else { *text.select_nth_unstable(at).1 };
    (worst, usual)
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

    /// 太さ 5 px の字のページ（`page` を 5 倍にしたもの。比べる画素の間引き 3x2 で割り切れない大きさ）の、縦に端数
    /// `oy` から切り出した窓の絵: 上下の行の間の濃さ（縮めて映した画面・ゲームの字は、動くと端数の位置に描かれる）
    fn between(page: &[u8], pw: usize, ox: usize, oy: f32, w: u32, h: u32) -> crate::wgc::Frame {
        let mut bgra = Vec::with_capacity((w * h * 4) as usize);
        for y in 0..h as usize {
            let (row, f) = ((oy + y as f32) as usize, (oy + y as f32).fract());
            for x in 0..w as usize {
                let at = |r: usize| page[(r / 5 * pw + (ox + x) / 5) * 4] as f32;
                let v = (at(row) * (1.0 - f) + at(row + 1) * f).round() as u8;
                bgra.extend_from_slice(&[v, v, v, 255]);
            }
        }
        crate::wgc::Frame { w, h, bgra, origin: (100, 50), id: 1, time: 0, dirty: None }
    }

    #[test]
    fn finds_text_that_stops_between_pixels() {
        let (pw, ph) = (400usize, 500usize);
        let p = page(pw, ph, 7);
        let at = Rect { x: 160, y: 200, w: 400, h: 150 };
        let before = between(&p, pw, 100, 300.0, 640, 480);
        let sample = crop(&before, at);
        for moved in [9.5f32, 28.6, -19.4, 44.3, 57.5] {
            let after = between(&p, pw, 100, 300.0 + moved, 640, 480);
            let d = probe_shift(&after, at, &sample, before.bounds(), true);
            assert!(d.is_some_and(|(dx, dy)| dx == 0 && (dy as f32 + moved).abs() < 1.0), "{moved}: {d:?}");
        }
    }

    #[test]
    fn a_small_change_in_still_text_is_not_a_move() {
        let (pw, ph) = (400usize, 500usize);
        let p = page(pw, ph, 7);
        let at = Rect { x: 160, y: 200, w: 400, h: 150 };
        let before = between(&p, pw, 100, 300.0, 640, 480);
        let sample = crop(&before, at);
        // 段落の中の 1 語だけが変わった（字は動いていない）
        let mut after = before;
        for y in 240..264usize {
            for x in 200..260usize {
                let i = ((y - 50) * 640 + x - 100) * 4;
                after.bgra[i..i + 3].fill(if (x / 5 + y / 5) % 2 == 0 { 25 } else { 245 });
            }
        }
        assert_eq!(probe_shift(&after, at, &sample, after.bounds(), true), None);
    }

    /// 1 字だけ違う行（「CPU …」と「GPU …」）が並ぶページ: 本物が端数の位置へ動けば本物を、画面の外へ出れば何も選ばない
    #[test]
    fn a_row_that_differs_in_one_letter_is_not_the_text() {
        let (pw, ph) = (400usize, 700usize);
        let mut p = page(pw, ph, 7);
        // 箱の所の行（元の大きさで 300 行目から 40 行）を 60 行下にも置き、その 1 字（6x10）だけを変える
        for y in (90..130usize).rev() {
            p.copy_within(y * pw * 4..(y + 1) * pw * 4, (y + 60) * pw * 4);
        }
        for y in 160..170usize {
            for x in 60..66usize {
                p[((y + 4) * pw + x) * 4..((y + 4) * pw + x) * 4 + 3].fill(if (x + y) % 2 == 0 { 25 } else { 245 });
            }
        }
        let at = Rect { x: 160, y: 200, w: 400, h: 150 };
        let before = between(&p, pw, 100, 300.0, 640, 480);
        let sample = crop(&before, at);
        for (moved, found) in [(130.4f32, true), (-20.6, true), (330.4, false), (345.6, false)] {
            let after = between(&p, pw, 100, 300.0 + moved, 640, 480);
            let d = probe_shift(&after, at, &sample, before.bounds(), true);
            assert_eq!(d.is_some(), found, "{moved}: {d:?}");
            assert!(d.is_none_or(|(dx, dy)| dx == 0 && (dy as f32 + moved).abs() < 1.0), "{moved}: {d:?}");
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
