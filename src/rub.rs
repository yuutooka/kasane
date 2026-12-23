//! なぞった所だけ訳す（設定 `rub`。試作）。
//!
//! ボタンを押さずに、字の上を左右に 2 往復ほどなぞると、触れた行を含む段落だけを訳す。訳は字に付いて動き、もう一度
//! なぞるか、字が画面から消えると消える。範囲は覚えない。
//!
//! - `Strokes`: マウスの動きから「なぞった」を見分ける（メインのスレッド。`WM_INPUT` のたびに今の位置を渡す）
//! - `Picks`: 窓ごとの、選んだ段落（読み取りのスレッド）。読んだ段落のうち、選んだ物だけを先へ通す

use std::time::{Duration, Instant};

use crate::geom::Rect;

/// なぞりとみなす往復の、片道の数（右・左・右・左 で 4）
const LEGS: usize = 4;
/// 片道の長さの下限（96 dpi の px）
const LEG: f32 = 36.0;
/// 片道 `LEGS` 回にかけてよい時間（ms）
const WITHIN: u32 = 1200;
/// 上下のぶれの上限: この px（96 dpi）か、横の幅の半分の、大きい方
const SWAY: f32 = 48.0;
/// 動きがこれだけ途切れたら、別の動きとみなす（ms）
const PAUSE: u32 = 250;

/// マウスの動きから、なぞりを見分ける。
#[derive(Default)]
pub struct Strokes {
    points: Vec<(i32, i32, u32)>,
    /// 片道の始まり（`points` の中の時刻）
    legs: Vec<u32>,
    /// いまの向き（まだ決まらなければ 0）と、その向きでいちばん先の点（x, 時刻）
    dir: i32,
    tip: (i32, u32),
    /// 知らせたあと、動きが途切れるまで数えない（長くなぞり続けたときに、付けて外すのを繰り返さない）
    done: bool,
}

impl Strokes {
    /// 数え直す（ボタンを押した・ホイールを回した）
    pub fn reset(&mut self) {
        *self = Self { done: self.done, ..Self::default() };
    }

    /// ポインターが `(x, y)`（画面の物理 px）へ動いた。`t` は時刻（ms。一回りしてよい）、`scale` は 96 dpi からの倍率。
    /// なぞったと分かったら、なぞった点を返す。
    pub fn moved(&mut self, x: i32, y: i32, t: u32, scale: f32) -> Option<Vec<(i32, i32)>> {
        if self.points.last().is_none_or(|p| t.wrapping_sub(p.2) > PAUSE) {
            *self = Self { points: vec![(x, y, t)], tip: (x, t), ..Self::default() };
            return None;
        }
        if self.done {
            // 途切れたかを見るだけ
            self.points = vec![(x, y, t)];
            return None;
        }
        self.points.retain(|p| t.wrapping_sub(p.2) <= WITHIN);
        self.points.push((x, y, t));
        let leg = (LEG * scale) as i32;
        if self.dir == 0 {
            // 向きが決まるまでは、動き始めの点から測る
            let from = self.points[0];
            if (x - from.0).abs() >= leg {
                self.dir = (x - from.0).signum();
                self.legs = vec![from.2];
                self.tip = (x, t);
            }
            return None;
        }
        if (x - self.tip.0) * self.dir >= 0 {
            self.tip = (x, t);
            return None;
        }
        if (self.tip.0 - x) * self.dir < leg {
            return None;
        }
        // 折り返した
        self.legs.push(self.tip.1);
        self.dir = -self.dir;
        self.tip = (x, t);
        let start = *self.legs.len().checked_sub(LEGS).and_then(|k| self.legs.get(k))?;
        if t.wrapping_sub(start) > WITHIN {
            return None;
        }
        let rubbed: Vec<(i32, i32)> =
            self.points.iter().filter(|p| t.wrapping_sub(p.2) <= t.wrapping_sub(start)).map(|p| (p.0, p.1)).collect();
        let span = |v: &mut dyn Iterator<Item = i32>| {
            let (lo, hi) = v.fold((i32::MAX, i32::MIN), |(lo, hi), k| (lo.min(k), hi.max(k)));
            hi - lo
        };
        let (w, h) = (span(&mut rubbed.iter().map(|p| p.0)), span(&mut rubbed.iter().map(|p| p.1)));
        if h > ((SWAY * scale) as i32).max(w / 2) {
            return None;
        }
        self.done = true;
        Some(rubbed)
    }
}

/// 読んだ段落（行の箱は、なぞった点と同じ座標）
pub struct Seen<'a> {
    pub text: &'a str,
    pub lines: &'a [Rect],
}

