//! The 2A03's 6502: every bus cycle the chip makes, dummy reads and writes included, with no
//! decimal mode. Interrupts are polled as the chip does, by the lines' levels at the end of the
//! instruction's next-to-last cycle. From the NESdev wiki's "CPU", "CPU unofficial opcodes" and
//! "CPU interrupts" pages, and SingleStepTests' records of the bus.

use intact_state::snapshot;

pub const C: u8 = 0x01;
pub const Z: u8 = 0x02;
pub const I: u8 = 0x04;
pub const D: u8 = 0x08;
pub const B: u8 = 0x10;
pub const U: u8 = 0x20;
pub const V: u8 = 0x40;
pub const N: u8 = 0x80;

const NMI_VECTOR: u16 = 0xFFFA;
const RESET_VECTOR: u16 = 0xFFFC;
const IRQ_VECTOR: u16 = 0xFFFE;

/// What the CPU sees of the console: each read or write is one CPU cycle.
pub trait Bus {
    fn read(&mut self, addr: u16) -> u8;
    fn write(&mut self, addr: u16, value: u8);
    /// An instruction's first read, its opcode's.
    fn read_opcode(&mut self, addr: u16) -> u8 {
        self.read(addr)
    }
    /// Whether /NMI is pulled low.
    fn nmi(&self) -> bool;
    /// Whether /IRQ is pulled low.
    fn irq(&self) -> bool;
    /// Both: /NMI low in bit 0, /IRQ low in bit 1.
    fn lines(&self) -> u8 {
        self.nmi() as u8 | (self.irq() as u8) << 1
    }
    /// Whether a DMA held the CPU (RDY low) on the last read, clearing the mark.
    fn take_dma_halt(&mut self) -> bool {
        false
    }
}

#[derive(Clone, Copy, PartialEq, Eq)]
enum Mode {
    Imp,
    Acc,
    Imm,
    Zp,
    Zpx,
    Zpy,
    Abs,
    Abx,
    Aby,
    Izx,
    Izy,
}

#[derive(Clone, Copy, PartialEq, Eq)]
enum Op {
    // Reads.
    Lda,
    Ldx,
    Ldy,
    Lax,
    Adc,
    Sbc,
    And,
    Ora,
    Eor,
    Cmp,
    Cpx,
    Cpy,
    Bit,
    Nop,
    Anc,
    Alr,
    Arr,
    Axs,
    Ane,
    Lxa,
    Las,
    // Writes.
    Sta,
    Stx,
    Sty,
    Sax,
    Sha,
    Shx,
    Shy,
    Tas,
    // Read-modify-writes, or on the accumulator.
    Asl,
    Lsr,
    Rol,
    Ror,
    Inc,
    Dec,
    Slo,
    Rla,
    Sre,
    Rra,
    Dcp,
    Isb,
    // Implied.
    Clc,
    Sec,
    Cli,
    Sei,
    Clv,
    Cld,
    Sed,
    Tax,
    Tay,
    Txa,
    Tya,
    Tsx,
    Txs,
    Inx,
    Iny,
    Dex,
    Dey,
}

#[derive(Clone, Copy, PartialEq, Eq)]
enum Kind {
    Read,
    Write,
    Modify,
}

impl Op {
    fn kind(self) -> Kind {
        use Op::*;
        match self {
            Sta | Stx | Sty | Sax | Sha | Shx | Shy | Tas => Kind::Write,
            Asl | Lsr | Rol | Ror | Inc | Dec | Slo | Rla | Sre | Rra | Dcp | Isb => Kind::Modify,
            _ => Kind::Read,
        }
    }
}

// What the ANE and LXA opcodes OR into A before the AND: it varies from chip to chip.
// SingleStepTests take $EE for both; blargg's instruction tests, run on NES consoles, need
// $FF for LXA.
const MAGIC: u8 = 0xEE;
const LXA_MAGIC: u8 = 0xFF;

