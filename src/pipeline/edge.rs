
use std::time::Instant;

use super::{abs_of, area_of, Moving};
use crate::geom::{clip, Rect};
use crate::map::Placement;
use crate::overlay::{Cmd, Feeder};
use crate::trace::{self, Stage};

/// 端で切れた訳を、読めなくても残し、入れ物のずれで運び続ける長さ（手前の物の `COVER_KEEP` と同じ）。
pub(super) const EDGE_KEEP: std::time::Duration = std::time::Duration::from_secs(20);

/// この回の見張りで分かったこと（入れ物の見えている範囲ごと）。端の外の訳を運ぶか・隠すかを決める（`carry`）。
#[derive(Default)]
pub(super) struct Seen {
    /// 自分の画素で動いた先が分かって、ずらした訳の範囲とずらした量（入れ物ごとずらした分も。端の外の訳を
    /// 運んだ分は入れない）
    pub moved: Vec<(Rect, (i32, i32))>,
    /// 字が変わって見えた（動いた先を探した）訳の範囲
    pub changed: Vec<Rect>,
    /// この回にずらした・運んだ・隠した訳（あとで運び直さない）
    pub done: Vec<u64>,
}

/// 訳 `s` をずらしたあと: 元の文字の箱が見えている範囲の端の外にかかっていれば、入れ物のずれで運ぶ訳（`edge`）にし、
/// 全部が外なら隠す（`pause_edge`）。端の外へ出たので隠していた訳が、見える所へ戻ってきたら出す（読み直さない:
/// 入れ物のずれで運んできたので、そこにある字は描いたときの字）。全部が中に入ったら、ふだんの訳に戻す。
/// 手前の物に隠れた訳（切り抜いている・全部隠れた: 手前の物の扱い）と、ほかの理由で隠している訳は触らない。
pub(super) fn settle(feeder: &Feeder, s: &mut Placement, frame: Rect, bounds: Rect, app: &str, fno: u64) {
    if s.note || s.covered || s.cut.is_some() || (s.paused && s.edge.is_none()) {
        return;
    }
    let view = view_of(abs_of(clip(s.rel, s.region), frame), area_of(s, frame), bounds);
    match view {
        View::Inside => s.edge = None,
        View::Part | View::Out => {
            s.edge.get_or_insert_with(Instant::now);
        }
    }
    let hide = view == View::Out;
    if hide && !s.paused && feeder.send(Cmd::Pause { key: s.id, paused: true }) {
        trace::record(app, fno, Stage::Motion, "pause_edge", s.id, &s.text, Some(s.rel), String::new());
        s.paused = true;
        s.paused_at = Some(Instant::now());
    } else if !hide && s.paused && feeder.send(Cmd::Pause { key: s.id, paused: false }) {
        trace::record(app, fno, Stage::Motion, "resume_same", s.id, &s.text, Some(s.rel), "edge".into());
        s.paused = false;
        s.paused_at = None;
    }
}

/// 端の外の訳（`edge`）のうち、この回にずらしていない訳を、入れ物のずれで運ぶ: 同じ範囲の訳がそろって動いたら、
/// そのずれで（隠していても。全部出た訳が戻ってくる所を知るため）。動いた量がそろわない・字が変わって見えた訳が
/// あるのに動いた訳が無い・窓の縮めた絵が前の絵から 1% 以上変わった（`whole`）のに動いた訳が無いなら、入れ物の
/// ずれが分からないので、前どおり隠し（`leaving`）、運ぶのをやめる。止まっていれば、そのまま。隠した訳があれば true。
/// （変わった所の大きさ `dirty` は使わない: 動画・ゲームの窓は、止まっていても毎フレーム窓全体が変わったと言う）
pub(super) fn carry(
    feeder: &Feeder,
    placements: &mut [Placement],
    moved_now: &mut Vec<(Moving, f32)>,
    seen: &Seen,
    frame: Rect,
    bounds: Rect,
    whole: f32,
    at: i64,
    app: &str,
    fno: u64,
) -> bool {
    let mut hidden = false;
    for s in placements.iter_mut() {
        // 手前の物に隠れた訳は、手前の物の扱い（切り抜く所は窓の座標なので、ここでずらすと切り抜きがずれる）
        if s.edge.is_none() || s.note || s.cut.is_some() || s.occluded_at.is_some() || seen.done.contains(&s.id) {
            continue;
        }
        let (dx, dy) = match step(area_of(s, frame), seen, whole) {
            Step::Keep => continue,
            Step::Carry(d) => d,
            Step::Drop => {
                s.edge = None;
                if !s.paused && feeder.send(Cmd::Pause { key: s.id, paused: true }) {
                    trace::record(
                        app,
                        fno,
                        Stage::Motion,
                        "pause_changed",
                        s.id,
                        &s.text,
                        Some(s.rel),
                        "leaving".into(),
                    );
                    s.paused = true;
                    s.paused_at = Some(Instant::now());
                    hidden = true;
                }
                continue;
            }
        };
        if feeder.send(Cmd::Move { key: s.id, dx, dy, at }) {
            // 出している訳はふだんのずらしと同じ記録、全部出て隠している訳は運んだだけ（出さない）
            let code = if s.paused { "edge_carry" } else { "scroll_move" };
            trace::record(app, fno, Stage::Motion, code, s.id, &s.text, Some(s.rel), format!("dx={dx} dy={dy} edge"));
            carry_by(s, dx, dy);
            if !s.paused {
                moved_now.push((Moving::Key(s.id), (dx as f32).hypot(dy as f32)));
            }
            settle(feeder, s, frame, bounds, app, fno);
        }
    }
    hidden
}

