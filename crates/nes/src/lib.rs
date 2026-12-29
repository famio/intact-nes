//! An NES (Famicom), in safe Rust that depends only on
//! [intact-state](https://crates.io/crates/intact-state).
//!
//! ```no_run
//! use intact_nes::{Buttons, Nes};
//!
//! let mut nes = Nes::new(std::fs::read("game.nes")?, None, 48_000)?;
//! if let Ok(save) = std::fs::read("game.sav") {
//!     nes.load_battery_save(&save)?;
//! }
//!
//! let mut audio = Vec::new();
//! for _ in 0..60 {
//!     nes.set_buttons(0, Buttons { start: true, ..Buttons::default() });
//!     nes.run_frame();
//!     let _rgba = nes.frame();
//!     nes.drain_audio(&mut audio);
//! }
//!
//! if let Some(save) = nes.battery_save() {
//!     std::fs::write("game.sav", save)?;
//! }
//! # Ok::<(), Box<dyn std::error::Error>>(())
//! ```
//!
//! # Regions
//!
//! A game runs in the Japanese and American console or in the European one, as its file's header
//! says; [`Nes::with_region`] chooses. [`Region`] tells how fast each runs and how wide its dots
//! are.
//!
//! # The Disk System
//!
//! A .fds file is a disk, and runs with a dump of the Disk System's BIOS, a [`DiskBios`]: this crate
//! has none of its own. The game saves to the disk, so what [`Nes::battery_save`] gives is the whole
//! disk. [`Nes::insert_disk_side`] turns it over.

#![forbid(unsafe_code)]
#![warn(missing_docs)]

#[cfg(test)]
mod abuse_tests;
#[cfg(test)]
mod accuracy_coin;
mod apu;
mod bandai;
#[cfg(test)]
mod board_tests;
mod cart;
pub mod cheat;
mod counters;
mod cpu;
#[cfg(test)]
mod cpu_tests;
mod fds;
mod fds_pitch;
mod fme7;
#[cfg(test)]
mod json;
mod line;
mod mapper;
mod mmc2;
mod mmc3;
mod mmc5;
mod n163;
mod opll;
mod opll_envelope;
mod palette;
mod plain;
mod ppu;
#[cfg(test)]
mod rom_tests;
mod simple;
mod system;
mod vrc;

use std::sync::Arc;

use cart::{Cart, CartState};
use cpu::Cpu;
use intact_state::{Format, Header};
use system::System;

pub use cart::RomError;
pub use fds::is_disk;
pub use intact_state::StateError;
pub use ppu::{HEIGHT, WIDTH};

/// Lines at the top, and as many at the bottom, that a TV's edge hides and
/// [`Nes::visible_frame`] leaves out.
pub const OVERSCAN: usize = 8;
/// The height of [`Nes::visible_frame`].
pub const VISIBLE_HEIGHT: usize = HEIGHT - 2 * OVERSCAN;

/// Which console a game runs in. The Dendy, a third kind sold in Russia, isn't here: a game whose
/// header names it runs as [`Region::Ntsc`].
#[non_exhaustive]
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Region {
    /// The Japanese and American one, at about 60.1 frames a second.
    Ntsc,
    /// The European one, at about 50.0.
    Pal,
}

impl Region {
    /// Frames a second, on average.
    pub fn frame_rate(self) -> f64 {
        self.clock_hz() as f64 / self.clocks_per_frame() as f64
    }

    /// The width of one of the picture's dots over its height, on a TV.
    pub fn pixel_aspect(self) -> f64 {
        match self {
            Self::Ntsc => 8.0 / 7.0,
            // The dot clock against that of square pixels.
            Self::Pal => 2_950_000.0 / 2_128_137.0,
        }
    }

    /// The console's master clocks in a second.
    pub fn clock_hz(self) -> u32 {
        match self {
            Self::Ntsc => 21_477_272,
            Self::Pal => 26_601_712,
        }
    }

