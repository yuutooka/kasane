//! 幹（K2）の生の出力 0.2（取り決め model-io-contract.md §3 A）を、行・部品・隔絶の面に直す。
//! docs/handoff/model/decode/decode.py の写し（同じ手順・同じ決まった値。手順の番号は decode/README.md）。
//! 試験は同じ場面（decode/cases/）を読み、許す誤差の中で decode.py と同じ結果になることを確かめる。
//!
//! 座標と向きの約束:
//! - 入力の px: 幹に渡した 640x352 の中。右が +x、下が +y。
//! - 窓の px: 原寸のタイルは「入力の px + タイルの左上」、縮小の使い方は「入力の px ÷ 倍率」。
//! - 向き θ: +x から +y へ回る角度、(−90°, 90°]。読む向き u = (cos θ, sin θ)、行の下向き n = (−sin θ, cos θ)。
//! - 四辺形: 左上・右上・右下・左下（読む向きの順）。

/// 生の出力の版。場面の `output_layout` と違えば比べない。
pub const LAYOUT: &str = "0.2";
/// text・widget の升（入力の px）
const CELL4: f64 = 4.0;
/// misc の升
const CELL8: f64 = 8.0;
/// 芯の確率のしきい値
const CORE_THRESHOLD: f32 = 0.3;
/// 行の書きの種類: ラテンの升が日本語の升のこの倍以上ならラテン（本体の `english_line` を幅に直した物）
const SCRIPT_LATIN_WIDTH_RATIO: f64 = 1.5;
/// 向きの方向の隙間が「x 高さのこの倍 + 升 1 つ」以下ならつなぐ
const MERGE_GAP_X: f64 = 1.0;
/// つなぐ 2 つの帯の中心の、行の下向きのずれの上限（x 高さの倍）
const MERGE_NORMAL_X: f64 = 0.5;
/// つなぐ 2 つの向きの差の上限
const MERGE_ANGLE_DEG: f64 = 10.0;
/// つなぐ 2 つの x 高さの比の上限
const MERGE_XH_RATIO: f64 = 1.3;
const WIDGET_THRESHOLD: f32 = 0.3;
const WIDGET_TOPK: usize = 100;
const ISOLATED_THRESHOLD: f32 = 0.5;

/// 部品の種類（`widget` の ch0〜13 の順）。
pub const WIDGETS: [&str; 14] = [
    "button",
    "tab",
    "menu_item",
    "list_row",
    "table_cell",
    "checkbox",
    "radio",
    "input",
    "icon",
    "gauge",
    "tooltip",
    "dialog_box",
    "hud_value",
    "sign",
];

/// 行の書きの種類（`text` の ch4〜6 の順）。
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Script {
    Latin,
    Japanese,
    Other,
}

impl Script {
    const ALL: [Script; 3] = [Script::Latin, Script::Japanese, Script::Other];

    pub fn name(self) -> &'static str {
        match self {
            Script::Latin => "latin",
            Script::Japanese => "japanese",
            Script::Other => "other",
        }
    }
}

/// 書きの種類ごとの縦の比（x 高さに対して）: 上へ = 字の上 / x − 1、下へ = 字の下 / x。
/// 標準は、ラテン・ほかが Segoe UI（字の下 g・p・y の分をいつも取る。消すための作り）、日本語が全角の枠に合わせた比。
/// 幹ごとに metadata の `kasane.font_ratios` で替わる（K2 v6 はラテン・ほかの上 0.50。decode.py の `ratios_of`）。
#[derive(Clone, Copy, Debug, PartialEq)]
pub struct FontRatios {
    pub latin: (f64, f64),
    pub japanese: (f64, f64),
    pub other: (f64, f64),
}

impl Default for FontRatios {
    fn default() -> Self {
        Self { latin: (0.40, 0.42), japanese: (0.70, 0.22), other: (0.40, 0.42) }
    }
}

impl FontRatios {
    /// `{"latin": {"up": .., "down": ..}, ...}` を標準の比に重ねる（無い種類・無い値は標準のまま）。
    pub fn from_json(v: &serde_json::Value) -> Self {
        let mut r = Self::default();
        for (name, slot) in [("latin", &mut r.latin), ("japanese", &mut r.japanese), ("other", &mut r.other)] {
            if let Some(up) = v[name]["up"].as_f64() {
                slot.0 = up;
            }
            if let Some(down) = v[name]["down"].as_f64() {
                slot.1 = down;
            }
        }
        r
    }

