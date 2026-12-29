//! Nintendo's MMC5: four PRG banking modes with RAM in the ROM's windows, CHR banks apart for
//! sprites and background, 1 KiB of ExRAM for nametables, extended attributes or a split screen,
//! a fill mode, a scanline IRQ found by watching the PPU's fetches, a multiplier, and two pulses
//! with a PCM channel of sound. From the NESdev wiki's "MMC5" and "MMC5 audio" pages.

use intact_state::snapshot;

use crate::apu::{Envelope, Length, DUTIES, LENGTHS, MIX};
use crate::mapper::{Banks, Sizes};

/// CPU cycles between the sound's envelope and length clocks (about 240 Hz).
const FRAME: u16 = 7458;

/// An MMC5 pulse: the APU's without the sweep, and no silence for short periods.
#[derive(Clone, Debug, Default, PartialEq, Eq)]
struct Pulse {
    duty: u8,
    step: u8,
    period: u16,
    timer: u16,
    envelope: Envelope,
    length: Length,
}

snapshot!(Pulse {
    duty: u8,
    step: u8,
    period: u16,
    timer: u16,
    envelope: Envelope,
    length: Length,
});

impl Pulse {
    fn sane(&self) -> bool {
        self.duty < 4
            && self.step < 8
            && self.period < 0x800
            && self.timer < 0x800
            && self.envelope.sane()
            && self.length.sane()
    }

    fn write(&mut self, reg: u16, value: u8) {
        match reg {
            0 => {
                self.duty = value >> 6;
                self.envelope.reg = value & 0x3F;
                self.length.halt = value & 0x20 != 0;
            }
            1 => {}
            2 => self.period = (self.period & 0x700) | value as u16,
            _ => {
                self.period = (self.period & 0xFF) | ((value as u16 & 7) << 8);
                if self.length.enabled {
                    self.length.counter = LENGTHS[(value >> 3) as usize];
                }
                self.step = 0;
                self.envelope.start = true;
            }
        }
    }

    fn clock_timer(&mut self) {
        if self.timer == 0 {
            self.timer = self.period;
            self.step = (self.step + 1) & 7;
        } else {
            self.timer -= 1;
        }
    }

    fn output(&self) -> u8 {
        if self.length.counter == 0 || DUTIES[self.duty as usize] << self.step & 0x80 == 0 {
            0
        } else {
            self.envelope.volume()
        }
    }
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Mmc5 {
    prg_mode: u8,
    chr_mode: u8,
    ram_protect: [u8; 2],
    exram_mode: u8,
    /// $5105: two bits a nametable: CIRAM page 0 or 1, ExRAM, fill.
    nt_map: u8,
    fill_tile: u8,
    fill_attr: u8,
    /// $5113-$5117.
    prg: [u8; 5],
    /// $5120-$512B, each with $5130's bits above it as written.
    chr: [u16; 12],
    chr_upper: u8,
    /// Which set $2007 goes through: the one the CPU last wrote, the background's
    /// ($5128-$512B) or the sprites'.
    last_bg: bool,
    split: u8,
    split_scroll: u8,
    split_bank: u8,
    irq_compare: u8,
    irq_enabled: bool,
    irq_pending: bool,
    in_frame: bool,
    scanline: u8,
    multiplicand: u8,
    multiplier: u8,
    exram: [u8; 0x400],
    /// What the PPU's registers say: 8x16 sprites, rendering on.
    tall_sprites: bool,
    rendering: bool,
    /// The PPU is fetching sprites.
    sprites: bool,
    /// Watching for three reads of one nametable address: the last address, the repeats.
    last_read: u16,
    repeats: u8,
    /// The read after those three marks a new scanline.
    scanline_next: bool,
    /// CPU cycles since the PPU last read, as rendering's end leaves it quiet.
    idle: u8,
    /// Background tiles fetched since the line's fetches began, and the line they're for.
    tile: u8,
    /// The last background nametable address fetched: the fetches at dots 337, 339 and 1
    /// repeat one address, and count as one tile.
    last_tile_addr: u16,
    split_line: u8,
    /// The ExRAM byte of the tile being fetched, and whether it is in the split.
    ex: u8,
    in_split: bool,
    pulses: [Pulse; 2],
    frame: u16,
    odd: bool,
    pcm: u8,
    pcm_read_mode: bool,
    pcm_irq_enabled: bool,
    pcm_irq: bool,
}

impl Default for Mmc5 {
    fn default() -> Self {
        Self::new()
    }
}

snapshot!(Mmc5 {
    prg_mode: u8,
    chr_mode: u8,
    ram_protect: [u8; 2],
    exram_mode: u8,
    nt_map: u8,
    fill_tile: u8,
    fill_attr: u8,
    prg: [u8; 5],
    chr: [u16; 12],
    chr_upper: u8,
    last_bg: bool,
    split: u8,
    split_scroll: u8,
    split_bank: u8,
    irq_compare: u8,
    irq_enabled: bool,
    irq_pending: bool,
    in_frame: bool,
    scanline: u8,
    multiplicand: u8,
    multiplier: u8,
    exram: [u8; 0x400],
    tall_sprites: bool,
    rendering: bool,
    sprites: bool,
    last_read: u16,
    repeats: u8,
    scanline_next: bool,
    idle: u8,
    tile: u8,
    last_tile_addr: u16,
    split_line: u8,
    ex: u8,
    in_split: bool,
    pulses: [Pulse; 2],
    frame: u16,
    odd: bool,
    pcm: u8,
    pcm_read_mode: bool,
    pcm_irq_enabled: bool,
    pcm_irq: bool,
});

impl Mmc5 {
    pub fn sane(&self) -> bool {
        self.pulses.iter().all(Pulse::sane) && self.frame < FRAME && self.idle < 4
    }

