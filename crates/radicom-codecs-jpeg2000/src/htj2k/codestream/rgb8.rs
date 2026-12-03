//! Fused RGB8 unpacking, level shift and multiple component transform.

#[cfg(target_arch = "x86")]
use std::arch::x86::*;
#[cfg(target_arch = "x86_64")]
use std::arch::x86_64::*;

#[cfg(any(target_arch = "x86", target_arch = "x86_64"))]
use super::{ict_sample, ICT_B, ICT_CB, ICT_CR, ICT_G, ICT_R};

#[cfg(target_arch = "aarch64")]
#[path = "rgb8_neon.rs"]
mod neon;

/// Splits the interleaved pixels into the three MCT planes.
///
/// # Safety
///
/// The caller must have checked `simd_available()`: on x86 without AVX2 this
/// dispatches to the AVX2 kernel. Both backends are bit-exact against the
/// scalar formula, so the choice never changes the codestream.
pub(super) unsafe fn reversible(pixels: &[[u8; 3]]) -> ([Vec<i32>; 3], [bool; 3]) {
    #[cfg(target_arch = "aarch64")]
    {
        neon::reversible(pixels)
    }
    #[cfg(any(target_arch = "x86", target_arch = "x86_64"))]
    {
        // SAFETY: the caller checked AVX2, as documented above.
        unsafe { reversible_avx2(pixels) }
    }
}

/// [`reversible`] for the irreversible (ICT) path.
///
/// # Safety
///
/// Same contract as [`reversible`].
pub(super) unsafe fn irreversible(pixels: &[[u8; 3]]) -> ([Vec<f32>; 3], [bool; 3]) {
    #[cfg(target_arch = "aarch64")]
    {
        neon::irreversible(pixels)
    }
    #[cfg(any(target_arch = "x86", target_arch = "x86_64"))]
    {
        // SAFETY: the caller checked AVX2, as documented above.
        unsafe { irreversible_avx2(pixels) }
    }
}

#[cfg(any(target_arch = "x86", target_arch = "x86_64"))]
#[target_feature(enable = "avx2")]
fn reversible_avx2(pixels: &[[u8; 3]]) -> ([Vec<i32>; 3], [bool; 3]) {
    transform(
        pixels,
        |[r, g, b], nonzero| {
            let sum = _mm256_add_epi32(_mm256_add_epi32(r, b), _mm256_add_epi32(g, g));
            let y = _mm256_sub_epi32(_mm256_srli_epi32::<2>(sum), _mm256_set1_epi32(128));
            let values = [y, _mm256_sub_epi32(b, g), _mm256_sub_epi32(r, g)];
            record_nonzero(nonzero, values);
            // SAFETY: Each register contains eight i32 samples.
            values.map(|v| unsafe { std::mem::transmute::<__m256i, [i32; 8]>(v) })
        },
        |[r, g, b]| [((r + 2 * g + b) >> 2) - 128, b - g, r - g],
    )
}

#[cfg(any(target_arch = "x86", target_arch = "x86_64"))]
#[target_feature(enable = "avx2")]
fn irreversible_avx2(pixels: &[[u8; 3]]) -> ([Vec<f32>; 3], [bool; 3]) {
    transform(
        pixels,
        |channels, nonzero| {
            let [r, g, b] = channels.map(|value| {
                let centered = _mm256_sub_epi32(value, _mm256_set1_epi32(128));
                _mm256_mul_ps(_mm256_cvtepi32_ps(centered), _mm256_set1_ps(1.0 / 256.0))
            });
            let y = _mm256_add_ps(
                _mm256_add_ps(
                    _mm256_mul_ps(_mm256_set1_ps(ICT_R), r),
                    _mm256_mul_ps(_mm256_set1_ps(ICT_G), g),
                ),
                _mm256_mul_ps(_mm256_set1_ps(ICT_B), b),
            );
            let values = [
                y,
                _mm256_mul_ps(_mm256_set1_ps(ICT_CB), _mm256_sub_ps(b, y)),
                _mm256_mul_ps(_mm256_set1_ps(ICT_CR), _mm256_sub_ps(r, y)),
            ];
            record_nonzero(nonzero, values.map(|v| _mm256_castps_si256(v)));
            // SAFETY: Each register contains eight f32 samples.
            values.map(|v| unsafe { std::mem::transmute::<__m256, [f32; 8]>(v) })
        },
        |values| {
            let [r, g, b] = values.map(|value| (value - 128) as f32 * (1.0 / 256.0));
            ict_sample(r, g, b)
        },
    )
}

