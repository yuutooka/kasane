//! ローカルの翻訳（ネットに文を送らない）。GPU では llama.cpp の llama-server（Vulkan）、NPU では FastFlowLM を
//! 裏で動かし、どちらにも OpenAI 互換の HTTP で頼む。`local-light` だけは裏のサーバーを使わず、小さな機械翻訳の
//! モデルを kasane の中で ONNX Runtime の CPU で動かす（marian.rs）。
//!
//! | 名前 | 中身 | 質（評価セット 200 項目） | 速さ（この PC） |
//! |---|---|---|---|
//! | `local-light`（軽い・いちばん速い） | CPU だけ。短い札 → opus-mt-tc-base-en-ja、ほか → FuguMT（どちらも Marian、int8）。札のモデルが無ければ全部 FuguMT | 61.5、使える率 85.5%（FuguMT だけなら 53.8、80%） | 札 0.035 秒、段落 0.38 秒、1 画面 0.15 秒（CPU が埋まった裏負荷で）。読み込み 2 秒、メモリ 380 MB |
//! | `local`（速い） | 札・コード混じり → NPU の Hy-MT2-1.8B、文章 → GPU の LFM2-350M。NPU が無ければ札も GPU の Hy-MT2-1.8B | 64〜67、使える率 87〜89% | 札 0.2 秒、段落 0.55 秒 |
//! | `local-npu`（GPU を使わない） | 全部 NPU の Hy-MT2-1.8B | 67.5、88.5% | 札 0.2 秒、段落 1.5〜3 秒 |
//! | `local-quality`（質） | GPU の Hy-MT2-7B（画面の全文を背景に）。NPU があれば下訳を先に出し、7B の訳で差し替える | 86.2、96% | 下訳 0.25 秒、確定は 1 画面 8 秒前後 |
//!
//! 調査（2026-10-04、docs/handoff/npu/report.md）から:
//! - NPU は GPU より速くはないが GPU を空ける。ゲームなどで GPU が埋まっていると NPU のほうが速い
//! - FastFlowLM の Hy-MT2 は 1 本ずつ送る（4 並列は 2.5 倍遅い）。system 文は 1 字も変えない（同じなら前の計算を
//!   使い回して札が 0.15〜0.25 秒）。役割のヒントを user 文に入れると、ヒントまで訳す。1,024 トークンまで
//! - 7B には画面の最初の 1 件だけ先に送り（背景の読み込みを 1 回で済ませる）、残りを並列で送る
//!   （最初の訳 7.1 → 2.4 秒、合計 −12%）
//! - 小さいモデルは画面まるごとの JSON を壊すので、1 ブロックずつ頼む（調査 B）
//!
//! - `local-light` の候補の比較（2026-11-07、docs/handoff/translate/light/README.md）: LFM2-350M だけ（GPU・CPU）は
//!   37 点、ElanMT は 32〜39 点、quickmt は 51 点で、FuguMT（54〜56 点）より下。短い札は opus-mt-tc-base が強い（ボタン 95）
//!
//! サーバーはジョブオブジェクトに入れ、kasane が落ちても一緒に終わるようにする。
//!
//! `local-light` のほかのモデルと、動かすソフト（llama.cpp・FastFlowLM）は同梱しない。操作パネルの「翻訳エンジン」から、
//! 配布元の物をデータの置き場所へ落とせる（panel-winui/Services/LocalModels.cs。名前と探す順は、ここと同じにする）。

use std::collections::{HashSet, VecDeque};
use std::os::windows::io::AsRawHandle;
use std::os::windows::process::CommandExt;
use std::path::{Path, PathBuf};
use std::process::{Child, Command, Stdio};
use std::sync::mpsc::{self, Sender};
use std::sync::Mutex;
use std::time::{Duration, Instant};

use serde_json::{json, Value};
use windows::Win32::Foundation::{CloseHandle, HANDLE};
use windows::Win32::System::JobObjects::{
    AssignProcessToJobObject, CreateJobObjectW, JobObjectExtendedLimitInformation, SetInformationJobObject,
    JOBOBJECT_EXTENDED_LIMIT_INFORMATION, JOB_OBJECT_LIMIT_KILL_ON_JOB_CLOSE,
};

use crate::engine::{Engine, Failure, ReqBlock, Request};
use crate::net;

/// GPU に同時に送る依頼の数（llama-server のスロット数と同じ）。
const SLOTS: usize = 4;
/// サーバーの起動を待つ上限。
const START_TIMEOUT: Duration = Duration::from_secs(90);

/// `local-light` のモデルのフォルダ（`models\` の下）。文章と札（札のほうは無くてもよい）。
const LIGHT_TEXT: &str = "fugumt-en-ja";
const LIGHT_LABELS: &str = "opus-mt-tc-base-en-ja";
/// `local-light` で同時に訳すブロックの数と、1 つの計算に使うスレッドの数。小さなモデルは 1 つの計算を分けるより
/// ブロックを並べるほうが速い（評価セット 27 画面: 4 本×1 スレッド 4.5 秒、2×2 6.5 秒、1×4 10.6 秒。札 1 件は 35・30・27 ms）。
const LIGHT_WORKERS: usize = 4;
const LIGHT_THREADS: usize = 1;

const HY_SMALL: &str = "Hy-MT2-1.8B-Q4_K_M.gguf";
const HY_LARGE: &str = "Hy-MT2-7B-Q4_K_M.gguf";
const LFM: &str = "lfm2-enjp-q8.gguf";

/// FastFlowLM のモデル名と、置き場所（`flm_models\models\` の下）のフォルダ名。
const NPU_MODEL: &str = "hy-mt2-flash:1.8b";
const NPU_MODEL_DIR: &str = "Hy-MT2-1.8B-NPU2";
/// 重みのファイル（これがあれば、モデルが入っているとみなす）。
const NPU_WEIGHTS: &str = "model.q4nx";
/// 足りないときに添える言葉。
const HOW_TO_GET: &str = "操作パネルの「翻訳エンジン」からダウンロードできます";
/// NPU に渡す system 文。1 字でも変えると、前の計算が使い回されず毎回 0.45 秒遅くなる（調査）。
const NPU_SYSTEM: &str = "Translate the user's text from a Windows app or web page into Japanese. Note that you \
                          should only output the translated result without any additional explanation.";
