//! UI Automation から、窓に見えている英語の文字を取り出す。
//!
//! - 文書（Document で TextPattern があるもの。Web ページの本文やメモ帳の中身）は段落ごとに読む。
//!   段落の文字・行ごとの矩形・書体・大きさ・太さ・斜体・文字色・地の色・見出しかどうかが取れる。
//! - それ以外（ボタン・メニュー・タブ・リンク・チェックボックス・見出しの列・ラベル）は要素の Name を読む。
//!   文書の中にある要素は、文書の段落と重なるので読まない。
//! - 入力欄（Edit）とパスワードは読まない（ユーザーが打った文字を訳さない・外へ送らない）。
//!
//! UIA の呼び出しは相手のプロセスとのやり取りなので、相手が固まると待たされる。タイムアウトを短くし、
//! オーバーレイのスレッドでは呼ばない（このモジュールは専用のスレッドで使う）。

use std::time::Instant;

use windows::core::{Interface, Result, BSTR};
use windows::Win32::Foundation::{HWND, POINT, RECT};
use windows::Win32::System::Com::{CoCreateInstance, CoInitializeEx, CLSCTX_INPROC_SERVER, COINIT_MULTITHREADED};
use windows::Win32::System::Ole::{SafeArrayAccessData, SafeArrayDestroy, SafeArrayGetUBound, SafeArrayUnaccessData};
use windows::Win32::System::Variant::{VARIANT, VT_BSTR};
use windows::Win32::UI::Accessibility::*;
use windows::Win32::UI::WindowsAndMessaging::GetClassNameW;

use crate::geom::Rect;

/// 書体の情報（UIA の文字属性から。要素の Name から取った札には無い）。
#[derive(Clone, Debug, Default, PartialEq)]
pub struct Font {
    pub family: String,
    pub size_pt: f32,
    pub weight: i32,
    pub italic: bool,
}

/// 訳す単位 1 つ。
#[derive(Clone, Debug)]
pub struct UiaBlock {
    /// 翻訳器に渡す役割（button / menuitem / tab / link / checkbox / radio / header / heading / text）
    pub role: &'static str,
    pub text: String,
    /// 行ごとの矩形（画面の物理 px）。要素なら 1 つ。
    pub lines: Vec<Rect>,
    pub font: Option<Font>,
    /// 文字色と地の色（COLORREF = 0x00BBGGRR）。文書の段落だけ。
    pub fg: Option<u32>,
    #[allow(dead_code)] // 当てになるかはまだ分からない（調査 A の未解決）。M2 で画素と照らし合わせる
    pub bg: Option<u32>,
    /// OCR で読んだもの（行の矩形は OCR の行の箱。書体は分からない）
    pub ocr: bool,
    /// このブロックが見えている範囲（画面の座標）。文書の段落なら文書の見えている所（ブラウザなら表示域）、
    /// OCR なら窓の中身。消す・描く範囲はこの中に収め、はみ出す（表示域の端で切れている）ブロックは描かない
    pub clip: Option<Rect>,
    /// OCR の行ごとに、検出器（K2）が同じ所に見つけた英語の行（`lines` と同じ数。K2 を使わなかったときは空）
    pub hints: Vec<Option<LineHint>>,
    /// 消さない・訳を置かない箱（`lines` と同じ座標）。OCR の読みと R1 の読みで数が合わなかった語（設計 wave3 §2）:
    /// 数の画素は元のまま見せる。描く側は、ほかの文字の箱と同じに扱う（消す範囲を広げない・訳を重ねない）
    pub guard: Vec<Rect>,
    /// OCR の語の箱（`lines` と同じ座標）と、2 人の読み（OCR と R1）が位置で合ったか（設計 wave3 §1）。OCR で読んだ
    /// 物だけ（ほかは空）。出している訳を、あとの読みで差し替えてよいかを決めるのに使う（§1.1: 確かな語が増えたとき）
    pub words: Vec<(Rect, bool)>,
    pub inline_color: Option<crate::inline_color::SourceColors>,
}

impl UiaBlock {
    /// 2 人の読みが合った語の数（設計 wave3 §1）
    pub fn sure_words(&self) -> usize {
        self.words.iter().filter(|(_, s)| *s).count()
    }
}

/// 検出器（K2）が OCR の行と同じ所に見つけた英語の行の手がかり（M8）。座標は `UiaBlock::lines` と同じ。
#[derive(Clone, Copy, Debug, PartialEq)]
pub struct LineHint {
    /// K2 の四辺形の外接矩形（字の上端〜下端。g・p・y の下の分をいつも含み、左右は x 高さの半分の余白を含む）
    pub bounds: Rect,
    /// 検出時の四隅と基線。矩形の互換経路とは別に保持する。
    pub geometry: Option<crate::geom::LineGeometry>,
    /// x 高さ（px）。行の中の字によらない（OCR の行の箱は、上・下の出っ張りが無い語で低くなる: ocean）
    pub x_height: f32,
}

impl UiaBlock {
    /// Keep the raster's metrics, but refresh its screen position and visible container.
    pub fn relocate_to(&mut self, next: &Self) {
        let (old, new) = (self.bounds(), next.bounds());
        self.move_lines(new.x - old.x, new.y - old.y);
        self.clip = next.clip;
    }

    /// 描いた絵の材料のうち、測り方のゆれでは変わらない物（書体・色・読み方・行の数）が変わったか。
    /// 守る箱（`guard`）は、有る・無いが変わったときだけ（付いたら、前に消していた数の画素を戻すために描き直す。箱の
    /// 数 px のゆれでは描き直さない）。
    pub fn raster_kind_changed(&self, next: &Self) -> bool {
        self.font != next.font
            || self.fg != next.fg
            || !crate::inline_color::same_colors(self.inline_color, next.inline_color)
            || self.ocr != next.ocr
            || self.lines.len() != next.lines.len()
            || self.guard.is_empty() != next.guard.is_empty()
    }

    /// 描いた絵の材料が、どう違うか（判定の記録用の短い説明: 何が・いちばん大きくどれだけ）。
    pub fn raster_delta(&self, next: &Self) -> String {
        if self.raster_kind_changed(next) {
            return format!("kind lines={}>{} guard={}>{}", self.lines.len(), next.lines.len(), self.guard.len(), next.guard.len());
        }
        let (a, b) = (self.bounds(), next.bounds());
        let big = |v: Vec<i32>| v.into_iter().max_by_key(|d| d.abs()).unwrap_or(0);
        let pairs = || self.lines.iter().zip(&next.lines);
        let xh = self
            .hints
            .iter()
            .zip(&next.hints)
            .filter_map(|(o, n)| Some(n.as_ref()?.x_height - o.as_ref()?.x_height))
            .fold(0.0f32, |m, d| if d.abs() > m.abs() { d } else { m });
        let hints = |b: &Self| b.hints.iter().flatten().count();
        format!(
            "dw={} dh={} dx={} dy={} line_h={} xh={xh:+.1} hints={}>{}",
            big(pairs().map(|(x, y)| y.w - x.w).collect()),
            big(pairs().map(|(x, y)| y.h - x.h).collect()),
            big(pairs().map(|(x, y)| (y.x - b.x) - (x.x - a.x)).collect()),
            big(pairs().map(|(x, y)| (y.y - b.y) - (x.y - a.y)).collect()),
            a.h / self.lines.len().max(1) as i32,
            hints(self),
            hints(next)
        )
    }

