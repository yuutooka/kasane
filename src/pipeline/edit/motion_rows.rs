//! Count the same every-other-pixel errors as vertical_motion. Ignore alpha.
use super::delta;

#[inline]
fn scalar(a: &[u8], b: &[u8]) -> usize {
    a.chunks(8).zip(b.chunks(8)).filter(|(u, v)| delta(u, v) > 40).count()
}

#[cfg(not(target_arch = "x86_64"))]
pub(super) fn errors(a: &[u8], b: &[u8]) -> usize {
    scalar(a, b)
}

#[cfg(target_arch = "x86_64")]
#[inline]
pub(super) fn errors(a: &[u8], b: &[u8]) -> usize {
    use std::arch::x86_64::*;
    let (a, tail_a) = a.as_chunks::<16>();
    let (b, tail_b) = b.as_chunks::<16>();
    let mut total = 0;
    for (u, v) in a.iter().zip(b) {
        // SSE2 is baseline x86-64. Each input is exactly 16 bytes.
        let mask = unsafe {
            let u = std::mem::transmute::<[u8; 16], __m128i>(*u);
            let v = std::mem::transmute::<[u8; 16], __m128i>(*v);
            let diff = _mm_or_si128(_mm_subs_epu8(u, v), _mm_subs_epu8(v, u));
            let excess = _mm_subs_epu8(diff, _mm_set1_epi8(40));
            !_mm_movemask_epi8(_mm_cmpeq_epi8(excess, _mm_setzero_si128()))
        };
        total += usize::from(mask & 7 != 0) + usize::from(mask & 0x700 != 0);
    }
    total + scalar(tail_a, tail_b)
}

#[test]
fn matches_scalar_for_both_parities_and_alpha_noise() {
    let mut seed = 13u32;
    let mut byte = || {
        seed = seed.wrapping_mul(1664525).wrapping_add(1013904223);
        (seed >> 24) as u8
    };
    for w in 1..=257 {
        let a: Vec<_> = (0..4 * w).map(|_| byte()).collect();
        let b: Vec<_> = a
            .iter()
            .enumerate()
            .map(|(i, &v)| if i % 4 == 3 { byte() } else { v.saturating_add(byte() % 60) })
            .collect();
        assert_eq!(errors(&a, &b), scalar(&a, &b));
        assert_eq!(errors(&b, &a), scalar(&b, &a));
    }
}
