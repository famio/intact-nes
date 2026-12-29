//! The boards that are registers and nothing more: discrete latches, and the bank chips of Irem,
//! Konami, Namco, Sunsoft and Taito that neither count nor sound. From the NESdev wiki's page of
//! each, by its mapper number.

use intact_state::snapshot;

use crate::cart::Mirroring;
use crate::mapper::{Banks, Low, Nt, Sizes};

#[derive(Clone, Debug, Default, PartialEq, Eq)]
pub struct Simple {
    /// The board, by its iNES number, and its submapper.
    mapper: u16,
    sub: u8,
    /// A write puts the AND of the CPU's value and the ROM's on the bus.
    conflicts: bool,
    /// What the registers hold: each board lays its own out.
    regs: [u8; 16],
}

snapshot!(Simple {
    regs: [u8; 16],
} skip { mapper, sub, conflicts });

fn single(second: bool) -> Mirroring {
    if second { Mirroring::SingleB } else { Mirroring::SingleA }
}

fn horizontal_if(on: bool) -> Mirroring {
    if on { Mirroring::Horizontal } else { Mirroring::Vertical }
}

impl Simple {
    /// The board of iNES number `mapper`, if it is one of these.
    pub fn new(mapper: u16, sub: u8, battery: bool, chr_rom: usize) -> Option<Self> {
        // BNROM and NINA-001 share a number: only the NINA banks CHR ROM.
        let sub = match (mapper, sub) {
            (34, 0) if chr_rom > 0x2000 => 1,
            (34, 0) => 2,
            _ => sub,
        };
        let conflicts = match mapper {
            // Colour Dreams' prototypes guard against conflicts, so only a header that says
            // there are some brings them.
            11 => sub == 2,
            // UNROM 512's saving boards write to their flash, which conflicts would spoil.
            30 => sub == 2 || (sub == 0 && !battery),
            13 | 66 | 70 | 72 | 77 | 78 | 89 | 92 | 93 | 94 | 148 | 152 | 180 | 185 => true,
            34 => sub == 2,
            28 | 32 | 33 | 68 | 71 | 75 | 76 | 79 | 80 | 82 | 86 | 87 | 88 | 95 | 97 | 101 | 113
            | 140 | 146 | 154 | 184 | 206 | 207 | 210 | 228 | 232 | 552 => false,
            _ => return None,
        };
        let mut board = Self {
            mapper,
            sub,
            conflicts,
            regs: [0; 16],
        };
        match mapper {
            // The last 32 KiB, as the menu's reset vector is there.
            28 => (board.regs[3], board.regs[4]) = (0, 0xFF),
            // Where nothing says, the PRG banks start in order.
            32 | 33 | 75 => board.regs[1] = 1,
            _ => {}
        }
        Some(board)
    }

    /// Whether $6000-$7FFF is registers, or RAM of the chip's own, on this board.
    pub fn low_port(&self) -> bool {
        match self.mapper {
            34 => self.sub == 1,
            80 | 82 | 86 | 87 | 101 | 140 | 184 | 207 | 552 => true,
            _ => false,
        }
    }

    /// Whether the board answers a $2007 read's count.
    pub fn counts_data_reads(&self) -> bool {
        self.mapper == 185 && self.sub < 4
    }

    /// A $2007 read's fetch is over. The protected CNROMs whose submapper isn't known keep
    /// their CHR off for the first two: every such game checks that it can be off, then on.
    pub fn data_read(&mut self) {
        self.regs[1] = self.regs[1].saturating_add(1).min(2);
    }

    /// Eight banks of a Namcot 108's: the two of 2 KiB as 1 KiB pairs, the four of 1 KiB, and
    /// the two of PRG are left to `regs[6]` and `regs[7]`.
    fn namcot_chr(&self) -> [u8; 8] {
        let r = &self.regs;
        [
            r[0] & 0x3E,
            r[0] & 0x3E | 1,
            r[1] & 0x3E,
            r[1] & 0x3E | 1,
            r[2] & 0x3F,
            r[3] & 0x3F,
            r[4] & 0x3F,
            r[5] & 0x3F,
        ]
    }

