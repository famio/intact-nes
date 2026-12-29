//! Runs test ROMs that report through $6000: blargg's protocol of a status byte, the
//! signature DE B0 61 at $6001, and the text from $6004.

use std::path::PathBuf;

use crate::Nes;

fn roms_dir() -> PathBuf {
    PathBuf::from(env!("CARGO_MANIFEST_DIR")).join("../../.test-data/nes-test-roms")
}

fn console(rom: Vec<u8>) -> Nes {
    Nes::new(rom, None, 48_000).unwrap()
}

fn peek(nes: &mut Nes, addr: u16) -> u8 {
    nes.sys.cart.cpu_read(addr).unwrap_or(0)
}

/// Older shells only print: their verdict as the screen shows it.
fn screen_verdict(nes: &Nes) -> Option<(u8, String)> {
    let screen: String = nes.sys.cart.ciram[..0x3C0]
        .chunks(32)
        .map(|row| {
            let line: String = row
                .iter()
                .map(|&c| if (0x20..0x7F).contains(&c) { c as char } else { ' ' })
                .collect();
            line.trim().to_string()
        })
        .filter(|l| !l.is_empty())
        .collect::<Vec<_>>()
        .join(" | ");
    let upper = screen.to_uppercase();
    // The 2005 tests print their result code as "$01" for a pass.
    let code = screen.find('$').and_then(|i| u8::from_str_radix(screen.get(i + 1..i + 3)?, 16).ok());
    if upper.contains("PASSED") || code == Some(1) {
        Some((0, screen))
    } else if upper.contains("FAIL") || upper.contains("ERROR") {
        Some((1, screen))
    } else {
        code.map(|code| (code, screen))
    }
}

/// The test's result code and text, or why it gave none, in the console of `region` when given.
fn run_blargg_in(
    rom: Vec<u8>,
    frames: u32,
    region: Option<crate::Region>,
) -> Result<(u8, String), String> {
    let mut nes = match region {
        Some(region) => Nes::with_region(rom, None, 48_000, region),
        None => Nes::new(rom, None, 48_000),
    }
    .map_err(|e| e.to_string())?;
    let mut reset_at = None;
    let mut was_reset = false;
    for frame in 0..frames {
        nes.run_frame();
        let signed = [peek(&mut nes, 0x6001), peek(&mut nes, 0x6002), peek(&mut nes, 0x6003)]
            == [0xDE, 0xB0, 0x61];
        if !signed {
            if frame % 30 == 29
                && let Some(verdict) = screen_verdict(&nes)
            {
                return Ok(verdict);
            }
            continue;
        }
        let status = peek(&mut nes, 0x6000);
        match status {
            0x80 => was_reset = false,
            0x81 if was_reset => {}
            0x81 => {
                // Asks for the reset button about 100 ms on.
                let at = *reset_at.get_or_insert(frame + 6);
                if frame == at {
                    nes.reset();
                    reset_at = None;
                    was_reset = true;
                }
            }
            code => {
                let mut text = String::new();
                let mut addr = 0x6004;
                while addr < 0x7000 {
                    let c = peek(&mut nes, addr);
                    if c == 0 {
                        break;
                    }
                    text.push(c as char);
                    addr += 1;
                }
                return Ok((code, text.trim().to_string()));
            }
        }
    }
    Err("no result".into())
}