    fn of(&self, s: Script) -> (f64, f64) {
        match s {
            Script::Latin => self.latin,
            Script::Japanese => self.japanese,
            Script::Other => self.other,
        }
    }
}

/// 字と地の明暗（`text` の ch7）。
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Polarity {
    DarkOnLight,
    LightOnDark,
    Unknown,
}

impl Polarity {
    fn of(p: f64) -> Self {
        if p > 0.65 {
            Polarity::DarkOnLight
        } else if p < 0.35 {
            Polarity::LightOnDark
        } else {
            Polarity::Unknown
        }
    }

    pub fn name(self) -> &'static str {
        match self {
            Polarity::DarkOnLight => "dark_on_light",
            Polarity::LightOnDark => "light_on_dark",
            Polarity::Unknown => "unknown",
        }
    }
}

/// タイルの縁の升に触れた向き（`Line::touches` のビット）。
pub const TOUCH_LEFT: u8 = 1;
pub const TOUCH_RIGHT: u8 = 2;
pub const TOUCH_TOP: u8 = 4;
pub const TOUCH_BOTTOM: u8 = 8;

/// 1 本の行。
#[derive(Clone, Debug)]
pub struct Line {
    /// 字の上端〜下端の四辺形（入力の px）
    pub quad: [[f32; 2]; 4],
    /// ベースラインの左端・右端（入力の px）
    pub baseline: [[f32; 2]; 2],
    pub x_height: f32,
    pub angle_deg: f32,
    pub script: Script,
    pub polarity: Polarity,
    pub polarity_p: f32,
    /// 芯の確率の平均（しきい値で落とすのは使う側）
    pub score: f32,
    /// `TOUCH_*` の組
    pub touches: u8,
    /// 芯の升の数
    pub cells: u32,
    /// 書きごとの芯の升の数（ラテン・日本語・ほか）
    pub script_counts: [u32; 3],
    /// 窓の px
    pub quad_window: [[f32; 2]; 4],
    pub baseline_window: [[f32; 2]; 2],
    pub x_height_window: f32,
    /// 継ぎ目で 2 つのタイルの行をつないだ
    pub stitched: bool,
}

/// 1 つの部品。
#[derive(Clone, Debug)]
pub struct Widget {
    /// `WIDGETS` の添字
    pub kind: usize,
    pub score: f32,
    /// [左, 上, 右, 下]（入力の px）
    pub rect: [f32; 4],
    /// 窓の px
    pub rect_window: [f32; 4],
}

/// 1 タイルの復号の結果。
#[derive(Clone, Debug, Default)]
pub struct Decoded {
    pub lines: Vec<Line>,
    pub widgets: Vec<Widget>,
    /// 隔絶の面の外接矩形 [左, 上, 右, 下]（入力の px）
    pub isolated: Vec<[f32; 4]>,
}

/// タイルの置き方。
#[derive(Clone, Copy, Debug)]
pub enum Placement {
    /// 原寸のタイル。窓の中の左上
    Native { x: f32, y: f32 },
    /// 窓全体を縮めて左上に置いた。`pad` は余り（右・下、入力の px）
    Overview { scale: f32, pad: (f32, f32) },
}

#[derive(Clone, Copy, Debug)]
pub struct Meta {
    /// 幹の入力の大きさ（幅・高さ）
    pub input: (usize, usize),
    pub placement: Placement,
    /// 幹の縦の比（metadata の `kasane.font_ratios`）
    pub ratios: FontRatios,
}

impl Meta {
    /// 縮小の使い方なら、中心が余りに入っていないかを見る関数（原寸のタイルなら None）。
    fn inside(&self) -> Option<impl Fn(f32, f32) -> bool> {
        match self.placement {
            Placement::Overview { pad, .. } => {
                let (cw, ch) = (self.input.0 as f32 - pad.0, self.input.1 as f32 - pad.1);
                Some(move |cx: f32, cy: f32| cx < cw && cy < ch)
            }
            Placement::Native { .. } => None,
        }
    }

