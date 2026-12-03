//! AArch64 NEON twins of the AVX2 DCT kernels.
//!
//! Every 256-bit AVX2 register becomes two 128-bit NEON registers: the low
//! lanes and the high lanes. Advanced SIMD is part of the AArch64 baseline, so
//! nothing here is `target_feature`-gated and the crate never probes for it at
//! runtime. The intrinsics themselves stay `unsafe` to call, so every helper
//! records why its operands are valid.

use std::arch::aarch64::*;

use super::{ForwardQuantizer, ZIGZAG};

// Map the eight nonzero flags of each natural-order row to entropy order. This
// mirrors the table in dct_avx2.rs; only one of the two modules is ever built.
static ROW_AC_MASKS: [[u64; 256]; 8] = {
    let mut masks = [[0u64; 256]; 8];
    let mut position = 1;
    while position < ZIGZAG.len() {
        let index = ZIGZAG[position];
        let mut pattern = 0;
        while pattern < 256 {
            if pattern & (1 << (index % 8)) != 0 {
                masks[index / 8][pattern] |= 1 << position;
            }
            pattern += 1;
        }
        position += 1;
    }
    masks
};

/// One AVX2 register's worth of 32-bit lanes, split into its two halves.
#[derive(Clone, Copy)]
struct Lanes(int32x4_t, int32x4_t);

/// One AVX2 register's worth of 16-bit lanes, split into its two halves.
#[derive(Clone, Copy)]
struct Pairs(int16x8_t, int16x8_t);

macro_rules! lanes_binary {
    ($name:ident, $intrinsic:ident) => {
        #[inline]
        fn $name(a: Lanes, b: Lanes) -> Lanes {
            // SAFETY: NEON is part of the AArch64 baseline; both operands are
            // registers.
            unsafe { Lanes($intrinsic(a.0, b.0), $intrinsic(a.1, b.1)) }
        }
    };
}

lanes_binary!(add, vaddq_s32);
lanes_binary!(sub, vsubq_s32);
lanes_binary!(or, vorrq_s32);
lanes_binary!(and, vandq_s32);
lanes_binary!(min, vminq_s32);

#[inline]
fn splat(value: i32) -> Lanes {
    // SAFETY: NEON is part of the AArch64 baseline; the operand is a scalar.
    unsafe { Lanes(vdupq_n_s32(value), vdupq_n_s32(value)) }
}

#[inline]
fn abs(a: Lanes) -> Lanes {
    // SAFETY: NEON is part of the AArch64 baseline; the operand is a register.
    unsafe { Lanes(vabsq_s32(a.0), vabsq_s32(a.1)) }
}

/// `_mm256_mullo_epi32` against a broadcast constant, which cannot overflow the
/// 32-bit lanes any differently from the scalar `wrapping_mul` it mirrors.
#[inline]
fn mul(a: Lanes, constant: i32) -> Lanes {
    // SAFETY: NEON is part of the AArch64 baseline; the operand is a register.
    unsafe { Lanes(vmulq_n_s32(a.0, constant), vmulq_n_s32(a.1, constant)) }
}

/// `_mm256_sll_epi32` / `_mm256_sra_epi32`: a positive count shifts left, a
/// negative count shifts right arithmetically.
#[inline]
fn shift(a: Lanes, count: i32) -> Lanes {
    // SAFETY: NEON is part of the AArch64 baseline; the operands are registers.
    unsafe {
        let count = vdupq_n_s32(count);
        Lanes(vshlq_s32(a.0, count), vshlq_s32(a.1, count))
    }
}

#[inline]
fn any_nonzero(a: Lanes) -> bool {
    // SAFETY: NEON is part of the AArch64 baseline; the operand is a register.
    unsafe { vmaxvq_u32(vreinterpretq_u32_s32(a.0)) | vmaxvq_u32(vreinterpretq_u32_s32(a.1)) != 0 }
}

/// `_mm256_blend_epi16::<0xaa>` after the `<< 16`: lane `i` becomes
/// `(left[i] as i16, right[i] as i16)`, low half first.
#[inline]
fn pair_half(left: int32x4_t, right: int32x4_t) -> int16x8_t {
    // SAFETY: NEON is part of the AArch64 baseline; both operands are registers.
    // Only the low 16 bits of every lane survive, exactly like the AVX2 blend.
    unsafe { vuzp1q_s16(vreinterpretq_s16_s32(left), vreinterpretq_s16_s32(right)) }
}

