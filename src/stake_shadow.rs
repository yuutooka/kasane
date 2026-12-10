//! 杭を本体の見張りに影で入れる（段 1。docs/design-stakes-2026-11-15.md §9、docs/stakes-stage-1-2026-11-21.md）。
//!
//! ふるまいは変えない: 訳の隠す・ずらす・読む・描くは今の作りのまま。杭は出している訳の行に打ち、毎フレーム、取り込みの
//! 変わった所（WGC の DirtyRegions）に重なる杭だけを確かめ、判定と「今の作りが同じ訳にしたこと」と「その後 3 秒に起きた
//! こと」を記録に残す（設定 `stake_shadow`）。
//!
//! 読み取りのスレッド（見張り）は、渡す物を作るだけ（`Feeder`: 絵の `Arc`・出している訳の箱と文の指紋・今の作りがした
//! こと・訳の移り変わり）。杭を確かめて記録を作るのは、優先度を 1 段下げた専用のスレッド（待ち行列は 1 枠。詰まったら古い
//! 包みを捨て、捨てた数を記録する）。読み取りのスレッドで動かしていたときは、描く頼みが遅れる側に出た（段 1 の文書 §3.1）。
//!
//! 記録: `%KASANE_HOME%\stakes\<アプリ>\<始めた時刻>.jsonl`（KASANE_STAKE_LOG で置き場を変えられる）（1 行 1 件、`k` が種類）。**文と画面の絵は残さない**: 同じ文
//! かは文の指紋（`trace::fingerprint`）、替わり方は字数と編集距離だけ。上限 512 MB（古い物から消す）。チャットのアプリ・
//! `learn_exclude` のアプリ・プライベートの間は書かない（そのときは杭も確かめない）。書き出しは別のスレッド。
//!
//! 種類（`k`）:
//! - `plant`・`drop`: 杭の世代（`gen`）の始まりと終わり（打ち切った理由）
//! - `obs`: 杭の観測（狭い・広げた観測とその費用、使い回したか、判定・節の印・隠す／読む、特徴、今の作りがした事）。
//!   何か起きたコマと、杭ごとに 5 秒に 1 回（何も起きていないコマの見本）
//! - `sys`: 今の作りが訳にしたこと（ずらした・隠した・戻した・待った）
//! - `map`: 出している訳が現れた・消えた・文が替わった・置き換わった（同じ所に別の文）・動いた
//! - `out`: 杭の隠す・読む・見本と、今の作りの隠す・待つの 3 秒後（同じ所・別の所で見つかった・別の文・消えた・隠したまま）
//! - `wgc`: ときどき、杭の四角のバイトを前のコマと比べ、WGC と見張りの升が知らせたか
//! - `sum`: 1 秒ごとの数（杭・確かめた・使い回した・費用）
//! - `scroll`・`wheel`・`read`: 流れると見た杭のずれ（入れ物ごと）、ホイールの段、窓全体の読みを頼んだ間（記録だけ）
use std::collections::{HashMap, VecDeque};
use std::io::Write;
use std::path::PathBuf;
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::{Arc, Condvar, Mutex};
use std::time::{Duration, Instant};

use crate::geom::Rect;
use crate::stake::{self, Bgra, Judge, Motion, Reading, SearchPrediction, Stake, Track, Verdict};

/// 変わった所に重ならなくても、この間（コマ）に 1 回は確かめ直す（杭ごとにずらす）
const REFRESH: u64 = 60;
/// 杭の数の上限と、訳 1 つあたりの行の上限（超えた分は打たない: `drop` に "cap"）
const MAX_STAKES: usize = 96;
const MAX_LINES: usize = 12;
/// 何も起きていない杭の観測を記録する間と、ふつうの出来事を記録する間の下限（杭ごと）
const SAMPLE_EVERY: Duration = Duration::from_secs(5);
const EVENT_GAP: Duration = Duration::from_millis(100);
/// その後を見る長さ
const AFTER: Duration = Duration::from_secs(3);
/// WGC の変わった所を、バイトの比べと突き合わせる間（コマ）
const AUDIT_EVERY: u64 = 15;
/// 1 フレームの持ち時間（µs。このコマの影の仕事を始めてからの時間。設計 §6.4: 杭と空き地の見張りで 2 ms）。超えたら
/// 判定の続きを数えていない杭は次のフレームへ回し、広げる探しもしない。`HARD_US` を超えたら先に見る杭のほかは全部回す。
/// `BUDGET_US` は段 1 の線（1 コマ 1 ms）から、確かめのあとの仕事（記録の行・その後を見る・数）のぶんを引いた物
const BUDGET_US: f32 = 800.0;
const HARD_US: f32 = 1800.0;
/// 打ち直す杭の番号の印（出ていく杭は打ち直さない）
const LEAVE: usize = 1 << 40;
/// 入れ物ごとに「先に見る杭」の数（持ち時間にかかわらず広く探して、入れ物のずれを先に決める）
const PROBES: usize = 2;
/// 費用の数を判定の記録（trace）に出す間
const COST_EVERY: Duration = Duration::from_secs(15);
/// 記録の上限
const CAP_BYTES: u64 = 512 << 20;

/// 出している訳 1 つ（座標は取り込んだ絵の px）。文は持たず、指紋と字数だけ。
#[derive(Clone)]
pub struct Shown {
    pub id: u64,
    pub hash: u64,
    pub chars: usize,
    pub rect: Rect,
    pub paused: bool,
    pub container: u64,
    /// 行ごとの矩形（取り込んだ絵の px）
    pub lines: Vec<Rect>,
}

/// 読み取りのスレッドから渡す、出している訳 1 つ（文はここで指紋にして、影のスレッドへは持ち出さない）。
pub struct ShownText<'a> {
    pub id: u64,
    pub text: &'a str,
    pub rect: Rect,
    pub paused: bool,
    pub container: u64,
    pub lines: Vec<Rect>,
}

/// 出している訳の移り変わり（読み取りのスレッドで、文を比べて作る。文は残さない）。
#[derive(Clone)]
enum MapEvent {
    Appear {
        p: u64,
        hash: u64,
        rect: Rect,
        chars: usize,
        lines: usize,
    },
    Replace {
        p: u64,
        old: u64,
        hash: u64,
        rect: Rect,
        chars: usize,
        same: bool,
        edit: usize,
        part: bool,
        old_chars: usize,
        after_ms: u64,
    },
    Text {
        p: u64,
        hash: u64,
        rect: Rect,
        edit: usize,
        part: bool,
        old_chars: usize,
        chars: usize,
    },
    Move {
        p: u64,
        dx: i32,
        dy: i32,
    },
    Gone {
        p: u64,
    },
}

impl MapEvent {
    fn row(&self, ms: u64, f: u64) -> serde_json::Value {
        let h = |v: u64| format!("{v:016x}");
        match *self {
            MapEvent::Appear { p, hash, rect, chars, lines } => serde_json::json!({
                "k": "map", "ms": ms, "f": f, "e": "appear", "p": p, "hash": h(hash), "rect": rect_json(rect), "chars": chars,
                "lines": lines,
            }),
            MapEvent::Replace { p, old, hash, rect, chars, same, edit, part, old_chars, after_ms } => {
                serde_json::json!({
                    "k": "map", "ms": ms, "f": f, "e": "replace", "p": p, "hash": h(hash), "rect": rect_json(rect), "chars": chars,
                    "old": old, "same_text": same, "edit": edit, "part": part, "old_chars": old_chars, "after_ms": after_ms,
                })
            }
            MapEvent::Text { p, hash, rect, edit, part, old_chars, chars } => serde_json::json!({
                "k": "map", "ms": ms, "f": f, "e": "text", "p": p, "hash": h(hash), "rect": rect_json(rect), "edit": edit,
                "part": part, "old_chars": old_chars, "chars": chars,
            }),
            MapEvent::Move { p, dx, dy } => {
                serde_json::json!({"k": "map", "ms": ms, "f": f, "e": "move", "p": p, "dx": dx, "dy": dy})
            }
            MapEvent::Gone { p } => serde_json::json!({"k": "map", "ms": ms, "f": f, "e": "gone", "p": p}),
        }
    }
}

/// 今の作りが、このフレームで訳にしたこと。
#[derive(Clone, Copy, Debug, PartialEq)]
pub enum SysAct {
    Moved(i32, i32),
    Paused,
    Resumed,
    Held,
}

impl SysAct {
    fn name(self) -> &'static str {
        match self {
            SysAct::Moved(..) => "moved",
            SysAct::Paused => "paused",
            SysAct::Resumed => "resumed",
            SysAct::Held => "held",
        }
    }
}

/// 1 フレームぶんの包み（読み取りのスレッドで作り、影のスレッドへ渡す）。
struct Job {
    img: Arc<crate::wgc::Frame>,
    /// `dirty` がどのコマからの変わりか（ふつうは 1 つ前のコマ。捨てた包みを足したときは、その前）
    base: u64,
    dirty: Option<Vec<Rect>>,
    shown: Vec<Shown>,
    acts: Vec<(u64, SysAct)>,
    map: Vec<(u64, u64, MapEvent)>,
    /// 見張りの升（しきいあり）: 変わった升・列・行・左上（画面の座標）・升の大きさ
    calm: Option<(Vec<bool>, usize, usize, (i32, i32), i32)>,
    app: String,
    /// 訳している窓（ホイールの段を、この窓が前のときだけ記録する）
    target: isize,
    /// 窓全体の読みを頼んだ（時刻 ms・前の頼みからの間・早めの読みか・落ち着いていたか）
    reads: Vec<(u64, Option<u64>, bool, bool)>,
    at: Instant,
    ms: u64,
    /// この包みの前に、詰まって捨てた包みの数
    dropped: u64,
    /// 包みを作った時のマウスのカーソル（画面の座標）。記録には「杭の入れ物の上にあったか」だけを残す
    cursor: Option<(i32, i32)>,
}

impl Job {
    /// 詰まって前の包みを捨てるとき、出来事は新しい包みに足す。変わった所は、続きのコマなら合わせる
    fn absorb(&mut self, old: Job) {
        if self.base == old.img.id {
            self.base = old.base;
            self.dirty = match (old.dirty, self.dirty.take()) {
                (Some(mut a), Some(b)) => {
                    a.extend(b);
                    Some(a)
                }
                _ => None,
            };
        }
        let mut acts = old.acts;
        acts.append(&mut self.acts);
        self.acts = acts;
        let mut map = old.map;
        map.append(&mut self.map);
        self.map = map;
        let mut reads = old.reads;
        reads.append(&mut self.reads);
        self.reads = reads;
        self.dropped += old.dropped + 1;
    }
}

/// 杭 1 本（世代つき）。
struct Live {
    gen: u64,
    placement: u64,
    line: usize,
    hash: u64,
    container: u64,
    stake: Stake,
    track: Track,
    search: SearchPrediction,
    judge: Judge,
    /// 狭い幅で決まった観測（読んだ四角が変わっていなければ使い回す）
    cache: Option<Cache>,
    /// ±48 px まで広げても形が合わなかった（読み直すか形が合うまで広げ直さない）
    wide_miss: bool,
    /// 続けて確かめなかったコマ
    since_check: u32,
    last_log: Option<Instant>,
    last_v: Option<Verdict>,
    last_pos: (f32, f32),
    /// 打ったときの通しのずれ（横は入れ物の、縦は杭の下の帯の。打ったコマの終わりに決める）。杭のずれ + これ =
    /// 通しのずれ
    base: Option<(f32, f32)>,
    last_motion: Motion,
    /// WGC が知らせなかった変わりを、確かめ直しの前に見つけたコマ（拾うまでのコマを数える）
    missed_at: Option<u64>,
}

