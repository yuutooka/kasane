//! Fit-to-box Japanese typesetting with DirectWrite.
//!
//! - Latin runs stay in the original Latin font, kana/kanji/full-width punctuation go to the mapped Japanese
//!   font through a custom IDWriteFontFallback (what Japanese Windows and Chrome do with "Segoe UI" + fallback).
//! - Line breaks only at BudouX phrase boundaries and spaces, never against kinsoku rules, chosen by a small DP
//!   (balanced for 1–2 line blocks, "pretty" for paragraphs), with an orphan penalty.
//! - Fit loop over scale (1.0 → 0.8), `palt` (proportional kana) and line count; cheapest candidate wins.
#![allow(dead_code)]
#![allow(clippy::too_many_arguments)]
use windows::core::*;
use windows::Win32::Graphics::DirectWrite::*;

#[derive(Clone, Copy, PartialEq, Debug)]
pub enum Align {
    Left,
    Center,
    Right,
}

#[derive(Clone)]
pub struct Style {
    pub latin: String,
    pub ja: String,
    pub weight: i32,
    pub italic: bool,
    /// Original em size in physical px (UIA FontSize*dpi/72, or estimated from cap height).
    pub em: f32,
    pub align: Align,
    /// Original line pitch (baseline to baseline) if the block had 2+ lines.
    pub pitch: Option<f32>,
    /// Scale applied to the Japanese glyphs only (font-fallback scale). 1.0 = same em as the original.
    pub ja_scale: f32,
    /// Paragraph mode: break between any two characters (kinsoku-filtered) and fill lines, like Japanese body
    /// text in browsers. Off = phrase breaks only (headings, labels, buttons, short blocks).
    pub fill: bool,
}

pub struct Fit {
    pub layout: IDWriteTextLayout,
    pub text: String,
    pub scale: f32,
    pub palt: bool,
    pub lines: usize,
    pub width: f32,
    pub height: f32,
    pub first_baseline: f32,
    pub cost: f32,
    pub overflow: bool,
}

const NO_START: &str =
    "、。，．・：；？！ー－～…‥）」』】〕〉》］｝ぁぃぅぇぉっゃゅょゎァィゥェォッャュョヮヵヶ々ゝゞヽヾ,.:;?!)]}%";
const NO_END: &str = "（「『【〔〈《［｛([{$¥￥";

pub fn is_ja(c: char) -> bool {
    matches!(c as u32, 0x2E80..=0x2FDF | 0x3000..=0x30FF | 0x31F0..=0x31FF | 0x3400..=0x4DBF | 0x4E00..=0x9FFF | 0xF900..=0xFAFF | 0xFF00..=0xFFEF | 0x20000..=0x2FFFF)
}

/// Custom fallback: Japanese ranges -> `ja` family (scaled), everything else -> system fallback.
pub fn fallback(dw: &IDWriteFactory, ja: &str, scale: f32) -> Result<IDWriteFontFallback> {
    thread_local! {
        static CACHE: std::cell::RefCell<std::collections::HashMap<(String, u32), IDWriteFontFallback>> = Default::default();
    }
    let key = (ja.to_string(), scale.to_bits());
    if let Some(f) = CACHE.with(|c| c.borrow().get(&key).cloned()) {
        return Ok(f);
    }
    let f = build_fallback(dw, ja, scale)?;
    CACHE.with(|c| c.borrow_mut().insert(key, f.clone()));
    Ok(f)
}

fn build_fallback(dw: &IDWriteFactory, ja: &str, scale: f32) -> Result<IDWriteFontFallback> {
    unsafe {
        let f2: IDWriteFactory2 = dw.cast()?;
        let b = f2.CreateFontFallbackBuilder()?;
        let ranges = [
            DWRITE_UNICODE_RANGE { first: 0x2E80, last: 0x2FDF },
            DWRITE_UNICODE_RANGE { first: 0x3000, last: 0x30FF },
            DWRITE_UNICODE_RANGE { first: 0x31F0, last: 0x31FF },
            DWRITE_UNICODE_RANGE { first: 0x3400, last: 0x4DBF },
            DWRITE_UNICODE_RANGE { first: 0x4E00, last: 0x9FFF },
            DWRITE_UNICODE_RANGE { first: 0xF900, last: 0xFAFF },
            DWRITE_UNICODE_RANGE { first: 0xFF00, last: 0xFFEF },
            DWRITE_UNICODE_RANGE { first: 0x2018, last: 0x201F }, // quotes
            DWRITE_UNICODE_RANGE { first: 0x2025, last: 0x2026 }, // ‥ …
            DWRITE_UNICODE_RANGE { first: 0x20000, last: 0x2FFFF },
        ];
        let name: Vec<u16> = ja.encode_utf16().chain(Some(0)).collect();
        let names = [name.as_ptr()];
        b.AddMapping(&ranges, &names, None, w!("ja-jp"), PCWSTR::null(), scale)?;
        b.AddMappings(&f2.GetSystemFontFallback()?)?;
        b.CreateFontFallback()
    }
}

