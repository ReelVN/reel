use crate::media::MediaOutput;
use super::queue::ChargedQueue;
use super::{AdapterError, HostTicket, Session, observable, set_host_type, stage, text};
use crate::media::{
    ContentRate, MediaBackend, MediaCommand, MediaCompletion, MediaId, MediaResult, MediaRetirement,
};
use crate::{
    Interaction,
    audio::{AudioGroup, AudioLoopRegion, AudioRequest},
    video::VideoRequest,
};
use aside_vm::executor::{Completion, HostResponse, TaskId, WaitId};
use aside_vm::{Heap, HeapError, RootKind, RootToken, Value, ValueTag};
use reel_ui::stage::NodeId;
use std::time::Duration;
mod handoff;
pub(super) use handoff::{HandoffTransport, MediaPosition, MediaSnapshot};
mod api;
mod ducking;
mod session;
mod startup;
pub(super) use api::describe;

const TAG: i64 = super::host_tag::HostTag::Media as i64;
const CUE_TAG: i64 = super::host_tag::HostTag::MediaCue as i64;
const START_CUE_TAG: i64 = super::host_tag::HostTag::MediaStartCue as i64;
// Cues share the result/error slots with their producer. Id retains the source,
// and Position stores the requested threshold until settlement.
#[repr(u32)]
enum Slot {
    Tag,
    Id,
    Result,
    Error,
    Position,
    Target,
    Owner,
    Started,
}
#[derive(Clone, Copy, PartialEq, Eq)]
pub(super) enum PlaybackCall {
    Position,
    Started,
    At,
    Await,
    Queue,
    Seek,
    Volume,
    Pan,
    Rate,
    Stop,
}

enum StartRequest {
    Audio(AudioRequest, Option<String>),
    Video {
        request: VideoRequest,
        target: NodeId,
        cover: bool,
        node: Value,
    },
}

enum Transport {
    Audio {
        pending_start: Option<TaskId>,
        continuous: Option<String>,
    },
    Video {
        target: NodeId,
        has_frame: bool,
        resume: bool,
    },
    // The backend no longer owns this ID. The next reactive sample publishes it.
    Ended {
        result: MediaResult,
        poster: Option<NodeId>,
    },
}

struct Live {
    id: MediaId,
    root: RootToken,
    latest_position: Duration,
    transport: Transport,
    playback: Option<u64>,
    one_shot: bool,
}

impl Live {
    fn ended(&self) -> bool {
        matches!(self.transport, Transport::Ended { .. })
    }

    fn target(&self) -> Option<NodeId> {
        match &self.transport {
            Transport::Video { target, .. } => Some(*target),
            Transport::Ended {
                poster: Some(poster),
                ..
            } => Some(*poster),
            _ => None,
        }
    }

    // A failed draft invalidates the jump. In live playback its owner
    // receives the failure at the next sample like any other result.
    fn collect(&mut self, backend: &mut dyn MediaBackend, draft: bool) -> Result<bool, AdapterError> {
        let Some(done) = backend.take_result(self.id) else {
            return Ok(false);
        };
        if draft && let MediaResult::Failed(message) = done.result {
            return Err(AdapterError::Asset(message));
        }
        self.finish(done);
        Ok(true)
    }

    fn finish(&mut self, completion: MediaCompletion) {
        let poster = match self.transport {
            Transport::Video {
                target,
                has_frame: true,
                ..
            } => Some(target),
            _ => None,
        };
        self.latest_position = completion.position;
        self.transport = Transport::Ended {
            result: completion.result,
            poster,
        };
    }

