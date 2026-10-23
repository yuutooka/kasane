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
