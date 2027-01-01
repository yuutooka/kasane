//! 字が少しずつ出ている行の、字の先を元の大きさの絵で追う。
//!
//! 見張りは窓の絵を 4 px ごとに間引いて比べる（`Calm`）。「.」や「l」は幅が 3 px ほどしか無く、間引いた絵では出たと
//! 分からないことがある。OCR も、出はじめたばかりの語を落とす（「It is over. We l」を「It is over.」と読む）。どちらでも
//! 止まったように見えて、文の途中を出きったと取り違えていた。ここでは、読めた行の先に、その行の字と同じ明るさの画素が
//! 現れたかを見る（何の字かは読まない）。変わったかどうかだけでは、行の後ろで動く絵を字と取り違え、いつまでも待っていた。

use std::collections::VecDeque;

use super::edit::luma;
use super::*;
use crate::map::TypedRow;
use crate::wgc::Frame;

/// 行の端から先に見る幅と、行の上下に足す高さ（字の高さの何倍か）。足した高さまで変わったなら、字ではなく地が動いている
const AHEAD_EM: f32 = 2.5;
const MARGIN_EM: f32 = 0.5;
/// 読みの箱の端は、最後の字の端と少しずれることがある
const SLACK_EM: f32 = 0.3;
/// 読めた端の先に、読めていない字が続いて見えるとみなす間の上限と、たどる長さの上限（字の高さの何倍か）
const WORD_GAP_EM: f32 = 1.0;
const UNREAD_EM: f32 = 8.0;
/// 増えた字の高さの上限
const LETTER_EM: f32 = 1.2;
/// 地と字の明るさの差の下限（これより薄い字は追わない）
const MIN_TONE: i32 = 24;
/// 字が現れた画素: 明るさ（地 0・字 100）が `INK` 以上で、前の絵から `GAIN` 以上増えた
const INK: i32 = 50;
const GAIN: i32 = 40;
/// 字とみなす画素の数。散らばった粒は囲む矩形が広いので、その 1/`SPARSE` に足りなければ字とみなさない
const MIN_PX: usize = 2;
const SPARSE: usize = 8;

/// 少し前の絵（`Recent`）を覚えておく長さと、絵の間（これより近い絵はまとめる）
const RECENT_FOR: Duration = Duration::from_millis(240);
const RECENT_STEP: Duration = Duration::from_millis(30);
/// 行の終わりから手前に見る幅（字の高さの何倍か）。打ち出しなら、`RECENT_FOR` のあいだに出た字がだいたい入る
const BACK_EM: f32 = 2.0;
/// 少し前の絵での、字とみなす明るさと、変わったとみなす差（地 0・字 100。升の平均なので、細い線や点は 1/4 ほどの濃さに
/// なる）。差は、明るさそのものでも `THIN_LEAST` 以上（動画の粒を字と取り違えない）
const THIN_INK: i32 = 18;
const THIN_GAIN: i32 = 14;
const THIN_LEAST: i32 = 8;
/// 絵がこれより短い間で続けて届く窓では、次の絵が `LATE_MIN` か、いつもの間の 2.5 倍まで遅れても、止まったとみなさない
const FLOWING: Duration = Duration::from_millis(100);
const LATE_MIN: Duration = Duration::from_millis(80);

/// 行の終わりに字が増えてからこれだけたてば、はじめて読めた文は出きったとみなす（標準の方。低遅延は `SETTLE`）。1 字 60 ms の
/// 打ち出しは語の間で 120 ms 止まって見えるので、`CONFIRM` だけでは途中の文を描いていた
const TYPING_QUIET: Duration = Duration::from_millis(160);

/// これより長い行の頭と終わりが同じ絵で現れたら、いちどに現れた行とみなす（字の高さの何倍か。12 字ほど）。1 字ずつ出る行なら、
/// 終わりの字が出るころには、頭の字はもう前の絵にある
const AT_ONCE_EM: f32 = 6.0;

/// 見えはじめたばかりの文が、行の終わりに字が増えてからどれだけたてば出きったとみなせるか。`hold` は、字の間が分かっている
/// 文の待つ長さ（`Typing::hold`）。
fn typed_quiet(hold: Option<Duration>) -> Duration {
    hold.unwrap_or(crate::lag::pick(TYPING_QUIET, SETTLE))
}

/// 字が少しずつ出ている行の先の絵を、欠片ごとに覚える。
#[derive(Default)]
pub(super) struct TypedEnds {
    kept: Vec<Ahead>,
}

struct Ahead {
    piece: PieceId,
    line: Rect,
    /// ここまでは字が出ている（画面の x。読めた行の端か、そのあと増えた字の端）
    end: i32,
    /// `end` の先の、最後に変わったときの絵（画面の矩形と BGRA の画素）
    at: Rect,
    px: Vec<u8>,
}

impl TypedEnds {
    /// 新しい絵 `img` で、字が少しずつ出ている行の先を見る。字が増えていれば、その行の端が変わったことにして（`Calm`）、
    /// 「続けて読めた」も、絵を撮った時刻から数え直す（`Map::grew`）。`read`: 行を読んだ絵（はじめて見る行は、これと比べる）。
    pub(super) fn follow(&mut self, img: &Frame, map: &mut Map, calm: &mut Calm, scale: f32, read: Option<(&[u8], Rect)>) {
        let now = Instant::now();
        let (rows, taken) = (map.typed_rows(scale, now), img.taken(now));
        for piece in self.look(img, &rows, read) {
            let Some(row) = rows.iter().find(|r| r.piece == piece) else { continue };
            let line = row.line;
            calm.touch(Rect { x: line.x + line.w, w: 1, ..line }, now);
            map.grew(piece, taken);
        }
    }

