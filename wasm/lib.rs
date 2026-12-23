//! cobdata in the browser, with no bindings generator: plain `extern "C"`
//! functions over linear memory.
//!
//! JavaScript puts a JSON request and the input file's bytes in memory it got
//! from `cd_alloc`, calls `cd_run`, and reads a JSON reply (`cd_reply_*`) and
//! the output file's bytes (`cd_file_*`).
//!
//! Request: `{"copybook": "...", "encoding": "cp037", "when": [...], "recfm": "vb",
//!            "from": "data", "to": "jsonl", "fill": false}`
//! Reply:   `{"error": "..."}` or `{"records": n, "notes": [...], "unknown": [...],
//!            "listing": "...", "avro": {...}, "parquet": "...", "spans": [...],
//!            "message": "hex", "page": [256 characters]}`
//!
//! `spans` says where every field of the first records is in the COBOL file.
//! `message` is the first record as a Kafka message, with schema id 1.

use cobdata::convert::{self, Format, Report, Settings, Sink};
use cobdata::frame::{Reader, Recfm};
use cobdata::layout::{Fill, Layout, Options};
use cobdata::value::{to_hex, Value};
use cobdata::{avro, copybook, err, parquet, Error, Result};
use serde_json::{json, Value as Json};
use std::ptr::addr_of_mut;

/// Records whose fields are traced for the page.
const TRACED: usize = 50;

static mut REPLY: Vec<u8> = Vec::new();
static mut FILE: Vec<u8> = Vec::new();

#[no_mangle]
pub extern "C" fn cd_alloc(n: usize) -> *mut u8 {
    let mut v = Vec::<u8>::with_capacity(n.max(1));
    let p = v.as_mut_ptr();
    std::mem::forget(v);
    p
}

#[no_mangle]
pub extern "C" fn cd_reply_ptr() -> *const u8 {
    unsafe { (*addr_of_mut!(REPLY)).as_ptr() }
}

#[no_mangle]
pub extern "C" fn cd_reply_len() -> usize {
    unsafe { (*addr_of_mut!(REPLY)).len() }
}

#[no_mangle]
pub extern "C" fn cd_file_ptr() -> *const u8 {
    unsafe { (*addr_of_mut!(FILE)).as_ptr() }
}

#[no_mangle]
pub extern "C" fn cd_file_len() -> usize {
    unsafe { (*addr_of_mut!(FILE)).len() }
}

/// Takes ownership of both buffers.
///
/// # Safety
/// Both must come from `cd_alloc` with these lengths.
#[no_mangle]
pub unsafe extern "C" fn cd_run(req: *mut u8, req_len: usize, data: *mut u8, data_len: usize) {
    let req = Vec::from_raw_parts(req, req_len, req_len.max(1));
    let data = Vec::from_raw_parts(data, data_len, data_len.max(1));
    let (reply, file) = match run(&req, data) {
        Ok(r) => r,
        Err(Error(e)) => (json!({ "error": e }), vec![]),
    };
    *addr_of_mut!(REPLY) = reply.to_string().into_bytes();
    *addr_of_mut!(FILE) = file;
}

fn run(req: &[u8], data: Vec<u8>) -> Result<(Json, Vec<u8>)> {
    let req: Json = serde_json::from_slice(req).map_err(|e| Error(e.to_string()))?;
    let text = |k: &str| req[k].as_str().unwrap_or("");
    let mut o = Options::with_encoding(text("encoding"))?;
    o.when = req["when"].as_array().into_iter().flatten().filter_map(|w| w.as_str().map(str::to_string)).collect();
    if req["fill"] == true {
        o.fill = Fill::Initialize;
    }
    let l = copybook::parse(text("copybook"), "copybook.cpy", &[], &o)?;
    let format = |k: &str| Format::named(text(k)).ok_or_else(|| Error(format!("unknown format {:?}", text(k))));
    let (from, to) = (format("from")?, format("to")?);
    let mut s = Settings::default();
    s.framing.recfm = Recfm::named(text("recfm"))?;

    let mut report = Report::default();
    let mut first: Option<Value> = None;
    let mut sink = Sink::new(to, vec![], &l, &s)?;
    let mut each = |v: Value| {
        report_first(&mut first, &v);
        sink.write(&v)
    };
    let mut n = 0u64;
    let mut each = |v: Value| {
        n += 1;
        each(v)
    };
    // the COBOL side is the one the page draws, whichever way we are going
    let cobol = if from == Format::Data { data.clone() } else { vec![] };
    if from == Format::Parquet {
        parquet::read(bytes::Bytes::from(data), &l.rec, &mut report.unknown, &mut convert::completed(&l, &mut each))?;
    } else {
        convert::read(from, data.as_slice(), &l, &s, &mut report, &mut each)?;
    }
    let file = sink.finish()?;
    let cobol = if to == Format::Data { &file } else { &cobol };
    let message = first.map(|v| message(&l, &v)).transpose()?;
    let reply = json!({
        "records": n,
        "notes": l.notes,
        "unknown": report.unknown,
        "listing": l.listing(),
        "page": (0..=255u8).map(|b| l.options.encoding.decode(&[b])).collect::<Vec<_>>(),
        "avro": avro::schema(&l.rec),
        "parquet": parquet::schema_text(&l.rec)?,
        "spans": spans(&l, &s, cobol)?,
        "message": message,
    });
    Ok((reply, file))
}

fn report_first(first: &mut Option<Value>, v: &Value) {
    if first.is_none() {
        *first = Some(v.clone());
    }
}

fn message(l: &Layout, v: &Value) -> Result<String> {
    let mut m = vec![0, 0, 0, 0, 1];
    avro::encode(&l.rec, v, &mut m)?;
    Ok(to_hex(&m))
}

/// `[record, offset in the file, length, path, COBOL name]` for every field.
fn spans(l: &Layout, s: &Settings, cobol: &[u8]) -> Result<Vec<Json>> {
    let mut out = vec![];
    if cobol.is_empty() {
        return Ok(out);
    }
    let mut frames = Reader::new(cobol, l, &s.framing)?;
    for n in 0..TRACED {
        let Some(raw) = frames.record()? else { break };
        // every record format here puts a record's bytes just before the next header
        let start = frames.offset as usize - raw.len();
        let mut spans = vec![];
        if l.decode_traced(&raw, &mut spans).is_err() {
            return err!("record {} can't be read back", n + 1);
        }
        out.extend(spans.into_iter().map(|p| json!([n, start + p.offset, p.len, p.path, p.cobol])));
    }
    Ok(out)
}
