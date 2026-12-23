//! CSV: a row per record, a column per elementary field. Groups become
//! `address.city`, table entries `lines.1.qty`.

use crate::value::{bind, dec_to_string, to_hex, Node, Rec, Ty, Value};
use crate::{err, Error, Result};
use std::collections::HashMap;
use std::io::{BufRead, Write};

/// Every column, in order.
pub fn header(rec: &Rec) -> Vec<String> {
    fn go(ty: &Ty, path: String, out: &mut Vec<String>) {
        match ty {
            Ty::Rec(r) => {
                for c in &r.cols {
                    go(&c.ty, if path.is_empty() { c.name.clone() } else { format!("{path}.{}", c.name) }, out);
                }
            }
            Ty::List { item, max, .. } => (1..=*max).for_each(|i| go(item, format!("{path}.{i}"), out)),
            _ => out.push(path),
        }
    }
    let mut out = vec![];
    go(&Ty::Rec(rec.clone()), String::new(), &mut out);
    out
}

pub struct Writer<W: Write> {
    out: W,
    sep: char,
    started: bool,
}

impl<W: Write> Writer<W> {
    pub fn new(out: W, sep: char) -> Self {
        Writer { out, sep, started: false }
    }

    fn start(&mut self, rec: &Rec) -> Result<()> {
        if !self.started {
            self.started = true;
            let names: Vec<String> = header(rec).iter().map(|h| quote(h, self.sep, false)).collect();
            writeln!(self.out, "{}", names.join(&self.sep.to_string()))?;
        }
        Ok(())
    }

    pub fn write(&mut self, rec: &Rec, v: &Value) -> Result<()> {
        self.start(rec)?;
        let mut cells = vec![];
        record(rec, v, self.sep, &mut cells);
        writeln!(self.out, "{}", cells.join(&self.sep.to_string()))?;
        Ok(())
    }

    pub fn finish(mut self, rec: &Rec) -> Result<W> {
        self.start(rec)?;
        self.out.flush()?;
        Ok(self.out)
    }
}

fn record(rec: &Rec, v: &Value, sep: char, out: &mut Vec<String>) {
    for (i, c) in rec.cols.iter().enumerate() {
        let v = if let Value::Rec(vals) = v { vals.get(i).unwrap_or(&Value::Null) } else { &Value::Null };
        cell(&c.ty, v, sep, out);
    }
}

fn cell(ty: &Ty, v: &Value, sep: char, out: &mut Vec<String>) {
    match (ty, v) {
        (Ty::Rec(r), _) => record(r, v, sep, out),
        (Ty::List { item, max, .. }, _) => {
            let vs: &[Value] = if let Value::List(vs) = v { vs } else { &[] };
            (0..*max).for_each(|i| cell(item, vs.get(i).unwrap_or(&Value::Null), sep, out));
        }
        (Ty::Dec { scale, .. }, Value::Dec(n)) => out.push(dec_to_string(*n, *scale)),
        // a quoted empty cell is empty text; an unquoted one is no value
        (_, Value::Str(s)) => out.push(quote(s, sep, true)),
        (_, Value::Bytes(b)) => out.push(to_hex(b)),
        (_, Value::Int(n)) => out.push(n.to_string()),
        (_, Value::F32(f)) => out.push(f.to_string()),
        (_, Value::F64(f)) => out.push(f.to_string()),
        _ => out.push(String::new()),
    }
}

fn quote(s: &str, sep: char, mark_empty: bool) -> String {
    let odd = s.contains([sep, '"', '\n', '\r']) || s.starts_with(' ') || s.ends_with(' ') || (s.is_empty() && mark_empty);
    if odd { format!("\"{}\"", s.replace('"', "\"\"")) } else { s.to_string() }
}

/// A cell, and whether it was in quotes.
type Cell = (String, bool);