    fn detach_poster(&mut self) {
        if let Transport::Ended { poster, .. } = &mut self.transport {
            *poster = None;
        }
    }
}
#[derive(Default)]
pub(super) struct Media {
    live: Vec<Live>,
    owner_revision: Option<(u64, u64)>,
    owner_scan_remaining: usize,
    waits: ChargedQueue<(WaitId, Value)>,
    cursor: usize,
    last_time: f64,
    position_cursor: usize,
    cues: ChargedQueue<RootToken>,
    cue_remaining: usize,
    pending_terminals: usize,
    keys: observable::SchemaKeys,
    ducks: ChargedQueue<ducking::Duck>,
}

struct LiveSpec {
    owner: aside_vm::RootOwner,
    value: Value,
    latest_position: Duration,
    playback: Option<u64>,
    one_shot: bool,
}

impl Media {
    // Admit the VM root and live slot before opening a backend transport.
    fn start_live(
        &mut self,
        devices: &mut MediaOutput,
        heap: &mut Heap,
        spec: LiveSpec,
        open: impl FnOnce(
            &mut Self,
            &mut MediaOutput,
            &mut Heap,
        ) -> Result<(MediaId, Transport), AdapterError>,
    ) -> Result<(), AdapterError> {
        self.live
            .try_reserve(1)
            .map_err(|_| AdapterError::Allocation)?;
        let root = heap.add_root(spec.owner, RootKind::Host, spec.value)?;
        let (id, transport) = match open(self, devices, heap) {
            Ok(started) => started,
            Err(error) => {
                heap.release_root(root)?;
                return Err(error);
            }
        };
        if let Err(error) =
            heap.set_host_payload(spec.value, Slot::Id as u32, Value::int(id.0 as i64))
        {
            let _ = devices
                .as_deref_mut()
                .expect("live media backend")
                .retire(id, MediaRetirement::Cancelled);
            heap.release_root(root)?;
            return Err(error.into());
        }
        self.live.push(Live {
            id,
            root,
            transport,
            latest_position: spec.latest_position,
            playback: spec.playback,
            one_shot: spec.one_shot,
        });
        Ok(())
    }

    fn open(
        &mut self,
        devices: &mut MediaOutput,
        heap: &mut Heap,
        task: TaskId,
        request: StartRequest,
        paused: bool,
        seeking: bool,
    ) -> Result<(MediaId, Transport), AdapterError> {
        let backend = devices
            .as_deref_mut()
            .ok_or_else(|| AdapterError::Asset("media output is not installed".into()))?;
        match request {
            StartRequest::Audio(request, continuous) => {
                let id = backend
                    .play_audio(request, paused)
                    .map_err(AdapterError::Asset)?;
                Ok((
                    id,
                    Transport::Audio {
                        pending_start: Some(task),
                        continuous,
                    },
                ))
            }
            StartRequest::Video {
                request,
                target,
                cover,
                ..
            } => {
                // A replaced movie cannot keep a poster edge to this node or
                // consume the only transport slot while its result awaits publication.
                for live in self
                    .live
                    .iter_mut()
                    .filter(|live| live.target() == Some(target))
                {
                    if !live.ended() {
                        let completion = backend
                            .take_result(live.id)
                            .or_else(|| backend.retire(live.id, MediaRetirement::Replaced))
                            .ok_or(AdapterError::Input("media transport missing"))?;
                        live.finish(completion);
                        self.pending_terminals += 1;
                    }
                    live.detach_poster();
                    let value = heap.root_value(live.root)?;
                    heap.set_host_payload(value, Slot::Target as u32, Value::NULL)?;
                }
                let id = backend
                    .play_video(request, paused || seeking)
                    .map_err(AdapterError::Asset)?;
                if seeking {
                    backend.hold_video(id, true);
                }
                Ok((
                    id,
                    Transport::Video {
                        target,
                        has_frame: cover,
                        resume: seeking && !paused,
                    },
                ))
            }
        }
    }

