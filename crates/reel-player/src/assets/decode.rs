//! Bounded WebP work shared by all asset readers.
use super::Artwork;
use crate::artwork::DecodedImage;
use crate::worker::Worker;
use reel_core::{
    budget::{BudgetPool, Domain, OwnedBytes, QueueLimits, checked_bytes},
    identity::{Priority, WorkId},
    request_ids::RequestIds,
    result::{Rejected, Terminal},
    wake::WakeSignal,
};
use std::sync::atomic::{AtomicBool, Ordering};

/// Worker ceiling. The shared decode and output budgets admit each job.
pub(super) fn image_workers() -> usize {
    if cfg!(target_os = "vita") {
        // Two independent images can overlap while leaving a core for playback.
        2
    } else if cfg!(any(
        target_os = "windows",
        target_os = "linux",
        target_os = "macos",
        target_os = "android"
    )) {
        std::thread::available_parallelism().map_or(1, |n| n.get() / 2)
    } else {
        1
    }
}

struct ImageJob {
    id: WorkId,
    payload: Option<(Box<Artwork>, OwnedBytes)>,
    pool: BudgetPool,
    temporary: u64,
}
impl Drop for ImageJob {
    fn drop(&mut self) {
        self.pool.release(Domain::Decode, self.temporary)
    }
}

pub(super) struct ImageEvent {
    pub(super) id: WorkId,
    pub(super) result: Terminal<DecodedImage, String>,
}

pub(super) struct ImageDecoder {
    worker: Worker<ImageJob, ImageEvent>,
    ids: RequestIds<WorkId>,
    pub(super) parallelism: usize,
}

impl ImageDecoder {
    pub(super) fn new(limits: QueueLimits, wake: WakeSignal, workers: usize) -> Self {
        let parallelism = workers.min(limits.max_requests as usize).max(1);
        let worker = Worker::new(limits, wake, ImageJob::run, |event| {
            event.result = Terminal::Cancelled
        })
        .with_parallelism(parallelism);
        Self {
            worker,
            ids: RequestIds::default(),
            parallelism,
        }
    }

    /// A rejected submission returns the only input. Drop all fresh
    /// reservations before the driver retries admission.
    pub(super) fn submit(
        &mut self,
        input: Box<Artwork>,
        output: OwnedBytes,
        pool: &BudgetPool,
    ) -> Result<WorkId, Rejected<Box<Artwork>>> {
        let temporary = input.temporary;
        let bytes = match checked_bytes(&[input.input, input.output, temporary]) {
            Ok(bytes) => bytes,
            Err(reason) => {
                return Err(Rejected {
                    request: input,
                    reason,
                });
            }
        };
        self.ids.accept(input, |id, input| {
            if let Err(reason) = pool.try_reserve(Domain::Decode, temporary) {
                return Err(Rejected {
                    request: input,
                    reason,
                });
            }
            let job = ImageJob {
                id,
                payload: Some((input, output)),
                pool: pool.clone(),
                temporary,
            };
            self.worker
                .accept(id.0, job, bytes, Priority::Visible)
                .map_err(|mut error| Rejected {
                    request: error.request.payload.take().unwrap().0,
                    reason: error.reason,
                })
        })
    }

    pub(super) fn cancel(&mut self, id: WorkId) {
        self.worker.cancel(id.0);
    }

    pub(super) fn collect(&mut self, events: &mut Vec<ImageEvent>, limit: usize) -> bool {
        // A cooperative host advances one job per turn. Native lanes run independently.
        let (_, more) = self.worker.advance(1);
        self.worker.drain_ready(events, limit);
        more || events.len() == limit
    }
}

impl ImageJob {
    fn run(mut self, cancelled: &AtomicBool) -> ImageEvent {
        let _timing = reel_core::profile::Scope::new(reel_core::profile::Phase::Decode);
        let (image, output) = self.payload.take().unwrap();
        let result = if cancelled.load(Ordering::Acquire) {
            Terminal::Cancelled
        } else {
            match image.decode(output) {
                Ok(data) => Terminal::Completed(data),
                Err(error) => Terminal::Failed(error),
            }
        };
        ImageEvent {
            id: self.id,
            result,
        }
    }
}
