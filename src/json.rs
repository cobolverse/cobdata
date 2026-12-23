//! JSON: one object per line, or one array.

use crate::value::{bind, dec_to_string, to_hex, Node, Rec, Ty, Value};
use crate::{err, Error, Result};
use serde_json::Value as Json;
use std::io::{BufRead, Write};

pub struct Writer<W: Write> {
    out: W,
    /// One array instead of one object per line.
    array: bool,
    /// Decimals as strings, for readers that turn every number into a double.
    strings: bool,
    any: bool,
}

impl<W: Write> Writer<W> {
    pub fn new(out: W, array: bool, strings: bool) -> Self {
        Writer { out, array, strings, any: false }
    }

    pub fn write(&mut self, rec: &Rec, v: &Value) -> Result<()> {
        if self.array {
            self.out.write_all(if self.any { b",\n" } else { b"[\n" })?;
        }
        self.any = true;
        let mut line = String::new();
        record(rec, v, self.strings, &mut line);
        self.out.write_all(line.as_bytes())?;
        if !self.array {
            self.out.write_all(b"\n")?;
        }
        Ok(())
    }

    pub fn finish(mut self) -> Result<W> {
        if self.array {
            self.out.write_all(if self.any { b"\n]\n" } else { b"[]\n" })?;
        }
        self.out.flush()?;
        Ok(self.out)
    }
}

fn record(rec: &Rec, v: &Value, strings: bool, out: &mut String) {
    let Value::Rec(vals) = v else {
        out.push_str("null");
        return;
    };
    out.push('{');
    let mut first = true;
    for (c, v) in rec.cols.iter().zip(vals) {
        // the views a record doesn't use are left out, not written as null
        if *v == Value::Null && matches!(c.ty, Ty::Rec(_)) {
            continue;
        }
        if !first {
            out.push(',');
        }
        first = false;
        text(&c.name, out);
        out.push(':');
        value(&c.ty, v, strings, out);
    }
    out.push('}');
}

fn value(ty: &Ty, v: &Value, strings: bool, out: &mut String) {
    match (ty, v) {
        (Ty::Rec(r), _) => record(r, v, strings, out),
        (Ty::List { item, .. }, Value::List(vs)) => {
            out.push('[');
            for (i, v) in vs.iter().enumerate() {
                if i > 0 {
                    out.push(',');
                }
                value(item, v, strings, out);
            }
            out.push(']');
        }
        (Ty::Dec { scale, .. }, Value::Dec(n)) if strings => text(&dec_to_string(*n, *scale), out),
        (Ty::Dec { scale, .. }, Value::Dec(n)) => out.push_str(&dec_to_string(*n, *scale)),
        (_, Value::Str(s)) => text(s, out),
        (_, Value::Bytes(b)) => text(&to_hex(b), out),
        (_, Value::Int(n)) => out.push_str(&n.to_string()),
        (_, Value::F32(f)) => out.push_str(&float(f.to_string())),
        (_, Value::F64(f)) => out.push_str(&float(f.to_string())),
        _ => out.push_str("null"),
    }
}

/// Long floats in scientific notation: 1e-70 rather than 72 characters.
fn float(plain: String) -> String {
    match plain.parse::<f64>() {
        Ok(f) if plain.len() > 24 => {
            let short = format!("{f:e}");
            if short.len() < plain.len() { short } else { plain }
        }
        _ => plain,
    }
}

fn text(s: &str, out: &mut String) {
    out.push_str(&Json::String(s.to_string()).to_string());
}

fn node(j: Json) -> Node {
    match j {
        Json::Null => Node::Null,
        Json::Bool(b) => Node::Bool(b),
        Json::Number(n) => Node::Num(n.to_string()),
        Json::String(s) => Node::Str(s),
        Json::Array(a) => Node::List(a.into_iter().map(node).collect()),
        Json::Object(o) => Node::Map(o.into_iter().map(|(k, v)| (k, node(v))).collect()),
    }
}