    /// `rows` のうち、前に見た絵（はじめての行は、それを読んだ絵 `read`: BGRA の画素と画面の矩形）から、先に字が増えた
    /// 欠片。
    fn look(&mut self, img: &Frame, rows: &[TypedRow], read: Option<(&[u8], Rect)>) -> Vec<PieceId> {
        let (mut grown, mut kept) = (Vec::new(), Vec::with_capacity(rows.len()));
        for &TypedRow { piece, line, em } in rows {
            let px = |k: f32| (k * em) as i32;
            let same = |k: &Ahead| {
                k.piece == piece && (k.line.x - line.x).abs().max((k.line.y - line.y).abs()) <= px(SLACK_EM)
            };
            let known = self.kept.iter().position(same).map(|i| self.kept.swap_remove(i));
            let ahead = |end: i32| {
                let (w, h) = (px(AHEAD_EM), line.h + 2 * px(MARGIN_EM));
                clip(Rect { x: end, y: line.y - px(MARGIN_EM), w, h }, img.bounds())
            };
            let around = Rect { y: line.y - px(MARGIN_EM), h: line.h + 2 * px(MARGIN_EM), ..line };
            // はじめて見る行は、読んだ絵で字が続いて見えた所から
            let first = || letters_end(read.unwrap_or((&img.bgra, img.bounds())), line, em, tones(img, around));
            let mut end = known.as_ref().map_or_else(first, |k| k.end);
            let old = known.as_ref().map(|k| (&k.px[..], k.at)).or(read);
            // 止まった会話の箱など、先の絵が前とまったく同じなら見るまでもない
            let still = known.as_ref().is_some_and(|k| k.at == ahead(end) && img.crop(k.at).is_some_and(|px| px == k.px));
            let ink = old.filter(|_| !still).and_then(|old| {
                appeared(img, old, clip(ahead(end), old.1), tones(img, around)?)
            });
            if let Some((m, n)) = ink {
                let on_row = m.y < line.y + line.h && m.y + m.h > line.y;
                if on_row && m.h <= px(LETTER_EM) && n * SPARSE >= (m.w * m.h) as usize {
                    grown.push(piece);
                    end = m.x + m.w;
                }
            }
            // 現れなければ前の絵のまま比べ続ける（少しずつ濃くなる字は、1 枚ごとの差では分からない）
            kept.push(match known {
                Some(k) if ink.is_none() => k,
                _ => Ahead { piece, line, end, at: ahead(end), px: img.crop(ahead(end)).unwrap_or_default() },
            });
        }
        self.kept = kept;
        grown
    }
}

/// 少し前までの絵。はじめて読めた行の終わりに、字がいつ増えたかを、読んだあとから調べる（読む前は、どこに行が出るか
/// 分からない）。4 x 4 画素の升の平均をとった灰色の絵で、`Calm` の間引いた絵では見落とす細い線や点も、薄く残る。
///
/// 時刻は、絵を撮った時刻で数える。撮ってから届くまでは 5〜60 ms とまちまちで、届いた時刻で数えると、字の止まっている間が
/// 実際より最大 50 ms 長く見え、語の間を出きったと取り違えた（撮った時刻なら 2 ms まで）。
#[derive(Default)]
pub(super) struct Recent {
    /// 古い順
    pics: VecDeque<Means>,
    /// 届いた絵の、撮った時刻と届いた時刻（新しい順）
    came: Vec<(Instant, Instant)>,
}

struct Means {
    /// 撮った時刻
    at: Instant,
    /// 画面の矩形
    area: Rect,
    px: Vec<u8>,
}

impl Recent {
    /// `taken` に撮って `arrived` に届いた絵 `img` を覚える。前に覚えた絵と近ければ覚えない（いちばん新しい絵は、調べる
    /// ときに渡される）。
    pub(super) fn push(&mut self, img: &Frame, taken: Instant, arrived: Instant) {
        self.came.insert(0, (taken, arrived));
        self.came.truncate(5);
        if self.pics.back().is_some_and(|p| p.area != img.bounds()) {
            self.pics.clear();
        }
        let before = |p: &Means| taken.saturating_duration_since(p.at);
        if self.pics.back().is_some_and(|p| before(p) < RECENT_STEP) {
            return;
        }
        // `RECENT_FOR` より前の絵は 1 枚だけ残す
        let old = self.pics.get(1).is_some_and(|p| before(p) >= RECENT_FOR);
        let spare = if old { self.pics.pop_front() } else { None };
        let px = means(&img.bgra, img.w as usize, spare.map(|p| p.px).unwrap_or_default());
        self.pics.push_back(Means { at: taken, area: img.bounds(), px });
    }

    /// 最後に届いた絵を撮った時刻。
    pub(super) fn last_frame(&self) -> Option<Instant> {
        self.came.first().map(|c| c.0)
    }

    /// 絵が続けて届く窓（ゲームなど）で、次の絵を待っているところなら、最後の絵を撮った時刻と届いた時刻。いつもよりずっと
    /// 長く届かなければ、窓が止まった（変わらない窓の絵は届かない）とみなして None。
    fn waiting(&self, now: Instant) -> Option<(Instant, Instant)> {
        let mut gaps: Vec<Duration> = self.came.windows(2).map(|p| p[0].0.saturating_duration_since(p[1].0)).collect();
        gaps.sort();
        let (&last, &usual) = (self.came.first()?, gaps.get(2)?);
        let late = now.saturating_duration_since(last.1);
        (gaps.len() == 4 && usual <= FLOWING && late <= (usual * 5 / 2).max(LATE_MIN)).then_some(last)
    }

    /// 絵から分かっているのはここまで、という時刻。次の絵を待っているあいだは、止まったのではなく見えていないので、最後の
    /// 絵を撮った時刻。止まった窓でも、撮ったばかりの絵は届く途中かもしれないので、その分だけ前。
    pub(super) fn seen(&self, now: Instant) -> Instant {
        if let Some((taken, _)) = self.waiting(now) {
            return taken;
        }
        let way = self.came.iter().map(|(taken, arrived)| arrived.saturating_duration_since(*taken)).max();
        let known = now.checked_sub(way.unwrap_or_default().min(LATE_MIN)).unwrap_or(now);
        self.last_frame().map_or(known, |last| last.max(known))
    }

    /// `seen` と同じことを、絵が届いた時刻で（`Calm` は届いた時刻で数えている）。
    pub(super) fn arrived(&self, now: Instant) -> Instant {
        self.waiting(now).map_or(now, |last| last.1)
    }

