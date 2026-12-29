//! The console around the CPU: its RAM, the PPU and APU run in step with every CPU cycle, the
//! controllers and OAM DMA. From the NESdev wiki's "CPU memory map", "DMA" and "Standard
//! controller" pages.

use intact_state::snapshot;

use crate::apu::Apu;
use crate::cart::Cart;
use crate::cheat::Code;
use crate::cpu::Bus;
use crate::line::Write;
use crate::ppu::Ppu;

/// Master clocks per CPU cycle and per PPU dot, NTSC.
pub const CPU_DIVIDER: u64 = 12;
pub const PPU_DIVIDER: u64 = 4;
/// The same, PAL.
pub const PAL_CPU_DIVIDER: u64 = 16;
pub const PAL_PPU_DIVIDER: u64 = 5;

/// How the console's clocks divide its master clock.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
struct Timing {
    cpu: u64,
    ppu: u64,
    /// Where in a CPU cycle the access lands, in master clocks: reads early, writes late.
    read_at: u64,
    write_at: u64,
    /// From there in a read to its end, when the PPU's sprite flags are taken.
    status_late: u64,
}

// M2 rises 4.5 clocks into the 2A03's 12 and stays high 7.5 (a duty of 15/24), and 6.5 into the
// 2A07's 16, high 9.5 (19/32): reads land there, rounded. A write's value is on the bus from the
// cycle's middle, and lands a clock on.
impl Timing {
    /// The whole dots in `clocks`: a division by a number the compiler knows.
    #[inline(always)]
    fn dots(&self, clocks: u64) -> u64 {
        if self.ppu == PPU_DIVIDER { clocks / PPU_DIVIDER } else { clocks / PAL_PPU_DIVIDER }
    }

    /// The whole CPU cycles in `clocks`.
    #[inline(always)]
    fn cycles(&self, clocks: u64) -> u64 {
        if self.cpu == CPU_DIVIDER { clocks / CPU_DIVIDER } else { clocks / PAL_CPU_DIVIDER }
    }
}

const NTSC: Timing = Timing { cpu: CPU_DIVIDER, ppu: PPU_DIVIDER, read_at: 5, write_at: 7, status_late: 7 };
const PAL: Timing = Timing { cpu: PAL_CPU_DIVIDER, ppu: PAL_PPU_DIVIDER, read_at: 7, write_at: 9, status_late: 9 };
/// The PPU's lag behind the CPU, in master clocks, from where each powers on.
const PPU_OFFSET: u64 = 1;

/// The most writes to the scroll that wait for the PPU.
const WRITES_KEPT: usize = 2048;

/// A PPUSTATUS read that holds good for a while.
#[derive(Clone, Copy, Default)]
pub(crate) struct Status {
    pub value: u8,
    /// The master clock before which the read's cycle has to end.
    until: u64,
}

