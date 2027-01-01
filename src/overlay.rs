//! 対象の窓 1 つにつき 1 枚のオーバーレイ（DirectComposition の窓）。
//!
//! オーバーレイは対象を owner にした非 topmost の窓なので、ほかの窓が対象にかぶさると、
//! オーバーレイもその裏に回る（対象に直接描いてあるように見える）。最小化では OS が一緒に隠す。
//! 訳は読み取りのスレッドが描き上げた画素で届き（Cmd::Show）、ここでは貼って並べるだけ。
//!
//! 守ること（2026-10-03 の実測による）:
//! - オーバーレイごとに専用のスレッド。owner と入力キューがつながるので、このスレッドで重い仕事
//!   （通信・OCR・文字を消す処理）をしない。止まると対象のアプリの入力にも響きうる。
//! - z 順を変えるのは作成時の 1 回だけ。対象が固まっていると、z 順を変える SetWindowPos は数秒止まる
//!   （移動・表示・非表示は止まらない）。以降は SWP_NOZORDER の移動だけにして、隠すのも DComp の
//!   不透明度で行う。
//! - 対象が閉じても owned の窓は残るので、EVENT_OBJECT_DESTROY と定期の IsWindow で自分で片付ける。
//! - 画面の取り込みから外しておく（窓の取り込みが owned の窓ごと写すので、自分の訳を読み直さないように）。

use std::cell::{Cell, RefCell};
use std::collections::HashMap;
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::mpsc::{self, Receiver, Sender};
use std::sync::{Arc, Mutex};
use std::thread::JoinHandle;
use std::time::{Duration, Instant};

use windows::core::{w, Interface, Result, PCWSTR};
use windows::Win32::Foundation::{COLORREF, HWND, LPARAM, LRESULT, POINT, WPARAM};
use windows::Win32::Graphics::Direct2D::Common::D2D_RECT_F;
use windows::Win32::Graphics::DirectComposition::{
    IDCompositionAnimation, IDCompositionDesktopDevice, IDCompositionSurface, IDCompositionTarget,
    IDCompositionVisual2, IDCompositionVisual3, DCOMPOSITION_OPACITY_MODE_LAYER,
};
use windows::Win32::System::LibraryLoader::GetModuleHandleW;
use windows::Win32::System::Threading::GetCurrentThreadId;
use windows::Win32::UI::Accessibility::{SetWinEventHook, UnhookWinEvent, HWINEVENTHOOK};
use windows::Win32::UI::WindowsAndMessaging::*;

use crate::geom::{self, Rect};
use crate::gfx::{rgba, Corner, Gfx};
use crate::look::render::Painted;
use crate::look::veil::{Tone, VeilArt};
use crate::panel::{Mode, Motion};

/// メインのスレッドへ: 知らせ（Event）が届いている。
pub const WM_APP_WAKE: u32 = WM_APP + 10;
/// オーバーレイの窓へ: 対象の窓の知らせ（WinEvent）がたまっている。
const WM_APP_KICK: u32 = WM_APP + 1;
/// オーバーレイのスレッドへ: 終わる。
const WM_APP_STOP: u32 = WM_APP + 2;
/// オーバーレイのスレッドへ: 応答の確認（wParam = 番号）。
const WM_APP_PING: u32 = WM_APP + 3;
/// オーバーレイのスレッドへ: 画面の取り込みから外すか（wParam = 1 で外す）。
const WM_APP_EXCLUDE: u32 = WM_APP + 4;
/// オーバーレイのスレッドへ: 指示（Cmd）が届いている。
const WM_APP_CMD: u32 = WM_APP + 5;
/// オーバーレイのスレッドへ: テスト用のカーソル位置（wParam = 1 で使う、lParam = x | y << 32）。
const WM_APP_FAKE_CURSOR: u32 = WM_APP + 6;

const CLASS: PCWSTR = w!("kasane_overlay");
const EX_STYLE: WINDOW_EX_STYLE = WINDOW_EX_STYLE(
    WS_EX_NOREDIRECTIONBITMAP.0 | WS_EX_LAYERED.0 | WS_EX_TRANSPARENT.0 | WS_EX_NOACTIVATE.0 | WS_EX_TOOLWINDOW.0,
);
/// 対象が生きているかを確かめる間隔（ms）。EVENT_OBJECT_DESTROY を取りこぼしたときの保険。
const ALIVE_CHECK_MS: u32 = 500;
/// 全体を出す・隠す（ドラッグ・非表示）
const FADE_IN_S: f64 = 0.12;
const FADE_OUT_S: f64 = 0.08;
/// 訳が 1 つ現れるとき（ユーザーの判定: 120 ms）
const BLOCK_FADE_IN_S: f64 = 0.12;
/// 訳を片付けるときのフェード（パネルで切れる。切ればすぐ消す）
const BLOCK_FADE_OUT_S: f64 = 0.15;
/// 訳を置き換えるとき（組み直し・書き換わった・同じ番号で描き直した）に、前の訳の和文を薄くする長さ。新しい訳が現れきる
/// まで（`BLOCK_FADE_IN_S` と少し）、前の訳の地は不透明のまま残す
const SWAP_S: f64 = BLOCK_FADE_IN_S + 0.03;
/// マウスを乗せたとき・外したときの原文への切り替え（ユーザーの判定: 0.1 秒）
const HOVER_FADE_S: f64 = 0.1;
/// 乗せて待ったとき（設定 `peek`）の、和文と地の不透明度: 地を薄くして原文をうっすら見せる。切り替えの長さ
const PEEK_TEXT: f32 = 0.9;
const PEEK_GROUND: f32 = 0.5;
const PEEK_FADE_S: f64 = 0.25;
/// カーソルを見る間隔（ms）。訳が出ている間だけ。
const HOVER_POLL_MS: u32 = 33;
const TIMER_ALIVE: usize = 1;
const TIMER_HOVER: usize = 2;
/// 選んだ直後に四隅の括弧を見せる長さ（秒）: 出る・とどまる・消える
const CORNER_TIMES: (f64, f64, f64) = (0.12, 1.0, 0.4);
const CORNER_COLOR: windows::Win32::Graphics::Direct2D::Common::D2D1_COLOR_F = rgba(0.25, 1.00, 0.68, 0.90);
/// プライベートの間、四隅に出したままにする括弧の色（濃い紺）
const PRIVATE_CORNER_COLOR: windows::Win32::Graphics::Direct2D::Common::D2D1_COLOR_F = rgba(0.10, 0.16, 0.50, 0.95);

/// 隠している理由（ビット）。どれか 1 つでも立っていれば見えない。
const HIDE_DRAG: u8 = 1;
const HIDE_TARGET_HIDDEN: u8 = 2;
const HIDE_CLOAKED: u8 = 4;

/// オーバーレイのスレッドからの知らせ。窓は isize で運ぶ（HWND はスレッドをまたげない）。
#[derive(Debug)]
pub enum Event {
    Ready {
        target: isize,
        overlay: isize,
        ms: f64,
    },
    Failed {
        target: isize,
        reason: String,
    },
    Ended {
        target: isize,
        reason: &'static str,
    },
    Pong {
        target: isize,
        id: usize,
    },
    /// 出している訳の数が変わった。`uploads` はこれまでに訳の絵を貼った回数（描き直しの回数を数える用）。
    Shown {
        target: isize,
        count: usize,
        uploads: u64,
    },
}

impl Event {
    pub fn target(&self) -> isize {
        match self {
            Event::Ready { target, .. }
            | Event::Failed { target, .. }
            | Event::Ended { target, .. }
            | Event::Pong { target, .. }
            | Event::Shown { target, .. } => *target,
        }
    }
}

/// オーバーレイへの指示。座標はオーバーレイの窓（= 対象の窓の枠）の左上が原点。
pub enum Cmd {
    /// 訳を 1 つ出す。同じ `key` があれば差し替える。`hover` にカーソルが入ると原文を見せる。
    Show {
        key: u64,
        x: i32,
        y: i32,
        painted: Painted,
        hover: Rect,
        /// 文字の箱の下にはみ出した訳（ほかの訳より手前に置く）
        top: bool,
        /// 置く入れ物（0 = 窓そのもの。それ以外は Container で作った入れ物の子にして、その外枠で切る）
        container: u32,
    },
    /// 入れ物（見えている範囲: 文書・ブラウザの表示域など）を作る・外枠を直す。`clip` は窓の枠からの相対。
    Container {
        id: u32,
        clip: Rect,
    },
    /// 入れ物の中身をまとめてずらす（中に置いた訳を全部、1 回で。外枠は動かない）。
    ScrollContainer {
        id: u32,
        dx: i32,
        dy: i32,
        /// その位置を見た絵を撮った時刻（100 ns。分からなければ 0）。先読みの速さはこの時刻どうしで測る
        at: i64,
    },
    /// 入れ物の中身が止まった（新しい絵で動いていなかった）: 先読みをやめて実際の位置へ戻す。
    SettleContainer {
        id: u32,
    },
    /// 入れ物を片付ける（中に置いた訳も）。
    RemoveContainer {
        id: u32,
    },
    /// 吹き出し: 文の右上に小さな印を出し、`hover` にカーソルが入ると和訳の吹き出しを見せる
    /// （0.8 倍でも枠に入らなかった文など）。
    Note {
        key: u64,
        x: i32,
        y: i32,
        marker: Painted,
        chip_x: i32,
        chip_y: i32,
        chip: Painted,
        hover: Rect,
    },
    /// 翻訳を待っている印（文の下の細い線。ゆっくり明滅する）。`over` があれば、その番号の訳に重ねる（再翻訳。訳の
    /// visual の子にするので、訳と一緒に動き、訳の裏に隠れない。`x`・`y` は、その訳の絵の左上から）
    Pending {
        key: u64,
        x: i32,
        y: i32,
        painted: Painted,
        over: Option<u64>,
    },
    /// 翻訳を待っている印（文に重ねる薄い矩形。ふわっと現れ、動かない。look/veil.rs）。`x`・`y` は矩形の左上。
    /// `over` は `Pending` と同じ
    Veil {
        key: u64,
        x: i32,
        y: i32,
        art: Box<VeilArt>,
        over: Option<u64>,
    },
    /// 下の画素が変わった（スクロール・書き換え）ので隠す / 確かめ終わったので戻す。
    Pause {
        key: u64,
        paused: bool,
    },
    /// 手前の物に隠れた字の所を、訳から切り抜く（`None` で戻す）。`cut` は窓の枠からの相対（pipeline/occlusion.rs）。
    Cut {
        key: u64,
        cut: Option<Rect>,
    },
    /// 描き直さずに位置だけずらす（スクロールなど）。見た目は前の位置からなめらかにつなぐ（§17.3）。
    Move {
        key: u64,
        dx: i32,
        dy: i32,
        /// その位置を見た絵を撮った時刻（100 ns。分からなければ 0）
        at: i64,
    },
    /// 字が止まった（新しい絵で動いていなかった）: 先読みをやめて実際の位置へ戻す。
    Settle {
        key: u64,
    },
    /// 表示中の訳の地を次の合成で差し替える（§17.2）。
    Ground {
        key: u64,
        w: u32,
        h: u32,
        pixels: Vec<u8>,
    },
    Remove {
        key: u64,
    },
    /// 置き換えで片付ける（新しい訳がすぐあとに同じ所へ出る: 組み直し・書き換わった訳）。新しい訳が現れきるまで、
    /// 前の訳の地は不透明のまま残し、和文だけを同じ長さで薄くする（地も一緒に薄くすると、途中で原文が透けた）
    Retire {
        key: u64,
    },
    /// 読み上げソフトに出す・出さないと、出す字（screen_reader.rs。`on` が偽なら窓口を UIA から切り離す）。
    Expose {
        on: bool,
        lines: Vec<crate::screen_reader::Line>,
    },
    /// 新しく出た字を、読み上げソフトに知らせる（UIA のお知らせ。出していなければ何もしない）。
    Say {
        text: String,
    },
}

/// 読み取りのスレッドがオーバーレイに指示を送る口。
#[derive(Clone)]
pub struct Feeder {
    tx: Sender<Cmd>,
    tid: u32,
    excluded: Arc<AtomicBool>,
}

impl Feeder {
    /// 試験用: オーバーレイの代わりに、送った指示を受け取る口を返す（このスレッドで送る）。
    #[cfg(test)]
    pub fn to_here() -> (Self, std::sync::mpsc::Receiver<Cmd>) {
        let (tx, rx) = std::sync::mpsc::channel();
        let mut msg = windows::Win32::UI::WindowsAndMessaging::MSG::default();
        let tid = unsafe {
            // 知らせ（PostThreadMessage）を受けられるように、このスレッドのメッセージの列を作る
            let _ = windows::Win32::UI::WindowsAndMessaging::PeekMessageW(
                &mut msg,
                None,
                0,
                0,
                windows::Win32::UI::WindowsAndMessaging::PM_NOREMOVE,
            );
            windows::Win32::System::Threading::GetCurrentThreadId()
        };
        (Self { tx, tid, excluded: Arc::default() }, rx)
    }

    /// オーバーレイが画面の取り込みから外れているか。外れていない間（自動テストが画素を確かめている間）は、
    /// 画面を取り込むと自分の訳が写るので、取り込まないこと。
    pub fn capture_safe(&self) -> bool {
        self.excluded.load(Ordering::SeqCst)
    }

    /// 送る。オーバーレイが終わっていれば false。
    pub fn send(&self, cmd: Cmd) -> bool {
        self.tx.send(cmd).is_ok() && unsafe { PostThreadMessageW(self.tid, WM_APP_CMD, WPARAM(0), LPARAM(0)).is_ok() }
    }
}

/// オーバーレイの窓のクラスを登録する。起動時に 1 回。
pub fn register_class() -> Result<()> {
    unsafe {
        let instance = GetModuleHandleW(None)?;
        let wc = WNDCLASSEXW {
            cbSize: std::mem::size_of::<WNDCLASSEXW>() as u32,
            lpfnWndProc: Some(wndproc),
            hInstance: instance.into(),
            lpszClassName: CLASS,
            ..Default::default()
        };
        if RegisterClassExW(&wc) == 0 {
            return Err(windows::core::Error::from_win32());
        }
    }
    Ok(())
}

unsafe extern "system" fn wndproc(h: HWND, m: u32, w: WPARAM, l: LPARAM) -> LRESULT {
    match m {
        // 当たり判定なし・触れられても前面に出ない（WS_EX_TRANSPARENT と二重の守り）
        WM_NCHITTEST => LRESULT(HTTRANSPARENT as isize),
        WM_MOUSEACTIVATE => LRESULT(MA_NOACTIVATE as isize),
        WM_POINTERACTIVATE => LRESULT(PA_NOACTIVATE as isize),
        // 読み上げソフトに字を出している間だけ、UIA の窓口を返す（screen_reader.rs）
        WM_GETOBJECT => match crate::screen_reader::on_get_object(h, w, l) {
            Some(r) => r,
            None => DefWindowProcW(h, m, w, l),
        },
        _ => DefWindowProcW(h, m, w, l),
    }
}

struct Handle {
    tid: u32,
    join: Option<JoinHandle<()>>,
    cmd: Sender<Cmd>,
    excluded: Arc<AtomicBool>,
}

/// メインのスレッドが持つ、オーバーレイの一覧。知らせは `WM_APP_WAKE` で起こしてから `drain` で受け取る。
pub struct Overlays {
    live: HashMap<isize, Handle>,
    tx: Sender<Event>,
    rx: Receiver<Event>,
    main_tid: u32,
    /// 対象ごとの、訳の絵を貼った回数（最後に届いた Shown の値）
    uploads: HashMap<isize, u64>,
}

impl Overlays {
    pub fn new() -> Self {
        let (tx, rx) = mpsc::channel();
        Self { live: HashMap::new(), tx, rx, main_tid: unsafe { GetCurrentThreadId() }, uploads: HashMap::new() }
    }

    pub fn is_on(&self, target: HWND) -> bool {
        self.live.contains_key(&(target.0 as isize))
    }

    /// 対象にオーバーレイを重ね始める。結果は Ready か Failed で届く。
    pub fn start(&mut self, target: HWND) {
        let key = target.0 as isize;
        if self.live.contains_key(&key) {
            return;
        }
        let (tid_tx, tid_rx) = mpsc::channel();
        let (cmd, cmds) = mpsc::channel();
        let (tx, main_tid) = (self.tx.clone(), self.main_tid);
        let excluded = Arc::new(AtomicBool::new(false));
        let flag = excluded.clone();
        let join = std::thread::Builder::new()
            .name("kasane-overlay".into())
            .spawn(move || run(key, tid_tx, tx, main_tid, cmds, flag))
            .expect("failed to spawn the overlay thread");
        // スレッドは最初にメッセージキューを作ってから番号を返すので、すぐ届く
        let tid = tid_rx.recv().unwrap_or(0);
        self.live.insert(key, Handle { tid, join: Some(join), cmd, excluded });
    }

    /// 対象のオーバーレイに指示を送る口。
    pub fn feeder(&self, target: HWND) -> Option<Feeder> {
        self.live.get(&(target.0 as isize)).map(|h| Feeder {
            tx: h.cmd.clone(),
            tid: h.tid,
            excluded: h.excluded.clone(),
        })
    }

    /// 重ねるのをやめる。片付いたら Ended が届く。
    pub fn stop(&self, target: HWND) {
        self.post(target, WM_APP_STOP, 0, 0);
    }

    /// オーバーレイのスレッドが応答するかを確かめる。Pong で返ってくる。
    pub fn ping(&self, target: HWND, id: usize) {
        self.post(target, WM_APP_PING, id, 0);
    }