    /// Master clocks in a frame, on average.
    pub fn clocks_per_frame(self) -> u32 {
        match self {
            // Every other frame is a dot, 4 clocks, shorter.
            Self::Ntsc => 341 * 262 * 4 - 2,
            Self::Pal => 341 * 312 * 5,
        }
    }
}

/// The buttons held on a pad.
#[allow(missing_docs)]
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub struct Buttons {
    pub a: bool,
    pub b: bool,
    pub select: bool,
    pub start: bool,
    pub up: bool,
    pub down: bool,
    pub left: bool,
    pub right: bool,
}

impl Buttons {
    /// The pad's shift register, A first.
    fn bits(self) -> u8 {
        [
            self.a,
            self.b,
            self.select,
            self.start,
            self.up,
            self.down,
            self.left,
            self.right,
        ]
        .iter()
        .enumerate()
        .fold(0, |bits, (i, &on)| bits | (on as u8) << i)
    }
}

/// A dump of the Famicom Disk System's BIOS.
#[derive(Clone)]
pub struct DiskBios(Arc<[u8]>);

impl DiskBios {
    /// `None` unless `dump` has the BIOS's 8 KiB. Whose it is isn't checked.
    pub fn new(dump: &[u8]) -> Option<Self> {
        (dump.len() == 0x2000).then(|| Self(dump.into()))
    }

    /// The dump's bytes.
    pub fn bytes(&self) -> &[u8] {
        &self.0
    }
}

impl std::fmt::Debug for DiskBios {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("DiskBios").finish_non_exhaustive()
    }
}

/// Why a save was refused. The game keeps what it had.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
#[non_exhaustive]
pub enum SaveError {
    /// The cartridge keeps none.
    NoBattery,
    /// The cartridge keeps none of this many bytes.
    WrongSize(usize),
    /// The game is on a disk, and this is no .fds image of one with as many sides.
    WrongDisk,
}

impl std::fmt::Display for SaveError {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        match self {
            Self::NoBattery => f.write_str("the cartridge keeps no save"),
            Self::WrongSize(bytes) => write!(f, "the cartridge keeps no save of {bytes} bytes"),
            Self::WrongDisk => f.write_str("not an image of a disk with the game's sides"),
        }
    }
}

impl std::error::Error for SaveError {}

/// Whether a save file of `len` bytes fits the game whose file begins with `header`, of which 16
/// bytes are enough.
pub fn save_fits(header: &[u8], len: usize) -> bool {
    if fds::is_disk(header) {
        // The disk as a .fds image, with or without its 16-byte header; with one, the game's
        // header says how many sides.
        let body = |len: usize| len.is_multiple_of(fds::SIDE).then_some(len / fds::SIDE);
        let sides = body(len).or_else(|| len.checked_sub(16).and_then(body));
        let wanted = fds::said_sides(header);
        return sides
            .is_some_and(|n| (1..=fds::MAX_SIDES).contains(&n) && wanted.is_none_or(|w| w == n));
    }
    match cart::Header::parse(header) {
        Ok(h) if h.battery => {
            let (board, chip) = (cart::battery_len(&h), cart::chip_battery_len(&h));
            len == board + chip || len == board && len > 0
        }
        _ => false,
    }
}

/// A console with its cartridge, or with the Disk System and a disk.
#[derive(Clone)]
pub struct Nes {
    cpu: Cpu,
    sys: System,
    rom: Arc<[u8]>,
    /// The Disk System's BIOS, when `rom` is a disk.
    bios: Option<DiskBios>,
    /// The region asked for over the header's.
    region: Option<Region>,
    /// The ROM's fingerprint, which a state carries to be loaded into this game alone.
    identity: u64,
    buttons: [Buttons; 2],
    sample_rate: u32,
    resample_ratio: f64,
    cheats: Vec<cheat::Code>,
}

impl std::fmt::Debug for Nes {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("Nes").finish_non_exhaustive()
    }
}

// The version is bumped by hand when a field keeps its name and type but changes what it means.
const FORMAT: Format = Format::new(*b"INTACTNE", 1);