#[derive(Clone)]
pub struct System {
    pub ram: [u8; 0x800],
    pub ppu: Ppu,
    pub apu: Apu,
    pub cart: Cart,
    /// Master clocks run.
    pub clock: u64,
    /// CPU cycles run.
    pub cycles: u64,
    /// The 2A03's outside data bus, what a read nothing drives returns.
    pub open_bus: u8,
    /// The CPU's own data bus inside the 2A03: the CPU's reads and writes set it, DMA
    /// reads do not. $4015 reads go only here, and its bit 5 comes from here.
    internal_bus: u8,
    pub pads: [u8; 2],
    shifters: [u8; 2],
    /// The OUT0 pin the pads' strobe hangs on.
    strobe: bool,
    /// The last value written to $4016's bit 0, out on OUT0 from the next put cycle.
    out_reg: bool,
    out_pending: bool,
    /// The CPU cycle at whose end it goes out: only the pads see, so they look when read.
    out_at: u64,
    /// A read of each port has ended and its clock is still to come off the shift register.
    pad_clock_due: [bool; 2],
    /// An OAM DMA asked for, by its page.
    oam_dma: Option<u8>,
    rom_cheats: Vec<Code>,
    ram_cheats: Vec<Code>,
    /// The CPU cycle of each port's last read.
    pad_read_cycle: [Option<u64>; 2],
    /// The APU's IRQ as the CPU sees it at the end of a cycle.
    apu_irq: bool,
    /// A DMA has held the CPU since the CPU last asked.
    dma_halt: bool,
    /// The read under way is an instruction's first, with a DMA waiting.
    opcode: bool,
    timing: Timing,
    /// The master clock the PPU's next dot is due at. The PPU runs behind the CPU and catches
    /// up only when something could see it: an access to it or to the cartridge, or a cycle's
    /// end at or past `ppu_event`.
    ppu_due: u64,
    /// The master clock by which the PPU may next change what the CPU sees at a cycle's end:
    /// /NMI, the board's IRQ, the frame's end.
    ppu_event: u64,
    /// The board watches the CPU's reads or keeps PPU state the CPU reads: the PPU keeps step.
    lockstep: bool,
    /// The board has counters or sound clocked by the CPU.
    ticking: bool,
    /// The board can raise an IRQ.
    board_irq: bool,
    /// $8000-$FFFF reads are plain ROM reads: no RAM banked there, no board watching, no
    /// Game Genie codes.
    rom_plain: bool,
    /// The master clock from which a cycle's end has more to do than count: the PPU's next
    /// event, the APU's, or at once after anything changed what the CPU sees.
    slow_at: u64,
    /// What the last PPUSTATUS read said, and until when another says the same and does
    /// nothing more.
    pub(crate) status: Status,
    /// Writes to the scroll that the PPU, running behind, has still to come to, and what they
    /// leave in PPUCTRL.
    writes: Vec<Write>,
    ctrl_kept: u8,
    /// The master clock from which on they no longer can.
    keep_before: u64,
    /// /NMI (bit 0) and /IRQ (bit 1) as the CPU sees them at the last cycle's end.
    lines: u8,
}

impl System {
    pub fn new(cart: Cart) -> Self {
        use crate::mapper::Board;
        let lockstep = matches!(cart.mapper.board, Board::Mmc5(_));
        let ticking = !matches!(
            cart.mapper.board,
            Board::Nrom
                | Board::Mmc1(_)
                | Board::Uxrom(_)
                | Board::Cnrom(_)
                | Board::Mmc3(_)
                | Board::Axrom(_)
                | Board::Simple(_)
                | Board::Mmc2(_)
        );
        let board_irq = ticking || matches!(cart.mapper.board, Board::Mmc3(_));
        let mut sys = Self {
            ram: [0; 0x800],
            ppu: Ppu::new(),
            apu: Apu::new(),
            cart,
            clock: 0,
            cycles: 0,
            open_bus: 0,
            internal_bus: 0,
            pads: [0; 2],
            shifters: [0; 2],
            strobe: false,
            out_reg: false,
            out_pending: false,
            out_at: 0,
            pad_clock_due: [false; 2],
            oam_dma: None,
            apu_irq: false,
            dma_halt: false,
            opcode: false,
            pad_read_cycle: [None; 2],
            rom_cheats: Vec::new(),
            ram_cheats: Vec::new(),
            timing: NTSC,
            ppu_due: PPU_DIVIDER,
            ppu_event: 0,
            lockstep,
            ticking,
            board_irq,
            rom_plain: false,
            slow_at: 0,
            status: Status::default(),
            writes: Vec::new(),
            ctrl_kept: 0,
            keep_before: 0,
            lines: 0,
        };
        sys.check_rom_plain();
        sys.apu.quiet = !ticking;
        sys
    }

    /// Finds whether $8000-$FFFF reads are plain ROM reads, after the banks or the codes change.
    fn check_rom_plain(&mut self) {
        self.rom_plain = self.cart.mapper.banks.prg_ram == 0
            && !self.cart.mapper.watches_rom()
            && self.rom_cheats.is_empty();
    }

