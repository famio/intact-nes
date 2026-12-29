//! The 2C02's colours, worked out from the composite signal it puts on the line.
//! Levels and phases: NESdev wiki, "NTSC video".

use std::f64::consts::TAU;

const RED_EMPHASIS: usize = 1 << 6;
const GREEN_EMPHASIS: usize = 1 << 7;
const BLUE_EMPHASIS: usize = 1 << 8;
const GREYSCALE: usize = 1 << 9;

/// Steps in one cycle of the colour subcarrier.
const STEPS: usize = 12;

const BLACK: f64 = 312.0;
const WHITE: f64 = 1100.0;

/// The two levels, in mV, that a colour's square wave swings between.
struct Swing {
    low: [f64; 4],
    high: [f64; 4],
}

const PLAIN: Swing =
    Swing { low: [228.0, 312.0, 552.0, 880.0], high: [616.0, 840.0, 1100.0, 1100.0] };
const ATTENUATED: Swing =
    Swing { low: [192.0, 256.0, 448.0, 712.0], high: [500.0, 676.0, 896.0, 896.0] };

/// 1024 RGBA colours, indexed by hue (bits 0-3), luma (4-5), red, green and blue
/// emphasis (6, 7, 8) and greyscale (9).
pub(crate) fn ntsc() -> Vec<[u8; 4]> {
    let gain = chroma_gain();
    (0..1024).map(|index| colour(index, gain)).collect()
}

/// The 2C07's palette: the same colours, with red and green emphasis swapped.
pub(crate) fn pal() -> Vec<[u8; 4]> {
    let ntsc = ntsc();
    (0..ntsc.len()).map(|i| ntsc[swap_red_green(i)]).collect()
}

fn swap_red_green(index: usize) -> usize {
    let others = index & !(RED_EMPHASIS | GREEN_EMPHASIS);
    others | (index & RED_EMPHASIS) << 1 | (index & GREEN_EMPHASIS) >> 1
}

fn colour(index: usize, gain: f64) -> [u8; 4] {
    // Greyscale forces the hue to 0 and leaves the rest.
    let index = if index & GREYSCALE != 0 { index & !(GREYSCALE | 0x0F) } else { index };
    decode(std::array::from_fn(|step| level(index, step)), gain)
}

/// Whether the square wave of `hue` is high at `step`. Each hue starts a step before the last.
fn is_high(hue: usize, step: usize) -> bool {
    (step + hue) % STEPS < STEPS / 2
}

/// The line's level in mV at one step of the subcarrier.
fn level(index: usize, step: usize) -> f64 {
    let (hue, luma) = (index & 0x0F, index >> 4 & 3);
    let high = match hue {
        0 => true,
        1..=12 => is_high(hue, step),
        13 => false,
        _ => return BLACK,
    };
    // Each emphasis bit weakens the half cycle in which the hue opposite its colour is high.
    let attenuated = [(RED_EMPHASIS, 12), (GREEN_EMPHASIS, 4), (BLUE_EMPHASIS, 8)]
        .iter()
        .any(|&(bit, hue)| index & bit != 0 && is_high(hue, step));
    let swing = if attenuated { &ATTENUATED } else { &PLAIN };
    if high { swing.high[luma] } else { swing.low[luma] }
}

/// The factor a receiver's automatic colour control puts on all chroma, to bring the burst to
/// its standard strength: 40 IRE peak to peak, so an amplitude of 0.2 of black to white.
fn chroma_gain() -> f64 {
    let burst = |step| if is_high(8, step) { 524.0 } else { 148.0 };
    let [_, u, v] = demodulate(std::array::from_fn(burst));
    0.2 / u.hypot(v)
}

/// Splits one cycle of signal into luma and the two chroma parts, with black to white as 1.
fn demodulate(cycle: [f64; STEPS]) -> [f64; 3] {
    // Multiplying by a carrier halves the amplitude, hence the 2 for the chroma.
    let (mut y, mut u, mut v) = (0.0, 0.0, 0.0);
    for (step, mv) in cycle.into_iter().enumerate() {
        let signal = (mv - BLACK) / (WHITE - BLACK) / STEPS as f64;
        // Taken mid-step. The burst (hue 8) rises at step 4, and lies at 180 degrees; so the
        // U carrier, at 0 degrees, rises half a cycle away, at step 10.
        let (sin, cos) = (TAU * (step as f64 + 0.5 - 10.0) / STEPS as f64).sin_cos();
        y += signal;
        u += 2.0 * signal * sin;
        v += 2.0 * signal * cos;
    }
    [y, u, v]
}

