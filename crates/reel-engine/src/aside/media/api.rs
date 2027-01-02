pub(in crate::aside) fn describe(api: &mut aside_host::source::Api) {
    use aside_compiler::semantic::TypeHint;
    use aside_host::source::{Member, NamedType, named, nullable, number};
    let playback_type = named("reel::types::Playback");
    let audio_type = named("reel::types::AudioPlayback");
    api.refine(
        "reel::audio::play",
        audio_type.clone(),
        &[("owner", crate::aside::scopes::owner_type())],
    );
    for (method, result) in [
        ("position", TypeHint::Float),
        ("level", TypeHint::Float),
        ("seek", TypeHint::Null),
        ("at", named("reel::types::MediaCue")),
        ("started", named("reel::types::MediaCue")),
    ] {
        api.refine(
            &format!("reel::playback::{method}"),
            result,
            &if matches!(method, "seek" | "at") {
                vec![("activity", playback_type.clone()), ("seconds", number())]
            } else {
                vec![("activity", playback_type.clone())]
            },
        );
    }
    let mut playback = NamedType::new(
        "reel::types::Playback",
        "An awaitable audio or video playback with controls for its content timeline.",
        ["position", "level", "seek", "at", "started"]
            .into_iter()
            .map(|method| {
                Member::method(
                    api.native(&format!("reel::playback::{method}"))
                        .clone()
                        .bound(method),
                )
            })
            .collect(),
    );
    playback.await_result = Some(TypeHint::String);
    playback.await_adapter = Some(api.native("reel::audio::await").clone());
    for declaration in &mut api.functions {
        let Some(function) = declaration
            .symbol
            .reference
            .as_ref()
            .filter(|reference| reference.module == "reel::audio")
            .and_then(|reference| reference.export.as_deref())
        else {
            continue;
        };
        let signature = declaration.symbol.signature.as_mut().unwrap();
        for parameter in &mut signature.parameters {
            parameter.ty = match parameter.name.as_str() {
                "activity" | "by" => playback_type.clone(),
                "source" | "group" => TypeHint::String,
                "continuous" => nullable(TypeHint::String),
                "looping" | "paused" => TypeHint::Bool,
                "end" | "loop_end" => nullable(number()),
                "value" if function == "group_volume" => nullable(number()),
                "skip" => TypeHint::Union(vec![
                    TypeHint::StringLiteral("keep".into()),
                    TypeHint::StringLiteral("omit".into()),
                ]),
                "volume" | "pan" | "fade_in" | "fade_out" | "start" | "loop_start" | "value"
                | "duration" | "rate" | "gain" | "attack" | "release" => number(),
                _ => parameter.ty.clone(),
            };
        }
        signature.result = match function {
            "volume" | "pan" | "stop" | "rate" | "duck" => playback_type.clone(),
            "queue" => TypeHint::Null,
            "group_volume" => nullable(TypeHint::Float),
            _ => signature.result.clone(),
        };
    }
    api.native_mut("reel::audio::group_volume").result_cases(&[(
        "value",
        aside_vm::bytecode::Const::Null,
        TypeHint::Float,
    )]);
    for name in ["volume", "rate"] {
        playback.members.push(Member::method(
            api.native(&format!("reel::audio::{name}"))
                .clone()
                .bound(name),
        ));
    }
    let audio_playback = NamedType::new(
        "reel::types::AudioPlayback",
        "Audio playback with queueing, gain, stereo pan, rate and fade-out controls.",
        ["queue", "volume", "duck", "pan", "rate", "stop"]
            .into_iter()
            .map(|name| {
                let mut declaration = api
                    .native(&format!("reel::audio::{name}"))
                    .clone()
                    .bound(name);
                if name != "queue" {
                    declaration.symbol.signature.as_mut().unwrap().result = audio_type.clone();
                }
                Member::method(declaration)
            })
            .collect(),
    )
    .extends(&playback);
    api.types.push(playback);
    api.types.push(audio_playback);
    let mut cue = NamedType::new(
        "reel::types::MediaCue",
        "An awaitable content-position or accepted-audio-start cue with owned, stable results.",
        Vec::new(),
    );
    cue.await_result = Some(TypeHint::Bool);
    cue.await_adapter = Some(api.native("reel::audio::await").clone());
    api.types.push(cue);
}
