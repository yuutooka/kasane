//! A stationary line can change even when nearly all of it matches. Look for
//! strokes joining/leaving an unchanged neighbour, including just past the
//! last OCR box. All coordinates are relative to the window.
use super::{clip, Placement, Rect, UiaBlock};
use crate::map::PendingEdit;
use crate::stake_keep::bgra_rows;

pub(super) mod leading;
mod motion_rows;

fn eligible(s: &Placement) -> bool {
    let r = s.rel;
    s.block.ocr && !s.note && s.block.lines.len() == 1 && (6..=96).contains(&r.h) && r.w > 0 && r.w <= 24_576 / r.h
}

pub(super) fn area(s: &Placement) -> Rect {
    let r = s.rel;
    if !eligible(s) {
        return r;
    }
    // A trailing glyph can land entirely outside the original text and the
    // Japanese footprint. Only use pixels captured with this placement.
    clip(Rect { w: r.w + 2 * r.h, ..r }, s.region)
}

fn delta(a: &[u8], b: &[u8]) -> u8 {
    a[0].abs_diff(b[0]).max(a[1].abs_diff(b[1])).max(a[2].abs_diff(b[2]))
}

pub(super) fn luma(p: &[u8]) -> i32 {
    (p[0] as i32 * 29 + p[1] as i32 * 150 + p[2] as i32 * 77) >> 8
}

// A moving horizon changes the brightness of entire rows. Across a stroke
// the contrast still has the same sign at the same x. Check both directions
// in time: a single new or missing strong edge invalidates the match.
fn same_edges(s: &Placement, pixels: &[u8], part: Rect, r: Rect) -> bool {
    let Some(old) = bgra_rows(&s.sample, s.region, r) else { return false };
    let Some(new) = bgra_rows(pixels, part, r) else { return false };
    let mut count = 0;
    for (a, b) in old.zip(new) {
        for x in (8..a.len()).step_by(4) {
            let u = luma(&a[x..]) - luma(&a[x - 8..]);
            let v = luma(&b[x..]) - luma(&b[x - 8..]);
            if u.abs().max(v.abs()) >= 64 {
                if u.signum() != v.signum() || u.abs().min(v.abs()) < 24 {
                    return false;
                }
                count += 1;
            }
        }
    }
    count >= 24
}

pub(super) fn anchored(s: &Placement, pixels: &[u8], part: Rect, view: Rect) -> bool {
    eligible(s)
        && !s.paused
        && !s.covered
        && s.cut.is_none()
        && s.edge.is_none()
        && s.edit.is_none()
        && s.occluded_at.is_none()
        && clip(s.rel, view) == s.rel
        && same_edges(s, pixels, part, s.rel)
}

// OCR can report a second copy of a moving label over empty ground.
// A letter needs contrast across its strokes on more than a single scan
// line. Only disprove a read/move when the entire small box is visible.
pub(super) fn blank_line(pixels: &[u8], part: Rect, r: Rect) -> bool {
    if !(8..=96).contains(&r.h) || r.w < 8 || r.w > 24_576 / r.h {
        return false;
    }
    let Some(rows) = bgra_rows(pixels, part, r) else { return false };
    rows.filter(|row| (8..row.len()).step_by(4).filter(|&x| delta(&row[x - 8..], &row[x..]) >= 18).nth(1).is_some())
        .nth(2)
        .is_none()
}

// A read taken during a fade can still return the old text. If virtually
// all the strokes have now gone, a redraw would train motion on bare
// scenery. Leave the previous reference and the hold deadline intact.
pub(super) fn lost_strokes(s: &Placement, now: &[u8], part: Rect) -> bool {
    if !eligible(s) || s.edge.is_some() || s.cut.is_some() || s.covered {
        return false;
    }
    let Some(old) = bgra_rows(&s.sample, s.region, s.rel) else { return false };
    let Some(new) = bgra_rows(now, part, s.rel) else { return false };
    let mut strong = 0;
    let mut remaining = 0;
    for (a, b) in old.zip(new) {
        for x in (8..a.len()).step_by(4) {
            if delta(&a[x..], &a[x - 8..]) >= 64 {
                strong += 1;
                remaining += usize::from(delta(&b[x..], &b[x - 8..]) >= 48);
            }
        }
    }
    (strong >= 24 && remaining * 8 < strong) || (strong < 24 && blank_line(now, part, s.rel))
}

