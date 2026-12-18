//! 遅れの記録（いつも）と、全力の設定（`all_out`）。
//!
//! 追尾（出している訳を、動いた字に付けていく）と描画（新しく読んだ字に訳を出す）のどちらが、どこで遅れているかを
//! 数え、15 秒ごとに判定の記録 `lag` に残す（数だけ）:
//! - 見張りの間隔（`tick`）: 読み取りのスレッドが UIA・OCR で止まっている間は、訳が字に付いていかない
//! - 絵の古さ（`age`）: 取り込みの絵が撮られてから、見張りで見るまで
//! - UIA・OCR（K2・R1 を含む）にかかった時間、OCR の間隔
//! - 動かした数・隠した数（動いた先が見つからずに隠した）
//! - 読んでから描くまで（`show`。訳を待つ時間を含む）
//!
//! 全力（設定 `all_out`）: この PC の
//! 力を使い切ってよいときの設定。見張り・読み直しの間隔を詰め、取り込みは毎フレーム、タイマーの刻みを 1 ms にし、
//! プロセスの優先度を上げる。
//!
//! 低遅延（設定 `low_latency`）: 全力のうえの段。文字が出てから訳が出るまでの遅れを縮めるためなら、CPU・GPU・NPU を
//! もっと使う。質を落とす近道（出きる前の文を読む・落ち着く前に描く）はしない。入りなら全力も入る。

use std::sync::atomic::{AtomicBool, Ordering};
use std::time::{Duration, Instant};

/// 集計の間隔
const EVERY: Duration = Duration::from_secs(15);

/// 今の時刻（QueryPerformanceCounter、100 ns 単位。WGC の SystemRelativeTime と同じ物差し）。
pub fn now_100ns() -> i64 {
    use windows::Win32::System::Performance::{QueryPerformanceCounter, QueryPerformanceFrequency};
    let (mut c, mut f) = (0i64, 0i64);
    unsafe {
        let _ = QueryPerformanceCounter(&mut c);
        let _ = QueryPerformanceFrequency(&mut f);
    }
    if f <= 0 {
        return 0;
    }
    (c as i128 * 10_000_000 / f as i128) as i64
}

static ALL_OUT: AtomicBool = AtomicBool::new(false);
static LOW_LATENCY: AtomicBool = AtomicBool::new(false);

/// 設定の速さを当てる（全力と低遅延。低遅延なら全力も入る）。
pub fn apply(o: &crate::panel::Options) {
    apply_all_out(o.all_out || o.low_latency);
    if LOW_LATENCY.swap(o.low_latency, Ordering::AcqRel) != o.low_latency {
        println!("低遅延の設定を{}", if o.low_latency { "入れました（遅れを縮めるために力を使います）" } else { "切りました" });
    }
}

/// 低遅延の設定が入っているか。
pub fn low_latency() -> bool {
    LOW_LATENCY.load(Ordering::Acquire)
}

/// 全力の設定を、プロセス全体に当てる（タイマーの刻み 1 ms・優先度「高」）。切れば戻す。変わったときだけ何かする。
pub fn apply_all_out(on: bool) {
    if ALL_OUT.swap(on, Ordering::AcqRel) == on {
        return;
    }
    use windows::Win32::Media::{timeBeginPeriod, timeEndPeriod};
    use windows::Win32::System::Threading::{
        GetCurrentProcess, SetPriorityClass, HIGH_PRIORITY_CLASS, NORMAL_PRIORITY_CLASS,
    };
    unsafe {
        if on {
            timeBeginPeriod(1);
            let _ = SetPriorityClass(GetCurrentProcess(), HIGH_PRIORITY_CLASS);
        } else {
            timeEndPeriod(1);
            let _ = SetPriorityClass(GetCurrentProcess(), NORMAL_PRIORITY_CLASS);
        }
    }
    println!(
        "全力の設定を{}",
        if on {
            "入れました（タイマー 1 ms・優先度 高・間隔を詰める）"
        } else {
            "切りました"
        }
    );
}

/// 全力の設定が入っているか。
pub fn all_out() -> bool {
    ALL_OUT.load(Ordering::Acquire)
}

/// 間隔: ふつうのときと全力のとき。
pub fn pick(normal: Duration, fast: Duration) -> Duration {
    if all_out() {
        fast
    } else {
        normal
    }
}

