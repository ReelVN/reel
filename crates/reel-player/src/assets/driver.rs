//! Route adapter tickets and admit load phases against the shared storage pools.
use super::*;
use decode::{ImageDecoder, ImageEvent, ImageResult, ImageTask, PixelSource};
use reel_core::{identity::Priority, result::RejectCode};
use reel_ui::resources::PixelReservation;

const DELIVERY_BATCH: usize = 32;

pub(super) struct ImageTicket {
    pub(super) waiter: Option<LoadId>,
    source: AssetSource,
    pub(super) png_helper: bool,
}

struct DecodeReservation {
    temporary: u64,
    png_helper: bool,
}

/// A worker completion wakes the host, but a caller can also drop a budget
/// ticket directly. Remember the minimums of the last submission pass so
/// those returns can unblock the queue without retrying each frame.
#[derive(Default)]
pub(super) struct Admission {
    input: Option<u64>,
    temporary: Option<u64>,
    exclusive_waiting: bool,
}

impl Admission {
    pub(super) fn capacity_returned(&self, storage: &AssetStorage) -> bool {
        self.input
            .is_some_and(|bytes| storage.input.available_bytes() >= bytes)
            || self
                .temporary
                .is_some_and(|bytes| storage.temporary.available_bytes() >= bytes)
    }

    fn wait_for(minimum: &mut Option<u64>, bytes: u64) {
        *minimum = Some(minimum.map_or(bytes, |old| old.min(bytes)));
    }
}

/// Cancelled image jobs retain their slot and source until the executor
/// publishes a terminal. Only the waiter detaches at cancellation time.
pub(super) struct Adapters {
    pub(super) io: Box<dyn AssetIo>,
    decoder: ImageDecoder,
    pub(super) io_loads: HashMap<IoId, LoadId>,
    pub(super) image_jobs: HashMap<WorkId, ImageTicket>,
    io_events: Vec<IoEvent>,
    image_events: Vec<ImageEvent>,
}

impl Adapters {
    pub(super) fn new(io: Box<dyn AssetIo>, decoder: ImageDecoder) -> Self {
        Self {
            io,
            decoder,
            io_loads: HashMap::new(),
            image_jobs: HashMap::new(),
            io_events: Vec::with_capacity(DELIVERY_BATCH),
            image_events: Vec::with_capacity(DELIVERY_BATCH),
        }
    }

    pub(super) fn cancel(&mut self, phase: &Phase) {
        match *phase {
            Phase::Describing(id) | Phase::Reading(id) => {
                self.io_loads.remove(&id);
                self.io.cancel(id);
            }
            Phase::Probing(id) | Phase::Decoding(id, _) => {
                self.image_jobs
                    .get_mut(&id)
                    .expect("active image ticket")
                    .waiter = None;
                self.decoder.cancel(id);
            }
            _ => {}
        }
    }

    /// Advance cooperative work once. Drain revoked events too so their tickets
    /// become available before the next admission pass.
    pub(super) fn collect(&mut self, loads: &mut Loads, storage: &mut AssetStorage) -> bool {
        let images_pending = self.decoder.collect(&mut self.image_events, DELIVERY_BATCH);
        self.io.poll(&mut self.io_events, DELIVERY_BATCH);
        let more = images_pending || self.io_events.len() == DELIVERY_BATCH;
        if !self.io_events.is_empty() || !self.image_events.is_empty() {
            // Even a cancelled event can release a blocked producer's ticket.
            loads.retry();
        }
        for event in self.io_events.drain(..) {
            if event.scope != Scope::Process {
                continue;
            }
            let Some(id) = self.io_loads.remove(&event.id) else {
                continue;
            };
            loads.complete(id, |load| load.accept_io(event, &storage.origins));
        }
        for event in self.image_events.drain(..) {
            let Some(id) = self.image_jobs.remove(&event.id).and_then(|job| job.waiter) else {
                continue;
            };
            loads.complete(id, |load| load.accept_work(event, storage));
        }
        more
    }

