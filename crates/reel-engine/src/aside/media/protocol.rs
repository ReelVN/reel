//! Existing portable transport descriptions carried by the shared typed graph.
#[cfg(test)]
mod tests;
use super::*;
use crate::aside::{
    NativeBudget,
    data::{LogicalReference, TypedDataError},
    stage::StageBinding,
};
use crate::audio::AudioQueueItem;
use crate::video::VideoPlaybackState;
use aside_vm::{RootHandle, HeapReservation, RootOwner};
use std::{borrow::Cow, cell::Cell, collections::BTreeMap};

#[derive(Clone, Copy, PartialEq, Eq)]
pub(in crate::aside) enum MediaKind {
    Cue,
    StartCue,
    Playback,
    Terminal,
    AudioTerminal,
}

crate::aside::data::resource_names! {
    MediaKind {
        Cue => "reel.media.cue",
        StartCue => "reel.media.start-cue",
        Playback => "reel.media.playback",
        Terminal => "reel.media.terminal",
        AudioTerminal => "reel.media.audio-terminal",
    }
}

impl MediaKind {
    fn is_cue(self) -> bool {
        matches!(self, Self::Cue | Self::StartCue)
    }

    fn fields(self) -> u32 {
        match self {
            Self::Playback => 8,
            Self::Cue | Self::StartCue | Self::Terminal | Self::AudioTerminal => 7,
        }
    }

    fn header(self, payload: Vec<u8>) -> LogicalReference {
        LogicalReference {
            kind: self.saved_name().into(),
            version: 1,
            fields: self.fields(),
            payload,
        }
    }
}

/// Only a video poster needs a request in the checkpoint. It remains a Playback.
#[derive(serde::Serialize, serde::Deserialize)]
struct TerminalState {
    result: MediaResult,
    position: Duration,
}

enum CapturedTransport {
    Playback(MediaPlayback),
    Completed(TerminalState),
}
impl CapturedTransport {
    fn active(&self) -> bool {
        match self {
            Self::Playback(MediaPlayback::Audio(_)) => true,
            Self::Playback(MediaPlayback::Video(video)) => video.result.is_none(),
            Self::Completed(_) => false,
        }
    }
}

