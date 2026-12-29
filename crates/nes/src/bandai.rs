//! Bandai's FCG-1/2 and LZ93D50: 1 KiB CHR banks, an IRQ counter of CPU cycles, and on some
//! boards a serial EEPROM for the saves. From the NESdev wiki's "Bandai FCG board" page.

use intact_state::snapshot;

use crate::cart::Mirroring;
use crate::mapper::{Banks, Low, Sizes};

/// What the EEPROM takes or gives next.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
enum Stage {
    #[default]
    Idle,
    /// The 24C02's device address, with the direction.
    Device,
    /// The byte's address; the X24C01's comes with the direction in its lowest bit.
    Address,
    Store,
    Send,
}

intact_state::snapshot_enum!(Stage {
    Idle,
    Device,
    Address,
    Store,
    Send
});

/// A serial EEPROM on two lines: the 24C02's 256 bytes, or the X24C01's 128.
#[derive(Clone, Debug, Default, PartialEq, Eq)]
struct Eeprom {
    small: bool,
    scl: bool,
    /// The data line as it is: high unless the board or the chip pulls it down.
    sda: bool,
    /// The chip lets the data line go.
    released: bool,
    stage: Stage,
    shift: u8,
    bits: u8,
    /// The chip is holding its acknowledge.
    ack: bool,
    addr: u8,
}

snapshot!(Eeprom {
    scl: bool,
    sda: bool,
    released: bool,
    stage: Stage,
    shift: u8,
    bits: u8,
    ack: bool,
    addr: u8,
} skip { small });

impl Eeprom {
    fn at(&self) -> usize {
        self.addr as usize & if self.small { 0x7F } else { 0xFF }
    }

    /// The board drives the lines; returns a byte the chip stores, and where.
    fn drive(&mut self, scl: bool, high: bool, memory: &[u8]) -> Option<(usize, u8)> {
        let was = std::mem::replace(&mut self.scl, scl);
        let mut stored = None;
        match (was, scl) {
            (true, true) => {
                let sda = high && self.released;
                if self.sda && !sda {
                    // A start, from any point.
                    self.stage = if self.small { Stage::Address } else { Stage::Device };
                    (self.bits, self.ack, self.released) = (0, false, true);
                } else if !self.sda && sda {
                    self.stage = Stage::Idle;
                }
            }
            (false, true) => self.rise(high && self.released),
            (true, false) => stored = self.fall(memory),
            (false, false) => {}
        }
        self.sda = high && self.released;
        stored
    }

    fn rise(&mut self, sda: bool) {
        match self.stage {
            _ if self.ack => {}
            Stage::Idle => {}
            Stage::Send if self.bits == 8 => {
                // The reader's acknowledge asks for the next byte; none ends the read.
                if sda {
                    self.stage = Stage::Idle;
                } else {
                    self.addr = self.addr.wrapping_add(1);
                    self.bits = 0;
                }
            }
            _ => {
                self.shift = self.shift << 1 | sda as u8;
                self.bits += 1;
            }
        }
    }

    fn fall(&mut self, memory: &[u8]) -> Option<(usize, u8)> {
        let mut stored = None;
        if self.bits == 8 && !matches!(self.stage, Stage::Send | Stage::Idle) {
            // A byte is in: the chip acknowledges, unless it isn't the one spoken to.
            let byte = self.shift;
            let read = byte & 1 != 0;
            self.stage = match self.stage {
                Stage::Device if byte & 0xF0 != 0xA0 => Stage::Idle,
                Stage::Device if read => Stage::Send,
                Stage::Device => Stage::Address,
                Stage::Address if self.small => {
                    self.addr = byte >> 1;
                    if read { Stage::Send } else { Stage::Store }
                }
                Stage::Address => {
                    self.addr = byte;
                    Stage::Store
                }
                _ => {
                    stored = Some((self.at(), byte));
                    self.addr = self.addr.wrapping_add(1);
                    Stage::Store
                }
            };
            self.bits = 0;
            self.ack = self.stage != Stage::Idle;
            self.released = !self.ack;
            return stored;
        }
        self.ack = false;
        self.released = match self.stage {
            Stage::Send if self.bits < 8 => {
                let byte = memory.get(self.at()).copied().unwrap_or(0xFF);
                byte >> (7 - self.bits) & 1 != 0
            }
            _ => true,
        };
        stored
    }
}

