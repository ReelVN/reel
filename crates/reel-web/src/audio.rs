//! Browser-owned audio output. All Rust work runs on the control thread.
//! Web Audio decodes asynchronously and clocks playback independently of rendering.
use js_sys::{Function, Uint8Array};
use reel_core::budget::{BudgetCategory, BudgetPool, BudgetTicket, QueueLimits};
use reel_engine::{
    audio::{AudioGroup, AudioPlayback, AudioQueueItem, AudioRequest},
    media::{MediaBackend, MediaCommand, MediaCompletion, MediaId, MediaPlayback, MediaResult},
};
use reel_player::assets::{AssetKind, Assets, LoadId};
use std::{
    cell::{Cell, RefCell},
    collections::{BTreeMap, VecDeque},
    rc::Rc,
    time::Duration,
};
use wasm_bindgen::{JsCast, JsValue};
use wasm_bindgen_futures::{JsFuture, spawn_local};
use web_sys::{
    AudioBuffer, AudioBufferSourceNode, AudioContext, AudioContextState, AudioParam,
    AudioScheduledSourceNode, GainNode, StereoPannerNode,
};

const MAX_TRACKS: usize = 32;
const MAX_QUEUE: usize = 64;
const MASTER: usize = AudioGroup::ALL.len();

pub(super) fn factory(assets: Assets, context: Function) -> impl Fn() -> Box<dyn MediaBackend> {
    // Both the active story and any candidate restoring a snapshot use one
    // decoder lane and PCM budget. They never share controls or playing nodes.
    let decoder = Rc::new(Decoder {
        busy: Cell::new(false),
        pcm: BudgetPool::new(
            BudgetCategory::CpuOutput,
            QueueLimits {
                max_requests: MAX_TRACKS as u32 * 2,
                max_bytes: 128 << 20,
            },
        ),
    });
    move || {
        Box::new(BrowserAudio {
            assets: assets.clone(),
            context: context.clone(),
            decoder: decoder.clone(),
            mixer: None,
            levels: [1.; MASTER + 1],
            tracks: BTreeMap::new(),
            next_id: 0,
            suspended: false,
            closed: false,
        })
    }
}

struct Decoder {
    busy: Cell<bool>,
    pcm: BudgetPool,
}

struct Sound {
    buffer: AudioBuffer,
    _pcm: BudgetTicket,
}

type PendingSound = Rc<RefCell<Option<Result<Sound, String>>>>;

impl Decoder {
    fn start(
        self: &Rc<Self>,
        context: &AudioContext,
        bytes: &[u8],
    ) -> Result<PendingSound, String> {
        let encoded = Uint8Array::from(bytes);
        let promise = context
            .decode_audio_data(&encoded.buffer())
            .map_err(js_error)?;
        let pending = PendingSound::default();
        let result = Rc::downgrade(&pending);
        let decoder = self.clone();
        decoder.busy.set(true);
        spawn_local(async move {
            let decoded = JsFuture::from(promise).await;
            decoder.busy.set(false);
            // Dropping the track cancels delivery even when the browser cannot
            // interrupt an in-flight decodeAudioData call.
            if let Some(result) = result.upgrade() {
                *result.borrow_mut() = Some(
                    decoded
                        .and_then(JsCast::dyn_into::<AudioBuffer>)
                        .map_err(js_error)
                        .and_then(|buffer| {
                            let bytes = u64::from(buffer.length())
                                * u64::from(buffer.number_of_channels())
                                * 4;
                            let ticket = decoder.pcm.reserve(bytes).map_err(
                                |_| "Web audio exceeds the 128 MiB decoded sound budget",
                            )?;
                            Ok(Sound {
                                buffer,
                                _pcm: ticket,
                            })
                        }),
                );
            }
        });
        Ok(pending)
    }
}

struct Mixer {
    context: AudioContext,
    buses: Vec<GainNode>,
}

