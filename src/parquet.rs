//! Parquet: groups are structs, tables are lists, decimals stay exact.

use crate::value::{bind, Node, Rec, Ty, Value};
use crate::{err, Error, Result};
use parquet::basic::{Compression, ConvertedType, LogicalType, Repetition, Type as Physical};
use parquet::data_type::{ByteArray, ByteArrayType, DoubleType, FixedLenByteArray, FixedLenByteArrayType, FloatType, Int32Type, Int64Type};
use parquet::file::properties::WriterProperties;
use parquet::file::reader::{ChunkReader, FileReader, SerializedFileReader};
use parquet::file::writer::{SerializedFileWriter, SerializedRowGroupWriter};
use parquet::record::Field as PField;
use parquet::schema::printer::print_schema;
use parquet::schema::types::{Type, TypePtr};
use std::io::Write;
use std::sync::Arc;

impl From<parquet::errors::ParquetError> for Error {
    fn from(e: parquet::errors::ParquetError) -> Self {
        Error(format!("Parquet: {e}"))
    }
}

/// Records in a row group.
const ROWS: usize = 100_000;

fn schema(rec: &Rec) -> Result<TypePtr> {
    let cols = rec.cols.iter().map(|c| node(&c.name, &c.ty, c.nullable)).collect::<Result<_>>()?;
    Ok(Arc::new(Type::group_type_builder(&rec.name).with_fields(cols).build()?))
}

fn node(name: &str, ty: &Ty, nullable: bool) -> Result<TypePtr> {
    let rep = if nullable { Repetition::OPTIONAL } else { Repetition::REQUIRED };
    let plain = |p: Physical| Type::primitive_type_builder(name, p).with_repetition(rep);
    let decimal = |scale: u32, precision: u32| Some(LogicalType::decimal(scale as i32, precision as i32));
    Ok(Arc::new(match ty {
        Ty::Str => plain(Physical::BYTE_ARRAY).with_logical_type(Some(LogicalType::String)).build()?,
        Ty::Bytes => plain(Physical::BYTE_ARRAY).build()?,
        Ty::I32 => plain(Physical::INT32).build()?,
        Ty::I64 => plain(Physical::INT64).build()?,
        Ty::F32 => plain(Physical::FLOAT).build()?,
        Ty::F64 => plain(Physical::DOUBLE).build()?,
        Ty::Dec { precision, scale } => {
            let p = match precision {
                0..=9 => plain(Physical::INT32),
                10..=18 => plain(Physical::INT64),
                _ => plain(Physical::FIXED_LEN_BYTE_ARRAY).with_length(16),
            };
            p.with_logical_type(decimal(*scale, *precision)).with_precision(*precision as i32).with_scale(*scale as i32).build()?
        }
        Ty::Rec(r) => {
            let cols = r.cols.iter().map(|c| node(&c.name, &c.ty, c.nullable)).collect::<Result<_>>()?;
            Type::group_type_builder(name).with_repetition(rep).with_fields(cols).build()?
        }
        Ty::List { item, nullable, .. } => {
            let list = Type::group_type_builder("list")
                .with_repetition(Repetition::REPEATED)
                .with_fields(vec![node("element", item, *nullable)?])
                .build()?;
            Type::group_type_builder(name)
                .with_repetition(rep)
                .with_logical_type(Some(LogicalType::List))
                .with_converted_type(ConvertedType::LIST)
                .with_fields(vec![Arc::new(list)])
                .build()?
        }
    }))
}

/// The schema as Parquet's own message syntax.
pub fn schema_text(rec: &Rec) -> Result<String> {
    let mut out = vec![];
    print_schema(&mut out, schema(rec)?.as_ref());
    Ok(String::from_utf8_lossy(&out).into_owned())
}

/// One column's values, with the definition and repetition levels that
/// say where the nulls and list starts are.
struct Column {
    data: Data,
    def: Vec<i16>,
    rep: Vec<i16>,
}

enum Data {
    I32(Vec<i32>),
    I64(Vec<i64>),
    F32(Vec<f32>),
    F64(Vec<f64>),
    Bytes(Vec<ByteArray>),
    Fixed(Vec<FixedLenByteArray>),
}