/// The next row, or None at the end. `line` counts lines, for messages.
fn row(src: &mut impl BufRead, sep: char, line: &mut u64) -> Result<Option<Vec<Cell>>> {
    let mut text = String::new();
    loop {
        let start = text.len();
        if src.read_line(&mut text).map_err(|e| Error(format!("line {}: {e}", *line + 1)))? == 0 {
            if text.is_empty() {
                return Ok(None);
            }
            return err!("line {line}: a quote is not closed");
        }
        *line += 1;
        if start == 0 && text.trim().is_empty() {
            text.clear();
            continue;
        }
        // an odd number of quotes so far: the cell goes on in the next line
        if text.bytes().filter(|b| *b == b'"').count() % 2 == 0 {
            break;
        }
    }
    let text = text.strip_suffix('\n').unwrap_or(&text);
    let text = text.strip_suffix('\r').unwrap_or(text);
    let mut cells = vec![];
    let mut it = text.chars().peekable();
    loop {
        let mut cell = String::new();
        let quoted = it.peek() == Some(&'"');
        if quoted {
            it.next();
            while let Some(c) = it.next() {
                if c != '"' {
                    cell.push(c);
                } else if it.peek() == Some(&'"') {
                    it.next();
                    cell.push('"');
                } else {
                    break;
                }
            }
        }
        while let Some(c) = it.next_if(|c| *c != sep) {
            cell.push(c);
        }
        cells.push((cell, quoted));
        if it.next().is_none() {
            return Ok(Some(cells));
        }
    }
}

pub fn read(mut src: impl BufRead, sep: char, rec: &Rec, unknown: &mut Vec<String>, each: &mut dyn FnMut(Value) -> Result<()>) -> Result<()> {
    let mut line = 0;
    let Some(head) = row(&mut src, sep, &mut line)? else { return err!("the CSV has no header row") };
    let mut at: HashMap<String, usize> = HashMap::new();
    for (i, (name, _)) in head.iter().enumerate() {
        at.insert(name.trim_start_matches('\u{feff}').trim().to_string(), i);
    }
    let known = header(rec);
    let mut extra: Vec<&String> = at.keys().filter(|k| !known.contains(k)).collect();
    extra.sort();
    unknown.extend(extra.into_iter().cloned());
    let cols: Vec<Option<usize>> = known.iter().map(|k| at.get(k).copied()).collect();
    if cols.iter().all(Option::is_none) {
        return err!("no column of the CSV is a field of the copybook; expected {}", known.iter().take(5).cloned().collect::<Vec<_>>().join(", "));
    }
    let ty = Ty::Rec(rec.clone());
    let mut n = 0u64;
    while let Some(cells) = row(&mut src, sep, &mut line)? {
        n += 1;
        let fail = |e: Error| Error(format!("record {n} (line {line}): {e}"));
        if cells.len() > head.len() {
            return Err(fail(Error(format!("{} cells, but the header has {}", cells.len(), head.len()))));
        }
        let mut cur = cols.iter().map(|c| c.and_then(|c| cells.get(c)));
        let node = present(&ty, false, node(&ty, &mut cur));
        each(bind(&ty, node, "", unknown).map_err(fail)?).map_err(fail)?;
    }
    Ok(())
}

/// Build the value whose cells come next: null when they are all empty.
fn node(ty: &Ty, cells: &mut dyn Iterator<Item = Option<&Cell>>) -> Node {
    match ty {
        Ty::Rec(r) => {
            let vals: Vec<Node> = r.cols.iter().map(|c| node(&c.ty, cells)).collect();
            if vals.iter().all(|n| *n == Node::Null) {
                return Node::Null;
            }
            Node::Map(r.cols.iter().zip(vals).map(|(c, n)| (c.name.clone(), present(&c.ty, c.nullable, n))).collect())
        }
        Ty::List { item, nullable, min, max } => {
            let mut items: Vec<Node> = (0..*max).map(|_| node(item, cells)).collect();
            let used = items.iter().rposition(|n| *n != Node::Null).map_or(0, |i| i + 1);
            if used == 0 {
                return Node::Null;
            }
            items.truncate(used.max(*min));
            Node::List(items.into_iter().map(|n| present(item, *nullable, n)).collect())
        }
        ty => match cells.next().flatten() {
            Some((s, true)) => Node::Str(s.clone()),
            Some((s, false)) if s.is_empty() => Node::Null,
            Some((s, false)) if *ty == Ty::Str => Node::Str(s.clone()),
            Some((s, false)) => Node::Num(s.clone()),
            None => Node::Null,
        },
    }
}

/// In a record that is there, a field that can't be null and has only empty
/// cells is empty: empty text, a table with no entries.
fn present(ty: &Ty, nullable: bool, n: Node) -> Node {
    if n != Node::Null || nullable {
        return n;
    }
    match ty {
        Ty::Str => Node::Str(String::new()),
        Ty::Rec(r) => Node::Map(r.cols.iter().map(|c| (c.name.clone(), present(&c.ty, c.nullable, Node::Null))).collect()),
        Ty::List { min, max, .. } if min != max => Node::List(vec![]),
        Ty::List { item, nullable, max, .. } => Node::List(vec![present(item, *nullable, Node::Null); *max]),
        _ => Node::Null,
    }
}