    /// 行 `line` の終わりの辺りに字が増えてから、出きったとみなせるだけの長さ（`typed_quiet`。いちどに現れた行は `confirm`）が
    /// たつ時刻。もう過ぎていれば None。
    pub(super) fn letters_due(
        &self,
        img: &Frame,
        line: Rect,
        em: f32,
        hold: Option<Duration>,
        now: Instant,
    ) -> Option<Instant> {
        let last = self.last_letter(img, line, em);
        let at_once = hold.is_none() && last.is_some_and(|l| l.at_once);
        let quiet = if at_once { confirm() } else { typed_quiet(hold) };
        // 見はじめたばかりの窓では、いちばん古い絵のすぐ前に字が増えていたかもしれない（長く見ている窓のいちばん古い絵は、
        // いつも `RECENT_FOR` より前の物）
        let first = self.pics.front()?.at + quiet.min(RECENT_FOR);
        let due = last.map_or(first, |l| l.at + quiet);
        // 絵が遅れているあいだは、まだ見えていない
        Some(due + now.saturating_duration_since(self.seen(now))).filter(|t| *t > now)
    }

    /// 行 `line`（字の高さ `em`）の終わりの辺りに、最後に字が増えた・変わった絵。覚えている間に変わっていなければ None。
    /// `img` はいちばん新しい絵（字の明るさを測る）。
    fn last_letter(&self, img: &Frame, line: Rect, em: f32) -> Option<LastLetter> {
        let px = |k: f32| (k * em) as i32;
        let row = Rect { y: line.y - px(MARGIN_EM), h: line.h + 2 * px(MARGIN_EM), ..line };
        let (ground, ink) = tones(img, row)?;
        let (from, to) = (line.x + line.w - px(BACK_EM), letters_end((&img.bgra, img.bounds()), line, em, Some((ground, ink))));
        let end = Rect { x: from, w: to.max(line.x + line.w) + px(AHEAD_EM) - from, ..line };
        let at = self.last_change(img, row, end, ink)?;
        let head = Rect { w: px(BACK_EM), ..line };
        let at_once = line.w >= px(AT_ONCE_EM) && self.last_change(img, row, head, ink) == Some(at);
        Some(LastLetter { at, at_once })
    }

    /// 行 `row` の中の `part` の字（明るさ `ink`）が、最後に変わった絵の時刻。
    fn last_change(&self, img: &Frame, row: Rect, part: Rect, ink: i32) -> Option<Instant> {
        let mut newer = self.last_frame()?;
        let now = Means::around(img, row, part, newer)?.levels(row, part, ink)?;
        for p in self.pics.iter().rev() {
            let same = p.levels(row, part, ink).is_some_and(|before| !letters_differ(&now, &before));
            if !same {
                return Some(newer);
            }
            newer = p.at;
        }
        None
    }
}

/// 行の終わりに最後に字が増えた絵（`Recent::last_letter`）。
#[derive(Clone, Copy, Debug)]
struct LastLetter {
    /// 撮った時刻
    at: Instant,
    /// 行の頭も、同じ絵で変わった
    at_once: bool,
}

impl Means {
    /// `at` に撮った絵 `img` の、`a` と `b` の辺りだけ。升の切れ目は、絵の全体をとったときにそろえる。
    fn around(img: &Frame, a: Rect, b: Rect, at: Instant) -> Option<Self> {
        let (all, x, y) = (img.bounds(), a.x.min(b.x), a.y.min(b.y));
        let r = clip(Rect { x, y, w: (a.x + a.w).max(b.x + b.w) - x, h: (a.y + a.h).max(b.y + b.h) - y }, all);
        let (x, y) = ((r.x - all.x) / 4 * 4, (r.y - all.y) / 4 * 4);
        let end = |v: i32, max: i32| ((v + 3) / 4).min(max / 4) * 4;
        let (w, h) = (end(r.x - all.x + r.w, all.w) - x, end(r.y - all.y + r.h, all.h) - y);
        let area = Rect { x: all.x + x, y: all.y + y, w, h };
        Some(Self { at, area, px: means(&img.crop(area)?, w as usize, Vec::new()) })
    }

    /// 画面の矩形 `r` にかかる升（上から 1 行ずつ）。
    fn within(&self, r: Rect) -> impl Iterator<Item = Vec<i32>> + '_ {
        let (w, h) = (self.area.w / 4, self.area.h / 4);
        let (x, y) = (r.x - self.area.x, r.y - self.area.y);
        let cols = x.max(0) / 4..((x + r.w + 3) / 4).min(w);
        let rows = (y.max(0) + 3) / 4..((y + r.h + 3) / 4).min(h);
        rows.map(move |y| cols.clone().map(|x| i32::from(self.px[(y * w + x) as usize])).collect())
    }

    /// `end` の升の明るさと、横に並ぶ 2 つの和（細い縦の線は、升の切れ目で 2 つに分かれると、どちらの升でも薄い）。`row` の
    /// 真ん中の値（地）を 0、`ink` を 100 とする。もう 1 つは、その 100 あたりの明るさの差。差が小さければ None。
    fn levels(&self, row: Rect, end: Rect, ink: i32) -> Option<(Vec<i32>, i32)> {
        let mut around: Vec<i32> = self.within(row).flatten().collect();
        around.sort_unstable();
        let ground = *around.get(around.len() / 2)?;
        let tone = ink - ground;
        if tone.abs() < MIN_TONE {
            return None;
        }
        let mut levels = Vec::new();
        for mut cells in self.within(end) {
            cells.iter_mut().for_each(|v| *v = (*v - ground) * 100 / tone);
            levels.extend(cells.windows(2).map(|pair| pair[0] + pair[1]));
            levels.append(&mut cells);
        }
        Some((levels, tone.abs()))
    }
}

/// 同じ所の明るさ（`Means::levels`）の間で、字が増えたか減ったか。
fn letters_differ(a: &(Vec<i32>, i32), b: &(Vec<i32>, i32)) -> bool {
    let least = THIN_GAIN.max(THIN_LEAST * 100 / a.1.min(b.1));
    a.0.iter().zip(&b.0).any(|(a, b)| *a.max(b) >= THIN_INK && (a - b).abs() >= least)
}

