//! 見る係 W1（取り決め §3 E。動きと変わり方）の入力と復号。docs/handoff/model/w1/decode_w1.py の写し。
//! - 入力: 続いた 3 フレーム t−2・t−1・t を、それぞれ窓全体を縮めて（PIL の BOX と同じ）320x192 の左上に置き、余りは
//!   縮めた絵の平均の色で埋めた物。並びは [9, 192, 320]（R, G, B（t−2）, R, G, B（t−1）, R, G, B（t））、uint8 のまま。
//! - 出力 `cells` [11, 24, 40]: 1/8 の升（入力の 8 px）ごとに 字らしさ・ずれ dx dy・ずれが測れるか・変わったか・動き出し・
//!   変わり方 5 種（none・moved・replaced・restyled・background）。
//! - 復号: 字の升で、変わっていて、種類が同じ升を 4 近傍でつないだ「字の塊」と、字でない升の動き・アニメの数。

/// 入力の幅・高さ・升（入力の px）
pub const W: usize = 320;
pub const H: usize = 192;
pub const CELL: usize = 8;
/// 出力の ch の数と、升の並び
pub const CHANNELS: usize = 11;
pub const COLS: usize = W / CELL;
pub const ROWS: usize = H / CELL;
const TEXT_THR: f32 = 0.5;
const CHANGE_THR: f32 = 0.5;
const ONSET_THR: f32 = 0.5;
/// 「動いた」の升を同じ塊につなぐ、隣どうしのずれの差の上限（入力の px）
const FLOW_JOIN: f32 = 1.5;

/// 変わり方（出力の ch 6〜10 の順）。
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Kind {
    None,
    Moved,
    Replaced,
    Restyled,
    Background,
}

impl Kind {
    pub const ALL: [Kind; 5] = [Kind::None, Kind::Moved, Kind::Replaced, Kind::Restyled, Kind::Background];

    pub fn name(self) -> &'static str {
        match self {
            Kind::None => "none",
            Kind::Moved => "moved",
            Kind::Replaced => "replaced",
            Kind::Restyled => "restyled",
            Kind::Background => "background",
        }
    }
}

/// 窓（幅 `w`・高さ `h`）を入力に収める縮め方: 入力の中で絵がある所（`cw` x `ch`。余りは右・下）と、窓の px / 入力の px。
#[derive(Clone, Copy, Debug, PartialEq)]
pub struct Fit {
    pub cw: usize,
    pub ch: usize,
    pub scale: f32,
}

impl Fit {
    pub fn of(w: usize, h: usize) -> Self {
        let scale = (w as f32 / W as f32).max(h as f32 / H as f32).max(1e-6);
        let cw = ((w as f32 / scale).round() as usize).clamp(1, W);
        let ch = ((h as f32 / scale).round() as usize).clamp(1, H);
        Self { cw, ch, scale }
    }
}

/// PIL の BOX の重み（入力 `n` 画素 → 出力 `m` 画素の 1 つの向き）: 出力ごとに (最初の入力, 重みの並び)。
/// 入力の画素の中心が、出力の画素の覆う区間 [中心 − 倍率/2, 中心 + 倍率/2) に入れば重み 1（足して 1 に直す）。
fn box_weights(n: usize, m: usize) -> Vec<(usize, Vec<f32>)> {
    let scale = n as f64 / m as f64;
    let support = scale * 0.5;
    (0..m)
        .map(|x| {
            let center = (x as f64 + 0.5) * scale;
            let lo = ((center - support + 0.5) as i64).max(0) as usize;
            let hi = ((center + support + 0.5) as i64).min(n as i64) as usize;
            let w: Vec<f64> = (lo..hi)
                .map(|j| {
                    let t = (j as f64 - center + 0.5) / scale;
                    if (-0.5..0.5).contains(&t) {
                        1.0
                    } else {
                        0.0
                    }
                })
                .collect();
            let sum: f64 = w.iter().sum::<f64>().max(1e-9);
            (lo, w.iter().map(|v| (v / sum) as f32).collect())
        })
        .collect()
}

