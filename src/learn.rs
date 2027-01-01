//! 学習の組を貯める（M3.5、取り決め model-io-contract.md §7 の learn_pair/0.2）。
//!
//! - 窓の絵 1 枚（PNG）と、その時刻の出どころごとの答え（UIA・OCR。混ぜない）・見た範囲・動き・入れ物を、
//!   `%KASANE_HOME%\learn\<app>\<日付>\` に置く。モデル側の学び係が、タイルの切り方を決めて読む。
//! - 端末の中だけ。文は入れない（指紋と字数だけ: 判定の記録と同じ）。
//! - パスワード欄・入力欄は、保存の前に絵を塗りつぶす（`masked` にも書く）。その場所が分からない（設定 `protect_inputs` が
//!   切・UIA の問い合わせの答えが無い・古い）ときは保存しない（`masked` が None）。
//! - 設定で入れたときだけ動く（標準は切ってある）。チャットのアプリと、除外したアプリは貯めない。
//! - 書き出し（PNG にする・上限を超えたら古い物から消す）は別のスレッド。読み取りのスレッドを止めない。
use std::collections::{HashMap, HashSet};
use std::path::{Path, PathBuf};
use std::sync::mpsc::{self, Sender};
use std::sync::OnceLock;
use std::time::{Duration, Instant, SystemTime, UNIX_EPOCH};

use serde_json::{json, Value};

use crate::geom::Rect;
use crate::map::PieceId;
use crate::uia::UiaBlock;

/// 同じ窓で、抜き取りに貯める間隔
const EVERY: Duration = Duration::from_secs(60);
/// 場面が変わったとき（今の欠片の半分以上が、前に貯めたときに無かった）に貯める、前からの間隔の下限
const NEW_SCENE_AFTER: Duration = Duration::from_secs(10);

/// いつ貯めるか（窓ごと）。
pub struct Sampler {
    last: Option<Instant>,
    seen: HashSet<PieceId>,
}

impl Sampler {
    pub fn new() -> Self {
        Sampler { last: None, seen: HashSet::new() }
    }

    /// 今の欠片で貯めるか。貯めるなら理由（"first" / "new_scene" / "sample"）。画面が動いている間は貯めない
    /// （学習から外す組なので、はじめから貯めない）。
    pub fn due(&mut self, pieces: &[PieceId], moving: bool) -> Option<&'static str> {
        let why = self.why(pieces, moving)?;
        self.last = Some(Instant::now());
        self.seen = pieces.iter().copied().collect();
        Some(why)
    }

    /// `due` が貯めると答えるか（覚えは変えない）。
    pub fn would_save(&self, pieces: &[PieceId], moving: bool) -> bool {
        self.why(pieces, moving).is_some()
    }

    fn why(&self, pieces: &[PieceId], moving: bool) -> Option<&'static str> {
        if moving || pieces.is_empty() {
            return None;
        }
        Some(match self.last {
            None => "first",
            Some(t) if t.elapsed() >= EVERY => "sample",
            Some(t)
                if t.elapsed() >= NEW_SCENE_AFTER
                    && pieces.iter().filter(|p| !self.seen.contains(p)).count() * 2 > pieces.len() =>
            {
                "new_scene"
            }
            _ => return None,
        })
    }
}

