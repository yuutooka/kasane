//! ローカル・軽い（`local-light`）の中身: 小さな英→日の機械翻訳のモデル（Marian の形の符号器と復号器）を、
//! ONNX Runtime の CPU で kasane の中で動かす（裏のサーバーは無い。GPU も NPU も使わない）。
//!
//! 手順（docs/handoff/translate/light/ の ort_marian.py と同じ。訳は Python の版と 1 字も違わないことを確かめた）:
//! 1. 英文を文に分け（Marian は 1 文ずつで学習している）、文ごとに SentencePiece（unigram）で切る。切り方は
//!    `source.spm` の表から自前で引く（評価セットの 212 文で SentencePiece の本物と同じ切れ目）
//! 2. 符号器（`encoder_model_quantized.onnx`）を 1 回流す
//! 3. 復号器（`decoder_model_merged_quantized.onnx`。前の計算を持ち越せる形）を 1 語ずつ流し、いちばん確からしい語を
//!    選ぶ（貪欲。ビーム探索は速さを優先して使わない）
//!
//! 置き場所: `%USERPROFILE%\.kasane\models\<モデル>\`（`KASANE_MODELS` で替えられる）に、上の 2 つの ONNX と
//! `source.spm`・`vocab.json`・`config.json`。作り方は docs/handoff/translate/light/README.md。
//! ONNX Runtime の DLL は K2 と同じ物（`ort\onnxruntime.dll`、`KASANE_ORT_DLL` で替えられる）。

use std::collections::HashMap;
use std::ffi::{c_char, c_void, CStr, CString};
use std::os::windows::ffi::OsStrExt;
use std::path::{Path, PathBuf};
use std::ptr::{null, null_mut};

use ort_sys as sys;
use unicode_normalization::UnicodeNormalization;
use windows::core::{HSTRING, PCSTR};
use windows::Win32::System::LibraryLoader::{GetProcAddress, LoadLibraryExW, LOAD_WITH_ALTERED_SEARCH_PATH};

const API_VERSION: u32 = 22;
pub const ENCODER: &str = "encoder_model_quantized.onnx";
pub const DECODER: &str = "decoder_model_merged_quantized.onnx";
/// 1 文の長さの上限（語片。Marian の位置は 512 まで）。
const MAX_SOURCE: usize = 400;
/// 訳の長さの上限（語片）。
const MAX_TARGET: usize = 256;

/// 読み込んだ翻訳器。`translate` は別のスレッドから同時に呼んでよい（ONNX Runtime のセッションは同時に流せる）。
pub struct Marian {
    api: &'static sys::OrtApi,
    env: *mut sys::OrtEnv,
    memory: *mut sys::OrtMemoryInfo,
    enc: Session,
    dec: Session,
    tok: Unigram,
    vocab: HashMap<String, i64>,
    pieces: Vec<String>,
    eos: i64,
    pad: i64,
    start: i64,
    unk: i64,
    heads: usize,
    head_dim: usize,
    /// 何を読み込んだか（記録用）
    pub about: String,
}

// 環境・セッション・メモリの情報は、別のスレッドから使ってよい
unsafe impl Send for Marian {}
unsafe impl Sync for Marian {}

struct Session {
    ptr: *mut sys::OrtSession,
    inputs: Vec<CString>,
    outputs: Vec<CString>,
}

/// ONNX Runtime の値 1 つ（drop で放す）。
struct Value {
    api: &'static sys::OrtApi,
    ptr: *mut sys::OrtValue,
}

impl Drop for Value {
    fn drop(&mut self) {
        if !self.ptr.is_null() {
            unsafe { (self.api.ReleaseValue)(self.ptr) };
        }
    }
}

fn wide(p: &Path) -> Vec<u16> {
    p.as_os_str().encode_wide().chain(std::iter::once(0)).collect()
}

unsafe fn check(api: &sys::OrtApi, status: sys::OrtStatusPtr) -> Result<(), String> {
    if status.0.is_null() {
        return Ok(());
    }
    let msg = CStr::from_ptr((api.GetErrorMessage)(status.0)).to_string_lossy().to_string();
    (api.ReleaseStatus)(status.0);
    Err(msg)
}

