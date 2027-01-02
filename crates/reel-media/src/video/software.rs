//! Software MP4 H.264 Baseline and AAC-LC decoder, owned by one worker.
use super::{
    AudioFrames, DecodeDemand, DecodedPacket, MediaRead, VideoDecoder, VideoDecoderFactory,
    VideoFrame, VideoInfo, Yuv420Layout, YuvColor, h264::sequence_color, pcm_pool::PcmPool,
};
use mp4::{Mp4Reader, Mp4Sample, Mp4Track};
use openh264::{decoder::Decoder, formats::YUVSource};
use reel_core::{
    budget::{BudgetPool, Domain, OwnedBytes},
    image::Yuv420Storage,
};
use std::{
    io::{BufReader, Seek, SeekFrom},
    sync::{
        Arc,
        atomic::{AtomicBool, Ordering},
    },
    task::Poll,
};
use symphonia::core::{
    audio::{Audio, AudioBuffer, GenericAudioBufferRef, conv::FromSample, sample::Sample},
    codecs::audio::{AudioCodecParameters, AudioDecoder, well_known::CODEC_ID_AAC},
    packet::PacketRef,
    units::{Duration, Timestamp},
};

/// Opens the existing MP4 software decoder on a preparation worker.
#[derive(Debug, Default)]
pub struct SoftwareVideoDecoderFactory;
impl VideoDecoderFactory for SoftwareVideoDecoderFactory {
    fn open(
        &self,
        source: Box<dyn MediaRead>,
        budget: BudgetPool,
        stopped: Arc<AtomicBool>,
    ) -> Result<Box<dyn VideoDecoder>, String> {
        Ok(Box::new(MovieDecoder::with_stop(source, budget, stopped)?))
    }
}

const READER_BYTES: usize = 8 * 1024;

/// Compressed data stays live while a decoder borrows the sample.
struct EncodedSample<'a> {
    sample: Mp4Sample,
    pool: &'a BudgetPool,
}
impl Drop for EncodedSample<'_> {
    fn drop(&mut self) {
        let bytes = std::mem::take(&mut self.sample.bytes);
        let len = bytes.len();
        drop(bytes);
        self.pool.release(Domain::Decode, len as u64);
    }
}

struct AudioTrack {
    cursor: TrackCursor,
    rate: u32,
    decoder: Box<dyn AudioDecoder>,
    pcm: PcmPool,
}
struct TrackCursor {
    id: u32,
    next: u32,
    next_ticks: u64,
    count: u32,
    scale: f64,
    start: f64,
    offset: f64,
    end: f64,
}
impl TrackCursor {
    fn new(track: &Mp4Track, movie_scale: u32) -> Result<Self, String> {
        let scale = f64::from(track.timescale());
        if scale == 0. || movie_scale == 0 {
            return Err("MP4 timescale is zero".into());
        }
        let mut start = 0.;
        let mut offset = 0.;
        let mut end = track.duration().as_secs_f64();
        if let Some(edits) = track.trak.edts.as_ref().and_then(|e| e.elst.as_ref()) {
            let mut content = false;
            for edit in &edits.entries {
                if edit.media_rate != 1 || edit.media_rate_fraction != 0 {
                    return Err("MP4 playback-rate edits are unsupported".into());
                }
                let empty = edit.media_time
                    == if edits.version == 0 {
                        u32::MAX as u64
                    } else {
                        u64::MAX
                    };
                let duration = edit.segment_duration as f64 / f64::from(movie_scale);
                if empty && !content {
                    start += duration;
                } else if !empty && !content {
                    offset = start - edit.media_time as f64 / scale;
                    end = start + duration;
                    content = true;
                } else {
                    return Err("MP4 requires a continuous track edit".into());
                }
            }
        }
        Ok(Self {
            id: track.track_id(),
            next: 1,
            next_ticks: 0,
            count: track.sample_count(),
            scale,
            start,
            offset,
            end,
        })
    }
    fn time(&mut self) -> f64 {
        let time = self.next_ticks as f64 / self.scale + self.offset;
        if self.next > self.count || time >= self.end {
            self.next = self.count + 1;
            return f64::INFINITY;
        }
        time
    }
    fn advance(&mut self, sample: &Mp4Sample) {
        self.next += 1;
        self.next_ticks = sample.start_time + u64::from(sample.duration);
    }
    fn seek_sample(&mut self, track: &Mp4Track, sample: u32) {
        self.next = sample;
        if sample <= self.count {
            self.next_ticks = sample_time(track, sample);
        }
    }
    fn sample_at(&self, track: &Mp4Track, seconds: f64) -> u32 {
        let ticks = ((seconds - self.offset).max(0.) * self.scale) as u64;
        let mut time = 0;
        let mut sample = 1;
        for entry in &track.trak.mdia.minf.stbl.stts.entries {
            let end = time + u64::from(entry.sample_count) * u64::from(entry.sample_delta);
            if ticks < end {
                return sample + ((ticks - time) / u64::from(entry.sample_delta)) as u32;
            }
            time = end;
            sample += entry.sample_count;
        }
        self.count + 1
    }
}
fn sample_time(track: &Mp4Track, index: u32) -> u64 {
    let mut remaining = index - 1;
    let mut time = 0;
    for entry in &track.trak.mdia.minf.stbl.stts.entries {
        let n = remaining.min(entry.sample_count);
        time += u64::from(n) * u64::from(entry.sample_delta);
        remaining -= n;
        if remaining == 0 {
            break;
        }
    }
    time
}

