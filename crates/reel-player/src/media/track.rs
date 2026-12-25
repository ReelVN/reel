//! One logical audio track owns its controls and terminal. A queued clip keeps
//! its source and deadline until the mixer cursor actually reaches it.
use super::*;
use reel_core::io::ReadDeadline;
use reel_media::MediaId as Voice;

pub(super) struct Entry {
    pub(super) current: Clip,
    pub(super) phase: Phase,
    pub(super) queue: VecDeque<Segment>,
    pub(super) startup: Startup,
    pub(super) paused: bool,
    group: AudioGroup,
    volume: f64,
    pan: f64,
    rate: AudioRate,
    fade_in: Duration,
    ducking: f64,
    queue_storage: Option<BudgetTicket>,
    _storage: BudgetTicket,
}

pub(super) enum Phase {
    Preparing(Preparation),
    Attached(Voice),
    Done(MediaResult),
}

// Terminal delivery must preserve whether the mixer accepted startup,
// including an activity stopped while its initial batch was still held.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(super) enum Startup {
    Uncommitted,
    Waiting(u64),
    Started,
}

pub(super) struct Segment {
    clip: Clip,
    // None once submitted. The mixer may still be holding the initial batch.
    pub(super) pending: Option<Preparation>,
}

pub(super) struct Clip {
    pub(super) item: u64,
    key: u64,
    request: AudioQueueItem,
    version: Option<reel_core::identity::ContentVersion>,
    start: Duration,
    deadline: Option<ReadDeadline>,
    storage: BudgetTicket,
}

#[derive(Default)]
pub(super) enum Preparation {
    #[default]
    Waiting,
    Decoding(StreamControl),
    Ready(Box<Prepared>),
}

pub(super) struct Prepared {
    version: ResourceVersion,
    sound: DecodedSound,
}

impl Clip {
    fn same_source(&self, other: &Self) -> bool {
        self.version.is_some()
            && self.version == other.version
            && self.request.source == other.request.source
            && self.start == other.start
            && self.request.end_position == other.request.end_position
            && self.request.loop_region == other.request.loop_region
    }
    fn new(
        pool: &BudgetPool,
        key: u64,
        item: u64,
        request: AudioQueueItem,
    ) -> Result<Self, String> {
        let storage = pool
            .reserve(request.source.capacity() as u64)
            .map_err(|error| error.message)?;
        Ok(Self {
            item,
            key,
            version: None,
            start: request.start_position,
            request,
            deadline: None,
            storage,
        })
    }

    fn resolve(&mut self, pending: &mut Preparation, event: Decoded) -> Result<(), String> {
        if !matches!(pending, Preparation::Decoding(_)) {
            return Ok(());
        }
        let request = &mut self.request;
        let sound = event
            .sound
            .and_then(|sound| {
                sound
                    .with_playback(
                        request.start_position,
                        request.end_position,
                        request.loop_region,
                    )
                    .map_err(|error| error.to_string())
            })
            .map_err(|error| format!("{}: {error}", request.source))?;
        let version = event.version.ok_or("audio resource version unavailable")?;
        let prepared_bytes = size_of::<Prepared>() as u64 + version.key.0.capacity() as u64;
        self.storage
            .resize(request.source.capacity() as u64 + prepared_bytes)
            .map_err(|error| format!("{}: {}", request.source, error.message))?;
        self.version = Some(version.version);
        request.start_position = sound.start_position();
        *pending = Preparation::Ready(Box::new(Prepared { version, sound }));
        Ok(())
    }

    fn release_prepared(&mut self) {
        self.storage
            .resize(self.request.source.capacity() as u64)
            .expect("releasing prepared audio only shrinks the source ticket");
    }
}

impl Preparation {
    fn cancel(&self, worker: &mut Worker<Decode, Decoded>, key: u64) {
        if let Self::Decoding(control) = self {
            control.cancel();
            worker.cancel(key);
        }
    }

    fn take_ready(&mut self) -> Option<Box<Prepared>> {
        match std::mem::take(self) {
            Self::Ready(prepared) => Some(prepared),
            pending => {
                *self = pending;
                None
            }
        }
    }
}