/// なぞりを、まだ読めていない窓で待つ上限（重ね始めた直後は、モデルを開くのに数秒かかる）
const WAIT_READ: Duration = Duration::from_secs(10);
/// 読めているのに、なぞった所に字が見つからないときに待つ上限（出たばかりの字は、次の読みで見つかる）
const WAIT_TEXT: Duration = Duration::from_secs(2);
/// 選んだ段落が見つからず、訳も出ていないまま、これだけたったら終わる
const LOST: Duration = Duration::from_secs(3);
/// なぞった点のうち、これだけが載っている段落を選ぶ（隣の行に少しはみ出しても、隣は選ばない）
const SHARE: f32 = 0.25;

struct Pick {
    text: String,
    at: Rect,
    /// 上に出している訳の番号（訳は字に付いて動くので、次の読みまでに字がどこへ動いたかが分かる）
    shown: Option<u64>,
    seen: Instant,
}

/// 窓ごとの、選んだ段落。座標は窓の枠から（窓が動いても変わらない）。
#[derive(Default)]
pub struct Picks {
    picks: Vec<Pick>,
    waiting: Vec<(Vec<(i32, i32)>, Instant)>,
}

impl Picks {
    /// `points` をなぞった。どの段落かは、次の `keep` で決まる。
    pub fn rub(&mut self, points: Vec<(i32, i32)>, now: Instant) {
        self.waiting.push((points, now));
    }

    /// 選んだ段落と、まだどの段落か決まっていないなぞりの数。0 なら、この窓を見続ける理由が無い。
    pub fn count(&self) -> usize {
        self.picks.len() + self.waiting.len()
    }

    /// 読んだ段落 `seen` のうち、選んだ物（同じ並びの真偽）を返す。
    /// `shown` は出している訳の、番号と元の字の箱。`ready` は、いまの画面を読めているか。
    pub fn keep(&mut self, seen: &[Seen], shown: &[(u64, Rect)], ready: bool, now: Instant) -> Vec<bool> {
        let mut kept = vec![false; seen.len()];
        // 前に選んだ段落を、いまの読みの中から探す（同じ字がいくつもあれば、いちばん近い物）
        for p in &mut self.picks {
            if let Some((_, r)) = shown.iter().find(|(id, _)| Some(*id) == p.shown) {
                p.at = *r;
            }
            let near = (0..seen.len()).filter(|&i| !kept[i] && same_text(&p.text, seen[i].text)).min_by_key(|&i| {
                let r = hull(seen[i].lines);
                (r.x - p.at.x).abs() + (r.y - p.at.y).abs()
            });
            if let Some(i) = near {
                kept[i] = true;
                (p.at, p.seen) = (hull(seen[i].lines), now);
            }
            p.shown = shown.iter().find(|(_, r)| mostly_on(*r, p.at)).map(|(id, _)| *id);
            if p.shown.is_some() {
                p.seen = now;
            }
        }
        self.picks.retain(|p| now.duration_since(p.seen) < LOST);
        for (points, at) in std::mem::take(&mut self.waiting) {
            let on: Vec<usize> = touched(&points, seen);
            if on.is_empty() {
                if now.duration_since(at) < if ready { WAIT_TEXT } else { WAIT_READ } {
                    self.waiting.push((points, at));
                }
                continue;
            }
            let take_away = on.iter().all(|&i| kept[i]);
            for i in on {
                let r = hull(seen[i].lines);
                if take_away {
                    kept[i] = false;
                    self.picks.retain(|p| p.at != r);
                } else if !kept[i] {
                    kept[i] = true;
                    self.picks.push(Pick { text: seen[i].text.to_string(), at: r, shown: None, seen: now });
                }
            }
        }
        kept
    }

    /// 選んだ段落の上か（ここにない訳は片付ける: 外したときに、まだ描いている途中だった訳も残さない）
    pub fn on(&self, r: Rect) -> bool {
        self.picks.iter().any(|p| mostly_on(r, p.at))
    }
}

/// なぞった点が載っている段落。行の高さの半分までのはみ出しは、載っているとみなす。
fn touched(points: &[(i32, i32)], seen: &[Seen]) -> Vec<usize> {
    let mut hits = vec![0usize; seen.len()];
    for &(x, y) in points {
        // いちばん近い行の段落だけに数える
        let near = |r: &Rect| {
            let off = (r.y - y).max(y - (r.y + r.h)).max(0);
            (x >= r.x - r.h && x < r.x + r.w + r.h && off <= r.h / 2).then_some(off)
        };
        let best = (0..seen.len()).filter_map(|i| Some((seen[i].lines.iter().filter_map(near).min()?, i))).min();
        if let Some((_, i)) = best {
            hits[i] += 1;
        }
    }
    let need = ((points.len() as f32 * SHARE).ceil() as usize).max(1);
    (0..seen.len()).filter(|&i| hits[i] >= need).collect()
}

