//! A foreground object can extend into the OCR box from its leading margin.
//! Check edit candidates and ambiguous rereads against the original pixels.
use super::{bgra_rows, clip, delta, luma, Placement, Rect, UiaBlock};
use std::sync::OnceLock;

pub(in crate::pipeline) fn enabled() -> bool {
    static ENABLED: OnceLock<bool> = OnceLock::new();
    *ENABLED.get_or_init(|| std::env::var_os("KASANE_EDGE_GUARD").as_deref() == Some("1".as_ref()))
}

pub(in crate::pipeline) fn crossing(s: &Placement, now: &[u8], part: Rect, view: Rect) -> bool {
    if s.paused || s.edit.is_some() || s.zero_digit_frame.is_some() || s.text.chars().any(char::is_numeric) {
        return false;
    }
    inspect(s, now, part, view, None).unwrap_or(false)
}

// The next OCR box is window-relative. Keep the drawn metrics if only
// the box wobbles. A different prefix additionally needs a reliable old
// reading, an uncertain new head and evidence of motion outside the line.
pub(in crate::pipeline) fn reuse(s: &Placement, b: &UiaBlock, pixels: &[u8], client: Rect) -> bool {
    if !super::eligible(s)
        || s.paused
        || s.edit.is_some()
        || s.held_at.is_some()
        || s.covered
        || s.edge.is_some()
        || s.cut.is_some()
        || s.occluded_at.is_some()
        || s.zero_digit_frame.is_some()
        || !b.ocr
        || !b.guard.is_empty()
        || b.role != s.role
        || s.block.raster_kind_changed(b)
    {
        return false;
    }
    let r = s.rel;
    let next = b.bounds();
    let tol = (r.h.min(next.h) / 6).max(2);
    let common = clip(r, next);
    if common.w * 3 < r.w.max(next.w) * 2
        || common.h + tol < r.h.min(next.h)
        || (r.x + r.w - next.x - next.w).abs() > tol
        || clip(next, client) != next
    {
        return false;
    }
    if s.text == b.text {
        if !s.block.raster_changed(b) {
            return false;
        }
    } else {
        if (b.words.first().is_none_or(|w| w.1) && b.sure_words() >= s.block.sure_words())
            || s.block.sure_words() == 0
            || b.words.is_empty()
            || b.sure_words() > s.block.sure_words()
            || b.text.chars().any(char::is_numeric)
            || clip(next, s.region) != next
        {
            return false;
        }
        let suffix = s.text.chars().rev().zip(b.text.chars().rev()).take_while(|(u, v)| u == v).count();
        if suffix < 4 || suffix * 3 < s.text.chars().count().max(b.text.chars().count()) * 2 {
            return false;
        }
    }
    !s.text.chars().any(char::is_numeric) && inspect(s, pixels, client, client, Some(b)).unwrap_or(false)
}

fn inspect(s: &Placement, now: &[u8], part: Rect, view: Rect, read: Option<&UiaBlock>) -> Option<bool> {
    let r = s.rel;
    let visible = clip(clip(part, view), s.region);
    if clip(r, visible) != r {
        return None;
    }
    // Protect the whole trailing search margin, including on the W2 route.
    let area = clip(super::area(s), visible);
    let rows = |at| Some(bgra_rows(&s.sample, s.region, at)?.zip(bgra_rows(now, part, at)?));
    let lead = (2 * r.h).min(r.w / 3);
    let (mut lo, mut hi) = (lead, -1);
    let mut hist = [0u32; 256];
    for (a, b) in rows(area)? {
        for (x, (u, v)) in a.chunks_exact(4).zip(b.chunks_exact(4)).enumerate() {
            let x = x as i32;
            let d = delta(u, v);
            if d >= 96 {
                if x >= lead {
                    return None;
                }
                lo = lo.min(x);
                hi = hi.max(x);
            }
            if x >= lead && x < r.w && d <= 8 {
                hist[luma(u) as usize] += 1;
            }
        }
    }
    if hi < lo {
        read?;
        (lo, hi) = (0, lead - 1);
    }
    // Demand strong variation beyond the OCR box at the same end. A
    // cropped sample or a change confined to a first glyph cannot qualify.
    let pad = r.h / 2;
    let left = read.filter(|b| b.text != s.text).map_or(0, |b| (r.x - b.bounds().x).max(0));
    let start = (r.x + lo - pad).min(r.x - left);
    let surround = clip(visible, Rect { x: start, y: r.y - pad, w: r.x + hi + 1 + pad - start, h: r.h + 2 * pad });
    let mut outside = 0;
    'border: for (y, (a, b)) in rows(surround)?.enumerate() {
        let y = surround.y + y as i32;
        for (x, (u, v)) in a.chunks_exact(4).zip(b.chunks_exact(4)).enumerate() {
            if (y < r.y || y >= r.y + r.h || surround.x + (x as i32) < r.x) && delta(u, v) >= 96 {
                outside += 1;
                if outside >= 5 {
                    break 'border;
                }
            }
        }
    }
    // A lower-confidence prefix can also come from a wider OCR crop of
    // the exact same ink. Only allow that growth when the entire extension
    // is in the old sample. A better reading must still be able to win.
    let wider = read.is_some_and(|b| left > 0 && b.text.ends_with(&s.text) && b.sure_words() < s.block.sure_words());
    if outside < 5 && !wider && !read.is_some_and(|b| b.text == s.text) {
        return None;
    }

    // Estimate an opaque, repeated ink colour from the stationary suffix.
    // No training, per-line cache or assumptions about light/dark polarity.
    let peak = |skip: Option<usize>| {
        (0..256usize).filter(|&i| skip.is_none_or(|j| i.abs_diff(j) >= 96)).max_by_key(|&i| hist[i])
    };
    let ground = peak(None)?;
    let ink = peak(Some(ground))?;
    if hist[ink] < r.h as u32 {
        return None;
    }
    let suffix = Rect { x: r.x + lead, w: r.w - lead, ..r };
    let mut sum = [0u32; 3];
    let mut count = 0;
    for row in bgra_rows(&s.sample, s.region, suffix)? {
        for u in row.chunks_exact(4) {
            if (luma(u) - ink as i32).abs() <= 6 {
                for k in 0..3 {
                    sum[k] += u[k] as u32;
                }
                count += 1;
            }
        }
    }
    let color = sum.map(|v| ((v + count / 2) / count) as u8);
    // Two neighbouring lost or gained ink pixels are enough to retain
    // the edit, including when the object and a glyph change together.
    let mut fixed = 0;
    let mut above = None;
    let changed = |u: &[u8], v: &[u8]| delta(u, v) >= 52 && delta(u, &color).min(delta(v, &color)) <= 8;
    let check = read.filter(|b| b.text != s.text).map_or(area, |b| crate::geom::union(area, b.bounds()));
    for (y, (a, b)) in rows(check)?.enumerate() {
        let y = check.y + y as i32;
        let mut prev = false;
        for i in (0..a.len()).step_by(4) {
            let (u, v) = (&a[i..], &b[i..]);
            if y >= r.y
                && y < r.y + r.h
                && i >= (left + lead) as usize * 4
                && i < (left + r.w) as usize * 4
                && delta(u, &color) <= 8
                && delta(v, &color) <= 8
            {
                fixed += 1;
            }
            let hit = changed(u, v);
            if hit && (prev || above.is_some_and(|(p, q): (&[u8], &[u8])| changed(&p[i..], &q[i..]))) {
                return None;
            }
            prev = hit;
        }
        above = Some((a, b));
    }
    Some(fixed >= r.w)
}