    /// A PAL console's clocks, PPU and APU in place of an NTSC one's.
    pub fn set_pal(&mut self, pal: bool) {
        self.timing = if pal { PAL } else { NTSC };
        self.ppu.set_pal(pal);
        self.apu.set_pal(pal);
        self.sync_ppu();
    }

    /// Lines the PPU's next dot up with the dots it has run, as after a state's load.
    pub fn sync_ppu(&mut self) {
        self.status.until = 0;
        self.slow_at = 0;
        self.ppu_due = (self.ppu.dots + 1) * self.timing.ppu;
        self.ppu_event = 0;
        self.check_rom_plain();
    }

    pub fn pal(&self) -> bool {
        self.timing == PAL
    }

    /// Runs the PPU up to the master clock.
    #[inline]
    fn advance_ppu(&mut self) {
        let target = self.clock.saturating_sub(PPU_OFFSET);
        if self.ppu_due <= target {
            let dots = self.timing.dots(target - self.ppu_due) + 1;
            if self.writes.is_empty() {
                self.ppu.run(&mut self.cart, dots);
            } else {
                self.ppu.run_written(&mut self.cart, dots, &self.writes);
                self.writes.clear();
            }
            self.ppu_due += dots * self.timing.ppu;
        } else if !self.writes.is_empty() {
            self.ppu.run_written(&mut self.cart, 0, &self.writes);
            self.writes.clear();
        }
    }

    /// Whether a write to one of the PPU's scroll registers can wait for the PPU to come by
    /// itself, and then keeps it.
    #[inline]
    fn keep_write(&mut self, addr: u16, value: u8, clock: u64) -> bool {
        let addr = addr & 7;
        if !matches!(addr, 0 | 5 | 6) || self.lockstep || self.writes.len() >= WRITES_KEPT {
            return false;
        }
        if self.writes.is_empty() {
            // The PPU stays as it is till these are made: it is asked once for all of them.
            let dots = self.ppu.writes_wait();
            self.keep_before = self.ppu_due + PPU_OFFSET + dots * self.timing.ppu;
            self.ctrl_kept = self.ppu.ctrl;
            if dots == 0 {
                return false;
            }
        }
        if clock >= self.keep_before {
            return false;
        }
        if addr == 0 {
            // The pattern tables and the sprites' size move what the PPU does outside itself.
            if (self.ctrl_kept ^ value) & 0x38 != 0 {
                return false;
            }
            self.ctrl_kept = value;
        }
        let target = clock - PPU_OFFSET;
        let ahead = if self.ppu_due <= target { self.timing.dots(target - self.ppu_due) + 1 } else { 0 };
        self.writes.push(Write { dot: self.ppu.dots + ahead, addr, value });
        self.status.until = 0;
        true
    }

    /// The CPU's write to the PPU on the plain cycle `ahead` of the next one, if it can wait.
    #[inline]
    pub(crate) fn keep_write_ahead(&mut self, addr: u16, value: u8, ahead: u64) -> bool {
        let clock = self.clock + ahead * self.timing.cpu + self.timing.write_at;
        self.keep_write(addr, value, clock)
    }

    /// The CPU reached one of the PPU's registers: that can clock the board's counters through
    /// the PPU's address bus, or change what the board keeps.
    #[inline]
    fn ppu_reached(&mut self) {
        if self.board_irq || self.lockstep {
            self.ppu_event = 0;
            self.changed();
        }
    }

    /// Runs the PPU up to the master clock, and finds when it next needs to.
    #[inline(never)]
    pub fn run_ppu(&mut self) {
        self.advance_ppu();
        self.ppu_event = if self.lockstep {
            0
        } else {
            // A dot early, as the odd frames' skipped dot can bring an event one nearer.
            let mut irq = self.cart.mapper.ppu_irq_horizon();
            if let Some((rises, low_since)) = self.cart.mapper.rises_to_irq() {
                irq = irq.max(self.ppu.dots_to_rise(rises, low_since));
            }
            let dots = self.ppu.dots_to_event().min(irq).saturating_sub(1);
            dots.saturating_mul(self.timing.ppu)
                .saturating_add(self.ppu_due + PPU_OFFSET)
        };
    }

