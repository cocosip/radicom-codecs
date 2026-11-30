//! Decode eight MagSgn quads from a common, unstuffed bit buffer.
use super::{BlockOutput, ForwardSegmentReader};
#[cfg(target_arch = "x86")]
use std::arch::x86::*;
#[cfg(target_arch = "x86_64")]
use std::arch::x86_64::*;

#[target_feature(enable = "avx2")]
fn pair_order(a: __m256i, b: __m256i) -> [__m256i; 2] {
    let lo = _mm256_unpacklo_epi32(a, b);
    let hi = _mm256_unpackhi_epi32(a, b);
    [
        _mm256_permute2x128_si256::<0x20>(lo, hi),
        _mm256_permute2x128_si256::<0x31>(lo, hi),
    ]
}

pub(super) struct MagSgnBlock<'a> {
    pub(super) data: &'a [u8],
    pub(super) width: usize,
    pub(super) height: usize,
    pub(super) stride: usize,
    pub(super) states: &'a [u16],
    pub(super) bit_plane: i32,
}

#[target_feature(enable = "avx2")]
pub(super) unsafe fn decode_rows(
    block: MagSgnBlock<'_>,
    output: BlockOutput<'_>,
    out_stride: usize,
    north: &mut [u32],
    words: &mut Vec<u32>,
) -> Result<(), String> {
    // SAFETY: The caller checked AVX2 and provided sufficient scratch and
    // output storage. Each converter returns valid bits for its output type.
    unsafe {
        match output {
            BlockOutput::Raw(out) => {
                decode_rows_to(block, out, out_stride, north, words, |bits| bits)
            }
            BlockOutput::Shifted(out, shift) => {
                let shift = _mm_cvtsi32_si128(shift as i32);
                decode_rows_to(block, out, out_stride, north, words, |bits| {
                    let mag = _mm256_and_si256(bits, _mm256_set1_epi32(i32::MAX));
                    _mm256_sign_epi32(_mm256_srl_epi32(mag, shift), bits)
                })
            }
            BlockOutput::Dequantized(out, delta) => {
                let delta = _mm256_set1_ps(delta);
                decode_rows_to(block, out, out_stride, north, words, |bits| {
                    let mag = _mm256_and_si256(bits, _mm256_set1_epi32(i32::MAX));
                    let scaled = _mm256_mul_ps(_mm256_cvtepi32_ps(mag), delta);
                    let sign = _mm256_and_si256(bits, _mm256_set1_epi32(i32::MIN));
                    _mm256_xor_si256(_mm256_castps_si256(scaled), sign)
                })
            }
        }
    }
}

#[target_feature(enable = "avx2")]
unsafe fn decode_rows_to<T: Copy + Default>(
    block: MagSgnBlock<'_>,
    out: &mut [T],
    out_stride: usize,
    north: &mut [u32],
    words: &mut Vec<u32>,
    convert: impl Fn(__m256i) -> __m256i,
) -> Result<(), String> {
    // SAFETY: The caller validated the buffers and selected AVX2. Only
    // the partial kernel handles a final incomplete group or row pair.
    unsafe {
        if block.width.is_multiple_of(16) && block.height.is_multiple_of(2) {
            decode_groups::<T, false>(block, out, out_stride, north, words, convert)
        } else {
            decode_groups::<T, true>(block, out, out_stride, north, words, convert)
        }
    }
}