#[cfg(any(target_arch = "x86", target_arch = "x86_64"))]
#[target_feature(enable = "avx2")]
fn record_nonzero(accumulators: &mut [__m256i; 3], values: [__m256i; 3]) {
    for (acc, value) in accumulators.iter_mut().zip(values) {
        *acc = _mm256_or_si256(*acc, value);
    }
}

#[cfg(any(target_arch = "x86", target_arch = "x86_64"))]
#[target_feature(enable = "avx2")]
fn transform<T: crate::scratch::Word + PartialEq>(
    pixels: &[[u8; 3]],
    vector: impl Fn([__m256i; 3], &mut [__m256i; 3]) -> [[T; 8]; 3],
    scalar: impl Fn([i32; 3]) -> [T; 3],
) -> ([Vec<T>; 3], [bool; 3]) {
    let (groups, tail) = pixels.as_chunks::<8>();
    let mut planes: [Vec<T>; 3] =
        std::array::from_fn(|_| crate::scratch::with_capacity(pixels.len()));
    let mut nonzero = [_mm256_setzero_si256(); 3];
    let lo_shuffle = _mm_setr_epi8(0, 1, 2, -1, 3, 4, 5, -1, 6, 7, 8, -1, 9, 10, 11, -1);
    let hi_shuffle = _mm_setr_epi8(4, 5, 6, -1, 7, 8, 9, -1, 10, 11, 12, -1, 13, 14, 15, -1);
    let mask = _mm256_set1_epi32(255);
    for group in groups {
        let ptr = group.as_ptr().cast::<u8>();
        // SAFETY: Offsets 0 and 8 each have 16 readable bytes in this 24-byte group.
        let (lo, hi) = unsafe {
            (
                _mm_loadu_si128(ptr.cast()),
                _mm_loadu_si128(ptr.add(8).cast()),
            )
        };
        let lo = _mm_shuffle_epi8(lo, lo_shuffle);
        let hi = _mm_shuffle_epi8(hi, hi_shuffle);
        let rgb = _mm256_inserti128_si256::<1>(_mm256_castsi128_si256(lo), hi);
        let values = vector(
            [
                _mm256_and_si256(rgb, mask),
                _mm256_and_si256(_mm256_srli_epi32::<8>(rgb), mask),
                _mm256_srli_epi32::<16>(rgb),
            ],
            &mut nonzero,
        );
        for (plane, samples) in planes.iter_mut().zip(values) {
            plane.extend_from_slice(&samples);
        }
    }
    let mut empty = nonzero.map(|v| _mm256_testz_si256(v, v) != 0);
    for pixel in tail {
        let values = scalar(pixel.map(i32::from));
        for c in 0..3 {
            planes[c].push(values[c]);
            empty[c] &= values[c] == T::default();
        }
    }
    (planes, empty)
}

#[cfg(test)]
mod tests {
    use super::super::ict_sample;
    use super::*;

    #[test]
    fn transformed_samples_and_zero_flags_match_across_vector_boundaries() {
        if !crate::wavelet::simd_available() {
            return;
        }
        for length in [1, 7, 8, 9, 17, 33] {
            let mut tail_color = vec![[128; 3]; length];
            tail_color[length - 1] = [12, 40, 255];
            let varied = (0..length)
                .map(|i| [(i * 127) as u8, (i * 57) as u8, (i * 9) as u8])
                .collect();
            for pixels in [vec![[128; 3]; length], tail_color, varied] {
                // SAFETY: the guard above checked that a vector backend exists.
                let (integer, integer_empty) = unsafe { reversible(&pixels) };
                // SAFETY: the guard above checked that a vector backend exists.
                let (float, float_empty) = unsafe { irreversible(&pixels) };
                for (i, pixel) in pixels.iter().enumerate() {
                    let [r, g, b] = pixel.map(|v| i32::from(v) - 128);
                    assert_eq!(
                        integer.each_ref().map(|p| p[i]),
                        [(r + 2 * g + b) >> 2, b - g, r - g]
                    );
                    let expected = ict_sample(r as f32 / 256.0, g as f32 / 256.0, b as f32 / 256.0);
                    assert_eq!(
                        float.each_ref().map(|p| p[i].to_bits()),
                        expected.map(f32::to_bits)
                    );
                }
                assert_eq!(
                    integer_empty,
                    integer.each_ref().map(|p| p.iter().all(|&v| v == 0))
                );
                assert_eq!(
                    float_empty,
                    float.each_ref().map(|p| p.iter().all(|&v| v == 0.0))
                );
            }
        }
    }
}