fn hull(lines: &[Rect]) -> Rect {
    let x = lines.iter().map(|r| r.x).min().unwrap_or(0);
    let y = lines.iter().map(|r| r.y).min().unwrap_or(0);
    let r = lines.iter().map(|r| r.x + r.w).max().unwrap_or(0);
    let b = lines.iter().map(|r| r.y + r.h).max().unwrap_or(0);
    Rect { x, y, w: r - x, h: b - y }
}

/// 2 つの箱が、小さい方の半分以上重なっているか
pub fn mostly_on(a: Rect, b: Rect) -> bool {
    let w = (a.x + a.w).min(b.x + b.w) - a.x.max(b.x);
    let h = (a.y + a.h).min(b.y + b.h) - a.y.max(b.y);
    let area = |r: Rect| i64::from(r.w) * i64::from(r.h);
    w > 0 && h > 0 && 2 * i64::from(w) * i64::from(h) >= area(a).min(area(b))
}

/// 読みのゆれを越えて、同じ段落か（隣り合う 2 字の組が 6 割以上同じ）
fn same_text(a: &str, b: &str) -> bool {
    if a == b {
        return true;
    }
    let pairs = |s: &str| {
        let c: Vec<char> = s.chars().filter(|c| c.is_alphanumeric()).flat_map(char::to_lowercase).collect();
        let mut v: Vec<(char, char)> = c.windows(2).map(|w| (w[0], w[1])).collect();
        v.sort_unstable();
        v
    };
    let (x, y) = (pairs(a), pairs(b));
    let (mut i, mut j, mut same) = (0, 0, 0);
    while i < x.len() && j < y.len() {
        match x[i].cmp(&y[j]) {
            std::cmp::Ordering::Less => i += 1,
            std::cmp::Ordering::Greater => j += 1,
            std::cmp::Ordering::Equal => (i, j, same) = (i + 1, j + 1, same + 1),
        }
    }
    10 * 2 * same >= 6 * (x.len() + y.len()) && same > 0
}

#[cfg(test)]
mod tests {
    use super::*;

    /// `xs` の点を順に、`step` ms おき・`speed` px ずつで結ぶ動き。y は `sway` px の中で弧を描く
    fn draw(s: &mut Strokes, xs: &[i32], sway: i32, speed: i32, t0: u32) -> Vec<Vec<(i32, i32)>> {
        let (mut t, mut x, mut out) = (t0, xs[0], Vec::new());
        for (k, &to) in xs.iter().enumerate() {
            while x != to {
                x += (to - x).clamp(-speed, speed);
                t = t.wrapping_add(8);
                let y = 200 + if k % 2 == 0 { sway } else { 0 };
                out.extend(s.moved(x, y, t, 1.0));
            }
        }
        out
    }

    #[test]
    fn rubbing_back_and_forth_is_noticed_once() {
        let mut s = Strokes::default();
        // 長くなぞっても 1 回だけ
        let got = draw(&mut s, &[100, 220, 110, 230, 100, 220, 110, 225, 100], 8, 10, 1000);
        assert_eq!(got.len(), 1);
        assert!(got[0].iter().all(|p| (100..=230).contains(&p.0)), "{:?}", got[0]);
        assert!(got[0].len() >= 8);
        // 一息おけば、また数える
        assert_eq!(draw(&mut s, &[100, 220, 110, 230, 100], 8, 10, 9000).len(), 1);
    }

    #[test]
    fn ordinary_movement_is_not_rubbing() {
        let n = |xs: &[i32], sway, speed| draw(&mut Strokes::default(), xs, sway, speed, 1000).len();
        assert_eq!(n(&[0, 900], 4, 20), 0, "横切っただけ");
        assert_eq!(n(&[0, 300, 200], 4, 20), 0, "行き過ぎて戻った");
        assert_eq!(n(&[100, 110, 98, 112, 97, 110, 99, 111], 4, 3), 0, "手の震え");
        assert_eq!(n(&[100, 220, 110, 230, 100, 220], 4, 1), 0, "読みながらゆっくり動かした");
        assert_eq!(n(&[100, 300, 100, 300, 100, 300], 260, 20), 0, "上下にも大きく振った");
    }

    #[test]
    fn a_pause_starts_over() {
        let mut s = Strokes::default();
        assert_eq!(draw(&mut s, &[100, 220, 110], 4, 10, 1000).len(), 0);
        assert_eq!(draw(&mut s, &[110, 230, 100], 4, 10, 2000).len(), 0);
    }

