//! 幹（K2）を NPU で動かす（M8）。ONNX Runtime の C API を、kasane が自分で読み込んだ DLL から使う。
//! 手順は docs/handoff/model/npu_run.py と同じ（coordination 2026-10-29 の答えの 4）:
//! 1. VitisAI の EP の DLL の場所を探す（Windows ML が入れる AMD NPU の EP のパッケージ。版が上がると場所が変わる）
//! 2. EP を登録する（`RegisterExecutionProviderLibrary`）
//! 3. セッションの設定: VitisAI の device を足し（設定は空）、CPU への逃がしを切る（全部 NPU に載らなければ失敗する）
//! 4. 初回だけ NPU 向けにコンパイルして EPContext に保存する（8 秒ほど）。以後はそこから作る（0.3 秒ほど）
//! 5. 1 タイルを流す: 入力 "image" [1, 3, 高さ, 幅]。float の版は RGB を 255 で割った物、uint8 の版は RGB の 0〜255
//!    （大きさと型はモデルから読む。同じ重みで 320x192・640x352・1280x704 の版がある）
//!
//! 置き場所（`%USERPROFILE%\.kasane\`）:
//! - `ort\onnxruntime.dll`・`ort\DirectML.dll`: pip の onnxruntime-windowsml 1.25.2 の物（`KASANE_ORT_DLL` で替えられる）
//! - `k2\<モデル>.onnx`: 幹。EPContext は同じフォルダに `<モデル>_<EP の版>_<モデルの指紋>_ctx.onnx`
//!   （EP の版が上がったとき・同じ名前のモデルが差し替わったときは作り直し、そのモデルの前の物は消す）
//! - EP の DLL は `KASANE_VITISAI_EP` で決め打ちできる（無ければパッケージから探す）

use std::ffi::{c_char, c_void, CStr, CString};
use std::marker::PhantomData;
use std::os::windows::ffi::OsStrExt;
use std::path::{Path, PathBuf};
use std::ptr::{null, null_mut};

use ort_sys as sys;
use windows::core::{HSTRING, PCSTR};
use windows::Win32::System::LibraryLoader::{GetProcAddress, LoadLibraryExW, LOAD_WITH_ALTERED_SEARCH_PATH};

const EP: &str = "VitisAIExecutionProvider";
/// 使う C API の版（EP の device・コンパイルの API は 1.22 から）。
const API_VERSION: u32 = 22;
/// モデルの入力の形（[1, c, h, w]。K2・R1 は c = 3、W1 は 3 フレームで 9）と型。
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct Shape {
    pub c: usize,
    pub w: usize,
    pub h: usize,
    /// uint8（RGB の 0〜255）。違えば float（÷255）
    pub u8: bool,
}

/// 1 タイルの入力（`Shape` の型に合わせる。並びは [c, h, w]）。
pub enum Input<'a> {
    F32(&'a mut [f32]),
    U8(&'a mut [u8]),
}

/// 読み込んだモデル 1 つ。
pub struct Model {
    session: Session<'static>,
    ctx: PathBuf,
    pub shape: Shape,
    /// ファイルの名前（記録用）
    pub name: String,
    /// 開いたときに測った 1 回の時間（ms、中央値）。タイルの大きさを選ぶのに使う
    pub ms: f32,
    /// 縦の比（metadata の `kasane.font_ratios`。無ければ標準）
    pub ratios: super::decode::FontRatios,
    /// 元の ONNX の metadata（`kasane.model` = `reader` なら R1 など）
    pub meta: Vec<(String, String)>,
}

impl Model {
    /// metadata の値。
    pub fn meta(&self, key: &str) -> Option<&str> {
        meta_of(&self.meta, key)
    }

    /// 字を読むモデル（R1）か。
    pub fn is_reader(&self) -> bool {
        self.meta("kasane.model") == Some("reader")
    }

    /// 見る係（W1）か。
    pub fn is_watcher(&self) -> bool {
        self.meta("kasane.model") == Some("watcher")
    }

    /// 幹（K2）か（R1・W1 でない物）。
    pub fn is_trunk(&self) -> bool {
        !self.is_reader() && !self.is_watcher()
    }

    /// 最初の出力の名前（K2 は `text`、R1 は `logits`、W1 は `cells`）。
    pub fn output(&self) -> &str {
        self.session.output.to_str().unwrap_or("")
    }

    /// 検出器が使う中身（セッションを除いた物）。
    pub fn info(&self) -> Info {
        Info::new(self.shape, self.ms, self.meta.clone())
    }
}

fn meta_of<'a>(meta: &'a [(String, String)], key: &str) -> Option<&'a str> {
    meta.iter().find(|(k, _)| k == key).map(|(_, v)| v.as_str())
}