/// NPU に送れる長さの目安（英文の文字数。FastFlowLM は 1,024 トークンで打ち切る）。長い文は GPU か諦める。
const NPU_MAX_CHARS: usize = 1800;

/// 訳したあとで名前を用語帳の訳にそろえるエンジンか（engine::translate_with_terms）: 1 ブロックずつ文脈なしで訳すエンジン
/// （軽い・速い・NPU）は名前を知らない。質（7B）は画面の全文を背景に読むので、そろえない
pub fn settles_names(name: &str) -> bool {
    is_local(name) && name != "local-quality"
}

/// ローカルのエンジンの名前か。
pub fn is_local(name: &str) -> bool {
    matches!(name, "local" | "local-npu" | "local-quality" | "local-light")
}

pub struct Local {
    name: &'static str,
    /// GPU の Hy-MT2（local では NPU が無いときの札、local-quality では 7B）
    hy: Option<Server>,
    /// GPU の LFM2（local の文章）
    lfm: Option<Server>,
    /// NPU の Hy-MT2-1.8B（local の札・local-npu の全部・local-quality の下訳）
    npu: Option<Npu>,
    /// CPU の小さな機械翻訳（local-light）
    light: Option<Light>,
}

/// `local-light`: 文章のモデルと、短い札のモデル（無ければ札も文章のモデル）。
struct Light {
    text: crate::marian::Marian,
    labels: Option<crate::marian::Marian>,
}

impl Light {
    fn open() -> Result<Self, String> {
        let text_dir = model(LIGHT_TEXT);
        if let Some(m) = crate::marian::missing(&text_dir) {
            return Err(format!(
                "軽い翻訳のモデルがありません: {}",
                m.display()
            ));
        }
        let label_dir = model(LIGHT_LABELS);
        let use_labels = crate::marian::missing(&label_dir).is_none();
        println!(
            "ローカルの軽い翻訳モデル（CPU: {LIGHT_TEXT}{}）を読み込んでいます…",
            if use_labels { format!("、札は {LIGHT_LABELS}") } else { String::new() }
        );
        let started = Instant::now();
        let (text, labels) = std::thread::scope(|s| {
            let labels = use_labels.then(|| s.spawn(|| crate::marian::Marian::open(&label_dir, LIGHT_THREADS)));
            let text = crate::marian::Marian::open(&text_dir, LIGHT_THREADS);
            (text, labels.map(|h| h.join().unwrap_or_else(|_| Err("読み込みの途中で落ちました".into()))))
        });
        let text = text?;
        let labels = match labels {
            Some(Ok(m)) => Some(m),
            Some(Err(e)) => {
                println!("  札のモデルを使えません（札も {LIGHT_TEXT} で訳します）: {e}");
                None
            }
            None => None,
        };
        let light = Self { text, labels };
        // 1 回訳させて温めておく
        let _ = light.text.translate("Hello");
        if let Some(l) = &light.labels {
            let _ = l.translate("Save");
        }
        println!("  準備できました（{:.1} 秒、{}）", started.elapsed().as_secs_f64(), light.text.about);
        Ok(light)
    }

    fn translate(&self, b: &ReqBlock) -> Result<String, String> {
        match &self.labels {
            Some(labels) if is_ui_label(b) => labels.translate(&b.text),
            _ => self.text.translate(&b.text),
        }
    }
}

/// 札のモデル（opus-mt-tc-base）に任せる短い札か: ボタン・メニュー・タブ・リンクなどで 3 語まで。
/// 評価セットで札だけを比べると opus-mt 62.5 点、FuguMT 56.2 点（文章は FuguMT 51.1、opus-mt 32.4）。
fn is_ui_label(b: &ReqBlock) -> bool {
    matches!(b.role, "button" | "menuitem" | "menubar" | "tab" | "link" | "checkbox" | "radio" | "header")
        && b.text.split_whitespace().count() <= 3
}

impl Local {
    pub fn new(name: &str) -> Result<Self, String> {
        if name == "local-light" {
            // 裏のサーバーは使わない（GPU も NPU も使わない）
            return Ok(Self { name: "local-light", hy: None, lfm: None, npu: None, light: Some(Light::open()?) });
        }
        let npu_ok = Npu::available();
        let (name, gpu_files, use_npu): (&'static str, Vec<&str>, bool) = match name {
            "local" if npu_ok => ("local", vec![LFM], true),
            "local" => ("local", vec![HY_SMALL, LFM], false),
            "local-npu" if npu_ok => ("local-npu", vec![], true),
            "local-npu" => {
                return Err(format!("NPU 用のモデルとソフトが入っていません。{HOW_TO_GET}"))
            }
            "local-quality" => ("local-quality", vec![HY_LARGE], npu_ok),
            other => return Err(format!("知らないエンジンです: {other}")),
        };
        let paths: Vec<String> = gpu_files.iter().map(|f| model(f).display().to_string()).collect();
        if let Some(missing) = paths.iter().find(|p| !Path::new(p).exists()) {
            return Err(format!("モデルが入っていません。{HOW_TO_GET}（{missing}）"));
        }
        if !gpu_files.is_empty() && !server_exe().exists() {
            return Err(format!("llama.cpp が入っていません。{HOW_TO_GET}（{}）", server_exe().display()));
        }
        let mut what: Vec<String> = gpu_files.iter().map(|f| format!("GPU: {f}")).collect();
        if use_npu {
            what.push(format!("NPU: {NPU_MODEL}"));
        }
        println!("ローカルの翻訳モデル（{}）を読み込んでいます…", what.join("、"));
        let started = Instant::now();
        // サーバーは同時に起こす
        let (mut gpu, npu) = std::thread::scope(|s| {
            let npu = use_npu.then(|| s.spawn(Npu::start));
            let gpu: Vec<_> = paths.iter().map(|p| s.spawn(move || Server::start(p))).collect();
            let gpu: Vec<Result<Server, String>> = gpu
                .into_iter()
                .map(|h| h.join().unwrap_or_else(|_| Err("読み込みの途中で落ちました".into())))
                .collect();
            let npu = npu.map(|h| h.join().unwrap_or_else(|_| Err("NPU の読み込みの途中で落ちました".into())));
            (gpu, npu)
        });
        let npu = match npu {
            Some(Ok(n)) => Some(n),
            // NPU が起きなくても、GPU だけで動けるなら動く（local-npu だけは動けない）
            Some(Err(e)) if name == "local-npu" => return Err(e),
            Some(Err(e)) => {
                println!("  NPU を使えません（GPU だけで訳します）: {e}");
                None
            }
            None => None,
        };
        let (hy, lfm) = match name {
            "local" if gpu.len() == 2 => {
                let lfm = gpu.pop().expect("two servers")?;
                (Some(gpu.pop().expect("two servers")?), Some(lfm))
            }
            "local" => (None, Some(gpu.pop().expect("one server")?)),
            "local-quality" => (Some(gpu.pop().expect("one server")?), None),
            _ => (None, None),
        };
        if name == "local" && npu.is_none() && hy.is_none() {
            // NPU があるつもりで GPU の 1.8B を読み込まなかったが、NPU が起きなかった
            return Err("NPU が起動しませんでした。ローカル・速いを使うには GPU の Hy-MT2-1.8B が要ります".into());
        }
        println!("  準備できました（{:.1} 秒）", started.elapsed().as_secs_f64());
        Ok(Self { name, hy, lfm, npu, light: None })
    }

