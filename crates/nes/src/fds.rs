//! The Famicom Disk System: the RAM adapter's 32 KiB of PRG RAM, 8 KiB of CHR RAM and the BIOS,
//! its timer IRQ, the drive reading and writing a disk side as one long track, and its
//! wavetable sound. From the NESdev wiki's "Family Computer Disk System", "FDS disk format" and
//! "FDS audio" pages.

use intact_state::snapshot;

use crate::SaveError;
use crate::apu::MIX;
use crate::cart::{Mirroring, RomError};
use crate::fds_pitch::modulated_pitch;
use crate::mapper::{Banks, Sizes};

/// Bytes of a side in a .fds image: its blocks, without gaps or CRCs.
pub const SIDE: usize = 65500;
/// More sides than any game came on.
pub const MAX_SIDES: usize = 16;
/// The most a track grows to: far past what a side holds, whose blocks and gaps alike take room.
const MAX_TRACK: usize = 4 * SIDE;
/// Zeros before a side's first block, and between blocks, as a drive writes them.
const LEAD_IN: usize = 28300 / 8;
const GAP: usize = 976 / 8;
/// Master clocks the drive takes a byte.
const BYTE_CLOCKS: u16 = 1792;
/// CPU cycles a side stays out when the disk is turned over: the BIOS has to see it go.
const EJECTED: u32 = 1_789_773;

/// Whether `bytes`, a file or its first 16 bytes, is a disk image: a .fds file, with or without
/// fwNES's header.
pub fn is_disk(bytes: &[u8]) -> bool {
    bytes.starts_with(b"FDS\x1A") || bytes.get(1..15) == Some(b"*NINTENDO-HVC*")
}

/// How many sides fwNES's header says there are, where there is one that does.
pub fn said_sides(image: &[u8]) -> Option<usize> {
    let n = if image.starts_with(b"FDS\x1A") { *image.get(4)? as usize } else { 0 };
    (n > 0).then_some(n)
}

/// The sides of a .fds image, each `SIDE` bytes.
pub fn sides(image: &[u8]) -> Result<Vec<Vec<u8>>, RomError> {
    if !is_disk(image) {
        return Err(RomError::NotAnNesFile);
    }
    let said = said_sides(image);
    let body = if image.starts_with(b"FDS\x1A") { image.get(16..).unwrap_or(&[]) } else { image };
    let mut sides = body.as_chunks::<SIDE>().0;
    if sides.len() < said.unwrap_or(1) {
        return Err(RomError::Truncated);
    }
    sides = &sides[..said.unwrap_or(sides.len())];
    if sides.len() > MAX_SIDES || sides[0][1..15] != *b"*NINTENDO-HVC*" {
        return Err(RomError::NotAnNesFile);
    }
    Ok(sides.iter().map(|s| s.to_vec()).collect())
}

/// CRC-16/KERMIT, as the drive writes after each block, the gap's closing mark included.
fn crc(bytes: &[u8]) -> u16 {
    let mut crc = 0u16;
    for &b in bytes {
        crc ^= b as u16;
        for _ in 0..8 {
            crc = if crc & 1 != 0 { crc >> 1 ^ 0x8408 } else { crc >> 1 };
        }
    }
    crc
}

/// A block's length after its code byte, from its code and, for file data, the last header.
fn block_len(code: u8, last_size: usize) -> Option<usize> {
    match code {
        1 => Some(55),
        2 => Some(1),
        3 => Some(15),
        4 => Some(last_size),
        _ => None,
    }
}

/// A side as the head meets it: lead-in, then each block behind its gap's mark with its CRC.
fn track(side: &[u8]) -> Vec<u8> {
    let mut out = vec![0u8; LEAD_IN];
    let mut at = 0;
    let mut last_size = 0;
    while at < side.len() && out.len() < MAX_TRACK {
        let code = side[at];
        let Some(len) = block_len(code, last_size) else {
            break;
        };
        if at + 1 + len > side.len() {
            break;
        }
        let block = &side[at..at + 1 + len];
        if code == 3 {
            last_size = block[13] as usize | (block[14] as usize) << 8;
        }
        let start = out.len();
        out.push(0x80);
        out.extend_from_slice(block);
        let c = crc(&out[start..]);
        out.extend_from_slice(&c.to_le_bytes());
        out.extend(std::iter::repeat_n(0, GAP));
        at += 1 + len;
    }
    // The rest of the side, blank, as the head would run over it.
    let len = LEAD_IN + SIDE + SIDE / 8;
    if out.len() < len {
        out.resize(len, 0);
    }
    out
}