    /// 画面の取り込み（WGC・BitBlt・録画）から外すかを切り替える。既定は外す。
    /// 外したままだと画素で描画を確かめられないので、自動テストのときだけ外さない。
    pub fn set_excluded_from_capture(&self, target: HWND, on: bool) {
        self.post(target, WM_APP_EXCLUDE, on as usize, 0);
    }

    /// すべてのオーバーレイを、画面の取り込みから外す / 写す（操作パネルの「録画に写す」）。
    pub fn set_excluded_all(&self, on: bool) {
        for h in self.live.values() {
            unsafe {
                let _ = PostThreadMessageW(h.tid, WM_APP_EXCLUDE, WPARAM(on as usize), LPARAM(0));
            }
        }
    }

    /// テスト用: カーソルがここにあることにする（None で本物のカーソルに戻す）。画面の物理 px。
    pub fn set_fake_cursor(&self, target: HWND, at: Option<(i32, i32)>) {
        match at {
            Some((x, y)) => {
                self.post(target, WM_APP_FAKE_CURSOR, 1, (x as u32 as u64 | (y as u32 as u64) << 32) as isize)
            }
            None => self.post(target, WM_APP_FAKE_CURSOR, 0, 0),
        }
    }

    fn post(&self, target: HWND, msg: u32, w: usize, l: isize) {
        if let Some(h) = self.live.get(&(target.0 as isize)) {
            unsafe {
                let _ = PostThreadMessageW(h.tid, msg, WPARAM(w), LPARAM(l));
            }
        }
    }

    /// これまでに訳の絵を貼った回数（描き直しを数える用。`drain` で届いた分まで）。
    pub fn uploads(&self, target: HWND) -> u64 {
        self.uploads.get(&(target.0 as isize)).copied().unwrap_or(0)
    }

    /// 届いた知らせを取り出す。終わったスレッドはここで片付ける。
    pub fn drain(&mut self) -> Vec<Event> {
        let events: Vec<Event> = self.rx.try_iter().collect();
        for e in &events {
            if let Event::Shown { target, uploads, .. } = e {
                self.uploads.insert(*target, *uploads);
            }
            if matches!(e, Event::Ended { .. } | Event::Failed { .. }) {
                if let Some(mut h) = self.live.remove(&e.target()) {
                    if let Some(j) = h.join.take() {
                        let _ = j.join();
                    }
                }
            }
        }
        events
    }
}

impl Drop for Overlays {
    fn drop(&mut self) {
        for h in self.live.values() {
            unsafe {
                let _ = PostThreadMessageW(h.tid, WM_APP_STOP, WPARAM(0), LPARAM(0));
            }
        }
        for (_, mut h) in self.live.drain() {
            if let Some(j) = h.join.take() {
                let _ = j.join();
            }
        }
    }
}

// ---- ここから下はオーバーレイのスレッドで動く ----

thread_local! {
    static STATE: RefCell<Option<State>> = const { RefCell::new(None) };
    /// 画面の取り込みから外れているか（読み取りのスレッドと共有）
    static EXCLUDED: RefCell<Option<Arc<AtomicBool>>> = const { RefCell::new(None) };
    /// WinEvent のコールバックがためる、対象の窓の知らせ。
    static PENDING: RefCell<Vec<u32>> = const { RefCell::new(Vec::new()) };
    static TARGET: Cell<isize> = const { Cell::new(0) };
    static OVERLAY: Cell<isize> = const { Cell::new(0) };
}

fn run(
    target: isize,
    tid_tx: Sender<u32>,
    tx: Sender<Event>,
    main_tid: u32,
    cmds: Receiver<Cmd>,
    excluded: Arc<AtomicBool>,
) {
    EXCLUDED.with(|e| *e.borrow_mut() = Some(excluded));
    unsafe {
        let mut msg = MSG::default();
        let _ = PeekMessageW(&mut msg, None, 0, 0, PM_NOREMOVE); // メッセージキューを作る
    }
    let _ = tid_tx.send(unsafe { GetCurrentThreadId() });
    let send = |e: Event| {
        let _ = tx.send(e);
        unsafe {
            let _ = PostThreadMessageW(main_tid, WM_APP_WAKE, WPARAM(0), LPARAM(0));
        }
    };

    let started = Instant::now();
    let t = HWND(target as *mut _);
    let state = match State::create(t) {
        Ok(s) => s,
        Err(reason) => return send(Event::Failed { target, reason }),
    };
    let ov = state.ov;
    TARGET.set(target);
    OVERLAY.set(ov.0 as isize);
    let hooks = install_hooks(t);
    STATE.with(|s| *s.borrow_mut() = Some(state));
    send(Event::Ready { target, overlay: ov.0 as isize, ms: started.elapsed().as_secs_f64() * 1000.0 });

    let reason = message_loop(t, ov, &cmds, &|e| send(e), target);

    for h in hooks {
        unsafe {
            let _ = UnhookWinEvent(h);
        }
    }
    STATE.with(|s| s.borrow_mut().take()); // DComp を先に手放す
    crate::screen_reader::release(ov);
    unsafe {
        let _ = DestroyWindow(ov);
    }
    send(Event::Ended { target, reason });
}

/// 画面の取り込みから外す（`Overlays::set_excluded_from_capture` の説明を参照）。
/// 共有の印は、外すときは外したあとに立て、戻すときは戻す前に下ろす（読み取りが自分の訳を写さないように）。
fn exclude_from_capture(ov: HWND, on: bool) {
    let flag = EXCLUDED.with(|e| e.borrow().clone());
    if !on {
        if let Some(f) = &flag {
            f.store(false, Ordering::SeqCst);
        }
    }
    let ok = unsafe { SetWindowDisplayAffinity(ov, if on { WDA_EXCLUDEFROMCAPTURE } else { WDA_NONE }).is_ok() };
    if on && ok {
        if let Some(f) = &flag {
            f.store(true, Ordering::SeqCst);
        }
    }
}

fn with_state<R>(f: impl FnOnce(&mut State) -> R) -> Option<R> {
    STATE.with(|s| s.borrow_mut().as_mut().map(f))
}

fn message_loop(t: HWND, ov: HWND, cmds: &Receiver<Cmd>, send: &dyn Fn(Event), target: isize) -> &'static str {
    unsafe {
        SetTimer(Some(ov), TIMER_ALIVE, ALIVE_CHECK_MS, None);
        let mut msg = MSG::default();
        loop {
            let r = GetMessageW(&mut msg, None, 0, 0);
            if r.0 <= 0 {
                return "スレッドの終了";
            }
            if msg.hwnd.is_invalid() {
                match msg.message {
                    WM_APP_STOP => return "解除",
                    WM_APP_PING => send(Event::Pong { target, id: msg.wParam.0 }),
                    WM_APP_EXCLUDE => exclude_from_capture(ov, msg.wParam.0 != 0),
                    WM_APP_CMD => {
                        let batch: Vec<Cmd> = cmds.try_iter().collect();
                        if !batch.is_empty() {
                            if let Some((count, uploads)) = with_state(|st| st.apply(batch)) {
                                send(Event::Shown { target, count, uploads });
                            }
                        }
                    }
                    WM_APP_FAKE_CURSOR => {
                        let at = (msg.wParam.0 != 0).then(|| {
                            let v = msg.lParam.0 as u64;
                            (v as u32 as i32, (v >> 32) as u32 as i32)
                        });
                        with_state(|st| {
                            st.fake_cursor = at;
                            st.hover();
                        });
                    }
                    _ => {}
                }
            }
            if msg.message == WM_TIMER {
                match msg.wParam.0 {
                    TIMER_ALIVE if !IsWindow(Some(t)).as_bool() => return "対象の窓が閉じた",
                    TIMER_ALIVE => {
                        with_state(State::sync_private);
                    }
                    TIMER_HOVER => {
                        with_state(|st| {
                            st.hover();
                            if !st.fading.is_empty() {
                                st.sweep();
                                st.update_hover_timer();
                            }
                        });
                    }
                    _ => {}
                }
            }
            let _ = TranslateMessage(&msg);
            DispatchMessageW(&msg);
            if let Some(reason) = handle_pending() {
                return reason;
            }
        }
    }
}

/// 対象の窓の知らせを受ける。コールバックの中では何もせず、ためて自分の窓を起こすだけ。
unsafe extern "system" fn on_win_event(
    _hook: HWINEVENTHOOK,
    event: u32,
    hwnd: HWND,
    id_object: i32,
    id_child: i32,
    _thread: u32,
    _time: u32,
) {
    if id_object != OBJID_WINDOW.0 || id_child != CHILDID_SELF as i32 || hwnd.0 as isize != TARGET.get() {
        return;
    }
    PENDING.with(|p| p.borrow_mut().push(event));
    let _ = PostMessageW(Some(HWND(OVERLAY.get() as *mut _)), WM_APP_KICK, WPARAM(0), LPARAM(0));
}

fn install_hooks(t: HWND) -> Vec<HWINEVENTHOOK> {
    let mut pid = 0u32;
    unsafe { GetWindowThreadProcessId(t, Some(&mut pid)) };
    let ranges = [
        (EVENT_SYSTEM_MOVESIZESTART, EVENT_SYSTEM_MOVESIZEEND),
        (EVENT_SYSTEM_MINIMIZESTART, EVENT_SYSTEM_MINIMIZEEND),
        (EVENT_OBJECT_DESTROY, EVENT_OBJECT_HIDE), // DESTROY, SHOW, HIDE
        (EVENT_OBJECT_LOCATIONCHANGE, EVENT_OBJECT_LOCATIONCHANGE),
        (EVENT_OBJECT_CLOAKED, EVENT_OBJECT_UNCLOAKED),
    ];
    ranges
        .iter()
        .map(|&(lo, hi)| unsafe { SetWinEventHook(lo, hi, None, Some(on_win_event), pid, 0, WINEVENT_OUTOFCONTEXT) })
        .filter(|h| !h.is_invalid())
        .collect()
}

/// たまった知らせを処理する。終わるべきなら理由を返す。
fn handle_pending() -> Option<&'static str> {
    let events = PENDING.with(|p| std::mem::take(&mut *p.borrow_mut()));
    if events.is_empty() {
        return None;
    }
    STATE.with(|s| {
        let mut guard = s.borrow_mut();
        let st = guard.as_mut()?;
        let mut moved = false;
        for ev in events {
            match ev {
                EVENT_OBJECT_DESTROY => return Some("対象の窓が閉じた"),
                EVENT_SYSTEM_MOVESIZESTART => st.set_hidden(HIDE_DRAG, true),
                EVENT_SYSTEM_MOVESIZEEND => {
                    // 位置を合わせてから出す
                    st.hidden &= !HIDE_DRAG;
                    st.follow();
                    st.apply_visibility();
                }
                EVENT_OBJECT_LOCATIONCHANGE | EVENT_SYSTEM_MINIMIZEEND => moved = true,
                EVENT_OBJECT_HIDE => st.set_hidden(HIDE_TARGET_HIDDEN, true),
                EVENT_OBJECT_SHOW => {
                    st.hidden &= !HIDE_TARGET_HIDDEN;
                    st.follow();
                    st.apply_visibility();
                }
                EVENT_OBJECT_CLOAKED => st.set_hidden(HIDE_CLOAKED, true),
                EVENT_OBJECT_UNCLOAKED => st.set_hidden(HIDE_CLOAKED, false),
                _ => {}
            }
        }
        if moved {
            st.follow();
        }
        None
    })
}

/// 字が動いたときの、訳を次の位置まで動かすのにかける時間の下限・上限（秒。§17.3）。続けて動いているときは、前に
/// ずらしてからの時間（= 次の絵が届くまでの見込み）でつなぐ
const GLIDE_MIN_S: f64 = 0.03;
const GLIDE_MAX_S: f64 = 0.1;
/// これより間があいたら、動きは続いていない（先読みしない）
const GLIDE_GAP_S: f64 = 0.15;
/// 先読みで行き過ぎた分を戻す時間
const GLIDE_BACK_S: f64 = 0.12;
/// 先読みする量の上限（物理 px。拡大率を掛ける）
const GLIDE_LEAD_PX: f32 = 24.0;
/// 先読み: 位置を見た絵を撮ってから、その速さで進めてよい長さ（それより先は、次の絵が来るまで待つ）
const PREDICT_MAX_S: f64 = 0.1;
/// 先読み: 速さを測るのに使う点の数と、さかのぼる長さ（100 ns）
const PREDICT_POINTS: usize = 6;
/// 1 px 単位で見た 2 つの位置の差に、丸めで普通に入る誤差
const ROUNDING_PX: f32 = 0.5;
const PREDICT_WINDOW_100NS: i64 = 1_200_000;
/// 先読み: 見えている位置から先読みの道へ移る長さ（1 回の合成ほど）
const CONVERGE_S: f64 = 0.016;
/// 先読み: 進み終えてから、次の位置が届かなければ実際の位置へ戻り始めるまで
const BACK_AFTER_S: f64 = 0.03;
/// 止まったと分かったとき、実際の位置へ戻る長さ
const SETTLE_S: f64 = 0.03;

/// 動きの試し（`kasane bench motion`）の記録の 1 つ（時刻は lag::now_100ns、位置はオーバーレイの (横, 縦) の px）。
/// 訳の見えている位置 = 入れ物の位置（`Container` の動き。はじめは `Show` の `oy`）+ 入れ物の中の位置（`Show` の `rel`、
/// `Glide` の動き）。
#[derive(Clone, Copy, Debug)]
pub enum MotionEvent {
    Show { t: i64, key: u64, container: u32, rel: (f32, f32), origin: (f32, f32) },
    Glide { t: i64, key: u64, x: Curve, y: Curve },
    Container { t: i64, id: u32, x: Curve, y: Curve },
    Pause { t: i64, key: u64, paused: bool },
    Remove { t: i64, key: u64 },
}

/// 動きの試しの記録（試しのときだけ Some）。
pub static MOTION_LOG: Mutex<Option<Vec<MotionEvent>>> = Mutex::new(None);

fn log_motion(e: MotionEvent) {
    if let Ok(mut g) = MOTION_LOG.lock() {
        if let Some(v) = g.as_mut() {
            v.push(e);
        }
    }
}

/// 位置の曲線（1 つの向き）。区間 i は `segs[i].0` 秒から始まり、値 = c0 + c1·s + c2·s² + c3·s³（s は区間の始まりからの秒）。
/// `end` 秒からは `last` にとどまる。DComp のアニメーションと、動きの試しの記録（見えていた位置の計算）の両方に使う
#[derive(Clone, Copy, Debug, Default, PartialEq)]
pub struct Curve {
    n: usize,
    segs: [(f64, f32, f32, f32, f32); 4],
    end: f64,
    last: f32,
}

impl Curve {
    /// `v` にとどまる。
    pub fn rest(v: f32) -> Self {
        Curve { last: v, ..Default::default() }
    }

    fn push(&mut self, begin: f64, c0: f32, c1: f32, c2: f32) {
        self.push3(begin, c0, c1, c2, 0.0);
    }

    fn push3(&mut self, begin: f64, c0: f32, c1: f32, c2: f32, c3: f32) {
        if self.n < self.segs.len() {
            self.segs[self.n] = (begin, c0, c1, c2, c3);
            self.n += 1;
        }
    }

    /// 位置 `a`・速さ `u`（px/秒）から、`dur` 秒かけて位置 `b`・速さ `v` へ、位置も速さもつながる 3 次の区間を
    /// `begin` 秒から足す。
    fn hermite(&mut self, begin: f64, a: f32, u: f32, b: f32, v: f32, dur: f64) {
        let (t, d) = (dur as f32, b - a);
        self.push3(begin, a, u, (3.0 * d - (2.0 * u + v) * t) / (t * t), (-2.0 * d + (u + v) * t) / (t * t * t));
    }

    /// 始めてから `t` 秒の速さ（px/秒）。区間が終わっていれば 0。
    fn vel(&self, t: f64) -> f32 {
        if self.n == 0 || t >= self.end {
            return 0.0;
        }
        let t = t.max(0.0);
        let i = (0..self.n).rev().find(|&i| self.segs[i].0 <= t).unwrap_or(0);
        let (b, _, c1, c2, c3) = self.segs[i];
        let s = (t - b) as f32;
        c1 + 2.0 * c2 * s + 3.0 * c3 * s * s
    }

    /// `a` から `b` へ `dur` 秒でゆっくり止まる（2 次）区間を `begin` 秒から足す。
    fn ease(&mut self, begin: f64, a: f32, b: f32, dur: f64) {
        let d = dur as f32;
        self.push(begin, a, 2.0 * (b - a) / d, -(b - a) / (d * d));
    }

    /// 始めてから `t` 秒の値。
    pub fn at(&self, t: f64) -> f32 {
        if self.n == 0 || t >= self.end {
            return self.last;
        }
        let t = t.max(0.0);
        let i = (0..self.n).rev().find(|&i| self.segs[i].0 <= t).unwrap_or(0);
        let (b, c0, c1, c2, c3) = self.segs[i];
        let s = (t - b) as f32;
        c0 + c1 * s + c2 * s * s + c3 * s * s * s
    }

    /// visual の位置に当てる（区間が無ければすぐその値に）。
    fn apply(
        &self,
        dcomp: &IDCompositionDesktopDevice,
        set: impl Fn(Option<&IDCompositionAnimation>, f32),
    ) -> Result<()> {
        if self.n == 0 {
            set(None, self.last);
            return Ok(());
        }
        unsafe {
            let anim = dcomp.CreateAnimation()?;
            for &(b, c0, c1, c2, c3) in &self.segs[..self.n] {
                anim.AddCubic(b, c0, c1, c2, c3)?;
            }
            anim.End(self.end, self.last)?;
            set(Some(&anim), self.last);
        }
        Ok(())
    }
}

