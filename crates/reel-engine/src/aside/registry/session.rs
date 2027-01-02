//! Reading and author services.
use super::*;
use crate::aside::{
    dialogue::SpeechCommand, media::PlaybackCall, narrative::Command as NarrativeCommand,
};

pub(super) fn register_window_and_input(contracts: &mut Vec<Binding>) {
    contracts.push(declare!(
        /// Return the host's current portable window information immediately.
        /// Fields include platform, physical client width/height, remembered windowed dimensions,
        /// scale_factor, fullscreen, vsync, refresh_rate in Hz (null when unknown),
        /// supported resolutions, and capabilities for
        /// resize, fullscreen, vsync, pointer_move, cursor, always_on_top, minimize and pause_on_blur.
        /// cursor_visible and cursor_hide_after report the configured policy, before temporary
        /// suppression. always_on_top and pause_on_blur are the requested desktop policies.
        Kind::Window,
        Recorded,
        native(
            "reel::window::info",
            vec![],
            Any,
            Effects(Effects::ALLOCATE | Effects::HOST),
        )
    ));
    contracts.push(declare!(
        /// Request physical client dimensions, fullscreen, vsync or desktop window policies.
        /// Null fields preserve existing settings. Dimensions must be positive and finite.
        /// cursor_visible explicitly shows or hides the client cursor. cursor_hide_after
        /// is a finite nonnegative idle delay in seconds (0 disables auto-hide). Mouse
        /// motion, buttons and wheel input reset it. Leaving or losing focus releases the cursor.
        /// always_on_top requests the top window level, subject to window manager policy.
        /// pause_on_blur suspends the session clock and media on desktop focus loss.
        /// Check window.info().capabilities before requesting changes. Unsupported fields,
        /// concurrent window requests and chapter replay reject the request.
        /// Await the resulting host window information. The owner defaults to the current
        /// scope. Retiring it cancels the result but cannot undo an applied native request.
        Kind::Window,
        Forbidden,
        native(
            "reel::window::configure",
            [
                "width",
                "height",
                "fullscreen",
                "vsync",
                "cursor_visible",
                "cursor_hide_after",
                "always_on_top",
                "pause_on_blur",
                "owner"
            ]
            .map(nullable)
            .into(),
            Any,
            COMMAND,
        )
    ));
    contracts.push(declare!(
        /// Ask the window manager to minimize this window. Requires capabilities.minimize.
        /// Await the host window information after submission, without waiting for restoration.
        /// Uses the same live request slot and owner cancellation rules as window.configure.
        Kind::Window,
        Forbidden,
        native(
            "reel::window::minimize",
            vec![nullable("owner")],
            Any,
            COMMAND
        )
    ));
    contracts.push(declare!(
        /// Return the last accepted stage-space pointer position as {x, y}, or null when
        /// the host has no pointer position. Inside derive, tracks actual position changes,
        /// including transitions to or from null. Ordinary calls return independent values.
        /// Updates run when the host publishes a changed position.
        Kind::Window,
        Pure,
        NativeContract {
            effects: ALLOCATE,
            ..stage_command("reel::stage::pointer", vec![])
        }
    ));
    contracts.push(declare!(
        /// Return shared read-only input hints. Fields are observable, so bind or
        /// derive can select game-owned icons when the input source changes.
        /// Connections, releases and navigation repeats do not select a new source.
        /// Gamepad axes and analog buttons must exceed the 0.2 hint dead zone.
        Kind::InputHints,
        Pure,
        NativeContract {
            effects: ALLOCATE,
            ..stage_command("reel::stage::input", vec![])
        }
    ));
    contracts.push(declare!(
        /// Request a host pointer move to finite stage-space x/y coordinates.
        /// `owner` is a required node and must still be permitted to receive input when the
        /// host applies the request. Returns an awaitable bool: false when pointer movement
        /// is unsupported or declined, true when applied. Owner retirement cancels the result;
        /// a concurrent pending window request is rejected.
        Kind::Window,
        LiveOnly,
        stage_command(
            "reel::stage::move_pointer",
            vec![required("x"), required("y"), required("owner")],
        )
    ));
    contracts.push(declare!(
        /// Request keyboard/controller focus on an author control. Waits for an accepted
        /// frame containing stage changes made before this call, then applies focus through
        /// the current input/modal scope. Returns a FocusOperation, a WindowOperation
        /// subtype whose awaited result is bool: true when focused,
        /// false when the target is hidden, disabled, retired or not focusable in that frame.
        /// A declined request preserves the existing focus. `visibility: "show"` (default)
        /// displays the focus indicator; "preserve" keeps its state when the handoff is
        /// applied. Navigation or confirmation presses still display it normally.
        /// Owner defaults to the current scope; retirement
        /// cancels an unfinished request. Shares the bounded window-request slot.
        /// A null target clears focus, its indicator and pending confirmation after
        /// presentation. The owner's node anchor must belong to the current input
        /// scope; an unanchored owner uses the stage root. Directional navigation,
        /// Tab, pointer focus or an explicit handoff selects a control again.
        Kind::Window,
        LiveOnly,
        stage_command(
            "reel::stage::focus",
            vec![
                required("target"),
                optional("visibility", Const::Utf8("show".into())),
                nullable("owner"),
            ],
        )
    ));
}

