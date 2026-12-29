//! The envelope generator of the VRC7's operators (the YM2413 family's).

/// The attenuation at which an operator is silent.
const SILENT: u8 = 127;

/// One unit of the sustain level is 3 dB: 8 steps of 0.375 dB.
const SUSTAIN_UNIT: u8 = 8;

#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub(crate) enum Stage {
    Attack,
    Decay,
    Sustain,
    Release,
    #[default]
    Off,
}

/// Moves `env` (attenuation, 0.375 dB a step, 0 loudest, 127 silent) one sample on.
///
/// `rate` is the 4-bit rate in force, `key_rate` the key scaling's 0..=15, `sustain_level`
/// 0..=15 in units of 3 dB, `counter` counts samples of the chip.
///
/// Rate 0 holds `env`, but a stage whose end is already reached still gives way to the next.
pub(crate) fn advance(
    env: &mut u8,
    stage: &mut Stage,
    rate: u8,
    key_rate: u8,
    sustain_level: u8,
    counter: u32,
) {
    let step = step_size(rate, key_rate, counter);
    match *stage {
        Stage::Off => {}
        Stage::Attack => {
            // A step of n closes n eighths of what remains; rounding up makes sure it ends.
            let eighths = if rate == 15 { 8 } else { step };
            let closed = (u16::from(*env) * u16::from(eighths)).div_ceil(8);
            *env -= closed as u8;
            if *env == 0 {
                *stage = Stage::Decay;
            }
        }
        Stage::Decay => {
            fade(env, step);
            if *env >= sustain_level * SUSTAIN_UNIT {
                *stage = Stage::Sustain;
            }
        }
        Stage::Sustain | Stage::Release => {
            fade(env, step);
            if *env == SILENT {
                *stage = Stage::Off;
            }
        }
    }
}

fn fade(env: &mut u8, step: u8) {
    *env = (*env + step).min(SILENT);
}

/// How far the envelope moves on this sample: 0 for not at all, up to 8.
fn step_size(rate: u8, key_rate: u8, counter: u32) -> u8 {
    if rate == 0 {
        return 0;
    }
    let effective = (4 * rate + key_rate).min(63);
    let (whole, fraction) = (effective >> 2, effective & 3);
    if whole >= 13 {
        // Every sample moves it, by one of two sizes.
        let small = 1 << (whole - 13);
        return if is_picked(counter, fraction) { 2 * small } else { small };
    }
    // Slower rates move it only on the first sample of a slot.
    let slot_bits = 13 - whole;
    let starts_slot = counter.trailing_zeros() >= u32::from(slot_bits);
    u8::from(starts_slot && is_picked(counter >> slot_bits, fraction))
}

/// Picks 4 + `fraction` of every 8 slots. Each slot adds 4 + `fraction` to a tally, and is
/// picked when the tally passes a multiple of 8; so the gaps differ by one slot at most.
fn is_picked(slot: u32, fraction: u8) -> bool {
    let share = 4 + u32::from(fraction);
    (slot % 8) * share % 8 + share >= 8
}

#[cfg(test)]
mod tests {
    use super::*;

    /// Runs from sample 0 until the stage changes; gives the samples taken and the new state.
    fn run(mut env: u8, from: Stage, rate: u8, key_rate: u8, level: u8) -> (u32, u8, Stage) {
        let mut stage = from;
        for counter in 0..10_000_000 {
            advance(&mut env, &mut stage, rate, key_rate, level, counter);
            if stage != from {
                return (counter + 1, env, stage);
            }
        }
        panic!("{from:?} never ends at rate {rate}, key rate {key_rate}");
    }

    #[test]
    fn four_plus_f_of_eight_slots_are_picked_evenly() {
        for fraction in 0..4 {
            let picked: Vec<u32> = (0..64).filter(|&s| is_picked(s, fraction)).collect();
            assert_eq!(picked.len(), 8 * (4 + usize::from(fraction)));
            assert!(picked.windows(2).all(|w| w[1] - w[0] <= 2));
        }
    }

