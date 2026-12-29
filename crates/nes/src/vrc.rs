//! Konami's VRC6 and VRC7: their banks, the IRQ counter they share, and their sound. From the
//! NESdev wiki's "VRC2 and VRC4", "VRC3", "VRC6", "VRC6 audio", "VRC7" and "VRC IRQ" pages.

use intact_state::snapshot;

use crate::apu::MIX;
use crate::cart::Mirroring;
use crate::mapper::{Banks, Low, Sizes};
use crate::opll::Opll;

/// The VRC IRQ: an 8-bit counter counting up to $FF, by CPU cycles or by scanlines a prescaler
/// makes of them (341 PPU dots, three to a CPU cycle).
#[derive(Clone, Debug, Default, PartialEq, Eq)]
pub struct VrcIrq {
    latch: u8,
    /// Bit 0 re-enables on acknowledge, bit 1 enables, bit 2 counts cycles.
    control: u8,
    counter: u8,
    prescaler: i16,
    pub line: bool,
}

snapshot!(VrcIrq {
    latch: u8,
    control: u8,
    counter: u8,
    prescaler: i16,
    line: bool,
});

impl VrcIrq {
    fn sane(&self) -> bool {
        (0..=341).contains(&self.prescaler)
    }

    pub fn write_latch(&mut self, value: u8) {
        self.latch = value;
    }

    pub fn write_control(&mut self, value: u8) {
        self.control = value & 7;
        self.line = false;
        if value & 2 != 0 {
            self.counter = self.latch;
            self.prescaler = 341;
        }
    }

    pub fn acknowledge(&mut self) {
        self.line = false;
        self.control = (self.control & !2) | (self.control & 1) << 1;
    }

    #[inline]
    pub fn tick(&mut self) {
        if self.control & 2 == 0 {
            return;
        }
        if self.control & 4 != 0 {
            self.clock();
        } else {
            self.prescaler -= 3;
            if self.prescaler <= 0 {
                self.prescaler += 341;
                self.clock();
            }
        }
    }

    fn clock(&mut self) {
        if self.counter == 0xFF {
            self.counter = self.latch;
            self.line = true;
        } else {
            self.counter += 1;
        }
    }
}

fn mirroring(bits: u8) -> Mirroring {
    match bits & 3 {
        0 => Mirroring::Vertical,
        1 => Mirroring::Horizontal,
        2 => Mirroring::SingleA,
        _ => Mirroring::SingleB,
    }
}

/// A VRC6 pulse: 16 steps, the duty the steps at or under it, or always on in its mode.
#[derive(Clone, Debug, Default, PartialEq, Eq)]
struct Vrc6Pulse {
    control: u8,
    period: u16,
    enabled: bool,
    timer: u16,
    step: u8,
}

snapshot!(Vrc6Pulse {
    control: u8,
    period: u16,
    enabled: bool,
    timer: u16,
    step: u8,
});

impl Vrc6Pulse {
    fn write(&mut self, reg: u16, value: u8) {
        match reg {
            0 => self.control = value,
            1 => self.period = (self.period & 0xF00) | value as u16,
            _ => {
                self.period = (self.period & 0xFF) | ((value as u16 & 15) << 8);
                self.enabled = value & 0x80 != 0;
                if !self.enabled {
                    self.step = 15;
                }
            }
        }
    }

    fn clock(&mut self, shift: u8) {
        if !self.enabled {
            return;
        }
        if self.timer == 0 {
            self.timer = self.period >> shift;
            self.step = self.step.wrapping_sub(1) & 15;
        } else {
            self.timer -= 1;
        }
    }

    fn output(&self) -> u8 {
        let on = self.control & 0x80 != 0 || self.step <= (self.control >> 4 & 7);
        if self.enabled && on {
            self.control & 15
        } else {
            0
        }
    }
}

/// The VRC6 sawtooth: an accumulator that adds its rate every other clock and clears on the 14th.
#[derive(Clone, Debug, Default, PartialEq, Eq)]
struct Saw {
    rate: u8,
    period: u16,
    enabled: bool,
    timer: u16,
    step: u8,
    acc: u8,
}

snapshot!(Saw {
    rate: u8,
    period: u16,
    enabled: bool,
    timer: u16,
    step: u8,
    acc: u8,
});

impl Saw {
    fn write(&mut self, reg: u16, value: u8) {
        match reg {
            0 => self.rate = value & 0x3F,
            1 => self.period = (self.period & 0xF00) | value as u16,
            _ => {
                self.period = (self.period & 0xFF) | ((value as u16 & 15) << 8);
                self.enabled = value & 0x80 != 0;
                if !self.enabled {
                    self.acc = 0;
                    self.step = 0;
                }
            }
        }
    }

