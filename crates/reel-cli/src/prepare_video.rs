//! Offline H.264/AAC preparation through FFmpeg and FFprobe on `PATH`.
//!
//! Each conversion runs synchronously with one decoder thread and two encoder
//! threads. Frame buffers are estimated before conversion; codec subprocess RSS
//! is allocated by the external tools and is not a Reel budget-pool measurement.
//! Tool selection and identity are cached for the current CLI process.
use crate::prepare_media::{Tools as MediaTools, command, run, run_to_file};
use serde::{Deserialize, Serialize};
use std::{
    fs::File,
    io::{self, BufRead, BufReader, Read, Seek, SeekFrom},
    path::{Path, PathBuf},
    process::Command,
    sync::OnceLock,
};

/// Arrangement of color and coverage in the encoded video frame.
#[derive(Clone, Copy, Debug, Default, Deserialize, Serialize)]
#[serde(rename_all = "snake_case")]
pub enum AlphaLayout {
    /// Use the complete video frame as opaque color.
    #[default]
    Native,
    /// Preserve color above a coverage image; scale each half independently.
    TopBottom,
}

/// Portable H.264 baseline/yuv420p and optional stereo AAC-LC output settings.
#[derive(Clone, Copy, Debug)]
pub struct Options {
    /// Maximum encoded width and height; the source is never enlarged.
    pub size: [u32; 2],
    /// Target video bitrate in bits per second; audio uses 128000 bits per second.
    pub bitrate: u32,
    pub alpha_layout: AlphaLayout,
}

/// Identify the resolved executables, their contents, linked library versions,
/// build configuration and selected H.264 encoder for the video recipe digest.
pub fn external_tools_identity() -> io::Result<String> {
    Ok(Tools::discover()?.identity.clone())
}

/// Convert one video and stream the validated, seekable MP4 to the export.
///
/// Dimensions fit `size` while preserving aspect ratio to integer alignment:
/// both axes are even, and packed color/coverage frames have a height divisible
/// by four. Frames retain their timestamps without frame-rate conversion. The
/// completed file is decoded by FFprobe to check every frame timestamp, count,
/// duration, profile, pixel layout and optional audio before publication.
///
/// Returns a working-set estimate (32 MiB plus source/output frame storage and
/// reference buffers). `memory_bytes` rejects estimates above that limit and
/// limits any single FFmpeg allocation. External codec RSS is not a hard-capped
/// or measured quantity. Missing tools or H.264/AAC encoders produce an error.
pub fn prepare(
    source: &Path,
    mut output: impl io::Write,
    options: Options,
    memory_bytes: u64,
) -> io::Result<u64> {
    if options.size.contains(&0) || !(16_000..=100_000_000).contains(&options.bitrate) {
        return Err(invalid(
            "video size must be positive and bitrate must be 16000..100000000",
        ));
    }
    let input = Input {
        path: source,
        demuxer: detect_container(source)?,
    };
    let tools = Tools::discover()?;
    let mut original = probe(tools, input, false, memory_bytes)?;
    let dimensions = fitted_size(original.size, options.size, options.alpha_layout)?;
    let workspace = workspace_bytes(original.size, dimensions)?;
    if workspace > memory_bytes {
        return Err(invalid(format!(
            "video preparation estimates {workspace} workspace bytes; limit is {memory_bytes}"
        )));
    }
    original.read_timeline(tools, input, memory_bytes)?;
    let temporary = tempfile::Builder::new()
        .prefix(".reel-video-")
        .suffix(".mp4")
        .tempfile()?
        .into_temp_path();
    let mut command = convert_command(
        tools,
        input,
        &temporary,
        dimensions,
        options,
        &original.stream.time_base,
        memory_bytes,
    );
    run(&mut command, "FFmpeg video conversion")?;
    let converted = probe(
        tools,
        Input {
            path: &temporary,
            demuxer: "mov",
        },
        true,
        memory_bytes,
    )?;
    validate(&original, &converted, dimensions)?;
    io::copy(&mut File::open(&temporary)?, &mut output)?;
    Ok(workspace)
}

#[derive(Clone, Copy, Debug)]
struct Input<'a> {
    path: &'a Path,
    demuxer: &'static str,
}