#[derive(Default)]
struct Edges {
    gained: usize,
    lost: usize,
    vertical: usize,
    rows: usize,
    chroma: usize,
}

impl Edges {
    // One endpoint is still in place. The other was flat against it and
    // now has a sharp edge, or vice versa. A tint alone preserves the edge.
    fn pair(&mut self, a: &[u8], b: &[u8], old: &[u8], now: &[u8], vertical: bool) {
        let (da, db) = (delta(a, old), delta(b, now));
        if da.min(db) > 18 || da.max(db) < 52 {
            return;
        }
        match (delta(a, b), delta(old, now)) {
            (0..24, 56..) => self.gained += 1,
            (56.., 0..24) => self.lost += 1,
            _ => return,
        }
        self.vertical += usize::from(vertical);
        if (luma(a) - luma(b)).abs() < 16 && (luma(old) - luma(now)).abs() < 16 {
            self.chroma += 1;
        }
    }

    fn count(&self) -> usize {
        self.gained + self.lost
    }

    fn changed(&self) -> bool {
        // A beam or a selection spanning the full height can create two
        // straight sides. For a pure addition/deletion require corners.
        self.rows >= 2
            && self.count() >= 5
            && (self.gained.min(self.lost) >= 2 || (self.vertical >= 2 && self.count() - self.vertical >= 2))
    }
}

pub(super) struct Evidence {
    pub area: Rect,
    pub chroma: bool,
}

/// A solid object crossing the entire line can erase many old edges
/// and add a few at either side. It is not evidence of new lettering.
fn solid_band(old: &[u8], new: &[u8], part: Rect, prev: Rect, r: Rect, focus: Rect) -> bool {
    let stride = part.w as usize * 4;
    let start = ((r.y - part.y) * part.w + r.x - part.x) as usize * 4;
    let origin = ((r.y - prev.y) * prev.w + r.x - prev.x) as usize * 4;
    let mut run = 0;
    for x in (0..r.w as usize * 4).step_by(4) {
        let top = &new[start + x..];
        if delta(top, &old[origin + x..]) >= 40
            && (1..r.h as usize).all(|y| delta(top, &new[start + x + y * stride..]) <= 6)
        {
            run += 1;
            let end = r.x + x as i32 / 4;
            let width = (r.h / 2).max(6);
            if (run == width || (run > width && end == focus.x))
                && end >= focus.x && end - run + 1 < focus.x + focus.w
            {
                // A plain margin occupied by a newly appended glyph is
                // also a flat band in the old image. Do not treat the
                // predominant background itself as a foreground object.
                let common =
                    new[start..start + r.w as usize * 4].chunks_exact(4).filter(|p| delta(top, p) <= 6).count();
                if common * 2 < r.w as usize {
                    return true;
                }
            }
        } else {
            run = 0;
        }
    }
    false
}

