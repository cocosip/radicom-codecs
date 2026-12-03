//! Reversible 5/3 and irreversible 9/7 discrete wavelet transforms.
//!
//! Ported from the pure C# reference implementation, which in turn follows
//! OpenJPEG's lifting and symmetric-extension conventions.

const ALPHA: f64 = -1.586_134_342;
const BETA: f64 = -0.052_980_118;
const GAMMA: f64 = 0.882_911_075;
const DELTA: f64 = 0.443_506_852;
const K: f64 = 1.230_174_105;
const INV_K: f64 = 1.0 / K;

#[cfg(target_arch = "aarch64")]
#[path = "wavelet_neon.rs"]
mod neon;

/// True when this CPU can run the crate's hand-written vector kernels.
///
/// AArch64 always has Advanced SIMD (NEON) in its baseline, so the NEON kernels
/// need no runtime detection; x86/x86-64 still probe for AVX2.
pub(crate) fn simd_available() -> bool {
    #[cfg(any(target_arch = "x86", target_arch = "x86_64"))]
    {
        std::arch::is_x86_feature_detected!("avx2")
    }
    #[cfg(target_arch = "aarch64")]
    {
        true
    }
    #[cfg(not(any(target_arch = "x86", target_arch = "x86_64", target_arch = "aarch64")))]
    {
        false
    }
}

/// Process-wide SIMD kill switch, shared by every JPEG 2000 kernel.
///
/// `RADICOM_J2K_SIMD=0` (or the pre-NEON name `RADICOM_J2K_AVX2=0`) forces the
/// scalar paths, which is how both vector backends are A/B benchmarked and how
/// the scalar paths stay exercised on architectures with a vector backend.
pub(crate) fn jpeg2000_simd_enabled() -> bool {
    static ENABLED: std::sync::OnceLock<bool> = std::sync::OnceLock::new();
    *ENABLED.get_or_init(|| {
        let disabled = |name| std::env::var_os(name).as_deref() == Some(std::ffi::OsStr::new("0"));
        simd_available() && !disabled("RADICOM_J2K_SIMD") && !disabled("RADICOM_J2K_AVX2")
    })
}

pub(crate) fn forward_53(
    data: &mut [i32],
    width: usize,
    height: usize,
    levels: u8,
    x0: i32,
    y0: i32,
    simd: bool,
) -> Result<(), String> {
    forward_53_levels::<false>(data, width, height, levels, (x0, y0), simd)
}

pub(crate) fn forward_53_openjph(
    data: &mut [i32],
    width: usize,
    height: usize,
    levels: u8,
    simd: bool,
) -> Result<(), String> {
    forward_53_levels::<true>(data, width, height, levels, (0, 0), simd)
}

fn forward_53_levels<const FUSE_ROWS: bool>(
    data: &mut [i32],
    width: usize,
    height: usize,
    levels: u8,
    (x0, y0): (i32, i32),
    simd: bool,
) -> Result<(), String> {
    if width == 0 || height == 0 || data.len() != width * height {
        return Err("invalid reversible wavelet plane".into());
    }
    let mut current_width = width as i32;
    let mut current_height = height as i32;
    let mut current_x0 = x0;
    let mut current_y0 = y0;
    let mut columns = Vec::new();
    let mut row = Vec::new();
    for _ in 0..levels {
        if current_width <= 1 && current_height <= 1 {
            break;
        }
        forward_53_2d::<FUSE_ROWS>(
            data,
            current_width as usize,
            current_height as usize,
            width,
            (current_x0 & 1 == 0, current_y0 & 1 == 0),
            (&mut columns, &mut row),
            simd,
        );
        current_width = split_length(current_width, current_x0 & 1 == 0);
        current_height = split_length(current_height, current_y0 & 1 == 0);
        current_x0 = (current_x0 + 1) >> 1;
        current_y0 = (current_y0 + 1) >> 1;
    }
    Ok(())
}

pub(crate) fn inverse_53(
    data: &mut [i32],
    width: usize,
    height: usize,
    levels: u8,
    x0: i32,
    y0: i32,
    simd: bool,
) -> Result<(), String> {
    if width == 0 || height == 0 || data.len() != width * height {
        return Err("invalid reversible wavelet plane".into());
    }
    let levels = usize::from(levels);
    let mut widths = vec![0i32; levels + 1];
    let mut heights = vec![0i32; levels + 1];
    let mut xs = vec![0i32; levels + 1];
    let mut ys = vec![0i32; levels + 1];
    widths[0] = width as i32;
    heights[0] = height as i32;
    xs[0] = x0;
    ys[0] = y0;
    for level in 1..=levels {
        widths[level] = split_length(widths[level - 1], xs[level - 1] & 1 == 0);
        heights[level] = split_length(heights[level - 1], ys[level - 1] & 1 == 0);
        xs[level] = (xs[level - 1] + 1) >> 1;
        ys[level] = (ys[level - 1] + 1) >> 1;
    }
    let mut row = Vec::new();
    let mut columns = Vec::new();
    for level in (0..levels).rev() {
        inverse_53_2d(
            data,
            widths[level] as usize,
            heights[level] as usize,
            width,
            (xs[level] & 1 == 0, ys[level] & 1 == 0),
            (&mut columns, &mut row),
            simd,
        );
    }
    Ok(())
}

/// OpenJPEG and OpenJPH round these lifting constants and gains to the same
/// single-precision values.
pub(crate) fn forward_97_f32(
    data: &mut [f32],
    width: usize,
    height: usize,
    levels: u8,
    simd: bool,
) -> Result<(), String> {
    forward_97_levels::<false>(data, width, height, levels, simd)
}

pub(crate) fn forward_97_openjph(
    data: &mut [f32],
    width: usize,
    height: usize,
    levels: u8,
    simd: bool,
) -> Result<(), String> {
    forward_97_levels::<true>(data, width, height, levels, simd)
}

fn forward_97_levels<const STREAM_ROWS: bool>(
    data: &mut [f32],
    width: usize,
    height: usize,
    levels: u8,
    simd: bool,
) -> Result<(), String> {
    if width == 0 || height == 0 || width * height != data.len() {
        return Err("invalid irreversible wavelet plane".into());
    }
    let simd = simd && simd_available();
    let mut w = width;
    let mut h = height;
    let mut columns = Vec::new();
    let mut row = Vec::new();
    for _ in 0..levels {
        if w <= 1 && h <= 1 {
            break;
        }
        if h > 1 && STREAM_ROWS {
            if forward_97_vertical_rows(data, w, h, width, simd, &mut columns) {
                w = w.div_ceil(2);
                h = h.div_ceil(2);
                continue;
            }
        } else if h > 1 {
            for (parity, coeff) in [(1, ALPHA), (0, BETA), (1, GAMMA), (0, DELTA)] {
                lift_97_columns(data, w, h, width, parity, coeff as f32, simd);
            }
            for (y, line) in data.chunks_exact_mut(width).take(h).enumerate() {
                let scale = if y & 1 == 0 { INV_K as f32 } else { K as f32 };
                for sample in &mut line[..w] {
                    *sample *= scale;
                }
            }
            reorder_columns::<false, _>(data, w, h, width, 0, &mut columns, |_, dst, src| {
                dst.copy_from_slice(src)
            });
        }
        if w > 1 {
            row.resize(w, 0.0);
            let sn = w.div_ceil(2);
            for line in data.chunks_exact_mut(width).take(h) {
                let line = &mut line[..w];
                let (low, high) = row.split_at_mut(sn);
                let (pairs, tail) = line.as_chunks::<2>();
                for ((low, high), pair) in low.iter_mut().zip(high.iter_mut()).zip(pairs) {
                    *low = pair[0];
                    *high = pair[1];
                }
                if let [last] = tail {
                    low[sn - 1] = *last;
                }
                for (high_step, low_step) in [(ALPHA, BETA), (GAMMA, DELTA)] {
                    lift_97_high(high, low, high_step as f32, simd);
                    lift_97_low(low, high, low_step as f32, simd);
                }
                for sample in low {
                    *sample *= INV_K as f32;
                }
                for sample in high {
                    *sample *= K as f32;
                }
                line.copy_from_slice(&row);
            }
        }
        w = w.div_ceil(2);
        h = h.div_ceil(2);
    }
    Ok(())
}

#[cfg(any(target_arch = "x86", target_arch = "x86_64"))]
#[target_feature(enable = "avx2")]
unsafe fn forward_97_fused_row(src: &[f32], dst: &mut [f32], scale: f32) {
    #[cfg(target_arch = "x86")]
    use std::arch::x86::*;
    #[cfg(target_arch = "x86_64")]
    use std::arch::x86_64::*;
    let (low, high) = dst.split_at_mut(src.len().div_ceil(2));
    let step =
        |center: f32, left: f32, right: f32, factor: f64| center + (left + right) * factor as f32;
    let lift = |center, left, right, factor: f64| {
        _mm256_add_ps(
            center,
            _mm256_mul_ps(_mm256_add_ps(left, right), _mm256_set1_ps(factor as f32)),
        )
    };
    // Adjacent halves contain the last four previous and first four current samples.
    let previous = |a, b| {
        let border = _mm256_permute2f128_ps::<0x21>(a, b);
        _mm256_castsi256_ps(_mm256_alignr_epi8::<12>(
            _mm256_castps_si256(b),
            _mm256_castps_si256(border),
        ))
    };
    let raw = |i: usize| src[i] * scale;
    let first_a = step(raw(1), raw(0), raw(2), ALPHA);
    let first_b = step(raw(0), first_a, first_a, BETA);
    let mut last_a = _mm256_set1_ps(first_a);
    let mut last_b = _mm256_set1_ps(first_b);
    let mut last_c = _mm256_setzero_ps();
    let mut i = 1usize;
    // A constant border has identical lifting intermediates at each pair.
    // Check complete groups bitwise before advancing the wavelet state.
    if src.len() >= 128 && src[1..=2].iter().all(|v| v.to_bits() == src[0].to_bits()) {
        let limit = src[0].to_bits();
        let mut end = 0;
        for group in src[2..].as_chunks::<32>().0 {
            if !group.iter().all(|v| v.to_bits() == limit) {
                break;
            }
            end += 16;
        }
        if end > 16 {
            // The lookahead for the final group may be outside the prefix.
            let pairs = end - 8;
            let c = step(first_a, first_b, first_b, GAMMA);
            let d = step(first_b, c, c, DELTA);
            high[..pairs].fill(c * K as f32);
            low[..pairs].fill(d * INV_K as f32);
            last_c = _mm256_set1_ps(c);
            i += pairs;
        }
    }
    while i + 8 < low.len() {
        // The extra even sample initializes the next prediction at this group's right edge.
        // SAFETY: i+8 < low.len() leaves at least 17 source samples at 2*i.
        let p = unsafe { src.as_ptr().add(2 * i) };
        let (x, y) = unsafe { (_mm256_loadu_ps(p), _mm256_loadu_ps(p.add(8))) };
        let x = _mm256_mul_ps(x, _mm256_set1_ps(scale));
        let y = _mm256_mul_ps(y, _mm256_set1_ps(scale));
        let even = _mm256_permute4x64_pd::<0xd8>(_mm256_castps_pd(_mm256_shuffle_ps::<0x88>(x, y)));
        let odd = _mm256_permute4x64_pd::<0xd8>(_mm256_castps_pd(_mm256_shuffle_ps::<0xdd>(x, y)));
        let (even, odd) = (_mm256_castpd_ps(even), _mm256_castpd_ps(odd));
        let next = _mm256_permutevar8x32_ps(even, _mm256_setr_epi32(1, 2, 3, 4, 5, 6, 7, 0));
        let next = _mm256_blend_ps::<0x80>(next, _mm256_set1_ps(raw(2 * i + 16)));
        let a = lift(odd, even, next, ALPHA);
        let above_a = previous(last_a, a);
        let b = lift(even, above_a, a, BETA);
        let above_b = previous(last_b, b);
        let c = lift(above_a, above_b, b, GAMMA);
        let mut above_c = previous(last_c, c);
        if i == 1 {
            above_c = _mm256_blend_ps::<1>(above_c, c);
        }
        let d = lift(above_b, above_c, c, DELTA);
        // SAFETY: The Gamma and Delta vectors start at pair i-1. Both bands
        // contain all eight positions because i+8 < low.len().
        unsafe {
            _mm256_storeu_ps(
                high.as_mut_ptr().add(i - 1),
                _mm256_mul_ps(c, _mm256_set1_ps(K as f32)),
            );
            _mm256_storeu_ps(
                low.as_mut_ptr().add(i - 1),
                _mm256_mul_ps(d, _mm256_set1_ps(INV_K as f32)),
            );
        }
        last_a = a;
        last_b = b;
        last_c = c;
        i += 8;
    }
    let last = |v| f32::from_bits(_mm256_extract_epi32::<7>(_mm256_castps_si256(v)) as u32);
    let (mut a0, mut b0, mut c0) = (last(last_a), last(last_b), last(last_c));
    while i < low.len() {
        let even = raw(2 * i);
        let a = if i >= high.len() {
            a0
        } else {
            let next = if i + 1 < low.len() {
                raw(2 * i + 2)
            } else {
                even
            };
            step(raw(2 * i + 1), even, next, ALPHA)
        };
        let b = step(even, a0, a, BETA);
        let c = step(a0, b0, b, GAMMA);
        let d = step(b0, if i == 1 { c } else { c0 }, c, DELTA);
        high[i - 1] = c * K as f32;
        low[i - 1] = d * INV_K as f32;
        (a0, b0, c0) = (a, b, c);
        i += 1;
    }
    if low.len() == high.len() {
        let c = step(a0, b0, b0, GAMMA);
        high[i - 1] = c * K as f32;
        low[i - 1] = step(b0, c0, c, DELTA) * INV_K as f32;
    } else {
        low[i - 1] = step(b0, c0, c0, DELTA) * INV_K as f32;
    }
}

