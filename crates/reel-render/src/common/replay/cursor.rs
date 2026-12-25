//! Command boundaries shared by target accounting and device replay.
use super::{Affine, FrameDrawing, GpuError, GroupPlan, RecordLocation, SceneTransition, Scissor};
use crate::common::retained;
use reel_ui::{frame::MaskUse, imaging::MaskMode};

pub(crate) struct Cursor<'a> {
    pub drawing: &'a FrameDrawing,
    pub commands: reel_ui::frame::Commands<'a>,
    pub next: usize,
    domain: Domain,
}

enum Domain {
    // Full drawings contain transition gaps, including zero-length gaps.
    Drawing { context: usize, transition: usize },
    // A new side replays the range once without re-entering its own transition.
    Incoming { offset: usize },
    // A mask indexes its own commands and has no frame capture exclusions.
    Mask,
}

pub(crate) enum Step<'a> {
    Command(reel_ui::frame::CommandRef<'a>),
    Transition(&'a SceneTransition),
    Excluded { command: Option<RecordLocation> },
    End,
}

pub(crate) struct StreamSource<'a> {
    pub cursor: Cursor<'a>,
    pub transform: Affine,
    pub scissor: Scissor,
}

impl<'a> StreamSource<'a> {
    pub(crate) fn drawing(
        drawing: &'a FrameDrawing,
        transform: Affine,
        scissor: Scissor,
        context: usize,
    ) -> Self {
        Self {
            cursor: Cursor {
                drawing,
                commands: drawing.commands(),
                next: 0,
                domain: Domain::Drawing {
                    context,
                    transition: 0,
                },
            },
            transform,
            scissor,
        }
    }

    pub(crate) fn groups(&self, capture: bool) -> GroupPlan {
        let cursor = &self.cursor;
        let drawing = cursor.drawing;
        let transitions_enabled = cursor.transitions_enabled();
        GroupPlan::new(
            cursor.commands,
            cursor.offset(),
            drawing
                .transitions()
                .iter()
                .filter(|_| transitions_enabled)
                .map(|transition| transition.commands.clone()),
            drawing
                .capture_exclusions()
                .iter()
                .filter(|_| capture)
                .cloned(),
        )
    }
}

/// Exactly one old-side owner. A retained target is pinned by its backend,
/// whereas replay produced a transient target that must be returned.
pub(crate) enum Previous<T> {
    Retained(T),
    Rendered(T),
}

impl<T> Previous<T> {
    pub(crate) fn target(&self) -> &T {
        match self {
            Self::Retained(target) | Self::Rendered(target) => target,
        }
    }
}

/// What the parent must do after the child returns. Warming ends the frame
/// at the old side. A cache hit enters the incoming side immediately.
pub(crate) enum Transition<'a, T> {
    Warm,
    Previous(&'a SceneTransition),
    Incoming {
        definition: &'a SceneTransition,
        previous: Previous<T>,
    },
}

pub(crate) enum Pending<'a, T, M> {
    Transition(Transition<'a, T>),
    Mask(M),
}

pub(crate) struct TransitionPass<'a, T> {
    pub source: StreamSource<'a>,
    pub resume: Transition<'a, T>,
}

impl<'a> Cursor<'a> {
    pub(crate) fn offset(&self) -> Option<usize> {
        match self.domain {
            Domain::Drawing { .. } => Some(0),
            Domain::Incoming { offset } => Some(offset),
            Domain::Mask => None,
        }
    }

    pub(crate) fn transitions_enabled(&self) -> bool {
        matches!(self.domain, Domain::Drawing { .. })
    }

    pub(crate) fn retained_context(&self) -> usize {
        match self.domain {
            Domain::Drawing { context, .. } => context,
            _ => 0,
        }
    }

