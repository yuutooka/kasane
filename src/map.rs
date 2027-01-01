//! 地図（M3・M5）: 読み取りの結果のうち、フレームをまたいで残す物の入れ物。
//!
//! - 入れ物（Container）: 窓そのもの（Root）と、見えている範囲ごとの入れ物（View: UIA の文書・ブラウザの表示域、
//!   OCR で読んだ窓の中身）。オーバーレイでは入れ物ごとに親の visual を作り、見えている範囲で切る
//! - 欠片（Piece）: この回に読んだブロック。番号は位置に依らない（動いても同じ番号）
//! - 訳す単位（Unit）: いまは欠片 1 つ = 単位 1 つ。諦めた・やり直しの回数・翻訳待ち・記録の済み
//! - 置いた物（Placement）: オーバーレイに出している訳（描く単位）
//!
//! 書くのは読み取りのスレッドだけ（鍵は要らない）。設計: docs/architecture-next.md §3・§4・§7 の M3。
use std::collections::{HashMap, HashSet};
use std::time::{Duration, Instant};

use crate::geom::{clip, iou, relative, Rect};
use crate::paint::em_px;
use crate::uia::UiaBlock;

/// 欠片の番号。フレームをまたいで同じ物に同じ番号を付ける（今までの key_of は位置と文から作ったので、
/// 動くと変わり、諦めた・やり直しの回数・翻訳待ちがそのたびに消えていた）。
pub type PieceId = u64;

/// 入れ物の番号（0 = 窓そのもの）。
pub type ContainerId = u32;
pub const ROOT: ContainerId = 0;

/// 入れ物の種類。一覧（行の並び）・フロート（メニューなど）は後で足す。
#[derive(Clone, Copy, Debug, PartialEq)]
pub enum Kind {
    /// 窓そのもの（見えている範囲を持たないブロック）
    Root,
    /// 見えている範囲（UIA の文書・ブラウザの表示域、OCR で読んだ窓の中身）。中身がこの中でスクロールする
    View,
}

pub struct Container {
    pub id: ContainerId,
    pub kind: Kind,
    /// 見えている外枠（窓の枠からの相対）
    pub clip: Rect,
    /// 中身の座標 → 窓の座標のずれ（入れ物ごとずらした量の積み上げ。architecture-next §2.1）
    #[allow(dead_code)] // 中身の座標で欠片を覚える（M6 の単位作り）ときに使う
    pub offset: (i32, i32),
}

/// 入れ物の増減（オーバーレイに伝える）。外枠は窓の枠からの相対。
#[derive(Debug, PartialEq)]
pub enum ContainerChange {
    Add(ContainerId, Rect),
    Clip(ContainerId, Rect),
    Remove(ContainerId),
}

/// 地図に残る、追い続ける物（この回に読んだブロック 1 つ）。
pub struct Piece {
    pub id: PieceId,
    pub container: ContainerId,
    /// 読んだブロック（画面の座標）
    pub block: UiaBlock,
    /// 文字の箱（窓の枠からの相対）
    pub rel: Rect,
    /// 何回続けて読めているか（学習の組の persist。1 = この回はじめて）
    pub age: u32,
}

/// 打ち出しの字の間はこれより短い。伸びるのがこれより遅い文は、字が少しずつ出ているのではなく、書き換わった文とみなす
const TYPING_PACE_MAX: Duration = Duration::from_millis(300);
/// 打ち終わったとみなすまで待つ長さ（`Typing::hold`）の下限と上限
const TYPING_HOLD_MIN: Duration = Duration::from_millis(120);
const TYPING_HOLD_MAX: Duration = Duration::from_millis(450);
/// はじめて読めた文の先に字が増えたときの、1 字の間の見立て（まだ測れない。`Typing::hold` は、この 4 倍待つ）
const TYPING_PACE_GUESS: Duration = Duration::from_millis(75);
/// はじめて読めた欠片がこれより多い回は、画面が切り替わったとみなして、先に字が増えるかを見ない
const TYPED_NEW_MAX: usize = 4;
/// 見えはじめてからこの間の OCR の文は、打ち出しの途中かもしれないとみなす
const TYPING_FOR: Duration = Duration::from_secs(2);
/// 同じ文が「2 回続けて読めた」と数える 2 回は、これだけ離れた物（低遅延では 60 ms おきに読むことがあり、その間なら字が
/// 少しずつ出ている途中の文も同じに読める）
const REPEAT_MIN: Duration = Duration::from_millis(100);
/// はじめからこれより長く読めた文は、いちどに現れた文とみなして `REPEAT_MIN` を待たない。打ち出しなら、前の読みのあとに
/// 出るのは数文字まで（語の間が 60 ms を超えるのは 1 字 30 ms より遅いとき。読む間が 150 ms 空いても 5 字。OCR が
/// 出はじめの 4 字ほどを落としていても 9 字）
const TYPED_AT_ONCE: usize = 12;

/// 字が少しずつ出ているかもしれない欠片の、いちばん先の行。
#[derive(Clone, Copy, Debug, PartialEq)]
pub struct TypedRow {
    pub piece: PieceId,
    /// 行の箱（画面の座標）
    pub line: Rect,
    /// 字の高さ（px）
    pub em: f32,
}

/// 字が少しずつ出ている文（ゲームの会話など）。前の読みから伸びたと分かった欠片に付ける。
#[derive(Clone, Copy, Debug)]
pub struct Typing {
    /// 伸びはじめに気づいた 1 つ前の読みの、絵の時刻と字数
    from: (Instant, usize),
    /// いまの文をはじめて読んだ絵の時刻と字数
    since: (Instant, usize),
    /// いまの文は、文の終わりの印で終わっている
    ended: bool,
}

impl Typing {
    /// 次の字がこれだけ出なければ、打ち終わったとみなす: 1 字の間の 4 倍。空白が出ても画面は変わらないので、語の間では
    /// 2 字分、「, 」では 3 字分止まって見える（1 字 60 ms の会話は語の間で 120 ms 止まり、`CONFIRM` の 80 ms だけを見て
    /// いると、語ごとに訳して描き直していた）。文の終わりの印で終わる文は、そこで終わりのことが多いので、語の間より少し長い
    /// 2.5 倍。1 字の間は、伸びはじめからの平均。
    pub fn hold(&self) -> Duration {
        let letters = self.since.1.saturating_sub(self.from.1).max(1) as u32;
        let pace = self.since.0.saturating_duration_since(self.from.0) / letters;
        (if self.ended { pace * 5 / 2 } else { pace * 4 }).clamp(TYPING_HOLD_MIN, TYPING_HOLD_MAX)
    }
}

/// 訳す単位の状態（いまは欠片 1 つ = 単位 1 つ。番号は欠片と同じ）。
#[derive(Default)]
pub struct Unit {
    /// 描けなかった（小さすぎる・「英語のまま」を選んでいて入らない）。消えるまで頼み直さない
    pub gave_up: bool,
    /// 低遅延の下訳（`DraftLane`）を描こうとした。下訳で諦めても、確定の訳が届けば描き直す
    pub drafted: bool,
    /// 文字の箱が取れなかった回数（取り込みが描き直しと重なることがあるので、何回かやり直す）
    pub retries: u8,
    /// 翻訳を待っている（待ちの線を出すため）
    pub waiting: Option<Waiting>,
    /// 判定の記録に「新しく読んだ」と残した（見えている間は同じ記録を繰り返さない）
    pub traced: bool,
    /// 最後に記録した「描かなかった理由」（読み直しのたびに同じ理由を繰り返し残さない）
    pub last_miss: Option<&'static str>,
    /// OCR の欠片: 何回の OCR で続けて読めたか（同じ文が同じ所に。2 回なら、地が動いていても字は止まっている）
    pub reads: u32,
    /// OCR の欠片: はじめて読んだとき、辺り（字が少しずつ出る先も含む）が止まっていた
    pub calm: bool,
    /// はじめて読んだ時刻（読んでから描くまでの遅れを数える）
    pub first_seen: Option<std::time::Instant>,
    /// OCR の欠片: 前の読みから伸びた文（字が少しずつ出ている）
    pub typing: Option<Typing>,
    /// OCR の欠片: いちどに現れた文（`TYPED_AT_ONCE`）
    at_once: bool,
    /// OCR の欠片: 同じ文を続けて読めた、はじめと終わりの絵の時刻（そのあいだに先の字が増えたら、増えた時刻から:
    /// `Map::grew`）
    span: Option<(Instant, Instant)>,
    /// OCR の欠片: 読めた所の先に、まだ読めていない字が増えた（`Map::grew`）
    ahead: bool,
    /// 出きったか確かめているあいだに届いた訳（下訳は翻訳メモリに残らないので、ここに置く）
    pub arrived: Option<String>,
}

impl Unit {
    /// OCR で読んだ文が出きっている（字が少しずつ出ている途中の文を訳さない: architecture-next §17.1）。
    pub fn steady(&self) -> bool {
        self.calm || self.repeated()
    }

    /// 同じ文が 2 回続けて読めた（いちどに現れた文でなければ、`REPEAT_MIN` より離れた 2 回。字が少しずつ出ている文は、語の
    /// 間でも同じに読めるので、`Typing::hold` より離れた 2 回）。
    pub fn repeated(&self) -> bool {
        let apart = self.span.map_or(Duration::ZERO, |(first, last)| last.saturating_duration_since(first));
        let least = self.typed_hold().unwrap_or(if self.at_once { Duration::ZERO } else { REPEAT_MIN });
        self.reads >= 2 && apart >= least
    }

