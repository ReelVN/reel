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
    posters: Vec<Poster>,
    poster_cursor: usize,
    position_cursor: usize,
    cues: VecDeque<RootToken>,
    cue_charge: Option<aside_vm::HeapReservation>,
    cue_remaining: usize,
    pending_terminals: usize,
    keys: observable::SchemaKeys,
    ducks: VecDeque<ducking::Duck>,
    duck_charge: Option<aside_vm::HeapReservation>,
}

struct Poster {
    saved: SavedPoster,
    pending: Option<MediaId>,
}
#[derive(serde::Serialize, serde::Deserialize)]
struct SavedPoster {
    target: NodeId,
    playback: crate::video::VideoPlaybackState,
}

#[derive(serde::Serialize, serde::Deserialize)]
struct SavedMedia {
    root: RootToken,
    pending_start: Option<TaskId>,
    target: Option<NodeId>,
    playback: Option<MediaPlayback>,
    result: Option<MediaCompletion>,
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
    pub(super) fn snapshot_records(
        &self,
    ) -> Result<super::snapshot::RecordStream<'_>, AdapterError> {
        use super::snapshot::{Part, Record};
        // Sample transport state before the incremental VM capture. Native audio
        // continues playing while the remaining immutable session is serialized.
        let captured = self
            .live
            .iter()
            .map(|entry| {
                let playback = if entry.result.is_some() {
                    None
                } else {
                    Some(
                        self.backend
                            .as_ref()
                            .ok_or(AdapterError::Input("media backend missing"))?
                            .snapshot(entry.id)
                            .map_err(aside_vm::snapshot::SnapshotError::Invalid)?,
                    )
                };
                Ok(SavedMedia {
                    root: entry.root,
                    pending_start: entry.pending_start,
                    target: entry.target,
                    playback,
                    result: entry.result.clone(),
                })
            })
            .collect::<Result<Vec<_>, AdapterError>>()?;
        Ok(Box::new(
            captured
                .into_iter()
                .map(|entry| Record::new(Part::Media, &entry))
                .chain(
                    self.cues
                        .iter()
                        .map(|root| Record::new(Part::MediaCue, root)),
                )
                .chain(self.live.iter().filter_map(|live| {
                    let completion = live.result.as_ref()?;
                    let target = live.target?;
                    let request = live.video.as_ref()?;
                    (live.has_frame
                        && matches!(
                            completion.result,
                            MediaResult::Completed | MediaResult::Stopped
                        ))
                    .then(|| {
                        Record::new(
                            Part::VideoPoster,
                            &SavedPoster {
                                target,
                                playback: crate::video::VideoPlaybackState {
                                    request: request.clone(),
                                    position: completion.position,
                                    paused: true,
                                    result: Some(completion.result.clone()),
                                },
                            },
                        )
                    })
                }))
                .chain(
                    self.posters
                        .iter()
                        .filter(|p| !self.live.iter().any(|l| l.target == Some(p.saved.target)))
                        .map(|p| Record::new(Part::VideoPoster, &p.saved)),
                )
                .chain(
                    self.waits
                        .iter()
                        .map(|wait| Record::new(Part::MediaWait, wait)),
                )
                .chain(self.ducks.iter().map(ducking::Duck::snapshot_record)),
        ))
    }
    pub(super) fn restore_record(
        &mut self,
        record: &super::snapshot::Record,
        map: &aside_vm::snapshot::SnapshotMap,
        heap: &mut Heap,
    ) -> Result<(), AdapterError> {
        if matches!(record.part, super::snapshot::Part::AudioDuck) {
            let voice = heap.root_value(map.root(record.read()?)?)?;
            return self.restore_duck(heap, voice);
        }
        if matches!(record.part, super::snapshot::Part::MediaCue) {
            super::results::reserve_queue(heap, &mut self.cues, &mut self.cue_charge)?;
            self.cues.push_back(map.root(record.read()?)?);
            self.cue_remaining = self.cues.len();
            return Ok(());
        }
        if matches!(record.part, super::snapshot::Part::MediaWait) {
            let (wait, value): (WaitId, Value) = record.read()?;
            super::results::reserve_queue(heap, &mut self.waits, &mut self.wait_charge)?;
            self.waits.push_back((map.wait(wait)?, map.value(value)?));
            return Ok(());
        }
        if matches!(record.part, super::snapshot::Part::VideoPoster) {
            let saved: SavedPoster = record.read()?;
            let id = self
                .backend
                .as_mut()
                .ok_or(AdapterError::Input("restoring video requires a backend"))?
                .restore_video(saved.playback.clone())
                .map_err(aside_vm::snapshot::SnapshotError::Invalid)?;
            self.posters.push(Poster {
                saved,
                pending: Some(id),
            });
            return Ok(());
        }
        let mut saved: SavedMedia = record.read()?;
        let root = map.root(saved.root)?;
        let pending_start = saved.pending_start.map(|task| map.task(task)).transpose()?;
        let mut id = MediaId(0);
        let mut video = None;
        if let Some(playback) = saved.playback {
            match playback {
                MediaPlayback::Audio(mut playback) => {
                    saved.result = playback.result.map(|result| MediaCompletion {
                        result,
                        position: playback.request.start_position,
                    });
                    if saved.result.is_none() {
                        playback.request.fade_in = std::time::Duration::ZERO;
                        let backend = self
                            .backend
                            .as_mut()
                            .ok_or(AdapterError::Input("restoring media requires a backend"))?;
                        id = backend
                            .play_audio(playback.request, playback.paused)
                            .map_err(aside_vm::snapshot::SnapshotError::Invalid)?;
                        for item in playback.queue {
                            backend
                                .queue_audio(id, item)
                                .map_err(aside_vm::snapshot::SnapshotError::Invalid)?;
                        }
                        if pending_start.is_none() {
                            backend.commit_audio(id);
                        }
                    }
                }
                MediaPlayback::Video(playback) => {
                    video = Some(playback.request.clone());
                    id = self
                        .backend
                        .as_mut()
                        .ok_or(AdapterError::Input("restoring media requires a backend"))?
                        .restore_video(playback)
                        .map_err(aside_vm::snapshot::SnapshotError::Invalid)?;
                }
            }
        }
        heap.set_host_payload(
            heap.root_value(root)?,
            Slot::Id as u32,
            Value::int(id.0 as i64),
        )?;
        let latest_position = match &saved.result {
            Some(completion) => completion.position,
            None => self
                .backend
                .as_ref()
                .unwrap()
                .position(id)
                .ok_or(AdapterError::Input("restored media transport missing"))?,
        };
        self.pending_terminals += usize::from(saved.result.is_some());
        self.live.push(Live {
            id,
            root,
            target: saved.target,
            result: saved.result,
            video,
            has_frame: false,
            pending_start,
            latest_position,
        });
        Ok(())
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
        for _ in 0..self.media.posters.len().min(64) {
            if self.media.poster_cursor >= self.media.posters.len() {
                self.media.poster_cursor = 0;
            }
            let poster = &mut self.media.posters[self.media.poster_cursor];
            if self.stage.scene.node(poster.saved.target).is_none() {
                if let Some(id) = poster.pending {
                    self.media.backend.as_mut().unwrap().cancel(id);
                }
                self.media.posters.swap_remove(self.media.poster_cursor);
                continue;
            }
            if let Some(id) = poster.pending {
                let backend = self.media.backend.as_mut().unwrap();
                if let Some(frame) = backend.take_video_frame(id) {
                    self.stage.set_video_frame(poster.saved.target, frame)?;
                    changed = true;
                }
                if let Some(completion) = backend.take_result(id) {
                    poster.pending = None;
                    if let MediaResult::Failed(error) = completion.result {
                        return Err(aside_vm::snapshot::SnapshotError::Invalid(error).into());
                    }
                }
            }
            self.media.poster_cursor += 1;
        }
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
                if live.has_frame
                    && matches!(
                        completion.result,
                        MediaResult::Completed | MediaResult::Stopped
                    )
                    && let (Some(target), Some(request)) = (live.target, live.video.as_ref())
                {
                    let saved = SavedPoster {
                        target,
                        playback: crate::video::VideoPlaybackState {
                            request: request.clone(),
                            position: completion.position,
                            paused: true,
                            result: Some(completion.result.clone()),
                        },
                    };
                    if let Some(poster) = self
                        .media
                        .posters
                        .iter_mut()
                        .find(|p| p.saved.target == target)
                    {
                        poster.saved = saved;
                    } else {
                        self.media.posters.push(Poster {
                            saved,
                            pending: None,
                        });
                    }
                }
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
    pub(super) fn dispatch_media(
        &mut self,
        session: &Session,
        ticket: HostTicket,
        symbol: &str,
    ) -> Result<(), AdapterError> {
        if symbol == "reel::playback::position" {
            let value = self.vm.host_arguments(ticket)?[0];
            if !is_media(self.vm.heap(), value) {
                return Err(AdapterError::Input("expected media activity"));
            }
            let record = self.vm.heap().host_payload(value, Slot::Position as u32)?;
            self.vm.heap_mut().observe_read(record, Some(0))?;
            let position = position(self.vm.heap(), value)?;
            self.vm.respond(ticket, HostResponse::Ready(position))?;
            self.issued = None;
            return Ok(());
        }
        let args = self.vm.host_arguments(ticket)?;
        if symbol == "reel::audio::duck" {
            let target = args[0];
            let voice = args[1];
            let gain = args[2];
            let attack = duration(args[3])?;
            let release = args[4];
            let heap = self.vm.heap_mut();
            let link = heap.alloc_tuple(&[target, gain, release])?;
            if !self.media.apply_duck(heap, voice, link, attack)? {
                self.media_error(ticket, "audio duck requires two live audio playbacks")?;
            } else {
                self.vm
                    .heap_mut()
                    .set_host_payload(voice, Slot::Duck as u32, link)?;
                self.vm.respond(ticket, HostResponse::Ready(target))?;
            }
        } else if symbol == "reel::audio::group_volume" {
            let name = text::read_string(self.vm.heap(), args[0], self.read_limit)?;
            let group = if name == MASTER_GROUP {
                None
            } else {
                Some(group(&name)?)
            };
            let value = volume(args[1])?;
            let duration = duration(args[2])?;
            let result = self
                .media
                .backend
                .as_mut()
                .ok_or_else(|| "media output is not installed".to_string())
                .and_then(|backend| backend.group_volume(group, value, duration));
            match result {
                Ok(()) => self.vm.respond(ticket, HostResponse::Ready(Value::NULL))?,
                Err(error) => self.media_error(ticket, &error)?,
            }
        } else if symbol == "reel::audio::play" {
            let volume = volume(args[2])?;
            let owner = if args[3].tag() == ValueTag::Null {
                self.default_activity_owner(ticket.task)?
            } else {
                args[3]
            };
            super::scopes::validate_owner(self.vm.heap(), &self.stage, owner)?;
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
                self.media_error(ticket, "audio skip omit requires group voice")?;
                self.issued = None;
                return Ok(());
            }
            let omit = omit
                && session.skipping_effects().is_some()
                && matches!(&session.reading_data.active, Some(Interaction::Dialogue(_)));
            if omit {
                if self.vm.heap().info(args[0])?.kind != aside_vm::ObjectKind::String {
                    return Err(AdapterError::Input("expected immutable string"));
                }
                let stopped = self.vm.heap_mut().alloc_string("Stopped")?;
                let value =
                    self.playback_value(start_position, Value::NULL, Value::NULL, stopped)?;
                self.vm.respond(ticket, HostResponse::Ready(value))?;
            } else {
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
                )?;
            }
        } else if symbol == "reel::video::play" {
            let target = self.stage.video_id(self.vm.heap(), args[0])?;
            let fields = self.vm.heap().host_fields(args[0])?;
            let source = text::read_string(
                self.vm.heap(),
                self.vm.heap().table_entry(fields, 0)?.1,
                self.read_limit,
            )?;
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
            let owner = if args[5].tag() == ValueTag::Null {
                self.default_activity_owner(ticket.task)?
            } else {
                args[5]
            };
            super::scopes::validate_owner(self.vm.heap(), &self.stage, owner)?;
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
            )?;
        } else {
            let value = args[0];
            if !(is_media(self.vm.heap(), value)
                || symbol == "reel::audio::await" && is_cue(self.vm.heap(), value))
            {
                return Err(AdapterError::Input("expected media activity"));
            }
            if symbol == "reel::playback::started" {
                startup::validate(self, value)?;
                self.start_media_cue(ticket, value, Value::float(0.), true)?;
            } else if symbol == "reel::playback::at" {
                self.start_media_cue(ticket, value, args[1], false)?;
            } else if symbol == "reel::audio::queue" {
                let source = text::read_string(self.vm.heap(), args[1], self.read_limit)?;
                let start_position = duration(args[2])?;
                let end_position = audio_end(start_position, args[3])?;
                let loop_region = audio_loop(args[4], args[5], args[6])?;
                let result =
                    if response(self.vm.heap(), value)?.is_some() {
                        Err("audio has ended".to_string())
                    } else {
                        let id = MediaId(
                            self.vm
                                .heap()
                                .host_payload(value, Slot::Id as u32)?
                                .as_int()
                                .unwrap() as u64,
                        );
                        if self.media.live.iter().any(|live| {
                            live.id == id && live.video.is_none() && live.result.is_none()
                        }) {
                            self.media.backend.as_mut().unwrap().queue_audio(
                                id,
                                crate::audio::AudioQueueItem {
                                    source,
                                    start_position,
                                    end_position,
                                    loop_region,
                                },
                            )
                        } else {
                            Err("queue requires a live audio activity".to_string())
                        }
                    };
                match result {
                    Ok(()) => self.vm.respond(ticket, HostResponse::Ready(Value::NULL))?,
                    Err(error) => self.media_error(ticket, &error)?,
                }
            } else if symbol == "reel::audio::await" {
                if let Some(result) = response(self.vm.heap(), value)? {
                    match result {
                        Completion::Ready(value) => {
                            self.vm.respond(ticket, HostResponse::Ready(value))?
                        }
                        Completion::Error(error) => {
                            self.vm.respond(ticket, HostResponse::Error(error))?
                        }
                        _ => unreachable!(),
                    }
                } else {
                    super::results::reserve_queue(
                        self.vm.heap(),
                        &mut self.media.waits,
                        &mut self.media.wait_charge,
                    )?;
                    let wait = ticket.wait_id();
                    self.vm.respond(ticket, HostResponse::Pending(wait))?;
                    self.media.waits.push_back((wait, value));
                }
            } else {
                let command = match symbol {
                    "reel::playback::seek" => MediaCommand::Seek(duration(args[1])?),
                    "reel::activity::stop" => MediaCommand::Stop,
                    "reel::activity::pause" => MediaCommand::Pause,
                    "reel::activity::resume" => MediaCommand::Resume,
                    "reel::activity::finish" => MediaCommand::Finish,
                    "reel::audio::volume" => MediaCommand::Volume {
                        value: volume(args[1])?,
                        duration: duration(args[2])?,
                    },
                    "reel::audio::pan" => MediaCommand::Pan {
                        value: pan(args[1])?,
                        duration: duration(args[2])?,
                    },
                    "reel::audio::rate" => MediaCommand::Rate {
                        value: rate(args[1])?,
                        duration: duration(args[2])?,
                    },
                    "reel::audio::stop" => MediaCommand::FadeOut(duration(args[1])?),
                    _ => {
                        return Err(AdapterError::Input(
                            "audio has no forced endpoint; use stop",
                        ));
                    }
                };
                if response(self.vm.heap(), value)?.is_none() {
                    let id = MediaId(
                        self.vm
                            .heap()
                            .host_payload(value, Slot::Id as u32)?
                            .as_int()
                            .unwrap() as u64,
                    );
                    if let Err(error) = self.media.backend.as_mut().unwrap().command(id, command) {
                        self.media_error(ticket, &error)?;
                        self.issued = None;
                        return Ok(());
                    }
                    if symbol == "reel::playback::seek" {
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
                let result = if symbol == "reel::playback::seek" {
                    Value::NULL
                } else {
                    value
                };
                self.vm.respond(ticket, HostResponse::Ready(result))?;
            }
        }
        self.issued = None;
        Ok(())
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
        let owner = self.default_activity_owner(ticket.task)?;
        super::scopes::validate_owner(self.vm.heap(), &self.stage, owner)?;
        super::results::reserve_queue(
            self.vm.heap(),
            &mut self.media.cues,
            &mut self.media.cue_charge,
        )?;
        let native = self
            .vm
            .program()
            .package()
            .natives
            .iter()
            .position(|native| {
                self.vm.program().package().symbols[native.symbol.index()] == "reel::audio::await"
            })
            .ok_or(AdapterError::Input("media await binding missing"))?;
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
        if let Err(error) = self
            .vm
            .bind_awaitable(value, aside_vm::bytecode::NativeId(native as u32))
        {
            self.vm.heap_mut().release_root(root)?;
            return Err(error.into());
        }
        if settle_cue(self.vm.heap_mut(), value)? {
            self.vm.heap_mut().release_root(root)?;
        } else {
            self.media.cues.push_back(root);
        }
        self.vm.respond(ticket, HostResponse::Ready(value))?;
        Ok(())
    }
    fn playback_value(
        &mut self,
        position: Duration,
        owner_value: Value,
        target_value: Value,
        result: Value,
    ) -> Result<Value, AdapterError> {
        let native = self
            .vm
            .program()
            .package()
            .natives
            .iter()
            .position(|n| {
                self.vm.program().package().symbols[n.symbol.index()] == "reel::audio::await"
            })
            .ok_or(AdapterError::Input("media await binding missing"))?;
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
        self.stage
            .types
            .mark(heap, value, "reel::types::Playback")?;
        self.vm
            .bind_awaitable(value, aside_vm::bytecode::NativeId(native as u32))?;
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
            Ok(value) => self.vm.respond(ticket, HostResponse::Ready(value))?,
            Err(AdapterError::Asset(error)) => self.media_error(ticket, &error)?,
            Err(error) => return Err(error),
        }
        Ok(())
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
                    for poster in &mut self.media.posters {
                        if poster.saved.target == target
                            && let Some(id) = poster.pending.take()
                        {
                            backend.cancel(id);
                        }
                    }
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
        self.vm.respond(
            ticket,
            HostResponse::Error(aside_vm::NewFault {
                value,
                code: aside_vm::FaultCode::core(super::FaultKind::InvalidState),
                cause: None,
            }),
        )?;
        Ok(())
    }
}
impl Media {
    pub fn active(&self) -> bool {
        !self.live.is_empty() || self.posters.iter().any(|poster| poster.pending.is_some())
    }
    pub fn cleanup_pending(&self) -> bool {
        self.backend.as_ref().is_some_and(|b| b.cleanup_pending())
    }
    pub fn close(&mut self) {
        self.logical = protocol::Restoring::default();
        self.posters.clear();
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