#[cfg(any(target_arch = "x86", target_arch = "x86_64"))]
#[target_feature(enable = "avx2")]
unsafe fn forward_97_uniform_rows(
    data: &mut [f32],
    width: usize,
    height: usize,
    stride: usize,
    scratch: &mut Vec<f32>,
) -> bool {
    #[cfg(target_arch = "x86")]
    use std::arch::x86::*;
    #[cfg(target_arch = "x86_64")]
    use std::arch::x86_64::*;
    let probe = |row: &[f32]| {
        [1, width / 4, width / 2, 3 * width / 4, width - 1]
            .into_iter()
            .all(|i| row[i].to_bits() == row[0].to_bits())
    };
    let rows = &data[..height * stride];
    if !rows
        .chunks_exact(stride)
        .step_by((height / 8).max(1))
        .any(probe)
    {
        return false;
    }
    let mut constant: Vec<Option<f32>> = rows
        .chunks_exact(stride)
        .map(|row| {
            if !probe(row) {
                return None;
            }
            let word = row[0].to_bits();
            let target = _mm256_set1_epi32(word as i32);
            let (groups, tail) = row[..width].as_chunks::<8>();
            for group in groups {
                // SAFETY: This group contains eight f32 words.
                let v = unsafe { _mm256_loadu_si256(group.as_ptr().cast()) };
                if _mm256_movemask_epi8(_mm256_cmpeq_epi32(target, v)) != -1 {
                    return None;
                }
            }
            tail.iter().all(|x| x.to_bits() == word).then_some(row[0])
        })
        .collect();
    if constant.iter().filter(|v| v.is_some()).count() < height.div_ceil(8) {
        return false;
    }
    let mut dirty = vec![false; height];
    for odd in (1..height + 4).step_by(2) {
        for (lag, coeff) in [ALPHA, BETA, GAMMA, DELTA].into_iter().enumerate() {
            let y = odd.wrapping_sub(lag);
            if y >= height {
                continue;
            }
            let above = if y == 0 { 1 } else { y - 1 };
            let below = if y + 1 == height { above } else { y + 1 };
            if let (Some(c), Some(a), Some(b)) = (constant[y], constant[above], constant[below]) {
                constant[y] = Some(c + (a + b) * coeff as f32);
                dirty[y] = true;
                continue;
            }
            // A previous scalar lift deferred filling a uniform row. A mixed
            // neighborhood needs its samples; untouched uniform neighbors remain known.
            for line in [y, above, below] {
                if dirty[line] {
                    data[line * stride..][..width].fill(constant[line].unwrap());
                    dirty[line] = false;
                }
            }
            constant[y] = None;
            forward_97_lift_row(data, width, height, stride, y, coeff as f32, true);
        }
    }
    let low = height.div_ceil(2);
    permute_transform_rows(
        data,
        width,
        height,
        stride,
        scratch,
        |y| {
            let (source, scale) = forward_97_source_row(y, low);
            (source, (scale, constant[source]))
        },
        |dst, src, (scale, uniform)| {
            if let Some(value) = uniform {
                // Symmetric extension keeps both neighbors equal at every edge.
                // Preserve the rounding sequence, including signed zeros.
                let v = value * scale;
                let a = v + (v + v) * ALPHA as f32;
                let b = v + (a + a) * BETA as f32;
                let c = a + (b + b) * GAMMA as f32;
                let d = b + (c + c) * DELTA as f32;
                let (lo, hi) = dst.split_at_mut(width.div_ceil(2));
                lo.fill(d * INV_K as f32);
                hi.fill(c * K as f32);
            } else {
                // SAFETY: Caller detected AVX2, both slices have width >= 128.
                unsafe { forward_97_fused_row(src, dst, scale) };
            }
        },
    );
    true
}

fn forward_97_source_row(y: usize, low_rows: usize) -> (usize, f32) {
    if y < low_rows {
        (2 * y, INV_K as f32)
    } else {
        (2 * (y - low_rows) + 1, K as f32)
    }
}

#[inline]
fn forward_97_lift_row(
    data: &mut [f32],
    width: usize,
    height: usize,
    stride: usize,
    y: usize,
    coefficient: f32,
    simd: bool,
) {
    let (before, rest) = data.split_at_mut(y * stride);
    let (current, after) = rest.split_at_mut(stride);
    let above = if y == 0 {
        &after[..width]
    } else {
        &before[before.len() - stride..][..width]
    };
    let below = if y + 1 == height {
        above
    } else {
        &after[..width]
    };
    lift_97_band(&mut current[..width], above, below, coefficient, simd);
}

fn forward_97_vertical_rows(
    data: &mut [f32],
    width: usize,
    height: usize,
    stride: usize,
    simd: bool,
    scratch: &mut Vec<f32>,
) -> bool {
    #[cfg(any(target_arch = "x86", target_arch = "x86_64"))]
    if width >= 128 && height >= 8 && simd {
        // SAFETY: The caller detected AVX2, and the plane fits height * stride.
        if unsafe { forward_97_uniform_rows(data, width, height, stride, scratch) } {
            return true;
        }
    }
    #[cfg(target_arch = "aarch64")]
    if width >= 64 && height >= 8 && simd {
        // SAFETY: The caller detected the vector backend, and the plane fits
        // height * stride. NEON has half the AVX2 lane count, so it pays off
        // from 64 columns.
        if unsafe { neon::forward_97_uniform_rows(data, width, height, stride, scratch) } {
            return true;
        }
    }
    // Stagger the four lifting steps so each neighbor has completed the
    // preceding step while the rows are still in cache.
    for odd in (1..height + 4).step_by(2) {
        for (lag, coefficient) in [ALPHA, BETA, GAMMA, DELTA].into_iter().enumerate() {
            let y = odd.wrapping_sub(lag);
            if y >= height {
                continue;
            }
            forward_97_lift_row(data, width, height, stride, y, coefficient as f32, simd);
        }
    }
    let source_row = |destination| forward_97_source_row(destination, height.div_ceil(2));
    #[cfg(any(target_arch = "x86", target_arch = "x86_64"))]
    if width >= 32 && simd {
        permute_transform_rows(
            data,
            width,
            height,
            stride,
            scratch,
            source_row,
            |dst, src, scale| {
                // SAFETY: The caller detects AVX2; src and dst each have width >= 32.
                unsafe { forward_97_fused_row(src, dst, scale) };
            },
        );
        return true;
    }
    #[cfg(target_arch = "aarch64")]
    if width >= 16 && simd {
        permute_transform_rows(
            data,
            width,
            height,
            stride,
            scratch,
            source_row,
            |dst, src, scale| {
                // SAFETY: The caller detects the vector backend; src and dst
                // each have width >= 16 samples.
                unsafe { neon::forward_97_fused_row(src, dst, scale) };
            },
        );
        return true;
    }
    permute_rows(data, width, height, stride, scratch, source_row);
    false
}

fn permute_rows<T: Copy + Default + std::ops::Mul<Output = T>>(
    data: &mut [T],
    width: usize,
    height: usize,
    stride: usize,
    scratch: &mut Vec<T>,
    source_row: impl Fn(usize) -> (usize, T),
) {
    permute_transform_rows(
        data,
        width,
        height,
        stride,
        scratch,
        source_row,
        |dst, src, scale| {
            for (out, &v) in dst.iter_mut().zip(src) {
                *out = v * scale;
            }
        },
    );
}

fn permute_transform_rows<T: Copy + Default, Metadata>(
    data: &mut [T],
    width: usize,
    height: usize,
    stride: usize,
    scratch: &mut Vec<T>,
    source_row: impl Fn(usize) -> (usize, Metadata),
    convert: impl Fn(&mut [T], &[T], Metadata),
) {
    // Separate the low and high rows in-place, scaling each row once as it
    // moves to its subband. One scratch row closes each permutation cycle.
    let mut visited = vec![false; height];
    scratch.resize(width, T::default());
    for first in 0..height {
        if visited[first] {
            continue;
        }
        scratch.copy_from_slice(&data[first * stride..first * stride + width]);
        let mut destination = first;
        loop {
            visited[destination] = true;
            let (source, scale) = source_row(destination);
            let (dst, src): (&mut [T], &[T]) = if source == first {
                (
                    &mut data[destination * stride..destination * stride + width],
                    scratch,
                )
            } else if source < destination {
                let (before, after) = data.split_at_mut(destination * stride);
                (
                    &mut after[..width],
                    &before[source * stride..source * stride + width],
                )
            } else {
                let (before, after) = data.split_at_mut(source * stride);
                (
                    &mut before[destination * stride..destination * stride + width],
                    &after[..width],
                )
            };
            convert(dst, src, scale);
            if source == first {
                break;
            }
            destination = source;
        }
    }
}

#[inline]
fn lift_97_high(high: &mut [f32], low: &[f32], coefficient: f32, simd: bool) {
    let count = high.len().min(low.len() - 1);
    lift_97_band(&mut high[..count], low, &low[1..], coefficient, simd);
    if count != high.len() {
        high[count] += (low[count] + low[count]) * coefficient;
    }
}

#[inline]
fn lift_97_low(low: &mut [f32], high: &[f32], coefficient: f32, simd: bool) {
    low[0] += (high[0] + high[0]) * coefficient;
    let end = high.len();
    lift_97_band(&mut low[1..end], high, &high[1..], coefficient, simd);
    if end != low.len() {
        low[end] += (high[end - 1] + high[end - 1]) * coefficient;
    }
}

/// Double-precision reference analysis transform used by the wavelet tests.
#[allow(dead_code)]
pub(crate) fn forward_97(
    data: &mut [f64],
    width: usize,
    height: usize,
    levels: u8,
) -> Result<(), String> {
    if width == 0 || height == 0 || data.len() != width * height {
        return Err("invalid irreversible wavelet plane".into());
    }
    let mut current_width = width;
    let mut current_height = height;
    for _ in 0..levels {
        if current_width <= 1 && current_height <= 1 {
            break;
        }
        forward_97_2d(data, current_width, current_height, width);
        current_width = (current_width + 1) >> 1;
        current_height = (current_height + 1) >> 1;
    }
    Ok(())
}

