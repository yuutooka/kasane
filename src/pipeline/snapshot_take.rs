//! 右ダブルクリックの記録の、読み取りのスレッドの側（snapshot.rs）: やり直しの前に、いまの窓・読み・訳の状態を
//! JSON にして、窓の取り込みの最新の絵（写さずに分け合う）と一緒に、書き出しの係へ渡す。PNG にする・書くのは
//! 書き出しの係なので、ここは絵を写さず、状態を JSON にするだけ（欠片が数百でも数 ms）。
//!
//! 座標: `*_screen` は画面の物理 px、`rel`・`region`・`footprint` などは窓の枠（`window.frame`）からの相対。
//! 保存した絵の座標は、画面の座標から `image.origin` を引いた物。
use std::time::Instant;

use serde_json::{json, Value};

use super::*;
use crate::snapshot::rect;

impl Reader {
    /// 右ダブルクリックの記録を残す（設定で切ってある・プライベート・残さないアプリなら何もしない）。
    pub(super) fn take_snapshot(&mut self) {
        let settings = crate::snapshot::Settings::load();
        let learn = crate::panel::options().learn;
        if let Some(why) = crate::snapshot::refusal(&settings, &self.app, crate::panel::private(), &learn) {
            match why {
                "private" => println!("右のダブルクリックの記録は残しません（プライベートの間）"),
                "excluded" => println!("右のダブルクリックの記録は残しません（{} は残さないアプリ）", self.app),
                _ => {}
            }
            return;
        }
        let trace_ms = trace::now_ms();
        let (image, capture) = match self.wgc.as_ref().and_then(|c| c.shared()) {
            Some(f) => (Some(crate::snapshot::Image::Shared(f)), "wgc"),
            // 窓の取り込みが使えない窓: 画面から読む（訳が写らない間だけ。`grab` と同じ決まり）
            None if self.feeder.capture_safe() => {
                let f = self.frame;
                let img = capture::grab(f).filter(|_| self.feeder.capture_safe()).map(|bgra| {
                    crate::snapshot::Image::Owned { w: f.w as u32, h: f.h as u32, bgra, origin: (f.x, f.y) }
                });
                let from = if img.is_some() { "screen" } else { "none" };
                (img, from)
            }
            None => (None, "none"),
        };
        let mut keys: Vec<(u64, u64)> =
            self.map.pieces.iter().map(|p| (p.id, trace::fingerprint(&p.block.text))).collect();
        for s in &self.map.placements {
            let fp = trace::fingerprint(&s.text);
            keys.push((s.piece, fp));
            keys.push((s.id, fp));
        }
        keys.sort_unstable();
        keys.dedup();
        let state = self.snapshot_state();
        // 入力欄の場所: 塗る場所が分かっている窓だけ残す（snapshot.rs `Fields`）
        let known = self.guard.known(self.frame, None);
        let fields = crate::snapshot::Fields {
            window: self.t.0 as isize,
            frame: self.frame,
            known: known.then(|| self.guard.rects(self.frame).into_iter().map(|(r, _)| r).collect()),
            fresh: self.guard.known(self.frame, self.changed_at),
        };
        crate::snapshot::save(
            crate::snapshot::Moment { app: self.app.clone(), trace_ms, image, capture, state, keys, fields },
            settings.cap_mb,
        );
    }

