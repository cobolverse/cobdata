//! One record: bytes to [`Value`] and back.

use crate::layout::*;
use crate::rules::{self, Rule};
use crate::value::{dec_to_string, join, rescale, to_hex, Rec, Ty, Value};
use crate::{err, Error, Result};

/// Where one field's bytes are, for `cobdata check` and the web page.
#[derive(Debug, Clone, PartialEq)]
pub struct Span {
    /// `lines[2].qty`, with the output's names.
    pub path: String,
    pub cobol: String,
    pub offset: usize,
    pub len: usize,
    /// Why the bytes are not a value, if they aren't.
    pub bad: Option<String>,
}

#[derive(Debug, Clone, PartialEq)]
pub struct Decoded {
    pub value: Value,
    /// Bytes the layout used.
    pub used: usize,
    /// Fields that became null because their bytes are not a value.
    pub bad: usize,
}

const UNSET: usize = usize::MAX;

struct Decoder<'a> {
    l: &'a Layout,
    b: &'a [u8],
    /// Where each field last was, by id.
    at: Vec<usize>,
    spans: Option<&'a mut Vec<Span>>,
    path: String,
    bad: usize,
    /// Only find out how long the record is.
    measure: bool,
}

impl Layout {
    pub fn decode(&self, bytes: &[u8]) -> Result<Decoded> {
        self.run(bytes, None, false)
    }

    /// [`Layout::decode`], noting where every field was.
    pub fn decode_traced(&self, bytes: &[u8], spans: &mut Vec<Span>) -> Result<Decoded> {
        self.run(bytes, Some(spans), false)
    }

    /// How long the record at the start of `bytes` is.
    pub fn measure(&self, bytes: &[u8]) -> Result<usize> {
        Ok(self.run(bytes, None, true)?.used)
    }

    fn run(&self, bytes: &[u8], spans: Option<&mut Vec<Span>>, measure: bool) -> Result<Decoded> {
        let mut d = Decoder { l: self, b: bytes, at: vec![UNSET; self.ids], spans, path: String::new(), bad: 0, measure };
        let mut used = 0;
        let value = d.one(&self.root, &mut used)?;
        Ok(Decoded { value, used, bad: d.bad })
    }

    pub fn encode(&self, value: &Value) -> Result<Vec<u8>> {
        let mut out = Vec::with_capacity(self.max_len());
        let mut e = Encoder { l: self, count: vec![None; self.ids], path: String::new() };
        e.one(&self.root, value, &mut out)?;
        Ok(out)
    }
}

impl Layout {
    /// Fill in what a value read from another format may leave out: the
    /// count of a table (it is however many entries there are), and with
    /// `--fill zeros` everything else.
    pub fn complete(&self, v: &mut Value) {
        self.complete_in(&self.root, v);
    }

    /// `v` is one occurrence of `f`; its counters are its own.
    fn complete_in(&self, f: &Field, v: &mut Value) {
        let mut counts = vec![];
        self.count_entries(f, v, &mut counts);
        self.set_counts(f, v, &counts);
    }

    fn count_entries(&self, f: &Field, v: &mut Value, counts: &mut Vec<(usize, i64)>) {
        self.each_child(f, v, false, &mut |c, v| match &c.occurs {
            None => self.count_entries(c, v, counts),
            Some(o) => {
                if *v == Value::Null && o.depending.is_some() {
                    *v = Value::List(vec![]);
                }
                if let Value::List(items) = v {
                    items.iter_mut().for_each(|item| self.complete_in(c, item));
                    counts.extend(o.depending.map(|id| (id, items.len() as i64)));
                }
            }
        });
    }

    fn set_counts(&self, f: &Field, v: &mut Value, counts: &[(usize, i64)]) {
        self.each_child(f, v, true, &mut |c, v| {
            if c.occurs.is_some() {
                return;
            }
            match (&c.kind, &*v, counts.iter().find(|n| n.0 == c.id)) {
                (Kind::Group(_), ..) => self.set_counts(c, v, counts),
                (_, Value::Null, Some((_, n))) => *v = Value::Int(*n),
                _ => {}
            }
        });
    }