/// Inverse 9/7 transform. The synthesis high-pass gain is `1/K`, the exact
/// inverse of the `K` that [`forward_97`] applies; OpenJPEG and OpenJPH agree.
#[cfg(test)]
fn inverse_97(data: &mut [f64], width: usize, height: usize, levels: u8) -> Result<(), String> {
    inverse_97_with_gains(
        data,
        width,
        height,
        levels,
        [K, INV_K],
        [-DELTA, -GAMMA, -BETA, -ALPHA],
        simd_available(),
    )
}

pub(crate) fn inverse_97_openjph(
    data: &mut [f32],
    width: usize,
    height: usize,
    levels: u8,
) -> Result<(), String> {
    if width == 0 || height == 0 || width.checked_mul(height) != Some(data.len()) {
        return Err("invalid irreversible wavelet plane".into());
    }
    let simd = simd_available();
    let gains = [K as f32, INV_K as f32];
    let steps = [-DELTA as f32, -GAMMA as f32, -BETA as f32, -ALPHA as f32];
    let mut sizes = Vec::new();
    let (mut w, mut h) = (width, height);
    for _ in 0..levels {
        if w == 1 && h == 1 {
            break;
        }
        sizes.push((w, h));
        (w, h) = (w.div_ceil(2), h.div_ceil(2));
    }
    let mut scratch = Vec::new();
    for (w, h) in sizes.into_iter().rev() {
        if w > 1 {
            scratch.resize(w, 0.0);
            for row in data.chunks_exact_mut(width).take(h) {
                let row = &mut row[..w];
                #[cfg(any(target_arch = "x86", target_arch = "x86_64"))]
                if simd && w >= 8 {
                    // SAFETY: AVX2 is available and scratch holds one full row.
                    unsafe { inverse_97_line_avx2(row, &mut scratch, gains, steps) };
                    continue;
                }
                #[cfg(target_arch = "aarch64")]
                if simd && w >= 4 {
                    // SAFETY: The vector backend is available and scratch holds one full row.
                    unsafe { neon::inverse_97_line(row, &mut scratch, gains, steps) };
                    continue;
                }
                inverse_97_subbands(row, &mut scratch, gains, steps, lift_97_row_fallback);
            }
        }
        if h > 1 {
            let low = h.div_ceil(2);
            permute_rows(data, w, h, width, &mut scratch, |y| {
                (y / 2 + (y & 1) * low, gains[y & 1])
            });
            // An even row starts synthesis. Each later step follows one row behind,
            // after both adjacent rows have completed the preceding step.
            for even in (0..h + 3).step_by(2) {
                for (lag, coefficient) in steps.into_iter().enumerate() {
                    let y = even.wrapping_sub(lag);
                    if y >= h {
                        continue;
                    }
                    let (before, rest) = data.split_at_mut(y * width);
                    let (current, after) = rest.split_at_mut(width);
                    let above = if y == 0 {
                        &after[..w]
                    } else {
                        &before[before.len() - width..][..w]
                    };
                    let below = if y + 1 == h { above } else { &after[..w] };
                    lift_97_band(&mut current[..w], above, below, coefficient, simd);
                }
            }
        }
    }
    Ok(())
}

/// Vertical layout shared by HT code-block reconstruction and wavelet synthesis.
pub(crate) struct HtWaveletLayout {
    width: usize,
    height: usize,
    levels: u8,
    interleaved: bool,
}

pub(crate) struct HtBandRows {
    packed_origin: usize,
    first_row: usize,
    row_step: usize,
    width: usize,
}

impl HtBandRows {
    pub(crate) fn block(&self, x: usize, y: usize) -> (usize, usize) {
        // Geometry provides the origin of a nonempty block within this band.
        let row = self.first_row + (y - self.packed_origin) * self.row_step;
        (row * self.width + x, self.row_step * self.width)
    }
}

impl HtWaveletLayout {
    // The caller has validated the full plane area and a zero tile origin.
    pub(crate) fn new(width: usize, height: usize, levels: u8) -> Self {
        Self {
            width,
            height,
            levels,
            interleaved: levels <= 16 && width >= 32 && height >= 2 && simd_available(),
        }
    }

    pub(crate) fn band_rows(&self, resolution: u8, orientation: u8) -> HtBandRows {
        if !self.interleaved {
            return HtBandRows {
                packed_origin: 0,
                first_row: 0,
                row_step: 1,
                width: self.width,
            };
        }
        let scale = 1usize << (self.levels - resolution);
        let step = if resolution == 0 { scale } else { 2 * scale };
        let high = resolution != 0 && orientation >= 2;
        HtBandRows {
            packed_origin: if high { self.height.div_ceil(step) } else { 0 },
            first_row: if high { scale } else { 0 },
            // A one-row band has no second row. Cap the unused stride so its
            // multiplication by width stays within the validated plane area.
            row_step: step.min(self.height),
            width: self.width,
        }
    }

    // Keep the low and high rows interleaved so analysis and cleanup can
    // address the same subbands without permuting the coefficient plane.
    pub(crate) fn forward_53(&self, data: &mut [i32]) -> Result<(), String> {
        #[cfg(any(target_arch = "x86", target_arch = "x86_64", target_arch = "aarch64"))]
        if self.interleaved {
            if self.width.checked_mul(self.height) != Some(data.len()) {
                return Err("invalid reversible wavelet plane".into());
            }
            if self.levels == 0 {
                return Ok(());
            }
            let mut scratch = vec![0; self.width];
            for level in 0..self.levels {
                let scale = 1usize << level;
                let width = self.width.div_ceil(scale);
                let height = self.height.div_ceil(scale);
                if width == 1 && height == 1 {
                    break;
                }
                let stride = scale.min(self.height) * self.width;
                // SAFETY: The interleaved layout requires the vector backend. The
                // validated plane contains each active row, and scratch spans its width.
                #[cfg(any(target_arch = "x86", target_arch = "x86_64"))]
                unsafe {
                    forward_53_interleaved(data, width, height, stride, &mut scratch[..width])
                };
                #[cfg(target_arch = "aarch64")]
                unsafe {
                    neon::forward_53_interleaved(data, width, height, stride, &mut scratch[..width])
                };
            }
            return Ok(());
        }
        forward_53_openjph(data, self.width, self.height, self.levels, simd_available())
    }

    /// Reconstructs the reversible plane, optionally leaving the full-size
    /// level for the RGB writer to consume as soon as each pair is ready.
    pub(crate) fn inverse_53(&self, data: &mut [i32], defer_last: bool) -> Result<(), String> {
        #[cfg(any(target_arch = "x86", target_arch = "x86_64", target_arch = "aarch64"))]
        if self.interleaved {
            return self.synthesize::<_, 2>(
                data,
                u8::from(defer_last),
                |row, scratch, _| {
                    #[cfg(any(target_arch = "x86", target_arch = "x86_64"))]
                    if row.len() >= 32 {
                        // SAFETY: Interleaved layout requires AVX2 and scratch spans this row.
                        unsafe { inverse_53_subbands_avx2(row, scratch) };
                        return;
                    }
                    #[cfg(target_arch = "aarch64")]
                    if row.len() >= 16 {
                        // SAFETY: The interleaved layout requires the vector backend
                        // and scratch spans this row.
                        unsafe { neon::inverse_53_subbands(row, scratch) };
                        return;
                    }
                    if row.len() > 1 {
                        inverse_53_row(row, scratch, true);
                        row.copy_from_slice(scratch);
                    }
                },
                |step, row, above, below, edge| {
                    // SAFETY: The interleaved layout requires the vector backend;
                    // all rows have equal width.
                    #[cfg(any(target_arch = "x86", target_arch = "x86_64"))]
                    unsafe {
                        if step == 0 {
                            lift_53_row_avx2::<false, true>(row, above, below, edge);
                        } else {
                            lift_53_row_avx2::<true, true>(row, above, below, edge);
                        }
                    }
                    #[cfg(target_arch = "aarch64")]
                    unsafe {
                        if step == 0 {
                            neon::lift_53_row::<false, true>(row, above, below, edge);
                        } else {
                            neon::lift_53_row::<true, true>(row, above, below, edge);
                        }
                    }
                },
            );
        }
        debug_assert!(!defer_last);
        inverse_53(
            data,
            self.width,
            self.height,
            self.levels,
            0,
            0,
            simd_available(),
        )
    }

    pub(crate) fn inverse_97(&self, data: &mut [f32]) -> Result<(), String> {
        #[cfg(any(target_arch = "x86", target_arch = "x86_64", target_arch = "aarch64"))]
        if self.interleaved {
            let gains = [K as f32, INV_K as f32];
            let steps = [-DELTA as f32, -GAMMA as f32, -BETA as f32, -ALPHA as f32];
            return self.synthesize::<_, 4>(
                data,
                0,
                |row, scratch, vertical_band| {
                    match (row, vertical_band) {
                        ([sample], Some(band)) => *sample *= gains[band],
                        ([_], None) => {}
                        (row, band) => {
                            // SAFETY: The interleaved layout requires the vector
                            // backend and scratch spans the row. Apply vertical
                            // scaling while writing out the horizontal samples.
                            #[cfg(any(target_arch = "x86", target_arch = "x86_64"))]
                            unsafe {
                                if let Some(band) = band {
                                    inverse_97_line_finish_avx2(row, scratch, gains, steps, |v| {
                                        v * gains[band]
                                    });
                                } else {
                                    inverse_97_line_avx2(row, scratch, gains, steps);
                                }
                            }
                            #[cfg(target_arch = "aarch64")]
                            unsafe {
                                if let Some(band) = band {
                                    neon::inverse_97_line_finish(row, scratch, gains, steps, |v| {
                                        v * gains[band]
                                    });
                                } else {
                                    neon::inverse_97_line(row, scratch, gains, steps);
                                }
                            }
                        }
                    }
                },
                |step, row, above, below, _| lift_97_band(row, above, below, steps[step], true),
            );
        }
        inverse_97_openjph(data, self.width, self.height, self.levels)
    }

    #[cfg(any(target_arch = "x86", target_arch = "x86_64", target_arch = "aarch64"))]
    fn synthesize<T: Copy + Default, const STAGES: usize>(
        &self,
        data: &mut [T],
        first_level: u8,
        prepare_row: impl Fn(&mut [T], &mut [T], Option<usize>),
        lift: impl Fn(usize, &mut [T], &[T], &[T], bool),
    ) -> Result<(), String> {
        if self.width.checked_mul(self.height) != Some(data.len()) {
            return Err("invalid HTJ2K wavelet plane".into());
        }
        if self.levels <= first_level {
            return Ok(());
        }
        let mut scratch = vec![T::default(); self.width];
        for level in (first_level..self.levels).rev() {
            let scale = 1usize << level;
            let (w, h) = (self.width.div_ceil(scale), self.height.div_ceil(scale));
            if w == 1 && h == 1 {
                continue;
            }
            let pitch = scale.min(self.height) * self.width;
            // The low/high rows are already interleaved. Synthesize each horizontal
            // pair before the first vertical lift, then advance the dependent lifts
            // one row apart. The extra iterations drain the bottom edge.
            for even in (0..h + STAGES - 1).step_by(2) {
                for y in even..(even + 2).min(h) {
                    let row = &mut data[y * pitch..][..w];
                    prepare_row(row, &mut scratch[..w], (h > 1).then_some(y & 1));
                }
                if h == 1 {
                    continue;
                }
                for lag in 0..STAGES {
                    let Some(y) = even.checked_sub(lag).filter(|&y| y < h) else {
                        continue;
                    };
                    let (before, rest) = data.split_at_mut(y * pitch);
                    let (row, after) = rest.split_at_mut(w);
                    let above = if y == 0 {
                        &after[pitch - w..][..w]
                    } else {
                        &before[before.len() - pitch..][..w]
                    };
                    let below = if y + 1 == h {
                        above
                    } else {
                        &after[pitch - w..][..w]
                    };
                    lift(lag, row, above, below, y == 0 || y + 1 == h);
                }
            }
        }
        Ok(())
    }

    pub(crate) fn can_defer_last_53(&self) -> bool {
        self.interleaved && self.levels != 0
    }
}

