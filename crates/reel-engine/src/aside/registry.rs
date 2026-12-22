use super::stage::NodeProperty;
use aside_host::PropertySchema;
pub(super) use aside_host::{NativeContract, NativeParameter};
use aside_vm::bytecode::{BuiltinType, BuiltinType::Any, Const, Effects};

pub(super) const IMAGE_PREFIX: &[&str] = super::stage::appearance::ImageField::NAMES;

mod nodes;
pub(super) use nodes::{NODE_CONSTRUCTORS, NodeConstructor, is_node_constructor, node_constructor};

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
        standard_derived_commit: false,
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
        .chain([nullable("portrait")])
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

fn register_window_and_input(contracts: &mut Vec<NativeContract>) {
    contracts.push(native(
        "reel::window::info",
        vec![],
        Any,
        Effects(Effects::ALLOCATE | Effects::HOST),
    ));
    contracts.push(native(
        "reel::window::configure",
        ["width", "height", "fullscreen", "vsync", "owner"]
            .map(nullable)
            .into(),
        Any,
        COMMAND,
    ));
    for symbol in ["reel::stage::pointer", "reel::stage::input"] {
        contracts.push(NativeContract {
            effects: ALLOCATE,
            ..stage_command(symbol, vec![])
        });
    }
    contracts.push(stage_command(
        "reel::stage::move_pointer",
        vec![required("x"), required("y"), required("owner")],
    ));
    contracts.push(stage_command(
        "reel::stage::focus",
        vec![
            required("target"),
            nullable("owner"),
            optional("visibility", Const::Utf8("show".into())),
        ],
    ));
}

fn register_dialogue(contracts: &mut Vec<NativeContract>) {
    let history = || optional("history", Const::Bool(true));
    let line = || [required("character"), required("text"), history()];
    let mut append = vec![required("speech"), required("text"), history()];
    append.extend(speech_playback_options());

    for (symbol, version, parameters, effects) in [
        (
            "reel::character",
            1,
            vec![typed("name", BuiltinType::String), nullable("id")],
            ALLOCATE,
        ),
        ("reel::character::line", 1, line().into(), ALLOCATE),
        (
            "reel::character::speak",
            3,
            speech_parameters(line()),
            Effects::ALL,
        ),
        (
            "reel::say",
            1,
            speech_parameters([typed("lines", BuiltinType::Array)]),
            Effects::ALL,
        ),
        ("reel::speech::append", 2, append, Effects::ALL),
        (
            "reel::speech::note_history",
            1,
            vec![required("speech"), required("data")],
            COMMAND,
        ),
        (
            "reel::speech::wait",
            1,
            vec![required("speech")],
            Effects::ALL,
        ),
        (
            "reel::speech::revealed",
            1,
            vec![required("speech")],
            Effects::ALL,
        ),
    ] {
        contracts.push(session_contract(symbol, version, parameters, Any, effects));
    }
}

fn register_game(contracts: &mut Vec<NativeContract>) {
    for (symbol, parameters, effects) in [
        ("reel::game::exit", vec![], HOST_WRITE),
        ("reel::game::start", vec![required("entry")], HOST_WRITE),
        ("reel::game::dialogue", vec![], ALLOCATE),
        ("reel::game::choice", vec![], ALLOCATE),
        ("reel::game::history", vec![], ALLOCATE),
        ("reel::game::reading", vec![], ALLOCATE),
        (
            "reel::reading::pause",
            vec![required("reading"), required("paused")],
            COMMAND,
        ),
        ("reel::dialogue::clear", vec![required("dialogue")], COMMAND),
        (
            "reel::choice::select",
            vec![required("choice"), required("id")],
            HOST_WRITE,
        ),
    ] {
        contracts.push(native(symbol, parameters, Any, effects));
    }
    contracts.push(session_contract(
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
    ));
    contracts.push(session_contract(
        "reel::game::replay_voice",
        1,
        vec![required("voice"), nullable("owner")],
        BuiltinType::Null,
        COMMAND,
    ));
}