    pub(super) fn retire_unowned(
        &mut self,
        devices: &mut MediaOutput,
        heap: &mut Heap,
        stage: &stage::StageBinding,
    ) -> Result<bool, AdapterError> {
        let revision = (heap.host_retirement_revision(), stage.retirement_revision);
        if self.owner_revision != Some(revision) {
            self.owner_revision = Some(revision);
            self.owner_scan_remaining = self.live.len();
        }

        // Scan backwards: publishing a terminal can swap a checked entry into
        // the unchecked prefix between turns, but never the other way around.
        let end = self.owner_scan_remaining.min(self.live.len());
        let start = end.saturating_sub(64);
        for live in self.live[start..end].iter_mut().rev() {
            let lost_target = live
                .target()
                .is_some_and(|id| stage.scene.node(id).is_none());
            if live.ended() {
                if lost_target {
                    live.detach_poster();
                }
                continue;
            }
            let value = heap.root_value(live.root)?;
            let owner = heap.host_payload(value, Slot::Owner as u32)?;
            if !lost_target && super::scopes::owner_live(heap, owner) {
                continue;
            }
            let backend = devices.as_deref_mut().expect("live media backend");
            if matches!(live.transport, Transport::Audio { .. }) {
                // Preserve a start already accepted before this cancellation.
                startup::observe(heap, value, backend, live.id)?;
            }
            let completion = backend
                .retire(live.id, MediaRetirement::Cancelled)
                .ok_or(AdapterError::Input("media transport missing"))?;
            live.finish(completion);
            if lost_target {
                live.detach_poster();
            }
            self.pending_terminals += 1;
        }
        self.owner_scan_remaining = start;
        Ok(start == 0)
    }

    pub(super) fn finish_batch(
        &mut self,
        devices: &mut MediaOutput,
        task: TaskId,
        commit: bool,
        seeking: bool,
    ) {
        for live in &mut self.live {
            let Transport::Audio { pending_start, .. } = &mut live.transport else {
                continue;
            };
            if *pending_start != Some(task) {
                continue;
            }
            *pending_start = None;
            let backend = devices.as_deref_mut().expect("live media backend");
            if commit {
                if !seeking {
                    backend.commit_audio(live.id);
                }
            } else {
                live.finish(
                    backend
                        .retire(live.id, MediaRetirement::Cancelled)
                        .expect("live media transport"),
                );
                self.pending_terminals += 1;
            }
        }
    }
}
pub(super) fn is_media(heap: &Heap, value: Value) -> bool {
    heap.host_payload(value, Slot::Tag as u32)
        .ok()
        .and_then(Value::as_int)
        == Some(TAG)
}
pub(super) fn is_cue(heap: &Heap, value: Value) -> bool {
    heap.host_payload(value, Slot::Tag as u32)
        .ok()
        .and_then(Value::as_int)
        .is_some_and(|tag| tag == CUE_TAG || tag == START_CUE_TAG)
}
fn complete_value(
    heap: &mut Heap,
    value: Value,
    result: &MediaResult,
    position: Duration,
) -> Result<(), AdapterError> {
    let (message, code) = match result {
        MediaResult::Completed => ("Completed", 0),
        MediaResult::Stopped => ("Stopped", 0),
        MediaResult::Cancelled => ("media owner retired", 2),
        MediaResult::Failed(message) => (message.as_str(), 1),
    };
    let message = heap.alloc_string(message)?;
    heap.set_host_payload(value, Slot::Result as u32, message)?;
    heap.set_host_payload(value, Slot::Error as u32, Value::int(code))?;
    publish_position(heap, value, position)?;
    heap.set_host_payload(value, Slot::Target as u32, Value::NULL)?;
    heap.set_host_payload(value, Slot::Owner as u32, Value::NULL)?;
    Ok(())
}

fn playback_id(heap: &Heap, value: Value) -> Result<MediaId, AdapterError> {
    let id = heap
        .host_payload(value, Slot::Id as u32)?
        .as_int()
        .ok_or(AdapterError::Input("media transport missing"))?;
    Ok(MediaId(id as u64))
}

