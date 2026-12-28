//! Browser for the PSP resource banks. Mounting requires no game instance.
use crate::{
    Layout, Member, banks, index, invalid, parts, preview_media as media, sound, voice_wave,
};
use roukaku_legacy_media::cri;
use shinki_emu_formats::{afs, psp};
use shinki_emu_sdk::vfs::{self, Entry, Format, ReadCache, ReadOnlyVfs};
use std::{
    cell::RefCell,
    collections::HashSet,
    fs::File,
    io::{self, Read, Seek, SeekFrom},
    path::Path,
    sync::atomic::AtomicBool,
};

#[derive(Clone, Copy)]
enum Kind {
    Parts,
    Voice,
    Music,
    Effect,
}

struct Bank<R> {
    file: RefCell<R>,
    kind: Kind,
    members: Vec<Member>,
    entries: Vec<Entry>,
    cache: ReadCache,
}

const BANKS: [(&str, Kind); 6] = [
    ("parts.mrg", Kind::Parts),
    ("voice.mrg", Kind::Voice),
    ("voice2.mrg", Kind::Voice),
    ("se.acx", Kind::Effect),
    ("bgm.afs", Kind::Music),
    ("vse.afs", Kind::Effect),
];

pub(crate) fn mount(root: &Path) -> io::Result<Box<dyn ReadOnlyVfs>> {
    let root = root.canonicalize()?;
    let dir = psp::usrdir(&root, |p| {
        BANKS.iter().any(|(name, _)| p.join(name).is_file())
    })
    .ok_or_else(|| invalid("missing PSP banks"))?
    .canonicalize()?;
    if !dir.starts_with(&root) {
        return Err(io::ErrorKind::PermissionDenied.into());
    }
    let loose = vfs::DirectoryVfs::new(&dir)?;
    let inner = mount_banks(|name| {
        let path = dir.join(name);
        if !path.symlink_metadata().is_ok_and(|m| m.is_file()) {
            return Err(io::ErrorKind::NotFound.into());
        }
        File::open(path)
    })?;
    overlay(inner, Loose::Native(loose), "")
}

pub(crate) fn mount_tree(tree: vfs::FileTreeVfs) -> io::Result<Box<dyn ReadOnlyVfs>> {
    let prefix = ["", "USRDIR/", "PSP_GAME/USRDIR/"]
        .into_iter()
        .find(|prefix| {
            BANKS
                .iter()
                .any(|(name, _)| tree.open(&format!("{prefix}{name}")).is_ok())
        })
        .ok_or_else(|| invalid("missing PSP banks"))?;
    let inner = mount_banks(|name| tree.open(&format!("{prefix}{name}")))?;
    overlay(inner, Loose::Tree(tree), prefix)
}

fn mount_banks<R: Read + Seek + 'static>(
    open: impl Fn(&str) -> io::Result<R>,
) -> io::Result<Box<dyn ReadOnlyVfs>> {
    let mut mounts: Vec<(String, Box<dyn ReadOnlyVfs>)> = vec![];
    for (name, kind) in BANKS {
        let mut file = match open(name) {
            Ok(r) => r,
            Err(e) if e.kind() == io::ErrorKind::NotFound => continue,
            Err(e) => return Err(e),
        };
        let mut names = vec![];
        let members = if name.ends_with(".mrg") {
            let mut header = Vec::new();
            let name = format!("{}.hed", name.trim_end_matches(".mrg"));
            open(&name)?.take((16 << 20) + 1).read_to_end(&mut header)?;
            if header.len() > 16 << 20 {
                return Err(invalid("oversized HED index"));
            }
            let layout = if matches!(kind, Kind::Parts) {
                Layout::Packed
            } else {
                Layout::Voice
            };
            index(&header, layout, file.seek(SeekFrom::End(0))?)?
        } else if name.ends_with(".acx") {
            banks::acx_reader(&mut file)?
        } else {
            afs::index(&mut file)?
                .into_iter()
                .map(|e| {
                    names.push(
                        String::from_utf8(e.name)
                            .ok()
                            .filter(|n| vfs::valid_path(n)),
                    );
                    Member {
                        offset: e.offset,
                        length: e.size as u64,
                        allocated: e.size as u64,
                    }
                })
                .collect()
        };
        if members.is_empty() {
            continue;
        }
        let mut seen = std::collections::HashSet::new();
        let entries = members
            .iter()
            .enumerate()
            .map(|(i, m)| {
                let stem = name.split('.').next().unwrap_or(name);
                let resource = match names.get(i).and_then(Option::as_ref) {
                    Some(n) if seen.insert(n.clone()) => n.clone(),
                    _ => {
                        let mut fallback = format!("{i:05}");
                        while !seen.insert(fallback.clone()) {
                            fallback.push('_');
                        }
                        fallback
                    }
                };
                Entry {
                    id: i as u64,
                    path: format!("{stem}/{resource}"),
                    size: m.length,
                    formats: if m.length == 0 || m.length > 32 << 20 {
                        vec![]
                    } else if matches!(kind, Kind::Parts) {
                        vec![Format::Png]
                    } else {
                        vec![Format::Wav]
                    },
                }
            })
            .collect();
        mounts.push((
            name.to_owned(),
            Box::new(Bank {
                file: RefCell::new(file),
                kind,
                members,
                entries,
                cache: ReadCache::default(),
            }),
        ));
    }
    vfs::mount_named(mounts)
}

