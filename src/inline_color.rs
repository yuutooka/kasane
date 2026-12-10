//! Inline colour: coloured words and phrases inside one OCR sentence, carried into the translation.
//!
//! Source side (`detect`): each word's ink is read from the captured pixels. The sentence's body
//! colour is the largest group of words with the same ink, and every run of adjacent words in another
//! colour becomes a span (several spans and several colours per sentence). Reading tolerates
//! ClearType colour fringes. An unclear word never joins a span, and a span next to an unclear word
//! is dropped, so a phrase is never coloured in part.
//! Translation side (`SourceColors::translation`): each span is placed only where its counterpart in
//! the Japanese is unambiguous; the others stay in the body colour.
use crate::{geom::Rect, ocr::Word};
use std::collections::HashMap;
use std::ops::Range;
use std::sync::Mutex;
use windows::Win32::Graphics::DirectWrite::DWRITE_TEXT_RANGE;

pub const MAX_SPANS: usize = 6;

#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub struct Span {
    // UTF-8 bytes of the accepted OCR sentence, before translation or layout.
    start: usize,
    end: usize,
    pub bgr: [u8; 3],
}

impl Span {
    pub fn range(&self) -> Range<usize> {
        self.start..self.end
    }
}

/// The coloured spans of one sentence and its body colour. Fixed size, so blocks stay `Copy`.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct SourceColors {
    spans: [Span; MAX_SPANS],
    n: u8,
    pub body_bgr: [u8; 3],
}

pub struct DisplaySpan {
    pub bytes: Range<usize>,
    pub bgr: [u8; 3],
    /// Index of the source span this came from (`SourceColors::spans`).
    pub source: usize,
}

/// Spans placed in one translation, ordered by position, never overlapping.
pub struct Accents {
    pub spans: Vec<DisplaySpan>,
    pub body_bgr: [u8; 3],
}

pub fn enabled() -> bool {
    enabled_for(crate::panel::inline_color())
}

pub fn enabled_for(setting: bool) -> bool {
    static ENABLED: std::sync::OnceLock<bool> = std::sync::OnceLock::new();
    setting || *ENABLED.get_or_init(|| std::env::var("KASANE_INLINE_COLOR").is_ok_and(|v| v == "1"))
}

fn chroma(c: [u8; 3]) -> u8 {
    c.iter().max().unwrap() - c.iter().min().unwrap()
}

fn distance(a: [u8; 3], b: [u8; 3]) -> u8 {
    (0..3).map(|i| a[i].abs_diff(b[i])).max().unwrap()
}

/// A word's ink and the ground right outside its box.
#[derive(Clone, Copy, Debug)]
struct Ink {
    bgr: [u8; 3],
    bg: [u8; 3],
}