    fn clock(&mut self, shift: u8) {
        if !self.enabled {
            return;
        }
        if self.timer == 0 {
            self.timer = self.period >> shift;
            self.step += 1;
            if self.step == 14 {
                self.step = 0;
                self.acc = 0;
            } else if self.step & 1 == 0 {
                self.acc = self.acc.wrapping_add(self.rate);
            }
        } else {
            self.timer -= 1;
        }
    }

    fn output(&self) -> u8 {
        if self.enabled { self.acc >> 3 } else { 0 }
    }
}

#[derive(Clone, Debug, Default, PartialEq, Eq)]
pub struct Vrc6 {
    /// Mapper 26 swaps the two address lines that pick a register.
    swapped: bool,
    prg16: u8,
    prg8: u8,
    chr: [u8; 8],
    /// $B003: RAM enable, CHR and nametable modes, mirroring.
    ppu: u8,
    pub irq: VrcIrq,
    pulses: [Vrc6Pulse; 2],
    saw: Saw,
    /// $9003: halt, and the 16 and 256 times frequency modes.
    frequency: u8,
}

snapshot!(Vrc6 {
    prg16: u8,
    prg8: u8,
    chr: [u8; 8],
    ppu: u8,
    irq: VrcIrq,
    pulses: [Vrc6Pulse; 2],
    saw: Saw,
    frequency: u8,
} skip { swapped });

impl Vrc6 {
    pub fn sane(&self) -> bool {
        self.irq.sane() && self.pulses.iter().all(|pulse| pulse.step < 16) && self.saw.step < 14
    }

    pub fn new(swapped: bool) -> Self {
        Self {
            swapped,
            ..Self::default()
        }
    }

    pub fn keep_wiring(&mut self, old: &Self) {
        self.swapped = old.swapped;
    }

    pub fn update(&self, b: &mut Banks, s: &Sizes) {
        b.set_prg16(s, 0, (self.prg16 & 0x0F) as usize);
        b.set_prg8(s, 2, (self.prg8 & 0x1F) as usize);
        b.set_prg8(s, 3, s.last8());
        for (i, &bank) in self.chr.iter().enumerate() {
            b.set_chr(s, i, 1, bank as usize);
        }
        // Games only ever used the first CHR mode, with the nametables in the console.
        b.mirror(mirroring(self.ppu >> 2));
        b.ram_enabled = self.ppu & 0x80 != 0;
    }

    /// A write to $8000-$FFFF; `true` when the banks change.
    pub fn write(&mut self, addr: u16, value: u8) -> bool {
        let reg = if self.swapped {
            (addr & 1) << 1 | (addr >> 1 & 1)
        } else {
            addr & 3
        };
        match (addr & 0xF000, reg) {
            (0x8000, _) => self.prg16 = value,
            (0x9000, 3) => self.frequency = value,
            (0x9000, r) => self.pulses[0].write(r, value),
            (0xA000, 3) => {}
            (0xA000, r) => self.pulses[1].write(r, value),
            (0xB000, 3) => self.ppu = value,
            (0xB000, r) => self.saw.write(r, value),
            (0xC000, _) => self.prg8 = value,
            (0xD000, r) => self.chr[r as usize] = value,
            (0xE000, r) => self.chr[4 + r as usize] = value,
            (_, 0) => self.irq.write_latch(value),
            (_, 1) => self.irq.write_control(value),
            (_, 2) => self.irq.acknowledge(),
            _ => {}
        }
        matches!(addr & 0xF000, 0x8000 | 0xB000 | 0xC000 | 0xD000 | 0xE000)
    }

    #[inline]
    pub fn tick(&mut self) {
        self.irq.tick();
        if self.frequency & 1 != 0 {
            return;
        }
        let shift = if self.frequency & 4 != 0 {
            8
        } else if self.frequency & 2 != 0 {
            4
        } else {
            0
        };
        self.pulses[0].clock(shift);
        self.pulses[1].clock(shift);
        self.saw.clock(shift);
    }

    /// A VRC6 pulse at full volume is about as loud as the APU's, and its DAC is linear.
    pub fn audio(&self) -> f32 {
        let level =
            self.pulses[0].output() as u16 + self.pulses[1].output() as u16 + self.saw.output() as u16;
        level as f32 * (MIX.pulse[15] / 15.0)
    }
}

