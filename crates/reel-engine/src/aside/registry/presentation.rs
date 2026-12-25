//! Motion, scopes, tasks and text operations.
use super::*;
use crate::aside::{
    activity::{
        self, Command as ActivityCommand, Request, Start,
        action::{Constructor, motion::Operation as Motion},
    },
    results::Command as ResultCommand,
    scopes::ScopeExit,
    stage,
};

fn stage_wait(symbol: &str, parameters: Vec<NativeParameter>) -> NativeContract {
    NativeContract {
        effects: WAIT_COMMAND,
        ..stage_command(symbol, parameters)
    }
}

pub(super) fn register_motion(contracts: &mut Vec<Binding>) {
    let duration = || optional("duration", Const::FloatBits(0.3_f64.to_bits()));
    let easing = || optional("easing", Const::Utf8("linear".into()));
    let prefixes = stage::animation_prefixes();
    let properties = NodeProperty::PROPERTIES
        .iter()
        .chain(prefixes.into_iter().flat_map(|(_, fields)| fields));
    let mut tween = vec![required("target"), duration(), easing()];
    tween.extend(
        properties
            .filter(|p| p.animatable)
            .map(|p| nullable(p.name)),
    );
    tween.push(nullable("from"));
    contracts.push(declare!(
        /// Describe numeric changes on a stage node. `duration` is nonnegative seconds;
        /// `from` can supply starting values. Omitted properties remain unchanged.
        /// Easing accepts a named curve or `std::math::curve` value. `run` starts the action.
        Kind::ActionConstruct(Constructor::Tween),
        Pure,
        NativeContract {
            abi_version: 4,
            ..stage_command("reel::tween", tween)
        }
    ));
    contracts.push(declare!(
        /// Bake a displacement field once in row-major order. The sampler receives
        /// normalized coordinates between 0 and 1, including both edges, and returns
        /// a pair of signed offsets in units of width and height. Use 1..32 cells
        /// per axis. Reuse this array across poses, characters and animation frames.
        ///
        /// ```aside
        /// fn main() {
        ///     let pose = model({sway: 0.0});
        ///     let sway = warp_field(3, 4, |u, v| (v * v * 0.04, 0));
        ///     let hair = image("hair.png", warp: (3, 4, {sway}, pose));
        ///     stage.replace(hair);
        ///     motion(pose, {sway: 0.8}, easing: "spring_out").run(owner: hair);
        /// }
        /// ```
        Kind::WarpField,
        Pure,
        stage_command(
            "reel::warp_field",
            vec![required("columns"), required("rows"), required("sample")],
        )
    ));
    contracts.push(declare!(
        /// Animate named numeric fields of a model dict or animatable node properties.
        /// Only the fields in `to` are claimed. Omitted starts use their values at activation.
        /// Use a pose with at most 64 fields, names of at most 64 bytes and up to 16
        /// endpoints per action. Easing follows tween, including "spring_out" for
        /// damped overshoot and "step_end" for a held value. Keep overshoot within
        /// the target's accepted range. Run with the owning node to retire the motion with it.
        ///
        /// ```aside
        /// fn main() {
        ///     let pose = model({lean: 0.0, breath: 0.0});
        ///     let actor = stack(x: bind(pose.lean));
        ///     stage.replace(actor);
        ///     motion(pose, {lean: 8}, duration: 0.4, easing: "spring_out").run(owner: actor);
        /// }
        /// ```
        Kind::ActionConstruct(Constructor::Motion(Motion::To)),
        Pure,
        stage_command(
            "reel::motion",
            vec![
                required("target"),
                required("to"),
                duration(),
                easing(),
                nullable("from"),
            ],
        )
    ));
    contracts.push(declare!(
        /// Blend live numeric fields into a separate output model. Each field of
        /// the layer selects a matching field in the base and target models.
        /// Weight is a number or a bound property, clamped to 0..1. Normally the
        /// result moves from base to layer. With additive enabled, add the weighted
        /// layer to the base. Both source actions keep their own time.
        /// Run this continuous action with an owner. Stop it to release its fields.
        ///
        /// ```aside
        /// fn main() {
        ///     let idle = model({turn: 0.1});
        ///     let glance = model({turn: -0.7});
        ///     let pose = model({turn: 0.0, amount: 0.0});
        ///     let actor = stack(rotation: bind(pose.turn));
        ///     stage.replace(actor);
        ///     blend_pose(pose, idle, glance, bind(pose.amount)).run(owner: actor);
        ///     motion(pose, {amount: 1}, duration: 0.25).run(owner: actor);
        /// }
        /// ```
        Kind::ActionConstruct(Constructor::Motion(Motion::Blend)),
        Pure,
        stage_command(
            "reel::blend_pose",
            vec![
                required("target"),
                required("base"),
                required("layer"),
                required("weight"),
                optional("additive", Const::Bool(false)),
            ],
        )
    ));
    contracts.push(declare!(
        /// Follow numeric inputs with a damped spring after keyframes and pose
        /// blending. Each named destination starts at its current value at rest.
        /// Supply constants or bind properties. Frequency is in Hz (0.01..60).
        /// Damping is a ratio (0.01..1), where 1 gives critical damping.
        /// Allow room for overshoot. Avoid feedback loops between drivers.
        /// This continuous action sleeps at rest. Use stop or remove its owner.
        ///
        /// ```aside
        /// fn main() {
        ///     let pose = model({turn: 0.0, fringe: 0.0});
        ///     let actor = stack(x: bind(pose.turn)) {
        ///         image("fringe.png", x: bind(pose.fringe));
        ///     };
        ///     stage.replace(actor);
        ///     spring(pose, {fringe: bind(pose.turn)}, frequency: 3, damping: 0.6)
        ///         .run(owner: actor);
        ///     motion(pose, {turn: 6}, duration: 0.2).run(owner: actor);
        /// }
        /// ```
        Kind::ActionConstruct(Constructor::Motion(Motion::Spring)),
        Pure,
        stage_command(
            "reel::spring",
            vec![
                required("target"),
                required("follow"),
                optional("frequency", Const::FloatBits(3.0_f64.to_bits())),
                optional("damping", Const::FloatBits(0.65_f64.to_bits())),
            ],
        )
    ));
    contracts.push(declare!(
        /// Create a reusable timeline from (seconds, values) pairs. Start at zero,
        /// use strictly increasing times and include the same numeric fields at every key.
        /// A third tuple element overrides the easing for the segment entering that key.
        /// Supply at least two keys and up to 16 fields per key. A clip holds up to
        /// 256 field values in total, so one field allows 256 keys and two allow 128.
        /// Combine tracks with parallel and loop clips with repeat. The starting key is reapplied
        /// on every iteration. The input array may be reused after construction.
        ///
        /// ```aside
        /// fn main() {
        ///     let pose = model({breath: 0.0});
        ///     let body = stack(y: bind(pose.breath));
        ///     stage.replace(body);
        ///     let idle = keyframes(pose, [
        ///         (0, {breath: 0}), (1.8, {breath: -2}), (4, {breath: 0})
        ///     ], easing: "sine_in_out");
        ///     repeat(idle, times: 2).run(owner: body);
        /// }
        /// ```
        Kind::ActionConstruct(Constructor::Motion(Motion::Keyframes)),
        Pure,
        stage_command(
            "reel::keyframes",
            vec![required("target"), required("frames"), easing()],
        )
    ));
    contracts.push(declare!(
        /// Show a temporary page under `parent` and return the value passed to
        /// `page.finish(value)`. Call `stage.show` directly, without `await`.
        /// The builder receives a Scope and returns one unattached node. Reel
        /// attaches it to the parent and waits for the page to finish. Use the
        /// node's ordinary input properties to decide whether the page is modal.
        /// Finishing removes the page and retires its scoped work. Removing the
        /// parent cancels the scope. Builder errors propagate to the caller.
        /// To focus a control or run an entrance animation after mounting, use
        /// `page.add(parent, node)` inside `scope`, then call `page.wait()` when ready.
        ///
        /// ```aside
        /// fn main() {
        ///     let root = stack();
        ///     stage.replace(root);
        ///     let choice = stage.show(root, |page| {
        ///         button("Continue", on_click: || page.finish("next"))
        ///     });
        ///     if choice == "next" { root.add(text("Chapter two")); }
        /// }
        /// ```
        Kind::Scope,
        Pure,
        stage_wait(
            "reel::stage::show",
            vec![required("parent"), required("build")],
        )
    ));
    contracts.push(declare!(
        /// Retain the accepted drawing of target, call change in the current task, then
        /// blend into the newly presented drawing. A null target captures the full stage
        /// including popups. A mounted body node scopes the transition to its presentation
        /// layer; target a popup directly to transition it independently. Cursor nodes are
        /// excluded as targets.
        /// Duration, easing and masks control the blend. The call waits for final frame
        /// acceptance and returns the original value returned by `change`.
        /// `skip: "finish"` lets fast-forward in the current reading context finish
        /// the blend early. `change` still runs once and the final drawing must be accepted.
        /// `skip: "keep"` preserves the authored blend timing.
        /// A string mask reveals the new drawing through the image's grayscale ranks as
        /// progress advances. A Mask expression supplies coverage directly; compose it
        /// with mask.param("progress") when its coverage should change during the blend.
        /// Retained drawing owns resources independently of retired script nodes.
        Kind::Transition,
        LiveOnly,
        NativeContract {
            abi_version: 2,
            ..stage_wait(
                "reel::stage::transition",
                vec![
                    required("change"),
                    nullable("target"),
                    duration(),
                    easing(),
                    nullable("mask"),
                    optional("mask_softness", Const::FloatBits(0.06_f64.to_bits())),
                    optional("mask_invert", Const::Bool(false)),
                    optional("mask_x", Const::Int(0)),
                    optional("mask_y", Const::Int(0)),
                    nullable("owner"),
                    optional("skip", Const::Utf8("keep".into())),
                ],
            )
        }
    ));
}