    pub fn update(&self, b: &mut Banks, s: &Sizes) {
        let r = |i: usize| self.regs[i] as usize;
        let v = r(0);
        let last16 = (s.prg / 0x4000).saturating_sub(1);
        // Most boards below fix the last 16 KiB at $C000.
        let upper = |b: &mut Banks, bank: usize| {
            b.set_prg16(s, 0, bank);
            b.set_prg16(s, 1, last16);
        };
        match self.mapper {
            11 => {
                b.set_prg32(s, v & 3);
                b.set_chr8(s, v >> 4);
            }
            // CPROM: 16 KiB of CHR RAM, the upper pattern table's half switched.
            13 => {
                b.set_prg32(s, 0);
                b.set_chr(s, 0, 4, 0);
                b.set_chr(s, 4, 4, v & 3);
            }
            28 => self.update_action53(b, s),
            30 => {
                upper(b, v & 0x1F);
                b.set_chr8(s, v >> 5 & 3);
                if self.sub == 3 {
                    b.mirror(horizontal_if(v & 0x80 == 0));
                } else if b.wired == Mirroring::SingleA {
                    b.mirror(single(v & 0x80 != 0));
                }
            }
            // Irem G-101. The regs: PRG 0 and 1, control, CHR from 8.
            32 => {
                let (first, second_last) = (r(0) & 0x1F, s.last8().saturating_sub(1));
                // Major League's board leaves the control register out.
                let control = if self.sub == 1 { 0 } else { r(2) };
                let swap = control & 2 != 0;
                b.set_prg8(s, 0, if swap { second_last } else { first });
                b.set_prg8(s, 1, r(1) & 0x1F);
                b.set_prg8(s, 2, if swap { first } else { second_last });
                b.set_prg8(s, 3, s.last8());
                for i in 0..8 {
                    b.set_chr(s, i, 1, r(8 + i));
                }
                b.mirror(if self.sub == 1 { Mirroring::SingleB } else { horizontal_if(control & 1 != 0) });
            }
            // Taito TC0190: PRG 0 and 1, two 2 KiB CHR banks and four of 1 KiB.
            33 => {
                b.set_prg8(s, 0, r(0) & 0x3F);
                b.set_prg8(s, 1, r(1) & 0x3F);
                b.set_prg16(s, 1, last16);
                b.set_chr(s, 0, 2, r(2));
                b.set_chr(s, 2, 2, r(3));
                for i in 0..4 {
                    b.set_chr(s, 4 + i, 1, r(4 + i));
                }
                b.mirror(horizontal_if(r(0) & 0x40 != 0));
            }
            34 if self.sub == 1 => {
                b.set_prg32(s, r(0) & 1);
                b.set_chr(s, 0, 4, r(1) & 15);
                b.set_chr(s, 4, 4, r(2) & 15);
            }
            // The original has 2 bits; larger homebrew boards take more.
            34 => {
                b.set_prg32(s, v);
                b.set_chr8(s, 0);
            }
            66 => {
                b.set_prg32(s, v >> 4 & 3);
                b.set_chr8(s, v & 3);
            }
            // Sunsoft 4: CHR from 0, nametables from 4, control in 6, PRG in 7.
            68 => {
                for i in 0..4 {
                    b.set_chr(s, i * 2, 2, r(i));
                }
                let control = r(6);
                b.mirror(match control & 3 {
                    0 => Mirroring::Vertical,
                    1 => Mirroring::Horizontal,
                    2 => Mirroring::SingleA,
                    _ => Mirroring::SingleB,
                });
                if control & 0x10 != 0 {
                    for nt in &mut b.nt {
                        if let Nt::Ciram(page) = *nt {
                            // The top bank bit is wired high.
                            *nt = Nt::Chr(s.chr1(r(4 + page as usize) | 0x80));
                        }
                    }
                }
                upper(b, r(7) & 15);
                b.ram_enabled = r(7) & 0x10 != 0;
            }
            70 | 152 => {
                upper(b, if self.mapper == 152 { v >> 4 & 7 } else { v >> 4 });
                b.set_chr8(s, v & 15);
                if self.mapper == 152 {
                    b.mirror(single(v & 0x80 != 0));
                }
            }
            // Camerica: PRG, then Fire Hawk's nametable and whether it was written.
            71 => {
                upper(b, v & 15);
                b.set_chr8(s, 0);
                if r(2) != 0 || self.sub == 1 {
                    b.mirror(single(r(1) & 0x10 != 0));
                }
            }
            // Jaleco JF-17 and JF-19: PRG and CHR, each latched as its bit goes up.
            72 | 92 => {
                if self.mapper == 72 {
                    upper(b, r(0));
                } else {
                    b.set_prg16(s, 0, 0);
                    b.set_prg16(s, 1, r(0));
                }
                b.set_chr8(s, r(1));
            }
            // VRC1: PRG 0-2, control in 3, CHR in 4 and 5.
            75 => {
                for i in 0..3 {
                    b.set_prg8(s, i, r(i) & 15);
                }
                b.set_prg8(s, 3, s.last8());
                b.set_chr(s, 0, 4, r(4) & 15 | (r(3) & 2) << 3);
                b.set_chr(s, 4, 4, r(5) & 15 | (r(3) & 4) << 2);
                if b.wired != Mirroring::FourScreen {
                    b.mirror(horizontal_if(r(3) & 1 != 0));
                }
            }
            // Irem's Napoleon Senki: the rest of the pattern tables is RAM.
            77 => {
                b.set_prg32(s, v & 15);
                b.set_chr(s, 0, 2, v >> 4);
                b.set_chr_ram(s, 2, 6, 0);
            }
            78 => {
                upper(b, v & 7);
                b.set_chr8(s, v >> 4);
                let on = v & 8 != 0;
                b.mirror(if self.sub == 3 { horizontal_if(!on) } else { single(on) });
            }
            79 | 146 | 148 => {
                b.set_prg32(s, v >> 3 & 1);
                b.set_chr8(s, v & 7);
            }
            113 => {
                b.set_prg32(s, v >> 3 & 7);
                b.set_chr8(s, v & 7 | v >> 3 & 8);
                b.mirror(horizontal_if(v & 0x80 == 0));
            }
            // Taito X1-005: CHR from 0, mirroring in 6, the RAM's key in 7, PRG from 8.
            80 | 207 => {
                // Mapper 207 has the top bits of the first two pick the nametables instead.
                let mask = if self.mapper == 80 { 0xFF } else { 0x7F };
                b.set_chr(s, 0, 2, (r(0) & mask) >> 1);
                b.set_chr(s, 2, 2, (r(1) & mask) >> 1);
                for i in 0..4 {
                    b.set_chr(s, 4 + i, 1, r(2 + i));
                }
                self.taito_prg(b, s);
                if self.mapper == 80 {
                    b.mirror(horizontal_if(r(6) & 1 == 0));
                } else {
                    let page = |i: usize| Nt::Ciram(self.regs[i] >> 7);
                    b.nt = [page(0), page(0), page(1), page(1)];
                }
            }
            // Taito X1-017: as the X1-005, its two halves of CHR swappable.
            82 | 552 => {
                let flip = if r(6) & 2 != 0 { 4 } else { 0 };
                b.set_chr(s, flip, 2, r(0) >> 1);
                b.set_chr(s, flip + 2, 2, r(1) >> 1);
                for i in 0..4 {
                    b.set_chr(s, (4 ^ flip) + i, 1, r(2 + i));
                }
                self.taito_prg(b, s);
                b.mirror(horizontal_if(r(6) & 1 == 0));
            }
            // Jaleco JF-13.
            86 => {
                b.set_prg32(s, v >> 4 & 3);
                b.set_chr8(s, v & 3 | v >> 4 & 4);
            }
            87 | 101 => {
                b.set_prg32(s, 0);
                b.set_chr8(s, if self.mapper == 87 { v >> 1 & 1 | v << 1 & 2 } else { v & 3 });
            }
            89 => {
                upper(b, v >> 4 & 7);
                b.set_chr8(s, v & 7 | v >> 4 & 8);
                b.mirror(single(v & 8 != 0));
            }
            93 => {
                upper(b, v >> 4 & 7);
                b.set_chr8(s, 0);
            }
            94 => {
                upper(b, v >> 2 & 7);
                b.set_chr8(s, 0);
            }
            // Irem TAM-S1: the fixed bank is the lower one.
            97 => {
                b.set_prg16(s, 0, last16);
                b.set_prg16(s, 1, v & 0x1F);
                b.set_chr8(s, 0);
                b.mirror(horizontal_if(v & 0x80 == 0));
            }
            140 => {
                b.set_prg32(s, v >> 4 & 3);
                b.set_chr8(s, v & 15);
            }
            180 => {
                b.set_prg16(s, 0, 0);
                b.set_prg16(s, 1, v & 15);
                b.set_chr8(s, 0);
            }
            // Sunsoft 1: the upper bank's top bit is wired high.
            184 => {
                b.set_prg32(s, 0);
                b.set_chr(s, 0, 4, v & 7);
                b.set_chr(s, 4, 4, v >> 4 & 3 | 4);
            }
            185 => {
                b.set_prg32(s, 0);
                let on = if self.sub >= 4 { v as u8 & 3 == self.sub & 3 } else { r(1) >= 2 };
                if on {
                    b.set_chr8(s, 0);
                } else {
                    b.blank_chr(s);
                }
            }
            // Namcot 108: a select and eight registers, and the same chip wired other ways.
            76 | 88 | 95 | 154 | 206 => self.update_namcot108(b, s),
            // Namco 175 and 340: CHR from 0, PRG from 8, the RAM's switch in 11.
            210 => {
                for i in 0..8 {
                    b.set_chr(s, i, 1, r(i));
                }
                for i in 0..3 {
                    b.set_prg8(s, i, r(8 + i) & 0x3F);
                }
                b.set_prg8(s, 3, s.last8());
                if self.sub == 1 {
                    b.ram_enabled = r(11) & 1 != 0;
                } else {
                    b.mirror(match r(8) >> 6 {
                        0 => Mirroring::SingleA,
                        1 => Mirroring::Vertical,
                        2 => Mirroring::SingleB,
                        _ => Mirroring::Horizontal,
                    });
                }
            }
            // Action 52: the data's two bits, then the address' two bytes.
            228 => {
                let addr = r(2) << 8 | r(1);
                // The third of the four chip selects has no chip.
                let chip = match addr >> 11 & 3 {
                    3 => 2,
                    n => n,
                };
                let bank = chip << 5 | addr >> 6 & 0x1F;
                if addr & 0x20 != 0 {
                    b.set_prg16(s, 0, bank);
                    b.set_prg16(s, 1, bank);
                } else {
                    b.set_prg32(s, bank >> 1);
                }
                b.set_chr8(s, (addr & 15) << 2 | v & 3);
                b.mirror(horizontal_if(addr & 0x2000 != 0));
            }
            // Quattro: a page of the 64 KiB block, whose last is fixed.
            232 => {
                let block = r(1) >> 3 & 3;
                // The Aladdin's cartridge swaps the block's lines.
                let block = if self.sub == 1 { block >> 1 | (block & 1) << 1 } else { block };
                b.set_prg16(s, 0, block << 2 | v & 3);
                b.set_prg16(s, 1, block << 2 | 3);
                b.set_chr8(s, 0);
            }
            _ => {}
        }
    }