/// 位置の動き（§17.3）: いま見えている位置から行き先へ、DComp のアニメーションでつなぐ。見えている位置はここで計算する
/// （DComp からは読めない）。
/// - 先読み（Predict）: 位置を見た絵を撮った時刻どうしで速さを測り（直近の数点の一次の当てはめ）、
///   「撮ってから画面に出るまで」の分だけ先の位置に置いて、その速さで進み続ける（見てから `PREDICT_MAX_S` まで、
///   先読みの量は `GLIDE_LEAD_PX` まで）。次の位置が届けば置き直し、止まったと分かれば（`settle`）すぐ実際の位置へ戻る。
///   何も届かなければ、少し待って実際の位置へ戻る
/// - なめらか（Smooth）: 前の位置から行き先へ、前にずらしてからの時間でつなぐ
/// - すぐ跳ぶ（Jump）: 行き先へ跳ぶ
/// - 先読みへ跳ぶ（Leap）: 先読みの位置へ跳び、行き過ぎた分と小さなずれだけを溶かす
#[derive(Clone, Copy, Default)]
struct Glide {
    t0: Option<Instant>,
    x: Curve,
    y: Curve,
    to: (f32, f32),
    /// 前にずらした時刻（なめらかのつなぐ時間・続いているか）
    last: Option<Instant>,
    /// 先読みの材料: 位置を見た絵を撮った時刻（100 ns）と、そのときの行き先（古い順）
    hist: [(i64, f32, f32); PREDICT_POINTS],
    hist_n: usize,
}

impl Glide {
    /// 止まっている位置 `to` に置いた。
    fn rest(to: (f32, f32)) -> Self {
        Glide { to, x: Curve::rest(to.0), y: Curve::rest(to.1), ..Default::default() }
    }

    /// 時刻 `now` に見えている位置。
    fn at(&self, now: Instant) -> (f32, f32) {
        let Some(t0) = self.t0 else { return self.to };
        let t = now.saturating_duration_since(t0).as_secs_f64();
        (self.x.at(t), self.y.at(t))
    }

    /// 時刻 `now` に見えている速さ（px/秒。止まっていれば 0）。
    fn vel(&self, now: Instant) -> (f32, f32) {
        let Some(t0) = self.t0 else { return (0.0, 0.0) };
        let t = now.saturating_duration_since(t0).as_secs_f64();
        let cap = |v: f32| v.clamp(-FLOW_MAX_SPEED, FLOW_MAX_SPEED);
        (cap(self.x.vel(t)), cap(self.y.vel(t)))
    }

    /// 撮った時刻 `at` に `to` にあったと覚える（古い物・窓より前の物は捨てる）。
    fn remember(&mut self, at: i64, to: (f32, f32)) {
        let keep: Vec<(i64, f32, f32)> =
            self.hist[..self.hist_n].iter().copied().filter(|h| h.0 < at && at - h.0 <= PREDICT_WINDOW_100NS).collect();
        let skip = (keep.len() + 1).saturating_sub(PREDICT_POINTS);
        self.hist_n = 0;
        for h in keep.into_iter().skip(skip).chain(std::iter::once((at, to.0, to.1))) {
            self.hist[self.hist_n] = h;
            self.hist_n += 1;
        }
    }

    /// 先読みに使う速さ（px/秒）と、最後の 2 点の間（秒）。速さは、撮った時刻に対する一次の当てはめの傾きと、
    /// 最後の 2 点の傾きの、小さい方（向きが違えば 0: 折り返し）。止まりかけ（ホイールの減速）で行き過ぎない。
    /// 2 点・8 ms に満たなければ None。
    fn velocity(&self) -> Option<((f32, f32), f64)> {
        let h = &self.hist[..self.hist_n];
        let (fit, n) = (self.fit()?, h.len());
        let dt = (h[n - 1].0 - h[n - 2].0) as f64 / 1e7;
        if dt <= 0.0 {
            return None;
        }
        let last = ((h[n - 1].1 - h[n - 2].1) / dt as f32, (h[n - 1].2 - h[n - 2].2) / dt as f32);
        let pick = |w: f32, l: f32| {
            if w * l <= 0.0 {
                0.0
            } else if w.abs() < l.abs() {
                w
            } else {
                l
            }
        };
        Some(((pick(fit.0, last.0), pick(fit.1, last.1)), dt))
    }

    /// 先読みを始めるときだけ徐々に効かせる。反転した軸は新しい向きの観測から数え直す。
    fn lead_gain(&self, v: f32, position: fn(&(i64, f32, f32)) -> f32) -> f32 {
        let h = &self.hist[..self.hist_n];
        let Some(last) = h.last() else { return 0.0 };
        let mut first = last.0;
        for p in h.windows(2).rev() {
            if (position(&p[1]) - position(&p[0])) * v <= 0.0 {
                break;
            }
            first = p[0].0;
        }
        ((last.0 - first) as f32 / 500_000.0).clamp(0.0, 1.0)
    }

    /// 先読みへ跳ぶ（`leap`）に使う最近の速さ（px/秒）と、測った長さ（秒）。位置は 1 px 単位でしか見えないので、1 コマの差
    /// だけでは ±60 px/秒 揺れる: 当てはめの速さを元に、30 ms 以上前の点（無ければ、いちばん古い点）からと、直前の点からの
    /// 動きに丸めの分を足しても届かないときだけ、届く所まで下げる（減速にはすぐ効き、等速では揺れない）。
    /// 向きが違えば 0（折り返し）
    fn recent(&self) -> Option<((f32, f32), f32)> {
        let fit = self.fit()?;
        let (new, old) = self.hist[..self.hist_n].split_last()?;
        let from = old.iter().rfind(|p| new.0 - p.0 >= 300_000).or(old.first())?;
        let prev = old.last()?;
        let (s, step) = ((new.0 - from.0) as f32 / 1e7, (new.0 - prev.0) as f32 / 1e7);
        let one = |f: f32, d: f32, last: f32| {
            if f * d <= 0.0 || f * last <= 0.0 {
                return 0.0;
            }
            // 直前の 1 コマは短く、丸めの誤差が速さに大きく出るので、いちばん悪いとき（1 px）まで見込む
            f.signum() * f.abs().min((d.abs() + ROUNDING_PX) / s).min((last.abs() + 2.0 * ROUNDING_PX) / step)
        };
        (step > 0.0).then(|| {
            ((one(fit.0, new.1 - from.1, new.1 - prev.1), one(fit.1, new.2 - from.2, new.2 - prev.2)), s)
        })
    }

    /// 1 px 未満の位置: 動きの当てはめが言う最後の点の位置と、見えた（1 px 単位の）位置との差。丸めで説明できる差だけ
    fn fraction(&self) -> (f32, f32) {
        let h = &self.hist[..self.hist_n];
        let Some(v) = self.fit().filter(|_| h.len() >= 4) else { return (0.0, 0.0) };
        let new = h[h.len() - 1];
        let one = |v: f32, p: fn(&(i64, f32, f32)) -> f32| {
            let line = h.iter().map(|q| p(q) + v * (new.0 - q.0) as f32 / 1e7).sum::<f32>() / h.len() as f32;
            let d = line - p(&new);
            if d.abs() <= 1.0 { d.clamp(-0.5, 0.5) } else { 0.0 }
        };
        (one(v.0, |p| p.1), one(v.1, |p| p.2))
    }

    /// 遅くなっているとき、`ahead` 秒先までに進む長さが、最近の速さのまま進むときの何倍か（0〜1。軸ごと）。遅くなって
    /// いなければ 1。先読みの効き具合を、減速の度合いに合わせてなだらかに変える
    fn slowing(&self, ahead: f64) -> (f32, f32) {
        let h = &self.hist[..self.hist_n];
        let (Some(fit), Some((last, s))) = (self.fit(), self.recent()) else { return (1.0, 1.0) };
        // 当てはめの速さと最近の速さが、それぞれ真ん中の時刻の速さだとみなしたときの、時刻の差
        let apart = ((h[h.len() - 1].0 - h[0].0) as f32 / 1e7 - s) / 2.0;
        if h.len() < 4 || apart < 0.004 {
            return (1.0, 1.0);
        }
        let ahead = ahead as f32;
        let one = |f: f32, l: f32| {
            if l * f <= 0.0 || l.abs() >= f.abs() {
                return 1.0;
            }
            let slow = (f.abs() - l.abs()) / apart;
            // 最近の速さは `s` の真ん中の速さなので、いまの速さはもっと遅い。止まるまで（`ahead` まで）に進む長さ
            let now = (l.abs() - slow * s / 2.0).max(0.0);
            let t = ahead.min(now / slow);
            ((now * t - slow * t * t / 2.0) / (l.abs() * ahead)).clamp(0.0, 1.0)
        };
        (one(fit.0, last.0), one(fit.1, last.1))
    }

    /// 覚えた位置の、撮った時刻に対する一次の当てはめの傾き（px/秒）。2 点・8 ms に満たなければ None。
    fn fit(&self) -> Option<(f32, f32)> {
        let h = &self.hist[..self.hist_n];
        if h.len() < 2 || h[h.len() - 1].0 - h[0].0 < 80_000 {
            return None;
        }
        let t0 = h[h.len() - 1].0;
        let ts: Vec<f64> = h.iter().map(|p| (p.0 - t0) as f64 / 1e7).collect();
        let mt = ts.iter().sum::<f64>() / ts.len() as f64;
        let den: f64 = ts.iter().map(|t| (t - mt) * (t - mt)).sum();
        if den <= 0.0 {
            return None;
        }
        let slope = |v: &dyn Fn(&(i64, f32, f32)) -> f32| {
            let mv = h.iter().map(|p| v(p) as f64).sum::<f64>() / h.len() as f64;
            (h.iter().zip(&ts).map(|(p, t)| (t - mt) * (v(p) as f64 - mv)).sum::<f64>() / den) as f32
        };
        Some((slope(&|p| p.1), slope(&|p| p.2)))
    }
}

/// 先読みの 1 つの向きの曲線: いま `from` に見えていて、撮った時刻に `to` にあり、速さ `v`（px/秒）、撮ってから
/// 画面に出るまで `h` 秒。進み続けるのは `coast` 秒（次の絵が届くはずの頃）まで、先読みの量は `cap` px まで。
#[cfg(test)]
fn predict_curve(from: f32, to: f32, v: f32, h: f64, coast: f64, cap: f32) -> Curve {
    predict_curve_with(from, to, v, h, coast, cap, CONVERGE_S)
}

/// `predict_curve` の、見えている位置から先読みの道へ移る長さ `conv` を選べる形（やわらかは 2 回の合成）。
fn predict_curve_with(from: f32, to: f32, v: f32, h: f64, coast: f64, cap: f32, conv: f64) -> Curve {
    let target = |t: f64| to + (v * (h + t) as f32).clamp(-cap, cap);
    let mut c = Curve::default();
    // 見えている位置から先読みの道へ移る
    c.push(0.0, from, (target(conv) - from) / conv as f32, 0.0);
    // その速さで進み続ける（見てから PREDICT_MAX_S まで・次の絵が届くはずの頃まで・先読みの量が cap に届くまで）
    let capped = if v.abs() > 1e-3 { (cap / v.abs()) as f64 - h } else { f64::INFINITY };
    let t1 = (PREDICT_MAX_S - h).min(coast).min(capped).max(conv);
    if t1 > conv {
        c.push(conv, target(conv), v, 0.0);
    }
    let a = target(t1);
    if (a - to).abs() < 0.01 {
        c.end = t1;
        c.last = to;
        return c;
    }
    // 次の位置が届かなければ（止まった・絵が来ない）、少し待って実際の位置へ戻る
    c.push(t1, a, 0.0, 0.0);
    c.ease(t1 + BACK_AFTER_S, a, to, GLIDE_BACK_S);
    c.end = t1 + BACK_AFTER_S + GLIDE_BACK_S;
    c.last = to;
    c
}

/// 流れるような先読み（`flow`）: 見えている位置から先読みの道へ、位置も速さもつないで移る長さ（2〜3 回の合成）。
/// 先読み（`predict`）は 1 回の合成のうちに直線で乗り換えるので、新しい位置が届くたびに速さが跳ね、がくんと見える
const FLOW_CONVERGE_S: f64 = 0.033;
/// 流れるような先読み: 次の位置が届かず減速を終えたら、最後に観測した位置へ戻る長さ
const FLOW_BACK_S: f64 = 0.12;
/// 流れるような先読み: 止まったと分かったとき、実際の位置へ寄る長さ（速さをつないで寄るので、戻りが跳ねない）
const FLOW_SETTLE_S: f64 = 0.06;
/// 流れるような先読み: 速さが分からないとき（動き出し）に、行き先へ寄る長さ
const FLOW_FIRST_S: f64 = 0.07;
const FLOW_MAX_SPEED: f32 = 6000.0;

/// 流れるような先読みの 1 つの向きの曲線: いま `from` に、速さ `u`（px/秒）で見えている。撮った時刻に `to` にあり、
/// 速さ `v`、撮ってから画面に出るまで `h` 秒。次の絵が届くはずの頃（`coast` 秒）まで、速さを落としながら進む。
/// 先読みの量は `cap` px まで。次の位置が届かなければ、少し待って、ゆっくり実際の位置へ戻る。
fn flow_curve(from: f32, u: f32, to: f32, v: f32, h: f64, coast: f64, cap: f32) -> Curve {
    let lead = |t: f64| (v * (h + t) as f32).clamp(-cap, cap);
    let mut c = Curve::default();
    // 先読みの道へ: 位置も速さもつなぐ（先読みの量が上限なら、そこでは止まる）
    // 次の観測が通常どおり届く間は減速を始めない。小さな位置補正もこの時間に分散する。
    let t1 = (1.5 * coast).clamp(FLOW_CONVERGE_S, 0.075);
    let l1 = lead(t1);
    let v1 = if l1.abs() >= cap { 0.0 } else { v };
    c.hermite(0.0, from, u, to + l1, v1, t1);
    // その先: 次の絵が届くはずの頃まで、速さを 0 まで落としながら進む（止まったのなら、自然に止まって見える）
    // 進む量は、速さを保ったときの 3 分の 1（止まりかけで行き過ぎない。速さは 0 へなめらかに落ちる）
    let d = coast.clamp(0.016, 0.05);
    let l2 = (l1 + v1 * d as f32 / 3.0).clamp(-cap, cap);
    c.hermite(t1, to + l1, v1, to + l2, 0.0, d);
    let t2 = t1 + d;
    if l2.abs() < 0.01 {
        c.end = t2;
        c.last = to;
        return c;
    }
    // 次の位置が届く猶予は減速区間に含む。止まった先読み位置で足踏みせず、速度 0 から戻る。
    c.hermite(t2, to + l2, 0.0, to, 0.0, FLOW_BACK_S);
    c.end = t2 + FLOW_BACK_S;
    c.last = to;
    c
}

/// 先読みへ跳ぶ（`leap`）: 小さなずれ（px）。どちら向きでも跳ばさずに溶かす（跳ばすと細かく震える）
const LEAP_SMALL_PX: f32 = 2.0;
/// 先読みへ跳ぶ: 止まったと分かったときに戻る長さと、次の位置が届かないまま進み終えたときに戻る長さ
const LEAP_SETTLE_S: f64 = 0.06;
const LEAP_BACK_S: f64 = 0.09;

/// 先読みへ跳ぶ（`leap`）の 1 つの向きの曲線。見える位置 = 先読みの道（撮った時刻に `to`、速さ `v`、画面に出るまで `h` 秒）
/// + 残りのずれ。`led` は、前に見た位置より先へ出ていた量（向きつき）。
/// - 遅れている分は残さず、その場で道へ跳ぶ。
/// - 行き過ぎていた分（`led` まで）と 1〜2 px のずれは「残りのずれ」にし、次の位置が届くはずの頃までに 0 にする。字が同じ
///   向きに進んでいれば、戻らずに速さを落として待つ形になり、足が落ちていれば 1 回だけ向きを変える。字が逆へ動いたときに
///   跳ぶのは、字が動いた分だけ（行き過ぎた分まで跳んで戻すと、ちらついて見える）。
/// - 次の位置が届かなければ、速さ 0 から滑らかに実際の位置へ戻る。
fn leap_curve(from: f32, led: f32, to: f32, v: f32, h: f64, coast: f64, cap: f32) -> Curve {
    let lead = |t: f64| (v * (h + t) as f32).clamp(-cap, cap);
    let capped = if v.abs() > 1e-3 { (cap / v.abs()) as f64 - h } else { f64::INFINITY };
    let path = to + lead(0.0);
    let off = from - path;
    let off = if off.abs() <= LEAP_SMALL_PX {
        off
    } else if off * led > 0.0 {
        off.signum() * off.abs().min(led.abs())
    } else {
        0.0
    };
    // 道を進む長さ。残りのずれがあれば、上限に届いていても溶かす時間を取る
    let whole = (1.5 * coast).clamp(FLOW_CONVERGE_S, 0.075);
    let t1 = if off == 0.0 { whole.min(capped).max(0.0) } else { whole };
    let last = to + lead(t1);
    let mut c = Curve::default();
    if t1 > 0.0 {
        c.push(0.0, path + off, (last - path - off) / t1 as f32, 0.0);
    }
    c.hermite(t1, last, 0.0, to, 0.0, LEAP_BACK_S);
    c.end = t1 + LEAP_BACK_S;
    c.last = to;
    c
}

/// 先読みへ跳ぶ: 止まったと分かったとき、速さ 0 から滑らかに加速して戻り、滑らかに止まる（逆へは越えない）。
fn leap_back(from: f32, to: f32) -> Curve {
    let dur = if (from - to).abs() <= LEAP_SMALL_PX { 1.5 * LEAP_SETTLE_S } else { LEAP_SETTLE_S };
    let mut c = Curve::default();
    c.hermite(0.0, from, 0.0, to, 0.0, dur);
    c.end = dur;
    c.last = to;
    c
}

