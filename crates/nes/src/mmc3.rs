//! Nintendo's MMC3 and the chips built on its plan: its other boards, Taito's TC0690 and Tengen's
//! RAMBO-1. All count scanlines by the rises of the PPU's A12. From the NESdev wiki's "MMC3",
//! "MMC6", "INES Mapper 048" and "RAMBO-1" pages, and those of its boards.

use intact_state::snapshot;

use crate::cart::Mirroring;
use crate::mapper::{Banks, Low, Nt, Sizes};

/// Finds A12's rises after it has stayed low a while: the chips filter the quick toggles
/// between sprite and background fetches by M2.
#[derive(Clone, Debug, Default, PartialEq, Eq)]
struct A12 {
    high: bool,
    /// The PPU dot at which it last went low.
    low_since: u64,
}

snapshot!(A12 {
    high: bool,
    low_since: u64,
});

impl A12 {
    /// The PPU puts `addr` on its bus at `dot`: whether A12 rises after `filter` dots low.
    #[inline]
    fn rises(&mut self, addr: u16, dot: u64, filter: u64) -> bool {
        let high = addr & 0x1000 != 0;
        if high == self.high {
            return false;
        }
        self.high = high;
        if !high {
            self.low_since = dot;
        }
        high && dot.wrapping_sub(self.low_since) >= filter
    }
}

/// The counter of filtered rises.
#[derive(Clone, Debug, Default, PartialEq, Eq)]
struct Scanlines {
    a12: A12,
    latch: u8,
    counter: u8,
    reload: bool,
    enabled: bool,
}

snapshot!(Scanlines {
    a12: A12,
    latch: u8,
    counter: u8,
    reload: bool,
    enabled: bool,
});

impl Scanlines {
    /// An address on the PPU's bus: whether it brings the IRQ. The `old` chips raise the line
    /// only on a decrement to 0 or a reload asked for.
    #[inline]
    fn ppu_address(&mut self, addr: u16, dot: u64, old: bool) -> bool {
        self.a12.rises(addr, dot, 10) && self.clock(old)
    }

    /// Counts a rise: whether it brings the IRQ.
    #[inline(never)]
    fn clock(&mut self, old: bool) -> bool {
        let mut raises = true;
        if self.counter == 0 || self.reload {
            raises = !(old && self.counter == 0 && !self.reload);
            self.counter = self.latch;
            self.reload = false;
        } else {
            self.counter -= 1;
        }
        raises && self.counter == 0 && self.enabled
    }

    fn restart(&mut self) {
        self.counter = 0;
        self.reload = true;
    }

    /// The PPU dots before which the count can't reach zero: each rise counted is at least 11
    /// after the last one (10 taken here: a $2006/$2007 access can drop A12 on the dot a
    /// fetch raised it).
    #[inline]
    fn horizon(&self) -> u64 {
        if self.counter == 0 || self.reload {
            0
        } else {
            (self.counter as u64 - 1) * 10
        }
    }
}

/// The boards the MMC3 came on, where they differ.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
enum Wiring {
    #[default]
    Plain,
    /// NEC's chip: the IRQ fires only when the counter decrements to zero.
    Nec,
    /// The MMC6: 1 KiB of RAM inside, its halves switched apart.
    Mmc6,
    /// TxSROM: the CHR banks' top bit picks the nametable.
    Txsrom,
    /// TQROM: the CHR banks' bit 6 picks the board's CHR RAM.
    Tqrom,
    /// The PAL three-in-one with Super Mario Bros., and the two-in-one with Super Spike
    /// V'Ball: a register at $6000 picks the game's part of the ROMs.
    Three,
    Two,
}

#[derive(Clone, Debug, Default, PartialEq, Eq)]
pub struct Mmc3 {
    wiring: Wiring,
    select: u8,
    regs: [u8; 8],
    mirroring: u8,
    ram_protect: u8,
    /// The multicarts' register.
    outer: u8,
    count: Scanlines,
    pub irq: bool,
}

snapshot!(Mmc3 {
    select: u8,
    regs: [u8; 8],
    mirroring: u8,
    ram_protect: u8,
    outer: u8,
    count: Scanlines,
    irq: bool,
} skip { wiring });

