//! 操作パネル（Godot、panel/）とのやり取り。どれも kasane のデータの置き場所（[`dir`]）のファイルで、
//! パネルが無くても kasane はそのまま動く。
//!
//! - `settings.json`: パネルが書き、kasane が読む。`{"engine": "deepl"}`（翻訳エンジン）
//! - `command.json`: パネルからの頼みごと。`{"id": 3, "cmd": "refresh"}`（refresh / retranslate / clear_tm /
//!   reload_engine / quit）。id が前と違うときだけ実行する
//! - `status.json`: kasane が 1 秒ごとに書き、パネルが読む（動いているか・エンジン・訳している窓）
//! - `preview.json`: パネルが出している見本の窓。`{"hwnd": 1234, "shown": 出した時刻（ミリ秒）, "pid": パネルのプロセス}`、
//!   hwnd が 0 なら出していない。kasane は、出している間だけその窓に重ねて訳す（ホットキーでは選べない窓のための入り口）。
//!   窓がパネルのプロセス（`kasane-panel`、書いてあれば `pid` も）の物でなければ使わない（main.rs の `follow_preview`）
//!
//! 書くときは一時ファイルに書いてから置き換える（読む側が書きかけを読まないように）。

use std::path::PathBuf;
use std::time::SystemTime;

use serde_json::Value;

/// kasane のデータの置き場所（設定・翻訳メモリ・モデル・llama.cpp・FastFlowLM）。環境変数 KASANE_HOME があればそこ、
/// ポータブル版（exe の隣に `portable.txt`）なら exe の隣の `data`、どちらでもなければ `%USERPROFILE%\.kasane`。
/// `%LOCALAPPDATA%` は使わない: Claude アプリ（MSIX）から起動されると
/// アプリ専用の場所に振り替えられ、ほかから起動した kasane からは見えなくなる（2026-10-04 に実際に起きた）。
pub fn dir() -> PathBuf {
    if let Ok(h) = std::env::var("KASANE_HOME") {
        return PathBuf::from(h);
    }
    if let Some(data) = portable_data() {
        return data;
    }
    PathBuf::from(std::env::var("USERPROFILE").unwrap_or_default()).join(".kasane")
}

/// kasane.exe の置き場所（配った形では、同梱のモデル・ONNX Runtime・操作パネルがその隣にある）。
pub fn exe_dir() -> Option<PathBuf> {
    std::env::current_exe().ok()?.parent().map(PathBuf::from)
}

/// ポータブル版のデータの置き場所: exe の隣に `portable.txt` があれば `<exe の置き場所>\data`。
pub fn portable_data() -> Option<PathBuf> {
    let dir = exe_dir()?;
    dir.join("portable.txt").is_file().then(|| dir.join("data"))
}

/// 同梱の物（`k2`・`ort`・`models` など）: exe の隣にあればそのパス。開発の組み立て（target の下）には無いので、
/// データの置き場所の物を使う。
pub fn bundled(name: &str) -> Option<PathBuf> {
    let path = exe_dir()?.join(name);
    path.exists().then_some(path)
}

fn path(name: &str) -> PathBuf {
    dir().join(name)
}

pub fn read(name: &str) -> Option<Value> {
    let text = std::fs::read_to_string(path(name)).ok()?;
    serde_json::from_str(&text).ok()
}

/// 一時ファイルに書いてから置き換える。
pub fn write(name: &str, v: &Value) {
    let _ = std::fs::create_dir_all(dir());
    let tmp = path(&format!("{name}.tmp"));
    if std::fs::write(&tmp, v.to_string()).is_ok() {
        let _ = std::fs::rename(&tmp, path(name));
    }
}

/// 設定ファイルの更新時刻（変わったかを見る）。
pub fn settings_mtime() -> Option<SystemTime> {
    std::fs::metadata(path("settings.json")).and_then(|m| m.modified()).ok()
}

/// 設定のエンジン（無ければ None）。
pub fn engine() -> Option<String> {
    read("settings.json")?["engine"].as_str().map(str::to_string)
}

/// パネルからの頼みごと（id, 中身）。
pub fn command() -> Option<(u64, String)> {
    let v = read("command.json")?;
    Some((v["id"].as_u64()?, v["cmd"].as_str()?.to_string()))
}

/// パネルが出している見本の窓。
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct Preview {
    pub hwnd: isize,
    /// 出した番号（出すたびに変わる）
    pub shown: u64,
    /// 窓を出したパネルのプロセス（前のパネルは書いていない）
    pub pid: Option<u32>,
}

/// パネルが出している見本の窓。出していなければ None。
pub fn preview() -> Option<Preview> {
    preview_from(&read("preview.json")?)
}

fn preview_from(v: &Value) -> Option<Preview> {
    let hwnd = v["hwnd"].as_i64()?;
    let pid = v["pid"].as_u64().and_then(|p| u32::try_from(p).ok()).filter(|p| *p != 0);
    (hwnd != 0).then(|| Preview { hwnd: hwnd as isize, shown: v["shown"].as_u64().unwrap_or(0), pid })
}

/// 見本の窓として信じてよいか: 窓の持ち主がパネルのプロセス（`kasane-panel`）で、kasane 自身ではなく、パネルが
/// pid を書いていればそれと同じ。HWND は使い回されるので、番号だけでは別のアプリの窓を指していることがある
/// （パネルが落ちて preview.json が残った後など）。
pub fn preview_owner_ok(owner_pid: u32, owner_exe: &str, own_pid: u32, claimed_pid: Option<u32>) -> bool {
    let exe = owner_exe.to_ascii_lowercase();
    let stem = exe.strip_suffix(".exe").unwrap_or(&exe);
    owner_pid != 0 && owner_pid != own_pid && stem == "kasane-panel" && claimed_pid.is_none_or(|p| p == owner_pid)
}

/// いまの時刻（UNIX 秒）。
pub fn now() -> u64 {
    SystemTime::now().duration_since(SystemTime::UNIX_EPOCH).map(|d| d.as_secs()).unwrap_or(0)
}

// ---- 表示の設定（settings.json の engine 以外。kasane の中ではここから読む） ----

/// 訳の見せ方。Ctrl+Alt+M で、設定で選んだものを順に切り替える。
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Mode {
    /// 訳を重ねる。マウスを乗せると原文
    Replace,
    /// 訳を重ねる。マウスを乗せても変えない
    Always,
    /// 原文のまま。マウスを乗せると訳
    Hover,
    /// 訳を隠す（原文だけ）
    Off,
}

impl Mode {
    pub const ALL: [Mode; 4] = [Mode::Replace, Mode::Always, Mode::Hover, Mode::Off];

