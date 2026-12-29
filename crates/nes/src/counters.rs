//! Jaleco's SS 88006, Irem's H3001 and Sunsoft 3: bank chips with a 16-bit counter of CPU cycles
//! for their IRQ. From the NESdev wiki's "INES Mapper 018", "INES Mapper 065" and "INES Mapper
//! 067" pages.

use intact_state::snapshot;

use crate::cart::Mirroring;
use crate::mapper::{Banks, Sizes};

#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
enum Chip {
    #[default]
    Ss88006,
    H3001,
    Sunsoft3,
}

#[derive(Clone, Debug, Default, PartialEq, Eq)]
pub struct Counting {
    chip: Chip,
    prg: [u8; 3],
    chr: [u8; 8],
    mirroring: u8,
    /// The SS 88006's RAM switches, the H3001's PRG layout.
    mode: u8,
    latch: u16,
    counter: u16,
    enabled: bool,
    /// The SS 88006's bits that take part in its count.
    mask: u16,
    /// Sunsoft 3's counter takes its low byte next.
    low_next: bool,
    pub line: bool,
}

snapshot!(Counting {
    prg: [u8; 3],
    chr: [u8; 8],
    mirroring: u8,
    mode: u8,
    latch: u16,
    counter: u16,
    enabled: bool,
    mask: u16,
    low_next: bool,
    line: bool,
} skip { chip });

/// Replaces one nibble of `bank`.
fn nibble(bank: &mut u8, high: bool, value: u8) {
    *bank = if high {
        *bank & 0x0F | value << 4
    } else {
        *bank & 0xF0 | value & 0x0F
    };
}

impl Counting {
    /// The chip of iNES number `mapper`, if it is one of these.
    pub fn new(mapper: u16) -> Option<Self> {
        let chip = match mapper {
            18 => Chip::Ss88006,
            65 => Chip::H3001,
            67 => Chip::Sunsoft3,
            _ => return None,
        };
        Some(Self {
            chip,
            // The H3001's games count on these.
            prg: [0, 1, 0xFE],
            mask: 0xFFFF,
            // As the MMC3's RAM, usable until a game says otherwise.
            mode: if mapper == 18 { 3 } else { 0 },
            ..Self::default()
        })
    }

    pub fn update(&self, b: &mut Banks, s: &Sizes) {
        let prg = self.prg.map(usize::from);
        let second_last = s.last8().saturating_sub(1);
        let mirroring = |order: [Mirroring; 4], bits: u8| order[bits as usize & 3];
        use Mirroring::*;
        match self.chip {
            Chip::Ss88006 => {
                for (i, bank) in prg.into_iter().enumerate() {
                    b.set_prg8(s, i, bank & 0x3F);
                }
                b.set_prg8(s, 3, s.last8());
                b.mirror(mirroring([Horizontal, Vertical, SingleA, SingleB], self.mirroring));
                b.ram_enabled = self.mode & 1 != 0;
                b.ram_writable = self.mode & 2 != 0;
            }
            Chip::H3001 => {
                let swap = self.mode & 0x80 != 0;
                b.set_prg8(s, 0, if swap { second_last } else { prg[0] });
                b.set_prg8(s, 1, prg[1]);
                b.set_prg8(s, 2, if swap { prg[0] } else { second_last });
                b.set_prg8(s, 3, s.last8());
                b.mirror(mirroring([Vertical, SingleA, Horizontal, SingleA], self.mirroring >> 6));
            }
            Chip::Sunsoft3 => {
                b.set_prg16(s, 0, prg[0] & 15);
                b.set_prg16(s, 1, s.last8() / 2);
                for i in 0..4 {
                    b.set_chr(s, i * 2, 2, self.chr[i] as usize);
                }
                b.mirror(mirroring([Vertical, Horizontal, SingleA, SingleB], self.mirroring));
                return;
            }
        }
        for (i, &bank) in self.chr.iter().enumerate() {
            b.set_chr(s, i, 1, bank as usize);
        }
    }

    /// A write to $8000-$FFFF; `true` when the banks change.
    pub fn write(&mut self, addr: u16, value: u8) -> bool {
        match self.chip {
            Chip::Ss88006 => self.write_ss88006(addr, value),
            Chip::H3001 => self.write_h3001(addr, value),
            Chip::Sunsoft3 => self.write_sunsoft3(addr, value),
        }
    }

    fn write_ss88006(&mut self, addr: u16, value: u8) -> bool {
        let reg = (addr & 3) as usize;
        let high = reg & 1 != 0;
        match addr >> 12 {
            0x8 => nibble(&mut self.prg[reg >> 1], high, value),
            0x9 if reg < 2 => nibble(&mut self.prg[2], high, value),
            0x9 if reg == 2 => self.mode = value,
            n @ 0xA..=0xD => {
                nibble(&mut self.chr[(n as usize - 0xA) * 2 + (reg >> 1)], high, value)
            }
            0xE => {
                let shift = reg * 4;
                self.latch = self.latch & !(15 << shift) | (value as u16 & 15) << shift;
                return false;
            }
            0xF => match reg {
                0 => {
                    self.counter = self.latch;
                    self.line = false;
                    return false;
                }
                1 => {
                    self.enabled = value & 1 != 0;
                    self.mask = match value {
                        v if v & 8 != 0 => 0x000F,
                        v if v & 4 != 0 => 0x00FF,
                        v if v & 2 != 0 => 0x0FFF,
                        _ => 0xFFFF,
                    };
                    self.line = false;
                    return false;
                }
                2 => self.mirroring = value,
                // $F003 plays the board's speech chip, which is not modelled.
                _ => return false,
            },
            _ => return false,
        }
        true
    }

