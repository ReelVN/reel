//! Checkpoint capture, isolated restore and storage requests on the session thread.
use super::{AsideSessionUi, Error, Script, SliceBudget, StoryRuntime};
use crate::aside_session::restore::Restore;
use crate::saves::{SaveService, StorageEvent, StorageJob, StorageResult};
use reel_engine::aside::{
    checkpoint::{CapturedCheckpoint, CheckpointCapture, CheckpointError, CheckpointRecord},
    data::DataDocument,
    saves::{HistoryJump, SaveOperation, SaveRequestId, SaveResult},
};
use std::sync::Arc;

const SAVE_SLICE_WORK: u32 = 256;

/// How the scheduler should proceed after save maintenance in this tick.
pub(super) enum SaveTurn {
    /// Continue scheduling, even if a storage job is still running.
    Continue,
    /// Return to the host before advancing the live story.
    Yield,
}

pub(super) struct SlotSave {
    id: SaveRequestId,
    slot: String,
    title: String,
    thumbnail: Option<Arc<DataDocument>>,
}

pub(super) struct Capture {
    request: SlotSave,
    cursor: CheckpointCapture,
    started_ns: u64,
}

pub(super) struct PendingRestore {
    request: SaveRequestId,
    jump: Option<HistoryJump>,
    candidate: Restore,
}

/// One session-thread checkpoint at a time. The independent storage lane
/// can serve candidate reads while restoring, or finish a committed write.
#[derive(Default)]
pub(super) enum SaveStage {
    #[default]
    Idle,
    WaitingForStage(SlotSave),
    Capturing(Box<Capture>),
    Restoring(Box<PendingRestore>),
}

/// What can make progress for the scheduler. Only storage waits exclusively
/// for an external notification.
pub(super) enum PendingSave<'a> {
    WaitingForStage,
    Capturing,
    Restoring(&'a Restore),
    Storage,
}

impl Drop for StoryRuntime {
    fn drop(&mut self) {
        // Hosts normally drive close through close_complete. On an early drop
        // we can revoke publication, but cannot wait here for async releases.
        if self.script != Script::Closing {
            self.cancel_capture();
            let _ = self.abandon_save_stage();
            let _ = self.driver.cancel();
        }
    }
}