pub(super) fn register_dialogue(contracts: &mut Vec<Binding>) {
    let history = || optional("history", Const::Bool(true));
    let line = || [required("character"), required("text"), history()];
    let mut append = vec![required("speech"), required("text"), history()];
    append.extend(speech_playback_options());
    append.push(nullable("id"));

    contracts.push(declare!(
        /// Create a speaker with a display name and an optional stable id.
        /// Calling the speaker presents a line; `.line(text)` creates data for `say`.
        Kind::Character,
        Pure,
        session_contract(
            "reel::character",
            1,
            vec![typed("name", BuiltinType::String), nullable("id")],
            Any,
            ALLOCATE
        )
    ));
    contracts.push(declare!(
        /// Create immutable line data for `say`, preserving this speaker and history text.
        /// This prepares content without starting a dialogue interaction.
        Kind::CharacterLine,
        Pure,
        session_contract("reel::character::line", 1, line().into(), Any, ALLOCATE)
    ));
    contracts.push(declare!(
        /// Present one dialogue line on the main story task. `history` accepts true, false,
        /// or replacement text. With `wait: false`, return a speech handle immediately;
        /// call its `append` and `wait` methods to stage the line in segments.
        /// Reveal input completes visible text before advancing an armed wait.
        /// `voice` accepts a path, a {source, volume} track or up to eight simultaneous tracks.
        /// `voice_volume` defaults to 1. Fast-forward keeps paths without playing a skippable line.
        /// `id` is the stable translation ID for the line.
        /// `portrait` copies plain data to this history line.
        /// Playback uses the story task's current owner.
        Kind::CharacterSpeak,
        Pure,
        session_contract(
            "reel::character::speak",
            3,
            speech_parameters(line()),
            Any,
            Effects::ALL
        )
    ));
    contracts.push(declare!(
        /// Present an array of character line values as one dialogue interaction.
        /// All lines share reveal and advance; `wait: false` returns its speech handle.
        /// `voice` and `voice_volume` follow the single-line dialogue rules and play once
        /// for the whole group. The first retained history line holds the voice paths and
        /// the optional plain-data `portrait`.
        /// For a resumable group composed by script calls, use `wait: false` and
        /// call `speech.wait()` in a declared flow to save the active group's wait.
        /// `id` identifies the first translation. Later rows append `.1`, `.2`, etc.
        /// Use the observable dialogue lines to construct the visual arrangement.
        Kind::Say,
        Pure,
        session_contract(
            "reel::say",
            1,
            speech_parameters([typed("lines", BuiltinType::Array)]),
            Any,
            Effects::ALL
        )
    ));
    contracts.push(declare!(
        /// Append plain or rich text to the current single-speaker speech handle.
        /// Keep its already revealed prefix and history entry. `history` selects the
        /// appended history text. Wait for advance by default; `wait: false` returns
        /// immediately for sounds or choreography before the next advance point.
        /// `voice` and `voice_volume` have the same meaning as in narrator. Omitting
        /// voice keeps current automatic playback. A retained append adds its paths.
        /// Return the same Speech in either case so further operations can be chained.
        /// `id` identifies the translation of the appended text.
        /// A newer dialogue or choice retires the handle.
        Kind::Speech(SpeechCommand::Append),
        Pure,
        session_contract("reel::speech::append", 2, append, Any, Effects::ALL)
    ));
    contracts.push(declare!(
        /// Copy one plain-data note to the last retained line of this open Speech.
        /// Notes are exposed in order by the history line. The method returns this Speech.
        /// When the line has no retained history, no note is copied.
        Kind::Speech(SpeechCommand::NoteHistory),
        Pure,
        session_contract(
            "reel::speech::note_history",
            1,
            vec![required("speech"), required("data")],
            Any,
            COMMAND
        )
    ));
    contracts.push(declare!(
        /// Arm and wait for advance on the current speech handle. May be called again
        /// after an append. The handle belongs to the main story task and survives saves.
        /// Return the same Speech after the advancement checkpoint.
        Kind::Speech(SpeechCommand::Wait),
        Pure,
        session_contract(
            "reel::speech::wait",
            1,
            vec![required("speech")],
            Any,
            Effects::ALL
        )
    ));
    contracts.push(declare!(
        /// Wait for this speech's text and inline pauses to finish, then return the same
        /// Speech. This observes playback without arming advance or recording a read
        /// checkpoint. Manual reveal and the normal playback policy continue to apply.
        /// Author-owned visual effects remain separate ordinary activities.
        ///
        /// ```aside
        /// use reel::types::Speech;
        /// fn main() {
        ///     let line: Speech = narrator("Listen.", wait: false);
        ///     line.revealed().append("\nThe wind is quiet.", wait: false).wait();
        /// }
        /// ```
        Kind::Speech(SpeechCommand::Revealed),
        LiveOnly,
        session_contract(
            "reel::speech::revealed",
            1,
            vec![required("speech")],
            Any,
            Effects::ALL
        )
    ));
}

