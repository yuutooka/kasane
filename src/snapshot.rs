//! 右ダブルクリックの記録（2026-12-13）: 訳している窓の上で右ボタンをダブルクリックすると、やり直しの前に、その
//! 瞬間の状態を端末の中に残す。やり直しを押すのは、たいてい何かがおかしいと感じたときなので、あとで手元で
//! 再現・調査する材料になる（docs/snapshot.md）。
//!
//! - 残す物: 窓の取り込みの最新の絵（WGC のフレーム。kasane の訳は写っていない）を可逆の PNG（`frame.png`）と、
//!   その窓の状態の JSON（`snapshot.json`、`kasane_snapshot/1`）。訳を重ねた後の絵は残さない（JSON と元の絵から
//!   `kasane bench replay` で再現できる: tools/snapshot-replay.py）
//! - 置き場所: `%KASANE_HOME%\snapshots\<日時>_<exe>\`。合計が上限（`snapshot_cap_mb`、標準 512 MB）を超えたら、
//!   古い物から消す
//! - 設定 `snapshot`（標準は切）を入れたときだけ残す。プライベートの間・チャットのアプリ・`learn_exclude` のアプリは
//!   残さない（学習の組と同じ決まり: learn.rs）
//! - 入力欄とパスワード欄は、絵では塗りつぶし、JSON では文を抜く。欄の場所が分からなければ、絵も JSON も残さない
//!   （`Fields`）
//! - 読み取りのスレッドは、絵を写さずに分け合い（`Arc`）、状態を JSON にするだけ。PNG にする・書く・消すのは
//!   書き出しのスレッド。やり直しはこれを待たない
//! - 文は端末の中だけ（訳の記録 tm.jsonl と同じ扱い）。判定の記録（trace）は指紋のままで、`key` と `fp` で
//!   この JSON の欠片・訳と結び付く
use std::path::{Path, PathBuf};
use std::sync::mpsc::{self, Sender};
use std::sync::{Arc, OnceLock};
use std::time::{SystemTime, UNIX_EPOCH};

use serde_json::{json, Map, Value};

use crate::geom::Rect;

/// JSON の形の名前（形を変えたら上げる）
pub const SCHEMA: &str = "kasane_snapshot/1";
/// 合計の上限の標準と下限（MB）
const DEFAULT_CAP_MB: u64 = 512;
const MIN_CAP_MB: u64 = 16;
/// 判定の記録のうち、残す直近の長さ（ms）と行数の上限
pub const TRACE_WINDOW_MS: u64 = 10_000;
const TRACE_MAX: usize = 5_000;
/// 欠片・訳ごとに、時刻によらず残す最後の判定の数（割り付けの `show` などが 10 秒より前でも分かるように）
const PER_KEY: usize = 8;

/// 右ダブルクリックの記録の設定（settings.json の `snapshot`・`snapshot_cap_mb`）。
#[derive(Clone, Debug, PartialEq)]
pub struct Settings {
    pub on: bool,
    pub cap_mb: u64,
}

impl Default for Settings {
    fn default() -> Self {
        Settings { on: false, cap_mb: DEFAULT_CAP_MB }
    }
}

impl Settings {
    pub fn from_settings(v: &Value) -> Settings {
        let d = Settings::default();
        Settings {
            on: v["snapshot"].as_bool().unwrap_or(d.on),
            cap_mb: v["snapshot_cap_mb"].as_u64().unwrap_or(d.cap_mb).max(MIN_CAP_MB),
        }
    }

    /// いまの settings.json から（右ダブルクリックのたびに読む。めったに起きないので覚えておかない）。
    pub fn load() -> Settings {
        Settings::from_settings(&crate::panel::read("settings.json").unwrap_or(Value::Null))
    }
}

/// 残さない理由（残してよければ None）。プライベート・除外は学習の組と同じ決まり（`Learn::excludes`: チャットの
/// アプリと `learn_exclude`。`learn_chat` を入れていればチャットも残す）。
pub fn refusal(settings: &Settings, app: &str, private: bool, learn: &crate::panel::Learn) -> Option<&'static str> {
    if !settings.on {
        Some("off")
    } else if private {
        Some("private")
    } else if learn.excludes(app) {
        Some("excluded")
    } else {
        None
    }
}

/// 残す元の画面。
pub enum Image {
    /// 窓の取り込みの絵を、写さずに分け合った物
    Shared(Arc<crate::wgc::Frame>),
    /// 画面から読んだ絵（窓の取り込みが使えない窓）
    Owned { w: u32, h: u32, bgra: Vec<u8>, origin: (i32, i32) },
}

impl Image {
    fn parts(&self) -> (u32, u32, &[u8], (i32, i32), Option<u64>) {
        match self {
            Image::Shared(f) => (f.w, f.h, &f.bgra, f.origin, Some(f.id)),
            Image::Owned { w, h, bgra, origin } => (*w, *h, bgra, *origin, None),
        }
    }
}

