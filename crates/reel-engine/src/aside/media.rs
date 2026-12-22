use super::{AdapterError, HostTicket, SessionVm, observable, stage, text};
use crate::media::{
    MediaBackend, MediaCommand, MediaCompletion, MediaId, MediaPlayback, MediaResult,
};
use crate::{
    Interaction, Session,
    audio::{AudioGroup, AudioLoopRegion, AudioRequest},
};
use aside_vm::executor::{Completion, HostResponse, TaskId, WaitId};
use aside_vm::{Heap, HeapError, RootKind, RootToken, Value, ValueTag};
use reel_ui::stage::NodeId;
use std::{collections::VecDeque, time::Duration};
mod api;
mod ducking;
mod protocol;
mod startup;
pub(super) use api::{describe, documentation};
pub(in crate::aside) use protocol::MediaCapture;

const MISSING_AWAIT: AdapterError = AdapterError::Input("media await binding missing");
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

struct Live {
    id: MediaId,
    root: RootToken,
    target: Option<NodeId>,
    result: Option<MediaCompletion>,
    video: Option<crate::video::VideoRequest>,
    has_frame: bool,
    pending_start: Option<TaskId>,
    latest_position: Duration,
}
#[derive(Default)]
pub(super) struct Media {
    logical: protocol::Restoring,
    backend: Option<Box<dyn MediaBackend>>,
    live: Vec<Live>,
    owner_revision: Option<(u64, u64)>,
    owner_scan_remaining: usize,
    waits: VecDeque<(WaitId, Value)>,
    wait_charge: Option<aside_vm::HeapReservation>,
    cursor: usize,
    last_time: f64,
    position_cursor: usize,
    cues: VecDeque<RootToken>,
    cue_charge: Option<aside_vm::HeapReservation>,
    cue_remaining: usize,
    pending_terminals: usize,
    keys: observable::SchemaKeys,
    ducks: VecDeque<ducking::Duck>,
    duck_charge: Option<aside_vm::HeapReservation>,
}

