use super::media_positions::{Host, dialogue, flush};
use super::*;
use crate::media::{MediaBackend, MediaId, MediaResult};

#[test]
fn media_started_waits_for_accepted_start_at_zero_cursor_source_asb() {
    let source = r#"fn opening() {
        let sound=audio.play("track",paused:true); let cue=sound.started();
        narrator("prepared");sound.resume();
        if !(await cue) || sound.position()!=0 {throw "startup must not consume PCM";}
        audio.stop(sound);
        if !(await cue) || !(await sound.started()) {throw "startup latch rewound";}
        narrator("accepted");
    }"#;
    for encoded in [false, true] {
        let (mut session, mut vm) = models::prepared(source, encoded);
        let host = Host::default();
        vm.set_media(Box::new(host.clone())).unwrap();
        flush(&mut vm, &mut session, 0.);
        dialogue(&session, "prepared");
        reveal_and_advance(&mut session);
        flush(&mut vm, &mut session, 0.);
        assert!(
            session.view().interaction.is_none(),
            "resume alone is not readiness"
        );
        host.start(0);
        flush(&mut vm, &mut session, 0.);
        dialogue(&session, "accepted");
    }
}

#[test]
fn media_started_prestart_terminal_outcomes_resolve_false_source_asb() {
    for result in [
        MediaResult::Stopped,
        MediaResult::Cancelled,
        MediaResult::Failed("decoder".into()),
    ] {
        for encoded in [false, true] {
            let (mut session, mut vm) = models::prepared(
                r#"fn opening(){
                let sound=audio.play("track");let cue=sound.started();
                if await cue || await cue {throw "unstarted terminal reported startup";}
                narrator("false");
            }"#,
                encoded,
            );
            let host = Host::default();
            vm.set_media(Box::new(host.clone())).unwrap();
            flush(&mut vm, &mut session, 0.);
            assert!(session.view().interaction.is_none());
            host.set(0, 0., Some(result.clone()));
            flush(&mut vm, &mut session, 0.);
            dialogue(&session, "false");
        }
    }
}

#[test]
fn media_started_source_owner_retirement_resolves_false_source_asb() {
    for encoded in [false, true] {
        let (mut session, mut vm) = models::prepared(
            r#"fn opening(){
            let owner=stack();stage.replace(owner);
            let sound=audio.play("track",owner:owner);let cue=sound.started();
            owner.remove();if await cue {throw "retired before startup";}
            narrator("retired");
        }"#,
            encoded,
        );
        vm.set_media(Box::new(Host::default())).unwrap();
        flush(&mut vm, &mut session, 0.);
        dialogue(&session, "retired");
    }
}

#[test]
fn media_started_source_retirement_precedes_backend_start_source_asb() {
    for encoded in [false, true] {
        for accepted_before_retirement in [false, true] {
            let source = format!(
                r#"fn opening() {{
                    let owner=stack();stage.replace(owner);
                    let sound=audio.play("track",owner:owner);let cue=sound.started();
                    narrator("ready");
                    if (await cue) != {accepted_before_retirement} {{throw "startup order";}}
                    narrator("settled");
                }}"#
            );
            let (mut session, mut vm) = models::prepared(&source, encoded);
            let host = Host::default();
            vm.set_media(Box::new(host.clone())).unwrap();
            flush(&mut vm, &mut session, 0.);
            dialogue(&session, "ready");

            if accepted_before_retirement {
                // The VM has not yet sampled this accepted start.
                host.start(0);
            }
            let owner = vm.stage.scene.root().unwrap();
            let owner = vm.stage.value(vm.vm.heap(), owner).unwrap();
            vm.stage.remove_node(vm.vm.heap_mut(), owner).unwrap();
            host.start_on_next_maintain(0);

            reveal_and_advance(&mut session);
            flush(&mut vm, &mut session, 0.);
            dialogue(&session, "settled");
            assert_eq!(host.started(MediaId(1)), Ok(accepted_before_retirement));
        }
    }
}
