//! A visible line in one go: what [`Ppu::run`]'s dots do from dot 0 to dot 336 when nothing
//! from outside reaches the PPU among them, its pixels coloured straight away.

use crate::cart::Cart;
use crate::ppu::{Ppu, DOTS, WIDTH};

/// The dots of [`Ppu::whole_line`].
pub(crate) const LINE_DOTS: u64 = 337;

/// A pixel as the frame holds it, RGBA8.
pub(crate) type Colour = [u8; 4];

/// The frame's colours for the palette as it stands: each entry's, and for each palette
/// those of every four pixels in a row that its tiles can have.
#[derive(Clone)]
pub(crate) struct Paint {
    /// The colour of each of `Ppu::pixels`' values.
    pub table: Box<[Colour; 1024]>,
    palette: [u8; 32],
    mode: u16,
    /// Counts the changes of the two.
    version: u64,
    entries: [Colour; 32],
    /// By the palette (the sprites' from 4 on), then the four pixels' high bits, then their
    /// low ones.
    fours: Box<[[[Colour; 4]; 256]; 8]>,
}

impl Paint {
    pub fn new(table: &[Colour]) -> Self {
        let mut paint = Self {
            table: Box::new(table.try_into().expect("1024 colours")),
            palette: [0; 32],
            // No mode's: the first line builds the rest.
            mode: u16::MAX,
            version: 0,
            entries: [[0; 4]; 32],
            fours: Box::new([[[[0; 4]; 4]; 256]; 8]),
        };
        paint.set(&[0; 32], 0);
        paint
    }

    #[inline(always)]
    fn ready(&mut self, palette: &[u8; 32], mode: u16) {
        if self.palette != *palette || self.mode != mode {
            self.set(palette, mode);
        }
    }

    #[cold]
    fn set(&mut self, palette: &[u8; 32], mode: u16) {
        self.palette = *palette;
        self.mode = mode;
        self.version += 1;
        let was = self.entries;
        // A background pixel without a pattern is the backdrop, whatever its palette.
        self.entries = std::array::from_fn(|i| {
            let entry = palette[if i & 3 == 0 { 0 } else { i }];
            self.table[(entry as u16 | mode) as usize & 0x3FF]
        });
        for (i, fours) in self.fours.iter_mut().enumerate() {
            let of = |entries: &[Colour; 32]| -> [Colour; 4] {
                std::array::from_fn(|c| entries[i * 4 + c])
            };
            let (old, colours) = (of(&was), of(&self.entries));
            // The sprites' pixels without a pattern are never put.
            let from = if i < 4 { 0 } else { 1 };
            if old[from..] == colours[from..] {
                continue;
            }
            // By two pixels' high bits, then their low ones.
            let twos: [[Colour; 2]; 16] = std::array::from_fn(|bits| {
                [colours[bits >> 2 & 2 | bits >> 1 & 1], colours[bits >> 1 & 2 | bits & 1]]
            });
            for (bits, four) in fours.iter_mut().enumerate() {
                let [a, b] = twos[bits >> 4 & 12 | bits >> 2 & 3];
                let [c, d] = twos[bits >> 2 & 12 | bits & 3];
                *four = [a, b, c, d];
            }
        }
    }

    /// A tile's row of eight pixels from its two bitplanes, under palette `attr`.
    #[inline(always)]
    fn tile(&self, attr: u8, lo: u8, hi: u8) -> [&[Colour; 4]; 2] {
        let fours = &self.fours[attr as usize & 7];
        [&fours[(hi & 0xF0 | lo >> 4) as usize], &fours[(hi << 4 | lo & 0x0F) as usize]]
    }
}

/// Part of a nametable's row, and where its tiles' patterns are.
struct Tiles<'a> {
    tiles: &'a [u8; 32],
    attrs: &'a [u8; 8],
    /// Which half of the attribute bytes the row is in.
    shift: u8,
    banks: [&'a [u8; 0x400]; 4],
    fine_y: usize,
}

impl Tiles<'_> {
    /// Draws the tiles from `from` on, marking in `solid` their pixels with a pattern.
    #[inline(always)]
    fn draw(&self, paint: &Paint, from: usize, out: &mut [[Colour; 8]], solid: &mut [u8]) {
        let tiles = self.tiles[from..].iter().zip(from..);
        for ((out, solid), (&tile, x)) in out.iter_mut().zip(solid).zip(tiles) {
            let attr = self.attrs[x >> 2 & 7] >> (self.shift | (x as u8 & 2));
            let at = (tile as usize & 0x3F) << 4 | self.fine_y & 7;
            let bank = self.banks[tile as usize >> 6];
            let (lo, hi) = (bank[at], bank[at | 8]);
            let [a, b] = paint.tile(attr & 3, lo, hi);
            let (halves, _) = out.as_chunks_mut::<4>();
            halves[0] = *a;
            halves[1] = *b;
            *solid = lo | hi;
        }
    }
}

/// The tiles of a line, first to last, for the lines they show on: each its palette in the
/// top two bits, and which of CHR's tiles it is.
struct Row([u32; 34]);

impl Default for Row {
    fn default() -> Self {
        Self([0; 34])
    }
}

impl Row {
    /// Looks up the tiles from `v`'s on.
    fn fetch(&mut self, cart: &Cart, v: u16, table: u16) {
        let banks: [u32; 4] = std::array::from_fn(|i| {
            (cart.mapper.banks.chr[(table >> 10) as usize & 4 | i] >> 4) as u32
        });
        let from = (v & 0x1F) as usize;
        let (here, beside) = self.0.split_at_mut(32 - from);
        let fetch = |out: &mut [u32], nt: u16, from: usize| {
            let page = cart.nt_page(nt);
            let tiles: &[u8; 32] = page[(v & 0x3E0) as usize..].first_chunk().expect("a row");
            let attrs = 0x3C0 | (v >> 4 & 0x38) as usize;
            let attrs: &[u8; 8] = page[attrs..].first_chunk().expect("a row");
            let shift = v >> 4 & 4;
            for ((out, &tile), x) in out.iter_mut().zip(&tiles[from..]).zip(from..) {
                let attr = (attrs[x >> 2 & 7] >> (shift | (x as u16 & 2))) as u32;
                *out = attr << 30 | banks[tile as usize >> 6] + (tile as u32 & 0x3F);
            }
        };
        let nt = v >> 10 & 3;
        fetch(here, nt, from);
        fetch(beside, nt ^ 1, 0);
    }

