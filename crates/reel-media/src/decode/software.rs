//! The software adapter owns one codec packet; the shared window borrows it.
use super::*;
use reel_audio::sound::streaming::{Decoder, symphonia::SymphoniaDecoder};
use reel_core::budget::Domain;
use std::sync::atomic::Ordering;

pub(crate) mod opus;

const READER_BYTES: u64 = 64 << 10;
struct Software {
    // The reader and codec are destroyed before their output workspace.
    decoder: SymphoniaDecoder,
    output: PcmOutput,
    stopped: Arc<AtomicBool>,
    codec_workspace: u64,
}
struct PcmOutput {
    packet: Vec<Frame>,
    pool: BudgetPool,
    workspace: u64,
}
impl Drop for PcmOutput {
    fn drop(&mut self) {
        drop(std::mem::take(&mut self.packet));
        self.pool.release(Domain::Decode, self.workspace);
    }
}
pub(crate) fn open(
    source: Box<dyn MediaRead>,
    length: u64,
    pool: BudgetPool,
    stopped: Arc<AtomicBool>,
    import: bool,
) -> Result<Box<dyn AudioDecoder>, String> {
    if stopped.load(Ordering::Acquire) {
        return Err("audio preparation cancelled".into());
    }
    pool.try_reserve(Domain::Decode, READER_BYTES)
        .map_err(|e| e.message)?;
    let mut codec_workspace = 0;
    let decoder = SymphoniaDecoder::from_reader_with_decoder(source, length, |params, start_ts| {
        if params.codec == symphonia::core::codecs::audio::well_known::CODEC_ID_OPUS {
            let bytes = opus::buffer_bytes(params)?;
            // Interleaved libopus output and the planar Symphonia buffer coexist.
            pool.try_reserve(Domain::Decode, 2 * bytes)
                .map_err(|e| std::io::Error::other(e.message))?;
            codec_workspace = bytes;
            Ok(Box::new(opus::OpusDecoder::new(params, start_ts.get())?))
        } else if cfg!(feature = "encode") && import {
            if params
                .channels
                .as_ref()
                .is_none_or(|channels| !(1..=2).contains(&channels.count()))
            {
                return Err(reel_audio::sound::FromFileError::UnsupportedChannelConfiguration);
            }
            Ok(symphonia::default::get_codecs().make_audio_decoder(params, &Default::default())?)
        } else {
            Err(std::io::Error::other("standalone audio requires Ogg Opus").into())
        }
    })
    .inspect_err(|_| pool.release(Domain::Decode, READER_BYTES + 2 * codec_workspace))
    .map_err(|e| e.to_string())?;
    Ok(Box::new(Software {
        decoder,
        output: PcmOutput {
            packet: Vec::new(),
            pool,
            workspace: READER_BYTES + 2 * codec_workspace,
        },
        stopped,
        codec_workspace,
    }))
}
impl AudioDecoder for Software {
    fn info(&self) -> AudioInfo {
        AudioInfo {
            sample_rate: self.decoder.sample_rate(),
            channels: self.decoder.channel_count() as u8,
            frames: (self.decoder.num_frames() != usize::MAX)
                .then_some(self.decoder.num_frames() as u64),
        }
    }
    fn seek(&mut self, frame: u64) -> Result<u64, String> {
        let frame = usize::try_from(frame).map_err(|_| "audio frame exceeds address space")?;
        self.output.packet.clear();
        self.decoder
            .seek(frame)
            .map(|n| n as u64)
            .map_err(|e| e.to_string())
    }
    fn decode(&mut self, cancelled: &AtomicBool) -> Result<bool, String> {
        let output = &mut self.output;
        let decoded = self
            .decoder
            .decode_reserved_into(&mut output.packet, |bytes| {
                if cancelled.load(Ordering::Acquire) || self.stopped.load(Ordering::Acquire) {
                    return Err(std::io::Error::other("audio preparation cancelled"));
                }
                let bytes = (READER_BYTES + self.codec_workspace)
                    .checked_add(bytes as u64)
                    .ok_or_else(|| std::io::Error::other("audio workspace overflow"))?;
                if bytes > output.workspace {
                    output
                        .pool
                        .try_reserve(Domain::Decode, bytes - output.workspace)
                        .map_err(|e| std::io::Error::other(e.message))?;
                    output.workspace = bytes;
                }
                Ok(())
            })
            .map_err(|e| e.to_string())?;
        // The compressed packet and any previous PCM allocation are gone.
        let retained = READER_BYTES
            + self.codec_workspace
            + self.decoder.output_bytes() as u64
            + (output.packet.capacity() * size_of::<Frame>()) as u64;
        output
            .pool
            .release(Domain::Decode, output.workspace - retained);
        output.workspace = retained;
        Ok(decoded)
    }
    fn pcm(&self) -> &[Frame] {
        &self.output.packet
    }
}
