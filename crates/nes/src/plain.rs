//! The CPU's plain stretches: whole instructions run at once, on RAM and ROM alone, between
//! the cycles on which something outside the CPU happens. A register can be reached on an
//! instruction's last cycle, which then goes through the system as any other. The rest, and
//! what waits on a DMA or an interrupt, [`Cpu::step`] does cycle by cycle; what is run here
//! comes out as `step` would leave it.

use crate::cpu::{Bus, Cpu, B, C, I, N, U, V, Z};
use crate::system::System;

const WINDOW: usize = 0x2000;

/// The most cycles an instruction run here takes.
const LONGEST: u64 = 7;

/// The most cycles a return from an interrupt takes with the next one's entry.
const RETURN_AND_ENTRY: u64 = 6 + 7;

/// Whether the CPU's bus at `addr` is only memory: RAM, or `$8000` and up.
#[inline(always)]
fn plain(addr: u16) -> bool {
    addr.wrapping_sub(0x2000) >= 0x6000
}

/// N in `run`'s `nz`; the bits past 15 are never set.
const NEGATIVE: u32 = 0x8080_8080;

#[inline(always)]
fn split_nz(p: u8) -> u32 {
    ((p & N) as u32) << 8 | (!p & Z) as u32
}

/// Out of line, or the compiler asks it before every instruction.
#[inline(never)]
fn irq_low(sys: &System) -> bool {
    sys.irq_low()
}

/// The banks at $8000 up.
#[inline(always)]
fn banked<'a>(prg: &'a [u8], sys: &System) -> [&'a [u8; WINDOW]; 4] {
    let bank = |from: usize| prg.get(from..).and_then(|p| p.first_chunk()).unwrap_or(&[0; WINDOW]);
    sys.cart.mapper.banks.prg.map(bank)
}

/// Where $6000-$7FFF is 8 KiB of RAM and nothing else, that RAM's start; and whether writes
/// reach it.
#[inline(always)]
fn work_ram(sys: &System) -> (Option<usize>, bool) {
    let banks = &sys.cart.mapper.banks;
    let on = !sys.cart.mapper.low_port
        && banks.low_rom.is_none()
        && banks.ram_enabled
        && banks.ram + WINDOW <= sys.cart.ram.len();
    (on.then_some(banks.ram), banks.ram_writable && banks.ram_guard == 0)
}

/// An instruction's last cycle, a read of a register, after `ran` plain ones: the value, and
/// how many plain cycles follow. The bus last carried the address's high byte.
#[inline(never)]
fn read_register(cpu: &mut Cpu, sys: &mut System, addr: u16, ran: u64) -> (u8, u64) {
    sys.pass_plain(ran);
    let value = sys.read_register(addr);
    (value, after_register(cpu, sys))
}

/// The same for a write.
#[inline(never)]
fn write_register(cpu: &mut Cpu, sys: &mut System, addr: u16, value: u8, ran: u64) -> u64 {
    sys.pass_plain(ran);
    sys.write(addr, value);
    after_register(cpu, sys)
}

#[inline(always)]
fn after_register(cpu: &mut Cpu, sys: &System) -> u64 {
    cpu.poll(sys.lines());
    if cpu.settled(sys.irq_low()) && !sys.ppu.frame_done { sys.plain_cycles() } else { 0 }
}

