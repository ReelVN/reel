//! Control-thread ownership of one session's renderer, mixer and native output.
use super::*;
use std::time::Instant;

const IDLE_GRACE: Duration = Duration::from_millis(100);

#[derive(Default)]
pub(super) struct OutputDemand {
    pub active: bool,
    pub dormant: usize,
}

/// A stopped driver can retain its native buffers beyond the mixer lifetime.
/// Conversely, a faulted mixer must deliver accepted terminals after stop.
#[derive(Default)]
pub(super) struct SessionOutput {
    driver: Driver,
    service: Option<AudioActivityService>,
    retirement: Option<Retirement>,
    reclaim_pending: bool,
    failure: Option<String>,
}

#[derive(Default)]
enum Driver {
    Open(Device),
    Closing {
        output: Box<dyn AudioOutput>,
        failure: Option<AudioError>,
    },
    #[default]
    Closed,
}

impl Driver {
    fn stop(mut output: Box<dyn AudioOutput>) -> Self {
        // Even a failed stop has disabled the fill. The platform can still
        // own buffers, so poll their release independently of that error.
        let _ = output.stop();
        Self::Closing {
            output,
            failure: None,
        }
    }
}

struct Device {
    output: Box<dyn AudioOutput>,
    pending_fill: Option<PcmFill>,
    can_suspend: bool,
    max_pull_frames: u32,
    quiet: Option<(Instant, u64)>,
}

struct Retirement {
    owner: AudioOwner,
    reclaim: AudioReclaimService,
}

impl SessionOutput {
    pub(super) fn new(
        options: &MediaOptions,
        wake: &WakeSignal,
        create: impl FnOnce(WakeSignal) -> Result<Box<dyn AudioOutput>, String>,
    ) -> Self {
        // Prepare before executing scripts. A missing device must not prevent
        // silent movies or games without audio from running.
        let mut session = Self::default();
        let mut output = match create(wake.clone()) {
            Ok(output) => output,
            Err(error) => {
                session.failure = Some(error);
                return session;
            }
        };
        match session.prepare(output.as_mut(), options, wake) {
            Ok(max_pull_frames) => {
                session.driver = Driver::Open(Device {
                    can_suspend: output.capabilities().suspend,
                    max_pull_frames,
                    output,
                    pending_fill: None,
                    quiet: None,
                });
            }
            Err(error) => {
                // Configure may already have acquired a native port before
                // the mixer failed. Retain that port until release completes.
                session.failure = Some(error);
                session.driver = Driver::stop(output);
            }
        }
        session
    }

    fn prepare(
        &mut self,
        output: &mut dyn AudioOutput,
        options: &MediaOptions,
        wake: &WakeSignal,
    ) -> Result<u32, String> {
        let mut request = reel_media::AudioRequest::default();
        let capabilities = output.capabilities();
        request.max_pull_frames = request.max_pull_frames.max(capabilities.min_pull_frames);
        let format = output.configure(request).map_err(|e| e.to_string())?;
        let slots = u32::try_from(options.mixer.max_sounds)
            .map_err(|_| "audio capacity exceeds addressable slots")?
            .min(options.max_items);
        let reclaim = AudioReclaimService::new(
            ReclaimLimits {
                max_generations: 1,
                // Both new plays and queued segments hand data to the reclaimer.
                queued_work: ReclaimLimits::default()
                    .queued_work
                    .min(options.max_items as usize),
            },
            wake.clone(),
        )
        .map_err(|e| e.to_string())?;
        let mixer = KiraMixer::new(&format, options.mixer, &reclaim).map_err(|e| e.to_string())?;
        let fixed_bytes = AudioActivityService::slot_bytes(slots, &mixer);
        let mut service = AudioActivityService::new(
            mixer,
            QueueLimits {
                max_requests: slots,
                max_bytes: fixed_bytes.saturating_add(options.queue_bytes),
            },
            MediaEpoch(1),
            wake.clone(),
        )
        .map_err(|e| e.reason.message)?;
        service.set_output_suspended(true);
        let owner = service
            .register_owner(Scope::Process)
            .map_err(|e| e.message)?;
        self.service = Some(service);
        self.retirement = Some(Retirement { owner, reclaim });
        Ok(format.max_pull_frames)
    }