#[derive(Clone, Debug, Default, PartialEq, Eq)]
pub struct Vrc7 {
    /// The address line of each pair's second register: A4 on VRC7a, A3 on VRC7b; both when
    /// the header doesn't say.
    second: u16,
    prg: [u8; 3],
    chr: [u8; 8],
    /// $E000: WRAM enable, sound reset, mirroring.
    control: u8,
    pub irq: VrcIrq,
    opll: Opll,
    /// The register $9010 picked for $9030.
    select: u8,
}

snapshot!(Vrc7 {
    prg: [u8; 3],
    chr: [u8; 8],
    control: u8,
    irq: VrcIrq,
    opll: Opll,
    select: u8,
} skip { second });

impl Vrc7 {
    pub fn sane(&self) -> bool {
        self.irq.sane() && self.opll.sane()
    }

    pub fn new(submapper: u8) -> Self {
        Self {
            second: match submapper {
                1 => 0x08,
                2 => 0x10,
                _ => 0x18,
            },
            ..Self::default()
        }
    }

    pub fn keep_wiring(&mut self, old: &Self) {
        self.second = old.second;
    }

    pub fn update(&self, b: &mut Banks, s: &Sizes) {
        for (i, &bank) in self.prg.iter().enumerate() {
            b.set_prg8(s, i, (bank & 0x3F) as usize);
        }
        b.set_prg8(s, 3, s.last8());
        for (i, &bank) in self.chr.iter().enumerate() {
            b.set_chr(s, i, 1, bank as usize);
        }
        b.mirror(mirroring(self.control));
        b.ram_enabled = self.control & 0x80 != 0;
    }

    /// A write to $8000-$FFFF; `true` when the banks change.
    pub fn write(&mut self, addr: u16, value: u8) -> bool {
        // The sound's ports sit at $9010 and $9030 on either board.
        match addr & 0xF030 {
            0x9010 => {
                self.select = value;
                return false;
            }
            0x9030 => {
                if self.control & 0x40 == 0 {
                    self.opll.write(self.select, value);
                }
                return false;
            }
            _ => {}
        }
        let odd = addr & self.second != 0;
        match (addr & 0xF000, odd) {
            (0x8000, false) => self.prg[0] = value,
            (0x8000, true) => self.prg[1] = value,
            (0x9000, false) => self.prg[2] = value,
            (0x9000, true) => return false,
            (0xA000..=0xD000, _) => {
                let slot = ((addr - 0xA000) >> 12) as usize * 2 + odd as usize;
                self.chr[slot] = value;
            }
            (0xE000, false) => {
                if value & 0x40 != 0 {
                    self.opll.reset();
                }
                self.control = value;
            }
            (0xE000, true) => {
                self.irq.write_latch(value);
                return false;
            }
            (_, false) => {
                self.irq.write_control(value);
                return false;
            }
            (_, true) => {
                self.irq.acknowledge();
                return false;
            }
        }
        true
    }

    #[inline]
    pub fn tick(&mut self) {
        self.irq.tick();
        if self.control & 0x40 == 0 {
            self.opll.tick();
        }
    }

    pub fn audio(&self) -> f32 {
        if self.control & 0x40 != 0 {
            0.0
        } else {
            self.opll.output()
        }
    }
}

/// Konami's VRC2 and VRC4: 8 KiB PRG and 1 KiB CHR banks, the VRC4 with the IRQ counter and
/// a PRG window that swaps.
#[derive(Clone, Debug, Default, PartialEq, Eq)]
pub struct Vrc4 {
    /// The address lines the board wires to the chip's two register selects.
    a0: u16,
    a1: u16,
    vrc2: bool,
    /// The chip's lowest CHR bank line goes nowhere.
    half_chr: bool,
    /// The header doesn't tell the VRC2 from the VRC4.
    unsure: bool,
    prg: [u8; 2],
    chr: [u16; 8],
    mirroring: u8,
    swap: bool,
    /// The VRC2's one bit at $6000.
    bit: bool,
    pub irq: VrcIrq,
}

snapshot!(Vrc4 {
    prg: [u8; 2],
    chr: [u16; 8],
    mirroring: u8,
    swap: bool,
    bit: bool,
    irq: VrcIrq,
} skip { a0, a1, vrc2, half_chr, unsure });

impl Vrc4 {
    pub fn sane(&self) -> bool {
        self.irq.sane()
    }

