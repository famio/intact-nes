//! The expansion boards keep their state across a save and load, and sound once set going.

use crate::cart::Cart;
use crate::Nes;

/// A 128 KiB PRG, 128 KiB CHR ROM for `mapper` whose code loops at the reset vector.
fn rom(mapper: u16, submapper: u8) -> Vec<u8> {
    let mut rom = vec![0u8; 16 + 0x20000 + 0x20000];
    rom[..4].copy_from_slice(b"NES\x1A");
    rom[4] = 8;
    rom[5] = 16;
    rom[6] = ((mapper & 0x0F) << 4) as u8;
    rom[7] = (mapper & 0xF0) as u8 | 0x08;
    rom[8] = (submapper << 4) | (mapper >> 8) as u8;
    let prg = &mut rom[16..16 + 0x20000];
    let last = 0x20000 - 0x2000;
    // JMP $E000 at $E000, every vector pointing there.
    prg[last..last + 3].copy_from_slice(&[0x4C, 0x00, 0xE0]);
    for v in [0x1FFA, 0x1FFC, 0x1FFE] {
        prg[last + v] = 0x00;
        prg[last + v + 1] = 0xE0;
    }
    rom
}

/// Register writes that set each board's sound going, and its banks off their defaults.
fn setup(mapper: u16) -> Vec<(u16, u8)> {
    match mapper {
        5 => vec![(0x5015, 3), (0x5000, 0xBF), (0x5002, 0x80), (0x5003, 0x08), (0x5011, 0x40), (0x5100, 3), (0x5114, 0x81), (0x5104, 2), (0x5C10, 0x55)],
        19 => vec![(0xF800, 0xFF), (0x4800, 0x0F), (0xF800, 0xF8), (0x4800, 0x80), (0x4800, 0x00), (0x4800, 0x10), (0x4800, 0x00), (0x4800, 0xF0), (0x4800, 0), (0x4800, 0), (0x4800, 0x0F), (0x8000, 3), (0xC000, 0xE0)],
        24 | 26 => vec![(0x9000, 0x7F), (0x9001, 100), (0x9002, 0x80), (0xB000, 20), (0xB001, 50), (0xB002, 0x80), (0xD000, 5), (0xB003, 0x24)],
        69 => vec![(0xC000, 0), (0xE000, 100), (0xC000, 7), (0xE000, 0x3E), (0xC000, 8), (0xE000, 15), (0x8000, 9), (0xA000, 2)],
        85 => vec![(0x9010, 0x30), (0x9030, 0x30), (0x9010, 0x10), (0x9030, 0x80), (0x9010, 0x20), (0x9030, 0x18), (0x8000, 2), (0xE000, 0x81)],
        _ => vec![],
    }
}

#[test]
fn each_expansion_board_sounds_and_resumes_from_a_state_exactly() {
    for (mapper, sub) in [(5, 0), (19, 0), (24, 0), (26, 0), (69, 0), (85, 0)] {
        let mut nes = Nes::new(rom(mapper, sub), None, 48_000).unwrap();
        nes.set_resample_ratio(1.0);
        for (addr, value) in setup(mapper) {
            nes.sys.cart.cpu_write(addr, value, 0);
        }
        for _ in 0..20 {
            nes.run_frame();
        }
        let mut heard = Vec::new();
        nes.drain_audio(&mut heard);
        let loudest = heard.iter().fold(0f32, |m, s| m.max(s.abs()));
        assert!(loudest > 0.01, "mapper {mapper} is heard: {loudest}");
        let mut state = Vec::new();
        nes.save_state(&mut state);
        let mut copy = Nes::new(rom(mapper, sub), None, 48_000).unwrap();
        copy.set_resample_ratio(1.0);
        copy.load_state(&state).unwrap();
        for _ in 0..10 {
            nes.run_frame();
            copy.run_frame();
            assert!(nes.frame() == copy.frame(), "mapper {mapper}: the picture follows");
        }
        let (mut a, mut b) = (Vec::new(), Vec::new());
        nes.drain_audio(&mut a);
        copy.drain_audio(&mut b);
        assert!(a == b, "mapper {mapper}: the sound follows");
    }
}

/// A cartridge whose every 8 KiB of PRG and 1 KiB of CHR begins with its number, the rest of
/// the ROM ones, so that a bus conflict off the banks' first bytes changes nothing.
fn numbered(mapper: u16, submapper: u8, prg_kib: usize, chr_kib: usize) -> Cart {
    let mut rom = vec![0xFF; 16 + (prg_kib + chr_kib) * 1024];
    rom[..16].fill(0);
    rom[..4].copy_from_slice(b"NES\x1A");
    rom[4] = (prg_kib / 16) as u8;
    rom[5] = (chr_kib / 8) as u8;
    rom[6] = ((mapper & 15) << 4) as u8;
    rom[7] = (mapper & 0xF0) as u8 | 8;
    rom[8] = submapper << 4 | (mapper >> 8) as u8;
    rom[10] = 7;
    rom[11] = if chr_kib == 0 { 9 } else { 0 };
    for bank in 0..prg_kib / 8 {
        rom[16 + bank * 0x2000] = bank as u8;
    }
    for bank in 0..chr_kib {
        let at = 16 + prg_kib * 1024 + bank * 0x400;
        rom[at..at + 2].copy_from_slice(&(bank as u16).to_le_bytes());
    }
    Cart::new(&rom).unwrap()
}