    /// GPU の Hy-MT2-1.8B（NPU が無いときの札）: 背景なしで、札の役割だけ書き添える。
    fn hy_label(&self, hy: &Server, b: &ReqBlock, again: u32) -> Result<String, String> {
        let content = format!(
            "Translate the following {} from a Windows app into Japanese. Note that you should only output the \
             translated result without any additional explanation:\n\n{}",
            role_hint(b.role).trim_start_matches("an ").trim_start_matches("a "),
            b.text
        );
        hy.chat(&hy_body(&content, &b.text, again))
    }

    /// GPU の Hy-MT2-7B: 画面の全文を背景に（どのブロックでも同じ前置きなので、サーバーが使い回せる: 調査 B）。
    fn hy_quality(&self, hy: &Server, req: &Request, b: &ReqBlock) -> Result<String, String> {
        let all: Vec<&str> = req.blocks.iter().take(40).map(|o| o.text.as_str()).collect();
        let content = format!(
            "[Background Information]\nApp: {}; window title: \"{}\"; kind: {}. Style: {}. Keep product names, file \
             names, code, placeholders and shortcuts unchanged.\nAll text on this screen, in reading order: {}\n\n\
             Please translate the following text into Japanese, taking the provided background information into \
             consideration. Only output the translation.\n\n[Source Text] ({})\n{}",
            req.process,
            req.title,
            req.kind,
            style(req.kind),
            all.join(" | "),
            role_hint(b.role),
            b.text
        );
        let ja = hy.chat(&hy_body(&content, &b.text, req.again))?;
        if too_long(&ja, &b.text) {
            // 背景まで訳してしまった: 背景なしで頼み直す
            let plain = format!(
                "Translate the following text into Japanese. Note that you should only output the translated \
                 result without any additional explanation:\n\n{}",
                b.text
            );
            return hy.chat(&hy_body(&plain, &b.text, req.again));
        }
        Ok(ja)
    }

    /// GPU の LFM2: 「Translate to Japanese.」と本文だけ。
    fn lfm(&self, lfm: &Server, b: &ReqBlock, again: u32) -> Result<String, String> {
        lfm.chat(&lfm_body(&b.text, again))
    }
}

fn lfm_body(text: &str, again: u32) -> Value {
    json!({
        "messages": [
            { "role": "system", "content": "Translate to Japanese." },
            { "role": "user", "content": text },
        ],
        "max_tokens": max_tokens(text),
        "temperature": 0.5, "min_p": 0.1, "repeat_penalty": 1.05, "seed": seed(again),
    })
}

/// LFM2 に任せる文章か: 8 語以上の本文で、コードやパスらしい記号を含まない。見出しは含めない
/// （LFM2 は短めの見出しに訳を 2 つ並べて返すことがあった: How to keep your notes in sync across devices）。
fn is_prose(b: &ReqBlock) -> bool {
    matches!(b.role, "text" | "line")
        && b.text.split_whitespace().count() >= 8
        && !b.text.contains(['`', '/', '\\', '_', '<', '>', '{', '}', '='])
}

/// 英日専用の LFM2 に渡す文章か。ほかの言語は、長い文も Hy-MT2（公式の対応言語に独・仏・西・伊・葡・露・韓・中がある）へ
fn english_prose(b: &ReqBlock, window: crate::lang::Source) -> bool {
    is_prose(b) && crate::lang::of_text(&b.text, window).english()
}

/// 訳した結果 1 つ（ブロックの番号, 訳か失敗, 下訳か）。
type Done = (u32, Result<String, String>, bool);

/// `items` を `n` 本で並べて訳し、結果を `tx` に送る（このスレッドで待つ）。
fn pool<'a>(
    items: Vec<&'a ReqBlock>,
    n: usize,
    draft: bool,
    tx: &Sender<Done>,
    f: &(dyn Fn(&ReqBlock) -> Result<String, String> + Sync),
) {
    let queue: Mutex<VecDeque<&ReqBlock>> = Mutex::new(items.into());
    std::thread::scope(|s| {
        for _ in 0..n.max(1) {
            let (queue, tx) = (&queue, tx.clone());
            s.spawn(move || {
                while let Some(b) = queue.lock().ok().and_then(|mut q| q.pop_front()) {
                    if tx.send((b.id, f(b), draft)).is_err() {
                        break;
                    }
                }
            });
        }
    });
}