    /// Admit at most one request for this load. An indexed description is a
    /// lookup and can lead directly to a read without an extra host turn.
    pub(super) fn submit(
        &mut self,
        id: LoadId,
        load: &mut Load,
        storage: &mut AssetStorage,
        admission: &mut Admission,
    ) -> bool {
        if matches!(load.phase, Phase::Lookup) {
            load.phase = Phase::Describe(self.io.indexed_info(&load.source));
        }
        if let Phase::Describe(info) = &mut load.phase
            && let Some(info) = info.take()
        {
            load.phase = load
                .accept_description(info, &storage.origins)
                .unwrap_or_else(Phase::failed);
            if matches!(load.phase, Phase::Done(_)) {
                return true;
            }
        }
        let next = match load.phase {
            Phase::Describe(_) => self.describe(id, load, storage),
            Phase::Read(len) | Phase::WaitingForInput(len) => {
                self.read(id, load, len, storage, admission)
            }
            Phase::Input(_) | Phase::Image(..) => match std::mem::take(&mut load.phase) {
                Phase::Input(input) => storage.prepare(load, input),
                phase => Ok(phase),
            },
            _ => return false,
        };
        load.phase = match next {
            Ok(Phase::Image(input, step)) => {
                self.submit_image(id, load, input, step, storage, admission)
            }
            result => result,
        }
        .unwrap_or_else(Phase::failed);
        load.phase.resource_ready()
    }

    fn describe(
        &mut self,
        id: LoadId,
        load: &Load,
        storage: &AssetStorage,
    ) -> Result<Phase, String> {
        let request = DescribeRequest {
            resource: load.source.clone(),
            priority: Priority::Visible,
            scope: Scope::Process,
            completion: storage.reserve_completion()?,
        };
        match self.io.describe(request) {
            Ok(ticket) => {
                self.io_loads.insert(ticket, id);
                Ok(Phase::Describing(ticket))
            }
            Err(error) if error.reason.code == RejectCode::Busy => Ok(Phase::Describe(None)),
            Err(error) => Err(error.reason.message),
        }
    }

    fn read(
        &mut self,
        id: LoadId,
        load: &Load,
        len: u32,
        storage: &AssetStorage,
        admission: &mut Admission,
    ) -> Result<Phase, String> {
        let options = &storage.options;
        if u64::from(len) > options.ordinary_input_bytes() {
            return Err(format!(
                "asset {:?} requires {len} input bytes; ordinary input capacity is {} ({} reserved for streaming)",
                load.source.key.0,
                options.ordinary_input_bytes(),
                options.stream_input_bytes()
            ));
        }
        let Ok(output) = storage.input.reserve(u64::from(len)) else {
            Admission::wait_for(&mut admission.input, u64::from(len));
            return Ok(Phase::WaitingForInput(len));
        };
        let request = ReadRequest {
            deadline: None,
            resource: load.source.clone(),
            offset: 0,
            len,
            priority: Priority::Visible,
            scope: Scope::Process,
            output,
            completion: storage.reserve_completion()?,
        };
        match self.io.read(request) {
            Ok(ticket) => {
                self.io_loads.insert(ticket, id);
                Ok(Phase::Reading(ticket))
            }
            Err(error) if error.reason.code == RejectCode::Busy => Ok(Phase::Read(len)),
            Err(error) => Err(error.reason.message),
        }
    }

