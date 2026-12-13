use super::stage::NodeProperty;
use aside_host::PropertySchema;
pub(super) use aside_host::{NativeContract, NativeParameter};
use aside_vm::bytecode::{self as bc, BuiltinType, Effects};

pub(super) const IMAGE_PREFIX: &[&str] = super::stage::appearance::ImageField::NAMES;

mod nodes;
pub(super) use nodes::{
    is_node_constructor, node_constructor, node_constructors, node_prefix, node_properties,
    node_type,
};

pub(super) fn contracts() -> Vec<NativeContract> {
    let mut contracts: Vec<_> = [
        ("narrator", "text", BuiltinType::Any, BuiltinType::Any),
        ("choose", "options", BuiltinType::Array, BuiltinType::String),
    ]
    .into_iter()
    .map(|(name, parameter, input, result)| NativeContract {
        standard_derived_commit: false,
        read_only_leaf: None,
        rest: None,
        symbol: format!("reel::{name}"),
        abi_version: if name == "narrator" { 3 } else { 1 },
        parameters: {
            let mut parameters = vec![NativeParameter {
                name: parameter.into(),
                ty: input,
                default: None,
            }];
            if name == "narrator" {
                parameters.push(NativeParameter {
                    name: "history".into(),
                    ty: BuiltinType::Any,
                    default: Some(bc::Const::Bool(true)),
                });
                parameters.push(NativeParameter {
                    name: "reveal_skippable".into(),
                    ty: BuiltinType::Bool,
                    default: Some(bc::Const::Bool(true)),
                });
                parameters.push(NativeParameter {
                    name: "wait".into(),
                    ty: BuiltinType::Bool,
                    default: Some(bc::Const::Bool(true)),
                });
                parameters.push(NativeParameter {
                    name: "voice".into(),
                    ty: BuiltinType::Any,
                    default: Some(bc::Const::Null),
                });
                parameters.push(NativeParameter {
                    name: "voice_volume".into(),
                    ty: BuiltinType::Any,
                    default: Some(bc::Const::Int(1)),
                });
                parameters.push(NativeParameter {
                    name: "portrait".into(),
                    ty: BuiltinType::Any,
                    default: Some(bc::Const::Null),
                });
            }
            parameters
        },
        result,
        effects: Effects::ALL,
        required_capabilities: capabilities(),
    })
    .collect();
    for (name, fields) in [
        ("info", &[][..]),
        (
            "configure",
            &["width", "height", "fullscreen", "vsync", "owner"][..],
        ),
    ] {
        contracts.push(NativeContract {
            standard_derived_commit: false,
            read_only_leaf: None,
            rest: None,
            symbol: format!("reel::window::{name}"),
            abi_version: 1,
            parameters: fields
                .iter()
                .map(|field| NativeParameter {
                    name: (*field).into(),
                    ty: BuiltinType::Any,
                    default: Some(bc::Const::Null),
                })
                .collect(),
            result: BuiltinType::Any,
            effects: Effects(
                Effects::ALLOCATE
                    | Effects::HOST
                    | if name == "configure" {
                        Effects::WRITE
                    } else {
                        0
                    },
            ),
            required_capabilities: vec![],
        });
    }
    for (name, fields) in [
        ("pointer", &[][..]),
        ("input", &[][..]),
        ("move_pointer", &["x", "y", "owner"][..]),
        ("focus", &["target", "owner", "visibility"][..]),
    ] {
        contracts.push(NativeContract {
            standard_derived_commit: false,
            read_only_leaf: None,
            rest: None,
            symbol: format!("reel::stage::{name}"),
            abi_version: 1,
            parameters: fields
                .iter()
                .map(|field| NativeParameter {
                    name: (*field).into(),
                    ty: BuiltinType::Any,
                    default: match (name, *field) {
                        ("focus", "owner") => Some(bc::Const::Null),
                        ("focus", "visibility") => Some(bc::Const::Utf8("show".into())),
                        _ => None,
                    },
                })
                .collect(),
            result: BuiltinType::Any,
            effects: Effects(
                Effects::ALLOCATE
                    | if matches!(name, "move_pointer" | "focus") {
                        Effects::WRITE | Effects::HOST
                    } else {
                        0
                    },
            ),
            required_capabilities: vec!["reel.stage".into()],
        });
    }
    for (symbol, parameters, effects) in [
        (
            "character",
            vec![
                ("name", BuiltinType::String, None),
                ("id", BuiltinType::Any, Some(bc::Const::Null)),
            ],
            Effects::ALLOCATE,
        ),
        (
            "character::line",
            vec![
                ("character", BuiltinType::Any, None),
                ("text", BuiltinType::Any, None),
                ("history", BuiltinType::Any, Some(bc::Const::Bool(true))),
            ],
            Effects::ALLOCATE,
        ),
        (
            "character::speak",
            vec![
                ("character", BuiltinType::Any, None),
                ("text", BuiltinType::Any, None),
                ("history", BuiltinType::Any, Some(bc::Const::Bool(true))),
                (
                    "reveal_skippable",
                    BuiltinType::Bool,
                    Some(bc::Const::Bool(true)),
                ),
                ("wait", BuiltinType::Bool, Some(bc::Const::Bool(true))),
                ("voice", BuiltinType::Any, Some(bc::Const::Null)),
                ("voice_volume", BuiltinType::Any, Some(bc::Const::Int(1))),
                ("portrait", BuiltinType::Any, Some(bc::Const::Null)),
            ],
            Effects::ALL.0,
        ),
        (
            "say",
            vec![
                ("lines", BuiltinType::Array, None),
                (
                    "reveal_skippable",
                    BuiltinType::Bool,
                    Some(bc::Const::Bool(true)),
                ),
                ("wait", BuiltinType::Bool, Some(bc::Const::Bool(true))),
                ("voice", BuiltinType::Any, Some(bc::Const::Null)),
                ("voice_volume", BuiltinType::Any, Some(bc::Const::Int(1))),
                ("portrait", BuiltinType::Any, Some(bc::Const::Null)),
            ],
            Effects::ALL.0,
        ),
        (
            "speech::append",
            vec![
                ("speech", BuiltinType::Any, None),
                ("text", BuiltinType::Any, None),
                ("history", BuiltinType::Any, Some(bc::Const::Bool(true))),
                ("wait", BuiltinType::Bool, Some(bc::Const::Bool(true))),
                ("voice", BuiltinType::Any, Some(bc::Const::Null)),
                ("voice_volume", BuiltinType::Any, Some(bc::Const::Int(1))),
            ],
            Effects::ALL.0,
        ),
        (
            "speech::note_history",
            vec![
                ("speech", BuiltinType::Any, None),
                ("data", BuiltinType::Any, None),
            ],
            Effects::ALLOCATE | Effects::WRITE | Effects::HOST,
        ),
        (
            "speech::wait",
            vec![("speech", BuiltinType::Any, None)],
            Effects::ALL.0,
        ),
        (
            "speech::revealed",
            vec![("speech", BuiltinType::Any, None)],
            Effects::ALL.0,
        ),
    ] {
        contracts.push(NativeContract {
            standard_derived_commit: false,
            read_only_leaf: None,
            rest: None,
            symbol: format!("reel::{symbol}"),
            abi_version: match symbol {
                "character::speak" => 3,
                "speech::append" => 2,
                _ => 1,
            },
            parameters: parameters
                .into_iter()
                .map(|(name, ty, default)| NativeParameter {
                    name: name.into(),
                    ty,
                    default,
                })
                .collect(),
            result: BuiltinType::Any,
            effects: Effects(effects),
            required_capabilities: capabilities(),
        });
    }
    contracts.extend(nodes::contracts());
    for (symbol, parameters, effects) in [
        ("reel::game::exit", vec![], Effects::WRITE | Effects::HOST),
        (
            "reel::game::start",
            vec!["entry"],
            Effects::WRITE | Effects::HOST,
        ),
        ("reel::game::dialogue", vec![], Effects::ALLOCATE),
        ("reel::game::choice", vec![], Effects::ALLOCATE),
        ("reel::game::history", vec![], Effects::ALLOCATE),
        ("reel::game::reading", vec![], Effects::ALLOCATE),
        (
            "reel::reading::pause",
            vec!["reading", "paused"],
            Effects::ALLOCATE | Effects::WRITE | Effects::HOST,
        ),
        (
            "reel::dialogue::clear",
            vec!["dialogue"],
            Effects::ALLOCATE | Effects::WRITE | Effects::HOST,
        ),
        (
            "reel::choice::select",
            vec!["choice", "id"],
            Effects::WRITE | Effects::HOST,
        ),
    ] {
        contracts.push(NativeContract {
            standard_derived_commit: false,
            read_only_leaf: None,
            rest: None,
            symbol: symbol.into(),
            abi_version: 1,
            parameters: parameters
                .into_iter()
                .map(|name| NativeParameter {
                    name: name.into(),
                    ty: BuiltinType::Any,
                    default: None,
                })
                .collect(),
            result: BuiltinType::Any,
            effects: Effects(effects),
            required_capabilities: vec![],
        });
    }
    contracts.push(NativeContract {
        standard_derived_commit: false,
        read_only_leaf: None,
        rest: None,
        symbol: "reel::game::record".into(),
        abi_version: 2,
        parameters: vec![
            NativeParameter {
                name: "text".into(),
                ty: BuiltinType::Any,
                default: None,
            },
            NativeParameter {
                name: "speaker".into(),
                ty: BuiltinType::Any,
                default: Some(bc::Const::Null),
            },
            NativeParameter {
                name: "voice".into(),
                ty: BuiltinType::Any,
                default: Some(bc::Const::Null),
            },
            NativeParameter {
                name: "portrait".into(),
                ty: BuiltinType::Any,
                default: Some(bc::Const::Null),
            },
        ],
        result: BuiltinType::Null,
        effects: Effects(Effects::ALLOCATE | Effects::WRITE | Effects::HOST),
        required_capabilities: capabilities(),
    });
    contracts.push(NativeContract {
        standard_derived_commit: false,
        read_only_leaf: None,
        rest: None,
        symbol: "reel::game::replay_voice".into(),
        abi_version: 1,
        parameters: vec![
            NativeParameter {
                name: "voice".into(),
                ty: BuiltinType::Any,
                default: None,
            },
            NativeParameter {
                name: "owner".into(),
                ty: BuiltinType::Any,
                default: Some(bc::Const::Null),
            },
        ],
        result: BuiltinType::Null,
        effects: Effects(Effects::ALLOCATE | Effects::WRITE | Effects::HOST),
        required_capabilities: capabilities(),
    });
    let mut view_parameters = vec![NativeParameter {
        name: "build".into(),
        ty: BuiltinType::Any,
        default: None,
    }];
    let mut list_parameters: Vec<_> = ["items", "key", "build"]
        .into_iter()
        .map(|name| NativeParameter {
            name: name.into(),
            ty: BuiltinType::Any,
            default: None,
        })
        .collect();
    list_parameters.push(NativeParameter {
        name: "virtual".into(),
        ty: BuiltinType::Bool,
        default: Some(bc::Const::Bool(false)),
    });
    list_parameters.extend(NodeProperty::PROPERTIES.iter().map(|p| p.parameter()));
    for parameter in &mut list_parameters {
        parameter.ty = BuiltinType::Any;
    }
    contracts.push(NativeContract {
        standard_derived_commit: false,
        read_only_leaf: None,
        rest: None,
        symbol: "reel::list".into(),
        abi_version: 2,
        parameters: list_parameters,
        result: BuiltinType::Any,
        effects: Effects(Effects::ALLOCATE | Effects::WRITE | Effects::HOST),
        required_capabilities: vec!["reel.stage".into()],
    });
    view_parameters.extend(NodeProperty::PROPERTIES.iter().map(|p| p.parameter()));
    for parameter in &mut view_parameters {
        parameter.ty = BuiltinType::Any;
    }
    contracts.push(NativeContract {
        standard_derived_commit: false,
        read_only_leaf: None,
        rest: None,
        symbol: "reel::view".into(),
        abi_version: 2,
        parameters: view_parameters,
        result: BuiltinType::Any,
        effects: Effects(Effects::ALLOCATE | Effects::WRITE | Effects::HOST),
        required_capabilities: vec!["reel.stage".into()],
    });
    contracts.push(NativeContract {
        standard_derived_commit: false,
        read_only_leaf: None,
        rest: None,
        symbol: "reel::when".into(),
        abi_version: 1,
        parameters: vec![
            NativeParameter {
                name: "predicate".into(),
                ty: BuiltinType::Any,
                default: None,
            },
            NativeParameter {
                name: "owner".into(),
                ty: BuiltinType::Any,
                default: Some(bc::Const::Null),
            },
        ],
        result: BuiltinType::Any,
        effects: Effects(Effects::ALLOCATE | Effects::WRITE | Effects::HOST),
        required_capabilities: vec!["reel.stage".into()],
    });
    contracts.push(NativeContract {
        standard_derived_commit: false,
        read_only_leaf: None,
        rest: None,
        symbol: "reel::when::evaluate".into(),
        abi_version: 1,
        parameters: vec![NativeParameter {
            name: "predicate".into(),
            ty: BuiltinType::Any,
            default: None,
        }],
        result: BuiltinType::Bool,
        effects: Effects(Effects::ALLOCATE),
        required_capabilities: vec!["reel.stage".into()],
    });
    contracts.push(NativeContract {
        standard_derived_commit: true,
        read_only_leaf: None,
        rest: None,
        symbol: "reel::derive".into(),
        abi_version: 1,
        parameters: vec![NativeParameter {
            name: "compute".into(),
            ty: BuiltinType::Any,
            default: None,
        }],
        result: BuiltinType::Any,
        effects: Effects(Effects::ALLOCATE),
        required_capabilities: vec![],
    });
    contracts.push(NativeContract {
        standard_derived_commit: false,
        read_only_leaf: None,
        rest: None,
        symbol: "reel::model".into(),
        abi_version: 1,
        parameters: vec![NativeParameter {
            name: "defaults".into(),
            ty: BuiltinType::Any,
            default: None,
        }],
        result: BuiltinType::Any,
        effects: Effects(Effects::ALLOCATE),
        required_capabilities: vec![],
    });
    contracts.push(NativeContract {
        standard_derived_commit: false,
        read_only_leaf: None,
        rest: None,
        symbol: "reel::unbind".into(),
        abi_version: 1,
        parameters: vec![NativeParameter {
            name: "property".into(),
            ty: BuiltinType::Any,
            default: None,
        }],
        result: BuiltinType::Any,
        effects: Effects(Effects::WRITE),
        required_capabilities: vec![],
    });
    contracts.push(NativeContract {
        standard_derived_commit: false,
        read_only_leaf: None,
        rest: None,
        symbol: "reel::stage::replace".into(),
        abi_version: 1,
        parameters: vec![NativeParameter {
            name: "root".into(),
            ty: BuiltinType::Any,
            default: None,
        }],
        result: BuiltinType::Null,
        effects: Effects(Effects::WRITE | Effects::HOST),
        required_capabilities: vec!["reel.stage".into()],
    });
    contracts.push(NativeContract {
        standard_derived_commit: false,
        read_only_leaf: None,
        rest: None,
        symbol: "reel::game::configure".into(),
        abi_version: 3,
        parameters: [
            "title",
            "width",
            "height",
            "fonts",
            "text_speed",
            "frame_rate",
            "history_limit",
            "history_bytes",
        ]
        .into_iter()
        .map(|name| NativeParameter {
            name: name.into(),
            ty: BuiltinType::Any,
            default: Some(bc::Const::Null),
        })
        .collect(),
        result: BuiltinType::Null,
        effects: Effects(Effects::ALLOCATE | Effects::WRITE | Effects::HOST),
        required_capabilities: vec!["reel.stage".into()],
    });
    let parameter = |name: &str, default| NativeParameter {
        name: name.into(),
        ty: BuiltinType::Any,
        default,
    };
    contracts.push(NativeContract {
        standard_derived_commit: false,
        read_only_leaf: None,
        rest: None,
        symbol: "reel::stage::capture".into(),
        abi_version: 1,
        parameters: vec![
            parameter("width", Some(bc::Const::Null)),
            parameter("height", Some(bc::Const::Null)),
            parameter("owner", Some(bc::Const::Null)),
        ],
        result: BuiltinType::Any,
        effects: Effects(Effects::ALLOCATE | Effects::WRITE | Effects::HOST),
        required_capabilities: vec!["reel.stage".into()],
    });
    contracts.push(NativeContract {
        standard_derived_commit: false,
        read_only_leaf: None,
        rest: None,
        symbol: "reel::assets::read".into(),
        abi_version: 1,
        parameters: vec![
            parameter("path", None),
            parameter("owner", Some(bc::Const::Null)),
        ],
        result: BuiltinType::Any,
        effects: Effects(Effects::ALLOCATE | Effects::WRITE | Effects::HOST),
        required_capabilities: vec!["reel.assets".into()],
    });
    contracts.push(NativeContract {
        standard_derived_commit: false,
        read_only_leaf: None,
        rest: None,
        symbol: "reel::assets::prefetch".into(),
        abi_version: 1,
        parameters: vec![parameter("sources", None)],
        result: BuiltinType::Null,
        effects: Effects(Effects::ALLOCATE | Effects::WRITE | Effects::HOST),
        required_capabilities: vec!["reel.assets".into()],
    });
    for (name, parameters) in [
        (
            "save",
            vec![
                parameter("slot", None),
                parameter("title", Some(bc::Const::Null)),
                parameter("thumbnail", Some(bc::Const::Null)),
            ],
        ),
        ("load", vec![parameter("slot", None)]),
        ("jump", vec![parameter("group", None)]),
        (
            "copy",
            vec![parameter("source", None), parameter("destination", None)],
        ),
        ("delete", vec![parameter("slot", None)]),
        ("thumbnail", vec![parameter("slot", None)]),
        ("list", vec![]),
    ] {
        contracts.push(NativeContract {
            standard_derived_commit: false,
            read_only_leaf: None,
            rest: None,
            symbol: format!("reel::saves::{name}"),
            abi_version: 1,
            parameters,
            result: BuiltinType::Any,
            effects: Effects(Effects::ALLOCATE | Effects::WRITE | Effects::HOST),
            required_capabilities: vec![],
        });
    }
    contracts.push(NativeContract {
        standard_derived_commit: false,
        read_only_leaf: None,
        rest: None,
        symbol: "reel::saves::can_capture".into(),
        abi_version: 1,
        parameters: vec![],
        result: BuiltinType::Bool,
        effects: Effects(Effects::HOST),
        required_capabilities: vec![],
    });
    for (name, argument, result, effects) in [
        ("can_jump", "group", BuiltinType::Bool, Effects::HOST),
        (
            "track_history",
            "enabled",
            BuiltinType::Null,
            Effects::HOST | Effects::WRITE,
        ),
    ] {
        contracts.push(NativeContract {
            standard_derived_commit: false,
            read_only_leaf: None,
            rest: None,
            symbol: format!("reel::saves::{name}"),
            abi_version: 1,
            parameters: vec![parameter(argument, None)],
            result,
            effects: Effects(effects),
            required_capabilities: vec![],
        });
    }
    for (name, parameters) in [
        (
            "read",
            vec![
                parameter("key", None),
                parameter("default", Some(bc::Const::Null)),
            ],
        ),
        (
            "write",
            vec![parameter("key", None), parameter("value", None)],
        ),
        ("delete", vec![parameter("key", None)]),
    ] {
        contracts.push(NativeContract {
            standard_derived_commit: false,
            read_only_leaf: None,
            rest: None,
            symbol: format!("reel::persistent::{name}"),
            abi_version: 1,
            parameters,
            result: BuiltinType::Any,
            effects: Effects(Effects::ALLOCATE | Effects::WRITE | Effects::HOST),
            required_capabilities: vec![],
        });
    }
    for (name, parameters, waits) in [
        (
            "queue",
            vec![
                parameter("activity", None),
                parameter("source", None),
                parameter("start", Some(bc::Const::Int(0))),
                parameter("end", Some(bc::Const::Null)),
                parameter("looping", Some(bc::Const::Bool(false))),
                parameter("loop_start", Some(bc::Const::Int(0))),
                parameter("loop_end", Some(bc::Const::Null)),
            ],
            false,
        ),
        (
            "play",
            vec![
                parameter("source", None),
                parameter("looping", Some(bc::Const::Bool(false))),
                parameter("volume", Some(bc::Const::FloatBits(1_f64.to_bits()))),
                parameter("owner", Some(bc::Const::Null)),
                parameter("group", Some(bc::Const::Utf8("effects".into()))),
                parameter("pan", Some(bc::Const::Int(0))),
                parameter("fade_in", Some(bc::Const::Int(0))),
                parameter("start", Some(bc::Const::Int(0))),
                parameter("end", Some(bc::Const::Null)),
                parameter("loop_start", Some(bc::Const::Int(0))),
                parameter("loop_end", Some(bc::Const::Null)),
                parameter("paused", Some(bc::Const::Bool(false))),
                parameter("rate", Some(bc::Const::Int(1))),
                parameter("skip", Some(bc::Const::Utf8("keep".into()))),
            ],
            false,
        ),
        (
            "volume",
            vec![
                parameter("activity", None),
                parameter("value", None),
                parameter("duration", Some(bc::Const::Int(0))),
            ],
            false,
        ),
        (
            "group_volume",
            vec![
                parameter("group", None),
                parameter("value", Some(bc::Const::Null)),
                parameter("duration", Some(bc::Const::Int(0))),
            ],
            false,
        ),
        (
            "duck",
            vec![
                parameter("activity", None),
                parameter("by", None),
                parameter("gain", None),
                parameter("attack", Some(bc::Const::Int(0))),
                parameter("release", Some(bc::Const::Int(0))),
            ],
            false,
        ),
        (
            "pan",
            vec![
                parameter("activity", None),
                parameter("value", None),
                parameter("duration", Some(bc::Const::Int(0))),
            ],
            false,
        ),
        (
            "rate",
            vec![
                parameter("activity", None),
                parameter("value", None),
                parameter("duration", Some(bc::Const::Int(0))),
            ],
            false,
        ),
        (
            "stop",
            vec![
                parameter("activity", None),
                parameter("fade", Some(bc::Const::Int(0))),
            ],
            false,
        ),
        ("await", vec![parameter("activity", None)], true),
    ] {
        contracts.push(NativeContract {
            standard_derived_commit: false,
            read_only_leaf: None,
            rest: None,
            symbol: format!("reel::audio::{name}"),
            abi_version: if matches!(name, "play" | "group_volume") {
                2
            } else {
                1
            },
            parameters,
            result: if name == "queue" {
                BuiltinType::Null
            } else {
                BuiltinType::Any
            },
            effects: Effects(
                Effects::ALLOCATE
                    | Effects::WRITE
                    | Effects::HOST
                    | if waits { Effects::WAIT } else { 0 },
            ),
            required_capabilities: vec!["reel.audio".into()],
        });
    }
    contracts.push(NativeContract {
        standard_derived_commit: false,
        read_only_leaf: None,
        rest: None,
        symbol: "reel::video::play".into(),
        abi_version: 1,
        parameters: vec![
            parameter("node", None),
            parameter("looping", Some(bc::Const::Bool(false))),
            parameter("volume", Some(bc::Const::Int(1))),
            parameter("start", Some(bc::Const::Int(0))),
            parameter("end", Some(bc::Const::Null)),
            parameter("owner", Some(bc::Const::Null)),
            parameter("paused", Some(bc::Const::Bool(false))),
        ],
        result: BuiltinType::Any,
        effects: Effects(Effects::ALLOCATE | Effects::WRITE | Effects::HOST),
        required_capabilities: vec!["reel.stage".into()],
    });
    for (name, parameters, result, effects) in [
        (
            "position",
            vec![parameter("activity", None)],
            BuiltinType::Float,
            Effects::ALLOCATE,
        ),
        (
            "level",
            vec![parameter("activity", None)],
            BuiltinType::Float,
            Effects::HOST,
        ),
        (
            "seek",
            vec![parameter("activity", None), parameter("seconds", None)],
            BuiltinType::Null,
            Effects::ALLOCATE | Effects::WRITE | Effects::HOST,
        ),
        (
            "at",
            vec![parameter("activity", None), parameter("seconds", None)],
            BuiltinType::Any,
            Effects::ALLOCATE | Effects::WRITE | Effects::HOST,
        ),
        (
            "started",
            vec![parameter("activity", None)],
            BuiltinType::Any,
            Effects::ALLOCATE | Effects::WRITE | Effects::HOST,
        ),
    ] {
        contracts.push(NativeContract {
            standard_derived_commit: false,
            read_only_leaf: None,
            rest: None,
            symbol: format!("reel::playback::{name}"),
            abi_version: 1,
            parameters,
            result,
            effects: Effects(effects),
            required_capabilities: vec!["reel.media".into()],
        });
    }
    for (symbol, parameters) in [
        ("reel::game::clear_read_progress", vec![]),
        (
            "reel::reading::clear_history",
            vec![
                parameter("reading", None),
                parameter("keep_last", Some(bc::Const::Int(0))),
            ],
        ),
    ] {
        contracts.push(NativeContract {
            standard_derived_commit: false,
            read_only_leaf: None,
            rest: None,
            symbol: symbol.into(),
            abi_version: 1,
            parameters,
            result: if symbol == "reel::reading::clear_history" {
                BuiltinType::Any
            } else {
                BuiltinType::Null
            },
            effects: Effects(Effects::ALLOCATE | Effects::WRITE | Effects::HOST),
            required_capabilities: vec![],
        });
    }
    contracts.push(NativeContract {
        standard_derived_commit: false,
        read_only_leaf: None,
        rest: None,
        symbol: "reel::reading::set_auto".into(),
        abi_version: 1,
        parameters: vec![
            parameter("reading", None),
            parameter("enabled", Some(bc::Const::Null)),
            parameter("delay", Some(bc::Const::Null)),
            parameter("condition", Some(bc::Const::Null)),
        ],
        result: BuiltinType::Any,
        effects: Effects(Effects::ALLOCATE | Effects::WRITE | Effects::HOST),
        required_capabilities: vec![],
    });
    contracts.push(NativeContract {
        standard_derived_commit: false,
        read_only_leaf: None,
        rest: None,
        symbol: "reel::reading::set_skip".into(),
        abi_version: 1,
        parameters: vec![
            parameter("reading", None),
            parameter("enabled", None),
            parameter("unread", Some(bc::Const::Bool(false))),
            parameter("after_choices", Some(bc::Const::Bool(false))),
        ],
        result: BuiltinType::Any,
        effects: Effects(Effects::ALLOCATE | Effects::WRITE | Effects::HOST),
        required_capabilities: vec![],
    });
    let mut tween = vec![
        parameter("target", None),
        parameter("duration", Some(bc::Const::FloatBits(0.3_f64.to_bits()))),
        NativeParameter {
            name: "easing".into(),
            ty: BuiltinType::Any,
            default: Some(bc::Const::Utf8("linear".into())),
        },
    ];
    tween.extend(
        NodeProperty::PROPERTIES
            .iter()
            .filter(|p| p.animatable)
            .map(|p| parameter(p.name, Some(bc::Const::Null))),
    );
    for (_, properties) in super::stage::animation_prefixes() {
        tween.extend(
            properties
                .iter()
                .filter(|p| p.animatable)
                .map(|p| parameter(p.name, Some(bc::Const::Null))),
        );
    }
    // Preserve the pre-warp positional argument for the start values.
    let from_index = tween
        .iter()
        .position(|field| field.name == "warp_weight")
        .expect("image animation fields are registered");
    tween.insert(from_index, parameter("from", Some(bc::Const::Null)));
    for (name, parameters, waits) in [
        ("tween", tween, false),
        (
            "warp_field",
            vec![
                parameter("columns", None),
                parameter("rows", None),
                parameter("sample", None),
            ],
            false,
        ),
        (
            "motion",
            vec![
                parameter("target", None),
                parameter("to", None),
                parameter("duration", Some(bc::Const::FloatBits(0.3_f64.to_bits()))),
                parameter("easing", Some(bc::Const::Utf8("linear".into()))),
                parameter("from", Some(bc::Const::Null)),
            ],
            false,
        ),
        (
            "blend_pose",
            vec![
                parameter("target", None),
                parameter("base", None),
                parameter("layer", None),
                parameter("weight", None),
                parameter("additive", Some(bc::Const::Bool(false))),
            ],
            false,
        ),
        (
            "spring",
            vec![
                parameter("target", None),
                parameter("follow", None),
                parameter("frequency", Some(bc::Const::FloatBits(3.0_f64.to_bits()))),
                parameter("damping", Some(bc::Const::FloatBits(0.65_f64.to_bits()))),
            ],
            false,
        ),
        (
            "keyframes",
            vec![
                parameter("target", None),
                parameter("frames", None),
                parameter("easing", Some(bc::Const::Utf8("linear".into()))),
            ],
            false,
        ),
        (
            "stage::show",
            vec![parameter("parent", None), parameter("build", None)],
            true,
        ),
        (
            "stage::transition",
            vec![
                parameter("change", None),
                parameter("target", Some(bc::Const::Null)),
                parameter("duration", Some(bc::Const::FloatBits(0.3_f64.to_bits()))),
                parameter("easing", Some(bc::Const::Utf8("linear".into()))),
                parameter("mask", Some(bc::Const::Null)),
                parameter(
                    "mask_softness",
                    Some(bc::Const::FloatBits(0.06_f64.to_bits())),
                ),
                parameter("mask_invert", Some(bc::Const::Bool(false))),
                parameter("mask_x", Some(bc::Const::Int(0))),
                parameter("mask_y", Some(bc::Const::Int(0))),
                parameter("owner", Some(bc::Const::Null)),
                parameter("skip", Some(bc::Const::Utf8("keep".into()))),
            ],
            true,
        ),
        (
            "scope",
            vec![
                parameter("body", None),
                parameter("owner", Some(bc::Const::Null)),
            ],
            true,
        ),
        (
            "reading",
            vec![
                parameter("body", None),
                parameter("owner", Some(bc::Const::Null)),
            ],
            true,
        ),
        (
            "scope::spawn",
            vec![parameter("scope", None), parameter("work", None)],
            false,
        ),
        (
            "scope::add",
            vec![
                parameter("scope", None),
                parameter("parent", None),
                parameter("node", None),
                parameter("index", Some(bc::Const::Null)),
            ],
            false,
        ),
        (
            "scope::override",
            vec![
                parameter("scope", None),
                parameter("node", None),
                parameter("properties", None),
            ],
            false,
        ),
        ("scope::cancel", vec![parameter("scope", None)], false),
        ("scope::wait", vec![parameter("scope", None)], true),
        (
            "scope::finish",
            vec![
                parameter("scope", None),
                parameter("value", Some(bc::Const::Null)),
            ],
            false,
        ),
        ("override::remove", vec![parameter("token", None)], false),
        (
            "scope::offset",
            vec![
                parameter("scope", None),
                parameter("node", None),
                parameter("x", Some(bc::Const::Int(0))),
                parameter("y", Some(bc::Const::Int(0))),
            ],
            false,
        ),
        (
            "scope::prefetch",
            vec![parameter("scope", None), parameter("sources", None)],
            false,
        ),
        ("delay", vec![parameter("seconds", None)], false),
        (
            "wait",
            vec![
                parameter("seconds", None),
                parameter("owner", Some(bc::Const::Null)),
                parameter("paused", Some(bc::Const::Bool(false))),
                parameter("skip", Some(bc::Const::Utf8("keep".into()))),
            ],
            false,
        ),
        (
            "clock",
            vec![
                parameter("interval", Some(bc::Const::Int(1))),
                parameter("owner", Some(bc::Const::Null)),
                parameter("paused", Some(bc::Const::Bool(false))),
            ],
            false,
        ),
        (
            "action::run",
            vec![
                parameter("action", None),
                parameter("owner", Some(bc::Const::Null)),
                parameter("paused", Some(bc::Const::Bool(false))),
                parameter("skip", Some(bc::Const::Utf8("keep".into()))),
            ],
            false,
        ),
        ("activity::await", vec![parameter("activity", None)], true),
        ("clock::next", vec![parameter("clock", None)], true),
        ("stage::frame_sample", vec![], false),
        (
            "stage::presented",
            vec![parameter("owner", Some(bc::Const::Null))],
            false,
        ),
        (
            "stage::geometry",
            vec![
                parameter("node", None),
                parameter("relative_to", Some(bc::Const::Null)),
                parameter("owner", Some(bc::Const::Null)),
            ],
            false,
        ),
        (
            "scroll::reveal_child",
            vec![
                parameter("viewport", None),
                parameter("node", None),
                parameter("margin_start", Some(bc::Const::Int(0))),
                parameter("margin_end", Some(bc::Const::Int(0))),
                parameter("duration", Some(bc::Const::Int(0))),
                parameter("easing", Some(bc::Const::Utf8("out".into()))),
                parameter("owner", Some(bc::Const::Null)),
            ],
            true,
        ),
        (
            "completion",
            vec![parameter("owner", Some(bc::Const::Null))],
            false,
        ),
        (
            "list::scroll_to",
            vec![
                parameter("list", None),
                parameter("key", None),
                parameter("align", Some(bc::Const::Utf8("nearest".into()))),
            ],
            false,
        ),
        ("completion::await", vec![parameter("result", None)], true),
        (
            "completion::resolve",
            vec![
                parameter("result", None),
                parameter("value", Some(bc::Const::Null)),
            ],
            false,
        ),
        (
            "completion::reject",
            vec![parameter("result", None), parameter("error", None)],
            false,
        ),
        ("completion::cancel", vec![parameter("result", None)], false),
        (
            "spawn",
            vec![
                parameter("work", None),
                parameter("owner", Some(bc::Const::Null)),
            ],
            false,
        ),
        ("task::cancel", vec![parameter("task", None)], false),
        (
            "repeat",
            vec![
                parameter("action", None),
                parameter("times", Some(bc::Const::Null)),
            ],
            false,
        ),
        ("activity::pause", vec![parameter("activity", None)], false),
        ("activity::resume", vec![parameter("activity", None)], false),
        ("activity::stop", vec![parameter("activity", None)], false),
        ("activity::finish", vec![parameter("activity", None)], false),
    ] {
        contracts.push(NativeContract {
            standard_derived_commit: false,
            read_only_leaf: None,
            rest: None,
            symbol: format!("reel::{name}"),
            abi_version: match name {
                "tween" => 3,
                "stage::transition" => 2,
                _ => 1,
            },
            parameters,
            result: BuiltinType::Any,
            effects: Effects(
                Effects::ALLOCATE
                    | Effects::WRITE
                    | Effects::HOST
                    | if waits { Effects::WAIT } else { 0 },
            ),
            required_capabilities: vec!["reel.stage".into()],
        });
    }
    for name in ["sequence", "parallel"] {
        contracts.push(NativeContract {
            standard_derived_commit: false,
            read_only_leaf: None,
            rest: Some("actions".into()),
            symbol: format!("reel::{name}"),
            abi_version: 1,
            parameters: vec![],
            result: BuiltinType::Any,
            effects: Effects(Effects::ALLOCATE | Effects::HOST),
            required_capabilities: vec!["reel.stage".into()],
        });
    }
    contracts.extend(super::stage::bindings().map(|binding| binding.contract));
    contracts.extend(super::stage::configure::contracts());
    contracts.extend(super::stage::text_input::contracts());
    contracts.push(NativeContract {
        standard_derived_commit: false,
        read_only_leaf: None,
        rest: None,
        symbol: "reel::log".into(),
        abi_version: 1,
        parameters: vec![NativeParameter {
            name: "text".into(),
            ty: BuiltinType::String,
            default: None,
        }],
        result: BuiltinType::Null,
        effects: Effects(Effects::HOST),
        required_capabilities: vec![],
    });
    contracts.push(NativeContract {
        standard_derived_commit: false,
        read_only_leaf: None,
        rest: None,
        symbol: "reel::rich".into(),
        abi_version: 1,
        parameters: vec![parameter("markup", None)],
        result: BuiltinType::Any,
        effects: Effects(Effects::ALLOCATE),
        required_capabilities: vec![],
    });
    contracts.push(NativeContract {
        standard_derived_commit: false,
        read_only_leaf: None,
        rest: None,
        symbol: "reel::rich_escape".into(),
        abi_version: 1,
        parameters: vec![parameter("text", None)],
        result: BuiltinType::String,
        effects: Effects(Effects::ALLOCATE),
        required_capabilities: vec![],
    });
    contracts.push(NativeContract {
        standard_derived_commit: false,
        read_only_leaf: None,
        rest: None,
        symbol: "reel::rich_concat".into(),
        abi_version: 1,
        parameters: vec![parameter("left", None), parameter("right", None)],
        result: BuiltinType::Any,
        effects: Effects(Effects::ALLOCATE),
        required_capabilities: vec![],
    });
    for (symbol, parameters, effects, result) in [
        (
            "reel::tr",
            vec![
                parameter("source", None),
                parameter("translations", Some(bc::Const::Null)),
                parameter("params", Some(bc::Const::Null)),
                parameter("locale", Some(bc::Const::Null)),
            ],
            Effects::ALLOCATE,
            BuiltinType::String,
        ),
        (
            "reel::localization::load",
            vec![
                parameter("locale", None),
                parameter("source", Some(bc::Const::Null)),
            ],
            Effects::ALL.0,
            BuiltinType::Null,
        ),
        (
            "reel::localization::set_locale",
            vec![parameter("locale", None)],
            Effects::ALL.0,
            BuiltinType::Null,
        ),
        (
            "reel::localization::locale",
            vec![],
            Effects::ALLOCATE,
            BuiltinType::String,
        ),
    ] {
        contracts.push(NativeContract {
            standard_derived_commit: false,
            read_only_leaf: None,
            rest: None,
            symbol: symbol.into(),
            abi_version: 1,
            parameters,
            result,
            effects: Effects(effects),
            required_capabilities: vec![],
        });
    }
    contracts.push(NativeContract {
        standard_derived_commit: false,
        read_only_leaf: None,
        rest: None,
        symbol: "reel::emit".into(),
        abi_version: 2,
        parameters: super::particles::emission_parameters(),
        result: BuiltinType::Any,
        effects: Effects(Effects::ALLOCATE | Effects::WRITE | Effects::HOST),
        required_capabilities: vec!["reel.stage".into()],
    });
    contracts.extend(aside_std::contracts());
    contracts.extend(super::masks::contracts());
    contracts.extend(super::effects::contracts());
    contracts.extend(super::gradients::contracts());
    contracts.extend(super::pages::contracts());
    contracts.extend(super::checkpoint::contracts());
    contracts.extend(super::stage::scrollbar::contracts());
    contracts.extend(super::stage::interaction_appearance::contracts());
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
