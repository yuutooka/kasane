//! 杭のスクロールの合成の試し（開発用。docs/stakes-stage-1.5-2026-11-21.md §1.1）:
//! `kasane bench stakes --set <物差しのフォルダ> --scroll [--per-app 2] [--steps 15,30,45,60] [--unknown-dirty]`
//!
//! 物差しの絵（チャットのアプリは除く）の真ん中の帯（高さの 15〜85%）を入れ物にして、中身を 1 コマ `step` px ずつ上か
//! 下へ流す（帯の外は動かない。流れて入ってくる中身は、絵の上下をつないだ物）。帯の中に収まる K2 の行を、出している訳の
//! 行として影の杭（`stake_shadow`）に見せ、杭の観測を毎コマ数える:
//! - 見えている行（流したずれを当てた杭の箱が帯の中に収まる）を隠した数（杭とコマの組あたり）
//! - 帯から半分以上出た行を「出ていく」に分けたか（隠した・分けずに残った）。帯の中にいるのに「出ていく」にした数
//! - 見えている行の位置のずれ（一致 0.8 以上の観測。正解は流した量）
//! - 影の 1 コマの仕事（最初のコマを除く）
//!
//! WGC の変わった所は帯（`--unknown-dirty` で「分からない」）。絵は手元だけ。
use std::collections::HashMap;
use std::path::PathBuf;
use std::sync::Arc;
use std::time::{Duration, Instant};

use crate::geom::Rect;
use crate::stake_bench::{eval_images, key_of, read_frame, K2Cache};
use crate::stake_shadow::{Shadow, Shown};

/// 合成に使わないアプリ（AI のチャット・チャットの書き出し。チャットの画面は材料にしない）
const CHAT: [&str; 3] = ["chatgpt.exe", "claude.exe", "discord.exe"];
/// 訳 1 つあたりの行（影の `MAX_LINES` と同じ）
const LINES_PER: usize = 12;

fn arg(args: &[String], name: &str) -> Option<String> {
    args.iter().position(|a| a == name).and_then(|i| args.get(i + 1)).cloned()
}

fn pct(v: &mut [f32], p: f32) -> f32 {
    if v.is_empty() {
        return f32::NAN;
    }
    v.sort_by(|a, b| a.total_cmp(b));
    v[((v.len() - 1) as f32 * p).round() as usize]
}

#[derive(Default)]
struct Tally {
    scenes: u32,
    /// 見えている行の観測・そのうち隠す・読む・一致 0.8 未満
    vis: u32,
    vis_hide: u32,
    vis_read: u32,
    vis_low: u32,
    /// 帯の縁にかかった行の観測・そのうち隠す
    edge: u32,
    edge_hide: u32,
    /// 帯から半分以上出た杭: 「出ていく」に分けた・その前に隠した・どちらでもない（出たあと別の所に合わせ続けた等）
    left: u32,
    left_leaving: u32,
    left_hidden: u32,
    left_other: u32,
    /// そのうち、出たあと一度も見られなかった（持ち時間で回された・場面が終わった）
    left_unseen: u32,
    /// 帯の中に収まっているのに「出ていく」にした
    leaving_inside: u32,
    /// 見えている行のずれの誤差（px）
    err: Vec<f32>,
    /// 影の 1 コマの仕事（µs、最初のコマを除く）
    us: Vec<f32>,
    /// 見えている行を隠した例（アプリ・step・向き・杭の世代）
    examples: Vec<String>,
}

