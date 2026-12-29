//! The cartridge: its ROM and RAM chips as an iNES or NES 2.0 file lays them out, and the board
//! that maps them into the CPU's and PPU's address spaces. From the NESdev wiki's "INES" and "NES
//! 2.0" pages.

use std::sync::Arc;

use intact_state::{snapshot, snapshot_enum};

use crate::mapper::{Board, Low, Mapper, Nt};

#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub enum Mirroring {
    #[default]
    Horizontal,
    Vertical,
    /// Every nametable is the console's first 1 KiB.
    SingleA,
    /// Every nametable is the console's second 1 KiB.
    SingleB,
    /// The cartridge brings its own 2 KiB, so all four nametables are distinct.
    FourScreen,
}

snapshot_enum!(Mirroring {
    Horizontal,
    Vertical,
    SingleA,
    SingleB,
    FourScreen
});

/// Why a ROM's file didn't load.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
#[non_exhaustive]
pub enum RomError {
    /// Neither an iNES or NES 2.0 file nor a .fds one, or a disk of more sides than any had.
    NotAnNesFile,
    /// The file is shorter than its header says.
    Truncated,
    /// The cartridge has a board this crate doesn't run, by its iNES mapper number.
    UnsupportedMapper(u16),
    /// A disk needs the Disk System's BIOS, and there is none.
    NoBios,
}

impl std::fmt::Display for RomError {
    fn fmt(&self, f: &mut std::fmt::Formatter) -> std::fmt::Result {
        match self {
            Self::NotAnNesFile => f.write_str("not an NES ROM"),
            Self::Truncated => f.write_str("the ROM is cut short"),
            Self::UnsupportedMapper(n) => write!(f, "mapper {n} is not supported"),
            Self::NoBios => f.write_str("the Disk System BIOS is missing"),
        }
    }
}

impl std::error::Error for RomError {}

/// What the header says of the board.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Header {
    pub mapper: u16,
    pub submapper: u8,
    pub prg_rom: usize,
    pub chr_rom: usize,
    /// Work RAM at $6000, battery-backed or not.
    pub prg_ram: usize,
    pub prg_nvram: usize,
    pub chr_ram: usize,
    pub mirroring: Mirroring,
    pub battery: bool,
    pub trainer: bool,
    pub pal: bool,
}