/// Read an array of objects, or objects one after another.
pub fn read(mut src: impl BufRead, rec: &Rec, unknown: &mut Vec<String>, each: &mut dyn FnMut(Value) -> Result<()>) -> Result<()> {
    let ty = Ty::Rec(rec.clone());
    let mut n = 0u64;
    let mut one = |j: Json| -> Result<()> {
        n += 1;
        let at = |e: Error| Error(format!("record {n}: {e}"));
        if !j.is_object() {
            return Err(at(Error("expected an object".into())));
        }
        each(bind(&ty, node(j), "", unknown).map_err(at)?).map_err(at)
    };
    // skip a byte order mark and blank space to see whether it is an array
    loop {
        let buf = src.fill_buf()?;
        match buf.first() {
            Some(b) if b.is_ascii_whitespace() => src.consume(1),
            Some(0xef) if buf.starts_with(b"\xef\xbb\xbf") => src.consume(3),
            _ => break,
        }
    }
    if src.fill_buf()?.first() != Some(&b'[') {
        for j in serde_json::Deserializer::from_reader(src).into_iter::<Json>() {
            one(j.map_err(|e| Error(format!("JSON: {e}")))?)?;
        }
        return Ok(());
    }

    struct Each<'a>(&'a mut dyn FnMut(Json) -> Result<()>, &'a mut Option<Error>);
    impl<'de> serde::de::Visitor<'de> for Each<'_> {
        type Value = ();
        fn expecting(&self, f: &mut std::fmt::Formatter) -> std::fmt::Result {
            f.write_str("an array of records")
        }
        fn visit_seq<A: serde::de::SeqAccess<'de>>(self, mut seq: A) -> std::result::Result<(), A::Error> {
            while let Some(j) = seq.next_element::<Json>()? {
                if let Err(e) = (self.0)(j) {
                    *self.1 = Some(e);
                    return Err(serde::de::Error::custom("stopped"));
                }
            }
            Ok(())
        }
    }
    let mut failed = None;
    let mut de = serde_json::Deserializer::from_reader(src);
    let done = serde::Deserializer::deserialize_seq(&mut de, Each(&mut one, &mut failed)).and_then(|()| de.end());
    match (failed, done) {
        (Some(e), _) => Err(e),
        (None, Err(e)) => err!("JSON: {e}"),
        _ => Ok(()),
    }
}

/// A JSON Schema (2020-12) for one record.
pub fn schema(rec: &Rec, strings: bool) -> Json {
    fn ty(t: &Ty, strings: bool) -> Json {
        match t {
            Ty::Str => serde_json::json!({"type": "string"}),
            Ty::Bytes => serde_json::json!({"type": "string", "pattern": "^([0-9a-f]{2})*$"}),
            Ty::I32 | Ty::I64 => serde_json::json!({"type": "integer"}),
            Ty::Dec { .. } if strings => serde_json::json!({"type": "string", "pattern": "^-?[0-9]+([.][0-9]+)?$"}),
            Ty::Dec { .. } | Ty::F32 | Ty::F64 => serde_json::json!({"type": "number"}),
            Ty::List { item, nullable, min, max } => {
                let item = null(ty(item, strings), *nullable);
                serde_json::json!({"type": "array", "items": item, "minItems": min, "maxItems": max})
            }
            Ty::Rec(r) => {
                let mut props = serde_json::Map::new();
                let mut need = vec![];
                for c in &r.cols {
                    let mut s = null(ty(&c.ty, strings), c.nullable);
                    s["description"] = Json::String(c.doc.clone());
                    props.insert(c.name.clone(), s);
                    if !c.nullable {
                        need.push(Json::String(c.name.clone()));
                    }
                }
                serde_json::json!({"type": "object", "properties": props, "required": need, "additionalProperties": false})
            }
        }
    }
    fn null(mut s: Json, nullable: bool) -> Json {
        if nullable {
            s["type"] = serde_json::json!([s["type"], "null"]);
        }
        s
    }
    let mut s = ty(&Ty::Rec(rec.clone()), strings);
    s["$schema"] = Json::String("https://json-schema.org/draft/2020-12/schema".into());
    s["title"] = Json::String(rec.name.clone());
    s
}
