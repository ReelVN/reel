//! Bounded, offline audio conversion for authoring and resource preparation.
use std::{
    io::{Read, Seek, SeekFrom, Write},
    sync::{
        Arc,
        atomic::{AtomicBool, Ordering},
    },
};

use ogg::writing::{PacketWriteEndInfo, PacketWriter};
use reel_core::budget::{BudgetPool, Domain};
use rubato::{
    Async, FixedAsync, Indexing, Resampler, SincInterpolationParameters, SincInterpolationType,
    WindowFunction, audioadapter_buffers::direct::InterleavedSlice,
};

use crate::decode::{AudioDecoder, AudioInfo};
use symphonia::core::{
    codecs::{CodecParameters, audio::well_known::CODEC_ID_OPUS},
    formats::{TrackType, probe::Hint},
    io::{MediaSource, MediaSourceStream},
};

const RATE: u32 = 48_000;
const FRAMES: usize = 960;
const PACKET_BYTES: usize = 4000;
const SERIAL: u32 = 0x5265_656c;

/// Produce Ogg Opus from a seekable authoring source. An existing compatible
/// Opus track is copied unchanged unless the requested bitrate differs.
/// Unspecified rates use 64 kbps for voice, 96 kbps for music and effects.
/// The caller publishes the staging file only on success.
pub fn opus(
    mut reader: impl MediaSource + 'static,
    mut output: impl Write,
    bitrate: Option<u32>,
    voice: bool,
    budget: BudgetPool,
    cancelled: &AtomicBool,
) -> Result<AudioInfo, String> {
    checkpoint(cancelled)?;
    let length = reader
        .byte_len()
        .ok_or("audio import requires a known length")?;
    if bitrate.is_some_and(|rate| !(6000..=512_000).contains(&rate)) {
        return Err("Opus bitrate must be 6000..=512000 bits per second".into());
    }
    let mut header = [0; 12];
    reader.read_exact(&mut header).map_err(error)?;
    let mut loops = if &header[..4] == b"RIFF" && &header[8..] == b"WAVE" {
        wav_loop(&mut reader, length).map_err(error)?
    } else {
        [None, None]
    };
    reader.rewind().map_err(error)?;
    let mut format = symphonia::default::get_probe()
        .probe(
            &Hint::default(),
            MediaSourceStream::new(Box::new(reader), Default::default()),
            Default::default(),
            Default::default(),
        )
        .map_err(error)?;
    let mut known_rate = None;
    let mut count = None;
    let mut metadata = format.metadata();
    while let Some(revision) = metadata.current() {
        let tags = revision
            .media
            .tags
            .iter()
            .chain(revision.per_track.iter().flat_map(|t| &t.metadata.tags));
        for tag in tags {
            let key = if tag.raw.key == "TXXX" {
                tag.raw
                    .sub_fields
                    .as_deref()
                    .unwrap_or_default()
                    .iter()
                    .find(|f| f.field == "DESCRIPTION")
                    .map(|f| f.value.to_string().to_ascii_uppercase())
                    .unwrap_or_default()
            } else {
                tag.raw.key.to_ascii_uppercase()
            };
            let value = || tag.raw.value.to_string().trim().parse::<u64>().ok();
            match key.as_str() {
                "LOOPSTART" | "LOOP_START" => loops[0] = value(),
                "LOOPEND" | "LOOP_END" => loops[1] = value(),
                "LOOPLENGTH" | "LOOP_LENGTH" => count = value(),
                "BITRATE" => known_rate = value().and_then(|v| u32::try_from(v).ok()),
                _ => {}
            }
        }
        if metadata.pop().is_none() {
            break;
        }
    }
    if loops[1].is_none()
        && let Some(n) = count
    {
        loops[1] = Some(
            loops[0]
                .unwrap_or(0)
                .checked_add(n)
                .ok_or("audio loop overflow")?,
        );
    }
    let track = format
        .default_track(TrackType::Audio)
        .ok_or("missing audio track")?;
    let Some(CodecParameters::Audio(params)) = &track.codec_params else {
        return Err("missing audio parameters".into());
    };
    if &header[..4] == b"OggS"
        && params.codec == CODEC_ID_OPUS
        && (bitrate.is_none() || known_rate == bitrate)
    {
        // Validate the exact same channel mapping and gain as native playback.
        crate::decode::software::opus::OpusDecoder::new(params, track.start_ts.get())
            .map_err(error)?;
        let delay = track.start_ts.get().max(0) as u64 + u64::from(track.delay.unwrap_or(0));
        let info = AudioInfo {
            sample_rate: RATE,
            channels: params.channels.as_ref().unwrap().count() as u8,
            frames: track.num_frames.map(|n| n.saturating_sub(delay)),
        };
        let mut input = format.into_inner();
        input.rewind().map_err(error)?;
        let mut left = length;
        while left > 0 {
            checkpoint(cancelled)?;
            let n = std::io::copy(&mut input.by_ref().take(left.min(128 << 10)), &mut output)
                .map_err(error)?;
            if n == 0 {
                return Err("short Opus source".into());
            }
            left -= n;
        }
        output.flush().map_err(error)?;
        return Ok(info);
    }
    let bitrate = bitrate.unwrap_or(if voice { 64_000 } else { 96_000 });
    let id = track.id;
    let rate = params.sample_rate.ok_or("missing sample rate")?;
    let mut reader = format.into_inner();
    reader.rewind().map_err(error)?;
    // Symphonia exposes raw AAC frames. ISO edit lists select the audible
    // interval and remove encoder priming before resampling.
    let (skip, frames) = if &header[4..8] == b"ftyp" {
        let mp4 = crate::mp4_bounds::read_bounded_mp4_header(&mut reader, length)?;
        let track = mp4.tracks().get(&id).ok_or("missing M4A track")?;
        let to_frames = |time: u64, scale: u32| {
            (time as f64 * f64::from(rate) / f64::from(scale)).round() as u64
        };
        let span = match track
            .trak
            .edts
            .as_ref()
            .and_then(|e| e.elst.as_ref())
            .map(|e| e.entries.as_slice())
        {
            Some([edit]) if edit.media_rate == 1 && edit.media_rate_fraction == 0 => (
                to_frames(edit.media_time, track.timescale()),
                to_frames(edit.segment_duration, mp4.timescale()),
            ),
            None | Some([]) => (
                0,
                to_frames(track.trak.mdia.mdhd.duration, track.timescale()),
            ),
            _ => return Err("M4A import requires one continuous track edit".into()),
        };
        reader.rewind().map_err(error)?;
        span
    } else {
        (0, u64::MAX)
    };
    let decoder = crate::decode::software::open(
        Box::new(reader),
        length,
        budget.clone(),
        Arc::new(AtomicBool::new(false)),
        true,
    )?;

    let channels = usize::from(decoder.info().channels);
    if !(8000..=384_000).contains(&rate) {
        return Err("Opus conversion requires an 8000..=384000 Hz source".into());
    }
    let mut source = Source {
        decoder,
        skip,
        limit: frames,
        offset: 0,
        eof: false,
        frames: 0,
        channels,
    };
    let mut resampler = if rate == RATE {
        None
    } else {
        let params = SincInterpolationParameters::new(256, WindowFunction::BlackmanHarris2)
            .oversampling_factor(256)
            .interpolation(SincInterpolationType::Cubic);
        Some(
            Async::<f32>::new_sinc(
                f64::from(RATE) / f64::from(rate),
                1.0,
                &params,
                FRAMES,
                channels,
                FixedAsync::Output,
            )
            .map_err(error)?,
        )
    };
    let input_capacity = resampler
        .as_ref()
        .map_or(FRAMES, Resampler::input_frames_max);
    let bytes = (input_capacity + FRAMES) * channels * size_of::<f32>() + 2 * PACKET_BYTES;
    budget
        .try_reserve(Domain::Decode, bytes as u64)
        .map_err(|e| e.message)?;
    let result = (|| {
        let mut input = vec![0.; input_capacity * channels];
        let mut pcm = vec![0.; FRAMES * channels];
        let mut encoder = opus::Encoder::new(
            RATE,
            if channels == 1 {
                opus::Channels::Mono
            } else {
                opus::Channels::Stereo
            },
            opus::Application::Audio,
        )
        .map_err(error)?;
        encoder
            .set_bitrate(opus::Bitrate::Bits(bitrate as i32))
            .map_err(error)?;
        let preskip = u16::try_from(
            encoder.get_lookahead().map_err(error)? as usize
                + resampler.as_ref().map_or(0, Resampler::output_delay),
        )
        .map_err(|_| "Opus pre-skip exceeds header capacity")?;
        let mut writer = PacketWriter::new(output);
        let mut head = Vec::from(&b"OpusHead\x01"[..]);
        head.push(channels as u8);
        head.extend_from_slice(&preskip.to_le_bytes());
        head.extend_from_slice(&rate.to_le_bytes());
        head.extend_from_slice(&[0, 0, 0]);
        writer
            .write_packet(head, SERIAL, PacketWriteEndInfo::EndPage, 0)
            .map_err(error)?;
        let mut comments = vec![format!("BITRATE={bitrate}")];
        for (key, point) in ["LOOPSTART", "LOOPEND"].into_iter().zip(loops) {
            if let Some(point) = point {
                comments.push(format!("{key}={}", rescaled_frames(point, rate)?));
            }
        }
        let mut tags = b"OpusTags\0\0\0\0".to_vec();
        tags.extend((comments.len() as u32).to_le_bytes());
        for comment in comments {
            tags.extend((comment.len() as u32).to_le_bytes());
            tags.extend(comment.as_bytes());
        }
        writer
            .write_packet(tags, SERIAL, PacketWriteEndInfo::EndPage, 0)
            .map_err(error)?;
        let mut encoded = 0_u64;
        let mut pending = Vec::new();
        let mut packet = [0_u8; PACKET_BYTES];
        loop {
            checkpoint(cancelled)?;
            let needed = resampler
                .as_ref()
                .map_or(FRAMES, Resampler::input_frames_next);
            let actual = source.fill(&mut input[..needed * channels], cancelled)?;
            let audible = rescaled_frames(source.frames, rate)?;
            let final_granule = audible
                .checked_add(u64::from(preskip))
                .ok_or("Opus duration overflow")?;
            if source.eof && source.frames == 0 {
                return Err("audio contains no PCM frames".into());
            }
            if source.eof && encoded >= final_granule {
                writer
                    .write_packet(
                        pending,
                        SERIAL,
                        PacketWriteEndInfo::EndStream,
                        final_granule,
                    )
                    .map_err(error)?;
                writer.inner_mut().flush().map_err(error)?;
                return Ok(AudioInfo {
                    sample_rate: RATE,
                    channels: channels as u8,
                    frames: Some(audible),
                });
            }
            if let Some(resampler) = &mut resampler {
                let input_adapter =
                    InterleavedSlice::new(&input, channels, input_capacity).map_err(error)?;
                let mut output_adapter =
                    InterleavedSlice::new_mut(&mut pcm, channels, FRAMES).map_err(error)?;
                resampler
                    .process_into_buffer(
                        &input_adapter,
                        &mut output_adapter,
                        Some(&Indexing::new().partial_len(actual)),
                    )
                    .map_err(error)?;
            } else {
                pcm.copy_from_slice(&input);
            }
            if !pending.is_empty() {
                writer
                    .write_packet(
                        std::mem::take(&mut pending),
                        SERIAL,
                        PacketWriteEndInfo::EndPage,
                        encoded,
                    )
                    .map_err(error)?;
            }
            let count = encoder.encode_float(&pcm, &mut packet).map_err(error)?;
            pending = Vec::from(&packet[..count]);
            encoded = encoded
                .checked_add(FRAMES as u64)
                .ok_or("Opus duration overflow")?;
            if source.eof && encoded >= final_granule {
                writer
                    .write_packet(
                        pending,
                        SERIAL,
                        PacketWriteEndInfo::EndStream,
                        final_granule,
                    )
                    .map_err(error)?;
                writer.inner_mut().flush().map_err(error)?;
                return Ok(AudioInfo {
                    sample_rate: RATE,
                    channels: channels as u8,
                    frames: Some(audible),
                });
            }
        }
    })();
    budget.release(Domain::Decode, bytes as u64);
    result
}

