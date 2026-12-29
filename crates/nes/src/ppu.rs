//! The 2C02, dot by dot: the background and sprite fetches as the chip makes them, so boards that
//! watch the PPU's address bus see what they would on a console. From the NESdev wiki's "PPU
//! registers", "PPU rendering", "PPU scrolling", "PPU sprite evaluation" and "PPU frame timing"
//! pages.

use intact_state::snapshot;

use crate::cart::Cart;
use crate::line::{Colour, Drawn, Paint, Ranges, LINE_DOTS};

/// The picture's pixels across.
pub const WIDTH: usize = 256;
/// The picture's lines.
pub const HEIGHT: usize = 240;
pub const DOTS: u16 = 341;
/// Lines of an NTSC frame; a PAL one has 312.
pub const LINES: u16 = 262;
const VBLANK_LINE: u16 = 241;

/// PPU frames a bit of the I/O latch keeps its value without being driven, about 600 ms.
const DECAY_FRAMES: u64 = 36;
/// Dots from the PPU's view of a $2007 read to its buffer fill: the read ends a couple of
/// dots on, and the PPU's data state machine reads on its fourth dot after that.
const DATA_READ_DELAY: u64 = 4;
/// Dots from the PPU's view of the second $2006 write to v taking t.
const V_COPY_DELAY: u64 = 2;
/// Dots from a pixel's colour being picked to its leaving the chip.
const OUTPUT_DELAY: usize = 2;
/// The same on the 2C07, by what blargg's nmi_sync demo found on a PAL console: its line never
/// starts left of pixel 82. Where in the write that dot goes is not known.
const PAL_OUTPUT_DELAY: usize = 1;
/// The lines of the 2C07's vertical blank on which it refreshes OAM by itself, rendering or
/// not: from the 24th after the NMI.
const OAM_REFRESH: std::ops::Range<u16> = 265..311;
/// No OAM corruption pending.
const NO_CORRUPTION: u8 = 0xFF;

/// Each bit of a byte, most significant first, as the low bit of a byte of a u64, first in
/// the lowest: eight pixels' worth of one bitplane.
static SPREAD: [u64; 256] = {
    let mut t = [0u64; 256];
    let mut b = 0;
    while b < 256 {
        let mut i = 0;
        while i < 8 {
            if b >> (7 - i) & 1 != 0 {
                t[b] |= 1 << (8 * i);
            }
            i += 1;
        }
        b += 1;
    }
    t
};

#[derive(Clone)]
pub struct Ppu {
    pub(crate) ctrl: u8,
    pub(crate) mask: u8,
    /// PPUMASK's rendering bits reach the rest of the chip a dot after a write.
    pub(crate) render_on: bool,
    pub(crate) render_next: bool,
    /// Bits 5-7 of PPUSTATUS: overflow, sprite 0 hit and vertical blank.
    pub(crate) status: u8,
    pub(crate) oam_addr: u8,
    pub(crate) oam: [u8; 256],
    pub(crate) secondary: [u8; 32],
    pub(crate) v: u16,
    pub(crate) t: u16,
    pub(crate) fine_x: u8,
    w: bool,
    read_buffer: u8,
    /// The dot a $2007 read fills its buffer on.
    data_due: u64,
    /// The same for a second read made before the first's fill, on the very next CPU cycle.
    data_due_next: u64,
    /// What the rendering fetches last read off the bus.
    pub(crate) bus_value: u8,
    /// The $2007 read's memory read lands on this dot's fetch address latch.
    ale_clash: bool,
    /// The dot the second $2006 write's copy of t into v lands on.
    pub(crate) v_copy_due: u64,
    /// Where a mid-line rendering switch-off left secondary OAM's address, or NO_CORRUPTION.
    oam_corrupt_row: u8,
    pub(crate) palette: [u8; 32],
    /// What the CPU last put on or took off the PPU's data bus, and the frame each bit was last
    /// driven in, as undriven bits fade.
    latch: u8,
    latch_frames: [u64; 8],

    pub line: u16,
    pub dot: u16,
    pub frame: u64,
    /// Every dot since power-on, as boards time A12 by it.
    pub dots: u64,
    /// Sprite flags found this dot, which reach PPUSTATUS with the next.
    pub(crate) flags_due: u8,
    /// Set by a PPUSTATUS read the dot before vertical blank would begin.
    suppress_vblank: bool,
    skip_dot: bool,

    // The background fetches and shifters.
    pub(crate) nt: u8,
    pub(crate) at: u8,
    /// The attribute bits the attribute shifters take in, set at each reload.
    pub(crate) at_latch: u8,
    /// The pattern shifters take the fetched tile on the dot after this is set, which
    /// happens only with rendering on.
    pub(crate) reload_due: bool,
    pub(crate) pattern_lo: u8,
    pub(crate) pattern_hi: u8,
    pub(crate) shift_lo: u16,
    pub(crate) shift_hi: u16,
    pub(crate) shift_at_lo: u16,
    pub(crate) shift_at_hi: u16,

    // Sprite evaluation, cycle by cycle.
    /// Which byte of a sprite the search is on: 0 its Y, 1-3 the rest.
    pub(crate) eval_m: u8,
    /// The search has run off OAM's end.
    pub(crate) eval_done: bool,
    /// The OAM buffer: the byte the search or the fetch last read, which $2004 reads see.
    pub(crate) eval_latch: u8,
    pub(crate) sprite0_next: bool,
    /// Secondary OAM's address, and the flag its overflow raises, which stops it counting.
    pub(crate) oam2_addr: u8,
    pub(crate) oam2_full: bool,
    /// The sprite fetch's Y, tile and attributes as read out of secondary OAM.
    pub(crate) fetch_y: u8,
    pub(crate) fetch_tile: u8,
    pub(crate) fetch_attr: u8,

    // The eight sprite slots: a counter (loaded with X), the pattern shifters, attributes.
    /// Slots whose shifters still hold an opaque pixel.
    pub(crate) sprite_live: u8,
    /// The pixel each slot's count runs out on, for slots told to count down (on dot 340
    /// with rendering on; a pixel later after the skipped dot); 0 for expired slots, which
    /// shift out whenever the chip draws.
    pub(crate) sprite_due: [u16; 8],
    /// Live slots whose count has run out: they draw.
    pub(crate) sprite_drawing: u8,
    /// No waiting live slot runs out before this pixel.
    pub(crate) sprite_first_due: u16,
    /// The skipped dot moves the go signal to line 0's first pixel.
    pub(crate) sprite_go_late: bool,
    pub(crate) sprite0_line: bool,
    pub(crate) sprite_x: [u8; 8],
    pub(crate) sprite_attr: [u8; 8],
    /// Pattern shifters: low plane in the low byte, high plane in the high one.
    pub(crate) sprite_pattern: [u16; 8],

    /// The finished frame: palette entry in bits 0-5, emphasis in bits 6-8, greyscale in bit 9.
    pub pixels: Vec<u16>,
    /// The frame in its colours, and the lines that are still to come from `pixels`: those
    /// not drawn whole.
    pub(crate) rgba: Vec<Colour>,
    pub(crate) raw: [bool; HEIGHT],
    pub(crate) paint: Paint,
    pub(crate) drawn: Drawn,
    pub(crate) ranges: Ranges,
    /// The sprite search under way began at OAM's start.
    pub(crate) search_aligned: bool,
    /// Set when a frame's last visible line is done.
    pub frame_done: bool,
    /// The 2C07's timing: 312 lines, and no dot skipped on odd frames.
    pal: bool,
    pub(crate) pre_render: u16,
}

snapshot!(Ppu {
    ctrl: u8,
    mask: u8,
    render_on: bool,
    render_next: bool,
    status: u8,
    oam_addr: u8,
    oam: [u8; 256],
    secondary: [u8; 32],
    v: u16,
    t: u16,
    fine_x: u8,
    w: bool,
    read_buffer: u8,
    data_due: u64,
    data_due_next: u64,
    bus_value: u8,
    ale_clash: bool,
    v_copy_due: u64,
    oam_corrupt_row: u8,
    palette: [u8; 32],
    latch: u8,
    latch_frames: [u64; 8],
    line: u16,
    dot: u16,
    frame: u64,
    dots: u64,
    suppress_vblank: bool,
    flags_due: u8,
    skip_dot: bool,
    nt: u8,
    at: u8,
    at_latch: u8,
    reload_due: bool,
    pattern_lo: u8,
    pattern_hi: u8,
    shift_lo: u16,
    shift_hi: u16,
    shift_at_lo: u16,
    shift_at_hi: u16,
    eval_m: u8,
    eval_done: bool,
    eval_latch: u8,
    sprite0_next: bool,
    oam2_addr: u8,
    oam2_full: bool,
    fetch_y: u8,
    fetch_tile: u8,
    fetch_attr: u8,
    sprite_live: u8,
    sprite_due: [u16; 8],
    sprite_drawing: u8,
    sprite_first_due: u16,
    sprite_go_late: bool,
    sprite0_line: bool,
    sprite_x: [u8; 8],
    sprite_attr: [u8; 8],
    sprite_pattern: [u16; 8],
} skip { pixels, rgba, raw, paint, drawn, ranges, search_aligned, frame_done, pal, pre_render });

impl Default for Ppu {
    fn default() -> Self {
        Self::new()
    }
}

impl Ppu {
    /// Whether a state's could be a running console's.
    pub fn sane(&self) -> bool {
        let soon = self.dots.saturating_add(2 * DOTS as u64);
        self.line <= self.pre_render
            && self.dot < DOTS
            && self.dots < 1 << 56
            && self.frame <= self.dots
            && [self.data_due, self.data_due_next, self.v_copy_due].iter().all(|&due| due <= soon)
            && self.v < 0x8000
            && self.t < 0x8000
            && self.fine_x < 8
            && self.eval_m < 4
            && self.oam2_addr < 32
            && (self.oam_corrupt_row < 32 || self.oam_corrupt_row == NO_CORRUPTION)
            && self.palette.iter().all(|&colour| colour < 0x40)
    }

    /// A 2C07's timing in place of the 2C02's.
    pub fn set_pal(&mut self, pal: bool) {
        self.pal = pal;
        self.pre_render = if pal { 311 } else { LINES - 1 };
        let table = if pal { crate::palette::pal() } else { crate::palette::ntsc() };
        self.paint = Paint::new(&table);
    }