    pub fn name(self) -> &'static str {
        match self {
            Mode::Replace => "replace",
            Mode::Always => "always",
            Mode::Hover => "hover",
            Mode::Off => "off",
        }
    }

    pub fn parse(s: &str) -> Option<Mode> {
        Mode::ALL.into_iter().find(|m| m.name() == s)
    }

    /// 画面に出すときの説明。
    pub fn label(self) -> &'static str {
        match self {
            Mode::Replace => "訳を重ねる（マウスを乗せると原文）",
            Mode::Always => "訳を重ねる（いつも訳）",
            Mode::Hover => "マウスを乗せたときだけ訳",
            Mode::Off => "訳を隠す",
        }
    }
}

/// 枠に入らない訳の扱い。縮める・右へ伸ばす・下へ行を増やすを 1 回の探索で同時に考え、いちばん自然な
/// 組み合わせで描く（「少し縮めて、少し伸ばして、1 行増やす」もあり得る）。どれでも入らないときだけ最後の手。
/// 伸ばすのは、隣の文字に届かない所まで。
#[derive(Clone, Copy, Debug, PartialEq)]
pub struct Fit {
    /// 縮めてよい（標準で入）。切ると設定の大きさのまま
    pub shrink: bool,
    /// 縮めてよい下限（元の文字に対する倍率）
    pub min_scale: f32,
    /// 右の空いている所へ伸ばしてよい
    pub extend: bool,
    /// 下の空いている所へ行を増やしてよい
    pub wrap: bool,
    /// どれでも入らないときの最後の手
    pub fallback: Fallback,
    /// 手ごとの優先度（settings.json の `priority_shrink` / `priority_wrap` / `priority_widen` / `priority_shift` /
    /// `priority_overflow`。−2〜+2、0 が標準。上げるほど先に使う）
    pub priority: Priority,
}

/// 割り付けの手ごとの優先度（−2〜+2。0 が標準、+1 でその手の費用が半分、−1 で 2 倍）。
#[derive(Clone, Copy, Debug, Default, PartialEq)]
pub struct Priority {
    /// 縮める
    pub shrink: f32,
    /// 改行する（行を増やす・下へ伸ばす）
    pub wrap: f32,
    /// 横に広げる（空いている所まで）
    pub widen: f32,
    /// 元の位置からずらす（枠の中へ寄せる）
    pub shift: f32,
    /// 枠の外へはみ出す（「その場に表示」のときだけ）
    pub overflow: f32,
}

impl Priority {
    const KEYS: [&'static str; 5] =
        ["priority_shrink", "priority_wrap", "priority_widen", "priority_shift", "priority_overflow"];

    fn from_settings(v: &Value) -> Priority {
        let get = |k: &str| v[k].as_f64().map_or(0.0, |x| (x as f32).clamp(-2.0, 2.0));
        let [shrink, wrap, widen, shift, overflow] = Self::KEYS.map(get);
        Priority { shrink, wrap, widen, shift, overflow }
    }
}

impl Fit {
    /// 優先度を、割り付けの費用に掛ける重みに（2^(−優先度)）。
    pub fn weights(&self) -> crate::look::typeset::Weights {
        let w = |p: f32| 2f32.powf(-p);
        let p = self.priority;
        crate::look::typeset::Weights {
            shrink: w(p.shrink),
            wrap: w(p.wrap),
            widen: w(p.widen),
            shift: w(p.shift),
            overflow: w(p.overflow),
        }
    }
}

/// どの手でも入らないときの最後の手（settings.json の `fallback`）。
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Fallback {
    /// 通常の扱い: 縮小・改行・空き領域への配置換えを使って訳を見せる
    Normal,
    /// 吹き出しで見せる（英語に印を付け、マウスを乗せると和訳）
    Note,
    /// 英語のまま
    English,
    /// その場に描く: いちばん小さく（元の 0.4 倍まで）詰めて、はみ出してでも描く
    Here,
}

impl Default for Fit {
    fn default() -> Self {
        Self {
            shrink: true,
            min_scale: 0.7,
            extend: true,
            wrap: true,
            fallback: Fallback::Normal,
            priority: Priority::default(),
        }
    }
}

/// 訳の地の形（settings.json の `shape`。architecture-next §17.2）。
pub use crate::look::ground::Shape;

/// 描き方の基本（settings.json の `style`）。吹き出しが嫌な人も、吹き出しを基本にしたい人もいる。
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Style {
    /// 元の文字を消して、その場に重ねる（標準）
    InPlace,
    /// 元の英語は残し、印にマウスを乗せると和訳の吹き出し
    Note,
}

/// W1 の見立てで訳を隠すのをやめる決め方（settings.json の `w1_veto`）。
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum W1Veto {
    /// 使わない（字が変わって見えたら、今までどおり隠す）
    Off,
    /// 箱の升の面積の半分以上が「変わっていない・背景だけ」なら隠さない
    Major,
    /// 箱の升が全部「変わっていない・背景だけ」のときだけ隠さない
    All,
}

/// 字が動いたときの付いていき方（settings.json の `motion`。architecture-next §17.3）。
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Motion {
    /// 次の位置まで、なめらかにつなぐ（標準）
    Smooth,
    /// 先読み: 撮った時刻どうしで速さを測り、撮ってから画面に出るまでの分だけ先に置いて、次の絵が届くはずの頃まで
    /// その速さで進む。止まったと分かればすぐ戻す（遅れがいちばん少ない。急に止まると少し行き過ぎる）
    Predict,
    /// 先読み・やわらか: 画面に出るまでの分だけ先に置き、それ以上は進まない（先読みは少なめ・2 回の合成でつなぐ。
    /// 行き過ぎにくく、がくつきにくい。少し遅れる）
    PredictSoft,
    /// 先読み・流れるように: 先読みと同じ見立てで、位置だけでなく速さもつないで乗り換える（新しい位置が届くたびに
    /// 向きを急に変えない。止まるときも、速さを落としながら実際の位置へ寄る）。がくつきがいちばん少ない
    Flow,
    /// すぐ次の位置へ跳ぶ（前の作り）
    Jump,
    /// 先読みへ跳ぶ（試作 2026-12-22）: 先読みの位置へその場で跳び、行き過ぎた分と 1〜2 px のずれだけを滑らかに溶かす。
    /// 遅れは跳ぶのと同じに少なく、行き過ぎを跳んで戻すちらつきが無い
    Leap,
}

impl Motion {
    pub const ALL: [Motion; 6] = [
        Motion::Smooth,
        Motion::Predict,
        Motion::PredictSoft,
        Motion::Flow,
        Motion::Jump,
        Motion::Leap,
    ];

