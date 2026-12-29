//! The boards: each turns its registers into the banks the CPU and PPU see, and some bring IRQ
//! counters and sound of their own. MMC1 and the plainest boards are here, from the NESdev wiki's
//! pages of them.

use intact_state::{snapshot, StateError};

use crate::bandai::Fcg;
use crate::cart::{Header, Mirroring, RomError};
use crate::counters::Counting;
use crate::fds::Fds;
use crate::fme7::Fme7;
use crate::mmc2::Mmc2;
use crate::mmc3::{Mmc3, Rambo1, Tc0690};
use crate::mmc5::Mmc5;
use crate::n163::N163;
use crate::simple::Simple;
use crate::vrc::{Vrc3, Vrc4, Vrc6, Vrc7};

/// Where one of the four nametables reads from.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Nt {
    /// The console's nametable RAM, by 1 KiB page.
    Ciram(u8),
    /// CHR ROM, by its offset.
    Chr(usize),
}

/// What a board with a port at $6000-$7FFF answers a read there with.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Low {
    Open,
    /// The work RAM, by its offset.
    Ram(usize),
    /// The bits of the mask, over the bus' others.
    Bits(u8, u8),
}

/// Where each window of the address spaces reads from, as the board's registers set it.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Banks {
    /// Offsets into PRG ROM of $8000, $A000, $C000 and $E000's 8 KiB, or into the work RAM
    /// for the windows `prg_ram` has a bit set for.
    pub prg: [usize; 4],
    pub prg_ram: u8,
    /// PRG ROM at $6000-$7FFF in place of the RAM, by its offset.
    pub low_rom: Option<usize>,
    /// Offsets into CHR of each 1 KiB of $0000-$1FFF, or into the nametable RAM for the
    /// slots `chr_ciram` has a bit set for.
    pub chr: [usize; 8],
    pub chr_ciram: u8,
    pub nt: [Nt; 4],
    /// Whether $6000-$7FFF reads and writes the RAM.
    pub ram_enabled: bool,
    pub ram_writable: bool,
    /// Offset into the RAM of $6000's 8 KiB.
    pub ram: usize,
    /// The 2 KiB parts of $6000-$7FFF that refuse writes, a bit each.
    pub ram_guard: u8,
    /// The nametables as the cartridge wires them, where its board doesn't switch them.
    pub wired: Mirroring,
}

impl Default for Banks {
    fn default() -> Self {
        Self {
            prg: [0, 0x2000, 0x4000, 0x6000],
            prg_ram: 0,
            low_rom: None,
            chr: std::array::from_fn(|i| i * 0x400),
            chr_ciram: 0,
            nt: [Nt::Ciram(0), Nt::Ciram(0), Nt::Ciram(1), Nt::Ciram(1)],
            ram_enabled: true,
            ram_writable: true,
            ram: 0,
            ram_guard: 0,
            wired: Mirroring::Horizontal,
        }
    }
}

impl Banks {
    pub fn mirror(&mut self, mirroring: Mirroring) {
        let pages = match mirroring {
            Mirroring::Horizontal => [0, 0, 1, 1],
            Mirroring::Vertical => [0, 1, 0, 1],
            Mirroring::SingleA => [0; 4],
            Mirroring::SingleB => [1; 4],
            Mirroring::FourScreen => [0, 1, 2, 3],
        };
        self.nt = pages.map(Nt::Ciram);
    }

    pub fn set_prg8(&mut self, s: &Sizes, slot: usize, bank: usize) {
        self.prg[slot] = s.prg8(bank);
        self.prg_ram &= !(1 << slot);
    }

    pub fn set_prg16(&mut self, s: &Sizes, slot: usize, bank: usize) {
        self.set_prg8(s, slot * 2, bank * 2);
        self.set_prg8(s, slot * 2 + 1, bank * 2 + 1);
    }

    pub fn set_prg32(&mut self, s: &Sizes, bank: usize) {
        for i in 0..4 {
            self.set_prg8(s, i, bank * 4 + i);
        }
    }

