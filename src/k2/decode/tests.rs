//! 復号の試験: モデル側の場面（docs/handoff/model/decode/cases/）を全部読み、check.py と同じ比べ方で確かめる。

use std::collections::HashMap;
use std::path::{Path, PathBuf};

use serde_json::Value;

use super::*;

fn u16le(b: &[u8]) -> u16 {
    u16::from_le_bytes([b[0], b[1]])
}

fn u32le(b: &[u8]) -> u32 {
    u32::from_le_bytes([b[0], b[1], b[2], b[3]])
}

/// .npy（float32・C の並び）を (形, 値) にする。
fn parse_npy(raw: &[u8]) -> (Vec<usize>, Vec<f32>) {
    assert_eq!(&raw[..6], b"\x93NUMPY", "npy ではない");
    let (len, off) = if raw[6] == 1 { (u16le(&raw[8..]) as usize, 10) } else { (u32le(&raw[8..]) as usize, 12) };
    let header = std::str::from_utf8(&raw[off..off + len]).unwrap();
    assert!(header.contains("'<f4'") && header.contains("'fortran_order': False"), "{header}");
    let shape = header.split("'shape': (").nth(1).unwrap().split(')').next().unwrap();
    let shape = shape.split(',').filter_map(|s| s.trim().parse().ok()).collect();
    let data = raw[off + len..].chunks_exact(4).map(|c| f32::from_le_bytes([c[0], c[1], c[2], c[3]])).collect();
    (shape, data)
}

/// np.savez_compressed の .npz（zip。ZIP64 の大きさ・deflate）を読む。
fn read_npz(path: &Path) -> HashMap<String, (Vec<usize>, Vec<f32>)> {
    let b = std::fs::read(path).unwrap();
    let mut out = HashMap::new();
    let mut i = 0;
    while i + 30 <= b.len() && u32le(&b[i..]) == 0x0403_4b50 {
        let method = u16le(&b[i + 8..]);
        let mut csize = u32le(&b[i + 18..]) as u64;
        let (nl, el) = (u16le(&b[i + 26..]) as usize, u16le(&b[i + 28..]) as usize);
        let name = String::from_utf8_lossy(&b[i + 30..i + 30 + nl]).to_string();
        let mut extra = &b[i + 30 + nl..i + 30 + nl + el];
        while csize == 0xFFFF_FFFF && extra.len() >= 4 {
            let (id, size) = (u16le(extra), u16le(&extra[2..]) as usize);
            if id == 1 {
                csize = u64::from_le_bytes(extra[12..20].try_into().unwrap());
            }
            extra = &extra[4 + size..];
        }
        let start = i + 30 + nl + el;
        let data = &b[start..start + csize as usize];
        let raw = if method == 8 { miniz_oxide::inflate::decompress_to_vec(data).unwrap() } else { data.to_vec() };
        out.insert(name.trim_end_matches(".npy").to_string(), parse_npy(&raw));
        i = start + csize as usize;
    }
    out
}

fn planes(npz: &HashMap<String, (Vec<usize>, Vec<f32>)>, name: &str) -> (usize, usize, usize, Vec<f32>) {
    let (shape, data) = &npz[name];
    assert_eq!(shape.len(), 4, "{name} の形 {shape:?}");
    (shape[1], shape[2], shape[3], data.clone())
}

fn meta_of(v: &Value) -> Meta {
    let f = |v: &Value| v.as_f64().unwrap() as f32;
    let input = (v["input"][0].as_u64().unwrap_or(640) as usize, v["input"][1].as_u64().unwrap_or(352) as usize);
    let placement = if v["mode"] == "overview" {
        Placement::Overview { scale: f(&v["scale"]), pad: (f(&v["pad"][0]), f(&v["pad"][1])) }
    } else {
        Placement::Native { x: f(&v["tile"][0]), y: f(&v["tile"][1]) }
    };
    Meta { input, placement, ratios: FontRatios::from_json(&v["font_ratios"]) }
}

fn quad_of(v: &Value) -> Vec<[f64; 2]> {
    v.as_array().unwrap().iter().map(|p| [p[0].as_f64().unwrap(), p[1].as_f64().unwrap()]).collect()
}

