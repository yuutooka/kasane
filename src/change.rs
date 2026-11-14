//! 変化の段（M4）: 窓の絵のどこが変わったか。
//!
//! WGC が教えてくれる変わった所（DirtyRegions、wgc::Frame::dirty）を、動きの段（pipeline の watch）が
//! 「描いたときと比べ直す訳」を絞るのに使う。ここでは、その大きさの分布を数えて判定の記録に残す
//! （検出器の入力の小さい版 320x192 が要るかを決める材料: model-io-contract §9）。
//! 入力（ホイール・クリック・キー）を手がかりにするのは、読む計画（M7）で優先度に使うときに足す。
use std::time::{Duration, Instant};

use crate::geom::{clip, Rect};

/// 記録に残す間隔
const EVERY: Duration = Duration::from_secs(30);

/// 変わった所の大きさの集計。
pub struct Stats {
    since: Instant,
    frames: u32,
    /// 変わった所が分からなかった（取りこぼし・大きさが変わった・最初の 1 枚）フレーム
    unknown: u32,
    /// 変わった所が無かったフレーム
    empty: u32,
    /// フレームの変わった所の外接矩形が 320x192 に入る / 640x352 に入る / それより大きい
    union: [u32; 3],
    /// 矩形 1 つずつの同じ分け方
    rects: [u32; 3],
    /// フレームごとの変わった面積（窓の面積に対する割合。重なりは数え直さない）
    area: Vec<f32>,
}

impl Stats {
    pub fn new() -> Self {
        Stats { since: Instant::now(), frames: 0, unknown: 0, empty: 0, union: [0; 3], rects: [0; 3], area: Vec::new() }
    }

    /// 1 フレームの変わった所（画面の座標）を数える。`frame` は窓の絵の範囲。
    pub fn add(&mut self, dirty: Option<&[Rect]>, frame: Rect) {
        self.frames += 1;
        let Some(d) = dirty else {
            self.unknown += 1;
            return;
        };
        let d: Vec<Rect> = d.iter().map(|r| clip(*r, frame)).filter(|r| r.w > 0 && r.h > 0).collect();
        if d.is_empty() {
            self.empty += 1;
            return;
        }
        let u = d.iter().skip(1).fold(d[0], |u, r| crate::geom::union(u, *r));
        self.union[class(u)] += 1;
        for r in &d {
            self.rects[class(*r)] += 1;
        }
        let total: i64 = d.iter().map(|r| r.w as i64 * r.h as i64).sum();
        self.area.push((total as f32 / (frame.w as f32 * frame.h as f32).max(1.0)).min(1.0));
    }

    /// 集計の時間がたっていれば、記録に残す中身を返して数え直す（フレームが無ければ何も返さない）。
    pub fn take_due(&mut self) -> Option<String> {
        if self.since.elapsed() < EVERY {
            return None;
        }
        let out = (self.frames > 0).then(|| self.summary());
        *self = Stats::new();
        out
    }

    fn summary(&mut self) -> String {
        self.area.sort_by(|a, b| a.partial_cmp(b).unwrap());
        let q = |p: f32| {
            if self.area.is_empty() {
                0.0
            } else {
                self.area[((self.area.len() - 1) as f32 * p).round() as usize] * 100.0
            }
        };
        format!(
            "frames={} unknown={} empty={} union_320x192={} union_640x352={} union_bigger={} \
             rects_320x192={} rects_640x352={} rects_bigger={} area_p50={:.1}% area_p90={:.1}%",
            self.frames,
            self.unknown,
            self.empty,
            self.union[0],
            self.union[1],
            self.union[2],
            self.rects[0],
            self.rects[1],
            self.rects[2],
            q(0.5),
            q(0.9)
        )
    }
}

/// 升の変わりやすさの種類（architecture-next §25 の 1 つ目。今は記録だけ）。30 秒のうち、変わったフレームの割合で分ける。
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Kind {
    /// 1% 未満（固定の字・枠）
    Still,
    /// 1〜20%（同じ所で中身が変わる: 数・選んだ物の説明・時計。スクロールで時々動く所）
    Sometimes,
    /// 20〜60%（動き回る物・よく動くアニメ）
    Often,
    /// 60% 以上（動画・ゲームの動く背景）
    Always,
}

impl Kind {
    const ALL: [Kind; 4] = [Kind::Still, Kind::Sometimes, Kind::Often, Kind::Always];

    fn of(hits: u32, frames: u32) -> Kind {
        let r = hits as f32 / frames.max(1) as f32;
        if r < 0.01 {
            Kind::Still
        } else if r < 0.2 {
            Kind::Sometimes
        } else if r < 0.6 {
            Kind::Often
        } else {
            Kind::Always
        }
    }