    #[inline(always)]
    fn draw(
        &self,
        paint: &Paint,
        halves: &[[u8; 16]],
        fine_x: usize,
        fine_y: usize,
        out: &mut [Colour; WIDTH],
    ) {
        let row = 2 * (fine_y & 7);
        let tile = |entry: u32| {
            let tile = &halves[(entry & 0x3FFF_FFFF) as usize];
            let fours = &paint.fours[(entry >> 30) as usize];
            [&fours[tile[row] as usize], &fours[tile[row + 1] as usize]]
        };
        let (head, rest) = out.split_at_mut(8 - fine_x);
        let [a, b] = tile(self.0[0]);
        head.copy_from_slice(&[*a, *b].as_flattened()[fine_x..]);
        let (tiles, tail) = rest.as_chunks_mut::<8>();
        for (out, &entry) in tiles.iter_mut().zip(&self.0[1..]) {
            let [a, b] = tile(entry);
            let (halves, _) = out.as_chunks_mut::<4>();
            halves[0] = *a;
            halves[1] = *b;
        }
        if fine_x > 0 {
            let [a, b] = tile(self.0[32]);
            tail.copy_from_slice(&[*a, *b].as_flattened()[..fine_x]);
        }
    }

    /// Which of the eight pixels from `x` on, counted from the first tile's start, have a
    /// pattern.
    #[inline(always)]
    fn solid(&self, chr: &[[u8; 16]], x: usize, fine_y: usize) -> u8 {
        let tile = |i: usize| {
            let pattern = &chr[(self.0[i] & 0x3FFF_FFFF) as usize];
            (pattern[fine_y & 7] | pattern[fine_y & 7 | 8]) as u16
        };
        ((tile(x >> 3) << 8 | tile((x >> 3) + 1)) >> (8 - (x & 7))) as u8
    }
}

/// Every pixel's bits set, or clear, by four of a mask.
static MASKS: [[u32; 4]; 16] = {
    let mut masks = [[0; 4]; 16];
    let mut i = 0;
    while i < 64 {
        masks[i >> 2][i & 3] = if (i >> 2) << (i & 3) & 8 != 0 { u32::MAX } else { 0 };
        i += 1;
    }
    masks
};

/// Puts those of a sprite's eight pixels that `drawn` names at `x` on.
#[inline(always)]
fn put(out: &mut [Colour; WIDTH], x: usize, drawn: u8, colours: [&[Colour; 4]; 2]) {
    if let Some(eight) = out.get_mut(x..x + 8) {
        let masks = [&MASKS[(drawn >> 4) as usize], &MASKS[(drawn & 15) as usize]];
        for ((four, colours), masks) in eight.as_chunks_mut::<4>().0.iter_mut().zip(colours).zip(masks) {
            *four = std::array::from_fn(|i| {
                let (was, new) = (u32::from_ne_bytes(four[i]), u32::from_ne_bytes(colours[i]));
                (was ^ (was ^ new) & masks[i]).to_ne_bytes()
            });
        }
    } else {
        for (i, out) in out[x..].iter_mut().enumerate() {
            if drawn << i & 0x80 != 0 {
                *out = colours[i >> 2 & 1][i & 3];
            }
        }
    }
}

/// Eight neighbouring bits of a line's, the first the highest, from bit `at` on.
#[inline(always)]
fn window(bits: &[u8; 35], at: usize) -> u8 {
    let pair = (bits[at >> 3] as u16) << 8 | bits[(at >> 3) + 1] as u16;
    (pair >> (8 - (at & 7))) as u8
}

/// A write the CPU made to one of the PPU's scroll registers, still to be taken in: `dot` is
/// the one it comes before, as [`Ppu::dots`] counts them.
#[derive(Clone, Copy)]
pub(crate) struct Write {
    pub dot: u64,
    pub addr: u16,
    pub value: u8,
}

/// A line's writes: those left, the line's first dot, and what fine x became on which pixels.
struct Writes<'a> {
    base: u64,
    left: &'a [Write],
    scrolls: [(usize, u8); 8],
    count: usize,
}

impl Writes<'_> {
    /// The line's dot the next write comes before.
    #[inline(always)]
    fn next(&self) -> u64 {
        self.left.first().map_or(u64::MAX, |write| write.dot - self.base)
    }

    /// Makes those that come before the line's `dot` runs.
    #[inline(always)]
    fn make(&mut self, ppu: &mut Ppu, dot: u64) {
        while self.next() <= dot {
            let write = self.left[0];
            self.left = &self.left[1..];
            ppu.dots = write.dot;
            let was = ppu.fine_x;
            ppu.write_scroll(write.addr, write.value);
            // Dot 1 shows pixel 0.
            let from = (write.dot - self.base).saturating_sub(1) as usize;
            if ppu.fine_x != was && from < WIDTH {
                self.scrolls[self.count] = (from, ppu.fine_x);
                self.count += 1;
            }
        }
    }

    /// Makes those up to the line's `dot`, but no more once v is to take t: the line's dot
    /// that comes on, or one far off.
    #[inline(always)]
    fn make_to_copy(&mut self, ppu: &mut Ppu, dot: u64) -> u64 {
        loop {
            // Nothing due is a dot long past.
            let copy = ppu.v_copy_due.wrapping_sub(self.base);
            let next = self.next();
            if next > dot || copy < next {
                return copy;
            }
            self.make(ppu, next);
        }
    }

    fn scrolls(&self) -> &[(usize, u8)] {
        &self.scrolls[..self.count]
    }
}

/// A tile on a line: its palette, and its pixels' two bitplanes.
#[derive(Clone, Copy, Default)]
struct Tile {
    attr: u8,
    lo: u8,
    hi: u8,
}

impl Tile {
    fn bits(self) -> u64 {
        u32::from_le_bytes([self.lo, self.hi, self.attr, 0]) as u64
    }
}

/// `v` as it is `tiles` tiles further on, 32 at the most.
#[inline(always)]
fn tiles_on(v: u16, tiles: usize) -> u16 {
    let x = (v & 0x1F) + tiles as u16;
    (v & !0x1F | x & 0x1F) ^ (x & 0x20) << 5
}

