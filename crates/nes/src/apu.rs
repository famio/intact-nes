//! The 2A03's sound: two pulses, a triangle, noise and the DMC, the frame counter that clocks
//! their envelopes and lengths, and its IRQ. Clocked once per CPU cycle. From the NESdev wiki's
//! "APU" pages, and "APU DMC", "APU Frame Counter" and "APU Mixer".

use std::hint::select_unpredictable;

use intact_state::snapshot;

/// NTSC CPU cycles a second.
pub const CPU_HZ: u32 = 1_789_773;
/// PAL CPU cycles a second.
pub const PAL_CPU_HZ: u32 = 1_662_607;

pub(crate) const LENGTHS: [u8; 32] = [
    10, 254, 20, 2, 40, 4, 80, 6, 160, 8, 60, 10, 14, 12, 26, 14, 12, 16, 24, 18, 48, 20, 96, 22,
    192, 24, 72, 26, 16, 28, 32, 30,
];
pub(crate) const DUTIES: [u8; 4] = [0b0100_0000, 0b0110_0000, 0b0111_1000, 0b1001_1111];
/// The noise's and the DMC's periods, NTSC then PAL.
const NOISE_PERIODS: [[u16; 16]; 2] = [
    [4, 8, 16, 32, 64, 96, 128, 160, 202, 254, 380, 508, 762, 1016, 2034, 4068],
    [4, 8, 14, 30, 60, 88, 118, 148, 188, 236, 354, 472, 708, 944, 1890, 3778],
];
const DMC_RATES: [[u16; 16]; 2] = [
    [428, 380, 340, 320, 286, 254, 226, 214, 190, 160, 142, 128, 106, 84, 72, 54],
    [398, 354, 316, 298, 276, 236, 210, 190, 176, 148, 132, 118, 98, 78, 66, 50],
];

/// CPU cycles from the frame counter's reset to each of its steps, NTSC then PAL.
const STEPS: [[u32; 5]; 2] = [
    [7457, 14913, 22371, 29829, 37281],
    [8313, 16627, 24939, 33253, 41565],
];
/// CPU cycles from the reset sequence's start to the frame counter's restart.
const POWER_FRAME_DELAY: u8 = 1;

/// The console's non-linear mixer, as tables: the pulses by their summed levels, and the
/// triangle, noise and DMC by the usual weighted sum 3t + 2n + d.
pub(crate) struct Mix {
    pub pulse: [f32; 31],
    pub tnd: [f32; 203],
}

pub(crate) static MIX: Mix = Mix::new();

impl Mix {
    const fn new() -> Self {
        let mut pulse = [0f32; 31];
        let mut i = 1;
        while i < 31 {
            pulse[i] = 95.52 / (8128.0 / i as f32 + 100.0);
            i += 1;
        }
        let mut tnd = [0f32; 203];
        let mut i = 1;
        while i < 203 {
            tnd[i] = 163.67 / (24329.0 / i as f32 + 100.0);
            i += 1;
        }
        Self { pulse, tnd }
    }
}

#[derive(Clone, Debug, Default, PartialEq, Eq)]
pub(crate) struct Length {
    pub counter: u8,
    pub halt: bool,
    pub enabled: bool,
    pub pending_reload: Option<u8>,
    pub pending_halt: Option<bool>,
}

snapshot!(Length {
    counter: u8,
    halt: bool,
    enabled: bool,
    pending_reload: Option<u8>,
    pending_halt: Option<bool>,
});

impl Length {
    /// Whether a state's could be a running console's.
    pub fn sane(&self) -> bool {
        self.pending_reload.is_none_or(|index| index < 32)
    }

    pub fn clock(&mut self) {
        if self.counter > 0 && !self.halt {
            self.counter -= 1;
        }
    }

    /// Applies this cycle's writes after the frame counter has clocked, as the chip does: a
    /// reload in the cycle a clock takes a non-zero counter down is lost.
    pub fn settle(&mut self, clocked: bool, before: u8) {
        if let Some(index) = self.pending_reload.take()
            && self.enabled
            && !(clocked && before > 0)
        {
            self.counter = LENGTHS[index as usize];
        }
        if let Some(halt) = self.pending_halt.take() {
            self.halt = halt;
        }
    }

    pub fn set_enabled(&mut self, on: bool) {
        self.enabled = on;
        if !on {
            self.counter = 0;
        }
    }
}

#[derive(Clone, Debug, Default, PartialEq, Eq)]
pub(crate) struct Envelope {
    pub start: bool,
    divider: u8,
    decay: u8,
    /// The register's low six bits: loop (halt), constant, and the volume or period.
    pub reg: u8,
}

snapshot!(Envelope {
    start: bool,
    divider: u8,
    decay: u8,
    reg: u8,
});

impl Envelope {
    pub fn sane(&self) -> bool {
        self.divider < 16 && self.decay < 16 && self.reg < 0x40
    }

    pub fn clock(&mut self) {
        if self.start {
            self.start = false;
            self.decay = 15;
            self.divider = self.reg & 15;
        } else if self.divider == 0 {
            self.divider = self.reg & 15;
            if self.decay > 0 {
                self.decay -= 1;
            } else if self.reg & 0x20 != 0 {
                self.decay = 15;
            }
        } else {
            self.divider -= 1;
        }
    }

    pub fn volume(&self) -> u8 {
        if self.reg & 0x10 != 0 { self.reg & 15 } else { self.decay }
    }
}

#[derive(Clone, Debug, Default, PartialEq, Eq)]
struct Pulse {
    second: bool,
    duty: u8,
    step: u8,
    period: u16,
    timer: u16,
    envelope: Envelope,
    length: Length,
    sweep: u8,
    sweep_divider: u8,
    sweep_reload: bool,
}

snapshot!(Pulse {
    second: bool,
    duty: u8,
    step: u8,
    period: u16,
    timer: u16,
    envelope: Envelope,
    length: Length,
    sweep: u8,
    sweep_divider: u8,
    sweep_reload: bool,
});

impl Pulse {
    fn sane(&self) -> bool {
        self.duty < 4
            && self.step < 8
            && self.period < 0x800
            && self.timer < 0x800
            && self.sweep_divider < 8
            && self.envelope.sane()
            && self.length.sane()
    }

    fn write(&mut self, reg: u16, value: u8) {
        match reg {
            0 => {
                self.duty = value >> 6;
                self.envelope.reg = value & 0x3F;
                self.length.pending_halt = Some(value & 0x20 != 0);
            }
            1 => {
                self.sweep = value;
                self.sweep_reload = true;
            }
            2 => self.period = (self.period & 0x700) | value as u16,
            _ => {
                self.period = (self.period & 0xFF) | ((value as u16 & 7) << 8);
                self.length.pending_reload = Some(value >> 3);
                self.step = 0;
                self.envelope.start = true;
            }
        }
    }

    fn target(&self) -> u16 {
        let change = self.period >> (self.sweep & 7);
        if self.sweep & 0x08 != 0 {
            // The first pulse negates by ones' complement.
            self.period
                .wrapping_sub(change)
                .wrapping_sub(if self.second { 0 } else { 1 })
        } else {
            self.period + change
        }
    }

    fn muted(&self) -> bool {
        self.period < 8 || (self.sweep & 0x08 == 0 && self.target() > 0x7FF)
    }

