//! 杭の影の記録（stake_shadow.rs）から、設計 §7 の杭の行を出す（開発用）。
//! `kasane stakes report [<記録のフォルダ・ファイル>...] [--app 名前]`（無ければ `%KASANE_HOME%\stakes`。
//! KASANE_STAKE_LOG があればそこ）。
//!
//! 正解は「その後 3 秒」（今の作りの読み直しが決める弱い教師。docs/design-stakes-2026-11-15.md §4.4）:
//! - 杭が隠した・読み直しを頼んだあと 3 秒で、同じ文が同じ所・別の所にあった → 隠す誤り・読み直しの空振り
//! - 出している訳の文が替わった（同じ訳の文が替わった・同じ所が別の文に置き換わった）のに、その前 3 秒にその訳の杭が
//!   読む・隠すを出していなかった → 見落とし（編集距離 2 字以下を「1〜2 字の替わり」として別に数える）
//! 記録は起動ごと・アプリごとのファイルで、杭の世代と訳の番号はファイルの中だけで通じる。
use std::collections::{BTreeMap, HashMap};
use std::path::{Path, PathBuf};

/// 1 秒ごとの数（`sum`）のうち、確かめた・確かめなかった理由の名前
const WHY: [&str; 16] = [
    "cursor_frames",
    "lost",
    "lost_cursor",
    "reused_wgc",
    "reused_sig",
    "reused_shift",
    "chk_moved",
    "chk_unknown",
    "chk_touched",
    "refreshed",
    "deferred",
    "probes",
    "hinted",
    "leaving",
    "mapped",
    "searched",
];

/// 見落としを数えるとき、文の替わりの前に見る長さ（ms）と、あとに許す長さ（読み直しと同じコマで出した頼み）
const BEFORE_MS: u64 = 3000;
const AFTER_MS: u64 = 300;

#[derive(Default, Debug)]
struct Tally {
    ms: u64,
    frames: u64,
    stake_checks: u64,
    checked: u64,
    reused: u64,
    widened: u64,
    /// 確かめた・確かめなかった理由（段 1.5 の記録から）: 名前 → 数
    why: BTreeMap<&'static str, u64>,
    /// 粗い動きの地図の時間（µs、1 秒ごとの合計）
    map_us: Vec<f64>,
    /// 地図が流れ始めた回: (カーソルの下の入れ物だった, 前に取ってからのコマ数)
    starts: Vec<(bool, f64)>,
    /// 杭の位置の候補の出どころごとの数: 試した・合った・時間（µs）・合ったうち 2 番めの山との差がはっきりしない
    src: BTreeMap<String, [f64; 4]>,
    cost_p50: Vec<f64>,
    cost_p90: Vec<f64>,
    plants: u64,
    drops: BTreeMap<String, u64>,
    obs: u64,
    hides: u64,
    reads: u64,
    /// 3 秒後: (種類, 何が起きたか) → 件数
    outcomes: BTreeMap<(String, String), u64>,
    /// 隠す誤り（同じ文が残った）を、杭の高さで分けて: (高さ 12 px 以下, それより上)
    hide_err_thin: (u64, u64),
    hide_thin: (u64, u64),
    /// 文の替わり: (全部, 杭があった, 前に読む・隠すを出した), 1〜2 字の替わりも同じ
    changes: (u64, u64, u64),
    /// 読み直しで訳の区切りが変わっただけ（片方の文がもう片方を含む）
    resplits: u64,
    small_changes: (u64, u64, u64),
    lead_ms: Vec<f64>,
    sys_pauses: u64,
    sys_moves: u64,
    wgc: (u64, u64, u64, u64, u64),
    wgc_late: Vec<f64>,
    scroll: BTreeMap<(String, i64), u64>,
    scroll_rows: u64,
    wheel: u64,
    read_gaps: Vec<f64>,
}

fn pct(v: &mut [f64], p: f64) -> f64 {
    if v.is_empty() {
        return f64::NAN;
    }
    v.sort_by(|a, b| a.total_cmp(b));
    v[((v.len() - 1) as f64 * p).round() as usize]
}