/// ONNX Runtime の DLL の場所（K2 と同じ）。
pub fn ort_dll() -> PathBuf {
    std::env::var_os("KASANE_ORT_DLL")
        .map(PathBuf::from)
        .or_else(|| crate::panel::bundled("ort").map(|d| d.join("onnxruntime.dll")).filter(|p| p.exists()))
        .unwrap_or_else(|| crate::panel::dir().join("ort").join("onnxruntime.dll"))
}

/// モデルのフォルダに要る物がそろっているか（無い物の名前）。
pub fn missing(dir: &Path) -> Option<PathBuf> {
    [ENCODER, DECODER, "source.spm", "vocab.json", "config.json"].iter().map(|f| dir.join(f)).find(|p| !p.exists())
}

impl Marian {
    /// `dir` のモデルを読み込む。`threads` は 1 回の計算に使うスレッドの数。
    pub fn open(dir: &Path, threads: usize) -> Result<Self, String> {
        if let Some(m) = missing(dir) {
            return Err(format!("翻訳のモデルがありません: {}", m.display()));
        }
        let dll = ort_dll();
        if !dll.exists() {
            return Err(format!("ONNX Runtime の DLL がありません: {}", dll.display()));
        }
        let read =
            |f: &str| std::fs::read(dir.join(f)).map_err(|e| format!("{} を読めません: {e}", dir.join(f).display()));
        let config: serde_json::Value =
            serde_json::from_slice(&read("config.json")?).map_err(|e| format!("config.json を読めません: {e}"))?;
        let num = |k: &str| config[k].as_i64().ok_or(format!("config.json に {k} がありません"));
        let vocab: HashMap<String, i64> =
            serde_json::from_slice(&read("vocab.json")?).map_err(|e| format!("vocab.json を読めません: {e}"))?;
        let mut pieces = vec![String::new(); vocab.values().map(|&i| i as usize + 1).max().unwrap_or(0)];
        for (p, &i) in &vocab {
            pieces[i as usize] = p.clone();
        }
        let tok = Unigram::from_model(&read("source.spm")?)?;
        let (eos, pad) = (num("eos_token_id")?, num("pad_token_id")?);
        let start = config["decoder_start_token_id"].as_i64().unwrap_or(pad);
        let heads = num("decoder_attention_heads")? as usize;
        let head_dim = num("d_model")? as usize / heads.max(1);
        let unk = vocab.get("<unk>").copied().unwrap_or(1);
        unsafe {
            let module = LoadLibraryExW(&HSTRING::from(dll.as_os_str()), None, LOAD_WITH_ALTERED_SEARCH_PATH)
                .map_err(|e| format!("{} を読めません: {e}", dll.display()))?;
            let get =
                GetProcAddress(module, PCSTR(c"OrtGetApiBase".as_ptr().cast())).ok_or("OrtGetApiBase がありません")?;
            let get: unsafe extern "system" fn() -> *const sys::OrtApiBase = std::mem::transmute(get);
            let base = &*get();
            let version = CStr::from_ptr((base.GetVersionString)()).to_string_lossy().to_string();
            let api = (base.GetApi)(API_VERSION);
            if api.is_null() {
                return Err(format!("ONNX Runtime {version} は API {API_VERSION} を持っていません"));
            }
            let api: &'static sys::OrtApi = &*api;
            let mut env = null_mut();
            // 環境はプロセスに 1 つ（K2 が先に作っていれば同じ物が返る）
            check(api, (api.CreateEnv)(sys::OrtLoggingLevel::ORT_LOGGING_LEVEL_ERROR, c"kasane".as_ptr(), &mut env))?;
            let mut memory = null_mut();
            if let Err(e) = check(
                api,
                (api.CreateCpuMemoryInfo)(
                    sys::OrtAllocatorType::OrtArenaAllocator,
                    sys::OrtMemType::OrtMemTypeDefault,
                    &mut memory,
                ),
            ) {
                (api.ReleaseEnv)(env);
                return Err(e);
            }
            let blank = || Session { ptr: null_mut(), inputs: Vec::new(), outputs: Vec::new() };
            let mut m = Marian {
                api,
                env,
                memory,
                enc: blank(),
                dec: blank(),
                tok,
                vocab,
                pieces,
                eos,
                pad,
                start,
                unk,
                heads,
                head_dim,
                about: String::new(),
            };
            m.enc = m.session(&dir.join(ENCODER), threads)?;
            m.dec = m.session(&dir.join(DECODER), threads)?;
            for need in ["input_ids", "encoder_hidden_states", "use_cache_branch"] {
                if !m.dec.inputs.iter().any(|n| n.to_bytes() == need.as_bytes()) {
                    return Err(format!(
                        "復号器に {need} の入力がありません（前の計算を持ち越せる形の ONNX が要ります）"
                    ));
                }
            }
            m.about = format!(
                "{}（ONNX Runtime {version} の CPU、{threads} スレッド）",
                dir.file_name().unwrap_or_default().to_string_lossy()
            );
            Ok(m)
        }
    }

