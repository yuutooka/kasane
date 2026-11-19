//! 杭の試し（開発用）: 本物の画面の行を切り出し、決まった変化（動く・大きさ・傾き・色・薄くなる・字が替わる・
//! 1 字ずつの波）を作って杭に見せ、判定とずれの当たりを数える。
//! `kasane bench stakes <コマのフォルダ> --synth`（最初のコマの K2 の行を使う）。絵は手元だけ。
use std::collections::HashMap;

use crate::stake::{self, Gray, Track, Verdict};

/// 切り出しの余白
const P: i32 = 28;

struct Rng(u64);
impl Rng {
    fn next(&mut self) -> f32 {
        self.0 = self.0.wrapping_mul(6364136223846793005).wrapping_add(1442695040888963407);
        ((self.0 >> 33) as f32) / (1u64 << 31) as f32
    }
    fn range(&mut self, a: f32, b: f32) -> f32 {
        a + (b - a) * self.next()
    }
}

/// 灰色の絵（f32）を、真ん中を中心に s 倍・th 度回し、(tx, ty) ずらす（双線形。外は縁の値）。
fn warp(src: &[f32], w: usize, h: usize, s: f32, th_deg: f32, tx: f32, ty: f32) -> Vec<f32> {
    let (cx, cy) = (w as f32 / 2.0, h as f32 / 2.0);
    let th = th_deg.to_radians();
    let (c, sn) = (th.cos(), th.sin());
    let at = |x: f32, y: f32| {
        let (x, y) = (x.clamp(0.0, (w - 1) as f32), y.clamp(0.0, (h - 1) as f32));
        let (x0, y0) = (x.floor() as usize, y.floor() as usize);
        let (x1, y1) = ((x0 + 1).min(w - 1), (y0 + 1).min(h - 1));
        let (fx, fy) = (x - x0 as f32, y - y0 as f32);
        src[y0 * w + x0] * (1.0 - fx) * (1.0 - fy)
            + src[y0 * w + x1] * fx * (1.0 - fy)
            + src[y1 * w + x0] * (1.0 - fx) * fy
            + src[y1 * w + x1] * fx * fy
    };
    let mut out = vec![0f32; w * h];
    for y in 0..h {
        for x in 0..w {
            let (px, py) = (x as f32 - cx - tx, y as f32 - cy - ty);
            out[y * w + x] = at((c * px + sn * py) / s + cx, (-sn * px + c * py) / s + cy);
        }
    }
    out
}

fn to_u8(v: &[f32]) -> Vec<u8> {
    v.iter().map(|x| x.round().clamp(0.0, 255.0) as u8).collect()
}

/// 1 行の切り出し: 明るさ・字の重み（0〜1）・字を除いた地。
struct Crop {
    w: usize,
    h: usize,
    lum: Vec<f32>,
    ink: Vec<f32>,
    bg: Vec<f32>,
    ink_v: f32,
    stake: stake::Stake,
}

impl Crop {
    fn of(g: &[u8], gw: usize, gh: usize, bx: (i32, i32, i32, i32)) -> Option<Crop> {
        let (x0, y0, x1, y1) = (bx.0 - P, bx.1 - P, bx.2 + P, bx.3 + P);
        if x0 < 0 || y0 < 0 || x1 as usize > gw || y1 as usize > gh {
            return None;
        }
        let (w, h) = ((x1 - x0) as usize, (y1 - y0) as usize);
        let px: Vec<u8> = (0..h).flat_map(|j| g[(y0 as usize + j) * gw + x0 as usize..][..w].to_vec()).collect();
        let s = stake::plant(&Gray { w, h, px: &px }, (P, P, w as i32 - P, h as i32 - P))?;
        if s.c.abs() < 30.0 || s.ink < 60.0 {
            return None;
        }
        let lum: Vec<f32> = px.iter().map(|v| *v as f32).collect();
        let ink: Vec<f32> = lum.iter().map(|v| { let t = ((v - s.g) / s.c).clamp(0.0, 1.0); if t < 0.25 { 0.0 } else { t } }).collect();
        // 字（と 1 px のまわり）を、字でない画素の中央値で埋めた地
        let mut near = vec![false; w * h];
        for y in 0..h {
            for x in 0..w {
                if ink[y * w + x] > 0.0 {
                    for (dy, dx) in [(-1i32, -1i32), (-1, 0), (-1, 1), (0, -1), (0, 0), (0, 1), (1, -1), (1, 0), (1, 1)] {
                        let (xx, yy) = (x as i32 + dx, y as i32 + dy);
                        if xx >= 0 && yy >= 0 && (xx as usize) < w && (yy as usize) < h {
                            near[yy as usize * w + xx as usize] = true;
                        }
                    }
                }
            }
        }
        let mut rest: Vec<f32> = lum.iter().zip(&near).filter(|(_, n)| !**n).map(|(v, _)| *v).collect();
        rest.sort_by(|a, b| a.total_cmp(b));
        let med = rest.get(rest.len() / 2).copied().unwrap_or(s.g);
        let bg: Vec<f32> = lum.iter().zip(&near).map(|(v, n)| if *n { med } else { *v }).collect();
        // 字の明るさ: 字の側の 97% の所。字の重みは、元の明るさを地と字の明るさの間に直した値（にじみの画素もそのまま
        // 戻せるように、下の切り捨て・上の切り詰めをしない）。重ねて戻すと、元の絵とほぼ同じになる
        let mut side: Vec<f32> = lum.iter().zip(&near).filter(|(v, n)| **n && (**v - med) * s.c > 0.0).map(|(v, _)| *v).collect();
        side.sort_by(|a, b| a.total_cmp(b));
        let ink_v = if side.is_empty() {
            s.g + s.c
        } else if s.c > 0.0 {
            side[(side.len() as f32 * 0.97) as usize % side.len()]
        } else {
            side[(side.len() as f32 * 0.03) as usize]
        };
        let ink = lum.iter().zip(&near).map(|(v, n)| if *n { ((v - med) / (ink_v - med)).clamp(0.0, 1.2) } else { 0.0 }).collect();
        Some(Crop { w, h, lum, ink, bg, ink_v, stake: s })
    }