#[derive(Clone, Debug, Default, PartialEq, Eq)]
pub struct Fcg {
    /// Mapper 153: RAM in the EEPROM's place, and CHR RAM, whose bank bits pick PRG.
    jump2: bool,
    /// The registers answer at $6000-$7FFF (the FCG chips) and $8000-$FFFF (the LZ93D50).
    fcg: bool,
    lz: bool,
    has_eeprom: bool,
    chr: [u8; 8],
    prg: u8,
    mirroring: u8,
    /// The last write to $800D: read, data and clock, or the RAM's switch.
    control: u8,
    latch: u16,
    counter: u16,
    enabled: bool,
    pub line: bool,
    eeprom: Eeprom,
}

snapshot!(Fcg {
    chr: [u8; 8],
    prg: u8,
    mirroring: u8,
    control: u8,
    latch: u16,
    counter: u16,
    enabled: bool,
    line: bool,
    eeprom: Eeprom,
} skip { jump2, fcg, lz, has_eeprom });

impl Fcg {
    pub fn sane(&self) -> bool {
        self.eeprom.bits <= 8
    }

    pub fn new(mapper: u16, submapper: u8) -> Self {
        let any = mapper == 16;
        Self {
            jump2: mapper == 153,
            fcg: any && submapper != 5,
            lz: !(any && submapper == 4),
            has_eeprom: mapper == 159 || (any && submapper != 4),
            eeprom: Eeprom {
                small: mapper == 159,
                released: true,
                ..Eeprom::default()
            },
            ..Self::default()
        }
    }

    pub fn low_port(&self) -> bool {
        !self.jump2
    }

    pub fn update(&self, b: &mut Banks, s: &Sizes) {
        // The outer bank's bit is in the four registers whose CHR addresses rendering uses.
        let outer = if self.jump2 {
            (self.chr[..4].iter().fold(0, |all, c| all | c) as usize & 1) << 4
        } else {
            0
        };
        b.set_prg16(s, 0, outer | (self.prg & 15) as usize);
        b.set_prg16(s, 1, if self.jump2 { outer | 15 } else { s.last8() / 2 });
        if self.jump2 {
            b.set_chr8(s, 0);
            b.ram_enabled = self.control & 0x20 != 0;
        } else {
            for (i, &bank) in self.chr.iter().enumerate() {
                b.set_chr(s, i, 1, bank as usize);
            }
        }
        b.mirror(match self.mirroring & 3 {
            0 => Mirroring::Vertical,
            1 => Mirroring::Horizontal,
            2 => Mirroring::SingleA,
            _ => Mirroring::SingleB,
        });
    }

    /// A write to $6000-$FFFF, with what the EEPROM holds; returns whether the banks change,
    /// and a byte the EEPROM stores.
    pub fn write(&mut self, addr: u16, value: u8, memory: &[u8]) -> (bool, Option<(usize, u8)>) {
        let low = addr < 0x8000;
        if !(if low { self.fcg } else { self.lz }) {
            return (false, None);
        }
        // The FCG chips write the counter itself, the LZ93D50 a latch the control copies.
        let count = if low { &mut self.counter } else { &mut self.latch };
        match addr & 15 {
            n @ 0..=7 => self.chr[n as usize] = value,
            8 => self.prg = value,
            9 => self.mirroring = value,
            0xA => {
                self.enabled = value & 1 != 0;
                self.line = false;
                if !low {
                    self.counter = self.latch;
                }
                return (false, None);
            }
            0xB => {
                *count = *count & 0xFF00 | value as u16;
                return (false, None);
            }
            0xC => {
                *count = *count & 0x00FF | (value as u16) << 8;
                return (false, None);
            }
            0xD if !low => {
                self.control = value;
                if self.has_eeprom {
                    // Reading, the board lets the data line go.
                    let high = value & 0xC0 != 0;
                    return (false, self.eeprom.drive(value & 0x20 != 0, high, memory));
                }
            }
            _ => return (false, None),
        }
        (true, None)
    }

