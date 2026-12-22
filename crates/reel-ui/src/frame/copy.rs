//! Command field copying and draw ink bounds.
use super::*;

pub(super) fn source_geometry<'a>(scene: &'a Scene, c: &Command) -> Option<&'a Geometry> {
    match c {
        Command::PushClip(id) => Some(match scene.clip(*id) {
            Clip::Fill { shape, .. } | Clip::Stroke { shape, .. } => shape,
        }),
        Command::PushGroup(id) => scene.group(*id).clip.as_ref().map(|c| match c {
            Clip::Fill { shape, .. } | Clip::Stroke { shape, .. } => shape,
        }),
        Command::Draw(id) => match scene.draw_op(*id) {
            Draw::Fill { shape, .. } | Draw::Stroke { shape, .. } => Some(shape),
            _ => None,
        },
        _ => None,
    }
}
pub(super) fn target_geometry(op: &mut FrameOp) -> Option<&mut Geometry> {
    match op {
        FrameOp::PushClip(c) => Some(match c {
            Clip::Fill { shape, .. } | Clip::Stroke { shape, .. } => shape,
        }),
        FrameOp::PushGroup(g) => g.clip.as_mut().map(|c| match c {
            Clip::Fill { shape, .. } | Clip::Stroke { shape, .. } => shape,
        }),
        FrameOp::Draw(FrameDraw::Fill { shape, .. } | FrameDraw::Stroke { shape, .. }) => {
            Some(shape)
        }
        _ => None,
    }
}
pub(super) fn source_stroke<'a>(scene: &'a Scene, c: &Command) -> Option<&'a Stroke> {
    match c {
        Command::PushClip(id) => match scene.clip(*id) {
            Clip::Stroke { stroke, .. } => Some(stroke),
            _ => None,
        },
        Command::PushGroup(id) => match &scene.group(*id).clip {
            Some(Clip::Stroke { stroke, .. }) => Some(stroke),
            _ => None,
        },
        Command::Draw(id) => match scene.draw_op(*id) {
            Draw::Stroke { stroke, .. } => Some(stroke),
            Draw::GlyphRun(g) => match &g.style {
                Style::Stroke(s) => Some(s),
                _ => None,
            },
            _ => None,
        },
        _ => None,
    }
}
pub(super) fn target_stroke(op: &mut FrameOp) -> Option<&mut Stroke> {
    match op {
        FrameOp::PushClip(Clip::Stroke { stroke, .. }) => Some(stroke),
        FrameOp::PushGroup(g) => match &mut g.clip {
            Some(Clip::Stroke { stroke, .. }) => Some(stroke),
            _ => None,
        },
        FrameOp::Draw(FrameDraw::Stroke { stroke, .. }) => Some(stroke),
        FrameOp::Draw(FrameDraw::GlyphRun(g)) => match &mut g.style {
            Style::Stroke(s) => Some(s),
            _ => None,
        },
        _ => None,
    }
}
pub(super) fn source_brush<'a>(scene: &'a Scene, c: &Command) -> Option<&'a imaging::Brush> {
    match c {
        Command::Draw(id) => match scene.draw_op(*id) {
            Draw::Fill { brush, .. } | Draw::Stroke { brush, .. } => Some(brush),
            Draw::GlyphRun(g) => Some(&g.brush),
            _ => None,
        },
        _ => None,
    }
}
pub(super) fn target_brush(op: &mut FrameOp) -> Option<&mut FrameBrush> {
    match op {
        FrameOp::Draw(FrameDraw::Fill { brush, .. } | FrameDraw::Stroke { brush, .. }) => {
            Some(brush)
        }
        FrameOp::Draw(FrameDraw::GlyphRun(g)) => Some(&mut g.brush),
        _ => None,
    }
}
pub(super) fn source_glyph<'a>(scene: &'a Scene, c: &Command) -> Option<&'a record::GlyphRun> {
    if let Command::Draw(id) = c
        && let Draw::GlyphRun(g) = scene.draw_op(*id)
    {
        Some(g)
    } else {
        None
    }
}
fn context_text<'a>(scene: &'a Scene, c: &Command, field: CopyField) -> Option<&'a str> {
    let Command::PushContext(id) = c else {
        return None;
    };
    let ctx = scene.context(*id).as_ref(scene);
    match field {
        CopyField::ContextName => match ctx.kind {
            imaging::ContextKindRef::Named(s) => Some(s),
            _ => None,
        },
        CopyField::ContextValue => match ctx.value {
            imaging::ContextValueRef::Str(s) => Some(s),
            _ => None,
        },
        CopyField::SourceFile => ctx.source.map(|s| s.file),
        _ => None,
    }
}
pub(super) fn field_size(
    scene: &Scene,
    c: &Command,
    field: CopyField,
    index: usize,
) -> Option<usize> {
    match field {
        CopyField::PathElements => match source_geometry(scene, c)? {
            Geometry::Path(p) if index < p.elements().len() => Some(size_of::<PathEl>()),
            _ => None,
        },
        CopyField::DashPattern => {
            (index < source_stroke(scene, c)?.dash_pattern.len()).then_some(size_of::<f64>())
        }
        CopyField::GradientStops => match source_brush(scene, c)? {
            imaging::Brush::Gradient(g) if index < g.stops.len() => {
                Some(size_of::<peniko::ColorStop>())
            }
            _ => None,
        },
        CopyField::Glyphs => {
            (index < source_glyph(scene, c)?.glyphs.len()).then_some(size_of::<record::Glyph>())
        }
        CopyField::NormalizedCoords => (index < source_glyph(scene, c)?.normalized_coords.len())
            .then_some(size_of::<imaging::NormalizedCoord>()),
        CopyField::Filters => {
            if let Command::PushGroup(id) = c {
                (index < filter_chain(scene.group(*id))?.len()).then_some(size_of::<Filter>())
            } else {
                None
            }
        }
        CopyField::ContextName | CopyField::ContextValue | CopyField::SourceFile => {
            (index < context_text(scene, c, field)?.len()).then_some(1)
        }
        CopyField::Done => None,
    }
}
pub(super) fn copy_field(scene: &Scene, c: &Command, job: &mut CopyJob) -> Result<(), BuildError> {
    let i = job.index;
    let op = &mut job.command.op;
    let error = || BuildError {
        at: job.command.origin.at,
        kind: BuildErrorKind::InvalidRecord,
    };
    match job.field {
        CopyField::PathElements => {
            let Geometry::Path(source) = source_geometry(scene, c).unwrap() else {
                unreachable!()
            };
            let Geometry::Path(target) = target_geometry(op).unwrap() else {
                unreachable!()
            };
            let el = source.elements()[i];
            if !valid_path_element(el) {
                return Err(error());
            }
            let points: &[_] = match &el {
                PathEl::MoveTo(p) | PathEl::LineTo(p) => std::slice::from_ref(p),
                _ => &[],
            };
            for p in points {
                job.ink = job.ink.union(InkBounds::Rect(Rect::from_points(*p, *p)));
            }
            match el {
                PathEl::QuadTo(a, b) => {
                    job.ink = job.ink.union(InkBounds::Rect(Rect::from_points(a, b)));
                }
                PathEl::CurveTo(a, b, c) => {
                    job.ink = job.ink.union(InkBounds::Rect(
                        Rect::from_points(a, b).union(Rect::from_points(c, c)),
                    ));
                }
                _ => {}
            }
            target.push(el);
        }
        CopyField::DashPattern => {
            let dash = source_stroke(scene, c).unwrap().dash_pattern[i];
            if !valid_dash(dash) {
                return Err(error());
            }
            target_stroke(op).unwrap().dash_pattern.push(dash);
        }
        CopyField::GradientStops => {
            let imaging::Brush::Gradient(source) = source_brush(scene, c).unwrap() else {
                unreachable!()
            };
            let Brush::Gradient(target) = target_brush(op).unwrap() else {
                unreachable!()
            };
            let stop = source.stops[i];
            if !valid_stop(stop) {
                return Err(error());
            }
            target.stops.push(stop);
        }
        CopyField::Glyphs => {
            let glyph = source_glyph(scene, c).unwrap().glyphs[i];
            if !valid_glyph(glyph) {
                return Err(error());
            }
            let FrameOp::Draw(FrameDraw::GlyphRun(g)) = op else {
                unreachable!()
            };
            g.glyphs.push(glyph);
        }
        CopyField::NormalizedCoords => {
            let FrameOp::Draw(FrameDraw::GlyphRun(g)) = op else {
                unreachable!()
            };
            g.normalized_coords
                .push(source_glyph(scene, c).unwrap().normalized_coords[i]);
        }
        CopyField::Filters => {
            let Command::PushGroup(id) = c else {
                unreachable!()
            };
            let FrameOp::PushGroup(g) = op else {
                unreachable!()
            };
            let filter = filter_chain(scene.group(*id)).unwrap()[i];
            if !valid_filter(filter) {
                return Err(error());
            }
            g.filters.push(filter);
        }
        CopyField::ContextName | CopyField::ContextValue | CopyField::SourceFile => {
            let byte = context_text(scene, c, job.field).unwrap().as_bytes()[i];
            let FrameOp::PushContext(ctx) = op else {
                unreachable!()
            };
            let target = match job.field {
                CopyField::ContextName => {
                    let FrameContextKind::Named(t) = &mut ctx.kind else {
                        unreachable!()
                    };
                    t
                }
                CopyField::ContextValue => {
                    let FrameContextValue::Str(t) = &mut ctx.value else {
                        unreachable!()
                    };
                    t
                }
                CopyField::SourceFile => &mut ctx.source.as_mut().unwrap().file,
                _ => unreachable!(),
            };
            target.0.push(byte);
        }
        CopyField::Done => unreachable!("completed copy job has no more elements"),
    }
    Ok(())
}
pub(super) fn initial_ink(op: &FrameOp) -> InkBounds {
    let geometry = match op {
        FrameOp::Draw(FrameDraw::Mesh(mesh)) => return mesh.ink_bounds(),
        FrameOp::Draw(FrameDraw::Fill { shape, .. } | FrameDraw::Stroke { shape, .. }) => shape,
        _ => return InkBounds::Empty,
    };
    match geometry {
        Geometry::Rect(r) => InkBounds::Rect(*r),
        Geometry::RoundedRect(r) => InkBounds::Rect(r.rect()),
        Geometry::Path(_) => InkBounds::Empty,
    }
}
pub(super) fn draw_ink(op: &FrameOp, ink: InkBounds, aa: f64) -> InkBounds {
    match op {
        FrameOp::Draw(FrameDraw::Sprites(FrameSprites { transform, .. }))
        | FrameOp::Draw(FrameDraw::Mesh(FrameMesh { transform, .. }))
        | FrameOp::Draw(FrameDraw::Fill { transform, .. }) => {
            inflate_aa(ink.transformed(*transform), aa)
        }
        FrameOp::Draw(FrameDraw::Stroke {
            transform, stroke, ..
        }) => match ink {
            InkBounds::Rect(r) => inflate_aa(
                InkBounds::Rect(r.inflate(
                    stroke.width * stroke.miter_limit.max(1.),
                    stroke.width * stroke.miter_limit.max(1.),
                ))
                .transformed(*transform),
                aa,
            ),
            other => other,
        },
        // No finite Gaussian kernel cutoff has been fixed by this semantic profile.
        FrameOp::Draw(FrameDraw::BlurredRoundedRect(_)) => InkBounds::Unbounded,
        FrameOp::Draw(FrameDraw::GlyphRun(_)) => InkBounds::Unbounded,
        _ => ink,
    }
}
