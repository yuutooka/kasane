//! 読み取りの結果の共通の形（観測、Observation）。docs/architecture-next.md §3.1、docs/model-io-contract.md §4。
//!
//! 出どころ（UIA・OCR・これから足す検出器・追跡・覚え帳）に関係なく、読み取りの結果をこの形にそろえる。
//! モデルとの境目もここ。今（M1）は `UiaBlock` から作って判定の記録に使うだけで、読み取りの流れ自体はまだ
//! `UiaBlock` のまま（M3 で地図に移すときに、こちらが主になる）。

use crate::geom::Rect;
use crate::uia::UiaBlock;

/// 窓の取り込みのフレームの番号（wgc::Frame::id。取り込みが無ければ 0）。
pub type FrameId = u64;

/// どこから読んだか。
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Source {
    Uia,
    Ocr,
    /// 文字・部品の検出器（モデル。M8 で足す）
    #[allow(dead_code)]
    Detector,
    /// 前のフレームから動きで写したもの
    #[allow(dead_code)]
    Tracker,
    /// 覚え帳（同じ場面で前に見たもの）
    #[allow(dead_code)]
    Memory,
}

impl Source {
    pub fn name(self) -> &'static str {
        match self {
            Source::Uia => "uia",
            Source::Ocr => "ocr",
            Source::Detector => "detector",
            Source::Tracker => "tracker",
            Source::Memory => "memory",
        }
    }
}

/// 4 点の外形（窓の座標）。読む向きの順: 左上・右上・右下・左下。回転・遠近を持てる。
#[derive(Clone, Copy, Debug, PartialEq)]
pub struct Quad(pub [[f32; 2]; 4]);

impl Quad {
    /// 軸に沿った四角から（4 点の特別な場合）。
    pub fn from_rect(r: Rect) -> Self {
        let (x0, y0, x1, y1) = (r.x as f32, r.y as f32, (r.x + r.w) as f32, (r.y + r.h) as f32);
        Quad([[x0, y0], [x1, y0], [x1, y1], [x0, y1]])
    }

    /// 読む向きの角度（度。左上 → 右上の辺の向き。右向きが 0、時計回りが正）。
    #[allow(dead_code)]
    pub fn angle(&self) -> f32 {
        let [a, b, _, _] = self.0;
        (b[1] - a[1]).atan2(b[0] - a[0]).to_degrees()
    }

    /// 全体を囲む軸に沿った四角。
    #[allow(dead_code)]
    pub fn bounds(&self) -> Rect {
        let xs = self.0.map(|p| p[0]);
        let ys = self.0.map(|p| p[1]);
        let (x0, x1) = (xs.iter().copied().fold(f32::MAX, f32::min), xs.iter().copied().fold(f32::MIN, f32::max));
        let (y0, y1) = (ys.iter().copied().fold(f32::MAX, f32::min), ys.iter().copied().fold(f32::MIN, f32::max));
        Rect { x: x0.floor() as i32, y: y0.floor() as i32, w: (x1 - x0).ceil() as i32, h: (y1 - y0).ceil() as i32 }
    }
}

/// 文字の画素（`Quad` の外接矩形の中、0..255 の確からしさ）。
#[allow(dead_code)] // 検出器（M8）が出す
#[derive(Clone, Debug)]
pub struct Mask {
    pub w: u32,
    pub h: u32,
    pub px: Vec<u8>,
}

/// 書きの種類。
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Script {
    Latin,
    Japanese,
    Other,
    Unknown,
}

impl Script {
    /// 文から推し量る: かな・漢字が 2 字以上なら日本語、英字が 2 字以上ならラテン、それ以外の文字があればほか。
    pub fn of(text: &str) -> Script {
        let ja = text.chars().filter(|&c| matches!(c as u32, 0x3040..=0x30FF | 0x4E00..=0x9FFF)).count();
        let latin = text.chars().filter(|c| c.is_ascii_alphabetic()).count();
        if ja >= 2 && ja >= latin {
            Script::Japanese
        } else if latin >= 2 {
            Script::Latin
        } else if text.chars().any(|c| c.is_alphabetic()) {
            Script::Other
        } else {
            Script::Unknown
        }
    }

