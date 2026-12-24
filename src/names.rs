use crate::{Catalog, invalid, table};
use std::{collections::BTreeMap, io, path::Path};

/// NAM labels are neither unique identifiers nor paths.
#[derive(Debug, Default)]
pub struct NameIndex<'a>(BTreeMap<&'a [u8], Vec<usize>>);
impl<'a> NameIndex<'a> {
    pub fn build(names: impl IntoIterator<Item = &'a [u8]>) -> Self {
        let mut index = Self::default();
        for (id, name) in names.into_iter().enumerate() {
            index.0.entry(name).or_default().push(id)
        }
        index
    }
    pub fn matches(&self, name: &[u8]) -> &[usize] {
        self.0.get(name).map_or(&[], Vec::as_slice)
    }
    pub fn distinct(&self) -> usize {
        self.0.len()
    }
}
impl Catalog {
    pub fn name_index(&self) -> NameIndex<'_> {
        NameIndex::build(self.names.iter().map(Vec::as_slice))
    }
    pub fn voice_labels(&self, u: &Path) -> io::Result<[Vec<[u8; 8]>; 2]> {
        let load = |file: &str, i: usize| -> io::Result<Vec<[u8; 8]>> {
            let raw = table(&u.join(file))?;
            let (names, end) = raw.as_chunks::<8>();
            if end != [0, 0] || names.len() != self.voices[i].len() {
                return Err(invalid("voice NAM count or trailer mismatch"));
            }
            Ok(names.to_vec())
        };
        Ok([load("voice.nam", 0)?, load("voice2.nam", 1)?])
    }
}
#[cfg(test)]
mod tests {
    use super::*;
    #[test]
    fn duplicate_names() {
        let index = NameIndex::build([b"a".as_slice(), b"b", b"a"]);
        assert_eq!(index.matches(b"a"), [0, 2]);
        assert!(index.matches(b"missing").is_empty());
    }
}

/// ULJM-05889 sub_2F3E8. Only the query is folded. NAM retains its original bytes.
fn lookup_05889(names: &[Vec<u8>], path: &[u8]) -> Option<usize> {
    let path = path.split(|&b| b == 0).next()?;
    let start = path[..path.len().min(256)]
        .iter()
        .rposition(|&b| b == b'\\')
        .map_or(0, |i| i + 1);
    let mut key = [0; 28];
    let mut high = false;
    let base = &path[start..];
    for (out, &b) in key.iter_mut().zip(base) {
        *out = if high { b } else { b.to_ascii_uppercase() };
        high = b >= 0x80;
    }
    let query = &key[..base.len().min(key.len())];
    names
        .iter()
        .take(9000)
        .take_while(|n| !n.is_empty())
        .position(|n| &n[..n.len().min(28)] == query)
}

impl Catalog {
    pub fn lookup_05889(&self, path: &[u8]) -> Option<usize> {
        lookup_05889(&self.names, path)
    }
}

#[cfg(test)]
mod lookup_tests {
    use super::*;
    #[test]
    fn basename_and_byte_case() {
        let names = [b"SCR.NAM".to_vec(), b"\x81aB".to_vec(), b"SCR.NAM".to_vec()];
        assert_eq!(lookup_05889(&names, b"dir\\scr.nam\0\\other"), Some(0));
        assert_eq!(lookup_05889(&names, b"dir/scr.nam"), None);
        assert_eq!(lookup_05889(&names, b"\x81ab"), Some(1));
        assert_eq!(lookup_05889(&names, b"scr"), None);
        for (len, expected) in [(255, Some(0)), (256, None)] {
            let mut path = vec![b'x'; len];
            path.extend_from_slice(b"\\scr.nam");
            assert_eq!(lookup_05889(&names, &path), expected);
        }
    }
    #[test]
    fn truncation_and_table_end() {
        let mut names = vec![vec![b'A'; 32]; 9001];
        assert_eq!(lookup_05889(&names, &[b'a'; 29]), Some(0));
        assert_eq!(lookup_05889(&names, &[b'a'; 27]), None);
        names[9000] = b"B".to_vec();
        assert_eq!(lookup_05889(&names, b"b"), None);
        names[8999] = b"B".to_vec();
        assert_eq!(lookup_05889(&names, b"b"), Some(8999));
        names[1].clear();
        assert_eq!(lookup_05889(&names, b"b"), None);
    }
}

/// Archive registrations observed at sub_1BE80 and its surrounding startup code.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Archive05889 {
    Allpac,
    Voice,
    Voice2,
    Parts,
}

impl Archive05889 {
    /// Only accept known banks and nonnegative 16-bit member indices.
    /// sub_2F794 sign-extends the low halfword before calling sub_2CAD0.
    pub fn decode(id: u32) -> Option<(Self, usize)> {
        let bank = match id >> 16 {
            0 => Self::Allpac,
            9 => Self::Voice,
            11 => Self::Voice2,
            14 => Self::Parts,
            _ => return None,
        };
        let ordinal = usize::try_from(id as i16).ok()?;
        Some((bank, ordinal))
    }
}

impl Catalog {
    pub fn member_05889(&self, id: u32) -> Option<(Archive05889, &crate::Member)> {
        let (bank, ordinal) = Archive05889::decode(id)?;
        let entries = match bank {
            Archive05889::Allpac => &self.all,
            Archive05889::Voice => &self.voices[0],
            Archive05889::Voice2 => &self.voices[1],
            Archive05889::Parts => &self.parts,
        };
        Some((bank, entries.get(ordinal)?))
    }
}

#[test]
fn archive_identifiers() {
    use Archive05889::*;
    for (id, bank) in [
        (19, Allpac),
        (0x90013, Voice),
        (0xb0013, Voice2),
        (0xe0013, Parts),
    ] {
        assert_eq!(Archive05889::decode(id), Some((bank, 19)));
    }
    for id in [0x8000, 0x10000, 0x100013, u32::MAX] {
        assert_eq!(Archive05889::decode(id), None);
    }
}
