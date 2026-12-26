//! ULJM-05889 story viewport and DISP_PARTS overlays.
use crate::{
    Catalog,
    allpac::AllpacArchive,
    font::{self, Glyph, Metrics},
    images::{self, Images},
    invalid,
    layers::{Layer, Stage},
    parts, table,
};
pub(crate) mod gpu;
use gpu::{Asset, Gpu};
use knife_core::format::mzp::Mzp;
use roukaku_legacy_media::{composite::Raster, gim::Surface};
use std::{io, path::Path};

const WIDTH: usize = 480;
const HEIGHT: usize = 270;
const WHITE: [u8; 4] = [255; 4];

// 0x6ED30: rows are centered around 152 in the scene's 0.6-scale viewport.
pub(crate) fn choice_layout(count: usize) -> (i32, i32) {
    let step = 34.min(HEIGHT as i32 / count as i32);
    (
        (91 - step * count as i32 / 2).clamp(0, HEIGHT as i32 - step * count as i32),
        step,
    )
}

fn raster(surface: &Surface) -> io::Result<Raster<'_>> {
    Raster::new(&surface.pixels, surface.width, surface.height)
        .ok_or_else(|| invalid("invalid scene raster"))
}

struct Artwork {
    frame: Surface,
    window: Surface,
    name: Surface,
    choices: [Surface; 2],
    cursor: Surface,
}

impl Artwork {
    fn load(catalog: &Catalog, archive: &mut AllpacArchive) -> io::Result<Self> {
        let ordinal = catalog
            .lookup_05889(b"DISP_PARTS.MRG")
            .ok_or_else(|| invalid("missing DISP_PARTS"))?;
        let data = archive.read_member(catalog, ordinal, 16 << 20)?;
        let atlas = Mzp::new(&data).map_err(|_| invalid("invalid DISP_PARTS"))?;
        let load = |i| {
            images::decode(
                atlas
                    .get(i)
                    .ok_or_else(|| invalid("missing display part"))?,
            )
        };
        Ok(Self {
            frame: load(28)?,
            window: load(4)?,
            name: load(5)?,
            choices: [load(9)?, load(10)?],
            cursor: load(11)?,
        })
    }
}

struct Scene {
    background: i16,
    layers: [Layer; 32],
    scroll: [i16; 2],
    cell: usize,
    pixels: Vec<u8>,
}

#[derive(Default)]
struct Textures {
    background: Option<(i16, Surface)>,
    stands: [Option<(usize, images::Stand)>; 32],
}

pub struct Renderer {
    font: Vec<Surface>,
    art: Option<Artwork>,
    scene: Option<Scene>,
    cell: usize,
    textures: Textures,
}

impl Renderer {
    pub(crate) fn font(&self) -> &[Surface] {
        &self.font
    }

    pub fn new(root: &Path) -> io::Result<Self> {
        let mut font = parts::parts(&table(&root.join(font::BANKS[0]))?)?;
        // Font banks store seven-bit coverage; keep the raw PARTS reader lossless.
        for page in &mut font {
            for alpha in page.pixels.iter_mut().skip(3).step_by(4) {
                *alpha = alpha.saturating_mul(2);
            }
        }
        Ok(Self {
            font,
            art: None,
            scene: None,
            textures: Textures::default(),
            cell: 0,
        })
    }

    /// The player owns animation time, including pause and skip.
    pub fn set_animation_tick(&mut self, cell: usize) {
        self.cell = cell;
    }