    fn clock_sweep(&mut self) {
        if self.sweep_divider == 0 && self.sweep & 0x80 != 0 && self.sweep & 7 != 0 && !self.muted()
        {
            self.period = self.target() & 0x7FF;
        }
        if self.sweep_divider == 0 || self.sweep_reload {
            self.sweep_divider = (self.sweep >> 4) & 7;
            self.sweep_reload = false;
        } else {
            self.sweep_divider -= 1;
        }
    }

    /// Returns whether the output may have changed.
    #[inline]
    fn clock_timer(&mut self) -> bool {
        if self.timer == 0 {
            self.timer = self.period;
            self.step = (self.step + 1) & 7;
            true
        } else {
            self.timer -= 1;
            false
        }
    }

    /// Whether the output stays 0 whatever step the sequencer is on, until something other
    /// than the timer changes.
    #[inline]
    fn silent(&self) -> bool {
        self.length.counter == 0 || self.envelope.volume() == 0 || self.muted()
    }

    fn output(&self) -> u8 {
        if self.length.counter == 0 || self.muted() || DUTIES[self.duty as usize] << self.step & 0x80 == 0 {
            0
        } else {
            self.envelope.volume()
        }
    }
}

#[derive(Clone, Debug, Default, PartialEq, Eq)]
struct Triangle {
    control: u8,
    linear: u8,
    linear_reload: bool,
    period: u16,
    timer: u16,
    step: u8,
    length: Length,
}

snapshot!(Triangle {
    control: u8,
    linear: u8,
    linear_reload: bool,
    period: u16,
    timer: u16,
    step: u8,
    length: Length,
});

impl Triangle {
    fn sane(&self) -> bool {
        self.linear < 0x80
            && self.period < 0x800
            && self.timer < 0x800
            && self.step < 32
            && self.length.sane()
    }

    fn write(&mut self, reg: u16, value: u8) {
        match reg {
            0 => {
                self.control = value;
                self.length.pending_halt = Some(value & 0x80 != 0);
            }
            2 => self.period = (self.period & 0x700) | value as u16,
            3 => {
                self.period = (self.period & 0xFF) | ((value as u16 & 7) << 8);
                self.length.pending_reload = Some(value >> 3);
                self.linear_reload = true;
            }
            _ => {}
        }
    }

    fn clock_linear(&mut self) {
        if self.linear_reload {
            self.linear = self.control & 0x7F;
        } else if self.linear > 0 {
            self.linear -= 1;
        }
        if self.control & 0x80 == 0 {
            self.linear_reload = false;
        }
    }

    /// Whether its sequencer steps as its timer runs out.
    #[inline]
    fn sounding(&self) -> bool {
        self.linear > 0 && self.length.counter > 0
    }

    #[inline]
    fn clock_timer(&mut self) -> bool {
        if self.timer == 0 {
            self.timer = self.period;
            if self.sounding() {
                self.step = (self.step + 1) & 31;
                return true;
            }
        } else {
            self.timer -= 1;
        }
        false
    }

    fn output(&self) -> u8 {
        if self.step < 16 { 15 - self.step } else { self.step - 16 }
    }
}

#[derive(Clone, Debug, Default, PartialEq, Eq)]
struct Noise {
    mode: bool,
    period: u16,
    timer: u16,
    shift: u16,
    envelope: Envelope,
    length: Length,
}

snapshot!(Noise {
    mode: bool,
    period: u16,
    timer: u16,
    shift: u16,
    envelope: Envelope,
    length: Length,
});

impl Noise {
    fn sane(&self, pal: bool) -> bool {
        NOISE_PERIODS[pal as usize].contains(&self.period)
            && self.timer <= NOISE_PERIODS[pal as usize][15]
            && self.shift < 0x8000
            && self.envelope.sane()
            && self.length.sane()
    }

    fn write(&mut self, reg: u16, value: u8, pal: bool) {
        match reg {
            0 => {
                self.envelope.reg = value & 0x3F;
                self.length.pending_halt = Some(value & 0x20 != 0);
            }
            2 => {
                self.mode = value & 0x80 != 0;
                self.period = NOISE_PERIODS[pal as usize][(value & 15) as usize];
            }
            3 => {
                self.length.pending_reload = Some(value >> 3);
                self.envelope.start = true;
            }
            _ => {}
        }
    }

    #[inline]
    fn clock_timer(&mut self) -> bool {
        if self.timer == 0 {
            self.timer = self.period - 1;
            self.shift_once();
            true
        } else {
            self.timer -= 1;
            false
        }
    }

    #[inline]
    fn shift_once(&mut self) {
        let tap = if self.mode { 6 } else { 1 };
        let feedback = (self.shift ^ (self.shift >> tap)) & 1;
        self.shift = self.shift >> 1 | feedback << 14;
    }

    /// As many shifts at once.
    fn shift_by(&mut self, mut times: u32) {
        let tap = if self.mode { 6 } else { 1 };
        // The feedbacks up to the first that would take in another of them.
        let most = 15 - tap;
        while times > 0 {
            let n = times.min(most);
            let feedbacks = (self.shift ^ self.shift >> tap) & ((1 << n) - 1);
            self.shift = self.shift >> n | feedbacks << (15 - n);
            times -= n;
        }
    }

    /// Whether the output stays 0 whatever the shift register holds, until something other
    /// than the timer changes.
    #[inline]
    fn silent(&self) -> bool {
        self.length.counter == 0 || self.envelope.volume() == 0
    }

    fn output(&self) -> u8 {
        if self.length.counter == 0 || self.shift & 1 != 0 {
            0
        } else {
            self.envelope.volume()
        }
    }
}

#[derive(Clone, Debug, Default, PartialEq, Eq)]
struct Dmc {
    irq_enabled: bool,
    looping: bool,
    rate: u16,
    timer: u16,
    level: u8,
    sample_addr: u16,
    sample_len: u16,
    addr: u16,
    remaining: u16,
    buffer: Option<u8>,
    shift: u8,
    bits: u8,
    silent: bool,
    irq: bool,
    /// The CPU cycles until an enable's first fetch is asked for.
    start_delay: u8,
    /// A fetch asked for goes ahead even if playback stops before the DMA gets to it.
    scheduled: bool,
    /// Playback stopped as the output emptied the buffer: the reload still schedules.
    force_schedule: bool,
    /// Playback stopped the APU cycle before a reload would schedule: CPU cycles until the
    /// DMA that starts anyway, then is aborted after its halt cycle.
    abort_delay: u8,
    /// That aborted DMA wants its halt on the CPU's coming cycle.
    abort_due: bool,
}

snapshot!(Dmc {
    irq_enabled: bool,
    looping: bool,
    rate: u16,
    timer: u16,
    level: u8,
    sample_addr: u16,
    sample_len: u16,
    addr: u16,
    remaining: u16,
    buffer: Option<u8>,
    shift: u8,
    bits: u8,
    silent: bool,
    irq: bool,
    start_delay: u8,
    scheduled: bool,
    force_schedule: bool,
    abort_delay: u8,
    abort_due: bool,
});

