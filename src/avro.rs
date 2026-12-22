//! Avro: the schema of a record, its binary encoding, and `.avro` files.
//!
//! Writing uses the schema made from the copybook. Reading uses the schema
//! the data was written with, and matches fields by name.

use crate::value::{bind, Node, Rec, Ty, Value};
use crate::{err, Error, Result};
use serde_json::{json, Value as Json};
use std::collections::HashMap;
use std::io::{Read, Write};

/// Avro names are letters, digits and underscores.
fn avro_name(name: &str) -> String {
    let s: String = name.chars().map(|c| if c.is_ascii_alphanumeric() { c } else { '_' }).collect();
    if s.starts_with(|c: char| c.is_ascii_digit()) { format!("_{s}") } else { s }
}

pub fn schema(rec: &Rec) -> Json {
    fn ty(t: &Ty) -> Json {
        match t {
            Ty::Str => json!("string"),
            Ty::Bytes => json!("bytes"),
            Ty::I32 => json!("int"),
            Ty::I64 => json!("long"),
            Ty::F32 => json!("float"),
            Ty::F64 => json!("double"),
            Ty::Dec { precision, scale } => {
                json!({"type": "bytes", "logicalType": "decimal", "precision": precision, "scale": scale})
            }
            Ty::List { item, nullable, .. } => {
                let item = ty(item);
                json!({"type": "array", "items": if *nullable { json!(["null", item]) } else { item }})
            }
            Ty::Rec(r) => {
                let fields: Vec<Json> = r
                    .cols
                    .iter()
                    .map(|c| {
                        let t = ty(&c.ty);
                        if c.nullable {
                            json!({"name": avro_name(&c.name), "type": ["null", t], "default": null, "doc": c.doc})
                        } else {
                            json!({"name": avro_name(&c.name), "type": t, "doc": c.doc})
                        }
                    })
                    .collect();
                json!({"type": "record", "name": avro_name(&r.name), "fields": fields})
            }
        }
    }
    ty(&Ty::Rec(rec.clone()))
}

fn put_long(n: i64, out: &mut Vec<u8>) {
    let mut z = ((n << 1) ^ (n >> 63)) as u64;
    while z >= 0x80 {
        out.push(z as u8 | 0x80);
        z >>= 7;
    }
    out.push(z as u8);
}

fn put_bytes(b: &[u8], out: &mut Vec<u8>) {
    put_long(b.len() as i64, out);
    out.extend_from_slice(b);
}

/// The fewest bytes of two's complement that hold `n`.
fn decimal_bytes(n: i128) -> Vec<u8> {
    let b = n.to_be_bytes();
    let sign = if n < 0 { 0xff } else { 0 };
    let mut from = 0;
    while from < 15 && b[from] == sign && (b[from + 1] ^ sign) & 0x80 == 0 {
        from += 1;
    }
    b[from..].to_vec()
}

/// One record in Avro's binary encoding, with [`schema`] as its schema.
pub fn encode(rec: &Rec, v: &Value, out: &mut Vec<u8>) -> Result<()> {
    put(&Ty::Rec(rec.clone()), false, v, out)
}

fn put(ty: &Ty, nullable: bool, v: &Value, out: &mut Vec<u8>) -> Result<()> {
    if nullable {
        out.push(if *v == Value::Null { 0 } else { 2 });
        if *v == Value::Null {
            return Ok(());
        }
    }
    match (ty, v) {
        (Ty::Rec(r), Value::Rec(vs)) => {
            for (c, v) in r.cols.iter().zip(vs) {
                put(&c.ty, c.nullable, v, out).map_err(|e| if matches!(c.ty, Ty::Rec(_)) { e } else { Error(format!("{}: {e}", c.name)) })?;
            }
        }
        (Ty::List { item, nullable, .. }, Value::List(vs)) => {
            if !vs.is_empty() {
                put_long(vs.len() as i64, out);
                for v in vs {
                    put(item, *nullable, v, out)?;
                }
            }
            out.push(0);
        }
        (Ty::Str, Value::Str(s)) => put_bytes(s.as_bytes(), out),
        (Ty::Bytes, Value::Bytes(b)) => put_bytes(b, out),
        (Ty::I32 | Ty::I64, Value::Int(n)) => put_long(*n, out),
        (Ty::Dec { .. }, Value::Dec(n)) => put_bytes(&decimal_bytes(*n), out),
        (Ty::F32, Value::F32(f)) => out.extend(f.to_le_bytes()),
        (Ty::F64, Value::F64(f)) => out.extend(f.to_le_bytes()),
        _ => return err!("has no value"),
    }
    Ok(())
}