const BLARGG: &[&str] = &[
    "instr_test-v5/all_instrs.nes",
    "instr_misc/instr_misc.nes",
    "instr_timing/instr_timing.nes",
    "cpu_dummy_reads/cpu_dummy_reads.nes",
    "cpu_dummy_writes/cpu_dummy_writes_oam.nes",
    "cpu_dummy_writes/cpu_dummy_writes_ppumem.nes",
    "cpu_exec_space/test_cpu_exec_space_ppuio.nes",
    "cpu_exec_space/test_cpu_exec_space_apu.nes",
    "cpu_interrupts_v2/rom_singles/1-cli_latency.nes",
    "cpu_interrupts_v2/rom_singles/2-nmi_and_brk.nes",
    "cpu_interrupts_v2/rom_singles/3-nmi_and_irq.nes",
    "cpu_interrupts_v2/rom_singles/4-irq_and_dma.nes",
    "cpu_interrupts_v2/rom_singles/5-branch_delays_irq.nes",
    "cpu_reset/ram_after_reset.nes",
    "cpu_reset/registers.nes",
    "ppu_vbl_nmi/rom_singles/01-vbl_basics.nes",
    "ppu_vbl_nmi/rom_singles/02-vbl_set_time.nes",
    "ppu_vbl_nmi/rom_singles/03-vbl_clear_time.nes",
    "ppu_vbl_nmi/rom_singles/04-nmi_control.nes",
    "ppu_vbl_nmi/rom_singles/05-nmi_timing.nes",
    "ppu_vbl_nmi/rom_singles/06-suppression.nes",
    "ppu_vbl_nmi/rom_singles/07-nmi_on_timing.nes",
    "ppu_vbl_nmi/rom_singles/08-nmi_off_timing.nes",
    "ppu_vbl_nmi/rom_singles/09-even_odd_frames.nes",
    "ppu_vbl_nmi/rom_singles/10-even_odd_timing.nes",
    "ppu_open_bus/ppu_open_bus.nes",
    "ppu_read_buffer/test_ppu_read_buffer.nes",
    "oam_read/oam_read.nes",
    "oam_stress/oam_stress.nes",
    "apu_test/rom_singles/1-len_ctr.nes",
    "apu_test/rom_singles/2-len_table.nes",
    "apu_test/rom_singles/3-irq_flag.nes",
    "apu_test/rom_singles/4-jitter.nes",
    "apu_test/rom_singles/5-len_timing.nes",
    "apu_test/rom_singles/6-irq_flag_timing.nes",
    "apu_test/rom_singles/7-dmc_basics.nes",
    "apu_test/rom_singles/8-dmc_rates.nes",
    "apu_reset/4015_cleared.nes",
    "apu_reset/4017_timing.nes",
    "apu_reset/4017_written.nes",
    "apu_reset/irq_flag_cleared.nes",
    "apu_reset/len_ctrs_enabled.nes",
    "apu_reset/works_immediately.nes",
    "sprdma_and_dmc_dma/sprdma_and_dmc_dma.nes",
    "sprdma_and_dmc_dma/sprdma_and_dmc_dma_512.nes",
    "mmc3_test_2/rom_singles/1-clocking.nes",
    "mmc3_test_2/rom_singles/2-details.nes",
    "mmc3_test_2/rom_singles/3-A12_clocking.nes",
    "mmc3_test_2/rom_singles/4-scanline_timing.nes",
    "mmc3_test_2/rom_singles/5-MMC3.nes",
    // Prints only its CRC: the one a console prints.
    "dmc_dma_during_read4/dma_2007_read.nes#5E3DF9C4",
    "dmc_dma_during_read4/dma_2007_write.nes",
    // One of the four a console prints, by how its CPU and PPU line up.
    "dmc_dma_during_read4/double_2007_read.nes#85CFD627",
    "dmc_dma_during_read4/dma_4016_read.nes",
    "dmc_dma_during_read4/read_write_2007.nes",
    "mmc3_irq_tests/1.Clocking.nes",
    "mmc3_irq_tests/2.Details.nes",
    "mmc3_irq_tests/3.A12_clocking.nes",
    "mmc3_irq_tests/4.Scanline_timing.nes",
    "mmc3_irq_tests/6.MMC3_rev_B.nes",
    "read_joy3/thorough_test.nes",
    "sprite_hit_tests_2005.10.05/01.basics.nes",
    "sprite_hit_tests_2005.10.05/02.alignment.nes",
    "sprite_hit_tests_2005.10.05/03.corners.nes",
    "sprite_hit_tests_2005.10.05/04.flip.nes",
    "sprite_hit_tests_2005.10.05/05.left_clip.nes",
    "sprite_hit_tests_2005.10.05/06.right_edge.nes",
    "sprite_hit_tests_2005.10.05/07.screen_bottom.nes",
    "sprite_hit_tests_2005.10.05/08.double_height.nes",
    "sprite_hit_tests_2005.10.05/09.timing_basics.nes",
    "sprite_hit_tests_2005.10.05/10.timing_order.nes",
    "sprite_hit_tests_2005.10.05/11.edge_timing.nes",
    "sprite_overflow_tests/1.Basics.nes",
    "sprite_overflow_tests/2.Details.nes",
    "sprite_overflow_tests/3.Timing.nes",
    "sprite_overflow_tests/4.Obscure.nes",
    "sprite_overflow_tests/5.Emulator.nes",
    "blargg_ppu_tests_2005.09.15b/palette_ram.nes",
    "blargg_ppu_tests_2005.09.15b/sprite_ram.nes",
    "blargg_ppu_tests_2005.09.15b/vbl_clear_time.nes",
    "blargg_ppu_tests_2005.09.15b/vram_access.nes",
    "vbl_nmi_timing/1.frame_basics.nes",
    "vbl_nmi_timing/2.vbl_timing.nes",
    "vbl_nmi_timing/3.even_odd_frames.nes",
    "vbl_nmi_timing/4.vbl_clear_timing.nes",
    "vbl_nmi_timing/5.nmi_suppression.nes",
    "vbl_nmi_timing/6.nmi_disable.nes",
    "vbl_nmi_timing/7.nmi_timing.nes",
    "branch_timing_tests/1.Branch_Basics.nes",
    "branch_timing_tests/2.Backward_Branch.nes",
    "branch_timing_tests/3.Forward_Branch.nes",
    "blargg_apu_2005.07.30/01.len_ctr.nes",
    "blargg_apu_2005.07.30/02.len_table.nes",
    "blargg_apu_2005.07.30/03.irq_flag.nes",
    "blargg_apu_2005.07.30/04.clock_jitter.nes",
    "blargg_apu_2005.07.30/05.len_timing_mode0.nes",
    "blargg_apu_2005.07.30/06.len_timing_mode1.nes",
    "blargg_apu_2005.07.30/07.irq_flag_timing.nes",
    "blargg_apu_2005.07.30/08.irq_timing.nes",
    "blargg_apu_2005.07.30/09.reset_timing.nes",
    "blargg_apu_2005.07.30/10.len_halt_timing.nes",
    "blargg_apu_2005.07.30/11.len_reload_timing.nes",
    "cpu_timing_test6/cpu_timing_test.nes",
    // Run in a PAL console, as their headers do not say.
    "pal_apu_tests/01.len_ctr.nes",
    "pal_apu_tests/02.len_table.nes",
    "pal_apu_tests/03.irq_flag.nes",
    "pal_apu_tests/04.clock_jitter.nes",
    "pal_apu_tests/05.len_timing_mode0.nes",
    "pal_apu_tests/06.len_timing_mode1.nes",
    "pal_apu_tests/07.irq_flag_timing.nes",
    "pal_apu_tests/08.irq_timing.nes",
    "pal_apu_tests/10.len_halt_timing.nes",
    "pal_apu_tests/11.len_reload_timing.nes",
];

