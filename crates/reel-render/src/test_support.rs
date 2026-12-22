//! Semantic test backends and shared recording fixtures.
#[cfg(test)]
mod contracts;
mod recording;

pub use recording::{ConsumerLimits, NullBackend, RecordingBackend};

#[cfg(all(test, any(feature = "wgpu", feature = "gxm")))]
pub(crate) const LATIN_FONT: &[u8] = include_bytes!(
    "../../../tests/fixtures/fonts/atkinson-hyperlegible/AtkinsonHyperlegible-Regular.ttf"
);
#[cfg(all(test, feature = "wgpu"))]
pub(crate) const SHAPING_FONT: &[u8] =
    include_bytes!("../../../tests/fixtures/fonts/reel-shaping/ReelShaping-Regular.ttf");

#[cfg(test)]
#[allow(dead_code, reason = "shared UI recording fixture")]
#[path = "../../reel-ui/tests/support/fixture.rs"]
pub(crate) mod fixture;
#[cfg(test)]
#[allow(dead_code, reason = "shared frame recording fixture")]
#[path = "../../reel-ui/tests/support/r01_fixture.rs"]
pub(crate) mod r01_fixture;

#[cfg(all(test, any(feature = "wgpu", feature = "gxm")))]
#[track_caller]
pub(crate) fn source_sample_program(
    parameters: Vec<reel_ui::stage::effect::EffectParameter>,
) -> std::sync::Arc<reel_ui::stage::effect::EffectProgram> {
    use reel_ui::stage::effect::{
        EffectInput, EffectNode, EffectNodeId, EffectOp, EffectProgram, EffectType,
    };

    EffectProgram::new(
        parameters,
        vec![
            EffectNode {
                ty: EffectType::Vec2,
                op: EffectOp::Input(EffectInput::Uv),
            },
            EffectNode {
                ty: EffectType::Vec4,
                op: EffectOp::SourceSample {
                    uv: EffectNodeId(0),
                },
            },
        ],
        EffectNodeId(1),
    )
    .unwrap()
}

#[cfg(all(test, any(feature = "wgpu", feature = "gxm")))]
pub(crate) fn sprite_batch() -> reel_ui::frame::FrameSprites {
    use reel_ui::{
        frame::{FrameImage, FrameSprites, SpriteInstance},
        imaging::Composite,
        kurbo::{Affine, Rect},
        peniko::{ImageBrush, ImageSampler},
        resources::ResourceHandle,
    };

    let bounds = Rect::new(2., 1., 14., 7.);
    FrameSprites {
        transform: Affine::new([1.2, 0.1, 0.2, 0.8, 30., 40.]),
        bounds,
        brush: ImageBrush {
            image: FrameImage {
                resource: ResourceHandle {
                    registry: 1,
                    slot: 0,
                    generation: 1,
                },
                color: [0.4, 0.3, 0.2, 0.5],
                appearance: None,
                source_rect: Some(bounds),
            },
            sampler: ImageSampler {
                alpha: 0.75,
                ..Default::default()
            },
        },
        composite: Composite {
            alpha: 0.5,
            ..Default::default()
        },
        instances: [
            SpriteInstance {
                position: [10., 20.],
                size: 24.,
                rotation: 0.4,
                alpha: 0.2,
            },
            SpriteInstance {
                position: [22., 21.],
                size: 32.,
                rotation: -0.7,
                alpha: 0.8,
            },
            SpriteInstance {
                position: [10000.; 2],
                size: 16.,
                rotation: 0.,
                alpha: 1.,
            },
        ]
        .into_iter()
        .map(|sprite| sprite.compiled(bounds))
        .collect(),
    }
}

/// Build the legacy inline test brush from an explicit owning pixel reader.
#[cfg(all(test, any(feature = "wgpu", feature = "gxm")))]
pub(crate) fn image_data(lease: &reel_ui::resources::ResourceLease) -> reel_ui::peniko::ImageData {
    let image = lease.image_descriptor().expect("test image descriptor");
    let pixels = lease.read_pixels().expect("test image pixels");
    reel_ui::peniko::ImageData {
        data: pixels.blob(),
        format: image.format,
        alpha_type: image.alpha_type,
        width: image.width,
        height: image.height,
    }
}