#[inline]
fn pair(left: Lanes, right: Lanes) -> Pairs {
    Pairs(pair_half(left.0, right.0), pair_half(left.1, right.1))
}

/// One half of `_mm256_madd_epi16`: lane `i` becomes
/// `pair[i] * left + pair[i + 4] * right`, the paired signed 16-bit dot product.
#[inline]
fn madd(pair: int16x8_t, left: i16, right: i16) -> int32x4_t {
    // SAFETY: NEON is part of the AArch64 baseline; the operands are registers.
    // The weights and every input lane fit in 16 bits because of the range
    // check in `inverse_pass`, so the widening multiply is exact.
    unsafe {
        vmlal_high_s16(
            vmull_s16(vget_low_s16(pair), vdup_n_s16(left)),
            pair,
            vdupq_n_s16(right),
        )
    }
}

#[inline]
fn dot(pairs: Pairs, left: i16, right: i16) -> Lanes {
    Lanes(madd(pairs.0, left, right), madd(pairs.1, left, right))
}

#[inline]
fn load_rows(input: &[i32; 64]) -> [Lanes; 8] {
    std::array::from_fn(|row| {
        // SAFETY: Every row holds eight i32 lanes, so both loads stay inside the
        // array; NEON loads carry no alignment requirement.
        unsafe {
            Lanes(
                vld1q_s32(input.as_ptr().add(row * 8)),
                vld1q_s32(input.as_ptr().add(row * 8 + 4)),
            )
        }
    })
}

#[inline]
fn store_rows(rows: [Lanes; 8]) -> [i32; 64] {
    let mut output = [0; 64];
    for (row, lanes) in rows.into_iter().enumerate() {
        // SAFETY: The output has room for eight contiguous i32 lanes per row.
        unsafe {
            vst1q_s32(output.as_mut_ptr().add(row * 8), lanes.0);
            vst1q_s32(output.as_mut_ptr().add(row * 8 + 4), lanes.1);
        }
    }
    output
}

/// A 4x4 transpose of the four 128-bit halves, one AVX2 `_mm256_unpacklo/hi`
/// stage per zip step.
#[inline]
fn transpose4(a: int32x4_t, b: int32x4_t, c: int32x4_t, d: int32x4_t) -> [int32x4_t; 4] {
    // SAFETY: NEON is part of the AArch64 baseline; every operand is a register.
    unsafe {
        let ab_low = vzip1q_s32(a, b);
        let ab_high = vzip2q_s32(a, b);
        let cd_low = vzip1q_s32(c, d);
        let cd_high = vzip2q_s32(c, d);
        [
            vreinterpretq_s32_s64(vzip1q_s64(
                vreinterpretq_s64_s32(ab_low),
                vreinterpretq_s64_s32(cd_low),
            )),
            vreinterpretq_s32_s64(vzip2q_s64(
                vreinterpretq_s64_s32(ab_low),
                vreinterpretq_s64_s32(cd_low),
            )),
            vreinterpretq_s32_s64(vzip1q_s64(
                vreinterpretq_s64_s32(ab_high),
                vreinterpretq_s64_s32(cd_high),
            )),
            vreinterpretq_s32_s64(vzip2q_s64(
                vreinterpretq_s64_s32(ab_high),
                vreinterpretq_s64_s32(cd_high),
            )),
        ]
    }
}

/// The 8x8 transpose of `transpose_i32`: each 128-bit half holds four rows, so
/// transposing the four quadrants is exactly the AVX2 butterfly. The low half
/// of an output row gathers rows 0..3 and the high half rows 4..7, which is why
/// the quadrants pair `a` with `c` and `b` with `d`.
fn transpose_i32([r0, r1, r2, r3, r4, r5, r6, r7]: [Lanes; 8]) -> [Lanes; 8] {
    let [a0, a1, a2, a3] = transpose4(r0.0, r1.0, r2.0, r3.0);
    let [c0, c1, c2, c3] = transpose4(r4.0, r5.0, r6.0, r7.0);
    let [b0, b1, b2, b3] = transpose4(r0.1, r1.1, r2.1, r3.1);
    let [d0, d1, d2, d3] = transpose4(r4.1, r5.1, r6.1, r7.1);
    [
        Lanes(a0, c0),
        Lanes(a1, c1),
        Lanes(a2, c2),
        Lanes(a3, c3),
        Lanes(b0, d0),
        Lanes(b1, d1),
        Lanes(b2, d2),
        Lanes(b3, d3),
    ]
}

