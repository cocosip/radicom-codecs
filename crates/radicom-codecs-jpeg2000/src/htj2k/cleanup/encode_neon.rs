//! Eight independent cleanup quads per vector pair, in codestream order.
//!
//! NEON twin of `encode_avx2.rs`. Each `__m256i` lane group of the x86 kernel
//! becomes the low and high 128-bit halves of a [`V8`] here, so the emitted
//! MagSgn, MEL and VLC streams are the same bytes.

use super::*;
use std::arch::aarch64::*;
use std::sync::OnceLock;

/// One 256-bit lane group as its low and high NEON halves, in lane order.
type V8 = [uint32x4_t; 2];

#[inline(always)]
unsafe fn signed(value: uint32x4_t) -> int32x4_t {
    vreinterpretq_s32_u32(value)
}

#[inline(always)]
unsafe fn unsigned(value: int32x4_t) -> uint32x4_t {
    vreinterpretq_u32_s32(value)
}

#[inline(always)]
unsafe fn splat(value: i32) -> V8 {
    let lanes = vdupq_n_u32(value as u32);
    [lanes, lanes]
}

#[inline(always)]
unsafe fn and(a: V8, b: V8) -> V8 {
    [vandq_u32(a[0], b[0]), vandq_u32(a[1], b[1])]
}

/// `a & !b`, the `andnot` of the x86 kernel.
#[inline(always)]
unsafe fn andnot(a: V8, b: V8) -> V8 {
    [vbicq_u32(b[0], a[0]), vbicq_u32(b[1], a[1])]
}

#[inline(always)]
unsafe fn or(a: V8, b: V8) -> V8 {
    [vorrq_u32(a[0], b[0]), vorrq_u32(a[1], b[1])]
}

#[inline(always)]
unsafe fn add(a: V8, b: V8) -> V8 {
    [vaddq_u32(a[0], b[0]), vaddq_u32(a[1], b[1])]
}

#[inline(always)]
unsafe fn sub(a: V8, b: V8) -> V8 {
    [vsubq_u32(a[0], b[0]), vsubq_u32(a[1], b[1])]
}

#[inline(always)]
unsafe fn signed_max(a: V8, b: V8) -> V8 {
    [
        unsigned(vmaxq_s32(signed(a[0]), signed(b[0]))),
        unsigned(vmaxq_s32(signed(a[1]), signed(b[1]))),
    ]
}

#[inline(always)]
unsafe fn equal(a: V8, b: V8) -> V8 {
    [vceqq_u32(a[0], b[0]), vceqq_u32(a[1], b[1])]
}

#[inline(always)]
unsafe fn greater(a: V8, b: V8) -> V8 {
    [
        vcgtq_s32(signed(a[0]), signed(b[0])),
        vcgtq_s32(signed(a[1]), signed(b[1])),
    ]
}

/// Logical right shift by a constant.
#[inline(always)]
unsafe fn shr<const N: i32>(value: V8) -> V8 {
    [vshrq_n_u32::<N>(value[0]), vshrq_n_u32::<N>(value[1])]
}

/// Left shift by a constant.
#[inline(always)]
unsafe fn shl<const N: i32>(value: V8) -> V8 {
    [vshlq_n_u32::<N>(value[0]), vshlq_n_u32::<N>(value[1])]
}

/// Logical right shift by a scalar count.
#[inline(always)]
unsafe fn shr_by(value: V8, count: i32) -> V8 {
    let counts = vdupq_n_s32(-count);
    shlv(value, [unsigned(counts), unsigned(counts)])
}

/// Left shift by a scalar count.
#[inline(always)]
unsafe fn shl_by(value: V8, count: i32) -> V8 {
    let counts = vdupq_n_s32(count);
    shlv(value, [unsigned(counts), unsigned(counts)])
}

/// Left shift by a per-lane count; lanes shifted out become zero.
#[inline(always)]
unsafe fn shlv(value: V8, counts: V8) -> V8 {
    [
        vshlq_u32(value[0], signed(counts[0])),
        vshlq_u32(value[1], signed(counts[1])),
    ]
}