/// 押したときに分かっていた、入力欄とパスワード欄の場所。
///
/// 覚えている場所は、問い合わせたあとで画面が変わると古くなる。古いときは書き出しのスレッドが問い合わせ直し、同じ場所を
/// 答えたときだけ信じる。違う場所なら欄が動いている途中で、押した瞬間の絵のどこにあったかは決められない。
pub struct Fields {
    /// 窓と、押したときの窓の枠（画面の座標）
    pub window: isize,
    pub frame: Rect,
    /// 覚えている場所（画面の座標）。まだ答えが無い・失敗した・窓の大きさが変わったなら None
    pub known: Option<Vec<Rect>>,
    /// 問い合わせたあと、画面が変わっていない
    pub fresh: bool,
}

impl Fields {
    /// 塗る場所。分からなければ None（何も残さない）。`ask` は問い合わせ直し（要るときだけ呼ぶ）。
    pub fn settle(self, ask: impl FnOnce(isize, Rect) -> Option<Vec<Rect>>) -> Option<Vec<Rect>> {
        let known = self.known?;
        if self.fresh {
            return Some(known);
        }
        let sorted = |mut v: Vec<Rect>| {
            v.sort_by_key(|r| (r.x, r.y, r.w, r.h));
            v
        };
        let (before, after) = (sorted(known), sorted(ask(self.window, self.frame)?));
        (before == after).then_some(after)
    }
}

/// 状態の JSON から、`fields` に重なる物の文を抜く（場所と状態は残す）。欄の場所が分からないまま読んだ文が、分かった
/// あとも覚えに残っていることがあるため。`frame` は窓の枠（`rel` などの相対の矩形を画面の座標に直す）。
pub fn drop_field_text(state: &mut Value, fields: &[Rect], frame: Rect) {
    let hit = |v: &Value, screen: bool| {
        let n = |i: usize| v[i].as_i64().unwrap_or(0) as i32;
        let (dx, dy) = if screen { (0, 0) } else { (frame.x, frame.y) };
        let r = Rect { x: n(0) + dx, y: n(1) + dy, w: n(2), h: n(3) };
        fields.iter().any(|f| r.x < f.x + f.w && f.x < r.x + r.w && r.y < f.y + f.h && f.y < r.y + r.h)
    };
    let block_hit = |b: &Value| {
        let screen = b["coords"] == "screen";
        b["lines"].as_array().is_some_and(|lines| lines.iter().any(|l| hit(l, screen)))
    };
    let blank = |v: &mut Value| {
        for k in ["text", "ja", "fp"] {
            if let Some(t) = v.get_mut(k) {
                *t = Value::Null;
            }
        }
        v["masked"] = json!(true);
    };
    for part in ["pieces", "placements", "ocr_blocks", "gone_recent"] {
        for item in state[part].as_array_mut().into_iter().flatten() {
            let inside = item.get("block").is_some_and(|b| block_hit(b)) || block_hit(item) || hit(&item["rel"], false);
            if inside {
                if item.get("block").is_some() {
                    blank(&mut item["block"]);
                }
                blank(item);
            }
        }
    }
}

/// 読み取りのスレッドが集めた、その瞬間の 1 組。
pub struct Moment {
    /// プロセス名（小文字。判定の記録の `app`）
    pub app: String,
    /// 判定の記録の時計で、押した時刻（`trace::now_ms`）
    pub trace_ms: u64,
    pub image: Option<Image>,
    /// 絵の出どころ（"wgc" / "screen" / "none"）
    pub capture: &'static str,
    /// 窓・読み・訳の状態（pipeline/snapshot_take.rs が作る）
    pub state: Value,
    /// 欠片と訳の番号と文の指紋（判定の記録の `key`・`fp`。これに付いた最後の判定を残す。欠片の番号と訳の番号は
    /// 別々に 1 から数えるので、番号だけでは混ざる: 指紋でも分ける）
    pub keys: Vec<(u64, u64)>,
    /// 入力欄とパスワード欄
    pub fields: Fields,
}

/// 書き出しの係に渡す（待たない）。
pub fn save(m: Moment, cap_mb: u64) {
    let _ = writer().send(Job { m, unix_ms: unix_ms(), cap: cap_mb.max(MIN_CAP_MB) * 1024 * 1024 });
}

struct Job {
    m: Moment,
    unix_ms: u64,
    cap: u64,
}

fn writer() -> &'static Sender<Job> {
    static TX: OnceLock<Sender<Job>> = OnceLock::new();
    TX.get_or_init(|| {
        let (tx, rx) = mpsc::channel::<Job>();
        let _ = std::thread::Builder::new().name("kasane-snapshot".into()).spawn(move || {
            for job in rx {
                match write(&root(), job, ask_fields) {
                    Ok(None) => println!("右のダブルクリックの記録は残しません（入力欄の場所を確かめられません）"),
                    Ok(Some((dir, removed))) => {
                        let tail = if removed > 0 {
                            format!("（上限を超えたので古い {removed} 組を消しました）")
                        } else {
                            String::new()
                        };
                        println!("右のダブルクリックの記録を残しました: {}{tail}", dir.display());
                    }
                    Err(e) => eprintln!("右のダブルクリックの記録を残せません: {e}"),
                }
            }
        });
        tx
    })
}