    unsafe fn session(&self, path: &Path, threads: usize) -> Result<Session, String> {
        let api = self.api;
        let mut so = null_mut();
        check(api, (api.CreateSessionOptions)(&mut so))?;
        let made = (|| {
            check(api, (api.SetIntraOpNumThreads)(so, threads.max(1) as i32))?;
            check(api, (api.SetInterOpNumThreads)(so, 1))?;
            check(api, (api.SetSessionGraphOptimizationLevel)(so, sys::GraphOptimizationLevel::ORT_ENABLE_ALL))?;
            // 訳し終えたあとにスレッドが CPU を回し続けない（ゲームの邪魔をしない。回すと札が 15% 速いが、待つ間も CPU を使う）
            check(api, (api.AddSessionConfigEntry)(so, c"session.intra_op.allow_spinning".as_ptr(), c"0".as_ptr()))?;
            let mut s = null_mut();
            check(api, (api.CreateSession)(self.env, wide(path).as_ptr(), so, &mut s))?;
            Ok::<_, String>(s)
        })();
        (api.ReleaseSessionOptions)(so);
        let ptr = made.map_err(|e| format!("{} を読み込めません: {e}", path.display()))?;
        let mut session = Session { ptr, inputs: Vec::new(), outputs: Vec::new() };
        let mut alloc = null_mut();
        check(api, (api.GetAllocatorWithDefaultOptions)(&mut alloc))?;
        for input in [true, false] {
            let mut n = 0usize;
            if input {
                check(api, (api.SessionGetInputCount)(ptr, &mut n))?;
            } else {
                check(api, (api.SessionGetOutputCount)(ptr, &mut n))?;
            }
            for i in 0..n {
                let mut p = null_mut();
                if input {
                    check(api, (api.SessionGetInputName)(ptr, i, alloc, &mut p))?;
                } else {
                    check(api, (api.SessionGetOutputName)(ptr, i, alloc, &mut p))?;
                }
                let name = CStr::from_ptr(p).to_owned();
                let _ = check(api, (api.AllocatorFree)(alloc, p as *mut c_void));
                if input { &mut session.inputs } else { &mut session.outputs }.push(name);
            }
        }
        Ok(session)
    }

    /// `data` を指す値（`data` は値より長く生きていること）。
    unsafe fn tensor<T>(
        &self,
        data: &mut [T],
        shape: &[i64],
        kind: sys::ONNXTensorElementDataType,
    ) -> Result<Value, String> {
        let mut v = null_mut();
        check(
            self.api,
            (self.api.CreateTensorWithDataAsOrtValue)(
                self.memory,
                data.as_mut_ptr() as *mut c_void,
                std::mem::size_of_val(data),
                shape.as_ptr(),
                shape.len(),
                kind,
                &mut v,
            ),
        )?;
        Ok(Value { api: self.api, ptr: v })
    }

    /// セッションを流す。`inputs` はセッションの入力の順。出力は全部返す。
    unsafe fn run(&self, s: &Session, inputs: &[*const sys::OrtValue]) -> Result<Vec<Value>, String> {
        let names: Vec<*const c_char> = s.inputs.iter().map(|n| n.as_ptr()).collect();
        let outs: Vec<*const c_char> = s.outputs.iter().map(|n| n.as_ptr()).collect();
        let mut values = vec![null_mut::<sys::OrtValue>(); outs.len()];
        check(
            self.api,
            (self.api.Run)(
                s.ptr,
                null(),
                names.as_ptr(),
                inputs.as_ptr(),
                inputs.len(),
                outs.as_ptr(),
                outs.len(),
                values.as_mut_ptr(),
            ),
        )?;
        Ok(values.into_iter().map(|ptr| Value { api: self.api, ptr }).collect())
    }

