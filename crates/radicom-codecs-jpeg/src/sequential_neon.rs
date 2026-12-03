//! AArch64 NEON twin of the AVX2 MCU interleaver in `sequential.rs`.

use super::DecodedSample;

/// Fused 4:2:2/4:4:4 MCU-row upsample and deinterleave: the NEON twin of
/// `interleave_mcu_avx2`.
///
/// `CHROMA_HALF` picks which eight-pixel half of a 4:2:2 MCU row is written
/// (0 = first, 1 = second) and is ignored for 4:4:4 (`2`), where the planes
/// already carry one chroma sample per pixel. Chroma samples are doubled by
/// interleaving a plane register with itself, and each eight-pixel row segment
/// is assembled from the three plane registers by a byte-table lookup whose
/// out-of-range mask entries `tbl` zeroes, exactly like the AVX2 `pshufb` 0x80
/// entries.
///
/// # Safety
///
/// Every plane must hold 64 words, and `output` must have room for `8 * stride`
/// samples per row and 24 more after the seventh row.
pub(super) unsafe fn interleave_mcu_neon<const CHROMA_HALF: u8, T: DecodedSample>(
    planes: [&[u16; 64]; 3],
    output: &mut [T],
    stride: usize,
) {
    use std::arch::aarch64::*;

    // One 16-byte table per (output vector, source component): the destination
    // byte is the word's position in the vector and the value is the source
    // sample's byte offset. The AVX2 kernel repeats the same table per 128-bit
    // lane; here each row is assembled on its own.
    const MASKS: [[[u8; 16]; 3]; 3] = {
        let mut masks = [[[0x80; 16]; 3]; 3];
        let mut word = 0;
        while word < 24 {
            let component = word % 3;
            let sample = word / 3;
            let vector = word / 8;
            let byte = 2 * (word % 8);
            masks[vector][component][byte] = 2 * sample as u8;
            masks[vector][component][byte + 1] = 2 * sample as u8 + 1;
            word += 1;
        }
        masks
    };
    // SAFETY: The caller guarantees the plane and output room described above;
    // every lookup index either names one of the eight table samples or is an
    // out-of-range value that `vqtbl1q_s8` zeroes.
    unsafe {
        for y in 0..8 {
            let luma = vld1q_u16(planes[0].as_ptr().add(8 * y));
            let chroma = |plane: &[u16; 64]| {
                let values = vld1q_u16(plane.as_ptr().add(8 * y));
                match CHROMA_HALF {
                    0 => vzip1q_u16(values, values),
                    1 => vzip2q_u16(values, values),
                    _ => values,
                }
            };
            let cb = chroma(planes[1]);
            let cr = chroma(planes[2]);
            for (vector, masks) in MASKS.iter().enumerate() {
                let a = vqtbl1q_s8(vreinterpretq_s8_u16(luma), vld1q_u8(masks[0].as_ptr()));
                let b = vqtbl1q_s8(vreinterpretq_s8_u16(cb), vld1q_u8(masks[1].as_ptr()));
                let c = vqtbl1q_s8(vreinterpretq_s8_u16(cr), vld1q_u8(masks[2].as_ptr()));
                let pixels = vorrq_s8(vorrq_s8(a, b), c);
                let dest = output.as_mut_ptr().add(y * stride + 8 * vector);
                T::store_row_neon(dest, vreinterpretq_u16_s8(pixels));
            }
        }
    }
}

#[cfg(all(test, target_arch = "aarch64"))]
mod tests {
    use super::interleave_mcu_neon;
    use crate::sequential::{interleave_mcu_scalar, DecodedSample};

    /// Deterministic 32-bit LCG, so the test data needs no crate.
    struct Lcg(u32);

    impl Lcg {
        fn next(&mut self) -> u32 {
            self.0 = self.0.wrapping_mul(1_664_525).wrapping_add(1_013_904_223);
            self.0
        }

        fn words(&mut self, max: u16) -> [u16; 64] {
            std::array::from_fn(|_| (self.next() >> 16) as u16 & max)
        }
    }

    /// Run the scalar and NEON interleavers with the same blocks and output,
    /// following the one-call 4:4:4 / two-call 4:2:2 shape of `decode_scan`.
    fn compare<const CHROMA_HALF: u8, T>(seed: u32, max: u16)
    where
        T: DecodedSample + PartialEq + std::fmt::Debug,
    {
        let mut lcg = Lcg(seed);
        let blocks = [
            lcg.words(max),
            lcg.words(max),
            lcg.words(max),
            lcg.words(max),
        ];
        let stride = if CHROMA_HALF < 2 { 3 * 16 } else { 3 * 8 };
        // Same room `decode_scan` reserves: eight MCU rows, where a 4:2:2 row is
        // two 8-pixel calls (the second one starting 24 samples in).
        let length = 7 * stride + if CHROMA_HALF < 2 { 48 } else { 24 };
        let mut expected = vec![T::default(); length];
        let mut actual = vec![T::default(); length];
        if CHROMA_HALF < 2 {
            interleave_mcu_scalar::<0, T>(
                [&blocks[0], &blocks[2], &blocks[3]],
                &mut expected,
                stride,
            );
            interleave_mcu_scalar::<1, T>(
                [&blocks[1], &blocks[2], &blocks[3]],
                &mut expected[24..],
                stride,
            );
            // SAFETY: The output holds eight rows of a 16-pixel MCU row.
            unsafe {
                interleave_mcu_neon::<0, T>(
                    [&blocks[0], &blocks[2], &blocks[3]],
                    &mut actual,
                    stride,
                );
                interleave_mcu_neon::<1, T>(
                    [&blocks[1], &blocks[2], &blocks[3]],
                    &mut actual[24..],
                    stride,
                );
            }
        } else {
            interleave_mcu_scalar::<2, T>(
                [&blocks[0], &blocks[2], &blocks[3]],
                &mut expected,
                stride,
            );
            // SAFETY: The output holds eight rows of an eight-pixel MCU row.
            unsafe {
                interleave_mcu_neon::<2, T>(
                    [&blocks[0], &blocks[2], &blocks[3]],
                    &mut actual,
                    stride,
                );
            }
        }
        assert_eq!(expected, actual, "seed {seed} max {max}");
    }

    #[test]
    fn interleave_mcu_neon_matches_scalar_for_444_and_422_halves() {
        for seed in 1..=4 {
            compare::<2, u16>(seed, u16::MAX);
            compare::<0, u16>(seed, u16::MAX);
            compare::<1, u16>(seed, u16::MAX);
            // The byte sample type saturates on store, so keep the words in range.
            compare::<2, u8>(seed, 0xff);
            compare::<0, u8>(seed, 0xff);
            compare::<1, u8>(seed, 0xff);
            compare::<2, [u8; 2]>(seed, u16::MAX);
            compare::<0, [u8; 2]>(seed, u16::MAX);
            compare::<1, [u8; 2]>(seed, u16::MAX);
        }
    }
}
