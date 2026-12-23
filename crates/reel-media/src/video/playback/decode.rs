//! Per-track queue admission and worker-owned partial PCM publication.
use super::{
    PcmResidency, ResidentFrame, Sample, Shared, StreamSoundData, VideoOptions, VideoTerminal,
};
use crate::video::{AudioFrames, DecodeDemand, DecodedPacket, MediaRead, VideoDecoderFactory};
use reel_audio::Frame;
use reel_core::budget::BudgetPool;
use std::{
    sync::{Arc, atomic::Ordering},
    task::Poll,
    time::Duration,
};

struct PendingAudio {
    packet: AudioFrames,
    index: usize,
}
impl PendingAudio {
    /// Publish the prefix that fits, preserving the remainder and its residency.
    fn publish(
        &mut self,
        producer: &mut rtrb::Producer<Sample>,
        position: &mut f64,
        end: f64,
    ) -> bool {
        let step = 1. / f64::from(self.packet.sample_rate);
        loop {
            if *position + step / 2. >= end {
                return true;
            }
            let silent = *position + step / 2. < self.packet.pts;
            if !silent && self.index == self.packet.frames.len() {
                return true;
            }
            let frame = if silent {
                Frame::ZERO
            } else {
                let [left, right] = self.packet.frames[self.index];
                Frame::new(left, right)
            };
            if producer
                .push(Sample {
                    frame,
                    end: *position + step,
                })
                .is_err()
            {
                return false;
            }
            *position += step;
            if !silent {
                self.index += 1;
            }
        }
    }
}

