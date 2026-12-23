//! Would this file come back byte for byte? Convert each record and convert
//! it back, and say which fields differ and how.

use crate::codec::Span;
use crate::frame;
use crate::layout::Layout;
use crate::value::to_hex;
use crate::{Error, Result};
use std::collections::BTreeMap;
use std::io::Read;

/// One way a field differs, or fails.
#[derive(Debug, Clone, PartialEq)]
pub struct Finding {
    pub field: String,
    pub records: u64,
    /// The first record it happens in, counted from 1.
    pub first: u64,
    /// What happens there.
    pub example: String,
    /// The bytes are not a value at all, rather than a value written another way.
    pub bad: bool,
}

#[derive(Debug, Default, Clone, PartialEq)]
pub struct Check {
    pub records: u64,
    /// Records that come back exactly.
    pub exact: u64,
    pub findings: Vec<Finding>,
}

pub fn check(src: impl Read, l: &Layout, framing: &frame::Framing) -> Result<Check> {
    let mut frames = frame::Reader::new(src, l, framing)?;
    let mut out = Check::default();
    let mut seen: BTreeMap<(usize, String, bool), Finding> = BTreeMap::new();
    let mut spans: Vec<Span> = vec![];
    loop {
        let start = frames.offset;
        let n = out.records + 1;
        let Some(raw) = frames.record().map_err(|e| Error(format!("record {n} (file offset {start}): {e}")))? else { break };
        out.records = n;
        spans.clear();
        let mut note = |order: usize, field: &str, bad: bool, example: String| {
            seen.entry((order, field.to_string(), bad))
                .or_insert(Finding { field: field.to_string(), records: 0, first: n, example, bad })
                .records += 1;
        };
        let decoded = l.decode_traced(&raw, &mut spans);
        let mut fine = true;
        for (i, s) in spans.iter().enumerate() {
            if let Some(why) = &s.bad {
                note(i, &s.cobol, true, why.clone());
                fine = false;
            }
        }
        match decoded.and_then(|d| Ok((l.encode(&d.value)?, d.used))) {
            Err(e) if fine => note(usize::MAX, "(record)", true, e.0),
            Err(_) => {}
            Ok((back, used)) => {
                // a field can appear many times in a table; count the record once
                let mut done: Vec<&str> = vec![];
                let mut covered = vec![false; raw.len().max(back.len())];
                for (i, s) in spans.iter().enumerate() {
                    let range = s.offset..s.offset + s.len;
                    covered[range.clone()].fill(true);
                    let (was, is) = (&raw[range.clone()], back.get(range).unwrap_or(&[]));
                    if was != is {
                        fine = false;
                        if !done.contains(&s.cobol.as_str()) {
                            done.push(&s.cobol);
                            note(i, &s.cobol, false, format!("{} comes back as {}", to_hex(was), to_hex(is)));
                        }
                    }
                }
                // bytes no output field covers: FILLER, slack, the unused end of a shorter view
                let lost = (0..used.min(raw.len())).find(|&i| !covered[i] && back.get(i) != Some(&raw[i]));
                if let Some(i) = lost {
                    fine = false;
                    let b = back.get(i).map_or(String::from("nothing"), |b| to_hex(&[*b]));
                    note(usize::MAX - 1, "(bytes outside the fields)", false, format!("offset {i}: {} comes back as {b}; --filler keeps FILLER", to_hex(&[raw[i]])));
                }
                let pad = l.options.encoding.space();
                if raw.len() > used && raw[used..].iter().any(|b| *b != pad) {
                    fine = false;
                    note(usize::MAX, "(end of record)", false, format!("{} bytes after the last field are dropped", raw.len() - used));
                }
            }
        }
        out.exact += fine as u64;
    }
    out.findings = seen.into_values().collect();
    Ok(out)
}