impl Mmc3 {
    /// The board of iNES number `mapper`, if it is one of these.
    pub fn new(mapper: u16, submapper: u8) -> Option<Self> {
        let wiring = match (mapper, submapper) {
            (4, 1) => Wiring::Mmc6,
            (4, 4) => Wiring::Nec,
            (4, _) => Wiring::Plain,
            (37, _) => Wiring::Three,
            (47, _) => Wiring::Two,
            (118, _) => Wiring::Txsrom,
            (119, _) => Wiring::Tqrom,
            _ => return None,
        };
        Some(Self {
            wiring,
            // Boards power up with the RAM usable: games rarely write $A001.
            ram_protect: if wiring == Wiring::Mmc6 { 0 } else { 0x80 },
            ..Self::default()
        })
    }

    pub fn low_port(&self) -> bool {
        matches!(self.wiring, Wiring::Mmc6 | Wiring::Three | Wiring::Two)
    }

    pub fn update(&self, b: &mut Banks, s: &Sizes) {
        let r = |i: usize| self.regs[i] as usize;
        let second_last = s.last8() - 1;
        let swap = self.select & 0x40 != 0;
        let prg = [
            if swap { second_last } else { r(6) },
            r(7),
            if swap { r(6) } else { second_last },
            second_last + 1,
        ];
        for (i, bank) in prg.into_iter().enumerate() {
            b.set_prg8(s, i, self.outer_prg(bank));
        }
        let flip = if self.select & 0x80 != 0 { 4 } else { 0 };
        let chr = [r(0) & !1, r(0) | 1, r(1) & !1, r(1) | 1, r(2), r(3), r(4), r(5)];
        for (i, &bank) in chr.iter().enumerate() {
            let slot = i ^ flip;
            match self.wiring {
                Wiring::Txsrom => {
                    b.set_chr(s, slot, 1, bank & 0x7F);
                    if slot < 4 {
                        b.nt[slot] = Nt::Ciram((bank >> 7) as u8);
                    }
                }
                Wiring::Tqrom if bank & 0x40 != 0 => b.set_chr_ram(s, slot, 1, bank & 0x3F),
                Wiring::Tqrom => b.set_chr(s, slot, 1, bank & 0x3F),
                Wiring::Three => {
                    b.set_chr(s, slot, 1, bank & 0x7F | (self.outer as usize & 4) << 5)
                }
                Wiring::Two => b.set_chr(s, slot, 1, bank & 0x7F | (self.outer as usize & 1) << 7),
                _ => b.set_chr(s, slot, 1, bank),
            }
        }
        if b.wired != Mirroring::FourScreen && self.wiring != Wiring::Txsrom {
            b.mirror(if self.mirroring & 1 != 0 {
                Mirroring::Horizontal
            } else {
                Mirroring::Vertical
            });
        }
        b.ram_enabled = self.ram_protect & 0x80 != 0;
        b.ram_writable = self.ram_protect & 0x40 == 0;
    }

    /// The multicarts' part of the PRG ROM around the MMC3's bank.
    fn outer_prg(&self, bank: usize) -> usize {
        let outer = self.outer as usize;
        match self.wiring {
            // 64 KiB for each of two games, 128 KiB for the third.
            Wiring::Three => {
                let kept = bank & if outer & 4 != 0 { 15 } else { 7 };
                kept | if outer & 3 == 3 { 8 } else { 0 } | (outer & 4) << 2
            }
            Wiring::Two => bank & 15 | (outer & 1) << 4,
            _ => bank,
        }
    }

    /// A write to $8000-$FFFF.
    pub fn write(&mut self, addr: u16, value: u8) {
        match (addr >> 13 & 3, addr & 1) {
            (0, 0) => {
                self.select = value;
                if self.wiring == Wiring::Mmc6 && value & 0x20 == 0 {
                    self.ram_protect = 0;
                }
            }
            (0, _) => self.regs[(self.select & 7) as usize] = value,
            (1, 0) => self.mirroring = value,
            (1, _) => {
                if self.wiring != Wiring::Mmc6 || self.select & 0x20 != 0 {
                    self.ram_protect = value;
                }
            }
            (2, 0) => self.count.latch = value,
            (2, _) => self.count.restart(),
            (3, 0) => {
                self.count.enabled = false;
                self.irq = false;
            }
            _ => self.count.enabled = true,
        }
    }

    /// A write to $6000-$7FFF, on the boards with a port there; returns where in the RAM it
    /// goes, if it does.
    pub fn low_write(&mut self, addr: u16, value: u8) -> Option<usize> {
        if self.wiring == Wiring::Mmc6 {
            // A half has to be readable to take writes.
            let half = if addr & 0x200 != 0 { 0xC0 } else { 0x30 };
            let open = addr >= 0x7000 && self.ram_protect & half == half;
            return open.then_some((addr & 0x3FF) as usize);
        }
        // The MMC3 takes the register for its RAM.
        if self.ram_protect & 0xC0 == 0x80 {
            self.outer = value;
        }
        None
    }