    /// Compare the material used for the displayed raster, ignoring a common translation.
    /// Compare against the last *drawn* block so repeated subpixel changes cannot accumulate unnoticed.
    pub fn raster_changed(&self, next: &Self) -> bool {
        if self.raster_kind_changed(next) {
            return true;
        }
        let (a, b) = (self.bounds(), next.bounds());
        let line_h = a.h as f32 / self.lines.len().max(1) as f32;
        let tolerance = if self.ocr { 1.0f32.max(line_h * 0.04) } else { 0.5 };
        // 杭の段 2（`stake_keep`）: OCR の箱は読むたびに数 px ゆれる（動く背景の上の半透明の字では、幅 ±4 px・高さ ±3 px
        // がふつう。試しの動画 tools/moving-ground-replay.py で、組み直しの 6 割がこの幅の違いだけ。組み直すたびに訳が
        // 描き直され、大きさが跳ねた）。同じ文なら、このくらいの違いでは組み直さない
        let jitter = self.ocr && crate::panel::stake_keep();
        let tol_w = |w: i32| if jitter { (w as f32 * 0.08).max(4.0) } else { tolerance };
        let tol_h = if jitter { (line_h * 0.2).max(3.0) } else { tolerance };
        let differs = |x: f32, y: f32| (x - y).abs() > tolerance;
        let beyond = |x: f32, y: f32, tol: f32| (x - y).abs() > tolerance.max(tol);
        if self.lines.iter().zip(&next.lines).any(|(x, y)| {
            beyond(x.w as f32, y.w as f32, tol_w(x.w))
                || beyond(x.h as f32, y.h as f32, tol_h)
                || beyond((x.x - a.x) as f32, (y.x - b.x) as f32, tol_h)
                || beyond((x.y - a.y) as f32, (y.y - b.y) as f32, tol_h)
        }) {
            return true;
        }
        let tilted = crate::panel::options().tilted_text;
        self.hints.iter().zip(&next.hints).any(|(old, new)| {
            let (Some(old), Some(new)) = (old, new) else { return false };
            // The detector can alternate between adjacent height estimates (~1.4 px)
            // for the same menu row. Box dimensions above still detect an actual resize.
            let height_noise = if self.ocr { (0.08 * old.x_height).clamp(1.5, 2.5) } else { 0.5f32.max(old.x_height * 0.04) };
            if (old.x_height - new.x_height).abs() > height_noise {
                return true;
            }
            // 四隅の向きと大きさは、傾けて描くとき（開発用の `tilted_text`）だけ絵に効く。ふだんは見ない: 小さな字
            // （行の高さ 11 px）では K2 の四隅が読むたびに 1〜2 px ゆれ、同じ札を 1 秒に 1 回ほど組み直していた
            if !tilted {
                return false;
            }
            let (Some(x), Some(y)) = (old.geometry, new.geometry) else { return false };
            let (Some(xs), Some(ys)) = (x.size(), y.size()) else { return false };
            let angle = (x.quad.angle() - y.quad.angle() + 180.0).rem_euclid(360.0) - 180.0;
            angle.abs() > 1.0 || differs(xs[0], ys[0]) || differs(xs[1], ys[1])
        })
    }

    /// 行（と K2 の手がかり）を (dx, dy) ずらす。
    pub fn move_lines(&mut self, dx: i32, dy: i32) {
        for r in self
            .lines
            .iter_mut()
            .chain(self.guard.iter_mut())
            .chain(self.words.iter_mut().map(|(r, _)| r))
            .chain(self.hints.iter_mut().flatten().map(|h| &mut h.bounds))
        {
            r.x += dx;
            r.y += dy;
        }
        for hint in self.hints.iter_mut().flatten() {
            hint.geometry = hint.geometry.map(|g| g.translated(dx as f32, dy as f32));
        }
    }

    /// 全行を囲む矩形。
    pub fn bounds(&self) -> Rect {
        let x0 = self.lines.iter().map(|r| r.x).min().unwrap_or(0);
        let y0 = self.lines.iter().map(|r| r.y).min().unwrap_or(0);
        let x1 = self.lines.iter().map(|r| r.x + r.w).max().unwrap_or(0);
        let y1 = self.lines.iter().map(|r| r.y + r.h).max().unwrap_or(0);
        Rect { x: x0, y: y0, w: x1 - x0, h: y1 - y0 }
    }
}

