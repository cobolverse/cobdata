//! Text encodings: one byte per character, every byte a different character,
//! so text always comes back as the same bytes.

use crate::codepages::PAGES;
use crate::{err, Result};
use std::collections::HashMap;

#[derive(Debug, Clone)]
pub struct CodePage {
    pub name: String,
    pub ebcdic: bool,
    to_char: [char; 256],
    from_char: HashMap<char, u8>,
}

impl CodePage {
    /// `cp037`, `ibm-1047`, `1140`... or `ascii` / `latin1`.
    pub fn named(name: &str) -> Result<CodePage> {
        let lower = name.to_ascii_lowercase();
        if matches!(lower.as_str(), "ascii" | "latin1" | "latin-1" | "iso-8859-1") {
            return Ok(Self::new("ascii".into(), false, std::array::from_fn(|i| i as u8 as char)));
        }
        let digits = lower.trim_start_matches("cp").trim_start_matches("ibm").trim_start_matches('-');
        let page = digits.parse::<u16>().ok().and_then(|n| PAGES.iter().find(|p| p.0 == n));
        let Some((n, _, table)) = page else {
            let known: Vec<String> = PAGES.iter().map(|p| format!("cp{:03}", p.0)).collect();
            return err!("unknown encoding {name:?}; use ascii or one of {}", known.join(" "));
        };
        let table = std::array::from_fn(|i| char::from_u32(table[i] as u32).unwrap_or('\u{fffd}'));
        Ok(Self::new(format!("cp{n:03}"), true, table))
    }

    fn new(name: String, ebcdic: bool, to_char: [char; 256]) -> CodePage {
        let from_char = to_char.iter().enumerate().map(|(i, c)| (*c, i as u8)).collect();
        CodePage { name, ebcdic, to_char, from_char }
    }

    /// (`cp037`, `US, Canada, ...`) for every EBCDIC page.
    pub fn list() -> impl Iterator<Item = (String, &'static str)> {
        PAGES.iter().map(|p| (format!("cp{:03}", p.0), p.1))
    }

    pub fn decode(&self, bytes: &[u8]) -> String {
        bytes.iter().map(|b| self.to_char[*b as usize]).collect()
    }

    pub fn encode_char(&self, c: char) -> Option<u8> {
        self.from_char.get(&c).copied()
    }

    pub fn space(&self) -> u8 {
        if self.ebcdic { 0x40 } else { 0x20 }
    }

    pub fn plus(&self) -> u8 {
        if self.ebcdic { 0x4e } else { b'+' }
    }

    pub fn minus(&self) -> u8 {
        if self.ebcdic { 0x60 } else { b'-' }
    }

    /// The zone nibble of an unsigned digit: `F0` or `30`.
    pub fn zone(&self) -> u8 {
        if self.ebcdic { 0xf0 } else { 0x30 }
    }
}