/// 窓の絵（BGRA、幅 `w`・高さ `h`）を、入力の 1 フレーム（RGB の並び [3, 192, 320]）にする。PIL の resize（BOX）と同じく、
/// 横に縮めて 8 ビットに丸めてから縦に縮める。余りは縮めた絵の平均の色。
pub fn shrink(bgra: &[u8], w: usize, h: usize, fit: Fit) -> Vec<u8> {
    let (cw, ch) = (fit.cw, fit.ch);
    let (wx, wy) = (box_weights(w, cw), box_weights(h, ch));
    // 横: [h][cw][3]
    let mut row = vec![0u8; h * cw * 3];
    for y in 0..h {
        let src = &bgra[y * w * 4..(y + 1) * w * 4];
        for (x, (lo, ws)) in wx.iter().enumerate() {
            let mut acc = [0f32; 3];
            for (k, wt) in ws.iter().enumerate() {
                let p = &src[(lo + k) * 4..(lo + k) * 4 + 3];
                // BGR → RGB
                acc[0] += wt * p[2] as f32;
                acc[1] += wt * p[1] as f32;
                acc[2] += wt * p[0] as f32;
            }
            let o = (y * cw + x) * 3;
            (0..3).for_each(|c| row[o + c] = (acc[c] + 0.5).clamp(0.0, 255.0) as u8);
        }
    }
    // 縦: [ch][cw][3]
    let mut small = vec![0u8; ch * cw * 3];
    for (y, (lo, ws)) in wy.iter().enumerate() {
        for x in 0..cw {
            let mut acc = [0f32; 3];
            for (k, wt) in ws.iter().enumerate() {
                let p = &row[((lo + k) * cw + x) * 3..((lo + k) * cw + x) * 3 + 3];
                (0..3).for_each(|c| acc[c] += wt * p[c] as f32);
            }
            let o = (y * cw + x) * 3;
            (0..3).for_each(|c| small[o + c] = (acc[c] + 0.5).clamp(0.0, 255.0) as u8);
        }
    }
    // 平均の色で埋めた 320x192 の、色ごとの面
    let n = (cw * ch) as u64;
    let mut mean = [0u64; 3];
    small.chunks_exact(3).for_each(|p| (0..3).for_each(|c| mean[c] += p[c] as u64));
    let mean = mean.map(|v| (v / n.max(1)) as u8);
    let mut out = vec![0u8; 3 * W * H];
    for c in 0..3 {
        let plane = &mut out[c * W * H..(c + 1) * W * H];
        plane.fill(mean[c]);
        for y in 0..ch {
            for x in 0..cw {
                plane[y * W + x] = small[(y * cw + x) * 3 + c];
            }
        }
    }
    out
}

/// 3 フレーム（古い順。`shrink` の物）を W1 の入力 [9, 192, 320] にする。
pub fn input(frames: [&[u8]; 3]) -> Vec<u8> {
    frames.concat()
}

/// 字の塊 1 つ（変わった字の升のつながり）。
#[derive(Clone, Debug, PartialEq)]
pub struct Region {
    pub kind: Kind,
    /// 窓の px（x0, y0, x1, y1）
    pub bbox: [f32; 4],
    pub cells: usize,
    /// 動いたのずれ（窓の px）。動いた以外は None
    pub flow: Option<[f32; 2]>,
    pub onset: bool,
    /// 字らしさの平均
    pub score: f32,
}

/// 字でない升の動き・アニメ。
#[derive(Clone, Debug, Default, PartialEq)]
pub struct Background {
    pub cells: usize,
    pub changed_cells: usize,
    pub moving_cells: usize,
    /// 動いた升のずれの中央値（窓の px）
    pub flow: Option<[f32; 2]>,
    pub animated_cells: usize,
}

/// 1 回の復号の結果。升ごとの値も持つ（本体の照合と比べる用）。
#[derive(Clone, Debug)]
pub struct Watch {
    pub regions: Vec<Region>,
    pub background: Background,
    /// 升ごと（行の順、`COLS` x `ROWS`）: 字の升か・変わり方（変わっていなければ None）・ずれ（入力の px）
    pub text: Vec<bool>,
    pub kind: Vec<Kind>,
    pub flow: Vec<[f32; 2]>,
    /// 窓の px / 入力の px
    pub scale: f32,
}