    /// 見えはじめたばかりの文か。
    pub fn young(&self, now: Instant) -> bool {
        self.first_seen.is_none_or(|t| now.saturating_duration_since(t) < TYPING_FOR)
    }

    /// 字が少しずつ出ている途中の文か（打ち終わったとまだ分からない）。
    pub fn being_typed(&self) -> bool {
        self.typing.is_some() && !self.steady()
    }

    /// 出きったとみなすのに、辺りが変わらずにいる長さ（字が少しずつ出ている文だけ）。
    pub fn typed_hold(&self) -> Option<Duration> {
        self.typing.map(|t| t.hold())
    }

    /// 字が少しずつ出ている文が、文の終わりまで来ているか。
    pub fn typed_sentence(&self) -> bool {
        self.typing.is_some_and(|t| t.ended)
    }

    /// 字が少しずつ出ている文が、もう止まったらしいか: 文の終わりまで来ているか、続けて同じに読めた。先の字が増えた文
    /// （`ahead`）は、どのみち続きを読むので、字が止まれば読む。
    fn typed_stopped(&self) -> bool {
        self.typed_sentence() || self.reads >= 2 || self.ahead
    }

    /// 訳を頼んでよいか: 出きったと分かった文。`ahead`（返事に時間のかかる、ネットの向こうのエンジン）なら、文の終わりまで
    /// 来た文も、出きったか確かめているあいだに先に頼む。
    pub fn may_ask(&self, ahead: bool) -> bool {
        self.steady() || (ahead && self.typed_sentence())
    }

    /// 出きったか確かめているあいだに届いていた訳（出きったと分かったあとだけ）。
    pub fn finished_ja(&self) -> Option<&str> {
        self.arrived.as_deref().filter(|_| self.steady())
    }
}

/// 翻訳を待っている単位。
pub struct Waiting {
    pub since: Instant,
    pub bar: Option<Mark>,
}

/// 待ち印は窓の直下に置く。寸法の比較は毎回、実際に描いた大きさを使う。
#[derive(Clone, Copy, Debug)]
pub struct Mark {
    pub key: u64,
    pub rel: Rect,
    pub container: ContainerId,
}

impl Mark {
    pub fn fits(&self, p: &Piece) -> bool {
        self.container == p.container && self.rel.w.abs_diff(p.rel.w) <= 2 && self.rel.h.abs_diff(p.rel.h) <= 2
    }

    pub fn follow(&mut self, p: &Piece) -> (i32, i32) {
        let delta = (p.rel.x - self.rel.x, p.rel.y - self.rel.y);
        self.rel.x = p.rel.x;
        self.rel.y = p.rel.y;
        delta
    }
}

/// オーバーレイに出している訳 1 つ（描く単位）。
pub struct Placement {
    /// An in-place edit awaiting an independent reading of the new pixels.
    pub edit: Option<PendingEdit>,
    /// オーバーレイでの番号
    pub id: u64,
    /// 描いた欠片（読み直して同じ物と分かったら、その欠片の番号に付け替える）
    pub piece: PieceId,
    /// 置いた入れ物（オーバーレイでは、その入れ物の visual の子。見えている範囲で切れる）
    pub container: ContainerId,
    pub role: &'static str,
    pub text: String,
    /// 元の文字の箱（窓の枠からの相対位置）
    pub rel: Rect,
    pub misses: u8,
    /// 続けて「読めなかったが、K2 がまだ字の行を見ていて、同じ所に別の文も読めなかった」回数（杭の段 2: 読み落としに
    /// 数えずに残した回数。`UNREAD_KEEP` まで）
    pub unread: u8,
    /// 描き直すときの材料
    pub block: UiaBlock,
    /// DPI scale used for this raster (not the reader's latest observation).
    pub raster_scale: f32,
    pub ja: String,
    /// 取り込んだ範囲（窓の枠からの相対位置）と、そのときの画素
    pub region: Rect,
    /// 実際に描いた和文の不透明部分（窓の枠からの相対位置）。配置探索では、透明な取り込み余白ではなくこれを避ける。
    pub footprint: Rect,
    pub sample: Vec<u8>,
    pub stakes: Option<crate::stake_keep::PaintedStakes>,
    pub ground_history: crate::look::temporal::History,
    /// 元の字の画素（`region` の大きさ、1 = 字）。字が変わったかはここだけで、地が変わったかはそれ以外で比べる。
    /// 空なら（吹き出し・字の画素が少なすぎる）文字の箱の中の全部の画素で比べる
    pub ink: Vec<u8>,
    /// Original ink colours from the last full paint; a ground refresh must not reset them.
    pub ink_light: InkLight,
    /// 地を作り直すのに要る物（形・元の字のマスク。§17.2。吹き出しには無い）
    pub recipe: Option<crate::look::ground::Recipe>,
    /// すぐの地にした訳を、じっくりの地にする時刻（すぐの地のあいだだけ）
    pub careful_at: Option<Instant>,
    /// 最後に描いた（地を作り直した）時刻。地だけが変わったときの作り直しの間をあける
    pub drawn_at: Instant,
    /// この時刻まで、背景が変わっていないか確かめる
    pub verify_until: Option<Instant>,
    /// 吹き出しで見せているもの（背景の確かめ直しはしない）
    pub note: bool,
    /// 下の画素が変わったので隠している（読み直して確かめたら戻すか描き直す）
    pub paused: bool,
    /// 動きの段が隠した時刻。少しの間は、次の絵でも動いた先を探し直す（描き直しの途中の絵が届いて、動いた文が
    /// 見えなかっただけのことがある）
    pub paused_at: Option<Instant>,
    /// 最後に読み直したとき、この文が読めた（同じ場所・同じ文）
    pub seen: bool,
    /// 読んでから描くまでのあいだ、辺りが止まっていたと言えないまま出した訳（動き続ける地の上など）の、出した時刻。
    /// 描いたときの画素が、もう次の文のことがある。このあと取り込んだ絵からも同じ文が読めたら None（`read_again`）
    pub unproven: Option<Instant>,
    /// 最後に動かした時刻（動きの段・読み直しで別の場所に見つけた）。動いている間は OCR の読み落としを数えない
    pub moved_at: Option<Instant>,
    pub last_step: (i32, i32),
    /// Earliest capture in the current changed-ink / zero-displacement episode.
    pub zero_digit_frame: Option<u64>,
    /// 字が少しだけ変わって見えたが、隠さずに待っている（読み直しで同じ文と分かれば、その場で描き直す）
    pub held_at: Option<Instant>,
    /// 動いている訳で、近くに見つけたずれが杭の段 2 の確かめ（`same_after_shift`）だけ通らなかったので、隠さずに
    /// 次の絵を待ち始めた時（揺れる項目の端数の位置で、1〜4 フレーム通らないことがある）。ずらせた・字が同じに見えたら
    /// 外す。待ち始めから `GRACE_FOR` を過ぎてもまだ通らなければ、前どおり隠す
    pub shift_grace: Option<Instant>,
    /// 手前の物に字の一部が隠れているので、訳のその所を切り抜いている（窓の枠からの相対。pipeline/occlusion.rs）
    pub cut: Option<Rect>,
    /// 前の回に、手前の物に隠れていると見た所（先まで広げる前。物の動きを測る）
    pub cut_seen: Option<Rect>,
    /// 手前の物に隠れた形を最後に見た時刻（一部でも全部でも）。隠れている間は、読めなくても消さない（`COVER_KEEP` まで）
    pub occluded_at: Option<Instant>,
    /// 手前の物に字が全部隠れたので隠している（物がどいて同じ字が見えたら、読み直さずに戻す）
    pub covered: bool,
    /// 文字の箱の一部か全部が、見えている範囲の端の外にある（端から出ていく・出た）ので、自分の画素ではなく入れ物の
    /// ずれで運んでいる（その始まりの時刻。pipeline/edge.rs）。見えている所はオーバーレイが入れ物の外枠で切り、
    /// 全部出たら隠し、戻ってきたら出す。手前の物に隠れた（`cut`・`covered`）とは別の理由
    pub edge: Option<Instant>,
    /// 描いたときと形が違って見えた読み（1 回だけでは組み直さない。次の読みも同じ形なら組み直す: `confirm_retypeset`）
    pub resize_seen: Option<UiaBlock>,
    /// 描いた地（BGRA、premultiplied、`region` の大きさ）。地を作り直したら差し替える（開発用の書き出し:
    /// `kasane probe --ground` の erased.png）
    pub ground: Vec<u8>,
    /// これまでに動かした量の合計（`move_by`）。描き手が描き直している間に動いた分を、描き上がった絵に足す
    pub shift: (i32, i32),
}

pub struct PendingEdit {
    pub frame: u64,
    pub since: Instant,
    pub area: Rect,
    pub pixels: Vec<u8>,
    pub chroma: bool,
    pub verified: bool,
    pub retried: bool,
}

impl Placement {
    pub fn needs_retypeset(&self, next: &UiaBlock, scale: f32) -> bool {
        !self.note && ((self.raster_scale - scale).abs() > 0.001 || self.block.raster_changed(next))
    }

