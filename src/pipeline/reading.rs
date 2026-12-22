//! 取り込み原寸での確認。読む係が 1 枚を読むときだけ使う。
use crate::geom::Rect;
use std::sync::OnceLock;

pub(super) fn enabled() -> bool {
    static ENV: OnceLock<Option<bool>> = OnceLock::new();
    crate::panel::clean_reading(&ENV, "KASANE_READING")
}

fn low(p: &[u8]) -> u8 {
    p[0].min(p[1]).min(p[2])
}

fn high(p: &[u8]) -> u8 {
    p[0].max(p[1]).max(p[2])
}

// 明るい無彩色に近い字が、暗い地に何行も揃う場合だけを扱う。
// 背景の明るい色は明度では字に似るが、3 色の少なくとも 1 つが弱い。
fn ink(p: &[u8]) -> bool {
    low(p) >= 156 && high(p) - low(p) < 64
}

// 横は 4 画素おき。縦に続く細い線や小さい飾りは行の上下端を決めない。
// 離れた絵が同じ高さにあったら、無理に分けずその行を見送る。
fn bands(px: &[u8], w: usize) -> Vec<(Rect, i32)> {
    let mut out = Vec::new();
    let mut start = 0;
    let mut left = w;
    let mut right = 0;
    let mut total = 0;
    let mut moment = 0u64;
    for (y, row) in px.chunks_exact(w * 4).enumerate() {
        let mut n = 0;
        let mut sum = 0u64;
        let mut a = w;
        let mut b = 0;
        for (i, p) in row.chunks(16).enumerate() {
            if ink(p) {
                a = a.min(i * 4);
                b = i * 4;
                sum += b as u64;
                n += 1;
            }
        }
        if n >= 6 {
            left = left.min(a);
            right = right.max(b);
            total += n * 4;
            moment += sum;
            continue;
        }
        let h = y - start;
        let width = (right + 1).saturating_sub(left);
        if (16..=64).contains(&h)
            && (3 * h..=20 * h).contains(&width)
            && (width * h / 9..=width * h / 2).contains(&total)
        {
            out.push((
                Rect { x: left as i32, y: start as i32, w: width as i32, h: h as i32 },
                (moment / (total / 4) as u64) as i32,
            ));
        }
        start = y + 1;
        left = w;
        right = 0;
        total = 0;
        moment = 0;
    }
    out
}

pub(super) struct Saved(Vec<(Rect, Vec<u8>)>);

impl Saved {
    // 保持・割付・変化の判定に加工した絵が渡らないようにする。
    pub(super) fn restore(self, px: &mut [u8], w: usize) {
        for (r, saved) in self.0.into_iter().rev() {
            for (dy, row) in saved.chunks_exact(r.w as usize * 4).enumerate() {
                let i = ((r.y as usize + dy) * w + r.x as usize) * 4;
                px[i..i + row.len()].copy_from_slice(row);
            }
        }
    }
}

// 行間に小さな注記、左に色の違う見出しがないか。4 画素おきの投影では
// 細い字が丸ごと抜け得るので、消す前に原寸で明暗の往復を確認する。
fn other_strokes(px: &[u8], w: usize, roi: Rect, r: Rect, center: i32) -> bool {
    let mut dense = 0;
    let mut between = 0;
    let height = (px.len() / 4 / w) as i32;
    // 注記の一部だけが加工範囲にかかる場合も見る。
    for y in (r.y - r.h).max(0)..(r.y + 2 * r.h).min(height) {
        let margin = y < r.y - 2 || y > r.y + r.h + 1;
        let n = if margin { roi.w } else { center - roi.x };
        let i = (y as usize * w + roi.x as usize) * 4;
        let row = &px[i..i + n as usize * 4];
        // 中央揃えの短い注記は 1 本の線だけでも残す。端は外からの物が
        // 通るため、ここでは行の中央半分で、実際に消す範囲だけを数える。
        if margin && (roi.y..roi.y + roi.h).contains(&y) {
            let mid = center - roi.x;
            let start = (mid - r.w / 4).max(0) as usize;
            let end = (mid + r.w / 4 + 1).min(n) as usize;
            between += row[start * 4..end * 4].chunks_exact(4).filter(|p| ink(p)).count();
            if between >= r.h as usize / 2 {
                return true;
            }
        }
        let mut rise = None;
        let mut strokes = 0;
        for (x, pair) in row.windows(8).step_by(4).enumerate() {
            let (a, b) = pair.split_at(4);
            if !margin && (ink(a) || ink(b)) {
                rise = None;
                continue;
            }
            let (a, b) = (high(a), high(b));
            if b >= 140 && b.saturating_sub(a) >= 85 {
                rise = Some(x);
            } else if a >= 130 && a.saturating_sub(b) >= 70 {
                if rise.take().is_some_and(|start| x - start <= r.h as usize / 5) {
                    strokes += 1;
                }
            }
        }
        let required = if margin { 5 } else { 4 };
        if strokes >= required {
            dense += 1;
            if dense >= 2 {
                return true;
            }
        }
    }
    false
}