const ASF_HEADER_GUID: [u8; 16] = [
    0x30, 0x26, 0xB2, 0x75, 0x8E, 0x66, 0xCF, 0x11, 0xA6, 0xD9, 0x00, 0xAA, 0x00, 0x62, 0xCE, 0x6C,
];

/// Identify an allowlisted single-file video container from leading magic bytes.
///
/// Rejects playlist/manifest formats (such as HLS `#EXTM3U`, FFmpeg `ffconcat`,
/// and MPEG-DASH XML) and unrecognized containers before spawning FFmpeg/FFprobe.
fn detect_container(source: &Path) -> io::Result<&'static str> {
    let mut file = File::open(source)?;
    let mut header = [0u8; 512];
    let mut read = 0;
    while read < header.len() {
        let count = file.read(&mut header[read..])?;
        if count == 0 {
            break;
        }
        read += count;
    }
    detect_container_bytes(&header[..read]).ok_or_else(|| {
        invalid(format!(
            "unsupported or unrecognized video container: {}",
            source.display()
        ))
    })
}

fn detect_container_bytes(header: &[u8]) -> Option<&'static str> {
    // EBML header used by Matroska (.mkv) and WebM (.webm).
    if header.starts_with(&[0x1A, 0x45, 0xDF, 0xA3]) {
        return Some("matroska");
    }
    // ISO Base Media / QuickTime (.mp4, .mov, .m4v, .3gp).
    // A MOV may start with padding atoms. Skip only complete atoms in the
    // bounded probe and still require a recognized box at the next boundary.
    let mut boxes = header;
    while boxes.len() >= 8 {
        let header = boxes;
        let box_size = u32::from_be_bytes([header[0], header[1], header[2], header[3]]);
        let box_type = &header[4..8];
        if box_type == b"ftyp" && header.len() >= 12 && (box_size >= 16 || box_size == 1) {
            return Some("mov");
        }
        if matches!(box_type, b"moov" | b"mdat")
            && (box_size >= 8 || box_size == 1 || (box_size == 0 && box_type == b"mdat"))
        {
            return Some("mov");
        }
        if !matches!(box_type, b"wide" | b"free" | b"skip") || box_size < 8 {
            break;
        }
        let Some(tail) = boxes.get(box_size as usize..) else {
            break;
        };
        boxes = tail;
    }
    // RIFF AVI (.avi).
    if header.len() >= 12 && &header[0..4] == b"RIFF" && &header[8..12] == b"AVI " {
        return Some("avi");
    }
    // Ogg container (.ogv, .ogg).
    if header.starts_with(b"OggS") {
        return Some("ogg");
    }
    // Flash Video (.flv).
    if header.starts_with(b"FLV\x01") {
        return Some("flv");
    }
    // Advanced Systems Format (.wmv, .asf).
    if header.starts_with(&ASF_HEADER_GUID) {
        return Some("asf");
    }
    // MPEG-TS (.ts): require three consecutive 188-byte packet sync bytes.
    if header.len() >= 377 && header[0] == 0x47 && header[188] == 0x47 && header[376] == 0x47 {
        return Some("mpegts");
    }
    None
}

