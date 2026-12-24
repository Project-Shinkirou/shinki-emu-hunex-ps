use crate::invalid;
use std::io;

/// Parse only PSP memory-stick directory metadata. Never use a label as a path.
pub fn save_directory(d: &[u8]) -> io::Result<&str> {
    let bad = || invalid("invalid PARAM.SFO");
    if d.len() < 20 || !d.starts_with(b"\0PSF\x01\x01\0\0") {
        return Err(bad());
    }
    let word = |p| u32::from_le_bytes(d[p..p + 4].try_into().unwrap()) as usize;
    let (keys, values, count) = (word(8), word(12), word(16));
    if keys < 20 || keys > values || values > d.len() || count > (keys - 20) / 16 {
        return Err(bad());
    }
    let mut name = None;
    let mut ms = false;
    for i in 0..count {
        let at = 20 + 16 * i;
        let k = u16::from_le_bytes([d[at], d[at + 1]]) as usize;
        let raw = d[keys..values].get(k..).ok_or_else(bad)?;
        let key = &raw[..raw.iter().position(|&x| x == 0).ok_or_else(bad)?];
        if key != b"CATEGORY" && key != b"SAVEDATA_DIRECTORY" {
            continue;
        }
        let (len, cap, offset) = (word(at + 4), word(at + 8), word(at + 12));
        if d[at + 2..at + 4] != [4, 2] || len > cap {
            return Err(bad());
        }
        let val = d[values..]
            .get(offset..)
            .and_then(|s| s.get(..cap))
            .and_then(|s| s.get(..len))
            .and_then(|s| s.strip_suffix(&[0]))
            .ok_or_else(bad)?;
        if key == b"CATEGORY" {
            if ms || val != b"MS" {
                return Err(bad());
            }
            ms = true;
        } else {
            if name.is_some()
                || val.is_empty()
                || !val
                    .iter()
                    .all(|b| b.is_ascii_alphanumeric() || matches!(b, b'-' | b'_'))
            {
                return Err(bad());
            }
            name = Some(std::str::from_utf8(val).map_err(|_| bad())?);
        }
    }
    name.filter(|_| ms).ok_or_else(bad)
}
#[cfg(test)]
mod tests {
    use super::*;
    #[test]
    fn sfo_bounds() {
        let mut d = b"\0PSF".to_vec();
        for i in [257u32, 52, 80, 2, 0x02040000, 3, 4, 0, 0x02040009, 5, 5, 4] {
            d.extend(i.to_le_bytes())
        }
        d.extend(b"CATEGORY\0SAVEDATA_DIRECTORY\0MS\0\0TEST\0");
        assert_eq!(save_directory(&d).unwrap(), "TEST");
        for i in 0..d.len() {
            assert!(save_directory(&d[..i]).is_err())
        }
        d[4] = 2;
        assert!(save_directory(&d).is_err());
        d[4] = 1;
        d[84] = b'/';
        assert!(save_directory(&d).is_err());
    }
}