    #[allow(clippy::too_many_arguments)]
    pub fn draw(
        &mut self,
        catalog: &Catalog,
        archive: &mut AllpacArchive,
        background: i16,
        stage: &Stage,
        speaker: &[u8],
        text: &[u8],
        colors: &[(usize, [u8; 3])],
        choices: &[Vec<u8>],
        selected: Option<usize>,
        mut gpu: Option<&mut Gpu>,
    ) -> io::Result<Vec<u8>> {
        if self.art.is_none() {
            self.art = Some(Artwork::load(catalog, archive)?);
        }
        let art = self.art.as_ref().unwrap();
        if let Some(target) = gpu.as_deref_mut() {
            compose(
                catalog,
                archive,
                background,
                stage,
                self.cell,
                &mut self.textures,
                Some(target),
            )?;
            target.sprite(
                Asset::Frame,
                &art.frame,
                [0, 0, 480, 272],
                [0, -16, 480 * 16, 272 * 16],
                WHITE,
            )?;
        } else if self.scene.as_ref().is_none_or(|s| {
            s.background != background
                || s.layers != stage.layers
                || s.scroll != stage.scroll
                || s.cell != self.cell
        }) {
            let mut pixels = compose(
                catalog,
                archive,
                background,
                stage,
                self.cell,
                &mut self.textures,
                None,
            )?;
            // The native PSP textures are 272 rows high; the host sees the middle 270.
            raster(&art.frame)?.modulated_region(
                &mut pixels,
                WIDTH,
                (0, -1),
                [0, 0, 480, 272],
                WHITE,
            );
            self.scene = Some(Scene {
                background,
                layers: stage.layers,
                scroll: stage.scroll,
                cell: self.cell,
                pixels,
            });
        }
        let mut pixels = if gpu.is_some() {
            Vec::new()
        } else {
            self.scene.as_ref().unwrap().pixels.clone()
        };
        let mut canvas = Canvas {
            gpu,
            pixels: &mut pixels,
            font: &self.font,
        };
        if !text.is_empty() || !speaker.is_empty() {
            canvas.overlay(Asset::Window, &art.window, 0, 147, 128)?;
            if !speaker.is_empty() {
                canvas.overlay(Asset::Name, &art.name, 0, 154, 128)?;
                canvas.line(speaker, Metrics::NAME, Some(32.0), 163, 0, &[])?;
            }
            let mut y = 199;
            let mut start = 0;
            let mut i = 0;
            while i < text.len() && text[i] != 0 {
                if matches!(text[i], b'^' | b'\n' | b'\r') {
                    canvas.line(
                        &text[start..i],
                        Metrics::DIALOGUE,
                        Some(9.0),
                        y,
                        start,
                        colors,
                    )?;
                    y += 22;
                    i += if text[i..].starts_with(b"\r\n") { 2 } else { 1 };
                    start = i;
                } else {
                    // A Shift-JIS trail byte can itself be '^'.
                    i += font::glyph(&text[i..])?.unwrap().bytes;
                }
            }
            canvas.line(
                &text[start..i],
                Metrics::DIALOGUE,
                Some(9.0),
                y,
                start,
                colors,
            )?;
            if choices.is_empty() {
                sprite(
                    canvas.pixels,
                    canvas.gpu.as_deref_mut(),
                    Asset::Cursor,
                    &art.cursor,
                    [0, 0, 32, 32],
                    [445 * 16, 242 * 16, 24 * 16, 24 * 16],
                    WHITE,
                )?;
            }
        }
        if !choices.is_empty() {
            if selected.is_some_and(|row| row >= choices.len()) || choices.len() > HEIGHT / 30 {
                return Err(invalid("invalid choice layout"));
            }
            let (top, step) = choice_layout(choices.len());
            for (i, choice) in choices.iter().enumerate() {
                let y = top + i as i32 * step;
                let plate = &art.choices[usize::from(selected == Some(i))];
                sprite(
                    canvas.pixels,
                    canvas.gpu.as_deref_mut(),
                    Asset::Choice(selected == Some(i)),
                    plate,
                    [0, 0, 448, 40],
                    [16 * 16, y * 16, 448 * 16, step * 16],
                    WHITE,
                )?;
                let metrics = Metrics {
                    scale_x: 0.94,
                    scale_y: 0.8,
                    spacing: 0,
                };
                canvas.line(choice, metrics, Some(46.0), y + (step - 13) / 2, 0, &[])?;
            }
        }
        Ok(pixels)
    }
}

fn compose(
    catalog: &Catalog,
    archive: &mut AllpacArchive,
    background: i16,
    stage: &Stage,
    cell: usize,
    textures: &mut Textures,
    mut gpu: Option<&mut Gpu>,
) -> io::Result<Vec<u8>> {
    // Motion invalidates the composite every frame, not the decoded MZPs.
    let mut images = None;
    if background == -1 {
        textures.background = None;
    } else if textures
        .background
        .as_ref()
        .is_none_or(|(id, _)| *id != background)
    {
        let index = Images::new(catalog)?;
        textures.background = Some((background, index.background(archive, background)?));
        images = Some(index);
    }
    let mut pixels = if gpu.is_some() {
        Vec::new()
    } else {
        vec![255; WIDTH * HEIGHT * 4]
    };
    if let Some((_, bg)) = &textures.background {
        let width = bg.width.min(480);
        let height = width * 3 / 4;
        if height == 0 || height > bg.height {
            return Err(invalid("invalid story background extent"));
        }
        let [sx, sy] = stage.scroll;
        sprite(
            &mut pixels,
            gpu.as_deref_mut(),
            Asset::Background(background),
            bg,
            [0, 0, bg.width as i32, bg.height as i32],
            [
                60 * 16 + i32::from(sx) * 9,
                -16 + i32::from(sy) * 272 / 30,
                bg.width as i32 * 360 * 16 / width as i32,
                bg.height as i32 * 272 * 16 / height as i32,
            ],
            WHITE,
        )?;
    }
    for (layer, cached) in stage.layers.iter().zip(&mut textures.stands) {
        let Some(member) = layer.member else {
            *cached = None;
            continue;
        };
        if layer.alpha == 0 {
            continue;
        }
        let tint = [255, 255, 255, layer.alpha];
        let name = catalog
            .names
            .get(member)
            .ok_or_else(|| invalid("unknown stand ordinal"))?;
        if cached.as_ref().is_none_or(|(id, _)| *id != member) {
            if images.is_none() {
                images = Some(Images::new(catalog)?);
            }
            let index = images.as_ref().unwrap();
            *cached = Some((member, index.stand(archive, name)?));
        }
        let stand = &cached.as_ref().unwrap().1;
        // STPS has already converted script coordinates into a 640 x 480 space.
        let x = 60 * 16 + i32::from(layer.x) * 9;
        let y = -16 + i32::from(layer.y) * 272 / 30;
        let fg = &stand.foreground;
        use crate::profile::animation::{self, Track};
        match Track::for_name(name) {
            Some(Track::Captions) => {
                if (fg.width, fg.height) != (416, 896) {
                    return Err(invalid("invalid prologue animation atlas"));
                }
                for (row, dx, dy, opacity) in animation::captions(cell) {
                    let alpha = (u16::from(opacity) * u16::from(layer.alpha) / 255) as u8;
                    sprite(
                        &mut pixels,
                        gpu.as_deref_mut(),
                        Asset::Stand(member, false),
                        fg,
                        [0, row * 64, 416, 64],
                        [x + dx, y + dy, 416 * 12, 64 * 272 * 16 / 360],
                        [255, 255, 255, alpha],
                    )?;
                }
            }
            Some(Track::Sequence) => {
                if (fg.width, fg.height) != (480, 1344) {
                    return Err(invalid("invalid character animation atlas"));
                }
                let row = animation::sequence_row(cell);
                sprite(
                    &mut pixels,
                    gpu.as_deref_mut(),
                    Asset::Stand(member, false),
                    fg,
                    [0, row * 448, 480, 448],
                    [x, y, 480 * 12, 448 * 272 * 16 / 360],
                    tint,
                )?;
            }
            None => {
                for part in stand.body.iter().chain(std::iter::once(fg)) {
                    let (w, h) = (part.width as i32, part.height as i32);
                    sprite(
                        &mut pixels,
                        gpu.as_deref_mut(),
                        Asset::Stand(member, !std::ptr::eq(part, fg)),
                        part,
                        [0, 0, w, h],
                        [x, y, w * 12, h * 272 * 16 / 360],
                        tint,
                    )?;
                }
            }
        }
    }
    Ok(pixels)
}