#[derive(Clone, Debug, Default, PartialEq, Eq)]
pub struct Cpu {
    pub a: u8,
    pub x: u8,
    pub y: u8,
    pub s: u8,
    pub p: u8,
    pub pc: u16,
    /// /NMI's level at the last cycle's end, to find its falling edge.
    nmi_line: bool,
    /// An NMI edge seen and not yet taken.
    nmi_seen: bool,
    /// `nmi_seen` at the end of the cycle before last.
    nmi_due: bool,
    /// /IRQ low with I clear at the last cycle's end.
    irq_seen: bool,
    /// `irq_seen` at the end of the cycle before last.
    irq_due: bool,
    /// Stopped by a JAM opcode until reset.
    pub jammed: bool,
    /// A reset asked for, taken at the next instruction's start.
    reset_due: bool,
}

snapshot!(Cpu {
    a: u8,
    x: u8,
    y: u8,
    s: u8,
    p: u8,
    pc: u16,
    nmi_line: bool,
    nmi_seen: bool,
    nmi_due: bool,
    irq_seen: bool,
    irq_due: bool,
    jammed: bool,
    reset_due: bool,
});

impl Cpu {
    /// As at power-on, before the reset sequence the console runs at once.
    pub fn new() -> Self {
        Self {
            s: 0x00,
            p: U | I,
            reset_due: true,
            ..Self::default()
        }
    }

    /// Pulls /RESET: the next step runs the reset sequence instead of an instruction.
    pub fn reset(&mut self) {
        self.reset_due = true;
    }

    /// Whether the interrupt lines, held as they are, bring nothing: no edge of /NMI's to
    /// take, and /IRQ high or masked.
    #[inline]
    pub(crate) fn settled(&self, irq_low: bool) -> bool {
        !(self.reset_due | self.jammed | self.nmi_seen | self.nmi_due | self.irq_seen | self.irq_due)
            && (!irq_low || self.p & I != 0)
    }

    #[inline(always)]
    fn end_cycle<Bu: Bus>(&mut self, bus: &Bu) {
        self.poll(bus.lines());
    }

    #[inline(always)]
    pub(crate) fn poll(&mut self, lines: u8) {
        let line = lines & 1 != 0;
        let nmi_seen = self.nmi_seen;
        let irq_seen = self.irq_seen;
        let nmi_now = nmi_seen || (line && !self.nmi_line);
        let irq_now = lines & 2 != 0 && self.p & I == 0;
        self.nmi_due = nmi_seen;
        self.nmi_seen = nmi_now;
        self.nmi_line = line;
        self.irq_due = irq_seen;
        self.irq_seen = irq_now;
    }

    #[inline(always)]
    fn read<Bu: Bus>(&mut self, bus: &mut Bu, addr: u16) -> u8 {
        let value = bus.read(addr);
        self.end_cycle(bus);
        value
    }

    #[inline(always)]
    fn write<Bu: Bus>(&mut self, bus: &mut Bu, addr: u16, value: u8) {
        bus.write(addr, value);
        self.end_cycle(bus);
    }

    #[inline(always)]
    fn fetch<Bu: Bus>(&mut self, bus: &mut Bu) -> u8 {
        let value = self.read(bus, self.pc);
        self.pc = self.pc.wrapping_add(1);
        value
    }

    fn fetch16<Bu: Bus>(&mut self, bus: &mut Bu) -> u16 {
        let lo = self.fetch(bus) as u16;
        let hi = self.fetch(bus) as u16;
        hi << 8 | lo
    }

    fn push<Bu: Bus>(&mut self, bus: &mut Bu, value: u8) {
        self.write(bus, 0x100 | self.s as u16, value);
        self.s = self.s.wrapping_sub(1);
    }

    fn pull<Bu: Bus>(&mut self, bus: &mut Bu) -> u8 {
        self.s = self.s.wrapping_add(1);
        self.read(bus, 0x100 | self.s as u16)
    }