    fn to_window(&self, p: [f64; 2]) -> [f32; 2] {
        match self.placement {
            Placement::Native { x, y } => [(p[0] + x as f64) as f32, (p[1] + y as f64) as f32],
            Placement::Overview { scale, .. } => [(p[0] / scale as f64) as f32, (p[1] / scale as f64) as f32],
        }
    }
}

/// 生の出力の 1 つ（先頭の次元 1 を除いた [ch, 高さ, 幅]）。
#[derive(Clone, Copy)]
pub struct Planes<'a> {
    pub c: usize,
    pub h: usize,
    pub w: usize,
    pub data: &'a [f32],
}

impl<'a> Planes<'a> {
    pub fn new(c: usize, h: usize, w: usize, data: &'a [f32]) -> Self {
        assert_eq!(data.len(), c * h * w, "生の出力の大きさが合わない");
        Self { c, h, w, data }
    }

    fn at(&self, c: usize, y: usize, x: usize) -> f32 {
        self.data[(c * self.h + y) * self.w + x]
    }
}

/// 幹の出力のうち、復号に使う 3 つ。
#[derive(Clone, Copy)]
pub struct Raw<'a> {
    pub text: Planes<'a>,
    pub widget: Planes<'a>,
    pub misc: Planes<'a>,
}

fn sigmoid(x: f32) -> f32 {
    1.0 / (1.0 + (-x).exp())
}

/// 8 近傍の連結成分（升の (y, x) の並び）。見つける順は行の順（decode.py の np.nonzero と同じ）。
fn components(mask: &[bool], h: usize, w: usize) -> Vec<Vec<(usize, usize)>> {
    let mut seen = vec![false; mask.len()];
    let mut out = Vec::new();
    for start in 0..mask.len() {
        if !mask[start] || seen[start] {
            continue;
        }
        seen[start] = true;
        let mut stack = vec![(start / w, start % w)];
        let mut cells = Vec::new();
        while let Some((y, x)) = stack.pop() {
            cells.push((y, x));
            for yy in y.saturating_sub(1)..=(y + 1).min(h - 1) {
                for xx in x.saturating_sub(1)..=(x + 1).min(w - 1) {
                    let i = yy * w + xx;
                    if mask[i] && !seen[i] {
                        seen[i] = true;
                        stack.push((yy, xx));
                    }
                }
            }
        }
        out.push(cells);
    }
    out
}

fn median(mut v: Vec<f64>) -> f64 {
    v.sort_by(f64::total_cmp);
    let n = v.len();
    if n % 2 == 1 {
        v[n / 2]
    } else {
        0.5 * (v[n / 2 - 1] + v[n / 2])
    }
}

/// 芯の 1 成分（つないだあとも同じ形で持つ）。
#[derive(Clone)]
struct Seg {
    cells: Vec<(usize, usize)>,
    /// 升ごとの芯の確率
    p: Vec<f64>,
    xh: f64,
    theta: f64,
    script_logits: [f64; 3],
    script_counts: [u32; 3],
    polarity: f64,
    score: f64,
    /// 升の中心の平均（入力の px）
    mean: (f64, f64),
    touch: u8,
}

impl Seg {
    fn new(cells: Vec<(usize, usize)>, text: &Planes) -> Self {
        let n = cells.len() as f64;
        let p: Vec<f64> = cells.iter().map(|&(y, x)| sigmoid(text.at(0, y, x)) as f64).collect();
        let xh = median(cells.iter().map(|&(y, x)| (text.at(1, y, x) as f64).exp()).collect());
        let (mut c, mut s, mut pol) = (0.0, 0.0, 0.0);
        let mut logits = [0.0; 3];
        let mut counts = [0u32; 3];
        let (mut mx, mut my) = (0.0, 0.0);
        for &(y, x) in &cells {
            c += text.at(2, y, x) as f64;
            s += text.at(3, y, x) as f64;
            pol += text.at(7, y, x) as f64;
            let l = [text.at(4, y, x), text.at(5, y, x), text.at(6, y, x)];
            for k in 0..3 {
                logits[k] += l[k] as f64;
            }
            // argmax（同点は前の物: np.argmax と同じ）
            let best = (1..3).fold(0, |b, k| if l[k] > l[b] { k } else { b });
            counts[best] += 1;
            mx += (x as f64 + 0.5) * CELL4;
            my += (y as f64 + 0.5) * CELL4;
        }
        Seg {
            score: p.iter().sum::<f64>() / n,
            p,
            xh,
            theta: 0.5 * s.atan2(c),
            script_logits: logits.map(|l| l / n),
            script_counts: counts,
            polarity: sigmoid((pol / n) as f32) as f64,
            mean: (mx / n, my / n),
            cells,
            touch: 0,
        }
    }