    /// settings.json の名前。
    pub fn name(self) -> &'static str {
        match self {
            Motion::Smooth => "smooth",
            Motion::Predict => "predict",
            Motion::PredictSoft => "predict_soft",
            Motion::Flow => "flow",
            Motion::Jump => "jump",
            Motion::Leap => "leap",
        }
    }

    pub fn from_name(s: &str) -> Option<Motion> {
        // 前の作りの先読み（`predict_old`）は 2026-12-31 に外した。選んでいた設定は、今の先読みとして読む
        let s = if s == "predict_old" { "predict" } else { s };
        Motion::ALL.into_iter().find(|m| m.name() == s)
    }

    /// 撮った時刻で先読みする（止まったと分かったら戻す）か。
    pub fn by_capture_time(self) -> bool {
        matches!(self, Motion::Predict | Motion::PredictSoft | Motion::Flow | Motion::Leap)
    }
}

/// 確かでない数を含む文の扱い（settings.json の `numbers`）。
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub enum Numbers {
    /// 数だけの行だけを外し、語の入った文は数も含めて丸ごと訳す（標準。2026-11-27 から）
    #[default]
    Whole,
    /// 確かでない数の語を外して残りの語を訳し、数は元の画素のまま見せる（前の作り。設計 wave3 §2）
    Split,
}

/// 訳し直しても数が原文と合わない訳の扱い（settings.json の `changed_numbers`。`jastyle::numbers_kept`）。
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub enum ChangedNumbers {
    /// 訳を出す（標準。2026-12-26 から）。最初の訳と訳し直しのうち、数の合い方が良い方
    #[default]
    Show,
    /// 訳を出さず、原文のまま残す（前の作り）
    Source,
}

/// 訳文の縁取り（settings.json の `outline`。見立てと決まりは look/outline.rs）。
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub enum Outline {
    /// 元の字に縁取りがあると見たときだけ付ける。ただし、縁が字と見分けにくい色のとき、地が平らで縁が無くても
    /// 読める色のときは付けない（標準）
    #[default]
    Auto,
    /// 付けない（単色の字だけ）
    None,
    /// 元に縁が無くても、字と逆の明るさの細い縁を付ける（模様のある地や、字と地の明るさが近い所で読みやすい）
    Always,
}

impl Outline {
    pub fn name(self) -> &'static str {
        match self {
            Outline::Auto => "auto",
            Outline::None => "none",
            Outline::Always => "always",
        }
    }

    pub fn from_name(s: &str) -> Option<Outline> {
        [Outline::Auto, Outline::None, Outline::Always].into_iter().find(|m| m.name() == s)
    }
}

impl Fit {
    /// settings.json の値から。前の設定（1 つだけ選ぶ `fit`、さらに前の吹き出しのオン・オフ `notes`）も読み替える:
    /// shrink → 下限 0.5 / english・notes=false → 英語のまま / note・wrap・extend → 標準（全部入）。
    /// 新しい項目（shrink / min_scale / extend / wrap / fallback）があればそちらが優先。
    fn from_settings(v: &Value) -> Fit {
        let mut f = Fit::default();
        match v["fit"].as_str() {
            Some("shrink") => f.min_scale = 0.5,
            Some("english") => f.fallback = Fallback::English,
            None if v["notes"].as_bool() == Some(false) => f.fallback = Fallback::English,
            _ => {}
        }
        if let Some(b) = v["shrink"].as_bool() {
            f.shrink = b;
        }
        if let Some(s) = v["min_scale"].as_f64() {
            f.min_scale = (s as f32).clamp(0.4, 1.0);
        }
        if let Some(b) = v["extend"].as_bool() {
            f.extend = b;
        }
        if let Some(b) = v["wrap"].as_bool() {
            f.wrap = b;
        }
        match v["fallback"].as_str() {
            Some("normal") => f.fallback = Fallback::Normal,
            Some("english") => f.fallback = Fallback::English,
            Some("note") => f.fallback = Fallback::Note,
            Some("here") => f.fallback = Fallback::Here,
            _ => {}
        }
        f.priority = Priority::from_settings(v);
        f
    }
}

/// 札の設定（`shape = "slip"` のとき。`slip_tone` = auto / dark / light、`slip_opacity` = 0.2〜0.95）。
fn slip_from(v: &Value) -> crate::look::ground::Slip {
    use crate::look::ground::{Slip, SlipTone};
    let d = Slip::default();
    Slip {
        tone: v["slip_tone"].as_str().and_then(SlipTone::from_name).unwrap_or(d.tone),
        opacity: v["slip_opacity"]
            .as_f64()
            .filter(|o| o.is_finite())
            .map(|o| (o.clamp(0.2, 0.95) * 100.0).round() as u8)
            .unwrap_or(d.opacity),
    }
}

/// 翻訳待ちの印の形（設定 `pending_style`）。
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum PendingStyle {
    /// 文の下の細い線（いままでどおり）
    Bar,
    /// 文に重ねる、角の丸い薄い矩形（look/veil.rs）
    Veil,
    /// 文に重ねる、文字の幅ぴったりの角のある薄い札（縁なし。look/veil.rs）
    Slip,
}

impl PendingStyle {
    pub fn from_name(s: &str) -> Option<PendingStyle> {
        match s {
            "bar" => Some(PendingStyle::Bar),
            "veil" => Some(PendingStyle::Veil),
            "slip" => Some(PendingStyle::Slip),
            _ => None,
        }
    }
}

