//! Ordered sprite payloads shared by recording and portable frames.
use super::*;

/// One centered sprite in batch-local coordinates. Size is its logical width;
/// the shared source rectangle supplies its aspect ratio. Rotation is radians.
#[derive(Clone, Copy, Debug, PartialEq, serde::Serialize, serde::Deserialize)]
pub struct SpriteInstance {
    pub position: [f64; 2],
    pub size: f64,
    pub rotation: f64,
    pub alpha: f32,
}
impl SpriteInstance {
    pub fn is_valid(self) -> bool {
        self.position
            .into_iter()
            .chain([self.size, self.rotation])
            .all(f64::is_finite)
            && self.size >= 0.
            && self.alpha.is_finite()
            && (0. ..=1.).contains(&self.alpha)
    }
    /// Compile the rotating scale once while admitting a frame payload.
    pub fn compiled(self, bounds: Rect) -> FrameSprite {
        let (sin, cos) = self.rotation.sin_cos();
        let scale = self.size / bounds.width();
        FrameSprite {
            position: self.position,
            axis: [cos * scale, sin * scale],
            alpha: self.alpha,
        }
    }
}
/// A compiled centered sprite. The first axis includes its uniform scale and
/// rotation; the second axis is its perpendicular. No trigonometry is repeated
/// by geometry consumers. Each backend uses this same 40-byte CPU record.
#[derive(Clone, Copy, Debug, PartialEq, serde::Serialize, serde::Deserialize)]
pub struct FrameSprite {
    pub position: [f64; 2],
    pub axis: [f64; 2],
    pub alpha: f32,
}
impl FrameSprite {
    pub fn is_valid(self) -> bool {
        self.position
            .into_iter()
            .chain(self.axis)
            .all(f64::is_finite)
            && self.alpha.is_finite()
            && (0. ..=1.).contains(&self.alpha)
    }
    pub fn has_area(self) -> bool {
        self.axis != [0.; 2]
    }
    /// Map shared source pixels to the recorded center and basis.
    pub fn transform(self, bounds: Rect) -> Affine {
        let [a, b] = self.axis;
        let center = bounds.center();
        Affine::new([
            a,
            b,
            -b,
            a,
            self.position[0] - a * center.x + b * center.y,
            self.position[1] - b * center.x - a * center.y,
        ])
    }
}

/// Immutable sprites in painter order, shared across recorded views.
pub type SpriteInstances = Arc<[SpriteInstance]>;
/// One ordered image batch. Shared state is stored once; instances retain their
/// painter order through clipping, composition and backend mesh expansion.
#[derive(Clone, Debug, serde::Serialize, serde::Deserialize)]
pub struct FrameSprites {
    pub transform: Affine,
    pub bounds: Rect,
    pub brush: ImageBrush<FrameImage>,
    #[serde(with = "wire::CompositeDef")]
    pub composite: Composite,
    pub instances: Vec<FrameSprite>,
}
impl FrameSprites {
    /// Conservative local ink, computed from the same transforms used for drawing.
    pub fn ink_bounds(&self) -> InkBounds {
        self.instances
            .iter()
            .filter(|s| s.alpha > 0. && s.has_area())
            .fold(InkBounds::Empty, |ink, s| {
                ink.union(InkBounds::Rect(self.bounds).transformed(s.transform(self.bounds)))
            })
    }
    pub(super) fn from_fill(op: FrameOp, source: &SpriteInstances) -> Result<Self, BuildErrorKind> {
        let FrameOp::Draw(FrameDraw::Fill {
            transform,
            shape: Geometry::Rect(bounds),
            brush: Brush::Image(brush),
            composite,
            ..
        }) = op
        else {
            return Err(BuildErrorKind::InvalidRecord);
        };
        let mut instances = Vec::with_capacity(source.len());
        for s in source.iter() {
            if !s.is_valid() {
                return Err(BuildErrorKind::InvalidRecord);
            }
            instances.push(s.compiled(bounds));
        }
        Ok(Self {
            transform,
            bounds,
            brush,
            composite,
            instances,
        })
    }
}