    /// The fields under `f` that the output has, with their values. With
    /// `--fill zeros`, `last` fills what is still empty.
    fn each_child(&self, f: &Field, v: &mut Value, last: bool, go: &mut dyn FnMut(&Field, &mut Value)) {
        let Kind::Group(slots) = &f.kind else { return };
        let zeros = self.options.fill == Fill::Initialize;
        if *v == Value::Null && zeros {
            *v = Value::Rec(slots.iter().flat_map(Slot::shown).map(|_| Value::Null).collect());
        }
        let Value::Rec(vals) = v else { return };
        let mut vals = vals.iter_mut();
        for s in slots {
            let choice = s.shown().count() > 1;
            for c in s.shown() {
                let Some(v) = vals.next() else { return };
                if choice && *v == Value::Null {
                    continue;
                }
                go(c, v);
                if *v == Value::Null && zeros && last {
                    *v = match &c.occurs {
                        Some(o) => Value::List(vec![self.zero(c); o.max]),
                        None => self.zero(c),
                    };
                }
            }
        }
    }

    fn zero(&self, f: &Field) -> Value {
        match &f.kind {
            Kind::Group(_) => {
                let mut v = Value::Null;
                self.complete_in(f, &mut v);
                v
            }
            _ => zero(f),
        }
    }
}

