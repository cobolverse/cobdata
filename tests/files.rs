//! Whole files: record formats, every output format and back, damaged input.

mod common;
use cobdata::check::check;
use cobdata::convert::{Format, Settings};
use cobdata::frame::{Framing, Recfm};
use cobdata::layout::*;
use cobdata::value::Value;
use common::*;

const FORMATS: [Format; 5] = [Format::Jsonl, Format::Json, Format::Csv, Format::Parquet, Format::Avro];

fn settings(recfm: Recfm) -> Settings {
    Settings { framing: Framing { recfm, ..Default::default() }, ..Default::default() }
}

const TWO: &str = "01 R.\n05 A PIC X.\n05 N PIC 9.";

fn lines(l: &Layout, s: &Settings, data: &str) -> String {
    match convert(l, s, Format::Data, Format::Jsonl, &hex(data)) {
        Ok((out, _)) => String::from_utf8(out).unwrap(),
        Err(e) => format!("error: {e}"),
    }
}

#[test]
fn record_formats() {
    let l = layout(TWO, &ibm()).unwrap();
    let want = "{\"a\":\"A\",\"n\":1}\n{\"a\":\"B\",\"n\":2}\n";
    for (recfm, data) in [
        (Recfm::Fixed, "C1F1 C2F2"),
        (Recfm::V, "00060000C1F1 00060000C2F2"),
        (Recfm::Vb, "00100000 00060000C1F1 00060000C2F2"),
        (Recfm::Gnu, "00020000C1F1 00020000C2F2"),
        (Recfm::Odo, "C1F1 C2F2"),
        (Recfm::Text, "C1F115 C2F215"),
    ] {
        assert_eq!(lines(&l, &settings(recfm), data), want, "{recfm:?}");
        let (back, _) = convert(&l, &settings(recfm), Format::Jsonl, Format::Data, want.as_bytes()).unwrap();
        assert_eq!(back, hex(data), "{recfm:?}");
    }
    // two blocks, an extended block, and a record spanned over three pieces and two blocks
    assert_eq!(lines(&l, &settings(Recfm::Vb), "000A0000 00060000C1F1 000A0000 00060000C2F2"), want);
    assert_eq!(lines(&l, &settings(Recfm::Vb), "80000010 00060000C1F1 00060000C2F2"), want);
    assert_eq!(lines(&l, &settings(Recfm::Vb), "000F0000 00060000C1F1 00050100C2 000D0000 00040300 00050200F2"), want);
    // text without a last line end, and with \r\n
    let ascii = layout(TWO, &Options::with_encoding("ascii").unwrap()).unwrap();
    assert_eq!(lines(&ascii, &settings(Recfm::Text), "4131 0D0A 4232"), want);
}

#[test]
fn record_formats_that_do_not_fit() {
    let l = layout(TWO, &ibm()).unwrap();
    for (recfm, data, why) in [
        (Recfm::Fixed, "C1F1C2", "ends in the middle"),
        (Recfm::V, "C1F1C2F2", "not a record descriptor"),
        (Recfm::V, "00060000C1", "ends in the middle"),
        (Recfm::Vb, "C1F1C2F2", "not a block descriptor"),
        (Recfm::Vb, "00090000 00060000C1F1", "doesn't fit"),
        (Recfm::Vb, "000A0000 00060200C1F1", "out of order"),
    ] {
        let got = lines(&l, &settings(recfm), data);
        assert!(got.contains(why), "{recfm:?} {data}: {got}");
    }
    let vary = layout("01 R.\n05 N PIC 9.\n05 T OCCURS 0 TO 3 DEPENDING ON N PIC X.", &ibm()).unwrap();
    assert!(lines(&vary, &settings(Recfm::Fixed), "F0").contains("--recfm v"));
    assert_eq!(lines(&vary, &settings(Recfm::Odo), "F1C1 F0 F2C1C2").lines().count(), 3);
}

#[test]
fn vb_blocks_fill_up() {
    let l = layout("01 R.\n05 A PIC X(100).", &ibm()).unwrap();
    let mut s = settings(Recfm::Vb);
    s.framing.blksize = 316; // three records of 104 and the block's own 4
    let json = "{\"a\":\"X\"}\n".repeat(7);
    let (data, _) = convert(&l, &s, Format::Jsonl, Format::Data, json.as_bytes()).unwrap();
    assert_eq!(data.len(), 7 * 104 + 3 * 4);
    assert_eq!(data[..2], [1, 60]);
    assert_eq!(convert(&l, &s, Format::Data, Format::Jsonl, &data).unwrap().0, json.as_bytes());
    s.framing.blksize = 100;
    assert!(convert(&l, &s, Format::Jsonl, Format::Data, json.as_bytes()).is_err());
}

