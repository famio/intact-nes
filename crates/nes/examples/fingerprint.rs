//! Hashes every frame and audio sample a ROM makes over some frames, to check that a change
//! leaves what the core does as it was: `fingerprint <frames> <rom.nes>...`. FNV-1a over
//! words. Start is pressed at frame 60, then from frame 300 the pad follows a fixed
//! pseudo-random pattern, and a state is saved and loaded back at frame 400, so input and
//! states take part too.
use intact_nes::{Buttons, Nes};

fn main() {
    let mut args = std::env::args().skip(1);
    let frames: u32 = args
        .next()
        .and_then(|n| n.parse().ok())
        .expect("a frame count");
    for path in args {
        let name = std::path::Path::new(&path)
            .strip_prefix(std::env::var("FINGERPRINT_ROOT").unwrap_or_default())
            .unwrap_or(std::path::Path::new(&path))
            .to_string_lossy()
            .replace(' ', "_");
        let Ok(mut nes) = Nes::new(std::fs::read(&path).expect("the ROM"), None, 48_000) else {
            continue;
        };
        let (mut video, mut audio) = (Fnv::default(), Fnv::default());
        let mut samples = Vec::new();
        let mut seed = 0x1234_5678u32;
        let mut pad = Buttons::default();
        for frame in 0..frames {
            if (60..=62).contains(&frame) {
                pad = Buttons { start: true, ..Buttons::default() };
            } else if frame >= 300 && frame % 8 == 0 {
                seed = seed.wrapping_mul(1_664_525).wrapping_add(1_013_904_223);
                let b = seed >> 24;
                pad = Buttons {
                    a: b & 1 != 0,
                    b: b & 2 != 0,
                    select: false,
                    start: false,
                    up: b & 0x0C == 4,
                    down: b & 0x0C == 8,
                    left: b & 0x30 == 0x10,
                    right: b & 0x30 == 0x20,
                };
            } else if frame == 63 {
                pad = Buttons::default();
            }
            nes.set_buttons(0, pad);
            if frame == 400 {
                let mut state = Vec::new();
                nes.save_state(&mut state);
                nes.load_state(&state).expect("its own state");
            }
            nes.run_frame();
            video.add(nes.frame());
            samples.clear();
            nes.drain_audio(&mut samples);
            let bytes: Vec<u8> = samples.iter().flat_map(|s| s.to_le_bytes()).collect();
            audio.add(&bytes);
        }
        println!("{name:<60} {:016x} {:016x}", video.0, audio.0);
    }
}

struct Fnv(u64);

impl Default for Fnv {
    fn default() -> Self {
        Self(0xCBF2_9CE4_8422_2325)
    }
}

impl Fnv {
    fn add(&mut self, bytes: &[u8]) {
        let (words, rest) = bytes.as_chunks::<8>();
        for word in words
            .iter()
            .map(|w| u64::from_le_bytes(*w))
            .chain(rest.iter().map(|&b| b as u64))
        {
            self.0 = (self.0 ^ word).wrapping_mul(0x100_0000_01B3);
        }
    }
}