/// 狭い幅で決まった観測と、そのとき実際に見た所（ずらし）・読んだ四角・その四角のバイトの指紋。
struct Cache {
    at: (i32, i32),
    reading: Reading,
    rect: (usize, usize, usize, usize),
    sig: u64,
    /// 四角の 1/3 と 2/3 の高さの 2 行だけの指紋（違えば、全部の指紋を取らずに違うと分かる）
    quick: u64,
}

/// 四角の 1/3 と 2/3 の高さの 2 行だけの指紋。
fn quick(img: &Bgra, r: (usize, usize, usize, usize)) -> u64 {
    let (x0, y0, x1, y1) = r;
    let h = y1 - y0;
    let (a, b) = (y0 + h / 3, y0 + 2 * h / 3);
    sig(img, (x0, a, x1, a + 1)) ^ sig(img, (x0, b, x1, b + 1)).rotate_left(1)
}

/// 四角のバイトが覚えと同じか（先に 2 行だけ比べる）。
fn same_bytes(img: &Bgra, r: (usize, usize, usize, usize), c: &Cache) -> bool {
    quick(img, r) == c.quick && sig(img, r) == c.sig
}

/// 絵の四角 [x0, x1) x [y0, y1) のバイトの指紋（64 ビット）。同じなら、その四角だけを読む確かめの答えは同じ。
fn sig(img: &Bgra, r: (usize, usize, usize, usize)) -> u64 {
    const K: u64 = 0x517c_c1b7_2722_0a95;
    let (x0, y0, x1, y1) = r;
    let word = |c: &[u8]| u64::from_le_bytes([c[0], c[1], c[2], c[3], c[4], c[5], c[6], c[7]]);
    // 4 本の筋で混ぜる（掛け算の待ちを重ねる）
    let mut h = [0x9e37_79b9_7f4a_7c15 ^ ((x1 - x0) as u64) << 32 ^ (y1 - y0) as u64, 1, 2, 3];
    for y in y0..y1 {
        let row = &img.px[(y * img.w + x0) * 4..(y * img.w + x1) * 4];
        let mut quads = row.chunks_exact(32);
        for c in &mut quads {
            for (i, h) in h.iter_mut().enumerate() {
                *h = (h.rotate_left(5) ^ word(&c[i * 8..])).wrapping_mul(K);
            }
        }
        for &b in quads.remainder() {
            h[0] = (h[0].rotate_left(5) ^ b as u64).wrapping_mul(K);
        }
    }
    h.iter().fold(0u64, |a, &v| (a.rotate_left(17) ^ v).wrapping_mul(K))
}

/// 確かめが読む四角（拡大縮小を探したときだけ余白まで）。
fn read_rect(img: &Bgra, stake: &Stake, at: (i32, i32), scaled: bool) -> (usize, usize, usize, usize) {
    if scaled {
        stake.reads(4, at, img.w, img.h)
    } else {
        stake.window(4, at, img.w, img.h)
    }
}

/// 確かめの答えを使い回すための覚え。
fn cache_of(img: &Bgra, stake: &Stake, at: (i32, i32), reading: Reading) -> Cache {
    let rect = read_rect(img, stake, at, reading.scale_searched);
    Cache { at, sig: sig(img, rect), quick: quick(img, rect), rect, reading }
}

/// 前に狭く確かめた所から (dx, dy) 動いた所で、読む四角のバイトが前とそっくり同じなら、答えは前の答えをそのまま
/// (dx, dy) ずらした物（確かめは窓の中の画素と杭だけで決まり、見込みのずれは足すだけ）。四角が絵の縁で切られ方が
/// 変わるときは使わない。
fn shifted(img: &Bgra, stake: &Stake, c: &Cache, to: (i32, i32)) -> Option<Cache> {
    let d = (to.0 - c.at.0, to.1 - c.at.1);
    let r = read_rect(img, stake, to, c.reading.scale_searched);
    let moved = |v: usize, by: i32| (v as i32 + by).max(0) as usize;
    let want = (moved(c.rect.0, d.0), moved(c.rect.1, d.1), moved(c.rect.2, d.0), moved(c.rect.3, d.1));
    if r != want || (c.rect.0 as i32 + d.0) < 0 || (c.rect.1 as i32 + d.1) < 0 || !same_bytes(img, r, c) {
        return None;
    }
    let mut x = c.reading.clone();
    let (fx, fy) = (d.0 as f32, d.1 as f32);
    x.dx += fx;
    x.dy += fy;
    x.tx += fx;
    x.ty += fy;
    for g in &mut x.segs {
        g.0 += fx;
        g.1 += fy;
    }
    Some(Cache { at: to, reading: x, rect: r, sig: c.sig, quick: c.quick })
}

/// 入れ物の粗い動きの地図: 縦の帯と、帯ごとの通しの縦のずれ・前のコマの流れ・このコマの流れの一致（変わった所が
/// 重ならなかったコマは 1、字の無い帯は 0）。
struct Map {
    strips: stake::Strips,
    d: Vec<f32>,
    last: Vec<i32>,
    score: Vec<f32>,
    /// このコマの前に取った帯と、そのときの通しのずれ・前の流れの近く（±2 px）で決まらなかった帯（杭が見失ったときに、
    /// その杭の下の帯だけ広く探す。広く探すのは重いので、揺れる画面で毎コマ探さないように）
    prev: Option<stake::Strips>,
    d0: Vec<f32>,
    pending: Vec<bool>,
    /// このコマで帯を取り直した（地図が今のコマの物）。取り直すのは、杭が見失ったとき・杭を打ったコマ・入れ物が
    /// 広がったときだけ（揺れる画面で、杭が見込みの所で見つかっている間は取らない）。前に取ったコマとの間の流れを足す
    fresh: bool,
    /// 帯を取ったコマ（影のコマの番号）・帯ごとの 1 コマあたりの流れ（前に取ったときとの間で）・流れている（どれかの帯が
    /// 1 コマ 2 px より速い。流れている間は、変わった所が重なるコマごとに取り直す）
    at: u64,
    rate: Vec<f32>,
    moving: bool,
    /// このコマで取り直したとき、前に取ってからのコマ数
    gap: f32,
    /// このコマで流れ始めた（止まっていた・揺れていた地図が、流れていると分かった）: 前に取ってからのコマ数・速さ
    started: Option<(f32, f32)>,
}

impl Map {
    fn new(strips: stake::Strips, at: u64) -> Map {
        let n = strips.len();
        Map {
            at,
            rate: vec![0.0; n],
            moving: false,
            gap: 1.0,
            started: None,
            strips,
            d: vec![0.0; n],
            last: vec![0; n],
            score: vec![1.0; n],
            prev: None,
            d0: vec![0.0; n],
            pending: vec![false; n],
            fresh: true,
        }
    }

    /// 帯を今の絵で取り直し、前に取ったときからの流れを、前の流れと 0 の近く（±2 px）で決めて足す（安い）。決まら
    /// なかった帯は、杭が見失ったときに `search` で広く探す。取り直したら true
    fn refresh(&mut self, img: &Bgra, frame: u64) -> bool {
        if self.fresh {
            return false;
        }
        self.fresh = true;
        let Some(cur) = self.strips.again(img) else { return false };
        // 前に取ってから何コマたったか。見込みは、帯ごとの 1 コマあたりの流れ × コマ数
        let gap = frame.saturating_sub(self.at).max(1) as f32;
        let guess: Vec<i32> = self.rate.iter().map(|r| (r * gap).round() as i32).collect();
        let steps = cur.steps_near(&self.strips, &guess);
        self.d0 = self.d.clone();
        for (i, st) in steps.into_iter().enumerate() {
            self.pending[i] = st.is_none();
            match st {
                Some((d, sc)) => {
                    self.d[i] += d as f32;
                    self.last[i] = d;
                    self.rate[i] = d as f32 / gap;
                    self.score[i] = sc;
                }
                None => self.score[i] = 0.0,
            }
        }
        let was = self.moving;
        self.moving = self.rate.iter().any(|r| r.abs() > 2.0);
        if self.moving && !was {
            self.started = Some((gap, self.rate.iter().fold(0f32, |a, r| a.max(r.abs()))));
        }
        self.gap = gap;
        self.at = frame;
        self.prev = Some(std::mem::replace(&mut self.strips, cur));
        true
    }

    /// 入れ物の広がりが変わった: 取り直してから、新しい四角に帯を取り直す（通しのずれは、いちばん近い前の帯から）
    fn relayout(&mut self, img: &Bgra, r: (usize, usize, usize, usize), frame: u64) {
        self.refresh(img, frame);
        let Some(st) = stake::Strips::of(img, r) else { return };
        let near = |x: i32| (0..self.strips.len()).min_by_key(|&i| (self.strips.centre(i) - x).abs());
        let from: Vec<Option<usize>> = (0..st.len()).map(|i| near(st.centre(i))).collect();
        self.d = from.iter().map(|f| f.map_or(0.0, |f| self.d[f])).collect();
        self.last = from.iter().map(|f| f.map_or(0, |f| self.last[f])).collect();
        self.rate = from.iter().map(|f| f.map_or(0.0, |f| self.rate[f])).collect();
        self.score = from.iter().map(|f| f.map_or(0.0, |f| self.score[f])).collect();
        self.d0 = self.d.clone();
        self.pending = vec![false; st.len()];
        self.prev = None;
        self.strips = st;
    }

    /// 帯 `ix`（と両隣）のうち、このコマの流れが決まっていない帯を広く探す。探した帯の数
    fn search(&mut self, ix: &[usize]) -> u32 {
        let Some(prev) = self.prev.as_ref() else { return 0 };
        let todo: Vec<usize> = ix.iter().copied().filter(|&i| self.pending[i]).collect();
        if todo.is_empty() {
            return 0;
        }
        for (i, st) in self.strips.steps_far(prev, &todo) {
            self.pending[i] = false;
            if let Some((d, sc)) = st {
                self.d[i] = self.d0[i] + d as f32;
                self.last[i] = d;
                self.rate[i] = d as f32 / self.gap;
                self.score[i] = sc;
                if self.rate[i].abs() > 2.0 && !self.moving {
                    self.moving = true;
                    self.started = Some((self.gap, self.rate[i].abs()));
                }
            }
        }
        todo.len() as u32
    }

    /// 横の広がり x0..x1 の下の帯の、通しの縦のずれ（中央）と、このコマの流れの一致（中央）
    fn under(&self, x0: i32, x1: i32) -> Option<(Vec<usize>, f32, f32)> {
        let ix = self.strips.under(x0, x1);
        if ix.is_empty() {
            return None;
        }
        let mid = |mut v: Vec<f32>| {
            v.sort_by(|a, b| a.total_cmp(b));
            v[v.len() / 2]
        };
        let d = mid(ix.iter().map(|&i| self.d[i]).collect());
        let sc = mid(ix.iter().map(|&i| self.score[i]).collect());
        Some((ix, d, sc))
    }
}

/// 候補の出どころの数を足す（`Second::src`）。
fn tally(s: &mut Second, name: &'static str, hit: bool, us: f32, gap: f32) {
    let e = s.src.entry(name).or_insert((0, 0, 0.0, 0));
    e.0 += 1;
    e.1 += u32::from(hit);
    e.2 += us;
    e.3 += u32::from(hit && gap < 0.03);
}

/// 3 秒後を見る出来事。
struct Pending {
    at: Instant,
    ms: u64,
    kind: &'static str,
    gen: u64,
    placement: u64,
    hash: u64,
    rect: Rect,
}

/// 消えた訳（置き換わりを見つけるため、3 秒だけ覚える。文は読み取りのスレッドのメモリの中だけ）。
struct Gone {
    at: Instant,
    id: u64,
    text: String,
    rect: Rect,
}

/// 出している訳の移り変わりを見る係（読み取りのスレッド）。文を比べるのは、替わったときだけ。
#[derive(Default)]
struct Ledger {
    prev: HashMap<u64, (u64, String, Rect)>,
    gone: Vec<Gone>,
}