/// A track back as a .fds side: its blocks, without gaps or CRCs.
fn side_of(track: &[u8]) -> Vec<u8> {
    let mut out = Vec::with_capacity(SIDE);
    let mut at = 0;
    let mut last_size = 0;
    loop {
        while at < track.len() && track[at] != 0x80 {
            at += 1;
        }
        at += 1;
        let Some(&code) = track.get(at) else {
            break;
        };
        let Some(len) = block_len(code, last_size) else {
            break;
        };
        let Some(block) = track.get(at..at + 1 + len) else {
            break;
        };
        if code == 3 {
            last_size = block[13] as usize | (block[14] as usize) << 8;
        }
        if out.len() + block.len() > SIDE {
            break;
        }
        out.extend_from_slice(block);
        at += 1 + len + 2;
    }
    out.resize(SIDE, 0);
    out
}

/// The FDS's sound: a 64-step wavetable, a volume envelope, and a modulator bending its pitch.
#[derive(Clone, Debug, PartialEq, Eq)]
struct Sound {
    wave: [u8; 64],
    mod_table: [u8; 64],
    volume: u8,
    volume_env: u8,
    volume_timer: u32,
    mod_gain: u8,
    mod_env: u8,
    mod_timer: u32,
    pitch: u16,
    /// $4083's top bits: halt, envelopes off.
    wave_control: u8,
    wave_acc: u32,
    wave_pos: u8,
    mod_pitch: u16,
    mod_halt: bool,
    mod_acc: u16,
    mod_pos: u8,
    mod_counter: i8,
    /// $4089: wavetable writes (holding the output), master volume.
    master: u8,
    env_speed: u8,
    divider: u8,
    /// The last sample out, held while the wavetable is open for writes.
    out: u16,
    /// A one-pole low-pass, as the adapter's output has, in 1/4096 steps.
    filtered: i32,
}

impl Default for Sound {
    fn default() -> Self {
        Self {
            wave: [0; 64],
            mod_table: [0; 64],
            volume: 0,
            volume_env: 0,
            volume_timer: 0,
            mod_gain: 0,
            mod_env: 0,
            mod_timer: 0,
            pitch: 0,
            wave_control: 0,
            wave_acc: 0,
            wave_pos: 0,
            mod_pitch: 0,
            mod_halt: true,
            mod_acc: 0,
            mod_pos: 0,
            mod_counter: 0,
            master: 0,
            env_speed: 0xE8,
            divider: 0,
            out: 0,
            filtered: 0,
        }
    }
}

snapshot!(Sound {
    wave: [u8; 64],
    mod_table: [u8; 64],
    volume: u8,
    volume_env: u8,
    volume_timer: u32,
    mod_gain: u8,
    mod_env: u8,
    mod_timer: u32,
    pitch: u16,
    wave_control: u8,
    wave_acc: u32,
    wave_pos: u8,
    mod_pitch: u16,
    mod_halt: bool,
    mod_acc: u16,
    mod_pos: u8,
    mod_counter: i8,
    master: u8,
    env_speed: u8,
    divider: u8,
    out: u16,
    filtered: i32,
});

impl Sound {
    fn sane(&self) -> bool {
        self.wave.iter().all(|&level| level < 64)
            && self.mod_table.iter().all(|&step| step < 8)
            && self.volume < 64
            && self.mod_gain < 64
            && self.volume_timer < 1 << 24
            && self.mod_timer < 1 << 24
            && self.pitch < 0x1000
            && self.mod_pitch < 0x1000
            && self.mod_acc < 0x1000
            && self.wave_acc < 1 << 24
            && self.wave_pos < 64
            && self.mod_pos < 64
            && (-64..64).contains(&self.mod_counter)
            && self.divider < 16
            && self.out <= 63 * 32
            && (0..=63 * 32 << 12).contains(&self.filtered)
    }

