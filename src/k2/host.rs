//! NPU（K2・R1・W1）を子のプロセス `kasane npu-host` で動かす。
//!
//! NPU の 1 回の呼び出しが返らないと、VitisAI の EP が DPU timeout を出して、そのプロセスを止める（glog の FATAL →
//! abort → 0xc0000409。docs/known-issues.md §1）。kasane の中で動かしていると、重ねていた訳も操作もまとめて消える。
//! 子で動かせば、落ちるのは子だけ。その回は使えない（None）として窓全体の OCR だけで読み、裏で子を立て直す（mod.rs）。
//!
//! やり取り（名前つきのカーネルの物。`<名前>` は親の PID と時刻から作る）:
//! - 親が合図 `<名前>-req`・`<名前>-done`（自動で戻る event）を作り、子を `kasane npu-host <名前> <親の PID>` で立てる
//! - 子はモデルを開き、入出力の置き場（共有メモリ `<名前>-mem`）を、いちばん大きい入力・出力に合わせて作る。モデルの
//!   中身（形・名前・時間・metadata）を JSON で出力の置き場に書き、`done` を立てる
//! - 1 回ごと: 親が頭（モデルの番号・入力の型と長さ・出力の名前）と入力を書いて `req` を立て、`done` か子が終わるのを
//!   待つ。子は置き場の入力をそのまま ONNX Runtime に渡し（写さない）、出力を書いて `done` を立てる。K2 のタイルは、
//!   親が置き場に直に切り出す（`fill`・`run_filled`。写さない）
//! - 子は親のプロセスが終わったら終わる。親が落ちても、ジョブオブジェクトが閉じて子も終わる
//!
//! 鍵（mod.rs の `SHARED`）は前と同じく親が持つので、子に頼むのは 1 度に 1 つ。

use std::os::windows::io::AsRawHandle;
use std::os::windows::process::CommandExt;
use std::process::{Child, Command, Stdio};
use std::time::{Duration, Instant};

use serde::{Deserialize, Serialize};
use windows::core::HSTRING;
use windows::Win32::Foundation::{CloseHandle, FILETIME, HANDLE, INVALID_HANDLE_VALUE, WAIT_OBJECT_0, WAIT_TIMEOUT};
use windows::Win32::System::Com::{CoInitializeEx, COINIT_MULTITHREADED};
use windows::Win32::System::Memory::{
    CreateFileMappingW, MapViewOfFile, OpenFileMappingW, UnmapViewOfFile, FILE_MAP_ALL_ACCESS,
    MEMORY_MAPPED_VIEW_ADDRESS, PAGE_READWRITE,
};
use windows::Win32::System::ProcessStatus::{GetProcessMemoryInfo, PROCESS_MEMORY_COUNTERS};
use windows::Win32::System::Threading::{
    CreateEventW, GetCurrentProcess, GetPriorityClass, GetProcessTimes, OpenEventW, OpenProcess, SetEvent,
    SetPriorityClass, WaitForMultipleObjects, EVENT_MODIFY_STATE, INFINITE, PROCESS_CREATION_FLAGS,
    PROCESS_QUERY_LIMITED_INFORMATION, PROCESS_SYNCHRONIZE, SYNCHRONIZATION_SYNCHRONIZE,
};

use super::npu::{Info, Input, Npu, Shape, Tensor, View};

/// 頭の大きさ（入力の置き場はこの後ろ、出力の置き場はその後ろ）
const HEAD: usize = 256;
/// 置き場の大きさの区切り
const ALIGN: usize = 64;
/// 出力 1 つの前置き（c・h・w と空き。u32 が 4 つ）
const TENSOR_HEAD: usize = 16;
/// 出力の名前（改行で区切る）を書く欄
const NAMES: usize = 160;
/// 子がモデルを開き終えるのを待つ上限（初回は NPU 向けのコンパイルで、モデルごとに 20 秒ほど）
const OPEN_LIMIT: Duration = Duration::from_secs(300);
/// 1 回が返らないとき、ここで子を止めて立て直す（ふだんは数 ms〜十数 ms。EP の DPU timeout なら子が先に落ちる）
const RUN_LIMIT: Duration = Duration::from_secs(15);
/// これを超えたら kasane.log に 1 行出す
const SLOW: Duration = Duration::from_secs(5);
/// 開けなかった子が、親が理由を読み終えるのを待つ上限
const LINGER: Duration = Duration::from_secs(30);