fn convert_command(
    tools: &Tools,
    input: Input<'_>,
    temporary: &Path,
    dimensions: [u32; 2],
    options: Options,
    time_base: &str,
    memory_bytes: u64,
) -> Command {
    let mut command = command(&tools.ffmpeg);
    command.args(["-v", "error", "-nostdin", "-y", "-max_alloc"]);
    command.arg(memory_bytes.to_string());
    command.args([
        "-threads",
        "1",
        "-copyts",
        "-start_at_zero",
        "-protocol_whitelist",
        "file",
        "-f",
        input.demuxer,
        "-i",
    ]);
    command.arg(input.path);
    match options.alpha_layout {
        AlphaLayout::Native => {
            command.args(["-map", "0:v:0", "-vf"]);
            command.arg(format!(
                "scale={}:{}:flags=lanczos,setsar=1",
                dimensions[0], dimensions[1]
            ));
        }
        AlphaLayout::TopBottom => {
            let width = dimensions[0];
            let height = dimensions[1] / 2;
            command.args([
                "-filter_complex",
                &format!(
                    "[0:v:0]split=2[c][a];[c]crop=iw:ih/2:0:0:exact=1,scale={width}:{height}:flags=lanczos[c1];\
                     [a]crop=iw:ih/2:0:ih/2:exact=1,scale={width}:{height}:flags=lanczos[a1];\
                     [c1][a1]vstack=inputs=2,setsar=1[v]"
                ),
                "-map",
                "[v]",
            ]);
        }
    }
    command.args([
        "-map",
        "0:a:0?",
        "-map_metadata",
        "-1",
        "-map_chapters",
        "-1",
        "-c:v",
        tools.encoder,
        "-pix_fmt",
        "yuv420p",
        "-bf",
        "0",
        "-g",
        "60",
        "-threads:v",
        "2",
        "-filter_threads",
        "1",
        "-filter_complex_threads",
        "1",
        "-fps_mode:v",
        "passthrough",
        "-enc_time_base:v",
        time_base,
        "-b:v",
    ]);
    command.arg(options.bitrate.to_string());
    if tools.encoder == "libx264" {
        command.args(["-profile:v", "baseline", "-preset", "medium", "-refs", "1"]);
    } else {
        command.args([
            "-profile:v",
            "constrained_baseline",
            "-allow_skip_frames",
            "0",
        ]);
    }
    command.args([
        "-c:a",
        "aac",
        "-profile:a",
        "aac_low",
        "-b:a",
        "128000",
        "-ar",
        "48000",
        "-ac",
        "2",
        "-threads:a",
        "1",
        "-movflags",
        "+faststart",
        "-f",
        "mp4",
    ]);
    command.arg(temporary.as_os_str());
    command
}

fn invalid(message: impl std::fmt::Display) -> io::Error {
    io::Error::new(io::ErrorKind::InvalidInput, message.to_string())
}

struct Tools {
    ffmpeg: PathBuf,
    ffprobe: PathBuf,
    encoder: &'static str,
    identity: String,
}

impl Tools {
    fn discover() -> io::Result<&'static Self> {
        static TOOLS: OnceLock<Tools> = OnceLock::new();
        if let Some(tools) = TOOLS.get() {
            return Ok(tools);
        }
        let common = MediaTools::discover()?;
        let ffmpeg = common.ffmpeg.clone();
        let ffprobe = common.ffprobe.clone();
        let mut identity = common.identity.clone();
        let encoders = run(
            command(&ffmpeg).args(["-hide_banner", "-encoders"]),
            "FFmpeg encoder discovery",
        )?;
        let encoders = String::from_utf8_lossy(&encoders);
        let has = |name: &str| {
            encoders
                .lines()
                .any(|line| line.split_whitespace().nth(1) == Some(name))
        };
        let encoder = if has("libx264") {
            "libx264"
        } else if has("libopenh264") {
            "libopenh264"
        } else {
            return Err(invalid(
                "video preparation needs FFmpeg with libx264 or libopenh264",
            ));
        };
        if !has("aac") {
            return Err(invalid(
                "video preparation needs FFmpeg with the AAC encoder",
            ));
        }
        identity.push_str(encoder);
        Ok(TOOLS.get_or_init(|| Self {
            ffmpeg,
            ffprobe,
            encoder,
            identity,
        }))
    }
}

fn fitted_size(source: [u32; 2], bounds: [u32; 2], alpha: AlphaLayout) -> io::Result<[u32; 2]> {
    if source.contains(&0) || bounds.contains(&0) {
        return Err(invalid("video dimensions must be positive"));
    }
    let height_alignment = match alpha {
        AlphaLayout::Native => 2,
        AlphaLayout::TopBottom if source[1].is_multiple_of(2) => 4,
        AlphaLayout::TopBottom => {
            return Err(invalid("top_bottom video must have an even source height"));
        }
    };
    let scale = (f64::from(bounds[0]) / f64::from(source[0]))
        .min(f64::from(bounds[1]) / f64::from(source[1]))
        .min(1.);
    let width = (f64::from(source[0]) * scale).floor() as u32 / 2 * 2;
    let height =
        (f64::from(source[1]) * scale).floor() as u32 / height_alignment * height_alignment;
    if width == 0 || height == 0 {
        return Err(invalid(
            "video is too small for the requested chroma/alpha alignment",
        ));
    }
    Ok([width, height])
}