#[test]
#[ignore = "needs the test data that tools/fetch-test-data.sh gets"]
fn blargg() {
    let dir = roms_dir();
    let only = std::env::var("NES_ROM").ok();
    let mut report = Vec::new();
    let mut failed = 0;
    for name in BLARGG {
        if only.as_deref().is_some_and(|o| !name.contains(o)) {
            continue;
        }
        let (name, crc) = name.split_once('#').unwrap_or((name, ""));
        let Ok(rom) = std::fs::read(dir.join(name)) else {
            failed += 1;
            report.push(format!("MISSING {name}"));
            continue;
        };
        let region = name.starts_with("pal_").then_some(crate::Region::Pal);
        let result = if crc.is_empty() {
            run_blargg_in(rom, 60 * 60, region)
        } else {
            let mut nes = console(rom.clone());
            for _ in 0..600 {
                nes.run_frame();
            }
            let text: String = nes.sys.cart.ciram[..0x3C0].iter().map(|&c| c as char).collect();
            Ok((if text.contains(crc) { 0 } else { 1 }, String::new()))
        };
        let line = match result {
            Ok((0, _)) => format!("pass {name}"),
            Ok((code, text)) => {
                failed += 1;
                format!("FAIL {name} ({code}): {}", text.replace('\n', " | "))
            }
            Err(e) => {
                failed += 1;
                format!("FAIL {name}: {e}")
            }
        };
        report.push(line);
    }
    println!("{}", report.join("\n"));
    assert_eq!(failed, 0, "{failed} failed");
}