    /// The CPU cycles from here that surely only count, should the CPU stay on RAM and ROM.
    #[inline]
    pub(crate) fn plain_cycles(&self) -> u64 {
        if self.oam_dma.is_some() || self.apu.dma_wanted() || !self.rom_plain {
            return 0;
        }
        self.timing.cycles(self.slow_at.saturating_sub(self.clock + 1))
    }

    /// The CPU cycles from here within which PPUSTATUS reads as it last did.
    #[inline]
    pub(crate) fn status_cycles(&self) -> u64 {
        self.timing.cycles(self.status.until.saturating_sub(self.clock + 1))
    }

    /// Whether PPUSTATUS surely reads as it last did on the cycle under way.
    #[inline]
    fn status_holds(&self) -> bool {
        self.clock + self.timing.cpu < self.status.until
    }

    /// Counts `cycles` of them run.
    #[inline]
    pub(crate) fn pass_plain(&mut self, cycles: u64) {
        self.clock += cycles * self.timing.cpu;
        self.cycles += cycles;
    }

    /// /IRQ as the CPU sees it.
    #[inline]
    pub(crate) fn irq_low(&self) -> bool {
        self.lines & 2 != 0
    }

    #[inline(always)]
    fn start_cycle(&mut self, at: u64) {
        self.clock += at;
    }

    #[inline(always)]
    fn end_cycle(&mut self, at: u64) {
        self.clock += self.timing.cpu - at;
        if self.clock >= self.slow_at {
            self.slow_cycle();
        }
        self.cycles += 1;
    }

    /// A cycle's end with more to it than the count: the PPU's or the APU's next event, a
    /// board clocked every cycle, or a cycle on which something changed what the CPU sees.
    #[inline(never)]
    fn slow_cycle(&mut self) {
        if self.clock >= self.ppu_event {
            self.run_ppu();
        }
        let now = self.cycles;
        self.apu_irq = self.apu.irq();
        if self.ticking {
            self.cart.mapper.tick();
            self.apu.tick(self.cart.mapper.audio(), now);
        } else if now >= self.apu.next {
            self.apu.event(now, 0.0);
        }
        let irq = self.apu_irq || (self.board_irq && self.cart.mapper.irq());
        self.lines = self.ppu.nmi() as u8 | (irq as u8) << 1;
        // Until the next event nothing the CPU sees changes, unless the APU's line moved and
        // shows a cycle late, or the board needs every cycle.
        self.slow_at = if self.ticking || self.apu.irq() != self.apu_irq {
            0
        } else {
            let apu = self.clock + (self.apu.next - now) * self.timing.cpu;
            apu.min(self.ppu_event)
        };
    }

    /// Something the CPU sees may have changed during this cycle: look again as it ends.
    #[inline(always)]
    fn changed(&mut self) {
        self.slow_at = 0;
    }

    /// The CPU's write to $4016 on cycle `now`: the 2A03 puts it out on its OUT pins as the
    /// next put cycle starts.
    #[inline]
    fn write_pads(&mut self, value: u8, now: u64) {
        self.settle_strobe(now);
        self.out_reg = value & 1 != 0;
        self.out_pending = true;
        self.out_at = now + (now & 1);
    }

    /// The same on the plain cycle `ahead` of the next one.
    #[inline(never)]
    pub(crate) fn write_pads_ahead(&mut self, value: u8, ahead: u64) {
        self.write_pads(value, self.cycles + ahead);
    }

    /// Brings the pads' strobe up to the start of CPU cycle `now`.
    #[inline]
    fn settle_strobe(&mut self, now: u64) {
        if self.out_pending && self.out_at < now {
            self.out_pending = false;
            self.clock_pad(0);
            self.clock_pad(1);
            self.strobe = self.out_reg;
        }
        self.update_strobe();
    }

