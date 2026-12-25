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
    assert_eq!(player.descriptors.usage().bytes, 0);
}

#[test]
fn audio_rate_scales_real_output_duration_for_static_and_streamed_sources() {
    for streaming in [false, true] {
        for rate in [0.25, 0.5, 1., 2., 4.] {
            let (mut player, output) = rate_rig(streaming);
            let mut request = request(false);
            request.rate = AudioRate::constant(rate);
            request.end_position = Some(Duration::from_millis(160));
            let id = player.play_audio(request, false).unwrap();
            player.commit_audio(id);
            until(|| {
                player.maintain(Duration::ZERO);
                player.started(id).unwrap()
            });
            let mut blocks = 0;
            let mut active_blocks = 0;
            let mut previous = Duration::ZERO;
            let mut peak = 0_f32;
            until(|| {
                peak = peak.max(output.render());
                blocks += 1;
                player.maintain(Duration::ZERO);
                let position = player.position(id).unwrap();
                active_blocks += usize::from(position > previous);
                previous = position;
                matches!(player.entries[&id].phase, Phase::Done(_))
            });
            let elapsed = active_blocks as f64 * 128. / 48_000.;
            assert!(
                (elapsed - 0.16 / rate).abs() < 0.008,
                "streaming={streaming}, rate={rate}, output={elapsed}"
            );
            assert!(peak > 0.1);
            let terminal = player.take_result(id).unwrap();
            assert_eq!(terminal.result, MediaResult::Completed);
            assert_eq!(terminal.position, Duration::from_millis(160));
            eprintln!(
                "audio rate: stream={streaming}, rate={rate}, source=0.16s, consuming output={elapsed:.6}s, total blocks={blocks}, peak={peak}"
            );
            close(&mut player);
        }
    }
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

#[test]
fn audio_rate_rejects_unbounded_values() {
    let (mut player, _) = rig();
    for rate in [0., -1., 0.24, 4.01, f64::NAN, f64::INFINITY] {
        let mut request = request(false);
        request.rate = AudioRate::constant(rate);
        assert!(player.play_audio(request, false).is_err());
    }
    close(&mut player);
}
