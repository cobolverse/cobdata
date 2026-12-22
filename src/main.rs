use cobdata::check::check;
use cobdata::codepage::CodePage;
use cobdata::convert::{self, Format, Report, Settings, Sink};
use cobdata::frame::Recfm;
use cobdata::layout::{Bad, Fill, Float, Layout, Names, Options};
use cobdata::value::Value as Record;
use cobdata::{avro, copybook, err, json, parquet, Error, Result};
use lexopt::prelude::*;
use std::fs::File;
use std::io::{self, BufReader, BufWriter, IsTerminal, Read, Write};
use std::path::PathBuf;
use std::process::ExitCode;

const HELP: &str = "\
cobdata: mainframe data files to JSON, CSV, Parquet, Avro and Kafka, and back

  cobdata convert -c COPYBOOK FROM TO   convert a file or topic
  cobdata check   -c COPYBOOK FILE      would FILE come back byte for byte?
  cobdata layout  -c COPYBOOK           offsets, lengths and types of every field
  cobdata schema  -c COPYBOOK --as F    the schema: avro, parquet or json
  cobdata encodings                     the EBCDIC code pages

FROM and TO are files, - for standard input or output, or kafka:TOPIC. Their
format is their extension: .json .jsonl .csv .parquet .avro, and anything else
is a COBOL file. --from and --to (data json jsonl csv parquet avro) override it.

The copybook
  -c, --copybook FILE      a copybook, or a program that has the record in it
  -I DIR                   where to look for COPY inside it (repeatable)
      --record NAME        which 01 to use, when there are several
      --when 'VIEW: COND'  when a record uses a REDEFINES view, or one of several
                           01s: an 88-level name, FIELD = 'A', 'B', or OTHER
      --replace A=B        COPY ... REPLACING ==A== BY ==B== (:TAG:=CUST)
      --bytes FIELD        a PIC X field that holds raw bytes, not text

The COBOL file
  -e, --encoding NAME      cp037 (the default), cp1047, ... or ascii; ascii also
                           switches to GnuCOBOL's sizes and IEEE floats
      --recfm F            f (default), v (RDWs), vb (BDWs and RDWs, spanned too),
                           odo (nothing between records), text (lines), gnucobol
      --lrecl N            length of a fixed record, if longer than the copybook's
      --blksize N          largest block to write for vb (27998)
      --sizes ibm|gnucobol small binary items take 2 bytes or 1, and tables with
                           DEPENDING ON take their actual or their full size
      --odo-fixed          tables with DEPENDING ON always take their full size
      --float ibm|ieee     what COMP-1 and COMP-2 are
      --bad error|null|skip   a field whose bytes are not a value: stop (default),
                           make it null, or leave the record out
      --fill zeros|spaces|low-values   what to write for a field with no value

The other side
      --names snake|camel|cobol   cust_id (default), custId or CUST-ID
      --filler             keep FILLER, as filler_1, filler_2, ...
      --keep-spaces        don't trim the spaces after text
      --decimals string    decimals in JSON as strings, not numbers
      --separator C        between CSV cells

Kafka
      --brokers LIST       host:port,... (or COBDATA_BROKERS)
      --registry URL       schema registry (or COBDATA_REGISTRY); without one,
                           messages are bare Avro
      --key FIELD          the message key
  -X PROP=VALUE            any librdkafka property, such as security.protocol=SASL_SSL
  COBDATA_REGISTRY_AUTH    user:password for the registry

  -q, --quiet              no summary
  -V, --version
";

struct Args {
    command: String,
    paths: Vec<String>,
    copybook: Option<PathBuf>,
    dirs: Vec<PathBuf>,
    options: Options,
    settings: Settings,
    from: Option<Format>,
    to: Option<Format>,
    schema: String,
    quiet: bool,
    brokers: Option<String>,
    registry: Option<String>,
    key: Option<String>,
    properties: Vec<(String, String)>,
}

type Change = Box<dyn FnOnce(&mut Options)>;

