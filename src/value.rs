//! What a record looks like once it has left COBOL: its type, and its value.

use crate::{err, Result};

#[derive(Debug, Clone, PartialEq)]
pub struct Col {
    pub name: String,
    /// The COBOL name and shape, for schema documentation.
    pub doc: String,
    pub nullable: bool,
    pub ty: Ty,
}

#[derive(Debug, Clone, PartialEq)]
pub enum Ty {
    Str,
    Bytes,
    I32,
    I64,
    /// Exact decimal: total digits, digits after the point.
    Dec { precision: u32, scale: u32 },
    F32,
    F64,
    Rec(Rec),
    List { item: Box<Ty>, nullable: bool, min: usize, max: usize },
}

#[derive(Debug, Clone, PartialEq)]
pub struct Rec {
    pub name: String,
    pub cols: Vec<Col>,
}

/// One value of a [`Ty`]. A record's values are in column order.
#[derive(Debug, Clone, PartialEq)]
pub enum Value {
    Null,
    Str(String),
    Bytes(Vec<u8>),
    Int(i64),
    /// The digits without the point; the scale is in the type.
    Dec(i128),
    F32(f32),
    F64(f64),
    Rec(Vec<Value>),
    List(Vec<Value>),
}

/// A value read from another format, by name, before it is matched to a type.
#[derive(Debug, Clone, PartialEq)]
pub enum Node {
    Null,
    Bool(bool),
    Str(String),
    /// A number as written: `-12.50`, `1e3`.
    Num(String),
    Bytes(Vec<u8>),
    Int(i64),
    Dec { unscaled: i128, scale: i32 },
    F32(f32),
    F64(f64),
    Map(Vec<(String, Node)>),
    List(Vec<Node>),
}

/// Digits of `unscaled` with the point put in: (-5, 2) is `-0.05`.
pub fn dec_to_string(unscaled: i128, scale: u32) -> String {
    let neg = if unscaled < 0 { "-" } else { "" };
    let digits = unscaled.unsigned_abs().to_string();
    let scale = scale as usize;
    if scale == 0 {
        return format!("{neg}{digits}");
    }
    let digits = format!("{digits:0>w$}", w = scale + 1);
    let (int, frac) = digits.split_at(digits.len() - scale);
    format!("{neg}{int}.{frac}")
}

/// Exactly `text` as a whole number of 10^-scale, or why not.
pub fn parse_dec(text: &str, scale: i32) -> Result<i128> {
    let bad = || crate::Error(format!("{text:?} is not a number"));
    let t = text.trim();
    let (mantissa, exp) = match t.find(['e', 'E']) {
        Some(i) => (&t[..i], t[i + 1..].parse::<i32>().map_err(|_| bad())?),
        None => (t, 0),
    };
    let (neg, body) = match mantissa.as_bytes().first() {
        Some(b'-') => (true, &mantissa[1..]),
        Some(b'+') => (false, &mantissa[1..]),
        _ => (false, mantissa),
    };
    let (int, frac) = body.split_once('.').unwrap_or((body, ""));
    if int.len() + frac.len() == 0 || !int.bytes().chain(frac.bytes()).all(|b| b.is_ascii_digit()) {
        return Err(bad());
    }
    let mut n: i128 = 0;
    for b in int.bytes().chain(frac.bytes()) {
        n = n
            .checked_mul(10)
            .and_then(|n| n.checked_add((b - b'0') as i128))
            .ok_or_else(|| crate::Error(format!("{text} has too many digits")))?;
    }
    let n = rescale(n, (frac.len() as i32).saturating_sub(exp), scale)
        .ok_or_else(|| crate::Error(format!("{text} does not fit {scale} decimal places exactly")))?;
    Ok(if neg { -n } else { n })
}

/// Move the decimal point from `from` to `to` places, if no digit is lost.
pub fn rescale(n: i128, from: i32, to: i32) -> Option<i128> {
    if n == 0 {
        return Some(0);
    }
    let up = to.checked_sub(from)?;
    let pow = 10i128.checked_pow(up.unsigned_abs())?;
    if up >= 0 {
        n.checked_mul(pow)
    } else if n % pow == 0 {
        Some(n / pow)
    } else {
        None
    }
}

pub fn to_hex(bytes: &[u8]) -> String {
    bytes.iter().map(|b| format!("{b:02x}")).collect()
}

pub fn from_hex(text: &str) -> Result<Vec<u8>> {
    let bad = || crate::Error(format!("{text:?} is not hexadecimal bytes"));
    if !text.len().is_multiple_of(2) || !text.is_ascii() {
        return Err(bad());
    }
    (0..text.len()).step_by(2).map(|i| u8::from_str_radix(&text[i..i + 2], 16).map_err(|_| bad())).collect()
}