#[derive(Debug)]
struct PicturePlanes {
    bytes: OwnedBytes,
    offsets: [usize; 4],
}
impl Yuv420Storage for PicturePlanes {
    fn plane(&self, index: usize) -> &[u8] {
        &self.bytes.as_slice()[self.offsets[index]..self.offsets[index + 1]]
    }
}
impl PicturePlanes {
    fn copy(
        [width, height]: [usize; 2],
        planes: [(&[u8], usize); 3],
        budget: &BudgetPool,
    ) -> Result<Self, String> {
        let chroma = [width.div_ceil(2), height.div_ceil(2)];
        let sizes = [[width, height], chroma, chroma];
        let mut offsets = [0usize; 4];
        for (index, [w, h]) in sizes.into_iter().enumerate() {
            offsets[index + 1] = w
                .checked_mul(h)
                .and_then(|len| offsets[index].checked_add(len))
                .ok_or("video picture size overflow")?;
        }
        let len = offsets[3];
        let mut bytes = OwnedBytes::with_capacity(len, budget, Domain::Media)
            .map_err(|e| super::budget_failure(budget, "picture output", len as u64, e).message)?;
        for (index, ((source, stride), [w, h])) in planes.into_iter().zip(sizes).enumerate() {
            if w == 0 || h == 0 || stride < w {
                return Err("invalid video picture plane dimensions".into());
            }
            if stride == w {
                bytes.append(source.get(..w * h).ok_or("truncated video picture plane")?);
            } else {
                for row in source.chunks(stride).take(h) {
                    bytes.append(row.get(..w).ok_or("truncated video picture row")?);
                }
                if bytes.as_slice().len() != offsets[index + 1] {
                    return Err("truncated video picture plane".into());
                }
            }
        }
        Ok(Self { bytes, offsets })
    }
}