    fn write_h3001(&mut self, addr: u16, value: u8) -> bool {
        match (addr >> 12, addr & 7) {
            (0x8, _) => self.prg[0] = value,
            (0x9, 0) => self.mode = value,
            (0x9, 1) => self.mirroring = value,
            (0x9, 3) => {
                self.enabled = value & 0x80 != 0;
                self.line = false;
                return false;
            }
            (0x9, 4) => {
                self.counter = self.latch;
                self.line = false;
                return false;
            }
            (0x9, 5) => {
                self.latch = self.latch & 0x00FF | (value as u16) << 8;
                return false;
            }
            (0x9, 6) => {
                self.latch = self.latch & 0xFF00 | value as u16;
                return false;
            }
            (0xA, _) => self.prg[1] = value,
            (0xB, n) => self.chr[n as usize] = value,
            _ => return false,
        }
        true
    }

    fn write_sunsoft3(&mut self, addr: u16, value: u8) -> bool {
        if addr & 0x0800 == 0 {
            // Every even half-page acknowledges.
            self.line = false;
            return false;
        }
        match addr >> 12 {
            n @ 0x8..=0xB => self.chr[n as usize - 8] = value,
            0xC => {
                self.counter = if self.low_next {
                    self.counter & 0xFF00 | value as u16
                } else {
                    self.counter & 0x00FF | (value as u16) << 8
                };
                self.low_next = !self.low_next;
                return false;
            }
            0xD => {
                self.enabled = value & 0x10 != 0;
                self.low_next = false;
                return false;
            }
            0xE => self.mirroring = value,
            _ => self.prg[0] = value,
        }
        true
    }

    #[inline]
    pub fn tick(&mut self) {
        if !self.enabled {
            return;
        }
        match self.chip {
            Chip::Ss88006 => {
                let count = self.counter & self.mask;
                // The count's own bits wrap, the ones above them stay.
                self.counter = self.counter & !self.mask | count.wrapping_sub(1) & self.mask;
                self.line |= count == 0;
            }
            // Counts to zero and stays there.
            Chip::H3001 => {
                if self.counter > 0 {
                    self.counter -= 1;
                    self.line |= self.counter == 0;
                }
            }
            // Stops itself as it goes past zero.
            Chip::Sunsoft3 => {
                self.counter = self.counter.wrapping_sub(1);
                if self.counter == 0xFFFF {
                    self.line = true;
                    self.enabled = false;
                }
            }
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    /// The cycles until the line goes up.
    fn cycles(board: &mut Counting) -> u32 {
        (1..100_000).find(|_| {
            board.tick();
            board.line
        }).expect("an IRQ")
    }

    fn written(mapper: u16, writes: &[(u16, u8)]) -> Counting {
        let mut board = Counting::new(mapper).unwrap();
        for &(addr, value) in writes {
            board.write(addr, value);
        }
        board
    }

    #[test]
    fn the_ss88006_counts_as_many_bits_as_it_is_told() {
        let latch = [(0xE000, 4), (0xE001, 3), (0xE002, 2), (0xE003, 1), (0xF000, 0)];
        for (control, count) in [(1, 0x1234), (3, 0x234), (5, 0x34), (9, 4)] {
            let mut board = written(18, &latch);
            board.write(0xF001, control);
            assert_eq!(cycles(&mut board), count + 1, "control {control}");
            board.write(0xF001, control);
            assert!(!board.line);
        }
    }

    #[test]
    fn the_h3001_counts_once_down_to_zero() {
        let mut board = written(65, &[(0x9005, 1), (0x9006, 2), (0x9004, 0), (0x9003, 0x80)]);
        assert_eq!(cycles(&mut board), 0x102);
        board.write(0x9003, 0x80);
        for _ in 0..70_000 {
            board.tick();
        }
        assert!(!board.line, "it stays at zero");
        board.write(0x9004, 0);
        assert_eq!(cycles(&mut board), 0x102);
    }

    #[test]
    fn sunsoft_3_goes_past_zero_and_stops() {
        let mut board = written(67, &[(0xD800, 0), (0xC800, 1), (0xC800, 2), (0xD800, 0x10)]);
        assert_eq!(cycles(&mut board), 0x103);
        board.write(0xD800, 0);
        assert!(board.line, "the control does not acknowledge");
        board.write(0x8000, 0);
        assert!(!board.line);
    }
}