/// 15 秒ぶんの遅れの記録。
pub struct Lag {
    last_tick: Option<Instant>,
    ticks: Vec<f32>,
    ages: Vec<f32>,
    /// 撮ってからプールから取り出すまで・取り出してから読み終えるまで・撮ってから訳をずらす指示を出すまで（ms）
    wgc: Vec<f32>,
    readback: Vec<f32>,
    move_ages: Vec<f32>,
    uia: Vec<f32>,
    /// 入力欄とパスワード欄の問い合わせ（設定 `protect_inputs`）1 回の時間（ms）
    inputs: Vec<f32>,
    ocr: Vec<f32>,
    last_ocr: Option<Instant>,
    ocr_gaps: Vec<f32>,
    moves: u32,
    hides: u32,
    shows: Vec<f32>,
    /// 新しい絵を見た見張り 1 回にかかった時間（ms）と、見張りに使った時間の合計（ms。絵が無かった回も含む）
    work: Vec<f32>,
    busy_ms: f32,
    /// 描き手が頼みを残したまま描き終わらず、優先度を上げた回数（CPU が全部の論理コアで埋まっている）
    raised: u32,
    since: Instant,
}

impl Default for Lag {
    fn default() -> Self {
        Self::new()
    }
}

fn ms(d: Duration) -> f32 {
    d.as_secs_f32() * 1000.0
}

impl Lag {
    pub fn new() -> Self {
        Self {
            last_tick: None,
            ticks: Vec::new(),
            ages: Vec::new(),
            wgc: Vec::new(),
            readback: Vec::new(),
            move_ages: Vec::new(),
            uia: Vec::new(),
            inputs: Vec::new(),
            ocr: Vec::new(),
            last_ocr: None,
            ocr_gaps: Vec::new(),
            moves: 0,
            hides: 0,
            shows: Vec::new(),
            work: Vec::new(),
            busy_ms: 0.0,
            raised: 0,
            since: Instant::now(),
        }
    }

    /// 描き手が待たされたので、優先度を上げた。
    pub fn painter_raised(&mut self) {
        self.raised += 1;
    }

    /// 見張りを 1 回終えた（かかった時間 `d`、新しい絵を見た回か）。読み取りのスレッドが、訳を字に付けていく仕事に
    /// どれだけ使っているかを数える（1 フレームあたりと、時間に対する割合）。
    pub fn worked(&mut self, d: Duration, new_frame: bool) {
        self.busy_ms += ms(d);
        if new_frame {
            self.work.push(ms(d));
        }
    }

    /// 見張りを 1 回した。
    pub fn tick(&mut self) {
        let now = Instant::now();
        if let Some(t) = self.last_tick {
            self.ticks.push(ms(now - t));
        }
        self.last_tick = Some(now);
    }

    /// 見張りで新しい絵を見た（`time` は撮った時刻、`taken`・`read` はプールから取り出した・読み終えた時刻。
    /// どれも 100 ns 単位）。
    pub fn frame(&mut self, time: i64, taken: i64, read: i64) {
        if time > 0 {
            let ms = |a: i64, b: i64| (b - a) as f32 / 10_000.0;
            let ok = |v: f32| (0.0..10_000.0).contains(&v);
            let age = ms(time, now_100ns());
            if ok(age) {
                self.ages.push(age);
            }
            if taken > 0 && ok(ms(time, taken)) && ok(ms(taken, read)) {
                self.wgc.push(ms(time, taken));
                self.readback.push(ms(taken, read));
            }
        }
    }

    pub fn uia(&mut self, d: Duration) {
        self.uia.push(ms(d));
    }

    /// 入力欄とパスワード欄を問い合わせた（pipeline/inputs.rs）。
    pub fn inputs(&mut self, d: Duration) {
        self.inputs.push(ms(d));
    }

    /// OCR で読んだ（K2・R1 を含む時間）。
    pub fn ocr(&mut self, d: Duration) {
        let now = Instant::now();
        if let Some(t) = self.last_ocr {
            self.ocr_gaps.push(ms(now - t));
        }
        self.last_ocr = Some(now);
        self.ocr.push(ms(d));
    }

    /// 訳をずらす指示を出した（`time` はその元の絵を撮った時刻）。
    pub fn moved(&mut self, time: i64) {
        self.moves += 1;
        let age = (now_100ns() - time) as f32 / 10_000.0;
        if time > 0 && (0.0..10_000.0).contains(&age) {
            self.move_ages.push(age);
        }
    }

    pub fn hidden(&mut self) {
        self.hides += 1;
    }

    /// 訳を描いた（`read` ははじめて読んだ時刻）。
    pub fn shown(&mut self, read: Option<Instant>) {
        if let Some(t) = read {
            self.shows.push(ms(t.elapsed()));
        }
    }

    /// 集計の時間がたっていれば、記録に残す中身を返して数え直す（見張りの続きは持ち越す）。
    pub fn take_due(&mut self) -> Option<String> {
        if self.since.elapsed() < EVERY {
            return None;
        }
        self.take()
    }