impl<R: Read + Seek> ReadOnlyVfs for Bank<R> {
    fn entries(&self) -> io::Result<Vec<Entry>> {
        Ok(self.entries.clone())
    }
    fn index(&self) -> io::Result<std::borrow::Cow<'_, [Entry]>> {
        Ok(std::borrow::Cow::Borrowed(&self.entries))
    }

    fn read(&self, id: u64, format: Format, offset: u64, dst: &mut [u8]) -> io::Result<usize> {
        let i = usize::try_from(id).map_err(|_| invalid("bad member"))?;
        let member = self
            .members
            .get(i)
            .ok_or_else(|| invalid("unknown member"))?;
        let mut file = self
            .file
            .try_borrow_mut()
            .map_err(|_| invalid("bank busy"))?;
        if format == Format::Raw {
            if offset >= member.length {
                return Ok(0);
            }
            file.seek(SeekFrom::Start(member.offset + offset))?;
            return (&mut *file).take(member.length - offset).read(dst);
        }
        if !self.entries[i].formats.contains(&format) {
            return Err(io::ErrorKind::Unsupported.into());
        }
        self.cache.read(id, format, offset, dst, || {
            let mut bytes = vec![0; member.length as usize];
            file.seek(SeekFrom::Start(member.offset))?;
            file.read_exact(&mut bytes)?;
            match self.kind {
                Kind::Parts => {
                    let frames = parts::parts(&bytes)?;
                    let first = frames.first().ok_or_else(|| invalid("no image"))?;
                    if frames.len() == 1 {
                        return vfs::png(first.width as u32, first.height as u32, &first.pixels);
                    }
                    // A parts record may hold several cells. Keep all of them in order.
                    let width = frames.iter().map(|f| f.width).max().unwrap_or(0);
                    let height: usize = frames.iter().map(|f| f.height).sum();
                    if width.saturating_mul(height) > 4 << 20 {
                        return Err(invalid("oversized sheet"));
                    }
                    let mut sheet = vec![0; width * height * 4];
                    for (row, data) in sheet.chunks_exact_mut(width * 4).zip(
                        frames
                            .iter()
                            .flat_map(|f| f.pixels.chunks_exact(f.width * 4)),
                    ) {
                        row[..data.len()].copy_from_slice(data);
                    }
                    vfs::png(width as u32, height as u32, &sheet)
                }
                Kind::Voice => atrac(&mut voice_wave(&bytes)?, 96),
                Kind::Music => atrac(&mut bytes, 164),
                Kind::Effect => {
                    let cri::Audio::Pcm {
                        sample_rate,
                        frames,
                        ..
                    } = cri::decode(&bytes, &AtomicBool::new(false))?
                    else {
                        return Err(invalid("unknown effect"));
                    };
                    if frames.len() > 16 << 20 {
                        return Err(invalid("oversized effect"));
                    }
                    let pcm: Vec<_> = frames
                        .into_iter()
                        .flatten()
                        .map(|s| (s * 32768.).round() as i16)
                        .collect();
                    vfs::wav(sample_rate, 2, &pcm)
                }
            }
        })
    }
}

// Share the runtime packet validation, audible range and in-process decoder.
// Browsing never opens a device or spawns an external process.
fn atrac(wave: &mut [u8], payload: usize) -> io::Result<Vec<u8>> {
    let (oma, skip, samples) = sound::oma_stream(wave, payload)?;
    if samples > 16 << 20 {
        return Err(invalid("oversized track"));
    }
    media::decode(
        Path::new(""),
        media::Input::Oma,
        oma,
        media::Output::Stereo16 { rate: 44100 },
        &AtomicBool::new(false),
        |reader| {
            let mut discard = reader.take((skip as u64) * 4);
            io::copy(&mut discard, &mut io::sink())?;
            let mut bytes = vec![0; samples * 4];
            reader.read_exact(&mut bytes)?;
            let pcm: Vec<_> = bytes
                .as_chunks::<2>()
                .0
                .iter()
                .copied()
                .map(i16::from_le_bytes)
                .collect();
            vfs::wav(44100, 2, &pcm)
        },
    )
}