#[repr(C)]
struct Head {
    in_cap: u64,
    out_cap: u64,
    in_len: u64,
    out_len: u64,
    model: u32,
    /// 0 = f32、1 = u8
    kind: u32,
    /// 0 = できた、1 = しくじった（出力の置き場に理由）
    status: u32,
    tensors: u32,
    names_len: u32,
    _pad: u32,
    names: [u8; NAMES],
}
const _: () = assert!(std::mem::size_of::<Head>() <= HEAD);

fn round_up(n: usize) -> usize {
    n.div_ceil(ALIGN) * ALIGN
}

/// 開いた子が親に渡すモデルの中身。
#[derive(Serialize, Deserialize)]
struct Hello {
    about: String,
    models: Vec<HelloModel>,
}

#[derive(Serialize, Deserialize)]
struct HelloModel {
    c: usize,
    w: usize,
    h: usize,
    u8: bool,
    ms: f32,
    meta: Vec<(String, String)>,
}

/// 名前つきの共有メモリ。
struct Shm {
    map: HANDLE,
    view: MEMORY_MAPPED_VIEW_ADDRESS,
}

impl Shm {
    unsafe fn create(name: &str, len: usize) -> Result<Self, String> {
        let map = CreateFileMappingW(
            INVALID_HANDLE_VALUE,
            None,
            PAGE_READWRITE,
            (len as u64 >> 32) as u32,
            len as u32,
            &HSTRING::from(name),
        )
        .map_err(|e| format!("共有メモリを作れません: {e}"))?;
        Self::map(map)
    }

    unsafe fn open(name: &str) -> Result<Self, String> {
        let map = OpenFileMappingW(FILE_MAP_ALL_ACCESS.0, false, &HSTRING::from(name))
            .map_err(|e| format!("共有メモリを開けません: {e}"))?;
        Self::map(map)
    }

    unsafe fn map(map: HANDLE) -> Result<Self, String> {
        let view = MapViewOfFile(map, FILE_MAP_ALL_ACCESS, 0, 0, 0);
        if view.Value.is_null() {
            let e = windows::core::Error::from_win32();
            let _ = CloseHandle(map);
            return Err(format!("共有メモリを読めません: {e}"));
        }
        Ok(Self { map, view })
    }

    fn base(&self) -> *mut u8 {
        self.view.Value as *mut u8
    }

    fn head(&self) -> *mut Head {
        self.view.Value as *mut Head
    }
}

impl Drop for Shm {
    fn drop(&mut self) {
        unsafe {
            let _ = UnmapViewOfFile(self.view);
            let _ = CloseHandle(self.map);
        }
    }
}

/// 出力を置き場に書く（c・h・w の前置きと f32 の並び）。書いた数と長さ。
unsafe fn write_tensors(out: *mut u8, cap: usize, tensors: &[View]) -> Result<(u32, u64), String> {
    let mut at = 0usize;
    for t in tensors {
        let bytes = TENSOR_HEAD + t.data.len() * 4;
        if at + bytes > cap {
            return Err(format!("出力が置き場（{cap} バイト）に入りません"));
        }
        let p = out.add(at) as *mut u32;
        p.write(t.c as u32);
        p.add(1).write(t.h as u32);
        p.add(2).write(t.w as u32);
        p.add(3).write(0);
        std::ptr::copy_nonoverlapping(t.data.as_ptr(), out.add(at + TENSOR_HEAD) as *mut f32, t.data.len());
        at += bytes;
    }
    Ok((tensors.len() as u32, at as u64))
}

/// 置き場の出力を写さずに見る（`write_tensors` の逆）。置き場を書き換えるまで使える。
unsafe fn read_tensors<'a>(out: *const u8, len: usize, n: usize) -> Result<Vec<View<'a>>, String> {
    let mut v = Vec::with_capacity(n);
    let mut at = 0usize;
    for _ in 0..n {
        if at + TENSOR_HEAD > len {
            return Err("NPU の手伝いの出力が途中で切れています".into());
        }
        let p = out.add(at) as *const u32;
        let (c, h, w) = (p.read() as usize, p.add(1).read() as usize, p.add(2).read() as usize);
        let count = c * h * w;
        if at + TENSOR_HEAD + count * 4 > len {
            return Err("NPU の手伝いの出力が途中で切れています".into());
        }
        let data = std::slice::from_raw_parts(out.add(at + TENSOR_HEAD) as *const f32, count);
        v.push(View { c, h, w, data });
        at += TENSOR_HEAD + count * 4;
    }
    Ok(v)
}