    /// 窓・読み・訳の状態（`kasane_snapshot/1` の、絵・判定の記録・版・設定のほか）。
    fn snapshot_state(&self) -> Value {
        let now = Instant::now();
        let frame = self.frame;
        let ago = |t: Option<Instant>| t.map(|t| now.saturating_duration_since(t).as_millis() as u64);
        let left = |t: Option<Instant>| t.map(|t| t.saturating_duration_since(now).as_millis() as u64);
        let shown_of = |piece: PieceId| self.map.placements.iter().find(|s| s.piece == piece).map(|s| s.id);
        let pieces: Vec<Value> = self
            .map
            .pieces
            .iter()
            .map(|p| {
                let unit = self.map.units.get(&p.id).map(|u| {
                    json!({
                        "gave_up": u.gave_up,
                        "drafted": u.drafted,
                        "retries": u.retries,
                        "waiting_ms": u.waiting.as_ref().map(|w| now.saturating_duration_since(w.since).as_millis() as u64),
                        "last_miss": u.last_miss,
                        "reads": u.reads,
                        "calm": u.calm,
                        "steady": u.steady(),
                        "first_seen_ms_ago": ago(u.first_seen),
                    })
                });
                json!({
                    "key": format!("{:016x}", p.id),
                    "container": p.container,
                    "rel": rect(p.rel),
                    "age": p.age,
                    "shown": shown_of(p.id),
                    "fresh": self.map.fresh.iter().any(|(id, _)| *id == p.id),
                    "block": block_json(&p.block, true),
                    "unit": unit,
                })
            })
            .collect();
        let placements: Vec<Value> = self
            .map
            .placements
            .iter()
            .map(|s| {
                let look = self.looks.iter().find(|l| l.piece == s.piece).map(|l| {
                    json!({"em_px": l.em, "weight": l.weight, "drawn_em_px": l.drawn.0, "drawn_weight": l.drawn.1, "em_of": l.em_of})
                });
                json!({
                    "id": s.id,
                    "piece": format!("{:016x}", s.piece),
                    "fp": format!("{:016x}", trace::fingerprint(&s.text)),
                    "state": placement_state(s),
                    "role": s.role,
                    "text": s.text,
                    "ja": s.ja,
                    "draft": self.drafts.contains(&(s.role, s.text.clone())),
                    "container": s.container,
                    "rel": rect(s.rel),
                    "region": rect(s.region),
                    "footprint": rect(s.footprint),
                    "lines": s.block.lines.len(),
                    "ocr": s.block.ocr,
                    "raster_scale": s.raster_scale,
                    "look": look,
                    "seen": s.seen,
                    "misses": s.misses,
                    "unread": s.unread,
                    "note": s.note,
                    "paused": s.paused,
                    "paused_ms_ago": ago(s.paused_at),
                    "covered": s.covered,
                    "cut": s.cut.map(rect),
                    "occluded_ms_ago": ago(s.occluded_at),
                    "edge_ms_ago": ago(s.edge),
                    "held_ms_ago": ago(s.held_at),
                    "moved_ms_ago": ago(s.moved_at),
                    "last_step": [s.last_step.0, s.last_step.1],
                    "shift": [s.shift.0, s.shift.1],
                    "drawn_ms_ago": ago(Some(s.drawn_at)),
                    "careful_in_ms": left(s.careful_at),
                    "verify_ms_left": left(s.verify_until),
                    "stakes": s.stakes.is_some(),
                    "resize_seen": s.resize_seen.is_some(),
                })
            })
            .collect();
        let ocr_blocks: Vec<Value> = self.map.ocr.iter().map(|b| block_json(b, false)).collect();
        let containers: Vec<Value> = self
            .map
            .containers
            .iter()
            .map(|c| json!({"id": c.id, "kind": format!("{:?}", c.kind), "clip": rect(c.clip), "offset": [c.offset.0, c.offset.1]}))
            .collect();
        let gone: Vec<Value> = self
            .gone_recent
            .iter()
            .map(|(text, r, at)| json!({"text": text, "rel": rect(*r), "ms_ago": ago(Some(*at))}))
            .collect();
        let count = |f: &dyn Fn(&Placement) -> bool| self.map.placements.iter().filter(|s| f(s)).count();
        let options = crate::panel::options();
        json!({
            "window": {
                "hwnd": format!("{:#x}", self.t.0 as usize),
                "process": self.process,
                "kind": self.kind,
                "class": crate::snapshot::class_name(self.t),
                "title": picker::title(self.t),
                "frame_screen": rect(frame),
                "scale": self.scale,
                "dpi": (self.scale * 96.0).round() as u32,
                "hidden": self.was_hidden,
            },
            "mode": options.mode.name(),
            "engine": self.translator.engine(),
            "source": self.source.code(),
            "subs": self.subs().into_iter().flatten().map(|s| s.code()).collect::<Vec<_>>(),
            "summary": {
                "pieces": self.map.pieces.len(),
                "fresh": self.map.fresh.len(),
                "placements": self.map.placements.len(),
                "shown": count(&|s| placement_state(s) == "shown"),
                "paused": count(&|s| s.paused),
                "covered": count(&|s| s.covered),
                "edge": count(&|s| s.edge.is_some()),
                "held": count(&|s| s.held_at.is_some()),
                "waiting": self.map.units.values().filter(|u| u.waiting.is_some()).count(),
                "gave_up": self.map.units.values().filter(|u| u.gave_up).count(),
                "inflight": self.inflight.len(),
                "drafts": self.drafts.len(),
                "tickets": self.tickets.len(),
            },
            "reader": {
                "frame_no": self.frame_no(),
                "ocr_area_screen": self.ocr_area.map(rect),
                "ocr_ms": self.ocr_ms,
                "ocr_ms_ago": ago(self.ocr_at),
                "ocr_reads": self.map.ocr_reads,
                "ocr_busy": self.ocr_job.is_some(),
                "ocr_stale": self.ocr_stale,
                "ocr_changed": self.ocr_changed,
                "k2_pending": self.k2_pending,
                "k2_text_screen": self.k2_text.as_ref().map(|v| v.iter().map(|r| rect(*r)).collect::<Vec<_>>()),
                "drift": self.drift.map(|d| [d.0, d.1]),
                "motion_epoch": self.motion_epoch,
                "paint_epoch": self.paint_epoch,
                "gen": self.gen,
                "backoff_ms_left": left(self.backoff_until),
                "changed_ms_ago": ago(self.changed_at),
                "uia_resting": self.uia_rest.is_some(),
                "read_stakes": self.read_stakes.len(),
            },
            "containers": containers,
            "pieces": pieces,
            "placements": placements,
            "ocr_blocks": ocr_blocks,
            "gone_recent": gone,
        })
    }
}