enum Loose {
    Native(vfs::DirectoryVfs),
    Tree(vfs::FileTreeVfs),
}

impl Loose {
    fn entries(&self) -> io::Result<Vec<Entry>> {
        match self {
            Self::Native(vfs) => vfs.entries(),
            Self::Tree(vfs) => vfs.entries(),
        }
    }

    fn open(&self, path: &str) -> io::Result<vfs::VfsReader> {
        match self {
            Self::Native(vfs) => vfs.open(path).map(vfs::VfsReader::Native),
            Self::Tree(vfs) => vfs.open(path).map(vfs::VfsReader::Tree),
        }
    }
}

enum OverlaySource {
    Inner(u64),
    Loose(String),
}

struct Overlay {
    inner: Box<dyn ReadOnlyVfs>,
    loose: Loose,
    entries: Vec<Entry>,
    sources: Vec<OverlaySource>,
    cache: ReadCache,
}

fn loose_path(relative: &str) -> Option<String> {
    let lower = relative.to_ascii_lowercase();
    if lower.starts_with("savedata/")
        || lower.starts_with("save/")
        || matches!(
            lower.as_str(),
            "parts.mrg" | "voice.mrg" | "voice2.mrg" | "se.acx" | "bgm.afs" | "vse.afs"
        )
    {
        return None;
    }
    let extension = lower
        .rsplit_once('.')
        .map(|(_, ext)| ext)
        .unwrap_or_default();
    if matches!(extension, "hed" | "nam" | "cpk" | "dat" | "prx") {
        return None;
    }
    if lower.starts_with("movie/")
        || matches!(
            extension,
            "pmf" | "mrg" | "acx" | "afs" | "bin" | "dir"
        )
    {
        Some(format!("logical/{lower}"))
    } else {
        None
    }
}

fn overlay(
    inner: Box<dyn ReadOnlyVfs>,
    loose: Loose,
    prefix: &str,
) -> io::Result<Box<dyn ReadOnlyVfs>> {
    let mut entries = Vec::new();
    let mut sources = Vec::new();
    let mut seen = HashSet::new();
    for entry in inner.entries()? {
        if !seen.insert(entry.path.to_ascii_lowercase()) {
            continue;
        }
        entries.push(Entry {
            id: entries.len() as u64,
            path: entry.path,
            size: entry.size,
            formats: entry.formats,
        });
        sources.push(OverlaySource::Inner(entry.id));
    }
    for entry in loose.entries()? {
        let Some(relative) = entry.path.strip_prefix(prefix) else {
            continue;
        };
        let Some(path) = loose_path(relative) else {
            continue;
        };
        if !seen.insert(path.to_ascii_lowercase()) {
            continue;
        }
        entries.push(Entry {
            id: entries.len() as u64,
            path: path.clone(),
            size: entry.size,
            formats: vfs::formats_for(&path),
        });
        sources.push(OverlaySource::Loose(entry.path));
    }
    Ok(Box::new(Overlay {
        inner,
        loose,
        entries,
        sources,
        cache: ReadCache::default(),
    }))
}

impl ReadOnlyVfs for Overlay {
    fn entries(&self) -> io::Result<Vec<Entry>> {
        Ok(self.entries.clone())
    }