    /// Three PRG banks from register 8; the X1-017's are wired to the ROM out of order.
    fn taito_prg(&self, b: &mut Banks, s: &Sizes) {
        for i in 0..3 {
            let v = self.regs[8 + i];
            let bank = match self.mapper {
                82 => v >> 2 & 15,
                552 => v.reverse_bits() >> 2,
                _ => v & 0x3F,
            };
            b.set_prg8(s, i, bank as usize);
        }
        b.set_prg8(s, 3, s.last8());
    }

    fn update_namcot108(&self, b: &mut Banks, s: &Sizes) {
        let r = |i: usize| self.regs[i] as usize;
        if self.mapper == 206 && self.sub == 1 {
            b.set_prg32(s, 0);
        } else {
            b.set_prg8(s, 0, r(6) & 15);
            b.set_prg8(s, 1, r(7) & 15);
            b.set_prg8(s, 2, s.last8().saturating_sub(1));
            b.set_prg8(s, 3, s.last8());
        }
        if self.mapper == 76 {
            for i in 0..4 {
                b.set_chr(s, i * 2, 2, r(2 + i) & 0x3F);
            }
            return;
        }
        for (i, bank) in self.namcot_chr().into_iter().enumerate() {
            let bank = match self.mapper {
                // PPU A12 is the CHR ROM's A16.
                88 | 154 => bank & 0x3F | if i >= 4 { 0x40 } else { 0 },
                // CHR A15 is the nametable's.
                95 => bank & 0x1F,
                _ => bank,
            };
            b.set_chr(s, i, 1, bank as usize);
        }
        match self.mapper {
            95 => {
                let page = |i: usize| Nt::Ciram(self.regs[i] >> 5 & 1);
                b.nt = [page(0), page(0), page(1), page(1)];
            }
            154 => b.mirror(single(r(9) & 0x40 != 0)),
            _ => {}
        }
    }