impl Engine for Local {
    fn name(&self) -> &'static str {
        self.name
    }

    fn settles_names(&self) -> bool {
        settles_names(self.name)
    }

    fn translate(&mut self, req: &Request, on: &mut dyn FnMut(&[u32], &str, bool)) -> Result<(), Failure> {
        let mut todo: Vec<&ReqBlock> = req.blocks.iter().filter(|b| !b.ctx).collect();
        // local-light（英語から日本語の Marian）は英語しか訳せない: ほかの言語のブロックは訳さずに知らせる
        // （ほかのローカルのエンジン Hy-MT2・LFM2 は、元の言語を書かない指示文のまま中国語・韓国語も訳す）
        let mut refused = None;
        if self.name == "local-light" && !req.source.english() {
            let before = todo.len();
            todo.retain(|b| req.source_of(&b.text).english());
            if todo.len() < before {
                refused = Some(format!(
                    "local-light は英語しか訳せません（{}は azure・deepl・local などで）",
                    req.source.label()
                ));
            }
        }
        if todo.is_empty() {
            return refused.map_or(Ok(()), |e: String| Err(e.into()));
        }
        let (tx, rx) = mpsc::channel::<Done>();
        // 確定の訳が届いたブロック（下訳はもう要らない）
        let finished: Mutex<HashSet<u32>> = Mutex::new(HashSet::new());
        let this = &*self;
        let mut first_error = None;
        std::thread::scope(|s| {
            match this.name {
                // 速い: 札は NPU（1 本ずつ）、文章は GPU の LFM2（並列）。NPU が無ければ札も GPU
                "local" => {
                    let (prose, labels): (Vec<&ReqBlock>, Vec<&ReqBlock>) = todo.iter().partition(|b| english_prose(b, req.source));
                    if let Some(lfm) = &this.lfm {
                        let tx = tx.clone();
                        s.spawn(move || pool(prose, SLOTS, false, &tx, &|b| this.lfm(lfm, b, req.again)));
                    }
                    let tx = tx.clone();
                    s.spawn(move || match (&this.npu, &this.hy) {
                        (Some(npu), _) => pool(labels, 1, false, &tx, &|b| npu.translate(&b.text)),
                        (None, Some(hy)) => pool(labels, SLOTS, false, &tx, &|b| this.hy_label(hy, b, req.again)),
                        (None, None) => {}
                    });
                }
                // 軽い: CPU の小さな機械翻訳を 4 本並べて
                "local-light" => {
                    if let Some(light) = &this.light {
                        let (todo, tx) = (todo.clone(), tx.clone());
                        s.spawn(move || pool(todo, LIGHT_WORKERS, false, &tx, &|b| light.translate(b)));
                    }
                }
                // GPU を使わない: 全部 NPU で 1 本ずつ
                "local-npu" => {
                    if let Some(npu) = &this.npu {
                        let (todo, tx) = (todo.clone(), tx.clone());
                        s.spawn(move || pool(todo, 1, false, &tx, &|b| npu.translate(&b.text)));
                    }
                }
                // 質: GPU の 7B（最初の 1 件だけ先に送り、背景の読み込みを済ませてから残りを並列）。
                // NPU があれば、その間に下訳を 1 本ずつ出す（確定したブロックは飛ばす）
                _ => {
                    if let Some(npu) = &this.npu {
                        let (todo, tx, finished) = (todo.clone(), tx.clone(), &finished);
                        s.spawn(move || {
                            for b in todo {
                                if finished.lock().is_ok_and(|f| f.contains(&b.id))
                                    || b.text.chars().count() > NPU_MAX_CHARS
                                {
                                    continue;
                                }
                                if tx.send((b.id, npu.translate(&b.text), true)).is_err() {
                                    break;
                                }
                            }
                        });
                    }
                    if let Some(hy) = &this.hy {
                        let (todo, tx) = (todo.clone(), tx.clone());
                        s.spawn(move || {
                            let mut rest = todo;
                            let first = rest.remove(0);
                            // 文脈を添えない（設定 `context`）なら、背景なしで 1 つずつ訳す
                            let one = |b: &ReqBlock| {
                                if req.context {
                                    this.hy_quality(hy, req, b)
                                } else {
                                    this.hy_label(hy, b, req.again)
                                }
                            };
                            if tx.send((first.id, one(first), false)).is_err() {
                                return;
                            }
                            pool(rest, SLOTS, false, &tx, &one);
                        });
                    }
                }
            }
            drop(tx);
            // 届いた順に知らせる（待たずに 1 つずつ描ける）。確定のあとの下訳は捨てる
            for (id, result, draft) in rx {
                match result {
                    Ok(ja) if draft => {
                        if !finished.lock().is_ok_and(|f| f.contains(&id)) {
                            on(&[id], ja.trim(), true);
                        }
                    }
                    Ok(ja) => {
                        if let Ok(mut f) = finished.lock() {
                            f.insert(id);
                        }
                        on(&[id], ja.trim(), false);
                    }
                    Err(e) if !draft => {
                        first_error.get_or_insert(e);
                    }
                    Err(_) => {} // 下訳の失敗は気にしない（確定の訳が来る）
                }
            }
        });
        first_error.or(refused).map_or(Ok(()), |e| Err(e.into()))
    }
}

/// 乱数の種。再翻訳のたびに変える（同じ種だと、同じ文には同じ訳が返る）
fn seed(again: u32) -> u32 {
    1 + again
}

fn hy_body(content: &str, text: &str, again: u32) -> Value {
    // サンプリングは Hy-MT の推奨（調査 B もこれで測った）
    json!({
        "messages": [{ "role": "user", "content": content }],
        "max_tokens": max_tokens(text),
        "temperature": 0.7, "top_p": 0.6, "top_k": 20, "repeat_penalty": 1.05, "seed": seed(again),
    })
}

/// 訳の長さの上限（トークン）。和文は英文の文字数より短いので、英文の文字数 + 余裕で足りる。
fn max_tokens(text: &str) -> usize {
    (text.chars().count() + 48).min(1500)
}

/// 背景まで訳したような長すぎる答えか。
fn too_long(ja: &str, src: &str) -> bool {
    let (j, s) = (ja.chars().count(), src.chars().count());
    j > 3 * s + 40 || ja.contains("[Source Text]") || ja.contains("[Background")
}

fn role_hint(role: &str) -> &'static str {
    match role {
        "button" => "a button label",
        "menuitem" => "a menu item",
        "tab" => "a tab label",
        "link" => "a link label",
        "checkbox" => "a check box label",
        "radio" => "an option button label",
        "heading" => "a heading",
        "header" => "a table column header",
        "line" => "a line of text read from the screen (may contain recognition errors)",
        _ => "text on screen",
    }
}