    /// 向き `theta` の読む向きの、升の中心の射影の最小・最大。
    fn extent(&self, theta: f64) -> (f64, f64) {
        let (c, s) = (theta.cos(), theta.sin());
        self.cells.iter().fold((f64::INFINITY, f64::NEG_INFINITY), |(lo, hi), &(y, x)| {
            let pu = (x as f64 + 0.5) * CELL4 * c + (y as f64 + 0.5) * CELL4 * s;
            (lo.min(pu), hi.max(pu))
        })
    }
}

/// 升ごとの書きの数から、行の書きの種類を決める（ほか が多ければ ほか、ラテンの幅が日本語の 1.5 倍以上ならラテン、
/// そうでなく日本語の升があれば日本語。どれでもなければ平均の logit の最大）。
fn line_script(counts: [u32; 3], mean_logits: [f64; 3]) -> Script {
    let [lat, ja, oth] = counts;
    if oth > lat && oth > ja {
        return Script::Other;
    }
    if lat > 0 && lat as f64 >= SCRIPT_LATIN_WIDTH_RATIO * ja as f64 {
        return Script::Latin;
    }
    if ja > 0 {
        return Script::Japanese;
    }
    let best = (1..3).fold(0, |b, k| if mean_logits[k] > mean_logits[b] { k } else { b });
    Script::ALL[best]
}

fn angle_diff_deg(a: f64, b: f64) -> f64 {
    let d = (a - b).abs();
    d.min(180.0 - d)
}

fn should_merge(a: &Seg, b: &Seg) -> bool {
    if angle_diff_deg(a.theta.to_degrees(), b.theta.to_degrees()) > MERGE_ANGLE_DEG {
        return false;
    }
    if a.xh.max(b.xh) / a.xh.min(b.xh).max(1e-6) > MERGE_XH_RATIO {
        return false;
    }
    let th = 0.5 * ((2.0 * a.theta).sin() + (2.0 * b.theta).sin()).atan2((2.0 * a.theta).cos() + (2.0 * b.theta).cos());
    let xh = 0.5 * (a.xh + b.xh);
    let (ns, nc) = (-th.sin(), th.cos());
    let na = a.mean.0 * ns + a.mean.1 * nc;
    let nb = b.mean.0 * ns + b.mean.1 * nc;
    if (na - nb).abs() > MERGE_NORMAL_X * xh {
        return false;
    }
    // 升の中心 ± 半升を、芯の端とみなす
    let (a0, a1) = a.extent(th);
    let (b0, b1) = b.extent(th);
    let gap = (b0 - a1 - CELL4).max(a0 - b1 - CELL4).max(0.0);
    gap <= MERGE_GAP_X * xh + CELL4
}

fn merge(a: &Seg, b: &Seg, text: &Planes) -> Seg {
    let mut cells = a.cells.clone();
    cells.extend_from_slice(&b.cells);
    let mut s = Seg::new(cells, text);
    s.touch = a.touch | b.touch;
    s
}

fn round2(p: [f64; 2]) -> [f32; 2] {
    [p[0] as f32, p[1] as f32]
}