    #[test]
    fn steps_per_eight_slots_follow_the_rate() {
        for effective in 4..=63u8 {
            let (rate, key_rate) = (effective >> 2, effective & 3);
            let slot = if rate < 13 { 1 << (13 - rate) } else { 1 };
            let sum: u32 = (0..8 * slot).map(|c| u32::from(step_size(rate, key_rate, c))).sum();
            let moving = 4 + u32::from(key_rate);
            let expected = if rate < 13 { moving } else { (8 + moving) << (rate - 13) };
            assert_eq!(sum, expected, "effective rate {effective}");
        }
    }

    #[test]
    fn decay_takes_twice_as_long_for_each_rate_lower() {
        // Rate 12: a step every 4 samples, the first at sample 2; 120 steps make 45 dB.
        assert_eq!(run(0, Stage::Decay, 12, 0, 15), (119 * 4 + 2 + 1, 120, Stage::Sustain));
        assert_eq!(run(0, Stage::Decay, 11, 0, 15), (119 * 8 + 4 + 1, 120, Stage::Sustain));
        assert_eq!(run(0, Stage::Decay, 1, 0, 15).0, 119 * 8192 + 4096 + 1);
        // Rate 13: 12 steps in 8 samples. Rate 15: 48 in 8, so 120 in 20.
        assert_eq!(run(0, Stage::Decay, 13, 0, 15), (80, 120, Stage::Sustain));
        assert_eq!(run(0, Stage::Decay, 15, 0, 15), (20, 120, Stage::Sustain));
    }

    #[test]
    fn key_rate_adds_quarters_and_stops_at_63() {
        assert_eq!(run(0, Stage::Decay, 8, 4, 15), run(0, Stage::Decay, 9, 0, 15));
        assert_eq!(run(0, Stage::Decay, 15, 15, 15), run(0, Stage::Decay, 15, 3, 15));
    }

    #[test]
    fn decay_stops_at_the_sustain_level() {
        for level in 0..=15 {
            let (_, env, stage) = run(0, Stage::Decay, 9, 0, level);
            assert_eq!((env, stage), (8 * level, Stage::Sustain));
        }
    }

    #[test]
    fn sustain_and_release_end_silent() {
        for from in [Stage::Sustain, Stage::Release] {
            for rate in 1..=15 {
                let (_, env, stage) = run(24, from, rate, 0, 3);
                assert_eq!((env, stage), (SILENT, Stage::Off));
            }
        }
    }

    #[test]
    fn attack_always_ends() {
        for rate in 1..=15 {
            for key_rate in 0..=15 {
                for env in [0, 1, 64, 127] {
                    let (_, end, stage) = run(env, Stage::Attack, rate, key_rate, 0);
                    assert_eq!((end, stage), (0, Stage::Decay));
                }
            }
        }
    }

    #[test]
    fn attack_closes_eighths_and_rate_15_is_instant() {
        assert_eq!(run(127, Stage::Attack, 15, 0, 0), (1, 0, Stage::Decay));
        // An eighth of 127, rounded up, is 16; the slot at sample 2 is the first to move.
        let (mut env, mut stage) = (127, Stage::Attack);
        advance(&mut env, &mut stage, 12, 0, 0, 2);
        assert_eq!((env, stage), (111, Stage::Attack));
    }

    #[test]
    fn rate_0_holds_and_off_does_nothing() {
        for held in [Stage::Attack, Stage::Decay, Stage::Sustain, Stage::Release] {
            let (mut env, mut stage) = (40, held);
            (0..100_000).for_each(|c| advance(&mut env, &mut stage, 0, 15, 15, c));
            assert_eq!((env, stage), (40, held));
        }
        let (mut env, mut stage) = (40, Stage::Off);
        (0..100).for_each(|c| advance(&mut env, &mut stage, 15, 15, 0, c));
        assert_eq!((env, stage), (40, Stage::Off));
    }
}