    /// Work RAM in an 8 KiB window of $8000-$FFFF; with none, the window is open bus.
    pub fn set_prg_ram(&mut self, s: &Sizes, slot: usize, bank: usize) {
        self.prg[slot] = if s.ram == 0 { 0 } else { (bank * 0x2000) % s.ram };
        self.prg_ram |= 1 << slot;
    }

    /// `size` KiB of CHR from `bank` (counted in `size` KiB) into the slots from `slot`.
    pub fn set_chr(&mut self, s: &Sizes, slot: usize, size: usize, bank: usize) {
        for i in 0..size {
            self.chr[slot + i] = s.chr1(bank * size + i);
            self.chr_ciram &= !(1 << (slot + i));
        }
    }

    pub fn set_chr8(&mut self, s: &Sizes, bank: usize) {
        self.set_chr(s, 0, 8, bank);
    }

    /// `size` KiB of the RAM a board has beside its CHR ROM, from its 1 KiB `bank`.
    pub fn set_chr_ram(&mut self, s: &Sizes, slot: usize, size: usize, bank: usize) {
        // A header without CHR ROM leaves one RAM chip, which is all of CHR.
        let (from, len) = if s.chr_beside > 0 { (s.chr, s.chr_beside) } else { (0, s.chr) };
        for i in 0..size {
            self.chr[slot + i] = from + ((bank + i) * 0x400) % len;
            self.chr_ciram &= !(1 << (slot + i));
        }
    }

    /// CHR ROM switched off: every slot reads the blank page after the ROM.
    pub fn blank_chr(&mut self, s: &Sizes) {
        self.chr = [s.chr; 8];
    }
}

/// The sizes the banks wrap at.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct Sizes {
    pub prg: usize,
    pub chr: usize,
    /// What follows the CHR ROM: a second chip of RAM, or a blank page.
    pub chr_beside: usize,
    pub ram: usize,
    /// How much of the RAM, from its start, a battery keeps.
    pub kept: usize,
}

impl Sizes {
    pub fn prg8(&self, bank: usize) -> usize {
        (bank * 0x2000) % self.prg
    }

    pub fn chr1(&self, bank: usize) -> usize {
        (bank * 0x400) % self.chr
    }

    pub fn last8(&self) -> usize {
        self.prg / 0x2000 - 1
    }
}

#[derive(Clone, Debug, Default, PartialEq, Eq)]
pub struct Mmc1 {
    shift: u8,
    control: u8,
    chr0: u8,
    chr1: u8,
    prg: u8,
    /// The CPU cycle of the last write, as writes on consecutive cycles take only the first.
    last_write: u64,
}

snapshot!(Mmc1 {
    shift: u8,
    control: u8,
    chr0: u8,
    chr1: u8,
    prg: u8,
    last_write: u64,
});