fn active_audio(
    live: &[Live],
    heap: &Heap,
    value: Value,
) -> Result<Option<MediaId>, AdapterError> {
    if !is_media(heap, value) {
        return Err(HeapError::TypeMismatch.into());
    }
    if heap.host_payload(value, Slot::Result as u32)?.tag() != ValueTag::Null {
        return Ok(None);
    }
    let id = heap
        .host_payload(value, Slot::Id as u32)?
        .as_int()
        .map(|id| MediaId(id as u64));
    Ok(id
        .and_then(|id| {
            live.iter()
                .find(|entry| entry.id == id && matches!(entry.transport, Transport::Audio { .. }))
        })
        .map(|entry| entry.id))
}
fn position(heap: &Heap, value: Value) -> Result<Value, AdapterError> {
    let record = heap.host_payload(value, Slot::Position as u32)?;
    Ok(heap.host_property(aside_vm::PropertyId {
        host: record,
        field: 0,
    })?)
}
fn publish_position(heap: &mut Heap, value: Value, position: Duration) -> Result<(), AdapterError> {
    let record = heap.host_payload(value, Slot::Position as u32)?;
    observable::publish(heap, record, 0, Value::float(position.as_secs_f64()))
}
fn settle_cue(heap: &mut Heap, cue: Value) -> Result<bool, AdapterError> {
    if startup::is_start_cue(heap, cue) {
        return startup::settle(heap, cue);
    }
    if response(heap, cue)?.is_some() {
        return Ok(true);
    }
    let owner = heap.host_payload(cue, Slot::Owner as u32)?;
    if !super::scopes::owner_live(heap, owner) {
        let message = heap.alloc_string("media position owner retired")?;
        return finish_cue(heap, cue, message, Value::int(2));
    }
    let source = heap.host_payload(cue, Slot::Id as u32)?;
    let threshold = heap
        .host_payload(cue, Slot::Position as u32)?
        .as_float()
        .unwrap();
    let terminal = heap.host_payload(source, Slot::Result as u32)?;
    let error = heap.host_payload(source, Slot::Error as u32)?;
    // Error/cancellation retain their category even when the final cursor has
    // reached the threshold. Normal endings first inspect their final position.
    let result = if error.as_int() != Some(0) {
        terminal
    } else if position(heap, source)?.as_float().unwrap() >= threshold {
        Value::bool(true)
    } else if terminal.tag() != ValueTag::Null {
        Value::bool(false)
    } else {
        return Ok(false);
    };
    finish_cue(heap, cue, result, error)
}
fn finish_cue(heap: &mut Heap, cue: Value, result: Value, error: Value) -> Result<bool, AdapterError> {
    heap.set_host_payload(cue, Slot::Result as u32, result)?;
    heap.set_host_payload(cue, Slot::Error as u32, error)?;
    heap.set_host_payload(cue, Slot::Id as u32, Value::NULL)?;
    heap.set_host_payload(cue, Slot::Owner as u32, Value::NULL)?;
    Ok(true)
}
pub(super) static READONLY: aside_vm::HostPropertyValidator =
    aside_vm::HostPropertyValidator::new(readonly);

