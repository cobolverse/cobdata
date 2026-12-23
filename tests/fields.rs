//! What each kind of field's bytes mean. The bytes are written out by hand
//! from IBM's data formats, not made with cobdata.

mod common;
use cobdata::layout::*;
use common::*;

/// `bytes` read as `json`, and `json` written as `bytes`.
fn both(item: &str, o: &Options, cases: &[(&str, &str)]) {
    let l = layout(&format!("01 R.\n05 F {item}."), o).unwrap();
    for (bytes, json) in cases {
        let line = format!("{{\"f\":{json}}}");
        assert_eq!(to_json(&l, &hex(bytes)).as_deref(), Ok(line.as_str()), "{item} {bytes}");
        assert_eq!(from_json(&l, &line).map(|h| hex(&h)), Ok(hex(bytes)), "{item} {json}");
    }
}

/// Bytes another program may write, that mean the same but don't come back the same.
fn reads(item: &str, o: &Options, bytes: &str, json: &str) {
    let l = layout(&format!("01 R.\n05 F {item}."), o).unwrap();
    assert_eq!(to_json(&l, &hex(bytes)), Ok(format!("{{\"f\":{json}}}")), "{item} {bytes}");
}

fn bad(item: &str, o: &Options, bytes: &str, why: &str) {
    let l = layout(&format!("01 R.\n05 F {item}."), o).unwrap();
    let e = to_json(&l, &hex(bytes)).unwrap_err().0;
    assert!(e.contains(why), "{item} {bytes}: {e}");
}

fn refuses(item: &str, json: &str, why: &str) {
    let l = layout(&format!("01 R.\n05 F {item}."), &ibm()).unwrap();
    let e = from_json(&l, &format!("{{\"f\":{json}}}")).unwrap_err().0;
    assert!(e.contains(why), "{item} {json}: {e}");
}

#[test]
fn text() {
    both("PIC X(5)", &ibm(), &[("C8 C9 40 40 40", "\"HI\""), ("40 C1 40 C2 40", "\" A B\""), ("40 40 40 40 40", "\"\"")]);
    both("PIC X(4) JUST RIGHT", &ibm(), &[("40 40 C8 C9", "\"HI\"")]);
    both("PIC X(2)", &ibm(), &[("00 FF", "\"\\u0000\u{9f}\"")]);
    // the same bytes are other characters in another country
    both("PIC X(2)", &Options::with_encoding("cp1047").unwrap(), &[("AD BD", "\"[]\"")]);
    both("PIC X(2)", &Options::with_encoding("cp273").unwrap(), &[("4A 63", "\"Ä[\"")]);
    both("PIC X", &Options::with_encoding("ibm-1140").unwrap(), &[("9F", "\"€\"")]);
    refuses("PIC X(2)", "\"ABC\"", "3 characters, the field 2");
    refuses("PIC X(2)", "\"€\"", "'€' is not in cp037");
}

#[test]
fn edited_and_blank_when_zero_are_text() {
    both("PIC ZZ9.99-", &ibm(), &[("40 F1 F2 4B F3 F4 60", "\" 12.34-\"")]);
    both("PIC 9(3) BLANK WHEN ZERO", &ibm(), &[("40 40 40", "\"\""), ("F0 F1 F2", "\"012\"")]);
}

#[test]
fn every_code_page_gives_every_byte_back() {
    for (page, _) in cobdata::codepage::CodePage::list() {
        let mut o = Options::with_encoding(&page).unwrap();
        o.keep_spaces = true;
        let l = layout("01 R.\n05 F PIC X(256).", &o).unwrap();
        let all: Vec<u8> = (0..=255).collect();
        assert_eq!(l.encode(&l.decode(&all).unwrap().value), Ok(all), "{page}");
    }
}

#[test]
fn zoned() {
    both("PIC 9(3)", &ibm(), &[("F1 F2 F3", "123"), ("F0 F0 F0", "0")]);
    both("PIC S9(3)", &ibm(), &[("F1 F2 C3", "123"), ("F1 F2 D3", "-123"), ("F0 F0 C0", "0")]);
    both("PIC S9(3) SIGN LEADING", &ibm(), &[("D1 F2 F3", "-123")]);
    both("PIC S9(3) SIGN TRAILING SEPARATE", &ibm(), &[("F1 F2 F3 60", "-123"), ("F1 F2 F3 4E", "123")]);
    both("PIC S9(3) SIGN LEADING SEPARATE", &ibm(), &[("60 F1 F2 F3", "-123")]);
    both("PIC S9(3)V99", &ibm(), &[("F0 F0 F1 F2 D5", "-1.25"), ("F0 F0 F0 F0 D5", "-0.05")]);
    both("PIC 9(20)", &ibm(), &[("F9 F9 F9 F9 F9 F9 F9 F9 F9 F9 F9 F9 F9 F9 F9 F9 F9 F9 F9 F9", "99999999999999999999")]);
    reads("PIC S9(3)", &ibm(), "F1 F2 F3", "123");
    reads("PIC S9(3)", &ibm(), "F0 F0 D0", "0");
    bad("PIC 9(3)", &ibm(), "40 40 40", "it is blank");
    bad("PIC 9(3)", &ibm(), "F1 F2 D3", "no S");
    bad("PIC 9(3)", &ibm(), "F1 C2 F3", "not a zoned decimal");
    bad("PIC S9(3)", &ibm(), "F1 F2 CA", "not a zoned decimal");
    refuses("PIC 9(3)", "1000", "more digits");
    refuses("PIC 9(3)", "-1", "no S");
    refuses("PIC 9(3)V9", "1.25", "exactly");
}