/// A writer's schema, ready to decode with.
#[derive(Debug, Clone)]
pub struct Schema {
    root: Ast,
    named: HashMap<String, Ast>,
}

#[derive(Debug, Clone)]
enum Ast {
    Null,
    Bool,
    Int,
    Float,
    Double,
    Bytes,
    Str,
    Fixed(usize),
    Decimal { fixed: Option<usize>, scale: i32 },
    Enum(Vec<String>),
    Array(Box<Ast>),
    Map(Box<Ast>),
    Union(Vec<Ast>),
    Record(Vec<(String, Ast)>),
    Ref(String),
}

impl Schema {
    pub fn parse(text: &str) -> Result<Schema> {
        let j: Json = serde_json::from_str(text).map_err(|e| Error(format!("Avro schema: {e}")))?;
        let mut named = HashMap::new();
        let root = ast(&j, "", &mut named)?;
        Ok(Schema { root, named })
    }

    /// Decode one record and match it to `rec` by field name.
    pub fn decode(&self, bytes: &mut &[u8], rec: &Rec, unknown: &mut Vec<String>) -> Result<Value> {
        let mut node = self.get(&self.root, bytes, 0)?;
        // names that Avro can't spell the way the copybook does
        rename(&Ty::Rec(rec.clone()), &mut node);
        bind(&Ty::Rec(rec.clone()), node, "", unknown)
    }

    fn get(&self, a: &Ast, b: &mut &[u8], depth: usize) -> Result<Node> {
        if depth > 200 {
            return err!("Avro: records nested too deeply");
        }
        Ok(match a {
            Ast::Null => Node::Null,
            Ast::Bool => Node::Bool(take(b, 1)?[0] != 0),
            Ast::Int => Node::Int(get_long(b)?),
            Ast::Float => Node::F32(f32::from_le_bytes(array(take(b, 4)?)?)),
            Ast::Double => Node::F64(f64::from_le_bytes(array(take(b, 8)?)?)),
            Ast::Bytes => Node::Bytes(get_bytes(b)?.to_vec()),
            Ast::Str => Node::Str(String::from_utf8(get_bytes(b)?.to_vec()).map_err(|_| Error("Avro: a string is not UTF-8".into()))?),
            Ast::Fixed(n) => Node::Bytes(take(b, *n)?.to_vec()),
            Ast::Decimal { fixed, scale } => {
                let raw = if let Some(n) = fixed { take(b, *n)? } else { get_bytes(b)? };
                let sign = if raw.first().is_some_and(|b| b & 0x80 != 0) { 0xff } else { 0 };
                let extra = raw.len().saturating_sub(16);
                if raw[..extra].iter().any(|b| *b != sign) || (extra > 0 && (raw[extra] ^ sign) & 0x80 != 0) {
                    return err!("Avro: a decimal has more than 38 digits");
                }
                let mut wide = [sign; 16];
                wide[16 - (raw.len() - extra)..].copy_from_slice(&raw[extra..]);
                Node::Dec { unscaled: i128::from_be_bytes(wide), scale: *scale }
            }
            Ast::Enum(names) => {
                let i = get_long(b)?;
                let name = usize::try_from(i).ok().and_then(|i| names.get(i));
                Node::Str(name.ok_or_else(|| Error(format!("Avro: no enum symbol {i}")))?.clone())
            }
            Ast::Array(item) => {
                let mut out = vec![];
                self.blocks(b, &mut |b| {
                    out.push(self.get(item, b, depth + 1)?);
                    Ok(())
                })?;
                Node::List(out)
            }
            Ast::Map(item) => {
                let mut out = vec![];
                self.blocks(b, &mut |b| {
                    let key = String::from_utf8_lossy(get_bytes(b)?).into_owned();
                    out.push((key, self.get(item, b, depth + 1)?));
                    Ok(())
                })?;
                Node::Map(out)
            }
            Ast::Union(branches) => {
                let i = get_long(b)?;
                let branch = usize::try_from(i).ok().and_then(|i| branches.get(i));
                self.get(branch.ok_or_else(|| Error(format!("Avro: no union branch {i}")))?, b, depth + 1)?
            }
            Ast::Record(fields) => {
                Node::Map(fields.iter().map(|(n, a)| Ok((n.clone(), self.get(a, b, depth + 1)?))).collect::<Result<_>>()?)
            }
            Ast::Ref(name) => {
                let a = self.named.get(name).ok_or_else(|| Error(format!("Avro schema: no type called {name}")))?;
                self.get(a, b, depth + 1)?
            }
        })
    }