    fn name(self) -> &'static str {
        match self {
            Kind::Still => "still",
            Kind::Sometimes => "sometimes",
            Kind::Often => "often",
            Kind::Always => "always",
        }
    }
}

/// 窓の升（`cell` px 角）ごとに、変わったフレームを数える（§25）。升の並びや窓の位置が変わったら数え直す。
pub struct CellMap {
    cell: i32,
    origin: (i32, i32),
    cols: usize,
    rows: usize,
    frames: u32,
    hits: Vec<u32>,
    since: Instant,
}

/// 記録に残す、種類ごとの割合を数えるのに要るフレームの数（少なければ割合が当てにならない）
const MIN_FRAMES: u32 = 20;
/// 変わりそう度の地図をまとめる間隔（窓に付けていた時間が短くても数がたまるよう、変化の大きさの集計より短い）
const MAP_EVERY: Duration = Duration::from_secs(15);

impl CellMap {
    pub fn new(cell: i32) -> Self {
        Self { cell, origin: (0, 0), cols: 0, rows: 0, frames: 0, hits: Vec::new(), since: Instant::now() }
    }

    /// 1 フレームの、升ごとの変わったか（`changed`、行の順。並びは `cols` x `rows`、窓の左上は画面の `origin`）。
    pub fn add(&mut self, changed: &[bool], cols: usize, rows: usize, origin: (i32, i32)) {
        if (cols, rows, origin) != (self.cols, self.rows, self.origin) || changed.len() != cols * rows {
            *self = Self { cols, rows, origin, hits: vec![0; cols * rows], ..Self::new(self.cell) };
            if changed.len() != cols * rows {
                return;
            }
        }
        self.frames += 1;
        for (h, c) in self.hits.iter_mut().zip(changed) {
            *h += u32::from(*c);
        }
    }

    /// 集計の時間がたったか。
    pub fn due(&self) -> bool {
        self.since.elapsed() >= MAP_EVERY
    }

    /// 集計の時間がたっていれば、記録に残す中身を返して数え直す。`text` は字のある所（画面の座標。訳・OCR の行）。
    /// 中身: 窓の升の種類ごとの割合と、字のある升の種類ごとの割合（字が、変わり続ける所の上にどれだけあるか）。
    pub fn take_due(&mut self, text: &[Rect]) -> Option<String> {
        if self.since.elapsed() < MAP_EVERY {
            return None;
        }
        let out = (self.frames >= MIN_FRAMES).then(|| self.summary(text));
        *self = Self { hits: vec![0; self.cols * self.rows], frames: 0, since: Instant::now(), ..*self };
        out
    }

    fn summary(&self, text: &[Rect]) -> String {
        let kinds: Vec<Kind> = self.hits.iter().map(|&h| Kind::of(h, self.frames)).collect();
        let mut under = vec![false; kinds.len()];
        for r in text {
            let (x0, y0) = (r.x - self.origin.0, r.y - self.origin.1);
            let col = |v: i32| (v.max(0) / self.cell).min(self.cols as i32 - 1) as usize;
            let row = |v: i32| (v.max(0) / self.cell).min(self.rows as i32 - 1) as usize;
            for y in row(y0)..=row(y0 + r.h - 1) {
                for x in col(x0)..=col(x0 + r.w - 1) {
                    under[y * self.cols + x] = true;
                }
            }
        }
        let share = |pick: &dyn Fn(usize) -> bool| {
            let n = (0..kinds.len()).filter(|&i| pick(i)).count().max(1) as f32;
            Kind::ALL
                .iter()
                .map(|k| {
                    let c = (0..kinds.len()).filter(|&i| pick(i) && kinds[i] == *k).count() as f32;
                    format!("{}={:.0}%", k.name(), c / n * 100.0)
                })
                .collect::<Vec<_>>()
                .join(" ")
        };
        format!(
            "frames={} cells={} window: {} text_cells={} text: {}",
            self.frames,
            kinds.len(),
            share(&|_| true),
            under.iter().filter(|u| **u).count(),
            share(&|i| under[i])
        )
    }
}

/// §26 A: 動きの地図（今は記録だけ）。毎フレームの間引いた灰色の絵（4 px ごと）で、升（4 x 4 画素 = 16 px）ごとに:
/// - 動きの強さ: 明暗の変化の大きさ（明るくなる・暗くなるの両方。ハエの T4/T5 の ON/OFF に当たる）を、少し前の値と混ぜて
///   持つ（漏れのある積分）。しばらく静かだった升が熱くなったら「動き出し」。
/// - 字のある升が熱くなったら、前の絵の中でいちばん合うずれを探す（8 x 8 画素の塊の照合、±6 画素 = ±24 px）。
///   ずれて合えば「動いた」、その場で合えば「その場」、どこにも合わなければ「変わった」（中身の入れ替わり・アニメ・字の
///   下の背景の変化）。字の動きと、中身の入れ替わりが、どれだけの割合かを数えて、読む所の決め方（§25）の材料にする。
pub struct MotionMap {
    cols: usize,
    rows: usize,
    /// 間引いた絵の幅・高さ
    tw: usize,
    th: usize,
    energy: Vec<f32>,
    /// 升が最後に熱かったときから数えたフレーム（動き出しを見るため）
    quiet: Vec<u16>,
    frames: u32,
    onsets_text: u32,
    onsets_other: u32,
    moved: u32,
    stayed: u32,
    changed: u32,
    /// 動いた升のずれ（px）
    shifts: Vec<f32>,
    since: Instant,
}