/// Exponent fields of the integer-to-float conversion, the x86 kernel's
/// branchless `floor(log2(value)) + 1` for positive lanes.
#[inline(always)]
unsafe fn float_bits(value: V8) -> V8 {
    [
        vreinterpretq_u32_f32(vcvtq_f32_s32(signed(value[0]))),
        vreinterpretq_u32_f32(vcvtq_f32_s32(signed(value[1]))),
    ]
}

#[inline(always)]
unsafe fn insert_first(value: V8, lane: i32) -> V8 {
    [
        unsigned(vsetq_lane_s32::<0>(lane, signed(value[0]))),
        value[1],
    ]
}

/// True when any lane is nonzero.
#[inline(always)]
unsafe fn any_lane(value: V8) -> bool {
    vmaxvq_u32(vorrq_u32(value[0], value[1])) != 0
}

/// The sign bit of every lane as a bit mask, the twin of `_mm256_movemask_ps`.
#[inline(always)]
unsafe fn sign_mask(value: V8) -> u16 {
    let mut mask = 0u16;
    for (index, lane) in lanes(value).into_iter().enumerate() {
        mask |= ((lane >> 31) as u16) << index;
    }
    mask
}

#[inline(always)]
unsafe fn lanes(value: V8) -> [u32; 8] {
    let mut out = [0u32; 8];
    vst1q_u32(out.as_mut_ptr(), value[0]);
    vst1q_u32(out.as_mut_ptr().add(4), value[1]);
    out
}

#[inline(always)]
unsafe fn load_signed8(row: &[i32], offset: usize) -> V8 {
    let base = row.as_ptr().add(offset);
    [unsigned(vld1q_s32(base)), unsigned(vld1q_s32(base.add(4)))]
}

#[inline(always)]
unsafe fn store_signed8(row: &mut [i32], offset: usize, value: V8) {
    let base = row.as_mut_ptr().add(offset);
    vst1q_s32(base, signed(value[0]));
    vst1q_s32(base.add(4), signed(value[1]));
}

/// The eight even or odd columns of a sixteen-sample row, as `columns` does.
unsafe fn columns(row: &[i32; 16]) -> [V8; 2] {
    // SAFETY: Both loads read eight samples of the sixteen-entry array.
    let first = vld2q_s32(row.as_ptr());
    let second = vld2q_s32(row.as_ptr().add(8));
    [
        [unsigned(first.0), unsigned(second.0)],
        [unsigned(first.1), unsigned(second.1)],
    ]
}

unsafe fn edge_columns(row: &[i32]) -> [V8; 2] {
    if let Ok(full) = row.try_into() {
        return columns(full);
    }
    let mut padded = [0; 16];
    padded[..row.len()].copy_from_slice(row);
    columns(&padded)
}

/// Shifts the lanes toward the high lanes, seeding the first lane with `carry`.
unsafe fn previous(value: V8, carry: i32) -> V8 {
    [
        unsigned(vsetq_lane_s32::<0>(
            carry,
            vextq_s32::<3>(signed(value[0]), signed(value[0])),
        )),
        unsigned(vextq_s32::<3>(signed(value[0]), signed(value[1]))),
    ]
}

/// Gathers `table[index]` for all eight lanes; AArch64 has no gather.
unsafe fn gather_i32(table: &[i32], index: V8) -> V8 {
    let mut slots = [0i32; 8];
    vst1q_s32(slots.as_mut_ptr(), signed(index[0]));
    vst1q_s32(slots.as_mut_ptr().add(4), signed(index[1]));
    let mut values = [0i32; 8];
    for (value, slot) in values.iter_mut().zip(slots) {
        *value = table[slot as usize];
    }
    [
        unsigned(vld1q_s32(values.as_ptr())),
        unsigned(vld1q_s32(values.as_ptr().add(4))),
    ]
}

const fn widen_table(table: &[u16; 2048]) -> [i32; 2048] {
    let mut wide = [0; 2048];
    let mut i = 0;
    while i < wide.len() {
        wide[i] = table[i] as i32;
        i += 1;
    }
    wide
}

fn gather_table(first: bool) -> &'static [i32; 2048] {
    static INITIAL: [i32; 2048] = widen_table(&ENC_VLC_INITIAL);
    static LATER: [i32; 2048] = widen_table(&ENC_VLC_LATER);
    if first {
        &INITIAL
    } else {
        &LATER
    }
}

