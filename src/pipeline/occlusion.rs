
use crate::geom::{clip, Rect};

/// 手前の物の判定。
#[derive(Clone, Copy, Debug, PartialEq)]
pub(super) enum Occlusion {
    /// 隠れていない（字が変わった・決められない）
    None,
    /// 字の一部が隠れた。切り抜く所（窓の枠からの相対。訳の描いた所の端まで伸ばしてある）
    Partial(Rect),
    /// 字が全部隠れた
    Full,
}

/// 字の画素とみなす、地との明るさの差
const INK_CONTRAST: i32 = 16;
/// 字を失った所で、元の字の画素のうち、今は手前の物の地の色（そこの画素の色の中央値から 40 以内）になっているものの
/// 割合がこれ以上なら、字は物の地に隠れた（物そのものに字があってもよい: ツールチップ・ドロップダウン）。字が残ったまま
/// 色だけ変わった（選んだ行の色が変わった）なら、元の字の所は物の地と違う色のまま
const COVERED_INK: f32 = 0.6;
/// 手前の物の色が、地と違うとみなす差（色ごとの差の大きい方）
const FOREIGN: f32 = 40.0;
/// 字の外の地の画素が、描いたときから平均でこれより変わっていれば、地が動いている
const GROUND_MOVES: f32 = 12.0;
/// 平らな色の物とみなす、物の色（中央値）からの差
const EVEN: f32 = 24.0;

#[derive(Clone, Copy, Default)]
struct Cell {
    /// 字の画素の数と、そのうち地との差を失った数
    ink: u32,
    lost: u32,
    /// 描いたときの地（字のほか）の色の平均（字のほかの画素が無ければ None）
    ground_then: Option<[f32; 3]>,
    /// 今の地（描いたときに字のほかだった画素）の色の平均
    ground_now: Option<[f32; 3]>,
    /// 描いたときと色が大きく違う画素の数と、画素の数
    changed: u32,
    pixels: u32,
    /// 字のほかの画素の、描いたときからの色の差（色ごとの差の大きい方）の和と、字のほかの画素の数
    ground_delta: f32,
    ground_pixels: u32,
}

#[derive(Clone, Copy, PartialEq)]
enum State {
    /// 字のあるますで、字が同じ
    Same,
    /// 字のあるますで、字を失った
    Gone,
    /// 字のあるますで、どちらとも言えない
    Unsure,
    /// 字の無います
    Empty,
}

fn luma(p: &[u8]) -> i32 {
    (p[0] as i32 * 29 + p[1] as i32 * 150 + p[2] as i32 * 77) >> 8
}

fn diff(a: [f32; 3], b: [f32; 3]) -> f32 {
    (0..3).map(|k| (a[k] - b[k]).abs()).fold(0.0, f32::max)
}

/// 元の文字の箱 `core`（`lines` 行）・訳を描いた所 `footprint`・取り込んだ範囲 `region` と、そこの描いたときの画素
/// `sample`（BGRA）と元の字の画素 `mask`、今の画素 `now`（`part` の所、BGRA）から、手前の物に隠されたかを決める。
/// `view` は入れ物の見えている所（その外は比べない）。座標はすべて窓の枠からの相対。
#[cfg(test)]
#[allow(clippy::too_many_arguments)]
fn occlusion(
    core: Rect,
    lines: usize,
    footprint: Rect,
    region: Rect,
    sample: &[u8],
    mask: &[u8],
    now: &[u8],
    part: Rect,
    view: Rect,
) -> Occlusion {
    judge(core, lines, footprint, region, sample, mask, now, part, view).unwrap_or(Occlusion::None)
}