#[test]
fn zoned_in_ascii() {
    let o = Options::with_encoding("ascii").unwrap();
    both("PIC S9(3)", &o, &[("31 32 33", "123"), ("31 32 73", "-123")]);
    // files translated from EBCDIC character by character
    reads("PIC S9(3)", &o, "31 32 43", "123");
    reads("PIC S9(3)", &o, "31 32 4C", "-123");
    reads("PIC S9(3)", &o, "31 32 7D", "-120");
}

#[test]
fn p_positions() {
    both("PIC 9(2)PPP", &ibm(), &[("F1 F2", "12000")]);
    both("PIC S9(2)PPP COMP-3", &ibm(), &[("01 2D", "-12000")]);
    both("PIC VPP99", &ibm(), &[("F1 F2", "0.0012")]);
    refuses("PIC 9(2)PPP", "12001", "exactly");
}

#[test]
fn packed() {
    both("PIC S9(5) COMP-3", &ibm(), &[("12 34 5C", "12345"), ("12 34 5D", "-12345")]);
    both("PIC S9(4) COMP-3", &ibm(), &[("01 23 4C", "1234")]);
    both("PIC 9(3) COMP-3", &ibm(), &[("12 3F", "123")]);
    both("PIC S9(7)V99 PACKED-DECIMAL", &ibm(), &[("00 00 12 99 0C", "129.90")]);
    both("PIC 9(4) COMP-6", &ibm(), &[("12 34", "1234")]);
    both("PIC S9(31) COMP-3", &ibm(), &[("99 99 99 99 99 99 99 99 99 99 99 99 99 99 99 9D", "-9999999999999999999999999999999")]);
    reads("PIC S9(3) COMP-3", &ibm(), "12 3F", "123");
    bad("PIC S9(3) COMP-3", &ibm(), "40 40", "not a packed decimal");
    bad("PIC S9(3) COMP-3", &ibm(), "12 34", "not a packed decimal");
    bad("PIC S9(2) COMP-3", &ibm(), "12 3C", "more than 2 digits");
    bad("PIC 9(3) COMP-3", &ibm(), "12 3D", "no S");
}

#[test]
fn binary() {
    both("PIC S9(4) COMP", &ibm(), &[("FF FF", "-1"), ("7F FF", "32767")]);
    both("PIC 9(4) COMP", &ibm(), &[("FF FF", "65535")]);
    both("PIC S9 COMP-5", &ibm(), &[("00 07", "7")]);
    both("PIC S9(9) COMP", &ibm(), &[("80 00 00 00", "-2147483648")]);
    both("PIC 9(9) COMP", &ibm(), &[("FF FF FF FF", "4294967295")]);
    both("PIC S9(18) COMP", &ibm(), &[("80 00 00 00 00 00 00 00", "-9223372036854775808")]);
    both("PIC 9(18) COMP", &ibm(), &[("FF FF FF FF FF FF FF FF", "18446744073709551615")]);
    both("PIC S9(3)V99 COMP", &ibm(), &[("FF FF FF FF", "-0.01")]);
    both("BINARY-SHORT", &ibm(), &[("FF FE", "-2")]);
    let ascii = Options::with_encoding("ascii").unwrap();
    both("PIC S9(4) COMP-5", &ascii, &[("FE FF", "-2")]);
    both("PIC S9(4) COMP", &ascii, &[("FF FE", "-2")]);
    both("PIC S9 COMP", &ascii, &[("FE", "-2")]);
    both("PIC 9(6) COMP-X", &ascii, &[("01 00 00", "65536")]);
    refuses("PIC S9(4) COMP", "32768", "doesn't fit 2 bytes");
}

#[test]
fn ibm_floating_point() {
    // -118.625 is the example in the Principles of Operation's description of HFP
    both("COMP-1", &ibm(), &[("C2 76 A0 00", "-118.625"), ("41 10 00 00", "1"), ("00 00 00 00", "0"), ("40 80 00 00", "0.5")]);
    both("COMP-2", &ibm(), &[("C2 76 A0 00 00 00 00 00", "-118.625")]);
    // 7.2E75, the largest, is too big for a 32-bit IEEE float
    bad("COMP-1", &ibm(), "7F FF FF FF", "outside the range");
    let l = layout("01 R.\n05 F COMP-2.", &ibm()).unwrap();
    for v in [f64::MIN_POSITIVE, 1e300] {
        assert!(from_json(&l, &format!("{{\"f\":{v:e}}}")).is_err());
    }
    let mut o = ibm();
    o.float = Float::Ieee;
    both("COMP-1", &o, &[("C2 ED 40 00", "-118.625")]);
    bad("COMP-1", &o, "7F C0 00 00", "not a finite number");
}

#[test]
fn floats_survive_hexadecimal() {
    let mut x = 0x1234_5678_9abc_def1_u64;
    for _ in 0..20_000 {
        x ^= x << 13;
        x ^= x >> 7;
        x ^= x << 17;
        let v = (x as i64 as f64) * 2f64.powi((x % 300) as i32 - 200);
        let raw = cobdata::codec::f64_to_hfp(v, 8).unwrap();
        // 56 bits of hexadecimal hold any 53-bit double
        assert_eq!(cobdata::codec::hfp_to_f64(&raw), v);
    }
}

#[test]
fn national_dbcs_and_raw_bytes() {
    both("PIC N(3) NATIONAL", &ibm(), &[("00 41 65 E5 00 20", "\"A日\"")]);
    both("PIC G(2) DISPLAY-1", &ibm(), &[("42 C1 42 C2", "\"42c142c2\"")]);
    both("POINTER", &ibm(), &[("00 00 12 34", "\"00001234\"")]);
    let mut o = ibm();
    o.bytes = vec!["f".into()];
    both("PIC X(3)", &o, &[("00 01 FE", "\"0001fe\"")]);
}