impl Mixer {
    fn new(get_context: &Function, levels: &[f64; MASTER + 1]) -> Result<Self, JsValue> {
        let context: AudioContext = get_context.call0(&JsValue::NULL)?.dyn_into()?;
        let mut buses = Vec::new();
        for level in levels {
            let gain = context.create_gain()?;
            gain.gain().set_value(*level as f32);
            buses.push(gain);
        }
        for group in &buses[..MASTER] {
            group.connect_with_audio_node(&buses[MASTER])?;
        }
        buses[MASTER].connect_with_audio_node(&context.destination())?;
        Ok(Self { context, buses })
    }
}

fn js_error(value: JsValue) -> String {
    format!("Web Audio: {value:?}")
}

fn ramp(param: &AudioParam, now: f64, target: f64, duration: Duration) -> Result<(), String> {
    let current = param.value();
    param.cancel_scheduled_values(now).map_err(js_error)?;
    if duration.is_zero() {
        param
            .set_value_at_time(target as f32, now)
            .map_err(js_error)?;
    } else {
        param.set_value_at_time(current, now).map_err(js_error)?;
        param
            .linear_ramp_to_value_at_time(target as f32, now + duration.as_secs_f64())
            .map_err(js_error)?;
    }
    Ok(())
}

struct Voice {
    source: AudioBufferSourceNode,
    volume: GainNode,
    duck: GainNode,
    pan: StereoPannerNode,
    clock: f64,
}

impl Drop for Voice {
    fn drop(&mut self) {
        let source: &AudioScheduledSourceNode = &self.source;
        let _ = source.stop();
        let _ = self.source.disconnect();
        let _ = self.volume.disconnect();
        let _ = self.duck.disconnect();
        let _ = self.pan.disconnect();
    }
}

enum Phase {
    Loading(LoadId),
    Decoding(PendingSound),
    Ready(Sound),
    Done(MediaResult),
}

struct Track {
    request: AudioRequest,
    phase: Phase,
    queue: VecDeque<AudioQueueItem>,
    voice: Option<Voice>,
    committed: bool,
    started: bool,
    paused: bool,
    duck: f64,
    fade_out: Option<Duration>,
}

impl Track {
    fn end(&self, buffer: &AudioBuffer) -> f64 {
        let mut end = buffer.duration();
        if let Some(limit) = self.request.end_position {
            end = end.min(limit.as_secs_f64());
        }
        if let Some(limit) = self.request.loop_region.and_then(|region| region.end) {
            end = end.min(limit.as_secs_f64());
        }
        end
    }

    fn start(&mut self, mixer: &Mixer, buffer: &AudioBuffer, end: f64) -> Result<(), String> {
        let context = &mixer.context;
        let source = context.create_buffer_source().map_err(js_error)?;
        let volume = context.create_gain().map_err(js_error)?;
        let pan = context.create_stereo_panner().map_err(js_error)?;
        let duck = context.create_gain().map_err(js_error)?;
        let now = context.current_time();
        let request = &mut self.request;
        source.set_buffer(Some(buffer));
        let offset = request.start_position.as_secs_f64();
        let rate = request.rate;
        source.playback_rate().set_value(rate.value as f32);
        ramp(&source.playback_rate(), now, rate.target, rate.remaining)?;
        pan.pan().set_value(request.pan as f32);
        duck.gain().set_value(self.duck as f32);
        volume.gain().set_value(0.);
        ramp(&volume.gain(), now, request.volume, request.fade_in)?;
        if let Some(duration) = self.fade_out {
            ramp(&volume.gain(), now, 0., duration)?;
        }
        source.connect_with_audio_node(&volume).map_err(js_error)?;
        volume.connect_with_audio_node(&duck).map_err(js_error)?;
        duck.connect_with_audio_node(&pan).map_err(js_error)?;
        pan.connect_with_audio_node(&mixer.buses[request.group as usize])
            .map_err(js_error)?;
        if let Some(region) = request.loop_region
            && self.queue.is_empty()
        {
            source.set_loop(true);
            source.set_loop_start(region.start.as_secs_f64());
            source.set_loop_end(end);
            source
                .start_with_when_and_grain_offset(now, offset)
                .map_err(js_error)?;
        } else {
            source
                .start_with_when_and_grain_offset_and_grain_duration(now, offset, end - offset)
                .map_err(js_error)?;
        }
        request.fade_in = Duration::ZERO;
        self.voice = Some(Voice {
            source,
            volume,
            pan,
            duck,
            clock: now,
        });
        Ok(())
    }

