#![deny(unsafe_code, unsafe_op_in_unsafe_fn)]
#[allow(unsafe_code)]
mod core;
pub use core::hunex_query;
pub mod game;
mod profile;
const PORTABLE_MEDIA: bool = cfg!(portable_media);
#[path = "media.rs"]
mod preview_media;
#[cfg(portable_media)]
use preview_media as media;
#[cfg(not(portable_media))]
use shinki_emu_playback::ffmpeg as media;
mod movie;
mod player;
mod render;
mod session;
mod sound;
mod vfs;

pub mod allpac;
pub mod banks;
pub mod confirmation;
pub mod font;
pub mod images;
pub mod layers;
pub mod menu;
pub mod music;
pub mod names;
pub mod parts;
pub mod save_meta;
use shinki_emu_formats::{afs, psp};
use std::{
    fs::File,
    io::{self, Read, Seek, SeekFrom},
    path::Path,
};

fn invalid(msg: &'static str) -> io::Error {
    io::Error::new(io::ErrorKind::InvalidData, msg)
}

#[derive(Debug, PartialEq)]
pub struct Member {
    pub offset: u64,
    /// Payload bytes, excluding packed-sector padding.
    pub length: u64,
    pub allocated: u64,
}
impl Member {
    pub fn reader<'a>(&self, file: &'a mut File) -> io::Result<io::Take<&'a mut File>> {
        file.seek(SeekFrom::Start(self.offset))?;
        Ok(file.take(self.length))
    }
}

#[derive(Clone, Copy)]
pub enum Layout {
    Packed,
    Voice,
}

pub fn index(data: &[u8], layout: Layout, size: u64) -> io::Result<Vec<Member>> {
    let width = match layout {
        Layout::Packed => 8,
        Layout::Voice => 4,
    };
    let mut members = Vec::new();
    let mut rows = data.chunks_exact(width);
    for row in rows.by_ref() {
        if row.iter().all(|&b| b == 255) {
            if members.is_empty()
                || data[members.len() * width..].iter().any(|&b| b != 255)
                || !data.len().is_multiple_of(width)
            {
                return Err(invalid("bad HED terminator"));
            }
            return Ok(members);
        }
        let word = |i: usize| u64::from(u16::from_le_bytes([row[i], row[i + 1]]));
        // Upper nibble carries sector bits 16..19. Voice rows can alias earlier clips.
        let flags = word(2);
        let sector = word(0) + ((flags >> 12) << 16);
        let count = match layout {
            Layout::Voice => flags & 4095,
            Layout::Packed => {
                if flags & 4095 != 0 {
                    return Err(invalid("unknown packed flags"));
                }
                word(4)
            }
        };
        let offset = sector * 2048;
        let allocated = count * 2048;
        // PS-HuneX_Tools Specifications/hed_format.md. The final word is
        // the low 16 bits of the whole file length, not a sector remainder.
        let length = match layout {
            Layout::Packed if word(6) != 0 => {
                let base = allocated
                    .checked_sub(2048)
                    .ok_or_else(|| invalid("empty HED extent with data"))?;
                let bytes = (base & !0xffff) | word(6);
                if bytes <= base || bytes > allocated {
                    return Err(invalid("HED size disagrees with sector count"));
                }
                bytes
            }
            _ => allocated,
        };
        if offset + allocated > size {
            return Err(invalid("member exceeds archive"));
        }
        members.push(Member {
            offset,
            length,
            allocated,
        });
    }
    Err(invalid("missing HED terminator"))
}

