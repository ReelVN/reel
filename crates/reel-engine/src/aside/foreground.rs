//! Foreground-scoped session state exchanged atomically during story jumps.
//!
//! Keeping all per-foreground subsystems in a single container ensures that
//! `std::mem::swap` during chapter replay cannot silently miss newly added fields.
use super::*;

/// Observable revision roots owned by the active foreground's [`RootOwner`].
#[derive(Default)]
pub(super) struct ForegroundRoots {
    pub(super) pointer: Option<RootToken>,
    pub(super) input_hints: Option<RootToken>,
    pub(super) language: Option<RootToken>,
}

/// Complete session-side foreground state for either the live run or a parked jump draft.
pub(super) struct Foreground {
    pub(super) root_owner: RootOwner,
    pub(super) story: story::StoryForeground,
    pub(super) scheduler: scheduler::Scheduler,
    pub(super) scopes: scopes::Scopes,
    pub(super) transitions: transitions::Transitions,
    pub(super) stage: stage::StageBinding,
    pub(super) activities: activity::Activities,
    pub(super) results: results::Results,
    pub(super) saves: saves::PendingSaves,
    pub(super) particles: particles::Particles,
    pub(super) media: media::Media,
    pub(super) narratives: narrative::Contexts,
    pub(super) roots: ForegroundRoots,
}

impl Foreground {
    pub(super) fn new(root_owner: RootOwner, stage: stage::StageBinding) -> Self {
        Self {
            root_owner,
            story: Default::default(),
            scheduler: Default::default(),
            scopes: Default::default(),
            transitions: Default::default(),
            stage,
            activities: Default::default(),
            results: Default::default(),
            saves: Default::default(),
            particles: Default::default(),
            media: Default::default(),
            narratives: Default::default(),
            roots: Default::default(),
        }
    }
}
