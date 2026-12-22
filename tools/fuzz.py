#!/usr/bin/env python3
"""Differential test: random copybooks and records, three implementations.

For each seed this makes a copybook and some records, and the bytes they should
be, worked out here in Python. Then:

1. a COBOL program compiled with GnuCOBOL (cobc -std=ibm) MOVEs the same
   values to the same copybook and WRITEs them: its file must be those bytes;
2. cobdata must read that file as the values, and write the values as the file;
3. the same again in EBCDIC, without GnuCOBOL (it can't write EBCDIC);
4. through every format and back, the bytes must not change; pyarrow and
   fastavro, if installed, must read the same values cobdata wrote.

    tools/fuzz.py [--seeds 1-100] [--cobdata target/release/cobdata] [--jobs N]
"""
import argparse
import concurrent.futures
import decimal
import json
import os
import random
import shutil
import struct
import subprocess
import sys
import tempfile

D = decimal.Decimal
decimal.getcontext().prec = 60
TEXT = "ABCDEFGHIJKLMNOPQRSTUVWXYZabcdefghijklmnopqrstuvwxyz0123456789 .,-/&%*()"


class Field:
    def __init__(self, name, level, **kw):
        self.name, self.level = name, level
        self.children, self.occurs, self.odo = None, None, None
        self.kind = self.pic = self.usage = None
        self.digits = self.scale = 0
        self.signed = False
        self.sign = "trailing"
        self.sync = False
        self.just = False
        self.__dict__.update(kw)

    def key(self):
        return self.name.lower().replace("-", "_")


class Maker:
    def __init__(self, r):
        self.r, self.n = r, 0

    def name(self, stem):
        self.n += 1
        return f"{stem}-{self.n}"

    def elem(self, level):
        r = self.r
        kind = r.choice("text text zoned zoned zoned packed packed binary binary float comp5".split())
        f = Field(self.name(kind[:1].upper() + "F"), level, kind=kind)
        if kind == "text":
            f.digits = r.randint(1, 20)
            f.pic, f.just = f"X({f.digits})", r.random() < 0.1
        elif kind == "float":
            f.digits = r.choice([4, 8])
            f.usage = "COMP-1" if f.digits == 4 else "COMP-2"
        else:
            # GnuCOBOL gives a COMP-5 item of 1 or 2 digits one byte even with -std=ibm; IBM gives it two
            f.digits = r.randint(3 if kind == "comp5" else 1, 18)
            f.signed = r.random() < 0.6
            f.scale = r.randint(0, f.digits) if r.random() < 0.5 else 0
            whole = f.digits - f.scale
            f.pic = ("S" if f.signed else "") + (f"9({whole})" if whole else "") + (f"V9({f.scale})" if f.scale else "")
            f.usage = {"packed": "COMP-3", "binary": "COMP", "comp5": "COMP-5"}.get(kind)
            if kind == "zoned" and f.signed:
                f.sign = r.choice(["trailing", "trailing", "leading", "trailing separate", "leading separate"])
            if kind in ("binary", "comp5") and f.digits <= 9:
                f.sync = r.random() < 0.2
        return f

    def group(self, level, depth, name=None):
        r = self.r
        g = Field(name or self.name("GR"), level, children=[])
        for _ in range(r.randint(1 if depth else 2, 5)):
            if depth < 3 and r.random() < 0.25:
                c = self.group(level + 5, depth + 1)
            else:
                c = self.elem(level + 5)
            if r.random() < 0.2:
                c.occurs = r.randint(1, 4)
                no_sync(c)
            g.children.append(c)
        return g

    def record(self):
        rec = self.group(1, 0, "FUZZ-REC")
        if self.r.random() < 0.4:
            count = Field("ODO-N", 5, kind=self.r.choice(["zoned", "packed", "binary"]), digits=3, pic="9(3)")
            count.usage = {"packed": "COMP-3", "binary": "COMP"}.get(count.kind)
            table = self.group(5, 2) if self.r.random() < 0.6 else self.elem(5)
            no_sync(table)
            table.occurs, table.odo = self.r.randint(1, 6), count.name
            rec.children += [count, table]
        return rec