impl Header {
    pub fn parse(rom: &[u8]) -> Result<Self, RomError> {
        if rom.len() < 16 || &rom[..4] != b"NES\x1A" {
            return Err(RomError::NotAnNesFile);
        }
        let h = &rom[..16];
        let nes2 = h[7] & 0x0C == 0x08;
        let mirroring = if h[6] & 0x08 != 0 {
            Mirroring::FourScreen
        } else if h[6] & 1 != 0 {
            Mirroring::Vertical
        } else {
            Mirroring::Horizontal
        };
        let battery = h[6] & 2 != 0;
        let trainer = h[6] & 4 != 0;
        let mut mapper = (h[6] >> 4 | (h[7] & 0xF0)) as u16;
        if nes2 {
            mapper |= ((h[8] & 0x0F) as u16) << 8;
            let size = |lsb: u8, msb: u8, unit: usize| -> usize {
                if msb == 0x0F {
                    // Exponent-multiplier form; a size past any real board's reads as too long for the file.
                    1usize
                        .checked_shl((lsb >> 2) as u32)
                        .filter(|&n| n <= MAX_ROM)
                        .map_or(usize::MAX, |n| n * ((lsb & 3) as usize * 2 + 1))
                } else {
                    ((msb as usize) << 8 | lsb as usize) * unit
                }
            };
            let shift = |n: u8| if n == 0 { 0 } else { 64usize << n };
            let mut header = Self {
                mapper,
                submapper: h[8] >> 4,
                prg_rom: size(h[4], h[9] & 0x0F, 0x4000),
                chr_rom: size(h[5], h[9] >> 4, 0x2000),
                prg_ram: shift(h[10] & 0x0F),
                prg_nvram: shift(h[10] >> 4),
                chr_ram: shift(h[11] & 0x0F) + shift(h[11] >> 4),
                mirroring,
                battery,
                trainer,
                // 1 is PAL; a Dendy (3) is not modelled and runs as NTSC.
                pal: h[12] & 3 == 1,
            };
            header.fit_board(h, true);
            Ok(header)
        } else {
            // Old dumping tools wrote their names into bytes 7-15: ignore the high nibble then.
            if h[12..16].iter().any(|&b| b != 0) {
                mapper &= 0x0F;
            }
            let chr_rom = h[5] as usize * 0x2000;
            let (ram, kept) = match (mapper, h[8]) {
                // MMC5 boards came with up to 64 KiB, half of it kept by a battery where there
                // is one.
                (5, _) => (0x10000, 0x8000),
                _ if h[10..16].iter().any(|&b| b != 0) => (0x2000, 0x2000),
                // SOROM and SZROM, whose battery keeps one of two chips, and SXROM, where byte 8
                // says so.
                (1, 2) => (0x4000, 0x2000),
                (1, 4) if chr_rom == 0 => (0x8000, 0x8000),
                _ => (0x2000, 0x2000),
            };
            let mut header = Self {
                mapper,
                submapper: 0,
                prg_rom: h[4].max(1) as usize * 0x4000,
                chr_rom,
                prg_ram: if battery { ram - kept } else { ram },
                prg_nvram: if battery { kept } else { 0 },
                chr_ram: if chr_rom == 0 { 0x2000 } else { 0 },
                mirroring,
                battery,
                trainer,
                // Byte 9 is often a dumper's leftover text, as bytes 7-15 can be: trusted only
                // with the bytes after it blank.
                pal: h[9] & 1 != 0 && h[10..16].iter().all(|&b| b == 0),
            };
            header.fit_board(h, false);
            Ok(header)
        }
    }

    /// Settles what the header leaves to who knows the board: old headers say nothing of the
    /// RAM's size or of which of a number's boards it is.
    fn fit_board(&mut self, h: &[u8], nes2: bool) {
        let no_ram = !nes2 || self.prg_ram + self.prg_nvram == 0;
        let mut ram = |size: usize| {
            (self.prg_ram, self.prg_nvram) = if self.battery { (0, size) } else { (size, 0) };
        };
        match self.mapper {
            // The chips' own RAM, which some headers leave out.
            80 | 207 if no_ram => ram(0x80),
            82 | 552 if no_ram => ram(0x2000),
            4 if self.submapper == 1 && no_ram => ram(0x400),
            // The EEPROMs.
            16 if !nes2 => ram(0x100),
            159 if !nes2 => ram(0x80),
            // The RAM in the chip isn't counted, though some headers do.
            19 if self.prg_nvram == crate::n163::RAM => self.prg_nvram = 0,
            // Registers take RAM's place.
            37 | 47 | 86 | 87 | 101 | 140 | 184 if !nes2 => {
                (self.prg_ram, self.prg_nvram, self.battery) = (0, 0, false)
            }
            _ => {}
        }
        // The bit for a cartridge with nametables of its own also marked boards that switch
        // them in some other way.
        let four = h[6] & 8 != 0;
        match (self.mapper, self.submapper) {
            (30, _) if four && h[6] & 1 == 0 => self.mirroring = Mirroring::SingleA,
            (70, _) if four && !nes2 => self.mapper = 152,
            (78, 0) => self.submapper = if four { 3 } else { 1 },
            // The Namco 175 is the one with RAM.
            (210, 0) => {
                let ram = if nes2 { self.prg_ram + self.prg_nvram > 0 } else { self.battery };
                self.submapper = if ram { 1 } else { 2 };
            }
            // Napoleon Senki's nametables are half the console's, half its own RAM's.
            (77, _) => self.mirroring = Mirroring::FourScreen,
            _ => {}
        }
        if self.chr_rom == 0 && !nes2 {
            self.chr_ram = match self.mapper {
                13 => 0x4000,
                28 | 30 => 0x8000,
                _ => self.chr_ram,
            };
        }
    }
}