    /// A helper shares the normal CPU ceiling. Keep a lane and enough scratch
    /// for a second ordinary image so the helper cannot monopolize a small pool.
    fn plan_decode(
        &self,
        load: &Load,
        workspace: Workspace,
        storage: &AssetStorage,
        admission: &mut Admission,
    ) -> Result<Option<DecodeReservation>, String> {
        let limit = storage.decode_bytes();
        let (temporary, with_png_helper) = match workspace {
            Workspace::Bounded {
                temporary,
                with_png_helper,
            } => (temporary, with_png_helper),
            Workspace::Exclusive(minimum) if minimum > limit => {
                return Err("image decode limit exceeded".into());
            }
            Workspace::Exclusive(_) => (limit, None),
            Workspace::Prepared(_) => (0, None),
        };
        if temporary > limit {
            return Err("image decode limit exceeded".into());
        }
        // Loads arrive in request order. Once a visible exclusive job needs
        // the pool to drain, later jobs cannot keep refilling it this turn.
        // Reads, direct texture transfers and zero-scratch jobs still proceed.
        if admission.exclusive_waiting && temporary != 0 {
            return Ok(None);
        }
        let available = storage.temporary.available_bytes().min(limit);
        if temporary > available {
            Admission::wait_for(&mut admission.temporary, temporary);
            if matches!(workspace, Workspace::Exclusive(_)) {
                admission.exclusive_waiting = true;
            }
            return Ok(None);
        }
        if self.image_jobs.len() >= self.decoder.parallelism {
            return Ok(None);
        }
        let mut helper_busy = false;
        for job in self.image_jobs.values() {
            if job.source == load.source {
                return Ok(None);
            }
            helper_busy |= job.png_helper;
        }
        let free = self.decoder.parallelism - self.image_jobs.len();
        if helper_busy && free == 1 {
            return Ok(None);
        }
        if let Some(bytes) = with_png_helper
            && !helper_busy
            && free >= 3
            && bytes <= available - temporary
        {
            return Ok(Some(DecodeReservation {
                temporary: bytes,
                png_helper: true,
            }));
        }
        Ok(Some(DecodeReservation {
            temporary,
            png_helper: false,
        }))
    }

    fn submit_image(
        &mut self,
        id: LoadId,
        load: &Load,
        mut input: OwnedBytes,
        mut step: ImageStep,
        storage: &mut AssetStorage,
        admission: &mut Admission,
    ) -> Result<Phase, String> {
        // A peer may have finished while this request waited for workspace.
        if let Some(lease) = storage.origins.shared(load) {
            return Ok(Phase::Done(Ok(lease)));
        }
        let workspace = match step {
            ImageStep::Probe => Workspace::Exclusive(0),
            ImageStep::Decode(plan) => plan.workspace,
            ImageStep::Transferred(header) => Workspace::Prepared(header),
        };
        let Some(reservation) = self.plan_decode(load, workspace, storage, admission)? else {
            return Ok(Phase::Image(input, step));
        };

        // A waiting job still owns input bytes. Transfer only when there is
        // a lane for the scan, keeping the original header capacity charged.
        if let ImageStep::Decode(DecodePlan {
            workspace: Workspace::Prepared(header),
            ..
        }) = step
        {
            storage
                .origins
                .make_output_room(&storage.output, input.ticket().bytes());
            if input.transfer_to(&storage.output).is_ok() {
                let end = input.as_slice().len();
                input = input
                    .into_slice(header.header_len()..end)
                    .map_err(|e| e.reason.message)?;
                step = ImageStep::Transferred(header);
            }
        }
        let task = match step {
            ImageStep::Probe => ImageTask::Probe,
            ImageStep::Transferred(header) => {
                storage.pixels(load, PixelSource::Transferred(header))?
            }
            ImageStep::Decode(plan) => {
                storage
                    .origins
                    .make_output_room(&storage.output, plan.output);
                let output = match storage.output.reserve(plan.output) {
                    Ok(ticket) => ticket,
                    Err(_) if !self.image_jobs.is_empty() => {
                        return Ok(Phase::Image(input, step));
                    }
                    Err(error) => {
                        return Err(storage.resident_error("image", plan.output, &error.message));
                    }
                };
                let source = match plan.workspace {
                    Workspace::Prepared(header) => PixelSource::Copy(header, output),
                    _ => PixelSource::Decode {
                        size: plan.size,
                        output,
                        png_helper: reservation.png_helper,
                    },
                };
                storage.pixels(load, source)?
            }
        };
        let temporary = storage
            .temporary
            .reserve(reservation.temporary)
            .map_err(|e| format!("image decode limit: {}", e.message))?;
        let completion = storage.reserve_completion()?;
        match self.decoder.submit(input, task, temporary, completion) {
            Ok(ticket) => {
                self.image_jobs.insert(
                    ticket,
                    ImageTicket {
                        waiter: Some(id),
                        source: load.source.clone(),
                        png_helper: reservation.png_helper,
                    },
                );
                Ok(match step.size() {
                    None => Phase::Probing(ticket),
                    Some(size) => Phase::Decoding(ticket, size),
                })
            }
            Err(error) if error.reason.code == RejectCode::Busy => {
                Ok(Phase::Image(error.request, step))
            }
            Err(error) => Err(error.reason.message),
        }
    }
}