pub(super) fn decode(
    source: Box<dyn MediaRead>,
    options: VideoOptions,
    budget: BudgetPool,
    shared: &Shared,
    factory: &dyn VideoDecoderFactory,
) -> Result<(), String> {
    let mut decoder = {
        let _profile = reel_core::profile::Scope::new(reel_core::profile::Phase::VideoOpen);
        factory.open(source, budget.clone(), shared.transport.cancelled.clone())?
    };
    let source_end = decoder.info().duration;
    let endpoint = if let Some(limit) = options.end {
        let end = limit.as_secs_f64().min(source_end.unwrap_or(f64::INFINITY));
        decoder.set_end(end);
        Some(end)
    } else {
        source_end
    };
    if options.poster {
        decoder.prepare_poster(options.start.as_secs_f64())?;
    } else if options.start != Duration::ZERO {
        decoder.seek(options.start.as_secs_f64())?;
    }
    let mut info = decoder.info().clone();
    info.duration = endpoint;
    let (mut audio, track) = if let Some(rate) = info.audio_sample_rate {
        let bytes = std::alloc::Layout::array::<Sample>(options.queued_audio_frames)
            .map_err(|_| "video PCM ring capacity overflow")?
            .size() as u64;
        let ticket = budget
            .reserve(bytes)
            .map_err(|e| crate::video::budget_failure(&budget, "PCM ring", bytes, e).message)?;
        let residency = Arc::new(PcmResidency { _ticket: ticket });
        let (producer, consumer) = rtrb::RingBuffer::new(options.queued_audio_frames);
        let track = StreamSoundData {
            consumer,
            transport: shared.transport.clone(),
            sample_rate: rate,
            _residency: residency.clone(),
        };
        (
            Some((producer, residency, options.start.as_secs_f64())),
            Some(track),
        )
    } else {
        (None, None)
    };
    {
        let mut state = shared.state.lock().unwrap();
        if state.terminal.is_some() {
            return Ok(());
        }
        state.audio = track;
        state.info = Some(info.clone());
    }
    shared.wake.wake();
    let plane_bytes = decoder.video_output_bytes();
    let end = endpoint.unwrap_or(f64::INFINITY);
    let mut picture_end = options.start.as_secs_f64();
    let mut pending: Option<PendingAudio> = None;
    let mut eof = false;
    let mut paused = false;
    loop {
        if shared.transport.cancelled.load(Ordering::Acquire) {
            return Ok(());
        }
        if let Some(deadline) = &options.io_deadline {
            if shared.transport.paused.load(Ordering::Acquire) || options.poster {
                deadline.clear();
            } else {
                let video_seconds = {
                    let state = shared.state.lock().unwrap();
                    state.frames.back().map_or(0., |frame| {
                        (frame.frame.pts + frame.frame.duration - state.position).max(0.)
                    })
                };
                let seconds = if !decoder.audio_finished()
                    && let Some((producer, _, _)) = audio.as_mut()
                {
                    video_seconds.min(
                        options.queued_audio_frames.saturating_sub(producer.slots()) as f64
                            / f64::from(info.audio_sample_rate.unwrap()),
                    )
                } else {
                    video_seconds
                };
                deadline.buffered(Duration::from_secs_f64(seconds));
            }
        }
        if let Some(packet) = pending.as_mut() {
            let (producer, _, position) = audio.as_mut().unwrap();
            let before = *position;
            let complete = packet.publish(producer, position, end);
            if *position > before && !shared.transport.audio_ready.swap(true, Ordering::AcqRel) {
                shared.wake.wake();
            }
            if complete {
                let returned = pending.take().unwrap();
                decoder.recycle_audio(returned.packet);
            }
        }
        if pending.is_none()
            && decoder.audio_finished()
            && !shared.transport.audio_end.swap(true, Ordering::AcqRel)
        {
            shared.wake.wake();
        }
        if eof && pending.is_none() {
            if source_end.is_none() {
                // A queued picture may already have been consumed. Include
                // the final partial PCM packet only after it has been queued.
                let last = audio
                    .as_ref()
                    .map_or(picture_end, |(_, _, pcm_end)| picture_end.max(*pcm_end));
                let mut state = shared.state.lock().unwrap();
                state.info.as_mut().expect("opened decoder").duration = Some(last.min(end));
            }
            return Ok(());
        }
        let demand = DecodeDemand {
            video: !eof && shared.state.lock().unwrap().frames.len() < options.queued_video_frames,
            audio: !eof
                && pending.is_none()
                && !decoder.audio_finished()
                && audio
                    .as_ref()
                    .is_some_and(|(producer, _, _)| !producer.is_full()),
        };
        let blocked = !demand.video && !demand.audio;
        if paused != blocked {
            decoder.set_paused(blocked)?;
            paused = blocked;
        }
        if blocked {
            if !eof {
                match decoder.poll_packet(demand)? {
                    Poll::Ready(None) => {
                        if options.poster {
                            return Err("video contains no picture at the saved position".into());
                        }
                        eof = true;
                        continue;
                    }
                    Poll::Ready(Some(_)) => {
                        return Err("video decoder returned an unrequested packet".into());
                    }
                    Poll::Pending => {}
                }
            }
            // PCM consumption is lock-free and does not signal this event.
            // Picture retirement and control changes provide retained wakes.
            let timeout = audio.as_ref().and_then(|_| {
                (!shared.transport.paused.load(Ordering::Acquire)
                    && shared.state.lock().unwrap().audio.is_none())
                .then_some(Duration::from_millis(5))
            });
            shared.available.wait(timeout)?;
            continue;
        }
        // Only requested output needs a reservation. A retained partial PCM
        // packet keeps its own ticket while a picture is being decoded.
        let mut storage = if demand.video && plane_bytes != 0 {
            Some(budget.reserve(plane_bytes).map_err(|e| {
                crate::video::budget_failure(&budget, "picture output", plane_bytes, e).message
            })?)
        } else {
            None
        };
        let packet = {
            let _profile = reel_core::profile::Scope::new(reel_core::profile::Phase::VideoDecode);
            decoder.poll_packet(demand)?
        };
        match packet {
            Poll::Pending => {
                drop(storage);
                shared.available.wait(Some(Duration::from_millis(2)))?;
            }
            Poll::Ready(None) => {
                if options.poster {
                    return Err("video contains no picture at the saved position".into());
                }
                eof = true;
            }
            Poll::Ready(Some(DecodedPacket::Video(mut frame))) => {
                if !demand.video {
                    return Err("video decoder returned an unrequested picture".into());
                }
                if frame.pts >= end {
                    continue;
                }
                frame.duration = frame.duration.min(end - frame.pts);
                picture_end = picture_end.max(frame.pts + frame.duration);
                let bytes = frame.planes.iter().map(|p| p.capacity() as u64).sum();
                let resize_error = |e| {
                    crate::video::budget_failure(&budget, "picture output resize", bytes, e).message
                };
                if let Some(ticket) = &mut storage {
                    ticket.resize(bytes).map_err(resize_error)?;
                } else if bytes != 0 {
                    storage = Some(budget.reserve(bytes).map_err(resize_error)?);
                }
                let mut state = shared.state.lock().unwrap();
                if state.terminal.is_some() {
                    return Ok(());
                }
                state.frames.push_back(Arc::new(ResidentFrame {
                    frame,
                    _ticket: storage,
                }));
                reel_core::profile::count(reel_core::profile::Phase::VideoQueued);
                if options.poster {
                    state.terminal = Some(VideoTerminal::Completed);
                }
                drop(state);
                shared.wake.wake();
                if options.poster {
                    return Ok(());
                }
            }
            Poll::Ready(Some(DecodedPacket::Audio(packet))) => {
                if !demand.audio || Some(packet.sample_rate) != info.audio_sample_rate {
                    return Err("video decoder returned unexpected PCM".into());
                }
                drop(storage);
                if packet.storage.bytes()
                    < (packet.frames.capacity() * std::mem::size_of::<[f32; 2]>()) as u64
                {
                    return Err(
                        "video decoder returned PCM without sufficient storage reservation".into(),
                    );
                }
                pending = Some(PendingAudio { packet, index: 0 });
            }
        }
    }
}