#[derive(Clone, Debug, PartialEq, Eq)]
pub enum Board {
    Nrom,
    Mmc1(Mmc1),
    /// UxROM: a 16 KiB bank at $8000, the last fixed at $C000.
    Uxrom(u8),
    /// CNROM: an 8 KiB CHR bank.
    Cnrom(u8),
    Mmc3(Mmc3),
    /// Every other board of plain registers.
    Simple(Simple),
    Mmc2(Mmc2),
    Tc0690(Tc0690),
    Rambo1(Rambo1),
    Counting(Counting),
    Fcg(Fcg),
    Vrc3(Vrc3),
    Vrc4(Vrc4),
    Mmc5(Box<Mmc5>),
    /// AxROM: a 32 KiB bank and the single nametable.
    Axrom(u8),
    N163(Box<N163>),
    Vrc6(Box<Vrc6>),
    Fme7(Box<Fme7>),
    Vrc7(Box<Vrc7>),
    /// The Disk System's RAM adapter, with the disk in its drive.
    Fds(Box<Fds>),
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Mapper {
    pub board: Board,
    pub banks: Banks,
    pub sizes: Sizes,
    /// The board has registers, or RAM of its own, at $6000-$7FFF, or ROM below $8000.
    pub low_port: bool,
    /// An MMC1A, whose RAM is always on.
    mmc1a: bool,
    /// The banks may have changed since `Cart::look` last saw them.
    pub moved: bool,
}

impl Mapper {
    pub fn new(header: &Header) -> Result<Self, RomError> {
        let sub = header.submapper;
        let board = match header.mapper {
            0 => Board::Nrom,
            1 | 155 => Board::Mmc1(Mmc1 {
                shift: 0x10,
                control: 0x0C,
                ..Mmc1::default()
            }),
            2 => Board::Uxrom(0),
            3 => Board::Cnrom(0),
            5 => Board::Mmc5(Box::default()),
            7 => Board::Axrom(0),
            9 | 10 => Board::Mmc2(Mmc2::new(header.mapper == 10)),
            16 | 153 | 159 => Board::Fcg(Fcg::new(header.mapper, sub)),
            19 => Board::N163(Box::new(N163::new(sub))),
            24 => Board::Vrc6(Box::new(Vrc6::new(false))),
            26 => Board::Vrc6(Box::new(Vrc6::new(true))),
            48 => Board::Tc0690(Tc0690::new()),
            64 | 158 => Board::Rambo1(Rambo1::new(header.mapper == 158)),
            69 => Board::Fme7(Box::default()),
            73 => Board::Vrc3(Vrc3::default()),
            85 => Board::Vrc7(Box::new(Vrc7::new(sub))),
            n => Mmc3::new(n, sub)
                .map(Board::Mmc3)
                .or_else(|| Vrc4::new(n, sub).map(Board::Vrc4))
                .or_else(|| Counting::new(n).map(Board::Counting))
                .or_else(|| Simple::new(n, sub, header.battery, header.chr_rom).map(Board::Simple))
                .ok_or(RomError::UnsupportedMapper(n))?,
        };
        let ram = crate::cart::ram_len(header);
        let low_port = match &board {
            // NROM-368's ROM starts at $4800.
            Board::Nrom => header.prg_rom > 0x8000,
            Board::Simple(m) => m.low_port(),
            Board::Mmc3(m) => m.low_port(),
            Board::Fcg(m) => m.low_port(),
            // The VRC2's bit is at $6000 where no RAM is.
            Board::Vrc4(m) => m.vrc2() && ram == 0,
            _ => false,
        };
        let chr = if header.chr_rom > 0 {
            header.chr_rom
        } else {
            header.chr_ram.max(0x2000)
        };
        let mut banks = Banks {
            wired: header.mirroring,
            ..Banks::default()
        };
        banks.mirror(header.mirroring);
        let mut mapper = Self {
            board,
            banks,
            sizes: Sizes {
                prg: header.prg_rom,
                chr,
                chr_beside: crate::cart::chr_beside(header),
                ram,
                kept: crate::cart::battery_len(header),
            },
            low_port,
            mmc1a: header.mapper == 155,
            moved: true,
        };
        mapper.update();
        Ok(mapper)
    }

    /// Recomputes the banks, after the board was changed from outside.
    pub fn refresh(&mut self) {
        self.update();
    }

    /// The Namco 163, when that is the board.
    pub fn n163(&self) -> Option<&N163> {
        match &self.board {
            Board::N163(m) => Some(m),
            _ => None,
        }
    }

    pub fn n163_mut(&mut self) -> Option<&mut N163> {
        match &mut self.board {
            Board::N163(m) => Some(m),
            _ => None,
        }
    }

    /// Goes up as what the board itself keeps of a game's save changes.
    pub fn save_generation(&self) -> u64 {
        match &self.board {
            Board::N163(m) => m.generation,
            Board::Fds(m) => m.generation,
            _ => 0,
        }
    }

    /// The Disk System's adapter, when that is the board.
    pub fn fds(&self) -> Option<&Fds> {
        match &self.board {
            Board::Fds(m) => Some(m),
            _ => None,
        }
    }

    pub fn fds_mut(&mut self) -> Option<&mut Fds> {
        match &mut self.board {
            Board::Fds(m) => Some(m),
            _ => None,
        }
    }

