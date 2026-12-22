#![allow(dead_code)]
use cobdata::convert::{self, Format, Report, Settings, Sink};
use cobdata::copybook;
use cobdata::layout::{Layout, Options};
use cobdata::value::to_hex;
use cobdata::Result;

/// A layout from lines without the 7 leading columns.
pub fn layout(lines: &str, options: &Options) -> Result<Layout> {
    let text: String = lines.lines().map(|l| format!("       {}\n", l.trim())).collect();
    copybook::parse(&text, "test.cpy", &[], options)
}

pub fn ibm() -> Options {
    Options::mainframe().unwrap()
}

pub fn ibm_when(rules: &[&str]) -> Options {
    let mut o = ibm();
    o.when = rules.iter().map(|r| r.to_string()).collect();
    o
}

/// `F1 F2` to bytes.
pub fn hex(text: &str) -> Vec<u8> {
    let digits: String = text.split_whitespace().collect();
    (0..digits.len()).step_by(2).map(|i| u8::from_str_radix(&digits[i..i + 2], 16).unwrap()).collect()
}

/// Convert a whole file held in memory.
pub fn convert(l: &Layout, s: &Settings, from: Format, to: Format, data: &[u8]) -> Result<(Vec<u8>, Report)> {
    let mut report = Report::default();
    let mut sink = Sink::new(to, vec![], l, s)?;
    if from == Format::Parquet {
        // the reader wants an owned, seekable source
        let path = std::env::temp_dir().join(format!("cobdata-test-{}-{:?}", std::process::id(), std::thread::current().id()));
        std::fs::write(&path, data)?;
        let file = std::fs::File::open(&path)?;
        let _ = std::fs::remove_file(&path);
        cobdata::parquet::read(file, &l.rec, &mut report.unknown, &mut convert::completed(l, &mut |v| sink.write(&v)))?;
    } else {
        convert::read(from, data, l, s, &mut report, &mut |v| sink.write(&v))?;
    }
    Ok((sink.finish()?, report))
}

pub fn to_json(l: &Layout, bytes: &[u8]) -> Result<String> {
    let mut w = cobdata::json::Writer::new(vec![], false, false);
    w.write(&l.rec, &l.decode(bytes)?.value)?;
    Ok(String::from_utf8(w.finish()?).unwrap().trim().to_string())
}

pub fn from_json(l: &Layout, json: &str) -> Result<String> {
    let mut out = String::new();
    cobdata::json::read(json.as_bytes(), &l.rec, &mut vec![], &mut |mut v| {
        l.complete(&mut v);
        out = to_hex(&l.encode(&v)?);
        Ok(())
    })?;
    Ok(out)
}