struct Measure {
    /// width of each UTF-16 code unit position's cluster, attributed to its first unit
    adv: Vec<f32>,
    ws: Vec<bool>,
}

fn utf16(s: &str) -> Vec<u16> {
    s.encode_utf16().collect()
}

pub fn make_layout(
    dw: &IDWriteFactory,
    text: &str,
    st: &Style,
    em: f32,
    palt: bool,
    maxw: f32,
) -> Result<IDWriteTextLayout> {
    unsafe {
        let fmt = dw.CreateTextFormat(
            &HSTRING::from(st.latin.as_str()),
            None,
            DWRITE_FONT_WEIGHT(st.weight),
            DWRITE_FONT_STYLE_NORMAL,
            DWRITE_FONT_STRETCH_NORMAL,
            em,
            w!("ja-jp"),
        )?;
        let f1: IDWriteTextFormat1 = fmt.cast()?;
        f1.SetFontFallback(&fallback(dw, &st.ja, st.ja_scale)?)?;
        fmt.SetWordWrapping(DWRITE_WORD_WRAPPING_NO_WRAP)?;
        let u = utf16(text);
        let layout = dw.CreateTextLayout(&u, &fmt, maxw, 10000.0)?;
        // italic only on Latin runs (Japanese has no italic; synthetic oblique looks wrong)
        if st.italic {
            let mut pos = 0u32;
            for ch in text.chars() {
                let n = ch.len_utf16() as u32;
                if !is_ja(ch) {
                    layout
                        .SetFontStyle(DWRITE_FONT_STYLE_ITALIC, DWRITE_TEXT_RANGE { startPosition: pos, length: n })?;
                }
                pos += n;
            }
        }
        if palt {
            let t = dw.CreateTypography()?;
            t.AddFontFeature(DWRITE_FONT_FEATURE {
                nameTag: DWRITE_FONT_FEATURE_TAG_PROPORTIONAL_ALTERNATE_WIDTH,
                parameter: 1,
            })?;
            layout.SetTypography(&t, DWRITE_TEXT_RANGE { startPosition: 0, length: u.len() as u32 })?;
        }
        Ok(layout)
    }
}

fn measure(layout: &IDWriteTextLayout, n16: usize) -> Result<Measure> {
    unsafe {
        let mut cnt = 0u32;
        let _ = layout.GetClusterMetrics(None, &mut cnt);
        let mut cm = vec![DWRITE_CLUSTER_METRICS::default(); cnt as usize];
        layout.GetClusterMetrics(Some(&mut cm), &mut cnt)?;
        let mut adv = vec![0.0f32; n16 + 1];
        let mut ws = vec![false; n16 + 1];
        let mut pos = 0usize;
        for c in &cm {
            adv[pos] = c.width;
            ws[pos] = c._bitfield & 2 != 0;
            pos += c.length as usize;
        }
        Ok(Measure { adv, ws })
    }
}

/// 等倍の `text` の字ごとの幅（`palt` なしとあり）。折り返さずに測るので、組む幅には依らない。訳 1 つを描くあいだに、同じ
/// 文・同じ書体で幅と高さだけを変えて何十回も組むので（render.rs の幅の候補 x 置き場所の候補）、最後のいくつかを覚えておく。
fn natural_widths(dw: &IDWriteFactory, text: &str, st: &Style, n16: usize) -> Result<std::rc::Rc<[Measure; 2]>> {
    type Key = (String, String, String, i32, bool, u32, u32);
    thread_local! {
        static LAST: std::cell::RefCell<std::collections::VecDeque<(Key, std::rc::Rc<[Measure; 2]>)>> = Default::default();
    }
    const KEEP: usize = 4;
    let key: Key = (
        text.to_owned(),
        st.latin.clone(),
        st.ja.clone(),
        st.weight,
        st.italic,
        st.em.to_bits(),
        st.ja_scale.to_bits(),
    );
    if let Some(m) = LAST.with(|l| l.borrow().iter().find(|(k, _)| *k == key).map(|(_, m)| m.clone())) {
        return Ok(m);
    }
    let of = |palt: bool| make_layout(dw, text, st, st.em, palt, 10000.0).and_then(|l| measure(&l, n16));
    let m = std::rc::Rc::new([of(false)?, of(true)?]);
    LAST.with(|l| {
        let mut l = l.borrow_mut();
        l.truncate(KEEP - 1);
        l.push_front((key, m.clone()));
    });
    Ok(m)
}