    /// ブロック `text` を訳すとき翻訳器に渡す語片の数（文ごとの文末の印も。`translate` と同じに分ける。測る用）。
    #[cfg(test)]
    pub fn input_tokens(&self, text: &str) -> usize {
        let body = text.split_once('\t').map_or(text, |(b, _)| b);
        sentences(body).into_iter().filter(|s| !s.is_empty()).map(|s| self.ids(s).len()).sum()
    }

    /// 語片の番号（文末の印つき）。
    fn ids(&self, sentence: &str) -> Vec<i64> {
        let mut ids: Vec<i64> =
            self.tok.encode(sentence).iter().map(|p| self.vocab.get(p.as_str()).copied().unwrap_or(self.unk)).collect();
        ids.truncate(MAX_SOURCE);
        ids.push(self.eos);
        ids
    }

    fn detok(&self, ids: &[i64]) -> String {
        let s: String = ids
            .iter()
            .filter(|&&i| i != self.eos && i != self.pad && i != self.unk)
            .filter_map(|&i| self.pieces.get(i as usize))
            .map(String::as_str)
            .collect();
        despace(s.replace('\u{2581}', " ").trim())
    }

    /// 1 文を訳す（貪欲）。
    pub fn translate_sentence(&self, sentence: &str) -> Result<String, String> {
        use sys::ONNXTensorElementDataType as T;
        let mut src = self.ids(sentence);
        let n = src.len();
        let mut mask = vec![1i64; n];
        unsafe {
            let ids_v = self.tensor(&mut src, &[1, n as i64], T::ONNX_TENSOR_ELEMENT_DATA_TYPE_INT64)?;
            let mask_v = self.tensor(&mut mask, &[1, n as i64], T::ONNX_TENSOR_ELEMENT_DATA_TYPE_INT64)?;
            let enc_in: Vec<*const sys::OrtValue> = self
                .enc
                .inputs
                .iter()
                .map(|name| match name.to_bytes() {
                    b"input_ids" => Ok(ids_v.ptr as *const _),
                    b"attention_mask" => Ok(mask_v.ptr as *const _),
                    other => Err(format!("符号器の知らない入力: {}", String::from_utf8_lossy(other))),
                })
                .collect::<Result<_, _>>()?;
            let hidden = self.run(&self.enc, &enc_in)?.into_iter().next().ok_or("符号器の出力がありません")?;
            // 前の計算（past_key_values.*）。最初の 1 歩は長さ 0 の物を渡す（use_cache_branch = false なので使われない）
            let mut empty = [0f32; 1];
            let zero_shape = [1, self.heads as i64, 0, self.head_dim as i64];
            let mut past: Vec<Option<Value>> = Vec::new();
            for name in &self.dec.inputs {
                past.push(if name.to_bytes().starts_with(b"past_key_values.") {
                    let mut v = null_mut();
                    check(
                        self.api,
                        (self.api.CreateTensorWithDataAsOrtValue)(
                            self.memory,
                            empty.as_mut_ptr() as *mut c_void,
                            0,
                            zero_shape.as_ptr(),
                            4,
                            T::ONNX_TENSOR_ELEMENT_DATA_TYPE_FLOAT,
                            &mut v,
                        ),
                    )?;
                    Some(Value { api: self.api, ptr: v })
                } else {
                    None
                });
            }
            // 出力 present.* → 次の歩の入力 past_key_values.* の場所
            let carry: Vec<Option<(usize, bool)>> = self
                .dec
                .outputs
                .iter()
                .map(|o| {
                    let o = o.to_string_lossy();
                    let want = o.strip_prefix("present.").map(|rest| format!("past_key_values.{rest}"))?;
                    let at = self.dec.inputs.iter().position(|i| i.to_bytes() == want.as_bytes())?;
                    Some((at, want.contains(".encoder.")))
                })
                .collect();
            let logits_at = self
                .dec
                .outputs
                .iter()
                .position(|o| o.to_bytes() == b"logits")
                .ok_or("復号器に logits がありません")?;
            let mut out: Vec<i64> = Vec::new();
            let mut cur = [self.start];
            let max = (3 * n + 16).min(MAX_TARGET);
            for step in 0..max {
                let mut use_cache = [step > 0];
                let cur_v = self.tensor(&mut cur, &[1, 1], T::ONNX_TENSOR_ELEMENT_DATA_TYPE_INT64)?;
                let cache_v = self.tensor(&mut use_cache, &[1], T::ONNX_TENSOR_ELEMENT_DATA_TYPE_BOOL)?;
                let inputs: Vec<*const sys::OrtValue> = self
                    .dec
                    .inputs
                    .iter()
                    .zip(&past)
                    .map(|(name, p)| match (name.to_bytes(), p) {
                        (_, Some(v)) => Ok(v.ptr as *const _),
                        (b"input_ids", _) => Ok(cur_v.ptr as *const _),
                        (b"encoder_attention_mask", _) => Ok(mask_v.ptr as *const _),
                        (b"encoder_hidden_states", _) => Ok(hidden.ptr as *const _),
                        (b"use_cache_branch", _) => Ok(cache_v.ptr as *const _),
                        (other, _) => Err(format!("復号器の知らない入力: {}", String::from_utf8_lossy(other))),
                    })
                    .collect::<Result<_, _>>()?;
                let mut outs = self.run(&self.dec, &inputs)?;
                let next = self.argmax(&outs[logits_at])?;
                // 復号器の前の計算は毎歩差し替え、符号器の分（文ごとに同じ）は最初の歩の物を持ち続ける
                for (i, c) in carry.iter().enumerate() {
                    if let Some((at, encoder)) = *c {
                        if step == 0 || !encoder {
                            past[at] = Some(std::mem::replace(&mut outs[i], Value { api: self.api, ptr: null_mut() }));
                        }
                    }
                }
                if next == self.eos {
                    break;
                }
                out.push(next);
                cur = [next];
            }
            Ok(self.detok(&out))
        }
    }