/// Reads one encoded sample at a time. MP4 sample tables remain resident;
/// encoded payload and decoded picture/sound residency do not grow with duration.
///
/// The caller's pool charges the reader, parameter-set/Annex-B buffers, encoded
/// samples and published picture/PCM storage. MP4 tables and third-party codec
/// internals require separate measurement.
pub struct MovieDecoder {
    format: Option<Mp4Reader<BufReader<Box<dyn MediaRead>>>>,
    cursor: TrackCursor,
    video: Decoder,
    config: AvcConfig,
    annex_b: OwnedBytes,
    audio: Option<AudioTrack>,
    info: VideoInfo,
    seek_position: f64,
    stopped: Arc<AtomicBool>,
    budget: BudgetPool,
}
impl Drop for MovieDecoder {
    fn drop(&mut self) {
        drop(self.format.take());
        self.budget.release(Domain::Decode, READER_BYTES as u64);
    }
}
impl MovieDecoder {
    /// Open the software decoder using the caller's actual CPU resource pool.
    pub fn new(source: Box<dyn MediaRead>, budget: BudgetPool) -> Result<Self, String> {
        Self::with_stop(source, budget, Arc::new(AtomicBool::new(false)))
    }
    fn with_stop(
        source: Box<dyn MediaRead>,
        budget: BudgetPool,
        stopped: Arc<AtomicBool>,
    ) -> Result<Self, String> {
        check_stopped(&stopped)?;
        budget
            .try_reserve(Domain::Decode, READER_BYTES as u64)
            .map_err(|e| e.message)?;
        Self::open(source, budget.clone(), stopped)
            .inspect_err(|_| budget.release(Domain::Decode, READER_BYTES as u64))
    }