// One foreground on a flat surround, or None. Samples at most 48 x 16 pixels inside the box.
fn word_ink(px: &[u8], area: Rect, word: Rect) -> Option<Ink> {
    let (x, y) = (word.x - area.x, word.y - area.y);
    let (w, h) = (word.w, word.h);
    if w < 2 || h < 2 || x < 1 || y < 1 || x + w >= area.w || y + h >= area.h {
        return None;
    }
    let pixel = |x: i32, y: i32| {
        let i = (y as usize * area.w as usize + x as usize) * 4;
        [px[i], px[i + 1], px[i + 2]]
    };
    let bg = pixel(x - 1, y - 1);
    // Flat ground at the corners. Both bottom corners may instead share one other colour: a link
    // underline running under the word.
    let (bl, br) = (pixel(x - 1, y + h), pixel(x + w, y + h));
    let underline = distance(bl, br) <= 12;
    let flat = |c: [u8; 3]| distance(c, bg) <= 18;
    if !flat(pixel(x + w, y - 1)) || !underline && !(flat(bl) && flat(br)) {
        return None;
    }
    let mut samples = [[0u8; 3]; 48 * 16];
    let (mut n, mut peak) = (0, 0);
    for j in (0..h).step_by(((h + 15) / 16) as usize) {
        for i in (0..w).step_by(((w + 47) / 48) as usize) {
            let c = pixel(x + i, y + j);
            peak = peak.max(distance(c, bg));
            samples[n] = c;
            n += 1;
        }
    }
    if peak < 50 {
        return None;
    }
    // The ink, channel by channel: the mean of the quarter of inked samples farthest from the ground
    // in that channel (stroke cores). Per channel because ClearType covers R, G and B by different
    // amounts at the same pixel; a mean over whole pixels would read the fringes as a lighter ink.
    let inked: Vec<[u8; 3]> = samples[..n].iter().copied().filter(|&c| distance(c, bg) >= 24).collect();
    if inked.len() < 4 {
        return None;
    }
    let mut ink = bg;
    for k in 0..3 {
        let mut d: Vec<i32> = inked.iter().map(|c| i32::from(c[k]) - i32::from(bg[k])).collect();
        // The ink side of the ground in this channel: the side with the larger deviation.
        let (lo, hi) = (d.iter().copied().min().unwrap(), d.iter().copied().max().unwrap());
        let sign = if hi >= -lo { 1 } else { -1 };
        d.sort_unstable_by_key(|&v| -sign * v);
        let top = &d[..(d.len() / 4).max(2)];
        ink[k] = (i32::from(bg[k]) + top.iter().sum::<i32>() / top.len() as i32).clamp(0, 255) as u8;
    }
    if distance(ink, bg) < 40 {
        return None;
    }
    // Every inked sample lies between the ground and the ink, channel by channel. Per channel (not one
    // shared coverage) so ClearType's subpixel fringes pass; a second colour or a picture does not.
    let off: u32 = inked
        .iter()
        .map(|&c| {
            let outside = (0..3).any(|k| {
                let (b, i, v) = (f32::from(bg[k]), f32::from(ink[k]), f32::from(c[k]));
                if (i - b).abs() < 24.0 {
                    (v - b).abs() > 40.0
                } else {
                    !(-0.35..=1.35).contains(&((v - b) / (i - b)))
                }
            });
            u32::from(outside)
        })
        .sum();
    (off as usize * 10 <= inked.len()).then_some(Ink { bgr: ink, bg })
}

/// Bench report (`KASANE_COLOR_REPORT`): the ink `detect` reads for one word box.
pub fn ink(pixels: &[u8], area: Rect, word: Rect) -> Option<[u8; 3]> {
    let len = (area.w.max(0) as usize).checked_mul(area.h.max(0) as usize)?.checked_mul(4)?;
    (pixels.len() == len).then(|| word_ink(pixels, area, word).map(|i| i.bgr)).flatten()
}

#[derive(Clone, Copy, PartialEq, Eq, Debug)]
enum Same {
    Yes,
    No,
    Unsure,
}

// Same colour: one word's ink-minus-ground is the other's scaled by a coverage factor. Thin or small
// strokes read lighter than thick ones, so a factor between 0.75 and 1.33 is the same colour; any
// other hue, or a much brighter or darker ink, is not.
fn same(a: Ink, b: Ink) -> Same {
    let v = |i: Ink| [0, 1, 2].map(|k| f32::from(i.bgr[k]) - f32::from(i.bg[k]));
    let (va, vb) = (v(a), v(b));
    let dot = |x: [f32; 3], y: [f32; 3]| x[0] * y[0] + x[1] * y[1] + x[2] * y[2];
    if dot(va, va) < 1.0 {
        return Same::Unsure;
    }
    let t = (dot(va, vb) / dot(va, va)).clamp(0.75, 1.0 / 0.75);
    let residual = (0..3).map(|k| (vb[k] - t * va[k]).abs()).fold(0.0, f32::max);
    if residual <= 22.0 {
        Same::Yes
    } else if residual >= 40.0 {
        Same::No
    } else {
        Same::Unsure
    }
}

