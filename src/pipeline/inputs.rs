//! 入力欄とパスワード欄を守る（設定 `protect_inputs`。docs/protect-inputs.md）。
//!
//! - UIA の軽い問い合わせ（`uia::Uia::inputs`: 矩形と種類だけ）の答えを、窓ごとに覚える。見張りの回では問い合わせない。
//! - 問い合わせ直すのは、はじめて・窓の大きさが変わった・入力の焦点が動いた・画面が変わった（1 秒か、1 回の時間の
//!   20 倍に 1 回まで）・何も無くても 5 秒（か 1 回の時間の 50 倍）ごと。重い窓ほど間をあける。
//! - 窓が動いただけなら、覚えた矩形を同じだけずらして使う。
//! - 答えが無い（まだ・失敗・古い）間は「分からない」。学習の組は、分からなければ保存しない。
//! - 問い合わせが答えない窓（失敗が続く・成功の答えが 3 秒届かない。固まったアプリや UIA を拒む窓）では、読み取りを
//!   止めたままにしない: 塗らずに読み、外へ送る翻訳器への依頼と学習の組だけ控える（`unreachable`）。成功すれば戻る。
//!
//! 時刻は呼ぶ側が渡す（試験で決まった時刻を使えるように）。

use std::time::{Duration, Instant};

use crate::geom::Rect;

/// 画面が変わったときに問い合わせ直す間の下限と、1 回の時間に対する倍率
const CHANGE_GAP: Duration = Duration::from_secs(1);
const CHANGE_TIMES: u32 = 20;
/// 何も変わらなくても問い合わせ直す間と、1 回の時間に対する倍率
const IDLE_GAP: Duration = Duration::from_secs(5);
const IDLE_TIMES: u32 = 50;
/// 焦点・大きさが変わったときでも、続けて問い合わせない間
const MIN_GAP: Duration = Duration::from_millis(200);
/// 成功の答えが無いまま、問い合わせが答えないとみなすまで（ふだんの 1 回は 8〜260 ms。docs/protect-inputs.md）
const GIVE_UP_AFTER: Duration = Duration::from_secs(3);
/// 続けてこの回数失敗したら、時間を待たずに答えないとみなす
const GIVE_UP_FAILS: u32 = 2;

/// 問い合わせたときの様子。
#[derive(Clone, Copy, Debug, PartialEq)]
struct Asked {
    at: Instant,
    frame: Rect,
    focus: isize,
}

/// 窓ごとの入力欄の覚え。
#[derive(Debug, Default)]
pub struct InputGuard {
    /// 覚えている矩形と種類（画面の座標。`answered` の窓の枠での位置）
    rects: Vec<(Rect, &'static str)>,
    /// いま問い合わせている（答え待ち）
    asked: Option<Asked>,
    /// 最後に答えが届いた問い合わせ（失敗も含む）と、それが成功したか・かかった時間
    answered: Option<(Asked, bool, Duration)>,
    /// 学習の組のために、間を待たずに問い合わせ直したい
    hurry: bool,
    /// 成功の答えが無いまま問い合わせ始めた時刻と、続けて失敗した回数（成功で消す）
    waiting_since: Option<Instant>,
    fails: u32,
    /// 測りの記録（問い合わせた回数・かかった時間の合計と最大）
    pub count: u32,
    pub total: Duration,
    pub max: Duration,
}

impl InputGuard {
    /// いま問い合わせるか（理由）。`changed_at` は窓の絵が最後に変わった時刻、`focus` は入力の焦点の目印
    /// （焦点の窓と、窓が前面か）。
    pub fn due(&self, now: Instant, frame: Rect, focus: isize, changed_at: Option<Instant>) -> Option<&'static str> {
        if self.asked.is_some() {
            return None;
        }
        let Some((last, ok, took)) = self.answered else { return Some("first") };
        let since = now.saturating_duration_since(last.at);
        if since < MIN_GAP {
            return None;
        }
        if (last.frame.w, last.frame.h) != (frame.w, frame.h) {
            return Some("resize");
        }
        if last.focus != focus {
            return Some("focus");
        }
        if self.hurry {
            return Some("learn");
        }
        if !ok && since >= CHANGE_GAP {
            return Some("retry");
        }
        if changed_at.is_some_and(|c| c > last.at) && since >= CHANGE_GAP.max(took * CHANGE_TIMES) {
            return Some("change");
        }
        (since >= IDLE_GAP.max(took * IDLE_TIMES)).then_some("idle")
    }