    fn open(
        mut source: Box<dyn MediaRead>,
        budget: BudgetPool,
        stopped: Arc<AtomicBool>,
    ) -> Result<Self, String> {
        let size = source.seek(SeekFrom::End(0)).map_err(error)?;
        source.seek(SeekFrom::Start(0)).map_err(error)?;
        let reader = BufReader::with_capacity(READER_BYTES, source);
        let format = Mp4Reader::read_header(reader, size).map_err(error)?;
        let track = super::mp4_profile::baseline_track(&format)?;
        let avc = &track
            .trak
            .mdia
            .minf
            .stbl
            .stsd
            .avc1
            .as_ref()
            .ok_or("this decoder supports MP4 H.264 Baseline video")?
            .avcc;
        let mut headers =
            OwnedBytes::with_capacity(0, &budget, Domain::Decode).map_err(|e| e.message)?;
        for nal in avc
            .sequence_parameter_sets
            .iter()
            .chain(&avc.picture_parameter_sets)
        {
            headers
                .try_extend_from_slice(&[0, 0, 0, 1])
                .map_err(|e| e.message)?;
            headers
                .try_extend_from_slice(&nal.bytes)
                .map_err(|e| e.message)?;
        }
        let sps = avc
            .sequence_parameter_sets
            .first()
            .ok_or("AVC sequence parameter set missing")?;
        let color = sequence_color(&sps.bytes)?;
        let config = AvcConfig {
            color,
            nal_length: usize::from(avc.length_size_minus_one & 3) + 1,
            headers,
        };
        let cursor = TrackCursor::new(track, format.timescale())?;
        let (width, height) = (u32::from(track.width()), u32::from(track.height()));
        let audio = super::mp4_profile::aac_lc_track(&format)?
            .map(|(track, rate, config)| -> Result<_, String> {
                let params = AudioCodecParameters {
                    codec: CODEC_ID_AAC,
                    sample_rate: Some(rate),
                    extra_data: Some(Box::new(config)),
                    ..Default::default()
                };
                Ok(AudioTrack {
                    cursor: TrackCursor::new(track, format.timescale())?,
                    rate,
                    decoder: symphonia::default::get_codecs()
                        .make_audio_decoder(&params, &Default::default())
                        .map_err(error)?,
                    pcm: PcmPool::default(),
                })
            })
            .transpose()?;
        let info = VideoInfo {
            width,
            height,
            duration: Some(cursor.end.max(audio.as_ref().map_or(0., |a| a.cursor.end))),
            audio_sample_rate: audio.as_ref().map(|a| a.rate),
        };
        let mut video = Decoder::new().map_err(error)?;
        video.decode(config.headers.as_slice()).map_err(error)?;
        let annex_b =
            OwnedBytes::with_capacity(0, &budget, Domain::Decode).map_err(|e| e.message)?;
        Ok(Self {
            format: Some(format),
            cursor,
            video,
            config,
            annex_b,
            audio,
            info,
            seek_position: 0.,
            stopped,
            budget,
        })
    }
    pub fn info(&self) -> &VideoInfo {
        &self.info
    }
    pub fn audio_finished(&self) -> bool {
        self.audio
            .as_ref()
            .is_none_or(|a| a.cursor.next > a.cursor.count)
    }
    pub fn set_end(&mut self, seconds: f64) {
        self.cursor.end = self.cursor.end.min(seconds);
        if let Some(audio) = &mut self.audio {
            audio.cursor.end = audio.cursor.end.min(seconds);
        }
        self.info.duration = Some(self.info.duration.unwrap_or(seconds).min(seconds));
    }
    /// Decode an available requested track using its independent sample cursor.
    pub fn poll_packet(
        &mut self,
        demand: DecodeDemand,
    ) -> Result<Poll<Option<DecodedPacket>>, String> {
        loop {
            check_stopped(&self.stopped)?;
            let vt = self.cursor.time();
            let at = self
                .audio
                .as_mut()
                .map_or(f64::INFINITY, |audio| audio.cursor.time());
            if vt.is_infinite() && at.is_infinite() {
                return Ok(Poll::Ready(None));
            }
            let video_ready = demand.video && vt.is_finite();
            let audio_ready = demand.audio && at.is_finite();
            if !video_ready && !audio_ready {
                return Ok(Poll::Pending);
            }
            if video_ready && (!audio_ready || vt <= at) {
                let encoded =
                    read_sample(&self.budget, self.format.as_mut().unwrap(), &self.cursor)?;
                let sample = &encoded.sample;
                self.cursor.advance(sample);
                if sample.rendering_offset != 0 {
                    return Err("H.264 frame reordering requires another video decoder".into());
                }
                self.config
                    .convert_packet(&sample.bytes, &mut self.annex_b)?;
                let frame = self
                    .video
                    .decode(self.annex_b.as_slice())
                    .map_err(error)?
                    .ok_or("H.264 Baseline sample did not produce a picture")?;
                let duration = f64::from(sample.duration) / self.cursor.scale;
                if vt + duration <= self.seek_position
                    || vt + duration <= self.cursor.start
                    || vt >= self.cursor.end
                {
                    continue;
                }
                let (width, height) = frame.dimensions();
                let (ys, us, vs) = frame.strides();
                let picture = PicturePlanes::copy(
                    [width, height],
                    [(frame.y(), ys), (frame.u(), us), (frame.v(), vs)],
                    &self.budget,
                )?;
                return Ok(Poll::Ready(Some(DecodedPacket::Video(VideoFrame {
                    storage: Arc::new(picture),
                    pts: vt.max(self.cursor.start),
                    duration,
                    width: width as u32,
                    height: height as u32,
                    layout: Yuv420Layout::Planar,
                    row_strides: [
                        width as u32,
                        width.div_ceil(2) as u32,
                        width.div_ceil(2) as u32,
                    ],
                    color: self.config.color,
                }))));
            }
            let audio = self.audio.as_mut().unwrap();
            let encoded = read_sample(&self.budget, self.format.as_mut().unwrap(), &audio.cursor)?;
            let sample = &encoded.sample;
            audio.cursor.advance(sample);
            let packet = PacketRef::new(
                audio.cursor.id,
                Timestamp::new(sample.start_time as i64),
                Duration::new(u64::from(sample.duration)),
                &sample.bytes,
            );
            let decoded = audio.decoder.decode_ref(&packet).map_err(error)?;
            let frames = audio.pcm.prepare(&self.budget)?;
            stereo(&decoded, frames)?;
            let rate = f64::from(audio.rate);
            let first = ((audio.cursor.start.max(self.seek_position) - at) * rate)
                .round()
                .max(0.) as usize;
            let last = ((audio.cursor.end - at) * rate).round().max(0.) as usize;
            let end = frames.len().min(last);
            if first >= end {
                continue;
            }
            frames.truncate(end);
            frames.drain(..first);
            let packet = audio.pcm.publish(at + first as f64 / rate, audio.rate);
            return Ok(Poll::Ready(Some(DecodedPacket::Audio(packet))));
        }
    }
    /// Seek to the preceding IDR, decode reference frames and trim AAC preroll.
    pub fn seek(&mut self, seconds: f64) -> Result<(), String> {
        check_stopped(&self.stopped)?;
        if !seconds.is_finite() || seconds < 0. {
            return Err("seek position must be finite and nonnegative".into());
        }
        let track = &self.format.as_ref().unwrap().tracks()[&self.cursor.id];
        let target = self.cursor.sample_at(track, seconds);
        let sample = track
            .trak
            .mdia
            .minf
            .stbl
            .stss
            .as_ref()
            .map_or(target, |sync| {
                let n = sync.entries.partition_point(|&s| s <= target);
                if n == 0 { 1 } else { sync.entries[n - 1] }
            });
        self.cursor.seek_sample(track, sample);
        self.video = Decoder::new().map_err(error)?;
        self.video
            .decode(self.config.headers.as_slice())
            .map_err(error)?;
        if let Some(audio) = &mut self.audio {
            let track = &self.format.as_ref().unwrap().tracks()[&audio.cursor.id];
            let sample = audio
                .cursor
                .sample_at(track, seconds)
                .saturating_sub(1)
                .max(1);
            audio.cursor.seek_sample(track, sample);
            audio.decoder.reset();
        }
        self.seek_position = seconds;
        Ok(())
    }
}
fn error(error: impl std::fmt::Display) -> String {
    error.to_string()
}
fn read_sample<'a>(
    pool: &'a BudgetPool,
    format: &mut Mp4Reader<BufReader<Box<dyn MediaRead>>>,
    cursor: &TrackCursor,
) -> Result<EncodedSample<'a>, String> {
    let sample = cursor.next;
    let track = &format.tracks()[&cursor.id];
    let sizes = &track.trak.mdia.minf.stbl.stsz;
    let bytes = if sizes.sample_size != 0 {
        sizes.sample_size
    } else {
        *sizes
            .sample_sizes
            .get(sample as usize - 1)
            .ok_or("missing MP4 sample size")?
    };
    pool.try_reserve(Domain::Decode, bytes as u64)
        .map_err(|e| e.message)?;
    let sample = format
        .read_sample(cursor.id, sample)
        .map_err(error)
        .and_then(|s| s.ok_or_else(|| "missing MP4 sample".to_owned()))
        .inspect_err(|_| pool.release(Domain::Decode, bytes as u64))?;
    Ok(EncodedSample { sample, pool })
}
struct AvcConfig {
    nal_length: usize,
    headers: OwnedBytes,
    color: YuvColor,
}
impl AvcConfig {
    fn convert_packet(&mut self, mut data: &[u8], output: &mut OwnedBytes) -> Result<(), String> {
        output.clear();
        while !data.is_empty() {
            let length = data
                .get(..self.nal_length)
                .ok_or("truncated AVC sample length")?;
            let size = length.iter().fold(0usize, |n, &b| (n << 8) | b as usize);
            data = &data[self.nal_length..];
            let nal = data.get(..size).ok_or("truncated AVC sample")?;
            if nal.first().is_some_and(|b| b & 31 == 7) && nal.get(1) != Some(&66) {
                return Err("H.264 sequence requires an unsupported profile".into());
            }
            if nal.first().is_some_and(|b| b & 31 == 7) {
                self.color = sequence_color(nal)?;
            }
            output
                .try_extend_from_slice(&[0, 0, 0, 1])
                .map_err(|e| e.message)?;
            output.try_extend_from_slice(nal).map_err(|e| e.message)?;
            data = &data[size..];
        }
        Ok(())
    }
}