    /// The clock a port's last read gave as its read signal rose, unless the strobe holds it.
    fn clock_pad(&mut self, port: usize) {
        if std::mem::take(&mut self.pad_clock_due[port]) && !self.strobe {
            // Once the eight buttons are out, an official pad returns ones.
            self.shifters[port] = self.shifters[port] >> 1 | 0x80;
        }
    }

    fn peek_read(&mut self, addr: u16) -> u8 {
        match addr {
            0x0000..=0x1FFF => self.ram[(addr & 0x7FF) as usize],
            0x2000..=0x3FFF => {
                if addr & 7 == 2 && self.status_holds() {
                    return self.status.value;
                }
                self.status.until = 0;
                self.advance_ppu();
                self.ppu_reached();
                self.ppu.read(addr)
            }
            0x4015 => {
                // $4015 does not drive bit 5.
                self.apu.read_status(self.cycles) | (self.internal_bus & 0x20)
            }
            0x4016 | 0x4017 => {
                self.settle_strobe(self.cycles);
                (self.open_bus & 0xE0) | self.pad_bit((addr & 1) as usize, self.cycles)
            }
            0x4000..=0x401F => self.open_bus,
            _ => {
                if self.lockstep {
                    self.run_ppu();
                }
                let value = self.cart.cpu_read(addr).unwrap_or(self.open_bus);
                if self.rom_cheats.is_empty() || addr < 0x8000 {
                    value
                } else {
                    self.patched(addr, value)
                }
            }
        }
    }

    /// The bit a pad gives a read on CPU cycle `now`.
    #[inline]
    fn pad_bit(&mut self, port: usize, now: u64) -> u8 {
        // The pad clocks as the port's read signal rises: reads on back-to-back cycles, as a
        // DMA's halted CPU makes, hold it low, read the same bit and clock it once.
        let held = self.pad_read_cycle[port] == Some(now.wrapping_sub(1));
        if !held {
            self.clock_pad(port);
        }
        self.pad_read_cycle[port] = Some(now);
        self.pad_clock_due[port] = true;
        self.shifters[port] & 1
    }

    /// The CPU's read of a pad on the plain cycle `ahead` of the next one: it changes nothing
    /// else, and finds the address's high byte on the bus.
    #[inline(never)]
    pub(crate) fn read_pad(&mut self, port: usize, ahead: u64) -> u8 {
        self.settle_strobe(self.cycles + ahead);
        0x40 | self.pad_bit(port, self.cycles + ahead)
    }

    #[cold]
    fn patched(&self, addr: u16, value: u8) -> u8 {
        self.rom_cheats
            .iter()
            .find(|c| c.address == addr && c.compare.is_none_or(|v| v == value))
            .map_or(value, |c| c.value)
    }

    /// Holds the RAM the raw codes name at their values, as a frame ends.
    pub fn hold_ram_cheats(&mut self) {
        for c in &self.ram_cheats {
            match c.address {
                0x0000..=0x1FFF => self.ram[(c.address & 0x7FF) as usize] = c.value,
                0x6000..=0x7FFF => self.cart.hold_ram(c.address, c.value),
                _ => {}
            }
        }
    }

    pub fn set_cheats(&mut self, codes: &[Code]) {
        (self.rom_cheats, self.ram_cheats) =
            codes.iter().copied().partition(|c| c.address >= 0x8000);
        self.check_rom_plain();
    }

    fn poke(&mut self, addr: u16, value: u8) {
        match addr {
            0x0000..=0x1FFF => self.ram[(addr & 0x7FF) as usize] = value,
            0x2000..=0x3FFF => {
                if self.keep_write(addr, value, self.clock) {
                    return;
                }
                self.status.until = 0;
                self.advance_ppu();
                self.ppu_reached();
                if addr & 7 == 0 {
                    // /NMI may go up or down.
                    self.changed();
                }
                self.cart.mapper.ppu_register(addr, value);
                self.ppu.write(addr, value, &mut self.cart);
            }
            0x4014 => self.oam_dma = Some(value),
            0x4016 => self.write_pads(value, self.cycles),
            0x4000..=0x4017 => self.apu.write(addr, value, self.cycles),
            0x4018..=0x401F => {}
            _ => {
                // Banks, mirroring and IRQ counters change under the PPU's fetches.
                self.run_ppu();
                self.ppu_event = 0;
                self.cart.cpu_write(addr, value, self.cycles);
                self.check_rom_plain();
            }
        }
    }

