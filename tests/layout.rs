//! Offsets, tables, redefinitions and the rules that pick between them.

mod common;
use cobdata::copybook;
use cobdata::layout::*;
use common::*;

fn offsets(l: &Layout) -> Vec<(String, usize, usize)> {
    let mut out = vec![];
    l.root.walk(&mut |f| out.push((f.cobol.clone(), f.offset, f.size)));
    out
}

fn at(l: &Layout, name: &str) -> (usize, usize) {
    offsets(l).into_iter().find(|f| f.0 == name).map(|f| (f.1, f.2)).unwrap()
}

#[test]
fn slack_bytes_in_a_table() {
    // WORK-RECORD, the example under "Slack bytes" in the Enterprise COBOL language reference
    let l = layout(
        "01 WORK-RECORD.
         05 WORK-CODE PIC X.
         05 COMP-TABLE OCCURS 10 TIMES.
         10 COMP-TYPE PIC X.
         10 COMP-PAY PIC S9(4)V99 COMP SYNC.
         10 COMP-HRS PIC S9(3) COMP SYNC.
         10 COMP-NAME PIC X(5).",
        &ibm(),
    )
    .unwrap();
    assert_eq!(at(&l, "COMP-TYPE"), (1, 1));
    assert_eq!(at(&l, "COMP-PAY"), (4, 4));
    assert_eq!(at(&l, "COMP-HRS"), (8, 2));
    assert_eq!(at(&l, "COMP-NAME"), (10, 5));
    assert_eq!(at(&l, "COMP-TABLE"), (1, 16));
    assert_eq!(l.max_len(), 161);
}

#[test]
fn sync_boundaries() {
    let book = "01 R.\n05 A PIC X.\n05 B PIC S9(18) COMP SYNC.\n05 C PIC X.\n05 D COMP-2 SYNC.";
    let l = layout(book, &ibm()).unwrap();
    assert_eq!((at(&l, "B").0, at(&l, "D").0), (4, 16));
    let l = layout(book, &Options::with_encoding("ascii").unwrap()).unwrap();
    assert_eq!((at(&l, "B").0, at(&l, "D").0), (8, 24));
}

