//! Story overlay. The session supplies the unmodified story frame and the active font.
use crate::{
    Catalog,
    allpac::AllpacArchive,
    confirmation::Prompt,
    font::{Glyph, Metrics},
    images, invalid,
    menu::{Controller, Outcome, Request, Screen},
};
use knife_core::format::mzp::Mzp;
use roukaku_legacy_media::{composite::Raster, gim::Surface};
use shinki_emu_formats::psp::Pad;
use std::io;

const WIDTH: usize = 480;
const NO_DATA: &[u8] = b"\x82\x6d\x82\x6e\x81\x40\x82\x63\x82\x60\x82\x73\x82\x60";
// Shift-JIS runs use the same glyph mapping as the story text.
const HINTS: [&[u8]; 7] = [
    b"\x83\x5a\x81\x5b\x83\x75\x82\xb5\x82\xdc\x82\xb7",
    b"\x83\x8d\x81\x5b\x83\x68\x82\xb5\x82\xdc\x82\xb7",
    b"\x8a\xc2\x8b\xab\x90\xdd\x92\xe8\x82\xf0\x8d\x73\x82\xa2\x82\xdc\x82\xb7",
    b"\x83\x56\x83\x58\x83\x65\x83\x80\x83\x66\x81\x5b\x83\x5e\x82\xf0\x83\x5a\x81\x5b\x83\x75\x82\xb5\x82\xdc\x82\xb7",
    b"\x83\x56\x83\x58\x83\x65\x83\x80\x83\x66\x81\x5b\x83\x5e\x82\xf0\x83\x8d\x81\x5b\x83\x68\x82\xb5\x82\xdc\x82\xb7",
    b"\x83\x5e\x83\x43\x83\x67\x83\x8b\x82\xc9\x96\xdf\x82\xe8\x82\xdc\x82\xb7",
    b"\x83\x81\x83\x6a\x83\x85\x81\x5b\x82\xf0\x95\xc2\x82\xb6\x82\xdc\x82\xb7",
];

pub struct StoryMenu {
    pub controller: Controller,
    pub page: usize,
    pub entries: [Option<Vec<u8>>; 8],
    menu: [Surface; 2],
    save: [Surface; 10],
    hint: Surface,
    divider: Surface,
    warning: Surface,
    buttons: [Surface; 2],
    cursor: Surface,
}

impl StoryMenu {
    pub fn new(catalog: &Catalog, archive: &mut AllpacArchive) -> io::Result<Self> {
        let ordinal = |name: &[u8]| {
            catalog
                .lookup_05889(name)
                .ok_or_else(|| invalid("missing story menu resource"))
        };
        let mut atlas = |name: &[u8]| archive.read_member(catalog, ordinal(name)?, 16 << 20);
        let part = |data: &[u8], i, w, h| {
            let parts = Mzp::new(data).map_err(|_| invalid("invalid menu atlas"))?;
            let image = images::decode(parts.get(i).ok_or_else(|| invalid("missing menu part"))?)?;
            if (image.width, image.height) != (w, h) {
                return Err(invalid("unexpected menu part size"));
            }
            Ok(image)
        };
        let menu = {
            let d = atlas(b"MENU_PARTS.MRG")?;
            [part(&d, 0, 184, 266)?, part(&d, 1, 432, 256)?]
        };
        let save = {
            let d = atlas(b"SAVE_PARTS.MRG")?;
            [
                part(&d, 11, 640, 435)?,
                part(&d, 0, 640, 435)?,
                part(&d, 1, 312, 66)?,
                part(&d, 2, 312, 66)?,
                part(&d, 3, 592, 34)?,
                part(&d, 4, 592, 34)?,
                part(&d, 8, 592, 34)?,
                part(&d, 9, 592, 34)?,
                part(&d, 5, 528, 48)?,
                part(&d, 6, 480, 120)?,
            ]
        };
        let display = atlas(b"DISP_PARTS.MRG")?;
        let mut image = |name: &[u8]| images::read_allpac_image(archive, catalog, ordinal(name)?);
        Ok(Self {
            controller: Controller::story(),
            page: 0,
            entries: Default::default(),
            menu,
            save,
            hint: part(&display, 20, 256, 22)?,
            divider: part(&display, 58, 192, 24)?,
            warning: image(b"WARNING.MZP")?,
            buttons: [image(b"YES.MZP")?, image(b"NO.MZP")?],
            cursor: image(b"ACURSOR02.MZP")?,
        })
    }

