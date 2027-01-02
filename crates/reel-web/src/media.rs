//! Browser media share one mixer, element provider and suspension state per session.
use crate::audio::{MASTER, Mixer, Track, js_error, ramp};
use crate::video::{VideoBudget, Videos};
use js_sys::Function;
use reel_engine::{
    audio::{AudioGroup, AudioQueueItem, AudioRequest},
    media::{MediaBackend, MediaCommand, MediaCompletion, MediaId, MediaResult, MediaRetirement},
    video::{VideoPlaybackState, VideoRequest},
};
use reel_ui::resources::ResourceLease;
use std::{collections::BTreeMap, time::Duration};

const MAX_TRACKS: usize = 32;

pub(super) fn factory(
    context: Function,
    get_media_element: Function,
    play_media: Function,
) -> impl Fn() -> Box<dyn MediaBackend> {
    // A restore candidate shares the device and frame budget with the running
    // session, but has its own buses, media elements and transport state.
    let video_budget = VideoBudget::default();
    move || {
        Box::new(BrowserMedia {
            context: context.clone(),
            get_media_element: get_media_element.clone(),
            play_media: play_media.clone(),
            videos: Videos::new(video_budget.clone()),
            mixer: None,
            levels: [1.; MASTER + 1],
            tracks: BTreeMap::new(),
            next_id: 0,
            suspended: false,
            closed: false,
        })
    }
}

struct BrowserMedia {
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

impl BrowserMedia {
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

impl MediaBackend for BrowserMedia {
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
        let state = VideoPlaybackState {
            position: request.start_position,
            request,
            paused,
            result: None,
        };
        let id = self.allocate_id()?;
        self.videos.open(
            id,
            state,
            self.mixer.as_ref().unwrap(),
            &self.get_media_element,
            &self.play_media,
        )?;
        Ok(id)
    }

    fn take_video_frame(&mut self, id: MediaId) -> Option<ResourceLease> {
        self.videos.take_video_frame(id)
    }

    fn audio_prepared(&self, id: MediaId) -> Result<bool, String> {
        self.tracks
            .get(&id)
            .ok_or("Missing audio track")?
            .prepared()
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

    fn check_audio_queue(&self, queued: usize) -> Result<(), String> {
        crate::audio::check_queue_capacity(queued)
    }

    fn queue_audio(&mut self, id: MediaId, item: AudioQueueItem) -> Result<(), String> {
        let track = self.tracks.get_mut(&id).ok_or("Missing audio track")?;
        track.queue(item)
    }

    fn started(&self, id: MediaId) -> Result<bool, &'static str> {
        self.tracks
            .get(&id)
            .map(|track| track.started)
            .ok_or("Missing audio track")
    }

    fn playhead(&self, id: MediaId) -> Option<(&str, Duration, u64)> {
        let source = self
            .tracks
            .get(&id)
            .map(Track::source)
            .or_else(|| self.videos.source(id))?;
        Some((
            source,
            self.position(id)?,
            self.tracks.get(&id).map_or(0, |t| t.item),
        ))
    }
    fn select_segment(&mut self, id: MediaId, item: u64, source: &str) -> bool {
        if item == 0 {
            return self.playhead(id).is_some_and(|(s, _, _)| s == source);
        }
        self.tracks.get_mut(&id).is_some_and(|t| {
            t.select_segment(
                item,
                source,
                self.mixer.as_ref().unwrap(),
                &self.get_media_element,
                &self.play_media,
            )
        })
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
        track.command(now, command)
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

    fn retire(&mut self, id: MediaId, reason: MediaRetirement) -> Option<MediaCompletion> {
        if let Some(track) = self.tracks.remove(&id) {
            return Some(MediaCompletion::new(reason.into(), track.position()));
        }
        Some(self.videos.remove(id)?.into_completion(reason.into()))
    }

    fn maintain(&mut self, _: Duration) {
        let Some(mixer) = &self.mixer else { return };
        self.videos.maintain(self.suspended);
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
        let completion = self.tracks.get(&id)?.completion()?;
        self.tracks.remove(&id);
        Some(completion)
    }

    fn poll_after(&self) -> Option<Duration> {
        (!self.tracks.is_empty() || !self.videos.is_empty()).then_some(Duration::from_millis(16))
    }

    fn suspend(&mut self) {
        self.suspended = true;
        self.videos.suspend();
        if let Some(mixer) = &self.mixer {
            let now = mixer.context.current_time();
            for track in self.tracks.values_mut() {
                if let Err(error) = track.suspend(now) {
                    track.finish(MediaResult::Failed(error));
                }
            }
        }
    }

    fn resume(&mut self) {
        self.suspended = false;
    }

    fn close(&mut self) {
        if self.closed {
            return;
        }
        self.closed = true;
        self.tracks.clear();
        self.videos.close();
        self.mixer = None;
    }

    fn poll_cleanup(&mut self) -> Result<bool, String> {
        Ok(true)
    }
}

impl Drop for BrowserMedia {
    fn drop(&mut self) {
        self.close();
    }
}
