//! ULJM-05889 title after START, before gallery unlock.
use crate::{Catalog, Member, images, invalid};
use knife_core::format::mzp::Mzp;
use roukaku_legacy_media::gim::Surface;
use std::{
    fs::File,
    io::{self, Read},
};

const WIDTH: usize = 480;
const HEIGHT: usize = 270;
// The fourth atlas row is the gallery, absent on a clean system save.
const ROWS: [usize; 5] = [0, 1, 2, 4, 5];

pub struct Title {
    background: Vec<u8>,
    menu: Surface,
    cursor: Surface,
}

impl Title {
    pub fn new(catalog: &Catalog, archive: &mut File) -> io::Result<Self> {
        let member = |name: &[u8]| -> io::Result<&Member> {
            catalog
                .lookup_05889(name)
                .and_then(|i| catalog.all.get(i))
                .ok_or_else(|| invalid("missing title resource"))
        };
        let bg = images::read_image(archive, member(b"TITLE_BG0.MZP")?)?;
        let cursor = images::read_image(archive, member(b"ACURSOR02.MZP")?)?;
        if (bg.width, bg.height) != (WIDTH, 272) || (cursor.width, cursor.height) != (20, 28) {
            return Err(invalid("unexpected title background or pointer size"));
        }
        let source = member(b"TITLE_PARTS.MRG")?;
        if source.length > 4 << 20 {
            return Err(invalid("oversized TITLE_PARTS.MRG"));
        }
        let mut bytes = vec![0; source.length as usize];
        source.reader(archive)?.read_exact(&mut bytes)?;
        let parts = Mzp::new(&bytes).map_err(|_| invalid("invalid TITLE_PARTS.MRG"))?;
        let part = |i, width, height| {
            let image = images::decode(parts.get(i).ok_or_else(|| invalid("missing title part"))?)?;
            if (image.width, image.height) != (width, height) {
                return Err(invalid("unexpected title part size"));
            }
            Ok(image)
        };
        // Native 480x272 textures lose one scanline at each edge in the host frame.
        let mut background = bg.pixels;
        background.copy_within(WIDTH * 4..(HEIGHT + 1) * WIDTH * 4, 0);
        background.truncate(WIDTH * HEIGHT * 4);
        let mut overlay = |image: Surface, x| {
            for y in 0..HEIGHT {
                blend(&mut background, x, y, &image, 0, y + 1, image.width);
            }
        };
        overlay(part(12, 104, 272)?, 376);
        for i in 0..5 {
            overlay(part(7 + i, 8, 272)?, 448 + 6 * i);
        }
        overlay(part(6, 480, 272)?, 0);
        Ok(Self {
            background,
            menu: part(4, 648, 288)?,
            cursor,
        })
    }

    pub fn draw(&self, selected: usize) -> io::Result<Vec<u8>> {
        if selected >= ROWS.len() {
            return Err(invalid("title selection outside menu"));
        }
        let mut frame = self.background.clone();
        for (i, row) in ROWS.into_iter().enumerate() {
            // 216x48 cells: highlighted, normal, disabled. The pitch is only 33px.
            let u = if selected == i { 0 } else { 216 };
            for line in 0..48 {
                blend(
                    &mut frame,
                    281,
                    11 + i * 33 + line,
                    &self.menu,
                    u,
                    row * 48 + line,
                    199,
                );
            }
        }
        // Sample the cursor at destination pixel centers.
        for y in 0..17 {
            for x in 0..16 {
                let u = (2 * x + 1) * self.cursor.width / 32;
                let v = (2 * y + 1) * self.cursor.height / 34;
                blend(
                    &mut frame,
                    464 + x,
                    42 + selected * 33 + y,
                    &self.cursor,
                    u,
                    v,
                    1,
                );
            }
        }
        Ok(frame)
    }
}

/// All title layers are composited onto the opaque HEP background.
fn blend(frame: &mut [u8], x: usize, y: usize, image: &Surface, u: usize, v: usize, count: usize) {
    let start = (v * image.width + u) * 4;
    let dst = &mut frame[(y * WIDTH + x) * 4..];
    for (src, out) in image.pixels[start..start + count * 4]
        .chunks_exact(4)
        .zip(dst.chunks_exact_mut(4))
    {
        let alpha = u16::from(src[3]);
        if alpha != 0 {
            for i in 0..3 {
                out[i] = ((u16::from(src[i]) * alpha + u16::from(out[i]) * (255 - alpha) + 127)
                    / 255) as u8;
            }
        }
    }
}
