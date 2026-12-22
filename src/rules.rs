//! Which view of redefined bytes a record uses.
//!
//! COBOL doesn't say: the program looks at a field and picks. A rule says it
//! for us, in COBOL's own words:
//!
//! ```text
//! CARD-DETAIL: PAY-BY-CARD              an 88-level condition name
//! CARD-DETAIL: NOT PAY-BY-CASH
//! TRAILER-REC: REC-TYPE = 'T', 'U'      a field and its values
//! CASH-DETAIL: OTHER                    when nothing else matches
//! CASH-DETAIL                           always
//! ```

use crate::layout::{Field, Kind, Options};
use crate::value::{parse_dec, rescale, Value};
use crate::{err, Error, Result};
use cobfront::ast::{self, DataItem, Figurative, LitKind};

#[derive(Debug, Clone, PartialEq)]
pub enum Lit {
    Text(String),
    Num(i128, i32),
    Zero,
    Space,
    High,
    Low,
}

type Range = (Lit, Option<Lit>);

/// An 88-level.
#[derive(Debug, Clone, PartialEq)]
pub struct Condition {
    pub name: String,
    pub values: Vec<Range>,
}

#[derive(Debug, Clone, PartialEq)]
pub enum Rule {
    Always,
    Other,
    Test { target: Box<Field>, negate: bool, values: Vec<Range> },
}

impl Condition {
    pub fn from_ast(item: &DataItem) -> Result<Condition> {
        let name = item.name.clone().unwrap_or_default().to_uppercase();
        let values = item
            .condition_values
            .iter()
            .map(|v| Ok((lit(&v.from)?, v.thru.as_ref().map(lit).transpose()?)))
            .collect::<Result<_>>()?;
        Ok(Condition { name, values })
    }
}

fn lit(v: &ast::Value) -> Result<Lit> {
    Ok(match v {
        ast::Value::Literal { lit } | ast::Value::AllLiteral { lit } => match lit.kind {
            LitKind::Numeric | LitKind::Float => number(&lit.value)?,
            // the characters the bytes stand for depend on the code page; keep them as Latin-1
            _ => Lit::Text(lit.value.clone()),
        },
        ast::Value::Figurative { fig, .. } => match fig {
            Figurative::Zero => Lit::Zero,
            Figurative::Space => Lit::Space,
            Figurative::HighValue => Lit::High,
            Figurative::LowValue | Figurative::Null => Lit::Low,
            Figurative::Quote => Lit::Text("\"".into()),
        },
    })
}

fn number(text: &str) -> Result<Lit> {
    let scale = text.split_once('.').map_or(0, |(_, f)| f.len() as i32);
    Ok(Lit::Num(parse_dec(text, scale)?, scale))
}

/// Does `value`, read from `field`, fall in one of the ranges?
pub fn matches(field: &Field, raw: &[u8], value: &Value, values: &[Range]) -> bool {
    use std::cmp::Ordering;
    let scale = field.scale.max(0);
    let cmp = |l: &Lit| -> Option<Ordering> {
        match (l, value) {
            (Lit::High, _) => raw.iter().all(|b| *b == 0xff).then_some(Ordering::Equal),
            (Lit::Low, _) => raw.iter().all(|b| *b == 0).then_some(Ordering::Equal),
            (Lit::Text(t), Value::Str(s)) => Some(s.trim_end_matches(' ').cmp(t.trim_end_matches(' '))),
            (Lit::Space, Value::Str(s)) => Some(s.trim_end_matches(' ').cmp("")),
            (Lit::Zero, Value::Str(s)) => (!s.is_empty() && s.bytes().all(|b| b == b'0')).then_some(Ordering::Equal),
            // PIC X compared with a number: its digits
            (Lit::Num(n, 0), Value::Str(s)) => s.trim().parse::<i128>().ok().map(|v| v.cmp(n)),
            (Lit::Zero, Value::Int(v)) => Some(v.cmp(&0)),
            (Lit::Zero, Value::Dec(v)) => Some(v.cmp(&0)),
            (Lit::Num(n, s), Value::Int(_) | Value::Dec(_)) => {
                let v = match value {
                    Value::Int(i) => *i as i128,
                    Value::Dec(d) => *d,
                    _ => return None,
                };
                let to = scale.max(*s);
                Some(rescale(v, scale, to)?.cmp(&rescale(*n, *s, to)?))
            }
            // a number compared with text: MOVE it to text first, as COBOL does
            (Lit::Text(t), Value::Int(i)) => t.trim().parse::<i64>().ok().map(|t| i.cmp(&t)),
            _ => None,
        }
    };
    values.iter().any(|(from, thru)| match thru {
        None => cmp(from) == Some(Ordering::Equal),
        Some(to) => cmp(from).is_some_and(|o| o.is_ge()) && cmp(to).is_some_and(|o| o.is_le()),
    })
}

