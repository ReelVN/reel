//! Resolve package-local native IDs against the trusted Reel dispatch table.
use super::super::{pages, registry, source, stage};
use aside_host::NativeContract;
use aside_vm::bytecode::VerifiedProgram;
use std::collections::HashMap;

#[derive(Clone, Copy)]
pub(in crate::aside) enum Route {
    Native(Kind, &'static NativeContract),
    Configure(&'static stage::configure::Schema),
    Unregistered,
}

#[derive(Clone, Copy)]
pub(in crate::aside) enum Kind {
    RunFlow,
    Scrollbar,
    ScrollbarOffset,
    Pages,
    GameStart,
    Capture,
    Transition,
    InputHints,
    Window,
    AssetRead,
    AssetPrefetch,
    SaveAvailability,
    HistorySave,
    Save,
    Persistent,
    GameExit,
    LinearGradient,
    InteractionAppearance,
    ImageSkin,
    Texture,
    TextureSampling,
    Effect,
    FragmentSampling,
    Mask,
    Rich,
    RichEscape,
    Log,
    Localization,
    Media,
    Narrative,
    View,
    When,
    EvaluateWhen,
    Result,
    ListScrollTo,
    Geometry,
    ScrollReveal,
    List,
    LayeredImage,
    Derive,
    Model,
    GameConfigure,
    ActionCompose,
    Scope,
    ScopeCancel,
    ScopeFinish,
    ScopeWait,
    ScopeOverride,
    ScopeOffset,
    ScopePrefetch,
    OverrideRemove,
    ScopeAdd,
    ActionStart,
    ActionConstruct,
    WarpField,
    Emit,
    ClockNext,
    ActivityControl,
    Character,
    CharacterSpeak,
    Speech,
    Unbind,
    Say,
    HistoryRecord,
    ReplayVoice,
    Narrator,
    StageTree,
    InputRead,
    Choose,
    TextInput,
    StageConstruct,
    PlaybackPosition,
}

pub(in crate::aside) fn resolve(program: &VerifiedProgram) -> Box<[Route]> {
    let contracts: HashMap<_, _> = source::contracts()
        .iter()
        .map(|contract| (contract.symbol.as_str(), contract))
        .collect();
    let package = program.package();
    package
        .natives
        .iter()
        .map(|native| {
            let symbol = package.symbols[native.symbol.index()].as_str();
            match contracts
                .get(symbol)
                .and_then(|&contract| classify(symbol).map(|kind| (kind, contract)))
            {
                Some((kind, contract)) => Route::Native(kind, contract),
                None => {
                    stage::configure::schema(symbol).map_or(Route::Unregistered, Route::Configure)
                }
            }
        })
        .collect()
}

fn classify(symbol: &str) -> Option<Kind> {
    use Kind::*;
    Some(match symbol {
        "reel::playback::position" => PlaybackPosition,
        "reel::run_flow" => RunFlow,
        "reel::scrollbar" => Scrollbar,
        "reel::scrollbar::scroll_by" | "reel::scrollbar::scroll_to" => ScrollbarOffset,
        "reel::page_stack" | "reel::tab_bar" => Pages,
        name if pages::is_stack_operation(name) => Pages,
        "reel::tab_bar::observe_label" => Pages,
        "reel::game::start" => GameStart,
        "reel::stage::capture" => Capture,
        "reel::stage::transition" => Transition,
        "reel::stage::input" => InputHints,
        "reel::window::info"
        | "reel::window::configure"
        | "reel::stage::pointer"
        | "reel::stage::move_pointer"
        | "reel::stage::focus" => Window,
        "reel::assets::read" => AssetRead,
        "reel::assets::prefetch" => AssetPrefetch,
        "reel::saves::can_capture" => SaveAvailability,
        "reel::saves::can_jump" | "reel::saves::jump" | "reel::saves::track_history" => HistorySave,
        "reel::saves::save"
        | "reel::saves::load"
        | "reel::saves::copy"
        | "reel::saves::delete"
        | "reel::saves::list"
        | "reel::saves::thumbnail" => Save,
        "reel::persistent::read" | "reel::persistent::write" | "reel::persistent::delete" => {
            Persistent
        }
        "reel::game::exit" => GameExit,
        "reel::linear_gradient" => LinearGradient,
        "reel::appearance" => InteractionAppearance,
        "reel::image_skin" => ImageSkin,
        "reel::texture" => Texture,
        name if name.starts_with("reel::texture::") => TextureSampling,
        "reel::effect" => Effect,
        "reel::fragment::sample" => FragmentSampling,
        name if name.starts_with("reel::mask::") => Mask,
        "reel::rich" | "reel::rich_concat" => Rich,
        "reel::rich_escape" => RichEscape,
        "reel::log" => Log,
        "reel::tr"
        | "reel::localization::load"
        | "reel::localization::locale"
        | "reel::localization::set_locale" => Localization,
        "reel::video::play"
        | "reel::playback::seek"
        | "reel::playback::level"
        | "reel::playback::at"
        | "reel::playback::started"
        | "reel::audio::play"
        | "reel::audio::queue"
        | "reel::audio::volume"
        | "reel::audio::duck"
        | "reel::audio::await"
        | "reel::audio::group_volume"
        | "reel::audio::pan"
        | "reel::audio::rate"
        | "reel::audio::stop" => Media,
        "reel::game::dialogue"
        | "reel::game::choice"
        | "reel::game::history"
        | "reel::reading::clear_history"
        | "reel::game::reading"
        | "reel::game::clear_read_progress"
        | "reel::reading::set_auto"
        | "reel::reading::set_skip"
        | "reel::reading::pause"
        | "reel::dialogue::clear"
        | "reel::choice::select" => Narrative,
        "reel::view" => View,
        "reel::when" => When,
        "reel::when::evaluate" => EvaluateWhen,
        "reel::completion"
        | "reel::stage::frame_sample"
        | "reel::stage::presented"
        | "reel::spawn"
        | "reel::scope::spawn"
        | "reel::task::cancel"
        | "reel::completion::resolve"
        | "reel::completion::reject"
        | "reel::completion::cancel"
        | "reel::completion::await" => Result,
        "reel::list::scroll_to" => ListScrollTo,
        "reel::stage::geometry" => Geometry,
        "reel::scroll::reveal_child" => ScrollReveal,
        "reel::list" => List,
        "reel::layered_image" => LayeredImage,
        "reel::derive" => Derive,
        "reel::model" => Model,
        "reel::game::configure" => GameConfigure,
        "reel::sequence" | "reel::parallel" => ActionCompose,
        "reel::warp_field" => WarpField,
        "reel::scope" | "reel::reading" | "reel::stage::show" => Scope,
        "reel::scope::cancel" => ScopeCancel,
        "reel::scope::finish" => ScopeFinish,
        "reel::scope::wait" => ScopeWait,
        "reel::scope::override" => ScopeOverride,
        "reel::scope::offset" => ScopeOffset,
        "reel::scope::prefetch" => ScopePrefetch,
        "reel::override::remove" => OverrideRemove,
        "reel::scope::add" => ScopeAdd,
        "reel::action::run" | "reel::clock" | "reel::wait" => ActionStart,
        "reel::tween" | "reel::motion" | "reel::keyframes" | "reel::blend_pose"
        | "reel::spring" | "reel::repeat" | "reel::delay" => ActionConstruct,
        "reel::emit" => Emit,
        "reel::clock::next" => ClockNext,
        "reel::activity::pause"
        | "reel::activity::resume"
        | "reel::activity::stop"
        | "reel::activity::finish"
        | "reel::activity::await" => ActivityControl,
        "reel::character" | "reel::character::line" => Character,
        "reel::character::speak" => CharacterSpeak,
        "reel::speech::append"
        | "reel::speech::wait"
        | "reel::speech::revealed"
        | "reel::speech::note_history" => Speech,
        "reel::unbind" => Unbind,
        "reel::say" => Say,
        "reel::game::record" => HistoryRecord,
        "reel::game::replay_voice" => ReplayVoice,
        "reel::narrator" => Narrator,
        stage::add::SYMBOL
        | stage::remove::SYMBOL
        | stage::clear::SYMBOL
        | stage::move_child::SYMBOL
        | stage::reparent::SYMBOL => StageTree,
        stage::input::binding::SYMBOL | stage::input::value::SYMBOL => InputRead,
        "reel::choose" => Choose,
        "reel::text_input::select_bytes"
        | "reel::text_input::select_all"
        | "reel::text_input::undo"
        | "reel::text_input::redo"
        | stage::text_input::filter::SYMBOL => TextInput,
        "reel::stage::replace" => StageConstruct,
        name if registry::is_node_constructor(name) => StageConstruct,
        _ => return None,
    })
}

#[test]
fn every_reel_contract_has_exactly_one_route() {
    for contract in source::contracts() {
        let symbol = contract.symbol.as_str();
        if symbol.starts_with("reel::") {
            assert_ne!(
                classify(symbol).is_some(),
                stage::configure::schema(symbol).is_some(),
                "expected exactly one native or configuration handler for {symbol}"
            );
        }
    }
}
