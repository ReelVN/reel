//! Node constructors shared by native dispatch, property storage and source tools.
use super::{NativeContract, NativeParameter, NodeProperty};
use crate::aside::{
    particles,
    stage::{appearance, shape::Shape},
};
use aside_host::{Property, PropertyDocumentation, PropertySchema};
use aside_vm::bytecode::{BuiltinType, Const, Effects};

struct NodeConstructor {
    name: &'static str,
    type_name: &'static str,
    shape: Shape,
    abi_version: u32,
    children: bool,
}

const CONSTRUCTORS: &[NodeConstructor] = &[
    NodeConstructor {
        name: "text",
        type_name: "reel::types::TextNode",
        shape: Shape::Text,
        abi_version: 2,
        children: false,
    },
    NodeConstructor {
        name: "text_input",
        type_name: "reel::types::TextInputNode",
        shape: Shape::TextInput,
        abi_version: 2,
        children: false,
    },
    NodeConstructor {
        name: "text_area",
        type_name: "reel::types::TextInputNode",
        shape: Shape::TextArea,
        abi_version: 2,
        children: false,
    },
    NodeConstructor {
        name: "image",
        type_name: "reel::types::ImageNode",
        shape: Shape::Image,
        abi_version: 3,
        children: false,
    },
    NodeConstructor {
        name: "layered_image",
        type_name: "reel::types::LayeredImageNode",
        shape: Shape::LayeredImage,
        abi_version: 4,
        children: false,
    },
    NodeConstructor {
        name: "video",
        type_name: "reel::types::VideoNode",
        shape: Shape::Video,
        abi_version: 3,
        children: false,
    },
    NodeConstructor {
        name: "particles",
        type_name: "reel::types::ParticlesNode",
        shape: Shape::Particles,
        abi_version: 2,
        children: false,
    },
    NodeConstructor {
        name: "row",
        type_name: "reel::types::FlowNode",
        shape: Shape::Row,
        abi_version: 2,
        children: true,
    },
    NodeConstructor {
        name: "column",
        type_name: "reel::types::FlowNode",
        shape: Shape::Column,
        abi_version: 2,
        children: true,
    },
    NodeConstructor {
        name: "grid",
        type_name: "reel::types::GridNode",
        shape: Shape::Grid,
        abi_version: 2,
        children: true,
    },
    NodeConstructor {
        name: "stack",
        type_name: "reel::types::Node",
        shape: Shape::Stack,
        abi_version: 2,
        children: true,
    },
    NodeConstructor {
        name: "page_stack",
        type_name: "reel::types::PageStackNode",
        shape: Shape::PageStack,
        abi_version: 3,
        children: false,
    },
    NodeConstructor {
        name: "tab_bar",
        type_name: "reel::types::TabBarNode",
        shape: Shape::TabBar,
        abi_version: 3,
        children: false,
    },
    NodeConstructor {
        name: "cursor",
        type_name: "reel::types::Node",
        shape: Shape::Cursor,
        abi_version: 2,
        children: true,
    },
    NodeConstructor {
        name: "button",
        type_name: "reel::types::ButtonNode",
        shape: Shape::Button,
        abi_version: 2,
        children: true,
    },
    NodeConstructor {
        name: "input",
        type_name: "reel::types::InputNode",
        shape: Shape::Input,
        abi_version: 3,
        children: true,
    },
    NodeConstructor {
        name: "slider",
        type_name: "reel::types::SliderNode",
        shape: Shape::Slider,
        abi_version: 3,
        children: true,
    },
    NodeConstructor {
        name: "progress_bar",
        type_name: "reel::types::ProgressBarNode",
        shape: Shape::ProgressBar,
        abi_version: 2,
        children: true,
    },
    NodeConstructor {
        name: "toggle",
        type_name: "reel::types::ToggleNode",
        shape: Shape::Switch,
        abi_version: 2,
        children: true,
    },
    NodeConstructor {
        name: "checkbox",
        type_name: "reel::types::ToggleNode",
        shape: Shape::Checkbox,
        abi_version: 2,
        children: true,
    },
    NodeConstructor {
        name: "radio",
        type_name: "reel::types::RadioNode",
        shape: Shape::Radio,
        abi_version: 2,
        children: true,
    },
    NodeConstructor {
        name: "scroll",
        type_name: "reel::types::ScrollNode",
        shape: Shape::Scroll,
        abi_version: 2,
        children: true,
    },
    NodeConstructor {
        name: "scrollbar",
        type_name: "reel::types::ScrollBarNode",
        shape: Shape::ScrollBar,
        abi_version: 2,
        children: false,
    },
    NodeConstructor {
        name: "popup",
        type_name: "reel::types::PopupNode",
        shape: Shape::Popup,
        abi_version: 2,
        children: true,
    },
    NodeConstructor {
        name: "tooltip",
        type_name: "reel::types::TooltipNode",
        shape: Shape::Tooltip,
        abi_version: 2,
        children: true,
    },
    NodeConstructor {
        name: "camera",
        type_name: "reel::types::CameraNode",
        shape: Shape::Camera,
        abi_version: 3,
        children: true,
    },
    NodeConstructor {
        name: "camera_plane",
        type_name: "reel::types::CameraPlaneNode",
        shape: Shape::CameraPlane,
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

pub(in crate::aside) fn node_constructor(symbol: &str) -> Option<(Shape, &'static str)> {
    find(symbol).map(|node| (node.shape, node.type_name))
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
    find(symbol).map_or(&[], |node| node.shape.fields().names)
}

pub(in crate::aside) fn node_properties(symbol: &str) -> Vec<PropertyDocumentation> {
    let Some(node) = find(symbol) else {
        return Vec::new();
    };
    let fields = node.shape.fields();
    fields
        .properties
        .iter()
        .enumerate()
        .map(|(index, property)| PropertyDocumentation {
            property,
            markdown: (fields.documentation)(index),
        })
        .collect()
}

pub(super) fn contracts() -> impl Iterator<Item = NativeContract> {
    CONSTRUCTORS.iter().map(|node| {
        let properties = node.shape.fields().properties;
        let mut parameters = if node.shape == Shape::Particles {
            particles::parameters()
        } else {
            properties.iter().map(Property::parameter).collect()
        };
        parameters.extend(NodeProperty::PROPERTIES.iter().map(Property::parameter));
        if matches!(node.shape, Shape::Image | Shape::Video) {
            // Append the warp pair after layout so earlier positional calls still work.
            parameters[appearance::ImageField::Warp.index()..].rotate_left(2);
        }
        if node.shape == Shape::LayeredImage {
            // Keep the original positional layout arguments immediately after layers.
            parameters.rotate_left(properties.len());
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
            match (node.shape, parameter.name.as_str()) {
                (Shape::PageStack | Shape::TabBar, "items")
                | (Shape::Text, "value")
                | (Shape::Image | Shape::Video, "source") => parameter.default = None,
                (Shape::ProgressBar, "background") => {
                    parameter.default = Some(Const::Utf8("#303845".into()));
                }
                (Shape::Popup, "modal") | (Shape::Camera, "clip") => {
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
