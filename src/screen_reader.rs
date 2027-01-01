#![allow(non_upper_case_globals)]

//! 読み上げソフト（ナレーター・NVDA など）に、重ねの窓の字を UI Automation で出す
//! （docs/design-screen-reader-2026-12-16.md）。
//!
//! - 重ねの窓（overlay.rs）が UIA の窓口を持ち、根（重ねの窓）の下に、いま出している字を読む順に 1 つずつ「文字」の
//!   要素として見せる。名前は設定で選んだ方（原文・訳文・両方）、補足は選ばなかった方、位置は画面の字の位置。
//! - 新しく出た字のうち、せりふらしい物（`Brain`。規則だけの v1）を、UIA のお知らせ（`UiaRaiseNotificationEvent`）で
//!   読み上げソフトに渡す。木の字は絞らない（絞るのは読み上げる物だけ）。
//! - 標準は切。プライベートの間・チャットのアプリ・パスワード欄に入力中・選んだアプリの外では出さない（`allowed`）。
//! - 規則（ここの上半分）は Windows に頼らないので、試験で確かめる。窓口（下半分）は重ねの窓のスレッドで動く。

use std::sync::{Arc, Mutex};
use std::time::{Duration, Instant};

use serde_json::Value;

use crate::geom::Rect;

/// 調べ用の記録をつけるか（環境変数 KASANE_UIA_TRACE があればつける。起動のときに 1 回だけ見る）。
fn tracing() -> bool {
    static ON: std::sync::OnceLock<bool> = std::sync::OnceLock::new();
    *ON.get_or_init(|| std::env::var_os("KASANE_UIA_TRACE").is_some())
}

/// 調べ用: KASANE_UIA_TRACE があるときだけ、木を出す・読み上げソフトに答える様子を
/// %TEMP%\kasane-uia.log に足していく（木が空に見えるときに、どこで途切れたかを見る）。字そのものは書かない
/// （数と番号だけ）。
pub fn trace(msg: impl FnOnce() -> String) {
    use std::io::Write;
    if !tracing() {
        return;
    }
    let path = std::env::temp_dir().join("kasane-uia.log");
    if let Ok(mut f) = std::fs::OpenOptions::new().create(true).append(true).open(path) {
        let ms = std::time::SystemTime::now()
            .duration_since(std::time::UNIX_EPOCH)
            .map(|d| d.as_millis())
            .unwrap_or(0);
        let _ = writeln!(f, "{ms} {:?} {}", std::thread::current().id(), msg());
    }
}

/// 調べ用: 出す・出さないの決め手を、変わったときだけ書く（読み取りの回ごとに同じ行を並べない）。
pub fn trace_decision(msg: impl FnOnce() -> String) {
    static LAST: Mutex<String> = Mutex::new(String::new());
    trace_changed(&LAST, msg);
}

/// 調べ用: `last` と違うときだけ書く。
fn trace_changed(last: &Mutex<String>, msg: impl FnOnce() -> String) {
    if !tracing() {
        return;
    }
    let m = msg();
    {
        let Ok(mut last) = last.lock() else { return };
        if *last == m {
            return;
        }
        last.clone_from(&m);
    }
    trace(|| m);
}

/// 前面から外れても、この間は前面のままと見る。
///
/// ゲームを前面にしたままでも、前面の判定が数十ミリ秒だけ外れてすぐ戻るのが記録に見えた（2026-12-16。なぜ外れるかは
/// まだ分かっていない）。そのたびに木を空にすると、読み上げソフトがたまたまその瞬間に読んで空に見える。
pub const FRONT_GRACE: Duration = Duration::from_secs(1);

/// 自動で出すときの「前面か」を、短い外れでは切らないように持ちこたえる。前面になるのはすぐ、外れるのは
/// `FRONT_GRACE` 続いてから。一度も前面になっていなければ、持ちこたえる物は無い。
#[derive(Default)]
pub struct FrontHold {
    front: bool,
    away_since: Option<Instant>,
}

impl FrontHold {
    pub fn update(&mut self, raw: bool, now: Instant) -> bool {
        if raw {
            self.front = true;
            self.away_since = None;
        } else if self.front {
            let since = *self.away_since.get_or_insert(now);
            if now.duration_since(since) >= FRONT_GRACE {
                self.front = false;
                self.away_since = None;
            }
        }
        self.front
    }
}

/// 木に出す字・読み上げる字（`screen_reader_text`）。
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Text {
    /// 原文だけ（OCR で読んだ英語。いまの読み上げソフトでは読めない、ゲームの絵の字）
    Original,
    /// 訳文だけ（標準）
    Translation,
    /// 原文のあとに訳文
    Both,
}

impl Text {
    pub fn from_name(s: &str) -> Option<Text> {
        match s {
            "original" => Some(Text::Original),
            "translation" => Some(Text::Translation),
            "both" => Some(Text::Both),
            _ => None,
        }
    }
}

/// 新しい字をどこまで読み上げさせるか（`screen_reader_say`）。
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Say {
    /// せりふらしい物だけ（標準。`dialogue_like`）
    Lines,
    /// 出た物は全部（同じ字の繰り返しだけ省く）
    All,
    /// 読み上げさせない（木には出す。読み上げソフトで見に行けば読める）
    Off,
}