// Repeated stems can still match at the old position while an entire row
// scrolls. Test the same samples at rest and shifted. This is only a veto:
// leave the actual displacement, clipping and visibility to motion tracking.
fn vertical_motion(s: &Placement, pixels: &[u8], part: Rect, view: Rect) -> bool {
    let r = s.rel;
    let Some(old) = bgra_rows(&s.sample, s.region, r) else { return false };
    let Some(now) = bgra_rows(pixels, part, r) else { return false };
    let mut changed = 0;
    // Both callers require a complete line no higher than 96 px.
    // Reuse the exact stationary denominator for every vertical offset.
    let mut changes = [0usize; 48];
    let (mut left, mut right) = (r.w, 0);
    for (row, (a, b)) in old.zip(now).step_by(2).enumerate() {
        for x in (0..r.w).step_by(2) {
            let i = x as usize * 4;
            if delta(&a[i..], &b[i..]) > 40 {
                changed += 1;
                changes[row] += 1;
                left = left.min(x);
                right = right.max(x);
            }
        }
    }
    if changed < 8 || (right - left) * 3 < r.w {
        return false;
    }
    let visible = clip(view, part);
    for dy in (1..=super::SHIFT_XY).flat_map(|d| [-d, d]) {
        let target = Rect { y: r.y + dy, ..r };
        let v = clip(target, visible);
        if v.h * 2 < r.h {
            continue;
        }
        let at = Rect { y: v.y - dy, ..v };
        let Some(old) = bgra_rows(&s.sample, s.region, at) else { continue };
        let Some(moved) = bgra_rows(pixels, part, v) else { continue };
        let first = (at.y - r.y) as usize;
        let stationary: usize = changes[first.div_ceil(2)..(first + v.h as usize).div_ceil(2)].iter().sum();
        if stationary * 2 < changed {
            continue;
        }
        if dy.abs() > super::FINE_R {
            let mut errors = 0;
            for (a, c) in old.zip(moved).skip(first % 2).step_by(2) {
                errors += motion_rows::errors(a, c);
                if errors * 5 > stationary * 2 {
                    break;
                }
            }
            if errors * 5 <= stationary * 2 {
                return true;
            }
            continue;
        }
        let Some(now) = bgra_rows(pixels, part, at) else { continue };
        // The best fit may lie between two nonzero shifts (e.g. 1 and
        // 2 px). Both ends of the interval must move with the candidate.
        let neighbour = Rect { y: v.y - dy.signum(), ..v };
        let Some(adjacent) = bgra_rows(pixels, part, neighbour) else { continue };
        let mut errors = 0;
        let mut outside = 0;
        let pairs = old.zip(now).zip(moved.zip(adjacent));
        'rows: for ((a, b), (c, d)) in pairs.skip((at.y - r.y) as usize % 2).step_by(2) {
            for i in (0..a.len()).step_by(8) {
                // When neither endpoint is the original position, test the
                // stationary strokes too. A partial edit cannot move them.
                if (dy.abs() > 1 || delta(&a[i..], &b[i..]) > 40) && (i..i + 3).any(|j| {
                    a[j] < d[j].min(c[j]).saturating_sub(24) || a[j] > d[j].max(c[j]).saturating_add(24)
                }) {
                    outside += 1;
                }
                if delta(&a[i..], &c[i..]) > 40 {
                    errors += 1;
                    if errors * 5 > stationary * 2 && outside * 10 > stationary {
                        break 'rows;
                    }
                }
            }
        }
        if errors * 5 <= stationary * 2 || outside * 10 <= stationary {
            return true;
        }
    }
    false
}

/// The margin past the last glyph is there for a glyph appended to this line, which lands on the line's own ground.
/// When the line sits on a plain plate (the rows just above and below it agree), end the margin where that ground
/// ends. Past a label's plate the scene can move (a strand of hair in an idle animation), and that is not new
/// lettering. A gap as narrow as a stem right after the text is crossed. Without a plain ground, keep the margin.
fn own_ground(s: &Placement, r: Rect) -> Rect {
    let core = s.rel;
    let end = core.x + core.w;
    if r.x + r.w <= end {
        return r;
    }
    let row = |y| bgra_rows(&s.sample, s.region, Rect { y, h: 1, ..core }).and_then(|mut rows| rows.next());
    let (Some(above), Some(below)) = (row(core.y - 1), row(core.y + core.h)) else { return r };
    let border: Vec<&[u8]> = above.chunks_exact(4).chain(below.chunks_exact(4)).collect();
    let mut ground = [0u8; 3];
    for (k, g) in ground.iter_mut().enumerate() {
        let mut v: Vec<u8> = border.iter().map(|p| p[k]).collect();
        v.sort_unstable();
        *g = v[v.len() / 2];
    }
    let near = |p: &[u8]| delta(p, &ground) <= 24;
    if border.iter().filter(|p| near(p)).count() * 10 < border.len() * 9 {
        return r;
    }
    let plain = |x| {
        bgra_rows(&s.sample, s.region, Rect { x, w: 1, ..core })
            .is_some_and(|rows| rows.filter(|p| near(p)).count() * 2 >= core.h as usize)
    };
    let gap = (core.h / 3).max(2);
    let mut last = end;
    for x in end..r.x + r.w {
        if plain(x) {
            last = x + 1;
        } else if x + 1 - last > gap {
            break;
        }
    }
    Rect { w: last - r.x, ..r }
}

