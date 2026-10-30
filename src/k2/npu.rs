//! 幹（K2）を NPU で動かす（M8）。ONNX Runtime の C API を、kasane が自分で読み込んだ DLL から使う。
//! 手順は docs/handoff/model/npu_run.py と同じ（coordination 2026-10-29 の答えの 4）:
//! 1. VitisAI の EP の DLL の場所を探す（Windows ML が入れる AMD NPU の EP のパッケージ。版が上がると場所が変わる）
//! 2. EP を登録する（`RegisterExecutionProviderLibrary`）
//! 3. セッションの設定: VitisAI の device を足し（設定は空）、CPU への逃がしを切る（全部 NPU に載らなければ失敗する）
//! 4. 初回だけ NPU 向けにコンパイルして EPContext に保存する（8 秒ほど）。以後はそこから作る（0.3 秒ほど）
//! 5. 1 タイルを流す: 入力 "image" [1, 3, 352, 640]、RGB を 255 で割っただけ
//!
//! 置き場所（`%USERPROFILE%\.kasane\`）:
//! - `ort\onnxruntime.dll`・`ort\DirectML.dll`: pip の onnxruntime-windowsml 1.25.2 の物（`KASANE_ORT_DLL` で替えられる）
//! - `k2\<モデル>.onnx`: 幹。EPContext は同じフォルダに `<モデル>_<EP の版>_ctx.onnx`（EP の版が変わったら作り直す）
//! - EP の DLL は `KASANE_VITISAI_EP` で決め打ちできる（無ければパッケージから探す）

use std::ffi::{c_char, c_void, CStr, CString};
use std::os::windows::ffi::OsStrExt;
use std::path::{Path, PathBuf};
use std::ptr::{null, null_mut};

use ort_sys as sys;
use windows::core::{HSTRING, PCSTR};
use windows::Win32::System::LibraryLoader::{GetProcAddress, LoadLibraryExW, LOAD_WITH_ALTERED_SEARCH_PATH};

const EP: &str = "VitisAIExecutionProvider";
/// 使う C API の版（EP の device・コンパイルの API は 1.22 から）。
const API_VERSION: u32 = 22;
pub const INPUT_W: usize = 640;
pub const INPUT_H: usize = 352;
/// 出力の 1 つ（先頭の次元 1 を除いた [ch, 高さ, 幅] の並び）。
pub struct Tensor {
    pub c: usize,
    pub h: usize,
    pub w: usize,
    pub data: Vec<f32>,
}

pub struct Npu {
    api: &'static sys::OrtApi,
    env: *mut sys::OrtEnv,
    session: *mut sys::OrtSession,
    memory: *mut sys::OrtMemoryInfo,
    /// 何を読み込んだか（記録用）
    pub about: String,
}

// ONNX Runtime のセッションは、別のスレッドから 1 つずつ呼ぶぶんには大丈夫（Run は同時に呼ばない）
unsafe impl Send for Npu {}

fn wide(p: &Path) -> Vec<u16> {
    p.as_os_str().encode_wide().chain(std::iter::once(0)).collect()
}