fn files_in(p: &Path, out: &mut Vec<PathBuf>) {
    if p.is_file() {
        out.push(p.to_path_buf());
    } else if let Ok(rd) = std::fs::read_dir(p) {
        for e in rd.flatten() {
            files_in(&e.path(), out);
        }
    }
}

/// 1 ファイル（1 回の起動・1 つのアプリ）を数える。
fn tally_file(path: &Path, t: &mut Tally) {
    let Ok(text) = std::fs::read_to_string(path) else { return };
    let rows: Vec<serde_json::Value> = text.lines().filter_map(|l| serde_json::from_str(l).ok()).collect();
    let (mut first, mut last) = (u64::MAX, 0u64);
    // 杭の世代 → (訳, 高さ)
    let mut gens: HashMap<u64, (u64, u64)> = HashMap::new();
    // 訳 → 杭が生きていた間 (打った ms, 終わった ms)
    let mut alive: HashMap<u64, Vec<(u64, u64)>> = HashMap::new();
    // 訳 → 杭が読む・隠すを出した時刻
    let mut calls: HashMap<u64, Vec<u64>> = HashMap::new();
    // 隠したコマの世代 → 3 秒後と合わせる
    let mut hidden_gen: HashMap<(u64, u64), u64> = HashMap::new();
    let mut changes: Vec<(u64, u64, u64)> = Vec::new(); // (ms, 訳, 編集距離)
    for r in &rows {
        let ms = r["ms"].as_u64().unwrap_or(0);
        if ms > 0 {
            first = first.min(ms);
            last = last.max(ms);
        }
        let p = r["p"].as_u64().unwrap_or(0);
        match r["k"].as_str().unwrap_or("") {
            "sum" => {
                t.frames += r["frames"].as_u64().unwrap_or(0);
                t.stake_checks += r["checks"].as_u64().unwrap_or(0);
                t.checked += r["checked"].as_u64().unwrap_or(0);
                t.reused += r["reused"].as_u64().unwrap_or(0);
                t.widened += r["widened"].as_u64().unwrap_or(0);
                for k in WHY {
                    *t.why.entry(k).or_default() += r[k].as_u64().unwrap_or(0);
                }
                if let Some(us) = r["map_us"].as_f64() {
                    t.map_us.push(us);
                }
                if let Some(m) = r["src"].as_object() {
                    for (k, v) in m {
                        let e = t.src.entry(k.clone()).or_default();
                        for (i, x) in e.iter_mut().enumerate() {
                            *x += v.get(i).and_then(|v| v.as_f64()).unwrap_or(0.0);
                        }
                    }
                }
                if let Some(us) = r["us"].as_array() {
                    t.cost_p50.push(us.first().and_then(|v| v.as_f64()).unwrap_or(0.0) / 1000.0);
                    t.cost_p90.push(us.get(1).and_then(|v| v.as_f64()).unwrap_or(0.0) / 1000.0);
                }
            }
            "plant" => {
                t.plants += 1;
                let gen = r["gen"].as_u64().unwrap_or(0);
                let nr = r["box"].as_array().and_then(|b| b.get(3)).and_then(|v| v.as_u64()).unwrap_or(0);
                gens.insert(gen, (p, nr));
                alive.entry(p).or_default().push((ms, u64::MAX));
            }
            "drop" => {
                *t.drops.entry(r["why"].as_str().unwrap_or("?").to_string()).or_default() += 1;
                if let Some(v) = alive.get_mut(&p) {
                    if let Some(last) = v.iter_mut().rev().find(|s| s.1 == u64::MAX) {
                        last.1 = ms;
                    }
                }
            }
            "obs" => {
                t.obs += 1;
                let gen = r["gen"].as_u64().unwrap_or(0);
                if r["hide"].as_bool() == Some(true) {
                    t.hides += 1;
                    hidden_gen.insert((gen, ms), r["nr"].as_u64().unwrap_or(0));
                }
                if r["read"].as_bool() == Some(true) {
                    t.reads += 1;
                }
                if r["hide"].as_bool() == Some(true) || r["read"].as_bool() == Some(true) {
                    calls.entry(p).or_default().push(ms);
                }
                if let Some(l) = r["wgc_late"].as_f64() {
                    t.wgc_late.push(l);
                }
            }
            "sys" => match r["act"].as_str() {
                Some("paused") => t.sys_pauses += 1,
                Some("moved") => t.sys_moves += 1,
                _ => {}
            },
            // 文の替わり（区切りが変わっただけ = 片方がもう片方を含む物は、替わりに数えない）
            "map" => match r["e"].as_str() {
                Some("text" | "replace") if r["part"].as_bool() == Some(true) => t.resplits += 1,
                Some("text") => changes.push((ms, p, r["edit"].as_u64().unwrap_or(99))),
                Some("replace") if r["same_text"].as_bool() == Some(false) => {
                    changes.push((ms, r["old"].as_u64().unwrap_or(0), r["edit"].as_u64().unwrap_or(99)))
                }
                _ => {}
            },
            "out" => {
                let kind = r["kind"].as_str().unwrap_or("?").to_string();
                let what = r["what"].as_str().unwrap_or("?").to_string();
                if kind == "stake_hide" {
                    let gen = r["gen"].as_u64().unwrap_or(0);
                    let of = r["of_ms"].as_u64().unwrap_or(0);
                    let nr = hidden_gen.get(&(gen, of)).copied().unwrap_or_else(|| gens.get(&gen).map_or(0, |g| g.1));
                    let thin = nr > 0 && nr <= 12;
                    let same = matches!(what.as_str(), "same_place" | "moved" | "hidden");
                    if thin {
                        t.hide_thin.0 += 1;
                        t.hide_err_thin.0 += u64::from(same);
                    } else {
                        t.hide_thin.1 += 1;
                        t.hide_err_thin.1 += u64::from(same);
                    }
                }
                *t.outcomes.entry((kind, what)).or_default() += 1;
            }
            "wgc" => {
                t.wgc.0 += r["rects"].as_u64().unwrap_or(0);
                t.wgc.1 += r["changed"].as_u64().unwrap_or(0);
                t.wgc.2 += r["wgc_missed"].as_u64().unwrap_or(0);
                t.wgc.3 += r["wgc_unknown"].as_u64().unwrap_or(0);
                t.wgc.4 += r["calm_missed"].as_u64().unwrap_or(0);
            }
            "scroll" => {
                t.scroll_rows += 1;
                let step = r["dy"].as_f64().unwrap_or(0.0);
                let step = if step.abs() >= 0.5 { step } else { r["dx"].as_f64().unwrap_or(0.0) };
                *t.scroll.entry((format!("c{}", r["c"].as_u64().unwrap_or(0)), step.round() as i64)).or_default() += 1;
            }
            "wheel" => t.wheel += 1,
            "move" => t.starts.push((r["cursor"].as_bool() == Some(true), r["gap"].as_f64().unwrap_or(0.0))),
            "read" => {
                if let Some(g) = r["gap_ms"].as_f64() {
                    t.read_gaps.push(g);
                }
            }
            _ => {}
        }
    }
    if last > first {
        t.ms += last - first;
    }
    // 見落とし: 文が替わる前 3 秒（とあと 0.3 秒）に、その訳の杭が読む・隠すを出したか
    for (ms, p, edit) in changes {
        let had = alive.get(&p).is_some_and(|v| v.iter().any(|(a, b)| *a <= ms && ms.saturating_sub(BEFORE_MS) <= *b));
        let lead = calls.get(&p).and_then(|v| {
            v.iter().filter(|c| **c + BEFORE_MS >= ms && **c <= ms + AFTER_MS).min().map(|c| ms as f64 - *c as f64)
        });
        let small = edit <= 2;
        t.changes.0 += 1;
        t.changes.1 += u64::from(had);
        t.changes.2 += u64::from(had && lead.is_some());
        if small {
            t.small_changes.0 += 1;
            t.small_changes.1 += u64::from(had);
            t.small_changes.2 += u64::from(had && lead.is_some());
        }
        if let (true, Some(l)) = (had, lead) {
            t.lead_ms.push(l);
        }
    }
}