pub(super) fn detect(s: &Placement, pixels: &[u8], part: Rect, view: Rect) -> Option<Evidence> {
    if !eligible(s) || s.edge.is_some() || s.covered || s.cut.is_some() || s.occluded_at.is_some() {
        return None;
    }
    let r = clip(area(s), view);
    if clip(r, s.rel) != s.rel {
        return None;
    }
    let same = |r| Some(bgra_rows(&s.sample, s.region, r)?.zip(bgra_rows(pixels, part, r)?).all(|(a, b)| a == b));
    if same(r)? {
        return None;
    }
    let r = own_ground(s, r);
    let rows = || Some(bgra_rows(&s.sample, s.region, r)?.zip(bgra_rows(pixels, part, r)?));
    if same(r)? {
        return None;
    }
    // Integer translations of an opaque row are common and cheap to
    // disprove with a single row comparison. Include the trailing margin:
    // matching just the prefix here could miss an appended character.
    let visible = clip(view, part);
    for dy in (1..=(r.h / 2).min(super::SHIFT_XY)).flat_map(|d| [-d, d]) {
        let target = Rect { y: r.y + dy, ..r };
        if clip(target, visible) == target {
            let old = bgra_rows(&s.sample, s.region, r)?;
            let moved = bgra_rows(pixels, part, target)?;
            if old.zip(moved).all(|(a, b)| a == b) {
                return None;
            }
        }
    }
    // A passing light, video noise or a moving background usually changes
    // many pixels modestly. Require a stroke-sized high-contrast difference
    // and a quiet reference. Wide glyphs have more pixels even at the same
    // contrast, so the minimum depends on height, never on line length.
    let mut strong = 0;
    let mut quiet = 0;
    let mut drift = 0;
    let mut exact = 0;
    let mut noise = 0;
    for (a, b) in rows()? {
        let mut run = 0;
        for (u, v) in a.chunks_exact(4).zip(b.chunks_exact(4)) {
            match delta(u, v) {
                0..=1 => {
                    quiet += 1;
                    exact += 1;
                }
                2..=6 => quiet += 1,
                7..=18 => noise += 1,
                19..=95 => drift += 1,
                96.. => {
                    strong += 1;
                    run += 1;
                    // A moving border can cross a stationary label. A
                    // continuous band wider than two letters isn't ink.
                    if run > r.h * 2 {
                        return None;
                    }
                    continue;
                }
            }
            run = 0;
        }
    }
    // A fine stroke in a long, otherwise unchanged line can have more
    // antialiased pixels than full-contrast ones, especially with a shadow.
    let n = r.w * r.h;
    // A moving horizon can cross a translucent label in just a few
    // rows. If few pixels are exact, insist on a quiet plate around the
    // strokes. A changing pattern in the plate itself is ambiguous.
    if strong < (r.h / 2).max(4)
        || quiet * 2 < n
        || (drift > strong * 3 && quiet * 5 < n * 4)
        || (exact * 3 < n && noise * 20 > n)
    {
        return None;
    }
    // Reject movement / subpixel rerasterization before the dense check.
    stroke_change(s, pixels, part, view, r, r)
}

// At zero displacement the ground may be moving. Require both directions
// of change in a compact area and some old strokes still in place.
pub(super) fn replacement(s: &Placement, pixels: &[u8], part: Rect, view: Rect) -> Option<Evidence> {
    let r = s.rel;
    if !eligible(s) || s.paused || s.edge.is_some() || s.covered || s.cut.is_some()
        || s.occluded_at.is_some() || s.edit.is_some() || clip(r, view) != r
    {
        return None;
    }
    let mut plus = 0;
    let mut minus = 0;
    let (mut left, mut right) = (r.w, 0);
    for (old, now) in bgra_rows(&s.sample, s.region, r)?.zip(bgra_rows(pixels, part, r)?) {
        for (x, (a, b)) in old.chunks_exact(4).zip(now.chunks_exact(4)).enumerate() {
            let d = luma(b) - luma(a);
            if d.abs() < 96 {
                continue;
            }
            plus += i32::from(d > 0);
            minus += i32::from(d < 0);
            left = left.min(x as i32);
            right = right.max(x as i32);
            if right - left + 1 > 2 * r.h {
                return None;
            }
        }
    }
    if plus.min(minus) < 2 || plus + minus < 5 {
        return None;
    }
    // A band elsewhere in the line cannot explain these strokes.
    let focus = Rect { x: r.x + left, w: right - left + 1, ..r };
    stroke_change(s, pixels, part, view, r, focus)
}