pub(crate) fn inverse_97_openjpeg(
    data: &mut [f32],
    width: usize,
    height: usize,
    levels: u8,
) -> Result<(), String> {
    // OpenJPEG decodes with zero nominal subband gains and compensates here.
    inverse_97_with_gains(
        data,
        width,
        height,
        levels,
        [K as f32, 1.625_732_4],
        [-DELTA as f32, -GAMMA as f32, -BETA as f32, -ALPHA as f32],
        jpeg2000_simd_enabled(),
    )
}

fn inverse_97_with_gains<T>(
    data: &mut [T],
    width: usize,
    height: usize,
    levels: u8,
    gains: [T; 2],
    steps: [T; 4],
    simd: bool,
) -> Result<(), String>
where
    T: 'static
        + Copy
        + Default
        + std::ops::Add<Output = T>
        + std::ops::Mul<Output = T>
        + std::ops::AddAssign
        + std::ops::MulAssign,
{
    if width == 0 || height == 0 || data.len() != width * height {
        return Err("invalid irreversible wavelet plane".into());
    }
    let levels = usize::from(levels);
    let mut widths = vec![0usize; levels + 1];
    let mut heights = vec![0usize; levels + 1];
    widths[0] = width;
    heights[0] = height;
    for level in 1..=levels {
        widths[level] = (widths[level - 1] + 1) >> 1;
        heights[level] = (heights[level - 1] + 1) >> 1;
    }
    let mut row = Vec::new();
    let mut columns = Vec::new();
    for level in (0..levels).rev() {
        inverse_97_2d(
            data,
            widths[level],
            heights[level],
            width,
            (&mut columns, &mut row),
            (gains, steps),
            simd,
        );
    }
    Ok(())
}

fn split_length(length: i32, even: bool) -> i32 {
    if even {
        (length + 1) / 2
    } else {
        length / 2
    }
}

#[cfg(any(target_arch = "x86", target_arch = "x86_64"))]
#[target_feature(enable = "avx2")]
unsafe fn forward_53_interleaved(
    data: &mut [i32],
    width: usize,
    height: usize,
    stride: usize,
    scratch: &mut [i32],
) {
    let pack = |row: &mut [i32], scratch: &mut [i32]| {
        if width >= 32 {
            // SAFETY: The caller selected AVX2 and scratch spans the row.
            unsafe { forward_53_fused_row(row, scratch) };
        } else if width > 1 {
            forward_53_row(row, scratch, true);
        } else {
            return;
        }
        row.copy_from_slice(scratch);
    };
    if height == 1 {
        pack(&mut data[..width], scratch);
        return;
    }
    for y in (0..height).step_by(2) {
        let (above, rest) = data.split_at_mut(y * stride);
        let (_, previous) = above.split_at_mut(above.len().saturating_sub(stride));
        let (current, below) = rest.split_at_mut(width);
        let (odd, next) = if y + 1 < height {
            below[stride - width..].split_at_mut(width)
        } else {
            (&mut [][..], below)
        };
        if y > 0 && y + 2 < height {
            let previous = &mut previous[..width];
            let next = &next[stride - width..][..width];
            // Update each even sample while the new odd prediction is still in a register.
            for (((even, odd), &previous), &next) in
                current.iter_mut().zip(odd).zip(previous.iter()).zip(next)
            {
                *odd -= (*even + next) >> 1;
                *even += (previous + *odd + 2) >> 2;
            }
            pack(previous, scratch);
            pack(current, scratch);
            continue;
        }
        if y + 1 < height {
            if y + 2 < height {
                let next = &next[stride - width..][..width];
                lift_53_row::<true, false>(odd, current, next, false);
            } else {
                lift_53_row::<true, false>(odd, current, current, true);
            }
        }
        // Once the even row has used both predictions, the preceding odd
        // row and this even row can be packed horizontally while still hot.
        if y == 0 {
            lift_53_row::<false, false>(current, odd, odd, true);
        } else {
            let previous = &mut previous[..width];
            let at_end = y + 1 == height;
            lift_53_row::<false, false>(
                current,
                previous,
                if at_end { previous } else { odd },
                at_end,
            );
            pack(previous, scratch);
        }
        pack(current, scratch);
        if y + 2 == height {
            pack(odd, scratch);
        }
    }
}

fn forward_53_2d<const FUSE_ROWS: bool>(
    data: &mut [i32],
    width: usize,
    height: usize,
    stride: usize,
    (even_row, even_column): (bool, bool),
    (columns, row): (&mut Vec<i32>, &mut Vec<i32>),
    simd: bool,
) {
    // NEON has half the AVX2 lane count, so the fused path pays off earlier.
    let fused_width = if cfg!(target_arch = "aarch64") {
        64
    } else {
        128
    };
    if height > 1 && even_column && width >= fused_width {
        lift_53_columns::<true, false>(data, width, height, stride, 1, simd);
        lift_53_columns::<false, false>(data, width, height, stride, 0, simd);
        let low = height.div_ceil(2);
        #[cfg(any(target_arch = "x86", target_arch = "x86_64"))]
        if FUSE_ROWS && even_row && simd && simd_available() {
            permute_transform_rows(
                data,
                width,
                height,
                stride,
                columns,
                |y| (if y < low { 2 * y } else { 2 * (y - low) + 1 }, 1),
                |dst, src, _| {
                    // SAFETY: The caller checks AVX2; width >= 128 and both rows have width samples.
                    unsafe { forward_53_fused_row(src, dst) };
                },
            );
            return;
        }
        #[cfg(target_arch = "aarch64")]
        if FUSE_ROWS && even_row && simd && simd_available() {
            permute_transform_rows(
                data,
                width,
                height,
                stride,
                columns,
                |y| (if y < low { 2 * y } else { 2 * (y - low) + 1 }, 1),
                |dst, src, _| {
                    // SAFETY: The vector backend is available; width >= 64 and
                    // both rows have width samples.
                    unsafe { neon::forward_53_fused_row(src, dst) };
                },
            );
            return;
        }
        permute_rows(data, width, height, stride, columns, |y| {
            (if y < low { 2 * y } else { 2 * (y - low) + 1 }, 1)
        });
    } else if height > 1 {
        // Work on a contiguous group of columns so each plane access takes
        // advantage of the cache line and each lifting step spans adjacent samples.
        const COLUMN_GROUP: usize = 32;
        let low_parity = usize::from(!even_column);
        let high_parity = 1 - low_parity;
        columns.resize(height * width.min(COLUMN_GROUP), 0);
        for x in (0..width).step_by(COLUMN_GROUP) {
            let count = (width - x).min(COLUMN_GROUP);
            let group = &mut columns[..height * count];
            for (destination, source) in
                group.chunks_exact_mut(count).zip(data.chunks_exact(stride))
            {
                destination.copy_from_slice(&source[x..x + count]);
            }
            lift_53_columns::<true, false>(group, count, height, count, high_parity, simd);
            lift_53_columns::<false, false>(group, count, height, count, low_parity, simd);
            let band_order = (low_parity..height)
                .step_by(2)
                .chain((high_parity..height).step_by(2));
            for (destination, source_y) in data.chunks_exact_mut(stride).zip(band_order) {
                destination[x..x + count]
                    .copy_from_slice(&group[source_y * count..(source_y + 1) * count]);
            }
        }
    }
    if width > 1 {
        row.resize(width, 0);
        for line in data.chunks_exact_mut(stride).take(height) {
            let line = &mut line[..width];
            forward_53_row(line, row, even_row);
            line.copy_from_slice(row);
        }
    }
}

fn lift_53_columns<const PREDICT: bool, const INVERSE: bool>(
    data: &mut [i32],
    width: usize,
    height: usize,
    stride: usize,
    parity: usize,
    simd: bool,
) {
    let simd = simd && simd_available();
    #[cfg(any(target_arch = "x86", target_arch = "x86_64"))]
    if width >= 8 && simd {
        for_each_lifting_row(data, width, height, stride, parity, |curr, a, b, edge| {
            // SAFETY: AVX2 was detected above.
            unsafe { lift_53_row_avx2::<PREDICT, INVERSE>(curr, a, b, edge) };
        });
        return;
    }
    #[cfg(target_arch = "aarch64")]
    if width >= 4 && simd {
        for_each_lifting_row(data, width, height, stride, parity, |curr, a, b, edge| {
            // SAFETY: The vector backend is part of the AArch64 baseline.
            unsafe { neon::lift_53_row::<PREDICT, INVERSE>(curr, a, b, edge) };
        });
        return;
    }
    let _ = simd;
    for_each_lifting_row(
        data,
        width,
        height,
        stride,
        parity,
        lift_53_row::<PREDICT, INVERSE>,
    );
}

#[inline(always)]
fn lift_53_row<const PREDICT: bool, const INVERSE: bool>(
    current: &mut [i32],
    above: &[i32],
    below: &[i32],
    edge: bool,
) {
    if edge && PREDICT {
        for (sample, &neighbor) in current.iter_mut().zip(above) {
            if INVERSE {
                *sample += neighbor;
            } else {
                *sample -= neighbor;
            }
        }
    } else if edge && INVERSE {
        for (sample, &neighbor) in current.iter_mut().zip(above) {
            *sample -= (neighbor + 1) >> 1;
        }
    } else {
        for ((sample, &a), &b) in current.iter_mut().zip(above).zip(below) {
            let correction = if PREDICT {
                (a + b) >> 1
            } else {
                (a + b + 2) >> 2
            };
            if PREDICT == INVERSE {
                *sample += correction;
            } else {
                *sample -= correction;
            }
        }
    }
}

#[cfg(any(target_arch = "x86", target_arch = "x86_64"))]
#[target_feature(enable = "avx2")]
unsafe fn lift_53_row_avx2<const PREDICT: bool, const INVERSE: bool>(
    current: &mut [i32],
    above: &[i32],
    below: &[i32],
    edge: bool,
) {
    lift_53_row::<PREDICT, INVERSE>(current, above, below, edge);
}

fn inverse_53_2d(
    data: &mut [i32],
    width: usize,
    height: usize,
    stride: usize,
    (even_row, even_column): (bool, bool),
    (columns, row): (&mut Vec<i32>, &mut Vec<i32>),
    simd: bool,
) {
    if width > 1 {
        row.resize(width, 0);
        for line in data.chunks_exact_mut(stride).take(height) {
            let line = &mut line[..width];
            #[cfg(any(target_arch = "x86", target_arch = "x86_64"))]
            if even_row && width >= 32 && simd && simd_available() {
                // SAFETY: Dispatch checked AVX2 and an even-origin line with both subbands.
                unsafe { inverse_53_subbands_avx2(line, row) };
                continue;
            }
            #[cfg(target_arch = "aarch64")]
            if even_row && width >= 16 && simd && simd_available() {
                // SAFETY: Dispatch checked the vector backend and an even-origin
                // line with both subbands.
                unsafe { neon::inverse_53_subbands(line, row) };
                continue;
            }
            inverse_53_row(line, row, even_row);
            line.copy_from_slice(row);
        }
    }
    if height > 1 {
        let low = usize::from(!even_column);
        if even_column && width >= 128 {
            let low_rows = height.div_ceil(2);
            permute_rows(data, width, height, stride, columns, |y| {
                (y / 2 + (y & 1) * low_rows, 1)
            });
        } else {
            reorder_columns::<true, _>(data, width, height, stride, low, columns, |_, dst, src| {
                dst.copy_from_slice(src)
            });
        }
        lift_53_columns::<false, true>(data, width, height, stride, low, simd);
        lift_53_columns::<true, true>(data, width, height, stride, 1 - low, simd);
    }
}

