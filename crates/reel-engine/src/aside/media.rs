use super::queue::ChargedQueue;
use super::{AdapterError, HostTicket, SessionVm, observable, set_host_type, stage, text};
use crate::media::{
    ContentRate, MediaBackend, MediaCommand, MediaCompletion, MediaId, MediaResult, MediaRetirement,
};
use crate::{
    Interaction, Session,
    audio::{AudioGroup, AudioLoopRegion, AudioRequest},
    video::VideoRequest,
};
use aside_vm::executor::{Completion, HostResponse, TaskId, WaitId};
use aside_vm::{Heap, HeapError, RootKind, RootToken, Value, ValueTag};
use reel_ui::stage::NodeId;
use std::time::Duration;
mod handoff;
pub(super) use handoff::MediaPosition;
mod api;
mod ducking;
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
    Duck,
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
    event: usize,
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
// Closing keeps the physical owner for maintenance but no longer grants
// transport control. Only the transition out of Active calls the host's close.
#[derive(Default)]
enum Backend {
    #[default]
    Vacant,
    Active(Box<dyn MediaBackend>),
    Closing(Box<dyn MediaBackend>),
    Closed,
}

impl Backend {
    fn active(&self) -> Option<&dyn MediaBackend> {
        match self {
            Self::Active(backend) => Some(backend.as_ref()),
            _ => None,
        }
    }

    fn active_mut(&mut self) -> Option<&mut dyn MediaBackend> {
        match self {
            Self::Active(backend) => Some(backend.as_mut()),
            _ => None,
        }
    }

    fn close(&mut self) {
        *self = match std::mem::take(self) {
            Self::Vacant => Self::Closed,
            Self::Active(mut backend) => {
                backend.close();
                Self::Closing(backend)
            }
            other => other,
        };
    }
}

#[derive(Default)]
pub(super) struct Media {
    backend: Backend,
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

impl Media {
    // Admit the VM root and live slot before opening a backend transport.
    fn start_live(
        &mut self,
        heap: &mut Heap,
        owner: aside_vm::RootOwner,
        value: Value,
        latest_position: Duration,
        event: usize,
        one_shot: bool,
        open: impl FnOnce(&mut Self, &mut Heap) -> Result<(MediaId, Transport), AdapterError>,
    ) -> Result<(), AdapterError> {
        self.live
            .try_reserve(1)
            .map_err(|_| AdapterError::Allocation)?;
        let root = heap.add_root(owner, RootKind::Host, value)?;
        let (id, transport) = match open(self, heap) {
            Ok(started) => started,
            Err(error) => {
                heap.release_root(root)?;
                return Err(error);
            }
        };
        if let Err(error) = heap.set_host_payload(value, Slot::Id as u32, Value::int(id.0 as i64)) {
            let _ = self
                .backend
                .active_mut()
                .expect("live media backend")
                .retire(id, MediaRetirement::Cancelled);
            heap.release_root(root)?;
            return Err(error.into());
        }
        self.live.push(Live {
            id,
            root,
            transport,
            latest_position,
            event,
            one_shot,
        });
        Ok(())
    }