fn register_bindings(contracts: &mut Vec<NativeContract>) {
    contracts.push(stage_command(
        "reel::when",
        vec![required("predicate"), nullable("owner")],
    ));
    contracts.push(NativeContract {
        result: BuiltinType::Bool,
        effects: ALLOCATE,
        ..stage_command("reel::when::evaluate", vec![required("predicate")])
    });
    contracts.push(NativeContract {
        standard_derived_commit: true,
        ..native("reel::derive", vec![required("compute")], Any, ALLOCATE)
    });
    contracts.push(native(
        "reel::model",
        vec![required("defaults")],
        Any,
        ALLOCATE,
    ));
    contracts.push(native(
        "reel::unbind",
        vec![required("property")],
        Any,
        Effects(Effects::WRITE),
    ));
    contracts.push(NativeContract {
        result: BuiltinType::Null,
        effects: HOST_WRITE,
        ..stage_command("reel::stage::replace", vec![required("root")])
    });
    contracts.push(NativeContract {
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
    });
    contracts.push(stage_command(
        "reel::stage::capture",
        vec![nullable("width"), nullable("height"), nullable("owner")],
    ));
}

fn register_storage(contracts: &mut Vec<NativeContract>) {
    for (symbol, parameters, result) in [
        (
            "reel::assets::read",
            vec![required("path"), nullable("owner")],
            Any,
        ),
        (
            "reel::assets::prefetch",
            vec![required("sources")],
            BuiltinType::Null,
        ),
    ] {
        contracts.push(NativeContract {
            required_capabilities: vec!["reel.assets".into()],
            ..native(symbol, parameters, result, COMMAND)
        });
    }
    for (symbol, parameters) in [
        (
            "reel::saves::save",
            vec![required("slot"), nullable("title"), nullable("thumbnail")],
        ),
        ("reel::saves::load", vec![required("slot")]),
        ("reel::saves::jump", vec![required("group")]),
        (
            "reel::saves::copy",
            vec![required("source"), required("destination")],
        ),
        ("reel::saves::delete", vec![required("slot")]),
        ("reel::saves::thumbnail", vec![required("slot")]),
        ("reel::saves::list", vec![]),
    ] {
        contracts.push(native(symbol, parameters, Any, COMMAND));
    }
    contracts.push(native(
        "reel::saves::can_capture",
        vec![],
        BuiltinType::Bool,
        Effects(Effects::HOST),
    ));
    contracts.push(native(
        "reel::saves::can_jump",
        vec![required("group")],
        BuiltinType::Bool,
        Effects(Effects::HOST),
    ));
    contracts.push(native(
        "reel::saves::track_history",
        vec![required("enabled")],
        BuiltinType::Null,
        HOST_WRITE,
    ));

    for (symbol, parameters) in [
        (
            "reel::persistent::read",
            vec![required("key"), nullable("default")],
        ),
        (
            "reel::persistent::write",
            vec![required("key"), required("value")],
        ),
        ("reel::persistent::delete", vec![required("key")]),
    ] {
        contracts.push(native(symbol, parameters, Any, COMMAND));
    }
}