impl Say {
    pub fn from_name(s: &str) -> Option<Say> {
        match s {
            "lines" => Some(Say::Lines),
            "all" => Some(Say::All),
            "off" => Some(Say::Off),
            _ => None,
        }
    }
}

/// 設定（settings.json の `screen_reader`・`screen_reader_text`・`screen_reader_say`・`screen_reader_apps`・
/// `screen_reader_auto`・`screen_reader_front_only`）。
#[derive(Clone, Debug, PartialEq)]
pub struct Options {
    /// 出す（標準は切。人が入れたときだけ）
    pub on: bool,
    pub text: Text,
    pub say: Say,
    /// 出すアプリ（プロセス名、小文字）。空なら、チャットのアプリのほかは全部。`auto` のときは見ない
    pub apps: Vec<String>,
    /// 重ねている窓に自動で出す（アプリを選ばない。その窓がいちばん前にあるときだけ）
    pub auto: bool,
    /// `auto` のとき、前面の窓にだけ出す（標準。開発者向けで外せる。外すと重ねている窓には全部出す）
    pub front_only: bool,
}

impl Default for Options {
    fn default() -> Self {
        Options { on: false, text: Text::Translation, say: Say::Lines, apps: Vec::new(), auto: false, front_only: true }
    }
}

impl Options {
    /// settings.json から（無い・知らない値は標準）。`apps` は `process_list` で読んだ物を渡す。
    pub fn from_settings(v: &Value, apps: Vec<String>) -> Options {
        let d = Options::default();
        Options {
            on: v["screen_reader"].as_bool().unwrap_or(d.on),
            text: v["screen_reader_text"].as_str().and_then(Text::from_name).unwrap_or(d.text),
            say: v["screen_reader_say"].as_str().and_then(Say::from_name).unwrap_or(d.say),
            apps,
            auto: v["screen_reader_auto"].as_bool().unwrap_or(d.auto),
            front_only: v["screen_reader_front_only"].as_bool().unwrap_or(d.front_only),
        }
    }
}

/// このアプリ（プロセス名、小文字）の字を出してよいか。プライベートの間・チャットのアプリは、設定によらず出さない。
/// `front` は、重ねている窓がいまいちばん前にあるか（自動のときだけ見る）。パスワード欄・伏せ字は別に省く。
pub fn allowed(o: &Options, app: &str, private: bool, kind: &str, front: bool) -> bool {
    if !o.on || private || kind == "chat" {
        return false;
    }
    if o.auto {
        return front || !o.front_only;
    }
    o.apps.is_empty() || crate::panel::matches_process(&o.apps, app)
}

/// 切り替え直後の猶予は既存の木に限る。前面を離れた窓の新しい文は公開・通知しない。
pub fn hold_tree(o: &Options, raw_front: bool, front: bool) -> bool {
    o.auto && o.front_only && !raw_front && front
}

#[cfg(test)]
#[test]
fn no_new_lines_during_grace() {
    let mut o = Options { on: true, auto: true, ..Default::default() };
    assert!(hold_tree(&o, false, true));
    assert!(!hold_tree(&o, true, true));
    assert!(!hold_tree(&o, false, false));
    o.front_only = false;
    assert!(!hold_tree(&o, false, true));
}

/// 伏せ字（パスワード欄の ●●● など）だけの字か。出さない。
pub fn looks_masked(text: &str) -> bool {
    let mut any = false;
    for c in text.chars().filter(|c| !c.is_whitespace()) {
        if !matches!(c, '•' | '●' | '*' | '·' | '∙' | '◦' | '○' | '⚫' | '⬤') {
            return false;
        }
        any = true;
    }
    any
}

/// 1 つの字の、木に出す・読み上げる形。訳文が空なら原文。
pub fn line_for(original: &str, translation: &str, text: Text) -> String {
    let (o, t) = (original.trim(), translation.trim());
    match text {
        Text::Original => o.to_string(),
        Text::Translation if t.is_empty() => o.to_string(),
        Text::Translation => t.to_string(),
        Text::Both if t.is_empty() || t == o => o.to_string(),
        Text::Both => format!("{o}\n{t}"),
    }
}

/// `line_for` で選ばなかった方（木の要素の補足に置く。両方を名前に出すとき・同じ字のときは空）。
pub fn other_for(original: &str, translation: &str, text: Text) -> String {
    let (o, t) = (original.trim(), translation.trim());
    match text {
        Text::Original if t != o => t.to_string(),
        Text::Translation if !t.is_empty() && t != o => o.to_string(),
        _ => String::new(),
    }
}

/// 木に出す前の 1 つ（窓の枠からの相対位置）。
pub struct Item<'a> {
    /// 重ねの窓の字の番号（読み上げソフトが要素を見失わないよう、出している間は変えない）
    pub id: u64,
    pub original: &'a str,
    pub translation: &'a str,
    pub rel: Rect,
}

/// 木の 1 つの要素（重ねの窓の字 1 つ）。位置は画面の座標（読み上げソフトの枠が字に重なる）。
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Line {
    pub id: u64,
    pub name: String,
    pub other: String,
    pub rect: Rect,
}

