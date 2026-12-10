use std::collections::{BTreeMap, HashMap};
use std::path::{Path, PathBuf};
use std::time::Instant;

use crate::stake::{self, Bgra, Gray, Judge, Motion, Reading, SearchPrediction, Track, Verdict};

type Bx = (i32, i32, i32, i32);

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
fn line_box(l: &crate::k2::decode::Line) -> Bx {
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
fn overlap(a: Bx, b: Bx) -> i64 {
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

/// K2 で見つけた行の箱（点数と x 高さで落としたあと）を、コマのファイルの名前ごとに覚えておく所。
pub(crate) struct K2Cache {
    path: PathBuf,
    frames: BTreeMap<String, Vec<Bx>>,
    det: Option<crate::k2::Detector>,
    changed: bool,
    /// このたび K2 を流した回数（覚えていなかったコマ）
    runs: u32,
}

impl K2Cache {
    pub(crate) fn open(path: PathBuf) -> K2Cache {
        let mut frames = BTreeMap::new();
        if let Some(v) = std::fs::read(&path).ok().and_then(|b| serde_json::from_slice::<serde_json::Value>(&b).ok()) {
            for (k, list) in v["frames"].as_object().into_iter().flatten() {
                let boxes = list
                    .as_array()
                    .into_iter()
                    .flatten()
                    .filter_map(|b| {
                        let n = |i: usize| b.get(i).and_then(|x| x.as_i64()).map(|x| x as i32);
                        Some((n(0)?, n(1)?, n(2)?, n(3)?))
                    })
                    .collect();
                frames.insert(k.clone(), boxes);
            }
        }
        K2Cache { path, frames, det: None, changed: false, runs: 0 }
    }

    pub(crate) fn boxes(&mut self, key: &str, bgra: &[u8], w: usize, h: usize) -> Result<Vec<Bx>, String> {
        if let Some(b) = self.frames.get(key) {
            return Ok(b.clone());
        }
        if self.det.is_none() {
            let _ = unsafe {
                windows::Win32::System::Com::CoInitializeEx(None, windows::Win32::System::Com::COINIT_MULTITHREADED)
            };
            self.det = Some(crate::k2::Detector::open().map_err(|e| format!("K2 を開けません: {e}"))?);
        }
        let lines = self.det.as_mut().expect("K2").detect(bgra, w, h)?.0;
        let boxes: Vec<Bx> =
            lines.iter().filter(|l| l.score >= crate::k2::MIN_SCORE && l.x_height >= 5.0).map(line_box).collect();
        self.frames.insert(key.to_string(), boxes.clone());
        self.changed = true;
        self.runs += 1;
        Ok(boxes)
    }

    pub(crate) fn save(&self) {
        if !self.changed {
            return;
        }
        let frames: serde_json::Map<String, serde_json::Value> = self
            .frames
            .iter()
            .map(|(k, v)| (k.clone(), serde_json::json!(v.iter().map(|b| [b.0, b.1, b.2, b.3]).collect::<Vec<_>>())))
            .collect();
        let doc = serde_json::json!({ "about": "kasane bench stakes: K2 の行の箱（score >= MIN_SCORE・x 高さ >= 5）", "frames": frames });
        if let Err(e) = std::fs::write(&self.path, serde_json::to_vec_pretty(&doc).unwrap_or_default()) {
            eprintln!("{} に書けません: {e}", self.path.display());
        }
    }
}

pub(crate) fn key_of(p: &Path) -> String {
    p.file_name().map(|n| n.to_string_lossy().into_owned()).unwrap_or_default()
}

pub(crate) fn read_frame(p: &Path) -> Option<(Vec<u8>, usize, usize)> {
    if p.extension().is_some_and(|x| x.eq_ignore_ascii_case("png")) {
        crate::evalset::load_png_bgra(p)
    } else {
        crate::read_bmp(p)
    }
}

fn frames_in(dir: &Path) -> Result<Vec<PathBuf>, String> {
    let mut files: Vec<PathBuf> = std::fs::read_dir(dir)
        .map_err(|e| format!("{} を開けません: {e}", dir.display()))?
        .filter_map(|e| e.ok().map(|e| e.path()))
        .filter(|p| p.extension().is_some_and(|x| x.eq_ignore_ascii_case("bmp") || x.eq_ignore_ascii_case("png")))
        .collect();
    files.sort();
    Ok(files)
}

struct Run {
    stake: stake::Stake,
    track: Track,
    search: SearchPrediction,
    judge: Judge,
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
    /// 読み直しを頼んだ回数（本体なら、その行だけ読む頼み。ここでは K2 の行に打ち直す）
    rereads: u32,
    /// 隠したコマ
    hides: u32,
    /// 1 つの節だけ合わない・形が崩れたと言ったコマ
    doubts: u32,
    /// 打ち直せなかった（字が無くなった）。もう見ない
    dead: bool,
    /// 前のコマで、狭い幅（m = 4）で決まった観測と、そのときの見込みのずれ（変わった所に重ならなければ使い回す）
    cache: Option<((i32, i32), Reading)>,
    /// 使い回した回数
    reused: u32,
    /// ±24 px まで広げても形が合わなかった（行はその場で崩れている）。読み直すか形が合うまで、広げ直さない
    wide_miss: bool,
}

/// 変わった所だけ確かめるときの升の大きさ（px）
const CELL: usize = 16;
/// 変わった所に重ならなくても、この間（コマ）に 1 回は確かめ直す（杭ごとにずらす）
const REFRESH: usize = 60;

/// 前のコマから 1 画素でも変わった升（WGC の DirtyRegions の代わり。しきいを置かず、バイトが違えば変わったとする）。
fn dirty_cells(prev: &[u8], cur: &[u8], w: usize, h: usize) -> (Vec<bool>, usize) {
    let cols = w.div_ceil(CELL);
    let mut cell = vec![false; cols * h.div_ceil(CELL)];
    for y in 0..h {
        let (a, b) = (&prev[y * w * 4..(y + 1) * w * 4], &cur[y * w * 4..(y + 1) * w * 4]);
        if a == b {
            continue;
        }
        for cx in 0..cols {
            let (x0, x1) = (cx * CELL * 4, ((cx + 1) * CELL).min(w) * 4);
            if !cell[(y / CELL) * cols + cx] && a[x0..x1] != b[x0..x1] {
                cell[(y / CELL) * cols + cx] = true;
            }
        }
    }
    (cell, cols)
}

/// 物差しの絵（`<フォルダ>\img\<アプリ>_<時刻>.png`）から、アプリごとに n 枚（並びの中で等間隔に）。
pub(crate) fn eval_images(dir: &Path, per_app: usize) -> Vec<(String, PathBuf)> {
    let mut by: BTreeMap<String, Vec<PathBuf>> = BTreeMap::new();
    for p in frames_in(&dir.join("img")).unwrap_or_default() {
        let name = key_of(&p);
        let app = name.rsplit_once('_').map(|(a, _)| a.to_string()).unwrap_or(name);
        by.entry(app).or_default().push(p);
    }
    let mut out = Vec::new();
    for (app, list) in by {
        let n = per_app.min(list.len());
        for i in 0..n {
            out.push((app.clone(), list[i * list.len() / n].clone()));
        }
    }
    out
}

fn synth_set(args: &[String]) -> i32 {
    let mut syn = crate::stake_synth::Synth::new(arg(args, "--dump").as_deref());
    let per_app: usize = arg(args, "--per-app").and_then(|v| v.parse().ok()).unwrap_or(2);
    let mut inputs: Vec<(String, PathBuf, PathBuf)> = Vec::new(); // (群, 絵, 覚えの置き場)
    if let Some(set) = arg(args, "--set").map(PathBuf::from) {
        let cache = set.join("stake-k2.json");
        for (app, p) in eval_images(&set, per_app) {
            inputs.push((app, p, cache.clone()));
        }
    }
    let takes = ["--set", "--per-app", "--dump", "--fps", "--out", "--from", "--to"];
    let mut skip = false;
    for a in args {
        if skip {
            skip = false;
            continue;
        }
        if takes.contains(&a.as_str()) {
            skip = true;
            continue;
        }
        if a.starts_with("--") {
            continue;
        }
        let dir = PathBuf::from(a);
        if let Some(first) = frames_in(&dir).ok().and_then(|f| f.into_iter().next()) {
            let name = key_of(&dir);
            inputs.push((name, first, dir.join("stake-k2.json")));
        }
    }
    let mut caches: HashMap<PathBuf, K2Cache> = HashMap::new();
    for (k, (group, img, cache)) in inputs.iter().enumerate() {
        let Some((bgra, w, h)) = read_frame(img) else {
            eprintln!("読めません: {}", img.display());
            continue;
        };
        let c = caches.entry(cache.clone()).or_insert_with(|| K2Cache::open(cache.clone()));
        let boxes = match c.boxes(&key_of(img), &bgra, w, h) {
            Ok(b) => b,
            Err(e) => {
                eprintln!("K2: {e}");
                return 1;
            }
        };
        let g = stake::luma(&bgra);
        syn.image(group, &g, w, h, &boxes, 7 + k as u64);
    }
    for c in caches.values() {
        c.save();
    }
    syn.report();
    0
}

pub fn run(args: &[String]) -> i32 {
    if args.iter().any(|a| a == "--scroll") {
        return crate::stake_scroll::run(args);
    }
    if args.iter().any(|a| a == "--set") {
        return synth_set(args);
    }
    let Some(dir) = args.first().map(PathBuf::from) else {
        eprintln!("使い方: kasane bench stakes <コマのフォルダ> [--fps 30] [--out 記録.jsonl] [--brute] [--from N] [--to N] [--synth]");
        return 2;
    };
    if args.iter().any(|a| a == "--synth") {
        return synth_set(args);
    }
    let fps: f32 = arg(args, "--fps").and_then(|v| v.parse().ok()).unwrap_or(30.0);
    if !fps.is_finite() || fps <= 0.0 {
        eprintln!("--fps には正の有限値を指定してください");
        return 2;
    }
    let use_brute = args.iter().any(|a| a == "--brute");
    // 変わった所だけ確かめる（--no-skip で、毎コマ全部の杭を確かめる）
    let skip = !args.iter().any(|a| a == "--no-skip");
    // 旧版と同じ測り方: 絵全体を明るさに直してから確かめる（その時間は「確かめ 1 回」に入れず、別に出す）
    let whole = args.iter().any(|a| a == "--whole-luma");
    let mut whole_ms: Vec<f32> = Vec::new();
    let files = match frames_in(&dir) {
        Ok(f) => f,
        Err(e) => {
            eprintln!("{e}");
            return 1;
        }
    };
    let from: usize = arg(args, "--from").and_then(|v| v.parse().ok()).unwrap_or(0);
    let to: usize = arg(args, "--to").and_then(|v| v.parse().ok()).unwrap_or(files.len());
    let files = &files[from.min(files.len())..to.min(files.len())];
    if files.len() < 2 {
        eprintln!("コマが 2 枚以上要ります");
        return 1;
    }
    let mut log = arg(args, "--out").and_then(|p| std::fs::File::create(p).ok()).map(std::io::BufWriter::new);
    let Some((bgra, w, h)) = read_frame(&files[0]) else {
        eprintln!("コマを読めません: {}", files[0].display());
        return 1;
    };
    let mut k2 = K2Cache::open(dir.join("stake-k2.json"));
    let boxes = match k2.boxes(&key_of(&files[0]), &bgra, w, h) {
        Ok(b) => b,
        Err(e) => {
            eprintln!("K2: {e}");
            return 1;
        }
    };
    let g0 = stake::luma(&bgra);
    let mut runs: Vec<Run> = Vec::new();
    for b in &boxes {
        let Some(s) = stake::plant_bgra(&Bgra { w, h, px: &bgra }, *b) else { continue };
        let tpl: Vec<u8> =
            (0..s.nr).flat_map(|j| g0[(s.y0 as usize + j) * w + s.x0 as usize..][..s.nc].to_vec()).collect();
        let nr = s.nr;
        runs.push(Run {
            stake: s,
            track: Track::new(nr),
            search: SearchPrediction::default(),
            judge: Judge::default(),
            brute_at: (0, 0),
            brute_prev: (0, 0),
            tpl,
            verdicts: HashMap::new(),
            motions: HashMap::new(),
            ys: Vec::new(),
            out: 0,
            widened: 0,
            rereads: 0,
            hides: 0,
            doubts: 0,
            dead: false,
            cache: None,
            reused: 0,
            wide_miss: false,
        });
    }
    if std::env::var_os("KASANE_STAKE_DEBUG").is_some() {
        for (i, r) in runs.iter().enumerate() {
            eprintln!("杭 {i}: {}", r.stake.describe());
        }
    }
    println!(
        "{}: {w}x{h}・コマ {}・K2 の行 {}・杭 {}（節の数の中央値 {}）",
        dir.display(),
        files.len(),
        boxes.len(),
        runs.len(),
        pct(&mut runs.iter().map(|r| r.stake.segs.len() as f32).collect::<Vec<_>>(), 0.5)
    );
    let (mut per_check, mut per_frame_all, mut dirty_ms, mut gaps) = (Vec::new(), Vec::new(), Vec::new(), Vec::new());
    let mut prev = bgra.clone();
    let (mut tries, mut skipped) = (0u32, 0u32);
    let mut k2_reads = 0u32;
    let (mut agree, mut compared) = (0u32, 0u32);
    for (fi, f) in files.iter().enumerate().skip(1) {
        let Some((bgra, fw, fh)) = read_frame(f) else { continue };
        if (fw, fh) != (w, h) {
            continue;
        }
        // 取り込みの変わった所（本体では WGC がくれる。ここでは前のコマとのバイトの比べで作り、杭の仕事には入れない）
        let td = Instant::now();
        let (cells, ccols) = dirty_cells(&prev, &bgra, w, h);
        dirty_ms.push(td.elapsed().as_secs_f32() * 1e3);
        let touched = |(x0, y0, x1, y1): (usize, usize, usize, usize)| {
            x1 > x0
                && y1 > y0
                && (y0 / CELL..y1.div_ceil(CELL))
                    .any(|cy| (x0 / CELL..x1.div_ceil(CELL)).any(|cx| cells[cy * ccols + cx]))
        };
        let bimg = Bgra { w, h, px: &bgra };
        // 総当たりの比べだけは、絵全体の明るさが要る（杭の仕事には入れない）
        let tl = Instant::now();
        let g = if use_brute || whole { stake::luma(&bgra) } else { Vec::new() };
        let luma_us = if whole { tl.elapsed().as_secs_f32() * 1e6 } else { 0.0 };
        whole_ms.push(luma_us / 1e3);
        let img = Gray { w, h, px: &g };
        let t = fi as f32 / fps;
        let mut frame_us = 0f32;
        // 生きている杭の、今の見込みの箱（打ち直しで同じ所に 2 本打たない）
        // （杭の番号と箱。打ち直す杭は、自分の今の箱を数えない: 字がその場で替わったとき、同じ所に打ち直せずに杭を
        // 止めていた）
        let mut taken: Vec<(usize, Bx)> = runs
            .iter()
            .enumerate()
            .filter(|(_, r)| !r.dead)
            .map(|(i, r)| {
                let s = &r.stake;
                let (dx, dy) = r.search.centre(t);
                (i, (s.x0 + dx, s.y0 + dy, s.x0 + dx + s.nc as i32, s.y0 + dy + s.nr as i32))
            })
            .collect();
        for (si, r) in runs.iter_mut().enumerate() {
            if r.dead {
                continue;
            }
            let t0 = Instant::now();
            let pred = r.search.centre(t);
            tries += 1;
            // 前のコマと同じ見込みで、読む四角が変わっていなければ、前の観測のまま（ときどき確かめ直す）
            let reuse = skip
                && (fi + si) % REFRESH != 0
                && r.cache.as_ref().is_some_and(|(p, _)| *p == pred)
                && !touched(r.stake.reads(4, pred, w, h));
            let mut got = None;
            if reuse {
                got = r.cache.as_ref().map(|c| c.1.clone());
                r.reused += 1;
                skipped += 1;
            } else {
                // 狭く探し、形が合わなければ広げる（広げても合わなかった杭は、読み直すまで狭くだけ）
                r.cache = None;
                let widths: &[usize] = if r.wide_miss { &[4] } else { &[4, 12, 24] };
                for &m in widths {
                    let x = if whole {
                        stake::check(&img, &r.stake, m, pred)
                    } else {
                        stake::check_bgra(&bimg, &r.stake, m, pred)
                    };
                    match x {
                        Some(x) if (x.rho >= 0.8 && !x.edge) || m == *widths.last().unwrap_or(&4) => {
                            if m == 4 && x.rho >= 0.8 && !x.edge {
                                r.cache = Some((pred, x.clone()));
                                r.wide_miss = false;
                            }
                            if m == 24 && x.rho < 0.6 {
                                r.wide_miss = true;
                            }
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
            }
            let call = got.as_ref().map(|x| r.judge.step(x));
            let us = t0.elapsed().as_secs_f32() * 1e6;
            if !reuse {
                per_check.push(us);
            }
            frame_us += us;
            let (Some(x), Some(call)) = (got, call) else {
                r.search.missed();
                r.out += 1;
                r.cache = None;
                r.wide_miss = false;
                continue;
            };
            let v = call.verdict;
            *r.verdicts.entry(v).or_default() += 1;
            r.hides += u32::from(call.hide);
            r.doubts += u32::from(call.doubt);
            if call.read {
                // 読み直して、その所に打ち直す（本体なら、その行だけ読む頼み）
                r.rereads += 1;
                let s = &r.stake;
                let (px, py) = (s.x0 + pred.0, s.y0 + pred.1);
                // このコマの K2 の行（覚えが無ければ流す）の、見込みの箱にいちばん重なる行に打ち直す
                let before = k2.runs;
                let lines = k2.boxes(&key_of(f), &bgra, w, h).unwrap_or_default();
                k2_reads += k2.runs - before;
                let want = (px, py, px + s.nc as i32, py + s.nr as i32);
                let nb = lines
                    .iter()
                    .map(|b| (overlap(*b, want), *b))
                    .filter(|(o, _)| *o > 0)
                    .max_by_key(|(o, _)| *o)
                    .map(|(_, b)| b);
                let planted = nb.and_then(|nb| stake::plant_bgra(&bimg, nb)).filter(|n| {
                    !taken.iter().any(|(i, t)| {
                        *i != si
                            && overlap(*t, (n.x0, n.y0, n.x0 + n.nc as i32, n.y0 + n.nr as i32)) * 2
                                > (n.nc * n.nr) as i64
                    })
                });
                if std::env::var_os("KASANE_STAKE_DEBUG").is_some() {
                    eprintln!(
                        "replant f{fi} s{si} {v:?} want {want:?} -> {:?}",
                        planted.as_ref().map(|n| (n.x0, n.y0, n.nc, n.nr))
                    );
                }
                match planted {
                    Some(ns) => {
                        taken.push((si, (ns.x0, ns.y0, ns.x0 + ns.nc as i32, ns.y0 + ns.nr as i32)));
                        if use_brute {
                            r.tpl = (0..ns.nr)
                                .flat_map(|j| g[(ns.y0 as usize + j) * w + ns.x0 as usize..][..ns.nc].to_vec())
                                .collect();
                        }
                        r.stake = ns;
                        r.search = SearchPrediction::default();
                        r.judge = Judge::default();
                        r.brute_at = (0, 0);
                        r.track = Track::new(r.stake.nr);
                    }
                    None => r.dead = true,
                }
                r.cache = None;
                r.wide_miss = false;
                continue;
            }
            if v.trusts_position() {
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
                    "{{\"f\":{fi},\"s\":{si},\"v\":\"{v:?}\",\"m\":\"{name}\",\"tx\":{:.2},\"ty\":{:.2},\"rho\":{:.3},\"gap\":{:.3},\"c\":{:.2},\"r\":{:.2},\"how\":\"{:?}\",\"scale\":{:.3},\"rot\":{:.1},\"spread\":{:.2},\"good\":{:.2},\"edge\":{},\"flat\":{},\"hide\":{},\"segmin\":{:.3},\"seg2\":{:.3},\"worst\":{},\"nseg\":{},\"psr\":{:.2},\"dg\":{:.1},\"b\":{}}}",
                    x.tx, x.ty, x.rho, x.gap, x.c, x.r, x.how, x.scale, x.rot, x.spread, x.good, x.edge, r.stake.x_flat, call.hide,
                    x.seg_min,
                    x.seg_2nd,
                    x.seg_worst,
                    x.segs.len(),
                    x.psr.min(99.0),
                    x.dg,
                    bfound.map(|b| format!("[{},{}]", b.0, b.1)).unwrap_or("null".into())
                );
            }
        }
        per_frame_all.push((frame_us + luma_us) / 1e3);
        prev = bgra;
    }
    k2.save();
    println!(
        "1 コマの杭の仕事（明るさに直す所を含む。杭 {} 本）: 中央値 {:.2} ms・9 割 {:.2} ms・最大 {:.2} ms（明るさは確かめる杭の窓だけ直す）",
        runs.len(),
        pct(&mut per_frame_all.clone(), 0.5),
        pct(&mut per_frame_all.clone(), 0.9),
        pct(&mut per_frame_all, 1.0),
    );
    if whole {
        println!("  （--whole-luma: 絵全体を明るさに直す 中央値 {:.2} ms を含む）", pct(&mut whole_ms, 0.5));
    }
    let mean = per_check.iter().sum::<f32>() / per_check.len().max(1) as f32;
    println!(
        "確かめ 1 回（杭 1 本。使い回しを除く {} 回）: 平均 {mean:.0} µs・中央値 {:.0} µs・9 割 {:.0} µs・最大 {:.0} µs",
        per_check.len(),
        pct(&mut per_check.clone(), 0.5),
        pct(&mut per_check.clone(), 0.9),
        pct(&mut per_check, 1.0),
    );
    println!(
        "変わった所だけ確かめる: 杭 × コマ {tries} のうち前の観測を使い回した {skipped}（{:.1}%。{} コマに 1 回は確かめ直す）。変わった升を作る（本体では WGC がくれる）中央値 {:.2} ms",
        100.0 * skipped as f32 / tries.max(1) as f32,
        REFRESH,
        pct(&mut dirty_ms, 0.5)
    );
    let mut total: HashMap<Verdict, u32> = HashMap::new();
    let mut motions: HashMap<&str, u32> = HashMap::new();
    for r in &runs {
        r.verdicts.iter().for_each(|(k, v)| *total.entry(*k).or_default() += v);
        r.motions.iter().for_each(|(k, v)| *motions.entry(k).or_default() += v);
    }
    let mut tv: Vec<_> = total.into_iter().collect();
    tv.sort_by_key(|(k, n)| (std::cmp::Reverse(*n), format!("{k:?}")));
    println!(
        "判定: {}（うち 1 つの節だけ合わない・形が崩れた {} コマ）",
        tv.iter().map(|(k, n)| format!("{k:?} {n}")).collect::<Vec<_>>().join("・"),
        runs.iter().map(|r| r.doubts).sum::<u32>()
    );
    let mut tm: Vec<_> = motions.into_iter().collect();
    tm.sort_by_key(|(k, n)| (std::cmp::Reverse(*n), *k));
    println!(
        "動き方（杭 × コマ）: {}。はみ出し {}、探す幅を広げた {}",
        tm.iter().map(|(k, n)| format!("{k} {n}")).collect::<Vec<_>>().join("・"),
        runs.iter().map(|r| r.out).sum::<u32>(),
        runs.iter().map(|r| r.widened).sum::<u32>()
    );
    let rereads: u32 = runs.iter().map(|r| r.rereads).sum();
    println!(
        "読み直しの頼み {rereads}（1 秒あたり {:.1}。K2 を流したコマ {k2_reads}、覚えから読んだ残り）・隠したコマ {}・字が無くなって止めた杭 {}",
        rereads as f32 / ((files.len() - 1) as f32 / fps),
        runs.iter().map(|r| r.hides).sum::<u32>(),
        runs.iter().filter(|r| r.dead).count()
    );
    // 揺れの落ち着き: コマごとの位置の動き（1 コマの差の絶対値の平均）を、生のずれと置く位置で
    let step = |f: fn(&(f32, f32)) -> f32, ys: &[(f32, f32)]| -> f32 {
        if ys.len() < 2 {
            return 0.0;
        }
        ys.windows(2).map(|p| (f(&p[1]) - f(&p[0])).abs()).sum::<f32>() / (ys.len() - 1) as f32
    };
    let wob: Vec<&Run> =
        runs.iter().filter(|r| r.motions.get("wobble").copied().unwrap_or(0) * 2 > r.ys.len() as u32).collect();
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
                [Verdict::Changed, Verdict::Gone, Verdict::Unsure]
                    .iter()
                    .map(|v| r.verdicts.get(v).copied().unwrap_or(0))
                    .sum(),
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