/// 幅 `w` の絵（BGRA の画素）を 4 x 4 画素の升に分けた、升ごとの明るさの平均（升の 1 行目と 3 行目だけを使う）。`px` は
/// 使い回す入れ物。
fn means(bgra: &[u8], w: usize, mut px: Vec<u8>) -> Vec<u8> {
    px.clear();
    let line = w * 4;
    for rows in bgra.chunks_exact((line * 4).max(1)) {
        px.extend(rows[..line].chunks_exact(16).zip(rows[2 * line..].chunks_exact(16)).map(|(p, q)| {
            let sum = |c: usize| [0, 4, 8, 12].iter().map(|i| u32::from(p[c + i]) + u32::from(q[c + i])).sum::<u32>();
            ((sum(0) * 29 + sum(1) * 150 + sum(2) * 77) >> 11) as u8
        }));
    }
    px
}

/// BGRA の画素 `px`（画面の矩形 `r`）の中の、画面の (x, y) の画素。
fn pixel(px: &[u8], r: Rect, x: i32, y: i32) -> &[u8] {
    let i = (((y - r.y) * r.w + x - r.x) * 4) as usize;
    &px[i..i + 4]
}

/// `area`（行と、その上下に少し足した箱）の地と字の明るさ: 真ん中の値と、そこから遠い方の端。上下に足すのは、縁取りの
/// ある字では、行の箱だけだと縁の色が真ん中の値になるから。差が小さければ None。
fn tones(img: &Frame, area: Rect) -> Option<(i32, i32)> {
    let px = img.crop(clip(area, img.bounds()))?;
    let mut count = [0usize; 256];
    px.chunks_exact(4).for_each(|p| count[luma(p) as usize] += 1);
    let at = |percent: usize| {
        let (mut v, mut left) = (0, px.len() / 4 * percent / 100);
        while v < 255 && count[v] <= left {
            left -= count[v];
            v += 1;
        }
        v as i32
    };
    let (dark, ground, light) = (at(1), at(50), at(99));
    let ink = if light - ground >= ground - dark { light } else { dark };
    ((ink - ground).abs() >= MIN_TONE).then_some((ground, ink))
}

/// 行 `line` の字が、絵 `(px, r)` ではどこまで続いて見えるか（画面の x）。OCR は出はじめの語を落とすことがある（「It is over. We
/// lo」を「It is over.」と読む）。読めた端のすぐ先だけを見ていると、落とした語の先に増えた字に気づかない。
fn letters_end((px, r): (&[u8], Rect), line: Rect, em: f32, tones: Option<(i32, i32)>) -> i32 {
    let mut end = line.x + line.w - (SLACK_EM * em) as i32;
    let Some((ground, ink)) = tones else { return end };
    let area = clip(Rect { x: end, w: (UNREAD_EM * em) as i32, ..line }, r);
    let lit = |x: i32| (area.y..area.y + area.h).any(|y| (luma(pixel(px, r, x, y)) - ground) * 100 / (ink - ground) >= INK);
    for x in area.x..area.x + area.w {
        if lit(x) {
            end = x + 1;
        } else if x - end > (WORD_GAP_EM * em) as i32 {
            break;
        }
    }
    end
}

/// 絵 `img` の `area` の中で、前の絵 `old` には無かった字の明るさの画素を囲む矩形と、その数。
fn appeared(img: &Frame, old: (&[u8], Rect), area: Rect, (ground, ink): (i32, i32)) -> Option<(Rect, usize)> {
    let level = |p: &[u8]| (luma(p) - ground) * 100 / (ink - ground);
    let (mut n, mut lo, mut hi) = (0, (i32::MAX, i32::MAX), (i32::MIN, i32::MIN));
    for y in area.y..area.y + area.h {
        for x in area.x..area.x + area.w {
            let now = level(pixel(&img.bgra, img.bounds(), x, y));
            if now >= INK && now - level(pixel(old.0, old.1, x, y)) >= GAIN {
                n += 1;
                lo = (lo.0.min(x), lo.1.min(y));
                hi = (hi.0.max(x), hi.1.max(y));
            }
        }
    }
    (n >= MIN_PX).then(|| (Rect { x: lo.0, y: lo.1, w: hi.0 - lo.0 + 1, h: hi.1 - lo.1 + 1 }, n))
}

#[cfg(test)]
mod tests {
    use super::*;

    const EM: f32 = 20.0;
    const NONE: [PieceId; 0] = [];

    /// 400 x 80 の暗い絵（左上は画面の (100, 50)）に、行の字（絵の x 40〜140、y 32〜46 の縦の線）と `marks`（絵の座標）を
    /// 明るく塗る
    fn frame(id: u64, marks: &[Rect]) -> Frame {
        let (w, h) = (400u32, 80u32);
        let mut bgra = [30u8, 24, 20, 255].repeat((w * h) as usize);
        let text: Vec<Rect> = (0..14).map(|i| at(42 + i * 7, 32, 2, 14)).collect();
        for m in text.iter().chain(marks) {
            for y in m.y..m.y + m.h {
                for x in m.x..m.x + m.w {
                    let at = ((y as u32 * w + x as u32) * 4) as usize;
                    bgra[at..at + 3].fill(230);
                }
            }
        }
        Frame { w, h, bgra, origin: (100, 50), id, time: 0, dirty: None }
    }

    fn at(x: i32, y: i32, w: i32, h: i32) -> Rect {
        Rect { x, y, w, h }
    }

    /// 欠片 `piece` の行: 絵の (40, 30) から幅 `w`（画面の座標）
    fn row(piece: PieceId, w: i32) -> TypedRow {
        TypedRow { piece, line: at(140, 80, w, 18), em: EM }
    }

    /// `img` を、行を読んだ絵として渡す
    fn read(img: &Frame) -> Option<(&[u8], Rect)> {
        Some((&img.bgra, img.bounds()))
    }