#[derive(Clone, Debug, PartialEq)]
pub struct Options {
    pub mode: Mode,
    /// Ctrl+Alt+M で順に使う見せ方
    pub modes: Vec<Mode>,
    /// 入らない訳の扱い
    pub fit: Fit,
    /// 描き方の基本・地の形・字が動いたときの付いていき方
    pub style: Style,
    pub shape: Shape,
    pub motion: Motion,
    /// 翻訳を待っている文に印を出す
    pub pending: bool,
    /// 待ちの印の形（下線か、文に重ねる薄い矩形か）
    pub pending_style: PendingStyle,
    /// 薄い矩形の色（黒寄り・白寄り・Windows に従う・その逆・地になじむ）
    pub pending_tone: crate::look::veil::ToneSetting,
    /// 薄い矩形の色を地の明るさで選ぶ（中くらいの明るさは `pending_tone`）
    pub pending_tone_auto: bool,
    /// 訳の文字の大きさ（元の文字に対する比率。1.0 が標準）
    pub scale: f32,
    /// 和文の em を小さくして、英字と見かけの高さを近づける（明示的に選んだときだけ）。
    pub match_original_size: bool,
    /// 確認できた原文中の強調色を、対応する訳文の語に反映する。
    pub inline_color: bool,
    /// 録画・スクリーンショット・画面共有に訳を写す（標準は写さない: 元の画面だけが写る）
    pub capture: bool,
    /// 文書の見えている所のすぐ下の段落を、スクロールする前に訳しておく（UIA で読める文書だけ。翻訳の量が増える）
    pub prefetch: bool,
    /// 訳を片付けるとき、短くフェードする（切ればすぐ消す）
    pub fade_out: bool,
    /// カーソルが翻訳対象の上にあれば、前面の窓が変わっても右ダブルクリックで訳をやり直す（標準は切）。
    pub right_click_without_focus: bool,
    /// なぞった所だけ訳す（試作。rub.rs）: 訳していない窓の字の上を左右に 2 往復ほどなぞると、その段落だけを訳す
    pub rub: bool,
    /// 自作の検出器 K2（NPU）で、窓全体の OCR が読み落とした英語の行を見つけて読み直す（M8。NPU が無ければ何もしない）
    pub k2: bool,
    /// UI Automation で窓の文字を読む（切ると OCR だけで読む）。標準（None: 書いていない）は切: 誤った文字や位置を
    /// 返すアプリが多く、読み取りの待ち時間も増えるので、使うときだけ入れる。ただし書いていなければ、窓の取り込みか OCR が
    /// 使えない窓では UIA で読む（何も読めなくならないように。pipeline.rs の `read_plan`）。`false` と書けば読まない
    pub uia: Option<bool>,
    /// 入力欄とパスワード欄を守る（標準は入）: UIA の軽い問い合わせで場所だけを知り、OCR の前に塗り、読んだ文からも外し、
    /// 学習の組の絵でも塗る。文字を読む `uia` とは別（pipeline/inputs.rs。docs/protect-inputs.md）
    pub protect_inputs: bool,
    /// 小さな動きも追う: 字が変わって見えた訳ごとに、縦横 ±4 px の中で、描いたときの画素といちばん合う所（動いていない
    /// 所も含む）を選んで、そこへずらす（端数の位置で揺れるメニュー・ゲームの字を、隠さずに 1 px 単位で追う）。標準は入
    pub fine_motion: bool,
    /// 手前の物を見分ける: 字の一部が手前の物（人影・ツールチップ・固定の見出しの帯など）に隠れたら、訳のその所だけを
    /// 切り抜いて出し続け、全部隠れたら隠すが覚えておき、どいたら読み直さずに戻す（pipeline/occlusion.rs）。標準は入
    pub occlusion: bool,
    /// W1（見る係）を本物の画面で学び直す材料を、端末の中に貯める（w1data.rs。標準は切）
    pub w1_collect: bool,
    /// 杭を影で動かし、判定と「その後」を記録に残す（stake_shadow.rs。標準は切。ふるまいは変えない。文と画面の絵は残さない。
    /// チャットのアプリ・`learn_exclude` のアプリ・プライベートの間は動かさない）
    pub stake_shadow: bool,
    /// 杭の段2。原文の形が同じ場所に残った訳を保つ（標準は切）。
    pub stake_keep: bool,
    /// 行頭にかかる物・飾り・数字と紛れる I を、取り込んだ画素で確かめて読む（標準は切。pipeline/reading.rs と
    /// pipeline/edit/leading.rs の両方。片方だけでは字の欠けか行の一時的な消えが残る）
    pub clean_reading: bool,
    /// OCR と R1 の読みが違う所で、R1 の logits と辞書などからよい方を選ぶ（判定器。k2/choose.rs。標準は切）
    pub choose_reading: bool,
    /// 動いている間も読んで訳す（標準は切）。切: 画面が動いている間は OCR を 1.5 秒おきに控え、動いている所で新しく
    /// 読めた文は止まってから描く。入: 動いている間も 0.6 秒（か OCR の時間の 3 倍）おきに読み、止まるのを待たずに描く
    /// （読んだあとに訳の位置がずれて読んだ位置が古いときだけ待つ）
    pub read_while_moving: bool,
    /// 表示時刻を OCR の領域ごとに決める。読み取りの頻度は別の設定。
    pub auto_display_timing: bool,
    /// 翻訳器に文脈を添える（窓の題名・アプリ・画面のほかの文、訳し済みの文。標準は入）。切ると訳す文だけを送る
    pub context: bool,
    /// 見せ方が「常に重ねる」のとき、訳にマウスを乗せて `peek_after_ms` 待つと、地を薄くして原文をうっすら見せる
    /// （標準は切）
    pub peek: bool,
    pub peek_after_ms: u64,
    /// W1（見る係）の見立てで、訳を隠すのをやめるか（`w1_veto`: off / major / all。標準は all）。字が変わって見えた訳でも、
    /// W1 が箱の升を「変わっていない・背景だけ」と見たら、隠さずに待ち（`HOLD_FOR`）、読み直しで確かめる。
    /// all = 箱の升が全部そう見えたときだけ（見落としが少ない）、major = 面積の半分以上
    pub w1_veto: W1Veto,
    /// ホットキーで窓を選ぶとき、カーソルの下にあっても飛ばして、その下の窓を選ぶプロセス（`pick_skip`、小文字）。
    /// kasane 自身・クリックが透ける窓・最前面の重ね窓（ほかのアプリのオーバーレイ）は、書かなくても飛ばす
    pub pick_skip: Vec<String>,
    /// 和文の書体（`font`）: 空か "auto" なら元の字から選ぶ（look/typeset.rs の `map_family`）。書体の名前
    /// （"Yu Mincho"・"BIZ UDPGothic" など、この PC に入っている物）なら、どの訳もその書体で描く
    pub font: String,
    /// 訳文の縁取り（`outline`: auto / none / always。標準は auto）
    pub outline: Outline,
    /// 確かでない数を含む文の扱い（`numbers`: whole / split。標準は whole）
    pub numbers: Numbers,
    /// 訳し直しても数が原文と合わない訳の扱い（`changed_numbers`: show / source。標準は show）
    pub changed_numbers: ChangedNumbers,
    /// 開発用: K2 の形状を使って単行の傾斜描画を試す。
    pub tilted_text: bool,
    /// 固定された原文の背後で動く背景を、前の取り込みに見えていた画素から復元する。
    pub temporal_ground: bool,
    /// OCR の消去範囲を文字の近くに限る。地の形（shape）とは独立した試験設定。
    pub tight_erase: bool,
    /// 開発用の審判（judge.rs）: 訳を重ねた画面を K2 で見て、おかしそうな画面を残す（標準は切ってある。`capture` も要る）
    pub judge: bool,
    /// 全力（lag.rs）: ほかのプロセスを気にせず、見張り・読み直しの間隔を詰め、取り込みは毎フレーム、タイマー 1 ms・
    /// 優先度「高」（標準は切ってある）
    pub all_out: bool,
    /// 低遅延（lag.rs。標準は切）: 全力のうえに、文字が出てから訳を出すまでの遅れを縮めるために、さらに力を使う
    /// （早めに読む間を倍にしていかない・OCR を続けて回す・翻訳器の返事を待つ間に CPU の小さな翻訳で下訳を出す）。
    /// 入りなら全力も入る。訳の質は落とさない（下訳は確定の訳で差し替わる）
    pub low_latency: bool,
    /// 学習の組を貯める（learn.rs。標準は切ってある）
    pub learn: Learn,
    /// プライベート（`private`。一時的な入り切り。標準は切）: 入りの間は、端末に何も書き残さない。学習の組・W1 の材料・
    /// 審判の保存・訳の記録（tm.jsonl）・動きの記録（trace.jsonl）を、それぞれの設定が入りでも書かない。選んだ窓の四隅の
    /// 括弧を濃い紺で出したままにして、入りだと分かるようにする。切れば元どおり書く
    pub private: bool,
    /// 上に開いた窓も訳す（`follow`。標準は切）: 訳している窓の手前に、同じアプリの窓（選ぶたびに開く窓・ツールチップ・
    /// メニュー）が開いたら、その窓にも自動で重ね、閉じたら外す（main.rs の `follow_popups`）
    pub follow: bool,
    /// 読む言語（`source_lang`: en / ko / zh-Hans / zh-Hant / de / fr / es / it / pt / ru / auto。標準は en。`en+ko+zh-Hans` のように
    /// サブの言語も足せる。試験的。lang.rs・mixed.rs）。OCR の言語と、翻訳器に
    /// 渡す元の言語。英語のほかは K2・R1 を使わず OCR だけで読む
    pub source_lang: crate::lang::SourceLang,
    /// 読み上げソフト（ナレーター・NVDA）に重ねの窓の字を UIA で出す（`screen_reader*`。標準は切。プライベートの間・
    /// チャットのアプリでは入りでも出さない: screen_reader.rs）
    pub screen_reader: crate::screen_reader::Options,
}

