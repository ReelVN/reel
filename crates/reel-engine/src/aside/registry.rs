//! The one list of handler, replay, documentation and signature declarations.
use super::dispatch::{Kind, Route};
use aside_host::{NativeBinding, ReplayPolicy, ReplayPolicy::*};
use std::sync::OnceLock;

use super::stage::NodeProperty;
use aside_host::PropertySchema;
pub(super) use aside_host::{NativeContract, NativeParameter};
use aside_vm::bytecode::{BuiltinType, BuiltinType::Any, Const, Effects};

pub(super) const IMAGE_PREFIX: &[&str] = super::stage::appearance::ImageField::NAMES;

pub(super) type Binding = NativeBinding<Route>;

pub(super) fn command(
    invoke: Kind,
    replay: ReplayPolicy,
    contract: NativeContract,
    documentation: &'static str,
) -> Binding {
    Binding {
        invoke: Route::Native(invoke),
        replay,
        contract,
        documentation,
        source_signature: |contract| contract.external().signature.unwrap(),
    }
}

macro_rules! declare {
    ($(#[doc = $line:expr])+ $ty:ident::$variant:ident $(($arg:expr))?, $replay:expr, $contract:expr $(,)?) => {
        $crate::aside::registry::command($ty::$variant $(($arg))?, $replay, $contract, aside_host::doc_comments!($($line,)+))
    };
}
pub(super) use declare;

mod session;
mod presentation;
use presentation::*;
use session::*;
mod nodes;
pub(super) use nodes::{NODE_CONSTRUCTORS, is_node_constructor};

pub(super) const ALLOCATE: Effects = Effects(Effects::ALLOCATE);
pub(super) const HOST_WRITE: Effects = Effects(Effects::WRITE | Effects::HOST);
pub(super) const COMMAND: Effects = Effects(Effects::ALLOCATE | Effects::WRITE | Effects::HOST);
pub(super) const WAIT_COMMAND: Effects = Effects(COMMAND.0 | Effects::WAIT);

pub(super) fn native(
    symbol: impl Into<String>,
    parameters: Vec<NativeParameter>,
    result: BuiltinType,
    effects: Effects,
) -> NativeContract {
    NativeContract {
        symbol: symbol.into(),
        abi_version: 1,
        parameters,
        rest: None,
        result,
        effects,
        required_capabilities: Vec::new(),
        read_only_leaf: None,
    }
}

pub(super) fn stage_command(
    symbol: impl Into<String>,
    parameters: Vec<NativeParameter>,
) -> NativeContract {
    NativeContract {
        required_capabilities: vec!["reel.stage".into()],
        ..native(symbol, parameters, Any, COMMAND)
    }
}

pub(super) fn required(name: &str) -> NativeParameter {
    NativeParameter {
        name: name.into(),
        ty: Any,
        default: None,
    }
}

pub(super) fn optional(name: &str, default: Const) -> NativeParameter {
    NativeParameter {
        default: Some(default),
        ..required(name)
    }
}

pub(super) fn nullable(name: &str) -> NativeParameter {
    optional(name, Const::Null)
}

pub(super) fn typed(name: &str, ty: BuiltinType) -> NativeParameter {
    NativeParameter {
        ty,
        ..required(name)
    }
}

fn speech_playback_options() -> [NativeParameter; 3] {
    [
        NativeParameter {
            ty: BuiltinType::Bool,
            ..optional("wait", Const::Bool(true))
        },
        nullable("voice"),
        optional("voice_volume", Const::Int(1)),
    ]
}

fn speech_parameters(prefix: impl IntoIterator<Item = NativeParameter>) -> Vec<NativeParameter> {
    let reveal = NativeParameter {
        ty: BuiltinType::Bool,
        ..optional("reveal_skippable", Const::Bool(true))
    };
    prefix
        .into_iter()
        .chain([reveal])
        .chain(speech_playback_options())
        .chain([nullable("portrait"), nullable("id")])
        .collect()
}

fn session_contract(
    symbol: &str,
    abi_version: u32,
    parameters: Vec<NativeParameter>,
    result: BuiltinType,
    effects: Effects,
) -> NativeContract {
    NativeContract {
        abi_version,
        required_capabilities: capabilities(),
        ..native(symbol, parameters, result, effects)
    }
}

pub(super) fn bindings() -> &'static [Binding] {
    static BINDINGS: OnceLock<Vec<Binding>> = OnceLock::new();
    BINDINGS.get_or_init(build)
}

