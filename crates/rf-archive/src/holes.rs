//! Files with holes in a pax tar: what `tar --format=posix -S` writes, and `bsdtar` without being asked, for any file that
//! has holes.
//!
//! The tar crate fills the holes of GNU's own kind of entry (type `S`). In a pax tar such a file is an ordinary entry with only its
//! pieces in it, and records beside it say its name, its size and where the pieces belong. Read as an ordinary file it came out as its
//! pieces stuck together, or as a list of numbers named `GNUSparseFile.0/disk.img`, without a word.
//!
//! There are three versions of the records (the "Sparse Formats" appendix of the GNU tar manual). 0.0 repeats an offset and a length for
//! every piece, 0.1 has them all in one record, and 1.0 keeps them in the entry itself, before the pieces.

use std::borrow::Cow;
use std::io::{self, Read};
use std::ops::Deref;

/// The most pieces of one file: they are kept in memory, and a crafted archive could go on listing them.
const MOST: usize = 1 << 22;

/// The unit a tar is written in. The list of version 1.0 is filled up to it.
const BLOCK: usize = 512;

/// A tar entry whose name, size and bytes are those of the file that was packed. Everything else is the tar crate's entry.
pub(crate) struct Entry<'a, R: Read> {
    entry: tar::Entry<'a, R>,
    holes: Option<Holes>,
}

struct Holes {
    name: Option<Vec<u8>>,
    size: u64,
    /// Where each piece goes and its length, in the order of the file. `None` until the list in the entry is read (version 1.0).
    pieces: Option<Vec<(u64, u64)>>,
    /// The piece being read, and how much of the file is out.
    piece: usize,
    at: u64,
}

fn damaged() -> io::Error {
    io::Error::new(io::ErrorKind::InvalidData, "damaged list of the pieces of a sparse file")
}

fn push_number(list: &mut Vec<u64>, n: u64) -> io::Result<()> {
    if list.len() >= MOST * 2 {
        return Err(damaged());
    }
    list.push(n);
    Ok(())
}

fn number(digits: &[u8]) -> io::Result<u64> {
    let ok = !digits.is_empty() && digits.iter().all(u8::is_ascii_digit);
    std::str::from_utf8(digits).ok().filter(|_| ok).and_then(|s| s.parse().ok()).ok_or_else(damaged)
}

/// Pairs the numbers up. The pieces have to follow one another inside the file and be as long together as what the entry holds.
fn paired(numbers: &[u64], size: u64, held: u64) -> io::Result<Vec<(u64, u64)>> {
    let (pairs, []) = numbers.as_chunks::<2>() else { return Err(damaged()) };
    let (mut end, mut sum) = (0u64, 0u64);
    for &[at, len] in pairs {
        if at < end {
            return Err(damaged());
        }
        end = at.checked_add(len).filter(|end| *end <= size).ok_or_else(damaged)?;
        sum += len; // (no more than `end`)
    }
    if sum != held {
        return Err(damaged());
    }
    Ok(pairs.iter().map(|&[at, len]| (at, len)).collect())
}

impl<'a, R: Read> Entry<'a, R> {
    pub(crate) fn new(mut entry: tar::Entry<'a, R>) -> io::Result<Self> {
        let holes = if entry.header().entry_type().is_file() { Holes::of(&mut entry)? } else { None };
        Ok(Entry { entry, holes })
    }

    pub(crate) fn path_bytes(&self) -> Cow<'_, [u8]> {
        match self.holes.as_ref().and_then(|h| h.name.as_deref()) {
            Some(name) => Cow::Borrowed(name),
            None => self.entry.path_bytes(),
        }
    }

    /// The entry as the archive holds it: its pieces, not the file.
    pub(crate) fn raw(&mut self) -> &mut tar::Entry<'a, R> {
        &mut self.entry
    }

    pub(crate) fn size(&self) -> u64 {
        self.holes.as_ref().map_or_else(|| self.entry.size(), |h| h.size)
    }
}

impl<'a, R: Read> Deref for Entry<'a, R> {
    type Target = tar::Entry<'a, R>;

    fn deref(&self) -> &Self::Target {
        &self.entry
    }
}