    /// Action 53: the select, then CHR, inner bank, mode and outer bank.
    fn update_action53(&self, b: &mut Banks, s: &Sizes) {
        let r = |i: usize| self.regs[i] as usize;
        let (inner, mode, outer) = (r(2) & 15, r(3), r(4));
        b.set_chr8(s, r(1) & 3);
        b.mirror(match mode & 3 {
            0 => Mirroring::SingleA,
            1 => Mirroring::SingleB,
            2 => Mirroring::Vertical,
            _ => Mirroring::Horizontal,
        });
        // The 16 KiB bank: its low bits, as many as the outer bank's size leaves, are the
        // inner bank's and the rest the outer's.
        let size = mode >> 4 & 3;
        let pick = |low: usize| {
            let mask = (2 << size) - 1;
            (outer << 1) & !mask | low & mask
        };
        match mode >> 2 & 3 {
            0 | 1 => {
                b.set_prg16(s, 0, pick(inner << 1));
                b.set_prg16(s, 1, pick(inner << 1 | 1));
            }
            2 => {
                b.set_prg16(s, 0, outer << 1);
                b.set_prg16(s, 1, pick(inner));
            }
            _ => {
                b.set_prg16(s, 0, pick(inner));
                b.set_prg16(s, 1, outer << 1 | 1);
            }
        }
    }

