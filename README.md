# intact-nes

An NES (Famicom) emulator core in Rust. It has no window, no sound output and no file access: you
give it a ROM and the buttons, and it gives you pictures and sound. It is all safe Rust, and depends
only on [intact-state](https://crates.io/crates/intact-state).

It is still at 0.1, so the API may change.

## Getting started

```sh
cargo add intact-nes
```

It needs Rust 1.88 or later.

Then load a game, and run it a frame at a time, here with sound at 48000 Hz:

```rust
use intact_nes::{Buttons, HEIGHT, Nes, WIDTH};

fn main() -> Result<(), Box<dyn std::error::Error>> {
    let mut nes = Nes::new(std::fs::read("game.nes")?, None, 48_000)?; // no Disk System BIOS
    if let Ok(save) = std::fs::read("game.sav") {
        nes.load_battery_save(&save)?;
    }

    let mut audio = Vec::new();
    for _ in 0..600 { // about 10 seconds
        nes.set_buttons(0, Buttons { start: true, ..Buttons::default() });
        nes.run_frame();
        show(nes.frame(), (WIDTH, HEIGHT));
        nes.drain_audio(&mut audio);
        play(&audio);
        audio.clear();
    }

    if let Some(save) = nes.battery_save() {
        std::fs::write("game.sav", save)?;
    }
    Ok(())
}

// These two are yours to write, with whatever window and sound library you use.
fn show(_rgba: &[u8], (_width, _height): (usize, usize)) {}
fn play(_stereo: &[f32]) {} // left and right in turn, 48000 of each a second
```

A TV shows the dots a little wider than high, by `Region::pixel_aspect`. `cargo doc --open` describes
the rest of the API.

Build with optimization: a debug build is many times slower. To keep your own program a debug build
and optimize only its dependencies, put this in its `Cargo.toml`:

```toml
[profile.dev.package."*"]
opt-level = 3
debug-assertions = false
```

## What it runs

- **ROMs:** iNES and NES 2.0 files. An old iNES header mostly doesn't say how much RAM the cartridge
  has, so an MMC1 game with 16 or 32 KiB of it, such as Koei's, needs an NES 2.0 header, or byte 8
  of the old one set to 2 or 4.
- **Consoles:** the Japanese and American one (NTSC) and the European one (PAL), by the file's header
  or by `Nes::with_region`.
- **Boards:** Nintendo's, from NROM to MMC6; Konami's VRC1 to VRC7, Namco's, Sunsoft's, Bandai's,
  Irem's, Jaleco's, Taito's, Tengen's and more. By iNES mapper number: 0-5, 7, 9-11, 13, 16, 18, 19,
  21-26, 28, 30, 32-34, 37, 47, 48, 64-73, 75-80, 82, 85-89, 92-95, 97, 101, 113, 118, 119, 140, 146,
  148, 152-155, 158, 159, 180, 184, 185, 206, 207, 210, 228, 232 and 552.
- **Sound from the cartridge:** VRC6, VRC7, MMC5, Namco 163, Sunsoft 5B, and the Disk System's.
- **Famicom Disk System:** .fds files, with the BIOS from a dump of your own (see below).
- **Also:** two controllers, save states, battery saves, Game Genie codes and raw `AAAA:VV` ones
  (`cheat::Code`).

It doesn't have the Zapper or other special controllers, the four-player adapters, the microphone,
Vs. System and PlayChoice machines, a mode for the Dendy (its games run as NTSC), the barcode reader of the Datach, the drawing tablet of the Oeka
Kids games, the Nintendo World Championships cartridge, the speech chips of some Jaleco and Bandai
games, saves to flash (UNROM 512), or most unlicensed boards. A ROM that needs a board it doesn't
know is refused with `RomError::UnsupportedMapper`.

### What hasn't been tried

Many of the boards were written from their documentation and are checked by tests written from it, not
with the games that used them. The Disk System has been run only with made-up disks and BIOSes, not
with the real ones. If a game doesn't work, please open an issue with its mapper number.

## The Disk System's BIOS

None of Nintendo's code is included. Cartridges need none; a disk needs a dump of the Disk System's
BIOS, 8 KiB, which `DiskBios::new` takes.

## Accuracy

It passes every test it is run against:

| Test suite | Result |
|---|---|
| AccuracyCoin | All pass, 147 of 147 |
| Test ROMs of blargg and others, from nes-test-roms | All 113 that it is run against |
| nestest | The same log |
| SingleStepTests' 2A03 | All pass, but for opcode AB, which differs from chip to chip |

The collection nes-test-roms holds more than these 113. The others are demos, or have no result to
read, or test another revision of a chip, or need something this core leaves out.

The ROMs are not included. To run the tests yourself, which downloads about 200 MB and takes 1.1 GB on the disk:

```sh
tools/fetch-test-data.sh
cargo test --release -- --include-ignored
```

## Sources

Written from hardware documentation, above all the [NESdev Wiki](https://www.nesdev.org/wiki/) and its
contributors' research, and test ROMs; never from another emulator's source. The source files name
the documents each part follows.

The VRC7's fifteen built-in instruments are the settings in Konami's chip, as the NESdev Wiki's
"VRC7 audio" page gives them.

Thanks to blargg, 100thCoin, the authors of SingleStepTests, and everyone who measured these machines
and wrote it down.

## License

Licensed under either of [Apache License, Version 2.0](LICENSE-APACHE) or [MIT license](LICENSE-MIT)
at your option.

The names and answer keys of AccuracyCoin's tests, in `accuracy_coin.rs`, are Chris Siebert's under the MIT
license, which that file includes.

Unless you explicitly state otherwise, any contribution intentionally submitted for inclusion in the
work by you, as defined in the Apache-2.0 license, shall be dual licensed as above, without any
additional terms or conditions.

This project is not affiliated with Nintendo. NES, Nintendo Entertainment System and Famicom are
trademarks of Nintendo.