/// Whether each dot of the frame's square of 8x8 dots at tile (`x`, `y`) is the backdrop.
fn glyph(nes: &Nes, x: usize, y: usize) -> Vec<bool> {
    let px = &nes.sys.ppu.rgba;
    (0..64).map(|i| px[(y * 8 + i / 8) * crate::WIDTH + x * 8 + i % 8] == px[0]).collect()
}

/// Runs `frames`, holding `pad` for the first four of them.
fn press(nes: &mut Nes, pad: crate::Buttons, frames: u32) {
    for frame in 0..frames {
        nes.set_buttons(0, if frame < 4 { pad } else { Default::default() });
        nes.run_frame();
    }
}

/// blargg's nmi_sync demo turns greyscale on at a dot known to the pixel: on an NTSC console
/// the line it draws starts at 80, where the reference sprites do, and a pixel later every
/// other frame.
#[test]
#[ignore = "needs the test data that tools/fetch-test-data.sh gets"]
fn greyscale_starts_where_a_console_s_does() {
    let dir = roms_dir();
    let mut nes = console(std::fs::read(dir.join("nmi_sync/demo_ntsc.nes")).unwrap());
    press(&mut nes, Default::default(), 120);
    let mut starts = Vec::new();
    for _ in 0..4 {
        nes.run_frame();
        let line = &nes.frame()[121 * crate::WIDTH * 4..][..crate::WIDTH * 4];
        starts.push(line.chunks(4).position(|px| px[0] > 0x80).unwrap());
    }
    starts.sort();
    assert_eq!(starts, [80, 80, 81, 81]);
}

/// The mid-scanline PPU write test shows a star wherever a write lands wrong.
#[test]
#[ignore = "needs the test data that tools/fetch-test-data.sh gets"]
fn mid_scanline_writes_leave_no_stars() {
    let dir = roms_dir();
    for name in ["scanline/scanline.nes", "scanline-a1/scanline.nes"] {
        let mut nes = console(std::fs::read(dir.join(name)).unwrap());
        press(&mut nes, Default::default(), 120);
        let px = &nes.sys.ppu.rgba;
        for y in 48..crate::HEIGHT {
            for x in 192..crate::WIDTH {
                assert_eq!(px[y * crate::WIDTH + x], px[0], "{name}: a star at {x}, {y}");
            }
        }
    }
}

/// AWJ's MMC5 CHR bank test, which draws the banks the sprites, the background and $2007 go
/// through: as loopy read them off a cartridge (nesdev.nes.science/f2/t15788.xhtml).
#[test]
#[ignore = "needs the test data that tools/fetch-test-data.sh gets"]
fn mmc5_chr_sets_are_picked_as_on_a_cartridge() {
    let dir = roms_dir();
    let mut nes = console(std::fs::read(dir.join("mmc5test_v2/mmc5test.nes")).unwrap());
    // The digit drawn at each of a row's tiles, by the row "0123456789AB" the test prints; the
    // picture is scrolled down by 8.
    let digits = |nes: &Nes, xs: std::ops::Range<usize>, y: usize| -> String {
        xs.map(|x| {
            let at = (0..12).find(|&d| glyph(nes, 18 + d, 10) == glyph(nes, x, y));
            at.map_or('?', |d| char::from_digit(d as u32, 16).unwrap().to_ascii_uppercase())
        })
        .collect()
    };
    let (obj, bg, data) = (15, 16, 17);
    press(&mut nes, Default::default(), 60);
    assert_eq!(digits(&nes, 19..23, bg), "89AB");
    assert_eq!(digits(&nes, 15..23, data), "89AB89AB", "$2007 follows the set last written");
    // Banks 4-B in the sprites' set, written last, then 8x8 sprites.
    press(&mut nes, crate::Buttons { right: true, ..Default::default() }, 30);
    press(&mut nes, crate::Buttons { start: true, ..Default::default() }, 30);
    assert_eq!(digits(&nes, 19..23, obj), "4567");
    assert_eq!(digits(&nes, 19..23, bg), "89AB");
    assert_eq!(digits(&nes, 15..23, data), "456789AB");
    // Back in the first order the background's set is written last, but not used with 8x8.
    press(&mut nes, crate::Buttons { left: true, ..Default::default() }, 30);
    assert_eq!(digits(&nes, 15..23, data), "01234567");
    // And 8x16 sprites do not bring it back.
    press(&mut nes, crate::Buttons { start: true, ..Default::default() }, 30);
    assert_eq!(digits(&nes, 19..23, bg), "89AB");
    assert_eq!(digits(&nes, 15..23, data), "01234567");
}

