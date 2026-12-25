//! Optional runtime profiling for host and device measurements.
//! Nested phases overlap. Worker durations are attributed when work completes;
//! their totals can exceed the main thread's elapsed time. Normal builds erase
//! scopes and counters; profiling builds use fixed atomic arrays without IO.

macro_rules! profile_phases {
    ($( $phase:ident => $name:literal, )+) => {
        /// Stages recorded by the shared runtime and device backend.
        #[derive(Clone, Copy)]
        #[repr(usize)]
        pub enum Phase { $( #[doc = $name] $phase, )+ }

        /// Report column names in phase index order.
        pub const NAMES: [&str; [$($name),+].len()] = [$($name),+];
    };
}

profile_phases! {
    Input => "input",
    Tick => "tick",
    Session => "session",
    UiSync => "ui_sync",
    Record => "record",
    Compile => "compile",
    Upload => "upload",
    Replay => "replay",
    Draw => "draw",
    Present => "present",
    Read => "read",
    Decode => "decode",
    Poll => "poll",
    AudioMix => "audio_mix",
    AudioDecode => "audio_decode",
    VideoDecode => "video_decode",
    VmSlice => "vm_slice",
    HostCall => "host_call",
    HostWait => "host_wait",
    ProjectionPublished => "projection_published",
    SessionGc => "session_gc",
    RenderSubmission => "render_submission",
    RenderFence => "render_fence",
    GeometryUpload => "geometry_upload",
    AssetPump => "asset_pump",
}

/// Record an instantaneous event in the phase's call count without a duration.
#[inline]
pub fn count(phase: Phase) {
    #[cfg(feature = "profiling")]
    enabled::count(phase);
    #[cfg(not(feature = "profiling"))]
    let _ = phase;
}

/// Record bytes transferred into a geometry buffer by one upload operation.
/// Builds without profiling erase this counter alongside timing scopes.
#[inline]
pub fn geometry_upload(bytes: u64) {
    #[cfg(feature = "profiling")]
    enabled::geometry_upload(bytes);
    #[cfg(not(feature = "profiling"))]
    let _ = bytes;
}

/// Times one phase. Repeated calls contribute their duration and count.
pub struct Scope {
    #[cfg(feature = "profiling")]
    start: std::time::Instant,
    #[cfg(feature = "profiling")]
    phase: Phase,
    #[cfg(feature = "profiling")]
    thread: Option<thread::Probe>,
    #[cfg(feature = "profiling")]
    wall: Option<wall::Token>,
    #[cfg(feature = "profiling")]
    counted: bool,
    #[cfg(feature = "profiling")]
    owner: std::marker::PhantomData<std::rc::Rc<()>>,
}
impl Scope {
    #[inline]
    pub fn new(phase: Phase) -> Self {
        #[cfg(feature = "profiling")]
        let start = std::time::Instant::now();
        #[cfg(not(feature = "profiling"))]
        let _ = phase;
        let scope = Self {
            #[cfg(feature = "profiling")]
            start,
            #[cfg(feature = "profiling")]
            phase,
            #[cfg(feature = "profiling")]
            thread: thread::Probe::begin(phase),
            #[cfg(feature = "profiling")]
            wall: wall::begin(phase, start),
            #[cfg(feature = "profiling")]
            counted: true,
            #[cfg(feature = "profiling")]
            owner: std::marker::PhantomData,
        };
        #[cfg(feature = "profiling")]
        enabled::begin(phase, scope.start);
        scope
    }

    /// Finish this interval, adding a call only when `completed` is true.
    /// Both outcomes retain elapsed duration and close thread/wall accounting;
    /// ordinary scope destruction continues to count one call unconditionally.
    #[inline]
    pub fn finish_counted(mut self, completed: bool) {
        #[cfg(feature = "profiling")]
        {
            self.counted = completed;
        }
        #[cfg(not(feature = "profiling"))]
        let _ = (&mut self, completed);
    }
}
#[cfg(not(feature = "profiling"))]
impl Drop for Scope {
    #[inline]
    fn drop(&mut self) {}
}
#[cfg(feature = "profiling")]
mod enabled {
    use super::*;
    use std::sync::{
        OnceLock,
        atomic::{AtomicU32, AtomicU64, Ordering},
    };
    static EPOCH: OnceLock<std::time::Instant> = OnceLock::new();
    static MICROS: [AtomicU64; NAMES.len()] = [const { AtomicU64::new(0) }; NAMES.len()];
    static CALLS: [AtomicU64; NAMES.len()] = [const { AtomicU64::new(0) }; NAMES.len()];
    static LAST_MICROS: [AtomicU64; NAMES.len()] = [const { AtomicU64::new(0) }; NAMES.len()];
    static LAST_CALLS: [AtomicU64; NAMES.len()] = [const { AtomicU64::new(0) }; NAMES.len()];
    static ACTIVE: [AtomicU32; NAMES.len()] = [const { AtomicU32::new(0) }; NAMES.len()];
    static SINCE: [AtomicU64; NAMES.len()] = [const { AtomicU64::new(0) }; NAMES.len()];
    static GEOMETRY_CALLS: AtomicU64 = AtomicU64::new(0);
    static GEOMETRY_BYTES: AtomicU64 = AtomicU64::new(0);

    pub(super) fn count(phase: Phase) {
        CALLS[phase as usize].fetch_add(1, Ordering::Relaxed);
    }

    pub(super) fn geometry_upload(bytes: u64) {
        if bytes != 0 {
            GEOMETRY_BYTES.fetch_add(bytes, Ordering::Relaxed);
            GEOMETRY_CALLS.fetch_add(1, Ordering::Relaxed);
        }
    }

    /// Cumulative geometry transfers. Cache hits contribute zero bytes.
    #[derive(Clone, Copy, Default)]
    pub struct GeometryUploads {
        pub calls: u64,
        pub bytes: u64,
    }
    impl GeometryUploads {
        /// Counters are sampled independently; concurrent transfers may cross a row.
        pub fn snapshot() -> Self {
            Self {
                calls: GEOMETRY_CALLS.load(Ordering::Relaxed),
                bytes: GEOMETRY_BYTES.load(Ordering::Relaxed),
            }
        }

        /// Transfers recorded between two observations.
        pub fn delta(self, previous: Self) -> Self {
            Self {
                calls: self.calls.wrapping_sub(previous.calls),
                bytes: self.bytes.wrapping_sub(previous.bytes),
            }
        }
    }

    fn tracked(phase: Phase) -> bool {
        !matches!(phase, Phase::Draw | Phase::VmSlice | Phase::HostCall)
    }
    pub(super) fn begin(phase: Phase, start: std::time::Instant) {
        if tracked(phase) && ACTIVE[phase as usize].fetch_add(1, Ordering::Relaxed) == 0 {
            let epoch = EPOCH.get_or_init(|| start);
            SINCE[phase as usize].store(
                start.saturating_duration_since(*epoch).as_micros() as u64,
                Ordering::Relaxed,
            );
        }
    }

    impl Drop for Scope {
        fn drop(&mut self) {
            if let Some(probe) = self.thread.take() {
                probe.finish();
            }
            let index = self.phase as usize;
            let end = std::time::Instant::now();
            wall::end(self.wall.take(), end);
            MICROS[index].fetch_add(
                end.duration_since(self.start).as_micros() as u64,
                Ordering::Relaxed,
            );
            if self.counted {
                CALLS[index].fetch_add(1, Ordering::Relaxed);
            }
            if tracked(self.phase) {
                ACTIVE[index].fetch_sub(1, Ordering::Relaxed);
            }
        }
    }
    /// Completed phase work since the previous sample, across all threads.
    #[derive(Clone, Copy)]
    pub struct Sample {
        pub micros: [u64; NAMES.len()],
        pub calls: [u64; NAMES.len()],
    }
    impl Default for Sample {
        fn default() -> Self {
            Self {
                micros: [0; NAMES.len()],
                calls: [0; NAMES.len()],
            }
        }
    }
    impl Sample {
        /// The main-thread collector is the sole consumer. Durations and counts
        /// are sampled independently; concurrent completions may cross a row.
        pub fn take() -> Self {
            let current = Self::snapshot();
            Self {
                micros: std::array::from_fn(|i| {
                    current.micros[i]
                        .wrapping_sub(LAST_MICROS[i].swap(current.micros[i], Ordering::Relaxed))
                }),
                calls: std::array::from_fn(|i| {
                    current.calls[i]
                        .wrapping_sub(LAST_CALLS[i].swap(current.calls[i], Ordering::Relaxed))
                }),
            }
        }
        /// Independent readers observe cumulative counters without consuming them.
        pub fn snapshot() -> Self {
            Self {
                micros: std::array::from_fn(|i| MICROS[i].load(Ordering::Relaxed)),
                calls: std::array::from_fn(|i| CALLS[i].load(Ordering::Relaxed)),
            }
        }
        pub fn delta(self, previous: Self) -> Self {
            Self {
                micros: std::array::from_fn(|i| self.micros[i].wrapping_sub(previous.micros[i])),
                calls: std::array::from_fn(|i| self.calls[i].wrapping_sub(previous.calls[i])),
            }
        }
        /// Elapsed microseconds in phases that have entered and not returned yet.
        pub fn active() -> [Option<u64>; NAMES.len()] {
            let now = EPOCH
                .get_or_init(std::time::Instant::now)
                .elapsed()
                .as_micros() as u64;
            std::array::from_fn(|i| {
                (ACTIVE[i].load(Ordering::Relaxed) != 0)
                    .then(|| now.saturating_sub(SINCE[i].load(Ordering::Relaxed)))
            })
        }
    }
}
#[cfg(feature = "profiling")]
pub use enabled::{GeometryUploads, Sample};

#[cfg(feature = "profiling")]
mod wall;
#[cfg(feature = "profiling")]
pub use wall::{WallRecording, WallSnapshot};

#[cfg(feature = "profiling")]
mod thread;
#[cfg(feature = "profiling")]
pub use thread::{
    METRICS as THREAD_METRICS, PHASES as THREAD_PHASES, ThreadCost, ThreadSnapshot, ThreadTime,
    install_thread_clock,
};

#[cfg(all(test, feature = "profiling"))]
mod counted_scope_tests {
    use super::*;

    #[test]
    fn failed_interval_keeps_time_without_counting_success_or_leaking_wall_scope() {
        let _recording = WallRecording::start().unwrap();
        let before_wall = WallSnapshot::capture().unwrap();
        let before = Sample::snapshot();
        let phase = Phase::Present;
        let failed = Scope::new(phase);
        std::thread::sleep(std::time::Duration::from_millis(1));
        failed.finish_counted(false);
        Scope::new(phase).finish_counted(true);
        drop(Scope::new(phase));
        let delta = Sample::snapshot().delta(before);
        assert_eq!(delta.calls[phase as usize], 2);
        assert!(delta.micros[phase as usize] > 0);
        assert!(Sample::active()[phase as usize].is_none());
        let wall = WallSnapshot::capture()
            .unwrap()
            .checked_delta(&before_wall)
            .unwrap();
        assert_eq!(wall.calls[phase as usize], 3);
        assert_eq!(wall.errors, 0);
        assert_eq!(
            wall.wall_ns,
            wall.nanos.iter().sum::<u64>() + wall.unscoped_ns + wall.lost_ns
        );
    }
}