fn style(kind: &str) -> &'static str {
    match kind {
        "devtool" => "Microsoft Japanese developer-tool style: labels short with no 。, sentences in polite です・ます",
        "web" => "natural Japanese web style: buttons short, notices in です・ます",
        "game" => "Japanese game localization style: short punchy UI, keep each character's voice",
        "chat" => "casual Japanese chat style (タメ口, short)",
        "document" => "Japanese technical writing, です・ます",
        _ => "Microsoft Japanese UI style: labels short with no 。, sentences in polite です・ます",
    }
}

/// モデル 1 つ（ファイルかフォルダー）の場所: 環境変数 KASANE_MODELS のフォルダー、同梱（exe の隣の `models`）、データの
/// 置き場所の `models` の順で、あった所。1 つずつ探す: 配った形では同梱の `models` に `local-light` だけがあり、後から
/// 落とした物はデータの置き場所にある。どこにも無ければ、置かれるはずの所（データの置き場所）。
fn model(name: &str) -> PathBuf {
    let home = crate::panel::dir().join("models");
    let given = std::env::var("KASANE_MODELS").ok().map(PathBuf::from);
    first_with(given.into_iter().chain(crate::panel::bundled("models")).chain([home.clone()]), name)
        .unwrap_or_else(|| home.join(name))
}

/// `name` のある最初のフォルダーの、その `name`。
fn first_with(dirs: impl IntoIterator<Item = PathBuf>, name: &str) -> Option<PathBuf> {
    dirs.into_iter().map(|d| d.join(name)).find(|p| p.exists())
}

/// `local-light` のモデル（文章のほう）があるか（初めて起動したときに、鍵が無くても訳せるエンジンを選ぶため）。
pub fn light_ready() -> bool {
    model(LIGHT_TEXT).is_dir()
}

/// 要る物がそろっていて、選べば動くはずのエンジンか（`kasane check` で出す。NPU のドライバーまでは見ない）。
pub fn ready(name: &str) -> bool {
    let gpu = |files: &[&str]| server_exe().exists() && files.iter().all(|f| model(f).exists());
    match name {
        "local" => gpu(if Npu::available() { &[LFM] } else { &[HY_SMALL, LFM] }),
        "local-npu" => Npu::available(),
        "local-quality" => gpu(&[HY_LARGE]),
        "local-light" => light_ready(),
        _ => false,
    }
}

/// llama-server の場所（環境変数 KASANE_LLAMA があればそれ）。配った形に足すモデルの束（exe の隣の `llama`）が
/// あればそれ、無ければデータの置き場所の物。
fn server_exe() -> PathBuf {
    std::env::var("KASANE_LLAMA").map(PathBuf::from).unwrap_or_else(|_| {
        crate::panel::bundled("llama")
            .unwrap_or_else(|| crate::panel::dir().join("llama"))
            .join("llama-server.exe")
    })
}

/// 裏で動かすプロセス 1 つ。drop で終わらせる。
struct Proc {
    child: Child,
    job: HANDLE,
}

// HANDLE はスレッドをまたいでよい（ジョブを閉じるだけ）
unsafe impl Send for Proc {}
unsafe impl Sync for Proc {}

impl Proc {
    fn spawn(mut cmd: Command, log: &Path, what: &str) -> Result<Self, String> {
        let out = std::fs::File::create(log).map(Stdio::from).unwrap_or_else(|_| Stdio::null());
        const CREATE_NO_WINDOW: u32 = 0x0800_0000;
        let child = cmd
            .creation_flags(CREATE_NO_WINDOW)
            .stdin(Stdio::null())
            .stdout(out)
            .stderr(Stdio::null())
            .spawn()
            .map_err(|e| format!("{what} を起動できません: {e}"))?;
        let job = unsafe { tie_to_kasane(&child) };
        Ok(Self { child, job })
    }

    /// `ready` が true を返すまで待つ。プロセスが終わった・時間切れならエラー。
    fn wait_ready(&mut self, what: &str, log: &Path, mut ready: impl FnMut() -> bool) -> Result<(), String> {
        let started = Instant::now();
        loop {
            if ready() {
                return Ok(());
            }
            if let Ok(Some(status)) = self.child.try_wait() {
                return Err(format!("{what} が終了しました（{status}）。ログ: {}", log.display()));
            }
            if started.elapsed() > START_TIMEOUT {
                return Err(format!(
                    "{what} が {} 秒たっても準備できません。ログ: {}",
                    START_TIMEOUT.as_secs(),
                    log.display()
                ));
            }
            std::thread::sleep(Duration::from_millis(200));
        }
    }
}

impl Drop for Proc {
    fn drop(&mut self) {
        let _ = self.child.kill();
        let _ = self.child.wait();
        if !self.job.is_invalid() {
            unsafe {
                let _ = CloseHandle(self.job);
            }
        }
    }
}

/// GPU の llama-server。
struct Server {
    _proc: Proc,
    port: u16,
}

impl Server {
    fn start(model: &str) -> Result<Self, String> {
        let exe = server_exe();
        let port = free_port()?;
        let stem = Path::new(model).file_stem().and_then(|s| s.to_str()).unwrap_or("llama");
        let log = crate::panel::dir().join(format!("llama-server-{stem}.log"));
        let mut cmd = Command::new(&exe);
        cmd.args(["-m", model, "--port", &port.to_string(), "--host", "127.0.0.1"])
            .args(["-np", &SLOTS.to_string(), "-c", &(4096 * SLOTS).to_string()])
            // GPU（Vulkan）に全部載せる。載せられなければ CPU で動く
            .args(["--jinja", "-ngl", "99", "--no-webui", "-t", "8"])
            .current_dir(exe.parent().unwrap_or(Path::new(".")));
        let mut proc = Proc::spawn(cmd, &log, &format!("llama-server（{}）", exe.display()))?;
        proc.wait_ready("llama-server", &log, || {
            net::get_local(port, "/health").is_ok_and(|(status, body)| status == 200 && body.contains("ok"))
        })?;
        let server = Self { _proc: proc, port };
        // 1 回訳させて温めておく（最初の依頼だけ遅くならないように）
        let _ = server.chat(&hy_body("Translate the following text into Japanese:\n\nHello", "Hello", 0));
        Ok(server)
    }

    /// 1 回の会話の答え。
    fn chat(&self, body: &Value) -> Result<String, String> {
        chat(self.port, "llama-server", body)
    }
}