    pub fn new() -> Self {
        Self {
            prg_mode: 3,
            chr_mode: 0,
            ram_protect: [1, 2],
            exram_mode: 3,
            nt_map: 0,
            fill_tile: 0,
            fill_attr: 0,
            prg: [0, 0, 0, 0, 0xFF],
            chr: [0; 12],
            chr_upper: 0,
            last_bg: false,
            split: 0,
            split_scroll: 0,
            split_bank: 0,
            irq_compare: 0,
            irq_enabled: false,
            irq_pending: false,
            in_frame: false,
            scanline: 0,
            multiplicand: 0xFF,
            multiplier: 0xFF,
            exram: [0; 0x400],
            tall_sprites: false,
            rendering: false,
            sprites: false,
            last_read: 0,
            repeats: 0,
            scanline_next: false,
            idle: 0,
            tile: 0,
            last_tile_addr: 0,
            split_line: 0,
            ex: 0,
            in_split: false,
            pulses: Default::default(),
            frame: 0,
            odd: false,
            pcm: 0,
            pcm_read_mode: false,
            pcm_irq_enabled: false,
            pcm_irq: false,
        }
    }

    pub fn update(&self, b: &mut Banks, s: &Sizes) {
        let window = |b: &mut Banks, slot: usize, reg: u8, rom: bool| {
            if rom || reg & 0x80 != 0 {
                b.set_prg8(s, slot, (reg & 0x7F) as usize);
            } else {
                b.set_prg_ram(s, slot, (reg & 7) as usize);
            }
        };
        let [_, r4, r5, r6, r7] = self.prg;
        match self.prg_mode & 3 {
            0 => {
                for i in 0..4 {
                    b.set_prg8(s, i, ((r7 & 0x7C) as usize) + i);
                }
            }
            1 => {
                window(b, 0, r5 & !1, false);
                window(b, 1, r5 | 1, false);
                for i in 0..2 {
                    b.set_prg8(s, 2 + i, ((r7 & 0x7E) as usize) + i);
                }
            }
            2 => {
                window(b, 0, r5 & !1, false);
                window(b, 1, r5 | 1, false);
                window(b, 2, r6, false);
                b.set_prg8(s, 3, (r7 & 0x7F) as usize);
            }
            _ => {
                window(b, 0, r4, false);
                window(b, 1, r5, false);
                window(b, 2, r6, false);
                b.set_prg8(s, 3, (r7 & 0x7F) as usize);
            }
        }
        if s.ram > 0 {
            b.ram = ((self.prg[0] & 7) as usize * 0x2000) % s.ram;
        }
        b.ram_writable = self.ram_protect[0] & 3 == 2 && self.ram_protect[1] & 3 == 1;
    }