/// One half of `_mm256_movemask_ps` on the nonzero test: bits 0..3 flag the
/// nonzero lanes. NEON has no movemask, so narrow the sign of each compare
/// result and add the four shifted bits together.
#[inline]
fn nonzero_lanes(v: int32x4_t) -> u32 {
    // SAFETY: NEON is part of the AArch64 baseline; every operand is a register.
    unsafe {
        let zero = vdupq_n_s32(0);
        let hi = vshrq_n_u32::<31>(vmvnq_u32(vceqq_s32(v, zero)));
        let spread = vshlq_u32(hi, vld1q_s32([0i32, 1, 2, 3].as_ptr()));
        vaddvq_u32(spread)
    }
}

#[inline]
fn nonzero_mask(row: Lanes) -> u8 {
    (nonzero_lanes(row.0) | (nonzero_lanes(row.1) << 4)) as u8
}

/// One half of `quantize_row`: the AVX2 `mul_epu32` pairs the even lanes into
/// 64-bit products, so deinterleave before the widening multiply and shift each
/// pair by its own count.
#[inline]
fn quantize_half(
    coefficient: int32x4_t,
    correction: uint32x4_t,
    reciprocal: uint32x4_t,
    shift: int32x4_t,
) -> int32x4_t {
    // SAFETY: NEON is part of the AArch64 baseline; every operand is a register.
    unsafe {
        let magnitude = vaddq_u32(vreinterpretq_u32_s32(vabsq_s32(coefficient)), correction);
        let shift = vreinterpretq_u32_s32(shift);
        let even = vshlq_u64(
            vmull_u32(
                vuzp1_u32(vget_low_u32(magnitude), vget_high_u32(magnitude)),
                vuzp1_u32(vget_low_u32(reciprocal), vget_high_u32(reciprocal)),
            ),
            vnegq_s64(vreinterpretq_s64_u64(vmovl_u32(vuzp1_u32(
                vget_low_u32(shift),
                vget_high_u32(shift),
            )))),
        );
        let odd = vshlq_u64(
            vmull_u32(
                vuzp2_u32(vget_low_u32(magnitude), vget_high_u32(magnitude)),
                vuzp2_u32(vget_low_u32(reciprocal), vget_high_u32(reciprocal)),
            ),
            vnegq_s64(vreinterpretq_s64_u64(vmovl_u32(vuzp2_u32(
                vget_low_u32(shift),
                vget_high_u32(shift),
            )))),
        );
        let packed = vreinterpretq_s32_u64(vorrq_u64(even, vshlq_n_u64::<32>(odd)));
        let zero = vdupq_n_s32(0);
        let negative = vcltq_s32(coefficient, zero);
        let nonzero = vmvnq_u32(vceqq_s32(coefficient, zero));
        let signed = vbslq_s32(negative, vnegq_s32(packed), packed);
        vshrq_n_s32::<16>(vshlq_n_s32::<16>(vandq_s32(
            signed,
            vreinterpretq_s32_u32(nonzero),
        )))
    }
}

#[inline]
fn quantize_row(coefficient: Lanes, quantizer: &ForwardQuantizer, i: usize) -> Lanes {
    // SAFETY: The caller supplies one of the eight row offsets and every table
    // holds 64 entries, so the loads stay in bounds.
    unsafe {
        Lanes(
            quantize_half(
                coefficient.0,
                vld1q_u32(quantizer.correction.as_ptr().add(i)),
                vld1q_u32(quantizer.reciprocal.as_ptr().add(i)),
                vld1q_s32(quantizer.shift.as_ptr().add(i)),
            ),
            quantize_half(
                coefficient.1,
                vld1q_u32(quantizer.correction.as_ptr().add(i + 4)),
                vld1q_u32(quantizer.reciprocal.as_ptr().add(i + 4)),
                vld1q_s32(quantizer.shift.as_ptr().add(i + 4)),
            ),
        )
    }
}