/// Every named field and condition of a record, for looking names up.
pub struct Index {
    entries: Vec<Entry>,
}

pub struct Entry {
    pub id: usize,
    /// Its own name, then its groups', innermost first.
    path: Vec<String>,
    /// It can hold an OCCURS DEPENDING ON count.
    pub countable: bool,
    field: Field,
}

impl Index {
    pub fn new(root: &Field) -> Index {
        fn go(f: &Field, above: &[String], out: &mut Vec<Entry>) {
            let mut path = vec![f.cobol.clone()];
            path.extend_from_slice(above);
            let group = matches!(f.kind, Kind::Group(_));
            let countable = f.scale == 0
                && matches!(f.kind, Kind::Zoned { .. } | Kind::Packed { .. } | Kind::Binary { .. });
            let mut field = f.clone();
            if group {
                field.kind = Kind::Text { right: false };
            }
            out.push(Entry { id: f.id, path: path.clone(), countable, field });
            if let Kind::Group(slots) = &f.kind {
                for v in slots.iter().flat_map(|s| &s.views) {
                    go(v, &path, out);
                }
            }
        }
        let mut entries = vec![];
        go(root, &[], &mut entries);
        Index { entries }
    }

    /// Fields called `NAME` or `NAME OF GROUP`.
    pub fn fields(&self, name: &str) -> Vec<&Entry> {
        let words: Vec<String> = name.split_whitespace().map(str::to_uppercase).filter(|w| w != "OF" && w != "IN").collect();
        self.entries.iter().filter(|e| qualified(&e.path, &words)).collect()
    }

    /// A field after the view can only be found if nothing between them varies in size.
    fn reachable(&self, view: &Field, target: &Field) -> Result<()> {
        let between = |e: &&Entry| {
            e.field.variable && e.field.occurs.is_some() && e.field.offset >= view.offset && e.field.offset < target.offset
        };
        match self.entries.iter().find(between) {
            Some(e) => err!("{} is after {}, a table that varies in size", target.cobol, e.field.cobol),
            None => Ok(()),
        }
    }

    fn conditions(&self, name: &str) -> Vec<(&Entry, &Condition)> {
        let words: Vec<String> = name.split_whitespace().map(str::to_uppercase).filter(|w| w != "OF" && w != "IN").collect();
        let mut out = vec![];
        for e in &self.entries {
            for c in &e.field.conditions {
                let mut path = vec![c.name.clone()];
                path.extend_from_slice(&e.path);
                if qualified(&path, &words) {
                    out.push((e, c));
                }
            }
        }
        out
    }
}

fn qualified(path: &[String], words: &[String]) -> bool {
    let mut rest = path.iter();
    match (rest.next(), words.split_first()) {
        (Some(name), Some((first, quals))) => name == first && quals.iter().all(|q| rest.any(|p| p == q)),
        _ => false,
    }
}