/// A line's fetches up to dot 320 by their pattern tables, for a board that counts A12's
/// rises: see [`crate::mapper::Mapper::line_addresses`].
fn slot_addresses(cart: &mut Cart, tiles: bool, slots: u8, base: u64) {
    for at in [1, 249] {
        cart.mapper.ppu_address(0x2000, base + at);
        cart.mapper.ppu_address((tiles as u16) << 12, base + at + 4);
    }
    for i in 0..8 {
        cart.mapper.ppu_address(0x2000, base + 257 + 8 * i);
        cart.mapper.ppu_address((slots as u16 >> i & 1) << 12, base + 261 + 8 * i);
    }
}

/// Which sprites each visible line has, a bit each, for OAM as it was at the last build.
#[derive(Clone)]
pub(crate) struct Ranges {
    pub height: u16,
    pub lines: Box<[u64; 240]>,
    /// The lines with eight sprites or more, a bit each.
    full: [u64; 4],
}

impl Ranges {
    pub fn new() -> Self {
        Self { height: 0, lines: Box::new([0; 240]), full: [0; 4] }
    }

    /// OAM changed: build again before the next use.
    #[inline(always)]
    pub fn stale(&mut self) {
        self.height = 0;
    }

    fn build(&mut self, oam: &[u8; 256], height: u16) {
        self.height = height;
        self.lines.fill(0);
        for (i, sprite) in oam.as_chunks::<4>().0.iter().enumerate() {
            let from = (sprite[0] as usize).min(240);
            let to = (from + height as usize).min(240);
            for line in &mut self.lines[from..to] {
                *line |= 1 << i;
            }
        }
        self.full = [0; 4];
        for (y, line) in self.lines.iter().enumerate() {
            self.full[y >> 6] |= ((line.count_ones() >= 8) as u64) << (y & 63);
        }
    }

    /// The first line from `line` on with eight sprites or more; 240 for none.
    fn next_full(&self, line: usize) -> usize {
        let mut from = line;
        while from < 240 {
            let rest = self.full[from >> 6] >> (from & 63);
            if rest != 0 {
                return from + rest.trailing_zeros() as usize;
            }
            from = (from | 63) + 1;
        }
        240
    }
}

/// What each line of the frame was last drawn from, where nothing but its tiles is on it: a
/// line that would come out the same is left as it is.
#[derive(Clone)]
pub(crate) struct Drawn(Box<[[u64; Drawn::LEN]; 240]>);

impl Drawn {
    const LEN: usize = 16;

    pub fn new() -> Self {
        Self(Box::new([[u64::MAX; Self::LEN]; 240]))
    }

    /// The line now shows something else.
    #[inline(always)]
    pub fn forget(&mut self, line: usize) {
        self.0[line][0] = u64::MAX;
    }

    /// Whether the line still shows what `from` draws; if not, it is about to.
    #[inline(always)]
    fn shows(&mut self, line: usize, from: &[u64; Self::LEN]) -> bool {
        let same = self.0[line] == *from;
        if !same {
            self.0[line] = *from;
        }
        same
    }
}

/// The tiles a line with writes shows, as `Drawn` tells them apart.
struct Shown {
    from: [u64; Drawn::LEN],
    len: usize,
}

impl Shown {
    #[inline(always)]
    fn push(&mut self, kind: u64, what: u64) {
        // With more than there is room for, `len` alone goes on.
        if let Some(slot) = self.from.get_mut(self.len) {
            *slot = kind << 32 | what;
        }
        self.len += 1;
    }
}

impl Ppu {
    /// How a line with the background alone is drawn, but for its tiles.
    #[inline(always)]
    fn manner(&self) -> u64 {
        self.paint.version << 16 | (self.mask as u64 & 0x0A) << 8 | self.ctrl as u64 & 0x10
    }

    /// Whether `whole_line` can run from here, given that nothing is pending.
    #[inline]
    pub(crate) fn line_whole(&self, cart: &Cart) -> bool {
        self.dot == 0
            && self.line < 240
            && !self.sprite_go_late
            && self.sprite_drawing == 0
            && cart.mapper.plain_fetches()
    }

    /// How many lines from here `whole_lines` can run within `n` dots, given that nothing is
    /// pending; 0 if too few.
    #[inline]
    pub(crate) fn lines_whole(&self, cart: &Cart, n: u64) -> u16 {
        let lines = (n / DOTS as u64).min(240 - self.line as u64);
        if lines >= 3 && self.oam_addr == 0 && cart.mapper.banks.chr_ciram == 0 {
            lines as u16
        } else {
            0
        }
    }

    pub(crate) fn whole_line(&mut self, cart: &mut Cart) {
        self.status |= std::mem::take(&mut self.flags_due);
        let line = self.line;
        self.paint.ready(&self.palette, self.colour_mode());
        // The background pixels with a pattern, a bit each, from the first tile's start.
        let mut solid = [0u8; 35];
        if self.mask & 0x08 != 0 {
            self.background(cart, &mut solid);
        } else {
            let backdrop = self.paint.entries[0];
            self.rgba[line as usize * WIDTH..][..WIDTH].fill(backdrop);
        }
        if self.mask & 0x10 != 0 && self.sprite_live != 0 {
            self.sprites(&solid, self.fine_x);
        }
        self.raw[line as usize] = false;
        self.drawn.forget(line as usize);
        self.line_rest(cart);
    }

    /// All a line does up to dot 336 but its pixels.
    fn line_rest(&mut self, cart: &mut Cart) {
        let base = self.dots;
        self.evaluate_line();
        // 32 tiles on, x is where it was in the other nametable.
        self.v ^= 0x0400;
        self.increment_y();
        self.v = (self.v & !0x041F) | (self.t & 0x041F);
        self.load_sprites(cart);
        self.next_tiles(cart, base);
    }

    /// The fetches of the next line's first two tiles, on this one's dots 321-336.
    fn next_tiles(&mut self, cart: &mut Cart, base: u64) {
        if cart.mapper.counts_a12() {
            cart.mapper.line_addresses(self.ctrl & 0x10 != 0, self.slot_tables(), base);
        }
        let table = (self.ctrl as u16 & 0x10) << 8;
        for i in 0..2 {
            let (nt, at) = self.tile_at(cart);
            self.nt = nt;
            self.at = at;
            let addr = table | (nt as u16) << 4 | self.v >> 12;
            self.pattern_lo = cart.chr_byte(addr);
            self.pattern_hi = cart.chr_byte(addr | 8);
            self.bus_value = self.pattern_hi;
            self.increment_x();
            if i == 0 {
                // Reloaded on dot 329 and shifted seven times since.
                self.at_latch = self.at;
                let attr = |on: u8| if on != 0 { 0x7FFF } else { 0 };
                self.shift_lo = (self.pattern_lo as u16) << 7;
                self.shift_hi = (self.pattern_hi as u16) << 7 | 0x7F;
                self.shift_at_lo = attr(at & 1);
                self.shift_at_hi = attr(at & 2);
            }
        }
        self.reload_due = true;
        self.eval_latch = self.secondary[self.oam2_addr as usize];
        self.dots = base + LINE_DOTS;
        self.dot = LINE_DOTS as u16;
    }