impl Npu {
    /// DLL を読み、EP を登録し、`model` のセッションを作る（初回は EPContext へのコンパイルで 8 秒ほど）。
    pub fn open(model: &Path) -> Result<Self, String> {
        let dll = std::env::var_os("KASANE_ORT_DLL")
            .map(PathBuf::from)
            .unwrap_or_else(|| crate::panel::dir().join("ort").join("onnxruntime.dll"));
        if !dll.exists() {
            return Err(format!("ONNX Runtime の DLL がありません: {}", dll.display()));
        }
        if !model.exists() {
            return Err(format!("K2 のモデルがありません: {}", model.display()));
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
            let mut npu = Npu { api, env: null_mut(), session: null_mut(), memory: null_mut(), about: String::new() };
            check(
                api,
                (api.CreateEnv)(sys::OrtLoggingLevel::ORT_LOGGING_LEVEL_ERROR, c"kasane".as_ptr(), &mut npu.env),
            )?;
            let name = CString::new(EP).unwrap();
            check(api, (api.RegisterExecutionProviderLibrary)(npu.env, name.as_ptr(), wide(&ep_dll).as_ptr()))
                .map_err(|e| format!("NPU の EP を登録できません（{}）: {e}", ep_dll.display()))?;
            let stem = model.file_stem().unwrap_or_default().to_string_lossy();
            let ctx = model.with_file_name(format!("{stem}_{ep_version}_ctx.onnx"));
            let mut compiled = false;
            if !ctx.exists() {
                npu.compile(model, &ctx)?;
                compiled = true;
            }
            let options = npu.options()?;
            let made = check(api, (api.CreateSession)(npu.env, wide(&ctx).as_ptr(), options, &mut npu.session));
            (api.ReleaseSessionOptions)(options);
            if let Err(e) = made {
                // EPContext が古い・壊れている: 次の起動で作り直す
                let _ = std::fs::remove_file(&ctx);
                return Err(format!("K2 のセッションを作れません: {e}"));
            }
            check(
                api,
                (api.CreateCpuMemoryInfo)(
                    sys::OrtAllocatorType::OrtArenaAllocator,
                    sys::OrtMemType::OrtMemTypeDefault,
                    &mut npu.memory,
                ),
            )?;
            npu.about = format!(
                "ONNX Runtime {version}、EP {ep_version}、{}{}",
                ctx.file_name().unwrap_or_default().to_string_lossy(),
                if compiled { "（いまコンパイルした）" } else { "" }
            );
            Ok(npu)
        }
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

    /// 1 タイルを流し、名前の出力（`text`・`widget`・`misc`・`feat8`・`scene`）を読む。`image` は [3, 352, 640] の RGB（0〜1）。
    pub fn run(&mut self, image: &mut [f32], outputs: &[&str]) -> Result<Vec<Tensor>, String> {
        assert_eq!(image.len(), 3 * INPUT_H * INPUT_W);
        let api = self.api;
        unsafe {
            let shape = [1i64, 3, INPUT_H as i64, INPUT_W as i64];
            let mut input = null_mut();
            check(
                api,
                (api.CreateTensorWithDataAsOrtValue)(
                    self.memory,
                    image.as_mut_ptr() as *mut c_void,
                    std::mem::size_of_val(image),
                    shape.as_ptr(),
                    shape.len(),
                    sys::ONNXTensorElementDataType::ONNX_TENSOR_ELEMENT_DATA_TYPE_FLOAT,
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
                    [c"image".as_ptr()].as_ptr(),
                    [input as *const sys::OrtValue].as_ptr(),
                    1,
                    name_ptrs.as_ptr(),
                    name_ptrs.len(),
                    values.as_mut_ptr(),
                ),
            );
            (api.ReleaseValue)(input);
            ran?;
            let read: Vec<Result<Tensor, String>> = values
                .into_iter()
                .map(|v| {
                    let r = self.tensor(v);
                    (api.ReleaseValue)(v);
                    r
                })
                .collect();
            read.into_iter().collect()
        }
    }

    /// 出力の 1 つを [ch, 高さ, 幅] の f32 の並びにする（先頭の次元 1 を落とす）。
    unsafe fn tensor(&self, value: *mut sys::OrtValue) -> Result<Tensor, String> {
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
        let data = std::slice::from_raw_parts(data as *const f32, c * h * w).to_vec();
        Ok(Tensor { c, h, w, data })
    }
}

impl Drop for Npu {
    fn drop(&mut self) {
        unsafe {
            if !self.memory.is_null() {
                (self.api.ReleaseMemoryInfo)(self.memory);
            }
            if !self.session.is_null() {
                (self.api.ReleaseSession)(self.session);
            }
            if !self.env.is_null() {
                (self.api.ReleaseEnv)(self.env);
            }
        }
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

/// VitisAI の EP の DLL と、その版（EPContext の名前に入れる）。
/// Windows ML が入れる AMD NPU の EP のパッケージ（`Microsoft.WinML.AMD.NPU.EP…`）のうち、DLL があるいちばん新しい物。
fn find_vitisai() -> Result<(PathBuf, String), String> {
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