impl Nes {
    /// Powers on with `rom` in: a cartridge as an iNES or NES 2.0 file, or a disk as a .fds file,
    /// which needs `bios`. It runs in the console the header names, NTSC when it names none.
    /// `sample_rate` is that of the sound it makes, such as the audio device's 44100 or 48000.
    ///
    /// # Panics
    ///
    /// With a `sample_rate` of 0 or over 192000.
    pub fn new(rom: Vec<u8>, bios: Option<DiskBios>, sample_rate: u32) -> Result<Self, RomError> {
        Self::power_up(rom.into(), bios, sample_rate, None)
    }

    /// As [`Nes::new`], in the console of `region` whatever the header says: old headers often
    /// don't mark a European game.
    ///
    /// # Panics
    ///
    /// With a `sample_rate` of 0 or over 192000.
    pub fn with_region(
        rom: Vec<u8>,
        bios: Option<DiskBios>,
        sample_rate: u32,
        region: Region,
    ) -> Result<Self, RomError> {
        Self::power_up(rom.into(), bios, sample_rate, Some(region))
    }

    fn power_up(
        rom: Arc<[u8]>,
        bios: Option<DiskBios>,
        sample_rate: u32,
        region: Option<Region>,
    ) -> Result<Self, RomError> {
        assert!((1..=192_000).contains(&sample_rate), "a sample rate of {sample_rate}");
        let (cart, bios) = if is_disk(&rom) {
            let bios = bios.ok_or(RomError::NoBios)?;
            (Cart::fds(bios.0.clone(), &fds::sides(&rom)?)?, Some(bios))
        } else {
            (Cart::new(&rom)?, None)
        };
        let pal = region.map_or(cart.header.pal, |r| r == Region::Pal);
        let mut nes = Self {
            cpu: Cpu::new(),
            sys: System::new(cart),
            identity: intact_state::fingerprint(&rom),
            rom,
            bios,
            region,
            buttons: [Buttons::default(); 2],
            sample_rate,
            resample_ratio: 1.0,
            cheats: Vec::new(),
        };
        nes.sys.set_pal(pal);
        nes.power_on();
        Ok(nes)
    }

    fn power_on(&mut self) {
        self.set_output_rate();
        self.sys.reset();
        self.cpu.step(&mut self.sys);
        self.sys.run_ppu();
        // A state holds no cycles the APU is behind by.
        self.sys.catch_up_apu();
    }

    fn set_output_rate(&mut self) {
        self.sys.set_sample_rate(self.sample_rate as f64 * self.resample_ratio);
    }

    /// The same cartridge or disk, with what it has saved, in a console just powered on. What the
    /// host has set otherwise (buttons, cheats, the sound's rate) stays.
    pub fn fresh(&self) -> Self {
        let mut nes =
            Self::power_up(self.rom.clone(), self.bios.clone(), self.sample_rate, self.region)
                .expect("the ROM loaded once");
        nes.sys.cart.load_battery_save(&self.sys.cart.battery_save());
        nes.sys.cart.ram_generation = self.sys.cart.ram_generation;
        if let (Some(new), Some(old)) = (nes.sys.cart.mapper.n163_mut(), self.sys.cart.mapper.n163())
        {
            new.generation = old.generation;
        }
        if let (Some(new), Some(old)) = (nes.sys.cart.mapper.fds_mut(), self.sys.cart.mapper.fds()) {
            new.carry_disk(old);
        }
        nes.resample_ratio = self.resample_ratio;
        nes.set_output_rate();
        nes.buttons = self.buttons;
        nes.sys.pads = self.sys.pads;
        nes.sys.update_strobe();
        nes.set_cheats(&self.cheats);
        nes
    }

    /// Makes this many times the sample rate [`Nes::new`] was given, from 1/8 to 8, for a host to
    /// keep pace with its audio device's clock.
    pub fn set_resample_ratio(&mut self, ratio: f64) {
        self.resample_ratio = if ratio.is_finite() { ratio.clamp(0.125, 8.0) } else { 1.0 };
        self.set_output_rate();
    }