// A positive cleanup bit plane leaves at most 31 magnitude bits, so both
// offsets in a quad pair fit in five bits. Pack the UVLC word and its length.
fn pair_codes(initial: bool) -> &'static [u32; 1024] {
    static FIRST: OnceLock<[u32; 1024]> = OnceLock::new();
    static LATER: OnceLock<[u32; 1024]> = OnceLock::new();
    let storage = if initial { &FIRST } else { &LATER };
    storage.get_or_init(|| {
        std::array::from_fn(|i| {
            let (a, b) = ((i & 31) as i32, (i >> 5) as i32);
            let (bits, len) = if initial {
                initial_uvlc_code(a, b)
            } else {
                uvlc_code(a, b)
            }
            .expect("five-bit cleanup offsets always have a UVLC code");
            bits | (len << 16)
        })
    })
}

unsafe fn encode_empty_contexts(
    ctx: V8,
    valid: usize,
    table: &[i32],
    mel: &mut MelWriter,
    vlc: &mut ReverseVlcWriter,
) {
    let mut live = u32::from(sign_mask(greater(ctx, splat(0)))) & ((1 << valid) - 1);
    mel.encode_zeros(valid as u32 - live.count_ones());
    if live == 0 {
        return;
    }
    let contexts = lanes(ctx);
    let (mut bits, mut length) = (0u32, 0u32);
    while live != 0 {
        let lane = live.trailing_zeros() as usize;
        live &= live - 1;
        let tuple = table[(contexts[lane] << 8) as usize] as u32;
        bits |= (tuple >> 8) << length;
        length += (tuple >> 4) & 7;
        // Leave room for the next VLC, which can occupy up to seven bits.
        if length > 25 {
            vlc.encode(bits, length);
            (bits, length) = (0, 0);
        }
    }
    if length != 0 {
        vlc.encode(bits, length);
    }
}

/// Emits the MagSgn words of both quads in each pair when neither spans more
/// than 32 bits; returns false when the caller must spill to single words.
unsafe fn encode_short_pairs(
    ms: &mut MagSgnWriter,
    packed: [V8; 2],
    lengths: [V8; 2],
    valid: usize,
) -> bool {
    let quad_lengths = add(lengths[0], lengths[1]);
    if any_lane(greater(quad_lengths, splat(32))) {
        return false;
    }
    // Each 64-bit lane holds two consecutive quads in codestream order.
    let joined = or(packed[0], shlv(packed[1], lengths[0]));
    let low_mask = vdupq_n_u64(0xffff_ffff);
    let pair = |quad_lengths: uint64x2_t, joined: uint64x2_t| {
        let low_width = vandq_u64(quad_lengths, low_mask);
        let pair_lengths = vaddq_u64(low_width, vshrq_n_u64::<32>(quad_lengths));
        let pair_words = vorrq_u64(
            vandq_u64(joined, low_mask),
            vshlq_u64(vshrq_n_u64::<32>(joined), vreinterpretq_s64_u64(low_width)),
        );
        (pair_lengths, pair_words)
    };
    let (lengths_low, words_low) = pair(
        vreinterpretq_u64_u32(quad_lengths[0]),
        vreinterpretq_u64_u32(joined[0]),
    );
    let (lengths_high, words_high) = pair(
        vreinterpretq_u64_u32(quad_lengths[1]),
        vreinterpretq_u64_u32(joined[1]),
    );
    let mut pair_lengths = [0u64; 4];
    let mut pair_words = [0u64; 4];
    vst1q_u64(pair_lengths.as_mut_ptr(), lengths_low);
    vst1q_u64(pair_lengths.as_mut_ptr().add(2), lengths_high);
    vst1q_u64(pair_words.as_mut_ptr(), words_low);
    vst1q_u64(pair_words.as_mut_ptr().add(2), words_high);
    for (word, length) in pair_words
        .into_iter()
        .zip(pair_lengths)
        .take(valid.div_ceil(2))
    {
        if length != 0 {
            ms.encode_pair(word, length as u32);
        }
    }
    true
}