    // Integrate the same linear rate ramp as the Web Audio node. A suspended
    // context freezes its currentTime, so hidden tabs don't skip story audio.
    fn observe(&mut self, now: f64) {
        let Some(voice) = &mut self.voice else { return };
        let elapsed = (now - voice.clock).max(0.);
        voice.clock = now;
        let rate = &mut self.request.rate;
        let transition = rate.remaining.as_secs_f64();
        let changing = elapsed.min(transition);
        let previous = rate.value;
        if transition > 0. {
            rate.value += (rate.target - previous) * (changing / transition);
            rate.remaining = Duration::from_secs_f64(transition - changing);
            if rate.remaining.is_zero() {
                rate.value = rate.target;
            }
        }
        let advance = (previous + rate.value) * 0.5 * changing + rate.value * (elapsed - changing);
        self.request.start_position += Duration::from_secs_f64(advance);
        if let Some(fade) = &mut self.fade_out {
            *fade = fade.saturating_sub(Duration::from_secs_f64(elapsed));
        }
    }

    fn maintain(
        &mut self,
        assets: &Assets,
        decoder: &Rc<Decoder>,
        mixer: &Mixer,
        suspended: bool,
    ) -> Result<(), String> {
        if !self.committed {
            return Ok(());
        }
        let context = &mixer.context;
        match &self.phase {
            Phase::Loading(id) => {
                if decoder.busy.get() {
                    return Ok(());
                }
                if let Some((_, bytes)) = assets.poll_bytes(*id)? {
                    self.phase = Phase::Decoding(decoder.start(context, bytes.as_slice())?);
                }
                return Ok(());
            }
            Phase::Decoding(pending) => {
                let Some(sound) = pending.borrow_mut().take() else {
                    return Ok(());
                };
                self.phase = Phase::Ready(sound?);
            }
            Phase::Done(_) => return Ok(()),
            Phase::Ready(_) => {}
        }
        if suspended || self.paused || context.state() != AudioContextState::Running {
            return Ok(());
        }
        self.observe(context.current_time());
        if self.fade_out == Some(Duration::ZERO) {
            self.finish(assets, MediaResult::Stopped);
            return Ok(());
        }
        let Phase::Ready(sound) = &self.phase else {
            unreachable!()
        };
        let end = self.end(&sound.buffer);
        let position = self.request.start_position.as_secs_f64();
        if let Some(region) = self.request.loop_region
            && self.queue.is_empty()
        {
            let start = region.start.as_secs_f64();
            if start >= end {
                return Err("Audio loop starts beyond the end of the sound".into());
            }
            if position >= end {
                self.request.start_position =
                    Duration::from_secs_f64(start + (position - end) % (end - start));
            }
        } else if position >= end {
            self.request.start_position = Duration::from_secs_f64(end);
            self.voice = None;
            if let Some(next) = self.queue.pop_front() {
                self.request.source = next.source;
                self.request.start_position = next.start_position;
                self.request.end_position = next.end_position;
                self.request.loop_region = next.loop_region;
                self.phase = Phase::Loading(assets.request(&self.request.source, AssetKind::Bytes));
            } else {
                self.finish(assets, MediaResult::Completed);
            }
            return Ok(());
        }
        if self.voice.is_none() {
            let buffer = sound.buffer.clone();
            self.start(mixer, &buffer, end)?;
            self.started = true;
        }
        Ok(())
    }

    fn finish(&mut self, assets: &Assets, result: MediaResult) {
        if let Phase::Loading(id) = self.phase {
            assets.cancel(id);
        }
        self.voice = None;
        self.queue.clear();
        self.phase = Phase::Done(result);
    }
}