pub(super) fn register_game(contracts: &mut Vec<Binding>) {
    contracts.push(declare!(
        /// Request that the host close this game session.
        Kind::GameExit,
        Forbidden,
        native("reel::game::exit", vec![], Any, HOST_WRITE)
    ));
    contracts.push(declare!(
        /// Replace the current session with a fresh invocation of entry. Persistent
        /// storage remains available; tasks and transient stage state belong to the new session.
        Kind::GameStart,
        Forbidden,
        native(
            "reel::game::start",
            vec![required("entry")],
            Any,
            HOST_WRITE
        )
    ));
    contracts.push(declare!(
        /// Return the active reading context's observable dialogue view: lines, text, reveal, active, ready,
        /// speaker_name, speaker_id, content_id, read and advance_requested. Bind these values to ordinary
        /// text nodes. `ready` means printing and inline pauses have completed.
        /// `advance_requested` records an accepted manual advance for the active segment,
        /// including ready text. Protected incomplete reveal and playback do not set it.
        /// Append, new dialogue and clear reset it. The root field is false after
        /// the interaction ends. Older displayed rows retain their last
        /// projected value; current_line_ids identifies the active segment's lines.
        /// `voice` is the most recent automatically started Playback in this context,
        /// or null. Awaiting it is separate from dialogue advance.
        /// Capture this object when constructing a component. A later getter,
        /// including an event callback's getter, selects the then-active context.
        Kind::Narrative(NarrativeCommand::Dialogue),
        Pure,
        native("reel::game::dialogue", vec![], Any, ALLOCATE)
    ));
    contracts.push(declare!(
        /// Return the active reading context's observable choice view with options and active. Call `.select(option.id)`
        /// from an authored control using the opaque id of a current option. The option's
        /// string key is author data; it is not the input identity accepted by select.
        Kind::Narrative(NarrativeCommand::Choice),
        Pure,
        native("reel::game::choice", vec![], Any, ALLOCATE)
    ));
    contracts.push(declare!(
        /// Return the active reading context's observable dialogue history collection.
        /// Entries retain their speaker, text and content identity independently of layout.
        /// Each line exposes `voices` in track order, the first path as `voice`, its `portrait`,
        /// and any `notes` submitted with Speech.note_history.
        /// Each reading defaults to 200 recent lines and 1 MiB of logical history
        /// storage, releasing older rows in batches. The newest line remains readable
        /// when its own payload exceeds that allowance. Retained row IDs stay fixed.
        /// Configure this policy through the history_limit and history_bytes fields of game.configure.
        /// Capture the array in a component and refresh from that same array.
        Kind::Narrative(NarrativeCommand::History),
        Pure,
        native("reel::game::history", vec![], Any, ALLOCATE)
    ));
    contracts.push(declare!(
        /// Return the active reading context's observable controls: auto, paused,
        /// delay, skipping and auto_ready. Direct getters inside derive follow
        /// context switches; captured objects retain their original context.
        /// Capture this context's object in components. Its set_auto, set_skip and
        /// pause methods control that context even while another context is active.
        /// On exit, retained models keep their last values; control operations fail.
        Kind::Narrative(NarrativeCommand::Reading),
        Pure,
        native("reel::game::reading", vec![], Any, ALLOCATE)
    ));
    contracts.push(declare!(
        /// Pause or resume dialogue reveal and automatic advancement. Other tasks,
        /// animations and media keep running, so menus can own their own behavior.
        /// Return the same Reading. Retiring its context releases this pause.
        Kind::Narrative(NarrativeCommand::Pause),
        Pure,
        native(
            "reel::reading::pause",
            vec![required("reading"), required("paused")],
            Any,
            COMMAND
        )
    ));
    contracts.push(declare!(
        /// Clear displayed lines and ADV fields while retaining the current speech's
        /// wait and advance ownership. History entries are retained. Append displays
        /// the updated speech again.
        Kind::Narrative(NarrativeCommand::ClearDialogue),
        Pure,
        native(
            "reel::dialogue::clear",
            vec![required("dialogue")],
            Any,
            COMMAND
        )
    ));
    contracts.push(declare!(
        /// Submit the opaque `id` of a current choice option. Return true when the input
        /// is accepted, or false for a stale/unrecognized id or disallowed input owner.
        /// The waiting `choose` call returns that option's author-supplied string key.
        Kind::Narrative(NarrativeCommand::SelectChoice),
        Forbidden,
        native(
            "reel::choice::select",
            vec![required("choice"), required("id")],
            Any,
            HOST_WRITE
        )
    ));
    contracts.push(declare!(
        /// Append plain or rich text to history without presenting dialogue.
        /// Pass a Character as `speaker` to record its display name and stable id.
        /// `voice` records paths for replay and `portrait` copies plain data.
        Kind::HistoryRecord,
        Pure,
        session_contract(
            "reel::game::record",
            2,
            vec![
                required("text"),
                nullable("speaker"),
                nullable("voice"),
                nullable("portrait"),
            ],
            BuiltinType::Null,
            COMMAND,
        )
    ));
    contracts.push(declare!(
        /// Replace this Reading's dialogue voice with a path, track, or array of tracks.
        /// Explicit replay works during fast-forward. The optional owner controls its lifetime.
        Kind::ReplayVoice,
        LiveOnly,
        session_contract(
            "reel::game::replay_voice",
            1,
            vec![required("voice"), nullable("owner")],
            BuiltinType::Null,
            COMMAND,
        )
    ));
}

