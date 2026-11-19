//! 開発用の審判（設定 `judge`、architecture-next §27）。訳を重ねたあとの画面（設定 `capture` で、オーバーレイが取り込みに
//! 写るときだけ見える）を、数秒に 1 回 K2 で見て、おかしそうな所を見つける:
//! - 英語の残り: 訳を描いた所か、同じ高さのすぐ横に、K2 が英字の行を見る（`:an` のような消し残し・訳の下の 2 行目の英語）。
//!   R1 があれば読んでみて、英語と読めない物（ゲージの棒・短い日本語を K2 が英字と見た物）は落とす
//! - 重なり: 2 つの訳の描いた所が大きく重なる（分かれた 1 行目の訳が、下の行の訳に重なっていた）
//! - 見えない: 描いてから 1 秒たった訳の所に、K2 が字を何も見ない
//!
//! 見つけたら、その時の窓の中身の画面（PNG）と判定（JSON。位置と理由だけで、文は書かない）を
//! `%USERPROFILE%\.kasane\judge\` に残す（同じアプリは 10 秒に 1 回まで、全部で 300 MB を超えたら古い物から消す）。
//! 画面の絵はこの PC の中だけ（リポジトリに入れない）。判定の記録（trace）には数だけ。`kasane judge` で一覧。

use std::path::PathBuf;
use std::time::{Duration, SystemTime, UNIX_EPOCH};

use serde_json::json;

use crate::geom::{clip, Rect};
use crate::k2::decode::Script;

/// 見る間隔
pub const EVERY: Duration = Duration::from_secs(5);
/// 同じアプリの画面を残す間隔の下限
const SAVE_EVERY: Duration = Duration::from_secs(10);
/// 残す物の合計の上限
const MAX_BYTES: u64 = 300 * 1024 * 1024;
/// 描いてから、見えない・英語の残りを見るまでの時間（出てくる途中のフェードを見ない）
const SETTLED: Duration = Duration::from_secs(1);

/// 見つけた物の種類。
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Kind {
    EnglishLeft,
    Overlap,
    Missing,
}

impl Kind {
    pub fn name(self) -> &'static str {
        match self {
            Kind::EnglishLeft => "english_left",
            Kind::Overlap => "overlap",
            Kind::Missing => "missing",
        }
    }
}

/// 出している訳 1 つ（画面の座標）。
#[derive(Clone, Copy, Debug)]
pub struct Shown {
    pub id: u64,
    /// 描いた所（地を含む）
    pub region: Rect,
    /// 訳が英字だけ（英語のまま出している）
    pub english: bool,
    /// 描いてからの時間
    pub age: Duration,
}

/// K2 が見た行 1 つ（画面の座標）。
#[derive(Clone, Copy, Debug)]
pub struct Seen {
    pub rect: Rect,
    pub script: Script,
    pub score: f32,
}

/// 見つけた物 1 つ。
#[derive(Clone, Copy, Debug)]
pub struct Finding {
    pub kind: Kind,
    /// どの訳か（重なりは前の方）
    pub id: u64,
    /// どこか（英語の残りは K2 の行、重なりは重なった所、見えないは訳の所）
    pub rect: Rect,
    /// 英語の残りの、K2 の行の番号（`check` に渡した `seen` の中）
    pub line: Option<usize>,
}

fn area(r: Rect) -> i64 {
    r.w.max(0) as i64 * r.h.max(0) as i64
}