    /// Runs `count` lines (3 or more) from dot 0 of a visible one, all of which `whole_line`
    /// could: only the first and the last leave behind all that a line leaves.
    pub(crate) fn whole_lines(&mut self, cart: &mut Cart, count: u16) {
        self.whole_line(cart);
        self.line_end(cart);
        let last = self.line + count - 2;
        let show_bg = self.mask & 0x08 != 0;
        let show_sprites = self.mask & 0x10 != 0;
        let counts = cart.mapper.counts_a12();
        let fine_x = self.fine_x as usize;
        let mut row = Row::default();
        let mut row_of = u16::MAX;
        self.build_ranges();
        let (look, manner) = (cart.look(), self.manner());
        loop {
            let line = self.line;
            let fine_y = (self.v >> 12 & 7) as usize;
            let at = self.v & 0x0BE0;
            let found = if show_sprites { self.ranges.lines[line as usize - 1] } else { 0 };
            let mut from = [0; Drawn::LEN];
            from[0] = look;
            from[1] = manner;
            from[2] = ((self.v & 0x7BE0 | self.t & 0x041F) as u64) << 8 | fine_x as u64;
            let shown = found == 0 && self.drawn.shows(line as usize, &from);
            if !shown && row_of != at {
                row_of = at;
                row.fetch(cart, at | self.t & 0x041F, (self.ctrl as u16 & 0x10) << 8);
            }
            let halves = cart.halves.as_chunks::<16>().0;
            let out: &mut [Colour; WIDTH] =
                self.rgba[line as usize * WIDTH..].first_chunk_mut().expect("a line");
            if shown {
                // As it was.
            } else if show_bg {
                row.draw(&self.paint, halves, fine_x, fine_y, out);
                if self.mask & 0x02 == 0 {
                    out[..8].fill(self.paint.entries[0]);
                }
            } else {
                out.fill(self.paint.entries[0]);
            }
            if found != 0 {
                self.drawn.forget(line as usize);
                self.found_sprites(cart, found, &row, fine_y);
            }
            self.raw[line as usize] = false;
            if line == last {
                break;
            }
            let found = self.ranges.lines[line as usize];
            if self.status & 0x20 == 0 && found.count_ones() >= 8 {
                // Whether the search's fault finds a ninth.
                self.oam_addr = 0;
                self.evaluate_line();
            }
            if counts {
                let tables = self.sprite_tables(found);
                cart.mapper.line_addresses(self.ctrl & 0x10 != 0, tables, self.dots);
            }
            self.increment_y();
            self.dots += DOTS as u64;
            self.line += 1;
        }
        self.oam_addr = 0;
        self.line_rest(cart);
        self.line_end(cart);
    }

    /// Runs `n` dots, with the CPU's `writes` among them, each before the dot it names.
    #[inline(never)]
    pub(crate) fn run_written(&mut self, cart: &mut Cart, n: u64, mut writes: &[Write]) {
        let end = self.dots + n;
        let last = writes.last().map(|write| write.value);
        while let Some(first) = writes.first() {
            if self.dot == 0 && self.line < 240 && end - self.dots >= DOTS as u64 {
                let lines = (first.dot - self.dots) / DOTS as u64;
                if lines > 0 {
                    self.run(cart, lines * DOTS as u64);
                    continue;
                }
                let line_end = self.dots + DOTS as u64;
                let count = writes.iter().take_while(|w| w.dot < line_end).count();
                // Fine x can change with each, and `Writes` has room for these.
                if count < 8 && self.written_whole(cart) {
                    let (these, rest) = writes.split_at(count);
                    self.written_line(cart, these);
                    writes = rest;
                    continue;
                }
            }
            // Up to the write, or to the next line if that comes first: the pre-render line
            // may skip its last dot.
            let to_line = match (self.line == self.pre_render, self.dot) {
                (true, ..339) => 339 - self.dot as u64,
                (true, _) => 1,
                (false, dot) => (DOTS - dot) as u64,
            };
            if (self.line < 239 || self.line == self.pre_render) && first.dot - self.dots >= to_line {
                self.run(cart, to_line);
                continue;
            }
            self.run(cart, first.dot - self.dots);
            self.write_scroll(first.addr, first.value);
            writes = &writes[1..];
        }
        if let Some(value) = last {
            // Nothing read the registers' bus before the last was made.
            self.drive_latch(value, 0xFF);
        }
        self.run(cart, end - self.dots);
    }

    /// Whether `written_line` can run the line from here.
    fn written_whole(&self, cart: &Cart) -> bool {
        // Rendering that came on among the last fetches leaves tiles of two palettes.
        let even = |attrs: u16| [0, 0xFF, 0xFF00, 0xFFFF].contains(&attrs);
        self.render_on
            && self.steady_but_v()
            && self.line_whole(cart)
            && even(self.shift_at_lo)
            && even(self.shift_at_hi)
    }