/// The coloured spans of `text` (the sentence as joined from `words`, word by word), or None when the
/// words do not spell the text, the body colour is unclear, or nothing differs from it.
pub fn detect<'a>(
    text: &str,
    words: impl Iterator<Item = &'a Word>,
    pixels: &[u8],
    area: Rect,
) -> Option<SourceColors> {
    let len = (usize::try_from(area.w).ok()?).checked_mul(usize::try_from(area.h).ok()?)?.checked_mul(4)?;
    if pixels.len() != len {
        return None;
    }
    struct Tok {
        start: usize,
        end: usize,
        chars: usize,
        ink: Option<Ink>,
    }
    let mut toks = Vec::new();
    let mut rest = text;
    for word in words {
        rest = rest.trim_start();
        let start = text.len() - rest.len();
        let spelling = rest.split_whitespace().next()?;
        if spelling != word.text {
            return None;
        }
        rest = &rest[spelling.len()..];
        // The spelling already matches the sentence, so an OCR word marked unsure still has a usable box.
        let ink = word_ink(pixels, area, word.rect);
        toks.push(Tok { start, end: start + spelling.len(), chars: spelling.chars().count(), ink });
    }
    if toks.len() < 2 || !rest.trim().is_empty() {
        return None;
    }
    // Group words by colour: a word joins the first group of clearly the same colour, else starts one.
    let mut groups: Vec<(Ink, usize)> = Vec::new();
    let mut member: Vec<Option<usize>> = vec![None; toks.len()];
    for (i, t) in toks.iter().enumerate() {
        let Some(ink) = t.ink else { continue };
        match groups.iter().position(|&(rep, _)| same(rep, ink) == Same::Yes) {
            Some(g) => {
                groups[g].1 += t.chars;
                member[i] = Some(g);
            }
            None => {
                groups.push((ink, t.chars));
                member[i] = Some(groups.len() - 1);
            }
        }
    }
    // The body colour. Body text is usually white, grey or black and emphasis coloured, so a single
    // colourless group is the body however few words it has ("Bring [ten apples] and [two loaves of
    // bread] to the farmer"). Otherwise the body must clearly have the most letters.
    let colourless: Vec<usize> = (0..groups.len()).filter(|&g| chroma(groups[g].0.bgr) <= 30).collect();
    let body = if let [only] = colourless[..] {
        only
    } else {
        let by_size = |g: &usize| groups[*g].1;
        let body = (0..groups.len()).max_by_key(by_size)?;
        let runner_up = (0..groups.len()).filter(|&g| g != body).map(|g| groups[g].1).max().unwrap_or(0);
        if runner_up * 5 > groups[body].1 * 4 {
            return None;
        }
        body
    };
    let body_ink = groups[body].0;
    // Each word is body, emphasis (clearly not the body colour) or unknown (no ink, or not clearly
    // different from the body).
    #[derive(Clone, Copy, PartialEq)]
    enum Role {
        Body,
        Accent(usize),
        Unknown,
    }
    let role: Vec<Role> = toks
        .iter()
        .zip(&member)
        .map(|(t, m)| match (*m, t.ink) {
            (Some(g), _) if g == body => Role::Body,
            (Some(g), Some(ink)) if same(body_ink, ink) == Same::No => Role::Accent(g),
            _ => Role::Unknown,
        })
        .collect();
    let mut out = SourceColors { spans: [Span::default(); MAX_SPANS], n: 0, body_bgr: body_ink.bgr };
    let mut i = 0;
    while i < toks.len() {
        let Role::Accent(g) = role[i] else {
            i += 1;
            continue;
        };
        // A run of emphasis words; a clearly different colour starts the next span.
        let mut j = i;
        while let Some(&Role::Accent(h)) = role.get(j + 1) {
            if same(groups[g].0, groups[h].0) == Same::No {
                break;
            }
            j += 1;
        }
        // Both neighbours must be words of a known colour, or the span may be cut short.
        let known = |k: usize| role[k] != Role::Unknown;
        if (i == 0 || known(i - 1)) && (j + 1 == toks.len() || known(j + 1)) {
            let start = toks[i].start;
            // Sentence punctuation after the last word is not part of the phrase.
            let last = &text[toks[j].start..toks[j].end];
            let end = toks[j].start + last.trim_end_matches(['.', ',', ';', ':', '!', '?']).len();
            // The colour of the run's longest word.
            let colour = (i..=j)
                .filter_map(|k| match role[k] {
                    Role::Accent(h) => Some((toks[k].chars, groups[h].0.bgr)),
                    _ => None,
                })
                .max_by_key(|&(n, _)| n)
                .map_or(groups[g].0.bgr, |(_, c)| c);
            if end > start {
                if usize::from(out.n) == MAX_SPANS {
                    return None;
                }
                out.spans[usize::from(out.n)] = Span { start, end, bgr: colour };
                out.n += 1;
            }
        }
        i = j + 1;
    }
    (out.n > 0).then_some(out)
}