impl Holes {
    /// What the records beside `entry` say, `None` for a file without holes.
    fn of<R: Read>(entry: &mut tar::Entry<'_, R>) -> io::Result<Option<Holes>> {
        let held = entry.size();
        let Some(records) = entry.pax_extensions()? else { return Ok(None) };
        let (mut name, mut size, mut list, mut inside) = (None, None, None, false);
        for r in records {
            let r = r?;
            let v = r.value_bytes();
            match r.key_bytes() {
                b"GNU.sparse.major" => inside = number(v)? == 1,
                b"GNU.sparse.name" => name = Some(v.to_vec()),
                b"GNU.sparse.size" | b"GNU.sparse.realsize" => size = Some(number(v)?),
                b"GNU.sparse.map" => {
                    let mut numbers = Vec::new();
                    for n in v.split(|b| *b == b',').filter(|n| !n.is_empty()) {
                        push_number(&mut numbers, number(n)?)?;
                    }
                    list = Some(numbers);
                }
                b"GNU.sparse.offset" | b"GNU.sparse.numbytes" => push_number(list.get_or_insert_default(), number(v)?)?,
                _ => {}
            }
        }
        let Some(size) = size else { return Ok(None) };
        let pieces = match list {
            _ if inside => None,
            Some(list) => Some(paired(&list, size, held)?),
            // (a file that is one hole has no piece)
            None if held == 0 => Some(Vec::new()),
            None => return Err(damaged()),
        };
        Ok(Some(Holes { name, size, pieces, piece: 0, at: 0 }))
    }

    /// The list at the start of the entry (version 1.0): how many pieces, then two numbers for each, a line each.
    fn listed(&self, entry: &mut impl Read, held: u64) -> io::Result<Vec<(u64, u64)>> {
        let (mut numbers, mut line, mut wanted, mut read) = (Vec::new(), Vec::new(), None, 0u64);
        while wanted != Some(numbers.len()) {
            let mut block = [0u8; BLOCK];
            entry.read_exact(&mut block)?;
            read += BLOCK as u64;
            for b in block {
                if wanted == Some(numbers.len()) {
                    break;
                }
                if b != b'\n' {
                    // (20 digits are the longest number that fits)
                    if line.len() == 20 {
                        return Err(damaged());
                    }
                    line.push(b);
                    continue;
                }
                let n = number(&line)?;
                line.clear();
                match wanted {
                    None => wanted = Some(usize::try_from(n).ok().filter(|n| *n <= MOST).ok_or_else(damaged)? * 2),
                    Some(_) => numbers.push(n),
                }
            }
        }
        paired(&numbers, self.size, held.checked_sub(read).ok_or_else(damaged)?)
    }
}

impl<R: Read> Read for Entry<'_, R> {
    fn read(&mut self, buf: &mut [u8]) -> io::Result<usize> {
        let Some(h) = &mut self.holes else { return self.entry.read(buf) };
        if h.pieces.is_none() {
            let held = self.entry.size();
            h.pieces = Some(h.listed(&mut self.entry, held)?);
        }
        let pieces = h.pieces.as_deref().unwrap_or_default();
        while pieces.get(h.piece).is_some_and(|(at, len)| at + len <= h.at) {
            h.piece += 1;
        }
        let (from, to) = pieces.get(h.piece).map_or((h.size, h.size), |(at, len)| (*at, at + len));
        let hole = h.at < from;
        let left = if hole { from } else { to } - h.at;
        let n = usize::try_from(left).unwrap_or(usize::MAX).min(buf.len());
        let n = if hole {
            buf[..n].fill(0);
            n
        } else {
            let got = self.entry.read(&mut buf[..n])?;
            if got == 0 && n > 0 {
                return Err(io::ErrorKind::UnexpectedEof.into());
            }
            got
        };
        h.at += n as u64;
        Ok(n)
    }
}

#[cfg(test)]
mod tests {
    use super::{MOST, push_number};

    #[test]
    fn a_sparse_piece_list_stops_at_the_cap() {
        let mut list = vec![0; MOST * 2 - 1];
        assert!(push_number(&mut list, 1).is_ok());
        assert!(push_number(&mut list, 1).is_err());
        assert_eq!(list.len(), MOST * 2);
    }
}