impl StoryRuntime {
    pub(super) fn pending_save(&self) -> Option<PendingSave<'_>> {
        match &self.save_stage {
            SaveStage::Idle => self
                .storage
                .as_ref()
                .and_then(|service| (!service.is_idle()).then_some(PendingSave::Storage)),
            SaveStage::WaitingForStage(_) => Some(PendingSave::WaitingForStage),
            SaveStage::Capturing(_) => Some(PendingSave::Capturing),
            SaveStage::Restoring(restore) => Some(PendingSave::Restoring(&restore.candidate)),
        }
    }

    fn cancel_capture(&mut self) -> Option<(SaveRequestId, u64)> {
        match std::mem::take(&mut self.save_stage) {
            SaveStage::Capturing(capture) => {
                let _ = capture.cursor.cancel(self.driver.adapter_mut());
                Some((capture.request.id, capture.started_ns))
            }
            other => {
                self.save_stage = other;
                None
            }
        }
    }

    pub(super) fn interrupt_capture(&mut self) -> Result<(), Error> {
        if let Some((id, started_ns)) = self.cancel_capture() {
            self.clock.interrupt_capture(started_ns);
            self.complete_live_save(
                id,
                SaveResult::Failed("CaptureBusy: input changed while capturing".into()),
            )?;
        }
        Ok(())
    }

    pub(super) fn abandon_save_stage(&mut self) -> Result<(), Error> {
        debug_assert!(!self.capturing());
        if let SaveStage::Restoring(restore) = std::mem::take(&mut self.save_stage) {
            self.retire_candidate(restore.candidate.into_driver())?;
        }
        Ok(())
    }

    pub(super) fn maintain_saves(
        &mut self,
        now_ns: u64,
        budget: SliceBudget,
        now: &mut impl FnMut() -> u64,
    ) -> Result<SaveTurn, Error> {
        if !self.script.active() {
            // Close interrupts capture before revoking the VM. A committed
            // write outlives its script and must drain before IDs can be reused.
            self.abandon_save_stage()?;
            drop(self.take_storage_events());
            return Ok(SaveTurn::Continue);
        }
        if self.storage.is_some() && !self.capturing() {
            let adapter = self.driver.adapter_mut();
            if adapter.save_results_pending() {
                adapter.maintain_save_results(SAVE_SLICE_WORK)?;
                self.script.wake();
                if adapter.save_results_pending() {
                    return Ok(SaveTurn::Yield);
                }
            }
            for event in self.take_storage_events() {
                self.deliver_storage(event)?;
            }
            if self.driver.adapter().save_results_pending() {
                return Ok(SaveTurn::Yield);
            }
            // Keep replacement ownership bounded to one retiring session.
            if self.retiring.is_some() {
                return Ok(SaveTurn::Continue);
            }
        }
        self.advance_save_stage(now_ns, budget, now)
    }

    fn advance_save_stage(
        &mut self,
        now_ns: u64,
        budget: SliceBudget,
        now: &mut impl FnMut() -> u64,
    ) -> Result<SaveTurn, Error> {
        let Some(service) = &mut self.storage else {
            return self.submit_save_request(now_ns);
        };
        match std::mem::take(&mut self.save_stage) {
            SaveStage::Idle => {}
            SaveStage::WaitingForStage(request) => return self.begin_capture(request, now_ns),
            SaveStage::Capturing(mut capture) => {
                let progress = capture.advance(&mut self.driver, service.max_bytes(), budget, now);
                let result = match progress {
                    Ok(false) => {
                        self.save_stage = SaveStage::Capturing(capture);
                        return Ok(SaveTurn::Yield);
                    }
                    Ok(true) => capture.cursor.finish(self.driver.adapter_mut()),
                    Err(error) => {
                        let _ = capture.cursor.cancel(self.driver.adapter_mut());
                        Err(error)
                    }
                };
                self.clock.account_pause(capture.started_ns, now_ns);
                let request = capture.request;
                let id = request.id;
                let write = result
                    .map_err(|error| error.to_string())
                    .and_then(|checkpoint| request.write(service, checkpoint));
                if let Err(error) = write {
                    self.complete_live_save(id, SaveResult::Failed(error))?;
                }
                return Ok(SaveTurn::Continue);
            }
            SaveStage::Restoring(mut restore) => {
                let progress = restore.candidate.advance(budget, now, |adapter| {
                    service_restore_request(service, adapter)
                });
                match progress {
                    Ok(false) => {
                        self.save_stage = SaveStage::Restoring(restore);
                        return Ok(SaveTurn::Yield);
                    }
                    Ok(true) => {
                        self.adopt_restore(restore.candidate, restore.jump, now_ns)?;
                        // Present the saved scene before its successor statements.
                        return Ok(SaveTurn::Yield);
                    }
                    Err(error) => {
                        self.retire_candidate(restore.candidate.into_driver())?;
                        self.complete_live_save(
                            restore.request,
                            SaveResult::Failed(error.to_string()),
                        )?;
                        return Ok(SaveTurn::Continue);
                    }
                }
            }
        }
        self.submit_save_request(now_ns)
    }

    fn take_storage_events(&mut self) -> Vec<StorageEvent> {
        let mut events = Vec::new();
        if let Some(service) = &mut self.storage {
            service.drain(&mut events, 8);
        }
        events
    }

    fn deliver_storage(&mut self, event: StorageEvent) -> Result<(), Error> {
        let live = event.request.session == self.driver.ui().session().identity();
        if live {
            self.clock.request_sample();
        }
        let result = match event.result {
            Ok(StorageResult::Loaded(checkpoint))
                if live
                    && matches!(self.save_stage, SaveStage::Idle)
                    && self.retiring.is_none() =>
            {
                return match self.start_restore(event.request, *checkpoint, None) {
                    Ok(()) => Ok(()),
                    Err(error) => self
                        .complete_live_save(event.request, SaveResult::Failed(error.to_string())),
                };
            }
            Ok(StorageResult::Loaded(_)) => {
                SaveResult::Failed("nested load during Root preparation".into())
            }
            Ok(StorageResult::Saved | StorageResult::Deleted) => SaveResult::Done,
            Ok(StorageResult::Slots(slots)) => SaveResult::Slots(slots),
            Ok(StorageResult::Data(data)) => SaveResult::Data(data),
            Err(error) => SaveResult::Failed(error),
        };
        if live {
            self.complete_live_save(event.request, result)?;
        } else if let SaveStage::Restoring(restore) = &mut self.save_stage
            && let Some(adapter) = restore.candidate.adapter_for(event.request.session)
        {
            self.clock.request_sample();
            if let Err(error) = adapter.complete_save_request(event.request, result) {
                let request = restore.request;
                self.abandon_save_stage()?;
                self.complete_live_save(request, SaveResult::Failed(error.to_string()))?;
            }
        }
        Ok(())
    }

    fn complete_live_save(
        &mut self,
        request: SaveRequestId,
        result: SaveResult,
    ) -> Result<(), Error> {
        self.driver
            .adapter_mut()
            .complete_save_request(request, result)?;
        self.script.wake();
        Ok(())
    }

    fn start_restore(
        &mut self,
        request: SaveRequestId,
        checkpoint: CheckpointRecord,
        jump: Option<HistoryJump>,
    ) -> Result<(), Error> {
        debug_assert!(self.retiring.is_none() && matches!(self.save_stage, SaveStage::Idle));
        let driver = self.build_replacement(self.driver().entry_function())?;
        let candidate = match Restore::new(driver, checkpoint) {
            Ok(candidate) => candidate,
            Err((driver, error)) => {
                self.retire_candidate(driver)?;
                return Err(error);
            }
        };
        self.save_stage = SaveStage::Restoring(Box::new(PendingRestore {
            request,
            jump,
            candidate,
        }));
        Ok(())
    }

    fn submit_save_request(&mut self, now_ns: u64) -> Result<SaveTurn, Error> {
        let service = self.storage.as_mut();
        if service.as_ref().is_some_and(|service| !service.is_idle()) {
            return Ok(SaveTurn::Continue);
        }
        let Some(request) = self.driver.adapter_mut().take_save_request() else {
            return Ok(SaveTurn::Continue);
        };
        let id = request.id;
        let Some(service) = service else {
            self.complete_live_save(
                id,
                SaveResult::Failed("save storage is not installed by this host".into()),
            )?;
            return Ok(SaveTurn::Continue);
        };
        match request.operation {
            SaveOperation::Save {
                slot,
                title,
                thumbnail,
            } => self.begin_capture(
                SlotSave {
                    id,
                    slot,
                    title,
                    thumbnail,
                },
                now_ns,
            ),
            SaveOperation::Jump { group } => {
                let result = self
                    .driver
                    .adapter()
                    .history_jump(self.driver.ui().session(), group)
                    .ok_or_else(|| "history checkpoint is no longer available".into())
                    .and_then(|(record, jump)| self.start_restore(id, record, Some(jump)));
                match result {
                    Ok(()) => Ok(SaveTurn::Yield),
                    Err(error) => {
                        self.complete_live_save(id, SaveResult::Failed(error.to_string()))?;
                        Ok(SaveTurn::Continue)
                    }
                }
            }
            operation => {
                if let Err(error) = queue_job(service, id, storage_job(operation)) {
                    self.complete_live_save(id, SaveResult::Failed(error))?;
                }
                Ok(SaveTurn::Continue)
            }
        }
    }

    fn begin_capture(&mut self, request: SlotSave, now_ns: u64) -> Result<SaveTurn, Error> {
        if self.clock.suspended()
            || self.gc_turn.is_some()
            || self.driver.activities_pending()
            || !self.driver.adapter().stage_ready()
        {
            self.save_stage = SaveStage::WaitingForStage(request);
            return Ok(SaveTurn::Continue);
        }
        match self.driver.checkpoint_begin() {
            Ok(cursor) => {
                self.save_stage = SaveStage::Capturing(Box::new(Capture {
                    request,
                    cursor,
                    started_ns: now_ns,
                }));
                Ok(SaveTurn::Yield)
            }
            Err(error) => {
                self.complete_live_save(request.id, SaveResult::Failed(error.to_string()))?;
                Ok(SaveTurn::Continue)
            }
        }
    }
}

