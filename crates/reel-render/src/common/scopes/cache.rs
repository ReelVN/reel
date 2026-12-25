//! Reuse one structural proof while numeric frame values change.
use super::*;
use reel_ui::frame::FrameDrawing;
use std::sync::Arc;

pub(crate) enum Proof {
    Owned(GroupPlan),
    Shared(Arc<Cached>),
}
impl Proof {
    pub(crate) fn for_stream(
        cached: Option<Self>,
        drawing: &FrameDrawing,
        commands: reel_ui::frame::Commands<'_>,
        offset: Option<usize>,
        transitions_enabled: bool,
        capture: bool,
    ) -> Self {
        if let Some(proof) = cached {
            return proof;
        }
        Self::Owned(GroupPlan::new(
            commands,
            offset,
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
        ))
    }
}

impl std::ops::Deref for Proof {
    type Target = GroupPlan;
    fn deref(&self) -> &GroupPlan {
        match self {
            Self::Owned(plan) => plan,
            Self::Shared(plan) => &plan.plan,
        }
    }
}
pub(crate) struct Cached {
    key: Vec<u8>,
    plan: GroupPlan,
}
/// Retain one structural proof. The key contains every predicate consumed by
/// GroupPlan, including retained/capture boundaries; numeric coordinates and
/// shader parameters stay in the current drawing and are evaluated every frame.
#[derive(Default)]
pub(crate) struct Cache {
    entry: Option<Arc<Cached>>,
}
impl Cache {
    pub(crate) fn get(&mut self, drawing: &FrameDrawing, capture: bool) -> Option<Arc<Cached>> {
        let commands = drawing.commands();
        if !commands
            .iter()
            .any(|command| matches!(command.op, FrameOp::PushGroup(_)))
        {
            self.clear();
            return None;
        }
        if let Some(entry) = &self.entry
            && entry.key.len() == commands.len()
            && entry.key.iter().copied().eq(keys(drawing, capture))
        {
            return Some(entry.clone());
        }
        let key: Vec<_> = keys(drawing, capture).collect();
        let plan = GroupPlan::new(
            commands,
            Some(0),
            drawing.transitions().iter().map(|t| t.commands.clone()),
            drawing
                .capture_exclusions()
                .iter()
                .filter(|_| capture)
                .cloned(),
        );
        let result = Arc::new(Cached { key, plan });
        self.entry = Some(result.clone());
        Some(result)
    }
    pub(crate) fn clear(&mut self) {
        *self = Self::default();
    }
}
fn keys(drawing: &FrameDrawing, capture: bool) -> impl Iterator<Item = u8> + '_ {
    let commands = drawing.commands();
    let mut transitions = drawing
        .transitions()
        .iter()
        .map(|t| t.commands.clone())
        .peekable();
    let mut exclusions = drawing
        .capture_exclusions()
        .iter()
        .filter(move |_| capture)
        .cloned()
        .peekable();
    commands.iter().enumerate().map(move |(index, command)| {
        let boundary =
            touches_boundary(&mut transitions, index) | touches_boundary(&mut exclusions, index);
        let kind = match command.op {
            FrameOp::PushGroup(group) => {
                8 | (u8::from(group.feedback.is_some()) << 4)
                    | u8::from(source_over(
                        group,
                        matches!(
                            commands.get(index + 1).map(|c| c.op),
                            Some(FrameOp::PopGroup)
                        ),
                    ))
                    | (u8::from(group.composite.blend == Default::default()) << 1)
            }
            FrameOp::PopGroup => 4,
            FrameOp::PushContext(_) | FrameOp::PopContext => 5,
            FrameOp::Draw(draw) => u8::from(ordinary_draw(draw)),
            _ => 0,
        };
        kind | (u8::from(boundary) << 7)
    })
}