/// Match a value read by name to a type. Fields the type doesn't have are
/// added to `unknown`; fields that are missing become [`Value::Null`].
pub fn bind(ty: &Ty, node: Node, path: &str, unknown: &mut Vec<String>) -> Result<Value> {
    let at = |e: crate::Error| crate::Error(format!("{path}: {e}"));
    Ok(match (ty, node) {
        (_, Node::Null) => Value::Null,
        (Ty::Rec(rec), Node::Map(mut entries)) => {
            let mut out = Vec::with_capacity(rec.cols.len());
            for col in &rec.cols {
                let sub = join(path, &col.name);
                out.push(match entries.iter().position(|(k, _)| *k == col.name) {
                    Some(i) => bind(&col.ty, entries.swap_remove(i).1, &sub, unknown)?,
                    None => Value::Null,
                });
            }
            for (k, _) in entries {
                let name = join(path, &k);
                if !unknown.contains(&name) {
                    unknown.push(name);
                }
            }
            Value::Rec(out)
        }
        (Ty::List { item, .. }, Node::List(items)) => Value::List(
            items
                .into_iter()
                .enumerate()
                .map(|(i, n)| bind(item, n, &format!("{path}[{}]", i + 1), unknown))
                .collect::<Result<_>>()?,
        ),
        (Ty::Str, Node::Str(s) | Node::Num(s)) => Value::Str(s),
        (Ty::Str, Node::Int(i)) => Value::Str(i.to_string()),
        (Ty::Str, Node::Bool(b)) => Value::Str(b.to_string()),
        (Ty::Bytes, Node::Bytes(b)) => Value::Bytes(b),
        (Ty::Bytes, Node::Str(s) | Node::Num(s)) => Value::Bytes(from_hex(&s).map_err(at)?),
        (Ty::I32 | Ty::I64, n) => {
            let d = node_dec(n, 0).map_err(at)?;
            let fits = if *ty == Ty::I32 { i32::try_from(d).is_ok() } else { i64::try_from(d).is_ok() };
            if !fits {
                return err!("{path}: {d} is too big");
            }
            Value::Int(d as i64)
        }
        (Ty::Dec { scale, .. }, n) => Value::Dec(node_dec(n, *scale as i32).map_err(at)?),
        (Ty::F32, Node::F32(f)) => Value::F32(f),
        (Ty::F32, n) => Value::F32(node_text(&n).and_then(|t| t.parse().ok()).ok_or_else(|| mismatch(path, &n, "a number"))?),
        (Ty::F64, Node::F64(f)) => Value::F64(f),
        (Ty::F64, n) => Value::F64(node_text(&n).and_then(|t| t.parse().ok()).ok_or_else(|| mismatch(path, &n, "a number"))?),
        (Ty::Rec(_), n) => return Err(mismatch(path, &n, "a record")),
        (Ty::List { .. }, n) => return Err(mismatch(path, &n, "a list")),
        (Ty::Str, n) => return Err(mismatch(path, &n, "text")),
        (Ty::Bytes, n) => return Err(mismatch(path, &n, "bytes")),
    })
}

fn mismatch(path: &str, node: &Node, want: &str) -> crate::Error {
    let shown = format!("{node:?}");
    let shown: String = shown.chars().take(60).collect();
    crate::Error(format!("{}: expected {want}, got {shown}", if path.is_empty() { "record" } else { path }))
}

fn node_text(node: &Node) -> Option<String> {
    Some(match node {
        Node::Str(s) | Node::Num(s) => s.trim().to_string(),
        Node::Int(i) => i.to_string(),
        Node::F32(f) => f.to_string(),
        Node::F64(f) => f.to_string(),
        Node::Dec { unscaled, scale } if *scale >= 0 => dec_to_string(*unscaled, *scale as u32),
        Node::Dec { unscaled, scale } => format!("{unscaled}e{}", -scale),
        _ => return None,
    })
}

fn node_dec(node: Node, scale: i32) -> Result<i128> {
    if let Node::Dec { unscaled, scale: from } = node {
        if let Some(n) = rescale(unscaled, from, scale) {
            return Ok(n);
        }
    }
    match node_text(&node) {
        Some(t) => parse_dec(&t, scale),
        None => Err(mismatch("value", &node, "a number")),
    }
}

pub fn join(path: &str, name: &str) -> String {
    if path.is_empty() { name.to_string() } else { format!("{path}.{name}") }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn decimals_print_and_parse_exactly() {
        for (n, s, t) in [(-5, 2, "-0.05"), (12345, 2, "123.45"), (0, 3, "0.000"), (7, 0, "7")] {
            assert_eq!(dec_to_string(n, s), t);
            assert_eq!(parse_dec(t, s as i32), Ok(n));
        }
        assert_eq!(parse_dec("1.5e3", 0), Ok(1500));
        assert_eq!(parse_dec("1.50", 1), Ok(15));
        assert!(parse_dec("1.55", 1).is_err());
        assert!(parse_dec("", 1).is_err());
        assert!(parse_dec("12a", 1).is_err());
        assert!(parse_dec("1e999999999", 1).is_err());
    }

    #[test]
    fn hex() {
        assert_eq!(from_hex(&to_hex(&[0, 255, 16])), Ok(vec![0, 255, 16]));
        assert!(from_hex("0").is_err());
        assert!(from_hex("é1").is_err());
    }
}