#[target_feature(enable = "avx2")]
unsafe fn decode_groups<T: Copy + Default, const PARTIAL: bool>(
    block: MagSgnBlock<'_>,
    out: &mut [T],
    out_stride: usize,
    north: &mut [u32],
    words: &mut Vec<u32>,
    convert: impl Fn(__m256i) -> __m256i,
) -> Result<(), String> {
    debug_assert_eq!(std::mem::size_of::<T>(), 4);
    let MagSgnBlock {
        data,
        width,
        height,
        stride,
        states,
        bit_plane,
    } = block;
    // Beyond the segment, HT MagSgn supplies an unlimited string of one bits.
    let word_count = data.len().div_ceil(4).min(width * height);
    unstuff_words(data, word_count, words);
    words.extend_from_slice(&[u32::MAX; 4]);
    let end = _mm256_set1_epi32((word_count * 4) as i32);
    let zero = _mm256_setzero_si256();
    let one = _mm256_set1_epi32(1);
    let limit = _mm256_set1_epi32(32 - bit_plane);
    let mut position = 0;
    let full_width = if PARTIAL {
        width.next_multiple_of(16)
    } else {
        width
    };
    for y in 0..if PARTIAL {
        height.div_ceil(2)
    } else {
        height / 2
    } {
        let row = &mut out[y * 2 * out_stride..];
        let (top, bottom) = if !PARTIAL || y * 2 + 1 < height {
            let (first, second) = row.split_at_mut(out_stride);
            (&mut first[..width], &mut second[..width])
        } else {
            (&mut row[..width], &mut [][..])
        };
        let mut carry = 0;
        for q in (0..full_width / 2).step_by(8) {
            let cols = if PARTIAL { (width - 2 * q).min(16) } else { 16 };
            // SAFETY: The state stride includes eight complete or padded pairs.
            let info = unsafe { _mm256_loadu_si256(states[y * stride + 2 * q..].as_ptr().cast()) };
            let mut rho = _mm256_and_si256(info, _mm256_set1_epi32(0xF0));
            let mut u = _mm256_srli_epi32::<16>(info);
            if y != 0 {
                // SAFETY: north includes one extra boundary after its last quad.
                let neighbors = unsafe {
                    _mm256_or_si256(
                        _mm256_loadu_si256(north[q..].as_ptr().cast()),
                        _mm256_loadu_si256(north[q + 1..].as_ptr().cast()),
                    )
                };
                // Halve the unsigned magnitude before converting to a signed float.
                // Truncating low bits above 2^24 prevents rounding to the next exponent.
                let half = _mm256_max_epi32(_mm256_srli_epi32::<1>(neighbors), one);
                let small = _mm256_cmpeq_epi32(_mm256_srli_epi32::<24>(half), zero);
                let exact = _mm256_and_si256(half, _mm256_or_si256(small, _mm256_set1_epi32(!255)));
                let log = _mm256_sub_epi32(
                    _mm256_srli_epi32::<23>(_mm256_castps_si256(_mm256_cvtepi32_ps(exact))),
                    _mm256_set1_epi32(126),
                );
                let multiple =
                    _mm256_cmpgt_epi32(_mm256_and_si256(rho, _mm256_sub_epi32(rho, one)), zero);
                u = _mm256_add_epi32(u, _mm256_blendv_epi8(one, log, multiple));
            }
            if _mm256_movemask_epi8(_mm256_cmpgt_epi32(u, limit)) != 0 {
                return Err("HTJ2K cleanup pass has an invalid U value".into());
            }
            // Kappa and U validation use the original tuple. Mask missing
            // samples before counting any MagSgn bits.
            if PARTIAL && cols % 2 != 0 {
                // The scalar path ignores the right side of the last quad.
                let last = _mm256_set1_epi32((cols / 2) as i32);
                let lanes = _mm256_setr_epi32(0, 1, 2, 3, 4, 5, 6, 7);
                rho = _mm256_andnot_si256(
                    _mm256_and_si256(_mm256_cmpeq_epi32(last, lanes), _mm256_set1_epi32(0xC0)),
                    rho,
                );
            }
            if PARTIAL && bottom.is_empty() {
                rho = _mm256_and_si256(rho, _mm256_set1_epi32(0x50));
            }
            if _mm256_testz_si256(rho, rho) != 0 {
                top[2 * q..2 * q + cols].fill(T::default());
                if !PARTIAL || !bottom.is_empty() {
                    bottom[2 * q..2 * q + cols].fill(T::default());
                }
                north[q..q + 8].fill(0);
                north[q] = carry as u32;
                carry = 0;
                continue;
            }
            let mut widths = [zero; 4];
            let mut sig = [zero; 4];
            let mut total = zero;
            for i in 0..4 {
                // Move the sample's significance bit into the lane sign bit.
                sig[i] = _mm256_srai_epi32::<31>(_mm256_sll_epi32(
                    rho,
                    _mm_cvtsi32_si128(27 - i as i32),
                ));
                let embed = _mm256_and_si256(
                    one,
                    _mm256_srl_epi32(info, _mm_cvtsi32_si128(12 + i as i32)),
                );
                widths[i] = _mm256_and_si256(sig[i], _mm256_sub_epi32(u, embed));
                total = _mm256_add_epi32(total, widths[i]);
            }
            // Prefix sum of preceding quads within each half, then across the halves.
            let mut prefix = _mm256_add_epi32(total, _mm256_slli_si256::<4>(total));
            prefix = _mm256_add_epi32(prefix, _mm256_slli_si256::<8>(prefix));
            prefix = _mm256_add_epi32(
                prefix,
                _mm256_set_m128i(
                    _mm_set1_epi32(_mm256_extract_epi32::<3>(prefix)),
                    _mm_setzero_si128(),
                ),
            );
            let mut starts =
                _mm256_add_epi32(_mm256_sub_epi32(prefix, total), _mm256_set1_epi32(position));
            let first_bit = position;
            let middle_bit = position + _mm256_extract_epi32::<3>(prefix);
            position += _mm256_extract_epi32::<7>(prefix);
            let mut samples = [zero; 4];
            let mut vn = [zero; 4];
            // A four-byte window starting at a byte boundary covers at least
            // 25 bits from each quad's first bit. Reserve one for the sign
            // inspected by a trailing zero-length field without advancing.
            let short = _mm256_movemask_epi8(_mm256_cmpgt_epi32(total, _mm256_set1_epi32(24))) == 0;
            let window_at = |bits| {
                let offset = _mm256_min_epi32(_mm256_srli_epi32::<3>(bits), end);
                // SAFETY: The extra fill word makes even the final window readable.
                let word = unsafe { _mm256_i32gather_epi32::<1>(words.as_ptr().cast(), offset) };
                _mm256_srlv_epi32(word, _mm256_and_si256(bits, _mm256_set1_epi32(7)))
            };
            let mut packed = if short {
                // Four short quads occupy at most 12 bytes plus a partial
                // byte. Select their four-byte windows within each half.
                let first_byte = (first_bit / 8) as usize;
                let middle_byte = (middle_bit / 8) as usize;
                let load = |offset: usize| unsafe {
                    _mm_loadu_si128(
                        words
                            .as_ptr()
                            .cast::<u8>()
                            .add(offset.min(word_count * 4))
                            .cast(),
                    )
                };
                let window = _mm256_set_m128i(load(middle_byte), load(first_byte));
                let bases = _mm256_set_m128i(
                    _mm_set1_epi32(middle_byte as i32),
                    _mm_set1_epi32(first_byte as i32),
                );
                let offset = _mm256_sub_epi32(_mm256_srli_epi32::<3>(starts), bases);
                let replicated = _mm256_shuffle_epi8(
                    offset,
                    _mm256_setr_epi32(
                        0, 0x04040404, 0x08080808, 0x0c0c0c0c, 0, 0x04040404, 0x08080808,
                        0x0c0c0c0c,
                    ),
                );
                let bytes = _mm256_shuffle_epi8(
                    window,
                    _mm256_add_epi32(replicated, _mm256_set1_epi32(0x03020100)),
                );
                _mm256_srlv_epi32(bytes, _mm256_and_si256(starts, _mm256_set1_epi32(7)))
            } else {
                zero
            };
            for i in 0..4 {
                let raw = if short { packed } else { window_at(starts) };
                let leading = _mm256_srai_epi32::<31>(_mm256_sll_epi32(
                    info,
                    _mm_cvtsi32_si128(23 - i as i32),
                ));
                let power = _mm256_sllv_epi32(one, widths[i]);
                let mask = _mm256_sub_epi32(power, one);
                let mag = _mm256_or_si256(
                    one,
                    _mm256_or_si256(
                        _mm256_and_si256(raw, mask),
                        _mm256_and_si256(leading, power),
                    ),
                );
                vn[i] = _mm256_and_si256(mag, sig[i]);
                samples[i] = _mm256_and_si256(
                    sig[i],
                    _mm256_or_si256(
                        _mm256_slli_epi32::<31>(raw),
                        _mm256_sll_epi32(
                            _mm256_add_epi32(mag, _mm256_set1_epi32(2)),
                            _mm_cvtsi32_si128(bit_plane - 1),
                        ),
                    ),
                );
                if short {
                    packed = _mm256_srlv_epi32(packed, widths[i]);
                } else {
                    starts = _mm256_add_epi32(starts, widths[i]);
                }
            }
            let left = _mm256_insert_epi32::<0>(
                _mm256_permutevar8x32_epi32(vn[3], _mm256_setr_epi32(0, 0, 1, 2, 3, 4, 5, 6)),
                carry,
            );
            carry = _mm256_extract_epi32::<7>(vn[3]);
            // SAFETY: Eight padded north entries remain for this group.
            unsafe {
                _mm256_storeu_si256(north[q..].as_mut_ptr().cast(), _mm256_or_si256(left, vn[1]));
            }
            for (row, a, b) in [
                (&mut *top, samples[0], samples[2]),
                (&mut *bottom, samples[1], samples[3]),
            ] {
                if PARTIAL && row.is_empty() {
                    continue;
                }
                let cells = &mut row[2 * q..][..cols];
                let output = cells.as_mut_ptr().cast::<i32>();
                if !PARTIAL || cols == 16 {
                    // Store the four groups in row order without exchanging vector halves.
                    // SAFETY: The destination contains sixteen samples.
                    unsafe {
                        let outer = convert(_mm256_unpacklo_epi32(a, b));
                        let inner = convert(_mm256_unpackhi_epi32(a, b));
                        _mm_storeu_si128(output.cast(), _mm256_castsi256_si128(outer));
                        _mm_storeu_si128(output.add(4).cast(), _mm256_castsi256_si128(inner));
                        _mm_storeu_si128(
                            output.add(8).cast(),
                            _mm256_extracti128_si256::<1>(outer),
                        );
                        _mm_storeu_si128(
                            output.add(12).cast(),
                            _mm256_extracti128_si256::<1>(inner),
                        );
                    }
                } else {
                    let [left, right] = pair_order(a, b);
                    let indexes = _mm256_setr_epi32(0, 1, 2, 3, 4, 5, 6, 7);
                    let left_mask = _mm256_cmpgt_epi32(_mm256_set1_epi32(cols as i32), indexes);
                    // SAFETY: Only lanes inside the destination are enabled.
                    unsafe { _mm256_maskstore_epi32(output, left_mask, convert(left)) };
                    if cols > 8 {
                        let right_mask =
                            _mm256_cmpgt_epi32(_mm256_set1_epi32(cols as i32 - 8), indexes);
                        // SAFETY: The second store stays within the same slice.
                        unsafe {
                            _mm256_maskstore_epi32(output.add(8), right_mask, convert(right))
                        };
                    }
                }
            }
        }
        north[full_width / 2] = carry as u32;
    }
    Ok(())
}

