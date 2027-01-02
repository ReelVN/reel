//! Web Audio buses and track transport. The browser owns decoding and buffering.
use js_sys::{Function, Reflect};
use reel_engine::{
    audio::{AudioGroup, AudioQueueItem, AudioRequest},
    media::{MediaCommand, MediaCompletion, MediaResult},
};
use std::{collections::VecDeque, time::Duration};
use wasm_bindgen::{JsCast, JsValue};
use web_sys::{
    AudioContext, AudioContextState, AudioParam, GainNode, HtmlMediaElement, HtmlVideoElement,
    MediaElementAudioSourceNode, StereoPannerNode,
};

const MAX_QUEUE: usize = 64;

pub(super) fn check_queue_capacity(queued: usize) -> Result<(), String> {
    if queued >= MAX_QUEUE {
        return Err("Audio queue is full".into());
    }
    Ok(())
}
pub(super) const MASTER: usize = AudioGroup::ALL.len();

pub(super) struct Mixer {
    pub(super) context: AudioContext,
    pub(super) buses: Vec<GainNode>,
}

impl Drop for Mixer {
    fn drop(&mut self) {
        for bus in &self.buses {
            let _ = bus.disconnect();
        }
    }
}

impl Mixer {
    pub(super) fn new(get_context: &Function, levels: &[f64; MASTER + 1]) -> Result<Self, JsValue> {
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

    pub(super) fn connect_video(
        &self,
        element: &HtmlVideoElement,
        volume: f64,
    ) -> Result<(MediaElementAudioSourceNode, GainNode), String> {
        let input = self
            .context
            .create_media_element_source(element)
            .map_err(js_error)?;
        let gain = self.context.create_gain().map_err(js_error)?;
        gain.gain().set_value(volume as f32);
        input.connect_with_audio_node(&gain).map_err(js_error)?;
        gain.connect_with_audio_node(&self.buses[AudioGroup::Music as usize])
            .map_err(js_error)?;
        Ok((input, gain))
    }
}

pub(super) fn js_error(value: JsValue) -> String {
    format!("Web Audio: {}", crate::browser_message(value))
}

pub(super) fn get_element(
    get: &Function,
    source: &str,
    video: bool,
) -> Result<HtmlMediaElement, String> {
    get.call2(&JsValue::NULL, &source.into(), &video.into())
        .and_then(JsCast::dyn_into)
        .map_err(js_error)
}

pub(super) fn set_element_rate(element: &HtmlMediaElement, rate: f64) {
    element.set_default_playback_rate(rate);
    element.set_playback_rate(rate);
}

pub(super) fn play_element(
    play: &Function,
    element: &HtmlMediaElement,
    playing: Option<bool>,
) -> Result<(), String> {
    let state = playing.map_or(JsValue::NULL, JsValue::from);
    play.call2(&JsValue::NULL, element, &state)
        .map_err(js_error)?;
    Ok(())
}

pub(super) fn element_error(element: &HtmlMediaElement) -> Option<String> {
    if let Some(error) = element.error() {
        return Some(format!(
            "Browser media error {}: {}",
            error.code(),
            error.message()
        ));
    }
    Reflect::get(element, &"reelPlaybackError".into())
        .ok()?
        .as_string()
}

pub(super) fn ramp(
    param: &AudioParam,
    now: f64,
    target: f64,
    duration: Duration,
) -> Result<(), String> {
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

struct Stream {
    element: HtmlMediaElement,
    input: MediaElementAudioSourceNode,
    play: Function,
    // Absent until the sealed queue starts, and while paused or suspended.
    clock: Option<f64>,
}

impl Stream {
    fn new(
        mixer: &Mixer,
        get: &Function,
        play: &Function,
        request: &AudioRequest,
        volume: &GainNode,
    ) -> Result<Self, String> {
        let element = get_element(get, &request.source, false)?;
        let input = mixer
            .context
            .create_media_element_source(&element)
            .map_err(|error| {
                let _ = play_element(play, &element, None);
                js_error(error)
            })?;
        let stream = Self {
            element,
            input,
            play: play.clone(),
            clock: None,
        };
        stream
            .input
            .connect_with_audio_node(volume)
            .map_err(js_error)?;
        set_element_rate(&stream.element, request.rate.value);
        if !request.start_position.is_zero() {
            stream
                .element
                .set_current_time(request.start_position.as_secs_f64());
        }
        Ok(stream)
    }

    fn pause(&mut self) -> Result<(), String> {
        if self.clock.take().is_some() {
            play_element(&self.play, &self.element, Some(false))?;
        }
        Ok(())
    }
}

impl Drop for Stream {
    fn drop(&mut self) {
        let _ = play_element(&self.play, &self.element, None);
        let _ = self.input.disconnect();
    }
}

enum Phase {
    Live(Stream),
    Done(MediaResult),
}

pub(super) struct Track {
    request: AudioRequest,
    phase: Phase,
    queue: VecDeque<AudioQueueItem>,
    pub(super) item: u64,
    volume: GainNode,
    // Script volume, transport fades and voice ducking have independent schedules.
    fade: GainNode,
    pub(super) duck: GainNode,
    pan: StereoPannerNode,
    pub(super) committed: bool,
    pub(super) started: bool,
    paused: bool,
    fade_out: Option<Duration>,
}

impl Drop for Track {
    fn drop(&mut self) {
        let _ = self.volume.disconnect();
        let _ = self.fade.disconnect();
        let _ = self.duck.disconnect();
        let _ = self.pan.disconnect();
    }
}

impl Track {
    pub(super) fn new(
        mixer: &Mixer,
        get: &Function,
        play: &Function,
        request: AudioRequest,
        paused: bool,
    ) -> Result<Self, String> {
        let volume = mixer.context.create_gain().map_err(js_error)?;
        let fade = mixer.context.create_gain().map_err(js_error)?;
        let duck = mixer.context.create_gain().map_err(js_error)?;
        let pan = mixer.context.create_stereo_panner().map_err(js_error)?;
        let stream = Stream::new(mixer, get, play, &request, &volume)?;
        volume.gain().set_value(request.volume as f32);
        fade.gain().set_value(0.);
        pan.pan().set_value(request.pan as f32);
        volume.connect_with_audio_node(&fade).map_err(js_error)?;
        fade.connect_with_audio_node(&duck).map_err(js_error)?;
        duck.connect_with_audio_node(&pan).map_err(js_error)?;
        pan.connect_with_audio_node(&mixer.buses[request.group as usize])
            .map_err(js_error)?;
        Ok(Self {
            request,
            phase: Phase::Live(stream),
            queue: VecDeque::new(),
            item: 0,
            volume,
            fade,
            duck,
            pan,
            committed: false,
            started: false,
            paused,
            fade_out: None,
        })
    }

    pub(super) fn select_segment(
        &mut self,
        item: u64,
        source: &str,
        mixer: &Mixer,
        get: &Function,
        play: &Function,
    ) -> bool {
        let Some(index) = item
            .checked_sub(self.item + 1)
            .and_then(|i| usize::try_from(i).ok())
        else {
            return false;
        };
        if !self.queue.get(index).is_some_and(|s| s.source == source) {
            return false;
        }
        let next = self.queue.drain(..=index).next_back().unwrap();
        Self::select(&mut self.request, next);
        self.item = item;
        self.phase = match Stream::new(mixer, get, play, &self.request, &self.volume) {
            Ok(stream) => Phase::Live(stream),
            Err(error) => Phase::Done(MediaResult::Failed(error)),
        };
        true
    }
    fn select(request: &mut AudioRequest, next: AudioQueueItem) {
        request.source = next.source;
        request.start_position = next.start_position;
        request.end_position = next.end_position;
        request.loop_region = next.loop_region;
    }
    pub(super) fn queue(&mut self, item: AudioQueueItem) -> Result<(), String> {
        let (Phase::Live(stream), None) = (&self.phase, self.fade_out) else {
            return Err("Audio track has ended".into());
        };
        check_queue_capacity(self.queue.len())?;
        if self.queue.is_empty() && self.request.loop_region.is_some() {
            stream.element.set_loop(false);
        }
        self.queue.push_back(item);
        Ok(())
    }

    pub(super) fn prepared(&self) -> Result<bool, String> {
        let Phase::Live(stream) = &self.phase else {
            return Err("audio stopped during preparation".into());
        };
        if let Some(error) = element_error(&stream.element) {
            return Err(error);
        }
        Ok(stream.element.ready_state() >= HtmlMediaElement::HAVE_CURRENT_DATA)
    }

    pub(super) fn source(&self) -> &str {
        &self.request.source
    }
    pub(super) fn completion(&self) -> Option<MediaCompletion> {
        let Phase::Done(result) = &self.phase else {
            return None;
        };
        Some(MediaCompletion::new(
            result.clone(),
            self.request.start_position,
        ))
    }

    pub(super) fn position(&self) -> Duration {
        if let Phase::Live(stream) = &self.phase
            && stream.clock.is_some()
            && !stream.element.seeking()
            && stream.element.ready_state() >= HtmlMediaElement::HAVE_METADATA
            && let Ok(position) = Duration::try_from_secs_f64(stream.element.current_time())
        {
            return position;
        }
        self.request.start_position
    }

    // Content time comes from the element. In particular, a stalled download
    // must not advance the saved position or consume the speed transition.
    fn observe(&mut self, now: f64) {
        self.request.start_position = self.position();
        let Phase::Live(stream) = &mut self.phase else {
            return;
        };
        let Some(clock) = &mut stream.clock else {
            return;
        };
        let elapsed = Duration::from_secs_f64((now - *clock).max(0.));
        *clock = now;
        if let Some(fade) = &mut self.fade_out {
            *fade = fade.saturating_sub(elapsed);
        }
        let rate = &mut self.request.rate;
        if rate.remaining.is_zero()
            || stream.element.paused()
            || stream.element.seeking()
            || stream.element.ready_state() < HtmlMediaElement::HAVE_FUTURE_DATA
        {
            return;
        }
        if elapsed >= rate.remaining {
            rate.value = rate.target;
            rate.remaining = Duration::ZERO;
        } else {
            rate.value +=
                (rate.target - rate.value) * (elapsed.as_secs_f64() / rate.remaining.as_secs_f64());
            rate.remaining -= elapsed;
        }
        stream.element.set_playback_rate(rate.value);
    }

    pub(super) fn command(&mut self, now: f64, command: MediaCommand) -> Result<(), String> {
        self.observe(now);
        let Phase::Live(stream) = &mut self.phase else {
            return Ok(());
        };
        match command {
            MediaCommand::Seek(position) => {
                let ended = stream.element.ended();
                stream.element.set_current_time(position.as_secs_f64());
                if ended {
                    stream.clock = None;
                }
                self.request.start_position = position;
            }
            MediaCommand::Stop => self.finish(MediaResult::Stopped),
            MediaCommand::Pause if self.fade_out.is_some() => self.finish(MediaResult::Stopped),
            MediaCommand::Pause => {
                stream.pause()?;
                self.paused = true;
            }
            MediaCommand::Resume => self.paused = false,
            MediaCommand::Finish => return Err("finish is only available for video".into()),
            MediaCommand::Volume { value, duration } => {
                if !(0.0..=f64::from(f32::MAX)).contains(&value) {
                    return Err("Invalid audio volume".into());
                }
                ramp(&self.volume.gain(), now, value, duration)?;
                self.request.volume = value;
            }
            MediaCommand::Pan { value, duration } => {
                if !(-1.0..=1.).contains(&value) {
                    return Err("Invalid audio pan".into());
                }
                ramp(&self.pan.pan(), now, value, duration)?;
                self.request.pan = value;
            }
            MediaCommand::Rate { value, duration } => {
                let rate = self.request.rate.change(value.into(), duration);
                stream.element.set_playback_rate(rate.value);
                self.request.rate = rate;
            }
            MediaCommand::FadeOut(duration) => {
                if self.fade_out.is_some() && !duration.is_zero() {
                    return Ok(());
                }
                if duration.is_zero() || stream.clock.is_none() {
                    self.finish(MediaResult::Stopped);
                } else {
                    ramp(&self.fade.gain(), now, 0., duration)?;
                    self.fade_out = Some(duration);
                }
            }
        }
        Ok(())
    }

    pub(super) fn suspend(&mut self, now: f64) -> Result<(), String> {
        self.observe(now);
        let Phase::Live(stream) = &mut self.phase else {
            return Ok(());
        };
        if self.fade_out.is_some() && stream.clock.is_some() {
            // The shared AudioContext may keep running while this session is suspended.
            let gain = self.fade.gain();
            ramp(&gain, now, f64::from(gain.value()), Duration::ZERO)?;
        }
        stream.pause()
    }

    pub(super) fn maintain(
        &mut self,
        mixer: &Mixer,
        get: &Function,
        play: &Function,
        suspended: bool,
    ) {
        if let Err(error) = self.update(mixer, get, play, suspended) {
            self.finish(MediaResult::Failed(format!(
                "{}: {error}",
                self.request.source
            )));
        }
    }

    fn update(
        &mut self,
        mixer: &Mixer,
        get: &Function,
        play: &Function,
        suspended: bool,
    ) -> Result<(), String> {
        if !self.committed {
            return Ok(());
        }
        let Phase::Live(stream) = &self.phase else {
            return Ok(());
        };
        if let Some(error) = element_error(&stream.element) {
            return Err(error);
        }
        if suspended || self.paused || mixer.context.state() != AudioContextState::Running {
            return Ok(());
        }

        let now = mixer.context.current_time();
        self.observe(now);
        if self.fade_out == Some(Duration::ZERO) {
            self.finish(MediaResult::Stopped);
            return Ok(());
        }

        let Phase::Live(stream) = &mut self.phase else {
            unreachable!()
        };
        let element = &stream.element;
        let mut end = self.request.end_position.unwrap_or(Duration::MAX);
        if let Some(limit) = self.request.loop_region.and_then(|region| region.end) {
            end = end.min(limit);
        }
        // Duration can be NaN before metadata arrives or infinite until EOF.
        if let Ok(duration) = Duration::try_from_secs_f64(element.duration()) {
            end = end.min(duration);
        }
        let position = self.request.start_position;
        let ended = element.ended() && !element.seeking();
        if ended {
            end = end.min(position);
        }
        if let Some(region) = self.request.loop_region
            && self.queue.is_empty()
        {
            if region.start >= end {
                return Err("Audio loop starts beyond the end of the sound".into());
            }
            if position >= end {
                let length = (end - region.start).as_secs_f64();
                let overshoot = (position - end).as_secs_f64() % length;
                self.request.start_position = region.start + Duration::from_secs_f64(overshoot);
                element.set_current_time(self.request.start_position.as_secs_f64());
                if ended {
                    stream.clock = None;
                }
            }
        } else if position >= end {
            self.request.start_position = end;
            let Some(next) = self.queue.pop_front() else {
                self.finish(if self.fade_out.is_some() {
                    MediaResult::Stopped
                } else {
                    MediaResult::Completed
                });
                return Ok(());
            };
            Self::select(&mut self.request, next);
            self.item += 1;
            *stream = Stream::new(mixer, get, play, &self.request, &self.volume)?;
        }

        if stream.clock.is_none() {
            // Delegate whole-file loops to the browser. A queued successor must
            // leave the loop at its next boundary, including for native loops.
            let whole = self
                .request
                .loop_region
                .is_some_and(|region| region.start.is_zero() && region.end.is_none())
                && self.request.end_position.is_none();
            stream.element.set_loop(whole && self.queue.is_empty());
            play_element(&stream.play, &stream.element, Some(true))?;
            stream.clock = Some(now);
            if !self.started {
                ramp(&self.fade.gain(), now, 1., self.request.fade_in)?;
                self.request.fade_in = Duration::ZERO;
                self.started = true;
            } else if let Some(remaining) = self.fade_out {
                ramp(&self.fade.gain(), now, 0., remaining)?;
            }
        }
        Ok(())
    }

    pub(super) fn finish(&mut self, result: MediaResult) {
        self.phase = Phase::Done(result);
        self.queue.clear();
    }
}