    fn open(
        &mut self,
        heap: &mut Heap,
        task: TaskId,
        request: StartRequest,
        paused: bool,
        seeking: bool,
    ) -> Result<(MediaId, Transport), AdapterError> {
        let backend = self
            .backend
            .active_mut()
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
                if seeking && cover {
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

    fn retire_unowned(
        &mut self,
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
            let backend = self.backend.active_mut().expect("live media backend");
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

    pub(super) fn finish_batch(&mut self, task: TaskId, commit: bool, seeking: bool) {
        for live in &mut self.live {
            let Transport::Audio { pending_start, .. } = &mut live.transport else {
                continue;
            };
            if *pending_start != Some(task) {
                continue;
            }
            *pending_start = None;
            let backend = self.backend.active_mut().expect("live media backend");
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
impl Drop for Media {
    fn drop(&mut self) {
        self.backend.close();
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
) -> Result<Option<(MediaId, RootToken)>, AdapterError> {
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
        .map(|entry| (entry.id, entry.root)))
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
        heap.set_host_payload(cue, Slot::Result as u32, message)?;
        heap.set_host_payload(cue, Slot::Error as u32, Value::int(2))?;
        heap.set_host_payload(cue, Slot::Id as u32, Value::NULL)?;
        heap.set_host_payload(cue, Slot::Owner as u32, Value::NULL)?;
        return Ok(true);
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

impl SessionVm {
    /// Install once before executing author code. No platform dependency enters the VM.
    pub fn set_media(&mut self, backend: Box<dyn MediaBackend>) -> Result<(), AdapterError> {
        if !self.phase.active() || !matches!(self.media.backend, Backend::Vacant) {
            return Err(AdapterError::Input(
                "media backend already installed or session retired",
            ));
        }
        self.media.last_time = self.logical_time();
        self.media.backend = Backend::Active(backend);
        Ok(())
    }
    pub fn media_poll_after(&self) -> Option<std::time::Duration> {
        let backend = match &self.media.backend {
            Backend::Active(backend) | Backend::Closing(backend) => backend.poll_after(),
            Backend::Vacant | Backend::Closed => None,
        };
        if self.media.cue_remaining != 0
            || self.media.pending_terminals != 0
            || self.media.owner_scan_remaining != 0
        {
            Some(Duration::ZERO)
        } else {
            backend.or_else(|| (!self.media.waits.is_empty()).then_some(Duration::from_millis(10)))
        }
    }
    pub fn suspend_media(&mut self) {
        if let Some(backend) = self.media.backend.active_mut() {
            backend.suspend();
        }
    }
    pub fn resume_media(&mut self) {
        self.media.last_time = self.logical_time();
        if let Some(backend) = self.media.backend.active_mut() {
            backend.resume();
        }
    }
    /// Collect transport progress and request a reactive sampling turn when a
    /// frame, cue, waiter or unpublished terminal result needs delivery.
    pub fn maintain_media(&mut self) -> Result<bool, AdapterError> {
        if !self.phase.active() {
            self.media.poll_cleanup()?;
            return Ok(false);
        }
        // An activity must not accept startup after its owner retired while
        // the initial queue was still preparing.
        if !self.media.retire_unowned(self.vm.heap_mut(), &self.stage)? {
            return Ok(true);
        }
        let now = self.logical_time();
        let elapsed = std::time::Duration::from_secs_f64((now - self.media.last_time).max(0.));
        self.media.last_time = now;
        let mut changed = false;
        if let Some(backend) = self.media.backend.active_mut() {
            backend.maintain(elapsed);
            for _ in 0..self.media.live.len().min(64) {
                if self.media.cursor >= self.media.live.len() {
                    self.media.cursor = 0;
                }
                let live = &mut self.media.live[self.media.cursor];
                self.media.cursor += 1;
                match &mut live.transport {
                    Transport::Ended { .. } => continue,
                    Transport::Audio { .. } => {
                        let object = self.vm.heap().root_value(live.root)?;
                        changed |= startup::observe(self.vm.heap_mut(), object, backend, live.id)?;
                    }
                    Transport::Video {
                        target, has_frame, ..
                    } => {
                        if let Some(frame) = backend.take_video_frame(live.id) {
                            self.stage.set_video_frame(
                                *target,
                                reel_ui::stage::ImageSource::resource(frame),
                            )?;
                            *has_frame = true;
                            changed = true;
                        }
                    }
                }
                if let Some(completion) = backend.take_result(live.id) {
                    live.finish(completion);
                    self.media.pending_terminals += 1;
                } else {
                    live.latest_position = backend
                        .position(live.id)
                        .ok_or(AdapterError::Input("media transport missing"))?;
                }
            }
        } else if !self.media.live.is_empty() {
            return Err(AdapterError::Input("live media backend missing"));
        }
        self.media.retire_ducks(self.vm.heap_mut())?;
        // Terminal delivery happens at the reactive sampling boundary. Request
        // that turn even for sounds with no waiter; an immediate poll alone
        // would keep waking the host without advancing the pending result.
        Ok(changed
            | self.settle_media_cues()?
            | self.complete_media_waits()?
            | (self.media.pending_terminals != 0))
    }
    fn complete_media_waits(&mut self) -> Result<bool, AdapterError> {
        let mut woke = false;
        for _ in 0..self.media.waits.len().min(64) {
            let (wait, value) = self.media.waits[0];
            if self.vm.wait_is_pending(wait) {
                let Some(result) = response(self.vm.heap(), value)? else {
                    self.media.waits.rotate_front();
                    continue;
                };
                self.story
                    .record_completion(self.vm.heap(), wait, &result)?;
                self.vm.complete(wait, result)?;
                woke = true;
            }
            self.media.waits.pop_front();
        }
        Ok(woke)
    }
    /// Called with the activity clock at the shared reactive sampling boundary.
    pub(super) fn sample_media_positions(&mut self) -> Result<bool, AdapterError> {
        if self.media.cue_remaining != 0 || self.media.owner_scan_remaining != 0 {
            return Ok(false);
        }
        for _ in 0..self.media.live.len().min(64) {
            if self.media.position_cursor >= self.media.live.len() {
                self.media.position_cursor = 0;
            }
            let live = &mut self.media.live[self.media.position_cursor];
            let value = self.vm.heap().root_value(live.root)?;
            if let Transport::Ended { result, .. } = &live.transport {
                complete_value(self.vm.heap_mut(), value, result, live.latest_position)?;
                self.vm.heap_mut().release_root(live.root)?;
                self.media.live.swap_remove(self.media.position_cursor);
                self.media.pending_terminals -= 1;
            } else {
                publish_position(self.vm.heap_mut(), value, live.latest_position)?;
                self.media.position_cursor += 1;
            }
        }
        self.media.cue_remaining = self.media.cues.len();
        Ok(self.settle_media_cues()?
            | self.complete_media_waits()?
            | self.vm.heap().derived_pending())
    }
    fn settle_media_cues(&mut self) -> Result<bool, AdapterError> {
        let batch = self.media.cue_remaining != 0;
        let count = if batch {
            self.media.cue_remaining
        } else {
            self.media.cues.len()
        };
        let mut changed = false;
        for _ in 0..count.min(64) {
            let root = self.media.cues[0];
            let value = self.vm.heap().root_value(root)?;
            if settle_cue(self.vm.heap_mut(), value)? {
                self.vm.heap_mut().release_root(root)?;
                self.media.cues.pop_front();
                changed = true;
            } else {
                self.media.cues.rotate_front();
            }
            if batch {
                self.media.cue_remaining -= 1;
            }
        }
        Ok(changed)
    }
    fn settle_source_cues(&mut self, source: Value) -> Result<(), AdapterError> {
        for root in self.media.cues.items() {
            let value = self.vm.heap().root_value(*root)?;
            if self
                .vm
                .heap()
                .host_payload(value, Slot::Id as u32)?
                .same_bits(source)
            {
                settle_cue(self.vm.heap_mut(), value)?;
            }
        }
        Ok(())
    }

    pub(super) fn playback_level(&mut self, ticket: HostTicket) -> Result<(), AdapterError> {
        let args = self.vm.host_arguments(ticket)?;
        let level = match active_audio(&self.media.live, self.vm.heap(), args[0])? {
            Some((id, _)) => self
                .media
                .backend
                .active()
                .expect("live media backend")
                .level(id),
            None => 0.,
        };
        self.respond_ready(ticket, Value::float(f64::from(level)))
    }

    pub(super) fn duck_audio(&mut self, ticket: HostTicket) -> Result<(), AdapterError> {
        let args = self.vm.host_arguments(ticket)?;
        let target = args[0];
        let voice = args[1];
        let gain = args[2];
        let attack = duration(self.vm.heap(), args[3])?;
        let release = args[4];
        let heap = self.vm.heap_mut();
        let link = heap.alloc_tuple(&[target, gain, release])?;
        if !self.media.apply_duck(heap, voice, link, attack)? {
            return self.media_error(ticket, "audio duck requires two live audio playbacks");
        }
        heap.set_host_payload(voice, Slot::Duck as u32, link)?;
        self.respond_ready(ticket, target)
    }

    pub(super) fn audio_group_volume(&mut self, ticket: HostTicket) -> Result<(), AdapterError> {
        let args = self.vm.host_arguments(ticket)?;
        let group = if text::matches_string(self.vm.heap(), args[0], MASTER_GROUP)? {
            None
        } else {
            Some(group(self.vm.heap(), args[0])?)
        };
        let duration = duration(self.vm.heap(), args[2])?;
        let result = if args[1].tag() == ValueTag::Null {
            if !duration.is_zero() {
                return Err(AdapterError::Input(
                    "audio group volume duration needs a value",
                ));
            }
            self.media
                .backend
                .active()
                .ok_or("media output is not installed")
                .and_then(|backend| backend.group_volume_target(group))
                .map(Value::float)
                .map_err(str::to_owned)
        } else {
            let value = volume(self.vm.heap(), args[1])?;
            self.media
                .backend
                .active_mut()
                .ok_or_else(|| "media output is not installed".to_owned())
                .and_then(|backend| backend.group_volume(group, value, duration))
                .map(|()| Value::NULL)
        };
        match result {
            Ok(value) => self.respond_ready(ticket, value),
            Err(error) => self.media_error(ticket, &error),
        }
    }

    pub(super) fn play_audio(
        &mut self,
        session: &Session,
        ticket: HostTicket,
    ) -> Result<(), AdapterError> {
        let args = self.vm.host_arguments(ticket)?;
        let volume = volume(self.vm.heap(), args[2])?;
        let owner = self.activity_owner(ticket.task, args[3])?;
        let group = group(self.vm.heap(), args[4])?;
        let pan = pan(self.vm.heap(), args[5])?;
        let fade_in = duration(self.vm.heap(), args[6])?;
        let start_position = duration(self.vm.heap(), args[7])?;
        let end_position = audio_end(self.vm.heap(), start_position, args[8])?;
        let loop_region = audio_loop(self.vm.heap(), args[1], args[9], args[10])?;
        let paused = args[11]
            .as_bool()
            .ok_or(AdapterError::Input("paused must be bool"))?;
        let rate = crate::audio::AudioRate::constant(rate(self.vm.heap(), args[12])?.into());
        let omit = omit_during_skip(self.vm.heap(), args[13])?;
        if omit && group != AudioGroup::Voice {
            return self.media_error(ticket, "audio skip omit requires group voice");
        }
        let omit = omit
            && session.skipping_effects().is_some()
            && matches!(&session.reading_data.active, Some(Interaction::Dialogue(_)));
        if omit {
            if self.vm.heap().info(args[0])?.kind != aside_vm::ObjectKind::String {
                return Err(AdapterError::Input("expected immutable string"));
            }
            let stopped = self.vm.heap_mut().alloc_string("Stopped")?;
            let value = self.playback_value(start_position, Value::NULL, Value::NULL, stopped)?;
            return self.respond_ready(ticket, value);
        }
        let continuous = if args[14].tag() == ValueTag::Null {
            None
        } else {
            let slot = text::read_string(self.vm.heap(), args[14])?;
            if group != AudioGroup::Music || slot.is_empty() {
                return self.media_error(ticket, "continuous requires a nonempty music slot");
            }
            Some(slot)
        };
        let request = AudioRequest {
            source: text::read_string(self.vm.heap(), args[0])?,
            loop_region,
            volume,
            rate,
            group,
            pan,
            fade_in,
            start_position,
            end_position,
        };
        self.start_media(
            ticket,
            StartRequest::Audio(request, continuous),
            owner,
            paused,
        )
    }

    pub(super) fn play_video(&mut self, ticket: HostTicket) -> Result<(), AdapterError> {
        let args = self.vm.host_arguments(ticket)?;
        let (target, source) = self.stage.video_playback_source(self.vm.heap(), args[0])?;
        let source = text::read_string(self.vm.heap(), source)?;
        let looping = args[1]
            .as_bool()
            .ok_or(AdapterError::Input("looping must be bool"))?;
        let volume = volume(self.vm.heap(), args[2])?;
        let start_position = duration(self.vm.heap(), args[3])?;
        let end_position = if args[4].tag() == ValueTag::Null {
            None
        } else {
            Some(duration(self.vm.heap(), args[4])?)
        };
        if end_position.is_some_and(|end| end <= start_position) {
            return Err(AdapterError::Input("video end must follow start"));
        }
        let owner = self.activity_owner(ticket.task, args[5])?;
        let paused = args[6]
            .as_bool()
            .ok_or(AdapterError::Input("paused must be bool"))?;
        let request = VideoRequest {
            source,
            looping,
            volume,
            rate: rate(self.vm.heap(), args[7])?,
            start_position,
            end_position,
        };
        let node = args[0];
        let cover = self.jumping() && args[8].tag() != ValueTag::Null;
        if cover {
            self.stage
                .set_video_frame(target, stage::read_source(self.vm.heap(), args[8])?)?;
        } else if cfg!(target_os = "vita") && self.jumping() {
            return Err(AdapterError::Input("video replay needs a cover on Vita"));
        }
        self.start_media(
            ticket,
            StartRequest::Video {
                request,
                target,
                node,
                cover,
            },
            owner,
            paused,
        )
    }

    pub(super) fn dispatch_playback(
        &mut self,
        ticket: HostTicket,
        call: PlaybackCall,
    ) -> Result<(), AdapterError> {
        if call == PlaybackCall::Await {
            Self::check_wait_context(ticket)?;
        }
        let args = self.vm.host_arguments(ticket)?;
        let value = args[0];
        if !(is_media(self.vm.heap(), value)
            || call == PlaybackCall::Await && is_cue(self.vm.heap(), value))
        {
            return Err(AdapterError::Input("expected media activity"));
        }
        let command = match call {
            PlaybackCall::Position => {
                let record = self.vm.heap().host_payload(value, Slot::Position as u32)?;
                self.vm.heap_mut().observe_read(record, Some(0))?;
                let position = position(self.vm.heap(), value)?;
                return self.respond_ready(ticket, position);
            }
            PlaybackCall::Started => {
                startup::validate(self, value)?;
                return self.start_media_cue(ticket, value, Value::float(0.), true);
            }
            PlaybackCall::At => return self.start_media_cue(ticket, value, args[1], false),
            PlaybackCall::Await => return self.await_media(ticket, value),
            PlaybackCall::Queue => {
                let source = text::read_string(self.vm.heap(), args[1])?;
                let start_position = duration(self.vm.heap(), args[2])?;
                let item = crate::audio::AudioQueueItem {
                    source,
                    start_position,
                    end_position: audio_end(self.vm.heap(), start_position, args[3])?,
                    loop_region: audio_loop(self.vm.heap(), args[4], args[5], args[6])?,
                };
                return self.queue_audio(ticket, value, item);
            }
            PlaybackCall::Seek => MediaCommand::Seek(duration(self.vm.heap(), args[1])?),
            PlaybackCall::Volume => MediaCommand::Volume {
                value: volume(self.vm.heap(), args[1])?,
                duration: duration(self.vm.heap(), args[2])?,
            },
            PlaybackCall::Pan => MediaCommand::Pan {
                value: pan(self.vm.heap(), args[1])?,
                duration: duration(self.vm.heap(), args[2])?,
            },
            PlaybackCall::Rate => MediaCommand::Rate {
                value: rate(self.vm.heap(), args[1])?,
                duration: duration(self.vm.heap(), args[2])?,
            },
            PlaybackCall::Stop => {
                let fade = duration(self.vm.heap(), args[1])?;
                if fade.is_zero() {
                    MediaCommand::Stop
                } else {
                    MediaCommand::FadeOut(fade)
                }
            }
        };
        self.apply_media_command(ticket, value, command)
    }

    fn queue_audio(
        &mut self,
        ticket: HostTicket,
        playback: Value,
        item: crate::audio::AudioQueueItem,
    ) -> Result<(), AdapterError> {
        let Some((id, _)) = active_audio(&self.media.live, self.vm.heap(), playback)? else {
            let reason = if response(self.vm.heap(), playback)?.is_some() {
                "audio has ended"
            } else {
                "queue requires a live audio activity"
            };
            return self.media_error(ticket, reason);
        };
        let backend = self.media.backend.active_mut().expect("live media backend");
        match backend.queue_audio(id, item) {
            Ok(()) => self.respond_ready(ticket, Value::NULL),
            Err(error) => self.media_error(ticket, &error),
        }
    }

    fn await_media(&mut self, ticket: HostTicket, value: Value) -> Result<(), AdapterError> {
        if let Some(result) = response(self.vm.heap(), value)? {
            return match result {
                Completion::Ready(value) => self.respond_ready(ticket, value),
                Completion::Error(error) => self.respond(ticket, HostResponse::Error(error)),
                Completion::ForwardFault(_) => unreachable!("media results store value or error"),
            };
        }
        self.media.waits.reserve_one(self.vm.heap())?;
        let wait = ticket.wait_id();
        self.respond(ticket, HostResponse::Pending(wait))?;
        self.media.waits.push_reserved((wait, value));
        Ok(())
    }

    pub(super) fn control_media(
        &mut self,
        ticket: HostTicket,
        value: Value,
        command: super::activity::Command,
    ) -> Result<(), AdapterError> {
        use super::activity::Command;
        let command = match command {
            Command::Pause => MediaCommand::Pause,
            Command::Resume => MediaCommand::Resume,
            Command::Stop => MediaCommand::Stop,
            Command::Finish => MediaCommand::Finish,
            Command::Await => {
                return Err(AdapterError::Input(
                    "audio has no forced endpoint; use stop",
                ));
            }
        };
        self.apply_media_command(ticket, value, command)
    }

    fn apply_media_command(
        &mut self,
        ticket: HostTicket,
        value: Value,
        command: MediaCommand,
    ) -> Result<(), AdapterError> {
        let seek = matches!(command, MediaCommand::Seek(_));
        if response(self.vm.heap(), value)?.is_none() {
            let id = playback_id(self.vm.heap(), value)?;
            if self.media.pending_terminals != 0
                && self
                    .media
                    .live
                    .iter()
                    .any(|live| live.id == id && live.ended())
            {
                return self.respond_ready(ticket, if seek { Value::NULL } else { value });
            }
            let backend = self.media.backend.active_mut().expect("live media backend");
            let command = if self.story.jump_in_progress()
                && let Some(Live {
                    transport: Transport::Video { resume, .. },
                    ..
                }) = self.media.live.iter_mut().find(|l| l.id == id)
                && matches!(command, MediaCommand::Resume | MediaCommand::Pause)
            {
                *resume = matches!(command, MediaCommand::Resume);
                MediaCommand::Pause
            } else {
                command
            };
            if let Err(error) = backend.command(id, command) {
                return self.media_error(ticket, &error);
            }
            if seek {
                self.settle_source_cues(value)?;
                let position = self
                    .media
                    .backend
                    .active()
                    .expect("live media backend")
                    .position(id)
                    .ok_or(AdapterError::Input("media transport missing"))?;
                publish_position(self.vm.heap_mut(), value, position)?;
                if let Some(live) = self.media.live.iter_mut().find(|live| live.id == id) {
                    live.latest_position = position;
                }
                self.settle_source_cues(value)?;
            }
        }
        self.respond_ready(ticket, if seek { Value::NULL } else { value })
    }

    fn start_media_cue(
        &mut self,
        ticket: HostTicket,
        source: Value,
        seconds: Value,
        started: bool,
    ) -> Result<(), AdapterError> {
        let seconds = seconds
            .as_float()
            .or_else(|| self.vm.heap().as_int(seconds).map(|value| value as f64))
            .filter(|value| value.is_finite() && *value >= 0.)
            .ok_or(AdapterError::Input(
                "media position target must be finite and nonnegative",
            ))?;
        let owner = self.activity_owner(ticket.task, Value::NULL)?;
        let heap = self.vm.heap_mut();
        let fields = heap.alloc_dict()?;
        let value = heap.alloc_host(
            fields,
            &[
                Value::int(if started { START_CUE_TAG } else { CUE_TAG }),
                source,
                Value::NULL,
                Value::int(0),
                Value::float(seconds),
                Value::NULL,
                owner,
            ],
            Some(&READONLY),
        )?;
        set_host_type(heap, value, "reel::types::MediaCue")?;
        if !settle_cue(heap, value)? {
            self.media.cues.reserve_one(heap)?;
            let root = heap.add_root(self.root_owner, RootKind::Host, value)?;
            self.media.cues.push_reserved(root);
        }
        self.respond_ready(ticket, value)
    }
    fn playback_value(
        &mut self,
        position: Duration,
        owner_value: Value,
        target_value: Value,
        result: Value,
    ) -> Result<Value, AdapterError> {
        let heap = self.vm.heap_mut();
        let position = self.media.keys.record(
            heap,
            &[("position", Value::float(position.as_secs_f64()))],
            &[],
        )?;
        let fields = heap.alloc_dict()?;
        let value = heap.alloc_host(
            fields,
            &[
                Value::int(TAG),
                Value::NULL,
                result,
                Value::int(0),
                position,
                target_value,
                owner_value,
                Value::NULL,
                if target_value.tag() == ValueTag::Null {
                    Value::bool(false)
                } else {
                    Value::NULL
                },
            ],
            Some(&READONLY),
        )?;
        let playback_type = if target_value.tag() == ValueTag::Null {
            "reel::types::AudioPlayback"
        } else {
            "reel::types::Playback"
        };
        set_host_type(heap, value, playback_type)?;
        Ok(value)
    }
    fn start_media(
        &mut self,
        ticket: HostTicket,
        request: StartRequest,
        owner_value: Value,
        paused: bool,
    ) -> Result<(), AdapterError> {
        match self.admit_media(ticket.task, request, owner_value, paused) {
            Ok(value) => self.respond_ready(ticket, value),
            Err(AdapterError::Asset(error)) => self.media_error(ticket, &error),
            Err(error) => Err(error),
        }
    }

    pub(super) fn start_dialogue_voice(
        &mut self,
        task: TaskId,
        owner: Value,
        request: AudioRequest,
    ) -> Result<Value, AdapterError> {
        if self.story.replaying_past() {
            let stopped = self.vm.heap_mut().alloc_string("Stopped")?;
            return self.playback_value(Duration::ZERO, Value::NULL, Value::NULL, stopped);
        }
        match self.admit_media(task, StartRequest::Audio(request, None), owner, false) {
            Err(AdapterError::Asset(error)) => {
                let message = self.vm.heap_mut().alloc_string(&error)?;
                let value =
                    self.playback_value(Duration::ZERO, Value::NULL, Value::NULL, message)?;
                self.vm
                    .heap_mut()
                    .set_host_payload(value, Slot::Error as u32, Value::int(1))?;
                Ok(value)
            }
            admitted => admitted,
        }
    }

    pub(super) fn stop_dialogue_voice(&mut self, value: Value) -> Result<(), AdapterError> {
        if value.tag() == ValueTag::Null {
            return Ok(());
        }
        let id = self
            .vm
            .heap()
            .host_payload(value, Slot::Id as u32)?
            .as_int()
            .map(|id| MediaId(id as u64));
        if let Some(id) = id
            && self
                .media
                .live
                .iter()
                .any(|live| live.id == id && !live.ended())
        {
            self.media
                .backend
                .active_mut()
                .expect("live media backend")
                .command(id, MediaCommand::Stop)
                .map_err(AdapterError::Asset)?;
        }
        Ok(())
    }

    fn admit_media(
        &mut self,
        task: TaskId,
        request: StartRequest,
        owner_value: Value,
        paused: bool,
    ) -> Result<Value, AdapterError> {
        let (start, target) = match &request {
            StartRequest::Audio(audio, _) => (audio.start_position, Value::NULL),
            StartRequest::Video { request, node, .. } => (request.start_position, *node),
        };
        let value = self.playback_value(start, owner_value, target, Value::NULL)?;
        let seeking = self.jumping();
        let one_shot = matches!(&request,StartRequest::Audio(a,_) if a.group!=AudioGroup::Music && a.loop_region.is_none());
        self.media.start_live(
            self.vm.heap_mut(),
            self.root_owner,
            value,
            start,
            self.story.event_index(),
            one_shot,
            |media, heap| media.open(heap, task, request, paused, seeking),
        )?;
        Ok(value)
    }
    fn media_error(&mut self, ticket: HostTicket, error: &str) -> Result<(), AdapterError> {
        let value = self.vm.heap_mut().alloc_string(error)?;
        self.respond(
            ticket,
            HostResponse::Error(aside_vm::NewFault {
                value,
                code: aside_vm::FaultCode::core(super::FaultKind::InvalidState),
                cause: None,
            }),
        )
    }
}
impl Media {
    pub fn active(&self) -> bool {
        !self.live.is_empty()
    }
    // Closing owns the physical backend even when a poll fails. A later
    // retry must neither lose it nor issue a second close.
    pub(super) fn poll_cleanup(&mut self) -> Result<bool, AdapterError> {
        if let Backend::Closing(backend) = &mut self.backend
            && backend.poll_cleanup().map_err(AdapterError::Asset)?
        {
            self.backend = Backend::Closed;
        }
        Ok(matches!(self.backend, Backend::Closed))
    }
    pub(super) fn close(&mut self) -> bool {
        self.waits = Default::default();
        self.live.clear(); // Session owner scan releases the retained heap roots.
        self.ducks = Default::default();
        self.cues = Default::default();
        self.cue_remaining = 0;
        self.pending_terminals = 0;
        self.owner_scan_remaining = 0;
        self.backend.close();
        matches!(self.backend, Backend::Closing(_))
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