/// 曲線を `vs` に当てる。
fn apply_glide(dcomp: &IDCompositionDesktopDevice, vs: &[&IDCompositionVisual2], g: &Glide) -> Result<()> {
    for v in vs {
        g.x.apply(dcomp, |anim, last| unsafe {
            let _ = match anim {
                Some(a) => v.SetOffsetX(a),
                None => v.SetOffsetX2(last),
            };
        })?;
        g.y.apply(dcomp, |anim, last| unsafe {
            let _ = match anim {
                Some(a) => v.SetOffsetY(a),
                None => v.SetOffsetY2(last),
            };
        })?;
    }
    Ok(())
}

/// `vs`（同じ位置で動く visual: 訳の和文と地など）を行き先 `to`（親からの相対）へ動かす。
/// `at` はその位置を見た絵を撮った時刻（100 ns。分からなければ 0）、`until_next` は次に画面を合成するまでの秒。
/// Commit は呼び出し側。
#[allow(clippy::too_many_arguments)]
fn glide(
    dcomp: &IDCompositionDesktopDevice,
    vs: &[&IDCompositionVisual2],
    g: &mut Glide,
    to: (f32, f32),
    scale: f32,
    at: i64,
    until_next: f64,
) -> Result<()> {
    let age = if at > 0 { ((crate::lag::now_100ns() - at) as f64 / 1e7).max(0.0) } else { 0.0 };
    *g = toward(g, crate::panel::options().motion, Instant::now(), to, scale, (at, age), until_next);
    apply_glide(dcomp, vs, g)
}

/// `glide` の計算だけ（画面に触らない）。`seen` は、その位置を見た絵を撮った時刻（100 ns。分からなければ 0）と、
/// 撮ってから `now` までの秒。
#[allow(clippy::too_many_arguments)]
fn toward(
    g: &Glide,
    motion: Motion,
    now: Instant,
    to: (f32, f32),
    scale: f32,
    (at, age): (i64, f64),
    until_next: f64,
) -> Glide {
    if motion == Motion::Jump {
        return Glide { last: Some(now), ..Glide::rest(to) };
    }
    let from = g.at(now);
    let speed = g.vel(now);
    let gap = g.last.map(|l| now.duration_since(l).as_secs_f64());
    let going = gap.is_some_and(|s| s < GLIDE_GAP_S);
    let mut next = Glide { t0: Some(now), to, last: Some(now), ..Default::default() };
    // 止まったと見たあと（`settled`。`last` が無い）も覚えている: 取り違えだったら、同じ速さで続ける（古い物は `remember` が捨てる）
    if going || g.last.is_none() {
        (next.hist, next.hist_n) = (g.hist, g.hist_n);
    }
    if motion.by_capture_time() && at > 0 {
        next.remember(at, to);
        if let Some((mut v, gap)) = next.velocity() {
            v.0 *= next.lead_gain(v.0, |p| p.1);
            v.1 *= next.lead_gain(v.1, |p| p.2);
            let h = (age + until_next).min(PREDICT_MAX_S);
            let s = scale.max(1.0);
            if motion == Motion::Flow {
                let (coast, cap) = (gap.clamp(0.008, 0.05), GLIDE_LEAD_PX * s);
                next.x = flow_curve(from.0, speed.0, to.0, v.0, h, coast, cap);
                next.y = flow_curve(from.1, speed.1, to.1, v.1, h, coast, cap);
                return next;
            }
            if let (Motion::Leap, Some((v, _))) = (motion, next.recent()) {
                let v = (v.0 * next.lead_gain(v.0, |p| p.1), v.1 * next.lead_gain(v.1, |p| p.2));
                let (coast, cap) = (gap.clamp(0.008, 0.05), GLIDE_LEAD_PX * s);
                // 減速に合わせて先読みを弱め、位置は 1 px 未満まで見込む
                let slow = next.slowing(h + coast);
                let sub = next.fraction();
                next.x = leap_curve(from.0, from.0 - g.to.0, to.0 + sub.0, v.0 * slow.0, h, coast, cap);
                next.y = leap_curve(from.1, from.1 - g.to.1, to.1 + sub.1, v.1 * slow.1, h, coast, cap);
                (next.x.last, next.y.last) = to;
                return next;
            }
            // 先読み: 次の絵が届くはずの頃まで進む（届かなければ、そこで待つ）。やわらか: 画面に出るまでの分だけ先に
            // 置き、それ以上は進まない（先読みは半分まで・2 回の合成でつなぐ）
            let (coast, cap, conv) = if motion == Motion::PredictSoft {
                (0.0, GLIDE_LEAD_PX * 0.5 * s, 2.0 * CONVERGE_S)
            } else {
                (gap.clamp(0.008, 0.05), GLIDE_LEAD_PX * s, gap.clamp(CONVERGE_S, 0.05))
            };
            next.x = predict_curve_with(from.0, to.0, v.0, h, coast, cap, conv);
            next.y = predict_curve_with(from.1, to.1, v.1, h, coast, cap, conv);
            return next;
        }
    }
    if motion == Motion::Leap {
        // 速さがまだ分からない（動き出し）: 見えた位置へ跳ぶ
        (next.x, next.y) = (Curve::rest(to.0), Curve::rest(to.1));
        return next;
    }
    if motion == Motion::Flow {
        // 速さがまだ分からない（動き出し）: 行き先へ、速さをつないで寄る
        for (c, a, u, b) in [(&mut next.x, from.0, speed.0, to.0), (&mut next.y, from.1, speed.1, to.1)] {
            c.hermite(0.0, a, u, b, 0.0, FLOW_FIRST_S);
            c.end = FLOW_FIRST_S;
            c.last = b;
        }
        return next;
    }
    let dur = if going { gap.unwrap_or(0.0).clamp(GLIDE_MIN_S, GLIDE_MAX_S) } else { 0.06 };
    // なめらか（先読みの速さがまだ分からないときも）: 前の位置から行き先へ、前にずらしてからの時間でつなぐ
    for (c, a, b) in [(&mut next.x, from.0, to.0), (&mut next.y, from.1, to.1)] {
        c.push(0.0, a, (b - a) / dur as f32, 0.0);
        c.end = dur;
        c.last = b;
    }
    next
}

/// 止まったと分かった（新しい絵で、動いていた字が動いていなかった）: 先読みをやめて、いま見えている位置から実際の
/// 位置へすぐ戻す。
fn settle(dcomp: &IDCompositionDesktopDevice, vs: &[&IDCompositionVisual2], g: &mut Glide) -> Result<bool> {
    *g = settled(g, crate::panel::options().motion, Instant::now());
    apply_glide(dcomp, vs, g)?;
    Ok(true)
}

/// `settle` の計算だけ（画面に触らない）。
fn settled(g: &Glide, motion: Motion, now: Instant) -> Glide {
    // 先読みへ跳ぶ: もう戻っている途中なら、そのまま続ける（やり直すと、いつまでも落ち着かない）
    if motion == Motion::Leap && g.t0.is_some() && g.last.is_none() {
        return *g;
    }
    let from = g.at(now);
    let to = g.to;
    if (from.0 - to.0).abs() < 0.5 && (from.1 - to.1).abs() < 0.5 {
        // 目標を通過する瞬間かもしれない。DComp に残っている将来の移動も取り消す。
        return Glide { hist: g.hist, hist_n: g.hist_n, ..Glide::rest(to) };
    }
    let mut next = Glide { t0: Some(now), to, hist: g.hist, hist_n: g.hist_n, ..Default::default() };
    if motion == Motion::Leap {
        (next.x, next.y) = (leap_back(from.0, to.0), leap_back(from.1, to.1));
        return next;
    }
    if motion == Motion::Flow {
        // 流れるような先読み: いまの速さをつないだまま、実際の位置へ寄る（30 ms で戻すと、戻りが跳ねて見える）
        let speed = g.vel(now);
        for (c, a, u, b) in [(&mut next.x, from.0, speed.0, to.0), (&mut next.y, from.1, speed.1, to.1)] {
            // 停止が確認できたら、目標から遠ざかる速度は引き継がない。
            let delta = b - a;
            let toward = (u * delta.signum()).clamp(0.0, 3.0 * delta.abs() / FLOW_SETTLE_S as f32);
            c.hermite(0.0, a, toward * delta.signum(), b, 0.0, FLOW_SETTLE_S);
            c.end = FLOW_SETTLE_S;
            c.last = b;
        }
        return next;
    }
    for (c, a, b) in [(&mut next.x, from.0, to.0), (&mut next.y, from.1, to.1)] {
        c.ease(0.0, a, b, SETTLE_S);
        c.end = SETTLE_S;
        c.last = b;
    }
    next
}

/// 訳を載せる親 1 組: 地の visual と、その手前の和文の visual。どの訳の地も、どの訳の和文より奥に来る
/// （近くの訳の地が、別の訳の和文にかぶさらない）。
#[derive(Clone)]
struct Pair {
    grounds: IDCompositionVisual2,
    texts: IDCompositionVisual2,
}

impl Pair {
    /// `grounds_parent`・`texts_parent` の子に作る（同じ親なら、地・和文の順に積む）。
    fn new(
        dcomp: &IDCompositionDesktopDevice,
        grounds_parent: &IDCompositionVisual2,
        texts_parent: &IDCompositionVisual2,
    ) -> Result<Self> {
        unsafe {
            let (grounds, texts) = (dcomp.CreateVisual()?, dcomp.CreateVisual()?);
            grounds_parent.AddVisual(&grounds, false, None)?;
            texts_parent.AddVisual(&texts, false, None)?;
            Ok(Pair { grounds, texts })
        }
    }
}

/// 待ちの薄い矩形の層（色ごと）。薄さは親（`group`）にまとめてかけるので、矩形が重なった所も 1 枚分の濃さ。
/// 縁（白・1 px 広い）を `pair.grounds` に奥へ、矩形を `pair.texts` に手前へ積むので、縁は外周にだけ残る。
struct VeilLayer {
    _group: IDCompositionVisual2,
    pair: Pair,
}

impl VeilLayer {
    fn new(dcomp: &IDCompositionDesktopDevice, parent: &IDCompositionVisual2, tone: Tone) -> Result<Self> {
        let group = veil_group(dcomp, parent, tone)?;
        let pair = Pair::new(dcomp, &group, &group)?;
        Ok(VeilLayer { _group: group, pair })
    }
}

/// 薄い矩形を入れる、`parent` の子。中身をまとめて合成してから薄くする（中身ごとに薄くすると、重なった所が濃くなる）。
fn veil_group(dcomp: &IDCompositionDesktopDevice, parent: &IDCompositionVisual2, tone: Tone) -> Result<IDCompositionVisual2> {
    unsafe {
        let group = dcomp.CreateVisual()?;
        group.SetOpacityMode(DCOMPOSITION_OPACITY_MODE_LAYER)?;
        group.cast::<IDCompositionVisual3>()?.SetOpacity2(tone.opacity())?;
        parent.AddVisual(&group, false, None)?;
        Ok(group)
    }
}

/// Windows の「アニメーション効果」が入っているか（切っていれば、待ちの印は動かさない）。読めなければ入っているとみなす。
fn animations_on() -> bool {
    let mut on = windows::core::BOOL(1);
    let read = unsafe {
        SystemParametersInfoW(
            SPI_GETCLIENTAREAANIMATION,
            0,
            Some(&mut on as *mut _ as *mut core::ffi::c_void),
            SYSTEM_PARAMETERS_INFO_UPDATE_FLAGS(0),
        )
    };
    read.is_err() || on.as_bool()
}

/// 訳の背景を保持し、和文と同じ位置・不透明度で動かす。
struct Layers {
    ground: IDCompositionVisual2,
    ground3: IDCompositionVisual3,
    _surface: IDCompositionSurface,
}

/// 出している訳 1 つ。
struct BlockVisual {
    /// 訳（和文）・吹き出しの印・待ちの線の visual
    visual: IDCompositionVisual2,
    visual3: IDCompositionVisual3,
    /// `visual` の中身の絵
    _surface: IDCompositionSurface,
    layers: Option<Layers>,
    /// 位置の動き（親からの相対）
    glide: Glide,
    x: i32,
    y: i32,
    hover: Rect,
    hovered: bool,
    /// カーソルが乗った時刻（乗っている間だけ）
    hover_since: Option<Instant>,
    /// 乗せて待ったので原文をうっすら見せたい（設定 `peek`。hover() が決める）と、いまそう見せているか
    peek: bool,
    peeking: bool,
    /// 下の画素が変わったので隠している
    paused: bool,
    /// いま見せているか（不透明度の行き先）。吹き出しは印と吹き出しそれぞれ
    shown: bool,
    chip_shown: bool,
    /// 下にはみ出した訳（手前の層にある）
    top: bool,
    /// 置いた入れ物（0 = 窓そのもの。吹き出しと待ちの線はいつも 0）
    container: u32,
    /// 訳に重ねた待ちの印（`Cmd::Pending` の `over`）: 訳の visual と、その子にした印
    over: Option<(IDCompositionVisual2, IDCompositionVisual2)>,
    kind: Kind,
}

/// 入れ物 1 つ: ふつうの訳の層と手前の層の、地と和文に 1 つずつ、見えている範囲で切る visual（窓の座標、動かない）を
/// 置き、
/// その子に中身の visual（ずらした量の位置。なめらかに動く）を置く。子の訳の位置は、中身の visual からの相対
/// （= 窓の座標 − ずらした量）。切る所と動く所を分けるので、動いている途中も外枠は窓に対して動かない。
struct ContainerVisual {
    /// 切る visual: [ふつうの地, ふつうの和文, 手前の地, 手前の和文]
    clips: [IDCompositionVisual2; 4],
    normal: Pair,
    top: Pair,
    /// 見えている範囲（窓の座標）
    clip: Rect,
    /// 中身をずらした量の積み上げ（中身の visual の位置）
    ox: i32,
    oy: i32,
    glide: Glide,
}

impl ContainerVisual {
    /// 切る範囲を当てはめる。
    fn place(&self) -> Result<()> {
        let r = D2D_RECT_F {
            left: self.clip.x as f32,
            top: self.clip.y as f32,
            right: (self.clip.x + self.clip.w) as f32,
            bottom: (self.clip.y + self.clip.h) as f32,
        };
        unsafe {
            for v in &self.clips {
                v.SetClip2(&r)?;
            }
        }
        Ok(())
    }
}

/// 見せ方（Ctrl+Alt+M）・マウス・隠しているかから、見せるべきか（訳か印, 吹き出し）。
fn desired(b: &BlockVisual, mode: Mode) -> (bool, bool) {
    if b.paused || mode == Mode::Off {
        return (false, false);
    }
    match b.kind {
        Kind::Translation => {
            let on = match mode {
                Mode::Replace => !b.hovered,
                Mode::Always => true,
                Mode::Hover => b.hovered,
                Mode::Off => false,
            };
            (on, false)
        }
        Kind::Note { .. } => (true, b.hovered),
        Kind::Pending | Kind::Veil { .. } => (true, false),
    }
}

/// 絵（`w` x `h`）から四角 `cut`（絵の座標）を除いた所を、上・下・左・右の帯（最大 4 つ）で返す。`cut` が絵に
/// かからなければ、絵の全体 1 つ。
fn keep_rects(cut: Rect, w: i32, h: i32) -> Vec<Rect> {
    let all = Rect { x: 0, y: 0, w, h };
    let i = geom::clip(cut, all);
    if i.w <= 0 || i.h <= 0 {
        return vec![all];
    }
    [
        Rect { x: 0, y: 0, w, h: i.y },
        Rect { x: 0, y: i.y + i.h, w, h: h - (i.y + i.h) },
        Rect { x: 0, y: i.y, w: i.x, h: i.h },
        Rect { x: i.x + i.w, y: i.y, w: w - (i.x + i.w), h: i.h },
    ]
    .into_iter()
    .filter(|r| r.w > 0 && r.h > 0)
    .collect()
}

/// 見せるべき状態に合わせる（`seconds` 秒でフェード。0 ならすぐ）。変えたら true。Commit は呼び出し側。
fn sync(dcomp: &IDCompositionDesktopDevice, b: &mut BlockVisual, mode: Mode, seconds: f64) -> bool {
    if matches!(b.kind, Kind::Pending | Kind::Veil { .. }) {
        return false; // 待ちの印は自分で明滅・フェードしている
    }
    let (want, chip) = desired(b, mode);
    let peek = want && b.peek && matches!(b.kind, Kind::Translation);
    // (和文, 地) の不透明度: 隠す・見せる・原文をうっすら（乗せて待った）
    let level = |on: bool, peek: bool| match (on, peek) {
        (false, _) => (0.0, 0.0),
        (true, false) => (1.0, 1.0),
        (true, true) => (PEEK_TEXT, PEEK_GROUND),
    };
    let set = |v: &IDCompositionVisual3, from: f32, to: f32, seconds: f64| unsafe {
        if seconds <= 0.0 {
            let _ = v.SetOpacity2(to);
        } else {
            let _ = fade(dcomp, v, from, to, seconds);
        }
    };
    let mut changed = false;
    if want != b.shown || peek != b.peeking {
        let (from, to) = (level(b.shown, b.peeking), level(want, peek));
        // うっすらへの出入りだけなら、ゆっくり
        let seconds = if want == b.shown && seconds > 0.0 { PEEK_FADE_S } else { seconds };
        set(&b.visual3, from.0, to.0, seconds);
        if let Some(l) = &b.layers {
            set(&l.ground3, from.1, to.1, seconds);
        }
        b.shown = want;
        b.peeking = peek;
        changed = true;
    }
    if let Kind::Note { chip3, .. } = &b.kind {
        if chip != b.chip_shown {
            let (from, to) = if chip { (0.0, 1.0) } else { (1.0, 0.0) };
            set(chip3, from, to, seconds);
            b.chip_shown = chip;
            changed = true;
        }
    }
    changed
}

