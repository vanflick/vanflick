//! The seek index of a fragmented MP4, in the form GStreamer's demuxer reads.
//!
//! YouTube serves H.264, AV1 and AAC as fragmented MP4 with its index at the front (`sidx`). qtdemux uses `sidx` for the
//! length only: fed by pushes it ignores every seek in such a file, and pulling it finds a fragment by reading the
//! header of each one before it, unless the file ends in a random access box (`mfra`), which YouTube's do not. So this
//! makes that box from `sidx`, and ring.rs hands it over when qtdemux looks for it at the end of the file.

fn u32_at(b: &[u8], at: usize) -> Option<u32> {
    Some(u32::from_be_bytes(b.get(at..at + 4)?.try_into().ok()?))
}
fn u64_at(b: &[u8], at: usize) -> Option<u64> {
    Some(u64::from_be_bytes(b.get(at..at + 8)?.try_into().ok()?))
}

/// The box at the start of `b`: its type, the length of its header and its whole length.
pub fn header(b: &[u8]) -> Option<([u8; 4], u64, u64)> {
    let kind = b.get(4..8)?.try_into().ok()?;
    match u32_at(b, 0)? {
        1 => Some((kind, 16, u64_at(b, 8)?)),
        n if n >= 8 => Some((kind, 8, n.into())),
        _ => None, // to the end of the file, or broken
    }
}

/// The content of the first box `path` leads to inside `b` (a box's content).
fn find<'a>(mut b: &'a [u8], path: &[&[u8; 4]]) -> Option<&'a [u8]> {
    let Some((first, rest)) = path.split_first() else { return Some(b) };
    loop {
        let (kind, head, len) = header(b)?;
        let len = usize::try_from(len).ok()?;
        if kind == **first {
            return find(b.get(head as usize..len)?, rest);
        }
        b = b.get(len..)?;
    }
}

/// The number of the first track and the units its times are in, from `moov` (whole box).
fn track(moov: &[u8]) -> Option<(u32, u32)> {
    let trak = find(moov, &[b"moov", b"trak"])?;
    let wide = |b: &[u8]| b.first() == Some(&1); // version 1 has 64-bit times
    let tkhd = find(trak, &[b"tkhd"])?;
    let mdhd = find(trak, &[b"mdia", b"mdhd"])?;
    let id = u32_at(tkhd, if wide(tkhd) { 20 } else { 12 })?;
    let scale = u32_at(mdhd, if wide(mdhd) { 20 } else { 12 })?;
    (scale > 0).then_some((id, scale))
}

/// Where each fragment starts: (time in the index's units, byte), and those units. `at`: where `sidx` (whole box) is.
fn fragments(sidx: &[u8], at: u64) -> Option<(Vec<(u64, u64)>, u32)> {
    let (kind, head, len) = header(sidx)?;
    if &kind != b"sidx" {
        return None;
    }
    let b = sidx.get(head as usize..)?;
    let scale = u32_at(b, 8).filter(|s| *s > 0)?;
    let (mut time, first, mut p) = match b.first()? {
        0 => (u32_at(b, 12)?.into(), u64::from(u32_at(b, 16)?), 20),
        _ => (u64_at(b, 12)?, u64_at(b, 20)?, 28),
    };
    let count = u32_at(b, p)? & 0xffff;
    p += 4;
    let mut byte = at.checked_add(len)?.checked_add(first)?;
    let mut out = Vec::with_capacity(count as usize);
    for _ in 0..count {
        let size = u32_at(b, p)?;
        if size >> 31 == 1 {
            return None; // an index of indexes: none was seen, and its times would be too coarse
        }
        out.push((time, byte));
        time = time.checked_add(u32_at(b, p + 4)?.into())?;
        byte = byte.checked_add(size.into())?;
        p += 12;
    }
    (!out.is_empty()).then_some((out, scale))
}

/// A file's index.
pub struct Index {
    /// The random access box (`mfra`).
    pub boxed: Vec<u8>,
    /// Where each fragment starts: seconds, and byte.
    pub fragments: Vec<(f64, u64)>,
}