fn register_media(contracts: &mut Vec<NativeContract>) {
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
    contracts.push(NativeContract {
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
    });
    contracts.push(NativeContract {
        abi_version: 2,
        ..audio(
            "reel::audio::play",
            vec![
                required("source"),
                optional("looping", Const::Bool(false)),
                optional("volume", Const::FloatBits(1_f64.to_bits())),
                nullable("owner"),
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
            ],
        )
    });
    contracts.push(audio("reel::audio::volume", ramp()));
    contracts.push(NativeContract {
        abi_version: 2,
        ..audio(
            "reel::audio::group_volume",
            vec![
                required("group"),
                nullable("value"),
                optional("duration", Const::Int(0)),
            ],
        )
    });
    contracts.push(audio(
        "reel::audio::duck",
        vec![
            required("activity"),
            required("by"),
            required("gain"),
            optional("attack", Const::Int(0)),
            optional("release", Const::Int(0)),
        ],
    ));
    contracts.push(audio("reel::audio::pan", ramp()));
    contracts.push(audio("reel::audio::rate", ramp()));
    contracts.push(audio(
        "reel::audio::stop",
        vec![required("activity"), optional("fade", Const::Int(0))],
    ));
    contracts.push(NativeContract {
        effects: WAIT_COMMAND,
        ..audio("reel::audio::await", vec![required("activity")])
    });
    contracts.push(stage_command(
        "reel::video::play",
        vec![
            required("node"),
            optional("looping", Const::Bool(false)),
            optional("volume", Const::Int(1)),
            optional("start", Const::Int(0)),
            nullable("end"),
            nullable("owner"),
            optional("paused", Const::Bool(false)),
        ],
    ));

    let activity = || vec![required("activity")];
    let position = || vec![required("activity"), required("seconds")];
    for (symbol, parameters, result, effects) in [
        (
            "reel::playback::position",
            activity(),
            BuiltinType::Float,
            ALLOCATE,
        ),
        (
            "reel::playback::level",
            activity(),
            BuiltinType::Float,
            Effects(Effects::HOST),
        ),
        (
            "reel::playback::seek",
            position(),
            BuiltinType::Null,
            COMMAND,
        ),
        ("reel::playback::at", position(), Any, COMMAND),
        ("reel::playback::started", activity(), Any, COMMAND),
    ] {
        contracts.push(NativeContract {
            required_capabilities: vec!["reel.media".into()],
            ..native(symbol, parameters, result, effects)
        });
    }
}

fn register_reading(contracts: &mut Vec<NativeContract>) {
    contracts.push(native(
        "reel::game::clear_read_progress",
        vec![],
        BuiltinType::Null,
        COMMAND,
    ));
    for (symbol, parameters) in [
        (
            "reel::reading::clear_history",
            vec![required("reading"), optional("keep_last", Const::Int(0))],
        ),
        (
            "reel::reading::set_auto",
            vec![
                required("reading"),
                nullable("enabled"),
                nullable("delay"),
                nullable("condition"),
            ],
        ),
        (
            "reel::reading::set_skip",
            vec![
                required("reading"),
                required("enabled"),
                optional("unread", Const::Bool(false)),
                optional("after_choices", Const::Bool(false)),
            ],
        ),
    ] {
        contracts.push(native(symbol, parameters, Any, COMMAND));
    }
}

fn stage_wait(symbol: &str, parameters: Vec<NativeParameter>) -> NativeContract {
    NativeContract {
        effects: WAIT_COMMAND,
        ..stage_command(symbol, parameters)
    }
}

fn register_motion(contracts: &mut Vec<NativeContract>) {
    let duration = || optional("duration", Const::FloatBits(0.3_f64.to_bits()));
    let easing = || optional("easing", Const::Utf8("linear".into()));
    let prefixes = super::stage::animation_prefixes();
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
    contracts.push(NativeContract {
        abi_version: 4,
        ..stage_command("reel::tween", tween)
    });
    contracts.push(stage_command(
        "reel::warp_field",
        vec![required("columns"), required("rows"), required("sample")],
    ));
    contracts.push(stage_command(
        "reel::motion",
        vec![
            required("target"),
            required("to"),
            duration(),
            easing(),
            nullable("from"),
        ],
    ));
    contracts.push(stage_command(
        "reel::blend_pose",
        vec![
            required("target"),
            required("base"),
            required("layer"),
            required("weight"),
            optional("additive", Const::Bool(false)),
        ],
    ));
    contracts.push(stage_command(
        "reel::spring",
        vec![
            required("target"),
            required("follow"),
            optional("frequency", Const::FloatBits(3.0_f64.to_bits())),
            optional("damping", Const::FloatBits(0.65_f64.to_bits())),
        ],
    ));
    contracts.push(stage_command(
        "reel::keyframes",
        vec![required("target"), required("frames"), easing()],
    ));
    contracts.push(stage_wait(
        "reel::stage::show",
        vec![required("parent"), required("build")],
    ));
    contracts.push(NativeContract {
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
    });
}