/// A state taken mid-game, loaded back, runs on to the same frames and sound as the run it
/// was taken from.
#[test]
#[ignore = "needs the test data that tools/fetch-test-data.sh gets"]
fn states_resume_exactly() {
    let dir = roms_dir();
    for name in [
        "spritecans-2011/spritecans.nes",
        "nes15-1.0.0/nes15-NTSC.nes",
        "mmc3_test_2/rom_singles/5-MMC3.nes",
        "MMC1_A12/mmc1_a12.nes",
        "apu_test/rom_singles/7-dmc_basics.nes",
        "exram/mmc5exram.nes",
        "mmc5test_v2/mmc5test.nes",
    ] {
        let rom = std::fs::read(dir.join(name)).unwrap();
        let mut nes = console(rom.clone());
        for _ in 0..90 {
            nes.run_frame();
        }
        let mut state = Vec::new();
        nes.save_state(&mut state);
        let mut sound = Vec::new();
        nes.drain_audio(&mut sound);
        sound.clear();
        let run = |nes: &mut Nes, sound: &mut Vec<f32>| {
            let mut frames = Vec::new();
            for _ in 0..60 {
                nes.run_frame();
                frames.push(nes.frame().to_vec());
            }
            nes.drain_audio(sound);
            frames
        };
        let first = run(&mut nes, &mut sound);
        let mut other = console(rom.clone());
        other.load_state(&state).unwrap();
        let mut sound2 = Vec::new();
        let second = run(&mut other, &mut sound2);
        assert!(first == second, "{name}: frames differ after loading");
        assert_eq!(sound.len(), sound2.len(), "{name}");
        assert!(sound == sound2, "{name}: sound differs");
        let mut again = Vec::new();
        other.save_state(&mut again);
        let mut back = console(rom.clone());
        assert!(back.load_state(&again).is_ok());
        let mut stranger = console(std::fs::read(dir.join("nes15-1.0.0/nes15-NTSC.nes")).unwrap());
        if !name.starts_with("nes15") {
            assert_eq!(stranger.load_state(&state), Err(crate::StateError::OtherGame));
        }
    }
}

/// nestest's automatic mode from $C000 runs instruction for instruction as its log shows:
/// registers and the CPU cycle count before each one.
#[test]
#[ignore = "needs the test data that tools/fetch-test-data.sh gets"]
fn nestest_log() {
    let dir = roms_dir();
    let rom = std::fs::read(dir.join("other/nestest.nes")).unwrap();
    let log = std::fs::read_to_string(dir.join("other/nestest.log")).unwrap();
    let mut nes = console(rom.clone());
    // The log counts the reset sequence as 7 cycles.
    nes.cpu.step(&mut nes.sys);
    let base = nes.sys.cycles - 7;
    nes.cpu.pc = 0xC000;
    nes.cpu.p = 0x24;
    for (n, line) in log.lines().enumerate() {
        let pc = u16::from_str_radix(&line[0..4], 16).unwrap();
        let field = |key: &str| {
            let at = line.find(key).unwrap() + key.len();
            u8::from_str_radix(&line[at..at + 2], 16).unwrap()
        };
        let cyc: u64 = line[line.find("CYC:").unwrap() + 4..].trim().parse().unwrap();
        let cpu = &nes.cpu;
        let got = (cpu.pc, cpu.a, cpu.x, cpu.y, cpu.p, cpu.s, nes.sys.cycles - base);
        let want = (pc, field("A:"), field("X:"), field("Y:"), field("P:"), field("SP:"), cyc);
        assert_eq!(got, want, "line {}: {line}", n + 1);
        nes.cpu.step(&mut nes.sys);
    }
    assert_eq!(peek(&mut nes, 2), 0);
}