fn columns(ty: &Ty, out: &mut Vec<Column>) {
    let data = match ty {
        Ty::Rec(r) => return r.cols.iter().for_each(|c| columns(&c.ty, out)),
        Ty::List { item, .. } => return columns(item, out),
        Ty::Str | Ty::Bytes => Data::Bytes(vec![]),
        Ty::I32 | Ty::Dec { precision: 0..=9, .. } => Data::I32(vec![]),
        Ty::I64 | Ty::Dec { precision: 10..=18, .. } => Data::I64(vec![]),
        Ty::Dec { .. } => Data::Fixed(vec![]),
        Ty::F32 => Data::F32(vec![]),
        Ty::F64 => Data::F64(vec![]),
    };
    out.push(Column { data, def: vec![], rep: vec![] });
}

#[derive(Clone, Copy)]
struct Level {
    def: i16,
    rep: i16,
    /// How many lists this is inside.
    lists: i16,
}

/// Spread one value over the columns under it (Dremel's record shredding).
/// `next` is the first of them, and moves past them.
fn shred(ty: &Ty, nullable: bool, v: &Value, mut at: Level, cols: &mut [Column], next: &mut usize) -> Result<()> {
    if *v == Value::Null {
        if !nullable {
            return err!("a field that can't be null has no value");
        }
        absent(ty, at, cols, next);
        return Ok(());
    }
    at.def += nullable as i16;
    match (ty, v) {
        (Ty::Rec(r), Value::Rec(vs)) => {
            for (c, v) in r.cols.iter().zip(vs) {
                shred(&c.ty, c.nullable, v, at, cols, next).map_err(|e| Error(format!("{}: {e}", c.name)))?;
            }
            return Ok(());
        }
        (Ty::List { item, nullable, .. }, Value::List(vs)) => {
            if vs.is_empty() {
                absent(item, at, cols, next);
                return Ok(());
            }
            // every entry goes to the same columns
            let first = *next;
            let lists = at.lists + 1;
            for (i, v) in vs.iter().enumerate() {
                *next = first;
                let rep = if i == 0 { at.rep } else { lists };
                shred(item, *nullable, v, Level { def: at.def + 1, rep, lists }, cols, next)?;
            }
            return Ok(());
        }
        _ => {}
    }
    let col = &mut cols[*next];
    *next += 1;
    col.def.push(at.def);
    col.rep.push(at.rep);
    match (&mut col.data, v) {
        (Data::I32(d), Value::Int(n)) => d.push(*n as i32),
        (Data::I32(d), Value::Dec(n)) => d.push(*n as i32),
        (Data::I64(d), Value::Int(n)) => d.push(*n),
        (Data::I64(d), Value::Dec(n)) => d.push(*n as i64),
        (Data::F32(d), Value::F32(n)) => d.push(*n),
        (Data::F64(d), Value::F64(n)) => d.push(*n),
        (Data::Bytes(d), Value::Str(s)) => d.push(s.as_bytes().to_vec().into()),
        (Data::Bytes(d), Value::Bytes(b)) => d.push(b.clone().into()),
        (Data::Fixed(d), Value::Dec(n)) => d.push(ByteArray::from(n.to_be_bytes().to_vec()).into()),
        _ => return err!("a value of the wrong type"),
    }
    Ok(())
}

fn absent(ty: &Ty, at: Level, cols: &mut [Column], next: &mut usize) {
    match ty {
        Ty::Rec(r) => r.cols.iter().for_each(|c| absent(&c.ty, at, cols, next)),
        Ty::List { item, .. } => absent(item, at, cols, next),
        _ => {
            cols[*next].def.push(at.def);
            cols[*next].rep.push(at.rep);
            *next += 1;
        }
    }
}

pub struct Writer<W: Write + Send> {
    file: SerializedFileWriter<W>,
    ty: Ty,
    cols: Vec<Column>,
    rows: usize,
}