    /// Appends the sound made since the last call, left and right in turn, though the console has
    /// one channel and both are the same. It is mostly within -1 and 1, but a loud cartridge's
    /// sound chip can pass them. A host that plays none still has to call it, or the samples pile
    /// up.
    pub fn drain_audio(&mut self, out: &mut Vec<f32>) {
        let from = out.len();
        out.resize(from + 2 * self.sys.apu.samples.len(), 0.0);
        for (pair, &s) in out[from..].as_chunks_mut().0.iter_mut().zip(&self.sys.apu.samples) {
            *pair = [s; 2];
        }
        self.sys.apu.samples.clear();
    }

    /// The buttons held on the pad in `port`, 0 or 1.
    ///
    /// # Panics
    ///
    /// With another `port`.
    pub fn buttons(&self, port: usize) -> Buttons {
        self.buttons[port]
    }

    /// What the battery keeps, to write to a save file; `None` for a cartridge without one. For a
    /// disk, the disk as the game has written it, as a .fds image without a header.
    pub fn battery_save(&self) -> Option<Vec<u8>> {
        if let Some(fds) = self.sys.cart.mapper.fds() {
            return Some(fds.image());
        }
        let save = self.sys.cart.battery_save();
        (!save.is_empty()).then_some(save)
    }

    /// Changes whenever what [`Nes::battery_save`] gives does.
    pub fn save_generation(&self) -> u64 {
        self.sys.cart.ram_generation + self.sys.cart.mapper.save_generation()
    }

    /// Puts back what [`Nes::battery_save`] gave, before the game starts. For a Namco 163's cartridge
    /// that is its RAM and then the chip's own 128 bytes, which `save` may leave out.
    pub fn load_battery_save(&mut self, save: &[u8]) -> Result<(), SaveError> {
        if let Some(fds) = self.sys.cart.mapper.fds_mut() {
            return fds.load_image(save);
        }
        if !self.sys.cart.header.battery {
            return Err(SaveError::NoBattery);
        }
        if !save_fits(&self.rom, save.len()) {
            return Err(SaveError::WrongSize(save.len()));
        }
        self.sys.cart.load_battery_save(save);
        self.sys.cart.ram_generation += 1;
        Ok(())
    }

    /// Replaces `out` with a state of the whole console, sealed against damage, for a file. A state
    /// is for this version of the crate, and loads into the same game in the same region alone. It
    /// leaves out what is on a disk, so keep [`Nes::battery_save`] beside it for one.
    pub fn save_state(&self, out: &mut Vec<u8>) {
        self.save(out, true);
    }

    /// The same without the seal, which takes most of the time: for a state the host keeps
    /// in memory and gives back to [`Nes::load_snapshot`] alone.
    pub fn save_snapshot(&self, out: &mut Vec<u8>) {
        self.save(out, false);
    }

    fn save(&self, out: &mut Vec<u8>, sealed: bool) {
        let cart = &self.sys.cart;
        let cart_state = CartState {
            ram: cart.ram.clone(),
            chr_ram: cart.chr[cart.chr_ram_from..].to_vec(),
            ciram: cart.ciram.clone(),
        };
        let header = Header {
            // The region: a state's clocks count in its console's master clock.
            model: self.sys.pal() as u8,
            game: self.identity,
        };
        let board = cart.mapper.board_state();
        let parts = (&self.cpu, (&self.sys, (&cart_state, &board)));
        FORMAT.save(out, header, sealed, parts);
    }

    /// Returns to a state of this game. After an error the console is as it was. A state of the
    /// other [`Region`] is [`StateError::Incompatible`].
    pub fn load_state(&mut self, state: &[u8]) -> Result<(), StateError> {
        self.load(state, true)
    }

    /// Returns to a state [`Nes::save_snapshot`] wrote.
    pub fn load_snapshot(&mut self, state: &[u8]) -> Result<(), StateError> {
        self.load(state, false)
    }