    #[test]
    fn marks_too_small_for_the_thumbnail_are_noticed_one_by_one() {
        // 「...」の点と、「I」「l」の縦の線。どれも 4 px ごとの画素にかからない
        for marks in [
            [at(141, 45, 3, 3), at(149, 45, 3, 3), at(157, 45, 3, 3)],
            [at(145, 30, 3, 18), at(153, 30, 3, 18), at(161, 30, 3, 18)],
        ] {
            let frames: Vec<Frame> = (0..=3).map(|n| frame(n as u64, &marks[..n])).collect();
            for f in &frames {
                assert_eq!(Thumb::of(f).diff(&Thumb::of(&frames[0])), 0.0);
            }
            let mut ends = TypedEnds::default();
            assert_eq!(ends.look(&frames[0], &[row(7, 100)], None), NONE, "はじめの絵には比べる物が無い");
            for n in 1..=3 {
                assert_eq!(ends.look(&frames[n], &[row(7, 100)], None), vec![7], "{n}");
                assert_eq!(ends.look(&frames[n], &[row(7, 100)], None), NONE, "{n}: 変わっていない");
            }
        }
    }

    #[test]
    fn letters_are_followed_far_beyond_what_was_read() {
        // 読みは幅 100 のまま（OCR が新しい語を落としている）、先に 8 字増える
        let letters: Vec<Rect> = (0..8).map(|i| at(146 + i * 14, 34, 11, 14)).collect();
        let mut ends = TypedEnds::default();
        ends.look(&frame(0, &[]), &[row(7, 100)], None);
        for n in 1..=8 {
            assert_eq!(ends.look(&frame(n as u64, &letters[..n]), &[row(7, 100)], None), vec![7], "{n} 字");
        }
    }

    /// 「It is over. We lost」のように、読めた行（絵の x 140 まで）の先に続く `n` 字
    fn unread(n: usize) -> Vec<Rect> {
        (0..n).map(|i| at(146 + i as i32 * 14, 34, 11, 14)).collect()
    }

    #[test]
    fn letters_are_noticed_after_words_the_reading_dropped() {
        // OCR が「We lo」を落として「It is over.」と読んだ。読んだ絵にもう 5 字出ていて、次の字はその先に出る
        let (before, after) = (frame(1, &unread(5)), frame(2, &unread(6)));
        let mut ends = TypedEnds::default();
        assert_eq!(ends.look(&after, &[row(7, 100)], read(&before)), vec![7]);
        assert_eq!(ends.look(&frame(3, &unread(7)), &[row(7, 100)], read(&before)), vec![7], "その次の字も");
        assert_eq!(TypedEnds::default().look(&before, &[row(7, 100)], read(&before)), NONE, "増えていない");
        // はじめて読めたあとから調べるときも
        let frames: Vec<Frame> = (0..8).map(|k| frame(k, &unread(if k < 5 { 5 } else { 6 }))).collect();
        assert_eq!(dated(&frames, 40), Some(5));
        // 離れた所の数字（別の欄）が変わっても、この行の字ではない
        let far = |w: i32| [at(146, 34, 11, 14), at(215, 34, w, 14)];
        assert_eq!(TypedEnds::default().look(&frame(2, &far(11)), &[row(7, 100)], read(&frame(1, &far(4)))), NONE);
    }

    #[test]
    fn a_new_row_is_compared_with_the_picture_it_was_read_from() {
        // 読んでいるあいだに「.」が出た: 結果が届いたときには、もう次の絵は来ない
        let (before, after) = (frame(1, &[]), frame(2, &[at(145, 45, 3, 3)]));
        assert_eq!(TypedEnds::default().look(&after, &[row(7, 100)], read(&before)), vec![7]);
        assert_eq!(TypedEnds::default().look(&after, &[row(7, 100)], read(&after)), NONE);
        // 続けて読めた欠片は、前に見た絵と比べる（読んだ絵が新しくなっても、同じ字をもう一度は数えない）
        let mut ends = TypedEnds::default();
        ends.look(&before, &[row(7, 100)], read(&before));
        assert_eq!(ends.look(&after, &[row(7, 100)], read(&after)), vec![7]);
        assert_eq!(ends.look(&after, &[row(7, 100)], read(&before)), NONE);
    }

    #[test]
    fn a_blinking_cursor_counts_once() {
        let (off, on) = (frame(0, &[]), frame(1, &[at(150, 32, 10, 14)]));
        let mut ends = TypedEnds::default();
        ends.look(&off, &[row(7, 100)], None);
        assert_eq!(ends.look(&on, &[row(7, 100)], None), vec![7]);
        for _ in 0..3 {
            assert_eq!(ends.look(&off, &[row(7, 100)], None), NONE);
            assert_eq!(ends.look(&on, &[row(7, 100)], None), NONE);
        }
    }

    #[test]
    fn letters_already_on_the_screen_are_not_new() {
        // 読みが追いついて別の欠片になった。前の欠片のときに出ていた字は、もう数えない
        let (short, long) = (at(40, 32, 40, 14), at(40, 32, 100, 14));
        let mut ends = TypedEnds::default();
        ends.look(&frame(1, &[short]), &[row(7, 40)], None);
        let now = frame(2, &[long]);
        assert_eq!(ends.look(&now, &[row(8, 100)], read(&now)), NONE);
        assert_eq!(ends.look(&frame(3, &[long]), &[row(8, 100)], read(&now)), NONE);
    }

    #[test]
    fn rows_above_and_below_are_not_letters_of_this_row() {
        let mut ends = TypedEnds::default();
        ends.look(&frame(1, &[]), &[row(7, 100)], None);
        // 上の行（絵の y 8〜24）と下の行（y 54〜70）の字
        assert_eq!(ends.look(&frame(2, &[at(150, 8, 11, 16), at(150, 54, 11, 16)]), &[row(7, 100)], None), NONE);
    }

    #[test]
    fn a_ground_that_changes_is_not_letters() {
        // 地ぜんぶが毎回変わる絵と、300 画素に 1 つだけ光る粒
        for every in [1, 300] {
            let mut s = 7u32;
            let mut noisy = |id: u64| {
                let mut f = frame(id, &[]);
                for px in f.bgra.chunks_exact_mut(4) {
                    s = s.wrapping_mul(1_103_515_245).wrapping_add(12_345);
                    if (s >> 16) % every == 0 {
                        px[..3].fill(60 + (s >> 8) as u8 % 90);
                    }
                }
                f
            };
            let mut ends = TypedEnds::default();
            let found: usize = (1..60).map(|id| ends.look(&noisy(id), &[row(7, 100)], None).len()).sum();
            assert!(found <= 2, "1/{every}: {found}");
        }
    }

