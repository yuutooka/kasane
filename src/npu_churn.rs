//! 開発用: `kasane npu-churn [--secs 120] [--threads 4]`。NPU（K2・R1・W1）を短命のスレッドから呼んでは、そのスレッドを
//! 終わらせるのを繰り返す（窓に重ねては外すのと、低遅延の設定で OCR の 1 回ごとに立てるスレッドの真似）。その間ずっと、
//! 見張りの真似のスレッドが W1 を流し続ける。
//!
//! NPU の時間切れ（DPU timeout）で落ちるかを確かめる（docs/known-issues.md §1）。いくつか同時に流すと、プロセスを
//! またいで NPU を取り合う。
//! - `KASANE_NPU_HOST=0`（kasane の中で NPU を動かす、前の形）: 時間切れでプロセスごと消える（終わりの行が出ない。
//!   終了コード -1073740791 = 0xc0000409）
//! - 既定（NPU は子のプロセス。k2/host.rs）: 落ちるのは子だけ。こちらは最後まで流れ、立て直した数が stderr に出る

use std::sync::atomic::{AtomicBool, AtomicUsize, Ordering};
use std::sync::Arc;
use std::time::{Duration, Instant};

#[cfg(windows)]
use windows::Win32::System::Com::{CoInitializeEx, COINIT_MULTITHREADED};

use crate::k2;

/// 試しに使う窓の絵の大きさ（`--size` で替える。1920x1080 なら K2 は 1280x704 のタイルを使う）
const SIZE: (usize, usize) = (1280, 720);

/// 読む係・見張りのスレッドと同じく、COM の MTA に入る
fn enter_mta() {
    #[cfg(windows)]
    let _ = unsafe { CoInitializeEx(None, COINIT_MULTITHREADED) };
}

/// 明るい地に、字の行のような暗い縞を並べた窓の絵（BGRA）。`k` で少しずらす（W1 に動きを見せる）。
fn frame(k: usize, (w, h): (usize, usize)) -> Vec<u8> {
    let mut px = vec![235u8; w * h * 4];
    for row in 0..12 {
        let y0 = 40 + row * 52 + k * 2;
        for word in 0..8 {
            let x0 = 60 + word * 140 + (row * 13 + k * 5) % 30;
            let len = 60 + (row * 7 + word * 11) % 50;
            for y in y0..(y0 + 14).min(h) {
                for x in (x0..(x0 + len).min(w)).filter(|x| (x / 3) % 2 == 0) {
                    let i = (y * w + x) * 4;
                    px[i..i + 3].fill(30);
                }
            }
        }
    }
    px
}

#[derive(Default)]
struct Counts {
    /// 答えが返った NPU の呼び出し
    calls: AtomicUsize,
    /// しくじりが返った呼び出し（NPU の中のしくじり。落ちたのとは違う）
    errors: AtomicUsize,
    /// 見張りの真似が流した W1
    watches: AtomicUsize,
    /// 答えが無かった呼び出し（立て直している途中・待たない呼び出しで前が使っていた）
    skipped: AtomicUsize,
}

impl Counts {
    fn tally<T, E>(&self, r: Option<Result<T, E>>) {
        match r {
            Some(Ok(_)) => self.calls.fetch_add(1, Ordering::Relaxed),
            Some(Err(_)) => self.errors.fetch_add(1, Ordering::Relaxed),
            // 開いていない（立て直している途中）・待たない呼び出しで前が使っていた
            None => self.skipped.fetch_add(1, Ordering::Relaxed),
        };
    }
}

