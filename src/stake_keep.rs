//! 杭の段2。描いた時点の原文と同じ位置・同じ形であることを確かめる。

use crate::geom::{clip, relative, Rect};
use crate::stake::{self, Act, Bgra, Gray, Stake, Verdict};
use crate::wgc::Frame;

/// OCR の入力画像に打つ杭。座標はすべて画面の物理 px。
pub struct ReadStake {
    pub text: String,
    pub at: Rect,
    pub view: Rect,
    pub frame_id: u64,
    pub lost: bool,
    pub moved: bool,
    pub confirmations: u8,
    pub shape: PaintedStakes,
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn follows_from_the_read_frame_across_moves_and_stops_at_disappearance() {
        let at = Rect { x: -150, y: 280, w: 80, h: 22 };
        let frame = |id, shift: Option<(i32, i32)>| {
            let mut bgra = vec![32; 160 * 100 * 4];
            if let Some((dx, dy)) = shift {
                for y in 2..20 {
                    for x in 3..75 {
                        let letter = x / 9;
                        if (x % 9 == 2 && y > letter % 4)
                            || (x % 9 < 7 && y == 3 + letter)
                            || (x % 9 == 6 && y >= 13 - letter && y < 19)
                        {
                            let j = 4 * (((y + 30 + dy) * 160 + x + 30 + dx) as usize);
                            bgra[j..j + 3].fill(218);
                        }
                    }
                }
            }
            Frame { w: 160, h: 100, bgra, origin: (-180, 250), id, time: 1, dirty: None }
        };
        let first = frame(1, Some((0, 0)));
        let shape = PaintedStakes::plant(&first.bgra, first.bounds(), at, &[at]).unwrap();
        let mut a = ReadStake {
            text: "restore".into(),
            at,
            view: first.bounds(),
            frame_id: 1,
            lost: false,
            moved: false,
            confirmations: 0,
            shape,
        };
        for (id, dx, dy) in [(2, 1, 4), (3, 3, 8), (4, 3, 8)] {
            a.follow(&frame(id, Some((dx, dy))));
            assert!(!a.lost && a.moved);
            assert_eq!((a.at.x, a.at.y), (at.x + dx, at.y + dy));
        }
        a.follow(&frame(5, None));
        assert!(a.lost);
        a.follow(&frame(6, Some((3, 8))));
        assert!(a.lost);
    }
}

impl ReadStake {
    pub fn ready(&self, frame_id: u64) -> bool {
        self.frame_id == frame_id && self.moved && !self.lost && self.confirmations >= 2
    }

    /// 追跡を失った単独行とその続きが、OCR 入力の位置に残っているか。
    pub(crate) fn recheck(&self, lines: &[Rect], area: Rect, read: &[u8], now: &Frame) -> Option<ReadPatch> {
        let count = i64::from(area.w) * i64::from(area.h);
        if !self.lost || self.moved || lines != [self.at] || clip(self.at, area) != self.at
            || !(1..=48 * 1024).contains(&count)
        {
            return None;
        }
        let rows = bgra_rows(read, self.view, area)?;
        let mut pixels = Vec::with_capacity(count as usize * 4);
        for row in rows {
            pixels.extend_from_slice(row);
        }
        let patch = ReadPatch { area, pixels };
        patch.matches(now).then_some(patch)
    }

    pub fn follow(&mut self, img: &Frame) {
        if self.lost || self.frame_id == img.id {
            return;
        }
        self.frame_id = img.id;
        self.confirmations = self.confirmations.saturating_add(1);
        if self.shape.confirms(&img.bgra, img.bounds(), self.at, self.view) {
            return;
        }
        if let Some((dx, dy)) = self.shape.movement(img, self.at, self.view) {
            self.at.x += dx;
            self.at.y += dy;
            self.moved = true;
        } else {
            self.lost = true;
        }
    }
}

/// 再確認した OCR 入力の切り抜き。表示直前にも同じ位置の全画素を比べる。
pub(crate) struct ReadPatch {
    area: Rect,
    pixels: Vec<u8>,
}

impl ReadPatch {
    pub(crate) fn matches(&self, now: &Frame) -> bool {
        let Some(rows) = bgra_rows(&now.bgra, now.bounds(), self.area) else { return false };
        // 文末の句読点など、一部だけの大きな変化を平均でならさない。
        self.pixels.chunks_exact(self.area.w as usize * 4).zip(rows).all(|(old, new)| {
            old.iter().zip(new).all(|(a, b)| a.abs_diff(*b) <= 12)
        })
    }
}

/// 同じ画面座標の範囲を、切り抜いた OCR 入力と窓のフレームのどちらからも読む。
pub(crate) fn bgra_rows(pixels: &[u8], bounds: Rect, area: Rect) -> Option<impl Iterator<Item = &[u8]>> {
    if area.w <= 0 || area.h <= 0 || clip(area, bounds) != area {
        return None;
    }
    let stride = (bounds.w as usize).checked_mul(4)?;
    if pixels.len() != stride.checked_mul(bounds.h as usize)? {
        return None;
    }
    let r = relative(area, bounds);
    let left = r.x as usize * 4;
    let right = left + r.w as usize * 4;
    Some(pixels.chunks_exact(stride).skip(r.y as usize).take(r.h as usize).map(move |row| &row[left..right]))
}

pub struct PaintedStakes {
    lines: Vec<Stake>,
    width: i32,
    height: i32,
    original: Vec<u8>,
    dark: usize,
    light: usize,
}