/// 端の外の訳 `s` を入れ物のずれで運ぶ。隠している訳（全部が外）は、運んでも動いた文と数えない（`moved_at` を
/// 変えない）: 止まった文の読み直し（`stop_due`）は、動いていた訳が止まるのを待って読む。前は隠した訳を運ばず、
/// 隠した所で止まって見えたので、ページが止まりかけた所で 1 回読み、見出しの帯の下から出てきた行を早く出していた
/// （運び続けると読み直しが 0.2 秒遅れ、帯の下から出てきた行の訳が遅れた: layers の header）。
pub(super) fn carry_by(s: &mut Placement, dx: i32, dy: i32) {
    let still = s.moved_at;
    s.move_by(dx, dy);
    if s.paused {
        s.moved_at = still;
    }
}

/// 端の外の訳 1 つを、この回どうするか（`carry`）。
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(super) enum Step {
    /// 同じ範囲の訳がそろってこれだけ動いた: 運ぶ
    Carry((i32, i32)),
    /// 範囲が止まっている: そのまま
    Keep,
    /// 入れ物のずれが分からない: 隠して、運ぶのをやめる
    Drop,
}

/// 見えている範囲 `area` の端の外の訳を、この回に分かったこと `seen` と、窓の縮めた絵が前の絵から変わった割合
/// `whole` で、運ぶか（`carry` の決め方）。
pub(super) fn step(area: Rect, seen: &Seen, whole: f32) -> Step {
    let ds: Vec<(i32, i32)> = seen.moved.iter().filter(|(a, _)| *a == area).map(|&(_, d)| d).collect();
    if let Some(d) = consensus(&ds) {
        return Step::Carry(d);
    }
    if ds.is_empty() && !seen.changed.contains(&area) && whole < MOVED_DIFF {
        Step::Keep
    } else {
        Step::Drop
    }
}

/// 窓の縮めた絵が、前の絵からこれだけ変わったら、何かが動いた（ページのスクロールで 2〜6%。カーソルの点滅は 0.3% 未満）
const MOVED_DIFF: f32 = 0.01;

/// 文字の箱が、見えている範囲（入れ物の見えている範囲 `area` と絵 `bounds`）にどれだけ入っているか。
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(super) enum View {
    /// 全部入っている
    Inside,
    /// 一部が端の外（見えている所がある）
    Part,
    /// 全部が外
    Out,
}

/// 文字の箱 `at`（画面の座標）が、見えている範囲のどこにあるか。
pub(super) fn view_of(at: Rect, area: Rect, bounds: Rect) -> View {
    let v = clip(clip(at, area), bounds);
    if v.w <= 0 || v.h <= 0 {
        View::Out
    } else if v == at {
        View::Inside
    } else {
        View::Part
    }
}

/// 文字の箱 `at` の 1/4 以上が見えている範囲にある（見張りの `compare` が、見えている所で字を確かめられる）。
pub(super) fn checkable(at: Rect, area: Rect, bounds: Rect) -> bool {
    let v = clip(clip(at, area), bounds);
    v.w > 0 && v.h > 0 && i64::from(v.w * v.h) * 4 >= i64::from(at.w * at.h)
}

