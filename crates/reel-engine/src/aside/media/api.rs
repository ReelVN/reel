aside_host::native_documentation! {
    pub(in crate::aside) fn documentation {
        /// Start audio playback and return an awaitable media activity immediately.
        /// `source` is an asset path; `group` is music, voice, effects or ui.
        /// Volume is finite and nonnegative; pan is in -1..1. All times are seconds.
        /// `rate` defaults to 1 and is in 0.25..4; speed and pitch change together.
        /// Positions and loop bounds use source seconds at every rate.
        /// `start`/`end` select the playback interval; a non-null end must follow start.
        /// With `looping: true`, `loop_start`/`loop_end` select the repeated interval.
        /// `fade_in` ramps the initial volume; `paused: true` prepares a paused transport.
        /// `owner` accepts a stage node or scope handle. When omitted, ownership follows
        /// the innermost active scope, otherwise the task's inherited resource owner.
        /// A callback inherits its event node; the main story uses the session.
        /// Retiring the owner cancels loading and playback.
        /// For a published, skippable line, `skip: "omit"` skips a new voice during
        /// fast-forward before opening the asset. It returns an ended activity at `start`
        /// with outcome "Stopped". Omit requires the voice group. Defaults to "keep".
        /// Existing activities keep their normal transport and owner rules.
        /// Awaiting returns "Completed" or "Stopped"; output failures and cancellation throw.
        "reel::audio::play";
        /// Append an audio asset to a live audio activity's playback queue.
        /// Times are seconds. `start`/`end` select the queued interval; looping and
        /// loop bounds apply to that queued item. The existing activity retains its owner.
        /// Returns null after queue admission; a terminal or non-audio activity is rejected.
        "reel::audio::queue";
        /// Set an activity's finite, nonnegative volume, optionally ramping over
        /// `duration` seconds. Returns the same activity without waiting for the ramp.
        "reel::audio::volume";
        /// Read the last accepted gain target for music, voice, effects, ui or master.
        /// Supply `value` to set a finite, nonnegative target and return null.
        /// With a value, `duration` specifies a nonnegative ramp time in seconds.
        "reel::audio::group_volume";
        /// Temporarily multiply one playback's gain while `by` is active.
        /// Both playbacks must be audio and distinct. Gain is in 0..1.
        /// Multiple owners multiply their gains. Repeating the call replaces
        /// that owner's previous layer. Attack and release are seconds.
        /// The layer retires with its owning playback and returns the target.
        "reel::audio::duck";
        /// Set an activity's stereo pan in -1..1, optionally ramping over `duration`
        /// seconds. Returns the same activity without waiting for the ramp.
        "reel::audio::pan";
        /// Set audio or video speed in 0.25..4, changing pitch with speed. A rate
        /// of 2 consumes twice as much source content per output second.
        /// Changes apply immediately, even while paused. Video requires the default
        /// `duration` of 0. For audio, positive durations interpolate linearly in
        /// active playback seconds. Pausing freezes the ramp. Queued items share
        /// the transport rate. Saves retain the current rate and any remaining
        /// audio ramp. Returns the activity.
        "reel::audio::rate";
        /// Stop a media activity, fading out over `fade` seconds when requested.
        /// Returns the same activity immediately; await it to observe the terminal result.
        /// Stopping an already terminal activity preserves its recorded outcome.
        "reel::audio::stop";
        /// Seek a media activity to a finite, nonnegative position in seconds.
        /// Returns null after the transport accepts the command. Position cues are
        /// reevaluated against the updated transport cursor; terminal activities stay terminal.
        "reel::playback::seek";
        /// Create an awaitable cue for a finite, nonnegative transport position in seconds.
        /// Awaiting returns true once the cursor reaches that position, or false if normal
        /// playback ends first. Source failure or cancellation throws even at the threshold.
        /// The cue belongs to the current scope owner and does not pause or stop playback.
        "reel::playback::at";
        /// Observe first accepted audio startup, not device presentation or position.
        /// Returns a MediaCue yielding true after preparation/mixer admission and
        /// accepted start. Paused preparation waits for resume. Before startup,
        /// stop, failure or owner retirement yield false; an established true latch
        /// survives later transport changes and logical save restoration.
        /// The cue uses the current owner and existing bounded media waits.
        /// Video and backends without startup observation report unsupported.
        "reel::playback::started";
        /// Read the media transport's latest published position in seconds.
        /// The read participates in reactive dependency tracking. Terminal activities
        /// retain their final position; this does not wait for playback or a new frame.
        "reel::playback::position";
        /// Sample the latest audio block's absolute peak across channels in 0..1.
        /// Includes playback volume, ducking, fades and pan, before group and master gain.
        /// Returns zero before output, while paused or suspended, after playback ends,
        /// for video or on backends without metering. Read explicitly from an ordinary
        /// task. The sample has no reactive dependency and never schedules a frame.
        "reel::playback::level";
        /// Await a media activity or position cue. Ordinary `await activity` uses this
        /// same binding. Playback yields "Completed" or "Stopped"; cues yield a bool.
        /// Repeated awaits preserve the result. Playback and position cues propagate
        /// failure/cancellation; startup cues settle false if startup did not occur.
        "reel::audio::await";
        /// Play a video node's source and return an awaitable media activity immediately.
        /// `rate` defaults to 1 and is in 0.25..4. Pitch follows speed. Call
        /// `playback.rate(value)` to change speed immediately, even while paused.
        /// Positions and segment bounds use source seconds at every speed.
        /// `start` and optional `end` are seconds; end must follow start. Volume is finite
        /// and nonnegative. `looping` repeats playback; `paused` prepares a paused transport.
        /// The activity updates the supplied video node. Its owner defaults to the current
        /// scope owner; owner retirement cancels playback. Awaiting returns "Completed" or
        /// "Stopped", while failure and cancellation throw. Completion keeps the last frame.
        "reel::video::play";
    }
}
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
                "looping" | "paused" => TypeHint::Bool,
                "end" | "loop_end" => nullable(number()),
                "value" if function == "group_volume" => nullable(number()),
                "skip" => TypeHint::Union(vec![
                    TypeHint::StringLiteral("keep".into()),
                    TypeHint::StringLiteral("omit".into()),
                ]),
                "volume" | "pan" | "fade_in" | "start" | "loop_start" | "value" | "duration"
                | "fade" | "rate" | "gain" | "attack" | "release" => number(),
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