struct SegmentLoader<'a> {
    assets: &'a Assets,
    worker: &'a mut Worker<Decode, Decoded>,
    pcm: &'a BudgetPool,
    options: &'a MediaOptions,
}

impl SegmentLoader<'_> {
    fn submit(
        &mut self,
        id: MediaId,
        clip: &mut Clip,
        pending: &mut Preparation,
    ) -> Result<(), String> {
        if !matches!(pending, Preparation::Waiting) {
            return Ok(());
        }
        let source = &clip.request.source;
        let (control, reader) = self
            .assets
            .stream(source.clone())
            .map_err(|error| format!("{source}: {error}"))?;
        let deadline = control.read_deadline();
        deadline.pause(true);
        let request = Decode {
            id,
            item: clip.item,
            reader,
            control: control.clone(),
            pool: self.pcm.clone(),
            threshold: self.options.static_pcm_threshold_bytes,
            window: self.options.stream_window_frames,
        };
        match self.worker.accept(clip.key, request, 0, Priority::Visible) {
            Ok(()) => {
                clip.deadline = Some(deadline);
                *pending = Preparation::Decoding(control);
                Ok(())
            }
            Err(error) => {
                control.cancel();
                // A cancelled decode may still occupy the lane until its terminal arrives.
                if error.reason.code == RejectCode::Busy {
                    return Ok(());
                }
                Err(format!("{source}: {}", error.reason.message))
            }
        }
    }
}

impl Entry {
    pub(super) fn new(
        id: MediaId,
        request: AudioRequest,
        paused: bool,
        pool: &BudgetPool,
    ) -> Result<Self, String> {
        let AudioRequest {
            source,
            start_position,
            end_position,
            loop_region,
            group,
            volume,
            pan,
            rate,
            fade_in,
        } = request;
        let storage = pool
            .reserve(size_of::<Self>() as u64)
            .map_err(|error| error.message)?;
        let current = Clip::new(
            pool,
            id.0,
            0,
            AudioQueueItem {
                source,
                start_position,
                end_position,
                loop_region,
            },
        )?;
        Ok(Self {
            current,
            phase: Phase::Preparing(Preparation::Waiting),
            queue: VecDeque::new(),
            startup: Startup::Uncommitted,
            paused,
            group,
            volume,
            pan,
            rate,
            fade_in,
            ducking: 1.,
            queue_storage: None,
            _storage: storage,
        })
    }

    pub(super) fn voice(&self) -> Option<Voice> {
        match self.phase {
            Phase::Attached(media) => Some(media),
            _ => None,
        }
    }

    pub(super) fn position(&self) -> Duration {
        self.current.request.start_position
    }

    fn tail(&self) -> u64 {
        self.queue
            .back()
            .map_or(self.current.item, |segment| segment.clip.item)
    }

    pub(super) fn prepared(&self) -> Result<bool, String> {
        match &self.phase {
            Phase::Done(MediaResult::Failed(error)) => Err(error.clone()),
            Phase::Done(_) => Err("audio was stopped before presentation".into()),
            Phase::Preparing(Preparation::Ready(_)) | Phase::Attached(_) => Ok(self
                .queue
                .iter()
                .all(|s| matches!(s.pending, None | Some(Preparation::Ready(_))))),
            _ => Ok(false),
        }
    }
    pub(super) fn same_music(&self, target: &Self) -> bool {
        self.group == AudioGroup::Music
            && target.group == self.group
            && self.started()
            && !matches!(self.phase, Phase::Done(_))
            && self.paused == target.paused
            && self.rate == target.rate
            && self.fade_in == target.fade_in
            && self.volume == target.volume
            && self.pan == target.pan
            && self.ducking == target.ducking
            && self.current.same_source(&target.current)
            && self.queue.len() == target.queue.len()
            && self
                .queue
                .iter()
                .zip(&target.queue)
                .all(|(a, b)| a.clip.same_source(&b.clip))
    }

    pub(super) fn commit(&mut self) {
        if self.startup == Startup::Uncommitted {
            self.startup = Startup::Waiting(self.tail());
        }
    }

    pub(super) fn started(&self) -> bool {
        self.startup == Startup::Started
    }