impl Decoder<'_> {
    fn field(&mut self, f: &Field, at: &mut usize) -> Result<Value> {
        let Some(o) = &f.occurs else { return self.one(f, at) };
        let n = match o.depending {
            None => o.max,
            Some(id) => {
                let n = self.count(id)?;
                if n < o.min as i64 || n > o.max as i64 {
                    // IBM allows 0 even when the clause says OCCURS 1 TO n
                    if n != 0 {
                        return err!("{}: {} is {n}, but the table holds {} to {}", self.name(f), o.count.as_deref().unwrap_or(""), o.min, o.max);
                    }
                }
                n as usize
            }
        };
        let mut items = Vec::with_capacity(n);
        let len = self.path.len();
        for i in 0..n {
            self.path.truncate(len);
            self.path += &format!("[{}]", i + 1);
            items.push(self.one(f, at)?);
        }
        self.path.truncate(len);
        if !f.variable {
            *at += (o.max - n) * f.size;
        }
        Ok(Value::List(items))
    }

    fn count(&mut self, id: usize) -> Result<i64> {
        let f = self.l.root.find(id).ok_or_else(|| Error("lost a table's count".into()))?;
        let at = match self.at[id] {
            UNSET => f.offset,
            at => at,
        };
        let raw = self.b.get(at..at + f.size).ok_or_else(|| Error(format!("the record ends before {}", f.cobol)))?;
        match read(f, raw, &self.l.options) {
            Ok(Value::Int(n)) => Ok(n),
            Ok(_) => err!("{} is not a whole number", f.cobol),
            Err(why) => err!("{} holds a table's count, but {why}", f.cobol),
        }
    }

    fn name(&self, f: &Field) -> String {
        if self.path.is_empty() { f.cobol.clone() } else { format!("{} ({})", self.path, f.cobol) }
    }

    fn one(&mut self, f: &Field, at: &mut usize) -> Result<Value> {
        if f.occurs.is_none() {
            *at += f.pad;
        }
        self.at[f.id] = *at;
        let Kind::Group(slots) = &f.kind else {
            let (from, to) = (*at, *at + f.size - f.tail);
            *at += f.size;
            if self.measure || f.hidden {
                return Ok(Value::Null);
            }
            let read = match self.b.get(from..to) {
                Some(raw) => read(f, raw, &self.l.options),
                None => Err(format!("the record ends at byte {}, before the field does", self.b.len())),
            };
            if let Some(spans) = self.spans.as_deref_mut() {
                spans.push(Span {
                    path: self.path.clone(),
                    cobol: f.cobol.clone(),
                    offset: from,
                    len: to - from,
                    bad: read.as_ref().err().cloned(),
                });
            }
            return match read {
                Ok(v) => Ok(v),
                Err(_) if self.l.options.bad == Bad::Null => {
                    self.bad += 1;
                    Ok(Value::Null)
                }
                Err(why) => err!("{} at offset {from}, {}: {why}", self.name(f), f.shape),
            };
        };
        let len = self.path.len();
        let mut out = vec![];
        for s in slots {
            let start = *at;
            let chosen = if s.views.len() == 1 { 0 } else { self.choose(s, start)? };
            let mut end = start;
            for (i, v) in s.views.iter().enumerate() {
                let emit = v.shown && !v.hidden;
                if i == chosen {
                    self.path.truncate(len);
                    if emit {
                        self.path = join(&self.path, &v.name);
                    }
                    let value = if v.hidden && !v.variable {
                        end += v.pad + v.total();
                        Value::Null
                    } else {
                        if v.occurs.is_some() {
                            end += v.pad;
                        }
                        self.field(v, &mut end)?
                    };
                    if emit {
                        out.push(value);
                    }
                } else if emit {
                    out.push(Value::Null);
                }
            }
            self.path.truncate(len);
            // an 01 is as long as its own fields; anything else shares its area
            *at = if f.level == 0 || s.views.len() == 1 { end } else { start + s.size() };
        }
        *at += f.tail;
        Ok(Value::Rec(out))
    }

    fn choose(&self, s: &Slot, start: usize) -> Result<usize> {
        let mut rules: Vec<(usize, usize, &Rule)> =
            s.views.iter().enumerate().flat_map(|(i, v)| v.rules.iter().map(move |(o, r)| (*o, i, r))).collect();
        rules.sort_by_key(|r| r.0);
        if rules.is_empty() {
            return Ok(0);
        }
        for (_, i, rule) in &rules {
            let hit = match rule {
                Rule::Always => true,
                Rule::Other => false,
                Rule::Test { target, negate, values } => {
                    let v = &s.views[*i];
                    let base = start + s.views[0].pad;
                    let at = match self.at[target.id] {
                        at if at != UNSET && target.offset < v.offset => at,
                        _ => (base + target.offset).wrapping_sub(v.offset),
                    };
                    let raw = at.checked_add(target.size).and_then(|to| self.b.get(at..to));
                    let hit = raw.is_some_and(|raw| {
                        let value = read(target, raw, &self.l.options).unwrap_or(Value::Null);
                        rules::matches(target, raw, &value, values)
                    });
                    hit != *negate
                }
            };
            if hit {
                return Ok(*i);
            }
        }
        match rules.iter().find(|r| *r.2 == Rule::Other) {
            Some((_, i, _)) => Ok(*i),
            None => {
                let names: Vec<&str> = s.views.iter().filter(|v| v.shown).map(|v| v.cobol.as_str()).collect();
                err!("no --when rule matches, so it can't be told which of {} this is", names.join(", "))
            }
        }
    }
}

