//! Where every field of a record is, how its bytes read, and the type it
//! becomes outside COBOL.
//!
//! Sizes are Enterprise COBOL's: binary items take 2, 4 or 8 bytes, a table
//! with OCCURS DEPENDING ON takes only the entries in use, SYNCHRONIZED adds
//! slack bytes. [`Options`] switches to GnuCOBOL's where they differ.

use crate::codepage::CodePage;
use crate::rules::Rule;
use crate::value::{Col, Rec, Ty};
use crate::Result;

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Float {
    /// IBM hexadecimal floating point (HFP), what COMP-1 and COMP-2 are on z/OS.
    Ibm,
    Ieee,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Names {
    /// `cust_id`
    Snake,
    /// `custId`
    Camel,
    /// `CUST-ID`, as in the copybook
    Cobol,
}

/// What to do with a field whose bytes are not a value of its type.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Bad {
    Error,
    /// The field becomes null; every field is then nullable in schemas.
    Null,
    /// The whole record is left out.
    Skip,
}

/// What to write for a field that is missing or null.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Fill {
    Error,
    /// Zeros in numbers, spaces in text (what INITIALIZE does).
    Initialize,
    Spaces,
    LowValues,
}

#[derive(Debug, Clone)]
pub struct Options {
    pub encoding: CodePage,
    pub float: Float,
    /// COMP-5 and COMP-1/2 (IEEE) are little-endian. COMP is always big-endian.
    pub native_little: bool,
    /// GnuCOBOL's sizes: binary items of 1 or 2 digits take one byte, and
    /// SYNCHRONIZED puts 8-byte ones on a doubleword instead of a fullword.
    pub gnu_sizes: bool,
    /// Tables with DEPENDING ON always take their maximum size (GnuCOBOL's default).
    pub odo_fixed: bool,
    pub names: Names,
    /// Keep FILLER as `filler_1`, `filler_2`...
    pub filler: bool,
    /// Don't trim trailing spaces from text.
    pub keep_spaces: bool,
    pub bad: Bad,
    pub fill: Fill,
    /// Text fields to treat as raw bytes.
    pub bytes: Vec<String>,
    /// Which 01 to use, when there are several.
    pub record: Option<String>,
    /// `VIEW: CONDITION`, see [`crate::rules`].
    pub when: Vec<String>,
    /// COPY ... REPLACING pairs, such as (`:TAG:`, `CUST`).
    pub replacing: Vec<(String, String)>,
}

impl Options {
    /// A file as it is on the mainframe.
    pub fn mainframe() -> Result<Options> {
        Self::with_encoding("cp037")
    }

    /// The defaults that go with an encoding: z/OS for EBCDIC, GnuCOBOL on a PC for ASCII.
    pub fn with_encoding(name: &str) -> Result<Options> {
        let encoding = CodePage::named(name)?;
        let ebcdic = encoding.ebcdic;
        Ok(Options {
            encoding,
            float: if ebcdic { Float::Ibm } else { Float::Ieee },
            native_little: !ebcdic,
            gnu_sizes: !ebcdic,
            odo_fixed: !ebcdic,
            names: Names::Snake,
            filler: false,
            keep_spaces: false,
            bad: Bad::Error,
            fill: Fill::Error,
            bytes: vec![],
            record: None,
            when: vec![],
            replacing: vec![],
        })
    }
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Sign {
    None,
    /// In the zone of the last digit.
    Trailing,
    /// In the zone of the first digit.
    Leading,
    TrailingSeparate,
    LeadingSeparate,
}

#[derive(Debug, Clone, PartialEq)]
pub enum Kind {
    Text { right: bool },
    /// UTF-16, big-endian.
    National,
    Bytes,
    Zoned { digits: u32, sign: Sign },
    /// COMP-3; `sign_nibble` is false for COMP-6.
    Packed { digits: u32, signed: bool, sign_nibble: bool },
    Binary { signed: bool, little: bool },
    Float32,
    Float64,
    Group(Vec<Slot>),
}

/// A place in a group: one field, or several that redefine each other.
#[derive(Debug, Clone, PartialEq)]
pub struct Slot {
    /// The original first, then what redefines it.
    pub views: Vec<Field>,
}

impl Slot {
    /// Views that reach the output; more than one means each is nullable.
    pub fn shown(&self) -> impl Iterator<Item = &Field> {
        self.views.iter().filter(|v| v.shown && !v.hidden)
    }

    pub fn size(&self) -> usize {
        self.views.iter().map(|v| v.pad + v.total()).max().unwrap_or(0)
    }
}

#[derive(Debug, Clone, PartialEq)]
pub struct Occurs {
    pub min: usize,
    pub max: usize,
    /// The id of the field that holds the count.
    pub depending: Option<usize>,
    /// Its name, as DEPENDING ON gives it.
    pub count: Option<String>,
}

#[derive(Debug, Clone, PartialEq)]
pub struct Field {
    /// Position in the copybook, counted from 0.
    pub id: usize,
    /// `CUST-ID`, or `FILLER-2` for the second FILLER.
    pub cobol: String,
    pub name: String,
    pub level: u8,
    /// `PIC S9(5)V99 COMP-3`, for people.
    pub shape: String,
    /// Offset in the record with every table at its maximum and every subscript 1.
    pub offset: usize,
    /// Slack bytes before it (SYNCHRONIZED).
    pub pad: usize,
    /// Bytes of one occurrence, slack bytes after it included.
    pub size: usize,
    /// Slack bytes at the end of each occurrence.
    pub tail: usize,
    pub kind: Kind,
    /// Digits after the point; negative when P's stand for zeros before it.
    pub scale: i32,
    /// Digits of the value, P's included.
    pub precision: u32,
    pub occurs: Option<Occurs>,
    /// Holds a table whose size depends on the data.
    pub variable: bool,
    /// An unnamed field, or a group of only those: not in the output.
    pub hidden: bool,
    /// This view is one the rules can pick.
    pub shown: bool,
    pub redefines: Option<String>,
    /// (order given, rule)
    pub rules: Vec<(usize, Rule)>,
    /// Level 88: name and values as written.
    pub conditions: Vec<crate::rules::Condition>,
}

impl Field {
    /// All occurrences, at the maximum.
    pub fn total(&self) -> usize {
        self.size * self.occurs.as_ref().map_or(1, |o| o.max)
    }