/// More PRG or CHR than any board holds.
const MAX_ROM: usize = 1 << 26;

/// The bytes of work RAM the board has, the battery's first.
pub fn ram_len(header: &Header) -> usize {
    (header.prg_nvram + header.prg_ram).max(battery_len(header))
}

/// The bytes of work RAM a battery keeps.
pub fn battery_len(header: &Header) -> usize {
    if header.battery {
        match (header.prg_nvram, header.prg_ram) {
            // A battery and no word of what it keeps.
            (0, 0) if header.mapper != 19 => 0x2000,
            (kept, _) => kept,
        }
    } else {
        0
    }
}

/// The bytes of RAM within the board's chip that a battery keeps: the Namco 163's.
pub fn chip_battery_len(header: &Header) -> usize {
    if header.battery && header.mapper == 19 { crate::n163::RAM } else { 0 }
}

/// The bytes after the CHR ROM that a board reads as CHR too: a RAM chip beside the ROM, or
/// the blank page a switched-off ROM leaves.
pub fn chr_beside(header: &Header) -> usize {
    match header.mapper {
        77 | 119 if header.chr_rom > 0 => 0x2000,
        185 => 0x400,
        _ => 0,
    }
}

#[derive(Clone)]
pub struct Cart {
    pub header: Header,
    pub prg: Arc<[u8]>,
    /// CHR ROM, or CHR RAM when the board has no ROM; a few boards have both, the RAM after.
    pub chr: Vec<u8>,
    /// The rows of CHR's tiles as the PPU's drawing looks them up: for each row's four left
    /// pixels their high bits, then their low ones, and the same for the four right.
    pub(crate) halves: Vec<u8>,
    /// Where the RAM starts.
    pub chr_ram_from: usize,
    /// Work RAM at $6000-$7FFF, the battery-backed part first.
    pub ram: Vec<u8>,
    /// The console's 2 KiB of nametable RAM, and a four-screen board's 2 KiB after it.
    pub ciram: Vec<u8>,
    pub mapper: Mapper,
    /// Bumped by every write to RAM a battery keeps.
    pub ram_generation: u64,
    looks: Looks,
}

/// Brings the two bytes of `halves` up to date that `chr`'s byte `at` goes in.
fn halve(chr: &[u8], halves: &mut [u8], at: usize) {
    let (lo, hi) = (chr[at & !8], chr[at | 8]);
    let to = at & !0xF | (at & 7) << 1;
    halves[to] = hi & 0xF0 | lo >> 4;
    halves[to + 1] = hi << 4 | lo & 0x0F;
}

/// What the PPU's memory looked like, by number, for `Cart::look`: the banks it had since a
/// byte of it last changed.
#[derive(Clone, Default)]
struct Looks {
    seen: Vec<([usize; 8], u8, [Nt; 4], u64)>,
    now: Option<u64>,
    last: u64,
}

impl Looks {
    fn clear(&mut self) {
        self.seen.clear();
        self.now = None;
    }
}