/// 学習の組（窓の絵と読み取りの答え）を、端末の中に貯めるか（M3.5）。
#[derive(Clone, Debug, PartialEq)]
pub struct Learn {
    /// 貯める（settings.json の `learn`。標準は切ってある）
    pub on: bool,
    /// 貯める量の上限（MB。超えたら古い物から消す。`learn_cap_mb`、標準 2048）
    pub cap_mb: u64,
    /// 貯めないアプリ（プロセス名、小文字。`learn_exclude`）
    pub exclude: Vec<String>,
    /// チャットのアプリ（Discord など）も貯める（`learn_chat`。標準は貯めない）
    pub chat: bool,
}

impl Default for Learn {
    fn default() -> Self {
        Self { on: false, cap_mb: 2048, exclude: Vec::new(), chat: false }
    }
}

impl Learn {
    fn from_settings(v: &Value) -> Learn {
        let d = Learn::default();
        Learn {
            on: v["learn"].as_bool().unwrap_or(d.on),
            cap_mb: v["learn_cap_mb"].as_u64().unwrap_or(d.cap_mb).max(64),
            exclude: process_list(&v["learn_exclude"]),
            chat: v["learn_chat"].as_bool().unwrap_or(d.chat),
        }
    }

    /// このアプリ（プロセス名、小文字）は貯めないか。
    pub fn excludes(&self, app: &str) -> bool {
        matches_process(&self.exclude, app) || (!self.chat && crate::pipeline::kind_of(app) == "chat")
    }
}

fn process_list(value: &Value) -> Vec<String> {
    value
        .as_array()
        .into_iter()
        .flatten()
        .filter_map(Value::as_str)
        .filter_map(|text| {
            let name = text.trim().trim_matches('"').trim().rsplit(['/', '\\']).next()?;
            (!name.is_empty()).then(|| name.to_lowercase())
        })
        .collect()
}

/// 実際のファイル名に加え、末尾の .exe だけを省いた指定も受け付ける。両方とも小文字。
pub fn matches_process(list: &[String], app: &str) -> bool {
    let stem = app.strip_suffix(".exe");
    list.iter().any(|name| name == app || (!name.ends_with(".exe") && Some(name.as_str()) == stem))
}

/// 今日の日付（UTC、`YYYY-MM-DD`。学習の組のフォルダの名前）。
pub fn today() -> String {
    let days = (now() / 86_400) as i64;
    // 1970-01-01 からの日数 → 暦（Howard Hinnant の civil_from_days）
    let z = days + 719_468;
    let era = z.div_euclid(146_097);
    let doe = z - era * 146_097;
    let yoe = (doe - doe / 1460 + doe / 36_524 - doe / 146_096) / 365;
    let doy = doe - (365 * yoe + yoe / 4 - yoe / 100);
    let mp = (5 * doy + 2) / 153;
    let d = doy - (153 * mp + 2) / 5 + 1;
    let m = if mp < 10 { mp + 3 } else { mp - 9 };
    let y = yoe + era * 400 + (m <= 2) as i64;
    format!("{y:04}-{m:02}-{d:02}")
}

impl Default for Options {
    fn default() -> Self {
        Self {
            mode: Mode::Always,
            modes: vec![Mode::Always, Mode::Off],
            fit: Fit::default(),
            style: Style::InPlace,
            shape: Shape::Rect,
            motion: Motion::Leap,
            pending: true,
            pending_style: PendingStyle::Veil,
            pending_tone: crate::look::veil::ToneSetting::System,
            pending_tone_auto: false,
            scale: 1.0,
            match_original_size: false,
            inline_color: false,
            capture: false,
            prefetch: true,
            k2: true,
            uia: None,
            protect_inputs: true,
            fine_motion: true,
            occlusion: true,
            w1_collect: false,
            stake_shadow: false,
            stake_keep: false,
            clean_reading: false,
            choose_reading: false,
            read_while_moving: false,
            auto_display_timing: false,
            context: true,
            peek: false,
            peek_after_ms: 600,
            w1_veto: W1Veto::All,
            pick_skip: Vec::new(),
            font: String::new(),
            outline: Outline::Auto,
            numbers: Numbers::Whole,
            changed_numbers: ChangedNumbers::Show,
            tilted_text: false,
            temporal_ground: false,
            tight_erase: false,
            judge: false,
            all_out: false,
            low_latency: false,
            fade_out: true,
            right_click_without_focus: false,
            rub: false,
            learn: Learn::default(),
            private: false,
            follow: false,
            source_lang: crate::lang::SourceLang::default(),
            screen_reader: crate::screen_reader::Options::default(),
        }
    }
}

/// プライベートが入りか（書き残す所が読む。設定を読むたびに合わせる）
static PRIVATE: std::sync::atomic::AtomicBool = std::sync::atomic::AtomicBool::new(false);