impl Ledger {
    fn diff(&mut self, shown: &[ShownText], now: Instant) -> (Vec<Shown>, Vec<MapEvent>) {
        let mut out = Vec::with_capacity(shown.len());
        let mut events = Vec::new();
        for s in shown {
            let (hash, chars) = match self.prev.get(&s.id) {
                Some((h, t, _)) if t == s.text => (*h, t.chars().count()),
                _ => (crate::trace::fingerprint(s.text), s.text.chars().count()),
            };
            match self.prev.get(&s.id) {
                None => {
                    // 3 秒以内に同じ所から消えた訳があれば、置き換わり（別の文なら、字数と編集距離だけ残す）
                    let old = self
                        .gone
                        .iter()
                        .filter(|g| overlap(g.rect, s.rect) * 2 > area(g.rect).min(area(s.rect)).max(1))
                        .max_by_key(|g| g.at);
                    events.push(match old {
                        Some(g) => MapEvent::Replace {
                            p: s.id,
                            old: g.id,
                            hash,
                            rect: s.rect,
                            chars,
                            same: crate::trace::fingerprint(&g.text) == hash,
                            edit: edit_distance(&g.text, s.text),
                            part: part_of(&g.text, s.text),
                            old_chars: g.text.chars().count(),
                            after_ms: now.duration_since(g.at).as_millis() as u64,
                        },
                        None => MapEvent::Appear { p: s.id, hash, rect: s.rect, chars, lines: s.lines.len() },
                    });
                    self.prev.insert(s.id, (hash, s.text.to_string(), s.rect));
                }
                Some((h, old_text, r)) => {
                    if *h != hash {
                        events.push(MapEvent::Text {
                            p: s.id,
                            hash,
                            rect: s.rect,
                            edit: edit_distance(old_text, s.text),
                            part: part_of(old_text, s.text),
                            old_chars: old_text.chars().count(),
                            chars,
                        });
                        self.prev.insert(s.id, (hash, s.text.to_string(), s.rect));
                    } else {
                        if (r.x - s.rect.x).abs() > 2 || (r.y - s.rect.y).abs() > 2 {
                            events.push(MapEvent::Move { p: s.id, dx: s.rect.x - r.x, dy: s.rect.y - r.y });
                        }
                        if let Some(e) = self.prev.get_mut(&s.id) {
                            e.2 = s.rect;
                        }
                    }
                }
            }
            out.push(Shown {
                id: s.id,
                hash,
                chars,
                rect: s.rect,
                paused: s.paused,
                container: s.container,
                lines: s.lines.clone(),
            });
        }
        let vanished: Vec<u64> = self.prev.keys().copied().filter(|k| !shown.iter().any(|s| s.id == *k)).collect();
        for id in vanished {
            if let Some((_, text, rect)) = self.prev.remove(&id) {
                events.push(MapEvent::Gone { p: id });
                self.gone.push(Gone { at: now, id, text, rect });
            }
        }
        self.gone.retain(|g| now.duration_since(g.at) < AFTER);
        (out, events)
    }
}

#[derive(Default)]
struct Second {
    frames: u32,
    stakes: u32,
    checked: u32,
    reused: u32,
    refreshed: u32,
    widened: u32,
    /// 持ち時間を超えて次のフレームに回した杭
    deferred: u32,
    /// 同じ入れ物の杭のずれの所で見つかった（広げずに済んだ）
    hinted: u32,
    /// 持ち時間を超えていたので広げなかった
    cramped: u32,
    /// 使い回した理由: WGC の変わった所に重ならなかった・読む四角のバイトの指紋が同じだった
    reused_wgc: u32,
    reused_sig: u32,
    /// 動いた所で読む四角のバイトが同じだった（前の答えをずらした）
    reused_shift: u32,
    /// 確かめた理由: 見込みが動いた（か覚えが無い）・変わった所が分からなくて指紋も違った・変わった所に重なって指紋も違った
    chk_moved: u32,
    chk_unknown: u32,
    chk_touched: u32,
    /// 先に見る杭・入れ物のずれの所で見つかった・出ていく
    probes: u32,
    leaving: u32,
    /// 杭の位置の候補の出どころごとの数: 試した・合った（一致 0.8 以上・端でない）・時間（µs）・合ったうち 2 番めの山との
    /// 差がはっきりしない（0.03 未満。判定の「動いた」の線と同じ）。同じ項目が並ぶ所で似た行に合ったのを、あとで
    /// 見分けるため（記録だけ）
    src: HashMap<&'static str, (u32, u32, f32, u32)>,
    /// 粗い動きの地図を取り直した入れ物・流れを探した入れ物（見込みで決まらなかった）・その時間（µs）
    mapped: u32,
    searched: u32,
    map_us: f32,
    cursor_frames: u32,
    lost: u32,
    lost_cursor: u32,
    cost_us: Vec<f32>,
    /// そのうち確かめ（`check_bgra`）の時間
    check_us: Vec<f32>,
    /// 杭を確かめ始めた時・確かめ終えた時（このコマの仕事を始めてから、µs。前と後ろの仕事の目安）
    loop_at: Vec<(f32, f32)>,
}

pub struct Shadow {
    live: Vec<Live>,
    gen: u64,
    last_id: u64,
    size: (u32, u32),
    t0: Instant,
    frames: u64,
    unplantable: HashMap<u64, u64>,
    pending: Vec<Pending>,
    audit: Option<(u64, Vec<(u64, Rect, Vec<u8>)>)>,
    second: Second,
    second_at: Instant,
    costs: Vec<f32>,
    cost_at: Instant,
    log: Option<Log>,
    /// 詰まって捨てた包み（1 秒ごとの数に出す）
    dropped: u64,
    /// 入れ物ごとの、杭を打った所の広がり（絵の px。訳が出た = 行が見えていた所）。入れ物のずれを当てるとここから半分
    /// 以上出て、その所で形が合わない杭は「出ていく」。合った所で広げると、帯の縁で少し切れた行で広がって、縁の外へ
    /// 出た行を見落とした（狭すぎる分は、その所で形が合えば出ていくにしないので、困らない）
    extent: HashMap<u64, Rect>,
    /// 入れ物ごとの通しの横のずれ（杭が見つけたずれの中央から。杭がいつ確かめたかによらず、手がかりがそろう）
    disp: HashMap<u64, f32>,
    /// 入れ物ごとの粗い動きの地図（縦の帯ごとの通しの縦のずれ）
    maps: HashMap<u64, Map>,
    /// 試しの道具: 記録を書き出さずにここへためる・観測を毎コマ残す
    sink: Option<Vec<serde_json::Value>>,
    every: bool,
    /// 最後のコマの費用（µs。試しの道具が読む）
    last_us: f32,
}

impl Default for Shadow {
    fn default() -> Self {
        Self::new()
    }
}

/// マウスのカーソルの位置（画面の座標）。
fn cursor_pos() -> Option<(i32, i32)> {
    let mut p = windows::Win32::Foundation::POINT::default();
    unsafe { windows::Win32::UI::WindowsAndMessaging::GetCursorPos(&mut p) }.ok().map(|_| (p.x, p.y))
}

fn ms_now() -> u64 {
    std::time::SystemTime::now().duration_since(std::time::UNIX_EPOCH).map_or(0, |d| d.as_millis() as u64)
}

fn overlap(a: Rect, b: Rect) -> i64 {
    let w = ((a.x + a.w).min(b.x + b.w) - a.x.max(b.x)).max(0) as i64;
    let h = ((a.y + a.h).min(b.y + b.h) - a.y.max(b.y)).max(0) as i64;
    w * h
}

fn area(r: Rect) -> i64 {
    (r.w.max(0) as i64) * (r.h.max(0) as i64)
}

fn rect_json(r: Rect) -> serde_json::Value {
    serde_json::json!([r.x, r.y, r.w, r.h])
}

/// 2 つの文の編集距離（字。短い文だけ。長い文は字数の差の下限だけ）。
fn edit_distance(a: &str, b: &str) -> usize {
    let (a, b): (Vec<char>, Vec<char>) = (a.chars().collect(), b.chars().collect());
    if a.len() > 400 || b.len() > 400 {
        return a.len().abs_diff(b.len()).max(1);
    }
    let mut prev: Vec<usize> = (0..=b.len()).collect();
    let mut cur = vec![0; b.len() + 1];
    for (i, ca) in a.iter().enumerate() {
        cur[0] = i + 1;
        for (j, cb) in b.iter().enumerate() {
            cur[j + 1] = (prev[j] + usize::from(ca != cb)).min(prev[j + 1] + 1).min(cur[j] + 1);
        }
        std::mem::swap(&mut prev, &mut cur);
    }
    prev[b.len()]
}

/// 片方の文がもう片方を含む（英数字だけを小文字で比べる）: 読み直しで訳の区切りが変わった（1 つの文が分かれた・
/// つながった）だけで、画面の字は替わっていない見込み。
fn part_of(a: &str, b: &str) -> bool {
    let norm = |t: &str| -> String { t.chars().filter(|c| c.is_alphanumeric()).flat_map(char::to_lowercase).collect() };
    let (a, b) = (norm(a), norm(b));
    !a.is_empty() && !b.is_empty() && (a.contains(&b) || b.contains(&a))
}

/// 出来事の 3 秒後: 同じ訳・同じ文の訳を探して、何が起きたかを決める。
fn outcome(p: &Pending, shown: &[Shown]) -> &'static str {
    if let Some(s) = shown.iter().find(|s| s.id == p.placement) {
        if s.hash != p.hash {
            return "other_text";
        }
        if s.paused {
            return "hidden";
        }
        let moved = (s.rect.x - p.rect.x).abs() > 2 || (s.rect.y - p.rect.y).abs() > 2;
        return if moved { "moved" } else { "same_place" };
    }
    let near = |s: &&Shown| overlap(s.rect, p.rect) * 2 > area(p.rect).min(area(s.rect)).max(1);
    if let Some(s) = shown.iter().find(|s| s.hash == p.hash) {
        return if near(&s) { "same_place" } else { "moved" };
    }
    if shown.iter().any(|s| near(&s)) {
        return "other_text";
    }
    "gone"
}

impl Shadow {
    pub fn new() -> Self {
        let now = Instant::now();
        Self {
            live: Vec::new(),
            gen: 0,
            last_id: 0,
            size: (0, 0),
            t0: now,
            frames: 0,
            unplantable: HashMap::new(),
            pending: Vec::new(),
            audit: None,
            second: Second::default(),
            second_at: now,
            costs: Vec::new(),
            cost_at: now,
            log: None,
            dropped: 0,
            extent: HashMap::new(),
            disp: HashMap::new(),
            maps: HashMap::new(),
            sink: None,
            every: false,
            last_us: 0.0,
        }
    }

    /// 試しの道具の影（記録は `bench_frame` が返す。観測は毎コマ）。
    pub fn bench() -> Self {
        Self { sink: Some(Vec::new()), every: true, ..Self::new() }
    }

    /// 試しの道具: 最後のコマの影の仕事（µs。毎コマ残す観測の行を作る時間は除く）。
    pub fn bench_cost_us(&self) -> f32 {
        self.last_us
    }

    /// 試しの道具: 1 コマ（前のコマから続き）を見せて、その記録の行を返す。
    pub fn bench_frame(
        &mut self,
        img: Arc<crate::wgc::Frame>,
        dirty: Option<Vec<Rect>>,
        shown: Vec<Shown>,
        at: Instant,
        ms: u64,
    ) -> Vec<serde_json::Value> {
        let job = Job {
            base: img.id.saturating_sub(1),
            dirty,
            map: Vec::new(),
            img,
            shown,
            acts: Vec::new(),
            calm: None,
            app: "bench".to_string(),
            target: 0,
            reads: Vec::new(),
            at,
            ms,
            dropped: 0,
            cursor: None,
        };
        self.step(&job);
        self.sink.as_mut().map(std::mem::take).unwrap_or_default()
    }