    fn write(&mut self, addr: u16, value: u8) {
        match addr {
            0x4040..=0x407F => {
                if self.master & 0x80 != 0 {
                    self.wave[(addr & 0x3F) as usize] = value & 0x3F;
                }
            }
            0x4080 => {
                self.volume_env = value;
                if value & 0x80 != 0 {
                    self.volume = value & 0x3F;
                }
                self.volume_timer = 0;
            }
            0x4082 => self.pitch = (self.pitch & 0xF00) | value as u16,
            0x4083 => {
                self.pitch = (self.pitch & 0xFF) | (value as u16 & 15) << 8;
                self.wave_control = value;
                if value & 0x80 != 0 {
                    self.wave_acc = 0;
                    self.wave_pos = 0;
                }
            }
            0x4084 => {
                self.mod_env = value;
                if value & 0x80 != 0 {
                    self.mod_gain = value & 0x3F;
                }
                self.mod_timer = 0;
            }
            0x4085 => self.mod_counter = ((value & 0x7F) << 1) as i8 >> 1,
            0x4086 => self.mod_pitch = (self.mod_pitch & 0xF00) | value as u16,
            0x4087 => {
                self.mod_pitch = (self.mod_pitch & 0xFF) | (value as u16 & 15) << 8;
                self.mod_halt = value & 0x80 != 0;
                if self.mod_halt {
                    self.mod_acc = 0;
                }
            }
            0x4088 => {
                if self.mod_halt {
                    // Each entry fills two steps; writing moves the table on by them.
                    let at = (self.mod_pos & 0x3E) as usize;
                    self.mod_table[at] = value & 7;
                    self.mod_table[at + 1] = value & 7;
                    self.mod_pos = (self.mod_pos + 2) & 0x3F;
                }
            }
            0x4089 => self.master = value,
            0x408A => self.env_speed = value,
            _ => {}
        }
    }

    fn read(&self, addr: u16) -> Option<u8> {
        match addr {
            0x4040..=0x407F => Some(self.wave[(addr & 0x3F) as usize]),
            0x4090 => Some(self.volume | 0x40),
            0x4092 => Some(self.mod_gain | 0x40),
            _ => None,
        }
    }

    fn envelope(gain: &mut u8, control: u8, timer: &mut u32, period: u32) {
        if control & 0x80 != 0 {
            return;
        }
        *timer += 1;
        if *timer >= period {
            *timer = 0;
            if control & 0x40 != 0 {
                if *gain < 32 {
                    *gain += 1;
                }
            } else if *gain > 0 {
                *gain -= 1;
            }
        }
    }

    #[inline]
    fn tick(&mut self) {
        let envelopes = self.wave_control & 0xC0 == 0 && self.env_speed != 0;
        if envelopes {
            let speed = self.env_speed as u32 + 1;
            let volume_period = 8 * ((self.volume_env & 0x3F) as u32 + 1) * speed;
            let mod_period = 8 * ((self.mod_env & 0x3F) as u32 + 1) * speed;
            Self::envelope(&mut self.volume, self.volume_env, &mut self.volume_timer, volume_period);
            Self::envelope(&mut self.mod_gain, self.mod_env, &mut self.mod_timer, mod_period);
        }
        self.divider += 1;
        if self.divider < 16 {
            return;
        }
        self.divider = 0;
        if !self.mod_halt && self.mod_pitch != 0 {
            let sum = self.mod_acc + self.mod_pitch;
            self.mod_acc = sum & 0xFFF;
            if sum > 0xFFF {
                let step = self.mod_table[self.mod_pos as usize];
                self.mod_counter = match step {
                    4 => 0,
                    _ => {
                        let delta: i8 = [0, 1, 2, 4, 0, -4, -2, -1][step as usize];
                        // Seven bits, wrapping.
                        (((self.mod_counter as i16 + delta as i16) as i8) << 1) >> 1
                    }
                };
                self.mod_pos = (self.mod_pos + 1) & 0x3F;
            }
        }
        if self.wave_control & 0x80 == 0 && self.master & 0x80 == 0 {
            let pitch = self.modulated_pitch();
            self.wave_acc = (self.wave_acc + pitch) & 0xFF_FFFF;
            self.wave_pos = (self.wave_acc >> 18) as u8;
        }
        if self.master & 0x80 == 0 {
            let gain = self.volume.min(32) as u16;
            let level = self.wave[self.wave_pos as usize] as u16 * gain;
            self.out = match self.master & 3 {
                0 => level * 30,
                1 => level * 20,
                2 => level * 15,
                _ => level * 12,
            } / 30;
        }
    }