fn text(p: *const u8, len: u64) -> String {
    String::from_utf8_lossy(unsafe { std::slice::from_raw_parts(p, len as usize) }).to_string()
}

/// `kasane npu-host <名前> <親の PID>`: 子の側。親が立てる（人が呼ぶ物ではない）。
pub fn serve(args: &[String]) -> i32 {
    let (Some(base), Some(parent)) = (args.first(), args.get(1).and_then(|p| p.parse::<u32>().ok())) else {
        eprintln!("使い方: kasane npu-host <名前> <親の PID>（kasane が自分で立てる）");
        return 2;
    };
    // EP の場所を探すのに WinRT（PackageManager）を使う
    let _ = unsafe { CoInitializeEx(None, COINIT_MULTITHREADED) };
    match unsafe { serve_on(base, parent) } {
        Ok(()) => 0,
        Err(e) => {
            eprintln!("NPU の手伝い: {e}");
            1
        }
    }
}

unsafe fn serve_on(base: &str, parent: u32) -> Result<(), String> {
    let parent = OpenProcess(PROCESS_SYNCHRONIZE | PROCESS_QUERY_LIMITED_INFORMATION, false, parent)
        .map_err(|e| format!("親のプロセスを開けません: {e}"))?;
    let req = OpenEventW(SYNCHRONIZATION_SYNCHRONIZE, false, &HSTRING::from(format!("{base}-req")))
        .map_err(|e| format!("合図を開けません: {e}"))?;
    let done = OpenEventW(EVENT_MODIFY_STATE, false, &HSTRING::from(format!("{base}-done")))
        .map_err(|e| format!("合図を開けません: {e}"))?;
    let opened = Npu::open(&super::model_paths());
    // 置き場: いちばん大きい入力と、いちばん大きい出力（全部の出力を合わせた物）
    let (in_cap, out_cap, hello) = match &opened {
        Ok(npu) => {
            let mut in_cap = 0usize;
            let mut out_cap = 0usize;
            let mut models = Vec::new();
            for (i, m) in npu.models().iter().enumerate() {
                let s = m.shape;
                in_cap = in_cap.max(s.c * s.w * s.h * if s.u8 { 1 } else { 4 });
                out_cap = out_cap.max(npu.output_floats(i) * 4 + 8 * TENSOR_HEAD);
                models.push(HelloModel { c: s.c, w: s.w, h: s.h, u8: s.u8, ms: m.ms, meta: m.meta.clone() });
            }
            let hello = serde_json::to_vec(&Hello { about: npu.about.clone(), models }).map_err(|e| e.to_string())?;
            (in_cap, out_cap, Ok(hello))
        }
        Err(e) => (0, 0, Err(e.clone())),
    };
    let message = match &hello {
        Ok(b) => b.as_slice(),
        Err(e) => e.as_bytes(),
    };
    let (in_cap, out_cap) = (round_up(in_cap), round_up(out_cap.max(message.len())));
    let shm = Shm::create(&format!("{base}-mem"), HEAD + in_cap + out_cap)?;
    let head = shm.head();
    let out = shm.base().add(HEAD + in_cap);
    (*head).in_cap = in_cap as u64;
    (*head).out_cap = out_cap as u64;
    std::ptr::copy_nonoverlapping(message.as_ptr(), out, message.len());
    (*head).out_len = message.len() as u64;
    (*head).status = u32::from(hello.is_err());
    let _ = SetEvent(done);
    let Ok(mut npu) = opened else {
        // 親が理由を読み終える（`req` を立てる）まで、共有メモリを残しておく
        let _ = WaitForMultipleObjects(&[req, parent], false, LINGER.as_millis() as u32);
        return Ok(());
    };
    let mut class = 0u32;
    loop {
        if WaitForMultipleObjects(&[req, parent], false, INFINITE) != WAIT_OBJECT_0 {
            // 親が終わった
            return Ok(());
        }
        // 優先度は親に合わせる（低遅延・全力の設定で、親は「高」になる。kasane の中で動かしていたときと同じにする）
        let want = GetPriorityClass(parent);
        if want != 0 && want != class && SetPriorityClass(GetCurrentProcess(), PROCESS_CREATION_FLAGS(want)).is_ok() {
            class = want;
        }
        let h = &*head;
        let (model, kind, len) = (h.model as usize, h.kind, h.in_len as usize);
        let names = h.names[..(h.names_len as usize).min(NAMES)].to_vec();
        let ran = (|| {
            if model >= npu.models().len() {
                return Err(format!("モデル {model} がありません"));
            }
            if len > in_cap {
                return Err(format!("入力（{len} バイト）が置き場に入りません"));
            }
            let names = std::str::from_utf8(&names).map_err(|_| "出力の名前を読めません".to_string())?;
            let names: Vec<&str> = names.split('\n').filter(|n| !n.is_empty()).collect();
            let at = shm.base().add(HEAD);
            let input = if kind == 1 {
                Input::U8(std::slice::from_raw_parts_mut(at, len))
            } else {
                Input::F32(std::slice::from_raw_parts_mut(at as *mut f32, len / 4))
            };
            // ORT の出力から置き場へ直に写す（間に Vec を挟まない）
            npu.run_view(model, input, &names, |v| write_tensors(out, out_cap, v))?
        })();
        let h = &mut *head;
        match ran {
            Ok((n, bytes)) => {
                h.status = 0;
                h.tensors = n;
                h.out_len = bytes;
            }
            Err(e) => {
                let b = e.as_bytes();
                let n = b.len().min(out_cap);
                std::ptr::copy_nonoverlapping(b.as_ptr(), out, n);
                h.status = 1;
                h.tensors = 0;
                h.out_len = n as u64;
            }
        }
        let _ = SetEvent(done);
    }
}