/// Small antialiasing changes between OCR frames do not require a new painter snapshot.
pub fn same_colors(a: Option<SourceColors>, b: Option<SourceColors>) -> bool {
    match (a, b) {
        (Some(a), Some(b)) => {
            a.n == b.n
                && distance(a.body_bgr, b.body_bgr) <= 8
                && a.spans()
                    .iter()
                    .zip(b.spans())
                    .all(|(x, y)| x.start == y.start && x.end == y.end && distance(x.bgr, y.bgr) <= 8)
        }
        (None, None) => true,
        _ => false,
    }
}

impl SourceColors {
    pub fn spans(&self) -> &[Span] {
        &self.spans[..usize::from(self.n)]
    }

    /// Test helper: every span drawn in the body colour.
    #[cfg(test)]
    pub fn in_body_colour(mut self) -> Self {
        for s in &mut self.spans {
            s.bgr = self.body_bgr;
        }
        self
    }

    /// The spans that have an unambiguous place in `displayed`, the translation of `source`.
    /// Where the spans are in the translation. Spans that cannot be placed with certainty stay uncoloured.
    /// A span is placed by its own text (a code or name kept as written, a quoted control name), else by
    /// a hint: the sentence translated again with that colour's phrases in quotes. The phrase the quotes
    /// come back around is looked up in the translation; when it is not there exactly once, the span
    /// stays uncoloured. A missing hint is asked for (`take_wanted`) and the block painted again when it
    /// arrives.
    pub fn translation(&self, source: &str, role: &'static str, displayed: &str) -> Option<Accents> {
        let mut spans: Vec<DisplaySpan> = Vec::new();
        let overlaps = |spans: &[DisplaySpan], r: &Range<usize>| {
            spans.iter().any(|d| d.bytes.start < r.end && r.start < d.bytes.end)
        };
        let mut left = Vec::new();
        for (k, s) in self.spans().iter().enumerate() {
            match place(source, s.range(), displayed) {
                Some(bytes) if !overlaps(&spans, &bytes) => spans.push(DisplaySpan { bytes, bgr: s.bgr, source: k }),
                Some(_) => {}
                // A quoted control name is not marked again: the quotes are already there.
                None if !source[s.range()].starts_with(['"', '\'']) => left.push(k),
                None => {}
            }
        }
        // The spans left, by colour; one hint per colour so a phrase's colour is known.
        let mut groups: Vec<Vec<usize>> = Vec::new();
        for k in left {
            let c = self.spans()[k].bgr;
            match groups.iter_mut().find(|g| distance(self.spans()[g[0]].bgr, c) <= 24) {
                Some(g) => g.push(k),
                None => groups.push(vec![k]),
            }
        }
        // Phrases the translation already shows in 「」 (quotes in the source) are not hint phrases.
        let quoted: Vec<&str> = brackets(displayed).collect();
        for g in groups {
            let mut marked = String::with_capacity(source.len() + 2 * g.len());
            let mut at = 0;
            for &k in &g {
                let r = self.spans()[k].range();
                marked.push_str(&source[at..r.start]);
                marked.push('"');
                marked.push_str(&source[r.clone()]);
                marked.push('"');
                at = r.end;
            }
            marked.push_str(&source[at..]);
            let Some(hint) = hint(&marked, role) else { continue };
            let mut found: Vec<Range<usize>> = Vec::new();
            for phrase in brackets(&hint).filter(|p| !quoted.contains(p) && meaningful(p)) {
                let mut hits = displayed.match_indices(phrase);
                let Some((start, _)) = hits.next() else { continue };
                if hits.next().is_some() {
                    continue;
                }
                let r = start..start + phrase.len();
                if !overlaps(&spans, &r) && !found.iter().any(|f| f.start < r.end && r.start < f.end) {
                    found.push(r);
                }
            }
            // More phrases than spans: the quotes were split or moved; not sure which is which.
            if found.is_empty() || found.len() > g.len() {
                continue;
            }
            found.sort_by_key(|r| r.start);
            for (bytes, &k) in found.into_iter().zip(&g) {
                spans.push(DisplaySpan { bytes, bgr: self.spans()[k].bgr, source: k });
            }
        }
        spans.sort_by_key(|d| d.bytes.start);
        (!spans.is_empty()).then_some(Accents { spans, body_bgr: self.body_bgr })
    }
}