impl Tally {
    fn line(&mut self, name: &str) {
        let pc = |a: u32, b: u32| if b == 0 { f32::NAN } else { 100.0 * a as f32 / b as f32 };
        println!(
            "{name:>8}: 場面 {:>3}  見えている行 {:>6} 組: 隠す {:>4} ({:.2}%) 読む {:>3} 一致0.8未満 {:>4} ({:.1}%) | 縁 {:>5} 組: 隠す {:>3} | \
             出た杭 {:>4}: 出ていく {:>4} ({:.1}%) 隠した {:>3} ほか {:>3}（見られず {:>3}） | 中なのに出ていく {:>3} | ずれ p50 {:.2} p90 {:.2} p99 {:.2} px | \
             仕事 p50 {:.2} p90 {:.2} ms",
            self.scenes,
            self.vis,
            self.vis_hide,
            pc(self.vis_hide, self.vis),
            self.vis_read,
            self.vis_low,
            pc(self.vis_low, self.vis),
            self.edge,
            self.edge_hide,
            self.left,
            self.left_leaving,
            pc(self.left_leaving, self.left),
            self.left_hidden,
            self.left_other,
            self.left_unseen,
            self.leaving_inside,
            pct(&mut self.err, 0.5),
            pct(&mut self.err, 0.9),
            pct(&mut self.err, 0.99),
            pct(&mut self.us, 0.5) / 1000.0,
            pct(&mut self.us, 0.9) / 1000.0,
        );
    }

    fn add(&mut self, o: &Tally) {
        self.scenes += o.scenes;
        self.vis += o.vis;
        self.vis_hide += o.vis_hide;
        self.vis_read += o.vis_read;
        self.vis_low += o.vis_low;
        self.edge += o.edge;
        self.edge_hide += o.edge_hide;
        self.left += o.left;
        self.left_leaving += o.left_leaving;
        self.left_hidden += o.left_hidden;
        self.left_other += o.left_other;
        self.left_unseen += o.left_unseen;
        self.leaving_inside += o.leaving_inside;
        self.err.extend(&o.err);
        self.us.extend(&o.us);
        self.examples.extend(o.examples.iter().cloned());
    }
}