    /// The pitch the wave steps by, bent by the modulator unless it is halted.
    fn modulated_pitch(&self) -> u32 {
        let gain = if self.mod_halt { 0 } else { self.mod_gain };
        modulated_pitch(self.pitch, self.mod_counter, gain)
    }

    /// Run each CPU cycle: the adapter's low-pass, near 2 kHz.
    #[inline]
    fn filter(&mut self) {
        let target = (self.out as i32) << 12;
        self.filtered += (target - self.filtered) >> 7;
    }

    /// At its loudest the FDS is about 2.4 times an APU pulse.
    fn output(&self) -> f32 {
        const UNIT: f32 = 2.4 / (63.0 * 32.0);
        (self.filtered >> 12) as f32 * MIX.pulse[15] * UNIT
    }
}

#[derive(Clone, Debug, Default, PartialEq, Eq)]
pub struct Fds {
    /// Each side as a track; written to as the game saves, kept as a battery's RAM is.
    tracks: Vec<Vec<u8>>,
    /// Bumped by every write that changes a track.
    pub generation: u64,
    side: Option<u8>,
    /// The side to put in once the drive has seen the disk out.
    next_side: Option<u8>,
    eject_timer: u32,
    head: u32,
    byte_clock: u16,
    /// $4025.
    control: u8,
    io_enable: u8,
    read_latch: u8,
    write_latch: u8,
    transferred: bool,
    end_of_head: bool,
    /// Past a gap's mark, in a block.
    in_block: bool,
    crc: u16,
    /// CRC bytes left to write.
    crc_out: u8,
    timer_reload: u16,
    timer: u16,
    timer_control: u8,
    timer_irq: bool,
    sound: Sound,
}

snapshot!(Fds {
    side: Option<u8>,
    next_side: Option<u8>,
    eject_timer: u32,
    head: u32,
    byte_clock: u16,
    control: u8,
    io_enable: u8,
    read_latch: u8,
    write_latch: u8,
    transferred: bool,
    end_of_head: bool,
    in_block: bool,
    crc: u16,
    crc_out: u8,
    timer_reload: u16,
    timer: u16,
    timer_control: u8,
    timer_irq: bool,
    sound: Sound,
} skip { tracks, generation });

impl Fds {
    /// Whether a state's, with the disk back in it, could be a running console's.
    pub fn sane(&self) -> bool {
        [self.side, self.next_side]
            .iter()
            .flatten()
            .all(|&side| (side as usize) < self.tracks.len())
            && self.eject_timer <= EJECTED
            && self.head < 1 << 24
            && self.byte_clock < BYTE_CLOCKS
            && self.crc_out < 3
            && self.sound.sane()
    }

    pub fn new(sides: &[Vec<u8>]) -> Self {
        Self {
            tracks: sides.iter().map(|s| track(s)).collect(),
            side: Some(0),
            control: 0x26,
            ..Self::default()
        }
    }

    /// The disk taken back from a state: the tracks are the disk's, not the state's.
    pub fn keep_wiring(&mut self, old: &Self) {
        self.tracks = old.tracks.clone();
        self.generation = old.generation;
    }