pub(super) fn register_scopes(contracts: &mut Vec<Binding>) {
    contracts.push(declare!(
        /// Run `body(scope)` in the current task and return its result. Work created
        /// inside inherits the scope. Leaving the body retires its unfinished activities,
        /// tasks, owned nodes and overrides. `owner` optionally anchors it to a stage node.
        /// Use `stage.show` for a temporary page that waits for input as soon as it
        /// appears. Use `scope` to mount several nodes separately or start work
        /// after mounting.
        Kind::Scope,
        Pure,
        stage_wait("reel::scope", vec![required("body"), nullable("owner")],)
    ));
    contracts.push(declare!(
        /// Run a story page in its own reading context using an ordinary Scope.
        /// The body may accept that Scope and finish it with an event result.
        /// Dialogue, choices, history, auto, skip, pause and auto conditions belong
        /// to the context. Exiting releases them and restores the parent's original
        /// objects. Delay, settings and read progress remain shared. Ordinary scopes
        /// inherit the current context. Only the main story task may enter reading.
        ///
        /// ```aside
        /// fn main() {
        ///     let parent = game.reading();
        ///     let destination = reading(body: |page| {
        ///         game.reading().set_auto(condition: false).pause(false);
        ///         narrator("A page with its own dialogue and history.");
        ///         page.finish("title");
        ///     });
        ///     if destination != "title" || game.reading() != parent {
        ///         throw "reading page did not restore its parent";
        ///     }
        /// }
        /// ```
        Kind::Scope,
        Pure,
        stage_wait("reel::reading", vec![required("body"), nullable("owner")],)
    ));
    contracts.push(declare!(
        /// Start a zero-argument task owned by this scope. Its result is awaitable.
        Kind::Result(ResultCommand::ScopeSpawn),
        Pure,
        stage_command(
            "reel::scope::spawn",
            vec![required("scope"), required("work")],
        )
    ));
    contracts.push(declare!(
        /// Insert a node under parent at the optional child index and own its lifetime
        /// through this scope. Scope retirement removes the node.
        Kind::ScopeAdd,
        Pure,
        stage_command(
            "reel::scope::add",
            vec![
                required("scope"),
                required("parent"),
                required("node"),
                nullable("index"),
            ],
        )
    ));
    contracts.push(declare!(
        /// Temporarily override named properties on a node. Return a removable override
        /// token; scope retirement restores the preceding effective values and bindings.
        Kind::ScopeOverride,
        Pure,
        stage_command(
            "reel::scope::override",
            vec![required("scope"), required("node"), required("properties")],
        )
    ));
    contracts.push(declare!(
        /// Request scope retirement. The first request returns true. Repeated requests
        /// and calls through an extracted bound method after retirement return false.
        /// The scope handle retires on exit. Cancellation revokes its native region,
        /// nested scopes and owned work, then raises ScopeCancelled outside scope.
        /// The body can cancel itself; its current native response completes first.
        ///
        /// ```aside
        /// fn main() {
        ///     let mut cancel = null;
        ///     try {
        ///         scope(body: |s| { cancel = s.cancel; cancel(); });
        ///     } catch error {
        ///         if error != "ScopeCancelled" { throw; }
        ///     }
        ///     if cancel() { throw "scope remained live"; }
        /// }
        /// ```
        Kind::ExitScope(ScopeExit::Cancel),
        Pure,
        stage_command("reel::scope::cancel", vec![required("scope")],)
    ));
    contracts.push(declare!(
        /// Call `s.wait()` directly in the current scope body to wait for a callback
        /// to call `s.finish(value)` or `s.cancel()`. The enclosing `scope` call
        /// receives the value or raises `ScopeCancelled`. The body never resumes.
        Kind::ScopeWait,
        LiveOnly,
        stage_wait("reel::scope::wait", vec![required("scope")])
    ));
    contracts.push(declare!(
        /// End this scope and return `value` from its original call. The first finish
        /// or cancel request returns true. Later requests return false. This call
        /// responds before the body, nested scopes and owned work are retired.
        /// Remaining body statements and finally blocks are skipped. Await saves
        /// and exit animations before finishing, or perform them after scope returns.
        /// Extracted bound methods return false after retirement.
        ///
        /// ```aside
        /// fn main() {
        ///     let result = scope(body: |s| {
        ///         s.spawn(|| s.finish("continue"));
        ///         s.wait();
        ///     });
        ///     if result != "continue" { throw "scope result"; }
        /// }
        /// ```
        Kind::ExitScope(ScopeExit::Finish),
        Pure,
        stage_command(
            "reel::scope::finish",
            vec![required("scope"), nullable("value")],
        )
    ));
    contracts.push(declare!(
        /// Remove this override token and restore the preceding effective properties.
        Kind::OverrideRemove,
        Pure,
        stage_command("reel::override::remove", vec![required("token")],)
    ));
    contracts.push(declare!(
        /// Add a temporary x/y offset to a node while retaining its base position.
        /// Return an override token controlled by the scope.
        Kind::ScopeOffset,
        Pure,
        stage_command(
            "reel::scope::offset",
            vec![
                required("scope"),
                required("node"),
                optional("x", Const::Int(0)),
                optional("y", Const::Int(0)),
            ],
        )
    ));
}