    fn blocks(&self, b: &mut &[u8], item: &mut dyn FnMut(&mut &[u8]) -> Result<()>) -> Result<()> {
        loop {
            let mut n = get_long(b)?;
            if n == 0 {
                return Ok(());
            }
            if n < 0 {
                get_long(b)?; // the block's size in bytes
                n = n.checked_neg().ok_or_else(|| Error("Avro: bad block count".into()))?;
            }
            for _ in 0..n {
                if b.is_empty() {
                    return err!("Avro: the data ends in the middle of a list");
                }
                item(b)?;
            }
        }
    }
}

fn rename(ty: &Ty, node: &mut Node) {
    match (ty, node) {
        (Ty::Rec(r), Node::Map(m)) => {
            for c in &r.cols {
                let avro = avro_name(&c.name);
                if let Some((k, n)) = m.iter_mut().find(|(k, _)| *k == avro || *k == c.name) {
                    k.clone_from(&c.name);
                    rename(&c.ty, n);
                }
            }
        }
        (Ty::List { item, .. }, Node::List(l)) => l.iter_mut().for_each(|n| rename(item, n)),
        _ => {}
    }
}

fn ast(j: &Json, space: &str, named: &mut HashMap<String, Ast>) -> Result<Ast> {
    let full = |name: &str, space: &str| if name.contains('.') || space.is_empty() { name.to_string() } else { format!("{space}.{name}") };
    match j {
        Json::String(s) => Ok(match s.as_str() {
            "null" => Ast::Null,
            "boolean" => Ast::Bool,
            "int" | "long" => Ast::Int,
            "float" => Ast::Float,
            "double" => Ast::Double,
            "bytes" => Ast::Bytes,
            "string" => Ast::Str,
            name => Ast::Ref(full(name, space)),
        }),
        Json::Array(a) => Ok(Ast::Union(a.iter().map(|j| ast(j, space, named)).collect::<Result<_>>()?)),
        Json::Object(o) => {
            let kind = &j["type"];
            let decimal = j["logicalType"] == "decimal";
            let number = |k: &str| j[k].as_u64().unwrap_or(0);
            let name = o.get("name").and_then(Json::as_str).unwrap_or("");
            let space = match (o.get("namespace").and_then(Json::as_str), name.rsplit_once('.')) {
                (_, Some((s, _))) => s,
                (Some(s), _) => s,
                _ => space,
            };
            let a = match kind.as_str() {
                Some("record") => {
                    let mut fields = vec![];
                    for f in j["fields"].as_array().ok_or_else(|| Error("Avro schema: a record without fields".into()))? {
                        fields.push((f["name"].as_str().unwrap_or("").to_string(), ast(&f["type"], space, named)?));
                    }
                    Ast::Record(fields)
                }
                Some("enum") => {
                    let symbols = j["symbols"].as_array().into_iter().flatten();
                    Ast::Enum(symbols.filter_map(|s| s.as_str().map(str::to_string)).collect())
                }
                Some("fixed") if decimal => Ast::Decimal { fixed: Some(number("size") as usize), scale: number("scale") as i32 },
                Some("fixed") => Ast::Fixed(number("size") as usize),
                Some("bytes") if decimal => return Ok(Ast::Decimal { fixed: None, scale: number("scale") as i32 }),
                Some("array") => return Ok(Ast::Array(Box::new(ast(&j["items"], space, named)?))),
                Some("map") => return Ok(Ast::Map(Box::new(ast(&j["values"], space, named)?))),
                _ => return ast(kind, space, named),
            };
            named.insert(full(name, space), a.clone());
            Ok(a)
        }
        _ => err!("Avro schema: {j} is not a type"),
    }
}

