//! From copybook text to [`Layout`]. cobfront does the parsing: source
//! formats, sequence numbers, COPY inside the copybook, REPLACING.

use crate::layout::*;
use crate::rules::{self, Condition};
use crate::{err, Error, Result};
use cobfront::ast::{self, DataItem, PicCategory, Usage};
use cobfront::source::{detect_format, SourceFormat};
use cobfront::{CopyLoader, FsLoader, Severity};
use std::collections::{HashMap, HashSet};
use std::path::{Path, PathBuf};

const MAIN: &str = "COBDATA-INPUT";
/// Area A of a fixed-format line.
const A: &str = "       ";

struct Loader {
    text: String,
    path: String,
    files: FsLoader,
}

impl CopyLoader for Loader {
    fn load(&mut self, name: &str, lib: Option<&str>, from: &str) -> std::result::Result<(String, Vec<u8>), String> {
        if name == MAIN {
            return Ok((self.path.clone(), self.text.clone().into_bytes()));
        }
        self.files.load(name, lib, from)
    }
}

/// Read a copybook, or a program (then `options.record` says which record).
pub fn parse_file(path: &Path, dirs: &[PathBuf], options: &Options) -> Result<Layout> {
    let bytes = std::fs::read(path).map_err(|e| Error(format!("{}: {e}", path.display())))?;
    parse(&cobfront::source::decode(&bytes), &path.display().to_string(), dirs, options)
}

pub fn parse(text: &str, path: &str, dirs: &[PathBuf], options: &Options) -> Result<Layout> {
    let (text, dbcs) = hide_dbcs(text);
    let mut opts = cobfront::Options { resolve_names: false, ..Default::default() };
    // copybooks often start at 05, for the program to put under its own 01
    opts.ext.top_level_any_level = true;
    let files = FsLoader { include_dirs: dirs.to_vec(), ..Default::default() };
    let is_program = text.lines().any(|l| {
        let l = l.to_ascii_uppercase();
        l.contains("DIVISION") && !l.trim_start().starts_with('*') && l.chars().nth(6) != Some('*')
    });
    let mut loader = Loader { text: text.clone(), path: path.into(), files };
    let parsed = if is_program {
        cobfront::parse_source(&text, path, &mut loader, &opts)
    } else {
        let replacing: String = options.replacing.iter().map(|(a, b)| format!("\n{A} =={a}== BY =={b}==")).collect();
        let replacing = if replacing.is_empty() { replacing } else { format!(" REPLACING{replacing}") };
        let program = format!(
            "{A}IDENTIFICATION DIVISION.\n{A}PROGRAM-ID. COBDATA.\n{A}DATA DIVISION.\n{A}WORKING-STORAGE SECTION.\n{A}COPY \"{MAIN}\"{replacing}.\n"
        );
        // the program around it is indented to be right in either format
        opts.read.format = Some(format_of(&text));
        cobfront::parse_source(&program, path, &mut loader, &opts)
    };
    let errors: Vec<String> = parsed
        .diagnostics
        .iter()
        .filter(|d| d.severity == Severity::Error)
        .take(5)
        .map(|d| d.render(&parsed.pre.files))
        .collect();
    if !errors.is_empty() {
        return Err(Error(errors.join("\n")));
    }

    let mut items: Vec<&DataItem> = vec![];
    for p in &parsed.unit.programs {
        items.extend(p.data.files.iter().flat_map(|f| &f.records));
        items.extend(p.data.working_storage.iter().chain(&p.data.local_storage).chain(&p.data.linkage));
    }
    items.retain(|i| !matches!(i.level, 66 | 78 | 88));
    if items.is_empty() {
        return err!("{path}: no data items found");
    }

    let stem = Path::new(path).file_stem().map(|s| s.to_string_lossy().to_uppercase()).unwrap_or_default();
    let stem: String = stem.chars().map(|c| if c.is_ascii_alphanumeric() { c } else { '-' }).collect();
    let stem = if stem.is_empty() { "RECORD".to_string() } else { stem };
    let mut b = Builder { o: options, ids: 0, fillers: 0, names: HashMap::new(), used_bytes: HashSet::new(), dbcs };

    // items under no 01 are one record, named after the file
    let loose = items.iter().any(|i| !matches!(i.level, 1 | 77));
    let mut root = if loose {
        if options.record.is_some() || items.iter().any(|i| matches!(i.level, 1 | 77)) {
            return err!("{path}: items above any 01 can't be mixed with 01 records");
        }
        b.group(&stem, &items, Inherited::default())?
    } else {
        if let Some(want) = &options.record {
            items.retain(|i| i.name.as_deref().is_some_and(|n| n.eq_ignore_ascii_case(want)));
        }
        let names: Vec<&str> = items.iter().filter_map(|i| i.name.as_deref()).collect();
        match items.len() {
            0 => return err!("{path}: no record named {}", options.record.as_deref().unwrap_or("")),
            1 => b.item(items[0], 0, None, Inherited::default())?,
            n if options.when.is_empty() => {
                return err!(
                    "{path} has {n} records: {}\nPick one with --record NAME, or say how to tell them apart with \
                     --when 'NAME: CONDITION' for each",
                    names.join(", ")
                )
            }
            _ => b.records(&stem, &items)?,
        }
    };
    if let Some(n) = options.bytes.iter().find(|n| !b.used_bytes.contains(&n.to_uppercase())) {
        return err!("--bytes {n}: no text field of that name");
    }
    let ids = b.ids;
    link_counters(&mut root)?;
    mark_variable(&mut root, options);
    let mut notes = vec![];
    rules::attach(&mut root, options, &mut notes)?;
    let crate::value::Ty::Rec(rec) = root.item_ty("", options.bad == Bad::Null) else {
        return err!("{path}: {} is a single field, not a record", root.cobol);
    };
    if rec.cols.is_empty() {
        return err!("{path}: {} has no named fields", root.cobol);
    }
    Ok(Layout { root, rec, options: options.clone(), notes, ids })
}

