//! Bounded measurements collected in memory and emitted through the process output.
use crate::session::Game;
use reel_core::profile::{GeometryUploads, NAMES, Sample};
use std::{
    collections::VecDeque,
    io::{self, Write},
    sync::{
        atomic::{AtomicU64, Ordering},
        mpsc,
    },
    time::Instant,
};

const WINDOWS: usize = 512;
const SLOW: usize = 64;
const SEGMENTS: usize = 64;

#[cfg(feature = "performance")]
mod active;
#[cfg(all(feature = "performance", feature = "window"))]
pub(crate) mod desktop;
mod device;
mod effects;
mod frames;
mod timeline;
#[cfg(any(target_os = "vita", test))]
pub(crate) use device::DeviceSample;
static VM_BYTES: AtomicU64 = AtomicU64::new(0);
static GPU_BYTES: AtomicU64 = AtomicU64::new(0);

pub(crate) struct Live {
    stop: mpsc::SyncSender<()>,
    thread: Option<std::thread::JoinHandle<()>>,
}
impl Live {
    pub(crate) fn start() -> io::Result<Self> {
        drop(crate::media::take_profile_report());
        let (stop, stopped) = mpsc::sync_channel(1);
        // Unoptimized snapshot/formatting calls retain larger temporary frames.
        let stack_bytes = if cfg!(debug_assertions) {
            256 << 10
        } else {
            64 << 10
        };
        let thread = std::thread::Builder::new()
            .name("reel-probe".into())
            .stack_size(stack_bytes)
            .spawn(move || {
                use std::fmt::Write as _;
                let start = Instant::now();
                let mut previous = Sample::snapshot();
                let mut geometry = GeometryUploads::snapshot();
                let mut line = String::with_capacity(8192);
                let mut effect_rows = Vec::with_capacity(reel_render::profiling::EFFECT_CAPACITY);
                let interval = std::time::Duration::from_secs(1);
                eprintln!("[reel-probe] live sampling started, nested phase times overlap");
                while let Err(mpsc::RecvTimeoutError::Timeout) = stopped.recv_timeout(interval) {
                    if let Some(report) = crate::media::take_profile_report() {
                        let _ = std::io::Write::write_all(
                            &mut std::io::stderr().lock(),
                            report.as_bytes(),
                        );
                    }
                    let current = Sample::snapshot();
                    let delta = current.delta(previous);
                    previous = current;
                    let current_geometry = GeometryUploads::snapshot();
                    let uploads = current_geometry.delta(geometry);
                    geometry = current_geometry;
                    line.clear();
                    let _ = write!(
                        line,
                        "[reel-probe] t_ms={} vm={} gpu={} active=",
                        start.elapsed().as_millis(),
                        VM_BYTES.load(Ordering::Relaxed),
                        GPU_BYTES.load(Ordering::Relaxed)
                    );
                    for (i, elapsed) in Sample::active().iter().enumerate() {
                        if let Some(elapsed) = elapsed {
                            let _ = write!(line, "{}:{}ms,", NAMES[i], elapsed / 1000);
                        }
                    }
                    line.push_str(" work=");
                    for (i, name) in NAMES.iter().enumerate() {
                        if delta.calls[i] != 0 || delta.micros[i] != 0 {
                            let _ = write!(line, "{name}:{}/{};", delta.micros[i], delta.calls[i]);
                        }
                    }
                    let _ = write!(line, " geometry_upload={}/{}", uploads.bytes, uploads.calls);
                    eprintln!("{line}");
                    if device::append_live(&mut line) {
                        eprintln!("{line}");
                    }
                    effects::print(&mut effect_rows, &mut line, start.elapsed().as_millis());
                }
                effects::print(&mut effect_rows, &mut line, start.elapsed().as_millis());
            })?;
        Ok(Self {
            stop,
            thread: Some(thread),
        })
    }
}
impl Drop for Live {
    fn drop(&mut self) {
        let _ = self.stop.send(());
        if let Some(thread) = self.thread.take() {
            let _ = thread.join();
        }
    }
}