struct Sample {
    transport: CapturedTransport,
    // The graph takes ownership of the encoded bytes on its first visit.
    payload: Cell<Option<Vec<u8>>>,
    started: Value,
    work: u32,
}
/// One fixed transport sample. Encoding is admitted before graph traversal.
pub(in crate::aside) struct MediaCapture {
    samples: BTreeMap<u64, Sample>,
    next: Option<(u64, u32)>,
    charge: HeapReservation,
}
fn playback_bytes(playback: &MediaPlayback) -> usize {
    match playback {
        MediaPlayback::Audio(audio) => {
            size_of::<MediaPlayback>()
                + audio.request.source.capacity()
                + audio.queue.capacity() * size_of::<crate::audio::AudioQueueItem>()
                + audio
                    .queue
                    .iter()
                    .map(|item| item.source.capacity())
                    .sum::<usize>()
        }
        MediaPlayback::Video(video) => {
            size_of::<MediaPlayback>()
                + video.request.source.capacity()
                + match &video.result {
                    Some(MediaResult::Failed(message)) => message.capacity(),
                    _ => 0,
                }
        }
    }
}
fn transport_position(playback: &MediaPlayback) -> Duration {
    match playback {
        MediaPlayback::Audio(audio) => audio.request.start_position,
        MediaPlayback::Video(video) => video.position,
    }
}
impl Media {
    /// Sample once while business values are frozen; backend output continues normally.
    pub(in crate::aside) fn capture_logical(
        &self,
        heap: &Heap,
    ) -> Result<MediaCapture, AdapterError> {
        let mut samples = BTreeMap::new();
        let mut charge = heap
            .budget_usage()
            .reserve(size_of::<MediaCapture>() as u64)?;
        for live in &self.live {
            let value = heap.root_value(live.root)?;
            let handle = heap.handle(value)?.key;
            let started = heap.host_payload(value, Slot::Started as u32)?;
            let transport = match &live.transport {
                Transport::Ended {
                    result,
                    poster: Some(poster),
                } => CapturedTransport::Playback(MediaPlayback::Video(VideoPlaybackState {
                    request: (*poster.request).clone(),
                    position: live.latest_position,
                    paused: true,
                    result: Some(result.clone()),
                })),
                Transport::Ended {
                    result,
                    poster: None,
                } => CapturedTransport::Completed(TerminalState {
                    result: result.clone(),
                    position: live.latest_position,
                }),
                active => {
                    let playback = self
                        .backend
                        .active()
                        .ok_or(AdapterError::Input("live media backend missing"))?
                        .snapshot(live.id)
                        .map_err(AdapterError::Asset)?;
                    match (active, playback) {
                        (
                            _,
                            MediaPlayback::Audio(crate::audio::AudioPlayback {
                                request,
                                result: Some(result),
                                ..
                            }),
                        ) => CapturedTransport::Completed(TerminalState {
                            result,
                            position: request.start_position,
                        }),
                        // Stop may have completed since the last maintenance turn.
                        // Without a submitted picture there is no poster to reopen.
                        (
                            Transport::Video {
                                has_frame: false, ..
                            },
                            MediaPlayback::Video(VideoPlaybackState {
                                position,
                                result: Some(result),
                                ..
                            }),
                        ) => CapturedTransport::Completed(TerminalState { result, position }),
                        (_, playback) => CapturedTransport::Playback(playback),
                    }
                }
            };
            let bytes = match &transport {
                CapturedTransport::Playback(playback) => playback_bytes(playback),
                CapturedTransport::Completed(completion) => {
                    size_of::<TerminalState>()
                        + match &completion.result {
                            MediaResult::Failed(message) => message.capacity(),
                            _ => 0,
                        }
                }
            };
            charge.resize(charge.bytes() + (bytes + size_of::<Sample>() + 128) as u64)?;
            // Snapshot cloning, byte encoding and sequence bookkeeping share this admission.
            let work = u32::try_from(bytes.saturating_mul(2).saturating_add(1))
                .map_err(|_| AdapterError::Allocation)?;
            samples.insert(
                handle,
                Sample {
                    transport,
                    payload: Cell::new(None),
                    started: if started.as_bool() == Some(false)
                        && matches!(live.transport, Transport::Audio { .. })
                        && self
                            .backend
                            .active()
                            .is_some_and(|b| b.started(live.id) == Ok(true))
                    {
                        Value::bool(true)
                    } else {
                        started
                    },
                    work,
                },
            );
        }
        Ok(MediaCapture {
            next: samples
                .first_key_value()
                .map(|(&key, sample)| (key, sample.work)),
            samples,
            charge,
        })
    }
}
impl MediaCapture {
    pub(in crate::aside) fn retained_bytes(&self) -> u64 {
        self.charge.bytes()
    }
    pub(in crate::aside) fn required_work(&self) -> Option<u32> {
        self.next.map(|(_, work)| work)
    }
    /// Only a slice that started with no pending media may also traverse the graph.
    pub(in crate::aside) fn prepare(&mut self, budget: NativeBudget) -> Result<bool, AdapterError> {
        use std::ops::Bound::{Excluded, Unbounded};
        let Some((key, work)) = self.next else {
            return Ok(true);
        };
        if budget.with_minimum(work) < work {
            return Ok(false);
        }
        let sample = &self.samples[&key];
        let bytes = match &sample.transport {
            CapturedTransport::Playback(playback) => postcard::to_stdvec(playback),
            CapturedTransport::Completed(completion) => postcard::to_stdvec(completion),
        }
        .map_err(|_| AdapterError::Input("portable media description encoding failed"))?;
        self.charge
            .resize(self.charge.bytes() + bytes.capacity() as u64)?;
        sample.payload.set(Some(bytes));
        self.next = self
            .samples
            .range((Excluded(key), Unbounded))
            .next()
            .map(|(&key, sample)| (key, sample.work));
        Ok(false)
    }
    pub(in crate::aside) fn resource_header(
        &self,
        heap: &Heap,
        value: Value,
    ) -> Result<Option<LogicalReference>, TypedDataError> {
        if is_cue(heap, value) {
            let kind = if startup::is_start_cue(heap, value) {
                MediaKind::StartCue
            } else {
                MediaKind::Cue
            };
            return Ok(Some(kind.header(Vec::new())));
        }
        if !is_media(heap, value) {
            return Ok(None);
        }
        // Terminal delivery clears the target but retains the audio-only startup marker.
        let terminal = if heap.host_payload(value, Slot::Started as u32)?.tag() == ValueTag::Bool {
            MediaKind::AudioTerminal
        } else {
            MediaKind::Terminal
        };
        let Some(sample) = self.samples.get(&heap.handle(value)?.key) else {
            if heap.host_payload(value, Slot::Result as u32)?.tag() == ValueTag::Null {
                return Err(TypedDataError::Contract(
                    "live media transport is missing from its capture",
                ));
            }
            return Ok(Some(terminal.header(Vec::new())));
        };
        let kind = match sample.transport {
            CapturedTransport::Playback(_) => MediaKind::Playback,
            CapturedTransport::Completed(_) => terminal,
        };
        let payload = sample.payload.take().ok_or(TypedDataError::Contract(
            "prepare media descriptions before graph capture",
        ))?;
        Ok(Some(kind.header(payload)))
    }