fn forward_lanes<const FIRST: bool>(registers: [Lanes; 8], pass1_bits: i32) -> [Lanes; 8] {
    let [s0, s1, s2, s3, s4, s5, s6, s7] = registers;
    let descale = |value: Lanes, bits: i32| shift(add(value, splat(1 << (bits - 1))), -bits);
    let even = |v: Lanes| {
        if FIRST {
            shift(v, pass1_bits)
        } else {
            descale(v, pass1_bits)
        }
    };
    let odd_shift = if FIRST {
        13 - pass1_bits
    } else {
        13 + pass1_bits
    };
    let odd = |v: Lanes| descale(v, odd_shift);

    let tmp0 = add(s0, s7);
    let tmp7 = sub(s0, s7);
    let tmp1 = add(s1, s6);
    let tmp6 = sub(s1, s6);
    let tmp2 = add(s2, s5);
    let tmp5 = sub(s2, s5);
    let tmp3 = add(s3, s4);
    let tmp4 = sub(s3, s4);
    let tmp10 = add(tmp0, tmp3);
    let tmp13 = sub(tmp0, tmp3);
    let tmp11 = add(tmp1, tmp2);
    let tmp12 = sub(tmp1, tmp2);
    let z1 = mul(add(tmp12, tmp13), 4433);
    let even2 = odd(add(z1, mul(tmp13, 6270)));
    let even6 = odd(add(z1, mul(tmp12, -15137)));

    let z1 = mul(add(tmp4, tmp7), -7373);
    let z2 = mul(add(tmp5, tmp6), -20995);
    let z3 = add(tmp4, tmp6);
    let z4 = add(tmp5, tmp7);
    let z5 = mul(add(z3, z4), 9633);
    let z3 = add(mul(z3, -16069), z5);
    let z4 = add(mul(z4, -3196), z5);
    [
        even(add(tmp10, tmp11)),
        odd(add(add(mul(tmp7, 12299), z1), z4)),
        even2,
        odd(add(add(mul(tmp6, 25172), z2), z3)),
        even(sub(tmp10, tmp11)),
        odd(add(add(mul(tmp5, 16819), z2), z4)),
        even6,
        odd(add(add(mul(tmp4, 2446), z1), z3)),
    ]
}

#[inline]
fn forward_rows(input: &[i32; 64], precision: u8) -> [Lanes; 8] {
    let rows = load_rows(input);
    let pass1_bits = if precision == 8 { 2 } else { 1 };
    let columns = forward_lanes::<true>(transpose_i32(rows), pass1_bits);
    forward_lanes::<false>(transpose_i32(columns), pass1_bits)
}

/// Test-only twin of `ForwardQuantizer::quantize`; `unsafe` matches the AVX2
/// module, whose `target_feature` makes it so.
#[cfg(test)]
pub(super) unsafe fn quantize(input: &[i32; 64], quantizer: &ForwardQuantizer) -> [i32; 64] {
    let mut rows = load_rows(input);
    for (i, row) in rows.iter_mut().enumerate() {
        *row = quantize_row(*row, quantizer, i * 8);
    }
    store_rows(rows)
}

/// Test-only twin of `islow_forward`; `unsafe` matches the AVX2 module.
#[cfg(test)]
pub(super) unsafe fn forward(input: &[i32; 64], precision: u8) -> [i32; 64] {
    store_rows(forward_rows(input, precision))
}

/// `unsafe` matches the AVX2 module, whose `target_feature` makes it so.
pub(super) unsafe fn forward_quantized(
    input: &[i32; 64],
    precision: u8,
    quantizer: &ForwardQuantizer,
) -> ([i32; 64], u64) {
    let mut rows = forward_rows(input, precision);
    let mut nonzero = 0;
    for (i, row) in rows.iter_mut().enumerate() {
        *row = quantize_row(*row, quantizer, i * 8);
        nonzero |= ROW_AC_MASKS[i][usize::from(nonzero_mask(*row))];
    }
    (store_rows(rows), nonzero)
}