fn register_scopes(contracts: &mut Vec<NativeContract>) {
    for symbol in ["reel::scope", "reel::reading"] {
        contracts.push(stage_wait(
            symbol,
            vec![required("body"), nullable("owner")],
        ));
    }
    contracts.push(stage_command(
        "reel::scope::spawn",
        vec![required("scope"), required("work")],
    ));
    contracts.push(stage_command(
        "reel::scope::add",
        vec![
            required("scope"),
            required("parent"),
            required("node"),
            nullable("index"),
        ],
    ));
    contracts.push(stage_command(
        "reel::scope::override",
        vec![required("scope"), required("node"), required("properties")],
    ));
    contracts.push(stage_command(
        "reel::scope::cancel",
        vec![required("scope")],
    ));
    contracts.push(stage_wait("reel::scope::wait", vec![required("scope")]));
    contracts.push(stage_command(
        "reel::scope::finish",
        vec![required("scope"), nullable("value")],
    ));
    contracts.push(stage_command(
        "reel::override::remove",
        vec![required("token")],
    ));
    contracts.push(stage_command(
        "reel::scope::offset",
        vec![
            required("scope"),
            required("node"),
            optional("x", Const::Int(0)),
            optional("y", Const::Int(0)),
        ],
    ));
    contracts.push(stage_command(
        "reel::scope::prefetch",
        vec![required("scope"), required("sources")],
    ));
}

fn register_timing(contracts: &mut Vec<NativeContract>) {
    let playback = |name| {
        vec![
            required(name),
            nullable("owner"),
            optional("paused", Const::Bool(false)),
            optional("skip", Const::Utf8("keep".into())),
        ]
    };
    contracts.push(stage_command("reel::delay", vec![required("seconds")]));
    contracts.push(stage_command("reel::wait", playback("seconds")));
    contracts.push(stage_command(
        "reel::clock",
        vec![
            optional("interval", Const::Int(1)),
            nullable("owner"),
            optional("paused", Const::Bool(false)),
        ],
    ));
    contracts.push(stage_command("reel::action::run", playback("action")));
    contracts.push(stage_wait(
        "reel::activity::await",
        vec![required("activity")],
    ));
    contracts.push(stage_wait("reel::clock::next", vec![required("clock")]));
    contracts.push(stage_command("reel::stage::frame_sample", vec![]));
    contracts.push(stage_command(
        "reel::stage::presented",
        vec![nullable("owner")],
    ));
    contracts.push(stage_command(
        "reel::stage::geometry",
        vec![required("node"), nullable("relative_to"), nullable("owner")],
    ));
    contracts.push(stage_wait(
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
    ));
}