/// いま出している字を、上から下・左から右の順（同じ行は左から）に、木の要素にする。伏せ字・空の字は出さない。
/// `origin` は窓の枠の左上の画面の座標。
pub fn arrange(items: &[Item], text: Text, origin: (i32, i32)) -> Vec<Line> {
    let mut sorted: Vec<&Item> = items.iter().collect();
    sorted.sort_by_key(|i| (i.rel.y + i.rel.h / 2, i.rel.x));
    // 縦の中心が近い（低い方の高さの半分まで）物を同じ行と見て、行の中を左から右へ
    let mut rows: Vec<Vec<&Item>> = Vec::new();
    for it in sorted {
        let cy = it.rel.y + it.rel.h / 2;
        match rows.last_mut() {
            Some(row) if row.iter().any(|r| (r.rel.y + r.rel.h / 2 - cy).abs() * 2 <= r.rel.h.min(it.rel.h)) => {
                row.push(it)
            }
            _ => rows.push(vec![it]),
        }
    }
    let mut out: Vec<Line> = Vec::new();
    // 同じ所に同じ字の置き場所が 2 つあると、木に同じ行が 2 回並んで二度読まれる（実際に見えた。なぜ 2 つに
    // なるかはまだ分かっていないので、調べ用の記録に両方の id を書く）。先の 1 つだけ出す
    let mut dups: Vec<(u64, u64)> = Vec::new();
    for mut row in rows {
        row.sort_by_key(|i| i.rel.x);
        for it in row {
            if looks_masked(it.original) {
                continue;
            }
            let name = line_for(it.original, it.translation, text);
            if name.is_empty() {
                continue;
            }
            let rect = Rect { x: it.rel.x + origin.0, y: it.rel.y + origin.1, w: it.rel.w, h: it.rel.h };
            if let Some(first) = out.iter().find(|l| l.rect == rect && l.name == name) {
                dups.push((first.id, it.id));
                continue;
            }
            out.push(Line { id: it.id, name, other: other_for(it.original, it.translation, text), rect });
        }
    }
    static LAST_DUPS: Mutex<String> = Mutex::new(String::new());
    trace_changed(&LAST_DUPS, || {
        if dups.is_empty() {
            "duplicates none".into()
        } else {
            let list: Vec<String> = dups.iter().map(|(a, b)| format!("{b} same as {a}")).collect();
            format!("duplicates skipped: {}", list.join(", "))
        }
    });
    out
}

// ---- 何を読み上げさせるかの見立て（brain。規則だけの v1） ----

/// 部品の役割（UIA の役割の名前）のうち、せりふではない物（ボタン・メニューなど）。
const CHROME_ROLES: &[&str] = &["button", "menuitem", "tab", "link", "checkbox", "radio", "header", "heading"];
/// 同じ字を、この間はもう読み上げさせない
const REPEAT_QUIET: Duration = Duration::from_secs(30);
/// 短い字（3 語まで）が同じ所でこの間にこれより多く変わったら、数・時計の類と見て読み上げさせない
const BUSY_WINDOW: Duration = Duration::from_secs(5);
const BUSY_CHANGES: usize = 3;
const SHORT_WORDS: usize = 3;

/// 読み上げさせるかを決める材料（新しく出た 1 つ）。
pub struct Cand<'a> {
    pub role: &'a str,
    pub original: &'a str,
    /// 窓の枠からの相対位置と、窓の大きさ
    pub rel: Rect,
    pub frame: (i32, i32),
}

/// 語の数（英字の語。空白で区切らない言語は、字 2 つを 1 語と数える）。
pub fn words(text: &str) -> usize {
    let spaced = text.split_whitespace().filter(|w| w.chars().any(|c| c.is_ascii_alphabetic())).count();
    let cjk = text.chars().filter(|c| !c.is_ascii() && c.is_alphabetic()).count();
    spaced + cjk.div_ceil(2)
}

/// 文の終わりの印（閉じの引用符・かっこが続いてもよい）で終わるか
pub(crate) fn ends_sentence(text: &str) -> bool {
    let t = text.trim_end_matches(|c: char| c.is_whitespace() || matches!(c, '"' | '\'' | '”' | '’' | ')' | '」' | '』'));
    t.ends_with(['.', '!', '?', '…', '。', '！', '？'])
}

/// せりふらしいか（規則だけ）: 部品の役割でなく、4 語以上か、2 語以上で文の終わりの印があるか、窓の下 4 割にある 2 語以上。
pub fn dialogue_like(c: &Cand) -> bool {
    if CHROME_ROLES.contains(&c.role) {
        return false;
    }
    let n = words(c.original);
    if n == 0 {
        return false;
    }
    let low = c.frame.1 > 0 && (c.rel.y + c.rel.h / 2) * 5 > c.frame.1 * 3;
    n >= 4 || (n >= 2 && (ends_sentence(c.original) || low))
}

/// 読み上げさせた字と、短い字が変わった所を覚えて、繰り返し・数の類を省く（窓ごと）。
#[derive(Default)]
pub struct Brain {
    said: Vec<(String, Instant)>,
    spots: Vec<(Rect, Vec<Instant>)>,
}

