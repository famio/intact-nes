//! Sunsoft's FME-7, and the 5B that adds sound to it: three square waves, noise and an envelope
//! on the AY-3-8910's design. From the NESdev wiki's "Sunsoft FME-7" and "Sunsoft 5B audio"
//! pages.

use intact_state::snapshot;

use crate::cart::Mirroring;
use crate::mapper::{Banks, Sizes};

/// A 5B channel at full volume, in the APU mixer's units: louder than an APU pulse, as the
/// chip is.
const PEAK: f32 = 0.25;

/// The 5B's 32 levels, 1.5 dB apart, the two lowest silent.
fn levels() -> &'static [f32; 32] {
    static LEVELS: std::sync::OnceLock<[f32; 32]> = std::sync::OnceLock::new();
    LEVELS.get_or_init(|| {
        std::array::from_fn(|l| {
            if l < 2 {
                0.0
            } else {
                PEAK * 10f32.powf(-((31 - l) as f32) * 1.5 / 20.0)
            }
        })
    })
}

#[derive(Clone, Debug, Default, PartialEq, Eq)]
pub struct S5b {
    regs: [u8; 16],
    select: u8,
    /// The chip steps every 16 CPU cycles.
    prescaler: u8,
    tone_counters: [u16; 3],
    tone_out: [bool; 3],
    noise_counter: u8,
    lfsr: u32,
    env_counter: u16,
    env_pos: u8,
    env_attack: bool,
    env_held: bool,
}

snapshot!(S5b {
    regs: [u8; 16],
    select: u8,
    prescaler: u8,
    tone_counters: [u16; 3],
    tone_out: [bool; 3],
    noise_counter: u8,
    lfsr: u32,
    env_counter: u16,
    env_pos: u8,
    env_attack: bool,
    env_held: bool,
});

impl S5b {
    fn sane(&self) -> bool {
        self.prescaler < 16
            && self.tone_counters.iter().all(|&count| count < 0x1000)
            && self.noise_counter < 64
            && self.lfsr < 1 << 17
            && self.env_counter < u16::MAX
            && self.env_pos < 32
    }

    fn select(&mut self, value: u8) {
        self.select = value;
    }

    fn write(&mut self, value: u8) {
        // A select with its high bits set locks the data port.
        if self.select & 0xF0 != 0 {
            return;
        }
        let reg = (self.select & 15) as usize;
        self.regs[reg] = value;
        if reg == 13 {
            self.env_pos = 0;
            self.env_held = false;
            self.env_attack = value & 4 != 0;
        }
    }

    fn tone_period(&self, ch: usize) -> u16 {
        (self.regs[ch * 2] as u16 | (self.regs[ch * 2 + 1] as u16 & 15) << 8).max(1)
    }

    #[inline]
    fn tick(&mut self) {
        self.prescaler += 1;
        if self.prescaler < 16 {
            return;
        }
        self.prescaler = 0;
        for ch in 0..3 {
            self.tone_counters[ch] += 1;
            if self.tone_counters[ch] >= self.tone_period(ch) {
                self.tone_counters[ch] = 0;
                self.tone_out[ch] = !self.tone_out[ch];
            }
        }
        // Noise takes a new bit every 32 cycles a period.
        self.noise_counter += 1;
        if self.noise_counter >= (self.regs[6] & 0x1F).max(1) * 2 {
            self.noise_counter = 0;
            if self.lfsr == 0 {
                self.lfsr = 1;
            }
            let bit = (self.lfsr ^ self.lfsr >> 3) & 1;
            self.lfsr = self.lfsr >> 1 | bit << 16;
        }
        let env_period = (self.regs[11] as u16 | (self.regs[12] as u16) << 8).max(1);
        self.env_counter += 1;
        if self.env_counter >= env_period {
            self.env_counter = 0;
            self.step_envelope();
        }
    }

    fn step_envelope(&mut self) {
        if self.env_held {
            return;
        }
        if self.env_pos < 31 {
            self.env_pos += 1;
            return;
        }
        let shape = self.regs[13];
        if shape & 8 == 0 {
            // One ramp, then silence.
            self.env_held = true;
            self.env_attack = false;
            self.env_pos = 31;
        } else if shape & 1 != 0 {
            // One ramp, then held: at its end, or at its start when it alternates.
            self.env_held = true;
            if shape & 2 != 0 {
                self.env_attack = !self.env_attack;
            }
        } else {
            if shape & 2 != 0 {
                self.env_attack = !self.env_attack;
            }
            self.env_pos = 0;
        }
    }

    fn envelope_level(&self) -> u8 {
        if self.env_attack { self.env_pos } else { 31 - self.env_pos }
    }