/// The value of one elementary field, or why its bytes are not one.
pub fn read(f: &Field, raw: &[u8], o: &Options) -> std::result::Result<Value, String> {
    let number = |n: i128| -> std::result::Result<Value, String> {
        if f.scale > 0 {
            return Ok(Value::Dec(n));
        }
        let n = rescale(n, f.scale, 0).ok_or("too many digits")?;
        Ok(match f_ty_is_dec(f) {
            true => Value::Dec(n),
            false => Value::Int(n as i64),
        })
    };
    match &f.kind {
        Kind::Text { right } => {
            let s = o.encoding.decode(raw);
            Ok(Value::Str(match (o.keep_spaces, right) {
                (true, _) => s,
                (false, false) => s.trim_end_matches(' ').to_string(),
                (false, true) => s.trim_start_matches(' ').to_string(),
            }))
        }
        Kind::National => {
            let units = raw.chunks_exact(2).map(|c| u16::from_be_bytes([c[0], c[1]]));
            let s: String = char::decode_utf16(units).collect::<std::result::Result<_, _>>().map_err(|_| format!("{} is not UTF-16", to_hex(raw)))?;
            Ok(Value::Str(if o.keep_spaces { s } else { s.trim_end_matches(' ').to_string() }))
        }
        Kind::Bytes => Ok(Value::Bytes(raw.to_vec())),
        Kind::Zoned { sign, .. } => number(zoned(raw, *sign, o)?),
        Kind::Packed { digits, signed, sign_nibble } => number(packed(raw, *digits, *signed, *sign_nibble)?),
        Kind::Binary { signed, little } => {
            let mut n: i128 = 0;
            let mut push = |b: &u8| n = n << 8 | *b as i128;
            if *little { raw.iter().rev().for_each(&mut push) } else { raw.iter().for_each(&mut push) }
            let bits = raw.len() * 8;
            if *signed && n >> (bits - 1) & 1 == 1 {
                n -= 1 << bits;
            }
            number(n)
        }
        Kind::Float32 | Kind::Float64 => {
            let v = match (o.float, raw.len()) {
                (Float::Ibm, _) => hfp_to_f64(raw),
                (Float::Ieee, 4) => {
                    let b: [u8; 4] = raw.try_into().map_err(|_| "length")?;
                    (if o.native_little { f32::from_le_bytes(b) } else { f32::from_be_bytes(b) }) as f64
                }
                _ => {
                    let b: [u8; 8] = raw.try_into().map_err(|_| "length")?;
                    if o.native_little { f64::from_le_bytes(b) } else { f64::from_be_bytes(b) }
                }
            };
            if !v.is_finite() {
                return Err(format!("{} is not a finite number", to_hex(raw)));
            }
            if f.kind == Kind::Float64 {
                return Ok(Value::F64(v));
            }
            if v as f32 as f64 != v {
                return Err(format!("{} is outside the range of a 32-bit float", to_hex(raw)));
            }
            Ok(Value::F32(v as f32))
        }
        Kind::Group(_) => Err("a group has no value of its own".into()),
    }
}

fn f_ty_is_dec(f: &Field) -> bool {
    match f.kind {
        Kind::Binary { signed, .. } => f.scale != 0 || (f.size == 8 && !signed),
        _ => f.precision > 18,
    }
}

fn zoned(raw: &[u8], sign: Sign, o: &Options) -> std::result::Result<i128, String> {
    let page = &o.encoding;
    let shown = || {
        let blank = raw.iter().all(|b| *b == page.space());
        if blank { "it is blank, not a number".to_string() } else { format!("{} is not a zoned decimal number", to_hex(raw)) }
    };
    let (digits, mut neg) = match sign {
        Sign::TrailingSeparate | Sign::LeadingSeparate => {
            let (d, s) = if sign == Sign::TrailingSeparate { (&raw[..raw.len() - 1], raw[raw.len() - 1]) } else { (&raw[1..], raw[0]) };
            if s != page.plus() && s != page.minus() {
                return Err(shown());
            }
            (d, s == page.minus())
        }
        _ => (raw, false),
    };
    let signed_at = match sign {
        Sign::Leading => Some(0),
        Sign::Trailing | Sign::None => Some(digits.len().wrapping_sub(1)),
        _ => None,
    };
    let mut n: i128 = 0;
    for (i, b) in digits.iter().enumerate() {
        let (mut digit, zone) = (b & 0x0f, b & 0xf0);
        if zone != page.zone() {
            if signed_at != Some(i) {
                return Err(shown());
            }
            neg = if page.ebcdic {
                match zone {
                    0xa0 | 0xc0 | 0xe0 => false,
                    0xb0 | 0xd0 => true,
                    _ => return Err(shown()),
                }
            } else {
                // GnuCOBOL and Micro Focus write p-y; a file translated from EBCDIC has { A-I } J-R
                let (d, n) = match b {
                    b'p'..=b'y' => (b - b'p', true),
                    b'{' => (0, false),
                    b'A'..=b'I' => (b - b'A' + 1, false),
                    b'}' => (0, true),
                    b'J'..=b'R' => (b - b'J' + 1, true),
                    _ => return Err(shown()),
                };
                digit = d;
                n
            };
            if neg && sign == Sign::None {
                return Err(format!("{} is negative, but the field has no S", to_hex(raw)));
            }
        }
        if digit > 9 {
            return Err(shown());
        }
        n = n * 10 + digit as i128;
    }
    Ok(if neg { -n } else { n })
}