impl AssetStorage {
    fn pixels(&mut self, load: &Load, source: PixelSource) -> Result<ImageTask, String> {
        self.origins
            .make_metadata_room(OwnedResource::PIXEL_METADATA_BYTES);
        let allocation =
            PixelReservation::new(&self.metadata).map_err(|e| format!("asset payload: {e:?}"))?;
        Ok(ImageTask::Pixels {
            source,
            allocation,
            reload: load.image_use == ImageUse::Reload,
        })
    }

    fn reserve_completion(&self) -> Result<reel_core::budget::BudgetTicket, String> {
        self.completion
            .reserve(COMPLETION_BYTES)
            .map_err(|error| error.message)
    }
}

impl Load {
    fn accept_description(
        &mut self,
        info: AssetInfo,
        origins: &origins::Origins,
    ) -> Result<Phase, String> {
        if self
            .source
            .version
            .is_some_and(|version| info.version != Some(version))
        {
            return Err("asset adapter described a different version".into());
        }
        let length = info
            .length
            .and_then(|length| u32::try_from(length).ok())
            .ok_or("asset must have a bounded length for preparation")?;
        self.source.version = info.version;
        Ok(match origins.shared(self) {
            Some(lease) => Phase::Done(Ok(lease)),
            None => Phase::Read(length),
        })
    }

    fn accept_io(&mut self, event: IoEvent, origins: &origins::Origins) -> Result<Phase, String> {
        match (&self.phase, event.result) {
            (Phase::Describing(id), Terminal::Completed(IoPayload::Described(info)))
                if *id == event.id =>
            {
                self.accept_description(info, origins)
            }
            (Phase::Reading(id), Terminal::Completed(IoPayload::Read(read))) if *id == event.id => {
                let described_version = self.source.version;
                if described_version.is_some_and(|version| version != read.version) {
                    return Err("asset adapter returned a different version".into());
                }
                if !read.eof {
                    return Err("asset adapter returned an incomplete full read".into());
                }
                self.source.version = Some(read.version);
                if self.kind == AssetKind::Bytes {
                    return Ok(Phase::Bytes(Arc::new(read.bytes)));
                }
                if described_version.is_none()
                    && let Some(lease) = origins.shared(self)
                {
                    return Ok(Phase::Done(Ok(lease)));
                }
                Ok(Phase::Input(read.bytes))
            }
            (_, Terminal::Failed(error)) => Err(error.message),
            (_, Terminal::Cancelled) => Err("asset read cancelled".into()),
            _ => Err("unexpected asset IO result".into()),
        }
    }

    fn accept_work(&self, event: ImageEvent, storage: &mut AssetStorage) -> Result<Phase, String> {
        match (&self.phase, event.result) {
            (Phase::Probing(id), Terminal::Completed(ImageResult::Probed(input, plan)))
                if *id == event.id =>
            {
                Ok(Phase::Image(input, ImageStep::Decode(plan)))
            }
            (Phase::Decoding(id, _), Terminal::Completed(ImageResult::Prepared(resource)))
                if *id == event.id =>
            {
                let lease = storage.origins.publish(self, resource)?;
                Ok(Phase::Done(Ok(lease)))
            }
            (Phase::Decoding(id, _), Terminal::Completed(ImageResult::Reloaded(resource)))
                if *id == event.id =>
            {
                Ok(Phase::Reloaded(resource))
            }
            (_, Terminal::Failed(error)) => Err(error),
            (_, Terminal::Cancelled) => Err("asset decode cancelled".into()),
            _ => Err("unexpected asset work result".into()),
        }
    }
}