pub(super) fn register_bindings(contracts: &mut Vec<Binding>) {
    contracts.push(command(
        Kind::When,
        Pure,
        stage_command("reel::when", vec![required("predicate"), nullable("owner")]),
        crate::aside::conditions::DOCUMENTATION,
    ));
    contracts.push(command(
        Kind::EvaluateWhen,
        Pure,
        NativeContract {
            result: BuiltinType::Bool,
            effects: ALLOCATE,
            ..stage_command("reel::when::evaluate", vec![required("predicate")])
        },
        "",
    ));
    contracts.push(declare!(
        /// Create a read-only computed property. The function tracks observable reads
        /// and recomputes when dependencies change. Evaluation permits reads and allocation;
        /// mutation and waiting are rejected.
        Kind::Derive,
        Pure,
        native("reel::derive", vec![required("compute")], Any, ALLOCATE,)
    ));
    contracts.push(declare!(
        /// Create observable fields and collections from the supplied defaults.
        /// Reads participate in dependency tracking; writes notify affected consumers.
        /// Use `bind(model.field)` for a writable property reference.
        Kind::Model,
        Pure,
        native("reel::model", vec![required("defaults")], Any, ALLOCATE,)
    ));
    contracts.push(declare!(
        /// Remove a writable property's live binding, retaining and returning its current
        /// resolved value. Pass a property reference such as `bind(node.x)`; a read-only
        /// reference returned by `derive` cannot be unbound through this operation.
        Kind::Unbind,
        Pure,
        native(
            "reel::unbind",
            vec![required("property")],
            Any,
            Effects(Effects::WRITE),
        )
    ));
    contracts.push(declare!(
        /// Replace the mounted stage root with this node. Retired nodes cancel their
        /// owned work. Build the new tree before mounting it.
        Kind::StageReplace,
        Pure,
        NativeContract {
            result: BuiltinType::Null,
            effects: HOST_WRITE,
            ..stage_command("reel::stage::replace", vec![required("root")])
        }
    ));
    contracts.push(declare!(
        /// Set title, logical canvas size, font assets, text speed and animation rate. Omitted values
        /// remain unchanged. Register fonts before first presentation. The canvas uses
        /// contain scaling and one transform for drawing and input.
        /// `title` accepts string or null; `width` and `height` accept positive integers
        /// or null; `text_speed` accepts nonnegative numeric values or null.
        /// During a load, setup and replay may set `text_speed` alone. The last
        /// speed takes effect when the new scene is accepted.
        /// `fonts` accepts one asset-path string, an array or tuple of asset-path strings,
        /// or null.
        /// `frame_rate` accepts 1..1000 Hz, rounded to 0.001 Hz; 0 selects automatic
        /// display refresh rate (60 Hz when unknown). The default is automatic.
        /// `"uncapped"` samples continuous animation whenever the player can produce a frame.
        /// It controls tweens, particles and transitions; explicit clock intervals,
        /// text reveal speed and window vsync retain their own settings.
        /// Indefinite animation loops advance through segment boundaries at this
        /// cadence. Finite actions and explicit delays still wake at their deadlines.
        /// `history_limit` sets the maximum recent lines retained by each reading,
        /// default 200. Zero disables retained history. `history_bytes` sets its
        /// positive logical storage allowance, default 1048576 bytes (1 MiB).
        /// Old entries release in batches. The saved history uses both limits,
        /// including the storage of retained page allocations.
        Kind::GameConfigure,
        Forbidden,
        NativeContract {
            abi_version: 3,
            result: BuiltinType::Null,
            ..stage_command(
                "reel::game::configure",
                [
                    "title",
                    "width",
                    "height",
                    "fonts",
                    "text_speed",
                    "frame_rate",
                    "history_limit",
                    "history_bytes",
                ]
                .map(nullable)
                .into(),
            )
        }
    ));
    contracts.push(declare!(
        /// Request a WebP image of an accepted stage frame and return an awaitable result.
        /// Optional width/height are positive pixel integers; omitted dimensions follow the
        /// accepted frame's aspect ratio and physical size. Awaiting yields WebP bytes suitable
        /// for an image source or a save thumbnail. The host waits for the requested stage
        /// presentation and resource readiness before selecting the frame.
        /// Nodes with `capture_included: false` omit their complete subtree, including
        /// retained transition content, using inclusion frozen in that accepted frame.
        /// Normal presentation is unchanged. `owner` defaults to the current scope owner;
        /// retirement cancels the result, while host capture failures reject it.
        Kind::Capture,
        Forbidden,
        stage_command(
            "reel::stage::capture",
            vec![nullable("width"), nullable("height"), nullable("owner")],
        )
    ));
}

