//! A session-local, hosted sprite stream. Keep source textures alive across
//! motion and dialogue ticks. Never register a flattened frame for upscaling.
use roukaku_legacy_media::gim::Surface;
use std::io;

#[cfg(not(target_arch = "wasm32"))]
mod hosted;
#[cfg(not(target_arch = "wasm32"))]
pub(crate) use hosted::Hosted;

#[derive(Clone, Copy, Eq, PartialEq, Hash)]
pub(crate) enum Asset {
    Title(usize),
    TitleMenu,
    TitleCursor,
    TitleStart,
    Calendar,
    CalendarAtlas,
    CalendarFrame,
    Background(i16),
    Stand(usize, bool),
    Frame,
    Window,
    Name,
    Choice(bool),
    Cursor,
    Glyph(usize, [u8; 3]),
}

// The browser renderer never negotiates a native GPU service.
pub(crate) type Gpu = dyn Layers;
pub(crate) trait Layers {
    fn sprite(
        &mut self,
        key: Asset,
        image: &Surface,
        crop: [i32; 4],
        destination: [i32; 4],
        tint: [u8; 4],
    ) -> io::Result<()>;
    fn submit(&mut self, sequence: u64, pixels: Vec<u8>) -> io::Result<()>;
    fn image(
        &mut self,
        key: Asset,
        image: &Surface,
        x: i32,
        y: i32,
        opacity: u8,
    ) -> io::Result<()> {
        let (w, h) = (image.width as i32, image.height as i32);
        self.sprite(
            key,
            image,
            [0, 0, w, h],
            [x * 16, y * 16, w * 16, h * 16],
            [255, 255, 255, opacity],
        )
    }
}