    /// The adapter and drive as a state keeps them: the disk itself stays out.
    pub fn registers(&self) -> Self {
        Self {
            tracks: Vec::new(),
            generation: 0,
            sound: self.sound.clone(),
            ..*self
        }
    }

    /// The disk as `old` holds it, in its drive the same way, after a power cycle.
    pub fn carry_disk(&mut self, old: &Self) {
        self.tracks = old.tracks.clone();
        self.generation = old.generation;
        self.side = old.side;
        self.next_side = old.next_side;
        self.eject_timer = old.eject_timer;
    }

    pub fn side_count(&self) -> usize {
        self.tracks.len()
    }

    /// The side in the drive, or the one going in.
    pub fn side_or_next(&self) -> Option<usize> {
        self.side.or(self.next_side).map(|s| s as usize)
    }

    /// Takes the disk out, and puts `side` in once the drive has noticed.
    pub fn change_side(&mut self, side: Option<usize>) {
        self.side = None;
        self.next_side = side.filter(|&s| s < self.tracks.len()).map(|s| s as u8);
        self.eject_timer = if self.next_side.is_some() { EJECTED } else { 0 };
        self.end_of_head = true;
        self.in_block = false;
    }

    /// The disk as a .fds image without a header: every side as the game left it.
    pub fn image(&self) -> Vec<u8> {
        self.tracks.iter().flat_map(|t| side_of(t)).collect()
    }

    pub fn load_image(&mut self, image: &[u8]) -> Result<(), SaveError> {
        let sides = sides(image).map_err(|_| SaveError::WrongDisk)?;
        if sides.len() != self.tracks.len() {
            return Err(SaveError::WrongDisk);
        }
        self.tracks = sides.iter().map(|s| track(s)).collect();
        self.generation += 1;
        Ok(())
    }

    pub fn update(&self, b: &mut Banks, s: &Sizes) {
        // $6000-$DFFF: the 32 KiB of RAM; $E000: the BIOS.
        b.ram = 0;
        for slot in 0..3 {
            b.set_prg_ram(s, slot, slot + 1);
        }
        b.set_prg8(s, 3, 0);
        b.set_chr8(s, 0);
        b.mirror(if self.control & 8 != 0 {
            Mirroring::Horizontal
        } else {
            Mirroring::Vertical
        });
    }

    fn motor_on(&self) -> bool {
        self.control & 3 == 1
    }

    /// A write to $4020-$5FFF; `true` when the banks change.
    pub fn write(&mut self, addr: u16, value: u8) -> bool {
        match addr {
            0x4020 => self.timer_reload = (self.timer_reload & 0xFF00) | value as u16,
            0x4021 => self.timer_reload = (self.timer_reload & 0xFF) | (value as u16) << 8,
            0x4022 => {
                if self.io_enable & 1 != 0 {
                    self.timer_control = value;
                    if value & 2 != 0 {
                        self.timer = self.timer_reload;
                    } else {
                        self.timer_irq = false;
                    }
                }
            }
            0x4023 => {
                self.io_enable = value;
                if value & 1 == 0 {
                    self.timer_irq = false;
                    self.timer_control &= !2;
                    self.transferred = false;
                }
            }
            0x4024 | 0x4025 if self.io_enable & 1 == 0 => {}
            0x4024 => {
                self.write_latch = value;
                self.transferred = false;
            }
            0x4025 => {
                if value & 0x40 == 0 {
                    self.in_block = false;
                }
                if value & 2 != 0 {
                    // Transfer reset: the head goes back to the start of the side.
                    self.head = 0;
                    self.end_of_head = false;
                    self.in_block = false;
                }
                self.transferred = false;
                let mirroring = (self.control ^ value) & 8 != 0;
                self.control = value;
                return mirroring;
            }
            0x4040..=0x408A if self.io_enable & 2 != 0 => self.sound.write(addr, value),
            _ => {}
        }
        false
    }