/// `occlusion` と同じ。手前の物でないときは、その決め手（記録用）を返す。
#[allow(clippy::too_many_arguments)]
pub(super) fn judge(
    core: Rect,
    lines: usize,
    footprint: Rect,
    region: Rect,
    sample: &[u8],
    mask: &[u8],
    now: &[u8],
    part: Rect,
    view: Rect,
) -> Result<Occlusion, &'static str> {
    let n = (region.w * region.h) as usize;
    if region.w <= 0 || region.h <= 0 || sample.len() != n * 4 || mask.len() != n
        || now.len() != (part.w * part.h * 4) as usize
    {
        return Err("input");
    }
    let v = clip(clip(clip(core, view), part), region);
    if v.w <= 0 || v.h <= 0 || v.w * v.h * 2 < core.w * core.h {
        return Err("outside");
    }
    let em = core.h / lines.max(1) as i32;
    let size = (em / 3).clamp(4, 12);
    let (cols, rows) = (((v.w + size - 1) / size) as usize, ((v.h + size - 1) / size) as usize);
    let now_at = |x: i32, y: i32| (((y - part.y) * part.w + (x - part.x)) * 4) as usize;
    let then_at = |x: i32, y: i32| ((y - region.y) * region.w + (x - region.x)) as usize;

    // 地の明るさ（描いたとき・今）: ますの、描いたときに字でなかった画素の中央値（少なければ、まわり 3x3 のます）。
    // まわりで取ると、字と同じ暗さの物（濃い色の帯）が字の上だけにかぶったとき、今の地がまわりの明るい地になり、
    // 物の画素を「字が残っている」と見てしまう
    let block = |cx: usize, cy: usize| Rect {
        x: v.x + (cx as i32 - 1) * size,
        y: v.y + (cy as i32 - 1) * size,
        w: 3 * size,
        h: 3 * size,
    };
    // ますごとに作り直さず使い回す。中央値は並べ替えずに選ぶ（同じ値: 2026-12-11、字の多いページで判定 1 回に数 ms）
    let (mut a, mut b) = (Vec::new(), Vec::new());
    let mut medians = |r: Rect| -> Option<(i32, i32)> {
        let r = clip(r, v);
        a.clear();
        b.clear();
        for y in r.y..r.y + r.h {
            for x in r.x..r.x + r.w {
                let j = then_at(x, y);
                if mask[j] == 0 {
                    a.push(luma(&sample[j * 4..j * 4 + 3]));
                    let i = now_at(x, y);
                    b.push(luma(&now[i..i + 3]));
                }
            }
        }
        if a.len() < 8 {
            return None;
        }
        let (ma, mb) = (a.len() / 2, b.len() / 2);
        Some((*a.select_nth_unstable(ma).1, *b.select_nth_unstable(mb).1))
    };

    let mut cells = vec![Cell::default(); cols * rows];
    for cy in 0..rows {
        for cx in 0..cols {
            let r = clip(Rect { x: v.x + cx as i32 * size, y: v.y + cy as i32 * size, w: size, h: size }, v);
            let bg = medians(r).or_else(|| medians(block(cx, cy)));
            let cell = &mut cells[cy * cols + cx];
            let (mut gt, mut gn, mut gcount) = ([0f32; 3], [0f32; 3], 0u32);
            for y in r.y..r.y + r.h {
                for x in r.x..r.x + r.w {
                    let (i, j) = (now_at(x, y), then_at(x, y));
                    let (p, q) = (&now[i..i + 3], &sample[j * 4..j * 4 + 3]);
                    cell.pixels += 1;
                    cell.changed += u32::from((0..3).any(|k| (p[k] as i32 - q[k] as i32).abs() > 40));
                    if mask[j] == 0 {
                        gcount += 1;
                        cell.ground_pixels += 1;
                        cell.ground_delta += (0..3).map(|k| (p[k] as i32 - q[k] as i32).abs()).max().unwrap_or(0) as f32;
                        for k in 0..3 {
                            gt[k] += q[k] as f32;
                            gn[k] += p[k] as f32;
                        }
                        continue;
                    }
                    let Some((bg_then, bg_now)) = bg else { continue };
                    let then = luma(q) - bg_then;
                    if then.abs() < INK_CONTRAST {
                        continue;
                    }
                    cell.ink += 1;
                    let now_d = luma(p) - bg_now;
                    cell.lost += u32::from(now_d * then.signum() * 2 < then.abs());
                }
            }
            if gcount > 0 {
                cell.ground_then = Some(gt.map(|c| c / gcount as f32));
                cell.ground_now = Some(gn.map(|c| c / gcount as f32));
            }
        }
    }
    let min_ink = ((size * size) as u32 * 3 / 100).max(4);
    let state = |c: &Cell| {
        if c.ink < min_ink {
            State::Empty
        } else if c.lost * 4 <= c.ink {
            State::Same
        } else if c.lost * 10 >= c.ink * 6 {
            State::Gone
        } else {
            State::Unsure
        }
    };
    let states: Vec<State> = cells.iter().map(state).collect();
    let at = |cx: usize, cy: usize| states[cy * cols + cx];
    let all_cells = || (0..rows).flat_map(move |cy| (0..cols).map(move |cx| (cx, cy)));
    let count = |s: State| states.iter().filter(|&&t| t == s).count();
    let (same, gone) = (count(State::Same), count(State::Gone));
    let text = same + gone + count(State::Unsure);
    if text < 4 || gone == 0 {
        return Err("few_cells");
    }
    // 字を失ったますを囲む四角（ます）。手前の物の縁にかかったます（どちらとも言えない）は、その 1 つ外まで許す
    let bbox = |pick: &dyn Fn(usize, usize) -> bool| {
        let (mut x0, mut y0, mut x1, mut y1) = (cols, rows, 0, 0);
        for (cx, cy) in all_cells() {
            if pick(cx, cy) {
                (x0, y0, x1, y1) = (x0.min(cx), y0.min(cy), x1.max(cx + 1), y1.max(cy + 1));
            }
        }
        (x0, y0, x1, y1)
    };
    // 手前の物は、箱の縁から入ってくる 1 つのかたまり: 字を失った・どちらとも言えないますのつながり（上下左右）の
    // うち、字を失ったますを含み、箱の縁に届くものだけを物とみなす。ほかの所でたまたま変わったます（動画の圧縮・
    // 半透明の地の揺れ）は数えるだけ（多すぎれば物ではない）
    // 字の無います（字と字の間・字の上下の空き）も、色が大きく変わっていれば物の下: つながりに入れる（入れないと、
    // 字の間の空きで物のかたまりが切れ、箱の縁に届かない切れ端になる）
    let lost = |cx: usize, cy: usize| match at(cx, cy) {
        State::Gone | State::Unsure => true,
        State::Empty => {
            let c = &cells[cy * cols + cx];
            c.pixels > 0 && c.changed * 2 >= c.pixels
        }
        State::Same => false,
    };
    let mut part_of = vec![usize::MAX; cols * rows];
    let mut keep = vec![false; cols * rows];
    for (sx, sy) in all_cells() {
        if !lost(sx, sy) || part_of[sy * cols + sx] != usize::MAX {
            continue;
        }
        let id = sy * cols + sx;
        let (mut stack, mut members, mut has_gone, mut edge) = (vec![(sx, sy)], Vec::new(), false, false);
        part_of[id] = id;
        while let Some((cx, cy)) = stack.pop() {
            members.push(cy * cols + cx);
            has_gone |= at(cx, cy) == State::Gone;
            edge |= cx == 0 || cy == 0 || cx + 1 == cols || cy + 1 == rows;
            let mut next = |nx: usize, ny: usize| {
                if lost(nx, ny) && part_of[ny * cols + nx] == usize::MAX {
                    part_of[ny * cols + nx] = id;
                    stack.push((nx, ny));
                }
            };
            if cx > 0 { next(cx - 1, cy); }
            if cy > 0 { next(cx, cy - 1); }
            if cx + 1 < cols { next(cx + 1, cy); }
            if cy + 1 < rows { next(cx, cy + 1); }
        }
        if has_gone && edge {
            for m in members {
                keep[m] = true;
            }
        }
    }
    let kept = |cx: usize, cy: usize| keep[cy * cols + cx];
    let stray = all_cells()
        .filter(|&(cx, cy)| matches!(at(cx, cy), State::Gone | State::Unsure) && !kept(cx, cy))
        .count();
    if stray * 10 > text {
        return Err("stray");
    }
    let (x0, y0, x1, y1) = bbox(&|cx, cy| kept(cx, cy));
    if x1 <= x0 {
        return Err("no_edge");
    }
    let (gx0, gy0, gx1, gy1) = bbox(&|cx, cy| kept(cx, cy) && at(cx, cy) == State::Gone);
    let mean = |it: &mut dyn Iterator<Item = [f32; 3]>| {
        let (mut s, mut k) = ([0f32; 3], 0f32);
        for c in it {
            for i in 0..3 {
                s[i] += c[i];
            }
            k += 1.0;
        }
        (k > 0.0).then(|| s.map(|c| c / k))
    };
    // 字を失った所の色の中央値が、手前の物の地の色。元の字の画素のほとんどが、今はその色になっている
    let gone_rects: Vec<Rect> = all_cells()
        .filter(|&(cx, cy)| kept(cx, cy) && at(cx, cy) == State::Gone)
        .map(|(cx, cy)| clip(Rect { x: v.x + cx as i32 * size, y: v.y + cy as i32 * size, w: size, h: size }, v))
        .collect();
    let mut hist = [[0u32; 256]; 3];
    let mut total = 0u32;
    for r in &gone_rects {
        for y in r.y..r.y + r.h {
            for x in r.x..r.x + r.w {
                let i = now_at(x, y);
                for k in 0..3 {
                    hist[k][now[i + k] as usize] += 1;
                }
                total += 1;
            }
        }
    }
    let median = |h: &[u32; 256]| {
        let mut acc = 0u32;
        h.iter().position(|&n| {
            acc += n;
            acc * 2 >= total
        }).unwrap_or(0) as f32
    };
    let occluder = (total > 0).then(|| [median(&hist[0]), median(&hist[1]), median(&hist[2])]);
    if let Some(o) = occluder {
        let (mut ink, mut under) = (0u32, 0u32);
        for r in &gone_rects {
            for y in r.y..r.y + r.h {
                for x in r.x..r.x + r.w {
                    if mask[then_at(x, y)] == 0 {
                        continue;
                    }
                    let i = now_at(x, y);
                    ink += 1;
                    under += u32::from(diff([now[i] as f32, now[i + 1] as f32, now[i + 2] as f32], o) <= FOREIGN);
                }
            }
        }
        if ink == 0 || (under as f32) < ink as f32 * COVERED_INK {
            return Err("ink_shows");
        }
        // 字の外の地が描いたときから動いている（半透明の枠の後ろで景色が動く）なら、地の模様と物は見分けにくい:
        // 物は平らな色のときだけ物とみなす（字が替わった所の地も、動いた景色の色で「描いたときと違う色」になる）
        let (mut delta, mut n) = (0f32, 0u32);
        for (cx, cy) in all_cells().filter(|&(cx, cy)| !(cx >= x0 && cx < x1 && cy >= y0 && cy < y1)) {
            let c = &cells[cy * cols + cx];
            delta += c.ground_delta;
            n += c.ground_pixels;
        }
        let ground_moves = n > 0 && delta / n as f32 > GROUND_MOVES;
        if ground_moves {
            let (mut even, mut all) = (0u32, 0u32);
            for r in &gone_rects {
                for y in r.y..r.y + r.h {
                    for x in r.x..r.x + r.w {
                        let i = now_at(x, y);
                        all += 1;
                        even += u32::from(diff([now[i] as f32, now[i + 1] as f32, now[i + 2] as f32], o) <= EVEN);
                    }
                }
            }
            if (even as f32) < all as f32 * 0.7 {
                return Err("uneven_on_moving_ground");
            }
        }
    }
    let then_ground = mean(&mut (y0..y1).flat_map(|cy| (x0..x1).map(move |cx| (cx, cy)))
        .filter_map(|(cx, cy)| cells[cy * cols + cx].ground_then));
    let (Some(occluder), Some(then_ground)) = (occluder, then_ground) else { return Err("no_ground") };
    if diff(occluder, then_ground) < FOREIGN {
        return Err("same_color");
    }
    // 縁の外が取り込んであれば、同じ並びの縁の外も変わっている（物が箱の外へ続く）
    let changed = |x: i32, y: i32| {
        let (i, j) = (now_at(x, y), then_at(x, y));
        (0..3).map(|k| (now[i + k] as i32 - sample[j * 4 + k] as i32).abs()).max().unwrap_or(0) > 40
    };
    let ring = |r: Rect| -> Option<bool> {
        let r = clip(clip(r, region), part);
        if r.w <= 0 || r.h <= 0 {
            return None;
        }
        let (mut bad, mut all) = (0u32, 0u32);
        for y in r.y..r.y + r.h {
            for x in r.x..r.x + r.w {
                bad += u32::from(changed(x, y));
                all += 1;
            }
        }
        Some(bad * 2 >= all)
    };
    let px = |c: usize| c as i32 * size;
    let (mut rx0, mut ry0) = (v.x + px(x0), v.y + px(y0));
    let (mut rx1, mut ry1) = ((v.x + px(x1)).min(v.x + v.w), (v.y + px(y1)).min(v.y + v.h));
    let band = size.max(3);
    let share = |r: Rect| {
        let (mut bad, mut all) = (0u32, 0u32);
        for y in r.y..r.y + r.h {
            for x in r.x..r.x + r.w {
                bad += u32::from(changed(x, y));
                all += 1;
            }
        }
        all > 0 && bad * 2 >= all
    };
    // 縁の外を見る帯は、失ったますの並びの所だけ（縁にかかったますは入れない）
    let (bx0, by0) = (v.x + px(gx0), v.y + px(gy0));
    let (bx1, by1) = ((v.x + px(gx1)).min(v.x + v.w), (v.y + px(gy1)).min(v.y + v.h));
    // 縁に届いたかは、ますでなく画素で決める: 縁の 1 列の画素が、失った所の並びで半分以上変わっていること（ます 1 つ
    // 分より細かい: ツールチップが行の上の端から 2 px 下で始まると、上の端のますは失っても、上の縁には届いていない）
    let edges = [
        y0 == 0 && share(Rect { x: bx0, y: v.y, w: bx1 - bx0, h: 1 }),
        y1 == rows && share(Rect { x: bx0, y: v.y + v.h - 1, w: bx1 - bx0, h: 1 }),
        x0 == 0 && share(Rect { x: v.x, y: by0, w: 1, h: by1 - by0 }),
        x1 == cols && share(Rect { x: v.x + v.w - 1, y: by0, w: 1, h: by1 - by0 }),
    ];
    if !edges.iter().any(|&e| e) {
        return Err("no_edge");
    }
    let rings = [
        Rect { x: bx0, y: v.y - band, w: bx1 - bx0, h: band },
        Rect { x: bx0, y: v.y + v.h, w: bx1 - bx0, h: band },
        Rect { x: v.x - band, y: by0, w: band, h: by1 - by0 },
        Rect { x: v.x + v.w, y: by0, w: band, h: by1 - by0 },
    ];
    // 届いた縁のどれか 1 つの外で変わっていればよい（ツールチップが行の右の端と下の端にかかり、上の端の 2 px は
    // かからない: 上の縁の外は変わらない）。縁の外が 1 つも取り込めていなければ、決め手にしない
    let outside: Vec<bool> = (0..4).filter(|&k| edges[k]).filter_map(|k| ring(rings[k])).collect();
    if !outside.is_empty() && !outside.iter().any(|&b| b) {
        return Err("ring");
    }
    if same == 0 {
        // 字が全部隠れた: ほとんどのますが字を失った
        return if gone * 10 >= text * 7 { Ok(Occlusion::Full) } else { Err("partly_gone") };
    }
    // 見えている字が、失ったますの間にあまり混じらない（手前の物は 1 つのかたまり。物の形が斜め・丸いと、四角の中に
    // 少し見えている字が入る）
    let same_inside = (gy0..gy1).flat_map(|cy| (gx0..gx1).map(move |cx| (cx, cy)))
        .filter(|&(cx, cy)| at(cx, cy) == State::Same).count();
    if same_inside * 10 > ((gx1 - gx0) * (gy1 - gy0)).max(10) {
        return Err("mixed");
    }
    // 手前の物は、見えている字の周りの地とも色が違う（字が消えただけなら、そこは地のまま）
    let visible_ground = mean(&mut all_cells()
        .filter(|&(cx, cy)| at(cx, cy) == State::Same && !(cx >= x0 && cx < x1 && cy >= y0 && cy < y1))
        .filter_map(|(cx, cy)| cells[cy * cols + cx].ground_now));
    if visible_ground.is_none_or(|g| diff(occluder, g) < FOREIGN) {
        return Err("ground_color");
    }
    // 切り抜く所を画素で詰める: 届いていない側の端は、変わった画素が半分以上の並びまで
    // 広げるのは、ます 1 つ分まで（動く地の上では、物の外の並びも変わって見える）
    let (rx0_0, ry0_0, rx1_0, ry1_0) = (rx0, ry0, rx1, ry1);
    // 字と同じ暗さの物は、縁にかかったますで「字が残っている」に見えることがある: 変わった画素が半分以上の並びまで
    // 広げもする（ますの大きさより細かく、物の縁に合わせる）
    if edges[0] && !edges[1] {
        while ry1 > ry0 + 1 && !share(Rect { x: rx0, y: ry1 - 1, w: rx1 - rx0, h: 1 }) {
            ry1 -= 1;
        }
        while ry1 < (v.y + v.h).min(ry1_0 + size) && share(Rect { x: rx0, y: ry1, w: rx1 - rx0, h: 1 }) {
            ry1 += 1;
        }
    }
    if edges[1] && !edges[0] {
        while ry0 < ry1 - 1 && !share(Rect { x: rx0, y: ry0, w: rx1 - rx0, h: 1 }) {
            ry0 += 1;
        }
        while ry0 > v.y.max(ry0_0 - size) && share(Rect { x: rx0, y: ry0 - 1, w: rx1 - rx0, h: 1 }) {
            ry0 -= 1;
        }
    }
    if !edges[3] {
        while rx1 > rx0 + 1 && !share(Rect { x: rx1 - 1, y: ry0, w: 1, h: ry1 - ry0 }) {
            rx1 -= 1;
        }
        while rx1 < (v.x + v.w).min(rx1_0 + size) && share(Rect { x: rx1, y: ry0, w: 1, h: ry1 - ry0 }) {
            rx1 += 1;
        }
    }
    if !edges[2] {
        while rx0 < rx1 - 1 && !share(Rect { x: rx0, y: ry0, w: 1, h: ry1 - ry0 }) {
            rx0 += 1;
        }
        while rx0 > v.x.max(rx0_0 - size) && share(Rect { x: rx0 - 1, y: ry0, w: 1, h: ry1 - ry0 }) {
            rx0 -= 1;
        }
    }
    // 届いている縁の向きへ、訳の描いた所の端まで伸ばす
    let f = footprint;
    if edges[0] {
        ry0 = ry0.min(f.y);
    }
    if edges[1] {
        ry1 = ry1.max(f.y + f.h);
    }
    if edges[2] {
        rx0 = rx0.min(f.x);
    }
    if edges[3] {
        rx1 = rx1.max(f.x + f.w);
    }
    Ok(Occlusion::Partial(Rect { x: rx0, y: ry0, w: rx1 - rx0, h: ry1 - ry0 }))
}

