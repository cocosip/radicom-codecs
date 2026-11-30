//! Eight independent cleanup quads per vector, in codestream order.

use super::*;
#[cfg(target_arch = "x86")]
use std::arch::x86::*;
#[cfg(target_arch = "x86_64")]
use std::arch::x86_64::*;
use std::sync::OnceLock;

#[target_feature(enable = "avx2")]
fn columns(row: &[i32; 16]) -> [__m256i; 2] {
    // SAFETY: Each load reads one half of the input array.
    unsafe {
        let a = _mm256_castsi256_ps(_mm256_loadu_si256(row.as_ptr().cast()));
        let b = _mm256_castsi256_ps(_mm256_loadu_si256(row.as_ptr().add(8).cast()));
        [
            _mm256_permute4x64_epi64::<0xd8>(_mm256_castps_si256(_mm256_shuffle_ps::<0x88>(a, b))),
            _mm256_permute4x64_epi64::<0xd8>(_mm256_castps_si256(_mm256_shuffle_ps::<0xdd>(a, b))),
        ]
    }
}

#[target_feature(enable = "avx2")]
fn edge_columns(row: &[i32]) -> [__m256i; 2] {
    if let Ok(full) = row.try_into() {
        return columns(full);
    }
    let mut padded = [0; 16];
    padded[..row.len()].copy_from_slice(row);
    columns(&padded)
}

#[target_feature(enable = "avx2")]
fn lanes(v: __m256i) -> [u32; 8] {
    // SAFETY: Both types contain the same eight 32-bit lanes.
    unsafe { std::mem::transmute(v) }
}

