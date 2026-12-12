//! Browser video transport. Keep DOM handles in this adapter and hand immutable
//! RGBA leases to the same stage image path used by the other video backends.
use crate::audio::{Mixer, element_error, get_element, play_element};
use js_sys::{Function, Object, Reflect};
use reel_core::{
    budget::{BudgetCategory, BudgetPool, OwnedBytes, QueueLimits},
    identity::{AssetKey, ContentVersion, ResourceVersion},
};
use reel_engine::{
    media::{MediaCommand, MediaCompletion, MediaId, MediaPlayback, MediaResult},
    video::{VideoPlaybackState, VideoRequest},
};
use reel_ui::{
    peniko::{ImageAlphaType, ImageFormat},
    resources::{ColorEncoding, ResourceLease, ResourceRegistry},
};
use std::{cell::Cell, collections::BTreeMap, rc::Rc, time::Duration};
use wasm_bindgen::{JsCast, JsValue};
use web_sys::{
    CanvasRenderingContext2d, GainNode, HtmlCanvasElement, HtmlMediaElement, HtmlVideoElement,
    MediaElementAudioSourceNode,
};

const MAX_VIDEOS: usize = 4;

// Live and restoring stories can overlap. The last stage or render lease keeps
// the pixel reservation alive even after the browser decoder has been released.
#[derive(Clone)]
pub(super) struct VideoBudget {
    frames: BudgetPool,
    serial: Rc<Cell<u64>>,
}

impl Default for VideoBudget {
    fn default() -> Self {
        Self {
            frames: BudgetPool::new(
                BudgetCategory::CpuOutput,
                QueueLimits {
                    max_requests: u32::MAX,
                    max_bytes: 128 << 20,
                },
            ),
            serial: Rc::default(),
        }
    }
}

fn js_error(error: JsValue) -> String {
    format!("Web video: {}", crate::browser_message(error))
}

// Reuse a single readback surface. No video-sized allocation or canvas resize
// is needed for a repeated frame, including a paused poster.
struct Reader {
    canvas: HtmlCanvasElement,
    context: CanvasRenderingContext2d,
}

impl Reader {
    fn new() -> Result<Self, String> {
        let document = web_sys::window()
            .and_then(|window| window.document())
            .ok_or("video requires a browser document")?;
        let canvas: HtmlCanvasElement = document
            .create_element("canvas")
            .map_err(js_error)?
            .dyn_into()
            .map_err(|_| "cannot create video canvas")?;
        let options = Object::new();
        Reflect::set(&options, &"willReadFrequently".into(), &JsValue::TRUE).map_err(js_error)?;
        let context = canvas
            .get_context_with_context_options("2d", &options)
            .map_err(js_error)?
            .ok_or("no 2D canvas for video")?
            .dyn_into()
            .map_err(|_| "invalid canvas context")?;
        Ok(Self { canvas, context })
    }