pub(super) fn register_storage(contracts: &mut Vec<Binding>) {
    contracts.push(declare!(
        /// Read a logical resource through the same loose or packaged asset service
        /// as images and media. Return an awaitable AssetRead; awaiting it yields
        /// immutable `bytes`. Repeated awaits share the completed bytes or failure.
        /// `owner` defaults to the current scope or callback owner. Retiring it
        /// cancels pending IO and copying. Cancelling one waiter leaves the shared
        /// request running. Existing resource and VM budgets govern admission.
        /// Failures are raised at the author's await.
        Kind::AssetRead,
        Recorded,
        NativeContract {
            required_capabilities: vec!["reel.assets".into()],
            ..native(
                "reel::assets::read",
                vec![required("path"), nullable("owner")],
                Any,
                COMMAND,
            )
        }
    ));
    contracts.push(declare!(
        /// Save the pending chapter interaction to a nonempty slot identifier.
        /// Omit `title` to use up to 96 characters from the first line of the most recent
        /// transcript entry. An explicit title, including an empty string, takes precedence.
        /// `thumbnail` is null or WebP bytes, commonly obtained from `stage.capture`.
        /// Returns an awaitable operation with reactive
        /// `status` and `error` fields. Awaiting yields null on success and throws on
        /// storage failure. A host-claimed write survives removal of the requesting UI.
        Kind::Save,
        Forbidden,
        native(
            "reel::saves::save",
            vec![required("slot"), nullable("title"), nullable("thumbnail")],
            Any,
            COMMAND
        )
    ));
    contracts.push(declare!(
        /// Request restoration of a nonempty save slot and return an awaitable operation.
        /// Load a saved slot from inside a chapter or from outside (when `story.configure`
        /// registered a `resume` handler). Requires matching game identity, story version
        /// and the saved module's chapter function. Successful replay transfers control
        /// at the saved interaction; failure rejects the operation without disturbing the scene.
        Kind::Save,
        Forbidden,
        native("reel::saves::load", vec![required("slot")], Any, COMMAND)
    ));
    contracts.push(declare!(
        /// Replay to a retained dialogue group. An unsuccessful jump leaves
        /// the current input available and rejects the operation.
        Kind::HistorySave,
        Forbidden,
        native("reel::saves::jump", vec![required("group")], Any, COMMAND)
    ));
    contracts.push(declare!(
        /// Copy an existing committed slot to another nonempty slot identifier.
        /// Preserves the event log, title, timestamp and thumbnail and
        /// atomically replaces the destination. The current session keeps running.
        /// Returns a session-owned operation; awaiting yields null on success or
        /// throws on missing source or storage failure. Equal identifiers validate
        /// the source and succeed without writing. Accepted copies follow the same
        /// storage ordering and lifetime as saves and deletes.
        Kind::Save,
        Forbidden,
        native(
            "reel::saves::copy",
            vec![required("source"), required("destination")],
            Any,
            COMMAND
        )
    ));
    contracts.push(declare!(
        /// Delete a nonempty save slot identifier and return a session-owned operation.
        /// Awaiting yields null after deletion or throws on storage failure.
        /// This affects story save slots rather than persistent key/value records.
        Kind::Save,
        Forbidden,
        native("reel::saves::delete", vec![required("slot")], Any, COMMAND)
    ));
    contracts.push(declare!(
        /// Read a nonempty save slot's thumbnail through a session-owned operation.
        /// Awaiting yields the WebP bytes or null when no thumbnail is available.
        /// The bytes can be used as an image source; storage failures throw.
        Kind::Save,
        Forbidden,
        native(
            "reel::saves::thumbnail",
            vec![required("slot")],
            Any,
            COMMAND
        )
    ));
    contracts.push(declare!(
        /// Return a session-owned awaitable operation listing available save slots.
        /// Awaiting yields records with `id`, `title`, `saved_at` (UTC Unix seconds)
        /// and `has_thumbnail`. Storage failures reject the operation.
        Kind::Save,
        Forbidden,
        native("reel::saves::list", vec![], Any, COMMAND)
    ));
    contracts.push(declare!(
        /// Report whether the active chapter can save its pending input.
        /// Query when opening a save menu. The save request captures its data and
        /// reports storage and data errors through the returned operation.
        Kind::SaveAvailability,
        Forbidden,
        native(
            "reel::saves::can_capture",
            vec![],
            BuiltinType::Bool,
            Effects(Effects::HOST),
        )
    ));
    contracts.push(declare!(
        /// Report whether a history group can be revisited.
        Kind::HistorySave,
        Forbidden,
        native(
            "reel::saves::can_jump",
            vec![required("group")],
            BuiltinType::Bool,
            Effects(Effects::HOST),
        )
    ));
    contracts.push(declare!(
        /// Retain rollback targets for the bounded dialogue history.
        Kind::HistorySave,
        Pure,
        native(
            "reel::saves::track_history",
            vec![required("enabled")],
            BuiltinType::Null,
            HOST_WRITE,
        )
    ));

    contracts.push(declare!(
        /// Read a persistent record by nonempty key, independently of story save slots.
        /// Returns an awaitable operation; awaiting yields the stored plain value graph
        /// or `default` (null when omitted) when the record is absent. Storage failures throw.
        /// The operation belongs to the session, without a node-owner parameter; a host-claimed
        /// storage request is not cancelled merely because its requesting UI was removed.
        Kind::Persistent,
        Recorded,
        native(
            "reel::persistent::read",
            vec![required("key"), nullable("default")],
            Any,
            COMMAND
        )
    ));
    contracts.push(declare!(
        /// Store a detached plain value graph under a nonempty persistent key.
        /// Supported values are null, bool, int, float, strings, `bytes`, arrays, tuples and
        /// dicts, including shared references and cycles. Completed instances store their
        /// data fields as plain dicts, including inherited fields. Static fields, methods
        /// and class identity stay in code. Reads return ordinary records for your constructor.
        /// Convert closures, buffers and native resources to data first. Incremental capture
        /// produces a consistent data graph; edits that conflict with values already read fail.
        /// Returns a session-owned awaitable operation; awaiting yields null after the host
        /// commits the write, or throws on failure. A claimed write survives removal of its UI.
        Kind::Persistent,
        Recorded,
        native(
            "reel::persistent::write",
            vec![required("key"), required("value")],
            Any,
            COMMAND
        )
    ));
    contracts.push(declare!(
        /// Delete the persistent record identified by a nonempty key.
        /// Returns a session-owned awaitable operation; awaiting yields null on success
        /// or throws on storage failure. It does not delete a story save slot.
        /// Host-claimed storage work is independent of the requesting UI's lifetime.
        Kind::Persistent,
        Recorded,
        native(
            "reel::persistent::delete",
            vec![required("key")],
            Any,
            COMMAND
        )
    ));
}