impl Watch {
    /// 窓の px (x, y) の升の番号（入力の外・余りなら None）。
    pub fn cell_at(&self, x: f32, y: f32) -> Option<usize> {
        let (cx, cy) = (x / (CELL as f32 * self.scale), y / (CELL as f32 * self.scale));
        (cx >= 0.0 && cy >= 0.0 && (cx as usize) < COLS && (cy as usize) < ROWS)
            .then(|| cy as usize * COLS + cx as usize)
    }
}

fn sig(x: f32) -> f32 {
    1.0 / (1.0 + (-x).exp())
}

/// 中央値（偶数なら真ん中の 2 つの平均。numpy と同じ）。
fn median(mut v: Vec<f32>) -> f32 {
    v.sort_by(f32::total_cmp);
    let n = v.len();
    if n == 0 {
        0.0
    } else if n % 2 == 1 {
        v[n / 2]
    } else {
        (v[n / 2 - 1] + v[n / 2]) / 2.0
    }
}

/// 中央値（f64。numpy と同じく、偶数なら真ん中の 2 つの平均）。
fn median64(mut v: Vec<f64>) -> f64 {
    v.sort_by(f64::total_cmp);
    let n = v.len();
    if n == 0 {
        0.0
    } else if n % 2 == 1 {
        v[n / 2]
    } else {
        (v[n / 2 - 1] + v[n / 2]) / 2.0
    }
}

/// 動いた塊のずれ（窓の px）: 塊の升のうち、ずれの大きさが中央値以上の升（上の半分）の、ずれの中央値。行の縁の升（字が
/// 一部だけ）はずれを小さめに言うので、全部の升の中央値だと真の 0.8〜0.9 倍になった（モデル側 2026-10-31）。
/// 参照（decode_w1.py）と同じく f64 で比べる（中央値ちょうどの升を同じに分ける）。
fn region_flow(members: &[usize], flow: &[[f32; 2]], scale: f32) -> [f32; 2] {
    let f: Vec<[f64; 2]> = members.iter().map(|&i| flow[i].map(f64::from)).collect();
    let mag: Vec<f64> = f.iter().map(|v| v[0].hypot(v[1])).collect();
    let mid = median64(mag.clone());
    let top: Vec<[f64; 2]> = f.iter().zip(&mag).filter(|(_, m)| **m >= mid).map(|(v, _)| *v).collect();
    [0, 1].map(|d| (median64(top.iter().map(|v| v[d]).collect()) * scale as f64) as f32)
}