impl Cart {
    pub fn new(rom: &[u8]) -> Result<Self, RomError> {
        let mut header = Header::parse(rom)?;
        let start = 16 + if header.trainer { 512 } else { 0 };
        if header.prg_rom == 0 || header.prg_rom > MAX_ROM || header.chr_rom > MAX_ROM {
            return Err(RomError::Truncated);
        }
        let prg_end = start + header.prg_rom;
        let chr_end = prg_end + header.chr_rom;
        // Some dumps are a little short of the CHR they declare: pad them rather than refuse.
        if rom.len() < prg_end || chr_end > rom.len() + 0x2000 {
            return Err(RomError::Truncated);
        }
        // The boards bank PRG by 16 KiB and CHR by 1 KiB at the least: a smaller chip shows up mirrored.
        let mut prg = rom[start..prg_end].to_vec();
        while prg.len() < 0x4000 {
            prg.extend_from_within(..);
        }
        // NES 2.0 can write any size: one that ends within a bank has the rest blank.
        prg.resize(prg.len().next_multiple_of(0x2000), 0xFF);
        header.prg_rom = prg.len();
        let mut chr = rom[prg_end.min(rom.len())..chr_end.min(rom.len())].to_vec();
        let mut chr_ram_from = 0;
        if header.chr_rom == 0 {
            header.chr_ram = header.chr_ram.max(0x2000).next_multiple_of(0x400);
            chr = vec![0; header.chr_ram];
        } else {
            chr.resize(header.chr_rom, 0);
            while chr.len() < 0x2000 {
                chr.extend_from_within(..);
            }
            chr.resize(chr.len().next_multiple_of(0x400), 0xFF);
            header.chr_rom = chr.len();
            chr_ram_from = chr.len();
        }
        match chr_beside(&header) {
            0 => {}
            blank if header.mapper == 185 => {
                chr.resize(chr.len() + blank, 0xFF);
                chr_ram_from = chr.len();
            }
            ram => chr.resize(chr.len() + ram, 0),
        }
        // Famicom Jump II stays black over RAM that starts out all zeros, as a chip never does.
        let mut ram = vec![if header.mapper == 153 { 0xFF } else { 0 }; ram_len(&header)];
        if header.trainer && ram.len() >= 0x2000 {
            ram[0x1000..0x1200].copy_from_slice(&rom[16..528]);
        }
        let mapper = Mapper::new(&header)?;
        let ciram = vec![
            0;
            if header.mirroring == Mirroring::FourScreen {
                0x1000
            } else {
                0x800
            }
        ];
        let mut cart = Self {
            header,
            prg: prg.into(),
            chr,
            halves: Vec::new(),
            chr_ram_from,
            ram,
            ciram,
            mapper,
            ram_generation: 0,
            looks: Looks::default(),
        };
        cart.halve(0);
        Ok(cart)
    }

    /// The Disk System's RAM adapter, its BIOS, and the disk's sides in its drive.
    pub fn fds(bios: Arc<[u8]>, sides: &[Vec<u8>]) -> Result<Self, RomError> {
        let header = Header {
            mapper: 20,
            submapper: 0,
            prg_rom: 0x2000,
            chr_rom: 0,
            prg_ram: 0x8000,
            prg_nvram: 0,
            chr_ram: 0x2000,
            mirroring: Mirroring::Horizontal,
            battery: false,
            trainer: false,
            pal: false,
        };
        // Mapper 20 is never a cartridge's: the board is the adapter's alone.
        let mut mapper = Mapper::new(&Header {
            mapper: 0,
            ..header.clone()
        })?;
        mapper.board = Board::Fds(Box::new(crate::fds::Fds::new(sides)));
        mapper.refresh();
        Ok(Self {
            prg: bios,
            chr: vec![0; 0x2000],
            halves: vec![0; 0x2000],
            chr_ram_from: 0,
            ram: vec![0; 0x8000],
            ciram: vec![0; 0x800],
            mapper,
            ram_generation: 0,
            looks: Looks::default(),
            header,
        })
    }

    pub fn battery_len(&self) -> usize {
        battery_len(&self.header)
    }

    /// What the battery keeps: the work RAM's, then that in the board's chip.
    pub fn battery_save(&self) -> Vec<u8> {
        let mut save = self.ram[..self.battery_len()].to_vec();
        if chip_battery_len(&self.header) > 0 {
            save.extend(self.mapper.n163().into_iter().flat_map(|m| m.battery_ram()));
        }
        save
    }

    /// Puts back what `battery_save` gave, with or without the chip's part.
    pub fn load_battery_save(&mut self, save: &[u8]) {
        let (ram, chip) = save.split_at(self.battery_len());
        self.ram[..ram.len()].copy_from_slice(ram);
        if let (Some(chip), Some(m)) = (chip.first_chunk(), self.mapper.n163_mut()) {
            m.load_battery_ram(*chip);
        }
    }
}