/// 出しているものの種類。マウスを乗せたときの動きが違う。
enum Kind {
    /// 訳: 乗せると消えて原文が見える
    Translation,
    /// 吹き出しの印: 乗せると和訳の吹き出しが出る
    Note { chip: IDCompositionVisual2, chip3: IDCompositionVisual3, _surface: IDCompositionSurface, x: i32, y: i32 },
    /// 翻訳待ちの線: 乗せても何もしない
    Pending,
    /// 翻訳待ちの薄い矩形: 乗せても何もしない。`tone` の層（`State::veils`）に置く。縁があれば `layers` の地にある
    Veil { tone: Tone, started: Instant },
}

/// 四隅の括弧 1 つ。
struct CornerVisual {
    visual: IDCompositionVisual2,
    corner: Corner,
    size: u32,
}

struct State {
    t: HWND,
    ov: HWND,
    gfx: Gfx,
    _target: IDCompositionTarget,
    _root: IDCompositionVisual2,
    root3: IDCompositionVisual3,
    /// 訳を載せる層（地と和文）と、括弧を載せる層（括弧が手前）
    blocks_layer: Pair,
    /// 待ちの薄い矩形の層（黒寄り・白寄り。ふつうの訳より手前、はみ出した訳より奥）
    veils: [VeilLayer; 2],
    /// 下にはみ出した訳の層（ふつうの訳より手前、吹き出しより奥）
    top_layer: Pair,
    /// 吹き出しの層（訳より手前）
    notes_layer: IDCompositionVisual2,
    corners_layer: IDCompositionVisual3,
    blocks: HashMap<u64, BlockVisual>,
    /// 訳の絵の大きさ（切り抜く所を、絵の中に収めるのに使う）
    sizes: HashMap<u64, (i32, i32)>,
    /// 切り抜いている訳: (親の visual, 残す所を見せる子の visual)。親の中身は外してある
    cuts: HashMap<u64, Vec<(IDCompositionVisual2, IDCompositionVisual2)>>,
    /// 片付ける途中（フェードしている）の訳と、片付ける時刻
    fading: Vec<(Instant, BlockVisual)>,
    /// 入れ物（0 = 窓そのものは持たない。層に直接置く）
    containers: HashMap<u32, ContainerVisual>,
    corners: Vec<CornerVisual>,
    /// 括弧をプライベートの色で出したままにしているか（`crate::panel::private` に合わせる）
    private: bool,
    frame: Rect,
    scale: f32,
    hidden: u8,
    visible: bool,
    opacity: f32,
    hover_timer: bool,
    fake_cursor: Option<(i32, i32)>,
    uploads: u64,
}

impl State {
    fn create(t: HWND) -> std::result::Result<Self, String> {
        unsafe {
            if !IsWindow(Some(t)).as_bool() {
                return Err("窓がもうありません".into());
            }
            // 固まっている窓には重ねない（このあと z 順を 1 回だけ変えるので）
            let mut res = 0usize;
            let alive = SendMessageTimeoutW(
                t,
                WM_NULL,
                WPARAM(0),
                LPARAM(0),
                SMTO_ABORTIFHUNG | SMTO_BLOCK,
                200,
                Some(&mut res),
            );
            if alive.0 == 0 {
                return Err("対象の窓が応答しません".into());
            }
            let frame = geom::frame_bounds(t).ok_or("窓の位置が取れません")?;
            let instance = GetModuleHandleW(None).map_err(|e| e.to_string())?;
            let ov = CreateWindowExW(
                EX_STYLE,
                CLASS,
                w!("kasane overlay"),
                WS_POPUP,
                frame.x,
                frame.y,
                frame.w,
                frame.h,
                Some(t),
                None,
                Some(instance.into()),
                None,
            )
            .map_err(|e| format!("オーバーレイの窓を作れません（管理者権限の窓かもしれません）: {e}"))?;
            Self::build(t, ov, frame).inspect_err(|_| {
                let _ = DestroyWindow(ov);
            })
        }
    }

    fn build(t: HWND, ov: HWND, frame: Rect) -> std::result::Result<Self, String> {
        let err = |e: windows::core::Error| e.to_string();
        unsafe {
            SetLayeredWindowAttributes(ov, COLORREF(0), 255, LWA_ALPHA).map_err(err)?;
            // 録画・スクリーンショットに写さない（操作パネルで「写す」にしていなければ）
            exclude_from_capture(ov, !crate::panel::options().capture);
            let gfx = Gfx::new().map_err(err)?;
            let target = gfx.target_for(ov).map_err(err)?;
            let root = gfx.dcomp.CreateVisual().map_err(err)?;
            let root3: IDCompositionVisual3 = root.cast().map_err(err)?;
            root3.SetOpacity2(0.0).map_err(err)?;
            target.SetRoot(&root).map_err(err)?;
            // (false, None) = 兄弟の一番手前。(true, None) だと一番奥に入る（DComp の仕様）。奥から: ふつうの訳の
            // 地・和文、待ちの薄い矩形（黒寄り・白寄り）、はみ出した訳の地・和文、吹き出し、括弧
            let blocks_layer = Pair::new(&gfx.dcomp, &root, &root).map_err(err)?;
            let veils = [
                VeilLayer::new(&gfx.dcomp, &root, Tone::Dark).map_err(err)?,
                VeilLayer::new(&gfx.dcomp, &root, Tone::Light).map_err(err)?,
            ];
            let top_layer = Pair::new(&gfx.dcomp, &root, &root).map_err(err)?;
            let notes_layer = gfx.dcomp.CreateVisual().map_err(err)?;
            let corners_layer: IDCompositionVisual3 = gfx.dcomp.CreateVisual().and_then(|v| v.cast()).map_err(err)?;
            root.AddVisual(&notes_layer, false, None).map_err(err)?;
            root.AddVisual(&corners_layer, false, None).map_err(err)?;
            let mut st = State {
                t,
                ov,
                gfx,
                _target: target,
                _root: root,
                root3,
                blocks_layer,
                veils,
                top_layer,
                notes_layer,
                corners_layer,
                blocks: HashMap::new(),
                sizes: HashMap::new(),
                cuts: HashMap::new(),
                fading: Vec::new(),
                containers: HashMap::new(),
                corners: Vec::new(),
                private: crate::panel::private(),
                frame,
                scale: 0.0,
                hidden: 0,
                visible: false,
                opacity: 0.0,
                hover_timer: false,
                fake_cursor: None,
                uploads: 0,
            };
            st.rebuild_corners(geom::scale(t)).map_err(err)?;
            st.layout_corners().map_err(err)?;
            if st.private {
                st.corners_layer.SetOpacity2(1.0).map_err(err)?;
            } else {
                st.flash_corners().map_err(err)?;
            }
            st.place_above_target().map_err(err)?;
            if geom::is_cloaked(t) {
                st.hidden |= HIDE_CLOAKED;
            }
            st.apply_visibility();
            Ok(st)
        }
    }

    /// 対象のすぐ上に置いて表示する。z 順を変えるのはここだけ。
    unsafe fn place_above_target(&self) -> Result<()> {
        let mut prev = GetWindow(self.t, GW_HWNDPREV).unwrap_or_default();
        while prev == self.ov {
            prev = GetWindow(prev, GW_HWNDPREV).unwrap_or_default();
        }
        // 上が topmost の窓なら、非 topmost の帯の一番上 = 対象のすぐ上
        let prev_topmost = !prev.is_invalid() && (GetWindowLongW(prev, GWL_EXSTYLE) as u32 & WS_EX_TOPMOST.0) != 0;
        let after = if prev.is_invalid() || prev_topmost { HWND_TOP } else { prev };
        SetWindowPos(
            self.ov,
            Some(after),
            0,
            0,
            0,
            0,
            SWP_NOMOVE | SWP_NOSIZE | SWP_NOACTIVATE | SWP_NOOWNERZORDER | SWP_SHOWWINDOW,
        )
    }

    /// 届いた指示を当てはめる。(出している訳の数, 絵を貼った回数) を返す。
    fn apply(&mut self, batch: Vec<Cmd>) -> (usize, u64) {
        // 次に画面を合成するまで（先読みは、撮ってから画面に出るまでの分だけ進める）
        let until_next = self.until_next_frame();
        for cmd in batch {
            match cmd {
                Cmd::Show { key, x, y, painted, hover, top, container } => {
                    if let Err(e) = self.show(key, (x, y), painted, hover, top, container) {
                        eprintln!("訳を出せません: {e}");
                    } else {
                        let (ox, oy) = self.origin(container);
                        let rel = ((x - ox) as f32, (y - oy) as f32);
                        let origin = (ox as f32, oy as f32);
                        log_motion(MotionEvent::Show { t: crate::lag::now_100ns(), key, container, rel, origin });
                    }
                }
                Cmd::Container { id, clip } => {
                    if let Err(e) = self.container(id, clip) {
                        eprintln!("入れ物を作れません: {e}");
                    }
                }
                Cmd::ScrollContainer { id, dx, dy, at } => self.scroll_container(id, dx, dy, at, until_next),
                Cmd::SettleContainer { id } => {
                    if let Some(c) = self.containers.get_mut(&id) {
                        let vs = [&c.normal.grounds, &c.normal.texts, &c.top.grounds, &c.top.texts];
                        if settle(&self.gfx.dcomp, &vs, &mut c.glide).unwrap_or(false) {
                            log_motion(MotionEvent::Container {
                                t: crate::lag::now_100ns(),
                                id,
                                x: c.glide.x,
                                y: c.glide.y,
                            });
                        }
                    }
                }
                Cmd::Settle { key } => {
                    if let Some(b) = self.blocks.get_mut(&key) {
                        if !matches!(b.kind, Kind::Note { .. }) {
                            let ground = b.layers.as_ref().map(|l| &l.ground);
                            let vs: Vec<&IDCompositionVisual2> = std::iter::once(&b.visual).chain(ground).collect();
                            if settle(&self.gfx.dcomp, &vs, &mut b.glide).unwrap_or(false) {
                                log_motion(MotionEvent::Glide {
                                    t: crate::lag::now_100ns(),
                                    key,
                                    x: b.glide.x,
                                    y: b.glide.y,
                                });
                            }
                        }
                    }
                }
                Cmd::RemoveContainer { id } => self.remove_container(id),
                Cmd::Note { key, x, y, marker, chip_x, chip_y, chip, hover } => {
                    if let Err(e) = self.note(key, (x, y, marker), (chip_x, chip_y, chip), hover) {
                        eprintln!("吹き出しを出せません: {e}");
                    }
                }
                Cmd::Pending { key, x, y, painted, over } => {
                    if let Err(e) = self.pending(key, x, y, painted, over) {
                        eprintln!("待ちの印を出せません: {e}");
                    }
                }
                Cmd::Veil { key, x, y, art, over } => {
                    if let Err(e) = self.veil(key, x, y, &art, over) {
                        eprintln!("待ちの印を出せません: {e}");
                    }
                }
                Cmd::Pause { key, paused } => self.pause(key, paused),
                Cmd::Cut { key, cut } => {
                    if let Err(e) = self.cut(key, cut) {
                        eprintln!("訳を切り抜けません: {e}");
                    }
                }
                Cmd::Move { key, dx, dy, at } => {
                    let (ox, oy) = self.blocks.get(&key).map_or((0, 0), |b| self.origin(b.container));
                    let scale = self.scale;
                    // 訳に重ねた印は、訳と一緒に動く
                    if let Some(b) = self.blocks.get_mut(&key).filter(|b| b.over.is_none()) {
                        b.x += dx;
                        b.y += dy;
                        b.hover.x += dx;
                        b.hover.y += dy;
                        let to = ((b.x - ox) as f32, (b.y - oy) as f32);
                        unsafe {
                            if let Kind::Note { chip, x, y, .. } = &mut b.kind {
                                // 吹き出しの印は小さいので跳んでよい
                                let _ = b.visual.SetOffsetX2(to.0);
                                let _ = b.visual.SetOffsetY2(to.1);
                                *x += dx;
                                *y += dy;
                                let _ = chip.SetOffsetX2(*x as f32);
                                let _ = chip.SetOffsetY2(*y as f32);
                            } else {
                                let ground = b.layers.as_ref().map(|l| &l.ground);
                                let vs: Vec<&IDCompositionVisual2> = std::iter::once(&b.visual).chain(ground).collect();
                                let _ = glide(&self.gfx.dcomp, &vs, &mut b.glide, to, scale, at, until_next);
                                let g = b.glide;
                                log_motion(MotionEvent::Glide { t: crate::lag::now_100ns(), key, x: g.x, y: g.y });
                            }
                        }
                    }
                }
                Cmd::Ground { key, w, h, pixels } => {
                    if let Err(e) = self.ground(key, w, h, &pixels) {
                        eprintln!("地を差し替えられません: {e}");
                    }
                }
                Cmd::Remove { key } => self.remove(key),
                Cmd::Retire { key } => self.retire(key),
                Cmd::Expose { on, lines } => crate::screen_reader::expose(self.ov, on, lines),
                Cmd::Say { text } => crate::screen_reader::say(&text),
            }
        }
        self.sweep();
        unsafe {
            let _ = self.gfx.dcomp.Commit();
        }
        self.update_hover_timer();
        (self.blocks.len(), self.uploads)
    }

    /// 入れ物 `container` の、ふつうの訳（`top` なら手前）の親の visual（地と和文）。入れ物が無ければ層そのもの。
    fn parent(&self, container: u32, top: bool) -> Pair {
        match self.containers.get(&container) {
            Some(c) if top => c.top.clone(),
            Some(c) => c.normal.clone(),
            None if top => self.top_layer.clone(),
            None => self.blocks_layer.clone(),
        }
    }

    /// 入れ物の中身をずらした量（子の visual の位置は、窓の座標からこれを引いたもの）。
    fn origin(&self, container: u32) -> (i32, i32) {
        self.containers.get(&container).map_or((0, 0), |c| (c.ox, c.oy))
    }

    /// 入れ物を作る・外枠を直す。
    fn container(&mut self, id: u32, clip: Rect) -> Result<()> {
        if let Some(c) = self.containers.get_mut(&id) {
            c.clip = clip;
            return c.place();
        }
        let dcomp = &self.gfx.dcomp;
        let clips =
            unsafe { [dcomp.CreateVisual()?, dcomp.CreateVisual()?, dcomp.CreateVisual()?, dcomp.CreateVisual()?] };
        let layers =
            [&self.blocks_layer.grounds, &self.blocks_layer.texts, &self.top_layer.grounds, &self.top_layer.texts];
        for (clip, layer) in clips.iter().zip(layers) {
            unsafe { layer.AddVisual(clip, false, None)? };
        }
        let normal = Pair::new(dcomp, &clips[0], &clips[1])?;
        let top = Pair::new(dcomp, &clips[2], &clips[3])?;
        let c = ContainerVisual { clips, normal, top, clip, ox: 0, oy: 0, glide: Glide::default() };
        c.place()?;
        self.containers.insert(id, c);
        Ok(())
    }

    /// 入れ物の中身（子の訳）をまとめてずらす（なめらかに）。外枠（切る範囲）は窓に対して動かない。
    fn scroll_container(&mut self, id: u32, dx: i32, dy: i32, at: i64, until_next: f64) {
        let scale = self.scale;
        let Some(c) = self.containers.get_mut(&id) else { return };
        c.ox += dx;
        c.oy += dy;
        let to = (c.ox as f32, c.oy as f32);
        let vs = [&c.normal.grounds, &c.normal.texts, &c.top.grounds, &c.top.texts];
        let _ = glide(&self.gfx.dcomp, &vs, &mut c.glide, to, scale, at, until_next);
        let g = c.glide;
        log_motion(MotionEvent::Container { t: crate::lag::now_100ns(), id, x: g.x, y: g.y });
        for b in self.blocks.values_mut().filter(|b| b.container == id) {
            b.x += dx;
            b.y += dy;
            b.hover.x += dx;
            b.hover.y += dy;
        }
    }

    /// 入れ物と、その中に置いた訳を片付ける。
    fn remove_container(&mut self, id: u32) {
        let Some(c) = self.containers.remove(&id) else { return };
        self.blocks.retain(|_, b| b.container != id);
        self.fading.retain(|(_, b)| b.container != id);
        let layers =
            [&self.blocks_layer.grounds, &self.blocks_layer.texts, &self.top_layer.grounds, &self.top_layer.texts];
        for (clip, layer) in c.clips.iter().zip(layers) {
            unsafe {
                let _ = layer.RemoveVisual(clip);
            }
        }
    }

    /// 完成した地を同じ visual に載せる。旧・新の不透明度を同時に下げると、途中で原文が透ける。
    fn ground(&mut self, key: u64, w: u32, h: u32, pixels: &[u8]) -> Result<()> {
        let Some(l) = self.blocks.get_mut(&key).and_then(|b| b.layers.as_mut()) else { return Ok(()) };
        let surface = self.gfx.upload(w, h, pixels)?;
        self.uploads += 1;
        unsafe { l.ground.SetContent(&surface)?; }
        l._surface = surface;
        Ok(())
    }