/// 動きの地図が、字のある熱い升 1 つをどう見たか（ずれは間引いた絵の画素。4 倍すると窓の px）。
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Motion {
    Moved(i32, i32),
    Stayed,
    Changed,
}

/// 升の明暗の変化（画素の差の平均）が、これを超えたら熱い
const HOT: f32 = 6.0;
/// これだけのフレーム静かだった升が熱くなったら、動き出し（25 ms ごとに見ているので、およそ 0.5 秒）
const QUIET_FRAMES: u16 = 10;
/// ずれを探す範囲（間引いた絵の画素。4 px ごとなので ±24 px）
const SEARCH: i32 = 6;
/// 塊が合ったとみなす画素の差の平均
const MATCH: f32 = 5.0;
/// 1 フレームでずれを探す升の上限（重くならないように）
const MAX_MATCH_CELLS: usize = 200;

impl MotionMap {
    pub fn new() -> Self {
        Self {
            cols: 0,
            rows: 0,
            tw: 0,
            th: 0,
            energy: Vec::new(),
            quiet: Vec::new(),
            frames: 0,
            onsets_text: 0,
            onsets_other: 0,
            moved: 0,
            stayed: 0,
            changed: 0,
            shifts: Vec::new(),
            since: Instant::now(),
        }
    }

    /// 前の絵 `prev` と今の絵 `now`（間引いた灰色、幅 `tw`・高さ `th`）を比べる。`text` は字のある升（行の順、
    /// `tw/4` x `th/4` を切り上げた並び）。大きさが変わったら数え直す。戻り値は、このフレームでずれを探した升（番号と
    /// 見立て。W1 と突き合わせる用）。
    pub fn add(&mut self, prev: &[u8], now: &[u8], tw: usize, th: usize, text: &[bool]) -> Vec<(usize, Motion)> {
        let (cols, rows) = (tw.div_ceil(4), th.div_ceil(4));
        let mut looked = Vec::new();
        if prev.len() != tw * th || now.len() != tw * th || text.len() != cols * rows {
            return looked;
        }
        if (cols, rows, tw, th) != (self.cols, self.rows, self.tw, self.th) {
            *self =
                Self { cols, rows, tw, th, energy: vec![0.0; cols * rows], quiet: vec![0; cols * rows], ..Self::new() };
        }
        self.frames += 1;
        let mut matched = 0;
        for cy in 0..rows {
            for cx in 0..cols {
                let i = cy * cols + cx;
                let (mut sum, mut n) = (0u32, 0u32);
                for y in cy * 4..(cy * 4 + 4).min(th) {
                    for x in cx * 4..(cx * 4 + 4).min(tw) {
                        sum += (now[y * tw + x] as i32 - prev[y * tw + x] as i32).unsigned_abs();
                        n += 1;
                    }
                }
                let e = sum as f32 / n.max(1) as f32;
                self.energy[i] = 0.5 * self.energy[i] + 0.5 * e;
                let hot = e > HOT;
                if hot && self.quiet[i] >= QUIET_FRAMES {
                    if text[i] {
                        self.onsets_text += 1;
                    } else {
                        self.onsets_other += 1;
                    }
                }
                self.quiet[i] = if hot { 0 } else { self.quiet[i].saturating_add(1) };
                if hot && text[i] && matched < MAX_MATCH_CELLS {
                    matched += 1;
                    let m = match best_shift(prev, now, tw, th, cx * 4, cy * 4) {
                        Some((0, 0)) => {
                            self.stayed += 1;
                            Motion::Stayed
                        }
                        Some((dx, dy)) => {
                            self.moved += 1;
                            self.shifts.push(4.0 * ((dx * dx + dy * dy) as f32).sqrt());
                            Motion::Moved(dx, dy)
                        }
                        None => {
                            self.changed += 1;
                            Motion::Changed
                        }
                    };
                    looked.push((i, m));
                }
            }
        }
        looked
    }

    /// 集計の時間がたったか。
    pub fn due(&self) -> bool {
        self.since.elapsed() >= MAP_EVERY
    }

