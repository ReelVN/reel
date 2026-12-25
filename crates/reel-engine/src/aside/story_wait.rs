//! A story wait owns either an observation or one terminal input. Only a
//! selection needs an independent root once the native entry has returned.
use super::{
    AdapterError, HostResponse, HostTicket, SessionVm, TaskId, WaitId, choice::RetainedKeys,
    dialogue, stage,
};
use crate::{
    CancellationReason, Completion, CompletionDelivery, CompletionOutcome, InteractionId,
    OwnerHandle, Session,
};
use aside_vm::{Heap, Value};

pub(super) enum StoryInput {
    // Either null or the Speech receiver, still rooted by the native frame.
    Advance(Value),
    Choice(RetainedKeys),
}

impl StoryInput {
    fn value(&self, outcome: &CompletionOutcome) -> Result<Value, AdapterError> {
        match (self, outcome) {
            (Self::Advance(value), CompletionOutcome::Advanced) => Ok(*value),
            (Self::Choice(keys), CompletionOutcome::Selected(key)) => keys.lookup(key),
            (Self::Advance(_), CompletionOutcome::Selected(_)) => {
                Err(AdapterError::Input("choice completion without keys"))
            }
            _ => Err(AdapterError::Input("completion kind mismatch")),
        }
    }

    fn release(self, heap: &mut Heap) -> Result<(), AdapterError> {
        if let Self::Choice(keys) = self {
            keys.release(heap)?;
        }
        Ok(())
    }
}

pub(super) enum PendingInteractionKind {
    // Playback observation never claims a result or arms advancement.
    Reveal,
    Input {
        reply: StoryInput,
        claimed: Option<Completion>,
    },
}

impl PendingInteractionKind {
    pub(super) fn input(reply: StoryInput) -> Self {
        Self::Input {
            reply,
            claimed: None,
        }
    }
}

pub(super) struct PendingInteraction {
    pub(super) kind: PendingInteractionKind,
    pub(super) interaction: InteractionId,
    pub(super) wait: WaitId,
}

impl PendingInteraction {
    pub(super) fn poll(
        &mut self,
        session: &mut Session,
        owner: OwnerHandle,
    ) -> Result<Option<Value>, AdapterError> {
        let PendingInteractionKind::Input { reply, claimed } = &mut self.kind else {
            let dialogue = session.open_dialogue(self.interaction)?;
            return Ok(dialogue::revealed(dialogue).then_some(Value::NULL));
        };
        // A failed delivery must keep the same claim and the original keys
        // together for the next attempt, without consuming a second result.
        if claimed.is_none() {
            *claimed = session.take_completion();
        }
        let Some(completion) = claimed else {
            return Ok(None);
        };
        if completion.interaction_id() != self.interaction || completion.owner() != owner {
            return Err(AdapterError::Input("completion identity mismatch"));
        }
        if completion.delivery() != CompletionDelivery::Resume {
            return Err(AdapterError::Input("cleanup-only completion"));
        }
        reply.value(completion.outcome()).map(Some)
    }

    pub(super) fn cancel(self, session: &mut Session, heap: &mut Heap) -> Result<(), AdapterError> {
        session.cancel_interaction(CancellationReason::OwnerRevoked);
        session.take_completion();
        self.release(heap)
    }

    pub(super) fn release(self, heap: &mut Heap) -> Result<(), AdapterError> {
        if let PendingInteractionKind::Input { reply, .. } = self.kind {
            reply.release(heap)?;
        }
        Ok(())
    }
}

impl SessionVm {
    // A failed response leaves the session's existing interaction intact.
    pub(super) fn accept_story_input(
        &mut self,
        ticket: HostTicket,
        interaction: InteractionId,
        reply: StoryInput,
    ) -> Result<(), AdapterError> {
        if let Err(error) = self
            .mark_input(ticket, interaction, &reply)
            .and_then(|()| self.respond(ticket, HostResponse::Pending(ticket.wait_id())))
        {
            self.story.cancel_pending(interaction);
            reply.release(self.vm.heap_mut())?;
            return Err(error);
        }
        self.install_wait(ticket, interaction, PendingInteractionKind::input(reply));
        Ok(())
    }

    pub(super) fn install_wait(
        &mut self,
        ticket: HostTicket,
        interaction: InteractionId,
        kind: PendingInteractionKind,
    ) {
        self.scheduler.install_interaction(
            ticket.task,
            PendingInteraction {
                kind,
                interaction,
                wait: ticket.wait_id(),
            },
        );
        self.stage.record_change(stage::ProjectionOrigin::Authored);
    }

    /// Whether story interaction playback or input has a result for the next VM slice.
    /// A completed reveal observation is ready before its VM wait is settled.
    pub fn completion_pending(&self, session: &Session) -> bool {
        session.completion_pending()
            || self
                .scheduler
                .interaction()
                .is_some_and(|pending| match &pending.kind {
                    PendingInteractionKind::Reveal => session
                        .open_dialogue(pending.interaction)
                        .is_ok_and(dialogue::revealed),
                    PendingInteractionKind::Input { claimed, .. } => {
                        claimed.as_ref().is_some_and(|completion| {
                            completion.delivery() == CompletionDelivery::Resume
                                && self.vm.wait_is_pending(pending.wait)
                        })
                    }
                })
    }

    pub(super) fn cancel_story_wait(
        &mut self,
        session: &mut Session,
        task: TaskId,
    ) -> Result<(), AdapterError> {
        if let Some(pending) = self.scheduler.take_interaction(task) {
            pending.cancel(session, self.vm.heap_mut())?;
        }
        Ok(())
    }
}