    pub fn read(&mut self, addr: u16) -> Option<u8> {
        match addr {
            0x4030 => {
                let value = self.timer_irq as u8
                    | (self.transferred as u8) << 7
                    | (self.end_of_head as u8) << 6
                    | (self.control & 8);
                self.timer_irq = false;
                Some(value)
            }
            0x4031 => {
                self.transferred = false;
                Some(self.read_latch)
            }
            0x4032 => {
                let out = self.side.is_none();
                let ready = !out && self.motor_on() && !self.end_of_head;
                Some(0x40 | out as u8 | (!ready as u8) << 1 | (out as u8) << 2)
            }
            0x4033 => Some(0x80),
            0x4040..=0x409F => self.sound.read(addr),
            _ => None,
        }
    }

    #[inline]
    pub fn tick(&mut self) {
        if self.timer_control & 2 != 0 && self.io_enable & 1 != 0 {
            if self.timer == 0 {
                self.timer_irq = true;
                self.timer = self.timer_reload;
                if self.timer_control & 1 == 0 {
                    self.timer_control &= !2;
                }
            } else {
                self.timer -= 1;
            }
        }
        if self.eject_timer > 0 {
            self.eject_timer -= 1;
            if self.eject_timer == 0 {
                self.side = self.next_side.take();
                self.head = 0;
                self.end_of_head = false;
            }
        }
        self.byte_clock += 12;
        if self.byte_clock >= BYTE_CLOCKS {
            self.byte_clock -= BYTE_CLOCKS;
            self.byte();
        }
        if self.io_enable & 2 != 0 {
            self.sound.tick();
        }
        self.sound.filter();
    }

    /// The head passes a byte.
    fn byte(&mut self) {
        let Some(side) = self.side else {
            return;
        };
        if !self.motor_on() || self.end_of_head {
            return;
        }
        let track = &mut self.tracks[side as usize];
        let at = self.head as usize;
        if at >= track.len() {
            self.end_of_head = true;
            return;
        }
        self.head += 1;
        let reading = self.control & 4 != 0;
        let transfer = self.control & 0x40 != 0;
        if reading {
            let value = track[at];
            if !self.in_block {
                if transfer && value == 0x80 {
                    self.in_block = true;
                }
                return;
            }
            self.read_latch = value;
            self.transferred = true;
        } else {
            let value = if !transfer {
                self.crc = 0;
                self.crc_out = 0;
                0
            } else if self.control & 0x10 != 0 {
                // The CRC follows the block, low byte first.
                if self.crc_out == 0 {
                    self.crc_out = 2;
                }
                self.crc_out -= 1;
                if self.crc_out == 1 { self.crc as u8 } else { (self.crc >> 8) as u8 }
            } else {
                let v = self.write_latch;
                self.crc = crc_step(self.crc, v);
                v
            };
            if track[at] != value {
                track[at] = value;
                self.generation += 1;
            }
            // Writing, the adapter asks for each byte, the gap's too.
            self.transferred = true;
        }
    }

    pub fn irq(&self) -> bool {
        self.timer_irq || (self.transferred && self.control & 0x80 != 0)
    }

    pub fn audio(&self) -> f32 {
        self.sound.output()
    }
}

fn crc_step(crc: u16, byte: u8) -> u16 {
    let mut crc = crc ^ byte as u16;
    for _ in 0..8 {
        crc = if crc & 1 != 0 { crc >> 1 ^ 0x8408 } else { crc >> 1 };
    }
    crc
}

#[cfg(test)]
mod tests {
    use super::*;

    /// A side with the disk info, a file count of 1, and one 3-byte file.
    fn side() -> Vec<u8> {
        let mut s = vec![0u8; SIDE];
        s[0] = 1;
        s[1..15].copy_from_slice(b"*NINTENDO-HVC*");
        s[56] = 2;
        s[57] = 1;
        s[58] = 3;
        s[58 + 13] = 3;
        s[74] = 4;
        s[75..78].copy_from_slice(&[0xAA, 0xBB, 0xCC]);
        s
    }

    #[test]
    fn a_side_goes_to_a_track_and_back() {
        let s = side();
        let t = track(&s);
        assert_eq!(t[LEAD_IN], 0x80);
        assert_eq!(t[LEAD_IN + 1], 1);
        assert_eq!(side_of(&t), s);
    }