    pub(super) fn enqueue(
        &mut self,
        request: AudioQueueItem,
        key: u64,
        limit: usize,
        pool: &BudgetPool,
        output: &mut SessionOutput,
    ) -> Result<(), String> {
        if matches!(self.phase, Phase::Done(_)) {
            return Err("audio has ended".into());
        }
        if self.queue.len() >= limit {
            return Err("audio segment capacity exhausted".into());
        }
        let item = self
            .tail()
            .checked_add(1)
            .ok_or("audio segment identity exhausted")?;
        let clip = Clip::new(pool, key, item, request)?;
        // Keep the previous allocation and its ticket intact until both the
        // replacement and the announcement succeed.
        let replacement = if self.queue.len() == self.queue.capacity() {
            let capacity = self.queue.len().saturating_mul(2).max(1).min(limit);
            let layout = std::alloc::Layout::array::<Segment>(capacity)
                .map_err(|_| "audio segment capacity overflow")?;
            let mut ticket = pool
                .reserve(layout.size() as u64)
                .map_err(|error| error.message)?;
            let mut queue = VecDeque::<Segment>::new();
            queue
                .try_reserve_exact(capacity)
                .map_err(|error| error.to_string())?;
            ticket
                .resize((queue.capacity() * size_of::<Segment>()) as u64)
                .map_err(|error| error.message)?;
            Some((queue, ticket))
        } else {
            None
        };
        if let Some(media) = self.voice() {
            output
                .controls()
                .announce(media, item)
                .map_err(|error| error.to_string())?;
        }
        if let Some((mut queue, ticket)) = replacement {
            queue.append(&mut self.queue);
            self.queue = queue;
            self.queue_storage = Some(ticket);
        }
        self.queue.push_back(Segment {
            clip,
            pending: Some(Preparation::Waiting),
        });
        Ok(())
    }

    fn release_queue(&mut self) {
        self.queue = VecDeque::new();
        self.queue_storage = None;
    }

    fn discard_from(&mut self, first: usize, worker: &mut Worker<Decode, Decoded>) {
        for segment in self.queue.drain(first..) {
            if let Some(pending) = segment.pending {
                pending.cancel(worker, segment.clip.key);
            }
        }
        if self.queue.is_empty() {
            self.release_queue();
        }
    }

    fn advance_to(&mut self, item: u64, position_seconds: f64, rate: AudioRate) {
        if item > self.current.item {
            while self
                .queue
                .front()
                .is_some_and(|segment| segment.clip.item <= item)
            {
                let segment = self.queue.pop_front().unwrap();
                debug_assert!(segment.pending.is_none());
                self.current = segment.clip;
            }
            if self.queue.is_empty() {
                self.release_queue();
            }
        }
        self.current.request.start_position = Duration::from_secs_f64(position_seconds);
        self.rate = rate;
    }

    fn observe(&mut self, output: &SessionOutput) {
        if let Some(media) = self.voice()
            && let Some(state) = output.service().and_then(|service| service.snapshot(media))
        {
            self.advance_to(state.item, state.position_seconds, state.rate);
        }
    }

    pub(super) fn refresh_deadline(&self, suspended: bool) {
        if let Some(deadline) = &self.current.deadline {
            deadline.rate(self.rate.value.max(self.rate.target));
            deadline.pause(suspended || self.paused || !self.started() || self.voice().is_none());
        }
    }

    pub(super) fn select_segment(
        &mut self,
        item: u64,
        source: &str,
        worker: &mut Worker<Decode, Decoded>,
    ) -> bool {
        let Phase::Preparing(pending) = &mut self.phase else {
            return false;
        };
        let Some(index) = self
            .queue
            .iter()
            .position(|s| s.clip.item == item && s.clip.request.source == source)
        else {
            return false;
        };
        for _ in 0..=index {
            pending.cancel(worker, self.current.key);
            let next = self.queue.pop_front().unwrap();
            *pending = next.pending.expect("held segment");
            self.current = next.clip;
        }
        if self.queue.is_empty() {
            self.release_queue();
        }
        true
    }
    pub(super) fn playhead(&self, output: &SessionOutput) -> Option<(&str, Duration, u64)> {
        let Some(voice) = self.voice() else {
            return Some((
                &self.current.request.source,
                self.position(),
                self.current.item,
            ));
        };
        let cursor = output.service()?.snapshot(voice)?;
        let clip = if cursor.item <= self.current.item {
            &self.current
        } else {
            &self.queue.iter().find(|s| s.clip.item == cursor.item)?.clip
        };
        Some((
            &clip.request.source,
            Duration::from_secs_f64(cursor.position_seconds),
            clip.item,
        ))
    }
    fn resolve(&mut self, event: Decoded) -> Result<(), String> {
        if event.item == self.current.item
            && let Phase::Preparing(pending) = &mut self.phase
        {
            return self.current.resolve(pending, event);
        }
        if let Some(segment) = self
            .queue
            .iter_mut()
            .find(|segment| segment.clip.item == event.item)
            && let Some(pending) = &mut segment.pending
        {
            return segment.clip.resolve(pending, event);
        }
        Ok(())
    }