    #[test]
    fn a_button_starts_over() {
        let mut s = Strokes::default();
        draw(&mut s, &[100, 220, 110, 210], 4, 10, 1000);
        s.reset();
        assert_eq!(draw(&mut s, &[210, 110], 4, 10, 1400).len(), 0);
    }

    #[test]
    fn a_wrapped_clock_still_counts() {
        assert_eq!(draw(&mut Strokes::default(), &[100, 220, 110, 230, 100], 4, 10, u32::MAX - 200).len(), 1);
    }

    fn line(x: i32, y: i32, w: i32) -> Rect {
        Rect { x, y, w, h: 20 }
    }

    /// 2 行の段落・その下の段落・離れた同じ字のボタン 2 つ
    fn page() -> Vec<(&'static str, Vec<Rect>)> {
        vec![
            ("The quick brown fox jumps over the lazy dog again", vec![line(50, 100, 400), line(50, 124, 300)]),
            ("Another paragraph that nobody asked about", vec![line(50, 180, 400)]),
            ("Open", vec![line(50, 300, 60)]),
            ("Open", vec![line(50, 340, 60)]),
        ]
    }

    fn keep(p: &mut Picks, page: &[(&str, Vec<Rect>)], shown: &[(u64, Rect)], now: Instant) -> Vec<bool> {
        let seen: Vec<Seen> = page.iter().map(|(t, l)| Seen { text: t, lines: l }).collect();
        p.keep(&seen, shown, true, now)
    }

    fn rub(x0: i32, x1: i32, y: i32) -> Vec<(i32, i32)> {
        (0..40).map(|i| (x0 + (x1 - x0) * i / 39, y + (i % 7) - 3)).collect()
    }

    #[test]
    fn only_the_rubbed_paragraph_goes_on() {
        let (mut p, t) = (Picks::default(), Instant::now());
        assert_eq!(keep(&mut p, &page(), &[], t), [false; 4]);
        p.rub(rub(80, 200, 134), t);
        assert_eq!(keep(&mut p, &page(), &[], t), [true, false, false, false]);
        // 次の読みでも続く。別の所をなぞると足される
        p.rub(rub(40, 120, 350), t);
        assert_eq!(keep(&mut p, &page(), &[], t), [true, false, false, true]);
        assert_eq!(p.count(), 2);
    }

    #[test]
    fn rubbing_again_takes_it_away() {
        let (mut p, t) = (Picks::default(), Instant::now());
        p.rub(rub(80, 200, 110), t);
        keep(&mut p, &page(), &[], t);
        p.rub(rub(80, 200, 134), t);
        assert!(p.on(line(50, 100, 380)) && !p.on(line(50, 180, 400)));
        assert_eq!(keep(&mut p, &page(), &[], t), [false; 4]);
        assert!(!p.on(line(50, 100, 380)));
        assert_eq!(p.count(), 0);
    }

    #[test]
    fn a_pick_follows_its_text_and_ends_when_the_text_is_gone() {
        let (mut p, t) = (Picks::default(), Instant::now());
        p.rub(rub(40, 120, 310), t);
        keep(&mut p, &page(), &[], t);
        keep(&mut p, &page(), &[(7, line(50, 300, 60))], t);
        // 30 px 上へ送られ、読みが少し変わった。もう 1 つの同じ字のボタンには移らない
        let moved = vec![("0pen", vec![line(50, 270, 60)]), ("Open", vec![line(50, 310, 60)])];
        assert_eq!(keep(&mut p, &moved, &[(7, line(50, 270, 60))], t), [true, false]);
        // 一度の読み落としでは終わらない。訳が出ている間も終わらない
        let s = Duration::from_secs(1);
        assert_eq!(keep(&mut p, &[], &[], t + s).len(), 0);
        assert_eq!(p.count(), 1);
        keep(&mut p, &[], &[(7, line(50, 270, 60))], t + s * 10);
        assert_eq!(p.count(), 1);
        keep(&mut p, &[], &[], t + s * 20);
        assert_eq!(p.count(), 0);
    }

    #[test]
    fn a_stroke_waits_for_the_first_reading_but_not_forever() {
        let (mut p, t) = (Picks::default(), Instant::now());
        p.rub(rub(80, 200, 110), t);
        assert!(p.keep(&[], &[], false, t + Duration::from_secs(3)).is_empty());
        assert_eq!(p.count(), 1, "まだ読めていないので待つ");
        assert_eq!(keep(&mut p, &page(), &[], t + Duration::from_secs(4)), [true, false, false, false]);
        // 字の無い所
        p.rub(rub(600, 700, 500), t);
        keep(&mut p, &page(), &[], t + Duration::from_secs(5));
        assert_eq!(p.count(), 1);
    }
}
