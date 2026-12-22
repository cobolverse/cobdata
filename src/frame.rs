//! Where one record ends and the next begins.

use crate::layout::Layout;
use crate::{err, Error, Result};
use std::io::{Read, Write};

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Recfm {
    /// Every record the same length (RECFM=F, FB).
    Fixed,
    /// A 4-byte record descriptor word (RDW) before each record (RECFM=V, with the RDWs kept).
    V,
    /// Blocks of those, each with a block descriptor word (RECFM=VB, VBS).
    Vb,
    /// Records of varying length with nothing between them; the copybook says how long each is.
    Odo,
    /// Lines of text.
    Text,
    /// GnuCOBOL's variable sequential files: a 2-byte length and 2 zero bytes.
    Gnu,
}

impl Recfm {
    pub fn named(name: &str) -> Result<Recfm> {
        Ok(match name.to_ascii_lowercase().as_str() {
            "f" | "fb" | "fixed" => Recfm::Fixed,
            "v" | "rdw" => Recfm::V,
            "vb" | "vbs" => Recfm::Vb,
            "odo" => Recfm::Odo,
            "text" => Recfm::Text,
            "gnucobol" => Recfm::Gnu,
            _ => return err!("unknown --recfm {name:?}; use f, v, vb, odo, text or gnucobol"),
        })
    }
}

#[derive(Debug, Clone, Copy)]
pub struct Framing {
    pub recfm: Recfm,
    /// Length of a fixed record; the layout's length if None.
    pub lrecl: Option<usize>,
    /// Largest block to write, for VB.
    pub blksize: usize,
}

impl Default for Framing {
    fn default() -> Self {
        Framing { recfm: Recfm::Fixed, lrecl: None, blksize: 27998 }
    }
}

impl Framing {
    /// Check it against the layout, and return the fixed record length.
    fn length(&self, l: &Layout) -> Result<usize> {
        let max = l.max_len();
        match self.lrecl {
            Some(n) if n < max && self.recfm == Recfm::Fixed => err!("--lrecl {n} is shorter than the record, {max} bytes"),
            Some(n) => Ok(n),
            None if self.recfm == Recfm::Fixed && l.is_variable() => {
                err!("the record varies in length (OCCURS DEPENDING ON), so say how the file marks records: --recfm v, vb or odo; or --odo-fixed if the table always takes its full size")
            }
            None => Ok(max),
        }
    }
}

pub struct Reader<'a, R: Read> {
    src: R,
    l: &'a Layout,
    recfm: Recfm,
    lrecl: usize,
    /// Bytes read and not used yet: `buf[at..]`.
    buf: Vec<u8>,
    at: usize,
    eof: bool,
    /// Bytes left in the current block.
    block: usize,
    /// Offset in the file of the next byte.
    pub offset: u64,
}

impl<'a, R: Read> Reader<'a, R> {
    pub fn new(src: R, l: &'a Layout, f: &Framing) -> Result<Self> {
        let lrecl = f.length(l)?;
        Ok(Reader { src, l, recfm: f.recfm, lrecl, buf: vec![], at: 0, eof: false, block: 0, offset: 0 })
    }

    /// Have `n` bytes ready if the file does; how many there are.
    fn fill(&mut self, n: usize) -> Result<usize> {
        if self.buf.len() - self.at < n && !self.eof {
            self.buf.drain(..self.at);
            self.at = 0;
            let want = n.max(1 << 18) - self.buf.len();
            let got = (&mut self.src).take(want as u64).read_to_end(&mut self.buf)?;
            self.eof = got < want;
        }
        Ok(self.buf.len() - self.at)
    }

    fn take(&mut self, n: usize) -> &[u8] {
        let from = self.at;
        self.at += n;
        self.offset += n as u64;
        &self.buf[from..from + n]
    }

