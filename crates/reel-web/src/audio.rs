//! Browser media streams share one Web Audio mix. All Rust work runs on the
//! control thread. The browser owns decoding, buffering and output.
use crate::video::{VideoBudget, Videos};
use js_sys::{Function, Reflect};
use reel_engine::{
    audio::{AudioGroup, AudioPlayback, AudioQueueItem, AudioRequest},
    media::{MediaBackend, MediaCommand, MediaCompletion, MediaId, MediaPlayback, MediaResult},
    video::{VideoPlaybackState, VideoRequest},
};
use reel_ui::resources::ResourceLease;
use std::{
    collections::{BTreeMap, VecDeque},
    time::Duration,
};
use wasm_bindgen::{JsCast, JsValue};
use web_sys::{
    AudioContext, AudioContextState, AudioParam, GainNode, HtmlMediaElement, HtmlVideoElement,
    MediaElementAudioSourceNode, StereoPannerNode,
};

const MAX_TRACKS: usize = 32;
const MAX_QUEUE: usize = 64;
const MASTER: usize = AudioGroup::ALL.len();

pub(super) fn factory(
    context: Function,
    get_media_element: Function,
    play_media: Function,
) -> impl Fn() -> Box<dyn MediaBackend> {
    // A restore candidate shares the device and frame budget with the running
    // session, but has its own buses, media elements and transport state.
    let video_budget = VideoBudget::default();
    move || {
        Box::new(BrowserAudio {
            context: context.clone(),
            get_media_element: get_media_element.clone(),
            play_media: play_media.clone(),
            videos: Videos::new(
                get_media_element.clone(),
                play_media.clone(),
                video_budget.clone(),
            ),
            mixer: None,
            levels: [1.; MASTER + 1],
            tracks: BTreeMap::new(),
            next_id: 0,
            suspended: false,
            closed: false,
        })
    }
}

pub(super) struct Mixer {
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

fn js_error(value: JsValue) -> String {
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
        stream.element.set_default_playback_rate(request.rate.value);
        stream.element.set_playback_rate(request.rate.value);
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

struct Track {
    request: AudioRequest,
    phase: Phase,
    queue: VecDeque<AudioQueueItem>,
    volume: GainNode,
    duck: GainNode,
    pan: StereoPannerNode,
    committed: bool,
    started: bool,
    paused: bool,
    fade_out: Option<Duration>,
}

impl Drop for Track {
    fn drop(&mut self) {
        let _ = self.volume.disconnect();
        let _ = self.duck.disconnect();
        let _ = self.pan.disconnect();
    }
}

impl Track {
    fn new(
        mixer: &Mixer,
        get: &Function,
        play: &Function,
        request: AudioRequest,
        paused: bool,
    ) -> Result<Self, String> {
        let volume = mixer.context.create_gain().map_err(js_error)?;
        let duck = mixer.context.create_gain().map_err(js_error)?;
        let pan = mixer.context.create_stereo_panner().map_err(js_error)?;
        let stream = Stream::new(mixer, get, play, &request, &volume)?;
        volume.gain().set_value(0.);
        pan.pan().set_value(request.pan as f32);
        volume.connect_with_audio_node(&duck).map_err(js_error)?;
        duck.connect_with_audio_node(&pan).map_err(js_error)?;
        pan.connect_with_audio_node(&mixer.buses[request.group as usize])
            .map_err(js_error)?;
        Ok(Self {
            request,
            phase: Phase::Live(stream),
            queue: VecDeque::new(),
            volume,
            duck,
            pan,
            committed: false,
            started: false,
            paused,
            fade_out: None,
        })
    }

    fn position(&self) -> Duration {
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

    fn maintain(&mut self, mixer: &Mixer, get: &Function, play: &Function, suspended: bool) {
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
                self.finish(MediaResult::Completed);
                return Ok(());
            };
            self.request.source = next.source;
            self.request.start_position = next.start_position;
            self.request.end_position = next.end_position;
            self.request.loop_region = next.loop_region;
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
                ramp(
                    &self.volume.gain(),
                    now,
                    self.request.volume,
                    self.request.fade_in,
                )?;
                self.request.fade_in = Duration::ZERO;
                self.started = true;
            }
        }
        Ok(())
    }