/// cobfront looks for code in column 7. A short copybook may have none there,
/// but a level number and a name in columns 1-6 can't be a sequence number.
fn format_of(text: &str) -> SourceFormat {
    let level_first = |l: &str| {
        let start = l.len() - l.trim_start().len();
        let mut words = l.split_whitespace();
        let level = words.next().is_some_and(|w| w.len() <= 2 && w.bytes().all(|b| b.is_ascii_digit()));
        level && start < 5 && words.next().is_some_and(|w| w.starts_with(|c: char| c.is_alphabetic()))
    };
    if text.lines().any(level_first) { SourceFormat::Free } else { detect_format(text) }
}

/// cobfront reads GnuCOBOL's COBOL, which has no `PIC G ... DISPLAY-1`.
/// Rewrite it as national (the same two bytes per character, the same
/// columns) and remember the lines: those fields are raw bytes.
fn hide_dbcs(text: &str) -> (String, HashSet<u32>) {
    let mut lines = HashSet::new();
    let mut out = String::with_capacity(text.len());
    for (n, line) in text.split_inclusive('\n').enumerate() {
        let up = line.to_ascii_uppercase();
        let is_comment = up.trim_start().starts_with('*') || up.as_bytes().get(6) == Some(&b'*');
        let pic = if is_comment { None } else { up.find(" PIC ").map(|i| i + 5).or_else(|| up.find(" PICTURE ").map(|i| i + 9)) };
        let start = pic.map(|p| {
            let p = p + (up[p..].len() - up[p..].trim_start().len());
            if up[p..].starts_with("IS ") { p + 3 + (up[p + 3..].len() - up[p + 3..].trim_start().len()) } else { p }
        });
        match start {
            Some(p) if up[p..].starts_with('G') => {
                let end = up[p..].find(|c: char| c != 'G' && c != '(' && c != ')' && !c.is_ascii_digit()).map_or(up.len(), |e| p + e);
                lines.insert(n as u32 + 1);
                out += &line[..p];
                out += &up[p..end].replace('G', "N");
                let rest = &line[end..];
                match rest.to_ascii_uppercase().find("DISPLAY-1") {
                    Some(i) => out += &format!("{}NATIONAL {}", &rest[..i], &rest[i + 9..]),
                    None => out += rest,
                }
            }
            _ => out += line,
        }
    }
    (out, lines)
}