    fn index(&self) -> io::Result<std::borrow::Cow<'_, [Entry]>> {
        Ok(std::borrow::Cow::Borrowed(&self.entries))
    }

    fn read(&self, id: u64, format: Format, offset: u64, dst: &mut [u8]) -> io::Result<usize> {
        let row = usize::try_from(id).map_err(|_| invalid("bad VFS entry"))?;
        let entry = self.entries.get(row).ok_or_else(|| invalid("unknown VFS entry"))?;
        if format != Format::Raw && !entry.formats.contains(&format) {
            return Err(io::ErrorKind::Unsupported.into());
        }
        match &self.sources[row] {
            OverlaySource::Inner(inner_id) => self.inner.read(*inner_id, format, offset, dst),
            OverlaySource::Loose(relative) => {
                if format == Format::Raw {
                    if offset >= entry.size {
                        return Ok(0);
                    }
                    let want = entry.size.saturating_sub(offset).min(dst.len() as u64) as usize;
                    let mut file = self.loose.open(relative)?;
                    file.seek(SeekFrom::Start(offset))?;
                    let mut read = 0;
                    while read < want {
                        let count = file.read(&mut dst[read..want])?;
                        if count == 0 {
                            break;
                        }
                        read += count;
                    }
                    if read == 0 {
                        return Err(io::ErrorKind::UnexpectedEof.into());
                    }
                    return Ok(read);
                }
                self.cache.read(id, format, offset, dst, || {
                    if entry.size > vfs::MAX_RESOURCE_BYTES as u64 {
                        return Err(io::ErrorKind::InvalidData.into());
                    }
                    let mut bytes = vec![0; entry.size as usize];
                    self.loose.open(relative)?.read_exact(&mut bytes)?;
                    vfs::convert(format, &bytes)
                })
            }
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    #[test]
    fn part_decodes_and_reads_png_in_chunks() {
        let dir = tempfile::tempdir().unwrap();
        let mut data = parts::single_tile();
        let length = u8::try_from(data.len()).unwrap();
        data.resize(2048, 0);
        std::fs::write(dir.path().join("parts.mrg"), data).unwrap();
        std::fs::write(
            dir.path().join("parts.hed"),
            [
                0, 0, 0, 0, 1, 0, length, 0, 255, 255, 255, 255, 255, 255, 255, 255,
            ],
        )
        .unwrap();
        let browser = crate::core::test_browser(dir.path());
        let entries = browser.entries().unwrap();
        let id = entries[0].id;
        assert_eq!(entries[0].formats, vec![Format::Png]);
        let mut signature = [0; 8];
        assert_eq!(
            browser
                .read(id, Format::Png, 0, &mut signature[..4])
                .unwrap(),
            4
        );
        assert_eq!(
            browser
                .read(id, Format::Png, 4, &mut signature[4..])
                .unwrap(),
            4
        );
        assert_eq!(&signature, b"\x89PNG\r\n\x1a\n");
    }

    #[test]
    fn packed_member_excludes_sector_padding_and_honors_eof() {
        let dir = tempfile::tempdir().unwrap();
        let root = dir.path().join("PSP_GAME/USRDIR");
        std::fs::create_dir_all(&root).unwrap();
        let mut data = vec![0xff; 2048];
        data[..3].copy_from_slice(b"abc");
        std::fs::write(root.join("parts.mrg"), data).unwrap();
        std::fs::write(
            root.join("parts.hed"),
            [
                0, 0, 0, 0, 1, 0, 3, 0, 255, 255, 255, 255, 255, 255, 255, 255,
            ],
        )
        .unwrap();
        let vfs = crate::core::test_browser(dir.path());
        let entries = vfs.entries().unwrap();
        assert_eq!(entries.len(), 2);
        for item in entries {
            assert_eq!(item.size, 3);
            let mut dst = [0; 8];
            assert_eq!(vfs.read(item.id, Format::Raw, 1, &mut dst).unwrap(), 2);
            assert_eq!(&dst[..2], b"bc");
            assert_eq!(vfs.read(item.id, Format::Raw, 3, &mut dst).unwrap(), 0);
            assert!(vfs.read(item.id, Format::Png, 0, &mut dst).is_err());
            assert!(vfs.read(item.id, Format::Wav, 0, &mut dst).is_err());
        }
    }

    #[test]
    #[ignore = "requires a local game root in SHINKI_TEST_HUNEX_ROOT"]
    fn installed_banks() {
        let root = std::env::var_os("SHINKI_TEST_HUNEX_ROOT").unwrap();
        let browser = crate::core::test_browser(Path::new(&root));
        let entries = browser.entries().unwrap();
        eprintln!("{} entries across both views", entries.len());
        assert!(entries.iter().any(|e| e.path.starts_with("archive/")));
        for (prefix, format) in [
            ("logical/parts/", Format::Png),
            ("logical/voice/", Format::Wav),
            ("logical/bgm/", Format::Wav),
            ("logical/vse/", Format::Wav),
            ("logical/se/", Format::Wav),
        ] {
            let mut bytes = [0; 16];
            let expected = if format == Format::Png {
                b"\x89PNG"
            } else {
                b"RIFF"
            };
            let mut attempts = 0;
            let found = entries
                .iter()
                .filter(|e| e.path.starts_with(prefix) && e.formats.contains(&format))
                .take(10)
                .any(|e| {
                    attempts += 1;
                    assert!(browser.read(e.id, Format::Raw, 0, &mut bytes).unwrap() > 0);
                    assert_eq!(
                        browser.read(e.id, Format::Raw, e.size, &mut bytes).unwrap(),
                        0
                    );
                    browser
                        .read(e.id, format, 0, &mut bytes)
                        .is_ok_and(|n| n == 16 && bytes.starts_with(expected))
                });
            eprintln!("{prefix} {format:?}: {found} in {attempts} tries");
            assert!(found);
        }
    }
}