    /// A transition belongs to the gap *before* a command, even at the end
    /// of a drawing. Crossing an excluded range also skips its interior gaps.
    pub(crate) fn step(&mut self, capture: bool) -> Step<'a> {
        if let Domain::Drawing { transition, .. } = &mut self.domain
            && let Some(definition) = self.drawing.transitions().get(*transition)
            && definition.commands.start == self.next
        {
            *transition += 1;
            self.next = definition.commands.end;
            if capture && !definition.capture_included {
                return Step::Excluded { command: None };
            }
            return Step::Transition(definition);
        }
        let Some(command) = self.commands.get(self.next) else {
            return Step::End;
        };
        if capture
            && let Some(offset) = self.offset()
            && let Some(end) = self.drawing.capture_exclusion_end(offset + self.next)
        {
            self.next = (end - offset).min(self.commands.len());
            if let Domain::Drawing { transition, .. } = &mut self.domain {
                *transition = self
                    .drawing
                    .transitions()
                    .partition_point(|item| item.commands.start < end);
            }
            return Step::Excluded {
                command: Some(command.origin.at),
            };
        }
        self.next += 1;
        Step::Command(command)
    }

    /// Bound a batch after its first draw without consuming the next gap.
    pub(crate) fn batch_end(&self, capture: bool) -> usize {
        let mut end = self.commands.len();
        if let Domain::Drawing { transition, .. } = self.domain
            && let Some(definition) = self.drawing.transitions().get(transition)
        {
            end = end.min(definition.commands.start);
        }
        if capture && let Some(offset) = self.offset() {
            let exclusions = self.drawing.capture_exclusions();
            let next = exclusions.partition_point(|range| range.end < offset + self.next);
            if let Some(range) = exclusions.get(next) {
                end = end.min(range.start.saturating_sub(offset));
            }
        }
        end
    }

    pub(crate) fn mask(
        &self,
        mask: MaskUse,
        transform: Affine,
        scissor: Scissor,
        at: RecordLocation,
    ) -> Result<(StreamSource<'a>, &'a MaskMode), GpuError> {
        let definition = self
            .drawing
            .masks()
            .get(&mask.mask)
            .ok_or(GpuError::Unsupported {
                at,
                record: "missing mask",
            })?;
        let source = StreamSource {
            cursor: Cursor {
                drawing: self.drawing,
                commands: definition.commands(),
                next: 0,
                domain: Domain::Mask,
            },
            transform: transform * mask.transform,
            scissor,
        };
        Ok((source, &definition.mode))
    }

    pub(crate) fn transition<T>(
        &self,
        definition: &'a SceneTransition,
        selection: &retained::Plan,
        transform: Affine,
        scissor: Scissor,
        cached: impl FnOnce(&retained::Input) -> T,
    ) -> TransitionPass<'a, T> {
        let entry = selection.entry(self.retained_context(), definition);
        if let Some(input) = entry.and_then(|(_, entry)| entry.input.as_ref()) {
            return self.incoming(
                definition,
                transform,
                scissor,
                Previous::Retained(cached(input)),
            );
        }
        let context = entry.map_or(0, |(index, _)| index + 1);
        let warm = entry.is_some_and(|(index, _)| Some(index) == selection.warm);
        TransitionPass {
            source: StreamSource::drawing(
                definition.previous.drawing(),
                transform * definition.parent_to_window * definition.previous.to_parent(),
                scissor,
                context,
            ),
            resume: if warm {
                Transition::Warm
            } else {
                Transition::Previous(definition)
            },
        }
    }

    pub(crate) fn incoming<T>(
        &self,
        definition: &'a SceneTransition,
        transform: Affine,
        scissor: Scissor,
        previous: Previous<T>,
    ) -> TransitionPass<'a, T> {
        TransitionPass {
            source: StreamSource {
                cursor: Cursor {
                    drawing: self.drawing,
                    commands: self.drawing.commands().slice(definition.commands.clone()),
                    next: 0,
                    domain: Domain::Incoming {
                        offset: definition.commands.start,
                    },
                },
                transform,
                scissor,
            },
            resume: Transition::Incoming {
                definition,
                previous,
            },
        }
    }
}