    /// 組み直すと決めてよいか（`needs_retypeset` のとき）。書体・色・行の数・DPI が変わった、UIA で読んだ字の形が
    /// 変わったなら、すぐ。OCR で読んだ字の箱が変わって見えただけなら、続けて 2 回、同じ形に見えたときだけ
    /// （OCR の箱は読むたびに数 px ゆれる。1 回の読みで組み直すと、同じ文の字の大きさが跳ねていた: 記録では、同じ文の
    /// 大きさの見立てが 1.5 倍以上ぶれた文が 3 割。docs/review-speed-quality-model-2026-11-12.md §3）。
    pub fn confirm_retypeset(&mut self, next: &UiaBlock, scale: f32) -> bool {
        let hard = (self.raster_scale - scale).abs() > 0.001 || self.block.raster_kind_changed(next) || !next.ocr;
        if hard || self.resize_seen.as_ref().is_some_and(|seen| !seen.raster_changed(next)) {
            self.resize_seen = None;
            return true;
        }
        self.resize_seen = Some(next.clone());
        false
    }

    /// `read_at` に取り込んだ絵から、出しているのと同じ文が同じ所に読めた。
    pub fn read_again(&mut self, read_at: Option<Instant>) {
        if self.unproven.zip(read_at).is_some_and(|(shown, read)| read >= shown) {
            self.unproven = None;
        }
    }

    /// 表示・監視・次の配置判定で使う位置を、同じ移動量で更新する。
    pub fn move_by(&mut self, dx: i32, dy: i32) {
        if (dx, dy) != (0, 0) {
            self.ground_history = Default::default();
        }
        self.region.x += dx;
        self.region.y += dy;
        self.footprint.x += dx;
        self.footprint.y += dy;
        self.rel.x += dx;
        self.rel.y += dy;
        self.block.move_lines(dx, dy);
        self.moved_at = Some(Instant::now());
        self.last_step = (dx, dy);
        self.shift_grace = None;
        self.zero_digit_frame = None;
        self.edit = None;
        self.shift = (self.shift.0 + dx, self.shift.1 + dy);
    }
}

#[derive(Default)]
pub struct InkLight(Vec<(usize, i16)>);

impl InkLight {
    fn value(p: &[u8]) -> i16 {
        ((29 * i32::from(p[0]) + 150 * i32::from(p[1]) + 77 * i32::from(p[2])) / 256) as i16
    }

    pub fn read(mask: &[u8], bgra: &[u8]) -> Self {
        let count = mask.iter().filter(|&&m| m != 0).count();
        if count < 8 || mask.len() != bgra.len() / 4 {
            return Self::default();
        }
        Self(
            mask.iter()
                .enumerate()
                .filter(|(_, m)| **m != 0)
                .step_by(count.div_ceil(48))
                .map(|(i, _)| (i, Self::value(&bgra[4 * i..4 * i + 3])))
                .collect(),
        )
    }

    pub fn changed(&self, region: Rect, pixels: &[u8], part: Rect) -> bool {
        if self.0.is_empty() || region.w <= 0 || part.w <= 0 {
            return false;
        }
        let mut brighter = 0;
        let mut darker = 0;
        for &(i, previous) in &self.0 {
            let x = region.x + (i % region.w as usize) as i32 - part.x;
            let y = region.y + (i / region.w as usize) as i32 - part.y;
            if !(0..part.w).contains(&x) || !(0..part.h).contains(&y) {
                continue;
            }
            let at = 4 * (y as usize * part.w as usize + x as usize);
            let delta = Self::value(&pixels[at..at + 3]) - previous;
            brighter += usize::from(delta >= 40);
            darker += usize::from(delta <= -40);
        }
        brighter.max(darker) * 4 >= self.0.len() * 3
    }
}

/// 前の OCR で読めた文 1 つ。
struct Past {
    /// 何回目の OCR か
    read: u64,
    /// 読んだ絵の時刻
    at: Instant,
    rel: Rect,
    /// 行の箱の幅の合計
    width: i32,
    text: String,
    len: usize,
    /// 続けて読めた回数と、そのはじめの絵の時刻
    reads: u32,
    first: Instant,
    typing: Option<Typing>,
}

impl Past {
    /// `at` の絵の `rel` に読めた文 `text`（`len` 字）が、この文の伸びた物か（字が少しずつ出ている）: この文で始まり、
    /// この文の箱を含む。OCR の読み違いは `similar` で許す（3 字までの切れ端は、どれとも似るので同じ字だけ）。末尾の記号
    /// だけが増えたのは読みの揺れのことが多いので、すでに伸びている文でだけ数える。読み落としていた字が読めただけなら、
    /// 行の箱は伸びない（打ち出された字は、細くても行の高さの 0.2 倍ほど伸ばす）。
    fn typed_on(
        &self,
        at: Instant,
        rel: Rect,
        lines: &[Rect],
        text: &str,
        similar: &impl Fn(&str, &str) -> bool,
    ) -> Option<Typing> {
        let area = |r: Rect| i64::from(r.w.max(0)) * i64::from(r.h.max(0));
        let letters = |t: &str| t.chars().filter(|c| c.is_alphanumeric()).count();
        let len = text.chars().count();
        let wider = (width(lines) - self.width) * 10 >= len.saturating_sub(self.len) as i32 * lines.last().map_or(0, |l| l.h);
        let grew = len > self.len && (self.typing.is_some() || (wider && letters(text) > letters(&self.text)));
        if !grew || area(clip(self.rel, rel)) * 10 < area(self.rel) * 7 {
            return None;
        }
        let head: String = text.chars().take(self.len).collect();
        if !(if self.len < 4 { head.eq_ignore_ascii_case(&self.text) } else { similar(&self.text, &head) }) {
            return None;
        }
        let from = self.typing.map_or((self.at, self.len), |t| t.from);
        // 読みが縮んで戻ると、伸びはじめと同じ長さになることがある
        let pace = at.saturating_duration_since(from.0) / len.saturating_sub(from.1).max(1) as u32;
        let ended = crate::screen_reader::ends_sentence(text);
        (pace <= TYPING_PACE_MAX).then_some(Typing { from, since: (at, len), ended })
    }
}

/// 行の箱の幅の合計（次の行へ続いても増える）。
fn width(lines: &[Rect]) -> i32 {
    lines.iter().map(|l| l.w).sum()
}

pub struct Map {
    /// 入れ物（先頭が窓そのもの）
    pub containers: Vec<Container>,
    /// この回に読めた欠片
    pub pieces: Vec<Piece>,
    /// 読めていて、まだ出していない欠片（訳が届いたら描く）
    pub fresh: Vec<(PieceId, UiaBlock)>,
    /// 欠片ごとの訳す単位の状態
    pub units: HashMap<PieceId, Unit>,
    /// オーバーレイに出している訳
    pub placements: Vec<Placement>,
    /// OCR で読んだブロック（窓の枠からの相対位置で覚える。窓が動いても読み直さない）
    pub ocr: Vec<UiaBlock>,
    /// OCR で読んだ回数（読み直すたびに 1 増える。欠片の `Unit::reads` を数える）
    pub ocr_reads: u64,
    /// 欠片の `reads` を最後に数えたときの `ocr_reads`
    counted: u64,
    /// 前の 2 回の OCR で読めた文（新しい物が先）。読みのゆれ・読み落としで欠片が新しくなっても、似た文が同じ所にあれば
    /// 続きとして数える
    history: Vec<Past>,
    next: PieceId,
    next_container: ContainerId,
}

impl Map {
    pub fn new() -> Self {
        Map {
            containers: vec![Container { id: ROOT, kind: Kind::Root, clip: Rect::default(), offset: (0, 0) }],
            pieces: Vec::new(),
            fresh: Vec::new(),
            units: HashMap::new(),
            placements: Vec::new(),
            ocr: Vec::new(),
            ocr_reads: 0,
            counted: 0,
            history: Vec::new(),
            next: 0,
            next_container: ROOT,
        }
    }

    /// 読み直しのたびに呼ぶ: まだ出きったと分からない OCR の欠片のうち、`calm`（読んでから辺りが変わっていない。字が
    /// 少しずつ出ている文は、渡した長さのあいだも変わっていない）の物は、読んだとき出きっていた（止まった窓は OCR で
    /// 読み直さないので、ここで確かめる）。
    pub fn calm_ocr(&mut self, calm: impl Fn(&Piece, Duration) -> bool) {
        for p in self.pieces.iter().filter(|p| p.block.ocr) {
            let u = self.units.entry(p.id).or_default();
            if !u.calm && calm(p, u.typed_hold().unwrap_or_default()) {
                u.calm = true;
            }
        }
    }

    /// 字が少しずつ出ていた欠片 `p` が、もう一度同じに読めるのを待っているか: 出きったとまだ分からない。または、辺りが
    /// 止まっていて分かったのに、まだ訳を出していない（行の先の地が動いていると、2 回読めるまで描けない）。
    fn awaits_reading(&self, p: &Piece, u: &Unit) -> bool {
        let shown = || self.placements.iter().any(|s| s.piece == p.id);
        u.typing.is_some() && !u.repeated() && !(u.calm && shown())
    }