pub(super) fn register_timing(contracts: &mut Vec<Binding>) {
    let playback = |name| {
        vec![
            required(name),
            nullable("owner"),
            optional("paused", Const::Bool(false)),
            optional("skip", Const::Utf8("keep".into())),
        ]
    };
    contracts.push(declare!(
        /// Describe a wait of nonnegative seconds. Compose it with `sequence` or
        /// `parallel`, then start it with `run`.
        Kind::ActionConstruct(Constructor::Delay),
        Pure,
        stage_command("reel::delay", vec![required("seconds")])
    ));
    contracts.push(declare!(
        /// Start a timed activity. Use `await wait(seconds)` to wait for it.
        /// Owner, paused state, and fast-forward policy behave as in `Action.run`.
        /// Use `delay` when composing an action with `sequence` or `parallel`.
        Kind::Activity(Request::Start(Start::Wait)),
        Pure,
        stage_command("reel::wait", playback("seconds"))
    ));
    contracts.push(declare!(
        /// Start a periodic activity with observable integer ticks and elapsed seconds.
        /// Publish the latest complete interval when time advances. Pause freezes time;
        /// stop settles the activity. A clock has no finite endpoint for `finish`.
        Kind::Activity(Request::Start(Start::Clock)),
        Pure,
        stage_command(
            "reel::clock",
            vec![
                optional("interval", Const::Int(1)),
                nullable("owner"),
                optional("paused", Const::Bool(false)),
            ],
        )
    ));
    contracts.push(declare!(
        /// Start an action and return its awaitable activity. `paused` starts with its
        /// clock frozen. Default ownership follows the active scope, then the current
        /// task owner. `skip: "finish"` allows fast-forward in the current reading
        /// context to finish a running, finite activity; `"keep"` preserves its timing.
        /// Await returns Completed or Stopped; retirement cancels the activity.
        Kind::Activity(Request::Start(Start::Run)),
        Pure,
        stage_command("reel::action::run", playback("action"))
    ));
    contracts.push(declare!(
        /// Wait for the activity's terminal result. Multiple consumers share the result;
        /// cancelling a consumer removes its wait without stopping the producer.
        Kind::Activity(Request::Control(ActivityCommand::Await)),
        LiveOnly,
        stage_wait("reel::activity::await", vec![required("activity")],)
    ));
    contracts.push(declare!(
        /// Wait for this clock to advance beyond its current complete interval and
        /// return its total integer ticks. Ordinary calls suspend the current task;
        /// no separate awaitable or condition is allocated per tick. Each consumer
        /// waits independently. Missed intervals are combined in the returned count.
        /// Pause retains the wait; stopping or retiring the clock cancels it.
        Kind::ClockNext,
        LiveOnly,
        stage_wait("reel::clock::next", vec![required("clock")])
    ));
    contracts.push(declare!(
        /// Return (accepted frames, current logical seconds) for this session.
        /// Count fully prepared frames accepted while running, including frames
        /// with no presentation waiters. Reading this sample never requests a draw.
        /// Divide the change in count by the change in seconds to measure submission rate.
        Kind::Result(ResultCommand::FrameSample),
        Recorded,
        stage_command("reel::stage::frame_sample", vec![])
    ));
    contracts.push(declare!(
        /// Wait until an accepted frame includes current stage changes and prepared assets.
        /// Return an awaitable result owned by the supplied node or current owner.
        /// Other tasks and media continue while presentation is pending.
        Kind::Result(ResultCommand::Presented),
        LiveOnly,
        stage_command("reel::stage::presented", vec![nullable("owner")],)
    ));
    contracts.push(declare!(
        /// Request geometry from a newly accepted frame. Await returns the local layout
        /// width and height plus bounds and transform in the requested reference space.
        /// text_end is the lower endpoint of the caret after the complete text, as
        /// {x,y} in the same reference space. It follows wrapping, alignment, rich text
        /// and ruby, independently of reveal progress. Empty text and non-text nodes
        /// return null.
        /// text_caret provides the same caret's transformed {x,y,width,height} bounds,
        /// with its extent taken from the actual final line. Center an overlay at
        /// x + width / 2, y + height / 2 instead of estimating from font size.
        /// reveal_caret uses the same coordinates at the end of the revealed prefix.
        /// It follows the accepted frame's reveal boundary, ignoring fade opacity,
        /// and is null for an empty prefix or a non-text node.
        /// Unavailable geometry rejects with {code: GeometryUnavailable}; retirement cancels
        /// it. Saved pending requests wait for a fresh presentation after restore.
        Kind::Geometry,
        Recorded,
        stage_command(
            "reel::stage::geometry",
            vec![required("node"), nullable("relative_to"), nullable("owner")],
        )
    ));
    contracts.push(declare!(
        /// Wait for an accepted frame and show a descendant of this scroll viewport.
        /// Margins inset each scrolling axis in logical pixels. A target larger than
        /// the usable area aligns its start. The nearest scroll ancestor must be this viewport.
        /// Return null for an immediate move or an already visible target. A nonzero
        /// duration returns an Activity, owned by the viewport unless an owner is given.
        /// Newer offset writes take priority over the accepted request's captured offset.
        Kind::ScrollReveal,
        Pure,
        stage_wait(
            "reel::scroll::reveal_child",
            vec![
                required("viewport"),
                required("node"),
                optional("margin_start", Const::Int(0)),
                optional("margin_end", Const::Int(0)),
                optional("duration", Const::Int(0)),
                optional("easing", Const::Utf8("out".into())),
                nullable("owner"),
            ],
        )
    ));
}