/// 縦の比（metadata の `kasane.font_ratios`。無ければ標準）。
fn ratios_of(meta: &[(String, String)]) -> super::decode::FontRatios {
    meta_of(meta, "kasane.font_ratios")
        .and_then(|v| serde_json::from_str::<serde_json::Value>(v).ok())
        .map(|v| super::decode::FontRatios::from_json(&v))
        .unwrap_or_default()
}

/// 読み込んだモデルの、検出器が使う中身（`Model` からセッションを除いた物）。NPU を子のプロセスで動かすとき
/// （host.rs）は、子から受け取る。
#[derive(Clone, Debug)]
pub struct Info {
    pub shape: Shape,
    /// 開いたときに測った 1 回の時間（ms、中央値）
    pub ms: f32,
    pub ratios: super::decode::FontRatios,
    pub meta: Vec<(String, String)>,
}

impl Info {
    pub fn new(shape: Shape, ms: f32, meta: Vec<(String, String)>) -> Self {
        Self { shape, ms, ratios: ratios_of(&meta), meta }
    }

    /// metadata の値。
    pub fn meta(&self, key: &str) -> Option<&str> {
        meta_of(&self.meta, key)
    }

    /// 字を読むモデル（R1）か。
    pub fn is_reader(&self) -> bool {
        self.meta("kasane.model") == Some("reader")
    }

    /// 見る係（W1）か。
    pub fn is_watcher(&self) -> bool {
        self.meta("kasane.model") == Some("watcher")
    }

    /// 幹（K2）か（R1・W1 でない物）。
    pub fn is_trunk(&self) -> bool {
        !self.is_reader() && !self.is_watcher()
    }
}

/// 出力の 1 つ（先頭の次元 1 を除いた [ch, 高さ, 幅] の並び）。
pub struct Tensor {
    pub c: usize,
    pub h: usize,
    pub w: usize,
    pub data: Vec<f32>,
}

/// 出力の 1 つを借りて見る物（ORT の出力や共有の置き場の中を、写さずに読む）。
#[derive(Clone, Copy)]
pub struct View<'a> {
    pub c: usize,
    pub h: usize,
    pub w: usize,
    pub data: &'a [f32],
}

impl View<'_> {
    pub fn to_tensor(&self) -> Tensor {
        Tensor { c: self.c, h: self.h, w: self.w, data: self.data.to_vec() }
    }
}

impl Tensor {
    #[cfg(test)]
    pub fn view(&self) -> View<'_> {
        View { c: self.c, h: self.h, w: self.w, data: &self.data }
    }
}

/// ONNX Runtime の環境（EP を登録した物）と、読み込んだ K2 のモデル。
pub struct Npu {
    api: &'static sys::OrtApi,
    env: *mut sys::OrtEnv,
    /// 環境より先に片付ける（Drop で空にする）
    models: Vec<Model>,
    ep_version: String,
    /// 何を読み込んだか（記録用）
    pub about: String,
}

/// K2 のセッション 1 つ（同じ環境に、いくつでも作れる）。
pub struct Session<'a> {
    api: &'static sys::OrtApi,
    session: *mut sys::OrtSession,
    memory: *mut sys::OrtMemoryInfo,
    shape: Shape,
    /// 入力の名前（K2 は `image`、R1 は `line`）と、最初の出力の名前
    input: CString,
    output: CString,
    _env: PhantomData<&'a Npu>,
}

// ONNX Runtime の環境とセッションは、別のスレッドから使ってよい（1 つのセッションの Run を同時に呼ばない）
unsafe impl Send for Npu {}
unsafe impl Send for Session<'_> {}

/// モデルのファイルの指紋（FNV-1a の 64 ビットの上半分。EPContext の名前に入れる）。
fn fingerprint(bytes: &[u8]) -> String {
    let h = bytes.iter().fold(0xcbf2_9ce4_8422_2325u64, |h, &b| (h ^ b as u64).wrapping_mul(0x0000_0100_0000_01b3));
    format!("{:08x}", h >> 32)
}

