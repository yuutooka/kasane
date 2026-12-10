//! 訳が動く字にどう付いていくかの、目に付く所の採点（`kasane bench motion` の「見え方」の行）。
//!
//! 字の位置と訳の位置を、決まった間隔で並べた記録（`Track`）から数える。
//!
//! - **等速の間の速さの揺れ**: 字が同じ速さで動いている間に、訳の 1 コマ（1/60 秒）の進みが、前のコマからどれだけ
//!   変わったか。字の 1 コマの進みに対する割合で出す。訳が字から一定だけ遅れていても、同じ速さで動いていれば 0。
//!   遅れは別の数（遅れ）で見る。先読みが観測のたびに追いつき直すと、ここが大きくなる（人には「がくがく」に見える）。
//!   字が向きを変える・動き出す・止まる所は、字の側の速さが変わっているので数えない。
//! - **止まり**: 字が止まったあとの訳の動き。行き過ぎの一部は避けられない。字が止まったことは、次の絵を撮って
//!   読むまで kasane には分からないので、遅れずに付いていく先読みは、その間に「速さ × 時間」だけ進む。そこで、
//!   kasane が止まりを知った時刻（訳を止めるつもりの所が、字の止まった所になった時刻）で行き過ぎを分け、知った後に
//!   さらに越えた分と、戻り方（落ち着くまでの時間・行ったり来たりの回数・戻る速さ）を見る。目に付くのは、行き過ぎの
//!   量より、速く跳ね戻る動きと、行ったり来たりの方。

/// 1 行ぶんの記録。
pub struct Track {
    /// 記録の間隔（秒）
    pub step_s: f32,
    /// 1 コマ（1/60 秒）ぶんの記録の数
    pub per_frame: usize,
    /// 字の位置
    pub src: Vec<(f32, f32)>,
    /// 訳の位置（字と同じ基準で、字にぴったり付いていれば `src` と同じ。見えていないなら None）
    pub ovl: Vec<Option<(f32, f32)>>,
    /// その時点で、訳を止めるつもりだった所（その時点までに決まった動きの行き着く先。同じ基準）。空なら使わない
    pub aim: Vec<Option<(f32, f32)>>,
}

/// 等速の間の速さの揺れ。
#[derive(Default)]
pub struct Judder {
    /// 訳の 1 コマの進みの、前のコマからの変わりを、字の 1 コマの進みで割った物（記録ごと）
    pub changes: Vec<f32>,
    /// 変わりが、字の 1 コマの進みの半分を超えていた時間（秒）
    pub over_s: f32,
    /// 字が等速で動いていて、訳が見えていた時間（秒）
    pub steady_s: f32,
}

impl Judder {
    pub fn add(&mut self, o: Judder) {
        self.changes.extend(o.changes);
        self.over_s += o.over_s;
        self.steady_s += o.steady_s;
    }
}

/// 字が止まった 1 回ぶんの、訳の動き。
pub struct Stop {
    /// 止まった時に、訳が字より動いていた向きに先にいた量（px。負 = 手前）
    pub lead: f32,
    /// 訳が止まった所を越えて進んだ最大（px。越えなければ 0）
    pub overshoot: f32,
    /// 止まってから、kasane が止まりを知るまで（秒）。見ていた間に知らなければ None
    pub know_s: Option<f32>,
    /// 知った時に、もう越えていた分（px。知らなければ `overshoot`）
    pub before_know: f32,
    /// 知った後に、さらに越えた分（px）
    pub after_know: f32,
    /// 字から 1 px 以内に落ち着くまで（秒）。見ていた間に落ち着かなければ None
    pub settle_s: Option<f32>,
    /// 動いていた向きに沿って、訳の向きが変わった回数（0 = 行って止まる、1 = 越えて戻る、2 以上 = 行ったり来たり）
    pub reversals: u32,
    /// 戻るときの最大の速さ（px/秒。戻らなければ 0）
    pub return_speed: f32,
}

