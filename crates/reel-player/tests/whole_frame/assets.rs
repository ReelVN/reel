//! Deterministic exported WebP resources. The game still uses the player asset workers.
use image::{ExtendedColorType, ImageEncoder, codecs::webp::WebPEncoder};
use reel_core::texture::ImageLayout;
use reel_player::assets::Assets;
use std::{collections::BTreeMap, fs, path::PathBuf};

pub(super) struct Files {
    pub directory: tempfile::TempDir,
    paths: BTreeMap<String, PathBuf>,
}

impl Files {
    pub fn new() -> Self {
        Self {
            directory: tempfile::tempdir().unwrap(),
            paths: BTreeMap::new(),
        }
    }

    pub fn write(&mut self, name: String, bytes: &[u8]) {
        let path = self.directory.path().join(self.paths.len().to_string());
        fs::write(&path, bytes).unwrap();
        self.paths.insert(name, path);
    }

    pub fn open(&mut self) -> Assets {
        Assets::selected(Default::default(), std::mem::take(&mut self.paths))
    }

    pub fn image(&mut self, name: &str, layout: ImageLayout, pixel: impl Fn(u32, u32) -> [u8; 4]) {
        let [w, h] = layout.storage_size;
        let mut bytes = layout.prefix().unwrap().to_vec();
        let rgba = image::RgbaImage::from_fn(w, h, |x, y| image::Rgba(pixel(x, y)));
        WebPEncoder::new_lossless(&mut bytes)
            .write_image(&rgba, w, h, ExtendedColorType::Rgba8)
            .unwrap();
        self.write(name.into(), &bytes);
    }

    pub fn background(&mut self) {
        self.image(
            "station.webp",
            ImageLayout::identity(super::SIZE),
            |x, y| {
                [
                    (x / 6) as u8,
                    (40 + y / 4) as u8,
                    (90 + (x + y) / 10) as u8,
                    255,
                ]
            },
        );
    }

    pub fn cast(&mut self) {
        self.background();
        let layout = ImageLayout {
            storage_size: [272, 490],
            trim: [64, 30],
            ..ImageLayout::identity([400, 520])
        };
        for (name, hue) in [("left", 50), ("center", 120), ("right", 175)] {
            self.image(&format!("{name}.webp"), layout, |x, y| {
                let shoulder = (x as f32 - 135.5).abs() - (60. + y as f32 * 0.26).min(136.);
                let head = (x as f32 - 135.5).hypot(y as f32 - 94.) - 94.;
                let edge = head.min(shoulder.max(167. - y as f32));
                [
                    hue,
                    (60 + y / 3) as u8,
                    (230 - x / 2) as u8,
                    ((1. - edge) * 255.) as u8,
                ]
            });
        }
    }
    pub fn effects(&mut self) {
        self.background();
        self.image("wipe.webp", ImageLayout::identity(super::SIZE), |x, _| {
            let g = (x * 255 / (super::SIZE[0] - 1)) as u8;
            [g, g, g, 255]
        });
        self.image("noise.webp", ImageLayout::identity(super::SIZE), |x, y| {
            let i = y * super::SIZE[0] + x;
            let bits = i.wrapping_mul(0x85ebca6b);
            let g = ((bits ^ (bits >> 16)).wrapping_mul(0xc2b2ae35) >> 24) as u8;
            [g, g, g, 255]
        });
        self.image("light.webp", ImageLayout::identity([16, 16]), |x, y| {
            let radius = (x as f32 - 7.5).hypot(y as f32 - 7.5);
            [255, 220, 100, ((8. - radius) * 32.) as u8]
        });
    }
}