    fn write(&mut self, app: &str, row: serde_json::Value) {
        if let Some(sink) = &mut self.sink {
            sink.push(row);
            return;
        }
        if crate::panel::private() {
            return;
        }
        self.log.get_or_insert_with(Log::start).send(app, row.to_string());
    }

    fn drop_live(&mut self, i: usize, why: &str, app: &str) {
        let l = self.live.swap_remove(i);
        let row = serde_json::json!({"k": "drop", "ms": ms_now(), "gen": l.gen, "p": l.placement, "line": l.line, "why": why});
        self.write(app, row);
    }

    fn plant(&mut self, img: &Bgra, s: &Shown, line: usize, rect: Rect, hash: u64, app: &str) -> bool {
        // 行の高さの 0.2 倍の余白をつけて打つ（K2 の行の箱の余白、x 高さの 0.4 倍とほぼ同じ。打つ所で字にぴったり
        // 詰める）。0.4 倍にしたら、詰まったメニューで上下の隣の行の字まで 1 本の杭に入った（高さ 25 px の行が 63〜84 px）。
        // 行の高さの 1.6 倍を超えた杭は、余白なしで打ち直す
        let at = |pad: i32| {
            let bx = (rect.x - pad, rect.y - pad, rect.x + rect.w + pad, rect.y + rect.h + pad);
            stake::plant_bgra(img, bx)
        };
        let tall = |s: &Stake| s.nr as f32 > 1.6 * rect.h.max(1) as f32;
        let stake = match at((0.2 * rect.h as f32).ceil() as i32) {
            Some(s) if !tall(&s) => s,
            _ => match at(0) {
                Some(s) if !tall(&s) => s,
                _ => return false,
            },
        };
        self.gen += 1;
        let row = serde_json::json!({
            "k": "plant", "ms": ms_now(), "gen": self.gen, "p": s.id, "line": line, "c": s.container,
            "box": [stake.x0, stake.y0, stake.nc, stake.nr], "nseg": stake.segs.len(), "x_flat": stake.x_flat,
            "y_flat": stake.y_flat, "hash": format!("{hash:016x}"), "chars": s.chars,
        });
        self.write(app, row);
        let nr = stake.nr;
        let b = Rect { x: stake.x0, y: stake.y0, w: stake.nc as i32, h: stake.nr as i32 };
        let e = self.extent.entry(s.container).or_insert(b);
        *e = crate::geom::union(*e, b);
        self.live.push(Live {
            gen: self.gen,
            placement: s.id,
            line,
            hash,
            container: s.container,
            stake,
            track: Track::new(nr),
            search: SearchPrediction::default(),
            judge: Judge::default(),
            cache: None,
            wide_miss: false,
            since_check: 0,
            last_log: None,
            last_v: None,
            last_pos: (0.0, 0.0),
            base: None,
            last_motion: Motion::Still,
            missed_at: None,
        });
        true
    }

