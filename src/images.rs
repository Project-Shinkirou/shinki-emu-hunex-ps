//! ULJM-05889 full-size ALLPAC images. Later NAM duplicates include thumbnails.
use crate::{Catalog, Member, allpac::AllpacArchive, invalid, names::NameIndex};
use knife_core::format::{mzp::Mzp, mzx};
use roukaku_legacy_media::gim::{Surface, indexed};
use std::{
    fs::File,
    io::{self, Read},
    ops::Range,
};

pub struct Images<'a> {
    catalog: &'a Catalog,
    names: NameIndex<'a>,
    stands: Range<usize>,
    backgrounds: Range<usize>,
    save_stands: Range<usize>,
}

/// Draw the optional body first and the expression at the same top-left origin.
/// Standalone poses have no body layer; their full image is in `foreground`.
pub struct Stand {
    pub body: Option<Surface>,
    pub foreground: Surface,
}

impl<'a> Images<'a> {
    pub fn new(catalog: &'a Catalog) -> io::Result<Self> {
        let stand = catalog
            .lookup_05889(b"STAND_TOP.MZP")
            .ok_or_else(|| invalid("missing STAND_TOP"))?;
        let bg = catalog
            .lookup_05889(b"BG_TOP.MZP")
            .ok_or_else(|| invalid("missing BG_TOP"))?;
        let end = bg + 1 + crate::profile::BACKGROUNDS;
        if stand + 1 >= bg || end > catalog.all.len() || catalog.names.len() != catalog.all.len() {
            return Err(invalid("invalid ALLPAC image ranges"));
        }
        // The thumbnail directory follows the 0x21DAC0 character order.
        let first = catalog
            .lookup_05889(b"THUMSTAND_TOP.MZP")
            .ok_or_else(|| invalid("missing saved character table"))?
            + 1;
        let count = catalog.names[first..]
            .iter()
            .take_while(|s| s.ends_with(b".MZP"))
            .count();
        Ok(Self {
            catalog,
            names: catalog.name_index(),
            stands: stand + 1..bg,
            backgrounds: bg + 1..end,
            save_stands: first..first + count,
        })
    }

    pub fn background_member(&self, id: i16) -> io::Result<usize> {
        self.backgrounds
            .clone()
            .nth(id as usize)
            .ok_or_else(|| invalid("unknown background ID"))
    }

    pub fn background(&self, archive: &mut AllpacArchive, id: i16) -> io::Result<Surface> {
        read_allpac_image(archive, self.catalog, self.background_member(id)?)
    }

    fn find(&self, range: &Range<usize>, key: &[u8]) -> Option<usize> {
        self.names
            .matches(key)
            .iter()
            .copied()
            .find(|i| range.contains(i))
    }

    pub fn background_id(&self, name: &[u8]) -> io::Result<i16> {
        let key = image_name(name)?;
        self.find(&self.backgrounds, &key)
            .map(|i| (i - self.backgrounds.start) as i16)
            .ok_or_else(|| invalid("unknown background name"))
    }

    fn resolve_stand(&self, key: &[u8]) -> Option<usize> {
        let file = crate::profile::stand_file(key);
        self.find(&self.backgrounds, file)
            .filter(|&n| crate::profile::is_stand_background(n - self.backgrounds.start))
            .or_else(|| self.find(&self.stands, file))
    }

    pub(crate) fn save_id(&self, member: usize) -> io::Result<i16> {
        let key = self
            .catalog
            .names
            .get(member)
            .ok_or_else(|| invalid("invalid stand member"))?;
        let ordinal = self
            .find(&self.save_stands, key)
            .ok_or_else(|| invalid("stand missing from save table"))?;
        i16::try_from(ordinal - self.save_stands.start).map_err(|_| invalid("stand ID overflow"))
    }

    pub(crate) fn save_member(&self, id: i16) -> io::Result<usize> {
        let ordinal = self
            .save_stands
            .clone()
            .nth(id as usize)
            .ok_or_else(|| invalid("invalid saved stand ID"))?;
        self.resolve_stand(&self.catalog.names[ordinal])
            .ok_or_else(|| invalid("missing saved stand"))
    }

    /// A lookup miss stores -1 at 0x69098. It is not a missing texture
    /// read: a resolved member must still pass all archive and image checks.
    pub fn character(&self, name: &[u8]) -> io::Result<Option<usize>> {
        Ok(self.resolve_stand(&image_name(name)?))
    }