    /// Recomputes the banks from the board's registers.
    fn update(&mut self) {
        self.moved = true;
        let Self {
            board,
            banks: b,
            sizes: s,
            low_port,
            mmc1a,
            ..
        } = self;
        let s = &*s;
        let last16 = (s.prg / 0x4000).saturating_sub(1);
        match board {
            // NROM-368: the file's PRG is laid out from $4000.
            Board::Nrom if *low_port => {
                b.set_prg16(s, 0, 1);
                b.set_prg16(s, 1, 2);
                b.set_chr8(s, 0);
            }
            Board::Nrom => {
                b.set_prg16(s, 0, 0);
                b.set_prg16(s, 1, last16);
                b.set_chr8(s, 0);
            }
            Board::Uxrom(bank) => {
                b.set_prg16(s, 0, *bank as usize);
                b.set_prg16(s, 1, last16);
                b.set_chr8(s, 0);
            }
            Board::Cnrom(bank) => {
                b.set_prg16(s, 0, 0);
                b.set_prg16(s, 1, last16);
                b.set_chr8(s, *bank as usize);
            }
            Board::Axrom(bank) => {
                b.set_prg32(s, (*bank & 0x0F) as usize);
                b.set_chr8(s, 0);
                b.mirror(if *bank & 0x10 != 0 {
                    Mirroring::SingleB
                } else {
                    Mirroring::SingleA
                });
            }
            Board::Mmc1(m) => {
                b.mirror(match m.control & 3 {
                    0 => Mirroring::SingleA,
                    1 => Mirroring::SingleB,
                    2 => Mirroring::Vertical,
                    _ => Mirroring::Horizontal,
                });
                // SUROM and SXROM: 512 KiB of PRG, the CHR register's bit 4 picks the half.
                let outer = if s.prg > 0x40000 {
                    (m.chr0 & 0x10) as usize
                } else {
                    0
                };
                let bank = (m.prg & 0x0F) as usize;
                let last = (s.prg.min(0x40000) / 0x4000 - 1) | outer;
                match m.control >> 2 & 3 {
                    0 | 1 => b.set_prg32(s, (bank | outer) >> 1),
                    2 => {
                        b.set_prg16(s, 0, outer);
                        b.set_prg16(s, 1, bank | outer);
                    }
                    _ => {
                        b.set_prg16(s, 0, bank | outer);
                        b.set_prg16(s, 1, last);
                    }
                }
                if m.control & 0x10 != 0 {
                    b.set_chr(s, 0, 4, m.chr0 as usize);
                    b.set_chr(s, 4, 4, m.chr1 as usize);
                } else {
                    b.set_chr8(s, (m.chr0 >> 1) as usize);
                }
                b.ram_enabled = m.prg & 0x10 == 0 || *mmc1a;
                // The CHR register picks 8 KiB of the RAM with the lines its CHR leaves over.
                b.ram = 0x2000
                    * match s.ram {
                        // SOROM by bit 3, SZROM, which has CHR ROM, by bit 4. A battery keeps the
                        // second chip, and what it keeps comes first here.
                        0x4000 => {
                            let line = if s.chr >= 0x4000 { 4 } else { 3 };
                            (m.chr0 >> line & 1) as usize ^ (s.kept == 0x2000) as usize
                        }
                        // SXROM by bits 2 and 3.
                        _ => (m.chr0 >> 2 & 3) as usize,
                    };
            }
            Board::Mmc3(m) => m.update(b, s),
            Board::Simple(m) => m.update(b, s),
            Board::Mmc2(m) => m.update(b, s),
            Board::Tc0690(m) => m.update(b, s),
            Board::Rambo1(m) => m.update(b, s),
            Board::Counting(m) => m.update(b, s),
            Board::Fcg(m) => m.update(b, s),
            Board::Vrc3(m) => m.update(b, s),
            Board::Vrc4(m) => m.update(b, s),
            Board::Mmc5(m) => m.update(b, s),
            Board::N163(m) => m.update(b, s),
            Board::Vrc6(m) => m.update(b, s),
            Board::Fme7(m) => m.update(b, s),
            Board::Vrc7(m) => m.update(b, s),
            Board::Fds(m) => m.update(b, s),
        }
    }

