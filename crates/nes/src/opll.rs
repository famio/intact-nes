//! VRC7's sound (NESdev wiki, "VRC7 audio"): six two-operator FM channels on the YM2413's design,
//! with fifteen built-in instruments and one the game sets. The chip runs a sample of every
//! channel each 36 CPU cycles (49,716 Hz on NTSC).

use intact_state::snapshot;

use crate::opll_envelope::{self as envelope, Stage};

/// The built-in instruments 1-15: modulator and carrier bytes, as the chip's ROM holds them. They
/// are Konami's settings, read out of a chip and published on that page.
const PATCHES: [[u8; 8]; 15] = [
    [0x03, 0x21, 0x05, 0x06, 0xE8, 0x81, 0x42, 0x27],
    [0x13, 0x41, 0x14, 0x0D, 0xD8, 0xF6, 0x23, 0x12],
    [0x11, 0x11, 0x08, 0x08, 0xFA, 0xB2, 0x20, 0x12],
    [0x31, 0x61, 0x0C, 0x07, 0xA8, 0x64, 0x61, 0x27],
    [0x32, 0x21, 0x1E, 0x06, 0xE1, 0x76, 0x01, 0x28],
    [0x02, 0x01, 0x06, 0x00, 0xA3, 0xE2, 0xF4, 0xF4],
    [0x21, 0x61, 0x1D, 0x07, 0x82, 0x81, 0x11, 0x07],
    [0x23, 0x21, 0x22, 0x17, 0xA2, 0x72, 0x01, 0x17],
    [0x35, 0x11, 0x25, 0x00, 0x40, 0x73, 0x72, 0x01],
    [0xB5, 0x01, 0x0F, 0x0F, 0xA8, 0xA5, 0x51, 0x02],
    [0x17, 0xC1, 0x24, 0x07, 0xF8, 0xF8, 0x22, 0x12],
    [0x71, 0x23, 0x11, 0x06, 0x65, 0x74, 0x18, 0x16],
    [0x01, 0x02, 0xD3, 0x05, 0xC9, 0x95, 0x03, 0x02],
    [0x61, 0x63, 0x0C, 0x00, 0x94, 0xC0, 0x33, 0xF6],
    [0x21, 0x72, 0x0D, 0x00, 0xC1, 0xD5, 0x56, 0x06],
];

/// Frequency multipliers, doubled: the first is a half.
const MULTIPLIERS: [u32; 16] = [1, 2, 4, 6, 8, 10, 12, 14, 16, 18, 20, 20, 24, 24, 30, 30];

/// Key scaling at block 7 by the top four bits of the frequency, in 0.75 dB steps for 6 dB an
/// octave.
const KEY_SCALE: [u8; 16] = [0, 24, 32, 37, 40, 43, 45, 47, 48, 50, 51, 52, 53, 54, 55, 56];

/// CPU cycles a sample of all channels takes.
const CYCLES: u8 = 36;

/// A full-volume channel's peak, in the APU mixer's units.
const PEAK: f32 = 0.12;

/// The attenuation's units: 1/256 of an octave, that is of 6 dB.
struct Tables {
    /// -log2(sin) of the first quarter wave.
    log_sin: [u16; 256],
    /// 2^(-i/256) scaled to 4096.
    exp: [u16; 256],
}

fn tables() -> &'static Tables {
    static TABLES: std::sync::OnceLock<Tables> = std::sync::OnceLock::new();
    TABLES.get_or_init(|| Tables {
        log_sin: std::array::from_fn(|i| {
            let s = (((i as f64) + 0.5) * std::f64::consts::PI / 512.0).sin();
            (-s.log2() * 256.0).round().min(u16::MAX as f64) as u16
        }),
        exp: std::array::from_fn(|i| (4096.0 * (-(i as f64) / 256.0).exp2()).round() as u16),
    })
}

intact_state::snapshot_enum!(Stage { Attack, Decay, Sustain, Release, Off });

#[derive(Clone, Debug, PartialEq, Eq)]
struct Operator {
    phase: u32,
    /// Attenuation, 0.375 dB a step: 0 loudest, 127 silent.
    env: u8,
    stage: Stage,
    /// The last two outputs, for the modulator's feedback.
    out: [i16; 2],
}

impl Default for Operator {
    fn default() -> Self {
        Self {
            phase: 0,
            env: 127,
            stage: Stage::Off,
            out: [0; 2],
        }
    }
}