def no_sync(f):
    """GnuCOBOL 3 puts the slack bytes that round up a table entry before its
    last field, IBM after it, so SYNC in tables is left to tests/layout.rs."""
    f.sync = False
    for c in f.children or []:
        no_sync(c)


def copybook(f, out):
    line = f"{'    ' * (f.level // 5)}{f.level:02d}  {f.name}"
    parts = []
    if f.pic:
        parts.append(f"PIC {f.pic}")
    if f.usage:
        parts.append(f.usage)
    if f.sign != "trailing":
        parts.append("SIGN " + f.sign.upper())
    if f.sync:
        parts.append("SYNC")
    if f.just:
        parts.append("JUST RIGHT")
    if f.odo:
        parts.append(f"OCCURS 0 TO {f.occurs} DEPENDING ON {f.odo}")
    elif f.occurs:
        parts.append(f"OCCURS {f.occurs} TIMES")
    out.append(" " * 7 + line)
    out += [" " * 15 + p for p in parts]
    out[-1] += "."
    for c in f.children or []:
        copybook(c, out)
    return out


def value(f, r, n=None):
    """A random value for one occurrence."""
    if f.children is not None:
        v, count = {}, None
        for c in f.children:
            if c.name == "ODO-N":
                count = r.randint(0, f.children[-1].occurs)
                v[c.key()] = count
            elif c.occurs:
                v[c.key()] = [value(c, r) for _ in range(count if c.odo else c.occurs)]
            else:
                v[c.key()] = value(c, r)
        return v
    if f.kind == "text":
        s = "".join(r.choice(TEXT) for _ in range(r.randint(0, f.digits)))
        return s.strip(" ")
    if f.kind == "float":
        return r.randint(-(2 ** 15), 2 ** 15) / 8
    n = r.choice([0, 10 ** f.digits - 1, r.randrange(10 ** f.digits), r.randrange(10 ** f.digits)])
    if f.signed and r.random() < 0.5:
        n = -n
    return D(n).scaleb(-f.scale) if f.scale else n


def width(f):
    return 2 if f.digits <= 4 else 4 if f.digits <= 9 else 8