#[derive(Clone, Copy, Default)]
struct Inherited<'a> {
    usage: Option<&'a Usage>,
    sign: Option<&'a ast::SignClause>,
    sync: bool,
}

struct Builder<'a> {
    o: &'a Options,
    ids: usize,
    fillers: usize,
    /// Output names taken, per parent id.
    names: HashMap<(usize, String), usize>,
    used_bytes: HashSet<String>,
    dbcs: HashSet<u32>,
}

impl Builder<'_> {
    fn next_id(&mut self) -> usize {
        self.ids += 1;
        self.ids - 1
    }

    fn blank(&mut self, cobol: &str, level: u8, offset: usize) -> Field {
        Field {
            id: self.next_id(),
            cobol: cobol.to_string(),
            name: out_name(cobol, self.o.names),
            level,
            shape: String::new(),
            offset,
            pad: 0,
            size: 0,
            tail: 0,
            kind: Kind::Group(vec![]),
            scale: 0,
            precision: 0,
            occurs: None,
            variable: false,
            hidden: false,
            shown: true,
            redefines: None,
            rules: vec![],
            conditions: vec![],
        }
    }

    /// Items with no group above them.
    fn group(&mut self, name: &str, items: &[&DataItem], inh: Inherited) -> Result<Field> {
        let mut f = self.blank(name, 1, 0);
        let (slots, size, _) = self.slots(items, 0, f.id, inh)?;
        f.kind = Kind::Group(slots);
        f.size = size;
        Ok(f)
    }

    /// Several 01 records in one file: views of the same bytes.
    fn records(&mut self, name: &str, items: &[&DataItem]) -> Result<Field> {
        let mut root = self.blank(name, 0, 0);
        let views = items.iter().map(|i| self.item(i, 0, Some(root.id), Inherited::default())).collect::<Result<Vec<_>>>()?;
        let slot = Slot { views };
        root.size = slot.size();
        root.kind = Kind::Group(vec![slot]);
        Ok(root)
    }

    /// The members of a group, their size, and the strictest SYNC boundary in it.
    fn slots(&mut self, items: &[&DataItem], start: usize, parent: usize, inh: Inherited) -> Result<(Vec<Slot>, usize, usize)> {
        let mut slots: Vec<Slot> = vec![];
        let mut at = start;
        let mut align = 1;
        for item in items.iter().filter(|i| !matches!(i.level, 66 | 78 | 88)) {
            if let Some(target) = &item.redefines {
                let same = |v: &Field| v.cobol.eq_ignore_ascii_case(target);
                let Some(slot) = slots.last_mut().filter(|s| s.views.iter().any(same)) else {
                    return err!("{} REDEFINES {target}, which isn't the item before it", item.name.as_deref().unwrap_or("FILLER"));
                };
                let base = slot.views[0].offset;
                let v = self.item(item, base, Some(parent), inh)?;
                slot.views.push(v);
                at = at.max(slot.views[0].offset - slot.views[0].pad + slot.size());
            } else {
                let f = self.item(item, at, Some(parent), inh)?;
                at = f.offset + f.total();
                align = align.max(self.boundary(&f, item.synchronized || inh.sync));
                slots.push(Slot { views: vec![f] });
            }
        }
        Ok((slots, at - start, align))
    }

    /// The boundary SYNCHRONIZED puts an elementary item on, or 1.
    fn boundary(&self, f: &Field, sync: bool) -> usize {
        fn deepest(b: &Builder, f: &Field, sync: bool) -> usize {
            match &f.kind {
                Kind::Group(slots) => slots.iter().flat_map(|s| &s.views).map(|v| deepest(b, v, sync)).max().unwrap_or(1),
                _ if !sync => 1,
                Kind::Binary { .. } if f.size == 8 && b.o.gnu_sizes => 8,
                Kind::Binary { .. } if f.size >= 4 => 4,
                Kind::Binary { .. } if f.size == 2 => 2,
                Kind::Float32 => 4,
                Kind::Float64 => 8,
                _ => 1,
            }
        }
        deepest(self, f, sync)
    }

    fn item(&mut self, item: &DataItem, at: usize, parent: Option<usize>, inh: Inherited) -> Result<Field> {
        let filler = item.name.as_deref().is_none_or(|n| n.eq_ignore_ascii_case("FILLER"));
        let cobol = if filler {
            self.fillers += 1;
            format!("FILLER-{}", self.fillers)
        } else {
            item.name.clone().unwrap_or_default().to_uppercase()
        };
        let mut f = self.blank(&cobol, item.level, at);
        if let Some(p) = parent {
            let n = self.names.entry((p, f.name.clone())).or_insert(0);
            *n += 1;
            if *n > 1 {
                f.name = format!("{}_{n}", f.name);
            }
        }
        f.redefines = item.redefines.as_ref().map(|r| r.to_uppercase());
        if !item.inner_occurs.is_empty() {
            return err!("{cobol}: more than one OCCURS on an item");
        }
        for c in item.children.iter().filter(|c| c.level == 88) {
            f.conditions.push(Condition::from_ast(c)?);
        }
        let inh = Inherited {
            usage: item.usage.as_ref().or(inh.usage),
            sign: item.sign.as_ref().or(inh.sign),
            sync: item.synchronized || inh.sync,
        };
        let members: Vec<&DataItem> = item.children.iter().filter(|c| !matches!(c.level, 66 | 78 | 88)).collect();
        let is_group = item.picture.is_none() && !members.is_empty();
        if is_group {
            let (slots, size, align) = self.slots(&members, at, f.id, inh)?;
            f.hidden = filler && slots.iter().flat_map(|s| &s.views).all(|v| v.hidden) && !self.o.filler;
            f.kind = Kind::Group(slots);
            f.size = size;
            if item.occurs.is_some() {
                f.tail = (align - size % align) % align;
                f.size += f.tail;
            }
        } else {
            self.elementary(&mut f, item, inh)?;
            f.hidden = filler && !self.o.filler;
            let m = self.boundary(&f, inh.sync);
            f.pad = (m - at % m) % m;
            f.offset += f.pad;
        }
        if let Some(o) = &item.occurs {
            // the count's id is filled in by link_counters, once the whole record is known
            let count = o.depending_on.as_ref().map(|d| {
                let quals: String = d.qualifiers.iter().map(|q| format!(" OF {q}")).collect();
                format!("{}{quals}", d.name)
            });
            f.occurs = Some(Occurs { min: o.min as usize, max: o.max as usize, depending: count.as_ref().map(|_| 0), count });
        }
        Ok(f)
    }

    fn elementary(&mut self, f: &mut Field, item: &DataItem, inh: Inherited) -> Result<()> {
        let o = self.o;
        let name = f.cobol.clone();
        let usage = inh.usage;
        let mut shape = item.picture.as_ref().map(|p| format!("PIC {}", p.text)).unwrap_or_default();
        let native = o.native_little;
        let bin = |size: usize, signed: bool, little: bool| (Kind::Binary { signed, little: little && size > 1 }, size);

        // usages that need no PICTURE
        let bare = match usage {
            Some(Usage::Float { word }) => Some((
                match word.as_str() {
                    "COMP-1" | "COMPUTATIONAL-1" | "FLOAT-SHORT" => (Kind::Float32, 4),
                    "COMP-2" | "COMPUTATIONAL-2" | "FLOAT-LONG" => (Kind::Float64, 8),
                    w => return err!("{name}: USAGE {w} is not supported"),
                },
                word.clone(),
            )),
            Some(Usage::FixedBinary { word, signed }) => {
                let size = match word.as_str() {
                    w if w.contains("CHAR") => 1,
                    w if w.contains("SHORT") => 2,
                    w if w.contains("DOUBLE") || w.contains("C-LONG") => 8,
                    _ => 4,
                };
                Some((bin(size, *signed, native), format!("{word}{}", if *signed { "" } else { " UNSIGNED" })))
            }
            Some(Usage::Index) => Some((bin(4, true, native), "INDEX".into())),
            Some(Usage::Pointer { word }) => Some(((Kind::Bytes, if word.contains("PROCEDURE") { 8 } else { 4 }), word.clone())),
            Some(Usage::Other { word }) => return err!("{name}: USAGE {word} is not supported"),
            _ => None,
        };
        if let Some(((kind, size), word)) = bare {
            f.kind = kind;
            f.size = size;
            f.shape = word;
            return Ok(());
        }

        let Some(pic) = &item.picture else {
            return err!("{name} has no PICTURE and no fields under it");
        };
        let nines = pic.expanded.chars().filter(|c| *c == '9').count() as u32;
        let numeric = pic.category == PicCategory::Numeric;
        if numeric {
            f.scale = pic.scale;
            f.precision = pic.digits;
            if pic.digits > 38 {
                return err!("{name}: {} digits is more than the 38 that fit a decimal", pic.digits);
            }
        }
        let text = |size: u32| (Kind::Text { right: item.justified }, size as usize);
        (f.kind, f.size) = match (usage, numeric) {
            (Some(Usage::Packed), true) => {
                shape += " COMP-3";
                (Kind::Packed { digits: nines, signed: pic.signed, sign_nibble: true }, nines as usize / 2 + 1)
            }
            (Some(Usage::PackedUnsigned), true) => {
                shape += " COMP-6";
                (Kind::Packed { digits: nines, signed: false, sign_nibble: false }, (nines as usize).div_ceil(2))
            }
            (Some(Usage::Binary), true) => {
                shape += " COMP";
                bin(binary_size(nines, o.gnu_sizes, &name)?, pic.signed, false)
            }
            (Some(Usage::NativeBinary { word }), _) => {
                shape += &format!(" {word}");
                let comp_x = word.ends_with('X');
                let size = match (numeric, comp_x) {
                    (false, _) if pic.size <= 8 => pic.size as usize,
                    (false, _) => return err!("{name}: {word} longer than 8 bytes"),
                    // COMP-X takes the fewest bytes that hold the digits
                    (true, true) => match nines {
                        0..=2 => 1,
                        3..=4 => 2,
                        5..=7 => 3,
                        8..=9 => 4,
                        10..=12 => 5,
                        13..=14 => 6,
                        15..=16 => 7,
                        17..=18 => 8,
                        _ => return err!("{name}: {word} with more than 18 digits"),
                    },
                    (true, false) => binary_size(nines, o.gnu_sizes, &name)?,
                };
                bin(size, pic.signed, native && !comp_x)
            }
            (None | Some(Usage::Display), true) if !item.blank_when_zero => {
                let sign = match (pic.signed, inh.sign) {
                    (false, _) => Sign::None,
                    (true, None) => Sign::Trailing,
                    (true, Some(s)) => match (s.leading, s.separate) {
                        (false, false) => Sign::Trailing,
                        (true, false) => Sign::Leading,
                        (false, true) => Sign::TrailingSeparate,
                        (true, true) => Sign::LeadingSeparate,
                    },
                };
                match sign {
                    Sign::Leading => shape += " SIGN LEADING",
                    Sign::TrailingSeparate => shape += " SIGN TRAILING SEPARATE",
                    Sign::LeadingSeparate => shape += " SIGN LEADING SEPARATE",
                    _ => {}
                }
                let separate = matches!(sign, Sign::TrailingSeparate | Sign::LeadingSeparate) as usize;
                (Kind::Zoned { digits: nines, sign }, nines as usize + separate)
            }
            (_, true) if item.blank_when_zero => {
                // a number-edited item: spaces are one of its values
                shape += " BLANK WHEN ZERO";
                (f.scale, f.precision) = (0, 0);
                text(nines)
            }
            _ if matches!(pic.category, PicCategory::National | PicCategory::NationalEdited)
                || matches!(usage, Some(Usage::National)) =>
            {
                if self.dbcs.contains(&item.pos.line) {
                    shape = shape.replace('N', "G") + " DISPLAY-1";
                    (Kind::Bytes, pic.size as usize * 2)
                } else {
                    (f.scale, f.precision) = (0, 0);
                    (Kind::National, pic.size as usize * 2)
                }
            }
            (None | Some(Usage::Display), false) => text(pic.size),
            _ => return err!("{name}: PIC {} can't have this USAGE", pic.text),
        };
        if o.bytes.iter().any(|b| b.eq_ignore_ascii_case(&name)) && matches!(f.kind, Kind::Text { .. }) {
            self.used_bytes.insert(name);
            f.kind = Kind::Bytes;
        }
        f.shape = shape;
        Ok(())
    }
}