// Preserve declaration order for the editor. Only the borrowed lookup index is sorted.
pub(super) fn binding(symbol: &str) -> Option<&'static Binding> {
    static INDEX: OnceLock<Vec<&'static Binding>> = OnceLock::new();
    let index = INDEX.get_or_init(|| {
        let mut entries: Vec<_> = bindings().iter().collect();
        entries.sort_unstable_by_key(|b| &b.contract.symbol);
        entries
    });
    let id = index
        .binary_search_by_key(&symbol, |b| b.contract.symbol.as_str())
        .ok()?;
    Some(index[id])
}

fn build() -> Vec<Binding> {
    let mut contracts = Vec::new();
    contracts.push(declare!(
        /// Present one dialogue line on the main story task. `history` accepts true, false,
        /// or replacement text. With `wait: false`, return a speech handle immediately;
        /// call its `append` and `wait` methods to stage the line in segments.
        /// Reveal input completes visible text before advancing an armed wait.
        /// `voice` accepts a path, a {source, volume} track or up to eight simultaneous tracks.
        /// `voice_volume` defaults to 1. Fast-forward keeps paths without playing a skippable line.
        /// `id` selects a stable translation independently of code layout.
        /// `portrait` copies plain data to this history line.
        /// Playback uses the story task's current owner.
        Kind::Narrator,
        Pure,
        session_contract(
            "reel::narrator",
            3,
            speech_parameters([required("text"), optional("history", Const::Bool(true))]),
            Any,
            Effects::ALL,
        )
    ));
    contracts.push(declare!(
        /// Present an array of `{key, label}` options and wait on the main story task.
        /// Each key also serves as the explicit translation ID for its label.
        /// Return the selected string key. Render the options through `game.choice()`.
        Kind::Choose,
        Recorded,
        session_contract(
            "reel::choose",
            1,
            vec![typed("options", BuiltinType::Array)],
            BuiltinType::String,
            Effects::ALL,
        )
    ));
    register_window_and_input(&mut contracts);
    register_dialogue(&mut contracts);
    contracts.extend(nodes::bindings());
    register_game(&mut contracts);
    contracts.extend(nodes::factories());
    register_bindings(&mut contracts);
    register_storage(&mut contracts);
    register_media(&mut contracts);
    register_reading(&mut contracts);
    register_motion(&mut contracts);
    register_scopes(&mut contracts);
    register_timing(&mut contracts);
    register_tasks(&mut contracts);
    contracts.extend(super::stage::bindings().map(|b| b.map_handler(Route::Stage)));
    contracts.extend(super::stage::configure::bindings());
    contracts.extend(super::stage::text_input::bindings());
    register_text(&mut contracts);
    contracts.push(declare!(
        /// Start an emission batch and return its activity. Burst/rate/duration control
        /// births; lifetime, velocity, acceleration, size, opacity and spin control motion.
        /// A repeated emit adds a batch. Pause freezes it; stop clears it. Finite batches
        /// can finish; owner retirement cancels them. State and random sequence survive saves.
        /// `size_curve: Curve | null` multiplies the interpolated size at normalized age
        /// 0..1. Negative size multipliers clamp to zero. `opacity_curve: Curve | null`
        /// multiplies the linear fade from `opacity_start` to `opacity_end` at the same
        /// age and clamps the result to 0..1. Set both endpoints to 1 to use the curve
        /// directly. Omit either curve to keep that channel's linear interpolation.
        /// `angle` and `angle_spread` set the
        /// initial rotation in degrees. `radial_speed` and `radial_spread` add a uniformly
        /// sampled speed to Cartesian velocity; `direction` and `direction_spread`
        /// choose its direction in degrees (0 points right; 180 spread covers the circle).
        /// Spreads are symmetric half-ranges. `damping` is nonnegative linear drag per
        /// second, integrated with acceleration. `prewarm` advances emission before
        /// the first frame; duration still specifies future emission time after the call.
        /// Prewarming samples only living births and does not replay elapsed frames.
        Kind::Emit,
        Pure,
        NativeContract {
            abi_version: 2,
            ..stage_command("reel::emit", super::particles::emission_parameters())
        }
    ));
    contracts.extend(aside_std::native_bindings().map(|b| b.map_handler(Route::Standard)));
    contracts.extend(super::masks::bindings());
    contracts.extend(super::effects::bindings());
    contracts.push(declare!(
        /// Create a two-color linear gradient. Colors use #rrggbb or #rrggbbaa.
        /// Angle is clockwise: 0 points up and 180 points down.
        /// Assign to `text_gradient` (with `space: "bounds"` or `"glyph"`) or to
        /// `background` (requires `space: "bounds"`). For text, the paint follows
        /// the paragraph's writing_mode and explicit rich-text colors override it.
        ///
        /// ```aside
        /// fn main() {
        ///     stage.replace(column(
        ///         background: linear_gradient("#1a2433", "#0b0f18", angle: 180),
        ///     ) {
        ///         text("Morning", text_gradient: linear_gradient("#ffffff", "#999999"));
        ///     });
        /// }
        /// ```
        Kind::LinearGradient,
        Pure,
        super::gradients::contract()
    ));
    contracts.push(declare!(
        /// Create an immutable outer box shadow for a stage node.
        /// `x` and `y` offset the shadow in logical pixels. `blur` is the nonnegative
        /// blur radius in logical pixels. `color` uses #rrggbb or #rrggbbaa (defaults
        /// to `#00000066`). `spread` expands or contracts the shadow rectangle before
        /// blurring. Assign to `box_shadow` on any stage node.
        ///
        /// ```aside
        /// fn main() {
        ///     stage.replace(column(
        ///         padding: (12, 20),
        ///         background: "#1c2230",
        ///         corner_radius: 12,
        ///         box_shadow: box_shadow(y: 6, blur: 18, color: "#00000080"),
        ///     ) {
        ///         text("Card");
        ///     });
        /// }
        /// ```
        Kind::BoxShadow,
        Pure,
        super::box_shadow::contract()
    ));
    contracts.extend(super::pages::bindings());
    contracts.push(declare!(
        /// Run a named chapter with a private copy of plain data (including plain-data
        /// class instances). Use a local name in the caller's module or qualify it as
        /// `"module::chapter"`. A configured context adds a second chapter argument.
        /// Setup and the chapter receive the same observable state. Pass it directly
        /// to views. Calling `model(state)` creates an independent copy.
        /// Inherits `game_id` and `story_ver` from `story.configure` when omitted.
        /// The caller can catch errors from setup or the chapter.
        /// Bump `story_ver` when calculations change.
        Kind::StoryPlay,
        Forbidden,
        native(
            "reel::story::play",
            vec![
                typed("chapter_id", BuiltinType::String),
                required("state"),
                nullable("story_ver"),
                nullable("game_id")
            ],
            Any,
            WAIT_COMMAND
        )
    ));
    contracts.push(declare!(
        /// Configure default story identity, optional live `context(state)` builder,
        /// and optional `resume(result)` handler for saves loaded outside an active
        /// chapter (such as from a title screen). Setup may await persistent reads.
        /// Keep presentation waits, persistent writes and global settings changes
        /// such as window configuration out of setup during a load.
        Kind::StoryConfigure,
        Forbidden,
        native(
            "reel::story::configure",
            vec![
                nullable("game_id"),
                optional("story_ver", Const::Int(1)),
                nullable("context"),
                nullable("resume")
            ],
            BuiltinType::Null,
            HOST_WRITE
        )
    ));
    contracts.push(declare!(
        /// Run a custom interaction once. On load, skip the callback and replay its
        /// plain result or thrown value. Both paths deliver a copy. Assign the
        /// result outside the callback, e.g. `state.score = story.record("quiz", || quiz.run());`.
        /// Dialogue, choices and directly awaited playback already support replay.
        /// Outside a chapter, run the same scoped callback without recording.
        Kind::StoryRecord,
        Recorded,
        native(
            "reel::story::record",
            vec![typed("key", BuiltinType::String), required("run")],
            Any,
            WAIT_COMMAND
        )
    ));
    contracts.push(declare!(
        /// Give the next decision or recorded operation a stable author identifier.
        Kind::StorySite,
        Pure,
        native(
            "reel::story::site",
            vec![typed("id", BuiltinType::String)],
            BuiltinType::Null,
            HOST_WRITE
        )
    ));
    contracts.push(declare!(
        /// Allow or prevent saving the current chapter at its next reading boundary.
        Kind::AllowSave,
        Pure,
        native(
            "reel::story::allow_save",
            vec![typed("enabled", BuiltinType::Bool)],
            BuiltinType::Null,
            HOST_WRITE
        )
    ));
    contracts.push(declare!(
        /// Allow or prevent returning to an earlier reading in the current chapter.
        Kind::AllowRollback,
        Pure,
        native(
            "reel::story::allow_rollback",
            vec![typed("enabled", BuiltinType::Bool)],
            BuiltinType::Null,
            HOST_WRITE
        )
    ));
    contracts.extend(super::stage::scrollbar::bindings());
    contracts.push(declare!(
        /// Create immutable, shareable interaction appearance for common stage nodes.
        /// Each argument is a dict of visual properties, copied and validated once.
        /// Precedence is base, highlight, hover, focus_visible, pressed, disabled, then scope
        /// overrides. Unspecified properties retain the node's ordinary values.
        /// Selection preserves bindings, node identity, focus and ongoing presses.
        ///
        /// Supported properties: opacity, invert, color, text_gradient, background,
        /// border_width, border_color, corner_radius, rotation, scale_x, scale_y,
        /// anchor_x, anchor_y, text_outline, text_outline_color, text_shadow_x,
        /// text_shadow_y and text_shadow_color. Values are literal property values;
        /// bindings belong on the node. Null clears nullable paint properties.
        /// Use `highlight` to share paint between hover and navigation focus.
        ///
        /// ```aside
        /// fn main() {
        ///     let look = appearance(base: {background: "#304060", corner_radius: 6},
        ///         hover: {background: "#506080"}, pressed: {background: "#203040"},
        ///         focus_visible: {border_width: 2, border_color: "#ffffff"},
        ///         disabled: {opacity: 0.4});
        ///     stage.replace(button("Continue", decorated: false, padding: 12,
        ///         appearance: look));
        /// }
        /// ```
        Kind::InteractionAppearance,
        Pure,
        super::stage::interaction_appearance::contract()
    ));
    contracts.push(declare!(
        /// Select an image source and optional atlas region from a stage control's state.
        /// Pass the result as image source. A state accepts an asset path, image bytes,
        /// or `{source, source_rect}`. Use `highlight` for shared hover and navigation
        /// focus artwork. Disabled, pressed, focus_visible and hover overrides take
        /// precedence, in that order. A state can also be a crop tuple on the base
        /// image. Omit source_rect to use the image's crop.
        /// Only the selected state requests an image.
        Kind::ImageSkin,
        Pure,
        super::stage::image_skin::contract()
    ));
    contracts
}

pub(super) fn capabilities() -> Vec<String> {
    vec![
        "reel.session".into(),
        "reel.stage".into(),
        "reel.audio".into(),
        "reel.media".into(),
        "reel.assets".into(),
    ]
}
