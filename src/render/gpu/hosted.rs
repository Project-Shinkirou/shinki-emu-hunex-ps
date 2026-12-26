use super::{Asset, Layers};
use crate::render::{HEIGHT, WIDTH};
use roukaku_legacy_media::gim::Surface;
use roukaku_media_core::{BlendMode, Extent2D, RectI, SceneCommand, TextureFrame};
use roukaku_platform::SceneFrame;
use shinki_emu_abi::Extent;
use shinki_emu_sdk::{
    SceneTextureResidency, StageCanvas,
    gpu_scene::{GpuSceneHost, SceneOutput, SceneRequirements, register_scaled_assets},
};
use std::{collections::HashMap, io};

pub(crate) struct Hosted {
    output: SceneOutput,
    canvas: StageCanvas,
    resident: SceneTextureResidency,
    transient: Option<String>,
    textures: HashMap<Asset, (TextureFrame, bool)>,
    commands: Vec<SceneCommand>,
    sources: Vec<Option<RectI>>,
}

impl Hosted {
    pub(crate) fn open(host: Option<GpuSceneHost>, raster: Extent) -> io::Result<Option<Self>> {
        let Some(output) =
            SceneOutput::try_hosted(host, SceneRequirements::Sprites).map_err(io::Error::other)?
        else {
            return Ok(None);
        };
        output.validate_raster(raster).map_err(io::Error::other)?;
        let canvas = StageCanvas::new(
            Extent2D::new(WIDTH as u32, HEIGHT as u32),
            Extent2D::new(raster.width, raster.height),
        )
        .map_err(io::Error::other)?;
        Ok(Some(Self {
            output,
            canvas,
            resident: Default::default(),
            transient: None,
            textures: HashMap::new(),
            commands: Vec::new(),
            sources: Vec::new(),
        }))
    }
}

impl Layers for Hosted {
    fn sprite(
        &mut self,
        key: Asset,
        image: &Surface,
        [u, v, w, h]: [i32; 4],
        [x, y, dw, dh]: [i32; 4],
        tint: [u8; 4],
    ) -> io::Result<()> {
        // The title prompt blinks through zero opacity for one tick. Keep
        // its immutable texture resident rather than re-filtering each pulse.
        if dw <= 0 || dh <= 0 || w <= 0 || h <= 0 || (tint[3] == 0 && key != Asset::TitleStart) {
            return Ok(());
        }
        if u < 0
            || v < 0
            || (u as usize + w as usize) > image.width
            || (v as usize + h as usize) > image.height
        {
            return Err(crate::invalid("invalid sprite crop"));
        }
        let (frame, seen) = self.textures.entry(key).or_insert_with(|| {
            let mut pixels = image.pixels.clone();
            if tint[..3] != [255; 3] {
                for pixel in pixels.chunks_exact_mut(4) {
                    for c in 0..3 {
                        pixel[c] = ((u16::from(pixel[c]) * u16::from(tint[c]) + 127) / 255) as u8;
                    }
                }
            }
            (
                TextureFrame {
                    width: image.width as u32,
                    height: image.height as u32,
                    rgba8: pixels.into(),
                },
                true,
            )
        });
        *seen = true;
        // Retain fractional PSP coordinates when mapping to the target raster.
        let transform = self.canvas.logical_to_raster_transform();
        let px = |v: i32, scale: f32, origin: f32| {
            (v as f32 * scale / 16.0 + origin - 0.5).ceil() as i32
        };
        let left = px(x, transform.m11, transform.tx);
        let top = px(y, transform.m22, transform.ty);
        let width = (px(x + dw, transform.m11, transform.tx) - left).max(1) as u32;
        let height = (px(y + dh, transform.m22, transform.ty) - top).max(1) as u32;
        self.commands.push(SceneCommand::Texture {
            id: format!("hx-{}", self.commands.len()),
            frame: frame.clone(),
            destination: RectI::new(left, top, width, height),
            opacity: f32::from(tint[3]) / 255.,
            blend: BlendMode::Alpha,
        });
        self.sources
            .push(Some(RectI::new(u, v, w as u32, h as u32)));
        Ok(())
    }

    fn submit(&mut self, sequence: u64, pixels: Vec<u8>) -> io::Result<()> {
        let logical = Extent {
            width: WIDTH as u32,
            height: HEIGHT as u32,
        };
        let raster = self.canvas.raster();
        let viewport = self.canvas.viewport_rect().map_err(io::Error::other)?;
        let layered = pixels.is_empty();
        let previous = self.transient.take();
        if !layered {
            // The movie decoder, save UI and native effects produce complete
            // rasters. Submit them as transient textures, outside the asset cache.
            let id = format!("hunex:raster:{sequence}");
            self.commands.push(SceneCommand::UploadTexture {
                resource_id: id.clone(),
                frame: TextureFrame {
                    width: logical.width,
                    height: logical.height,
                    rgba8: pixels.into(),
                },
            });
            self.commands.push(SceneCommand::Sprite {
                id: "hunex:compat-draw".into(),
                texture_id: id.clone(),
                source: None,
                destination: viewport,
                opacity: 1.,
                blend: BlendMode::Opaque,
            });
            self.transient = Some(id);
        }
        let mut commands = std::mem::take(&mut self.commands);
        // A transient raster does not replace the sprite cache. In particular,
        // reopening the dialogue after a menu must not re-upload the background.
        if layered {
            self.resident
                .prepare_with_sources(&mut commands, &self.sources)
                .map_err(io::Error::other)?;
            self.sources.clear();
        }
        if layered && self.output.supports_asset_filter() && self.canvas.logical() != raster {
            let output = &self.output;
            // Destination rectangles are already raster-space. Supply an identity
            // canvas here so the SDK computes each upload's scale exactly once.
            let identity = StageCanvas::new(raster, raster).map_err(io::Error::other)?;
            let eligible: std::collections::HashSet<_> = self
                .textures
                .iter()
                .filter_map(|(k, (frame, used))| {
                    (*used
                        && matches!(
                            k,
                            Asset::Background(_)
                                | Asset::Stand(_, _)
                                | Asset::Frame
                                | Asset::Window
                                | Asset::Name
                                | Asset::Choice(_)
                                | Asset::Title(_)
                                | Asset::TitleMenu
                                | Asset::TitleStart
                                | Asset::Calendar
                                | Asset::CalendarAtlas
                                | Asset::CalendarFrame
                        ))
                    .then_some(frame.rgba8.as_ref().as_ptr())
                })
                .collect();
            register_scaled_assets(
                identity,
                &mut commands,
                |f| eligible.contains(&f.rgba8.as_ref().as_ptr()),
                |id, source, buffer, target, flags| {
                    output
                        .register_filtered_asset(id, source, buffer, target, flags)
                        .map_err(io::Error::other)
                },
            )?;
        }
        if layered {
            self.textures.retain(|_, (_, seen)| std::mem::take(seen));
        }
        if let Some(resource_id) = previous {
            commands.insert(0, SceneCommand::ReleaseResource { resource_id });
        }
        commands.insert(0, SceneCommand::PushClip { rect: viewport });
        commands.push(SceneCommand::PopClip);
        self.output
            .submit(
                &SceneFrame {
                    sequence,
                    width: raster.width,
                    height: raster.height,
                    clear_rgba: [255; 4],
                    commands,
                    semantics: None,
                },
                logical,
            )
            .map_err(io::Error::other)?;
        Ok(())
    }
}