impl SlotSave {
    fn write(
        self,
        service: &mut SaveService,
        checkpoint: CapturedCheckpoint,
    ) -> Result<(), String> {
        let job = StorageJob::Save {
            slot: self.slot,
            title: self.title,
            thumbnail: self.thumbnail,
            checkpoint,
        };
        queue_job(service, self.id, job)
    }
}

impl Capture {
    fn advance(
        &mut self,
        driver: &mut AsideSessionUi,
        max_bytes: u64,
        budget: SliceBudget,
        now: &mut impl FnMut() -> u64,
    ) -> Result<bool, CheckpointError> {
        loop {
            let complete = driver.checkpoint_step(&mut self.cursor, SAVE_SLICE_WORK)?;
            let retained_bytes = self.cursor.retained_bytes();
            if retained_bytes > max_bytes {
                return Err(CheckpointError::Contract(
                    "checkpoint exceeds storage budget",
                ));
            }
            if complete {
                return Ok(true);
            }
            // Hosts without a deadline receive a single slice.
            if budget.deadline_ns.is_none_or(|deadline| now() >= deadline) {
                return Ok(false);
            }
        }
    }
}

fn service_restore_request(
    service: &mut SaveService,
    adapter: &mut reel_engine::aside::SessionVm,
) -> Result<(), Error> {
    if !service.is_idle() {
        return Ok(());
    }
    let Some(request) = adapter.take_save_request() else {
        return Ok(());
    };
    let result = match request.operation {
        operation @ (SaveOperation::List
        | SaveOperation::Thumbnail { .. }
        | SaveOperation::ReadData { .. }) => queue_job(service, request.id, storage_job(operation)),
        _ => Err("saved Root preparation allows storage reads only".into()),
    };
    if let Err(error) = result {
        adapter.complete_save_request(request.id, SaveResult::Failed(error))?;
    }
    Ok(())
}

fn queue_job(service: &mut SaveService, id: SaveRequestId, job: StorageJob) -> Result<(), String> {
    service
        .submit(id, job)
        .map_err(|rejected| format!("save queue: {:?}", rejected.reason))
}

fn storage_job(operation: SaveOperation) -> StorageJob {
    match operation {
        SaveOperation::Load { slot } => StorageJob::Load(slot),
        SaveOperation::Copy {
            source,
            destination,
        } => StorageJob::Copy {
            source,
            destination,
        },
        SaveOperation::Delete { slot } => StorageJob::Delete(slot),
        SaveOperation::List => StorageJob::List,
        SaveOperation::Thumbnail { slot } => StorageJob::Thumbnail(slot),
        SaveOperation::ReadData { key } => StorageJob::ReadData(key),
        SaveOperation::WriteData { key, data } => StorageJob::WriteData(key, data),
        SaveOperation::DeleteData { key } => StorageJob::DeleteData(key),
        SaveOperation::Save { .. } | SaveOperation::Jump { .. } => {
            unreachable!("operation uses an in-process checkpoint")
        }
    }
}