/// `name` が、モデル `stem` の EPContext（`<stem>_<EP の版>_<指紋 8 字>_ctx.onnx`）か。
/// 名前の頭が同じ別のモデル（`k2_v2_int8` と `k2_v2_int8_u8`）の物は違う。
fn is_ctx_of(name: &str, stem: &str) -> bool {
    let Some(rest) = name.strip_prefix(stem).and_then(|r| r.strip_prefix('_')) else { return false };
    let parts: Vec<&str> = rest.split('_').collect();
    parts.len() == 3 && parts[1].len() == 8 && parts[1].chars().all(|c| c.is_ascii_hexdigit()) && parts[2] == "ctx.onnx"
}

/// ONNX のファイル（ModelProto）の metadata_props（14 番の欄。key = 1、value = 2）を、protobuf の一番上の段だけ読んで返す。
/// EPContext に替えたファイルには元の metadata が残らないので、元のファイルから読む。
fn onnx_metadata(b: &[u8]) -> Vec<(String, String)> {
    fn varint(b: &[u8], i: &mut usize) -> Option<u64> {
        let (mut v, mut shift) = (0u64, 0);
        loop {
            let c = *b.get(*i)?;
            *i += 1;
            v |= u64::from(c & 0x7f) << shift;
            if c & 0x80 == 0 {
                return Some(v);
            }
            shift += 7;
            if shift > 63 {
                return None;
            }
        }
    }
    // 長さつきの欄を (番号, 中身) の並びにする（ほかの型は飛ばす）
    fn fields(b: &[u8]) -> Vec<(u64, &[u8])> {
        let (mut out, mut i) = (Vec::new(), 0);
        while i < b.len() {
            let Some(tag) = varint(b, &mut i) else { break };
            match tag & 7 {
                0 => {
                    if varint(b, &mut i).is_none() {
                        break;
                    }
                }
                1 => i += 8,
                5 => i += 4,
                2 => {
                    let Some(n) = varint(b, &mut i) else { break };
                    let Some(body) = b.get(i..i + n as usize) else { break };
                    out.push((tag >> 3, body));
                    i += n as usize;
                }
                _ => break,
            }
        }
        out
    }
    fields(b)
        .into_iter()
        .filter(|(f, _)| *f == 14)
        .map(|(_, entry)| {
            let kv = fields(entry);
            let get = |n| kv.iter().find(|(f, _)| *f == n).map(|(_, v)| String::from_utf8_lossy(v).to_string());
            (get(1).unwrap_or_default(), get(2).unwrap_or_default())
        })
        .collect()
}

fn wide(p: &Path) -> Vec<u16> {
    p.as_os_str().encode_wide().chain(std::iter::once(0)).collect()
}

impl Npu {
    /// DLL を読み、EP を登録し、`models` のセッションを作る（初回はモデルごとに EPContext へのコンパイルで 20 秒ほど）。
    /// 読み込めないモデルは飛ばす（1 つも読み込めなければ失敗）。
    pub fn open(models: &[PathBuf]) -> Result<Self, String> {
        let dll = crate::marian::ort_dll();
        if !dll.exists() {
            return Err(format!("ONNX Runtime の DLL がありません: {}", dll.display()));
        }
        if models.is_empty() {
            return Err("K2 のモデルがありません".into());
        }
        let (ep_dll, ep_version) = find_vitisai()?;
        unsafe {
            // 同じフォルダの DirectML.dll も、この DLL の場所から探させる（System32 などの別の物を読まない）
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
            let mut npu =
                Npu { api, env: null_mut(), models: Vec::new(), ep_version: ep_version.clone(), about: String::new() };
            check(
                api,
                (api.CreateEnv)(sys::OrtLoggingLevel::ORT_LOGGING_LEVEL_ERROR, c"kasane".as_ptr(), &mut npu.env),
            )?;
            let name = CString::new(EP).unwrap();
            check(api, (api.RegisterExecutionProviderLibrary)(npu.env, name.as_ptr(), wide(&ep_dll).as_ptr()))
                .map_err(|e| format!("NPU の EP を登録できません（{}）: {e}", ep_dll.display()))?;
            let mut loaded = Vec::new();
            let mut errors = Vec::new();
            for model in models {
                match npu.load(model) {
                    Ok((m, compiled)) => {
                        let s = m.shape;
                        let ratios = if m.ratios == super::decode::FontRatios::default() {
                            String::new()
                        } else {
                            format!(" ラテンの上 {:.2}", m.ratios.latin.0)
                        };
                        loaded.push(format!(
                            "{} {}x{}{}{ratios} {:.1} ms{}",
                            m.name,
                            s.w,
                            s.h,
                            if s.u8 { " uint8" } else { "" },
                            m.ms,
                            if compiled { "（いまコンパイルした）" } else { "" }
                        ));
                        npu.models.push(m);
                    }
                    Err(e) => errors.push(format!("{}: {e}", model.display())),
                }
            }
            if npu.models.is_empty() {
                return Err(errors.join("。"));
            }
            for e in &errors {
                eprintln!("K2 のモデルを読み込めません（飛ばす）: {e}");
            }
            npu.about = format!("ONNX Runtime {version}、EP {ep_version}、{}", loaded.join("・"));
            Ok(npu)
        }
    }