/// Runs instructions while they stay plain, up to the last that surely ends before the next
/// cycle with more to it than the count. `prg` is the cartridge's.
#[allow(unused_assignments)] // The macros forget a loop more than once an instruction.
pub fn run(cpu: &mut Cpu, sys: &mut System, prg: &[u8]) {
    let mut left = sys.plain_cycles();
    if left < LONGEST || cpu.pc < 0x8000 || !cpu.settled(sys.irq_low()) {
        return;
    }
    // The plain cycles left when the system's clock was last brought up, and those left when
    // PPUSTATUS may next read as something else.
    let mut mark = left;
    let mut still = left.saturating_sub(sys.status_cycles());
    let mut looks_at_ppu = false;
    let mut rom = banked(prg, sys);
    let (mut wram, mut wram_writable) = work_ram(sys);
    let kept = crate::cart::battery_len(&sys.cart.header);

    let (mut a, mut x, mut y, mut s) = (cpu.a, cpu.x, cpu.y, cpu.s);
    let mut pc = cpu.pc;
    // N and Z as what they were last taken from: N is bit 7 or bit 15, and Z the low byte
    // being 0.
    let mut nz = split_nz(cpu.p);
    let mut c = cpu.p & C;
    let mut v = cpu.p & V;
    let mut rest = cpu.p & !(N | Z | C | V);
    let mut code = rom[(pc >> 13 & 3) as usize];
    // Where the last backward jump went, and what the registers were and the cycles left:
    // coming back there the same with nothing written, the loop goes on as it did. What
    // changes S or the flags I and D forgets the loop as well.
    let mut loop_pc = 0u16;
    let mut loop_regs = 0;
    let mut loop_left = 0u64;

    // A register was reached on the last of `$cycles`, and `$fresh` plain ones follow.
    macro_rules! reached {
        ($fresh:expr, $cycles:expr) => {{
            mark = $fresh;
            left = mark + $cycles;
            still = mark.saturating_sub(sys.status_cycles());
            loop_pc = 0;
        }};
    }
    // A read on the last of the instruction's `$cycles`.
    macro_rules! peek {
        ($addr:expr, $cycles:expr) => {{
            let addr: u16 = $addr;
            if addr < 0x2000 {
                sys.ram[(addr & 0x7FF) as usize]
            } else if addr >= 0x8000 {
                rom[(addr >> 13 & 3) as usize][addr as usize & (WINDOW - 1)]
            } else if let (true, Some(from)) = (addr >= 0x6000, wram) {
                sys.cart.ram[from + (addr as usize & (WINDOW - 1))]
            } else if addr & 0xE007 == 0x2002 && left - $cycles >= still {
                looks_at_ppu = true;
                sys.status.value
            } else if addr == 0x4015 && sys.apu.status_still() {
                sys.apu.status()
            } else if addr & !1 == 0x4016 {
                loop_pc = 0;
                sys.read_pad((addr & 1) as usize, mark - left + $cycles - 1)
            } else if addr < 0x4020 {
                cpu.p = rest;
                let (value, fresh) = read_register(cpu, sys, addr, mark - left + $cycles - 1);
                reached!(fresh, $cycles);
                value
            } else {
                break;
            }
        }};
    }
    // A read of memory only.
    macro_rules! memory {
        ($addr:expr) => {{
            let addr: u16 = $addr;
            if !plain(addr) {
                break;
            }
            peek!(addr, 1)
        }};
    }
    macro_rules! poke {
        ($addr:expr, $value:expr, $cycles:expr) => {{
            let addr: u16 = $addr;
            if addr < 0x2000 {
                sys.ram[(addr & 0x7FF) as usize] = $value;
                loop_pc = 0;
            } else if let (true, true, Some(from)) = ((0x6000..0x8000).contains(&addr), wram_writable, wram) {
                let at = from + (addr as usize & (WINDOW - 1));
                if sys.cart.ram[at] != $value {
                    sys.cart.ram[at] = $value;
                    sys.cart.ram_generation += (at < kept) as u64;
                }
                loop_pc = 0;
            } else if addr == 0x4016 {
                sys.write_pads_ahead($value, mark - left + $cycles - 1);
                loop_pc = 0;
            } else if addr < 0x4000 && sys.keep_write_ahead(addr, $value, mark - left + $cycles - 1) {
                still = mark;
                loop_pc = 0;
            } else {
                cpu.p = rest;
                let fresh = write_register(cpu, sys, addr, $value, mark - left + $cycles - 1);
                reached!(fresh, $cycles);
                if addr >= 0x4020 {
                    rom = banked(prg, sys);
                    code = rom[(pc >> 13 & 3) as usize];
                    (wram, wram_writable) = work_ram(sys);
                }
            }
        }};
    }
    macro_rules! took {
        ($bytes:expr, $cycles:expr) => {{
            pc = pc.wrapping_add($bytes);
            left -= $cycles;
        }};
    }
    // The stack is always RAM.
    macro_rules! push {
        ($value:expr) => {{
            sys.ram[0x100 | s as usize] = $value;
            s = s.wrapping_sub(1);
            loop_pc = 0;
        }};
    }
    macro_rules! pull {
        () => {{
            s = s.wrapping_add(1);
            loop_pc = 0;
            sys.ram[0x100 | s as usize]
        }};
    }
    // The address `$up` bytes up the stack.
    macro_rules! stacked {
        ($up:expr) => {{
            let low = sys.ram[0x100 | s.wrapping_add($up) as usize];
            (sys.ram[0x100 | s.wrapping_add($up + 1) as usize] as u16) << 8 | low as u16
        }};
    }
    macro_rules! flags {
        () => {
            rest | (nz | nz >> 8) as u8 & N | if nz & 0xFF == 0 { Z } else { 0 } | c | v
        };
    }
    macro_rules! set_flags {
        ($value:expr) => {{
            let p: u8 = ($value & !B) | U;
            nz = split_nz(p);
            c = p & C;
            v = p & V;
            rest = p & !(N | Z | C | V);
        }};
    }
    // A jump out of ROM is left to `step`, whole: what a fetch reads where nothing drives the
    // bus is what the instruction before it left there.
    macro_rules! jump {
        ($to:expr, $cycles:expr) => {{
            let to: u16 = $to;
            if to < 0x8000 {
                break;
            }
            pc = to;
            left -= $cycles;
            code = rom[(pc >> 13 & 3) as usize];
        }};
    }
    macro_rules! looped {
        () => {{
            let regs = (nz as u64) << 32 | u32::from_le_bytes([a, x, y, c | v]) as u64;
            if loop_pc == pc && loop_regs == regs {
                let turn = loop_left - left;
                let end = if looks_at_ppu { still } else { 0 };
                left -= left.saturating_sub(end) / turn * turn;
                loop_pc = 0;
            } else {
                looks_at_ppu = false;
                loop_pc = pc;
                loop_regs = regs;
                loop_left = left;
            }
        }};
    }
    macro_rules! branch {
        ($taken:expr, $offset:expr) => {{
            if $taken {
                let from = pc.wrapping_add(2);
                let to = from.wrapping_add($offset as i8 as u16);
                let crossed = (from ^ to) & 0xFF00 != 0;
                if to < 0x8000 {
                    break;
                }
                left -= 3 + crossed as u64;
                pc = to;
                code = rom[(pc >> 13 & 3) as usize];
                if to < from {
                    looped!();
                }
            } else {
                took!(2, 2);
            }
        }};
    }

    while left >= LONGEST {
        let at = pc as usize & (WINDOW - 1);
        // The next instruction starts in the same window, unless one jumps.
        if at >= WINDOW - 3 {
            break;
        }
        let (op, lo, hi) = (code[at], code[at + 1], code[at + 2]);
        let abs = (hi as u16) << 8 | lo as u16;

        // Each mode: the operand's address, the instruction's bytes and cycles.
        macro_rules! zp {
            ($do:ident, $cycles:expr) => {
                $do!(lo as u16, 2, $cycles)
            };
        }
        macro_rules! zpi {
            ($index:expr, $do:ident, $cycles:expr) => {
                $do!(lo.wrapping_add($index) as u16, 2, $cycles)
            };
        }
        macro_rules! abi {
            // Indexed: the page crossed costs a read a cycle; a write always takes it, after a
            // read at the address with the carry left out. Past that read a register's own
            // finds more on the bus than the address.
            (read $base:expr, $index:expr, $bytes:expr, $do:ident, $cycles:expr) => {{
                let addr = $base.wrapping_add($index as u16);
                let crossed = (addr ^ $base) & 0xFF00 != 0;
                if crossed && !(plain(($base & 0xFF00) | (addr & 0xFF)) && plain(addr)) {
                    break;
                }
                $do!(addr, $bytes, $cycles + crossed as u64)
            }};
            (write $base:expr, $index:expr, $bytes:expr, $do:ident, $cycles:expr) => {{
                let addr = $base.wrapping_add($index as u16);
                if !plain(($base & 0xFF00) | (addr & 0xFF)) {
                    break;
                }
                $do!(addr, $bytes, $cycles)
            }};
        }
        macro_rules! izx {
            () => {{
                let at = lo.wrapping_add(x);
                (sys.ram[at.wrapping_add(1) as usize] as u16) << 8 | sys.ram[at as usize] as u16
            }};
        }
        macro_rules! izy {
            () => {
                (sys.ram[lo.wrapping_add(1) as usize] as u16) << 8 | sys.ram[lo as usize] as u16
            };
        }

        macro_rules! nz {
            ($value:expr) => {{
                nz = $value as u32;
            }};
        }
        macro_rules! add {
            ($value:expr) => {{
                let value: u8 = $value;
                let sum = a as u16 + value as u16 + c as u16;
                let r = sum as u8;
                c = (sum >> 8) as u8;
                v = ((a ^ r) & (value ^ r) & 0x80) >> 1;
                a = r;
                nz!(r);
            }};
        }
        macro_rules! compare {
            ($reg:expr, $value:expr) => {{
                let value: u8 = $value;
                c = ($reg >= value) as u8;
                nz!($reg.wrapping_sub(value));
            }};
        }

        macro_rules! lda { ($ad:expr, $b:expr, $c:expr) => {{ a = peek!($ad, $c); nz!(a); took!($b, $c); }}; }
        macro_rules! ldx { ($ad:expr, $b:expr, $c:expr) => {{ x = peek!($ad, $c); nz!(x); took!($b, $c); }}; }
        macro_rules! ldy { ($ad:expr, $b:expr, $c:expr) => {{ y = peek!($ad, $c); nz!(y); took!($b, $c); }}; }
        macro_rules! adc { ($ad:expr, $b:expr, $c:expr) => {{ let m = peek!($ad, $c); add!(m); took!($b, $c); }}; }
        macro_rules! sbc { ($ad:expr, $b:expr, $c:expr) => {{ let m = peek!($ad, $c); add!(!m); took!($b, $c); }}; }
        macro_rules! and { ($ad:expr, $b:expr, $c:expr) => {{ a &= peek!($ad, $c); nz!(a); took!($b, $c); }}; }
        macro_rules! ora { ($ad:expr, $b:expr, $c:expr) => {{ a |= peek!($ad, $c); nz!(a); took!($b, $c); }}; }
        macro_rules! eor { ($ad:expr, $b:expr, $c:expr) => {{ a ^= peek!($ad, $c); nz!(a); took!($b, $c); }}; }
        macro_rules! cmp { ($ad:expr, $b:expr, $c:expr) => {{ let m = peek!($ad, $c); compare!(a, m); took!($b, $c); }}; }
        macro_rules! cpx { ($ad:expr, $b:expr, $c:expr) => {{ let m = peek!($ad, $c); compare!(x, m); took!($b, $c); }}; }
        macro_rules! cpy { ($ad:expr, $b:expr, $c:expr) => {{ let m = peek!($ad, $c); compare!(y, m); took!($b, $c); }}; }
        macro_rules! bit {
            ($ad:expr, $b:expr, $c:expr) => {{
                let m = peek!($ad, $c);
                v = m & V;
                nz = ((m & N) as u32) << 8 | (a & m) as u32;
                took!($b, $c);
            }};
        }
        macro_rules! sta { ($ad:expr, $b:expr, $c:expr) => {{ poke!($ad, a, $c); took!($b, $c); }}; }
        macro_rules! stx { ($ad:expr, $b:expr, $c:expr) => {{ poke!($ad, x, $c); took!($b, $c); }}; }
        macro_rules! sty { ($ad:expr, $b:expr, $c:expr) => {{ poke!($ad, y, $c); took!($b, $c); }}; }
        macro_rules! shift {
            (asl $m:expr) => {{ let m: u8 = $m; let r = m << 1; (r, m >> 7) }};
            (lsr $m:expr) => {{ let m: u8 = $m; (m >> 1, m & 1) }};
            (rol $m:expr) => {{ let m: u8 = $m; (m << 1 | c, m >> 7) }};
            (ror $m:expr) => {{ let m: u8 = $m; (m >> 1 | c << 7, m & 1) }};
            (inc $m:expr) => {{ let m: u8 = $m; (m.wrapping_add(1), c) }};
            (dec $m:expr) => {{ let m: u8 = $m; (m.wrapping_sub(1), c) }};
        }
        // The old value is written back before the new one, which RAM does not show.
        macro_rules! modify {
            ($op:ident, $ad:expr, $b:expr, $c:expr) => {{
                let ad: u16 = $ad;
                if ad >= 0x2000 {
                    break;
                }
                let (r, carry) = shift!($op memory!(ad));
                poke!(ad, r, $c);
                c = carry;
                nz!(r);
                took!($b, $c);
            }};
        }
        macro_rules! asl { ($ad:expr, $b:expr, $c:expr) => { modify!(asl, $ad, $b, $c) }; }
        macro_rules! lsr { ($ad:expr, $b:expr, $c:expr) => { modify!(lsr, $ad, $b, $c) }; }
        macro_rules! rol { ($ad:expr, $b:expr, $c:expr) => { modify!(rol, $ad, $b, $c) }; }
        macro_rules! ror { ($ad:expr, $b:expr, $c:expr) => { modify!(ror, $ad, $b, $c) }; }
        macro_rules! inc { ($ad:expr, $b:expr, $c:expr) => { modify!(inc, $ad, $b, $c) }; }
        macro_rules! dec { ($ad:expr, $b:expr, $c:expr) => { modify!(dec, $ad, $b, $c) }; }
        macro_rules! modify_a {
            ($op:ident) => {{
                let (r, carry) = shift!($op a);
                a = r;
                c = carry;
                nz!(r);
                took!(1, 2);
            }};
        }

        match op {
            0xA9 => { a = lo; nz!(a); took!(2, 2); }
            0xA5 => zp!(lda, 3),
            0xB5 => zpi!(x, lda, 4),
            0xAD => lda!(abs, 3, 4),
            0xBD => abi!(read abs, x, 3, lda, 4),
            0xB9 => abi!(read abs, y, 3, lda, 4),
            0xA1 => lda!(izx!(), 2, 6),
            0xB1 => { let base = izy!(); abi!(read base, y, 2, lda, 5) }
            0xA2 => { x = lo; nz!(x); took!(2, 2); }
            0xA6 => zp!(ldx, 3),
            0xB6 => zpi!(y, ldx, 4),
            0xAE => ldx!(abs, 3, 4),
            0xBE => abi!(read abs, y, 3, ldx, 4),
            0xA0 => { y = lo; nz!(y); took!(2, 2); }
            0xA4 => zp!(ldy, 3),
            0xB4 => zpi!(x, ldy, 4),
            0xAC => ldy!(abs, 3, 4),
            0xBC => abi!(read abs, x, 3, ldy, 4),

            0x85 => zp!(sta, 3),
            0x95 => zpi!(x, sta, 4),
            0x8D => sta!(abs, 3, 4),
            0x9D => abi!(write abs, x, 3, sta, 5),
            0x99 => abi!(write abs, y, 3, sta, 5),
            0x81 => sta!(izx!(), 2, 6),
            0x91 => { let base = izy!(); abi!(write base, y, 2, sta, 6) }
            0x86 => zp!(stx, 3),
            0x96 => zpi!(y, stx, 4),
            0x8E => stx!(abs, 3, 4),
            0x84 => zp!(sty, 3),
            0x94 => zpi!(x, sty, 4),
            0x8C => sty!(abs, 3, 4),

            0x69 => { add!(lo); took!(2, 2); }
            0x65 => zp!(adc, 3),
            0x75 => zpi!(x, adc, 4),
            0x6D => adc!(abs, 3, 4),
            0x7D => abi!(read abs, x, 3, adc, 4),
            0x79 => abi!(read abs, y, 3, adc, 4),
            0x61 => adc!(izx!(), 2, 6),
            0x71 => { let base = izy!(); abi!(read base, y, 2, adc, 5) }
            0xE9 => { add!(!lo); took!(2, 2); }
            0xE5 => zp!(sbc, 3),
            0xF5 => zpi!(x, sbc, 4),
            0xED => sbc!(abs, 3, 4),
            0xFD => abi!(read abs, x, 3, sbc, 4),
            0xF9 => abi!(read abs, y, 3, sbc, 4),
            0xE1 => sbc!(izx!(), 2, 6),
            0xF1 => { let base = izy!(); abi!(read base, y, 2, sbc, 5) }
            0x29 => { a &= lo; nz!(a); took!(2, 2); }
            0x25 => zp!(and, 3),
            0x35 => zpi!(x, and, 4),
            0x2D => and!(abs, 3, 4),
            0x3D => abi!(read abs, x, 3, and, 4),
            0x39 => abi!(read abs, y, 3, and, 4),
            0x21 => and!(izx!(), 2, 6),
            0x31 => { let base = izy!(); abi!(read base, y, 2, and, 5) }
            0x09 => { a |= lo; nz!(a); took!(2, 2); }
            0x05 => zp!(ora, 3),
            0x15 => zpi!(x, ora, 4),
            0x0D => ora!(abs, 3, 4),
            0x1D => abi!(read abs, x, 3, ora, 4),
            0x19 => abi!(read abs, y, 3, ora, 4),
            0x01 => ora!(izx!(), 2, 6),
            0x11 => { let base = izy!(); abi!(read base, y, 2, ora, 5) }
            0x49 => { a ^= lo; nz!(a); took!(2, 2); }
            0x45 => zp!(eor, 3),
            0x55 => zpi!(x, eor, 4),
            0x4D => eor!(abs, 3, 4),
            0x5D => abi!(read abs, x, 3, eor, 4),
            0x59 => abi!(read abs, y, 3, eor, 4),
            0x41 => eor!(izx!(), 2, 6),
            0x51 => { let base = izy!(); abi!(read base, y, 2, eor, 5) }
            0xC9 => { compare!(a, lo); took!(2, 2); }
            0xC5 => zp!(cmp, 3),
            0xD5 => zpi!(x, cmp, 4),
            0xCD => cmp!(abs, 3, 4),
            0xDD => abi!(read abs, x, 3, cmp, 4),
            0xD9 => abi!(read abs, y, 3, cmp, 4),
            0xC1 => cmp!(izx!(), 2, 6),
            0xD1 => { let base = izy!(); abi!(read base, y, 2, cmp, 5) }
            0xE0 => { compare!(x, lo); took!(2, 2); }
            0xE4 => zp!(cpx, 3),
            0xEC => cpx!(abs, 3, 4),
            0xC0 => { compare!(y, lo); took!(2, 2); }
            0xC4 => zp!(cpy, 3),
            0xCC => cpy!(abs, 3, 4),
            0x24 => zp!(bit, 3),
            0x2C => bit!(abs, 3, 4),

            0x0A => modify_a!(asl),
            0x06 => zp!(asl, 5),
            0x16 => zpi!(x, asl, 6),
            0x0E => asl!(abs, 3, 6),
            0x1E => abi!(write abs, x, 3, asl, 7),
            0x4A => modify_a!(lsr),
            0x46 => zp!(lsr, 5),
            0x56 => zpi!(x, lsr, 6),
            0x4E => lsr!(abs, 3, 6),
            0x5E => abi!(write abs, x, 3, lsr, 7),
            0x2A => modify_a!(rol),
            0x26 => zp!(rol, 5),
            0x36 => zpi!(x, rol, 6),
            0x2E => rol!(abs, 3, 6),
            0x3E => abi!(write abs, x, 3, rol, 7),
            0x6A => modify_a!(ror),
            0x66 => zp!(ror, 5),
            0x76 => zpi!(x, ror, 6),
            0x6E => ror!(abs, 3, 6),
            0x7E => abi!(write abs, x, 3, ror, 7),
            0xE6 => zp!(inc, 5),
            0xF6 => zpi!(x, inc, 6),
            0xEE => inc!(abs, 3, 6),
            0xFE => abi!(write abs, x, 3, inc, 7),
            0xC6 => zp!(dec, 5),
            0xD6 => zpi!(x, dec, 6),
            0xCE => dec!(abs, 3, 6),
            0xDE => abi!(write abs, x, 3, dec, 7),

            0xE8 => { x = x.wrapping_add(1); nz!(x); took!(1, 2); }
            0xC8 => { y = y.wrapping_add(1); nz!(y); took!(1, 2); }
            0xCA => { x = x.wrapping_sub(1); nz!(x); took!(1, 2); }
            0x88 => { y = y.wrapping_sub(1); nz!(y); took!(1, 2); }
            0xAA => { x = a; nz!(x); took!(1, 2); }
            0xA8 => { y = a; nz!(y); took!(1, 2); }
            0x8A => { a = x; nz!(a); took!(1, 2); }
            0x98 => { a = y; nz!(a); took!(1, 2); }
            0xBA => { x = s; nz!(x); took!(1, 2); }
            0x9A => { s = x; loop_pc = 0; took!(1, 2); }
            0x18 => { c = 0; took!(1, 2); }
            0x38 => { c = 1; took!(1, 2); }
            0xB8 => { v = 0; took!(1, 2); }
            0xD8 => { rest &= !crate::cpu::D; loop_pc = 0; took!(1, 2); }
            0xF8 => { rest |= crate::cpu::D; loop_pc = 0; took!(1, 2); }
            0x78 => { rest |= I; loop_pc = 0; took!(1, 2); }
            // With /IRQ low, clearing I lets the interrupt in.
            0x58 => {
                if irq_low(sys) {
                    break;
                }
                rest &= !I; loop_pc = 0; took!(1, 2); }
            0xEA => {
                // Delays come in rows of them.
                let more = code[at + 1..WINDOW - 1].iter().take_while(|&&op| op == 0xEA).count() as u64;
                let more = more.min((left - LONGEST) / 2);
                took!(1 + more as u16, 2 * (1 + more));
            }

            0x10 => branch!(nz & NEGATIVE == 0, lo),
            0x30 => branch!(nz & NEGATIVE != 0, lo),
            0x50 => branch!(v == 0, lo),
            0x70 => branch!(v != 0, lo),
            0x90 => branch!(c == 0, lo),
            0xB0 => branch!(c != 0, lo),
            0xD0 => {
                // A loop that only counts X or Y to 0, all but its last turn at once.
                if lo == 0xFD && at > 0 && nz & 0xFF != 0 && (pc.wrapping_sub(1) ^ (pc + 2)) & 0xFF00 == 0 {
                    let turns = (left - LONGEST) / 5;
                    let (reg, up) = match code[at - 1] {
                        0xCA => (Some(&mut x), false),
                        0x88 => (Some(&mut y), false),
                        0xE8 => (Some(&mut x), true),
                        0xC8 => (Some(&mut y), true),
                        _ => (None, false),
                    };
                    if let Some(reg) = reg {
                        // The branch may be taken on another's Z, with the register 0: 256 to go.
                        let last = if up { 0xFF - *reg } else { reg.wrapping_sub(1) };
                        let turns = turns.min(last as u64) as u8;
                        if turns > 0 {
                            *reg = if up { *reg + turns } else { reg.wrapping_sub(turns) };
                            nz = *reg as u32;
                            left -= 5 * turns as u64;
                        }
                    }
                }
                branch!(nz & 0xFF != 0, lo)
            }
            0xF0 => branch!(nz & 0xFF == 0, lo),

            0x4C => {
                let from = pc;
                jump!(abs, 3);
                if pc <= from {
                    looped!();
                }
            }
            0x6C => {
                // The pointer's high byte does not carry.
                let low = memory!(abs);
                let high = memory!((abs & 0xFF00) | (abs.wrapping_add(1) & 0xFF));
                jump!((high as u16) << 8 | low as u16, 5);
            }
            0x20 => {
                let back = pc.wrapping_add(2);
                jump!(abs, 6);
                push!((back >> 8) as u8);
                push!(back as u8);
            }
            0x60 => {
                jump!(stacked!(1).wrapping_add(1), 6);
                s = s.wrapping_add(2);
                loop_pc = 0;
            }
            0x40 => {
                let to = stacked!(2);
                let p = sys.ram[0x100 | s.wrapping_add(1) as usize];
                if !irq_low(sys) || p & I != 0 {
                    jump!(to, 6);
                } else {
                    // The IRQ held low comes in at once: what the return took off the stack
                    // goes back on.
                    let entry = u16::from_le_bytes([rom[3][WINDOW - 2], rom[3][WINDOW - 1]]);
                    if to < 0x8000 || left < RETURN_AND_ENTRY {
                        break;
                    }
                    jump!(entry, RETURN_AND_ENTRY);
                    let p = p & !B | U;
                    sys.ram[0x100 | s.wrapping_add(1) as usize] = p;
                    set_flags!(p | I);
                    loop_pc = 0;
                    continue;
                }
                set_flags!(p);
                s = s.wrapping_add(3);
                loop_pc = 0;
            }
            0x48 => { push!(a); took!(1, 3); }
            0x08 => { push!(flags!() | B | U); took!(1, 3); }
            0x68 => { a = pull!(); nz!(a); took!(1, 4); }
            0x28 => {
                if irq_low(sys) {
                    break;
                }
                let p = pull!(); set_flags!(p); took!(1, 4); }
            _ => break,
        }
    }

    cpu.p = flags!();
    (cpu.a, cpu.x, cpu.y, cpu.s, cpu.pc) = (a, x, y, s, pc);
    sys.pass_plain(mark - left);
}