/// 1 組の材料（読み取りのスレッドが集める）。座標はすべて画面の座標。
pub struct Shot<'a> {
    pub app: &'a str,
    /// 窓の読む言語と、サブの言語
    pub source: crate::lang::Source,
    pub subs: crate::lang::Subs,
    pub why: &'static str,
    /// 窓の絵（BGRA、上から下）と、その左上の画面の座標
    pub w: u32,
    pub h: u32,
    pub bgra: &'a [u8],
    pub origin: (i32, i32),
    pub dpi: f32,
    /// 入力欄とパスワード欄（塗りつぶす）。None なら場所が分からない: 保存しない
    pub masked: Option<&'a [(Rect, &'static str)]>,
    pub moving: bool,
    pub dirty_ratio: Option<f32>,
    pub since_ms: Option<u64>,
    /// 出どころごとに見た範囲（UIA は窓、OCR は読んだときだけ窓の中身）
    pub looked_uia: Vec<Rect>,
    pub looked_ocr: Vec<Rect>,
    /// この回に読んだ欠片（UIA と OCR。ブロックの ocr で分ける）と、何回続けて読めているか
    pub pieces: Vec<(PieceId, &'a UiaBlock, u32)>,
    /// 入れ物（見えている範囲。どこから分かったか: "uia" / "ocr"）
    pub containers: Vec<(Rect, &'static str)>,
    /// 訳を出している欠片の、文字の箱（どの出どころを採ったか）
    pub chosen: Vec<(Rect, &'static str)>,
}

/// 組を書き出す（設定が入っていて、貯めてよいアプリなら）。書き出しは別のスレッドに任せる。
pub fn save(shot: &Shot, options: &crate::panel::Learn) {
    // プライベートの間は貯めない
    if !options.on || options.excludes(shot.app) || crate::panel::private() {
        return;
    }
    let stamp = SystemTime::now().duration_since(UNIX_EPOCH).map(|d| d.as_millis() as u64).unwrap_or(0);
    let day = crate::panel::today();
    let dir = crate::panel::dir().join("learn").join(safe(shot.app)).join(day);
    let stem = format!("{stamp}");
    let Some(bgra) = masked_image(shot) else { return };
    let pair = pair(shot, &format!("f_{stem}.png"), stamp);
    let job = Job { dir, stem, w: shot.w, h: shot.h, bgra, json: pair.to_string(), cap: options.cap_mb * 1024 * 1024 };
    let _ = writer().send(job);
}

/// 保存する絵: 入力欄とパスワード欄を塗りつぶした写し。場所が分からなければ None（保存しない）。
pub fn masked_image(shot: &Shot) -> Option<Vec<u8>> {
    let fields: Vec<Rect> = shot.masked?.iter().map(|(r, _)| *r).collect();
    Some(painted(shot.bgra, shot.w, shot.h, shot.origin, &fields))
}

/// 絵（左上が画面の `origin`）の写しに、画面の座標の `fields` を塗りつぶした物。
pub fn painted(bgra: &[u8], w: u32, h: u32, origin: (i32, i32), fields: &[Rect]) -> Vec<u8> {
    let mut bgra = bgra.to_vec();
    for r in fields {
        paint(&mut bgra, w, h, local(*r, origin));
    }
    bgra
}

/// 組の JSON（learn_pair/0.2）。座標は保存する絵の座標（左上が 0, 0）。
pub fn pair(shot: &Shot, file: &str, stamp: u64) -> Value {
    let quad = |r: Rect| {
        let r = local(r, shot.origin);
        json!([[r.x, r.y], [r.x + r.w, r.y], [r.x + r.w, r.y + r.h], [r.x, r.y + r.h]])
    };
    let rect = |r: Rect| {
        let r = local(r, shot.origin);
        json!([r.x, r.y, r.w, r.h])
    };
    let fp = |b: &UiaBlock| format!("{:016x}", crate::trace::fingerprint(&b.text));
    let chars = |b: &UiaBlock| b.text.chars().count();
    let uia: Vec<Value> = shot
        .pieces
        .iter()
        .filter(|(_, b, _)| !b.ocr)
        .map(|(_, b, _)| {
            json!({
                "quad": quad(b.bounds()),
                "role": b.role,
                "font": b.font.as_ref().map(|f| json!({"family": f.family, "pt": f.size_pt})),
                "lines": b.lines.iter().map(|l| quad(*l)).collect::<Vec<_>>(),
                "fp": fp(b),
                "chars": chars(b),
                "offscreen": false,
            })
        })
        .collect();
    let ocr: Vec<Value> = shot
        .pieces
        .iter()
        .filter(|(_, b, _)| b.ocr)
        .map(|(_, b, _)| {
            json!({
                "quad": quad(b.bounds()),
                "lines": b.lines.iter().map(|l| quad(*l)).collect::<Vec<_>>(),
                "fp": fp(b),
                "chars": chars(b),
                "lang": crate::lang::of_mixed(&b.text, shot.source, shot.subs).code(),
            })
        })
        .collect();
    // 書式: UIA が教えた物だけ（x 高さは pt と拡大率から Segoe UI の比 0.5 で見積もる。画素から測るのは M8）
    let style: Vec<Value> = shot
        .pieces
        .iter()
        .filter_map(|(_, b, _)| {
            let x_height = b.font.as_ref().filter(|f| f.size_pt > 0.0).map(|f| f.size_pt * shot.dpi / 72.0 * 0.5);
            (x_height.is_some() || b.fg.is_some() || b.bg.is_some()).then(|| {
                json!({
                    "quad": quad(b.bounds()),
                    "x_height_px": x_height,
                    "fg": b.fg.map(hex),
                    "bg": b.bg.map(hex),
                    "from": "uia",
                })
            })
        })
        .collect();
    let persist: HashMap<String, u32> = shot.pieces.iter().map(|(id, _, age)| (id.to_string(), *age)).collect();
    json!({
        "schema": "learn_pair/0.2",
        "id": format!("{}-{stamp}", safe(shot.app)),
        "app": shot.app,
        "scene": Value::Null,
        "time": stamp / 1000,
        "why": shot.why,
        "frame": {"file": file, "w": shot.w, "h": shot.h, "dpi": shot.dpi, "capture": "wgc"},
        // タイルは窓の絵全体（学び係がタイルの切り方を決める）
        "tile": {"x": 0, "y": 0, "w": shot.w, "h": shot.h, "scale": 1.0, "mode": "native", "pad": [0, 0]},
        "masked": shot.masked.unwrap_or_default().iter().map(|(r, why)| json!({"quad": quad(*r), "why": why})).collect::<Vec<_>>(),
        "motion": {"moving": shot.moving, "dirty_ratio": shot.dirty_ratio, "since_ms": shot.since_ms},
        "looked": {
            "uia": shot.looked_uia.iter().map(|r| rect(*r)).collect::<Vec<_>>(),
            "ocr": shot.looked_ocr.iter().map(|r| rect(*r)).collect::<Vec<_>>(),
            "rules": [],
            "detector": [],
        },
        "answers": {"uia": uia, "ocr": ocr, "rules": [], "detector": [], "user": []},
        "style": style,
        "containers": shot.containers.iter().map(|(r, from)| json!({"rect": rect(*r), "kind": "view", "from": from})).collect::<Vec<_>>(),
        "persist": persist,
        "chosen": shot.chosen.iter().map(|(r, from)| json!({"quad": quad(*r), "from": from})).collect::<Vec<_>>(),
        "split": split(shot.app),
    })
}

/// 評価に回す組か（アプリのキーで決まる。1 割のアプリを評価に回す）。
fn split(app: &str) -> &'static str {
    if crate::trace::fingerprint(app).is_multiple_of(10) {
        "eval"
    } else {
        "train"
    }
}

fn hex(c: u32) -> String {
    // COLORREF = 0x00BBGGRR
    format!("#{:02x}{:02x}{:02x}", c & 255, (c >> 8) & 255, (c >> 16) & 255)
}

/// 画面の座標 → 保存する絵の座標。
fn local(r: Rect, origin: (i32, i32)) -> Rect {
    Rect { x: r.x - origin.0, y: r.y - origin.1, ..r }
}

/// ファイル名に使える形（英数字と . - _ だけ）。
fn safe(s: &str) -> String {
    s.chars().map(|c| if c.is_ascii_alphanumeric() || matches!(c, '.' | '-' | '_') { c } else { '_' }).collect()
}

/// 絵の矩形 `r` を灰色で塗りつぶす（絵からはみ出す所は塗らない）。
fn paint(bgra: &mut [u8], w: u32, h: u32, r: Rect) {
    let (x0, y0) = (r.x.max(0) as u32, r.y.max(0) as u32);
    let (x1, y1) = (((r.x + r.w).max(0) as u32).min(w), ((r.y + r.h).max(0) as u32).min(h));
    for y in y0..y1 {
        for x in x0..x1 {
            let i = ((y * w + x) * 4) as usize;
            bgra[i..i + 4].copy_from_slice(&[128, 128, 128, 255]);
        }
    }
}

// ---- 書き出しのスレッド ----

struct Job {
    dir: PathBuf,
    stem: String,
    w: u32,
    h: u32,
    bgra: Vec<u8>,
    json: String,
    cap: u64,
}

fn writer() -> &'static Sender<Job> {
    static TX: OnceLock<Sender<Job>> = OnceLock::new();
    TX.get_or_init(|| {
        let (tx, rx) = mpsc::channel::<Job>();
        std::thread::spawn(move || {
            let _ = unsafe {
                windows::Win32::System::Com::CoInitializeEx(None, windows::Win32::System::Com::COINIT_MULTITHREADED)
            };
            for job in rx {
                if let Err(e) = write(&job) {
                    eprintln!("学習の組を書けません: {e}");
                }
            }
        });
        tx
    })
}