    /// Copies `bytes` of the RAM from `from` on to OAM at once, two plain cycles each, if the
    /// PPU leaves OAM alone for that long.
    fn copy_oam(&mut self, from: u16, bytes: usize) -> bool {
        self.run_ppu();
        let cycles = 2 * bytes as u64;
        // A dot or two more than they take.
        if !self.ppu.oam_free(cycles * self.timing.cpu / self.timing.ppu + 2) {
            return false;
        }
        let at = from as usize & 0x7FF;
        self.ppu.write_oams(&self.ram[at..at + bytes]);
        self.open_bus = self.ram[at + bytes - 1];
        self.status.until = 0;
        self.pass_plain(cycles);
        true
    }

    /// Runs the DMAs waiting on the CPU's next read: the CPU halts on that read, repeating it
    /// while the DMA unit takes the bus. Reads go on get cycles (even CPU cycles), OAM's writes
    /// on put cycles; the DMC's fetch needs a halt and a dummy cycle first, and takes the get
    /// cycle over from OAM DMA when both want it.
    fn run_dma(&mut self, addr: u16) {
        self.dma_halt = true;
        let mut oam = self.oam_dma.take().map(|page| (page as u16) << 8);
        let mut oam_left = if oam.is_some() { 256 } else { 0 };
        let mut oam_latch: Option<u8> = None;
        // The DMC's progress: 0 waiting for a halt, 1 halted, 2 past its dummy cycle.
        let mut dmc_stage = 0u8;
        let mut first = true;
        loop {
            // The cycles from here that only count.
            let plain = self.timing.cycles(self.slow_at.saturating_sub(self.clock + 1));
            self.changed();
            let dmc = self.apu.dmc_request();
            if dmc.is_none() && oam_left == 0 && oam_latch.is_none() {
                break;
            }
            let get = self.cycles & 1 == 0;
            if let (Some(from @ ..0x2000), true, None, None) = (oam, get && !first, dmc, oam_latch) {
                let bytes = (plain / 2).min(oam_left as u64);
                if bytes >= 8 && addr & 0xFFE0 != 0x4000 && self.copy_oam(from, bytes as usize) {
                    oam = Some(from + bytes as u16);
                    oam_left -= bytes as usize;
                    continue;
                }
            }
            if first {
                // The halt cycle.
                first = false;
                self.dummy_read(addr);
            } else if get {
                if let (Some(sample), 2) = (dmc, dmc_stage) {
                    self.start_cycle(self.timing.read_at);
                    let value = self.dma_read(sample, addr);
                    self.end_cycle(self.timing.read_at);
                    self.apu.dmc_fill(value, self.cycles);
                    self.changed();
                    dmc_stage = 0;
                    continue;
                } else if oam_left > 0 && oam_latch.is_none() {
                    let from = oam.unwrap();
                    self.start_cycle(self.timing.read_at);
                    let value = self.dma_read(from, addr);
                    self.end_cycle(self.timing.read_at);
                    oam_latch = Some(value);
                    oam = Some(from.wrapping_add(1));
                    oam_left -= 1;
                } else {
                    self.dummy_read(addr);
                }
            } else if let Some(value) = oam_latch.take() {
                self.start_cycle(self.timing.write_at);
                // The write to $2004 drives the outside bus.
                self.open_bus = value;
                self.status.until = 0;
                self.run_ppu();
                self.ppu.write_oam(value);
                self.end_cycle(self.timing.write_at);
            } else {
                self.dummy_read(addr);
            }
            if dmc.is_some() && dmc_stage < 2 {
                dmc_stage += 1;
            }
        }
    }