/// 出している訳の見え方（1 つに決める。詳しくは各項目）。
pub(super) fn placement_state(s: &Placement) -> &'static str {
    if s.note {
        "note"
    } else if s.covered {
        "covered"
    } else if s.paused {
        "paused"
    } else if s.edge.is_some() {
        "edge"
    } else if s.held_at.is_some() {
        "held"
    } else if s.cut.is_some() {
        "cut"
    } else {
        "shown"
    }
}

/// 読んだブロック 1 つ。`screen` なら矩形は画面の座標（欠片）、そうでなければ窓の枠からの相対（OCR の覚え）。
fn block_json(b: &UiaBlock, screen: bool) -> Value {
    let rects = |v: &[Rect]| v.iter().map(|r| rect(*r)).collect::<Vec<_>>();
    let hints: Vec<Value> = b
        .hints
        .iter()
        .map(|h| h.map_or(Value::Null, |h| json!({"bounds": rect(h.bounds), "x_height": h.x_height})))
        .collect();
    let words: Vec<Value> = b.words.iter().map(|(r, sure)| json!({"r": rect(*r), "sure": sure})).collect();
    let hex = |c: u32| format!("#{:02x}{:02x}{:02x}", c & 255, (c >> 8) & 255, (c >> 16) & 255);
    json!({
        "coords": if screen { "screen" } else { "rel" },
        "role": b.role,
        "text": b.text,
        "fp": format!("{:016x}", trace::fingerprint(&b.text)),
        "ocr": b.ocr,
        "lines": rects(&b.lines),
        "font": b.font.as_ref().map(|f| json!({"family": f.family, "pt": f.size_pt, "weight": f.weight, "italic": f.italic})),
        "fg": b.fg.map(hex),
        "bg": b.bg.map(hex),
        "clip": b.clip.map(rect),
        // OCR の行ごとに K2 が同じ所に見た行（K2 を使わなかった回は空）
        "k2_hints": hints,
        // OCR と R1 で数が合わなかった語（元の画素のまま見せる）
        "guard": rects(&b.guard),
        // OCR の語と、OCR と R1 の読みが位置で合ったか
        "words": words,
        "sure_words": b.sure_words(),
        "inline_color": b.inline_color.is_some(),
    })
}