    /// A CPU write to $4020-$FFFF; `cycle` counts CPU cycles.
    pub fn write(&mut self, addr: u16, value: u8, cycle: u64, rom_value: u8) {
        match &mut self.board {
            Board::Mmc5(m) => {
                if !m.write(addr, value) {
                    return;
                }
            }
            Board::N163(m) => {
                if !m.write(addr, value) {
                    return;
                }
            }
            Board::Fds(m) => {
                if !m.write(addr, value) {
                    return;
                }
            }
            Board::Simple(m) => {
                if !m.write(addr, value, rom_value) {
                    return;
                }
            }
            _ if addr < 0x8000 => return,
            Board::Nrom => return,
            // Discrete boards without bus-conflict guards see the AND of the ROM and the CPU.
            Board::Uxrom(bank) => *bank = value & rom_value,
            Board::Cnrom(bank) => *bank = value & rom_value,
            Board::Axrom(bank) => *bank = value,
            Board::Mmc1(m) => {
                let consecutive = cycle == m.last_write.wrapping_add(1);
                m.last_write = cycle;
                if value & 0x80 != 0 {
                    m.shift = 0x10;
                    m.control |= 0x0C;
                } else if !consecutive {
                    let full = m.shift & 1 != 0;
                    m.shift = m.shift >> 1 | (value & 1) << 4;
                    if full {
                        let v = m.shift;
                        match addr >> 13 & 3 {
                            0 => m.control = v,
                            1 => m.chr0 = v,
                            2 => m.chr1 = v,
                            _ => m.prg = v,
                        }
                        m.shift = 0x10;
                    }
                }
            }
            Board::Mmc3(m) => m.write(addr, value),
            Board::Mmc2(m) => {
                if !m.write(addr, value) {
                    return;
                }
            }
            Board::Tc0690(m) => {
                if !m.write(addr, value) {
                    return;
                }
            }
            Board::Rambo1(m) => {
                if !m.write(addr, value) {
                    return;
                }
            }
            Board::Counting(m) => {
                if !m.write(addr, value) {
                    return;
                }
            }
            Board::Vrc3(m) => {
                if !m.write(addr, value) {
                    return;
                }
            }
            Board::Vrc4(m) => {
                if !m.write(addr, value) {
                    return;
                }
            }
            // Its writes may reach its EEPROM: `fcg_write` takes them.
            Board::Fcg(_) => return,
            Board::Vrc6(m) => {
                if !m.write(addr, value) {
                    return;
                }
            }
            Board::Fme7(m) => {
                if !m.write(addr, value) {
                    return;
                }
            }
            Board::Vrc7(m) => {
                if !m.write(addr, value) {
                    return;
                }
            }
        }
        self.update();
    }

    /// A CPU write to $6000-$FFFF on Bandai's boards, whose EEPROM keeps its bytes in `ram`;
    /// returns one it stores, and where.
    pub fn fcg_write(&mut self, addr: u16, value: u8, ram: &[u8]) -> Option<(usize, u8)> {
        let Board::Fcg(m) = &mut self.board else {
            return None;
        };
        let (banks, stored) = m.write(addr, value, ram);
        if banks {
            self.update();
        }
        stored
    }

    /// A CPU write to $6000-$7FFF on a board with a port there; returns where in the RAM it
    /// goes as well, if it does.
    pub fn low_write(&mut self, addr: u16, value: u8) -> Option<usize> {
        let at = match &mut self.board {
            Board::Simple(m) => {
                m.low_write(addr, value);
                match m.low(addr) {
                    Low::Ram(at) => Some(at),
                    _ => None,
                }
            }
            Board::Mmc3(m) => m.low_write(addr, value),
            Board::Vrc4(m) => {
                m.low_write(addr, value);
                None
            }
            _ => None,
        };
        self.update();
        at
    }

    /// What a CPU read of $6000-$7FFF finds on a board with a port there.
    pub fn low(&self, addr: u16) -> Low {
        match &self.board {
            Board::Simple(m) => m.low(addr),
            Board::Mmc3(m) => m.low(addr),
            Board::Vrc4(m) => m.low(addr),
            Board::Fcg(m) => m.low(),
            _ => Low::Open,
        }
    }

    /// A $2007 read's fetch is over, for the one board that counts them.
    pub fn data_read(&mut self) {
        if let Board::Simple(m) = &mut self.board {
            if m.counts_data_reads() {
                m.data_read();
                self.update();
            }
        }
    }