/// 運んできた所の近く（縦横 2 px まで）で、端にかかった訳の字がある所（文字の箱 `at` の、描いたときの画素 `sample`
/// と比べる）。見えている所が箱の 1/4 以上あれば、そこだけで比べる（`fit_at` は半分以上見えていなければ決めない）。
/// 入れ物のずれで運ぶ量は、端数の位置に描かれた字で 1 px 違うことがあり、たまると、止まってから今の所で字が合わず、
/// 自分の画素では探せないので隠していた。合う所が 2 px 以上離れて 2 つ以上ある（見えている所に字が少ない）なら決めない。
pub(super) fn fit_near(img: &crate::wgc::Frame, at: Rect, sample: &[u8], area: Rect) -> Option<(i32, i32)> {
    let fits = |d: (i32, i32), frac: (i32, i32)| {
        matches!(super::fit_at_share(img, at, sample, area, d, frac, 4), Some(Ok(())))
    };
    let ring = near_ring();
    let whole: Vec<(i32, i32)> = ring.iter().copied().filter(|&d| fits(d, (0, 0))).collect();
    if !whole.is_empty() {
        return pick_near(&whole);
    }
    // 1 px の所で、縦・横の端数の位置（隣との間の濃さ）も許す
    let half: Vec<(i32, i32)> = ring
        .iter()
        .copied()
        .filter(|d| d.0.abs().max(d.1.abs()) == 1)
        .filter(|&d| fits(d, (0, 1)) || fits(d, (1, 0)))
        .collect();
    pick_near(&half)
}

/// 縦横 2 px までのずれ（(0, 0) を除く）を、近い順に。
fn near_ring() -> Vec<(i32, i32)> {
    let mut v: Vec<(i32, i32)> =
        (-2..=2).flat_map(|x| (-2..=2).map(move |y| (x, y))).filter(|&d| d != (0, 0)).collect();
    v.sort_by_key(|&(x, y)| (x.abs() + y.abs(), x.abs().max(y.abs())));
    v
}

/// 合ったずれ `fits`（近い順）から 1 つ選ぶ: どれも最初のものと縦横 1 px 以内なら最初のもの。離れて合う所がある
/// （見えている所に字が少なく、どこでも合う）なら None。
pub(super) fn pick_near(fits: &[(i32, i32)]) -> Option<(i32, i32)> {
    let first = *fits.first()?;
    fits.iter().all(|&d| (d.0 - first.0).abs() <= 1 && (d.1 - first.1).abs() <= 1).then_some(first)
}

/// この回にずらした量（同じ入れ物の訳の）がそろっていれば、そのずれ（票のいちばん多いもの）。1 つも無い・
/// 縦横 1 px より大きく違うものがあれば None。
pub(super) fn consensus(moves: &[(i32, i32)]) -> Option<(i32, i32)> {
    let first = *moves.first()?;
    let near = |a: (i32, i32), b: (i32, i32)| (a.0 - b.0).abs() <= 1 && (a.1 - b.1).abs() <= 1;
    if !moves.iter().all(|&m| near(m, first)) {
        return None;
    }
    // 同じ数なら先のもの
    moves.iter().copied().rev().max_by_key(|d| moves.iter().filter(|e| *e == d).count())
}

/// OCR の読み `part` が、端で切れた訳の文 `whole` の、見えている所だけを読んだものか: 語が `whole` と同じ順に
/// 出てくる（間が飛んでもよい: 横の端で切れた段落は、行ごとに頭か終わりが欠ける）。端で切れた語は、語の後ろ・
/// 前の一部でもよい。読みの語の 3/4 以上は、語がそのまま合うこと。大文字・小文字と記号は見ない。
pub(super) fn fragment_of(part: &str, whole: &str) -> bool {
    let words = |t: &str| -> Vec<String> {
        t.split(|c: char| !c.is_alphanumeric()).filter(|w| !w.is_empty()).map(|w| w.to_lowercase()).collect()
    };
    let (p, w) = (words(part), words(whole));
    if p.is_empty() || p.iter().map(|x| x.chars().count()).sum::<usize>() < 3 {
        return false;
    }
    // 端で切れた語は、1 字多く・別の字に読むことがある（切れた所の 1 字）
    let cut_of = |x: &str, y: &str| {
        let n = x.chars().count();
        let shaved_front: String = x.chars().skip(1).collect();
        let shaved_back: String = x.chars().take(n.saturating_sub(1)).collect();
        y.ends_with(x) || y.starts_with(x) || (n > 2 && (y.ends_with(&shaved_front) || y.starts_with(&shaved_back)))
    };
    let (mut j, mut exact) = (0usize, 0usize);
    for x in &p {
        let Some(k) = (j..w.len()).find(|&k| w[k] == *x || cut_of(x, &w[k])) else { return false };
        exact += usize::from(w[k] == *x);
        j = k + 1;
    }
    exact * 4 >= p.len() * 3
}