#[derive(Clone, Copy, Default)]
struct Row {
    elapsed: u64,
    active: u64,
    loops: u64,
    max_loop: u64,
    max_present_gap: u64,
    vm: u64,
    gpu: u64,
    phases: Sample,
    geometry: GeometryUploads,
}

#[cfg(test)]
mod tests;
impl Row {
    fn add(&mut self, other: Self) {
        self.elapsed = other.elapsed;
        self.active += other.active;
        self.loops += other.loops;
        self.max_loop = self.max_loop.max(other.max_loop);
        self.max_present_gap = self.max_present_gap.max(other.max_present_gap);
        self.vm = self.vm.max(other.vm);
        self.gpu = self.gpu.max(other.gpu);
        self.geometry.calls += other.geometry.calls;
        self.geometry.bytes += other.geometry.bytes;
        for i in 0..NAMES.len() {
            self.phases.micros[i] += other.phases.micros[i];
            self.phases.calls[i] += other.phases.calls[i];
        }
    }
}

pub(crate) struct Recording {
    #[cfg(feature = "performance")]
    active: Option<active::Active>,
    started: Instant,
    startup: Row,
    total: Row,
    pending: Row,
    window_start: u64,
    last_present: Option<u64>,
    last_geometry: GeometryUploads,
    windows: VecDeque<Row>,
    slow: VecDeque<Row>,
    segment: (String, Row),
    segments: VecDeque<(String, Row)>,
    device: device::DeviceSamples,
    timeline: timeline::Timeline,
    frames: frames::Frames,
    #[cfg(all(feature = "performance", feature = "window"))]
    desktop_trace: Option<desktop::Trace>,
}
impl Recording {
    pub(crate) fn new() -> Self {
        let startup = Row {
            phases: Sample::take(),
            ..Default::default()
        };
        Self {
            #[cfg(feature = "performance")]
            active: None,
            started: Instant::now(),
            startup,
            total: startup,
            pending: Row::default(),
            window_start: 0,
            last_present: None,
            last_geometry: GeometryUploads::snapshot(),
            windows: VecDeque::with_capacity(if cfg!(target_os = "vita") { 0 } else { WINDOWS }),
            slow: VecDeque::with_capacity(if cfg!(target_os = "vita") { 0 } else { SLOW }),
            segment: (String::new(), Row::default()),
            segments: VecDeque::with_capacity(SEGMENTS),
            device: device::DeviceSamples::default(),
            timeline: timeline::Timeline::default(),
            frames: frames::Frames::default(),
            #[cfg(all(feature = "performance", feature = "window"))]
            desktop_trace: None,
        }
    }

    /// Start one requested measurement through the ordinary session path.
    #[cfg(feature = "performance")]
    pub(crate) fn start(request: super::Request) -> io::Result<Self> {
        let active = active::Active::start(request)?;
        let mut recording = Self::new();
        recording.active = Some(active);
        Ok(recording)
    }

    #[cfg(all(feature = "performance", feature = "window"))]
    pub(crate) fn enable_desktop_trace(&mut self) -> desktop::Trace {
        let trace = desktop::Trace::new(self.started);
        self.desktop_trace = Some(trace.clone());
        trace
    }

    /// End collection while retaining its request and rows for final publication
    /// after the native graphics device has shut down.
    #[cfg(all(feature = "performance", any(target_os = "vita", test)))]
    pub(crate) fn stop(&mut self) {
        if let Some(active) = &mut self.active {
            active.stop();
        }
    }