    /// 集計の時間を待たずに、いまある分を返して数え直す（読み取りを終えるとき。短い試しでも記録が残るように）。
    pub fn take_final(&mut self) -> Option<String> {
        self.take()
    }

    fn take(&mut self) -> Option<String> {
        let out = (self.ticks.len() >= 20).then(|| self.summary());
        let (tick, ocr) = (self.last_tick, self.last_ocr);
        *self = Self::new();
        (self.last_tick, self.last_ocr) = (tick, ocr);
        out
    }

    fn summary(&mut self) -> String {
        // 50%・90% の点と最大
        let q = |v: &mut Vec<f32>| -> String {
            if v.is_empty() {
                return "-".into();
            }
            v.sort_by(f32::total_cmp);
            let at = |p: f32| v[((v.len() - 1) as f32 * p).round() as usize];
            format!("{:.0}/{:.0}/{:.0}", at(0.5), at(0.9), v[v.len() - 1])
        };
        // 見張りが 100 ms を超えて止まった時間の合計（訳が字に付いていかなかった時間）
        let stalled: f32 = self.ticks.iter().filter(|&&t| t > 100.0).sum();
        // 見張りに使った時間の割合（読み取りのスレッド 1 本のうち）
        let busy = self.busy_ms / (self.since.elapsed().as_secs_f32() * 1000.0).max(1.0) * 100.0;
        let frames = self.work.len();
        format!(
            "mode={} ticks={} tick_ms={} stalled_ms={stalled:.0} age_ms={} wgc_ms={} readback_ms={} move_age_ms={} \
             uia={} uia_ms={} inputs={} inputs_ms={} ocr={} ocr_ms={} ocr_gap_ms={} moves={} hides={} shows={} show_ms={} \
             frames={frames} work_ms={} busy={busy:.1}% painter_raised={}",
            if low_latency() {
                "low_latency"
            } else if all_out() {
                "all_out"
            } else {
                "normal"
            },
            self.ticks.len() + 1,
            q(&mut self.ticks),
            q(&mut self.ages),
            q(&mut self.wgc),
            q(&mut self.readback),
            q(&mut self.move_ages),
            self.uia.len(),
            q(&mut self.uia),
            self.inputs.len(),
            q(&mut self.inputs),
            self.ocr.len(),
            q(&mut self.ocr),
            q(&mut self.ocr_gaps),
            self.moves,
            self.hides,
            self.shows.len(),
            q(&mut self.shows),
            q(&mut self.work),
            self.raised
        )
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn the_summary_counts_stalls_and_quantiles() {
        let mut l = Lag::new();
        l.ticks = (0..19).map(|_| 25.0).chain([600.0]).collect();
        l.shows = vec![300.0, 900.0, 2000.0];
        let s = l.summary();
        assert!(s.contains("ticks=21"), "{s}");
        assert!(s.contains("tick_ms=25/25/600"), "{s}");
        assert!(s.contains("stalled_ms=600"), "{s}");
        assert!(s.contains("show_ms=900/2000/2000"), "{s}");
        assert!(s.contains("age_ms=-"), "{s}");
    }
}

/// 開発用（環境変数 `KASANE_TICK_DEBUG=ms`）: 1 回の処理の段ごとの時間を測り、全体が `ms` を超えたら出す。
pub struct Prof {
    start: Instant,
    last: Instant,
    marks: Vec<(&'static str, f32)>,
    min_ms: Option<f32>,
}

impl Prof {
    pub fn new() -> Self {
        static MIN: std::sync::OnceLock<Option<f32>> = std::sync::OnceLock::new();
        let min_ms = *MIN.get_or_init(|| std::env::var("KASANE_TICK_DEBUG").ok().and_then(|v| v.parse().ok()));
        let now = Instant::now();
        Self { start: now, last: now, marks: Vec::new(), min_ms }
    }

    pub fn mark(&mut self, name: &'static str) {
        if self.min_ms.is_some() {
            let now = Instant::now();
            self.marks.push((name, (now - self.last).as_secs_f32() * 1000.0));
            self.last = now;
        }
    }

    pub fn report(&self, what: &str) {
        let Some(min) = self.min_ms else { return };
        let total = self.start.elapsed().as_secs_f32() * 1000.0;
        if total >= min {
            let parts: Vec<String> =
                self.marks.iter().filter(|m| m.1 >= 1.0).map(|(n, ms)| format!("{n}={ms:.0}")).collect();
            eprintln!("[prof] {what} {total:.0} ms: {}", parts.join(" "));
        }
    }
}