/// プライベートが入りか（入りなら、端末に何も書き残さない）
pub fn private() -> bool {
    PRIVATE.load(std::sync::atomic::Ordering::Relaxed)
}

static OPTIONS: std::sync::LazyLock<std::sync::RwLock<Options>> =
    std::sync::LazyLock::new(|| std::sync::RwLock::new(Options::default()));

/// いまの表示の設定。
pub fn options() -> Options {
    OPTIONS.read().map(|o| o.clone()).unwrap_or_default()
}

/// いまの見せ方（オーバーレイがマウスの動きのたびに読む）。
pub fn mode() -> Mode {
    OPTIONS.read().map(|o| o.mode).unwrap_or(Mode::Always)
}

pub fn temporal_ground() -> bool {
    OPTIONS.read().is_ok_and(|o| o.temporal_ground)
}

pub fn stake_keep() -> bool {
    OPTIONS.read().is_ok_and(|o| o.stake_keep)
}

/// 設定 `clean_reading`。測定用に、環境変数 `name` が 1 か 0 なら、その処理だけをそちらに合わせる。
pub fn clean_reading(env: &std::sync::OnceLock<Option<bool>>, name: &str) -> bool {
    let forced = *env.get_or_init(|| match std::env::var(name).as_deref() {
        Ok("1") => Some(true),
        Ok("0") => Some(false),
        _ => None,
    });
    forced.unwrap_or_else(|| OPTIONS.read().is_ok_and(|o| o.clean_reading))
}

/// 設定 `choose_reading`。
pub fn choose_reading() -> bool {
    OPTIONS.read().is_ok_and(|o| o.choose_reading)
}

/// 設定 `uia`（書いていなければ None）。設定全体を写さずに読む。
pub fn uia() -> Option<bool> {
    OPTIONS.read().ok().and_then(|o| o.uia)
}

/// 切のときは設定の複製も前面の問い合わせも要らない。
pub fn reader_options() -> Option<crate::screen_reader::Options> {
    let o = OPTIONS.read().ok()?;
    o.screen_reader.on.then(|| o.screen_reader.clone())
}

/// 設定 `protect_inputs`。
pub fn protect_inputs() -> bool {
    OPTIONS.read().map_or(true, |o| o.protect_inputs)
}

pub fn rub() -> bool {
    OPTIONS.read().is_ok_and(|o| o.rub)
}

pub fn right_click_without_focus() -> bool {
    OPTIONS.read().is_ok_and(|o| o.right_click_without_focus)
}

pub fn inline_color() -> bool {
    OPTIONS.read().is_ok_and(|o| o.inline_color)
}

pub fn set_options(o: Options) {
    PRIVATE.store(o.private, std::sync::atomic::Ordering::Relaxed);
    if let Ok(mut cur) = OPTIONS.write() {
        *cur = o;
    }
}

/// settings.json から読む（無い項目は標準のまま）。
pub fn load_options() -> Options {
    options_from(read("settings.json").as_ref())
}

/// 設定の値（settings.json の中身）から読む（無い項目は標準のまま。None なら全部標準）。`kasane render --settings`
/// もこれで読む。
pub fn options_from(v: Option<&Value>) -> Options {
    let mut d = Options::default();
    d.tilted_text = std::env::var("KASANE_TILTED_TEXT").as_deref() == Ok("rotate");
    let Some(v) = v else { return d };
    let modes: Vec<Mode> = v["modes"]
        .as_array()
        .map(|a| a.iter().filter_map(|m| m.as_str().and_then(Mode::parse)).collect())
        .filter(|m: &Vec<Mode>| !m.is_empty())
        .unwrap_or(d.modes);
    Options {
        mode: v["mode"].as_str().and_then(Mode::parse).unwrap_or(d.mode),
        modes,
        fit: Fit::from_settings(&v),
        style: match v["style"].as_str() {
            Some("note") => Style::Note,
            _ => d.style,
        },
        shape: match v["shape"].as_str() {
            Some("soft") => Shape::Soft,
            Some("rect") => Shape::Rect,
            Some("brush") => Shape::Brush,
            Some("slip") => Shape::Slip(slip_from(&v)),
            _ => d.shape,
        },
        motion: v["motion"].as_str().and_then(Motion::from_name).unwrap_or(d.motion),
        pending: v["pending"].as_bool().unwrap_or(d.pending),
        pending_style: v["pending_style"].as_str().and_then(PendingStyle::from_name).unwrap_or(d.pending_style),
        pending_tone: v["pending_tone"].as_str().and_then(crate::look::veil::ToneSetting::from_name).unwrap_or(d.pending_tone),
        pending_tone_auto: v["pending_tone_auto"].as_bool().unwrap_or(d.pending_tone_auto),
        scale: v["scale"].as_f64().map(|s| (s as f32).clamp(0.6, 1.5)).unwrap_or(d.scale),
        match_original_size: v["match_original_size"].as_bool().unwrap_or(d.match_original_size),
        capture: v["capture"].as_bool().unwrap_or(d.capture),
        prefetch: v["prefetch"].as_bool().unwrap_or(d.prefetch),
        fade_out: v["fade_out"].as_bool().unwrap_or(d.fade_out),
        rub: v["rub"].as_bool().unwrap_or(d.rub),
        right_click_without_focus: v["right_click_without_focus"].as_bool().unwrap_or(d.right_click_without_focus),
        inline_color: v["inline_color"].as_bool().unwrap_or(d.inline_color),
        k2: v["k2"].as_bool().unwrap_or(d.k2),
        uia: v["uia"].as_bool().or(d.uia),
        protect_inputs: v["protect_inputs"].as_bool().unwrap_or(d.protect_inputs),
        fine_motion: v["fine_motion"].as_bool().unwrap_or(d.fine_motion),
        occlusion: v["occlusion"].as_bool().unwrap_or(d.occlusion),
        w1_collect: v["w1_collect"].as_bool().unwrap_or(d.w1_collect),
        stake_shadow: v["stake_shadow"].as_bool().unwrap_or(d.stake_shadow),
        stake_keep: v["stake_keep"].as_bool().unwrap_or(d.stake_keep),
        clean_reading: v["clean_reading"].as_bool().unwrap_or(d.clean_reading),
        choose_reading: v["choose_reading"].as_bool().unwrap_or(d.choose_reading),
        read_while_moving: v["read_while_moving"].as_bool().unwrap_or(d.read_while_moving),
        auto_display_timing: v["auto_display_timing"].as_bool().unwrap_or(d.auto_display_timing),
        context: v["context"].as_bool().unwrap_or(d.context),
        peek: v["peek"].as_bool().unwrap_or(d.peek),
        peek_after_ms: v["peek_after_ms"].as_u64().unwrap_or(d.peek_after_ms).clamp(100, 5000),
        pick_skip: process_list(&v["pick_skip"]),
        w1_veto: match v["w1_veto"].as_str() {
            Some("off") => W1Veto::Off,
            Some("major") => W1Veto::Major,
            Some("all") => W1Veto::All,
            _ => d.w1_veto,
        },
        font: match v["font"].as_str().map(str::trim) {
            Some(f) if !f.eq_ignore_ascii_case("auto") => f.to_string(),
            _ => d.font,
        },
        outline: v["outline"].as_str().and_then(Outline::from_name).unwrap_or(d.outline),
        numbers: match v["numbers"].as_str() {
            Some("split") => Numbers::Split,
            Some("whole") => Numbers::Whole,
            _ => d.numbers,
        },
        changed_numbers: match v["changed_numbers"].as_str() {
            Some("source") => ChangedNumbers::Source,
            Some("show") => ChangedNumbers::Show,
            _ => d.changed_numbers,
        },
        tilted_text: v["tilted_text"].as_bool().unwrap_or(d.tilted_text),
        temporal_ground: v["temporal_ground"].as_bool().unwrap_or(d.temporal_ground),
        tight_erase: v["tight_erase"].as_bool().unwrap_or(d.tight_erase),
        judge: v["judge"].as_bool().unwrap_or(d.judge) || std::env::var_os("KASANE_JUDGE").is_some(),
        all_out: v["all_out"].as_bool().unwrap_or(d.all_out),
        low_latency: v["low_latency"].as_bool().unwrap_or(d.low_latency),
        learn: Learn::from_settings(&v),
        private: v["private"].as_bool().unwrap_or(d.private),
        follow: v["follow"].as_bool().unwrap_or(d.follow),
        source_lang: v["source_lang"].as_str().and_then(crate::lang::SourceLang::parse).unwrap_or(d.source_lang),
        screen_reader: crate::screen_reader::Options::from_settings(v, process_list(&v["screen_reader_apps"])),
    }
}