/// NPU の FastFlowLM（Hy-MT2-1.8B）。1 本ずつしか訳さない（並べると遅くなる）。
struct Npu {
    _proc: Proc,
    port: u16,
    one_at_a_time: Mutex<()>,
}

impl Npu {
    /// FastFlowLM とそのモデル: 配った形に足す束（exe の隣の `flm`・`flm_models`）があればそれ、無ければデータの置き場所の物。
    fn exe() -> PathBuf {
        crate::panel::bundled("flm")
            .unwrap_or_else(|| crate::panel::dir().join("flm"))
            .join("flm.exe")
    }

    fn models() -> PathBuf {
        crate::panel::bundled("flm_models").unwrap_or_else(|| crate::panel::dir().join("flm_models"))
    }

    /// FastFlowLM とモデルがあるか（NPU のドライバーは起動してみて確かめる）。
    fn available() -> bool {
        Self::exe().exists() && Self::models().join("models").join(NPU_MODEL_DIR).join(NPU_WEIGHTS).exists()
    }

    fn start() -> Result<Self, String> {
        let port = free_port()?;
        let log = crate::panel::dir().join("flm.log");
        let mut cmd = Command::new(Self::exe());
        cmd.args(["serve", NPU_MODEL, "--port", &port.to_string(), "--host", "127.0.0.1", "--quiet"])
            .env("FLM_MODEL_PATH", Self::models())
            // 起動のたびに GitHub へ新しい版を見に行くのを止める（ローカルのエンジンは、訳すときにネットに出ない）
            .env("FLM_DISABLE_UPDATE_CHECK", "1")
            .current_dir(Self::exe().parent().unwrap_or(Path::new(".")));
        let mut proc = Proc::spawn(cmd, &log, "FastFlowLM")?;
        // FastFlowLM に /health は無い。/api/version が返れば準備できている
        proc.wait_ready("FastFlowLM", &log, || net::get_local(port, "/api/version").is_ok_and(|(s, _)| s == 200))?;
        let npu = Self { _proc: proc, port, one_at_a_time: Mutex::new(()) };
        // 1 回訳させて温めておく（長く放っておいたあとの 1 件目は 2 秒かかる: 調査）
        let _ = npu.translate("Hello");
        Ok(npu)
    }

    fn translate(&self, text: &str) -> Result<String, String> {
        if text.chars().count() > NPU_MAX_CHARS {
            return Err("NPU には長すぎる文です（FastFlowLM は 1,024 トークンまで）".into());
        }
        let _one = self.one_at_a_time.lock().map_err(|_| "NPU の順番待ちが壊れました".to_string())?;
        chat(
            self.port,
            "FastFlowLM",
            &json!({
                "model": NPU_MODEL,
                "messages": [
                    { "role": "system", "content": NPU_SYSTEM },
                    { "role": "user", "content": text },
                ],
                "max_tokens": max_tokens(text),
                "temperature": 0.7, "top_p": 0.6, "top_k": 20,
            }),
        )
    }
}

/// OpenAI 互換の会話を 1 回して、答えの文を返す。
fn chat(port: u16, what: &str, body: &Value) -> Result<String, String> {
    let (status, text) = net::post_local(port, "/v1/chat/completions", &body.to_string())?;
    if status != 200 {
        return Err(format!("{what} がエラーを返しました（{status}）: {}", text.chars().take(200).collect::<String>()));
    }
    let v: Value = serde_json::from_str(&text).map_err(|e| format!("{what} の応答を読めません: {e}"))?;
    v["choices"][0]["message"]["content"]
        .as_str()
        .map(|s| s.trim().to_string())
        .ok_or_else(|| format!("{what} の応答に訳がありません"))
}

/// サーバーをジョブオブジェクトに入れる。kasane が終わる（落ちる）とジョブが閉じ、サーバーも終わる。
pub(crate) unsafe fn tie_to_kasane(child: &Child) -> HANDLE {
    let Ok(job) = CreateJobObjectW(None, None) else { return HANDLE::default() };
    let mut info = JOBOBJECT_EXTENDED_LIMIT_INFORMATION::default();
    info.BasicLimitInformation.LimitFlags = JOB_OBJECT_LIMIT_KILL_ON_JOB_CLOSE;
    let ok = SetInformationJobObject(
        job,
        JobObjectExtendedLimitInformation,
        &info as *const _ as *const std::ffi::c_void,
        std::mem::size_of::<JOBOBJECT_EXTENDED_LIMIT_INFORMATION>() as u32,
    )
    .is_ok()
        && AssignProcessToJobObject(job, HANDLE(child.as_raw_handle())).is_ok();
    if !ok {
        let _ = CloseHandle(job);
        return HANDLE::default();
    }
    job
}