    /// The PPU has read `addr` from the pattern tables, which MMC2 and MMC4 watch.
    #[inline]
    pub fn chr_fetched(&mut self, addr: u16) {
        if let Board::Mmc2(m) = &mut self.board {
            m.fetched(addr, &mut self.banks, &self.sizes);
            self.moved = true;
        }
    }

    /// A CPU read of $4020-$5FFF the board answers, if it does.
    pub fn read(&mut self, addr: u16) -> Option<u8> {
        match &mut self.board {
            Board::Mmc5(m) => m.read(addr),
            Board::N163(m) => m.read(addr),
            Board::Fds(m) => m.read(addr),
            _ => None,
        }
    }

    /// Whether the board needs to see the CPU's reads of $8000-$FFFF.
    #[inline]
    pub fn watches_rom(&self) -> bool {
        matches!(self.board, Board::Mmc5(_))
    }

    /// A CPU read of $8000-$FFFF that returned `value`.
    pub fn rom_read(&mut self, addr: u16, value: u8) {
        if let Board::Mmc5(m) = &mut self.board {
            m.rom_read(addr, value);
        }
    }

    /// A CPU write to the PPU's registers, which MMC5 watches.
    #[inline]
    pub fn ppu_register(&mut self, addr: u16, value: u8) {
        if let Board::Mmc5(m) = &mut self.board {
            m.ppu_register(addr & 7, value);
        }
    }

    /// The PPU starts its sprite fetches (`true`) or its background fetches, which MMC5 tells
    /// apart for its CHR banks.
    #[inline]
    pub fn fetching_sprites(&mut self, sprites: bool) {
        if let Board::Mmc5(m) = &mut self.board {
            m.fetching_sprites(sprites);
        }
    }

    /// Runs one CPU cycle of the board's counters and sound.
    #[inline]
    pub fn tick(&mut self) {
        match &mut self.board {
            Board::Counting(m) => m.tick(),
            Board::Fcg(m) => m.tick(),
            Board::Vrc3(m) => m.tick(),
            Board::Vrc4(m) => m.irq.tick(),
            Board::Tc0690(m) => m.tick(),
            Board::Rambo1(m) => m.tick(),
            Board::Mmc5(m) => m.tick(),
            Board::N163(m) => m.tick(),
            Board::Vrc6(m) => m.tick(),
            Board::Fme7(m) => m.tick(),
            Board::Vrc7(m) => m.tick(),
            Board::Fds(m) => m.tick(),
            _ => {}
        }
    }

    /// What the board's sound adds to the console's mix now, in the APU mixer's units.
    #[inline]
    pub fn audio(&self) -> f32 {
        match &self.board {
            Board::Mmc5(m) => m.audio(),
            Board::N163(m) => m.audio(),
            Board::Vrc6(m) => m.audio(),
            Board::Fme7(m) => m.audio(),
            Board::Vrc7(m) => m.audio(),
            Board::Fds(m) => m.audio(),
            _ => 0.0,
        }
    }

    /// An address the PPU puts on its bus, at the PPU dot `dot`, for boards that watch it.
    #[inline]
    pub fn ppu_address(&mut self, addr: u16, dot: u64) {
        match &mut self.board {
            Board::Mmc3(m) => m.ppu_address(addr, dot),
            Board::Tc0690(m) => m.ppu_address(addr, dot),
            Board::Rambo1(m) => m.ppu_address(addr, dot),
            _ => {}
        }
    }

    /// Whether rendering's fetches only read the banks: no board watching them, but for one
    /// that counts A12's rises.
    #[inline]
    pub fn plain_fetches(&self) -> bool {
        !matches!(
            self.board,
            Board::Mmc2(_) | Board::Mmc5(_) | Board::Tc0690(_) | Board::Rambo1(_)
        )
    }

    /// Whether the board counts A12's rises, those after 10 dots low.
    #[inline]
    pub fn counts_a12(&self) -> bool {
        matches!(self.board, Board::Mmc3(_))
    }

    /// A line's fetches by their pattern tables (true or a set bit for the second), the
    /// line's dot 0 at `base`, for a board that `counts_a12`.
    #[inline]
    pub fn line_addresses(&mut self, tiles: bool, sprites: u8, base: u64) {
        if let Board::Mmc3(m) = &mut self.board {
            m.line_addresses(tiles, sprites, base);
        }
    }