#[cfg(test)]
mod tests {
    use crate::Nes;

    /// Xorshift, for programs that are the same every time.
    struct Random(u32);

    impl Random {
        fn below(&mut self, n: usize) -> usize {
            self.0 ^= self.0 << 13;
            self.0 ^= self.0 >> 17;
            self.0 ^= self.0 << 5;
            self.0 as usize % n
        }

        fn of<T: Copy>(&mut self, from: &[T]) -> T {
            from[self.below(from.len())]
        }

        fn byte(&mut self) -> u8 {
            self.below(256) as u8
        }
    }

    /// An NROM cartridge whose program is random instructions from $8000 to $FE00, over and
    /// over: RAM, ROM and registers, loops, calls, and every page and window crossed.
    fn cartridge(seed: u32) -> Vec<u8> {
        const IMPLIED: [u8; 20] = [
            0xE8, 0xC8, 0xCA, 0x88, 0xAA, 0xA8, 0x8A, 0x98, 0x18, 0x38, 0xB8, 0xD8, 0xF8, 0xEA, 0x0A, 0x4A,
            0x2A, 0x6A, 0xBA, 0x78,
        ];
        const IMMEDIATE: [u8; 11] =
            [0xA9, 0xA2, 0xA0, 0x69, 0xE9, 0x29, 0x09, 0x49, 0xC9, 0xE0, 0xC0];
        const ZERO_PAGE: [u8; 24] = [
            0xA5, 0xB5, 0xB6, 0xB4, 0x85, 0x95, 0x86, 0x94, 0x65, 0xF5, 0x35, 0x05, 0x55, 0xC5, 0xE4, 0xC4,
            0x24, 0x06, 0x56, 0x26, 0x76, 0xE6, 0xD6, 0x07,
        ];
        const READS: [u8; 18] = [
            0xAD, 0xBD, 0xB9, 0xAE, 0xBE, 0xAC, 0xBC, 0x6D, 0x7D, 0xF9, 0x2D, 0x1D, 0x59, 0xCD, 0xDD, 0xEC,
            0xCC, 0x2C,
        ];
        const WRITES: [u8; 11] =
            [0x8D, 0x9D, 0x99, 0x8E, 0x8C, 0x0E, 0x5E, 0x2E, 0x7E, 0xEE, 0xDE];
        let r = &mut Random(seed);
        let mut code = vec![0xA2, 0xFF, 0x9A, 0xA9, 0x1E, 0x8D, 0x01, 0x20, 0xA9, 0x90, 0x8D, 0x00, 0x20];
        code.extend([0xA9, 0x0F, 0x8D, 0x15, 0x40]);
        // Every channel sounds.
        for (register, value) in [
            (0x00, 0xBF), (0x02, 0x40), (0x03, 0x08), (0x04, 0x7C), (0x06, 0x91), (0x07, 0x08),
            (0x08, 0xFF), (0x0A, 0x55), (0x0B, 0x08), (0x0C, 0x3A), (0x0E, 0x03), (0x0F, 0x08),
        ] {
            code.extend([0xA9, value, 0x8D, register, 0x40]);
        }
        while code.len() < 0x7E00 {
            let ram = 0x200 + r.below(0x600);
            let ram = if r.below(8) == 0 { ram | 0xF0 } else { ram };
            let [low, high] = (ram as u16).to_le_bytes();
            match r.below(32) {
                0..7 => code.push(r.of(&IMPLIED)),
                7..12 => code.extend([r.of(&IMMEDIATE), r.byte()]),
                12..18 => code.extend([r.of(&ZERO_PAGE), r.byte()]),
                18..21 => code.extend([r.of(&READS), low, high]),
                21 => code.extend([r.of(&READS), r.byte(), 0x80 + r.below(0x7E) as u8]),
                22..25 => code.extend([r.of(&WRITES), low, high]),
                25 => {
                    let register = r.of(&[0x2002u16, 0x2002, 0x2007, 0x4015, 0x4016]);
                    let [low, high] = register.to_le_bytes();
                    code.extend([r.of(&[0xAD, 0xAE, 0x2C]), low, high]);
                }
                26 => {
                    let register = r.of(&[
                        0x2003u16, 0x2005, 0x2005, 0x2006, 0x2006, 0x2007, 0x4002, 0x4006, 0x400A, 0x400E,
                        0x4011, 0x4014, 0x4016,
                    ]);
                    let [low, high] = register.to_le_bytes();
                    let value = if register == 0x4014 { 3 } else { r.byte() };
                    code.extend([0xA9, value, 0x8D, low, high]);
                }
                27 => {
                    let over = 1 + r.below(5);
                    code.extend([r.of(&[0x10, 0x30, 0x50, 0x70, 0x90, 0xB0, 0xD0, 0xF0]), over as u8]);
                    code.extend((0..over).map(|_| r.of(&IMPLIED)));
                }
                28 => {
                    // Counts a register to 0, sometimes from the branch on, by another's Z.
                    let (load, count) =
                        r.of(&[(0xA2, 0xCA), (0xA0, 0x88), (0xA2, 0xE8), (0xA0, 0xC8)]);
                    code.extend([load, r.byte()]);
                    if r.below(3) == 0 {
                        code.extend([0xA9, 1, 0xD0, 1]);
                    }
                    code.extend([count, 0xD0, 0xFD]);
                }
                29 => code.extend((0..2 + r.below(20)).map(|_| 0xEA)),
                30 => code.extend([0x48, 0x08, 0x28, 0x68]),
                _ => {
                    // A call of the RTS after a jump over it.
                    let [low, high] = (0x8006 + code.len() as u16).to_le_bytes();
                    let [next, next_high] = (0x8007 + code.len() as u16).to_le_bytes();
                    code.extend([0x20, low, high, 0x4C, next, next_high, 0x60]);
                }
            }
        }
        code.extend([0x4C, 0x00, 0x80]);
        code.resize(0x7F00, 0);
        // The NMI's.
        code.extend([0x48, 0xE6, 0x10, 0x68, 0x40]);
        code.resize(0x7FFA, 0);
        code.extend([0x00, 0xFF, 0x00, 0x80, 0x00, 0xFF]);
        let mut rom = b"NES\x1A\x02\x01\x00\x00\0\0\0\0\0\0\0\0".to_vec();
        rom.extend(code);
        rom.extend((0..0x2000).map(|_| r.byte()));
        rom
    }

