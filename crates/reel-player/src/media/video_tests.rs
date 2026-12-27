use super::{tests::*, *};
use reel_engine::media::ContentRate;
use reel_engine::video::VideoRequest;
mod retirement;

fn movie(looping: bool) -> VideoRequest {
    VideoRequest {
        source: "crates/reel-media/tests/fixtures/baseline-aac.mp4".into(),
        volume: 1.,
        rate: Default::default(),
        looping,
        start_position: Duration::ZERO,
        end_position: None,
    }
}
fn rig_video() -> (MediaPlayer, Output) {
    rig_at(
        std::path::PathBuf::from(env!("CARGO_MANIFEST_DIR")).join("../.."),
        MediaOptions {
            max_items: 2,
            mixer: MixerLimits {
                max_sounds: 2,
                max_queued_segments: 2,
                ..Default::default()
            },
            ..Default::default()
        },
    )
}

#[test]
fn restoring_loop_at_eof_produces_its_first_frame_while_paused() {
    let (mut player, _output) = rig_video();
    let mut request = movie(true);
    request.source = "crates/reel-media/tests/fixtures/baseline-srgb.mp4".into();
    let id = player.play_video(request, true).unwrap();
    player
        .command(id, MediaCommand::Seek(Duration::from_millis(250)))
        .unwrap();
    until(|| {
        player.maintain(Duration::ZERO);
        player.take_video_frame(id).is_some()
    });
    assert_eq!(player.position(id), Some(Duration::ZERO));
    player.close();
    until(|| player.poll_cleanup().unwrap());
}

#[test]
fn paused_movie_decodes_single_picture_per_seek() {
    let (mut player, output) = rig_video();
    let id = player.play_video(movie(false), true).unwrap();
    let rate = ContentRate::try_from(2.).unwrap();
    assert!(
        player
            .command(
                id,
                MediaCommand::Rate {
                    value: rate,
                    duration: Duration::from_secs(1)
                }
            )
            .is_err()
    );
    until(|| {
        player.maintain(Duration::from_secs(1));
        assert_eq!(output.render(), 0.);
        assert_eq!(player.position(id), Some(Duration::ZERO));
        player.take_video_frame(id).is_some()
    });
    player
        .command(id, MediaCommand::Seek(Duration::from_millis(250)))
        .unwrap();
    player
        .command(
            id,
            MediaCommand::Rate {
                value: rate,
                duration: Duration::ZERO,
            },
        )
        .unwrap();
    until(|| {
        player.maintain(Duration::from_secs(1));
        assert_eq!(output.render(), 0.);
        assert_eq!(player.position(id), Some(Duration::from_millis(250)));
        player.take_video_frame(id).is_some()
    });
    assert_eq!(
        player
            .retire(id, MediaRetirement::Cancelled)
            .unwrap()
            .position,
        Duration::from_millis(250)
    );
    assert!(player.take_result(id).is_none());
    player.close();
    until(|| player.poll_cleanup().unwrap());
}

#[test]
fn video_seeks_keep_one_decoder_and_accepted_picture_lease() {
    let (mut player, output) = rig_video();
    let mut music = request(true);
    music.source = "crates/reel-media/tests/fixtures/stereo.opus".into();
    let music_id = player.play_audio(music, false).unwrap();
    player.commit_audio(music_id);
    let id = player.play_video(movie(false), false).unwrap();
    let mut frame = None;
    until(|| {
        player.maintain(Duration::from_millis(2));
        output.render();
        if let Some(next) = player.take_video_frame(id) {
            frame = Some(next);
        }
        frame.is_some() && player.position(id).unwrap() > Duration::from_millis(20)
    });
    let reel_ui::resources::ResourceView::Yuv420(image) = frame.as_ref().unwrap().view() else {
        panic!("native YUV lease")
    };
    assert_eq!(image.size(), [64, 48]);
    assert_eq!(image.plane(0).len(), 64 * 48);
    player.command(id, MediaCommand::Pause).unwrap();
    for milliseconds in 0..1000 {
        player
            .command(id, MediaCommand::Seek(Duration::from_millis(milliseconds)))
            .unwrap();
    }
    player
        .command(id, MediaCommand::Seek(Duration::from_millis(625)))
        .unwrap();
    assert_eq!(
        player.movies.occupied(),
        1,
        "seeking must reuse the existing movie slot"
    );
    assert_eq!(player.position(id), Some(Duration::from_millis(625)));
    until(|| {
        player.maintain(Duration::from_millis(2));
        assert!(
            player.movies.occupied() <= 1,
            "seek generations cannot overlap"
        );
        output.render();
        if let Some(next) = player.take_video_frame(id) {
            frame = Some(next);
            true
        } else {
            false
        }
    });
    player.retire(music_id, MediaRetirement::Cancelled);
    player.close();
    until(|| player.poll_cleanup().unwrap());
    assert!(
        player.video_usage().bytes > 0,
        "accepted frame owns its decoded storage after session closure"
    );
    drop(frame);
    assert_eq!(player.video_usage().bytes, 0);
}

#[test]
fn video_loop_keeps_segment_origin_and_cancellation_reaps_streams() {
    let (mut player, output) = rig_video();
    let mut request = movie(true);
    request.start_position = Duration::from_millis(200);
    request.end_position = Some(Duration::from_millis(400));
    let id = player.play_video(request, false).unwrap();
    let mut last = Duration::ZERO;
    let mut wrapped = false;
    until(|| {
        player.maintain(Duration::from_millis(2));
        output.render();
        drop(player.take_video_frame(id));
        let position = player.position(id).unwrap();
        wrapped |= position < last;
        last = position;
        wrapped
    });
    assert!(player.command(id, MediaCommand::Finish).is_err());
    player.command(id, MediaCommand::Stop).unwrap();
    assert_eq!(player.take_result(id).unwrap().result, MediaResult::Stopped);
    let missing = player
        .play_video(
            VideoRequest {
                source: "not-present.mp4".into(),
                ..movie(false)
            },
            false,
        )
        .unwrap();
    until(|| {
        player.maintain(Duration::ZERO);
        output.render();
        if let Some(result) = player.take_result(missing) {
            assert!(
                matches!(result.result, MediaResult::Failed(ref error) if error.contains("not-present.mp4"))
            );
            true
        } else {
            false
        }
    });
    let pending = player.play_video(movie(false), false).unwrap();
    player.retire(pending, MediaRetirement::Cancelled);
    // Admission counts cancelled readers until their decoder threads exit.
    // A burst of replace/cancel operations cannot bypass the host's capacity.
    for _ in 0..128 {
        match player.play_video(movie(false), false) {
            Ok(id) => {
                player.retire(id, MediaRetirement::Cancelled);
            }
            Err(error) => {
                assert_eq!(error, "media activity capacity exhausted");
                player.maintain(Duration::ZERO);
            }
        }
        assert!(player.movies.occupied() <= player.options.max_items as usize);
    }
    player.close();
    until(|| player.poll_cleanup().unwrap());
    assert_eq!(player.video_usage().bytes, 0);
    assert!(player.poll_after().is_none());
}