fn stroke_change(s: &Placement, pixels: &[u8], part: Rect, view: Rect, r: Rect, focus: Rect) -> Option<Evidence> {
    let rows = || Some(bgra_rows(&s.sample, s.region, r)?.zip(bgra_rows(pixels, part, r)?));
    // Count actual edges, not the large flat areas between glyphs.
    let mut total = 0;
    let mut fixed = 0;
    for (a, b) in rows()?.step_by(2) {
        for x in (4..s.rel.w as usize * 4).step_by(8) {
            if delta(&a[x - 4..], &a[x..]) >= 64 {
                total += 1;
                fixed += usize::from(delta(&a[x - 4..], &b[x - 4..]) <= 8 && delta(&a[x..], &b[x..]) <= 8);
            }
        }
    }
    if fixed < 4 || fixed * 12 < total {
        return None;
    }

    let mut edges = Edges::default();
    let mut previous: Option<(&[u8], &[u8])> = None;
    for (a, b) in rows()? {
        let count = edges.count();
        for x in (0..a.len()).step_by(4) {
            if x != 0 {
                edges.pair(&a[x - 4..], &a[x..], &b[x - 4..], &b[x..], false);
            }
            if let Some((u, v)) = previous {
                edges.pair(&u[x..], &a[x..], &v[x..], &b[x..], true);
            }
        }
        edges.rows += usize::from(edges.count() > count);
        previous = Some((a, b));
    }
    if !edges.changed()
        || (edges.chroma == 0 && same_edges(s, pixels, part, r))
        || solid_band(&s.sample, pixels, part, s.region, r, focus)
        || solid_band(pixels, &s.sample, s.region, part, r, focus)
        || vertical_motion(s, pixels, part, view)
        || (edges.chroma * 2 <= edges.count()
            && leading::enabled() && leading::crossing(s, pixels, part, view))
    {
        return None;
    }
    Some(Evidence { area: r, chroma: edges.chroma * 2 > edges.count() })
}

fn same_raster(a: &[u8], b: &[u8]) -> bool {
    a == b || a.iter().zip(b).all(|(x, y)| x.abs_diff(*y) <= 18)
}

pub(super) fn unchanged(e: &PendingEdit, pixels: &[u8], part: Rect, view: Rect) -> bool {
    clip(e.area, view) == e.area
        && bgra_rows(pixels, part, e.area)
            .is_some_and(|rows| rows.zip(e.pixels.chunks_exact(e.area.w as usize * 4)).all(|(a, b)| same_raster(a, b)))
}

pub(super) fn verified(s: &Placement) -> bool {
    s.edit.as_ref().is_some_and(|e| e.verified)
}

/// Ordinary OCR can no longer see the last glyph when it only differs
/// from the background in hue. Keep the complete read only as long as
/// the original pixels and the line at this position agree.
pub(super) struct ChromaRead {
    pub area: Rect,
    pixels: Vec<u8>,
    block: UiaBlock,
}

impl ChromaRead {
    pub fn new(blocks: &[UiaBlock], patch: Rect, px: &[u8], client: Rect) -> Option<Self> {
        let block = blocks.iter().filter(|b| b.ocr && b.lines.len() == 1 && b.guard.is_empty())
            .max_by(|a, b| super::iou(patch, a.bounds()).total_cmp(&super::iou(patch, b.bounds())))?;
        if super::iou(patch, block.bounds()) < 0.5 {
            return None;
        }
        let area = super::geom::union(patch, block.bounds());
        let pixels = bgra_rows(px, client, area)?.flatten().copied().collect();
        Some(Self { area, pixels, block: block.clone() })
    }