fn print(name: &str, t: &mut Tally) {
    let min = t.ms as f64 / 60_000.0;
    let per_min = |n: u64| if min > 0.0 { n as f64 / min } else { f64::NAN };
    let p = |a: u64, b: u64| 100.0 * a as f64 / b.max(1) as f64;
    let out = |kind: &str, what: &str| t.outcomes.get(&(kind.to_string(), what.to_string())).copied().unwrap_or(0);
    let total = |kind: &str| t.outcomes.iter().filter(|((k, _), _)| k == kind).map(|(_, n)| n).sum::<u64>();
    println!("== {name}: {:.1} 分・コマ {}・杭を打った {}", min, t.frames, t.plants);
    println!(
        "  杭の仕事: 1 秒ごとの中央値 {:.2} ms（その中央）・9 割 {:.2} ms（9 割の点）。確かめ {}（使い回し {:.1}%・広げた {}）",
        pct(&mut t.cost_p50, 0.5),
        pct(&mut t.cost_p90, 0.9),
        t.stake_checks,
        p(t.reused, t.stake_checks),
        t.widened
    );
    let w = |k: &str| t.why.get(k).copied().unwrap_or(0);
    if w("reused_wgc") + w("reused_sig") + w("chk_moved") + w("chk_unknown") + w("chk_touched") > 0 {
        println!(
            "  使い回した理由: WGC の変わった所に重ならない {:.1}%・読む所のバイトが同じ {:.1}%・動いた所でバイトが同じ {:.1}%。確かめた理由: 見込みが動いた（か覚えが無い） {:.1}%・変わった所が分からず指紋も違う {:.1}%・重なって指紋も違う {:.1}%・確かめ直し {:.1}%。持ち時間で回した {:.1}%（杭とコマの組に対して）",
            p(w("reused_wgc"), t.stake_checks),
            p(w("reused_sig"), t.stake_checks),
            p(w("reused_shift"), t.stake_checks),
            p(w("chk_moved"), t.stake_checks),
            p(w("chk_unknown"), t.stake_checks),
            p(w("chk_touched"), t.stake_checks),
            p(w("refreshed"), t.stake_checks),
            p(w("deferred"), t.stake_checks),
        );
        println!(
            "  先に見た杭 {}・入れ物のずれの所で見つかった {}・出ていく {}・粗い動きの地図 {} 回（流れを探した {}、1 秒の合計 中央値 {:.0} µs・9 割 {:.0} µs）",
            w("probes"),
            w("hinted"),
            w("leaving"),
            w("mapped"),
            w("searched"),
            pct(&mut t.map_us.clone(), 0.5),
            pct(&mut t.map_us, 0.9),
        );
    }
    if w("cursor_frames") + w("lost") > 0 || !t.starts.is_empty() {
        let n = t.starts.len() as u64;
        let under = t.starts.iter().filter(|s| s.0).count() as u64;
        let mut gaps: Vec<f64> = t.starts.iter().map(|s| s.1).collect();
        println!(
            "  カーソル（記録だけ）: 杭の入れ物の上にあったコマ {}・流れ始めた {n} 回（カーソルの下 {:.0}%、前に地図を取ってからのコマ数 中央値 {:.0}）・杭が見失った {} 回（カーソルの下 {:.0}%）",
            w("cursor_frames"),
            p(under, n),
            pct(&mut gaps, 0.5),
            w("lost"),
            p(w("lost_cursor"), w("lost")),
        );
    }
    if !t.src.is_empty() {
        let parts: Vec<String> = t
            .src
            .iter()
            .map(|(k, v)| {
                format!(
                    "{k} {}/{}（{:.0}%・1 回 {:.0} µs・山の差がはっきりしない {:.0}%）",
                    v[1],
                    v[0],
                    100.0 * v[1] / v[0].max(1.0),
                    v[2] / v[0].max(1.0),
                    100.0 * v[3] / v[1].max(1.0)
                )
            })
            .collect();
        println!("  位置の出どころ（合った/試した）: {}", parts.join("・"));
    }
    let drops: Vec<String> = t.drops.iter().map(|(k, n)| format!("{k} {n}")).collect();
    println!("  打ち切った: {}", drops.join("・"));
    for (kind, label) in [("sys_pause", "今の作りが隠した"), ("stake_hide", "杭が隠した")] {
        let n = total(kind);
        println!(
            "  {label}: 1 分あたり {:.1} 回（3 秒後: 別の所で見つかった {:.1}%・同じ文がそのまま {:.1}%・隠したまま {:.1}%・別の文 {:.1}%・消えた {:.1}%、{n} 件）",
            per_min(if kind == "sys_pause" { t.sys_pauses } else { t.hides }),
            p(out(kind, "moved"), n),
            p(out(kind, "same_place"), n),
            p(out(kind, "hidden"), n),
            p(out(kind, "other_text"), n),
            p(out(kind, "gone"), n),
        );
    }
    let n = total("stake_leave");
    if n > 0 {
        println!(
            "  杭が出ていくにした: {n} 件（3 秒後: 消えた {:.1}%・別の所で見つかった {:.1}%・同じ所 {:.1}%・別の文 {:.1}%・隠したまま {:.1}%）",
            p(out("stake_leave", "gone"), n),
            p(out("stake_leave", "moved"), n),
            p(out("stake_leave", "same_place"), n),
            p(out("stake_leave", "other_text"), n),
            p(out("stake_leave", "hidden"), n),
        );
    }
    let n = total("stake_read");
    let misfire = out("stake_read", "same_place") + out("stake_read", "moved") + out("stake_read", "hidden");
    println!(
        "  杭の読み直しの頼み: 1 分あたり {:.1} 回・空振り（3 秒後も同じ文） {:.1}%（{misfire}/{n}）",
        per_min(t.reads),
        p(misfire, n)
    );
    println!(
        "  杭の隠す誤り（同じ文が残った）: 高さ 12 px 以下の行 {:.1}%（{}/{}）・それより上 {:.1}%（{}/{}）",
        p(t.hide_err_thin.0, t.hide_thin.0),
        t.hide_err_thin.0,
        t.hide_thin.0,
        p(t.hide_err_thin.1, t.hide_thin.1),
        t.hide_err_thin.1,
        t.hide_thin.1
    );
    let n = total("stake_keep");
    println!(
        "  何も出さなかった見本の 3 秒後: 別の文 {:.1}%・消えた {:.1}%（{n} 件）",
        p(out("stake_keep", "other_text"), n),
        p(out("stake_keep", "gone"), n)
    );
    let (c, ch, cf) = t.changes;
    let (s, sh, sf) = t.small_changes;
    println!(
        "  文の替わり {c}（杭があった {ch}。区切りが変わっただけの {} 件は除く）: 前 3 秒に読む・隠すを出さなかった（見落とし） {:.1}%・1〜2 字の替わり {:.1}%（{}/{sh}）・先に気づいた時間の中央値 {:.0} ms",
        t.resplits,
        p(ch - cf, ch),
        p(sh - sf, sh),
        sh - sf,
        pct(&mut t.lead_ms, 0.5)
    );
    let _ = s;
    let (rects, changed, wmiss, wunk, cmiss) = t.wgc;
    println!(
        "  WGC の突き合わせ: 杭の四角 {rects}・バイトが変わった {changed}・WGC が知らせなかった {wmiss}（{:.1}%）・分からない {wunk}・見張りの升が知らせなかった {cmiss}（{:.1}%）。知らせなかった変わりを拾うまで 中央値 {:.0} コマ",
        p(wmiss, changed.saturating_sub(wunk)),
        p(cmiss, changed),
        pct(&mut t.wgc_late, 0.5)
    );
    let mut steps: Vec<(&(String, i64), &u64)> = t.scroll.iter().collect();
    steps.sort_by_key(|(_, n)| std::cmp::Reverse(**n));
    let top = steps.first().map_or(0, |(_, n)| **n);
    println!(
        "  流れる杭のずれ（入れ物ごと）: {} 回・いちばん多い量の割合 {:.0}%（{}）・ホイールの段 {}",
        t.scroll_rows,
        p(top, t.scroll_rows),
        steps.iter().take(4).map(|((c, s), n)| format!("{c} {s} px×{n}")).collect::<Vec<_>>().join("・"),
        t.wheel
    );
    println!(
        "  窓全体の読みの間: 10%・中央値・90% {:.0}/{:.0}/{:.0} ms（{} 回）",
        pct(&mut t.read_gaps.clone(), 0.1),
        pct(&mut t.read_gaps.clone(), 0.5),
        pct(&mut t.read_gaps, 0.9),
        t.read_gaps.len()
    );
}