    /// A write to $4020-$5FFF or $8000-$FFFF; `true` when the banks change.
    pub fn write(&mut self, addr: u16, value: u8, rom: u8) -> bool {
        let r = &mut self.regs;
        if addr < 0x8000 {
            match self.mapper {
                28 if addr >= 0x5000 => {
                    r[0] = value & 0x81;
                    return false;
                }
                79 | 113 | 146 if addr & 0xE100 == 0x4100 => r[0] = value,
                _ => return false,
            }
            return true;
        }
        let value = if self.conflicts { value & rom } else { value };
        let page = (addr >> 12 & 7) as usize;
        match self.mapper {
            28 => {
                match r[0] {
                    0x00 => r[1] = value,
                    0x01 => r[2] = value,
                    0x80 => r[3] = value,
                    _ => r[4] = value,
                }
                // With one nametable, the two inner registers pick it as well.
                if r[0] < 0x80 && r[3] & 2 == 0 {
                    r[3] = r[3] & !1 | value >> 4 & 1;
                }
            }
            // The saving boards take writes below $C000 for their flash, which is not modelled.
            30 if addr < 0xC000 && !self.conflicts => return false,
            32 => match page {
                0 => r[0] = value,
                1 => r[2] = value,
                2 => r[1] = value,
                3 => r[8 + (addr & 7) as usize] = value,
                _ => return false,
            },
            33 => match addr & 0xE003 {
                a @ 0x8000..=0x8003 => r[(a & 3) as usize] = value,
                a @ 0xA000..=0xA003 => r[4 + (a & 3) as usize] = value,
                _ => return false,
            },
            34 if self.sub == 1 => return false,
            68 => r[page] = value,
            71 => match page {
                // Other games clear $8000 as they start: Fire Hawk alone writes $9000.
                1 => (r[1], r[2]) = (value, 1),
                4..=7 => r[0] = value,
                _ => return false,
            },
            72 | 92 => {
                let risen = value & !r[2];
                if risen & 0x80 != 0 {
                    r[0] = value & 15;
                }
                if risen & 0x40 != 0 {
                    r[1] = value & 15;
                }
                r[2] = value;
            }
            75 => match page {
                0 => r[0] = value,
                1 => r[3] = value,
                2 => r[1] = value,
                4 => r[2] = value,
                6 => r[4] = value,
                7 => r[5] = value,
                _ => return false,
            },
            76 | 88 | 95 | 154 | 206 => {
                r[9] = value;
                match addr & 0xE001 {
                    0x8000 => r[8] = value & 7,
                    0x8001 => r[(r[8] & 7) as usize] = value,
                    _ => {}
                }
            }
            97 if addr >= 0xC000 => return false,
            210 => match addr >> 11 & 15 {
                n @ 0..=7 => r[n as usize] = value,
                8 => r[11] = value,
                n @ 12..=14 => r[n as usize - 4] = value,
                _ => return false,
            },
            228 => (r[0], r[1], r[2]) = (value, addr as u8, (addr >> 8) as u8),
            232 => r[if addr < 0xC000 { 1 } else { 0 }] = value,
            // These have their registers below $8000 alone.
            79 | 80 | 82 | 86 | 87 | 101 | 113 | 140 | 146 | 184 | 207 | 552 => return false,
            _ => r[0] = value,
        }
        true
    }