    fn show(
        &mut self,
        key: u64,
        at: (i32, i32),
        painted: Painted,
        hover: Rect,
        top: bool,
        container: u32,
    ) -> Result<()> {
        let (x, y) = at;
        // 切り抜いていた訳の中身を替える: 切り抜きを外してから（まだ隠れていれば、見張りがまた切り抜く）
        self.uncut(key)?;
        self.sizes.insert(key, (painted.w as i32, painted.h as i32));
        // 入れ物がまだ無い（作る指示より先に届いた・片付けたあと）なら、窓そのものに置く
        let container = if self.containers.contains_key(&container) { container } else { 0 };
        let surface = self.gfx.upload(painted.w, painted.h, &painted.pixels)?;
        // 地の層（訳のブロック。無ければ和文の絵だけ）
        let ground = if painted.ground.is_empty() {
            None
        } else {
            Some(self.gfx.upload(painted.w, painted.h, &painted.ground)?)
        };
        self.uploads += 1;
        let (ox, oy) = self.origin(container);
        let at = ((x - ox) as f32, (y - oy) as f32);
        let new_parent = self.parent(container, top);
        let old_parent = self.blocks.get(&key).map(|b| self.parent(b.container, b.top));
        // 前の和文の位置（親からの相対）。見えていた訳を描き直すと、前の和文を上に重ねて薄くする
        let old_at = self.blocks.get(&key).map(|b| {
            let (px, py) = self.origin(b.container);
            ((b.x - px) as f32, (b.y - py) as f32)
        });
        let dcomp = &self.gfx.dcomp;
        unsafe {
            if let Some(b) = self.blocks.get_mut(&key).filter(|b| matches!(b.kind, Kind::Translation)) {
                // 同じ場所の差し替え: 中身だけ替える（隠していたら戻す）。見えていた訳は見えたまま替える: 前は
                // 透明に戻してから現し直していたので、描き直すたび（動く背景の上で地を描き直すたびにも）0.1 秒ほど
                // 原文が透けてちらついた。前の和文は上に重ねて薄くする（地は同じ visual で替わるので、透けない）
                let visible = b.shown && !b.paused;
                let (from_top, from_container, from_xy) = (b.top, b.container, (b.x, b.y));
                b.paused = false;
                if b.top != top || b.container != container {
                    // はみ出すようになった / 収まるようになった・入れ物が変わった: 親を移す
                    if let Some(from) = &old_parent {
                        from.texts.RemoveVisual(&b.visual)?;
                        if let Some(l) = &b.layers {
                            from.grounds.RemoveVisual(&l.ground)?;
                        }
                    }
                    new_parent.texts.AddVisual(&b.visual, false, None)?;
                    if let Some(l) = &b.layers {
                        new_parent.grounds.AddVisual(&l.ground, false, None)?;
                    }
                    b.top = top;
                    b.container = container;
                }
                b.visual.SetContent(&surface)?;
                let old_surface = std::mem::replace(&mut b._surface, surface);
                let mut remade = false;
                match (&mut b.layers, ground) {
                    (Some(l), Some(g)) => {
                        l.ground.SetContent(&g)?;
                        l._surface = g;
                    }
                    (layers, ground) => {
                        // 地の有る無しが変わった（ふつうは起きない）: 地を作り直す
                        if let Some(l) = layers.take() {
                            new_parent.grounds.RemoveVisual(&l.ground)?;
                        }
                        if let Some(g) = ground {
                            *layers = Some(make_layers(dcomp, &new_parent.grounds, g)?);
                            remade = true;
                        }
                    }
                }
                let ground = b.layers.as_ref().map(|l| &l.ground);
                for v in std::iter::once(&b.visual).chain(ground) {
                    v.SetOffsetX2(at.0)?;
                    v.SetOffsetY2(at.1)?;
                }
                b.glide = Glide::rest(at);
                b.x = x;
                b.y = y;
                b.hover = hover;
                // 作り直した地は透明から始まる: いまの和文の不透明度にそろえる（隠していた訳は、このあと一緒に現れる）
                if remade && b.shown {
                    if let Some(l) = &b.layers {
                        l.ground3.SetOpacity2(if b.peeking { PEEK_GROUND } else { 1.0 })?;
                    }
                }
                sync(dcomp, b, crate::panel::mode(), BLOCK_FADE_IN_S);
                let ghost = if visible {
                    let parent = old_parent.as_ref().unwrap_or(&new_parent);
                    let at = old_at.unwrap_or(at);
                    let v = dcomp.CreateVisual()?;
                    let v3: IDCompositionVisual3 = v.cast()?;
                    v.SetContent(&old_surface)?;
                    v.SetOffsetX2(at.0)?;
                    v.SetOffsetY2(at.1)?;
                    parent.texts.AddVisual(&v, false, None)?;
                    let _ = fade(dcomp, &v3, 1.0, 0.0, SWAP_S);
                    Some(BlockVisual {
                        visual: v,
                        visual3: v3,
                        _surface: old_surface,
                        layers: None,
                        glide: Glide::rest(at),
                        x: from_xy.0,
                        y: from_xy.1,
                        hover: Rect::default(),
                        hovered: false,
                        hover_since: None,
                        peek: false,
                        peeking: false,
                        paused: false,
                        shown: true,
                        chip_shown: false,
                        top: from_top,
                        container: from_container,
                        over: None,
                        kind: Kind::Translation,
                    })
                } else {
                    None
                };
                if let Some(g) = ghost {
                    self.fading.push((Instant::now() + std::time::Duration::from_secs_f64(SWAP_S), g));
                }
                return Ok(());
            }
            let visual = dcomp.CreateVisual()?;
            let visual3: IDCompositionVisual3 = visual.cast()?;
            visual.SetContent(&surface)?;
            visual3.SetOpacity2(0.0)?;
            let layers = match ground {
                Some(g) => Some(make_layers(dcomp, &new_parent.grounds, g)?),
                None => None,
            };
            let ground = layers.as_ref().map(|l| &l.ground);
            for v in std::iter::once(&visual).chain(ground) {
                v.SetOffsetX2(at.0)?;
                v.SetOffsetY2(at.1)?;
            }
            new_parent.texts.AddVisual(&visual, false, None)?;
            let mut b = BlockVisual {
                visual,
                visual3,
                _surface: surface,
                layers,
                glide: Glide::rest(at),
                x,
                y,
                hover,
                hovered: false,
                hover_since: None,
                peek: false,
                peeking: false,
                paused: false,
                shown: false,
                chip_shown: false,
                top,
                container,
                over: None,
                kind: Kind::Translation,
            };
            // 見せ方が「マウスを乗せたときだけ」「隠す」なら見せないまま
            sync(dcomp, &mut b, crate::panel::mode(), BLOCK_FADE_IN_S);
            self.blocks.insert(key, b);
        }
        Ok(())
    }

    /// 吹き出しを出す（印は見せ、吹き出しはマウスを乗せるまで隠しておく）。
    fn note(&mut self, key: u64, marker: (i32, i32, Painted), chip: (i32, i32, Painted), hover: Rect) -> Result<()> {
        self.remove_now(key);
        let (mx, my, mp) = marker;
        let (cx, cy, cp) = chip;
        let marker_surface = self.gfx.upload(mp.w, mp.h, &mp.pixels)?;
        let chip_surface = self.gfx.upload(cp.w, cp.h, &cp.pixels)?;
        unsafe {
            let visual = self.gfx.dcomp.CreateVisual()?;
            let visual3: IDCompositionVisual3 = visual.cast()?;
            visual.SetContent(&marker_surface)?;
            visual.SetOffsetX2(mx as f32)?;
            visual.SetOffsetY2(my as f32)?;
            visual3.SetOpacity2(0.0)?;
            let chip_visual = self.gfx.dcomp.CreateVisual()?;
            let chip3: IDCompositionVisual3 = chip_visual.cast()?;
            chip_visual.SetContent(&chip_surface)?;
            chip_visual.SetOffsetX2(cx as f32)?;
            chip_visual.SetOffsetY2(cy as f32)?;
            chip3.SetOpacity2(0.0)?;
            self.notes_layer.AddVisual(&visual, false, None)?;
            self.notes_layer.AddVisual(&chip_visual, false, None)?;
            let kind = Kind::Note { chip: chip_visual, chip3, _surface: chip_surface, x: cx, y: cy };
            let mut b = BlockVisual {
                visual,
                visual3,
                _surface: marker_surface,
                layers: None,
                glide: Glide::rest((mx as f32, my as f32)),
                x: mx,
                y: my,
                hover,
                hovered: false,
                hover_since: None,
                peek: false,
                peeking: false,
                paused: false,
                shown: false,
                chip_shown: false,
                top: false,
                container: 0,
                over: None,
                kind,
            };
            sync(&self.gfx.dcomp, &mut b, crate::panel::mode(), BLOCK_FADE_IN_S);
            self.blocks.insert(key, b);
        }
        Ok(())
    }

    /// 翻訳待ちの線を出す。ゆっくり明滅させる（DComp のアニメーションは繰り返せないので、30 秒ぶん並べる）。
    fn pending(&mut self, key: u64, x: i32, y: i32, painted: Painted, over: Option<u64>) -> Result<()> {
        self.remove_now(key);
        let Ok(text) = self.text_of(over) else { return Ok(()) };
        let surface = self.gfx.upload(painted.w, painted.h, &painted.pixels)?;
        unsafe {
            let visual = self.gfx.dcomp.CreateVisual()?;
            let visual3: IDCompositionVisual3 = visual.cast()?;
            visual.SetContent(&surface)?;
            visual.SetOffsetX2(x as f32)?;
            visual.SetOffsetY2(y as f32)?;
            if animations_on() {
                let anim = self.gfx.dcomp.CreateAnimation()?;
                let half = 0.6;
                for i in 0..50 {
                    let (from, to) = if i % 2 == 0 { (0.25f32, 0.9f32) } else { (0.9, 0.25) };
                    anim.AddCubic(i as f64 * half, from, ((to - from) as f64 / half) as f32, 0.0, 0.0)?;
                }
                anim.End(50.0 * half, 0.6)?;
                visual3.SetOpacity(&anim)?;
            } else {
                visual3.SetOpacity2(0.6)?; // アニメーション効果を切っているので明滅しない
            }
            text.as_ref().unwrap_or(&self.blocks_layer.texts).AddVisual(&visual, false, None)?;
            let over = text.map(|text| (text, visual.clone()));
            let hover = Rect::default();
            self.blocks.insert(
                key,
                BlockVisual {
                    visual,
                    visual3,
                    _surface: surface,
                    layers: None,
                    glide: Glide::rest((x as f32, y as f32)),
                    x,
                    y,
                    hover,
                    hovered: false,
                    hover_since: None,
                    peek: false,
                    peeking: false,
                    paused: false,
                    shown: true,
                    chip_shown: false,
                    top: false,
                    container: 0,
                    over,
                    kind: Kind::Pending,
                },
            );
        }
        Ok(())
    }

    /// 翻訳待ちの薄い矩形を出す（左上 `x`・`y`）。絵は 1 回だけ貼り、現れる動きは DComp に任せる（毎コマ描き直さない）。
    /// 縁は 1 px 左上にずらした子に置き、矩形と同じ位置で動く入れ物に入れる（`Move` でも縁と矩形がずれない）。
    fn veil(&mut self, key: u64, x: i32, y: i32, art: &VeilArt, over: Option<u64>) -> Result<()> {
        self.remove_now(key);
        let Ok(text) = self.text_of(over) else { return Ok(()) };
        let (rims, fills, over) = match text {
            Some(text) => {
                let group = veil_group(&self.gfx.dcomp, &text, art.tone)?;
                (group.clone(), group.clone(), Some((text, group)))
            }
            None => {
                let pair = &self.veils[art.tone as usize].pair;
                (pair.grounds.clone(), pair.texts.clone(), None)
            }
        };
        let animate = animations_on();
        let surface = self.gfx.upload(art.w, art.h, &art.fill)?;
        unsafe {
            let visual = self.gfx.dcomp.CreateVisual()?;
            let visual3: IDCompositionVisual3 = visual.cast()?;
            visual.SetContent(&surface)?;
            visual.SetOffsetX2(x as f32)?;
            visual.SetOffsetY2(y as f32)?;
            let layers = if art.rim.is_empty() {
                None
            } else {
                let rim_surface = self.gfx.upload(art.w + 2, art.h + 2, &art.rim)?;
                let ground = self.gfx.dcomp.CreateVisual()?;
                let ground3: IDCompositionVisual3 = ground.cast()?;
                ground.SetOffsetX2(x as f32)?;
                ground.SetOffsetY2(y as f32)?;
                let rim = self.gfx.dcomp.CreateVisual()?;
                rim.SetContent(&rim_surface)?;
                rim.SetOffsetX2(-1.0)?;
                rim.SetOffsetY2(-1.0)?;
                ground.AddVisual(&rim, false, None)?;
                rims.AddVisual(&ground, false, None)?;
                Some(Layers { ground, ground3, _surface: rim_surface })
            };
            fills.AddVisual(&visual, false, None)?;
            for v in std::iter::once(&visual3).chain(layers.as_ref().map(|l| &l.ground3)) {
                if animate {
                    ease_in(&self.gfx.dcomp, v, crate::look::veil::FADE_IN_S)?;
                } else {
                    v.SetOpacity2(1.0)?;
                }
            }
            self.blocks.insert(
                key,
                BlockVisual {
                    visual,
                    visual3,
                    _surface: surface,
                    layers,
                    glide: Glide::rest((x as f32, y as f32)),
                    x,
                    y,
                    hover: Rect::default(),
                    hovered: false,
                    hover_since: None,
                    peek: false,
                    peeking: false,
                    paused: false,
                    shown: true,
                    chip_shown: false,
                    top: false,
                    container: 0,
                    over,
                    kind: Kind::Veil { tone: art.tone, started: Instant::now() },
                },
            );
        }
        Ok(())
    }

    /// 待ちの印を重ねる訳 `over` の和文の visual。その訳がもう片付いていれば Err
    fn text_of(&self, over: Option<u64>) -> std::result::Result<Option<IDCompositionVisual2>, ()> {
        over.map(|key| self.blocks.get(&key).map(|b| b.visual.clone()).ok_or(())).transpose()
    }

    /// 下の画素が変わった訳をすぐ隠す（ずれた所に訳が残らないように）/ 戻す。
    fn pause(&mut self, key: u64, paused: bool) {
        let Some(b) = self.blocks.get_mut(&key) else { return };
        if b.paused == paused || matches!(b.kind, Kind::Pending | Kind::Veil { .. }) {
            return;
        }
        b.paused = paused;
        log_motion(MotionEvent::Pause { t: crate::lag::now_100ns(), key, paused });
        // 隠すときはすぐ（ずれた所に残さない）、戻すときはフェードで
        sync(&self.gfx.dcomp, b, crate::panel::mode(), if paused { 0.0 } else { BLOCK_FADE_IN_S });
    }

    /// 手前の物に隠れた所 `cut`（窓の枠からの相対）を、訳の和文と地から切り抜く。残す所（上・下・左・右の帯、
    /// 最大 4 つ）を、同じ絵を中身にした子の visual で見せ、親の中身は外す（DirectComposition の切り抜きは
    /// 四角 1 つで、子にも効くので、親を切ると子が見えない）。不透明度・位置は親のものがそのまま効く。
    fn cut(&mut self, key: u64, cut: Option<Rect>) -> Result<()> {
        self.uncut(key)?;
        let Some(cut) = cut else { return Ok(()) };
        let (Some(&(w, h)), Some(b)) = (self.sizes.get(&key), self.blocks.get(&key)) else { return Ok(()) };
        if !matches!(b.kind, Kind::Translation) {
            return Ok(());
        }
        let (ox, oy) = self.origin(b.container);
        let (bx, by) = (b.glide.to.0.round() as i32 + ox, b.glide.to.1.round() as i32 + oy);
        let local = Rect { x: cut.x - bx, y: cut.y - by, w: cut.w, h: cut.h };
        let keeps = keep_rects(local, w, h);
        if keeps.len() == 1 && keeps[0] == (Rect { x: 0, y: 0, w, h }) {
            return Ok(());
        }
        let dcomp = &self.gfx.dcomp;
        let mut parts = Vec::new();
        unsafe {
            let ground = b.layers.as_ref().map(|l| (&l.ground, &l._surface));
            for (visual, surface) in std::iter::once((&b.visual, &b._surface)).chain(ground) {
                visual.SetContent(None::<&windows::core::IUnknown>)?;
                for k in &keeps {
                    let v = dcomp.CreateVisual()?;
                    v.SetContent(surface)?;
                    v.SetClip2(&D2D_RECT_F {
                        left: k.x as f32,
                        top: k.y as f32,
                        right: (k.x + k.w) as f32,
                        bottom: (k.y + k.h) as f32,
                    })?;
                    visual.AddVisual(&v, false, None)?;
                    parts.push((visual.clone(), v));
                }
            }
        }
        self.cuts.insert(key, parts);
        Ok(())
    }

    /// 切り抜きを外して、和文と地の絵を親に戻す。
    fn uncut(&mut self, key: u64) -> Result<()> {
        let Some(parts) = self.cuts.remove(&key) else { return Ok(()) };
        let Some(b) = self.blocks.get(&key) else { return Ok(()) };
        unsafe {
            for (parent, v) in &parts {
                let _ = parent.RemoveVisual(v);
            }
            b.visual.SetContent(&b._surface)?;
            if let Some(l) = &b.layers {
                l.ground.SetContent(&l._surface)?;
            }
        }
        Ok(())
    }