    /// 最後の位置のいちばん確からしい語（埋め草は選ばない）。
    unsafe fn argmax(&self, logits: &Value) -> Result<i64, String> {
        let api = self.api;
        let mut info = null_mut();
        check(api, (api.GetTensorTypeAndShape)(logits.ptr, &mut info))?;
        let mut count = 0usize;
        let r = check(api, (api.GetTensorShapeElementCount)(info, &mut count));
        (api.ReleaseTensorTypeAndShapeInfo)(info);
        r?;
        let vocab = self.pieces.len().max(1);
        if count < vocab {
            return Err(format!("復号器の出力の大きさが {count}"));
        }
        let mut data = null_mut();
        check(api, (api.GetTensorMutableData)(logits.ptr, &mut data))?;
        let all = std::slice::from_raw_parts(data as *const f32, count);
        let last = &all[count - vocab..];
        let mut best = (f32::NEG_INFINITY, self.eos);
        for (i, &v) in last.iter().enumerate() {
            if i as i64 != self.pad && v > best.0 {
                best = (v, i as i64);
            }
        }
        Ok(best.1)
    }

    /// 画面の 1 ブロックを訳す: 文に分けて 1 文ずつ訳し、つなぐ。タブの後ろ（メニューのショートカット）は訳さずに残す。
    pub fn translate(&self, text: &str) -> Result<String, String> {
        let (body, tail) = match text.split_once('\t') {
            Some((b, t)) => (b, Some(t)),
            None => (text, None),
        };
        let mut ja = String::new();
        for s in sentences(body).into_iter().filter(|s| !s.is_empty()) {
            ja.push_str(&self.translate_sentence(s)?);
        }
        if let Some(t) = tail {
            ja.push('\t');
            ja.push_str(t);
        }
        Ok(ja)
    }
}

impl Drop for Marian {
    fn drop(&mut self) {
        unsafe {
            for s in [&self.enc, &self.dec] {
                if !s.ptr.is_null() {
                    (self.api.ReleaseSession)(s.ptr);
                }
            }
            if !self.memory.is_null() {
                (self.api.ReleaseMemoryInfo)(self.memory);
            }
            if !self.env.is_null() {
                (self.api.ReleaseEnv)(self.env);
            }
        }
    }
}

/// 和文の字どうしの間の空白を消す（opus-mt は分かち書きの和文で学習していて「新しい 電池 の」と返す）。
/// 英字・数字の隣の空白は残す（「Ctrl+P キー」「2 コミット」）。
pub fn despace(s: &str) -> String {
    fn ja(c: char) -> bool {
        matches!(c, '\u{3000}'..='\u{303f}' | '\u{3040}'..='\u{30ff}' | '\u{31f0}'..='\u{31ff}' | '\u{3400}'..='\u{4dbf}'
            | '\u{4e00}'..='\u{9fff}' | '\u{ff00}'..='\u{ffef}')
    }
    let chars: Vec<char> = s.chars().collect();
    let mut out = String::with_capacity(s.len());
    let mut i = 0;
    while i < chars.len() {
        if chars[i] == ' ' && i > 0 && ja(chars[i - 1]) {
            let mut j = i;
            while j < chars.len() && chars[j] == ' ' {
                j += 1;
            }
            if j < chars.len() && ja(chars[j]) {
                i = j;
                continue;
            }
        }
        out.push(chars[i]);
        i += 1;
    }
    out
}