    #[test]
    fn a_picture_moving_behind_the_row_is_not_letters() {
        // 明るさ 30〜150 の絵が、行の後ろを 1 枚に `speed` px ずつ流れる（字は 230）
        for speed in [0.5, 2.0, 6.0] {
            let moving = |id: u64, marks: &[Rect]| {
                let mut f = frame(id, marks);
                for (i, px) in f.bgra.chunks_exact_mut(4).enumerate().filter(|(_, px)| px[0] < 200) {
                    let (x, y) = ((i % 400) as f32 + id as f32 * speed, (i / 400) as f32);
                    let wave = 36.0 * (x / 17.0 + y / 9.0).sin() + 24.0 * (x / 29.0 - y / 13.0).sin();
                    px[..3].fill((90.0 + wave) as u8);
                }
                f
            };
            let mut ends = TypedEnds::default();
            let found: usize = (0..120).map(|id| ends.look(&moving(id, &[]), &[row(7, 100)], None).len()).sum();
            // 流れる絵の上でも、字が増えれば 1 度だけ数える
            let dot = [at(145, 45, 3, 3)];
            let next: Vec<usize> = (120..130).map(|id| ends.look(&moving(id, &dot), &[row(7, 100)], None).len()).collect();
            assert_eq!((found, next[0], next.iter().sum()), (0, 1, 1usize), "{speed} px");
        }
    }

    #[test]
    fn a_letter_that_fades_in_counts_once() {
        let mut ends = TypedEnds::default();
        let found: Vec<usize> = (0..=10)
            .map(|k| {
                let mut f = frame(k, &[at(146, 34, 11, 14)]);
                for px in (34..48).flat_map(|y| (146..157).map(move |x| (y * 400 + x) * 4)) {
                    f.bgra[px..px + 3].fill(30 + 20 * k as u8);
                }
                ends.look(&f, &[row(7, 100)], None).len()
            })
            .collect();
        assert_eq!(found.iter().sum::<usize>(), 1, "{found:?}");
    }

    const MS: fn(u64) -> Duration = Duration::from_millis;

    /// `at` に撮ってすぐ届いた絵 `img` を覚える
    fn push(recent: &mut Recent, img: &Frame, at: Instant) {
        recent.push(img, at, at);
    }

    /// `every` ms おきに届いた `frames` を覚えたあとの、行の終わりに最後に字が増えた絵の番号（近い絵をまとめた分、1 つ後のことがある）
    fn dated(frames: &[Frame], every: u64) -> Option<usize> {
        let (mut recent, start) = (Recent::default(), Instant::now());
        for (k, f) in frames.iter().enumerate() {
            push(&mut recent, f, start + MS(every * k as u64));
        }
        let last = recent.last_letter(frames.last()?, row(7, 100).line, EM)?.at;
        Some(((last - start).as_millis() as u64 / every) as usize)
    }

    #[test]
    fn a_thin_letter_at_the_end_of_the_row_is_dated() {
        // 行の終わりの「l」と「i」ほどの細い線。間引いた絵にはかからない
        for letter in [at(137, 30, 2, 14), at(145, 34, 1, 10), at(154, 31, 2, 13)] {
            let frames: Vec<Frame> = (0..8).map(|k| frame(k, if k < 5 { &[] } else { std::slice::from_ref(&letter) })).collect();
            assert_eq!(Thumb::of(&frames[7]).diff(&Thumb::of(&frames[0])), 0.0);
            assert_eq!(dated(&frames, 40), Some(5), "{letter:?}");
            assert_eq!(dated(&frames[..5], 40), None, "まだ増えていない");
            // 1 秒に 60 枚届く窓では、近い絵をまとめる。覚えなかった絵で増えた字も分かる
            assert!(dated(&frames, 16).is_some_and(|k| k == 5 || k == 6), "{letter:?}");
            assert_eq!((dated(&frames[..6], 16), dated(&frames[1..6], 16)), (Some(5), Some(4)), "{letter:?}");
        }
        // 行の頭や、ずっと先・上下の変化は、行の終わりに増えた字ではない
        for other in [at(45, 30, 3, 14), at(260, 30, 3, 14), at(145, 4, 3, 14), at(145, 60, 3, 14)] {
            let frames: Vec<Frame> = (0..8).map(|k| frame(k, if k < 5 { &[] } else { std::slice::from_ref(&other) })).collect();
            assert_eq!(dated(&frames, 40), None, "{other:?}");
        }
    }

    #[test]
    fn a_ground_changing_its_brightness_is_not_a_new_letter() {
        // 地が 1 枚に 6 ずつ明るくなる（字の色は変わらない）。途中で字が 1 つ増えれば、その絵
        let drift = |k: u64, marks: &[Rect]| {
            let mut f = frame(k, marks);
            f.bgra.chunks_exact_mut(4).filter(|px| px[0] < 200).for_each(|px| px[..3].fill(30 + 6 * k as u8));
            f
        };
        let letter = [at(145, 32, 2, 14)];
        assert_eq!(dated(&(0..8).map(|k| drift(k, &[])).collect::<Vec<_>>(), 40), None);
        assert_eq!(dated(&(0..8).map(|k| drift(k, if k < 4 { &[] } else { &letter })).collect::<Vec<_>>(), 40), Some(4));
    }

    #[test]
    fn only_the_last_moments_are_kept() {
        let (mut recent, start) = (Recent::default(), Instant::now());
        for k in 0..200 {
            push(&mut recent, &frame(k, &[]), start + MS(16 * k));
        }
        assert!(recent.pics.len() <= 12, "{}", recent.pics.len());
        assert!(recent.pics[0].at <= start + MS(16 * 199) - RECENT_FOR);
        // 窓が動いた: 前の絵とは比べられない
        push(&mut recent, &Frame { origin: (120, 50), ..frame(200, &[]) }, start + MS(3200));
        assert_eq!(recent.pics.len(), 1);
    }