    fn load(&mut self, state: &[u8], sealed: bool) -> Result<(), StateError> {
        let state = FORMAT.open(state, sealed)?;
        let header = state.header();
        if header.game != self.identity {
            return Err(StateError::OtherGame);
        }
        if header.model != self.sys.pal() as u8 {
            return Err(StateError::Incompatible);
        }
        let mut fresh = self.fresh();
        // Sized as the cartridge's, as a state's lists grow only so far past what is there.
        let cart = &fresh.sys.cart;
        let mut cart_state = CartState {
            ram: cart.ram.clone(),
            chr_ram: cart.chr[cart.chr_ram_from..].to_vec(),
            ciram: cart.ciram.clone(),
        };
        let mut board = fresh.sys.cart.mapper.board_state();
        state.load((&mut fresh.cpu, (&mut fresh.sys, (&mut cart_state, &mut board))))?;
        if !fresh.sys.sane() {
            return Err(StateError::Corrupt);
        }
        let cart = &mut fresh.sys.cart;
        if cart_state.ram.len() != cart.ram.len()
            || cart_state.ciram.len() != cart.ciram.len()
            || cart_state.chr_ram.len() != cart.chr.len() - cart.chr_ram_from
        {
            return Err(StateError::Corrupt);
        }
        // RAM a battery keeps that the state changes is written out as any change of the game's is.
        let kept = cart.battery_len();
        if cart_state.ram[..kept] != self.sys.cart.ram[..kept] {
            cart.ram_generation = self.sys.cart.ram_generation + 1;
        }
        cart.ram = cart_state.ram;
        cart.ciram = cart_state.ciram;
        cart.chr[cart.chr_ram_from..].copy_from_slice(&cart_state.chr_ram);
        cart.halve(cart.chr_ram_from);
        cart.mapper.set_board_state(board)?;
        fresh.sys.sync_ppu();
        fresh.sys.resync_apu();
        fresh.set_output_rate();
        fresh.sys.pads = self.sys.pads;
        fresh.sys.update_strobe();
        fresh.sys.ppu.take_picture(&mut self.sys.ppu);
        *self = fresh;
        self.sys.ppu.colour();
        Ok(())
    }

    /// The console the game runs in.
    pub fn region(&self) -> Region {
        if self.sys.pal() { Region::Pal } else { Region::Ntsc }
    }

    /// The disk's sides; 0 for a cartridge.
    pub fn disk_sides(&self) -> usize {
        self.sys.cart.mapper.fds().map_or(0, |f| f.side_count())
    }

    /// The side in the drive, or the one going in after a change; `None` with the disk out.
    pub fn disk_side(&self) -> Option<usize> {
        self.sys.cart.mapper.fds().and_then(|f| f.side_or_next())
    }

    /// Takes the disk out and, a second later, puts `side`, counted from 0, in; `None`, or a side
    /// the disk doesn't have, leaves it out.
    pub fn insert_disk_side(&mut self, side: Option<usize>) {
        if let Some(fds) = self.sys.cart.mapper.fds_mut() {
            fds.change_side(side);
        }
    }

    /// Presses the reset button.
    pub fn reset(&mut self) {
        self.cpu.reset();
        self.sys.reset();
    }

    /// Holds these buttons on the pad in `port`, 0 or 1, from now on, and no others.
    ///
    /// # Panics
    ///
    /// With another `port`.
    pub fn set_buttons(&mut self, port: usize, buttons: Buttons) {
        self.buttons[port] = buttons;
        self.sys.pads[port] = buttons.bits();
        self.sys.update_strobe();
    }

    /// Runs until the next frame is drawn, at the end of its visible lines.
    pub fn run_frame(&mut self) {
        self.sys.ppu.frame_done = false;
        let prg = self.sys.cart.prg.clone();
        while !self.sys.ppu.frame_done {
            self.run_some(&prg);
        }
        self.end_frame();
    }