pub(super) unsafe fn encode_rows(
    coefficients: &[i32],
    width: usize,
    bit_plane: i32,
    mel: &mut MelWriter,
    vlc: &mut ReverseVlcWriter,
    ms: &mut MagSgnWriter,
) {
    // The input is already a tightly packed sign-magnitude block.
    unsafe {
        encode_block_rows::<false, false>(
            coefficients,
            width,
            coefficients.len() / width,
            width,
            0,
            1.0,
            bit_plane,
            mel,
            vlc,
            ms,
        )
    };
}

#[allow(clippy::too_many_arguments)]
pub(super) unsafe fn encode_block_rows<const REVERSIBLE: bool, const QUANTIZE: bool>(
    coefficients: &[i32],
    width: usize,
    height: usize,
    stride: usize,
    align: u32,
    delta_inv: f32,
    bit_plane: i32,
    mel: &mut MelWriter,
    vlc: &mut ReverseVlcWriter,
    ms: &mut MagSgnWriter,
) -> bool {
    // SAFETY: Every load and store stays inside the caller's validated rows;
    // partial groups are padded before any vector load.
    unsafe {
        let zero = splat(0);
        let one = splat(1);
        let significant_mask = splat(i32::MAX & (-1i32 << bit_plane));
        // At each quad boundary keep the larger of its two neighboring bottom exponents.
        let padded_quads = width.div_ceil(16) * 8;
        // The encoder's standard 64-column block needs 33 boundary exponents.
        let mut local = [0i32; 33];
        let mut wide;
        let north = if padded_quads < local.len() {
            &mut local[..padded_quads + 1]
        } else {
            wide = vec![0; padded_quads + 1];
            &mut wide[..]
        };
        let mut any = zero;
        let sign = splat(i32::MIN);
        let scale = vdupq_n_f32(delta_inv);
        for y in 0..height.div_ceil(2) {
            let table = gather_table(y == 0);
            let uvlc = pair_codes(y == 0);
            let row = 2 * y;
            let top = &coefficients[row * stride..][..width];
            let bottom = if row + 1 < height {
                &coefficients[(row + 1) * stride..][..width]
            } else {
                &[]
            };
            let mut left_rho = 0;
            let mut left_exp = 0;
            for (group, t) in top.chunks(16).enumerate() {
                let valid = t.len().div_ceil(2);
                let [t0, t1] = edge_columns(t);
                let [b0, b1] = edge_columns(
                    bottom
                        .get(group * 16..group * 16 + t.len())
                        .unwrap_or_default(),
                );
                let [t0, b0, t1, b1] = if REVERSIBLE {
                    [t0, b0, t1, b1].map(|value| {
                        any = or(any, value);
                        or(
                            shl_by(
                                [
                                    unsigned(vabsq_s32(signed(value[0]))),
                                    unsigned(vabsq_s32(signed(value[1]))),
                                ],
                                align as i32,
                            ),
                            and(value, sign),
                        )
                    })
                } else if QUANTIZE {
                    [t0, b0, t1, b1].map(|word| {
                        [
                            unsigned(super::super::quant::neon::quantize_lanes::<true>(
                                vreinterpretq_f32_u32(word[0]),
                                scale,
                            )),
                            unsigned(super::super::quant::neon::quantize_lanes::<true>(
                                vreinterpretq_f32_u32(word[1]),
                                scale,
                            )),
                        ]
                    })
                } else {
                    [t0, b0, t1, b1]
                };
                let base = group * 8;
                let samples = or(or(t0, t1), or(b0, b1));
                if !any_lane(and(samples, significant_mask)) {
                    // A group below the coded bit-plane has no UVLC or MagSgn bits.
                    // Its neighbors still determine which quads emit MEL or VLC.
                    let ctx = if y == 0 {
                        insert_first(zero, (left_rho >> 1) | (left_rho & 1))
                    } else {
                        // SAFETY: These two overlapping loads fit the nine boundary entries.
                        let (a, b) = (load_signed8(north, base), load_signed8(north, base + 1));
                        let above = and(greater(a, zero), one);
                        let right = and(greater(b, zero), splat(4));
                        let left = insert_first(zero, if left_rho > 3 { 2 } else { 0 });
                        or(or(above, right), left)
                    };
                    encode_empty_contexts(ctx, valid, table, mel, vlc);
                    // Only the preceding group's last bottom sample can affect the new
                    // boundary.
                    // SAFETY: The boundary slice holds nine entries.
                    store_signed8(north, base, insert_first(zero, left_exp));
                    left_rho = 0;
                    left_exp = 0;
                    continue;
                }
                if QUANTIZE {
                    any = one;
                }
                let mut exponents = [zero; 4];
                let mut codes = [zero; 4];
                let mut rho = zero;
                for (i, sample) in [t0, b0, t1, b1].into_iter().enumerate() {
                    let value = andnot(one, shr_by(add(sample, sample), bit_plane));
                    codes[i] = or(sub(value, splat(2)), shr::<31>(sample));
                    let magnitude = signed_max(zero, sub(value, one));
                    let small = equal(shr::<24>(magnitude), zero);
                    let exact = and(magnitude, or(small, splat(!255)));
                    exponents[i] = signed_max(zero, sub(shr::<23>(float_bits(exact)), splat(126)));
                    rho = or(rho, and(greater(value, zero), splat(1 << i)));
                }
                let left = previous(rho, left_rho);
                left_rho = vgetq_lane_s32::<3>(signed(rho[1]));
                let (ctx, kappa) = if y == 0 {
                    (or(shr::<1>(left), and(left, one)), one)
                } else {
                    // SAFETY: north has one extra entry beyond the last complete group.
                    let (a, b) = (load_signed8(north, base), load_signed8(north, base + 1));
                    let ctx = or(
                        and(one, greater(a, zero)),
                        or(
                            and(splat(2), greater(left, splat(3))),
                            and(splat(4), greater(b, zero)),
                        ),
                    );
                    let multiple = greater(and(rho, sub(rho, one)), zero);
                    let predicted = sub(signed_max(a, b), one);
                    (ctx, signed_max(one, and(multiple, predicted)))
                };
                let boundary = signed_max(previous(exponents[3], left_exp), exponents[1]);
                left_exp = vgetq_lane_s32::<3>(signed(exponents[3][1]));
                // SAFETY: Eight boundary entries correspond to the eight complete quads.
                store_signed8(north, base, boundary);
                let high = signed_max(
                    signed_max(exponents[0], exponents[1]),
                    signed_max(exponents[2], exponents[3]),
                );
                let u = signed_max(kappa, high);
                let mut eps = zero;
                for (i, e) in exponents.into_iter().enumerate() {
                    eps = or(eps, and(equal(e, high), splat(1 << i)));
                }
                eps = and(eps, greater(high, kappa));
                let index = or(shl::<8>(ctx), or(shl::<4>(rho), eps));
                // SAFETY: ctx is three bits, rho and eps are four bits, giving indices
                // 0..2048.
                let tuples = gather_i32(table, index);
                let mut packed = [zero; 2];
                let mut lengths = [zero; 2];
                let mut fields = [zero; 4];
                let mut widths = [zero; 4];
                for i in 0..4usize {
                    let embed = and(one, shr_by(tuples, i as i32));
                    let sig = greater(and(rho, splat(1 << i)), zero);
                    let bits = and(sig, sub(u, embed));
                    let field = and(codes[i], sub(shlv(one, bits), one));
                    fields[i] = field;
                    widths[i] = bits;
                    packed[i / 2] = or(packed[i / 2], shlv(field, lengths[i / 2]));
                    lengths[i / 2] = add(lengths[i / 2], bits);
                }
                if !encode_short_pairs(ms, packed, lengths, valid) {
                    let overwide =
                        sign_mask(greater(signed_max(lengths[0], lengths[1]), splat(32)));
                    let words = [lanes(packed[0]), lanes(packed[1])];
                    let lens = [lanes(lengths[0]), lanes(lengths[1])];
                    for j in 0..valid {
                        if overwide & (1 << j) != 0 {
                            for (field, width) in fields.into_iter().zip(widths) {
                                ms.encode(lanes(field)[j], lanes(width)[j]);
                            }
                        } else {
                            let bits =
                                u64::from(words[0][j]) | (u64::from(words[1][j]) << lens[0][j]);
                            ms.encode_pair(bits, lens[0][j] + lens[1][j]);
                        }
                    }
                }
                let uq = lanes(sub(u, kappa));
                let tuples = lanes(tuples);
                let mel_events = sign_mask(equal(ctx, zero));
                let significant = sign_mask(greater(rho, zero));
                for i in (0..valid).step_by(2) {
                    for j in i..(i + 2).min(valid) {
                        if mel_events & (1 << j) != 0 {
                            mel.encode(significant & (1 << j) != 0);
                        }
                    }
                    let (u0, u1) = (uq[i], uq[i + 1]);
                    if y == 0 && u0 > 0 && u1 > 0 {
                        mel.encode(u0.min(u1) > 2);
                    }
                    let uv = uvlc[(u0 | (u1 << 5)) as usize];
                    let (a, b) = (tuples[i], if i + 1 < valid { tuples[i + 1] } else { 0 });
                    let len0 = (a >> 4) & 7;
                    let len = len0 + ((b >> 4) & 7);
                    vlc.encode(
                        (a >> 8) | ((b >> 8) << len0) | ((uv & 65535) << len),
                        len + (uv >> 16),
                    );
                }
            }
            north[padded_quads] = left_exp;
        }

        any_lane(any)
    }
}

