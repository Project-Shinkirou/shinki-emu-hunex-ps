use crate::{Member, invalid};
use knife_core::format::mzp::Mzp;
use std::io;

/// Mashiro standalone SE bank. Offsets and lengths are bytes, unlike HED.
pub fn acx(data: &[u8]) -> io::Result<Vec<Member>> {
    acx_index(data, data.len())
}

/// Read the table alone when the sound bank is backed by a seekable grant.
pub(crate) fn acx_reader(file: &mut (impl io::Read + io::Seek)) -> io::Result<Vec<Member>> {
    let size =
        usize::try_from(file.seek(io::SeekFrom::End(0))?).map_err(|_| invalid("oversized ACX"))?;
    file.rewind()?;
    let mut header = [0; 8];
    file.read_exact(&mut header)?;
    let count = u32::from_be_bytes(header[4..].try_into().unwrap()) as usize;
    if count > 65536 {
        return Err(invalid("invalid ACX count"));
    }
    let mut table = vec![0; (count + 1) * 8];
    table[..8].copy_from_slice(&header);
    file.read_exact(&mut table[8..])?;
    acx_index(&table, size)
}

fn acx_index(data: &[u8], size: usize) -> io::Result<Vec<Member>> {
    let mut rows = data.as_chunks::<8>().0.iter();
    let header = rows.next().ok_or_else(|| invalid("missing ACX header"))?;
    let word = |b: &[u8]| u32::from_be_bytes(b.try_into().unwrap()) as usize;
    let count = word(&header[4..]);
    if word(&header[..4]) != 0 || count == 0 || count > rows.len() || count > 65536 {
        return Err(invalid("invalid ACX count"));
    }
    let mut end = (count + 1) * 8;
    rows.take(count)
        .map(|r| {
            let start = word(&r[..4]);
            let len = word(&r[4..]);
            if start < end || len == 0 || start > size || len > size - start {
                return Err(invalid("invalid ACX extent"));
            }
            end = start + len;
            Ok(Member {
                offset: start as u64,
                length: len as u64,
                allocated: len as u64,
            })
        })
        .collect()
}

/// Raw fixed-width labels. The final label may be a sentinel, not an audio clip.
pub fn labels(data: &[u8], bank: usize) -> io::Result<Vec<&[u8]>> {
    let m = Mzp::new(data).map_err(|_| invalid("invalid name bank"))?;
    let d = m.get(bank).ok_or_else(|| invalid("missing label table"))?;
    let (rows, tail) = d.as_chunks::<32>();
    if !tail.is_empty() {
        return Err(invalid("partial label"));
    }
    Ok(rows
        .iter()
        .map(|r| r.split(|&b| b == 0).next().unwrap_or_default())
        .collect())
}
#[cfg(test)]
mod tests {
    use super::*;
    #[test]
    fn extents() {
        let mut d = [0u32, 1, 16, 2]
            .into_iter()
            .flat_map(u32::to_be_bytes)
            .collect::<Vec<_>>();
        d.extend([1, 2]);
        assert_eq!(acx(&d).unwrap()[0].length, 2);
        let mut reader = io::Cursor::new(&d);
        assert_eq!(acx_reader(&mut reader).unwrap(), acx(&d).unwrap());
        assert_eq!(reader.position(), 16);
        for i in 0..d.len() {
            assert!(acx(&d[..i]).is_err())
        }
        d[11] = 15;
        assert!(acx(&d).is_err());
    }
}
