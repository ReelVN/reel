//! Physical source placement shared by replay and target admission.
use super::scissor::Scissor;
use reel_ui::{
    frame::{FrameGroup, InkBounds},
    kurbo::Affine,
};

/// Map normalized parent coordinates to a translated source's storage.
/// Both backends interpolate this affine mapping before fragment sampling.
pub(crate) fn uv_mapping(parent: [u32; 2], source: [u32; 2], origin: [i32; 2]) -> [f32; 4] {
    [
        parent[0] as f32 / source[0] as f32,
        parent[1] as f32 / source[1] as f32,
        -(origin[0] as f32) / source[0] as f32,
        -(origin[1] as f32) / source[1] as f32,
    ]
}

/// An isolated source keeps its storage, initialized content and parent pixels
/// distinct. Integer translation preserves the parent's rasterization samples.
#[derive(Clone, Copy, Debug, PartialEq)]
pub(crate) struct SourceView {
    pub storage_size: [u32; 2],
    pub source_rect: Scissor,
    pub parent_rect: Scissor,
    pub parent_to_source: Affine,
}

impl SourceView {
    /// Plan a finite group source. Operations with their own sampling domain
    /// retain the complete source until their dependencies have a shared plan.
    pub fn group(
        group: &FrameGroup,
        ink: InkBounds,
        outer: Affine,
        parent_size: [u32; 2],
        parent_scissor: Scissor,
        retained_transitions: bool,
        max_dimension: u32,
    ) -> Option<Self> {
        if retained_transitions
            || group.feedback.is_some()
            || group.clip.is_some()
            || group.mask.is_some()
            || group.image_mask.is_some()
            || group.effect.is_some()
            || group.mask_effect.is_some()
            || !group.filters.is_empty()
        {
            return None;
        }
        let parent_rect = parent_scissor.intersect(Scissor::ink_bounds(ink, outer, parent_size)?);
        // Buckets use 32 physical pixels, independent of author canvas scale.
        // Keeping adjacent extents in one bucket avoids rebuilding targets for
        // subpixel motion. The pool retains both buckets when an edge crosses it.
        let extent = |value: u32, parent: u32| {
            value
                .max(1)
                .div_ceil(32)
                .saturating_mul(32)
                .min(parent)
                .min(max_dimension)
        };
        let storage_size = [
            extent(parent_rect.width, parent_size[0]),
            extent(parent_rect.height, parent_size[1]),
        ];
        if u64::from(storage_size[0]) * u64::from(storage_size[1])
            >= u64::from(parent_size[0]) * u64::from(parent_size[1])
        {
            return None;
        }
        Some(Self {
            storage_size,
            source_rect: Scissor {
                x: 0,
                y: 0,
                width: parent_rect.width,
                height: parent_rect.height,
            },
            parent_rect,
            parent_to_source: Affine::translate((
                -f64::from(parent_rect.x),
                -f64::from(parent_rect.y),
            )),
        })
    }

    pub fn frame_to_source(self, outer: Affine) -> Affine {
        self.parent_to_source * outer
    }

    /// Complete local shader sources retain their exact storage and an explicit
    /// affine projection. They never inherit an ancestor's output clipping.
    pub fn local(storage_size: [u32; 2], parent_to_source: Affine, parent_rect: Scissor) -> Self {
        Self {
            storage_size,
            source_rect: Scissor::full(storage_size),
            parent_rect,
            parent_to_source,
        }
    }

    pub fn origin(self) -> [i32; 2] {
        [
            self.parent_rect.x as i32 - self.source_rect.x as i32,
            self.parent_rect.y as i32 - self.source_rect.y as i32,
        ]
    }

