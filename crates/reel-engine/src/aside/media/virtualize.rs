//! Virtualized media admission during past story replay.
//!
//! Tracks started while replaying past interactions are recorded here without
//! opening or decoding real backend streams. Only tracks that survive to the
//! target interaction are materialized once onto `MediaOutput`.
use super::*;
use crate::audio::AudioQueueItem;

pub(super) fn is_virtual(id: MediaId) -> bool {
    (id.0 as i64) < 0
}

pub(super) enum VirtualKind {
    Audio {
        request: AudioRequest,
        continuous: Option<String>,
        queue: Vec<AudioQueueItem>,
        pending_start: Option<TaskId>,
    },
    Video {
        request: VideoRequest,
        target: NodeId,
        cover: bool,
        resume: bool,
    },
}

pub(super) struct VirtualLive {
    pub(super) id: MediaId,
    pub(super) root: RootToken,
    pub(super) latest_position: Duration,
    pub(super) playback: Option<u64>,
    pub(super) one_shot: bool,
    pub(super) kind: VirtualKind,
    pub(super) paused: bool,
    pub(super) seek: Option<Duration>,
    pub(super) volume: Option<(f64, Duration)>,
    pub(super) pan: Option<(f64, Duration)>,
    pub(super) rate: Option<(ContentRate, Duration)>,
    pub(super) ended: Option<MediaCompletion>,
    pub(super) poster: Option<NodeId>,
}

impl VirtualLive {
    pub(super) fn ended(&self) -> bool {
        self.ended.is_some()
    }

    pub(super) fn is_audio(&self) -> bool {
        matches!(self.kind, VirtualKind::Audio { .. })
    }

    pub(super) fn target(&self) -> Option<NodeId> {
        match &self.kind {
            VirtualKind::Video { target, .. } if !self.ended() => Some(*target),
            _ => self.poster,
        }
    }

    pub(super) fn finish(&mut self, completion: MediaCompletion) {
        self.poster = match self.kind {
            VirtualKind::Video {
                target,
                cover: true,
                ..
            } => Some(target),
            _ => None,
        };
        self.latest_position = completion.position;
        self.ended = Some(completion);
    }

    pub(super) fn detach_poster(&mut self) {
        self.poster = None;
    }
}

#[derive(Default)]
pub(super) struct VirtualMedia {
    pub(super) entries: Vec<VirtualLive>,
    next_seq: u64,
}

impl VirtualMedia {
    pub(super) fn is_empty(&self) -> bool {
        self.entries.is_empty()
    }

    pub(super) fn clear(&mut self) {
        self.entries.clear();
        self.next_seq = 0;
    }

    fn alloc_id(&mut self) -> Result<MediaId, AdapterError> {
        self.next_seq = self
            .next_seq
            .checked_add(1)
            .ok_or(AdapterError::Input("virtual media identity exhausted"))?;
        let signed = -(self.next_seq as i64);
        if Value::try_int(signed).is_none() {
            return Err(AdapterError::Input("virtual media identity exhausted"));
        }
        Ok(MediaId(signed as u64))
    }

    pub(super) fn find(&self, id: MediaId) -> Option<&VirtualLive> {
        self.entries.iter().find(|entry| entry.id == id)
    }

    pub(super) fn find_mut(&mut self, id: MediaId) -> Option<&mut VirtualLive> {
        self.entries.iter_mut().find(|entry| entry.id == id)
    }

    pub(super) fn has_live_audio(&self, id: MediaId) -> bool {
        self.entries
            .iter()
            .any(|entry| entry.id == id && !entry.ended() && entry.is_audio())
    }
}