const ORDERS: &str = include_str!("../examples/orders.cpy");
const JSON: &str = r#"{"order_id":1,"order_date":20261201,"customer":{"cust_name":"Ada, \"Countess\"","country":"GB"},"total":-129.90,"discount":0.050,"weight":2.5,"pay_type":"C","card_detail":{"card_last_4":42,"card_expires":1228},"line_count":2,"lines_t":[{"sku":"A","qty":1,"price":99.95},{"sku":"","qty":-3,"price":0.00}]}
{"order_id":2,"order_date":0,"customer":{"cust_name":"","country":""},"total":0.00,"discount":-0.999,"weight":0,"pay_type":"T","transfer_detail":{"bank_code":"","transfer_ref":-1},"line_count":0,"lines_t":[]}
"#;

fn orders() -> Layout {
    let o = ibm_when(&["CARD-DETAIL: PAY-BY-CARD", "TRANSFER-DETAIL: PAY-BY-TRANSFER"]);
    cobdata::copybook::parse(ORDERS, "orders.cpy", &[], &o).unwrap()
}

#[test]
fn every_format_and_back() {
    let l = orders();
    let s = settings(Recfm::Vb);
    let (data, _) = convert(&l, &s, Format::Jsonl, Format::Data, JSON.as_bytes()).unwrap();
    assert_eq!(String::from_utf8(convert(&l, &s, Format::Data, Format::Jsonl, &data).unwrap().0).unwrap(), JSON);
    for f in FORMATS {
        let (out, r) = convert(&l, &s, Format::Data, f, &data).unwrap();
        assert!(r.unknown.is_empty());
        assert_eq!(convert(&l, &s, f, Format::Data, &out).unwrap().0, data, "{f:?}");
        // and straight from one format to another
        for g in FORMATS {
            let (other, _) = convert(&l, &s, f, g, &out).unwrap();
            assert_eq!(convert(&l, &s, g, Format::Data, &other).unwrap().0, data, "{f:?} to {g:?}");
        }
    }
}

#[test]
fn counts_and_missing_fields_are_filled_in() {
    let mut o = ibm();
    let book = "01 R.\n05 H.\n10 N PIC 9.\n05 A PIC 9V9.\n05 T OCCURS 0 TO 3 DEPENDING ON N.\n10 M PIC 9.\n10 U OCCURS 0 TO 3 DEPENDING ON M PIC X.";
    let json = br#"{"a":1.5,"t":[{"u":["X","Y"]},{}]}"#;
    let l = layout(book, &o).unwrap();
    let s = settings(Recfm::V);
    // the group that holds the count is missing altogether
    assert!(convert(&l, &s, Format::Jsonl, Format::Avro, json).is_err());
    o.fill = Fill::Initialize;
    let l = layout(book, &o).unwrap();
    for f in FORMATS {
        let (out, _) = convert(&l, &s, Format::Jsonl, f, json).unwrap();
        assert_eq!(convert(&l, &s, f, Format::Data, &out).unwrap().0, hex("000B0000 F2 F1F5 F2E7E8 F0"), "{f:?}");
    }
    let json = br#"{"h":{},"a":1.5,"t":[]}"#;
    o.fill = Fill::Error;
    let l = layout(book, &o).unwrap();
    assert_eq!(convert(&l, &s, Format::Jsonl, Format::Csv, json).unwrap().0, b"h.n,a,t.1.m,t.1.u.1,t.1.u.2,t.1.u.3,t.2.m,t.2.u.1,t.2.u.2,t.2.u.3,t.3.m,t.3.u.1,t.3.u.2,t.3.u.3\n0,1.5,,,,,,,,,,,,\n");
}

#[test]
fn no_records() {
    let l = layout(TWO, &ibm()).unwrap();
    for f in FORMATS {
        let (out, _) = convert(&l, &Settings::default(), Format::Data, f, &[]).unwrap();
        assert!(convert(&l, &Settings::default(), f, Format::Data, &out).unwrap().0.is_empty(), "{f:?}");
    }
}