snapshot!(Operator {
    phase: u32,
    env: u8,
    stage: Stage,
    out: [i16; 2],
});

#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Opll {
    regs: [u8; 0x40],
    /// Modulator and carrier of each channel.
    ops: [[Operator; 2]; 6],
    divider: u8,
    /// Samples run, which time the envelopes, tremolo and vibrato.
    counter: u32,
    /// The last sample, all channels summed.
    out: i32,
}

impl Default for Opll {
    fn default() -> Self {
        Self {
            regs: [0; 0x40],
            ops: Default::default(),
            divider: 0,
            counter: 0,
            out: 0,
        }
    }
}

snapshot!(Opll {
    regs: [u8; 0x40],
    ops: [[Operator; 2]; 6],
    divider: u8,
    counter: u32,
    out: i32,
});

impl Opll {
    pub fn sane(&self) -> bool {
        self.divider < CYCLES
            && self.ops.iter().flatten().all(|op| {
                op.env < 128 && op.out.iter().all(|&level| (-4096..=4096).contains(&level))
            })
    }

    pub fn reset(&mut self) {
        *self = Self::default();
    }

    pub fn write(&mut self, reg: u8, value: u8) {
        let reg = reg as usize;
        if reg >= 0x40 {
            return;
        }
        let ch = reg & 0x0F;
        if (0x20..0x26).contains(&reg) {
            let was = self.regs[reg] & 0x10 != 0;
            let now = value & 0x10 != 0;
            if now && !was {
                for op in &mut self.ops[ch] {
                    op.stage = Stage::Attack;
                    op.phase = 0;
                }
            } else if was && !now {
                for op in &mut self.ops[ch] {
                    if op.stage != Stage::Off {
                        op.stage = Stage::Release;
                    }
                }
            }
        }
        self.regs[reg] = value;
    }

    fn patch(&self, ch: usize) -> [u8; 8] {
        match self.regs[0x30 + ch] >> 4 {
            0 => std::array::from_fn(|i| self.regs[i]),
            n => PATCHES[n as usize - 1],
        }
    }

    #[inline]
    pub fn tick(&mut self) {
        self.divider += 1;
        if self.divider == CYCLES {
            self.divider = 0;
            self.sample();
        }
    }

    pub fn output(&self) -> f32 {
        self.out as f32 * (PEAK / 4096.0)
    }

