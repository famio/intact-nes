//! The Famicom Disk System's pitch modulation (see NESdev wiki, "FDS audio").

/// The factor, in 64ths of the pitch, that leaves it unbent.
const UNBENT: i32 = 64;

/// The wave's pitch as bent by the modulator, in 64ths.
///
/// `counter` is the 7-bit signed modulation counter (-64..=63), `gain` 0..=63, `pitch` 0..=4095.
pub(crate) fn modulated_pitch(pitch: u16, counter: i8, gain: u8) -> u32 {
    let product = i32::from(counter) * i32::from(gain);
    // The shift rounds down, for negative products too.
    let mut bend = product >> 4;
    // The hardware's odd rounding: an inexact quotient goes up by 2, unless it is negative.
    // The chip takes the sign from bit 11, which is wrong for products beyond 12 bits.
    let looks_negative = product & 0x800 != 0;
    if !looks_negative && product & 0x0F != 0 {
        bend += 2;
    }
    // Only 8 bits of the factor exist, so a strong bend wraps around.
    let factor = ((bend + UNBENT) & 0xFF) as u32;
    (u32::from(pitch) * factor) & 0xF_FFFF
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn no_bend_is_64_times_the_pitch() {
        assert_eq!(modulated_pitch(1000, 0, 63), 64_000);
        assert_eq!(modulated_pitch(1000, 63, 0), 64_000);
    }

    #[test]
    fn exact_quotients_are_not_rounded() {
        assert_eq!(modulated_pitch(100, 16, 3), 100 * (64 + 3));
        assert_eq!(modulated_pitch(100, -16, 3), 100 * (64 - 3));
    }

    #[test]
    fn a_remainder_adds_2_only_when_not_negative() {
        // 5 x 5 = 25: 1 remainder 9, so 3.
        assert_eq!(modulated_pitch(100, 5, 5), 100 * (64 + 3));
        // -25 / 16 rounds down to -2, and stays there.
        assert_eq!(modulated_pitch(100, -5, 5), 100 * (64 - 2));
        assert_eq!(modulated_pitch(100, 1, 1), 100 * (64 + 2));
        assert_eq!(modulated_pitch(100, -1, 1), 100 * (64 - 1));
    }

    #[test]
    fn the_sign_is_read_from_bit_11() {
        // 35 x 58 = 2030, below 2048: 126 remainder 14, so 128.
        assert_eq!(modulated_pitch(1, 35, 58), 64 + 128);
        // 50 x 41 = 2050, bit 11 set: 128 remainder 2, no 2 added.
        assert_eq!(modulated_pitch(1, 50, 41), 64 + 128);
        // -50 x 41 = -2050, bit 11 clear: -129 and 2 is -127; -63 wraps to 193.
        assert_eq!(modulated_pitch(1, -50, 41), 193);
        // -35 x 58 = -2030, bit 11 set: -127; -63 wraps to 193.
        assert_eq!(modulated_pitch(1, -35, 58), 193);
    }

    #[test]
    fn the_factor_wraps_at_8_bits() {
        // 63 x 63 = 3969: 248 (bit 11 is set, so no 2); 312 wraps to 56.
        assert_eq!(modulated_pitch(1, 63, 63), 56);
        // -64 x 63 = -4032: -252; -188 wraps to 68.
        assert_eq!(modulated_pitch(1, -64, 63), 68);
    }

    #[test]
    fn the_result_fits_20_bits() {
        // 48 x 63 = 3024: 189; 253 is a factor near the largest.
        assert_eq!(modulated_pitch(4095, 48, 63), 4095 * 253);
        for counter in -64..=63 {
            for gain in 0..=63 {
                assert!(modulated_pitch(4095, counter, gain) < 1 << 20);
            }
        }
    }
}