    /// What $6000-$7FFF reads: the EEPROM's data line on bit 4.
    pub fn low(&self) -> Low {
        if self.has_eeprom {
            Low::Bits(0x10, (self.eeprom.sda as u8) << 4)
        } else {
            Low::Open
        }
    }

    #[inline]
    pub fn tick(&mut self) {
        if self.enabled {
            self.line |= self.counter == 0;
            self.counter = self.counter.wrapping_sub(1);
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    /// A game's side of the two lines.
    struct Pins {
        board: Fcg,
        memory: Vec<u8>,
    }

    impl Pins {
        fn new(mapper: u16) -> Self {
            Self {
                board: Fcg::new(mapper, 5),
                memory: vec![0; if mapper == 159 { 128 } else { 256 }],
            }
        }

        fn set(&mut self, scl: bool, sda: bool, read: bool) {
            let value = (read as u8) << 7 | (sda as u8) << 6 | (scl as u8) << 5;
            if let (_, Some((at, byte))) = self.board.write(0x800D, value, &self.memory) {
                self.memory[at] = byte;
            }
        }

        fn start(&mut self) {
            self.set(false, true, false);
            self.set(true, true, false);
            self.set(true, false, false);
            self.set(false, false, false);
        }

        fn stop(&mut self) {
            self.set(false, false, false);
            self.set(true, false, false);
            self.set(true, true, false);
        }

        fn sampled(&mut self) -> bool {
            self.set(true, true, true);
            let bit = matches!(self.board.low(), Low::Bits(_, 0x10));
            self.set(false, true, true);
            bit
        }

        /// Sends a byte; whether it was acknowledged.
        fn send(&mut self, byte: u8) -> bool {
            for i in (0..8).rev() {
                let bit = byte >> i & 1 != 0;
                self.set(false, bit, false);
                self.set(true, bit, false);
                self.set(false, bit, false);
            }
            !self.sampled()
        }

        fn receive(&mut self, more: bool) -> u8 {
            let byte = (0..8).fold(0, |b, _| b << 1 | self.sampled() as u8);
            self.set(false, !more, false);
            self.set(true, !more, false);
            self.set(false, !more, false);
            byte
        }
    }

    #[test]
    fn a_24c02_stores_and_gives_back_its_bytes() {
        let mut pins = Pins::new(16);
        pins.start();
        assert!(pins.send(0xA0) && pins.send(0x42) && pins.send(0x5A) && pins.send(0xC3));
        pins.stop();
        assert_eq!(pins.memory[0x42..0x44], [0x5A, 0xC3]);
        pins.start();
        assert!(pins.send(0xA0) && pins.send(0x42));
        pins.start();
        assert!(pins.send(0xA1));
        assert_eq!([pins.receive(true), pins.receive(false)], [0x5A, 0xC3]);
        pins.stop();
        pins.start();
        assert!(!pins.send(0x50), "another chip's address");
    }

    #[test]
    fn an_x24c01_takes_the_address_with_the_direction() {
        let mut pins = Pins::new(159);
        pins.start();
        assert!(pins.send(0x21 << 1) && pins.send(0x99));
        pins.stop();
        assert_eq!(pins.memory[0x21], 0x99);
        pins.start();
        assert!(pins.send(0x21 << 1 | 1));
        assert_eq!(pins.receive(false), 0x99);
    }

    #[test]
    fn the_counter_is_latched_on_the_lz93d50_alone() {
        let cycles = |sub, base: u16, writes: &[(u16, u8)]| {
            let mut board = Fcg::new(16, sub);
            for &(reg, value) in writes {
                board.write(base + reg, value, &[]);
            }
            (1..100_000u32).find(|_| {
                board.tick();
                board.line
            })
        };
        let writes = [(0xB, 0x10), (0xC, 1), (0xA, 1)];
        assert_eq!(cycles(5, 0x8000, &writes), Some(0x111));
        assert_eq!(cycles(4, 0x6000, &writes), Some(0x111));
        assert_eq!(cycles(4, 0x8000, &writes), None, "the FCG chips answer below $8000");
        // Set while it counts: the FCG's counter moves at once.
        let late = [(0xA, 1), (0xB, 0x10), (0xC, 0)];
        assert_eq!(cycles(4, 0x6000, &late), Some(0x11));
        assert_eq!(cycles(5, 0x8000, &late), Some(1));
    }
}