// Gather and scatter short runs so both the band and spatial layouts are
// traversed by cache line, even on a plane with a large stride.
fn reorder_columns<const INVERSE: bool, T: Copy + Default>(
    data: &mut [T],
    width: usize,
    height: usize,
    stride: usize,
    low_parity: usize,
    scratch: &mut Vec<T>,
    mut load: impl FnMut(usize, &mut [T], &[T]),
) {
    const GROUP: usize = 32;
    scratch.resize(height * width.min(GROUP), T::default());
    for x in (0..width).step_by(GROUP) {
        let count = (width - x).min(GROUP);
        let group = &mut scratch[..height * count];
        for (y, (dst, src)) in group
            .chunks_exact_mut(count)
            .zip(data.chunks_exact(stride))
            .enumerate()
        {
            load(y, dst, &src[x..x + count]);
        }
        let spatial_rows = (low_parity..height)
            .step_by(2)
            .chain((1 - low_parity..height).step_by(2));
        for (band_row, spatial_row) in spatial_rows.enumerate() {
            let (src, dst) = if INVERSE {
                (band_row, spatial_row)
            } else {
                (spatial_row, band_row)
            };
            data[dst * stride + x..dst * stride + x + count]
                .copy_from_slice(&group[src * count..(src + 1) * count]);
        }
    }
}

fn for_each_lifting_row<T>(
    data: &mut [T],
    width: usize,
    height: usize,
    stride: usize,
    parity: usize,
    mut lift: impl FnMut(&mut [T], &[T], &[T], bool),
) {
    debug_assert!(height > 1);
    for y in (parity..height).step_by(2) {
        let (before, rest) = data.split_at_mut(y * stride);
        let (current, after) = rest.split_at_mut(stride);
        let above = if y == 0 {
            &after[..width]
        } else {
            &before[before.len() - stride..][..width]
        };
        let below = if y + 1 == height {
            above
        } else {
            &after[..width]
        };
        lift(
            &mut current[..width],
            above,
            below,
            y == 0 || y + 1 == height,
        );
    }
}

#[cfg(any(target_arch = "x86", target_arch = "x86_64"))]
#[target_feature(enable = "avx2")]
unsafe fn forward_53_fused_row(src: &[i32], dst: &mut [i32]) {
    #[cfg(target_arch = "x86")]
    use std::arch::x86::*;
    #[cfg(target_arch = "x86_64")]
    use std::arch::x86_64::*;
    let (lo, hi) = dst.split_at_mut(src.len().div_ceil(2));
    let mut p = 0;
    let mut carry = 0;
    // A full group uses 16 pixels and the first even pixel of the next group.
    while p + 8 < lo.len() {
        // SAFETY: The loop bound leaves at least 17 samples at 2*p.
        let (a, b) = unsafe {
            (
                _mm256_loadu_ps(src.as_ptr().add(2 * p).cast()),
                _mm256_loadu_ps(src.as_ptr().add(2 * p + 8).cast()),
            )
        };
        let even =
            _mm256_permute4x64_epi64::<0xd8>(_mm256_castps_si256(_mm256_shuffle_ps::<0x88>(a, b)));
        let odd =
            _mm256_permute4x64_epi64::<0xd8>(_mm256_castps_si256(_mm256_shuffle_ps::<0xdd>(a, b)));
        let next = _mm256_insert_epi32::<7>(
            _mm256_permutevar8x32_epi32(even, _mm256_setr_epi32(1, 2, 3, 4, 5, 6, 7, 0)),
            src[2 * p + 16],
        );
        let high = _mm256_sub_epi32(odd, _mm256_srai_epi32::<1>(_mm256_add_epi32(even, next)));
        if p == 0 {
            carry = _mm256_extract_epi32::<0>(high);
        }
        let prev = _mm256_insert_epi32::<0>(
            _mm256_permutevar8x32_epi32(high, _mm256_setr_epi32(0, 0, 1, 2, 3, 4, 5, 6)),
            carry,
        );
        carry = _mm256_extract_epi32::<7>(high);
        let update = _mm256_srai_epi32::<2>(_mm256_add_epi32(
            _mm256_add_epi32(prev, high),
            _mm256_set1_epi32(2),
        ));
        // SAFETY: Both bands contain at least eight samples at p.
        unsafe {
            _mm256_storeu_si256(hi.as_mut_ptr().add(p).cast(), high);
            _mm256_storeu_si256(
                lo.as_mut_ptr().add(p).cast(),
                _mm256_add_epi32(even, update),
            );
        }
        p += 8;
    }
    for i in p..hi.len() {
        let even = src[2 * i];
        let prediction = if i + 1 < lo.len() {
            (even + src[2 * i + 2]) >> 1
        } else {
            even
        };
        let high = src[2 * i + 1] - prediction;
        if i == 0 {
            carry = high;
        }
        lo[i] = even + ((carry + high + 2) >> 2);
        hi[i] = high;
        carry = high;
    }
    if lo.len() > hi.len() {
        lo[hi.len()] = src[src.len() - 1] + ((carry + carry + 2) >> 2);
    }
}

fn forward_53_row(data: &[i32], output: &mut [i32], even: bool) {
    let length = data.len();
    if even {
        let sn = (length + 1) >> 1;
        let dn = length - sn;
        let mut i = 0;
        while i < sn - 1 {
            output[sn + i] = data[2 * i + 1] - ((data[2 * i] + data[2 * (i + 1)]) >> 1);
            i += 1;
        }
        if length & 1 == 0 {
            output[sn + i] = data[2 * i + 1] - data[2 * i];
        }
        output[0] = data[0] + ((output[sn] + output[sn] + 2) >> 2);
        let mut i = 1;
        while i < dn {
            output[i] = data[2 * i] + ((output[sn + i - 1] + output[sn + i] + 2) >> 2);
            i += 1;
        }
        if length & 1 != 0 {
            output[i] = data[2 * i] + ((output[sn + i - 1] + output[sn + i - 1] + 2) >> 2);
        }
        return;
    }

    let low_count = length >> 1;
    let high_count = length - low_count;
    output[low_count] = data[0] - data[1];
    let mut index = 1;
    while index < low_count {
        output[low_count + index] =
            data[2 * index] - ((data[2 * index + 1] + data[2 * (index - 1) + 1]) >> 1);
        index += 1;
    }
    if length & 1 != 0 {
        output[low_count + index] = data[2 * index] - data[2 * (index - 1) + 1];
    }
    let mut index = 0;
    while index < high_count - 1 {
        output[index] = data[2 * index + 1]
            + ((output[low_count + index] + output[low_count + index + 1] + 2) >> 2);
        index += 1;
    }
    if length & 1 == 0 {
        output[index] = data[2 * index + 1]
            + ((output[low_count + index] + output[low_count + index] + 2) >> 2);
    }
}

#[cfg(any(target_arch = "x86", target_arch = "x86_64"))]
#[target_feature(enable = "avx2")]
pub(crate) unsafe fn inverse_53_horizontal_to(line: &[i32], output: &mut [i32]) {
    // SAFETY: The caller requires AVX2, and the output has the same length as the input.
    unsafe { inverse_53_horizontal::<false>(line, output, &mut []) };
}

#[cfg(target_arch = "aarch64")]
pub(crate) unsafe fn inverse_53_horizontal_to(line: &[i32], output: &mut [i32]) {
    // SAFETY: The caller selected the vector backend, and the output has the
    // same length as the input.
    unsafe { neon::inverse_53_horizontal::<false>(line, output, &mut []) };
}

#[cfg(any(target_arch = "x86", target_arch = "x86_64"))]
#[target_feature(enable = "avx2")]
pub(crate) unsafe fn inverse_53_horizontal_to_i16(line: &[i32], output: &mut [i16]) -> bool {
    // SAFETY: The caller requires AVX2, and the output has the same length as the input.
    unsafe { inverse_53_horizontal::<true>(line, &mut [], output) }
}

#[cfg(target_arch = "aarch64")]
pub(crate) unsafe fn inverse_53_horizontal_to_i16(line: &[i32], output: &mut [i16]) -> bool {
    // SAFETY: The caller selected the vector backend, and the output has the
    // same length as the input.
    unsafe { neon::inverse_53_horizontal::<true>(line, &mut [], output) }
}

#[cfg(any(target_arch = "x86", target_arch = "x86_64"))]
#[target_feature(enable = "avx2")]
unsafe fn inverse_53_horizontal<const NARROW: bool>(
    line: &[i32],
    wide: &mut [i32],
    narrow: &mut [i16],
) -> bool {
    #[cfg(target_arch = "x86")]
    use std::arch::x86::*;
    #[cfg(target_arch = "x86_64")]
    use std::arch::x86_64::*;
    debug_assert_eq!(line.len(), if NARROW { narrow.len() } else { wide.len() });
    debug_assert!(line.len() >= 2);
    let (low, high) = line.split_at(line.len().div_ceil(2));
    let mut i = 1;
    let mut previous = _mm256_set1_epi32(low[0] - ((high[0] + 1) >> 1));
    let two = _mm256_set1_epi32(2);
    let low_ptr = low.as_ptr();
    let high_ptr = high.as_ptr();
    let mut out_of_range = _mm256_setzero_si256();
    while i + 8 <= high.len() {
        // The full group loads high[i - 1..i + 8] and low[i..i + 8].
        let (left, right, base) = unsafe {
            (
                _mm256_loadu_si256(high_ptr.add(i - 1).cast()),
                _mm256_loadu_si256(high_ptr.add(i).cast()),
                _mm256_loadu_si256(low_ptr.add(i).cast()),
            )
        };
        let update = _mm256_srai_epi32::<2>(_mm256_add_epi32(_mm256_add_epi32(left, right), two));
        let even_next = _mm256_sub_epi32(base, update);
        let bridge = _mm256_permute2x128_si256::<0x21>(previous, even_next);
        let even = _mm256_alignr_epi8::<12>(even_next, bridge);
        let odd = _mm256_add_epi32(
            left,
            _mm256_srai_epi32::<1>(_mm256_add_epi32(even, even_next)),
        );
        let a = _mm256_unpacklo_epi32(even, odd);
        let b = _mm256_unpackhi_epi32(even, odd);
        // Eight pairs start at an index one below the next even vector.
        unsafe {
            if NARROW {
                let packed = _mm256_packs_epi32(a, b);
                // Saturation to i16 also yields values outside the signed 13-bit range.
                let range = _mm256_xor_si256(
                    _mm256_srai_epi16::<12>(packed),
                    _mm256_srai_epi16::<15>(packed),
                );
                out_of_range = _mm256_or_si256(out_of_range, range);
                _mm256_storeu_si256(narrow.as_mut_ptr().add(2 * (i - 1)).cast(), packed);
            } else {
                let dest = wide.as_mut_ptr().add(2 * (i - 1));
                _mm256_storeu_si256(dest.cast(), _mm256_permute2x128_si256::<0x20>(a, b));
                _mm256_storeu_si256(dest.add(8).cast(), _mm256_permute2x128_si256::<0x31>(a, b));
            }
        }
        previous = even_next;
        i += 8;
    }
    if NARROW && _mm256_testz_si256(out_of_range, out_of_range) == 0 {
        return false;
    }
    let mut even = _mm256_extract_epi32::<7>(previous);
    for j in i - 1..high.len() {
        let next = if j + 1 < high.len() {
            low[j + 1] - ((high[j] + high[j + 1] + 2) >> 2)
        } else if low.len() > high.len() {
            low[j + 1] - ((high[j] + 1) >> 1)
        } else {
            even
        };
        let odd = high[j] + ((even + next) >> 1);
        if NARROW {
            if !(-4096..4096).contains(&even) || !(-4096..4096).contains(&odd) {
                return false;
            }
            narrow[2 * j] = even as i16;
            narrow[2 * j + 1] = odd as i16;
        } else {
            wide[2 * j] = even;
            wide[2 * j + 1] = odd;
        }
        even = next;
    }
    if low.len() > high.len() {
        if NARROW {
            if !(-4096..4096).contains(&even) {
                return false;
            }
            narrow[line.len() - 1] = even as i16;
        } else {
            wide[line.len() - 1] = even;
        }
    }
    true
}