    /// A CPU write to $6000-$7FFF.
    pub fn low_write(&mut self, addr: u16, value: u8) {
        let r = &mut self.regs;
        match self.mapper {
            34 => {
                if let 0x7FFD..=0x7FFF = addr {
                    r[(addr - 0x7FFD) as usize] = value;
                }
            }
            // $7000 plays the board's speech chip, which is not modelled.
            86 if addr >= 0x7000 => {}
            80 | 207 => match addr & 0xFF7F {
                a @ 0x7E70..=0x7E75 => r[(a & 7) as usize] = value,
                0x7E76 => r[6] = value,
                0x7E78 | 0x7E79 => r[7] = value,
                a @ 0x7E7A..=0x7E7F => r[8 + ((a - 0x7E7A) >> 1) as usize] = value,
                _ => {}
            },
            82 | 552 => match addr {
                0x7EF0..=0x7EF6 => r[(addr & 7) as usize] = value,
                0x7EF7..=0x7EF9 => r[(addr - 0x7EF7) as usize + 11] = value,
                0x7EFA..=0x7EFC => r[8 + (addr - 0x7EFA) as usize] = value,
                _ => {}
            },
            _ => r[0] = value,
        }
    }

    /// What $6000-$7FFF's `addr` reaches.
    pub fn low(&self, addr: u16) -> Low {
        let r = &self.regs;
        let on = match self.mapper {
            34 => true,
            // 128 bytes inside the chip, for a key.
            80 | 207 => addr >= 0x7F00 && r[7] == 0xA3,
            // 5 KiB inside the chip, for a key each 2 KiB.
            82 | 552 => match addr {
                0x6000..=0x67FF => r[11] == 0xCA,
                0x6800..=0x6FFF => r[12] == 0x69,
                0x7000..=0x73FF => r[13] == 0x84,
                _ => false,
            },
            _ => false,
        };
        let mask = if matches!(self.mapper, 80 | 207) { 0x7F } else { 0x1FFF };
        if on { Low::Ram((addr & mask) as usize) } else { Low::Open }
    }
}