    /// Export already recorded ordinary intervals after session cleanup. Repeated
    /// calls are inert. `closed` denotes success; other outcomes retain the error.
    #[cfg(feature = "performance")]
    pub(crate) fn finish(&mut self, title: &str, outcome: &str) -> io::Result<()> {
        let Some(active) = self.active.as_mut() else {
            return Ok(());
        };
        active.stop();
        let request = active.request.clone();
        let result = (|| {
            let file = std::fs::File::create(request.output.join("frames.tsv"))?;
            let mut output = io::BufWriter::with_capacity(64 << 10, file);
            self.write_report(&mut output, title, outcome)?;
            output.flush()
        })();
        let error = result
            .as_ref()
            .err()
            .map(ToString::to_string)
            .or_else(|| (outcome != "closed").then(|| outcome.to_owned()));
        let status = request.write_status(
            if error.is_some() {
                super::StatusState::Error
            } else {
                super::StatusState::Complete
            },
            error.as_deref(),
        );
        drop(self.active.take());
        result.and(status)
    }

    #[cfg(any(target_os = "vita", test))]
    pub(crate) fn record_device(
        &mut self,
        sample: DeviceSample,
        main_bytes: u64,
        cdram_bytes: u64,
    ) {
        self.device.record(
            self.started.elapsed().as_micros() as u64,
            sample,
            main_bytes,
            cdram_bytes,
        );
    }

    pub(crate) fn record(
        &mut self,
        started: Instant,
        story: Option<&Game>,
        gpu: u64,
        title: &str,
    ) -> bool {
        let _observer = reel_core::profile::Scope::new(reel_core::profile::Phase::Observer);
        let vm = story.map_or(0, |story| {
            story.session.vm().heap().budget_usage().charged_bytes()
        });
        VM_BYTES.store(vm, Ordering::Relaxed);
        GPU_BYTES.store(gpu, Ordering::Relaxed);
        let elapsed = self.started.elapsed().as_micros() as u64;
        let active = started.elapsed().as_micros() as u64;
        let phases = Sample::take();
        let geometry = GeometryUploads::snapshot();
        let gap = if phases.calls[reel_core::profile::Phase::Present as usize] != 0 {
            self.last_present
                .replace(elapsed)
                .map_or(0, |last| elapsed - last)
        } else {
            0
        };
        let row = Row {
            elapsed,
            active,
            loops: 1,
            max_loop: active,
            max_present_gap: gap,
            vm,
            gpu,
            phases,
            geometry: geometry.delta(self.last_geometry),
        };
        self.last_geometry = geometry;
        self.record_row(title, row, story)
    }

    fn record_row(&mut self, title: &str, row: Row, story: Option<&Game>) -> bool {
        self.timeline.record(title, &row, story);
        self.frames.record(title, &row);
        self.total.add(row);
        self.pending.add(row);
        if self.segment.0 != title {
            let previous = std::mem::replace(&mut self.segment, (title.into(), Row::default()));
            if previous.1.loops != 0 {
                if self.segments.len() == SEGMENTS {
                    self.segments.pop_front();
                }
                self.segments.push_back(previous);
            }
        }
        self.segment.1.add(row);
        if !cfg!(target_os = "vita") && row.active >= 50_000 {
            if self.slow.len() == SLOW {
                self.slow.pop_front();
            }
            self.slow.push_back(row);
        }
        if !cfg!(target_os = "vita") && row.elapsed - self.window_start >= 250_000 {
            if self.windows.len() == WINDOWS {
                self.windows.pop_front();
            }
            self.windows.push_back(std::mem::take(&mut self.pending));
            self.window_start = row.elapsed;
        }
        row.phases.calls[reel_core::profile::Phase::Present as usize] != 0
    }

    #[cfg(target_os = "vita")]
    pub(crate) fn record_submission(&mut self, values: Option<[u64; frames::NATIVE_FIELDS]>) {
        self.frames.record_native(values);
    }