    /// 集計の時間がたっていれば、記録に残す中身を返して数え直す。
    pub fn take_due(&mut self) -> Option<String> {
        if !self.due() {
            return None;
        }
        let out = (self.frames >= MIN_FRAMES).then(|| self.summary());
        let keep =
            (self.cols, self.rows, self.tw, self.th, std::mem::take(&mut self.energy), std::mem::take(&mut self.quiet));
        *self = Self::new();
        (self.cols, self.rows, self.tw, self.th, self.energy, self.quiet) = keep;
        out
    }

    fn summary(&mut self) -> String {
        self.shifts.sort_by(f32::total_cmp);
        let p50 = self.shifts.get(self.shifts.len() / 2).copied().unwrap_or(0.0);
        let looked = (self.moved + self.stayed + self.changed).max(1) as f32;
        format!(
            "frames={} onsets_text={} onsets_other={} text_hot={} moved={:.0}% stayed={:.0}% changed={:.0}% shift_p50={p50:.0}px",
            self.frames,
            self.onsets_text,
            self.onsets_other,
            self.moved + self.stayed + self.changed,
            self.moved as f32 / looked * 100.0,
            self.stayed as f32 / looked * 100.0,
            self.changed as f32 / looked * 100.0
        )
    }
}

impl Default for MotionMap {
    fn default() -> Self {
        Self::new()
    }
}

/// §26 B: 見る係 W1 の記録（開発用）。毎フレーム窓の全体を 320x192 に縮め、続いた 3 フレームを W1 に流して、変わり方を
/// 数える。同じフレームで動きの地図（A）がずれを探した升ごとに、同じ所の W1 の種類を突き合わせる（A の 動いた・その場・
/// 変わった × W1 の 5 種）。両方が「動いた」の升では、W1 のずれの大きさ / A のずれの大きさ（W1 は小さめに言う、
/// 取り決め §3 E）と、向きが合うか。
pub struct W1Feed {
    fit: Option<crate::k2::watcher::Fit>,
    /// 縮めたフレーム（古い順、3 つまで）と、最後に足した時刻・絵の番号
    frames: Vec<Vec<u8>>,
    last: Option<Instant>,
    last_id: u64,
    /// いちばん新しい絵の W1 の見立て（絵の番号と）。頼まれたときに 1 回だけ流す
    latest: Option<(u64, crate::k2::watcher::Watch)>,
    runs: u32,
    /// 検出器がほかで使われていて流せなかった回
    busy: u32,
    /// 1 回の時間（縮小 + W1 + 復号、ms）
    ms: Vec<f32>,
    /// W1 の字の升で、変わった物の種類（none を除く 4 種: moved・replaced・restyled・background）
    text_kinds: [u32; 4],
    text_cells: u64,
    moved_regions: u32,
    onsets: u32,
    /// 動いた字の塊のずれの大きさ（窓の px）
    moves: Vec<f32>,
    bg_moving: u64,
    bg_animated: u64,
    /// A（moved・stayed・changed）× W1（none・moved・replaced・restyled・background）
    vs: [[u32; 5]; 3],
    /// 両方「動いた」の升: W1 / A の大きさ、向きが合った数
    ratio: Vec<f32>,
    same_way: u32,
    since: Instant,
}

/// これより間があいたら、前のフレームを捨てる（W1 はフレームの間 25〜50 ms を想定）
const W1_GAP: Duration = Duration::from_millis(120);

impl W1Feed {
    pub fn new() -> Self {
        Self {
            fit: None,
            frames: Vec::new(),
            last: None,
            last_id: 0,
            latest: None,
            runs: 0,
            busy: 0,
            ms: Vec::new(),
            text_kinds: [0; 4],
            text_cells: 0,
            moved_regions: 0,
            onsets: 0,
            moves: Vec::new(),
            bg_moving: 0,
            bg_animated: 0,
            vs: [[0; 5]; 3],
            ratio: Vec::new(),
            same_way: 0,
            since: Instant::now(),
        }
    }

    /// 新しいフレーム（絵の番号 `id`、BGRA、幅 `w`・高さ `h`）を縮めて足す（3 つまで）。試験と道具用: 見張りは、
    /// 1 フレームに 1 回だけ縮めた絵を `push_small` で渡す（W1 の材料を貯める係と分け合う）。
    #[cfg(test)]
    pub fn push(&mut self, id: u64, bgra: &[u8], w: usize, h: usize) {
        use crate::k2::watcher::{self, Fit};
        let fit = Fit::of(w, h);
        self.push_small(id, fit, watcher::shrink(bgra, w, h, fit));
    }