    pub fn new() -> Self {
        Self {
            ctrl: 0,
            mask: 0,
            render_on: false,
            render_next: false,
            status: 0,
            oam_addr: 0,
            oam: [0; 256],
            secondary: [0xFF; 32],
            v: 0,
            t: 0,
            fine_x: 0,
            w: false,
            read_buffer: 0,
            data_due: 0,
            data_due_next: 0,
            bus_value: 0,
            ale_clash: false,
            v_copy_due: 0,
            oam_corrupt_row: NO_CORRUPTION,
            palette: [0; 32],
            latch: 0,
            latch_frames: [0; 8],
            line: 0,
            dot: 0,
            frame: 0,
            dots: 0,
            suppress_vblank: false,
            flags_due: 0,
            skip_dot: false,
            nt: 0,
            at: 0,
            at_latch: 0,
            reload_due: false,
            pattern_lo: 0,
            pattern_hi: 0,
            shift_lo: 0,
            shift_hi: 0,
            shift_at_lo: 0,
            shift_at_hi: 0,
            eval_m: 0,
            eval_done: false,
            eval_latch: 0,
            sprite0_next: false,
            oam2_addr: 0,
            oam2_full: false,
            fetch_y: 0,
            fetch_tile: 0,
            fetch_attr: 0,
            sprite_live: 0,
            sprite_due: [0; 8],
            sprite_drawing: 0,
            sprite_first_due: u16::MAX,
            sprite_go_late: false,
            sprite0_line: false,
            sprite_x: [0; 8],
            sprite_attr: [0; 8],
            sprite_pattern: [0; 8],
            pixels: vec![0; WIDTH * HEIGHT],
            rgba: vec![[0, 0, 0, 255]; WIDTH * HEIGHT],
            raw: [true; HEIGHT],
            drawn: Drawn::new(),
            paint: Paint::new(&crate::palette::ntsc()),
            ranges: Ranges::new(),
            search_aligned: false,
            pal: false,
            pre_render: LINES - 1,
            frame_done: false,
        }
    }

    /// Colours the frame's lines that were not drawn whole.
    pub(crate) fn colour(&mut self) {
        let rows = self.rgba.chunks_exact_mut(WIDTH).zip(self.pixels.chunks_exact(WIDTH));
        for (((out, line), &raw), y) in rows.zip(&self.raw).zip(0..) {
            if raw {
                self.drawn.forget(y);
                for (px, &index) in out.iter_mut().zip(line) {
                    *px = self.paint.table[index as usize & 0x3FF];
                }
            }
        }
        if self.pal {
            // The 2C07's black border covers the top line and two pixels of each side.
            const BLACK: Colour = [0, 0, 0, 0xFF];
            self.rgba[..WIDTH].fill(BLACK);
            for row in self.rgba.chunks_exact_mut(WIDTH) {
                row[..2].fill(BLACK);
                row[WIDTH - 2..].fill(BLACK);
            }
        }
    }

    /// Takes over the picture another PPU has drawn.
    pub(crate) fn take_picture(&mut self, from: &mut Self) {
        self.pixels = std::mem::take(&mut from.pixels);
        self.rgba = std::mem::take(&mut from.rgba);
        self.raw = from.raw;
    }

    /// The sprite 0 hit and overflow flags as PPUSTATUS shows them.
    pub fn sprite_flags(&self) -> u8 {
        self.status & 0x60
    }

    /// Whether /NMI is pulled low.
    #[inline]
    pub fn nmi(&self) -> bool {
        self.status & self.ctrl & 0x80 != 0
    }

    /// Whether rendering is on as the chip's insides see it: a dot behind PPUMASK.
    fn rendering(&self) -> bool {
        self.render_on
    }

    fn rendering_line(&self) -> bool {
        self.line < 240 || self.line == self.pre_render
    }

    pub(crate) fn drive_latch(&mut self, value: u8, bits: u8) {
        self.latch = (self.latch & !bits) | (value & bits);
        for bit in 0..8 {
            if bits >> bit & 1 != 0 {
                self.latch_frames[bit] = self.frame;
            }
        }
    }

    fn faded_latch(&mut self) -> u8 {
        for bit in 0..8 {
            // About 600 ms: 36 frames at 60 Hz, 30 at 50.
            let decay = if self.pal { DECAY_FRAMES * 5 / 6 } else { DECAY_FRAMES };
            if self.frame.saturating_sub(self.latch_frames[bit]) > decay {
                self.latch &= !(1 << bit);
            }
        }
        self.latch
    }

    fn palette_index(addr: u16) -> usize {
        let i = (addr & 0x1F) as usize;
        if i & 0x13 == 0x10 { i & 0x0F } else { i }
    }

    pub fn read(&mut self, addr: u16) -> u8 {
        match addr & 7 {
            2 => {
                let mut status = self.status;
                if self.line == VBLANK_LINE && self.dot == 1 {
                    // Read just before the flag would go up: it reads clear and stays down.
                    self.suppress_vblank = true;
                    status &= !0x80;
                }
                let value = (status & 0xE0) | (self.faded_latch() & 0x1F);
                self.status &= !0x80;
                self.w = false;
                self.drive_latch(value, 0xE0);
                value
            }
            4 => {
                let value = if self.rendering() && self.line < 240 {
                    self.eval_latch
                } else {
                    let at = self.oam_addr.wrapping_add(self.refreshed());
                    let v = self.oam[at as usize];
                    if at & 3 == 2 { v & 0xE3 } else { v }
                };
                self.drive_latch(value, 0xFF);
                value
            }
            7 => {
                let addr = self.v & 0x3FFF;
                // The buffer fills and v steps on a few dots after the read ends, so a read on
                // the very next CPU cycle gets the old buffer again.
                let due = self.dots + DATA_READ_DELAY;
                if self.data_due == 0 {
                    self.data_due = due;
                } else {
                    self.data_due_next = due;
                }
                if addr >= 0x3F00 {
                    let p = self.palette[Self::palette_index(addr)] & self.grey_mask();
                    let value = (self.faded_latch() & 0xC0) | p;
                    self.drive_latch(value, 0x3F);
                    value
                } else {
                    self.drive_latch(self.read_buffer, 0xFF);
                    self.read_buffer
                }
            }
            _ => self.faded_latch(),
        }
    }

    pub fn write(&mut self, addr: u16, value: u8, cart: &mut Cart) {
        self.drive_latch(value, 0xFF);
        self.search_aligned &= !matches!(addr & 7, 3 | 4);
        match addr & 7 {
            reg @ (0 | 5 | 6) => self.write_scroll(reg, value),
            1 => {
                self.mask = value;
                self.recolour_last_pixels();
            }
            3 => self.oam_addr = value.wrapping_sub(self.refreshed()),
            4 => {
                if (self.rendering() && self.rendering_line()) || self.refreshing() {
                    // The PPU has OAM: the write is lost and the address moves on a sprite,
                    // its low bits cleared.
                    self.bump_oam_addr();
                } else {
                    let value = if self.oam_addr & 3 == 2 { value & 0xE3 } else { value };
                    self.ranges.stale();
                    self.oam[self.oam_addr as usize] = value;
                    self.oam_addr = self.oam_addr.wrapping_add(1);
                }
            }
            7 => {
                // A read-modify-write's read fills the buffer and steps v before its write.
                while self.data_due != 0 && !(self.rendering() && self.rendering_line()) {
                    self.fill_read_buffer(cart);
                }
                let addr = self.v & 0x3FFF;
                if addr >= 0x3F00 {
                    self.palette[Self::palette_index(addr)] = value & 0x3F;
                } else {
                    cart.ppu_write(addr, value, self.dots);
                }
                self.increment_v(cart);
            }
            _ => {}
        }
    }

    /// Whether nothing but the CPU's writes reaches OAM for `dots`.
    pub(crate) fn oam_free(&self, dots: u64) -> bool {
        let left = (self.pre_render as u64 * DOTS as u64)
            .saturating_sub(self.line as u64 * DOTS as u64 + self.dot as u64);
        !self.pal && (self.line >= VBLANK_LINE && dots < left
                || self.mask & 0x18 == 0 && !self.render_on && !self.render_next)
    }

    /// `write_oam` of each byte, while OAM is free.
    pub(crate) fn write_oams(&mut self, bytes: &[u8]) {
        self.search_aligned = false;
        for &value in bytes {
            self.write_oam_at(self.oam_addr, value);
            self.oam_addr = self.oam_addr.wrapping_add(1);
        }
    }

    pub fn write_oam(&mut self, value: u8) {
        self.search_aligned = false;
        if (self.rendering() && self.rendering_line()) || self.refreshing() {
            return self.bump_oam_addr();
        }
        self.write_oam_at(self.oam_addr, value);
        self.oam_addr = self.oam_addr.wrapping_add(1);
    }

    #[cold]
    fn bump_oam_addr(&mut self) {
        let moved = self.refreshed();
        let addr = self.oam_addr.wrapping_add(moved);
        self.oam_addr = (addr.wrapping_add(4) & 0xFC).wrapping_sub(moved);
    }

    /// Whether the 2C07 is refreshing OAM.
    fn refreshing(&self) -> bool {
        self.pal && OAM_REFRESH.contains(&self.line)
    }

    /// How far the refresh under way has moved OAMADDR, a byte each two dots: `oam_addr` takes
    /// it in only as the refresh ends.
    fn refreshed(&self) -> u8 {
        if self.refreshing() {
            (((self.line - OAM_REFRESH.start) * DOTS + self.dot) >> 1) as u8
        } else {
            0
        }
    }

    fn write_oam_at(&mut self, at: u8, value: u8) {
        self.ranges.stale();
        self.oam[at as usize] = if at & 3 == 2 { value & 0xE3 } else { value };
    }

    fn increment_v(&mut self, cart: &mut Cart) {
        if self.rendering() && self.rendering_line() {
            // Mid-render the access bumps both scroll counters at once.
            self.increment_x();
            self.increment_y();
        } else {
            self.v = self.v.wrapping_add(if self.ctrl & 4 != 0 { 32 } else { 1 }) & 0x7FFF;
            cart.mapper.ppu_address(self.v & 0x3FFF, self.dots);
        }
    }