pub fn run(args: &[String]) -> i32 {
    let app = args.iter().position(|a| a == "--app").and_then(|i| args.get(i + 1)).cloned();
    let mut paths: Vec<PathBuf> = args
        .iter()
        .enumerate()
        .filter(|(i, a)| !a.starts_with("--") && (*i == 0 || args[i - 1] != "--app"))
        .map(|(_, a)| PathBuf::from(a))
        .collect();
    if paths.is_empty() {
        paths.push(crate::stake_shadow::dir());
    }
    let mut files = Vec::new();
    for p in &paths {
        files_in(p, &mut files);
    }
    files.retain(|f| f.extension().is_some_and(|e| e == "jsonl"));
    files.sort();
    if files.is_empty() {
        eprintln!("記録がありません: {}", paths.iter().map(|p| p.display().to_string()).collect::<Vec<_>>().join(", "));
        return 1;
    }
    let mut by_app: BTreeMap<String, Tally> = BTreeMap::new();
    let mut all = Tally::default();
    for f in &files {
        let name = f.parent().and_then(|p| p.file_name()).map(|n| n.to_string_lossy().into_owned()).unwrap_or_default();
        if app.as_ref().is_some_and(|a| !name.eq_ignore_ascii_case(a)) {
            continue;
        }
        tally_file(f, by_app.entry(name).or_default());
        tally_file(f, &mut all);
    }
    println!(
        "記録 {} ファイル（{}）",
        files.len(),
        paths.iter().map(|p| p.display().to_string()).collect::<Vec<_>>().join(", ")
    );
    for (name, t) in by_app.iter_mut() {
        print(name, t);
    }
    if by_app.len() > 1 {
        print("全部", &mut all);
    }
    0
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn a_change_is_found_when_the_stake_called_before_it() {
        let dir = std::env::temp_dir().join(format!("kasane-stake-report-{}", std::process::id()));
        let _ = std::fs::create_dir_all(&dir);
        let f = dir.join("1.jsonl");
        let rows = [
            r#"{"k":"plant","ms":1000,"gen":1,"p":5,"line":0,"box":[0,0,100,10]}"#,
            r#"{"k":"plant","ms":1000,"gen":2,"p":6,"line":0,"box":[0,20,100,20]}"#,
            r#"{"k":"obs","ms":2000,"gen":1,"p":5,"hide":false,"read":true,"nr":10}"#,
            r#"{"k":"map","ms":2500,"e":"text","p":5,"edit":1}"#,
            r#"{"k":"map","ms":4000,"e":"replace","old":6,"p":7,"same_text":false,"edit":12}"#,
            r#"{"k":"obs","ms":5000,"gen":2,"p":6,"hide":true,"read":true,"nr":20}"#,
            r#"{"k":"out","ms":8000,"of_ms":5000,"kind":"stake_hide","gen":2,"p":6,"what":"same_place"}"#,
            r#"{"k":"out","ms":8000,"of_ms":2000,"kind":"stake_read","gen":1,"p":5,"what":"other_text"}"#,
        ];
        std::fs::write(&f, rows.join("\n")).unwrap();
        let mut t = Tally::default();
        tally_file(&f, &mut t);
        // 文の替わり 2 つ（どちらも杭があった）。訳 5 は前に読む頼みがあった、訳 6 は替わりのあとに出した = 見落とし
        assert_eq!(t.changes, (2, 2, 1));
        assert_eq!(t.small_changes, (1, 1, 1));
        assert_eq!((t.hides, t.reads), (1, 2));
        assert_eq!(t.hide_err_thin, (0, 1));
        let _ = std::fs::remove_dir_all(&dir);
    }
}