/// W1 の出力（[11, 24, 40] の並び）を復号する。`content` は入力の中で絵がある所（入力の px）、`scale` は窓の px / 入力の px。
pub fn decode(cells: &[f32], content: (usize, usize), scale: f32) -> Watch {
    let n = COLS * ROWS;
    let at = |c: usize, i: usize| cells[c * n + i];
    let (vc, vr) = (content.0.div_ceil(CELL).min(COLS), content.1.div_ceil(CELL).min(ROWS));
    let valid = |i: usize| i % COLS < vc && i / COLS < vr;
    let text: Vec<bool> = (0..n).map(|i| valid(i) && sig(at(0, i)) >= TEXT_THR).collect();
    let changed: Vec<bool> = (0..n).map(|i| valid(i) && sig(at(4, i)) >= CHANGE_THR).collect();
    let kind: Vec<Kind> = (0..n)
        .map(|i| {
            if !changed[i] {
                return Kind::None;
            }
            let best = (0..5).fold(0, |b, k| if at(6 + k, i) > at(6 + b, i) { k } else { b });
            Kind::ALL[best]
        })
        .collect();
    let flow: Vec<[f32; 2]> = (0..n).map(|i| [at(1, i), at(2, i)]).collect();
    let mut seen = vec![false; n];
    let mut regions = Vec::new();
    for start in 0..n {
        if seen[start] || !text[start] || kind[start] == Kind::None {
            continue;
        }
        let k = kind[start];
        seen[start] = true;
        let (mut stack, mut members) = (vec![start], Vec::new());
        while let Some(i) = stack.pop() {
            members.push(i);
            let (x, y) = (i % COLS, i / COLS);
            let near = [
                (y > 0).then(|| i - COLS),
                (y + 1 < ROWS).then(|| i + COLS),
                (x > 0).then(|| i - 1),
                (x + 1 < COLS).then(|| i + 1),
            ];
            for j in near.into_iter().flatten() {
                if seen[j] || !text[j] || kind[j] != k {
                    continue;
                }
                if k == Kind::Moved && (flow[j][0] - flow[i][0]).hypot(flow[j][1] - flow[i][1]) > FLOW_JOIN {
                    continue;
                }
                seen[j] = true;
                stack.push(j);
            }
        }
        let xs = members.iter().map(|i| i % COLS);
        let ys = members.iter().map(|i| i / COLS);
        let (x0, x1) = (xs.clone().min().unwrap_or(0), xs.max().unwrap_or(0));
        let (y0, y1) = (ys.clone().min().unwrap_or(0), ys.max().unwrap_or(0));
        let px = |v: usize| (v * CELL) as f32 * scale;
        let flow = (k == Kind::Moved).then(|| region_flow(&members, &flow, scale));
        regions.push(Region {
            kind: k,
            bbox: [px(x0), px(y0), px(x1 + 1), px(y1 + 1)],
            cells: members.len(),
            flow,
            onset: members.iter().any(|&i| sig(at(5, i)) >= ONSET_THR),
            score: members.iter().map(|&i| sig(at(0, i))).sum::<f32>() / members.len() as f32,
        });
    }
    regions.sort_by(|a, b| (a.bbox[1], a.bbox[0]).partial_cmp(&(b.bbox[1], b.bbox[0])).unwrap());
    let bg: Vec<usize> = (0..n).filter(|&i| valid(i) && !text[i]).collect();
    let moving: Vec<usize> = bg.iter().copied().filter(|&i| kind[i] == Kind::Moved).collect();
    let background = Background {
        cells: bg.len(),
        changed_cells: bg.iter().filter(|&&i| changed[i]).count(),
        moving_cells: moving.len(),
        flow: (!moving.is_empty())
            .then(|| [0, 1].map(|d| median(moving.iter().map(|&i| flow[i][d]).collect()) * scale)),
        animated_cells: bg.iter().filter(|&&i| kind[i] == Kind::Background).count(),
    };
    Watch { regions, background, text, kind, flow, scale }
}

#[cfg(test)]
mod tests {
    use super::*;

    /// .npy（float32、C の並び）の中身。
    fn read_npy(path: &std::path::Path) -> Vec<f32> {
        let b = std::fs::read(path).unwrap();
        assert_eq!(&b[..6], b"\x93NUMPY");
        let header_len = if b[6] == 1 {
            u16::from_le_bytes([b[8], b[9]]) as usize + 10
        } else {
            u32::from_le_bytes([b[8], b[9], b[10], b[11]]) as usize + 12
        };
        let header = String::from_utf8_lossy(&b[10..header_len]);
        assert!(header.contains("'<f4'") && header.contains("False"), "{header}");
        b[header_len..].chunks_exact(4).map(|c| f32::from_le_bytes([c[0], c[1], c[2], c[3]])).collect()
    }