/// 置き場所（`%KASANE_HOME%\snapshots`）。
pub fn root() -> PathBuf {
    crate::panel::dir().join("snapshots")
}

/// 入力欄とパスワード欄の場所を、いま問い合わせる（書き出しのスレッドで。答えないアプリは `Uia` の時間切れで None）。
fn ask_fields(window: isize, frame: Rect) -> Option<Vec<Rect>> {
    let h = windows::Win32::Foundation::HWND(window as *mut _);
    let found = crate::uia::Uia::new().and_then(|u| u.inputs(h, frame)).ok()?;
    Some(found.into_iter().map(|(r, _)| r).collect())
}

/// 1 組を `root` の下に書く。入力欄の場所が分からなければ、フォルダも作らずに None。
fn write(
    root: &Path,
    job: Job,
    ask: impl FnOnce(isize, Rect) -> Option<Vec<Rect>>,
) -> Result<Option<(PathBuf, usize)>, String> {
    let Job { mut m, unix_ms, cap } = job;
    let frame = m.fields.frame;
    let fields = std::mem::replace(&mut m.fields, Fields { window: 0, frame, known: None, fresh: false });
    let Some(fields) = fields.settle(ask) else { return Ok(None) };
    drop_field_text(&mut m.state, &fields, frame);
    let dir = unique_dir(root, &folder_name(local_parts(unix_ms), &m.app));
    std::fs::create_dir_all(&dir).map_err(|e| format!("{}: {e}", dir.display()))?;
    let image = match &m.image {
        Some(img) => {
            let (w, h, bgra, origin, frame_id) = img.parts();
            let png = encode_png(w, h, &crate::learn::painted(bgra, w, h, origin, &fields))?;
            std::fs::write(dir.join("frame.png"), png).map_err(|e| e.to_string())?;
            json!({"file": "frame.png", "w": w, "h": h, "origin": [origin.0, origin.1], "frame_id": frame_id, "capture": m.capture})
        }
        None => json!({"file": Value::Null, "capture": m.capture}),
    };
    let recent = crate::trace::recent(10_000);
    let doc = document(&m, image, unix_ms, &recent, version(), scrub_settings(crate::panel::read("settings.json")));
    let text = serde_json::to_string_pretty(&doc).map_err(|e| e.to_string())?;
    std::fs::write(dir.join("snapshot.json"), text).map_err(|e| e.to_string())?;
    let removed = trim(root, cap, &dir);
    Ok(Some((dir, removed)))
}

/// JSON の全体（状態に、絵・判定の記録・版・設定を足す）。
pub fn document(
    m: &Moment,
    image: Value,
    unix_ms: u64,
    recent: &[crate::trace::Event],
    kasane: Value,
    settings: Value,
) -> Value {
    let (lines, dropped) = trace_lines(recent, &m.app, m.trace_ms, TRACE_WINDOW_MS, TRACE_MAX);
    let mut doc = Map::new();
    doc.insert("schema".into(), json!(SCHEMA));
    doc.insert("why".into(), json!("right_double_click"));
    doc.insert("unix_ms".into(), json!(unix_ms));
    doc.insert("time_utc".into(), json!(iso_utc(unix_ms)));
    doc.insert("time_local".into(), json!(stamp_text(local_parts(unix_ms))));
    doc.insert("kasane".into(), kasane);
    doc.insert("app".into(), json!(m.app));
    doc.insert("image".into(), image);
    if let Value::Object(state) = &m.state {
        for (k, v) in state {
            doc.insert(k.clone(), v.clone());
        }
    }
    doc.insert("settings".into(), settings);
    doc.insert(
        "trace".into(),
        json!({
            "window_ms": TRACE_WINDOW_MS,
            "until_t": m.trace_ms,
            "dropped": dropped,
            "lines": lines,
            "by_key": trace_by_key(recent, &m.app, m.trace_ms, &m.keys, PER_KEY),
        }),
    );
    Value::Object(doc)
}

/// 判定の記録のうち、窓のアプリの、押した時刻 `until` までの `window` ms 分（古い物から。多すぎれば新しい方を残す）。
pub fn trace_lines(
    recent: &[crate::trace::Event],
    app: &str,
    until: u64,
    window: u64,
    max: usize,
) -> (Vec<Value>, usize) {
    let from = until.saturating_sub(window);
    let hits: Vec<&crate::trace::Event> =
        recent.iter().filter(|e| e.app == app && e.t_ms >= from && e.t_ms <= until).collect();
    let dropped = hits.len().saturating_sub(max);
    (hits[dropped..].iter().map(|e| e.to_value()).collect(), dropped)
}