    pub fn press(&mut self, pad: &Pad) -> Outcome {
        use shinki_emu_formats::psp::Button;
        if let Screen::Slots { load, .. } = self.controller.screen() {
            let pages = if load { 10 } else { 9 };
            if pad.pressed == Button::Left as u32 || pad.pressed == Button::Right as u32 {
                self.page = (self.page
                    + if pad.pressed == Button::Left as u32 {
                        pages - 1
                    } else {
                        1
                    })
                    % pages;
                return Outcome::Changed;
            }
        }
        let result = self.controller.input(pad, |i| self.entries[i].is_some());
        if matches!(self.controller.screen(), Screen::Slots { load: false, .. }) && self.page == 9 {
            self.page = 0;
        }
        result
    }

    pub fn notice(&self, frame: &mut [u8], font: &[Surface], text: &[u8]) -> io::Result<()> {
        let mut canvas = Canvas { frame, font };
        self.panel(&mut canvas, [68, 80, 344, 96])?;
        canvas.text(text, 96, 119, 14, 16, [255; 4])
    }

    pub fn draw(&self, frame: &mut [u8], font: &[Surface]) -> io::Result<()> {
        if frame.len() != WIDTH * 270 * 4 {
            return Err(invalid("invalid menu frame"));
        }
        let mut c = Canvas { frame, font };
        let screen = self.controller.screen();
        match screen {
            Screen::Story | Screen::TitleSystemLoad => return Ok(()),
            Screen::Menu(i) => return self.list(&mut c, i, true),
            Screen::Slots { load, row } => return self.slots(&mut c, load, row),
            Screen::EmptySlot(row) => {
                self.slots(&mut c, true, row)?;
                self.panel(&mut c, [81, 101, 329, 79])?;
                return c.text(b"\x83\x5a\x81\x5b\x83\x75\x83\x66\x81\x5b\x83\x5e\x82\xaa\x82\xa0\x82\xe8\x82\xdc\x82\xb9\x82\xf1\x81\x42", 162, 118, 12, 14, [255; 4]);
            }
            Screen::Confirm(req) | Screen::Pending(req) => match req {
                Request::Save(row) => self.slots(&mut c, false, row)?,
                Request::Load(row) => self.slots(&mut c, true, row)?,
                Request::SaveSystem => self.list(&mut c, 3, false)?,
                Request::LoadSystem if !self.controller.from_title() => {
                    self.list(&mut c, 4, false)?
                }
                Request::LoadSystem => {}
            },
        }
        let Some(prompt) = self.controller.prompt() else {
            return Ok(());
        };
        let text: &[u8] = match prompt {
            Prompt::NewSlot => b"\x83\x5a\x81\x5b\x83\x75\x82\xb5\x82\xdc\x82\xb7\x82\xa9\x81\x48",
            Prompt::ReplaceSlot => b"\x8f\xe3\x8f\x91\x82\xab\x82\xb5\x82\xdc\x82\xb7\x82\xa9\x81\x48",
            Prompt::LoadSlot => b"\x83\x8d\x81\x5b\x83\x68\x82\xb5\x82\xdc\x82\xb7\x82\xa9\x81\x48",
            Prompt::ReplaceSystem => b"\x83\x56\x83\x58\x83\x65\x83\x80\x83\x66\x81\x5b\x83\x5e\x82\xf0\x8f\xe3\x8f\x91\x82\xab\x82\xb5\x82\xdc\x82\xb7\x82\xa9\x81\x48",
            Prompt::LoadSystem => b"\x83\x56\x83\x58\x83\x65\x83\x80\x83\x66\x81\x5b\x83\x5e\x82\xf0\x83\x8d\x81\x5b\x83\x68\x82\xb5\x82\xdc\x82\xb7\x82\xa9\x81\x48",
            Prompt::Reinstall => return Err(invalid("unexpected story prompt")),
        };
        self.panel(&mut c, [68, 60, 344, 97])?;
        c.text(text, 240 - text.len() as i32 * 13 / 4, 80, 13, 12, [255; 4])?;
        c.image(&self.divider, [110, 125, 260, 15])?;
        let selected = usize::from(self.controller.selected_yes() == Some(false));
        for (i, button) in self.buttons.iter().enumerate() {
            let x = 194 + i as i32 * 92;
            c.sprite(
                button,
                [0, if selected == i { 0 } else { 52 }, 72, 52],
                [x - 27, 117, 54, 31],
                [255; 4],
            )?;
        }
        c.image(&self.cursor, [205 + selected as i32 * 92, 134, 15, 16])
    }