/// Allowed break positions (UTF-16 offsets): BudouX boundaries and after spaces, filtered by kinsoku.
pub fn break_points(text: &str, fill: bool) -> Vec<usize> {
    let chars: Vec<char> = text.chars().collect();
    let mut set = std::collections::BTreeSet::new();
    if fill {
        set.extend(1..chars.len());
    } else {
        for b in super::budoux::boundaries(&chars) {
            set.insert(b);
        }
    }
    for (i, c) in chars.iter().enumerate() {
        if *c == ' ' || *c == '\u{3000}' {
            set.insert(i + 1);
        }
    }
    // char index -> utf16 offset
    let mut off = vec![0usize; chars.len() + 1];
    for (i, c) in chars.iter().enumerate() {
        off[i + 1] = off[i] + c.len_utf16();
    }
    set.into_iter()
        .filter(|&i| i > 0 && i < chars.len())
        .filter(|&i| !NO_START.contains(chars[i]) && !NO_END.contains(chars[i - 1]))
        // never split inside a Latin word or number
        .filter(|&i| !(chars[i - 1].is_ascii_alphanumeric() && chars[i].is_ascii_alphanumeric()))
        .map(|i| off[i])
        .collect()
}

fn line_width(m: &Measure, a: usize, b: usize) -> f32 {
    // trailing whitespace does not count
    let mut e = b;
    while e > a && m.ws[e - 1] {
        e -= 1;
    }
    m.adv[a..e].iter().sum()
}

/// DP over break points: returns (cost, breaks) for exactly `k` lines, or None if it cannot fit.
fn best_breaks(
    m: &Measure,
    bps: &[usize],
    n: usize,
    k: usize,
    maxw: f32,
    balanced: bool,
    fill: bool,
    nchars: &dyn Fn(usize, usize) -> usize,
    prio: &dyn Fn(usize) -> f32,
) -> Option<(f32, Vec<usize>)> {
    let mut pts = vec![0usize];
    pts.extend_from_slice(bps);
    pts.push(n);
    let p = pts.len();
    let total = line_width(m, 0, n);
    let target = total / k as f32;
    // widths[h * p + i] = line_width(m, pts[h], pts[i])（同じ始まりから左へ順に足すので、丸めも同じ）
    let mut widths = vec![0.0f32; p * p];
    for h in 0..p {
        let (mut sum, mut width) = (0.0, 0.0);
        for i in h + 1..p {
            for pos in pts[i - 1]..pts[i] {
                sum += m.adv[pos];
                if !m.ws[pos] {
                    width = sum;
                }
            }
            widths[h * p + i] = width;
        }
    }
    // dp[j][i]: min cost to set lines 0..j ending at pts[i]
    let inf = f32::INFINITY;
    let mut dp = vec![vec![inf; p]; k + 1];
    let mut from = vec![vec![usize::MAX; p]; k + 1];
    dp[0][0] = 0.0;
    for j in 1..=k {
        for i in 1..p {
            for h in 0..i {
                if dp[j - 1][h] == inf {
                    continue;
                }
                let w = widths[h * p + i];
                if w > maxw + 0.5 {
                    continue;
                }
                let last = j == k && i == p - 1;
                let mut c = if balanced {
                    ((w - target) / maxw).powi(2)
                } else if last {
                    0.0
                } else {
                    ((maxw - w) / maxw).powi(2)
                };
                if !last {
                    // prefer breaking after a sentence end, then after a clause comma (user feedback, c13)
                    c += prio(pts[i]);
                }
                if last && k > 1 {
                    // orphan control: a very short last line looks broken (body text: only 1–3 characters,
                    // otherwise the lines above end well before the right edge)
                    let chars = nchars(pts[h], pts[i]);
                    let short = if fill { chars <= 3 } else { chars <= 2 || w < 0.25 * maxw.min(total) };
                    if short {
                        c += 4.0;
                    }
                }
                if dp[j - 1][h] + c < dp[j][i] {
                    dp[j][i] = dp[j - 1][h] + c;
                    from[j][i] = h;
                }
            }
        }
    }
    if dp[k][p - 1] == inf {
        return None;
    }
    let mut br = Vec::new();
    let (mut j, mut i) = (k, p - 1);
    while j > 0 {
        let h = from[j][i];
        if h > 0 {
            br.push(pts[h]);
        }
        i = h;
        j -= 1;
    }
    br.reverse();
    Some((dp[k][p - 1], br))
}