#[cfg(test)]
mod tests {
    use super::*;

    const R: Rect = Rect { x: 100, y: 100, w: 400, h: 300 };

    #[test]
    fn where_a_box_is() {
        assert_eq!(view_of(Rect { x: 120, y: 120, w: 50, h: 20 }, R, R), View::Inside);
        assert_eq!(view_of(Rect { x: 120, y: 390, w: 50, h: 20 }, R, R), View::Part, "下の端にかかる");
        assert_eq!(view_of(Rect { x: 80, y: 120, w: 50, h: 20 }, R, R), View::Part, "左の端にかかる");
        assert_eq!(view_of(Rect { x: 120, y: 400, w: 50, h: 20 }, R, R), View::Out);
        let small = Rect { x: 100, y: 100, w: 300, h: 300 };
        assert_eq!(view_of(Rect { x: 380, y: 120, w: 50, h: 20 }, R, small), View::Part, "絵の端でも切れる");
        assert!(checkable(Rect { x: 120, y: 380, w: 50, h: 40 }, R, R), "半分見えている");
        assert!(!checkable(Rect { x: 120, y: 395, w: 50, h: 40 }, R, R), "1/8 しか見えていない");
    }

    #[test]
    fn near_fits_must_be_one_place() {
        assert_eq!(pick_near(&[]), None);
        assert_eq!(pick_near(&[(0, 1)]), Some((0, 1)));
        assert_eq!(pick_near(&[(0, 1), (1, 1), (0, 2)]), Some((0, 1)), "端数の位置で隣も合う");
        assert_eq!(pick_near(&[(0, -1), (0, 1)]), None, "上でも下でも合う: 字が少ない");
        assert_eq!(pick_near(&[(1, 0), (-2, 0)]), None);
        let ring = near_ring();
        assert_eq!(ring.len(), 24);
        assert!(ring[..4].iter().all(|d| d.0.abs() + d.1.abs() == 1), "1 px の所から: {ring:?}");
    }

    #[test]
    fn moves_that_agree() {
        assert_eq!(consensus(&[]), None);
        assert_eq!(consensus(&[(0, -30)]), Some((0, -30)));
        assert_eq!(consensus(&[(0, -30), (0, -31), (0, -30)]), Some((0, -30)), "1 px の違いは同じ動き");
        assert_eq!(consensus(&[(0, -30), (0, -40)]), None);
    }

    #[test]
    fn carry_only_while_the_page_moves_together() {
        let other = Rect { x: 0, y: 0, w: 50, h: 50 };
        let seen = |moved: Vec<(Rect, (i32, i32))>, changed: Vec<Rect>| Seen { moved, changed, done: Vec::new() };
        // ほかの訳がそろって動いた（別の範囲の動きは見ない）
        let s = seen(vec![(R, (0, -40)), (R, (0, -41)), (other, (5, 0))], vec![R]);
        assert_eq!(step(R, &s, 0.05), Step::Carry((0, -40)));
        // 動いた量がそろわない
        let s = seen(vec![(R, (0, -40)), (R, (0, 30))], vec![R]);
        assert_eq!(step(R, &s, 0.05), Step::Drop);
        // 字が変わって見えた訳があるのに、動いた訳が無い
        assert_eq!(step(R, &seen(vec![], vec![R]), 0.0), Step::Drop);
        // 止まっている（カーソルの点滅くらい）
        assert_eq!(step(R, &seen(vec![], vec![other]), 0.002), Step::Keep);
        // 絵が大きく変わったのに、確かめられた訳が無い（訳の無い所へスクロールした）
        assert_eq!(step(R, &seen(vec![], vec![]), 0.05), Step::Drop);
    }

    #[test]
    fn parts_of_a_paragraph_cut_at_an_edge() {
        let para =
            "Translations now follow text that scrolls inside a page, also when the page has a fixed bar on top.";
        // 上の端で切れた: 終わりの行だけ
        assert!(fragment_of("the page has a fixed bar on top.", para));
        // 左の端で切れた: 行ごとに頭が欠ける
        assert!(fragment_of(
            "ions now follow text that olls inside a page, also when page has a fixed bar on top.",
            para
        ));
        // 右の端で切れた: 行ごとに終わりが欠ける
        assert!(fragment_of("Translations now fol scrolls inside a pa the page has a fix", para));
        assert!(!fragment_of("Settings are saved when the panel closes.", para));
        assert!(!fragment_of("the bar on top has a fixed page", para), "順が違う");
        assert!(!fragment_of("x", para));
    }
}