// 広い空きの手前に、帯の中だけに収まった縦線があれば、番号・記号・
// 細い字の可能性がある。離れた位置にある帯外の線を除去の根拠にしない。
fn detached(inside: &[u8], outside: &[u8], h: usize) -> bool {
    let Some(gap) = inside.windows(h / 2).rposition(|a| a.iter().all(|&n| n == 0)) else {
        return false;
    };
    let pad = h / 5;
    inside[..gap].iter().enumerate().any(|(x, &n)| {
        n as usize * 4 >= h && outside[x.saturating_sub(pad)..(x + pad + 1).min(outside.len())].iter().all(|&n| n == 0)
    })
}

pub(super) fn isolate(px: &mut [u8], w: usize) -> Saved {
    let mut saved = Saved(Vec::new());
    if w < 64 || px.len() / 4 / w < 80 {
        return saved;
    }
    let area = Rect { x: 0, y: 0, w: w as i32, h: (px.len() / 4 / w) as i32 };
    let rows = bands(px, w);
    for &(r, center) in &rows {
        let h = r.h;
        // 小さな字は色の下限で細い線まで消える。隣の行としての検査には残す。
        if h < 24 {
            continue;
        }
        // 幅の違う中央揃えの行。外側の細い物が動いても重心はほぼ動かない。
        let group = rows
            .iter()
            .filter(|(b, c)| (b.h - h).abs() * 5 <= h && (b.y - r.y).abs() <= 12 * h && (*c - center).abs() <= h);
        if group.clone().take(3).count() < 3 {
            continue;
        }
        let column = group.map(|&(b, _)| b).reduce(crate::geom::union).unwrap();
        let above = if r.y == column.y { h / 2 } else { h * 3 / 4 };
        let below = if r.y + h == column.y + column.h { h / 2 } else { h * 3 / 4 };
        let roi = crate::geom::clip(
            area,
            Rect { x: column.x - 5 * h, y: r.y - above, w: column.w + 6 * h, h: h + above + below },
        );
        if rows.iter().any(|&(b, _)| b != r && crate::geom::clip(roi, b).h > 0) {
            continue;
        }
        let range = |y: i32| {
            let i = (y as usize * w + roi.x as usize) * 4;
            i..i + roi.w as usize * 4
        };
        // 明るい色の濃い模様が左にあること。上下に別の字があれば触れない。
        let mut color = 0;
        let mut dark = 0;
        let mut hist = [0u32; 256];
        let mut lows = [0u32; 256];
        let mut crowded = false;
        let mut inside = vec![0u8; (center - roi.x) as usize];
        let mut outside = vec![0u8; inside.len()];
        for y in roi.y..roi.y + roi.h {
            let row = &px[range(y)];
            let border = y < r.y - 1 || y > r.y + h;
            let count = if border { &mut outside } else { &mut inside };
            for (n, p) in count.iter_mut().zip(row.chunks_exact(4)) {
                *n += ink(p) as u8;
            }
            if border {
                crowded |= y >= r.y - h / 3
                    && y < r.y + h + h / 3
                    && row.chunks_exact(4).filter(|p| ink(p)).take(h as usize / 2).count() >= h as usize / 2;
            } else {
                dark += row.chunks_exact(4).filter(|p| high(p) < 96).count();
                for p in row[inside.len() * 4..].chunks_exact(4).filter(|p| ink(p)) {
                    hist[high(p) as usize] += 1;
                    lows[low(p) as usize] += 1;
                }
                color +=
                    row[..inside.len() * 4].chunks_exact(4).filter(|p| high(p) >= 64 && high(p) - low(p) >= 40).count();
            }
        }
        if crowded || color < (h * h / 8) as usize || dark * 3 < (roi.w * h) as usize {
            continue;
        }
        // 字とは離れていて、帯の外にも同じ明るさの線がある場合だけ、隙間で分ける。
        let mut left = 0;
        let gap = (2 * h / 3) as usize;
        if let Some(x) = inside.windows(gap).rposition(|a| a.iter().all(|&n| n == 0)) {
            if inside[..x].iter().map(|&n| i32::from(n)).sum::<i32>() <= h * h / 6
                && outside[..x + gap].iter().map(|&n| i32::from(n)).sum::<i32>() >= h / 2
            {
                left = x + gap / 2;
            }
        }
        // 右半分に繰り返すインクの色を基準にする。上限は帯を横切る物の近くでだけ使う。
        let count = hist.iter().sum::<u32>();
        let median = |bins: &[u32]| {
            let mut n = 0;
            bins.iter()
                .position(|&f| {
                    n += f;
                    n > count / 2
                })
                .unwrap_or(255)
        };
        let peak = median(&hist);
        if count < (h * h / 4) as u32
            || hist[peak.saturating_sub(16)..(peak + 17).min(256)].iter().sum::<u32>() * 4 < count * 3
        {
            continue;
        }
        // 行間は上下の加工範囲で共有する。途中で別の字を見つけた場合も
        // 片側だけ消してしまわないよう、この読み全体を元の入力に戻す。
        if detached(&inside, &outside, h as usize) || other_strokes(px, w, roi, r, center) {
            saved.restore(px, w);
            return Saved(Vec::new());
        }
        let cap = peak + 14;
        let floor = (median(&lows) * 3 / 5) as u8;
        let mut old = Vec::with_capacity((roi.w * roi.h * 4) as usize);
        for y in roi.y..roi.y + roi.h {
            let row = &mut px[range(y)];
            old.extend_from_slice(row);
            for (x, p) in row.chunks_exact_mut(4).enumerate() {
                // 細く上下を貫く物は字の帯の外に残さない。帯内は重なった字を守る。
                let over = (high(p) as usize > cap || low(p) < 156)
                    && x < inside.len()
                    && outside[x.saturating_sub(4)..(x + 5).min(inside.len())].iter().any(|&n| n >= 4);
                let v = if !over && x >= left && y >= r.y - 1 && y <= r.y + h {
                    low(p).saturating_sub(floor).saturating_mul(3)
                } else {
                    0
                };
                p[..3].fill(v);
            }
        }
        saved.0.push((roi, old));
    }
    saved
}