/// Fills the first complete quad pairs of `quads`, the twin of
/// `prepare_quad_pairs_avx2`; the caller reads the tail one quad at a time.
pub(super) unsafe fn prepare_quad_pairs(
    top: &[i32],
    bottom: &[i32],
    bit_plane: i32,
    quads: &mut [QuadInfo],
) -> usize {
    // SAFETY: Each chunk holds four adjacent samples of both rows.
    unsafe {
        let zero = splat(0);
        let one = splat(1);
        let two = splat(2);
        let mut count = 0;
        for ((top, bottom), pair) in top
            .as_chunks::<4>()
            .0
            .iter()
            .zip(bottom.as_chunks::<4>().0)
            .zip(quads.as_chunks_mut::<2>().0)
        {
            // SAFETY: The input chunks each contain four adjacent i32 samples.
            let t = vld1q_s32(top.as_ptr());
            let b = vld1q_s32(bottom.as_ptr());
            let samples = [unsigned(vzip1q_s32(t, b)), unsigned(vzip2q_s32(t, b))];
            let value = andnot(one, shr_by(add(samples, samples), bit_plane));
            let code = or(sub(value, two), shr::<31>(samples));
            let magnitude = signed_max(zero, sub(value, one));
            // Retain the leading bit. Dropping eight low bits above 2^24 keeps
            // the integer-to-float conversion exact, even just below powers of two.
            let small = equal(shr::<24>(magnitude), zero);
            let exact = and(magnitude, or(small, splat(!255)));
            let exp = signed_max(zero, sub(shr::<23>(float_bits(exact)), splat(126)));
            let m = signed_max(
                exp,
                [
                    unsigned(vrev64q_s32(signed(exp[0]))),
                    unsigned(vrev64q_s32(signed(exp[1]))),
                ],
            );
            let m = signed_max(
                m,
                [
                    unsigned(vextq_s32::<2>(signed(m[0]), signed(m[0]))),
                    unsigned(vextq_s32::<2>(signed(m[1]), signed(m[1]))),
                ],
            );
            let rho = sign_mask(greater(exp, zero));
            let eps = sign_mask(and(equal(exp, m), greater(m, one)));
            let mut codes = [[0u32; 4]; 2];
            let mut exponents = [[0i32; 4]; 2];
            vst1q_u32(codes[0].as_mut_ptr(), code[0]);
            vst1q_u32(codes[1].as_mut_ptr(), code[1]);
            vst1q_s32(exponents[0].as_mut_ptr(), signed(exp[0]));
            vst1q_s32(exponents[1].as_mut_ptr(), signed(exp[1]));
            let maxima = [
                vgetq_lane_s32::<0>(signed(m[0])),
                vgetq_lane_s32::<0>(signed(m[1])),
            ];
            for i in 0..2 {
                pair[i] = QuadInfo {
                    rho: (rho >> (4 * i)) & 15,
                    u: maxima[i].max(1),
                    e_max: maxima[i],
                    eps: (eps >> (4 * i)) & 15,
                    bottom_exponents: [exponents[i][1], exponents[i][3]],
                    s: codes[i],
                };
            }
            count += 2;
        }
        count
    }
}