    /// 縮めたフレーム（絵の番号 `id`、`watcher::Shrinker` の物）を足す（3 つまで）。
    pub fn push_small(&mut self, id: u64, fit: crate::k2::watcher::Fit, small: Vec<u8>) {
        if self.fit != Some(fit) || self.last.is_none_or(|t| t.elapsed() > W1_GAP) {
            self.frames.clear();
        }
        (self.fit, self.last, self.last_id) = (Some(fit), Some(Instant::now()), id);
        self.frames.push(small);
        if self.frames.len() > 3 {
            self.frames.remove(0);
        }
    }

    /// 絵の番号 `id`（いちばん新しく足した絵）の W1 の見立て。続いた 3 フレームがそろっていなければ・検出器が
    /// ほかで使われていれば None。同じ絵では 1 回だけ流す。
    pub fn watch(&mut self, id: u64) -> Option<&crate::k2::watcher::Watch> {
        use crate::k2::watcher;
        if self.latest.as_ref().is_some_and(|l| l.0 == id) {
            return self.latest.as_ref().map(|l| &l.1);
        }
        let fit = self.fit?;
        if self.last_id != id || self.frames.len() < 3 {
            return None;
        }
        let started = Instant::now();
        let mut input = watcher::input([&self.frames[0], &self.frames[1], &self.frames[2]]);
        let cells = match crate::k2::watch(&mut input) {
            Some(Ok(t)) => t.data,
            Some(Err(_)) | None => {
                self.busy += 1;
                return None;
            }
        };
        self.latest = Some((id, watcher::decode(&cells, (fit.cw, fit.ch), fit.scale)));
        self.ms.push(started.elapsed().as_secs_f32() * 1000.0);
        self.latest.as_ref().map(|l| &l.1)
    }

    /// W1 の見立てで、絵の番号 `id` の `r`（窓の絵の px）の字が落ち着いている（変わっていない・背景だけ）か。
    /// `all` なら箱の升が全部、そうでなければ面積の半分以上。見立てが無ければ None。
    pub fn calm(&mut self, id: u64, r: crate::geom::Rect, all: bool) -> Option<bool> {
        use crate::k2::watcher::{Kind, CELL};
        let seen = self.watch(id)?;
        let step = (CELL as f32 * seen.scale / 2.0).max(1.0);
        let (mut n, mut calm) = (0u32, 0u32);
        let mut y = r.y as f32 + step / 2.0;
        while y < (r.y + r.h) as f32 {
            let mut x = r.x as f32 + step / 2.0;
            while x < (r.x + r.w) as f32 {
                if let Some(c) = seen.cell_at(x, y) {
                    n += 1;
                    calm += u32::from(matches!(seen.kind[c], Kind::None | Kind::Background));
                }
                x += step;
            }
            y += step;
        }
        (n > 0).then_some(if all { calm == n } else { calm * 2 >= n })
    }

    /// 新しいフレームを足して W1 に流し、数える（開発用の記録）。`motions` は同じフレームの動きの地図の見立て
    /// （升は 16 px、横に `cols` 個）。
    #[cfg(test)]
    pub fn feed(&mut self, id: u64, bgra: &[u8], w: usize, h: usize, motions: &[(usize, Motion)], cols: usize) {
        self.push(id, bgra, w, h);
        self.tally(id, motions, cols);
    }

    /// いちばん新しく足した絵（番号 `id`）を W1 に流して、数える（開発用の記録）。
    pub fn tally(&mut self, id: u64, motions: &[(usize, Motion)], cols: usize) {
        if self.watch(id).is_none() {
            return;
        }
        let latest = self.latest.take();
        if let Some((_, seen)) = &latest {
            self.count(seen, motions, cols);
        }
        self.latest = latest;
    }

    /// W1 の 1 回の見立てを数え、動きの地図の見立て（`motions`、升は 16 px で横に `cols` 個）と突き合わせる。
    fn count(&mut self, seen: &crate::k2::watcher::Watch, motions: &[(usize, Motion)], cols: usize) {
        use crate::k2::watcher::Kind;
        self.runs += 1;
        for (i, k) in seen.kind.iter().enumerate() {
            if seen.text[i] {
                self.text_cells += 1;
                if *k != Kind::None {
                    self.text_kinds[*k as usize - 1] += 1;
                }
            }
        }
        for r in &seen.regions {
            self.onsets += u32::from(r.onset);
            if let Some(f) = r.flow {
                self.moved_regions += 1;
                self.moves.push(f[0].hypot(f[1]));
            }
        }
        self.bg_moving += seen.background.moving_cells as u64;
        self.bg_animated += seen.background.animated_cells as u64;
        for &(i, m) in motions {
            let (x, y) = (((i % cols) * 16 + 8) as f32, ((i / cols) * 16 + 8) as f32);
            let Some(c) = seen.cell_at(x, y) else { continue };
            let a = match m {
                Motion::Moved(..) => 0,
                Motion::Stayed => 1,
                Motion::Changed => 2,
            };
            self.vs[a][seen.kind[c] as usize] += 1;
            if let (Motion::Moved(dx, dy), Kind::Moved) = (m, seen.kind[c]) {
                let a = [4.0 * dx as f32, 4.0 * dy as f32];
                let b = seen.flow[c].map(|v| v * seen.scale);
                let (la, lb) = (a[0].hypot(a[1]), b[0].hypot(b[1]));
                if la > 0.0 {
                    self.ratio.push(lb / la);
                }
                if a[0] * b[0] + a[1] * b[1] > 0.5 * la * lb {
                    self.same_way += 1;
                }
            }
        }
    }