fn workspace_bytes(source: [u32; 2], output: [u32; 2]) -> io::Result<u64> {
    (u64::from(source[0]) * u64::from(source[1]))
        .checked_add(u64::from(output[0]) * u64::from(output[1]))
        .and_then(|pixels| pixels.checked_mul(24))
        .and_then(|bytes| bytes.checked_add(32 << 20))
        .ok_or_else(|| invalid("video workspace estimate overflows"))
}

#[derive(Deserialize, Default)]
struct ProbeResult {
    #[serde(default)]
    streams: Vec<Stream>,
    #[serde(default)]
    format: Container,
}

#[derive(Deserialize, Default)]
struct Container {
    duration: Option<String>,
}

#[derive(Deserialize, Default)]
struct Stream {
    #[serde(default)]
    codec_name: String,
    #[serde(default)]
    profile: String,
    #[serde(default)]
    width: u32,
    #[serde(default)]
    height: u32,
    #[serde(default)]
    has_b_frames: u32,
    #[serde(default)]
    pix_fmt: String,
    #[serde(default)]
    avg_frame_rate: String,
    #[serde(default)]
    r_frame_rate: String,
    #[serde(default)]
    time_base: String,
    duration: Option<String>,
    sample_rate: Option<String>,
    channels: Option<u32>,
}

struct Video {
    stream: Stream,
    audio: Option<Stream>,
    size: [u32; 2],
    frames: u64,
    rate: f64,
    duration: f64,
    timeline: Option<Timeline>,
}

impl Video {
    fn read_timeline(
        &mut self,
        tools: &Tools,
        input: Input<'_>,
        memory_bytes: u64,
    ) -> io::Result<()> {
        let timeline = timeline(tools, input, memory_bytes)?;
        if self.duration <= 0.
            || timeline.frames == 0
            || self.rate <= 0.
            || rational(&self.stream.time_base).is_none_or(|value| value <= 0.)
        {
            return Err(invalid(format!(
                "video needs finite dimensions, duration, frame count and rate: {}",
                input.path.display()
            )));
        }
        self.frames = timeline.frames;
        self.timeline = Some(timeline);
        Ok(())
    }
}

struct Timeline {
    file: File,
    frames: u64,
}

fn timeline_command(ffprobe: &Path, input: Input<'_>, memory_bytes: u64) -> Command {
    let mut command = command(ffprobe);
    command
        .args([
            "-v",
            "error",
            "-max_alloc",
            &memory_bytes.to_string(),
            "-threads",
            "1",
            "-protocol_whitelist",
            "file",
            "-f",
            input.demuxer,
            "-select_streams",
            "v:0",
            "-show_frames",
            "-show_entries",
            "frame=best_effort_timestamp:frame_side_data=",
            "-of",
            "csv=p=0",
            "-i",
        ])
        .arg(input.path);
    command
}

// Frame timestamps stay on disk, with only one bounded line in memory. This is
// also the decoded-frame count: validation does not need a second decode pass.
fn timeline(tools: &Tools, input: Input<'_>, memory_bytes: u64) -> io::Result<Timeline> {
    let mut command = timeline_command(&tools.ffprobe, input, memory_bytes);
    let mut file = run_to_file(&mut command, "FFprobe video frame timestamps")?;
    let mut frames = 0;
    {
        let mut reader = BufReader::new(&mut file);
        let mut line = String::new();
        while next_timestamp(&mut reader, &mut line)?.is_some() {
            frames += 1;
        }
    }
    file.seek(SeekFrom::Start(0))?;
    Ok(Timeline { file, frames })
}

fn next_timestamp(reader: &mut impl BufRead, line: &mut String) -> io::Result<Option<i64>> {
    loop {
        line.clear();
        let length = (&mut *reader).take(128).read_line(line)?;
        if length == 0 {
            return Ok(None);
        }
        if length == 128 {
            return Err(invalid("video frame timestamp exceeds 127 bytes"));
        }
        let value = line.trim().split(',').next().unwrap_or("");
        if value.is_empty() {
            continue;
        }
        return value
            .parse()
            .map(Some)
            .map_err(|_| invalid("video frame has no valid presentation timestamp"));
    }
}