    /// What $6000-$7FFF reads, on the boards with a port there.
    pub fn low(&self, addr: u16) -> Low {
        let readable = self.ram_protect & 0xA0;
        if self.wiring != Wiring::Mmc6 || addr < 0x7000 || readable == 0 {
            Low::Open
        } else if readable & if addr & 0x200 != 0 { 0x80 } else { 0x20 } != 0 {
            Low::Ram((addr & 0x3FF) as usize)
        } else {
            Low::Bits(0xFF, 0)
        }
    }

    #[inline]
    pub fn ppu_address(&mut self, addr: u16, dot: u64) {
        self.irq |= self.count.ppu_address(addr, dot, self.wiring == Wiring::Nec);
    }

    /// A whole line's fetches: see [`crate::mapper::Mapper::line_addresses`].
    pub fn line_addresses(&mut self, tiles: bool, sprites: u8, base: u64) {
        let a12 = &mut self.count.a12;
        if !tiles && !a12.high {
            if sprites == 0 {
                return;
            }
            if sprites == 0xFF {
                // One wait, up to the first sprite's pattern.
                let low = (base + 261).wrapping_sub(a12.low_since);
                if low >= 10 {
                    self.irq |= self.count.clock(self.wiring == Wiring::Nec);
                }
                self.count.a12.high = false;
                self.count.a12.low_since = base + 321;
                return;
            }
        }
        let tile = (tiles as u16) << 12;
        // A tile's or a slot's pattern fetches come 4 dots after its nametable ones, and only a
        // wait of 10 or more dots with A12 low counts: of the 32 tiles the ends are enough.
        for at in [1, 249] {
            self.ppu_address(0x2000, base + at);
            self.ppu_address(tile, base + at + 4);
        }
        for i in 0..8 {
            self.ppu_address(0x2000, base + 257 + 8 * i);
            self.ppu_address((sprites as u16 >> i & 1) << 12, base + 261 + 8 * i);
        }
        for at in [321, 329] {
            self.ppu_address(0x2000, base + at);
            self.ppu_address(tile, base + at + 4);
        }
        self.ppu_address(0x2000, base + 337);
    }

    pub fn rises_to_irq(&self) -> Option<(u64, Option<u64>)> {
        let count = &self.count;
        (count.enabled && !self.irq && count.counter > 0 && !count.reload)
            .then(|| (count.counter as u64, (!count.a12.high).then_some(count.a12.low_since)))
    }

    /// PPU dots that can run before the IRQ could go up from what the PPU does.
    #[inline]
    pub fn horizon(&self) -> u64 {
        if self.count.enabled && !self.irq { self.count.horizon() } else { u64::MAX }
    }
}

/// An IRQ line that goes up some CPU cycles after its counter says so.
#[derive(Clone, Debug, Default, PartialEq, Eq)]
struct LateLine {
    due: u8,
    on: bool,
}

snapshot!(LateLine {
    due: u8,
    on: bool,
});

impl LateLine {
    fn raise(&mut self, cycles: u8) {
        if !self.on && self.due == 0 {
            self.due = cycles;
        }
    }

    fn clear(&mut self) {
        *self = Self::default();
    }

    #[inline]
    fn tick(&mut self) {
        if self.due > 0 {
            self.due -= 1;
            self.on = self.due == 0;
        }
    }
}

/// Taito's TC0690: the TC0190's banks, with the MMC3's counter a little late.
#[derive(Clone, Debug, Default, PartialEq, Eq)]
pub struct Tc0690 {
    prg: [u8; 2],
    /// Two banks of 2 KiB and four of 1 KiB.
    chr: [u8; 6],
    mirroring: u8,
    count: Scanlines,
    line: LateLine,
}

snapshot!(Tc0690 {
    prg: [u8; 2],
    chr: [u8; 6],
    mirroring: u8,
    count: Scanlines,
    line: LateLine,
});

impl Tc0690 {
    pub fn new() -> Self {
        Self {
            prg: [0, 1],
            ..Self::default()
        }
    }