pub(crate) fn sprite(
    pixels: &mut [u8],
    gpu: Option<&mut Gpu>,
    key: Asset,
    source: &Surface,
    crop: [i32; 4],
    dest: [i32; 4],
    tint: [u8; 4],
) -> io::Result<()> {
    if let Some(gpu) = gpu {
        gpu.sprite(key, source, crop, dest, tint)
    } else {
        raster(source)?.sprite(pixels, WIDTH, crop, dest, tint);
        Ok(())
    }
}

struct Canvas<'a> {
    gpu: Option<&'a mut Gpu>,
    pixels: &'a mut [u8],
    font: &'a [Surface],
}

impl Canvas<'_> {
    fn overlay(
        &mut self,
        key: Asset,
        surface: &Surface,
        x: i32,
        y: i32,
        opacity: u8,
    ) -> io::Result<()> {
        if let Some(gpu) = self.gpu.as_deref_mut() {
            let (w, h) = (surface.width as i32, surface.height as i32);
            return gpu.sprite(
                key,
                surface,
                [0, 0, w, h],
                [x * 16, y * 16, w * 16, h * 16],
                [255, 255, 255, opacity],
            );
        }
        raster(surface)?.modulated_region(
            self.pixels,
            WIDTH,
            (x, y),
            [0, 0, surface.width, surface.height],
            [255, 255, 255, opacity],
        );
        Ok(())
    }

    fn line(
        &mut self,
        text: &[u8],
        metrics: Metrics,
        left: Option<f32>,
        y: i32,
        mut offset: usize,
        mut colors: &[(usize, [u8; 3])],
    ) -> io::Result<()> {
        let mut tint = WHITE;
        let scale = 0.75;
        let x = match left {
            Some(x) => x,
            None => (WIDTH as f32 - metrics.layout(text, 0.0, |_, _| Ok(()))? * scale) / 2.0,
        };
        metrics.layout(text, 0.0, |g, pen| {
            while let Some(&(at, rgb)) = colors.first()
                && at <= offset
            {
                tint[..3].copy_from_slice(&rgb);
                colors = &colors[1..];
            }
            offset += g.bytes;
            let page = self
                .font
                .get(g.page)
                .ok_or_else(|| invalid("missing font page"))?;
            g.row(self.font, Glyph::HEIGHT - 1)?;
            sprite(
                self.pixels,
                self.gpu.as_deref_mut(),
                Asset::Glyph(g.page, [tint[0], tint[1], tint[2]]),
                page,
                [g.u as i32, g.v as i32, g.width as i32, Glyph::HEIGHT as i32],
                [
                    ((x + pen * scale) * 16.0).round() as i32,
                    y * 16,
                    (g.width as f32 * metrics.scale_x * 12.0).round() as i32,
                    (Glyph::HEIGHT as f32 * metrics.scale_y * 12.0).round() as i32,
                ],
                tint,
            )?;
            Ok(())
        })?;
        Ok(())
    }
}