/// 本文では途中の行の費用が最終行数によらない。始点 h を先頭から順にたどり、そこまでの
/// 全行数の最安値を次の改行候補へ配る。区間の幅と費用は行数をまたいで一度だけ求める。
/// 前提は非負の字幅、均等割りなし、句読点の加点なし（fill）。
fn paragraph_breaks(
    m: &Measure,
    bps: &[usize],
    n: usize,
    kmax: usize,
    maxw: f32,
    nchars: &dyn Fn(usize, usize) -> usize,
    mut visit: impl FnMut(usize, f32, Vec<usize>),
) {
    let mut pts = Vec::with_capacity(bps.len() + 2);
    pts.push(0);
    pts.extend_from_slice(bps);
    pts.push(n);
    let end = pts.len() - 1;
    // cost[i * stride + j] は j 行で pts[i] まで組む最小費用。幅の表は作らない。
    let stride = kmax + 1;
    let mut cost = vec![f32::INFINITY; pts.len() * stride];
    let mut from = vec![0; cost.len()];
    cost[0] = 0.0;
    for h in 0..end {
        let prev = h * stride;
        if cost[prev..prev + kmax].iter().all(|&c| c == f32::INFINITY) {
            continue;
        }
        // 累積幅どうしの引き算では f32 の丸めが変わる。line_width と同じ始点から
        // 左から足し、末尾の空白分は次の非空白が来るまで幅に含めない。
        let mut sum = 0.0;
        let mut width = 0.0;
        for i in h + 1..=end {
            for pos in pts[i - 1]..pts[i] {
                sum += m.adv[pos];
                if !m.ws[pos] {
                    width = sum;
                }
            }
            if width > maxw + 0.5 {
                break;
            }
            let line = if i != end {
                ((maxw - width) / maxw).powi(2)
            } else if h > 0 && nchars(pts[h], n) <= 3 {
                4.0
            } else {
                0.0
            };
            for j in 1..=kmax.min(h + 1) {
                let next = i * stride + j;
                let c = cost[prev + j - 1] + line;
                // h は昇順。同点では best_breaks と同じく先の始点を残す。
                if c < cost[next] {
                    cost[next] = c;
                    from[next] = h;
                }
            }
        }
    }
    for k in 1..=kmax {
        let c = cost[end * stride + k];
        if c == f32::INFINITY {
            continue;
        }
        let mut i = end;
        let mut br = Vec::with_capacity(k - 1);
        for j in (2..=k).rev() {
            i = from[i * stride + j];
            br.push(pts[i]);
        }
        br.reverse();
        visit(k, c, br);
    }
}

/// 割り付けの手ごとの重み（その手の費用に掛ける。1 が標準、小さいほど先に使い、大きいほど後に回す）。
/// 設定の優先度（`priority_*`、−2〜+2）から 2^(−優先度)（panel::Fit::weights）。
#[derive(Clone, Copy, Debug, PartialEq)]
pub struct Weights {
    /// 縮める（12 x (1 − 倍率)）
    pub shrink: f32,
    /// 行を増やす（元より増えた行・下へはみ出した行）
    pub wrap: f32,
    /// 元の箱より横に広げる（広げた em ごと）
    pub widen: f32,
    /// 元の位置（揃えの基準: 左揃えは左端、中央揃えは中心）からずらす（ずらした em ごと）
    pub shift: f32,
    /// 枠の外へはみ出す（「その場に表示」で、枠の中にどうしても入らないときだけ）
    pub overflow: f32,
}

impl Default for Weights {
    fn default() -> Self {
        Self { shrink: 1.0, wrap: 1.0, widen: 1.0, shift: 1.0, overflow: 1.0 }
    }
}

/// Pick scale / palt / line count for `text` inside a `maxw` x `maxh` area.
/// `n0` = original line count. Scale floor `min_scale` (0.8 by default).
pub fn fit(
    dw: &IDWriteFactory,
    text: &str,
    st: &Style,
    maxw: f32,
    maxh: f32,
    n0: usize,
    min_scale: f32,
) -> Result<Fit> {
    fit_impl::<true>(dw, text, st, maxw, maxh, n0, min_scale, false, &Weights::default())
}

