//! The same node property declarations feed constructor types and named host types.
use super::*;
use aside_compiler::semantic::TypeHint;
use aside_host::{
    PropertyDocumentation,
    source::{Api, Member, NamedType, named, nullable},
};

fn bindable(ty: TypeHint) -> TypeHint {
    if ty == TypeHint::Any {
        ty
    } else {
        TypeHint::Union(vec![ty, TypeHint::Named("Binding".into())])
    }
}
fn property(owner: &str, doc: PropertyDocumentation) -> Member {
    let mut member = Member::property(owner, doc);
    member.write_type = member.write_type.map(bindable);
    member
}

fn schema<T: PropertySchema>() -> Vec<PropertyDocumentation> {
    T::PROPERTIES
        .iter()
        .enumerate()
        .map(|(index, property)| PropertyDocumentation {
            property,
            markdown: T::documentation(index),
        })
        .collect()
}

fn editable_text(symbol: &str) -> bool {
    matches!(symbol, "reel::text_input" | "reel::text_area")
}

pub(in crate::aside) fn properties(symbol: &str) -> Vec<PropertyDocumentation> {
    let mut properties = registry::node_properties(symbol);
    if symbol == "reel::video" {
        properties[appearance::ImageField::Source.index()].markdown =
            "The video asset path. The property is read-only after construction.";
    }
    let mut shared = schema::<NodeProperty>();
    if editable_text(symbol) {
        shared[NodeProperty::TextGradient.index()].markdown =
            "Editable text has no gradient. Omit this property or use null.";
        shared[NodeProperty::WritingMode.index()].markdown =
            "Editable text uses horizontal-tb writing mode.";
        shared[NodeProperty::RevealFades.index()].markdown =
            "Editable text has no reveal fades. Omit this property or use null or an empty array.";
    }
    properties.extend(shared);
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
                    Box::new(TypeHint::Tuple(vec![aside_host::source::number(); 2])),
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
    for (constructor, type_name) in registry::node_constructors() {
        let symbol = format!("reel::{constructor}");
        let property_docs = properties(&symbol);
        let prefix = registry::node_prefix(&symbol);
        let declaration = api.native_mut(&symbol);
        declaration.property_group(
            &format!("{} properties", type_name.rsplit("::").next().unwrap()),
            property_docs[..prefix.len()].iter(),
        );
        declaration.property_group("Node properties", property_docs[prefix.len()..].iter());
        let mut hints = property_docs
            .iter()
            .map(|doc| {
                let ty = match (editable_text(&symbol), doc.property.name) {
                    (true, "text_gradient") => TypeHint::Null,
                    (true, "writing_mode") => TypeHint::StringLiteral("horizontal-tb".into()),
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
        if api
            .native(&symbol)
            .symbol
            .signature
            .as_ref()
            .unwrap()
            .parameters
            .iter()
            .any(|p| p.name == "children")
        {
            hints.push(("children", nullable(TypeHint::Array)));
        }
        api.refine(&symbol, named(type_name), &hints);
        if constructor == "video" {
            api.refine(&symbol, named(type_name), &[("source", TypeHint::String)]);
        }
        if type_name == node_name || api.types.iter().any(|ty| ty.name == type_name) {
            continue;
        }
        let mut members = property_docs
            .into_iter()
            .take(prefix.len())
            .map(|doc| property(type_name, doc))
            .collect::<Vec<_>>();
        let declaration = api.native(&symbol);
        for member in &mut members {
            member.declaration.property_default = declaration
                .parameter_defaults
                .get(&member.declaration.symbol.name)
                .and_then(aside_host::source::ParameterDefault::value)
                .cloned();
        }
        if constructor == "input" {
            members.push(Member::method(
                api.native("reel::node::input_value").clone().bound("value"),
            ));
        }
        if constructor == "scroll" {
            api.refine(
                "reel::scroll::reveal_child",
                nullable(named("reel::types::Activity")),
                &[
                    ("viewport", named(type_name)),
                    ("node", node.clone()),
                    ("margin_start", aside_host::source::number()),
                    ("margin_end", aside_host::source::number()),
                    ("duration", aside_host::source::number()),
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
        if constructor == "text_input" {
            text_input::describe(api, &mut members);
        }
        if constructor == "video" {
            let source = members
                .iter_mut()
                .find(|member| member.declaration.symbol.name == "source")
                .unwrap();
            source.declaration.symbol.ty = TypeHint::String;
            source.write_type = None;
            api.refine(
                "reel::video::play",
                named("reel::types::Playback"),
                &[("node", named(type_name))],
            );
            members.push(Member::method(
                api.native("reel::video::play").clone().bound("play"),
            ));
        }
        api.types.push(
            NamedType::new(type_name, &api.native(&symbol).documentation, members).extends(&base),
        );
    }
    for symbol in ["reel::list", "reel::view"] {
        let hints = NodeProperty::PROPERTIES
            .iter()
            .map(|property| (property.name, bindable(property.source_type())))
            .collect::<Vec<_>>();
        api.refine(symbol, node.clone(), &hints);
        api.native_mut(symbol)
            .property_group("Node properties", &schema::<NodeProperty>());
    }
    api.refine("reel::stage::replace", TypeHint::Null, &[("root", node)]);
    api.refine(
        "reel::layered_image",
        named("reel::types::LayeredImageNode"),
        &[("layers", bindable(TypeHint::Array))],
    );
}