#[inline]
fn inverse_block<const N: usize, const FIRST: i32, const LAST: i32>(
    rows: [Lanes; 8],
) -> Option<[Lanes; 8]> {
    let vertical = inverse_pass::<N, FIRST>(rows)?;
    let horizontal = inverse_pass::<N, LAST>(transpose_i32(vertical))?;
    Some(transpose_i32(horizontal))
}

#[inline]
fn inverse_pass<const N: usize, const SHIFT: i32>(v: [Lanes; 8]) -> Option<[Lanes; 8]> {
    // With |DC| < 65536 and each |AC| < 16384, the DC term is below
    // 2^29 and the other seven output weights are at most 11364.
    let mut ac = splat(0);
    for value in &v[1..N] {
        ac = or(ac, abs(*value));
    }
    let wide = or(and(ac, splat(!16383)), and(abs(v[0]), splat(!65535)));
    if any_nonzero(wide) {
        return None;
    }
    let zero = splat(0);
    let coefficient = |i: usize| if i < N { v[i] } else { zero };
    let sum = shift(add(coefficient(0), coefficient(4)), 13);
    let difference = shift(sub(coefficient(0), coefficient(4)), 13);
    let bf = pair(coefficient(2), coefficient(6));
    let outer = dot(bf, 10703, 4433);
    let inner = dot(bf, 4433, -10704);
    let even = [
        add(sum, outer),
        add(difference, inner),
        sub(difference, inner),
        sub(sum, outer),
    ];
    // Fold the ISLOW odd rotations into integer dot products. Keeping their
    // exact integer weights preserves the rounding of both transform passes.
    let ac = pair(coefficient(1), coefficient(3));
    let eg = pair(coefficient(5), coefficient(7));
    let odd = [
        add(dot(ac, 11363, 9633), dot(eg, 6437, 2260)),
        add(dot(ac, 9633, -2259), dot(eg, -11362, -6436)),
        add(dot(ac, 6437, -11362), dot(eg, 2261, 9633)),
        add(dot(ac, 2260, -6436), dot(eg, 9633, -11363)),
    ];
    let rounded = even.map(|value| add(value, splat(1 << (SHIFT - 1))));
    Some(std::array::from_fn(|i| {
        if i < 4 {
            shift(add(rounded[i], odd[i]), -SHIFT)
        } else {
            shift(sub(rounded[7 - i], odd[7 - i]), -SHIFT)
        }
    }))
}

/// `unsafe` matches the AVX2 module, whose `target_feature` makes it so.
pub(super) unsafe fn inverse<T: super::DecodedSample>(
    input: &[i32; 64],
    pass_bits: i32,
    count: usize,
    precision: u8,
    output: &mut super::BlockOutput<'_, T>,
) -> bool {
    let rows = load_rows(input);
    let Some(rows) = (match (pass_bits, count) {
        (2, 0..=3) => inverse_block::<2, 11, 18>(rows),
        (2, 4..=10) => inverse_block::<4, 11, 18>(rows),
        (2, _) => inverse_block::<8, 11, 18>(rows),
        (_, 0..=3) => inverse_block::<2, 12, 17>(rows),
        (_, 4..=10) => inverse_block::<4, 12, 17>(rows),
        _ => inverse_block::<8, 12, 17>(rows),
    }) else {
        return false;
    };
    let center = splat(1 << (precision - 1));
    let max = splat((1 << precision) - 1);
    for (y, row) in rows.into_iter().enumerate() {
        let row = min(add(row, center), max);
        // SAFETY: NEON is part of the AArch64 baseline; the pack is a pure
        // register operation that saturates exactly like `_mm_packus_epi32`.
        let row = unsafe { vcombine_u16(vqmovun_s32(row.0), vqmovun_s32(row.1)) };
        // SAFETY: BlockOutput validates eight writable samples in all eight rows.
        unsafe {
            T::store_row_neon(output.samples.as_mut_ptr().add(y * output.stride), row);
        }
    }
    true
}

#[cfg(test)]
#[cfg(target_arch = "aarch64")]
mod tests {
    use super::super::{
        ac_mask, inverse as inverse_neutral, inverse_scalar, islow_forward_scalar, scaled_table,
        BlockOutput, LUMA_Q, MAX_QUANTIZATION,
    };
    use super::*;