    /// 字が少しずつ出ていた欠片が、次に「出きった」と分かるかもしれない時刻（`now` より先の物だけ）: 辺りが止まっていれば
    /// 分かる時刻か、もう止まったらしい文なら、読み直せば分かる時刻（`typed_reread`）の早い方。`changed`: 欠片の辺りが最後に
    /// 変わった時刻（読んだあとに変わっていれば None）。`seen`: いちばん新しい絵で、画面を見終えている時刻。
    pub fn typed_due(
        &self,
        now: Instant,
        seen: Instant,
        changed: impl Fn(&Piece) -> Option<Instant>,
    ) -> Option<Instant> {
        let late = now.saturating_duration_since(seen);
        let due = |p: &Piece| {
            let u = self.units.get(&p.id).filter(|u| self.awaits_reading(p, u))?;
            let calm = changed(p).filter(|_| !u.calm);
            let read = u.span.filter(|_| u.typed_stopped()).map(|s| s.0 + late);
            let hold = u.typed_hold()?;
            [calm, read].into_iter().flatten().map(|from| from + hold).filter(|t| *t > now).min()
        };
        self.pieces.iter().filter_map(due).min()
    }

    /// 字が少しずつ出ていた欠片に、`seen` まで見えている絵をいま読み直して、同じ文なら出きったと分かる物があるか（もう
    /// 止まったらしい物だけ。どの文でも数えると、字が出ているあいだ何度も読み直す）。`still`: 読んだあとに、辺りが変わって
    /// いないか（読み直さなくても、`calm_ocr` で分かって描ける）。
    pub fn typed_reread(&self, seen: Instant, still: impl Fn(&Piece) -> bool) -> bool {
        self.pieces.iter().filter_map(|p| Some((p, self.units.get(&p.id)?))).any(|(p, u)| {
            let due = u.span.zip(u.typed_hold()).map(|(s, hold)| s.0 + hold);
            self.awaits_reading(p, u) && u.typed_stopped() && due.is_some_and(|t| t <= seen) && !still(p)
        })
    }

    /// 先に字が増えるかを見張る行（`pipeline/typed_end.rs`）: 字が少しずつ出ている途中の欠片と、はじめて読めてまだ出きったと
    /// 分からない欠片の、いちばん先の行。出きったとみなした文も、見えはじめたばかりなら、訳を出すまでは見る（語の間で
    /// 止まっただけだったと、あとから分かることがある）。
    pub fn typed_rows(&self, scale: f32, now: Instant) -> Vec<TypedRow> {
        let unit = |p: &Piece| self.units.get(&p.id).filter(|_| p.block.ocr);
        let new = |p: &Piece| unit(p).is_some_and(|u| u.typing.is_none() && !u.steady());
        let shown = |p: &Piece| self.placements.iter().any(|s| s.piece == p.id);
        let waiting = |p: &Piece| unit(p).is_some_and(|u| u.steady() && u.young(now)) && !shown(p);
        let few = |of: &dyn Fn(&Piece) -> bool| self.pieces.iter().filter(|p| of(p)).count() <= TYPED_NEW_MAX;
        let (few_new, few_waiting) = (few(&new), few(&waiting));
        let watched = |p: &&Piece| {
            unit(p).is_some_and(|u| u.being_typed()) || (few_new && new(p)) || (few_waiting && waiting(p))
        };
        let row = |p: &Piece| Some(TypedRow { piece: p.id, line: *p.block.lines.last()?, em: em_px(&p.block, scale) });
        self.pieces.iter().filter(watched).filter_map(row).collect()
    }

    /// 欠片 `id` の行の先に、まだ読めていない字が `now` に増えた。同じ文が続けて読めても出きってはいないので、ここから
    /// 数え直す。はじめて読めた欠片なら、字が少しずつ出ている文だと、ここで分かる。
    pub fn grew(&mut self, id: PieceId, now: Instant) {
        let (Some(p), Some(u)) = (self.pieces.iter().find(|p| p.id == id), self.units.get_mut(&id)) else { return };
        let Some((_, read)) = u.span else { return };
        if u.typing.is_none() {
            if now.saturating_duration_since(read) > TYPING_PACE_MAX {
                return;
            }
            let len = p.block.text.chars().count();
            let since = (now.max(read + TYPING_PACE_GUESS), len + 1);
            u.typing = Some(Typing { from: (read, len), since, ended: crate::screen_reader::ends_sentence(&p.block.text) });
        }
        (u.calm, u.span, u.ahead) = (false, Some((now, now)), true);
        for h in self.history.iter_mut().filter(|h| h.read == self.ocr_reads && h.rel == p.rel && h.text == p.block.text) {
            (h.typing, h.first) = (u.typing, now);
        }
    }

    /// 動く背景でも、直前の OCR が同じ位置で同じ全文を返していれば表示できる。
    pub fn repeated_ocr(&self, text: &str, rel: Rect) -> bool {
        self.history.iter().any(|h| h.read + 1 == self.ocr_reads && h.text == text && iou(h.rel, rel) >= 0.5)
    }

    /// OCR で読み直したあとの最初の `read` のあとに呼ぶ: OCR の欠片の、続けて読めた回数を 1 増やす。はじめて
    /// 読めた欠片は、前の 2 回に似た文（`similar`。伸びていない: 字が少しずつ出ているのではない）が同じ所に
    /// あれば、その続きとして数える。伸びた文には `Typing` を付ける。`calm` で辺りが止まっていたかも決める。`at` は読んだ
    /// 絵の時刻。読み直していなければ何もしない。
    pub fn count_reads(
        &mut self,
        at: Instant,
        similar: impl Fn(&str, &str) -> bool,
        calm: impl Fn(&Piece, Duration) -> bool,
    ) {
        if self.counted == self.ocr_reads {
            return;
        }
        let n = self.ocr_reads;
        self.counted = n;
        self.history.retain(|h| h.read + 2 >= n);
        let mut now = Vec::new();
        // 前の読みより 1 字長いのは、OCR の揺れとして続きに数える。低遅延では数えない: 読む間が 0.1 秒ほどと短く、
        // 1 字ずつ打ち出される行は、読むたびに 1 字ずつ伸びる（伸びている途中を「2 回同じに読めた」と取り違えた）
        let grow = usize::from(!crate::lag::low_latency());
        for p in self.pieces.iter().filter(|p| p.block.ocr) {
            let u = self.units.entry(p.id).or_default();
            let (text, len) = (&p.block.text, p.block.text.chars().count());
            let mut first = u.span.map_or(at, |s| s.0);
            u.reads += 1;
            if u.reads == 1 {
                u.at_once = len >= TYPED_AT_ONCE;
                let known = |h: &Past, grow: usize| iou(h.rel, p.rel) >= 0.5 && len <= h.len + grow && similar(&h.text, text);
                // 前の 2 回のどちらかでここまで読めていた文は、いま伸びたのではない（途中の語を 1 回だけ落とした）
                let whole = self.history.iter().any(|h| known(h, 0));
                for h in &self.history {
                    u.typing = if whole { None } else { h.typed_on(at, p.rel, &p.block.lines, text, &similar) };
                    if u.typing.is_some() {
                        break;
                    }
                    if known(h, grow) {
                        (u.reads, u.typing, first) = (h.reads + 1, h.typing, h.first);
                        break;
                    }
                }
                u.calm = calm(p, u.typed_hold().unwrap_or_default());
            }
            u.span = Some((first, at));
            let (width, text) = (width(&p.block.lines), text.clone());
            now.push(Past { read: n, at, rel: p.rel, width, text, len, reads: u.reads, first, typing: u.typing });
        }
        now.append(&mut self.history);
        self.history = now;
    }

    pub fn read(&mut self, blocks: Vec<UiaBlock>, frame: Rect, scale: f32) -> (Vec<u64>, Vec<ContainerChange>) {
        self.containers[0].clip = Rect { x: 0, y: 0, w: frame.w, h: frame.h };
        let mut changes = Vec::new();
        // Reserve every exact clip in this scan before matching last scan's resized views.
        let mut clips = Vec::new();
        for c in blocks.iter().filter_map(|b| b.clip).map(|c| relative(c, frame)) {
            if !clips.contains(&c) { clips.push(c); }
        }
        let boxes: Vec<ContainerId> = blocks.iter()
            .map(|b| self.container_for(b.clip.map(|c| relative(c, frame)), &clips, &mut changes)).collect();
        let prev = std::mem::take(&mut self.pieces);
        let rels: Vec<Rect> = blocks.iter().map(|b| relative(b.bounds(), frame)).collect();
        let tols: Vec<i32> = blocks.iter().map(|b| ((0.25 * em_px(b, scale)) as i32).max(3)).collect();
        let same = |p: &Piece, b: &UiaBlock| p.block.role == b.role && p.block.text == b.text;
        let mut taken = vec![false; prev.len()];
        let mut found: Vec<Option<usize>> = vec![None; blocks.len()];
        // ほぼ同じ場所を先に全部つなぐ（動いた物が、その場に残った別の同じ文の番号を取らないように）
        for (i, b) in blocks.iter().enumerate() {
            if let Some(j) =
                (0..prev.len()).find(|&j| !taken[j] && same(&prev[j], b) && near(prev[j].rel, rels[i], tols[i]))
            {
                taken[j] = true;
                found[i] = Some(j);
            }
        }
        for (i, b) in blocks.iter().enumerate() {
            if found[i].is_some() {
                continue;
            }
            let dist = |r: Rect| (r.x - rels[i].x).abs() + (r.y - rels[i].y).abs();
            if let Some(j) = (0..prev.len())
                .filter(|&j| !taken[j] && same(&prev[j], b) && same_size(prev[j].rel, rels[i], tols[i]))
                .min_by_key(|&j| dist(prev[j].rel))
            {
                taken[j] = true;
                found[i] = Some(j);
            }
        }
        let mut bars = Vec::new();
        let mut pieces = Vec::with_capacity(blocks.len());
        for (((block, rel), j), container) in blocks.into_iter().zip(rels).zip(found).zip(boxes) {
            let age = j.map_or(1, |j| prev[j].age + 1);
            let id = match j {
                Some(j) => prev[j].id,
                None => {
                    self.next += 1;
                    self.next
                }
            };
            pieces.push(Piece { id, container, block, rel, age });
        }
        let alive: HashSet<PieceId> = pieces.iter().map(|p| p.id).collect();
        self.units.retain(|id, u| {
            if !alive.contains(id) {
                bars.extend(u.waiting.as_ref().and_then(|w| w.bar).map(|m| m.key));
            }
            alive.contains(id)
        });
        self.pieces = pieces;
        // 欠片も置いた訳も無くなった入れ物を片付ける（OCR の位置が古くて読み直しを待っている間も、訳があれば残す）
        let used: HashSet<ContainerId> =
            self.pieces.iter().map(|p| p.container).chain(self.placements.iter().map(|p| p.container)).collect();
        self.containers.retain(|c| {
            let keep = c.id == ROOT || used.contains(&c.id);
            if !keep {
                changes.push(ContainerChange::Remove(c.id));
            }
            keep
        });
        (bars, changes)
    }

