//! Resolve package-local native IDs against the trusted Reel dispatch table.
use super::super::{
    AdapterError,
    activity::{self, Request, Start, action::Constructor},
    dialogue::SpeechCommand,
    masks,
    media::PlaybackCall,
    narrative::Command as NarrativeCommand,
    pages,
    results::Command as ResultCommand,
    scopes::ScopeExit,
    registry,
    stage::{self, shape::Shape},
};
use aside_vm::{
    bytecode::{FunctionId, NativeId, VerifiedProgram},
    executor::HostTicket,
};

#[derive(Clone, Copy)]
pub(in crate::aside) enum Route {
    Native(Kind),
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
    pub(in crate::aside) fn is_public(self) -> bool {
        !matches!(
            self,
            Self::Native(
                Kind::EvaluateWhen
                    | Kind::TextInput(stage::text_input::Command::Filter)
                    | Kind::Pages(
                        pages::Command::Produce
                            | pages::Command::CommitSelection
                            | pages::Command::ObserveLabel
                    )
            )
        )
    }

    pub(in crate::aside) fn is_run_flow(self) -> bool {
        matches!(self, Self::Native(Kind::RunFlow))
    }

    pub(in crate::aside) fn is_result_await(self) -> bool {
        matches!(self, Self::Native(Kind::Result(ResultCommand::Await)))
    }

    pub(in crate::aside) fn is_narrator(self) -> bool {
        matches!(self, Self::Native(Kind::Narrator))
    }

    pub(in crate::aside) fn reading_wait(self) -> Option<ReadingWait> {
        match self {
            Self::Native(Kind::Narrator | Kind::CharacterSpeak | Kind::Say) => {
                Some(ReadingWait::Dialogue)
            }
            Self::Native(Kind::Speech(SpeechCommand::Wait)) => Some(ReadingWait::Speech),
            Self::Native(Kind::Choose) => Some(ReadingWait::Choice),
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
    entries: Box<[&'static registry::Binding]>,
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

    pub(in crate::aside) fn binding(&self, ticket: HostTicket) -> &'static registry::Binding {
        self.entries[ticket.native.index()]
    }

    pub(in crate::aside) fn route(&self, ticket: HostTicket) -> Route {
        self.binding(ticket).invoke
    }
}

pub(in crate::aside) fn resolve(program: &VerifiedProgram) -> Result<Bindings, AdapterError> {
    let mut bindings = Bindings::default();
    bindings.entries = program
        .natives()
        .map(|(id, symbol, _)| {
            let entry = registry::binding(symbol)
                .ok_or(AdapterError::Input("unregistered session native"))?;
            if let Route::Native(kind) = entry.invoke {
                bindings.link_adapter(program, id, kind);
            }
            Ok(entry)
        })
        .collect::<Result<_, AdapterError>>()?;
    Ok(bindings)
}
