//! Accumulate every maintenance loop between presentation submissions. A short
//! VM slice is not a frame: retained samples include all intervening loop work.
//! These are submission intervals and wall times, not display/GPU timestamps.
use super::Row;
use reel_core::profile::Phase;
#[path = "frames_native.rs"]
mod native;
#[path = "frames_thread.rs"]
mod thread;
#[path = "frames_wall.rs"]
mod wall;
#[cfg(target_os = "vita")]
pub(super) const NATIVE_FIELDS: usize = native::FIELDS;
use std::collections::VecDeque;
use std::io::{self, Write};

const CAPACITY: usize = 512;
const SLOW_CAPACITY: usize = 64;
const LABELS: usize = super::SEGMENTS;
const CALL_PHASES: [Phase; 6] = [
    Phase::VmSlice,
    Phase::HostCall,
    Phase::SessionGc,
    Phase::RenderTier16f4x,
    Phase::RenderTier16f1x,
    Phase::RenderTier8u1x,
];
const PHASES: [Phase; 42] = [
    Phase::VmSlice,
    Phase::HostCall,
    Phase::SessionGc,
    Phase::SessionActivity,
    Phase::SessionSchedule,
    Phase::StageProperties,
    Phase::Session,
    Phase::Tick,
    Phase::UiSync,
    Phase::Record,
    Phase::Compile,
    Phase::Replay,
    Phase::Present,
    Phase::Poll,
    Phase::HostWait,
    Phase::Input,
    Phase::ControlPoll,
    Phase::TargetCreate,
    Phase::SessionDiagnostics,
    Phase::RenderSubmission,
    Phase::SessionMaintenance,
    Phase::SessionGcBegin,
    Phase::Screen,
    Phase::ImagePlan,
    Phase::Upload,
    Phase::OffscreenPlan,
    Phase::RetainedPlan,
    Phase::UiImageRequests,
    Phase::SessionMedia,
    Phase::SessionSaves,
    Phase::SessionAssets,
    Phase::RenderFence,
    Phase::UiRewrite,
    Phase::UiLayout,
    Phase::UiCompose,
    Phase::UiPaint,
    Phase::UiGeometry,
    Phase::UiImageResolve,
    Phase::GeometryUpload,
    Phase::GeometryPack,
    Phase::DrawPrepare,
    Phase::UiPaintRecord,
];

struct Pending {
    active: u64,
    loops: u64,
    max_loop: u64,
    micros: [u64; PHASES.len()],
    upload_bytes: u64,
    projection_updates: u64,
    calls: [u64; CALL_PHASES.len()],
}
impl Default for Pending {
    fn default() -> Self {
        Self {
            active: 0,
            loops: 0,
            max_loop: 0,
            micros: [0; PHASES.len()],
            upload_bytes: 0,
            projection_updates: 0,
            calls: [0; CALL_PHASES.len()],
        }
    }
}
struct Frame {
    segment: u64,
    index: u64,
    elapsed: u64,
    span: u64,
    partial: bool,
    presented: u64,
    loop_begin: u64,
    loop_end: u64,
    update_begin: u64,
    update_end: u64,
    work: Pending,
    thread: Option<reel_core::profile::ThreadSnapshot>,
    wall: Option<reel_core::profile::WallSnapshot>,
    native: Option<[u64; native::FIELDS]>,
}

#[derive(Default)]
pub(super) struct Frames {
    labels: VecDeque<(u64, String)>,
    rows: VecDeque<Frame>,
    slow: Vec<Frame>,
    segment: u64,
    index: u64,
    last_present: Option<u64>,
    loop_sequence: u64,
    update_sequence: u64,
    last_present_loop: Option<u64>,
    last_present_update: Option<u64>,
    pending: Pending,
    dropped: u64,
    discarded_loops: u64,
    previous_thread: Option<reel_core::profile::ThreadSnapshot>,
    previous_wall: Option<reel_core::profile::WallSnapshot>,
    previous_native: Option<[u64; native::FIELDS]>,
}
impl Frames {
    #[cfg(any(target_os = "vita", test))]
    pub(super) fn record_native(&mut self, current: Option<[u64; native::FIELDS]>) {
        if let Some(frame) = self.rows.back_mut() {
            frame.native = current.as_ref().and_then(|after| {
                self.previous_native
                    .as_ref()
                    .and_then(|before| native::delta(after, before))
            });
        }
        self.previous_native = current;
    }
    /// Capture only at submission boundaries. The cumulative snapshot includes
    /// every intervening maintenance loop and host-side frame-slot API access.