    /// The next record's bytes, or None at the end.
    pub fn record(&mut self) -> Result<Option<Vec<u8>>> {
        let start = self.offset;
        let cut = |have: usize, need: usize| -> Result<Option<Vec<u8>>> {
            err!("the file ends in the middle of a record: at offset {start} there are {have} bytes, and the record takes {need}")
        };
        match self.recfm {
            Recfm::Fixed => {
                let n = self.lrecl;
                match self.fill(n)? {
                    0 => Ok(None),
                    have if have < n => cut(have, n),
                    _ => Ok(Some(self.take(n).to_vec())),
                }
            }
            Recfm::Gnu => {
                match self.fill(4)? {
                    0 => return Ok(None),
                    have if have < 4 => return cut(have, 4),
                    _ => {}
                }
                let h = self.take(4);
                let n = u16::from_be_bytes([h[0], h[1]]) as usize;
                match self.fill(n)? {
                    have if have < n => cut(have, n),
                    _ => Ok(Some(self.take(n).to_vec())),
                }
            }
            Recfm::Odo => {
                let have = self.fill(self.l.max_len())?;
                if have == 0 {
                    return Ok(None);
                }
                let n = self.l.measure(&self.buf[self.at..])?;
                if have < n {
                    return cut(have, n);
                }
                Ok(Some(self.take(n).to_vec()))
            }
            Recfm::Text => {
                let ebcdic = self.l.options.encoding.ebcdic;
                let mut want = self.lrecl + 2;
                loop {
                    let have = self.fill(want)?;
                    if have == 0 {
                        return Ok(None);
                    }
                    let line = &self.buf[self.at..];
                    // z/OS Unix ends lines with NL (15), a file translated to EBCDIC with LF (25)
                    let end = line.iter().position(|b| if ebcdic { matches!(b, 0x15 | 0x25) } else { *b == b'\n' });
                    let (n, skip) = match end {
                        Some(n) => (n, 1),
                        None if self.eof => (have, 0),
                        None => {
                            want = have * 2;
                            continue;
                        }
                    };
                    let mut rec = self.take(n + skip)[..n].to_vec();
                    if rec.last() == Some(&b'\r') {
                        rec.pop();
                    }
                    // a text editor drops the spaces at the end of a line
                    if rec.len() < self.l.max_len() {
                        rec.resize(self.l.max_len(), self.l.options.encoding.space());
                    }
                    return Ok(Some(rec));
                }
            }
            Recfm::V | Recfm::Vb => {
                let mut rec: Option<Vec<u8>> = None;
                loop {
                    if self.recfm == Recfm::Vb && self.block == 0 {
                        match self.fill(4)? {
                            0 if rec.is_none() => return Ok(None),
                            have if have < 4 => return cut(have, 4),
                            _ => {}
                        }
                        let at = self.offset;
                        let h: [u8; 4] = self.take(4).try_into().map_err(|_| Error("short read".into()))?;
                        // the top bit marks an extended block, with a 31-bit length
                        let n = if h[0] & 0x80 != 0 { u32::from_be_bytes(h) as usize & 0x7fff_ffff } else { u16::from_be_bytes([h[0], h[1]]) as usize };
                        if !(8..1 << 24).contains(&n) || (h[0] & 0x80 == 0 && (h[2], h[3]) != (0, 0)) {
                            return err!("offset {at}: {} is not a block descriptor word; is this --recfm v, or a file whose RDWs were removed in transfer?", crate::value::to_hex(&h));
                        }
                        self.block = n - 4;
                    }
                    match self.fill(4)? {
                        0 if rec.is_none() && self.recfm == Recfm::V => return Ok(None),
                        have if have < 4 => return cut(have, 4),
                        _ => {}
                    }
                    let at = self.offset;
                    let h = self.take(4).to_vec();
                    let n = u16::from_be_bytes([h[0], h[1]]) as usize;
                    if n < 4 || h[2] > 3 || h[3] != 0 {
                        return err!("offset {at}: {} is not a record descriptor word; was the file transferred with its RDWs?", crate::value::to_hex(&h));
                    }
                    if self.recfm == Recfm::Vb {
                        if n > self.block {
                            return err!("offset {at}: a record of {n} bytes doesn't fit the {} left in its block", self.block);
                        }
                        self.block -= n;
                    }
                    let have = self.fill(n - 4)?;
                    if have < n - 4 {
                        return cut(have, n - 4);
                    }
                    let piece = self.take(n - 4);
                    // spanned records: 0 whole, 1 first piece, 3 middle, 2 last
                    match (h[2], &mut rec) {
                        (0, None) => return Ok(Some(piece.to_vec())),
                        (1, None) => rec = Some(piece.to_vec()),
                        (3, Some(r)) => r.extend_from_slice(piece),
                        (2, Some(r)) => {
                            r.extend_from_slice(piece);
                            return Ok(rec);
                        }
                        _ => return err!("offset {at}: a piece of a spanned record is out of order"),
                    }
                }
            }
        }
    }
}