/// What of the cartridge a state carries: its RAMs and the board's registers.
#[derive(Clone, Debug, Default, PartialEq, Eq)]
pub struct CartState {
    pub ram: Vec<u8>,
    pub chr_ram: Vec<u8>,
    pub ciram: Vec<u8>,
}

snapshot!(CartState {
    ram: Vec<u8>,
    chr_ram: Vec<u8>,
    ciram: Vec<u8>,
});

impl Cart {
    /// A rendering fetch from the nametables ($2000-$2FFF): `ppu_read`'s common case inline.
    #[inline(always)]
    pub fn fetch_nt(&mut self, addr: u16, dot: u64) -> u8 {
        match &mut self.mapper.board {
            Board::Mmc3(m) => m.ppu_address(addr, dot),
            Board::Mmc5(_) | Board::Tc0690(_) | Board::Rambo1(_) => return self.ppu_read(addr, dot),
            _ => {}
        }
        match self.mapper.banks.nt[(addr >> 10 & 3) as usize] {
            Nt::Ciram(page) => self.ciram[(page as usize) << 10 | (addr & 0x3FF) as usize],
            Nt::Chr(offset) => self.chr[offset + (addr & 0x3FF) as usize],
        }
    }

    /// A rendering fetch from the pattern tables ($0000-$1FFF).
    #[inline]
    pub fn fetch_chr(&mut self, addr: u16, dot: u64) -> u8 {
        match &mut self.mapper.board {
            Board::Mmc3(m) => m.ppu_address(addr, dot),
            Board::Mmc2(_) | Board::Mmc5(_) | Board::Tc0690(_) | Board::Rambo1(_) => return self.ppu_read(addr, dot),
            _ => {}
        }
        let banks = &self.mapper.banks;
        let slot = (addr >> 10) as usize;
        let offset = banks.chr[slot] + (addr & 0x3FF) as usize;
        if banks.chr_ciram & 1 << slot != 0 {
            self.ciram[offset % self.ciram.len()]
        } else {
            self.chr[offset]
        }
    }

    /// A number for all that the PPU can read, on a board with `plain_fetches`: where it is
    /// as before, so is every byte.
    #[inline]
    pub(crate) fn look(&mut self) -> u64 {
        match self.looks.now {
            Some(look) if !self.mapper.moved => look,
            _ => self.find_look(),
        }
    }

    #[inline(never)]
    fn find_look(&mut self) -> u64 {
        self.mapper.moved = false;
        let looks = &mut self.looks;
        let b = &self.mapper.banks;
        let seen = looks.seen.iter().find(|s| s.0 == b.chr && s.1 == b.chr_ciram && s.2 == b.nt);
        let look = seen.map(|s| s.3).unwrap_or_else(|| {
            if looks.seen.len() == 16 {
                looks.seen.clear();
            }
            looks.last += 1;
            looks.seen.push((b.chr, b.chr_ciram, b.nt, looks.last));
            looks.last
        });
        looks.now = Some(look);
        look
    }

    /// Brings `halves` up to date with `chr` from `from` on.
    pub(crate) fn halve(&mut self, from: usize) {
        self.halves.resize(self.chr.len(), 0);
        for at in (from..self.chr.len() & !0xF).filter(|at| at & 8 == 0) {
            halve(&self.chr, &mut self.halves, at);
        }
    }

    /// One of the four nametables, on a board with `plain_fetches`.
    #[inline]
    pub fn nt_page(&self, page: u16) -> &[u8; 0x400] {
        let (memory, from) = match self.mapper.banks.nt[page as usize & 3] {
            Nt::Ciram(page) => (&self.ciram, (page as usize) << 10),
            Nt::Chr(offset) => (&self.chr, offset),
        };
        memory[from..].first_chunk().expect("a whole nametable")
    }

    /// A 1 KiB slot of the pattern tables, on a board with `plain_fetches`.
    #[inline]
    pub fn chr_page(&self, slot: u16) -> &[u8; 0x400] {
        let banks = &self.mapper.banks;
        let slot = slot as usize & 7;
        let (memory, from) = if banks.chr_ciram & 1 << slot != 0 {
            (&self.ciram, banks.chr[slot] % self.ciram.len())
        } else {
            (&self.chr, banks.chr[slot])
        };
        memory[from..].first_chunk().expect("a whole CHR bank")
    }