    fn nz(&mut self, value: u8) {
        self.p = (self.p & !(N | Z)) | (value & N) | if value == 0 { Z } else { 0 };
    }

    fn set(&mut self, flag: u8, on: bool) {
        if on {
            self.p |= flag;
        } else {
            self.p &= !flag;
        }
    }

    /// Runs one instruction, then the interrupt it lets in, if any.
    pub fn step<Bu: Bus>(&mut self, bus: &mut Bu) {
        if self.reset_due {
            self.reset_due = false;
            self.jammed = false;
            self.interrupt(bus, Entry::Reset);
            return;
        }
        if self.jammed {
            // The bus goes on reading $FFFF while the chip spins in its jammed state.
            self.read(bus, 0xFFFF);
            return;
        }
        let op = bus.read_opcode(self.pc);
        self.end_cycle(bus);
        self.pc = self.pc.wrapping_add(1);
        self.execute(bus, op);
        if self.nmi_due || self.irq_due {
            self.interrupt(bus, Entry::Hardware);
        }
    }

    fn interrupt<Bu: Bus>(&mut self, bus: &mut Bu, entry: Entry) {
        match entry {
            Entry::Brk => {
                self.fetch(bus);
            }
            Entry::Hardware | Entry::Reset => {
                bus.read_opcode(self.pc);
                self.end_cycle(bus);
                self.read(bus, self.pc);
            }
        }
        let [lo, hi] = self.pc.to_le_bytes();
        let vector = if entry == Entry::Reset {
            // Reset goes through the pushes as reads, so nothing is written.
            for _ in 0..3 {
                self.read(bus, 0x100 | self.s as u16);
                self.s = self.s.wrapping_sub(1);
            }
            RESET_VECTOR
        } else {
            self.push(bus, hi);
            self.push(bus, lo);
            // An NMI seen by now takes the sequence over, a BRK's or an IRQ's.
            let vector = if self.nmi_seen {
                self.nmi_seen = false;
                NMI_VECTOR
            } else {
                IRQ_VECTOR
            };
            let pushed = self.p | U | if entry == Entry::Brk { B } else { 0 };
            self.push(bus, pushed);
            vector
        };
        self.p |= I;
        let lo = self.read(bus, vector) as u16;
        let hi = self.read(bus, vector + 1) as u16;
        self.pc = hi << 8 | lo;
        // The sequence's own last cycles do not let another interrupt in before an instruction.
        self.nmi_due = false;
        self.irq_due = false;
    }

    /// The operand's address, with the dummy reads its mode makes.
    fn address<Bu: Bus>(&mut self, bus: &mut Bu, mode: Mode, kind: Kind) -> u16 {
        match mode {
            Mode::Zp => self.fetch(bus) as u16,
            Mode::Zpx | Mode::Zpy => {
                let base = self.fetch(bus);
                self.read(bus, base as u16);
                let index = if mode == Mode::Zpx { self.x } else { self.y };
                base.wrapping_add(index) as u16
            }
            Mode::Abs => self.fetch16(bus),
            Mode::Abx | Mode::Aby => {
                let base = self.fetch16(bus);
                let index = if mode == Mode::Abx { self.x } else { self.y };
                self.indexed(bus, base, index, kind)
            }
            Mode::Izx => {
                let ptr = self.fetch(bus);
                self.read(bus, ptr as u16);
                let ptr = ptr.wrapping_add(self.x);
                let lo = self.read(bus, ptr as u16) as u16;
                let hi = self.read(bus, ptr.wrapping_add(1) as u16) as u16;
                hi << 8 | lo
            }
            Mode::Izy => {
                let ptr = self.fetch(bus);
                let lo = self.read(bus, ptr as u16) as u16;
                let hi = self.read(bus, ptr.wrapping_add(1) as u16) as u16;
                self.indexed(bus, hi << 8 | lo, self.y, kind)
            }
            Mode::Imm => {
                let addr = self.pc;
                self.pc = self.pc.wrapping_add(1);
                addr
            }
            Mode::Imp | Mode::Acc => unreachable!(),
        }
    }