/// 規則で見る（学習は要らない。K2 が英字の行と日本語の行を見分けるので、それで足りる）。
pub fn check(shown: &[Shown], seen: &[Seen]) -> Vec<Finding> {
    let mut out = Vec::new();
    for s in shown {
        if s.age < SETTLED {
            continue;
        }
        // 英語の残り: 描いた所に英字の行の半分以上がある、または同じ高さで、描いた所の左右から高さの 3.5 倍以内にある
        // （訳が英語より短いと、消し残しの語尾が訳の右に離れて残る:「…わからない。      :an」）
        if !s.english {
            let reach = (3.5 * s.region.h as f32) as i32;
            let latin =
                seen.iter().enumerate().filter(|(_, l)| l.script == Script::Latin && l.score >= crate::k2::MIN_SCORE);
            for (i, l) in latin {
                let cy = l.rect.y + l.rect.h / 2;
                let same_row = cy >= s.region.y && cy < s.region.y + s.region.h;
                let gap = (l.rect.x - (s.region.x + s.region.w)).max(s.region.x - (l.rect.x + l.rect.w));
                if area(clip(l.rect, s.region)) * 2 >= area(l.rect) || (same_row && gap <= reach) {
                    out.push(Finding { kind: Kind::EnglishLeft, id: s.id, rect: l.rect, line: Some(i) });
                }
            }
        }
        // 見えない: 描いた所に、K2 が何の字も見ない
        if !seen.iter().any(|l| l.score >= 0.3 && area(clip(l.rect, s.region)) > 0) {
            out.push(Finding { kind: Kind::Missing, id: s.id, rect: s.region, line: None });
        }
    }
    // 重なり: 2 つの訳の描いた所が、小さい方の 3 割以上重なる
    for (i, a) in shown.iter().enumerate() {
        for b in &shown[i + 1..] {
            let c = clip(a.region, b.region);
            if area(c) * 10 >= area(a.region).min(area(b.region)) * 3 {
                out.push(Finding { kind: Kind::Overlap, id: a.id, rect: c, line: None });
            }
        }
    }
    out
}

/// 英語の残りの K2 の行を R1 で読み（`read`。`lines` は `check` に渡した `seen` と同じ並び）、英語と読めない物を落とす
/// （ユーザーのゲームで、ゲージの棒と訳の「お金」を K2 が英字の行と見て、英語の残りが 1 回 10 件ほど出ていた）。
/// R1 が使えなければ、そのまま。落とした数を返す。
pub fn confirm_english(
    found: &mut Vec<Finding>,
    lines: &[crate::k2::ReadLine],
    read: impl FnOnce(&[crate::k2::ReadLine]) -> Option<Vec<crate::k2::Reading>>,
) -> usize {
    let mut asked: Vec<usize> = found.iter().filter(|f| f.kind == Kind::EnglishLeft).filter_map(|f| f.line).collect();
    asked.sort_unstable();
    asked.dedup();
    if asked.is_empty() {
        return 0;
    }
    let ask: Vec<crate::k2::ReadLine> = asked.iter().map(|&i| lines[i]).collect();
    let Some(readings) = read(&ask) else { return 0 };
    let english: Vec<usize> = asked.iter().zip(&readings).filter(|(_, r)| r.sure_english()).map(|(i, _)| *i).collect();
    let before = found.len();
    found.retain(|f| f.kind != Kind::EnglishLeft || f.line.is_none_or(|i| english.contains(&i)));
    before - found.len()
}

/// 置き場所（`%USERPROFILE%\.kasane\judge\`）。
pub fn dir() -> PathBuf {
    crate::panel::dir().join("judge")
}