#[cfg(any(target_arch = "x86", target_arch = "x86_64"))]
#[target_feature(enable = "avx2")]
unsafe fn inverse_53_subbands_avx2(line: &mut [i32], output: &mut [i32]) {
    let (low, high) = line.split_at_mut(line.len().div_ceil(2));
    let last_low = low.len() - 1;
    let last_high = high.len() - 1;
    let odd_length = low.len() != high.len();
    low[0] -= (high[0] + 1) >> 1;
    lift_53_row::<false, true>(&mut low[1..high.len()], high, &high[1..], false);
    if odd_length {
        low[last_low] -= (high[last_high] + 1) >> 1;
    }
    let high_interior = high.len() - usize::from(!odd_length);
    lift_53_row::<true, true>(&mut high[..high_interior], low, &low[1..], false);
    if !odd_length {
        high[last_high] += low[last_low];
    }
    let (pairs, tail) = output.as_chunks_mut::<2>();
    for (pair, (&low, &high)) in pairs.iter_mut().zip(low.iter().zip(high.iter())) {
        *pair = [low, high];
    }
    if let [last] = tail {
        *last = low[last_low];
    }
    line.copy_from_slice(output);
}

fn inverse_53_row(data: &[i32], output: &mut [i32], even: bool) {
    let length = data.len();
    debug_assert!(length > 1);
    if even {
        let sn = (length + 1) >> 1;
        let mut s1n = data[0];
        let mut d1n = data[sn];
        let mut s0n = s1n - ((d1n + 1) >> 1);
        let mut i = 0;
        let mut j = 1;
        while i + 3 < length {
            let d1c = d1n;
            let s0c = s0n;
            s1n = data[j];
            d1n = data[sn + j];
            s0n = s1n - ((d1c + d1n + 2) >> 2);
            output[i] = s0c;
            output[i + 1] = d1c + ((s0c + s0n) >> 1);
            i += 2;
            j += 1;
        }
        output[i] = s0n;
        if length & 1 != 0 {
            output[length - 1] = data[(length - 1) >> 1] - ((d1n + 1) >> 1);
            output[length - 2] = d1n + ((s0n + output[length - 1]) >> 1);
        } else {
            output[length - 1] = d1n + s0n;
        }
        return;
    }

    if length == 2 {
        let out1 = data[0] - ((data[1] + 1) >> 1);
        let out0 = data[1] + out1;
        output[0] = out0;
        output[1] = out1;
        return;
    }
    let low_count = length >> 1;
    let mut s1 = data[low_count + 1];
    let mut dc = data[0] - ((data[low_count] + s1 + 2) >> 2);
    output[0] = data[low_count] + dc;
    let limit = length - 2 - if length & 1 == 0 { 1 } else { 0 };
    let mut output_index = 1;
    let mut low_index = 1;
    while output_index < limit {
        let s2 = data[low_count + low_index + 1];
        let dn = data[low_index] - ((s1 + s2 + 2) >> 2);
        output[output_index] = dc;
        output[output_index + 1] = s1 + ((dn + dc) >> 1);
        dc = dn;
        s1 = s2;
        output_index += 2;
        low_index += 1;
    }
    output[output_index] = dc;
    if length & 1 == 0 {
        let dn = data[(length >> 1) - 1] - ((s1 + 1) >> 1);
        output[length - 2] = s1 + ((dn + dc) >> 1);
        output[length - 1] = dn;
    } else {
        output[length - 1] = s1 + dc;
    }
}

fn forward_97_2d(data: &mut [f64], width: usize, height: usize, stride: usize) {
    if height > 1 {
        let mut column = vec![0f64; height];
        for x in 0..width {
            for y in 0..height {
                column[y] = data[y * stride + x];
            }
            forward_97_1d(&mut column);
            for y in 0..height {
                data[y * stride + x] = column[y];
            }
        }
    }
    if width > 1 {
        let mut row = vec![0f64; width];
        for y in 0..height {
            row.copy_from_slice(&data[y * stride..y * stride + width]);
            forward_97_1d(&mut row);
            data[y * stride..y * stride + width].copy_from_slice(&row);
        }
    }
}

fn inverse_97_2d<T>(
    data: &mut [T],
    width: usize,
    height: usize,
    stride: usize,
    (columns, row): (&mut Vec<T>, &mut Vec<T>),
    ([low_gain, high_gain], steps): ([T; 2], [T; 4]),
    simd: bool,
) where
    T: 'static
        + Copy
        + Default
        + std::ops::Add<Output = T>
        + std::ops::Mul<Output = T>
        + std::ops::AddAssign
        + std::ops::MulAssign,
{
    if width > 1 {
        row.resize(width, T::default());
        let simd = simd && simd_available();
        for line in data.chunks_exact_mut(stride).take(height) {
            let line = &mut line[..width];
            #[cfg(any(target_arch = "x86", target_arch = "x86_64"))]
            if simd && line.len() >= 32 / std::mem::size_of::<T>() {
                // SAFETY: Runtime dispatch checked AVX2.
                unsafe { inverse_97_line_avx2(line, row, [low_gain, high_gain], steps) };
                continue;
            }
            #[cfg(target_arch = "aarch64")]
            if simd && line.len() >= 16 / std::mem::size_of::<T>() {
                // SAFETY: The vector backend is part of the AArch64 baseline.
                unsafe { neon::inverse_97_line(line, row, [low_gain, high_gain], steps) };
                continue;
            }
            let _ = simd;
            inverse_97_subbands(
                line,
                row,
                [low_gain, high_gain],
                steps,
                lift_97_row_fallback,
            );
        }
    }
    if height > 1 {
        if width >= 512 && height >= 256 {
            // Keep one group in scratch across all four lifting passes.
            const GROUP: usize = 128;
            let low = height.div_ceil(2);
            columns.resize(height * GROUP, T::default());
            for x in (0..width).step_by(GROUP) {
                let columns_in_group = (width - x).min(GROUP);
                let group = &mut columns[..height * columns_in_group];
                for (y, row) in group.chunks_exact_mut(columns_in_group).enumerate() {
                    let band_row = y / 2 + (y & 1) * low;
                    let scale = if y & 1 == 0 { low_gain } else { high_gain };
                    let start = band_row * stride + x;
                    for (out, &value) in row.iter_mut().zip(&data[start..start + columns_in_group])
                    {
                        *out = value * scale;
                    }
                }
                for (step, coeff) in steps.into_iter().enumerate() {
                    lift_97_columns(
                        group,
                        columns_in_group,
                        height,
                        columns_in_group,
                        step & 1,
                        coeff,
                        simd,
                    );
                }
                for (source, row) in group
                    .chunks_exact(columns_in_group)
                    .zip(data.chunks_exact_mut(stride))
                {
                    row[x..x + columns_in_group].copy_from_slice(source);
                }
            }
            return;
        }
        let low = height.div_ceil(2);
        reorder_columns::<true, _>(data, width, height, stride, 0, columns, |y, dst, src| {
            let scale = if y < low { low_gain } else { high_gain };
            for (output, &input) in dst.iter_mut().zip(src) {
                *output = input * scale;
            }
        });
        for (step, coeff) in steps.into_iter().enumerate() {
            lift_97_columns(data, width, height, stride, step & 1, coeff, simd);
        }
    }
}

#[inline(always)]
fn inverse_97_subbands<T>(
    line: &mut [T],
    output: &mut [T],
    gains: [T; 2],
    steps: [T; 4],
    lift: impl FnMut(&mut [T], &[T], &[T], T),
) where
    T: 'static
        + Copy
        + std::ops::Add<Output = T>
        + std::ops::Mul<Output = T>
        + std::ops::AddAssign
        + std::ops::MulAssign,
{
    inverse_97_subbands_finish(line, output, gains, steps, lift, |value| value);
}

#[inline(always)]
fn inverse_97_subbands_finish<T>(
    line: &mut [T],
    output: &mut [T],
    [low_gain, high_gain]: [T; 2],
    [first, second, third, fourth]: [T; 4],
    mut lift: impl FnMut(&mut [T], &[T], &[T], T),
    finish: impl Fn(T) -> T,
) where
    T: 'static
        + Copy
        + std::ops::Add<Output = T>
        + std::ops::Mul<Output = T>
        + std::ops::AddAssign
        + std::ops::MulAssign,
{
    let (low, high) = line.split_at_mut(line.len().div_ceil(2));
    for value in &mut *low {
        *value *= low_gain;
    }
    for value in &mut *high {
        *value *= high_gain;
    }

    let last_low = low.len() - 1;
    let last_high = high.len() - 1;
    let has_extra_low = last_low != last_high;
    let high_interior = high.len() - usize::from(!has_extra_low);
    // Lift the contiguous subbands and interleave only after all four steps.
    for (low_step, high_step) in [(first, second), (third, fourth)] {
        low[0] += (high[0] + high[0]) * low_step;
        lift(&mut low[1..high.len()], high, &high[1..], low_step);
        if has_extra_low {
            low[last_low] += (high[last_high] + high[last_high]) * low_step;
        }
        lift(&mut high[..high_interior], low, &low[1..], high_step);
        if !has_extra_low {
            high[last_high] += (low[last_low] + low[last_low]) * high_step;
        }
    }

    let (pairs, tail) = output.as_chunks_mut::<2>();
    for (pair, (&low, &high)) in pairs.iter_mut().zip(low.iter().zip(high.iter())) {
        pair[0] = finish(low);
        pair[1] = finish(high);
    }
    if let [last] = tail {
        *last = finish(low[last_low]);
    }
    line.copy_from_slice(output);
}

#[cfg(any(target_arch = "x86", target_arch = "x86_64"))]
#[target_feature(enable = "avx2")]
unsafe fn inverse_97_line_avx2<T>(line: &mut [T], output: &mut [T], gains: [T; 2], steps: [T; 4])
where
    T: 'static
        + Copy
        + std::ops::Add<Output = T>
        + std::ops::Mul<Output = T>
        + std::ops::AddAssign
        + std::ops::MulAssign,
{
    inverse_97_subbands(line, output, gains, steps, lift_97_row);
}

#[cfg(any(target_arch = "x86", target_arch = "x86_64"))]
#[target_feature(enable = "avx2")]
unsafe fn inverse_97_line_finish_avx2(
    line: &mut [f32],
    output: &mut [f32],
    gains: [f32; 2],
    steps: [f32; 4],
    finish: impl Fn(f32) -> f32,
) {
    inverse_97_subbands_finish(line, output, gains, steps, lift_97_row, finish);
}

#[inline]
fn lift_97_band<T>(current: &mut [T], a: &[T], b: &[T], coefficient: T, simd: bool)
where
    T: 'static + Copy + std::ops::Add<Output = T> + std::ops::Mul<Output = T> + std::ops::AddAssign,
{
    #[cfg(any(target_arch = "x86", target_arch = "x86_64"))]
    if simd && current.len() >= 32 / std::mem::size_of::<T>() {
        // SAFETY: The transform checked runtime AVX2 support.
        unsafe { lift_97_row_avx2(current, a, b, coefficient) };
        return;
    }
    #[cfg(target_arch = "aarch64")]
    if simd && current.len() >= 16 / std::mem::size_of::<T>() {
        // SAFETY: The vector backend is part of the AArch64 baseline.
        unsafe { neon::lift_97_row(current, a, b, coefficient) };
        return;
    }
    let _ = simd;
    lift_97_row_fallback(current, a, b, coefficient);
}

fn lift_97_columns<T>(
    data: &mut [T],
    width: usize,
    height: usize,
    stride: usize,
    parity: usize,
    coefficient: T,
    simd: bool,
) where
    T: 'static + Copy + std::ops::Add<Output = T> + std::ops::Mul<Output = T> + std::ops::AddAssign,
{
    let simd = simd && simd_available();
    #[cfg(any(target_arch = "x86", target_arch = "x86_64"))]
    if width >= 32 / std::mem::size_of::<T>() && simd {
        for_each_lifting_row(data, width, height, stride, parity, |curr, a, b, _| {
            // SAFETY: AVX2 was detected above.
            unsafe { lift_97_row_avx2(curr, a, b, coefficient) };
        });
        return;
    }
    #[cfg(target_arch = "aarch64")]
    if width >= 16 / std::mem::size_of::<T>() && simd {
        for_each_lifting_row(data, width, height, stride, parity, |curr, a, b, _| {
            // SAFETY: The vector backend is part of the AArch64 baseline.
            unsafe { neon::lift_97_row(curr, a, b, coefficient) };
        });
        return;
    }
    let _ = simd;
    for_each_lifting_row(
        data,
        width,
        height,
        stride,
        parity,
        |current, above, below, _| {
            lift_97_row_fallback(current, above, below, coefficient);
        },
    );
}