impl Dmc {
    fn sane(&self, pal: bool) -> bool {
        DMC_RATES[pal as usize].contains(&self.rate)
            && self.timer <= DMC_RATES[pal as usize][0]
            && self.level < 0x80
            && (1..=8).contains(&self.bits)
            && self.start_delay < 8
            && self.abort_delay < 8
    }

    fn write(&mut self, reg: u16, value: u8, pal: bool) {
        match reg {
            0 => {
                self.irq_enabled = value & 0x80 != 0;
                self.looping = value & 0x40 != 0;
                self.rate = DMC_RATES[pal as usize][(value & 15) as usize];
                if !self.irq_enabled {
                    self.irq = false;
                }
            }
            1 => self.level = value & 0x7F,
            2 => self.sample_addr = 0xC000 | (value as u16) << 6,
            _ => self.sample_len = (value as u16) << 4 | 1,
        }
    }

    fn restart(&mut self) {
        self.addr = self.sample_addr;
        self.remaining = self.sample_len;
    }

    /// Whether the reader wants a byte fetched.
    fn wants_fetch(&self) -> bool {
        self.buffer.is_none() && self.remaining > 0 && self.start_delay == 0
    }

    fn fill(&mut self, value: u8) {
        self.scheduled = false;
        self.buffer = Some(value);
        self.addr = self.addr.wrapping_add(1) | 0x8000;
        if self.remaining == 0 {
            return;
        }
        self.remaining -= 1;
        if self.remaining == 0 {
            if self.looping {
                self.restart();
            } else {
                // Stopping here, just before the output takes this byte, still starts the
                // reload DMA, which is aborted after its halt.
                if self.bits == 1 && matches!(self.timer, 1 | 2) {
                    self.abort_delay = self.timer as u8 + 1;
                }
                if self.irq_enabled {
                    self.irq = true;
                }
            }
        }
    }

    #[inline]
    fn clock_timer(&mut self) -> bool {
        if self.timer > 0 {
            self.timer -= 1;
            return false;
        }
        self.output_clock();
        true
    }

    /// The output unit's step, as the timer runs out.
    fn output_clock(&mut self) {
        self.timer = self.rate - 1;
        if !self.silent {
            if self.shift & 1 != 0 {
                if self.level <= 125 {
                    self.level += 2;
                }
            } else if self.level >= 2 {
                self.level -= 2;
            }
        }
        self.shift >>= 1;
        if self.bits > 0 {
            self.bits -= 1;
        }
        if self.bits == 0 {
            self.bits = 8;
            match self.buffer.take() {
                Some(b) => {
                    self.silent = false;
                    self.shift = b;
                }
                None => self.silent = true,
            }
        }
    }
}

/// A high-pass that takes the mix's DC away, as the console's output does.
#[inline(always)]
fn dc_filter(level: f32, prev_in: f32, prev_out: f32) -> f32 {
    level - prev_in + 0.996 * prev_out
}

/// `sum` with `level` (not negative) added `times` over, each addition rounded.
#[inline]
fn add_times(mut sum: f32, level: f32, mut times: u32) -> f32 {
    while times >= 10 {
        sum += level;
        times -= 1;
        // While the sums share an exponent each addition rounds to the same step, but for an
        // exact tie, which goes by the sum's last bit.
        let step = (sum + level) - sum;
        let top = f32::from_bits((sum.to_bits() | 0x007F_FFFF) + 1);
        let tie = (level - step).abs() * 33_554_432.0 == top;
        let n = times.min((((top - sum) / step) as u32).saturating_sub(1));
        if step > 0.0 && n > 0 && !tie {
            sum += n as f32 * step;
            times -= n;
        } else if level == 0.0 {
            return sum;
        }
    }
    for _ in 0..times {
        sum += level;
    }
    sum
}

/// A level added up from nothing one cycle after another, for the levels lately heard: float
/// sums round at each step, so a product would not come out the same.
#[derive(Clone, Debug, PartialEq)]
struct Sums {
    levels: [f32; Self::SLOTS],
    sums: Box<[[f32; Self::LEN]; Self::SLOTS]>,
}

impl Sums {
    const SLOTS: usize = 256;
    /// A 48 kHz sample is 37 or 38 cycles long.
    const LEN: usize = 48;

    fn new() -> Self {
        // Every slot holds level 0's sums.
        Self { levels: [0.0; Self::SLOTS], sums: Box::new([[0.0; Self::LEN]; Self::SLOTS]) }
    }

    #[inline]
    fn of(&mut self, level: f32) -> &[f32; Self::LEN] {
        let slot = (level.to_bits().wrapping_mul(0x9E37_79B1) >> 24) as usize % Self::SLOTS;
        if self.levels[slot] != level {
            self.fill(slot, level);
        }
        &self.sums[slot]
    }

    #[cold]
    fn fill(&mut self, slot: usize, level: f32) {
        self.levels[slot] = level;
        let mut sum = 0.0;
        for s in self.sums[slot].iter_mut().skip(1) {
            sum += level;
            *s = sum;
        }
    }
}

/// The mix of cycles in a row, still to be summed.
#[derive(Clone, Debug, PartialEq)]
struct Wave {
    levels: Box<[f32; Self::ROOM]>,
    len: usize,
}

/// Rows as columns, in the two steps that vector shuffles take.
#[inline(always)]
fn turned([a, b, c, d]: [&[f32; 4]; 4]) -> [[f32; 4]; 4] {
    let low = |x: &[f32; 4], y: &[f32; 4]| [x[0], y[0], x[1], y[1]];
    let high = |x: &[f32; 4], y: &[f32; 4]| [x[2], y[2], x[3], y[3]];
    let (ac, bd) = (low(a, c), low(b, d));
    let (ac_high, bd_high) = (high(a, c), high(b, d));
    [low(&ac, &bd), high(&ac, &bd), low(&ac_high, &bd_high), high(&ac_high, &bd_high)]
}

impl Wave {
    /// Full enough to be summed.
    const FULL: usize = 2048;
    /// A run this long is not kept, but summed as one.
    const LONG: u32 = 512;
    /// Runs are written this many cycles at a time: most in one go.
    const STRIDE: usize = 32;
    /// With room for a run's last stride, and a sample read with a cycle too many.
    const ROOM: usize = Self::FULL + Self::LONG as usize + 64;

    fn new() -> Self {
        Self { levels: Box::new([0.0; Self::ROOM]), len: 0 }
    }

    #[inline(always)]
    fn push(&mut self, level: f32, cycles: u32) {
        let mut rest = self.levels[self.len..].as_chunks_mut::<{ Self::STRIDE }>().0.iter_mut();
        let mut left = cycles as i32;
        while left > 0 {
            if let Some(cycles) = rest.next() {
                *cycles = [level; Self::STRIDE];
            }
            left -= Self::STRIDE as i32;
        }
        self.len += cycles as usize;
    }
}