    /// For a board that `counts_a12`, with its IRQ on and not up: how many rises bring it, and
    /// since what dot A12 has been low.
    #[inline]
    pub fn rises_to_irq(&self) -> Option<(u64, Option<u64>)> {
        match &self.board {
            Board::Mmc3(m) => m.rises_to_irq(),
            _ => None,
        }
    }

    /// PPU dots that can run before the board's IRQ could go up from what the PPU does.
    #[inline]
    pub fn ppu_irq_horizon(&self) -> u64 {
        match &self.board {
            Board::Mmc3(m) => m.horizon(),
            Board::Tc0690(m) => m.horizon(),
            Board::Rambo1(m) => m.horizon(),
            _ => u64::MAX,
        }
    }

    pub fn irq(&self) -> bool {
        match &self.board {
            Board::Mmc3(m) => m.irq,
            Board::Tc0690(m) => m.irq(),
            Board::Rambo1(m) => m.irq(),
            Board::Counting(m) => m.line,
            Board::Fcg(m) => m.line,
            Board::Vrc3(m) => m.line,
            Board::Vrc4(m) => m.irq.line,
            Board::Mmc5(m) => m.irq(),
            Board::N163(m) => m.irq(),
            Board::Vrc6(m) => m.irq.line,
            Board::Fme7(m) => m.irq(),
            Board::Vrc7(m) => m.irq.line,
            Board::Fds(m) => m.irq(),
            _ => false,
        }
    }
}

impl Board {
    /// Whether a state's could be a running console's: no count or place in a table past its end.
    fn sane(&self) -> bool {
        match self {
            Board::Fcg(m) => m.sane(),
            Board::Vrc4(m) => m.sane(),
            Board::Mmc5(m) => m.sane(),
            Board::N163(m) => m.sane(),
            Board::Vrc6(m) => m.sane(),
            Board::Fme7(m) => m.sane(),
            Board::Vrc7(m) => m.sane(),
            Board::Fds(m) => m.sane(),
            _ => true,
        }
    }
}

/// A board's registers as a state carries them, whatever the board.
#[derive(Clone, Debug, Default, PartialEq, Eq)]
pub struct BoardState {
    kind: u8,
    mmc1: Mmc1,
    bank: u8,
    mmc3: Option<Mmc3>,
    simple: Option<Simple>,
    mmc2: Option<Mmc2>,
    tc0690: Option<Tc0690>,
    rambo1: Option<Rambo1>,
    counting: Option<Counting>,
    fcg: Option<Fcg>,
    vrc3: Option<Vrc3>,
    vrc4: Option<Vrc4>,
    mmc5: Option<Mmc5>,
    n163: Option<N163>,
    vrc6: Option<Vrc6>,
    fme7: Option<Fme7>,
    vrc7: Option<Vrc7>,
    fds: Option<Fds>,
}

snapshot!(BoardState {
    kind: u8,
    mmc1: Mmc1,
    bank: u8,
    mmc3: Option<Mmc3>,
    simple: Option<Simple>,
    mmc2: Option<Mmc2>,
    tc0690: Option<Tc0690>,
    rambo1: Option<Rambo1>,
    counting: Option<Counting>,
    fcg: Option<Fcg>,
    vrc3: Option<Vrc3>,
    vrc4: Option<Vrc4>,
    mmc5: Option<Mmc5>,
    n163: Option<N163>,
    vrc6: Option<Vrc6>,
    fme7: Option<Fme7>,
    vrc7: Option<Vrc7>,
    fds: Option<Fds>,
});

impl Mapper {
    pub fn board_state(&self) -> BoardState {
        let mut s = BoardState::default();
        match &self.board {
            Board::Nrom => {}
            Board::Mmc1(m) => (s.kind, s.mmc1) = (1, m.clone()),
            Board::Uxrom(b) => (s.kind, s.bank) = (2, *b),
            Board::Cnrom(b) => (s.kind, s.bank) = (3, *b),
            Board::Mmc3(m) => (s.kind, s.mmc3) = (4, Some(m.clone())),
            Board::Simple(m) => (s.kind, s.simple) = (6, Some(m.clone())),
            Board::Mmc2(m) => (s.kind, s.mmc2) = (9, Some(m.clone())),
            Board::Tc0690(m) => (s.kind, s.tc0690) = (48, Some(m.clone())),
            Board::Rambo1(m) => (s.kind, s.rambo1) = (64, Some(m.clone())),
            Board::Counting(m) => (s.kind, s.counting) = (18, Some(m.clone())),
            Board::Fcg(m) => (s.kind, s.fcg) = (16, Some(m.clone())),
            Board::Vrc3(m) => (s.kind, s.vrc3) = (73, Some(m.clone())),
            Board::Vrc4(m) => (s.kind, s.vrc4) = (21, Some(m.clone())),
            Board::Mmc5(m) => (s.kind, s.mmc5) = (5, Some((**m).clone())),
            Board::Axrom(b) => (s.kind, s.bank) = (7, *b),
            Board::N163(m) => (s.kind, s.n163) = (19, Some((**m).clone())),
            Board::Vrc6(m) => (s.kind, s.vrc6) = (24, Some((**m).clone())),
            Board::Fme7(m) => (s.kind, s.fme7) = (69, Some((**m).clone())),
            Board::Vrc7(m) => (s.kind, s.vrc7) = (85, Some((**m).clone())),
            Board::Fds(m) => (s.kind, s.fds) = (20, Some(m.registers())),
        }
        s
    }