    #[inline]
    pub fn chr_byte(&self, addr: u16) -> u8 {
        self.chr_page(addr >> 10)[addr as usize & 0x3FF]
    }

    /// Any read of the PPU's, whatever the board: kept out of the fetches' common case.
    #[inline(never)]
    pub fn ppu_read(&mut self, addr: u16, dot: u64) -> u8 {
        self.mapper.ppu_address(addr, dot);
        let addr = addr & 0x3FFF;
        if let Board::Mmc5(m) = &mut self.mapper.board {
            return m.ppu_read(addr, &self.chr, &self.ciram);
        }
        let banks = &self.mapper.banks;
        if addr < 0x2000 {
            let slot = (addr >> 10) as usize;
            let offset = banks.chr[slot] + (addr & 0x3FF) as usize;
            let value = if banks.chr_ciram & 1 << slot != 0 {
                self.ciram[offset % self.ciram.len()]
            } else {
                self.chr[offset]
            };
            self.mapper.chr_fetched(addr);
            value
        } else {
            match banks.nt[(addr >> 10 & 3) as usize] {
                Nt::Ciram(page) => self.ciram[(page as usize) << 10 | (addr & 0x3FF) as usize],
                Nt::Chr(offset) => self.chr[offset + (addr & 0x3FF) as usize],
            }
        }
    }

    pub fn ppu_write(&mut self, addr: u16, value: u8, dot: u64) {
        self.mapper.ppu_address(addr, dot);
        let addr = addr & 0x3FFF;
        if let Board::Mmc5(m) = &mut self.mapper.board {
            let writable = self.chr_ram_from == 0;
            m.ppu_write(addr, value, &mut self.chr, writable, &mut self.ciram);
            return;
        }
        let banks = &self.mapper.banks;
        let mut write = |byte: &mut u8| {
            if *byte != value {
                *byte = value;
                self.looks.clear();
            }
        };
        if addr < 0x2000 {
            let slot = (addr >> 10) as usize;
            let offset = banks.chr[slot] + (addr & 0x3FF) as usize;
            if banks.chr_ciram & 1 << slot != 0 {
                let len = self.ciram.len();
                write(&mut self.ciram[offset % len]);
            } else if offset >= self.chr_ram_from {
                write(&mut self.chr[offset]);
                halve(&self.chr, &mut self.halves, offset);
            }
        } else {
            match banks.nt[(addr >> 10 & 3) as usize] {
                Nt::Ciram(page) => {
                    write(&mut self.ciram[(page as usize) << 10 | (addr & 0x3FF) as usize])
                }
                Nt::Chr(offset) if offset >= self.chr_ram_from => {
                    let at = offset + (addr & 0x3FF) as usize;
                    write(&mut self.chr[at]);
                    halve(&self.chr, &mut self.halves, at);
                }
                _ => {}
            }
        }
    }

    /// A CPU read of $4020-$FFFF, or `None` where nothing drives the bus.
    pub fn cpu_read(&mut self, addr: u16) -> Option<u8> {
        let banks = &self.mapper.banks;
        match addr {
            0x8000.. => {
                let slot = ((addr >> 13) & 3) as usize;
                let offset = banks.prg[slot] + (addr & 0x1FFF) as usize;
                let value = if banks.prg_ram & 1 << slot != 0 {
                    if self.ram.is_empty() {
                        return None;
                    }
                    self.ram[offset % self.ram.len()]
                } else {
                    self.prg[offset]
                };
                if self.mapper.watches_rom() {
                    self.mapper.rom_read(addr, value);
                }
                Some(value)
            }
            0x4800..=0x7FFF if self.mapper.low_port => self.low_read(addr),
            0x6000..=0x7FFF => {
                if let Some(offset) = banks.low_rom {
                    Some(self.prg[offset + (addr & 0x1FFF) as usize])
                } else if banks.ram_enabled && !self.ram.is_empty() {
                    let at = (banks.ram + (addr & 0x1FFF) as usize) % self.ram.len();
                    Some(self.ram[at])
                } else {
                    None
                }
            }
            _ => self.mapper.read(addr),
        }
    }

