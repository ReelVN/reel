//! CPU-only image and mask demand for the commands that a preparation replays.
use super::GpuError;
use hashbrown::HashSet;
use reel_core::budget::Domain;
use reel_ui::{
    frame::{FrameDraw, FrameImageMask, FrameOp, RecordLocation, RenderFrame},
    peniko::Brush,
    resources::{ResourceHandle, ResourceLease, ResourceView},
};
use smallvec::SmallVec;

pub(crate) struct Required<'a> {
    pub(crate) source: &'a ResourceLease,
    pub(crate) at: RecordLocation,
}

pub(crate) struct Mask<'a> {
    pub(crate) definition: &'a FrameImageMask,
    pub(crate) at: RecordLocation,
}

pub(crate) struct Plan<'a> {
    pub(crate) images: Vec<Required<'a>>,
    pub(crate) masks: Vec<Mask<'a>>,
}

/// Only the eventual frame has authoritative command locations. Skip sources
/// that need a reload or a size diagnostic until that plan is known.
pub(crate) fn stage(
    root: reel_ui::core::WidgetId,
    sources: &[ResourceLease],
    max_dimension: u32,
    prepared: impl Fn(ResourceHandle) -> bool,
) -> impl Iterator<Item = Required<'_>> {
    let at = RecordLocation {
        fragment: 0,
        command: 0,
        mask_depth: 0,
        owner: root,
    };
    let mut seen = HashSet::with_capacity(sources.len());
    sources.iter().filter_map(move |source| {
        let size = source.image_descriptor()?.layout.storage_size;
        (size.iter().all(|&n| n > 0 && n <= max_dimension)
            && seen.insert(source.handle())
            && (source.pixel_discard_pending() || prepared(source.handle())))
        .then_some(Required { source, at })
    })
}