#[inline]
fn lift_97_row_fallback<T>(current: &mut [T], a: &[T], b: &[T], coefficient: T)
where
    T: 'static + Copy + std::ops::Add<Output = T> + std::ops::Mul<Output = T> + std::ops::AddAssign,
{
    #[cfg(any(target_arch = "x86", target_arch = "x86_64"))]
    if std::any::TypeId::of::<T>() == std::any::TypeId::of::<f32>()
        && current.len() >= 4
        && std::arch::is_x86_feature_detected!("sse2")
    {
        // SAFETY: T is exactly f32. The casts keep each slice's length and aliasing.
        unsafe {
            let coefficient = *(&coefficient as *const T).cast::<f32>();
            let current =
                std::slice::from_raw_parts_mut(current.as_mut_ptr().cast::<f32>(), current.len());
            let a = std::slice::from_raw_parts(a.as_ptr().cast::<f32>(), a.len());
            let b = std::slice::from_raw_parts(b.as_ptr().cast::<f32>(), b.len());
            lift_97_f32_row_sse2(current, a, b, coefficient);
        }
        return;
    }
    #[cfg(target_arch = "aarch64")]
    if current.len() >= 4 {
        // SAFETY: The vector backend is part of the AArch64 baseline; the
        // kernel vectorizes f32 and delegates every other T to the scalar row.
        unsafe { neon::lift_97_row(current, a, b, coefficient) };
        return;
    }
    lift_97_row(current, a, b, coefficient);
}

#[cfg(any(target_arch = "x86", target_arch = "x86_64"))]
#[target_feature(enable = "sse2")]
unsafe fn lift_97_f32_row_sse2(current: &mut [f32], a: &[f32], b: &[f32], coefficient: f32) {
    #[cfg(target_arch = "x86")]
    use std::arch::x86::*;
    #[cfg(target_arch = "x86_64")]
    use std::arch::x86_64::*;

    let length = current.len().min(a.len()).min(b.len());
    let (out, tail) = current[..length].as_chunks_mut::<4>();
    let src_a = a[..length].as_chunks::<4>().0;
    let src_b = b[..length].as_chunks::<4>().0;
    let scale = _mm_set1_ps(coefficient);
    for ((out, a), b) in out.iter_mut().zip(src_a).zip(src_b) {
        // SAFETY: The chunks each contain four floats. All accesses are unaligned.
        unsafe {
            let x = _mm_loadu_ps(out.as_ptr());
            let a = _mm_loadu_ps(a.as_ptr());
            let b = _mm_loadu_ps(b.as_ptr());
            _mm_storeu_ps(
                out.as_mut_ptr(),
                _mm_add_ps(x, _mm_mul_ps(_mm_add_ps(a, b), scale)),
            );
        }
    }
    let end = out.len() * 4;
    lift_97_row(tail, &a[end..], &b[end..], coefficient);
}

#[inline(always)]
fn lift_97_row<T>(current: &mut [T], above: &[T], below: &[T], coefficient: T)
where
    T: Copy + std::ops::Add<Output = T> + std::ops::Mul<Output = T> + std::ops::AddAssign,
{
    for ((sample, &a), &b) in current.iter_mut().zip(above).zip(below) {
        *sample += (a + b) * coefficient;
    }
}

#[cfg(any(target_arch = "x86", target_arch = "x86_64"))]
#[target_feature(enable = "avx2")]
unsafe fn lift_97_row_avx2<T>(current: &mut [T], above: &[T], below: &[T], coefficient: T)
where
    T: Copy + std::ops::Add<Output = T> + std::ops::Mul<Output = T> + std::ops::AddAssign,
{
    lift_97_row(current, above, below, coefficient);
}

#[cfg(test)]
fn lift_97_line<T>(data: &mut [T], parity: usize, coefficient: T)
where
    T: Copy + std::ops::Add<Output = T> + std::ops::Mul<Output = T> + std::ops::AddAssign,
{
    let length = data.len();
    if parity == 0 {
        data[0] += (data[1] + data[1]) * coefficient;
    }
    for i in (2 - parity..length - 1).step_by(2) {
        data[i] += (data[i - 1] + data[i + 1]) * coefficient;
    }
    if (length - 1) & 1 == parity {
        data[length - 1] += (data[length - 2] + data[length - 2]) * coefficient;
    }
}

fn forward_97_1d(data: &mut [f64]) {
    let width = data.len();
    if width <= 1 {
        return;
    }
    let low_count = (width + 1) >> 1;
    let high_count = width - low_count;
    encode_step_97(
        data,
        0,
        2,
        high_count,
        high_count.min(low_count.saturating_sub(1)),
        ALPHA,
    );
    encode_step_97(data, 1, 1, low_count, low_count.min(high_count), BETA);
    encode_step_97(
        data,
        0,
        2,
        high_count,
        high_count.min(low_count.saturating_sub(1)),
        GAMMA,
    );
    encode_step_97(data, 1, 1, low_count, low_count.min(high_count), DELTA);
    for i in 0..low_count.min(high_count) {
        data[2 * i] *= INV_K;
        data[2 * i + 1] *= K;
    }
    if low_count > high_count {
        data[(low_count - 1) * 2] *= INV_K;
    }
    let mut workspace = vec![0f64; width];
    for i in 0..low_count {
        workspace[i] = data[2 * i];
    }
    for i in 0..high_count {
        workspace[low_count + i] = data[2 * i + 1];
    }
    data.copy_from_slice(&workspace);
}