pub(super) fn register_media(contracts: &mut Vec<Binding>) {
    let audio = |symbol: &str, parameters| NativeContract {
        required_capabilities: vec!["reel.audio".into()],
        ..native(symbol, parameters, Any, COMMAND)
    };
    let ramp = || {
        vec![
            required("activity"),
            required("value"),
            optional("duration", Const::Int(0)),
        ]
    };
    contracts.push(declare!(
        /// Append an audio asset to a live audio activity's playback queue.
        /// Times are seconds. `start`/`end` select the queued interval; looping and
        /// loop bounds apply to that queued item. The existing activity retains its owner.
        /// Returns null after queue admission; a terminal or non-audio activity is rejected.
        Kind::Playback(PlaybackCall::Queue),
        Pure,
        NativeContract {
            result: BuiltinType::Null,
            ..audio(
                "reel::audio::queue",
                vec![
                    required("activity"),
                    required("source"),
                    optional("start", Const::Int(0)),
                    nullable("end"),
                    optional("looping", Const::Bool(false)),
                    optional("loop_start", Const::Int(0)),
                    nullable("loop_end"),
                ],
            )
        }
    ));
    contracts.push(declare!(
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
        /// A nonempty `continuous` slot opts music into seamless chapter handoff
        /// when source versions, queue, playback region and timing still match.
        /// Awaiting returns "Completed" or "Stopped". Failures and cancellation throw.
        Kind::AudioPlay,
        Pure,
        NativeContract {
            abi_version: 3,
            ..audio(
                "reel::audio::play",
                vec![
                    required("source"),
                    optional("looping", Const::Bool(false)),
                    optional("volume", Const::FloatBits(1_f64.to_bits())),
                    optional("group", Const::Utf8("effects".into())),
                    optional("pan", Const::Int(0)),
                    optional("fade_in", Const::Int(0)),
                    optional("start", Const::Int(0)),
                    nullable("end"),
                    optional("loop_start", Const::Int(0)),
                    nullable("loop_end"),
                    optional("paused", Const::Bool(false)),
                    optional("rate", Const::Int(1)),
                    optional("skip", Const::Utf8("keep".into())),
                    nullable("continuous"),
                    nullable("owner"),
                ],
            )
        }
    ));
    contracts.push(declare!(
        /// Set an activity's finite, nonnegative volume, optionally ramping over
        /// `duration` seconds. Returns the same activity without waiting for the ramp.
        Kind::Playback(PlaybackCall::Volume),
        Pure,
        audio("reel::audio::volume", ramp())
    ));
    contracts.push(declare!(
        /// Read the last accepted gain target for music, voice, effects, ui or master.
        /// Supply `value` to set a finite, nonnegative target and return null.
        /// With a value, `duration` specifies a nonnegative ramp time in seconds.
        Kind::AudioGroupVolume,
        Recorded,
        NativeContract {
            abi_version: 2,
            ..audio(
                "reel::audio::group_volume",
                vec![
                    required("group"),
                    nullable("value"),
                    optional("duration", Const::Int(0)),
                ],
            )
        }
    ));
    contracts.push(declare!(
        /// Temporarily multiply one playback's gain while `by` is active.
        /// Both playbacks must be audio and distinct. Gain is in 0..1.
        /// One voice can lower several tracks. Multiple owners multiply their
        /// gains on a track. Repeating a pair replaces only that pair's gain.
        /// Attack and release are seconds. Returns the target unchanged if
        /// either playback has ended. The layer expires with either playback.
        Kind::AudioDuck,
        Pure,
        audio(
            "reel::audio::duck",
            vec![
                required("activity"),
                required("by"),
                required("gain"),
                optional("attack", Const::Int(0)),
                optional("release", Const::Int(0)),
            ],
        )
    ));
    contracts.push(declare!(
        /// Set an activity's stereo pan in -1..1, optionally ramping over `duration`
        /// seconds. Returns the same activity without waiting for the ramp.
        Kind::Playback(PlaybackCall::Pan),
        Pure,
        audio("reel::audio::pan", ramp())
    ));
    contracts.push(declare!(
        /// Set audio or video speed in 0.25..4, changing pitch with speed. A rate
        /// of 2 consumes twice as much source content per output second.
        /// Changes apply immediately, even while paused. Video requires the default
        /// `duration` of 0. For audio, positive durations interpolate linearly in
        /// active playback seconds. Pausing freezes the ramp. Queued items share
        /// the transport rate. Returns the activity.
        Kind::Playback(PlaybackCall::Rate),
        Pure,
        audio("reel::audio::rate", ramp())
    ));
    contracts.push(declare!(
        /// Stop a media activity, fading out over `fade_out` seconds when requested.
        /// Returns the same activity immediately; await it to observe the terminal result.
        /// Stopping an already terminal activity preserves its recorded outcome.
        Kind::Playback(PlaybackCall::Stop),
        Pure,
        audio(
            "reel::audio::stop",
            vec![required("activity"), optional("fade_out", Const::Int(0))],
        )
    ));
    contracts.push(declare!(
        /// Await a media activity or position cue. Ordinary `await activity` uses this
        /// same binding. Playback yields "Completed" or "Stopped"; cues yield a bool.
        /// When the chapter depends on that result, await it in the chapter itself.
        /// A background observer does not add an event to the chapter's log.
        /// Repeated awaits preserve the result. Playback and position cues propagate
        /// failure/cancellation; startup cues settle false if startup did not occur.
        Kind::Playback(PlaybackCall::Await),
        Recorded,
        NativeContract {
            effects: WAIT_COMMAND,
            ..audio("reel::audio::await", vec![required("activity")])
        }
    ));
    contracts.push(declare!(
        /// Play a video node's source and return an awaitable media activity immediately.
        /// `rate` defaults to 1 and is in 0.25..4. Pitch follows speed. Call
        /// `playback.rate(value)` to change speed immediately, even while paused.
        /// Positions and segment bounds use source seconds at every speed.
        /// `start` and optional `end` are seconds; end must follow start. Volume is finite
        /// and nonnegative. `looping` repeats playback; `paused` prepares a paused transport.
        /// The activity updates the supplied video node. Its owner defaults to the current
        /// scope owner; owner retirement cancels playback. Awaiting returns "Completed" or
        /// "Stopped". Replay skips decoding completed movies. Supply `cover`
        /// to show a still before opening the target decoder, including when
        /// replacing a movie on a single-decoder device. A failed start keeps the still.
        Kind::VideoPlay,
        Pure,
        NativeContract {
            abi_version: 3,
            ..stage_command(
                "reel::video::play",
                vec![
                    required("node"),
                    optional("looping", Const::Bool(false)),
                    optional("volume", Const::Int(1)),
                    optional("start", Const::Int(0)),
                    nullable("end"),
                    optional("paused", Const::Bool(false)),
                    optional("rate", Const::Int(1)),
                    nullable("cover"),
                    nullable("owner"),
                ],
            )
        }
    ));

    let activity = || vec![required("activity")];
    let position = || vec![required("activity"), required("seconds")];
    contracts.push(declare!(
        /// Read the media transport's latest published position in seconds.
        /// The read participates in reactive dependency tracking. Terminal activities
        /// retain their final position; this does not wait for playback or a new frame.
        Kind::Playback(PlaybackCall::Position),
        Recorded,
        NativeContract {
            required_capabilities: vec!["reel.media".into()],
            ..native(
                "reel::playback::position",
                activity(),
                BuiltinType::Float,
                ALLOCATE
            )
        }
    ));
    contracts.push(declare!(
        /// Sample the latest audio block's absolute peak across channels in 0..1.
        /// Includes playback volume, ducking, fades and pan, before group and master gain.
        /// Returns zero before output, while paused or suspended, after playback ends,
        /// for video or on backends without metering. Read explicitly from an ordinary
        /// task. The sample has no reactive dependency and never schedules a frame.
        Kind::PlaybackLevel,
        Recorded,
        NativeContract {
            required_capabilities: vec!["reel.media".into()],
            ..native(
                "reel::playback::level",
                activity(),
                BuiltinType::Float,
                Effects(Effects::HOST)
            )
        }
    ));
    contracts.push(declare!(
        /// Seek a media activity to a finite, nonnegative position in seconds.
        /// Returns null after the transport accepts the command. Position cues are
        /// reevaluated against the updated transport cursor; terminal activities stay terminal.
        Kind::Playback(PlaybackCall::Seek),
        Pure,
        NativeContract {
            required_capabilities: vec!["reel.media".into()],
            ..native(
                "reel::playback::seek",
                position(),
                BuiltinType::Null,
                COMMAND
            )
        }
    ));
    contracts.push(declare!(
        /// Use `await playback.at(seconds)` to wait until playback reaches a position.
        /// Calling `at` alone creates a cue for later. Seconds must be finite and nonnegative.
        /// Awaiting returns true once the cursor reaches that position, or false if normal
        /// playback ends first. Source failure or cancellation throws even at the threshold.
        /// The cue belongs to the current scope owner and does not pause or stop playback.
        Kind::Playback(PlaybackCall::At),
        Pure,
        NativeContract {
            required_capabilities: vec!["reel.media".into()],
            ..native("reel::playback::at", position(), Any, COMMAND)
        }
    ));
    contracts.push(declare!(
        /// Use `await playback.started()` to wait for the mixer to accept audio startup.
        /// Creating the cue alone leaves the script running.
        /// Returns a MediaCue yielding true after preparation/mixer admission and
        /// accepted start. Paused preparation waits for resume. Before startup,
        /// stop, failure or owner retirement yield false; an established true latch
        /// survives later transport changes and logical save restoration.
        /// The cue uses the current owner and existing bounded media waits.
        /// Video and backends without startup observation report unsupported.
        Kind::Playback(PlaybackCall::Started),
        Pure,
        NativeContract {
            required_capabilities: vec!["reel.media".into()],
            ..native("reel::playback::started", activity(), Any, COMMAND)
        }
    ));
}