#[target_feature(enable = "avx2")]
fn previous(v: __m256i, carry: i32) -> __m256i {
    _mm256_insert_epi32::<0>(
        _mm256_permutevar8x32_epi32(v, _mm256_setr_epi32(0, 0, 1, 2, 3, 4, 5, 6)),
        carry,
    )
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

#[target_feature(enable = "avx2")]
fn encode_empty_contexts(
    ctx: __m256i,
    valid: usize,
    table: &[i32],
    mel: &mut MelWriter,
    vlc: &mut ReverseVlcWriter,
) {
    let nonzero = _mm256_cmpgt_epi32(ctx, _mm256_setzero_si256());
    let mut live = _mm256_movemask_ps(_mm256_castsi256_ps(nonzero)) as u32 & ((1 << valid) - 1);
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

#[target_feature(enable = "avx2")]
fn encode_short_pairs(
    ms: &mut MagSgnWriter,
    packed: [__m256i; 2],
    lengths: [__m256i; 2],
    valid: usize,
) -> bool {
    let quad_lengths = _mm256_add_epi32(lengths[0], lengths[1]);
    let wide = _mm256_cmpgt_epi32(quad_lengths, _mm256_set1_epi32(32));
    if _mm256_movemask_ps(_mm256_castsi256_ps(wide)) != 0 {
        return false;
    }

    // Each 64-bit lane holds two consecutive quads in codestream order.
    let joined = _mm256_or_si256(packed[0], _mm256_sllv_epi32(packed[1], lengths[0]));
    let low_mask = _mm256_set1_epi64x(0xffff_ffff);
    let low_width = _mm256_and_si256(quad_lengths, low_mask);
    let pair_lengths = _mm256_add_epi64(low_width, _mm256_srli_epi64::<32>(quad_lengths));
    let pair_words = _mm256_or_si256(
        _mm256_and_si256(joined, low_mask),
        _mm256_sllv_epi64(_mm256_srli_epi64::<32>(joined), low_width),
    );
    // SAFETY: Both registers contain four 64-bit lanes.
    let lengths = unsafe { std::mem::transmute::<__m256i, [u64; 4]>(pair_lengths) };
    let words = unsafe { std::mem::transmute::<__m256i, [u64; 4]>(pair_words) };
    for (word, length) in words.into_iter().zip(lengths).take(valid.div_ceil(2)) {
        if length != 0 {
            ms.encode_pair(word, length as u32);
        }
    }
    true
}

#[target_feature(enable = "avx2")]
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

#[target_feature(enable = "avx2")]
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
    let zero = _mm256_setzero_si256();
    let one = _mm256_set1_epi32(1);
    let shift = _mm_cvtsi32_si128(bit_plane);
    let significant_mask = _mm256_set1_epi32(i32::MAX & (-1i32 << bit_plane));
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
    let align = _mm_cvtsi32_si128(align as i32);
    let sign = _mm256_set1_epi32(i32::MIN);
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
                    any = _mm256_or_si256(any, value);
                    _mm256_or_si256(
                        _mm256_sll_epi32(_mm256_abs_epi32(value), align),
                        _mm256_and_si256(value, sign),
                    )
                })
            } else if QUANTIZE {
                [t0, b0, t1, b1].map(|word| {
                    super::super::quant::quantize_lanes::<true>(
                        _mm256_castsi256_ps(word),
                        _mm256_set1_ps(delta_inv),
                    )
                })
            } else {
                [t0, b0, t1, b1]
            };
            let base = group * 8;
            let samples = _mm256_or_si256(_mm256_or_si256(t0, t1), _mm256_or_si256(b0, b1));
            if _mm256_testz_si256(samples, significant_mask) != 0 {
                // A group below the coded bit-plane has no UVLC or MagSgn bits.
                // Its neighbors still determine which quads emit MEL or VLC.
                let boundary = &mut north[base..=base + 8];
                let ctx = if y == 0 {
                    _mm256_insert_epi32::<0>(zero, (left_rho >> 1) | (left_rho & 1))
                } else {
                    // SAFETY: These two overlapping loads fit the nine boundary entries.
                    let (a, b) = unsafe {
                        (
                            _mm256_loadu_si256(boundary.as_ptr().cast()),
                            _mm256_loadu_si256(boundary.as_ptr().add(1).cast()),
                        )
                    };
                    let above = _mm256_and_si256(_mm256_cmpgt_epi32(a, zero), one);
                    let right = _mm256_and_si256(_mm256_cmpgt_epi32(b, zero), _mm256_set1_epi32(4));
                    let left = _mm256_insert_epi32::<0>(zero, if left_rho > 3 { 2 } else { 0 });
                    _mm256_or_si256(_mm256_or_si256(above, right), left)
                };
                encode_empty_contexts(ctx, valid, table, mel, vlc);
                // Only the preceding group's last bottom sample can affect the new boundary.
                // SAFETY: The boundary slice holds nine entries.
                unsafe {
                    _mm256_storeu_si256(
                        boundary.as_mut_ptr().cast(),
                        _mm256_insert_epi32::<0>(zero, left_exp),
                    )
                };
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
                let value = _mm256_andnot_si256(
                    one,
                    _mm256_srl_epi32(_mm256_add_epi32(sample, sample), shift),
                );
                codes[i] = _mm256_or_si256(
                    _mm256_sub_epi32(value, _mm256_set1_epi32(2)),
                    _mm256_srli_epi32::<31>(sample),
                );
                let magnitude = _mm256_max_epi32(zero, _mm256_sub_epi32(value, one));
                let small = _mm256_cmpeq_epi32(_mm256_srli_epi32::<24>(magnitude), zero);
                let exact =
                    _mm256_and_si256(magnitude, _mm256_or_si256(small, _mm256_set1_epi32(!255)));
                exponents[i] = _mm256_max_epi32(
                    zero,
                    _mm256_sub_epi32(
                        _mm256_srli_epi32::<23>(_mm256_castps_si256(_mm256_cvtepi32_ps(exact))),
                        _mm256_set1_epi32(126),
                    ),
                );
                rho = _mm256_or_si256(
                    rho,
                    _mm256_and_si256(_mm256_cmpgt_epi32(value, zero), _mm256_set1_epi32(1 << i)),
                );
            }
            let left = previous(rho, left_rho);
            left_rho = _mm256_extract_epi32::<7>(rho);
            let (ctx, kappa) = if y == 0 {
                (
                    _mm256_or_si256(_mm256_srli_epi32::<1>(left), _mm256_and_si256(left, one)),
                    one,
                )
            } else {
                // SAFETY: north has one extra entry beyond the last complete group.
                let (a, b) = unsafe {
                    (
                        _mm256_loadu_si256(north[base..].as_ptr().cast()),
                        _mm256_loadu_si256(north[base + 1..].as_ptr().cast()),
                    )
                };
                let ctx = _mm256_or_si256(
                    _mm256_and_si256(one, _mm256_cmpgt_epi32(a, zero)),
                    _mm256_or_si256(
                        _mm256_and_si256(
                            _mm256_set1_epi32(2),
                            _mm256_cmpgt_epi32(left, _mm256_set1_epi32(3)),
                        ),
                        _mm256_and_si256(_mm256_set1_epi32(4), _mm256_cmpgt_epi32(b, zero)),
                    ),
                );
                let multiple =
                    _mm256_cmpgt_epi32(_mm256_and_si256(rho, _mm256_sub_epi32(rho, one)), zero);
                let predicted = _mm256_sub_epi32(_mm256_max_epi32(a, b), one);
                (
                    ctx,
                    _mm256_max_epi32(one, _mm256_and_si256(multiple, predicted)),
                )
            };
            let boundary = _mm256_max_epi32(previous(exponents[3], left_exp), exponents[1]);
            left_exp = _mm256_extract_epi32::<7>(exponents[3]);
            // SAFETY: Eight boundary entries correspond to the eight complete quads.
            unsafe {
                _mm256_storeu_si256(north[base..].as_mut_ptr().cast(), boundary);
            }
            let high = _mm256_max_epi32(
                _mm256_max_epi32(exponents[0], exponents[1]),
                _mm256_max_epi32(exponents[2], exponents[3]),
            );
            let u = _mm256_max_epi32(kappa, high);
            let mut eps = zero;
            for (i, e) in exponents.into_iter().enumerate() {
                eps = _mm256_or_si256(
                    eps,
                    _mm256_and_si256(_mm256_cmpeq_epi32(e, high), _mm256_set1_epi32(1 << i)),
                );
            }
            eps = _mm256_and_si256(eps, _mm256_cmpgt_epi32(high, kappa));
            let index = _mm256_or_si256(
                _mm256_slli_epi32::<8>(ctx),
                _mm256_or_si256(_mm256_slli_epi32::<4>(rho), eps),
            );
            // SAFETY: ctx is three bits, rho and eps are four bits, giving indices 0..2048.
            let tuples = unsafe { _mm256_i32gather_epi32::<4>(table.as_ptr(), index) };
            let mut packed = [zero; 2];
            let mut lengths = [zero; 2];
            let mut fields = [zero; 4];
            let mut widths = [zero; 4];
            for i in 0..4 {
                let lane_shift = _mm_cvtsi32_si128(i as i32);
                let embed = _mm256_and_si256(one, _mm256_srl_epi32(tuples, lane_shift));
                let sig =
                    _mm256_cmpgt_epi32(_mm256_and_si256(rho, _mm256_set1_epi32(1 << i)), zero);
                let bits = _mm256_and_si256(sig, _mm256_sub_epi32(u, embed));
                let field = _mm256_and_si256(
                    codes[i],
                    _mm256_sub_epi32(_mm256_sllv_epi32(one, bits), one),
                );
                fields[i] = field;
                widths[i] = bits;
                packed[i / 2] =
                    _mm256_or_si256(packed[i / 2], _mm256_sllv_epi32(field, lengths[i / 2]));
                lengths[i / 2] = _mm256_add_epi32(lengths[i / 2], bits);
            }
            if !encode_short_pairs(ms, packed, lengths, valid) {
                let overwide = _mm256_movemask_ps(_mm256_castsi256_ps(_mm256_cmpgt_epi32(
                    _mm256_max_epi32(lengths[0], lengths[1]),
                    _mm256_set1_epi32(32),
                )));
                let words = [lanes(packed[0]), lanes(packed[1])];
                let lens = [lanes(lengths[0]), lanes(lengths[1])];
                for j in 0..valid {
                    if overwide & (1 << j) != 0 {
                        for (field, width) in fields.into_iter().zip(widths) {
                            ms.encode(lanes(field)[j], lanes(width)[j]);
                        }
                    } else {
                        let bits = u64::from(words[0][j]) | (u64::from(words[1][j]) << lens[0][j]);
                        ms.encode_pair(bits, lens[0][j] + lens[1][j]);
                    }
                }
            }
            let uq = lanes(_mm256_sub_epi32(u, kappa));
            let tuples = lanes(tuples);
            let mel_events = _mm256_movemask_ps(_mm256_castsi256_ps(_mm256_cmpeq_epi32(ctx, zero)));
            let significant =
                _mm256_movemask_ps(_mm256_castsi256_ps(_mm256_cmpgt_epi32(rho, zero)));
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

    _mm256_testz_si256(any, any) == 0
}
