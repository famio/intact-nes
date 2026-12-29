//! Files and states made up at random: a console refuses them or runs them, and never panics or
//! hangs. `ABUSE_ROUNDS=20000 cargo test abuse` tries more of them, and `ABUSE_SEED` others.

use crate::{Buttons, DiskBios, Nes, cheat, save_fits};

/// Marsaglia's xorshift.
struct Dice(u64);

impl Dice {
    fn roll(&mut self) -> usize {
        self.0 ^= self.0 << 13;
        self.0 ^= self.0 >> 7;
        self.0 ^= self.0 << 17;
        (self.0 >> 8) as usize
    }

    fn one_in(&mut self, n: usize) -> bool {
        self.roll().is_multiple_of(n)
    }

    fn pick<T: Copy>(&mut self, from: &[T]) -> T {
        from[self.roll() % from.len()]
    }

    fn fill(&mut self, bytes: &mut [u8]) {
        bytes.fill_with(|| self.roll() as u8);
    }
}

fn cartridge(dice: &mut Dice) -> Vec<u8> {
    let mut header = [0; 16];
    header[..4].copy_from_slice(b"NES\x1A");
    header[4] = dice.pick(&[0, 1, 2, 3, 8, 32]);
    header[5] = dice.pick(&[0, 1, 2, 5, 16]);
    let mapper = dice.roll() % 260;
    header[6] = (mapper << 4) as u8 | dice.roll() as u8 & 15;
    header[7] = mapper as u8 & 0xF0;
    if dice.one_in(2) {
        header[7] |= 8;
        header[8] = (mapper >> 8) as u8 | (dice.roll() as u8) << 4;
        for byte in &mut header[9..] {
            if dice.one_in(3) {
                *byte = dice.roll() as u8;
            }
        }
    }
    let size = header[4] as usize * 0x4000 + header[5] as usize * 0x2000;
    let mut rom = header.to_vec();
    rom.resize(16 + size + dice.pick(&[0, 0x200, 0x1000]), 0);
    dice.fill(&mut rom[16..]);
    if dice.one_in(8) {
        rom.truncate(dice.roll() % rom.len());
    }
    rom
}

fn disk(dice: &mut Dice) -> Vec<u8> {
    let mut disk = vec![0; dice.pick(&[15, 65_500, 65_501, 131_000])];
    dice.fill(&mut disk);
    // Blocks of any kind and length, from the one that marks a disk.
    disk[0] = 1;
    disk[1..15].copy_from_slice(b"*NINTENDO-HVC*");
    let mut at = 56;
    while at + 16 < disk.len() {
        disk[at] = dice.pick(&[2, 3, 4, 4, 5]);
        at += dice.pick(&[2, 16, 1000]);
    }
    disk
}

fn try_one(dice: &mut Dice) {
    let rom = if dice.one_in(16) { disk(dice) } else { cartridge(dice) };
    let mut bios = vec![0; 0x2000];
    dice.fill(&mut bios);
    save_fits(&rom, dice.roll() % 0x4000);
    let rate = dice.pick(&[1, 8_000, 44_100, 48_000, 192_000]);
    let Ok(mut nes) = Nes::new(rom.clone(), DiskBios::new(&bios), rate) else {
        return;
    };
    nes.set_cheats(&cheat::codes("0010:22\n6100:33\nC000?11:22\nSXIOPO"));
    let mut sound = Vec::new();
    for frame in 0..8 {
        let mut buttons = Buttons::default();
        (buttons.a, buttons.start) = (dice.one_in(2), dice.one_in(2));
        nes.set_buttons(frame & 1, buttons);
        nes.set_resample_ratio(dice.pick(&[0.1, 0.99, 1.0, 1.01, 9.0, f64::NAN]));
        nes.insert_disk_side(dice.pick(&[None, Some(0), Some(1), Some(999)]));
        nes.run_frame();
        nes.drain_audio(&mut sound);
    }
    assert!(sound.iter().all(|sample| sample.is_finite()));
    if let Some(save) = nes.battery_save() {
        assert!(save_fits(&rom, save.len()));
        nes.fresh().load_battery_save(&save).unwrap();
    }

    let mut whole = Vec::new();
    nes.save_snapshot(&mut whole);
    let mut other = nes.fresh();
    other.load_snapshot(&whole).unwrap();
    for _ in 0..20 {
        let mut state = whole.clone();
        for _ in 0..dice.pick(&[1, 1, 2, 8]) {
            let at = dice.roll() % state.len();
            state[at] = dice.pick(&[0, 1, 0x7F, 0xFF, dice.0 as u8]);
        }
        if dice.one_in(10) {
            state.truncate(dice.roll() % state.len());
        }
        if other.load_snapshot(&state).is_ok() {
            other.run_frame();
            other.reset();
            other.run_frame();
            other.drain_audio(&mut sound);
        }
    }
}

#[test]
fn abuse() {
    let set = |name| std::env::var(name).ok().and_then(|value| value.parse().ok());
    let rounds = set("ABUSE_ROUNDS").unwrap_or(if cfg!(debug_assertions) { 40 } else { 400 });
    let seed: u64 = set("ABUSE_SEED").unwrap_or(1);
    for round in 0..rounds {
        // Named by what makes it again with one round.
        let seed = seed + round;
        println!("ABUSE_SEED={seed} ABUSE_ROUNDS=1");
        try_one(&mut Dice(seed.wrapping_mul(0x9E37_79B9_7F4A_7C15) | 1));
    }
}
