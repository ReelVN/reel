//! Resolve package-local native IDs against the trusted Reel dispatch table.
use super::super::{
    activity::{self, Command as ActivityCommand, Request, Start},
    dialogue::SpeechCommand,
    masks,
    media::PlaybackCall,
    pages, registry,
    results::{self, Command as ResultCommand},
    scopes::ScopeExit,
    source, stage,
};
use aside_host::NativeContract;
use aside_vm::{
    bytecode::{FunctionId, NativeId, VerifiedProgram},
    executor::HostTicket,
};

#[derive(Clone, Copy)]
pub(in crate::aside) enum Route {
    Native(Kind, &'static NativeContract),
    Stage(stage::Handler),
    Configure(&'static stage::configure::Schema),
    // Remaining program IDs belong to the standard handler table. Its lookup
    // also rejects any native that neither registry recognizes.
    Standard,
}

/// What a restored interaction must reconnect to the current native call.
#[derive(Clone, Copy, PartialEq, Eq)]
pub(in crate::aside) enum ReadingWait {
    Dialogue,
    Speech,
    Choice,
}

impl Route {
    pub(in crate::aside) fn is_run_flow(self) -> bool {
        matches!(self, Self::Native(Kind::RunFlow, _))
    }

    pub(in crate::aside) fn is_result_await(self) -> bool {
        matches!(self, Self::Native(Kind::Result(ResultCommand::Await), _))
    }

    pub(in crate::aside) fn is_narrator(self) -> bool {
        matches!(self, Self::Native(Kind::Narrator, _))
    }

    pub(in crate::aside) fn reading_wait(self) -> Option<ReadingWait> {
        match self {
            Self::Native(Kind::Narrator | Kind::CharacterSpeak | Kind::Say, _) => {
                Some(ReadingWait::Dialogue)
            }
            Self::Native(Kind::Speech(SpeechCommand::Wait), _) => Some(ReadingWait::Speech),
            Self::Native(Kind::Choose, _) => Some(ReadingWait::Choice),
            _ => None,
        }
    }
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
    Mask(masks::Constructor),
    Rich,
    RichEscape,
    Log,
    Localization,
    AudioPlay,
    VideoPlay,
    AudioDuck,
    AudioGroupVolume,
    PlaybackLevel,
    Playback(PlaybackCall),
    Narrative,
    View,
    When,
    EvaluateWhen,
    Result(ResultCommand),
    ListScrollTo,
    Geometry,
    ScrollReveal,
    List,
    LayeredImage,
    Derive,
    Model,
    GameConfigure,
    Scope,
    ExitScope(ScopeExit),
    ScopeWait,
    ScopeOverride,
    ScopeOffset,
    ScopePrefetch,
    OverrideRemove,
    ScopeAdd,
    Activity(Request),
    ActionConstruct(activity::action::Constructor),
    ActionCompose(activity::action::Kind),
    WarpField,
    Emit,
    ClockNext,
    Character,
    CharacterLine,
    CharacterSpeak,
    Speech(SpeechCommand),
    Unbind,
    Say,
    HistoryRecord,
    ReplayVoice,
    Narrator,
    Choose,
    TextInput(stage::text_input::Command),
    StageConstruct,
}

/// Registrations and callable functions are local to this verified program.
/// Report missing adapters only when the corresponding operation is used.
#[derive(Default)]
pub(in crate::aside) struct Bindings {
    routes: Box<[Route]>,
    pub media_await: Option<NativeId>,
    pub activity_await: Option<NativeId>,
    pub dialogue_clear: Option<FunctionId>,
    pub choice_select: Option<FunctionId>,
    pub character_speak: Option<FunctionId>,
    pub evaluate_when: Option<FunctionId>,
    pub text_filter: Option<FunctionId>,
    pub action_run: Option<FunctionId>,
    pub page_methods: Option<pages::PageMethods>,
}

impl Bindings {
    fn link_adapter(&mut self, program: &VerifiedProgram, id: NativeId, symbol: &str, kind: Kind) {
        match kind {
            Kind::Playback(PlaybackCall::Await) => self.media_await = Some(id),
            Kind::Activity(Request::Control(ActivityCommand::Await)) => {
                self.activity_await = Some(id)
            }
            Kind::CharacterSpeak => self.character_speak = program.native_function(id),
            Kind::Narrative if symbol == "reel::dialogue::clear" => {
                self.dialogue_clear = program.native_function(id);
            }
            Kind::Narrative if symbol == "reel::choice::select" => {
                self.choice_select = program.native_function(id);
            }
            Kind::EvaluateWhen => self.evaluate_when = program.native_function(id),
            Kind::TextInput(stage::text_input::Command::Filter) => {
                self.text_filter = program.native_function(id);
            }
            Kind::Activity(Request::Start(Start::Run)) => {
                self.action_run = program.native_function(id);
            }
            _ => {}
        }
    }

    pub(in crate::aside) fn route(&self, ticket: HostTicket) -> Route {
        self.routes[ticket.native.index()]
    }
}

pub(in crate::aside) fn resolve(program: &VerifiedProgram) -> (Bindings, results::Methods) {
    let package = program.package();
    let mut bindings = Bindings::default();
    let mut methods = results::Methods::default();
    let routes = package
        .natives
        .iter()
        .enumerate()
        .map(|(index, native)| {
            let symbol = package.symbols[native.symbol.index()].as_str();
            if let Some(contract) = source::contract(symbol) {
                if let Some(kind) = classify(symbol) {
                    let id = NativeId(index as u32);
                    if let Kind::Result(command) = kind {
                        methods.link(command, id, program.native_function(id));
                    } else {
                        bindings.link_adapter(program, id, symbol, kind);
                    }
                    return Route::Native(kind, contract);
                }
                if let Some(invoke) = stage::handler(symbol) {
                    return Route::Stage(invoke);
                }
            }
            stage::configure::schema(symbol).map_or(Route::Standard, Route::Configure)
        })
        .collect();
    bindings.routes = routes;
    (bindings, methods)
}

/// Story calls have the same identity in the runtime and the build-time
/// image scanner. Only the scanner decides how far to look past each call.
pub(in crate::aside) fn story_call(symbol: &str) -> Option<Kind> {
    use Kind::*;
    Some(match symbol {
        "reel::choose" => Choose,
        "reel::game::start" => GameStart,
        "reel::game::exit" => GameExit,
        "reel::stage::transition" => Transition,
        "reel::narrator" => Narrator,
        "reel::say" => Say,
        "reel::character::speak" => CharacterSpeak,
        "reel::speech::append" => Speech(SpeechCommand::Append),
        "reel::speech::wait" => Speech(SpeechCommand::Wait),
        "reel::speech::revealed" => Speech(SpeechCommand::Revealed),
        "reel::speech::note_history" => Speech(SpeechCommand::NoteHistory),
        _ => return None,
    })
}

fn classify(symbol: &str) -> Option<Kind> {
    if let Some(kind) = story_call(symbol) {
        return Some(kind);
    }
    if let Some(name) = symbol.strip_prefix("reel::mask::") {
        return masks::Constructor::from_export(name).map(Kind::Mask);
    }
    use Kind::*;
    Some(match symbol {
        "reel::run_flow" => RunFlow,
        "reel::scrollbar" => Scrollbar,
        "reel::scrollbar::scroll_by" | "reel::scrollbar::scroll_to" => ScrollbarOffset,
        "reel::page_stack" | "reel::tab_bar" => Pages,
        name if pages::is_stack_operation(name) => Pages,
        "reel::tab_bar::observe_label" => Pages,
        "reel::stage::capture" => Capture,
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
        "reel::linear_gradient" => LinearGradient,
        "reel::appearance" => InteractionAppearance,
        "reel::image_skin" => ImageSkin,
        "reel::texture" => Texture,
        name if name.starts_with("reel::texture::") => TextureSampling,
        "reel::effect" => Effect,
        "reel::fragment::sample" => FragmentSampling,
        "reel::rich" | "reel::rich_concat" => Rich,
        "reel::rich_escape" => RichEscape,
        "reel::log" => Log,
        "reel::tr"
        | "reel::localization::load"
        | "reel::localization::locale"
        | "reel::localization::set_locale" => Localization,
        "reel::audio::play" => AudioPlay,
        "reel::video::play" => VideoPlay,
        "reel::audio::duck" => AudioDuck,
        "reel::audio::group_volume" => AudioGroupVolume,
        "reel::playback::level" => PlaybackLevel,
        "reel::playback::position" => Playback(PlaybackCall::Position),
        "reel::playback::seek" => Playback(PlaybackCall::Seek),
        "reel::playback::at" => Playback(PlaybackCall::At),
        "reel::playback::started" => Playback(PlaybackCall::Started),
        "reel::audio::queue" => Playback(PlaybackCall::Queue),
        "reel::audio::volume" => Playback(PlaybackCall::Volume),
        "reel::audio::await" => Playback(PlaybackCall::Await),
        "reel::audio::pan" => Playback(PlaybackCall::Pan),
        "reel::audio::rate" => Playback(PlaybackCall::Rate),
        "reel::audio::stop" => Playback(PlaybackCall::Stop),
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
        "reel::completion" => Result(ResultCommand::Create),
        "reel::stage::frame_sample" => Result(ResultCommand::FrameSample),
        "reel::stage::presented" => Result(ResultCommand::Presented),
        "reel::spawn" => Result(ResultCommand::Spawn),
        "reel::scope::spawn" => Result(ResultCommand::ScopeSpawn),
        "reel::task::cancel" => Result(ResultCommand::CancelTask),
        "reel::completion::resolve" => Result(ResultCommand::Resolve),
        "reel::completion::reject" => Result(ResultCommand::Reject),
        "reel::completion::cancel" => Result(ResultCommand::Cancel),
        "reel::completion::await" => Result(ResultCommand::Await),
        "reel::list::scroll_to" => ListScrollTo,
        "reel::stage::geometry" => Geometry,
        "reel::scroll::reveal_child" => ScrollReveal,
        "reel::list" => List,
        "reel::layered_image" => LayeredImage,
        "reel::derive" => Derive,
        "reel::model" => Model,
        "reel::game::configure" => GameConfigure,
        "reel::sequence" => ActionCompose(activity::action::Kind::Sequence),
        "reel::parallel" => ActionCompose(activity::action::Kind::Parallel),
        "reel::warp_field" => WarpField,
        "reel::scope" | "reel::reading" | "reel::stage::show" => Scope,
        "reel::scope::cancel" => ExitScope(ScopeExit::Cancel),
        "reel::scope::finish" => ExitScope(ScopeExit::Finish),
        "reel::scope::wait" => ScopeWait,
        "reel::scope::override" => ScopeOverride,
        "reel::scope::offset" => ScopeOffset,
        "reel::scope::prefetch" => ScopePrefetch,
        "reel::override::remove" => OverrideRemove,
        "reel::scope::add" => ScopeAdd,
        "reel::action::run" => Activity(Request::Start(Start::Run)),
        "reel::clock" => Activity(Request::Start(Start::Clock)),
        "reel::wait" => Activity(Request::Start(Start::Wait)),
        "reel::tween" => ActionConstruct(activity::action::Constructor::Tween),
        "reel::repeat" => ActionConstruct(activity::action::Constructor::Repeat),
        "reel::delay" => ActionConstruct(activity::action::Constructor::Delay),
        "reel::motion" | "reel::keyframes" | "reel::blend_pose" | "reel::spring" => {
            ActionConstruct(activity::action::Constructor::Motion)
        }
        "reel::emit" => Emit,
        "reel::clock::next" => ClockNext,
        "reel::activity::pause" => Activity(Request::Control(ActivityCommand::Pause)),
        "reel::activity::resume" => Activity(Request::Control(ActivityCommand::Resume)),
        "reel::activity::stop" => Activity(Request::Control(ActivityCommand::Stop)),
        "reel::activity::finish" => Activity(Request::Control(ActivityCommand::Finish)),
        "reel::activity::await" => Activity(Request::Control(ActivityCommand::Await)),
        "reel::character" => Character,
        "reel::character::line" => CharacterLine,
        "reel::unbind" => Unbind,
        "reel::game::record" => HistoryRecord,
        "reel::game::replay_voice" => ReplayVoice,
        "reel::text_input::select_bytes" => TextInput(stage::text_input::Command::SelectBytes),
        "reel::text_input::select_all" => TextInput(stage::text_input::Command::SelectAll),
        "reel::text_input::undo" => TextInput(stage::text_input::Command::Undo),
        "reel::text_input::redo" => TextInput(stage::text_input::Command::Redo),
        stage::text_input::filter::SYMBOL => TextInput(stage::text_input::Command::Filter),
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
            let routes = usize::from(classify(symbol).is_some())
                + usize::from(stage::handler(symbol).is_some())
                + usize::from(stage::configure::schema(symbol).is_some());
            assert_eq!(
                routes, 1,
                "expected exactly one native or configuration handler for {symbol}"
            );
        }
    }
}