struct BrowserAudio {
    assets: Assets,
    context: Function,
    decoder: Rc<Decoder>,
    mixer: Option<Mixer>,
    levels: [f64; MASTER + 1],
    tracks: BTreeMap<MediaId, Track>,
    next_id: u64,
    suspended: bool,
    closed: bool,
}

impl MediaBackend for BrowserAudio {
    fn play_audio(&mut self, request: AudioRequest, paused: bool) -> Result<MediaId, String> {
        if self.closed || self.tracks.len() >= MAX_TRACKS {
            return Err("Web audio is closed or all 32 tracks are in use".into());
        }
        if !request.rate.is_valid()
            || !(-1.0..=1.).contains(&request.pan)
            || !request.volume.is_finite()
            || request.volume < 0.
        {
            return Err("Invalid audio rate, pan or volume".into());
        }
        if self.mixer.is_none() {
            self.mixer = Some(Mixer::new(&self.context, &self.levels).map_err(js_error)?);
        }
        self.next_id += 1;
        let id = MediaId(self.next_id);
        let load = self.assets.request(&request.source, AssetKind::Bytes);
        self.tracks.insert(
            id,
            Track {
                request,
                phase: Phase::Loading(load),
                queue: VecDeque::new(),
                committed: false,
                started: false,
                paused,
                duck: 1.,
                fade_out: None,
                voice: None,
            },
        );
        Ok(id)
    }

    fn commit_audio(&mut self, id: MediaId) {
        if let Some(track) = self.tracks.get_mut(&id) {
            track.committed = true;
        }
    }

    fn queue_audio(&mut self, id: MediaId, item: AudioQueueItem) -> Result<(), String> {
        let track = self.tracks.get_mut(&id).ok_or("Missing audio track")?;
        if matches!(track.phase, Phase::Done(_)) || track.queue.len() >= MAX_QUEUE {
            return Err("Audio track has ended or its queue is full".into());
        }
        // Rebuild a looping source as a finite node at its current position.
        if track.queue.is_empty() && track.request.loop_region.is_some() {
            track.voice = None;
        }
        track.queue.push_back(item);
        Ok(())
    }