fn prg(cart: &mut Cart) -> [u8; 4] {
    [0x8000, 0xA000, 0xC000, 0xE000].map(|addr| cart.cpu_read(addr).unwrap())
}

fn chr(cart: &mut Cart) -> [u16; 8] {
    std::array::from_fn(|i| {
        let addr = i as u16 * 0x400;
        u16::from_le_bytes([cart.ppu_read(addr, 0), cart.ppu_read(addr + 1, 0)])
    })
}

/// Which of the console's pages each nametable is.
fn nametables(cart: &mut Cart) -> [u8; 4] {
    cart.ciram[0] = 0;
    cart.ciram[0x400] = 1;
    [0x2000, 0x2400, 0x2800, 0x2C00].map(|addr| cart.ppu_read(addr, 0))
}

const H: [u8; 4] = [0, 0, 1, 1];
const V: [u8; 4] = [0, 1, 0, 1];
const A: [u8; 4] = [0; 4];
const B: [u8; 4] = [1; 4];

/// The 1 KiB banks from each of `starts`, in equal runs.
fn runs<const N: usize>(starts: [u16; N]) -> [u16; 8] {
    std::array::from_fn(|i| starts[i * N / 8] + (i % (8 / N)) as u16)
}

#[test]
fn each_board_of_registers_banks_as_its_registers_say() {
    type Row = (u16, u8, usize, usize, &'static [(u16, u8)], [u8; 4], [u16; 8], [u8; 4]);
    let same = [0, 1, 2, 3, 4, 5, 6, 7];
    #[rustfmt::skip]
    let rows: &[Row] = &[
        (9, 0, 128, 128, &[(0xA000, 5), (0xB000, 1), (0xC000, 2), (0xD000, 3), (0xE000, 4), (0xF000, 1)],
            [5, 13, 14, 15], runs([8, 16]), H),
        (10, 0, 128, 128, &[(0xA000, 5), (0xC000, 2), (0xE000, 4)], [10, 11, 14, 15], runs([8, 16]), V),
        (11, 0, 128, 128, &[(0x8001, 0x52)], [8, 9, 10, 11], runs([40]), H),
        (32, 0, 128, 128, &[(0x8000, 5), (0xA000, 6), (0x9000, 1), (0xB002, 77)],
            [5, 6, 14, 15], [0, 0, 77, 0, 0, 0, 0, 0], H),
        (32, 0, 128, 128, &[(0x8000, 5), (0xA000, 6), (0x9000, 2)], [14, 6, 5, 15], [0; 8], V),
        (32, 1, 128, 128, &[(0x8000, 5), (0xA000, 6), (0x9000, 2)], [5, 6, 14, 15], [0; 8], B),
        (33, 0, 128, 256, &[(0x8000, 0x45), (0x8001, 6), (0x8002, 9), (0x8003, 11), (0xA000, 40), (0xA003, 43)],
            [5, 6, 14, 15], [18, 19, 22, 23, 40, 0, 0, 43], H),
        (34, 1, 64, 64, &[(0x7FFD, 1), (0x7FFE, 3), (0x7FFF, 5)], [4, 5, 6, 7], runs([12, 20]), H),
        (34, 0, 64, 64, &[(0x7FFD, 1), (0x7FFE, 3), (0x7FFF, 5)], [4, 5, 6, 7], runs([12, 20]), H),
        (48, 0, 128, 256, &[(0x8000, 5), (0x8001, 6), (0x8003, 11), (0xA001, 41), (0xE000, 0x40)],
            [5, 6, 14, 15], [0, 1, 22, 23, 0, 41, 0, 0], H),
        (64, 0, 128, 256, &[(0x8000, 6), (0x8001, 3), (0x8000, 7), (0x8001, 4), (0x8000, 15), (0x8001, 5),
            (0x8000, 0), (0x8001, 9), (0x8000, 0x28), (0x8001, 77)], [3, 4, 5, 15], [9, 77, 0, 0, 0, 0, 0, 0], V),
        (64, 0, 128, 256, &[(0x8000, 6), (0x8001, 3), (0x8000, 7), (0x8001, 4), (0x8000, 15), (0x8001, 5),
            (0x8000, 0xC0), (0x8001, 9), (0xA000, 1)], [5, 4, 3, 15], [0, 0, 0, 0, 8, 9, 0, 1], H),
        (66, 0, 128, 32, &[(0x8001, 0x21)], [8, 9, 10, 11], runs([8]), H),
        (68, 0, 128, 128, &[(0x8000, 3), (0xB000, 4), (0xE000, 1), (0xF000, 2)],
            [4, 5, 14, 15], [6, 7, 0, 1, 0, 1, 8, 9], H),
        (70, 0, 128, 128, &[(0x8001, 0x23)], [4, 5, 14, 15], runs([24]), H),
        (71, 0, 128, 0, &[(0xC001, 2), (0x8001, 0)], [4, 5, 14, 15], [0; 8], H),
        (71, 0, 128, 0, &[(0x9001, 0x10)], [0, 1, 14, 15], [0; 8], B),
        (72, 0, 128, 128, &[(0x8001, 0x83), (0x8001, 0x03), (0x8001, 0x45), (0x8001, 0x46)],
            [6, 7, 14, 15], runs([40]), H),
        (92, 0, 256, 128, &[(0x8001, 0x83)], [0, 1, 6, 7], runs([0]), H),
        (73, 0, 128, 0, &[(0xF000, 3)], [6, 7, 14, 15], [0; 8], H),
        (75, 0, 128, 128, &[(0x8000, 3), (0xA000, 4), (0xC000, 5), (0x9000, 3), (0xE000, 1), (0xF000, 2)],
            [3, 4, 5, 15], runs([68, 8]), H),
        (76, 0, 128, 128, &[(0x8000, 2), (0x8001, 9), (0x8000, 5), (0x8001, 7), (0x8000, 7), (0x8001, 3)],
            [0, 3, 14, 15], [18, 19, 0, 1, 0, 1, 14, 15], H),
        (78, 1, 128, 128, &[(0x8001, 0x3A)], [4, 5, 14, 15], runs([24]), B),
        (78, 3, 128, 128, &[(0x8001, 0x3A)], [4, 5, 14, 15], runs([24]), V),
        (78, 3, 128, 128, &[(0x8001, 0x32)], [4, 5, 14, 15], runs([24]), H),
        (79, 0, 64, 64, &[(0x4100, 0x0B), (0x4200, 0)], [4, 5, 6, 7], runs([24]), H),
        (80, 0, 128, 256, &[(0x7EF0, 0x83), (0x7EF3, 9), (0x7EF6, 1), (0x7EFA, 5), (0x7EFD, 6), (0x7E7E, 7)],
            [5, 6, 7, 15], [130, 131, 0, 1, 0, 9, 0, 0], V),
        (207, 0, 128, 128, &[(0x7EF0, 0x83), (0x7EF1, 4)], [0, 0, 0, 15], [2, 3, 4, 5, 0, 0, 0, 0], [1, 1, 0, 0]),
        (82, 0, 128, 256, &[(0x7EF0, 0x83), (0x7EF2, 9), (0x7EF6, 3), (0x7EFA, 5 << 2), (0x7EFC, 6 << 2)],
            [5, 0, 6, 15], [9, 0, 0, 0, 130, 131, 0, 1], V),
        (552, 0, 128, 256, &[(0x7EFA, 0b10_1000)], [5, 0, 0, 15], [0, 1, 0, 1, 0, 0, 0, 0], H),
        (86, 0, 128, 64, &[(0x6000, 0x52), (0x7000, 0)], [4, 5, 6, 7], runs([48]), H),
        (87, 0, 32, 32, &[(0x6000, 1)], [0, 1, 2, 3], runs([16]), H),
        (101, 0, 32, 32, &[(0x6000, 1)], [0, 1, 2, 3], runs([8]), H),
        (88, 0, 128, 128, &[(0x8000, 0), (0x8001, 6), (0x8000, 3), (0x8001, 5)],
            [0, 0, 14, 15], [6, 7, 0, 1, 64, 69, 64, 64], H),
        (89, 0, 128, 128, &[(0x8001, 0xAB)], [4, 5, 14, 15], runs([88]), B),
        (93, 0, 128, 0, &[(0x8001, 0x21)], [4, 5, 14, 15], [0; 8], H),
        (94, 0, 128, 0, &[(0x8001, 0x0B)], [4, 5, 14, 15], [0; 8], H),
        (95, 0, 128, 32, &[(0x8000, 0), (0x8001, 0x24)], [0, 0, 14, 15], [4, 5, 0, 1, 0, 0, 0, 0], [1, 1, 0, 0]),
        (97, 0, 256, 0, &[(0x8000, 0x83)], [30, 31, 6, 7], [0; 8], V),
        (113, 0, 256, 128, &[(0x4100, 0xD9)], [12, 13, 14, 15], runs([72]), V),
        (118, 0, 128, 128, &[(0x8000, 0), (0x8001, 0x84), (0x8000, 6), (0x8001, 3)],
            [3, 0, 14, 15], [4, 5, 0, 1, 0, 0, 0, 0], [1, 1, 0, 0]),
        (118, 0, 128, 128, &[(0x8000, 0x83), (0x8001, 0x84)], [0, 0, 14, 15], [0, 4, 0, 0, 0, 1, 0, 1], [0, 1, 0, 0]),
        (140, 0, 128, 128, &[(0x6000, 0x25)], [8, 9, 10, 11], runs([40]), H),
        (152, 0, 128, 128, &[(0x8001, 0xA3)], [4, 5, 14, 15], runs([24]), B),
        (154, 0, 128, 128, &[(0xC000, 0x40)], [0, 0, 14, 15], [0, 1, 0, 1, 64, 64, 64, 64], B),
        (180, 0, 128, 0, &[(0x8001, 3)], [0, 1, 6, 7], [0; 8], H),
        (184, 0, 32, 32, &[(0x6000, 0x32)], [0, 1, 2, 3], runs([8, 28]), H),
        (206, 0, 128, 64, &[(0x8000, 1), (0x8001, 9), (0x8000, 6), (0x8001, 0x13)],
            [3, 0, 14, 15], [0, 1, 8, 9, 0, 0, 0, 0], H),
        (210, 1, 128, 128, &[(0x8000, 9), (0xB800, 10), (0xE000, 0x45), (0xE800, 6), (0xF000, 7)],
            [5, 6, 7, 15], [9, 0, 0, 0, 0, 0, 0, 10], H),
        (210, 2, 128, 128, &[(0xE000, 0x45)], [5, 0, 0, 15], [0; 8], V),
        (228, 0, 512, 128, &[(0x8000 | 0x2000 | 3 << 6 | 1, 2)], [4, 5, 6, 7], runs([48]), H),
        (228, 0, 512, 128, &[(0x8000 | 3 << 6 | 0x20, 0)], [6, 7, 6, 7], same, V),
        (232, 0, 256, 0, &[(0x8000, 0x10), (0xC000, 1)], [18, 19, 22, 23], [0; 8], H),
        (232, 1, 256, 0, &[(0x8000, 0x10), (0xC000, 1)], [10, 11, 14, 15], [0; 8], H),
        (18, 0, 256, 256, &[(0x8000, 3), (0x8001, 1), (0x8002, 4), (0x9000, 5), (0x9001, 0), (0xA002, 2), (0xA003, 9), (0xF002, 1)],
            [19, 4, 5, 31], [0, 0x92, 0, 0, 0, 0, 0, 0], V),
        (65, 0, 128, 128, &[], [0, 1, 14, 15], [0; 8], V),
        (65, 0, 128, 128, &[(0x8000, 5), (0xA000, 6), (0x9000, 0x80), (0x9001, 0x80), (0xB007, 9)],
            [14, 6, 5, 15], [0, 0, 0, 0, 0, 0, 0, 9], H),
        (67, 0, 128, 128, &[(0x9800, 3), (0xF800, 2), (0xE800, 3)], [4, 5, 14, 15], [0, 1, 6, 7, 0, 1, 0, 1], B),
        (16, 4, 128, 256, &[(0x6003, 77), (0x6008, 2), (0x6009, 1), (0x8008, 5)],
            [4, 5, 14, 15], [0, 0, 0, 77, 0, 0, 0, 0], H),
        (16, 5, 128, 256, &[(0x8003, 77), (0x8008, 2), (0x8009, 2), (0x6008, 5)],
            [4, 5, 14, 15], [0, 0, 0, 77, 0, 0, 0, 0], A),
        (16, 0, 128, 256, &[(0x6008, 2), (0x8003, 77)], [4, 5, 14, 15], [0, 0, 0, 77, 0, 0, 0, 0], V),
        (153, 0, 512, 0, &[(0x8000, 1), (0x8008, 2)], [36, 37, 62, 63], [0; 8], V),
        (21, 1, 128, 256, &[(0x8000, 5), (0xA000, 6), (0x9004, 2), (0x9000, 1), (0xB000, 3), (0xB002, 2)],
            [14, 6, 5, 15], [0x23, 0, 0, 0, 0, 0, 0, 0], H),
        (22, 0, 128, 256, &[(0x8000, 5), (0xA000, 6), (0xB000, 6), (0xB002, 2)],
            [5, 6, 14, 15], [0x13, 0, 0, 0, 0, 0, 0, 0], V),
        (23, 0, 128, 256, &[(0x9000, 0xFF)], [0, 1, 14, 15], [0; 8], H),
        // The multicarts: what each game's part of the ROMs is.
        (37, 0, 256, 256, &[(0x6000, 3), (0x8000, 6), (0x8001, 2)], [10, 8, 14, 15], [0, 1, 0, 1, 0, 0, 0, 0], V),
        (37, 0, 256, 256, &[(0x6000, 4), (0x8000, 6), (0x8001, 10)],
            [26, 16, 30, 31], [128, 129, 128, 129, 128, 128, 128, 128], V),
        (47, 0, 256, 256, &[(0x6000, 1), (0x8000, 6), (0x8001, 2)],
            [18, 16, 30, 31], [128, 129, 128, 129, 128, 128, 128, 128], V),
    ];
    for &(mapper, sub, prg_kib, chr_kib, writes, want_prg, want_chr, want_nt) in rows {
        let mut cart = numbered(mapper, sub, prg_kib, chr_kib);
        for &(addr, value) in writes {
            cart.cpu_write(addr, value, 0);
        }
        let name = format!("mapper {mapper}.{sub} after {writes:X?}");
        assert_eq!(prg(&mut cart), want_prg, "{name}: PRG");
        assert_eq!(chr(&mut cart), want_chr, "{name}: CHR");
        assert_eq!(nametables(&mut cart), want_nt, "{name}: nametables");
        // Its registers alone bring the same banks back.
        let mut copy = numbered(mapper, sub, prg_kib, chr_kib);
        copy.mapper.set_board_state(cart.mapper.board_state()).unwrap();
        assert_eq!(copy.mapper.banks, cart.mapper.banks, "{name}: from a state");
    }
}

#[test]
fn mmc2_and_mmc4_switch_on_the_tiles_fetched() {
    for (mapper, second_row) in [(9, 2), (10, 1)] {
        let mut cart = numbered(mapper, 0, 128, 128);
        for (addr, value) in [(0xB000, 1), (0xC000, 2), (0xD000, 3), (0xE000, 4)] {
            cart.cpu_write(addr, value, 0);
        }
        // The switching tile itself still comes from the bank before.
        assert_eq!(cart.fetch_chr(0x0FD8, 0), 0xFF);
        assert_eq!(chr(&mut cart), runs([4, 16]), "tile $FD on the left");
        cart.fetch_chr(0x1FDC, 0);
        assert_eq!(chr(&mut cart), runs([4, 12]), "any row on the right");
        cart.fetch_chr(0x0FE8, 0);
        cart.fetch_chr(0x0FDB, 0);
        assert_eq!(chr(&mut cart), runs([4 * second_row, 12]), "the left's other rows");
        cart.fetch_chr(0x0FD0, 0);
        cart.fetch_chr(0x1FE0, 0);
        assert_eq!(chr(&mut cart)[4], 12, "the lower plane does nothing");
    }
}

#[test]
fn ram_beside_chr_rom_takes_writes_and_a_state_keeps_it() {
    // TQROM's bit 6 picks the RAM; Napoleon Senki's board has it above $0800.
    for (mapper, writes, at) in [(119, &[(0x8000, 2), (0x8001, 0x43)][..], 0x1000), (77, &[], 0x0800)] {
        let mut cart = numbered(mapper, 0, 128, 64);
        for &(addr, value) in writes {
            cart.cpu_write(addr, value, 0);
        }
        cart.ppu_write(at, 0x5A, 0);
        cart.ppu_write(0x0000, 0x5A, 0);
        assert_eq!(cart.ppu_read(at, 0), 0x5A, "mapper {mapper}");
        assert_eq!(cart.ppu_read(0, 0), 0, "the ROM stays");
        assert_eq!(cart.chr.len() - cart.chr_ram_from, 0x2000);
        // A header that leaves the ROM out still reads within what there is.
        let mut cart = numbered(mapper, 0, 128, 0);
        for &(addr, value) in writes {
            cart.cpu_write(addr, value, 0);
        }
        chr(&mut cart);
    }
}

#[test]
fn protected_cnroms_switch_their_chr_off() {
    let mut cart = numbered(185, 6, 32, 8);
    cart.cpu_write(0x8001, 0x21, 0);
    assert_eq!(cart.ppu_read(0, 0), 0xFF);
    cart.cpu_write(0x8001, 0x22, 0);
    assert_eq!(cart.ppu_read(0, 0), 0);
    // Where the header doesn't say which value it is, the first two $2007 reads miss.
    let mut cart = numbered(185, 0, 32, 8);
    for want in [0xFF, 0xFF, 0, 0] {
        assert_eq!(cart.ppu_read(0, 0), want);
        cart.mapper.data_read();
    }
}

#[test]
fn the_chips_own_ram_opens_with_its_key() {
    for (mapper, keys, open, mirror, shut) in [
        (80, &[(0x7EF8, 0xA3)][..], 0x7F05, Some(0x7F85), 0x6000),
        (82, &[(0x7EF7, 0xCA), (0x7EF9, 0x84)], 0x7005, None, 0x6800),
    ] {
        let mut cart = numbered(mapper, 0, 128, 128);
        cart.cpu_write(open, 1, 0);
        assert_eq!(cart.cpu_read(open), None, "mapper {mapper}");
        for &(addr, key) in keys {
            cart.cpu_write(addr, key, 0);
        }
        cart.cpu_write(open, 0x42, 0);
        cart.cpu_write(shut, 0x42, 0);
        assert_eq!(cart.cpu_read(open), Some(0x42));
        assert_eq!(mirror.map_or(Some(0x42), |addr| cart.cpu_read(addr)), Some(0x42));
        assert_eq!(cart.cpu_read(shut), None);
    }
}

#[test]
fn a_bus_conflict_takes_the_rom_s_byte_with_the_cpu_s() {
    // The byte under $8000 is the bank's number, 0 here: nothing gets through.
    let mut cart = numbered(66, 0, 128, 32);
    cart.cpu_write(0x8000, 0x21, 0);
    assert_eq!(prg(&mut cart), [0, 1, 2, 3]);
    // UNROM 512's boards with a flash guard against conflicts, and bank from $C000 up alone.
    let mut cart = numbered(30, 1, 256, 0);
    cart.cpu_write(0xC000, 3, 0);
    cart.cpu_write(0x9555, 0xAA, 0);
    assert_eq!(prg(&mut cart), [6, 7, 30, 31]);
    // Mapper 97's board guards too, and takes the value whole.
    let mut cart = numbered(97, 0, 256, 0);
    cart.cpu_write(0x8000, 3, 0);
    assert_eq!(prg(&mut cart), [30, 31, 6, 7]);
}

#[test]
fn old_headers_settle_on_a_board() {
    let header = |bytes: [u8; 4]| {
        let mut rom = vec![0; 16];
        rom[..4].copy_from_slice(b"NES\x1A");
        rom[4..8].copy_from_slice(&bytes);
        crate::cart::Header::parse(&rom).unwrap()
    };
    // Holy Diver's dumps mark the extra nametables, Cosmo Carrier's don't.
    assert_eq!(header([8, 16, 0xE8, 0x40]).submapper, 3);
    assert_eq!(header([8, 16, 0xE0, 0x40]).submapper, 1);
    assert_eq!(header([8, 16, 0x68, 0x40]).mapper, 152);
    // An EEPROM's save is its own size, not 8 KiB.
    let h = header([16, 32, 0x02, 0x10]);
    assert_eq!((h.mapper, crate::cart::battery_len(&h)), (16, 256));
    assert_eq!(header([32, 0, 0xC0, 0x10]).chr_ram, 0x8000);
}

/// The boards that count for their IRQ give the CPU its line through a whole console.
#[test]
fn each_counting_board_interrupts_a_running_console() {
    for (mapper, writes) in [
        (16, &[(0x800B, 0), (0x800C, 0x10), (0x800A, 1)][..]),
        (18, &[(0xE003, 1), (0xF000, 0), (0xF001, 1)]),
        (23, &[(0xF000, 0), (0xF001, 0), (0xF002, 2)]),
        (48, &[(0xC000, 0xF0), (0xC001, 0), (0xC002, 0)]),
        (64, &[(0xC000, 0x10), (0xC001, 0), (0xE001, 0)]),
        (64, &[(0xC000, 0x10), (0xC001, 1), (0xE001, 0)]),
        (65, &[(0x9005, 0x10), (0x9004, 0), (0x9003, 0x80)]),
        (67, &[(0xC800, 0x10), (0xC800, 0), (0xD800, 0x10)]),
        (73, &[(0xB000, 15), (0xC000, 2)]),
    ] {
        let mut nes = Nes::new(rom(mapper, 0), None, 48_000).unwrap();
        // Rendering with the sprites at $1000, for the boards that count A12.
        nes.sys.ppu.write(0x2000, 0x08, &mut nes.sys.cart);
        nes.sys.ppu.write(0x2001, 0x18, &mut nes.sys.cart);
        for &(addr, value) in writes {
            nes.sys.cart.cpu_write(addr, value, 0);
        }
        nes.run_frame();
        nes.run_frame();
        assert!(nes.sys.cart.mapper.irq(), "mapper {mapper} {writes:X?}");
        let mut state = Vec::new();
        nes.save_state(&mut state);
        let mut copy = Nes::new(rom(mapper, 0), None, 48_000).unwrap();
        copy.load_state(&state).unwrap();
        assert!(copy.sys.cart.mapper.irq(), "mapper {mapper}: after a state");
    }
}

/// NES 2.0 can give a ROM any size, one that ends within a bank too.
#[test]
fn a_rom_of_an_odd_size_runs() {
    // 2^12 x 7 bytes of PRG and 2^9 x 5 of CHR, or of either less than a bank.
    for (prg, chr) in [(12 << 2 | 3, 9 << 2 | 2), (0, 1)] {
        for mapper in [0, 1, 4, 34, 77] {
            let mut rom = vec![0xEA; 16 + 0x8000];
            rom[..4].copy_from_slice(b"NES\x1A");
            rom[4..16].copy_from_slice(&[
                prg,
                chr,
                mapper << 4,
                (mapper & 0xF0) | 8,
                0,
                0xFF,
                0,
                0,
                0,
                0,
                0,
                0,
            ]);
            let mut nes = Nes::new(rom, None, 48_000).unwrap();
            for addr in 0x8000..=0xFFFF {
                nes.sys.cart.cpu_read(addr);
            }
            nes.run_frame();
        }
    }
}

#[test]
fn any_sample_rate_gives_its_samples() {
    for rate in [1, 8_000, 44_100, 192_000] {
        for ratio in [0.0, 1.0, 100.0, f64::NAN] {
            let mut nes = Nes::new(rom(0, 0), None, rate).unwrap();
            nes.set_resample_ratio(ratio);
            for _ in 0..60 {
                nes.run_frame();
            }
            let mut sound = Vec::new();
            nes.drain_audio(&mut sound);
            let ratio = if ratio.is_nan() { 1.0 } else { ratio.clamp(0.125, 8.0) };
            let want = 60.0 / nes.region().frame_rate() * rate as f64 * ratio;
            assert!(
                (sound.len() as f64 / 2.0 - want).abs() < 3.0 + want * 0.02,
                "{rate} x {ratio}: {} of {want}",
                sound.len() / 2
            );
        }
    }
}

/// A cartridge whose program is `code` at $8000, then a loop.
fn program(header: [u8; 12], code: &[u8]) -> Vec<u8> {
    let mut rom = vec![0; 16 + 0x8000 + header[1] as usize * 0x2000];
    rom[..4].copy_from_slice(b"NES\x1A");
    rom[4..16].copy_from_slice(&header);
    rom[16..16 + code.len()].copy_from_slice(code);
    let end = 0x8000 + code.len() as u16;
    rom[16 + code.len()..][..3].copy_from_slice(&[0x4C, end as u8, (end >> 8) as u8]);
    for vector in [0x7FFA, 0x7FFC, 0x7FFE] {
        rom[16 + vector..][..2].copy_from_slice(&[0, 0x80]);
    }
    rom
}

#[test]
fn chr_ram_of_an_odd_size_runs() {
    // 8 KiB and 128 bytes; bank 1 switched in, then the picture on.
    let code = [0xA9, 1, 0x8D, 0, 0x80, 0xA9, 0x1E, 0x8D, 1, 0x20, 0x8D, 1, 0x20];
    for low in [0, 2, 3, 4, 7, 11, 13, 28, 30, 66] {
        let rom = program([2, 0, low << 4, (low & 0xF0) | 8, 0, 0, 0, 0x17, 0, 0, 0, 0], &code);
        let mut nes = Nes::new(rom, None, 48_000).unwrap();
        for bank in 0..=255 {
            nes.sys.cart.cpu_write(0x8000, bank, 0);
            nes.run_frame();
        }
    }
}

#[test]
fn a_power_cycle_keeps_only_what_the_battery_does() {
    // Fills a byte of $6000's RAM.
    let code = [0xA9, 0xAB, 0x8D, 0, 0x60];
    for (battery, kept) in [(0, 0), (2, 0xAB)] {
        let rom = program([2, 1, battery, 0, 0, 0, 0, 0, 0, 0, 0, 0], &code);
        let mut nes = Nes::new(rom, None, 48_000).unwrap();
        nes.run_frame();
        assert_eq!(nes.sys.cart.ram[0], 0xAB);
        assert_eq!(nes.fresh().sys.cart.ram[0], kept);
    }
}

#[test]
fn a_cheat_in_the_save_changes_its_generation() {
    let rom = program([2, 1, 2, 0, 0, 0, 0, 0, 0, 0, 0, 0], &[]);
    let mut nes = Nes::new(rom, None, 48_000).unwrap();
    let before = nes.save_generation();
    nes.set_cheats(&crate::cheat::codes("6000:55"));
    nes.run_frame();
    assert_eq!(nes.battery_save().unwrap()[0], 0x55);
    assert_ne!(nes.save_generation(), before);
}

#[test]
fn a_state_from_before_the_first_frame_resumes_exactly() {
    // Counts in $00 until $4015 tells of the frame counter's interrupt, over and over, from
    // different cycles on.
    for wait in 0..12 {
        let at = 1 + wait as u8;
        let mut code = vec![0x78];
        code.extend(std::iter::repeat_n(0xEA, wait));
        code.extend([0xE6, 0, 0x2C, 0x15, 0x40, 0x50, 0xF9, 0xE6, 1, 0x4C, at, 0x80]);
        let rom = program([2, 1, 0, 0, 0, 0, 0, 0, 0, 0, 0, 0], &code);
        let mut nes = Nes::new(rom, None, 48_000).unwrap();
        let mut state = Vec::new();
        nes.save_state(&mut state);
        let mut other = nes.fresh();
        other.load_state(&state).unwrap();
        for _ in 0..30 {
            nes.run_frame();
            other.run_frame();
            assert_eq!(nes.sys.ram, other.sys.ram);
        }
        assert!(nes.sys.ram[1] > 0);
    }
}

#[test]
fn a_disk_has_the_sides_its_header_says() {
    let mut disk = vec![0; 16 + 2 * 65_500];
    disk[..5].copy_from_slice(b"FDS\x1A\x02");
    disk[17..31].copy_from_slice(b"*NINTENDO-HVC*");
    let sides = |disk: &[u8]| {
        Nes::new(disk.to_vec(), crate::DiskBios::new(&[0; 0x2000]), 48_000).map(|n| n.disk_sides())
    };
    assert_eq!(sides(&disk), Ok(2));
    assert_eq!(sides(&disk[16..]), Ok(2));
    disk[4] = 1;
    assert_eq!(sides(&disk), Ok(1));
    disk[4] = 3;
    assert_eq!(sides(&disk), Err(crate::RomError::Truncated));
    assert!(crate::save_fits(b"FDS\x1A", 65_500));
}

#[test]
fn mmc1_boards_of_16_kib_of_ram_bank_it_by_their_own_lines() {
    // The board's CHR ROM in 8 KiB, and its bank line for the RAM.
    for (chr, line) in [(0, 8), (2, 16)] {
        for header in [[2, chr, 0x12, 8, 0, 0, 0x77, 7, 0, 0, 0, 0], [2, chr, 0x12, 0, 2, 0, 0, 0, 0, 0, 0, 0]] {
            let rom = program(header, &[]);
            let mut nes = Nes::new(rom.clone(), None, 48_000).unwrap();
            let mut at = 100;
            let mut bank = |cart: &mut Cart, line: u8| {
                for bit in 0..5 {
                    at += 10;
                    cart.cpu_write(0xA000, line >> bit & 1, at);
                }
            };
            let cart = &mut nes.sys.cart;
            bank(cart, 0);
            cart.cpu_write(0x6000, 0x11, 0);
            bank(cart, line);
            cart.cpu_write(0x6000, 0x22, 0);
            bank(cart, 0);
            assert_eq!(cart.cpu_read(0x6000), Some(0x11));
            bank(cart, line);
            assert_eq!(cart.cpu_read(0x6000), Some(0x22));
            // The second chip is the battery's.
            let save = nes.battery_save().unwrap();
            assert_eq!((save.len(), save[0]), (0x2000, 0x22));
        }
    }
}

#[test]
fn a_namco_163_keeps_the_save_in_its_chip() {
    // An old header, a new one with no RAM but the chip's, and one that counts the chip's.
    for (header, len) in [
        ([2, 1, 0x32, 0x10, 0, 0, 0, 0, 0, 0, 0, 0], 0x2000 + 128),
        ([2, 1, 0x32, 0x18, 0, 0, 0, 0, 0, 0, 0, 0], 128),
        ([2, 1, 0x32, 0x18, 0, 0, 0x10, 0, 0, 0, 0, 0], 128),
    ] {
        let rom = program(header, &[]);
        let mut nes = Nes::new(rom.clone(), None, 48_000).unwrap();
        let blank = nes.fresh();
        let before = nes.save_generation();
        nes.sys.cart.cpu_write(0xF800, 5, 0);
        nes.sys.cart.cpu_write(0x4800, 0x5A, 0);
        assert_ne!(nes.save_generation(), before);
        let save = nes.battery_save().unwrap();
        assert_eq!((save.len(), save[len - 128 + 5]), (len, 0x5A));
        assert!(crate::save_fits(&rom, len));
        assert_eq!(nes.fresh().battery_save(), Some(save.clone()));
        let mut other = blank.clone();
        other.load_battery_save(&save).unwrap();
        assert_eq!(other.battery_save(), Some(save.clone()));

        // A state brings the chip's RAM back, and tells of it.
        let mut state = Vec::new();
        blank.save_state(&mut state);
        let before = nes.save_generation();
        nes.load_state(&state).unwrap();
        assert_ne!(nes.save_generation(), before);
        assert_eq!(nes.battery_save(), blank.battery_save());
    }
}

#[test]
fn a_running_channel_leaves_the_save_as_it_was() {
    let rom = program([2, 1, 0x32, 0x10, 0, 0, 0, 0, 0, 0, 0, 0], &[]);
    let mut nes = Nes::new(rom, None, 48_000).unwrap();
    // The last channel, with a frequency and no volume.
    for (at, value) in [(0x78, 0x41), (0x7A, 0x12), (0x7C, 0xE0)] {
        nes.sys.cart.cpu_write(0xF800, at, 0);
        nes.sys.cart.cpu_write(0x4800, value, 0);
    }
    nes.run_frame();
    let (save, generation) = (nes.battery_save().unwrap(), nes.save_generation());
    for _ in 0..10 {
        nes.run_frame();
    }
    nes.sys.cart.cpu_write(0xF800, 0x79, 0);
    let phase = nes.sys.cart.cpu_read(0x4800);
    assert_ne!(phase, Some(save[0x2000 + 0x79]), "the channel runs");
    assert_eq!((nes.battery_save().unwrap(), nes.save_generation()), (save.clone(), generation));

    // Nor does a state of it, in a console with that save, differ from it.
    let mut state = Vec::new();
    nes.save_state(&mut state);
    let mut other = nes.fresh();
    other.load_state(&state).unwrap();
    assert_eq!(other.battery_save(), Some(save));
}