    pub fn update(&self, b: &mut Banks, s: &Sizes) {
        for (i, &bank) in self.prg.iter().enumerate() {
            b.set_prg8(s, i, (bank & 0x3F) as usize);
        }
        b.set_prg16(s, 1, s.last8() / 2);
        for i in 0..2 {
            b.set_chr(s, i * 2, 2, self.chr[i] as usize);
        }
        for i in 4..8 {
            b.set_chr(s, i, 1, self.chr[i - 2] as usize);
        }
        b.mirror(if self.mirroring & 0x40 != 0 {
            Mirroring::Horizontal
        } else {
            Mirroring::Vertical
        });
    }

    /// A write to $8000-$FFFF; `true` when the banks change.
    pub fn write(&mut self, addr: u16, value: u8) -> bool {
        let reg = (addr & 3) as usize;
        match (addr >> 13 & 3, reg) {
            (0, 0 | 1) => self.prg[reg] = value,
            (0, _) => self.chr[reg - 2] = value,
            (1, _) => self.chr[2 + reg] = value,
            (2, _) => {
                match reg {
                    // The latch counts the other way from the MMC3's.
                    0 => self.count.latch = !value,
                    1 => self.count.restart(),
                    2 => self.count.enabled = true,
                    _ => {
                        self.count.enabled = false;
                        self.line.clear();
                    }
                }
                return false;
            }
            (_, 0) => self.mirroring = value,
            _ => return false,
        }
        true
    }

    #[inline]
    pub fn ppu_address(&mut self, addr: u16, dot: u64) {
        if self.count.ppu_address(addr, dot, false) {
            self.line.raise(4);
        }
    }

    #[inline]
    pub fn horizon(&self) -> u64 {
        if self.count.enabled && !self.line.on { self.count.horizon() } else { u64::MAX }
    }

    #[inline]
    pub fn tick(&mut self) {
        self.line.tick();
    }

    pub fn irq(&self) -> bool {
        self.line.on
    }
}

/// Tengen's RAMBO-1: more banks than the MMC3, and a counter that can count CPU cycles.
#[derive(Clone, Debug, Default, PartialEq, Eq)]
pub struct Rambo1 {
    /// Mapper 158: the CHR banks' top bit picks the nametable, as on TxSROM.
    nametables: bool,
    select: u8,
    regs: [u8; 16],
    mirroring: u8,
    a12: A12,
    latch: u8,
    counter: u8,
    reload: bool,
    enabled: bool,
    /// Counting CPU cycles, by fours.
    cycles: bool,
    prescaler: u8,
    line: LateLine,
}

snapshot!(Rambo1 {
    select: u8,
    regs: [u8; 16],
    mirroring: u8,
    a12: A12,
    latch: u8,
    counter: u8,
    reload: bool,
    enabled: bool,
    cycles: bool,
    prescaler: u8,
    line: LateLine,
} skip { nametables });

impl Rambo1 {
    pub fn new(nametables: bool) -> Self {
        Self {
            nametables,
            ..Self::default()
        }
    }

    pub fn update(&self, b: &mut Banks, s: &Sizes) {
        let r = |i: usize| self.regs[i] as usize;
        let swap = self.select & 0x40 != 0;
        b.set_prg8(s, 0, r(if swap { 15 } else { 6 }));
        b.set_prg8(s, 1, r(7));
        b.set_prg8(s, 2, r(if swap { 6 } else { 15 }));
        b.set_prg8(s, 3, s.last8());
        let flip = if self.select & 0x80 != 0 { 4 } else { 0 };
        let low = if self.select & 0x20 != 0 {
            [r(0), r(8), r(1), r(9)]
        } else {
            [r(0) & !1, r(0) | 1, r(1) & !1, r(1) | 1]
        };
        let chr = low.into_iter().chain([r(2), r(3), r(4), r(5)]);
        for (i, bank) in chr.enumerate() {
            let slot = i ^ flip;
            if self.nametables {
                b.set_chr(s, slot, 1, bank & 0x7F);
                if slot < 4 {
                    b.nt[slot] = Nt::Ciram((bank >> 7) as u8);
                }
            } else {
                b.set_chr(s, slot, 1, bank);
            }
        }
        if !self.nametables {
            b.mirror(if self.mirroring & 1 != 0 {
                Mirroring::Horizontal
            } else {
                Mirroring::Vertical
            });
        }
    }