/// 立てた子のプロセスと合図。捨てると子を止める。
struct Proc {
    child: Child,
    job: HANDLE,
    req: HANDLE,
    done: HANDLE,
}

impl Proc {
    fn handle(&self) -> HANDLE {
        HANDLE(self.child.as_raw_handle())
    }

    /// 子の終了コード（終わっていれば）。
    fn exit_code(&mut self) -> Option<i32> {
        self.child.try_wait().ok().flatten().and_then(|s| s.code())
    }
}

impl Drop for Proc {
    fn drop(&mut self) {
        // NPU の中で止まっていても待たない（止めるのを頼むだけ）
        let _ = self.child.kill();
        unsafe {
            for h in [self.job, self.req, self.done] {
                if !h.is_invalid() {
                    let _ = CloseHandle(h);
                }
            }
        }
    }
}

/// 親の側: NPU を動かす子 1 つ。
pub struct Client {
    proc: Proc,
    shm: Shm,
    in_cap: usize,
    out_cap: usize,
    /// 子が落ちた・止めた理由（以後は使わない。mod.rs が立て直す）
    lost: Option<String>,
}

// 共有メモリと HANDLE は、スレッドをまたいでよい（使うのは鍵を持った 1 つだけ）
unsafe impl Send for Client {}

impl Client {
    /// 子を立ててモデルを開かせ、モデルの中身と「何を読み込んだか」を受け取る。
    pub fn open() -> Result<(Self, Vec<Info>, String), String> {
        let nanos = std::time::SystemTime::now().duration_since(std::time::UNIX_EPOCH).map_or(0, |d| d.as_nanos());
        let base = format!("Local\\kasane-npu-{}-{nanos}", std::process::id());
        unsafe {
            let req = CreateEventW(None, false, false, &HSTRING::from(format!("{base}-req")))
                .map_err(|e| format!("合図を作れません: {e}"))?;
            let done = match CreateEventW(None, false, false, &HSTRING::from(format!("{base}-done"))) {
                Ok(h) => h,
                Err(e) => {
                    let _ = CloseHandle(req);
                    return Err(format!("合図を作れません: {e}"));
                }
            };
            const CREATE_NO_WINDOW: u32 = 0x0800_0000;
            let spawned = std::env::current_exe().and_then(|exe| {
                Command::new(exe)
                    .args(["npu-host", &base, &std::process::id().to_string()])
                    .creation_flags(CREATE_NO_WINDOW)
                    .stdin(Stdio::null())
                    .stdout(Stdio::null())
                    // EP の記録（DPU timeout など）は kasane と同じ所（kasane.log）に出す
                    .stderr(Stdio::inherit())
                    .spawn()
            });
            let child = match spawned {
                Ok(c) => c,
                Err(e) => {
                    let _ = CloseHandle(req);
                    let _ = CloseHandle(done);
                    return Err(format!("NPU の手伝いを立てられません: {e}"));
                }
            };
            let job = crate::local::tie_to_kasane(&child);
            let mut proc = Proc { child, job, req, done };
            let w = WaitForMultipleObjects(&[done, proc.handle()], false, OPEN_LIMIT.as_millis() as u32);
            if w == WAIT_TIMEOUT {
                return Err(format!("NPU の手伝いが {} 秒たってもモデルを開けません", OPEN_LIMIT.as_secs()));
            }
            if w != WAIT_OBJECT_0 {
                return Err(format!(
                    "NPU の手伝いがモデルを開く途中で終わりました（終了コード {:?}）",
                    proc.exit_code()
                ));
            }
            let shm = Shm::open(&format!("{base}-mem"))?;
            let head = &*shm.head();
            let (in_cap, out_cap) = (head.in_cap as usize, head.out_cap as usize);
            let message = text(shm.base().add(HEAD + in_cap), head.out_len.min(out_cap as u64));
            if head.status != 0 {
                // 子を放す（理由を読み終えた）
                let _ = SetEvent(req);
                return Err(message);
            }
            let hello: Hello =
                serde_json::from_str(&message).map_err(|e| format!("NPU の手伝いの答えを読めません: {e}"))?;
            let models = hello
                .models
                .into_iter()
                .map(|m| Info::new(Shape { c: m.c, w: m.w, h: m.h, u8: m.u8 }, m.ms, m.meta))
                .collect();
            let about = format!("{}、NPU は別のプロセス（PID {}）", hello.about, proc.child.id());
            Ok((Self { proc, shm, in_cap, out_cap, lost: None }, models, about))
        }
    }