/// 欠片・訳ごとの、時刻によらない最後の判定（`key` と `fp` が合う物。古い順の `per_key` 件まで）。文の無い判定は
/// `key` だけで結ぶが、欠片・訳の番号を使う段（動き・融合・置く・見せる）の物だけ（訳す段の `key` は依頼の番号）。
pub fn trace_by_key(
    recent: &[crate::trace::Event],
    app: &str,
    until: u64,
    keys: &[(u64, u64)],
    per_key: usize,
) -> Value {
    let mut out = Vec::new();
    for &(k, fp) in keys {
        let mut hits: Vec<Value> = recent
            .iter()
            .rev()
            .filter(|e| e.app == app && e.key == k && e.t_ms <= until && (e.fp == fp || keyed_only(e)))
            .take(per_key)
            .map(|e| e.to_value())
            .collect();
        if hits.is_empty() {
            continue;
        }
        hits.reverse();
        out.push(json!({"key": format!("{k:016x}"), "fp": format!("{fp:016x}"), "lines": hits}));
    }
    Value::Array(out)
}

/// 文を持たないが、欠片・訳の番号で書いた判定か。
fn keyed_only(e: &crate::trace::Event) -> bool {
    use crate::trace::Stage;
    e.chars == 0 && e.key != 0 && matches!(e.stage, Stage::Motion | Stage::Fuse | Stage::Place | Stage::Present)
}

/// 設定から、鍵らしい名前の項目を除く（いまの settings.json に鍵は無いが、念のため）。
pub fn scrub_settings(v: Option<Value>) -> Value {
    let Some(Value::Object(m)) = v else { return Value::Null };
    let secret = |k: &str| {
        let k = k.to_ascii_lowercase();
        ["key", "token", "secret", "password", "credential"].iter().any(|s| k.contains(s))
    };
    Value::Object(m.into_iter().filter(|(k, _)| !secret(k)).collect())
}

/// kasane の版: Cargo の版・exe の PE の時刻（ビルドを見分ける）・コミット（配る形で埋めた `KASANE_COMMIT`、
/// 無ければ配置のときに残す `builds\<PE の時刻>\commit.txt`）。
fn version() -> Value {
    let exe = std::env::current_exe().ok();
    let stamp = exe.as_deref().and_then(pe_timestamp).map(|s| format!("{s:08x}"));
    let commit = option_env!("KASANE_COMMIT").map(str::to_string).or_else(|| {
        let s = stamp.as_ref()?;
        let homes =
            [Some(crate::panel::dir()), std::env::var_os("USERPROFILE").map(|p| PathBuf::from(p).join(".kasane"))];
        homes.into_iter().flatten().find_map(|h| {
            std::fs::read_to_string(h.join("builds").join(s).join("commit.txt")).ok().map(|t| t.trim().to_string())
        })
    });
    json!({
        "version": env!("CARGO_PKG_VERSION"),
        "commit": commit,
        "pe_timestamp": stamp,
        "exe": exe.map(|p| p.display().to_string()),
    })
}

/// exe の PE の TimeDateStamp（Windows の「アプリケーション エラー」の記録が示すのと同じ値）。
fn pe_timestamp(exe: &Path) -> Option<u32> {
    use std::io::Read;
    let mut head = vec![0u8; 4096];
    let n = std::fs::File::open(exe).ok()?.read(&mut head).ok()?;
    let head = &head[..n];
    let at = u32::from_le_bytes(head.get(0x3c..0x40)?.try_into().ok()?) as usize;
    (head.get(at..at + 4)? == b"PE\0\0").then_some(())?;
    Some(u32::from_le_bytes(head.get(at + 8..at + 12)?.try_into().ok()?))
}

/// 窓のクラス名。
pub fn class_name(h: windows::Win32::Foundation::HWND) -> String {
    let mut buf = [0u16; 256];
    let n = unsafe { windows::Win32::UI::WindowsAndMessaging::GetClassNameW(h, &mut buf) }.max(0) as usize;
    String::from_utf16_lossy(&buf[..n])
}

/// BGRA（上から下）を可逆の PNG（8 ビットの RGB）にする。`kasane bench replay` がそのまま読める形。
pub fn encode_png(w: u32, h: u32, bgra: &[u8]) -> Result<Vec<u8>, String> {
    if bgra.len() < (w as usize) * (h as usize) * 4 {
        return Err(format!("絵の大きさが合いません（{w}x{h}、{} バイト）", bgra.len()));
    }
    let mut rgb = Vec::with_capacity((w * h * 3) as usize);
    for p in bgra.chunks_exact(4).take((w * h) as usize) {
        rgb.extend_from_slice(&[p[2], p[1], p[0]]);
    }
    let mut out = Vec::new();
    {
        let mut enc = png::Encoder::new(&mut out, w, h);
        enc.set_color(png::ColorType::Rgb);
        enc.set_depth(png::BitDepth::Eight);
        enc.set_compression(png::Compression::Fast);
        let mut wr = enc.write_header().map_err(|e| e.to_string())?;
        wr.write_image_data(&rgb).map_err(|e| e.to_string())?;
    }
    Ok(out)
}