#[cfg(test)]
mod tests {
    use super::*;

    fn stripes(n: usize, color: [u8; 4]) -> Vec<u8> {
        let mut px = vec![0; 320 * 200 * 4];
        for i in 0..n {
            for y in 20 + 60 * i..44 + 60 * i {
                for x in 20..240 {
                    let at = (y * 320 + x) * 4;
                    let p = if x < 100 {
                        color
                    } else if x % 12 < 4 {
                        [215, 220, 225, 255]
                    } else {
                        [0, 0, 0, 255]
                    };
                    px[at..at + 4].copy_from_slice(&p);
                }
            }
        }
        px
    }

    #[test]
    fn restores_capture_including_alpha() {
        let mut px = stripes(3, [12, 60, 155, 250]);
        let original = px.clone();
        let saved = isolate(&mut px, 320);
        assert_eq!(saved.0.len(), 3);
        assert!(original != px);
        saved.restore(&mut px, 320);
        assert!(original == px);
    }

    #[test]
    fn isolated_pair_or_neutral_background_is_untouched() {
        for mut px in [stripes(2, [12, 60, 155, 250]), stripes(3, [50, 50, 50, 250])] {
            let original = px.clone();
            assert!(isolate(&mut px, 320).0.is_empty());
            assert!(original == px);
        }
    }

    #[test]
    fn narrow_strokes_in_a_later_margin_cancel_the_entire_edit() {
        let mut px = stripes(3, [12, 60, 155, 250]);
        for y in 124..130 {
            for x in (110..150).step_by(6) {
                let i = (y * 320 + x) * 4;
                px[i..i + 3].copy_from_slice(&[5, 50, 225]);
            }
        }
        let original = px.clone();
        assert!(isolate(&mut px, 320).0.is_empty());
        assert!(original == px);
    }

    #[test]
    fn a_remote_crossing_does_not_disqualify_a_short_prefix() {
        let mut inside = [0; 60];
        inside[18] = 8;
        inside[38..].fill(12);
        let mut outside = [0; 60];
        outside[2] = 16;
        assert!(detached(&inside, &outside, 28));
        outside[19] = 8;
        assert!(!detached(&inside, &outside, 28));
    }

    #[test]
    fn a_single_stroke_in_the_gap_is_enough_to_keep_the_input() {
        let mut px = stripes(3, [12, 60, 155, 250]);
        for y in 124..132 {
            let i = (y * 320 + 160) * 4;
            px[i..i + 8].fill(225);
        }
        let original = px.clone();
        assert!(isolate(&mut px, 320).0.is_empty());
        assert!(original == px);
    }

    #[test]
    fn do_not_threshold_small_bands() {
        let mut px = stripes(3, [12, 60, 155, 250]);
        for y in [43, 103, 163] {
            px[y * 320 * 4..(y + 1) * 320 * 4].fill(0);
        }
        assert_eq!(bands(&px, 320).len(), 3);
        assert!(isolate(&mut px, 320).0.is_empty());
    }
}
