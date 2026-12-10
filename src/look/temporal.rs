//! Restore text-covered pixels from recent raw window captures on a ground refresh.
//! Only a uniquely matching translation of the surrounding background can supply donors.
use super::ground::{self, Recipe};
use crate::geom::Rect;

#[derive(Clone, Copy)]
pub struct Stamp {
    pub region: Rect,
    pub capture: Rect,
    pub time: i64, // WGC SystemRelativeTime, in 100 ns units
}

const MAX_AGE: i64 = 7_500_000;

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
struct Pixel {
    index: usize,
    bgr: [u8; 3], // unpremultiplied, copied from a raw capture
    direct: bool, // only a direct observation may be passed on to the next move
}

#[derive(Default)]
pub struct History {
    stamp: Option<Stamp>,
    direct_time: Option<i64>,
    restored: Vec<Pixel>, // in raster order, so prior donors can be looked up by position
}

impl History {
    pub fn restored_indices(&self) -> impl Iterator<Item = usize> + '_ {
        self.restored.iter().map(|p| p.index)
    }

    pub fn at(stamp: Option<Stamp>) -> Self {
        Self { stamp, ..Self::default() }
    }

    pub fn observe(&self, stamp: Option<Stamp>, recipe: &Recipe, previous: &[u8], current: &[u8]) -> Self {
        let mut next = Self::at(stamp);
        let Some((old, now)) = self.stamp.zip(stamp) else { return next };
        if old.region != now.region
            || old.capture != now.capture
            || !(0..=MAX_AGE).contains(&now.time.saturating_sub(old.time))
            || previous.len() != current.len()
            || recipe.oriented.is_some()
        {
            return next;
        }
        if previous == current {
            next.restored.clone_from(&self.restored);
            next.direct_time = self.direct_time;
            return next;
        }
        if now.time == old.time {
            return next;
        }
        let pair = Pair { r: recipe, previous, current };
        if let Some(shift) = pair.translation() {
            let older = self.direct_time.filter(|t| (1..=MAX_AGE).contains(&now.time.saturating_sub(*t)));
            let donors = if older.is_some() { &self.restored[..] } else { &[] };
            pair.restore(shift, donors, &mut next.restored);
            if next.restored.iter().any(|p| p.direct) {
                next.direct_time = Some(old.time);
            } else {
                // Without a fresh exposed donor there is no independent evidence that
                // the text is still covering the moving background (e.g. page scroll).
                next.restored.clear();
            }
        }
        next
    }

    pub fn rebuild(&self, current: &[u8], r: &Recipe, careful: bool) -> Vec<u8> {
        if self.restored.is_empty() {
            return ground::rebuild(current, r, careful);
        }
        if !careful {
            if let Some(mut layer) = ground::button_layer(current, r) {
                self.apply(r, &mut layer);
                return layer;
            }
            return ground::quick_layer(current, r, self.restored.iter().map(|p| (p.index, p.bgr)));
        }
        let mut pixels = ground::rebuild(current, r, true);
        self.apply(r, &mut pixels);
        pixels
    }

    fn apply(&self, r: &Recipe, ground: &mut [u8]) {
        for p in &self.restored {
            let alpha = u32::from(r.shape[p.index]);
            for (channel, colour) in p.bgr.iter().enumerate() {
                ground[4 * p.index + channel] = ((u32::from(*colour) * alpha + 127) / 255) as u8;
            }
        }
    }
}

struct Pair<'a> {
    r: &'a Recipe,
    previous: &'a [u8],
    current: &'a [u8],
}

