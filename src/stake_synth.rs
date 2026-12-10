//! 杭の試し（開発用）: 本物の画面の行を切り出し、決まった変化を作って杭に見せ、判定・ずれ・設計 §7 の杭の行を数える。
//! - 1 コマの場面: 重ね直しただけ・動く・大きさ・傾き・色だけ・薄くなる・消える・別の行の字・1 節だけ替わる・
//!   1 字ぶんだけ替わる・地に模様・ざらつき・半分に帯・小さな物が乗る。
//! - コマをまたぐ場面: 替わった字が残る・替わった行が残る・波が戻る・帯が通る・小さな物が通る・薄くなって消える・流れる。
//! - 動き方（30 コマ）: 止まる・揺れる・跳ねる・流れる・大きさ・傾き・薄くなる。
//!
//! `kasane bench stakes <コマのフォルダ> --synth`（最初のコマの K2 の行を使う）、
//! `kasane bench stakes --set <物差しのフォルダ> --synth`（アプリごとに 2 枚）。絵は手元だけ。
//! `--dump 記録.jsonl` で 1 件ごとの特徴と正解を書く（判定の決まりを木で探す道具 `docs/handoff/stake-verdict/` が読む）。
use std::collections::HashMap;
use std::io::Write;

use crate::stake::{self, Act, Gray, Judge, Track, Verdict};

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
    fn pick(&mut self, n: usize) -> usize {
        ((self.next() * n as f32) as usize).min(n.saturating_sub(1))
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
        let ink: Vec<f32> = lum
            .iter()
            .map(|v| {
                let t = ((v - s.g) / s.c).clamp(0.0, 1.0);
                if t < 0.25 {
                    0.0
                } else {
                    t
                }
            })
            .collect();
        // 字（と 1 px のまわり）を、字でない画素の中央値で埋めた地
        let mut near = vec![false; w * h];
        for y in 0..h {
            for x in 0..w {
                if ink[y * w + x] > 0.0 {
                    for (dy, dx) in [(-1i32, -1i32), (-1, 0), (-1, 1), (0, -1), (0, 0), (0, 1), (1, -1), (1, 0), (1, 1)]
                    {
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
        let mut side: Vec<f32> =
            lum.iter().zip(&near).filter(|(v, n)| **n && (**v - med) * s.c > 0.0).map(|(v, _)| *v).collect();
        side.sort_by(|a, b| a.total_cmp(b));
        let ink_v = if side.is_empty() {
            s.g + s.c
        } else if s.c > 0.0 {
            side[(side.len() as f32 * 0.97) as usize % side.len()]
        } else {
            side[(side.len() as f32 * 0.03) as usize]
        };
        let ink = lum
            .iter()
            .zip(&near)
            .map(|(v, n)| if *n { ((v - med) / (ink_v - med)).clamp(0.0, 1.2) } else { 0.0 })
            .collect();
        Some(Crop { w, h, lum, ink, bg, ink_v, stake: s })
    }

    /// 地 `bg`（色を足して）の上に、字の重み `ink` を、字の明るさ `ink_v` で、濃さ alpha で重ねる。
    fn comp(&self, ink: &[f32], dg: f32, ink_v: f32, alpha: f32) -> Vec<u8> {
        to_u8(
            &self
                .bg
                .iter()
                .zip(ink)
                .map(|(b, i)| {
                    let b = b + dg;
                    b + alpha * i.clamp(0.0, 1.2) * (ink_v - b)
                })
                .collect::<Vec<_>>(),
        )
    }

    fn plain(&self) -> Vec<u8> {
        self.comp(&self.ink, 0.0, self.ink_v, 1.0)
    }

    fn look(&self, px: &[u8], m: usize) -> Option<stake::Reading> {
        stake::check(&Gray { w: self.w, h: self.h, px }, &self.stake, m, (0, 0))
    }

    /// 節 j の列 [a + from·幅, a + to·幅) を、節 k の同じ割合の所の字に替えた重み（数が 1 つ替わる・語が 1 つ替わる）。
    fn swap_seg(&self, j: usize, k: usize, from: f32, to: f32) -> Vec<f32> {
        let segs = &self.stake.segs;
        let x0 = self.stake.x0 as usize;
        let mut wv = self.ink.clone();
        let (ja, jb) = (x0 + segs[j].a, x0 + segs[j].b);
        let (ka, kb) = (x0 + segs[k].a, x0 + segs[k].b);
        let (jw, kw) = ((jb - ja) as f32, (kb - ka) as f32);
        let (lo, hi) = (ja + (jw * from) as usize, ja + (jw * to).ceil() as usize);
        let kl = ka + (kw * from) as usize;
        for y in 0..self.h {
            for x in lo..hi.min(self.w) {
                wv[y * self.w + x] = 0.0;
            }
            for (dx, x) in (kl..kb).enumerate() {
                let dst = lo + dx;
                if dst >= hi.min(self.w) {
                    break;
                }
                wv[y * self.w + dst] = self.ink[y * self.w + x];
            }
        }
        wv
    }

    /// 別の切り出し `o` の字の重みを、この切り出しの大きさで（左上をそろえて）。
    fn other_ink(&self, o: &Crop) -> Vec<f32> {
        let mut other = vec![0f32; self.w * self.h];
        for y in 0..self.h.min(o.h) {
            for x in 0..self.w.min(o.w) {
                other[y * self.w + x] = o.ink[y * o.w + x];
            }
        }
        other
    }

    /// 上半分に濃さ a の暗い帯
    fn band(&self, px: &[u8], a: f32) -> Vec<u8> {
        let half = self.stake.y0 as usize + self.stake.nr / 2;
        px.iter().enumerate().map(|(k, v)| if k / self.w < half { (*v as f32 * (1.0 - a)) as u8 } else { *v }).collect()
    }

    /// 字の上に小さな物（10x14 の明るい三角。ゲームの矢印・アイコン）を (ox, oy) に
    fn occlude(&self, px: &[u8], ox: usize, oy: usize) -> Vec<u8> {
        let (bw, bh) = (10usize, 14usize);
        let mut out = px.to_vec();
        for y in oy..(oy + bh).min(self.h) {
            for x in ox..(ox + bw - (y - oy) * bw / bh).min(self.w) {
                out[y * self.w + x] = 250;
            }
        }
        out
    }

    /// 節 j だけを縦に d ずらした重み（1 字ずつの波の 1 つ）
    fn lift_seg(&self, j: usize, d: f32) -> Vec<f32> {
        let segs = &self.stake.segs;
        let x0 = self.stake.x0 as usize;
        let moved = warp(&self.ink, self.w, self.h, 1.0, 0.0, 0.0, d);
        let lo = if j == 0 { 0 } else { x0 + (segs[j - 1].b + segs[j].a) / 2 };
        let hi = if j + 1 == segs.len() { self.w } else { x0 + (segs[j].b + segs[j + 1].a) / 2 };
        let mut wv = self.ink.clone();
        for y in 0..self.h {
            wv[y * self.w + lo..y * self.w + hi].copy_from_slice(&moved[y * self.w + lo..y * self.w + hi]);
        }
        wv
    }
}

/// 場面の正解（「すること」の組。設計 §7 の杭の行を数える単位）。
#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash)]
pub enum Truth {
    /// そのまま（同じ・色だけ・薄くなる・地の模様・ざらつき・帯）
    Keep,
    /// ずらす（動く・波）
    Move,
    /// 形を変える（大きさ・傾き）
    Xform,
    /// 字が変わった
    Changed,
    /// 消えた
    Gone,
    /// 小さな物が乗る（どちらとも言えないので別に数える）
    Occlude,
    /// 短い札の小さな傾きなど、決めない
    Ambig,
}

impl Truth {
    fn key(self) -> &'static str {
        match self {
            Truth::Keep => "keep",
            Truth::Move => "move",
            Truth::Xform => "xform",
            Truth::Changed => "changed",
            Truth::Gone => "gone",
            Truth::Occlude => "occlude",
            Truth::Ambig => "ambig",
        }
    }
}

/// 1 コマの場面の数
#[derive(Default)]
struct Tally {
    n: u32,
    ok: u32,
    hide: u32,
    read: u32,
    err: Vec<f32>,
    got: HashMap<Verdict, u32>,
}

/// コマをまたぐ場面の数
#[derive(Default)]
struct SeqTally {
    runs: u32,
    /// 字が変わっていないコマ（そのまま・ずらす）と、そこで隠した・読み直しを頼んだコマ
    keep_frames: u32,
    keep_hide: u32,
    keep_read: u32,
    /// 字が変わった・消えた場面の数と、変わってから 3 コマ以内に気づいた（読む・隠す）数、隠した数
    change_runs: u32,
    found: u32,
    hidden: u32,
    /// 気づくまでのコマ
    lat: Vec<f32>,
    /// 小さな物が乗っているコマと、そこで隠したコマ
    occ_frames: u32,
    occ_hide: u32,
    /// ずれの誤り（px）
    err: Vec<f32>,
}

/// 群（アプリ・録画）ごとの、正解の組ごとの (件数, 隠した, 読む)
type GroupRows = HashMap<(String, Truth), (u32, u32, u32)>;

fn pct(v: &mut [f32], p: f32) -> f32 {
    if v.is_empty() {
        return f32::NAN;
    }
    v.sort_by(|a, b| a.total_cmp(b));
    v[((v.len() - 1) as f32 * p).round() as usize]
}

/// 節の一致の (いちばん悪い値, 2 番めに悪い値, 平均)。節が無ければ 1。
fn seg_stats(r: &stake::Reading) -> (f32, f32, f32) {
    let mut s: Vec<f32> = r.segs.iter().map(|x| x.2).collect();
    if s.is_empty() {
        return (1.0, 1.0, 1.0);
    }
    s.sort_by(|a, b| a.total_cmp(b));
    let mean = s.iter().sum::<f32>() / s.len() as f32;
    (s[0], *s.get(1).unwrap_or(&s[0]), mean)
}

/// 合成の試しを、いくつもの絵（群）にまたがって集める。
#[derive(Default)]
pub struct Synth {
    single: Vec<(&'static str, &'static str, Truth, Tally)>,
    seq: Vec<(&'static str, &'static str, SeqTally)>,
    groups: GroupRows,
    motion: Vec<(&'static str, &'static str, u32, u32, u32, HashMap<&'static str, u32>)>,
    bounce: Vec<f32>,
    bounce_held: usize,
    crops: usize,
    images: usize,
    dump: Option<std::io::BufWriter<std::fs::File>>,
}

/// 1 件の記録（`--dump`）
struct Row<'a> {
    group: &'a str,
    crop: usize,
    case: &'a str,
    truth: Truth,
    frame: i32,
    st: &'a stake::Stake,
    r: &'a stake::Reading,
    call: stake::Call,
    off: Option<(f32, f32)>,
}

impl Synth {
    pub fn new(dump: Option<&str>) -> Synth {
        let dump = dump.and_then(|p| std::fs::File::create(p).ok()).map(std::io::BufWriter::new);
        Synth { dump, ..Default::default() }
    }

    fn put(&mut self, o: Row) {
        let Some(d) = self.dump.as_mut() else { return };
        let r = o.r;
        let (smin, s2, smean) = seg_stats(r);
        let j = serde_json::json!({
            "g": o.group, "crop": o.crop, "case": o.case, "label": o.truth.key(), "f": o.frame,
            "v": format!("{:?}", o.call.verdict), "hide": o.call.hide as u8, "read": o.call.read as u8, "doubt": o.call.doubt as u8,
            "ttx": o.off.map(|t| t.0), "tty": o.off.map(|t| t.1),
            "rho": r.rho, "rx": r.rx, "ry": r.ry, "gap": r.gap, "r": r.r, "c": r.c, "dg": r.dg,
            "how": format!("{:?}", r.how), "scale": r.scale, "rot": r.rot, "tx": r.tx, "ty": r.ty,
            "spread": r.spread, "good": r.good, "edge": r.edge as u8, "segmin": smin, "seg2": s2, "segmean": smean,
            "nseg": r.segs.len(), "nc": o.st.nc, "nr": o.st.nr, "flat": o.st.x_flat as u8,
            "psr": if r.psr.is_finite() { r.psr } else { 99.0 },
        });
        let _ = writeln!(d, "{j}");
    }

    #[allow(clippy::too_many_arguments)]
    fn add1(
        &mut self,
        group: &str,
        crop: (usize, &Crop),
        key: &'static str,
        name: &'static str,
        truth: Truth,
        r: &stake::Reading,
        ok: bool,
        err: Option<f32>,
        off: Option<(f32, f32)>,
    ) {
        // 1 コマだけで決める扱い（コマの続きを見ない）
        let v = stake::verdict(r);
        let act = stake::act(r, v);
        let i = match self.single.iter().position(|(k, ..)| *k == key) {
            Some(i) => i,
            None => {
                self.single.push((key, name, truth, Tally::default()));
                self.single.len() - 1
            }
        };
        let e = &mut self.single[i].3;
        e.n += 1;
        e.ok += u32::from(ok);
        e.hide += u32::from(act == Act::Hide);
        e.read += u32::from(act == Act::Read);
        if let Some(x) = err {
            e.err.push(x.abs());
        }
        *e.got.entry(v).or_default() += 1;
        let g = self.groups.entry((group.to_string(), truth)).or_default();
        g.0 += 1;
        g.1 += u32::from(act == Act::Hide);
        g.2 += u32::from(act == Act::Read);
        let call = stake::Call { verdict: v, doubt: act == Act::Read, hide: act == Act::Hide, read: act == Act::Read };
        self.put(Row { group, crop: crop.0, case: key, truth, frame: -1, st: &crop.1.stake, r, call, off });
    }

    /// コマをまたぐ場面を流す: 各コマの (絵, 正解, 既知のずれ)。杭は見込みの位置から ±6 px を探す。
    fn run_seq(
        &mut self,
        group: &str,
        crop: (usize, &Crop),
        key: &'static str,
        name: &'static str,
        frames: &[(Vec<u8>, Truth, Option<(f32, f32)>)],
    ) {
        let c = crop.1;
        let i = match self.seq.iter().position(|(k, ..)| *k == key) {
            Some(i) => i,
            None => {
                self.seq.push((key, name, SeqTally::default()));
                self.seq.len() - 1
            }
        };
        let mut judge = Judge::default();
        let mut track = Track::new(c.stake.nr);
        let mut search = stake::SearchPrediction::default();
        let (mut change_at, mut found_at, mut hidden) = (None, None, false);
        let mut rows = Vec::new();
        for (f, (px, truth, off)) in frames.iter().enumerate() {
            let t = f as f32 / 30.0;
            let Some(r) = stake::check(&Gray { w: c.w, h: c.h, px }, &c.stake, 6, search.centre(t)) else { break };
            let call = judge.step(&r);
            let v = call.verdict;
            if v.trusts_position() {
                track.push(t, &r);
            }
            search.observe(t, &r, v, track.motion());
            let e = &mut self.seq[i].2;
            match truth {
                Truth::Keep | Truth::Move => {
                    e.keep_frames += 1;
                    e.keep_hide += u32::from(call.hide);
                    e.keep_read += u32::from(call.read);
                    if let Some((tx, ty)) = off {
                        let ex = if c.stake.x_flat { 0.0 } else { (r.tx - tx).abs() };
                        e.err.push(ex.max((r.ty - ty).abs()));
                    }
                }
                Truth::Changed | Truth::Gone => {
                    change_at.get_or_insert(f);
                    if found_at.is_none() && (call.hide || call.read) {
                        found_at = Some(f);
                    }
                    hidden |= call.hide;
                }
                Truth::Occlude => {
                    e.occ_frames += 1;
                    e.occ_hide += u32::from(call.hide);
                }
                _ => {}
            }
            rows.push((f, *truth, r, call, *off));
            // 字が変わったのに気づいたら、本体ならその行を読み直して打ち直す。この場面はここまで
            if found_at.is_some() {
                break;
            }
        }
        let e = &mut self.seq[i].2;
        e.runs += 1;
        if let Some(at) = change_at {
            e.change_runs += 1;
            let lat = found_at.map(|f| (f - at) as f32);
            if lat.is_some_and(|l| l <= 3.0) {
                e.found += 1;
            }
            e.hidden += u32::from(hidden);
            if let Some(l) = lat {
                e.lat.push(l);
            }
        }
        for (f, truth, r, call, off) in rows {
            self.put(Row { group, crop: crop.0, case: key, truth, frame: f as i32, st: &c.stake, r: &r, call, off });
        }
    }

    /// 1 枚の絵（明るさ `g`、幅 w・高さ h）の行の箱から、切り出しを作って全部の場面を流す。
    pub fn image(&mut self, group: &str, g: &[u8], w: usize, h: usize, boxes: &[(i32, i32, i32, i32)], seed: u64) {
        let crops: Vec<Crop> = boxes.iter().filter_map(|b| Crop::of(g, w, h, *b)).collect();
        self.crops += crops.len();
        self.images += 1;
        let mut rng = Rng(seed);
        for (i, c) in crops.iter().enumerate() {
            self.singles(group, &crops, i, c, &mut rng);
            self.sequences(group, &crops, i, c, &mut rng);
        }
        self.motions(&crops);
    }

    fn singles(&mut self, group: &str, crops: &[Crop], i: usize, c: &Crop, rng: &mut Rng) {
        let moved_ok = |v: Verdict| matches!(v, Verdict::Moved | Verdict::Same | Verdict::Wobble);
        let at = (i, c);
        let plain = c.plain();
        // 基準: 切り出しを、変えずに重ね直しただけ（同じ と言うはず）
        if let Some(r) = c.look(&plain, 4) {
            let v = stake::verdict(&r);
            self.add1(group, at, "same", "重ね直しただけ", Truth::Keep, &r, v == Verdict::Same, Some(r.c - 1.0), None);
        }
        // 絵ごと動く（スクロール）・字だけ動く
        for _ in 0..3 {
            let (tx, ty) = (rng.range(-5.0, 5.0), rng.range(-5.0, 5.0));
            for (key, name, px) in [
                ("shift_all", "絵ごと動く", to_u8(&warp(&c.lum, c.w, c.h, 1.0, 0.0, tx, ty))),
                ("shift_ink", "字だけ動く", c.comp(&warp(&c.ink, c.w, c.h, 1.0, 0.0, tx, ty), 0.0, c.ink_v, 1.0)),
            ] {
                if let Some(r) = c.look(&px, 7) {
                    let v = stake::verdict(&r);
                    let ex = if c.stake.x_flat { 0.0 } else { r.tx - tx };
                    let truth = if tx.abs().max(ty.abs()) >= 0.5 { Truth::Move } else { Truth::Keep };
                    let err = Some(ex.abs().max((r.ty - ty).abs()));
                    self.add1(group, at, key, name, truth, &r, moved_ok(v), err, Some((tx, ty)));
                }
            }
        }
        for sc in [0.88f32, 0.94, 1.06, 1.12] {
            if (sc - 1.0).abs() * (c.stake.nc as f32) < 3.0 {
                continue; // 小さな札では違いが 3 px に満たない
            }
            let px = c.comp(&warp(&c.ink, c.w, c.h, sc, 0.0, 0.0, 0.0), 0.0, c.ink_v, 1.0);
            if let Some(r) = c.look(&px, 10) {
                let v = stake::verdict(&r);
                let err = (v == Verdict::Scaled).then_some(r.scale - sc);
                self.add1(group, at, "scale", "大きさ", Truth::Xform, &r, v == Verdict::Scaled, err, None);
            }
        }
        for dg in [-5.0f32, -2.0, 2.0, 5.0] {
            let px = c.comp(&warp(&c.ink, c.w, c.h, 1.0, dg, 0.0, 0.0), 0.0, c.ink_v, 1.0);
            if let Some(r) = c.look(&px, 10) {
                let v = stake::verdict(&r);
                // 短い札は、傾いても形がほとんど変わらない（端の上下の差が 1 px ほど）: 同じ・動いた・色だけでもよい
                let rise = dg.to_radians().tan().abs() * c.stake.nc as f32 / 2.0;
                let ok = v == Verdict::Rotated || (rise < 2.0 && (moved_ok(v) || v == Verdict::Colour));
                let truth = if rise < 2.0 { Truth::Ambig } else { Truth::Xform };
                let err = (v == Verdict::Rotated).then_some(r.rot - dg);
                self.add1(group, at, "rot", "傾き", truth, &r, ok, err, None);
            }
        }
        for (dg, tint) in [(40.0f32, 0.0f32), (-30.0, 0.0), (0.0, -40.0), (60.0, 30.0)] {
            let px = c.comp(&c.ink, dg, (c.ink_v + tint).clamp(0.0, 255.0), 1.0);
            if let Some(r) = c.look(&px, 4) {
                let v = stake::verdict(&r);
                let ok = matches!(v, Verdict::Colour | Verdict::Same);
                self.add1(group, at, "colour", "色だけ", Truth::Keep, &r, ok, None, None);
            }
        }
        for al in [0.6f32, 0.3] {
            let px = c.comp(&c.ink, 0.0, c.ink_v, al);
            if let Some(r) = c.look(&px, 4) {
                let v = stake::verdict(&r);
                self.add1(group, at, "fade", "薄くなる", Truth::Keep, &r, v == Verdict::Colour, Some(r.c - al), None);
            }
        }
        let px = c.comp(&c.ink, 0.0, c.ink_v, 0.04);
        if let Some(r) = c.look(&px, 4) {
            let v = stake::verdict(&r);
            self.add1(group, at, "gone", "消える", Truth::Gone, &r, v == Verdict::Gone, None, None);
        }
        // 難しい場面（研究 §2.1）: 1 節（1〜3 字）だけ、同じ行の別の節の字に替わる（数が 1 つ替わる・語が 1 つ替わる）
        let segs = c.stake.segs.len();
        if segs >= 2 {
            for _ in 0..2 {
                let j = rng.pick(segs);
                let k = (j + 1 + rng.pick(segs - 1)) % segs;
                let px = c.comp(&c.swap_seg(j, k, 0.0, 1.0), 0.0, c.ink_v, 1.0);
                if let Some(r) = c.look(&px, 4) {
                    let ok = stake::act(&r, stake::verdict(&r)) != Act::Keep;
                    self.add1(group, at, "one_seg", "1 節だけ替わる", Truth::Changed, &r, ok, None, None);
                }
            }
            // 1 字ぶん（節の右半分）だけ替わる（「12」→「13」。節より小さな替わり）
            let j = rng.pick(segs);
            let k = (j + 1 + rng.pick(segs - 1)) % segs;
            let px = c.comp(&c.swap_seg(j, k, 0.5, 1.0), 0.0, c.ink_v, 1.0);
            if let Some(r) = c.look(&px, 4) {
                let ok = stake::act(&r, stake::verdict(&r)) != Act::Keep;
                self.add1(group, at, "half_seg", "1 字ぶんだけ替わる", Truth::Changed, &r, ok, None, None);
            }
        }
        // 字の後ろの地に模様が出る（字は同じ）
        for ph in [0.0f32, 1.7] {
            let amp = rng.range(12.0, 30.0);
            let (fx, fy) = (rng.range(0.05, 0.5), rng.range(0.05, 0.5));
            let mut lum: Vec<f32> = plain.iter().map(|v| *v as f32).collect();
            for y in 0..c.h {
                for x in 0..c.w {
                    let k = y * c.w + x;
                    let wgt = 1.0 - c.ink[k].clamp(0.0, 1.0);
                    lum[k] += wgt * amp * (fx * x as f32 + fy * y as f32 + ph).sin();
                }
            }
            if let Some(r) = c.look(&to_u8(&lum), 4) {
                let ok = matches!(stake::verdict(&r), Verdict::Same | Verdict::Colour);
                self.add1(group, at, "texture", "地に模様", Truth::Keep, &r, ok, None, None);
            }
        }
        // 画素のざらつき（圧縮・拡大の揺らぎ）
        {
            let amp = rng.range(3.0, 10.0);
            let lum: Vec<f32> = plain.iter().map(|v| *v as f32 + amp * (2.0 * rng.next() - 1.0)).collect();
            if let Some(r) = c.look(&to_u8(&lum), 4) {
                let ok = matches!(stake::verdict(&r), Verdict::Same | Verdict::Colour);
                self.add1(group, at, "noise", "ざらつき", Truth::Keep, &r, ok, None, None);
            }
        }
        // 半透明の帯が上半分に乗る（字は同じ、上半分だけ暗い）
        {
            let px = c.band(&plain, rng.range(0.3, 0.6));
            if let Some(r) = c.look(&px, 4) {
                let ok = matches!(stake::verdict(&r), Verdict::Same | Verdict::Colour);
                self.add1(group, at, "band", "半分に帯", Truth::Keep, &r, ok, None, None);
            }
        }
        // 小さな物（ゲームの矢印・アイコン 10x14）が字の上に乗る。字が替わったのと形では分けにくい
        {
            let ox = c.stake.x0 as usize + rng.pick(c.stake.nc.saturating_sub(10).max(1));
            let oy = (c.stake.y0 as usize + c.stake.nr / 2).saturating_sub(7);
            if let Some(r) = c.look(&c.occlude(&plain, ox, oy), 4) {
                let ok = stake::act(&r, stake::verdict(&r)) != Act::Hide;
                self.add1(group, at, "occlude", "小さな物が乗る", Truth::Occlude, &r, ok, None, None);
            }
        }
        // 別の行の字に替わる（同じ地・同じ字の色で、別の行の字の形）
        if crops.len() > 1 {
            let o = &crops[(i + 7) % crops.len()];
            let px = c.comp(&c.other_ink(o), 0.0, c.ink_v, 1.0);
            if let Some(r) = c.look(&px, 6) {
                let ok = stake::act(&r, stake::verdict(&r)) != Act::Keep;
                self.add1(group, at, "other_line", "別の行の字に替わる", Truth::Changed, &r, ok, None, None);
            }
        }
        // 1 字（節）ずつの波（±2 px）を 30 コマ: 判定（1 コマずつ）と、動き方
        if segs >= 3 {
            let mut track = Track::new(c.stake.nr);
            let ph = rng.range(0.0, 6.28);
            for f in 0..30 {
                let mut wv = vec![0f32; c.w * c.h];
                let sg = &c.stake.segs;
                let mut truth = Vec::new();
                for (j, s) in sg.iter().enumerate() {
                    let d = 2.0 * (ph + f as f32 * 0.5 + j as f32 * 0.7).sin();
                    truth.push(d);
                    let moved = warp(&c.ink, c.w, c.h, 1.0, 0.0, 0.0, d);
                    let x0 = c.stake.x0 as usize;
                    let lo = if j == 0 { 0 } else { x0 + (sg[j - 1].b + s.a) / 2 };
                    let hi = if j + 1 == sg.len() { c.w } else { x0 + (s.b + sg[j + 1].a) / 2 };
                    for y in 0..c.h {
                        wv[y * c.w + lo..y * c.w + hi].copy_from_slice(&moved[y * c.w + lo..y * c.w + hi]);
                    }
                }
                let px = c.comp(&wv, 0.0, c.ink_v, 1.0);
                if let Some(r) = c.look(&px, 6) {
                    let v = stake::verdict(&r);
                    let e = r.segs.iter().zip(&truth).map(|(o, t)| (o.1 - t).abs()).fold(0.0, f32::max);
                    // 3〜6 節の波は、1 枚では傾き・ずれと区別できない（直線に乗ってしまう）。どれでもよく、決めるのは動き方
                    let ok = matches!(v, Verdict::Wobble | Verdict::Moved | Verdict::Same | Verdict::Rotated);
                    if f % 3 == 0 {
                        self.add1(group, at, "wave", "1 字ずつの波（判定）", Truth::Move, &r, ok, Some(e), None);
                    }
                    track.push(f as f32 / 30.0, &r);
                }
            }
            let ok = matches!(track.motion(), stake::Motion::Wobble { .. });
            let t = self.single.iter().position(|(k, ..)| *k == "wave_motion");
            let t = match t {
                Some(t) => t,
                None => {
                    self.single.push(("wave_motion", "1 字ずつの波（動き方）", Truth::Ambig, Tally::default()));
                    self.single.len() - 1
                }
            };
            let e = &mut self.single[t].3;
            e.n += 1;
            e.ok += u32::from(ok);
        }
    }

    /// コマをまたぐ場面（10 コマ。30 fps）。字の替わりは 3 コマめから。
    fn sequences(&mut self, group: &str, crops: &[Crop], i: usize, c: &Crop, rng: &mut Rng) {
        let at = (i, c);
        let plain = c.plain();
        let segs = c.stake.segs.len();
        let keep = |px: &Vec<u8>| (px.clone(), Truth::Keep, Some((0.0, 0.0)));
        // 替わった字が残る（1 節・1 字ぶん）
        if segs >= 2 {
            for (key, name, from) in
                [("seg_stays", "1 節が替わって残る", 0.0f32), ("half_stays", "1 字ぶんが替わって残る", 0.5)]
            {
                let j = rng.pick(segs);
                let k = (j + 1 + rng.pick(segs - 1)) % segs;
                let changed = c.comp(&c.swap_seg(j, k, from, 1.0), 0.0, c.ink_v, 1.0);
                let frames: Vec<_> = (0..10)
                    .map(|f| if f < 3 { keep(&plain) } else { (changed.clone(), Truth::Changed, None) })
                    .collect();
                self.run_seq(group, at, key, name, &frames);
            }
        }
        // 替わった行が残る
        if crops.len() > 1 {
            let o = &crops[(i + 7) % crops.len()];
            let changed = c.comp(&c.other_ink(o), 0.0, c.ink_v, 1.0);
            let frames: Vec<_> =
                (0..10).map(|f| if f < 3 { keep(&plain) } else { (changed.clone(), Truth::Changed, None) }).collect();
            self.run_seq(group, at, "line_stays", "別の行に替わって残る", &frames);
        }
        // 波が戻る: 1 節が 2 コマだけ縦に 2〜3 px ずれて、戻る（字は同じ）
        if segs >= 3 {
            let j = rng.pick(segs);
            let d = rng.range(2.0, 3.0) * if rng.next() < 0.5 { -1.0 } else { 1.0 };
            let lifted = c.comp(&c.lift_seg(j, d), 0.0, c.ink_v, 1.0);
            let frames: Vec<_> = (0..10)
                .map(|f| if (3..5).contains(&f) { (lifted.clone(), Truth::Keep, None) } else { keep(&plain) })
                .collect();
            self.run_seq(group, at, "wave_returns", "1 節の波が戻る", &frames);
        }
        // 帯が通る: 3 コマだけ上半分が暗い
        {
            let banded = c.band(&plain, rng.range(0.3, 0.6));
            let frames: Vec<_> = (0..10)
                .map(|f| if (3..6).contains(&f) { (banded.clone(), Truth::Keep, None) } else { keep(&plain) })
                .collect();
            self.run_seq(group, at, "band_passes", "帯が通る", &frames);
        }
        // 小さな物が通る: 3 コマ、字の上を右へ
        {
            let ox = c.stake.x0 as usize + rng.pick(c.stake.nc.saturating_sub(40).max(1));
            let oy = (c.stake.y0 as usize + c.stake.nr / 2).saturating_sub(7);
            let frames: Vec<_> = (0..10)
                .map(|f| {
                    if (3..6).contains(&f) {
                        (c.occlude(&plain, ox + 12 * (f - 3), oy), Truth::Occlude, None)
                    } else {
                        keep(&plain)
                    }
                })
                .collect();
            self.run_seq(group, at, "occluder_passes", "小さな物が通る", &frames);
        }
        // 薄くなって消える: 6 コマで 1 → 0.25、そのあと消える
        {
            let frames: Vec<_> = (0..10)
                .map(|f| {
                    if f < 6 {
                        (c.comp(&c.ink, 0.0, c.ink_v, 1.0 - 0.15 * f as f32), Truth::Keep, None)
                    } else {
                        (c.comp(&c.ink, 0.0, c.ink_v, 0.03), Truth::Gone, None)
                    }
                })
                .collect();
            self.run_seq(group, at, "fade_gone", "薄くなって消える", &frames);
        }
        // 流れる: 1 コマ 1.5 px 上へ（ずれの当たり）
        {
            let frames: Vec<_> = (0..10)
                .map(|f| {
                    let ty = -1.5 * f as f32;
                    (to_u8(&warp(&c.lum, c.w, c.h, 1.0, 0.0, 0.0, ty)), Truth::Move, Some((0.0, ty)))
                })
                .collect();
            self.run_seq(group, at, "scroll", "流れる（1 コマ 1.5 px）", &frames);
        }
    }

    /// 動き方: 30 コマ（30 fps）の決まった動きを見せ、12 コマめから、動き方の分け方が合っているかを数える
    fn motions(&mut self, crops: &[Crop]) {
        type Pose = (f32, f32, f32, f32, f32); // tx, ty, 倍率, 度, 濃さ
        let tau = std::f32::consts::TAU;
        let seqs: Vec<(&'static str, &'static str, Box<dyn Fn(f32) -> Pose>)> = vec![
            ("止まっている", "still", Box::new(|_t| (0.0, 0.0, 1.0, 0.0, 1.0))),
            (
                "小さく揺れる（±1.5 px・2 Hz）",
                "wobble",
                Box::new(move |t| (0.0, 1.5 * (tau * 2.0 * t).sin(), 1.0, 0.0, 1.0)),
            ),
            (
                "跳ねる（10 px・1.5 Hz）",
                "bounce",
                Box::new(move |t| (0.0, -10.0 * (tau * 0.75 * t).sin().abs(), 1.0, 0.0, 1.0)),
            ),
            ("流れる（27 px / 秒）", "travel", Box::new(|t| (0.0, -27.0 * t, 1.0, 0.0, 1.0))),
            ("大きくなる（1 → 1.2 倍）", "resize", Box::new(|t| (0.0, 0.0, 1.0 + 0.2 * t, 0.0, 1.0))),
            (
                "脈打つ（±8%・1.5 Hz）",
                "pulse",
                Box::new(move |t| (0.0, 0.0, 1.0 + 0.08 * (tau * 1.5 * t).sin(), 0.0, 1.0)),
            ),
            ("傾いていく（0 → 6 度）", "turn", Box::new(|t| (0.0, 0.0, 1.0, 6.0 * t, 1.0))),
            (
                "傾きが行き来する（±4 度）",
                "wobble",
                Box::new(move |t| (0.0, 0.0, 1.0, 4.0 * (tau * 1.5 * t).sin(), 1.0)),
            ),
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
        for (si, (name, want, pose)) in seqs.iter().enumerate() {
            let (mut ok, mut act, mut n) = (0u32, 0u32, 0u32);
            let mut got: HashMap<&'static str, u32> = HashMap::new();
            for c in crops {
                // 跳ねる（±5 px）は、行の高さの 15% か 2 px までなら「小さな揺れ」の決まり（Track::motion）
                let want: &str =
                    if *want == "bounce" && 5.0 <= (0.15 * c.stake.nr as f32).max(2.0) { "wobble" } else { want };
                let mut track = Track::new(c.stake.nr);
                let mut search = stake::SearchPrediction::default();
                let mut judge = Judge::default();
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
                    let px = c.comp(&warp(&c.ink, c.w, c.h, sc, dg, tx, ty), 0.0, c.ink_v, al);
                    let Some(r) = stake::check(&Gray { w: c.w, h: c.h, px: &px }, &c.stake, 8, search.centre(t)) else {
                        break;
                    };
                    let v = judge.step(&r).verdict;
                    if v.trusts_position() {
                        track.push(t, &r);
                    }
                    let motion = track.motion();
                    search.observe(t, &r, v, motion);
                    if f >= 12 {
                        let m = crate::stake_bench::motion_name(motion);
                        if want == "bounce" {
                            let placed = track.placement(motion, r.tx, r.ty);
                            self.bounce.push((placed.1 - ty).abs());
                            self.bounce_held += usize::from(matches!(motion, stake::Motion::Wobble { .. }));
                        }
                        n += 1;
                        ok += u32::from(m == want);
                        act += u32::from(action(m) == action(want));
                        *got.entry(m).or_default() += 1;
                    }
                }
            }
            if self.motion.len() <= si {
                self.motion.push((name, want, 0, 0, 0, HashMap::new()));
            }
            let e = &mut self.motion[si];
            (e.2, e.3, e.4) = (e.2 + ok, e.3 + act, e.4 + n);
            for (k, v) in got {
                *e.5.entry(k).or_default() += v;
            }
        }
    }

    pub fn report(&mut self) {
        if let Some(d) = self.dump.as_mut() {
            let _ = d.flush();
        }
        println!("合成の試し: 絵 {}・切り出した行 {}", self.images, self.crops);
        println!("{:<30} {:>6} {:>8} {:>8}  分け方の内訳", "動き（30 コマ）", "コマ", "分け方", "扱い");
        for (name, _, ok, act, n, got) in &self.motion {
            let mut g: Vec<_> = got.iter().collect();
            g.sort_by_key(|(_, k)| std::cmp::Reverse(**k));
            let p = |x: &u32| 100.0 * *x as f32 / (*n).max(1) as f32;
            let top = g.iter().take(4).map(|(k, v)| format!("{k} {v}")).collect::<Vec<_>>().join("・");
            println!("{:<30} {:>6} {:>7.1}% {:>7.1}%  {}", name, n, p(ok), p(act), top);
        }
        if !self.bounce.is_empty() {
            println!(
                "跳ねるのに付いていく: {} コマ、平均に置いた {}、縦の誤り 中央値 {:.2} px・9 割 {:.2} px",
                self.bounce.len(),
                self.bounce_held,
                pct(&mut self.bounce.clone(), 0.5),
                pct(&mut self.bounce.clone(), 0.9)
            );
        }
        println!();
        println!("1 コマの場面（1 コマだけの決まりで。隠す = 字が変わった・消えた、読む = 隠さずに読み直す）");
        println!(
            "{:<22} {:>6} {:>7} {:>7} {:>7} {:>9} {:>9}  判定の内訳",
            "変化", "試した", "当たり", "隠す", "読む", "誤り中央", "誤り 9 割"
        );
        for (_, name, _, e) in &mut self.single {
            let mut got: Vec<_> = e.got.iter().collect();
            got.sort_by_key(|(_, n)| std::cmp::Reverse(**n));
            let p = |x: u32| 100.0 * x as f32 / e.n.max(1) as f32;
            println!(
                "{:<22} {:>6} {:>6.1}% {:>6.1}% {:>6.1}% {:>9.2} {:>9.2}  {}",
                name,
                e.n,
                p(e.ok),
                p(e.hide),
                p(e.read),
                pct(&mut e.err.clone(), 0.5),
                pct(&mut e.err, 0.9),
                got.iter().take(4).map(|(k, n)| format!("{k:?} {n}")).collect::<Vec<_>>().join("・")
            );
        }
        // 設計 §7 の杭の行（1 コマ）
        let sum = |t: Truth| {
            self.single
                .iter()
                .filter(|s| s.2 == t)
                .fold((0u32, 0u32, 0u32), |a, s| (a.0 + s.3.n, a.1 + s.3.hide, a.2 + s.3.read))
        };
        let (kn, kh, kr) = sum(Truth::Keep);
        let (mn, mh, mr) = sum(Truth::Move);
        let (xn, xh, xr) = sum(Truth::Xform);
        let (cn, ch, cr) = sum(Truth::Changed);
        let (on, oh, _) = sum(Truth::Occlude);
        let mut shifts: Vec<f32> = self
            .single
            .iter()
            .filter(|s| s.0 == "shift_all" || s.0 == "shift_ink")
            .flat_map(|s| s.3.err.clone())
            .collect();
        let p = |a: u32, n: u32| 100.0 * a as f32 / n.max(1) as f32;
        println!();
        println!("設計 §7 の杭の行（1 コマ。線: 隠す誤り 0.5% 以下・見落とし 2% 以下・ずれ 9 割 1 px 以下）");
        println!("  「そのまま」を隠す {:.2}%（{kh}/{kn}）・「ずらす」を隠す {:.2}%（{mh}/{mn}）・「形を変える」を隠す {:.2}%（{xh}/{xn}）", p(kh, kn), p(mh, mn), p(xh, xn));
        println!(
            "  字が変わったの見落とし {:.2}%（{}/{cn}）・読む {:.1}%・隠す {:.1}%",
            p(cn - ch - cr, cn),
            cn - ch - cr,
            p(cr, cn),
            p(ch, cn)
        );
        for key in ["one_seg", "half_seg", "other_line"] {
            if let Some(s) = self.single.iter().find(|s| s.0 == key) {
                let e = &s.3;
                println!(
                    "    {}: 見落とし {:.1}%・読む {:.1}%・隠す {:.1}%（{}）",
                    s.1,
                    p(e.n - e.hide - e.read, e.n),
                    p(e.read, e.n),
                    p(e.hide, e.n),
                    e.n
                );
            }
        }
        println!(
            "  読み直しの頼み（そのまま・ずらす・形を変える）{:.1}%・小さな物が乗る → 隠す {:.1}%（{on}）・ずれ 9 割 {:.2} px（{}）",
            p(kr + mr + xr, kn + mn + xn),
            p(oh, on),
            pct(&mut shifts.clone(), 0.9),
            shifts.len()
        );
        let _ = pct(&mut shifts, 0.5);
        // 群（アプリ・録画）ごと: 隠す誤りの多い順
        let mut groups: Vec<String> = self.groups.keys().map(|(g, _)| g.clone()).collect();
        groups.sort();
        groups.dedup();
        if groups.len() > 1 {
            let row = |g: &str, t: Truth| self.groups.get(&(g.to_string(), t)).copied().unwrap_or((0, 0, 0));
            let mut rows: Vec<(f32, String)> = groups
                .iter()
                .map(|g| {
                    let (kn, kh, kr) = row(g, Truth::Keep);
                    let (mn, mh, mr) = row(g, Truth::Move);
                    let (cn, ch, cr) = row(g, Truth::Changed);
                    let hide = p(kh + mh, kn + mn);
                    (
                        hide,
                        format!(
                            "    {g}: 隠す誤り {:.2}%（{}）・見落とし {:.1}%（{cn}）・読む {:.1}%",
                            hide,
                            kn + mn,
                            p(cn - ch - cr, cn),
                            p(kr + mr, kn + mn)
                        ),
                    )
                })
                .collect();
            rows.sort_by(|a, b| b.0.total_cmp(&a.0));
            println!("  群ごと（{}。隠す誤りの多い順に 6 つ）", groups.len());
            for (_, l) in rows.iter().take(6) {
                println!("{l}");
            }
        }
        // コマをまたぐ場面
        println!();
        println!("コマをまたぐ場面（10 コマ・30 fps。気づく = 変わってから 3 コマ以内に、読む・隠すを出した）");
        println!(
            "{:<24} {:>5} {:>9} {:>9} {:>9} {:>11} {:>9} {:>9}",
            "場面", "回", "隠す誤り", "読む頼み", "気づいた", "気づくまで", "隠した", "ずれ9割"
        );
        let (mut tk, mut th, mut tr, mut tc, mut tf) = (0u32, 0u32, 0u32, 0u32, 0u32);
        for (_, name, e) in &mut self.seq {
            let found = if e.change_runs > 0 { format!("{:.1}%", p(e.found, e.change_runs)) } else { "—".into() };
            let lat = if e.lat.is_empty() { "—".into() } else { format!("{:.0} コマ", pct(&mut e.lat, 0.5)) };
            let hid = if e.change_runs > 0 {
                format!("{:.1}%", p(e.hidden, e.change_runs))
            } else if e.occ_frames > 0 {
                format!("物 {:.1}%", p(e.occ_hide, e.occ_frames))
            } else {
                "—".into()
            };
            let err = if e.err.is_empty() { "—".into() } else { format!("{:.2}", pct(&mut e.err, 0.9)) };
            println!(
                "{:<24} {:>5} {:>8.2}% {:>8.1}% {:>9} {:>11} {:>9} {:>9}",
                name,
                e.runs,
                p(e.keep_hide, e.keep_frames),
                p(e.keep_read, e.keep_frames),
                found,
                lat,
                hid,
                err
            );
            (tk, th, tr, tc, tf) =
                (tk + e.keep_frames, th + e.keep_hide, tr + e.keep_read, tc + e.change_runs, tf + e.found);
        }
        println!(
            "  §7 の行（コマをまたいで）: 字の変わらないコマを隠す {:.2}%（{th}/{tk}）・読む頼み {:.1}%・字が変わったのに 3 コマで気づかない {:.1}%（{}/{tc}）",
            p(th, tk),
            p(tr, tk),
            p(tc - tf, tc),
            tc - tf
        );
    }
}