    /// 見えている範囲 `clip_rel`（窓の枠からの相対）の入れ物。同じ範囲（大きさが変わったものは、重なりの多いもの）が
    /// あればそれ、無ければ作る。範囲が無ければ窓そのもの。
    fn container_for(&mut self, clip_rel: Option<Rect>, current: &[Rect], changes: &mut Vec<ContainerChange>) -> ContainerId {
        let Some(c) = clip_rel.filter(|c| c.w > 0 && c.h > 0) else { return ROOT };
        let overlap = |a: Rect, b: Rect| {
            let i = clip(a, b);
            (i.w * i.h) as f32 / ((a.w * a.h).min(b.w * b.h).max(1)) as f32
        };
        if let Some(k) = self.containers.iter().position(|k| k.kind == Kind::View && k.clip == c) {
            return self.containers[k].id;
        }
        if let Some(k) = self.containers.iter().position(|k| k.kind == Kind::View && !current.contains(&k.clip) && overlap(k.clip, c) > 0.8) {
            // 窓の大きさが変わった・表示域が少し動いた: 同じ入れ物の外枠を直す
            self.containers[k].clip = c;
            changes.push(ContainerChange::Clip(self.containers[k].id, c));
            return self.containers[k].id;
        }
        self.next_container += 1;
        let id = self.next_container;
        self.containers.push(Container { id, kind: Kind::View, clip: c, offset: (0, 0) });
        changes.push(ContainerChange::Add(id, c));
        id
    }

    #[cfg(test)]
    pub fn container(&self, id: ContainerId) -> Option<&Container> {
        self.containers.iter().find(|c| c.id == id)
    }

    pub fn container_mut(&mut self, id: ContainerId) -> Option<&mut Container> {
        self.containers.iter_mut().find(|c| c.id == id)
    }

    /// 単位の状態（無ければ作る）。
    pub fn unit(&mut self, id: PieceId) -> &mut Unit {
        self.units.entry(id).or_default()
    }

    pub fn gave_up(&self, id: PieceId) -> bool {
        self.units.get(&id).is_some_and(|u| u.gave_up)
    }

    pub fn retries(&self, id: PieceId) -> u8 {
        self.units.get(&id).map_or(0, |u| u.retries)
    }
}

pub fn same_size(a: Rect, b: Rect, tol: i32) -> bool {
    (a.w - b.w).abs() <= tol && (a.h - b.h).abs() <= tol
}

pub fn near(a: Rect, b: Rect, tol: i32) -> bool {
    same_size(a, b, tol) && (a.x - b.x).abs() <= tol && (a.y - b.y).abs() <= tol
}

#[cfg(test)]
mod tests {
    use super::*;

    fn block(text: &str, x: i32, y: i32) -> UiaBlock {
        UiaBlock {
            role: "label",
            text: text.into(),
            lines: vec![Rect { x, y, w: 80, h: 16 }],
            font: None,
            fg: None,
            bg: None,
            ocr: false,
            clip: None,
            guard: Vec::new(),
            words: Vec::new(),
            inline_color: None,
            hints: Vec::new(),
        }
    }

    const FRAME: Rect = Rect { x: 100, y: 100, w: 800, h: 600 };

    #[test]
    fn a_piece_keeps_its_number_when_it_moves() {
        let mut m = Map::new();
        m.read(vec![block("Save", 110, 120), block("Open", 110, 150)], FRAME, 1.0);
        let (save, open) = (m.pieces[0].id, m.pieces[1].id);
        m.unit(save).gave_up = true;
        // 少しずれた（1 px）・スクロールで 40 px 上へ動いた
        m.read(vec![block("Open", 110, 110), block("Save", 111, 120)], FRAME, 1.0);
        assert_eq!(m.pieces[0].id, open);
        assert_eq!(m.pieces[1].id, save);
        assert!(m.gave_up(save), "動いても諦めた印は残る");
        // 消えたら単位も片付く。また出てきたら新しい番号
        m.read(vec![block("Open", 110, 110)], FRAME, 1.0);
        assert!(!m.units.contains_key(&save));
        m.read(vec![block("Open", 110, 110), block("Save", 111, 120)], FRAME, 1.0);
        assert_ne!(m.pieces[1].id, save);
    }

    #[test]
    fn the_same_text_twice_keeps_both_numbers() {
        // 同じ「Save」が 2 つ。1 つが動いても、その場に残った方の番号を取らない
        let mut m = Map::new();
        m.read(vec![block("Save", 110, 120), block("Save", 110, 300)], FRAME, 1.0);
        let (a, b) = (m.pieces[0].id, m.pieces[1].id);
        m.read(vec![block("Save", 110, 200), block("Save", 110, 300)], FRAME, 1.0);
        assert_eq!(m.pieces[0].id, a);
        assert_eq!(m.pieces[1].id, b);
    }

    #[test]
    fn review_concurrent_nested_clips_keep_separate_ids_in_both_orders() {
        let outer = UiaBlock { clip: Some(FRAME), ocr: true, ..block("Title", 120, 120) };
        let inner = UiaBlock { clip: Some(Rect { x: 120, y: 180, w: 600, h: 300 }), ..block("Page", 150, 210) };
        for pair in [[outer.clone(), inner.clone()], [inner.clone(), outer.clone()]] {
            let mut m = Map::new();
            m.read(vec![pair[1].clone()], FRAME, 1.0);
            let original = m.pieces[0].container;
            m.read(pair.to_vec(), FRAME, 1.0);
            let ids = [m.pieces[0].container, m.pieces[1].container];
            assert_ne!(ids[0], ids[1]);
            assert_eq!(ids[1], original);
            m.read(vec![pair[1].clone(), pair[0].clone()], FRAME, 1.0);
            assert_eq!([m.pieces[0].container, m.pieces[1].container], [ids[1], ids[0]]);
        }
    }

    #[test]
    fn pieces_go_into_the_container_of_their_view() {
        let page = Rect { x: 100, y: 180, w: 800, h: 500 };
        let in_page = |text: &str, y: i32| UiaBlock { clip: Some(page), ..block(text, 110, y) };
        let mut m = Map::new();
        let (_, ch) = m.read(vec![block("File", 110, 120), in_page("Hello", 300), in_page("World", 340)], FRAME, 1.0);
        let view = m.pieces[1].container;
        assert_eq!(m.pieces[0].container, ROOT);
        assert_eq!(m.pieces[2].container, view);
        assert_eq!(ch, vec![ContainerChange::Add(view, relative(page, FRAME))]);
        // 同じ表示域なら同じ入れ物（増減なし）。表示域が少し大きくなったら、外枠を直す
        let (_, ch) = m.read(vec![in_page("Hello", 280)], FRAME, 1.0);
        assert!(ch.is_empty());
        let wider = Rect { w: 820, ..page };
        let (_, ch) = m.read(vec![UiaBlock { clip: Some(wider), ..block("Hello", 110, 280) }], FRAME, 1.0);
        assert_eq!(m.pieces[0].container, view);
        assert_eq!(ch, vec![ContainerChange::Clip(view, relative(wider, FRAME))]);
        // 欠片が無くなり、置いた訳も無ければ片付ける
        let (_, ch) = m.read(vec![block("File", 110, 120)], FRAME, 1.0);
        assert_eq!(ch, vec![ContainerChange::Remove(view)]);
        assert!(m.container(view).is_none());
    }