impl Brain {
    /// 新しく出た `c` を読み上げさせるか。させるなら覚える。
    pub fn judge(&mut self, c: &Cand, say: Say, now: Instant) -> bool {
        self.said.retain(|(_, t)| now.duration_since(*t) < REPEAT_QUIET);
        self.spots.retain_mut(|(_, at)| {
            at.retain(|t| now.duration_since(*t) < BUSY_WINDOW);
            !at.is_empty()
        });
        let key = c.original.trim().to_lowercase();
        let short = words(c.original) <= SHORT_WORDS;
        let mut busy = false;
        if short {
            let spot = self.spots.iter().position(|(r, _)| crate::geom::iou(*r, c.rel) >= 0.3);
            let i = spot.unwrap_or_else(|| {
                self.spots.push((c.rel, Vec::new()));
                self.spots.len() - 1
            });
            self.spots[i].0 = c.rel;
            self.spots[i].1.push(now);
            busy = self.spots[i].1.len() > BUSY_CHANGES;
        }
        if key.is_empty() || looks_masked(c.original) || self.said.iter().any(|(k, _)| *k == key) {
            return false;
        }
        let yes = match say {
            Say::Off => false,
            Say::All => true,
            Say::Lines => !busy && dialogue_like(c),
        };
        if yes {
            self.said.push((key, now));
        }
        yes
    }
}

// ---- ここから下は重ねの窓のスレッドで動く（UIA の窓口） ----
//
// 木の形: 重ねの窓（根。名前「kasane」）の下に、出している字を読む順に 1 つずつ（「文字」の要素）。
// 名前は設定で選んだ方（原文・訳文・両方）、補足（HelpText）は選ばなかった方、位置は画面の字の位置。
// 要素の番号（RuntimeId）は重ねの窓の字の番号なので、字が変わっても読み上げソフトの今いる所が飛ばない。

use std::cell::RefCell;

use windows::core::{implement, IUnknownImpl, Interface, Result as WinResult, BSTR, IUnknown};
use windows::Win32::Foundation::{HWND, LPARAM, LRESULT, WPARAM};
use windows::Win32::System::Com::SAFEARRAY;
use windows::Win32::System::Ole::{SafeArrayCreateVector, SafeArrayPutElement};
use windows::Win32::System::Variant::{VARIANT, VT_I4};
use windows::Win32::UI::Accessibility::*;

/// 窓口と重ねの窓のスレッドで分け合う物（UIA は窓口を自分のスレッドから呼ぶ）。
#[derive(Default)]
struct Shared {
    lines: Mutex<Vec<Line>>,
}

impl Shared {
    fn with<R>(&self, f: impl FnOnce(&[Line]) -> R) -> R {
        match self.lines.lock() {
            Ok(l) => f(&l),
            Err(p) => f(&p.into_inner()),
        }
    }
}

fn gone() -> windows::core::Error {
    windows::core::Error::from_hresult(windows::core::HRESULT(UIA_E_ELEMENTNOTAVAILABLE as i32))
}

/// 無し（UIA には null を返す）
fn none<T>() -> WinResult<T> {
    Err(windows::core::Error::empty())
}

fn runtime_id(id: u64) -> WinResult<*mut SAFEARRAY> {
    unsafe {
        let sa = SafeArrayCreateVector(VT_I4, 0, 2);
        if sa.is_null() {
            return Err(windows::core::Error::from_hresult(windows::Win32::Foundation::E_OUTOFMEMORY));
        }
        let vals = [UiaAppendRuntimeId as i32, (id & 0x7fff_ffff) as i32];
        for (i, v) in vals.iter().enumerate() {
            SafeArrayPutElement(sa, &(i as i32), v as *const i32 as *const _)?;
        }
        Ok(sa)
    }
}

/// 根（重ねの窓そのもの）。
#[implement(IRawElementProviderSimple, IRawElementProviderFragment, IRawElementProviderFragmentRoot)]
struct Root {
    hwnd: isize,
    shared: Arc<Shared>,
}

/// 字 1 つ。
#[implement(IRawElementProviderSimple, IRawElementProviderFragment)]
struct Leaf {
    id: u64,
    root: IRawElementProviderFragmentRoot,
    shared: Arc<Shared>,
}

fn leaf(root: &IRawElementProviderFragmentRoot, shared: &Arc<Shared>, id: u64) -> IRawElementProviderFragment {
    Leaf { id, root: root.clone(), shared: shared.clone() }.into()
}

impl IRawElementProviderSimple_Impl for Root_Impl {
    fn ProviderOptions(&self) -> WinResult<ProviderOptions> {
        Ok(ProviderOptions_ServerSideProvider)
    }

    fn GetPatternProvider(&self, _pattern: UIA_PATTERN_ID) -> WinResult<IUnknown> {
        none()
    }

    fn GetPropertyValue(&self, id: UIA_PROPERTY_ID) -> WinResult<VARIANT> {
        Ok(match id {
            UIA_NamePropertyId => {
                let n = self.shared.with(|l| l.len());
                if n == 0 {
                    VARIANT::from("kasane（いま出している字はありません）")
                } else {
                    VARIANT::from("kasane")
                }
            }
            UIA_ControlTypePropertyId => VARIANT::from(UIA_PaneControlTypeId.0),
            UIA_AutomationIdPropertyId => VARIANT::from("kasane.overlay"),
            UIA_LiveSettingPropertyId => VARIANT::from(Polite.0),
            UIA_IsControlElementPropertyId | UIA_IsContentElementPropertyId => VARIANT::from(true),
            UIA_IsKeyboardFocusablePropertyId => VARIANT::from(false),
            _ => VARIANT::default(),
        })
    }