// Phrases in 「」 in a translation.
fn brackets(ja: &str) -> impl Iterator<Item = &str> {
    ja.split('「').skip(1).filter_map(|rest| rest.split_once('」').map(|(p, _)| p.trim()))
}

// A phrase worth colouring: not a lone kana or symbol (a particle would colour the wrong word).
fn meaningful(p: &str) -> bool {
    let mut chars = p.chars();
    match (chars.next(), chars.next()) {
        (Some(c), None) => c.is_ascii_alphanumeric() || ('\u{4E00}'..='\u{9FFF}').contains(&c),
        (Some(_), Some(_)) => !p.chars().all(|c| ('\u{3040}'..='\u{309F}').contains(&c)),
        _ => false,
    }
}

// Hints: translations of a sentence with some phrases in quotes, by the marked sentence.
enum Hint {
    Wanted(&'static str), // the role of the sentence
    Asked,
    Done(String),
}
static HINTS: Mutex<Option<HashMap<String, Hint>>> = Mutex::new(None);
const MAX_HINTS: usize = 512;

fn with_hints<R>(f: impl FnOnce(&mut HashMap<String, Hint>) -> R) -> R {
    let mut g = HINTS.lock().unwrap_or_else(|e| e.into_inner());
    f(g.get_or_insert_with(HashMap::new))
}

// The hint for `marked`, or None after asking for it.
fn hint(marked: &str, role: &'static str) -> Option<String> {
    with_hints(|h| match h.get(marked) {
        Some(Hint::Done(ja)) => Some(ja.clone()),
        Some(_) => None,
        None => {
            if h.len() >= MAX_HINTS {
                h.clear();
            }
            h.insert(marked.to_string(), Hint::Wanted(role));
            None
        }
    })
}

/// Hints to ask the translator for (role and marked sentence). They count as asked from now.
pub fn take_wanted() -> Vec<(&'static str, String)> {
    with_hints(|h| {
        let mut out = Vec::new();
        for (text, state) in h.iter_mut() {
            if let Hint::Wanted(role) = *state {
                out.push((role, text.clone()));
                *state = Hint::Asked;
            }
        }
        out
    })
}

/// Whether `text` is a hint waiting for its translation (then it is not a sentence on screen).
pub fn is_asked(text: &str) -> bool {
    with_hints(|h| matches!(h.get(text), Some(Hint::Asked)))
}

/// A hint's translation arrived. True when it was an asked hint.
pub fn hint_arrived(text: &str, ja: &str) -> bool {
    with_hints(|h| match h.get_mut(text) {
        Some(state @ Hint::Asked) => {
            *state = Hint::Done(ja.to_string());
            true
        }
        _ => false,
    })
}

/// The request for these hints failed: ask again later.
pub fn hints_lost<'a>(texts: impl Iterator<Item = &'a str>) {
    with_hints(|h| {
        for t in texts {
            if matches!(h.get(t), Some(Hint::Asked)) {
                h.remove(t);
            }
        }
    })
}