pub fn run(args: &[String]) -> i32 {
    let mut secs = 120u64;
    let mut threads = 4usize;
    let (mut w, mut h) = SIZE;
    let mut it = args.iter();
    while let Some(a) = it.next() {
        let v = it.next().map(String::as_str).unwrap_or("");
        let size = v.split_once('x').and_then(|(a, b)| Some((a.parse::<usize>().ok()?, b.parse::<usize>().ok()?)));
        match (a.as_str(), v.parse::<u64>().ok(), size) {
            ("--secs", Some(v), _) => secs = v,
            ("--threads", Some(v), _) => threads = (v as usize).max(1),
            ("--size", _, Some((sw, sh))) if sw >= 640 && sh >= 720 => (w, h) = (sw, sh),
            _ => {
                eprintln!("使い方: kasane npu-churn [--secs 120] [--threads 4] [--size 1280x720]");
                return 2;
            }
        }
    }
    println!(
        "NPU を動かす所: {}",
        if k2::use_host() { "子のプロセス（k2/host.rs）" } else { "kasane の中（KASANE_NPU_HOST=0）" }
    );
    k2::start();
    let opening = Instant::now();
    while k2::loading() {
        if opening.elapsed() > Duration::from_secs(300) {
            eprintln!("K2 が 300 秒たっても開きません");
            return 1;
        }
        std::thread::sleep(Duration::from_millis(100));
    }
    let frames: Arc<Vec<Vec<u8>>> = Arc::new((0..3).map(|k| frame(k, (w, h))).collect());
    if k2::detect_wait(&frames[0], w, h).is_none() {
        eprintln!("K2 を開けません（理由は上の行）");
        return 1;
    }
    let fit = k2::watcher::Fit::of(w, h);
    let small: Vec<Vec<u8>> = frames.iter().map(|f| k2::watcher::shrink(f, w, h, fit)).collect();
    let watch_input = Arc::new(k2::watcher::input([&small[0], &small[1], &small[2]]));
    let can_read = k2::can_read_now() == Some(true);
    // R1 に読ませる行: K2 が見つけた行（8 本まで）。見つからなければ、決め打ちの 1 本
    let lines: Arc<Vec<k2::ReadLine>> = Arc::new(match k2::detect_wait(&frames[0], w, h) {
        Some(Ok((found, _))) if !found.is_empty() => found.iter().take(8).map(k2::ReadLine::of).collect(),
        _ => vec![k2::ReadLine { baseline: [[60.0, 54.0], [400.0, 54.0]], x_height: 10.0 }],
    });
    println!(
        "{secs} 秒、1 回に {threads} 本のスレッドを立てては終わらせます（窓 {w}x{h}、R1 {}、行 {}）",
        if can_read { "あり" } else { "なし" },
        lines.len()
    );

    let counts = Arc::new(Counts::default());
    let stop = Arc::new(AtomicBool::new(false));
    // 見張りの真似: ずっと生きていて、W1 を流し続ける（待たない呼び方）
    let watcher = {
        let (counts, stop, input) = (counts.clone(), stop.clone(), watch_input.clone());
        std::thread::Builder::new().name("kasane-churn-watch".into()).spawn(move || {
            enter_mta();
            while !stop.load(Ordering::Relaxed) {
                let mut buf = (*input).clone();
                if matches!(k2::watch(&mut buf), Some(Ok(_))) {
                    counts.watches.fetch_add(1, Ordering::Relaxed);
                }
                std::thread::sleep(Duration::from_millis(5));
            }
        })
    };

    let started = Instant::now();
    let mut report = started;
    let mut rounds = 0usize;
    let mut lost = 0usize;
    while started.elapsed() < Duration::from_secs(secs) {
        let handles: Vec<_> = (0..threads)
            .map(|t| {
                let (frames, lines, input, counts) =
                    (frames.clone(), lines.clone(), watch_input.clone(), counts.clone());
                std::thread::Builder::new().name("kasane-churn".into()).spawn(move || {
                    // 窓ごとの読む係の真似: 立って、NPU を呼んで、終わる
                    enter_mta();
                    let px = &frames[(rounds + t) % frames.len()];
                    counts.tally(k2::detect_wait(px, w, h));
                    // 低遅延の設定の真似: OCR の 1 回ごとに立てて K2 を流し、終わるスレッド
                    std::thread::scope(|s| {
                        s.spawn(|| counts.tally(k2::detect_wait(px, w, h)));
                    });
                    if can_read {
                        counts.tally(k2::read_wait(px, w, h, &lines));
                    }
                    let mut buf = (*input).clone();
                    counts.tally(k2::watch(&mut buf));
                })
            })
            .collect();
        for h in handles {
            match h.map(|h| h.join()) {
                Ok(Ok(())) => {}
                // 立てられなかった・中で panic した
                _ => lost += 1,
            }
        }
        rounds += 1;
        if report.elapsed() >= Duration::from_secs(10) {
            report = Instant::now();
            println!(
                "{:>4} 秒: {rounds} 回（スレッド {}）、NPU の答え {}、しくじり {}、答え無し {}、見張りの W1 {}",
                started.elapsed().as_secs(),
                rounds * threads * 2,
                counts.calls.load(Ordering::Relaxed),
                counts.errors.load(Ordering::Relaxed),
                counts.skipped.load(Ordering::Relaxed),
                counts.watches.load(Ordering::Relaxed)
            );
        }
    }
    stop.store(true, Ordering::Relaxed);
    if let Ok(h) = watcher {
        let _ = h.join();
    }
    println!(
        "落ちずに終わりました: {secs} 秒で {rounds} 回、短命のスレッド {} 本が NPU を呼んで終わりました（NPU の答え {}、\
         しくじり {}、答え無し {}、見張りの W1 {}、立てられなかった・panic {lost}）",
        rounds * threads * 2,
        counts.calls.load(Ordering::Relaxed),
        counts.errors.load(Ordering::Relaxed),
        counts.skipped.load(Ordering::Relaxed),
        counts.watches.load(Ordering::Relaxed)
    );
    0
}