/// 文に分ける（`.` `!` `?` のあとに空白と、大文字・引用符・括弧で始まる次の文）。
pub fn sentences(text: &str) -> Vec<&str> {
    let mut out = Vec::new();
    let mut start = 0;
    let chars: Vec<(usize, char)> = text.char_indices().collect();
    for (k, &(_, c)) in chars.iter().enumerate() {
        if !matches!(c, '.' | '!' | '?') {
            continue;
        }
        let Some(&(sp, s)) = chars.get(k + 1) else { continue };
        if !s.is_whitespace() {
            continue;
        }
        let next = chars[k + 1..].iter().find(|(_, c)| !c.is_whitespace());
        if let Some(&(j, n)) = next {
            if n.is_ascii_uppercase() || matches!(n, '"' | '\'' | '(' | '[') {
                let part = text[start..sp].trim();
                if !part.is_empty() {
                    out.push(part);
                }
                start = j;
            }
        }
    }
    let last = text[start..].trim();
    if !last.is_empty() || out.is_empty() {
        out.push(last);
    }
    out
}

/// SentencePiece（unigram）の切り方: NFKC にそろえ、空白を ▁ にして頭にも ▁ を付け、語片の点数の和が最大になるように切る。
struct Unigram {
    pieces: HashMap<String, f32>,
    /// いちばん長い語片の字数
    longest: usize,
    unk_score: f32,
}

impl Unigram {
    /// `.spm`（ModelProto。1 番の欄が語片 {1: 文字, 2: 点数, 3: 種類}）から作る。
    fn from_model(b: &[u8]) -> Result<Self, String> {
        let mut pieces = HashMap::new();
        for (field, piece) in proto_fields(b) {
            if field != 1 {
                continue;
            }
            let (mut text, mut score, mut kind) = (None, 0f32, 1u64);
            for (f, v) in proto_fields(piece) {
                match f {
                    1 => text = std::str::from_utf8(v).ok(),
                    2 if v.len() == 4 => score = f32::from_le_bytes([v[0], v[1], v[2], v[3]]),
                    3 => kind = v.first().copied().unwrap_or(1) as u64,
                    _ => {}
                }
            }
            // NORMAL（1）と USER_DEFINED（4）だけを切り方に使う（<unk>・<s>・</s> は使わない）
            if let (Some(t), 1 | 4) = (text, kind) {
                pieces.insert(t.to_string(), score);
            }
        }
        if pieces.is_empty() {
            return Err("source.spm に語片がありません".into());
        }
        let longest = pieces.keys().map(|p| p.chars().count()).max().unwrap_or(1);
        let unk_score = pieces.values().copied().fold(f32::INFINITY, f32::min) - 10.0;
        Ok(Self { pieces, longest, unk_score })
    }

    fn encode(&self, text: &str) -> Vec<String> {
        let norm: String = text.nfkc().collect();
        let joined = norm.split_whitespace().collect::<Vec<_>>().join("\u{2581}");
        let s = format!("\u{2581}{joined}");
        let bounds: Vec<usize> = s.char_indices().map(|(i, _)| i).chain(std::iter::once(s.len())).collect();
        let n = bounds.len() - 1;
        // best[j] = (j 字目までの最大の点数, 最後の語片の始まり)
        let mut best = vec![(f32::NEG_INFINITY, 0usize); n + 1];
        best[0].0 = 0.0;
        for i in 0..n {
            let here = best[i].0;
            if here == f32::NEG_INFINITY {
                continue;
            }
            for l in 1..=self.longest.min(n - i) {
                if let Some(&sc) = self.pieces.get(&s[bounds[i]..bounds[i + l]]) {
                    if here + sc > best[i + l].0 {
                        best[i + l] = (here + sc, i);
                    }
                }
            }
            // 1 字の語片が無い所は、その 1 字を <unk> にする道も作る（SentencePiece と同じ。点数は最低より 10 低い）
            if !self.pieces.contains_key(&s[bounds[i]..bounds[i + 1]]) {
                let v = here + self.unk_score;
                if v > best[i + 1].0 {
                    best[i + 1] = (v, i);
                }
            }
        }
        let mut out = Vec::new();
        let mut j = n;
        while j > 0 {
            let i = best[j].1;
            out.push(s[bounds[i]..bounds[j]].to_string());
            j = i;
        }
        out.reverse();
        out
    }
}