pub(crate) fn collect<'a>(
    frames: impl Iterator<Item = &'a RenderFrame>,
    max_dimension: u32,
    capture: bool,
    selection: &super::retained::Plan,
) -> Result<Plan<'a>, GpuError> {
    let mut plan = Plan {
        images: Vec::new(),
        masks: Vec::new(),
    };
    let mut seen = HashSet::new();
    let mut drawings = SmallVec::<[_; 2]>::new();
    let mut visited_drawings = SmallVec::<[*const _; 2]>::new();
    for frame in frames {
        let at = frame.commands().get(0).map_or(
            RecordLocation {
                fragment: 0,
                command: 0,
                mask_depth: 0,
                owner: frame.geometry().root_id(),
            },
            |c| c.origin.at,
        );
        drawings.push((frame.drawing(), at));
    }
    while let Some((frame, fallback_at)) = drawings.pop() {
        let ptr = frame as *const _;
        if visited_drawings.contains(&ptr) {
            continue;
        }
        visited_drawings.push(ptr);
        let resources = frame.resources();
        let mut visited = SmallVec::<[_; 4]>::new();
        let mut used = SmallVec::<[(ResourceHandle, RecordLocation); 8]>::new();
        let mut streams = SmallVec::<[_; 4]>::new();
        streams.push((frame.commands(), Some(0)));
        for transition in frame.transitions() {
            if !selection.transition_needed(transition) || capture && !transition.capture_included {
                continue;
            }
            let at = frame
                .commands()
                .get(transition.commands.start)
                .map_or(fallback_at, |c| c.origin.at);
            if selection.old_needed(transition) {
                drawings.push((transition.previous.drawing(), at));
            }
            if let Some(mask) = &transition.mask {
                // Progress zero still requires both images before the target is accepted.
                plan.masks.push(Mask {
                    definition: mask,
                    at,
                });
                for &handle in &mask.images {
                    if seen.insert(handle) {
                        used.push((handle, at));
                    }
                }
            }
        }
        while let Some((commands, offset)) = streams.pop() {
            let mut index = 0;
            while index < commands.len() {
                if capture
                    && let Some(offset) = offset
                    && let Some(end) = frame.capture_exclusion_end(offset + index)
                {
                    index = (end - offset).min(commands.len());
                    continue;
                }
                let command = commands.at(index);
                index += 1;
                if let Some(offset) = offset
                    && !selection.selected(frame, offset + index - 1)
                {
                    continue;
                }
                let at = command.origin.at;
                let handles: &[ResourceHandle] = match command.op {
                    FrameOp::Draw(
                        FrameDraw::Fill {
                            brush: Brush::Image(brush),
                            ..
                        }
                        | FrameDraw::Stroke {
                            brush: Brush::Image(brush),
                            ..
                        },
                    ) => std::slice::from_ref(&brush.image.resource),
                    FrameOp::Draw(FrameDraw::Sprites(s)) => {
                        std::slice::from_ref(&s.brush.image.resource)
                    }
                    FrameOp::Draw(FrameDraw::Mesh(mesh)) => {
                        std::slice::from_ref(&mesh.brush.image.resource)
                    }
                    FrameOp::Draw(FrameDraw::GlyphRun(g)) => match &g.brush {
                        Brush::Image(brush) => std::slice::from_ref(&brush.image.resource),
                        _ => &[],
                    },
                    FrameOp::PushGroup(group) => {
                        for effect in group.effect.iter().chain(group.mask_effect.iter()) {
                            for &handle in &effect.images {
                                if seen.insert(handle) {
                                    used.push((handle, at));
                                }
                            }
                        }
                        if let Some(mask) = group.mask
                            && !visited.contains(&mask.mask)
                        {
                            visited.push(mask.mask);
                            let definition =
                                frame.masks().get(&mask.mask).ok_or(GpuError::Unsupported {
                                    at,
                                    record: "missing mask",
                                })?;
                            streams.push((definition.commands(), None));
                        }
                        if let Some(mask) = &group.image_mask {
                            plan.masks.push(Mask {
                                definition: mask,
                                at,
                            });
                            &mask.images
                        } else {
                            &[]
                        }
                    }
                    _ => continue,
                };
                for &handle in handles {
                    if seen.insert(handle) {
                        used.push((handle, at));
                    }
                }
            }
        }
        for (handle, at) in used {
            let source = resources.lease(handle).ok_or(GpuError::Unsupported {
                at,
                record: "missing image lease",
            })?;
            let size = if let Some(image) = source.image_descriptor() {
                image.layout.storage_size
            } else if let ResourceView::Yuv420(image) = source.view() {
                image.size()
            } else {
                return Err(GpuError::Unsupported {
                    at,
                    record: "non-image resource",
                });
            };
            if size.contains(&0) || size.iter().any(|&n| n > max_dimension) {
                return Err(GpuError::InvalidSize);
            }
            plan.images.push(Required { source, at });
        }
    }
    Ok(plan)
}

/// Report exactly the missing sources. The common resident path allocates nothing.
pub(crate) fn missing_pixels<'a>(
    sources: impl Iterator<Item = &'a ResourceLease>,
) -> Option<crate::PixelDemand> {
    crate::PixelDemand::new(
        sources
            .filter(|s| s.pixel_byte_len().is_some() && !s.pixels_resident())
            .cloned()
            .collect(),
    )
}

pub(crate) fn required_pixels(
    source: &ResourceLease,
) -> Result<reel_ui::resources::ResourcePixels, GpuError> {
    source.read_pixels().ok_or_else(|| {
        if source.pixel_byte_len().is_none() {
            GpuError::InvalidSize
        } else {
            GpuError::PixelsNeeded(crate::PixelDemand::new(vec![source.clone()]).unwrap())
        }
    })
}

pub(crate) fn check_residency(bytes: u64, limit: u64) -> Result<(), GpuError> {
    if bytes > limit {
        return Err(GpuError::Budget {
            domain: "image residency",
            category: Some(Domain::Texture),
            requested: bytes,
            available: limit,
        });
    }
    Ok(())
}

#[cfg(test)]
#[path = "image_plan_tests.rs"]
mod tests;