#[cfg(all(test, target_arch = "aarch64"))]
mod tests {
    use super::super::{encode_quad_rows, CleanupEncoder};
    use super::{encode_block_rows, encode_rows};

    /// Deterministic 32-bit LCG, matching the AVX2 test.
    struct Lcg(u32);

    impl Lcg {
        fn next(&mut self) -> u32 {
            self.0 = self.0.wrapping_mul(1_664_525).wrapping_add(1_013_904_223);
            self.0
        }
    }

    /// Signs every other sample and spans the bit planes so both the
    /// empty-group and the dense-field paths of the kernel are exercised.
    fn samples(random: &mut Lcg, count: usize) -> Vec<i32> {
        (0..count)
            .map(|_| {
                let sign = if random.next() & 1 == 0 { i32::MIN } else { 0 };
                match random.next() % 4 {
                    0 => 0,
                    1 => sign | 1,
                    _ => {
                        let magnitude = random.next() >> (random.next() % 26);
                        sign | (magnitude as i32 & i32::MAX)
                    }
                }
            })
            .collect()
    }

    /// The MagSgn and MEL+VLC stream lengths recorded by the Scup locator.
    fn streams(segment: &[u8]) -> (usize, usize) {
        let lcup = segment.len();
        let scup = (usize::from(segment[lcup - 1]) << 4) + usize::from(segment[lcup - 2] & 0x0F);
        (lcup - scup, scup)
    }

