//! cobdata: mainframe data files to JSON, CSV, Parquet, Avro and Kafka, and back.
//!
//! ```text
//! copybook --copybook--> Layout ----------------.
//!                                               v
//! data file --frame--> record bytes --codec--> Value --json/csv/parquet/avro/kafka-->
//!           <--frame--              <--codec--       <--
//! ```
//!
//! A [`layout::Layout`] knows where every field is and how its bytes read. The
//! [`codec`] turns one record into a [`value::Value`] and back. Each format
//! module only knows [`value::Value`] and the [`value::Ty`] that describes it.

pub mod avro;
pub mod check;
pub mod codec;
pub mod codepage;
#[rustfmt::skip]
mod codepages;
pub mod convert;
pub mod copybook;
pub mod csv;
pub mod frame;
pub mod json;
#[cfg(feature = "kafka")]
pub mod kafka;
pub mod layout;
pub mod parquet;
pub mod rules;
pub mod value;

/// What went wrong, as a sentence for the person who ran it.
#[derive(Debug, Clone, PartialEq)]
pub struct Error(pub String);

impl std::fmt::Display for Error {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.write_str(&self.0)
    }
}

impl std::error::Error for Error {}

impl From<std::io::Error> for Error {
    fn from(e: std::io::Error) -> Self {
        Error(e.to_string())
    }
}

pub type Result<T> = std::result::Result<T, Error>;

/// `err!("...")`: an `Err(Error)` with a formatted message.
#[macro_export]
macro_rules! err {
    ($($t:tt)*) => { Err($crate::Error(format!($($t)*))) };
}