    fn sample(&mut self) {
        self.counter = self.counter.wrapping_add(1);
        let t = tables();
        // Tremolo: a triangle of 0 to 13 steps (4.8 dB) at about 3.7 Hz.
        let am_pos = (self.counter >> 9) % 26;
        let am = if am_pos < 13 { am_pos } else { 26 - am_pos } as u16;
        // Vibrato: eight steps at about 6 Hz.
        let pm = [0i32, 1, 1, 1, 0, -1, -1, -1][(self.counter >> 10 & 7) as usize];
        let mut sum = 0i32;
        for ch in 0..6 {
            let patch = self.patch(ch);
            let fnum = self.regs[0x10 + ch] as u32 | (self.regs[0x20 + ch] as u32 & 1) << 8;
            let block = (self.regs[0x20 + ch] >> 1 & 7) as u32;
            let sustain_on = self.regs[0x20 + ch] & 0x20 != 0;
            let volume = (self.regs[0x30 + ch] & 15) as u16;
            let ksl_base = KEY_SCALE[(fnum >> 5) as usize] as i32 - 8 * (7 - block as i32);
            let ksl_base = ksl_base.max(0) as u16 * 2;
            let feedback = patch[3] & 7;
            let mut modulation = 0i32;
            for i in 0..2 {
                let flags = patch[i];
                let fnum = if flags & 0x40 != 0 {
                    (fnum as i32 + pm * (fnum >> 7) as i32) as u32
                } else {
                    fnum
                };
                let op = &mut self.ops[ch][i];
                op.phase = op.phase.wrapping_add((fnum * MULTIPLIERS[(flags & 15) as usize]) << block >> 1)
                    & 0x7FFFF;
                let key_rate = (block << 1 | fnum >> 8) as u8 >> if flags & 0x10 != 0 { 0 } else { 2 };
                let ad = patch[4 + i];
                let sr = patch[6 + i];
                let sustained = flags & 0x20 != 0;
                let rate = match op.stage {
                    Stage::Attack => ad >> 4,
                    Stage::Decay => ad & 15,
                    Stage::Sustain => {
                        if sustained {
                            0
                        } else {
                            sr & 15
                        }
                    }
                    Stage::Release => {
                        if sustain_on {
                            5
                        } else if sustained {
                            sr & 15
                        } else {
                            7
                        }
                    }
                    Stage::Off => 0,
                };
                envelope::advance(
                    &mut op.env,
                    &mut op.stage,
                    rate,
                    key_rate,
                    sr >> 4,
                    self.counter,
                );
                let ksl = match if i == 0 { patch[2] >> 6 } else { patch[3] >> 6 } {
                    0 => 0,
                    1 => ksl_base >> 2,
                    2 => ksl_base >> 1,
                    _ => ksl_base,
                };
                let level = if i == 0 { (patch[2] & 0x3F) as u16 * 2 } else { volume * 8 };
                let tremolo = if flags & 0x80 != 0 { am } else { 0 };
                let attenuation = (op.env as u16 + tremolo + ksl + level).min(127);
                let input = if i == 0 {
                    let fb = if feedback == 0 {
                        0
                    } else {
                        (op.out[0] as i32 + op.out[1] as i32) >> (9 - feedback)
                    };
                    (op.phase >> 9) as i32 + fb
                } else {
                    (op.phase >> 9) as i32 + modulation
                };
                let rectified = if i == 0 { patch[3] & 0x08 != 0 } else { patch[3] & 0x10 != 0 };
                let out = if op.stage == Stage::Off {
                    0
                } else {
                    Self::wave(t, input as u32 & 0x3FF, attenuation, rectified)
                };
                op.out = [out as i16, op.out[0]];
                if i == 0 {
                    // A full modulator swings the carrier's phase by 4π each way, as the feedback's
                    // strongest setting does the modulator's; not checked against a chip.
                    modulation = out >> 1;
                } else {
                    sum += out;
                }
            }
        }
        self.out = sum;
    }

    /// One operator's output, -4096 to 4096, at a 10-bit phase and an attenuation in 0.375 dB steps.
    fn wave(t: &Tables, phase: u32, attenuation: u16, rectified: bool) -> i32 {
        let negative = phase & 0x200 != 0;
        if negative && rectified {
            return 0;
        }
        let quarter = if phase & 0x100 != 0 { 0xFF - (phase & 0xFF) } else { phase & 0xFF };
        let log = t.log_sin[quarter as usize] as u32 + ((attenuation as u32) << 4);
        let amp = if log >= 256 * 13 {
            0
        } else {
            (t.exp[(log & 0xFF) as usize] >> (log >> 8)) as i32
        };
        if negative { -amp } else { amp }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    /// The pitch of a note keyed on, from the carrier's zero crossings.
    #[test]
    fn a_note_sounds_at_the_frequency_its_registers_give() {
        let mut opll = Opll::default();
        // Instrument 3 (a plain tone), loudest; fnum 288, block 4: 49716 * 288 / 2^15 = 437 Hz.
        opll.write(0x30, 0x30);
        opll.write(0x10, (288u16 & 0xFF) as u8);
        opll.write(0x20, 0x10 | 4 << 1 | 1);
        let mut last = 0;
        let mut crossings = 0;
        let samples = 49716;
        let mut loudest = 0;
        for _ in 0..samples * CYCLES as u32 {
            opll.tick();
            if opll.divider == 0 {
                if last < 0 && opll.out >= 0 {
                    crossings += 1;
                }
                last = opll.out;
                loudest = loudest.max(opll.out.abs());
            }
        }
        assert!((430..=445).contains(&crossings), "{crossings} Hz");
        assert!(loudest > 1000, "it is heard: {loudest}");
    }

    #[test]
    fn a_note_let_go_dies_away() {
        let mut opll = Opll::default();
        opll.write(0x30, 0x30);
        opll.write(0x10, 0x80);
        opll.write(0x20, 0x10 | 4 << 1);
        for _ in 0..4000 * CYCLES as u32 {
            opll.tick();
        }
        opll.write(0x20, 4 << 1);
        for _ in 0..49716 * CYCLES as u32 {
            opll.tick();
        }
        assert_eq!(opll.out, 0);
        assert!(opll.ops[0].iter().all(|op| op.stage == Stage::Off));
    }
}