fn encode_step_97(
    data: &mut [f64],
    fl_start: usize,
    fw_start: usize,
    end: usize,
    middle: usize,
    coefficient: f64,
) {
    if middle > 0 {
        let mut fw = fw_start;
        let fl = fl_start;
        data[fw - 1] += (data[fl] + data[fw]) * coefficient;
        fw += 2;
        for _ in 1..middle {
            data[fw - 1] += (data[fw - 2] + data[fw]) * coefficient;
            fw += 2;
        }
    }
    if middle < end {
        let fw = fw_start + 2 * middle;
        data[fw - 1] += (2.0 * data[fw - 2]) * coefficient;
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn streamed_inverse_matches_band_synthesis_at_every_edge() {
        let gains = [K as f32, INV_K as f32];
        let steps = [-DELTA as f32, -GAMMA as f32, -BETA as f32, -ALPHA as f32];
        for width in [1, 2, 7, 16, 33, 512] {
            for height in [1, 2, 3, 8, 17, 256] {
                let mut expected: Vec<_> = (0..width * height)
                    .map(|i| ((i * 757 + 41) % 997) as f32 - 498.0)
                    .collect();
                let mut actual = expected.clone();
                inverse_97_with_gains(&mut expected, width, height, 5, gains, steps, false)
                    .unwrap();
                inverse_97_openjph(&mut actual, width, height, 5).unwrap();
                assert!(
                    actual
                        .iter()
                        .zip(expected)
                        .all(|(a, b)| a.to_bits() == b.to_bits()),
                    "{width}x{height}"
                );
            }
        }
    }

    #[test]
    fn streamed_vertical_lifting_preserves_every_coefficient() {
        for width in [1, 2, 7, 16, 31, 64] {
            for height in [1, 2, 3, 8, 17, 64] {
                let source: Vec<_> = (0..width * height)
                    .map(|i| (((i * 757 + 41) % 997) as f32 - 498.0) / 255.0)
                    .collect();
                for simd in [false, true] {
                    let mut expected = source.clone();
                    let mut actual = source.clone();
                    forward_97_f32(&mut expected, width, height, 5, simd).unwrap();
                    forward_97_openjph(&mut actual, width, height, 5, simd).unwrap();
                    assert!(
                        actual
                            .iter()
                            .zip(&expected)
                            .all(|(a, b)| a.to_bits() == b.to_bits()),
                        "{width}x{height} simd={simd}"
                    );
                }
            }
        }
    }

    #[test]
    fn forward_97_subband_lifting_matches_interleaved_lifting() {
        for width in 2usize..=67 {
            let input: Vec<_> = (0..width)
                .map(|i| ((i * 73 + 17) % 251) as f32 - 117.0)
                .collect();
            let mut lifted = input.clone();
            for (parity, coefficient) in [(1, ALPHA), (0, BETA), (1, GAMMA), (0, DELTA)] {
                lift_97_line(&mut lifted, parity, coefficient as f32);
            }
            let expected: Vec<_> = lifted
                .iter()
                .step_by(2)
                .map(|&value| value * INV_K as f32)
                .chain(lifted[1..].iter().step_by(2).map(|&value| value * K as f32))
                .collect();
            for simd in [false, simd_available()] {
                let mut actual = input.clone();
                forward_97_f32(&mut actual, width, 1, 1, simd).unwrap();
                assert_eq!(actual, expected, "width={width}, simd={simd}");
            }
        }
    }

    #[test]
    fn inverse_97_subband_lifting_matches_interleaved_lifting() {
        let gains = [K as f32, 1.625_732_4];
        let steps = [-DELTA as f32, -GAMMA as f32, -BETA as f32, -ALPHA as f32];
        for width in 2usize..=67 {
            let input: Vec<_> = (0..width)
                .map(|i| ((i * 73 + 17) % 251) as f32 - 117.0)
                .collect();
            let (low, high) = input.split_at(width.div_ceil(2));
            let mut expected = vec![0.0; width];
            for (sample, &value) in expected.iter_mut().step_by(2).zip(low) {
                *sample = value * gains[0];
            }
            for (sample, &value) in expected[1..].iter_mut().step_by(2).zip(high) {
                *sample = value * gains[1];
            }
            for (step, coefficient) in steps.into_iter().enumerate() {
                lift_97_line(&mut expected, step & 1, coefficient);
            }
            for simd in [false, simd_available()] {
                let mut actual = input.clone();
                let mut scratch = vec![0.0; width];
                #[cfg(any(target_arch = "x86", target_arch = "x86_64"))]
                if simd {
                    // SAFETY: Feature detected at the top of the test loop.
                    unsafe { inverse_97_line_avx2(&mut actual, &mut scratch, gains, steps) };
                } else {
                    inverse_97_subbands(
                        &mut actual,
                        &mut scratch,
                        gains,
                        steps,
                        lift_97_row_fallback,
                    );
                }
                #[cfg(target_arch = "aarch64")]
                if simd {
                    // SAFETY: NEON is part of the AArch64 baseline.
                    unsafe { neon::inverse_97_line(&mut actual, &mut scratch, gains, steps) };
                } else {
                    inverse_97_subbands(
                        &mut actual,
                        &mut scratch,
                        gains,
                        steps,
                        lift_97_row_fallback,
                    );
                }
                #[cfg(not(any(
                    target_arch = "x86",
                    target_arch = "x86_64",
                    target_arch = "aarch64"
                )))]
                inverse_97_subbands(
                    &mut actual,
                    &mut scratch,
                    gains,
                    steps,
                    lift_97_row_fallback,
                );
                assert_eq!(actual, expected, "width={width}, simd={simd}");
            }
        }
    }

    #[test]
    fn inverse_97_column_groups_match_scalar_with_odd_dimensions_and_stride() {
        let (width, height, stride) = (517usize, 259usize, 523usize);
        let gains = [K as f32, 1.625_732_4];
        let steps = [-DELTA as f32, -GAMMA as f32, -BETA as f32, -ALPHA as f32];
        let input: Vec<_> = (0..stride * height)
            .map(|i| ((i * 73 + 17) % 251) as f32 - 117.0)
            .collect();
        let mut expected = input.clone();
        let mut row = vec![0.0; width];
        for line in expected.chunks_exact_mut(stride) {
            inverse_97_subbands(
                &mut line[..width],
                &mut row,
                gains,
                steps,
                lift_97_row_fallback,
            );
        }
        let mut column = vec![0.0; height];
        for x in 0..width {
            for (y, sample) in column.iter_mut().enumerate() {
                let band_row = y / 2 + (y & 1) * height.div_ceil(2);
                *sample = expected[band_row * stride + x] * gains[y & 1];
            }
            for (step, coefficient) in steps.into_iter().enumerate() {
                lift_97_line(&mut column, step & 1, coefficient);
            }
            for (y, &sample) in column.iter().enumerate() {
                expected[y * stride + x] = sample;
            }
        }
        for simd in [false, simd_available()] {
            let mut actual = input.clone();
            inverse_97_2d(
                &mut actual,
                width,
                height,
                stride,
                (&mut Vec::new(), &mut row),
                (gains, steps),
                simd,
            );
            assert_eq!(actual, expected, "simd={simd}");
        }
    }

    #[cfg(any(target_arch = "x86", target_arch = "x86_64"))]
    #[test]
    fn inverse_53_avx2_subbands_match_scalar_at_edges_and_vector_tails() {
        if !simd_available() {
            return;
        }
        for width in 2..=145 {
            let mut input = pattern(width, 1);
            let mut expected = vec![0; width];
            let mut output = vec![0; width];
            inverse_53_row(&input, &mut expected, true);
            // SAFETY: AVX2 is available and the input has both subbands.
            unsafe { inverse_53_subbands_avx2(&mut input, &mut output) };
            assert_eq!(input, expected, "width={width}");
        }
    }

    #[cfg(any(target_arch = "x86", target_arch = "x86_64"))]
    #[test]
    fn sse2_lifting_matches_scalar_with_partial_vectors() {
        if !std::arch::is_x86_feature_detected!("sse2") {
            return;
        }
        let a: Vec<_> = (0..35).map(|index| (index as f32 - 18.0) * 1.25).collect();
        let b: Vec<_> = a.iter().rev().copied().collect();
        for length in 0..=35 {
            let mut scalar = vec![0.625; length];
            let mut vector = scalar.clone();
            lift_97_row(&mut scalar, &a, &b, -DELTA as f32);
            // SAFETY: SSE2 was detected above.
            unsafe { lift_97_f32_row_sse2(&mut vector, &a, &b, -DELTA as f32) };
            assert_eq!(scalar, vector);
        }
    }

    #[cfg(any(target_arch = "x86", target_arch = "x86_64"))]
    #[test]
    fn avx2_lifting_matches_scalar_at_edges_and_partial_vectors() {
        if !std::arch::is_x86_feature_detected!("avx2") {
            return;
        }

        fn check_53<const PREDICT: bool, const INVERSE: bool>(
            input: &[i32],
            above: &[i32],
            below: &[i32],
            edge: bool,
        ) {
            let mut scalar = input.to_vec();
            let mut vector = input.to_vec();
            lift_53_row::<PREDICT, INVERSE>(&mut scalar, above, below, edge);
            // SAFETY: the test detects AVX2 before calling this helper.
            unsafe { lift_53_row_avx2::<PREDICT, INVERSE>(&mut vector, above, below, edge) };
            assert_eq!(vector, scalar);
        }

        fn check_97<T>(input: &[T], above: &[T], below: &[T], coefficient: T)
        where
            T: Copy
                + std::fmt::Debug
                + PartialEq
                + std::ops::Add<Output = T>
                + std::ops::Mul<Output = T>
                + std::ops::AddAssign,
        {
            let mut scalar = input.to_vec();
            let mut vector = input.to_vec();
            lift_97_row(&mut scalar, above, below, coefficient);
            // SAFETY: the test detects AVX2 before calling this helper.
            unsafe { lift_97_row_avx2(&mut vector, above, below, coefficient) };
            assert_eq!(vector, scalar);
        }

        for width in [1, 4, 7, 8, 9, 17, 31, 32, 33, 129] {
            let input = pattern(width, 3);
            let (samples, neighbors) = input.split_at(width);
            let (above, below) = neighbors.split_at(width);
            for (below, edge) in [(above, true), (below, false)] {
                check_53::<true, false>(samples, above, below, edge);
                check_53::<false, false>(samples, above, below, edge);
                check_53::<false, true>(samples, above, below, edge);
                check_53::<true, true>(samples, above, below, edge);
            }

            let single: Vec<_> = input.iter().map(|&x| x as f32 * 0.625).collect();
            let double: Vec<_> = input.iter().map(|&x| f64::from(x) * 0.625).collect();
            check_97(
                &single[..width],
                &single[width..2 * width],
                &single[2 * width..],
                ALPHA as f32,
            );
            check_97(
                &double[..width],
                &double[width..2 * width],
                &double[2 * width..],
                -DELTA,
            );
        }
    }

    fn pattern(width: usize, height: usize) -> Vec<i32> {
        (0..width * height)
            .map(|i| ((i * 37 + i * i * 11) % 512) as i32 - 256)
            .collect()
    }

    #[test]
    fn reversible_53_round_trips_every_shape() {
        for (w, h, levels) in [
            (1, 1, 0),
            (1, 17, 1),
            (17, 1, 1),
            (13, 9, 2),
            (32, 32, 5),
            (65, 49, 4),
            (128, 8, 3),
            (259, 17, 3),
        ] {
            let source = pattern(w, h);
            let mut plane = source.clone();
            forward_53(&mut plane, w, h, levels, 0, 0, jpeg2000_simd_enabled()).unwrap();
            inverse_53(&mut plane, w, h, levels, 0, 0, jpeg2000_simd_enabled()).unwrap();
            assert_eq!(plane, source, "{w}x{h} levels={levels}");
        }
    }

    #[test]
    fn reversible_53_preserves_odd_origins_and_partial_column_groups() {
        for (width, height) in [(33, 32), (65, 49)] {
            for (x0, y0) in [(0, 1), (1, 0), (1, 1)] {
                let source = pattern(width, height);
                let mut plane = source.clone();
                forward_53(
                    &mut plane,
                    width,
                    height,
                    3,
                    x0,
                    y0,
                    jpeg2000_simd_enabled(),
                )
                .unwrap();
                inverse_53(
                    &mut plane,
                    width,
                    height,
                    3,
                    x0,
                    y0,
                    jpeg2000_simd_enabled(),
                )
                .unwrap();
                assert_eq!(plane, source, "{width}x{height} origin ({x0}, {y0})");
            }
        }
    }

    #[cfg(any(target_arch = "x86", target_arch = "x86_64"))]
    #[test]
    fn uniform_row_analysis_preserves_signed_zeros_and_mixed_neighbors() {
        if !simd_available() {
            return;
        }
        for (width, height) in [(128, 8), (129, 15), (143, 18), (256, 31)] {
            let mut plane = vec![0.0; width * height];
            for (y, row) in plane.chunks_exact_mut(width).enumerate() {
                row.fill([0.0, -0.0, 0.375, -0.875][y % 4]);
            }
            // Some mixed rows pass the probes, including a signed-zero difference and
            // a discrepancy at the last unprobed lane of an odd-width row.
            plane[2] = -0.0;
            plane[width + 3] = 0.0;
            plane[width * (height / 2) + width - 2] = 0.125;
            plane[width * height - 1] = -0.25;
            let mut expected = plane.clone();
            forward_97_openjph(&mut expected, width, height, 1, false).unwrap();
            // SAFETY: AVX2 was detected; the complete plane meets the kernel's size limits.
            let used = unsafe {
                forward_97_uniform_rows(&mut plane, width, height, width, &mut Vec::new())
            };
            assert!(used);
            for (index, (a, b)) in expected.iter().zip(plane).enumerate() {
                assert_eq!(
                    a.to_bits(),
                    b.to_bits(),
                    "sample {index} at {width}x{height}"
                );
            }
        }
    }

    #[test]
    fn ht_fused_analysis_matches_scalar_at_row_and_vector_boundaries() {
        if !simd_available() {
            return;
        }
        for width in [31, 32, 33, 47, 48, 49, 127, 128, 129, 255, 256, 257] {
            for height in [1, 2, 3, 4, 9, 16] {
                let source: Vec<i32> = (0..width * height)
                    .map(|i| ((i * 193 + i * i * 13) % 65536) as i32 - 32768)
                    .collect();
                let (mut scalar, mut fused) = (source.clone(), source.clone());
                forward_53_openjph(&mut scalar, width, height, 3, false).unwrap();
                forward_53_openjph(&mut fused, width, height, 3, true).unwrap();
                assert_eq!(scalar, fused, "5/3 at {width}x{height}");

                let mut scalar: Vec<f32> = source.iter().map(|&v| v as f32 / 65536.0).collect();
                let mut fused = scalar.clone();
                forward_97_openjph(&mut scalar, width, height, 3, false).unwrap();
                forward_97_openjph(&mut fused, width, height, 3, true).unwrap();
                for (a, b) in scalar.iter().zip(fused) {
                    assert_eq!(a.to_bits(), b.to_bits(), "9/7 at {width}x{height}");
                }
            }
        }
    }

    #[test]
    fn irreversible_analysis_and_synthesis_handle_short_axes_and_partial_groups() {
        for (width, height) in [(1, 17), (18, 1), (2, 3), (33, 35)] {
            let source = pattern(width, height);
            let mut single: Vec<f32> = source.iter().map(|&value| value as f32).collect();
            let mut reference: Vec<f64> = source.iter().map(|&value| f64::from(value)).collect();
            forward_97_f32(&mut single, width, height, 3, jpeg2000_simd_enabled()).unwrap();
            forward_97(&mut reference, width, height, 3).unwrap();
            for (&single, &double) in single.iter().zip(&reference) {
                assert!((f64::from(single) - double).abs() < 0.001);
            }
            let mut reconstructed: Vec<f64> = single.into_iter().map(f64::from).collect();
            inverse_97(&mut reconstructed, width, height, 3).unwrap();
            for (&pixel, &value) in source.iter().zip(&reconstructed) {
                assert!((f64::from(pixel) - value).abs() < 0.001);
            }
        }
    }

    #[test]
    fn irreversible_97_round_trips_through_the_classic_inverse() {
        // The classic 2000 codec decodes with `inverse_97`; it must be the
        // exact inverse of `forward_97` or detail bands are mis-scaled.
        for (w, h, levels) in [(8, 8, 1), (17, 13, 2), (32, 32, 3)] {
            let source: Vec<f64> = pattern(w, h).iter().map(|&v| f64::from(v)).collect();
            let mut plane = source.clone();
            forward_97(&mut plane, w, h, levels).unwrap();
            inverse_97(&mut plane, w, h, levels).unwrap();
            for (a, b) in source.iter().zip(&plane) {
                assert!((a - b).abs() < 0.05, "{w}x{h} levels={levels}: {a} vs {b}");
            }
        }
    }

    #[test]
    fn irreversible_97_reconstructs_with_openjpeg_scaling() {
        // OpenJPH's synthesis scales the high band by 1/K, matching the
        // analysis scale K; classic JPEG 2000 uses 2/K instead.
        for length in [2usize, 3, 8, 17, 32] {
            let source: Vec<f64> = (0..length)
                .map(|i| ((i * 37 + i * i * 11) % 512) as f64 - 256.0)
                .collect();
            let mut plane = source.clone();
            forward_97_1d(&mut plane);
            inverse_97(&mut plane, length, 1, 1).unwrap();
            for (a, b) in source.iter().zip(&plane) {
                assert!((a - b).abs() < 0.05, "length={length}: {a} vs {b}");
            }
        }
    }

    #[test]
    fn constant_plane_stays_in_the_low_band() {
        let mut plane = vec![7i32; 16 * 16];
        forward_53(&mut plane, 16, 16, 2, 0, 0, jpeg2000_simd_enabled()).unwrap();
        assert_eq!(plane[0], 7);
        // Only the 4x4 LL region holds the DC level; all detail bands are zero.
        assert!(plane[4..8].iter().all(|&v| v == 0));
        assert!(plane[8 * 16..].iter().all(|&v| v == 0));
    }
}