fn packed(raw: &[u8], digits: u32, signed: bool, sign_nibble: bool) -> std::result::Result<i128, String> {
    let shown = || format!("{} is not a packed decimal number", to_hex(raw));
    let nibbles = raw.iter().flat_map(|b| [b >> 4, b & 0x0f]);
    let count = raw.len() * 2 - sign_nibble as usize;
    let mut n: i128 = 0;
    for d in nibbles.take(count) {
        if d > 9 {
            return Err(shown());
        }
        n = n.checked_mul(10).and_then(|n| n.checked_add(d as i128)).ok_or_else(shown)?;
    }
    // an even number of digits leaves a nibble over, which should be 0
    if n >= 10i128.pow(digits.min(38)) {
        return Err(format!("{} has more than {digits} digits", to_hex(raw)));
    }
    if sign_nibble {
        match raw.last().map_or(0, |b| b & 0x0f) {
            0x0b | 0x0d if !signed && n != 0 => return Err(format!("{} is negative, but the field has no S", to_hex(raw))),
            0x0b | 0x0d => n = -n,
            0x0a..=0x0f => {}
            _ => return Err(shown()),
        }
    }
    Ok(n)
}

/// IBM hexadecimal floating point: sign, power of 16 (excess 64), fraction.
pub fn hfp_to_f64(raw: &[u8]) -> f64 {
    let exp = (raw[0] & 0x7f) as i32 - 64;
    let frac = raw[1..].iter().fold(0u64, |n, b| n << 8 | *b as u64);
    let bits = (raw.len() as i32 - 1) * 8;
    let v = frac as f64 * 2f64.powi(4 * exp - bits);
    if raw[0] & 0x80 != 0 { -v } else { v }
}

pub fn f64_to_hfp(v: f64, len: usize) -> Option<Vec<u8>> {
    let mut out = vec![0u8; len];
    if v == 0.0 {
        return Some(out);
    }
    if !v.is_finite() {
        return None;
    }
    let bits = (len as i32 - 1) * 8;
    // v = mantissa * 2^exp, mantissa a whole number of up to 53 bits
    let raw = v.abs().to_bits();
    let (mantissa, exp) = match (raw >> 52) as i32 {
        0 => (raw, -1074),
        e => (raw & ((1 << 52) - 1) | 1 << 52, e - 1075),
    };
    let top = 64 - mantissa.leading_zeros() as i32 + exp;
    let mut e16 = top.div_euclid(4) + (top.rem_euclid(4) != 0) as i32;
    let shift = exp + bits - 4 * e16;
    let mut frac = if shift >= 0 {
        mantissa << shift
    } else if shift > -64 {
        let half = 1u64 << (-shift - 1);
        (mantissa + half) >> -shift
    } else {
        0
    };
    if frac >> bits != 0 {
        frac >>= 4;
        e16 += 1;
    }
    let e = e16 + 64;
    if !(0..=127).contains(&e) {
        return None;
    }
    out[0] = e as u8 | if v < 0.0 { 0x80 } else { 0 };
    out[1..].copy_from_slice(&frac.to_be_bytes()[8 - (len - 1)..]);
    Some(out)
}

struct Encoder<'a> {
    l: &'a Layout,
    /// What was written for each counter.
    count: Vec<Option<i64>>,
    path: String,
}