    /// A deterministic LCG, so every vector here is reproducible on the arm64 CI
    /// runner without an external crate.
    struct Lcg(u32);

    impl Lcg {
        fn next(&mut self) -> u32 {
            self.0 = self.0.wrapping_mul(1_664_525).wrapping_add(1_013_904_223);
            self.0
        }
    }

    fn pass_bits(precision: u8) -> i32 {
        if precision == 8 {
            2
        } else {
            1
        }
    }

    /// The level shift and clamp the decoder applies to `inverse`'s output.
    fn scalar_inverse(input: &[i32; 64], precision: u8, count: usize) -> [u16; 64] {
        let center = 1 << (precision - 1);
        inverse_scalar(input, pass_bits(precision), count)
            .map(|value| value.saturating_add(center).clamp(0, 2 * center - 1) as u16)
    }

    /// The decode path hands `inverse` a coefficient block whose entries beyond
    /// the first `count` zigzag positions are already zero.
    fn truncate(input: &[i32; 64], count: usize) -> [i32; 64] {
        let mut truncated = *input;
        for &index in &ZIGZAG[count..] {
            truncated[index] = 0;
        }
        truncated
    }

    fn random_block(lcg: &mut Lcg, bound: i32) -> [i32; 64] {
        let span = 2 * bound as u32 + 1;
        std::array::from_fn(|_| (lcg.next() % span) as i32 - bound)
    }

    /// Asserts the hard contract: an accepted block is byte-exact against the
    /// scalar kernel, and a declined block falls back to the same scalar
    /// samples through the arch-neutral dispatcher.
    fn check_inverse(input: &[i32; 64], precision: u8, count: usize) -> bool {
        let expected = scalar_inverse(input, precision, count);
        let mut actual = [0u16; 64];
        let accepted = unsafe {
            inverse(
                input,
                pass_bits(precision),
                count,
                precision,
                &mut BlockOutput::new(&mut actual, 8),
            )
        };
        if accepted {
            assert_eq!(actual, expected, "precision {precision} count {count}");
        } else {
            let mut fallback = [0u16; 64];
            inverse_neutral(
                input,
                precision,
                count,
                &mut BlockOutput::new(&mut fallback, 8),
            );
            assert_eq!(
                fallback, expected,
                "fallback, precision {precision} count {count}"
            );
        }
        accepted
    }

    #[test]
    fn inverse_matches_the_scalar_kernel_for_every_count_category() {
        for precision in [8u8, 12] {
            // Every output lane weighs at most 61213, so coefficients below
            // 500 (8-bit) and 1000 (12-bit) always clear the range check.
            let bound = if precision == 8 { 500 } else { 1000 };
            let mut lcg = Lcg(0x1234_5678);
            for _ in 0..32 {
                let input = random_block(&mut lcg, bound);
                for count in [0usize, 1, 2, 3, 4, 7, 10, 11, 63, 64] {
                    let truncated = truncate(&input, count);
                    assert!(
                        check_inverse(&truncated, precision, count),
                        "precision {precision} count {count} should decode"
                    );
                }
            }
        }
    }

    #[test]
    fn inverse_stays_byte_exact_across_the_whole_coefficient_range() {
        for precision in [8u8, 12] {
            let mut lcg = Lcg(0x5eed_1234);
            for _ in 0..64 {
                // DC up to the check's bound, AC up to its own; whether the
                // kernel accepts or declines, the samples must not move.
                let input: [i32; 64] = std::array::from_fn(|i| {
                    let bound = if i % 8 == 0 { 65_535 } else { 16_383 };
                    (lcg.next() % (2 * bound as u32 + 1)) as i32 - bound
                });
                for count in [3usize, 10, 64] {
                    check_inverse(&truncate(&input, count), precision, count);
                }
            }
        }
    }