/// 見つけた物と、その時の窓の中身の画面（BGRA、`area` は画面の座標）を残す。残したファイルの名前（拡張子なし）。
pub fn save(app: &str, area: Rect, bgra: &[u8], shown: &[Shown], seen: &[Seen], found: &[Finding]) -> Option<String> {
    // プライベートの間は残さない
    if crate::panel::private() {
        return None;
    }
    let dir = dir();
    std::fs::create_dir_all(&dir).ok()?;
    let ms = SystemTime::now().duration_since(UNIX_EPOCH).map(|d| d.as_millis()).unwrap_or(0);
    let safe: String = app.chars().map(|c| if c.is_ascii_alphanumeric() || c == '.' { c } else { '_' }).collect();
    let name = format!("{ms}_{safe}");
    // PNG（RGBA）
    let rgba: Vec<u8> = bgra.chunks_exact(4).flat_map(|p| [p[2], p[1], p[0], 255]).collect();
    let file = std::fs::File::create(dir.join(format!("{name}.png"))).ok()?;
    let mut enc = png::Encoder::new(std::io::BufWriter::new(file), area.w as u32, area.h as u32);
    enc.set_color(png::ColorType::Rgba);
    enc.set_depth(png::BitDepth::Eight);
    enc.write_header().ok()?.write_image_data(&rgba).ok()?;
    // 判定（座標は画面の中身の左上から）
    let rel = |r: Rect| json!([r.x - area.x, r.y - area.y, r.w, r.h]);
    let info = json!({
        "app": app,
        "window": [area.x, area.y, area.w, area.h],
        "findings": found.iter().map(|f| json!({ "kind": f.kind.name(), "id": f.id, "rect": rel(f.rect) })).collect::<Vec<_>>(),
        "shown": shown.iter().map(|s| json!({ "id": s.id, "region": rel(s.region), "english": s.english, "age_ms": s.age.as_millis() as u64 })).collect::<Vec<_>>(),
        "k2": seen.iter().map(|l| json!({ "rect": rel(l.rect), "script": l.script.name(), "score": (l.score * 100.0).round() / 100.0 })).collect::<Vec<_>>(),
    });
    std::fs::write(dir.join(format!("{name}.json")), serde_json::to_string_pretty(&info).ok()?).ok()?;
    trim(&dir);
    Some(name)
}

/// 合計が上限を超えたら、古い物から消す。
fn trim(dir: &std::path::Path) {
    let Ok(read) = std::fs::read_dir(dir) else { return };
    let mut files: Vec<(String, u64, PathBuf)> = read
        .flatten()
        .filter_map(|e| Some((e.file_name().to_string_lossy().to_string(), e.metadata().ok()?.len(), e.path())))
        .collect();
    files.sort_by(|a, b| a.0.cmp(&b.0)); // 名前の頭が時刻なので、名前の順 = 古い順
    let mut total: u64 = files.iter().map(|f| f.1).sum();
    for (_, size, path) in files {
        if total <= MAX_BYTES {
            break;
        }
        if std::fs::remove_file(&path).is_ok() {
            total -= size;
        }
    }
}

/// 同じアプリの画面を、前に残してから十分たったか。
pub fn may_save(last: Option<std::time::Instant>) -> bool {
    last.is_none_or(|t| t.elapsed() >= SAVE_EVERY)
}