    /// The board of iNES number `mapper`, if it is one of these. Where the submapper doesn't
    /// say which of a number's boards it is, both boards' lines select: no game minds.
    pub fn new(mapper: u16, submapper: u8) -> Option<Self> {
        let (a0, a1) = match (mapper, submapper) {
            (21, 1) => (0x02, 0x04),
            (21, 2) => (0x40, 0x80),
            (21, _) => (0x42, 0x84),
            (22, _) => (0x02, 0x01),
            (23, 1 | 3) => (0x01, 0x02),
            (23, 2) => (0x04, 0x08),
            (23, _) => (0x05, 0x0A),
            (25, 1 | 3) => (0x02, 0x01),
            (25, 2) => (0x08, 0x04),
            (25, _) => (0x0A, 0x05),
            _ => return None,
        };
        Some(Self {
            a0,
            a1,
            vrc2: mapper == 22 || submapper == 3,
            half_chr: mapper == 22,
            unsure: submapper == 0,
            prg: [0, 1],
            ..Self::default()
        })
    }

    pub fn vrc2(&self) -> bool {
        self.vrc2
    }

    /// The VRC2's bit, over the bus' others.
    pub fn low(&self, addr: u16) -> Low {
        if addr < 0x7000 { Low::Bits(1, self.bit as u8) } else { Low::Open }
    }

    pub fn low_write(&mut self, addr: u16, value: u8) {
        if addr < 0x7000 {
            self.bit = value & 1 != 0;
        }
    }

    pub fn update(&self, b: &mut Banks, s: &Sizes) {
        let first = (self.prg[0] & 0x1F) as usize;
        let second_last = s.last8().saturating_sub(1);
        b.set_prg8(s, 0, if self.swap { second_last } else { first });
        b.set_prg8(s, 1, (self.prg[1] & 0x1F) as usize);
        b.set_prg8(s, 2, if self.swap { first } else { second_last });
        b.set_prg8(s, 3, s.last8());
        for (i, &bank) in self.chr.iter().enumerate() {
            b.set_chr(s, i, 1, (bank >> self.half_chr as u16) as usize);
        }
        b.mirror(mirroring(self.mirroring));
    }

    /// A write to $8000-$FFFF; `true` when the banks change.
    pub fn write(&mut self, addr: u16, value: u8) -> bool {
        let reg = (addr & self.a0 != 0) as usize | ((addr & self.a1 != 0) as usize) << 1;
        match addr >> 12 {
            0x8 => self.prg[0] = value,
            0xA => self.prg[1] = value,
            0x9 if self.vrc2 || reg == 0 => {
                // The VRC2 has the one bit. Wai Wai World, a VRC2 game, writes $FF, as no
                // VRC4 game does.
                let one_bit = self.vrc2 || (self.unsure && value == 0xFF);
                self.mirroring = value & if one_bit { 1 } else { 3 };
            }
            // Bit 0 switches the RAM of the boards that wire it so. The rest leave theirs
            // on, and no header tells them apart: it stays on here.
            0x9 if reg == 2 => self.swap = value & 2 != 0,
            n @ 0xB..=0xE => {
                let bank = &mut self.chr[(n as usize - 0xB) * 2 + (reg >> 1)];
                *bank = if reg & 1 == 0 {
                    *bank & 0x1F0 | value as u16 & 0x0F
                } else {
                    *bank & 0x00F | (value as u16 & if self.vrc2 { 0x0F } else { 0x1F }) << 4
                };
            }
            0xF if !self.vrc2 => {
                match reg {
                    0 => self.irq.latch = self.irq.latch & 0xF0 | value & 0x0F,
                    1 => self.irq.latch = self.irq.latch & 0x0F | value << 4,
                    2 => self.irq.write_control(value),
                    _ => self.irq.acknowledge(),
                }
                return false;
            }
            _ => return false,
        }
        true
    }
}

/// Konami's VRC3: a 16 KiB PRG bank, and a counter of CPU cycles 8 or 16 bits wide.
#[derive(Clone, Debug, Default, PartialEq, Eq)]
pub struct Vrc3 {
    prg: u8,
    latch: u16,
    /// Bit 0 re-enables on acknowledge, bit 1 enables, bit 2 counts 8 bits.
    control: u8,
    counter: u16,
    pub line: bool,
}

snapshot!(Vrc3 {
    prg: u8,
    latch: u16,
    control: u8,
    counter: u16,
    line: bool,
});

impl Vrc3 {
    pub fn update(&self, b: &mut Banks, s: &Sizes) {
        b.set_prg16(s, 0, (self.prg & 7) as usize);
        b.set_prg16(s, 1, s.last8() / 2);
        b.set_chr8(s, 0);
    }