/// The index for a file whose first track is described by `moov` and indexed by `sidx`, which starts
/// at byte `sidx_at`. None when either cannot be read.
pub fn random_access(moov: &[u8], sidx: &[u8], sidx_at: u64) -> Option<Index> {
    let (id, track_scale) = track(moov)?;
    let (list, scale) = fragments(sidx, sidx_at)?;
    let tfra_len = 24 + list.len() * 19;
    let len = (8 + tfra_len + 16) as u32;
    let mut b = Vec::with_capacity(len as usize);
    let word = |b: &mut Vec<u8>, n: u32| b.extend(n.to_be_bytes());
    word(&mut b, len);
    b.extend(b"mfra");
    word(&mut b, tfra_len as u32);
    b.extend(b"tfra");
    word(&mut b, 1 << 24); // version 1: 64-bit times and places
    word(&mut b, id);
    word(&mut b, 0); // one byte each for the numbers of the traf, trun and sample
    word(&mut b, list.len() as u32);
    let fragments = list.iter().map(|(t, b)| (*t as f64 / f64::from(scale), *b)).collect();
    for (time, byte) in list {
        let time = u128::from(time) * u128::from(track_scale) / u128::from(scale);
        b.extend((time as u64).to_be_bytes());
        b.extend(byte.to_be_bytes());
        b.extend([1, 1, 1]);
    }
    word(&mut b, 16);
    b.extend(b"mfro");
    word(&mut b, 0);
    word(&mut b, len);
    Some(Index { boxed: b, fragments })
}

#[cfg(test)]
mod tests {
    use super::*;

    fn boxed(kind: &[u8; 4], content: &[u8]) -> Vec<u8> {
        let mut b = ((content.len() + 8) as u32).to_be_bytes().to_vec();
        b.extend(kind);
        b.extend(content);
        b
    }
    fn words(w: &[u32]) -> Vec<u8> {
        w.iter().flat_map(|n| n.to_be_bytes()).collect()
    }
    fn moov(track_scale: u32) -> Vec<u8> {
        let tkhd = boxed(b"tkhd", &words(&[0, 0, 0, 7, 0]));
        let mdia = boxed(b"mdia", &boxed(b"mdhd", &words(&[0, 0, 0, track_scale, 0])));
        let trak = boxed(b"trak", &[tkhd, mdia].concat());
        boxed(b"moov", &[boxed(b"mvhd", &[0; 100]), trak].concat())
    }
    /// Three fragments of 5 s, of 1000, 2000 and 3000 bytes.
    fn sidx(flag: u32) -> Vec<u8> {
        let refs = [1000 | flag, 450_000, 0, 2000, 450_000, 0, 3000, 450_000, 0];
        boxed(b"sidx", &[words(&[0, 1, 90_000, 0, 0, 3]), words(&refs)].concat())
    }

    #[test]
    fn lists_where_each_fragment_starts() {
        let s = sidx(0);
        let i = random_access(&moov(15_360), &s, 800).unwrap();
        let m = i.boxed;
        assert_eq!(header(&m), Some((*b"mfra", 8, m.len() as u64)));
        // qtdemux reads the last 16 bytes first, which say how long the whole box is.
        assert_eq!(&m[m.len() - 12..m.len() - 8], b"mfro");
        assert_eq!(u32_at(&m, m.len() - 4), Some(m.len() as u32));
        let tfra = find(&m, &[b"mfra", b"tfra"]).unwrap();
        assert_eq!(
            (u32_at(tfra, 4), u32_at(tfra, 12)),
            (Some(7), Some(3)),
            "the track, and three entries"
        );
        let entry = |n: usize| (u64_at(tfra, 16 + n * 19).unwrap(), u64_at(tfra, 24 + n * 19).unwrap());
        let first = 800 + s.len() as u64;
        assert_eq!(i.fragments[1], (5.0, first + 1000));
        // In the track's own units, 15360 a second.
        assert_eq!(
            [entry(0), entry(1), entry(2)],
            [(0, first), (76_800, first + 1000), (153_600, first + 3000)]
        );
    }

    #[test]
    fn what_cannot_be_read_gives_none() {
        let (m, s) = (moov(1000), sidx(0));
        assert!(random_access(&m, &s, 0).is_some());
        assert!(random_access(&m, &sidx(1 << 31), 0).is_none(), "an index of indexes");
        assert!(random_access(&m, &s[..40], 0).is_none(), "cut short");
        assert!(random_access(&m[..60], &s, 0).is_none());
        assert!(random_access(&s, &m, 0).is_none());
        assert!(random_access(&[], &[], 0).is_none());
    }
}