pub struct Catalog {
    pub all: Vec<Member>,
    pub names: Vec<Vec<u8>>,
    pub parts: Vec<Member>,
    pub voices: [Vec<Member>; 2],
    pub music: Vec<afs::Entry>,
    pub effects: Vec<afs::Entry>,
}
fn table(path: &Path) -> io::Result<Vec<u8>> {
    const LIMIT: u64 = 16 << 20;
    let mut v = Vec::new();
    File::open(path)?.take(LIMIT + 1).read_to_end(&mut v)?;
    if v.len() as u64 > LIMIT {
        return Err(invalid("oversized table"));
    }
    Ok(v)
}
impl Catalog {
    pub fn open(root: &Path) -> io::Result<Self> {
        let u = psp::usrdir(root, |p| {
            p.join("allpac.hed").is_file() && p.join("parts.hed").is_file()
        })
        .ok_or_else(|| invalid("missing PSP resource tables"))?;
        let load = |stem: &str, layout, path: &Path| {
            index(
                &table(&u.join(format!("{stem}.hed")))?,
                layout,
                path.metadata()?.len(),
            )
        };
        let mut install = u.join("INSDIR");
        if !install.exists() && u.ends_with("USRDIR") {
            install = u
                .parent()
                .ok_or_else(|| invalid("missing PSP_GAME"))?
                .join("INSDIR");
        }
        let all = load("allpac", Layout::Packed, &install.join("ALLPAC.MRG"))?;
        let raw = table(&u.join("allpac.nam"))?;
        if raw.len() != 32 * (all.len() + 1) || raw[all.len() * 32..].iter().any(|&x| x != 0) {
            return Err(invalid("NAM count mismatch"));
        }
        let names = raw
            .as_chunks::<32>()
            .0
            .iter()
            .take(all.len())
            .map(|r| r.split(|&b| b == 0).next().unwrap_or_default().to_vec())
            .collect();
        let parts = load("parts", Layout::Packed, &u.join("parts.mrg"))?;
        let voice = |s: &str| load(s, Layout::Voice, &u.join(format!("{s}.mrg")));
        let audio = |n: &str| afs::index(&mut File::open(u.join(n))?);
        Ok(Self {
            all,
            names,
            parts,
            voices: [voice("voice")?, voice("voice2")?],
            music: audio("bgm.afs")?,
            effects: audio("vse.afs")?,
        })
    }
}
/// Decode only the outer PSP LV envelope. WAVE codec handling belongs to the media runtime.
pub fn voice_wave(data: &[u8]) -> io::Result<Vec<u8>> {
    use knife_core::format::mzx;
    let stream = data
        .strip_prefix(b"LV\x03\x00\x00\x09\x00")
        .ok_or_else(|| invalid("unsupported LV header"))?;
    let len = mzx::decompressed_len(stream)
        .filter(|n| (12..=16 * 1024 * 1024).contains(n))
        .ok_or_else(|| invalid("invalid voice size"))?;
    let wave = mzx::decompress(stream).map_err(|_| invalid("invalid MZX stream"))?;
    if wave.len() != len
        || &wave[..4] != b"RIFF"
        || &wave[8..12] != b"WAVE"
        || u32::from_le_bytes(wave[4..8].try_into().unwrap()) as usize != len - 8
    {
        return Err(invalid("invalid WAVE envelope"));
    }
    Ok(wave)
}

#[cfg(test)]
mod tests {
    use super::*;
    #[test]
    fn sector_carry() {
        let data = [
            2, 0, 0, 16, 1, 0, 1, 0, 255, 255, 255, 255, 255, 255, 255, 255,
        ];
        assert_eq!(
            index(&data, Layout::Packed, 65539 * 2048).unwrap()[0].offset,
            65538 * 2048
        );
        assert!(index(&data, Layout::Packed, 65539 * 2048 - 1).is_err());
    }
    #[test]
    fn packed_lengths() {
        let parse = |sectors: u16, low: u16| {
            let mut d = vec![0; 4];
            d.extend(sectors.to_le_bytes());
            d.extend(low.to_le_bytes());
            d.extend([255; 16]);
            index(&d, Layout::Packed, u64::MAX).map(|mut v| v.remove(0))
        };
        for (n, lo, len) in [
            (1, 0, 2048),
            (1, 12, 12),
            (32, 65535, 65535),
            (32, 0, 65536),
            (33, 1, 65537),
            (65, 12, 131084),
        ] {
            let m = parse(n, lo).unwrap();
            assert_eq!((m.length, m.allocated), (len, u64::from(n) * 2048));
        }
        for (n, lo) in [(0, 1), (1, 2049), (2, 2048), (33, 2049)] {
            assert!(parse(n, lo).is_err());
        }
    }
    #[test]
    fn aliases() {
        let d = [2, 0, 1, 16, 1, 0, 1, 0, 255, 255, 255, 255];
        let v = index(&d, Layout::Voice, 65539 * 2048).unwrap();
        assert_eq!(v[1].offset, 2048);
        assert!(index(&d[..11], Layout::Voice, u64::MAX).is_err());
    }
    #[test]
    fn bad_tail() {
        assert!(
            index(
                &[0, 0, 1, 0, 255, 255, 255, 255, 0, 0, 0, 0],
                Layout::Voice,
                2048
            )
            .is_err()
        );
    }
    #[test]
    fn voice_bounds() {
        let v = b"LV\x03\0\0\x09\0MZX0\x0c\0\0\0\x17RIFF\x04\0\0\0WAVE";
        assert_eq!(&voice_wave(v).unwrap()[8..], b"WAVE");
        for i in 0..v.len() {
            assert!(voice_wave(&v[..i]).is_err())
        }
        assert!(voice_wave(b"LV\x03\0\0\x09\0MZX0\xff\xff\xff\xff").is_err());
    }
}
pub mod scene;
pub mod script;
