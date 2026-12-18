//! Fixed W2 inference. No resident runtime, weights, arena or worker.
//! evaluate.py writes folded convolutions in blocks of eight outputs.
use std::arch::x86_64::*;
use std::fs::File;
use std::os::windows::fs::FileExt;
use std::path::Path;

const LEN: usize = 90_158;

pub fn predict(source: &mut Option<File>, path: &Path, rgb: &[u8]) -> Option<[f32; 6]> {
    if !is_x86_feature_detected!("avx2") || !is_x86_feature_detected!("fma") || rgb.len() != 2 * 48 * 160 * 3 {
        return None;
    }
    // One immutable model path per process. Keep just the read handle.
    // A single positional read covers the header and one extra word to
    // reject an oversized file. Fail closed on a short or interrupted read.
    if source.is_none() {
        *source = Some(File::open(path).ok()?);
    }
    let mut weights = vec![0.0f32; LEN + 3];
    // Every bit pattern is valid for f32, and x86-64 is little endian.
    let bytes = unsafe { std::slice::from_raw_parts_mut(weights.as_mut_ptr().cast::<u8>(), (LEN + 3) * 4) };
    if source.as_ref()?.seek_read(bytes, 0).ok() != Some(8 + LEN * 4) || &bytes[..8] != b"KasaneW2" {
        *source = None;
        return None;
    }
    // Feature detection above. All dimensions are fixed in the executable.
    let p = unsafe { forward(rgb, &weights[2..2 + LEN]) };
    p.iter().all(|v| v.is_finite()).then_some(p)
}

// One pixel of zero padding on all sides. Compute ten adjacent positions
// with the same weights. All six output widths are multiples of ten.
#[target_feature(enable = "avx2,fma")]
fn conv<const C: usize, const N: usize, const S: usize>(
    src: &[f32],
    w: usize,
    h: usize,
    weights: &mut &[f32],
) -> Vec<f32> {
    let pitch = (w + 2) * C;
    let (ow, oh) = (w / S, h / S);
    let mut out = vec![0.; (ow + 2) * (oh + 2) * N];
    let padded = N.next_multiple_of(8);
    let (bias, rest) = weights.split_at(padded);
    let (kernel, rest) = rest.split_at(9 * C * padded);
    *weights = rest;
    for block in 0..padded / 8 {
        let start = block * 8;
        let bias: [f32; 8] = bias[start..start + 8].try_into().unwrap();
        let k = &kernel[block * 9 * C * 8..][..9 * C * 8];
        for y in 0..oh {
            for x in (0..ow).step_by(10) {
                let mut acc = [unsafe { std::mem::transmute::<[f32; 8], __m256>(bias) }; 10];
                for dy in 0..3 {
                    let i = (y * S + dy) * pitch + x * S * C;
                    let row = &src[i..][..(9 * S + 3) * C];
                    let taps = &k[dy * 3 * C * 8..][..3 * C * 8];
                    for (j, tap) in taps.as_chunks::<8>().0.iter().enumerate() {
                        let v = unsafe { std::mem::transmute::<[f32; 8], __m256>(*tap) };
                        for p in 0..10 {
                            acc[p] = _mm256_fmadd_ps(_mm256_set1_ps(row[p * C * S + j]), v, acc[p]);
                        }
                    }
                }
                for (p, a) in acc.into_iter().enumerate() {
                    let dst = ((y + 1) * (ow + 2) + x + p + 1) * N + start;
                    let v = _mm256_max_ps(_mm256_setzero_ps(), a);
                    let values = unsafe { std::mem::transmute::<__m256, [f32; 8]>(v) };
                    let n = (N - start).min(8);
                    out[dst..dst + n].copy_from_slice(&values[..n]);
                }
            }
        }
    }
    out
}

#[target_feature(enable = "avx2,fma")]
fn forward(rgb: &[u8], mut weights: &[f32]) -> [f32; 6] {
    let mut input = vec![0.; 50 * 162 * 9];
    let (a, b) = rgb.split_at(rgb.len() / 2);
    for y in 0..48 {
        for x in 0..160 {
            let i = (y * 160 + x) * 3;
            let j = ((y + 1) * 162 + x + 1) * 9;
            for c in 0..3 {
                let (u, v) = (a[i + c] as f32 / 255., b[i + c] as f32 / 255.);
                input[j + c] = u;
                input[j + 3 + c] = v;
                input[j + 6 + c] = (u - v).abs();
            }
        }
    }
    let a = conv::<9, 12, 2>(&input, 160, 48, &mut weights);
    let b = conv::<12, 24, 2>(&a, 80, 24, &mut weights);
    let a = conv::<24, 32, 2>(&b, 40, 12, &mut weights);
    let b = conv::<32, 48, 1>(&a, 20, 6, &mut weights);
    let a = conv::<48, 64, 2>(&b, 20, 6, &mut weights);
    let b = conv::<64, 64, 1>(&a, 10, 3, &mut weights);
    let mut pooled = [0f32; 128];
    for y in 1..=3 {
        for x in 1..=10 {
            for c in 0..64 {
                let value = b[(y * 12 + x) * 64 + c];
                pooled[c] += value;
                pooled[c + 64] = pooled[c + 64].max(value);
            }
        }
    }
    for mean in &mut pooled[..64] {
        *mean /= 30.;
    }
    let mut p = std::array::from_fn(|i| {
        let w = &weights[6 + i * 128..][..128];
        weights[i] + pooled.iter().zip(w).map(|(x, y)| x * y).sum::<f32>()
    });
    let m = p.iter().copied().fold(f32::NEG_INFINITY, f32::max);
    p = p.map(|v| (v - m).exp());
    let total: f32 = p.iter().sum();
    p.map(|v| v / total)
}