    #[test]
    fn ocr_text_is_steady_when_read_twice_or_read_while_calm() {
        let ocr = |text: &str| UiaBlock { ocr: true, ..block(text, 110, 120) };
        let same = |a: &str, b: &str| a == b;
        // 似ていると答える物（伸びた文は、似ていても続きにしない）
        let any = |_: &str, _: &str| true;
        let mut m = Map::new();
        let start = Instant::now();
        let at = |m: &Map| start + Duration::from_millis(150 * m.ocr_reads);
        // 字が少しずつ出ている対話: 読むたびに文が伸びるので、どれも 1 回しか読めない
        for text in ["You quicken", "You quicken your pace", "You quicken your pace and try"] {
            m.ocr_reads += 1;
            m.read(vec![ocr(text)], FRAME, 1.0);
            m.count_reads(at(&m), any, |_, _| false);
            assert!(!m.units[&m.pieces[0].id].steady(), "{text}");
            assert!(!m.repeated_ocr(text, m.pieces[0].rel));
        }
        // 出きった文を 2 回読めた
        m.ocr_reads += 1;
        m.read(vec![ocr("You quicken your pace and try")], FRAME, 1.0);
        m.count_reads(at(&m), same, |_, _| false);
        assert!(m.units[&m.pieces[0].id].steady());
        let rel = m.pieces[0].rel;
        assert!(m.repeated_ocr("You quicken your pace and try", rel));
        assert!(!m.repeated_ocr("You quicken your pace and try", Rect { y: rel.y + 50, ..rel }));
        // 読み直していない回（前の OCR の結果をまた使う）は数えない
        m.read(vec![ocr("Health-20")], FRAME, 1.0);
        m.count_reads(at(&m), same, |_, _| false);
        assert!(!m.units.contains_key(&m.pieces[0].id) || m.units[&m.pieces[0].id].reads == 0);
        // 辺りが止まっているときに読めた文は、1 回で出きっている
        m.ocr_reads += 1;
        m.read(vec![ocr("Health-20")], FRAME, 1.0);
        m.count_reads(at(&m), same, |_, _| true);
        assert!(m.units[&m.pieces[0].id].steady());
        // 読みのゆれ（Settinqs / Settings）と 1 回の読み落としをはさんでも、同じ所の似た文は続きとして数える
        let misread = |a: &str, b: &str| a.replace('q', "g") == b.replace('q', "g");
        for (text, steady) in [("Settinqs", false), ("", false), ("Settings", true)] {
            m.ocr_reads += 1;
            m.read(if text.is_empty() { vec![] } else { vec![ocr(text)] }, FRAME, 1.0);
            m.count_reads(at(&m), misread, |_, _| false);
            if !text.is_empty() {
                assert_eq!(m.units[&m.pieces[0].id].steady(), steady, "{text}");
            }
        }
        // 読んでから辺りが止まっていると分かれば、あとから出きったとする
        m.ocr_reads += 1;
        m.read(vec![ocr("Inventory full")], FRAME, 1.0);
        m.count_reads(at(&m), same, |_, _| false);
        assert!(!m.units[&m.pieces[0].id].steady());
        m.calm_ocr(|_, _| true);
        assert!(m.units[&m.pieces[0].id].steady());
    }

    #[test]
    fn noise_at_the_end_of_a_reading_is_not_typing() {
        // 地が動く所の項目: 末尾の印の読みが揺れても、字は増えていない
        let same = |a: &str, b: &str| a.starts_with(b) || b.starts_with(a);
        for (first, then, steady) in
            [("Settings", "Settings.", true), ("Settings", "Settings >", false), ("Options .", "Options . .", false)]
        {
            let (mut m, start) = (Map::new(), Instant::now());
            for (i, text) in [first, then].into_iter().enumerate() {
                m.ocr_reads += 1;
                m.read(vec![UiaBlock { ocr: true, ..block(text, 110, 120) }], FRAME, 1.0);
                m.count_reads(start + Duration::from_millis(150 * i as u64), same, |_, _| false);
            }
            let u = &m.units[&m.pieces[0].id];
            assert!(u.typing.is_none(), "{then}");
            assert_eq!(u.steady(), steady, "{then}");
        }
    }

    #[test]
    fn a_letter_the_reader_missed_is_not_typing() {
        // 動く地では、終わりの字や途中の字が読めたり読めなかったりする。字が戻っても、行の箱は伸びない
        let same = |a: &str, b: &str| a.starts_with(b) || b.starts_with(a);
        for (first, then, widths, typed) in [
            ("Light the last torc", "Light the last torch", [211, 211], false),
            ("Light the last torc", "Light the last torch", [211, 213], false),
            ("Light the last torc", "Light the last torch", [198, 211], true),
            // 2 行目へ続いた（1 行目の幅は同じ）
            ("We lost the ship", "We lost the ship and", [211, 251], true),
        ] {
            let (mut m, start) = (Map::new(), Instant::now());
            for (i, (text, w)) in [first, then].into_iter().zip(widths).enumerate() {
                m.ocr_reads += 1;
                let row = |k: i32, w: i32| Rect { x: 72, y: 448 + 30 * k, w, h: 24 };
                let lines = if w > 240 { vec![row(0, 211), row(1, w - 211)] } else { vec![row(0, w)] };
                m.read(vec![UiaBlock { ocr: true, lines, ..block(text, 72, 448) }], FRAME, 1.0);
                m.count_reads(start + Duration::from_millis(70 * i as u64), same, |_, _| false);
            }
            assert_eq!(m.units[&m.pieces[0].id].typing.is_some(), typed, "{then} {widths:?}");
        }
    }

    #[test]
    fn a_line_read_whole_before_is_not_being_typed() {
        // 動く地では、行の途中の語を 1 回だけ落とすことがある。前の回に全部読めていた行は、また読めても、いま打ち出された
        // のではない
        let (mut m, start) = (Map::new(), Instant::now());
        for (i, text) in ["Talk to the blacksmith", "Talk to", "Talk to the blacksmith"].into_iter().enumerate() {
            read_line(&mut m, start + Duration::from_millis(80 * i as u64), text);
        }
        let u = &m.units[&m.pieces[0].id];
        assert!(u.typing.is_none());
        assert_eq!(u.reads, 2, "落とす前の読みの続きに数える");
        // 打ち出しの途中で読み落としても、最後に字が増えた時刻から数える
        let (mut m, start) = (Map::new(), Instant::now());
        for (i, text) in ["Talk to", "Talk to the black", "Talk to", "Talk to the black"].into_iter().enumerate() {
            read_line(&mut m, start + Duration::from_millis(80 * i as u64), text);
        }
        let typing = m.units[&m.pieces[0].id].typing.expect("打ち出しの途中");
        assert_eq!(typing.since.0, start + Duration::from_millis(80));
    }

    #[test]
    fn a_line_that_appeared_at_once_needs_only_two_readings() {
        // 低遅延では 70 ms おきに読む。打ち出しなら、前の読みのあとに出るのは数文字まで
        for (text, steady) in [("We", false), ("We found", false), ("Light the last torch", true)] {
            let (mut m, start) = (Map::new(), Instant::now());
            for ms in [0, 70] {
                read_line(&mut m, start + Duration::from_millis(ms), text);
            }
            assert_eq!(m.units[&m.pieces[0].id].steady(), steady, "{text}");
            read_line(&mut m, start + Duration::from_millis(140), text);
            assert!(m.units[&m.pieces[0].id].steady(), "{text}: 短い文も、3 回目には出す");
        }
    }

    #[test]
    fn a_typed_piece_is_checked_again_when_its_pause_is_long_enough() {
        // 1 字 60 ms: 「The door」のあと、最後に字が出てから 240 ms（4 字分）変わらなければ出きったとみなす
        let (mut m, start) = (Map::new(), Instant::now());
        let at = |ms: u64| start + Duration::from_millis(ms);
        for (ms, text) in [(0, "The"), (300, "The door")] {
            m.ocr_reads += 1;
            let lines = vec![Rect { x: 110, y: 120, w: 9 * text.len() as i32, h: 16 }];
            m.read(vec![UiaBlock { ocr: true, lines, ..block(text, 110, 120) }], FRAME, 1.0);
            m.count_reads(at(ms), |a, b| a == b, |_, _| false);
        }
        assert!(m.units[&m.pieces[0].id].being_typed());
        assert_eq!(m.typed_rows(1.0, at(320)).iter().map(|r| r.line).collect::<Vec<_>>(), m.pieces[0].block.lines);
        assert_eq!(m.typed_due(at(320), at(320), |_| Some(at(290))), Some(at(290 + 240)));
        // もう過ぎた時刻と、読んだあとに変わった所（変わった時刻が分からない）は、確かめ直さない
        assert_eq!(m.typed_due(at(540), at(540), |_| Some(at(290))), None);
        assert_eq!(m.typed_due(at(320), at(320), |_| None), None);
        m.calm_ocr(|_, hold| hold == Duration::from_millis(240));
        assert!(m.units[&m.pieces[0].id].steady());
        assert_eq!(m.typed_due(at(320), at(320), |_| Some(at(290))), None);
    }

    #[test]
    fn a_text_thought_finished_is_watched_while_its_translation_is_awaited() {
        // 1 字 50 ms の「He never told me」: 語の間で出きったとみなしたあとに続きが出て、OCR は出はじめの語を落とし、2 回目も
        // 「He never」と読む
        let (mut m, start) = (Map::new(), Instant::now());
        let at = |ms: u64| start + Duration::from_millis(ms);
        let id = read_line(&mut m, at(0), "He never");
        m.calm_ocr(|_, _| true);
        m.unit(id).first_seen = Some(at(20));
        assert!(m.units[&id].steady());
        let watched = |m: &Map, ms: u64| m.typed_rows(1.0, at(ms)).iter().map(|r| r.piece).collect::<Vec<_>>();
        assert_eq!(watched(&m, 40), vec![id], "訳を待っているあいだに、続きの字が出るかもしれない");
        m.grew(id, at(60));
        m.grew(id, at(160));
        read_line(&mut m, at(220), "He never");
        assert!(!m.units[&id].steady(), "続きの字が出てから 60 ms");
        // ずっと出ている文の先は、もう細かく見ない
        m.calm_ocr(|_, _| true);
        assert!(watched(&m, 1900) == vec![id] && watched(&m, 2100).is_empty());
        // 画面が切り替わって一度にたくさん読めた文も、いちいち見ない
        let mut m = Map::new();
        m.ocr_reads += 1;
        m.read((0..9).map(|i| UiaBlock { ocr: true, ..block(&format!("Row {i}"), 110, 120 + 30 * i) }).collect(), FRAME, 1.0);
        m.count_reads(at(0), |a, b| a == b, |_, _| true);
        assert!(watched(&m, 40).is_empty());
    }