#[derive(Clone, Debug, PartialEq)]
pub struct Apu {
    pulse1: Pulse,
    pulse2: Pulse,
    triangle: Triangle,
    noise: Noise,
    dmc: Dmc,
    five_step: bool,
    irq_inhibit: bool,
    frame_irq: bool,
    /// A $4015 read has acknowledged the frame IRQ: it clears as the next get cycle starts.
    frame_irq_ack: bool,
    /// CPU cycles since the frame counter's reset.
    frame_cycle: u32,
    /// A $4017 write waiting to take effect, and the CPU cycles until it does.
    pending_frame: Option<(u8, u8)>,
    /// CPU cycles run, whose parity tells the APU's cycles apart.
    odd: bool,
    last_4017: u8,
    /// A length counter write waits for the end of its cycle.
    lengths_pending: bool,
    /// The next `frame_cycle` the frame counter does something on; 0 to find out.
    frame_next: u32,
    /// The channels' mix, `pulse + tnd`, as it last was, and whether it may have changed.
    level: f32,
    dirty: bool,
    /// The CPU's clock rate in 1/65536ths.
    hz16: u64,
    /// The CPU cycle (as the system counts them) of the next one on which something happens
    /// beyond timers counting down, and the first cycle whose countdowns are still to apply:
    /// the APU only hears of cycles when something happens or looks.
    pub next: u64,
    synced: u64,
    /// The board has no sound of its own: plain cycles' mix is added with the countdowns too.
    pub quiet: bool,
    /// The IRQ line and whether the DMC wants a DMA, as they stand after the last change.
    pub irq_line: bool,
    pub dma_line: bool,

    // Output: the mix summed over each output sample's CPU cycles.
    /// Output samples a second, in 1/65536ths, the whole CPU cycles in one, and how far the
    /// next sample is along.
    sample_rate: u64,
    sample_least: u64,
    sample_phase: u64,
    sum: f32,
    count: u32,
    sums: Sums,
    /// The mix of the cycles since those summed, on a board without sound of its own.
    wave: Wave,
    pub samples: Vec<f32>,
    /// `dc_filter`'s last sample, in and out.
    dc_prev_in: f32,
    dc_prev_out: f32,
    /// The 2A07's tables and timing in place of the 2A03's.
    pal: bool,
}

snapshot!(Apu {
    pulse1: Pulse,
    pulse2: Pulse,
    triangle: Triangle,
    noise: Noise,
    dmc: Dmc,
    five_step: bool,
    irq_inhibit: bool,
    frame_irq: bool,
    frame_irq_ack: bool,
    frame_cycle: u32,
    pending_frame: Option<(u8, u8)>,
    odd: bool,
    last_4017: u8,
    lengths_pending: bool,
    sample_phase: u64,
    sum: f32,
    count: u32,
    dc_prev_in: f32,
    dc_prev_out: f32,
} skip { sample_rate, sample_least, sums, wave, samples, pal, frame_next, level, dirty, hz16, next, synced, quiet, irq_line, dma_line });

impl Default for Apu {
    fn default() -> Self {
        Self::new()
    }
}

impl Apu {
    /// Whether a state's could be a running console's.
    pub fn sane(&self) -> bool {
        self.pulse1.sane()
            && self.pulse2.sane()
            && self.triangle.sane()
            && self.noise.sane(self.pal)
            && self.dmc.sane(self.pal)
            && self.frame_cycle <= STEPS[self.pal as usize][4] + 1
            && self.pending_frame.is_none_or(|(_, wait)| wait < 8)
            && self.sample_phase < self.hz16
            && self.count < 1 << 28
            // Far past the loudest, each cycle's 1 or so summed.
            && self.sum.abs() < 1e9
            && self.dc_prev_in.abs() < 1e3
            && self.dc_prev_out.abs() < 1e3
    }

    pub fn new() -> Self {
        Self {
            pulse1: Pulse::default(),
            pulse2: Pulse {
                second: true,
                ..Pulse::default()
            },
            triangle: Triangle::default(),
            noise: Noise {
                shift: 1,
                period: NOISE_PERIODS[0][0],
                ..Noise::default()
            },
            dmc: Dmc {
                rate: DMC_RATES[0][0],
                bits: 8,
                silent: true,
                ..Dmc::default()
            },
            five_step: false,
            irq_inhibit: false,
            frame_irq: false,
            frame_irq_ack: false,
            frame_cycle: 0,
            pending_frame: None,
            odd: false,
            last_4017: 0,
            lengths_pending: false,
            frame_next: 0,
            level: 0.0,
            dirty: true,
            hz16: (CPU_HZ as u64) << 16,
            next: 0,
            synced: 0,
            quiet: false,
            irq_line: false,
            dma_line: false,
            sample_rate: 48_000 << 16,
            sample_least: (CPU_HZ / 48_000) as u64,
            sample_phase: 0,
            sum: 0.0,
            sums: Sums::new(),
            wave: Wave::new(),
            count: 0,
            samples: Vec::new(),
            dc_prev_in: 0.0,
            dc_prev_out: 0.0,
            pal: false,
        }
    }

    pub fn set_pal(&mut self, pal: bool) {
        self.pal = pal;
        self.noise.period = NOISE_PERIODS[pal as usize][0];
        self.dmc.rate = DMC_RATES[pal as usize][0];
        self.hz16 = self.cpu_hz() << 16;
        self.find_sample_least();
    }

    fn find_sample_least(&mut self) {
        // No rate, no samples: never whole ones to take together.
        self.sample_least = self.hz16.checked_div(self.sample_rate).unwrap_or(u64::MAX);
    }

    fn cpu_hz(&self) -> u64 {
        if self.pal { PAL_CPU_HZ as u64 } else { CPU_HZ as u64 }
    }

    /// Power and the reset button: as if the last value written to $4017 (zero at power)
    /// were written again, with the CPU's reset sequence still to run.
    pub fn reset(&mut self, now: u64) {
        self.catch_up(now);
        self.write(0x4015, 0, now);
        self.frame_irq = false;
        self.dmc.irq = false;
        self.irq_inhibit = self.last_4017 & 0x40 != 0;
        self.five_step = self.last_4017 & 0x80 != 0;
        self.frame_cycle = 0;
        self.frame_next = 0;
        self.pending_frame = Some((self.last_4017, POWER_FRAME_DELAY));
        self.refresh();
    }

    pub fn set_sample_rate(&mut self, rate: f64, now: u64) {
        self.catch_up(now);
        self.sum_wave();
        self.soon(now);
        self.sample_rate = (rate * 65536.0) as u64;
        self.find_sample_least();
    }

    pub fn irq(&self) -> bool {
        self.irq_line
    }

    pub fn read_status(&mut self, now: u64) -> u8 {
        // Only an acknowledge that changes needs the next cycle looked at.
        let value = self.status();
        if !self.status_still() {
            self.frame_irq_ack = self.frame_irq;
            self.soon(now);
        }
        value
    }

    /// Whether a $4015 read acknowledges nothing new, and only reads.
    #[inline]
    pub fn status_still(&self) -> bool {
        self.frame_irq_ack == self.frame_irq
    }

    /// What $4015 reads. Nothing in it moves on a plain cycle, so no catching up.
    pub fn status(&self) -> u8 {
        (self.pulse1.length.counter > 0) as u8
            | ((self.pulse2.length.counter > 0) as u8) << 1
            | ((self.triangle.length.counter > 0) as u8) << 2
            | ((self.noise.length.counter > 0) as u8) << 3
            | ((self.dmc.remaining > 0) as u8) << 4
            | (self.frame_irq as u8) << 6
            | (self.dmc.irq as u8) << 7
    }