    /// 集計の時間がたっていれば、記録に残す中身を返して数え直す（フレームは持ち越す）。
    pub fn take_due(&mut self) -> Option<String> {
        if self.since.elapsed() < MAP_EVERY {
            return None;
        }
        let out = (self.runs >= MIN_FRAMES).then(|| self.summary());
        let keep = (self.fit, std::mem::take(&mut self.frames), self.last, self.last_id, self.latest.take());
        *self = Self::new();
        (self.fit, self.frames, self.last, self.last_id, self.latest) = keep;
        out
    }

    fn summary(&mut self) -> String {
        let p50 = |v: &mut Vec<f32>| {
            v.sort_by(f32::total_cmp);
            v.get(v.len() / 2).copied().unwrap_or(0.0)
        };
        let changed = self.text_kinds.iter().sum::<u32>().max(1) as f32;
        let pct = |n: u32| n as f32 / changed * 100.0;
        let row = |r: &[u32; 5]| r.iter().map(|n| n.to_string()).collect::<Vec<_>>().join("/");
        let runs = self.runs.max(1) as u64;
        format!(
            "runs={} busy={} ms_p50={:.1} text_cells={} text_changed={} moved={:.0}% replaced={:.0}% restyled={:.0}% \
             background={:.0}% moved_regions={} onsets={} move_p50={:.0}px bg_moving={} bg_animated={} \
             a_moved={} a_stayed={} a_changed={} ratio_p50={:.2} same_way={}",
            self.runs,
            self.busy,
            p50(&mut self.ms),
            self.text_cells / runs,
            changed as u32,
            pct(self.text_kinds[0]),
            pct(self.text_kinds[1]),
            pct(self.text_kinds[2]),
            pct(self.text_kinds[3]),
            self.moved_regions,
            self.onsets,
            p50(&mut self.moves),
            self.bg_moving / runs,
            self.bg_animated / runs,
            row(&self.vs[0]),
            row(&self.vs[1]),
            row(&self.vs[2]),
            p50(&mut self.ratio),
            self.same_way
        )
    }
}

impl Default for W1Feed {
    fn default() -> Self {
        Self::new()
    }
}

/// 今の絵の (x0, y0) の升の周り（8 x 8 画素）が、前の絵のどのずれでいちばん合うか（±`SEARCH` 画素）。
/// 合えば (dx, dy)（今の絵 = 前の絵を dx, dy ずらした物）。どこも `MATCH` より合わなければ None。
/// 同じくらい合うずれが 0 にもあれば、0 を選ぶ（動いていない字の上で、背景だけが少し変わった所）。
fn best_shift(prev: &[u8], now: &[u8], tw: usize, th: usize, x0: usize, y0: usize) -> Option<(i32, i32)> {
    let (bx, by) = (x0 as i32 - 2, y0 as i32 - 2);
    let inside = |x: i32, y: i32| x >= 0 && y >= 0 && (x as usize) < tw && (y as usize) < th;
    let sad = |dx: i32, dy: i32| -> Option<f32> {
        let (mut sum, mut n) = (0u32, 0u32);
        for y in by..by + 8 {
            for x in bx..bx + 8 {
                let (px, py) = (x - dx, y - dy);
                if !inside(x, y) || !inside(px, py) {
                    continue;
                }
                sum += (now[y as usize * tw + x as usize] as i32 - prev[py as usize * tw + px as usize] as i32)
                    .unsigned_abs();
                n += 1;
            }
        }
        (n >= 32).then(|| sum as f32 / n as f32)
    };
    let zero = sad(0, 0)?;
    let mut best = (zero, 0, 0);
    for dy in -SEARCH..=SEARCH {
        for dx in -SEARCH..=SEARCH {
            if let Some(s) = sad(dx, dy) {
                if s + 0.5 < best.0 {
                    best = (s, dx, dy);
                }
            }
        }
    }
    (best.0 <= MATCH).then_some((best.1, best.2))
}

