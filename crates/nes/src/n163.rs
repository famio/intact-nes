//! Namco 163: 8 KiB PRG banks, 1 KiB CHR banks that can point at the console's nametable RAM,
//! nametables from CHR ROM, a 15-bit IRQ counter, and up to eight wavetable channels that take
//! turns on one output. From the NESdev wiki's "INES Mapper 019" and "Namco 163 audio" pages.

use intact_state::snapshot;

use crate::apu::MIX;
use crate::mapper::{Banks, Nt, Sizes};

/// The bytes of RAM in the chip, for the sound and, with a battery, a game's save.
pub const RAM: usize = 128;
/// CPU cycles each channel's turn takes.
const TURN: u8 = 15;

#[derive(Clone, Debug, PartialEq, Eq)]
pub struct N163 {
    /// How loud the board mixes the sound, by its submapper; 2 has none.
    submapper: u8,
    chr: [u8; 8],
    nt: [u8; 4],
    prg: [u8; 3],
    /// $E800's top bits: CHR $E0-$FF read cartridge CHR, not the nametable RAM, per half.
    chr_ram_off: u8,
    write_protect: u8,
    counter: u16,
    irq_enabled: bool,
    irq_line: bool,
    /// The sound's 128 bytes, its channel registers in the top 64.
    ram: [u8; RAM],
    /// The RAM as the game wrote it, which a battery keeps: the sound's running channels change
    /// theirs all the time.
    written: [u8; RAM],
    /// Goes up as `written` changes.
    pub generation: u64,
    /// $F800: the RAM address, bit 7 stepping it on each access.
    address: u8,
    sound_off: bool,
    divider: u8,
    /// The channel taking its turn, 7 down to the lowest enabled.
    channel: u8,
    /// Each channel's last output, -120 to 105.
    outputs: [i16; 8],
}

snapshot!(N163 {
    chr: [u8; 8],
    nt: [u8; 4],
    prg: [u8; 3],
    chr_ram_off: u8,
    write_protect: u8,
    counter: u16,
    irq_enabled: bool,
    irq_line: bool,
    ram: [u8; 128],
    written: [u8; 128],
    address: u8,
    sound_off: bool,
    divider: u8,
    channel: u8,
    outputs: [i16; 8],
} skip { submapper, generation });

impl Default for N163 {
    fn default() -> Self {
        Self::new(0)
    }
}

impl N163 {
    pub fn sane(&self) -> bool {
        self.divider < TURN
            && self.channel < 8
            && self.counter < 0x8000
            && self.outputs.iter().all(|&level| (-120..=120).contains(&level))
    }

    pub fn new(submapper: u8) -> Self {
        Self {
            submapper,
            chr: [0; 8],
            nt: [0; 4],
            prg: [0; 3],
            chr_ram_off: 0,
            write_protect: 0,
            counter: 0,
            irq_enabled: false,
            irq_line: false,
            ram: [0; RAM],
            written: [0; RAM],
            generation: 0,
            address: 0,
            sound_off: false,
            divider: 0,
            channel: 7,
            outputs: [0; 8],
        }
    }

    pub fn keep_wiring(&mut self, old: &Self) {
        self.submapper = old.submapper;
        self.generation = old.generation + (self.written != old.written) as u64;
    }

    /// What a battery keeps.
    pub fn battery_ram(&self) -> [u8; RAM] {
        self.written
    }

    pub fn load_battery_ram(&mut self, ram: [u8; RAM]) {
        (self.ram, self.written) = (ram, ram);
        self.generation += 1;
    }

    pub fn update(&self, b: &mut Banks, s: &Sizes) {
        for (i, &bank) in self.prg.iter().enumerate() {
            b.set_prg8(s, i, (bank & 0x3F) as usize);
        }
        b.set_prg8(s, 3, s.last8());
        for (i, &bank) in self.chr.iter().enumerate() {
            let ram_off = self.chr_ram_off & if i < 4 { 0x40 } else { 0x80 } != 0;
            if bank >= 0xE0 && !ram_off {
                b.chr[i] = ((bank & 1) as usize) << 10;
                b.chr_ciram |= 1 << i;
            } else {
                b.set_chr(s, i, 1, bank as usize);
            }
        }
        for (i, &bank) in self.nt.iter().enumerate() {
            b.nt[i] = if bank >= 0xE0 {
                Nt::Ciram(bank & 1)
            } else {
                Nt::Chr(s.chr1(bank as usize))
            };
        }
        // Writes need $4x in the high bits; the low bits guard 2 KiB each.
        if self.write_protect & 0xF0 == 0x40 {
            b.ram_writable = true;
            b.ram_guard = self.write_protect & 15;
        } else {
            b.ram_writable = false;
        }
    }

    fn access(&mut self) -> usize {
        let at = (self.address & 0x7F) as usize;
        if self.address & 0x80 != 0 {
            self.address = 0x80 | (self.address.wrapping_add(1) & 0x7F);
        }
        at
    }

    /// A write to $4020-$FFFF; `true` when the banks change.
    pub fn write(&mut self, addr: u16, value: u8) -> bool {
        match addr {
            0x4800..=0x4FFF => {
                let at = self.access();
                self.generation += (self.written[at] != value) as u64;
                (self.ram[at], self.written[at]) = (value, value);
                false
            }
            0x5000..=0x57FF => {
                self.counter = (self.counter & 0x7F00) | value as u16;
                self.irq_line = false;
                false
            }
            0x5800..=0x5FFF => {
                self.counter = (self.counter & 0xFF) | (value as u16 & 0x7F) << 8;
                self.irq_enabled = value & 0x80 != 0;
                self.irq_line = false;
                false
            }
            0x8000..=0xBFFF => {
                self.chr[((addr - 0x8000) >> 11) as usize] = value;
                true
            }
            0xC000..=0xDFFF => {
                self.nt[((addr - 0xC000) >> 11) as usize] = value;
                true
            }
            0xE000..=0xE7FF => {
                self.prg[0] = value;
                self.sound_off = value & 0x40 != 0;
                true
            }
            0xE800..=0xEFFF => {
                self.prg[1] = value;
                self.chr_ram_off = value & 0xC0;
                true
            }
            0xF000..=0xF7FF => {
                self.prg[2] = value;
                true
            }
            0xF800.. => {
                self.address = value;
                self.write_protect = value;
                true
            }
            _ => false,
        }
    }

