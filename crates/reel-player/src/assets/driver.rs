//! Route worker results and schedule loads against physical storage limits.
use super::*;
use decode::{ImageDecoder, ImageEvent};
use reel_core::{identity::Priority, result::RejectCode};

const DELIVERY_BATCH: usize = 32;

pub(super) struct ActiveDecode {
    load: LoadId,
    source: AssetSource,
}

/// Retry only when a worker wakes us or a blocked allocation can now fit.
#[derive(Default)]
pub(super) struct Admission {
    input: Option<u64>,
    temporary: Option<u64>,
}

impl Admission {
    pub(super) fn capacity_returned(&self, storage: &AssetStorage) -> bool {
        self.input
            .is_some_and(|bytes| storage.input.available(Domain::Archive) >= bytes)
            || self
                .temporary
                .is_some_and(|bytes| storage.temporary.available(Domain::Decode) >= bytes)
    }

    fn wait_for(minimum: &mut Option<u64>, bytes: u64) {
        *minimum = Some(minimum.map_or(bytes, |old| old.min(bytes)));
    }
}

/// Each accepted job stays here until its terminal event, including cancellation.
pub(super) struct Adapters {
    pub(super) io: Box<dyn AssetIo>,
    decoder: ImageDecoder,
    pub(super) io_loads: HashMap<IoId, LoadId>,
    pub(super) image_jobs: HashMap<WorkId, ActiveDecode>,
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

    pub(super) fn pending(&self) -> bool {
        !self.io_loads.is_empty() || !self.image_jobs.is_empty()
    }

    pub(super) fn cancel(&mut self, phase: &Phase) {
        match *phase {
            Phase::Describing(id) | Phase::Reading(id) => self.io.cancel(id),
            Phase::Decoding(id, _) => self.decoder.cancel(id),
            _ => {}
        }
    }

    /// Drain worker events before admitting new requests.
    pub(super) fn collect(&mut self, loads: &mut Loads, storage: &mut AssetStorage) -> bool {
        let images_pending = self.decoder.collect(&mut self.image_events, DELIVERY_BATCH);
        self.io.poll(&mut self.io_events, DELIVERY_BATCH);
        let more = images_pending || self.io_events.len() == DELIVERY_BATCH;
        if !self.io_events.is_empty() || !self.image_events.is_empty() {
            loads.retry();
        }
        for event in self.io_events.drain(..) {
            if let Some(id) = self.io_loads.remove(&event.id)
                && event.scope == Scope::Process
            {
                loads.complete(id, |load| load.accept_io(event, &storage.origins));
            }
        }
        for event in self.image_events.drain(..) {
            if let Some(job) = self.image_jobs.remove(&event.id) {
                loads.complete(job.load, |load| load.accept_work(event, storage));
            }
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
            Phase::Describe(_) => self.describe(id, load),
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
            Ok(Phase::Image(image)) => self.submit_image(id, load, image, storage, admission),
            result => result,
        }
        .unwrap_or_else(Phase::failed);
        load.phase.resource_ready()
    }

    fn describe(&mut self, id: LoadId, load: &Load) -> Result<Phase, String> {
        let request = DescribeRequest {
            resource: load.source.clone(),
            priority: Priority::Visible,
            scope: Scope::Process,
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
        let output = match OwnedBytes::with_capacity(len as usize, &storage.input, Domain::Archive)
        {
            Ok(bytes) => bytes,
            Err(err) if err.code == RejectCode::Busy => {
                Admission::wait_for(&mut admission.input, u64::from(len));
                return Ok(Phase::WaitingForInput(len));
            }
            Err(err) => return Err(err.message),
        };
        let request = ReadRequest {
            deadline: None,
            resource: load.source.clone(),
            offset: 0,
            len,
            priority: Priority::Visible,
            scope: Scope::Process,
            output,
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

    fn submit_image(
        &mut self,
        id: LoadId,
        load: &Load,
        image: Box<Artwork>,
        storage: &mut AssetStorage,
        admission: &mut Admission,
    ) -> Result<Phase, String> {
        // A peer may have finished while this request waited for workspace.
        if let Some(lease) = storage.origins.shared(load) {
            return Ok(Phase::Done(Ok(lease)));
        }
        let plan = &image;
        if plan.temporary > storage.decode_bytes() {
            return Err(format!(
                "WebP decode requires {} temporary bytes, limit {}",
                plan.temporary,
                storage.decode_bytes()
            ));
        }
        if plan.temporary > storage.temporary.available(Domain::Decode) {
            Admission::wait_for(&mut admission.temporary, plan.temporary);
            return Ok(Phase::Image(image));
        }
        if self.image_jobs.len() >= self.decoder.parallelism
            || self
                .image_jobs
                .values()
                .any(|job| job.source == load.source)
        {
            return Ok(Phase::Image(image));
        }
        storage
            .origins
            .make_output_room(&storage.output, plan.output);
        let len = usize::try_from(plan.output).map_err(|_| "image size overflow")?;
        let output = match OwnedBytes::with_capacity(len, &storage.output, Domain::Image) {
            Ok(output) => output,
            Err(err)
                if err.code == RejectCode::Busy
                    && (!self.image_jobs.is_empty() || storage.upload_pending) =>
            {
                return Ok(Phase::Image(image));
            }
            Err(error) => {
                return Err(storage.resident_error("image", plan.output, &error.message));
            }
        };
        let size = image.layout.logical_size;
        match self.decoder.submit(image, output, &storage.temporary) {
            Ok(ticket) => {
                self.image_jobs.insert(
                    ticket,
                    ActiveDecode {
                        load: id,
                        source: load.source.clone(),
                    },
                );
                Ok(Phase::Decoding(ticket, size))
            }
            Err(error) if error.reason.code == RejectCode::Busy => Ok(Phase::Image(error.request)),
            Err(error) => Err(error.reason.message),
        }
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
                    return Ok(Phase::Bytes(read.bytes));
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
            (Phase::Decoding(id, _), Terminal::Completed(resource)) if *id == event.id => {
                let lease = ResourceLease::from_decoded(
                    self.version(),
                    resource.descriptor,
                    resource.pixels,
                )
                .map_err(|error| format!("decoded image: {error:?}"))?;
                if self.reloadable && self.image_use != ImageUse::Reload {
                    storage.origins.remember(self.kind, &lease);
                }
                Ok(Phase::Done(Ok(lease)))
            }
            (_, Terminal::Failed(error)) => Err(error),
            (_, Terminal::Cancelled) => Err("asset decode cancelled".into()),
            _ => Err("unexpected asset work result".into()),
        }
    }
}