fn probe_command(ffprobe: &Path, input: Input<'_>, selection: &str, memory_bytes: u64) -> Command {
    let mut command = command(ffprobe);
    command.args([
        "-v",
        "error",
        "-max_alloc",
        &memory_bytes.to_string(),
        "-threads",
        "1",
        "-protocol_whitelist",
        "file",
        "-f",
        input.demuxer,
        "-select_streams",
        selection,
        "-show_entries",
        "stream=codec_name,profile,width,height,pix_fmt,has_b_frames,avg_frame_rate,r_frame_rate,time_base,duration,sample_rate,channels:format=duration",
        "-of",
        "json",
        "-i",
    ]);
    command.arg(input.path);
    command
}

fn probe(
    tools: &Tools,
    input: Input<'_>,
    count_frames: bool,
    memory_bytes: u64,
) -> io::Result<Video> {
    let probe_stream = |selection: &str| -> io::Result<(Option<Stream>, Container)> {
        let mut command = probe_command(&tools.ffprobe, input, selection, memory_bytes);
        let bytes = run(&mut command, "FFprobe video metadata")?;
        let result: ProbeResult = serde_json::from_slice(&bytes)
            .map_err(|error| invalid(format!("FFprobe metadata: {error}")))?;
        Ok((result.streams.into_iter().next(), result.format))
    };
    let (stream, container) = probe_stream("v:0")?;
    let stream = stream.ok_or_else(|| {
        invalid(format!(
            "video has no video stream: {}",
            input.path.display()
        ))
    })?;
    let size = [stream.width, stream.height];
    let duration = number(stream.duration.as_deref())
        .or_else(|| number(container.duration.as_deref()))
        .unwrap_or(0.);
    let rate = rational(&stream.avg_frame_rate)
        .filter(|rate| *rate > 0.)
        .or_else(|| rational(&stream.r_frame_rate))
        .unwrap_or(0.);
    if size.contains(&0) {
        return Err(invalid(format!(
            "video needs finite dimensions, duration, frame count and rate: {}",
            input.path.display()
        )));
    }
    let mut video = Video {
        stream,
        audio: probe_stream("a:0")?.0,
        size,
        frames: 0,
        rate,
        duration,
        timeline: None,
    };
    if count_frames {
        video.read_timeline(tools, input, memory_bytes)?;
    }
    Ok(video)
}

fn number(value: Option<&str>) -> Option<f64> {
    value?
        .parse::<f64>()
        .ok()
        .filter(|number| number.is_finite())
}

fn rational(value: &str) -> Option<f64> {
    let (numerator, denominator) = value.split_once('/')?;
    let numerator = number(Some(numerator))?;
    let denominator = number(Some(denominator))?;
    (denominator > 0.).then_some(numerator / denominator)
}

fn validate(source: &Video, output: &Video, size: [u32; 2]) -> io::Result<()> {
    let stream = &output.stream;
    if output.size != size
        || stream.codec_name != "h264"
        || !matches!(stream.profile.as_str(), "Baseline" | "Constrained Baseline")
        || stream.pix_fmt != "yuv420p"
        || stream.has_b_frames != 0
    {
        return Err(invalid(
            "prepared video does not satisfy H.264 baseline/yuv420p dimensions",
        ));
    }
    if source.frames != output.frames
        || (source.duration - output.duration).abs() > 1. / source.rate + 0.001
    {
        return Err(invalid(format!(
            "video timing changed: source {}/{}fps/{}s; output {}/{}fps/{}s",
            source.frames,
            source.rate,
            source.duration,
            output.frames,
            output.rate,
            output.duration
        )));
    }
    compare_timestamps(source, output)?;
    match (&source.audio, &output.audio) {
        (None, None) => {}
        (Some(original), Some(converted))
            if converted.codec_name == "aac"
                && converted.profile == "LC"
                && converted.sample_rate.as_deref() == Some("48000")
                && converted.channels == Some(2) =>
        {
            if let (Some(before), Some(after)) = (
                number(original.duration.as_deref()),
                number(converted.duration.as_deref()),
            ) && (before - after).abs() > 0.1
            {
                return Err(invalid("video audio duration changed by more than 100 ms"));
            }
        }
        _ => {
            return Err(invalid(
                "prepared video must preserve optional audio as stereo AAC-LC/48000 Hz",
            ));
        }
    }
    Ok(())
}