    fn read(
        &self,
        element: &HtmlVideoElement,
        source: &str,
        budget: &VideoBudget,
    ) -> Result<ResourceLease, String> {
        let [width, height] = [element.video_width(), element.video_height()];
        if width == 0 || height == 0 {
            return Err("no video track or empty video picture".into());
        }
        let pixels = u64::from(width) * u64::from(height);
        let bytes = pixels.checked_mul(4).ok_or("video dimensions overflow")?;
        let ticket = budget
            .frames
            .reserve(bytes)
            .map_err(|_| "Web video exceeds the 128 MiB frame budget")?;
        if self.canvas.width() != width || self.canvas.height() != height {
            self.canvas.set_width(width);
            self.canvas.set_height(height);
        }
        // Preserve both halves of top_bottom. The stage shader applies the
        // layout together with clipping, effects, transitions and scaling.
        self.context
            .draw_image_with_html_video_element(element, 0., 0.)
            .map_err(js_error)?;
        let data = self
            .context
            .get_image_data(0., 0., f64::from(width), f64::from(height))
            .map_err(js_error)?;
        let pixels = OwnedBytes::new(data.data().0, ticket)
            .map_err(|_| "video frame exceeds its pixel reservation")?;

        // A browser can show a different frame at the same rounded currentTime.
        // Mint an identity per readback without hashing all of its pixels.
        let serial = budget
            .serial
            .get()
            .checked_add(1)
            .ok_or("video frame identity exhausted")?;
        budget.serial.set(serial);
        let mut version = ContentVersion([0; 32]);
        version.0[..8].copy_from_slice(&serial.to_le_bytes());
        let key = AssetKey(format!("{source}#video-frame"));
        let mut registry = ResourceRegistry::new(1, 1024 + key.0.capacity() as u64)
            .map_err(|error| format!("video descriptor: {error:?}"))?;
        let handle = registry
            .register_image(
                ResourceVersion { key, version },
                pixels,
                [width, height],
                ImageFormat::Rgba8,
                ImageAlphaType::Alpha,
                ColorEncoding::Srgb,
            )
            .map_err(|error| format!("video frame: {error:?}"))?;
        registry
            .acquire(handle)
            .map_err(|error| format!("video lease: {error:?}"))
    }
}

struct Decoder {
    element: HtmlVideoElement,
    control: Function,
    audio: MediaElementAudioSourceNode,
    gain: GainNode,
    // A requested play can be pending user activation even if the DOM reports
    // paused. Send an explicit pause to revoke any pending retry.
    playing: bool,
    seek_pending: bool,
    last_frame: Option<f64>,
}

impl Decoder {
    fn play(&mut self, playing: bool) -> Result<(), String> {
        if self.playing != playing {
            play_element(&self.control, &self.element, Some(playing))?;
            self.playing = playing;
        }
        Ok(())
    }
}

impl Drop for Decoder {
    fn drop(&mut self) {
        let _ = play_element(&self.control, &self.element, None);
        let _ = self.audio.disconnect();
        let _ = self.gain.disconnect();
    }
}

struct Movie {
    // A restored terminal activity keeps its result while decoding its final
    // picture. Only a retired decoder makes the result available to the VM.
    state: VideoPlaybackState,
    decoder: Option<Decoder>,
    frame: Option<ResourceLease>,
}

impl Movie {
    fn position(&self) -> Duration {
        if let Some(decoder) = &self.decoder
            && decoder.playing
            && !decoder.element.seeking()
            && let Ok(now) = Duration::try_from_secs_f64(decoder.element.current_time())
        {
            return self
                .state
                .request
                .end_position
                .map_or(now, |end| end.min(now));
        }
        self.state.position
    }

    fn finish(&mut self, result: MediaResult) {
        self.decoder = None;
        self.state.result = Some(result);
    }

    fn fail(&mut self, message: String) {
        self.finish(MediaResult::Failed(format!(
            "{}: {message}",
            self.state.request.source
        )));
    }

    fn pause(&mut self) -> Result<(), String> {
        self.state.position = self.position();
        if let Some(decoder) = &mut self.decoder {
            decoder.play(false)?;
        }
        Ok(())
    }

    fn seek(&mut self, position: Duration) -> Result<(), String> {
        if let Some(decoder) = &mut self.decoder {
            decoder.play(false)?;
            decoder.seek_pending = true;
            decoder.last_frame = None;
        }
        self.frame = None;
        self.state.position = position;
        Ok(())
    }

