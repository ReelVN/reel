use super::*;
use reel_core::audio::{AudioRate, ContentRate};

fn rate_rig(streaming: bool) -> (MediaPlayer, Output) {
    rig_at(
        std::path::PathBuf::from(env!("CARGO_MANIFEST_DIR")).join("../../tests/fixtures"),
        MediaOptions {
            static_pcm_threshold_bytes: if streaming { 0 } else { 8 << 20 },
            stream_window_frames: 16_384,
            ..Default::default()
        },
    )
}
fn close(player: &mut MediaPlayer) {
    player.close();
    until(|| player.poll_cleanup().unwrap());
    assert_eq!(player.pcm_usage().bytes, 0);
}

#[test]
fn audio_rate_ramp_stops_during_pause_and_resumes() {
    for streaming in [false, true] {
        let (mut player, output) = rate_rig(streaming);
        let mut request = request(true);
        request.rate = AudioRate::constant(0.5);
        let id = player.play_audio(request, false).unwrap();
        player
            .command(
                id,
                MediaCommand::Rate {
                    value: ContentRate::try_from(2.).unwrap(),
                    duration: Duration::from_secs(1),
                },
            )
            .unwrap();
        player.commit_audio(id);
        let rate = |player: &MediaPlayer| {
            let voice = player.entries[&id].voice()?;
            Some(player.audio.service()?.snapshot(voice)?.rate)
        };
        until(|| {
            player.maintain(Duration::ZERO);
            output.render();
            rate(&player).is_some_and(|r| r.value > 0.8)
        });
        player.command(id, MediaCommand::Pause).unwrap();
        for _ in 0..4 {
            output.render();
        }
        let saved = rate(&player).unwrap();
        assert!(saved.remaining > Duration::from_millis(700));
        for _ in 0..32 {
            assert_eq!(output.render(), 0.);
        }
        assert_eq!(rate(&player), Some(saved));
        player.command(id, MediaCommand::Resume).unwrap();
        until(|| {
            player.maintain(Duration::ZERO);
            output.render();
            rate(&player) == Some(AudioRate::constant(2.))
        });
        player.retire(id, MediaRetirement::Cancelled);
        assert!(player.take_result(id).is_none());
        close(&mut player);
    }
}