    /// Adds the index to the low byte first: the read at that address is a dummy when the high
    /// byte then needs its carry, and always made before a write.
    fn indexed<Bu: Bus>(&mut self, bus: &mut Bu, base: u16, index: u8, kind: Kind) -> u16 {
        let addr = base.wrapping_add(index as u16);
        let early = (base & 0xFF00) | (addr & 0x00FF);
        if early != addr || kind != Kind::Read {
            self.read(bus, early);
        }
        addr
    }

    fn adc(&mut self, value: u8) {
        let sum = self.a as u16 + value as u16 + (self.p & C) as u16;
        let result = sum as u8;
        self.set(C, sum > 0xFF);
        self.set(V, (self.a ^ result) & (value ^ result) & 0x80 != 0);
        self.a = result;
        self.nz(result);
    }

    fn compare(&mut self, reg: u8, value: u8) {
        self.set(C, reg >= value);
        self.nz(reg.wrapping_sub(value));
    }

    fn asl(&mut self, v: u8) -> u8 {
        self.set(C, v & 0x80 != 0);
        let r = v << 1;
        self.nz(r);
        r
    }

    fn lsr(&mut self, v: u8) -> u8 {
        self.set(C, v & 1 != 0);
        let r = v >> 1;
        self.nz(r);
        r
    }

    fn rol(&mut self, v: u8) -> u8 {
        let r = v << 1 | (self.p & C);
        self.set(C, v & 0x80 != 0);
        self.nz(r);
        r
    }

    fn ror(&mut self, v: u8) -> u8 {
        let r = v >> 1 | (self.p & C) << 7;
        self.set(C, v & 1 != 0);
        self.nz(r);
        r
    }

    fn modify(&mut self, op: Op, v: u8) -> u8 {
        match op {
            Op::Asl => self.asl(v),
            Op::Lsr => self.lsr(v),
            Op::Rol => self.rol(v),
            Op::Ror => self.ror(v),
            Op::Inc => {
                let r = v.wrapping_add(1);
                self.nz(r);
                r
            }
            Op::Dec => {
                let r = v.wrapping_sub(1);
                self.nz(r);
                r
            }
            Op::Slo => {
                let r = self.asl(v);
                self.a |= r;
                self.nz(self.a);
                r
            }
            Op::Rla => {
                let r = self.rol(v);
                self.a &= r;
                self.nz(self.a);
                r
            }
            Op::Sre => {
                let r = self.lsr(v);
                self.a ^= r;
                self.nz(self.a);
                r
            }
            Op::Rra => {
                let r = self.ror(v);
                self.adc(r);
                r
            }
            Op::Dcp => {
                let r = v.wrapping_sub(1);
                self.compare(self.a, r);
                r
            }
            Op::Isb => {
                let r = v.wrapping_add(1);
                self.adc(!r);
                r
            }
            _ => unreachable!(),
        }
    }