fn take<'a>(b: &mut &'a [u8], n: usize) -> Result<&'a [u8]> {
    if b.len() < n {
        return err!("Avro: the data ends in the middle of a value");
    }
    let (head, rest) = b.split_at(n);
    *b = rest;
    Ok(head)
}

fn array<const N: usize>(b: &[u8]) -> Result<[u8; N]> {
    b.try_into().map_err(|_| Error("Avro: short value".into()))
}

fn get_long(b: &mut &[u8]) -> Result<i64> {
    let mut z = 0u64;
    for shift in (0..70).step_by(7) {
        let x = take(b, 1)?[0];
        z |= ((x & 0x7f) as u64) << shift;
        if x & 0x80 == 0 {
            return Ok((z >> 1) as i64 ^ -((z & 1) as i64));
        }
    }
    err!("Avro: a number is longer than 64 bits")
}

fn get_bytes<'a>(b: &mut &'a [u8]) -> Result<&'a [u8]> {
    let n = get_long(b)?;
    take(b, usize::try_from(n).map_err(|_| Error("Avro: a negative length".into()))?)
}

const MAGIC: &[u8] = b"Obj\x01";
/// Bytes of records per block, before compression.
const BLOCK: usize = 64 * 1024;

/// An Avro object container file, compressed with deflate.
pub struct Writer<W: Write> {
    out: W,
    sync: [u8; 16],
    block: Vec<u8>,
    count: i64,
}

impl<W: Write> Writer<W> {
    pub fn new(mut out: W, rec: &Rec) -> Result<Self> {
        let schema = schema(rec).to_string();
        // the marker only has to be unlikely in the data; deriving it keeps output reproducible
        let mut h = 0xcbf2_9ce4_8422_2325_u64;
        let mut sync = [0u8; 16];
        for (i, b) in schema.bytes().chain(*b"cobdata").enumerate() {
            h = (h ^ b as u64).wrapping_mul(0x100_0000_01b3);
            sync[i % 16] ^= (h >> 32) as u8;
        }
        let mut head = MAGIC.to_vec();
        put_long(2, &mut head);
        put_bytes(b"avro.schema", &mut head);
        put_bytes(schema.as_bytes(), &mut head);
        put_bytes(b"avro.codec", &mut head);
        put_bytes(b"deflate", &mut head);
        head.push(0);
        head.extend(sync);
        out.write_all(&head)?;
        Ok(Writer { out, sync, block: vec![], count: 0 })
    }

    pub fn write(&mut self, rec: &Rec, v: &Value) -> Result<()> {
        encode(rec, v, &mut self.block)?;
        self.count += 1;
        if self.block.len() >= BLOCK { self.flush() } else { Ok(()) }
    }

