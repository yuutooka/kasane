//! W1（見る係）を本物の画面で学び直すための材料を、端末の中に貯める（設定 `w1_collect`。標準は切）。
//!
//! W1 v2 は合成の動画だけで学んだので、本物のゲーム（7 Days）では、字が変わった升の 98% を「背景だけ」と見て、
//! 動きの段が画素を照らして確かめた動きも見落としていた。そこで、本物の画面での W1 の入力と、動きの段の判定
//! （訳ごとに: そのまま・動いた量・変わった・待っている・下に新しい字）を組にして貯め、学び係が W1 v3 の学びと
//! 物差しに使う。
//!
//! 1 つの組 = `%KASANE_HOME%\w1data\<app>\<時刻>_<番号>.png` と同じ名前の `.json`:
//! - png: W1 の入力そのもの（窓を 320x192 に縮めた続きの 3 フレーム、古い順に縦に並べた 320x576 の RGB。左上に
//!   寄せ、余りは黒）。字は 1〜3 px の高さになり、読めない
//! - json: 窓の大きさ・縮めた倍率・訳ごとの判定（W1 の画素の座標の矩形、前のフレームでの位置）。文は残さない
//!
//! 貯め方: 何か動いた・変わったフレームは 0.5 秒に 1 つまで、何も起きていないフレームは 5 秒に 1 つ。上限 2 GB
//! （古い物から消す）。チャットのアプリと `learn_exclude` のアプリは貯めない。

use std::path::PathBuf;
use std::time::{Duration, Instant};

use crate::geom::Rect;
use crate::k2::watcher::{self, Fit};

/// 何か起きたフレームを貯める間の下限と、何も起きていないフレームを貯める間
const EVENT_EVERY: Duration = Duration::from_millis(500);
const STATIC_EVERY: Duration = Duration::from_secs(5);
/// 続きのフレームとみなす間（W1 はフレームの間 25〜50 ms を想定）
const GAP: Duration = Duration::from_millis(120);
/// 貯める量の上限
const CAP_BYTES: u64 = 2 << 30;

/// 訳 1 つの、このフレームでの動きの段の判定。
#[derive(Clone, Copy, Debug, PartialEq)]
pub enum Label {
    /// 元の字の画素が描いたときと同じ（動いていない）
    Stayed,
    /// 動いた先が見つかってずらした（窓の px）。`support` = 同じずれを見つけた訳の数
    Moved { dx: i32, dy: i32, support: usize },
    /// 字が変わって、動いた先も見つからず隠した
    Changed,
    /// 少しだけ変わって見えたので、隠さずに待っている
    Held,
    /// 訳の下（元の字の箱の外）に新しい字が出てきた
    Covered,
    /// 見えている範囲の端から出ていく
    Leaving,
}

/// 訳 1 つの判定（矩形は窓の枠からの相対、前のフレームでの位置）。
#[derive(Clone, Copy, Debug)]
pub struct Outcome {
    pub id: u64,
    pub rel: Rect,
    pub label: Label,
    pub ocr: bool,
}

pub struct Collector {
    fit: Option<Fit>,
    /// 縮めたフレーム（古い順、3 つまで）と、最後に足した時刻
    frames: Vec<Vec<u8>>,
    last_frame: Option<Instant>,
    last_event: Option<Instant>,
    last_static: Option<Instant>,
    count: u64,
    checked: Option<Instant>,
}

impl Collector {
    pub fn new() -> Self {
        Self {
            fit: None,
            frames: Vec::new(),
            last_frame: None,
            last_event: None,
            last_static: None,
            count: 0,
            checked: None,
        }
    }

    /// 縮めた窓の絵（`watcher::Shrinker` の物）を足す（貯める設定のときだけ呼ぶ。見張りが 1 フレームに 1 回だけ縮めて、
    /// W1 の見立てと分け合う）。
    pub fn push_small(&mut self, fit: Fit, small: Vec<u8>) {
        if self.fit != Some(fit) || self.last_frame.is_none_or(|t| t.elapsed() > GAP) {
            self.frames.clear();
        }
        (self.fit, self.last_frame) = (Some(fit), Some(Instant::now()));
        self.frames.push(small);
        if self.frames.len() > 3 {
            self.frames.remove(0);
        }
    }