    /// モデル 1 つを読み込む（EPContext が無ければコンパイルする）。1 回の時間も測る。戻り値の 2 つ目はコンパイルしたか。
    unsafe fn load(&self, model: &Path) -> Result<(Model, bool), String> {
        let bytes = std::fs::read(model).map_err(|e| format!("読めません: {e}"))?;
        let stem = model.file_stem().unwrap_or_default().to_string_lossy().to_string();
        // EPContext はその PC で作る物なので、データの置き場所の k2 に置く（同梱のモデルの隣は、入れた所なので書かない。
        // 開発の形ではモデルもデータの置き場所にあるので、今までどおりモデルの隣）
        let ctx_dir = if crate::panel::bundled("k2").is_some_and(|b| model.starts_with(&b)) {
            let d = crate::panel::dir().join("k2");
            let _ = std::fs::create_dir_all(&d);
            d
        } else {
            model.parent().unwrap_or(Path::new(".")).to_path_buf()
        };
        let ctx = ctx_dir.join(format!("{stem}_{}_{}_ctx.onnx", self.ep_version, fingerprint(&bytes)));
        let mut compiled = false;
        if !ctx.exists() {
            // このモデルの、前の EP の版・前の中身の EPContext は使わないので消す
            if let Ok(dir) = std::fs::read_dir(&ctx_dir) {
                for f in dir.flatten() {
                    if is_ctx_of(&f.file_name().to_string_lossy(), &stem) {
                        let _ = std::fs::remove_file(f.path());
                    }
                }
            }
            self.compile(model, &ctx)?;
            compiled = true;
        }
        // 環境は Npu が持ち、Drop でモデルを先に片付けるので、'static にしてよい
        let mut session = match self.new_session(&ctx) {
            Ok(s) => s,
            Err(e) => {
                // EPContext が古い・壊れている: 次の起動で作り直す
                let _ = std::fs::remove_file(&ctx);
                return Err(e);
            }
        };
        let ms = session.measure(5);
        let name = model.file_name().unwrap_or_default().to_string_lossy().to_string();
        let meta = onnx_metadata(&bytes);
        let ratios = ratios_of(&meta);
        Ok((Model { shape: session.shape, session, ctx, name, ms, ratios, meta }, compiled))
    }

    pub fn models(&self) -> &[Model] {
        &self.models
    }

    /// モデル `i` の出力を全部合わせた f32 の数（入出力の置き場を前もって取るのに使う。形が決まっていない出力は 0）。
    pub fn output_floats(&self, i: usize) -> usize {
        unsafe { self.models[i].session.output_floats() }
    }

    /// VitisAI の device を足し、CPU への逃がしを切ったセッションの設定。
    unsafe fn options(&self) -> Result<*mut sys::OrtSessionOptions, String> {
        let api = self.api;
        let mut so = null_mut();
        check(api, (api.CreateSessionOptions)(&mut so))?;
        let result = (|| {
            let mut devices: *const *const sys::OrtEpDevice = null();
            let mut count = 0usize;
            check(api, (api.GetEpDevices)(self.env, &mut devices, &mut count))?;
            let ours: Vec<*const sys::OrtEpDevice> = (0..count)
                .map(|i| *devices.add(i))
                .filter(|d| CStr::from_ptr((api.EpDevice_EpName)(*d)).to_bytes() == EP.as_bytes())
                .collect();
            if ours.is_empty() {
                return Err("NPU の device がありません".to_string());
            }
            check(
                api,
                (api.SessionOptionsAppendExecutionProvider_V2)(
                    so,
                    self.env,
                    ours.as_ptr(),
                    ours.len(),
                    null(),
                    null(),
                    0,
                ),
            )?;
            check(api, (api.AddSessionConfigEntry)(so, c"session.disable_cpu_ep_fallback".as_ptr(), c"1".as_ptr()))
        })();
        match result {
            Ok(()) => Ok(so),
            Err(e) => {
                (api.ReleaseSessionOptions)(so);
                Err(e)
            }
        }
    }