/// 手順 1〜4: 芯 → 成分 → つなぐ → 四辺形。
fn decode_text(text: &Planes, ratios: &FontRatios) -> Vec<(Line, [f64; 2], [f64; 2])> {
    let (gh, gw) = (text.h, text.w);
    let mask: Vec<bool> = text.data[..gh * gw].iter().map(|&v| sigmoid(v) > CORE_THRESHOLD).collect();
    let mut segs: Vec<Seg> = components(&mask, gh, gw)
        .into_iter()
        .map(|cells| {
            let mut touch = 0;
            if cells.iter().any(|c| c.0 == 0) {
                touch |= TOUCH_TOP;
            }
            if cells.iter().any(|c| c.0 == gh - 1) {
                touch |= TOUCH_BOTTOM;
            }
            if cells.iter().any(|c| c.1 == 0) {
                touch |= TOUCH_LEFT;
            }
            if cells.iter().any(|c| c.1 == gw - 1) {
                touch |= TOUCH_RIGHT;
            }
            let mut s = Seg::new(cells, text);
            s.touch = touch;
            s
        })
        .collect();
    // 変わらなくなるまで、前から 2 つずつ見てつなぐ（decode.py と同じ順で、最初につなげる組を選ぶ）。
    // つないだ組 (i, j) より前の組は、つないだ成分 i を含まなければ「つながない」と分かっているので見直さない
    let (mut known, mut changed) = (0, usize::MAX);
    'again: loop {
        for i in 0..segs.len() {
            for j in i + 1..segs.len() {
                if i < known && i != changed && j != changed {
                    continue;
                }
                if should_merge(&segs[i], &segs[j]) {
                    let b = segs.remove(j);
                    segs[i] = merge(&segs[i], &b, text);
                    (known, changed) = (i, i);
                    continue 'again;
                }
            }
        }
        break;
    }
    segs.iter()
        .map(|s| {
            let (u, n) = ([s.theta.cos(), s.theta.sin()], [-s.theta.sin(), s.theta.cos()]);
            let xh = s.xh;
            // 芯（x 帯）: 向きの方向は升の端まで、行の下向きは確率で重みを付けた中心
            let (pu0, pu1) = s.extent(s.theta);
            let (u0, u1) = (pu0 - CELL4 / 2.0, pu1 + CELL4 / 2.0);
            let mut wsum = 0.0;
            let mut n0 = 0.0;
            for (&(y, x), &p) in s.cells.iter().zip(&s.p) {
                n0 += p * ((x as f64 + 0.5) * CELL4 * n[0] + (y as f64 + 0.5) * CELL4 * n[1]);
                wsum += p;
            }
            let n0 = n0 / wsum;
            // 字の上端〜下端: 左右は 0.5 x を戻し、上下は書きの種類ごとの比で広げる
            let (left, right) = (u0 - 0.5 * xh, u1 + 0.5 * xh);
            let script = line_script(s.script_counts, s.script_logits);
            let (up, down) = ratios.of(script);
            let (top, bottom) = (n0 - 0.5 * xh - up * xh, n0 + 0.5 * xh + down * xh);
            let at = |a: f64, b: f64| [a * u[0] + b * n[0], a * u[1] + b * n[1]];
            let base = n0 + 0.5 * xh;
            let line = Line {
                quad: [at(left, top), at(right, top), at(right, bottom), at(left, bottom)].map(round2),
                baseline: [at(left, base), at(right, base)].map(round2),
                x_height: xh as f32,
                angle_deg: s.theta.to_degrees() as f32,
                script,
                polarity: Polarity::of(s.polarity),
                polarity_p: s.polarity as f32,
                score: s.score as f32,
                touches: s.touch,
                cells: s.cells.len() as u32,
                script_counts: s.script_counts,
                quad_window: [[0.0; 2]; 4],
                baseline_window: [[0.0; 2]; 2],
                x_height_window: xh as f32,
                stitched: false,
            };
            (line, at(left, base), at(right, base))
        })
        .collect()
}