    /// Returns (optional body ordinal, foreground ordinal), not thumbnail IDs.
    pub fn stand_members(&self, name: &[u8]) -> io::Result<(Option<usize>, usize)> {
        let mut key = image_name(name)?;
        let foreground = self
            .resolve_stand(&key)
            .ok_or_else(|| invalid("unknown stand name"))?;
        if self.backgrounds.contains(&foreground) {
            return Ok((None, foreground));
        }
        let mut body = None;
        if let Some(split) = key.iter().rposition(|&c| c == b'_') {
            let suffix = &key[split + 1..key.len() - 4];
            if !key.starts_with(b"ANIM_")
                && !suffix.is_empty()
                && suffix.iter().all(u8::is_ascii_digit)
            {
                key.truncate(split);
                key.extend_from_slice(b"_1_B.MZP");
                body = self.find(&self.stands, &key);
            }
        }
        Ok((body, foreground))
    }

    pub fn stand(&self, archive: &mut AllpacArchive, name: &[u8]) -> io::Result<Stand> {
        let (body, foreground) = self.stand_members(name)?;
        let body = body
            .map(|i| read_allpac_image(archive, self.catalog, i))
            .transpose()?;
        let foreground = read_allpac_image(archive, self.catalog, foreground)?;
        if body
            .as_ref()
            .is_some_and(|b| foreground.width > b.width || foreground.height > b.height)
        {
            return Err(invalid("expression exceeds stand canvas"));
        }
        Ok(Stand { body, foreground })
    }
}

fn image_name(name: &[u8]) -> io::Result<Vec<u8>> {
    let stem = name.split(|&c| c == 0 || c == b'.').next().unwrap();
    if stem.is_empty() || stem.len() > 28 {
        return Err(invalid("invalid image name"));
    }
    let mut key = Vec::with_capacity(stem.len() + 8);
    key.extend_from_slice(stem);
    key.make_ascii_uppercase();
    key.extend_from_slice(b".MZP");
    Ok(key)
}

pub fn read_image(file: &mut File, member: &Member) -> io::Result<Surface> {
    if member.length > 4 << 20 {
        return Err(invalid("oversized image member"));
    }
    let mut data = vec![0; member.length as usize];
    member.reader(file)?.read_exact(&mut data)?;
    decode(&data)
}

pub fn read_allpac_image(
    archive: &mut AllpacArchive,
    catalog: &Catalog,
    ordinal: usize,
) -> io::Result<Surface> {
    let data = archive.read_member(catalog, ordinal, 4 << 20)?;
    decode(&data)
}