fn corner_err(a: &[[f32; 2]; 4], b: &[[f64; 2]]) -> f64 {
    a.iter().zip(b).map(|(p, q)| (p[0] as f64 - q[0]).hypot(p[1] as f64 - q[1])).fold(0.0, f64::max)
}

/// check.py の match_lines と同じ: 期待の行ごとに、角のずれが最小の行を選んで比べる。
fn match_lines(got: &[Line], exp: &[Value], tol: &Value) -> Vec<String> {
    let mut errs = Vec::new();
    let mut used = vec![false; got.len()];
    for e in exp {
        let eq = quad_of(&e["quad_window"]);
        let best = (0..got.len())
            .filter(|&i| !used[i])
            .map(|i| (corner_err(&got[i].quad_window, &eq), i))
            .min_by(|a, b| a.0.total_cmp(&b.0));
        let Some((d, i)) = best else {
            errs.push(format!("行が無い: {:?}", eq[0]));
            continue;
        };
        used[i] = true;
        let g = &got[i];
        if d > tol["corner_px"].as_f64().unwrap() {
            errs.push(format!("角のずれ {d:.2} px（{:?} と {:?}）", g.quad_window[0], eq[0]));
        }
        let ex = e["x_height_px"].as_f64().unwrap();
        if (g.x_height as f64 - ex).abs() / ex > tol["x_height_rel"].as_f64().unwrap() {
            errs.push(format!("x 高さ {} と {ex}", g.x_height));
        }
        let da = (g.angle_deg as f64 - e["angle_deg"].as_f64().unwrap()).abs();
        if da.min(180.0 - da) > tol["angle_deg"].as_f64().unwrap() {
            errs.push(format!("向き {} と {}", g.angle_deg, e["angle_deg"]));
        }
        if g.script.name() != e["script"] {
            errs.push(format!("書き {} と {}", g.script.name(), e["script"]));
        }
        if g.polarity.name() != e["polarity"] {
            errs.push(format!("明暗 {} と {}", g.polarity.name(), e["polarity"]));
        }
    }
    if got.len() != exp.len() {
        errs.push(format!("行の数 {} と {}", got.len(), exp.len()));
    }
    errs
}

fn match_widgets(got: &[Widget], exp: &[Value], tol: &Value) -> Vec<String> {
    let mut errs = Vec::new();
    for e in exp {
        let eb: Vec<f64> = e["box_window"].as_array().unwrap().iter().map(|v| v.as_f64().unwrap()).collect();
        let d = got
            .iter()
            .filter(|g| WIDGETS[g.kind] == e["type"])
            .map(|g| g.rect_window.iter().zip(&eb).map(|(a, b)| (*a as f64 - b).abs()).fold(0.0, f64::max))
            .min_by(f64::total_cmp);
        match d {
            None => errs.push(format!("部品が無い: {}", e["type"])),
            Some(d) if d > tol["box_px"].as_f64().unwrap() => errs.push(format!("{} の箱のずれ {d:.2} px", e["type"])),
            _ => {}
        }
    }
    if got.len() != exp.len() {
        errs.push(format!("部品の数 {} と {}", got.len(), exp.len()));
    }
    errs
}

fn cases_dir() -> PathBuf {
    Path::new(env!("CARGO_MANIFEST_DIR")).join("docs/handoff/model/decode/cases")
}