    /// A write to $8000-$FFFF; `true` when the banks change.
    pub fn write(&mut self, addr: u16, value: u8) -> bool {
        match addr >> 12 {
            n @ 0x8..=0xB => {
                let shift = (n - 8) * 4;
                self.latch = self.latch & !(15 << shift) | (value as u16 & 15) << shift;
            }
            0xC => {
                self.control = value & 7;
                self.line = false;
                if value & 2 != 0 {
                    self.counter = self.latch;
                }
            }
            0xD => {
                self.line = false;
                self.control = (self.control & !2) | (self.control & 1) << 1;
            }
            0xF => {
                self.prg = value;
                return true;
            }
            _ => {}
        }
        false
    }

    #[inline]
    pub fn tick(&mut self) {
        if self.control & 2 == 0 {
            return;
        }
        // The narrow count leaves the upper byte alone.
        let mask = if self.control & 4 != 0 { 0x00FF } else { 0xFFFF };
        if self.counter & mask == mask {
            self.counter = self.counter & !mask | self.latch & mask;
            self.line = true;
        } else {
            self.counter += 1;
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn rises(vrc6: &mut Vrc6) -> u32 {
        let mut rises = 0;
        let mut last = 0.0;
        for _ in 0..crate::apu::CPU_HZ {
            vrc6.tick();
            let now = vrc6.audio();
            if now > last {
                rises += 1;
            }
            last = now;
        }
        rises
    }

    #[test]
    fn a_pulse_and_the_saw_sound_at_their_periods() {
        let mut vrc6 = Vrc6::new(false);
        // Pulse 1, half duty, loudest, period 100: 1789773 / (16 * 101) = 1108 Hz.
        vrc6.write(0x9000, 0x7F);
        vrc6.write(0x9001, 100);
        vrc6.write(0x9002, 0x80);
        assert!((1104..=1112).contains(&rises(&mut vrc6)));
        vrc6.write(0x9002, 0);
        // The saw at rate 42, period 200: 1789773 / (14 * 201) = 636 Hz, six rises a cycle.
        vrc6.write(0xB000, 42);
        vrc6.write(0xB001, 200);
        vrc6.write(0xB002, 0x80);
        let r = rises(&mut vrc6);
        assert!((636 * 6 - 12..=636 * 6 + 12).contains(&r), "{r}");
    }

    #[test]
    fn mapper_26_swaps_the_register_lines() {
        let mut vrc6 = Vrc6::new(true);
        vrc6.write(0x9001, 0x80);
        vrc6.write(0x9002, 100);
        assert!(vrc6.pulses[0].enabled);
        assert_eq!(vrc6.pulses[0].period, 100);
    }

    #[test]
    fn each_vrc2_and_vrc4_board_wires_its_own_lines() {
        // Where registers 1, 2 and 3 of a page are, by mapper and submapper.
        for (mapper, sub, at) in [
            (21, 1, [2, 4, 6]),
            (21, 2, [0x40, 0x80, 0xC0]),
            (21, 0, [2, 4, 6]),
            (21, 0, [0x40, 0x80, 0xC0]),
            (22, 0, [2, 1, 3]),
            (23, 3, [1, 2, 3]),
            (23, 2, [4, 8, 12]),
            (23, 0, [1, 2, 3]),
            (23, 0, [4, 8, 12]),
            (25, 1, [2, 1, 3]),
            (25, 2, [8, 4, 12]),
            (25, 0, [2, 1, 3]),
            (25, 0, [8, 4, 12]),
        ] {
            let mut board = Vrc4::new(mapper, sub).unwrap();
            for (reg, value) in [(0, 0x1), (at[0], 0x2), (at[1], 0x3), (at[2], 0x4)] {
                board.write(0xC000 + reg, value);
            }
            assert_eq!(board.chr[2..4], [0x21, 0x43], "{mapper}.{sub}");
        }
    }

    #[test]
    fn the_vrc3_counts_sixteen_bits_or_eight() {
        for (control, count) in [(2, 0x10000 - 0xFEF0), (6, 0x100 - 0xF0)] {
            let mut board = Vrc3::default();
            for (addr, value) in [(0x8000, 0), (0x9000, 15), (0xA000, 14), (0xB000, 15), (0xC000, control)] {
                board.write(addr, value);
            }
            let cycles = (1..70_000).find(|_| {
                board.tick();
                board.line
            });
            assert_eq!(cycles, Some(count));
        }
    }

    #[test]
    fn the_irq_counts_scanlines_of_341_dots() {
        let mut irq = VrcIrq::default();
        irq.write_latch(0xFE);
        irq.write_control(2);
        // Two scanlines: 682 dots, 227.3 CPU cycles.
        for _ in 0..227 {
            irq.tick();
        }
        assert!(!irq.line);
        irq.tick();
        assert!(irq.line);
        irq.acknowledge();
        assert!(!irq.line);
    }
}