    #[test]
    fn plain_runs_come_out_as_steps() {
        // Of 48 kHz: 44.1 kHz, 96 kHz and others an output may have, each drifting as a
        // host has it follow the output.
        const RATES: [f64; 8] = [1.0, 44.1 / 48.0, 2.0, 1.0, 4.0, 88.2 / 48.0, 0.5, 1.0 / 6.0];
        for seed in 1..=48 {
            let rate = RATES[seed as usize % RATES.len()];
            let rom = cartridge(seed);
            let [mut run, mut stepped] =
                [0; 2].map(|_| Nes::new(rom.clone(), None, 48_000).unwrap());
            for frame in 0..30 {
                for nes in [&mut run, &mut stepped] {
                    nes.set_resample_ratio(rate * (1.0 + (frame % 9) as f64 * 0.001 - 0.004));
                }
                run.run_frame();
                stepped.sys.ppu.frame_done = false;
                while !stepped.sys.ppu.frame_done {
                    stepped.cpu.step(&mut stepped.sys);
                }
                stepped.end_frame();
                let seen = |nes: &mut Nes| {
                    let (mut state, mut sound) = (Vec::new(), Vec::new());
                    nes.save_snapshot(&mut state);
                    nes.drain_audio(&mut sound);
                    (state, sound.iter().map(|s| s.to_bits()).collect::<Vec<_>>(), nes.frame().to_vec())
                };
                assert!(seen(&mut run) == seen(&mut stepped), "seed {seed}, frame {frame}");
            }
        }
    }
}