fn write(job: &Job) -> Result<(), String> {
    std::fs::create_dir_all(&job.dir).map_err(|e| e.to_string())?;
    let png = encode_png(job.w, job.h, &job.bgra).map_err(|e| e.to_string())?;
    std::fs::write(job.dir.join(format!("f_{}.png", job.stem)), png).map_err(|e| e.to_string())?;
    std::fs::write(job.dir.join(format!("p_{}.json", job.stem)), &job.json).map_err(|e| e.to_string())?;
    if let Some(root) = job.dir.parent().and_then(Path::parent) {
        trim(root, job.cap);
    }
    Ok(())
}

/// BGRA（上から下）を PNG にする（WinRT の BitmapEncoder）。
pub fn encode_png(w: u32, h: u32, bgra: &[u8]) -> windows::core::Result<Vec<u8>> {
    use windows::Graphics::Imaging::{BitmapAlphaMode, BitmapEncoder, BitmapPixelFormat};
    use windows::Storage::Streams::{DataReader, InMemoryRandomAccessStream};
    let stream = InMemoryRandomAccessStream::new()?;
    let enc = BitmapEncoder::CreateAsync(BitmapEncoder::PngEncoderId()?, &stream)?.get()?;
    enc.SetPixelData(BitmapPixelFormat::Bgra8, BitmapAlphaMode::Ignore, w, h, 96.0, 96.0, bgra)?;
    enc.FlushAsync()?.get()?;
    let size = stream.Size()? as u32;
    let reader = DataReader::CreateDataReader(&stream.GetInputStreamAt(0)?)?;
    reader.LoadAsync(size)?.get()?;
    let mut out = vec![0u8; size as usize];
    reader.ReadBytes(&mut out)?;
    Ok(out)
}

