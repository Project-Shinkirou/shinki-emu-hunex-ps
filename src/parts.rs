use crate::invalid;
use knife_core::format::{mzp::Mzp, mzx};
use roukaku_legacy_media::gim::{Surface, indexed};
use std::io;

pub fn parts(data: &[u8]) -> io::Result<Vec<Surface>> {
    let container = Mzp::new(data).map_err(|_| invalid("invalid MRG"))?;
    let first = container.get(0).ok_or_else(|| invalid("empty MRG"))?;
    if !first.starts_with(b"mrgd00") {
        return Ok(vec![image(&container)?]);
    }
    let mut remaining = 16 * 1024 * 1024;
    let mut out = Vec::new();
    for i in 0..container.len() {
        let child = Mzp::new(
            container
                .get(i)
                .ok_or_else(|| invalid("missing subimage"))?,
        )
        .map_err(|_| invalid("invalid subimage"))?;
        let surface = image(&child)?;
        remaining = usize::checked_sub(remaining, surface.pixels.len())
            .ok_or_else(|| invalid("parts budget exceeded"))?;
        out.push(surface)
    }
    Ok(out)
}
fn image(m: &Mzp) -> io::Result<Surface> {
    let h = m
        .get(0)
        .filter(|h| h.len() >= 16)
        .ok_or_else(|| invalid("missing image header"))?;
    let w = |i: usize| u16::from_le_bytes([h[i], h[i + 1]]) as usize;
    let (width, height, tw, th, cols, rows) = (w(0), w(2), w(4), w(6), w(8), w(10));
    if [width, height, tw, th].iter().any(|&n| n == 0 || n > 1024)
        || width.div_ceil(tw) != cols
        || height.div_ceil(th) != rows
        || cols * rows + 1 != m.len()
    {
        return Err(invalid("invalid tile geometry"));
    }
    let bpp = match w(14) {
        0 | 16 => 4,
        1 => 8,
        _ => return Err(invalid("unsupported palette")),
    };
    let end = 16 + (4 << bpp);
    let palette = h.get(16..end).ok_or_else(|| invalid("short palette"))?;
    let stride = tw * bpp / 8;
    if !tw.is_multiple_of(2)
        || !th.is_multiple_of(8)
        || (stride >= 16 && !stride.is_multiple_of(16))
    {
        return Err(invalid("unsupported stride"));
    }
    let mut pixels = vec![0; width * height * 4];
    for t in 0..cols * rows {
        let input = m.get(t + 1).ok_or_else(|| invalid("missing tile"))?;
        if mzx::decompressed_len(input) != Some(stride * th) {
            return Err(invalid("unexpected tile size"));
        }
        let tile = mzx::decompress(input).map_err(|_| invalid("invalid tile stream"))?;
        if tile.len() != stride * th {
            return Err(invalid("short tile"));
        }
        let (x0, y0) = (t % cols * tw, t / cols * th);
        for y in 0..th.min(height - y0) {
            for x in 0..tw.min(width - x0) {
                let bx = x * bpp / 8;
                // MZX stores rows before the PSP texture upload swizzle.
                let pos = y * stride + bx;
                let index = if bpp == 8 {
                    tile[pos]
                } else {
                    (tile[pos] >> ((x % 2) * 4)) & 15
                };
                let dst = ((y0 + y) * width + x0 + x) * 4;
                pixels[dst..dst + 4].copy_from_slice(
                    indexed(&[index], 0, palette).map_err(|_| invalid("palette index"))?,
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
pub(crate) fn single_tile() -> Vec<u8> {
    // 16 x 8, sixteen colors. One literal pair followed by 31 repeated pairs.
    let mut d = b"mrgd00\x02\0".to_vec();
    for x in [0u16, 0, 1, 81, 0, 88, 1, 12, 16, 8, 16, 8, 1, 1, 1, 0] {
        d.extend(x.to_le_bytes());
    }
    for i in 0..16 {
        d.extend([i, 0, 0, 127]);
    }
    d.extend([1, 0, 0, 0, 0, 0, 0, 0]);
    d.extend(b"MZX0\x40\0\0\0\x03\x21\x21\x78");
    d
}

#[cfg(test)]
mod tests {
    use super::*;
    #[test]
    fn single_tile_and_truncation() {
        let mut d = super::single_tile();
        let v = parts(&d).unwrap();
        assert_eq!(&v[0].pixels[..8], &[1, 0, 0, 127, 2, 0, 0, 127]);
        for end in 0..d.len() {
            assert!(parts(&d[..end]).is_err())
        }
        d[28] = 0;
        assert!(parts(&d).is_err());
    }
}