/// 1 つの場面: 絵 `src` の帯 [vt, vb) の中身を、1 コマ `step` px ずつ `dir`（+1 = 上へ、-1 = 下へ）流す。
#[allow(clippy::too_many_arguments)]
fn scene(
    src: &[u8],
    w: usize,
    h: usize,
    lines: &[Rect],
    (vt, vb): (i32, i32),
    step: i32,
    dir: i32,
    unknown: bool,
    tag: &str,
    dump: &mut Option<std::fs::File>,
) -> Tally {
    let mut t = Tally { scenes: 1, ..Tally::default() };
    // 訳: 上から 12 行ずつ
    let mut shown: Vec<Shown> = lines
        .chunks(LINES_PER)
        .enumerate()
        .map(|(i, ls)| {
            let rect = ls.iter().copied().reduce(crate::geom::union).unwrap_or_default();
            Shown {
                id: 100 + i as u64,
                hash: 0x5eed_0000 + i as u64,
                chars: 10 * ls.len(),
                rect,
                paused: false,
                container: 1,
                lines: ls.to_vec(),
            }
        })
        .collect();
    let vh = vb - vt;
    // 帯の中の行が全部出て、そのあと杭が見られるまで（持ち時間で回された杭も見られるように）
    let frames = (vh + step - 1) / step + 10;
    let mut shadow = Shadow::bench();
    let t0 = Instant::now();
    // 杭の世代 → (打ったコマ, 箱 x0, y0, w, h)
    let mut planted: HashMap<u64, (i32, i32, i32, i32, i32)> = HashMap::new();
    // 帯から半分以上出た杭の、その後: 0 = まだ, 1 = 出ていく, 2 = 隠した
    let mut fate: HashMap<u64, u8> = HashMap::new();
    let mut hidden: HashMap<u64, bool> = HashMap::new();
    let mut alive: HashMap<u64, i32> = HashMap::new();
    let mut seen_out: std::collections::HashSet<u64> = std::collections::HashSet::new();
    let band = Rect { x: 0, y: vt, w: w as i32, h: vh };
    for f in 0..frames {
        let s = f * step * dir;
        let mut px = src.to_vec();
        for y in vt..vb {
            let sy = (y + s).rem_euclid(h as i32) as usize;
            let (a, b) = (y as usize * w * 4, sy * w * 4);
            px[a..a + w * 4].copy_from_slice(&src[b..b + w * 4]);
        }
        let img = Arc::new(crate::wgc::Frame {
            w: w as u32,
            h: h as u32,
            bgra: px,
            origin: (0, 0),
            id: f as u64 + 1,
            time: 0,
            dirty: None,
        });
        let dirty = if f == 0 || unknown { None } else { Some(vec![band]) };
        let at = t0 + Duration::from_millis(33 * f as u64);
        let started = Instant::now();
        let rows = shadow.bench_frame(img, dirty, shown.clone(), at, 33 * f as u64);
        // 訳の杭が 1 本も残らなくなったら、その訳は消す（今の作りが、流れて見えなくなった訳を片付けたとみなす。消さないと
        // 影は同じ箱に、いまそこにある物で打ち直す）
        for row in &rows {
            let p = row["p"].as_u64().unwrap_or(0);
            match row["k"].as_str() {
                Some("plant") => *alive.entry(p).or_insert(0) += 1,
                Some("drop") if row["gen"].as_u64().unwrap_or(0) > 0 => *alive.entry(p).or_insert(1) -= 1,
                _ => {}
            }
        }
        shown.retain(|s| alive.get(&s.id).is_none_or(|n| *n > 0));
        let _ = started;
        if f > 0 {
            t.us.push(shadow.bench_cost_us());
        }
        // 杭の箱が、打ったコマからいまのコマまでに流れた所
        let truth = |g: &(i32, i32, i32, i32, i32)| {
            let dy = -(s - g.0 * step * dir);
            (Rect { x: g.1, y: g.2 + dy, w: g.3, h: g.4 }, dy)
        };
        let inside = |r: Rect| r.y >= vt && r.y + r.h <= vb;
        let half_out = |r: Rect| {
            let o = (r.y + r.h).min(vb) - r.y.max(vt);
            2 * o.max(0) < r.h
        };
        for row in &rows {
            let k = row["k"].as_str().unwrap_or("");
            let gen = row["gen"].as_u64().unwrap_or(0);
            if let Some(d) = dump.as_mut() {
                use std::io::Write;
                let (r, dy) = planted.get(&gen).map(truth).unwrap_or_default();
                let mut row = row.clone();
                row["scene"] = tag.into();
                row["fr"] = f.into();
                row["true_dy"] = dy.into();
                row["true_y"] = r.y.into();
                row["band"] = serde_json::json!([vt, vb]);
                let _ = writeln!(d, "{row}");
            }
            match k {
                "plant" => {
                    let b = &row["box"];
                    let v = |i: usize| b[i].as_i64().unwrap_or(0) as i32;
                    planted.insert(gen, (f, v(0), v(1), v(2), v(3)));
                }
                "drop" if row["why"] == "leaving" => {
                    fate.entry(gen).or_insert(1);
                }
                "obs" => {
                    let Some(g) = planted.get(&gen) else { continue };
                    let (r, dy) = truth(g);
                    if row["leaving"].as_bool() == Some(true) {
                        // 帯の縁にかかった行（半分未満出た）を「出ていく」にしたのは数えない（入れ物の広がりは、杭が
                        // 見えていた所なので、帯より狭いことがある）
                        if inside(r) {
                            t.leaving_inside += 1;
                        }
                        continue;
                    }
                    let hide = row["hide"].as_bool() == Some(true);
                    if hide {
                        hidden.insert(gen, true);
                    }
                    if inside(r) {
                        t.vis += 1;
                        t.vis_hide += u32::from(hide);
                        t.vis_read += u32::from(row["read"].as_bool() == Some(true));
                        let rho = row["rho"].as_f64().unwrap_or(0.0);
                        if rho < 0.8 {
                            t.vis_low += 1;
                        } else {
                            let ex = row["tx"].as_f64().unwrap_or(0.0).abs() as f32;
                            let ey = (row["ty"].as_f64().unwrap_or(0.0) as f32 - dy as f32).abs();
                            t.err.push(ex.max(ey));
                        }
                        if hide && t.examples.len() < 6 {
                            t.examples.push(format!("{tag} f{f} gen{gen} v={} rho={rho:.2}", row["v"]));
                        }
                    } else if !half_out(r) {
                        t.edge += 1;
                        t.edge_hide += u32::from(hide);
                    } else {
                        seen_out.insert(gen);
                        if hide {
                            fate.entry(gen).or_insert(2);
                        }
                    }
                }
                _ => {}
            }
        }
    }
    // 帯から半分以上出た杭（最後のコマで）
    let s_end = (frames - 1) * step * dir;
    for (gen, g) in &planted {
        let dy = -(s_end - g.0 * step * dir);
        let r = Rect { x: g.1, y: g.2 + dy, w: g.3, h: g.4 };
        let o = (r.y + r.h).min(vb) - r.y.max(vt);
        if 2 * o.max(0) >= r.h {
            continue;
        }
        t.left += 1;
        match fate.get(gen) {
            Some(1) if !hidden.contains_key(gen) => t.left_leaving += 1,
            Some(_) => t.left_hidden += 1,
            None if hidden.contains_key(gen) => t.left_hidden += 1,
            None => {
                t.left_other += 1;
                t.left_unseen += u32::from(!seen_out.contains(gen));
            }
        }
    }
    t
}