    /// 子が落ちた・止めたなら、その理由。
    pub fn lost(&self) -> Option<&str> {
        self.lost.as_deref()
    }

    /// 子が使った CPU の時間（秒）と、作業セットの最大・いまのコミット（MB）。計測用（`kasane bench replay`）。
    pub fn usage(&self) -> (f64, f64, f64) {
        let h = self.proc.handle();
        let (mut c, mut e, mut k, mut u) =
            (FILETIME::default(), FILETIME::default(), FILETIME::default(), FILETIME::default());
        let mut m = PROCESS_MEMORY_COUNTERS::default();
        unsafe {
            let _ = GetProcessTimes(h, &mut c, &mut e, &mut k, &mut u);
            let _ = GetProcessMemoryInfo(h, &mut m, std::mem::size_of::<PROCESS_MEMORY_COUNTERS>() as u32);
        }
        let t = |f: FILETIME| ((f.dwHighDateTime as u64) << 32 | f.dwLowDateTime as u64) as f64 / 1e7;
        (t(k) + t(u), m.PeakWorkingSetSize as f64 / 1048576.0, m.PagefileUsage as f64 / 1048576.0)
    }

    /// モデル `i` に入力を流し、名前の出力を読む（入力は置き場に写す）。
    pub fn run(&mut self, i: usize, input: Input, outputs: &[&str]) -> Result<Vec<Tensor>, String> {
        let (src, len, kind) = match &input {
            Input::F32(d) => (d.as_ptr() as *const u8, std::mem::size_of_val(*d), 0),
            Input::U8(d) => (d.as_ptr(), d.len(), 1),
        };
        if len > self.in_cap {
            return Err(format!("入力（{len} バイト）が置き場に入りません"));
        }
        unsafe { std::ptr::copy_nonoverlapping(src, self.shm.base().add(HEAD), len) };
        self.request(i, kind, len, outputs, |v| v.iter().map(View::to_tensor).collect())
    }

    /// 入力（形 `s`）を `fill` で置き場に直に書く（K2 のタイル。写さない）。続けて `run_filled` で流す。
    pub fn fill(&mut self, s: Shape, fill: impl FnOnce(Input)) -> Result<(), String> {
        let n = s.c * s.w * s.h;
        if n * if s.u8 { 1 } else { 4 } > self.in_cap {
            return Err(format!("入力（{:?}）が置き場に入りません", s));
        }
        let at = unsafe { self.shm.base().add(HEAD) };
        if s.u8 {
            fill(Input::U8(unsafe { std::slice::from_raw_parts_mut(at, n) }));
        } else {
            fill(Input::F32(unsafe { std::slice::from_raw_parts_mut(at as *mut f32, n) }));
        }
        Ok(())
    }