    /// A visible line, all of its dots, with writes to the scroll among them: $2000 (but for
    /// the pattern tables and the sprites' size), $2005 and $2006.
    fn written_line(&mut self, cart: &mut Cart, writes: &[Write]) {
        self.status |= std::mem::take(&mut self.flags_due);
        let base = self.dots;
        let mut writes = Writes { base, left: writes, scrolls: [(0, self.fine_x); 8], count: 1 };
        // The line's tiles, the first two from the shifters.
        let mut tiles = [Tile::default(); 34];
        for (tile, shift) in tiles.iter_mut().zip([8, 0]) {
            let part = |reg: u16| (reg >> shift) as u8;
            tile.attr = part(self.shift_at_hi) & 2 | part(self.shift_at_lo) & 1;
            tile.lo = part(self.shift_lo);
            tile.hi = part(self.shift_hi);
        }
        self.paint.ready(&self.palette, self.colour_mode());
        let mut shown = Shown { from: [0; Drawn::LEN], len: 2 };
        shown.from[0] = cart.look();
        shown.from[1] = self.manner() | 1;
        shown.push(1, tiles[0].bits());
        shown.push(1, tiles[1].bits());
        // The tiles fetched in runs: the first of each, how many, and v.
        let mut runs = [(0, 0, 0); 9];
        let mut count = 0;
        let mut k = 0;
        while k < 32 {
            // A write shows in the fetches only as v takes t.
            let copy = writes.make_to_copy(self, 256);
            let first = 8 * k as u64 + 1;
            if copy < first {
                self.take_v(base + copy);
                continue;
            }
            let whole = (copy.min(257).saturating_sub(first) / 8) as usize;
            if whole > 0 {
                shown.push(2, (k as u64) << 16 | self.v as u64);
                runs[count] = (k, whole, self.v);
                count += 1;
                self.v = tiles_on(self.v, whole);
                k += whole;
                if k == 32 {
                    self.increment_y();
                }
            } else {
                self.fetch_tile_copying(cart, base, first, &mut tiles[2 + k]);
                shown.push(3, tiles[2 + k].bits());
                k += 1;
            }
        }
        self.dots = base;
        for &(from, fine_x) in writes.scrolls() {
            shown.push(4, (from as u64) << 8 | fine_x as u64);
        }
        let line = self.line as usize;
        let alone = self.mask & 0x10 == 0 || self.sprite_live == 0;
        if !(alone && shown.len <= Drawn::LEN) {
            self.drawn.forget(line);
        }
        if !(alone && shown.len <= Drawn::LEN && self.drawn.shows(line, &shown.from)) {
            for &(k, whole, v) in &runs[..count] {
                self.fetch_tiles(cart, v, &mut tiles[2 + k..2 + k + whole]);
            }
            self.draw_tiles(&tiles, writes.scrolls());
        }
        self.raw[line] = false;

        self.evaluate_line();
        writes.make(self, 257);
        // Dot 257's reset of x.
        self.v = (self.v & !0x041F) | (self.t & 0x041F);
        self.take_v(base + 257);
        // Up to dot 320 v only wants to come out right.
        let mut copy = writes.make_to_copy(self, DOTS as u64 - 1);
        while copy <= 320 {
            self.take_v(base + copy);
            copy = writes.make_to_copy(self, DOTS as u64 - 1);
        }
        self.dots = base;
        self.load_sprites(cart);
        let left = writes.left;
        if copy >= DOTS as u64 {
            self.next_tiles(cart, base);
            self.line_end(cart);
            return;
        }
        if cart.mapper.counts_a12() {
            slot_addresses(cart, self.ctrl & 0x10 != 0, self.slot_tables(), base);
        }
        self.reload_due = false;
        self.dots = base + 321;
        self.dot = 321;
        for write in left {
            // One made early is not among them, nor does what is left come before dot 321.
            self.run(cart, write.dot - self.dots);
            self.write_scroll(write.addr, write.value);
        }
        self.run(cart, base + DOTS as u64 - self.dots);
    }

    /// The tiles from `v`'s on.
    #[inline(always)]
    fn fetch_tiles(&self, cart: &Cart, mut v: u16, tiles: &mut [Tile]) {
        let fine_y = (v >> 12 & 7) as usize;
        let table = (self.ctrl as u16 & 0x10) >> 2;
        let banks: [&[u8; 0x400]; 4] = std::array::from_fn(|i| cart.chr_page(table | i as u16));
        let mut rest = tiles;
        while !rest.is_empty() {
            let from = (v & 0x1F) as usize;
            let here = rest.len().min(32 - from);
            let page = cart.nt_page(v >> 10 & 3);
            let names: &[u8; 32] = page[(v & 0x3E0) as usize..].first_chunk().expect("a row");
            let attrs = 0x3C0 | (v >> 4 & 0x38) as usize;
            let attrs: &[u8; 8] = page[attrs..].first_chunk().expect("a row");
            let shift = v >> 4 & 4;
            let (tiles, more) = rest.split_at_mut(here);
            for ((tile, &name), x) in tiles.iter_mut().zip(&names[from..]).zip(from..) {
                let bank = banks[name as usize >> 6];
                let at = (name as usize & 0x3F) << 4 | fine_y;
                *tile = Tile {
                    attr: attrs[x >> 2 & 7] >> (shift | (x as u16 & 2)) & 3,
                    lo: bank[at],
                    hi: bank[at | 8],
                };
            }
            v = tiles_on(v, here);
            rest = more;
        }
    }

    /// The tile fetched from dot `first` on of the line that began at `base`, with v's copy of
    /// t among its dots.
    #[inline(never)]
    fn fetch_tile_copying(&mut self, cart: &Cart, base: u64, first: u64, tile: &mut Tile) {
        let mut nt = 0;
        for i in 0..8 {
            match i {
                0 => nt = self.tile_at(cart).0,
                2 => tile.attr = self.tile_at(cart).1,
                4 => tile.lo = self.tile_of(cart, nt).lo,
                6 => tile.hi = self.tile_of(cart, nt).hi,
                7 => {
                    self.increment_x();
                    if first + i == 256 {
                        self.increment_y();
                    }
                }
                _ => {}
            }
            let old = self.v;
            if self.take_v(base + first + i) && i == 1 {
                // Between the nametable fetch's address and its read: the low byte is still
                // the old address's.
                let at = self.v & 0x0F00 | old & 0xFF;
                nt = cart.nt_page(at >> 10)[at as usize & 0x3FF];
            }
        }
    }

    /// v takes t if a $2006 write's copy is due on `dot`.
    #[inline(always)]
    fn take_v(&mut self, dot: u64) -> bool {
        let due = self.v_copy_due == dot;
        if due {
            self.v_copy_due = 0;
            self.v = self.t;
        }
        due
    }

    /// The tile `nt` names, on v's row of its pixels.
    #[inline(always)]
    fn tile_of(&self, cart: &Cart, nt: u8) -> Tile {
        let addr = (self.ctrl as u16 & 0x10) << 8 | (nt as u16) << 4 | self.v >> 12;
        let page = cart.chr_page(addr >> 10);
        let at = addr as usize & 0x3F7;
        Tile { attr: 0, lo: page[at], hi: page[at | 8] }
    }