    /// `text` を 1 字 `pace` ms で打ち出す画面を `every` ms おきに読む。途中の文が出きったとされたら、その文（はじめに読めた
    /// 切れ端は除く: まだ伸びたと分からない）。無ければ、打ち終わってから出きったと分かるまでの時間。`calm`: 地が止まって
    /// いて、画素の変わりも見られる
    fn read_typed(text: &str, pace: u64, every: u64, calm: bool) -> Result<u64, String> {
        let letters: Vec<char> = text.chars().collect();
        // 打ち出した字のうち見える物（空白が出ても、画面は変わらない）
        let seen = |ms: u64| letters[..letters.len().min((ms / pace) as usize + 1)].iter().collect::<String>().trim_end().to_string();
        let (start, done) = (Instant::now(), (letters.len() as u64 - 1) * pace);
        let at = |ms: u64| start + Duration::from_millis(ms);
        let mut m = Map::new();
        for ms in (0..done + 3000).step_by(every as usize) {
            let now = seen(ms);
            m.ocr_reads += 1;
            let lines = vec![Rect { x: 110, y: 120, w: 9 * now.chars().count() as i32, h: 16 }];
            m.read(vec![UiaBlock { ocr: true, lines, ..block(&now, 110, 120) }], FRAME, 1.0);
            // 読んでから 80 ms 見て、最後に字が増えたときから `hold` たっていれば止まっている
            let still = |_: &Piece, hold: Duration| {
                let until = ms + 80;
                let last = (0..=until).rev().find(|&t| t == 0 || seen(t) != seen(t - 1)).unwrap();
                calm && last <= ms && until - last >= hold.as_millis() as u64
            };
            m.count_reads(at(ms), |a, b| a == b, |_, _| false);
            m.calm_ocr(still);
            if m.units[&m.pieces[0].id].steady() && now != seen(0) {
                return if now == text { Ok(ms.saturating_sub(done)) } else { Err(now) };
            }
        }
        Err("出きったと分からない".into())
    }

    #[test]
    fn a_finished_sentence_waits_for_a_shorter_pause_and_is_asked_for_ahead() {
        // 1 字 60 ms。文の終わりの印で終わる文は、そこで終わりのことが多い
        for (text, hold, done) in [
            ("The door is open", 240, false),
            ("The door is open.", 150, true),
            ("\"The door is open!\"", 150, true),
            ("The door is open, but", 240, false),
        ] {
            let (mut m, start) = (Map::new(), Instant::now());
            let at = |ms: u64| start + Duration::from_millis(ms);
            let (len, head) = (text.chars().count() as u64, text.chars().take(4).collect::<String>());
            for (ms, now) in [(0, head.as_str()), ((len - 4) * 60, text)] {
                m.ocr_reads += 1;
                let lines = vec![Rect { x: 110, y: 120, w: 9 * now.chars().count() as i32, h: 16 }];
                m.read(vec![UiaBlock { ocr: true, lines, ..block(now, 110, 120) }], FRAME, 1.0);
                m.count_reads(at(ms), |a, b| a == b, |_, _| false);
            }
            let (u, read) = (&m.units[&m.pieces[0].id], (len - 4) * 60);
            assert_eq!(u.typed_hold(), Some(Duration::from_millis(hold)), "{text}");
            assert!(u.being_typed() && u.typed_sentence() == done, "{text}");
            // 読んだあとに辺りが変わった（動く地）: 文の終わりなら、読み直せば出きったと分かる時刻に読む
            let again = m.typed_due(at(read + 10), at(read + 10), |_| None);
            assert_eq!(again, done.then(|| at(read + hold)), "{text}");
            assert!(!m.typed_reread(at(read + hold - 1), |_| false), "{text}");
            assert_eq!(m.typed_reread(at(read + hold), |_| false), done, "{text}");
        }
    }

    /// `ms` の絵で `text` を読む（1 行。1 字 9 px）。読めた欠片の番号を返す
    fn read_line(m: &mut Map, at: Instant, text: &str) -> PieceId {
        m.ocr_reads += 1;
        let lines = vec![Rect { x: 110, y: 120, w: 9 * text.chars().count() as i32, h: 16 }];
        m.read(vec![UiaBlock { ocr: true, lines, ..block(text, 110, 120) }], FRAME, 1.0);
        m.count_reads(at, |a, b| a == b, |_, _| false);
        m.pieces[0].id
    }

    #[test]
    fn letters_ahead_of_the_reading_restart_the_count() {
        // 1 字 60 ms（文の終わりなら 150 ms 待つ）。「It is over.」のあとに「We」が出たのに、OCR は同じ文を返す
        let (mut m, start) = (Map::new(), Instant::now());
        let at = |ms: u64| start + Duration::from_millis(ms);
        read_line(&mut m, at(0), "It is");
        let id = read_line(&mut m, at(360), "It is over.");
        assert_eq!(m.units[&id].typed_hold(), Some(Duration::from_millis(150)));
        m.grew(id, at(430));
        m.grew(id, at(490));
        assert_eq!(read_line(&mut m, at(520), "It is over."), id);
        assert!(m.units[&id].being_typed(), "字が増えてから 30 ms");
        assert_eq!(m.typed_due(at(530), at(530), |_| None), Some(at(490 + 150)));
        assert!(!m.typed_reread(at(639), |_| false) && m.typed_reread(at(640), |_| false));
        // 先の字が止まった（字ではなく、行の終わりの飾りだった）: そこから数えて、同じ文が読めれば出きっている
        assert_eq!(read_line(&mut m, at(650), "It is over."), id);
        assert!(m.units[&id].steady());
    }

    #[test]
    fn a_text_read_twice_the_same_is_read_again_when_its_pause_is_over() {
        // 文の終わりの印が無い文。1 字 60 ms（240 ms 待つ）
        let (mut m, start) = (Map::new(), Instant::now());
        let at = |ms: u64| start + Duration::from_millis(ms);
        read_line(&mut m, at(0), "The door");
        let id = read_line(&mut m, at(480), "The door is open");
        assert_eq!(m.units[&id].typed_hold(), Some(Duration::from_millis(240)));
        assert_eq!(m.typed_due(at(490), at(490), |_| None), None, "1 回読めただけでは、まだ字が出ている途中かもしれない");
        assert!(!m.typed_reread(at(2000), |_| false));
        // 0.15 秒あとにも同じ文が読めた: 語の間かもしれないので、待つ長さがたったところで、もう一度読む
        assert_eq!(read_line(&mut m, at(630), "The door is open"), id);
        assert!(m.units[&id].being_typed());
        assert_eq!(m.typed_due(at(640), at(640), |_| None), Some(at(480 + 240)));
        assert!(!m.typed_reread(at(719), |_| false) && m.typed_reread(at(720), |_| false));
        // そのあいだに先の字が増えていたら、増えた時刻から数える
        m.grew(id, at(700));
        assert!(!m.typed_reread(at(939), |_| false) && m.typed_reread(at(940), |_| false));
        assert_eq!(read_line(&mut m, at(950), "The door is open"), id);
        assert!(m.units[&id].steady() && !m.typed_reread(at(3000), |_| false), "出きったと分かれば、もう読まない");
    }

    #[test]
    fn a_text_whose_surroundings_stand_still_is_not_read_again() {
        // 辺りが変わっていない文は、読み直さなくても、待つ長さがたてば出きったと分かる（`calm_ocr`）
        let (mut m, start) = (Map::new(), Instant::now());
        let at = |ms: u64| start + Duration::from_millis(ms);
        read_line(&mut m, at(0), "It is");
        read_line(&mut m, at(360), "It is over.");
        assert!(m.typed_reread(at(510), |_| false));
        assert!(!m.typed_reread(at(510), |_| true));
    }

    #[test]
    fn the_time_to_read_again_waits_for_a_late_picture() {
        // 文の終わりまで来た文（150 ms 待つ）。いちばん新しい絵は 25 ms 前に撮った物: 読み直せば分かるのは、510 ms より
        // あとに撮った絵が届いてから
        let (mut m, start) = (Map::new(), Instant::now());
        let at = |ms: u64| start + Duration::from_millis(ms);
        read_line(&mut m, at(0), "It is");
        read_line(&mut m, at(360), "It is over.");
        assert_eq!(m.typed_due(at(500), at(475), |_| None), Some(at(535)));
        assert_eq!(m.typed_due(at(515), at(490), |_| None), Some(at(535)), "510 ms を過ぎても、その絵はまだ届いていない");
        assert_eq!(m.typed_due(at(535), at(510), |_| None), None);
        // 辺りが変わっていない文は、いま分かる
        assert_eq!(m.typed_due(at(500), at(475), |_| Some(at(355))), Some(at(505)));
    }