    #[test]
    fn the_crc_is_kermit() {
        assert_eq!(crc(b"123456789"), 0x2189);
    }

    #[test]
    fn the_drive_reads_a_block_after_its_mark() {
        let mut fds = Fds::new(&[side()]);
        fds.write(0x4023, 0x83);
        // Reset, then motor on in read mode, waiting for a block.
        fds.write(0x4025, 0x2E);
        fds.write(0x4025, 0x2D | 0x40);
        let mut got = Vec::new();
        for _ in 0..(LEAD_IN + 20) * 150 {
            fds.tick();
            if fds.transferred {
                got.push(fds.read(0x4031).unwrap());
            }
        }
        assert_eq!(&got[..15], &side()[..15]);
    }

    #[test]
    fn turning_the_disk_over_takes_it_out_a_while() {
        let mut fds = Fds::new(&[side(), side()]);
        fds.change_side(Some(1));
        assert_eq!(fds.read(0x4032).unwrap() & 1, 1);
        for _ in 0..EJECTED {
            fds.tick();
        }
        assert_eq!(fds.side, Some(1));
        assert_eq!(fds.read(0x4032).unwrap() & 1, 0);
    }

    /// A stand-in BIOS that reads the first 16 bytes of a side as the real one would.
    fn stub_bios() -> Vec<u8> {
        let mut bios = vec![0xEA; 0x2000];
        let code = [
            0x78, 0xD8, // sei, cld
            0xA9, 0x83, 0x8D, 0x23, 0x40, // disk and sound on
            0xA9, 0x2E, 0x8D, 0x25, 0x40, // head back to the start
            0xA9, 0x2D, 0x8D, 0x25, 0x40, // motor on, reading
            0xAD, 0x32, 0x40, 0x29, 0x02, 0xD0, 0xF9, // until ready
            0xA9, 0x6D, 0x8D, 0x25, 0x40, // look for a block
            0xA2, 0x00, // x = 0
            0xAD, 0x30, 0x40, 0x10, 0xFB, // until a byte
            0xAD, 0x31, 0x40, 0x9D, 0x00, 0x02, 0xE8, 0xE0, 0x10, 0xD0, 0xF0, // keep 16
            0x4C, 0x2F, 0xE0, // done
        ];
        bios[..code.len()].copy_from_slice(&code);
        bios[0x1FFA..].copy_from_slice(&[0x2F, 0xE0, 0x00, 0xE0, 0x2F, 0xE0]);
        bios
    }

    #[test]
    fn a_program_reads_the_disk_through_the_registers() {
        let mut image = b"FDS\x1A\x01".to_vec();
        image.resize(16, 0);
        image.extend(side());
        assert!(is_disk(&image));
        assert!(crate::Nes::new(image.clone(), None, 48_000).is_err());
        let mut nes =
            crate::Nes::new(image.clone(), crate::DiskBios::new(&stub_bios()), 48_000).unwrap();
        for _ in 0..10 {
            nes.run_frame();
        }
        let mut state = Vec::new();
        nes.save_state(&mut state);
        for _ in 0..30 {
            nes.run_frame();
        }
        assert_eq!(&nes.sys.ram[0x200..0x210], &side()[..16]);
        let ram = nes.sys.ram;
        nes.load_state(&state).unwrap();
        assert_eq!(nes.disk_sides(), 1);
        for _ in 0..30 {
            nes.run_frame();
        }
        assert_eq!(nes.sys.ram, ram);
        assert_eq!(nes.battery_save().unwrap(), side());
    }