    /// このフレームの判定と、続きの 3 フレームを、間が来ていれば貯める。`origin` は窓の絵の左上から窓の枠の左上まで
    /// （訳の矩形を窓の絵の座標にする）。
    pub fn save(&mut self, app: &str, window: (usize, usize), frame_offset: (i32, i32), outcomes: &[Outcome]) {
        // プライベートの間は貯めない（取っておいた絵も捨てる: 切ったあとに、入りの間の絵を書かない）
        if crate::panel::private() {
            self.frames.clear();
            return;
        }
        let (Some(fit), 3) = (self.fit, self.frames.len()) else { return };
        let event = outcomes.iter().any(|o| o.label != Label::Stayed);
        let due = if event {
            self.last_event.is_none_or(|t| t.elapsed() >= EVENT_EVERY)
        } else {
            self.last_static.is_none_or(|t| t.elapsed() >= STATIC_EVERY)
        };
        if !due || outcomes.is_empty() {
            return;
        }
        if event {
            self.last_event = Some(Instant::now());
        } else {
            self.last_static = Some(Instant::now());
        }
        self.count += 1;
        let dir = crate::panel::dir().join("w1data").join(app);
        let stamp = std::time::SystemTime::now().duration_since(std::time::UNIX_EPOCH).map_or(0, |d| d.as_millis());
        let name = format!("{stamp}_{:05}", self.count);
        // W1 の入力（planar、3 フレーム）を、縦に並べた RGB に
        let (w, h) = (watcher::W, watcher::H);
        let mut rgb = vec![0u8; w * h * 3 * 3];
        for (k, f) in self.frames.iter().enumerate() {
            for y in 0..h {
                for x in 0..w {
                    for c in 0..3 {
                        rgb[((k * h + y) * w + x) * 3 + c] = f[c * w * h + y * w + x];
                    }
                }
            }
        }
        let s = fit.scale;
        let boxes: Vec<serde_json::Value> = outcomes
            .iter()
            .map(|o| {
                let r = [
                    (o.rel.x + frame_offset.0) as f32 / s,
                    (o.rel.y + frame_offset.1) as f32 / s,
                    o.rel.w as f32 / s,
                    o.rel.h as f32 / s,
                ];
                let (label, shift, support) = match o.label {
                    Label::Stayed => ("stayed", [0.0, 0.0], 0),
                    Label::Moved { dx, dy, support } => ("moved", [dx as f32 / s, dy as f32 / s], support),
                    Label::Changed => ("changed", [0.0, 0.0], 0),
                    Label::Held => ("held", [0.0, 0.0], 0),
                    Label::Covered => ("covered", [0.0, 0.0], 0),
                    Label::Leaving => ("leaving", [0.0, 0.0], 0),
                };
                serde_json::json!({ "id": o.id, "rect": r, "label": label, "shift": shift, "support": support, "ocr": o.ocr })
            })
            .collect();
        let meta = serde_json::json!({
            "version": 1,
            "app": app,
            "time_ms": stamp as u64,
            "window": [window.0, window.1],
            "fit": { "cw": fit.cw, "ch": fit.ch, "scale": fit.scale },
            "image": { "w": w, "h": h * 3, "frames": 3, "order": "oldest first; the labels are for frame 2 -> frame 3" },
            "boxes": boxes,
        });
        let check = self.checked.is_none_or(|t| t.elapsed() > Duration::from_secs(60));
        if check {
            self.checked = Some(Instant::now());
        }
        // 書くのは別のスレッドで（見張りを止めない）
        std::thread::spawn(move || {
            if std::fs::create_dir_all(&dir).is_err() {
                return;
            }
            let png = dir.join(format!("{name}.png"));
            let ok = std::fs::File::create(&png).ok().and_then(|f| {
                let mut enc = png::Encoder::new(std::io::BufWriter::new(f), w as u32, (h * 3) as u32);
                enc.set_color(png::ColorType::Rgb);
                enc.set_depth(png::BitDepth::Eight);
                enc.write_header().ok()?.write_image_data(&rgb).ok()
            });
            if ok.is_some() {
                let _ = std::fs::write(
                    dir.join(format!("{name}.json")),
                    serde_json::to_vec_pretty(&meta).unwrap_or_default(),
                );
            }
            if check {
                trim(&crate::panel::dir().join("w1data"));
            }
        });
    }
}

/// 貯めた物が上限を超えていれば、古い物から消す。`_` で始まるフォルダ（学び係が学びに使った組を移す `_kept` など）
/// は消さず、上限にも数えない。
fn trim(root: &std::path::Path) {
    let mut files: Vec<(std::time::SystemTime, u64, PathBuf)> = Vec::new();
    let Ok(apps) = std::fs::read_dir(root) else { return };
    for app in apps.flatten().filter(|a| !a.file_name().to_string_lossy().starts_with('_')) {
        let Ok(entries) = std::fs::read_dir(app.path()) else { continue };
        for e in entries.flatten() {
            if let Ok(m) = e.metadata() {
                files.push((m.modified().unwrap_or(std::time::UNIX_EPOCH), m.len(), e.path()));
            }
        }
    }
    let mut total: u64 = files.iter().map(|f| f.1).sum();
    if total <= CAP_BYTES {
        return;
    }
    files.sort_by_key(|f| f.0);
    for (_, len, path) in files {
        if total <= CAP_BYTES * 9 / 10 {
            break;
        }
        if std::fs::remove_file(&path).is_ok() {
            total = total.saturating_sub(len);
        }
    }
}