fn compare_timestamps(source: &Video, output: &Video) -> io::Result<()> {
    let source_time_base = rational(&source.stream.time_base)
        .filter(|value| *value > 0.)
        .ok_or_else(|| invalid("source video has no valid timestamp time base"))?;
    let output_time_base = rational(&output.stream.time_base)
        .filter(|value| *value > 0.)
        .ok_or_else(|| invalid("prepared video has no valid timestamp time base"))?;
    let reader = |timeline: &Option<Timeline>| -> io::Result<_> {
        let mut file = timeline
            .as_ref()
            .ok_or_else(|| invalid("video timestamps were not decoded"))?
            .file
            .try_clone()?;
        file.seek(SeekFrom::Start(0))?;
        Ok(BufReader::new(file))
    };
    let mut source_reader = reader(&source.timeline)?;
    let mut output_reader = reader(&output.timeline)?;
    let (mut source_line, mut output_line) = (String::new(), String::new());
    let mut origin = None;
    let mut index = 0;
    // Rescaling may round a presentation time by half an output clock tick.
    // avg_frame_rate is container bookkeeping and can differ for identical PTS.
    let tolerance = output_time_base / 2. + 1e-9;
    loop {
        match (
            next_timestamp(&mut source_reader, &mut source_line)?,
            next_timestamp(&mut output_reader, &mut output_line)?,
        ) {
            (None, None) => return Ok(()),
            (Some(before), Some(after)) => {
                let before = before as f64 * source_time_base;
                let after = after as f64 * output_time_base;
                let (first_before, first_after) = *origin.get_or_insert((before, after));
                if ((before - first_before) - (after - first_after)).abs() > tolerance {
                    return Err(invalid(format!(
                        "video frame {index} presentation time changed: {}s to {}s",
                        before - first_before,
                        after - first_after
                    )));
                }
                index += 1;
            }
            _ => return Err(invalid("video decoded frame count changed")),
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn fitting_preserves_density_and_chroma_alignment() {
        assert_eq!(
            fitted_size([1024, 768], [960, 544], AlphaLayout::Native).unwrap(),
            [724, 544]
        );
        assert_eq!(
            fitted_size([1920, 2160], [960, 544], AlphaLayout::TopBottom).unwrap(),
            [482, 544]
        );
        assert_eq!(
            fitted_size([320, 242], [960, 544], AlphaLayout::Native).unwrap(),
            [320, 242]
        );
        assert_eq!(
            fitted_size([320, 242], [960, 544], AlphaLayout::TopBottom).unwrap(),
            [320, 240]
        );
        assert!(fitted_size([320, 241], [960, 544], AlphaLayout::TopBottom).is_err());
    }

    #[test]
    fn container_detection_accepts_single_file_video_headers() {
        assert_eq!(
            detect_container_bytes(b"\x00\x00\x00\x18ftypisom\x00\x00\x02\x00"),
            Some("mov")
        );
        assert_eq!(
            detect_container_bytes(b"\x00\x00\x00\x14ftypqt  \x20\x05\x03\x00"),
            Some("mov")
        );
        assert_eq!(
            detect_container_bytes(b"\x00\x00\x00\x01ftypisom\x00\x00\x00\x00"),
            Some("mov")
        );
        assert_eq!(
            detect_container_bytes(b"\x00\x00\x00\x20moov\x00\x00\x00\x00"),
            Some("mov")
        );
        assert_eq!(
            detect_container_bytes(b"\x00\x00\x00\x00mdat\x00\x00\x00\x00"),
            Some("mov")
        );
        assert_eq!(
            detect_container_bytes(b"\x00\x00\x00\x08wide\x00\x00\x01\x00mdat"),
            Some("mov")
        );
        assert_eq!(
            detect_container_bytes(&[0x1A, 0x45, 0xDF, 0xA3, 0x9F, 0x42, 0x86, 0x81]),
            Some("matroska")
        );
        assert_eq!(
            detect_container_bytes(b"RIFF\x24\x00\x00\x00AVI LIST"),
            Some("avi")
        );
        assert_eq!(detect_container_bytes(b"OggS\x00\x02\x00\x00"), Some("ogg"));
        assert_eq!(
            detect_container_bytes(b"FLV\x01\x05\x00\x00\x00\x09"),
            Some("flv")
        );
        assert_eq!(detect_container_bytes(&ASF_HEADER_GUID), Some("asf"));
        let mut mpegts = vec![0u8; 377];
        mpegts[0] = 0x47;
        mpegts[188] = 0x47;
        mpegts[376] = 0x47;
        assert_eq!(detect_container_bytes(&mpegts), Some("mpegts"));
    }

    #[test]
    fn mov_padding_requires_a_recognized_box_on_a_valid_boundary() {
        assert_eq!(
            detect_container_bytes(b"\0\0\0\x0cfreeABCD\0\0\0\x08skip\0\0\0\x18ftypisom"),
            Some("mov")
        );
        for bytes in [
            b"\0\0\0\0free\0\0\0\x18ftypisom".as_slice(),
            b"\0\0\0\x09wide\0\0\0\x18ftypisom",
            b"\0\0\0\x08skip",
            b"\xff\xff\xff\xfffree\0\0\0\x18ftypisom",
        ] {
            assert_eq!(detect_container_bytes(bytes), None);
        }
    }

    #[test]
    fn container_detection_rejects_playlists_manifests_and_unknown_formats() {
        let rejected: &[&[u8]] = &[
            b"",
            b"#EXTM3U\n#EXT-X-VERSION:3\n#EXTINF:10.0,\nfile:///etc/passwd\n#EXT-X-ENDLIST\n",
            b"  #EXTM3U\n#EXTINF:1.0,\nsecret.mp4\n",
            b"ffconcat version 1.0\nfile '/etc/passwd'\n",
            b"<?xml version=\"1.0\"?><MPD></MPD>",
            b"[playlist]\nFile1=/etc/passwd\n",
            b"RIFF\x24\x00\x00\x00WAVEfmt ",
            b"RIFF\x24\x00\x00\x00WEBPVP8 ",
            b"the free world is wide",
            b"the wide world",
            b"\x00\x00\x00\x08ftypisom",
            b"\x00\x00\x00\x18ftyp",
            b"\x89PNG\r\n\x1a\n",
            b"G is just ASCII 0x47",
        ];
        for bytes in rejected {
            assert_eq!(
                detect_container_bytes(bytes),
                None,
                "unexpectedly accepted {:?}",
                String::from_utf8_lossy(bytes)
            );
        }
    }

    #[test]
    fn prepare_rejects_hls_and_concat_playlists_disguised_as_mp4() {
        let directory = tempfile::Builder::new()
            .prefix("reel-prepare-video-reject-")
            .tempdir()
            .unwrap();
        let options = Options {
            size: [320, 240],
            bitrate: 400_000,
            alpha_layout: AlphaLayout::Native,
        };
        for (name, payload) in [
            (
                "hls.mp4",
                "#EXTM3U\n#EXT-X-TARGETDURATION:10\n#EXTINF:10.0,\nfile:///etc/passwd\n#EXT-X-ENDLIST\n",
            ),
            ("concat.mp4", "ffconcat version 1.0\nfile '/etc/passwd'\n"),
        ] {
            let path = directory.path().join(name);
            std::fs::write(&path, payload).unwrap();
            let detect_error = detect_container(&path).unwrap_err();
            assert_eq!(detect_error.kind(), io::ErrorKind::InvalidInput);
            let prepare_error = prepare(&path, io::sink(), options, 128 << 20).unwrap_err();
            assert_eq!(prepare_error.kind(), io::ErrorKind::InvalidInput);
        }
    }

    #[test]
    fn subprocess_commands_enforce_protocol_whitelist_demuxer_and_input_flag() {
        let tools = Tools {
            ffmpeg: PathBuf::from("ffmpeg"),
            ffprobe: PathBuf::from("ffprobe"),
            encoder: "libx264",
            identity: String::new(),
        };
        let source = Path::new("-leading-dash.mp4");
        let input = Input {
            path: source,
            demuxer: "mov",
        };
        let output = Path::new("out.mp4");

        let assert_restricted_input = |command: &Command| {
            let args: Vec<_> = command
                .get_args()
                .map(|arg| arg.to_string_lossy().into_owned())
                .collect();
            let input_index = args
                .iter()
                .position(|arg| arg == "-i")
                .expect("missing -i flag");
            assert_eq!(
                args.get(input_index + 1).map(String::as_str),
                Some("-leading-dash.mp4"),
                "source path must immediately follow -i"
            );
            let prefix = &args[..input_index];
            assert!(
                prefix
                    .windows(2)
                    .any(|pair| pair == ["-protocol_whitelist", "file"]),
                "missing -protocol_whitelist file before -i in {args:?}"
            );
            assert!(
                prefix.windows(2).any(|pair| pair == ["-f", "mov"]),
                "missing -f mov before -i in {args:?}"
            );
        };

        let convert = convert_command(
            &tools,
            input,
            output,
            [320, 240],
            Options {
                size: [320, 240],
                bitrate: 400_000,
                alpha_layout: AlphaLayout::Native,
            },
            "1/30",
            128 << 20,
        );
        assert_restricted_input(&convert);

        let probe_cmd = probe_command(&tools.ffprobe, input, "v:0", 128 << 20);
        assert_restricted_input(&probe_cmd);

        let timeline_cmd = timeline_command(&tools.ffprobe, input, 128 << 20);
        assert_restricted_input(&timeline_cmd);
    }

    #[test]
    #[cfg(feature = "ffmpeg-tests")]
    fn external_conversion_preserves_timing_and_packed_layout() {
        let tools = Tools::discover().unwrap();
        assert!(external_tools_identity().unwrap().contains(tools.encoder));
        let directory = tempfile::Builder::new()
            .prefix("reel-prepare-video-")
            .tempdir()
            .unwrap();
        let source = directory.path().join("source.mkv");
        run(
            command(&tools.ffmpeg)
                .args([
                    "-v",
                    "error",
                    "-nostdin",
                    "-y",
                    "-f",
                    "lavfi",
                    "-i",
                    "testsrc2=size=322x242:rate=30000/1001",
                    "-f",
                    "lavfi",
                    "-i",
                    "sine=frequency=440:sample_rate=44100",
                    "-t",
                    "0.5",
                    "-c:v",
                    "mpeg4",
                    "-q:v",
                    "2",
                    "-c:a",
                    "pcm_s16le",
                ])
                .arg(&source),
            "test video generation",
        )
        .unwrap();
        for (alpha_layout, size, expected) in [
            (AlphaLayout::Native, [160, 120], [158, 120]),
            (AlphaLayout::TopBottom, [160, 120], [158, 120]),
        ] {
            let output = directory.path().join(format!("{alpha_layout:?}.mp4"));
            let options = Options {
                size,
                bitrate: 400_000,
                alpha_layout,
            };
            assert!(prepare(&source, io::sink(), options, 1 << 20).is_err());
            assert!(
                prepare(&source, File::create(&output).unwrap(), options, 128 << 20).unwrap()
                    < 128 << 20
            );
            assert_eq!(
                probe(
                    tools,
                    Input {
                        path: &output,
                        demuxer: "mov",
                    },
                    true,
                    128 << 20,
                )
                .unwrap()
                .size,
                expected
            );
        }
    }

    #[test]
    #[cfg(feature = "ffmpeg-tests")]
    fn external_prepare_rejects_disguised_hls_playlist_referencing_outside_video() {
        let tools = Tools::discover().unwrap();
        let outside = tempfile::Builder::new()
            .prefix("reel-prepare-video-outside-")
            .tempdir()
            .unwrap();
        let outside_video = outside.path().join("secret.ts");
        run(
            command(&tools.ffmpeg)
                .args([
                    "-v",
                    "error",
                    "-nostdin",
                    "-y",
                    "-f",
                    "lavfi",
                    "-i",
                    "testsrc2=size=160x120:rate=30",
                    "-t",
                    "0.2",
                    "-c:v",
                    "mpeg2video",
                    "-f",
                    "mpegts",
                ])
                .arg(&outside_video),
            "test outside segment generation",
        )
        .unwrap();

        let project = tempfile::Builder::new()
            .prefix("reel-prepare-video-project-")
            .tempdir()
            .unwrap();
        let disguised = project.path().join("playlist.mp4");
        std::fs::write(
            &disguised,
            format!(
                "#EXTM3U\n#EXT-X-VERSION:3\n#EXT-X-TARGETDURATION:1\n#EXTINF:0.2,\n{}\n#EXT-X-ENDLIST\n",
                outside_video.display()
            ),
        )
        .unwrap();
        let error = prepare(
            &disguised,
            io::sink(),
            Options {
                size: [160, 120],
                bitrate: 400_000,
                alpha_layout: AlphaLayout::Native,
            },
            128 << 20,
        )
        .unwrap_err();
        assert_eq!(error.kind(), io::ErrorKind::InvalidInput);
    }
}