fn args() -> Result<Option<Args>> {
    let e = |e: lexopt::Error| Error(format!("{e}; see cobdata --help"));
    let mut p = lexopt::Parser::from_env();
    // the encoding sets other defaults, so apply those options after it
    let mut later: Vec<Change> = vec![];
    let mut encoding = "cp037".to_string();
    let mut a = Args {
        command: String::new(),
        paths: vec![],
        copybook: None,
        dirs: vec![],
        options: Options::mainframe()?,
        settings: Settings::default(),
        from: None,
        to: None,
        schema: String::new(),
        quiet: false,
        brokers: std::env::var("COBDATA_BROKERS").ok(),
        registry: std::env::var("COBDATA_REGISTRY").ok(),
        key: None,
        properties: vec![],
    };
    fn pair(s: String, what: &str) -> Result<(String, String)> {
        match s.split_once('=') {
            Some((a, b)) => Ok((a.to_string(), b.to_string())),
            None => err!("{what} wants A=B, not {s:?}"),
        }
    }
    while let Some(arg) = p.next().map_err(e)? {
        let arg = match arg {
            Short(c) => format!("-{c}"),
            Long(name) => format!("--{name}"),
            Value(v) => {
                let v = v.string().map_err(e)?;
                if a.command.is_empty() { a.command = v } else { a.paths.push(v) }
                continue;
            }
        };
        let mut text = || p.value().and_then(|v| v.string()).map_err(e);
        let format = |s: String| Format::named(&s).ok_or_else(|| Error(format!("unknown format {s:?}")));
        let number = |s: String| s.parse::<usize>().map_err(|_| Error(format!("{s:?} is not a number")));
        match arg.as_str() {
            "-h" | "--help" => {
                print!("{HELP}");
                return Ok(None);
            }
            "-V" | "--version" => {
                println!("cobdata {}", env!("CARGO_PKG_VERSION"));
                return Ok(None);
            }
            "-c" | "--copybook" => a.copybook = Some(text()?.into()),
            "-I" => a.dirs.push(text()?.into()),
            "-q" | "--quiet" => a.quiet = true,
            "-e" | "--encoding" => encoding = text()?,
            "--record" => {
                let v = text()?;
                later.push(Box::new(|o| o.record = Some(v)))
            }
            "--when" => {
                let v = text()?;
                later.push(Box::new(|o| o.when.push(v)))
            }
            "--replace" => {
                let v = pair(text()?, "--replace")?;
                later.push(Box::new(|o| o.replacing.push(v)))
            }
            "--bytes" => {
                let v = text()?;
                later.push(Box::new(|o| o.bytes.push(v)))
            }
            "--recfm" => a.settings.framing.recfm = Recfm::named(&text()?)?,
            "--lrecl" => a.settings.framing.lrecl = Some(number(text()?)?),
            "--blksize" => a.settings.framing.blksize = number(text()?)?,
            "--sizes" => {
                let gnu = match text()?.as_str() {
                    "ibm" => false,
                    "gnucobol" => true,
                    v => return err!("--sizes is ibm or gnucobol, not {v:?}"),
                };
                later.push(Box::new(move |o| (o.gnu_sizes, o.odo_fixed) = (gnu, gnu)))
            }
            "--odo-fixed" => later.push(Box::new(|o| o.odo_fixed = true)),
            "--float" => {
                let v = match text()?.as_str() {
                    "ibm" => Float::Ibm,
                    "ieee" => Float::Ieee,
                    v => return err!("--float is ibm or ieee, not {v:?}"),
                };
                later.push(Box::new(move |o| o.float = v))
            }
            "--bad" => {
                let v = match text()?.as_str() {
                    "error" => Bad::Error,
                    "null" => Bad::Null,
                    "skip" => Bad::Skip,
                    v => return err!("--bad is error, null or skip, not {v:?}"),
                };
                later.push(Box::new(move |o| o.bad = v))
            }
            "--fill" => {
                let v = match text()?.as_str() {
                    "zeros" => Fill::Initialize,
                    "spaces" => Fill::Spaces,
                    "low-values" => Fill::LowValues,
                    v => return err!("--fill is zeros, spaces or low-values, not {v:?}"),
                };
                later.push(Box::new(move |o| o.fill = v))
            }
            "--names" => {
                let v = match text()?.as_str() {
                    "snake" => Names::Snake,
                    "camel" => Names::Camel,
                    "cobol" => Names::Cobol,
                    v => return err!("--names is snake, camel or cobol, not {v:?}"),
                };
                later.push(Box::new(move |o| o.names = v))
            }
            "--filler" => later.push(Box::new(|o| o.filler = true)),
            "--keep-spaces" => later.push(Box::new(|o| o.keep_spaces = true)),
            "--decimals" => {
                a.settings.decimal_strings = match text()?.as_str() {
                    "string" => true,
                    "number" => false,
                    v => return err!("--decimals is number or string, not {v:?}"),
                }
            }
            "--separator" => {
                let v = text()?;
                let mut c = v.chars();
                a.settings.separator = match (c.next(), c.next()) {
                    _ if v == "\\t" || v == "tab" => '\t',
                    (Some(c), None) if c != '"' && c != '\n' => c,
                    _ => return err!("--separator is one character, not {v:?}"),
                }
            }
            "--from" => a.from = Some(format(text()?)?),
            "--to" => a.to = Some(format(text()?)?),
            "--as" => a.schema = text()?,
            "--brokers" => a.brokers = Some(text()?),
            "--registry" => a.registry = Some(text()?),
            "--key" => a.key = Some(text()?),
            "-X" => a.properties.push(pair(text()?, "-X")?),
            other => return err!("unknown option {other}; see cobdata --help"),
        }
    }
    a.options = Options::with_encoding(&encoding)?;
    later.into_iter().for_each(|f| f(&mut a.options));
    Ok(Some(a))
}