    fn operate(&mut self, op: Op, v: u8) {
        match op {
            Op::Lda => {
                self.a = v;
                self.nz(v);
            }
            Op::Ldx => {
                self.x = v;
                self.nz(v);
            }
            Op::Ldy => {
                self.y = v;
                self.nz(v);
            }
            Op::Lax => {
                self.a = v;
                self.x = v;
                self.nz(v);
            }
            Op::Adc => self.adc(v),
            Op::Sbc => self.adc(!v),
            Op::And => {
                self.a &= v;
                self.nz(self.a);
            }
            Op::Ora => {
                self.a |= v;
                self.nz(self.a);
            }
            Op::Eor => {
                self.a ^= v;
                self.nz(self.a);
            }
            Op::Cmp => self.compare(self.a, v),
            Op::Cpx => self.compare(self.x, v),
            Op::Cpy => self.compare(self.y, v),
            Op::Bit => {
                self.set(Z, self.a & v == 0);
                self.p = (self.p & !(N | V)) | (v & (N | V));
            }
            Op::Nop => {}
            Op::Anc => {
                self.a &= v;
                self.nz(self.a);
                self.set(C, self.a & 0x80 != 0);
            }
            Op::Alr => {
                self.a &= v;
                self.a = self.lsr(self.a);
            }
            Op::Arr => {
                let r = (self.a & v) >> 1 | (self.p & C) << 7;
                self.a = r;
                self.nz(r);
                self.set(C, r & 0x40 != 0);
                self.set(V, ((r >> 6) ^ (r >> 5)) & 1 != 0);
            }
            Op::Axs => {
                let ax = self.a & self.x;
                self.set(C, ax >= v);
                self.x = ax.wrapping_sub(v);
                self.nz(self.x);
            }
            Op::Ane => {
                self.a = (self.a | MAGIC) & self.x & v;
                self.nz(self.a);
            }
            Op::Lxa => {
                self.a = (self.a | LXA_MAGIC) & v;
                self.x = self.a;
                self.nz(self.a);
            }
            Op::Las => {
                let r = v & self.s;
                self.a = r;
                self.x = r;
                self.s = r;
                self.nz(r);
            }
            _ => unreachable!(),
        }
    }

    fn implied(&mut self, op: Op) {
        match op {
            Op::Clc => self.p &= !C,
            Op::Sec => self.p |= C,
            Op::Cli => self.p &= !I,
            Op::Sei => self.p |= I,
            Op::Clv => self.p &= !V,
            Op::Cld => self.p &= !D,
            Op::Sed => self.p |= D,
            Op::Tax => {
                self.x = self.a;
                self.nz(self.x);
            }
            Op::Tay => {
                self.y = self.a;
                self.nz(self.y);
            }
            Op::Txa => {
                self.a = self.x;
                self.nz(self.a);
            }
            Op::Tya => {
                self.a = self.y;
                self.nz(self.a);
            }
            Op::Tsx => {
                self.x = self.s;
                self.nz(self.x);
            }
            Op::Txs => self.s = self.x,
            Op::Inx => {
                self.x = self.x.wrapping_add(1);
                self.nz(self.x);
            }
            Op::Iny => {
                self.y = self.y.wrapping_add(1);
                self.nz(self.y);
            }
            Op::Dex => {
                self.x = self.x.wrapping_sub(1);
                self.nz(self.x);
            }
            Op::Dey => {
                self.y = self.y.wrapping_sub(1);
                self.nz(self.y);
            }
            Op::Nop => {}
            _ => unreachable!(),
        }
    }

    /// SHA, SHX, SHY and TAS: the value is ANDed with the base's high byte plus one, and when
    /// the index carries into the high byte, that value becomes the high byte written to.
    fn unstable_store<Bu: Bus>(&mut self, bus: &mut Bu, op: Op, mode: Mode) {
        let (base, index) = match mode {
            Mode::Izy => {
                let ptr = self.fetch(bus);
                let lo = self.read(bus, ptr as u16) as u16;
                let hi = self.read(bus, ptr.wrapping_add(1) as u16) as u16;
                (hi << 8 | lo, self.y)
            }
            Mode::Abx => (self.fetch16(bus), self.x),
            _ => (self.fetch16(bus), self.y),
        };
        let addr = base.wrapping_add(index as u16);
        let early = (base & 0xFF00) | (addr & 0x00FF);
        bus.take_dma_halt();
        self.read(bus, early);
        // A DMA halting the CPU on that read drops the high byte out of the AND: the
        // instruction stores its register whole, at the address as indexed.
        if bus.take_dma_halt() {
            let reg = match op {
                Op::Sha => self.a & self.x,
                Op::Shx => self.x,
                Op::Shy => self.y,
                _ => {
                    self.s = self.a & self.x;
                    self.s
                }
            };
            self.write(bus, addr, reg);
            return;
        }
        let reg = match op {
            Op::Sha => self.a & self.x,
            Op::Shx => self.x,
            Op::Shy => self.y,
            _ => {
                self.s = self.a & self.x;
                self.s
            }
        };
        let value = reg & ((base >> 8) as u8).wrapping_add(1);
        let addr = if early != addr {
            (value as u16) << 8 | (addr & 0xFF)
        } else {
            addr
        };
        self.write(bus, addr, value);
    }