    /// Draws a line's tiles and its sprites; `scrolls` has the pixels fine x changes from,
    /// and to what.
    fn draw_tiles(&mut self, tiles: &[Tile; 34], scrolls: &[(usize, u8)]) {
        let show_bg = self.mask & 0x08 != 0;
        let show_sprites = self.mask & 0x10 != 0 && self.sprite_live != 0;
        let paint = &self.paint;
        let out: &mut [Colour; WIDTH] =
            self.rgba[self.line as usize * WIDTH..].first_chunk_mut().expect("a line");
        // The background pixels with a pattern, a bit each.
        let mut solid = [0u8; 35];
        let mut solid_from = 0;
        if show_bg {
            for (i, &(from, fine_x)) in scrolls.iter().enumerate() {
                let to = scrolls.get(i + 1).map_or(WIDTH, |next| next.0);
                let at = from + fine_x as usize;
                // The part of a tile first, then whole ones, then the last one's part.
                let (head, rest) = out[from..to].split_at_mut((8 - (at & 7)).min(to - from));
                let mut tiles = tiles[at >> 3..].iter();
                let mut next = || {
                    let tile = tiles.next().copied().unwrap_or_default();
                    paint.tile(tile.attr, tile.lo, tile.hi)
                };
                let [a, b] = next();
                for (out, pixel) in head.iter_mut().zip(a.iter().chain(b).skip(at & 7)) {
                    *out = *pixel;
                }
                let (eights, tail) = rest.as_chunks_mut::<8>();
                for eight in eights {
                    let [a, b] = next();
                    let (halves, _) = eight.as_chunks_mut::<4>();
                    halves[0] = *a;
                    halves[1] = *b;
                }
                if !tail.is_empty() {
                    let [a, b] = next();
                    for (out, pixel) in tail.iter_mut().zip(a.iter().chain(b)) {
                        *out = *pixel;
                    }
                }
            }
            if show_sprites {
                if let [(_, fine_x)] = scrolls {
                    solid_from = *fine_x;
                    for (solid, tile) in solid.iter_mut().zip(tiles) {
                        *solid = tile.lo | tile.hi;
                    }
                } else {
                    let mut scrolls = scrolls.iter().peekable();
                    let mut fine_x = 0;
                    for x in 0..WIDTH {
                        while let Some(scroll) = scrolls.next_if(|s| s.0 <= x) {
                            fine_x = scroll.1 as usize;
                        }
                        let tile = &tiles[(x + fine_x) >> 3];
                        let bit = (tile.lo | tile.hi) >> (7 - ((x + fine_x) & 7)) & 1;
                        solid[x >> 3] |= bit << (7 - (x & 7));
                    }
                }
            }
            if self.mask & 0x02 == 0 {
                out[..8].fill(paint.entries[0]);
            }
        } else {
            out.fill(paint.entries[0]);
        }
        if show_sprites {
            self.sprites(&solid, solid_from);
        }
    }

    /// The pattern table of each of the eight sprite fetches, a bit each from slot 0's, for
    /// the sprites `found` on the line before.
    fn sprite_tables(&self, mut found: u64) -> u8 {
        if self.ctrl & 0x20 == 0 {
            return if self.ctrl & 0x08 != 0 { 0xFF } else { 0 };
        }
        // An empty slot fetches tile $FF.
        let mut tables = 0xFF;
        for i in 0..8 {
            if found == 0 {
                break;
            }
            let from = found.trailing_zeros() as usize * 4;
            found &= found - 1;
            tables &= !((!self.oam[from + 1] & 1) << i);
        }
        tables
    }

    /// Draws the first eight of the sprites `found` on the line before, over the background
    /// `row` drew, and finds sprite 0's hit.
    fn found_sprites(&mut self, cart: &Cart, mut found: u64, row: &Row, fine_y: usize) {
        let chr = cart.chr.as_chunks::<16>().0;
        let tall = self.ctrl & 0x20 != 0;
        let small = (self.ctrl as usize & 0x08) << 5;
        let show_bg = self.mask & 0x08 != 0;
        let clip_bg = self.mask & 0x02 == 0;
        let clip = self.mask & 0x04 == 0;
        let out: &mut [Colour; WIDTH] =
            self.rgba[self.line as usize * WIDTH..].first_chunk_mut().expect("a line");
        // Where a sprite before has a pixel, which keeps the later ones' away even from
        // behind the background.
        let mut taken = [0u8; 35];
        for _ in 0..8 {
            if found == 0 {
                break;
            }
            let i = found.trailing_zeros() as usize & 63;
            found &= found - 1;
            let [y, tile, attr, x] = self.oam.as_chunks::<4>().0[i];
            let x = x as usize;
            let mut down = (self.line - 1 - y as u16) as u8;
            if attr & 0x80 != 0 {
                down = !down;
            }
            let tile = if tall {
                (tile as usize & 1) << 8 | tile as usize & 0xFE | (down >> 3 & 1) as usize
            } else {
                small | tile as usize
            };
            let bank = cart.mapper.banks.chr[tile >> 6 & 7] >> 4;
            let pattern = &chr[bank + (tile & 0x3F)];
            let down = down as usize & 7;
            let (mut lo, mut hi) = (pattern[down], pattern[down + 8]);
            if attr & 0x40 != 0 {
                lo = lo.reverse_bits();
                hi = hi.reverse_bits();
            }
            let mut pixels = lo | hi;
            if x > 248 {
                pixels &= 0xFFu8 << (x - 248);
            }
            // Pixels left of the line's ninth.
            let left = if x < 8 { !(0xFFu32 >> (8 - x)) as u8 } else { 0 };
            if clip {
                pixels &= !left;
            }
            if pixels == 0 {
                continue;
            }
            let mut drawn = pixels & !window(&taken, x);
            let mark = (pixels as u16) << (8 - (x & 7));
            taken[x >> 3] |= (mark >> 8) as u8;
            taken[(x >> 3) + 1] |= mark as u8;
            if show_bg && (attr & 0x20 != 0 || i == 0 && self.status & 0x40 == 0) {
                let mut under = row.solid(chr, x + self.fine_x as usize, fine_y);
                if clip_bg {
                    under &= !left;
                }
                if i == 0 {
                    // Pixel 255 never hits.
                    let last = if x >= 248 { 0x80 >> (255 - x) } else { 0 };
                    if pixels & under & !last != 0 {
                        self.status |= 0x40;
                    }
                }
                if attr & 0x20 != 0 {
                    drawn &= !under;
                }
            }
            put(out, x, drawn, self.paint.tile(4 | attr & 3, lo, hi));
        }
    }