fn main() -> ExitCode {
    match args().and_then(|a| a.map_or(Ok(true), run)) {
        Ok(true) => ExitCode::SUCCESS,
        Ok(false) => ExitCode::FAILURE,
        Err(Error(e)) => {
            // head and less close the pipe when they have enough
            if !e.contains("Broken pipe") {
                eprintln!("cobdata: {e}");
            }
            ExitCode::from(2)
        }
    }
}

fn layout(a: &Args) -> Result<Layout> {
    let Some(path) = &a.copybook else { return err!("which copybook? -c FILE") };
    let l = copybook::parse_file(path, &a.dirs, &a.options)?;
    // the listing shows every view anyway
    if !a.quiet && a.command != "layout" {
        l.notes.iter().for_each(|n| eprintln!("cobdata: note: {n}"));
    }
    Ok(l)
}

fn run(a: Args) -> Result<bool> {
    match (a.command.as_str(), a.paths.as_slice()) {
        ("convert", [from, to]) => run_convert(&a, from, to).map(|()| true),
        ("convert", _) => err!("convert wants two names: FROM and TO"),
        ("check", [file]) => run_check(&a, file),
        ("check", _) => err!("check wants one file"),
        ("layout", []) => {
            print!("{}", layout(&a)?.listing());
            Ok(true)
        }
        ("schema", []) => {
            let l = layout(&a)?;
            let pretty = |j| serde_json::to_string_pretty(&j).map_err(|e| Error(e.to_string()));
            match a.schema.as_str() {
                "avro" => println!("{}", pretty(avro::schema(&l.rec))?),
                "json" => println!("{}", pretty(json::schema(&l.rec, a.settings.decimal_strings))?),
                "parquet" => print!("{}", parquet::schema_text(&l.rec)?),
                _ => return err!("schema wants --as avro, parquet or json"),
            }
            Ok(true)
        }
        ("encodings", []) => {
            CodePage::list().for_each(|(name, place)| println!("{name:8}{place}"));
            println!("{:8}Latin-1, with GnuCOBOL's sizes and signs", "ascii");
            Ok(true)
        }
        ("", _) => {
            eprint!("{HELP}");
            Ok(false)
        }
        (c, _) => err!("unknown command {c:?}, or a name too many; see cobdata --help"),
    }
}

fn open(path: &str) -> Result<Box<dyn Read>> {
    if path == "-" {
        return Ok(Box::new(io::stdin()));
    }
    Ok(Box::new(File::open(path).map_err(|e| Error(format!("{path}: {e}")))?))
}