    #[test]
    fn neon_encoder_matches_scalar_cleanup_rows() {
        let mut random = Lcg(11);
        for width in 1..=33usize {
            for height in 1..=5usize {
                let coefficients = samples(&mut random, width * height);
                for bit_plane in [1, 2, 4, 8, 16, 22, 30] {
                    let case = format!("width={width} height={height} plane={bit_plane}");
                    let expected = encode_quad_rows(
                        &mut CleanupEncoder::default(),
                        &coefficients,
                        width,
                        height,
                        bit_plane,
                    )
                    .unwrap();
                    let mut encoder = CleanupEncoder::default();
                    let (mut mel, mut vlc, mut ms) = encoder.writers();
                    unsafe {
                        encode_rows(&coefficients, width, bit_plane, &mut mel, &mut vlc, &mut ms)
                    };
                    let actual = encoder.finish(mel, vlc, ms);
                    // Identical bytes carry identical word counts; the split
                    // below states that explicitly.
                    assert_eq!(streams(&actual), streams(&expected), "{case}");
                    assert_eq!(actual, expected, "{case}");
                }
            }
        }
    }

    #[test]
    fn neon_reversible_plane_matches_scalar_packing() {
        let stride = 41;
        for (width, height) in [
            (1, 1),
            (1, 2),
            (2, 3),
            (15, 1),
            (16, 2),
            (17, 3),
            (31, 5),
            (33, 4),
        ] {
            let mut plane = vec![0x1234; (height - 1) * stride + width];
            for (y, row) in plane.chunks_mut(stride).enumerate() {
                for (x, sample) in row[..width].iter_mut().enumerate() {
                    *sample = ((x * 53 + y * 71) % 287) as i32 - 143;
                }
            }
            for align in [1u32, 8, 15, 23, 29] {
                let case = format!("width={width} height={height} align={align}");
                let bit_plane = 30 - align as i32;
                let packed: Vec<_> = plane
                    .chunks(stride)
                    .flat_map(|row| row[..width].iter())
                    .map(|&value| {
                        (value.unsigned_abs() << align | (value as u32 & 0x8000_0000)) as i32
                    })
                    .collect();
                let expected = encode_quad_rows(
                    &mut CleanupEncoder::default(),
                    &packed,
                    width,
                    height,
                    bit_plane,
                )
                .unwrap();
                let mut encoder = CleanupEncoder::default();
                let (mut mel, mut vlc, mut ms) = encoder.writers();
                let present = unsafe {
                    encode_block_rows::<true, false>(
                        &plane, width, height, stride, align, 1.0, bit_plane, &mut mel, &mut vlc,
                        &mut ms,
                    )
                };
                assert!(present, "{case}");
                let actual = encoder.finish(mel, vlc, ms);
                assert_eq!(streams(&actual), streams(&expected), "{case}");
                assert_eq!(actual, expected, "{case}");
            }
        }
    }
}