#[cfg(test)]
pub fn put_hint(marked: &str, ja: &str) {
    with_hints(|h| h.insert(marked.to_string(), Hint::Done(ja.to_string())));
}

// Where one coloured source phrase is in the translation, if that is unambiguous.
fn place(source: &str, range: Range<usize>, displayed: &str) -> Option<Range<usize>> {
    let token = source.get(range)?;
    if source.match_indices(token).count() != 1 {
        return None;
    }
    // A quoted control name with a fixed UI translation, shown once in 「」.
    if let Some(label) = token.strip_prefix('"').and_then(|t| t.strip_suffix('"')) {
        if !label.bytes().all(|b| b.is_ascii_alphabetic()) {
            return None;
        }
        let ja = crate::tl::jastyle::ui_label(label)?;
        let quoted = format!("「{ja}」");
        let mut hits = displayed.match_indices(&quoted);
        let (at, _) = hits.next()?;
        if hits.next().is_some() {
            return None;
        }
        let start = at + '「'.len_utf8();
        return Some(start..start + ja.len());
    }
    // Text kept as written (codes, key names, names in Latin letters): found once in the
    // Japanese and not glued to other Latin letters or digits.
    if !token.is_ascii() || !token.bytes().any(|b| b.is_ascii_alphanumeric()) {
        return None;
    }
    let mut hits = displayed.match_indices(token);
    let (start, _) = hits.next()?;
    if hits.next().is_some() {
        return None;
    }
    let end = start + token.len();
    let continues = |c: char| c.is_ascii_alphanumeric() || matches!(c, '_' | '-');
    if displayed[..start].chars().next_back().is_some_and(continues)
        || displayed[end..].chars().next().is_some_and(continues)
    {
        return None;
    }
    Some(start..end)
}

// Translate displayed UTF-8 byte offsets to the actual DirectWrite string. Only the
// typesetter's two rewrites are legal: trailing space removal and inserted U+2028.
// A line separator never receives the effect. No allocations for the common single run.
pub fn layout_ranges(
    displayed: &str,
    layout: &str,
    span: std::ops::Range<usize>,
) -> Option<([DWRITE_TEXT_RANGE; 4], usize)> {
    if displayed.contains('\u{2028}') || displayed.get(span.clone())?.is_empty() {
        return None;
    }
    let mut ranges = [DWRITE_TEXT_RANGE::default(); 4];
    let (mut n, mut byte, mut pos) = (0usize, 0usize, 0u32);
    for ch in layout.chars() {
        if ch == '\u{2028}' {
            while displayed.as_bytes().get(byte) == Some(&b' ') {
                byte += 1;
            }
        } else {
            if !displayed[byte..].starts_with(ch) {
                return None;
            }
            if span.contains(&byte) {
                if n == 0 || ranges[n - 1].startPosition + ranges[n - 1].length != pos {
                    ranges.get_mut(n)?.startPosition = pos;
                    n += 1;
                }
                ranges[n - 1].length += ch.len_utf16() as u32;
            }
            byte += ch.len_utf8();
        }
        pos += ch.len_utf16() as u32;
    }
    (n > 0 && displayed[byte..].trim_end_matches(' ').is_empty()).then_some((ranges, n))
}

#[cfg(test)]
mod tests {
    use super::*;

    fn spans(list: &[(usize, usize)]) -> SourceColors {
        let mut c = SourceColors { spans: [Span::default(); MAX_SPANS], n: 0, body_bgr: [30; 3] };
        for &(start, end) in list {
            c.spans[usize::from(c.n)] = Span { start, end, bgr: [4, 155, 50] };
            c.n += 1;
        }
        c
    }