    fn branch<Bu: Bus>(&mut self, bus: &mut Bu, taken: bool) {
        let offset = self.fetch(bus) as i8;
        if !taken {
            return;
        }
        // A taken branch polls after its operand and, when it crosses a page, again before its
        // last cycle, never in its third: an IRQ first seen there waits for the next
        // instruction. A poll that found the IRQ keeps it even if the line lets go by the next.
        let irq_was = self.irq_due;
        self.read(bus, self.pc);
        let target = self.pc.wrapping_add(offset as u16);
        if target & 0xFF00 != self.pc & 0xFF00 {
            self.read(bus, (self.pc & 0xFF00) | (target & 0x00FF));
            self.irq_due |= irq_was;
        } else {
            self.irq_due = irq_was;
        }
        self.pc = target;
    }

    fn execute<Bu: Bus>(&mut self, bus: &mut Bu, op: u8) {
        use Mode::*;
        use Op::*;
        let (operation, mode) = match op {
            // Control flow and the stack.
            0x00 => return self.interrupt(bus, Entry::Brk),
            0x20 => {
                let lo = self.fetch(bus) as u16;
                self.read(bus, 0x100 | self.s as u16);
                let [pcl, pch] = self.pc.to_le_bytes();
                self.push(bus, pch);
                self.push(bus, pcl);
                let hi = self.read(bus, self.pc) as u16;
                self.pc = hi << 8 | lo;
                return;
            }
            0x40 => {
                self.read(bus, self.pc);
                self.read(bus, 0x100 | self.s as u16);
                let p = self.pull(bus);
                self.p = (p & !B) | U;
                let lo = self.pull(bus) as u16;
                let hi = self.pull(bus) as u16;
                self.pc = hi << 8 | lo;
                return;
            }
            0x60 => {
                self.read(bus, self.pc);
                self.read(bus, 0x100 | self.s as u16);
                let lo = self.pull(bus) as u16;
                let hi = self.pull(bus) as u16;
                self.pc = hi << 8 | lo;
                self.fetch(bus);
                return;
            }
            0x4C => {
                self.pc = self.fetch16(bus);
                return;
            }
            0x6C => {
                let ptr = self.fetch16(bus);
                let lo = self.read(bus, ptr) as u16;
                // The pointer's high byte does not carry.
                let hi = self.read(bus, (ptr & 0xFF00) | (ptr.wrapping_add(1) & 0xFF)) as u16;
                self.pc = hi << 8 | lo;
                return;
            }
            0x08 | 0x48 => {
                self.read(bus, self.pc);
                let value = if op == 0x08 { self.p | B | U } else { self.a };
                self.push(bus, value);
                return;
            }
            0x28 | 0x68 => {
                self.read(bus, self.pc);
                self.read(bus, 0x100 | self.s as u16);
                let value = self.pull(bus);
                if op == 0x28 {
                    self.p = (value & !B) | U;
                } else {
                    self.a = value;
                    self.nz(value);
                }
                return;
            }
            0x10 => return self.branch(bus, self.p & N == 0),
            0x30 => return self.branch(bus, self.p & N != 0),
            0x50 => return self.branch(bus, self.p & V == 0),
            0x70 => return self.branch(bus, self.p & V != 0),
            0x90 => return self.branch(bus, self.p & C == 0),
            0xB0 => return self.branch(bus, self.p & C != 0),
            0xD0 => return self.branch(bus, self.p & Z == 0),
            0xF0 => return self.branch(bus, self.p & Z != 0),
            0x02 | 0x12 | 0x22 | 0x32 | 0x42 | 0x52 | 0x62 | 0x72 | 0x92 | 0xB2 | 0xD2
            | 0xF2 => {
                // The chip's address lines settle on the vectors' top as it locks up.
                self.read(bus, self.pc);
                self.read(bus, 0xFFFF);
                self.read(bus, 0xFFFE);
                self.read(bus, 0xFFFE);
                self.jammed = true;
                return;
            }
            0x93 => return self.unstable_store(bus, Sha, Izy),
            0x9F => return self.unstable_store(bus, Sha, Aby),
            0x9E => return self.unstable_store(bus, Shx, Aby),
            0x9C => return self.unstable_store(bus, Shy, Abx),
            0x9B => return self.unstable_store(bus, Tas, Aby),

            // Implied.
            0x18 => (Clc, Imp),
            0x38 => (Sec, Imp),
            0x58 => (Cli, Imp),
            0x78 => (Sei, Imp),
            0xB8 => (Clv, Imp),
            0xD8 => (Cld, Imp),
            0xF8 => (Sed, Imp),
            0xAA => (Tax, Imp),
            0xA8 => (Tay, Imp),
            0x8A => (Txa, Imp),
            0x98 => (Tya, Imp),
            0xBA => (Tsx, Imp),
            0x9A => (Txs, Imp),
            0xE8 => (Inx, Imp),
            0xC8 => (Iny, Imp),
            0xCA => (Dex, Imp),
            0x88 => (Dey, Imp),
            0xEA | 0x1A | 0x3A | 0x5A | 0x7A | 0xDA | 0xFA => (Nop, Imp),

            // Accumulator.
            0x0A => (Asl, Acc),
            0x4A => (Lsr, Acc),
            0x2A => (Rol, Acc),
            0x6A => (Ror, Acc),

            // The other NOPs read their operand.
            0x80 | 0x82 | 0x89 | 0xC2 | 0xE2 => (Nop, Imm),
            0x04 | 0x44 | 0x64 => (Nop, Zp),
            0x14 | 0x34 | 0x54 | 0x74 | 0xD4 | 0xF4 => (Nop, Zpx),
            0x0C => (Nop, Abs),
            0x1C | 0x3C | 0x5C | 0x7C | 0xDC | 0xFC => (Nop, Abx),

            // Loads and stores of X and Y, compares and BIT.
            0xA2 => (Ldx, Imm),
            0xA6 => (Ldx, Zp),
            0xB6 => (Ldx, Zpy),
            0xAE => (Ldx, Abs),
            0xBE => (Ldx, Aby),
            0xA0 => (Ldy, Imm),
            0xA4 => (Ldy, Zp),
            0xB4 => (Ldy, Zpx),
            0xAC => (Ldy, Abs),
            0xBC => (Ldy, Abx),
            0x86 => (Stx, Zp),
            0x96 => (Stx, Zpy),
            0x8E => (Stx, Abs),
            0x84 => (Sty, Zp),
            0x94 => (Sty, Zpx),
            0x8C => (Sty, Abs),
            0xE0 => (Cpx, Imm),
            0xE4 => (Cpx, Zp),
            0xEC => (Cpx, Abs),
            0xC0 => (Cpy, Imm),
            0xC4 => (Cpy, Zp),
            0xCC => (Cpy, Abs),
            0x24 => (Bit, Zp),
            0x2C => (Bit, Abs),

            // Shifts, INC and DEC on memory.
            0x06 => (Asl, Zp),
            0x16 => (Asl, Zpx),
            0x0E => (Asl, Abs),
            0x1E => (Asl, Abx),
            0x46 => (Lsr, Zp),
            0x56 => (Lsr, Zpx),
            0x4E => (Lsr, Abs),
            0x5E => (Lsr, Abx),
            0x26 => (Rol, Zp),
            0x36 => (Rol, Zpx),
            0x2E => (Rol, Abs),
            0x3E => (Rol, Abx),
            0x66 => (Ror, Zp),
            0x76 => (Ror, Zpx),
            0x6E => (Ror, Abs),
            0x7E => (Ror, Abx),
            0xE6 => (Inc, Zp),
            0xF6 => (Inc, Zpx),
            0xEE => (Inc, Abs),
            0xFE => (Inc, Abx),
            0xC6 => (Dec, Zp),
            0xD6 => (Dec, Zpx),
            0xCE => (Dec, Abs),
            0xDE => (Dec, Abx),

            // Unofficial immediates.
            0x0B | 0x2B => (Anc, Imm),
            0x4B => (Alr, Imm),
            0x6B => (Arr, Imm),
            0xCB => (Axs, Imm),
            0xEB => (Sbc, Imm),
            0x8B => (Ane, Imm),
            0xAB => (Lxa, Imm),
            0xBB => (Las, Aby),

            // LAX and SAX index with Y where the others index with X.
            0xA7 => (Lax, Zp),
            0xB7 => (Lax, Zpy),
            0xAF => (Lax, Abs),
            0xBF => (Lax, Aby),
            0xA3 => (Lax, Izx),
            0xB3 => (Lax, Izy),
            0x87 => (Sax, Zp),
            0x97 => (Sax, Zpy),
            0x8F => (Sax, Abs),
            0x83 => (Sax, Izx),

            // The ALU group (low bits 01) and the unofficial read-modify-writes (11) decode
            // their mode from bits 2-4.
            _ => {
                let mode = match op >> 2 & 7 {
                    0 => Izx,
                    1 => Zp,
                    2 => Imm,
                    3 => Abs,
                    4 => Izy,
                    5 => Zpx,
                    6 => Aby,
                    _ => Abx,
                };
                let operation = match (op & 3, op >> 5) {
                    (1, 0) => Ora,
                    (1, 1) => And,
                    (1, 2) => Eor,
                    (1, 3) => Adc,
                    (1, 4) => Sta,
                    (1, 5) => Lda,
                    (1, 6) => Cmp,
                    (1, 7) => Sbc,
                    (3, 0) => Slo,
                    (3, 1) => Rla,
                    (3, 2) => Sre,
                    (3, 3) => Rra,
                    (3, 6) => Dcp,
                    (3, 7) => Isb,
                    _ => unreachable!("opcode {op:02X}"),
                };
                (operation, mode)
            }
        };
        match mode {
            Imp => {
                self.read(bus, self.pc);
                self.implied(operation);
            }
            Acc => {
                self.read(bus, self.pc);
                self.a = self.modify(operation, self.a);
            }
            _ => {
                let kind = operation.kind();
                let addr = self.address(bus, mode, kind);
                match kind {
                    Kind::Read => {
                        let v = self.read(bus, addr);
                        self.operate(operation, v);
                    }
                    Kind::Write => {
                        let v = match operation {
                            Sta => self.a,
                            Stx => self.x,
                            Sty => self.y,
                            _ => self.a & self.x,
                        };
                        self.write(bus, addr, v);
                    }
                    Kind::Modify => {
                        let v = self.read(bus, addr);
                        self.write(bus, addr, v);
                        let r = self.modify(operation, v);
                        self.write(bus, addr, r);
                    }
                }
            }
        }
    }
}

#[derive(Clone, Copy, PartialEq, Eq)]
enum Entry {
    Brk,
    Hardware,
    Reset,
}