    /// A write to $4020-$FFFF; `true` when the banks change.
    pub fn write(&mut self, addr: u16, value: u8) -> bool {
        match addr {
            0x5000..=0x5007 => {
                let ch = (addr >> 2 & 1) as usize;
                self.pulses[ch].write(addr & 3, value);
            }
            0x5010 => {
                self.pcm_read_mode = value & 1 != 0;
                self.pcm_irq_enabled = value & 0x80 != 0;
            }
            0x5011 => {
                if !self.pcm_read_mode {
                    self.pcm_sample(value);
                }
            }
            0x5015 => {
                for (i, p) in self.pulses.iter_mut().enumerate() {
                    p.length.set_enabled(value & (1 << i) != 0);
                }
            }
            0x5100 => self.prg_mode = value & 3,
            0x5101 => self.chr_mode = value & 3,
            0x5102 => self.ram_protect[0] = value,
            0x5103 => self.ram_protect[1] = value,
            0x5104 => self.exram_mode = value & 3,
            0x5105 => self.nt_map = value,
            0x5106 => self.fill_tile = value,
            0x5107 => self.fill_attr = value & 3,
            0x5113..=0x5117 => self.prg[(addr - 0x5113) as usize] = value,
            0x5120..=0x512B => {
                let i = (addr - 0x5120) as usize;
                self.chr[i] = value as u16 | (self.chr_upper as u16 & 3) << 8;
                self.last_bg = i >= 8 && self.tall_sprites;
            }
            0x5130 => self.chr_upper = value & 3,
            0x5200 => self.split = value,
            0x5201 => self.split_scroll = value,
            0x5202 => self.split_bank = value,
            0x5203 => self.irq_compare = value,
            0x5204 => self.irq_enabled = value & 0x80 != 0,
            0x5205 => self.multiplicand = value,
            0x5206 => self.multiplier = value,
            0x5C00..=0x5FFF => {
                // In the nametable modes the CPU only gets in while the PPU renders; outside,
                // the write stores 0.
                let value = if self.exram_mode >= 2 || self.in_frame { value } else { 0 };
                if self.exram_mode != 3 {
                    self.exram[(addr & 0x3FF) as usize] = value;
                }
            }
            _ => return false,
        }
        matches!(addr, 0x5100..=0x5103 | 0x5113..=0x5117)
    }

    pub fn read(&mut self, addr: u16) -> Option<u8> {
        match addr {
            0x5010 => {
                let value = (self.pcm_irq as u8) << 7;
                self.pcm_irq = false;
                Some(value)
            }
            0x5015 => Some(
                (self.pulses[0].length.counter > 0) as u8
                    | ((self.pulses[1].length.counter > 0) as u8) << 1,
            ),
            0x5204 => {
                let value = (self.irq_pending as u8) << 7 | (self.in_frame as u8) << 6;
                self.irq_pending = false;
                Some(value)
            }
            0x5205 => Some((self.multiplicand as u16 * self.multiplier as u16) as u8),
            0x5206 => Some(((self.multiplicand as u16 * self.multiplier as u16) >> 8) as u8),
            0x5C00..=0x5FFF if self.exram_mode >= 2 => Some(self.exram[(addr & 0x3FF) as usize]),
            _ => None,
        }
    }

    pub fn rom_read(&mut self, addr: u16, value: u8) {
        if addr == 0xFFFA || addr == 0xFFFB {
            // The CPU taking the NMI: the frame is over.
            self.in_frame = false;
        }
        if self.pcm_read_mode && (0x8000..0xC000).contains(&addr) {
            self.pcm_sample(value);
        }
    }

    fn pcm_sample(&mut self, value: u8) {
        if value == 0 {
            self.pcm_irq = true;
        } else {
            self.pcm = value;
        }
    }