    pub fn keep(&self, blocks: &mut [UiaBlock], px: &[u8], client: Rect) -> bool {
        let Some(rows) = bgra_rows(px, client, self.area) else { return false };
        if !rows.zip(self.pixels.chunks_exact(self.area.w as usize * 4)).all(|(a, b)| a == b) {
            return false;
        }
        let old = &self.block;
        let Some(next) = blocks.iter_mut().find(|b| {
            b.ocr && b.lines.len() == 1 && b.role == old.role && b.clip == old.clip
                && super::iou(b.bounds(), old.bounds()) >= 0.5
        }) else { return false };
        if next.text == old.text {
            return true;
        }
        if next.text.is_empty() || !old.text.starts_with(&next.text) || !next.guard.is_empty() {
            return false;
        }
        next.clone_from(old);
        true
    }
}

pub(super) fn current(e: &PendingEdit, id: u64, read: &[u8], area: Rect, frame: Rect, now: &crate::wgc::Frame) -> bool {
    if id < e.frame || id > now.id {
        return false;
    }
    let patch = super::abs_of(e.area, frame);
    let Some(input) = bgra_rows(read, area, patch) else { return false };
    let Some(latest) = bgra_rows(&now.bgra, now.bounds(), patch) else { return false };
    input
        .zip(latest)
        .zip(e.pixels.chunks_exact(e.area.w as usize * 4))
        .all(|((a, b), expected)| same_raster(a, b) && same_raster(b, expected))
}

/// In the OCR input only, turn a hue difference hidden from the luma
/// channel into a stroke with the same polarity as the surrounding line.
/// Record just the modified pixels, not a second window-sized capture.
pub(super) fn lift_chroma(px: &mut [u8], area: Rect, r: Rect, original: &mut Vec<(usize, [u8; 3])>) {
    let bounds = Rect { x: 0, y: 0, ..area };
    if clip(r, bounds) != r || r.w <= 0 || r.h <= 0 || px.len() != area.w as usize * area.h as usize * 4 {
        return;
    }
    // Either end of a changed edge may be ink. Take the background
    // from the majority of the line, never just the last changed pixel.
    let Some(rows) = bgra_rows(px, bounds, r) else { return };
    let mut hist = [[0usize; 256]; 3];
    let mut levels = [0usize; 256];
    for row in rows {
        for p in row.chunks_exact(4) {
            levels[luma(p) as usize] += 1;
            for k in 0..3 {
                hist[k][p[k] as usize] += 1;
            }
        }
    }
    let bg = hist.map(|channel| {
        let mut count = 0;
        channel
            .iter()
            .position(|n| {
                count += n;
                count * 2 >= (r.w * r.h) as usize
            })
            .unwrap_or(0) as u8
    });
    let base = luma(&bg);
    // Keep the contrast of the other letters. A brighter last digit can
    // make the OCR engine discard the entire prefix during binarization.
    let ink =
        (0..=255).filter(|&v| (v - base).abs() >= 64 && levels[v as usize] > 0).max_by_key(|&v| levels[v as usize]);
    let binary = ink.is_some_and(|v| {
        let n = levels[v as usize];
        n >= r.h as usize && (n + levels[base as usize]) * 100 >= (r.w * r.h) as usize * 99
    });
    let color = ink.unwrap_or(if base < 128 { 240 } else { 16 }) as u8;
    let before = original.len();
    for y in r.y..r.y + r.h {
        let start = ((y * area.w + r.x) * 4) as usize;
        for i in (start..start + r.w as usize * 4).step_by(4) {
            let p = &mut px[i..i + 3];
            if (luma(p) - base).abs() <= 16 && delta(p, &bg) >= 52 {
                original.push((i, [p[0], p[1], p[2]]));
                p.fill(color);
            }
        }
    }
    if binary && before != original.len() {
        // Include a one-pixel fringe so the baseline and ascenders have
        // the same antialiasing as the interior of the line.
        let fringe = Rect { x: r.x - 1, y: r.y - 1, w: r.w + 2, h: r.h + 2 };
        soften_binary(px, area.w, clip(fringe, bounds), base, original);
    }
}