fn stereo(buffer: &GenericAudioBufferRef<'_>, frames: &mut Vec<[f32; 2]>) -> Result<(), String> {
    fn convert<S: Sample>(buffer: &AudioBuffer<S>, frames: &mut Vec<[f32; 2]>) -> Result<(), String>
    where
        f32: FromSample<S>,
    {
        if !(1..=2).contains(&buffer.num_planes()) {
            return Err("video audio must be mono or stereo".into());
        }
        let first = buffer.plane(0).unwrap();
        if first.len() > frames.capacity() {
            return Err("AAC frame exceeds the reserved PCM block".into());
        }
        match buffer.num_planes() {
            1 => frames.extend(first.iter().map(|&a| [f32::from_sample(a); 2])),
            2 => frames.extend(
                first
                    .iter()
                    .zip(buffer.plane(1).unwrap())
                    .map(|(&a, &b)| [f32::from_sample(a), f32::from_sample(b)]),
            ),
            _ => unreachable!(),
        }
        Ok(())
    }
    match buffer {
        GenericAudioBufferRef::U8(b) => convert(b, frames),
        GenericAudioBufferRef::U16(b) => convert(b, frames),
        GenericAudioBufferRef::U24(b) => convert(b, frames),
        GenericAudioBufferRef::U32(b) => convert(b, frames),
        GenericAudioBufferRef::S8(b) => convert(b, frames),
        GenericAudioBufferRef::S16(b) => convert(b, frames),
        GenericAudioBufferRef::S24(b) => convert(b, frames),
        GenericAudioBufferRef::S32(b) => convert(b, frames),
        GenericAudioBufferRef::F32(b) => convert(b, frames),
        GenericAudioBufferRef::F64(b) => convert(b, frames),
    }
}

