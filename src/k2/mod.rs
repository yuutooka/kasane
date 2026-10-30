//! 自作の文字の検出器 K2（M8）。幹は NPU で動かし（npu.rs）、生の出力を Rust で復号する（decode.rs）。
//! 取り決めは docs/model-io-contract.md、モデルの作りは docs/model-design.md。
//!
//! 窓の絵は原寸の 640x352 のタイルに切る（重ね 64 px。右端・下端は窓の端に合わせた最後のタイルを足す。
//! docs/handoff/model/decode/tiles.py と同じ切り方）。タイルごとに復号し、継ぎ目の行を `stitch` でつなぐ。

pub mod decode;
pub mod npu;

use std::path::PathBuf;
use std::time::Instant;

use decode::{Line, Meta, Placement, Planes};
use npu::{Npu, INPUT_H, INPUT_W};

/// 行として使う点数の下限（K2 v2。coordination 2026-10-29 の答え）。
pub const MIN_SCORE: f32 = 0.6;
/// タイルの重ね
const OVERLAP: usize = 64;
/// 幹のファイルの名前（`%USERPROFILE%\.kasane\k2\` の中。`KASANE_K2_MODEL` で替えられる）
const MODEL: &str = "k2_v2_int8.onnx";

/// 原寸のタイルの左上の並び（1 つの向き）。窓がタイルより小さければ 0 だけ。
fn starts(n: usize, size: usize) -> Vec<usize> {
    if n <= size {
        return vec![0];
    }
    let mut v: Vec<usize> = (0..n - size).step_by(size - OVERLAP).collect();
    v.push(n - size);
    v
}

pub fn model_path() -> PathBuf {
    std::env::var_os("KASANE_K2_MODEL").map(PathBuf::from).unwrap_or_else(|| crate::panel::dir().join("k2").join(MODEL))
}

/// 1 回の検出の時間の内訳（ms）。
#[derive(Clone, Copy, Debug, Default)]
pub struct Timing {
    pub tiles: usize,
    pub npu_ms: f32,
    pub decode_ms: f32,
}

pub struct Detector {
    npu: Npu,
    /// 1 タイルの入力（[3, 352, 640]）
    input: Vec<f32>,
}

impl Detector {
    pub fn open() -> Result<Self, String> {
        Ok(Self { npu: Npu::open(&model_path())?, input: vec![0.0; 3 * INPUT_H * INPUT_W] })
    }

    pub fn about(&self) -> &str {
        &self.npu.about
    }

    /// 窓の絵（BGRA、幅 `w`・高さ `h`）から行を見つける。座標は窓の px。点数で落とすのは使う側（`MIN_SCORE`）。
    pub fn detect(&mut self, bgra: &[u8], w: usize, h: usize) -> Result<(Vec<Line>, Timing), String> {
        let mut timing = Timing::default();
        let mut lines: Vec<Line> = Vec::new();
        for ty in starts(h, INPUT_H) {
            for tx in starts(w, INPUT_W) {
                self.fill(bgra, w, h, tx, ty);
                let t = Instant::now();
                let text = self.npu.run(&mut self.input, &["text"])?.remove(0);
                timing.npu_ms += t.elapsed().as_secs_f32() * 1000.0;
                let t = Instant::now();
                let meta =
                    Meta { input: (INPUT_W, INPUT_H), placement: Placement::Native { x: tx as f32, y: ty as f32 } };
                let found = decode::decode_lines(&Planes::new(text.c, text.h, text.w, &text.data), &meta);
                lines = if lines.is_empty() { found } else { decode::stitch(lines, &found) };
                timing.decode_ms += t.elapsed().as_secs_f32() * 1000.0;
                timing.tiles += 1;
            }
        }
        Ok((lines, timing))
    }

    /// 窓の絵の (tx, ty) から 640x352 を、RGB を 255 で割った [3, 高さ, 幅] にする。窓の外は 0。
    fn fill(&mut self, bgra: &[u8], w: usize, h: usize, tx: usize, ty: usize) {
        let plane = INPUT_H * INPUT_W;
        self.input.fill(0.0);
        for y in 0..INPUT_H.min(h - ty) {
            let row = &bgra[((ty + y) * w + tx) * 4..];
            for x in 0..INPUT_W.min(w - tx) {
                let i = y * INPUT_W + x;
                let p = &row[x * 4..x * 4 + 3];
                self.input[i] = p[2] as f32 / 255.0;
                self.input[plane + i] = p[1] as f32 / 255.0;
                self.input[2 * plane + i] = p[0] as f32 / 255.0;
            }
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn tiles_cover_the_window_with_the_last_one_at_the_edge() {
        // tiles.py と同じ: 640 ずつ重ね 64 で進み、最後は右端に合わせる
        assert_eq!(starts(1920, 640), vec![0, 576, 1152, 1280]);
        assert_eq!(starts(640, 640), vec![0]);
        assert_eq!(starts(300, 640), vec![0]);
        assert_eq!(starts(1080, 352), vec![0, 288, 576, 728]);
    }
}