    /// A write to $8000-$FFFF; `true` when the banks change.
    pub fn write(&mut self, addr: u16, value: u8) -> bool {
        match (addr >> 13 & 3, addr & 1) {
            (0, 0) => self.select = value,
            (0, _) => self.regs[(self.select & 15) as usize] = value,
            (1, 0) => self.mirroring = value,
            (2, 0) => {
                self.latch = value;
                return false;
            }
            (2, _) => {
                self.cycles = value & 1 != 0;
                self.reload = true;
                self.prescaler = 0;
                return false;
            }
            (3, 0) => {
                self.enabled = false;
                self.line.clear();
                return false;
            }
            (3, _) => {
                self.enabled = true;
                return false;
            }
            _ => return false,
        }
        true
    }

    /// One count, and its IRQ `late` cycles on.
    fn clock(&mut self, late: u8) {
        if self.reload {
            // A restart counts one more than the latch where that is even, which Klax needs.
            self.counter = if self.latch == 0 { 0 } else { self.latch | 1 };
            self.reload = false;
        } else if self.counter == 0 {
            self.counter = self.latch;
        } else {
            self.counter -= 1;
        }
        if self.counter == 0 && self.enabled {
            self.line.raise(late);
        }
    }

    #[inline]
    pub fn ppu_address(&mut self, addr: u16, dot: u64) {
        // Its filter wants 16 CPU cycles low.
        if self.a12.rises(addr, dot, 48) && !self.cycles {
            self.clock(2);
        }
    }

    #[inline]
    pub fn horizon(&self) -> u64 {
        if self.cycles || !self.enabled || self.line.on {
            u64::MAX
        } else if self.counter == 0 || self.reload {
            0
        } else {
            (self.counter as u64 - 1) * 10
        }
    }

    #[inline]
    pub fn tick(&mut self) {
        self.line.tick();
        if self.cycles {
            self.prescaler = self.prescaler.wrapping_add(1) & 3;
            if self.prescaler == 0 {
                self.clock(1);
            }
        }
    }

    pub fn irq(&self) -> bool {
        self.line.on
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    /// Scanlines' worth of A12 until the line goes up, `tick`ing three cycles after each rise.
    fn lines(rise: &mut dyn FnMut(u16, u64), tick: &mut dyn FnMut() -> bool) -> Option<u32> {
        for line in 1..600u32 {
            let dot = line as u64 * 341;
            rise(0x0000, dot);
            rise(0x1000, dot + 260);
            for _ in 0..5 {
                if tick() {
                    return Some(line);
                }
            }
        }
        None
    }

    #[test]
    fn the_tc0690_counts_the_latch_s_complement() {
        let board = std::cell::RefCell::new(Tc0690::new());
        for (addr, value) in [(0xC000, 0xF9), (0xC001, 0), (0xC002, 0)] {
            board.borrow_mut().write(addr, value);
        }
        let got = lines(&mut |a, d| board.borrow_mut().ppu_address(a, d), &mut || {
            board.borrow_mut().tick();
            board.borrow().irq()
        });
        assert_eq!(got, Some(7), "reloaded with 6, then six lines");
    }

    #[test]
    fn the_rambo_1_counts_lines_or_cycles() {
        let board = std::cell::RefCell::new(Rambo1::new(false));
        for (addr, value) in [(0xC000, 7), (0xC001, 0), (0xE001, 0)] {
            board.borrow_mut().write(addr, value);
        }
        let mut tick = || {
            board.borrow_mut().tick();
            board.borrow().irq()
        };
        let got = lines(&mut |a, d| board.borrow_mut().ppu_address(a, d), &mut tick);
        assert_eq!(got, Some(8));
        for (addr, value) in [(0xE000, 0), (0xC001, 1), (0xE001, 0)] {
            board.borrow_mut().write(addr, value);
        }
        // Eight counts of four cycles, and one cycle more.
        assert_eq!((1..100).find(|_| tick()), Some(33));
    }

    #[test]
    fn the_mmc6_switches_its_ram_s_halves_apart() {
        let mut board = Mmc3::new(4, 1).unwrap();
        board.write(0xA001, 0xF0);
        assert!(matches!(board.low(0x7000), Low::Open), "off by $8000");
        board.write(0x8000, 0x20);
        board.write(0xA001, 0xF0);
        assert_eq!(board.low_write(0x7201, 1), Some(0x201));
        board.write(0xA001, 0x20);
        assert!(matches!(board.low(0x7400), Low::Ram(0)));
        assert!(matches!(board.low(0x7200), Low::Bits(0xFF, 0)));
        assert_eq!(board.low_write(0x7000, 1), None);
    }
}