/// 見せ方だけ settings.json に書き戻す（Ctrl+Alt+M で切り替えたとき。パネルにも見える）。
pub fn save_mode(mode: Mode) {
    let mut v = read("settings.json").unwrap_or_else(|| serde_json::json!({}));
    v["mode"] = serde_json::json!(mode.name());
    write("settings.json", &v);
}

#[cfg(test)]
mod tests {
    use super::*;
    use serde_json::json;

    #[test]
    fn the_pending_mark_is_a_veil_in_the_systems_tone_by_default() {
        use crate::look::veil::ToneSetting as Tone;
        let d = options_from(None);
        assert!(d.pending && d.pending_style == PendingStyle::Veil);
        assert_eq!((d.pending_tone, d.pending_tone_auto), (Tone::System, false));
        let o = options_from(Some(&json!({"pending_style": "veil", "pending_tone": "light", "pending_tone_auto": true})));
        assert_eq!((o.pending_style, o.pending_tone, o.pending_tone_auto), (PendingStyle::Veil, Tone::Light, true));
        for (name, want) in [
            ("system", Tone::System),
            ("system_inverse", Tone::SystemInverse),
            ("blend", Tone::Blend),
        ] {
            assert_eq!(options_from(Some(&json!({"pending_tone": name}))).pending_tone, want);
        }
        let bad = options_from(Some(&json!({"pending_style": "glass", "pending_tone": "auto"})));
        assert_eq!((bad.pending_style, bad.pending_tone), (PendingStyle::Veil, Tone::System));
        assert_eq!(PendingStyle::from_name("bar"), Some(PendingStyle::Bar));
        assert_eq!(PendingStyle::from_name("veil"), Some(PendingStyle::Veil));
        assert_eq!(PendingStyle::from_name("slip"), Some(PendingStyle::Slip));
        let o = options_from(Some(&json!({"pending_style": "slip"})));
        assert_eq!(o.pending_style, PendingStyle::Slip);
    }

    #[test]
    fn the_reading_chooser_is_opt_in() {
        assert!(!options_from(None).choose_reading);
        assert!(!options_from(Some(&json!({"clean_reading": true}))).choose_reading);
        assert!(options_from(Some(&json!({"choose_reading": true}))).choose_reading);
    }

    #[test]
    fn the_slip_ground_is_opt_in_and_reads_its_tone_and_opacity() {
        use crate::look::ground::{Slip, SlipTone};
        // 標準は矩形。札の設定だけあっても形は変わらない。字形も、選べばそのとおりになる
        assert_eq!(options_from(None).shape, Shape::Rect);
        assert!(!options_from(None).tight_erase);
        assert!(!options_from(Some(&json!({"shape":"soft"}))).tight_erase);
        assert!(options_from(Some(&json!({"tight_erase":true}))).tight_erase);
        assert_eq!(options_from(Some(&json!({"tight_erase":true}))).shape, Shape::Rect);
        assert_eq!(options_from(Some(&json!({"slip_tone": "dark"}))).shape, Shape::Rect);
        assert_eq!(options_from(Some(&json!({"shape": "soft"}))).shape, Shape::Soft);
        assert_eq!(options_from(Some(&json!({"shape": "slip"}))).shape, Shape::Slip(Slip::default()));
        let o = options_from(Some(&json!({"shape": "slip", "slip_tone": "light", "slip_opacity": 0.8})));
        assert_eq!(o.shape, Shape::Slip(Slip { tone: SlipTone::Light, opacity: 80 }));
        // 幅の外は端へ、変な値は標準へ
        let o = options_from(Some(&json!({"shape": "slip", "slip_tone": "red", "slip_opacity": 3.0})));
        assert_eq!(o.shape, Shape::Slip(Slip { tone: SlipTone::Auto, opacity: 95 }));
        let o = options_from(Some(&json!({"shape": "slip", "slip_opacity": 0.0})));
        assert_eq!(o.shape, Shape::Slip(Slip { tone: SlipTone::Auto, opacity: 20 }));
    }

    #[test]
    fn screen_reader_is_opt_in_and_reads_its_apps() {
        use crate::screen_reader::{Say, Text};
        assert!(!options_from(None).screen_reader.on);
        assert!(!options_from(Some(&json!({}))).screen_reader.on);
        let o = options_from(Some(&json!({
            "screen_reader": true,
            "screen_reader_text": "both",
            "screen_reader_say": "off",
            "screen_reader_apps": ["C:\\Games\\Game.exe", "other"]
        })));
        assert!(o.screen_reader.on);
        assert_eq!((o.screen_reader.text, o.screen_reader.say), (Text::Both, Say::Off));
        assert_eq!(o.screen_reader.apps, ["game.exe", "other"]);
        // 既存の `uia`（ほかのアプリを読む）とは別の設定
        assert_eq!(o.uia, None);
    }