    /// 1 フレームぶん: 出している訳の行に杭を打ち、変わった所に重なる杭を確かめ、記録に残す。
    fn step(&mut self, inp: &Job) {
        let started = Instant::now();
        let img = &*inp.img;
        if img.id == self.last_id {
            return;
        }
        let consecutive = inp.base == self.last_id;
        self.last_id = img.id;
        self.frames += 1;
        self.dropped += inp.dropped;
        // 時刻は、読み取りのスレッドが包みを作った時（その絵を見た時）
        let (now, ms) = (inp.at, inp.ms);
        let t = now.duration_since(self.t0).as_secs_f32();
        let app = inp.app.as_str();
        for (rms, gap, early, stable) in &inp.reads {
            let row = serde_json::json!({"k": "read", "ms": rms, "gap_ms": gap, "early": early, "stable": stable});
            self.write(app, row);
        }
        let bgra = Bgra { w: img.w as usize, h: img.h as usize, px: &img.bgra };
        // 絵の大きさが変わったら、杭は全部打ち直す
        if (img.w, img.h) != self.size {
            while !self.live.is_empty() {
                self.drop_live(self.live.len() - 1, "resize", app);
            }
            self.size = (img.w, img.h);
            self.audit = None;
        }
        // 出している訳の移り変わり（読み取りのスレッドで作った物）
        for (ems, f, e) in &inp.map {
            self.write(app, e.row(*ems, *f));
        }
        let seen_ids: Vec<u64> = inp.shown.iter().map(|s| s.id).collect();
        // 今の作りがした事（3 秒後も見る）
        for &(id, act) in &inp.acts {
            let Some(s) = inp.shown.iter().find(|s| s.id == id) else { continue };
            // ずらしたことは、その訳の杭の観測の行（`act`）と、訳が動いた（`map` の move）に残る。毎コマずらす画面
            // （揺れるメニュー）で行が増えすぎるので、ここには書かない
            if matches!(act, SysAct::Moved(..)) {
                continue;
            }
            let row = serde_json::json!({"k": "sys", "ms": ms, "f": img.id, "p": id, "act": act.name()});
            self.write(app, row);
            if matches!(act, SysAct::Paused | SysAct::Held) {
                let kind = if act == SysAct::Paused { "sys_pause" } else { "sys_hold" };
                self.pending.push(Pending { at: now, ms, kind, gen: 0, placement: id, hash: s.hash, rect: s.rect });
            }
        }
        // 訳が消えた・文が替わった杭は打ち切る
        let mut i = 0;
        while i < self.live.len() {
            let l = &self.live[i];
            match inp.shown.iter().find(|s| s.id == l.placement) {
                None => self.drop_live(i, "placement_gone", app),
                Some(s) if s.hash != l.hash => self.drop_live(i, "text_changed", app),
                Some(_) => i += 1,
            }
        }
        // 出している訳の行に杭を打つ（隠している訳には打たない: 字が変わったかもしれない絵で覚えない）
        for s in inp.shown.iter().filter(|s| !s.paused) {
            if self.live.iter().any(|l| l.placement == s.id) {
                continue;
            }
            let hash = s.hash;
            if self.unplantable.get(&s.id) == Some(&hash) {
                continue;
            }
            let mut any = false;
            for (li, r) in s.lines.iter().enumerate().take(MAX_LINES) {
                if self.live.len() >= MAX_STAKES {
                    self.write(
                        app,
                        serde_json::json!({"k": "drop", "ms": ms, "gen": 0, "p": s.id, "line": li, "why": "cap"}),
                    );
                    break;
                }
                any |= self.plant(&bgra, s, li, *r, hash, app);
            }
            if !any {
                self.unplantable.insert(s.id, hash);
                self.write(app, serde_json::json!({"k": "drop", "ms": ms, "gen": 0, "p": s.id, "why": "plant_failed"}));
            }
        }
        self.unplantable.retain(|id, _| seen_ids.contains(id));
        // ホイールの段（記録だけ）
        for (wms, delta, front) in crate::clicks::take_wheel() {
            if front == inp.target {
                self.write(app, serde_json::json!({"k": "wheel", "ms": wms, "delta": delta}));
            }
        }
        // WGC の変わった所の突き合わせ: 前に取っておいた杭の四角のバイトと、今のコマを比べる
        let dirty = if consecutive { inp.dirty.as_deref() } else { None };
        if let Some((aid, crops)) = self.audit.take() {
            if consecutive && aid + 1 == img.id {
                let (mut changed, mut wgc_missed, mut wgc_unknown, mut calm_missed, mut flagged_same) = (0, 0, 0, 0, 0);
                for (gen, r, old) in &crops {
                    let Some(now_px) = img.crop(Rect { x: r.x + img.origin.0, y: r.y + img.origin.1, ..*r }) else {
                        continue;
                    };
                    let scr = Rect { x: r.x + img.origin.0, y: r.y + img.origin.1, ..*r };
                    let wgc = dirty.map(|d| d.iter().any(|a| overlap(*a, scr) > 0));
                    let calm = inp.calm.as_ref().map(|(cells, cols, rows, o, cell)| {
                        let (cols, rows, o, cell) = (*cols, *rows, *o, *cell);
                        let (x0, y0) = ((scr.x - o.0).max(0) / cell, (scr.y - o.1).max(0) / cell);
                        let (x1, y1) =
                            ((scr.x + scr.w - 1 - o.0).max(0) / cell, (scr.y + scr.h - 1 - o.1).max(0) / cell);
                        (y0..=y1.min(rows as i32 - 1))
                            .any(|y| (x0..=x1.min(cols as i32 - 1)).any(|x| cells[(y as usize) * cols + x as usize]))
                    });
                    if *old != now_px {
                        changed += 1;
                        match wgc {
                            None => wgc_unknown += 1,
                            Some(false) => {
                                wgc_missed += 1;
                                if let Some(l) = self.live.iter_mut().find(|l| l.gen == *gen) {
                                    l.missed_at.get_or_insert(self.frames);
                                }
                            }
                            Some(true) => {}
                        }
                        calm_missed += u32::from(calm == Some(false));
                    } else if wgc == Some(true) {
                        flagged_same += 1;
                    }
                }
                let row = serde_json::json!({
                    "k": "wgc", "ms": ms, "f": img.id, "rects": crops.len(), "changed": changed, "wgc_missed": wgc_missed,
                    "wgc_unknown": wgc_unknown, "calm_missed": calm_missed, "flagged_same": flagged_same,
                });
                self.write(app, row);
            }
        }
        // 杭を確かめる
        let acts: HashMap<u64, SysAct> = inp.acts.iter().copied().collect();
        let mut scroll: HashMap<u64, Vec<(f32, f32)>> = HashMap::new();
        let mut replant: Vec<usize> = Vec::new();
        let mut rows: Vec<serde_json::Value> = Vec::new();
        let mut check_us = 0f32;
        // 試しの道具で観測を毎コマ残すときの、その行を作る時間（持ち時間と費用から除く。本体は出来事と見本だけ）
        let mut log_us = 0f32;
        // 入れ物ごとの、このコマで杭が見つけた通しのずれ（一致 0.9 以上・ずらしで合った物）と、その杭の下の帯
        let mut sibling: HashMap<u64, Vec<(Vec<usize>, (f32, f32))>> = HashMap::new();
        // 入れ物ごとに「先に見る杭」（節の多い `PROBES` 本）: 持ち時間にかかわらず広く探して、入れ物のずれを先に決める
        // （設計 §4.3 のまとまった動き）。ほかの杭は、そのずれの所と自分の見込みの所を狭く見る
        let n = self.live.len();
        let mut by_c: HashMap<u64, Vec<usize>> = HashMap::new();
        for k in 0..n {
            by_c.entry(self.live[k].container).or_default().push(k);
        }
        let mut probes: Vec<usize> = Vec::new();
        for ks in by_c.values() {
            let mut ks: Vec<usize> = ks.iter().copied().filter(|&k| !self.live[k].wide_miss).collect();
            // 節が 2 つ以上ある（形に手がかりがある）杭のうち、小さい物（確かめが安い）から
            ks.sort_by_key(|&k| {
                let s = &self.live[k].stake;
                (s.segs.len() < 2, s.nc * s.nr, self.live[k].gen)
            });
            probes.extend(ks.into_iter().take(PROBES));
        }
        // 持ち時間（設計 §6.4）: このコマの仕事が `BUDGET_US` を超えたら、落ち着いた杭は次のフレームに回す。先に見る杭、
        // 急ぐ杭、落ち着いた杭の順。急ぐのは判定の続きを数えている杭と、流れている杭（端から出ていくのを見落とさない）。揺れ・跳ねる杭は落ち着いた側
        // （位置は、同じ帯の下の杭・粗い動きの地図・ずらした使い回しが追う）
        let urgent = |l: &Live| l.judge.pending() || matches!(l.last_motion, Motion::Travel { .. });
        // 急ぐ杭・落ち着いた杭は、それぞれ長く確かめていない杭から（流れている間はみな急ぐので、同じ杭がいつも回され
        // ないように）
        let mut order: Vec<usize> = probes.clone();
        let (mut hurry, mut calm): (Vec<usize>, Vec<usize>) =
            (0..n).filter(|k| !probes.contains(k)).partition(|k| urgent(&self.live[*k]));
        for list in [&mut hurry, &mut calm] {
            list.sort_by_key(|&k| (std::cmp::Reverse(self.live[k].since_check), self.live[k].gen));
            order.extend(list.iter().copied());
        }
        let first_calm = n - calm.len();
        let median = |d: &[(f32, f32)]| {
            let mut xs: Vec<f32> = d.iter().map(|v| v.0).collect();
            let mut ys: Vec<f32> = d.iter().map(|v| v.1).collect();
            xs.sort_by(|a, b| a.total_cmp(b));
            ys.sort_by(|a, b| a.total_cmp(b));
            (xs[xs.len() / 2], ys[ys.len() / 2])
        };
        // 入れ物ごとの粗い動きの地図: まだ無い入れ物は帯を取るだけ。入れ物の広がりが変わったら取り直す。ほかは、杭が
        // 見失ったときに取り直す（`Map::refresh`）
        let frame_rect = Rect { x: 0, y: 0, w: bgra.w as i32, h: bgra.h as i32 };
        for (c, e) in &self.extent {
            let e = crate::geom::clip(*e, frame_rect);
            if e.w <= 0 || e.h <= 0 {
                continue;
            }
            let r = (e.x as usize, e.y as usize, (e.x + e.w) as usize, (e.y + e.h) as usize);
            let scr = Rect { x: e.x + img.origin.0, y: e.y + img.origin.1, ..e };
            let t0 = Instant::now();
            match self.maps.get_mut(c) {
                None => {
                    if let Some(st) = stake::Strips::of(&bgra, r) {
                        self.maps.insert(*c, Map::new(st, self.frames));
                    }
                }
                Some(m) if m.strips.rect != r => m.relayout(&bgra, r, self.frames),
                // 流れている入れ物は、変わった所が重なるコマごとに取り直す
                Some(m) if m.moving && dirty.is_none_or(|d| d.iter().any(|a| overlap(*a, scr) > 0)) => {
                    if !m.refresh(&bgra, self.frames) {
                        continue;
                    }
                }
                Some(_) => continue,
            }
            self.second.mapped += 1;
            let us = t0.elapsed().as_secs_f32() * 1e6;
            self.second.map_us += us;
            check_us += us;
        }
        // カーソルの下の入れ物（杭を打った所の広がりがカーソルを含む物のうち、いちばん小さい物）
        let cursor_c = inp.cursor.and_then(|(x, y)| {
            self.extent
                .iter()
                .filter(|(_, e)| {
                    let (ex, ey) = (e.x + img.origin.0, e.y + img.origin.1);
                    x >= ex && y >= ey && x < ex + e.w && y < ey + e.h
                })
                .min_by_key(|(_, e)| area(**e))
                .map(|(c, _)| *c)
        });
        self.second.cursor_frames += u32::from(cursor_c.is_some());
        let loop_from = started.elapsed().as_secs_f32() * 1e6 - log_us;
        let mut leaving: Vec<usize> = Vec::new();
        for (rank, &k) in order.iter().enumerate() {
            let probe = rank < probes.len();
            // 杭の下の帯: 地図の縦のずれ・一致と、このコマで同じ帯の下の杭が見つけた通しのずれ
            let c = self.live[k].container;
            let x0 = self.live[k].stake.x0 + self.live[k].last_pos.0.round() as i32;
            let under = self.maps.get(&c).and_then(|m| m.under(x0, x0 + self.live[k].stake.nc as i32));
            let fresh = self.maps.get(&c).is_some_and(|m| m.fresh);
            let near: Vec<(f32, f32)> = match (&under, sibling.get(&c)) {
                (Some((ix, ..)), Some(sib)) => {
                    sib.iter().filter(|s| s.0.iter().any(|i| ix.contains(i))).map(|s| s.1).collect()
                }
                _ => Vec::new(),
            };
            let found = near.len();
            let hint = (!near.is_empty()).then(|| median(&near));
            let l = &mut self.live[k];
            let pred = l.search.centre(t);
            // 同じ帯の下の杭のずれを当てた所（打ったコマの通しのずれが分かっている杭だけ）
            let at_hint = hint.zip(l.base).map(|(d, b)| ((d.0 - b.0).round() as i32, (d.1 - b.1).round() as i32));
            // 粗い動きの地図を当てた所（横は見込みのまま）と、その帯のこのコマの流れの一致
            let mut at_map =
                under.as_ref().filter(|_| fresh).zip(l.base).map(|(u, b)| ((pred.0, (u.1 - b.1).round() as i32), u.2));
            let refresh = (self.frames + l.gen) % REFRESH == 0;
            // 使い回し: 前に狭く確かめた所と見込みが同じで、そのとき読んだ四角が変わっていない（WGC の変わった所に
            // 重ならないか、重なっても・分からなくても、バイトの指紋が同じ）
            let mut reuse = false;
            // この観測の位置がどこから出たか（記録だけ）
            let mut src: &'static str = "none";
            if !refresh {
                // 同じ所で前と同じ（WGC の変わった所に重ならない・バイトの指紋が同じ）か、動いた所（同じ帯の下の杭の
                // ずれ・地図・見込みの所）で読む四角のバイトがそっくり同じなら、前の答え（ずらした物）を使い回す
                let (same, moved) = match l.cache.as_ref() {
                    None => (None, None),
                    Some(c) => {
                        let (x0, y0, x1, y1) = c.rect;
                        let scr = Rect {
                            x: x0 as i32 + img.origin.0,
                            y: y0 as i32 + img.origin.1,
                            w: (x1 - x0) as i32,
                            h: (y1 - y0) as i32,
                        };
                        let same = if c.at != pred {
                            None
                        } else if dirty.is_some_and(|d| !d.iter().any(|a| overlap(*a, scr) > 0)) {
                            Some(true)
                        } else if same_bytes(&bgra, c.rect, c) {
                            Some(false)
                        } else {
                            None
                        };
                        let moved = if same.is_some() {
                            None
                        } else {
                            let mut to: Vec<((i32, i32), &'static str)> = Vec::new();
                            let cands = [
                                (at_hint, "shift_sibling"),
                                (at_map.map(|m| m.0), "shift_map"),
                                (Some(pred), "shift_pred"),
                            ];
                            for (p, name) in cands {
                                if let Some(p) = p.filter(|p| *p != c.at && to.iter().all(|t| t.0 != *p)) {
                                    to.push((p, name));
                                }
                            }
                            to.iter().find_map(|&(p, name)| shifted(&bgra, &l.stake, c, p).map(|n| (n, name)))
                        };
                        (same, moved)
                    }
                };
                let at_pred = l.cache.as_ref().is_some_and(|c| c.at == pred);
                reuse = same.is_some() || moved.is_some();
                match (same, moved) {
                    (Some(true), _) => {
                        self.second.reused_wgc += 1;
                        src = "reuse_wgc";
                    }
                    (Some(false), _) => {
                        self.second.reused_sig += 1;
                        src = "reuse_sig";
                    }
                    (None, Some((n, name))) => {
                        l.cache = Some(n);
                        self.second.reused_shift += 1;
                        src = name;
                    }
                    (None, None) if !at_pred => self.second.chk_moved += 1,
                    (None, None) if dirty.is_none() => self.second.chk_unknown += 1,
                    (None, None) => self.second.chk_touched += 1,
                }
                if reuse {
                    let gap = l.cache.as_ref().map_or(1.0, |c| c.reading.gap);
                    tally(&mut self.second, src, true, 0.0, gap);
                }
            }
            self.second.stakes += 1;
            let spent = started.elapsed().as_secs_f32() * 1e6 - log_us;
            if !reuse && !probe && ((rank >= first_calm && spent > BUDGET_US) || spent > HARD_US) {
                l.since_check += 1;
                self.second.deferred += 1;
                continue;
            }
            let mut tries: Vec<(usize, f32)> = Vec::new();
            let got = if reuse {
                l.since_check += 1;
                self.second.reused += 1;
                l.cache.as_ref().map(|c| c.reading.clone())
            } else {
                self.second.checked += 1;
                self.second.refreshed += u32::from(refresh);
                self.second.probes += u32::from(probe);
                l.cache = None;
                // 持ち時間を超えたフレームでは広げない（先に見る杭は除く）
                let cramped = spent > BUDGET_US && !probe;
                self.second.cramped += u32::from(cramped);
                let good = |x: &Reading| x.rho >= 0.8 && !x.edge;
                // 狭く: 同じ帯の下の杭のずれの所（このコマでほかの杭が見つけたずれ。まだなければ粗い動きの地図の所）、
                // 見込みの所の順。2 px 以内に重なる所は見ない
                let mut centers: Vec<(i32, i32)> = Vec::new();
                let mut names: Vec<&'static str> = Vec::new();
                let mut add = |c: (i32, i32), name: &'static str| {
                    if centers.iter().all(|o: &(i32, i32)| (o.0 - c.0).abs().max((o.1 - c.1).abs()) > 2) {
                        centers.push(c);
                        names.push(name);
                    }
                };
                match (at_hint, at_map) {
                    (Some(h), _) => add(h, "sibling"),
                    (None, Some(m)) => add(m.0, "map"),
                    _ => {}
                }
                add(pred, "pred");
                let hint_first = centers[0] != pred;
                let mut got: Option<((i32, i32), Reading)> = None;
                let mut i = 0;
                let mut looked = false;
                while i < centers.len() || !looked {
                    if i == centers.len() {
                        // どこにも無かった: 杭の下の帯で、このコマの流れがまだ決まっていない帯を広く探して、地図の所を見る
                        looked = true;
                        self.second.lost += 1;
                        self.second.lost_cursor += u32::from(cursor_c == Some(l.container));
                        let (Some(m), Some(b)) = (self.maps.get_mut(&l.container), l.base) else { break };
                        let x0 = l.stake.x0 + l.last_pos.0.round() as i32;
                        let ix = m.strips.under(x0, x0 + l.stake.nc as i32);
                        let t0 = Instant::now();
                        self.second.mapped += u32::from(m.refresh(&bgra, self.frames));
                        let n = m.search(&ix);
                        let us = t0.elapsed().as_secs_f32() * 1e6;
                        self.second.map_us += us;
                        check_us += us;
                        self.second.searched += n;
                        let u = m.under(x0, x0 + l.stake.nc as i32);
                        if let Some(u) = u {
                            at_map = Some(((pred.0, (u.1 - b.1).round() as i32), u.2));
                            let c = (pred.0, (u.1 - b.1).round() as i32);
                            if centers.iter().all(|o| (o.0 - c.0).abs().max((o.1 - c.1).abs()) > 2) {
                                centers.push(c);
                                names.push("map_far");
                            }
                        }
                        if i == centers.len() {
                            break;
                        }
                    }
                    let (c, name) = (centers[i], names[i]);
                    i += 1;
                    let t0 = Instant::now();
                    let x = stake::check_bgra(&bgra, &l.stake, 4, c);
                    let us = t0.elapsed().as_secs_f32() * 1e6;
                    check_us += us;
                    tries.push((4, us));
                    let Some(x) = x else {
                        tally(&mut self.second, name, false, us, 1.0);
                        continue;
                    };
                    let ok = good(&x);
                    tally(&mut self.second, name, ok, us, x.gap);
                    if got.as_ref().is_none_or(|g| x.rho > g.1.rho) {
                        got = Some((c, x));
                    }
                    if ok {
                        self.second.hinted += u32::from(i == 1 && hint_first);
                        src = name;
                        break;
                    }
                }
                if let Some((c, x)) = got.as_ref().filter(|g| good(&g.1)) {
                    l.cache = Some(cache_of(&bgra, &l.stake, *c, x.clone()));
                    l.wide_miss = false;
                } else if !(l.wide_miss || cramped) {
                    // 広げる（設計 §4.2: ±48 まで）。中心は入れ物のずれの所があればそこ
                    let c = centers[0];
                    for &m in &[12usize, 24, 48] {
                        let t0 = Instant::now();
                        let x = stake::check_bgra(&bgra, &l.stake, m, c);
                        let us = t0.elapsed().as_secs_f32() * 1e6;
                        check_us += us;
                        tries.push((m, us));
                        let ok = x.as_ref().is_some_and(&good);
                        tally(&mut self.second, "wide", ok, us, x.as_ref().map_or(1.0, |x| x.gap));
                        if ok {
                            src = "wide";
                        }
                        match x {
                            Some(x) if good(&x) || m == 48 => {
                                if m == 48 && x.rho < 0.6 {
                                    l.wide_miss = true;
                                }
                                got = Some((c, x));
                                break;
                            }
                            Some(x) => got = Some((c, x)),
                            None => break,
                        }
                    }
                }
                self.second.widened += u32::from(tries.iter().any(|t| t.0 > 4));
                got.map(|g| g.1)
            };
            let Some(x) = got else {
                l.search.missed();
                l.cache = None;
                rows.push(serde_json::json!({"k": "obs", "ms": ms, "f": img.id, "gen": l.gen, "out_of_frame": true}));
                continue;
            };
            // 出ていく: 入れ物のずれを当てると、杭が見えていた所の広がりから半分以上出て、その所では形が合わない（流れて
            // 見えている範囲の外へ出た行。隠す・読むにしない。訳がまだあれば、次のコマで今の所に打ち直す）。ずれは、
            // このコマで同じ帯の下の杭 2 本以上が見つけたずれ、なければ粗い動きの地図（その帯の流れの一致 0.9 以上。
            // ほかの杭のずれを手がかりにするときと同じ線）
            let out_hint = if found >= 2 { at_hint } else { at_map.filter(|m| m.1 >= 0.9).map(|m| m.0) };
            let at_out = out_hint
                .is_some_and(|h| x.rho >= 0.8 && (x.tx - h.0 as f32).abs() <= 4.0 && (x.ty - h.1 as f32).abs() <= 4.0);
            if !at_out {
                if let (Some(h), Some(e)) = (out_hint, self.extent.get(&l.container)) {
                    let b =
                        Rect { x: l.stake.x0 + h.0, y: l.stake.y0 + h.1, w: l.stake.nc as i32, h: l.stake.nr as i32 };
                    let inside =
                        overlap(b, crate::geom::clip(*e, Rect { x: 0, y: 0, w: bgra.w as i32, h: bgra.h as i32 }));
                    if inside * 2 < area(b) {
                        self.second.leaving += 1;
                        rows.push(serde_json::json!({
                            "k": "obs", "ms": ms, "f": img.id, "gen": l.gen, "p": l.placement, "line": l.line,
                            "leaving": true, "rho": x.rho, "dx": h.0, "dy": h.1,
                        }));
                        let r = Rect { x: b.x + img.origin.0, y: b.y + img.origin.1, ..b };
                        let rect = inp.shown.iter().find(|s| s.id == l.placement).map_or(r, |s| s.rect);
                        let (gen, placement, hash) = (l.gen, l.placement, l.hash);
                        self.pending.push(Pending { at: now, ms, kind: "stake_leave", gen, placement, hash, rect });
                        leaving.push(k);
                        continue;
                    }
                }
            }
            let late = if reuse { None } else { l.missed_at.take().map(|f| self.frames - f) };
            let since_check = l.since_check;
            if !reuse {
                l.since_check = 0;
            }
            let call = l.judge.step(&x);
            let v = call.verdict;
            if v.trusts_position() {
                l.track.push(t, &x);
            }
            if let Some(b) = l.base.filter(|_| x.rho >= 0.9 && x.how == stake::How::Shift && !x.edge) {
                let x0 = l.stake.x0 + x.tx.round() as i32;
                let ix =
                    self.maps.get(&l.container).map_or_else(Vec::new, |m| m.strips.under(x0, x0 + l.stake.nc as i32));
                sibling.entry(l.container).or_default().push((ix, (x.tx + b.0, x.ty + b.1)));
            }
            let motion = l.track.motion();
            l.last_motion = motion;
            l.search.observe(t, &x, v, motion);
            // 流れると見た杭のずれ（入れ物ごと、記録だけ）
            if let Motion::Travel { .. } = motion {
                let step = (x.tx - l.last_pos.0, x.ty - l.last_pos.1);
                if step.0.abs() >= 0.5 || step.1.abs() >= 0.5 {
                    scroll.entry(l.container).or_default().push(step);
                }
            }
            l.last_pos = (x.tx, x.ty);
            let act = acts.get(&l.placement).copied();
            // 必ず残す: 隠す・読む・今の作りが隠した・戻した・待った・WGC の取りこぼしを拾った。ほかの出来事（判定が
            // 変わった・ふつうでない判定・節の印・広げた）は、杭ごとに 0.1 秒に 1 回まで（揺れるメニューでは毎コマ起きる）
            let must = call.hide || call.read || act.is_some_and(|a| !matches!(a, SysAct::Moved(..))) || late.is_some();
            let notable = l.last_log.is_none()
                || Some(v) != l.last_v
                || !matches!(v, Verdict::Same | Verdict::Moved | Verdict::Wobble | Verdict::Colour)
                || call.doubt
                || tries.len() > 1;
            let event = must || (notable && l.last_log.is_none_or(|at| now.duration_since(at) >= EVENT_GAP));
            let sample = self.every || l.last_log.is_none_or(|at| now.duration_since(at) >= SAMPLE_EVERY);
            l.last_v = Some(v);
            let t_log = Instant::now();
            if event || sample {
                l.last_log = Some(now);
                let mut row = serde_json::json!({
                    "k": "obs", "ms": ms, "f": img.id, "gen": l.gen, "p": l.placement, "line": l.line,
                    "why": if event { "event" } else { "sample" }, "reused": reuse, "since_check": since_check,
                    "tries": tries.iter().map(|(m, us)| serde_json::json!([m, (*us * 10.0).round() / 10.0])).collect::<Vec<_>>(),
                    "v": format!("{v:?}"), "one_chunk_off": stake::one_chunk_off(&x), "doubt": call.doubt,
                    "hide": call.hide, "read": call.read, "m": crate::stake_bench::motion_name(motion),
                    "rho": x.rho, "rx": x.rx, "ry": x.ry, "gap": x.gap, "r": x.r, "c": x.c, "dg": x.dg,
                    "how": format!("{:?}", x.how), "scale": x.scale, "rot": x.rot, "tx": x.tx, "ty": x.ty,
                    "spread": x.spread, "good": x.good, "edge": x.edge, "psr": x.psr.min(99.0),
                    "segmin": x.seg_min, "seg2": x.seg_2nd, "segmean": x.seg_mean, "worst": x.seg_worst, "src": src,
                    "nseg": x.segs.len(), "nr": l.stake.nr, "nc": l.stake.nc,
                });
                if let Some(a) = act {
                    row["act"] = a.name().into();
                }
                if let Some(late) = late {
                    row["wgc_late"] = late.into();
                }
                rows.push(row);
                let kind = if call.hide {
                    Some("stake_hide")
                } else if call.read {
                    Some("stake_read")
                } else if !event {
                    Some("stake_keep")
                } else {
                    None
                };
                if let Some(kind) = kind {
                    let r = Rect {
                        x: l.stake.x0 + img.origin.0,
                        y: l.stake.y0 + img.origin.1,
                        w: l.stake.nc as i32,
                        h: l.stake.nr as i32,
                    };
                    let rect = inp.shown.iter().find(|s| s.id == l.placement).map_or(r, |s| s.rect);
                    self.pending.push(Pending {
                        at: now,
                        ms,
                        kind,
                        gen: l.gen,
                        placement: l.placement,
                        hash: l.hash,
                        rect,
                    });
                }
            }
            if self.every {
                log_us += t_log.elapsed().as_secs_f32() * 1e6;
            }
            // 本体なら読み直して打ち直す。影では、その行を今の絵で打ち直す（同じ所で続けて同じ頼みを出さない）
            if call.read {
                replant.push(k);
            }
        }
        let loop_to = started.elapsed().as_secs_f32() * 1e6 - log_us;
        for row in rows {
            self.write(app, row);
        }
        // 杭が見つけたずれで、入れ物の横のずれと、その杭の下の帯の縦のずれを直す（地図の取り違えを、杭が正す）
        for (c, sib) in &sibling {
            let all: Vec<(f32, f32)> = sib.iter().map(|s| s.1).collect();
            self.disp.insert(*c, median(&all).0);
            if let Some(m) = self.maps.get_mut(c).filter(|m| m.fresh) {
                for i in 0..m.strips.len() {
                    let ys: Vec<(f32, f32)> = sib.iter().filter(|s| s.0.contains(&i)).map(|s| s.1).collect();
                    if !ys.is_empty() {
                        m.d[i] = median(&ys).1;
                    }
                }
            }
        }
        for (c, steps) in scroll {
            let mut dy: Vec<f32> = steps.iter().map(|s| s.1).collect();
            let mut dx: Vec<f32> = steps.iter().map(|s| s.0).collect();
            dy.sort_by(|a, b| a.total_cmp(b));
            dx.sort_by(|a, b| a.total_cmp(b));
            let row = serde_json::json!({
                "k": "scroll", "ms": ms, "f": img.id, "c": c, "n": steps.len(),
                "dx": (dx[dx.len() / 2] * 10.0).round() / 10.0, "dy": (dy[dy.len() / 2] * 10.0).round() / 10.0,
            });
            self.write(app, row);
        }
        for k in leaving {
            replant.push(k | LEAVE);
        }
        replant.sort_unstable_by_key(|k| k & !LEAVE);
        for k in replant.into_iter().rev() {
            if k & LEAVE != 0 {
                self.drop_live(k & !LEAVE, "leaving", app);
                continue;
            }
            let (pid, line) = (self.live[k].placement, self.live[k].line);
            self.drop_live(k, "read", app);
            if let Some(s) = inp.shown.iter().find(|s| s.id == pid) {
                if let Some(r) = s.lines.get(line) {
                    self.plant(&bgra, s, line, *r, s.hash, app);
                }
            }
        }
        // このコマで打った杭は、このコマの通しのずれ（横は入れ物の、縦は杭の下の帯の）を覚える。杭の無くなった入れ物は
        // 忘れる
        for l in self.live.iter_mut().filter(|l| l.base.is_none()) {
            if let Some(m) = self.maps.get_mut(&l.container) {
                let t0 = Instant::now();
                self.second.mapped += u32::from(m.refresh(&bgra, self.frames));
                self.second.map_us += t0.elapsed().as_secs_f32() * 1e6;
            }
            let bx = *self.disp.entry(l.container).or_insert(0.0);
            let by = self.maps.get(&l.container).and_then(|m| m.under(l.stake.x0, l.stake.x0 + l.stake.nc as i32));
            l.base = Some((bx, by.map_or(0.0, |u| u.1)));
        }
        let live: std::collections::HashSet<u64> = self.live.iter().map(|l| l.container).collect();
        self.disp.retain(|c, _| live.contains(c));
        self.extent.retain(|c, _| live.contains(c));
        self.maps.retain(|c, _| live.contains(c));
        let mut starts: Vec<serde_json::Value> = Vec::new();
        for (c, m) in self.maps.iter_mut() {
            if let Some((gap, rate)) = m.started.take() {
                starts.push(serde_json::json!({
                    "k": "move", "ms": ms, "f": img.id, "c": c, "cursor": cursor_c == Some(*c), "gap": gap,
                    "rate": (rate * 10.0).round() / 10.0,
                }));
            }
            m.prev = None;
            m.pending.fill(false);
            m.fresh = false;
        }
        for row in starts {
            self.write(app, row);
        }
        // 3 秒たった出来事の、その後
        let (due, keep): (Vec<Pending>, Vec<Pending>) =
            self.pending.drain(..).partition(|p| now.duration_since(p.at) >= AFTER);
        self.pending = keep;
        for p in due {
            let row = serde_json::json!({
                "k": "out", "ms": ms, "of_ms": p.ms, "kind": p.kind, "gen": p.gen, "p": p.placement,
                "what": outcome(&p, &inp.shown),
            });
            self.write(app, row);
        }
        // 突き合わせのために、杭の四角を取っておく（次のコマと比べる）
        if self.frames % AUDIT_EVERY == 0 {
            let crops = self
                .live
                .iter()
                .filter_map(|l| {
                    let (x0, y0, x1, y1) = l.stake.reads(4, l.search.centre(t), bgra.w, bgra.h);
                    let r = Rect { x: x0 as i32, y: y0 as i32, w: (x1 - x0) as i32, h: (y1 - y0) as i32 };
                    img.crop(Rect { x: r.x + img.origin.0, y: r.y + img.origin.1, ..r }).map(|px| (l.gen, r, px))
                })
                .collect();
            self.audit = Some((img.id, crops));
        }
        // 費用（この関数の全部。書き出しは別のスレッド）
        let us = started.elapsed().as_secs_f32() * 1e6 - log_us;
        self.last_us = us;
        self.second.frames += 1;
        self.second.cost_us.push(us);
        self.second.check_us.push(check_us);
        self.second.loop_at.push((loop_from, loop_to));
        self.costs.push(us);
        if now.duration_since(self.second_at) >= Duration::from_secs(1) {
            let s = std::mem::take(&mut self.second);
            let mut c = s.cost_us.clone();
            c.sort_by(|a, b| a.total_cmp(b));
            let q = |p: f32| c.get(((c.len().max(1) - 1) as f32 * p).round() as usize).copied().unwrap_or(0.0).round();
            let mut k = s.check_us.clone();
            k.sort_by(|a, b| a.total_cmp(b));
            let qk = |p: f32| k.get(((k.len().max(1) - 1) as f32 * p).round() as usize).copied().unwrap_or(0.0).round();
            let loop_at = {
                let mut a: Vec<f32> = s.loop_at.iter().map(|v| v.0).collect();
                let mut b: Vec<f32> = s.loop_at.iter().map(|v| v.1).collect();
                a.sort_by(|x, y| x.total_cmp(y));
                b.sort_by(|x, y| x.total_cmp(y));
                let at = |v: &Vec<f32>, p: f32| {
                    v.get(((v.len().max(1) - 1) as f32 * p).round() as usize).copied().unwrap_or(0.0).round()
                };
                [at(&a, 0.5), at(&a, 0.9), at(&b, 0.5), at(&b, 0.9)]
            };
            let row = serde_json::json!({
                "k": "sum", "ms": ms, "frames": s.frames, "stakes": self.live.len(), "checks": s.stakes,
                "checked": s.checked, "reused": s.reused, "refreshed": s.refreshed, "widened": s.widened,
                "deferred": s.deferred, "hinted": s.hinted, "cramped": s.cramped, "reused_wgc": s.reused_wgc, "reused_shift": s.reused_shift,
                "reused_sig": s.reused_sig, "chk_moved": s.chk_moved, "chk_unknown": s.chk_unknown,
                "chk_touched": s.chk_touched, "probes": s.probes, "leaving": s.leaving, "mapped": s.mapped,
                "searched": s.searched, "map_us": s.map_us.round(),
                "cursor_frames": s.cursor_frames, "lost": s.lost, "lost_cursor": s.lost_cursor,
                "src": s.src.iter().map(|(k, v)| (k.to_string(), serde_json::json!([v.0, v.1, v.2.round(), v.3]))).collect::<serde_json::Map<_, _>>(),
                "us": [q(0.5), q(0.9), q(1.0)], "check_us": [qk(0.5), qk(0.9), qk(1.0)],
                "loop_at": loop_at, "pending": self.pending.len(),
                "dropped_rows": self.log.as_ref().map_or(0, |l| l.dropped), "dropped_frames": std::mem::take(&mut self.dropped),
            });
            self.write(app, row);
            self.second_at = now;
        }
        if now.duration_since(self.cost_at) >= COST_EVERY && !self.costs.is_empty() {
            let mut c = std::mem::take(&mut self.costs);
            c.sort_by(|a, b| a.total_cmp(b));
            let q = |p: f32| c[((c.len() - 1) as f32 * p).round() as usize] / 1000.0;
            let detail = format!(
                "stake_ms={:.2}/{:.2}/{:.2} frames={} stakes={}",
                q(0.5),
                q(0.9),
                q(1.0),
                c.len(),
                self.live.len()
            );
            crate::trace::record(app, img.id, crate::trace::Stage::Change, "stake_cost", 0, "", None, detail);
            self.cost_at = now;
        }
    }
}

