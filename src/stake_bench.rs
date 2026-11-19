//! 杭の試し（開発用）: `kasane bench stakes <コマのフォルダ> [--fps 30] [--out 記録.jsonl] [--brute] [--from N] [--to N]`
//!
//! フォルダの最初のコマで K2 の行を見つけて杭を打ち、残りのコマで確かめる。本体の流れ（取り込み・描画）は通さない。
//! 出す数: 杭 1 本・1 コマの確かめの時間、判定の数、動き方（止まる・揺れ・流れる）、揺れのときに訳を置く位置
//! （最近の平均）がどれだけ落ち着くか、`--brute` のときは画素の総当たり（2 次元の差の和）とのずれの食い違い。
//! コマは BMP（`kasane replay-target` と同じフォルダ）。絵は手元だけ。
use std::collections::HashMap;
use std::path::PathBuf;
use std::time::Instant;


use crate::stake::{self, Gray, Motion, SearchPrediction, Track, Verdict};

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

/// 画素の総当たり: `tpl`（最初のコマの箱の明るさ）が、今のコマの (cx, cy) ± r のどこでいちばん合うか（差の和）。
fn brute(img: &Gray, tpl: &[u8], bx: (i32, i32, usize, usize), around: (i32, i32), r: i32) -> Option<(i32, i32, f32)> {
    let (x0, y0, w, h) = bx;
    let mut best: Option<(u64, i32, i32)> = None;
    for dy in around.1 - r..=around.1 + r {
        for dx in around.0 - r..=around.0 + r {
            let (x, y) = (x0 + dx, y0 + dy);
            if x < 0 || y < 0 || x as usize + w > img.w || y as usize + h > img.h {
                continue;
            }
            let mut e = 0u64;
            for j in 0..h {
                let row = &img.px[(y as usize + j) * img.w + x as usize..][..w];
                e += row.iter().zip(&tpl[j * w..(j + 1) * w]).map(|(a, b)| a.abs_diff(*b) as u64).sum::<u64>();
            }
            if best.is_none_or(|b| e < b.0) {
                best = Some((e, dx, dy));
            }
        }
    }
    best.map(|b| (b.1, b.2, b.0 as f32 / (w * h) as f32))
}

/// K2 の行の箱（四隅の外接に、x 高さの 0.4 倍の余白）。
fn line_box(l: &crate::k2::decode::Line) -> (i32, i32, i32, i32) {
    let pad = 0.4 * l.x_height;
    let xs = l.quad.iter().map(|p| p[0]);
    let ys = l.quad.iter().map(|p| p[1]);
    (
        (xs.clone().fold(f32::MAX, f32::min) - pad) as i32,
        (ys.clone().fold(f32::MAX, f32::min) - pad) as i32,
        (xs.fold(f32::MIN, f32::max) + pad) as i32,
        (ys.fold(f32::MIN, f32::max) + pad) as i32,
    )
}

/// 2 つの箱 (x0, y0, x1, y1) の重なりの面積。
fn overlap(a: (i32, i32, i32, i32), b: (i32, i32, i32, i32)) -> i64 {
    let w = (a.2.min(b.2) - a.0.max(b.0)).max(0) as i64;
    let h = (a.3.min(b.3) - a.1.max(b.1)).max(0) as i64;
    w * h
}

pub fn motion_name(m: Motion) -> &'static str {
    match m {
        Motion::Still => "still",
        Motion::Wobble { .. } => "wobble",
        Motion::Bounce { .. } => "bounce",
        Motion::Travel { .. } => "travel",
        Motion::Resize { .. } => "resize",
        Motion::Pulse { .. } => "pulse",
        Motion::Turn { .. } => "turn",
        Motion::Fade { .. } => "fade",
    }
}

