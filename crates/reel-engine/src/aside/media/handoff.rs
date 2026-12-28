//! Held transports share the device with the accepted scene until presentation.
use super::*;
use std::mem::swap;

#[derive(Clone, Debug, serde::Serialize, serde::Deserialize)]
pub(in crate::aside) struct MediaPosition {
    pub(in crate::aside) source: String,
    position: Duration,
    segment: u64,
    playback: u64,
}

impl Live {
    pub(super) fn collect_draft(&mut self, backend: &mut dyn MediaBackend) -> Result<bool, AdapterError> {
        let Some(done) = backend.take_result(self.id) else {
            return Ok(false);
        };
        if let MediaResult::Failed(message) = done.result {
            return Err(AdapterError::Asset(message));
        }
        self.finish(done);
        Ok(true)
    }
}

impl Media {
    /// Awaiting a completed transport during replay must not start its sound again.
    pub(in crate::aside) fn consumed(
        &mut self,
        devices: &mut MediaOutput,
        heap: &mut Heap,
        value: Value,
        response: &HostResponse<'_>,
    ) -> Result<(), AdapterError> {
        if is_cue(heap, value) {
            let (result, error) = match response {
                HostResponse::Ready(result) => (*result, 0),
                HostResponse::Error(e) if e.code.kind == crate::aside::FaultKind::Cancelled => {
                    (e.value, 2)
                }
                HostResponse::Error(e) => (e.value, 1),
                _ => unreachable!(),
            };
            let source = heap.host_payload(value, Slot::Id as u32)?;
            if result.as_bool() == Some(true)
                && startup::is_start_cue(heap, value)
                && source.tag() != ValueTag::Null
            {
                heap.set_host_payload(source, Slot::Started as u32, result)?;
            }
            finish_cue(heap, value, result, Value::int(error))?;
            return Ok(());
        }
        if !is_media(heap, value)
            || heap.host_payload(value, Slot::Result as u32)?.tag() != ValueTag::Null
        {
            return Ok(());
        }
        let id = playback_id(heap, value)?;
        let Some(live) = self.live.iter_mut().find(|l| l.id == id) else {
            return Ok(());
        };
        if !live.ended() {
            devices
                .as_deref_mut()
                .unwrap()
                .retire(id, MediaRetirement::Cancelled);
            let result = match response {
                HostResponse::Ready(status) if text::read_string(heap, *status)? == "Stopped" => {
                    MediaResult::Stopped
                }
                HostResponse::Ready(_) => MediaResult::Completed,
                HostResponse::Error(e) if e.code.kind == crate::aside::FaultKind::Cancelled => {
                    MediaResult::Cancelled
                }
                HostResponse::Error(e) => MediaResult::Failed(text::read_string(heap, e.value)?),
                _ => unreachable!(),
            };
            live.finish(MediaCompletion::new(result, live.latest_position));
            self.pending_terminals += 1;
        }
        Ok(())
    }
    pub(in crate::aside) fn positions(&self, devices: &MediaOutput) -> Vec<MediaPosition> {
        let Some(backend) = devices.as_deref() else {
            return vec![];
        };
        self.live
            .iter()
            .filter(|l| !l.ended())
            .filter_map(|l| {
                let (source, position, segment) = backend.playhead(l.id)?;
                Some(MediaPosition {
                    source: source.to_owned(),
                    position,
                    segment,
                    playback: l.playback?,
                })
            })
            .collect()
    }

    // The live clock is parked. Drain stopped transports before matching
    // playheads or starting the next line, without advancing the old scene.
    pub(in crate::aside) fn replay_input(
        &mut self,
        devices: &mut MediaOutput,
        positions: &[MediaPosition],
        past: bool,
        rollback: bool,
    ) -> Result<(), AdapterError> {
        let Some(backend) = devices.as_deref_mut() else {
            return Ok(());
        };
        for live in self.live.iter_mut().filter(|l| !l.ended()) {
            if live.collect_draft(backend)? {
                self.pending_terminals += 1;
                continue;
            }
            if past {
                if !live.one_shot || positions.iter().any(|p| Some(p.playback) == live.playback) {
                    continue;
                }
            } else if rollback {
                continue;
            } else if let Some(saved) = positions.iter().find(|p| {
                Some(p.playback) == live.playback
                    && backend.select_segment(live.id, p.segment, &p.source)
            }) {
                let position = saved.position;
                backend
                    .command(live.id, MediaCommand::Seek(position))
                    .map_err(AdapterError::Asset)?;
                live.latest_position = position;
                continue;
            } else if !matches!(live.transport, Transport::Audio { .. }) {
                continue;
            }
            Self::end_past(backend, live);
            self.pending_terminals += 1;
        }
        self.retire_ducks(devices)
    }
    fn end_past(backend: &mut dyn MediaBackend, live: &mut Live) {
        backend.retire(live.id, MediaRetirement::Cancelled);
        live.finish(MediaCompletion::new(
            MediaResult::Completed,
            live.latest_position,
        ));
    }