fn binary_size(digits: u32, one_byte: bool, name: &str) -> Result<usize> {
    Ok(match digits {
        0..=2 if one_byte => 1,
        0..=4 => 2,
        5..=9 => 4,
        10..=18 => 8,
        _ => return err!("{name}: a binary item with more than 18 digits"),
    })
}

fn out_name(cobol: &str, style: Names) -> String {
    let name = match style {
        Names::Cobol => return cobol.to_string(),
        Names::Snake => cobol.to_lowercase().replace('-', "_"),
        Names::Camel => {
            let mut parts = cobol.split(['-', '_']).filter(|p| !p.is_empty()).map(str::to_lowercase);
            let first = parts.next().unwrap_or_default();
            let capital = |p: String| {
                let mut c = p.chars();
                c.next().map(|f| f.to_uppercase().collect::<String>() + c.as_str()).unwrap_or_default()
            };
            first + &parts.map(capital).collect::<String>()
        }
    };
    if name.starts_with(|c: char| c.is_ascii_digit()) { format!("_{name}") } else { name }
}

/// Point every OCCURS DEPENDING ON at the field that holds its count.
fn link_counters(root: &mut Field) -> Result<()> {
    let index = rules::Index::new(root);
    fn go(f: &mut Field, index: &rules::Index) -> Result<()> {
        if let Some(Occurs { depending: Some(d), count: Some(name), .. }) = &mut f.occurs {
            let hits: Vec<_> = index.fields(name).into_iter().filter(|c| c.id < f.id).collect();
            match hits.as_slice() {
                [one] if one.countable => *d = one.id,
                // the same name in several records: the nearest one before the table is in ours
                [.., last] if last.countable => *d = last.id,
                [] => return err!("{}: OCCURS DEPENDING ON {name}, which isn't before it in the record", f.cobol),
                _ => return err!("{}: OCCURS DEPENDING ON {name}, which isn't a whole number", f.cobol),
            }
        }
        if let Kind::Group(slots) = &mut f.kind {
            for v in slots.iter_mut().flat_map(|s| &mut s.views) {
                go(v, index)?;
            }
        }
        Ok(())
    }
    go(root, &index)
}

fn mark_variable(f: &mut Field, o: &Options) -> bool {
    let mut any = false;
    if let Kind::Group(slots) = &mut f.kind {
        for v in slots.iter_mut().flat_map(|s| &mut s.views) {
            any |= mark_variable(v, o);
        }
    }
    f.variable = !o.odo_fixed && (any || f.occurs.as_ref().is_some_and(|o| o.depending.is_some()));
    f.variable
}