    fn HostRawElementProvider(&self) -> WinResult<IRawElementProviderSimple> {
        unsafe { UiaHostProviderFromHwnd(HWND(self.hwnd as *mut _)) }
    }
}

impl IRawElementProviderFragment_Impl for Root_Impl {
    fn Navigate(&self, direction: NavigateDirection) -> WinResult<IRawElementProviderFragment> {
        let root: IRawElementProviderFragmentRoot = self.to_interface();
        let pick = match direction {
            NavigateDirection_FirstChild => self.shared.with(|l| l.first().map(|x| x.id)),
            NavigateDirection_LastChild => self.shared.with(|l| l.last().map(|x| x.id)),
            _ => None,
        };
        trace(|| format!("root navigate {} -> {pick:?} (lines {})", way(direction), self.shared.with(|l| l.len())));
        match pick {
            Some(id) => Ok(leaf(&root, &self.shared, id)),
            None => none(),
        }
    }

    fn GetRuntimeId(&self) -> WinResult<*mut SAFEARRAY> {
        // 窓が根の時は UIA が窓から付ける
        Ok(std::ptr::null_mut())
    }

    fn BoundingRectangle(&self) -> WinResult<UiaRect> {
        // 窓が根の時は UIA が窓の位置を使う
        Ok(UiaRect::default())
    }

    fn GetEmbeddedFragmentRoots(&self) -> WinResult<*mut SAFEARRAY> {
        Ok(std::ptr::null_mut())
    }

    fn SetFocus(&self) -> WinResult<()> {
        Ok(())
    }

    fn FragmentRoot(&self) -> WinResult<IRawElementProviderFragmentRoot> {
        Ok(self.to_interface())
    }
}

impl IRawElementProviderFragmentRoot_Impl for Root_Impl {
    fn ElementProviderFromPoint(&self, x: f64, y: f64) -> WinResult<IRawElementProviderFragment> {
        let (x, y) = (x as i32, y as i32);
        let hit = self.shared.with(|l| {
            l.iter()
                .rev()
                .find(|s| x >= s.rect.x && y >= s.rect.y && x < s.rect.x + s.rect.w && y < s.rect.y + s.rect.h)
                .map(|s| s.id)
        });
        trace(|| format!("root from point ({x}, {y}) -> {hit:?}"));
        match hit {
            Some(id) => Ok(leaf(&self.to_interface(), &self.shared, id)),
            None => none(),
        }
    }

    fn GetFocus(&self) -> WinResult<IRawElementProviderFragment> {
        none()
    }
}

/// 調べ用の記録に書く、たどる向きの名前（UIA の番号: 0 親・1 次・2 前・3 最初の子・4 最後の子）。
fn way(d: NavigateDirection) -> String {
    match d {
        NavigateDirection_Parent => "Parent(0)".into(),
        NavigateDirection_NextSibling => "NextSibling(1)".into(),
        NavigateDirection_PreviousSibling => "PreviousSibling(2)".into(),
        NavigateDirection_FirstChild => "FirstChild(3)".into(),
        NavigateDirection_LastChild => "LastChild(4)".into(),
        other => format!("?({})", other.0),
    }
}

impl Leaf_Impl {
    fn line(&self) -> WinResult<Line> {
        self.shared.with(|l| l.iter().find(|s| s.id == self.id).cloned()).ok_or_else(gone)
    }
}

impl IRawElementProviderSimple_Impl for Leaf_Impl {
    fn ProviderOptions(&self) -> WinResult<ProviderOptions> {
        Ok(ProviderOptions_ServerSideProvider)
    }

    fn GetPatternProvider(&self, _pattern: UIA_PATTERN_ID) -> WinResult<IUnknown> {
        none()
    }

    fn GetPropertyValue(&self, id: UIA_PROPERTY_ID) -> WinResult<VARIANT> {
        let line = self.line().inspect_err(|_| trace(|| format!("leaf {} gone (property {})", self.id, id.0)))?;
        Ok(match id {
            UIA_NamePropertyId => VARIANT::from(line.name.as_str()),
            UIA_HelpTextPropertyId if !line.other.is_empty() => VARIANT::from(line.other.as_str()),
            UIA_ControlTypePropertyId => VARIANT::from(UIA_TextControlTypeId.0),
            UIA_AutomationIdPropertyId => VARIANT::from(format!("kasane.line.{}", line.id).as_str()),
            UIA_IsControlElementPropertyId | UIA_IsContentElementPropertyId => VARIANT::from(true),
            UIA_IsKeyboardFocusablePropertyId => VARIANT::from(false),
            _ => VARIANT::default(),
        })
    }

    fn HostRawElementProvider(&self) -> WinResult<IRawElementProviderSimple> {
        none()
    }
}