impl Media {
    pub(super) fn start_virtual(
        &mut self,
        devices: &mut MediaOutput,
        heap: &mut Heap,
        task: TaskId,
        spec: LiveSpec,
        request: StartRequest,
        paused: bool,
    ) -> Result<(), AdapterError> {
        if devices.is_none() {
            return Err(AdapterError::Asset("media output is not installed".into()));
        }
        self.virtual_live
            .entries
            .try_reserve(1)
            .map_err(|_| AdapterError::Allocation)?;
        let id = self.virtual_live.alloc_id()?;
        let root = heap.add_root(spec.owner, RootKind::Host, spec.value)?;
        if let Err(error) =
            heap.set_host_payload(spec.value, Slot::Id as u32, Value::int(id.0 as i64))
        {
            heap.release_root(root)?;
            return Err(error.into());
        }
        let kind = match request {
            StartRequest::Audio(request, continuous) => VirtualKind::Audio {
                request,
                continuous,
                queue: Vec::new(),
                pending_start: Some(task),
            },
            StartRequest::Video {
                request,
                target,
                cover,
                ..
            } => {
                if let Err(error) = self.replace_video_target(devices, heap, target) {
                    heap.release_root(root)?;
                    return Err(error);
                }
                VirtualKind::Video {
                    request,
                    target,
                    cover,
                    resume: !paused,
                }
            }
        };
        self.virtual_live.entries.push(VirtualLive {
            id,
            root,
            latest_position: spec.latest_position,
            playback: spec.playback,
            one_shot: spec.one_shot,
            kind,
            paused,
            seek: None,
            volume: None,
            pan: None,
            rate: None,
            ended: None,
            poster: None,
        });
        Ok(())
    }

    /// Retire any existing live or virtual video targeting `target`.
    pub(super) fn replace_video_target(
        &mut self,
        devices: &mut MediaOutput,
        heap: &mut Heap,
        target: NodeId,
    ) -> Result<(), AdapterError> {
        if let Some(backend) = devices.as_deref_mut() {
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
        }
        for v in self
            .virtual_live
            .entries
            .iter_mut()
            .filter(|v| v.target() == Some(target))
        {
            if !v.ended() {
                v.finish(MediaCompletion::new(MediaResult::Stopped, v.latest_position));
                self.pending_terminals += 1;
            }
            v.detach_poster();
            let value = heap.root_value(v.root)?;
            heap.set_host_payload(value, Slot::Target as u32, Value::NULL)?;
        }
        Ok(())
    }

    pub(super) fn queue_virtual_audio(
        &mut self,
        backend: &dyn MediaBackend,
        id: MediaId,
        item: AudioQueueItem,
    ) -> Result<(), String> {
        let Some(entry) = self.virtual_live.find_mut(id) else {
            return Err("media transport missing".into());
        };
        if entry.ended() {
            return Err("audio has ended".into());
        }
        match &mut entry.kind {
            VirtualKind::Audio { queue, .. } => {
                backend.check_audio_queue(queue.len())?;
                queue.try_reserve(1).map_err(|e| e.to_string())?;
                queue.push(item);
                Ok(())
            }
            VirtualKind::Video { .. } => Err("queue requires a live audio activity".into()),
        }
    }

    pub(super) fn command_virtual(
        &mut self,
        devices: &mut MediaOutput,
        id: MediaId,
        command: MediaCommand,
    ) -> Result<Option<Duration>, String> {
        let Some(entry) = self.virtual_live.find_mut(id) else {
            return Err("media transport missing".into());
        };
        if entry.ended() {
            return Ok(None);
        }
        let mut seek_pos = None;
        let mut ended = false;
        match command {
            MediaCommand::Pause => {
                entry.paused = true;
                if let VirtualKind::Video { resume, .. } = &mut entry.kind {
                    *resume = false;
                }
            }
            MediaCommand::Resume => {
                entry.paused = false;
                if let VirtualKind::Video { resume, .. } = &mut entry.kind {
                    *resume = true;
                }
            }
            MediaCommand::Seek(target) => {
                entry.latest_position = target;
                entry.seek = Some(target);
                seek_pos = Some(target);
            }
            MediaCommand::Volume { value, duration } => {
                entry.volume = Some((value, duration));
            }
            MediaCommand::Pan { value, duration } => {
                entry.pan = Some((value, duration));
            }
            MediaCommand::Rate { value, duration } => {
                if let VirtualKind::Video { request, .. } = &mut entry.kind {
                    request.set_rate(value, duration).map_err(str::to_owned)?;
                }
                entry.rate = Some((value, duration));
            }
            MediaCommand::Stop | MediaCommand::FadeOut(_) => {
                entry.finish(MediaCompletion::new(
                    MediaResult::Stopped,
                    entry.latest_position,
                ));
                self.pending_terminals += 1;
                ended = true;
            }
            MediaCommand::Finish => match &entry.kind {
                VirtualKind::Video { request, .. } if !request.looping => {
                    let pos = request.end_position.unwrap_or(entry.latest_position);
                    entry.finish(MediaCompletion::new(MediaResult::Completed, pos));
                    self.pending_terminals += 1;
                    ended = true;
                }
                _ => return Err("media cannot finish".into()),
            },
        }
        if ended {
            let _ = self.retire_ducks(devices);
        }
        Ok(seek_pos)
    }