    fn grey_mask(&self) -> u8 {
        if self.mask & 1 != 0 { 0x30 } else { 0x3F }
    }

    /// PPUMASK's greyscale and emphasis as a pixel of the frame carries them.
    #[inline]
    pub(crate) fn colour_mode(&self) -> u16 {
        (self.mask as u16 >> 5) << 6 | (self.mask as u16 & 1) << 9
    }

    /// Greyscale and emphasis act at the video output, which a pixel reaches after the dot
    /// that picks its colour: the last two picked still take a change (blargg's nmi_sync).
    fn recolour_last_pixels(&mut self) {
        if self.line < 240 {
            let mode = self.colour_mode();
            let delay = if self.pal { PAL_OUTPUT_DELAY } else { OUTPUT_DELAY };
            let row = self.line as usize * WIDTH;
            let end = self.dot as usize - (self.dot as usize).min(1);
            for x in end.saturating_sub(delay)..end.min(WIDTH) {
                let px = &mut self.pixels[row + x];
                *px = *px & 0x3F | mode;
            }
        }
    }

    pub(crate) fn increment_x(&mut self) {
        if self.v & 0x1F == 31 {
            self.v = (self.v & !0x1F) ^ 0x0400;
        } else {
            self.v += 1;
        }
    }

    pub(crate) fn increment_y(&mut self) {
        if self.v & 0x7000 != 0x7000 {
            self.v += 0x1000;
        } else {
            self.v &= !0x7000;
            let mut y = (self.v & 0x03E0) >> 5;
            if y == 29 {
                y = 0;
                self.v ^= 0x0800;
            } else if y == 31 {
                y = 0;
            } else {
                y += 1;
            }
            self.v = (self.v & !0x03E0) | (y << 5);
        }
    }

    pub(crate) fn sprite_height(&self) -> u16 {
        if self.ctrl & 0x20 != 0 { 16 } else { 8 }
    }

    fn in_range(&self, y: u8) -> bool {
        let row = self.line.wrapping_sub(y as u16);
        row < self.sprite_height()
    }

    /// Dots from the next one run to the one whose run changes what the CPU sees without
    /// reading the PPU: vertical blank's start (/NMI), the pre-render line's flag clear and
    /// the frame's last visible dot. Counted as if no dot were skipped.
    pub fn dots_to_event(&self) -> u64 {
        let total = DOTS as u64 * (self.pre_render as u64 + 1);
        let at = self.line as u64 * DOTS as u64 + self.dot as u64;
        let until = |line: u16, dot: u16| {
            let target = line as u64 * DOTS as u64 + dot as u64;
            if target >= at { target - at } else { target + total - at }
        };
        until(VBLANK_LINE, 1).min(until(self.pre_render, 1)).min(until(239, DOTS - 1))
    }

    /// Dots from the next one run that surely come before the last of `rises` of the fetches'
    /// A12 after a wait low, should nothing outside reach the PPU meanwhile: each line makes
    /// one at most, where its fetches go from one pattern table to the other. `low_since` is
    /// the dot A12 went low, if it is.
    pub(crate) fn dots_to_rise(&self, rises: u64, low_since: Option<u64>) -> u64 {
        // Tall sprites pick their tables one by one.
        if !self.steady_dark(DOTS as u64) || self.ctrl & 0x20 != 0 {
            return 0;
        }
        if !self.render_on {
            return u64::MAX;
        }
        let at = match (self.ctrl & 0x10 != 0, self.ctrl & 0x08 != 0) {
            (false, false) => return u64::MAX,
            (false, true) => 261,
            (true, false) => 325,
            (true, true) => return 0,
        };
        let (line, dot) = (self.line as u64, self.dot as u64);
        let to_first = if self.rendering_line() {
            // Rendering that came on among the high fetches rises on the next.
            let settled = low_since.is_none_or(|since| self.dots.wrapping_sub(since) < 9);
            match dot {
                0..=260 if at == 261 => at - dot,
                321.. if at == 261 && line + 1 != 240 => DOTS as u64 - dot + at,
                0..=256 if settled => at - dot,
                257..=324 if at == 325 => at - dot,
                _ => return 0,
            }
        } else {
            // On the pre-render line, whose first tile comes after a long wait.
            let first = if at == 261 { at } else { 5 };
            (self.pre_render as u64 - line) * DOTS as u64 + first - dot
        };
        // The odd frames' skipped dot brings them one nearer.
        (to_first + (rises - 1) * (DOTS as u64 - 21)).saturating_sub(2)
    }

    /// Runs `n` dots: as many `tick`s, with runs of dots that only repeat the same work done
    /// in bulk where nothing pending (a $2007 fill, a v copy, a PPUMASK change on its way, an
    /// OAM corruption) lands among them.
    pub fn run(&mut self, cart: &mut Cart, mut n: u64) {
        while n > 0 {
            let done = self.fast_span(cart, n);
            if done == 0 {
                self.tick(cart);
                n -= 1;
            } else {
                n -= done;
            }
        }
    }

    /// Whether the next `len` dots have no one-off work due.
    #[inline]
    fn steady(&self, len: u64) -> bool {
        self.steady_dark(len) && self.oam_corrupt_row == NO_CORRUPTION
    }

    /// Whether nothing is pending for the next line's dots but, maybe, v's copy of t.
    #[inline]
    pub(crate) fn steady_but_v(&self) -> bool {
        self.render_on == self.render_next
            && self.render_next == (self.mask & 0x18 != 0)
            && (self.data_due < self.dots || self.data_due >= self.dots + DOTS as u64)
            && !self.ale_clash
            && self.oam_corrupt_row == NO_CORRUPTION
    }

    /// For how many dots, from the next on, a write to the scroll can wait to be made: until
    /// the visible lines end, with rendering on and settled.
    pub(crate) fn writes_wait(&self) -> u64 {
        let ready = self.render_on
            && self.render_next
            && self.mask & 0x18 != 0
            && self.data_due < self.dots
            && self.rendering_line();
        if !ready {
            return 0;
        }
        // The pre-render line may skip a dot.
        let lines = if self.line == self.pre_render { 240 } else { 239 - self.line as u64 };
        (lines * DOTS as u64 + (DOTS - self.dot) as u64).saturating_sub(2)
    }

    /// Makes one of those writes, but for what it leaves on the registers' bus.
    #[inline(always)]
    pub(crate) fn write_scroll(&mut self, addr: u16, value: u8) {
        match addr {
            0 => {
                self.ctrl = value;
                self.t = (self.t & !0x0C00) | ((value as u16 & 3) << 10);
            }
            5 => {
                if !self.w {
                    self.t = (self.t & !0x001F) | (value as u16 >> 3);
                    self.fine_x = value & 7;
                } else {
                    self.t = (self.t & !0x73E0)
                        | ((value as u16 & 7) << 12)
                        | ((value as u16 >> 3) << 5);
                }
                self.w = !self.w;
            }
            _ => {
                if !self.w {
                    self.t = (self.t & 0x00FF) | ((value as u16 & 0x3F) << 8);
                } else {
                    self.t = (self.t & 0xFF00) | value as u16;
                    self.v_copy_due = self.dots + V_COPY_DELAY;
                }
                self.w = !self.w;
            }
        }
    }


    /// The same for dots that render nothing (outside the rendering lines, or rendering off),
    /// where a pending OAM corruption waits on.
    #[inline]
    fn steady_dark(&self, len: u64) -> bool {
        let clear = |due: u64| due < self.dots || due >= self.dots + len;
        self.render_on == self.render_next
            && self.render_next == (self.mask & 0x18 != 0)
            && clear(self.data_due)
            && clear(self.v_copy_due)
            && !self.ale_clash
    }

    /// Runs up to `n` dots in bulk from here, if they allow it; returns how many ran.
    #[inline]
    fn fast_span(&mut self, cart: &mut Cart, n: u64) -> u64 {
        let (line, dot) = (self.line, self.dot);
        if !self.rendering_line() {
            // Post-render and vertical blank: nothing happens but vertical blank's start.
            if (line == VBLANK_LINE && dot <= 1) || dot >= DOTS - 1 {
                return 0;
            }
            let len = n.min((DOTS - 1 - dot) as u64);
            if !self.steady_dark(len) {
                return 0;
            }
            self.status |= std::mem::take(&mut self.flags_due);
            self.dots += len;
            self.dot += len as u16;
            return len;
        }
        if !self.render_on {
            // Rendering off: the backdrop (or the palette entry v points at) on visible lines.
            if dot == 0 && line < 240 && n >= DOTS as u64 {
                let lines = (n / DOTS as u64).min(240 - line as u64);
                let len = lines * DOTS as u64;
                if self.steady_dark(len) && !self.sprite_go_late {
                    self.dark_lines(lines as u16);
                    return len;
                }
            }
            let end = match dot {
                2..=255 => 256,
                257..=337 => 338,
                _ => return 0,
            };
            let len = n.min((end - dot) as u64);
            if !self.steady_dark(len) {
                return 0;
            }
            self.status |= std::mem::take(&mut self.flags_due);
            if self.reload_due {
                // A reload the chip committed to still lands on the next tile's first dot.
                let first = (dot + 6) & !7 | 1;
                if (first as u64) < dot as u64 + len {
                    self.reload_due = false;
                    self.reload_shifters();
                }
            }
            if line < 240 && dot <= 255 {
                let color = self.dark_entry() as u16 | self.colour_mode();
                let at = line as usize * WIDTH + dot as usize - 1;
                self.raw[line as usize] = true;
                self.pixels[at..at + len as usize].fill(color);
            }
            self.dots += len;
            self.dot += len as u16;
            return len;
        }
        if dot == 0 && n >= LINE_DOTS && self.line_whole(cart) && self.steady(LINE_DOTS) {
            let lines = self.lines_whole(cart, n);
            let len = lines as u64 * DOTS as u64;
            if lines > 0 && self.steady(len) {
                self.whole_lines(cart, lines);
                return len;
            }
            self.whole_line(cart);
            return LINE_DOTS;
        }
        // Rendering on, a visible line's middle: whole tiles.
        if line < 240 && dot <= 249 && (dot & 7 == 1 || dot == 0) && !self.sprite_go_late {
            // Dot 0 idles, then the line's first tile.
            let lead = (dot == 0) as u64;
            if n < 8 + lead || !self.steady(8 + lead) {
                return 0;
            }
            if lead == 1 {
                self.status |= std::mem::take(&mut self.flags_due);
                self.dots += 1;
                self.dot = 1;
            }
            let mut done = lead;
            loop {
                self.visible_tile(cart);
                done += 8;
                if done + 8 > n || self.dot > 249 || !self.steady(8) {
                    break;
                }
            }
            return done;
        }
        // A visible line's tile from or up to its middle, as the CPU's syncs cut them.
        if line < 240 && (1..=256).contains(&dot) && !self.sprite_go_late {
            let len = n.min(8 - ((dot - 1) & 7) as u64);
            if self.steady(len) {
                self.tile_part(cart, len as u16);
                return len;
            }
            return 0;
        }
        // The line's last four dots: two nametable fetches, and the sprite slots start.
        if dot == 337 && line != self.pre_render && n >= 4 && self.steady(4) {
            self.line_end(cart);
            return 4;
        }
        // The sprite fetches, a slot (8 dots) at a time, and the next line's first two tiles.
        if dot >= 257 && dot <= 329 && (dot - 257) & 7 == 0 && n >= 8 && self.steady(8) {
            let mut done = 0;
            while done + 8 <= n && self.dot <= 329 {
                if self.dot <= 313 {
                    self.sprite_slot(cart);
                } else {
                    self.prefetch_tile(cart);
                }
                done += 8;
                if !self.steady(8) {
                    break;
                }
            }
            return done;
        }
        // Sprite fetches and the next line's first tiles, cut by a sync.
        if (257..=336).contains(&dot) {
            // To the slot's or tile's end, from where the whole ones run.
            let end = dot + (8 - ((dot - 257) & 7));
            let len = n.min((end - dot) as u64);
            if !self.steady(len) {
                return 0;
            }
            if dot <= 320 {
                self.sprite_dots(cart, len as u16);
            } else {
                self.prefetch_dots(cart, len as u16);
            }
            return len;
        }
        0
    }