    pub fn read(&mut self, addr: u16) -> Option<u8> {
        match addr {
            0x4800..=0x4FFF => {
                let at = self.access();
                Some(self.ram[at])
            }
            0x5000..=0x57FF => Some(self.counter as u8),
            0x5800..=0x5FFF => Some((self.counter >> 8) as u8 | (self.irq_enabled as u8) << 7),
            _ => None,
        }
    }

    #[inline]
    pub fn tick(&mut self) {
        if self.irq_enabled && self.counter < 0x7FFF {
            self.counter += 1;
            if self.counter == 0x7FFF {
                self.irq_line = true;
            }
        }
        self.divider += 1;
        if self.divider == TURN {
            self.divider = 0;
            if !self.sound_off {
                self.turn();
            }
        }
    }

    fn channels(&self) -> u8 {
        (self.ram[0x7F] >> 4 & 7) + 1
    }

    fn turn(&mut self) {
        let ch = self.channel as usize;
        let base = 0x40 + ch * 8;
        let r = &self.ram[base..base + 8];
        let freq = r[0] as u32 | (r[2] as u32) << 8 | (r[4] as u32 & 3) << 16;
        let length = (256 - (r[4] & 0xFC) as u32) << 16;
        let mut phase = r[1] as u32 | (r[3] as u32) << 8 | (r[5] as u32) << 16;
        phase = (phase + freq) % length;
        let index = ((phase >> 16) + r[6] as u32) & 0xFF;
        let sample = (self.ram[(index >> 1) as usize] >> ((index & 1) * 4)) & 15;
        let volume = (r[7] & 15) as i16;
        self.ram[base + 1] = phase as u8;
        self.ram[base + 3] = (phase >> 8) as u8;
        self.ram[base + 5] = (phase >> 16) as u8;
        self.outputs[ch] = (sample as i16 - 8) * volume;
        let lowest = 8 - self.channels();
        self.channel = if self.channel <= lowest { 7 } else { self.channel - 1 };
    }

    pub fn irq(&self) -> bool {
        self.irq_line
    }

    /// The channels take turns, so each is heard for its share of the time.
    pub fn audio(&self) -> f32 {
        let gain = match self.submapper {
            2 => return 0.0,
            4 => 16.5,
            5 => 19.0,
            _ => 12.0,
        };
        let count = self.channels();
        let sum: i16 = self.outputs[(8 - count) as usize..].iter().sum();
        // A one-channel square of the loudest samples is `gain` dB over the APU's loudest pulse.
        let unit = MIX.pulse[15] * 10f32.powf(gain / 20.0) / 225.0;
        sum as f32 / count as f32 * unit
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn one_channel_plays_its_wave_at_its_frequency() {
        let mut n = N163::new(0);
        let mut poke = |at: u8, value: u8| {
            n.write(0xF800, at);
            n.write(0x4800, value);
        };
        // A 16-sample square at RAM 0: eight 15s then eight 0s.
        for i in 0..4 {
            poke(i, 0xFF);
            poke(4 + i, 0x00);
        }
        // Channel 8 (the only one), length 16, frequency f = n * p / (15 * 65536 * 16).
        // p = 8738 gives 1789773 * 8738 / 15728640 = 994 Hz.
        poke(0x78, (8738 & 0xFF) as u8);
        poke(0x7A, (8738 >> 8) as u8);
        poke(0x7C, 256u16.wrapping_sub(16) as u8);
        poke(0x7E, 0);
        poke(0x7F, 0x0F);
        let mut rises = 0;
        let mut last = 0.0;
        for _ in 0..crate::apu::CPU_HZ {
            n.tick();
            let now = n.audio();
            if now > last {
                rises += 1;
            }
            last = now;
        }
        assert!((990..=998).contains(&rises), "{rises} Hz");
    }

    #[test]
    fn the_counter_counts_up_to_its_irq() {
        let mut n = N163::new(0);
        n.write(0x5000, 0xFD);
        n.write(0x5800, 0xFF);
        n.tick();
        assert!(!n.irq());
        n.tick();
        assert!(n.irq());
        assert_eq!(n.read(0x5800), Some(0xFF));
    }

    #[test]
    fn the_stepping_address_wraps_from_7f_to_0() {
        let mut n = N163::new(0);
        n.write(0xF800, 0xFF);
        n.write(0x4800, 1);
        n.write(0x4800, 2);
        assert_eq!((n.ram[0x7F], n.ram[0]), (1, 2));
    }

    #[test]
    fn the_ram_guard_refuses_writes_by_2_kib() {
        let mut b = Banks::default();
        let s = Sizes { prg: 0x20000, chr: 0x20000, chr_beside: 0, ram: 0x2000, kept: 0 };
        let mut n = N163::new(0);
        n.write(0xF800, 0x41);
        n.update(&mut b, &s);
        assert!(b.ram_writable);
        assert_eq!(b.ram_guard, 1);
        n.write(0xF800, 0x00);
        n.update(&mut b, &s);
        assert!(!b.ram_writable);
    }
}