/// 影のスレッドとの受け渡し（待ち行列は 1 枠）。
struct Slot {
    job: Mutex<Option<Job>>,
    ready: Condvar,
    closed: AtomicBool,
}

/// 読み取りのスレッドの側: 渡す物を作って、影のスレッドへ送る。
pub struct Feeder {
    ledger: Ledger,
    slot: Option<Arc<Slot>>,
    back: Option<std::sync::mpsc::Receiver<Arc<crate::wgc::Frame>>>,
    last_sent: u64,
    last_read: Option<Instant>,
    reads: Vec<(u64, Option<u64>, bool, bool)>,
}

impl Default for Feeder {
    fn default() -> Self {
        Self::new()
    }
}

impl Feeder {
    pub fn new() -> Self {
        Feeder { ledger: Ledger::default(), slot: None, back: None, last_sent: 0, last_read: None, reads: Vec::new() }
    }

    /// この絵を送ったか（同じ絵は 2 度送らない）。
    pub fn seen(&self, id: u64) -> bool {
        id == self.last_sent
    }

    /// 窓全体の読み（OCR・K2）を頼んだ（読む間隔の記録。間は今の作りのまま変えない）。次の包みと一緒に送る。
    pub fn note_read(&mut self, early: bool, stable: bool) {
        let now = Instant::now();
        let gap = self.last_read.map(|t| now.duration_since(t).as_millis() as u64);
        self.last_read = Some(now);
        self.reads.push((ms_now(), gap, early, stable));
    }