    fn flush(&mut self) -> Result<()> {
        if self.count == 0 {
            return Ok(());
        }
        let mut z = flate2::write::DeflateEncoder::new(vec![], flate2::Compression::default());
        z.write_all(&self.block)?;
        let mut out = vec![];
        put_long(self.count, &mut out);
        put_bytes(&z.finish()?, &mut out);
        out.extend(self.sync);
        self.out.write_all(&out)?;
        self.block.clear();
        self.count = 0;
        Ok(())
    }

    pub fn finish(mut self) -> Result<W> {
        self.flush()?;
        self.out.flush()?;
        Ok(self.out)
    }
}

pub fn read(mut src: impl Read, rec: &Rec, unknown: &mut Vec<String>, each: &mut dyn FnMut(Value) -> Result<()>) -> Result<()> {
    let mut all = vec![];
    src.read_to_end(&mut all)?;
    let mut b = all.as_slice();
    if take(&mut b, 4).ok() != Some(MAGIC) {
        return err!("not an Avro file (it doesn't start with Obj 1)");
    }
    let mut meta: HashMap<String, Vec<u8>> = HashMap::new();
    let any = Schema { root: Ast::Null, named: HashMap::new() };
    any.blocks(&mut b, &mut |b| {
        let key = String::from_utf8_lossy(get_bytes(b)?).into_owned();
        meta.insert(key, get_bytes(b)?.to_vec());
        Ok(())
    })?;
    let text = |k: &str| meta.get(k).map(|v| String::from_utf8_lossy(v).into_owned());
    let schema = Schema::parse(&text("avro.schema").ok_or_else(|| Error("the Avro file has no schema".into()))?)?;
    let codec = text("avro.codec").unwrap_or_else(|| "null".into());
    let sync = take(&mut b, 16)?.to_vec();
    let mut n = 0u64;
    while !b.is_empty() {
        let count = get_long(&mut b)?;
        let raw = get_bytes(&mut b)?;
        let data = match codec.as_str() {
            "null" => raw.to_vec(),
            "deflate" => {
                let mut out = vec![];
                flate2::read::DeflateDecoder::new(raw).read_to_end(&mut out)?;
                out
            }
            // the last 4 bytes are a checksum
            "snappy" if raw.len() > 4 => snap::raw::Decoder::new()
                .decompress_vec(&raw[..raw.len() - 4])
                .map_err(|e| Error(format!("Avro: {e}")))?,
            c => return err!("the Avro file is compressed with {c}; use deflate, snappy or null"),
        };
        if take(&mut b, 16)? != sync {
            return err!("Avro: a block doesn't end where it should; the file is damaged");
        }
        let mut data = data.as_slice();
        for _ in 0..count {
            n += 1;
            let at = |e: Error| Error(format!("record {n}: {e}"));
            each(schema.decode(&mut data, rec, unknown).map_err(at)?).map_err(at)?;
        }
    }
    Ok(())
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn longs_and_decimals() {
        for n in [0, -1, 1, 63, 64, -64, -65, i64::MAX, i64::MIN] {
            let mut b = vec![];
            put_long(n, &mut b);
            assert_eq!(get_long(&mut b.as_slice()), Ok(n));
        }
        assert_eq!(decimal_bytes(0), [0]);
        assert_eq!(decimal_bytes(127), [0x7f]);
        assert_eq!(decimal_bytes(128), [0, 0x80]);
        assert_eq!(decimal_bytes(-128), [0x80]);
        assert_eq!(decimal_bytes(-129), [0xff, 0x7f]);
    }

    #[test]
    fn damaged_data_is_an_error_not_a_panic() {
        let s = Schema::parse(r#"{"type":"record","name":"r","fields":[{"name":"a","type":{"type":"array","items":"string"}}]}"#);
        let s = s.expect("schema");
        let rec = Rec { name: "r".into(), cols: vec![] };
        for b in [&[2u8][..], &[2, 4, 65], &[0xff; 12], &[1, 2]] {
            assert!(s.decode(&mut &*b, &rec, &mut vec![]).is_err());
        }
    }
}