    fn maintain(
        &mut self,
        suspended: bool,
        reader: &Reader,
        budget: &VideoBudget,
    ) -> Result<(), String> {
        let Some(decoder) = &mut self.decoder else {
            return Ok(());
        };
        let element = &decoder.element;
        if let Some(error) = element_error(element) {
            return Err(error);
        }
        if element.ready_state() < HtmlMediaElement::HAVE_METADATA {
            return Ok(());
        }
        let duration = Duration::try_from_secs_f64(element.duration())
            .map_err(|_| "video must have a finite duration")?;
        let request = &self.state.request;
        let end = request.end_position.unwrap_or(duration).min(duration);
        if request.start_position >= end {
            return Err("video start must precede its end".into());
        }
        let poster = self.state.result.is_some();
        if decoder.seek_pending {
            // Coalesce all seeks issued during a single script turn. Keep the
            // requested cursor observable while the browser resolves keyframes.
            let target = if poster {
                self.state
                    .position
                    .min(end.saturating_sub(Duration::from_micros(1)))
            } else {
                self.state.position.min(end)
            };
            decoder.seek_pending = false;
            if element.current_time() != target.as_secs_f64() {
                Reflect::set(element, &"currentTime".into(), &target.as_secs_f64().into())
                    .map_err(js_error)?;
                return Ok(());
            }
        }
        if element.seeking() {
            return Ok(());
        }
        if decoder.playing {
            self.state.position = Duration::try_from_secs_f64(element.current_time())
                .map_err(|_| "invalid video position")?;
        }
        let finished = element.ended() || self.state.position >= end;
        if !poster && finished && request.looping {
            return self.seek(request.start_position);
        }
        if element.ready_state() >= HtmlMediaElement::HAVE_CURRENT_DATA
            && (poster || !finished || end == duration)
        {
            // requestVideoFrameCallback reports presented time. Decoder counters
            // can already include pictures that have not reached the screen.
            let stamp = Reflect::get(element, &"reelFrame".into())
                .map_err(js_error)?
                .as_f64()
                .unwrap_or_else(|| element.current_time());
            if decoder.last_frame.is_none()
                || (decoder.playing && decoder.last_frame != Some(stamp))
            {
                self.frame = Some(reader.read(element, &request.source, budget)?);
            }
            decoder.last_frame = Some(stamp);
            if poster {
                self.decoder = None;
                return Ok(());
            }
        }
        if !poster && finished {
            self.state.position = end;
            self.finish(MediaResult::Completed);
            return Ok(());
        }
        decoder.play(!suspended && !self.state.paused && !poster)
    }
}

pub(super) struct Videos {
    get_element: Function,
    play_media: Function,
    budget: VideoBudget,
    reader: Option<Reader>,
    movies: BTreeMap<MediaId, Movie>,
    suspended: bool,
}

impl Videos {
    pub(super) fn new(get_element: Function, play_media: Function, budget: VideoBudget) -> Self {
        Self {
            get_element,
            play_media,
            budget,
            reader: None,
            movies: BTreeMap::new(),
            suspended: false,
        }
    }

    pub(super) fn play(
        &mut self,
        id: MediaId,
        request: VideoRequest,
        paused: bool,
        mixer: &Mixer,
    ) -> Result<(), String> {
        self.restore(
            id,
            VideoPlaybackState {
                position: request.start_position,
                request,
                paused,
                result: None,
            },
            mixer,
        )
    }

    pub(super) fn restore(
        &mut self,
        id: MediaId,
        state: VideoPlaybackState,
        mixer: &Mixer,
    ) -> Result<(), String> {
        if self.movies.len() >= MAX_VIDEOS {
            return Err("all four Web video players are in use".into());
        }
        let request = &state.request;
        if !(0.0..=f64::from(f32::MAX)).contains(&request.volume) {
            return Err("video volume must be finite and nonnegative".into());
        }
        if self.reader.is_none() {
            self.reader = Some(Reader::new()?);
        }
        let element = get_element(&self.get_element, &request.source, true)?
            .dyn_into::<HtmlVideoElement>()
            .map_err(|media| {
                let _ = play_element(&self.play_media, &media, None);
                format!("{}: expected an HTML video element", request.source)
            })?;
        let (audio, gain) = mixer
            .connect_video(&element, request.volume)
            .map_err(|error| {
                let _ = play_element(&self.play_media, &element, None);
                format!("{}: {error}", request.source)
            })?;
        let decoder = Decoder {
            element,
            audio,
            gain,
            control: self.play_media.clone(),
            playing: false,
            seek_pending: true,
            last_frame: None,
        };
        self.movies.insert(
            id,
            Movie {
                state,
                decoder: Some(decoder),
                frame: None,
            },
        );
        Ok(())
    }