    /// 影のスレッドが使い終えた絵（取り込みのバッファに戻す）。
    pub fn returned(&mut self) -> Vec<Arc<crate::wgc::Frame>> {
        self.back.as_ref().map(|b| b.try_iter().collect()).unwrap_or_default()
    }

    /// 1 フレームぶんを送る。文は指紋と字数にしてから渡す（影のスレッドへは持ち出さない）。
    #[allow(clippy::too_many_arguments)]
    pub fn send(
        &mut self,
        img: Arc<crate::wgc::Frame>,
        shown: &[ShownText],
        acts: Vec<(u64, SysAct)>,
        calm: Option<(Vec<bool>, usize, usize, (i32, i32), i32)>,
        app: &str,
        target: isize,
    ) {
        let (at, ms) = (Instant::now(), ms_now());
        let (shown, events) = self.ledger.diff(shown, at);
        self.last_sent = img.id;
        let job = Job {
            base: img.id.saturating_sub(1),
            dirty: img.dirty.clone(),
            map: events.into_iter().map(|e| (ms, img.id, e)).collect(),
            img,
            shown,
            acts,
            calm,
            app: app.to_string(),
            target,
            reads: std::mem::take(&mut self.reads),
            at,
            ms,
            dropped: 0,
            cursor: cursor_pos(),
        };
        let slot = match &self.slot {
            Some(s) => s.clone(),
            None => {
                let slot =
                    Arc::new(Slot { job: Mutex::new(None), ready: Condvar::new(), closed: AtomicBool::new(false) });
                let (tx, rx) = std::sync::mpsc::channel();
                let worker = slot.clone();
                let started = std::thread::Builder::new().name("stake-shadow".into()).spawn(move || run(worker, tx));
                if started.is_err() {
                    return;
                }
                self.slot = Some(slot.clone());
                self.back = Some(rx);
                slot
            }
        };
        let Ok(mut cur) = slot.job.lock() else { return };
        let mut job = job;
        if let Some(old) = cur.take() {
            job.absorb(old);
        }
        *cur = Some(job);
        slot.ready.notify_one();
    }
}

impl Drop for Feeder {
    fn drop(&mut self) {
        if let Some(s) = &self.slot {
            s.closed.store(true, Ordering::SeqCst);
            s.ready.notify_one();
        }
    }
}

/// 影のスレッド: 優先度を 1 段下げ、包みが来たら杭を確かめて記録を作る。使い終えた絵は返す。
fn run(slot: Arc<Slot>, back: std::sync::mpsc::Sender<Arc<crate::wgc::Frame>>) {
    unsafe {
        use windows::Win32::System::Threading::{GetCurrentThread, SetThreadPriority, THREAD_PRIORITY_BELOW_NORMAL};
        let _ = SetThreadPriority(GetCurrentThread(), THREAD_PRIORITY_BELOW_NORMAL);
    }
    let mut shadow = Shadow::new();
    loop {
        let job = {
            let Ok(mut cur) = slot.job.lock() else { return };
            loop {
                if let Some(j) = cur.take() {
                    break j;
                }
                if slot.closed.load(Ordering::SeqCst) {
                    return;
                }
                cur = match slot.ready.wait_timeout(cur, Duration::from_secs(1)) {
                    Ok((c, _)) => c,
                    Err(_) => return,
                };
            }
        };
        shadow.step(&job);
        let _ = back.send(job.img);
    }
}

/// 記録を書く係（別のスレッド）。行は溜めすぎたら捨てて、捨てた数を数える。
struct Log {
    tx: std::sync::mpsc::SyncSender<(String, String)>,
    dropped: u64,
}

impl Log {
    fn start() -> Log {
        let (tx, rx) = std::sync::mpsc::sync_channel::<(String, String)>(20_000);
        std::thread::Builder::new()
            .name("stake-log".into())
            .spawn(move || {
                let root = dir();
                let stamp = ms_now();
                let mut files: HashMap<String, Option<std::io::BufWriter<std::fs::File>>> = HashMap::new();
                let mut trimmed = Instant::now();
                let mut queue: VecDeque<(String, String)> = VecDeque::new();
                loop {
                    match rx.recv_timeout(Duration::from_secs(2)) {
                        Ok(r) => queue.push_back(r),
                        Err(std::sync::mpsc::RecvTimeoutError::Timeout) => {}
                        Err(std::sync::mpsc::RecvTimeoutError::Disconnected) => break,
                    }
                    while let Ok(r) = rx.try_recv() {
                        queue.push_back(r);
                    }
                    for (app, line) in queue.drain(..) {
                        let f = files.entry(app.clone()).or_insert_with(|| {
                            let dir = root.join(sanitize(&app));
                            let _ = std::fs::create_dir_all(&dir);
                            let path = dir.join(format!("{stamp}.jsonl"));
                            std::fs::OpenOptions::new()
                                .create(true)
                                .append(true)
                                .open(&path)
                                .ok()
                                .map(std::io::BufWriter::new)
                        });
                        if let Some(f) = f.as_mut() {
                            let _ = writeln!(f, "{line}");
                        }
                    }
                    for f in files.values_mut().flatten() {
                        let _ = f.flush();
                    }
                    if trimmed.elapsed() > Duration::from_secs(60) {
                        trimmed = Instant::now();
                        trim(&root);
                    }
                }
            })
            .ok();
        Log { tx, dropped: 0 }
    }