impl Pair<'_> {
    /// Coordinates are local to the placement. Keep donors inside the area in which
    /// the renderer actually looked for text.
    fn index(&self, x: i32, y: i32) -> Option<usize> {
        let (x0, y0, x1, y1) = self.r.analysis;
        (x >= x0 as i32 && x < x1 as i32 && y >= y0 as i32 && y < y1 as i32).then(|| y as usize * self.r.w + x as usize)
    }

    fn matches(&self, p: usize, q: usize) -> bool {
        self.current[4 * p..4 * p + 3] == self.previous[4 * q..4 * q + 3]
    }

    /// Vote using at most 72 background samples. Repeated/flat textures give several
    /// good displacements and are rejected. The zero shift competes with every move.
    fn translation(&self) -> Option<(i32, i32)> {
        let (x0, y0, x1, y1) = self.r.analysis;
        let w = x1.checked_sub(x0)?;
        let h = y1.checked_sub(y0)?;
        if w < 12 || h < 6 || w * h > 128 * 1024 {
            return None;
        }
        let mut probes = Vec::with_capacity(72);
        for row in 0..6 {
            for col in 0..12 {
                // Stagger the columns so repeated strokes do not cover each row's probes.
                let x = x0 + (4 * col + 1 + row % 3) * w / 48;
                let y = y0 + (2 * row + 1) * h / 12;
                let p = y * self.r.w + x;
                if self.r.mask[p] == 0 {
                    probes.push((x as i32, y as i32, p));
                }
            }
        }
        let mut best = (0, (0, 0));
        let mut second = 0;
        for dy in -8..=8 {
            for dx in -8..=8 {
                let mut hits = 0;
                let mut count = 0;
                for &(x, y, p) in &probes {
                    let Some(q) = self.index(x + dx, y + dy) else { continue };
                    if self.r.mask[q] != 0 {
                        continue;
                    }
                    count += 1;
                    hits += usize::from(self.matches(p, q));
                }
                if count < 12 || count * 2 < probes.len() {
                    continue;
                }
                let score = hits * 100 / count;
                if score > best.0 {
                    second = best.0;
                    best = (score, (dx, dy));
                } else {
                    second = second.max(score);
                }
            }
        }
        (best.0 >= 90 && best.0 >= second + 12 && best.1 != (0, 0)).then_some(best.1)
    }

    /// Require agreeing visible neighbours on opposite sides. A second independently
    /// moving layer or a newly appeared edge near this hole can veto a global match.
    fn supported(&self, x: i32, y: i32, (dx, dy): (i32, i32)) -> bool {
        let mut bracketed = false;
        for (sx, sy) in [(3, 0), (0, 3), (4, 3), (4, -3)] {
            let mut both = true;
            for sign in [-1, 1] {
                let (a, b) = (x + sign * sx, y + sign * sy);
                match self.index(a, b).zip(self.index(a + dx, b + dy)) {
                    Some((p, q)) if self.r.mask[p] == 0 && self.r.mask[q] == 0 => {
                        if !self.matches(p, q) {
                            return false;
                        }
                    }
                    _ => both = false,
                }
            }
            bracketed |= both;
        }
        bracketed
    }

    fn restore(&self, shift: (i32, i32), older: &[Pixel], restored: &mut Vec<Pixel>) {
        let (x0, y0, x1, y1) = self.r.analysis;
        for y in y0..y1 {
            for x in x0..x1 {
                let p = y * self.r.w + x;
                let alpha = self.r.shape[p] as u32;
                if self.r.mask[p] == 0 || alpha == 0 {
                    continue;
                }
                let (sx, sy) = (x as i32 + shift.0, y as i32 + shift.1);
                let Some(q) = self.index(sx, sy) else { continue };
                let direct = self.r.mask[q] == 0;
                let bgr = if direct {
                    // Leave a 1 px margin around observed text, including antialiasing.
                    let clear = (sy - 1..=sy + 1)
                        .all(|b| (sx - 1..=sx + 1).all(|a| self.index(a, b).is_some_and(|i| self.r.mask[i] == 0)));
                    if !clear || self.matches(p, q) {
                        continue;
                    }
                    [self.previous[4 * q], self.previous[4 * q + 1], self.previous[4 * q + 2]]
                } else {
                    // That spot was hidden on the last frame. Use only an original
                    // colour we verified there on its preceding move. The current
                    // stroke must still stand at p and its surroundings must agree.
                    if !self.matches(p, p) {
                        continue;
                    }
                    let Ok(i) = older.binary_search_by_key(&q, |pixel| pixel.index) else { continue };
                    if !older[i].direct || self.current[4 * p..4 * p + 3] == older[i].bgr {
                        continue;
                    }
                    older[i].bgr
                };
                if !self.supported(x as i32, y as i32, shift) {
                    continue;
                }
                restored.push(Pixel { index: p, bgr, direct });
            }
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::look::ground::rebuild;

    fn recipe(w: usize, h: usize) -> Recipe {
        let mut mask = vec![0; w * h];
        for y in h / 3..2 * h / 3 {
            for x in 12..w - 12 {
                if x % 17 < 3 || (y == h / 2 && x % 17 < 10) {
                    mask[y * w + x] = 1;
                }
            }
        }
        let shape = mask.iter().enumerate().map(|(i, &v)| if i % 5 == 0 { v * 128 } else { v * 255 }).collect();
        Recipe {
            face: None,
            oriented: None,
            w,
            h,
            mask,
            shape,
            inner: (12, h / 3, w - 12, 2 * h / 3),
            analysis: (0, 0, w, h),
            em: 14.0,
        }
    }

    fn stamp(r: &Recipe, time: i64) -> Option<Stamp> {
        let region = Rect { x: 0, y: 0, w: r.w as i32, h: r.h as i32 };
        Some(Stamp { region, capture: region, time })
    }

    // A reproducible coloured texture with a known clean plate. Seed changes cut
    // the scene, while moving its coordinates simulates a fixed HUD over scenery.
    fn scene(r: &Recipe, dx: usize, dy: usize, seed: u32) -> (Vec<u8>, Vec<u8>) {
        let mut clean = Vec::new();
        for y in 0..r.h {
            for x in 0..r.w {
                let n = ((x + dx) as u32).wrapping_mul(0x9e3779b9) ^ ((y + dy) as u32).wrapping_mul(0x85ebca6b) ^ seed;
                let mut colour = (n ^ (n >> 15)).wrapping_mul(0x27d4eb2d).to_le_bytes();
                colour[3] = 255;
                clean.extend_from_slice(&colour);
            }
        }
        let mut raw = clean.clone();
        for (p, px) in raw.chunks_exact_mut(4).enumerate() {
            if r.mask[p] != 0 {
                px.copy_from_slice(&[255; 4]);
            }
        }
        (raw, clean)
    }

    #[test]
    fn moving_background_restores_observed_pixels_and_keeps_them_once_still() {
        let r = recipe(128, 48);
        let (old, _) = scene(&r, 0, 0, 1);
        let (now, clean) = scene(&r, 6, 2, 1);
        let quick = rebuild(&now, &r, false);
        let next = History::at(stamp(&r, 1)).observe(stamp(&r, 400_001), &r, &old, &now);
        let out = next.rebuild(&now, &r, false);
        let mut recovered = vec![false; r.w * r.h];
        for p in next.restored.iter().map(|p| p.index) {
            recovered[p] = true;
            assert_ne!(r.mask[p], 0);
            for c in 0..3 {
                let expected = (clean[4 * p + c] as u32 * r.shape[p] as u32 + 127) / 255;
                assert_eq!(out[4 * p + c] as u32, expected);
            }
            assert_eq!(out[4 * p + 3], r.shape[p]);
        }
        let holes = r.mask.iter().filter(|&&m| m != 0).count();
        assert!(next.restored.len() * 2 > holes);
        let stable = next.observe(stamp(&r, 4_400_001), &r, &now, &now);
        let careful = stable.rebuild(&now, &r, true);
        assert_eq!(stable.restored, next.restored);
        for (p, hit) in recovered.into_iter().enumerate() {
            let block = 4 * p..4 * p + 4;
            if hit {
                assert_eq!(careful[block.clone()], out[block]);
            } else {
                assert_eq!(out[block.clone()], quick[block]);
            }
        }
    }

    #[test]
    fn uncertain_motion_scene_cut_and_invalid_history_keep_the_normal_fill() {
        let r = recipe(96, 36);
        let (old, _) = scene(&r, 0, 0, 1);
        let (cut, _) = scene(&r, 0, 0, 777);
        let (moved, _) = scene(&r, 5, 0, 1);
        // Translate text and background together, including the true covered pixels.
        let mut scrolling = old.clone();
        for row in scrolling.chunks_exact_mut(r.w * 4) {
            row.rotate_left(5 * 4);
        }
        let mut stripes = old.clone();
        for (p, px) in stripes.chunks_exact_mut(4).enumerate() {
            px.fill(if (p % r.w) % 4 < 2 { 200 } else { 30 });
        }
        let mut shifted = stripes.clone();
        shifted.rotate_left(4);
        let moved_stamp = stamp(&r, 22).map(|s| Stamp { region: Rect { x: 1, ..s.region }, ..s });
        for (before, now, source, end) in [
            (&old, &cut, stamp(&r, 1), stamp(&r, 22)),
            (&old, &moved, None, stamp(&r, 22)),
            (&old, &moved, stamp(&r, 1), None),
            (&old, &moved, stamp(&r, 1), moved_stamp),
            (&old, &moved, stamp(&r, 1), stamp(&r, 8_000_001)),
            (&old, &moved, stamp(&r, 22), stamp(&r, 1)),
            (&old, &old, stamp(&r, 1), stamp(&r, 22)),
            (&old, &scrolling, stamp(&r, 1), stamp(&r, 22)),
            (&stripes, &shifted, stamp(&r, 1), stamp(&r, 22)),
        ] {
            let baseline = rebuild(now, &r, false);
            let next = History::at(source).observe(end, &r, before, now);
            let out = next.rebuild(now, &r, false);
            assert!(next.restored.is_empty());
            assert_eq!(out, baseline);
        }
    }

    #[test]
    fn restores_text_using_the_mask_extracted_from_the_capture() {
        use crate::look::erase::{erase_with, Hint, Rgb};
        let mut r = recipe(128, 48);
        let truth_mask = r.mask.clone();
        let raw = |dx| {
            let (mut frame, _) = scene(&r, dx, 0, 1);
            for (i, pixel) in frame.chunks_exact_mut(4).enumerate() {
                if truth_mask[i] == 0 {
                    for channel in &mut pixel[..3] {
                        *channel = 40 + *channel / 16;
                    }
                }
            }
            frame
        };
        let (previous, current) = (raw(0), raw(6));
        let img = Rgb::from_bgra(r.w, r.h, &previous);
        r.mask = erase_with(&img, r.inner, 1, Hint::Lines(&[r.inner], 2)).mask;
        r.shape = r.mask.iter().map(|m| m * 255).collect();
        let next = History::at(stamp(&r, 1)).observe(stamp(&r, 400_001), &r, &previous, &current);
        let out = next.rebuild(&current, &r, false);
        let restored_ink = next.restored.iter().filter(|p| truth_mask[p.index] != 0).count();
        assert!(restored_ink > 0);
        let (_, clean) = scene(&r, 6, 0, 1);
        for p in next.restored.iter().map(|p| p.index) {
            for c in 0..3 {
                assert_eq!(out[4 * p + c], 40 + clean[4 * p + c] / 16);
            }
        }
    }

    #[test]
    fn mixed_motion_is_vetoed_at_the_individual_hole() {
        let r = recipe(128, 48);
        let (old, _) = scene(&r, 0, 0, 1);
        let (mut now, _) = scene(&r, 6, 0, 1);
        let (x, y) = (34, 20);
        now[4 * (y * r.w + x - 3)..4 * (y * r.w + x - 3) + 3].fill(0);
        let baseline = rebuild(&now, &r, false);
        let next = History::at(stamp(&r, 1)).observe(stamp(&r, 22), &r, &old, &now);
        let out = next.rebuild(&now, &r, false);
        assert!(!next.restored.is_empty() && !next.restored.iter().any(|p| p.index == y * r.w + x));
        assert_eq!(out[4 * (y * r.w + x)..4 * (y * r.w + x) + 4], baseline[4 * (y * r.w + x)..4 * (y * r.w + x) + 4]);
    }

    #[test]
    fn older_donors_only_fill_gaps_and_do_not_propagate() {
        let r = recipe(128, 48);
        let mut prior = History::at(stamp(&r, 1));
        let (mut before, _) = scene(&r, 0, 0, 1);
        let mut extras = 0;
        for (step, dx) in [6, 8, 10, 12].into_iter().enumerate() {
            let (now, clean) = scene(&r, dx, 0, 1);
            let time = stamp(&r, 1 + (step as i64 + 1) * 400_000);
            let newest_only = History::at(prior.stamp).observe(time, &r, &before, &now);
            let both = prior.observe(time, &r, &before, &now);
            let recent: Vec<_> = both.restored.iter().filter(|p| p.direct).copied().collect();
            assert_eq!(recent, newest_only.restored);
            for pixel in &both.restored {
                let p = pixel.index;
                assert_eq!(pixel.bgr, clean[4 * p..4 * p + 3]);
                if !pixel.direct {
                    extras += 1;
                    let q = p + 2; // all moves after the first are +2 in source coordinates
                    let donor = prior.restored.iter().find(|v| v.index == q).unwrap();
                    assert!(donor.direct);
                    assert_eq!(pixel.bgr, donor.bgr);
                }
            }
            let mut fallback_first = rebuild(&now, &r, false);
            both.apply(&r, &mut fallback_first);
            assert_eq!(both.rebuild(&now, &r, false), fallback_first);
            prior = both;
            before = now;
        }
        assert!(extras > 0);
    }

    #[test]
    fn expiry_and_a_scene_cut_drop_older_evidence() {
        let r = recipe(128, 48);
        let (a, _) = scene(&r, 0, 0, 1);
        let (b, _) = scene(&r, 6, 0, 1);
        let (c, _) = scene(&r, 8, 0, 1);
        let (cut, _) = scene(&r, 8, 0, 77);
        let first = History::at(stamp(&r, 1)).observe(stamp(&r, 4_000_001), &r, &a, &b);
        assert!(!first.restored.is_empty());
        let held = first.observe(stamp(&r, 6_000_001), &r, &b, &b);
        assert_eq!(held.direct_time, first.direct_time);
        let expired = held.observe(stamp(&r, 8_000_001), &r, &b, &c);
        assert!(!expired.restored.is_empty() && expired.restored.iter().all(|p| p.direct));
        let reset = first.observe(stamp(&r, 4_400_001), &r, &b, &cut);
        assert!(reset.restored.is_empty() && reset.direct_time.is_none());
        assert_eq!(reset.rebuild(&cut, &r, false), rebuild(&cut, &r, false));
    }

    #[test]
    fn a_local_background_change_vetoes_the_older_colour() {
        let r = recipe(128, 48);
        let (a, _) = scene(&r, 0, 0, 1);
        let (b, _) = scene(&r, 6, 0, 1);
        let (mut c, _) = scene(&r, 8, 0, 1);
        let middle = History::at(stamp(&r, 1)).observe(stamp(&r, 400_001), &r, &a, &b);
        let time = stamp(&r, 800_001);
        let clean = middle.observe(time, &r, &b, &c);
        let i = clean.restored.iter().find(|p| !p.direct).unwrap().index;
        let (x, y) = (i % r.w, i / r.w);
        // Locally replace the surrounding layer, leaving the fixed text intact.
        for row in y.saturating_sub(4)..=(y + 4).min(r.h - 1) {
            for col in x.saturating_sub(4)..=(x + 4).min(r.w - 1) {
                let j = row * r.w + col;
                if r.mask[j] == 0 {
                    c[4 * j..4 * j + 3].fill(0);
                }
            }
        }
        let changed = middle.observe(time, &r, &b, &c);
        assert!(!changed.restored.is_empty());
        assert!(!changed.restored.iter().any(|p| p.index == i));
        let out = changed.rebuild(&c, &r, false);
        let fallback = rebuild(&c, &r, false);
        assert_eq!(out[4 * i..4 * i + 4], fallback[4 * i..4 * i + 4]);
    }

    /// cargo test --release temporal_ground_cost -- --ignored --nocapture
    #[test]
    #[ignore]
    fn temporal_ground_cost() {
        for (w, h) in [(256, 64), (512, 96), (768, 128)] {
            let mut r = recipe(w, h);
            r.shape = ground::shape(&ground::ShapeInput {
                w,
                h,
                mask: &r.mask,
                kind: ground::Shape::Soft,
                em: r.em,
                lines: &[r.inner],
                ja_boxes: &[],
                solid: None,
                keep_out: &[],
                seed: 1,
            });
            let (a, _) = scene(&r, 0, 0, 1);
            let (b, _) = scene(&r, 6, 2, 1);
            let holes = r.mask.iter().filter(|&&v| v != 0).count();
            let one = History::at(stamp(&r, 400_001));
            let two = History::at(stamp(&r, 1)).observe(one.stamp, &r, &a, &b);
            for (dx, dy, seed) in [(12, 4, 1), (8, 2, 1), (8, 2, 99)] {
                let (c, clean) = scene(&r, dx, dy, seed);
                let time = stamp(&r, 800_001);
                let single = one.observe(time, &r, &b, &c);
                let both = two.observe(time, &r, &b, &c);
                for pixel in &both.restored {
                    let p = 4 * pixel.index;
                    assert_eq!(pixel.bgr, clean[p..p + 3]);
                }
                let mut reference = rebuild(&c, &r, false);
                both.apply(&r, &mut reference);
                assert_eq!(both.rebuild(&c, &r, false), reference);
                let mut times: [Vec<u128>; 3] = Default::default();
                for i in 0..120 {
                    for j in 0..3 {
                        let k = (i + j) % 3;
                        let history = if k == 0 { &one } else { &two };
                        let start = std::time::Instant::now();
                        let out = if k == 2 {
                            history.observe(time, &r, &b, &c).rebuild(&c, &r, false)
                        } else {
                            let mut out = rebuild(&c, &r, false);
                            history.observe(time, &r, &b, &c).apply(&r, &mut out);
                            out
                        };
                        std::hint::black_box(out);
                        if i >= 20 {
                            times[k].push(start.elapsed().as_micros());
                        }
                    }
                }
                let quantiles = times.map(|mut t| {
                    t.sort_unstable();
                    (t[49], t[94])
                });
                println!("{w}x{h} move=({},{}) seed={seed} count={}/{} -> {}/{}; total us p50/p95 [one-late, two-late, two-first]: {quantiles:?}",
                    dx-6,dy-2,single.restored.len(),holes,both.restored.len(),holes);
            }
        }
    }
}