    pub(super) fn ready(&self) -> Result<(), String> {
        if let Some(error) = &self.failure {
            return Err(error.clone());
        }
        match &self.driver {
            Driver::Open(device) if device.output.status().state != AudioState::Failed => Ok(()),
            Driver::Open(_) => Err("audio output failed".into()),
            _ => Err("audio output unavailable".into()),
        }
    }

    pub(super) fn service(&self) -> Option<&AudioActivityService> {
        self.service.as_ref()
    }

    pub(super) fn controls(&mut self) -> &mut AudioActivityService {
        self.service.as_mut().expect("live voices retain the mixer")
    }

    pub(super) fn owner(&self) -> AudioOwner {
        self.retirement
            .as_ref()
            .expect("prepared mixer")
            .owner
            .clone()
    }

    #[cfg(feature = "video")]
    pub(super) fn soundtrack(
        &mut self,
        playback: &mut reel_media::video::VideoPlayback,
        paused: bool,
        voice_available: bool,
    ) -> Result<bool, String> {
        if let Some(error) = &self.failure {
            if playback
                .info()
                .is_some_and(|info| info.audio_sample_rate.is_some())
            {
                return Err(error.clone());
            }
            return Ok(false);
        }
        // An old voice can still be retiring. Leave the stream with its
        // decoder until the mixer can accept it. A silent movie needs no slot.
        if paused || (voice_available && !self.controls().can_play_video_audio()) {
            return Ok(false);
        }
        let Some(sound) = playback.take_audio() else {
            return Ok(false);
        };
        if !voice_available {
            return Err("audio activity capacity exhausted".into());
        }
        self.controls()
            .play_video_audio(sound)
            .map_err(|error| error.to_string())?;
        Ok(true)
    }

    pub(super) fn drain(
        &mut self,
        events: &mut Vec<AudioActivityEvent>,
        is_live: impl FnMut(reel_media::MediaId, MediaEpoch, Scope) -> bool,
    ) {
        let Some(service) = &mut self.service else {
            return;
        };
        self.reclaim_pending = service
            .maintain(MAINTENANCE_BATCH, MAINTENANCE_BATCH)
            .reclaim
            .needs_maintenance;
        service.drain(events, MAINTENANCE_BATCH, is_live);
        if self.failure.is_some() && service.occupied() == 0 {
            self.service = None;
            self.reclaim_pending = false;
        }
    }

    pub(super) fn live_sources(&self) -> usize {
        self.retirement
            .as_ref()
            .map_or(0, |lease| lease.reclaim.status().live_sources)
    }

    pub(super) fn update(&mut self, demand: OutputDemand) {
        // A stopped source still needs a callback boundary before retirement.
        // Held and paused voices should not open a port just to emit silence.
        let needed = demand.active || self.live_sources() > demand.dormant;
        if let Driver::Open(device) = &mut self.driver
            && let Some(service) = &mut self.service
            && let Err(error) = device.update(service, needed)
        {
            self.failure = Some(error);
        }
    }

    pub(super) fn suspend(&mut self) {
        if let Driver::Open(device) = &mut self.driver {
            device.quiet = None;
            if device.output.status().state == AudioState::Running
                && let Err(error) = device.output.suspend()
            {
                self.failure = Some(error.to_string());
            }
            self.controls().set_output_suspended(true);
        }
    }

    /// Only the transition to failure cancels pending work. The activity
    /// service continues to deliver original-epoch terminals until drained.
    pub(super) fn poll_failure(&mut self) -> Option<String> {
        let Driver::Open(device) = &self.driver else {
            return None;
        };
        let status = device.output.status();
        if status.state != AudioState::Failed && self.failure.is_none() {
            return None;
        }
        let reason = status
            .latest_device_error
            .map_or(AudioErrorKind::DeviceFailure, |e| e.kind);
        self.controls()
            .fail_output(reason)
            .expect("single output generation");
        let message = self
            .failure
            .get_or_insert_with(|| format!("audio output: {reason:?}"))
            .clone();
        self.stop_device();
        Some(message)
    }

    fn stop_device(&mut self) {
        self.driver = match std::mem::take(&mut self.driver) {
            Driver::Open(device) => Driver::stop(device.output),
            current => current,
        };
    }

