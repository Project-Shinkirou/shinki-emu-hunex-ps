//! ULJM-05889 startup, title prompt and clean-profile menu.
use crate::render::gpu::{Asset, Gpu};
use crate::{Catalog, allpac::AllpacArchive, images, invalid};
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
    layers: Vec<(Surface, i32, i32)>,
    prompt_start: usize,
    background: Vec<u8>,
    prompt: Vec<u8>,
    start: Surface,
    menu: Surface,
    cursor: Surface,
}

impl Title {
    pub fn new(catalog: &Catalog, archive: &mut AllpacArchive) -> io::Result<Self> {
        let ordinal = |name: &[u8]| -> io::Result<usize> {
            catalog
                .lookup_05889(name)
                .ok_or_else(|| invalid("missing title resource"))
        };
        let bg = images::read_allpac_image(archive, catalog, ordinal(b"TITLE_BG0.MZP")?)?;
        let cursor = images::read_allpac_image(archive, catalog, ordinal(b"ACURSOR02.MZP")?)?;
        if (bg.width, bg.height) != (WIDTH, 272) || (cursor.width, cursor.height) != (20, 28) {
            return Err(invalid("unexpected title background or pointer size"));
        }
        let bytes = archive.read_member(catalog, ordinal(b"TITLE_PARTS.MRG")?, 4 << 20)?;
        let parts = Mzp::new(&bytes).map_err(|_| invalid("invalid TITLE_PARTS.MRG"))?;
        let part = |i, width, height| {
            let image = images::decode(parts.get(i).ok_or_else(|| invalid("missing title part"))?)?;
            if (image.width, image.height) != (width, height) {
                return Err(invalid("unexpected title part size"));
            }
            Ok(image)
        };
        // Native 480x272 textures lose one scanline at each edge in the host frame.
        let mut background = bg.pixels.clone();
        let mut layers = vec![(bg, 0, -1)];
        background.copy_within(WIDTH * 4..(HEIGHT + 1) * WIDTH * 4, 0);
        background.truncate(WIDTH * HEIGHT * 4);
        let mut overlay = |image: Surface, x| {
            for y in 0..HEIGHT {
                blend(&mut background, x, y, &image, 0, y + 1, image.width);
            }
            layers.push((image, x as i32, -1));
        };
        overlay(part(12, 104, 272)?, 376);
        for i in 0..5 {
            overlay(part(7 + i, 8, 272)?, 448 + 6 * i);
        }
        overlay(part(6, 480, 272)?, 0);
        let prompt_start = layers.len();
        let mut prompt = background.clone();
        for (index, w, h, x, y) in [(1, 304, 107, -17, 168), (3, 256, 28, 231, -5)] {
            let image = part(index, w, h)?;
            roukaku_legacy_media::composite::Raster::new(&image.pixels, w, h)
                .ok_or_else(|| invalid("invalid title artwork"))?
                .modulated_region(&mut prompt, WIDTH, (x, y), [0, 0, w, h], [255; 4]);
            layers.push((image, x, y));
        }
        Ok(Self {
            layers,
            prompt_start,
            background,
            prompt,
            start: part(2, 144, 22)?,
            menu: part(4, 648, 288)?,
            cursor,
        })
    }

    fn layers(&self, target: &mut Gpu, prompt: bool) -> io::Result<()> {
        let count = if prompt {
            self.layers.len()
        } else {
            self.prompt_start
        };
        for (i, (surface, x, y)) in self.layers[..count].iter().enumerate() {
            target.image(Asset::Title(i), surface, *x, *y, 255)?;
        }
        Ok(())
    }

    pub fn standby(&self, tick: u32, gpu: Option<&mut Gpu>) -> io::Result<Vec<u8>> {
        let alpha = (tick % 120).abs_diff(60) * 255 / 60;
        if let Some(target) = gpu {
            self.layers(target, true)?;
            target.image(Asset::TitleStart, &self.start, 333, 120, alpha as u8)?;
            return Ok(Vec::new());
        }
        let mut frame = self.prompt.clone();
        roukaku_legacy_media::composite::Raster::new(&self.start.pixels, 144, 22)
            .ok_or_else(|| invalid("invalid start prompt"))?
            .modulated_region(
                &mut frame,
                WIDTH,
                (333, 120),
                [0, 0, 144, 22],
                [255, 255, 255, alpha as u8],
            );
        Ok(frame)
    }

    pub fn splash(catalog: &Catalog, root: &std::path::Path, index: usize) -> io::Result<Vec<u8>> {
        let member = catalog
            .parts
            .get(index)
            .filter(|m| m.length <= 4 << 20)
            .ok_or_else(|| invalid("missing startup surface"))?;
        let mut file = File::open(root.join("parts.mrg"))?;
        let mut data = vec![0; member.length as usize];
        member.reader(&mut file)?.read_exact(&mut data)?;
        let mut surfaces = crate::parts::parts(&data)?;
        let mut image = surfaces
            .pop()
            .filter(|s| s.width == 480 && s.height == 272)
            .ok_or_else(|| invalid("invalid startup surface"))?;
        image
            .pixels
            .copy_within(WIDTH * 4..(HEIGHT + 1) * WIDTH * 4, 0);
        image.pixels.truncate(WIDTH * HEIGHT * 4);
        for p in image.pixels.chunks_exact_mut(4) {
            let a = u16::from(p[3].saturating_mul(2));
            for v in &mut p[..3] {
                *v = (255 - (255 - u16::from(*v)) * a / 255) as u8;
            }
            p[3] = 255;
        }
        Ok(image.pixels)
    }

    pub fn draw(&self, selected: usize, gpu: Option<&mut Gpu>) -> io::Result<Vec<u8>> {
        if selected >= ROWS.len() {
            return Err(invalid("title selection outside menu"));
        }
        if let Some(target) = gpu {
            self.layers(target, false)?;
            for (i, row) in ROWS.into_iter().enumerate() {
                let u = if selected == i { 0 } else { 216 };
                target.sprite(
                    Asset::TitleMenu,
                    &self.menu,
                    [u, row as i32 * 48, 199, 48],
                    [281 * 16, (11 + i as i32 * 33) * 16, 199 * 16, 48 * 16],
                    [255; 4],
                )?;
            }
            target.sprite(
                Asset::TitleCursor,
                &self.cursor,
                [0, 0, 20, 28],
                [464 * 16, (42 + selected as i32 * 33) * 16, 16 * 16, 17 * 16],
                [255; 4],
            )?;
            return Ok(Vec::new());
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