    pub(super) fn contains(&self, id: MediaId) -> bool {
        self.movies.contains_key(&id)
    }

    pub(super) fn snapshot(&self, id: MediaId) -> Result<MediaPlayback, String> {
        let movie = self.movies.get(&id).ok_or("missing Web video")?;
        let mut state = movie.state.clone();
        state.position = movie.position();
        Ok(MediaPlayback::Video(state))
    }

    pub(super) fn position(&self, id: MediaId) -> Option<Duration> {
        self.movies.get(&id).map(Movie::position)
    }

    pub(super) fn command(&mut self, id: MediaId, command: MediaCommand) -> Result<(), String> {
        let Some(movie) = self.movies.get_mut(&id) else {
            return Ok(());
        };
        if movie.state.result.is_some() {
            return Ok(());
        }
        match command {
            MediaCommand::Pause => {
                movie.pause()?;
                movie.state.paused = true;
            }
            MediaCommand::Resume => movie.state.paused = false,
            MediaCommand::Seek(position) => {
                if movie
                    .state
                    .request
                    .end_position
                    .is_some_and(|end| position >= end)
                {
                    return Err("video seek must precede the segment end".into());
                }
                movie.seek(position)?;
            }
            MediaCommand::Finish | MediaCommand::Stop => {
                if matches!(command, MediaCommand::Finish) && movie.state.request.looping {
                    return Err("finish is available for finite video playback".into());
                }
                movie.state.position = movie.position();
                movie.finish(if matches!(command, MediaCommand::Finish) {
                    MediaResult::Completed
                } else {
                    MediaResult::Stopped
                });
            }
            MediaCommand::Volume { value, duration } => {
                if !duration.is_zero() {
                    return Err("video volume envelopes are not installed".into());
                }
                if !(0.0..=f64::from(f32::MAX)).contains(&value) {
                    return Err("video volume must be finite and nonnegative".into());
                }
                if let Some(decoder) = &movie.decoder {
                    decoder.gain.gain().set_value(value as f32);
                }
                movie.state.request.volume = value;
            }
            MediaCommand::Rate { .. } => return Err("audio.rate requires an audio activity".into()),
            MediaCommand::Pan { .. } | MediaCommand::FadeOut(_) => {
                return Err("video pan and fade-out envelopes are not installed".into());
            }
        }
        Ok(())
    }

    pub(super) fn take_video_frame(&mut self, id: MediaId) -> Option<ResourceLease> {
        self.movies.get_mut(&id)?.frame.take()
    }

    pub(super) fn maintain(&mut self) {
        let Some(reader) = &self.reader else { return };
        for movie in self.movies.values_mut() {
            if let Err(error) = movie.maintain(self.suspended, reader, &self.budget) {
                movie.fail(error);
            }
        }
    }

    pub(super) fn take_result(&mut self, id: MediaId) -> Option<MediaCompletion> {
        let movie = self.movies.get_mut(&id)?;
        if movie.decoder.is_some() {
            return None;
        }
        let result = movie.state.result.take()?;
        let position = movie.state.position;
        self.cancel(id);
        Some(MediaCompletion { result, position })
    }

    pub(super) fn cancel(&mut self, id: MediaId) {
        self.movies.remove(&id);
        if self.movies.is_empty() {
            self.reader = None;
        }
    }

    pub(super) fn poll_after(&self) -> Option<Duration> {
        (!self.movies.is_empty()).then_some(Duration::from_millis(16))
    }

    pub(super) fn suspend(&mut self) {
        self.suspended = true;
        for movie in self.movies.values_mut() {
            if let Err(error) = movie.pause() {
                movie.fail(error);
            }
        }
    }

    pub(super) fn resume(&mut self) {
        self.suspended = false;
    }

    pub(super) fn close(&mut self) {
        self.movies.clear();
        self.reader = None;
    }
}