/// pixels は region の BGRA。文字の箱が切れていれば判定を見送る。
fn crop_luma(pixels: &[u8], region: Rect, core: Rect) -> Option<Vec<u8>> {
    if core.w <= 0 || core.h <= 0 || clip(core, region) != core {
        return None;
    }
    let (w, h) = (region.w as usize, region.h as usize);
    if w.checked_mul(h)?.checked_mul(4)? != pixels.len() {
        return None;
    }
    let r = relative(core, region);
    Some(stake::luma_rect(
        &Bgra { w, h, px: pixels },
        r.x as usize,
        r.y as usize,
        (r.x + r.w) as usize,
        (r.y + r.h) as usize,
    ))
}

impl PaintedStakes {
    /// 先頭行の杭が示す近くの位置で、全行と行間をもう一度確かめる。
    pub fn movement(&self, img: &Frame, at: Rect, view: Rect) -> Option<(i32, i32)> {
        if (at.w, at.h) != (self.width, self.height) || clip(at, view) != at {
            return None;
        }
        let line = self.lines.first()?;
        let radius = (line.nr / 2).clamp(2, 12);
        let bgra = Bgra { w: img.w as usize, h: img.h as usize, px: &img.bgra };
        let pred = (at.x - img.origin.0, at.y - img.origin.1);
        let mut r = stake::check_bgra(&bgra, line, radius, pred)?;
        r.tx -= pred.0 as f32;
        r.ty -= pred.1 as f32;
        if r.rho < 0.90 || r.gap < 0.03 || stake::verdict(&r) != Verdict::Moved {
            return None;
        }
        let (dx, dy) = (r.tx.round() as i32, r.ty.round() as i32);
        let dest = Rect { x: at.x + dx, y: at.y + dy, ..at };
        ((dx, dy) != (0, 0) && self.confirms(&img.bgra, img.bounds(), dest, view)).then_some((dx, dy))
    }

    pub fn plant(pixels: &[u8], region: Rect, core: Rect, lines: &[Rect]) -> Option<Self> {
        // Watch only small text blocks on the synchronous display path.
        if lines.is_empty() || lines.len() > 4 || i64::from(core.w) * i64::from(core.h) > 24_576 {
            return None;
        }
        let original = crop_luma(pixels, region, core)?;
        let gray = Gray { w: core.w as usize, h: core.h as usize, px: &original };
        let mut stakes = Vec::with_capacity(lines.len());
        for &line in lines {
            if clip(line, core) != line {
                return None;
            }
            let r = relative(line, core);
            let s = stake::plant(&gray, (r.x, r.y, r.x + r.w, r.y + r.h))?;
            if s.x_flat || s.y_flat {
                return None;
            }
            stakes.push(s);
        }
        let dark = (0..original.len()).min_by_key(|&i| original[i])?;
        let light = (0..original.len()).max_by_key(|&i| original[i])?;
        if original[light] - original[dark] < 48 {
            return None;
        }
        let planted = Self { lines: stakes, width: core.w, height: core.h, original, dark, light };
        planted.matches_palette(pixels, region, core).then_some(planted)
    }

    // crop_luma checked the bounds and stride. Use the painted coverage of every
    // pixel to predict all three colour channels from the two current endpoints.
    // An isoluminant mark would be invisible to the grayscale stakes alone.
    fn matches_palette(&self, pixels: &[u8], region: Rect, core: Rect) -> bool {
        let r = relative(core, region);
        let stride = region.w as usize * 4;
        let width = core.w as usize;
        let origin = r.y as usize * stride + r.x as usize * 4;
        let colour = |i: usize| {
            let at = origin + i / width * stride + i % width * 4;
            &pixels[at..at + 3]
        };
        let (dark, light) = (colour(self.dark), colour(self.light));
        let low = i32::from(self.original[self.dark]);
        let span = i32::from(self.original[self.light]) - low;
        for (y, row) in self.original.chunks_exact(width).enumerate() {
            let at = origin + y * stride;
            for (&a, p) in row.iter().zip(pixels[at..at + width * 4].chunks_exact(4)) {
                let level = i32::from(a) - low;
                for k in 0..3 {
                    let actual = i32::from(p[k]) - i32::from(dark[k]);
                    let range = i32::from(light[k]) - i32::from(dark[k]);
                    if (actual * span - range * level).abs() > 5 * span {
                        return false;
                    }
                }
            }
        }
        true
    }

    pub fn confirms(&self, pixels: &[u8], part: Rect, core: Rect, view: Rect) -> bool {
        if core.w != self.width || core.h != self.height || clip(core, view) != core {
            return false;
        }
        let Some(now) = crop_luma(pixels, part, core) else { return false };
        // The row/column projections alone can miss a changed digit. Require the
        // same positive contrast/brightness transform at every pixel, including
        // the gaps between lines. Reject low contrast and disappearing text.
        let span = i32::from(self.original[self.light]) - i32::from(self.original[self.dark]);
        let new_low = i32::from(now[self.dark]);
        let new_span = i32::from(now[self.light]) - new_low;
        if new_span < 48 || new_span * 3 < span {
            return false;
        }
        if !self.matches_palette(pixels, part, core) {
            return false;
        }
        let gray = Gray { w: core.w as usize, h: core.h as usize, px: &now };
        self.lines.iter().all(|s| {
            stake::check(&gray, s, 0, (0, 0)).is_some_and(|r| {
                let v = stake::verdict(&r);
                matches!(v, Verdict::Same | Verdict::Colour) && stake::act(&r, v) == Act::Keep
            })
        })
    }
}