    pub fn write(&mut self, addr: u16, value: u8, now: u64) {
        if addr == 0x4011 && self.quiet {
            // A direct load (raw PCM writes it thousands of times a frame) only moves the
            // mix from this cycle on: no event needed when the plain cycles mix `level`.
            self.catch_up(now);
            self.dmc.level = value & 0x7F;
            if !self.dirty {
                self.level = self.fresh_level();
            }
            return;
        }
        self.catch_up(now);
        self.soon(now);
        self.write_reg(addr, value);
        self.refresh();
    }

    fn write_reg(&mut self, addr: u16, value: u8) {
        let reg = addr & 3;
        self.lengths_pending = true;
        self.dirty = true;
        match addr {
            0x4000..=0x4003 => self.pulse1.write(reg, value),
            0x4004..=0x4007 => self.pulse2.write(reg, value),
            0x4008..=0x400B => self.triangle.write(reg, value),
            0x400C..=0x400F => self.noise.write(reg, value, self.pal),
            0x4010..=0x4013 => self.dmc.write(reg, value, self.pal),
            0x4015 => {
                self.pulse1.length.set_enabled(value & 1 != 0);
                self.pulse2.length.set_enabled(value & 2 != 0);
                self.triangle.length.set_enabled(value & 4 != 0);
                self.noise.length.set_enabled(value & 8 != 0);
                self.dmc.irq = false;
                if value & 0x10 == 0 {
                    let dmc = &mut self.dmc;
                    if dmc.remaining > 0 && dmc.buffer.is_some() && dmc.bits == 1 {
                        // The output empties the buffer at the end of the cycle `timer` on.
                        match dmc.timer {
                            0 => dmc.force_schedule = true,
                            1 | 2 => dmc.abort_delay = dmc.timer as u8 + 1,
                            _ => {}
                        }
                    }
                    dmc.remaining = 0;
                } else if self.dmc.remaining == 0 {
                    self.dmc.restart();
                    // The load DMA halts the CPU 2 APU cycles on: on the 4th CPU cycle after a
                    // write in a get cycle (AccuracyCoin DMA + $2002 Read), the 3rd after a put.
                    self.dmc.start_delay = if self.odd { 3 } else { 4 };
                }
            }
            0x4017 => {
                self.last_4017 = value;
                self.irq_inhibit = value & 0x40 != 0;
                if self.irq_inhibit {
                    self.frame_irq = false;
                }
                // The new mode takes over 3 or 4 cycles later, by the APU cycle the write
                // landed in.
                self.pending_frame = Some((value, if self.odd { 3 } else { 4 }));
            }
            _ => {}
        }
    }

    /// Whether the DMC wants a sample byte, and at what address.
    pub fn dmc_request(&self) -> Option<u16> {
        (self.dmc.scheduled || self.dmc.wants_fetch()).then_some(self.dmc.addr)
    }

    /// Whether the DMC wants a DMA on the CPU's next read, a fetch or an aborted one's halt.
    #[inline]
    pub fn dma_wanted(&self) -> bool {
        self.dma_line
    }

    /// Takes the halt an aborted DMC DMA wants on the coming cycle, if it is due.
    pub fn take_dmc_abort(&mut self, now: u64) -> bool {
        if !self.dmc.abort_due {
            return false;
        }
        self.catch_up(now);
        self.soon(now);
        self.dmc.abort_due = false;
        self.refresh();
        true
    }

    pub fn dmc_fill(&mut self, value: u8, now: u64) {
        self.catch_up(now);
        self.soon(now);
        self.dmc.fill(value);
        self.dirty = true;
        self.refresh();
    }

    fn quarter(&mut self) {
        self.pulse1.envelope.clock();
        self.pulse2.envelope.clock();
        self.noise.envelope.clock();
        self.triangle.clock_linear();
    }

    fn half(&mut self) {
        self.pulse1.length.clock();
        self.pulse2.length.clock();
        self.triangle.length.clock();
        self.noise.length.clock();
        self.pulse1.clock_sweep();
        self.pulse2.clock_sweep();
    }

    /// Runs CPU cycle `now`; `expansion` is what the cartridge's sound adds to the mix now.
    /// Plain cycles, on which only timers count down, only add to the mix; their countdowns
    /// are applied in one go before the next cycle that does more, or before anything looks.
    #[inline]
    pub fn tick(&mut self, expansion: f32, now: u64) {
        if now >= self.next {
            self.event(now, expansion);
        } else {
            self.mix(expansion);
        }
    }

    /// Cycle `now`, the one `next` names: the plain cycles before it applied (and, for a
    /// board without sound, their mix added), then all of it.
    #[cold]
    #[inline(never)]
    pub fn event(&mut self, now: u64, expansion: f32) {
        self.catch_up(now);
        self.full_cycle();
        self.synced = now + 1;
        self.mix(expansion);
        self.next = now + self.horizon() as u64;
        self.refresh();
    }

    /// Something outside changed the APU during cycle `now`: look again as it ends.
    #[inline]
    fn soon(&mut self, now: u64) {
        self.next = now;
    }

    #[inline]
    fn refresh(&mut self) {
        self.irq_line = (self.frame_irq && !self.irq_inhibit) || self.dmc.irq;
        self.dma_line = self.dmc.scheduled || self.dmc.abort_due || self.dmc.wants_fetch();
    }

    /// After a state's load: the countdowns are the state's, so look again at the next cycle.
    pub fn resync(&mut self, now: u64) {
        self.synced = now;
        self.soon(now);
        self.frame_next = 0;
        self.dirty = true;
        self.refresh();
    }

    /// Applies the plain cycles counted so far.
    #[inline]
    pub fn catch_up(&mut self, now: u64) {
        let k = (now - self.synced) as u32;
        self.synced = now;
        if k == 0 {
            return;
        }
        if self.quiet {
            self.sound(k);
        }
        self.frame_cycle += k;
        // What sounds has had its countdowns with the mix.
        let sounded = self.quiet;
        let tri = &mut self.triangle;
        if tri.sounding() {
            if !sounded {
                tri.timer -= k as u16;
            }
        } else {
            // A triangle that does not step reloads its timer all the same.
            let (t, period) = (tri.timer as u32, tri.period as u32);
            tri.timer = if k <= t { t - k } else { period - (k - t - 1) % (period + 1) } as u16;
        }
        let noise = &mut self.noise;
        if noise.silent() {
            // Silent noise still shifts its register as its timer runs out.
            let (t, period) = (noise.timer as u32, noise.period as u32);
            if k <= t {
                noise.timer = (t - k) as u16;
            } else {
                let m = k - t - 1;
                noise.timer = (period - 1 - m % period) as u16;
                noise.shift_by(m / period + 1);
            }
        } else if !sounded {
            noise.timer -= k as u16;
        }
        let odd_cycles = if self.odd { k.div_ceil(2) } else { k / 2 };
        for p in [&mut self.pulse1, &mut self.pulse2] {
            if p.silent() {
                // A silent pulse's sequencer still steps as its timer runs out.
                let (t, period) = (p.timer as u32, p.period as u32);
                if odd_cycles <= t {
                    p.timer = (t - odd_cycles) as u16;
                } else {
                    let m = odd_cycles - t - 1;
                    p.timer = (period - m % (period + 1)) as u16;
                    p.step = ((p.step as u32 + 1 + m / (period + 1)) & 7) as u8;
                }
            } else if !sounded {
                p.timer -= odd_cycles as u16;
            }
        }
        if !sounded {
            self.dmc.timer -= k as u16;
        }
        if self.dmc.start_delay > 0 {
            self.dmc.start_delay -= k as u8;
        }
        if self.dmc.abort_delay > 0 {
            self.dmc.abort_delay -= k as u8;
        }
        if k & 1 != 0 {
            self.odd = !self.odd;
        }
    }