    /// 消す指示: 見えている訳は短くフェードしてから片付ける（パネルで切ればすぐ）。
    fn remove(&mut self, key: u64) {
        let _ = self.uncut(key);
        self.sizes.remove(&key);
        let soft = crate::panel::options().fade_out;
        let Some(b) = self.blocks.remove(&key) else { return };
        log_motion(MotionEvent::Remove { t: crate::lag::now_100ns(), key });
        // 現れかけの印を濃さ 1 から消すと一瞬光る。現れきるまではすぐ外す。
        if let Kind::Veil { started, .. } = &b.kind {
            if started.elapsed().as_secs_f64() < crate::look::veil::FADE_IN_S {
                return self.detach(&b);
            }
        }
        let veil = matches!(b.kind, Kind::Veil { .. });
        if !soft || !b.shown || matches!(b.kind, Kind::Pending) || (veil && !animations_on()) {
            return self.detach(&b);
        }
        let seconds = if veil { crate::look::veil::FADE_OUT_S } else { BLOCK_FADE_OUT_S };
        let ground = b.layers.as_ref().map(|l| &l.ground3);
        let chip = if let Kind::Note { chip3, .. } = &b.kind { Some(chip3) } else { None };
        for v in std::iter::once(&b.visual3).chain(ground).chain(chip) {
            let _ = fade(&self.gfx.dcomp, v, 1.0, 0.0, seconds);
        }
        self.fading.push((Instant::now() + std::time::Duration::from_secs_f64(seconds), b));
    }

    /// 置き換えで片付ける（`Cmd::Retire`）: 和文は新しい訳が現れるのと同じ長さで薄くし、地は不透明のまま、新しい訳が
    /// 現れきってから外す（新しい訳はこれより手前に出る）。見えていない訳はすぐ外す。
    fn retire(&mut self, key: u64) {
        let Some(b) = self.blocks.remove(&key) else { return };
        log_motion(MotionEvent::Remove { t: crate::lag::now_100ns(), key });
        if !b.shown || !matches!(b.kind, Kind::Translation) {
            return self.detach(&b);
        }
        let _ = fade(&self.gfx.dcomp, &b.visual3, if b.peeking { PEEK_TEXT } else { 1.0 }, 0.0, SWAP_S);
        self.fading.push((Instant::now() + std::time::Duration::from_secs_f64(SWAP_S), b));
    }

    /// フェードし終わった訳を片付ける。
    fn sweep(&mut self) {
        let now = Instant::now();
        let (done, keep): (Vec<_>, Vec<_>) = std::mem::take(&mut self.fading).into_iter().partition(|(t, _)| *t <= now);
        self.fading = keep;
        for (_, b) in done {
            self.detach(&b);
        }
    }

    /// すぐに片付ける（同じ key で出し直すとき）。
    fn remove_now(&mut self, key: u64) {
        if let Some(b) = self.blocks.remove(&key) {
            self.detach(&b);
        }
    }

    /// 訳の visual を親から外す。
    fn detach(&self, b: &BlockVisual) {
        if let Some((text, mark)) = &b.over {
            let _ = unsafe { text.RemoveVisual(mark) };
            return;
        }
        let parent = self.parent(b.container, b.top);
        unsafe {
            match &b.kind {
                Kind::Note { chip, .. } => {
                    let _ = self.notes_layer.RemoveVisual(&b.visual);
                    let _ = self.notes_layer.RemoveVisual(chip);
                }
                Kind::Veil { tone, .. } => {
                    let pair = &self.veils[*tone as usize].pair;
                    let _ = pair.texts.RemoveVisual(&b.visual);
                    if let Some(l) = &b.layers {
                        let _ = pair.grounds.RemoveVisual(&l.ground);
                    }
                }
                _ => {
                    let _ = parent.texts.RemoveVisual(&b.visual);
                    if let Some(l) = &b.layers {
                        let _ = parent.grounds.RemoveVisual(&l.ground);
                    }
                }
            }
        }
    }

    /// 次に画面を合成するまでの秒（DComp の見積り。読めなければ半フレームほど）。
    fn until_next_frame(&self) -> f64 {
        unsafe { self.gfx.dcomp.GetFrameStatistics() }
            .ok()
            .filter(|s| s.timeFrequency > 0)
            .map(|s| ((s.nextEstimatedFrameTime - s.currentTime) as f64 / s.timeFrequency as f64).clamp(0.0, 0.05))
            .unwrap_or(0.008)
    }

    /// 訳が出ている間（と、片付けるフェードの間）だけカーソルを見る。
    fn update_hover_timer(&mut self) {
        let want = !self.blocks.is_empty() || !self.fading.is_empty();
        if want != self.hover_timer {
            unsafe {
                if want {
                    SetTimer(Some(self.ov), TIMER_HOVER, HOVER_POLL_MS, None);
                } else {
                    let _ = KillTimer(Some(self.ov), TIMER_HOVER);
                }
            }
            self.hover_timer = want;
        }
    }

    /// カーソルが乗っている訳を消して原文を見せ、外れたら戻す。
    fn hover(&mut self) {
        let (cx, cy) = match self.fake_cursor {
            Some(p) => p,
            None => {
                let mut p = POINT::default();
                if unsafe { GetCursorPos(&mut p) }.is_err() {
                    return;
                }
                (p.x, p.y)
            }
        };
        let (rx, ry) = (cx - self.frame.x, cy - self.frame.y);
        // 見せ方が変わっていれば（Ctrl+Alt+M・操作パネル）、ここで全部の訳に当てはまる
        let mode = crate::panel::mode();
        // 「常に重ねる」で乗せて待ったら、原文をうっすら見せる（設定 `peek`）
        let o = crate::panel::options();
        let (peek_on, after) = (o.peek && mode == Mode::Always, Duration::from_millis(o.peek_after_ms));
        let mut changed = false;
        for b in self.blocks.values_mut() {
            let h = b.hover;
            let inside = rx >= h.x && rx < h.x + h.w && ry >= h.y && ry < h.y + h.h;
            if !inside {
                b.hover_since = None;
            } else if b.hover_since.is_none() {
                b.hover_since = Some(Instant::now());
            }
            b.hovered = inside;
            b.peek = peek_on && b.hover_since.is_some_and(|t| t.elapsed() >= after);
            changed |= sync(&self.gfx.dcomp, b, mode, HOVER_FADE_S);
        }
        if changed {
            unsafe {
                let _ = self.gfx.dcomp.Commit();
            }
        }
    }

    /// 画面の拡大率に合わせて四隅の括弧を描き直す。
    fn rebuild_corners(&mut self, scale: f32) -> Result<()> {
        unsafe { self.corners_layer.RemoveAllVisuals()? };
        self.corners.clear();
        self.scale = scale;
        for corner in [Corner::TopLeft, Corner::TopRight, Corner::BottomLeft, Corner::BottomRight] {
            let painted =
                self.gfx.corner(corner, scale, if self.private { PRIVATE_CORNER_COLOR } else { CORNER_COLOR })?;
            unsafe {
                let visual = self.gfx.dcomp.CreateVisual()?;
                visual.SetContent(&painted.surface)?;
                self.corners_layer.AddVisual(&visual, false, None)?;
                self.corners.push(CornerVisual { visual, corner, size: painted.w });
            }
        }
        Ok(())
    }

    fn layout_corners(&self) -> Result<()> {
        let f = self.frame;
        for c in &self.corners {
            let s = c.size as f32;
            let (x, y) = match c.corner {
                Corner::TopLeft => (0.0, 0.0),
                Corner::TopRight => (f.w as f32 - s, 0.0),
                Corner::BottomLeft => (0.0, f.h as f32 - s),
                Corner::BottomRight => (f.w as f32 - s, f.h as f32 - s),
            };
            unsafe {
                c.visual.SetOffsetX2(x)?;
                c.visual.SetOffsetY2(y)?;
            }
        }
        unsafe { self.gfx.dcomp.Commit() }
    }

    /// プライベートの入り切りに合わせる: 入りなら括弧を濃い紺で出したまま、切れば元の色に戻して隠す（0.5 秒ごと）。
    fn sync_private(&mut self) {
        let on = crate::panel::private();
        if on == self.private {
            return;
        }
        self.private = on;
        let scale = if self.scale > 0.0 { self.scale } else { geom::scale(self.t) };
        if self.rebuild_corners(scale).is_ok() && self.layout_corners().is_ok() {
            unsafe {
                let _ = self.corners_layer.SetOpacity2(if on { 1.0 } else { 0.0 });
                let _ = self.gfx.dcomp.Commit();
            }
        }
    }

    /// 選んだ直後に括弧を一瞬見せて「この窓を訳しています」と知らせる。
    fn flash_corners(&self) -> Result<()> {
        let (rise, hold, fall) = CORNER_TIMES;
        unsafe {
            let anim = self.gfx.dcomp.CreateAnimation()?;
            anim.AddCubic(0.0, 0.0, (1.0 / rise) as f32, 0.0, 0.0)?;
            anim.AddCubic(rise, 1.0, 0.0, 0.0, 0.0)?;
            anim.AddCubic(rise + hold, 1.0, (-1.0 / fall) as f32, 0.0, 0.0)?;
            anim.End(rise + hold + fall, 0.0)?;
            self.corners_layer.SetOpacity(&anim)?;
            self.gfx.dcomp.Commit()
        }
    }

    /// 対象の窓の位置・大きさ・拡大率に合わせる。z 順は触らない。
    fn follow(&mut self) {
        unsafe {
            if self.hidden & HIDE_DRAG != 0 || IsIconic(self.t).as_bool() {
                return; // ドラッグの終わり・元に戻したときにまとめて合わせる
            }
        }
        let Some(f) = geom::frame_bounds(self.t) else { return };
        if f != self.frame {
            unsafe {
                let _ =
                    SetWindowPos(self.ov, None, f.x, f.y, f.w, f.h, SWP_NOZORDER | SWP_NOACTIVATE | SWP_NOOWNERZORDER);
            }
            self.frame = f;
        }
        let scale = geom::scale(self.t);
        if (scale - self.scale).abs() > 0.01 {
            let _ = self.rebuild_corners(scale);
        }
        let _ = self.layout_corners();
    }

    fn set_hidden(&mut self, bit: u8, on: bool) {
        if on {
            self.hidden |= bit;
        } else {
            self.hidden &= !bit;
        }
        self.apply_visibility();
    }

    fn apply_visibility(&mut self) {
        let visible = self.hidden == 0;
        if visible != self.visible {
            self.visible = visible;
            let (to, seconds) = if visible { (1.0, FADE_IN_S) } else { (0.0, FADE_OUT_S) };
            if fade(&self.gfx.dcomp, &self.root3, self.opacity, to, seconds).is_ok() {
                unsafe {
                    let _ = self.gfx.dcomp.Commit();
                }
            }
            self.opacity = to;
        }
    }
}

/// 訳のブロックの地を、親の地の visual `grounds` の子に作る（透明から始める。和文と一緒に見せる）。
fn make_layers(
    dcomp: &IDCompositionDesktopDevice,
    grounds: &IDCompositionVisual2,
    surface: IDCompositionSurface,
) -> Result<Layers> {
    unsafe {
        let ground = dcomp.CreateVisual()?;
        let ground3: IDCompositionVisual3 = ground.cast()?;
        ground3.SetOpacity2(0.0)?;
        ground.SetContent(&surface)?;
        grounds.AddVisual(&ground, false, None)?;
        Ok(Layers { ground, ground3, _surface: surface })
    }
}

/// visual の不透明度を 0 から 1 へ `seconds` 秒で、終わりほどゆっくり上げる（ふわっと現れる。Commit は呼び出し側）。
fn ease_in(dcomp: &IDCompositionDesktopDevice, v: &IDCompositionVisual3, seconds: f64) -> Result<()> {
    unsafe {
        let anim = dcomp.CreateAnimation()?;
        // o(t) = 2t/T - t²/T²（t = T で 1、傾き 0）
        anim.AddCubic(0.0, 0.0, (2.0 / seconds) as f32, (-1.0 / (seconds * seconds)) as f32, 0.0)?;
        anim.End(seconds, 1.0)?;
        v.SetOpacity(&anim)
    }
}