    #[test]
    fn inverse_declines_coefficients_beyond_the_range_check() {
        for precision in [8u8, 12] {
            for index in [1usize, 8, 48, 63] {
                for value in [16_384, -16_384, 32_767] {
                    let mut input = [0i32; 64];
                    input[index] = value;
                    assert!(
                        !check_inverse(&input, precision, 64),
                        "index {index} value {value} should be declined"
                    );
                }
            }
            for value in [65_536, -65_536, i32::MAX, i32::MIN] {
                let mut input = [0i32; 64];
                input[0] = value;
                assert!(
                    !check_inverse(&input, precision, 64),
                    "DC {value} should be declined"
                );
            }
            assert!(!check_inverse(&[i32::MAX; 64], precision, 64));
        }
    }

    #[test]
    fn inverse_decodes_dc_only_blocks_across_the_accepted_dc_range() {
        for precision in [8u8, 12] {
            // The second pass checks the DC column against 65536, and a DC-only
            // block scales it by four (8-bit) or two (12-bit).
            for dc in [16_383, -16_383, 8_192, -4_096, 4, 0] {
                let mut input = [0i32; 64];
                input[0] = dc;
                assert!(check_inverse(&input, precision, 64), "DC {dc}");
            }
        }
    }

    #[test]
    fn inverse_handles_all_zero_and_all_maximum_blocks() {
        for precision in [8u8, 12] {
            let center = 1 << (precision - 1);
            assert!(check_inverse(&[0; 64], precision, 64));
            assert_eq!(scalar_inverse(&[0; 64], precision, 64), [center as u16; 64]);
            assert!(!check_inverse(&[i32::MAX; 64], precision, 64));
            assert!(!check_inverse(&[i32::MIN; 64], precision, 64));
            assert!(!check_inverse(&[16_383; 64], precision, 64));
            assert!(!check_inverse(&[-16_383; 64], precision, 64));
        }
    }

    #[test]
    fn forward_matches_the_scalar_kernel_for_random_blocks() {
        for precision in [8u8, 12] {
            let midpoint = 1 << (precision - 1);
            let mut lcg = Lcg(0x0bad_f00d);
            for _ in 0..64 {
                let block: [i32; 64] = std::array::from_fn(|_| {
                    ((lcg.next() >> 8) as i32 & (2 * midpoint - 1)) - midpoint
                });
                assert_eq!(
                    unsafe { forward(&block, precision) },
                    islow_forward_scalar(&block, precision),
                    "precision {precision}"
                );
            }
        }
    }

    #[test]
    fn forward_quantized_matches_scalar_coefficients_and_ac_mask() {
        let tables = [
            scaled_table(&LUMA_Q, 40, MAX_QUANTIZATION),
            scaled_table(&LUMA_Q, 90, 255),
            scaled_table(&LUMA_Q, 1, MAX_QUANTIZATION),
        ];
        for table in tables {
            for precision in [8u8, 12] {
                let quantizer = ForwardQuantizer::new(&table, precision);
                let midpoint = 1 << (precision - 1);
                let mut lcg = Lcg(0xfeed_face);
                for _ in 0..48 {
                    let block: [i32; 64] = std::array::from_fn(|_| {
                        ((lcg.next() >> 8) as i32 & (2 * midpoint - 1)) - midpoint
                    });
                    let (coefficients, nonzero) =
                        unsafe { forward_quantized(&block, precision, &quantizer) };
                    let reference = islow_forward_scalar(&block, precision);
                    let expected: [i32; 64] =
                        std::array::from_fn(|i| quantizer.quantize_one(i, reference[i]));
                    assert_eq!(
                        coefficients, expected,
                        "precision {precision} table {table:?}"
                    );
                    assert_eq!(
                        nonzero,
                        ac_mask(&expected),
                        "precision {precision} table {table:?}"
                    );
                }
            }
        }
    }

    #[test]
    fn quantize_matches_scalar_for_random_coefficients() {
        for precision in [8u8, 12] {
            let table = [3u16; 64];
            let quantizer = ForwardQuantizer::new(&table, precision);
            let mut lcg = Lcg(0x01ce_5eed);
            for _ in 0..64 {
                let coefficients: [i32; 64] = std::array::from_fn(|_| lcg.next() as i32);
                let expected: [i32; 64] =
                    std::array::from_fn(|i| quantizer.quantize_one(i, coefficients[i]));
                assert_eq!(
                    unsafe { quantize(&coefficients, &quantizer) },
                    expected,
                    "precision {precision}"
                );
            }
        }
    }
}
