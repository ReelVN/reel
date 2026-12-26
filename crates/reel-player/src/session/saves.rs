//! Storage is independent of replay. Only a fully read slot can park the chapter.
use super::*;
use crate::saves::{SaveService, StorageJob, StorageResult};
use reel_engine::aside::saves::{SaveOperation, SaveRequestId, SaveResult};

impl Drop for Game {
    fn drop(&mut self) {
        if self.script != Script::Closing {
            let _ = self.close();
        }
    }
}

impl Game {
    pub(super) fn storage_busy(&self) -> bool {
        self.storage
            .as_ref()
            .is_some_and(|service| !service.is_idle())
    }

    fn finish_request(&mut self, id: SaveRequestId, result: SaveResult) -> Result<(), Error> {
        if matches!(
            self.session.step(Step::Saved(id, result), || 0)?,
            Progress::Wake
        ) {
            self.script.wake();
            self.clock.request_sample();
        }
        Ok(())
    }

    pub(super) fn finish_jump(&mut self, now_ns: u64) {
        if !self.session.jumping() && self.jump_request.take().is_some() {
            self.clock
                .rebase(now_ns, (self.session.logical_time() * 1e9) as u64);
            self.clock_batch = None;
            self.script.wake();
        }
    }

    pub(crate) fn fail_jump(&mut self, now_ns: u64, error: String) -> Result<(), Error> {
        let Some((id, started)) = self.jump_request.take() else {
            return Ok(());
        };
        if self.session.jumping() {
            self.abort_jump()?;
        }
        self.clock.account_pause(started, now_ns);
        self.finish_request(id, SaveResult::Failed(error))
    }

    fn continue_jump(
        &mut self,
        budget: SliceBudget,
        now: &mut impl FnMut() -> u64,
    ) -> Result<(), Error> {
        if !self.session.jump_ready()
            && let Err(error) = self.advance_jump(budget, &mut *now)
        {
            self.fail_jump(now(), error.to_string())?;
        }
        Ok(())
    }

    pub(super) fn maintain_saves(
        &mut self,
        now_ns: u64,
        budget: SliceBudget,
        now: &mut impl FnMut() -> u64,
    ) -> Result<bool, Error> {
        self.finish_jump(now_ns);
        if self.jump_request.is_some() {
            if self.session.jump_needs_storage() {
                let mut events = Vec::new();
                if let Some(service) = &mut self.storage {
                    service.drain(&mut events, 8);
                }
                for event in events {
                    if event.request.session != self.session.reader().identity() {
                        continue;
                    }
                    let result = match event.result {
                        Ok(StorageResult::Loaded(_)) => {
                            SaveResult::Failed("nested save load during replay setup".into())
                        }
                        Ok(StorageResult::Saved | StorageResult::Deleted) => SaveResult::Done,
                        Ok(StorageResult::Slots(slots)) => SaveResult::Slots(slots),
                        Ok(StorageResult::Data(data)) => SaveResult::Data(data),
                        Err(e) => SaveResult::Failed(e),
                    };
                    self.finish_request(event.request, result)?;
                }
                if self.session.save_results_pending() {
                    self.session.maintain_save_results(256)?;
                    self.script.wake();
                } else if !self.storage_busy()
                    && self.gc_turn.is_none()
                    && let Some(request) = self.session.take_save_request()
                {
                    let id = request.id;
                    let result = match request.operation {
                        SaveOperation::Load { .. }
                        | SaveOperation::Save { .. }
                        | SaveOperation::Jump { .. } => {
                            Err("story save/load is unavailable during context setup".into())
                        }
                        operation => {
                            if let Some(service) = &mut self.storage {
                                queue_job(service, id, storage_job(operation))
                            } else {
                                Err("save storage is not installed by this host".into())
                            }
                        }
                    };
                    if let Err(error) = result {
                        self.finish_request(id, SaveResult::Failed(error))?;
                    }
                }
            }
            if !self.clock.suspended() {
                self.continue_jump(budget, now)?;
            }
            return Ok(true);
        }
        let mut events = Vec::new();
        if let Some(service) = &mut self.storage {
            service.drain(&mut events, 8);
        }
        if !self.script.active() {
            return Ok(false);
        }
        for event in events {
            let id = event.request;
            if id.session != self.session.reader().identity() {
                continue;
            }
            let result = match event.result {
                Ok(StorageResult::Loaded(record)) => {
                    match self.session.begin_jump(&mut self.media, *record) {
                        Ok(()) => {
                            self.jump_request = Some((id, now_ns));
                            self.continue_jump(budget, now)?;
                            return Ok(true);
                        }
                        Err(e) => SaveResult::Failed(e.to_string()),
                    }
                }
                Ok(StorageResult::Saved | StorageResult::Deleted) => SaveResult::Done,
                Ok(StorageResult::Slots(slots)) => SaveResult::Slots(slots),
                Ok(StorageResult::Data(data)) => SaveResult::Data(data),
                Err(e) => SaveResult::Failed(e),
            };
            self.finish_request(id, result)?;
        }
        if self.session.save_results_pending() {
            self.session.maintain_save_results(256)?;
            self.script.wake();
            if self.session.save_results_pending() {
                return Ok(true);
            }
        }
        if self.storage_busy() || self.gc_turn.is_some() {
            return Ok(false);
        }
        let Some(request) = self.session.take_save_request() else {
            return Ok(false);
        };
        let id = request.id;
        let result = match request.operation {
            SaveOperation::Jump { group } => {
                match self.session.history_jump(&mut self.media, group) {
                    Ok(()) => {
                        self.jump_request = Some((id, now_ns));
                        self.continue_jump(budget, now)?;
                        return Ok(true);
                    }
                    Err(e) => Err(e.to_string()),
                }
            }
            operation => {
                if let Some(service) = &mut self.storage {
                    match operation {
                        SaveOperation::Save {
                            slot,
                            title,
                            thumbnail,
                        } => self
                            .session
                            .story_save(&self.media)
                            .map_err(|e| e.to_string())
                            .and_then(|record| {
                                queue_job(
                                    service,
                                    id,
                                    StorageJob::Save {
                                        slot,
                                        title,
                                        thumbnail,
                                        record,
                                    },
                                )
                            }),
                        _ => queue_job(service, id, storage_job(operation)),
                    }
                } else {
                    Err("save storage is not installed by this host".into())
                }
            }
        };
        if let Err(message) = result {
            self.finish_request(id, SaveResult::Failed(message))?;
        }
        Ok(false)
    }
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
            unreachable!("operation uses the current chapter")
        }
    }
}