/// `fit`・`fit_bounded` の重み付き（縮める・行を増やすの費用に `weights` を掛ける）。
#[allow(clippy::too_many_arguments)]
pub fn fit_weighted(
    dw: &IDWriteFactory,
    text: &str,
    st: &Style,
    maxw: f32,
    maxh: f32,
    n0: usize,
    min_scale: f32,
    bounded: bool,
    weights: &Weights,
) -> Result<Fit> {
    fit_impl::<true>(dw, text, st, maxw, maxh, n0, min_scale, bounded, weights)
}

/// 移設先の箱では、字面だけでなく DirectWrite の行送り全体が収まる候補を選ぶ。
pub fn fit_bounded(
    dw: &IDWriteFactory,
    text: &str,
    st: &Style,
    maxw: f32,
    maxh: f32,
    n0: usize,
    min_scale: f32,
) -> Result<Fit> {
    fit_impl::<true>(dw, text, st, maxw, maxh, n0, min_scale, true, &Weights::default())
}

// 試験では PARAGRAPH_DP=false で従来の全探索と最終レイアウトまで比較する。
#[allow(clippy::too_many_arguments)]
fn fit_impl<const PARAGRAPH_DP: bool>(
    dw: &IDWriteFactory,
    text: &str,
    st: &Style,
    maxw: f32,
    maxh: f32,
    n0: usize,
    min_scale: f32,
    bounded: bool,
    weights: &Weights,
) -> Result<Fit> {
    let u = utf16(text);
    let n = u.len();
    let bps = break_points(text, st.fill);
    let prio = |pos: usize| -> f32 {
        if st.fill {
            return 0.0; // 本文は行いっぱいに詰める（ブラウザの和文と同じ）
        }
        let prev = String::from_utf16_lossy(&u[..pos]).trim_end().chars().last().unwrap_or(' ');
        if "。！？!?".contains(prev) {
            -0.15
        } else if "、，,；;：:".contains(prev) {
            -0.05
        } else {
            0.0
        }
    };
    let char_count = |a: usize, b: usize| {
        String::from_utf16_lossy(&u[a..b]).chars().filter(|c| !c.is_whitespace() && !NO_START.contains(*c)).count()
    };
    let mut best: Option<(f32, f32, bool, usize, Vec<usize>)> = None;
    let scales: Vec<f32> = [1.0f32, 0.95, 0.9, 0.85, 0.8, 0.75, 0.7, 0.65, 0.6, 0.55, 0.5, 0.45, 0.4]
        .into_iter()
        .filter(|s| *s > min_scale)
        .chain(std::iter::once(min_scale))
        .collect();
    let base = natural_widths(dw, text, st, n)?;
    for &s in &scales {
        let shrink = weights.shrink * 12.0 * (1.0 - s);
        for palt in [false, true] {
            // 本文は行の費用が非負で、同点なら先に選んだ方が勝つ。見出しは句読点で
            // 費用が下がるのでこの下限を使えない。palt の有無はそれぞれ判断する。
            if PARAGRAPH_DP && st.fill && weights.wrap >= 0.0 {
                let lower = if palt { shrink + 0.4 } else { shrink };
                if best.as_ref().is_some_and(|b| lower >= b.0) {
                    continue;
                }
            }
            let em = st.em * s;
            // advances scale linearly with the em size (natural rendering modes); the final layout re-checks
            let b = &base[palt as usize];
            let m = Measure { adv: b.adv.iter().map(|a| a * s).collect(), ws: b.ws.clone() };
            let pitch = pitch_for(st, em);
            // k lines need (k-1)*pitch + 1 em of height
            let kmax = if bounded {
                ((maxh / pitch).floor().max(0.0) as usize).min(8)
            } else {
                ((((maxh + 0.25 * em - em) / pitch).floor() as i64 + 1).max(1) as usize).min(8)
            };
            let mut consider = |k: usize, c: f32, br: Vec<usize>| {
                let mut cost = shrink + c;
                if palt {
                    cost += 0.4;
                }
                if k > n0 {
                    cost += weights.wrap * 1.5 * (k - n0) as f32;
                }
                if !st.fill {
                    // 見出し・項目の名前は、少し縮めれば 1 行に収まるなら 1 行にする（0.95 倍の 1 行 > 等倍の 2 行）
                    cost += weights.wrap * 0.5 * (k - 1) as f32;
                }
                // fewer lines than the original is fine (the caller centres the block vertically)
                if best.as_ref().is_none_or(|b| cost < b.0) {
                    best = Some((cost, s, palt, k, br));
                }
            };
            if PARAGRAPH_DP && st.fill && m.adv.iter().all(|&a| a >= 0.0) {
                paragraph_breaks(&m, &bps, n, kmax, maxw, &char_count, consider);
            } else {
                let balanced = st.align == Align::Center && !st.fill;
                for k in 1..=kmax {
                    if let Some((c, br)) = best_breaks(&m, &bps, n, k, maxw, balanced, st.fill, &char_count, &prio) {
                        consider(k, c, br);
                    }
                }
            }
        }
    }
    let (cost, s, palt, k, br, overflow) = match best {
        Some((c, s, p, k, br)) => (c, s, p, k, br, false),
        None => {
            // nothing fits: smallest scale, as many lines as allowed, greedy; flag for a shorter translation
            let s = *scales.last().unwrap();
            (99.0, s, true, 1, Vec::new(), true)
        }
    };
    // final layout with explicit line breaks
    let mut t = String::new();
    let mut last = 0usize;
    for b in br.iter().chain(std::iter::once(&n)) {
        let seg = String::from_utf16_lossy(&u[last..*b]);
        if last > 0 {
            t.push('\u{2028}');
        }
        t.push_str(seg.trim_end_matches(' '));
        last = *b;
    }
    let em = st.em * s;
    let lay = make_layout(dw, &t, st, em, palt, maxw)?;
    let pitch = pitch_for(st, em);
    unsafe {
        // ideographic em box centred in a uniform line: baseline = (pitch - em)/2 + 0.88 em
        lay.SetLineSpacing(DWRITE_LINE_SPACING_METHOD_UNIFORM, pitch, (pitch - em) / 2.0 + 0.88 * em)?;
        lay.SetTextAlignment(match st.align {
            Align::Left => DWRITE_TEXT_ALIGNMENT_LEADING,
            Align::Center => DWRITE_TEXT_ALIGNMENT_CENTER,
            Align::Right => DWRITE_TEXT_ALIGNMENT_TRAILING,
        })?;
        let mut tm = DWRITE_TEXT_METRICS::default();
        lay.GetMetrics(&mut tm)?;
        Ok(Fit {
            layout: lay,
            text: t,
            scale: s,
            palt,
            lines: k,
            width: tm.width,
            height: tm.height,
            first_baseline: (pitch - em) / 2.0 + 0.88 * em,
            cost,
            overflow,
        })
    }
}