    fn attach(&mut self, output: &mut SessionOutput) -> Result<Option<Voice>, String> {
        let Phase::Preparing(pending) = &mut self.phase else {
            return Ok(None);
        };
        let Some(mut prepared) = pending.take_ready() else {
            return Ok(None);
        };
        let Prepared { version, sound } = *prepared;
        let sound = sound
            .with_playback_rate(self.rate.value)
            .expect("rate validated at activity admission")
            .with_volume_db(db(self.volume))
            .with_pan(self.pan as f32)
            .with_fade_in(self.fade_in);
        let owner = output.owner();
        let service = output.controls();
        let media = match service.play_held(AudioActivityRequest {
            epoch: service.epoch(),
            owner,
            resource: version,
            group: self.group,
            sound,
        }) {
            Ok(media) => media,
            Err(error)
                if matches!(
                    error.reason.code,
                    RejectCode::Busy | RejectCode::Unavailable
                ) =>
            {
                *prepared = Prepared {
                    version: error.request.resource,
                    sound: error.request.sound,
                };
                *pending = Preparation::Ready(prepared);
                return Ok(None);
            }
            Err(error) => return Err(error.reason.message),
        };
        self.phase = Phase::Attached(media);
        self.current.release_prepared();
        if self.ducking != 1. {
            service
                .set_ducking_db(media, db(self.ducking), Duration::ZERO)
                .map_err(|error| error.to_string())?;
        }
        if !self.rate.remaining.is_zero() {
            service
                .set_playback_rate(media, self.rate.target, self.rate.remaining)
                .map_err(|error| error.to_string())?;
        }
        if !self.queue.is_empty() {
            service
                .announce(media, self.tail())
                .map_err(|error| error.to_string())?;
        }
        Ok(Some(media))
    }

    fn maintain(
        &mut self,
        id: MediaId,
        loader: &mut SegmentLoader<'_>,
        output: &mut SessionOutput,
        suspended: bool,
    ) -> Result<Option<Voice>, String> {
        if matches!(self.phase, Phase::Done(_)) {
            return Ok(None);
        }
        self.observe(output);
        if let Phase::Preparing(pending) = &mut self.phase {
            loader.submit(id, &mut self.current, pending)?;
        }
        let attached = if self.paused {
            None
        } else {
            self.attach(output)?
        };
        let mut accepting = self.voice();
        let mut submitted = self.current.item;
        for segment in &mut self.queue {
            if let Some(pending) = &mut segment.pending {
                loader.submit(id, &mut segment.clip, pending)?;
            }
            // Decode later items independently, but only submit the ready prefix.
            if let Some(media) = accepting {
                if segment.submit(media, output.controls())? {
                    submitted = segment.clip.item;
                } else {
                    accepting = None;
                }
            }
        }
        if let Startup::Waiting(tail) = self.startup
            && tail <= submitted
            && !self.paused
            && let Some(media) = self.voice()
            && output.controls().start(media)
        {
            self.startup = Startup::Started;
        }
        self.refresh_deadline(suspended);
        Ok(attached)
    }

    fn finish(&mut self, worker: &mut Worker<Decode, Decoded>, result: MediaResult) {
        if let Phase::Preparing(pending) = &self.phase {
            pending.cancel(worker, self.current.key);
        }
        self.discard_from(0, worker);
        self.phase = Phase::Done(result);
        self.current.release_prepared();
        if let Some(deadline) = self.current.deadline.take() {
            deadline.pause(true);
        }
    }

