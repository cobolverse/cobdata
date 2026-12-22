# cobdata

Turn a COBOL copybook and an EBCDIC file into JSON, CSV, Parquet, Avro or
Kafka messages, and turn any of those back into the same bytes.

**[Try it in the browser](https://cobolverse.github.io/cobdata/)**: edit the
copybook or the output and the bytes follow. Nothing is uploaded.

```sh
cargo install --git https://github.com/cobolverse/cobdata

cobdata convert -c orders.cpy ORDERS.DATA orders.parquet
cobdata convert -c orders.cpy orders.parquet ORDERS.NEW     # and back
```

The formats come from the file names (`.json`, `.jsonl`, `.csv`, `.parquet`,
`.avro`; anything else is a COBOL file), or from `--from` and `--to`. `-` is
standard input or output, `kafka:TOPIC` a topic. Any format can be converted
to any other.

Building it compiles librdkafka, which needs a C compiler, make and zlib's
headers. Without Kafka it is plain Rust: add `--no-default-features`. For TLS
and SASL to the brokers, add `--features kafka-ssl` (needs OpenSSL's headers).

## Which view does a record use?

A copybook says a field REDEFINES another, but not when. Tell cobdata with
`--when`:

```cobol
           05  PAY-TYPE            PIC X.
               88  PAY-BY-CARD     VALUE 'C'.
               88  PAY-BY-TRANSFER VALUE 'T'.
           05  CARD-DETAIL.
               ...
           05  TRANSFER-DETAIL REDEFINES CARD-DETAIL.
               ...
```

```sh
cobdata convert -c examples/orders.cpy --recfm vb \
    --when 'CARD-DETAIL: PAY-BY-CARD' \
    --when 'TRANSFER-DETAIL: PAY-BY-TRANSFER' \
    ORDERS.DATA orders.jsonl
```

A condition is an 88-level name, `FIELD = 'A', 'B'`, or `OTHER`. The same
rules choose between several 01 levels, for files with a header, details and
a trailer.

## Is it safe for this file?

Real files hold fields nobody initialized and signs written three ways.
`check` converts every record there and back in memory and says what would
change:

```console
$ cobdata check -c examples/orders.cpy --when ... ORDERS.DATA
TOTAL: differs in 210 of 9000 records, first in record 7: 000099840f comes back as 000099840c
CARD-EXPIRES: not a value in 3 of 9000 records, first in record 841: it is blank, not a number
8787 of 9000 records come back byte for byte
```

`convert` stops at a field that isn't a value. `--bad null` makes it null and
`--bad skip` leaves the record out.

## Kafka

```sh
export COBDATA_BROKERS=localhost:9092 COBDATA_REGISTRY=http://localhost:8081
cobdata convert -c orders.cpy --key order_id ORDERS.DATA kafka:orders
cobdata convert -c orders.cpy kafka:orders ORDERS.NEW
```

Each record is one Avro message in the format Confluent's serializers use, and
the schema is registered as `orders-value`. Without a registry the messages
are bare Avro. Reading goes from the start of the topic to where it ended when
the command began. `-X` passes any librdkafka property. To use topics from
inside a COBOL program instead, see [kafkafh](https://github.com/cobolverse/kafkafh).

## What becomes what

| COBOL | JSON | Parquet | Avro |
|---|---|---|---|
| `PIC X`, `PIC A` | string | string | string |
| `PIC 9`, zoned, COMP, COMP-3, COMP-5 | number, every digit kept | int or decimal | int, long or decimal |
| edited pictures, `PIC N` | string | string | string |
| COMP-1, COMP-2 | number | float, double | float, double |
| group | object | struct | record |
| OCCURS | array | list | array |

`cobdata layout` prints every field's offset, length and type, and
`cobdata schema --as avro|parquet|json` the schema.

The COBOL side reads fixed records, V and VB with their length words
(including spanned records), records back to back, lines, and GnuCOBOL's
variable files. It knows 24 EBCDIC code pages (`cobdata encodings`), packed
and zoned decimals, big-endian binary, IBM hexadecimal floating point,
SYNCHRONIZED slack and OCCURS DEPENDING ON. `-e ascii` switches to GnuCOBOL's
own sizes, byte order and IEEE floats. `cobdata --help` has every option.

## What it doesn't do

- DBCS text (`PIC G`) stays as bytes; there is no mixed-CCSID table.
- `RENAMES` (66) is ignored.
- Trailing spaces are trimmed, and written again on the way back. A field of
  text with trailing low-values keeps them.
- It reads files, not VSAM or a tape. Transfer them in binary, with the RDWs
  if they are variable.

## How it is tested

`tools/fuzz.py` makes random copybooks and records. For each, a COBOL program
compiled with GnuCOBOL writes the file, and cobdata has to read the same
values and write the same bytes, then get through every format and back.
pyarrow and fastavro read its Parquet and Avro files. CI runs 300 of these,
and sends 20,000 records through Apache Kafka and Confluent's schema registry.

GnuCOBOL can't write EBCDIC, so those bytes are checked against a second
implementation in Python and against hand-worked examples. Where GnuCOBOL and
Enterprise COBOL lay a record out differently (slack bytes in tables, COMP-5
sizes), cobdata follows IBM's rules as we understand them, with
unit tests only; none of it has been checked on z/OS yet. If a file from one comes out wrong, please open an issue.

GnuCOBOL 3.2 itself cuts the end off a record that has both SYNCHRONIZED slack
and OCCURS DEPENDING ON when it writes one (3.1 doesn't), so with 3.2 the
fuzzer leaves those out of the comparison.

A 52 MB VB file of 400,000 orders takes about two seconds to become Parquet
or Avro and four or five to come back, on one core.

## License

MIT. The site's fonts are IBM Plex, under the SIL Open Font License.
