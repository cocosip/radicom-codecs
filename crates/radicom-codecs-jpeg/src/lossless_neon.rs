//! AArch64 NEON twin of the AVX2 predictor-1 row kernel in `lossless.rs`.

/// Reconstruct one mono row with predictor 1: the NEON twin of
/// `reconstruct_left_mono`.
///
/// The eight lanes of each block hold the coded differences, so a wrapping u16
/// prefix sum seeded with `left` turns them into samples. Below full precision a
/// lane is invalid when its sum has any bit outside `max`: a negative prediction
/// wraps into the unused upper part of the word. The x86 kernel reports the
/// first such lane through a byte mask; here that is an error path, so the block
/// is spilled to a scratch array and scanned after the cheap vector test.
pub(super) fn reconstruct_left_mono_neon(
    row: &mut [u16],
    mut left: u16,
    max: u16,
) -> Result<(), usize> {
    use std::arch::aarch64::*;

    let (blocks, tail) = row.as_chunks_mut::<8>();
    let forbidden = unsafe { vdupq_n_u16(!max) };
    // SAFETY: Every load and store touches the eight lanes of a block that
    // `as_chunks_mut` produced.
    unsafe {
        let zero = vdupq_n_u16(0);
        for (index, block) in blocks.iter_mut().enumerate() {
            let mut sum = vld1q_u16(block.as_ptr());
            // Shift-and-add prefix sum: lane i ends with samples 0..=i of the
            // block plus `left`, wrapping exactly like the scalar predictor.
            sum = vaddq_u16(sum, vextq_u16::<7>(zero, sum));
            sum = vaddq_u16(sum, vextq_u16::<6>(zero, sum));
            sum = vaddq_u16(sum, vextq_u16::<4>(zero, sum));
            sum = vaddq_u16(sum, vdupq_n_u16(left));
            if max != u16::MAX && vmaxvq_u16(vandq_u16(sum, forbidden)) != 0 {
                let mut lanes = [0u16; 8];
                vst1q_u16(lanes.as_mut_ptr(), sum);
                if let Some(lane) = lanes.iter().position(|&value| value & !max != 0) {
                    return Err(index * 8 + lane);
                }
            }
            vst1q_u16(block.as_mut_ptr(), sum);
            left = vgetq_lane_u16::<7>(sum);
        }
    }
    let start = blocks.len() * 8;
    for (index, difference) in tail.iter_mut().enumerate() {
        left = left.wrapping_add(*difference);
        if left > max {
            return Err(start + index);
        }
        *difference = left;
    }
    Ok(())
}

#[cfg(all(test, target_arch = "aarch64"))]
mod tests {
    use super::reconstruct_left_mono_neon;

    /// Deterministic 32-bit LCG, so the test data needs no crate.
    struct Lcg(u32);

    impl Lcg {
        fn next(&mut self) -> u32 {
            self.0 = self.0.wrapping_mul(1_664_525).wrapping_add(1_013_904_223);
            self.0
        }

        fn word(&mut self) -> u16 {
            self.next() as u16
        }
    }

    /// The scalar predictor-1 loop `decode_shared_dc` runs without a vector
    /// kernel: a difference is an i16, and below 16-bit precision a value
    /// outside `0..=max` is the first invalid sample.
    fn scalar_left_mono(row: &mut [u16], mut left: u16, max: u16) -> Result<(), usize> {
        for (index, difference) in row.iter_mut().enumerate() {
            let value = i32::from(left) + i32::from(*difference as i16);
            if max != u16::MAX && !(0..=i32::from(max)).contains(&value) {
                return Err(index);
            }
            left = value as u16;
            *difference = left;
        }
        Ok(())
    }

    #[test]
    fn reconstruct_left_mono_neon_matches_scalar_for_every_length() {
        let mut lcg = Lcg(0x5eed_1234);
        for len in 0..=40 {
            for &max in &[u16::MAX, 32767, 4095, 255] {
                for _ in 0..16 {
                    // A prediction is always a valid sample, and the row leaves
                    // the valid range through an occasional large difference.
                    let left = lcg.word() & max;
                    let raw: Vec<u16> = (0..len)
                        .map(|_| {
                            let value = lcg.word();
                            if value & 7 == 0 {
                                value
                            } else {
                                (i32::from(value % 33) - 16) as i16 as u16
                            }
                        })
                        .collect();
                    let mut expected = raw.clone();
                    let mut actual = raw;
                    let scalar = scalar_left_mono(&mut expected, left, max);
                    let neon = reconstruct_left_mono_neon(&mut actual, left, max);
                    assert_eq!(scalar, neon, "len {len} max {max} left {left}");
                    if scalar.is_ok() {
                        assert_eq!(expected, actual, "len {len} max {max} left {left}");
                    }
                }
            }
        }
    }

    #[test]
    fn reconstruct_left_mono_neon_preserves_wrapping_and_reports_the_first_invalid_sample() {
        let cases = [
            // Full precision never rejects a wrapped prediction.
            (
                [1, 0, 0, 0, 0, 0, 0, 0, 1, 0, 0, 0, 0, 0, 0, 0],
                u16::MAX,
                u16::MAX,
                Ok(()),
            ),
            // A negative prediction wraps into the unused upper bits.
            (
                [0, 0, u16::MAX, 1, 0, 0, 0, 0, 0, 0, 0, 0, 0, 0, 0, 0],
                0,
                32767,
                Err(2),
            ),
            // A prediction above `max` in the first block.
            (
                [0, 0, 0, 0, 0, 0, 0, 0, 1, 0, 0, 0, 0, 0, 0, 0],
                32767,
                32767,
                Err(8),
            ),
            // The last lane of the second block.
            (
                [0, 0, 0, 0, 0, 0, 0, 0, 0, 0, 0, 0, 0, 0, 0, 1],
                32767,
                32767,
                Err(15),
            ),
        ];
        for (raw, left, max, expected) in cases {
            let mut row = raw.to_vec();
            let mut scalar = row.clone();
            assert_eq!(
                reconstruct_left_mono_neon(&mut row, left, max),
                scalar_left_mono(&mut scalar, left, max),
                "left {left} max {max}"
            );
            let mut check = raw.to_vec();
            assert_eq!(scalar_left_mono(&mut check, left, max), expected);
        }
    }
}