pub(super) fn readonly(
    _: &aside_vm::PropertyRead<'_>,
    _: Value,
    _: u32,
    _: Value,
) -> Result<(), HeapError> {
    Err(HeapError::ReadOnly)
}
fn response(heap: &Heap, value: Value) -> Result<Option<Completion>, AdapterError> {
    let result = heap.host_payload(value, Slot::Result as u32)?;
    if result.tag() == ValueTag::Null {
        return Ok(None);
    }
    let code = heap
        .host_payload(value, Slot::Error as u32)?
        .as_int()
        .unwrap();
    Ok(Some(if code == 0 {
        Completion::Ready(result)
    } else {
        Completion::Error(aside_vm::NewFault {
            value: result,
            code: aside_vm::FaultCode::core(if code == 2 {
                super::FaultKind::Cancelled
            } else {
                super::FaultKind::InvalidState
            }),
            cause: None,
        })
    }))
}
pub(super) fn volume(heap: &Heap, value: Value) -> Result<f64, AdapterError> {
    let value = stage::number(heap, value)?;
    if value < 0. {
        return Err(AdapterError::Input("audio volume must be nonnegative"));
    }
    Ok(value)
}
fn duration(heap: &Heap, value: Value) -> Result<std::time::Duration, AdapterError> {
    std::time::Duration::try_from_secs_f64(stage::number(heap, value)?)
        .map_err(|_| AdapterError::Input("audio duration must be finite and nonnegative"))
}
fn pan(heap: &Heap, value: Value) -> Result<f64, AdapterError> {
    let value = stage::number(heap, value)?;
    if !(-1.0..=1.0).contains(&value) {
        return Err(AdapterError::Input("audio pan must be between -1 and 1"));
    }
    Ok(value)
}

fn rate(heap: &Heap, value: Value) -> Result<ContentRate, AdapterError> {
    ContentRate::try_from(super::stage::number(heap, value)?).map_err(AdapterError::Input)
}
text::word_options! {
    GROUP_CHOICES, group_word, fn parse_group -> AudioGroup {
        b"music" => AudioGroup::Music,
        b"voice" => AudioGroup::Voice,
        b"effects" => AudioGroup::Effects,
        b"ui" => AudioGroup::Ui,
    }
}
pub(super) const MASTER_GROUP: &str = "master";

fn group(heap: &Heap, value: Value) -> Result<AudioGroup, AdapterError> {
    text::enum_input(
        parse_group(heap, value),
        "audio group must be music, voice, effects or ui",
    )
}

fn omit_during_skip(heap: &Heap, policy: Value) -> Result<bool, AdapterError> {
    let info = heap.info(policy)?;
    if info.kind == aside_vm::ObjectKind::String && info.len == 4 {
        let mut bytes = [0; 4];
        text::read_fixed_bytes(heap, policy, &mut bytes)?;
        match &bytes {
            b"keep" => return Ok(false),
            b"omit" => return Ok(true),
            _ => {}
        }
    }
    Err(AdapterError::Input("audio skip must be keep or omit"))
}

impl Media {
    pub fn active(&self) -> bool {
        !self.live.is_empty()
    }
    pub(super) fn close(&mut self) {
        self.waits = Default::default();
        self.live.clear(); // Reading owner scan releases the retained heap roots.
        self.ducks = Default::default();
        self.cues = Default::default();
        self.cue_remaining = 0;
        self.pending_terminals = 0;
        self.owner_scan_remaining = 0;
    }
}

fn audio_end(heap: &Heap, start: Duration, end: Value) -> Result<Option<Duration>, AdapterError> {
    if end.tag() == ValueTag::Null {
        return Ok(None);
    }
    let end = duration(heap, end)?;
    if end <= start {
        return Err(AdapterError::Input("audio end must follow start"));
    }
    Ok(Some(end))
}

fn audio_loop(
    heap: &Heap,
    looping: Value,
    start: Value,
    end: Value,
) -> Result<Option<AudioLoopRegion>, AdapterError> {
    let looping = looping
        .as_bool()
        .ok_or(AdapterError::Input("looping must be bool"))?;
    let start = duration(heap, start)?;
    let end = if end.tag() == ValueTag::Null {
        None
    } else {
        Some(duration(heap, end)?)
    };
    if looping {
        if end.is_some_and(|end| end <= start) {
            return Err(AdapterError::Input(
                "audio loop_end must be greater than loop_start",
            ));
        }
        Ok(Some(AudioLoopRegion { start, end }))
    } else if !start.is_zero() || end.is_some() {
        Err(AdapterError::Input(
            "audio loop bounds require looping: true",
        ))
    } else {
        Ok(None)
    }
}