    fn finish(&mut self, result: MediaResult) {
        self.phase = Phase::Done(result);
        self.queue.clear();
    }
}

struct BrowserAudio {
    context: Function,
    get_media_element: Function,
    play_media: Function,
    videos: Videos,
    mixer: Option<Mixer>,
    levels: [f64; MASTER + 1],
    tracks: BTreeMap<MediaId, Track>,
    next_id: u64,
    suspended: bool,
    closed: bool,
}

impl BrowserAudio {
    fn allocate_id(&mut self) -> Result<MediaId, String> {
        if self.closed {
            return Err("Web media is closed".into());
        }
        if self.mixer.is_none() {
            self.mixer = Some(Mixer::new(&self.context, &self.levels).map_err(js_error)?);
        }
        self.next_id += 1;
        Ok(MediaId(self.next_id))
    }
}

impl MediaBackend for BrowserAudio {
    fn play_audio(&mut self, request: AudioRequest, paused: bool) -> Result<MediaId, String> {
        if self.tracks.len() >= MAX_TRACKS {
            return Err("All 32 Web audio tracks are in use".into());
        }
        if !request.rate.is_valid()
            || !(-1.0..=1.).contains(&request.pan)
            || !(0.0..=f64::from(f32::MAX)).contains(&request.volume)
        {
            return Err("Invalid audio rate, pan or volume".into());
        }
        let id = self.allocate_id()?;
        let track = Track::new(
            self.mixer.as_ref().unwrap(),
            &self.get_media_element,
            &self.play_media,
            request,
            paused,
        )?;
        self.tracks.insert(id, track);
        Ok(id)
    }

    fn play_video(&mut self, request: VideoRequest, paused: bool) -> Result<MediaId, String> {
        let id = self.allocate_id()?;
        self.videos
            .play(id, request, paused, self.mixer.as_ref().unwrap())?;
        Ok(id)
    }

    fn restore_video(&mut self, state: VideoPlaybackState) -> Result<MediaId, String> {
        let id = self.allocate_id()?;
        self.videos
            .restore(id, state, self.mixer.as_ref().unwrap())?;
        Ok(id)
    }

    fn take_video_frame(&mut self, id: MediaId) -> Option<ResourceLease> {
        self.videos.take_video_frame(id)
    }

    fn commit_audio(&mut self, id: MediaId) {
        if let Some(track) = self.tracks.get_mut(&id) {
            track.committed = true;
            // Start short effects in the initiating turn without waiting for a frame.
            track.maintain(
                self.mixer.as_ref().unwrap(),
                &self.get_media_element,
                &self.play_media,
                self.suspended,
            );
        }
    }