/// 変わった升（`changed`、`cols` x `rows`、升は `cell` px）の、つながった塊ごとの外接矩形を 32 px 広げ、320x192 の
/// タイルで覆う枚数（§25: 変わった所だけを小さいタイルで読んだら何枚か。model-io-contract §9 の 32 px の余白）。
pub fn cover_tiles(changed: &[bool], cols: usize, rows: usize, cell: i32) -> usize {
    let mut seen = vec![false; changed.len()];
    let mut tiles = 0;
    for start in 0..changed.len() {
        if !changed[start] || seen[start] {
            continue;
        }
        seen[start] = true;
        let (mut stack, mut x0, mut y0, mut x1, mut y1) = (vec![start], usize::MAX, usize::MAX, 0, 0);
        while let Some(i) = stack.pop() {
            let (x, y) = (i % cols, i / cols);
            (x0, y0, x1, y1) = (x0.min(x), y0.min(y), x1.max(x), y1.max(y));
            for yy in y.saturating_sub(1)..=(y + 1).min(rows - 1) {
                for xx in x.saturating_sub(1)..=(x + 1).min(cols - 1) {
                    let j = yy * cols + xx;
                    if changed[j] && !seen[j] {
                        seen[j] = true;
                        stack.push(j);
                    }
                }
            }
        }
        let w = (x1 - x0 + 1) as i32 * cell + 64;
        let h = (y1 - y0 + 1) as i32 * cell + 64;
        tiles += (w as usize).div_ceil(320) * (h as usize).div_ceil(192);
    }
    tiles
}

