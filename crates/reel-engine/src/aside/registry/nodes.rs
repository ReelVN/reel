//! Node constructors shared by native dispatch, property storage and source tools.
use super::{NativeContract, NativeParameter, NodeProperty};
use crate::aside::{
    pages, particles,
    stage::{appearance, camera, controls, flow, input, popup, scroll, scrollbar, text_input},
};
use aside_host::{Property, PropertyDocumentation, PropertySchema};
use aside_vm::bytecode::{BuiltinType, Const, Effects};

struct Fields {
    names: &'static [&'static str],
    properties: &'static [Property],
    documentation: fn(usize) -> &'static str,
}

impl Fields {
    const EMPTY: Self = Self {
        names: &[],
        properties: &[],
        documentation: |_| "",
    };

    const fn of<S: PropertySchema>() -> Self {
        Self {
            names: S::NAMES,
            properties: S::PROPERTIES,
            documentation: S::documentation,
        }
    }
}

const TOOLTIP_FIELDS: Fields = Fields {
    names: popup::TOOLTIP_NAMES,
    properties: popup::TOOLTIP_PROPERTIES,
    documentation: popup::PopupField::documentation,
};

struct NodeConstructor {
    name: &'static str,
    type_name: &'static str,
    fields: Fields,
    abi_version: u32,
    children: bool,
}

const CONSTRUCTORS: &[NodeConstructor] = &[
    NodeConstructor {
        name: "text",
        type_name: "reel::types::TextNode",
        fields: Fields::of::<appearance::TextField>(),
        abi_version: 2,
        children: false,
    },
    NodeConstructor {
        name: "text_input",
        type_name: "reel::types::TextInputNode",
        fields: Fields::of::<text_input::TextInputField>(),
        abi_version: 2,
        children: false,
    },
    NodeConstructor {
        name: "text_area",
        type_name: "reel::types::TextInputNode",
        fields: Fields::of::<text_input::TextInputField>(),
        abi_version: 2,
        children: false,
    },
    NodeConstructor {
        name: "image",
        type_name: "reel::types::ImageNode",
        fields: Fields::of::<appearance::ImageField>(),
        abi_version: 3,
        children: false,
    },
    NodeConstructor {
        name: "layered_image",
        type_name: "reel::types::LayeredImageNode",
        fields: Fields {
            names: appearance::ImageField::COLOR_NAMES,
            properties: appearance::ImageField::COLOR_PROPERTIES,
            documentation: |index| {
                appearance::ImageField::documentation(appearance::ImageField::COLORS.start + index)
            },
        },
        abi_version: 4,
        children: false,
    },
    NodeConstructor {
        name: "video",
        type_name: "reel::types::VideoNode",
        fields: Fields::of::<appearance::ImageField>(),
        abi_version: 3,
        children: false,
    },
    NodeConstructor {
        name: "particles",
        type_name: "reel::types::ParticlesNode",
        fields: Fields::of::<particles::ParticleField>(),
        abi_version: 2,
        children: false,
    },
    NodeConstructor {
        name: "row",
        type_name: "reel::types::FlowNode",
        fields: Fields::of::<flow::FlowField>(),
        abi_version: 2,
        children: true,
    },
    NodeConstructor {
        name: "column",
        type_name: "reel::types::FlowNode",
        fields: Fields::of::<flow::FlowField>(),
        abi_version: 2,
        children: true,
    },
    NodeConstructor {
        name: "grid",
        type_name: "reel::types::GridNode",
        fields: Fields::of::<flow::GridField>(),
        abi_version: 2,
        children: true,
    },
    NodeConstructor {
        name: "stack",
        type_name: "reel::types::Node",
        fields: Fields::EMPTY,
        abi_version: 2,
        children: true,
    },
    NodeConstructor {
        name: "page_stack",
        type_name: "reel::types::PageStackNode",
        fields: Fields::of::<pages::PageField>(),
        abi_version: 3,
        children: false,
    },
    NodeConstructor {
        name: "tab_bar",
        type_name: "reel::types::TabBarNode",
        fields: Fields::of::<pages::TabField>(),
        abi_version: 3,
        children: false,
    },
    NodeConstructor {
        name: "cursor",
        type_name: "reel::types::Node",
        fields: Fields::EMPTY,
        abi_version: 2,
        children: true,
    },
    NodeConstructor {
        name: "button",
        type_name: "reel::types::ButtonNode",
        fields: Fields::of::<appearance::ButtonField>(),
        abi_version: 2,
        children: true,
    },
    NodeConstructor {
        name: "input",
        type_name: "reel::types::InputNode",
        fields: Fields::of::<input::InputField>(),
        abi_version: 3,
        children: true,
    },
    NodeConstructor {
        name: "slider",
        type_name: "reel::types::SliderNode",
        fields: Fields::of::<controls::SliderField>(),
        abi_version: 3,
        children: true,
    },
    NodeConstructor {
        name: "progress_bar",
        type_name: "reel::types::ProgressBarNode",
        fields: Fields::of::<controls::ProgressField>(),
        abi_version: 2,
        children: true,
    },
    NodeConstructor {
        name: "toggle",
        type_name: "reel::types::ToggleNode",
        fields: Fields::of::<controls::ToggleField>(),
        abi_version: 2,
        children: true,
    },
    NodeConstructor {
        name: "checkbox",
        type_name: "reel::types::ToggleNode",
        fields: Fields::of::<controls::ToggleField>(),
        abi_version: 2,
        children: true,
    },
    NodeConstructor {
        name: "radio",
        type_name: "reel::types::RadioNode",
        fields: Fields::of::<controls::RadioField>(),
        abi_version: 2,
        children: true,
    },
    NodeConstructor {
        name: "scroll",
        type_name: "reel::types::ScrollNode",
        fields: Fields::of::<scroll::ScrollField>(),
        abi_version: 2,
        children: true,
    },
    NodeConstructor {
        name: "scrollbar",
        type_name: "reel::types::ScrollBarNode",
        fields: Fields::of::<scrollbar::ScrollBarField>(),
        abi_version: 2,
        children: false,
    },
    NodeConstructor {
        name: "popup",
        type_name: "reel::types::PopupNode",
        fields: Fields::of::<popup::PopupField>(),
        abi_version: 2,
        children: true,
    },
    NodeConstructor {
        name: "tooltip",
        type_name: "reel::types::TooltipNode",
        fields: TOOLTIP_FIELDS,
        abi_version: 2,
        children: true,
    },
    NodeConstructor {
        name: "camera",
        type_name: "reel::types::CameraNode",
        fields: Fields::of::<camera::CameraField>(),
        abi_version: 3,
        children: true,
    },
    NodeConstructor {
        name: "camera_plane",
        type_name: "reel::types::CameraPlaneNode",
        fields: Fields::of::<camera::PlaneField>(),
        abi_version: 2,
        children: true,
    },
];