fn unstuff_words(data: &[u8], count: usize, words: &mut Vec<u32>) {
    words.clear();
    if count == 0 {
        return;
    }
    #[cfg(target_arch = "x86_64")]
    if std::arch::is_x86_feature_detected!("bmi2") {
        // SAFETY: Runtime dispatch verified BMI2. Inputs are read in bounded groups.
        unsafe { unstuff_words_bmi2(data, count, words) };
        return;
    }
    let mut reader = ForwardSegmentReader::new(data, data.len(), 255);
    for _ in 0..count {
        words.push(reader.fetch(32));
        reader.advance(32);
    }
}

#[cfg(target_arch = "x86_64")]
#[target_feature(enable = "bmi2")]
unsafe fn unstuff_words_bmi2(data: &[u8], count: usize, words: &mut Vec<u32>) {
    let mut pending = 0u64;
    let mut pending_bits = 0u32;
    let mut previous_ff = 0u32;
    let (groups, tail) = data.as_chunks::<8>();
    let mut last = [255; 8];
    last[..tail.len()].copy_from_slice(tail);
    for group in groups.iter().copied().chain(std::iter::once(last)) {
        let word = u64::from_le_bytes(group);
        let ff = _mm_movemask_epi8(_mm_cmpeq_epi8(
            _mm_cvtsi64_si128(word as i64),
            _mm_set1_epi8(-1),
        )) as u32;
        // A byte following 0xff contributes seven bits, including in the fill.
        let omitted = ((ff << 1) | previous_ff) & 255;
        previous_ff = ff >> 7;
        let mask = !_pdep_u64(u64::from(omitted), 0x8080_8080_8080_8080);
        let payload = _pext_u64(word, mask);
        let bits = pending_bits + 64 - omitted.count_ones();
        pending |= payload << pending_bits;
        words.push(pending as u32);
        if bits >= 64 {
            words.push((pending >> 32) as u32);
            pending = if pending_bits == 0 {
                0
            } else {
                payload >> (64 - pending_bits)
            };
            pending_bits = bits - 64;
        } else {
            pending >>= 32;
            pending_bits = bits - 32;
        }
        if words.len() >= count {
            words.truncate(count);
            return;
        }
    }
    // Exhausting the padded group leaves at most 31 real or fill bits.
    words.push((pending | (u64::MAX << pending_bits)) as u32);
    words.resize(count, u32::MAX);
}

#[cfg(all(test, target_arch = "x86_64"))]
#[test]
fn bmi2_unstuff_matches_forward_reader() {
    if !std::arch::is_x86_feature_detected!("bmi2") {
        return;
    }
    let mut random = 1u32;
    let mut actual = Vec::new();
    for length in 0usize..129 {
        for period in [1, 2, 7, 8, 13, 129] {
            let data: Vec<_> = (0..length)
                .map(|i| {
                    random = random.wrapping_mul(1_664_525).wrapping_add(1_013_904_223);
                    if i % period == 0 {
                        255
                    } else {
                        (random >> 24) as u8
                    }
                })
                .collect();
            let mut reader = ForwardSegmentReader::new(&data, data.len(), 255);
            let count = length.div_ceil(4) + 4;
            let expected: Vec<_> = (0..count)
                .map(|_| {
                    let word = reader.fetch(32);
                    reader.advance(32);
                    word
                })
                .collect();
            actual.clear();
            // SAFETY: Runtime dispatch verified BMI2.
            unsafe { unstuff_words_bmi2(&data, count, &mut actual) };
            assert_eq!(actual, expected, "length={length}, period={period}");
        }
    }
}