    #[test]
    fn a_dot_is_dated_wherever_it_falls_between_the_sampled_rows() {
        for (x, y) in (0..4).flat_map(|x| (0..4).map(move |y| (142 + x, 41 + y))) {
            let (mut recent, start) = (Recent::default(), Instant::now());
            let dot = at(x, y, 3, 3);
            for (k, ms, marks) in [(0, 0, &[][..]), (1, 50, &[]), (2, 100, &[dot]), (3, 150, &[dot])] {
                push(&mut recent, &frame(k, marks), start + MS(ms));
            }
            let seen = recent.last_letter(&frame(3, &[dot]), row(1, 100).line, EM).map(|l| l.at);
            assert_eq!(seen, Some(start + MS(100)), "({x}, {y})");
        }
    }

    #[test]
    fn a_thin_stem_is_dated_wherever_it_falls_between_the_cells() {
        // 14 px の「t」の縦の線: 太さ 1.3 px ほどで、縁はにじむ。2 つの升に分かれると、どちらの升でも薄い
        for x in 144..148 {
            let (mut recent, start) = (Recent::default(), Instant::now());
            let with = |k: u64, shown: bool| {
                let mut f = frame(k, &[]);
                for (y, (dx, v)) in (34..44).flat_map(|y| [(0, 120u8), (1, 120)].map(|c| (y, c))).filter(|_| shown) {
                    let i = ((y * 400 + x + dx) * 4) as usize;
                    f.bgra[i..i + 3].fill(v);
                }
                f
            };
            for (k, ms) in [(0, 0), (1, 50), (2, 100), (3, 150)] {
                push(&mut recent, &with(k, k >= 2), start + MS(ms));
            }
            let seen = recent.last_letter(&with(3, true), row(1, 100).line, EM).map(|l| l.at);
            assert_eq!(seen, Some(start + MS(100)), "x = {x}");
        }
    }

    /// 撮ってから届くまでの長さがまちまちの絵 `pics`（撮った時刻・届くまで・行の先の字の数）を覚えて、`now` に届いている
    /// 絵から、字が増えてから `hold` だけたつ時刻を求める（どれも ms）
    fn due_after(pics: &[(u64, u64, usize)], hold: Duration, now: u64) -> Option<u64> {
        let (mut recent, start) = (Recent::default(), Instant::now());
        let marks = [at(142, 32, 3, 14), at(154, 32, 3, 14)];
        let came = pics.iter().enumerate().filter(|(_, p)| p.0 + p.1 <= now);
        let mut last = None;
        for (k, &(taken, late, letters)) in came {
            let img = frame(k as u64, &marks[..letters]);
            recent.push(&img, start + MS(taken), start + MS(taken + late));
            last = Some(img);
        }
        let due = recent.letters_due(&last?, row(1, 100).line, EM, Some(hold), start + MS(now))?;
        Some((due - start).as_millis() as u64)
    }

    #[test]
    fn a_letter_is_dated_by_when_its_picture_was_taken() {
        // 1 字 83 ms の「No. I will」: 「I」の次に見える「w」は 166 ms あとに出る。「I」の写った絵は撮って 18 ms で届き、
        // 「w」がまだ写っていない最後の絵は 53 ms かかって届いた（実際の記録から）
        let pics = [(0, 46, 0), (66, 42, 0), (130, 40, 0), (198, 7, 0), (262, 51, 0), (327, 18, 1), (393, 57, 1), (460, 53, 1), (531, 61, 2)];
        assert_eq!(due_after(&pics, MS(160), 548), Some(327 + 160 + (548 - 460)), "「I」から 133 ms の絵までしか見ていない");
        // 次の絵が届けば「w」が写っている
        assert_eq!(due_after(&pics, MS(160), 592), Some(531 + 160 + (592 - 531)));
    }

    #[test]
    fn a_pause_is_over_as_soon_as_a_picture_shows_it() {
        // 行が出きったあと、60 ms おきの絵が続けて届く。止まってから `quiet` あとに撮った絵が届けば、もう待たない
        let pics: Vec<_> = (0..12).map(|k| (60 * k, 30, usize::from(k >= 5))).collect();
        assert_eq!(due_after(&pics, MS(120), 60 * 7 + 29), Some(300 + 120 + 29 + 60));
        assert_eq!(due_after(&pics, MS(120), 60 * 7 + 30), None, "止まってから 120 ms の絵が届いた");
    }

    /// 24 字の行のうち、`shown` の字だけが `tone` %の濃さで出ている絵
    fn letters(id: u64, shown: std::ops::Range<i32>, tone: i32) -> Frame {
        let mut f = frame(id, &[]);
        f.bgra = [30u8, 24, 20, 255].repeat((f.w * f.h) as usize);
        for (i, y) in shown.flat_map(|i| (32..46).map(move |y| (i, y))) {
            let px = ((y * f.w as i32 + 42 + i * 7) * 4) as usize;
            f.bgra[px..px + 8].chunks_exact_mut(4).for_each(|p| p[..3].fill((30 + 2 * tone) as u8));
        }
        f
    }

    /// 50 ms おきに届いた絵 `pics` の最後が届いたときに、`n` 字の行を出きったとみなせるまで、あと何 ms 待つか
    fn wait_for(pics: &[Frame], n: i32, hold: Option<Duration>) -> Option<u64> {
        let (mut recent, start) = (Recent::default(), Instant::now());
        for (k, img) in pics.iter().enumerate() {
            push(&mut recent, img, start + MS(50 * k as u64));
        }
        let now = start + MS(50 * (pics.len() as u64 - 1));
        let due = recent.letters_due(pics.last()?, at(140, 80, n * 7, 18), EM, hold, now)?;
        Some((due - now).as_millis() as u64)
    }