    /// Whole visible lines with rendering off and nothing pending.
    fn dark_lines(&mut self, lines: u16) {
        self.status |= std::mem::take(&mut self.flags_due);
        if std::mem::take(&mut self.reload_due) {
            self.reload_shifters();
        }
        let colour = self.paint.table[(self.dark_entry() as u16 | self.colour_mode()) as usize & 0x3FF];
        let (from, to) = (self.line as usize, (self.line + lines) as usize);
        self.rgba[from * WIDTH..to * WIDTH].fill(colour);
        self.raw[from..to].fill(false);
        for line in from..to {
            self.drawn.forget(line);
        }
        self.sprite_timing(256);
        self.dots += lines as u64 * DOTS as u64;
        self.line += lines;
        if self.line == 240 {
            self.frame_done = true;
        }
    }

    /// The palette entry shown with rendering off: the backdrop, or the one v points at.
    #[inline]
    fn dark_entry(&self) -> u8 {
        let addr = self.v & 0x3FFF;
        self.palette[if addr >= 0x3F00 { Self::palette_index(addr) } else { 0 }]
    }

    /// One sprite slot's eight fetch dots (257 + 8i), rendering on and nothing pending: what
    /// eight `tick`s of `fetch_sprites` do, in one go.
    #[inline]
    fn sprite_slot(&mut self, cart: &mut Cart) {
        let (d0, line) = (self.dot, self.line);
        let i = ((d0 - 257) >> 3) as usize;
        let base = self.dots;
        self.status |= std::mem::take(&mut self.flags_due);
        self.oam_addr = 0;
        if d0 == 257 {
            cart.mapper.fetching_sprites(true);
            self.shift();
            if std::mem::take(&mut self.reload_due) {
                self.reload_shifters();
            }
            self.oam2_addr = 0;
        }
        // The pre-render line copies t's vertical bits into v on dots 280-304, which only the
        // nametable fetches here read.
        let pre = line == self.pre_render;
        let copy_v = |ppu: &mut Self, dot: u16| {
            if pre && (280..=304).contains(&dot) {
                ppu.v = (ppu.v & !0x7BE0) | (ppu.t & 0x7BE0);
            }
        };
        copy_v(self, d0);
        let y = self.secondary[self.oam2_addr as usize];
        if i == 0 {
            self.sprite0_line = self.sprite0_next;
        }
        self.fetch_y = y;
        self.oam2_step();
        self.fetch_nt(cart, 0x2000 | (self.v & 0x0FFF));
        if d0 == 257 {
            // The dot's nametable fetch still used v from before the reset.
            self.v = (self.v & !0x041F) | (self.t & 0x041F);
        }
        let tile = self.secondary[self.oam2_addr as usize];
        self.fetch_tile = tile;
        self.oam2_step();
        copy_v(self, d0 + 2);
        let attr = self.secondary[self.oam2_addr as usize];
        self.fetch_attr = attr;
        self.oam2_step();
        self.dots = base + 2;
        self.fetch_nt(cart, 0x2000 | (self.v & 0x0FFF));
        let x = self.secondary[self.oam2_addr as usize];
        self.sprite_x[i] = x;
        let height = self.sprite_height();
        // Only the line counter's low 8 bits take part: the pre-render line checks secondary
        // OAM's leftovers against line 5 (55 on the 2C07).
        let mut row = (line & 0xFF).wrapping_sub(y as u16);
        let real = row < height;
        if attr & 0x80 != 0 {
            row = (height - 1).wrapping_sub(row);
        }
        let addr = if height == 16 {
            let table = (tile as u16 & 1) << 12;
            let tile = (tile as u16 & 0xFE) + if row & 8 != 0 { 1 } else { 0 };
            table | tile << 4 | (row & 7)
        } else {
            ((self.ctrl as u16 & 0x08) << 9) | (tile as u16) << 4 | (row & 7)
        };
        self.dots = base + 4;
        let lo = self.fetch_chr(cart, addr);
        self.dots = base + 6;
        let hi = self.fetch_chr(cart, addr + 8);
        let (mut lo, mut hi) = if real { (lo, hi) } else { (0, 0) };
        if attr & 0x40 != 0 {
            lo = lo.reverse_bits();
            hi = hi.reverse_bits();
        }
        let pattern = (hi as u16) << 8 | lo as u16;
        self.sprite_pattern[i] = pattern;
        self.sprite_attr[i] = attr;
        if pattern != 0 {
            self.sprite_live |= 1 << i;
            self.sprite_drawing |= 1 << i;
        } else {
            self.sprite_live &= !(1 << i);
            self.sprite_drawing &= !(1 << i);
        }
        self.eval_latch = x;
        self.oam2_step();
        for dot in d0 + 3..d0 + 8 {
            copy_v(self, dot);
        }
        self.dots = base + 8;
        self.dot += 8;
    }

    /// Dots 337-340 of a line other than the pre-render one, rendering on and nothing
    /// pending, and on to the next line.
    pub(crate) fn line_end(&mut self, cart: &mut Cart) {
        self.status |= std::mem::take(&mut self.flags_due);
        self.shift();
        if std::mem::take(&mut self.reload_due) {
            self.reload_shifters();
        }
        let base = self.dots;
        self.fetch_nt(cart, 0x2000 | (self.v & 0x0FFF));
        self.oam2_full = false;
        self.dots = base + 2;
        self.fetch_nt(cart, 0x2000 | (self.v & 0x0FFF));
        self.sprite_go(0);
        self.dots = base + 4;
        self.dot = 0;
        self.line += 1;
        if self.line == 240 {
            self.frame_done = true;
        }
    }

    /// One of the next line's first two tiles (dots 321-328, 329-336), rendering on and
    /// nothing pending.
    #[inline]
    fn prefetch_tile(&mut self, cart: &mut Cart) {
        self.prefetch_dots(cart, 8);
    }

    /// `len` of dots 321-336, staying within them.
    fn prefetch_dots(&mut self, cart: &mut Cart, len: u16) {
        let d0 = self.dot;
        self.status |= std::mem::take(&mut self.flags_due);
        for dot in d0..d0 + len {
            if dot == 321 {
                cart.mapper.fetching_sprites(false);
            }
            self.eval_latch = self.secondary[self.oam2_addr as usize];
            if dot >= 322 {
                self.shift();
                if dot == 329 && std::mem::take(&mut self.reload_due) {
                    self.reload_shifters();
                }
            }
            if dot == 328 || dot == 336 {
                self.reload_due = true;
            }
            self.fetch_bg_steady(cart, dot);
            self.dots += 1;
        }
        self.dot += len;
    }

    /// `len` of dots 257-320, staying within them: the sprite fetches a dot at a time.
    fn sprite_dots(&mut self, cart: &mut Cart, len: u16) {
        let line = self.line;
        for dot in self.dot..self.dot + len {
            self.status |= std::mem::take(&mut self.flags_due);
            if dot == 257 {
                cart.mapper.fetching_sprites(true);
                self.shift();
                if std::mem::take(&mut self.reload_due) {
                    self.reload_shifters();
                }
            }
            if line == self.pre_render && (280..=304).contains(&dot) {
                self.v = (self.v & !0x7BE0) | (self.t & 0x7BE0);
            }
            self.oam_addr = 0;
            self.fetch_sprites(cart, line, dot);
            if dot == 257 {
                // The dot's nametable fetch still used v from before the reset.
                self.v = (self.v & !0x041F) | (self.t & 0x041F);
            }
            self.dots += 1;
        }
        self.dot += len;
    }