    pub(super) fn consumed_virtual(
        &mut self,
        id: MediaId,
        result: MediaResult,
    ) -> bool {
        let Some(entry) = self.virtual_live.find_mut(id) else {
            return false;
        };
        if !entry.ended() {
            entry.finish(MediaCompletion::new(result, entry.latest_position));
            self.pending_terminals += 1;
        }
        true
    }

    pub(super) fn retire_unowned_virtual(
        &mut self,
        heap: &Heap,
        stage: &stage::StageBinding,
    ) -> Result<(), AdapterError> {
        for v in &mut self.virtual_live.entries {
            let lost_target = v
                .target()
                .is_some_and(|id| stage.scene.node(id).is_none());
            if v.ended() {
                if lost_target {
                    v.detach_poster();
                }
                continue;
            }
            let value = heap.root_value(v.root)?;
            let owner = heap.host_payload(value, Slot::Owner as u32)?;
            if !lost_target && super::super::scopes::owner_live(heap, owner) {
                continue;
            }
            v.finish(MediaCompletion::new(
                MediaResult::Cancelled,
                v.latest_position,
            ));
            if lost_target {
                v.detach_poster();
            }
            self.pending_terminals += 1;
        }
        Ok(())
    }

    pub(super) fn finish_virtual_batch(&mut self, task: TaskId, commit: bool) {
        for v in &mut self.virtual_live.entries {
            let VirtualKind::Audio { pending_start, .. } = &mut v.kind else {
                continue;
            };
            if *pending_start != Some(task) {
                continue;
            }
            *pending_start = None;
            if !commit && !v.ended() {
                v.finish(MediaCompletion::new(
                    MediaResult::Cancelled,
                    v.latest_position,
                ));
                self.pending_terminals += 1;
            }
        }
    }

    pub(super) fn replay_past_virtual(&mut self, positions: &[MediaPosition]) {
        for v in &mut self.virtual_live.entries {
            if v.ended() {
                continue;
            }
            if !v.one_shot || positions.iter().any(|p| Some(p.playback) == v.playback) {
                continue;
            }
            v.finish(MediaCompletion::new(
                MediaResult::Completed,
                v.latest_position,
            ));
            self.pending_terminals += 1;
        }
    }

    pub(super) fn sample_ended_virtual(&mut self, heap: &mut Heap) -> Result<(), AdapterError> {
        let mut index = 0;
        while index < self.virtual_live.entries.len() {
            if let Some(completion) = &self.virtual_live.entries[index].ended {
                let value = heap.root_value(self.virtual_live.entries[index].root)?;
                complete_value(heap, value, &completion.result, completion.position)?;
                let removed = self.virtual_live.entries.swap_remove(index);
                heap.release_root(removed.root)?;
                self.pending_terminals -= 1;
            } else {
                index += 1;
            }
        }
        Ok(())
    }