impl Media {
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
            if live.result.is_some() {
                continue;
            }
            let value = heap.root_value(live.root)?;
            let owner = heap.host_payload(value, Slot::Owner as u32)?;
            if super::scopes::owner_live(heap, owner)
                && live.target.is_none_or(|id| stage.scene.node(id).is_some())
            {
                continue;
            }
            let backend = self.backend.as_mut().expect("live media backend");
            if live.video.is_none() {
                // Preserve a start already accepted before this cancellation.
                startup::observe(heap, value, backend.as_ref(), live.id)?;
            }
            let position = backend
                .position(live.id)
                .ok_or(AdapterError::Input("media transport missing"))?;
            backend.cancel(live.id);
            live.latest_position = position;
            live.result = Some(MediaCompletion {
                result: MediaResult::Cancelled,
                position,
            });
            self.pending_terminals += 1;
        }
        self.owner_scan_remaining = start;
        Ok(start == 0)
    }

    pub(super) fn finish_batch(&mut self, task: TaskId, commit: bool) {
        for live in &mut self.live {
            if live.pending_start != Some(task) {
                continue;
            }
            live.pending_start = None;
            if live.result.is_some() {
                continue;
            }
            let backend = self.backend.as_mut().expect("live media backend");
            if commit {
                backend.commit_audio(live.id);
            } else {
                let position = backend.position(live.id).expect("live media transport");
                backend.cancel(live.id);
                live.result = Some(MediaCompletion {
                    result: MediaResult::Cancelled,
                    position,
                });
                self.pending_terminals += 1;
            }
        }
    }
}
impl Drop for Media {
    fn drop(&mut self) {
        self.close();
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
                .find(|entry| entry.id == id && entry.result.is_none() && entry.video.is_none())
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
    aside_vm::HostPropertyValidator::new("reel.media", 1, readonly);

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
pub(super) fn volume(value: Value) -> Result<f64, AdapterError> {
    let value = stage::number(value)?;
    if value < 0. {
        return Err(AdapterError::Input("audio volume must be nonnegative"));
    }
    Ok(value)
}
fn duration(value: Value) -> Result<std::time::Duration, AdapterError> {
    std::time::Duration::try_from_secs_f64(stage::number(value)?)
        .map_err(|_| AdapterError::Input("audio duration must be finite and nonnegative"))
}
fn pan(value: Value) -> Result<f64, AdapterError> {
    let value = stage::number(value)?;
    if !(-1.0..=1.0).contains(&value) {
        return Err(AdapterError::Input("audio pan must be between -1 and 1"));
    }
    Ok(value)
}

fn rate(value: Value) -> Result<f64, AdapterError> {
    let value = super::stage::number(value)?;
    if !crate::audio::AudioRate::constant(value).is_valid() {
        return Err(AdapterError::Input(
            "audio rate must be finite and between 0.25 and 4",
        ));
    }
    Ok(value)
}
text::word_options! {
    GROUP_CHOICES, group_word -> AudioGroup {
        b"music" => AudioGroup::Music,
        b"voice" => AudioGroup::Voice,
        b"effects" => AudioGroup::Effects,
        b"ui" => AudioGroup::Ui,
    }
}
pub(super) const MASTER_GROUP: &str = "master";

fn group(name: &str) -> Result<AudioGroup, AdapterError> {
    group_word(name.as_bytes()).ok_or(AdapterError::Input(
        "audio group must be music, voice, effects or ui",
    ))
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
        if self.media.backend.is_some() || self.revoked {
            return Err(AdapterError::Input(
                "media backend already installed or session retired",
            ));
        }
        self.media.last_time = self.logical_time();
        self.media.backend = Some(backend);
        Ok(())
    }
    pub fn media_poll_after(&self) -> Option<std::time::Duration> {
        let backend = self.media.backend.as_ref().and_then(|b| b.poll_after());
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
        if let Some(backend) = &mut self.media.backend {
            backend.suspend();
        }
    }
    pub fn resume_media(&mut self) {
        self.media.last_time = self.logical_time();
        if let Some(backend) = &mut self.media.backend {
            backend.resume();
        }
    }
    /// Collect transport progress and request a reactive sampling turn when a
    /// frame, cue, waiter or unpublished terminal result needs delivery.
    pub fn maintain_media(&mut self) -> Result<bool, AdapterError> {
        // An activity must not accept startup after its owner retired while
        // the initial queue was still preparing.
        if !self.media.retire_unowned(self.vm.heap_mut(), &self.stage)? {
            return Ok(true);
        }
        let now = self.logical_time();
        let elapsed = std::time::Duration::from_secs_f64((now - self.media.last_time).max(0.));
        self.media.last_time = now;
        if let Some(backend) = &mut self.media.backend {
            backend.maintain(elapsed);
        }
        let mut changed = false;
        for _ in 0..self.media.live.len().min(64) {
            if self.media.cursor >= self.media.live.len() {
                self.media.cursor = 0;
            }
            let live = &mut self.media.live[self.media.cursor];
            if live.result.is_none() {
                let backend = self
                    .media
                    .backend
                    .as_mut()
                    .ok_or(AdapterError::Input("live media backend missing"))?;
                let object = self.vm.heap().root_value(live.root)?;
                if live.video.is_none() {
                    changed |=
                        startup::observe(self.vm.heap_mut(), object, backend.as_ref(), live.id)?;
                }
                live.latest_position = backend
                    .position(live.id)
                    .ok_or(AdapterError::Input("media transport missing"))?;
                if let Some(target) = live.target
                    && let Some(frame) = backend.take_video_frame(live.id)
                {
                    self.stage.set_video_frame(target, frame)?;
                    live.has_frame = true;
                    changed = true;
                }
                live.result = backend.take_result(live.id);
                self.media.pending_terminals += usize::from(live.result.is_some());
            }
            if let Some(completion) = &live.result {
                live.latest_position = completion.position;
            }
            self.media.cursor += 1;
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
            let (wait, value) = self.media.waits.pop_front().expect("pending media wait");
            if !self.vm.wait_is_pending(wait) {
                continue;
            } else if let Some(result) = response(self.vm.heap(), value)? {
                self.vm.complete(wait, result)?;
                woke = true;
            } else {
                self.media.waits.push_back((wait, value));
            }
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
            publish_position(self.vm.heap_mut(), value, live.latest_position)?;
            if let Some(completion) = &live.result {
                let (message, code) = match &completion.result {
                    MediaResult::Completed => ("Completed", 0),
                    MediaResult::Stopped => ("Stopped", 0),
                    MediaResult::Cancelled => ("media owner retired", 2),
                    MediaResult::Failed(message) => (message.as_str(), 1),
                };
                let heap = self.vm.heap_mut();
                let message = heap.alloc_string(message)?;
                let value = heap.root_value(live.root)?;
                heap.set_host_payload(value, Slot::Result as u32, message)?;
                heap.set_host_payload(value, Slot::Error as u32, Value::int(code))?;
                publish_position(heap, value, completion.position)?;
                // Terminal cursors cannot be overwritten by a later sample.
                heap.set_host_payload(value, Slot::Target as u32, Value::NULL)?;
                heap.set_host_payload(value, Slot::Owner as u32, Value::NULL)?;
                heap.release_root(live.root)?;
                self.media.live.swap_remove(self.media.position_cursor);
                self.media.pending_terminals -= 1;
            } else {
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
            let root = self.media.cues.pop_front().expect("pending media cue");
            let value = self.vm.heap().root_value(root)?;
            if settle_cue(self.vm.heap_mut(), value)? {
                self.vm.heap_mut().release_root(root)?;
                changed = true;
            } else {
                self.media.cues.push_back(root);
            }
            if batch {
                self.media.cue_remaining -= 1;
            }
        }
        Ok(changed)
    }
    fn settle_source_cues(&mut self, source: Value) -> Result<(), AdapterError> {
        for root in &self.media.cues {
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
                .as_ref()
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
        let attack = duration(args[3])?;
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
        let name = text::read_string(self.vm.heap(), args[0], self.read_limit)?;
        let group = if name == MASTER_GROUP {
            None
        } else {
            Some(group(&name)?)
        };
        let duration = duration(args[2])?;
        let result = if args[1].tag() == ValueTag::Null {
            if !duration.is_zero() {
                return Err(AdapterError::Input(
                    "audio group volume duration needs a value",
                ));
            }
            self.media
                .backend
                .as_ref()
                .ok_or("media output is not installed")
                .and_then(|backend| backend.group_volume_target(group))
                .map(Value::float)
                .map_err(str::to_owned)
        } else {
            let value = volume(args[1])?;
            self.media
                .backend
                .as_mut()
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
        let volume = volume(args[2])?;
        let owner = self.activity_owner(ticket.task, args[3])?;
        let group = group(&text::read_string(
            self.vm.heap(),
            args[4],
            self.read_limit,
        )?)?;
        let pan = pan(args[5])?;
        let fade_in = duration(args[6])?;
        let start_position = duration(args[7])?;
        let end_position = audio_end(start_position, args[8])?;
        let loop_region = audio_loop(args[1], args[9], args[10])?;
        let paused = args[11]
            .as_bool()
            .ok_or(AdapterError::Input("paused must be bool"))?;
        let rate = crate::audio::AudioRate::constant(rate(args[12])?);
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
        let request = AudioRequest {
            source: text::read_string(self.vm.heap(), args[0], self.read_limit)?,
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
            MediaPlayback::Audio(crate::audio::AudioPlayback {
                request,
                queue: Vec::new(),
                paused,
                result: None,
            }),
            owner,
            None,
            Value::NULL,
        )
    }

    pub(super) fn play_video(&mut self, ticket: HostTicket) -> Result<(), AdapterError> {
        let args = self.vm.host_arguments(ticket)?;
        let (target, source) = self.stage.video_playback_source(self.vm.heap(), args[0])?;
        let source = text::read_string(self.vm.heap(), source, self.read_limit)?;
        let looping = args[1]
            .as_bool()
            .ok_or(AdapterError::Input("looping must be bool"))?;
        let volume = volume(args[2])?;
        let start_position = duration(args[3])?;
        let end_position = if args[4].tag() == ValueTag::Null {
            None
        } else {
            Some(duration(args[4])?)
        };
        if end_position.is_some_and(|end| end <= start_position) {
            return Err(AdapterError::Input("video end must follow start"));
        }
        let owner = self.activity_owner(ticket.task, args[5])?;
        let paused = args[6]
            .as_bool()
            .ok_or(AdapterError::Input("paused must be bool"))?;
        let request = crate::video::VideoRequest {
            source,
            looping,
            volume,
            start_position,
            end_position,
        };
        self.start_media(
            ticket,
            MediaPlayback::Video(crate::video::VideoPlaybackState {
                position: start_position,
                request,
                paused,
                result: None,
            }),
            owner,
            Some(target),
            args[0],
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
                let source = text::read_string(self.vm.heap(), args[1], self.read_limit)?;
                let start_position = duration(args[2])?;
                let item = crate::audio::AudioQueueItem {
                    source,
                    start_position,
                    end_position: audio_end(start_position, args[3])?,
                    loop_region: audio_loop(args[4], args[5], args[6])?,
                };
                return self.queue_audio(ticket, value, item);
            }
            PlaybackCall::Seek => MediaCommand::Seek(duration(args[1])?),
            PlaybackCall::Volume => MediaCommand::Volume {
                value: volume(args[1])?,
                duration: duration(args[2])?,
            },
            PlaybackCall::Pan => MediaCommand::Pan {
                value: pan(args[1])?,
                duration: duration(args[2])?,
            },
            PlaybackCall::Rate => MediaCommand::Rate {
                value: rate(args[1])?,
                duration: duration(args[2])?,
            },
            PlaybackCall::Stop => {
                let fade = duration(args[1])?;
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
        let backend = self.media.backend.as_mut().expect("live media backend");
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
        super::results::reserve_queue(
            self.vm.heap(),
            &mut self.media.waits,
            &mut self.media.wait_charge,
        )?;
        let wait = ticket.wait_id();
        self.vm.respond(ticket, HostResponse::Pending(wait))?;
        self.media.waits.push_back((wait, value));
        self.issued = None;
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
            let id = MediaId(
                self.vm
                    .heap()
                    .host_payload(value, Slot::Id as u32)?
                    .as_int()
                    .unwrap() as u64,
            );
            if let Err(error) = self.media.backend.as_mut().unwrap().command(id, command) {
                return self.media_error(ticket, &error);
            }
            if seek {
                self.settle_source_cues(value)?;
                let position = self
                    .media
                    .backend
                    .as_ref()
                    .unwrap()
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
            .or_else(|| seconds.as_int().map(|value| value as f64))
            .filter(|value| value.is_finite() && *value >= 0.)
            .ok_or(AdapterError::Input(
                "media position target must be finite and nonnegative",
            ))?;
        let owner = self.activity_owner(ticket.task, Value::NULL)?;
        super::results::reserve_queue(
            self.vm.heap(),
            &mut self.media.cues,
            &mut self.media.cue_charge,
        )?;
        let native = self.natives.media_await.ok_or(MISSING_AWAIT)?;
        let heap = self.vm.heap_mut();
        let fields = heap.alloc_table()?;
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
        self.stage
            .types
            .mark(heap, value, "reel::types::MediaCue")?;
        let root = heap.add_root(self.root_owner, RootKind::Host, value)?;
        if let Err(error) = self.vm.bind_awaitable(value, native) {
            self.vm.heap_mut().release_root(root)?;
            return Err(error.into());
        }
        if settle_cue(self.vm.heap_mut(), value)? {
            self.vm.heap_mut().release_root(root)?;
        } else {
            self.media.cues.push_back(root);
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
        let native = self.natives.media_await.ok_or(MISSING_AWAIT)?;
        let heap = self.vm.heap_mut();
        let position = self.media.keys.record(
            heap,
            &[("position", Value::float(position.as_secs_f64()))],
            &[],
        )?;
        let fields = heap.alloc_table()?;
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
        self.stage.types.mark(heap, value, playback_type)?;
        self.vm.bind_awaitable(value, native)?;
        Ok(value)
    }
    fn start_media(
        &mut self,
        ticket: HostTicket,
        playback: MediaPlayback,
        owner_value: Value,
        target: Option<NodeId>,
        target_value: Value,
    ) -> Result<(), AdapterError> {
        match self.admit_media(ticket.task, playback, owner_value, target, target_value) {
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
        let playback = MediaPlayback::Audio(crate::audio::AudioPlayback {
            request,
            paused: false,
            queue: Vec::new(),
            result: None,
        });
        match self.admit_media(task, playback, owner, None, Value::NULL) {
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
                .any(|live| live.id == id && live.result.is_none())
        {
            self.media
                .backend
                .as_mut()
                .expect("live media backend")
                .command(id, MediaCommand::Stop)
                .map_err(AdapterError::Asset)?;
        }
        Ok(())
    }

    fn admit_media(
        &mut self,
        task: TaskId,
        playback: MediaPlayback,
        owner_value: Value,
        target: Option<NodeId>,
        target_value: Value,
    ) -> Result<Value, AdapterError> {
        self.media
            .live
            .try_reserve(1)
            .map_err(|_| AdapterError::Allocation)?;
        let start = match &playback {
            MediaPlayback::Audio(p) => p.request.start_position,
            MediaPlayback::Video(p) => p.request.start_position,
        };
        let value = self.playback_value(start, owner_value, target_value, Value::NULL)?;
        let root = self
            .vm
            .heap_mut()
            .add_root(self.root_owner, RootKind::Host, value)?;
        let video = match &playback {
            MediaPlayback::Video(p) => Some(p.request.clone()),
            _ => None,
        };
        let admitted = self
            .media
            .backend
            .as_mut()
            .ok_or_else(|| "media output is not installed".to_string())
            .and_then(|backend| {
                if let Some(target) = target {
                    for live in &mut self.media.live {
                        if live.target == Some(target) && live.result.is_none() {
                            backend.command(live.id, MediaCommand::Stop)?;
                            live.target = None;
                        }
                    }
                }
                match playback {
                    MediaPlayback::Audio(p) => backend.play_audio(p.request, p.paused),
                    MediaPlayback::Video(p) => backend.play_video(p.request, p.paused),
                }
            });
        match admitted {
            Ok(id) => {
                self.vm.heap_mut().set_host_payload(
                    value,
                    Slot::Id as u32,
                    Value::int(id.0 as i64),
                )?;
                self.media.live.push(Live {
                    id,
                    root,
                    target,
                    result: None,
                    pending_start: video.is_none().then_some(task),
                    video,
                    has_frame: false,
                    latest_position: start,
                });
                Ok(value)
            }
            Err(error) => {
                self.vm.heap_mut().release_root(root)?;
                Err(AdapterError::Asset(error))
            }
        }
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
    pub fn cleanup_pending(&self) -> bool {
        self.backend.as_ref().is_some_and(|b| b.cleanup_pending())
    }
    pub fn close(&mut self) {
        self.logical = protocol::Restoring::default();
        self.waits = VecDeque::new();
        self.wait_charge = None;
        self.live.clear(); // Session owner scan releases the retained heap roots.
        self.ducks = VecDeque::new();
        self.duck_charge = None;
        self.cues = VecDeque::new();
        self.cue_charge = None;
        self.cue_remaining = 0;
        self.pending_terminals = 0;
        self.owner_scan_remaining = 0;
        if let Some(backend) = &mut self.backend {
            backend.close();
        }
    }
}

fn audio_end(start: Duration, end: Value) -> Result<Option<Duration>, AdapterError> {
    if end.tag() == ValueTag::Null {
        return Ok(None);
    }
    let end = duration(end)?;
    if end <= start {
        return Err(AdapterError::Input("audio end must follow start"));
    }
    Ok(Some(end))
}

fn audio_loop(
    looping: Value,
    start: Value,
    end: Value,
) -> Result<Option<AudioLoopRegion>, AdapterError> {
    let looping = looping
        .as_bool()
        .ok_or(AdapterError::Input("looping must be bool"))?;
    let start = duration(start)?;
    let end = if end.tag() == ValueTag::Null {
        None
    } else {
        Some(duration(end)?)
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