    /// NPU 向けにコンパイルして EPContext（`ctx` と、EP が隣に書く .bin）に保存する。
    unsafe fn compile(&self, model: &Path, ctx: &Path) -> Result<(), String> {
        let api = self.api;
        let compile = &*(api.GetCompileApi)();
        let options = self.options()?;
        let mut mco = null_mut();
        let made = check(api, (compile.CreateModelCompilationOptionsFromSessionOptions)(self.env, options, &mut mco));
        (api.ReleaseSessionOptions)(options);
        made?;
        let result = check(api, (compile.ModelCompilationOptions_SetInputModelPath)(mco, wide(model).as_ptr()))
            .and_then(|_| check(api, (compile.ModelCompilationOptions_SetOutputModelPath)(mco, wide(ctx).as_ptr())))
            .and_then(|_| check(api, (compile.CompileModel)(self.env, mco)));
        (compile.ReleaseModelCompilationOptions)(mco);
        result.map_err(|e| format!("K2 を NPU 向けにコンパイルできません: {e}"))
    }

    /// 同じ環境に、モデル `i` のセッションをもう 1 つ作る（NPU の残りの列で同時に流せるかの試しなど）。
    pub fn session(&self, i: usize) -> Result<Session<'_>, String> {
        unsafe { self.new_session(&self.models[i].ctx) }
    }

    /// セッションを作る。生きている間に環境を片付けないのは、呼ぶ側の約束（`session` は借りで縛る）。
    unsafe fn new_session<'a>(&self, ctx: &Path) -> Result<Session<'a>, String> {
        let api = self.api;
        let options = self.options()?;
        let blank = Shape { c: 0, w: 0, h: 0, u8: false };
        let mut s = Session {
            api,
            session: null_mut(),
            memory: null_mut(),
            shape: blank,
            input: CString::default(),
            output: CString::default(),
            _env: PhantomData,
        };
        let made = check(api, (api.CreateSession)(self.env, wide(ctx).as_ptr(), options, &mut s.session));
        (api.ReleaseSessionOptions)(options);
        made.map_err(|e| format!("K2 のセッションを作れません: {e}"))?;
        check(
            api,
            (api.CreateCpuMemoryInfo)(
                sys::OrtAllocatorType::OrtArenaAllocator,
                sys::OrtMemType::OrtMemTypeDefault,
                &mut s.memory,
            ),
        )?;
        s.shape = s.input_shape()?;
        (s.input, s.output) = (s.name(true)?, s.name(false)?);
        Ok(s)
    }

    /// モデル `i` で 1 タイルを流し、名前の出力（`text`・`widget`・`misc`・`feat8`・`scene`）を読む。
    pub fn run(&mut self, i: usize, input: Input, outputs: &[&str]) -> Result<Vec<Tensor>, String> {
        self.models[i].session.run(input, outputs)
    }

    /// `run` の写さない版: 出力を借りたまま `f` に渡す。
    pub fn run_view<R>(
        &mut self,
        i: usize,
        input: Input,
        outputs: &[&str],
        f: impl FnOnce(&[View]) -> R,
    ) -> Result<R, String> {
        self.models[i].session.run_view(input, outputs, f)
    }
}