    /// Materialize surviving virtual tracks once onto `MediaBackend` at target.
    pub(super) fn materialize_virtual(
        &mut self,
        devices: &mut MediaOutput,
        heap: &mut Heap,
        positions: &[MediaPosition],
        rollback: bool,
    ) -> Result<(), AdapterError> {
        if self.virtual_live.is_empty() {
            return Ok(());
        }
        self.live
            .try_reserve(self.virtual_live.entries.len())
            .map_err(|_| AdapterError::Allocation)?;
        let entries = std::mem::take(&mut self.virtual_live.entries);
        let mut materialized_targets = Vec::new();
        for mut v in entries {
            if let Some(completion) = v.ended {
                // Keep ended virtual tracks in `virtual_live` until sampled, or
                // complete them now if they still need publication.
                v.ended = Some(completion);
                self.virtual_live.entries.push(v);
                continue;
            }
            // For non-rollback loads, an audio track absent from `save.positions`
            // would be immediately retired by `replay_input`. End it virtually so
            // it is never opened on the backend.
            if !rollback
                && v.is_audio()
                && !positions.iter().any(|p| Some(p.playback) == v.playback)
            {
                v.finish(MediaCompletion::new(
                    MediaResult::Completed,
                    v.latest_position,
                ));
                self.pending_terminals += 1;
                self.virtual_live.entries.push(v);
                continue;
            }
            let backend = devices
                .as_deref_mut()
                .ok_or_else(|| AdapterError::Asset("media output is not installed".into()))?;
            let (real_id, transport) = match v.kind {
                VirtualKind::Audio {
                    request,
                    continuous,
                    queue,
                    pending_start,
                } => {
                    let real_id = backend
                        .play_audio(request, v.paused)
                        .map_err(AdapterError::Asset)?;
                    for item in queue {
                        if let Err(error) = backend.queue_audio(real_id, item) {
                            let _ = backend.retire(real_id, MediaRetirement::Cancelled);
                            return Err(AdapterError::Asset(error));
                        }
                    }
                    (
                        real_id,
                        Transport::Audio {
                            pending_start,
                            continuous,
                        },
                    )
                }
                VirtualKind::Video {
                    request,
                    target,
                    cover,
                    resume,
                } => {
                    let real_id = backend
                        .play_video(request, true)
                        .map_err(AdapterError::Asset)?;
                    backend.hold_video(real_id, true);
                    (
                        real_id,
                        Transport::Video {
                            target,
                            has_frame: cover,
                            resume,
                        },
                    )
                }
            };
            // Replay coalesced commands onto the newly opened backend transport.
            let mut apply = |cmd: MediaCommand| -> Result<(), AdapterError> {
                if let Err(error) = backend.command(real_id, cmd) {
                    let _ = backend.retire(real_id, MediaRetirement::Cancelled);
                    return Err(AdapterError::Asset(error));
                }
                Ok(())
            };
            if let Some(pos) = v.seek {
                apply(MediaCommand::Seek(pos))?;
            }
            if let Some((value, duration)) = v.volume {
                apply(MediaCommand::Volume { value, duration })?;
            }
            if let Some((value, duration)) = v.pan {
                apply(MediaCommand::Pan { value, duration })?;
            }
            if let Some((value, duration)) = v.rate {
                apply(MediaCommand::Rate { value, duration })?;
            }
            let object = heap.root_value(v.root)?;
            if let Err(error) =
                heap.set_host_payload(object, Slot::Id as u32, Value::int(real_id.0 as i64))
            {
                let _ = backend.retire(real_id, MediaRetirement::Cancelled);
                return Err(error.into());
            }
            let mut had_duck_target = false;
            for duck in self.ducks.iter_mut() {
                if duck.target() == v.id {
                    had_duck_target = true;
                }
                duck.transfer(v.id, real_id);
            }
            if had_duck_target {
                materialized_targets.push(real_id);
            }
            self.live.push(Live {
                id: real_id,
                root: v.root,
                latest_position: v.latest_position,
                transport,
                playback: v.playback,
                one_shot: v.one_shot,
            });
        }
        self.retire_ducks(devices)?;
        for target in materialized_targets {
            if self.duck_target_live(target) {
                self.reapply_duck_target(devices, target)?;
            }
        }
        Ok(())
    }
}