    /// Mixes `k` plain cycles on a board without sound of its own: runs of one level, up to the
    /// next step of whatever sounds. No step here is an event: what ends one of the DMC's
    /// bytes, or changes a length or a volume, is, and comes after.
    fn sound(&mut self, k: u32) {
        const NEVER: u32 = u32::MAX;
        // Cycles until each channel's timer runs out, 0 for on the next one: the level that
        // cycle mixes is already the new one.
        let odd = !self.odd as u32;
        let pulse = |p: &Pulse| {
            let silent = p.silent();
            let duty = DUTIES[p.duty as usize];
            // The levels of the eight steps, a byte each.
            let levels: [u8; 8] = std::array::from_fn(|step| {
                if silent || duty << step & 0x80 == 0 { 0 } else { p.envelope.volume() }
            });
            let to = if silent { NEVER } else { 2 * p.timer as u32 + odd };
            (to, levels, p.step as usize, 2 * (p.period as u32 + 1))
        };
        let (mut to_pulse1, levels1, mut step1, period1) = pulse(&self.pulse1);
        let (mut to_pulse2, levels2, mut step2, period2) = pulse(&self.pulse2);
        let pulses_sound = to_pulse1.min(to_pulse2) != NEVER;
        let tri = &self.triangle;
        let tri_sounds = tri.sounding();
        let mut to_triangle = if tri_sounds { tri.timer as u32 } else { NEVER };
        let (mut tri_step, tri_period) = (tri.step, tri.period as u32 + 1);
        let noise = &self.noise;
        let noise_sounds = !noise.silent();
        let mut to_noise = if noise_sounds { noise.timer as u32 } else { NEVER };
        // Mixed at twice the volume, while the register's low bit is clear.
        let noise_levels = [if noise_sounds { 2 * noise.envelope.volume() as usize } else { 0 }, 0];
        let (mut shift, noise_period) = (noise.shift, noise.period as u32);
        let tap = if noise.mode { 6 } else { 1 };
        // A DMC without a byte only counts its bits.
        let dmc_sounds = !self.dmc.silent;
        let mut to_dmc = if dmc_sounds { self.dmc.timer as u32 } else { NEVER };
        let (mut dmc_level, mut dmc_shift, mut dmc_bits) =
            (self.dmc.level, self.dmc.shift, self.dmc.bits);
        let dmc_rate = self.dmc.rate as u32;

        let mut left = k;
        let mut run = 0;
        let mut level = self.level;
        loop {
            let m = to_pulse1.min(to_pulse2).min(to_triangle.min(to_noise)).min(to_dmc).min(left);
            run += m;
            left -= m;
            // NEVER stays far away: a run is a frame counter's step at the most.
            to_pulse1 -= m;
            to_pulse2 -= m;
            to_triangle -= m;
            to_noise -= m;
            to_dmc -= m;
            if left == 0 {
                break;
            }
            // Which of them step is hard to foretell, as is where the noise and the DMC go:
            // all do, or stay as they were, without a branch.
            if tri_sounds {
                let steps = to_triangle == 0;
                tri_step = (tri_step + steps as u8) & 31;
                to_triangle = select_unpredictable(steps, tri_period, to_triangle);
            }
            if pulses_sound {
                let (steps1, steps2) = (to_pulse1 == 0, to_pulse2 == 0);
                step1 = (step1 + steps1 as usize) & 7;
                step2 = (step2 + steps2 as usize) & 7;
                to_pulse1 = select_unpredictable(steps1, period1, to_pulse1);
                to_pulse2 = select_unpredictable(steps2, period2, to_pulse2);
            }
            if noise_sounds {
                let steps = to_noise == 0;
                let next = shift >> 1 | ((shift ^ shift >> tap) & 1) << 14;
                shift = select_unpredictable(steps, next, shift);
                to_noise = select_unpredictable(steps, noise_period, to_noise);
            }
            if dmc_sounds {
                // Never the step that ends a byte, which is an event.
                let steps = to_dmc == 0;
                let up = dmc_shift & 1 != 0;
                let to = select_unpredictable(up, dmc_level + 2, dmc_level.wrapping_sub(2));
                // Past either end it stays.
                let to = select_unpredictable(to <= 127, to, dmc_level);
                dmc_level = select_unpredictable(steps, to, dmc_level);
                dmc_shift >>= steps as u32;
                dmc_bits -= steps as u8;
                to_dmc = select_unpredictable(steps, dmc_rate, to_dmc);
            }
            let pulses = levels1[step1 & 7] + levels2[step2 & 7];
            let triangle = if tri_step < 16 { 15 - tri_step } else { tri_step - 16 };
            let noise = noise_levels[(shift & 1) as usize];
            let tnd = 3 * triangle as usize + noise + dmc_level as usize;
            let now = MIX.pulse[pulses as usize] + MIX.tnd[tnd];
            // As hard to foretell under noise, and then not worth it.
            if noise_sounds || now != level {
                self.run_of(level, run);
                run = 0;
                level = now;
            }
        }
        self.run_of(level, run);
        self.level = level;
        if pulses_sound {
            if !self.pulse1.silent() {
                self.pulse1.timer = (to_pulse1 >> 1) as u16;
                self.pulse1.step = step1 as u8;
            }
            if !self.pulse2.silent() {
                self.pulse2.timer = (to_pulse2 >> 1) as u16;
                self.pulse2.step = step2 as u8;
            }
        }
        if tri_sounds {
            self.triangle.timer = to_triangle as u16;
            self.triangle.step = tri_step;
        }
        if noise_sounds {
            self.noise.timer = to_noise as u16;
            self.noise.shift = shift;
        }
        let dmc = &mut self.dmc;
        if dmc_sounds {
            dmc.timer = to_dmc as u16;
            (dmc.level, dmc.shift, dmc.bits) = (dmc_level, dmc_shift, dmc_bits);
        } else if k <= dmc.timer as u32 {
            dmc.timer -= k as u16;
        } else {
            let past = k - dmc.timer as u32 - 1;
            let steps = past / dmc.rate as u32 + 1;
            dmc.timer = dmc.rate - 1 - (past % dmc.rate as u32) as u16;
            dmc.bits -= steps as u8;
            dmc.shift >>= steps;
        }
    }

    /// `cycles` more of one level, on a board without sound of its own.
    #[inline(always)]
    fn run_of(&mut self, level: f32, cycles: u32) {
        if cycles >= Wave::LONG {
            self.sum_wave();
            self.hold(level, cycles);
        } else {
            self.wave.push(level, cycles);
            if self.wave.len >= Wave::FULL {
                // What does not fill eight samples waits for more.
                let at = self.sum_eights();
                self.wave.levels.copy_within(at..self.wave.len, 0);
                self.wave.len -= at;
            }
        }
    }