    #[test]
    fn a_long_row_that_came_at_once_is_not_being_typed() {
        // 250 ms に現れ、350 ms の絵まで変わっていない
        let came = |before: std::ops::Range<i32>, n: i32| -> Vec<Frame> {
            (0..8).map(|k| letters(k, if k < 5 { before.clone() } else { 0..n }, 100)).collect()
        };
        assert_eq!(wait_for(&came(0..0, 24), 24, None), None, "頭から終わりまで、同じ絵で現れた");
        assert_eq!(wait_for(&came(0..0, 24)[..7], 24, None), Some(30), "現れてから 80 ms は、ほかの文と同じに待つ");
        assert_eq!(wait_for(&came(0..23, 24), 24, None), Some(60), "頭の字は前からあった: 打ち出しかもしれない");
        assert_eq!(wait_for(&came(0..0, 6), 6, None), Some(60), "短い行は、打ち出しの始まりかもしれない");
        assert_eq!(wait_for(&came(0..0, 24), 24, Some(MS(150))), Some(50), "打ち出しと分かっている文");
        // 1 字 12 ms の打ち出し: 頭の字と終わりの字は、別の絵で出る
        let fast: Vec<Frame> = (0..8).map(|k| letters(k, 0..(k as i32 * 4).min(20), 100)).collect();
        assert_eq!(wait_for(&fast, 20, None), Some(60));
        // ふわっと出た行は、濃くなり終わってから
        let fade: Vec<Frame> = (0..8).map(|k| letters(k, 0..24, [0, 0, 0, 30, 60, 100, 100, 100][k as usize])).collect();
        assert_eq!(wait_for(&fade, 24, None), None);
        assert_eq!(wait_for(&fade[..7], 24, None), Some(30));
    }

    #[test]
    fn a_row_on_a_moving_ground_has_not_come_at_once() {
        // 行の後ろの絵が動き続けていて、頭も終わりも毎回変わる: いつ字が増えたかは分からない
        let pics: Vec<Frame> = (0..8u64)
            .map(|k| {
                let mut f = letters(k, 0..24, 100);
                let i = |x: u32, y: u32| ((y * f.w + x) * 4) as usize;
                let at: Vec<usize> = (0..f.h).flat_map(|y| (0..f.w).map(move |x| (x, y))).filter(|(x, _)| (x / 8 + k as u32) % 3 == 0).map(|(x, y)| i(x, y)).collect();
                at.into_iter().filter(|&i| f.bgra[i] == 30).collect::<Vec<_>>().into_iter().for_each(|i| f.bgra[i..i + 3].fill(120));
                f
            })
            .collect();
        assert!(wait_for(&pics, 24, None).is_some_and(|ms| ms >= 80), "{:?}", wait_for(&pics, 24, None));
    }

    #[test]
    fn a_window_that_stopped_may_still_have_a_picture_on_its_way() {
        // 変わったときだけ絵が届く窓で、字が 166 ms おきに出る。絵は、撮ってから 60 ms かかることも、すぐ届くこともある
        let pics = [(0, 60, 0), (166, 55, 0), (332, 58, 0), (498, 60, 0), (664, 5, 1), (830, 60, 2)];
        assert_eq!(due_after(&pics, MS(170), 664 + 171), Some(664 + 170 + 60), "次の字の絵は、まだ途中かもしれない");
        assert_eq!(due_after(&pics[..5], MS(170), 664 + 231), None);
    }

    #[test]
    fn a_window_just_opened_has_not_been_seen_standing_still() {
        let line = row(1, 100).line;
        let due = |recent: &Recent, hold: u64, now: Instant| recent.letters_due(&frame(0, &[]), line, EM, Some(MS(hold)), now);
        // 見はじめてすぐは、その前に字が増えていたかもしれない
        let (mut recent, start) = (Recent::default(), Instant::now());
        push(&mut recent, &frame(0, &[]), start);
        assert_eq!(due(&recent, 160, start + MS(105)), Some(start + MS(160)));
        assert_eq!(due(&recent, 160, start + MS(160)), None);
        // 長く見ている窓では、覚えている間より長く待つ文でも、止まっていれば待たない
        for k in 1..=20 {
            push(&mut recent, &frame(k, &[]), start + MS(50 * k));
        }
        assert_eq!(due(&recent, 160, start + MS(1005)), None);
        assert_eq!(due(&recent, 500, start + MS(1005)), None);
        assert_eq!(due(&recent, 500, start + MS(1080)), None, "次の絵が遅れている");
    }

    #[test]
    fn a_late_picture_is_not_stillness() {
        let after = |gaps: &[u64], wait: u64| {
            let (mut recent, mut t) = (Recent::default(), Instant::now());
            push(&mut recent, &frame(0, &[]), t);
            for (k, gap) in gaps.iter().enumerate() {
                t += MS(*gap);
                push(&mut recent, &frame(k as u64 + 1, &[]), t);
            }
            recent.seen(t + MS(wait)) == t
        };
        // 60 ms おきに届いていた窓で 90 ms 来なければ、遅れているだけ。200 ms 来なければ、窓が止まった
        assert!(after(&[60, 60, 65, 60], 90));
        assert!(!after(&[60, 60, 65, 60], 200));
        assert!(after(&[16, 16, 17, 16, 16], 60));
        assert!(!after(&[16, 16, 17, 16, 16], 90));
        // 語の間で 1 度だけ空いても、続けて届いている
        assert!(after(&[60, 120, 60, 60], 90));
        // カーソルの点滅のように、ときどき変わるだけの窓や、切り替わったばかりの窓は、来なければ止まっている
        assert!(!after(&[530, 530, 530, 530], 90));
        assert!(!after(&[16, 16], 30));
        assert!(!after(&[16, 3000, 900, 16], 30));
    }

    #[test]
    fn rows_at_the_edge_of_the_picture_are_cut_to_it() {
        let mut ends = TypedEnds::default();
        let edge = [(1, at(460, 110, 36, 18)), (2, at(900, 900, 50, 20)), (3, at(140, 70, 0, 0))]
            .map(|(piece, line)| TypedRow { piece, line, em: EM });
        let word = at(364, 62, 24, 12);
        ends.look(&frame(1, &[word]), &edge, None);
        assert_eq!(ends.look(&frame(2, &[word, at(397, 75, 3, 3)]), &edge, None), vec![1]);
    }
}