/// `kasane judge`: 残した物を、種類ごとの数と新しい順に出す。
pub fn report() -> i32 {
    let dir = dir();
    let Ok(read) = std::fs::read_dir(&dir) else {
        println!(
            "まだ何も残っていません（{}）。settings.json に \"judge\": true と \"capture\": true を入れると動きます。",
            dir.display()
        );
        return 0;
    };
    let mut names: Vec<PathBuf> =
        read.flatten().map(|e| e.path()).filter(|p| p.extension().is_some_and(|x| x == "json")).collect();
    names.sort();
    let mut counts = std::collections::BTreeMap::<String, usize>::new();
    let mut apps = std::collections::BTreeMap::<String, usize>::new();
    for p in &names {
        let Ok(v) = serde_json::from_slice::<serde_json::Value>(&std::fs::read(p).unwrap_or_default()) else {
            continue;
        };
        *apps.entry(v["app"].as_str().unwrap_or("?").to_string()).or_default() += 1;
        for f in v["findings"].as_array().into_iter().flatten() {
            *counts.entry(f["kind"].as_str().unwrap_or("?").to_string()).or_default() += 1;
        }
    }
    println!("{} 枚（{}）", names.len(), dir.display());
    println!("見つけた物: {}", counts.iter().map(|(k, n)| format!("{k} {n}")).collect::<Vec<_>>().join("、"));
    println!("アプリ: {}", apps.iter().map(|(k, n)| format!("{k} {n}")).collect::<Vec<_>>().join("、"));
    for p in names.iter().rev().take(10) {
        let v: serde_json::Value = serde_json::from_slice(&std::fs::read(p).unwrap_or_default()).unwrap_or_default();
        let kinds: Vec<&str> =
            v["findings"].as_array().into_iter().flatten().filter_map(|f| f["kind"].as_str()).collect();
        println!("  {}  {}", p.with_extension("png").display(), kinds.join(" "));
    }
    0
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn english_left_that_r1_cannot_read_as_english_is_dropped() {
        let shown =
            [Shown { id: 1, region: Rect { x: 0, y: 0, w: 200, h: 40 }, english: false, age: Duration::from_secs(3) }];
        let latin = |x| Seen { rect: Rect { x, y: 10, w: 40, h: 16 }, script: Script::Latin, score: 0.8 };
        // 訳の中に英字の行が 2 つ: 本当の英語と、ゲージの棒
        let seen = [latin(10), latin(100)];
        let mut found = check(&shown, &seen);
        assert_eq!(found.len(), 2);
        let lines = [crate::k2::ReadLine { baseline: [[0.0, 0.0], [1.0, 0.0]], x_height: 8.0 }; 2];
        let read = |text: &str| crate::k2::Reading {
            text: text.into(),
            conf: vec![1.0; text.chars().count()],
            runs: 1,
            ..Default::default()
        };
        // R1 が使えなければ、そのまま
        assert_eq!(confirm_english(&mut found, &lines, |_| None), 0);
        assert_eq!(found.len(), 2);
        assert_eq!(
            confirm_english(&mut found, &lines, |a| Some(a.iter().zip(["Money", "i"]).map(|(_, t)| read(t)).collect())),
            1
        );
        assert_eq!(found.iter().map(|f| f.line).collect::<Vec<_>>(), vec![Some(0)]);
    }

    const R: Rect = Rect { x: 100, y: 100, w: 400, h: 30 };

    fn shown(region: Rect) -> Shown {
        Shown { id: 1, region, english: false, age: Duration::from_secs(3) }
    }

    fn seen(rect: Rect, script: Script) -> Seen {
        Seen { rect, script, score: 0.9 }
    }

    #[test]
    fn english_left_beside_or_under_a_translation_is_found() {
        let ja = seen(Rect { x: 105, y: 104, w: 380, h: 22 }, Script::Japanese);
        // 訳だけが見える: 何も無い
        assert!(check(&[shown(R)], &[ja]).is_empty());
        // 訳の右に、消し残しの英字（「:an」）
        let left = seen(Rect { x: 505, y: 104, w: 20, h: 18 }, Script::Latin);
        let f = check(&[shown(R)], &[ja, left]);
        assert_eq!(f.iter().map(|f| f.kind).collect::<Vec<_>>(), vec![Kind::EnglishLeft]);
        // 英語のまま出している訳（名前など）は見ない
        let en = Shown { english: true, ..shown(R) };
        assert!(check(&[en], &[seen(Rect { x: 105, y: 104, w: 200, h: 22 }, Script::Latin)]).is_empty());
        // 離れた所の英字（まだ訳していない別の札）は見ない
        assert!(check(&[shown(R)], &[ja, seen(Rect { x: 700, y: 104, w: 60, h: 18 }, Script::Latin)]).is_empty());
    }

    #[test]
    fn overlapping_and_invisible_translations_are_found() {
        let ja = |r: Rect| seen(r, Script::Japanese);
        // 下の行の訳に、上の訳が半分重なった
        let a = shown(R);
        let b = Shown { id: 2, region: Rect { y: 115, ..R }, ..a };
        let f =
            check(&[a, b], &[ja(Rect { x: 105, y: 104, w: 380, h: 22 }), ja(Rect { x: 105, y: 118, w: 380, h: 22 })]);
        assert_eq!(f.iter().map(|f| f.kind).collect::<Vec<_>>(), vec![Kind::Overlap]);
        // 描いたのに何も見えない
        assert_eq!(check(&[a], &[]).iter().map(|f| f.kind).collect::<Vec<_>>(), vec![Kind::Missing]);
        // 描いたばかり（フェードの途中）は見ない
        let fresh = Shown { age: Duration::from_millis(300), ..a };
        assert!(check(&[fresh], &[]).is_empty());
    }
}
