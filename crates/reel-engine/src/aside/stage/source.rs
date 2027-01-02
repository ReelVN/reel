//! The same node property declarations feed constructor types and named host types.
use super::{
    shape::{Fields, Shape},
    *,
};
use aside_compiler::semantic::TypeHint;
use aside_host::{
    PropertyDocumentation,
    source::{Api, Member, NamedType, named, nullable, number},
};

fn bindable(ty: TypeHint) -> TypeHint {
    if ty == TypeHint::Any {
        ty
    } else {
        TypeHint::Union(vec![ty, TypeHint::Named("binding".into())])
    }
}
fn property(owner: &str, doc: PropertyDocumentation) -> Member {
    let mut member = Member::property(owner, doc);
    member.write_type = member.write_type.map(bindable);
    member
}

const VIDEO_SOURCE: aside_host::Property = aside_host::Property {
    writable: false,
    doc_type: Some(|| TypeHint::String),
    ..appearance::ImageField::PROPERTIES[appearance::ImageField::Source.index()]
};

pub(super) fn properties(shape: Option<Shape>) -> Vec<PropertyDocumentation> {
    let specific = shape.map_or(Fields::EMPTY, Shape::fields);
    let prefix = specific.properties.len();
    let mut properties = Vec::with_capacity(prefix + NodeProperty::PROPERTIES.len());
    for fields in [specific, Fields::of::<NodeProperty>()] {
        for (index, property) in fields.properties.iter().enumerate() {
            let doc = if shape.is_some_and(|shape| shape.is_video_source(properties.len())) {
                PropertyDocumentation {
                    property: &VIDEO_SOURCE,
                    markdown: "The video asset path. The property is read-only after construction.",
                }
            } else {
                PropertyDocumentation {
                    property,
                    markdown: (fields.documentation)(index),
                }
            };
            properties.push(doc);
        }
    }
    if matches!(shape, Some(Shape::TextInput | Shape::TextArea)) {
        let shared = &mut properties[prefix..];
        shared[NodeProperty::TextGradient.index()].markdown =
            "Editable text has no gradient. Omit this property or use null.";
        shared[NodeProperty::WritingMode.index()].markdown =
            "Editable text uses horizontal_tb writing mode.";
        shared[NodeProperty::RevealFades.index()].markdown =
            "Editable text has no reveal fades. Omit this property or use null or an empty array.";
    }
    properties
}