def raw(f, v, ebcdic):
    """The bytes of one value: the reference cobdata is compared with."""
    if f.kind == "text":
        s = v.rjust(f.digits) if f.just else v.ljust(f.digits)
        return s.encode("cp037" if ebcdic else "latin-1")
    if f.kind == "float":
        if not ebcdic:
            return struct.pack("<f" if f.digits == 4 else "<d", v)
        m, e = abs(D(v)), 64
        while m >= 1:
            m, e = m / 16, e + 1
        while m and m < D(1) / 16:
            m, e = m * 16, e - 1
        bits = f.digits * 8 - 8
        frac = int(m * 2 ** bits)
        return bytes([(e | (128 if v < 0 else 0)) if frac else 0]) + frac.to_bytes(f.digits - 1, "big")
    n = int(D(v).scaleb(f.scale))
    if f.kind in ("binary", "comp5"):
        return n.to_bytes(width(f), "big" if ebcdic or f.kind == "binary" else "little", signed=f.signed)
    digits = str(abs(n)).rjust(f.digits, "0")
    if f.kind == "packed":
        s = digits + ("D" if n < 0 else "C" if f.signed else "F")
        return bytes.fromhex(s.rjust((f.digits // 2 + 1) * 2, "0"))
    b = bytearray((0xF0 if ebcdic else 0x30) | int(d) for d in digits)
    if f.signed:
        if "separate" in f.sign:
            mark = ("-" if n < 0 else "+").encode("cp037" if ebcdic else "ascii")
            return mark + bytes(b) if "leading" in f.sign else bytes(b) + mark
        i = 0 if f.sign == "leading" else -1
        if ebcdic:
            b[i] = (0xD0 if n < 0 else 0xC0) | b[i] & 15
        elif n < 0:
            b[i] |= 0x40
    return bytes(b)


def build(f, v, ebcdic, out):
    """Append one occurrence, with SYNC's slack bytes."""
    if f.children is None:
        out += raw(f, v, ebcdic)
        return
    for c in f.children:
        m = width(c) if c.sync else 1
        out += bytes(-len(out) % m)
        items = v[c.key()] if c.occurs else [v[c.key()]]
        for item in items:
            build(c, item, ebcdic, out)


def slack(f, v):
    """How many of a record's bytes are SYNC's slack."""
    def fields(f, v):
        if f.children is None:
            return len(raw(f, v, False))
        return sum(fields(c, x) for c in f.children for x in (v[c.key()] if c.occurs else [v[c.key()]]))
    out = bytearray()
    build(f, v, False, out)
    return len(out) - fields(f, v)


def drops_slack(cobc):
    """GnuCOBOL 3.2 leaves the slack out of the length of a record with
    OCCURS DEPENDING ON, and so cuts that many bytes off its end when it
    writes one. 3.1 doesn't. Such records can't be compared with it."""
    version = subprocess.run([cobc, "--version"], capture_output=True, text=True).stdout.split("\n")[0]
    return tuple(map(int, version.split()[-1].split(".")[:2])) >= (3, 2)


def moves(f, v, subs, out):
    ref = f.name + (f"({', '.join(map(str, subs))})" if subs else "")
    if f.children is not None:
        for c in f.children:
            if c.occurs:
                for i, x in enumerate(v[c.key()], 1):
                    moves(c, x, subs + [i], out)
            else:
                moves(c, v[c.key()], subs, out)
    elif f.kind == "text":
        lit = '"' + v + '"' if v else "SPACES"
        out += [f"    MOVE {lit}", f"      TO {ref}"]
    else:
        lit = format(D(v) if not isinstance(v, float) else D(repr(v)), "f")
        out += [f"    MOVE {lit}", f"      TO {ref}"]


def program(rec, values, book, variable):
    p = ["IDENTIFICATION DIVISION.", "PROGRAM-ID. FUZZ.", "ENVIRONMENT DIVISION.", "INPUT-OUTPUT SECTION.",
         "FILE-CONTROL.", '    SELECT OUT-FILE ASSIGN TO "out.dat"', "        ORGANIZATION IS SEQUENTIAL.",
         "DATA DIVISION.", "FILE SECTION.", "FD  OUT-FILE."]
    p = [" " * 7 + x for x in p] + book + [" " * 7 + "PROCEDURE DIVISION.", " " * 7 + "MAIN-PARA.", " " * 11 + "OPEN OUTPUT OUT-FILE."]
    for v in values:
        body = ["    MOVE LOW-VALUES TO FUZZ-REC"]
        if variable:  # LOW-VALUES in the count would make the record its shortest
            body.insert(0, f"    MOVE {rec.children[-1].occurs} TO ODO-N")
        moves(rec, v, [], body)
        # a MOVE can touch the record area's length, so set the count last too
        p += [" " * 7 + x for x in body] + [" " * 11 + "WRITE FUZZ-REC."]
    p += [" " * 11 + "CLOSE OUT-FILE.", " " * 11 + "STOP RUN."]
    return "\n".join(p) + "\n"


def plain(v):
    """Values as JSON compares them: numbers as exact decimals."""
    if isinstance(v, dict):
        return {k: plain(x) for k, x in v.items()}
    if isinstance(v, list):
        return [plain(x) for x in v]
    if isinstance(v, (int, float, D)) and not isinstance(v, bool):
        return D(repr(v)) if isinstance(v, float) else D(v)
    return v


def one(seed, cobdata, cobc, short):
    """What is wrong, or None, and whether GnuCOBOL was left out."""
    r = random.Random(seed)
    rec = Maker(r).record()
    values = [value(rec, r) for _ in range(r.randint(1, 6))]
    want = plain(values)
    variable = rec.children[-1].odo is not None
    skipped = bool(cobc and short and variable and slack(rec, values[0]))
    if skipped:
        cobc = None
    book = copybook(rec, [])
    tmp = tempfile.mkdtemp(prefix=f"cobdata-{seed}-")
    try:
        def run(*cmd):
            p = subprocess.run(cmd, cwd=tmp, capture_output=True, text=True)
            if p.returncode:
                raise AssertionError(f"{' '.join(cmd)}\n{p.stdout}{p.stderr}")
            return p.stdout

        def path(n):
            return os.path.join(tmp, n)

        def read(n):
            with open(path(n), "rb") as f:
                return f.read()

        with open(path("f.cpy"), "w") as f:
            f.write("\n".join(book) + "\n")
        for enc in ("ascii", "cp037"):
            ebcdic = enc != "ascii"
            data = b""
            for v in values:
                b = bytearray()
                build(rec, v, ebcdic, b)
                if variable:
                    head = len(b) + (4 if ebcdic else 0)
                    data += head.to_bytes(2, "big") + b"\0\0"
                data += b
            with open(path("want.dat"), "wb") as f:
                f.write(data)
            opts = ["-c", "f.cpy", "-q", "-e", enc, "--sizes", "ibm"]
            if variable:
                opts += ["--recfm", "v" if ebcdic else "gnucobol"]
            if not ebcdic and cobc:
                with open(path("p.cbl"), "w") as f:
                    f.write(program(rec, values, book, variable))
                run(cobc, "-x", "-std=ibm", "-o", "p", "p.cbl")
                run("./p")
                assert read("out.dat") == data, f"GnuCOBOL wrote\n{read('out.dat').hex()}\nexpected\n{data.hex()}"
            got = [json.loads(x, parse_float=D) for x in run(cobdata, "convert", *opts, "want.dat", "-").splitlines()]
            assert plain(got) == want, f"{enc}: cobdata read\n{got}\nexpected\n{want}"
            for ext in ("jsonl", "json", "csv", "parquet", "avro"):
                run(cobdata, "convert", *opts, "want.dat", f"o.{ext}")
                run(cobdata, "convert", *opts, f"o.{ext}", "back.dat")
                assert read("back.dat") == data, f"{enc} {ext}: came back as\n{read('back.dat').hex()}\nexpected\n{data.hex()}"
            if ebcdic:
                for ext, load in READERS.items():
                    got = plain(load(path(f"o.{ext}")))
                    assert got == want, f"{ext} read by another library as\n{got}\nexpected\n{want}"
        return None, skipped
    except AssertionError as e:
        return f"seed {seed} ({tmp}):\n" + "\n".join(book) + f"\n{e}", skipped
    finally:
        if sys.exc_info()[0] is None and not os.environ.get("KEEP"):
            shutil.rmtree(tmp, ignore_errors=True)


READERS = {}
try:
    import pyarrow.parquet
    READERS["parquet"] = lambda p: pyarrow.parquet.read_table(p).to_pylist()
except ImportError:
    pass
try:
    import fastavro

    def _avro(p):
        with open(p, "rb") as f:
            return list(fastavro.reader(f))
    READERS["avro"] = _avro
except ImportError:
    pass


def main():
    a = argparse.ArgumentParser(description=__doc__.splitlines()[0])
    a.add_argument("--seeds", default="1-100")
    a.add_argument("--cobdata", default="target/release/cobdata")
    a.add_argument("--cobc", default=shutil.which("cobc"))
    a.add_argument("--jobs", type=int, default=os.cpu_count())
    a = a.parse_args()
    first, _, last = a.seeds.partition("-")
    seeds = range(int(first), int(last or first) + 1)
    if not a.cobc:
        print("no cobc: comparing with the Python reference only")
    short = bool(a.cobc) and drops_slack(a.cobc)
    failed = left_out = 0
    with concurrent.futures.ProcessPoolExecutor(a.jobs) as pool:
        for bad, skipped in pool.map(one, seeds, *([x] * len(seeds) for x in (os.path.abspath(a.cobdata), a.cobc, short))):
            left_out += skipped
            if bad:
                failed += 1
                if failed <= 5:
                    print(bad + "\n")
    checked = ["GnuCOBOL"] * bool(a.cobc) + [{"parquet": "pyarrow", "avro": "fastavro"}[k] for k in READERS]
    print(f"{len(seeds) - failed} of {len(seeds)} copybooks agree (checked against {', '.join(checked) or 'the Python reference'})")
    if left_out:
        print(f"{left_out} of them not with GnuCOBOL: 3.2 cuts the end off records with SYNC and DEPENDING ON")
    return 1 if failed else 0


if __name__ == "__main__":
    sys.exit(main())