    #[test]
    fn inline_color_offsets_and_ambiguous_matches() {
        let s = spans(&[(4, 7)]);
        let a = s.translation("Use USB now", "text", "𠮷 USBを使う").unwrap();
        assert_eq!(a.spans.len(), 1);
        for target in ["二つ USB と USB", "USB3を使う", "旧USB-C", "なし"] {
            assert!(s.translation("Use USB now", "text", target).is_none());
        }
        let s = spans(&[(5, 15)]);
        let r = s.translation("Open \"Settings\" here", "text", "𠮷   「設定」を開く").unwrap();
        let (ranges, n) =
            layout_ranges("𠮷   「設定」を開く", "𠮷\u{2028}「設\u{2028}定」を開く", r.spans[0].bytes.clone()).unwrap();
        assert_eq!(n, 2);
        assert_eq!((ranges[0].startPosition, ranges[0].length), (4, 1));
        assert_eq!((ranges[1].startPosition, ranges[1].length), (6, 1));
        assert!(s.translation("Open \"Settings\" here", "text", "設定画面を開く").is_none());
        assert!(s.translation("Open \"Settings\" here", "text", "「設定」と「設定」を開く").is_none());
    }

    #[test]
    fn inline_color_places_several_spans_and_skips_the_unplaceable() {
        // "Press ESC to open the map or Ctrl+S to save"
        let src = "Press ESC to open the map or Ctrl+S to save";
        let s = spans(&[(6, 9), (18, 25), (29, 35)]);
        let a = s.translation(src, "text", "ESCで地図を開き、Ctrl+Sで保存").unwrap();
        let got: Vec<_> =
            a.spans.iter().map(|d| (&"ESCで地図を開き、Ctrl+Sで保存"[d.bytes.clone()], d.source)).collect();
        assert_eq!(got, [("ESC", 0), ("Ctrl+S", 2)]);
        let s = spans(&[(6, 11), (15, 21)]);
        let a = s.translation("Press \"Yes\" or \"Skip\" now", "text", "「はい」か「スキップ」を押す").unwrap();
        assert_eq!(a.spans.len(), 2);
    }

    #[test]
    fn inline_color_places_phrases_by_a_quoted_hint() {
        // "Bring ten apples and two loaves of bread to the farmer." with both phrases in one colour
        let src = "Bring ten apples and two loaves of bread to the farmer.";
        let ja = "農夫にリンゴ10個とパン2個を持ってきなさい。";
        let s = spans(&[(6, 16), (21, 40)]);
        // No hint yet: nothing placed, and the hint is asked for once.
        assert!(s.translation(src, "text", ja).is_none());
        let marked = "Bring \"ten apples\" and \"two loaves of bread\" to the farmer.";
        assert!(take_wanted().iter().any(|(r, t)| *r == "text" && t == marked));
        assert!(!take_wanted().iter().any(|(_, t)| t == marked));
        assert!(is_asked(marked));
        assert!(hint_arrived(marked, "農夫に「リンゴ10個」と「パン2個」を持参する。"));
        let a = s.translation(src, "text", ja).unwrap();
        let got: Vec<_> = a.spans.iter().map(|d| (&ja[d.bytes.clone()], d.source)).collect();
        assert_eq!(got, [("リンゴ10個", 0), ("パン2個", 1)]);
        // A phrase the translation does not have exactly once is not placed; a lone particle never is.
        put_hint(marked, "「リンゴ」と「パン2個」を「を」持参する。");
        let a = s.translation(src, "text", "農夫にリンゴとリンゴ10個とパン2個を").unwrap();
        let got: Vec<_> = a.spans.iter().map(|d| d.source).collect();
        assert_eq!(got, [0]);
        // More hint phrases than spans: not sure which is which, nothing placed.
        let one = spans(&[(6, 16)]);
        put_hint("Bring \"ten apples\" and two loaves of bread to the farmer.", "「リンゴ」「10個」とパン2個");
        assert!(one.translation(src, "text", "リンゴ10個とパン2個").is_none());
    }