/// `root`（learn フォルダ）の大きさが `cap` を超えたら、古い組（絵と JSON）から消す。
pub fn trim(root: &Path, cap: u64) {
    let mut files: Vec<(SystemTime, u64, PathBuf)> = Vec::new();
    let mut stack = vec![root.to_path_buf()];
    while let Some(d) = stack.pop() {
        let Ok(rd) = std::fs::read_dir(&d) else { continue };
        for e in rd.flatten() {
            let p = e.path();
            let Ok(m) = e.metadata() else { continue };
            if m.is_dir() {
                stack.push(p);
            } else {
                files.push((m.modified().unwrap_or(UNIX_EPOCH), m.len(), p));
            }
        }
    }
    let mut total: u64 = files.iter().map(|f| f.1).sum();
    if total <= cap {
        return;
    }
    files.sort_by_key(|f| f.0);
    for (_, len, p) in files {
        if total <= cap {
            break;
        }
        if std::fs::remove_file(&p).is_ok() {
            total -= len;
        }
    }
    // 空になった日付・アプリのフォルダも片付ける
    let _ = remove_empty(root);
}

fn remove_empty(d: &Path) -> bool {
    let Ok(rd) = std::fs::read_dir(d) else { return false };
    let mut empty = true;
    for e in rd.flatten() {
        let p = e.path();
        if p.is_dir() && remove_empty(&p) {
            let _ = std::fs::remove_dir(&p);
        } else {
            empty = false;
        }
    }
    empty
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::uia::Font;

    fn block(text: &str, r: Rect, ocr: bool) -> UiaBlock {
        UiaBlock {
            role: if ocr { "line" } else { "button" },
            text: text.into(),
            lines: vec![r],
            font: (!ocr).then(|| Font { family: "Segoe UI".into(), size_pt: 9.0, weight: 400, italic: false }),
            fg: None,
            bg: None,
            ocr,
            clip: None,
            guard: Vec::new(),
            words: Vec::new(),
            inline_color: None,
            hints: Vec::new(),
        }
    }

    #[test]
    fn a_pair_keeps_sources_apart_and_holds_no_text() {
        let save = block("Save changes", Rect { x: 120, y: 230, w: 90, h: 20 }, false);
        let line = block("Inventory full", Rect { x: 300, y: 400, w: 110, h: 18 }, true);
        let masked = [(Rect { x: 150, y: 300, w: 200, h: 24 }, "password")];
        let shot = Shot {
            app: "game.exe",
            source: crate::lang::Source::En,
            subs: [None; 2],
            why: "first",
            w: 800,
            h: 600,
            bgra: &[],
            origin: (100, 200),
            dpi: 120.0,
            masked: Some(&masked),
            moving: false,
            dirty_ratio: Some(0.02),
            since_ms: Some(900),
            looked_uia: vec![Rect { x: 100, y: 200, w: 800, h: 600 }],
            looked_ocr: vec![],
            pieces: vec![(1, &save, 3), (2, &line, 1)],
            containers: vec![],
            chosen: vec![(save.bounds(), "uia")],
        };
        let p = pair(&shot, "f_1.png", 1_700_000_000_000);
        let text = p.to_string();
        assert!(!text.contains("Save changes") && !text.contains("Inventory"), "文が入っている: {text}");
        assert_eq!(p["schema"], "learn_pair/0.2");
        assert_eq!(p["answers"]["uia"].as_array().unwrap().len(), 1);
        assert_eq!(p["answers"]["ocr"].as_array().unwrap().len(), 1);
        // 座標は保存する絵の座標（画面の (100, 200) が 0, 0）
        assert_eq!(p["answers"]["uia"][0]["quad"][0], json!([20, 30]));
        assert_eq!(p["masked"][0]["why"], "password");
        assert_eq!(p["persist"]["1"], 3);
        // 9 pt × 120 dpi / 72 × 0.5 = 7.5 px
        assert_eq!(p["style"][0]["x_height_px"], 7.5);
    }

    #[test]
    fn masked_fields_are_painted_over() {
        let (w, h) = (20u32, 10u32);
        let mut px = vec![0u8; (w * h * 4) as usize];
        paint(&mut px, w, h, Rect { x: 15, y: -2, w: 10, h: 4 });
        let at = |x: u32, y: u32| px[((y * w + x) * 4) as usize];
        assert_eq!(at(15, 0), 128);
        assert_eq!(at(19, 1), 128);
        assert_eq!(at(14, 0), 0);
        assert_eq!(at(15, 2), 0);
    }

    #[test]
    fn an_edit_box_and_a_password_box_are_painted_and_unknown_fields_are_not_saved() {
        // 窓の絵（画面の (100, 200) が左上、40×20）。入力欄（左）とパスワード欄（右）の所に白い字がある
        let (w, h) = (40u32, 20u32);
        let bgra = vec![255u8; (w * h * 4) as usize];
        let edit = Rect { x: 102, y: 204, w: 10, h: 6 };
        let password = Rect { x: 120, y: 204, w: 12, h: 6 };
        let masked = [(edit, "input"), (password, "password")];
        let mut shot = Shot {
            app: "app.exe",
            source: crate::lang::Source::En,
            subs: [None; 2],
            why: "first",
            w,
            h,
            bgra: &bgra,
            origin: (100, 200),
            dpi: 96.0,
            masked: Some(&masked),
            moving: false,
            dirty_ratio: None,
            since_ms: None,
            looked_uia: vec![],
            looked_ocr: vec![],
            pieces: vec![],
            containers: vec![],
            chosen: vec![],
        };
        let img = masked_image(&shot).expect("場所が分かれば保存する");
        let at = |x: u32, y: u32| img[((y * w + x) * 4) as usize];
        // 入力欄・パスワード欄の中は塗り（128）、外は元のまま
        assert_eq!((at(2, 4), at(11, 9)), (128, 128));
        assert_eq!((at(20, 4), at(31, 9)), (128, 128));
        assert_eq!((at(1, 4), at(15, 5), at(20, 10)), (255, 255, 255));
        // 場所が分からなければ保存しない
        shot.masked = None;
        assert!(masked_image(&shot).is_none());
    }

    #[test]
    fn would_save_matches_due_without_using_up_the_turn() {
        let mut s = Sampler::new();
        assert!(!s.would_save(&[1, 2], true));
        assert!(s.would_save(&[1, 2], false));
        assert!(s.would_save(&[1, 2], false), "覚えは変えない");
        assert_eq!(s.due(&[1, 2], false), Some("first"));
        assert!(!s.would_save(&[1, 2], false));
    }

    #[test]
    fn saves_first_then_samples_and_on_a_new_scene() {
        let mut s = Sampler::new();
        assert_eq!(s.due(&[1, 2], true), None, "動いている間は貯めない");
        assert_eq!(s.due(&[1, 2], false), Some("first"));
        assert_eq!(s.due(&[3, 4, 5], false), None, "すぐには貯めない");
        s.last = Some(Instant::now() - NEW_SCENE_AFTER);
        assert_eq!(s.due(&[1, 3, 4], false), Some("new_scene"));
        s.last = Some(Instant::now() - NEW_SCENE_AFTER);
        assert_eq!(s.due(&[1, 3, 4], false), None, "同じ場面");
        s.last = Some(Instant::now() - EVERY);
        assert_eq!(s.due(&[1, 3, 4], false), Some("sample"));
    }

    #[test]
    fn encodes_png_and_trims_the_oldest() {
        let png = encode_png(4, 3, &[200u8; 4 * 3 * 4]).unwrap();
        assert_eq!(&png[..8], b"\x89PNG\r\n\x1a\n");
        let dir = std::env::temp_dir().join(format!("kasane_learn_test_{}", std::process::id()));
        let day = dir.join("app.exe").join("2026-10-24");
        std::fs::create_dir_all(&day).unwrap();
        for i in 0..4 {
            std::fs::write(day.join(format!("f_{i}.png")), vec![0u8; 1000]).unwrap();
            std::thread::sleep(Duration::from_millis(20));
        }
        trim(&dir, 2500);
        let left: Vec<String> =
            std::fs::read_dir(&day).unwrap().flatten().map(|e| e.file_name().to_string_lossy().into()).collect();
        assert_eq!(left.len(), 2, "{left:?}");
        assert!(left.contains(&"f_3.png".to_string()), "新しい物が残る: {left:?}");
        let _ = std::fs::remove_dir_all(&dir);
    }
}
