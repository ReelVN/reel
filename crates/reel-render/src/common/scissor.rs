use reel_ui::{
    frame::{BlendMode, FrameGroup, InkBounds},
    imaging::record::{Clip, Geometry},
    kurbo::{Affine, Rect},
    peniko::{Compose, Mix},
};
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(crate) struct Scissor {
    pub x: u32,
    pub y: u32,
    pub width: u32,
    pub height: u32,
}
impl Scissor {
    pub fn full(size: [u32; 2]) -> Self {
        Self {
            x: 0,
            y: 0,
            width: size[0],
            height: size[1],
        }
    }
    pub fn empty(self) -> bool {
        self.width == 0 || self.height == 0
    }
    /// Tile scissors are exact at aligned edges and at physical surface edges.
    #[cfg(any(feature = "gxm", test))]
    pub fn tile_exact(self, tile: u32, storage: [u32; 2]) -> bool {
        self.x.is_multiple_of(tile)
            && self.y.is_multiple_of(tile)
            && (self.x + self.width == storage[0] || (self.x + self.width).is_multiple_of(tile))
            && (self.y + self.height == storage[1] || (self.y + self.height).is_multiple_of(tile))
    }
    /// On single-sample targets a rectangle cannot cut a triangle whose
    /// vertices are all inside it. Leave a quarter pixel before the first
    /// excluded sample. The viewport already clips physical surface edges.
    #[cfg(any(feature = "gxm", test))]
    pub fn covers(self, size: [u32; 2], positions: impl Iterator<Item = [f32; 2]>) -> bool {
        let edges = |lo: u32, len: u32, extent: u32| {
            let min = if lo == 0 {
                f32::NEG_INFINITY
            } else {
                (lo as f32 - 0.25) * 2. / extent as f32 - 1.
            };
            let max = if lo + len == extent {
                f32::INFINITY
            } else {
                ((lo + len) as f32 + 0.25) * 2. / extent as f32 - 1.
            };
            min..=max
        };
        let x = edges(self.x, self.width, size[0]);
        let y = edges(self.y, self.height, size[1]);
        let mut positions = positions;
        positions.all(|[u, v]| x.contains(&u) && y.contains(&-v))
    }
    pub fn intersect(self, other: Self) -> Self {
        let x = self.x.max(other.x);
        let y = self.y.max(other.y);
        Self {
            x,
            y,
            width: (self.x + self.width)
                .min(other.x + other.width)
                .saturating_sub(x),
            height: (self.y + self.height)
                .min(other.y + other.height)
                .saturating_sub(y),
        }
    }
    /// Single-sample rectangle coverage is determined at pixel centers. Fractional
    /// edges therefore need no coverage target unless they approach a sample,
    /// where the backend's triangle edge ownership must remain authoritative.
    /// Multisampled targets retain geometry coverage for fractional edges.
    pub fn from_clip(clip: &Clip, outer: Affine, size: [u32; 2], samples: u32) -> Option<Self> {
        let Clip::Fill {
            transform,
            shape: Geometry::Rect(rect),
            ..
        } = clip
        else {
            return None;
        };
        let transform = outer * *transform;
        let [_, b, c, _, _, _] = transform.as_coeffs();
        if b != 0. || c != 0. {
            return None;
        }
        let Rect { x0, y0, x1, y1 } = transform.transform_rect_bbox(*rect);
        let edge = |value: f64, extent: u32| {
            if !value.is_finite() {
                return None;
            }
            let value = value.clamp(0., f64::from(extent));
            if samples == 1 {
                // Keep a conservative subpixel margin around the center on the geometry path
                // so vertex quantization cannot change the accepted pixels.
                if (value.fract() - 0.5).abs() <= 1. / 16. {
                    return None;
                }
                Some(value.round() as u32)
            } else {
                (value.fract() == 0.).then_some(value as u32)
            }
        };
        let x0 = edge(x0, size[0])?;
        let x1 = edge(x1, size[0])?;
        let y0 = edge(y0, size[1])?;
        let y1 = edge(y1, size[1])?;
        Some(Self {
            x: x0,
            y: y0,
            width: x1 - x0,
            height: y1 - y0,
        })
    }
    /// Limits isolated rectangular clip work while preserving its geometric
    /// coverage pass. One physical pixel includes rasterization edge precision.
    pub fn clip_bounds(clip: &Clip, outer: Affine, size: [u32; 2]) -> Option<Self> {
        let Clip::Fill {
            transform,
            shape: Geometry::Rect(rect),
            ..
        } = clip
        else {
            return None;
        };
        let bounds = (outer * *transform).transform_rect_bbox(*rect);
        Self::conservative_bounds(bounds, size)
    }
    /// Bound a completed group's output in frame coordinates, independently of
    /// its effect-local transform. the frame compiler includes shader effects' logical
    /// output domain. Only zero-source identity blends qualify.
    /// Retained transitions can draw an older, larger source absent from this ink.
    pub fn group_bounds(
        group: &FrameGroup,
        outer: Affine,
        size: [u32; 2],
        retained_transitions: bool,
    ) -> Option<Self> {
        if retained_transitions || group.feedback.is_some() || !group.filters.is_empty() {
            return None;
        }
        match group.composite.blend {
            BlendMode::Standard(blend)
                if matches!(
                    (blend.mix, blend.compose),
                    (Mix::Normal | Mix::Multiply | Mix::Screen, Compose::SrcOver)
                ) => {}
            _ => return None,
        }
        Self::ink_bounds(group.ink_bounds, outer, size)
    }
    /// Conservative physical coverage, including the rasterization edge margin.
    pub fn ink_bounds(ink: InkBounds, outer: Affine, size: [u32; 2]) -> Option<Self> {
        match ink {
            InkBounds::Empty => Some(Self::full([0, 0])),
            InkBounds::Unbounded => None,
            InkBounds::Rect(rect) => {
                if !rect.is_finite() || !outer.as_coeffs().into_iter().all(f64::is_finite) {
                    return None;
                }
                Self::conservative_bounds(outer.transform_rect_bbox(rect), size)
            }
        }
    }
    fn conservative_bounds(bounds: Rect, size: [u32; 2]) -> Option<Self> {
        if !bounds.is_finite() {
            return None;
        }
        let x0 = (bounds.x0.floor() - 1.).clamp(0., f64::from(size[0])) as u32;
        let x1 = (bounds.x1.ceil() + 1.).clamp(0., f64::from(size[0])) as u32;
        let y0 = (bounds.y0.floor() - 1.).clamp(0., f64::from(size[1])) as u32;
        let y1 = (bounds.y1.ceil() + 1.).clamp(0., f64::from(size[1])) as u32;
        Some(Self {
            x: x0,
            y: y0,
            width: x1 - x0,
            height: y1 - y0,
        })
    }
    #[cfg(feature = "wgpu")]
    pub fn apply(self, pass: &mut wgpu::RenderPass<'_>) {
        pass.set_scissor_rect(self.x, self.y, self.width, self.height);
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn tile_scissors_require_aligned_or_physical_edges() {
        let size = [960, 544];
        let clip = Scissor {
            x: 10,
            y: 20,
            width: 100,
            height: 80,
        };
        assert!(Scissor::full(size).tile_exact(32, size));
        assert!(Scissor::full([513, 273]).tile_exact(32, [513, 273]));
        assert!(!Scissor::full([513, 273]).tile_exact(32, [1024, 512]));
        assert!(!clip.tile_exact(32, size));
        assert!(
            Scissor {
                x: 32,
                y: 64,
                width: 512,
                height: 256
            }
            .tile_exact(32, size)
        );
    }

    #[test]
    fn letterbox_keeps_clipping_only_for_pixels_outside_the_stage() {
        let size = [960, 544];
        let clip = Scissor {
            x: 0,
            y: 2,
            width: 960,
            height: 540,
        };
        let edge = 1. - 4. / 544.;
        assert!(clip.covers(size, [[-2., edge], [2., -edge]].into_iter()));
        assert!(!clip.covers(size, [[0., 1.]].into_iter()));
        assert!(!clip.covers(size, [[0., -1. + 3. / 544.]].into_iter()));
        let corner = Scissor {
            x: 32,
            y: 2,
            width: 928,
            height: 542,
        };
        assert!(!corner.covers(size, [[-1., -1.]].into_iter()));
        assert!(corner.covers(size, [[0., -1.]].into_iter()));
    }

    fn group(ink_bounds: InkBounds) -> FrameGroup {
        FrameGroup {
            feedback: None,
            image_mask: None,
            effect: None,
            mask_effect: None,
            clip: None,
            mask: None,
            filters: Vec::new(),
            composite: Default::default(),
            invert: 0.,
            owner: reel_ui::core::WidgetPod::new(reel_ui::widgets::Label::new("")).id(),
            effect_to_target: Affine::IDENTITY,
            ink_bounds,
        }
    }

    #[test]
    fn group_bounds_keep_unknown_expanding_and_replacing_operations_conservative() {
        let size = [960, 544];
        let bounds = |g: &FrameGroup| Scissor::group_bounds(g, Affine::IDENTITY, size, false);
        let mut group = group(InkBounds::Empty);
        assert!(bounds(&group).unwrap().empty());
        group.ink_bounds = InkBounds::Unbounded;
        assert_eq!(bounds(&group), None);
        group.ink_bounds = InkBounds::Rect(Rect::new(200., 100., 320., 140.));
        let small = bounds(&group).unwrap();
        assert_eq!(small.width * small.height, 122 * 42);
        assert!(small.width * small.height < size[0] * size[1] / 100);
        group.effect_to_target = Affine::scale(100.);
        group.invert = 1.;
        group.composite.alpha = 0.5;
        assert_eq!(bounds(&group), Some(small));
        assert_eq!(
            Scissor::group_bounds(&group, Affine::IDENTITY, size, true),
            None
        );
        group.filters.push(reel_ui::imaging::Filter::Flood {
            color: reel_ui::peniko::Color::WHITE,
        });
        assert_eq!(bounds(&group), None);
        group.filters.clear();
        for blend in [
            BlendMode::Standard(reel_ui::peniko::BlendMode {
                mix: Mix::Normal,
                compose: Compose::Copy,
            }),
            BlendMode::Standard(reel_ui::peniko::BlendMode {
                mix: Mix::Normal,
                compose: Compose::PlusLighter,
            }),
            BlendMode::Subtract,
        ] {
            group.composite.blend = blend;
            assert_eq!(bounds(&group), None);
        }
        group.composite.blend = Default::default();
        assert_eq!(
            Scissor::group_bounds(&group, Affine::scale(f64::INFINITY), size, false),
            None
        );
        group.ink_bounds = InkBounds::Rect(Rect::new(0., 0., f64::NAN, 4.));
        assert_eq!(bounds(&group), None);
        group.ink_bounds = InkBounds::Rect(Rect::new(-100., -100., -10., -10.));
        assert!(bounds(&group).unwrap().empty());
    }

    fn clip(rect: Rect) -> Clip {
        Clip::Fill {
            transform: Affine::IDENTITY,
            shape: Geometry::Rect(rect),
            fill_rule: Default::default(),
        }
    }

    #[test]
    fn sample_edge_ownership_and_multisample_coverage_keep_geometry() {
        for rect in [
            Rect::new(0.5, 0., 8., 8.),
            Rect::new(0., 0.5, 8., 8.),
            Rect::new(0., 0., 8.5, 8.),
            Rect::new(0., 0., 8., 8.5),
            Rect::new(0.48, 0., 8., 8.),
            Rect::new(0., 0.52, 8., 8.),
        ] {
            assert!(Scissor::from_clip(&clip(rect), Affine::IDENTITY, [10, 10], 1).is_none());
        }
        let fractional = clip(Rect::new(0.2, 1.2, 8.2, 9.2));
        assert!(Scissor::from_clip(&fractional, Affine::IDENTITY, [10, 10], 1).is_some());
        assert!(Scissor::from_clip(&fractional, Affine::IDENTITY, [10, 10], 4).is_none());
        let integral = clip(Rect::new(0., 1., 8., 9.));
        assert!(Scissor::from_clip(&integral, Affine::IDENTITY, [10, 10], 4).is_some());
    }
}
