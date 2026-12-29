//! Runs SingleStepTests' nes6502 cases: one instruction each, from a state to a state, with
//! every bus cycle it makes.

use std::path::PathBuf;

use crate::cpu::{Bus, Cpu};
use crate::json::Json;

struct FlatBus {
    memory: Vec<u8>,
    log: Vec<(u16, u8, bool)>,
}

impl Bus for FlatBus {
    fn read(&mut self, addr: u16) -> u8 {
        let value = self.memory[addr as usize];
        self.log.push((addr, value, false));
        value
    }
    fn write(&mut self, addr: u16, value: u8) {
        self.memory[addr as usize] = value;
        self.log.push((addr, value, true));
    }
    fn nmi(&self) -> bool {
        false
    }
    fn irq(&self) -> bool {
        false
    }
}

fn data_dir() -> PathBuf {
    PathBuf::from(env!("CARGO_MANIFEST_DIR")).join("../../.test-data/nes6502")
}

fn num(j: &Json, key: &str) -> u64 {
    j.get(key).and_then(Json::as_u64).unwrap()
}

fn run_case(case: &Json) -> Result<(), String> {
    let name = case.get("name").and_then(Json::as_str).unwrap_or("?");
    let initial = case.get("initial").unwrap();
    let fin = case.get("final").unwrap();
    let mut bus = FlatBus {
        memory: vec![0; 0x10000],
        log: Vec::new(),
    };
    for cell in initial.get("ram").unwrap().as_array() {
        let c = cell.as_array();
        bus.memory[c[0].as_u64().unwrap() as usize] = c[1].as_u64().unwrap() as u8;
    }
    let mut cpu = Cpu::new();
    cpu.step(&mut bus); // the reset sequence, at whatever vector
    bus.log.clear();
    cpu.pc = num(initial, "pc") as u16;
    cpu.s = num(initial, "s") as u8;
    cpu.a = num(initial, "a") as u8;
    cpu.x = num(initial, "x") as u8;
    cpu.y = num(initial, "y") as u8;
    cpu.p = num(initial, "p") as u8;
    cpu.step(&mut bus);
    while cpu.jammed && bus.log.len() < case.get("cycles").unwrap().as_array().len() {
        cpu.step(&mut bus);
    }
    let got = (cpu.pc, cpu.s, cpu.a, cpu.x, cpu.y, cpu.p);
    let want = (
        num(fin, "pc") as u16,
        num(fin, "s") as u8,
        num(fin, "a") as u8,
        num(fin, "x") as u8,
        num(fin, "y") as u8,
        num(fin, "p") as u8,
    );
    if got != want {
        return Err(format!("{name}: registers {got:02X?}, want {want:02X?}"));
    }
    for cell in fin.get("ram").unwrap().as_array() {
        let c = cell.as_array();
        let (addr, value) = (c[0].as_u64().unwrap() as usize, c[1].as_u64().unwrap() as u8);
        if bus.memory[addr] != value {
            return Err(format!("{name}: ${addr:04X} = {:02X}, want {value:02X}", bus.memory[addr]));
        }
    }
    let want: Vec<(u16, u8, bool)> = case
        .get("cycles")
        .unwrap()
        .as_array()
        .iter()
        .map(|c| {
            let c = c.as_array();
            (
                c[0].as_u64().unwrap() as u16,
                c[1].as_u64().unwrap() as u8,
                c[2].as_str() == Some("write"),
            )
        })
        .collect();
    if bus.log != want {
        return Err(format!("{name}: cycles {:02X?}, want {want:02X?}", bus.log));
    }
    Ok(())
}

#[test]
#[ignore = "needs the test data that tools/fetch-test-data.sh gets"]
fn single_step_tests() {
    let dir = data_dir();
    let mut failures = Vec::new();
    for op in 0..=255u8 {
        // LXA: these cases take $EE for the chip's magic constant, the consoles blargg's
        // tests were checked on $FF (see cpu.rs).
        if op == 0xAB {
            continue;
        }
        let path = dir.join(format!("{op:02x}.json"));
        let text = std::fs::read_to_string(&path).unwrap();
        let cases = Json::parse(&text).unwrap();
        let mut failed = 0;
        let mut first = None;
        for case in cases.as_array() {
            if let Err(e) = run_case(case) {
                failed += 1;
                first.get_or_insert(e);
            }
        }
        if let Some(e) = first {
            failures.push(format!("{op:02X}: {failed} failed, first {e}"));
        }
    }
    assert!(failures.is_empty(), "{}", failures.join("\n"));
}
