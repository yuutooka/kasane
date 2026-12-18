//! Experimental local edit check. Called only after an ambiguous zero shift.
use super::{clip, edit, Placement, Rect};
use crate::stake_keep::bgra_rows;
use std::hash::{DefaultHasher, Hash, Hasher};
use std::path::{Path, PathBuf};
use std::sync::{Mutex, OnceLock};
use std::time::{Duration, Instant};

#[cfg(target_arch = "x86_64")]
mod net;
#[cfg(target_arch = "x86_64")]
pub(super) use net::predict;
#[cfg(not(target_arch = "x86_64"))]
pub(super) fn predict(_: &mut Option<std::fs::File>, _: &std::path::Path, _: &[u8]) -> Option<[f32; 6]> {
    None
}

const W: usize = 160;
const H: usize = 48;
const GAP: Duration = Duration::from_millis(250);

// Same crop as cases.py. Both bounds are relative to the window. Only
// read the intersection of the old sample, current frame and visible area.
pub(super) fn tile(s: &Placement, now: &[u8], bounds: Rect, view: Rect) -> Option<Vec<u8>> {
    let r = s.rel;
    let area = clip(
        clip(s.region, bounds),
        clip(view, Rect { x: r.x - 18, y: r.y - 18, w: r.w + 18 + 18.max(2 * r.h), h: r.h + 36 }),
    );
    if r.w <= 0 || r.h <= 0 || clip(area, r) != r {
        return None;
    }
    let (w, h) = (area.w as usize, area.h as usize);
    let mut left = 0;
    if w > W {
        let mut mass = vec![0u32; w];
        let stripe = Rect { w: (area.x + area.w - r.x).min(r.w + 2 * r.h), ..r };
        let offset = (r.x - area.x) as usize;
        let rows = bgra_rows(&s.sample, s.region, stripe)?.zip(bgra_rows(now, bounds, stripe)?);
        for (a, b) in rows {
            for (m, (u, v)) in mass[offset..].iter_mut().zip(a.chunks_exact(4).zip(b.chunks_exact(4))) {
                *m += u[0].abs_diff(v[0]).max(u[1].abs_diff(v[1])).max(u[2].abs_diff(v[2])) as u32;
            }
        }
        let mut center = offset + r.w as usize / 2;
        let (mut sum, mut best) = (0, 0);
        for (i, &n) in mass.iter().enumerate() {
            sum += n;
            if i >= 32 {
                sum -= mass[i - 32];
            }
            if i >= 31 && sum > best {
                best = sum;
                center = i - 15;
            }
        }
        left = center.saturating_sub(W / 2).min(w - W);
    }
    let top = ((r.y - area.y) as usize + r.h as usize / 2).saturating_sub(H / 2).min(h.saturating_sub(H));
    let crop =
        Rect { x: area.x + left as i32, y: area.y + top as i32, w: area.w.min(W as i32), h: area.h.min(H as i32) };
    let (cw, ch) = (crop.w as usize, crop.h as usize);
    let mut pair = Vec::with_capacity(2 * W * H * 3);
    for (pixels, part) in [(&s.sample[..], s.region), (now, bounds)] {
        let rows: Vec<_> = bgra_rows(pixels, part, crop)?.collect();
        for y in 0..H {
            let row = rows[y.saturating_sub((H - ch) / 2).min(ch - 1)];
            for x in 0..W {
                let j = x.saturating_sub((W - cw) / 2).min(cw - 1) * 4;
                pair.extend_from_slice(&[row[j + 2], row[j + 1], row[j]]);
            }
        }
    }
    Some(pair)
}

#[derive(Default)]
pub(super) struct Budget {
    pub(super) source: Option<std::fs::File>,
    last: Option<Instant>,
    // Keep only fingerprints of rejected pairs, never pixels or a model.
    rejected: [u64; 16],
}

impl Budget {
    fn ready(&self, now: Instant) -> bool {
        self.last.is_none_or(|t| now.duration_since(t) >= GAP)
    }

    fn admit(&mut self, now: Instant, key: u64) -> bool {
        if !self.ready(now) || self.rejected.contains(&key) {
            return false;
        }
        self.last = Some(now);
        true
    }
}

pub(super) fn accepts(p: [f32; 6]) -> bool {
    p.iter().all(|v| (0.0..=1.0).contains(v)) && p[3] + p[4] >= 0.90
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn one_budget_across_lines_and_no_repeat_of_a_rejection() {
        let now = Instant::now();
        let mut b = Budget::default();
        assert!(b.admit(now, 1));
        b.rejected[0] = 1;
        assert!(!b.admit(now + Duration::from_millis(249), 2));
        assert!(!b.admit(now + GAP, 1));
        assert!(b.admit(now + GAP, 2));
    }

    #[test]
    fn only_change_or_disappearance_can_correspond_to_an_edit() {
        assert!(accepts([0.1, 0., 0., 0.6, 0.3, 0.]));
        assert!(!accepts([0., 0., 0., 0.89, 0., 0.11]));
        assert!(!accepts([0., 0., 0., 0., 0., 1.]));
        assert!(!accepts([0., 0., 0., f32::NAN, 1., 0.]));
        assert!(predict(&mut None, std::path::Path::new(""), &vec![0; 2 * H * W * 3]).is_none());
    }
}

pub(super) struct Answer {
    pub edit: Option<edit::Evidence>,
    pub elapsed: Duration,
    pub score: Option<f32>,
}

pub(super) fn check(s: &Placement, pixels: &[u8], bounds: Rect, view: Rect) -> Option<Answer> {
    static PATH: OnceLock<Option<PathBuf>> = OnceLock::new();
    let path = PATH
        .get_or_init(|| std::env::var_os("KASANE_W2_MODEL").filter(|p| !p.is_empty()).map(PathBuf::from))
        .as_ref()?;
    static BUDGET: Mutex<Option<Budget>> = Mutex::new(None);
    let mut lock = BUDGET.try_lock().ok()?;
    let budget = lock.get_or_insert_with(Budget::default);
    assess(budget, path, s, pixels, bounds, view)
}

pub(super) fn assess(
    budget: &mut Budget,
    path: &Path,
    s: &Placement,
    pixels: &[u8],
    bounds: Rect,
    view: Rect,
) -> Option<Answer> {
    let start = Instant::now();
    if !budget.ready(start) {
        return None;
    }
    let evidence = edit::replacement(s, pixels, bounds, view)?;
    let pair = tile(s, pixels, bounds, view)?;
    let mut hasher = DefaultHasher::new();
    pair.hash(&mut hasher);
    let key = hasher.finish() | 1;
    if !budget.admit(start, key) {
        return None;
    }
    let p = predict(&mut budget.source, path, &pair);
    let accepted = p.is_some_and(accepts);
    if !accepted {
        budget.rejected.rotate_right(1);
        budget.rejected[0] = key;
    }
    Some(Answer { edit: accepted.then_some(evidence), elapsed: start.elapsed(), score: p.map(|p| p[3] + p[4]) })
}