impl Encoder<'_> {
    fn name(&self) -> &str {
        if self.path.is_empty() { &self.l.root.cobol } else { &self.path }
    }

    fn field(&mut self, f: &Field, v: &Value, out: &mut Vec<u8>) -> Result<()> {
        let Some(o) = &f.occurs else { return self.one(f, v, out) };
        let empty = vec![];
        let items = match v {
            Value::List(items) => items,
            Value::Null => &empty,
            _ => return err!("{}: expected a list", self.name()),
        };
        let have = items.len();
        if have > o.max {
            return err!("{}: {have} entries, but the table holds {}", self.name(), o.max);
        }
        if let Some(id) = o.depending {
            match self.count[id] {
                Some(n) if n != have as i64 => {
                    return err!("{}: {} is {n}, but there are {have} entries", self.name(), o.count.as_deref().unwrap_or(""));
                }
                Some(_) => {}
                None => return err!("{}: {}, which counts its entries, has no value", self.name(), o.count.as_deref().unwrap_or("")),
            }
        } else if have < o.max && self.l.options.fill == Fill::Error {
            return err!("{}: {have} entries, but OCCURS {} needs all of them (or --fill)", self.name(), o.max);
        }
        let len = self.path.len();
        for (i, item) in items.iter().enumerate() {
            self.path += &format!("[{}]", i + 1);
            self.one(f, item, out)?;
            self.path.truncate(len);
        }
        if !f.variable {
            for _ in have..o.max {
                self.blank(f, out);
            }
        }
        Ok(())
    }

    /// An entry nobody gave a value for.
    fn blank(&mut self, f: &Field, out: &mut Vec<u8>) {
        let start = out.len();
        let fill = match self.l.options.fill {
            Fill::Error => Fill::Initialize,
            f => f,
        };
        match &f.kind {
            Kind::Group(slots) => {
                for s in slots {
                    let v = &s.views[0];
                    let from = out.len();
                    out.resize(from + v.pad, 0);
                    let n = match &v.occurs {
                        Some(o) if v.variable => o.min,
                        Some(o) => o.max,
                        None => 1,
                    };
                    for _ in 0..n {
                        self.blank(v, out);
                    }
                    if s.views.len() > 1 {
                        out.resize(from + s.size(), self.l.options.encoding.space());
                    }
                }
                out.resize(out.len() + f.tail, 0);
            }
            _ => out.extend(filler(f, fill, &self.l.options)),
        }
        debug_assert!(f.variable || out.len() - start == f.size);
    }

    fn one(&mut self, f: &Field, v: &Value, out: &mut Vec<u8>) -> Result<()> {
        if f.occurs.is_none() {
            out.resize(out.len() + f.pad, 0);
        }
        let o = &self.l.options;
        let Kind::Group(slots) = &f.kind else {
            self.count[f.id] = match v {
                Value::Int(n) => Some(*n),
                _ => None,
            };
            if *v == Value::Null {
                if o.fill == Fill::Error {
                    return err!("{} ({}) has no value; --fill says what to write", self.name(), f.cobol);
                }
                self.blank(f, out);
                return Ok(());
            }
            let raw = write(f, v, o).map_err(|why| Error(format!("{} ({} {}): {why}", self.name(), f.cobol, f.shape)))?;
            out.extend(raw);
            out.resize(out.len() + f.tail, 0);
            return Ok(());
        };
        let empty = vec![];
        let vals = match v {
            Value::Rec(vals) => vals,
            Value::Null if o.fill != Fill::Error => &empty,
            Value::Null => return err!("{} ({}) has no value; --fill says what to write", self.name(), f.cobol),
            _ => return err!("{}: expected a record", self.name()),
        };
        let mut vals = vals.iter();
        let len = self.path.len();
        for s in slots {
            let start = out.len();
            let shown: Vec<(&Field, &Value)> = s.shown().map(|v| (v, vals.next().unwrap_or(&Value::Null))).collect();
            let given: Vec<&(&Field, &Value)> = shown.iter().filter(|(_, v)| **v != Value::Null).collect();
            match (given.as_slice(), shown.as_slice()) {
                ([(v, val)], _) | ([], [(v, val)]) => {
                    self.path = join(&self.path, &v.name);
                    if v.occurs.is_some() {
                        out.resize(out.len() + v.pad, 0);
                    }
                    self.field(v, val, out)?;
                    self.path.truncate(len);
                }
                // a FILLER, or views the output doesn't show
                ([], []) => {
                    let v = &s.views[0];
                    out.resize(out.len() + v.pad, 0);
                    for _ in 0..v.occurs.as_ref().map_or(1, |o| if v.variable { o.min } else { o.max }) {
                        self.blank(v, out);
                    }
                }
                ([], many) => {
                    if o.fill == Fill::Error {
                        let names: Vec<&str> = many.iter().map(|(v, _)| v.name.as_str()).collect();
                        return err!("{}: needs one of {}", self.name(), names.join(", "));
                    }
                    self.blank(&s.views[0], out);
                }
                (many, _) => {
                    let names: Vec<&str> = many.iter().map(|(v, _)| v.name.as_str()).collect();
                    return err!("{}: {} share the same bytes; give only one of them", self.name(), names.join(" and "));
                }
            }
            if s.views.len() > 1 && f.level != 0 {
                out.resize(start + s.size(), o.encoding.space());
            }
        }
        out.resize(out.len() + f.tail, 0);
        Ok(())
    }
}