    /// The nametable byte and attribute bits of the tile v points at.
    #[inline]
    fn tile_at(&self, cart: &Cart) -> (u8, u8) {
        let page = cart.nt_page(self.v >> 10 & 3);
        let nt = page[(self.v & 0x3FF) as usize];
        let byte = page[0x3C0 | (self.v >> 4 & 0x38 | self.v >> 2 & 7) as usize];
        (nt, byte >> (self.v >> 4 & 4 | self.v & 2) & 3)
    }

    /// Draws the line's background: the two tiles in the shifters, then those from v on, of
    /// which the chip fetches one more than can show.
    #[inline]
    fn background(&mut self, cart: &Cart, solid: &mut [u8; 35]) {
        let v = self.v;
        let fine_x = self.fine_x as usize;
        let paint = &self.paint;
        let out: &mut [Colour; WIDTH] =
            self.rgba[self.line as usize * WIDTH..].first_chunk_mut().expect("a line");

        // The shifters' attributes are a tile's own, unless rendering came on among them.
        let shifted = |shift: u32| {
            let part = |reg: u16| (reg >> shift) as u8;
            let (lo, hi) = (part(self.shift_lo), part(self.shift_hi));
            let (at_lo, at_hi) = (part(self.shift_at_lo), part(self.shift_at_hi));
            let row: [Colour; 8] = if at_lo.wrapping_add(1) <= 1 && at_hi.wrapping_add(1) <= 1 {
                let [a, b] = paint.tile(at_hi & 2 | at_lo & 1, lo, hi);
                [a[0], a[1], a[2], a[3], b[0], b[1], b[2], b[3]]
            } else {
                std::array::from_fn(|x| {
                    let bit = |byte: u8| (byte >> (7 - x) & 1) as usize;
                    paint.entries[bit(at_hi) << 3 | bit(at_lo) << 2 | bit(hi) << 1 | bit(lo)]
                })
            };
            (row, lo | hi)
        };
        let (first, first_solid) = shifted(8);
        let (second, second_solid) = shifted(0);
        solid[0] = first_solid;
        solid[1] = second_solid;
        let (head, rest) = out.split_at_mut(8 - fine_x);
        head.copy_from_slice(&first[fine_x..]);
        let (tiles, tail) = rest.as_chunks_mut::<8>();
        let (second_out, tiles) = tiles.split_first_mut().expect("a line's tiles");
        *second_out = second;

        let table = (self.ctrl as u16 & 0x10) << 8;
        let banks: [&[u8; 0x400]; 4] = std::array::from_fn(|i| cart.chr_page(table >> 10 | i as u16));
        let fine_y = (v >> 12 & 7) as usize;
        // From v's tile to the nametable's edge, then on from the start of the one beside it.
        let from = (v & 0x1F) as usize;
        let tile_row = |nt: u16| {
            let page = cart.nt_page(nt);
            let tiles: &[u8; 32] = page[(v & 0x3E0) as usize..].first_chunk().expect("a row");
            let attrs = page[0x3C0 | (v >> 4 & 0x38) as usize..].first_chunk().expect("a row");
            Tiles { tiles, attrs, shift: (v >> 4 & 4) as u8, banks, fine_y }
        };
        let nt = v >> 10 & 3;
        let (here, beside) = (tile_row(nt), tile_row(nt ^ 1));
        let solid: &mut [u8; 31] = (&mut solid[2..33]).try_into().expect("31 tiles");
        let (tiles, more) = tiles.split_at_mut((32 - from).min(tiles.len()));
        let (tiles_solid, more_solid) = solid.split_at_mut(tiles.len());
        here.draw(paint, from, tiles, tiles_solid);
        beside.draw(paint, 0, more, more_solid);
        if fine_x > 0 {
            // The 31st tile from v's is the last to show, in part.
            let mut last = [[[0; 4]; 8]];
            let last_solid = more_solid.last_chunk_mut::<1>().expect("30 at most are here");
            if from < 2 {
                here.draw(paint, from + 30, &mut last, last_solid);
            } else {
                beside.draw(paint, from - 2, &mut last, last_solid);
            }
            tail.copy_from_slice(&last[0][..fine_x]);
        }
        if self.mask & 0x02 == 0 {
            // The left column shows the backdrop.
            out[..8].fill(paint.entries[0]);
        }
    }

    /// Draws the sprite slots over the background, `solid` where it has a pattern from
    /// `fine_x` pixels left of the line's first, and finds sprite 0's hit.
    fn sprites(&mut self, solid: &[u8; 35], fine_x: u8) {
        let line = self.line as usize * WIDTH;
        let show_bg = self.mask & 0x08 != 0;
        let clip_bg = self.mask & 0x02 == 0;
        let clip = self.mask & 0x04 == 0;
        // Where a slot before has a pixel, which keeps the later ones' away even from behind
        // the background.
        let mut taken = [0u8; 35];
        let mut live = self.sprite_live;
        while live != 0 {
            let i = live.trailing_zeros() as usize;
            live &= live - 1;
            let x = self.sprite_due[i] as usize & 0xFF;
            let [lo, hi] = self.sprite_pattern[i].to_le_bytes();
            // Pixels left of the line's ninth, and past its end.
            let left = if x < 8 { !(0xFFu32 >> (8 - x)) as u8 } else { 0 };
            let mut pixels = lo | hi;
            if clip {
                pixels &= !left;
            }
            if x > 248 {
                pixels &= 0xFFu8 << (x - 248);
            }
            let mut under = if show_bg { window(solid, x + fine_x as usize) } else { 0 };
            if clip_bg {
                under &= !left;
            }
            if i == 0 && self.sprite0_line {
                // Pixel 255 never hits.
                let last = if x >= 248 { 0x80 >> (255 - x) } else { 0 };
                if pixels & under & !last != 0 {
                    self.status |= 0x40;
                }
            }
            let mut drawn = pixels & !window(&taken, x);
            let mark = (pixels as u16) << (8 - (x & 7));
            taken[x >> 3] |= (mark >> 8) as u8;
            taken[(x >> 3) + 1] |= mark as u8;
            let attr = self.sprite_attr[i];
            if attr & 0x20 != 0 {
                drawn &= !under;
            }
            let out = self.rgba[line..].first_chunk_mut().expect("a line");
            put(out, x, drawn, self.paint.tile(4 | attr & 3, lo, hi));
        }
    }

