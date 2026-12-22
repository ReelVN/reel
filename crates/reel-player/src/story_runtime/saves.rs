//! Checkpoint capture, isolated restore and storage requests on the session thread.
use super::{AsideSessionUi, Error, SliceBudget, StoryRuntime, WakeSource, history::HistoryWindow};
use crate::aside_session::restore::Restore;
use crate::saves::{SaveService, StorageEvent, StorageJob, StorageResult};
use reel_engine::aside::{
    checkpoint::{CapturedCheckpoint, CheckpointCapture, CheckpointError, CheckpointRecord},
    data::DataDocument,
    saves::{SaveOperation, SaveRequestId, SaveResult},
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

struct SlotSave {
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

/// Storage is injected independently of the window and audio backend.
pub struct RuntimeSaves {
    pub(super) service: SaveService,
    max_snapshot_bytes: u64,
    waiting_for_stage: Option<SlotSave>,
    captured: Option<CapturedCheckpoint>,
    restore: Option<PendingRestore>,
    pub(super) history: HistoryWindow,
}

impl RuntimeSaves {
    /// Pair an ordered storage service with the per-checkpoint byte limit.
    pub fn new(service: SaveService, max_snapshot_bytes: u64) -> Self {
        Self {
            service,
            max_snapshot_bytes,
            waiting_for_stage: None,
            captured: None,
            restore: None,
            history: Default::default(),
        }
    }

    /// Whether storage, a deferred slot save or a restore still has work.
    pub fn busy(&self) -> bool {
        self.waiting_for_stage.is_some() || self.restore.is_some() || !self.service.is_idle()
    }

    pub(super) fn wake_source(
        &self,
        can_resume: bool,
        live: &reel_engine::aside::SessionVm,
    ) -> Option<WakeSource> {
        if let Some(restore) = &self.restore {
            return Some(if can_resume && restore.candidate.ready() {
                WakeSource::Ready
            } else {
                WakeSource::Save
            });
        }
        (live.save_results_pending()
            || (self.waiting_for_stage.is_some() || live.has_save_requests())
                && self.service.is_idle())
        .then_some(WakeSource::Save)
    }
}

impl Drop for StoryRuntime {
    fn drop(&mut self) {
        if let Some(capture) = self.capture.take() {
            let _ = capture.cursor.cancel(self.driver.adapter_mut());
        }
    }
}

impl StoryRuntime {
    pub(super) fn interrupt_capture(&mut self) -> Result<(), Error> {
        if let Some(capture) = self.capture.take() {
            let _ = capture.cursor.cancel(self.driver.adapter_mut());
            self.clock.interrupt_capture(capture.started_ns);
            self.complete_live_save(
                capture.request.id,
                SaveResult::Failed("CaptureBusy: input changed while capturing".into()),
            )?;
        }
        Ok(())
    }

    pub(super) fn maintain_saves(
        &mut self,
        now_ns: u64,
        budget: SliceBudget,
        now: &mut impl FnMut() -> u64,
    ) -> Result<SaveTurn, Error> {
        let Some(saves) = self.saves.as_deref_mut() else {
            if self.starting.is_some() {
                return Ok(SaveTurn::Continue);
            }
            if let Some(request) = self.driver.adapter_mut().take_save_request() {
                self.complete_live_save(
                    request.id,
                    SaveResult::Failed("save storage is not installed by this host".into()),
                )?;
            }
            return Ok(SaveTurn::Continue);
        };
        if self.closing || self.starting.is_some() {
            saves.retire();
            return Ok(SaveTurn::Continue);
        }
        let adapter = self.driver.adapter_mut();
        if self.capture.is_none() && adapter.save_results_pending() {
            adapter.maintain_save_results(SAVE_SLICE_WORK)?;
            self.runnable = true;
            if adapter.save_results_pending() {
                return Ok(SaveTurn::Yield);
            }
        }
        for event in saves.take_events() {
            self.clock_sample_requested = true;
            self.deliver_storage(event)?;
        }
        if !self.capturing() && self.driver.adapter().save_results_pending() {
            return Ok(SaveTurn::Yield);
        }
        // Keep replacement ownership bounded to one retiring session.
        if self.retiring.is_some() {
            return Ok(SaveTurn::Continue);
        }
        let saves = self.saves.as_mut().unwrap();
        match saves.advance_restore(budget, now) {
            RestoreStep::Idle => {}
            RestoreStep::Preparing => return Ok(SaveTurn::Yield),
            RestoreStep::Ready(candidate) => {
                self.adopt_restore(candidate, now_ns)?;
                // Present the saved scene before executing its successor statements.
                return Ok(SaveTurn::Yield);
            }
            RestoreStep::Failed(request, error) => {
                self.complete_live_save(request, SaveResult::Failed(error.to_string()))?;
            }
        }
        if self.capturing() {
            return self.advance_capture(now_ns, budget, now);
        }
        self.submit_save_request(now_ns)
    }

    fn deliver_storage(&mut self, event: StorageEvent) -> Result<(), Error> {
        let candidate = self
            .saves
            .as_mut()
            .and_then(|saves| saves.restore.as_mut())
            .and_then(|restore| restore.candidate.adapter_for(event.request.session));
        let result = match event.result {
            Ok(StorageResult::Loaded(checkpoint)) if candidate.is_none() => {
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
        if let Some(adapter) = candidate {
            adapter.complete_save_request(event.request, result)?;
        } else {
            self.complete_live_save(event.request, result)?;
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
        self.runnable = true;
        Ok(())
    }

    fn advance_capture(
        &mut self,
        now_ns: u64,
        budget: SliceBudget,
        now: &mut impl FnMut() -> u64,
    ) -> Result<SaveTurn, Error> {
        let saves = self.saves.as_mut().unwrap();
        let capture = self.capture.as_mut().unwrap();
        let Some(progress) = capture
            .advance(&mut self.driver, saves.max_snapshot_bytes, budget, now)
            .transpose()
        else {
            return Ok(SaveTurn::Yield);
        };
        let capture = self.capture.take().unwrap();
        let result = match progress {
            Ok(bytes) => capture
                .cursor
                .finish(self.driver.adapter_mut())
                .map(|record| (record, bytes)),
            Err(error) => {
                let _ = capture.cursor.cancel(self.driver.adapter_mut());
                Err(error)
            }
        };
        self.clock.account_pause(capture.started_ns, now_ns);
        match result {
            Ok((record, bytes)) => {
                let id = capture.request.id;
                if let Err(error) = saves.write_checkpoint(capture.request, record, bytes) {
                    self.complete_live_save(id, SaveResult::Failed(error))?;
                }
            }
            Err(error) => {
                self.complete_live_save(capture.request.id, SaveResult::Failed(error.to_string()))?;
            }
        }
        Ok(SaveTurn::Continue)
    }

    fn start_restore(
        &mut self,
        request: SaveRequestId,
        checkpoint: CheckpointRecord,
        history_group: Option<u64>,
    ) -> Result<(), Error> {
        let driver = self.build_replacement(self.driver().entry_function())?;
        self.saves.as_mut().unwrap().restore = Some(PendingRestore {
            request,
            history_group,
            candidate: Restore::new(driver, checkpoint)?,
        });
        Ok(())
    }

    fn submit_save_request(&mut self, now_ns: u64) -> Result<SaveTurn, Error> {
        let saves = self.saves.as_mut().unwrap();
        if !saves.service.is_idle() {
            return Ok(SaveTurn::Continue);
        }
        if saves.waiting_for_stage.is_none() {
            let Some(request) = self.driver.adapter_mut().take_save_request() else {
                return Ok(SaveTurn::Continue);
            };
            let id = request.id;
            match request.operation {
                SaveOperation::Save {
                    slot,
                    title,
                    thumbnail,
                } => {
                    saves.waiting_for_stage = Some(SlotSave {
                        id,
                        slot,
                        title,
                        thumbnail,
                    });
                }
                SaveOperation::Jump { group } => {
                    let record = self
                        .driver
                        .adapter()
                        .tracks_history()
                        .then(|| saves.history.record(self.driver.ui().session(), group))
                        .flatten();
                    let error = match record {
                        Some(record) => match self.start_restore(id, record, Some(group)) {
                            Ok(()) => return Ok(SaveTurn::Yield),
                            Err(error) => error.to_string(),
                        },
                        None => "history checkpoint is no longer available".into(),
                    };
                    self.complete_live_save(id, SaveResult::Failed(error))?;
                    return Ok(SaveTurn::Continue);
                }
                operation => {
                    let job = storage_job(operation);
                    if let Err(error) =
                        queue_job(&mut saves.service, id, job, saves.max_snapshot_bytes)
                    {
                        self.complete_live_save(id, SaveResult::Failed(error))?;
                    }
                    return Ok(SaveTurn::Continue);
                }
            }
        }
        if self.clock.suspended()
            || self.gc.active()
            || self.driver.activities_pending()
            || !self.driver.adapter().stage_ready()
        {
            return Ok(SaveTurn::Continue);
        }
        let request = saves.waiting_for_stage.take().unwrap();
        match self.driver.checkpoint_begin() {
            Ok(cursor) => {
                self.capture = Some(Box::new(Capture {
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

struct PendingRestore {
    request: SaveRequestId,
    history_group: Option<u64>,
    candidate: Restore,
}

enum RestoreStep {
    Idle,
    Preparing,
    Ready(Box<AsideSessionUi>),
    Failed(SaveRequestId, Error),
}

impl RuntimeSaves {
    // A committed write outlives its script. Keep draining the ordered lane
    // and release its charged checkpoint only when the worker replies.
    fn retire(&mut self) {
        self.restore = None;
        self.waiting_for_stage = None;
        self.history.reset();
        drop(self.take_events());
    }

    fn take_events(&mut self) -> Vec<StorageEvent> {
        let mut events = Vec::new();
        self.service.drain(&mut events, 8);
        if !events.is_empty() {
            self.captured = None;
        }
        events
    }

    fn advance_restore(
        &mut self,
        budget: SliceBudget,
        now: &mut impl FnMut() -> u64,
    ) -> RestoreStep {
        let Some(restore) = &mut self.restore else {
            return RestoreStep::Idle;
        };
        let progress = restore.candidate.advance(budget, now, |adapter| {
            service_restore_request(&mut self.service, self.max_snapshot_bytes, adapter)
        });
        match progress {
            Ok(false) => RestoreStep::Preparing,
            Ok(true) => {
                let restore = self.restore.take().unwrap();
                let mut candidate = restore.candidate.into_driver();
                match restore.history_group {
                    Some(group) => self.history.adopt(&mut candidate, group),
                    None => self.history.reset(),
                }
                RestoreStep::Ready(candidate)
            }
            Err(error) => {
                let request = restore.request;
                self.restore = None;
                RestoreStep::Failed(request, error)
            }
        }
    }

    fn write_checkpoint(
        &mut self,
        request: SlotSave,
        checkpoint: CapturedCheckpoint,
        retained_bytes: u64,
    ) -> Result<(), String> {
        let SlotSave {
            id,
            slot,
            title,
            thumbnail,
        } = request;
        let job = StorageJob::Save {
            slot,
            title,
            thumbnail,
            checkpoint: checkpoint.shared_record(),
        };
        queue_job(&mut self.service, id, job, retained_bytes)?;
        self.captured = Some(checkpoint);
        Ok(())
    }
}

impl Capture {
    fn advance(
        &mut self,
        driver: &mut AsideSessionUi,
        max_bytes: u64,
        budget: SliceBudget,
        now: &mut impl FnMut() -> u64,
    ) -> Result<Option<u64>, CheckpointError> {
        loop {
            let complete = driver.checkpoint_step(&mut self.cursor, SAVE_SLICE_WORK)?;
            let retained_bytes = self.cursor.retained_bytes();
            if retained_bytes > max_bytes {
                return Err(CheckpointError::Contract(
                    "checkpoint exceeds storage budget",
                ));
            }
            if complete {
                return Ok(Some(retained_bytes));
            }
            // Hosts without a deadline receive a single slice.
            if budget.deadline_ns.is_none_or(|deadline| now() >= deadline) {
                return Ok(None);
            }
        }
    }
}

fn service_restore_request(
    service: &mut SaveService,
    max_snapshot_bytes: u64,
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
        | SaveOperation::ReadData { .. }) => queue_job(
            service,
            request.id,
            storage_job(operation),
            max_snapshot_bytes,
        ),
        _ => Err("saved Root preparation allows storage reads only".into()),
    };
    if let Err(error) = result {
        adapter.complete_save_request(request.id, SaveResult::Failed(error))?;
    }
    Ok(())
}

fn queue_job(
    service: &mut SaveService,
    id: SaveRequestId,
    job: StorageJob,
    checkpoint_bytes: u64,
) -> Result<(), String> {
    // Writes already own their data. Reads reserve the configured upper bound.
    let retained = match &job {
        StorageJob::Save { thumbnail, .. } => checkpoint_bytes
            .saturating_add(thumbnail.as_ref().map_or(0, |data| data.retained_bytes())),
        StorageJob::WriteData(_, data) => data.retained_bytes(),
        _ => checkpoint_bytes,
    };
    service
        .submit(id, job, retained)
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