impl<W: Write + Send> Writer<W> {
    pub fn new(out: W, rec: &Rec) -> Result<Self> {
        let props = WriterProperties::builder().set_compression(Compression::SNAPPY).set_created_by("cobdata".into()).build();
        let file = SerializedFileWriter::new(out, schema(rec)?, Arc::new(props))?;
        let ty = Ty::Rec(rec.clone());
        let mut cols = vec![];
        columns(&ty, &mut cols);
        Ok(Writer { file, ty, cols, rows: 0 })
    }

    pub fn write(&mut self, v: &Value) -> Result<()> {
        shred(&self.ty, false, v, Level { def: 0, rep: 0, lists: 0 }, &mut self.cols, &mut 0)?;
        self.rows += 1;
        if self.rows == ROWS { self.flush() } else { Ok(()) }
    }

    fn flush(&mut self) -> Result<()> {
        if self.rows == 0 {
            return Ok(());
        }
        let mut group: SerializedRowGroupWriter<'_, W> = self.file.next_row_group()?;
        for c in &mut self.cols {
            let mut w = group.next_column()?.ok_or_else(|| Error("lost a column".into()))?;
            let (def, rep) = (Some(c.def.as_slice()), Some(c.rep.as_slice()));
            match &c.data {
                Data::I32(d) => w.typed::<Int32Type>().write_batch(d, def, rep)?,
                Data::I64(d) => w.typed::<Int64Type>().write_batch(d, def, rep)?,
                Data::F32(d) => w.typed::<FloatType>().write_batch(d, def, rep)?,
                Data::F64(d) => w.typed::<DoubleType>().write_batch(d, def, rep)?,
                Data::Bytes(d) => w.typed::<ByteArrayType>().write_batch(d, def, rep)?,
                Data::Fixed(d) => w.typed::<FixedLenByteArrayType>().write_batch(d, def, rep)?,
            };
            w.close()?;
        }
        group.close()?;
        self.cols.clear();
        columns(&self.ty, &mut self.cols);
        self.rows = 0;
        Ok(())
    }

    pub fn finish(mut self) -> Result<W> {
        self.flush()?;
        Ok(self.file.into_inner()?)
    }
}

pub fn read<R: ChunkReader + 'static>(src: R, rec: &Rec, unknown: &mut Vec<String>, each: &mut dyn FnMut(Value) -> Result<()>) -> Result<()> {
    let file = SerializedFileReader::new(src)?;
    let ty = Ty::Rec(rec.clone());
    for (n, row) in file.get_row_iter(None)?.enumerate() {
        let at = |e: Error| Error(format!("record {}: {e}", n + 1));
        let cols = row?.into_columns().into_iter().map(|(k, f)| (k, from_field(f))).collect();
        each(bind(&ty, Node::Map(cols), "", unknown).map_err(at)?).map_err(at)?;
    }
    Ok(())
}

fn from_field(f: PField) -> Node {
    match f {
        PField::Null => Node::Null,
        PField::Bool(b) => Node::Bool(b),
        PField::Byte(n) => Node::Int(n as i64),
        PField::Short(n) => Node::Int(n as i64),
        PField::Int(n) => Node::Int(n as i64),
        PField::Long(n) => Node::Int(n),
        PField::UByte(n) => Node::Int(n as i64),
        PField::UShort(n) => Node::Int(n as i64),
        PField::UInt(n) => Node::Int(n as i64),
        PField::ULong(n) => Node::Dec { unscaled: n as i128, scale: 0 },
        PField::Float(n) => Node::F32(n),
        PField::Double(n) => Node::F64(n),
        PField::Decimal(d) => {
            let sign = if d.data().first().is_some_and(|b| b & 0x80 != 0) { -1i128 } else { 0 };
            Node::Dec { unscaled: d.data().iter().fold(sign, |n, b| n << 8 | *b as i128), scale: d.scale() }
        }
        PField::Str(s) => Node::Str(s),
        PField::Bytes(b) => Node::Bytes(b.data().to_vec()),
        PField::Group(r) => Node::Map(r.into_columns().into_iter().map(|(k, f)| (k, from_field(f))).collect()),
        PField::ListInternal(l) => Node::List(l.elements().iter().cloned().map(from_field).collect()),
        other => Node::Str(other.to_string()),
    }
}