struct Run {
    stake: stake::Stake,
    track: Track,
    search: SearchPrediction,
    /// 総当たりの、前のコマの答え
    brute_at: (i32, i32),
    brute_prev: (i32, i32),
    tpl: Vec<u8>,
    verdicts: HashMap<Verdict, u32>,
    motions: HashMap<&'static str, u32>,
    /// (生の ty, 置く位置の ty) の列（揺れの落ち着きを見る）
    ys: Vec<(f32, f32)>,
    out: u32,
    widened: u32,
    /// 続けて「字が変わった」と言った回数
    bad: u32,
    /// 読み直しを頼んだ回数（字が変わった 2 回・消えた・形が合わない 3 回 → その所で打ち直す。本体なら読み直しの頼み）
    rereads: u32,
    /// 打ち直せなかった（字が無くなった）。もう見ない
    dead: bool,
    /// 続けて「分からない」と言った回数
    unsure: u32,
}

pub fn run(args: &[String]) -> i32 {
    let Some(dir) = args.first().map(PathBuf::from) else {
        eprintln!("使い方: kasane bench stakes <コマのフォルダ> [--fps 30] [--out 記録.jsonl] [--brute] [--from N] [--to N]");
        return 2;
    };
    let fps: f32 = arg(args, "--fps").and_then(|v| v.parse().ok()).unwrap_or(30.0);
    if !fps.is_finite() || fps <= 0.0 {
        eprintln!("--fps には正の有限値を指定してください");
        return 2;
    }
    let use_brute = args.iter().any(|a| a == "--brute");
    let mut files: Vec<PathBuf> = match std::fs::read_dir(&dir) {
        Ok(d) => d.filter_map(|e| e.ok().map(|e| e.path())).filter(|p| p.extension().is_some_and(|x| x.eq_ignore_ascii_case("bmp"))).collect(),
        Err(e) => {
            eprintln!("{} を開けません: {e}", dir.display());
            return 1;
        }
    };
    files.sort();
    let from: usize = arg(args, "--from").and_then(|v| v.parse().ok()).unwrap_or(0);
    let to: usize = arg(args, "--to").and_then(|v| v.parse().ok()).unwrap_or(files.len());
    let files = &files[from.min(files.len())..to.min(files.len())];
    if files.len() < 2 {
        eprintln!("コマが 2 枚以上要ります");
        return 1;
    }
    let mut log = arg(args, "--out").and_then(|p| std::fs::File::create(p).ok()).map(std::io::BufWriter::new);
    let Some((bgra, w, h)) = crate::read_bmp(&files[0].to_string_lossy()) else {
        eprintln!("BMP を読めません: {}", files[0].display());
        return 1;
    };
    let _ = unsafe { windows::Win32::System::Com::CoInitializeEx(None, windows::Win32::System::Com::COINIT_MULTITHREADED) };
    let mut det = match crate::k2::Detector::open() {
        Ok(d) => d,
        Err(e) => {
            eprintln!("K2 を開けません: {e}");
            return 1;
        }
    };
    let lines = match det.detect(&bgra, w, h) {
        Ok((l, _)) => l,
        Err(e) => {
            eprintln!("K2: {e}");
            return 1;
        }
    };
    let g0 = stake::luma(&bgra);
    let img0 = Gray { w, h, px: &g0 };
    if args.iter().any(|a| a == "--synth") {
        let boxes: Vec<_> =
            lines.iter().filter(|l| l.score >= crate::k2::MIN_SCORE && l.x_height >= 5.0).map(line_box).collect();
        crate::stake_synth::run(&g0, w, h, &boxes);
        return 0;
    }
    let mut runs: Vec<Run> = Vec::new();
    for l in lines.iter().filter(|l| l.score >= crate::k2::MIN_SCORE && l.x_height >= 5.0) {
        let Some(s) = stake::plant(&img0, line_box(l)) else { continue };
        let tpl: Vec<u8> = (0..s.nr)
            .flat_map(|j| g0[(s.y0 as usize + j) * w + s.x0 as usize..][..s.nc].to_vec())
            .collect();
        let nr = s.nr;
        runs.push(Run {
            stake: s,
            track: Track::new(nr),
            search: SearchPrediction::default(),
            brute_at: (0, 0),
            brute_prev: (0, 0),
            tpl,
            verdicts: HashMap::new(),
            motions: HashMap::new(),
            ys: Vec::new(),
            out: 0,
            widened: 0,
            bad: 0,
            rereads: 0,
            dead: false,
            unsure: 0,
        });
    }
    println!(
        "{}: {w}x{h}・コマ {}・K2 の行 {}・杭 {}（節の数の中央値 {}）",
        dir.display(),
        files.len(),
        lines.len(),
        runs.len(),
        pct(&mut runs.iter().map(|r| r.stake.segs.len() as f32).collect::<Vec<_>>(), 0.5)
    );
    let (mut per_check, mut per_frame, mut gaps) = (Vec::new(), Vec::new(), Vec::new());
    let (mut k2_at, mut k2_lines, mut k2_reads) = (0usize, Vec::new(), 0u32);
    let (mut agree, mut compared) = (0u32, 0u32);
    for (fi, f) in files.iter().enumerate().skip(1) {
        let Some((bgra, fw, fh)) = crate::read_bmp(&f.to_string_lossy()) else { continue };
        if (fw, fh) != (w, h) {
            continue;
        }
        let g = stake::luma(&bgra);
        let img = Gray { w, h, px: &g };
        let t = fi as f32 / fps;
        let mut frame_us = 0f32;
        // 生きている杭の、今の見込みの箱（打ち直しで同じ所に 2 本打たない）
        let mut taken: Vec<(i32, i32, i32, i32)> = runs
            .iter()
            .filter(|r| !r.dead)
            .map(|r| {
                let s = &r.stake;
                let (dx, dy) = r.search.centre(t);
                (s.x0 + dx, s.y0 + dy, s.x0 + dx + s.nc as i32, s.y0 + dy + s.nr as i32)
            })
            .collect();
        for (si, r) in runs.iter_mut().enumerate() {
            if r.dead {
                continue;
            }
            let t0 = Instant::now();
            let pred = r.search.centre(t);
            // 狭く探し、形が合わなければ広げる
            let mut got = None;
            for m in [4usize, 12, 24] {
                match stake::check(&img, &r.stake, m, pred) {
                    Some(x) if (x.rho >= 0.8 && !x.edge) || m == 24 => {
                        got = Some(x);
                        break;
                    }
                    Some(x) => {
                        got = Some(x);
                        r.widened += 1;
                    }
                    None => break,
                }
            }
            let us = t0.elapsed().as_secs_f32() * 1e6;
            per_check.push(us);
            frame_us += us;
            let Some(x) = got else {
                r.search.missed();
                r.out += 1;
                continue;
            };
            let v = stake::verdict(&x);
            *r.verdicts.entry(v).or_default() += 1;
            r.bad = if v == Verdict::Changed { r.bad + 1 } else { 0 };
            r.unsure = if v == Verdict::Unsure { r.unsure + 1 } else { 0 };
            if r.bad >= 2 || v == Verdict::Gone || r.unsure >= 3 {
                // 読み直して、その所に打ち直す（本体なら、その行だけ読む頼み）
                r.rereads += 1;
                let s = &r.stake;
                let (px, py) = (s.x0 + pred.0, s.y0 + pred.1);
                // このコマを K2 で読み直し（コマごとに 1 回）、見込みの箱にいちばん重なる行に打ち直す
                if k2_at != fi {
                    k2_lines = det.detect(&bgra, w, h).map(|(l, _)| l).unwrap_or_default();
                    k2_at = fi;
                    k2_reads += 1;
                }
                let want = (px, py, px + s.nc as i32, py + s.nr as i32);
                let nb = k2_lines
                    .iter()
                    .filter(|l| l.score >= crate::k2::MIN_SCORE && l.x_height >= 5.0)
                    .map(line_box)
                    .map(|b| (overlap(b, want), b))
                    .filter(|(o, _)| *o > 0)
                    .max_by_key(|(o, _)| *o)
                    .map(|(_, b)| b);
                let planted = nb.and_then(|nb| stake::plant(&img, nb)).filter(|n| {
                    !taken.iter().any(|t| overlap(*t, (n.x0, n.y0, n.x0 + n.nc as i32, n.y0 + n.nr as i32)) * 2 > (n.nc * n.nr) as i64)
                });
                if std::env::var_os("KASANE_STAKE_DEBUG").is_some() {
                    eprintln!("replant f{fi} s{si} {v:?} want {want:?} -> {:?}", planted.as_ref().map(|n| (n.x0, n.y0, n.nc, n.nr)));
                }
                match planted {
                    Some(ns) => {
                        taken.push((ns.x0, ns.y0, ns.x0 + ns.nc as i32, ns.y0 + ns.nr as i32));
                        r.tpl = (0..ns.nr).flat_map(|j| g[(ns.y0 as usize + j) * w + ns.x0 as usize..][..ns.nc].to_vec()).collect();
                        r.stake = ns;
                        r.search = SearchPrediction::default();
                        r.brute_at = (0, 0);
                        r.track = Track::new(r.stake.nr);
                    }
                    None => r.dead = true,
                }
                r.bad = 0;
                r.unsure = 0;
                continue;
            }
            if !matches!(v, Verdict::Changed | Verdict::Gone | Verdict::Unsure) {
                r.track.push(t, &x);
            }
            let motion = r.track.motion();
            r.search.observe(t, &x, v, motion);
            let name = motion_name(motion);
            *r.motions.entry(name).or_default() += 1;
            let (_, place_y) = r.track.placement(motion, x.tx, x.ty);
            r.ys.push((x.ty, place_y));
            let mut bfound: Option<(i32, i32)> = None;
            if use_brute && matches!(v, Verdict::Same | Verdict::Moved | Verdict::Wobble | Verdict::Colour) {
                let around = (2 * r.brute_at.0 - r.brute_prev.0, 2 * r.brute_at.1 - r.brute_prev.1);
                let bx = (r.stake.x0, r.stake.y0, r.stake.nc, r.stake.nr);
                // 狭く探して合わなければ（差の平均が 4 を超える）、前の答えのまわりを広く探し直す（総当たりも速い動きを見失う）
                let found = match brute(&img, &r.tpl, bx, around, 5) {
                    Some(b) if b.2 <= 4.0 => Some(b),
                    narrow => match brute(&img, &r.tpl, bx, r.brute_at, 24) {
                        Some(wide) if narrow.is_none_or(|n| wide.2 < n.2) => Some(wide),
                        _ => narrow,
                    },
                };
                if let Some((bdx, bdy, _)) = found {
                    let b = (bdx, bdy);
                    r.brute_prev = r.brute_at;
                    r.brute_at = b;
                    bfound = Some(b);
                    compared += 1;
                    // 横が平らな杭（下線・帯）は、総当たりも横に迷うので、縦だけ比べる
                    let ddx = if r.stake.x_flat { 0 } else { (x.tx.round() as i32 - b.0).abs() };
                    let d = ddx.max((x.ty.round() as i32 - b.1).abs());
                    agree += u32::from(d <= 1);
                    gaps.push(d as f32);
                }
            }
            if let Some(log) = log.as_mut() {
                use std::io::Write;
                let _ = writeln!(
                    log,
                    "{{\"f\":{fi},\"s\":{si},\"v\":\"{v:?}\",\"m\":\"{name}\",\"tx\":{:.2},\"ty\":{:.2},\"rho\":{:.3},\"gap\":{:.3},\"c\":{:.2},\"r\":{:.2},\"how\":\"{:?}\",\"scale\":{:.3},\"rot\":{:.1},\"spread\":{:.2},\"good\":{:.2},\"edge\":{},\"flat\":{},\"b\":{}}}",
                    x.tx, x.ty, x.rho, x.gap, x.c, x.r, x.how, x.scale, x.rot, x.spread, x.good, x.edge, r.stake.x_flat,
                    bfound.map(|b| format!("[{},{}]", b.0, b.1)).unwrap_or("null".into())
                );
            }
        }
        per_frame.push(frame_us / 1e3);
    }
    println!(
        "確かめ 1 回（杭 1 本）: 中央値 {:.0} µs・9 割 {:.0} µs・最大 {:.0} µs。1 コマ（杭 {} 本）: 中央値 {:.2} ms・9 割 {:.2} ms・最大 {:.2} ms",
        pct(&mut per_check.clone(), 0.5),
        pct(&mut per_check.clone(), 0.9),
        pct(&mut per_check, 1.0),
        runs.len(),
        pct(&mut per_frame.clone(), 0.5),
        pct(&mut per_frame.clone(), 0.9),
        pct(&mut per_frame, 1.0)
    );
    let mut total: HashMap<Verdict, u32> = HashMap::new();
    let mut motions: HashMap<&str, u32> = HashMap::new();
    for r in &runs {
        r.verdicts.iter().for_each(|(k, v)| *total.entry(*k).or_default() += v);
        r.motions.iter().for_each(|(k, v)| *motions.entry(k).or_default() += v);
    }
    let mut tv: Vec<_> = total.into_iter().collect();
    tv.sort_by_key(|(_, n)| std::cmp::Reverse(*n));
    println!("判定: {}", tv.iter().map(|(k, n)| format!("{k:?} {n}")).collect::<Vec<_>>().join("・"));
    let mut tm: Vec<_> = motions.into_iter().collect();
    tm.sort_by_key(|(_, n)| std::cmp::Reverse(*n));
    println!(
        "動き方（杭 × コマ）: {}。はみ出し {}、探す幅を広げた {}",
        tm.iter().map(|(k, n)| format!("{k} {n}")).collect::<Vec<_>>().join("・"),
        runs.iter().map(|r| r.out).sum::<u32>(),
        runs.iter().map(|r| r.widened).sum::<u32>()
    );
    let rereads: u32 = runs.iter().map(|r| r.rereads).sum();
    println!(
        "読み直しの頼み {rereads}（1 秒あたり {:.1}。K2 を流したコマ {k2_reads}）・字が無くなって止めた杭 {}",
        rereads as f32 / ((files.len() - 1) as f32 / fps),
        runs.iter().filter(|r| r.dead).count()
    );
    // 揺れの落ち着き: コマごとの位置の動き（1 コマの差の絶対値の平均）を、生のずれと置く位置で
    let step = |f: fn(&(f32, f32)) -> f32, ys: &[(f32, f32)]| -> f32 {
        if ys.len() < 2 {
            return 0.0;
        }
        ys.windows(2).map(|p| (f(&p[1]) - f(&p[0])).abs()).sum::<f32>() / (ys.len() - 1) as f32
    };
    let wob: Vec<&Run> = runs.iter().filter(|r| r.motions.get("wobble").copied().unwrap_or(0) * 2 > r.ys.len() as u32).collect();
    if !wob.is_empty() {
        let raw: f32 = wob.iter().map(|r| step(|p| p.0, &r.ys)).sum::<f32>() / wob.len() as f32;
        let placed: f32 = wob.iter().map(|r| step(|p| p.1, &r.ys)).sum::<f32>() / wob.len() as f32;
        println!("揺れと見た杭 {}: 1 コマあたりの縦の動き 生のずれ {raw:.2} px → 置く位置 {placed:.2} px", wob.len());
    }
    if use_brute {
        println!(
            "総当たりとの食い違い（整数で 1 px 以内）: {agree} / {compared}（{:.1}%）、差の 9 割 {:.0} px",
            100.0 * agree as f32 / compared.max(1) as f32,
            pct(&mut gaps, 0.9)
        );
    }
    // 判定が乱れた杭（字が変わった・消えた・分からない が多い）を、箱と一緒に少しだけ
    let mut odd: Vec<(u32, usize)> = runs
        .iter()
        .enumerate()
        .map(|(i, r)| {
            (
                [Verdict::Changed, Verdict::Gone, Verdict::Unsure].iter().map(|v| r.verdicts.get(v).copied().unwrap_or(0)).sum(),
                i,
            )
        })
        .filter(|(n, _)| *n > 0)
        .collect();
    odd.sort_by_key(|(n, _)| std::cmp::Reverse(*n));
    for (n, i) in odd.iter().take(6) {
        let s = &runs[*i].stake;
        let mut v: Vec<_> = runs[*i].verdicts.iter().collect();
        v.sort_by_key(|(_, n)| std::cmp::Reverse(**n));
        println!(
            "  杭 {i}（{},{} {}x{}・節 {}）: 乱れ {n}・{}",
            s.x0,
            s.y0,
            s.nc,
            s.nr,
            s.segs.len(),
            v.iter().map(|(k, n)| format!("{k:?} {n}")).collect::<Vec<_>>().join(" ")
        );
    }
    0
}