fn register_tasks(contracts: &mut Vec<NativeContract>) {
    contracts.push(stage_command("reel::completion", vec![nullable("owner")]));
    contracts.push(stage_command(
        "reel::list::scroll_to",
        vec![
            required("list"),
            required("key"),
            optional("align", Const::Utf8("nearest".into())),
        ],
    ));
    contracts.push(stage_wait(
        "reel::completion::await",
        vec![required("result")],
    ));
    contracts.push(stage_command(
        "reel::completion::resolve",
        vec![required("result"), nullable("value")],
    ));
    contracts.push(stage_command(
        "reel::completion::reject",
        vec![required("result"), required("error")],
    ));
    contracts.push(stage_command(
        "reel::completion::cancel",
        vec![required("result")],
    ));
    contracts.push(stage_command(
        "reel::spawn",
        vec![required("work"), nullable("owner")],
    ));
    contracts.push(stage_command("reel::task::cancel", vec![required("task")]));
    contracts.push(stage_command(
        "reel::repeat",
        vec![required("action"), nullable("times")],
    ));
    for symbol in [
        "reel::activity::pause",
        "reel::activity::resume",
        "reel::activity::stop",
        "reel::activity::finish",
    ] {
        contracts.push(stage_command(symbol, vec![required("activity")]));
    }
    for symbol in ["reel::sequence", "reel::parallel"] {
        contracts.push(NativeContract {
            rest: Some("actions".into()),
            effects: Effects(Effects::ALLOCATE | Effects::HOST),
            ..stage_command(symbol, vec![])
        });
    }
}

fn register_text(contracts: &mut Vec<NativeContract>) {
    contracts.push(native(
        "reel::log",
        vec![typed("text", BuiltinType::String)],
        BuiltinType::Null,
        Effects(Effects::HOST),
    ));
    contracts.push(native(
        "reel::rich",
        vec![required("markup")],
        Any,
        ALLOCATE,
    ));
    contracts.push(native(
        "reel::rich_escape",
        vec![required("text")],
        BuiltinType::String,
        ALLOCATE,
    ));
    contracts.push(native(
        "reel::rich_concat",
        vec![required("left"), required("right")],
        Any,
        ALLOCATE,
    ));
    contracts.push(native(
        "reel::tr",
        vec![
            required("source"),
            nullable("translations"),
            nullable("params"),
            nullable("locale"),
        ],
        BuiltinType::String,
        ALLOCATE,
    ));
    contracts.push(native(
        "reel::localization::load",
        vec![required("locale"), nullable("source")],
        BuiltinType::Null,
        Effects::ALL,
    ));
    contracts.push(native(
        "reel::localization::set_locale",
        vec![required("locale")],
        BuiltinType::Null,
        Effects::ALL,
    ));
    contracts.push(native(
        "reel::localization::locale",
        vec![],
        BuiltinType::String,
        ALLOCATE,
    ));
}

pub(super) fn contracts() -> Vec<NativeContract> {
    let mut contracts = Vec::new();
    contracts.push(session_contract(
        "reel::narrator",
        3,
        speech_parameters([required("text"), optional("history", Const::Bool(true))]),
        Any,
        Effects::ALL,
    ));
    contracts.push(session_contract(
        "reel::choose",
        1,
        vec![typed("options", BuiltinType::Array)],
        BuiltinType::String,
        Effects::ALL,
    ));
    register_window_and_input(&mut contracts);
    register_dialogue(&mut contracts);
    contracts.extend(nodes::contracts());
    register_game(&mut contracts);
    contracts.extend(nodes::factory_contracts());
    register_bindings(&mut contracts);
    register_storage(&mut contracts);
    register_media(&mut contracts);
    register_reading(&mut contracts);
    register_motion(&mut contracts);
    register_scopes(&mut contracts);
    register_timing(&mut contracts);
    register_tasks(&mut contracts);
    contracts.extend(super::stage::bindings().map(|binding| binding.contract));
    contracts.extend(super::stage::configure::contracts());
    contracts.extend(super::stage::text_input::contracts());
    register_text(&mut contracts);
    contracts.push(NativeContract {
        abi_version: 2,
        ..stage_command("reel::emit", super::particles::emission_parameters())
    });
    contracts.extend(aside_std::contracts());
    contracts.extend(super::masks::contracts());
    contracts.extend(super::effects::contracts());
    contracts.push(super::gradients::contract());
    contracts.extend(super::pages::contracts());
    contracts.push(super::checkpoint::contract());
    contracts.extend(super::stage::scrollbar::contracts());
    contracts.push(super::stage::interaction_appearance::contract());
    contracts.push(super::stage::image_skin::contract());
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