    fn fail(
        &mut self,
        error: String,
        worker: &mut Worker<Decode, Decoded>,
        output: &mut SessionOutput,
        playing: &mut BTreeMap<u64, MediaId>,
    ) {
        if let Some(media) = self.voice() {
            output.controls().stop(media);
            self.observe(output);
            playing.remove(&media.0);
        }
        self.finish(worker, MediaResult::Failed(error));
    }

    fn stop(&mut self, output: &mut SessionOutput, worker: &mut Worker<Decode, Decoded>) {
        match self.phase {
            Phase::Preparing(_) => self.finish(worker, MediaResult::Stopped),
            Phase::Attached(media) => {
                // The activity service owns the final cursor and terminal once attached.
                output.controls().stop(media);
                self.observe(output);
                self.discard_from(0, worker);
            }
            Phase::Done(_) => {}
        }
    }

    pub(super) fn command(
        &mut self,
        command: MediaCommand,
        output: &mut SessionOutput,
        worker: &mut Worker<Decode, Decoded>,
        suspended: bool,
    ) -> Result<(), String> {
        self.observe(output);
        if matches!(self.phase, Phase::Done(_)) {
            return Ok(());
        }
        match command {
            MediaCommand::Seek(position) => {
                self.current.request.start_position = match &mut self.phase {
                    Phase::Preparing(Preparation::Ready(prepared)) => prepared.sound.seek(position),
                    Phase::Attached(media) => output
                        .controls()
                        .seek(*media, position)
                        .map_err(|e| e.to_string())?,
                    _ => position,
                };
            }
            MediaCommand::Volume {
                value: volume,
                duration,
            } => {
                if !volume.is_finite() || volume < 0. {
                    return Err("audio volume must be finite and nonnegative".into());
                }
                if let Phase::Attached(media) = self.phase {
                    output
                        .controls()
                        .set_volume_db(media, db(volume), duration)
                        .map_err(|e| e.to_string())?;
                }
                self.volume = volume;
            }
            MediaCommand::Pan { value, duration } => {
                if !(-1.0..=1.0).contains(&value) {
                    return Err("audio pan must be between -1 and 1".into());
                }
                if let Phase::Attached(media) = self.phase {
                    output
                        .controls()
                        .set_pan(media, value as f32, duration)
                        .map_err(|e| e.to_string())?;
                }
                self.pan = value;
            }
            MediaCommand::Rate { value, duration } => {
                let value = f64::from(value);
                if let Phase::Attached(media) = self.phase {
                    output
                        .controls()
                        .set_playback_rate(media, value, duration)
                        .map_err(|error| error.to_string())?;
                }
                self.rate = self.rate.change(value, duration);
            }
            MediaCommand::FadeOut(duration) => {
                if !duration.is_zero()
                    && self.started()
                    && !self.paused
                    && let Phase::Attached(media) = self.phase
                {
                    output.controls().fade_out(media, duration);
                    // A fading voice must not take ownership of a new music slot.
                    self.current.version = None;
                    // No new handoffs are accepted after a fade begins. Only
                    // the submitted prefix can still become the audible clip.
                    let submitted = self
                        .queue
                        .partition_point(|segment| segment.pending.is_none());
                    self.discard_from(submitted, worker);
                } else {
                    self.stop(output, worker);
                    return Ok(());
                }
            }
            MediaCommand::Pause | MediaCommand::Resume => {
                self.paused = matches!(command, MediaCommand::Pause);
                if let Phase::Attached(media) = self.phase {
                    let service = output.controls();
                    if self.paused {
                        service.pause(media);
                    } else {
                        service.resume(media);
                    }
                }
            }
            MediaCommand::Stop => {
                self.stop(output, worker);
                return Ok(());
            }
            MediaCommand::Finish => {
                return Err("finish is available for finite video playback".into());
            }
        }
        self.refresh_deadline(suspended);
        Ok(())
    }

    pub(super) fn duck(
        &mut self,
        output: &mut SessionOutput,
        gain: f64,
        duration: Duration,
    ) -> Result<(), String> {
        if let Some(media) = self.voice() {
            output
                .controls()
                .set_ducking_db(media, db(gain), duration)
                .map_err(|error| error.to_string())?;
        }
        self.ducking = gain;
        Ok(())
    }
}