/// 手順 6: 部品の熱の 3x3 の山（> 0.3）を上位 100 まで。
fn decode_widgets(widget: &Planes) -> Vec<Widget> {
    let (h, w) = (widget.h, widget.w);
    let mut cands: Vec<(f32, usize, usize, usize)> = Vec::new();
    for c in 0..WIDGETS.len() {
        for y in 0..h {
            for x in 0..w {
                let lv = widget.at(c, y, x);
                let v = sigmoid(lv);
                if v <= WIDGET_THRESHOLD {
                    continue;
                }
                // 山: 3x3 の熱がどれも v 以下。sigmoid は単調なので logit で比べ、大きいときだけ sigmoid で確かめる
                // （sigmoid が 1 に張り付くと、違う logit が同じ熱になる。decode.py は熱で比べる）
                let peak = (y.saturating_sub(1)..=(y + 1).min(h - 1)).all(|yy| {
                    (x.saturating_sub(1)..=(x + 1).min(w - 1)).all(|xx| {
                        let ln = widget.at(c, yy, xx);
                        ln <= lv || sigmoid(ln) <= v
                    })
                });
                if peak {
                    cands.push((v, c, y, x));
                }
            }
        }
    }
    // 点数の大きい順（同点は種類・y・x の大きい順: decode.py の sort(reverse=True) と同じ）。
    // 学んでいない頭は平らな熱を出し、升のほとんどが山になる（数万）ので、上位だけを選んでから並べる
    let order = |a: &(f32, usize, usize, usize), b: &(f32, usize, usize, usize)| {
        b.0.total_cmp(&a.0).then((b.1, b.2, b.3).cmp(&(a.1, a.2, a.3)))
    };
    if cands.len() > WIDGET_TOPK {
        cands.select_nth_unstable_by(WIDGET_TOPK, order);
        cands.truncate(WIDGET_TOPK);
    }
    cands.sort_by(order);
    cands
        .into_iter()
        .take(WIDGET_TOPK)
        .map(|(score, c, y, x)| {
            let (bw, bh) = ((widget.at(14, y, x) as f64).exp(), (widget.at(15, y, x) as f64).exp());
            let cx = (x as f64 + widget.at(16, y, x) as f64) * CELL4;
            let cy = (y as f64 + widget.at(17, y, x) as f64) * CELL4;
            let rect = [cx - bw / 2.0, cy - bh / 2.0, cx + bw / 2.0, cy + bh / 2.0].map(|v| v as f32);
            Widget { kind: c, score, rect, rect_window: rect }
        })
        .collect()
}

/// 手順 7: 隔絶の面（sigmoid(misc[1]) > 0.5）の連結成分の外接矩形。
fn decode_isolated(misc: &Planes) -> Vec<[f32; 4]> {
    let (h, w) = (misc.h, misc.w);
    let mask: Vec<bool> = (0..h * w).map(|i| sigmoid(misc.data[h * w + i]) > ISOLATED_THRESHOLD).collect();
    components(&mask, h, w)
        .into_iter()
        .map(|cells| {
            let x0 = cells.iter().map(|c| c.1).min().unwrap_or(0) as f64;
            let x1 = cells.iter().map(|c| c.1).max().unwrap_or(0) as f64 + 1.0;
            let y0 = cells.iter().map(|c| c.0).min().unwrap_or(0) as f64;
            let y1 = cells.iter().map(|c| c.0).max().unwrap_or(0) as f64 + 1.0;
            [x0 * CELL8, y0 * CELL8, x1 * CELL8, y1 * CELL8].map(|v| v as f32)
        })
        .collect()
}

/// 1 タイルの生の出力を復号する。
pub fn decode(raw: &Raw, meta: &Meta) -> Decoded {
    let lines = decode_lines(&raw.text, meta);
    let mut widgets = decode_widgets(&raw.widget);
    let isolated = decode_isolated(&raw.misc);
    if let Some(inside) = meta.inside() {
        widgets.retain(|wd| inside((wd.rect[0] + wd.rect[2]) / 2.0, (wd.rect[1] + wd.rect[3]) / 2.0));
    }
    for wd in &mut widgets {
        let a = meta.to_window([wd.rect[0] as f64, wd.rect[1] as f64]);
        let b = meta.to_window([wd.rect[2] as f64, wd.rect[3] as f64]);
        wd.rect_window = [a[0], a[1], b[0], b[1]];
    }
    Decoded { lines, widgets, isolated }
}

/// 行だけを復号する（手順 1〜5 と窓の px）。本体は今は行だけを使う（部品の頭は、まだ学んでいない幹では
/// 平らな熱を出し、山が 1 タイルに 1 万を超えて、それだけで 8 ms ほどかかる）。
pub fn decode_lines(text: &Planes, meta: &Meta) -> Vec<Line> {
    let mut lines = decode_text(text, &meta.ratios);
    if let Some(inside) = meta.inside() {
        // 手順 5: 中心が余り（右・下）に入った物は捨てる
        lines.retain(|(l, _, _)| {
            let cx = l.quad.iter().map(|p| p[0]).sum::<f32>() / 4.0;
            let cy = l.quad.iter().map(|p| p[1]).sum::<f32>() / 4.0;
            inside(cx, cy)
        });
    }
    lines
        .into_iter()
        .map(|(mut l, b0, b1)| {
            l.quad_window = l.quad.map(|p| meta.to_window([p[0] as f64, p[1] as f64]));
            l.baseline_window = [meta.to_window(b0), meta.to_window(b1)];
            if let Placement::Overview { scale, .. } = meta.placement {
                l.x_height_window = l.x_height / scale;
            }
            l
        })
        .collect()
}