    /// The eight dots of a tile on a visible line, from its first (dot 8k+1, 9 <= dot <= 241),
    /// with rendering on and nothing pending: what eight `tick`s do there. The background
    /// shifters reload on the first dot and only shift after it, so the tile's eight pixels
    /// are eight neighbouring bits of what they hold then.
    #[inline]
    fn visible_tile(&mut self, cart: &mut Cart) {
        let d0 = self.dot;
        let x0 = d0 as usize - 1;
        self.status |= std::mem::take(&mut self.flags_due);
        // The line's first tile neither shifts nor reloads on its first dot, and PPUMASK can
        // hide either layer there.
        let first = d0 == 1;
        if !first {
            self.shift();
            if std::mem::take(&mut self.reload_due) {
                self.reload_shifters();
            }
        }
        let (lo, hi, alo, ahi) = (self.shift_lo, self.shift_hi, self.shift_at_lo, self.shift_at_hi);
        let show_bg = self.mask & 0x08 != 0 && !(first && self.mask & 0x02 == 0);
        let show_sprites = self.mask & 0x10 != 0 && !(first && self.mask & 0x04 == 0);
        // Sprites take part only if a slot is drawing or runs out within the tile.
        let sprites = self.sprite_drawing != 0 || self.sprite_first_due <= (x0 + 7) as u16;
        let mode = self.colour_mode();
        let row = self.line as usize * WIDTH;
        self.raw[self.line as usize] = true;
        // The tile's eight pixels, a byte each: the pattern bits, and the palette above them
        // where the pattern is opaque.
        let window = |reg: u16| SPREAD[(reg >> (8 - self.fine_x)) as u8 as usize];
        let (pixels, colours) = if show_bg {
            let bg = window(lo) | window(hi) << 1;
            let opaque = ((bg | bg >> 1) & 0x0101_0101_0101_0101) * 0xFF;
            (bg, bg | ((window(alo) | window(ahi) << 1) << 2) & opaque)
        } else {
            (0, 0)
        };
        let base = self.dots;
        if sprites {
            for i in 0..8u16 {
                let dot = d0 + i;
                if i > 0 {
                    self.status |= std::mem::take(&mut self.flags_due);
                }
                if dot == 63 || dot == 255 {
                    self.oam2_full = false;
                }
                let x = x0 + i as usize;
                let index = (colours >> (8 * i)) as u8 as usize;
                let bg = (pixels >> (8 * i)) as u8;
                let (sprite, sprite_attr) = self.sprite_pixel(x, bg, show_sprites);
                let entry = if sprite != 0 && (bg == 0 || sprite_attr & 0x20 == 0) {
                    self.palette[0x10 + ((sprite_attr & 3) as usize) * 4 + sprite as usize]
                } else {
                    self.palette[index]
                };
                self.pixels[row + x] = entry as u16 | mode;
                if d0 < 65 {
                    self.evaluate_sprites(dot);
                } else if i & 1 == 0 {
                    self.eval_latch = self.oam[self.oam_addr as usize];
                } else {
                    self.eval_even(dot);
                }
            }
        } else {
            let out = &mut self.pixels[row + x0..row + x0 + 8];
            for (i, px) in out.iter_mut().enumerate() {
                let index = (colours >> (8 * i)) as u8 as usize;
                *px = self.palette[index] as u16 | mode;
            }
            if d0 < 65 {
                // Secondary OAM's clear: every even dot writes $FF, and the buffer reads $FF.
                let first = (d0 as usize) >> 1;
                self.secondary[first..first + 4].fill(0xFF);
                self.eval_latch = 0xFF;
                if d0 == 57 {
                    self.search_aligned = self.oam_addr == 0;
                    self.oam2_full = false;
                    self.oam2_addr = 0;
                    self.eval_m = 0;
                    self.eval_done = false;
                }
            } else if self.eval_done {
                // Past OAM's end the search only reads, a sprite every other dot.
                self.status |= std::mem::take(&mut self.flags_due);
                self.oam_addr = self.oam_addr.wrapping_add(16);
                self.eval_latch = self.secondary[self.oam2_addr as usize];
                if d0 == 249 {
                    self.oam2_full = false;
                }
            } else {
                for k in 0..4u16 {
                    if d0 == 249 && k == 3 {
                        self.oam2_full = false;
                    }
                    self.status |= std::mem::take(&mut self.flags_due);
                    let addr = self.oam_addr;
                    let value = self.oam[addr as usize];
                    self.eval_latch = value;
                    let dot = d0 + 2 * k + 1;
                    if self.eval_m == 0
                        && !self.oam2_full
                        && !self.eval_done
                        && dot != 66
                        && !self.in_range(value)
                    {
                        // The common case: a Y out of range, written and skipped over.
                        self.secondary[self.oam2_addr as usize] = value;
                        self.eval_step((addr as u16 + 4) & !3);
                    } else {
                        self.eval_even(dot);
                    }
                }
            }
        }
        // The fetches, on the tile's dots 0, 2, 4 and 6, then x's increment on its last.
        self.nt = self.fetch_nt(cart, 0x2000 | (self.v & 0x0FFF));
        self.dots = base + 2;
        let addr = 0x23C0 | (self.v & 0x0C00) | ((self.v >> 4) & 0x38) | ((self.v >> 2) & 7);
        let byte = self.fetch_nt(cart, addr);
        let shift = ((self.v >> 4) & 4) | (self.v & 2);
        self.at = (byte >> shift) & 3;
        self.dots = base + 4;
        let addr = self.bg_pattern_addr();
        self.pattern_lo = self.fetch_chr(cart, addr);
        self.dots = base + 6;
        self.pattern_hi = self.fetch_chr(cart, addr + 8);
        self.increment_x();
        self.dots = base + 8;
        if d0 == 249 {
            self.increment_y();
            self.sprite_timing(256);
        }
        // Where the seven shifts after the reload leave the shifters.
        let latch_lo = if self.at_latch & 1 != 0 { 0x7F } else { 0 };
        let latch_hi = if self.at_latch & 2 != 0 { 0x7F } else { 0 };
        self.shift_lo = lo << 7;
        self.shift_hi = hi << 7 | 0x7F;
        self.shift_at_lo = alo << 7 | latch_lo;
        self.shift_at_hi = ahi << 7 | latch_hi;
        self.reload_due = true;
        self.dot += 8;
    }

    /// `len` dots of a visible line's tile from `dot` (1-256), staying within the tile,
    /// rendering on and nothing pending: what as many `tick`s do. The shifters only shift
    /// inside a tile after its first dot's reload, so its pixels are neighbouring bits of
    /// what they held then, which the low bits of what they hold now still show.
    fn tile_part(&mut self, cart: &mut Cart, len: u16) {
        let d = self.dot;
        let j0 = (d - 1) & 7;
        let j1 = j0 + len;
        let d0 = d - j0;
        let x0 = d0 as usize - 1;
        let first = d0 == 1;
        self.status |= std::mem::take(&mut self.flags_due);
        // The shifters as they were after the tile's first dot, and the shifts left to do.
        let (r, shifts) = if j0 == 0 {
            if !first {
                self.shift();
                if std::mem::take(&mut self.reload_due) {
                    self.reload_shifters();
                }
            }
            ([self.shift_lo, self.shift_hi, self.shift_at_lo, self.shift_at_hi], j1 - 1)
        } else {
            let k = j0 - 1;
            (
                [self.shift_lo >> k, self.shift_hi >> k, self.shift_at_lo >> k, self.shift_at_hi >> k],
                j1 - j0,
            )
        };
        let show_bg = self.mask & 0x08 != 0 && !(first && self.mask & 0x02 == 0);
        let show_sprites = self.mask & 0x10 != 0 && !(first && self.mask & 0x04 == 0);
        let sprites = self.sprite_drawing != 0 || self.sprite_first_due <= (d0 as usize + j1 as usize - 2) as u16;
        let mode = self.colour_mode();
        let row = self.line as usize * WIDTH;
        self.raw[self.line as usize] = true;
        let window = |reg: u16| SPREAD[(reg >> (8 - self.fine_x)) as u8 as usize];
        let (pixels, colours) = if show_bg {
            let bg = window(r[0]) | window(r[1]) << 1;
            let opaque = ((bg | bg >> 1) & 0x0101_0101_0101_0101) * 0xFF;
            (bg, bg | ((window(r[2]) | window(r[3]) << 1) << 2) & opaque)
        } else {
            (0, 0)
        };
        let base = self.dots;
        for i in j0..j1 {
            let dot = d0 + i;
            if i > j0 {
                self.status |= std::mem::take(&mut self.flags_due);
            }
            if dot == 63 || dot == 255 {
                self.oam2_full = false;
            }
            let x = x0 + i as usize;
            let index = (colours >> (8 * i)) as u8 as usize;
            let entry = if sprites {
                let bg = (pixels >> (8 * i)) as u8;
                let (sprite, sprite_attr) = self.sprite_pixel(x, bg, show_sprites);
                if sprite != 0 && (bg == 0 || sprite_attr & 0x20 == 0) {
                    self.palette[0x10 + ((sprite_attr & 3) as usize) * 4 + sprite as usize]
                } else {
                    self.palette[index]
                }
            } else {
                self.palette[index]
            };
            self.pixels[row + x] = entry as u16 | mode;
            self.evaluate_sprites(dot);
            self.dots = base + (i - j0) as u64;
            match i {
                0 => self.nt = self.fetch_nt(cart, 0x2000 | (self.v & 0x0FFF)),
                2 => {
                    let addr =
                        0x23C0 | (self.v & 0x0C00) | ((self.v >> 4) & 0x38) | ((self.v >> 2) & 7);
                    let byte = self.fetch_nt(cart, addr);
                    let shift = ((self.v >> 4) & 4) | (self.v & 2);
                    self.at = (byte >> shift) & 3;
                }
                4 => {
                    let addr = self.bg_pattern_addr();
                    self.pattern_lo = self.fetch_chr(cart, addr);
                }
                6 => {
                    let addr = self.bg_pattern_addr() + 8;
                    self.pattern_hi = self.fetch_chr(cart, addr);
                }
                7 => self.increment_x(),
                _ => {}
            }
        }
        self.dots = base + len as u64;
        // The shifts the tile's dots made, the low ones taking in what each shifter takes in.
        let fill = (1u16 << shifts) - 1;
        let latch_lo = if self.at_latch & 1 != 0 { fill } else { 0 };
        let latch_hi = if self.at_latch & 2 != 0 { fill } else { 0 };
        self.shift_lo <<= shifts;
        self.shift_hi = self.shift_hi << shifts | fill;
        self.shift_at_lo = self.shift_at_lo << shifts | latch_lo;
        self.shift_at_hi = self.shift_at_hi << shifts | latch_hi;
        self.dot += len;
        if j1 == 8 {
            self.reload_due = true;
            if d0 == 249 {
                self.increment_y();
                self.sprite_timing(256);
            }
        }
    }