    fn send(&mut self, app: &str, line: String) {
        if self.tx.try_send((app.to_string(), line)).is_err() {
            self.dropped += 1;
        }
    }
}

fn sanitize(app: &str) -> String {
    app.chars().map(|c| if c.is_ascii_alphanumeric() || c == '.' || c == '-' || c == '_' { c } else { '_' }).collect()
}

/// 記録の置き場所（`kasane stakes report` が読む）。`%KASANE_HOME%\stakes`。試しの再生で本物の使用の記録と混ぜない
/// ときは、環境変数 KASANE_STAKE_LOG で置き場を変える。
pub fn dir() -> PathBuf {
    match std::env::var_os("KASANE_STAKE_LOG") {
        Some(p) => PathBuf::from(p),
        None => crate::panel::dir().join("stakes"),
    }
}

/// 貯めた記録が上限を超えていれば、古いファイルから消す。
fn trim(root: &std::path::Path) {
    let mut files: Vec<(std::time::SystemTime, u64, PathBuf)> = Vec::new();
    let Ok(apps) = std::fs::read_dir(root) else { return };
    for app in apps.flatten() {
        let Ok(entries) = std::fs::read_dir(app.path()) else { continue };
        for e in entries.flatten() {
            if let Ok(m) = e.metadata() {
                files.push((m.modified().unwrap_or(std::time::UNIX_EPOCH), m.len(), e.path()));
            }
        }
    }
    let mut total: u64 = files.iter().map(|f| f.1).sum();
    if total <= CAP_BYTES {
        return;
    }
    files.sort_by_key(|f| f.0);
    for (_, len, path) in files {
        if total <= CAP_BYTES * 9 / 10 {
            break;
        }
        if std::fs::remove_file(&path).is_ok() {
            total = total.saturating_sub(len);
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn a_split_or_joined_text_is_a_part() {
        assert!(part_of("Start the game now", "the game"));
        assert!(part_of("Start", "Start, the game"));
        assert!(!part_of("HP 12", "HP 13"));
        assert!(!part_of("", "a"));
    }

    #[test]
    fn edit_distance_counts_characters() {
        assert_eq!(edit_distance("HP 12", "HP 13"), 1);
        assert_eq!(edit_distance("abc", "abc"), 0);
        assert_eq!(edit_distance("", "ab"), 2);
        assert_eq!(edit_distance("kitten", "sitting"), 3);
    }

    fn shown(id: u64, text: &str, rect: Rect, paused: bool) -> Shown {
        let hash = crate::trace::fingerprint(text);
        Shown { id, hash, chars: text.chars().count(), rect, paused, container: 0, lines: vec![rect] }
    }

    #[test]
    fn outcomes_follow_the_same_placement_or_the_same_text() {
        let r = Rect { x: 10, y: 10, w: 100, h: 20 };
        let p = Pending {
            at: Instant::now(),
            ms: 0,
            kind: "stake_hide",
            gen: 1,
            placement: 7,
            hash: crate::trace::fingerprint("Start game"),
            rect: r,
        };
        assert_eq!(outcome(&p, &[shown(7, "Start game", r, false)]), "same_place");
        assert_eq!(outcome(&p, &[shown(7, "Start game", r, true)]), "hidden");
        assert_eq!(outcome(&p, &[shown(7, "Start game", Rect { y: 40, ..r }, false)]), "moved");
        assert_eq!(outcome(&p, &[shown(7, "Quit game", r, false)]), "other_text");
        // 読み直しで別の番号になったが、同じ所に同じ文 → 同じ所
        assert_eq!(outcome(&p, &[shown(9, "Start  game", r, false)]), "same_place");
        assert_eq!(outcome(&p, &[shown(9, "Start game", Rect { x: 300, ..r }, false)]), "moved");
        assert_eq!(outcome(&p, &[shown(9, "Options", r, false)]), "other_text");
        assert_eq!(outcome(&p, &[]), "gone");
    }

    /// 字もどき（明るい四角の並び）の 1 行を、暗い地に描いた BGRA の絵。`grow` 倍に横へ引き伸ばせる。
    fn page(w: usize, h: usize, seed: u64, grow: f32) -> Vec<u8> {
        let mut px = vec![0u8; w * h * 4];
        for p in px.chunks_exact_mut(4) {
            p.copy_from_slice(&[40, 40, 40, 255]);
        }
        let mut r = seed.wrapping_mul(6364136223846793005).wrapping_add(1442695040888963407);
        let mut next = |n: u64| {
            r = r.wrapping_mul(6364136223846793005).wrapping_add(1442695040888963407);
            ((r >> 33) % n) as i32
        };
        let (cx, cy) = (w as f32 / 2.0, 52.0);
        let mut x = 80;
        while x < 300 {
            let (gw, gh, gy) = (3 + next(8), 6 + next(10), 44 + next(4));
            for y in gy..gy + gh {
                for xx in x..x + gw {
                    let sx = (cx + (xx as f32 - cx) * grow).round() as usize;
                    let sy = (cy + (y as f32 - cy) * grow).round() as usize;
                    if sx < w && sy < h {
                        px[(sy * w + sx) * 4..(sy * w + sx) * 4 + 3].copy_from_slice(&[220, 220, 220]);
                    }
                }
            }
            x += gw + 2 + next(5);
        }
        px
    }

    #[test]
    fn a_stake_whose_read_bytes_are_unchanged_gives_the_same_reading() {
        // 指紋で確かめを飛ばした杭の答えは、確かめたときと同じ（読む四角の外をどう変えても）。拡大縮小を探したときは、
        // その余白まで読む四角に入る
        let (w, h) = (400usize, 120usize);
        let mut scaled = 0;
        for (seed, grow) in [(1u64, 1.0f32), (2, 1.0), (3, 1.02), (4, 1.03), (5, 1.04), (6, 1.05), (7, 1.06)] {
            let base = page(w, h, seed, 1.0);
            let stake = stake::plant_bgra(&Bgra { w, h, px: &base }, (70, 36, 310, 72)).expect("plant");
            let now = page(w, h, seed, grow);
            let img = Bgra { w, h, px: &now };
            let first = stake::check_bgra(&img, &stake, 4, (0, 0)).expect("check");
            scaled += usize::from(first.scale_searched);
            let c = cache_of(&img, &stake, (0, 0), first.clone());
            let (x0, y0, x1, y1) = c.rect;
            let mut r = seed;
            for trial in 0..40 {
                // 四角の外の画素を乱して、答えと指紋が変わらないこと
                let mut px = now.clone();
                for _ in 0..400 {
                    r = r.wrapping_mul(6364136223846793005).wrapping_add(1442695040888963407);
                    let (x, y) = (((r >> 20) % w as u64) as usize, ((r >> 40) % h as u64) as usize);
                    if (x0..x1).contains(&x) && (y0..y1).contains(&y) {
                        continue;
                    }
                    px[(y * w + x) * 4] = (r >> 8) as u8;
                    px[(y * w + x) * 4 + 1] = (r >> 16) as u8;
                }
                let img = Bgra { w, h, px: &px };
                assert_eq!(sig(&img, c.rect), c.sig, "trial {trial}");
                let again = stake::check_bgra(&img, &stake, 4, (0, 0)).expect("check");
                assert_eq!(format!("{again:?}"), format!("{first:?}"), "seed {seed} trial {trial}");
            }
            // 四角の中の 1 画素の 1 バイトでも違えば、指紋は違う（四隅と真ん中）
            for (x, y) in [(x0, y0), (x1 - 1, y0), (x0, y1 - 1), (x1 - 1, y1 - 1), ((x0 + x1) / 2, (y0 + y1) / 2)] {
                for b in 0..4 {
                    let mut px = now.clone();
                    px[(y * w + x) * 4 + b] ^= 1;
                    assert_ne!(sig(&Bgra { w, h, px: &px }, c.rect), c.sig, "{x} {y} {b}");
                }
            }
        }
        assert!(scaled >= 2, "scale searched in {scaled}");
    }

    /// 絵 `px` を (dx, dy) ずらした絵（はみ出た所は地の色）。
    fn moved(px: &[u8], w: usize, h: usize, dx: i32, dy: i32) -> Vec<u8> {
        let mut out = vec![0u8; px.len()];
        for p in out.chunks_exact_mut(4) {
            p.copy_from_slice(&[40, 40, 40, 255]);
        }
        for y in 0..h as i32 {
            for x in 0..w as i32 {
                let (sx, sy) = (x - dx, y - dy);
                if sx >= 0 && sy >= 0 && sx < w as i32 && sy < h as i32 {
                    let (a, b) = ((y as usize * w + x as usize) * 4, (sy as usize * w + sx as usize) * 4);
                    out[a..a + 4].copy_from_slice(&px[b..b + 4]);
                }
            }
        }
        out
    }

    #[test]
    fn a_stake_whose_bytes_moved_unchanged_gives_the_moved_reading() {
        // 読む四角のバイトがそっくり (dx, dy) 動いたなら、前の答えをずらした物は、そこで確かめた答えと同じ（位置は
        // 小数の丸めの差だけ）。四角の中が 1 バイトでも違えば使い回さない
        let (w, h) = (400usize, 120usize);
        for (seed, grow) in [(1u64, 1.0f32), (2, 1.0), (5, 1.04), (6, 1.05)] {
            let base = page(w, h, seed, 1.0);
            let stake = stake::plant_bgra(&Bgra { w, h, px: &base }, (70, 36, 310, 72)).expect("plant");
            let now = page(w, h, seed, grow);
            let first = stake::check_bgra(&Bgra { w, h, px: &now }, &stake, 4, (0, 0)).expect("check");
            let c = cache_of(&Bgra { w, h, px: &now }, &stake, (0, 0), first.clone());
            for (dx, dy) in [(0, 7), (0, -13), (5, 0), (-9, 11), (3, -2)] {
                let later = moved(&now, w, h, dx, dy);
                let img = Bgra { w, h, px: &later };
                let Some(n) = shifted(&img, &stake, &c, (dx, dy)) else {
                    // 余白まで読んだ杭は、ずらすと余白が絵の外へ出ることがある（そのときは使い回さない）
                    assert!(first.scale_searched, "seed {seed} ({dx}, {dy})");
                    continue;
                };
                let want = stake::check_bgra(&img, &stake, 4, (dx, dy)).expect("check");
                let got = &n.reading;
                let near = |a: f32, b: f32| (a - b).abs() < 1e-3;
                assert!(near(got.tx, want.tx) && near(got.ty, want.ty), "{got:?} {want:?}");
                assert!(near(got.dx, want.dx) && near(got.dy, want.dy), "{got:?} {want:?}");
                for (a, b) in got.segs.iter().zip(&want.segs) {
                    assert!(near(a.0, b.0) && near(a.1, b.1) && a.2 == b.2, "{a:?} {b:?}");
                }
                assert_eq!(
                    (got.rho, got.rx, got.ry, got.edge, got.how),
                    (want.rho, want.rx, want.ry, want.edge, want.how)
                );
                assert_eq!(
                    (got.scale, got.rot, got.c, got.r, got.psr),
                    (want.scale, want.rot, want.c, want.r, want.psr)
                );
                // 四角の中の 1 バイトが違えば使い回さない
                let (x0, y0, x1, y1) = n.rect;
                let mut px = later.clone();
                px[(((y0 + y1) / 2) * w + (x0 + x1) / 2) * 4] ^= 1;
                assert!(shifted(&Bgra { w, h, px: &px }, &stake, &c, (dx, dy)).is_none());
            }
        }
    }
}