    pub fn name(self) -> &'static str {
        match self {
            Script::Latin => "latin",
            Script::Japanese => "ja",
            Script::Other => "other",
            Script::Unknown => "unknown",
        }
    }
}

/// 書式の手がかり（分かる所だけ）。
#[derive(Clone, Copy, Debug, Default, PartialEq)]
pub struct StyleHint {
    /// 文字の大きさ（em の物理 px）
    pub em_px: Option<f32>,
    /// 文字色（COLORREF = 0x00BBGGRR）
    pub fg: Option<u32>,
    pub weight: Option<i32>,
    pub italic: Option<bool>,
}

/// 確からしさ（0..1）。
#[derive(Clone, Copy, Debug, PartialEq)]
pub struct Conf {
    /// 文字らしさ（UIA・OCR が文として返したものは 1）
    pub text: f32,
    /// 読みの確からしさ（UIA は 1。Windows OCR は値を返さないので None）
    pub read: Option<f32>,
}

/// 続きの印（design-next §11）。見えている範囲（clip）の縁で切れているか。
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub struct Continuation {
    /// 上が縁で切れている（前に続きがある）
    pub before: bool,
    /// 下が縁で切れている（後ろに続きがある）
    pub after: bool,
    /// 右が縁で切れている・「…」で省略されている
    pub cut_right: bool,
}

/// 読み取りの結果 1 つ（出どころに関係なく同じ形）。
#[derive(Clone, Debug)]
#[allow(dead_code)] // M1 では記録の要約にしか使わない。時刻・文・確からしさなどは、M3 で地図（融合）が読む
pub struct Observation {
    pub at: FrameId,
    pub source: Source,
    pub quad: Quad,
    pub lines: Vec<Quad>,
    #[allow(dead_code)] // 検出器（M8）が埋める
    pub mask: Option<Mask>,
    pub text: Option<String>,
    pub script: Script,
    pub style: StyleHint,
    /// 役割（今は UIA の役割の名前。部品の型の語彙は model-io-contract.md §5）
    pub role: &'static str,
    pub conf: Conf,
    pub cont: Continuation,
    /// 属する入れ物（M5 で入れ物ができるまでは None）
    pub container: Option<u32>,
    /// 見た目の指紋（今は文の指紋。画素の指紋・指紋モデルは後で）
    pub fingerprint: Option<u64>,
}

impl Observation {
    /// 今の読み取りのブロックから。`frame` は窓の枠（ブロックの矩形は画面の座標、観測は窓の座標）、`scale` は画面の
    /// 拡大率（UIA の pt を px にする）。
    pub fn from_block(b: &UiaBlock, at: FrameId, frame: Rect, scale: f32) -> Self {
        let rel = |r: Rect| Rect { x: r.x - frame.x, y: r.y - frame.y, ..r };
        let lines: Vec<Quad> = b.lines.iter().map(|&r| Quad::from_rect(rel(r))).collect();
        let bounds = b.bounds();
        let cont = match b.clip {
            Some(c) => {
                let (bx1, by1, cx1, cy1) = (bounds.x + bounds.w, bounds.y + bounds.h, c.x + c.w, c.y + c.h);
                Continuation {
                    before: bounds.y < c.y,
                    after: by1 > cy1,
                    cut_right: bx1 > cx1 || b.text.trim_end().ends_with(['…']) || b.text.trim_end().ends_with("..."),
                }
            }
            None => Continuation {
                cut_right: b.text.trim_end().ends_with(['…']) || b.text.trim_end().ends_with("..."),
                ..Default::default()
            },
        };
        Observation {
            at,
            source: if b.ocr { Source::Ocr } else { Source::Uia },
            quad: Quad::from_rect(rel(bounds)),
            lines,
            mask: None,
            text: Some(b.text.clone()),
            script: Script::of(&b.text),
            style: StyleHint {
                em_px: b.font.as_ref().filter(|f| f.size_pt > 0.0).map(|f| f.size_pt * scale * 96.0 / 72.0),
                fg: b.fg,
                weight: b.font.as_ref().map(|f| f.weight),
                italic: b.font.as_ref().map(|f| f.italic),
            },
            role: b.role,
            conf: Conf { text: 1.0, read: if b.ocr { None } else { Some(1.0) } },
            cont,
            container: None,
            fingerprint: Some(crate::trace::fingerprint(&b.text)),
        }
    }