impl VideoDecoder for MovieDecoder {
    fn info(&self) -> &VideoInfo {
        MovieDecoder::info(self)
    }
    fn audio_finished(&self) -> bool {
        MovieDecoder::audio_finished(self)
    }
    fn set_end(&mut self, seconds: f64) {
        MovieDecoder::set_end(self, seconds);
    }
    fn poll_packet(&mut self, demand: DecodeDemand) -> Result<Poll<Option<DecodedPacket>>, String> {
        MovieDecoder::poll_packet(self, demand)
    }
    fn recycle_audio(&mut self, packet: AudioFrames) {
        if let Some(audio) = &mut self.audio {
            audio.pcm.recycle(packet);
        }
    }
    fn seek(&mut self, seconds: f64) -> Result<(), String> {
        MovieDecoder::seek(self, seconds)
    }
}

fn check_stopped(stopped: &AtomicBool) -> Result<(), String> {
    if stopped.load(Ordering::Acquire) {
        Err("video decoding cancelled".into())
    } else {
        Ok(())
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn picture_planes_copy_only_visible_rows_with_odd_dimensions() {
        let budget = BudgetPool::new(17);
        let picture = PicturePlanes::copy(
            [3, 3],
            [
                (&[1, 2, 3, 0, 0, 4, 5, 6, 0, 0, 7, 8, 9], 5),
                (&[10, 11, 0, 12, 13], 3),
                (&[14, 15, 0, 0, 16, 17], 4),
            ],
            &budget,
        )
        .unwrap();
        assert_eq!(picture.plane(0), [1, 2, 3, 4, 5, 6, 7, 8, 9]);
        assert_eq!(picture.plane(1), [10, 11, 12, 13]);
        assert_eq!(picture.plane(2), [14, 15, 16, 17]);
        assert_eq!(budget.usage().bytes, 17);
        drop(picture);
        assert_eq!(budget.usage().bytes, 0);
    }
}