fn dot(p: [f32; 2], v: [f64; 2]) -> f64 {
    p[0] as f64 * v[0] + p[1] as f64 * v[1]
}

/// 手順 8: 隣のタイルの行を 1 本にまとめる（窓の px）。向き・x 高さが近く、同じ行の上にあり、次のどちらか:
/// - 重なり: 向きの方向に、短いほうの長さの半分以上重なる（重ねの所の中にすっぽり入った行は、両方のタイルで見つかる）
/// - つなぎ: どちらもタイルの縁に触れていて、向きの方向の隙間が 1 x 以内（縁で切れた行）
pub fn stitch(a: Vec<Line>, b: &[Line], ratios: &FontRatios) -> Vec<Line> {
    let mut out = a;
    for lb in b {
        let mut joined = false;
        for la in out.iter_mut() {
            if angle_diff_deg(la.angle_deg as f64, lb.angle_deg as f64) > 5.0
                || la.x_height.max(lb.x_height) / la.x_height.min(lb.x_height) > 1.2
            {
                continue;
            }
            let th = (la.angle_deg as f64).to_radians();
            let (u, n) = ([th.cos(), th.sin()], [-th.sin(), th.cos()]);
            let xh = 0.5 * (la.x_height + lb.x_height) as f64;
            let mean_n = |q: &[[f32; 2]]| q.iter().map(|p| dot(*p, n)).sum::<f64>() / q.len() as f64;
            if (mean_n(&la.quad_window) - mean_n(&lb.quad_window)).abs() > 0.5 * xh {
                continue;
            }
            let span = |q: &[[f32; 2]; 4], v: [f64; 2]| {
                q.iter()
                    .fold((f64::INFINITY, f64::NEG_INFINITY), |(lo, hi), p| (lo.min(dot(*p, v)), hi.max(dot(*p, v))))
            };
            let (a0, a1) = span(&la.quad_window, u);
            let (b0, b1) = span(&lb.quad_window, u);
            let dup = a1.min(b1) - a0.max(b0) >= 0.5 * (a1 - a0).min(b1 - b0);
            if !dup && (la.touches == 0 || lb.touches == 0 || (b0 - a1).max(a0 - b1) > xh) {
                continue;
            }
            // 向きの方向の端を広げる（上下は a のまま）
            let (lo, hi) = (a0.min(b0), a1.max(b1));
            let (mut na0, mut na1) = span(&la.quad_window, n);
            let bn = mean_n(&la.baseline_window);
            // 書きの種類は、2 つの升の数を足して決め直す。変わったら、上下を新しい種類の比でベースラインから引き直す
            let counts = [0, 1, 2].map(|k| la.script_counts[k] + lb.script_counts[k]);
            let mut onehot = [0.0; 3];
            onehot[Script::ALL.iter().position(|s| *s == la.script).unwrap_or(0)] = 1.0;
            let script = line_script(counts, onehot);
            if script != la.script {
                let (up, down) = ratios.of(script);
                let xw = la.x_height_window as f64;
                na0 = bn - (1.0 + up) * xw;
                na1 = bn + down * xw;
            }
            let at = |a: f64, b: f64| [(a * u[0] + b * n[0]) as f32, (a * u[1] + b * n[1]) as f32];
            let (ca, cb) = (la.cells, lb.cells);
            la.quad_window = [at(lo, na0), at(hi, na0), at(hi, na1), at(lo, na1)];
            la.baseline_window = [at(lo, bn), at(hi, bn)];
            la.script_counts = counts;
            la.script = script;
            la.touches |= lb.touches;
            // 点数は、芯の升の数で重みを付けた 2 つの平均
            la.score = (la.score * ca as f32 + lb.score * cb as f32) / (ca + cb).max(1) as f32;
            la.cells = ca + cb;
            la.stitched = true;
            joined = true;
            break;
        }
        if !joined {
            out.push(lb.clone());
        }
    }
    out
}

#[cfg(test)]
mod tests;