    pub(in crate::aside) fn prepared(
        &mut self,
        devices: &mut MediaOutput,
        stage: &mut stage::StageBinding,
        heap: &mut Heap,
    ) -> Result<bool, AdapterError> {
        if !self.retire_unowned(devices, heap, stage)? {
            return Ok(false);
        }
        let Some(backend) = devices.as_deref_mut() else {
            return Ok(true);
        };
        backend.maintain(Duration::ZERO);
        let mut ready = true;
        for live in &mut self.live {
            if live.ended() {
                continue;
            }
            if live.collect_draft(backend)? {
                self.pending_terminals += 1;
                continue;
            }
            match &mut live.transport {
                Transport::Audio { .. } => {
                    ready &= backend
                        .audio_prepared(live.id)
                        .map_err(AdapterError::Asset)?
                }
                Transport::Video {
                    target, has_frame, ..
                } if !*has_frame => {
                    // Only a movie still visible at the target needs a decoder.
                    backend.hold_video(live.id, false);
                    if let Some(frame) = backend.take_video_frame(live.id) {
                        stage.set_video_frame(
                            *target,
                            reel_ui::stage::ImageSource::resource(frame),
                        )?;
                        *has_frame = true;
                    } else {
                        ready = false;
                    }
                }
                _ => (),
            }
        }
        self.retire_ducks(devices)?;
        Ok(ready)
    }

    pub(in crate::aside) fn discard(&mut self, devices: &mut MediaOutput, old: &mut Self) {
        if let Some(backend) = devices.as_deref_mut() {
            for live in old.live.drain(..).filter(|l| !l.ended()) {
                backend.retire(live.id, MediaRetirement::Cancelled);
            }
        }
    }

    pub(in crate::aside) fn handoff(
        &mut self,
        devices: &mut MediaOutput,
        old: &mut Self,
        heap: &mut Heap,
    ) -> Result<(), AdapterError> {
        let Some(backend) = devices.as_deref_mut() else {
            return Ok(());
        };
        for live in &mut self.live {
            let Transport::Audio {
                continuous,
                pending_start,
            } = &mut live.transport
            else {
                continue;
            };
            *pending_start = None;
            if let Some(slot) = continuous
                && let Some(old) = old.live.iter_mut().find(|l| {
                    matches!(&l.transport,Transport::Audio{continuous:Some(s),..} if s==slot)
                        && backend.same_music(l.id, live.id)
                })
            {
                let object = heap.root_value(live.root)?;
                heap.set_host_payload(object, Slot::Id as u32, Value::int(old.id.0 as i64))?;
                for duck in self.ducks.iter_mut() {
                    duck.transfer(live.id, old.id);
                }
                swap(&mut live.id, &mut old.id);
                live.latest_position = backend.position(live.id).unwrap_or(old.latest_position);
                old.transport = Transport::Audio {
                    continuous: None,
                    pending_start: None,
                };
            } else {
                backend.commit_audio(live.id);
            }
        }
        self.discard(devices, old);
        let backend = devices.as_deref_mut().unwrap();
        for live in &mut self.live {
            if let Transport::Video { resume, .. } = live.transport {
                backend.hold_video(live.id, false);
                if resume && let Err(message) = backend.command(live.id, MediaCommand::Resume) {
                    backend.retire(live.id, MediaRetirement::Cancelled);
                    live.finish(MediaCompletion::new(
                        MediaResult::Failed(message),
                        live.latest_position,
                    ));
                    self.pending_terminals += 1;
                }
            }
        }
        backend.maintain(Duration::ZERO);
        Ok(())
    }
}