// A one-pixel antialiasing pass for hard, two-level text only. Keep all
// changes inside the rechecked rectangle. Restoring in reverse also undoes
// the earlier colour substitution at the same pixel.
fn soften_binary(px: &mut [u8], stride: i32, r: Rect, bg: i32, original: &mut Vec<(usize, [u8; 3])>) {
    let index = |x, y| (((r.y + y) * stride + r.x + x) * 4) as usize;
    let width = (r.w + 2) as usize;
    let mut gray = vec![bg; width * (r.h + 2) as usize];
    for y in 0..r.h {
        let row = (y + 1) as usize * width + 1;
        for x in 0..r.w {
            gray[row + x as usize] = luma(&px[index(x, y)..]);
        }
    }
    let horizontal = |i: usize| gray[i - 1] + 7 * gray[i] + gray[i + 1];
    for y in 0..r.h {
        for x in 0..r.w {
            let i = (y + 1) as usize * width + (x + 1) as usize;
            let value = (horizontal(i - width) + 7 * horizontal(i) + horizontal(i + width) + 40) / 81;
            if value != gray[i] {
                let j = index(x, y);
                let p = &mut px[j..j + 3];
                original.push((j, [p[0], p[1], p[2]]));
                p.fill(value as u8);
            }
        }
    }
}

/// Look for strokes, not a single step in the background (e.g. a horizon).
/// Only called after the existing count / coverage thresholds are met.
pub(super) fn has_detail(s: &Placement, now: &[u8], part: Rect, area: Rect, old_bg: i32, new_bg: i32) -> bool {
    let mut strokes = 0;
    let core = s.rel;
    let outside = |u, v| {
        u >= area.x
            && u < area.x + area.w
            && v >= area.y
            && v < area.y + area.h
            && !(u >= core.x && u < core.x + core.w && v >= core.y && v < core.y + core.h)
    };
    let value = |u: i32, v: i32| luma(&now[(((v - part.y) * part.w + u - part.x) * 4) as usize..]);
    for y in area.y..area.y + area.h {
        for x in area.x..area.x + area.w {
            if !outside(x, y) {
                continue;
            }
            let j = (((y - s.region.y) * s.region.w + x - s.region.x) * 4) as usize;
            let q = value(x, y);
            if (q - new_bg).abs() < super::INK_GAIN || (luma(&s.sample[j..]) - old_bg).abs() >= 16 {
                continue;
            }
            let sign = (q - new_bg).signum();
            for (dx, dy) in [(1, 0), (0, 1)] {
                if !outside(x - dx, y - dy) || sign * (q - value(x - dx, y - dy)) < 32 {
                    continue;
                }
                // A second edge in the opposite direction within one stroke.
                let mut prev = q;
                for width in 1..=(core.h / 3).clamp(3, 12) {
                    let (u, v) = (x + dx * width, y + dy * width);
                    if !outside(u, v) {
                        break;
                    }
                    let next = value(u, v);
                    if sign * (prev - next) >= 32 {
                        strokes += 1;
                        if strokes >= 4 {
                            return true;
                        }
                        break;
                    }
                    prev = next;
                }
            }
        }
    }
    false
}

pub(super) struct DigitRead {
    at: Rect,
    word: String,
    r1: String,
}

// Keep evidence for just the next read and only while OCR repeats the
// same digit word at the same place. A different word breaks the chain.
pub(super) fn steady_digit(
    before: &[DigitRead],
    next: &mut Vec<DigitRead>,
    changed: &[Rect],
    at: Rect,
    word: &str,
    r1: &str,
) -> bool {
    if word.is_empty() || !word.bytes().all(|c| c.is_ascii_digit()) {
        return false;
    }
    let old = before.iter().find(|d| super::near(d.at, at, 2) && d.word == word);
    if old.is_some() || changed.iter().any(|r| super::overlaps(*r, at)) {
        next.push(DigitRead { at, word: word.into(), r1: r1.into() });
    }
    old.is_some_and(|d| d.r1 != r1)
}