#[test]
fn tables_that_vary() {
    let book = "01 R.\n05 N PIC 9.\n05 T OCCURS 0 TO 3 DEPENDING ON N PIC X(2).\n05 Z PIC X.";
    let l = layout(book, &ibm()).unwrap();
    let json = r#"{"n":2,"t":["A","B"],"z":"Z"}"#;
    assert_eq!(to_json(&l, &hex("F2 C140 C240 E9")).as_deref(), Ok(json));
    assert_eq!(from_json(&l, json), Ok("f2c140c240e9".into()));
    // the count can be left out
    assert_eq!(from_json(&l, r#"{"t":["A"],"z":"Z"}"#), Ok("f1c140e9".into()));
    assert!(from_json(&l, r#"{"n":3,"t":["A"],"z":"Z"}"#).unwrap_err().0.contains("N is 3, but there are 1"));
    assert!(to_json(&l, &hex("F9 C140")).unwrap_err().0.contains("holds 0 to 3"));

    let mut o = ibm();
    o.odo_fixed = true;
    let l = layout(book, &o).unwrap();
    assert_eq!(to_json(&l, &hex("F2 C140 C240 4040 E9")).as_deref(), Ok(json));
    assert_eq!(from_json(&l, json), Ok("f2c140c2404040e9".into()));
}

#[test]
fn a_varying_table_inside_another() {
    let l = layout(
        "01 R.\n05 N PIC 9.\n05 G OCCURS 1 TO 3 DEPENDING ON N.\n10 M PIC 9.\n10 T OCCURS 0 TO 4 DEPENDING ON M PIC 9.",
        &ibm(),
    )
    .unwrap();
    let json = r#"{"n":2,"g":[{"m":1,"t":[7]},{"m":3,"t":[1,2,3]}]}"#;
    assert_eq!(to_json(&l, &hex("F2 F1F7 F3F1F2F3")).as_deref(), Ok(json));
    assert_eq!(from_json(&l, json), Ok("f2f1f7f3f1f2f3".into()));
}

const PAY: &str = "01 R.
05 K PIC X.
88 IS-CARD VALUE 'C'.
88 IS-BANK VALUE 'B' 'T'.
05 CARD.
10 NUM PIC 9(4).
05 BANK REDEFINES CARD.
10 CODE PIC X(3).
05 Z PIC X.";

#[test]
fn redefines() {
    let rules = ["CARD: IS-CARD", "BANK: IS-BANK"];
    let l = layout(PAY, &ibm_when(&rules)).unwrap();
    for (bytes, json) in [("c3f0f0f4f2e9", r#"{"k":"C","card":{"num":42},"z":"Z"}"#), ("e3c1c2c340e9", r#"{"k":"T","bank":{"code":"ABC"},"z":"Z"}"#)] {
        assert_eq!(to_json(&l, &hex(bytes)).as_deref(), Ok(json));
        assert_eq!(from_json(&l, json).as_deref(), Ok(bytes));
    }
    assert!(to_json(&l, &hex("E7 F0F0F0F0 E9")).unwrap_err().0.contains("no --when rule matches"));
    let two = r#"{"k":"C","card":{"num":42},"bank":{"code":"A"},"z":"Z"}"#;
    assert!(from_json(&l, two).unwrap_err().0.contains("share the same bytes"));

    // rules without the original leave it for everything else
    for rule in ["BANK: K = 'B', 'T'", "BANK: NOT IS-CARD", "BANK: K <> 'C'", "bank: k = 'S' thru 'U' or 'B'"] {
        let l = layout(PAY, &ibm_when(&[rule])).unwrap();
        assert!(to_json(&l, &hex("C3 F0F0F4F2 E9")).unwrap().contains("card"), "{rule}");
        assert!(to_json(&l, &hex("E3 C1C2C340 E9")).unwrap().contains("bank"), "{rule}");
    }
    // no rule: the original, and a note
    let l = layout(PAY, &ibm()).unwrap();
    assert!(l.notes[0].contains("BANK left out"));
    // always the other one
    let l = layout(PAY, &ibm_when(&["BANK"])).unwrap();
    assert_eq!(to_json(&l, &hex("C3 C1C2C340 E9")).unwrap(), r#"{"k":"C","bank":{"code":"ABC"},"z":"Z"}"#);
}

#[test]
fn a_rule_can_look_inside_its_own_view_and_table_entry() {
    let l = layout(
        "01 R.\n05 T OCCURS 2.\n10 A.\n15 AK PIC X.\n15 AV PIC X.\n10 B REDEFINES A.\n15 BK PIC X.\n15 BV PIC 9.",
        &ibm_when(&["A: AK = 'A'", "B: BK = 'B'"]),
    )
    .unwrap();
    assert_eq!(to_json(&l, &hex("C2F7 C1E7")).unwrap(), r#"{"t":[{"b":{"bk":"B","bv":7}},{"a":{"ak":"A","av":"X"}}]}"#);
}

#[test]
fn rules_compare_numbers_as_numbers() {
    let book = "01 R.\n05 N PIC S9(3)V9 COMP-3.\n05 A PIC X.\n05 B REDEFINES A PIC 9.";
    for (rule, hit) in [("B: N = 1.5", true), ("B: N = 1.50", true), ("B: N = 1 THRU 2", true), ("B: N = 2", false), ("B: N = ZERO", false)] {
        let l = layout(book, &ibm_when(&[rule])).unwrap();
        assert_eq!(to_json(&l, &hex("00015C F7")).unwrap().contains("\"b\":7"), hit, "{rule}");
    }
}

#[test]
fn several_records_in_a_file() {
    let book = "01 HEAD.\n05 K PIC X.\n05 DAY-NO PIC 9(3).\n01 BODY.\n05 K PIC X.\n05 AMT PIC S9(3) COMP-3.";
    let e = layout(book, &ibm()).unwrap_err().0;
    assert!(e.contains("HEAD, BODY") && e.contains("--record"), "{e}");
    let l = layout(book, &ibm_when(&["HEAD: K = 'H'", "BODY: K OF BODY = 'B'"])).unwrap();
    assert_eq!(to_json(&l, &hex("C8 F0F1F2")).unwrap(), r#"{"head":{"k":"H","day_no":12}}"#);
    let json = r#"{"body":{"k":"B","amt":-5}}"#;
    assert_eq!(to_json(&l, &hex("C2 005D")).unwrap(), json);
    assert_eq!(from_json(&l, json), Ok("c2005d".into()));
    let mut o = ibm();
    o.record = Some("body".into());
    assert_eq!(to_json(&layout(book, &o).unwrap(), &hex("C2 005D")).unwrap(), r#"{"k":"B","amt":-5}"#);
}

#[test]
fn rules_that_make_no_sense() {
    for (rule, why) in [
        ("NOPE: IS-CARD", "isn't a REDEFINES"),
        ("K: IS-CARD", "isn't a REDEFINES"),
        ("BANK: NOPE", "no 88-level called NOPE"),
        ("BANK: NOPE = 'A'", "no field called NOPE"),
        ("BANK: K = A", "put text in quotes"),
        ("BANK: K = 'A", "not closed"),
        ("BANK: K > 'A'", "unexpected"),
    ] {
        let e = layout(PAY, &ibm_when(&[rule])).unwrap_err().0;
        assert!(e.contains(why), "{rule}: {e}");
    }
}

#[test]
fn copybooks_as_they_come() {
    // sequence numbers, an identification area, no 01, a tag to replace, names in lower case
    let text = "000100* A CUSTOMER                                                         CUST0001
000200     05  :TAG:-ID        PIC 9(4).                                    CUST0002
000300     05  :tag:-name      pic x(3).                                    CUST0003
";
    let mut o = ibm();
    o.replacing = vec![(":TAG:".into(), "CUST".into())];
    let l = copybook::parse(text, "dir/my.book.cpy", &[], &o).unwrap();
    assert_eq!((l.root.cobol.as_str(), l.max_len()), ("MY-BOOK", 7));
    assert_eq!(to_json(&l, &hex("F0F0F4F2 C1C2C3")).unwrap(), r#"{"cust_id":42,"cust_name":"ABC"}"#);
    // free format
    let l = copybook::parse("01 r.\n  05 a pic 9. *> one\n", "x.cpy", &[], &ibm()).unwrap();
    assert_eq!(l.max_len(), 1);
    assert!(copybook::parse("       01 R.\n           05 A PIC Q.\n", "bad.cpy", &[], &ibm()).unwrap_err().0.contains("bad.cpy:2"));
}

#[test]
fn a_record_from_a_program() {
    let text = "       IDENTIFICATION DIVISION.
       PROGRAM-ID. P.
       DATA DIVISION.
       FILE SECTION.
       FD  F.
       01  F-REC.
           05  A  PIC 9.
       WORKING-STORAGE SECTION.
       01  WS-X  PIC X.
       PROCEDURE DIVISION.
           STOP RUN.
";
    let mut o = ibm();
    o.record = Some("F-REC".into());
    assert_eq!(copybook::parse(text, "p.cbl", &[], &o).unwrap().max_len(), 1);
}

#[test]
fn names() {
    let book = "01 R.\n05 CUST-ID PIC 9.\n05 1ST PIC 9.\n05 FILLER PIC X.\n05 FILLER.\n10 IN-ID PIC 9.";
    let mut o = ibm();
    let name = |o: &Options| to_json(&layout(book, o).unwrap(), &hex("F1F2E7F3")).unwrap();
    assert_eq!(name(&o), r#"{"cust_id":1,"_1st":2,"filler_2":{"in_id":3}}"#);
    o.names = Names::Camel;
    o.filler = true;
    assert_eq!(name(&o), r#"{"custId":1,"_1st":2,"filler1":"X","filler2":{"inId":3}}"#);
    o.names = Names::Cobol;
    assert_eq!(name(&o), r#"{"CUST-ID":1,"1ST":2,"FILLER-1":"X","FILLER-2":{"IN-ID":3}}"#);
}

#[test]
fn fields_with_no_value() {
    let book = "01 R.\n05 A PIC X(2).\n05 B PIC S9(3) COMP-3.\n05 C OCCURS 2 PIC 9.";
    let mut o = ibm();
    assert!(from_json(&layout(book, &o).unwrap(), r#"{"b":1,"c":[1,2]}"#).unwrap_err().0.contains("a (A) has no value"));
    for (fill, want) in [(Fill::Initialize, "4040000cf0f0"), (Fill::Spaces, "404040404040"), (Fill::LowValues, "000000000000")] {
        o.fill = fill;
        assert_eq!(from_json(&layout(book, &o).unwrap(), "{}").as_deref(), Ok(want));
    }
}

#[test]
fn bytes_that_are_not_values() {
    let book = "01 R.\n05 A PIC 9(2).\n05 B PIC X.";
    let mut o = ibm();
    let e = to_json(&layout(book, &o).unwrap(), &hex("4040C1")).unwrap_err().0;
    assert_eq!(e, "a (A) at offset 0, PIC 9(2): it is blank, not a number");
    o.bad = Bad::Null;
    let l = layout(book, &o).unwrap();
    assert_eq!(to_json(&l, &hex("4040C1")).unwrap(), r#"{"a":null,"b":"A"}"#);
    assert_eq!(to_json(&l, &hex("F1F2")).unwrap(), r#"{"a":12,"b":null}"#);
    assert!(l.rec.cols.iter().all(|c| c.nullable));
}