    fn end_frame(&mut self) {
        // The PPU runs behind the CPU: bring it up to the end of the frame's last instruction.
        self.sys.run_ppu();
        self.sys.catch_up_apu();
        self.sys.hold_ram_cheats();
        self.sys.ppu.colour();
    }

    /// Runs the CPU's coming plain instructions, and the one after them.
    #[inline(always)]
    fn run_some(&mut self, prg: &[u8]) {
        plain::run(&mut self.cpu, &mut self.sys, prg);
        if !self.sys.ppu.frame_done {
            self.cpu.step(&mut self.sys);
        }
    }

    /// Turns on these cheats, and off any others.
    pub fn set_cheats(&mut self, codes: &[cheat::Code]) {
        self.cheats = codes.to_vec();
        self.sys.set_cheats(codes);
    }

    /// The last picture: [`WIDTH`] by [`HEIGHT`] pixels from the top left, 4 bytes each (red, green,
    /// blue and an alpha of 255).
    pub fn frame(&self) -> &[u8] {
        self.sys.ppu.rgba.as_flattened()
    }

    /// The lines a TV shows, as games are drawn for: [`WIDTH`] by [`VISIBLE_HEIGHT`] pixels, with
    /// [`OVERSCAN`] lines left out at the top and at the bottom.
    pub fn visible_frame(&self) -> &[u8] {
        &self.frame()[OVERSCAN * WIDTH * 4..(HEIGHT - OVERSCAN) * WIDTH * 4]
    }
}

#[cfg(test)]
mod region_tests {
    use super::*;

    /// An NROM game that spins with NMIs on, counting them in $00; byte 9 marks it PAL.
    fn rom(pal: bool) -> Vec<u8> {
        let mut rom = vec![0; 16 + 0x4000 + 0x2000];
        rom[..10].copy_from_slice(&[b'N', b'E', b'S', 0x1A, 1, 1, 0, 0, 0, pal as u8]);
        let prg = &mut rom[16..16 + 0x4000];
        // lda #$80, sta $2000, jmp *; NMI: inc $00, rti
        prg[..8].copy_from_slice(&[0xA9, 0x80, 0x8D, 0x00, 0x20, 0x4C, 0x05, 0xC0]);
        prg[0x10..0x13].copy_from_slice(&[0xE6, 0x00, 0x40]);
        prg[0x3FFA..].copy_from_slice(&[0x10, 0xC0, 0x00, 0xC0, 0x00, 0xC0]);
        rom
    }

    #[test]
    fn a_pal_console_runs_312_lines_at_50_hz() {
        for (pal, lines, hz) in [(false, 262, 60.0988), (true, 312, 50.0070)] {
            let mut nes = Nes::new(rom(pal), None, 48_000).unwrap();
            assert_eq!(nes.region() == Region::Pal, pal);
            assert!((nes.region().frame_rate() - hz).abs() < 0.001);
            for _ in 0..3 {
                nes.run_frame();
            }
            let (clock, nmis) = (nes.sys.clock, nes.sys.ram[0]);
            for _ in 0..100 {
                nes.run_frame();
            }
            assert_eq!(nes.sys.ram[0].wrapping_sub(nmis), 100);
            let dots = (nes.sys.clock - clock) as f64 / if pal { 5.0 } else { 4.0 };
            assert!((dots / 100.0 - 341.0 * lines as f64).abs() < 1.0, "{dots}");
        }
        let forced = Nes::with_region(rom(false), None, 48_000, Region::Pal).unwrap();
        assert_eq!(forced.region(), Region::Pal);
        assert_eq!(forced.fresh().region(), Region::Pal);
    }