/// Linear indexed tiles. Mode 1 uses a shared palette; mode 3 embeds a
/// separate HEP palette in each tile.
pub fn decode(data: &[u8]) -> io::Result<Surface> {
    let m = Mzp::new(data).map_err(|_| invalid("invalid image MZP"))?;
    let h = m
        .get(0)
        .filter(|h| h.len() >= 16)
        .ok_or_else(|| invalid("short image header"))?;
    let word = |i: usize| u16::from_le_bytes([h[i], h[i + 1]]) as usize;
    let (width, height, tw, th) = (word(0), word(2), word(4), word(6));
    let (cols, rows) = (word(8), word(10));
    // The character bank also contains vertically stacked animation cells.
    if !(1..=1024).contains(&width)
        || !(1..=1440).contains(&height)
        // DISP_PARTS uses 1024x16 and 16x512 strips. Keep the original
        // per-tile pixel budget even when one dimension exceeds 256.
        || !(1..=1024).contains(&tw)
        || !(1..=1024).contains(&th)
        || tw * th > 256 * 256
        || width.div_ceil(tw) != cols
        || height.div_ceil(th) != rows
        || m.len() != 1 + cols * rows
    {
        return Err(invalid("invalid image tile geometry"));
    }
    let mut colors = [0u8; 1024];
    let mode = word(12);
    let kind = word(14);
    let packed = matches!(kind, 0 | 16);
    let (flags, size) = match (mode, kind) {
        (1, 0 | 16 | 1 | 17 | 145) => {
            if packed && !tw.is_multiple_of(2) {
                return Err(invalid("odd packed tile width"));
            }
            let len = if packed { 64 } else { 1024 };
            let palette = h
                .get(16..16 + len)
                .ok_or_else(|| invalid("short image palette"))?;
            for (i, rgba) in colors[..len].chunks_exact_mut(4).enumerate() {
                // Both 16-color kinds and ACURSOR02 use linear palettes.
                let index = if matches!(kind, 17 | 145) {
                    (i & 0xe7) | ((i & 8) << 1) | ((i & 16) >> 1)
                } else {
                    i
                };
                rgba.copy_from_slice(&palette[index * 4..index * 4 + 4]);
                rgba[3] = rgba[3].saturating_mul(2);
            }
            let stride = if packed { tw / 2 } else { tw };
            (&h[16 + len..], stride * th)
        }
        (3, 1) => (&h[16..], 32 + tw * th + 1024),
        _ => return Err(invalid("unsupported ALLPAC image format")),
    };
    if flags.len() != cols * rows || flags.iter().any(|&flag| flag > 1) {
        return Err(invalid("invalid image tile mask"));
    }
    let mut pixels = vec![0; width * height * 4];
    for (i, &present) in flags.iter().enumerate() {
        let input = m.get(i + 1).ok_or_else(|| invalid("missing image tile"))?;
        if mzx::decompressed_len(input) != Some(size) {
            return Err(invalid("invalid image tile size"));
        }
        if present == 0 {
            continue;
        }
        let tile = mzx::decompress(input).map_err(|_| invalid("invalid image MZX"))?;
        if tile.len() != size {
            return Err(invalid("short image tile"));
        }
        let (indices, palette) = if mode == 1 {
            (tile.as_slice(), colors.as_slice())
        } else {
            let field =
                |at: usize| u32::from_le_bytes(tile[at..at + 4].try_into().unwrap()) as usize;
            if !tile.starts_with(b"HEP\0") || field(4) != size || field(20) != tw || field(24) != th
            {
                return Err(invalid("invalid HEP tile"));
            }
            tile[32..].split_at(tw * th)
        };
        let (x, y) = (i % cols * tw, i / cols * th);
        let span = tw.min(width - x);
        for row in 0..th.min(height - y) {
            let start = ((y + row) * width + x) * 4;
            for (col, rgba) in pixels[start..start + 4 * span]
                .chunks_exact_mut(4)
                .enumerate()
            {
                let pos = row * tw + col;
                if packed {
                    // The left pixel occupies the low nibble.
                    let index = (indices[pos / 2] >> (4 * (pos % 2))) & 15;
                    let start = usize::from(index) * 4;
                    rgba.copy_from_slice(&palette[start..start + 4]);
                    continue;
                }
                rgba.copy_from_slice(
                    indexed(indices, pos, palette)
                        .map_err(|_| invalid("bad image palette index"))?,
                );
            }
        }
    }
    Ok(Surface {
        width,
        height,
        pixels,
    })
}

#[cfg(test)]
mod tests {
    use super::decode;

    #[test]
    fn wide_strip_keeps_tile_budget() {
        let mut data = b"mrgd00\x02\0".to_vec();
        for word in [0u16, 0, 1, 81, 0, 88, 1, 10, 640, 16, 1024, 16, 1, 1, 1, 0] {
            data.extend(word.to_le_bytes());
        }
        data.resize(112, 0);
        data.extend(b"MZX0\0\x20\0\0\0\0");
        let strip = decode(&data).unwrap();
        assert_eq!((strip.width, strip.height), (640, 16));
        data[30..32].copy_from_slice(&128u16.to_le_bytes());
        data[116..120].copy_from_slice(&65536u32.to_le_bytes());
        assert!(decode(&data).is_err());
    }

    #[test]
    fn packed_palette_and_clipped_tile() {
        // Two MZP members: 81-byte header and one literal MZX word.
        let mut data = b"mrgd00\x02\0\0\0\0\0\x01\0\x51\0\0\0\x58\0\x01\0\x0b\0".to_vec();
        for field in [3u16, 1, 4, 1, 1, 1, 1, 0] {
            data.extend(field.to_le_bytes());
        }
        for i in 0..16u8 {
            data.extend([i, 2, 3, i * 10]);
        }
        data.push(1);
        data.resize(112, 0);
        data.extend(b"MZX0\x02\0\0\0\x03\xf1\xa0");
        for kind in [0, 16] {
            data[38] = kind;
            let s = decode(&data).unwrap();
            assert_eq!(s.pixels, [1, 2, 3, 20, 15, 2, 3, 255, 0, 2, 3, 0]);
        }
        for end in 0..data.len() {
            assert!(decode(&data[..end]).is_err());
        }
        for (offset, value) in [(28, 3), (38, 2), (104, 2), (116, 4), (14, 79)] {
            let mut bad = data.clone();
            bad[offset] = value;
            assert!(decode(&bad).is_err());
        }
        data[104] = 0;
        assert_eq!(decode(&data).unwrap().pixels, [0; 12]);
    }
}