/// 止まったとみなす、字が動かない長さ（秒）
const HOLD_S: f32 = 0.2;
/// 止まった後を見る長さの上限（秒）
const WATCH_S: f32 = 0.7;
/// 止まる前の動きの向きを測る長さ（秒）
const BEFORE_S: f32 = 0.1;
/// 向きが変わったとみなす、1 コマの進みの下限（px）
const DEADBAND: f32 = 0.1;
/// 等速とみなす、字の進みが同じだったコマの数（150 ms。訳が動き出しに付いていくまでの時間より長く）
const STEADY_FRAMES: usize = 9;
/// 目立つ速さの揺れ（字の 1 コマの進みに対する割合）
const NOTICEABLE: f32 = 0.5;
/// 止めるつもりの所が、字の止まった所と同じとみなす差（px）
const AIM_TOLERANCE: f32 = 1.5;

fn sub(a: (f32, f32), b: (f32, f32)) -> (f32, f32) {
    (a.0 - b.0, a.1 - b.1)
}

fn len(a: (f32, f32)) -> f32 {
    a.0.hypot(a.1)
}

fn dot(a: (f32, f32), b: (f32, f32)) -> f32 {
    a.0 * b.0 + a.1 * b.1
}

pub fn judder(t: &Track) -> Judder {
    let f = t.per_frame;
    let mut out = Judder::default();
    for i in (STEADY_FRAMES + 1) * f..t.src.len().min(t.ovl.len()) {
        let step = |k: usize| sub(t.src[k], t.src[k - f]);
        // 字が動いていて、ここ `STEADY_FRAMES` コマのどの進みも、その平均から 1 px 以内（字の位置は 1 px 単位に丸めて
        // あるので、2 と 3 が交互に来ても同じとみる）。止まっていた所から少しずつ速くなるのは等速ではない。動き出しに
        // 訳が遅れて動き出すのは、等速の間の揺れには数えない
        let total = (0..STEADY_FRAMES).fold((0.0, 0.0), |m, k| {
            let s = step(i - k * f);
            (m.0 + s.0, m.1 + s.1)
        });
        let mean = (total.0 / STEADY_FRAMES as f32, total.1 / STEADY_FRAMES as f32);
        let speed = len(mean);
        let steady = speed >= 0.5 && (0..STEADY_FRAMES).all(|k| len(sub(step(i - k * f), mean)) <= 1.0);
        let (true, Some(a), Some(b), Some(c)) = (steady, t.ovl[i], t.ovl[i - f], t.ovl[i - 2 * f]) else {
            continue;
        };
        let change = len(sub(sub(a, b), sub(b, c))) / speed;
        out.changes.push(change);
        out.steady_s += t.step_s;
        if change > NOTICEABLE {
            out.over_s += t.step_s;
        }
    }
    out
}

