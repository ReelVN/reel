//! Author-selected output raster density. Source and logical coordinates stay fixed.
use super::scissor::Scissor;
use reel_ui::kurbo::Affine;

/// A scale below one can still round up to the parent grid. Only a real
/// reduction allocates an intermediate target and needs reconstruction.
pub(crate) fn reduced_size(original: [u32; 2], scale: f64) -> Option<[u32; 2]> {
    let reduced = original.map(|value| (f64::from(value) * scale).ceil().max(1.) as u32);
    (reduced != original).then_some(reduced)
}

pub(crate) struct ReducedRaster {
    pub size: [u32; 2],
    pub scissor: Scissor,
    pub transform: Affine,
    pub source_view: Option<Affine>,
}

/// Both maps use the actual rounded grid. The authored transform maps into
/// it, while a source lookup maps out of it back into the original view.
pub(crate) fn reduced_raster(
    original: [u32; 2],
    clip: Scissor,
    scale: f64,
    transform: Affine,
    source_view: Option<Affine>,
) -> Option<ReducedRaster> {
    let size = reduced_size(original, scale)?;
    let ratio = ratio(original, size);
    let map = Affine::scale_non_uniform(ratio[0], ratio[1]);
    Some(ReducedRaster {
        size,
        scissor: scissor(clip, ratio, size),
        transform: map * transform,
        source_view: source_view.map(|view| view * map.inverse()),
    })
}

fn ratio(original: [u32; 2], reduced: [u32; 2]) -> [f64; 2] {
    [0, 1].map(|i| f64::from(reduced[i]) / f64::from(original[i]))
}

fn scissor(clip: Scissor, scale: [f64; 2], reduced: [u32; 2]) -> Scissor {
    // Bilinear reconstruction reads neighboring texels beyond the output clip.
    let start = [clip.x, clip.y].map(f64::from);
    let end = [clip.x + clip.width, clip.y + clip.height].map(f64::from);
    let lo: [u32; 2] = std::array::from_fn(|i| (start[i] * scale[i]).floor().max(1.) as u32 - 1);
    let hi: [u32; 2] =
        std::array::from_fn(|i| ((end[i] * scale[i]).ceil() as u32 + 1).min(reduced[i]));
    Scissor {
        x: lo[0],
        y: lo[1],
        width: hi[0] - lo[0],
        height: hi[1] - lo[1],
    }
}
pub(crate) fn uv(logical: [u32; 2], storage: [u32; 2]) -> ([f32; 4], [f32; 4]) {
    let inverse = storage.map(|v| 1. / v as f32);
    (
        [
            logical[0] as f32 * inverse[0],
            logical[1] as f32 * inverse[1],
            0.,
            0.,
        ],
        [
            0.5 * inverse[0],
            0.5 * inverse[1],
            (logical[0] as f32 - 0.5) * inverse[0],
            (logical[1] as f32 - 0.5) * inverse[1],
        ],
    )
}

/// Enclose every low-grid invocation read by reconstruction in parent pixels.
pub(crate) fn demand(clip: Scissor, original: [u32; 2], scale: f64) -> Scissor {
    if clip.empty() {
        return clip;
    }
    let Some(reduced) = reduced_size(original, scale) else {
        return clip;
    };
    let low = scissor(clip, ratio(original, reduced), reduced);
    let lo = [low.x, low.y];
    let hi = [low.x + low.width, low.y + low.height];
    let start: [u32; 2] = std::array::from_fn(|i| {
        (u64::from(lo[i]) * u64::from(original[i]) / u64::from(reduced[i])) as u32
    });
    let end: [u32; 2] = std::array::from_fn(|i| {
        (u64::from(hi[i]) * u64::from(original[i])).div_ceil(u64::from(reduced[i])) as u32
    });
    Scissor {
        x: start[0],
        y: start[1],
        width: end[0] - start[0],
        height: end[1] - start[1],
    }
}