    /// Runs one dot.
    #[inline]
    pub fn tick(&mut self, cart: &mut Cart) {
        let line = self.line;
        let dot = self.dot;
        self.status |= std::mem::take(&mut self.flags_due);
        if self.dots == self.data_due {
            self.fill_read_buffer(cart);
        }
        if self.rendering() && self.rendering_line() {
            if (dot == 0 && line == self.pre_render) || self.oam_corrupt_row != NO_CORRUPTION {
                self.start_oam(line, dot);
            }
            self.render_dot(cart, line, dot);
        } else if self.rendering_line() {
            if line < 240 && (1..=256).contains(&dot) {
                self.put_pixel(dot as usize - 1, self.dark_entry());
            }
            // A reload the chip committed to on the dot before still lands.
            if self.reload_due && dot & 7 == 1 {
                self.reload_due = false;
                self.reload_shifters();
            }
        }
        // A clash only meets a fetch on the dot it lands on.
        self.ale_clash = false;
        if self.dots == self.v_copy_due {
            self.copy_t_to_v(cart);
        }
        if matches!(dot, 1 | 256 | 340) && self.rendering_line() {
            self.sprite_timing(dot);
        }

        if dot == 1 {
            if line == VBLANK_LINE {
                if !self.suppress_vblank {
                    self.status |= 0x80;
                }
                self.suppress_vblank = false;
            } else if line == self.pre_render {
                self.status = 0;
            }
        }

        let was_on = self.render_on;
        self.render_on = self.render_next;
        self.render_next = self.mask & 0x18 != 0;
        self.dots += 1;
        self.dot += 1;
        if line == self.pre_render {
            // Odd frames skip the pre-render line's last dot, if rendering was on a dot before.
            if dot == 338 {
                // This reads PPUMASK a dot sooner than the rest of the chip.
                self.skip_dot = !self.pal && self.frame & 1 == 1 && self.render_next;
            } else if dot == 339 && self.skip_dot {
                self.dot += 1;
                self.sprite_go_late = true;
            }
        }
        if self.dot >= DOTS {
            self.dot = 0;
            self.line += 1;
            if self.line == 240 {
                self.frame_done = true;
            }
            if self.pal && self.line == OAM_REFRESH.end {
                self.oam_addr = self.oam_addr.wrapping_add((OAM_REFRESH.len() as u16 * DOTS >> 1) as u8);
            }
            if self.line > self.pre_render {
                self.line = 0;
                self.frame += 1;
            }
        }
        if was_on && !self.render_on && self.rendering_line() {
            self.seed_oam_corruption();
        }
    }

    /// Rendering switched off mid-line leaves secondary OAM's address where it was until
    /// rendering starts again.
    #[cold]
    fn seed_oam_corruption(&mut self) {
        self.oam_corrupt_row = match self.dot {
            // The clear steps the address every other dot.
            1..=64 => ((self.dot - 1) >> 1) as u8,
            // Mid-search the address rounds up to a sprite's start.
            65..=256 if self.oam2_full => 0,
            65..=256 => ((self.oam2_addr + 3) & !3) & 0x1F,
            _ => self.oam2_addr,
        };
    }

    /// Rendering's first dot. When it starts with the pre-render line, OAM's address changes
    /// from OAMADDR to secondary OAM's in the middle of an access, and the row it leaves is
    /// copied over the one it lands on (2C02C, E, G and H; the 2C07 does not). Switched on
    /// mid-screen that happens only in some alignments of the CPU and PPU: not in this one, as
    /// blargg's sprite_overflow 5.Emulator needs. From the NESdev wiki's Errata page;
    /// AccuracyCoin's notes have it on any first rendered dot, but it only tests a frame's start.
    /// The page's other cases, a row lost as rendering goes off or as $2003 is written, are also
    /// a matter of alignment, which changes with each power-on: left out.
    fn start_oam(&mut self, line: u16, dot: u16) {
        let left = std::mem::replace(&mut self.oam_corrupt_row, NO_CORRUPTION);
        if self.pal || dot != 0 || line != self.pre_render {
            return;
        }
        let to = if left == NO_CORRUPTION { self.oam2_addr & 0x1F } else { left } as usize;
        let from = self.oam_addr as usize >> 3;
        self.ranges.stale();
        self.oam.copy_within(from * 8..from * 8 + 8, to * 8);
        self.secondary[to] = self.secondary[from];
    }

    fn put_pixel(&mut self, x: usize, entry: u8) {
        let color = entry as u16 | self.colour_mode();
        self.raw[self.line as usize] = true;
        self.pixels[self.line as usize * WIDTH + x] = color;
    }

    #[inline]
    fn shift(&mut self) {
        // The low pattern shifter takes in zeros, the high one ones, the attribute ones the
        // attribute latch.
        self.shift_lo <<= 1;
        self.shift_hi = self.shift_hi << 1 | 1;
        self.shift_at_lo = self.shift_at_lo << 1 | (self.at_latch & 1) as u16;
        self.shift_at_hi = self.shift_at_hi << 1 | (self.at_latch >> 1) as u16;
    }

    /// A rendering fetch: the value read is what the bus carries on the next dot, which a
    /// $2007 read landing then takes into its buffer.
    #[inline]
    fn fetch(&mut self, cart: &mut Cart, addr: u16) -> u8 {
        if self.ale_clash {
            return self.fetch_clashed(cart, addr);
        }
        let value = cart.ppu_read(addr, self.dots);
        self.bus_value = value;
        value
    }

    /// Rendering fetches where no $2007 read clashes (the bulk paths): a nametable byte and a
    /// pattern byte.
    #[inline]
    fn fetch_nt(&mut self, cart: &mut Cart, addr: u16) -> u8 {
        let value = cart.fetch_nt(addr, self.dots);
        self.bus_value = value;
        value
    }

    #[inline]
    fn fetch_chr(&mut self, cart: &mut Cart, addr: u16) -> u8 {
        let value = cart.fetch_chr(addr, self.dots);
        self.bus_value = value;
        value
    }

    /// A $2007 read's memory read landing on a fetch's address-latch dot: the latch keeps
    /// the byte the bus last carried, so the fetch reads with that as its low byte, and the
    /// buffer takes the same byte.
    #[cold]
    fn fetch_clashed(&mut self, cart: &mut Cart, addr: u16) -> u8 {
        self.ale_clash = false;
        let addr = (addr & 0xFF00) | self.bus_value as u16;
        let value = cart.ppu_read(addr, self.dots);
        self.bus_value = value;
        self.read_buffer = value;
        value
    }

    #[inline]
    fn fetch_bg(&mut self, cart: &mut Cart, dot: u16) {
        match dot & 7 {
            1 => {
                self.nt = self.fetch(cart, 0x2000 | (self.v & 0x0FFF));
            }
            3 => {
                let addr = 0x23C0 | (self.v & 0x0C00) | ((self.v >> 4) & 0x38) | ((self.v >> 2) & 7);
                let byte = self.fetch(cart, addr);
                let shift = ((self.v >> 4) & 4) | (self.v & 2);
                self.at = (byte >> shift) & 3;
            }
            5 => {
                let addr = self.bg_pattern_addr();
                self.pattern_lo = self.fetch(cart, addr);
            }
            7 => {
                let addr = self.bg_pattern_addr() + 8;
                self.pattern_hi = self.fetch(cart, addr);
            }
            0 => self.increment_x(),
            _ => {}
        }
    }

    /// The same where no $2007 read clashes.
    #[inline]
    fn fetch_bg_steady(&mut self, cart: &mut Cart, dot: u16) {
        match dot & 7 {
            1 => {
                self.nt = self.fetch_nt(cart, 0x2000 | (self.v & 0x0FFF));
            }
            3 => {
                let addr = 0x23C0 | (self.v & 0x0C00) | ((self.v >> 4) & 0x38) | ((self.v >> 2) & 7);
                let byte = self.fetch_nt(cart, addr);
                let shift = ((self.v >> 4) & 4) | (self.v & 2);
                self.at = (byte >> shift) & 3;
            }
            5 => {
                let addr = self.bg_pattern_addr();
                self.pattern_lo = self.fetch_chr(cart, addr);
            }
            7 => {
                let addr = self.bg_pattern_addr() + 8;
                self.pattern_hi = self.fetch_chr(cart, addr);
            }
            0 => self.increment_x(),
            _ => {}
        }
    }

    #[inline]
    fn render_dot(&mut self, cart: &mut Cart, line: u16, dot: u16) {
        let visible = line < 240;
        if matches!(dot, 63 | 255 | 339) {
            self.oam2_full = false;
        }
        match dot {
            0 => {}
            1..=256 => {
                if dot >= 2 {
                    self.shift();
                    if dot & 7 == 1 && std::mem::take(&mut self.reload_due) {
                        self.reload_shifters();
                    }
                }
                if dot & 7 == 0 {
                    self.reload_due = true;
                }
                if visible {
                    self.render_pixel(dot as usize - 1);
                    self.evaluate_sprites(dot);
                } else if dot == 66 {
                    // The pre-render line's range checks come out false for the search.
                    self.sprite0_next = false;
                }
                self.fetch_bg(cart, dot);
                if dot == 256 {
                    self.increment_y();
                }
            }
            257..=320 => {
                if dot == 257 {
                    cart.mapper.fetching_sprites(true);
                    self.shift();
                    if std::mem::take(&mut self.reload_due) {
                        self.reload_shifters();
                    }
                }
                if line == self.pre_render && (280..=304).contains(&dot) {
                    self.v = (self.v & !0x7BE0) | (self.t & 0x7BE0);
                }
                self.oam_addr = 0;
                self.fetch_sprites(cart, line, dot);
                if dot == 257 {
                    // The dot's nametable fetch still used v from before the reset.
                    self.v = (self.v & !0x041F) | (self.t & 0x041F);
                }
            }
            321..=336 => {
                if dot == 321 {
                    cart.mapper.fetching_sprites(false);
                }
                self.eval_latch = self.secondary[self.oam2_addr as usize];
                if dot >= 322 {
                    self.shift();
                    if dot == 329 && std::mem::take(&mut self.reload_due) {
                        self.reload_shifters();
                    }
                }
                if dot == 328 || dot == 336 {
                    self.reload_due = true;
                }
                self.fetch_bg(cart, dot);
            }
            _ => {
                if dot == 337 {
                    self.shift();
                    if std::mem::take(&mut self.reload_due) {
                        self.reload_shifters();
                    }
                }
                if dot == 337 || dot == 339 {
                    self.fetch(cart, 0x2000 | (self.v & 0x0FFF));
                }
            }
        }
    }