pub(super) fn register_reading(contracts: &mut Vec<Binding>) {
    contracts.push(declare!(
        /// Clear the session's accumulated read-content identities.
        Kind::Narrative(NarrativeCommand::ClearReadProgress),
        Forbidden,
        native(
            "reel::game::clear_read_progress",
            vec![],
            BuiltinType::Null,
            COMMAND,
        )
    ));
    contracts.push(declare!(
        /// Discard older history entries and retain up to the last `keep_last` lines
        /// within the reading's automatic history window. Retained IDs stay fixed.
        /// The default zero clears this context's history. Return the same Reading.
        Kind::Narrative(NarrativeCommand::ClearHistory),
        Pure,
        native(
            "reel::reading::clear_history",
            vec![required("reading"), optional("keep_last", Const::Int(0))],
            Any,
            COMMAND
        )
    ));
    contracts.push(declare!(
        /// Configure automatic dialogue advance. Null arguments preserve the current value
        /// or binding. `enabled` accepts bool; `delay` accepts nonnegative finite seconds.
        /// `condition` accepts bool or a bind/derive reference and resolves to auto_ready.
        /// False resets only the automatic countdown; reveal, manual input, skip and
        /// [next] continue normally. True replaces any previous condition binding.
        /// Once ready, wait the full delay after presentation. Bindings survive saves.
        /// Segmented speech advances only at `wait`.
        /// The condition belongs to this context; delay is shared across contexts.
        /// Return the same Reading.
        Kind::Narrative(NarrativeCommand::SetAuto),
        Pure,
        native(
            "reel::reading::set_auto",
            vec![
                required("reading"),
                nullable("enabled"),
                nullable("delay"),
                nullable("condition"),
            ],
            Any,
            COMMAND
        )
    ));
    contracts.push(declare!(
        /// Enable or disable dialogue skipping. `unread` permits unread content;
        /// `after_choices` keeps skipping after a choice. Both options default to false.
        /// Return the same Reading.
        Kind::Narrative(NarrativeCommand::SetSkip),
        Pure,
        native(
            "reel::reading::set_skip",
            vec![
                required("reading"),
                required("enabled"),
                optional("unread", Const::Bool(false)),
                optional("after_choices", Const::Bool(false)),
            ],
            Any,
            COMMAND
        )
    ));
}