pub(in crate::aside) fn describe(api: &mut Api) {
    api.refine(
        "reel::warp_field",
        TypeHint::Array,
        &[
            ("columns", TypeHint::Int),
            ("rows", TypeHint::Int),
            (
                "sample",
                TypeHint::Callable(
                    vec![TypeHint::Float; 2],
                    Box::new(TypeHint::Tuple(vec![number(); 2])),
                ),
            ),
        ],
    );
    let node_name = "reel::types::Node";
    let node = named(node_name);
    for symbol in ["reel::node::add", "reel::node::move"] {
        let result = node.clone();
        api.refine(
            symbol,
            result,
            &[("receiver", node.clone()), ("child", node.clone())],
        );
        api.native_mut(symbol).returns_parameter("child");
    }
    api.refine(
        "reel::node::reparent",
        node.clone(),
        &[("receiver", node.clone()), ("parent", node.clone())],
    );
    api.native_mut("reel::node::reparent")
        .returns_parameter("receiver");
    for symbol in ["reel::node::remove", "reel::node::clear"] {
        api.refine(symbol, TypeHint::Null, &[("receiver", node.clone())]);
    }
    api.refine(
        "reel::node::input_value",
        TypeHint::Float,
        &[("receiver", named("reel::types::InputNode"))],
    );
    let mut members = NodeProperty::PROPERTIES
        .iter()
        .enumerate()
        .map(|(index, field)| {
            property(
                node_name,
                PropertyDocumentation {
                    property: field,
                    markdown: NodeProperty::documentation(index),
                },
            )
        })
        .collect::<Vec<_>>();
    for (index, &name) in interaction::Field::NAMES.iter().enumerate() {
        members.push(Member::field(
            node_name,
            name,
            TypeHint::Bool,
            None,
            interaction::Field::documentation(index),
            Some(aside_vm::bytecode::Const::Bool(false)),
        ));
    }
    for name in ["add", "remove", "clear", "move", "reparent"] {
        members.push(Member::method(
            api.native(&format!("reel::node::{name}"))
                .clone()
                .bound(name),
        ));
    }
    let base = NamedType::new(
        node_name,
        "A stage node with shared layout, appearance, input feedback and tree methods.",
        members,
    );
    api.types.push(base.clone());
    for constructor in registry::NODE_CONSTRUCTORS {
        let symbol = constructor.symbol;
        let shape = constructor.shape;
        let type_name = shape.type_name();
        let property_docs = properties(Some(shape));
        let prefix = shape.prefix();
        let declaration = api.native_mut(symbol);
        declaration.property_group(
            &format!("{} properties", type_name.rsplit("::").next().unwrap()),
            property_docs[..prefix].iter(),
        );
        declaration.property_group("Node properties", property_docs[prefix..].iter());
        let mut hints = property_docs
            .iter()
            .map(|doc| {
                let ty = match (
                    matches!(shape, Shape::TextInput | Shape::TextArea),
                    doc.property.name,
                ) {
                    (true, "text_gradient") => TypeHint::Null,
                    (true, "writing_mode") => TypeHint::StringLiteral("horizontal_tb".into()),
                    _ => doc.property.source_type(),
                };
                (
                    doc.property.name,
                    if doc.property.writable {
                        bindable(ty)
                    } else {
                        ty
                    },
                )
            })
            .collect::<Vec<_>>();
        if constructor.children {
            hints.push(("children", nullable(TypeHint::Array)));
        }
        api.refine(symbol, named(type_name), &hints);
        if type_name == node_name || api.types.iter().any(|ty| ty.name == type_name) {
            continue;
        }
        let mut members = property_docs
            .into_iter()
            .take(prefix)
            .map(|doc| property(type_name, doc))
            .collect::<Vec<_>>();
        let declaration = api.native(symbol);
        for member in &mut members {
            member.declaration.property_default = declaration
                .parameter_defaults
                .get(&member.declaration.symbol.name)
                .and_then(aside_host::source::ParameterDefault::value)
                .cloned();
        }
        if shape == Shape::Input {
            members.push(Member::method(
                api.native("reel::node::input_value").clone().bound("value"),
            ));
        }
        if shape == Shape::Scroll {
            api.refine(
                "reel::scroll::reveal_child",
                nullable(named("reel::types::Activity")),
                &[
                    ("viewport", named(type_name)),
                    ("node", node.clone()),
                    ("margin_start", number()),
                    ("margin_end", number()),
                    ("duration", number()),
                    (
                        "easing",
                        TypeHint::Union(vec![TypeHint::String, named("std::math::Curve")]),
                    ),
                    ("owner", crate::aside::scopes::owner_type()),
                ],
            );
            members.push(Member::method(
                api.native("reel::scroll::reveal_child")
                    .clone()
                    .bound("reveal_child"),
            ));
            for (name, documentation) in scroll::METRICS {
                members.push(Member::field(
                    type_name,
                    name,
                    TypeHint::Float,
                    None,
                    documentation,
                    Some(aside_vm::bytecode::Const::FloatBits(0f64.to_bits())),
                ));
            }
        }
        if shape == Shape::TextInput {
            text_input::describe(api, &mut members);
        }
        if shape == Shape::Video {
            api.refine(
                "reel::video::play",
                named("reel::types::Playback"),
                &[
                    ("node", named(type_name)),
                    ("looping", TypeHint::Bool),
                    ("volume", number()),
                    ("start", number()),
                    ("end", nullable(number())),
                    ("owner", crate::aside::scopes::owner_type()),
                    ("paused", TypeHint::Bool),
                    ("rate", number()),
                    ("cover", nullable(TypeHint::String)),
                ],
            );
            members.push(Member::method(
                api.native("reel::video::play").clone().bound("play"),
            ));
        }
        api.types.push(
            NamedType::new(type_name, &api.native(symbol).documentation, members).extends(&base),
        );
    }
    let shared = properties(None);
    let hints = NodeProperty::PROPERTIES
        .iter()
        .map(|property| (property.name, bindable(property.source_type())))
        .collect::<Vec<_>>();
    for symbol in ["reel::list", "reel::view"] {
        api.refine(symbol, node.clone(), &hints);
        api.native_mut(symbol)
            .property_group("Node properties", &shared);
    }
    api.refine("reel::stage::replace", TypeHint::Null, &[("root", node)]);
    api.refine(
        "reel::layered_image",
        named("reel::types::LayeredImageNode"),
        &[("layers", bindable(TypeHint::Array))],
    );
}
