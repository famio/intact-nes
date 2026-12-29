//! Times the core: `cargo run --release --example bench -- <rom.nes> [frames] [warm]`.
//! Prints µs, and on macOS host cycles and instructions, a frame over the timed frames only.
//! Each frame is run, coloured and its sound drained, as a player would; no buttons are pressed.
use intact_nes::Nes;

#[cfg(target_os = "macos")]
fn counters() -> (u64, u64) {
    #[repr(C)]
    struct RusageInfoV4 {
        fields: [u64; 37],
    }
    unsafe extern "C" {
        fn proc_pid_rusage(pid: i32, flavor: i32, buffer: *mut RusageInfoV4) -> i32;
        fn getpid() -> i32;
    }
    let mut info = RusageInfoV4 { fields: [0; 37] };
    // Flavor 4 is RUSAGE_INFO_V4; ri_instructions and ri_cycles are words 31 and 32.
    unsafe { proc_pid_rusage(getpid(), 4, &mut info) };
    (info.fields[32], info.fields[31])
}

#[cfg(not(target_os = "macos"))]
fn counters() -> (u64, u64) {
    (0, 0)
}

fn main() {
    let mut args = std::env::args().skip(1);
    let rom = std::fs::read(args.next().expect("a ROM's path")).expect("the ROM");
    let frames: u32 = args.next().and_then(|n| n.parse().ok()).unwrap_or(3000);
    let warm: u32 = args.next().and_then(|n| n.parse().ok()).unwrap_or(120);
    let mut nes = Nes::new(rom, None, 48_000).expect("a ROM the core runs");
    let mut audio = Vec::new();
    let mut run = |nes: &mut Nes| {
        nes.run_frame();
        audio.clear();
        nes.drain_audio(&mut audio);
    };
    for _ in 0..warm {
        run(&mut nes);
    }
    let (c0, i0) = counters();
    let started = std::time::Instant::now();
    for _ in 0..frames {
        run(&mut nes);
    }
    let each = started.elapsed().as_secs_f64() * 1e6 / frames as f64;
    let (c1, i1) = counters();
    let n = frames as f64 * 1e3;
    println!(
        "{each:.1} us {:.1} kcyc {:.1} kins",
        (c1 - c0) as f64 / n,
        (i1 - i0) as f64 / n
    );
}