#[test]
fn decoder_matches_every_reference_case() {
    // 公開版のソースには見本のデータを入れていないので、そのときは飛ばす
    if !cases_dir().exists() {
        eprintln!("skipped: no reference cases in {}", cases_dir().display());
        return;
    }
    let mut specs: Vec<(String, Value)> = std::fs::read_dir(cases_dir())
        .unwrap()
        .filter_map(|e| e.ok().map(|e| e.path()))
        .filter(|p| p.extension().is_some_and(|x| x == "json"))
        .map(|p| {
            let name = p.file_stem().unwrap().to_string_lossy().to_string();
            (name, serde_json::from_slice(&std::fs::read(&p).unwrap()).unwrap())
        })
        .collect();
    specs.sort_by(|a, b| a.0.cmp(&b.0));
    let mut report = Vec::new();
    let mut results: HashMap<String, Decoded> = HashMap::new();
    let mut checked = 0;
    for (name, spec) in &specs {
        // 版の違う場面は比べない（check.py と同じく失敗の扱い）
        if spec["output_layout"] != LAYOUT {
            report.push(format!("SKIP {name}: 版 {}", spec["output_layout"]));
            continue;
        }
        if spec.get("tiles").is_some() {
            continue;
        }
        let npz = read_npz(&cases_dir().join(format!("{name}.npz")));
        let (t, w, m) = (planes(&npz, "text"), planes(&npz, "widget"), planes(&npz, "misc"));
        let raw = Raw {
            text: Planes::new(t.0, t.1, t.2, &t.3),
            widget: Planes::new(w.0, w.1, w.2, &w.3),
            misc: Planes::new(m.0, m.1, m.2, &m.3),
        };
        let out = decode(&raw, &meta_of(&spec["meta"]));
        let tile_only = ["seam_", "seamdup_", "seammix_"].iter().any(|p| name.starts_with(p));
        if !tile_only {
            let none = Vec::new();
            let mut errs = match_lines(&out.lines, spec["lines"].as_array().unwrap(), &spec["tol"]);
            errs.extend(match_widgets(&out.widgets, spec["widgets"].as_array().unwrap_or(&none), &spec["tol"]));
            if let Some(iso) = spec["isolated"].as_array().filter(|a| !a.is_empty()) {
                if out.isolated.len() != iso.len() {
                    errs.push(format!("隔絶の面の数 {} と {}", out.isolated.len(), iso.len()));
                }
            }
            checked += 1;
            if !errs.is_empty() {
                report.push(format!("FAIL {name}: {}", errs.join("; ")));
            }
        }
        results.insert(name.clone(), out);
    }
    // 継ぎ目（"tiles" を持つ場面）
    for (name, spec) in &specs {
        let Some(tiles) = spec["tiles"].as_array() else { continue };
        let (a, b) = (&results[tiles[0].as_str().unwrap()].lines, &results[tiles[1].as_str().unwrap()].lines);
        let per: Vec<usize> = spec
            .get("per_tile")
            .and_then(Value::as_array)
            .map(|v| v.iter().map(|n| n.as_u64().unwrap() as usize).collect())
            .unwrap_or(vec![1, 1]);
        let mut errs = Vec::new();
        if [a.len(), b.len()] != per[..] {
            errs.push(format!("タイルごとの行の数 {}, {}（{per:?} のはず）", a.len(), b.len()));
        }
        let joined = stitch(a.clone(), b, &FontRatios::from_json(&spec["font_ratios"]));
        errs.extend(match_lines(&joined, spec["lines"].as_array().unwrap(), &spec["tol"]));
        checked += 1;
        if !errs.is_empty() {
            report.push(format!("FAIL {name}（つなぐ）: {}", errs.join("; ")));
        }
    }
    assert!(report.is_empty(), "{checked} 場面のうち:\n{}", report.join("\n"));
    assert!(checked >= 20, "場面が {checked} しか無い");
}

#[test]
fn font_ratios_overlay_the_standard_ones() {
    let r = FontRatios::from_json(&serde_json::json!({ "latin": { "up": 0.5 }, "other": { "up": 0.5, "down": 0.4 } }));
    assert_eq!(r.latin, (0.5, 0.42));
    assert_eq!(r.other, (0.5, 0.4));
    assert_eq!(r.japanese, FontRatios::default().japanese);
    assert_eq!(FontRatios::from_json(&serde_json::Value::Null), FontRatios::default());
}

#[test]
fn line_script_follows_the_host_rule_in_widths() {
    // ラテンの升が日本語の 1.5 倍以上ならラテン（英字 3 字 ≒ かな・漢字 1 字の幅）
    assert_eq!(line_script([30, 20, 0], [0.0; 3]), Script::Latin);
    assert_eq!(line_script([29, 20, 0], [0.0; 3]), Script::Japanese);
    assert_eq!(line_script([0, 0, 0], [0.0, 0.0, 1.0]), Script::Other);
    assert_eq!(line_script([3, 2, 9], [0.0; 3]), Script::Other);
}