pub struct Writer<W: Write> {
    out: W,
    recfm: Recfm,
    lrecl: usize,
    blksize: usize,
    space: u8,
    newline: u8,
    block: Vec<u8>,
}

impl<W: Write> Writer<W> {
    pub fn new(out: W, l: &Layout, f: &Framing) -> Result<Self> {
        let page = &l.options.encoding;
        Ok(Writer {
            out,
            recfm: f.recfm,
            lrecl: f.length(l)?,
            blksize: f.blksize.min(32760),
            space: page.space(),
            newline: if page.ebcdic { 0x15 } else { b'\n' },
            block: vec![],
        })
    }

    pub fn write(&mut self, rec: &[u8]) -> Result<()> {
        let rdw = |n: usize| -> Result<[u8; 4]> {
            if n > 32756 {
                return err!("a record of {n} bytes is longer than an RDW can say (32756)");
            }
            let b = (n as u16).to_be_bytes();
            Ok([b[0], b[1], 0, 0])
        };
        match self.recfm {
            Recfm::Fixed => {
                self.out.write_all(rec)?;
                self.out.write_all(&vec![self.space; self.lrecl - rec.len()])?;
            }
            Recfm::Odo => self.out.write_all(rec)?,
            Recfm::Text => {
                if rec.iter().any(|b| matches!(b, 0x0a) && self.newline == b'\n' || matches!(b, 0x15 | 0x25) && self.newline == 0x15) {
                    return err!("a field holds a line end byte, so this record can't be a line of text");
                }
                let end = rec.iter().rposition(|b| *b != self.space).map_or(0, |i| i + 1);
                self.out.write_all(&rec[..end])?;
                self.out.write_all(&[self.newline])?;
            }
            Recfm::Gnu => {
                self.out.write_all(&rdw(rec.len())?)?;
                self.out.write_all(rec)?;
            }
            Recfm::V => {
                self.out.write_all(&rdw(rec.len() + 4)?)?;
                self.out.write_all(rec)?;
            }
            Recfm::Vb => {
                let need = rec.len() + 4;
                if need + 4 > self.blksize {
                    return err!("a record of {} bytes doesn't fit a block of {}; use a larger --blksize", rec.len(), self.blksize);
                }
                if self.block.len() + need + 4 > self.blksize {
                    self.flush_block()?;
                }
                self.block.extend(rdw(need)?);
                self.block.extend(rec);
            }
        }
        Ok(())
    }

    fn flush_block(&mut self) -> Result<()> {
        if !self.block.is_empty() {
            let n = (self.block.len() as u16 + 4).to_be_bytes();
            self.out.write_all(&[n[0], n[1], 0, 0])?;
            self.out.write_all(&self.block)?;
            self.block.clear();
        }
        Ok(())
    }

    pub fn finish(mut self) -> Result<W> {
        self.flush_block()?;
        self.out.flush()?;
        Ok(self.out)
    }
}
