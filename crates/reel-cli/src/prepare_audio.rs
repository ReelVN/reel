//! Offline audio selection. The player opens the logical name as Ogg Opus.
use reel_core::budget::BudgetPool;
use std::{
    fs::File,
    io::{self, Read},
    path::Path,
    sync::atomic::AtomicBool,
};

pub(crate) fn matches(name: &str) -> bool {
    Path::new(name).extension().is_some_and(|ext| {
        [
            "wav", "wave", "flac", "ogg", "oga", "vorbis", "opus", "mp3", "m4a", "aac",
        ]
        .iter()
        .any(|v| ext.eq_ignore_ascii_case(v))
    })
}

pub(crate) fn voice(name: &str) -> bool {
    name.rsplit_once('/').is_some_and(|(folder, _)| {
        folder
            .split('/')
            .any(|p| p.eq_ignore_ascii_case("voice") || p.eq_ignore_ascii_case("voices"))
    })
}

// The decoder streams packets, but Symphonia reads a full ID3v2 frame
// and copies its embedded picture. The size uses seven bits per byte.
pub(crate) fn workspace(source: &Path) -> io::Result<u64> {
    let mut header = [0; 10];
    File::open(source)?.read_exact(&mut header)?;
    let tag = if &header[..3] == b"ID3" {
        header[6..]
            .iter()
            .fold(0u64, |n, byte| (n << 7) | u64::from(byte & 0x7f))
    } else {
        0
    };
    Ok((8 << 20) + 2 * tag)
}

pub(crate) fn prepare(
    source: &Path,
    output: impl io::Write,
    bitrate: Option<u32>,
    voice: bool,
    memory_bytes: u64,
    cancelled: Option<&AtomicBool>,
) -> io::Result<u64> {
    let pool = BudgetPool::new(memory_bytes);
    reel_media::encode::opus(
        File::open(source)?,
        output,
        bitrate,
        voice,
        pool.clone(),
        cancelled.unwrap_or(&AtomicBool::new(false)),
    )
    .map_err(io::Error::other)?;
    Ok(pool.usage().peak_bytes)
}

#[cfg(all(test, feature = "ffmpeg-tests"))]
#[test]
fn authoring_formats_share_one_opus_timeline() {
    use crate::prepare_media::{Tools, command, run};
    use reel_media::decode::{AudioDecoderFactory, SoftwareAudioDecoderFactory};
    let temp = tempfile::tempdir().unwrap();
    let tools = Tools::discover().unwrap();
    for (extension, codec) in [
        ("wav", "pcm_s16le"),
        ("flac", "flac"),
        ("ogg", "libvorbis"),
        ("mp3", "libmp3lame"),
        ("m4a", "aac"),
        ("aac", "aac"),
    ] {
        let source = temp.path().join(format!("sample.{extension}"));
        run(
            command(&tools.ffmpeg)
                .args([
                    "-v",
                    "error",
                    "-nostdin",
                    "-f",
                    "lavfi",
                    "-i",
                    "sine=frequency=731:sample_rate=44100:duration=0.5",
                    "-ac",
                    "2",
                    "-c:a",
                    codec,
                    "-metadata",
                    "LOOPSTART=4410",
                    "-metadata",
                    "LOOPLENGTH=8820",
                ])
                .arg(&source),
            "audio fixture",
        )
        .unwrap();
        let path = temp.path().join("voice.opus");
        let peak = prepare(
            &source,
            File::create(&path).unwrap(),
            None,
            true,
            4 << 20,
            None,
        )
        .unwrap_or_else(|e| panic!("{extension}: {e}"));
        let bytes = std::fs::read(&path).unwrap();
        let tag = |key: &str| bytes.windows(key.len()).any(|s| s == key.as_bytes());
        assert!(bytes.starts_with(b"OggS") && tag("BITRATE=64000"));
        if matches!(extension, "flac" | "ogg" | "mp3") {
            assert!(tag("LOOPSTART=4800") && tag("LOOPEND=14400"), "{extension}");
        }
        let mut decoder = SoftwareAudioDecoderFactory
            .open(
                Box::new(File::open(&path).unwrap()),
                bytes.len() as u64,
                BudgetPool::new(1 << 20),
                std::sync::Arc::default(),
            )
            .unwrap();
        let info = decoder.info();
        let mut frames = 0;
        while decoder.decode(&AtomicBool::new(false)).unwrap() {
            frames += decoder.pcm().len();
        }
        println!("{extension} samples={frames} peak={peak}");
        assert_eq!(info.sample_rate, 48000);
        assert_eq!(info.frames, Some(frames as u64));
        if extension == "aac" {
            // ADTS carries no edit list to identify priming or end padding.
            let counts = run(
                command(&tools.ffprobe)
                    .args([
                        "-v",
                        "error",
                        "-show_entries",
                        "frame=nb_samples",
                        "-of",
                        "csv=p=0",
                    ])
                    .arg(&source),
                "ADTS sample count",
            )
            .unwrap();
            let samples: usize = String::from_utf8(counts)
                .unwrap()
                .lines()
                .map(|line| line.trim_end_matches(',').parse::<usize>().unwrap())
                .sum();
            assert_eq!(frames, (samples * 48000 + 22050) / 44100);
        } else {
            assert_eq!(frames, 24000, "{extension}");
        }
        let copied = temp.path().join("copy.ogg");
        for requested in [None, Some(64_000)] {
            prepare(
                &path,
                File::create(&copied).unwrap(),
                requested,
                false,
                4 << 20,
                None,
            )
            .unwrap();
            assert!(
                std::fs::read(&copied).unwrap() == bytes,
                "unexpected re-encode for {requested:?}"
            );
        }
        prepare(
            &path,
            File::create(&copied).unwrap(),
            Some(96_000),
            false,
            4 << 20,
            None,
        )
        .unwrap();
        assert!(
            std::fs::read(&copied)
                .unwrap()
                .windows(13)
                .any(|w| w == b"BITRATE=96000")
        );
    }
}