/// UIA を読む係（別のスレッド）。読み取りのスレッドは結果を待たずに見張りを続ける（UIA が 1 回 0.9 秒かかる窓で、
/// 見張りが 15 秒のうち 11 秒止まり、訳が動く字に付いていかなかった: 7 Days、2026-10-31）。
/// 文字を読む（`request`。設定 `uia`）ほかに、入力欄とパスワード欄の矩形だけを取る軽い問い合わせ（`request_inputs`。設定
/// `protect_inputs`）も受ける。どちらも同じスレッドで順に答える。
pub struct Worker {
    jobs: std::sync::mpsc::Sender<Job>,
    done: std::sync::mpsc::Receiver<Done>,
    /// 頼んで、まだ受け取っていない
    busy: bool,
    /// 届いて、まだ使っていない結果（読んだ窓の枠・結果・かかった時間）
    ready: Option<(Rect, std::result::Result<Scan, String>, std::time::Duration)>,
    /// 入力欄の問い合わせを頼んで、まだ受け取っていない・届いてまだ使っていない答え
    inputs_busy: bool,
    inputs_ready: Option<(std::result::Result<Vec<(Rect, &'static str)>, String>, std::time::Duration)>,
}

/// 係への頼み。
enum Job {
    Scan(isize, Rect, bool, crate::lang::Source),
    Inputs(isize, Rect),
}

/// 係の答え。
enum Done {
    Scan(Rect, std::result::Result<Scan, String>, std::time::Duration),
    Inputs(std::result::Result<Vec<(Rect, &'static str)>, String>, std::time::Duration),
}

impl Worker {
    /// 係のスレッドを始める（その中で UIA を作る）。
    pub fn start() -> std::result::Result<Self, String> {
        let (jobs, rx) = std::sync::mpsc::channel::<Job>();
        let (tx, done) = std::sync::mpsc::channel();
        let (ok_tx, ok_rx) = std::sync::mpsc::channel();
        std::thread::Builder::new()
            .name("kasane-uia".into())
            .spawn(move || {
                let uia = match Uia::new() {
                    Ok(u) => {
                        let _ = ok_tx.send(Ok(()));
                        u
                    }
                    Err(e) => {
                        let _ = ok_tx.send(Err(format!("UI Automation を使えません: {e}")));
                        return;
                    }
                };
                for job in rx {
                    let t = Instant::now();
                    let done = match job {
                        Job::Scan(h, frame, prefetch, source) => {
                            SOURCE.with(|s| s.set(source));
                            let r =
                                uia.scan_with_prefetch(HWND(h as *mut _), frame, prefetch).map_err(|e| e.to_string());
                            Done::Scan(frame, r, t.elapsed())
                        }
                        Job::Inputs(h, frame) => {
                            let r = uia.inputs(HWND(h as *mut _), frame).map_err(|e| e.to_string());
                            Done::Inputs(r, t.elapsed())
                        }
                    };
                    if tx.send(done).is_err() {
                        break;
                    }
                }
            })
            .map_err(|e| e.to_string())?;
        ok_rx.recv().map_err(|e| e.to_string())??;
        Ok(Self { jobs, done, busy: false, ready: None, inputs_busy: false, inputs_ready: None })
    }

    /// 読んでいなければ、窓 `h`（枠 `frame`）を読むよう頼む（待たない）。`source` は窓の読む言語（訳す文の決まり:
    /// `lang::source_line`）。
    pub fn request(&mut self, h: HWND, frame: Rect, prefetch: bool, source: crate::lang::Source) {
        if !self.busy
            && self.ready.is_none()
            && self.jobs.send(Job::Scan(h.0 as isize, frame, prefetch, source)).is_ok()
        {
            self.busy = true;
        }
    }

    /// 問い合わせていなければ、窓 `h`（枠 `frame`）の入力欄とパスワード欄の矩形を問い合わせる（待たない）。頼めたら true。
    pub fn request_inputs(&mut self, h: HWND, frame: Rect) -> bool {
        if self.inputs_busy || self.inputs_ready.is_some() || self.jobs.send(Job::Inputs(h.0 as isize, frame)).is_err()
        {
            return false;
        }
        self.inputs_busy = true;
        true
    }

    /// 届いた答えを手元に移す。
    fn drain(&mut self) {
        while let Ok(d) = self.done.try_recv() {
            match d {
                Done::Scan(frame, r, took) => {
                    self.busy = false;
                    self.ready = Some((frame, r, took));
                }
                Done::Inputs(r, took) => {
                    self.inputs_busy = false;
                    self.inputs_ready = Some((r, took));
                }
            }
        }
    }

    /// 結果が届いているか（届いていれば手元に移す）。
    pub fn ready(&mut self) -> bool {
        self.drain();
        self.ready.is_some()
    }

    pub fn pending(&self) -> bool {
        self.busy
    }

    /// 届いた結果を受け取る。
    pub fn take(&mut self) -> Option<(Rect, std::result::Result<Scan, String>, std::time::Duration)> {
        self.ready();
        self.ready.take()
    }

    /// 入力欄の問い合わせの答えが届いているか（届いていれば手元に移す）。
    pub fn inputs_ready(&mut self) -> bool {
        self.drain();
        self.inputs_ready.is_some()
    }

    /// 入力欄の問い合わせの答え（矩形と種類・かかった時間）を受け取る。
    #[allow(clippy::type_complexity)]
    pub fn take_inputs(
        &mut self,
    ) -> Option<(std::result::Result<Vec<(Rect, &'static str)>, String>, std::time::Duration)> {
        self.drain();
        self.inputs_ready.take()
    }
}

/// 窓の枠 `frame` の中に、UIA で読めた物（文字・文書・訳さない所・入力欄）が 1 つも無いか。窓の外の矩形は数えない
/// （7 Days は、隠れた題名の帯のボタンを画面のはるか外 (-31991, -31991) に返していた）。
pub fn nothing_in(s: &Scan, frame: Rect) -> bool {
    let inside =
        |r: &Rect| r.x < frame.x + frame.w && r.y < frame.y + frame.h && r.x + r.w > frame.x && r.y + r.h > frame.y;
    s.blocks.iter().all(|b| !b.lines.iter().any(inside))
        && !s.documents.iter().any(inside)
        && !s.covered.iter().any(inside)
        && !s.masked.iter().any(|(r, _)| inside(r))
}

/// 1 回の読み取りの結果。
#[derive(Default)]
pub struct Scan {
    pub blocks: Vec<UiaBlock>,
    /// 文書の見えている所のすぐ下の段落（先に訳しておく。画面には描かない）
    pub prefetch: Vec<UiaBlock>,
    /// 段落を読んだ文書の見えている所（画面の座標）
    pub documents: Vec<Rect>,
    /// UIA で読めたが訳さない文字（日本語・コード）の矩形。OCR でも読まない
    pub covered: Vec<Rect>,
    /// 入力欄とパスワード欄（読まない。学習の組を保存するときは、絵を塗りつぶす）。(矩形, "input" | "password")
    pub masked: Vec<(Rect, &'static str)>,
    pub ms: f64,
}

/// 文書を読むときの段落の上限（長いページで読み取りが止まらないように）。
const MAX_PARAGRAPHS: usize = 400;
/// 1 つの札・段落の文字数の上限。
const MAX_CHARS: i32 = 4000;

pub struct Uia {
    uia: IUIAutomation,
    cache: IUIAutomationCacheRequest,
    cond: IUIAutomationCondition,
    /// 入力欄とパスワード欄だけを探す条件と、そのとき取る物（矩形・種類・パスワードか。名前は取らない）
    inputs_cond: IUIAutomationCondition,
    inputs_cache: IUIAutomationCacheRequest,
    mixed: windows::core::IUnknown,
    not_supported: windows::core::IUnknown,
}

impl Uia {
    /// このスレッドを MTA にして UIA を作る。
    pub fn new() -> Result<Self> {
        unsafe {
            let _ = CoInitializeEx(None, COINIT_MULTITHREADED);
            let uia: IUIAutomation = CoCreateInstance(&CUIAutomation8, None, CLSCTX_INPROC_SERVER)?;
            if let Ok(u2) = uia.cast::<IUIAutomation2>() {
                // 固まった相手に長く待たされない（調査報告の値）
                let _ = u2.SetConnectionTimeout(500);
                let _ = u2.SetTransactionTimeout(1500);
            }
            let cache = uia.CreateCacheRequest()?;
            for p in [
                UIA_NamePropertyId,
                UIA_BoundingRectanglePropertyId,
                UIA_ControlTypePropertyId,
                UIA_IsPasswordPropertyId,
            ] {
                cache.AddProperty(p)?;
            }
            let on_screen = uia.CreatePropertyCondition(UIA_IsOffscreenPropertyId, &VARIANT::from(false))?;
            let mut kinds: Option<IUIAutomationCondition> = None;
            for t in WANTED {
                let c = uia.CreatePropertyCondition(UIA_ControlTypePropertyId, &VARIANT::from(t.0))?;
                kinds = Some(match kinds {
                    Some(k) => uia.CreateOrCondition(&k, &c)?,
                    None => c,
                });
            }
            let cond = uia.CreateAndCondition(&on_screen, &kinds.expect("WANTED is not empty"))?;
            // 入力欄の問い合わせ: 見えている Edit か、パスワードの要素。答えは矩形と種類だけで、要素そのもの（相手の
            // プロセスの中の物への参照）は作らせない（AutomationElementMode_None。数が多い窓でも軽く済ませる）
            let edit =
                uia.CreatePropertyCondition(UIA_ControlTypePropertyId, &VARIANT::from(UIA_EditControlTypeId.0))?;
            let password = uia.CreatePropertyCondition(UIA_IsPasswordPropertyId, &VARIANT::from(true))?;
            let inputs_cond = uia.CreateAndCondition(&on_screen, &uia.CreateOrCondition(&edit, &password)?)?;
            let inputs_cache = uia.CreateCacheRequest()?;
            for p in [UIA_BoundingRectanglePropertyId, UIA_ControlTypePropertyId, UIA_IsPasswordPropertyId] {
                inputs_cache.AddProperty(p)?;
            }
            inputs_cache.SetAutomationElementMode(AutomationElementMode_None)?;
            let mixed = uia.ReservedMixedAttributeValue()?;
            let not_supported = uia.ReservedNotSupportedValue()?;
            Ok(Self { uia, cache, cond, inputs_cond, inputs_cache, mixed, not_supported })
        }
    }

    /// 窓 `hwnd` の、`visible`（画面座標）に入っている文字を読む。
    pub fn scan(&self, hwnd: HWND, visible: Rect) -> Result<Scan> {
        self.scan_with_prefetch(hwnd, visible, false)
    }

    /// 窓 `hwnd` の、`visible`（画面座標）に入っている入力欄とパスワード欄の矩形と種類（"input" | "password"）。
    /// 文字は読まない（名前も TextPattern も取らない。設定 `protect_inputs`: 読み取りの前に塗り、読んだ後も捨てる所）。
    pub fn inputs(&self, hwnd: HWND, visible: Rect) -> Result<Vec<(Rect, &'static str)>> {
        unsafe {
            let root = self.uia.ElementFromHandle(hwnd)?;
            let all = root.FindAllBuildCache(TreeScope_Subtree, &self.inputs_cond, &self.inputs_cache)?;
            let n = all.Length()?;
            let mut out = Vec::new();
            for i in 0..n {
                let e = all.GetElement(i)?;
                let Some(kind) = input_kind(e.CachedControlType()?, e.CachedIsPassword()?.as_bool()) else { continue };
                let r = rect_of(e.CachedBoundingRectangle()?);
                if r.w > 0 && r.h > 0 && intersects(r, visible) {
                    out.push((r, kind));
                }
            }
            Ok(out)
        }
    }

    /// `prefetch` なら、文書の見えている所のすぐ下の段落（8 つまで）も読む（スクロールする前に訳しておく）。
    pub fn scan_with_prefetch(&self, hwnd: HWND, visible: Rect, prefetch: bool) -> Result<Scan> {
        let started = Instant::now();
        let mut blocks = Vec::new();
        let mut ahead = Vec::new();
        unsafe {
            let root = self.uia.ElementFromHandle(hwnd)?;
            let terminal = is_terminal(hwnd);
            let all = root.FindAllBuildCache(TreeScope_Subtree, &self.cond, &self.cache)?;
            let n = all.Length()?;
            let mut elements = Vec::with_capacity(n as usize);
            for i in 0..n {
                elements.push(all.GetElement(i)?);
            }
            // 先に文書を読み、その範囲を覚えておく（中の要素は読まない）
            let mut documents: Vec<Rect> = Vec::new();
            let mut covered: Vec<Rect> = Vec::new();
            for e in &elements {
                // TextPattern があるかは、取ってみて確かめる（Firefox の文書は IsTextPatternAvailable を返さない）
                if e.CachedControlType()? != UIA_DocumentControlTypeId {
                    continue;
                }
                let r = rect_of(e.CachedBoundingRectangle()?);
                if !intersects(r, visible) {
                    continue;
                }
                if let Ok(tp) = e.GetCurrentPatternAs::<IUIAutomationTextPattern>(UIA_TextPatternId) {
                    let before = blocks.len();
                    if terminal {
                        self.terminal_lines(&tp, r, visible, &mut blocks, &mut covered)?;
                    } else {
                        self.paragraphs(&tp, r, visible, &mut blocks, &mut covered, prefetch.then_some(&mut ahead))?;
                    }
                    if blocks.len() > before {
                        documents.push(clip(r, visible));
                    }
                }
            }
            // 文書の中の部品（ボタンなど）。同じ所を段落としても読めてしまうので、あとで段落を捨てる
            let mut controls: Vec<Rect> = Vec::new();
            let mut masked: Vec<(Rect, &'static str)> = Vec::new();
            for e in &elements {
                let kind = e.CachedControlType()?;
                if let Some(input) = input_kind(kind, e.CachedIsPassword()?.as_bool()) {
                    let r = rect_of(e.CachedBoundingRectangle()?);
                    if r.w > 0 && r.h > 0 && intersects(r, visible) {
                        masked.push((r, input));
                    }
                    continue;
                }
                let Some(role) = role_of(kind) else { continue };
                let r = rect_of(e.CachedBoundingRectangle()?);
                // 文書の中の要素は段落で読んでいる。ただしボタンなどの部品は段落から外しているので要素で読む
                let control = matches!(role, "button" | "checkbox" | "radio" | "tab");
                let in_doc = documents.iter().any(|d| contains_center(*d, r));
                if r.w <= 0 || r.h <= 0 || !intersects(r, visible) || (in_doc && !control) {
                    continue;
                }
                let text = clean(&e.CachedName()?.to_string());
                if !worth_translating(&text) {
                    if !text.is_empty() {
                        covered.push(r);
                    }
                    continue;
                }
                if control && in_doc {
                    controls.push(r);
                }
                blocks.push(UiaBlock {
                    role,
                    text,
                    lines: vec![r],
                    font: None,
                    fg: None,
                    bg: None,
                    ocr: false,
                    clip: documents.iter().find(|d| contains_center(**d, r)).copied(),
                    guard: Vec::new(),
                    words: Vec::new(),
                    inline_color: None,
                    hints: Vec::new(),
                });
            }
            // ボタンの並びを段落として読んだもの（「Sync nowView historyCancel」）は捨てる
            blocks.retain(|b| b.font.is_none() || !b.lines.iter().any(|l| coverage(*l, &controls) > 0.5));
            dedup(&mut blocks);
            let ms = started.elapsed().as_secs_f64() * 1000.0;
            Ok(Scan { blocks, prefetch: ahead, documents, covered, masked, ms })
        }
    }

    /// 文書を段落ごとに読む。見えている所の少し手前から読み始め、見えなくなったら止める。
    unsafe fn paragraphs(
        &self,
        tp: &IUIAutomationTextPattern,
        doc: Rect,
        visible: Rect,
        out: &mut Vec<UiaBlock>,
        covered: &mut Vec<Rect>,
        mut ahead: Option<&mut Vec<UiaBlock>>,
    ) -> Result<()> {
        let view = clip(doc, visible);
        // 読み始める所: 見えている所の 9 点（左上・中央・右下など）のうち、その点の段落が見えている所にある最初の点。
        // 左上の 1 点だけだと、余白や画像の上で文書の頭（見えていない所）に戻ることがある（Firefox）
        let mut start = None;
        'points: for y in [view.y + 4, view.y + view.h / 2, view.y + view.h - 4] {
            for x in [view.x + 4, view.x + view.w / 2, view.x + view.w - 4] {
                let Ok(candidate) = tp.RangeFromPoint(POINT { x, y }) else { continue };
                let p = candidate.Clone()?;
                p.ExpandToEnclosingUnit(TextUnit_Paragraph)?;
                if line_rects(&p).iter().any(|l| intersects(*l, view)) {
                    start = Some(candidate);
                    break 'points;
                }
            }
        }
        let r = match start {
            Some(r) => r,
            None => {
                let r = tp.DocumentRange()?;
                r.MoveEndpointByRange(TextPatternRangeEndpoint_End, &r, TextPatternRangeEndpoint_Start)?;
                r
            }
        };
        let mut seen = false;
        // 見えていない段落が続いた数（Chromium は画面外の段落を画面の端の 1×1 の矩形で返すので、
        // 「見えている所より下」で止められないことがある）
        let mut unseen = 0;
        for _ in 0..MAX_PARAGRAPHS {
            let p = r.Clone()?;
            p.ExpandToEnclosingUnit(TextUnit_Paragraph)?;
            let mut lines = merge_lines(line_rects(&p));
            let shown = lines.iter().any(|l| intersects(*l, view));
            if shown {
                seen = true;
                unseen = 0;
                let raw = p.GetText(MAX_CHARS)?.to_string();
                // 段落の中の埋め込み物（画像・canvas。文字は U+FFFC 1 つ）は段落の行から外す。そこは OCR で読み、
                // 訳を描く範囲にも入れない
                if raw.contains('\u{FFFC}') {
                    let objects = embedded_rects(&p);
                    lines.retain(|l| coverage(*l, &objects) < 0.5);
                }
                let text = strip_bullet(&clean(&raw.replace('\u{FFFC}', " ")));
                // 文字のある段落だけ OCR から外す（canvas や画像は「文字の無い段落」として返ってくるので、
                // そこは OCR で読む）
                if text.chars().any(|c| c.is_alphanumeric()) {
                    covered.extend(lines.iter().copied());
                }
                if worth_translating(&text) && !has_controls(&p) {
                    let (font, fg, bg, heading) = self.attributes(&p);
                    // 等幅の書体の段落はコード（Web ページのコードの欄）。文らしくなければ訳さない
                    if font.as_ref().is_some_and(|f| is_monospace(&f.family)) && !looks_like_prose(&text) {
                        if r.Move(TextUnit_Paragraph, 1)? == 0 {
                            break;
                        }
                        continue;
                    }
                    out.push(UiaBlock {
                        role: if heading { "heading" } else { "text" },
                        text,
                        lines,
                        font,
                        fg,
                        bg,
                        ocr: false,
                        clip: Some(view),
                        guard: Vec::new(),
                        words: Vec::new(),
                        inline_color: None,
                        hints: Vec::new(),
                    });
                }
            } else if seen {
                unseen += 1;
                // 先に訳す段落（見えている所のすぐ下。8 つまで）を集める
                if let Some(ahead) = ahead.as_deref_mut() {
                    if unseen >= 8 {
                        break;
                    }
                    let text = strip_bullet(&clean(&p.GetText(MAX_CHARS)?.to_string().replace('\u{FFFC}', " ")));
                    if worth_translating(&text) && !has_controls(&p) {
                        let (font, fg, bg, heading) = self.attributes(&p);
                        if !font.as_ref().is_some_and(|f| is_monospace(&f.family) && !looks_like_prose(&text)) {
                            let role = if heading { "heading" } else { "text" };
                            ahead.push(UiaBlock {
                                role,
                                text,
                                lines,
                                font,
                                fg,
                                bg,
                                ocr: false,
                                clip: None,
                                guard: Vec::new(),
                                words: Vec::new(),
                                inline_color: None,
                                hints: Vec::new(),
                            });
                        }
                    }
                } else if unseen >= 8 || lines.first().is_some_and(|l| l.y > view.y + view.h) {
                    break; // 見えている所を過ぎた
                }
            }
            if r.Move(TextUnit_Paragraph, 1)? == 0 {
                break;
            }
        }
        Ok(())
    }

    /// ターミナルを行ごとに読む。ターミナルは見えている所を 1 つの範囲として返す（Windows のコンソールは
    /// 改行の無い「桁数 × 行数」の文字と、行ごとの矩形）。行に切り分け、プロンプト・コマンド・コードの行を
    /// 外してから、OCR と同じ規則で文にまとめる（OCR より正確）。
    unsafe fn terminal_lines(
        &self,
        tp: &IUIAutomationTextPattern,
        doc: Rect,
        visible: Rect,
        out: &mut Vec<UiaBlock>,
        covered: &mut Vec<Rect>,
    ) -> Result<()> {
        let view = clip(doc, visible);
        let ranges = tp.GetVisibleRanges()?;
        let mut lines: Vec<crate::ocr::Line> = Vec::new();
        let mut font = None;
        for i in 0..ranges.Length()? {
            let range = ranges.GetElement(i)?;
            let raw = range.GetText(-1)?.to_string();
            let rects: Vec<Rect> = line_rects(&range);
            let Some(rows) = split_rows(&raw, rects.len()) else { continue };
            if font.is_none() {
                font = self.attributes(&range).0;
            }
            for (row, rect) in rows.iter().zip(&rects) {
                let text = clean(row);
                if text.is_empty() || !intersects(*rect, view) {
                    continue;
                }
                covered.push(*rect);
                // 行の矩形は行の幅いっぱい（前後の空白も含む）。等幅なので、文字のある桁だけに縮める
                let total = row.chars().count().max(1) as i64;
                let lead = row.chars().take_while(|c| *c == ' ').count() as i64;
                let end = (row.trim_end().chars().count() as i64).clamp(lead + 1, total.max(lead + 1));
                let x = rect.x + (rect.w as i64 * lead / total) as i32;
                let w = (rect.w as i64 * (end - lead) / total) as i32;
                lines.push(crate::ocr::Line { text, rect: Rect { x, w: w.max(1), ..*rect } });
            }
        }
        // コンソールは書体を教えてくれない: 等幅として扱う（和文は等幅の書体に、大きさは画素から）
        let font = font.or_else(|| Some(Font { family: "Consolas".into(), size_pt: 0.0, weight: 400, italic: false }));
        let prose: Vec<crate::ocr::Line> =
            lines.into_iter().filter(|l| worth_translating(&l.text) && !crate::ocr::looks_like_code(&l.text)).collect();
        for g in crate::ocr::group_wrapped(&prose) {
            out.push(UiaBlock {
                role: "line",
                text: crate::ocr::join(&g),
                lines: g.iter().map(|l| l.rect).collect(),
                font: font.clone(),
                fg: None,
                bg: None,
                ocr: false,
                clip: Some(view),
                guard: Vec::new(),
                words: Vec::new(),
                inline_color: None,
                hints: Vec::new(),
            });
        }
        Ok(())
    }

    /// 段落の書式。段落の中で混ざっていれば最初の 1 文字のものを使う。
    unsafe fn attributes(&self, p: &IUIAutomationTextRange) -> (Option<Font>, Option<u32>, Option<u32>, bool) {
        let read = |r: &IUIAutomationTextRange| {
            let get = |id| r.GetAttributeValue(id).ok().filter(|v| !self.is_special(v));
            let family = get(UIA_FontNameAttributeId).and_then(|v| bstr(&v));
            let size = get(UIA_FontSizeAttributeId).and_then(|v| f64::try_from(&v).ok());
            let weight = get(UIA_FontWeightAttributeId).and_then(|v| i32::try_from(&v).ok());
            let italic = get(UIA_IsItalicAttributeId).and_then(|v| bool::try_from(&v).ok());
            let fg = get(UIA_ForegroundColorAttributeId).and_then(|v| i32::try_from(&v).ok());
            let bg = get(UIA_BackgroundColorAttributeId).and_then(|v| i32::try_from(&v).ok());
            let style = get(UIA_StyleIdAttributeId).and_then(|v| i32::try_from(&v).ok());
            (family, size, weight, italic, fg, bg, style)
        };
        let mut a = read(p);
        if a.0.is_none() || a.1.is_none() || a.2.is_none() || a.4.is_none() {
            // 混ざっている: 段落の真ん中の 1 文字のものを使う（「Tip:」だけ太字の段落を、全部太字にしない）
            if let Ok(c) = p.Clone() {
                let half = p.GetText(MAX_CHARS).map(|t| t.len() as i32 / 2).unwrap_or(0);
                let _ = c.MoveEndpointByRange(TextPatternRangeEndpoint_End, &c, TextPatternRangeEndpoint_Start);
                let _ = c.Move(TextUnit_Character, half);
                if c.ExpandToEnclosingUnit(TextUnit_Character).is_ok() {
                    let b = read(&c);
                    a = (a.0.or(b.0), a.1.or(b.1), a.2.or(b.2), a.3.or(b.3), a.4.or(b.4), a.5.or(b.5), a.6.or(b.6));
                }
            }
        }
        let (family, size, weight, italic, fg, bg, style) = a;
        let font = match (family, size) {
            (Some(family), Some(size)) => Some(Font {
                family,
                size_pt: size as f32,
                weight: weight.unwrap_or(400),
                italic: italic.unwrap_or(false),
            }),
            _ => None,
        };
        let heading = style.is_some_and(|s| (StyleId_Heading1.0..=StyleId_Heading9.0).contains(&s));
        (font, fg.map(|c| c as u32), bg.map(|c| c as u32), heading)
    }

    /// 「混ざっている」「対応していない」を表す特別な値か。
    fn is_special(&self, v: &VARIANT) -> bool {
        windows::core::IUnknown::try_from(v).is_ok_and(|u| u == self.mixed || u == self.not_supported)
    }
}

/// 入力欄・パスワード欄なら、その種類（"input" | "password"。読まない・塗る所）。パスワードの要素は種類によらない。
pub fn input_kind(kind: UIA_CONTROLTYPE_ID, password: bool) -> Option<&'static str> {
    if password {
        Some("password")
    } else if kind == UIA_EditControlTypeId {
        Some("input")
    } else {
        None
    }
}

/// 読む要素の種類（Document は段落を読む）。Edit は読まない（場所だけ覚えて、学習の組の絵で塗りつぶす）。
const WANTED: [UIA_CONTROLTYPE_ID; 14] = [
    UIA_DocumentControlTypeId,
    UIA_EditControlTypeId,
    UIA_ButtonControlTypeId,
    UIA_SplitButtonControlTypeId,
    UIA_MenuItemControlTypeId,
    UIA_TabItemControlTypeId,
    UIA_HyperlinkControlTypeId,
    UIA_CheckBoxControlTypeId,
    UIA_RadioButtonControlTypeId,
    UIA_HeaderItemControlTypeId,
    UIA_TextControlTypeId,
    UIA_ListItemControlTypeId,
    UIA_TreeItemControlTypeId,
    UIA_DataItemControlTypeId,
];

/// 要素の種類 → 翻訳器に渡す役割。Document は段落で読むので None。
#[allow(non_upper_case_globals)] // windows の定数（UIA_*ControlTypeId）を match に使う
fn role_of(t: UIA_CONTROLTYPE_ID) -> Option<&'static str> {
    Some(match t {
        UIA_ButtonControlTypeId | UIA_SplitButtonControlTypeId => "button",
        UIA_MenuItemControlTypeId
        | UIA_ListItemControlTypeId
        | UIA_TreeItemControlTypeId
        | UIA_DataItemControlTypeId => "menuitem",
        UIA_TabItemControlTypeId => "tab",
        UIA_HyperlinkControlTypeId => "link",
        UIA_CheckBoxControlTypeId => "checkbox",
        UIA_RadioButtonControlTypeId => "radio",
        UIA_HeaderItemControlTypeId => "header",
        UIA_TextControlTypeId => "text",
        _ => return None,
    })
}

thread_local! {
    /// この係が読んでいる窓の、読む言語（`Worker::request` で頼まれるたびに入れる。ほかのスレッドからの読みは英語）
    static SOURCE: std::cell::Cell<crate::lang::Source> = const { std::cell::Cell::new(crate::lang::Source::En) };
}

/// 訳す価値があるか: 英字を含み、すでに日本語ではなく、長すぎない。読む言語が韓国語・中国語の窓では、その言語の文
/// （ハングル・かなの無い漢字のある文）も（`lang::source_line`）。
fn worth_translating(text: &str) -> bool {
    crate::lang::source_line(text, SOURCE.with(|s| s.get())) && text.chars().count() <= MAX_CHARS as usize
}

/// 英語の行か（訳す物か）: 引用符・かっこの中（英文の中に引いた日本語: `The sword "村正" is legendary`）を除き、
/// 残りの英字が 2 字以上で、かな・漢字の 3 倍以上（かな・漢字 1 字は英字 2〜3 字ぶんの意味を持つ）。日本語の UI の
/// 中の英単語（「Config 設定確認」）は日本語の行。引用符の外に何も無ければ（行ぜんぶが引用）、行の全体で数える。
/// モデル（K2）の書きの種類の正解も、同じ決め方にそろえる（docs/coordination/to-model-design.md 2026-10-29）。
pub fn english_line(text: &str) -> bool {
    letter_line(text, |c| c.is_ascii_alphabetic())
}

/// `english_line` の決め方を、字 `letter` の言語に当てる（アクセント付きのラテン文字・キリル文字）
pub fn letter_line(text: &str, letter: impl Fn(char) -> bool) -> bool {
    let count = |t: &str| {
        let letters = t.chars().filter(|&c| letter(c)).count();
        (letters, t.chars().filter(|&c| crate::look::typeset::is_ja(c)).count())
    };
    let outside = strip_quoted(text);
    let (letters, ja) = match count(&outside) {
        (l, j) if l >= 2 || j > 0 => (l, j),
        _ => count(text),
    };
    letters >= 2 && letters >= 3 * ja
}

/// 引用符・かっこで囲まれた所を除いた文（対になっていない記号はそのまま）。英語の ' は省略（don't）と区別が
/// つかないので見ない。
fn strip_quoted(text: &str) -> String {
    const PAIRS: [(char, char); 9] = [
        ('"', '"'),
        ('\u{201c}', '\u{201d}'),
        ('\u{2018}', '\u{2019}'),
        ('「', '」'),
        ('『', '』'),
        ('(', ')'),
        ('（', '）'),
        ('[', ']'),
        ('【', '】'),
    ];
    let chars: Vec<char> = text.chars().collect();
    let mut out = String::with_capacity(text.len());
    let mut i = 0;
    while i < chars.len() {
        if let Some(&(_, close)) = PAIRS.iter().find(|(open, _)| *open == chars[i]) {
            if let Some(j) = chars[i + 1..].iter().position(|&c| c == close) {
                out.push(' ');
                i += j + 2;
                continue;
            }
        }
        out.push(chars[i]);
        i += 1;
    }
    out
}

/// ターミナルの見えている所の文字を行に分ける。改行があればそこで、無ければ（Windows のコンソール）
/// 行の矩形の数で等分する（どの行も同じ桁数）。分けられなければ None。
fn split_rows(raw: &str, n: usize) -> Option<Vec<String>> {
    if n == 0 {
        return None;
    }
    if raw.contains('\n') {
        let rows: Vec<String> = raw.split('\n').map(|r| r.trim_end_matches('\r').to_string()).collect();
        return (rows.len() >= n).then(|| rows.into_iter().take(n).collect());
    }
    let chars: Vec<char> = raw.chars().collect();
    if !chars.len().is_multiple_of(n) {
        return None;
    }
    Some(chars.chunks(chars.len() / n).map(|c| c.iter().collect()).collect())
}

/// ターミナルの窓か（昔のコンソール・Windows Terminal）。
fn is_terminal(hwnd: HWND) -> bool {
    let mut buf = [0u16; 128];
    let n = unsafe { GetClassNameW(hwnd, &mut buf) }.max(0) as usize;
    matches!(String::from_utf16_lossy(&buf[..n]).as_str(), "ConsoleWindowClass" | "CASCADIA_HOSTING_WINDOW_CLASS")
}

/// 等幅の書体か（日本語の Windows の Chromium は等幅の既定が BIZ UDGothic）。
fn is_monospace(family: &str) -> bool {
    let f = family.to_ascii_lowercase();
    ["consolas", "courier", "mono", "cascadia", "menlo", "lucida console", "biz udgothic", "ms gothic"]
        .iter()
        .any(|m| f.contains(m))
}

/// 文らしいか（4 語以上で、文の終わりの記号で終わる）。等幅の書体で書かれた説明文などを訳すため。
fn looks_like_prose(text: &str) -> bool {
    text.split_whitespace().count() >= 4
        && text.trim_end().ends_with(['.', '!', '?', ':'])
        && !crate::ocr::looks_like_code(text)
}

/// 箇条書きの印（Chromium は「• 」を段落の文字に含めるが、行の矩形には含めない）を外す。
fn strip_bullet(s: &str) -> String {
    let t = s.trim_start_matches(['•', '◦', '▪', '▫', '‣', '⁃', '●', '○', '■', '□']);
    if t.len() < s.len() {
        t.trim_start().to_string()
    } else {
        s.to_string()
    }
}

/// 前後の空白を除き、改行やタブを空白 1 つにまとめる。
fn clean(s: &str) -> String {
    s.split_whitespace().collect::<Vec<_>>().join(" ")
}

/// 同じ文字でほぼ同じ場所の札は 1 つにする（ボタンとその中のラベルなど）。先に来た方（役割の強い方）を残す。
fn dedup(blocks: &mut Vec<UiaBlock>) {
    let mut kept: Vec<UiaBlock> = Vec::with_capacity(blocks.len());
    for b in blocks.drain(..) {
        let bb = b.bounds();
        let dup = kept.iter_mut().find(|k| k.text == b.text && overlap(k.bounds(), bb) > 0.6);
        match dup {
            Some(k) if k.role == "text" && b.role != "text" => *k = b,
            Some(_) => {}
            None => kept.push(b),
        }
    }
    *blocks = kept;
}

/// 段落に埋め込まれた要素（画像・canvas など）の矩形。
unsafe fn embedded_rects(p: &IUIAutomationTextRange) -> Vec<Rect> {
    let Ok(children) = p.GetChildren() else { return Vec::new() };
    let n = children.Length().unwrap_or(0);
    (0..n)
        .filter_map(|i| children.GetElement(i).ok())
        .filter_map(|e| e.CurrentBoundingRectangle().ok())
        .map(rect_of)
        .filter(|r| r.w > 0 && r.h > 0)
        .collect()
}

/// 段落の中にボタン・入力欄などの部品があるか（Web ページのボタンの並びは段落としても読めるが、
/// 名前が空白なしでつながる: 「Sync nowView historyCancel」。部品として 1 つずつ読む）。
unsafe fn has_controls(p: &IUIAutomationTextRange) -> bool {
    let Ok(children) = p.GetChildren() else { return false };
    let n = children.Length().unwrap_or(0);
    (0..n).any(|i| {
        children.GetElement(i).and_then(|e| e.CurrentControlType()).is_ok_and(|t| {
            [
                UIA_ButtonControlTypeId,
                UIA_CheckBoxControlTypeId,
                UIA_RadioButtonControlTypeId,
                UIA_ComboBoxControlTypeId,
                UIA_EditControlTypeId,
                UIA_SplitButtonControlTypeId,
            ]
            .contains(&t)
        })
    })
}

/// 行の矩形を整える: キャレットのような細い矩形（段落の区切り。次の段落の頭にある）と、画面外を表す
/// 1×1 を捨て、同じ行で書式ごとに分かれた矩形（太字・リンク）を 1 つにまとめる。
fn merge_lines(rects: Vec<Rect>) -> Vec<Rect> {
    let mut out: Vec<Rect> = Vec::new();
    for r in rects.into_iter().filter(|r| r.w > 2 && r.h > 2) {
        let same_line = out.iter_mut().find(|o| {
            let overlap = (o.y + o.h).min(r.y + r.h) - o.y.max(r.y);
            overlap * 2 >= o.h.min(r.h)
        });
        match same_line {
            Some(o) => {
                let (x0, y0) = (o.x.min(r.x), o.y.min(r.y));
                let (x1, y1) = ((o.x + o.w).max(r.x + r.w), (o.y + o.h).max(r.y + r.h));
                *o = Rect { x: x0, y: y0, w: x1 - x0, h: y1 - y0 };
            }
            None => out.push(r),
        }
    }
    out
}

unsafe fn line_rects(r: &IUIAutomationTextRange) -> Vec<Rect> {
    let mut out = Vec::new();
    let Ok(sa) = r.GetBoundingRectangles() else { return out };
    if sa.is_null() {
        return out;
    }
    let upper = SafeArrayGetUBound(sa, 1).unwrap_or(-1);
    let mut p: *mut std::ffi::c_void = std::ptr::null_mut();
    if upper >= 0 && SafeArrayAccessData(sa, &mut p).is_ok() {
        let d = std::slice::from_raw_parts(p as *const f64, (upper + 1) as usize);
        for c in d.as_chunks::<4>().0 {
            out.push(Rect {
                x: c[0].round() as i32,
                y: c[1].round() as i32,
                w: c[2].round() as i32,
                h: c[3].round() as i32,
            });
        }
        let _ = SafeArrayUnaccessData(sa);
    }
    let _ = SafeArrayDestroy(sa);
    out
}

fn bstr(v: &VARIANT) -> Option<String> {
    unsafe {
        if v.Anonymous.Anonymous.vt == VT_BSTR {
            let b: &BSTR = &v.Anonymous.Anonymous.Anonymous.bstrVal;
            return Some(b.to_string());
        }
    }
    None
}

fn rect_of(r: RECT) -> Rect {
    Rect { x: r.left, y: r.top, w: r.right - r.left, h: r.bottom - r.top }
}

fn intersects(a: Rect, b: Rect) -> bool {
    a.x < b.x + b.w && b.x < a.x + a.w && a.y < b.y + b.h && b.y < a.y + a.h
}

fn clip(a: Rect, b: Rect) -> Rect {
    let x0 = a.x.max(b.x);
    let y0 = a.y.max(b.y);
    let x1 = (a.x + a.w).min(b.x + b.w);
    let y1 = (a.y + a.h).min(b.y + b.h);
    Rect { x: x0, y: y0, w: (x1 - x0).max(0), h: (y1 - y0).max(0) }
}

fn contains_center(outer: Rect, r: Rect) -> bool {
    let (cx, cy) = (r.x + r.w / 2, r.y + r.h / 2);
    cx >= outer.x && cx < outer.x + outer.w && cy >= outer.y && cy < outer.y + outer.h
}

/// `r` のうち、`others` のどれかに覆われている割合（重なりは数え直さない程度の近似: 足して 1 で切る）。
fn coverage(r: Rect, others: &[Rect]) -> f32 {
    let area = (r.w * r.h).max(1);
    let sum: i32 = others.iter().map(|o| clip(r, *o)).map(|c| c.w * c.h).sum();
    (sum as f32 / area as f32).min(1.0)
}

/// 小さい方の面積に対する重なりの割合。
fn overlap(a: Rect, b: Rect) -> f32 {
    let c = clip(a, b);
    let small = (a.w * a.h).min(b.w * b.h).max(1);
    (c.w * c.h) as f32 / small as f32
}

#[cfg(test)]
mod hint_tests {
    use super::*;

    fn test_block() -> UiaBlock {
        let r = Rect { x: 100, y: 100, w: 200, h: 20 };
        UiaBlock {
            role: "text",
            text: "Settings".into(),
            lines: vec![r],
            font: None,
            fg: None,
            bg: None,
            ocr: true,
            clip: None,
            guard: Vec::new(),
            words: Vec::new(),
            inline_color: None,
            hints: vec![Some(LineHint {
                bounds: r,
                x_height: 10.0,
                geometry: Some(crate::geom::LineGeometry {
                    quad: crate::geom::Quad::from_rect(r),
                    baseline: [[100.0, 116.0], [300.0, 116.0]],
                }),
            })],
        }
    }

    #[test]
    fn geometry_survives_movement_and_observation_coordinates() {
        let mut b = test_block();
        b.move_lines(-300, 17);
        let hint = b.hints[0].unwrap();
        assert_eq!(hint.geometry.unwrap().baseline, [[-200.0, 133.0], [0.0, 133.0]]);
        let frame = Rect { x: -220, y: 100, w: 1000, h: 600 };
        let observed = crate::observe::Observation::from_block(&b, 9, frame, 1.25);
        assert_eq!(observed.lines[0], hint.geometry.unwrap().quad.translated(220.0, -100.0));
        assert_eq!(observed.quad, observed.lines[0]);
    }

    #[test]
    fn raster_tracks_size_and_font_changes_but_not_movement_or_small_noise() {
        let b = test_block();
        let mut moved = b.clone();
        moved.move_lines(900, -80);
        assert!(!b.raster_changed(&moved));
        let mut noisy = b.clone();
        noisy.lines[0].h += 1;
        noisy.hints[0].as_mut().unwrap().x_height += 0.4;
        assert!(!b.raster_changed(&noisy));
        noisy.hints[0].as_mut().unwrap().x_height = b.hints[0].unwrap().x_height + 1.4;
        assert!(!b.raster_changed(&noisy));
        noisy.lines[0].h += 1;
        assert!(b.raster_changed(&noisy));
        let mut scaled = b.clone();
        scaled.lines[0].w *= 2;
        scaled.lines[0].h *= 2;
        assert!(b.raster_changed(&scaled));
        let mut font = b.clone();
        font.font = Some(Font { size_pt: 16.0, ..Default::default() });
        assert!(b.raster_changed(&font));
        // A changed K2 thickness matters even when the OCR box itself does not change.
        let mut taller = b.clone();
        taller.hints[0].as_mut().unwrap().x_height = 12.0;
        assert!(b.raster_changed(&taller));
        let mut relocated = b.clone();
        relocated.relocate_to(&moved);
        assert_eq!(relocated.hints, moved.hints);
        assert!(!b.raster_changed(&relocated));
    }

    #[test]
    fn moving_a_block_moves_its_k2_hints() {
        let r = Rect { x: 10, y: 20, w: 30, h: 10 };
        let mut b = UiaBlock {
            role: "line",
            text: "x".into(),
            lines: vec![r],
            font: None,
            fg: None,
            bg: None,
            ocr: true,
            clip: None,
            guard: Vec::new(),
            words: Vec::new(),
            inline_color: None,
            hints: vec![Some(LineHint { bounds: r, geometry: None, x_height: 5.0 }), None],
        };
        b.move_lines(3, -4);
        assert_eq!(b.lines[0], Rect { x: 13, y: 16, w: 30, h: 10 });
        assert_eq!(b.hints[0].map(|h| h.bounds), Some(Rect { x: 13, y: 16, w: 30, h: 10 }));
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn edit_boxes_and_password_boxes_are_inputs() {
        assert_eq!(input_kind(UIA_EditControlTypeId, false), Some("input"));
        // パスワード欄は Edit でも Edit でなくても（Web の独自部品）パスワード
        assert_eq!(input_kind(UIA_EditControlTypeId, true), Some("password"));
        assert_eq!(input_kind(UIA_CustomControlTypeId, true), Some("password"));
        assert_eq!(input_kind(UIA_ButtonControlTypeId, false), None);
        assert_eq!(input_kind(UIA_TextControlTypeId, false), None);
    }

    #[test]
    fn filters_and_dedup() {
        assert!(worth_translating("Save changes?"));
        assert!(!worth_translating("12:30"));
        assert!(!worth_translating("保存 Save"));
        // 英文の中に引いた日本語・日本語の名前は英語の行（訳す）。日本語の UI の中の英単語は日本語の行
        assert!(english_line("The sword \"村正\" is legendary"));
        assert!(english_line("He said 「こんにちは」 and left."));
        assert!(english_line("Welcome to 東京 station"));
        assert!(!english_line("Config 設定確認"));
        assert!(!english_line("sample-plus リポジトリ初期化"));
        assert!(!english_line("「保存」をクリックしてください"));
        // 行ぜんぶが引用なら、中で数える
        assert!(english_line("\"Run, Forest!\""));
        assert!(!english_line("「村正」"));
        // 英語の ' は省略なので、引用とみなさない
        assert!(english_line("Don't save 'drafts' yet"));
        assert_eq!(clean("  Save\n changes\t?  "), "Save changes ?");
        assert_eq!(strip_bullet("• Back up your notebook."), "Back up your notebook.");
        assert_eq!(strip_bullet("Back up • now"), "Back up • now");
        assert!(is_monospace("BIZ UDGothic") && is_monospace("Cascadia Mono") && !is_monospace("BIZ UDPGothic"));
        assert!(!looks_like_prose("notes sync --full --verbose"));
        assert!(looks_like_prose("Error: the file could not be found."));
        let r = Rect { x: 10, y: 10, w: 80, h: 30 };
        let mut v = vec![
            UiaBlock {
                role: "text",
                text: "OK".into(),
                lines: vec![r],
                font: None,
                fg: None,
                bg: None,
                ocr: false,
                clip: None,
                guard: Vec::new(),
                words: Vec::new(),
                inline_color: None,
                hints: Vec::new(),
            },
            UiaBlock {
                role: "button",
                text: "OK".into(),
                lines: vec![r],
                font: None,
                fg: None,
                bg: None,
                ocr: false,
                clip: None,
                guard: Vec::new(),
                words: Vec::new(),
                inline_color: None,
                hints: Vec::new(),
            },
        ];
        dedup(&mut v);
        assert_eq!(v.len(), 1);
        assert_eq!(v[0].role, "button");
    }

    #[test]
    fn splits_console_rows() {
        let rows = split_rows("ab  cd  ef  ", 3).unwrap();
        assert_eq!(rows, vec!["ab  ", "cd  ", "ef  "]);
        assert_eq!(split_rows("one\r\ntwo\r\n", 2).unwrap(), vec!["one", "two"]);
        assert!(split_rows("abcde", 2).is_none());
    }

    #[test]
    fn merges_runs_and_drops_carets() {
        let r = |x, y, w, h| Rect { x, y, w, h };
        // Chromium: 太字の「Tip:」と続き、2 行目、次の段落の頭のキャレット
        let lines =
            merge_lines(vec![r(454, 980, 40, 33), r(493, 980, 991, 33), r(454, 1018, 228, 33), r(424, 1099, 1, 49)]);
        assert_eq!(lines, vec![r(454, 980, 1030, 33), r(454, 1018, 228, 33)]);
        assert!(merge_lines(vec![r(688, 1298, 1, 1)]).is_empty());
    }
}