/// OCR の行 `inner` の箱の 7 割以上が、訳の元の文字の箱 `core` の中にある。
pub(super) fn mostly_inside(inner: Rect, core: Rect) -> bool {
    let c = clip(inner, core);
    c.w > 0 && c.h > 0 && i64::from(c.w * c.h) * 10 >= i64::from(inner.w * inner.h) * 7
}

/// `part` が `whole` の切れ端か（手前の物に隠れた行の、見えている所だけを読んだ）: 語が同じ順に続き、最初と最後の語は
/// 語の後ろ・前の一部でもよい（物の縁で語が切れる）。大文字・小文字と記号は見ない。
pub(super) fn fragment_of(part: &str, whole: &str) -> bool {
    let words = |t: &str| -> Vec<String> {
        t.split(|c: char| !c.is_alphanumeric()).filter(|w| !w.is_empty()).map(|w| w.to_lowercase()).collect()
    };
    let (p, w) = (words(part), words(whole));
    if p.iter().map(|x| x.chars().count()).sum::<usize>() < 3 {
        return false;
    }
    // 物の縁で切れた字を、1 字多く・別の字に読むことがある（縁の語の外側の 1 字）。物の縁そのものを、短い語（2 字まで）
    // に読むこともある（行の頭か終わりの 1 語）
    let shave = |x: &str, front: bool| -> String {
        let mut c: Vec<char> = x.chars().collect();
        if c.len() > 1 {
            if front { c.remove(0); } else { c.pop(); }
        }
        c.into_iter().collect()
    };
    let fits = |p: &[String]| {
        if p.is_empty() || p.len() > w.len() {
            return false;
        }
        (0..=w.len() - p.len()).any(|k| {
            let last = p.len() - 1;
            p.iter().enumerate().all(|(j, x)| {
                let y = &w[k + j];
                let tail = |x: &str| y.ends_with(x) || (x.chars().count() > 2 && y.ends_with(shave(x, true).as_str()));
                let head = |x: &str| y.starts_with(x) || (x.chars().count() > 2 && y.starts_with(shave(x, false).as_str()));
                match (j == 0, j == last) {
                    (true, true) => y.contains(x.as_str()) || tail(x) || head(x),
                    (true, false) => tail(x),
                    (false, true) => head(x),
                    (false, false) => x == y,
                }
            })
        })
    };
    let short = |x: &String| x.chars().count() <= 2;
    fits(&p)
        || (p.len() > 1 && short(&p[0]) && fits(&p[1..]))
        || (p.len() > 1 && short(&p[p.len() - 1]) && fits(&p[..p.len() - 1]))
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn fragments_of_a_cut_line() {
        let line = "We hold this deck until the storm passes.";
        assert!(fragment_of("We hold thi", line));
        assert!(fragment_of("ntil the storm passes.", line));
        assert!(fragment_of("deck until", line));
        assert!(!fragment_of("Translations follow the text while it moves.", line));
        assert!(!fragment_of("We hold that deck", line));
        assert!(!fragment_of("x", line));
        assert!(fragment_of("lWe hold thi", line), "a stray letter at the cut");
        assert!(fragment_of("We hold this deck I", line), "the occluder's edge read as a short word");
        assert!(fragment_of("ptain Mira", "Captain Mira"));
        assert!(!fragment_of("Load Save", "Load Game"));
        assert!(mostly_inside(Rect { x: 10, y: 10, w: 50, h: 20 }, Rect { x: 0, y: 8, w: 300, h: 26 }));
        assert!(!mostly_inside(Rect { x: 10, y: 10, w: 50, h: 20 }, Rect { x: 40, y: 8, w: 300, h: 26 }));
    }

    /// 地 `ground` の上に、明るい字の縦線（4 px おき）を並べた絵。`over` の所は手前の物の色 `thing` で塗る。
    fn page(region: Rect, core: Rect, ground: [u8; 3], ink: [u8; 3], over: Option<(Rect, [u8; 3])>, ink_at: &dyn Fn(i32, i32) -> bool) -> (Vec<u8>, Vec<u8>) {
        let mut px = vec![0u8; (region.w * region.h * 4) as usize];
        let mut mask = vec![0u8; (region.w * region.h) as usize];
        for y in region.y..region.y + region.h {
            for x in region.x..region.x + region.w {
                let j = ((y - region.y) * region.w + (x - region.x)) as usize;
                let inside = x >= core.x && x < core.x + core.w && y >= core.y && y < core.y + core.h;
                let mut c = if inside && ink_at(x - core.x, y - core.y) {
                    mask[j] = 1;
                    ink
                } else {
                    ground
                };
                if let Some((r, thing)) = over {
                    if x >= r.x && x < r.x + r.w && y >= r.y && y < r.y + r.h {
                        c = thing;
                    }
                }
                px[j * 4..j * 4 + 3].copy_from_slice(&c);
                px[j * 4 + 3] = 255;
            }
        }
        (px, mask)
    }

    fn strokes(x: i32, y: i32) -> bool {
        (x % 6 < 2 && y > 4 && y < 26) || (y % 9 == 5 && x % 13 < 8)
    }

    fn other_strokes(x: i32, y: i32) -> bool {
        (x % 7 == 3 && y > 6 && y < 24) || (y % 8 == 2 && x % 11 < 6)
    }

    const REGION: Rect = Rect { x: 0, y: 0, w: 400, h: 60 };
    const CORE: Rect = Rect { x: 20, y: 15, w: 300, h: 30 };

    fn judge(now: &[u8], then: &[u8], mask: &[u8]) -> Occlusion {
        occlusion(CORE, 1, Rect { x: 20, y: 15, w: 340, h: 30 }, REGION, then, mask, now, REGION, REGION)
    }

    #[test]
    fn a_figure_in_front_cuts_a_column_band() {
        let (then, mask) = page(REGION, CORE, [240, 240, 240], [30, 30, 30], None, &strokes);
        let figure = Rect { x: 140, y: 0, w: 50, h: 60 };
        let (now, _) = page(REGION, CORE, [240, 240, 240], [30, 30, 30], Some((figure, [150, 80, 60])), &strokes);
        match judge(&now, &then, &mask) {
            Occlusion::Partial(r) => {
                assert!(r.x <= 140 && r.x + r.w >= 190 && r.x >= 120 && r.x + r.w <= 210, "{r:?}");
                assert!(r.y <= 15 && r.y + r.h >= 45, "{r:?}");
            }
            o => panic!("{o:?}"),
        }
    }

    #[test]
    fn a_bar_over_the_top_cuts_rows() {
        let (then, mask) = page(REGION, CORE, [250, 250, 250], [30, 30, 30], None, &strokes);
        let bar = Rect { x: 0, y: 0, w: 400, h: 28 };
        let (now, _) = page(REGION, CORE, [250, 250, 250], [30, 30, 30], Some((bar, [31, 41, 51])), &strokes);
        match judge(&now, &then, &mask) {
            Occlusion::Partial(r) => assert!(r.y <= 15 && r.y + r.h >= 28 && r.y + r.h <= 36 && r.w >= 300, "{r:?}"),
            o => panic!("{o:?}"),
        }
    }

    #[test]
    fn a_changed_word_is_not_an_occluder() {
        let (then, mask) = page(REGION, CORE, [240, 240, 240], [30, 30, 30], None, &strokes);
        // 右の 3 分の 1 の字が別の字に替わった
        let (now, _) = page(REGION, CORE, [240, 240, 240], [30, 30, 30], None, &|x, y| {
            if x >= 200 { other_strokes(x, y) } else { strokes(x, y) }
        });
        assert_eq!(judge(&now, &then, &mask), Occlusion::None);
    }

    #[test]
    fn removed_letters_are_not_an_occluder() {
        let (then, mask) = page(REGION, CORE, [240, 240, 240], [30, 30, 30], None, &strokes);
        // 右端の字が消えた（地のまま）
        let (now, _) = page(REGION, CORE, [240, 240, 240], [30, 30, 30], None, &|x, y| x < 220 && strokes(x, y));
        assert_eq!(judge(&now, &then, &mask), Occlusion::None);
    }

    #[test]
    fn a_thing_that_stays_inside_the_box_is_not_an_occluder() {
        let (then, mask) = page(REGION, CORE, [240, 240, 240], [30, 30, 30], None, &strokes);
        // 箱の中だけの平らな四角（ボタンの押し下げ・字の差し替え中の塗り）: 縁の外は変わらない
        let blot = Rect { x: 140, y: 15, w: 50, h: 30 };
        let (now, _) = page(REGION, CORE, [240, 240, 240], [30, 30, 30], Some((blot, [150, 80, 60])), &strokes);
        assert_eq!(judge(&now, &then, &mask), Occlusion::None);
    }

    #[test]
    fn a_panel_over_everything_hides_it_all() {
        let (then, mask) = page(REGION, CORE, [240, 240, 240], [30, 30, 30], None, &strokes);
        let panel = Rect { x: 0, y: 0, w: 400, h: 60 };
        let (now, _) = page(REGION, CORE, [240, 240, 240], [30, 30, 30], Some((panel, [60, 64, 70])), &strokes);
        assert_eq!(judge(&now, &then, &mask), Occlusion::Full);
    }

    #[test]
    fn faded_text_is_not_covered() {
        let (then, mask) = page(REGION, CORE, [240, 240, 240], [30, 30, 30], None, &strokes);
        // 字が消えて地だけになった
        let (now, _) = page(REGION, CORE, [240, 240, 240], [30, 30, 30], None, &|_, _| false);
        assert_eq!(judge(&now, &then, &mask), Occlusion::None);
    }

    #[test]
    fn a_tooltip_with_its_own_text_cuts_the_line() {
        let (then, mask) = page(REGION, CORE, [240, 240, 240], [30, 30, 30], None, &strokes);
        // 下から重なったツールチップ（暗い地に明るい字）: 物そのものに字がある
        let tip = Rect { x: 120, y: 28, w: 260, h: 32 };
        let (mut now, _) = page(REGION, CORE, [240, 240, 240], [30, 30, 30], Some((tip, [45, 48, 56])), &strokes);
        for y in 34..54 {
            for x in 130..370 {
                if (x % 9 < 2) || (y == 44 && x % 5 < 3) {
                    let j = ((y * REGION.w + x) * 4) as usize;
                    now[j..j + 3].copy_from_slice(&[235, 235, 235]);
                }
            }
        }
        match judge(&now, &then, &mask) {
            Occlusion::Partial(r) => assert!(r.y <= 28 && r.y + r.h >= 45 && r.x <= 125 && r.x + r.w >= 320, "{r:?}"),
            o => panic!("{o:?}"),
        }
    }

    #[test]
    fn a_highlighted_line_is_not_covered() {
        let (then, mask) = page(REGION, CORE, [240, 240, 240], [30, 30, 30], None, &strokes);
        // 選んだ行: 地が青くなり、字は白で残る（字の所は物の地の色ではない）
        let (now, _) = page(REGION, Rect { x: 0, y: 10, w: 400, h: 40 }, [240, 240, 240], [250, 250, 250],
            Some((Rect { x: 0, y: 10, w: 400, h: 40 }, [40, 90, 200])), &|_, _| false);
        let mut now = now;
        for y in CORE.y..CORE.y + CORE.h {
            for x in CORE.x..CORE.x + CORE.w {
                if strokes(x - CORE.x, y - CORE.y) {
                    let j = ((y * REGION.w + x) * 4) as usize;
                    now[j..j + 3].copy_from_slice(&[250, 250, 250]);
                }
            }
        }
        assert_eq!(judge(&now, &then, &mask), Occlusion::None);
    }

    /// 景色が動く半透明の枠の上の字: 地は 9 px 角の市松（明るさ 100 と 130）を `shift` だけずらしたもの
    fn moving_page(shift: i32, ink_at: &dyn Fn(i32, i32) -> bool, over: Option<(Rect, [u8; 3])>) -> Vec<u8> {
        let mut px = vec![0u8; (REGION.w * REGION.h * 4) as usize];
        for y in 0..REGION.h {
            for x in 0..REGION.w {
                let j = ((y * REGION.w + x) * 4) as usize;
                let g = if ((x + shift) / 9 + y / 9) % 2 == 0 { 100 } else { 130 };
                let inside = x >= CORE.x && x < CORE.x + CORE.w && y >= CORE.y && y < CORE.y + CORE.h;
                let mut c = if inside && ink_at(x - CORE.x, y - CORE.y) { [250, 250, 250] } else { [g, g, g] };
                if let Some((r, thing)) = over {
                    if x >= r.x && x < r.x + r.w && y >= r.y && y < r.y + r.h {
                        c = thing;
                    }
                }
                px[j..j + 3].copy_from_slice(&c);
                px[j + 3] = 255;
            }
        }
        px
    }

    #[test]
    fn a_changed_word_on_moving_ground_is_not_covered() {
        let then = moving_page(0, &strokes, None);
        let (_, mask) = page(REGION, CORE, [120, 120, 120], [250, 250, 250], None, &strokes);
        let now = moving_page(13, &|x, y| if x >= 200 { other_strokes(x, y) } else { strokes(x, y) }, None);
        let why = super::judge(CORE, 1, Rect { x: 20, y: 15, w: 340, h: 30 }, REGION, &then, &mask, &now, REGION, REGION);
        assert_eq!(why, Err("uneven_on_moving_ground"));
    }

    #[test]
    fn a_figure_on_moving_ground_still_cuts() {
        let then = moving_page(0, &strokes, None);
        let (_, mask) = page(REGION, CORE, [120, 120, 120], [250, 250, 250], None, &strokes);
        let figure = Rect { x: 140, y: 0, w: 50, h: 60 };
        let now = moving_page(13, &strokes, Some((figure, [40, 70, 160])));
        assert!(matches!(judge(&now, &then, &mask), Occlusion::Partial(_)));
    }

    #[test]
    fn a_tooltip_starting_inside_the_line_cuts_its_end() {
        let (then, mask) = page(REGION, CORE, [255, 255, 255], [32, 33, 36], None, &strokes);
        // 行の右の端にかかるツールチップ（行の上の端の 2 px 下から）
        let tip = Rect { x: 260, y: CORE.y + 2, w: 140, h: 45 };
        let (now, _) = page(REGION, CORE, [255, 255, 255], [32, 33, 36], Some((tip, [43, 45, 49])), &strokes);
        match judge(&now, &then, &mask) {
            Occlusion::Partial(r) => assert!(r.x <= 262 && r.x + r.w >= 320, "{r:?}"),
            o => panic!("{o:?}"),
        }
    }
}