/// visual の不透明度を `from` から `to` へ `seconds` 秒で変える（Commit は呼び出し側）。
fn fade(dcomp: &IDCompositionDesktopDevice, v: &IDCompositionVisual3, from: f32, to: f32, seconds: f64) -> Result<()> {
    unsafe {
        let anim = dcomp.CreateAnimation()?;
        anim.AddCubic(0.0, from, ((to - from) as f64 / seconds) as f32, 0.0, 0.0)?;
        anim.End(seconds, to)?;
        v.SetOpacity(&anim)
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn flow_keeps_pace_until_a_slightly_late_scroll_update() {
        // 20 Hz の等速スクロール。前回までに表示位置・速度とも合っている。
        let c = flow_curve(2.0, 100.0, 0.0, 100.0, 0.02, 0.05, 24.0);
        for ms in 0..=60 {
            let t = ms as f64 / 1000.0;
            assert!((c.at(t) - (2.0 + 100.0 * t as f32)).abs() < 0.01);
            assert!((c.vel(t) - 100.0).abs() < 0.1);
        }
        assert_eq!(c.at(1.0), 0.0);
    }

    #[test]
    fn flow_returns_as_soon_as_coasting_ends_without_an_observation() {
        for direction in [-1.0, 1.0] {
            // 50 ms 間隔で観測。75 ms の接続と 50 ms の減速の先には新しい位置が届かない。
            let curve = flow_curve(2.0 * direction, 100.0 * direction, 0.0, 100.0 * direction, 0.02, 0.05, 24.0);
            let turnaround = 0.125;
            let ahead = curve.at(turnaround) * direction;
            assert!(ahead > 0.0 && curve.vel(turnaround).abs() < 0.001);
            // 次の表示フレームでは既に原文へ寄っている。戻り終えたら原文の位置で静止する。
            let next_frame = curve.at(turnaround + 1.0 / 60.0) * direction;
            assert!(0.0 < next_frame && next_frame < ahead);
            assert_eq!(curve.at(turnaround + FLOW_BACK_S), 0.0);
        }
    }

    /// 画面を使わない動きの試し: 字の動き `src`（秒 → px）を、間合い `gap`（秒の範囲）で撮って読み、`lag` 秒遅れて訳を動かす。
    /// 1/240 秒ごとの字と訳の位置を返す
    fn simulate(motion: Motion, src: &dyn Fn(f64) -> f32, secs: f64, gap: (f64, f64), lag: f64, seed: u64) -> crate::follow_score::Track {
        let mut x = seed.wrapping_mul(0x9E37_79B9_7F4A_7C15) | 1;
        let mut rand = move || {
            x ^= x << 13;
            x ^= x >> 7;
            x ^= x << 17;
            (x >> 11) as f64 / (1u64 << 53) as f64
        };
        let (t0, frame) = (Instant::now(), 1.0 / 60.0);
        let at = |t: f64| t0 + std::time::Duration::from_secs_f64(t);
        // 訳の動きと、置き直した時刻・画面に出始める合成の時刻。前の物は、次の合成まで出ている
        let mut g = Glide::rest((0.0, src(0.0).round()));
        let (mut shown_g, mut waiting) = ((g, 0.0, 0.0), None);
        let (mut next, mut seen) = (lag + 0.05, src(0.0).round());
        let mut tr = crate::follow_score::Track { step_s: 1.0 / 240.0, per_frame: 4, src: vec![], ovl: vec![], aim: vec![] };
        for k in 0..(secs * 240.0) as usize {
            let t = k as f64 / 240.0;
            if t >= next {
                // 撮ったのは、`lag` 秒前までに画面に出た絵
                let shot = ((next - lag) / frame).floor() * frame;
                let y = src(shot).round();
                let until = frame - (next % frame);
                g = if y != seen {
                    toward(&g, motion, at(next), (0.0, y), 1.0, (10_000_000 + (shot * 1e7) as i64, next - shot), until)
                } else {
                    settled(&g, motion, at(next))
                };
                waiting = Some((g, next, next + until));
                seen = y;
                next += gap.0 + (gap.1 - gap.0) * rand();
            }
            // 画面に出ているのは、いまのコマの始めの位置
            let shown = (t / frame).floor() * frame;
            tr.src.push((0.0, src(shown).round()));
            if let Some(w) = waiting.filter(|w| w.2 <= shown + 1e-6) {
                (shown_g, waiting) = (w, None);
            }
            tr.ovl.push(Some(shown_g.0.at(at(shown_g.1 + (shown - shown_g.2).max(0.0)))));
            tr.aim.push(Some(g.to));
        }
        tr
    }

    /// `cargo test --release motion_table -- --ignored --nocapture`: 付いていき方ごとの数（回の平均）
    #[test]
    #[ignore = "数を見る物"]
    fn motion_table() {
        let motions = [Motion::Jump, Motion::Leap, Motion::Flow, Motion::Predict];
        for profile in ["triangle", "wheel", "jerky"] {
            for (name, gap, lag) in [("毎コマ", (0.0166, 0.0168), 0.010), ("1枚抜け", (0.0166, 0.0334), 0.010), ("50-67", (0.050, 0.067), 0.012)] {
                for m in motions {
                    let mut jerk = vec![];
                    let (mut diff, mut jud, mut stops, mut back) = (vec![], vec![], vec![], vec![]);
                    for seed in 1..=20u64 {
                        let path = crate::selftest::scroll_path(profile, 160.0, seed, 13.0);
                        let src = |t: f64| match &path {
                            Some(p) => p[((t * 1000.0) as usize).min(p.len() - 1)],
                            None => crate::selftest::scroll_y(t, 160.0) as f32,
                        };
                        let tr = simulate(m, &src, 12.0, gap, lag, seed);
                        let y: Vec<(f32, f32)> = tr.src.iter().zip(&tr.ovl).map(|(s, o)| (s.1, o.unwrap().1)).collect();
                        for w in y.windows(5).step_by(4) {
                            let (ds, d) = (w[4].0 - w[0].0, w[4].1 - w[0].1);
                            diff.push((w[4].1 - w[4].0).abs());
                            jerk.push((d - ds).abs());
                            // 字と逆へ、1 コマに動いた量
                            back.push(if ds * d < 0.0 { d.abs() } else { 0.0 });
                        }
                        jud.extend(crate::follow_score::judder(&tr).changes);
                        stops.extend(crate::follow_score::stops(&tr));
                    }
                    let q = |v: &mut Vec<f32>, p: f32| {
                        v.sort_by(f32::total_cmp);
                        v.get(((v.len().max(1) - 1) as f32 * p) as usize).copied().unwrap_or(f32::NAN)
                    };
                    let n = stops.len().max(1) as f32;
                    println!(
                        "{profile:8} {name} {:8} がく p90 {:4.1} p99 {:4.1} 最大 {:4.1} | 差 p50 {:4.1} p90 {:5.1} | 揺れ p50 {:3.0}% p90 {:3.0}% | 逆戻り p99 {:4.1} 最大 {:4.1} | 止まり: 行き過ぎ {:4.1} 行き来 {:.1} 戻る速さ {:4.0} 落ち着く {:3.0} ms",
                        m.name(), q(&mut jerk, 0.9), q(&mut jerk, 0.99), q(&mut jerk, 1.0), q(&mut diff, 0.5), q(&mut diff, 0.9), q(&mut jud, 0.5) * 100.0, q(&mut jud, 0.9) * 100.0,
                        q(&mut back, 0.99), q(&mut back, 1.0),
                        stops.iter().map(|s| s.overshoot).sum::<f32>() / n,
                        stops.iter().map(|s| s.reversals as f32).sum::<f32>() / n,
                        stops.iter().map(|s| s.return_speed).fold(0.0, f32::max),
                        stops.iter().filter_map(|s| s.settle_s).sum::<f32>() / n * 1000.0,
                    );
                }
            }
        }
    }

    #[test]
    fn a_leap_jumps_ahead_at_once_when_the_translation_is_behind() {
        for d in [-1.0f32, 1.0] {
            // 字は 100 にあり 600 px/秒。撮ってから 20 ms なので、いまは 112 のはず。訳は 90 に見えている
            let c = leap_curve(90.0 * d, 0.0, 100.0 * d, 600.0 * d, 0.02, 0.03, 24.0);
            assert!((c.at(0.0) - 112.0 * d).abs() < 0.01, "その場で追いつく: {}", c.at(0.0));
            assert!((c.at(0.015) - 121.0 * d).abs() < 0.01, "字と同じ速さで進む: {}", c.at(0.015));
        }
    }

    /// 行き過ぎていても、字がまだ同じ向きに動いているなら、戻らずに速さを落として字を待つ（戻ってまた進むと、行き来に見える）
    #[test]
    fn a_leap_waits_for_the_text_instead_of_going_back_and_forth() {
        for d in [-1.0f32, 1.0] {
            // 字は 102 のはずで 200 px/秒。訳は 110 に見えている
            let c = leap_curve(110.0 * d, 12.0 * d, 98.0 * d, 200.0 * d, 0.02, 0.05, 24.0);
            assert!((c.at(0.0) - 110.0 * d).abs() < 0.01, "跳ばない");
            let seen: Vec<f32> = (0..=70).map(|k| c.at(k as f64 * 0.001) * d).collect();
            assert!(seen.windows(2).all(|w| w[1] >= w[0] - 1e-3), "戻らない: {seen:?}");
            assert!((c.at(0.0749) - (102.0 + 200.0 * 0.0749) * d).abs() < 0.1, "追いついて、同じ所を進む: {}", c.at(0.0749));
        }
    }

    /// 字の足が落ちて追いつかないなら、向きを変えるのは 1 回だけ
    #[test]
    fn a_leap_turns_back_only_once_when_the_text_slows_down() {
        for d in [-1.0f32, 1.0] {
            let c = leap_curve(114.0 * d, 14.0 * d, 101.0 * d, 40.0 * d, 0.02, 0.05, 24.0);
            let seen: Vec<f32> = (0..300).map(|k| c.at(k as f64 * 0.001) * d).collect();
            assert!((seen[0] - 114.0).abs() < 0.01, "跳ばない");
            assert!(seen.windows(2).all(|w| w[1] <= w[0] + 1e-3), "進み直さない: {seen:?}");
            assert_eq!(seen[299], 101.0);
        }
    }

    /// 字が逆へ動いたら、字が動いた分は跳び、行き過ぎていた分は溶かす（いっしょに跳ぶと、ちらついて見える）
    #[test]
    fn a_leap_jumps_only_as_far_as_the_text_moved_when_it_turns() {
        for d in [-1.0f32, 1.0] {
            // 前の観測は 100、訳は 12 px 先の 112。次の観測は 80 で、−400 px/秒（いまは 72 のはず）
            let c = leap_curve(112.0 * d, 12.0 * d, 80.0 * d, -400.0 * d, 0.02, 0.03, 24.0);
            assert!((c.at(0.0) - 84.0 * d).abs() < 0.01, "72 + 行き過ぎの 12: {}", c.at(0.0));
        }
    }

    /// 1〜2 px のずれは、どちら向きでも跳ばさない。観測が続けて届いて曲線を作り直しても、溶けるのが止まらない
    #[test]
    fn a_leap_melts_a_tiny_error_even_when_restarted_every_frame() {
        for start in [-1.5f32, 1.5] {
            let mut x = start;
            for frame in 0..6 {
                // 字は 200 px/秒。ずれは、いまの字の位置からの差
                let c = leap_curve(x, 2.0, -4.0, 200.0, 0.02, 0.016, 24.0);
                assert!((c.at(0.0) - x).abs() < 0.01, "跳ばない（{frame}）");
                x = c.at(1.0 / 60.0) - 200.0 / 60.0;
            }
            assert!(x.abs() < 0.3, "6 コマで見えなくなる: {start} → {x}");
        }
    }

    #[test]
    fn a_leap_returns_softly_when_nothing_arrives() {
        let c = leap_curve(90.0, 0.0, 100.0, 600.0, 0.02, 0.03, 24.0);
        let step: Vec<f32> = (0..500).map(|k| c.at(k as f64 * 0.001)).collect();
        let most = step.iter().copied().fold(f32::MIN, f32::max);
        assert!(most > 112.0 && most <= 124.5, "先読みの量は上限まで: {most}");
        assert_eq!(c.at(0.5), 100.0);
        assert!(step.windows(2).all(|w| (w[1] - w[0]).abs() < 1.0), "途中で跳ばない");
    }

    #[test]
    fn a_leap_settles_with_a_soft_start_and_end_and_never_crosses() {
        for (a, b) in [(112.0f32, 100.0), (88.0, 100.0), (101.0, 100.0)] {
            let c = leap_back(a, b);
            assert!((c.at(0.0) - a).abs() < 0.01 && c.vel(0.0).abs() < 0.1, "速さ 0 から");
            assert!(c.vel(c.end - 1e-4).abs() < 20.0, "そっと止まる");
            let side = (a - b).signum();
            assert!((0..200).all(|k| (c.at(k as f64 * 0.001) - b) * side >= -0.01), "越えない");
            assert_eq!(c.at(0.1), b);
        }
        // 大きなずれは 60 ms までに戻る（遅れて見えない）
        assert_eq!(leap_back(112.0, 100.0).at(0.0601), 100.0);
    }

    /// 60 Hz で毎コマ見た字（位置は 1 px 単位）に、`leap` で付いていく。返すのは、コマごとの（字の本当の位置, 訳の位置）
    fn chase(y: impl Fn(f64) -> f64, frames: i32) -> Vec<(f32, f32)> {
        let (t0, frame) = (Instant::now(), 1.0 / 60.0);
        let at = |s: f64| t0 + std::time::Duration::from_secs_f64(1.0 + s);
        let mut g = Glide::rest((0.0, y(0.0).round() as f32));
        let (mut out, mut moved) = (Vec::new(), 0.0);
        for k in 1..frames {
            // 撮って 5 ms で置き直し、次の合成（1 コマ後）で画面に出る。DComp の動きはその合成で始まる
            let (t, seen) = (k as f64 * frame, y(k as f64 * frame).round() as f32);
            if seen != g.to.1 {
                g = toward(&g, Motion::Leap, at(t + 0.005), (0.0, seen), 1.0, (10_000_000 + (t * 1e7) as i64, 0.005), frame - 0.005);
                moved = t;
            } else if t - moved > 1.25 * frame {
                // 来るはずの動きが来ない: 止まったとみなす（`Pace::stopped_in_frame`）
                g = settled(&g, Motion::Leap, at(t + 0.005));
            }
            out.push((y(t + frame) as f32, g.at(at(t + 0.005)).1));
        }
        out
    }

    /// 位置は 1 px 単位でしか見えないが、同じ速さで動く字には、同じ速さで付いていく（1 コマの差だけで速さを測ると、
    /// 2 px・3 px と交互に見えるたびに揺れる）
    #[test]
    fn a_leap_follows_steady_text_steadily() {
        for v in [40.0, 160.0, 230.0] {
            let seen = chase(|t| v * t, 40);
            let steady = &seen[12..];
            let step = v as f32 / 60.0;
            let worst = steady.windows(2).map(|w| (w[1].1 - w[0].1 - step).abs()).fold(0.0, f32::max);
            assert!(worst < 0.9, "{v} px/秒: 1 コマの進みの乱れ {worst}");
            let far = steady.iter().map(|(y, o)| (o - y).abs()).fold(0.0, f32::max);
            assert!(far < 1.2, "{v} px/秒: 字との差 {far}");
        }
    }

    /// 減速している字は、いまの速さのままは進まない（ホイールの 1 段。止まりぎわに行き過ぎて戻ると、行き来に見える）
    #[test]
    fn a_leap_leads_slowing_text_less() {
        let seen = chase(|t| 200.0 * (1.0 - (-t / 0.07).exp()), 30);
        let past = seen[4..].iter().map(|(y, o)| o - y).fold(f32::MIN, f32::max);
        // 減速を見込まなければ 9 px 近く出る。1 px 単位の位置からは、終わりの数 px は見分けられない
        assert!(past < 5.0, "字より先に出た量 {past}");
    }

    /// 描くのが 1 コマ抜けただけの字を、止まったと取り違えても、速さを忘れずに先読みの道へ戻る（忘れると、見えた位置まで
    /// 下がってから先読みをやり直すので、引っかかって見える）
    #[test]
    fn a_leap_stopped_by_mistake_goes_on_from_its_speed() {
        for d in [-1.0f32, 1.0] {
            let (t0, v) = (Instant::now(), 240.0 * d);
            let at = |k: i32| t0 + std::time::Duration::from_micros(16_667 * k as u64);
            let shot = |k: i32| 10_000_000 + 166_667 * k as i64;
            let y = |k: i32| v * k as f32 / 60.0;
            let mut g = Glide::rest((0.0, 0.0));
            for k in 1..=8 {
                g = toward(&g, Motion::Leap, at(k), (0.0, y(k)), 1.0, (shot(k), 0.01), 0.01);
            }
            // 9 コマ目は描かれず、止まったと見た。10 コマ目で、2 コマ分動いた
            g = settled(&g, Motion::Leap, at(9));
            g = toward(&g, Motion::Leap, at(10), (0.0, y(10)), 1.0, (shot(10), 0.01), 0.01);
            let ahead = (g.at(at(10)).1 - y(10)) * d;
            assert!(ahead > 240.0 * 0.02 * 0.8, "見えた位置より、画面に出るまでの分だけ先: {ahead}");
        }
    }

    /// 「止まっている」と続けて分かっても、戻りを始めからやり直さない（16 ms おきに届くと、落ち着くまで 0.3 秒かかった）
    #[test]
    fn repeated_stops_do_not_restart_the_return_of_a_leap() {
        let t0 = Instant::now();
        let at = |ms: u64| t0 + std::time::Duration::from_millis(ms);
        // 字は 100 で止まった。訳は 112 で、外へ進んでいる途中
        let mut g = Glide { t0: Some(t0), to: (0.0, 100.0), last: Some(t0), ..Default::default() };
        g.y = leap_curve(112.0, 12.0, 100.0, 400.0, 0.02, 0.05, 24.0);
        for ms in [5, 21, 37, 53] {
            g = settled(&g, Motion::Leap, at(ms));
        }
        assert!((g.at(at(66)).1 - 100.0).abs() < 0.01, "最初に分かってから 60 ms で落ち着く: {}", g.at(at(66)).1);
    }

    #[test]
    fn prediction_builds_up_only_on_the_axis_that_keeps_moving() {
        let mut g = Glide::default();
        for (i, y) in [0.0, 1.0, 2.0, 1.0].into_iter().enumerate() {
            g.remember(1_000_000 + 200_000 * i as i64, (i as f32, y));
        }
        assert_eq!(g.lead_gain(50.0, |p| p.1), 1.0);
        assert_eq!(g.lead_gain(50.0, |p| p.2), 0.0);
        assert!((g.lead_gain(-50.0, |p| p.2) - 0.4).abs() < 0.001);
    }

    #[test]
    fn the_flowing_prediction_keeps_position_and_speed_continuous() {
        // 見えている位置 100・速さ −200 px/秒（前の曲線の途中）。字は撮った時刻に 120 にあり、600 px/秒で動いている
        let c = flow_curve(100.0, -200.0, 120.0, 600.0, 0.02, 0.03, 24.0);
        assert!((c.at(0.0) - 100.0).abs() < 1e-3 && (c.vel(0.0) + 200.0).abs() < 1e-2);
        // 区間の境目で、位置も速さも跳ねない
        for i in 1..c.n {
            let t = c.segs[i].0;
            assert!((c.at(t - 1e-5) - c.at(t + 1e-5)).abs() < 0.05, "位置 {i}");
            assert!(
                (c.vel(t - 1e-5) - c.vel(t + 1e-5)).abs() < 20.0,
                "速さ {i}: {} {}",
                c.vel(t - 1e-5),
                c.vel(t + 1e-5)
            );
        }
        // 先読みの量は上限まで、届かなければ実際の位置へ戻って止まる
        let most = (0..400).map(|k| c.at(k as f64 * 0.001)).fold(f32::MIN, f32::max);
        assert!(most <= 120.0 + 24.0 + 0.5, "{most}");
        assert_eq!((c.at(c.end + 0.1), c.vel(c.end + 0.1)), (120.0, 0.0));
        // 止まっている字（速さ 0）なら、その位置へ寄るだけ
        let still = flow_curve(118.0, 0.0, 120.0, 0.0, 0.02, 0.03, 24.0);
        assert!((still.at(0.2) - 120.0).abs() < 1e-3);
    }

    #[test]
    fn a_curve_follows_its_pieces_and_then_stays() {
        let mut c = Curve::default();
        c.push(0.0, 10.0, 100.0, 0.0);
        c.push(0.1, 20.0, 0.0, 0.0);
        c.end = 0.2;
        c.last = 5.0;
        assert_eq!(c.at(-1.0), 10.0);
        assert!((c.at(0.05) - 15.0).abs() < 1e-4);
        assert_eq!(c.at(0.15), 20.0);
        assert_eq!(c.at(0.2), 5.0);
        assert_eq!(Curve::rest(3.0).at(1.0), 3.0);
    }

    #[test]
    fn the_prediction_runs_ahead_by_the_display_delay_then_comes_back() {
        // 100 px/s で動いていて、撮ってから画面に出るまで 50 ms: 1 回の合成のあとは 6.6 px 先、見てから 0.1 秒
        // （ここから 50 ms）まで進み、そのあと届かなければ実際の位置へ戻る
        let c = predict_curve(0.0, 0.0, 100.0, 0.05, 1.0, 24.0);
        assert!((c.at(CONVERGE_S) - 100.0 * (0.05 + CONVERGE_S) as f32).abs() < 0.01);
        assert!((c.at(0.05) - 10.0).abs() < 0.01);
        assert!((c.at(0.05 + BACK_AFTER_S * 0.5) - 10.0).abs() < 0.01);
        assert_eq!(c.at(10.0), 0.0);
        // 先読みの量は上限まで
        let fast = predict_curve(0.0, 0.0, 2000.0, 0.05, 1.0, 24.0);
        assert!((0..100).all(|i| fast.at(i as f64 * 0.005) <= 24.0 + 1e-3));
        // 止まっていれば、行き先へ移るだけ
        let still = predict_curve(3.0, 0.0, 0.0, 0.05, 1.0, 24.0);
        // 進むのは次の絵が届くはずの頃まで
        let short = predict_curve(0.0, 0.0, 100.0, 0.02, 0.03, 24.0);
        assert!((short.at(0.03) - 5.0).abs() < 0.01 && (short.at(0.04) - 5.0).abs() < 0.01);
        assert_eq!(still.at(1.0), 0.0);
    }

    #[test]
    fn speed_comes_from_the_capture_times() {
        let mut g = Glide::default();
        // 60 Hz で 2 px ずつ（120 px/s）。届いた時刻ではなく撮った時刻で測る
        for k in 0..4 {
            g.remember(1_000_000 + k * 166_667, (2.0 * k as f32, 0.0));
        }
        let ((vx, vy), gap) = g.velocity().expect("speed");
        assert!((vx - 120.0).abs() < 1.0, "{vx}");
        assert!(vy.abs() < 1e-3);
        assert!((gap - 0.0166667).abs() < 1e-4);
        // 止まりかけ（最後の 1 歩が遅い）は、遅い方の速さ。折り返したら 0
        g.remember(1_000_000 + 4 * 166_667, (6.5, 0.0));
        assert!((g.velocity().expect("speed").0 .0 - 30.0).abs() < 1.0);
        g.remember(1_000_000 + 5 * 166_667, (5.0, 0.0));
        assert_eq!(g.velocity().expect("speed").0 .0, 0.0);
        // 1 点だけ・古い点は使わない
        let mut one = Glide::default();
        one.remember(5_000_000, (1.0, 1.0));
        assert!(one.velocity().is_none());
        one.remember(5_000_000 + 2 * PREDICT_WINDOW_100NS, (9.0, 9.0));
        assert!(one.velocity().is_none());
    }
}