/// Put the `--when` rules on the views they are about, and decide which
/// views the output shows.
pub fn attach(root: &mut Field, options: &Options, notes: &mut Vec<String>) -> Result<()> {
    let index = Index::new(root);
    for (order, text) in options.when.iter().enumerate() {
        let (view, cond) = match text.split_once(':') {
            Some((v, c)) => (v.trim(), c.trim()),
            None => (text.trim(), ""),
        };
        let words: Vec<String> = view.split_whitespace().map(str::to_uppercase).filter(|w| w != "OF" && w != "IN").collect();
        let mut hits = 0;
        let mut found: Result<()> = Ok(());
        each_view(root, &mut vec![], &mut |v, path| {
            let mut full = vec![v.cobol.clone()];
            full.extend(path.iter().rev().cloned());
            if !qualified(&full, &words) {
                return;
            }
            hits += 1;
            match parse(cond, v, &index) {
                Ok(r) => v.rules.push((order, r)),
                Err(e) => found = Err(Error(format!("--when {text:?}: {e}"))),
            }
        });
        found?;
        match hits {
            1 => {}
            0 => return err!("--when {text:?}: {view} isn't a REDEFINES, a field that is redefined, or one of several 01 records"),
            n => return err!("--when {text:?}: {n} views are called {view}; write {view} OF its group"),
        }
    }
    show(root, notes)
}

fn each_view(f: &mut Field, path: &mut Vec<String>, go: &mut dyn FnMut(&mut Field, &[String])) {
    let name = f.cobol.clone();
    if let Kind::Group(slots) = &mut f.kind {
        path.push(name);
        for s in slots {
            let choice = s.views.len() > 1;
            for v in &mut s.views {
                if choice {
                    go(v, path);
                }
                each_view(v, path, go);
            }
        }
        path.pop();
    }
}

fn show(f: &mut Field, notes: &mut Vec<String>) -> Result<()> {
    let top = f.level == 0;
    let Kind::Group(slots) = &mut f.kind else { return Ok(()) };
    for s in slots {
        if s.views.len() > 1 {
            let always = s.views.iter().position(|v| v.rules.iter().any(|(_, r)| *r == Rule::Always));
            let ruled = s.views.iter().any(|v| !v.rules.is_empty());
            // without a rule of its own, the original is what's left when no rule matches
            if ruled && always.is_none() && !top && s.views[0].rules.is_empty()
                && !s.views.iter().any(|v| v.rules.iter().any(|(_, r)| *r == Rule::Other))
            {
                s.views[0].rules.push((usize::MAX, Rule::Other));
            }
            let mut left = vec![];
            for (i, v) in s.views.iter_mut().enumerate() {
                v.shown = match always {
                    Some(a) => i == a,
                    None if ruled => !v.rules.is_empty(),
                    None => i == 0,
                };
                if !v.shown && !v.hidden {
                    left.push(v.cobol.clone());
                } else if ruled {
                    // a view someone asked for is output even if it's a FILLER
                    v.hidden = false;
                }
            }
            if !left.is_empty() && always.is_none() {
                let shown: Vec<&str> = s.views.iter().filter(|v| v.shown).map(|v| v.cobol.as_str()).collect();
                notes.push(format!(
                    "{} left out: {} of the same bytes as {}. Choose with --when '{}: CONDITION'",
                    left.join(", "),
                    if left.len() == 1 { "a view" } else { "views" },
                    shown.join(", "),
                    left[0]
                ));
            }
        }
        for v in &mut s.views {
            show(v, notes)?;
        }
    }
    Ok(())
}