    pub fn walk<'a>(&'a self, f: &mut dyn FnMut(&'a Field)) {
        f(self);
        if let Kind::Group(slots) = &self.kind {
            for v in slots.iter().flat_map(|s| &s.views) {
                v.walk(f);
            }
        }
    }

    pub fn find(&self, id: usize) -> Option<&Field> {
        let mut hit = None;
        self.walk(&mut |f| {
            if f.id == id {
                hit = Some(f)
            }
        });
        hit
    }

    fn elem_ty(&self) -> Ty {
        let digits = |p: u32| match p {
            0..=9 => Ty::I32,
            10..=18 => Ty::I64,
            _ => Ty::Dec { precision: p, scale: 0 },
        };
        match &self.kind {
            Kind::Text { .. } | Kind::National => Ty::Str,
            Kind::Bytes => Ty::Bytes,
            Kind::Float32 => Ty::F32,
            Kind::Float64 => Ty::F64,
            // a binary item can hold more than its PICTURE says
            Kind::Binary { signed, .. } => {
                let width = match (self.size, signed) {
                    (1, _) => 3,
                    (2, _) => 5,
                    (3, _) => 8,
                    (4, _) => 10,
                    (5, _) => 13,
                    (6, _) => 15,
                    (7, _) => 17,
                    (_, true) => 19,
                    (_, false) => 20,
                };
                match (self.scale, self.size, signed) {
                    (0, 1..=3, _) | (0, 4, true) => Ty::I32,
                    (0, 4..=7, _) | (0, _, true) => Ty::I64,
                    (s, ..) if s > 0 => Ty::Dec { precision: width.max(s as u32), scale: s as u32 },
                    (s, ..) => Ty::Dec { precision: width + s.unsigned_abs(), scale: 0 },
                }
            }
            _ if self.scale > 0 => {
                Ty::Dec { precision: self.precision.max(self.scale as u32), scale: self.scale as u32 }
            }
            _ => digits(self.precision),
        }
    }

    /// The type one occurrence becomes.
    pub fn item_ty(&self, path: &str, bad_null: bool) -> Ty {
        let Kind::Group(slots) = &self.kind else {
            return self.elem_ty();
        };
        let name = if path.is_empty() { self.name.clone() } else { format!("{path}_{}", self.name) };
        let mut cols = vec![];
        for slot in slots {
            let choice = slot.shown().count() > 1;
            for v in slot.shown() {
                let item = v.item_ty(&name, bad_null);
                let null = bad_null && !matches!(item, Ty::Rec(_));
                let (ty, null) = match &v.occurs {
                    Some(o) => {
                        let min = if o.depending.is_some() { o.min } else { o.max };
                        (Ty::List { item: Box::new(item), nullable: null, min, max: o.max }, false)
                    }
                    None => (item, null),
                };
                cols.push(Col {
                    name: v.name.clone(),
                    doc: format!("{:02} {} {}", v.level, v.cobol, v.shape).trim_end().to_string(),
                    nullable: choice || null,
                    ty,
                });
            }
        }
        Ty::Rec(Rec { name, cols })
    }
}

/// A record layout, ready to convert with.
#[derive(Debug, Clone)]
pub struct Layout {
    pub root: Field,
    pub rec: Rec,
    pub options: Options,
    /// Things the person should know: views left out, for one.
    pub notes: Vec<String>,
    /// Number of field ids.
    pub ids: usize,
}

impl Layout {
    /// The longest record.
    pub fn max_len(&self) -> usize {
        self.root.size
    }

    pub fn is_variable(&self) -> bool {
        self.root.variable
    }

    /// The layout as a compiler would list it.
    pub fn listing(&self) -> String {
        let mut out = String::from("  offset  length  field\n");
        fn go(f: &Field, depth: usize, out: &mut String) {
            let mut line = format!("{:8}{:8}  {}{:02} {}", f.offset, f.size, "  ".repeat(depth), f.level, f.cobol);
            if !f.shape.is_empty() {
                line += &format!("  {}", f.shape);
            }
            if let Some(o) = &f.occurs {
                match &o.count {
                    Some(c) => line += &format!("  OCCURS {} TO {} DEPENDING ON {c}", o.min, o.max),
                    None => line += &format!("  OCCURS {}", o.max),
                }
            }
            if let Some(r) = &f.redefines {
                line += &format!("  REDEFINES {r}");
            }
            out.push_str(&line);
            out.push('\n');
            if let Kind::Group(slots) = &f.kind {
                for v in slots.iter().flat_map(|s| &s.views) {
                    go(v, depth + 1, out);
                }
            }
        }
        go(&self.root, 0, &mut out);
        out
    }
}