impl Session<'_> {
    pub fn shape(&self) -> Shape {
        self.shape
    }

    /// 最初の入力（`input`）か最初の出力の名前を、モデルから読む。
    unsafe fn name(&self, input: bool) -> Result<CString, String> {
        let api = self.api;
        let mut alloc = null_mut();
        check(api, (api.GetAllocatorWithDefaultOptions)(&mut alloc))?;
        let mut p = null_mut();
        if input {
            check(api, (api.SessionGetInputName)(self.session, 0, alloc, &mut p))?;
        } else {
            check(api, (api.SessionGetOutputName)(self.session, 0, alloc, &mut p))?;
        }
        let name = CStr::from_ptr(p).to_owned();
        let _ = check(api, (api.AllocatorFree)(alloc, p as *mut c_void));
        Ok(name)
    }

    /// 入力の形と型をモデルから読む（[1, c, h, w]、float か uint8）。
    unsafe fn input_shape(&self) -> Result<Shape, String> {
        let api = self.api;
        let mut info = null_mut();
        check(api, (api.SessionGetInputTypeInfo)(self.session, 0, &mut info))?;
        let read = (|| {
            let mut tensor = null();
            check(api, (api.CastTypeInfoToTensorInfo)(info, &mut tensor))?;
            let mut kind = sys::ONNXTensorElementDataType::ONNX_TENSOR_ELEMENT_DATA_TYPE_UNDEFINED;
            check(api, (api.GetTensorElementType)(tensor, &mut kind))?;
            let mut dims = 0usize;
            check(api, (api.GetDimensionsCount)(tensor, &mut dims))?;
            if dims != 4 {
                return Err(format!("入力の次元が {dims}"));
            }
            let mut d = [0i64; 4];
            check(api, (api.GetDimensions)(tensor, d.as_mut_ptr(), 4))?;
            let u8 = match kind {
                sys::ONNXTensorElementDataType::ONNX_TENSOR_ELEMENT_DATA_TYPE_UINT8 => true,
                sys::ONNXTensorElementDataType::ONNX_TENSOR_ELEMENT_DATA_TYPE_FLOAT => false,
                other => return Err(format!("入力の型が {other:?}")),
            };
            if d[1] <= 0 || d[2] <= 0 || d[3] <= 0 {
                return Err(format!("入力の形が {d:?}"));
            }
            Ok(Shape { c: d[1] as usize, w: d[3] as usize, h: d[2] as usize, u8 })
        })();
        (api.ReleaseTypeInfo)(info);
        read
    }

    /// 出力を全部合わせた要素の数（形が決まっていない出力は 0 と数える）。
    unsafe fn output_floats(&self) -> usize {
        let api = self.api;
        let mut count = 0usize;
        if check(api, (api.SessionGetOutputCount)(self.session, &mut count)).is_err() {
            return 0;
        }
        (0..count)
            .map(|k| {
                let mut info = null_mut();
                if check(api, (api.SessionGetOutputTypeInfo)(self.session, k, &mut info)).is_err() {
                    return 0;
                }
                let mut tensor = null();
                let mut n = 0usize;
                let ok = check(api, (api.CastTypeInfoToTensorInfo)(info, &mut tensor)).is_ok()
                    && check(api, (api.GetTensorShapeElementCount)(tensor, &mut n)).is_ok();
                (api.ReleaseTypeInfo)(info);
                if ok {
                    n
                } else {
                    0
                }
            })
            .sum()
    }

    /// 灰色のタイルを `n` 回流し、1 回の時間の中央値（ms）を返す（最初の 1 回は温めとして数えない）。
    fn measure(&mut self, n: usize) -> f32 {
        let len = self.shape.c * self.shape.w * self.shape.h;
        let (mut f, mut b) = (vec![0.5f32; len], vec![128u8; len]);
        let mut times: Vec<f32> = (0..=n)
            .map(|_| {
                let t = std::time::Instant::now();
                let input = if self.shape.u8 { Input::U8(&mut b) } else { Input::F32(&mut f) };
                let out = self.output.to_str().unwrap_or("").to_string();
                let _ = self.run(input, &[out.as_str()]);
                t.elapsed().as_secs_f32() * 1000.0
            })
            .skip(1)
            .collect();
        times.sort_by(f32::total_cmp);
        times.get(times.len() / 2).copied().unwrap_or(f32::MAX)
    }

    /// 1 タイルを流し、名前の出力を読む。
    pub fn run(&mut self, input: Input, outputs: &[&str]) -> Result<Vec<Tensor>, String> {
        self.run_view(input, outputs, |v| v.iter().map(View::to_tensor).collect())
    }

    /// 1 タイルを流し、名前の出力を ORT の置き場のまま `f` に渡す（写さない）。
    pub fn run_view<R>(&mut self, input: Input, outputs: &[&str], f: impl FnOnce(&[View]) -> R) -> Result<R, String> {
        let api = self.api;
        let len = self.shape.c * self.shape.w * self.shape.h;
        let (ptr, bytes, kind) = match input {
            Input::F32(d) if !self.shape.u8 && d.len() == len => (
                d.as_mut_ptr() as *mut c_void,
                std::mem::size_of_val(d),
                sys::ONNXTensorElementDataType::ONNX_TENSOR_ELEMENT_DATA_TYPE_FLOAT,
            ),
            Input::U8(d) if self.shape.u8 && d.len() == len => (
                d.as_mut_ptr() as *mut c_void,
                d.len(),
                sys::ONNXTensorElementDataType::ONNX_TENSOR_ELEMENT_DATA_TYPE_UINT8,
            ),
            _ => return Err(format!("入力がモデルの形・型（{:?}）と合いません", self.shape)),
        };
        unsafe {
            let shape = [1i64, self.shape.c as i64, self.shape.h as i64, self.shape.w as i64];
            let mut input = null_mut();
            check(
                api,
                (api.CreateTensorWithDataAsOrtValue)(
                    self.memory,
                    ptr,
                    bytes,
                    shape.as_ptr(),
                    shape.len(),
                    kind,
                    &mut input,
                ),
            )?;
            let names: Vec<CString> = outputs.iter().map(|n| CString::new(*n).unwrap()).collect();
            let name_ptrs: Vec<*const c_char> = names.iter().map(|n| n.as_ptr()).collect();
            let mut values = vec![null_mut::<sys::OrtValue>(); outputs.len()];
            let ran = check(
                api,
                (api.Run)(
                    self.session,
                    null(),
                    [self.input.as_ptr()].as_ptr(),
                    [input as *const sys::OrtValue].as_ptr(),
                    1,
                    name_ptrs.as_ptr(),
                    name_ptrs.len(),
                    values.as_mut_ptr(),
                ),
            );
            (api.ReleaseValue)(input);
            if let Err(e) = ran {
                for v in values.into_iter().filter(|v| !v.is_null()) {
                    (api.ReleaseValue)(v);
                }
                return Err(e);
            }
            let views: Result<Vec<View>, String> = values.iter().map(|&v| self.view(v)).collect();
            let r = views.map(|v| f(&v));
            for v in values {
                (api.ReleaseValue)(v);
            }
            r
        }
    }

    /// 出力の 1 つを [ch, 高さ, 幅] の f32 の並びとして見る（先頭の次元 1 を落とす）。`value` を放すまで使える。
    unsafe fn view<'v>(&self, value: *mut sys::OrtValue) -> Result<View<'v>, String> {
        let api = self.api;
        let mut info = null_mut();
        check(api, (api.GetTensorTypeAndShape)(value, &mut info))?;
        let mut dims = 0usize;
        let mut shape = [0i64; 4];
        let r = check(api, (api.GetDimensionsCount)(info, &mut dims))
            .and_then(|_| if dims == 4 { Ok(()) } else { Err(format!("出力の次元が {dims}")) })
            .and_then(|_| check(api, (api.GetDimensions)(info, shape.as_mut_ptr(), 4)));
        (api.ReleaseTensorTypeAndShapeInfo)(info);
        r?;
        let [_, c, h, w] = shape.map(|d| d as usize);
        let mut data = null_mut();
        check(api, (api.GetTensorMutableData)(value, &mut data))?;
        let data = std::slice::from_raw_parts(data as *const f32, c * h * w);
        Ok(View { c, h, w, data })
    }
}