    pub(in crate::aside) fn resource_field(
        &self,
        heap: &Heap,
        stage: &StageBinding,
        kind: MediaKind,
        value: Value,
        index: u32,
        default_owner: Value,
    ) -> Result<(Cow<'static, str>, Value), TypedDataError> {
        Ok(match index {
            0 => (
                "result".into(),
                heap.host_payload(value, Slot::Result as u32)?,
            ),
            1 => (
                "error".into(),
                heap.host_payload(value, Slot::Error as u32)?,
            ),
            2 => (
                "position".into(),
                if kind.is_cue() {
                    heap.host_payload(value, Slot::Position as u32)?
                } else if let Some(sample) = self.samples.get(&heap.handle(value)?.key) {
                    let position = match &sample.transport {
                        CapturedTransport::Playback(playback) => transport_position(playback),
                        CapturedTransport::Completed(completion) => completion.position,
                    };
                    Value::float(position.as_secs_f64())
                } else {
                    position(heap, value)?
                },
            ),
            3 if matches!(kind, MediaKind::Terminal | MediaKind::AudioTerminal) => {
                ("target".into(), Value::NULL)
            }
            3 => (
                "target".into(),
                heap.host_payload(value, Slot::Target as u32)?,
            ),
            4 | 5 => {
                let active = kind.is_cue()
                    || self
                        .samples
                        .get(&heap.handle(value)?.key)
                        .is_some_and(|sample| sample.transport.active());
                let (owner, root_scope) = if active {
                    stage::resources::logical_owner(
                        heap,
                        stage,
                        heap.host_payload(value, Slot::Owner as u32)?,
                        default_owner,
                    )?
                } else {
                    (Value::NULL, false)
                };
                if index == 4 {
                    ("owner".into(), owner)
                } else {
                    ("root_scope".into(), Value::bool(root_scope))
                }
            }
            6 if kind.is_cue() => ("source".into(), heap.host_payload(value, Slot::Id as u32)?),
            6 if kind == MediaKind::Playback => {
                ("duck".into(), heap.host_payload(value, Slot::Duck as u32)?)
            }
            i if i == kind.fields() - 1 => (
                "started".into(),
                match self.samples.get(&heap.handle(value)?.key) {
                    Some(sample) => sample.started,
                    None => heap.host_payload(value, Slot::Started as u32)?,
                },
            ),
            _ => return Err(TypedDataError::Contract("unknown media resource field")),
        })
    }
}

enum RestoredMedia {
    Cue,
    Terminal(Option<TerminalState>),
    // Requests and segments belong to the candidate until each handoff.
    // Afterwards the playback's Id slot identifies the backend-owned transport.
    Audio {
        request: Option<AudioRequest>,
        queue: std::vec::IntoIter<AudioQueueItem>,
        resume: bool,
    },
    Video {
        request: Option<VideoPlaybackState>,
        resume: bool,
    },
}

struct Pending {
    handle: RootHandle,
    media: RestoredMedia,
    root_scope: bool,
}
#[derive(Default)]
pub(super) struct Restoring {
    entries: BTreeMap<u64, Pending>,
    prepare_after: Option<u64>,
    restore_ducks: bool,
    adopt_after: Option<u64>,
    charge: Option<HeapReservation>,
}

