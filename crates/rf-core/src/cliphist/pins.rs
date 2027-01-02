//! The pinned entries as bytes, for the file that brings them back at the next start (discussion 5037). Pure: the Windows side
//! (`rf-win::cliphist::pins`) encrypts these bytes and owns the file. Only pinned entries are ever written; the rest stays in memory.
//!
//! The form: [`MAGIC`], then for each entry its time (u64), its kind (u8), the number of its parts (u32) and each part as its length
//! (u32) and its bytes. Numbers are little-endian. Files have a part for each path, the other kinds have one.

use std::path::PathBuf;

use super::store::{Kept, Store};

/// The last byte is the form's version: a file of another one is not read.
const MAGIC: &[u8] = b"rfpins\x01";

/// The store's pinned entries, newest first, or `None` when nothing is pinned.
pub fn encode(store: &Store) -> Option<Vec<u8>> {
    // size the buffer once: a pinned picture can be megabytes, and growing to it copies it again and again
    let capacity = MAGIC.len()
        + store
            .entries()
            .filter(|e| e.pinned)
            .map(|e| {
                13 + match &e.kept {
                    Kept::Text(s) => 4 + s.len(),
                    Kept::Files { paths, .. } => paths.iter().map(|p| 4 + p.as_os_str().len()).sum(),
                    Kept::Image { png_or_dib, .. } => 4 + png_or_dib.len(),
                }
            })
            .sum::<usize>();
    let mut out = Vec::with_capacity(capacity);
    out.extend_from_slice(MAGIC);
    for e in store.entries().filter(|e| e.pinned) {
        let (kind, parts): (u8, Vec<&[u8]>) = match &e.kept {
            Kept::Text(s) => (0, vec![s.as_bytes()]),
            Kept::Files { paths, move_ } => {
                // (a name that is not valid Unicode has no bytes to write here: that entry lasts until rustyfiles closes, as before)
                let Some(names) = paths.iter().map(|p| p.to_str().map(str::as_bytes)).collect::<Option<Vec<_>>>() else { continue };
                (if *move_ { 2 } else { 1 }, names)
            }
            Kept::Image { png_or_dib, is_png } => (if *is_png { 3 } else { 4 }, vec![png_or_dib.as_slice()]),
        };
        out.extend_from_slice(&e.at_ms.to_le_bytes());
        out.push(kind);
        out.extend_from_slice(&(parts.len() as u32).to_le_bytes());
        for part in parts {
            out.extend_from_slice(&(part.len() as u32).to_le_bytes());
            out.extend_from_slice(part);
        }
    }
    (out.len() > MAGIC.len()).then_some(out)
}

/// What [`encode`] wrote, in its order. `None`: another form, or damaged (then nothing of it is used).
pub fn decode(bytes: &[u8]) -> Option<Vec<(Kept, u64)>> {
    let mut rest = bytes.strip_prefix(MAGIC)?;
    let mut out = Vec::new();
    while !rest.is_empty() {
        let at_ms = u64::from_le_bytes(take(&mut rest, 8)?.try_into().ok()?);
        let kind = take(&mut rest, 1)?[0];
        let count = number(&mut rest)?;
        let mut parts = Vec::new();
        for _ in 0..count {
            let len = number(&mut rest)?;
            parts.push(take(&mut rest, len)?);
        }
        let kept = match (kind, parts.as_slice()) {
            (0, [text]) => Kept::Text(std::str::from_utf8(text).ok()?.to_string()),
            (1 | 2, names) => Kept::Files {
                paths: names.iter().map(|n| std::str::from_utf8(n).ok().map(PathBuf::from)).collect::<Option<_>>()?,
                move_: kind == 2,
            },
            (3 | 4, [picture]) => Kept::Image { png_or_dib: picture.to_vec(), is_png: kind == 3 },
            _ => return None,
        };
        out.push((kept, at_ms));
    }
    Some(out)
}

fn take<'a>(rest: &mut &'a [u8], n: usize) -> Option<&'a [u8]> {
    let (head, tail) = rest.split_at_checked(n)?;
    *rest = tail;
    Some(head)
}

fn number(rest: &mut &[u8]) -> Option<usize> {
    Some(u32::from_le_bytes(take(rest, 4)?.try_into().ok()?) as usize)
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::cliphist::Limits;

    fn filled() -> Store {
        let mut s = Store::new(Limits::default());
        for (i, kept) in [
            Kept::Text("şifre değil\r\nsecond line".into()),
            Kept::Files { paths: vec![PathBuf::from("C:\\a.txt"), PathBuf::from("C:\\ملف.txt")], move_: true },
            Kept::Image { png_or_dib: vec![0, 1, 2, 255], is_png: true },
            Kept::Image { png_or_dib: vec![40, 0, 0], is_png: false },
        ].into_iter().enumerate() {
            let id = s.add(kept, i as u64 + 10).unwrap();
            s.toggle_pin(id);
        }
        s.add(Kept::Text("never pinned".into()), 20);
        s
    }

    #[test]
    fn pinned_entries_come_back_pinned_and_in_order_and_the_rest_is_not_written() {
        let s = filled();
        let bytes = encode(&s).unwrap();
        assert!(!bytes.windows(12).any(|w| w == b"never pinned"), "an entry that is not pinned must never reach the file");
        let mut back = Store::new(Limits::default());
        back.restore_pinned(decode(&bytes).unwrap());
        let of = |s: &Store| s.entries().filter(|e| e.pinned).map(|e| (e.kept.clone(), e.at_ms)).collect::<Vec<_>>();
        assert_eq!(of(&back), of(&s));
        assert_eq!(back.len(), 4);
    }

    #[test]
    fn nothing_pinned_is_no_file() {
        let mut s = Store::new(Limits::default());
        s.add(Kept::Text("a".into()), 1);
        assert_eq!(encode(&s), None);
    }

    #[test]
    fn a_cut_or_foreign_file_is_refused_and_never_panics() {
        let bytes = encode(&filled()).unwrap();
        // (a cut at the end of an entry leaves a shorter list that is whole: those lengths are the only ones that read)
        let whole = (0..bytes.len()).filter(|&n| decode(&bytes[..n]).is_some()).count();
        assert_eq!(whole, 4, "after the head and after each of the first three entries");
        assert!(decode(b"").is_none());
        assert!(decode(b"rfpins\x02").is_none(), "another version");
        let mut huge = MAGIC.to_vec();
        huge.extend_from_slice(&[0; 9]);
        huge.extend_from_slice(&[0xFF; 8]);
        assert!(decode(&huge).is_none(), "a length past the end");
    }
}