impl Drop for Session<'_> {
    fn drop(&mut self) {
        unsafe {
            if !self.memory.is_null() {
                (self.api.ReleaseMemoryInfo)(self.memory);
            }
            if !self.session.is_null() {
                (self.api.ReleaseSession)(self.session);
            }
        }
    }
}

impl Drop for Npu {
    fn drop(&mut self) {
        // セッションを環境より先に片付ける
        self.models.clear();
        if !self.env.is_null() {
            unsafe { (self.api.ReleaseEnv)(self.env) };
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn a_replaced_model_gets_a_new_compiled_name() {
        // 同じ名前のモデルが差し替わったら、EPContext の名前が変わる（前の重みのまま動かない）
        assert_ne!(fingerprint(b"weights v1"), fingerprint(b"weights v2"));
        assert_eq!(fingerprint(b"weights v1"), fingerprint(b"weights v1"));
        assert_eq!(fingerprint(b"").len(), 8);
    }

    #[test]
    fn metadata_is_read_from_the_onnx_file() {
        // ir_version = 8、metadata_props { key: "kasane.font_ratios", value: "{..}" }、graph（7 番、中身は空）
        let entry = |k: &str, v: &str| {
            let mut e = vec![0x0a, k.len() as u8];
            e.extend(k.bytes());
            e.extend([0x12, v.len() as u8]);
            e.extend(v.bytes());
            e
        };
        let e = entry("kasane.font_ratios", r#"{"latin":{"up":0.5}}"#);
        let mut b = vec![0x08, 0x08, 0x3a, 0x00, 0x72, e.len() as u8];
        b.extend(e);
        let md = onnx_metadata(&b);
        assert_eq!(md, vec![("kasane.font_ratios".to_string(), r#"{"latin":{"up":0.5}}"#.to_string())]);
        assert!(onnx_metadata(&[0x08]).is_empty());
    }

    #[test]
    fn old_compiled_files_are_matched_per_model() {
        // 同じモデルの前の EP の版・前の中身の物は消す。名前の頭が同じ別のモデルの物は消さない
        assert!(is_ctx_of("k2_v2_int8_1.8.80.0_540b831c_ctx.onnx", "k2_v2_int8"));
        assert!(!is_ctx_of("k2_v2_int8_u8_1.8.80.0_540b831c_ctx.onnx", "k2_v2_int8"));
        assert!(is_ctx_of("k2_v2_int8_u8_1.8.80.0_540b831c_ctx.onnx", "k2_v2_int8_u8"));
        assert!(!is_ctx_of("k2_v2_int8.onnx", "k2_v2_int8"));
    }
}

/// C API の状態を Result にする（失敗なら文を取り出して状態を放す）。
unsafe fn check(api: &sys::OrtApi, status: sys::OrtStatusPtr) -> Result<(), String> {
    if status.0.is_null() {
        return Ok(());
    }
    let msg = CStr::from_ptr((api.GetErrorMessage)(status.0)).to_string_lossy().to_string();
    (api.ReleaseStatus)(status.0);
    Err(msg)
}

/// `kasane check` 用: VitisAI の EP が見つかるか（DLL と版）。
pub fn vitisai_ep() -> Result<(PathBuf, String), String> {
    find_vitisai()
}

/// VitisAI の EP の DLL と、その版（EPContext の名前に入れる）。
/// Windows ML が入れる AMD NPU の EP のパッケージ（`Microsoft.WinML.AMD.NPU.EP…`）のうち、DLL があるいちばん新しい物。
fn find_vitisai() -> Result<(PathBuf, String), String> {
    // NPU の無い PC と同じ道を試す（配る前の確かめ用）
    if std::env::var_os("KASANE_NO_NPU").is_some_and(|v| v != "0") {
        return Err("KASANE_NO_NPU: NPU を使わない".into());
    }
    if let Some(p) = std::env::var_os("KASANE_VITISAI_EP") {
        return Ok((PathBuf::from(p), "env".into()));
    }
    let manager = windows::Management::Deployment::PackageManager::new().map_err(|e| e.to_string())?;
    let packages = manager.FindPackagesByUserSecurityId(&HSTRING::new()).map_err(|e| e.to_string())?;
    let mut best: Option<((u16, u16, u16, u16), PathBuf)> = None;
    for package in packages {
        let Ok(id) = package.Id() else { continue };
        let name = id.Name().map(|n| n.to_string()).unwrap_or_default();
        if !name.starts_with("Microsoft.WinML.AMD.NPU.EP") {
            continue;
        }
        let Ok(dir) = package.InstalledPath() else { continue };
        let dll = PathBuf::from(dir.to_string()).join("ExecutionProvider").join("onnxruntime_vitisai_ep.dll");
        let Ok(v) = id.Version() else { continue };
        let v = (v.Major, v.Minor, v.Build, v.Revision);
        if dll.exists() && best.as_ref().is_none_or(|(b, _)| v > *b) {
            best = Some((v, dll));
        }
    }
    let ((a, b, c, d), dll) = best.ok_or("AMD NPU の EP（Windows ML）が見つかりません")?;
    Ok((dll, format!("{a}.{b}.{c}.{d}")))
}