/// `root` の下の組（フォルダ）の合計が `cap` バイトを超えたら、古い組から消す（名前が日時で始まるので名前の順）。
/// いま書いた組 `keep` は、それだけで上限を超えても消さない。消した組の数を返す。
pub fn trim(root: &Path, cap: u64, keep: &Path) -> usize {
    let Ok(rd) = std::fs::read_dir(root) else { return 0 };
    let mut sets: Vec<(String, PathBuf, u64)> = rd
        .flatten()
        .filter(|e| e.file_type().is_ok_and(|t| t.is_dir()))
        .map(|e| (e.file_name().to_string_lossy().into_owned(), e.path(), dir_size(&e.path())))
        .collect();
    let mut total: u64 = sets.iter().map(|s| s.2).sum();
    sets.sort_by(|a, b| a.0.cmp(&b.0));
    let mut removed = 0;
    for (_, path, size) in sets {
        if total <= cap {
            break;
        }
        if path == keep {
            continue;
        }
        if std::fs::remove_dir_all(&path).is_ok() {
            total = total.saturating_sub(size);
            removed += 1;
        }
    }
    removed
}

fn dir_size(d: &Path) -> u64 {
    let Ok(rd) = std::fs::read_dir(d) else { return 0 };
    rd.flatten()
        .map(|e| match e.metadata() {
            Ok(m) if m.is_dir() => dir_size(&e.path()),
            Ok(m) => m.len(),
            Err(_) => 0,
        })
        .sum()
}

/// 同じ名前の組があれば、後ろに番号を付ける（同じミリ秒に 2 回は起きないが、念のため）。
fn unique_dir(root: &Path, name: &str) -> PathBuf {
    let first = root.join(name);
    if !first.exists() {
        return first;
    }
    (2..).map(|i| root.join(format!("{name}-{i}"))).find(|p| !p.exists()).unwrap_or(first)
}

/// 年・月・日・時・分・秒・ミリ秒。
pub type Parts = (i64, u32, u32, u32, u32, u32, u32);

/// 組のフォルダの名前（`2026-12-13_101523-123_notepad.exe`。名前の順が時刻の順）。
pub fn folder_name(t: Parts, app: &str) -> String {
    let (y, mo, d, h, mi, s, ms) = t;
    let app = if app.is_empty() { "unknown" } else { app };
    format!("{y:04}-{mo:02}-{d:02}_{h:02}{mi:02}{s:02}-{ms:03}_{}", safe(app))
}

fn stamp_text(t: Parts) -> String {
    let (y, mo, d, h, mi, s, ms) = t;
    format!("{y:04}-{mo:02}-{d:02} {h:02}:{mi:02}:{s:02}.{ms:03}")
}

fn iso_utc(unix_ms: u64) -> String {
    let (y, mo, d, h, mi, s, ms) = parts(unix_ms as i64);
    format!("{y:04}-{mo:02}-{d:02}T{h:02}:{mi:02}:{s:02}.{ms:03}Z")
}

fn unix_ms() -> u64 {
    SystemTime::now().duration_since(UNIX_EPOCH).map(|d| d.as_millis() as u64).unwrap_or(0)
}

/// UNIX の ms → この PC の時刻（夏時間はいまの規則）。
fn local_parts(unix_ms: u64) -> Parts {
    use windows::Win32::Foundation::FILETIME;
    // 1601-01-01 から 1970-01-01 まで（100 ns）
    const EPOCH_DIFF: u64 = 116_444_736_000_000_000;
    let ft = unix_ms * 10_000 + EPOCH_DIFF;
    let utc = FILETIME { dwLowDateTime: ft as u32, dwHighDateTime: (ft >> 32) as u32 };
    let mut local = FILETIME::default();
    let ok = unsafe { windows::Win32::Storage::FileSystem::FileTimeToLocalFileTime(&utc, &mut local) }.is_ok();
    if !ok {
        return parts(unix_ms as i64);
    }
    let lt = (u64::from(local.dwHighDateTime) << 32) | u64::from(local.dwLowDateTime);
    parts((lt.saturating_sub(EPOCH_DIFF) / 10_000) as i64)
}

/// UNIX の ms → 暦（Howard Hinnant の civil_from_days）。
fn parts(ms: i64) -> Parts {
    let secs = ms.div_euclid(1000);
    let msec = ms.rem_euclid(1000) as u32;
    let days = secs.div_euclid(86_400);
    let sod = secs.rem_euclid(86_400);
    let z = days + 719_468;
    let era = z.div_euclid(146_097);
    let doe = z - era * 146_097;
    let yoe = (doe - doe / 1460 + doe / 36_524 - doe / 146_096) / 365;
    let doy = doe - (365 * yoe + yoe / 4 - yoe / 100);
    let mp = (5 * doy + 2) / 153;
    let d = (doy - (153 * mp + 2) / 5 + 1) as u32;
    let m = if mp < 10 { mp + 3 } else { mp - 9 } as u32;
    let y = yoe + era * 400 + i64::from(m <= 2);
    (y, m, d, (sod / 3600) as u32, (sod % 3600 / 60) as u32, (sod % 60) as u32, msec)
}