    /// Puts a state's registers in, and the banks follow them.
    pub fn set_board_state(&mut self, s: BoardState) -> Result<(), StateError> {
        let missing = StateError::Corrupt;
        let board = match s.kind {
            0 => Board::Nrom,
            1 => Board::Mmc1(s.mmc1),
            2 => Board::Uxrom(s.bank),
            3 => Board::Cnrom(s.bank),
            // These read back over the cartridge's own board, whose wiring stays.
            4 => Board::Mmc3(s.mmc3.ok_or(missing)?),
            6 => Board::Simple(s.simple.ok_or(missing)?),
            9 => Board::Mmc2(s.mmc2.ok_or(missing)?),
            48 => Board::Tc0690(s.tc0690.ok_or(missing)?),
            64 => Board::Rambo1(s.rambo1.ok_or(missing)?),
            18 => Board::Counting(s.counting.ok_or(missing)?),
            16 => Board::Fcg(s.fcg.ok_or(missing)?),
            73 => Board::Vrc3(s.vrc3.ok_or(missing)?),
            21 => Board::Vrc4(s.vrc4.ok_or(missing)?),
            5 => Board::Mmc5(Box::new(s.mmc5.ok_or(missing)?)),
            7 => Board::Axrom(s.bank),
            19 => Board::N163(Box::new(s.n163.ok_or(missing)?)),
            24 => Board::Vrc6(Box::new(s.vrc6.ok_or(missing)?)),
            69 => Board::Fme7(Box::new(s.fme7.ok_or(missing)?)),
            85 => Board::Vrc7(Box::new(s.vrc7.ok_or(missing)?)),
            20 => Board::Fds(Box::new(s.fds.ok_or(missing)?)),
            _ => return Err(StateError::Corrupt),
        };
        if std::mem::discriminant(&board) != std::mem::discriminant(&self.board) {
            return Err(StateError::OtherGame);
        }
        // What the cartridge fixes stays the cartridge's.
        let board = match (board, &self.board) {
            (Board::Vrc6(mut new), Board::Vrc6(old)) => {
                new.keep_wiring(old);
                Board::Vrc6(new)
            }
            (Board::Vrc7(mut new), Board::Vrc7(old)) => {
                new.keep_wiring(old);
                Board::Vrc7(new)
            }
            (Board::N163(mut new), Board::N163(old)) => {
                new.keep_wiring(old);
                Board::N163(new)
            }
            (Board::Fds(mut new), Board::Fds(old)) => {
                new.keep_wiring(old);
                Board::Fds(new)
            }
            (board, _) => board,
        };
        if !board.sane() {
            return Err(StateError::Corrupt);
        }
        self.board = board;
        self.update();
        Ok(())
    }
}