    fn started(&self, id: MediaId) -> Result<bool, &'static str> {
        self.tracks
            .get(&id)
            .map(|track| track.started)
            .ok_or("Missing audio track")
    }

    fn snapshot(&self, id: MediaId) -> Result<MediaPlayback, String> {
        let track = self.tracks.get(&id).ok_or("Missing audio track")?;
        Ok(MediaPlayback::Audio(AudioPlayback {
            request: track.request.clone(),
            queue: track.queue.iter().cloned().collect(),
            paused: track.paused,
            result: match &track.phase {
                Phase::Done(result) => Some(result.clone()),
                _ => None,
            },
        }))
    }

    fn position(&self, id: MediaId) -> Option<Duration> {
        Some(self.tracks.get(&id)?.request.start_position)
    }

    fn command(&mut self, id: MediaId, command: MediaCommand) -> Result<(), String> {
        let Some(track) = self.tracks.get_mut(&id) else {
            return Ok(());
        };
        if matches!(track.phase, Phase::Done(_)) {
            return Ok(());
        }
        let now = self.mixer.as_ref().unwrap().context.current_time();
        track.observe(now);
        match command {
            MediaCommand::Seek(position) => {
                track.voice = None;
                track.request.start_position = position;
            }
            MediaCommand::Stop => track.finish(&self.assets, MediaResult::Stopped),
            MediaCommand::Pause => {
                track.paused = true;
                track.voice = None;
            }
            MediaCommand::Resume => track.paused = false,
            MediaCommand::Finish => return Err("finish is only available for video".into()),
            MediaCommand::Volume { value, duration } => {
                if !value.is_finite() || value < 0. {
                    return Err("Invalid audio volume".into());
                }
                if let Some(voice) = &track.voice {
                    ramp(&voice.volume.gain(), now, value, duration)?;
                }
                track.request.volume = value;
            }
            MediaCommand::Pan { value, duration } => {
                if !(-1.0..=1.).contains(&value) {
                    return Err("Invalid audio pan".into());
                }
                if let Some(voice) = &track.voice {
                    ramp(&voice.pan.pan(), now, value, duration)?;
                }
                track.request.pan = value;
            }
            MediaCommand::Rate { value, duration } => {
                let rate = track.request.rate.change(value, duration);
                if !rate.is_valid() {
                    return Err("Invalid audio rate".into());
                }
                if let Some(voice) = &track.voice {
                    ramp(&voice.source.playback_rate(), now, value, duration)?;
                }
                track.request.rate = rate;
            }
            MediaCommand::FadeOut(duration) => {
                if let Some(voice) = &track.voice
                    && !duration.is_zero()
                {
                    ramp(&voice.volume.gain(), now, 0., duration)?;
                    track.fade_out = Some(duration);
                } else {
                    track.finish(&self.assets, MediaResult::Stopped);
                }
            }
        }
        Ok(())
    }

    fn group_volume(
        &mut self,
        group: Option<AudioGroup>,
        value: f64,
        duration: Duration,
    ) -> Result<(), String> {
        if !value.is_finite() || value < 0. {
            return Err("Invalid audio group volume".into());
        }
        let bus = group.map_or(MASTER, |group| group as usize);
        if let Some(mixer) = &self.mixer {
            ramp(
                &mixer.buses[bus].gain(),
                mixer.context.current_time(),
                value,
                duration,
            )?;
        }
        self.levels[bus] = value;
        Ok(())
    }

    fn group_volume_target(&self, group: Option<AudioGroup>) -> Result<f64, &'static str> {
        Ok(self.levels[group.map_or(MASTER, |group| group as usize)])
    }

    fn duck_audio(&mut self, id: MediaId, gain: f64, duration: Duration) -> Result<(), String> {
        let track = self.tracks.get_mut(&id).ok_or("Missing audio track")?;
        if let Some(voice) = &track.voice {
            let now = self.mixer.as_ref().unwrap().context.current_time();
            ramp(&voice.duck.gain(), now, gain, duration)?;
        }
        track.duck = gain;
        Ok(())
    }

    fn cancel(&mut self, id: MediaId) {
        if let Some(mut track) = self.tracks.remove(&id) {
            track.finish(&self.assets, MediaResult::Cancelled);
        }
    }

    fn maintain(&mut self, _: Duration) {
        let Some(mixer) = &self.mixer else { return };
        for track in self.tracks.values_mut() {
            if let Err(error) = track.maintain(&self.assets, &self.decoder, mixer, self.suspended) {
                let message = format!("{}: {error}", track.request.source);
                track.finish(&self.assets, MediaResult::Failed(message));
            }
        }
    }

    fn take_result(&mut self, id: MediaId) -> Option<MediaCompletion> {
        let track = self.tracks.get(&id)?;
        let Phase::Done(result) = &track.phase else {
            return None;
        };
        let completion = MediaCompletion {
            result: result.clone(),
            position: track.request.start_position,
        };
        self.tracks.remove(&id);
        Some(completion)
    }

    fn poll_after(&self) -> Option<Duration> {
        (!self.tracks.is_empty()).then_some(Duration::from_millis(16))
    }

    fn suspend(&mut self) {
        self.suspended = true;
        if let Some(mixer) = &self.mixer {
            let now = mixer.context.current_time();
            for track in self.tracks.values_mut() {
                track.observe(now);
                track.voice = None;
            }
        }
    }

    fn resume(&mut self) {
        self.suspended = false;
    }

    fn close(&mut self) {
        self.closed = true;
        for (_, mut track) in std::mem::take(&mut self.tracks) {
            track.finish(&self.assets, MediaResult::Cancelled);
        }
        if let Some(mixer) = self.mixer.take() {
            for bus in mixer.buses {
                let _ = bus.disconnect();
            }
        }
    }

    fn cleanup_pending(&self) -> bool {
        false
    }
}

impl Drop for BrowserAudio {
    fn drop(&mut self) {
        self.close();
    }
}