    /// A DMA unit's read of `from` while the halted CPU holds `cpu` on the address bus. The
    /// 2A03's own registers answer by the CPU's address, not the DMA's: none of them is on
    /// the outside bus, and while the CPU sits in $4000-$401F they all answer at once, every
    /// $20 bytes, alongside whatever the DMA reads outside.
    fn dma_read(&mut self, from: u16, cpu: u16) -> u8 {
        let outside = if from & 0xFFE0 == 0x4000 { self.open_bus } else { self.peek_read(from) };
        self.open_bus = outside;
        if cpu & 0xFFE0 != 0x4000 {
            return outside;
        }
        match 0x4000 | (from & 0x1F) {
            // The status stays inside the chip: the outside bus keeps its value, and the DMA
            // unit takes bit 5 from what it read outside.
            0x4015 => self.apu.read_status(self.cycles) | (outside & 0x20),
            // A pad drives its low bits over the outside value.
            port @ (0x4016 | 0x4017) => {
                let value = self.peek_read(port);
                self.open_bus = value;
                value
            }
            _ => outside,
        }
    }

    fn dummy_read(&mut self, addr: u16) {
        self.start_cycle(self.timing.read_at);
        let value = self.peek_read(addr);
        if addr != 0x4015 {
            self.open_bus = value;
        }
        self.end_cycle(self.timing.read_at);
    }

    /// The pads' latch follows the buttons while the strobe is high.
    pub(crate) fn update_strobe(&mut self) {
        if self.strobe {
            self.shifters = self.pads;
        }
    }
}

impl Bus for System {
    #[inline]
    fn read(&mut self, addr: u16) -> u8 {
        if self.oam_dma.is_none() && !self.apu.dma_wanted() {
            // The common case: RAM and plain ROM, with nothing waiting on the CPU's read.
            let value = if addr < 0x2000 {
                self.ram[(addr & 0x7FF) as usize]
            } else if addr >= 0x8000 && self.rom_plain {
                let banks = &self.cart.mapper.banks;
                self.cart.prg[banks.prg[((addr >> 13) & 3) as usize] + (addr & 0x1FFF) as usize]
            } else {
                return self.read_other(addr);
            };
            // The pads' latch is not looked at here: only $4016's reads and states see it, and
            // `Nes::set_buttons` keeps it up to date while the strobe holds it.
            self.start_cycle(self.timing.read_at);
            self.internal_bus = value;
            self.open_bus = value;
            self.end_cycle(self.timing.read_at);
            return value;
        }
        self.read_other(addr)
    }

    #[inline]
    fn read_opcode(&mut self, addr: u16) -> u8 {
        if self.apu.dma_wanted() {
            self.opcode = true;
        }
        self.read(addr)
    }

    #[inline]
    fn write(&mut self, addr: u16, value: u8) {
        if addr >= 0x4000 {
            self.changed();
        }
        self.start_cycle(self.timing.write_at);
        self.open_bus = value;
        self.internal_bus = value;
        self.poke(addr, value);
        self.end_cycle(self.timing.write_at);
    }

    #[inline]
    fn nmi(&self) -> bool {
        self.lines & 1 != 0
    }

    #[inline]
    fn irq(&self) -> bool {
        self.lines & 2 != 0
    }

    #[inline]
    fn lines(&self) -> u8 {
        self.lines
    }

    fn take_dma_halt(&mut self) -> bool {
        std::mem::take(&mut self.dma_halt)
    }
}

impl System {
    /// A read that is not a plain RAM or ROM one, or that a DMA is waiting on.
    #[inline(never)]
    fn read_other(&mut self, addr: u16) -> u8 {
        self.changed();
        self.read_slow(addr)
    }

    /// A read of a register with no DMA waiting, the bus still at its address's high byte.
    #[inline(always)]
    pub(crate) fn read_register(&mut self, addr: u16) -> u8 {
        self.open_bus = (addr >> 8) as u8;
        self.internal_bus = self.open_bus;
        self.changed();
        self.read_slow(addr)
    }