    #[test]
    fn a_finished_text_that_is_not_drawn_yet_is_read_once_more() {
        // 文の辺りが止まっていて出きったと分かっても、行の先の地が動いていると描けない。もう一度同じに読めれば描ける
        let (mut m, start) = (Map::new(), Instant::now());
        let at = |ms: u64| start + Duration::from_millis(ms);
        read_line(&mut m, at(0), "It is");
        let id = read_line(&mut m, at(360), "It is over.");
        m.calm_ocr(|_, _| true);
        assert!(m.units[&id].steady() && !m.units[&id].repeated());
        assert!(!m.typed_reread(at(509), |_| false) && m.typed_reread(at(510), |_| false));
        assert!(!m.typed_reread(at(510), |_| true));
        assert_eq!(m.typed_due(at(400), at(400), |_| None), Some(at(510)));
        read_line(&mut m, at(520), "It is over.");
        assert!(!m.typed_reread(at(3000), |_| false), "続けて同じに読めた");
    }

    #[test]
    fn letters_ahead_that_stopped_are_read() {
        // 1 字 60 ms（240 ms 待つ）。文の終わりの印が無くても、読めた所の先に字が増えて、そのまま止まったなら、続きを読む
        let (mut m, start) = (Map::new(), Instant::now());
        let at = |ms: u64| start + Duration::from_millis(ms);
        read_line(&mut m, at(0), "The door");
        let id = read_line(&mut m, at(480), "The door is open");
        m.grew(id, at(530));
        m.grew(id, at(600));
        assert_eq!(m.typed_due(at(610), at(610), |_| None), Some(at(840)));
        assert!(!m.typed_reread(at(839), |_| false) && m.typed_reread(at(840), |_| false));
        // 読めた続きは、また 1 回めから数える
        let id = read_line(&mut m, at(850), "The door is open to");
        assert!(m.units[&id].being_typed() && !m.typed_reread(at(2000), |_| false));
    }

    #[test]
    fn a_first_reading_that_goes_on_growing_is_typed_text() {
        // 1 字 83 ms の「No. I」: 「No」をはじめて読んだ絵のすぐあとに「.」が出た
        let (mut m, start) = (Map::new(), Instant::now());
        let at = |ms: u64| start + Duration::from_millis(ms);
        let id = read_line(&mut m, at(0), "No");
        assert_eq!(m.typed_rows(1.0, at(0)).iter().map(|r| r.piece).collect::<Vec<_>>(), vec![id], "はじめて読めた欠片も見る");
        m.calm_ocr(|_, hold| hold.is_zero());
        assert!(m.units[&id].steady(), "先に字が増えなければ、これまで通り");
        m.grew(id, at(40));
        assert!(m.units[&id].being_typed());
        // 1 字の間はまだ分からないので、長めに待つ
        assert!(m.units[&id].typed_hold() >= Some(Duration::from_millis(250)), "{:?}", m.units[&id].typed_hold());
        let next = read_line(&mut m, at(90), "No.");
        assert!(m.units[&next].being_typed(), "印だけが増えた読みも、伸びている途中");
        // 書き換わったのが 0.3 秒よりあとなら、打ち出しではない
        let mut m = Map::new();
        let id = read_line(&mut m, at(0), "No");
        m.grew(id, at(400));
        assert!(!m.units[&id].being_typed());
    }

    #[test]
    fn a_reading_that_shrinks_and_comes_back_keeps_a_usable_pace() {
        // 動く地では、同じ文の読みが 1 字短くなって戻ることがある。伸びはじめと同じ長さに戻っても、1 字の間を出せる
        let (mut m, start) = (Map::new(), Instant::now());
        let at = |ms: u64| start + Duration::from_millis(ms);
        let id = read_line(&mut m, at(0), "Keep");
        m.grew(id, at(60));
        let same = |a: &str, b: &str| a.starts_with(b) || b.starts_with(a);
        for (ms, text) in [(100, "Kee"), (200, "Keep"), (260, "Keep q")] {
            m.ocr_reads += 1;
            let lines = vec![Rect { x: 110, y: 120, w: 36, h: 16 }];
            m.read(vec![UiaBlock { ocr: true, lines, ..block(text, 110, 120) }], FRAME, 1.0);
            m.count_reads(at(ms), same, |_, _| false);
            let hold = m.units[&m.pieces[0].id].typed_hold();
            assert!(hold.is_some_and(|h| h >= TYPING_HOLD_MIN && h <= TYPING_HOLD_MAX), "{text}: {hold:?}");
        }
    }

    #[test]
    fn a_typed_sentence_is_asked_for_ahead_but_shown_only_when_finished() {
        let (mut m, start) = (Map::new(), Instant::now());
        let at = |ms: u64| start + Duration::from_millis(ms);
        read_line(&mut m, at(0), "It is");
        let id = read_line(&mut m, at(300), "It is over");
        assert!(!m.units[&id].may_ask(true), "文の途中");
        let id = read_line(&mut m, at(360), "It is over.");
        let u = m.unit(id);
        assert!(u.may_ask(true) && !u.may_ask(false), "文の終わりまで来た: 返事に時間のかかるエンジンにだけ先に頼む");
        u.arrived = Some("終わった。".into());
        assert_eq!(u.finished_ja(), None, "まだ出きったと分からない");
        m.calm_ocr(|_, hold| hold == Duration::from_millis(150));
        assert_eq!(m.units[&id].finished_ja(), Some("終わった。"));
        assert!(m.units[&id].may_ask(false));
    }

    #[test]
    fn only_a_few_new_pieces_are_watched_for_growth() {
        // 一度にたくさん読めたのは、画面が切り替わったとき
        for (n, watched) in [(1, 1), (4, 4), (5, 0), (40, 0)] {
            let mut m = Map::new();
            m.ocr_reads += 1;
            let blocks = (0..n).map(|i| UiaBlock { ocr: true, ..block(&format!("Row {i}"), 110, 120 + 30 * i) }).collect();
            m.read(blocks, FRAME, 1.0);
            m.count_reads(Instant::now(), |a, b| a == b, |_, _| false);
            assert_eq!(m.typed_rows(1.0, Instant::now()).len(), watched, "{n}");
        }
    }

    #[test]
    fn a_word_the_reader_drops_keeps_the_text_unfinished() {
        // OCR は、文の切れ目のあとに出はじめた語を 4 字ほど落とす。画素では字が増えているのが見えている
        let text = "It is over. We lost the ship";
        for (pace, every) in [(33, 30), (50, 60), (67, 60), (67, 100), (83, 90), (83, 40)] {
            let (mut m, start) = (Map::new(), Instant::now());
            let at = |ms: u64| start + Duration::from_millis(ms);
            for ms in (0..27 * pace).step_by(every as usize) {
                let shown = (ms / pace) as usize + 1;
                let read = if (12..=16).contains(&shown) { "It is over." } else { text[..shown].trim_end() };
                let id = read_line(&mut m, at(ms), read);
                let new = (shown as u64 * pace..=ms + every).step_by(pace as usize);
                for t in new.filter(|t| text.as_bytes().get((t / pace) as usize).is_some_and(|c| *c != b' ')) {
                    m.grew(id, at(t));
                }
                assert!(shown < 6 || !m.units[&id].steady(), "{pace} ms の字を {every} ms おき: {ms} ms で「{read}」");
            }
        }
    }

    #[test]
    fn typed_text_is_steady_only_after_a_pause_longer_than_its_word_gaps() {
        for (text, pauses) in [("The door is locked from the inside", 6), ("Keep quiet. They can hear us, too.", 4)] {
            typed_at_several_paces(text, pauses);
        }
    }

    /// `pauses`: 打ち終わってから出きったと分かるまでの上限（1 字の間の何倍か。読み 2 回ぶんと、下限の 120 ms を足す）
    fn typed_at_several_paces(text: &str, pauses: u64) {
        // 1 字の間（ms）と読む間（ms）。60 ms の字は語の間で 120 ms 止まって見える: 50 ms おきなら同じ文を 2 回読み、
        // 止まった地なら 80 ms 変わらない
        for (pace, every) in [(25, 30), (33, 30), (33, 150), (60, 50), (60, 100), (60, 170), (90, 60), (90, 150)] {
            for calm in [false, true] {
                let wait = read_typed(text, pace, every, calm).unwrap_or_else(|cut| panic!("{pace} ms の字を {every} ms おき（{calm}）: 「{cut}」"));
                assert!(wait <= (pauses * pace).max(120) + 2 * every, "{pace} ms の字を {every} ms おき（{calm}）: {wait} ms");
            }
        }
    }

    #[test]
    fn only_lost_pieces_return_marks_and_resize_is_measured_from_the_art() {
        let mut m = Map::new();
        m.read(vec![block("Save", 110, 120), block("Open", 110, 150)], FRAME, 1.0);
        let (save, open) = (m.pieces[0].id, m.pieces[1].id);
        for (id, key) in [(save, 7), (open, 8)] {
            let p = m.pieces.iter().find(|p| p.id == id).unwrap();
            let bar = Some(Mark { key, rel: p.rel, container: p.container });
            m.unit(id).waiting = Some(Waiting { since: Instant::now(), bar });
        }
        let (bars, _) = m.read(vec![block("Save", 110, 220)], FRAME, 1.0);
        assert_eq!(bars, vec![8]);
        let mut mark = m.units[&save].waiting.as_ref().unwrap().bar.unwrap();
        let p = &mut m.pieces[0];
        p.rel.w += 2;
        assert!(mark.fits(p));
        assert_eq!(mark.follow(p), (0, 100));
        assert_eq!(mark.follow(p), (0, 0));
        p.rel.w += 1;
        assert!(!mark.fits(p));
        p.rel.w -= 3;
        p.container += 1;
        assert!(!mark.fits(p));
    }
}