pub fn run(args: &[String]) -> i32 {
    let Some(set) = arg(args, "--set").map(PathBuf::from) else {
        eprintln!("使い方: kasane bench stakes --set <物差しのフォルダ> --scroll [--per-app 2] [--steps 15,30,45,60] [--unknown-dirty]");
        return 2;
    };
    let per_app: usize = arg(args, "--per-app").and_then(|v| v.parse().ok()).unwrap_or(2);
    let steps: Vec<i32> = arg(args, "--steps")
        .unwrap_or_else(|| "15,30,45,60".into())
        .split(',')
        .filter_map(|v| v.trim().parse().ok())
        .collect();
    let unknown = args.iter().any(|a| a == "--unknown-dirty");
    let mut dump = arg(args, "--dump").and_then(|p| std::fs::File::create(p).ok());
    let only = arg(args, "--app");
    let mut k2 = K2Cache::open(set.join("stake-k2.json"));
    let mut by_step: Vec<(i32, Tally)> = steps.iter().map(|&s| (s, Tally::default())).collect();
    let mut apps = 0;
    let mut last_app = String::new();
    for (app, p) in eval_images(&set, per_app) {
        if CHAT.contains(&app.as_str()) || crate::pipeline::kind_of(&app) == "chat" {
            continue;
        }
        if only.as_ref().is_some_and(|o| *o != app) {
            continue;
        }
        let Some((bgra, w, h)) = read_frame(&p) else {
            eprintln!("読めません: {}", p.display());
            continue;
        };
        let boxes = match k2.boxes(&key_of(&p), &bgra, w, h) {
            Ok(b) => b,
            Err(e) => {
                eprintln!("K2: {e}");
                return 1;
            }
        };
        let (vt, vb) = ((h as f32 * 0.15) as i32, (h as f32 * 0.85) as i32);
        let mut lines: Vec<Rect> = boxes
            .iter()
            .map(|b| Rect { x: b.0, y: b.1, w: b.2 - b.0, h: b.3 - b.1 })
            .filter(|r| {
                // 行らしい箱だけ（K2 の箱は字の高さの 0.4 倍の余白つき。高さ 64 px を超えるのは見出しか、数行をまとめた箱）
                r.y >= vt
                    && r.y + r.h <= vb
                    && (8..=64).contains(&r.h)
                    && r.w >= r.h
                    && r.x >= 0
                    && r.x + r.w <= w as i32
            })
            .collect();
        if lines.len() < 3 {
            continue;
        }
        lines.sort_by_key(|r| (r.y, r.x));
        if app != last_app {
            apps += 1;
            last_app = app.clone();
        }
        for (step, tally) in by_step.iter_mut() {
            for dir in [1, -1] {
                let tag = format!("{app} {} step {step} dir {dir}", key_of(&p));
                tally.add(&scene(&bgra, w, h, &lines, (vt, vb), *step, dir, unknown, &tag, &mut dump));
            }
        }
    }
    k2.save();
    println!("スクロールの合成（アプリ {apps}、WGC の変わった所: {}）", if unknown { "分からない" } else { "帯" });
    let mut all = Tally::default();
    for (step, t) in by_step.iter_mut() {
        t.line(&format!("{step} px"));
        all.add(t);
    }
    all.line("全部");
    for e in all.examples.iter().take(20) {
        println!("  隠した例: {e}");
    }
    0
}