    pub(crate) fn report(
        &self,
        out: &mut impl Write,
        title: &str,
        outcome: &str,
    ) -> io::Result<()> {
        writeln!(out, "title\t{}", title.replace(['\t', '\r', '\n'], " "))?;
        writeln!(out, "outcome\t{}", outcome.replace(['\t', '\r', '\n'], " "))?;
        #[cfg(all(feature = "performance", feature = "window"))]
        let desktop_bytes = self.desktop_trace.as_ref().map_or(0, desktop::Trace::bytes);
        #[cfg(not(all(feature = "performance", feature = "window")))]
        let desktop_bytes = 0;
        writeln!(
            out,
            "recording_bytes\t{}",
            (self.windows.capacity() + self.slow.capacity()) * std::mem::size_of::<Row>()
                + self.segments.capacity() * std::mem::size_of::<(String, Row)>()
                + self
                    .segments
                    .iter()
                    .map(|(label, _)| label.capacity())
                    .sum::<usize>()
                + self.segment.0.capacity()
                + self.device.bytes()
                + self.timeline.bytes()
                + self.frames.bytes()
                + desktop_bytes
        )?;
        writeln!(
            out,
            "timing\tElapsed microseconds; nested phases overlap; read/decode include worker time; present includes blocking; idle gaps are included in present_gap"
        )?;
        writeln!(
            out,
            "memory\tVM and GPU resource ledgers; not process or driver memory"
        )?;
        write!(
            out,
            "kind\tlabel\telapsed_us\tactive_us\tloops\tmax_loop_us\tmax_present_gap_us\tvm_peak_bytes\tgpu_peak_bytes\tgeometry_upload_bytes\tgeometry_transfer_calls"
        )?;
        for name in NAMES {
            write!(out, "\t{name}_us\t{name}_calls")?;
        }
        writeln!(out)?;
        fn row(out: &mut impl Write, kind: &str, label: &str, r: Row) -> io::Result<()> {
            write!(
                out,
                "{kind}\t{}\t{}\t{}\t{}\t{}\t{}\t{}\t{}\t{}\t{}",
                label.replace(['\t', '\r', '\n'], " "),
                r.elapsed,
                r.active,
                r.loops,
                r.max_loop,
                r.max_present_gap,
                r.vm,
                r.gpu,
                r.geometry.bytes,
                r.geometry.calls
            )?;
            for i in 0..NAMES.len() {
                write!(out, "\t{}\t{}", r.phases.micros[i], r.phases.calls[i])?;
            }
            writeln!(out)
        }
        row(out, "startup", "", self.startup)?;
        row(out, "total", "", self.total)?;
        for (label, r) in &self.segments {
            row(out, "segment", label, *r)?;
        }
        if self.segment.1.loops != 0 {
            row(out, "segment", &self.segment.0, self.segment.1)?;
        }
        for r in &self.windows {
            row(out, "window", "", *r)?;
        }
        if !cfg!(target_os = "vita") && self.pending.loops != 0 {
            row(out, "window", "", self.pending)?;
        }
        for r in &self.slow {
            row(out, "slow", "", *r)?;
        }
        out.flush()
    }

    fn write_report(&self, mut out: &mut impl Write, title: &str, outcome: &str) -> io::Result<()> {
        #[cfg(feature = "performance")]
        if let Some(active) = &self.active {
            writeln!(
                out,
                "performance_request\t{}",
                serde_json::to_string(&active.request).map_err(io::Error::other)?
            )?;
            writeln!(
                out,
                "performance_scope\t{}",
                if active.request.frame.is_some() {
                    "fixed_frame_setup"
                } else {
                    "ordinary_session"
                }
            )?;
        }
        writeln!(out, "[reel-probe-report] begin")?;
        self.report(&mut out, title, outcome)?;
        writeln!(out, "[reel-probe-report] end")?;
        self.timeline.report(&mut out)?;
        self.frames.report(&mut out)?;
        self.device.write_memory_peaks(&mut out)?;
        #[cfg(all(feature = "performance", feature = "window"))]
        if let Some(trace) = &self.desktop_trace {
            trace.report(&mut out)?;
        }
        let mut native = String::with_capacity(8192);
        if device::append_live(&mut native) {
            writeln!(out, "{native}")?;
        }
        out.flush()
    }
}

#[cfg(feature = "performance")]
impl Drop for Recording {
    fn drop(&mut self) {
        if let Some(active) = self.active.take() {
            let _ = active.request.write_status(
                super::StatusState::Error,
                Some("performance recording ended without a terminal result"),
            );
        }
    }
}