fn find(symbol: &str) -> Option<&'static NodeConstructor> {
    let name = symbol.strip_prefix("reel::")?;
    CONSTRUCTORS.iter().find(|node| node.name == name)
}

pub(in crate::aside) fn node_constructors() -> impl Iterator<Item = (&'static str, &'static str)> {
    CONSTRUCTORS.iter().map(|node| (node.name, node.type_name))
}

pub(in crate::aside) fn node_type(symbol: &str) -> Option<&'static str> {
    match symbol {
        "reel::list" | "reel::view" => Some("reel::types::Node"),
        _ => find(symbol).map(|node| node.type_name),
    }
}

pub(in crate::aside) fn is_node_constructor(symbol: &str) -> bool {
    node_type(symbol).is_some()
}

pub(in crate::aside) fn node_prefix(symbol: &str) -> &'static [&'static str] {
    find(symbol).map_or(&[], |node| node.fields.names)
}

pub(in crate::aside) fn node_properties(symbol: &str) -> Vec<PropertyDocumentation> {
    let Some(node) = find(symbol) else {
        return Vec::new();
    };
    node.fields
        .properties
        .iter()
        .enumerate()
        .map(|(index, property)| PropertyDocumentation {
            property,
            markdown: (node.fields.documentation)(index),
        })
        .collect()
}

pub(super) fn contracts() -> impl Iterator<Item = NativeContract> {
    CONSTRUCTORS.iter().map(|node| {
        let mut parameters = if node.name == "particles" {
            particles::parameters()
        } else {
            node.fields
                .properties
                .iter()
                .map(Property::parameter)
                .collect()
        };
        parameters.extend(NodeProperty::PROPERTIES.iter().map(Property::parameter));
        if matches!(node.name, "image" | "video") {
            // Append the warp pair after layout so earlier positional calls still work.
            parameters[appearance::ImageField::Warp.index()..].rotate_left(2);
        }
        if node.name == "layered_image" {
            // Keep the original positional layout arguments immediately after layers.
            parameters.rotate_left(node.fields.properties.len());
            parameters.insert(
                0,
                NativeParameter {
                    name: "layers".into(),
                    ty: BuiltinType::Any,
                    default: None,
                },
            );
        }
        // The shared property schema validates the resolved value after binding.
        for parameter in &mut parameters {
            parameter.ty = BuiltinType::Any;
            match (node.name, parameter.name.as_str()) {
                ("page_stack" | "tab_bar", "items")
                | ("text", "value")
                | ("image" | "video", "source") => parameter.default = None,
                ("progress_bar", "background") => {
                    parameter.default = Some(Const::Utf8("#303845".into()));
                }
                ("popup", "modal") | ("camera", "clip") => {
                    parameter.default = Some(Const::Bool(true));
                }
                _ => {}
            }
        }
        if node.children {
            parameters.push(NativeParameter {
                name: "children".into(),
                ty: BuiltinType::Any,
                default: Some(Const::Null),
            });
        }
        NativeContract {
            standard_derived_commit: false,
            read_only_leaf: None,
            rest: None,
            symbol: format!("reel::{}", node.name),
            abi_version: node.abi_version,
            parameters,
            result: BuiltinType::Any,
            effects: Effects(Effects::ALLOCATE | Effects::WRITE | Effects::HOST),
            required_capabilities: vec!["reel.stage".into()],
        }
    })
}