    pub(super) fn record(&mut self, title: &str, row: &Row) {
        if self.labels.back().is_none_or(|(_, label)| label != title) {
            self.discarded_loops += self.pending.loops;
            self.pending = Pending::default();
            self.segment += 1;
            self.index = 0;
            self.last_present = None;
            self.last_present_loop = None;
            self.last_present_update = None;
            self.previous_thread = None;
            self.previous_wall = None;
            self.previous_native = None;
            if self.labels.capacity() == 0 {
                self.labels.reserve_exact(LABELS);
            }
            if self.labels.len() == LABELS {
                let (expired, _) = self.labels.pop_front().unwrap();
                while self
                    .rows
                    .front()
                    .is_some_and(|frame| frame.segment <= expired)
                {
                    self.rows.pop_front();
                    self.dropped += 1;
                }
                let before = self.slow.len();
                self.slow.retain(|frame| frame.segment > expired);
                self.dropped += (before - self.slow.len()) as u64;
            }
            self.labels.push_back((self.segment, title.into()));
        }
        self.pending.active += row.active;
        self.pending.loops += row.loops;
        self.pending.max_loop = self.pending.max_loop.max(row.max_loop);
        self.pending.upload_bytes += row.geometry.bytes;
        self.loop_sequence += row.loops;
        let updates = row.phases.calls[Phase::ProjectionPublished as usize];
        self.update_sequence += updates;
        self.pending.projection_updates += updates;
        for (count, phase) in self.pending.calls.iter_mut().zip(CALL_PHASES) {
            *count += row.phases.calls[phase as usize];
        }
        for (slot, phase) in self.pending.micros.iter_mut().zip(PHASES) {
            *slot += row.phases.micros[phase as usize];
        }
        let presented = row.phases.calls[Phase::Present as usize];
        if presented == 0 {
            return;
        }
        if self.rows.capacity() == 0 {
            self.rows.reserve_exact(CAPACITY);
        }
        if self.rows.len() == CAPACITY {
            let expired = self.rows.pop_front().unwrap();
            self.retain_slow(expired);
        }
        let previous = self.last_present.replace(row.elapsed);
        let loop_begin = self
            .last_present_loop
            .replace(self.loop_sequence)
            .unwrap_or(self.loop_sequence - self.pending.loops);
        let update_begin = self
            .last_present_update
            .replace(self.update_sequence)
            .unwrap_or(self.update_sequence - self.pending.projection_updates);
        let after = reel_core::profile::ThreadSnapshot::capture();
        let thread = self
            .previous_thread
            .as_ref()
            .and_then(|before| after.checked_delta(before));
        self.previous_thread = Some(after);
        let after = reel_core::profile::WallSnapshot::capture();
        let wall = after.as_ref().and_then(|after| {
            self.previous_wall
                .as_ref()
                .and_then(|before| after.checked_delta(before))
        });
        self.previous_wall = after;
        self.rows.push_back(Frame {
            segment: self.segment,
            index: self.index,
            elapsed: row.elapsed,
            span: previous.map_or(0, |at| row.elapsed.saturating_sub(at)),
            partial: previous.is_none(),
            presented,
            loop_begin,
            loop_end: self.loop_sequence,
            update_begin,
            update_end: self.update_sequence,
            work: std::mem::take(&mut self.pending),
            thread,
            wall,
            native: None,
        });
        self.index += presented;
    }

    fn retain_slow(&mut self, frame: Frame) {
        if self.slow.len() < SLOW_CAPACITY {
            if self.slow.capacity() == 0 {
                self.slow.reserve_exact(SLOW_CAPACITY);
            }
            self.slow.push(frame);
            return;
        }
        let (index, lightest) = self
            .slow
            .iter()
            .enumerate()
            .min_by_key(|(_, frame)| frame.work.active)
            .unwrap();
        if frame.work.active > lightest.work.active {
            self.slow[index] = frame;
        }
        self.dropped += 1;
    }