/// protobuf の 1 段の欄（番号, 中身）。長さつきの欄は中身、varint は値のバイト列、固定長はそのバイト列。
fn proto_fields(b: &[u8]) -> Vec<(u64, &[u8])> {
    fn varint(b: &[u8], i: &mut usize) -> Option<u64> {
        let (mut v, mut shift) = (0u64, 0);
        loop {
            let c = *b.get(*i)?;
            *i += 1;
            v |= ((c & 0x7f) as u64) << shift;
            if c < 0x80 {
                return Some(v);
            }
            shift += 7;
            if shift > 63 {
                return None;
            }
        }
    }
    let mut out = Vec::new();
    let mut i = 0;
    while i < b.len() {
        let Some(key) = varint(b, &mut i) else { break };
        let (field, wire) = (key >> 3, key & 7);
        let start = i;
        match wire {
            0 => {
                // 値は varint のバイト列のまま返す（使うのは種類などの小さい数だけ）
                if varint(b, &mut i).is_none() {
                    break;
                }
                out.push((field, &b[start..i]));
            }
            1 => {
                i += 8;
                if i > b.len() {
                    break;
                }
                out.push((field, &b[start..i]));
            }
            2 => {
                let Some(len) = varint(b, &mut i) else { break };
                let end = i + len as usize;
                if end > b.len() {
                    break;
                }
                out.push((field, &b[i..end]));
                i = end;
            }
            5 => {
                i += 4;
                if i > b.len() {
                    break;
                }
                out.push((field, &b[start..i]));
            }
            _ => break,
        }
    }
    out
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn paragraphs_are_split_into_sentences() {
        assert_eq!(sentences("Save"), vec!["Save"]);
        assert_eq!(sentences("Done. Next time, try again!  OK?"), vec!["Done.", "Next time, try again!", "OK?"]);
        // 略語や小文字で始まる続きは切らない
        assert_eq!(sentences("Use e.g. this one."), vec!["Use e.g. this one."]);
        assert_eq!(sentences("Version 2.0 is out."), vec!["Version 2.0 is out."]);
        assert_eq!(sentences(""), vec![""]);
    }

    #[test]
    fn spaces_between_japanese_are_removed() {
        assert_eq!(despace("新しい 電池 の デザイン"), "新しい電池のデザイン");
        assert_eq!(despace("印刷... Ctrl+P キー"), "印刷... Ctrl+P キー");
        assert_eq!(despace("ブランチは 2 コミット 先"), "ブランチは 2 コミット先");
        assert_eq!(despace("  "), "  ");
    }

    #[test]
    fn unigram_picks_the_best_scoring_pieces() {
        // 語片 {▁Sa, ve, ▁Save, ▁, S, a, v, e} の小さな表を protobuf で作る
        let piece = |t: &str, score: f32| {
            let mut p = vec![0x0a, t.len() as u8];
            p.extend(t.bytes());
            p.push(0x15);
            p.extend(score.to_le_bytes());
            p.extend([0x18, 0x01]);
            let mut e = vec![0x0a, p.len() as u8];
            e.extend(p);
            e
        };
        let mut model = Vec::new();
        for (t, s) in [
            ("▁Sa", -3.0),
            ("ve", -3.0),
            ("▁Save", -4.0),
            ("▁", -2.0),
            ("S", -5.0),
            ("a", -5.0),
            ("v", -5.0),
            ("e", -5.0),
        ] {
            model.extend(piece(t, s));
        }
        let u = Unigram::from_model(&model).unwrap();
        assert_eq!(u.encode("Save"), vec!["▁Save"]);
        assert_eq!(u.encode("Save  Save"), vec!["▁Save", "▁Save"]);
        // 表に無い字は 1 字ずつ
        assert_eq!(u.encode("Sx"), vec!["▁", "S", "x"]);
    }
}