    /// Sums the wave kept so far, exactly as adding its cycles one by one.
    #[inline(never)]
    pub fn sum_wave(&mut self) {
        let mut at = self.sum_eights();
        let len = std::mem::take(&mut self.wave.len);
        while at < len {
            at = self.sum_part(at, len);
        }
    }

    /// Sums the wave's samples up to the last whole eight, or all of it where they can't be
    /// taken by eights; returns how far that goes.
    fn sum_eights(&mut self) -> usize {
        const LONGEST: usize = 42;
        let len = self.wave.len;
        let at = if self.count > 0 { self.sum_part(0, len) } else { 0 };
        let mut at = match self.sample_least {
            34 => self.sum_samples::<35>(at, len),
            35 => self.sum_samples::<36>(at, len),
            36 => self.sum_samples::<37>(at, len),
            37 => self.sum_samples::<38>(at, len),
            38 => self.sum_samples::<39>(at, len),
            39 => self.sum_samples::<40>(at, len),
            40 => self.sum_samples::<41>(at, len),
            41 => self.sum_samples::<LONGEST>(at, len),
            _ => at,
        };
        // More left than eights leave: a rate not above, or one just turned down, whose first
        // sample can be shorter than the others.
        if len - at >= 8 * LONGEST {
            while at < len {
                at = self.sum_part(at, len);
            }
        }
        at
    }

    /// The wave from `at` up to the end of the sample under way, or to `len`.
    fn sum_part(&mut self, at: usize, len: usize) -> usize {
        let to = self.to_sample() as usize;
        let end = len.min(at.saturating_add(to));
        for level in &self.wave.levels[at..end] {
            self.sum += level;
        }
        self.count += (end - at) as u32;
        self.sample_phase += self.sample_rate * (end - at) as u64;
        if end - at == to {
            self.end_sample();
        }
        end
    }

    /// The wave's whole samples from `at`, a sample's start, eight side by side: their sums
    /// have nothing to wait for in each other. A sample is `MOST` cycles long or one less.
    fn sum_samples<const MOST: usize>(&mut self, mut at: usize, len: usize) -> usize {
        let short = self.hz16 - self.sample_rate * (MOST as u64 - 1);
        while at + 8 * MOST <= len && self.sample_phase < self.sample_rate {
            let mut long = [false; 8];
            let starts: [usize; 8] = std::array::from_fn(|i| {
                let start = at;
                // The phase is within a cycle's worth here.
                long[i] = self.sample_phase < short;
                self.sample_phase += if long[i] { self.sample_rate } else { 0 };
                self.sample_phase -= short;
                at += MOST - 1 + long[i] as usize;
                start
            });
            let samples: [&[f32; MOST]; 8] =
                starts.map(|from| self.wave.levels[from..].first_chunk().expect("the wave's room"));
            let mut sums = [0.0f32; 8];
            // Four cycles of each at a time: that turned on its side is far less to load.
            let fours = (MOST - 1) / 4;
            for four in 0..fours {
                let of = |i: usize| -> &[f32; 4] { &samples[i].as_chunks().0[four] };
                let left = turned([of(0), of(1), of(2), of(3)]);
                let right = turned([of(4), of(5), of(6), of(7)]);
                for (left, right) in left.iter().zip(&right) {
                    for i in 0..4 {
                        sums[i] += left[i];
                        sums[4 + i] += right[i];
                    }
                }
            }
            for cycle in 4 * fours..MOST - 1 {
                for (sum, sample) in sums.iter_mut().zip(&samples) {
                    *sum += sample[cycle];
                }
            }
            for i in 0..8 {
                // 0.0 for a short one's, without a branch.
                let last = samples[i][MOST - 1].to_bits() & (long[i] as u32).wrapping_neg();
                sums[i] += f32::from_bits(last);
            }
            for i in 0..8 {
                sums[i] /= if long[i] { MOST as f32 } else { (MOST - 1) as f32 };
            }
            let outs = sums.map(|mean| {
                self.dc_prev_out = dc_filter(mean, self.dc_prev_in, self.dc_prev_out);
                self.dc_prev_in = mean;
                self.dc_prev_out
            });
            self.samples.extend_from_slice(&outs);
        }
        at
    }

    /// Adds `cycles` of one level to the output, exactly as adding them one by one: a sample
    /// that starts on the level takes the sums from `Sums`.
    #[inline]
    fn hold(&mut self, level: f32, mut cycles: u32) {
        if self.count > 0 {
            // The rest of the sample under way.
            let to = self.to_sample();
            let m = cycles.min(to);
            self.sum = add_times(self.sum, level, m);
            self.count += m;
            self.sample_phase += self.sample_rate * m as u64;
            cycles -= m;
            if m == to {
                self.end_sample();
            }
        }
        // Just after the rate is turned down, a sample can be shorter than `sample_least`.
        if cycles as u64 > self.sample_least && self.sample_phase < self.sample_rate {
            cycles = self.hold_samples(level, cycles);
        }
        while cycles > 0 {
            let to = self.to_sample();
            let m = cycles.min(to);
            self.sum = if (m as usize) < Sums::LEN {
                self.sums.of(level)[m as usize]
            } else {
                add_times(0.0, level, m)
            };
            self.count = m;
            self.sample_phase += self.sample_rate * m as u64;
            cycles -= m;
            if m == to {
                self.end_sample();
            }
        }
    }

    /// The whole samples of `cycles` of one level, from a sample's start; returns the cycles
    /// left. A sample is `sample_least` cycles long or one more.
    #[inline(never)]
    fn hold_samples(&mut self, level: f32, mut cycles: u32) -> u32 {
        let least = self.sample_least as u32;
        if least as usize + 1 >= Sums::LEN {
            return cycles;
        }
        let sums = self.sums.of(level);
        let means = [0, 1].map(|more| sums[(least + more) as usize] / (least + more) as f32);
        let short = self.hz16 - self.sample_rate * least as u64;
        let (mut prev_in, mut prev_out) = (self.dc_prev_in, self.dc_prev_out);
        while cycles > least {
            // The phase is within a cycle's worth here.
            let more = (self.sample_phase < short) as u32;
            self.sample_phase = self.sample_phase + self.sample_rate * more as u64 - short;
            cycles -= least + more;
            let mean = means[more as usize];
            let out = dc_filter(mean, prev_in, prev_out);
            (prev_in, prev_out) = (mean, out);
            self.samples.push(out);
        }
        (self.dc_prev_in, self.dc_prev_out) = (prev_in, prev_out);
        cycles
    }

    /// Cycles to the end of the sample under way.
    #[inline]
    fn to_sample(&self) -> u32 {
        let to = (self.hz16 - self.sample_phase).div_ceil(self.sample_rate).max(1);
        to.min(u32::MAX as u64) as u32
    }