    fn bg_pattern_addr(&self) -> u16 {
        ((self.ctrl as u16 & 0x10) << 8) | ((self.nt as u16) << 4) | (self.v >> 12)
    }

    fn reload_shifters(&mut self) {
        self.at_latch = self.at;
        self.shift_lo = (self.shift_lo & 0xFF00) | self.pattern_lo as u16;
        self.shift_hi = (self.shift_hi & 0xFF00) | self.pattern_hi as u16;
        self.shift_at_lo = (self.shift_at_lo & 0xFF00) | if self.at & 1 != 0 { 0xFF } else { 0 };
        self.shift_at_hi = (self.shift_at_hi & 0xFF00) | if self.at & 2 != 0 { 0xFF } else { 0 };
    }

    fn render_pixel(&mut self, x: usize) {
        let left = x < 8;
        let mut bg = 0u8;
        let mut bg_palette = 0u8;
        if self.mask & 0x08 != 0 && !(left && self.mask & 0x02 == 0) {
            let bit = 15 - self.fine_x as u16;
            bg = ((self.shift_lo >> bit) & 1) as u8 | (((self.shift_hi >> bit) & 1) as u8) << 1;
            bg_palette =
                ((self.shift_at_lo >> bit) & 1) as u8 | (((self.shift_at_hi >> bit) & 1) as u8) << 1;
        }
        let show = self.mask & 0x10 != 0 && !(left && self.mask & 0x04 == 0);
        let (sprite, sprite_attr) = self.sprite_pixel(x, bg, show);
        let entry = if sprite != 0 && (bg == 0 || sprite_attr & 0x20 == 0) {
            self.palette[0x10 + ((sprite_attr & 3) as usize) * 4 + sprite as usize]
        } else if bg != 0 {
            self.palette[(bg_palette as usize) * 4 + bg as usize]
        } else {
            self.palette[0]
        };
        self.put_pixel(x, entry);
    }

    /// The sprite slots' part of pixel `x`: the first opaque slot's pixel and attributes (when
    /// `show`), shifting the drawing slots and raising sprite 0 hit over an opaque `bg`.
    #[inline]
    fn sprite_pixel(&mut self, x: usize, bg: u8, show: bool) -> (u8, u8) {
        let mut sprite = 0u8;
        let mut sprite_attr = 0u8;
        if x as u16 >= self.sprite_first_due {
            self.sprite_expire(x as u16);
        }
        let mut drawing = self.sprite_drawing;
        while drawing != 0 {
            let i = drawing.trailing_zeros() as usize;
            drawing &= drawing - 1;
            // Expired: the slot draws its top bit, and shifts on the next dot (pixel 255's
            // shift would land outside the drawing dots).
            let pattern = self.sprite_pattern[i];
            let px = ((pattern >> 7) & 1 | (pattern >> 14) & 2) as u8;
            if x != 255 {
                self.sprite_pattern[i] = (pattern << 1) & 0xFEFE;
                if pattern & 0x7F7F == 0 {
                    self.sprite_live &= !(1 << i);
                    self.sprite_drawing &= !(1 << i);
                }
            }
            if px != 0 && sprite == 0 && show {
                if i == 0 && self.sprite0_line && bg != 0 && x != 255 {
                    self.flags_due |= 0x40;
                }
                sprite = px;
                sprite_attr = self.sprite_attr[i];
            }
        }
        (sprite, sprite_attr)
    }

    /// The $2007 read's own memory read, after which v steps on. While rendering, the fetches
    /// own the bus and the buffer takes whatever they read on this dot.
    #[cold]
    fn fill_read_buffer(&mut self, cart: &mut Cart) {
        self.data_due = std::mem::take(&mut self.data_due_next);
        if self.rendering() && self.rendering_line() {
            self.read_buffer = self.bus_value;
            // Odd dots latch a fetch's address.
            self.ale_clash = self.dot & 1 == 1;
        } else {
            // For a palette address, the nametable byte under the palette.
            let addr = self.v & 0x3FFF;
            let under = if addr >= 0x3F00 { addr - 0x1000 } else { addr };
            self.read_buffer = cart.ppu_read(under, self.dots);
            cart.mapper.data_read();
        }
        self.increment_v(cart);
    }

    /// The second $2006 write's copy of t into v, a couple of dots after the write.
    #[cold]
    fn copy_t_to_v(&mut self, cart: &mut Cart) {
        self.v_copy_due = 0;
        let old = self.v;
        self.v = self.t;
        if self.rendering() && self.rendering_line() {
            if self.dot & 7 == 2 {
                self.hybrid_fetch(cart, old);
            }
        } else {
            cart.mapper.ppu_address(self.v & 0x3FFF, self.dots);
        }
    }

    /// v changing between a nametable fetch's address latch and its read: the read takes
    /// its high byte from the new v and its low byte from the latch.
    #[cold]
    fn hybrid_fetch(&mut self, cart: &mut Cart, old: u16) {
        let latched = 0x2000 | (old & 0x0FFF);
        let addr = ((0x2000 | (self.v & 0x0FFF)) & 0xFF00) | (latched & 0xFF);
        match self.dot {
            2..=257 | 322..=337 => self.nt = self.fetch(cart, addr),
            _ => {}
        }
    }

    /// The sprite counters' line timing: the go signal on dot 340 (or line 0's first pixel
    /// after the skipped dot), and the line's end, by which every counter has run out.
    #[cold]
    fn sprite_timing(&mut self, dot: u16) {
        match dot {
            1 if self.sprite_go_late => {
                self.sprite_go_late = false;
                if self.rendering() {
                    self.sprite_go(1);
                }
            }
            // The counters count whether or not the chip draws.
            256 => {
                for i in 0..8 {
                    if self.sprite_due[i] != 0 {
                        self.sprite_x[i] = 0;
                        self.sprite_due[i] = 0;
                    }
                }
                self.sprite_drawing = self.sprite_live;
                self.sprite_first_due = u16::MAX;
            }
            340 if self.rendering() => self.sprite_go(0),
            _ => {}
        }
    }

    /// The signal that starts every slot counting down from its X.
    fn sprite_go(&mut self, start: u8) {
        for i in 0..8 {
            self.sprite_due[i] = start as u16 + self.sprite_x[i] as u16;
        }
        self.sprite_drawing = 0;
        self.sprite_first_due = 0;
    }

    /// Moves the live slots whose count has run out by pixel `x` over to drawing.
    #[cold]
    fn sprite_expire(&mut self, x: u16) {
        let mut first = u16::MAX;
        let mut waiting = self.sprite_live & !self.sprite_drawing;
        while waiting != 0 {
            let i = waiting.trailing_zeros() as usize;
            waiting &= waiting - 1;
            if self.sprite_due[i] <= x {
                self.sprite_drawing |= 1 << i;
            } else {
                first = first.min(self.sprite_due[i]);
            }
        }
        self.sprite_first_due = first;
    }

    /// Moves secondary OAM's address on, unless its overflow flag holds it.
    #[inline]
    fn oam2_step(&mut self) {
        if !self.oam2_full {
            self.oam2_addr = (self.oam2_addr + 1) & 31;
            self.oam2_full = self.oam2_addr == 0;
        }
    }

    /// Moves OAMADDR on by `by` during the search, which ends when it runs off OAM's end.
    #[inline]
    fn eval_step(&mut self, next: u16) {
        if next > 0xFF {
            self.eval_done = true;
        }
        self.oam_addr = next as u8;
    }

    /// Secondary OAM's clear on dots 1-64, then the search for the next line's sprites: a read
    /// of OAM at OAMADDR on each odd dot and a write to secondary OAM on each even one. The
    /// search moves OAMADDR itself, so a misaligned address stays misaligned until a byte read
    /// as Y or X is out of range; once secondary OAM is full the writes stop and the chip's
    /// buggy overflow check steps 5 at a time.
    pub(crate) fn evaluate_sprites(&mut self, dot: u16) {
        match dot {
            1..=64 => {
                if dot & 1 == 0 {
                    self.secondary[(dot as usize - 1) >> 1] = 0xFF;
                }
                self.eval_latch = 0xFF;
                if dot == 64 {
                    self.search_aligned = self.oam_addr == 0;
                    self.oam2_addr = 0;
                    self.eval_m = 0;
                    self.eval_done = false;
                }
            }
            65..=256 => {
                if dot & 1 == 1 {
                    self.eval_latch = self.oam[self.oam_addr as usize];
                    return;
                }
                self.eval_even(dot);
            }
            _ => {}
        }
    }

    /// The search's write half, on the even dots 66-256.
    #[inline]
    fn eval_even(&mut self, dot: u16) {
        {
            {
                let addr = self.oam_addr as u16;
                let value = self.eval_latch;
                if self.eval_done || self.oam2_full {
                    // Secondary OAM's write turns into a read, which the buffer shows.
                    self.eval_latch = self.secondary[self.oam2_addr as usize];
                }
                if self.eval_done {
                    // Past OAM's end the search goes on reading, a sprite at a time.
                    self.oam_addr = (addr + 4) as u8;
                    return;
                }
                if !self.oam2_full {
                    self.secondary[self.oam2_addr as usize] = value;
                    match self.eval_m {
                        0 => {
                            let in_range = self.in_range(value);
                            if dot == 66 {
                                // The first sprite looked at is sprite 0, whatever its index.
                                self.sprite0_next = in_range;
                            }
                            if in_range {
                                self.eval_m = 1;
                                self.oam2_step();
                                self.eval_step(addr + 1);
                            } else {
                                self.eval_step((addr + 4) & !3);
                            }
                        }
                        1 | 2 => {
                            self.eval_m += 1;
                            self.oam2_step();
                            self.eval_step(addr + 1);
                        }
                        _ => {
                            // X goes through the same range check: out of range realigns.
                            self.eval_m = 0;
                            self.oam2_step();
                            let in_range = self.in_range(value);
                            self.eval_step(if in_range { addr + 1 } else { (addr + 1) & !3 });
                        }
                    }
                } else {
                    match self.eval_m {
                        0 => {
                            if self.in_range(value) {
                                self.flags_due |= 0x20;
                                self.eval_m = 1;
                                self.eval_step(addr + 1);
                            } else {
                                // The hardware bug: the byte index moves on with the sprite,
                                // wrapping within it.
                                self.eval_step(((addr & !3) + 4) | ((addr + 1) & 3));
                            }
                        }
                        1 | 2 => {
                            self.eval_m += 1;
                            self.eval_step(addr + 1);
                        }
                        _ => {
                            self.eval_m = 0;
                            let in_range = self.in_range(value);
                            self.eval_step(if in_range { addr + 1 } else { (addr + 1) & !3 });
                            self.eval_done = true;
                        }
                    }
                }
            }
        }
    }