/// ファイル名に使える形（英数字と . - _ だけ）。
fn safe(s: &str) -> String {
    s.chars().map(|c| if c.is_ascii_alphanumeric() || matches!(c, '.' | '-' | '_') { c } else { '_' }).collect()
}

/// 矩形を JSON の `[x, y, w, h]` に。
pub fn rect(r: Rect) -> Value {
    json!([r.x, r.y, r.w, r.h])
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::trace::{Event, Stage};

    fn ev(t_ms: u64, app: &str, key: u64, code: &'static str) -> Event {
        Event {
            t_ms,
            app: app.into(),
            frame: 7,
            stage: Stage::Place,
            code,
            key,
            fp: 0xfeed,
            chars: 5,
            rect: Some(Rect { x: 1, y: 2, w: 3, h: 4 }),
            detail: "scale=0.9".into(),
        }
    }

    fn moment(state: Value) -> Moment {
        Moment {
            app: "notepad.exe".into(),
            trace_ms: 20_000,
            image: None,
            capture: "none",
            state,
            keys: vec![(0xabc, 0xfeed)],
            fields: Fields { window: 0, frame: FRAME, known: Some(vec![]), fresh: true },
        }
    }

    const FRAME: Rect = Rect { x: 100, y: 200, w: 40, h: 20 };
    const EDIT: Rect = Rect { x: 102, y: 204, w: 10, h: 6 };

    fn fields(known: Option<Vec<Rect>>, fresh: bool) -> Fields {
        Fields { window: 1, frame: FRAME, known, fresh }
    }

    #[test]
    fn fields_are_trusted_only_when_a_second_answer_agrees() {
        let moved = Rect { y: EDIT.y + 1, ..EDIT };
        let other = Rect { x: 130, ..EDIT };
        // 画面が変わっていなければ、問い合わせ直さない
        assert_eq!(fields(Some(vec![EDIT]), true).settle(|_, _| panic!("asked")), Some(vec![EDIT]));
        // 変わっていても、同じ場所（順は問わない）なら分かっている。欄の無い動く画面も同じ
        assert!(fields(Some(vec![EDIT, other]), false).settle(|_, _| Some(vec![other, EDIT])).is_some());
        assert_eq!(fields(Some(vec![]), false).settle(|_, _| Some(vec![])), Some(vec![]));
        // 動いた・増えた・消えた・答えない・まだ覚えていない: 分からない
        assert_eq!(fields(Some(vec![EDIT]), false).settle(|_, _| Some(vec![moved])), None);
        assert_eq!(fields(Some(vec![]), false).settle(|_, _| Some(vec![EDIT])), None);
        assert_eq!(fields(Some(vec![EDIT]), false).settle(|_, _| Some(vec![])), None);
        assert_eq!(fields(Some(vec![EDIT]), false).settle(|_, _| None), None);
        assert_eq!(fields(None, false).settle(|_, _| Some(vec![])), None);
    }

    /// 入力欄に「hunter2」、外に「Sign in」がある窓の 1 組を書いて、フォルダの中身を返す。
    fn written(name: &str, f: Fields, answer: Option<Vec<Rect>>) -> Option<(Vec<u8>, String)> {
        let root = std::env::temp_dir().join(format!("kasane-snapshot-{name}-{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&root);
        let block = |text: &str, lines: Value, coords: &str| json!({"coords": coords, "text": text, "fp": "1", "lines": lines});
        let state = json!({
            "pieces": [
                {"rel": [2, 4, 9, 5], "block": block("hunter2", json!([[102, 204, 9, 5]]), "screen")},
                {"rel": [20, 4, 9, 5], "block": block("Sign in", json!([[120, 204, 9, 5]]), "screen")},
            ],
            "placements": [{"rel": [2, 4, 9, 5], "text": "hunter2", "ja": "hunter2"}],
            "ocr_blocks": [block("hunter2", json!([[2, 4, 9, 5]]), "rel")],
            "gone_recent": [{"rel": [3, 5, 2, 2], "text": "hunter2"}],
        });
        let (w, h) = (40u32, 20u32);
        let image = Image::Owned { w, h, bgra: vec![255; (w * h * 4) as usize], origin: (100, 200) };
        let m = Moment { image: Some(image), capture: "screen", fields: f, ..moment(state) };
        let out = write(&root, Job { m, unix_ms: 1_765_000_000_000, cap: u64::MAX }, |_, _| answer).unwrap();
        let found = out.map(|(dir, _)| {
            let png = std::fs::read(dir.join("frame.png")).unwrap();
            let mut r = png::Decoder::new(std::io::Cursor::new(png)).read_info().unwrap();
            let mut px = vec![0; r.output_buffer_size().unwrap()];
            r.next_frame(&mut px).unwrap();
            (px, std::fs::read_to_string(dir.join("snapshot.json")).unwrap())
        });
        assert_eq!(root.exists(), found.is_some(), "残さないときは、フォルダも作らない");
        let _ = std::fs::remove_dir_all(&root);
        found
    }

    #[test]
    fn a_field_is_painted_and_its_text_is_dropped() {
        let (px, text) = written("masked", fields(Some(vec![EDIT]), true), None).expect("場所が分かれば残す");
        let at = |x: usize, y: usize| px[(y * 40 + x) * 3];
        assert_eq!((at(2, 4), at(11, 9)), (128, 128));
        assert_eq!((at(1, 4), at(12, 5), at(5, 10)), (255, 255, 255));
        assert!(!text.contains("hunter2") && text.contains("Sign in"), "{text}");
    }

    #[test]
    fn nothing_is_written_when_the_fields_are_unknown() {
        assert!(written("unknown", fields(None, false), Some(vec![])).is_none());
        assert!(written("silent", fields(Some(vec![EDIT]), false), None).is_none());
        assert!(written("agreed", fields(Some(vec![EDIT]), false), Some(vec![EDIT])).is_some());
    }

    #[test]
    fn settings_default_off_and_cap_has_a_floor() {
        assert_eq!(Settings::from_settings(&Value::Null), Settings { on: false, cap_mb: 512 });
        assert!(Settings::from_settings(&json!({"snapshot": true})).on);
        let s = Settings::from_settings(&json!({"snapshot": false, "snapshot_cap_mb": 1}));
        assert_eq!(s, Settings { on: false, cap_mb: MIN_CAP_MB });
        assert_eq!(Settings::from_settings(&json!({"snapshot_cap_mb": 2048})).cap_mb, 2048);
    }

    #[test]
    fn private_off_chat_and_excluded_apps_are_not_kept() {
        let learn = crate::panel::Learn { exclude: vec!["secret.exe".into()], ..Default::default() };
        let on = Settings { on: true, ..Settings::default() };
        assert_eq!(refusal(&on, "notepad.exe", false, &learn), None);
        assert_eq!(refusal(&on, "notepad.exe", true, &learn), Some("private"));
        assert_eq!(refusal(&Settings { on: false, ..on.clone() }, "notepad.exe", false, &learn), Some("off"));
        assert_eq!(refusal(&on, "secret.exe", false, &learn), Some("excluded"));
        // チャットのアプリは、学習の組と同じく `learn_chat` を入れたときだけ
        assert_eq!(refusal(&on, "discord.exe", false, &learn), Some("excluded"));
        let chat_ok = crate::panel::Learn { chat: true, ..learn.clone() };
        assert_eq!(refusal(&on, "discord.exe", false, &chat_ok), None);
    }

    #[test]
    fn document_has_the_schema_state_and_only_this_apps_recent_trace() {
        let state = json!({"window": {"process": "notepad.exe"}, "pieces": [], "placements": []});
        let recent = vec![
            ev(5_000, "notepad.exe", 0xabc, "show"), // 10 秒より前: lines には入らないが by_key に残る
            ev(12_000, "notepad.exe", 1, "fit"),     // 入る
            ev(15_000, "msedge.exe", 0xabc, "show"), // ほかのアプリ: 入らない
            // 同じ番号の別の文: lines には入るが、by_key には入らない
            Event { fp: 0x1234, ..ev(18_000, "notepad.exe", 0xabc, "other_text") },
            // 訳す段の文の無い判定（key は依頼の番号）: by_key に入らない。置く段の文の無い判定は入る
            Event { stage: Stage::Translate, chars: 0, fp: 0, ..ev(18_500, "notepad.exe", 0xabc, "request") },
            Event { chars: 0, fp: 0, ..ev(19_000, "notepad.exe", 0xabc, "stake_before_paint") },
            ev(19_999, "notepad.exe", 0xabc, "pause"),   // 入る
            ev(20_001, "notepad.exe", 0xabc, "refresh"), // 押した後: 入らない
        ];
        let image = json!({"file": "frame.png", "w": 4, "h": 2});
        let doc = document(&moment(state), image, 1_765_000_000_000, &recent, json!({"version": "0.1.0"}), Value::Null);
        assert_eq!(doc["schema"], SCHEMA);
        assert_eq!(doc["why"], "right_double_click");
        assert_eq!(doc["app"], "notepad.exe");
        assert_eq!(doc["image"]["file"], "frame.png");
        assert_eq!(doc["window"]["process"], "notepad.exe");
        assert!(doc["pieces"].is_array() && doc["placements"].is_array());
        assert!(doc["time_utc"].as_str().unwrap().ends_with('Z'));
        let lines = doc["trace"]["lines"].as_array().unwrap();
        let ts: Vec<u64> = lines.iter().map(|l| l["t"].as_u64().unwrap()).collect();
        assert_eq!(ts, vec![12_000, 18_000, 18_500, 19_000, 19_999]);
        assert_eq!(lines[4]["key"], format!("{:016x}", 0xabc));
        assert_eq!(lines[4]["d"], "scale=0.9");
        let by_key = doc["trace"]["by_key"].as_array().unwrap();
        assert_eq!(by_key.len(), 1);
        assert_eq!(by_key[0]["key"], format!("{:016x}", 0xabc));
        let codes: Vec<&str> =
            by_key[0]["lines"].as_array().unwrap().iter().map(|l| l["code"].as_str().unwrap()).collect();
        assert_eq!(codes, vec!["show", "stake_before_paint", "pause"]);
        // JSON の文字列にしても読み戻せる
        let text = serde_json::to_string_pretty(&doc).unwrap();
        assert_eq!(serde_json::from_str::<Value>(&text).unwrap()["schema"], SCHEMA);
    }

    #[test]
    fn trace_keeps_the_newest_lines_when_there_are_too_many() {
        let recent: Vec<Event> = (0..10).map(|i| ev(1_000 + i, "a.exe", i, "x")).collect();
        let (lines, dropped) = trace_lines(&recent, "a.exe", 2_000, 10_000, 4);
        assert_eq!(dropped, 6);
        let ts: Vec<u64> = lines.iter().map(|l| l["t"].as_u64().unwrap()).collect();
        assert_eq!(ts, vec![1_006, 1_007, 1_008, 1_009]);
    }

    #[test]
    fn secret_like_settings_are_dropped() {
        let s = scrub_settings(Some(json!({"engine": "deepl", "deepl_key": "x", "api_token": "y", "scale": 1.0})));
        assert_eq!(s, json!({"engine": "deepl", "scale": 1.0}));
        assert_eq!(scrub_settings(None), Value::Null);
    }

    #[test]
    fn folder_names_sort_by_time_and_are_safe() {
        let a = folder_name((2026, 12, 13, 9, 5, 7, 42), "notepad.exe");
        assert_eq!(a, "2026-12-13_090507-042_notepad.exe");
        let b = folder_name((2026, 12, 13, 10, 0, 0, 0), "my app?.exe");
        assert_eq!(b, "2026-12-13_100000-000_my_app_.exe");
        assert!(a < b);
        assert_eq!(parts(0), (1970, 1, 1, 0, 0, 0, 0));
        assert_eq!(parts(1_765_584_000_123), (2025, 12, 13, 0, 0, 0, 123));
        assert_eq!(iso_utc(1_765_584_000_123), "2025-12-13T00:00:00.123Z");
    }

    #[test]
    fn trim_removes_the_oldest_sets_but_keeps_the_new_one() {
        let root = std::env::temp_dir().join(format!("kasane-snapshot-trim-{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&root);
        let mk = |name: &str, bytes: usize| {
            let d = root.join(name);
            std::fs::create_dir_all(&d).unwrap();
            std::fs::write(d.join("frame.png"), vec![0u8; bytes]).unwrap();
            std::fs::write(d.join("snapshot.json"), b"{}").unwrap();
            d
        };
        mk("2026-12-13_090000-000_a.exe", 1000);
        mk("2026-12-13_100000-000_a.exe", 1000);
        let newest = mk("2026-12-13_110000-000_a.exe", 1000);
        // 合計 3006 バイト、上限 2100: いちばん古い 1 組だけ消える
        assert_eq!(trim(&root, 2100, &newest), 1);
        assert!(!root.join("2026-12-13_090000-000_a.exe").exists());
        assert!(root.join("2026-12-13_100000-000_a.exe").exists());
        // 上限がいま書いた組より小さくても、いま書いた組は消さない
        assert_eq!(trim(&root, 10, &newest), 1);
        assert!(newest.exists());
        assert_eq!(trim(&root, 10, &newest), 0);
        let _ = std::fs::remove_dir_all(&root);
    }

    #[test]
    fn png_round_trips_losslessly() {
        // 2x1: 青・赤（BGRA）
        let bgra = [255, 0, 0, 255, 0, 0, 255, 255];
        let png = encode_png(2, 1, &bgra).unwrap();
        let dec = png::Decoder::new(std::io::Cursor::new(png));
        let mut r = dec.read_info().unwrap();
        let mut buf = vec![0; r.output_buffer_size().unwrap()];
        let info = r.next_frame(&mut buf).unwrap();
        assert_eq!((info.width, info.height, info.color_type), (2, 1, png::ColorType::Rgb));
        assert_eq!(&buf[..6], &[0, 0, 255, 255, 0, 0]);
        assert!(encode_png(2, 2, &bgra).is_err());
    }
}
