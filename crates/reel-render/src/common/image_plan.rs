//! CPU-only image and mask demand for the commands that a preparation replays.
use super::{GpuError};
use reel_core::budget::BudgetCategory;
use reel_ui::{
    frame::{FrameDraw, FrameImageMask, FrameOp, RecordLocation, RenderFrame},
    peniko::{Brush, ImageFormat},
    resources::{ResourceHandle, ResourceLease, ResourceView},
};
use std::collections::HashSet;

pub(crate) struct Required<'a> {
    pub(crate) source: &'a ResourceLease,
    pub(crate) at: RecordLocation,
    pub(crate) texture: Option<super::resources::TextureUploadLayout>,
}

/// Logical image handle resolved through a separately planned physical page.
pub(crate) struct Alias<'a> {
    pub(crate) source: &'a ResourceLease,
    pub(crate) backing: &'a ResourceLease,
}
pub(crate) struct Mask<'a> {
    pub(crate) definition: &'a FrameImageMask,
    /// Transitions replace the destination. Groups use their declared blend.
    #[cfg(feature = "wgpu")]
    pub(crate) group_blend: Option<reel_ui::frame::BlendMode>,
    pub(crate) at: RecordLocation,
}

pub(crate) struct Plan<'a> {
    pub(crate) images: Vec<Required<'a>>,
    pub(crate) aliases: Vec<Alias<'a>>,
    pub(crate) masks: Vec<Mask<'a>>,
}

pub(crate) fn collect<'a>(
    frames: impl Iterator<Item = &'a RenderFrame>,
    max_dimension: u32,
    capture: bool,
    selection: &super::retained::Plan,
) -> Result<Plan<'a>, GpuError> {
    let mut plan = Plan {
        images: Vec::new(),
        aliases: Vec::new(),
        masks: Vec::new(),
    };
    let mut seen = HashSet::new();
    let mut seen_backings = HashSet::new();
    let mut drawings = Vec::new();
    let mut visited_drawings = HashSet::new();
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
        if !visited_drawings.insert(frame as *const _) {
            continue;
        }
        let resources = frame.resources();
        let mut visited = HashSet::new();
        let mut used = Vec::new();
        let mut used_handles = HashSet::new();
        let mut streams = Vec::new();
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
                    #[cfg(feature = "wgpu")]
                    group_blend: None,
                    at,
                });
                for &handle in &mask.images {
                    if used_handles.insert(handle) {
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
                                if used_handles.insert(handle) {
                                    used.push((handle, at));
                                }
                            }
                        }
                        if let Some(mask) = group.mask
                            && visited.insert(mask.mask)
                        {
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
                                #[cfg(feature = "wgpu")]
                                group_blend: Some(group.composite.blend),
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
                    if used_handles.insert(handle) {
                        used.push((handle, at));
                    }
                }
            }
        }
        for (handle, at) in used {
            if !seen.insert(handle) {
                continue;
            }
            let source = resources.lease(handle).ok_or(GpuError::Unsupported {
                at,
                record: "missing image lease",
            })?;
            let backing = source.image_backing();
            if backing.handle() != source.handle() {
                plan.aliases.push(Alias { source, backing });
            }
            if !seen_backings.insert(backing.handle()) {
                continue;
            }
            let source = backing;
            let mut texture = None;
            let size = if let Some(descriptor) = source.texture_descriptor() {
                let upload = super::resources::TextureUploadLayout::new(descriptor)?;
                texture = Some(upload);
                upload.layout.storage_size
            } else if let Some(image) = source.image_descriptor() {
                if image.format != ImageFormat::Rgba8 {
                    return Err(GpuError::Unsupported {
                        at,
                        record: "image format",
                    });
                }
                [image.width, image.height]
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
            plan.images.push(Required {
                source,
                at,
                texture,
            });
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
            category: Some(BudgetCategory::GpuResource),
            requested: bytes,
            available: limit,
        });
    }
    Ok(())
}

#[cfg(test)]
#[path = "image_plan_tests.rs"]
mod tests;