#[test]
fn many_records() {
    // more than a Parquet row group, an Avro block and a read buffer
    let l = layout("01 R.\n05 N PIC 9(6).\n05 T OCCURS 2 PIC S9(3)V9 COMP-3.", &ibm()).unwrap();
    let row = |n: i64| Value::Rec(vec![Value::Int(n), Value::List(vec![Value::Dec(n as i128 % 9999), Value::Dec(-1)])]);
    let data: Vec<u8> = (0..150_000).flat_map(|n| l.encode(&row(n)).unwrap()).collect();
    for f in [Format::Parquet, Format::Avro] {
        let (out, _) = convert(&l, &Settings::default(), Format::Data, f, &data).unwrap();
        assert!(convert(&l, &Settings::default(), f, Format::Data, &out).unwrap().0 == data, "{f:?}");
    }
}

#[test]
fn csv_from_a_spreadsheet() {
    let l = layout("01 R.\n05 A PIC X(3).\n05 G.\n10 N PIC 9(2).\n05 T OCCURS 2 PIC X.", &ibm()).unwrap();
    // columns in another order, one of its own, no quotes round the empty text, a mark at the start, \r\n
    let csv = "\u{feff}g.n,a,t.1,t.2,note\r\n7,,x,,hello\r\n\r\n8,\"b\"\"\n\",,,\r\n";
    let (data, r) = convert(&l, &Settings::default(), Format::Csv, Format::Data, csv.as_bytes()).unwrap();
    assert_eq!(data, hex("404040 F0F7 A740  827F25 F0F8 4040"));
    assert_eq!(r.unknown, ["note"]);
    let e = convert(&l, &Settings::default(), Format::Csv, Format::Data, b"g.n,a\n1x,b\n").unwrap_err().0;
    assert_eq!(e, "record 1 (line 2): g.n: \"1x\" is not a number");
}

#[test]
fn skipping_bad_records() {
    let mut o = ibm();
    o.bad = Bad::Skip;
    let l = layout(TWO, &o).unwrap();
    let (out, r) = convert(&l, &Settings::default(), Format::Data, Format::Jsonl, &hex("C1F1 C240 C3F3")).unwrap();
    assert_eq!(out.iter().filter(|b| **b == b'\n').count(), 2);
    assert_eq!((r.skipped, r.why[0].as_str()), (1, "record 2 (file offset 2): n (N) at offset 1, PIC 9: it is blank, not a number"));
}

#[test]
fn check_says_what_would_change() {
    let l = layout("01 R.\n05 S PIC S9(2).\n05 FILLER PIC X.\n05 N PIC 9.", &ibm()).unwrap();
    let c = check(&hex("F1C2 40 F1  F1F2 40 F1  F1C2 E7 F1  F1C2 40 40")[..], &l, &Framing::default()).unwrap();
    assert_eq!((c.records, c.exact), (4, 1));
    let found: Vec<(&str, u64, bool)> = c.findings.iter().map(|f| (f.field.as_str(), f.first, f.bad)).collect();
    assert_eq!(found, [("S", 2, false), ("N", 4, true), ("(bytes outside the fields)", 3, false)]);
    assert_eq!(c.findings[0].example, "f1f2 comes back as f1c2");
}

#[test]
fn damaged_files_are_errors_not_panics() {
    let l = orders();
    let mut x = 88172645463325252_u64;
    let mut next = move || {
        x ^= x << 13;
        x ^= x >> 7;
        x ^= x << 17;
        x
    };
    let s = settings(Recfm::Vb);
    let (data, _) = convert(&l, &s, Format::Jsonl, Format::Data, JSON.as_bytes()).unwrap();
    for f in [Format::Data, Format::Jsonl, Format::Csv, Format::Avro] {
        let good = convert(&l, &s, Format::Data, f, &data).unwrap().0;
        for _ in 0..3000 {
            let mut b = good.clone();
            for _ in 0..1 + next() % 4 {
                let i = next() as usize % b.len();
                b[i] = next() as u8;
            }
            b.truncate(b.len() - next() as usize % 20);
            // either answer is fine; stopping the program is not
            let _ = convert(&l, &s, f, Format::Jsonl, &b);
        }
    }
    for _ in 0..3000 {
        let b: Vec<u8> = (0..next() % 400).map(|_| next() as u8).collect();
        let _ = l.decode(&b);
        let _ = l.measure(&b);
    }
}
