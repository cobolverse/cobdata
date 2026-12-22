# AGENTS.md

cobdata converts COBOL data files to JSON, CSV, Parquet, Avro and Kafka and
back, using the copybook. A Rust library with a command line, and the library
again as WebAssembly for the site.

## Where things are

| Path | What |
|---|---|
| `src/copybook.rs`, `src/layout.rs` | copybook (parsed by cobfront) to a tree of fields with offsets and lengths |
| `src/rules.rs` | `--when`: which REDEFINES view or 01 a record uses |
| `src/codec.rs`, `src/codepage.rs` | bytes to values and back |
| `src/frame.rs` | records in a file: F, V, VB, spanned, text, GnuCOBOL |
| `src/value.rs` | the values and types every format shares |
| `src/json.rs`, `csv.rs`, `parquet.rs`, `avro.rs`, `kafka.rs` | one format each |
| `src/convert.rs` | any input to any output |
| `src/codepages.rs` | generated: run `tools/gen-codepages.py`, don't edit |
| `site/`, `wasm/` | the page, and the library as WebAssembly for it |

## Checks

```sh
cargo test
cargo clippy --all-targets -- -D warnings
cargo build --release && python3 tools/fuzz.py --seeds 1-300   # cobc, pyarrow, fastavro
tools/kafka-test.sh                                            # a broker on localhost:9092
tools/build-site.sh && node tools/check-site.mjs               # playwright
```

## Rules

- The promise is bytes in, the same bytes out. A value that can't make the
  round trip is an error or a line in `cobdata check`, never a silent change.
- Decimals stay exact: no `f64` on the way for anything but COMP-1 and COMP-2.
- A new kind of field goes into `tools/fuzz.py` too, unless GnuCOBOL lays it
  out differently from IBM; then it gets a unit test and a line in the README.
- A bug fix starts with a test that fails.
- Conventional Commits. No links to private sessions in commits or PRs.
