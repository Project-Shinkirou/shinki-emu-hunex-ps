use crate::invalid;
use std::{
    fs,
    io::{self, Read},
    path::Path,
};

/// Parse only PSP memory-stick directory metadata. Never use a label as a path.
pub fn save_directory(d: &[u8]) -> io::Result<&str> {
    text_field(d, b"MS", b"SAVEDATA_DIRECTORY")?.ok_or_else(|| invalid("missing save directory"))
}

pub(crate) fn disc_code(id: &str) -> bool {
    let id = id.as_bytes();
    id.len() == 9
        && id[..4].iter().all(u8::is_ascii_uppercase)
        && id[4..].iter().all(u8::is_ascii_digit)
}

pub(crate) fn game_id(root: &Path, scripts: u32) -> io::Result<String> {
    // Use the game's metadata, never an installation or memory-stick SFO.
    let mut candidates = [Some(root), None];
    if root
        .file_name()
        .is_some_and(|s| s.eq_ignore_ascii_case("USRDIR"))
    {
        candidates = [root.parent(), Some(root)];
    }
    for dir in candidates.into_iter().flatten() {
        let path = dir.join("PARAM.SFO");
        let meta = match path.symlink_metadata() {
            Ok(meta) => meta,
            Err(e) if e.kind() == io::ErrorKind::NotFound => continue,
            Err(e) => return Err(e),
        };
        if !meta.is_file() || meta.len() > 65536 {
            return Err(invalid("invalid disc metadata"));
        }
        let mut data = Vec::with_capacity(meta.len() as usize);
        fs::File::open(path)?.take(65537).read_to_end(&mut data)?;
        if data.len() != meta.len() as usize {
            return Err(invalid("disc metadata changed"));
        }
        if let Some(id) = text_field(&data, b"UG", b"DISC_ID")? {
            if !disc_code(id) {
                return Err(invalid("invalid PSP disc ID"));
            }
            return Ok(id.to_owned());
        }
    }
    Ok(format!("HXPS-{scripts:08X}"))
}

fn text_field<'a>(d: &'a [u8], category: &[u8], field: &[u8]) -> io::Result<Option<&'a str>> {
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
    let mut found_category = false;
    for i in 0..count {
        let at = 20 + 16 * i;
        let k = u16::from_le_bytes([d[at], d[at + 1]]) as usize;
        let raw = d[keys..values].get(k..).ok_or_else(bad)?;
        let key = &raw[..raw.iter().position(|&x| x == 0).ok_or_else(bad)?];
        if key != b"CATEGORY" && key != field {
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
            if found_category || val != category {
                return Err(bad());
            }
            found_category = true;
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
    if !found_category {
        return Err(bad());
    }
    Ok(name)
}
#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn identity_uses_disc_metadata_or_stable_script_fingerprint() -> io::Result<()> {
        let temp = tempfile::tempdir()?;
        let root = temp.path().join("USRDIR");
        fs::create_dir(&root)?;
        assert_eq!(game_id(&root, 42)?, "HXPS-0000002A");
        assert_ne!(game_id(&root, 42)?, game_id(&root, 43)?);
        let mut data = b"\0PSF".to_vec();
        for word in [
            257u32, 52, 72, 2, 0x02040000, 3, 4, 0, 0x02040009, 10, 12, 4,
        ] {
            data.extend(word.to_le_bytes());
        }
        data.extend(b"CATEGORY\0DISC_ID\0\0\0\0UG\0\0TEST12345\0\0\0");
        let path = temp.path().join("PARAM.SFO");
        fs::write(&path, &data)?;
        assert_eq!(game_id(&root, 42)?, "TEST12345");
        assert!(save_directory(&data).is_err());
        data[76..85].copy_from_slice(b"../escape");
        fs::write(path, data)?;
        assert!(game_id(&root, 42).is_err());
        Ok(())
    }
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