    /// 地 `bg`（色を足して）の上に、字の重み `ink` を、字の明るさ `ink_v` で、濃さ alpha で重ねる。
    fn comp(&self, ink: &[f32], dg: f32, ink_v: f32, alpha: f32) -> Vec<u8> {
        to_u8(&self.bg.iter().zip(ink).map(|(b, i)| { let b = b + dg; b + alpha * i.clamp(0.0, 1.2) * (ink_v - b) }).collect::<Vec<_>>())
    }

    fn look(&self, px: &[u8], m: usize) -> Option<stake::Reading> {
        stake::check(&Gray { w: self.w, h: self.h, px }, &self.stake, m, (0, 0))
    }
}

/// 項目ごとの数: (判定が合った数, 試した数, 誤りの並び)
#[derive(Default)]
struct Tally {
    ok: u32,
    n: u32,
    err: Vec<f32>,
    got: HashMap<Verdict, u32>,
}

fn pct(v: &mut [f32], p: f32) -> f32 {
    if v.is_empty() {
        return f32::NAN;
    }
    v.sort_by(|a, b| a.total_cmp(b));
    v[((v.len() - 1) as f32 * p).round() as usize]
}

pub fn run(g: &[u8], w: usize, h: usize, boxes: &[(i32, i32, i32, i32)]) {
    let crops: Vec<Crop> = boxes.iter().filter_map(|b| Crop::of(g, w, h, *b)).collect();
    println!("合成の試し: 切り出した行 {}", crops.len());
    let mut rng = Rng(7);
    let mut t: Vec<(&str, Tally)> = Vec::new();
    let debug = std::env::var("KASANE_SYNTH_DEBUG").ok();
    let mut shown = 0u32;
    let mut show = |name: &str, what: String, r: &stake::Reading, v: Verdict, ok: bool| {
        if debug.as_deref() == Some(name) && !ok && shown < 14 {
            shown += 1;
            eprintln!(
                "{what}: {v:?} rho {:.2} rx {:.2} ry {:.2} gap {:.2} c {:.2} r {:.2} dg {:.0} how {:?} sc {:.3} rot {:.0} edge {} tx {:.1} ty {:.1} spread {:.1} good {:.2} segs {}",
                r.rho, r.rx, r.ry, r.gap, r.c, r.r, r.dg, r.how, r.scale, r.rot, r.edge, r.tx, r.ty, r.spread, r.good, r.segs.len()
            );
        }
    };
    let mut add = |name: &'static str, ok: bool, err: Option<f32>, got: Verdict| {
        let i = match t.iter().position(|(n, _)| *n == name) {
            Some(i) => i,
            None => {
                t.push((name, Tally::default()));
                t.len() - 1
            }
        };
        let e = &mut t[i].1;
        e.n += 1;
        e.ok += u32::from(ok);
        if let Some(x) = err {
            e.err.push(x.abs());
        }
        *e.got.entry(got).or_default() += 1;
    };
    let ink_v = |c: &Crop| c.ink_v;
    for (i, c) in crops.iter().enumerate() {
        let moved_ok = |v: Verdict| matches!(v, Verdict::Moved | Verdict::Same | Verdict::Wobble);
        // 基準: 切り出しを、変えずに重ね直しただけ（同じ と言うはず）
        if let Some(r) = c.look(&c.comp(&c.ink, 0.0, ink_v(c), 1.0), 4) {
            let v = stake::verdict(&r);
            add("重ね直しただけ", v == Verdict::Same, Some(r.c - 1.0), v);
        }
        // 絵ごと動く（スクロール）・字だけ動く
        for _ in 0..3 {
            let (tx, ty) = (rng.range(-5.0, 5.0), rng.range(-5.0, 5.0));
            for (name, px) in [
                ("絵ごと動く", to_u8(&warp(&c.lum, c.w, c.h, 1.0, 0.0, tx, ty))),
                ("字だけ動く", c.comp(&warp(&c.ink, c.w, c.h, 1.0, 0.0, tx, ty), 0.0, ink_v(c), 1.0)),
            ] {
                if let Some(r) = c.look(&px, 7) {
                    let v = stake::verdict(&r);
                    let ex = if c.stake.x_flat { 0.0 } else { r.tx - tx };
                    add(name, moved_ok(v), Some(ex.abs().max((r.ty - ty).abs())), v);
                }
            }
        }
        for sc in [0.88f32, 0.94, 1.06, 1.12] {
            if (sc - 1.0).abs() * (c.stake.nc as f32) < 3.0 {
                continue; // 小さな札では違いが 3 px に満たない
            }
            let px = c.comp(&warp(&c.ink, c.w, c.h, sc, 0.0, 0.0, 0.0), 0.0, ink_v(c), 1.0);
            if let Some(r) = c.look(&px, 10) {
                let v = stake::verdict(&r);
                show("scale", format!("crop {i} nc {} sc {sc}", c.stake.nc), &r, v, v == Verdict::Scaled);
                add("大きさ", v == Verdict::Scaled, (v == Verdict::Scaled).then_some(r.scale - sc), v);
            }
        }
        for dg in [-5.0f32, -2.0, 2.0, 5.0] {
            let px = c.comp(&warp(&c.ink, c.w, c.h, 1.0, dg, 0.0, 0.0), 0.0, ink_v(c), 1.0);
            if let Some(r) = c.look(&px, 10) {
                let v = stake::verdict(&r);
                // 短い札は、傾いても形がほとんど変わらない（端の上下の差が 1 px 未満）: 同じ・動いたでもよい
                let rise = dg.to_radians().tan().abs() * c.stake.nc as f32 / 2.0;
                // 短い札は、傾いても形がほとんど変わらない（端の上下の差が 1 px ほど）: 同じ・動いた・色だけでもよい
                let ok = v == Verdict::Rotated || (rise < 2.0 && (moved_ok(v) || v == Verdict::Colour));
                show("rot", format!("crop {i} nc {} dg {dg}", c.stake.nc), &r, v, ok);
                add("傾き", ok, (v == Verdict::Rotated).then_some(r.rot - dg), v);
            }
        }
        for (dg, tint) in [(40.0f32, 0.0f32), (-30.0, 0.0), (0.0, -40.0), (60.0, 30.0)] {
            let px = c.comp(&c.ink, dg, (ink_v(c) + tint).clamp(0.0, 255.0), 1.0);
            if let Some(r) = c.look(&px, 4) {
                let v = stake::verdict(&r);
                add("色だけ", matches!(v, Verdict::Colour | Verdict::Same), None, v);
            }
        }
        for al in [0.6f32, 0.3] {
            let px = c.comp(&c.ink, 0.0, ink_v(c), al);
            if let Some(r) = c.look(&px, 4) {
                let v = stake::verdict(&r);
                show("fade", format!("crop {i} al {al}"), &r, v, v == Verdict::Colour);
                add("薄くなる", v == Verdict::Colour, Some(r.c - al), v);
            }
        }
        let px = c.comp(&c.ink, 0.0, ink_v(c), 0.04);
        if let Some(r) = c.look(&px, 4) {
            let v = stake::verdict(&r);
            add("消える", v == Verdict::Gone, None, v);
        }
        // 別の行の字に替わる（同じ地・同じ字の色で、別の行の字の形）
        let o = &crops[(i + 7) % crops.len()];
        if crops.len() > 1 {
            let mut other = vec![0f32; c.w * c.h];
            for y in 0..c.h.min(o.h) {
                for x in 0..c.w.min(o.w) {
                    other[y * c.w + x] = o.ink[y * o.w + x];
                }
            }
            let px = c.comp(&other, 0.0, ink_v(c), 1.0);
            if let Some(r) = c.look(&px, 6) {
                let v = stake::verdict(&r);
                add("字が替わる", matches!(v, Verdict::Changed | Verdict::Unsure), None, v);
            }
        }
        // 1 字（節）ずつの波（±2 px）を 30 コマ: 判定と、動き方
        if c.stake.segs.len() >= 3 {
            let mut track = Track::new(c.stake.nr);
            let ph = rng.range(0.0, 6.28);
            for f in 0..30 {
                let mut wv = vec![0f32; c.w * c.h];
                let segs = &c.stake.segs;
                let mut truth = Vec::new();
                for (j, sg) in segs.iter().enumerate() {
                    let d = 2.0 * (ph + f as f32 * 0.5 + j as f32 * 0.7).sin();
                    truth.push(d);
                    let moved = warp(&c.ink, c.w, c.h, 1.0, 0.0, 0.0, d);
                    let x0 = c.stake.x0 as usize;
                    let lo = if j == 0 { 0 } else { x0 + (segs[j - 1].b + sg.a) / 2 };
                    let hi = if j + 1 == segs.len() { c.w } else { x0 + (sg.b + segs[j + 1].a) / 2 };
                    for y in 0..c.h {
                        wv[y * c.w + lo..y * c.w + hi].copy_from_slice(&moved[y * c.w + lo..y * c.w + hi]);
                    }
                }
                let px = c.comp(&wv, 0.0, ink_v(c), 1.0);
                if let Some(r) = c.look(&px, 6) {
                    let v = stake::verdict(&r);
                    let e = r.segs.iter().zip(&truth).map(|(o, t)| (o.1 - t).abs()).fold(0.0, f32::max);
                    // 3〜6 節の波は、1 枚では傾き・ずれと区別できない（直線に乗ってしまう）。どれでもよく、決めるのは動き方（下）
                    add("1 字ずつの波（判定）", matches!(v, Verdict::Wobble | Verdict::Moved | Verdict::Same | Verdict::Rotated), Some(e), v);
                    track.push(f as f32 / 30.0, &r);
                }
            }
            let m = track.motion();
            add("1 字ずつの波（動き方）", matches!(m, stake::Motion::Wobble { .. }), None, Verdict::Wobble);
        }
    }
    // 動き方: 30 コマ（30 fps）の決まった動きを見せ、12 コマめから、動き方の分け方が合っているかを数える
    type Pose = (f32, f32, f32, f32, f32); // tx, ty, 倍率, 度, 濃さ
    let tau = std::f32::consts::TAU;
    let seqs: Vec<(&str, &str, Box<dyn Fn(f32) -> Pose>)> = vec![
        ("止まっている", "still", Box::new(|_t| (0.0, 0.0, 1.0, 0.0, 1.0))),
        ("小さく揺れる（±1.5 px・2 Hz）", "wobble", Box::new(move |t| (0.0, 1.5 * (tau * 2.0 * t).sin(), 1.0, 0.0, 1.0))),
        ("跳ねる（10 px・1.5 Hz）", "bounce", Box::new(move |t| (0.0, -10.0 * (tau * 0.75 * t).sin().abs(), 1.0, 0.0, 1.0))),
        ("流れる（27 px / 秒）", "travel", Box::new(|t| (0.0, -27.0 * t, 1.0, 0.0, 1.0))),
        ("大きくなる（1 → 1.2 倍）", "resize", Box::new(|t| (0.0, 0.0, 1.0 + 0.2 * t, 0.0, 1.0))),
        ("脈打つ（±8%・1.5 Hz）", "pulse", Box::new(move |t| (0.0, 0.0, 1.0 + 0.08 * (tau * 1.5 * t).sin(), 0.0, 1.0))),
        ("傾いていく（0 → 6 度）", "turn", Box::new(|t| (0.0, 0.0, 1.0, 6.0 * t, 1.0))),
        ("傾きが行き来する（±4 度）", "wobble", Box::new(move |t| (0.0, 0.0, 1.0, 4.0 * (tau * 1.5 * t).sin(), 1.0))),
        ("薄くなっていく（1 → 0.2）", "fade", Box::new(|t| (0.0, 0.0, 1.0, 0.0, 1.0 - 0.8 * t))),
    ];
    // 訳の扱い: 平均に置く（小さな揺れ・脈打つ）・付いていく（跳ねる・流れる）・伸ばす・回す・薄くする・そのまま
    fn action(m: &str) -> &str {
        match m {
            "wobble" | "pulse" => "hold",
            "bounce" | "travel" => "follow",
            x => x,
        }
    }
    let mut mt: Vec<(&str, &str, u32, u32, u32, HashMap<&'static str, u32>)> = Vec::new();
    let mut bounce_offsets = Vec::new();
    let mut bounce_held = 0;
    for (name, want, pose) in &seqs {
        let (mut ok, mut act, mut n, mut got) = (0u32, 0u32, 0u32, HashMap::new());
        for c in &crops {
            // 跳ねる（±5 px）は、行の高さの 15% か 2 px までなら「小さな揺れ」の決まり（Track::motion）
            let want: &str = if *want == "bounce" && 5.0 <= (0.15 * c.stake.nr as f32).max(2.0) { "wobble" } else { want };
            let mut track = Track::new(c.stake.nr);
            let mut search = stake::SearchPrediction::default();
            for f in 0..30 {
                let t = f as f32 / 30.0;
                let (tx, ty, sc, dg, al) = pose(t);
                // 小さな札の大きさ・傾きは 2 px に満たず見分けられないので、その試しは長い行だけ
                if (want == "resize" || want == "pulse") && c.stake.nc < 80 {
                    break;
                }
                if dg != 0.0 && c.stake.nc < 100 {
                    break;
                }
                let px = c.comp(&warp(&c.ink, c.w, c.h, sc, dg, tx, ty), 0.0, ink_v(c), al);
                let Some(r) = stake::check(&Gray { w: c.w, h: c.h, px: &px }, &c.stake, 8, search.centre(t)) else { break };
                let v = stake::verdict(&r);
                if !matches!(v, Verdict::Changed | Verdict::Gone | Verdict::Unsure) {
                    track.push(t, &r);
                }
                let motion = track.motion();
                search.observe(t, &r, v, motion);
                if std::env::var("KASANE_SEQ_DEBUG").ok().as_deref() == Some(want) && crops.get(3).is_some_and(|sample| std::ptr::eq(c, sample)) {
                    eprintln!("f{f} truth ty {ty:.1} sc {sc:.2} dg {dg:.1} | {v:?} ty {:.1} rho {:.2} edge {} how {:?} sc {:.2} rot {:.1} -> {motion:?}", r.ty, r.rho, r.edge, r.how, r.scale, r.rot);
                }
                if f >= 12 {
                    let m = crate::stake_bench::motion_name(motion);
                    if want == "bounce" {
                        let placed = track.placement(motion, r.tx, r.ty);
                        bounce_offsets.push((placed.1 - ty).abs());
                        bounce_held += usize::from(matches!(motion, stake::Motion::Wobble { .. }));
                    }
                    n += 1;
                    ok += u32::from(m == want);
                    act += u32::from(action(m) == action(want));
                    *got.entry(m).or_default() += 1;
                }
            }
        }
        mt.push((name, want, ok, act, n, got));
    }
    println!("{:<30} {:>6} {:>8} {:>8}  分け方の内訳", "動き（30 コマ）", "コマ", "分け方", "扱い");
    for (name, _, ok, act, n, got) in &mt {
        let mut g: Vec<_> = got.iter().collect();
        g.sort_by_key(|(_, k)| std::cmp::Reverse(**k));
        let p = |x: &u32| 100.0 * *x as f32 / (*n).max(1) as f32;
        println!("{:<30} {:>6} {:>7.1}% {:>7.1}%  {}", name, n, p(ok), p(act), g.iter().take(4).map(|(k, v)| format!("{k} {v}")).collect::<Vec<_>>().join("・"));
    }
    println!("{:<22} {:>6} {:>8} {:>9} {:>9}  判定の内訳", "変化", "試した", "当たり", "誤り中央", "誤り 9 割");
    if !bounce_offsets.is_empty() {
        println!("Bounce follow: {} frames, held {}, vertical error median {:.2} px, p90 {:.2} px",
            bounce_offsets.len(), bounce_held, pct(&mut bounce_offsets, 0.5), pct(&mut bounce_offsets, 0.9));
    }
    for (name, e) in &mut t {
        let mut got: Vec<_> = e.got.iter().collect();
        got.sort_by_key(|(_, n)| std::cmp::Reverse(**n));
        println!(
            "{:<22} {:>6} {:>7.1}% {:>9.2} {:>9.2}  {}",
            name,
            e.n,
            100.0 * e.ok as f32 / e.n.max(1) as f32,
            pct(&mut e.err.clone(), 0.5),
            pct(&mut e.err, 0.9),
            got.iter().take(4).map(|(k, n)| format!("{k:?} {n}")).collect::<Vec<_>>().join("・")
        );
    }
}
