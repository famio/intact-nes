//! Cheat codes: Game Genie's letters, which patch what the CPU reads from the cartridge, and
//! raw `AAAA:VV` pokes, which hold a byte of RAM, or patch ROM, at a value.
//!
//! ```
//! use intact_nes::cheat::{Code, Format};
//!
//! assert_eq!(Code::parse("SXIOPO").unwrap().format, Format::GameGenie);
//! let lives = Code::parse("0075:09").unwrap();
//! assert_eq!((lives.address, lives.value), (0x0075, 0x09));
//! ```

/// What the Game Genie's letters stand for, 0 to 15 (NESdev wiki, "Game Genie").
const LETTERS: &[u8; 16] = b"APZLGITYEOXUKSVN";

/// How a code is written.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
#[non_exhaustive]
pub enum Format {
    /// The Game Genie's six or eight letters.
    GameGenie,
    /// `AAAA:VV`, or `AAAA?CC:VV` with a byte to compare.
    Raw,
}

/// A code, as [`Nes::set_cheats`](crate::Nes::set_cheats) takes them.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct Code {
    /// Where the CPU finds the byte: RAM at $0000-$1FFF, the cartridge's RAM at $6000-$7FFF, its
    /// ROM from $8000 on. A code for anywhere else does nothing.
    pub address: u16,
    /// What it finds there: in RAM, which is set once a frame, or in place of what the ROM holds.
    pub value: u8,
    /// Patches only while the ROM holds this byte there. For ROM alone.
    pub compare: Option<u8>,
    /// How it was written.
    pub format: Format,
}

impl Code {
    /// Reads one code, whatever the letters' case and with or without spaces and hyphens; `None`
    /// for anything else, for a raw code whose address is neither RAM nor ROM, and for one that
    /// compares in RAM.
    pub fn parse(line: &str) -> Option<Self> {
        let text: String = line
            .chars()
            .filter(|c| !c.is_whitespace() && *c != '-')
            .collect::<String>()
            .to_ascii_uppercase();
        if let Some(code) = Self::game_genie(&text) {
            return Some(code);
        }
        // AAAA:VV or AAAA?CC:VV.
        let (head, value) = text.split_once(':')?;
        let (address, compare) = match head.split_once('?') {
            Some((address, compare)) => (address, Some(hex(compare, 2)? as u8)),
            None => (head, None),
        };
        let address = hex(address, 4)?;
        let value = hex(value, 2)? as u8;
        // RAM is held at a value, ROM patched as it is read; the registers between take no code,
        // and only ROM compares.
        let ram = address < 0x2000 || (0x6000..0x8000).contains(&address);
        if !(ram && compare.is_none() || address >= 0x8000) {
            return None;
        }
        Some(Self { address, value, compare, format: Format::Raw })
    }

    fn game_genie(text: &str) -> Option<Self> {
        if text.len() != 6 && text.len() != 8 {
            return None;
        }
        let n: Vec<u16> = text
            .bytes()
            .map(|b| LETTERS.iter().position(|&l| l == b).map(|i| i as u16))
            .collect::<Option<_>>()?;
        let address = 0x8000
            | ((n[3] & 7) << 12)
            | ((n[5] & 7) << 8)
            | ((n[4] & 8) << 8)
            | ((n[2] & 7) << 4)
            | ((n[1] & 8) << 4)
            | (n[4] & 7)
            | (n[3] & 8);
        let high = |a: u16, b: u16| (((a & 7) << 4) | ((b & 8) << 4)) as u8;
        let (value, compare) = if n.len() == 6 {
            (high(n[1], n[0]) | (n[0] & 7) as u8 | (n[5] & 8) as u8, None)
        } else {
            (
                high(n[1], n[0]) | (n[0] & 7) as u8 | (n[7] & 8) as u8,
                Some(high(n[7], n[6]) | (n[6] & 7) as u8 | (n[5] & 8) as u8),
            )
        };
        Some(Self { address, value, compare, format: Format::GameGenie })
    }
}

/// The number of `digits` hexadecimal digits that `text` is.
fn hex(text: &str, digits: usize) -> Option<u16> {
    let all = text.len() == digits && text.bytes().all(|b| b.is_ascii_hexdigit());
    all.then(|| u16::from_str_radix(text, 16).ok()).flatten()
}

/// The codes of `lines` that read, one a line; blank lines and others are passed over.
pub fn codes(lines: &str) -> Vec<Code> {
    lines.lines().filter_map(Code::parse).collect()
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn reads_game_genie_codes() {
        // Well-known encodings: SXIOPO and its parts, worked out from the letter table.
        let c = Code::parse("SXIOPO").unwrap();
        assert_eq!((c.address, c.value, c.compare), (0x91D9, 0xAD, None));
        let c = Code::parse("yeuzugaa").unwrap();
        assert_eq!(c.format, Format::GameGenie);
        assert!(c.compare.is_some());
        assert!(Code::parse("SXIOP").is_none());
    }

    #[test]
    fn reads_raw_pokes() {
        let c = Code::parse("0075:09").unwrap();
        assert_eq!((c.address, c.value, c.compare), (0x0075, 0x09, None));
        let c = Code::parse("c123?ea:60").unwrap();
        assert_eq!((c.address, c.value, c.compare), (0xC123, 0x60, Some(0xEA)));
        for bad in ["hello", "", ":", "0075:", "0075:+9", "+075:09", "C123?+A:60", "00750:9"] {
            assert!(Code::parse(bad).is_none(), "{bad}");
        }
    }

    #[test]
    fn raw_codes_name_ram_or_rom_only() {
        assert!(Code::parse("0075:09").is_some());
        assert!(Code::parse("6123:09").is_some());
        assert!(Code::parse("C123?AD:EA").is_some());
        assert!(Code::parse("4015:00").is_none());
        assert!(Code::parse("2001:00").is_none());
        assert!(Code::parse("0075?01:09").is_none());
    }
}