    #[inline(always)]
    fn read_slow(&mut self, addr: u16) -> u8 {
        // The 2A07 mends the 2A03's fault of a DMC DMA repeating the read it halts, which the
        // pads and the PPU notice: it halts only as an instruction starts.
        let halts = std::mem::take(&mut self.opcode) || !self.pal();
        if self.oam_dma.is_some() || (halts && self.apu.dmc_request().is_some()) {
            self.run_dma(addr);
        } else if self.apu.take_dmc_abort(self.cycles) && halts {
            // A DMC DMA cut short after its halt cycle.
            self.dma_halt = true;
            self.dummy_read(addr);
        }
        self.start_cycle(self.timing.read_at);
        let known = addr & 0xE007 == 0x2002 && self.status_holds();
        let mut value = self.peek_read(addr);
        if addr & 0xE007 == 0x2002 && !known {
            // PPUSTATUS latches vertical blank as M2 rises but the sprite flags as it falls,
            // some master clocks on: the PPU runs ahead to there for them.
            let frame = self.ppu.frame;
            self.clock += self.timing.status_late;
            self.advance_ppu();
            self.clock -= self.timing.status_late;
            let early = value;
            value = (value & !0x60) | self.ppu.sprite_flags();
            // Read again after vertical blank's flag, it says something else; and what the
            // PPU's bus keeps, and since what frame, is from before the late flags.
            self.status = Status {
                value,
                until: if value & 0x80 != 0 || value != early || self.ppu.frame != frame { 0 } else { self.ppu_due + PPU_OFFSET + self.ppu.status_horizon() * self.timing.ppu },
            };
        }
        self.internal_bus = value;
        // $4015 is read inside the 2A03: the outside data bus keeps what it had.
        if addr != 0x4015 {
            self.open_bus = value;
        }
        self.end_cycle(self.timing.read_at);
        value
    }
}

impl System {
    /// Whether a state's could be a running console's: the clocks go together, and nothing is past
    /// the end of its table.
    pub fn sane(&self) -> bool {
        self.ppu.sane()
            && self.apu.sane()
            && self.cycles < 1 << 56
            && self.clock == self.cycles * self.timing.cpu
            && (self.ppu.dots * self.timing.ppu).abs_diff(self.clock) < 1000
    }
}

impl System {
    /// What the reset button does beyond the CPU: the APU goes quiet and PPU writes wait.
    pub fn reset(&mut self) {
        self.apu.reset(self.cycles);
        self.changed();
    }

    pub fn set_sample_rate(&mut self, rate: f64) {
        self.apu.set_sample_rate(rate, self.cycles);
        self.changed();
    }

    /// The APU's countdowns and the pads' strobe brought up to now, as a frame ends.
    pub fn catch_up_apu(&mut self) {
        self.settle_strobe(self.cycles);
        self.apu.catch_up(self.cycles);
        self.apu.sum_wave();
        self.changed();
    }

    /// After a state's load.
    pub fn resync_apu(&mut self) {
        self.apu.resync(self.cycles);
        self.out_at = self.cycles + (self.cycles & 1);
        self.changed();
    }
}

snapshot!(System {
    ram: [u8; 0x800],
    ppu: Ppu,
    apu: Apu,
    clock: u64,
    cycles: u64,
    open_bus: u8,
    internal_bus: u8,
    shifters: [u8; 2],
    strobe: bool,
    out_reg: bool,
    out_pending: bool,
    pad_clock_due: [bool; 2],
    oam_dma: Option<u8>,
    apu_irq: bool,
    pad_read_cycle: [Option<u64>; 2],
} skip { cart, pads, out_at, rom_cheats, ram_cheats, timing, ppu_due, dma_halt, opcode, ppu_event, lockstep, ticking, board_irq, rom_plain, slow_at, status, writes, ctrl_kept, keep_before, lines });