    /// `fill` で書いた入力（形 `s`）をモデル `i` に流し、名前の出力を置き場のまま `f` に渡す（写さない）。
    pub fn run_filled<R>(
        &mut self,
        i: usize,
        s: Shape,
        outputs: &[&str],
        f: impl FnOnce(&[View]) -> R,
    ) -> Result<R, String> {
        let n = s.c * s.w * s.h;
        self.request(i, u32::from(s.u8), if s.u8 { n } else { n * 4 }, outputs, f)
    }

    fn request<R>(
        &mut self,
        i: usize,
        kind: u32,
        len: usize,
        outputs: &[&str],
        f: impl FnOnce(&[View]) -> R,
    ) -> Result<R, String> {
        if let Some(why) = &self.lost {
            return Err(why.clone());
        }
        let names = outputs.join("\n");
        if names.len() > NAMES {
            return Err("出力の名前が長すぎます".into());
        }
        unsafe {
            let h = &mut *self.shm.head();
            h.model = i as u32;
            h.kind = kind;
            h.in_len = len as u64;
            h.names[..names.len()].copy_from_slice(names.as_bytes());
            h.names_len = names.len() as u32;
            let _ = SetEvent(self.proc.req);
            let started = Instant::now();
            let waits = [self.proc.done, self.proc.handle()];
            let mut slow = false;
            loop {
                let step = if slow { RUN_LIMIT.saturating_sub(started.elapsed()) } else { SLOW };
                let w = WaitForMultipleObjects(&waits, false, step.as_millis() as u32);
                if w == WAIT_OBJECT_0 {
                    break;
                }
                if w == WAIT_TIMEOUT && !slow {
                    slow = true;
                    eprintln!(
                        "NPU の呼び出しが {} 秒を超えています（{} 秒まで待ちます）",
                        SLOW.as_secs(),
                        RUN_LIMIT.as_secs()
                    );
                    continue;
                }
                let secs = started.elapsed().as_secs_f32();
                let why = if w == WAIT_TIMEOUT {
                    let _ = self.proc.child.kill();
                    format!("NPU の呼び出しが {secs:.1} 秒たっても返らないので、NPU の手伝いを止めました")
                } else {
                    let code = self.proc.exit_code().map_or("?".into(), |c| format!("{:#x}", c as u32));
                    format!("NPU の手伝いが落ちました（終了コード {code}、呼び出しの {secs:.1} 秒目）")
                };
                eprintln!("{why}");
                self.lost = Some(why.clone());
                return Err(why);
            }
            if slow {
                eprintln!("NPU の呼び出しが {:.1} 秒で返りました", started.elapsed().as_secs_f32());
            }
            let h = &*self.shm.head();
            let out = self.shm.base().add(HEAD + self.in_cap);
            let len = (h.out_len as usize).min(self.out_cap);
            if h.status != 0 {
                return Err(text(out, len as u64));
            }
            read_tensors(out, len, h.tensors as usize).map(|v| f(&v))
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn tensors_round_trip_through_the_shared_area() {
        let tensors = vec![
            Tensor { c: 2, h: 1, w: 3, data: vec![1.0, 2.0, 3.0, 4.0, 5.0, 6.0] },
            Tensor { c: 1, h: 2, w: 2, data: vec![-1.0, 0.5, 0.25, 9.0] },
        ];
        let mut area = vec![0u64; 64];
        let p = area.as_mut_ptr() as *mut u8;
        let views: Vec<View> = tensors.iter().map(Tensor::view).collect();
        let (n, len) = unsafe { write_tensors(p, 512, &views) }.unwrap();
        assert_eq!(n, 2);
        let back = unsafe { read_tensors(p, len as usize, n as usize) }.unwrap();
        assert_eq!(back.len(), 2);
        assert_eq!((back[0].c, back[0].h, back[0].w), (2, 1, 3));
        assert_eq!(back[0].data, tensors[0].data);
        assert_eq!((back[1].c, back[1].h, back[1].w), (1, 2, 2));
        assert_eq!(back[1].data, tensors[1].data);
        // 置き場に入らなければしくじる。途中で切れた物は読まない
        assert!(unsafe { write_tensors(p, 40, &views) }.is_err());
        assert!(unsafe { read_tensors(p, len as usize - 4, 2) }.is_err());
    }
}
