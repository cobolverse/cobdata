//! Any of the formats in, any of them out.

use crate::frame::{self, Framing};
use crate::layout::{Bad, Layout};
use crate::value::Value;
use crate::{avro, csv, err, json, parquet, Error, Result};
use std::io::{BufRead, Read, Write};

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Format {
    /// The COBOL file.
    Data,
    /// One JSON object per line.
    Jsonl,
    /// One JSON array.
    Json,
    Csv,
    Parquet,
    Avro,
}

impl Format {
    pub fn named(name: &str) -> Option<Format> {
        Some(match name.to_ascii_lowercase().as_str() {
            "data" | "cobol" | "ebcdic" => Format::Data,
            "jsonl" | "ndjson" => Format::Jsonl,
            "json" => Format::Json,
            "csv" => Format::Csv,
            "parquet" => Format::Parquet,
            "avro" => Format::Avro,
            _ => return None,
        })
    }

    /// By file extension; anything unknown is a COBOL file.
    pub fn of_path(path: &str) -> Format {
        let ext = path.rsplit(['/', '\\']).next().and_then(|f| f.rsplit_once('.')).map_or("", |(_, e)| e);
        Format::named(ext).unwrap_or(Format::Data)
    }
}

#[derive(Debug, Clone, Copy)]
pub struct Settings {
    pub framing: Framing,
    /// Decimals as strings in JSON.
    pub decimal_strings: bool,
    /// Between CSV cells.
    pub separator: char,
}

impl Default for Settings {
    fn default() -> Self {
        Settings { framing: Framing::default(), decimal_strings: false, separator: ',' }
    }
}

/// What happened, for the summary line.
#[derive(Debug, Default, Clone, PartialEq)]
pub struct Report {
    pub records: u64,
    /// Records left out (`--bad skip`), and why the first few were.
    pub skipped: u64,
    pub why: Vec<String>,
    /// Fields that became null (`--bad null`).
    pub nulled: u64,
    /// Fields of the input that the copybook doesn't have.
    pub unknown: Vec<String>,
}

type Each<'a> = &'a mut dyn FnMut(Value) -> Result<()>;

/// Read every record of a COBOL file.
pub fn read_data(src: impl Read, l: &Layout, s: &Settings, report: &mut Report, each: Each) -> Result<()> {
    let mut frames = frame::Reader::new(src, l, &s.framing)?;
    let mut n = 0u64;
    loop {
        let start = frames.offset;
        n += 1;
        let at = |e: Error| Error(format!("record {n} (file offset {start}): {e}"));
        let Some(raw) = frames.record().map_err(at)? else { return Ok(()) };
        match l.decode(&raw) {
            Ok(d) => {
                report.nulled += d.bad as u64;
                each(d.value).map_err(at)?;
            }
            Err(e) if l.options.bad == Bad::Skip => {
                report.skipped += 1;
                if report.why.len() < 5 {
                    report.why.push(at(e).0);
                }
            }
            Err(e) => return Err(at(e)),
        }
    }
}

/// Fill in what records from another format leave out before passing them on.
pub fn completed<'a>(l: &'a Layout, each: Each<'a>) -> impl FnMut(Value) -> Result<()> + 'a {
    move |mut v| {
        l.complete(&mut v);
        each(v)
    }
}

/// Read every record of any format but Parquet, which has to seek.
pub fn read(format: Format, src: impl BufRead, l: &Layout, s: &Settings, report: &mut Report, each: Each) -> Result<()> {
    if format == Format::Data {
        return read_data(src, l, s, report, each);
    }
    let mut unknown = vec![];
    let each = &mut completed(l, each);
    match format {
        Format::Json | Format::Jsonl => json::read(src, &l.rec, &mut unknown, each)?,
        Format::Csv => csv::read(src, s.separator, &l.rec, &mut unknown, each)?,
        Format::Avro => avro::read(src, &l.rec, &mut unknown, each)?,
        Format::Data | Format::Parquet => return err!("Parquet can't be read from a pipe"),
    }
    report.unknown = unknown;
    Ok(())
}

pub enum Sink<'l, W: Write + Send> {
    Data(&'l Layout, frame::Writer<W>),
    Json(&'l Layout, json::Writer<W>),
    Csv(&'l Layout, csv::Writer<W>),
    Parquet(Box<parquet::Writer<W>>),
    Avro(&'l Layout, avro::Writer<W>),
}

impl<'l, W: Write + Send> Sink<'l, W> {
    pub fn new(format: Format, out: W, l: &'l Layout, s: &Settings) -> Result<Self> {
        Ok(match format {
            Format::Data => Sink::Data(l, frame::Writer::new(out, l, &s.framing)?),
            Format::Json | Format::Jsonl => Sink::Json(l, json::Writer::new(out, format == Format::Json, s.decimal_strings)),
            Format::Csv => Sink::Csv(l, csv::Writer::new(out, s.separator)),
            Format::Parquet => Sink::Parquet(Box::new(parquet::Writer::new(out, &l.rec)?)),
            Format::Avro => Sink::Avro(l, avro::Writer::new(out, &l.rec)?),
        })
    }

    pub fn write(&mut self, v: &Value) -> Result<()> {
        match self {
            Sink::Data(l, w) => w.write(&l.encode(v)?),
            Sink::Json(l, w) => w.write(&l.rec, v),
            Sink::Csv(l, w) => w.write(&l.rec, v),
            Sink::Parquet(w) => w.write(v),
            Sink::Avro(l, w) => w.write(&l.rec, v),
        }
    }

    pub fn finish(self) -> Result<W> {
        match self {
            Sink::Data(_, w) => w.finish(),
            Sink::Json(_, w) => w.finish(),
            Sink::Csv(l, w) => w.finish(&l.rec),
            Sink::Parquet(w) => w.finish(),
            Sink::Avro(_, w) => w.finish(),
        }
    }
}