pub fn stops(t: &Track) -> Vec<Stop> {
    let n = t.src.len().min(t.ovl.len());
    let f = t.per_frame;
    let samples = |s: f32| (s / t.step_s).round() as usize;
    let (hold, watch, before) = (samples(HOLD_S), samples(WATCH_S), samples(BEFORE_S));
    let mut out = Vec::new();
    let mut s = 1;
    while s < n {
        // 字が最後に動いた所 s（そこから先は同じ位置）を探す
        if t.src[s] == t.src[s - 1] {
            s += 1;
            continue;
        }
        let mut end = s + 1;
        while end < n && t.src[end] == t.src[s] {
            end += 1;
        }
        let still = end - s;
        if still < hold || s < before {
            s = end;
            continue;
        }
        let moved = sub(t.src[s], t.src[s - before]);
        let end = end.min(s + watch);
        if len(moved) <= 0.0 || end <= s + f || t.ovl[s].is_none() {
            s += still;
            continue;
        }
        let d = (moved.0 / len(moved), moved.1 / len(moved));
        let err = |i: usize| t.ovl[i].map(|p| sub(p, t.src[i]));
        let along = |i: usize| err(i).map(|e| dot(e, d));
        let past = |i: usize| along(i).unwrap_or(0.0).max(0.0);
        // 訳の 1 コマの進み（動いていた向きに沿って）
        let v = |i: usize| match (t.ovl[i], t.ovl[i + f]) {
            (Some(a), Some(b)) => Some(dot(sub(b, a), d)),
            _ => None,
        };
        let lead = along(s).unwrap_or(0.0);
        let overshoot = (s..end).map(past).fold(0f32, f32::max);
        let know =
            (s..end.min(t.aim.len())).find(|&i| t.aim[i].is_some_and(|a| len(sub(a, t.src[s])) <= AIM_TOLERANCE));
        let (before_know, after_know) = match know {
            Some(k) => (past(k), (k..end).map(past).fold(0f32, f32::max) - past(k)),
            None => (overshoot, 0.0),
        };
        // 観測の終わりまで表示が続き、1 px 以内に収まった区間の先頭。
        let settle = match (s..end).rev().find(|&i| err(i).is_none_or(|e| len(e) > 1.0)) {
            None => Some(0),
            Some(i) if i + 1 < end => Some(i + 1 - s),
            Some(_) => None,
        };
        let (mut reversals, mut sign, mut back) = (0u32, 0f32, 0f32);
        for x in (s..end - f).filter_map(v) {
            if x.abs() < DEADBAND {
                continue;
            }
            if sign != 0.0 && x.signum() != sign {
                reversals += 1;
            }
            sign = x.signum();
            back = back.max(-x);
        }
        out.push(Stop {
            lead,
            overshoot,
            know_s: know.map(|k| (k - s) as f32 * t.step_s),
            before_know,
            after_know,
            settle_s: settle.map(|k| k as f32 * t.step_s),
            reversals,
            return_speed: back / (f as f32 * t.step_s),
        });
        s += still;
    }
    out
}

#[cfg(test)]
mod tests {
    use super::*;

    const STEP: f32 = 1.0 / 240.0;

    /// 字が 0.5 秒止まり、`speed` px/秒で 1 秒下へ動いて、0.7 秒止まる（1 px 単位に丸める）。訳の位置は
    /// `ovl(秒, 字の位置)`。止まってから `know` 秒たつと、kasane は止まりを知る（それまでは、止めるつもりの所が先にある）。
    fn track(speed: f32, know: f32, ovl: impl Fn(f32, f32) -> f32) -> Track {
        let n = (2.2 / STEP) as usize;
        let mut t = Track { step_s: STEP, per_frame: 4, src: Vec::new(), ovl: Vec::new(), aim: Vec::new() };
        for i in 0..n {
            let s = i as f32 * STEP;
            let y = (speed * (s - 0.5).clamp(0.0, 1.0)).round();
            t.src.push((0.0, y));
            t.ovl.push(Some((0.0, ovl(s, y))));
            t.aim.push(Some((0.0, if s < 1.5 + know { y + 20.0 } else { y })));
        }
        t
    }

    #[test]
    fn a_steady_lag_is_not_judder() {
        // 50 ms 遅れて、同じ速さで付いていく
        let t = track(160.0, 0.0, |s, _| 160.0 * (s - 0.55).clamp(0.0, 1.0));
        let j = judder(&t);
        assert!(j.steady_s > 0.8, "{}", j.steady_s);
        assert_eq!(j.over_s, 0.0);
        assert!(j.changes.iter().all(|c| *c < 0.01));
    }

    #[test]
    fn catching_up_at_each_observation_is_judder() {
        // 20 Hz の観測の間に 2 px 遅れ、観測のたびに 16 ms で追いつき直す（遅いときと速いときが交互に来る）
        let t = track(160.0, 0.0, |s, _| {
            let p = 160.0 * (s - 0.5).clamp(0.0, 1.0);
            let phase = (s - 0.5).rem_euclid(0.05);
            let behind = if phase < 0.034 { 2.0 * phase / 0.034 } else { 2.0 * (1.0 - (phase - 0.034) / 0.016) };
            if (0.5..1.5).contains(&s) {
                p - behind
            } else {
                p
            }
        });
        let j = judder(&t);
        assert!(j.over_s > 0.3 * j.steady_s, "{} / {}", j.over_s, j.steady_s);
        assert!(j.changes.iter().copied().fold(0.0, f32::max) > 1.0);
    }