// A WAV sampler loop stores an inclusive last sample. Vorbis comments use
// an exclusive endpoint and both are expressed in source frames here.
fn wav_loop(input: &mut impl MediaSource, length: u64) -> std::io::Result<[Option<u64>; 2]> {
    let mut header = [0; 8];
    let mut offset = 12;
    while offset + 8 <= length {
        input.seek(SeekFrom::Start(offset))?;
        input.read_exact(&mut header[..8])?;
        let size = u64::from(u32::from_le_bytes(header[4..8].try_into().unwrap()));
        if &header[..4] == b"smpl" && size >= 60 {
            let mut sampler = [0; 60];
            input.read_exact(&mut sampler)?;
            let sample =
                |at| u64::from(u32::from_le_bytes(sampler[at..at + 4].try_into().unwrap()));
            if sample(28) > 0 && sample(40) == 0 {
                return Ok([Some(sample(44)), Some(sample(48) + 1)]);
            }
        }
        offset += 8 + size.next_multiple_of(2);
    }
    Ok([None, None])
}

fn error(error: impl std::fmt::Display) -> String {
    error.to_string()
}
fn checkpoint(cancelled: &AtomicBool) -> Result<(), String> {
    if cancelled.load(Ordering::Acquire) {
        Err("audio conversion cancelled".into())
    } else {
        Ok(())
    }
}
fn rescaled_frames(frames: u64, rate: u32) -> Result<u64, String> {
    u64::try_from((u128::from(frames) * u128::from(RATE) + u128::from(rate) / 2) / u128::from(rate))
        .map_err(|_| "Opus duration overflow".into())
}
struct Source {
    decoder: Box<dyn AudioDecoder>,
    skip: u64,
    limit: u64,
    offset: usize,
    eof: bool,
    frames: u64,
    channels: usize,
}
impl Source {
    fn fill(&mut self, output: &mut [f32], cancelled: &AtomicBool) -> Result<usize, String> {
        output.fill(0.);
        let mut written = 0;
        while written < output.len() / self.channels && !self.eof {
            if self.offset == self.decoder.pcm().len() {
                if !self.decoder.decode(cancelled)? {
                    self.eof = true;
                    break;
                }
                self.offset = 0;
            }
            let packet = self.decoder.pcm();
            let skip = self.skip.min((packet.len() - self.offset) as u64);
            self.skip -= skip;
            self.offset += skip as usize;
            let count = (packet.len() - self.offset)
                .min(output.len() / self.channels - written)
                .min((self.limit - self.frames).try_into().unwrap_or(usize::MAX));
            for (target, frame) in output
                [written * self.channels..(written + count) * self.channels]
                .chunks_exact_mut(self.channels)
                .zip(&packet[self.offset..self.offset + count])
            {
                target.copy_from_slice(&[frame.left, frame.right][..self.channels]);
            }
            self.offset += count;
            written += count;
            self.frames = self
                .frames
                .checked_add(count as u64)
                .ok_or("audio duration overflow")?;
            self.eof = self.frames == self.limit;
        }
        Ok(written)
    }
}
