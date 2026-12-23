//! Resolve package-local native IDs against the trusted Reel dispatch table.
use super::super::{
    AdapterError,
    activity::{
        self, Command as ActivityCommand, Request, Start,
        action::{Constructor, motion::Operation as Motion},
    },
    dialogue::SpeechCommand,
    masks,
    media::PlaybackCall,
    narrative::Command as NarrativeCommand,
    pages,
    results::Command as ResultCommand,
    scopes::ScopeExit,
    source,
    stage::{self, shape::Shape},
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
    Standard(aside_std::StandardNative),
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
    ScrollbarOffset { relative: bool },
    Pages(pages::Command),
    GameStart,
    Capture,
    Transition,
    InputHints,
    Window,
    AssetRead,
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
    Narrative(NarrativeCommand),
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
    OverrideRemove,
    ScopeAdd,
    Activity(Request),
    ActionConstruct(Constructor),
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
    StageConstruct(Shape),
    StageReplace,
}

/// Registrations and callable functions are local to this verified program.
/// Report missing adapters only when the corresponding operation is used.
#[derive(Default)]
pub(in crate::aside) struct Bindings {
    routes: Box<[Route]>,
    pub result_await: Option<FunctionId>,
    pub evaluate_when: Option<FunctionId>,
    pub text_filter: Option<FunctionId>,
    pub action_run: Option<FunctionId>,
    pub page_produce: Option<FunctionId>,
    pub commit_page_selection: Option<FunctionId>,
    pub observe_tab_label: Option<FunctionId>,
}

impl Bindings {
    fn link_adapter(&mut self, program: &VerifiedProgram, id: NativeId, kind: Kind) {
        let slot = match kind {
            Kind::Result(ResultCommand::Await) => &mut self.result_await,
            Kind::Pages(pages::Command::Produce) => &mut self.page_produce,
            Kind::Pages(pages::Command::CommitSelection) => &mut self.commit_page_selection,
            Kind::Pages(pages::Command::ObserveLabel) => &mut self.observe_tab_label,
            Kind::EvaluateWhen => &mut self.evaluate_when,
            Kind::TextInput(stage::text_input::Command::Filter) => &mut self.text_filter,
            Kind::Activity(Request::Start(Start::Run)) => &mut self.action_run,
            _ => return,
        };
        *slot = program.native_function(id);
    }

    pub(in crate::aside) fn route(&self, ticket: HostTicket) -> Route {
        self.routes[ticket.native.index()]
    }
}

pub(in crate::aside) fn resolve(program: &VerifiedProgram) -> Result<Bindings, AdapterError> {
    let mut bindings = Bindings::default();
    bindings.routes = program
        .natives()
        .map(|(id, symbol, native)| {
            if let Some(kind) = classify(symbol) {
                let contract = source::contract(symbol)
                    .ok_or(AdapterError::Input("unregistered session native"))?;
                bindings.link_adapter(program, id, kind);
                return Ok(Route::Native(kind, contract));
            }
            if let Some(invoke) = stage::handler(symbol) {
                return Ok(Route::Stage(invoke));
            }
            if let Some(handler) = aside_std::StandardNative::resolve(symbol, native.abi_version) {
                return Ok(Route::Standard(handler));
            }
            stage::configure::schema(symbol)
                .map(Route::Configure)
                .ok_or(AdapterError::Input("unregistered session native"))
        })
        .collect::<Result<_, _>>()?;
    Ok(bindings)
}

fn classify(symbol: &str) -> Option<Kind> {
    if let Some(name) = symbol.strip_prefix("reel::mask::") {
        return masks::Constructor::from_export(name).map(Kind::Mask);
    }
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
        "reel::run_flow" => RunFlow,
        "reel::scrollbar::scroll_by" => ScrollbarOffset { relative: true },
        "reel::scrollbar::scroll_to" => ScrollbarOffset { relative: false },
        "reel::stage::capture" => Capture,
        "reel::stage::input" => InputHints,
        "reel::window::info"
        | "reel::window::configure"
        | "reel::stage::pointer"
        | "reel::stage::move_pointer"
        | "reel::stage::focus" => Window,
        "reel::assets::read" => AssetRead,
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
        "reel::game::dialogue" => Narrative(NarrativeCommand::Dialogue),
        "reel::game::choice" => Narrative(NarrativeCommand::Choice),
        "reel::game::history" => Narrative(NarrativeCommand::History),
        "reel::game::reading" => Narrative(NarrativeCommand::Reading),
        "reel::game::clear_read_progress" => Narrative(NarrativeCommand::ClearReadProgress),
        "reel::reading::clear_history" => Narrative(NarrativeCommand::ClearHistory),
        "reel::reading::set_auto" => Narrative(NarrativeCommand::SetAuto),
        "reel::reading::set_skip" => Narrative(NarrativeCommand::SetSkip),
        "reel::reading::pause" => Narrative(NarrativeCommand::Pause),
        "reel::dialogue::clear" => Narrative(NarrativeCommand::ClearDialogue),
        "reel::choice::select" => Narrative(NarrativeCommand::SelectChoice),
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
        "reel::override::remove" => OverrideRemove,
        "reel::scope::add" => ScopeAdd,
        "reel::action::run" => Activity(Request::Start(Start::Run)),
        "reel::clock" => Activity(Request::Start(Start::Clock)),
        "reel::wait" => Activity(Request::Start(Start::Wait)),
        "reel::tween" => ActionConstruct(Constructor::Tween),
        "reel::repeat" => ActionConstruct(Constructor::Repeat),
        "reel::delay" => ActionConstruct(Constructor::Delay),
        "reel::motion" => ActionConstruct(Constructor::Motion(Motion::To)),
        "reel::keyframes" => ActionConstruct(Constructor::Motion(Motion::Keyframes)),
        "reel::blend_pose" => ActionConstruct(Constructor::Motion(Motion::Blend)),
        "reel::spring" => ActionConstruct(Constructor::Motion(Motion::Spring)),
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
        "reel::stage::replace" => StageReplace,
        _ => {
            if let Some(command) = pages::operation(symbol) {
                return Some(Pages(command));
            }
            let shape = Shape::from_constructor(symbol)?;
            match shape {
                Shape::PageStack | Shape::TabBar => Pages(pages::Command::Compose(shape)),
                Shape::LayeredImage => LayeredImage,
                _ => StageConstruct(shape),
            }
        }
    })
}

#[test]
fn every_registered_contract_has_exactly_one_route() {
    for contract in source::contracts() {
        let symbol = contract.symbol.as_str();
        let routes = usize::from(classify(symbol).is_some())
            + usize::from(stage::handler(symbol).is_some())
            + usize::from(stage::configure::schema(symbol).is_some())
            + usize::from(
                aside_std::StandardNative::resolve(symbol, contract.abi_version).is_some(),
            );
        assert_eq!(routes, 1, "expected exactly one handler for {symbol}");
    }
}