    /// 判定の記録に添える短い説明（文の中身は入れない）。
    pub fn summary(&self) -> String {
        let mut s = format!("{} {} {} lines={}", self.source.name(), self.role, self.script.name(), self.lines.len());
        if let Some(em) = self.style.em_px {
            s += &format!(" em={em:.1}");
        }
        let c = self.cont;
        if c.before || c.after || c.cut_right {
            s += &format!(
                " cont={}{}{}",
                if c.before { "b" } else { "" },
                if c.after { "a" } else { "" },
                if c.cut_right { "r" } else { "" }
            );
        }
        s
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::uia::Font;

    fn block(text: &str, lines: Vec<Rect>, ocr: bool, clip: Option<Rect>) -> UiaBlock {
        UiaBlock {
            role: "text",
            text: text.into(),
            lines,
            font: (!ocr).then(|| Font { family: "Segoe UI".into(), size_pt: 9.0, weight: 400, italic: false }),
            fg: Some(0x00202020),
            bg: None,
            ocr,
            clip,
        }
    }

    #[test]
    fn a_uia_paragraph_becomes_an_observation_in_window_coordinates() {
        let frame = Rect { x: 100, y: 50, w: 800, h: 600 };
        let b = block(
            "Save changes before closing",
            vec![Rect { x: 120, y: 80, w: 200, h: 16 }, Rect { x: 120, y: 98, w: 120, h: 16 }],
            false,
            None,
        );
        let o = Observation::from_block(&b, 7, frame, 1.5);
        assert_eq!(o.at, 7);
        assert_eq!(o.source, Source::Uia);
        assert_eq!(o.quad, Quad::from_rect(Rect { x: 20, y: 30, w: 200, h: 34 }));
        assert_eq!(o.lines.len(), 2);
        assert_eq!(o.script, Script::Latin);
        assert_eq!(o.style.em_px, Some(18.0)); // 9pt x 1.5 x 96/72
        assert_eq!(o.conf.read, Some(1.0));
        assert_eq!(o.quad.angle(), 0.0);
        assert_eq!(o.quad.bounds(), Rect { x: 20, y: 30, w: 200, h: 34 });
    }

    #[test]
    fn blocks_cut_by_the_view_get_continuation_marks() {
        let frame = Rect::default();
        let clip = Some(Rect { x: 0, y: 100, w: 300, h: 100 });
        let top = block("continues from above", vec![Rect { x: 10, y: 90, w: 100, h: 16 }], true, clip);
        let o = Observation::from_block(&top, 0, frame, 1.0);
        assert!(o.cont.before && !o.cont.after && !o.cont.cut_right);
        assert_eq!(o.source, Source::Ocr);
        assert_eq!(o.conf.read, None);
        let wide = block("Open recent files…", vec![Rect { x: 250, y: 120, w: 40, h: 16 }], true, clip);
        assert!(Observation::from_block(&wide, 0, frame, 1.0).cont.cut_right);
    }

    #[test]
    fn scripts() {
        assert_eq!(Script::of("Settings"), Script::Latin);
        assert_eq!(Script::of("設定を保存"), Script::Japanese);
        assert_eq!(Script::of("12:30"), Script::Unknown);
        assert_eq!(Script::of("Привет"), Script::Other);
    }
}