/// 320x192 に入る（0）/ 640x352 に入る（1）/ それより大きい（2）。検出器の入力は横長なので、向きは変えない。
fn class(r: Rect) -> usize {
    if r.w <= 320 && r.h <= 192 {
        0
    } else if r.w <= 640 && r.h <= 352 {
        1
    } else {
        2
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn cells_are_sorted_by_how_often_they_change() {
        let mut m = CellMap::new(16);
        // 4 つの升: ずっと固定・10 回に 1 回・2 回に 1 回・いつも
        for f in 0..100 {
            m.add(&[false, f % 10 == 0, f % 2 == 0, true], 4, 1, (0, 0));
        }
        let kinds: Vec<Kind> = m.hits.iter().map(|&h| Kind::of(h, m.frames)).collect();
        assert_eq!(kinds, vec![Kind::Still, Kind::Sometimes, Kind::Often, Kind::Always]);
        // 字が 2 つ目と 4 つ目の升の上にある
        let t = m.summary(&[Rect { x: 16, y: 0, w: 10, h: 10 }, Rect { x: 50, y: 0, w: 10, h: 10 }]);
        assert!(t.contains("window: still=25% sometimes=25% often=25% always=25%"), "{t}");
        assert!(t.contains("text_cells=2 text: still=0% sometimes=50% often=0% always=50%"), "{t}");
        // 升の並びが変わったら数え直す
        m.add(&[true; 6], 3, 2, (0, 0));
        assert_eq!((m.frames, m.hits.len()), (1, 6));
    }

    /// 幅 64・高さ 32 の暗い絵に、(x, y) から 12 x 8 の模様の塊（字の代わり。塊と一緒に動き、繰り返さない）を描く。
    fn stripes(x: usize, y: usize, phase: usize) -> Vec<u8> {
        let mut px = vec![20u8; 64 * 32];
        for ry in 0..8 {
            for rx in 0..12 {
                let v = ((rx * 7 + ry * 13 + phase) * 37) % 101;
                px[(y + ry) * 64 + x + rx] = if v > 50 { 230 } else { 60 };
            }
        }
        px
    }

    #[test]
    fn text_that_moves_is_told_apart_from_text_that_changes() {
        let text = vec![true; 16 * 8];
        // 右へ 2 画素（8 px）動いた
        let mut m = MotionMap::new();
        m.add(&stripes(20, 12, 0), &stripes(22, 12, 0), 64, 32, &text);
        assert!(m.moved > 0 && m.changed == 0, "moved {} stayed {} changed {}", m.moved, m.stayed, m.changed);
        assert!(m.shifts.iter().all(|s| (*s - 8.0).abs() < 0.1), "{:?}", m.shifts);
        // その場で中身が入れ替わった（縞の位相が変わる）: ずれでは合わない所が出る
        let mut m = MotionMap::new();
        let mut other = stripes(20, 12, 0);
        for v in other.iter_mut().skip(12 * 64 + 20).step_by(5) {
            *v = 255 - *v;
        }
        m.add(&stripes(20, 12, 0), &other, 64, 32, &text);
        assert!(m.changed > 0, "moved {} stayed {} changed {}", m.moved, m.stayed, m.changed);
        // 動かない絵では何も熱くならない
        let mut m = MotionMap::new();
        m.add(&stripes(20, 12, 0), &stripes(20, 12, 0), 64, 32, &text);
        assert_eq!(m.moved + m.stayed + m.changed, 0);
    }

    #[test]
    fn a_cell_that_wakes_after_a_quiet_spell_is_an_onset() {
        let (mut m, still, text) = (MotionMap::new(), stripes(20, 12, 0), vec![false; 16 * 8]);
        for _ in 0..QUIET_FRAMES {
            m.add(&still, &still, 64, 32, &text);
        }
        m.add(&still, &stripes(22, 12, 0), 64, 32, &text);
        assert!(m.onsets_other > 0 && m.onsets_text == 0);
        // すぐ続けて動いても、もう動き出しではない
        let before = m.onsets_other;
        m.add(&stripes(22, 12, 0), &stripes(24, 12, 0), 64, 32, &text);
        assert_eq!(m.onsets_other, before);
    }

    #[test]
    fn w1_waits_for_three_frames_in_a_row() {
        let mut f = W1Feed::new();
        let px = vec![0u8; 64 * 32 * 4];
        f.feed(1, &px, 64, 32, &[], 4);
        f.feed(2, &px, 64, 32, &[], 4);
        assert_eq!((f.runs, f.busy), (0, 0));
        // 3 つ目で流す（試験では検出器が開いていないので、流せなかった回）
        f.feed(3, &px, 64, 32, &[], 4);
        assert_eq!((f.runs, f.busy), (0, 1));
        // 大きさが変わったら、3 つそろえ直す
        f.feed(4, &vec![0u8; 32 * 32 * 4], 32, 32, &[], 2);
        assert_eq!(f.busy, 1);
        // 前の絵の見立ては聞けない（いちばん新しく足した絵だけ）
        assert_eq!(f.calm(3, crate::geom::Rect { x: 0, y: 0, w: 8, h: 8 }, true), None);
    }

    #[test]
    fn w1_is_compared_with_the_motion_map_cell_by_cell() {
        use crate::k2::watcher::{Background, Kind, Watch, COLS, ROWS};
        // 窓の px = 入力の px × 2（640x384 の窓）。W1 の升 (2, 1) は窓の (32〜47, 16〜31)
        let n = COLS * ROWS;
        let mut seen = Watch {
            regions: Vec::new(),
            background: Background::default(),
            text: vec![false; n],
            kind: vec![Kind::None; n],
            flow: vec![[0.0, 0.0]; n],
            scale: 2.0,
        };
        let c = COLS + 2;
        (seen.text[c], seen.kind[c], seen.flow[c]) = (true, Kind::Moved, [3.0, 0.0]);
        // 動きの地図の升は 16 px、横に 40 個: (2, 1) の中心 (40, 24) は W1 の升 (2, 1)。右へ 2 画素 = 8 px 動いた
        let mut f = W1Feed::new();
        f.count(&seen, &[(40 + 2, Motion::Moved(2, 0)), (0, Motion::Changed)], 40);
        assert_eq!(f.vs[0], [0, 1, 0, 0, 0]);
        assert_eq!(f.vs[2], [1, 0, 0, 0, 0]);
        // W1 は 3 × 2 = 6 px と言い、A は 8 px: 0.75 倍、向きは同じ
        assert_eq!((f.ratio.clone(), f.same_way), (vec![0.75], 1));
        assert_eq!(f.text_kinds, [1, 0, 0, 0]);
    }

    #[test]
    fn changed_cells_are_covered_by_small_tiles() {
        // 120 x 75 升（1920x1200）のうち、離れた 2 か所（小さい数・ 1 行の文）が変わった
        let (cols, rows) = (120, 75);
        let mut c = vec![false; cols * rows];
        c[10 * cols + 10] = true;
        (20..60).for_each(|x| c[50 * cols + x] = true);
        // 1 つ目: 16+64 = 80 x 80 → 1 枚。2 つ目: 640+64 = 704 x 80 → 3 枚
        assert_eq!(cover_tiles(&c, cols, rows, 16), 4);
        assert_eq!(cover_tiles(&vec![false; cols * rows], cols, rows, 16), 0);
    }

    const FRAME: Rect = Rect { x: 100, y: 100, w: 1000, h: 800 };

    #[test]
    fn counts_the_sizes_of_what_changed() {
        let mut s = Stats::new();
        // 文字の入力欄（小さい）、2 つ離れた小さな所（外接矩形は大きい）、分からない、何も無い
        s.add(Some(&[Rect { x: 120, y: 120, w: 200, h: 20 }]), FRAME);
        s.add(Some(&[Rect { x: 120, y: 120, w: 50, h: 20 }, Rect { x: 900, y: 700, w: 50, h: 20 }]), FRAME);
        s.add(None, FRAME);
        s.add(Some(&[]), FRAME);
        let t = s.summary();
        assert!(t.contains("frames=4 unknown=1 empty=1"), "{t}");
        assert!(t.contains("union_320x192=1 union_640x352=0 union_bigger=1"), "{t}");
        assert!(t.contains("rects_320x192=3"), "{t}");
    }
}