fn parse(text: &str, view: &Field, index: &Index) -> Result<Rule> {
    let toks = tokens(text)?;
    let mut t: &[Tok] = &toks;
    if t.is_empty() {
        return Ok(Rule::Always);
    }
    if matches!(t, [Tok::Word(w)] if w == "OTHER") {
        return Ok(Rule::Other);
    }
    let mut negate = false;
    if matches!(&t[0], Tok::Word(w) if w == "NOT") {
        negate = true;
        t = &t[1..];
    }
    let n = t.iter().position(|k| !matches!(k, Tok::Word(_))).unwrap_or(t.len());
    let name: Vec<&str> = t[..n].iter().map(|k| if let Tok::Word(w) = k { w.as_str() } else { "" }).collect();
    let name = name.join(" ");
    t = &t[n..];
    // a name inside the view wins over the same name elsewhere
    let inside = |id: usize| view.find(id).is_some();
    if t.is_empty() {
        let mut hits = index.conditions(&name);
        if hits.len() > 1 && hits.iter().any(|(e, _)| inside(e.id)) {
            hits.retain(|(e, _)| inside(e.id));
        }
        return match hits.as_slice() {
            [(e, c)] => {
                index.reachable(view, &e.field)?;
                Ok(Rule::Test { target: Box::new(e.field.clone()), negate, values: c.values.clone() })
            }
            [] => err!("no 88-level called {name}"),
            _ => err!("{} 88-levels are called {name}; write {name} OF its field", hits.len()),
        };
    }
    match &t[0] {
        Tok::Eq => {}
        Tok::Ne => negate = !negate,
        _ => return err!("expected = or <> after {name}"),
    }
    let mut hits = index.fields(&name);
    if hits.len() > 1 && hits.iter().any(|e| inside(e.id)) {
        hits.retain(|e| inside(e.id));
    }
    let target = match hits.as_slice() {
        [e] => Box::new(e.field.clone()),
        [] => return err!("no field called {name}"),
        _ => return err!("{} fields are called {name}; write {name} OF its group", hits.len()),
    };
    index.reachable(view, &target)?;
    let mut values: Vec<Range> = vec![];
    t = &t[1..];
    loop {
        let (from, rest) = value(t)?;
        t = rest;
        let mut thru = None;
        if matches!(t.first(), Some(Tok::Word(w)) if w == "THRU" || w == "THROUGH") {
            let (to, rest) = value(&t[1..])?;
            (thru, t) = (Some(to), rest);
        }
        values.push((from, thru));
        match t.first() {
            None => break,
            Some(Tok::Comma) => t = &t[1..],
            Some(Tok::Word(w)) if w == "OR" => t = &t[1..],
            _ => return err!("expected a comma between values"),
        }
    }
    Ok(Rule::Test { target, negate, values })
}

fn value(t: &[Tok]) -> Result<(Lit, &[Tok])> {
    let v = match t.first() {
        Some(Tok::Text(s)) => Lit::Text(s.clone()),
        Some(Tok::Word(w)) => match w.as_str() {
            "ZERO" | "ZEROS" | "ZEROES" => Lit::Zero,
            "SPACE" | "SPACES" => Lit::Space,
            "HIGH-VALUE" | "HIGH-VALUES" => Lit::High,
            "LOW-VALUE" | "LOW-VALUES" => Lit::Low,
            w => number(w).map_err(|_| Error(format!("{w} is not a value; put text in quotes")))?,
        },
        _ => return err!("expected a value"),
    };
    Ok((v, &t[1..]))
}

#[derive(Debug, PartialEq)]
enum Tok {
    Word(String),
    Text(String),
    Eq,
    Ne,
    Comma,
}

fn tokens(text: &str) -> Result<Vec<Tok>> {
    let mut out = vec![];
    let mut it = text.chars().peekable();
    while let Some(c) = it.next() {
        match c {
            c if c.is_whitespace() => {}
            ',' => out.push(Tok::Comma),
            '=' => out.push(Tok::Eq),
            '<' if it.peek() == Some(&'>') => {
                it.next();
                out.push(Tok::Ne);
            }
            '\'' | '"' => {
                let mut s = String::new();
                loop {
                    match it.next() {
                        Some(q) if q == c && it.peek() == Some(&c) => {
                            it.next();
                            s.push(c);
                        }
                        Some(q) if q == c => break,
                        Some(x) => s.push(x),
                        None => return err!("a quote is not closed"),
                    }
                }
                out.push(Tok::Text(s));
            }
            c if c.is_alphanumeric() || matches!(c, '-' | '+' | '.' | '_' | ':') => {
                let mut w = c.to_string();
                while let Some(x) = it.peek().filter(|x| x.is_alphanumeric() || matches!(x, '-' | '.' | '_' | ':')) {
                    w.push(*x);
                    it.next();
                }
                out.push(Tok::Word(w.to_uppercase()));
            }
            c => return err!("unexpected {c:?}"),
        }
    }
    Ok(out)
}