    pub fn ppu_register(&mut self, reg: u16, value: u8) {
        match reg {
            0 => {
                self.tall_sprites = value & 0x20 != 0;
                if !self.tall_sprites {
                    // With 8x8 sprites the background's set is not used at all, and going
                    // back to 8x16 $2007 stays on the sprites' until the other is written.
                    self.last_bg = false;
                }
            }
            1 => {
                self.rendering = value & 0x18 != 0;
                if !self.rendering {
                    self.in_frame = false;
                }
            }
            _ => {}
        }
    }

    pub fn fetching_sprites(&mut self, sprites: bool) {
        self.sprites = sprites;
        if !sprites {
            self.tile = 0;
            self.split_line = if self.in_frame { self.scanline.wrapping_add(1) } else { 0 };
        }
    }

    #[inline]
    pub fn tick(&mut self) {
        if self.idle < 3 {
            self.idle += 1;
            if self.idle == 3 {
                self.in_frame = false;
            }
        }
        self.frame += 1;
        if self.frame == FRAME {
            self.frame = 0;
            for p in &mut self.pulses {
                p.envelope.clock();
                p.length.clock();
            }
        }
        if self.odd {
            self.pulses[0].clock_timer();
            self.pulses[1].clock_timer();
        }
        self.odd = !self.odd;
    }

    pub fn irq(&self) -> bool {
        (self.irq_enabled && self.irq_pending) || (self.pcm_irq_enabled && self.pcm_irq)
    }

    /// Its channels are as loud as the APU's like them, and inverted.
    pub fn audio(&self) -> f32 {
        let pulses = MIX.pulse[(self.pulses[0].output() + self.pulses[1].output()) as usize];
        // A PCM byte is as loud as half of it on the DMC.
        let pcm = MIX.tnd[127] / 254.0 * self.pcm as f32;
        -(pulses + pcm)
    }

    fn scanline_found(&mut self) {
        if !self.in_frame {
            self.in_frame = true;
            self.scanline = 0;
        } else {
            self.scanline = self.scanline.wrapping_add(1);
            if self.scanline == self.irq_compare && self.irq_compare != 0 {
                self.irq_pending = true;
            }
        }
    }

    /// Watches a PPU read for the scanline: three reads of one nametable address, then the next.
    fn watch(&mut self, addr: u16) {
        self.idle = 0;
        if self.scanline_next {
            self.scanline_next = false;
            self.scanline_found();
        }
        if (0x2000..0x3000).contains(&addr) && addr == self.last_read {
            self.repeats = self.repeats.saturating_add(1);
            if self.repeats == 2 {
                self.scanline_next = true;
            }
        } else {
            self.repeats = 0;
        }
        self.last_read = addr;
    }

    /// The substitutions need rendering on, and are only for the background's fetches.
    fn substituting(&self) -> bool {
        self.in_frame && self.rendering && !self.sprites
    }

    /// The CHR offset of a pattern address, by the CHR mode and the set in use.
    fn chr_offset(&self, addr: u16) -> usize {
        let bg = if self.in_frame && self.rendering {
            self.tall_sprites && !self.sprites
        } else {
            self.last_bg
        };
        let (size, reg) = match (self.chr_mode, bg) {
            (0, false) => (0x2000, 7),
            (1, false) => (0x1000, if addr < 0x1000 { 3 } else { 7 }),
            (2, false) => (0x800, (addr >> 11) as usize * 2 + 1),
            (_, false) => (0x400, (addr >> 10) as usize),
            (0, true) => (0x2000, 11),
            (1, true) => (0x1000, 11),
            (2, true) => (0x800, 8 + (addr >> 11 & 1) as usize * 2 + 1),
            (_, true) => (0x400, 8 + (addr >> 10 & 3) as usize),
        };
        // The background's set mirrors its smaller banks into both halves.
        let within = if bg && size < 0x2000 {
            (addr & 0xFFF) as usize % size
        } else {
            addr as usize % size
        };
        self.chr[reg] as usize * size + within
    }

