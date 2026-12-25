//! Validation at the saved drawing boundary, before publication to a renderer.
use super::*;

pub(super) fn mask(value: &FrameImageMask) -> bool {
    value.bounds.is_finite()
        && value.parameters.iter().all(|v| v.is_finite())
        && value.images.len() == value.program.sources().len()
}
pub(super) fn command(
    command: &FrameCommand,
    current_mask: Option<u32>,
    masks: &BTreeMap<u32, Arc<FrameMask>>,
) -> Result<(), RetainError> {
    validate_op(&command.op).map_err(retained::error)?;
    let valid = match &command.op {
        FrameOp::PushGroup(value) => {
            value.invert.is_finite()
                && (0. ..=1.).contains(&value.invert)
                && value.composite.alpha.is_finite()
                && (0. ..=1.).contains(&value.composite.alpha)
                && finite(value.effect_to_target)
                && value.image_mask.as_ref().is_none_or(mask)
                && value.mask.is_none_or(|reference| {
                    finite(reference.transform)
                        && masks.contains_key(&reference.mask)
                    // The compiler numbers a mask before its children.
                        && current_mask.is_none_or(|id| reference.mask > id)
                })
                && match value.ink_bounds {
                    InkBounds::Rect(r) => r.is_finite(),
                    _ => true,
                }
        }
        _ => true,
    };
    if valid {
        Ok(())
    } else {
        Err(retained::error(BuildErrorKind::InvalidRecord))
    }
}

pub(super) fn transition(
    value: &SavedTransition,
    index: usize,
    prior: Option<&SavedTransition>,
    commands: Commands<'_>,
) -> Result<(), RetainError> {
    if value.previous >= index
        || value.commands.start > value.commands.end
        || value.commands.end > commands.len()
        || !value.progress.is_finite()
        || !(0. ..=1.).contains(&value.progress)
        || !finite(value.to_parent)
        || !finite(value.parent_to_window)
        || !finite(value.mask_to_window)
        || value.mask.as_ref().is_some_and(|m| !mask(m))
        || prior.is_some_and(|prior| prior.commands.end > value.commands.start)
    {
        return Err(retained::error(BuildErrorKind::InvalidRecord));
    }
    let mut depth = 0_usize;
    let mut contexts = 0_usize;
    for command in commands.slice(value.commands.clone()).iter() {
        match command.op {
            FrameOp::PushClip(_) | FrameOp::PushGroup(_) => depth += 1,
            FrameOp::PopClip | FrameOp::PopGroup => {
                depth = depth
                    .checked_sub(1)
                    .ok_or_else(|| retained::error(BuildErrorKind::InvalidRecord))?
            }
            FrameOp::PushContext(_) => contexts += 1,
            FrameOp::PopContext => {
                contexts = contexts
                    .checked_sub(1)
                    .ok_or_else(|| retained::error(BuildErrorKind::InvalidRecord))?
            }
            _ => {}
        }
    }
    if depth == 0 && contexts == 0 {
        Ok(())
    } else {
        Err(retained::error(BuildErrorKind::InvalidRecord))
    }
}

/// Validate interval ordering and bounds before incremental scope validation.
pub(super) fn capture_exclusions(
    command_count: usize,
    ranges: &[Range<usize>],
) -> Result<(), RetainError> {
    let mut end = 0;
    for range in ranges {
        if range.start < end || range.start >= range.end || range.end > command_count {
            return Err(retained::error(BuildErrorKind::InvalidRecord));
        }
        end = range.end;
    }
    Ok(())
}