    #[test]
    fn a_written_side_comes_back_in_the_image() {
        let mut fds = Fds::new(&[side()]);
        fds.write(0x4023, 0x83);
        fds.write(0x4025, 0x2E);
        // Write mode: zeros while bit 6 is off, then a mark and a block, then its CRC.
        fds.write(0x4025, 0x29);
        let mut bytes = vec![0u8; 3600];
        bytes.push(0x80);
        bytes.extend_from_slice(&side()[..56]);
        let mut i = 0;
        let mut crc_bytes = 0;
        let mut ticks = 0;
        while crc_bytes < 3 && ticks < 2_000_000 {
            ticks += 1;
            fds.tick();
            if !fds.transferred {
                continue;
            }
            fds.transferred = false;
            if i == 10 {
                fds.write(0x4025, 0x69);
            }
            if i < bytes.len() {
                fds.write(0x4024, bytes[i]);
                i += 1;
            } else {
                fds.write(0x4025, 0x79);
                crc_bytes += 1;
            }
        }
        let image = fds.image();
        assert_eq!(&image[..56], &side()[..56]);
        let track = &fds.tracks[0];
        let at = track.windows(2).position(|w| w == [0x80, 1]).unwrap();
        let c = crc(&track[at..at + 57]);
        assert_eq!(&track[at + 57..at + 59], &c.to_le_bytes());
    }

    #[test]
    fn the_wave_plays_at_its_pitch() {
        let mut fds = Fds::new(&[side()]);
        fds.write(0x4023, 0x83);
        fds.write(0x4089, 0x80);
        for i in 0..64 {
            fds.write(0x4040 + i, if i < 32 { 63 } else { 0 });
        }
        fds.write(0x4089, 0x00);
        fds.write(0x4080, 0x80 | 32);
        // 1789773 * 1000 / 2^22 ≈ 427 Hz.
        fds.write(0x4082, 1000u16 as u8);
        fds.write(0x4083, (1000u16 >> 8) as u8);
        let mut edges = 0;
        let mut high = false;
        for _ in 0..1_789_773 {
            fds.tick();
            let now = fds.sound.out > 0;
            if now && !high {
                edges += 1;
            }
            high = now;
        }
        assert!((420..=432).contains(&edges), "{edges}");
        assert!(fds.audio() >= 0.0);
    }

    #[test]
    fn a_state_takes_up_where_it_left() {
        use intact_state::Snapshot;
        let mut fds = Fds::new(&[side()]);
        fds.write(0x4023, 0x83);
        fds.write(0x4025, 0x2D | 0x40);
        for _ in 0..100_000 {
            fds.tick();
        }
        let mut out = Vec::new();
        fds.save_to(&mut out);
        let mut layout = String::new();
        Fds::layout(&mut layout);
        assert!(!layout.contains("tracks"));
        assert!(!out.is_empty());
    }

    #[test]
    fn a_save_fits_a_disk_of_as_many_sides() {
        let mut header = b"FDS\x1A\x02".to_vec();
        header.resize(16, 0);
        assert!(crate::save_fits(&header, 2 * SIDE));
        assert!(crate::save_fits(&header, 2 * SIDE + 16));
        assert!(!crate::save_fits(&header, SIDE));
        assert!(!crate::save_fits(&header, 0));
        let bare = &side()[..16];
        assert!(crate::save_fits(bare, SIDE) && !crate::save_fits(bare, SIDE + 1));
    }

    #[test]
    fn mapper_20_is_no_cartridge_s() {
        let mut rom = vec![0; 16 + 0x4000 + 0x2000];
        rom[..8].copy_from_slice(b"NES\x1A\x01\x01\x40\x10");
        assert!(matches!(crate::Nes::new(rom, None, 48_000), Err(RomError::UnsupportedMapper(20))));
    }

    #[test]
    fn a_state_leaves_the_disk_out() {
        let fds = Fds::new(&[side(), side()]);
        let registers = fds.registers();
        assert!(registers.tracks.is_empty());
        assert_eq!(registers.side, fds.side);
    }

    #[test]
    fn disk_registers_wait_for_the_disk_i_o_enable() {
        let mut fds = Fds::new(&[side()]);
        fds.write(0x4025, 0x2E | 8);
        assert_eq!(fds.control, 0x26);
        fds.write(0x4023, 1);
        fds.write(0x4025, 0x2E | 8);
        assert_eq!(fds.control, 0x2E | 8);
    }
}