    fn queue_audio(&mut self, id: MediaId, item: AudioQueueItem) -> Result<(), String> {
        let track = self.tracks.get_mut(&id).ok_or("Missing audio track")?;
        let Phase::Live(stream) = &track.phase else {
            return Err("Audio track has ended".into());
        };
        if track.queue.len() >= MAX_QUEUE {
            return Err("Audio queue is full".into());
        }
        if track.queue.is_empty() && track.request.loop_region.is_some() {
            stream.element.set_loop(false);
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
        if self.videos.contains(id) {
            return self.videos.snapshot(id);
        }
        let track = self.tracks.get(&id).ok_or("Missing audio track")?;
        let mut request = track.request.clone();
        request.start_position = track.position();
        Ok(MediaPlayback::Audio(AudioPlayback {
            request,
            queue: track.queue.iter().cloned().collect(),
            paused: track.paused,
            result: match &track.phase {
                Phase::Done(result) => Some(result.clone()),
                Phase::Live(_) => None,
            },
        }))
    }

    fn position(&self, id: MediaId) -> Option<Duration> {
        self.tracks
            .get(&id)
            .map(Track::position)
            .or_else(|| self.videos.position(id))
    }

    fn command(&mut self, id: MediaId, command: MediaCommand) -> Result<(), String> {
        if self.videos.contains(id) {
            return self.videos.command(id, command);
        }
        let Some(track) = self.tracks.get_mut(&id) else {
            return Ok(());
        };
        let now = self.mixer.as_ref().unwrap().context.current_time();
        track.observe(now);
        let Phase::Live(stream) = &mut track.phase else {
            return Ok(());
        };
        match command {
            MediaCommand::Seek(position) => {
                let ended = stream.element.ended();
                stream.element.set_current_time(position.as_secs_f64());
                if ended {
                    stream.clock = None;
                }
                track.request.start_position = position;
            }
            MediaCommand::Stop => track.finish(MediaResult::Stopped),
            MediaCommand::Pause => {
                stream.pause()?;
                track.paused = true;
            }
            MediaCommand::Resume => track.paused = false,
            MediaCommand::Finish => return Err("finish is only available for video".into()),
            MediaCommand::Volume { value, duration } => {
                if !(0.0..=f64::from(f32::MAX)).contains(&value) {
                    return Err("Invalid audio volume".into());
                }
                ramp(&track.volume.gain(), now, value, duration)?;
                track.request.volume = value;
            }
            MediaCommand::Pan { value, duration } => {
                if !(-1.0..=1.).contains(&value) {
                    return Err("Invalid audio pan".into());
                }
                ramp(&track.pan.pan(), now, value, duration)?;
                track.request.pan = value;
            }
            MediaCommand::Rate { value, duration } => {
                let rate = track.request.rate.change(value, duration);
                if !rate.is_valid() {
                    return Err("Invalid audio rate".into());
                }
                stream.element.set_playback_rate(rate.value);
                track.request.rate = rate;
            }
            MediaCommand::FadeOut(duration) => {
                if stream.clock.is_some() && !duration.is_zero() {
                    ramp(&track.volume.gain(), now, 0., duration)?;
                    track.fade_out = Some(duration);
                } else {
                    track.finish(MediaResult::Stopped);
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
        if !(0.0..=f64::from(f32::MAX)).contains(&value) {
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
        let track = self.tracks.get(&id).ok_or("Missing audio track")?;
        let now = self.mixer.as_ref().unwrap().context.current_time();
        ramp(&track.duck.gain(), now, gain, duration)
    }

    fn cancel(&mut self, id: MediaId) {
        if self.tracks.remove(&id).is_none() {
            self.videos.cancel(id);
        }
    }

    fn maintain(&mut self, _: Duration) {
        let Some(mixer) = &self.mixer else { return };
        self.videos.maintain();
        for track in self.tracks.values_mut() {
            track.maintain(
                mixer,
                &self.get_media_element,
                &self.play_media,
                self.suspended,
            );
        }
    }

    fn take_result(&mut self, id: MediaId) -> Option<MediaCompletion> {
        if self.videos.contains(id) {
            return self.videos.take_result(id);
        }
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
        let video = self.videos.poll_after();
        if self.tracks.is_empty() {
            return video;
        }
        let audio = Duration::from_millis(16);
        Some(video.map_or(audio, |duration| duration.min(audio)))
    }

    fn suspend(&mut self) {
        self.suspended = true;
        self.videos.suspend();
        if let Some(mixer) = &self.mixer {
            let now = mixer.context.current_time();
            for track in self.tracks.values_mut() {
                track.observe(now);
                if let Phase::Live(stream) = &mut track.phase
                    && let Err(error) = stream.pause()
                {
                    track.finish(MediaResult::Failed(error));
                }
            }
        }
    }

    fn resume(&mut self) {
        self.suspended = false;
        self.videos.resume();
    }

    fn close(&mut self) {
        self.closed = true;
        self.tracks.clear();
        self.videos.close();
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