impl Segment {
    /// True once the mixer owns the sound, even before its first audible sample.
    fn submit(&mut self, media: Voice, service: &mut AudioActivityService) -> Result<bool, String> {
        let Some(pending) = &mut self.pending else {
            return Ok(true);
        };
        let Some(mut prepared) = pending.take_ready() else {
            return Ok(false);
        };
        match service.queue(media, self.clip.item, prepared.sound) {
            Ok(()) => {
                self.pending = None;
                self.clip.release_prepared();
                Ok(true)
            }
            Err(error) if error.reason.code == RejectCode::Busy => {
                prepared.sound = error.request;
                *pending = Preparation::Ready(prepared);
                Ok(false)
            }
            Err(error) => Err(error.reason.message),
        }
    }
}

impl MediaPlayer {
    pub(super) fn output_failure(&mut self) {
        let Some(message) = self.audio.poll_failure() else {
            return;
        };
        for entry in self.entries.values_mut() {
            match entry.phase {
                Phase::Preparing(_) => {
                    entry.finish(&mut self.worker, MediaResult::Failed(message.clone()));
                }
                Phase::Attached(_) => {
                    // The output service has already settled attached activities.
                    entry.observe(&self.audio);
                    entry.discard_from(0, &mut self.worker);
                }
                Phase::Done(_) => {}
            }
        }
    }

    pub(super) fn retire_audio(&mut self, id: MediaId) -> Option<Duration> {
        let mut entry = self.entries.remove(&id)?;
        entry.stop(&mut self.audio, &mut self.worker);
        if let Some(media) = entry.voice() {
            self.playing.remove(&media.0);
        }
        Some(entry.position())
    }

    pub(super) fn maintain_tracks(&mut self) {
        self.resolve_decodes();
        self.advance_tracks();
        self.drain_activities();
    }

    pub(super) fn resolve_decodes(&mut self) {
        let _timing = reel_core::profile::Scope::new(reel_core::profile::Phase::MediaDecoded);
        self.worker.poll(&mut self.decoded, MAINTENANCE_BATCH);
        for event in self.decoded.drain(..) {
            if let Some(entry) = self.entries.get_mut(&event.id)
                && let Err(error) = entry.resolve(event)
            {
                entry.fail(error, &mut self.worker, &mut self.audio, &mut self.playing);
            }
        }
    }

    fn advance_tracks(&mut self) {
        use std::ops::Bound::{Excluded, Unbounded};
        let _timing = reel_core::profile::Scope::new(reel_core::profile::Phase::MediaActivities);
        let mut start = self.cursor.map_or(Unbounded, Excluded);
        if self.entries.range((start, Unbounded)).next().is_none() {
            start = Unbounded;
        }
        let mut loader = SegmentLoader {
            assets: &self.assets,
            worker: &mut self.worker,
            pcm: &self.pcm,
            options: &self.options,
        };
        for (&id, entry) in self
            .entries
            .range_mut((start, Unbounded))
            .take(MAINTENANCE_BATCH)
        {
            self.cursor = Some(id);
            match entry.maintain(id, &mut loader, &mut self.audio, self.suspended) {
                Ok(Some(media)) => {
                    self.playing.insert(media.0, id);
                }
                Ok(None) => {}
                Err(error) => {
                    entry.fail(error, loader.worker, &mut self.audio, &mut self.playing);
                }
            }
        }
    }

    fn drain_activities(&mut self) {
        let _timing = reel_core::profile::Scope::new(reel_core::profile::Phase::MediaAudioService);
        self.audio.drain(&mut self.events, |id, _, _| {
            self.playing.contains_key(&id.0)
        });
        for event in self.events.drain(..) {
            if let Some(id) = self.playing.remove(&event.id.0)
                && let Some(entry) = self.entries.get_mut(&id)
            {
                entry.advance_to(event.item, event.position_seconds, event.rate);
                let result = match media_result(event.terminal) {
                    MediaResult::Failed(error) => {
                        MediaResult::Failed(format!("{}: {error}", entry.current.request.source))
                    }
                    result => result,
                };
                entry.finish(&mut self.worker, result);
            }
        }
    }
}
