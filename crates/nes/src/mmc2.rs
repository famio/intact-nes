//! Nintendo's MMC2 and MMC4: each pattern table has two CHR banks, and the PPU's own fetches of
//! tiles $FD and $FE switch between them. From the NESdev wiki's "MMC2" and "MMC4" pages.

use intact_state::snapshot;

use crate::cart::Mirroring;
use crate::mapper::{Banks, Sizes};

#[derive(Clone, Debug, Default, PartialEq, Eq)]
pub struct Mmc2 {
    /// The MMC4: 16 KiB PRG banks, and all eight rows of the left table's tiles switch.
    mmc4: bool,
    prg: u8,
    /// For each pattern table, the bank after tile $FD and the one after $FE.
    chr: [[u8; 2]; 2],
    /// Whether each table's last switching tile was $FE.
    latch: [bool; 2],
    mirroring: u8,
}

snapshot!(Mmc2 {
    prg: u8,
    chr: [[u8; 2]; 2],
    latch: [bool; 2],
    mirroring: u8,
} skip { mmc4 });

impl Mmc2 {
    pub fn new(mmc4: bool) -> Self {
        Self {
            mmc4,
            latch: [true; 2],
            ..Self::default()
        }
    }

    pub fn update(&self, b: &mut Banks, s: &Sizes) {
        let bank = (self.prg & 15) as usize;
        if self.mmc4 {
            b.set_prg16(s, 0, bank);
            b.set_prg16(s, 1, s.last8() / 2);
        } else {
            b.set_prg8(s, 0, bank);
            for i in 1..4 {
                b.set_prg8(s, i, (s.last8() + i).saturating_sub(3));
            }
        }
        for table in 0..2 {
            self.update_table(b, s, table);
        }
        b.mirror(if self.mirroring & 1 != 0 {
            Mirroring::Horizontal
        } else {
            Mirroring::Vertical
        });
    }

    fn update_table(&self, b: &mut Banks, s: &Sizes, table: usize) {
        let bank = self.chr[table][self.latch[table] as usize] & 0x1F;
        b.set_chr(s, table * 4, 4, bank as usize);
    }

    /// A write to $8000-$FFFF; `true` when the banks change.
    pub fn write(&mut self, addr: u16, value: u8) -> bool {
        match addr >> 12 {
            0xA => self.prg = value,
            n @ 0xB..=0xE => {
                let n = n as usize - 0xB;
                self.chr[n >> 1][n & 1] = value;
            }
            0xF => self.mirroring = value,
            _ => return false,
        }
        true
    }

    /// The PPU has read `addr` from the pattern tables: a switching tile's upper plane sets
    /// the bank of the fetches after it.
    #[inline]
    pub fn fetched(&mut self, addr: u16, b: &mut Banks, s: &Sizes) {
        let fe = match addr & 0x0FF8 {
            0x0FD8 => false,
            0x0FE8 => true,
            _ => return,
        };
        let table = (addr >> 12 & 1) as usize;
        // The MMC2 decodes the left table's tiles in full: their first row alone switches.
        if table == 0 && !self.mmc4 && addr & 7 != 0 {
            return;
        }
        if self.latch[table] != fe {
            self.latch[table] = fe;
            self.update_table(b, s, table);
        }
    }
}