    /// A read of $4800-$7FFF where the board has more than RAM there.
    #[cold]
    fn low_read(&mut self, addr: u16) -> Option<u8> {
        if let Board::Nrom = self.mapper.board {
            return Some(self.prg[addr as usize - 0x4000]);
        }
        if addr < 0x6000 {
            return self.mapper.read(addr);
        }
        match self.mapper.low(addr) {
            Low::Ram(at) if !self.ram.is_empty() => Some(self.ram[at % self.ram.len()]),
            Low::Ram(_) | Low::Open => None,
            // The bus still carries the address' high byte, the last of the instruction.
            Low::Bits(mask, value) => Some((addr >> 8) as u8 & !mask | value),
        }
    }

    /// A write to $6000-$7FFF where the board has more than RAM there.
    #[cold]
    fn low_write(&mut self, addr: u16, value: u8) {
        if let Board::Fcg(_) = self.mapper.board {
            self.fcg_write(addr, value);
        } else if let Some(at) = self.mapper.low_write(addr, value) {
            if !self.ram.is_empty() {
                self.write_ram(at % self.ram.len(), value);
            }
        }
    }

    #[cold]
    fn fcg_write(&mut self, addr: u16, value: u8) {
        if let Some((at, byte)) = self.mapper.fcg_write(addr, value, &self.ram) {
            if at < self.ram.len() {
                self.write_ram(at, byte);
            }
        }
    }

    /// Puts `value` where the CPU would find $6000-$7FFF's `addr` now, as a cheat holds it.
    pub fn hold_ram(&mut self, addr: u16, value: u8) {
        if self.mapper.low_port {
            if let (Low::Ram(at), false) = (self.mapper.low(addr), self.ram.is_empty()) {
                self.write_ram(at % self.ram.len(), value);
            }
        } else if self.mapper.banks.ram_enabled && !self.ram.is_empty() {
            let at = (self.mapper.banks.ram + (addr & 0x1FFF) as usize) % self.ram.len();
            self.write_ram(at, value);
        }
    }

    pub fn cpu_write(&mut self, addr: u16, value: u8, cycle: u64) {
        let banks = &self.mapper.banks;
        match addr {
            0x8000.. => {
                let slot = ((addr >> 13) & 3) as usize;
                if banks.prg_ram & 1 << slot != 0 {
                    if banks.ram_writable && !self.ram.is_empty() {
                        let at = (banks.prg[slot] + (addr & 0x1FFF) as usize) % self.ram.len();
                        self.write_ram(at, value);
                    }
                    // MMC5 still sees the write: its registers are only at $5xxx, so nothing.
                    return;
                }
                if let Board::Fcg(_) = self.mapper.board {
                    return self.fcg_write(addr, value);
                }
                let rom = self.prg[banks.prg[slot] + (addr & 0x1FFF) as usize];
                self.mapper.write(addr, value, cycle, rom);
            }
            0x6000..=0x7FFF if self.mapper.low_port => self.low_write(addr, value),
            0x6000..=0x7FFF => {
                if banks.low_rom.is_none()
                    && banks.ram_enabled
                    && banks.ram_writable
                    && banks.ram_guard & 1 << ((addr >> 11) & 3) == 0
                    && !self.ram.is_empty()
                {
                    let at = (banks.ram + (addr & 0x1FFF) as usize) % self.ram.len();
                    self.write_ram(at, value);
                }
            }
            _ => self.mapper.write(addr, value, cycle, 0),
        }
    }

    fn write_ram(&mut self, at: usize, value: u8) {
        if self.ram[at] != value {
            self.ram[at] = value;
            if at < self.battery_len() {
                self.ram_generation += 1;
            }
        }
    }
}