    fn list(&self, c: &mut Canvas<'_>, selected: usize, active: bool) -> io::Result<()> {
        c.image(&self.menu[0], [346, 4, 138, 162])?;
        for i in 0..7 {
            let u = if active && i == selected { 144 } else { 0 };
            c.sprite(
                &self.menu[1],
                [u, i as i32 * 32, 144, 32],
                [361, 26 + i as i32 * 116 / 6, 108, 20],
                [255; 4],
            )?;
        }
        if active {
            let y = 44 + selected as i32 * 116 / 6;
            c.image(&self.cursor, [465, y - 1, 15, 16])?;
            let hint = HINTS[selected];
            let w = hint.len() as i32 * 11 / 2;
            c.image(&self.hint, [354 - w, y + 2, w + 30, 15])?;
            c.text(hint, 369 - w, y + 4, 11, 11, [255; 4])?;
        }
        Ok(())
    }

    fn slots(&self, c: &mut Canvas<'_>, load: bool, row: usize) -> io::Result<()> {
        let mode = usize::from(load);
        c.image(&self.save[mode], [0, 11, 480, 263])?;
        c.image(&self.save[2 + mode], [129, -4, 234, 40])?;
        let mut y = 35;
        for i in 0..8 {
            let expanded = i == row;
            let bar = &self.save[4 + mode * 2 + usize::from(expanded)];
            c.image(bar, [18, y, 444, if expanded { 51 } else { 21 }])?;
            let number = (self.page * 8 + i + 1) as u8;
            let index = match self.page {
                8 => [b'Q', b'1' + i as u8],
                9 => [b'A', b'1' + i as u8],
                _ => [b'0' + number / 10, b'0' + number % 10],
            };
            c.text(&index, 21, y + 3, 13, 14, [255, 237, 175, 255])?;
            let label = self.entries[i].as_deref().unwrap_or(NO_DATA);
            c.text(label, 40, y + 3, 13, 14, [199, 255, 225, 255])?;
            y += if expanded { 52 } else { 22 };
        }
        c.image(&self.save[8], [47, 238, 396, 29])?;
        for i in 0..10 {
            let (x, w) = match i {
                0..=7 => (40 * i, 40),
                8 => (320, 80),
                _ => (400, 80),
            };
            let v = if self.page == i as usize { 80 } else { 0 };
            c.sprite(
                &self.save[9],
                [x, v, w, 40],
                [59 + x * 3 / 4, 240, w * 3 / 4, 25],
                [255; 4],
            )?;
        }
        Ok(())
    }

    // WARNING.MZP has fixed rounded corners and a snowflake in the upper right.
    fn panel(&self, c: &mut Canvas<'_>, [x, y, w, h]: [i32; 4]) -> io::Result<()> {
        for (u, sw, dx, dw) in [
            (0, 76, x, 57),
            (76, 1, x + 57, w - 114),
            (76, 76, x + w - 57, 57),
        ] {
            for (v, sh, dy, dh) in [
                (0, 72, y, 39),
                (72, 1, y + 39, h - 78),
                (72, 72, y + h - 39, 39),
            ] {
                c.sprite(&self.warning, [u, v, sw, sh], [dx, dy, dw, dh], [255; 4])?;
            }
        }
        Ok(())
    }
}

struct Canvas<'a> {
    frame: &'a mut [u8],
    font: &'a [Surface],
}

impl Canvas<'_> {
    fn image(&mut self, image: &Surface, dest: [i32; 4]) -> io::Result<()> {
        self.sprite(
            image,
            [0, 0, image.width as i32, image.height as i32],
            dest,
            [255; 4],
        )
    }

    fn sprite(
        &mut self,
        image: &Surface,
        src: [i32; 4],
        dest: [i32; 4],
        color: [u8; 4],
    ) -> io::Result<()> {
        Raster::new(&image.pixels, image.width, image.height)
            .ok_or_else(|| invalid("invalid menu raster"))?
            .sprite(self.frame, WIDTH, src, dest.map(|n| n * 16), color);
        Ok(())
    }

    fn text(
        &mut self,
        text: &[u8],
        x: i32,
        y: i32,
        w: i32,
        h: i32,
        color: [u8; 4],
    ) -> io::Result<()> {
        let metrics = Metrics {
            scale_x: w as f32 / 22.0,
            scale_y: h as f32 / 22.0,
            spacing: 0,
        };
        metrics.layout(text, x as f32, |g, pen| {
            g.row(self.font, Glyph::HEIGHT - 1)?;
            let page = &self.font[g.page];
            Raster::new(&page.pixels, page.width, page.height)
                .ok_or_else(|| invalid("invalid menu font"))?
                .sprite(
                    self.frame,
                    WIDTH,
                    [g.u as i32, g.v as i32, g.width as i32, Glyph::HEIGHT as i32],
                    [
                        (pen * 16.0).round() as i32,
                        y * 16,
                        g.width as i32 * w * 16 / 22,
                        h * 16,
                    ],
                    color,
                );
            Ok(())
        })?;
        Ok(())
    }
}