pub(super) fn register_tasks(contracts: &mut Vec<Binding>) {
    contracts.push(declare!(
        /// Create a one-shot awaitable with observable `pending`. Resolve accepts any
        /// value; reject throws the supplied value; cancel throws Cancelled. The first
        /// settlement returns true, later attempts false. Owner retirement cancels it.
        Kind::Result(ResultCommand::Create),
        Pure,
        stage_command("reel::completion", vec![nullable("owner")])
    ));
    contracts.push(declare!(
        /// Locate a keyed virtual row, scroll it into view, then return its mounted node
        /// after presentation. Align accepts nearest, start, center or end. Removing the
        /// key, retiring the list, starting another request, or user scrolling/navigation
        /// that supersedes this target cancels the pending request. The result is owned by
        /// the list; cancelling one consumer's await does not cancel the producer.
        /// Positioning uses the owner's logical vertical axis, including container
        /// scaling. An unreachable target reports a source-located native error.
        Kind::ListScrollTo,
        Pure,
        stage_command(
            "reel::list::scroll_to",
            vec![
                required("list"),
                required("key"),
                optional("align", Const::Utf8("nearest".into())),
            ],
        )
    ));
    contracts.push(declare!(
        /// Wait for a completion or task result. Repeated awaits observe its terminal
        /// value or fault; cancellation of one consumer removes only that consumer's wait.
        Kind::Result(ResultCommand::Await),
        Pure,
        stage_wait("reel::completion::await", vec![required("result")],)
    ));
    contracts.push(declare!(
        /// Settle a pending completion with the supplied value, defaulting to null.
        /// Return true only for the first settlement. Values are returned without adoption.
        Kind::Result(ResultCommand::Resolve),
        Pure,
        stage_command(
            "reel::completion::resolve",
            vec![required("result"), nullable("value")],
        )
    ));
    contracts.push(declare!(
        /// Reject a pending completion with this error value. Await rethrows it while
        /// preserving the producer fault when available. Return true on first settlement.
        Kind::Result(ResultCommand::Reject),
        Pure,
        stage_command(
            "reel::completion::reject",
            vec![required("result"), required("error")],
        )
    ));
    contracts.push(declare!(
        /// Cancel a pending completion. Its waiters receive Cancelled. Return true only
        /// when this call settles the result.
        Kind::Result(ResultCommand::Cancel),
        Pure,
        stage_command("reel::completion::cancel", vec![required("result")],)
    ));
    contracts.push(declare!(
        /// Start a zero-argument callable as an owned task and return its awaitable result.
        /// It begins after the caller yields or returns. Background tasks can animate and
        /// handle input; main-story dialogue and choice remain on the main task.
        Kind::Result(ResultCommand::Spawn),
        Pure,
        stage_command("reel::spawn", vec![required("work"), nullable("owner")],)
    ));
    contracts.push(declare!(
        /// Request cancellation of this task. Return true for the first request.
        /// `pending` stays true until cleanup finishes. Cancellation retires owned work
        /// without executing script finally blocks.
        Kind::Result(ResultCommand::CancelTask),
        Pure,
        stage_command("reel::task::cancel", vec![required("task")])
    ));
    contracts.push(declare!(
        /// Describe repeated execution of an action. `times: null` repeats indefinitely;
        /// a nonnegative integer count finishes after that many iterations.
        Kind::ActionConstruct(Constructor::Repeat),
        Pure,
        stage_command("reel::repeat", vec![required("action"), nullable("times")],)
    ));
    contracts.push(declare!(
        /// Pause the activity at its current progress. Its owner and saved state remain
        /// active; `resume` continues from that progress. A pause issued by the current
        /// Root during logical restoration remains effective after resource adoption.
        Kind::Activity(Request::Control(ActivityCommand::Pause)),
        Pure,
        stage_command("reel::activity::pause", vec![required("activity")])
    ));
    contracts.push(declare!(
        /// Resume a paused activity from its saved progress. A resume issued by the
        /// current Root during logical restoration remains effective after adoption.
        Kind::Activity(Request::Control(ActivityCommand::Resume)),
        Pure,
        stage_command("reel::activity::resume", vec![required("activity")])
    ));
    contracts.push(declare!(
        /// Stop the activity at its current progress and settle its waiters as Stopped.
        Kind::Activity(Request::Control(ActivityCommand::Stop)),
        Pure,
        stage_command("reel::activity::stop", vec![required("activity")])
    ));
    contracts.push(declare!(
        /// Apply the finite activity's endpoint and settle it as Completed. Indefinite
        /// clocks, repetitions and continuous emissions have no endpoint.
        Kind::Activity(Request::Control(ActivityCommand::Finish)),
        Pure,
        stage_command("reel::activity::finish", vec![required("activity")])
    ));
    contracts.push(declare!(
        /// Describe actions played in argument order. The returned description can be
        /// started repeatedly; each run owns its execution state.
        Kind::ActionCompose(activity::action::Kind::Sequence),
        Pure,
        NativeContract {
            rest: Some("actions".into()),
            effects: Effects(Effects::ALLOCATE | Effects::HOST),
            ..stage_command("reel::sequence", vec![])
        }
    ));
    contracts.push(declare!(
        /// Describe actions played together, completing when all children complete.
        Kind::ActionCompose(activity::action::Kind::Parallel),
        Pure,
        NativeContract {
            rest: Some("actions".into()),
            effects: Effects(Effects::ALLOCATE | Effects::HOST),
            ..stage_command("reel::parallel", vec![])
        }
    ));
}

