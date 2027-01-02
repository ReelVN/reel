//! Foreground-scoped session state exchanged atomically during story jumps.
//!
//! Keeping all per-foreground subsystems in a single container ensures that
//! `std::mem::swap` during chapter replay cannot silently miss newly added fields.
use super::*;

/// Observable revision roots owned by the active foreground's [`RootOwner`].
#[derive(Clone, Copy, Default)]
pub(super) struct ForegroundRoots {
    pub(super) pointer: Option<RootToken>,
    pub(super) input_hints: Option<RootToken>,
    pub(super) language: Option<RootToken>,
}

/// Self-contained off-heap snapshot of a [`Foreground`] taken at a clean interaction boundary.
pub(super) struct ForegroundSnapshot {
    pub(super) root_owner: RootOwner,
    pub(super) story: story::StoryForegroundSnapshot,
    pub(super) scheduler: scheduler::SchedulerSnapshot,
    pub(super) scopes: scopes::ScopesSnapshot,
    pub(super) transitions: transitions::TransitionsSnapshot,
    pub(super) stage: stage::StageSnapshot,
    pub(super) activities: activity::ActivitiesSnapshot,
    pub(super) results: results::ResultsSnapshot,
    pub(super) particles: particles::ParticlesSnapshot,
    pub(super) media: media::MediaSnapshot,
    pub(super) narratives: narrative::ContextsSnapshot,
    pub(super) roots: ForegroundRoots,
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

    /// Capture an off-heap snapshot when no transient host-side work is in flight.
    pub(super) fn snapshot_if_clean(&self) -> Option<ForegroundSnapshot> {
        if self.saves.active() {
            return None;
        }
        Some(ForegroundSnapshot {
            root_owner: self.root_owner,
            story: self.story.snapshot_if_clean()?,
            scheduler: self.scheduler.snapshot_if_clean()?,
            scopes: self.scopes.snapshot(),
            transitions: self.transitions.snapshot_if_clean()?,
            stage: self.stage.snapshot_if_clean()?,
            activities: self.activities.snapshot_if_clean()?,
            results: self.results.snapshot_if_clean()?,
            particles: self.particles.snapshot_if_clean()?,
            media: self.media.snapshot_if_clean()?,
            narratives: self.narratives.snapshot(),
            roots: self.roots,
        })
    }

    /// Restore a [`Foreground`] from a [`ForegroundSnapshot`] against the restored heap.
    pub(super) fn restore_snapshot(
        &self,
        snapshot: &ForegroundSnapshot,
        heap: &aside_vm::Heap,
    ) -> Result<Self, AdapterError> {
        Ok(Self {
            root_owner: snapshot.root_owner,
            story: story::StoryForeground::restore_snapshot(&snapshot.story, heap)?,
            scheduler: scheduler::Scheduler::restore_snapshot(&snapshot.scheduler),
            scopes: scopes::Scopes::restore(&snapshot.scopes, heap)?,
            transitions: transitions::Transitions::restore_snapshot(&snapshot.transitions),
            stage: self.stage.restore_snapshot(&snapshot.stage, heap)?,
            activities: activity::Activities::restore_snapshot(&snapshot.activities),
            results: results::Results::restore_snapshot(&snapshot.results),
            saves: saves::PendingSaves::default(),
            particles: particles::Particles::restore_snapshot(&snapshot.particles),
            media: media::Media::restore_snapshot(&snapshot.media),
            narratives: narrative::Contexts::restore(&snapshot.narratives, heap)?,
            roots: snapshot.roots,
        })
    }
}