/// 空いているポート（いったん開いて番号だけもらう）。
fn free_port() -> Result<u16, String> {
    let l = std::net::TcpListener::bind("127.0.0.1:0").map_err(|e| format!("ポートを取れません: {e}"))?;
    l.local_addr().map(|a| a.port()).map_err(|e| e.to_string())
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn asking_again_uses_another_seed() {
        let seeds = |again: u32| {
            let (hy, lfm) = (hy_body("Translate", "Save", again), lfm_body("Save", again));
            (hy["seed"].as_u64().unwrap(), lfm["seed"].as_u64().unwrap())
        };
        assert_eq!(seeds(0), (1, 1), "初めての文は、今までと同じ訳");
        let (first, second) = (seeds(1), seeds(2));
        assert!(first != seeds(0) && second != first && second != seeds(0), "{first:?} {second:?}");
    }

    /// 同梱の `models` に無い物は、次の所（データの置き場所）で見つける: 配った形の同梱は `local-light` だけ。
    #[test]
    fn only_english_prose_goes_to_the_english_model() {
        let long = "one two three four five six seven eight nine";
        let b = |text: &str| ReqBlock { id: 1, role: "text", text: text.into(), max: None, ctx: false, ja: None };
        assert!(english_prose(&b(long), crate::lang::Source::En));
        assert!(!english_prose(&b(long), crate::lang::Source::De));
        assert!(!english_prose(&b("Мост рухнул во время бури и мы пошли другим путём"), crate::lang::Source::Ru));
        assert!(!english_prose(&b("Open"), crate::lang::Source::En));
    }

    #[test]
    fn finds_each_model_on_its_own() {
        let root = std::env::temp_dir().join(format!("kasane-models-{}", std::process::id()));
        let (bundled, home) = (root.join("app"), root.join("home"));
        std::fs::create_dir_all(bundled.join(LIGHT_TEXT)).unwrap();
        std::fs::create_dir_all(&home).unwrap();
        std::fs::write(home.join(HY_LARGE), "").unwrap();
        let dirs = || [bundled.clone(), home.clone()];
        assert_eq!(first_with(dirs(), LIGHT_TEXT), Some(bundled.join(LIGHT_TEXT)));
        assert_eq!(first_with(dirs(), HY_LARGE), Some(home.join(HY_LARGE)));
        assert_eq!(first_with(dirs(), LFM), None);
        std::fs::remove_dir_all(root).unwrap();
    }

    #[test]
    fn detects_runaway_answers() {
        assert!(!too_long("保存しますか?", "Save changes?"));
        assert!(too_long(&"あ".repeat(200), "Save"));
        assert!(too_long("[Source Text] 保存", "Save"));
        assert!(is_local("local") && is_local("local-npu") && is_local("local-quality") && !is_local("deepl"));
        assert!(is_local("local-light"));
        let b = |role, text: &str| ReqBlock { id: 1, role, text: text.into(), max: None, ctx: false, ja: None };
        assert!(is_prose(&b("text", "The first sync can take a while if you have many files.")));
        assert!(!is_prose(&b("button", "Save changes to the current document before closing it now")));
        assert!(!is_prose(&b("line", "Your branch is ahead of 'origin/main' by 2 commits today.")));
        assert!(is_ui_label(&b("button", "Don't Save")) && is_ui_label(&b("menuitem", "Select All")));
        assert!(!is_ui_label(&b("text", "Save")) && !is_ui_label(&b("button", "Save changes before closing")));
    }

    /// 名前をそろえる試し（tl::terms。設計 docs/design-context-translation-2026-11-19.md §7・§9）。実際のゲームの文（翻訳
    /// メモリに DeepL の訳がある文）を、軽いエンジン（`KASANE_TERMS_ENGINE`: local-light（既定）か local）で 1 文 1 依頼ずつ
    /// 訳して JSON に書く（測る用。ふだんは走らない）:
    /// - A いまの訳
    /// - E アプリの用語帳（試す文を除いた、翻訳メモリの強い訳から掘る）で名前をそろえ、名前を落とした訳だけ目印で訳し直す
    ///   （`engine::translate_with_terms`。翻訳のスレッドの `serve` と同じ道）
    /// - D 低遅延の下訳の係の形（そろえるだけで、訳し直さない。A の訳から作る: 同じ訳に同じ置き換え）
    ///
    /// A と E は文ごとに順を入れ替えて交互に訳し、1 依頼の時間と、翻訳器に渡したブロックの数・入力の語片（FuguMT の
    /// SentencePiece、文末の印も）を数える。`KASANE_TERMS_NOISE=1` なら A をもう一度訳す（A2: サンプリングする LLM の揺れ）。
    /// 評価セットの画面（`KASANE_TERMS_EVALSET`、あれば）も A と E で訳す（用語帳は空: 何も変わらないはず）。
    /// `KASANE_TM=<翻訳メモリの写し> KASANE_TERMS_SET=<items.json> KASANE_TERMS_OUT=<出力> cargo test --release terms_eval -- --ignored`
    #[test]
    #[ignore]
    fn terms_eval() {
        use crate::tl::terms::{settle_names, terms_in, Glossary, Term};
        use std::collections::{BTreeMap, BTreeSet, HashMap};

        /// 翻訳器に渡したブロックの文を覚える（数える用）
        struct Counting<'a> {
            inner: &'a mut Local,
            sent: Vec<String>,
        }
        impl Engine for Counting<'_> {
            fn name(&self) -> &'static str {
                self.inner.name
            }
            fn settles_names(&self) -> bool {
                self.inner.settles_names()
            }
            fn translate(&mut self, req: &Request, on: &mut dyn FnMut(&[u32], &str, bool)) -> Result<(), Failure> {
                self.sent.extend(req.blocks.iter().filter(|b| !b.ctx).map(|b| b.text.clone()));
                self.inner.translate(req, on)
            }
        }

        let read = |k: &str| std::fs::read_to_string(std::env::var(k).unwrap()).unwrap();
        let set: Vec<Value> = serde_json::from_str(&read("KASANE_TERMS_SET")).unwrap();
        let out = std::env::var("KASANE_TERMS_OUT").unwrap();
        let name = std::env::var("KASANE_TERMS_ENGINE").unwrap_or_else(|_| "local-light".into());
        let noise = std::env::var("KASANE_TERMS_NOISE").is_ok_and(|v| v == "1");
        let tm = crate::tm::Tm::open();
        let mut engine = Local::new(&name).unwrap();
        let counter = crate::marian::Marian::open(&model(LIGHT_TEXT), 1).unwrap();
        let s = |v: &Value, k: &str| v[k].as_str().unwrap_or("").to_string();
        let held_out: HashSet<(String, String)> = set.iter().map(|i| (s(i, "app"), s(i, "src"))).collect();
        let apps: BTreeSet<String> = set.iter().map(|i| s(i, "app")).collect();
        let mut meta = serde_json::Map::new();
        let mut glossaries: HashMap<String, Glossary> = HashMap::new();
        for app in &apps {
            // 本番の掘る係と同じ段階の下限（pipeline の GLOSSARY_MIN_RANK = 3）。行を集める時間は、翻訳メモリの鍵を持つ時間
            let t = Instant::now();
            let all = tm.rows(app, 3);
            let rows_ms = t.elapsed().as_secs_f64() * 1e3;
            let rows: Vec<(String, String)> =
                all.into_iter().filter(|(src, _)| !held_out.contains(&(app.clone(), src.clone()))).collect();
            let t = Instant::now();
            let g = Glossary::mine(&rows);
            let ms = t.elapsed().as_secs_f64() * 1e3;
            meta.insert(
                app.clone(),
                json!({ "rows": rows.len(), "names": g.len(), "rows_ms": rows_ms, "mine_ms": ms, "glossary": g.entries() }),
            );
            glossaries.insert(app.clone(), g);
        }
        // 1 依頼で 1 文を訳す: 確定の訳・名前を落としたか（目印で戻せたか）・秒・渡したブロックの数・入力の語片
        let mut run = |text: &str, terms: Vec<Term>| {
            let req = Request {
                process: "eval.exe".into(),
                title: String::new(),
                kind: "game",
                blocks: vec![ReqBlock { id: 1, role: "line", text: text.to_string(), max: None, ctx: false, ja: None }],
                context: false,
                source: crate::lang::Source::En,
                terms,
                again: 0,
            };
            let mut c = Counting { inner: &mut engine, sent: Vec::new() };
            let mut got: Option<String> = None;
            let t = Instant::now();
            let lost = crate::engine::translate_with_terms(&mut c, &req, true, &mut |_, ja, draft| {
                if !draft {
                    got = Some(ja.trim().to_string());
                }
            })
            .unwrap_or_default();
            let secs = t.elapsed().as_secs_f64();
            let tokens: usize = c.sent.iter().map(|t| counter.input_tokens(t)).sum();
            let lost = lost.first().map(|(_, back)| if *back { "restored" } else { "kept" });
            (got, lost, secs, c.sent.len(), tokens)
        };
        let mut items = Vec::new();
        for (k, it) in set.iter().enumerate() {
            let (app, src) = (s(it, "app"), s(it, "src"));
            let terms = terms_in(&src, &glossaries[&app]);
            // 順を文ごとに入れ替える（温まり・裏の負荷の揺れを両方に分ける）
            let (a, e) = if k % 2 == 0 {
                let a = run(&src, Vec::new());
                (a, run(&src, terms.clone()))
            } else {
                let e = run(&src, terms.clone());
                (run(&src, Vec::new()), e)
            };
            let a2 = noise.then(|| run(&src, Vec::new()).0);
            let d = a.0.as_ref().map(|a| settle_names(&src, a, &terms).unwrap_or_else(|| a.clone()));
            items.push(json!({
                "app": app, "src": src, "deepl": s(it, "deepl"), "A": a.0, "E": e.0, "D": d, "A2": a2,
                "terms": terms.iter().map(|t| json!([t.en, t.ja])).collect::<Vec<_>>(),
                "lost": e.1, "ta": a.2, "te": e.2, "calls_a": a.3, "calls_e": e.3, "tok_a": a.4, "tok_e": e.4,
            }));
        }
        let mut evalset = serde_json::Map::new();
        if let Ok(path) = std::env::var("KASANE_TERMS_EVALSET") {
            let screens: Value = serde_json::from_str(&std::fs::read_to_string(path).unwrap()).unwrap();
            let none = Glossary::default();
            for sc in screens.as_array().unwrap() {
                let mut a = BTreeMap::new();
                let mut e = BTreeMap::new();
                for b in sc["blocks"].as_array().unwrap().iter().filter(|b| !b["ctx"].as_bool().unwrap_or(false)) {
                    let id = b["id"].as_u64().unwrap();
                    a.insert(id, run(&s(b, "text"), Vec::new()).0);
                    e.insert(id, run(&s(b, "text"), terms_in(&s(b, "text"), &none)).0);
                }
                evalset.insert(s(sc, "sid"), json!({ "A": a, "E": e }));
            }
        }
        let result = json!({ "engine": name, "meta": meta, "items": items, "evalset": evalset });
        std::fs::write(out, result.to_string()).unwrap();
    }

    /// `local-light` で評価セットを訳し、訳と時間を JSON に書く（測る用。ふだんは走らない）:
    /// `KASANE_LIGHT_EVAL=<evalset.json か paraset.json> KASANE_LIGHT_OUT=<出力> cargo test --release light_eval -- --ignored`
    /// 1 ブロックずつ訳した時間（`dt`）と、画面ごとにエンジンとして訳した時間（`total`）を書く。
    #[test]
    #[ignore]
    fn light_eval() {
        let (Ok(input), Ok(out)) = (std::env::var("KASANE_LIGHT_EVAL"), std::env::var("KASANE_LIGHT_OUT")) else {
            panic!("KASANE_LIGHT_EVAL と KASANE_LIGHT_OUT を指定してください");
        };
        let screens: Value = serde_json::from_str(&std::fs::read_to_string(input).unwrap()).unwrap();
        let started = Instant::now();
        let mut engine = Local::new("local-light").unwrap();
        let load_s = started.elapsed().as_secs_f64();
        let mut result = serde_json::Map::new();
        for s in screens.as_array().unwrap() {
            let blocks: Vec<ReqBlock> = s["blocks"]
                .as_array()
                .unwrap()
                .iter()
                .filter(|b| !b["ctx"].as_bool().unwrap_or(false))
                .map(|b| ReqBlock {
                    id: b["id"].as_u64().unwrap() as u32,
                    role: Box::leak(b["role"].as_str().unwrap().to_string().into_boxed_str()),
                    text: b["text"].as_str().unwrap().to_string(),
                    max: None,
                    ctx: false,
                    ja: None,
                })
                .collect();
            let mut rows = Vec::new();
            for b in &blocks {
                let t = Instant::now();
                let ja = engine.light.as_ref().unwrap().translate(b).unwrap();
                rows.push(json!({ "ids": [b.id], "ja": ja, "dt": t.elapsed().as_secs_f64(),
                                  "words": b.text.split_whitespace().count(), "label": is_ui_label(b) }));
            }
            let req = Request {
                process: s["app"].as_str().unwrap_or("").into(),
                title: s["title"].as_str().unwrap_or("").into(),
                kind: "desktop",
                blocks,
                context: false,
                source: crate::lang::Source::En,
                terms: Vec::new(),
                again: 0,
            };
            let t = Instant::now();
            let mut first = None;
            engine
                .translate(&req, &mut |_, _, _| {
                    first.get_or_insert(t.elapsed().as_secs_f64());
                })
                .unwrap();
            let total = t.elapsed().as_secs_f64();
            result.insert(
                s["sid"].as_str().unwrap().into(),
                json!({ "out": rows, "total": total, "first": first, "entry_times": [total] }),
            );
        }
        result.insert("_meta".into(), json!({ "load_s": load_s, "workers": LIGHT_WORKERS, "threads": LIGHT_THREADS }));
        std::fs::write(out, Value::Object(result).to_string()).unwrap();
    }
}