pub(super) fn register_text(contracts: &mut Vec<Binding>) {
    contracts.push(declare!(
        /// Write a line to the host's diagnostic console, when available.
        /// Use string interpolation to include values, such as `log(f"score={score}")`.
        Kind::Log,
        LiveOnly,
        native(
            "reel::log",
            vec![typed("text", BuiltinType::String)],
            BuiltinType::Null,
            Effects(Effects::HOST),
        )
    ));
    contracts.push(declare!(
        /// Parse immutable rich text. Style spans use `[b]`, `[i]`, `[u]`, `[s]`,
        /// `[em]`, `[size=24]`, `[font=Family]`, `[line_height=46]`,
        /// `[weight=400]` and `[color=#RRGGBB]`. Color also accepts `#RRGGBBAA`.
        /// Font spans select configured families. Weights range from 1 to 1000,
        /// and `[b]` selects 700. Line height is absolute, in logical units.
        /// Use `[ruby=annotation]base[/ruby]` for ruby and `[link=id]label[/link]`
        /// for links. Close nested spans in reverse order to restore the enclosing style.
        /// `[speed=30]` sets the reveal rate in graphemes per second.
        /// `[speed=2x]` scales the configured rate. `[pause=0.5]` waits in seconds.
        /// `[next]` advances dialogue after reveal when every line in the group uses it.
        /// Write `[[` for a literal open bracket. Use `rich_escape` for dynamic
        /// plain text inside markup. Parse errors report their
        /// UTF-8 byte offset; plain and parsed text use the same dialogue/layout pipeline.
        Kind::Rich,
        Pure,
        native("reel::rich", vec![required("markup")], Any, ALLOCATE,)
    ));
    contracts.push(declare!(
        /// Escape plain text for literal insertion into rich markup.
        Kind::RichEscape,
        Pure,
        native(
            "reel::rich_escape",
            vec![required("text")],
            BuiltinType::String,
            ALLOCATE,
        )
    ));
    contracts.push(declare!(
        /// Join two strings or rich text values in order. Strings are inserted
        /// literally, while rich values retain their markup and reveal cues.
        Kind::Rich,
        Pure,
        native(
            "reel::rich_concat",
            vec![required("left"), required("right")],
            Any,
            ALLOCATE,
        )
    ));
    contracts.push(declare!(
        /// Translate literal source text with an adjacent static locale dict.
        /// Interpolated source holes execute once in source order; translated
        /// holes refer to those values and never execute another expression.
        /// Use bracketed string keys for tags such as ["zh-CN"].
        /// The compiler extracts catalogs and supplies the internal lookup key.
        /// Literal templates can use explicit Fluent params; interpolated strings
        /// supply their own parameters and use normal Aside text conversion.
        /// Interpolated values use Fluent's bidirectional text isolation.
        /// An explicit locale selects its loaded catalog; otherwise use the current
        /// observable locale. Missing translations use the supplied source text.
        Kind::Localization,
        Pure,
        native(
            "reel::tr",
            vec![
                required("source"),
                nullable("translations"),
                nullable("params"),
                nullable("locale"),
            ],
            BuiltinType::String,
            ALLOCATE,
        )
    ));
    contracts.push(declare!(
        /// Preload and retain a locale's indexed catalogs, including its available base locale.
        /// An explicit source loads one custom Fluent asset for that locale instead.
        /// Wait for complete parsing; failures or task cancellation preserve installed catalogs.
        Kind::Localization,
        Forbidden,
        native(
            "reel::localization::load",
            vec![required("locale"), nullable("source")],
            BuiltinType::Null,
            Effects::ALL,
        )
    ));
    contracts.push(declare!(
        /// Load the indexed locale and its available base before selecting it atomically.
        /// Missing catalogs use source text. Failures or task cancellation preserve the
        /// current language; a newer selection supersedes an older pending call.
        /// Superseded calls finish with null and do not publish their selection.
        /// Retain only current/base automatic catalogs and explicitly preloaded catalogs.
        Kind::Localization,
        Forbidden,
        native(
            "reel::localization::set_locale",
            vec![required("locale")],
            BuiltinType::Null,
            Effects::ALL,
        )
    ));
    contracts.push(declare!(
        /// Read the current observable locale identifier.
        Kind::Localization,
        Pure,
        native(
            "reel::localization::locale",
            vec![],
            BuiltinType::String,
            ALLOCATE,
        )
    ));
}