impl IRawElementProviderFragment_Impl for Leaf_Impl {
    fn Navigate(&self, direction: NavigateDirection) -> WinResult<IRawElementProviderFragment> {
        if direction == NavigateDirection_Parent {
            return self.root.cast();
        }
        let step: isize = match direction {
            NavigateDirection_NextSibling => 1,
            NavigateDirection_PreviousSibling => -1,
            _ => return none(),
        };
        let next = self.shared.with(|l| {
            let i = l.iter().position(|s| s.id == self.id)? as isize + step;
            (i >= 0).then(|| l.get(i as usize).map(|s| s.id)).flatten()
        });
        match next {
            Some(id) => Ok(leaf(&self.root, &self.shared, id)),
            None => none(),
        }
    }

    fn GetRuntimeId(&self) -> WinResult<*mut SAFEARRAY> {
        runtime_id(self.id).inspect_err(|e| trace(|| format!("leaf {} runtime id failed: {e}", self.id)))
    }

    fn BoundingRectangle(&self) -> WinResult<UiaRect> {
        let r = self.line()?.rect;
        Ok(UiaRect { left: r.x as f64, top: r.y as f64, width: r.w as f64, height: r.h as f64 })
    }

    fn GetEmbeddedFragmentRoots(&self) -> WinResult<*mut SAFEARRAY> {
        Ok(std::ptr::null_mut())
    }

    fn SetFocus(&self) -> WinResult<()> {
        Ok(())
    }

    fn FragmentRoot(&self) -> WinResult<IRawElementProviderFragmentRoot> {
        Ok(self.root.clone())
    }
}

struct Exposed {
    shared: Arc<Shared>,
    root: Option<IRawElementProviderSimple>,
}

thread_local! {
    /// この重ねの窓のスレッドの窓口（出していなければ root は None）
    static EXPOSED: RefCell<Exposed> = RefCell::new(Exposed { shared: Arc::default(), root: None });
}

/// 出す・出さないと、木の字を変える（重ねの窓のスレッドで）。切るときは窓口を切り離す（読み上げソフトが持っている
/// 参照からも読めなくなる）。字が変わったら、木を見ている読み上げソフトに子が変わったと知らせる
/// （知らせないと、字がまだ無いときに読んだ空の子を持ったままになることがある。2026-12-16）。
pub fn expose(ov: HWND, on: bool, lines: Vec<Line>) {
    trace(|| format!("expose on={on} lines={} window={:?}", lines.len(), ov.0));
    EXPOSED.with(|e| {
        let mut e = e.borrow_mut();
        let mut changed = false;
        if let Ok(mut l) = e.shared.lines.lock() {
            let next = if on { lines } else { Vec::new() };
            changed = *l != next;
            *l = next;
        }
        if on && e.root.is_none() {
            let p: IRawElementProviderSimple = Root { hwnd: ov.0 as isize, shared: e.shared.clone() }.into();
            e.root = Some(p);
        } else if on && changed {
            if let Some(p) = e.root.as_ref() {
                unsafe {
                    if UiaClientsAreListening().as_bool() {
                        let r = UiaRaiseStructureChangedEvent(p, StructureChangeType_ChildrenInvalidated, std::ptr::null_mut(), 0);
                        trace(|| format!("children invalidated ok={}", r.is_ok()));
                    }
                }
            }
        } else if !on {
            if let Some(p) = e.root.take() {
                unsafe {
                    let _ = UiaDisconnectProvider(&p);
                }
            }
        }
    });
}

/// WM_GETOBJECT に答える（出していなければ None: 窓の既定の答えに任せる）。
pub fn on_get_object(h: HWND, w: WPARAM, l: LPARAM) -> Option<LRESULT> {
    if l.0 as i32 != UiaRootObjectId {
        return None;
    }
    EXPOSED.with(|e| {
        let e = e.borrow();
        trace(|| format!("WM_GETOBJECT window={:?} served={}", h.0, e.root.is_some()));
        let p = e.root.as_ref()?;
        Some(unsafe { UiaReturnRawElementProvider(h, w, l, p) })
    })
}

/// 新しく出た字を、読み上げソフトに知らせる（聞いている読み上げソフトが無ければ何もしない）。
/// 調べ用の記録には、送ったか・送らなかった訳・種類・字の数・結果の番号だけを書く（字そのものは書かない）。
pub fn say(text: &str) {
    let chars = text.chars().count();
    EXPOSED.with(|e| {
        let e = e.borrow();
        let Some(p) = e.root.as_ref() else {
            trace(|| format!("say skipped: not exposed chars={chars}"));
            return;
        };
        unsafe {
            if !UiaClientsAreListening().as_bool() {
                trace(|| format!("say skipped: no listening clients chars={chars}"));
                return;
            }
            let r = UiaRaiseNotificationEvent(
                p,
                NotificationKind_Other,
                NotificationProcessing_All,
                &BSTR::from(text),
                &BSTR::from("kasane.line"),
            );
            trace(|| {
                let code = match &r {
                    Ok(()) => "0x00000000".to_string(),
                    Err(err) => format!("0x{:08X}", err.code().0 as u32),
                };
                format!("say sent kind=Other processing=All activity=kasane.line chars={chars} ok={} hr={code}", r.is_ok())
            });
        }
    });
}