    // An output can fail while the story continues without audio. Preserve
    // a terminal release error for teardown and stop polling that driver.
    pub(super) fn advance_close(&mut self) {
        let Driver::Closing { output, failure } = &mut self.driver else {
            return;
        };
        if failure.is_some() {
            return;
        }
        match output.poll_close() {
            Ok(false) => {}
            Ok(true) => self.driver = Driver::Closed,
            Err(error) => *failure = Some(error),
        }
    }

    pub(super) fn close(&mut self) {
        self.stop_device();
        self.service = None;
        self.reclaim_pending = false;
    }

    pub(super) fn poll_cleanup(&mut self) -> Result<bool, String> {
        self.advance_close();
        if let Driver::Closing {
            failure: Some(error),
            ..
        } = &self.driver
        {
            return Err(format!("audio close: {error}"));
        }
        Ok(matches!(self.driver, Driver::Closed) && !self.retirement_pending())
    }

    fn retirement_pending(&self) -> bool {
        self.retirement.as_ref().is_some_and(|lease| {
            let status = lease.reclaim.status();
            !lease.owner.is_retired()
                || status.live_generations != 0
                || status.outstanding_work != 0
        })
    }

    pub(super) fn needs_poll(&self) -> bool {
        self.reclaim_pending
            || self
                .service
                .as_ref()
                .is_some_and(|service| service.occupied() != 0)
            || matches!(&self.driver, Driver::Open(device) if device.quiet.is_some())
            || matches!(self.driver, Driver::Closing { failure: None, .. })
            || (self.service.is_none() && self.retirement_pending())
    }

    #[cfg(feature = "profiling")]
    pub(super) fn profile(
        &self,
        phase: &str,
        pcm: reel_core::budget::BudgetUsage,
        entries: usize,
    ) -> String {
        let output = match &self.driver {
            Driver::Open(device) => Some(&device.output),
            Driver::Closing { output, .. } => Some(output),
            Driver::Closed => None,
        }
        .map(|output| (output.status(), output.clock_observation().generated_frames));
        let reclaim = self.retirement.as_ref().map(|lease| lease.reclaim.status());
        format!(
            "[reel-media] {phase} output={output:?} pcm={pcm:?} audio={entries} reclaim={reclaim:?}\n"
        )
    }
}

impl Device {
    fn update(&mut self, service: &mut AudioActivityService, needed: bool) -> Result<(), String> {
        let state = self.output.status().state;
        if needed {
            self.quiet = None;
            match state {
                AudioState::Stopped => {
                    let fill = self
                        .pending_fill
                        .take()
                        .or_else(|| service.take_fill())
                        .ok_or_else(|| "audio renderer unavailable".to_owned())?;
                    match self.output.start(fill) {
                        Ok(()) => {}
                        Err(error) if error.reason.code == reel_core::result::RejectCode::Busy => {
                            // A retiring native port has not accepted this renderer.
                            // Keep the identical uncalled fill and its activities.
                            self.pending_fill = Some(error.request);
                            return Ok(());
                        }
                        Err(error) => return Err(error.reason.message),
                    }
                }
                AudioState::Suspended => self.output.resume().map_err(|e| e.to_string())?,
                AudioState::Running => return Ok(()),
                AudioState::Failed => return Err("audio output failed".into()),
            }
            service.set_output_suspended(self.output.status().state != AudioState::Running);
            return Ok(());
        }
        if !self.can_suspend || state != AudioState::Running {
            self.quiet = None;
            return Ok(());
        }
        let frames = self.output.clock_observation().generated_frames;
        let (since, baseline) = *self.quiet.get_or_insert_with(|| (Instant::now(), frames));
        // More than one maximum pull covers a callback already in flight when
        // pause was published. This measures software progress, not presentation.
        if since.elapsed() >= IDLE_GRACE
            && frames.saturating_sub(baseline) > u64::from(self.max_pull_frames)
        {
            self.output.suspend().map_err(|e| e.to_string())?;
            service.set_output_suspended(true);
            self.quiet = None;
        }
        Ok(())
    }
}

#[cfg(test)]
impl SessionOutput {
    pub(super) fn expire_idle_grace(&mut self) {
        let Driver::Open(device) = &mut self.driver else {
            panic!("expected prepared output")
        };
        device.quiet.as_mut().expect("idle grace scheduled").0 = Instant::now() - IDLE_GRACE;
    }
}