    pub(super) fn bytes(&self) -> usize {
        self.rows.capacity() * size_of::<Frame>()
            + self.slow.capacity() * size_of::<Frame>()
            + self.labels.capacity() * size_of::<(u64, String)>()
            + self
                .labels
                .iter()
                .map(|(_, label)| label.capacity())
                .sum::<usize>()
    }

    pub(super) fn report(&self, out: &mut impl Write) -> io::Result<()> {
        writeln!(out, "[reel-frame-report] begin")?;
        writeln!(
            out,
            "frame_metadata\tversion=1\tcapacity={}\trecent_capacity={CAPACITY}\tslow_capacity={SLOW_CAPACITY}\tslow_selection=active_us\tdropped={}\tdiscarded_segment_loops={}\tpending_loops={}\ttiming=submission_intervals_and_nested_wall_time\tvm_execution_counts={}\tvm_profiling={}\tthread_profiling={}\tthread_vm_stride=127\tvm_counter_interval=presentation_submission\tvm_invalid_reasons=0:valid,1:first_or_segment,2:no_vm,3:identity_changed,4:counter_reset\tupdate_kind=projection_published\tclock_update_counts=false",
            CAPACITY + SLOW_CAPACITY,
            self.dropped,
            self.discarded_loops,
            self.pending.loops,
            false,
            false,
            cfg!(feature = "thread-profiling")
        )?;
        for (id, label) in &self.labels {
            writeln!(
                out,
                "frame_segment\t{id}\t{}",
                label.replace(['\t', '\r', '\n'], " ")
            )?;
        }
        write!(
            out,
            "frame_columns\tsegment\tindex\tpartial\telapsed_us\tspan_us\tactive_us\tloops\tmax_loop_us\tpresent_calls\tgeometry_upload_bytes\tloop_begin\tloop_end\tprojection_update_begin\tprojection_update_end\tprojection_updates_count\tretained_slow"
        )?;
        for phase in PHASES {
            write!(out, "\t{}_us", reel_core::profile::NAMES[phase as usize])?;
        }
        for phase in CALL_PHASES {
            write!(out, "\t{}_calls", reel_core::profile::NAMES[phase as usize])?;
        }
        wall::columns(out)?;
        native::columns(out)?;
        thread::columns(out)?;
        writeln!(out)?;
        let mut rows: Vec<_> = self.slow.iter().chain(&self.rows).collect();
        rows.sort_unstable_by_key(|frame| (frame.segment, frame.index));
        for frame in rows {
            write!(
                out,
                "frame_sample\t{}\t{}\t{}\t{}\t{}\t{}\t{}\t{}\t{}\t{}\t{}\t{}\t{}\t{}\t{}\t{}",
                frame.segment,
                frame.index,
                u8::from(frame.partial),
                frame.elapsed,
                frame.span,
                frame.work.active,
                frame.work.loops,
                frame.work.max_loop,
                frame.presented,
                frame.work.upload_bytes,
                frame.loop_begin,
                frame.loop_end,
                frame.update_begin,
                frame.update_end,
                frame.work.projection_updates,
                u8::from(self.rows.front().is_none_or(
                    |first| (frame.segment, frame.index) < (first.segment, first.index)
                ))
            )?;
            for value in frame.work.micros {
                write!(out, "\t{value}")?;
            }
            for value in frame.work.calls {
                write!(out, "\t{value}")?;
            }
            wall::values(out, frame.wall.as_ref())?;
            native::values(out, frame.native.as_ref())?;
            thread::values(out, frame.thread.as_ref())?;
            writeln!(out)?;
        }
        writeln!(out, "[reel-frame-report] end")
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    fn row(elapsed: u64, vm: u64, present: bool) -> Row {
        let mut row = Row {
            elapsed,
            active: 1000,
            loops: 1,
            max_loop: 1000,
            ..Default::default()
        };
        row.phases.micros[Phase::VmSlice as usize] = vm;
        row.phases.calls[Phase::Present as usize] = u64::from(present);
        row
    }
    #[test]
    fn native_samples_cross_loops_reset_at_labels_and_preserve_gauges() {
        let mut frames = Frames::default();
        frames.record("a", &row(1000, 0, true));
        frames.record_native(Some([10; native::FIELDS]));
        assert!(frames.rows[0].native.is_none());
        frames.record("a", &row(1100, 0, false));
        frames.record("a", &row(2000, 0, true));
        frames.record_native(Some([15; native::FIELDS]));
        let sample = frames.rows[1].native.unwrap();
        assert_eq!(&sample[..native::FIELDS - 2], &[5; native::FIELDS - 2]);
        assert_eq!(&sample[native::FIELDS - 2..], &[15; 2]);
        frames.record("b", &row(3000, 0, true));
        frames.record_native(Some([20; native::FIELDS]));
        assert!(frames.rows[2].native.is_none());
        frames.record("b", &row(4000, 0, true));
        frames.record_native(None);
        frames.record("b", &row(5000, 0, true));
        frames.record_native(Some([25; native::FIELDS]));
        assert!(frames.rows[4].native.is_none());
    }

    #[test]
    fn wall_frames_close_across_active_scopes_and_do_not_span_labels() {
        let _ledger = reel_core::profile::WallRecording::start().unwrap();
        let mut frames = Frames::default();
        let _scope = reel_core::profile::Scope::new(Phase::Session);
        frames.record("a", &row(1000, 0, true));
        frames.record("a", &row(2000, 0, false));
        frames.record("a", &row(3000, 0, true));
        let wall = frames.rows[1].wall.as_ref().unwrap();
        assert_eq!(wall.wall_ns, wall.nanos[Phase::Session as usize]);
        assert_eq!(wall.errors, 0);
        assert!(frames.rows[0].wall.is_none());
        frames.record("b", &row(4000, 0, true));
        assert!(frames.rows[2].wall.is_none());
    }

    #[test]
    fn small_slices_accumulate_until_present_and_span_includes_idle_time() {
        let mut frames = Frames::default();
        frames.record("animation", &row(1000, 1000, false));
        frames.record("animation", &row(2000, 2000, false));
        frames.record("animation", &row(3000, 3000, true));
        frames.record("animation", &row(20000, 1000, true));
        assert_eq!(
            (frames.rows[0].work.micros[0], frames.rows[0].work.loops),
            (6000, 3)
        );
        assert!(frames.rows[0].partial);
        assert!(!frames.rows[1].partial);
        assert_eq!(
            (frames.rows[1].span, frames.rows[1].work.active),
            (17000, 1000)
        );
    }
    #[test]
    fn label_boundaries_keep_partial_frames_and_report_unpresented_work() {
        let mut frames = Frames::default();
        frames.record("loading", &row(1000, 1000, false));
        frames.record("animation", &row(2000, 2000, true));
        frames.record("animation", &row(3000, 3000, false));
        assert_eq!(frames.discarded_loops, 1);
        assert_eq!(frames.rows[0].work.micros[0], 2000);
        assert_eq!(frames.pending.loops, 1);
        let mut output = Vec::new();
        frames.report(&mut output).unwrap();
        let text = String::from_utf8(output).unwrap();
        let width = text
            .lines()
            .find(|line| line.starts_with("frame_columns\t"))
            .unwrap()
            .split('\t')
            .count();
        assert!(
            text.lines()
                .filter(|line| line.starts_with("frame_sample\t"))
                .all(|line| line.split('\t').count() == width)
        );
    }
    #[test]
    fn retained_frames_have_labels_and_bounded_storage() {
        let mut frames = Frames::default();
        for index in 0..2000 {
            frames.record(&(index / 10).to_string(), &row(index * 1000, 0, true));
        }
        assert_eq!(frames.rows.len(), CAPACITY);
        assert_eq!(frames.labels.len(), LABELS);
        assert_eq!(
            frames.dropped,
            2000 - (frames.rows.len() + frames.slow.len()) as u64
        );
        assert!(
            frames
                .rows
                .iter()
                .chain(&frames.slow)
                .all(|row| frames.labels.iter().any(|(id, _)| *id == row.segment))
        );
    }

    #[test]
    fn slow_frames_survive_the_recent_ring_without_retaining_idle_gaps() {
        let mut frames = Frames::default();
        for index in 0..2000 {
            let mut sample = row(index * 1_000_000, 0, true);
            sample.active = if index == 1 { 200_000 } else { 1000 + index };
            frames.record("story", &sample);
        }
        assert_eq!(frames.slow.len(), SLOW_CAPACITY);
        assert!(
            frames
                .slow
                .iter()
                .any(|frame| frame.index == 1 && frame.work.active == 200_000)
        );
        assert!(
            frames
                .slow
                .iter()
                .all(|frame| frame.index == 1 || frame.index >= 1425)
        );
        assert_eq!(frames.dropped, 2000 - (CAPACITY + SLOW_CAPACITY) as u64);
        let mut output = Vec::new();
        frames.report(&mut output).unwrap();
        let output = String::from_utf8(output).unwrap();
        let indices: Vec<u64> = output
            .lines()
            .filter(|line| line.starts_with("frame_sample\t"))
            .map(|line| line.split('\t').nth(2).unwrap().parse().unwrap())
            .collect();
        assert_eq!(indices.len(), CAPACITY + SLOW_CAPACITY);
        assert!(indices.windows(2).all(|pair| pair[0] < pair[1]));
    }

    #[test]
    fn recent_and_slow_samples_keep_segment_order_when_frame_indices_restart() {
        let mut frames = Frames::default();
        let mut elapsed = 0;
        for index in 0..CAPACITY + 32 {
            elapsed += 16_667;
            let mut sample = row(elapsed, 0, true);
            if index == CAPACITY {
                sample.active = 200_000;
            }
            frames.record("old page", &sample);
        }
        for _ in 0..CAPACITY + 16 {
            elapsed += 16_667;
            frames.record("middle page", &row(elapsed, 0, true));
        }
        for _ in 0..4 {
            elapsed += 16_667;
            frames.record("current page", &row(elapsed, 0, true));
        }
        assert_eq!(frames.rows.front().unwrap().segment, 2);
        assert!(frames.rows.front().unwrap().index > 0);
        let mut output = Vec::new();
        frames.report(&mut output).unwrap();
        let output = String::from_utf8(output).unwrap();
        let columns: Vec<_> = output
            .lines()
            .find(|line| line.starts_with("frame_columns\t"))
            .unwrap()
            .split('\t')
            .collect();
        let retained = columns
            .iter()
            .position(|name| *name == "retained_slow")
            .unwrap();
        let samples: Vec<_> = output
            .lines()
            .filter(|line| line.starts_with("frame_sample\t"))
            .map(|line| {
                let values: Vec<_> = line.split('\t').collect();
                (
                    values[1].parse::<u64>().unwrap(),
                    values[2].parse::<u64>().unwrap(),
                    values[retained],
                )
            })
            .collect();
        assert!(
            samples
                .windows(2)
                .all(|pair| (pair[0].0, pair[0].1) < (pair[1].0, pair[1].1))
        );
        assert!(
            samples.contains(&(1, CAPACITY as u64, "1")),
            "old slow peak must stay historical"
        );
        for index in 0..4 {
            assert!(
                samples.contains(&(3, index, "0")),
                "new page frames remain in the recent ring"
            );
        }
    }

    #[test]
    fn loop_and_projection_sequences_cover_all_maintenance_work() {
        let mut frames = Frames::default();
        let mut first = row(1000, 10, true);
        first.phases.calls[Phase::ProjectionPublished as usize] = 2;
        frames.record("a", &first);
        let mut maintenance = row(2000, 20, false);
        maintenance.phases.calls[Phase::ProjectionPublished as usize] = 3;
        maintenance.phases.calls[Phase::VmSlice as usize] = 4;
        frames.record("a", &maintenance);
        let mut presented = row(3000, 30, true);
        presented.phases.calls[Phase::ProjectionPublished as usize] = 1;
        presented.phases.calls[Phase::VmSlice as usize] = 5;
        frames.record("a", &presented);
        let frame = &frames.rows[1];
        assert_eq!(
            (frame.loop_begin, frame.loop_end, frame.work.loops),
            (1, 3, 2)
        );
        assert_eq!(
            (
                frame.update_begin,
                frame.update_end,
                frame.work.projection_updates
            ),
            (2, 6, 4)
        );
        assert_eq!(frame.work.calls[0], 9);
        frames.record("b", &row(4000, 0, true));
        let frame = &frames.rows[2];
        assert!(frame.partial);
        assert_eq!((frame.loop_begin, frame.loop_end), (3, 4));
        assert_eq!((frame.update_begin, frame.update_end), (6, 6));
    }


}