    fn output(&self) -> f32 {
        let levels = levels();
        let mixer = self.regs[7];
        let noise = self.lfsr & 1 != 0;
        let mut sum = 0.0;
        for ch in 0..3 {
            let tone_off = mixer & (1 << ch) != 0;
            let noise_off = mixer & (8 << ch) != 0;
            if (self.tone_out[ch] || tone_off) && (noise || noise_off) {
                let v = self.regs[8 + ch];
                let level = if v & 0x10 != 0 {
                    self.envelope_level()
                } else if v & 15 == 0 {
                    0
                } else {
                    (v & 15) * 2 + 1
                };
                sum += levels[level as usize];
            }
        }
        sum
    }
}

#[derive(Clone, Debug, Default, PartialEq, Eq)]
pub struct Fme7 {
    command: u8,
    chr: [u8; 8],
    /// $6000's window: RAM enable, RAM or ROM, bank.
    low: u8,
    prg: [u8; 3],
    mirroring: u8,
    irq_control: u8,
    counter: u16,
    irq_line: bool,
    sound: S5b,
}

snapshot!(Fme7 {
    command: u8,
    chr: [u8; 8],
    low: u8,
    prg: [u8; 3],
    mirroring: u8,
    irq_control: u8,
    counter: u16,
    irq_line: bool,
    sound: S5b,
});

impl Fme7 {
    pub fn sane(&self) -> bool {
        self.sound.sane()
    }

    pub fn update(&self, b: &mut Banks, s: &Sizes) {
        for (i, &bank) in self.chr.iter().enumerate() {
            b.set_chr(s, i, 1, bank as usize);
        }
        for (i, &bank) in self.prg.iter().enumerate() {
            b.set_prg8(s, i, (bank & 0x3F) as usize);
        }
        b.set_prg8(s, 3, s.last8());
        if self.low & 0x40 != 0 {
            b.low_rom = None;
            b.ram_enabled = self.low & 0x80 != 0;
        } else {
            b.low_rom = Some(s.prg8((self.low & 0x3F) as usize));
        }
        b.mirror(match self.mirroring & 3 {
            0 => Mirroring::Vertical,
            1 => Mirroring::Horizontal,
            2 => Mirroring::SingleA,
            _ => Mirroring::SingleB,
        });
    }

    /// A write to $8000-$FFFF; `true` when the banks change.
    pub fn write(&mut self, addr: u16, value: u8) -> bool {
        match addr & 0xE000 {
            0x8000 => self.command = value & 15,
            0xA000 => match self.command {
                0..=7 => self.chr[self.command as usize] = value,
                8 => self.low = value,
                9..=11 => self.prg[self.command as usize - 9] = value,
                12 => self.mirroring = value,
                13 => {
                    self.irq_control = value;
                    self.irq_line = false;
                }
                14 => self.counter = (self.counter & 0xFF00) | value as u16,
                _ => self.counter = (self.counter & 0xFF) | (value as u16) << 8,
            },
            0xC000 => self.sound.select(value),
            _ => self.sound.write(value),
        }
        addr & 0xE000 == 0xA000
    }

    #[inline]
    pub fn tick(&mut self) {
        if self.irq_control & 0x80 != 0 {
            let (next, wrapped) = self.counter.overflowing_sub(1);
            self.counter = next;
            if wrapped && self.irq_control & 1 != 0 {
                self.irq_line = true;
            }
        }
        self.sound.tick();
    }

    pub fn irq(&self) -> bool {
        self.irq_line
    }

    pub fn audio(&self) -> f32 {
        self.sound.output()
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn a_tone_toggles_every_16_cycles_a_period() {
        let mut fme7 = Fme7::default();
        let mut write = |reg: u8, value: u8| {
            fme7.write(0xC000, reg);
            fme7.write(0xE000, value);
        };
        // Tone A only, period 100: 1789773 / 3200 = 559 Hz.
        write(0, 100);
        write(1, 0);
        write(7, 0b11_1110);
        write(8, 15);
        let mut rises = 0;
        let mut last = 0.0;
        for _ in 0..crate::apu::CPU_HZ {
            fme7.tick();
            let now = fme7.audio();
            if now > last {
                rises += 1;
            }
            last = now;
        }
        assert!((555..=563).contains(&rises), "{rises} Hz");
    }

    #[test]
    fn the_counter_raises_its_irq_as_it_wraps() {
        let mut fme7 = Fme7::default();
        fme7.write(0x8000, 14);
        fme7.write(0xA000, 10);
        fme7.write(0x8000, 15);
        fme7.write(0xA000, 0);
        fme7.write(0x8000, 13);
        fme7.write(0xA000, 0x81);
        for _ in 0..10 {
            fme7.tick();
        }
        assert!(!fme7.irq());
        fme7.tick();
        assert!(fme7.irq());
    }
}