    /// 問い合わせを頼んだ。
    pub fn asked(&mut self, now: Instant, frame: Rect, focus: isize) {
        self.asked = Some(Asked { at: now, frame, focus });
        self.hurry = false;
        self.waiting_since.get_or_insert(now);
    }

    /// 答えが届いた（失敗なら覚えている矩形は捨てる: 古い矩形で守ったつもりにならない）。
    pub fn answer(&mut self, result: Result<Vec<(Rect, &'static str)>, String>, took: Duration) {
        let Some(asked) = self.asked.take() else { return };
        self.count += 1;
        self.total += took;
        self.max = self.max.max(took);
        let ok = result.is_ok();
        self.rects = result.unwrap_or_default();
        self.answered = Some((asked, ok, took));
        if ok {
            self.waiting_since = None;
            self.fails = 0;
        } else {
            self.fails += 1;
        }
    }

    /// 文字を読む UIA（設定 `uia`）が同じ物を読んだ: 問い合わせずに、その答えを覚える。
    pub fn answer_from_scan(&mut self, now: Instant, frame: Rect, focus: isize, masked: &[(Rect, &'static str)]) {
        self.rects = masked.to_vec();
        self.asked = None;
        self.hurry = false;
        self.answered = Some((Asked { at: now, frame, focus }, true, Duration::ZERO));
        self.waiting_since = None;
        self.fails = 0;
    }

    /// はじめの問い合わせの答えを待っている（届いたらすぐ読み直す）。
    pub fn first_pending(&self) -> bool {
        self.answered.is_none() && self.asked.is_some()
    }

    /// 覚えている矩形を、いまの窓の枠 `frame` での位置にして返す（窓が動いた分だけずらす）。
    pub fn rects(&self, frame: Rect) -> Vec<(Rect, &'static str)> {
        let Some((last, ..)) = self.answered else { return Vec::new() };
        let (dx, dy) = (frame.x - last.frame.x, frame.y - last.frame.y);
        self.rects.iter().map(|&(r, k)| (Rect { x: r.x + dx, y: r.y + dy, ..r }, k)).collect()
    }

    /// 窓の枠 `frame` で、塗る所が分かっているか: 答えが成功で、同じ大きさの窓で、そのあと絵が変わっていない。
    pub fn known(&self, frame: Rect, changed_at: Option<Instant>) -> bool {
        self.answered.is_some_and(|(last, ok, _)| {
            ok && (last.frame.w, last.frame.h) == (frame.w, frame.h) && changed_at.is_none_or(|c| c <= last.at)
        })
    }

    /// 問い合わせが答えない（続けて失敗した・成功の答えが無いまま 3 秒たった）。塗る所は分からないが、読み取りは止め
    /// ない（外へ送る翻訳器への依頼と学習の組は控える）。次に成功すれば false に戻る。
    pub fn unreachable(&self, now: Instant) -> bool {
        self.fails >= GIVE_UP_FAILS
            || self.waiting_since.is_some_and(|t| now.saturating_duration_since(t) >= GIVE_UP_AFTER)
    }

    /// 学習の組を残したいが、答えが古い: 次の回に、間を待たずに問い合わせ直す。
    pub fn hurry(&mut self) {
        self.hurry = true;
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn r(x: i32, y: i32, w: i32, h: i32) -> Rect {
        Rect { x, y, w, h }
    }

    #[test]
    fn asks_once_at_first_and_holds_the_first_read_until_answered() {
        let t0 = Instant::now();
        let frame = r(100, 100, 800, 600);
        let mut g = InputGuard::default();
        assert_eq!(g.due(t0, frame, 1, None), Some("first"));
        g.asked(t0, frame, 1);
        assert_eq!(g.due(t0 + Duration::from_millis(50), frame, 1, None), None);
        assert!(g.first_pending());
        assert!(!g.known(frame, None));
        // 時間切れは「入力欄なし」と区別し、再試行の成功を待つ。
        g.answer(Err("timeout".into()), Duration::from_millis(1600));
        assert!(!g.known(frame, None));
        g.asked(t0 + Duration::from_secs(2), frame, 1);
        g.answer(
            Ok(vec![(r(150, 200, 100, 20), "input"), (r(150, 240, 100, 20), "password")]),
            Duration::from_millis(3),
        );
        assert!(!g.first_pending());
        assert_eq!(g.count, 2);
        assert!(g.known(frame, None));
    }

    #[test]
    fn follows_the_window_and_forgets_on_failure() {
        let t0 = Instant::now();
        let frame = r(100, 100, 800, 600);
        let mut g = InputGuard::default();
        g.asked(t0, frame, 0);
        g.answer(Ok(vec![(r(150, 200, 100, 20), "password")]), Duration::from_millis(2));
        // 窓が動いただけ: 同じだけずらす
        let moved = r(130, 90, 800, 600);
        assert_eq!(g.rects(moved), vec![(r(180, 190, 100, 20), "password")]);
        assert!(g.known(moved, None));
        // 大きさが変わったら分からない（問い合わせ直す）
        let resized = r(100, 100, 900, 600);
        assert!(!g.known(resized, None));
        assert_eq!(g.due(t0 + Duration::from_millis(300), resized, 0, None), Some("resize"));
        // 失敗した答えでは守ったつもりにならない
        g.asked(t0 + Duration::from_millis(300), resized, 0);
        g.answer(Err("timeout".into()), Duration::from_millis(1500));
        assert!(g.rects(resized).is_empty());
        assert!(!g.known(resized, None));
        assert_eq!(g.due(t0 + Duration::from_millis(1400), resized, 0, None), Some("retry"));
    }

    #[test]
    fn asks_again_on_focus_change_and_at_a_low_rate() {
        let t0 = Instant::now();
        let frame = r(0, 0, 800, 600);
        let mut g = InputGuard::default();
        g.asked(t0, frame, 7);
        g.answer(Ok(Vec::new()), Duration::from_millis(2));
        let at = |ms: u64| t0 + Duration::from_millis(ms);
        // 変わらなければ 5 秒ごと
        assert_eq!(g.due(at(1000), frame, 7, None), None);
        assert_eq!(g.due(at(5000), frame, 7, None), Some("idle"));
        // 焦点が動いたら、すぐ（続けては問い合わせない）
        assert_eq!(g.due(at(100), frame, 8, None), None);
        assert_eq!(g.due(at(250), frame, 8, None), Some("focus"));
        // 画面が変わったら 1 秒に 1 回まで
        assert_eq!(g.due(at(500), frame, 7, Some(at(400))), None);
        assert_eq!(g.due(at(1000), frame, 7, Some(at(400))), Some("change"));
        // 前の答えより前の変化では問い合わせ直さない
        assert_eq!(g.due(at(1000), frame, 7, Some(t0)), None);
        // 学習の組を残したいとき
        g.hurry();
        assert_eq!(g.due(at(300), frame, 7, None), Some("learn"));
    }

    #[test]
    fn slow_windows_are_asked_less_often() {
        let t0 = Instant::now();
        let frame = r(0, 0, 800, 600);
        let mut g = InputGuard::default();
        g.asked(t0, frame, 0);
        g.answer(Ok(Vec::new()), Duration::from_millis(200));
        let at = |ms: u64| t0 + Duration::from_millis(ms);
        // 1 回 200 ms の窓: 変化では 4 秒、何も無ければ 10 秒あける
        assert_eq!(g.due(at(3000), frame, 0, Some(at(100))), None);
        assert_eq!(g.due(at(4000), frame, 0, Some(at(100))), Some("change"));
        assert_eq!(g.due(at(9000), frame, 0, None), None);
        assert_eq!(g.due(at(10_000), frame, 0, None), Some("idle"));
    }

    #[test]
    fn a_window_that_never_answers_is_not_held_forever() {
        let t0 = Instant::now();
        let frame = r(0, 0, 800, 600);
        let at = |ms: u64| t0 + Duration::from_millis(ms);
        // 答えが返らない（固まった窓で UIA の呼び出しが戻らない）: 3 秒で諦める
        let mut g = InputGuard::default();
        g.asked(t0, frame, 0);
        assert!(!g.unreachable(at(2900)));
        assert!(g.unreachable(at(3000)));
        assert!(!g.known(frame, None));
        // 失敗が続く（時間切れ・拒まれた）: 2 回目の失敗で諦める
        let mut g = InputGuard::default();
        g.asked(t0, frame, 0);
        g.answer(Err("timeout".into()), Duration::from_millis(30));
        assert!(!g.unreachable(at(30)));
        assert_eq!(g.due(at(1030), frame, 0, None), Some("retry"));
        g.asked(at(1030), frame, 0);
        g.answer(Err("timeout".into()), Duration::from_millis(30));
        assert!(g.unreachable(at(1060)));
        // 問い合わせは続け、成功したら元どおり塗る
        assert_eq!(g.due(at(2100), frame, 0, None), Some("retry"));
        g.asked(at(2100), frame, 0);
        g.answer(Ok(vec![(r(10, 10, 100, 20), "password")]), Duration::from_millis(5));
        assert!(!g.unreachable(at(2200)));
        assert!(g.known(frame, None));
    }

    #[test]
    fn slow_but_working_queries_are_not_given_up() {
        let t0 = Instant::now();
        let frame = r(0, 0, 800, 600);
        let at = |ms: u64| t0 + Duration::from_millis(ms);
        let mut g = InputGuard::default();
        // 1 回失敗しても、次が答えれば諦めない
        g.asked(t0, frame, 0);
        g.answer(Err("timeout".into()), Duration::from_millis(1500));
        g.asked(at(2600), frame, 0);
        g.answer(Ok(Vec::new()), Duration::from_millis(200));
        assert!(!g.unreachable(at(2800)));
        // 成功のあとの問い合わせ直しは、そこから数える（前の成功から 3 秒では諦めない）
        g.asked(at(10_000), frame, 0);
        assert!(!g.unreachable(at(10_500)));
        g.answer(Ok(Vec::new()), Duration::from_millis(400));
        assert!(!g.unreachable(at(20_000)));
        // 文字を読む UIA の答えでも戻る
        g.asked(at(30_000), frame, 0);
        assert!(g.unreachable(at(33_000)));
        g.answer_from_scan(at(33_100), frame, 0, &[]);
        assert!(!g.unreachable(at(33_100)));
    }

    #[test]
    fn a_change_after_the_answer_makes_the_mask_unknown_for_learning() {
        let t0 = Instant::now();
        let frame = r(0, 0, 800, 600);
        let mut g = InputGuard::default();
        assert!(!g.known(frame, None));
        g.asked(t0, frame, 0);
        g.answer(Ok(Vec::new()), Duration::from_millis(2));
        assert!(g.known(frame, Some(t0)));
        assert!(!g.known(frame, Some(t0 + Duration::from_millis(10))));
    }
}