    pub fn placed(mut self, storage_size: [u32; 2], offset: [u32; 2]) -> Self {
        self.storage_size = storage_size;
        self.source_rect.x = offset[0];
        self.source_rect.y = offset[1];
        let origin = self.origin();
        self.parent_to_source = Affine::translate((-f64::from(origin[0]), -f64::from(origin[1])));
        self
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use reel_ui::{
        core::Widget,
        kurbo::{Point, Rect},
        widgets::Label,
    };

    #[test]
    fn cropped_backdrop_round_trip_keeps_parent_texels_and_multisample_positions() {
        let parent = [960, 544];
        let parent_storage = [1024, 576];
        let source_storage = [192, 96];
        let view = SourceView::group(
            &group(),
            InkBounds::Rect(Rect::new(20.5, 30.25, 159.5, 69.75)),
            Affine::IDENTITY,
            parent,
            Scissor::full(parent),
            false,
            4096,
        )
        .unwrap();
        let origin = view.origin();
        let copy = uv_mapping(view.storage_size, parent_storage, origin.map(|v| -v));
        for backdrop_storage in [source_storage, parent_storage] {
            let blend = uv_mapping(parent, backdrop_storage, origin);
            for offset in [0.125, 0.375, 0.5, 0.875] {
                for x in [0, view.source_rect.width - 1] {
                    for y in [0, view.source_rect.height - 1] {
                        let local = [x as f32 + offset, y as f32 + offset];
                        for axis in 0..2 {
                            let original = local[axis] + origin[axis] as f32;
                            let copied = (local[axis] / view.storage_size[axis] as f32
                                * copy[axis]
                                + copy[axis + 2])
                                * parent_storage[axis] as f32;
                            let sampled = (original / parent[axis] as f32 * blend[axis]
                                + blend[axis + 2])
                                * backdrop_storage[axis] as f32;
                            assert!((copied - original).abs() < 0.0001);
                            assert!((sampled - local[axis]).abs() < 0.0001);
                        }
                    }
                }
            }
        }
        // Both maps only change coordinates. The copied RGBA, including source
        // alpha, is consumed by the original blend expression without scaling.
        assert_eq!(view.storage_size, [160, 64]);
        assert_eq!(parent[0] * parent[1] + 2 * 160 * 64, 542720);
        assert_eq!(2 * parent[0] * parent[1] + 160 * 64, 1054720);
    }

    fn group() -> FrameGroup {
        FrameGroup {
            feedback: None,
            image_mask: None,
            effect: None,
            mask_effect: None,
            clip: None,
            mask: None,
            filters: Vec::new(),
            composite: reel_ui::frame::GroupComposite {
                alpha: 0.5,
                ..Default::default()
            },
            invert: 0.,
            owner: Label::new("").prepare().id(),
            effect_to_target: Affine::IDENTITY,
            ink_bounds: InkBounds::Empty,
        }
    }

    #[test]
    fn cropped_source_rounding_stays_within_parent_axes() {
        let parent = [1280, 720];
        let view = SourceView::group(
            &group(),
            InkBounds::Rect(Rect::new(27., -8., 720., 728.)),
            Affine::IDENTITY,
            parent,
            Scissor::full(parent),
            false,
            4096,
        )
        .unwrap();
        assert_eq!(view.storage_size, [704, 720]);
        assert_eq!(view.source_rect.height, 720);
        assert_eq!(view.origin(), [26, 0]);
    }

    #[test]
    fn cropped_sources_preserve_physical_samples_under_affine_transforms() {
        let group = group();
        let ink = InkBounds::Rect(Rect::new(-3.5, 2.25, 110.5, 70.75));
        let parent_size = [960, 544];
        for outer in [
            Affine::translate((30.5, 20.25)),
            Affine::translate((250., 150.)) * Affine::rotate(0.4),
            Affine::translate((300., 200.)) * Affine::scale_non_uniform(-1.25, 0.75),
            Affine::new([1., 0.2, -0.3, 1., 100., 70.]),
        ] {
            let view = SourceView::group(
                &group,
                ink,
                outer,
                parent_size,
                Scissor::full(parent_size),
                false,
                4096,
            )
            .unwrap();
            let mapped = view.frame_to_source(outer);
            for local in [Point::new(0., 3.), Point::new(70., 50.)] {
                let parent = outer * local;
                let source = mapped * local;
                assert!((source.x + f64::from(view.parent_rect.x) - parent.x).abs() < 1e-10);
                assert!((source.y + f64::from(view.parent_rect.y) - parent.y).abs() < 1e-10);
            }
            for sample in [0.125, 0.375, 0.5, 0.875] {
                // Translation leaves both single-sample and MSAA sample grids unchanged.
                let parent = Point::new(
                    f64::from(view.parent_rect.x) + 5. + sample,
                    f64::from(view.parent_rect.y) + 7. + sample,
                );
                let source = view.frame_to_source(Affine::IDENTITY) * parent;
                assert!((source.x - (5. + sample)).abs() < 1e-10);
                assert!((source.y - (7. + sample)).abs() < 1e-10);
                let uv = uv_mapping(parent_size, view.storage_size, view.origin());
                for (axis, (p, s)) in [(parent.x, source.x), (parent.y, source.y)]
                    .into_iter()
                    .enumerate()
                {
                    let sampled = (p as f32 / parent_size[axis] as f32 * uv[axis] + uv[axis + 2])
                        * view.storage_size[axis] as f32;
                    assert!((sampled - s as f32).abs() < 0.0001);
                }
            }
            assert!(view.storage_size[0] >= view.source_rect.width);
            assert!(view.storage_size[1] >= view.source_rect.height);
        }
    }

    #[test]
    fn buckets_keep_content_and_clipping_separate() {
        let group = group();
        let plan = |right| {
            SourceView::group(
                &group,
                InkBounds::Rect(Rect::new(400., 200., right, 240.)),
                Affine::IDENTITY,
                [960, 544],
                Scissor::full([960, 544]),
                false,
                4096,
            )
            .unwrap()
        };
        let a = plan(550.1);
        let b = plan(551.1);
        assert_eq!(a.storage_size, b.storage_size);
        assert_ne!(a.source_rect.width, b.source_rect.width);
        assert!(a.storage_size[0] * a.storage_size[1] < 960 * 544 / 20);
        assert!(
            SourceView::group(
                &group,
                InkBounds::Unbounded,
                Affine::IDENTITY,
                [960, 544],
                Scissor::full([960, 544]),
                false,
                4096
            )
            .is_none()
        );
        assert!(
            SourceView::group(
                &group,
                InkBounds::Rect(Rect::new(0., 0., 20., 20.)),
                Affine::IDENTITY,
                [960, 544],
                Scissor::full([960, 544]),
                true,
                4096
            )
            .is_none()
        );
    }

    #[test]
    fn linear_sample_centers_stay_in_initialized_storage_at_content_edges() {
        let group = group();
        let parent_size = [960, 544];
        let clip = Scissor {
            x: 411,
            y: 205,
            width: 87,
            height: 23,
        };
        let view = SourceView::group(
            &group,
            InkBounds::Rect(Rect::new(400.25, 200.5, 550.75, 245.25)),
            Affine::IDENTITY,
            parent_size,
            clip,
            false,
            4096,
        )
        .unwrap();
        assert_eq!(view.parent_rect, clip);
        assert!(view.storage_size[0] > view.source_rect.width);
        assert!(view.storage_size[1] > view.source_rect.height);
        for y in [0, view.source_rect.height - 1] {
            for x in [0, view.source_rect.width - 1] {
                let parent = Point::new(f64::from(clip.x + x) + 0.5, f64::from(clip.y + y) + 0.5);
                let source = view.parent_to_source * parent;
                // The bilinear footprint is centered on the original physical
                // texel, never on a stale texel from a larger pooled allocation.
                assert_eq!(source, Point::new(f64::from(x) + 0.5, f64::from(y) + 0.5));
                let uv = Point::new(
                    source.x / f64::from(view.storage_size[0]),
                    source.y / f64::from(view.storage_size[1]),
                );
                assert!(uv.x > 0. && uv.x < 1. && uv.y > 0. && uv.y < 1.);
            }
        }
        // Sources with their own clip never bypass that final coverage stage,
        // even when the parent opacity or inversion could otherwise be folded.
        let mut clipped = group;
        clipped.clip = Some(reel_ui::imaging::record::Clip::Fill {
            transform: Affine::IDENTITY,
            shape: reel_ui::imaging::record::Geometry::Rect(Rect::new(0., 0., 5., 5.)),
            fill_rule: Default::default(),
        });
        clipped.invert = 1.;
        assert!(
            SourceView::group(
                &clipped,
                InkBounds::Rect(Rect::new(0., 0., 5., 5.)),
                Affine::IDENTITY,
                parent_size,
                clip,
                false,
                4096
            )
            .is_none()
        );
    }
}
