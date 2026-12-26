//! ULJM-05889 EVCL (action 9, 0x5d56c..0x5df38).
use crate::render::gpu::{Asset, Gpu};
use crate::{Catalog, allpac::AllpacArchive, images, invalid};
use knife_core::format::mzp::Mzp;
use roukaku_legacy_media::{composite::Raster, gim::Surface};
use std::io;

const WIDTH: usize = 480;
const HEIGHT: usize = 270;
const POSITIONS: [(i32, i32); 5] = [(103, 64), (139, 64), (247, 64), (283, 64), (169, 125)];

pub struct Calendar {
    background: Surface,
    atlas: Surface,
    frame: Surface,
    old: [i16; 5],
    new: [i16; 5],
    progress: [f32; 5],
    fade: f32,
    elapsed: u16,
}

fn fields(date: i16, weekday: i16) -> io::Result<[i16; 5]> {
    if !(0..=9999).contains(&date) || !(-1..=7).contains(&weekday) {
        return Err(invalid("EVCL index outside calendar atlas"));
    }
    let tens = |n| if n == 0 { -1 } else { n };
    Ok([
        tens(date / 1000),
        date / 100 % 10,
        tens(date / 10 % 10),
        date % 10,
        weekday,
    ])
}

fn raster(image: &Surface) -> io::Result<Raster<'_>> {
    Raster::new(&image.pixels, image.width, image.height)
        .ok_or_else(|| invalid("invalid EVCL raster"))
}

impl Calendar {
    pub fn new(
        catalog: &Catalog,
        archive: &mut AllpacArchive,
        [date, weekday, previous, previous_weekday]: [i16; 4],
    ) -> io::Result<Self> {
        let new = fields(date, weekday)?;
        let old = fields(previous, previous_weekday)?;
        let mut progress = std::array::from_fn(|i| if new[i] == old[i] { 1.0 } else { 0.0 });
        // A changed tens digit also rolls the units, even if those digits match.
        for i in [0, 2] {
            if new[i] != old[i] {
                progress[i + 1] = 0.0;
            }
        }

        let mut load = |name: &[u8]| -> io::Result<Vec<u8>> {
            let ordinal = catalog
                .lookup_05889(name)
                .ok_or_else(|| invalid("missing EVCL resource"))?;
            archive.read_member(catalog, ordinal, 16 << 20)
        };
        let data = load(b"DISP_PARTS.MRG")?;
        let display = Mzp::new(&data).map_err(|_| invalid("invalid DISP_PARTS"))?;
        let frame = part(&display, 28, (480, 272))?;
        let data = load(b"CALENDER_PARTS.MRG")?;
        let parts = Mzp::new(&data).map_err(|_| invalid("invalid CALENDER_PARTS"))?;
        Ok(Self {
            frame,
            background: part(&parts, 0, (380, 240))?,
            atlas: part(&parts, 1, (336, 128))?,
            old,
            new,
            progress,
            fade: 1.0,
            elapsed: 0,
        })
    }

    /// One native update. Input is sampled only between the two fades (0x5d8e0).
    pub fn tick(&mut self, skip: bool) -> bool {
        if self.elapsed > 300 {
            self.fade = (self.fade + 0.016).min(1.0);
            return self.fade >= 1.0;
        }
        if self.fade > 0.0 {
            self.fade = (self.fade - 0.016).max(0.0);
            return false;
        }
        self.elapsed += 1;
        if skip {
            self.progress.fill(1.0);
            self.elapsed = 301;
        } else {
            for (i, p) in self.progress.iter_mut().enumerate() {
                if self.elapsed > 60 + 10 * i as u16 {
                    *p = (*p + 0.02).min(1.0);
                }
            }
        }
        false
    }

    pub fn draw(&self, mut gpu: Option<&mut Gpu>) -> io::Result<Vec<u8>> {
        let mut pixels = if gpu.is_some() {
            Vec::new()
        } else {
            vec![255; WIDTH * HEIGHT * 4]
        };
        let opacity = 1.0 - self.fade;
        if opacity > 0.0 {
            // Crop one scanline at each edge of the native 480x272 viewport.
            if let Some(target) = gpu.as_deref_mut() {
                target.image(
                    Asset::Calendar,
                    &self.background,
                    0,
                    -65,
                    (opacity * 255.) as u8,
                )?;
            } else {
                raster(&self.background)?.modulated_region(
                    &mut pixels,
                    WIDTH,
                    (0, -65),
                    [0, 0, 380, 240],
                    [255, 255, 255, (opacity * 255.0) as u8],
                );
            }
            for (i, (x, y)) in POSITIONS.into_iter().enumerate() {
                let p = self.progress[i];
                let (value, displacement) = if p < 0.5 {
                    (self.old[i], 120.0 * p * p)
                } else {
                    (self.new[i], -120.0 * (1.0 - p) * (1.0 - p))
                };
                // Weekday zero has an empty source rectangle at 0x941dc.
                if value < 0 || (i == 4 && value == 0) {
                    continue;
                }
                let (u, v, w, h) = if i == 4 {
                    (48 * (i32::from(value) - 1), 64, 48, 48)
                } else {
                    (32 * i32::from(value), 0, 32, 64)
                };
                let alpha = opacity * (2.0 * p - 1.0).abs();
                crate::render::sprite(
                    &mut pixels,
                    gpu.as_deref_mut(),
                    Asset::CalendarAtlas,
                    &self.atlas,
                    [u, v, w, h],
                    [
                        x * 16,
                        (y - 1) * 16 + (displacement * 16.0) as i32,
                        w * 16,
                        h * 16,
                    ],
                    [255, 255, 255, (alpha * 255.0) as u8],
                )?;
            }
        }
        if let Some(target) = gpu {
            target.image(Asset::CalendarFrame, &self.frame, 0, -1, 255)?;
            return Ok(Vec::new());
        }
        raster(&self.frame)?.modulated_region(
            &mut pixels,
            WIDTH,
            (0, -1),
            [0, 0, 480, 272],
            [255; 4],
        );
        Ok(pixels)
    }
}

fn part(parts: &Mzp<'_>, index: usize, size: (usize, usize)) -> io::Result<Surface> {
    let image = images::decode(
        parts
            .get(index)
            .ok_or_else(|| invalid("missing EVCL part"))?,
    )?;
    if (image.width, image.height) != size {
        return Err(invalid("unexpected EVCL part dimensions"));
    }
    Ok(image)
}