    /// check_w1.py と同じ比べ方で、モデル側の試験の場面（理想 5・本物の出力 4）を全部見る。
    #[test]
    fn decodes_every_reference_case() {
        let dir = std::path::Path::new(env!("CARGO_MANIFEST_DIR")).join("docs/handoff/model/w1/cases");
        let mut names: Vec<_> = std::fs::read_dir(&dir)
            .unwrap()
            .flatten()
            .map(|e| e.path())
            .filter(|p| p.extension().is_some_and(|e| e == "json"))
            .collect();
        names.sort();
        assert!(names.len() >= 9);
        let mut failed = Vec::new();
        for js in names {
            let spec: serde_json::Value = serde_json::from_str(&std::fs::read_to_string(&js).unwrap()).unwrap();
            let cells = read_npy(&js.with_extension("npy"));
            let meta = &spec["meta"];
            let content = meta["content"]
                .as_array()
                .map_or((W, H), |c| (c[0].as_u64().unwrap() as usize, c[1].as_u64().unwrap() as usize));
            let got = decode(&cells, content, meta["scale"].as_f64().unwrap_or(1.0) as f32);
            let tol_box = spec["tol"]["box_px"].as_f64().unwrap() as f32 + 1e-3;
            let tol_flow = spec["tol"]["flow_px"].as_f64().unwrap() as f32 + 1e-3;
            let flow_of = |v: &serde_json::Value| v.as_array().map(|a| [0, 1].map(|i| a[i].as_f64().unwrap() as f32));
            let near = |a: Option<[f32; 2]>, b: Option<[f32; 2]>| match (a, b) {
                (None, None) => true,
                (Some(a), Some(b)) => (a[0] - b[0]).hypot(a[1] - b[1]) <= tol_flow,
                _ => false,
            };
            let want = spec["text_regions"].as_array().unwrap();
            let mut errs = Vec::new();
            if got.regions.len() != want.len() {
                errs.push(format!("塊の数 {} vs {}", got.regions.len(), want.len()));
            }
            for (g, e) in got.regions.iter().zip(want) {
                if g.kind.name() != e["kind"].as_str().unwrap() {
                    errs.push(format!("種類 {:?} vs {}", g.kind, e["kind"]));
                }
                let eb: Vec<f32> =
                    e["box_window"].as_array().unwrap().iter().map(|v| v.as_f64().unwrap() as f32).collect();
                if g.bbox.iter().zip(&eb).any(|(a, b)| (a - b).abs() > tol_box) {
                    errs.push(format!("箱 {:?} vs {eb:?}", g.bbox));
                }
                // 期待は 2 桁に丸めてある
                let gf = g.flow.map(|f| f.map(|v| (v * 100.0).round() / 100.0));
                if !near(gf, flow_of(&e["flow_window"])) {
                    errs.push(format!("ずれ {:?} vs {}", g.flow, e["flow_window"]));
                }
                if g.onset != e["onset"].as_bool().unwrap() {
                    errs.push(format!("動き出し {} vs {}", g.onset, e["onset"]));
                }
            }
            let bg = &got.background;
            for (k, v) in spec["background"].as_object().unwrap() {
                let ok = match k.as_str() {
                    "flow_window" => near(bg.flow.map(|f| f.map(|v| (v * 100.0).round() / 100.0)), flow_of(v)),
                    "moving_cells" => bg.moving_cells as u64 == v.as_u64().unwrap(),
                    "animated_cells" => bg.animated_cells as u64 == v.as_u64().unwrap(),
                    "changed_cells" => bg.changed_cells as u64 == v.as_u64().unwrap(),
                    "cells" => bg.cells as u64 == v.as_u64().unwrap(),
                    other => panic!("知らない欄 {other}"),
                };
                if !ok {
                    errs.push(format!("背景 {k} vs {v}"));
                }
            }
            if !errs.is_empty() {
                failed.push(format!("{}: {}", js.file_stem().unwrap().to_string_lossy(), errs.join("; ")));
            }
        }
        assert!(failed.is_empty(), "{}", failed.join("\n"));
    }

    #[test]
    fn windows_are_fitted_top_left_and_shrunk_like_pil_box() {
        // 1600x900 → 5 分の 1 で 320x180（余りは下の 12 px）
        assert_eq!(Fit::of(1600, 900), Fit { cw: 320, ch: 180, scale: 5.0 });
        assert_eq!(Fit::of(640, 384), Fit { cw: 320, ch: 192, scale: 2.0 });
        // 2 倍の縮小は 2x2 の平均（端数は四捨五入）。左上 2x2 が 0・0・0・255 なら 64
        let (w, h) = (640, 384);
        let mut bgra = vec![0u8; w * h * 4];
        bgra[(w + 1) * 4..(w + 1) * 4 + 3].copy_from_slice(&[255, 255, 255]);
        let f = shrink(&bgra, w, h, Fit::of(w, h));
        assert_eq!(f.len(), 3 * W * H);
        assert_eq!((f[0], f[1]), (64, 0));
        // 余りは平均の色: 1600x900 の白い窓なら全部 255
        let white = vec![255u8; 1600 * 900 * 4];
        let f = shrink(&white, 1600, 900, Fit::of(1600, 900));
        assert!(f.iter().all(|&v| v == 255));
    }
}