    /// The fetch reads each slot's Y, tile, attributes and X out of secondary OAM, stepping
    /// its address after the first three and after the slot's last dot, then the slot's
    /// pattern bytes. A slot whose Y is out of range for this line loads transparent.
    fn fetch_sprites(&mut self, cart: &mut Cart, line: u16, dot: u16) {
        if dot == 257 {
            self.oam2_addr = 0;
        }
        let i = ((dot - 257) >> 3) as usize;
        let phase = (dot - 257) & 7;
        let byte = self.secondary[self.oam2_addr as usize];
        self.eval_latch = byte;
        match phase {
            0 => {
                if i == 0 {
                    self.sprite0_line = self.sprite0_next;
                }
                self.fetch_y = byte;
                self.oam2_step();
                self.fetch(cart, 0x2000 | (self.v & 0x0FFF));
            }
            1 => {
                self.fetch_tile = byte;
                self.oam2_step();
            }
            2 => {
                self.fetch_attr = byte;
                self.oam2_step();
                self.fetch(cart, 0x2000 | (self.v & 0x0FFF));
            }
            3 => self.sprite_x[i] = byte,
            4 | 6 => {
                let (y, tile, attr) = (self.fetch_y, self.fetch_tile, self.fetch_attr);
                let height = self.sprite_height();
                // Only the line counter's low 8 bits take part: the pre-render line checks
                // secondary OAM's leftovers against line 5 (55 on the 2C07).
                let mut row = (line & 0xFF).wrapping_sub(y as u16);
                let real = row < height;
                if attr & 0x80 != 0 {
                    row = (height - 1).wrapping_sub(row);
                }
                let addr = if height == 16 {
                    let table = (tile as u16 & 1) << 12;
                    let tile = (tile as u16 & 0xFE) + if row & 8 != 0 { 1 } else { 0 };
                    table | tile << 4 | (row & 7)
                } else {
                    ((self.ctrl as u16 & 0x08) << 9) | (tile as u16) << 4 | (row & 7)
                };
                let mut data = self.fetch(cart, addr + if phase == 6 { 8 } else { 0 });
                if !real {
                    data = 0;
                }
                if attr & 0x40 != 0 {
                    data = data.reverse_bits();
                }
                if phase == 4 {
                    self.sprite_pattern[i] = (self.sprite_pattern[i] & 0xFF00) | data as u16;
                } else {
                    self.sprite_pattern[i] = (self.sprite_pattern[i] & 0xFF) | (data as u16) << 8;
                    self.sprite_attr[i] = attr;
                    if self.sprite_pattern[i] != 0 {
                        self.sprite_live |= 1 << i;
                        self.sprite_drawing |= 1 << i;
                    } else {
                        self.sprite_live &= !(1 << i);
                        self.sprite_drawing &= !(1 << i);
                    }
                }
            }
            7 => self.oam2_step(),
            _ => {}
        }
    }
}

#[cfg(test)]
mod oam_buffer_tests {
    use super::*;
    use crate::accuracy_coin::{BUFFER_EIGHT, BUFFER_FEW, OAM_EIGHT};

    /// A cartridge with nothing in it.
    fn blank() -> Cart {
        let mut rom = vec![0; 16 + 0x4000 + 0x2000];
        rom[..6].copy_from_slice(b"NES\x1A\x01\x01");
        Cart::new(&rom).unwrap()
    }

    /// The OAM buffer, as $2004 reads it, on each dot of line $80 with this OAM: AccuracyCoin's
    /// $2004 stress test answer keys.
    fn buffer_line(oam: [u8; 256]) -> Vec<u8> {
        let mut cart = blank();
        let mut ppu = Ppu::new();
        ppu.oam = oam;
        ppu.mask = 0x18;
        ppu.render_on = true;
        ppu.line = 0x7F;
        ppu.dot = 0;
        while ppu.line != 0x80 {
            ppu.tick(&mut cart);
        }
        let mut out = Vec::new();
        for _ in 0..341 {
            ppu.tick(&mut cart);
            out.push(ppu.eval_latch);
        }
        out
    }

    fn compare(got: &[u8], want: &[u8]) {
        let bad: Vec<String> = (0..341).filter(|&d| got[d] != want[d]).map(|d| format!("dot {d}: {:02X} want {:02X}", got[d], want[d])).collect();
        assert!(bad.is_empty(), "{}", bad.join("\n"));
    }

    /// OAM after rendering starts at `line` with OAMADDR $12, having gone off with secondary
    /// OAM's address at `left`.
    fn oam_after_start(line: u16, left: u8, pal: bool) -> [u8; 256] {
        let mut cart = blank();
        let mut ppu = Ppu::new();
        ppu.pal = pal;
        ppu.oam = std::array::from_fn(|i| i as u8);
        ppu.oam_addr = 0x12;
        ppu.oam_corrupt_row = left;
        ppu.mask = 0x18;
        ppu.render_on = true;
        ppu.render_next = true;
        ppu.line = line;
        ppu.tick(&mut cart);
        ppu.tick(&mut cart);
        ppu.oam
    }

    #[test]
    fn rendering_starting_with_the_frame_copies_oamaddr_s_row() {
        let whole: [u8; 256] = std::array::from_fn(|i| i as u8);
        let copied = |to: usize| {
            let mut oam = whole;
            oam.copy_within(0x10..0x18, to * 8);
            oam
        };
        assert_eq!(oam_after_start(261, NO_CORRUPTION, false), copied(0));
        assert_eq!(oam_after_start(261, 5, false), copied(5));
        assert_eq!(oam_after_start(100, 5, false), whole, "mid-screen");
        assert_eq!(oam_after_start(261, 5, true), whole, "a 2C07");
    }

    /// Which row the next frame's start will overwrite, by the dot rendering went off on: as the
    /// NESdev wiki has it measured, one past row 0 through the clear and the sprite fetches,
    /// none in the line's last dots.
    #[test]
    fn rendering_going_off_mid_line_picks_the_row_to_lose() {
        let mut cart = blank();
        let mut left_at = |dot: u16| {
            let mut ppu = Ppu::new();
            ppu.oam = [0xF0; 256];
            ppu.mask = 0x18;
            ppu.render_on = true;
            ppu.render_next = true;
            ppu.line = 99;
            ppu.dot = 0;
            while (ppu.line, ppu.dot) != (100, dot) {
                ppu.tick(&mut cart);
            }
            ppu.write(1, 0, &mut cart);
            while ppu.render_on {
                ppu.tick(&mut cart);
            }
            (ppu.dot, ppu.oam_corrupt_row)
        };
        let rows: Vec<(u16, u8)> = (0..338).map(&mut left_at).collect();
        for &(dot, row) in &rows {
            match dot {
                3..=64 => assert_eq!(row as u16, (dot - 1) / 2, "dot {dot}"),
                // Each sprite's fetches step through its 4 bytes and stay on the next's first.
                260..=318 => assert!((1..32).contains(&row) && row as u16 / 4 <= (dot - 257) / 8 + 1, "dot {dot}: {row}"),
                321..=340 => assert_eq!(row, 0, "dot {dot}"),
                _ => {}
            }
        }
    }

    #[test]
    fn the_2c07_keeps_oam_to_itself_late_in_vertical_blank() {
        let mut cart = blank();
        for (pal, line, open) in [
            (true, 264, true),
            (true, 265, false),
            (true, 310, false),
            (true, 311, true),
            (false, 250, true),
        ] {
            let mut ppu = Ppu::new();
            ppu.pal = pal;
            ppu.pre_render = if pal { 311 } else { 261 };
            ppu.line = line;
            ppu.dot = 0;
            ppu.write_oam(0x55);
            ppu.write(4, 0x55, &mut cart);
            assert_eq!(ppu.oam.contains(&0x55), open, "line {line}");
        }
        let mut ppu = Ppu::new();
        ppu.pal = true;
        ppu.pre_render = 311;
        ppu.oam = std::array::from_fn(|i| i as u8);
        ppu.line = 264;
        ppu.dot = 340;
        ppu.tick(&mut cart);
        ppu.write(3, 0x40, &mut cart);
        for dot in 0..8 {
            assert_eq!(ppu.read(4), (0x40 + dot / 2) & if dot / 2 == 2 { 0xE3 } else { 0xFF });
            ppu.tick(&mut cart);
        }
        while ppu.line != 311 {
            ppu.tick(&mut cart);
        }
        assert_eq!(ppu.oam_addr, (0x40 + 46 * 341 / 2) as u8);
    }

    #[test]
    fn fewer_than_eight_in_range() {
        let mut oam = [0; 256];
        for (i, b) in oam.iter_mut().enumerate() {
            *b = if i & 3 == 2 { (255 - i as u8) & 0xE3 } else { 255 - i as u8 };
        }
        compare(&buffer_line(oam), &BUFFER_FEW);
    }

    #[test]
    fn eight_in_range() {
        let mut oam = [0; 256];
        for (i, b) in oam.iter_mut().enumerate() {
            let v = if i < 32 { OAM_EIGHT[i] } else { i as u8 - 32 };
            *b = if i & 3 == 2 { v & 0xE3 } else { v };
        }
        compare(&buffer_line(oam), &BUFFER_EIGHT);
    }
}
