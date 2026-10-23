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
use std::sync::Arc;
use std::thread::JoinHandle;
use std::time::Instant;

use windows::core::{w, Interface, Result, PCWSTR};
use windows::Win32::Foundation::{COLORREF, HWND, LPARAM, LRESULT, POINT, WPARAM};
use windows::Win32::Graphics::Direct2D::Common::D2D_RECT_F;
use windows::Win32::Graphics::DirectComposition::{
    IDCompositionDesktopDevice, IDCompositionSurface, IDCompositionTarget, IDCompositionVisual2, IDCompositionVisual3,
};
use windows::Win32::System::LibraryLoader::GetModuleHandleW;
use windows::Win32::System::Threading::GetCurrentThreadId;
use windows::Win32::UI::Accessibility::{SetWinEventHook, UnhookWinEvent, HWINEVENTHOOK};
use windows::Win32::UI::WindowsAndMessaging::*;

use crate::geom::{self, Rect};
use crate::gfx::{rgba, Corner, Gfx};
use crate::look::render::Painted;
use crate::panel::Mode;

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
/// マウスを乗せたとき・外したときの原文への切り替え（ユーザーの判定: 0.1 秒）
const HOVER_FADE_S: f64 = 0.1;
/// カーソルを見る間隔（ms）。訳が出ている間だけ。
const HOVER_POLL_MS: u32 = 33;
const TIMER_ALIVE: usize = 1;
const TIMER_HOVER: usize = 2;
/// 選んだ直後に四隅の括弧を見せる長さ（秒）: 出る・とどまる・消える
const CORNER_TIMES: (f64, f64, f64) = (0.12, 1.0, 0.4);
const CORNER_COLOR: windows::Win32::Graphics::Direct2D::Common::D2D1_COLOR_F = rgba(0.25, 1.00, 0.68, 0.90);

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
    /// 翻訳を待っている印（文の下の細い線。ゆっくり明滅する）。
    Pending {
        key: u64,
        x: i32,
        y: i32,
        painted: Painted,
    },
    /// 下の画素が変わった（スクロール・書き換え）ので隠す / 確かめ終わったので戻す。
    Pause {
        key: u64,
        paused: bool,
    },
    /// 描き直さずに位置だけずらす（スクロールなど）。
    Move {
        key: u64,
        dx: i32,
        dy: i32,
    },
    Remove {
        key: u64,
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
                    TIMER_HOVER => {
                        with_state(|st| st.hover());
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

/// 出している訳 1 つ。
struct BlockVisual {
    visual: IDCompositionVisual2,
    visual3: IDCompositionVisual3,
    _surface: IDCompositionSurface,
    x: i32,
    y: i32,
    hover: Rect,
    hovered: bool,
    /// 下の画素が変わったので隠している
    paused: bool,
    /// いま見せているか（不透明度の行き先）。吹き出しは印と吹き出しそれぞれ
    shown: bool,
    chip_shown: bool,
    /// 下にはみ出した訳（手前の層にある）
    top: bool,
    /// 置いた入れ物（0 = 窓そのもの。吹き出しと待ちの線はいつも 0）
    container: u32,
    kind: Kind,
}

/// 入れ物 1 つ: ふつうの訳の層と手前の層に 1 つずつ親の visual を置き、どちらも見えている範囲で切る。
/// 子の訳の位置は、この親からの相対（= 窓の座標 − ずらした量）。
struct ContainerVisual {
    normal: IDCompositionVisual2,
    top: IDCompositionVisual2,
    /// 見えている範囲（窓の座標）
    clip: Rect,
    /// 中身をずらした量の積み上げ（親の visual の位置）
    ox: i32,
    oy: i32,
}

impl ContainerVisual {
    /// 親の位置と、切る範囲（親からの相対）を当てはめる。
    fn place(&self) -> Result<()> {
        let r = D2D_RECT_F {
            left: (self.clip.x - self.ox) as f32,
            top: (self.clip.y - self.oy) as f32,
            right: (self.clip.x + self.clip.w - self.ox) as f32,
            bottom: (self.clip.y + self.clip.h - self.oy) as f32,
        };
        unsafe {
            for v in [&self.normal, &self.top] {
                v.SetOffsetX2(self.ox as f32)?;
                v.SetOffsetY2(self.oy as f32)?;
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
        Kind::Pending => (true, false),
    }
}

/// 見せるべき状態に合わせる（`seconds` 秒でフェード。0 ならすぐ）。変えたら true。Commit は呼び出し側。
fn sync(dcomp: &IDCompositionDesktopDevice, b: &mut BlockVisual, mode: Mode, seconds: f64) -> bool {
    if matches!(b.kind, Kind::Pending) {
        return false; // 待ちの線は自分で明滅している
    }
    let (want, chip) = desired(b, mode);
    let set = |v: &IDCompositionVisual3, on: bool| unsafe {
        if seconds <= 0.0 {
            let _ = v.SetOpacity2(if on { 1.0 } else { 0.0 });
        } else {
            let (from, to) = if on { (0.0, 1.0) } else { (1.0, 0.0) };
            let _ = fade(dcomp, v, from, to, seconds);
        }
    };
    let mut changed = false;
    if want != b.shown {
        set(&b.visual3, want);
        b.shown = want;
        changed = true;
    }
    if let Kind::Note { chip3, .. } = &b.kind {
        if chip != b.chip_shown {
            set(chip3, chip);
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
    /// 訳を載せる層と、括弧を載せる層（括弧が手前）
    blocks_layer: IDCompositionVisual2,
    /// 下にはみ出した訳の層（ふつうの訳より手前、吹き出しより奥）
    top_layer: IDCompositionVisual2,
    /// 吹き出しの層（訳より手前）
    notes_layer: IDCompositionVisual2,
    corners_layer: IDCompositionVisual3,
    blocks: HashMap<u64, BlockVisual>,
    /// 入れ物（0 = 窓そのものは持たない。層に直接置く）
    containers: HashMap<u32, ContainerVisual>,
    corners: Vec<CornerVisual>,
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
            let blocks_layer = gfx.dcomp.CreateVisual().map_err(err)?;
            let top_layer = gfx.dcomp.CreateVisual().map_err(err)?;
            let notes_layer = gfx.dcomp.CreateVisual().map_err(err)?;
            let corners_layer: IDCompositionVisual3 = gfx.dcomp.CreateVisual().and_then(|v| v.cast()).map_err(err)?;
            // (false, None) = 兄弟の一番手前。(true, None) だと一番奥に入る（DComp の仕様）
            root.AddVisual(&blocks_layer, false, None).map_err(err)?;
            root.AddVisual(&top_layer, false, None).map_err(err)?;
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
                top_layer,
                notes_layer,
                corners_layer,
                blocks: HashMap::new(),
                containers: HashMap::new(),
                corners: Vec::new(),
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
            st.flash_corners().map_err(err)?;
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
        for cmd in batch {
            match cmd {
                Cmd::Show { key, x, y, painted, hover, top, container } => {
                    if let Err(e) = self.show(key, (x, y), painted, hover, top, container) {
                        eprintln!("訳を出せません: {e}");
                    }
                }
                Cmd::Container { id, clip } => {
                    if let Err(e) = self.container(id, clip) {
                        eprintln!("入れ物を作れません: {e}");
                    }
                }
                Cmd::ScrollContainer { id, dx, dy } => self.scroll_container(id, dx, dy),
                Cmd::RemoveContainer { id } => self.remove_container(id),
                Cmd::Note { key, x, y, marker, chip_x, chip_y, chip, hover } => {
                    if let Err(e) = self.note(key, (x, y, marker), (chip_x, chip_y, chip), hover) {
                        eprintln!("吹き出しを出せません: {e}");
                    }
                }
                Cmd::Pending { key, x, y, painted } => {
                    if let Err(e) = self.pending(key, x, y, painted) {
                        eprintln!("待ちの印を出せません: {e}");
                    }
                }
                Cmd::Pause { key, paused } => self.pause(key, paused),
                Cmd::Move { key, dx, dy } => {
                    let (ox, oy) = self.blocks.get(&key).map_or((0, 0), |b| self.origin(b.container));
                    if let Some(b) = self.blocks.get_mut(&key) {
                        b.x += dx;
                        b.y += dy;
                        b.hover.x += dx;
                        b.hover.y += dy;
                        unsafe {
                            let _ = b.visual.SetOffsetX2((b.x - ox) as f32);
                            let _ = b.visual.SetOffsetY2((b.y - oy) as f32);
                            if let Kind::Note { chip, x, y, .. } = &mut b.kind {
                                *x += dx;
                                *y += dy;
                                let _ = chip.SetOffsetX2(*x as f32);
                                let _ = chip.SetOffsetY2(*y as f32);
                            }
                        }
                    }
                }
                Cmd::Remove { key } => self.remove_now(key),
            }
        }
        unsafe {
            let _ = self.gfx.dcomp.Commit();
        }
        self.update_hover_timer();
        (self.blocks.len(), self.uploads)
    }

    /// 入れ物 `container` の、ふつうの訳（`top` なら手前）の親の visual。入れ物が無ければ層そのもの。
    fn parent(&self, container: u32, top: bool) -> IDCompositionVisual2 {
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
        unsafe {
            let normal = self.gfx.dcomp.CreateVisual()?;
            let top = self.gfx.dcomp.CreateVisual()?;
            self.blocks_layer.AddVisual(&normal, false, None)?;
            self.top_layer.AddVisual(&top, false, None)?;
            let c = ContainerVisual { normal, top, clip, ox: 0, oy: 0 };
            c.place()?;
            self.containers.insert(id, c);
        }
        Ok(())
    }

    /// 入れ物の中身（子の訳）をまとめてずらす。外枠（切る範囲）は窓に対して動かない。
    fn scroll_container(&mut self, id: u32, dx: i32, dy: i32) {
        let Some(c) = self.containers.get_mut(&id) else { return };
        c.ox += dx;
        c.oy += dy;
        let _ = c.place();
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
        unsafe {
            let _ = self.blocks_layer.RemoveVisual(&c.normal);
            let _ = self.top_layer.RemoveVisual(&c.top);
        }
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
        // 入れ物がまだ無い（作る指示より先に届いた・片付けたあと）なら、窓そのものに置く
        let container = if self.containers.contains_key(&container) { container } else { 0 };
        let surface = self.gfx.upload(painted.w, painted.h, &painted.pixels)?;
        self.uploads += 1;
        let (ox, oy) = self.origin(container);
        let new_parent = self.parent(container, top);
        let old_parent = self.blocks.get(&key).map(|b| self.parent(b.container, b.top));
        unsafe {
            if let Some(b) = self.blocks.get_mut(&key).filter(|b| matches!(b.kind, Kind::Translation)) {
                // 同じ場所の差し替え: 中身だけ替える（隠していたら戻す）
                b.paused = false;
                sync(&self.gfx.dcomp, b, crate::panel::mode(), BLOCK_FADE_IN_S);
                if b.top != top || b.container != container {
                    // はみ出すようになった / 収まるようになった・入れ物が変わった: 親を移す
                    if let Some(from) = &old_parent {
                        from.RemoveVisual(&b.visual)?;
                    }
                    new_parent.AddVisual(&b.visual, false, None)?;
                    b.top = top;
                    b.container = container;
                }
                b.visual.SetContent(&surface)?;
                b.visual.SetOffsetX2((x - ox) as f32)?;
                b.visual.SetOffsetY2((y - oy) as f32)?;
                b._surface = surface;
                b.x = x;
                b.y = y;
                b.hover = hover;
                return Ok(());
            }
            let visual = self.gfx.dcomp.CreateVisual()?;
            let visual3: IDCompositionVisual3 = visual.cast()?;
            visual.SetContent(&surface)?;
            visual.SetOffsetX2((x - ox) as f32)?;
            visual.SetOffsetY2((y - oy) as f32)?;
            visual3.SetOpacity2(0.0)?;
            new_parent.AddVisual(&visual, false, None)?;
            let mut b = BlockVisual {
                visual,
                visual3,
                _surface: surface,
                x,
                y,
                hover,
                hovered: false,
                paused: false,
                shown: false,
                chip_shown: false,
                top,
                container,
                kind: Kind::Translation,
            };
            // 見せ方が「マウスを乗せたときだけ」「隠す」なら見せないまま
            sync(&self.gfx.dcomp, &mut b, crate::panel::mode(), BLOCK_FADE_IN_S);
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
                x: mx,
                y: my,
                hover,
                hovered: false,
                paused: false,
                shown: false,
                chip_shown: false,
                top: false,
                container: 0,
                kind,
            };
            sync(&self.gfx.dcomp, &mut b, crate::panel::mode(), BLOCK_FADE_IN_S);
            self.blocks.insert(key, b);
        }
        Ok(())
    }

    /// 翻訳待ちの線を出す。ゆっくり明滅させる（DComp のアニメーションは繰り返せないので、30 秒ぶん並べる）。
    fn pending(&mut self, key: u64, x: i32, y: i32, painted: Painted) -> Result<()> {
        self.remove_now(key);
        let surface = self.gfx.upload(painted.w, painted.h, &painted.pixels)?;
        unsafe {
            let visual = self.gfx.dcomp.CreateVisual()?;
            let visual3: IDCompositionVisual3 = visual.cast()?;
            visual.SetContent(&surface)?;
            visual.SetOffsetX2(x as f32)?;
            visual.SetOffsetY2(y as f32)?;
            let anim = self.gfx.dcomp.CreateAnimation()?;
            let half = 0.6;
            for i in 0..50 {
                let (from, to) = if i % 2 == 0 { (0.25f32, 0.9f32) } else { (0.9, 0.25) };
                anim.AddCubic(i as f64 * half, from, ((to - from) as f64 / half) as f32, 0.0, 0.0)?;
            }
            anim.End(50.0 * half, 0.6)?;
            visual3.SetOpacity(&anim)?;
            self.blocks_layer.AddVisual(&visual, false, None)?;
            let hover = Rect::default();
            self.blocks.insert(
                key,
                BlockVisual {
                    visual,
                    visual3,
                    _surface: surface,
                    x,
                    y,
                    hover,
                    hovered: false,
                    paused: false,
                    shown: true,
                    chip_shown: false,
                    top: false,
                    container: 0,
                    kind: Kind::Pending,
                },
            );
        }
        Ok(())
    }

    /// 下の画素が変わった訳をすぐ隠す（ずれた所に訳が残らないように）/ 戻す。
    fn pause(&mut self, key: u64, paused: bool) {
        let Some(b) = self.blocks.get_mut(&key) else { return };
        if b.paused == paused || matches!(b.kind, Kind::Pending) {
            return;
        }
        b.paused = paused;
        // 隠すときはすぐ（ずれた所に残さない）、戻すときはフェードで
        sync(&self.gfx.dcomp, b, crate::panel::mode(), if paused { 0.0 } else { BLOCK_FADE_IN_S });
    }

    /// すぐに片付ける（消す指示・同じ key で出し直すとき）。
    fn remove_now(&mut self, key: u64) {
        let Some(b) = self.blocks.remove(&key) else { return };
        let parent = self.parent(b.container, b.top);
        unsafe {
            match &b.kind {
                Kind::Note { chip, .. } => {
                    let _ = self.notes_layer.RemoveVisual(&b.visual);
                    let _ = self.notes_layer.RemoveVisual(chip);
                }
                _ => {
                    let _ = parent.RemoveVisual(&b.visual);
                }
            }
        }
    }

    /// 訳が出ている間だけカーソルを見る。
    fn update_hover_timer(&mut self) {
        let want = !self.blocks.is_empty();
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
        let mut changed = false;
        for b in self.blocks.values_mut() {
            let h = b.hover;
            b.hovered = rx >= h.x && rx < h.x + h.w && ry >= h.y && ry < h.y + h.h;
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
            let painted = self.gfx.corner(corner, scale, CORNER_COLOR)?;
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

/// visual の不透明度を `from` から `to` へ `seconds` 秒で変える（Commit は呼び出し側）。
fn fade(dcomp: &IDCompositionDesktopDevice, v: &IDCompositionVisual3, from: f32, to: f32, seconds: f64) -> Result<()> {
    unsafe {
        let anim = dcomp.CreateAnimation()?;
        anim.AddCubic(0.0, from, ((to - from) as f64 / seconds) as f32, 0.0, 0.0)?;
        anim.End(seconds, to)?;
        v.SetOpacity(&anim)
    }
}
