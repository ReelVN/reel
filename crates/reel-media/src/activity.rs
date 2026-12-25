//! Bounded control-side audio activities.
//!
//! Activity slots keep their terminal until delivery. The host revokes waits before
//! cancellation and uses the same wake signal for playback, output and reclamation.
use std::time::Duration;

use crate::{AudioError, AudioErrorKind, DecodedSound, KiraMixer, PcmFill, Playback, ReclaimProgress};
use reel_core::{
    identity::{ResourceVersion, Scope},
    result::{RejectCode, RejectReason, Rejected},
    wake::WakeSignal,
};

#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash)]
pub struct MediaId(pub u64);
#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash)]
pub struct MediaEpoch(pub u64);
pub use reel_core::audio::AudioGroup;
/// Playback request returned intact on rejection.
#[derive(Debug)]
pub struct AudioActivityRequest {
    pub epoch: MediaEpoch,
    /// Scope used for cancellation and terminal delivery.
    pub scope: Scope,
    pub resource: ResourceVersion,
    pub group: AudioGroup,
    pub sound: DecodedSound,
}
/// Content consumption only, NEVER device submission/presentation or PCM release.
#[derive(Clone, Copy, Debug, PartialEq)]
pub enum AudioActivityTerminal {
    Completed { position_seconds: f64 },
    Stopped { position_seconds: f64 },
    Cancelled,
    Failed(AudioErrorKind),
}
impl AudioActivityTerminal {
    fn playback_end(stopping: bool, position_seconds: f64) -> Self {
        if stopping {
            Self::Stopped { position_seconds }
        } else {
            Self::Completed { position_seconds }
        }
    }
}
#[derive(Debug, PartialEq)]
pub struct AudioActivityEvent {
    pub id: MediaId,
    pub epoch: MediaEpoch,
    pub scope: Scope,
    pub terminal: AudioActivityTerminal,
    pub position_seconds: f64,
    pub item: u64,
    pub rate: reel_core::audio::AudioRate,
}
/// Borrowed playback state without a PCM alias.
#[derive(Debug)]
pub struct AudioActivitySnapshot<'a> {
    pub id: MediaId,
    pub epoch: MediaEpoch,
    pub scope: Scope,
    pub resource: &'a ResourceVersion,
    pub group: AudioGroup,
    pub volume_db: f32,
    pub rate: reel_core::audio::AudioRate,
    pub position_seconds: f64,
    pub item: u64,
    pub terminal: Option<AudioActivityTerminal>,
}
#[derive(Clone, Copy)]
struct Settled {
    result: AudioActivityTerminal,
    cursor: (u64, f64, reel_core::audio::AudioRate),
}
struct Entry {
    id: MediaId,
    epoch: MediaEpoch,
    scope: Scope,
    resource: ResourceVersion,
    group: AudioGroup,
    volume_db: f32,
    playback: Playback,
    terminal: Option<Settled>,
}
impl Entry {
    fn active(entries: &mut [Option<Self>], id: MediaId) -> Option<&mut Self> {
        entries
            .iter_mut()
            .flatten()
            .find(|entry| entry.id == id && entry.terminal.is_none())
    }
    fn settle(&mut self, finish: impl FnOnce(f64) -> AudioActivityTerminal) -> bool {
        if self.terminal.is_some() {
            return false;
        }
        let cursor = self.playback.snapshot();
        let result = finish(cursor.1);
        self.terminal = Some(Settled { result, cursor });
        if !matches!(result, AudioActivityTerminal::Completed { .. }) {
            self.playback.stop();
        }
        true
    }
}
/// A one-pass cancellation cursor. Close the scope to new work before the sweep.
#[derive(Debug)]
pub struct AudioOwnerCancellation {
    scope: Scope,
    next: usize,
}
impl AudioOwnerCancellation {
    pub fn new(scope: Scope) -> Self {
        Self { scope, next: 0 }
    }
}
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct AudioActivityProgress {
    /// Number of slots visited, including empty ones.
    pub inspected: usize,
    pub needs_turn: bool,
}
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct AudioActivityMaintenance {
    pub activities: AudioActivityProgress,
    pub reclaim: ReclaimProgress,
}
/// One preallocated slot reserves both playback ownership and its terminal.
/// A terminal keeps that slot until drained (including filtered/discarded events).
/// PCM storage is limited separately by the shared physical pool.
/// Every sweep/drain inspects at most min(limit, configured slots).
pub struct AudioActivityService {
    mixer: KiraMixer,
    entries: Vec<Option<Entry>>,
    occupied: usize,
    active: usize,
    output_suspended: bool,
    next_id: Option<u64>,
    epoch: MediaEpoch,
    failed: Option<AudioErrorKind>,
    maintenance_cursor: usize,
    drain_cursor: usize,
    maintenance_remaining: usize,
    drain_remaining: usize,
    wake: WakeSignal,
}
impl AudioActivityService {
    #[cfg(feature = "video")]
    pub fn can_play_video_audio(&self) -> bool {
        self.failed.is_none() && self.mixer.can_play_video_audio()
    }
    #[cfg(feature = "video")]
    pub fn play_video_audio(
        &mut self,
        sound: crate::video::StreamSoundData,
    ) -> Result<(), AudioError> {
        self.mixer.play_video_audio(AudioGroup::Music, sound)
    }
    /// Failure returns the original mixer, including its untaken fill.
    pub fn new(
        mixer: KiraMixer,
        slots: u32,
        epoch: MediaEpoch,
        wake: WakeSignal,
    ) -> Result<Self, Rejected<KiraMixer>> {
        if epoch.0 == u64::MAX || slots == 0 {
            return Err(Rejected {
                request: mixer,
                reason: RejectReason::new(RejectCode::InvalidRequest, "invalid activity limits"),
            });
        }
        Ok(Self {
            mixer,
            entries: (0..slots).map(|_| None).collect(),
            occupied: 0,
            active: 0,
            output_suspended: false,
            next_id: Some(1),
            epoch,
            failed: None,
            maintenance_cursor: 0,
            drain_cursor: 0,
            maintenance_remaining: slots as usize,
            drain_remaining: slots as usize,
            wake,
        })
    }
    pub fn epoch(&self) -> MediaEpoch {
        self.epoch
    }
    /// Host-only companion to suspending the output gate. Parks stream decoder
    /// producers without changing business pause state, Kira command slots,
    /// fades or content positions. New admissions inherit the flag. Call after
    /// output suspension completes, and clear when PCM processing resumes.
    pub fn set_output_suspended(&mut self, suspended: bool) {
        self.output_suspended = suspended;
        for entry in self.entries.iter_mut().flatten() {
            entry.playback.suspend_decode(suspended);
        }
    }
    pub fn occupied(&self) -> usize {
        self.occupied
    }
    /// Schedule a control-only timer while live audio exists, including suspended
    /// output. Playback exposes no per-handle completion subscription: retirement
    /// wakes can race a partially completed scan. This fallback prevents a missed
    /// wake from stranding a terminal; it does not request layout/presentation.
    /// Partial scans still use needs_turn. This is a polling interval, not a
    /// hardware clock or a terminal latency guarantee under scheduler overload.
    pub fn poll_after(&self) -> Option<Duration> {
        (self.active != 0).then_some(Duration::from_millis(10))
    }
    pub fn take_fill(&mut self) -> Option<PcmFill> {
        self.mixer.take_fill()
    }
    pub fn play(
        &mut self,
        request: AudioActivityRequest,
    ) -> Result<MediaId, Rejected<AudioActivityRequest>> {
        self.play_mode(request, false)
    }
    /// Hold the first PCM frame until the caller transfers its initial queue batch.
    pub fn play_held(
        &mut self,
        request: AudioActivityRequest,
    ) -> Result<MediaId, Rejected<AudioActivityRequest>> {
        self.play_mode(request, true)
    }
    fn play_mode(
        &mut self,
        request: AudioActivityRequest,
        held: bool,
    ) -> Result<MediaId, Rejected<AudioActivityRequest>> {
        let reject = |request, code, message| {
            Err(Rejected {
                request,
                reason: RejectReason::new(code, message),
            })
        };
        if self.failed.is_some() {
            return reject(
                request,
                RejectCode::Unavailable,
                "output recovery is required",
            );
        }
        if request.epoch != self.epoch {
            return reject(request, RejectCode::InvalidRequest, "stale media epoch");
        }
        let Some(id) = self.next_id.map(MediaId) else {
            return reject(
                request,
                RejectCode::ServiceFault,
                "media ID space exhausted",
            );
        };
        let Some(slot) = self.entries.iter_mut().find(|e| e.is_none()) else {
            return reject(
                request,
                RejectCode::Busy,
                "activity/result capacity exhausted",
            );
        };
        let volume_db = request.sound.volume_db();
        let mut playback = match self.mixer.play_in_mode(request.group, request.sound, held) {
            Ok(playback) => playback,
            Err(e) => {
                return Err(Rejected {
                    request: AudioActivityRequest {
                        sound: e.request,
                        ..request
                    },
                    reason: e.reason,
                });
            }
        };
        playback.suspend_decode(self.output_suspended);
        self.next_id = id.0.checked_add(1);
        *slot = Some(Entry {
            id,
            epoch: request.epoch,
            scope: request.scope,
            resource: request.resource,
            group: request.group,
            volume_db,
            playback,
            terminal: None,
        });
        self.maintenance_remaining = self.entries.len();
        self.occupied += 1;
        self.active += 1;
        self.wake.wake();
        Ok(id)
    }
    /// Sample the latest per-playback peak without querying decoders or moving the cursor.
    /// Missing and terminal activities report silence.
    pub fn level(&self, id: MediaId) -> f32 {
        if self.failed.is_some() {
            return 0.;
        }
        self.entries
            .iter()
            .flatten()
            .find(|entry| entry.id == id && entry.terminal.is_none())
            .map_or(0., |entry| entry.playback.level())
    }
    /// Check that a held voice and every submitted segment have PCM at their
    /// requested positions. A failed decoder aborts handoff before startup.
    pub fn prepared(&self, id: MediaId) -> Result<bool, String> {
        self.entries
            .iter()
            .flatten()
            .find(|entry| entry.id == id && entry.terminal.is_none())
            .ok_or("audio ended before handoff")?
            .playback
            .prepared()
    }
    pub fn snapshot(&self, id: MediaId) -> Option<AudioActivitySnapshot<'_>> {
        let e = self.entries.iter().flatten().find(|e| e.id == id)?;
        let (cursor, terminal) = if let Some(settled) = e.terminal {
            (settled.cursor, Some(settled.result))
        } else {
            // The callback publishes the final cursor before the stopped state.
            let stopped = e.playback.is_stopped();
            let cursor = e.playback.snapshot();
            let terminal = if e.playback.error().is_some() {
                Some(AudioActivityTerminal::Failed(AudioErrorKind::DecodeFailure))
            } else if stopped {
                Some(AudioActivityTerminal::playback_end(
                    e.playback.is_stopping(),
                    cursor.1,
                ))
            } else {
                None
            };
            (cursor, terminal)
        };
        let (item, position_seconds, rate) = cursor;
        Some(AudioActivitySnapshot {
            id: e.id,
            epoch: e.epoch,
            scope: e.scope,
            resource: &e.resource,
            group: e.group,
            volume_db: e.volume_db,
            rate,
            position_seconds,
            item,
            terminal,
        })
    }
    pub fn announce(&mut self, id: MediaId, index: u64) -> Result<(), AudioError> {
        let entry = Entry::active(&mut self.entries, id)
            .ok_or_else(|| AudioError::new(AudioErrorKind::InvalidRequest, "audio has ended"))?;
        entry.playback.announce(index)
    }
    /// Release a held activity and report whether the mixer accepted startup.
    pub fn start(&mut self, id: MediaId) -> bool {
        if self.failed.is_some() {
            return false;
        }
        let Some(entry) = Entry::active(&mut self.entries, id) else {
            return false;
        };
        entry.playback.start()
    }
    pub fn queue(
        &mut self,
        id: MediaId,
        index: u64,
        sound: DecodedSound,
    ) -> Result<(), Rejected<DecodedSound>> {
        let Some(entry) = Entry::active(&mut self.entries, id) else {
            return Err(Rejected {
                request: sound,
                reason: RejectReason::new(RejectCode::InvalidRequest, "audio has ended"),
            });
        };
        entry.playback.queue(index, sound)
    }
    /// False means absent or already settled; an existing terminal is immutable.
    pub fn stop(&mut self, id: MediaId) -> bool {
        let Some(e) = Entry::active(&mut self.entries, id) else {
            return false;
        };
        let changed = e.settle(|position_seconds| match self.failed {
            Some(reason) => AudioActivityTerminal::Failed(reason),
            None => AudioActivityTerminal::Stopped { position_seconds },
        });
        if changed {
            self.active -= 1;
            self.drain_remaining = self.entries.len();
            self.wake.wake();
        }
        changed
    }
    pub fn set_volume_db(
        &mut self,
        id: MediaId,
        db: f32,
        duration: Duration,
    ) -> Result<(), AudioError> {
        let e = self.live_mut(id)?;
        e.playback.set_volume_db(db, duration)?;
        e.volume_db = db;
        Ok(())
    }
    /// Apply temporary gain without changing base volume or its current ramp.
    pub fn set_ducking_db(
        &mut self,
        id: MediaId,
        db: f32,
        duration: Duration,
    ) -> Result<(), AudioError> {
        if let Ok(entry) = self.live_mut(id) {
            entry.playback.set_ducking_db(db, duration)?;
        }
        Ok(())
    }
    pub fn set_group_volume_db(
        &mut self,
        group: Option<AudioGroup>,
        db: f32,
        duration: Duration,
    ) -> Result<(), AudioError> {
        if self.failed.is_some() {
            return Err(AudioError::new(
                AudioErrorKind::Unavailable,
                "output recovery is required",
            ));
        }
        self.mixer.set_group_volume_db(group, db, duration)
    }
    pub fn set_pan(&mut self, id: MediaId, pan: f32, duration: Duration) -> Result<(), AudioError> {
        self.live_mut(id)?.playback.set_pan(pan, duration)
    }
    /// Set the queue transport's content rate. Pause freezes a timed transition.
    pub fn set_playback_rate(
        &mut self,
        id: MediaId,
        rate: f64,
        duration: Duration,
    ) -> Result<(), AudioError> {
        self.live_mut(id)?
            .playback
            .set_playback_rate(rate, duration)
    }
    /// Keep the activity identity and terminal wait while changing content position.
    pub fn seek(&mut self, id: MediaId, position: Duration) -> Result<Duration, AudioError> {
        Ok(self.live_mut(id)?.playback.seek(position))
    }
    fn live_mut(&mut self, id: MediaId) -> Result<&mut Entry, AudioError> {
        if self.failed.is_some() {
            return Err(AudioError::new(
                AudioErrorKind::Unavailable,
                "output recovery is required",
            ));
        }
        Entry::active(&mut self.entries, id).ok_or_else(|| {
            AudioError::new(AudioErrorKind::InvalidRequest, "no live audio activity")
        })
    }
    pub fn fade_out(&mut self, id: MediaId, duration: Duration) {
        if let Some(entry) = Entry::active(&mut self.entries, id) {
            entry.playback.fade_out(duration);
        }
    }
    pub fn pause(&mut self, id: MediaId) {
        let Some(entry) = Entry::active(&mut self.entries, id) else {
            return;
        };
        if entry.playback.is_stopping() {
            self.stop(id);
        } else {
            entry.playback.pause();
        }
    }
    pub fn resume(&mut self, id: MediaId) {
        if let Some(entry) = Entry::active(&mut self.entries, id) {
            entry.playback.resume();
        }
    }
    pub fn cancel_owner(
        &mut self,
        cursor: &mut AudioOwnerCancellation,
        limit: usize,
    ) -> AudioActivityProgress {
        let capacity = self.entries.len();
        let start = cursor.next.min(capacity);
        let end = start.saturating_add(limit).min(self.entries.len());
        for slot in &mut self.entries[start..end] {
            if let Some(e) = slot
                && e.scope == cursor.scope
                && e.settle(|_| AudioActivityTerminal::Cancelled)
            {
                self.active -= 1;
                self.drain_remaining = capacity;
                self.wake.wake();
            }
        }
        cursor.next = end;
        let needs_turn = end < self.entries.len();
        if needs_turn {
            self.wake.wake();
        }
        AudioActivityProgress {
            inspected: end - start,
            needs_turn,
        }
    }
    /// Called after the output faults or is stopped permanently. Advances the
    /// service generation, but never rewrites accepted request identities or
    /// settled terminals. Live activities receive Failed with their ORIGINAL
    /// epoch during bounded maintenance, so existing exact waits can settle.
    /// This is NOT recovery. Host must fence/drop old fill.
    /// Repeated faults are idempotent; exhaustion refuses without wrapping.
    pub fn fail_output(&mut self, reason: AudioErrorKind) -> Result<MediaEpoch, AudioError> {
        if self.failed.is_some() {
            return Ok(self.epoch);
        }
        self.epoch = MediaEpoch(self.epoch.0.checked_add(1).ok_or_else(|| {
            AudioError::new(AudioErrorKind::Unavailable, "media epoch exhausted")
        })?);
        self.failed = Some(reason);
        self.maintenance_remaining = self.entries.len();
        self.drain_remaining = self.entries.len();
        self.wake.wake();
        Ok(self.epoch)
    }
    pub fn maintain(
        &mut self,
        activity_limit: usize,
        reclaim_limit: usize,
    ) -> AudioActivityMaintenance {
        let mut reclaim = self.mixer.reclaim_unused(reclaim_limit);
        let inspected = activity_limit.min(self.maintenance_remaining);
        for _ in 0..inspected {
            if let Some(e) = &mut self.entries[self.maintenance_cursor]
                && e.terminal.is_none()
            {
                if reclaim.transferred_sounds < reclaim_limit {
                    let progress = e
                        .playback
                        .reclaim_unused(reclaim_limit - reclaim.transferred_sounds);
                    reclaim.transferred_sounds += progress.transferred_sounds;
                    reclaim.needs_maintenance |= progress.needs_maintenance;
                }
                let settled = if let Some(reason) = self.failed {
                    e.settle(|_| AudioActivityTerminal::Failed(reason))
                } else if e.playback.error().is_some() {
                    e.settle(|_| AudioActivityTerminal::Failed(AudioErrorKind::DecodeFailure))
                } else if e.playback.is_stopped() {
                    let stopping = e.playback.is_stopping();
                    e.settle(|position| AudioActivityTerminal::playback_end(stopping, position))
                } else {
                    false
                };
                if settled {
                    self.active -= 1;
                    self.drain_remaining = self.entries.len();
                    self.wake.wake();
                }
            }
            self.maintenance_cursor = (self.maintenance_cursor + 1) % self.entries.len();
        }
        // A partial scan conservatively requests another turn. Complete scans
        // rely on retirement/output/worker wakes plus the poll_after fallback.
        self.maintenance_remaining -= inspected;
        let needs_turn = self.maintenance_remaining != 0 && self.occupied != 0;
        if self.maintenance_remaining == 0 {
            self.maintenance_remaining = self.entries.len();
        }
        if needs_turn {
            self.wake.wake();
        }
        AudioActivityMaintenance {
            activities: AudioActivityProgress {
                inspected,
                needs_turn,
            },
            reclaim,
        }
    }
    /// Drain owns disposal even for stale results. The predicate revalidates the
    /// complete accepted (ID, epoch, Scope) against the live wait, NOT against
    /// the service's current output generation. Settled terminals survive output
    /// faults; Cancelled never resumes business. At most limit
    /// slots are visited, and the caller's Vec NEVER grows beyond its capacity.
    /// Revalidate identity once more at actual business delivery if it is delayed.
    /// A full destination retains deliverable records but does not stop scanning.
    /// After one complete scan, consumer backpressure alone requests no wake:
    /// call drain again when destination capacity is freed (or explicitly scheduled).
    pub fn drain(
        &mut self,
        out: &mut Vec<AudioActivityEvent>,
        limit: usize,
        mut is_live: impl FnMut(MediaId, MediaEpoch, Scope) -> bool,
    ) -> AudioActivityProgress {
        let mut inspected = 0;
        while inspected < limit.min(self.drain_remaining) {
            let slot = &mut self.entries[self.drain_cursor];
            if let Some(e) = slot
                && let Some(settled) = e.terminal
            {
                let terminal = settled.result;
                let deliver =
                    terminal != AudioActivityTerminal::Cancelled && is_live(e.id, e.epoch, e.scope);
                // Backpressure retains this terminal but cannot block disposal
                // of cancelled/stale records in later slots. Charge and advance
                // even when the caller has no room for a deliverable event.
                if !deliver || out.len() < out.capacity() {
                    let e = slot.take().expect("terminal owns slot");
                    self.occupied -= 1;
                    if deliver {
                        let (item, position_seconds, rate) = settled.cursor;
                        out.push(AudioActivityEvent {
                            id: e.id,
                            epoch: e.epoch,
                            scope: e.scope,
                            terminal,
                            position_seconds,
                            item,
                            rate,
                        });
                    }
                }
            }
            self.drain_cursor = (self.drain_cursor + 1) % self.entries.len();
            inspected += 1;
        }
        self.drain_remaining -= inspected;
        let needs_turn = self.drain_remaining != 0 && self.occupied != 0;
        if self.drain_remaining == 0 {
            self.drain_remaining = self.entries.len();
        }
        if needs_turn {
            self.wake.wake();
        }
        AudioActivityProgress {
            inspected,
            needs_turn,
        }
    }
}
impl Drop for AudioActivityService {
    fn drop(&mut self) {
        for e in self.entries.iter_mut().flatten() {
            e.playback.stop();
        }
        // Mixer Drop uses its reserved worker credits, never destroys PCM here.
    }
}