/// Zero, or empty text.
fn zero(f: &Field) -> Value {
    match f.kind {
        Kind::Text { .. } | Kind::National => Value::Str(String::new()),
        Kind::Bytes => Value::Bytes(vec![0; f.size - f.tail]),
        Kind::Float32 => Value::F32(0.0),
        Kind::Float64 => Value::F64(0.0),
        _ if f.scale > 0 || f_ty_is_dec(f) => Value::Dec(0),
        _ => Value::Int(0),
    }
}

/// Bytes for a field with no value.
fn filler(f: &Field, fill: Fill, o: &Options) -> Vec<u8> {
    let mut raw = match fill {
        Fill::LowValues => vec![0; f.size - f.tail],
        Fill::Spaces => vec![o.encoding.space(); f.size - f.tail],
        _ => write(f, &zero(f), o).unwrap_or_else(|_| vec![0; f.size - f.tail]),
    };
    raw.resize(f.size, 0);
    raw
}

/// The bytes of one elementary field, or why the value doesn't fit it.
pub fn write(f: &Field, v: &Value, o: &Options) -> std::result::Result<Vec<u8>, String> {
    let size = f.size - f.tail;
    let whole = || -> std::result::Result<i128, String> {
        let n = match v {
            Value::Int(n) => rescale(*n as i128, 0, f.scale),
            Value::Dec(n) => rescale(*n, f.scale.max(0), f.scale),
            _ => return Err("expected a number".into()),
        };
        n.ok_or_else(|| format!("{} can't be held exactly", shown(v, f)))
    };
    let digits_of = |digits: u32, signed: bool| -> std::result::Result<(i128, Vec<u8>), String> {
        let n = whole()?;
        if n < 0 && !signed {
            return Err(format!("{} is negative, but the field has no S", shown(v, f)));
        }
        let text = format!("{:0>w$}", n.unsigned_abs(), w = digits as usize);
        if text.len() > digits as usize {
            return Err(format!("{} has more digits than the field", shown(v, f)));
        }
        Ok((n, text.bytes().map(|b| b - b'0').collect()))
    };
    match &f.kind {
        Kind::Text { right } => {
            let Value::Str(s) = v else { return Err("expected text".into()) };
            let mut raw = Vec::with_capacity(size);
            for c in s.chars() {
                raw.push(o.encoding.encode_char(c).ok_or_else(|| format!("{c:?} is not in {}", o.encoding.name))?);
            }
            if raw.len() > size {
                return Err(format!("{s:?} is {} characters, the field {size}", raw.len()));
            }
            let mut pad = vec![o.encoding.space(); size - raw.len()];
            if *right {
                pad.extend(raw);
                return Ok(pad);
            }
            raw.extend(pad);
            Ok(raw)
        }
        Kind::National => {
            let Value::Str(s) = v else { return Err("expected text".into()) };
            let mut units: Vec<u16> = s.encode_utf16().collect();
            if units.len() * 2 > size {
                return Err(format!("{s:?} is {} characters, the field {}", units.len(), size / 2));
            }
            units.resize(size / 2, 0x20);
            Ok(units.iter().flat_map(|u| u.to_be_bytes()).collect())
        }
        Kind::Bytes => match v {
            Value::Bytes(b) if b.len() == size => Ok(b.clone()),
            Value::Bytes(b) => Err(format!("{} bytes, the field {size}", b.len())),
            _ => Err("expected bytes".into()),
        },
        Kind::Zoned { digits, sign } => {
            let page = &o.encoding;
            let (n, ds) = digits_of(*digits, *sign != Sign::None)?;
            let mut raw: Vec<u8> = ds.iter().map(|d| page.zone() | d).collect();
            let over = |b: u8| match (page.ebcdic, n < 0) {
                (true, true) => b & 0x0f | 0xd0,
                (true, false) => b & 0x0f | 0xc0,
                (false, true) => b & 0x0f | 0x70,
                (false, false) => b,
            };
            let mark = if n < 0 { page.minus() } else { page.plus() };
            match sign {
                Sign::None => {}
                Sign::Leading => raw[0] = over(raw[0]),
                Sign::Trailing => {
                    let last = raw.len() - 1;
                    raw[last] = over(raw[last]);
                }
                Sign::TrailingSeparate => raw.push(mark),
                Sign::LeadingSeparate => raw.insert(0, mark),
            }
            Ok(raw)
        }
        Kind::Packed { digits, signed, sign_nibble } => {
            let (n, mut ds) = digits_of(*digits, *signed)?;
            if *sign_nibble {
                ds.push(match (signed, n < 0) {
                    (true, true) => 0x0d,
                    (true, false) => 0x0c,
                    _ => 0x0f,
                });
            }
            if ds.len() % 2 == 1 {
                ds.insert(0, 0);
            }
            Ok(ds.chunks(2).map(|c| c[0] << 4 | c[1]).collect())
        }
        Kind::Binary { signed, little } => {
            let n = whole()?;
            let bits = size as u32 * 8;
            let (lo, hi) = if *signed { (-(1i128 << (bits - 1)), (1i128 << (bits - 1)) - 1) } else { (0, (1i128 << bits) - 1) };
            if n < lo || n > hi {
                return Err(format!("{} doesn't fit {size} bytes", shown(v, f)));
            }
            let mut raw = n.to_be_bytes()[16 - size..].to_vec();
            if *little {
                raw.reverse();
            }
            Ok(raw)
        }
        Kind::Float32 | Kind::Float64 => {
            let n = match v {
                Value::F32(n) => *n as f64,
                Value::F64(n) => *n,
                _ => return Err("expected a number".into()),
            };
            let little = o.native_little;
            match o.float {
                Float::Ibm => f64_to_hfp(n, size).ok_or_else(|| format!("{n} is outside the range of IBM floating point")),
                Float::Ieee if size == 4 => Ok(if little { (n as f32).to_le_bytes() } else { (n as f32).to_be_bytes() }.to_vec()),
                Float::Ieee => Ok(if little { n.to_le_bytes() } else { n.to_be_bytes() }.to_vec()),
            }
        }
        Kind::Group(_) => Err("a group has no value of its own".into()),
    }
}

fn shown(v: &Value, f: &Field) -> String {
    match v {
        Value::Dec(n) => dec_to_string(*n, f.scale.max(0) as u32),
        Value::Int(n) => n.to_string(),
        v => format!("{v:?}"),
    }
}

/// `path` and value of every elementary field, for messages.
pub fn flatten<'v>(rec: &Rec, v: &'v Value, path: &str, out: &mut Vec<(String, &'v Value)>) {
    fn item<'v>(ty: &Ty, v: &'v Value, path: String, out: &mut Vec<(String, &'v Value)>) {
        match (ty, v) {
            (Ty::Rec(r), Value::Rec(_)) => flatten(r, v, &path, out),
            (Ty::List { item: t, .. }, Value::List(vs)) => {
                for (i, v) in vs.iter().enumerate() {
                    item(t, v, format!("{path}[{}]", i + 1), out);
                }
            }
            _ => out.push((path, v)),
        }
    }
    if let Value::Rec(vals) = v {
        for (c, v) in rec.cols.iter().zip(vals) {
            item(&c.ty, v, join(path, &c.name), out);
        }
    }
}