    pub fn ppu_read(&mut self, addr: u16, chr: &[u8], ciram: &[u8]) -> u8 {
        self.watch(addr);
        let sub = self.substituting();
        if addr < 0x2000 {
            let offset = if sub && self.in_split {
                let fine = ((self.split_line as u16 + self.split_scroll as u16) % 240) & 7;
                self.split_bank as usize * 0x1000 + (addr & 0xFF8 | fine) as usize
            } else if sub && self.exram_mode == 1 {
                let bank = (self.ex & 0x3F) as usize | (self.chr_upper as usize) << 6;
                bank * 0x1000 + (addr & 0xFFF) as usize
            } else {
                self.chr_offset(addr)
            };
            return chr[offset % chr.len()];
        }
        let at = (addr & 0x3FF) as usize;
        let attribute = at >= 0x3C0;
        if sub {
            if !attribute {
                // A tile's nametable fetch: count it, and see whether it lands in the split.
                if addr != self.last_tile_addr || self.tile == 0 {
                    self.tile = self.tile.saturating_add(1);
                }
                self.last_tile_addr = addr;
                let tile = self.tile - 1;
                let threshold = self.split & 0x1F;
                let right = self.split & 0x40 != 0;
                self.in_split = self.split & 0x80 != 0
                    && self.exram_mode < 2
                    && tile < 34
                    && if right { tile >= threshold } else { tile < threshold };
                if self.in_split {
                    let y = (self.split_line as u16 + self.split_scroll as u16) % 240;
                    let column = (tile & 31) as usize;
                    self.ex = self.exram[(y as usize / 8) * 32 + column];
                    return self.ex;
                }
                self.ex = self.exram[at];
            } else if self.in_split {
                let y = (self.split_line as u16 + self.split_scroll as u16) % 240;
                let column = ((self.tile.wrapping_sub(1)) & 31) as usize;
                let row = y as usize / 8;
                let byte = self.exram[0x3C0 + (row / 4) * 8 + column / 4];
                let shift = (row & 2) << 1 | (column & 2);
                return ((byte >> shift) & 3) * 0x55;
            } else if self.exram_mode == 1 {
                return (self.ex >> 6) * 0x55;
            }
        }
        match self.nt_map >> ((addr >> 10 & 3) * 2) & 3 {
            page @ (0 | 1) => ciram[(page as usize) << 10 | at],
            2 => {
                if self.exram_mode < 2 {
                    self.exram[at]
                } else {
                    0
                }
            }
            _ => {
                if attribute {
                    self.fill_attr * 0x55
                } else {
                    self.fill_tile
                }
            }
        }
    }

    pub fn ppu_write(&mut self, addr: u16, value: u8, chr: &mut [u8], chr_writable: bool, ciram: &mut [u8]) {
        if addr < 0x2000 {
            if chr_writable {
                let offset = self.chr_offset(addr) % chr.len();
                chr[offset] = value;
            }
            return;
        }
        let at = (addr & 0x3FF) as usize;
        match self.nt_map >> ((addr >> 10 & 3) * 2) & 3 {
            page @ (0 | 1) => ciram[(page as usize) << 10 | at] = value,
            2 if self.exram_mode < 2 => self.exram[at] = value,
            _ => {}
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn the_multiplier_answers_at_once() {
        let mut m = Mmc5::new();
        m.write(0x5205, 200);
        m.write(0x5206, 100);
        assert_eq!(m.read(0x5205), Some((20000 & 0xFF) as u8));
        assert_eq!(m.read(0x5206), Some((20000 >> 8) as u8));
    }

    #[test]
    fn three_reads_of_one_nametable_address_mark_a_scanline() {
        let mut m = Mmc5::new();
        m.ppu_register(1, 0x18);
        m.write(0x5203, 2);
        m.write(0x5204, 0x80);
        for _ in 0..3 {
            for _ in 0..3 {
                m.ppu_read(0x2005, &[0; 0x2000], &[0; 0x800]);
            }
            m.ppu_read(0x23C1, &[0; 0x2000], &[0; 0x800]);
            m.ppu_read(0x0010, &[0; 0x2000], &[0; 0x800]);
        }
        assert!(m.in_frame);
        assert_eq!(m.scanline, 2);
        assert!(m.irq());
        assert_eq!(m.read(0x5204), Some(0xC0));
        assert!(!m.irq());
        for _ in 0..3 {
            m.tick();
        }
        assert!(!m.in_frame, "a quiet PPU ends the frame");
    }
}