impl Restoring {
    fn next_after(&mut self, after: Option<u64>) -> Option<(&u64, &mut Pending)> {
        use std::ops::Bound::{Excluded, Unbounded};
        self.entries
            .range_mut((after.map_or(Unbounded, Excluded), Unbounded))
            .next()
    }
}

fn decode_description<'a, T: serde::Deserialize<'a>>(bytes: &'a [u8]) -> Result<T, TypedDataError> {
    match postcard::take_from_bytes(bytes) {
        Ok((value, [])) => Ok(value),
        _ => Err(TypedDataError::Contract("invalid media description")),
    }
}

impl Media {
    pub(in crate::aside) fn resource_allocate(
        &mut self,
        heap: &mut Heap,
        kind: MediaKind,
        header: &LogicalReference,
    ) -> Result<Value, TypedDataError> {
        if header.fields != kind.fields() {
            return Err(TypedDataError::Contract(
                "media fields differ from their protocol",
            ));
        }
        let (media, audio) = match kind {
            MediaKind::Playback => {
                let snapshot = decode_description(&header.payload)?;
                // State fields may reference a playback before its edges are filled.
                let audio = matches!(snapshot, MediaPlayback::Audio(_));
                let media = match snapshot {
                    MediaPlayback::Audio(mut audio) => {
                        if audio.result.is_some() {
                            return Err(TypedDataError::Contract(
                                "audio playback requires a live transport",
                            ));
                        }
                        audio.request.fade_in = Duration::ZERO;
                        RestoredMedia::Audio {
                            request: Some(audio.request),
                            queue: audio.queue.into_iter(),
                            resume: !audio.paused,
                        }
                    }
                    MediaPlayback::Video(mut video) => {
                        let resume = !video.paused && video.result.is_none();
                        video.paused = true;
                        RestoredMedia::Video {
                            request: Some(video),
                            resume,
                        }
                    }
                };
                (media, audio)
            }
            MediaKind::Terminal | MediaKind::AudioTerminal => {
                let completion = if header.payload.is_empty() {
                    None
                } else {
                    Some(decode_description(&header.payload)?)
                };
                (
                    RestoredMedia::Terminal(completion),
                    kind == MediaKind::AudioTerminal,
                )
            }
            MediaKind::Cue | MediaKind::StartCue if header.payload.is_empty() => {
                (RestoredMedia::Cue, false)
            }
            _ => return Err(TypedDataError::Contract("unknown media protocol")),
        };
        let cue = kind.is_cue();
        let fields = heap.alloc_dict()?;
        let position = if cue {
            Value::float(0.)
        } else {
            self.keys
                .record(heap, &[("position", Value::float(0.))], &[])?
        };
        let payload = [
            Value::int(if kind == MediaKind::StartCue {
                START_CUE_TAG
            } else if cue {
                CUE_TAG
            } else {
                TAG
            }),
            Value::NULL,
            Value::NULL,
            Value::int(0),
            position,
            Value::NULL,
            Value::NULL,
            Value::NULL,
            if audio {
                Value::bool(false)
            } else {
                Value::NULL
            },
        ];
        let value =
            heap.alloc_host(fields, &payload[..if cue { 7 } else { 9 }], Some(&READONLY))?;
        let host_type = heap.host_type(if cue {
            "reel::types::MediaCue"
        } else if audio {
            "reel::types::AudioPlayback"
        } else {
            "reel::types::Playback"
        })?;
        heap.set_host_type(value, host_type)?;
        if self.logical.charge.is_none() {
            self.logical.charge = Some(heap.budget_usage().reserve(0)?);
        }
        let charge = self.logical.charge.as_mut().unwrap();
        charge.resize(
            charge.bytes() + (size_of::<Pending>() + header.payload.len() * 2 + 256) as u64,
        )?;
        let handle = heap.handle(value)?;
        self.logical.entries.insert(
            handle.key,
            Pending {
                handle,
                media,
                root_scope: false,
            },
        );
        Ok(value)
    }
    pub(in crate::aside) fn resource_connect(
        &mut self,
        heap: &mut Heap,
        stage: &StageBinding,
        kind: MediaKind,
        value: Value,
        name: &str,
        field: Value,
    ) -> Result<(), TypedDataError> {
        let pending = self
            .logical
            .entries
            .get_mut(&heap.handle(value)?.key)
            .ok_or(TypedDataError::Contract("media shell is missing"))?;
        let cue = kind.is_cue();
        match name {
            "position" => {
                if cue {
                    duration(heap, field)?;
                    heap.set_host_payload(value, Slot::Position as u32, field)?;
                } else {
                    publish_position(heap, value, duration(heap, field)?)?;
                }
            }
            "root_scope" => {
                pending.root_scope = field
                    .as_bool()
                    .ok_or(TypedDataError::Contract("invalid media owner marker"))?
            }
            name => {
                let slot = match name {
                    "result" => Slot::Result,
                    "error" => {
                        field.as_int().ok_or(HeapError::TypeMismatch)?;
                        Slot::Error
                    }
                    "target" => {
                        if field.tag() != ValueTag::Null {
                            stage.video_id(heap, field)?;
                        }
                        Slot::Target
                    }
                    "owner" => {
                        if field.tag() != ValueTag::Null {
                            stage.id(heap, field)?;
                        }
                        Slot::Owner
                    }
                    "source" if cue => Slot::Id,
                    "duck" if kind == MediaKind::Playback => {
                        if field.tag() != ValueTag::Null
                            && !matches!(pending.media, RestoredMedia::Audio { .. })
                        {
                            return Err(TypedDataError::Contract("only audio can duck playback"));
                        }
                        Slot::Duck
                    }
                    "started" if !cue => {
                        if field.tag() != ValueTag::Null {
                            field.as_bool().ok_or(HeapError::TypeMismatch)?;
                        }
                        Slot::Started
                    }
                    _ => return Err(TypedDataError::Contract("unknown media resource edge")),
                };
                heap.set_host_payload(value, slot as u32, field)?;
            }
        }
        Ok(())
    }
    pub(in crate::aside) fn resource_finish(
        &mut self,
        heap: &Heap,
        kind: MediaKind,
        value: Value,
    ) -> Result<bool, TypedDataError> {
        let pending = self
            .logical
            .entries
            .get(&heap.handle(value)?.key)
            .ok_or(TypedDataError::Contract("media shell is missing"))?;
        let cue = kind.is_cue();
        if pending.root_scope
            && heap.host_payload(value, Slot::Owner as u32)?.tag() != ValueTag::Null
        {
            return Err(TypedDataError::Contract(
                "media owner has conflicting Node and Root scope identities",
            ));
        }
        if cue
            && heap.host_payload(value, Slot::Result as u32)?.tag() == ValueTag::Null
            && !is_media(heap, heap.host_payload(value, Slot::Id as u32)?)
        {
            return Err(TypedDataError::Contract(
                "media cue source is not a playback",
            ));
        }
        if matches!(pending.media, RestoredMedia::Audio { .. }) {
            let link = heap.host_payload(value, Slot::Duck as u32)?;
            if link.tag() != ValueTag::Null {
                super::ducking::validate_link(heap, value, link)
                    .map_err(|_| TypedDataError::Contract("invalid temporary audio gain"))?;
                self.logical.restore_ducks = true;
            }
        }
        Ok(true)
    }
    /// Prepare one paused transport, queued segment, cue or terminal result per unit.
    pub(in crate::aside) fn prepare_restored_step(
        &mut self,
        heap: &mut Heap,
        stage: &StageBinding,
        owner: RootOwner,
        work: u32,
    ) -> Result<bool, AdapterError> {
        const NO_BACKEND: AdapterError = AdapterError::Input("restoring media requires a backend");
        for _ in 0..work {
            let Some((&key, pending)) = self.logical.next_after(self.logical.prepare_after) else {
                return Ok(true);
            };
            let value = heap.import_handle(pending.handle)?;
            match &mut pending.media {
                RestoredMedia::Cue => {
                    if heap.host_payload(value, Slot::Result as u32)?.tag() == ValueTag::Null {
                        self.cues.reserve_one(heap)?;
                        self.cues
                            .push_reserved(heap.add_root(owner, RootKind::Host, value)?);
                        self.cue_remaining = self.cues.len();
                    }
                }
                RestoredMedia::Terminal(completion) => {
                    if let Some(completion) = completion {
                        complete_value(heap, value, &completion.result, completion.position)?;
                    }
                }
                RestoredMedia::Audio { request, queue, .. } => {
                    if let Some(request) = request.take() {
                        let queued = !queue.as_slice().is_empty();
                        self.start_live(heap, owner, value, request.start_position, |media, _| {
                            let id = media
                                .backend
                                .active_mut()
                                .ok_or(NO_BACKEND)?
                                .play_audio(request, true)
                                .map_err(AdapterError::Asset)?;
                            Ok((
                                id,
                                Transport::Audio {
                                    pending_start: None,
                                },
                            ))
                        })?;
                        if queued {
                            continue;
                        }
                    } else {
                        let id = playback_id(heap, value)?;
                        let item = queue.next().ok_or(AdapterError::Input(
                            "restored audio segment already consumed",
                        ))?;
                        self.backend
                            .active_mut()
                            .ok_or(NO_BACKEND)?
                            .queue_audio(id, item)
                            .map_err(AdapterError::Asset)?;
                        if !queue.as_slice().is_empty() {
                            continue;
                        }
                    }
                }
                RestoredMedia::Video { request, .. } => {
                    let video = request.take().ok_or(AdapterError::Input(
                        "restored video request already consumed",
                    ))?;
                    let target = heap.host_payload(value, Slot::Target as u32)?;
                    let target = stage.video_id(heap, target)?;
                    let transport = Transport::Video {
                        target,
                        has_frame: video.result.is_some(),
                    };
                    self.start_live(heap, owner, value, video.position, |media, _| {
                        let id = media
                            .backend
                            .active_mut()
                            .ok_or(NO_BACKEND)?
                            .restore_video(video)
                            .map_err(AdapterError::Asset)?;
                        Ok((id, transport))
                    })?;
                }
            }
            self.logical.prepare_after = Some(key);
        }
        Ok(false)
    }
    /// Attach current Root owners and release the restored transport pause on adoption.
    pub(in crate::aside) fn adopt_restored_step(
        &mut self,
        heap: &mut Heap,
        current_default: Value,
        work: u32,
    ) -> Result<bool, AdapterError> {
        for _ in 0..work {
            // Establish all requested gains before committing any transport.
            // Without a duck link there is no separate pass over the handles.
            if self.logical.restore_ducks {
                if let Some((&key, pending)) = self.logical.next_after(self.logical.adopt_after) {
                    if matches!(pending.media, RestoredMedia::Audio { .. }) {
                        let value = heap.import_handle(pending.handle)?;
                        self.restore_duck(heap, value)?;
                    }
                    self.logical.adopt_after = Some(key);
                    continue;
                }
                self.logical.restore_ducks = false;
                self.logical.adopt_after = None;
            }
            let Some((&key, pending)) = self.logical.next_after(self.logical.adopt_after) else {
                self.logical = Restoring::default();
                return Ok(true);
            };
            let value = heap.import_handle(pending.handle)?;
            if pending.root_scope {
                heap.set_host_payload(value, Slot::Owner as u32, current_default)?;
            }
            if matches!(pending.media, RestoredMedia::Cue)
                && startup::is_start_cue(heap, value)
                && heap.host_payload(value, Slot::Result as u32)?.tag() == ValueTag::Null
            {
                let source = heap.host_payload(value, Slot::Id as u32)?;
                if heap.host_payload(source, Slot::Started as u32)?.as_bool() == Some(false)
                    && heap.host_payload(source, Slot::Result as u32)?.tag() == ValueTag::Null
                {
                    let id = playback_id(heap, source)?;
                    self.backend
                        .active()
                        .ok_or(AdapterError::Input("media backend missing"))?
                        .started(id)
                        .map_err(|error| AdapterError::Asset(error.into()))?;
                }
            }
            if let RestoredMedia::Audio { resume, .. } | RestoredMedia::Video { resume, .. } =
                &pending.media
            {
                let id = playback_id(heap, value)?;
                let backend = self.backend.active_mut().expect("prepared media backend");
                if matches!(pending.media, RestoredMedia::Audio { .. }) {
                    backend.commit_audio(id);
                }
                if *resume {
                    backend
                        .command(id, MediaCommand::Resume)
                        .map_err(AdapterError::Asset)?;
                }
            }
            self.logical.adopt_after = Some(key);
        }
        Ok(false)
    }
}