    fn page(words: &[(&str, [u8; 3])], bg: [u8; 3]) -> (Vec<Word>, Vec<u8>, Rect) {
        // Solid blocks stand in for glyphs: 8 px per letter, 4 px gaps between strokes.
        let (w, h) = (600, 40);
        let mut px = vec![0u8; w * h * 4];
        for p in px.chunks_exact_mut(4) {
            p[..3].copy_from_slice(&bg);
        }
        let mut out = Vec::new();
        let mut x = 10;
        for &(text, ink) in words {
            let width = text.len() * 8;
            for yy in 12..28 {
                for xx in x..x + width {
                    if (xx - x) % 8 < 4 {
                        px[(yy * w + xx) * 4..][..3].copy_from_slice(&ink);
                    }
                }
            }
            out.push(Word { text: text.into(), rect: Rect { x: x as i32, y: 12, w: width as i32, h: 16 }, sure: true });
            x += width + 10;
        }
        (out, px, Rect { x: 0, y: 0, w: w as i32, h: h as i32 })
    }

    #[test]
    fn inline_color_finds_phrases_in_several_colours() {
        let (body, blue, gold) = ([200, 200, 200], [255, 160, 80], [40, 190, 235]);
        let words = [
            ("Give", body),
            ("the", body),
            ("Ancient", blue),
            ("Key", blue),
            ("to", body),
            ("the", body),
            ("old", gold),
            ("guard.", gold),
            ("Now", body),
        ];
        let text = "Give the Ancient Key to the old guard. Now";
        let (w, px, area) = page(&words, [30, 30, 30]);
        let c = detect(text, w.iter(), &px, area).unwrap();
        let got: Vec<_> = c.spans().iter().map(|s| &text[s.range()]).collect();
        assert_eq!(got, ["Ancient Key", "old guard"]);
        assert_eq!(c.body_bgr, body);
        // One colour everywhere: nothing to carry.
        let plain: Vec<_> = words.iter().map(|&(t, _)| (t, body)).collect();
        let (w2, px2, _) = page(&plain, [30, 30, 30]);
        assert!(detect(text, w2.iter(), &px2, area).is_none());
        // An unclear word next to a phrase drops that phrase only.
        let mut unsure = w.clone();
        unsure[4].rect.w = 1; // an unreadable box
        let c = detect(text, unsure.iter(), &px, area).unwrap();
        let got: Vec<_> = c.spans().iter().map(|s| &text[s.range()]).collect();
        assert_eq!(got, ["old guard"]);
        // Words that do not spell the text: no colours at all.
        assert!(detect("Give the Ancient Key", w.iter(), &px, area).is_none());
    }

    #[test]
    fn inline_color_reads_cleartype_fringes() {
        // Body glyphs with subpixel fringes: red left edge, blue right edge.
        let (bg, body, accent) = ([30u8, 30, 30], [210u8, 210, 210], [60u8, 200, 90]);
        let (mut w, mut px, area) = page(&[("Bring", body), ("ten", accent), ("apples", accent), ("home", body)], bg);
        // Mostly coloured, but the colourless group is the body.
        for word in &mut w {
            let x0 = word.rect.x as usize;
            for yy in 12..28usize {
                for xx in x0..x0 + word.rect.w as usize {
                    let i = (yy * 600 + xx) * 4;
                    if (xx - x0) % 8 == 4 {
                        // right of each stroke: partial coverage, bigger in B than in R
                        let ink = [
                            px[(yy * 600 + xx - 1) * 4],
                            px[(yy * 600 + xx - 1) * 4 + 1],
                            px[(yy * 600 + xx - 1) * 4 + 2],
                        ];
                        for k in 0..3 {
                            let a = [0.6f32, 0.35, 0.1][k];
                            px[i + k] = (f32::from(bg[k]) + a * (f32::from(ink[k]) - f32::from(bg[k]))) as u8;
                        }
                    }
                }
            }
        }
        let text = "Bring ten apples home";
        let c = detect(text, w.iter(), &px, area).unwrap();
        let got: Vec<_> = c.spans().iter().map(|s| &text[s.range()]).collect();
        assert_eq!(got, ["ten apples"]);
    }
}