    #[test]
    fn uia_is_opt_in() {
        // 書いていない（None）と、切と書いた（Some(false)）を分ける: 書いていなければ、OCR が使えない窓では UIA で読む
        assert_eq!(options_from(None).uia, None);
        assert_eq!(options_from(Some(&json!({}))).uia, None);
        assert_eq!(options_from(Some(&json!({"uia": false}))).uia, Some(false));
        assert_eq!(options_from(Some(&json!({"uia": true}))).uia, Some(true));
    }

    #[test]
    fn inputs_are_protected_by_default_apart_from_uia_reading() {
        assert!(options_from(None).protect_inputs);
        assert!(options_from(Some(&json!({"uia": false}))).protect_inputs);
        assert!(!options_from(Some(&json!({"protect_inputs": false}))).protect_inputs);
    }

    #[test]
    fn preview_needs_the_panel_process() {
        let v = json!({"hwnd": 1234, "shown": 5, "pid": 77});
        assert_eq!(preview_from(&v), Some(Preview { hwnd: 1234, shown: 5, pid: Some(77) }));
        assert_eq!(preview_from(&json!({"hwnd": 0, "shown": 5})), None);
        assert_eq!(preview_from(&json!({"hwnd": 9})).map(|p| p.pid), Some(None));
        // パネルの窓で、書いた pid と同じ
        assert!(preview_owner_ok(77, "kasane-panel.exe", 10, Some(77)));
        assert!(preview_owner_ok(77, "Kasane-Panel.EXE", 10, None));
        // HWND が使い回されて、別のアプリの窓になった
        assert!(!preview_owner_ok(88, "notepad.exe", 10, Some(77)));
        assert!(!preview_owner_ok(88, "notepad.exe", 10, None));
        // パネルの別のプロセス（前のパネルの残り）・kasane 自身・持ち主が分からない
        assert!(!preview_owner_ok(88, "kasane-panel.exe", 10, Some(77)));
        assert!(!preview_owner_ok(10, "kasane-panel.exe", 10, None));
        assert!(!preview_owner_ok(0, "", 10, None));
        assert!(!preview_owner_ok(77, "kasane.exe", 10, Some(77)));
    }

    #[test]
    fn inline_color_is_opt_in_and_accepts_the_panel_setting() {
        assert!(!options_from(None).inline_color);
        assert!(!options_from(Some(&json!({}))).inline_color);
        assert!(!options_from(Some(&json!({"inline_color": false}))).inline_color);
        assert!(options_from(Some(&json!({"inline_color": true}))).inline_color);
    }

    #[test]
    fn process_exclusions_accept_dotted_stems_and_literal_filenames() {
        let items =
            json!(["Game.Client", "Helper.EXE", "screensaver.scr", r#""C:\Program Files\App\Another.Tool.exe""#]);
        let list = process_list(&items);
        let learn = Learn::from_settings(&json!({"learn_exclude": items, "learn_chat": true}));
        for (app, excluded) in [
            ("game.client.exe", true),
            ("game.client", true),
            ("helper.exe", true),
            ("helper.exe.exe", false),
            ("screensaver.scr", true),
            ("another.tool.exe", true),
            ("client.exe", false),
        ] {
            assert_eq!(matches_process(&list, app), excluded, "{app}");
            assert_eq!(learn.excludes(app), excluded, "{app}");
        }
    }

    #[test]
    fn fit_defaults_use_everything_at_once() {
        let f = Fit::from_settings(&json!({}));
        assert!(f.shrink && f.extend && f.wrap && f.fallback == Fallback::Normal);
        assert_eq!(f.min_scale, 0.7);
        assert_eq!(Fit::from_settings(&json!({"fallback": "normal"})).fallback, Fallback::Normal);
        assert_eq!(Fit::from_settings(&json!({"fallback": "here"})).fallback, Fallback::Here);
    }

    #[test]
    fn outline_setting_reads_auto_none_always_and_falls_back_to_auto() {
        assert_eq!(Options::default().outline, Outline::Auto);
        for (name, want) in [("auto", Outline::Auto), ("none", Outline::None), ("always", Outline::Always)] {
            assert_eq!(Outline::from_name(name), Some(want));
            assert_eq!(want.name(), name);
        }
        assert_eq!(Outline::from_name("outline"), None);
    }

    #[test]
    fn old_fit_settings_are_carried_over() {
        assert_eq!(Fit::from_settings(&json!({"fit": "shrink"})).min_scale, 0.5);
        assert_eq!(Fit::from_settings(&json!({"fit": "english"})).fallback, Fallback::English);
        assert_eq!(Fit::from_settings(&json!({"notes": false})).fallback, Fallback::English);
        // 前の「改行」「横に伸ばす」「吹き出し」は、全部入の標準になる
        for old in ["note", "wrap", "extend"] {
            assert_eq!(Fit::from_settings(&json!({ "fit": old })), Fit::default());
        }
    }

    #[test]
    fn new_fit_settings_win_over_old_ones() {
        let f = Fit::from_settings(
            &json!({"fit": "english", "fallback": "note", "shrink": false, "wrap": false, "min_scale": 0.2}),
        );
        assert!(f.fallback == Fallback::Note && !f.shrink && !f.wrap && f.extend);
        assert_eq!(f.min_scale, 0.4); // 下限より小さい値は 0.4 に
    }

    #[test]
    fn style_shape_and_motion_have_defaults() {
        let d = Options::default();
        assert_eq!((d.style, d.shape, d.motion), (Style::InPlace, Shape::Rect, Motion::Leap));
        // 選んだことのある人の「なめらか」は、そのまま
        assert_eq!(options_from(Some(&json!({"motion": "smooth"}))).motion, Motion::Smooth);
        assert_eq!((d.mode, d.modes, d.peek), (Mode::Always, vec![Mode::Always, Mode::Off], false));
        assert!(!options_from(Some(&json!({}))).peek);
        assert!(options_from(Some(&json!({"peek": true}))).peek);
        assert!(!options_from(Some(&json!({"peek": false}))).peek);
        assert!(!d.match_original_size);
    }

    #[test]
    fn a_dropped_motion_name_reads_as_its_successor() {
        // 前の作りの先読みは外した。選んでいた人の設定は、今の先読みとして読む（標準に落とさない）
        assert_eq!(options_from(Some(&json!({"motion": "predict_old"}))).motion, Motion::Predict);
        assert!(Motion::ALL.iter().all(|m| Motion::from_name(m.name()) == Some(*m) && m.name() != "predict_old"));
        assert_eq!(options_from(Some(&json!({"motion": "bogus"}))).motion, Motion::Leap);
    }
}