    #[test]
    fn a_lagging_follower_stops_without_overshoot() {
        let t = track(160.0, 0.0, |s, _| 160.0 * (s - 0.6).clamp(0.0, 1.0));
        let st = stops(&t);
        assert_eq!(st.len(), 1);
        let s = &st[0];
        assert!((s.lead + 16.0).abs() < 1.0, "{}", s.lead);
        assert_eq!(s.overshoot, 0.0);
        assert_eq!((s.before_know, s.after_know), (0.0, 0.0));
        assert_eq!(s.reversals, 0);
        assert_eq!(s.return_speed, 0.0);
        assert!((s.settle_s.unwrap() - 0.1).abs() < 0.01, "{:?}", s.settle_s);
    }

    #[test]
    fn overshoot_is_split_at_the_moment_kasane_knows_of_the_stop() {
        // 字に遅れず付いていき、止まってから 60 ms は同じ速さで進む（ここで止まりを知る）。そのあと 40 ms で止まり
        // （さらに 3.2 px）、100 ms かけて戻る
        let t = track(160.0, 0.06, |s, y| {
            let after = s - 1.5;
            if after <= 0.0 {
                y
            } else if after <= 0.06 {
                y + 160.0 * after
            } else if after <= 0.1 {
                let u = after - 0.06;
                y + 9.6 + 160.0 * u - 2000.0 * u * u
            } else {
                y + 12.8 * (1.0 - ((after - 0.1) / 0.1).min(1.0))
            }
        });
        let s = &stops(&t)[0];
        assert!((s.overshoot - 12.8).abs() < 0.3, "{}", s.overshoot);
        assert!((s.know_s.unwrap() - 0.06).abs() < 0.01, "{:?}", s.know_s);
        assert!((s.before_know - 9.6).abs() < 0.8, "{}", s.before_know);
        assert!((s.after_know - 3.2).abs() < 0.8, "{}", s.after_know);
        assert_eq!(s.reversals, 1);
        assert!((s.return_speed - 128.0).abs() < 10.0, "{}", s.return_speed);
        assert!((s.settle_s.unwrap() - 0.2).abs() < 0.02, "{:?}", s.settle_s);
    }

    #[test]
    fn a_stop_kasane_never_learns_of_counts_as_not_known() {
        let mut t = track(160.0, 0.0, |s, y| y + 4.0 * ((s - 1.5) / 0.04).clamp(0.0, 1.0));
        t.aim.iter_mut().for_each(|a| *a = Some((0.0, 999.0)));
        let s = &stops(&t)[0];
        assert_eq!(s.know_s, None);
        assert!((s.before_know - 4.0).abs() < 0.1 && s.after_know == 0.0);
        assert_eq!(s.settle_s, None);
    }

    #[test]
    fn settling_requires_a_visible_return_to_the_stop() {
        let mut t = track(160.0, 0.0, |_, y| y + 4.0);
        let stop = t.src.iter().position(|p| p.1 == 160.0).unwrap();
        t.ovl[stop + 1..].fill(None);
        assert_eq!(stops(&t)[0].settle_s, None);
        let back = stop + 24;
        t.ovl[back..].fill(Some(t.src[stop]));
        assert_eq!(stops(&t)[0].settle_s, Some(24.0 * STEP));
    }

    #[test]
    fn back_and_forth_counts_each_turn() {
        // 止まった所のまわりで、10 Hz・振れ幅 4 px の減っていく揺れ
        let t = track(160.0, 0.0, |s, y| {
            let after = s - 1.5;
            if after <= 0.0 {
                y
            } else {
                y + 4.0 * (after * std::f32::consts::TAU * 10.0).sin() * (-after / 0.15).exp()
            }
        });
        let s = &stops(&t)[0];
        assert!(s.reversals >= 3, "{}", s.reversals);
        assert!(s.settle_s.is_some_and(|v| v > 0.15), "{:?}", s.settle_s);
    }
}