fn run_convert(a: &Args, from: &str, to: &str) -> Result<()> {
    let l = layout(a)?;
    if from == to && from != "-" {
        return err!("{from} can't be both the input and the output");
    }
    let mut report = Report::default();
    if let Some(topic) = to.strip_prefix("kafka:") {
        to_kafka(a, &l, from, topic, &mut report)?;
    } else {
        let format = a.to.unwrap_or(if to == "-" { Format::Jsonl } else { Format::of_path(to) });
        if to == "-" {
            if matches!(format, Format::Data | Format::Parquet | Format::Avro) && io::stdout().is_terminal() {
                return err!("that is a binary format; send it to a file");
            }
            let mut sink = Sink::new(format, BufWriter::new(io::stdout()), &l, &a.settings)?;
            read(a, &l, from, &mut report, &mut |v| sink.write(&v))?;
            sink.finish()?;
        } else {
            // write beside it and rename, so a failure doesn't leave half a file
            let part = format!("{to}.part");
            let file = File::create(&part).map_err(|e| Error(format!("{part}: {e}")))?;
            let done = Sink::new(format, BufWriter::new(file), &l, &a.settings).and_then(|mut sink| {
                read(a, &l, from, &mut report, &mut |v| sink.write(&v))?;
                sink.finish()?.flush()?;
                Ok(())
            });
            if let Err(e) = done {
                let _ = std::fs::remove_file(&part);
                return Err(e);
            }
            std::fs::rename(&part, to).map_err(|e| Error(format!("{to}: {e}")))?;
        }
    }
    for why in &report.why {
        eprintln!("cobdata: skipped: {why}");
    }
    if !a.quiet {
        for u in &report.unknown {
            eprintln!("cobdata: note: {u} is not in the copybook, so it was dropped");
        }
        let mut line = format!("{} records", report.records);
        if report.skipped > 0 {
            line += &format!(", {} skipped", report.skipped);
        }
        if report.nulled > 0 {
            line += &format!(", {} bad fields made null", report.nulled);
        }
        eprintln!("cobdata: {line}");
    }
    Ok(())
}

fn read(a: &Args, l: &Layout, from: &str, report: &mut Report, each: &mut dyn FnMut(Record) -> Result<()>) -> Result<()> {
    let mut n = 0;
    let mut each = |v: Record| {
        n += 1;
        each(v)
    };
    if let Some(topic) = from.strip_prefix("kafka:") {
        from_kafka(a, l, topic, report, &mut each)?;
    } else {
        let format = a.from.unwrap_or(if from == "-" { Format::Data } else { Format::of_path(from) });
        if format == Format::Parquet {
            if from == "-" {
                return err!("Parquet can't be read from a pipe");
            }
            let file = File::open(from).map_err(|e| Error(format!("{from}: {e}")))?;
            parquet::read(file, &l.rec, &mut report.unknown, &mut convert::completed(l, &mut each))?;
        } else {
            convert::read(format, BufReader::new(open(from)?), l, &a.settings, report, &mut each)?;
        }
    }
    report.records = n;
    Ok(())
}

#[cfg(feature = "kafka")]
fn kafka(a: &Args, topic: &str) -> Result<cobdata::kafka::Options> {
    let mut properties = a.properties.clone();
    match &a.brokers {
        Some(b) => properties.insert(0, ("bootstrap.servers".into(), b.clone())),
        None if properties.iter().any(|(k, _)| k == "bootstrap.servers") => {}
        None => return err!("which brokers? --brokers HOST:PORT"),
    }
    Ok(cobdata::kafka::Options {
        topic: topic.to_string(),
        properties,
        registry: a.registry.clone(),
        registry_auth: std::env::var("COBDATA_REGISTRY_AUTH").ok(),
        key: a.key.clone(),
    })
}

#[cfg(feature = "kafka")]
fn to_kafka(a: &Args, l: &Layout, from: &str, topic: &str, report: &mut Report) -> Result<()> {
    let mut w = cobdata::kafka::Writer::new(&kafka(a, topic)?, &l.rec)?;
    read(a, l, from, report, &mut |v| w.write(&l.rec, &v))?;
    w.finish()
}

#[cfg(feature = "kafka")]
fn from_kafka(a: &Args, l: &Layout, topic: &str, report: &mut Report, each: &mut dyn FnMut(Record) -> Result<()>) -> Result<()> {
    cobdata::kafka::read(&kafka(a, topic)?, &l.rec, &mut report.unknown, &mut convert::completed(l, each))
}

#[cfg(not(feature = "kafka"))]
fn to_kafka(_: &Args, _: &Layout, _: &str, _: &str, _: &mut Report) -> Result<()> {
    err!("this cobdata was built without Kafka")
}

#[cfg(not(feature = "kafka"))]
fn from_kafka(_: &Args, _: &Layout, _: &str, _: &mut Report, _: &mut dyn FnMut(Record) -> Result<()>) -> Result<()> {
    err!("this cobdata was built without Kafka")
}

fn run_check(a: &Args, file: &str) -> Result<bool> {
    let l = layout(a)?;
    let c = check(BufReader::new(open(file)?), &l, &a.settings.framing)?;
    for f in &c.findings {
        let kind = if f.bad { "not a value" } else { "differs" };
        println!("{}: {kind} in {} of {} records, first in record {}: {}", f.field, f.records, c.records, f.first, f.example);
    }
    println!("{} of {} records come back byte for byte", c.exact, c.records);
    Ok(c.exact == c.records)
}