    #[test]
    fn a_pal_picture_has_a_black_border() {
        for pal in [false, true] {
            let mut rom = rom(pal);
            // lda #$3F, sta $2006, lda #0, sta $2006, lda #$30, sta $2007, jmp *: a white backdrop.
            rom[16..16 + 20].copy_from_slice(&[
                0xA9, 0x3F, 0x8D, 0x06, 0x20, 0xA9, 0, 0x8D, 0x06, 0x20, 0xA9, 0x30, 0x8D, 0x07, 0x20, 0x4C, 0x0F, 0xC0, 0, 0,
            ]);
            let mut nes = Nes::new(rom.clone(), None, 48_000).unwrap();
            // Past the frame the PPU ignores its registers for, by looping the reset.
            for _ in 0..3 {
                nes.run_frame();
            }
            nes.reset();
            for _ in 0..3 {
                nes.run_frame();
            }
            let black = |x: usize, y: usize| nes.frame()[(y * WIDTH + x) * 4..][..3] == [0, 0, 0];
            for (x, y) in [(100, 0), (0, 100), (1, 100), (WIDTH - 2, 100), (WIDTH - 1, HEIGHT - 1)] {
                assert_eq!(black(x, y), pal, "{x},{y}");
            }
            for (x, y) in [(2, 1), (WIDTH - 3, 1), (2, HEIGHT - 1)] {
                assert!(!black(x, y), "{x},{y}");
            }
        }
    }

    /// A DMC playing through reads of a pad: the 2A03's DMA repeats the reads it halts and
    /// clocks the pad twice; the 2A07's never lands there.
    #[test]
    fn a_pal_dmc_leaves_the_pads_alone() {
        for pal in [false, true] {
            let mut rom = rom(pal);
            let code = [
                0xA9, 0x4F, 0x8D, 0x10, 0x40, // lda #$4F, sta $4010: loop, the fastest rate
                0xA9, 0x00, 0x8D, 0x12, 0x40, 0xA9, 0x01, 0x8D, 0x13, 0x40, // a 17-byte sample
                0xA9, 0x10, 0x8D, 0x15, 0x40, // lda #$10, sta $4015
                // loop: strobe the pad, then read it 8 times: a further read gives 1.
                0xA9, 0x01, 0x8D, 0x16, 0x40, 0xA9, 0x00, 0x8D, 0x16, 0x40, // 20
                0xA2, 0x08, // ldx #8
                0xAD, 0x16, 0x40, 0x4A, 0xB0, 0x06, // 32: lda $4016, lsr, bcs bad
                0xCA, 0xD0, 0xF7, // dex, bne 32
                0x4C, 0x14, 0xC0, // jmp loop
                0xE6, 0x10, 0x4C, 0x14, 0xC0, // 44: bad: inc $10, jmp loop
            ];
            rom[16..16 + code.len()].copy_from_slice(&code);
            let mut nes = Nes::new(rom.clone(), None, 48_000).unwrap();
            for _ in 0..60 {
                nes.run_frame();
            }
            assert_eq!(nes.sys.ram[0x10] == 0, pal, "{}", nes.sys.ram[0x10]);
        }
    }

    #[test]
    fn a_pal_state_takes_up_where_it_left() {
        let mut nes = Nes::new(rom(true), None, 48_000).unwrap();
        for _ in 0..5 {
            nes.run_frame();
        }
        let mut state = Vec::new();
        nes.save_state(&mut state);
        for _ in 0..5 {
            nes.run_frame();
        }
        let (frame, clock) = (nes.frame().to_vec(), nes.sys.clock);
        nes.load_state(&state).unwrap();
        for _ in 0..5 {
            nes.run_frame();
        }
        assert_eq!((nes.frame(), nes.sys.clock), (&frame[..], clock));
        let mut ntsc = Nes::with_region(rom(true), None, 48_000, Region::Ntsc).unwrap();
        assert_eq!(ntsc.load_state(&state), Err(StateError::Incompatible));
    }

    #[test]
    fn a_dumper_s_leftover_text_is_no_pal_flag() {
        let mut rom = rom(false);
        rom[7..16].copy_from_slice(b"DiskDude!");
        assert_eq!(Nes::new(rom.clone(), None, 48_000).unwrap().region(), Region::Ntsc);
    }
}