/// What a receiver shows for one cycle of signal.
fn decode(cycle: [f64; STEPS], gain: f64) -> [u8; 4] {
    let [y, u, v] = demodulate(cycle);
    let (u, v) = (gain * u, gain * v);
    // BT.601's luma weights (0.299, 0.587, 0.114), solved for R, G and B.
    let r = y + 1.140 * v;
    let g = y - 0.395 * u - 0.581 * v;
    let b = y + 2.032 * u;
    let byte = |x: f64| (x.clamp(0.0, 1.0) * 255.0).round() as u8;
    [byte(r), byte(g), byte(b), 255]
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn has_1024_opaque_entries() {
        for palette in [ntsc(), pal()] {
            assert_eq!(palette.len(), 1024);
            assert!(palette.iter().all(|c| c[3] == 255));
        }
    }

    #[test]
    fn the_burst_sets_the_chroma_gain() {
        // Twelve samples of a square wave of +-1 have a fundamental of 1 / (3 sin 15 degrees).
        let fundamental = 1.0 / (3.0 * (TAU / 24.0).sin());
        let burst = 188.0 / 788.0 * fundamental;
        assert!((chroma_gain() - 0.2 / burst).abs() < 1e-9);
        // The burst lies along -(B-Y).
        let burst = std::array::from_fn(|step| if is_high(8, step) { 524.0 } else { 148.0 });
        let [_, u, v] = demodulate(burst);
        assert!(u < 0.0 && v.abs() < 1e-9);
    }

    #[test]
    fn hues_fall_in_their_families() {
        let p = ntsc();
        let [r, g, b, _] = p[0x12];
        assert!(b > r && b > g, "$12 is blue");
        let [r, g, b, _] = p[0x16];
        assert!(r > 2 * g && r > 2 * b, "$16 is red");
        let [r, g, b, _] = p[0x2A];
        assert!(g > r && g > b, "$2A is green");
    }

    #[test]
    fn greys_black_and_white() {
        let p = ntsc();
        for luma in 0..4 {
            for hue in [0, 13, 14, 15] {
                let [r, g, b, _] = p[luma << 4 | hue];
                assert!(r == g && g == b, "${luma}{hue:X}");
            }
            for emphasis in 0..8 {
                for hue in [14, 15] {
                    assert_eq!(p[emphasis << 6 | luma << 4 | hue], [0, 0, 0, 255]);
                }
            }
        }
        assert_eq!(p[0x20], [255; 4]);
        assert_eq!(p[0x30], [255; 4]);
        assert_eq!(p[0x1D], [0, 0, 0, 255]);
        // (616 - 312) / 788 of full scale.
        assert_eq!(p[0x00], [98, 98, 98, 255]);
    }

    #[test]
    fn greyscale_takes_hue_0_with_luma_and_emphasis_kept() {
        let p = ntsc();
        for i in 0..512 {
            assert_eq!(p[i | GREYSCALE], p[i & 0x1F0]);
        }
    }

    #[test]
    fn emphasis_dims_the_other_two_channels() {
        let p = ntsc();
        for base in [0x00, 0x10, 0x20, 0x30] {
            let bits = [RED_EMPHASIS, GREEN_EMPHASIS, BLUE_EMPHASIS];
            for (kept, bit) in bits.into_iter().enumerate() {
                let (plain, tinted) = (p[base], p[base | bit]);
                for other in (0..3).filter(|&c| c != kept) {
                    assert!(tinted[other] < plain[other], "{base:02X} {kept} {other}");
                    assert!(tinted[other] < tinted[kept], "{base:02X} {kept} {other}");
                }
            }
        }
    }

    #[test]
    fn overlapping_emphasis_attenuates_once() {
        // All three halves together cover the cycle, so white falls to 896 mV exactly.
        let all = RED_EMPHASIS | GREEN_EMPHASIS | BLUE_EMPHASIS;
        assert!((0..STEPS).all(|step| level(all | 0x30, step) == 896.0));
        assert_eq!(ntsc()[all | 0x30], [189, 189, 189, 255]);
    }

    #[test]
    fn pal_swaps_red_and_green_emphasis() {
        let (n, p) = (ntsc(), pal());
        for i in (0..1024).filter(|i| i & (RED_EMPHASIS | GREEN_EMPHASIS) == 0) {
            assert_eq!(p[i], n[i]);
            assert_eq!(p[i | RED_EMPHASIS], n[i | GREEN_EMPHASIS]);
            assert_eq!(p[i | GREEN_EMPHASIS], n[i | RED_EMPHASIS]);
            let both = i | RED_EMPHASIS | GREEN_EMPHASIS;
            assert_eq!(p[both], n[both]);
        }
        assert_ne!(p[0x30 | RED_EMPHASIS], n[0x30 | RED_EMPHASIS]);
    }
}