    fn build_ranges(&mut self) {
        let height = self.sprite_height();
        if self.ranges.height != height {
            self.ranges.build(&self.oam, height);
        }
    }

    /// Dots from the next one run that surely leave PPUSTATUS as it is, with nothing written
    /// to the PPU meanwhile.
    pub(crate) fn status_horizon(&mut self) -> u64 {
        let (line, dot) = (self.line as u64, self.dot as u64);
        let to = |to_line: u64, to_dot: u64| {
            (to_line * DOTS as u64 + to_dot).saturating_sub(line * DOTS as u64 + dot)
        };
        // Vertical blank starts, or ends, on a line's dot 1; a read on it acts on the flag.
        if line >= 240 {
            return match self.line {
                240 => to(241, 0),
                241 if dot <= 1 => 0,
                l if l < self.pre_render => to(self.pre_render as u64, 1),
                _ if dot >= 2 && self.flags_due == 0 => to(line, 340),
                _ => 0,
            };
        }
        let end = to(241, 0);
        if self.flags_due != 0
            || self.render_on != self.render_next
            || self.render_next != (self.mask & 0x18 != 0)
        {
            return 0;
        }
        if !self.render_on {
            return end;
        }
        self.build_ranges();
        let searching = (65..=256).contains(&self.dot);
        let aligned = if searching { self.search_aligned } else { dot > 256 || self.oam_addr == 0 };
        if !aligned || self.sprite_go_late {
            return 0;
        }
        let mut horizon = end;
        if self.status & 0x20 == 0 {
            // The search of a line with eight sprites may find a ninth.
            let full = self.ranges.next_full(line as usize + (dot > 256) as usize) as u64;
            if full < 240 {
                horizon = horizon.min(if full == line && searching { 0 } else { to(full, 65) });
            }
        }
        if self.status & 0x40 == 0 {
            if self.sprite0_line && self.sprite_live & 1 != 0 && dot <= 256 {
                // Sprite 0 is on this line: it can hit from its first pixel to its last.
                let x = self.sprite_due[0] as u64;
                if self.sprite_drawing & 1 != 0 || self.sprite_first_due != 0 && x < dot {
                    return 0;
                }
                horizon = horizon.min(to(line, x));
            }
            // A search that OAMADDR led astray can have taken another for it, whatever its Y.
            if dot > 256 && (self.sprite0_line || self.sprite0_next) {
                horizon = horizon.min(to(line + 1, 0));
            }
            // It shows on the lines after those its Y is in range of; dot 257 tells the slots
            // whether it is on the next.
            let y = self.oam[0] as u64;
            let from = if dot > 257 && !self.sprite0_line { line + 1 } else { line };
            let first = from.max(y);
            if first < y + self.sprite_height() as u64 && first < 239 {
                horizon = horizon.min(to(first + 1, 0));
            }
        }
        horizon
    }

    /// Dots 1-256 of the sprite search, for the next line.
    fn evaluate_line(&mut self) {
        self.secondary.fill(0xFF);
        self.oam2_full = false;
        self.oam2_addr = 0;
        self.eval_m = 0;
        self.eval_done = false;
        if self.oam_addr == 0 {
            self.build_ranges();
            let mut found = self.ranges.lines[self.line as usize];
            // With eight found, the search's fault takes over.
            if found.count_ones() < 8 {
                self.sprite0_next = found & 1 != 0;
                let last = found >> 63 == 0;
                let mut to = 0;
                while found != 0 {
                    let from = found.trailing_zeros() as usize * 4;
                    found &= found - 1;
                    for k in 0..4 {
                        self.secondary[to + k] = self.oam[from + k];
                    }
                    to += 4;
                }
                // Each Y out of range was written before it was passed over.
                if last {
                    self.secondary[to] = self.oam[252];
                }
                self.oam2_addr = to as u8;
                self.eval_done = true;
                return;
            }
        }
        for dot in 65..=256 {
            if dot == 255 {
                self.oam2_full = false;
            }
            self.evaluate_sprites(dot);
        }
        self.status |= std::mem::take(&mut self.flags_due);
    }

    /// The pattern table each sprite slot's fetches go to, a bit each from slot 0's.
    fn slot_tables(&self) -> u8 {
        if self.ctrl & 0x20 == 0 {
            return if self.ctrl & 0x08 != 0 { 0xFF } else { 0 };
        }
        let slots = self.secondary.as_chunks::<4>().0.iter();
        slots.rev().fold(0, |tables, [_, tile, ..]| tables << 1 | tile & 1)
    }

    /// The sprite fetches.
    fn load_sprites(&mut self, cart: &Cart) {
        self.oam_addr = 0;
        self.sprite0_line = self.sprite0_next;
        let height = self.sprite_height();
        let small = (self.ctrl as u16 & 0x08) << 9;
        let mut live = 0;
        for i in 0..8 {
            let [y, tile, attr, x] = self.secondary.as_chunks::<4>().0[i];
            let mut row = self.line.wrapping_sub(y as u16);
            let real = row < height;
            let table = if height == 16 { (tile as u16 & 1) << 12 } else { small };
            let mut pattern = 0;
            if real {
                if attr & 0x80 != 0 {
                    row = height - 1 - row;
                }
                let tile = if height == 16 { tile & 0xFE | (row >> 3) as u8 } else { tile };
                let addr = table | (tile as u16) << 4 | row & 7;
                let (mut lo, mut hi) = (cart.chr_byte(addr), cart.chr_byte(addr | 8));
                if attr & 0x40 != 0 {
                    lo = lo.reverse_bits();
                    hi = hi.reverse_bits();
                }
                pattern = (hi as u16) << 8 | lo as u16;
            }
            self.sprite_pattern[i] = pattern;
            self.sprite_attr[i] = attr;
            self.sprite_x[i] = x;
            live |= ((pattern != 0) as u8) << i;
        }
        [self.fetch_y, self.fetch_tile, self.fetch_attr, _] = self.secondary.as_chunks::<4>().0[7];
        self.sprite_live = live;
        self.sprite_drawing = live;
        self.sprite_due = [0; 8];
        self.sprite_first_due = u16::MAX;
        // Read right through, secondary OAM's address is back at 0 with its flag up.
        self.oam2_addr = 0;
        self.oam2_full = true;
    }
}