/// Line pitch for Japanese: keep the original pitch when it is generous enough, else 1.4 em
/// (Japanese needs more leading than Latin; 1.15 em looks cramped).
pub fn pitch_for(st: &Style, em_ja: f32) -> f32 {
    match st.pitch {
        Some(p) => p.max(1.3 * em_ja).min(1.75 * em_ja),
        None => 1.4 * em_ja,
    }
}

/// Font mapping table: original family -> Japanese family. Weight is passed through (DirectWrite picks the
/// nearest face; Noto Sans JP is variable 100–900).
pub fn map_family(latin: &str, web: bool) -> &'static str {
    let l = latin.to_lowercase();
    let has = |k: &str| l.contains(k);
    // 中国語・韓国語の書体（試験的。UIA は書体の名前をその言語で返すこともある: 宋体・맑은 고딕）: 明朝の仲間（宋体・
    // 明體・바탕・명조・楷書）は明朝、等幅（～체・NSimSun）は等幅、ほかはゴシック
    let cjk_mono = [
        "gulimche",
        "dotumche",
        "batangche",
        "gungsuhche",
        "nsimsun",
        "mingliu_hkscs",
        "굴림체",
        "돋움체",
        "바탕체",
        "新宋体",
    ];
    let cjk_serif = [
        "simsun", "songti", "mingliu", "pmingliu", "kaiti", "dfkai", "fangsong", "batang", "gungsuh", "myeongjo",
        "宋体", "宋體", "明體", "明体", "楷体", "楷體", "仿宋", "바탕", "궁서", "명조",
    ];
    let cjk_sans = [
        "yahei",
        "jhenghei",
        "simhei",
        "heiti",
        "dengxian",
        "malgun",
        "gulim",
        "dotum",
        "nanumgothic",
        "nanum gothic",
        "nanumbarun",
        "noto sans cjk",
        "noto sans sc",
        "noto sans tc",
        "noto sans kr",
        "source han sans",
        "微软雅黑",
        "微軟正黑體",
        "黑体",
        "黑體",
        "等线",
        "맑은 고딕",
        "굴림",
        "돋움",
        "나눔고딕",
    ];
    if cjk_mono.iter().any(|k| has(k)) {
        return "BIZ UDGothic";
    }
    if cjk_serif.iter().any(|k| has(k)) && !has("sans") {
        return if web { "Noto Serif JP" } else { "Yu Mincho" };
    }
    if cjk_sans.iter().any(|k| has(k)) {
        return if web { "Noto Sans JP" } else { "Yu Gothic UI" };
    }
    if has("consolas") || has("courier") || has("mono") || has("cascadia") || has("menlo") {
        "BIZ UDGothic"
    } else if has("georgia")
        || has("times")
        || has("serif") && !has("sans")
        || has("cambria")
        || has("garamond")
        || has("book")
        || has("copperplate")
        || has("trajan")
    {
        if web {
            "Noto Serif JP"
        } else {
            "Yu Mincho"
        }
    } else if has("comic") || has("rounded") || has("nunito") || has("quicksand") {
        "HG丸ｺﾞｼｯｸM-PRO"
    } else if has("impact") || has("showcard") || has("black") || has("heavy") {
        "HG創英角ｺﾞｼｯｸUB"
    } else if has("segoe") || has("tahoma") || has("ms sans") || has("ms shell") || has("system-ui") {
        "Yu Gothic UI"
    } else if web {
        "Noto Sans JP"
    } else {
        "Yu Gothic UI"
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn paragraph_cost_and_breaks_match_each_line_count() {
        // 空白の連続、幅ゼロのクラスタ、同点、0.5 px の許容幅、途中から足すと丸めが違う幅。
        for adv in [vec![1.0; 12], vec![0.0; 12], vec![10.3, 9.2, 0.0, 0.1, 7.7, 0.1, 5.2, 0.0, 9.4, 0.3, 0.4, 6.1]] {
            let n = adv.len();
            let m = Measure { adv, ws: (0..n).map(|i| matches!(i, 2 | 3 | 4 | 9 | 11)).collect() };
            for bps in [vec![], vec![2, 4, 7, 10], (1..n).collect()] {
                for maxw in [0.5, 2.5, 4.5, 9.8, 19.0, 20.0, 55.0, 100.0] {
                    let count = |a, b| b - a;
                    let mut got = vec![None; 8];
                    paragraph_breaks(&m, &bps, n, 8, maxw, &count, |k, c, br| got[k - 1] = Some((c.to_bits(), br)));
                    for (i, result) in got.into_iter().enumerate() {
                        let expected = best_breaks(&m, &bps, n, i + 1, maxw, false, true, &count, &|_| 0.0);
                        assert_eq!(result, expected.map(|(c, br)| (c.to_bits(), br)), "{bps:?} {maxw} {i}");
                    }
                }
            }
        }
    }

    fn assert_same_fit(a: &Fit, b: &Fit) {
        assert_eq!(a.text, b.text);
        assert_eq!((a.palt, a.lines, a.overflow), (b.palt, b.lines, b.overflow));
        let bits = |f: &Fit| [f.cost, f.scale, f.width, f.height, f.first_baseline].map(f32::to_bits);
        assert_eq!(bits(a), bits(b));
        // 描画に使う DirectWrite の各行・各ランの位置と大きさも比較する。
        let positions = |f: &Fit| unsafe {
            let mut len = 0;
            let _ = f.layout.HitTestTextRange(0, u32::MAX / 2, 0.0, 0.0, None, &mut len);
            let mut runs = vec![DWRITE_HIT_TEST_METRICS::default(); len as usize];
            f.layout.HitTestTextRange(0, u32::MAX / 2, 0.0, 0.0, Some(&mut runs), &mut len).unwrap();
            runs.iter()
                .map(|r| (r.textPosition, r.length, [r.left, r.top, r.width, r.height].map(f32::to_bits)))
                .collect::<Vec<_>>()
        };
        assert_eq!(positions(a), positions(b));
    }

    #[test]
    fn paragraph_fit_preserves_layout() {
        let dw: IDWriteFactory = unsafe { DWriteCreateFactory(DWRITE_FACTORY_TYPE_SHARED).unwrap() };
        let weights = Weights { shrink: 0.35355338, wrap: 0.57434916, ..Weights::default() };
        for align in [Align::Left, Align::Center, Align::Right] {
            let st = Style {
                latin: "Segoe UI".into(),
                ja: "Yu Gothic UI".into(),
                weight: 400,
                italic: true,
                em: 23.75,
                align,
                pitch: Some(34.25),
                ja_scale: 1.0,
                fill: true,
            };
            for (text, w, h, bounded) in [
                ("「保存」したら、画面を閉じてください。次の章へ進みます。", 131.5, 180.0, false),
                ("A12  あ　いう𠮷野家。か\u{3099}き（3,500円）…  ABC!  ", 148.25, 92.0, true),
                ("一二三四五六七八九十一二三四五六七八九十", 95.0, 270.0, true),
                ("VeryLongUnbreakableIdentifier", 4.0, 50.0, false),
                ("短い文", 300.0, 2.0, true),
            ] {
                let old = fit_impl::<false>(&dw, text, &st, w, h, 2, 0.47, bounded, &weights).unwrap();
                let new = fit_weighted(&dw, text, &st, w, h, 2, 0.47, bounded, &weights).unwrap();
                assert_same_fit(&old, &new);
            }
        }
    }

    /// 覚えておいた字ごとの幅は、書体・大きさ・文を行き来しても、組む幅がいくつでも、測り直した幅と同じ
    #[test]
    fn remembered_widths_are_the_measured_ones() {
        let dw: IDWriteFactory = unsafe { DWriteCreateFactory(DWRITE_FACTORY_TYPE_SHARED).unwrap() };
        let st = Style {
            latin: "Segoe UI".into(),
            ja: "Yu Gothic UI".into(),
            weight: 400,
            italic: false,
            em: 23.75,
            align: Align::Left,
            pitch: None,
            ja_scale: 1.0,
            fill: true,
        };
        let styles = [
            st.clone(),
            Style { em: 17.0, ..st.clone() },
            Style { weight: 700, ..st.clone() },
            Style { italic: true, ..st.clone() },
            Style { ja_scale: 0.9, ..st.clone() },
            Style { latin: "Consolas".into(), ja: "BIZ UDGothic".into(), ..st },
        ];
        for text in ["A12  あ　いう𠮷野家。か\u{3099}き（3,500円）…  ABC!  ", "短い文", "", "短い文"] {
            for st in styles.iter().chain(&styles) {
                let n = utf16(text).len();
                let kept = natural_widths(&dw, text, st, n).unwrap();
                for (palt, kept) in [false, true].into_iter().zip(kept.iter()) {
                    let fresh = measure(&make_layout(&dw, text, st, st.em, palt, 7.0).unwrap(), n).unwrap();
                    let bits = |m: &Measure| m.adv.iter().map(|v| v.to_bits()).collect::<Vec<_>>();
                    assert_eq!((bits(kept), &kept.ws), (bits(&fresh), &fresh.ws), "{text} palt={palt}");
                }
            }
        }
    }

    #[test]
    fn skipping_uncompetitive_sizes_matches_exhaustive_search() {
        let dw: IDWriteFactory = unsafe { DWriteCreateFactory(DWRITE_FACTORY_TYPE_SHARED).unwrap() };
        let mut st = Style {
            latin: "Segoe UI".into(),
            ja: "Yu Gothic UI".into(),
            weight: 400,
            italic: false,
            em: 24.0,
            align: Align::Left,
            pitch: None,
            ja_scale: 1.0,
            fill: true,
        };
        for (text, w, h, shrink, wrap, fill) in [
            ("一行に収まる", 320.0, 50.0, 0.0, 0.0, true), // 等費用でも先の倍率を残す
            ("一二三四五六七八九十", 192.0, 40.0, 0.25, 4.0, true), // 縮めた方が安い
            ("長い文章の最後に一字。", 104.5, 120.0, 1.0, -0.5, true),
            ("短い句、次の句。最後の句。", 154.5, 110.0, 0.25, 0.25, false),
        ] {
            st.fill = fill;
            let weights = Weights { shrink, wrap, ..Weights::default() };
            let old = fit_impl::<false>(&dw, text, &st, w, h, 1, 0.5, false, &weights).unwrap();
            let new = fit_weighted(&dw, text, &st, w, h, 1, 0.5, false, &weights).unwrap();
            assert_same_fit(&old, &new);
        }
    }

    #[test]
    fn bounded_fit_includes_the_full_directwrite_line_height() {
        let dw: IDWriteFactory = unsafe { DWriteCreateFactory(DWRITE_FACTORY_TYPE_SHARED).unwrap() };
        let style = Style {
            latin: "Segoe UI".into(),
            ja: "Yu Gothic UI".into(),
            weight: 400,
            italic: false,
            em: 32.0,
            align: Align::Left,
            pitch: None,
            ja_scale: 1.0,
            fill: true,
        };
        for height in [30.0, 50.0, 70.0, 110.0] {
            let f = fit_bounded(&dw, "保存した内容を確かめてから画面を閉じてください。", &style, 300.0, height, 2, 0.4)
                .unwrap();
            assert!(!f.overflow, "height={height}");
            assert!(f.height <= height + 0.5, "height={height} actual={}", f.height);
            assert!(f.width <= 300.5);
        }
    }
}