    /// Cycles from now to the next one on which more than a countdown happens.
    fn horizon(&self) -> u32 {
        if self.lengths_pending
            || self.pending_frame.is_some()
            || self.dmc.abort_due
            || self.sample_rate == 0
        {
            return 1;
        }
        let mut until = self.frame_next.saturating_sub(self.frame_cycle).max(1);
        if !self.quiet {
            // The cycle that ends the next output sample, which only `mix` ends on a board
            // with sound of its own.
            until = until.min(self.to_sample());
        }
        if self.frame_irq_ack {
            until = until.min(if self.odd { 1 } else { 2 });
        }
        // Without sound of the board's own, `sound` takes the channels' steps as it goes.
        if !self.quiet {
            if self.triangle.sounding() {
                until = until.min(self.triangle.timer as u32 + 1);
            }
            if !self.noise.silent() {
                until = until.min(self.noise.timer as u32 + 1);
            }
            for p in [&self.pulse1, &self.pulse2] {
                if !p.silent() {
                    until = until.min(2 * p.timer as u32 + if self.odd { 1 } else { 2 });
                }
            }
        }
        // The DMC's output steps; without sound of the board's own, only the one that ends a
        // byte (and may want the next) is an event.
        let dmc_next = self.dmc.timer as u32 + 1;
        until = until.min(if self.quiet {
            dmc_next + self.dmc.rate as u32 * (self.dmc.bits.max(1) as u32 - 1)
        } else {
            dmc_next
        });
        if self.dmc.start_delay > 0 {
            until = until.min(self.dmc.start_delay as u32);
        }
        if self.dmc.abort_delay > 0 {
            until = until.min(self.dmc.abort_delay as u32);
        }
        until
    }

    /// Everything one CPU cycle does but the mix.
    fn full_cycle(&mut self) {
        self.frame_cycle += 1;
        if self.frame_cycle >= self.frame_next
            || self.lengths_pending
            || self.pending_frame.is_some()
            || (self.frame_irq_ack && self.odd)
        {
            self.frame_tick();
        }

        // The triangle's, the noise's and the DMC's periods count CPU cycles; the pulses' count APU cycles.
        let mut changed = self.triangle.clock_timer();
        changed |= self.noise.clock_timer();
        if self.odd {
            changed |= self.pulse1.clock_timer();
            changed |= self.pulse2.clock_timer();
        }
        changed |= self.dmc.clock_timer();
        self.dirty |= changed;
        if self.dmc.start_delay > 0 {
            self.dmc.start_delay -= 1;
        }
        if self.dmc.wants_fetch() || (self.dmc.force_schedule && self.dmc.buffer.is_none()) {
            self.dmc.scheduled = true;
            self.dmc.force_schedule = false;
        }
        self.dmc.abort_due = false;
        if self.dmc.abort_delay > 0 {
            self.dmc.abort_delay -= 1;
            self.dmc.abort_due = self.dmc.abort_delay == 0;
        }
        self.odd = !self.odd;
    }

    /// The frame counter's part of a cycle, on the cycles it or a write does something.
    #[cold]
    #[inline(never)]
    fn frame_tick(&mut self) {
        self.dirty = true;
        let before = [
            self.pulse1.length.counter,
            self.pulse2.length.counter,
            self.triangle.length.counter,
            self.noise.length.counter,
        ];
        let mut half_clocked = false;

        // An acknowledged frame IRQ clears as a get cycle starts, unless the frame counter
        // raises it again in the same cycle.
        if self.frame_irq_ack && self.odd {
            self.frame_irq_ack = false;
            self.frame_irq = false;
        }
        let c = self.frame_cycle;
        let [step1, step2, step3, step4, step5] = STEPS[self.pal as usize];
        if !self.five_step {
            if c == step1 || c == step3 {
                self.quarter();
            } else if c == step2 {
                self.quarter();
                self.half();
                half_clocked = true;
            } else if c == step4 - 1 {
                // The first two cycles set the flag even with the IRQ inhibited, the third
                // clears it then; the IRQ itself only goes out uninhibited.
                self.frame_irq = true;
            } else if c == step4 {
                self.frame_irq = true;
                self.quarter();
                self.half();
                half_clocked = true;
            } else if c == step4 + 1 {
                self.frame_irq = !self.irq_inhibit;
                self.frame_cycle = 0;
            }
        } else if c == step1 || c == step3 {
            self.quarter();
        } else if c == step2 || c == step5 {
            self.quarter();
            self.half();
            half_clocked = true;
        } else if c == step5 + 1 {
            self.frame_cycle = 0;
        }

        if let Some((value, wait)) = self.pending_frame {
            if wait <= 1 {
                self.pending_frame = None;
                self.five_step = value & 0x80 != 0;
                self.frame_cycle = 0;
                if self.five_step {
                    self.quarter();
                    self.half();
                    half_clocked = true;
                }
            } else {
                self.pending_frame = Some((value, wait - 1));
            }
        }

        if self.lengths_pending {
            self.lengths_pending = false;
            self.pulse1.length.settle(half_clocked, before[0]);
            self.pulse2.length.settle(half_clocked, before[1]);
            self.triangle.length.settle(half_clocked, before[2]);
            self.noise.length.settle(half_clocked, before[3]);
        }

        // The next cycle the counter acts on.
        let c = self.frame_cycle;
        let events: &[u32] = if self.five_step {
            &[step1, step2, step3, step5, step5 + 1]
        } else {
            &[step1, step2, step3, step4 - 1, step4, step4 + 1]
        };
        self.frame_next = events.iter().copied().find(|&e| e > c).unwrap_or(u32::MAX);
    }

    #[inline]
    fn mix(&mut self, expansion: f32) {
        if self.dirty {
            self.dirty = false;
            self.level = self.fresh_level();
        }
        if self.quiet {
            return self.run_of(self.level, 1);
        }
        self.sum += self.level + expansion;
        self.count += 1;
        self.sample_phase += self.sample_rate;
        if self.sample_phase >= self.hz16 {
            self.end_sample();
        }
    }

    /// The channels' mix as they stand.
    fn fresh_level(&self) -> f32 {
        let pulse = MIX.pulse[(self.pulse1.output() + self.pulse2.output()) as usize];
        let tnd = MIX.tnd[3 * self.triangle.output() as usize
            + 2 * self.noise.output() as usize
            + self.dmc.level as usize];
        pulse + tnd
    }

    /// An output sample's last cycle: the mean of its cycles, through the DC filter.
    fn end_sample(&mut self) {
        self.sample_phase -= self.hz16;
        let level = self.sum / self.count as f32;
        self.sum = 0.0;
        self.count = 0;
        let out = dc_filter(level, self.dc_prev_in, self.dc_prev_out);
        self.dc_prev_in = level;
        self.dc_prev_out = out;
        self.samples.push(out);
    }
}

#[cfg(test)]
mod tests {
    use super::add_times;

    #[test]
    fn adding_at_once_rounds_as_one_by_one() {
        let mut bits = 1u32;
        let mut random = || {
            bits ^= bits << 13;
            bits ^= bits >> 17;
            bits ^= bits << 5;
            bits
        };
        for round in 0..200_000 {
            let level = match round & 3 {
                // Few bits set, for ties.
                0 => (random() & 7) as f32 / 1024.0 + (random() & 1) as f32 / 33_554_432.0,
                1 => 0.0,
                _ => (random() >> 8) as f32 / 16_777_216.0,
            };
            let start = if round & 4 == 0 { 0.0 } else { (random() >> 8) as f32 / 524_288.0 };
            let times = random() % 60;
            let one_by_one = (0..times).fold(start, |sum, _| sum + level);
            let at_once = add_times(start, level, times);
            assert_eq!(at_once.to_bits(), one_by_one.to_bits(), "{start} + {times} * {level}");
        }
    }
}