/// 重ねの窓を閉じる前に、窓口を片付ける（UIA に窓が無くなることを知らせる）。
pub fn release(ov: HWND) {
    EXPOSED.with(|e| {
        let mut e = e.borrow_mut();
        if let Some(p) = e.root.take() {
            unsafe {
                UiaReturnRawElementProvider(ov, WPARAM(0), LPARAM(0), None::<&IRawElementProviderSimple>);
                let _ = UiaDisconnectProvider(&p);
            }
        }
    });
}

/// 対象の窓のスレッドで、いま入力しているのがパスワード欄か（Win32 の Edit の ES_PASSWORD だけで見る。UIA の
/// パスワード欄は、読み取りの UIA（設定 `uia`）が見つけた所で省く: pipeline.rs）。
pub fn password_focused(target: HWND) -> bool {
    use windows::Win32::UI::WindowsAndMessaging::{
        GetGUIThreadInfo, GetWindowLongW, GetWindowThreadProcessId, ES_PASSWORD, GUITHREADINFO, GWL_STYLE,
    };
    unsafe {
        let tid = GetWindowThreadProcessId(target, None);
        let mut info = GUITHREADINFO { cbSize: std::mem::size_of::<GUITHREADINFO>() as u32, ..Default::default() };
        if tid == 0 || GetGUIThreadInfo(tid, &mut info).is_err() || info.hwndFocus.is_invalid() {
            return false;
        }
        (GetWindowLongW(info.hwndFocus, GWL_STYLE) as u32 & ES_PASSWORD as u32) != 0
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use serde_json::json;

    fn r(x: i32, y: i32, w: i32, h: i32) -> Rect {
        Rect { x, y, w, h }
    }

    #[test]
    fn off_unless_turned_on() {
        let d = Options::from_settings(&json!({}), Vec::new());
        assert!(!d.on);
        assert_eq!((d.text, d.say), (Text::Translation, Say::Lines));
        let o = Options::from_settings(
            &json!({"screen_reader": true, "screen_reader_text": "original", "screen_reader_say": "all"}),
            Vec::new(),
        );
        assert!(o.on);
        assert_eq!((o.text, o.say), (Text::Original, Say::All));
        let bad = Options::from_settings(&json!({"screen_reader_text": "x", "screen_reader_say": "y"}), Vec::new());
        assert_eq!((bad.text, bad.say), (Text::Translation, Say::Lines));
    }

    #[test]
    fn never_under_private_or_for_chat_and_only_chosen_apps() {
        let mut o = Options { on: true, ..Options::default() };
        assert!(allowed(&o, "game.exe", false, "desktop", true));
        assert!(!allowed(&o, "game.exe", true, "desktop", true));
        assert!(!allowed(&o, "discord.exe", false, "chat", true));
        o.apps = vec!["game.exe".into()];
        assert!(allowed(&o, "game.exe", false, "desktop", true));
        assert!(!allowed(&o, "notepad.exe", false, "document", true));
        // 選んだアプリのときは、前面かどうかは見ない
        assert!(allowed(&o, "game.exe", false, "desktop", false));
        o.on = false;
        assert!(!allowed(&o, "game.exe", false, "desktop", true));
    }

    #[test]
    fn auto_follows_the_front_window_and_keeps_the_hard_rules() {
        let mut o = Options { on: true, auto: true, apps: vec!["game.exe".into()], ..Options::default() };
        assert!(o.front_only);
        // 選んだアプリの外でも、前面にあれば出し、後ろに回ったら出さない
        assert!(allowed(&o, "notepad.exe", false, "document", true));
        assert!(!allowed(&o, "notepad.exe", false, "document", false));
        assert!(!allowed(&o, "game.exe", false, "desktop", false));
        // プライベート・チャット・切は、自動でも前面でも出さない
        assert!(!allowed(&o, "game.exe", true, "desktop", true));
        assert!(!allowed(&o, "discord.exe", false, "chat", true));
        // 前面のときだけを外すと、後ろの窓にも出す（チャットはそのまま出さない）
        o.front_only = false;
        assert!(allowed(&o, "notepad.exe", false, "document", false));
        assert!(!allowed(&o, "discord.exe", false, "chat", false));
        assert!(!allowed(&o, "notepad.exe", true, "document", false));
        o.on = false;
        assert!(!allowed(&o, "notepad.exe", false, "document", true));
    }

    #[test]
    fn auto_and_front_only_come_from_settings() {
        let d = Options::from_settings(&json!({}), Vec::new());
        assert_eq!((d.auto, d.front_only), (false, true));
        let o = Options::from_settings(
            &json!({"screen_reader_auto": true, "screen_reader_front_only": false}),
            Vec::new(),
        );
        assert_eq!((o.auto, o.front_only), (true, false));
    }

    #[test]
    fn text_choice_and_masked_fields() {
        assert_eq!(line_for("Hello.", "こんにちは。", Text::Original), "Hello.");
        assert_eq!(line_for("Hello.", "こんにちは。", Text::Translation), "こんにちは。");
        assert_eq!(line_for("Hello.", "", Text::Translation), "Hello.");
        assert_eq!(line_for("Hello.", "こんにちは。", Text::Both), "Hello.\nこんにちは。");
        assert!(looks_masked("●●●●●"));
        assert!(looks_masked("* * * *"));
        assert!(!looks_masked("Password"));
        assert!(!looks_masked(""));
    }

    #[test]
    fn arranged_in_reading_order_on_screen_without_masked() {
        let items = vec![
            Item { id: 4, original: "Quit", translation: "終了", rel: r(300, 400, 60, 20) },
            Item { id: 3, original: "Start", translation: "開始", rel: r(100, 402, 60, 20) },
            Item { id: 1, original: "Title", translation: "題", rel: r(100, 100, 200, 30) },
            Item { id: 2, original: "●●●●", translation: "", rel: r(100, 200, 100, 20) },
        ];
        let lines = arrange(&items, Text::Translation, (1000, 50));
        let names: Vec<&str> = lines.iter().map(|l| l.name.as_str()).collect();
        assert_eq!(names, ["題", "開始", "終了"]);
        assert_eq!(lines.iter().map(|l| l.id).collect::<Vec<_>>(), [1, 3, 4]);
        // 位置は画面の座標、補足は選ばなかった方
        assert_eq!(lines[0].rect, r(1100, 150, 200, 30));
        assert_eq!(lines[0].other, "Title");
        let both = arrange(&items, Text::Both, (0, 0));
        assert_eq!((both[0].name.as_str(), both[0].other.as_str()), ("Title\n題", ""));
        let orig = arrange(&items, Text::Original, (0, 0));
        assert_eq!((orig[0].name.as_str(), orig[0].other.as_str()), ("Title", "題"));
    }

    #[test]
    fn same_text_at_the_same_place_is_one_line() {
        let items = vec![
            Item { id: 7, original: "Author. Meow Nature", translation: "著者", rel: r(311, 655, 201, 16) },
            Item { id: 9, original: "Author. Meow Nature", translation: "著者", rel: r(311, 655, 201, 16) },
            // 同じ字でも別の所なら別の行
            Item { id: 8, original: "Author. Meow Nature", translation: "著者", rel: r(311, 823, 201, 16) },
        ];
        let lines = arrange(&items, Text::Original, (0, 0));
        assert_eq!(lines.iter().map(|l| l.id).collect::<Vec<_>>(), [7, 8]);
    }

    #[test]
    fn a_short_blip_away_from_the_front_keeps_the_tree() {
        let t0 = Instant::now();
        let ms = |n| t0 + Duration::from_millis(n);
        let mut h = FrontHold::default();
        // 一度も前面になっていなければ出さない
        assert!(!h.update(false, t0));
        assert!(h.update(true, ms(10)));
        // 記録にあった揺れ（前面→外れる→ 50 ms で戻る）では切らない
        assert!(h.update(false, ms(40)));
        assert!(h.update(true, ms(90)));
        // 外れたままなら 1 秒で切る
        assert!(h.update(false, ms(100)));
        assert!(h.update(false, ms(900)));
        assert!(!h.update(false, ms(1100)));
        assert!(!h.update(false, ms(5000)));
        // 戻ればすぐ出す
        assert!(h.update(true, ms(5010)));
    }

    #[test]
    fn lines_says_dialogue_not_buttons_or_counters() {
        let frame = (1280, 720);
        let t0 = Instant::now();
        let mut b = Brain::default();
        let line = Cand { role: "text", original: "We have to leave before dawn.", rel: r(200, 600, 800, 30), frame };
        assert!(b.judge(&line, Say::Lines, t0));
        // 同じせりふは 30 秒のあいだ繰り返さない
        assert!(!b.judge(&line, Say::Lines, t0 + Duration::from_secs(5)));
        assert!(b.judge(&line, Say::Lines, t0 + Duration::from_secs(31)));
        let button = Cand { role: "button", original: "Continue the story now", rel: r(10, 10, 200, 30), frame };
        assert!(!b.judge(&button, Say::Lines, t0));
        let label = Cand { role: "text", original: "Inventory", rel: r(10, 10, 100, 20), frame };
        assert!(!b.judge(&label, Say::Lines, t0));
        // 下の方の 2 語（字幕の短いせりふ）は読む
        let short = Cand { role: "text", original: "Over here", rel: r(500, 640, 120, 24), frame };
        assert!(b.judge(&short, Say::Lines, t0));
        // 全部なら、ボタンも読む
        assert!(b.judge(&button, Say::All, t0));
        assert!(!b.judge(&button, Say::Off, t0 + Duration::from_secs(40)));
    }

    #[test]
    fn a_ticking_counter_goes_quiet() {
        let frame = (1280, 720);
        let t0 = Instant::now();
        let mut b = Brain::default();
        let mut said = 0;
        for i in 0..8 {
            let text = format!("Time left {i}!");
            let c = Cand { role: "text", original: &text, rel: r(20, 20, 140, 24), frame };
            if b.judge(&c, Say::Lines, t0 + Duration::from_millis(500 * i as u64)) {
                said += 1;
            }
        }
        assert_eq!(said, 3);
    }

    #[test]
    fn words_counts_unspaced_scripts() {
        assert_eq!(words("Hello there, friend"), 3);
        assert_eq!(words("42 / 100"), 0);
        assert_eq!(words("안녕하세요"), 3);
    }
}
