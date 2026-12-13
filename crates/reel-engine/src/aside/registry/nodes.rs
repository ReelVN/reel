//! Node constructors shared by native dispatch, property storage and source tools.
use super::{NativeContract, NativeParameter, NodeProperty};
use crate::aside::{
    particles,
    stage::{appearance, shape::Shape},
};
use aside_host::{Property, PropertySchema};
use aside_vm::bytecode::{BuiltinType, Const, Effects};

/// A registered stage constructor and its stable script and save identities.
pub(in crate::aside) struct NodeConstructor {
    pub name: &'static str,
    pub type_name: &'static str,
    pub shape: Shape,
    // Only nodes restored without a view factory have a logical save kind.
    pub saved_kind: Option<&'static str>,
    abi_version: u32,
    pub children: bool,
}

pub(in crate::aside) const NODE_CONSTRUCTORS: &[NodeConstructor] = &[
    NodeConstructor {
        name: "text",
        type_name: "reel::types::TextNode",
        shape: Shape::Text,
        saved_kind: Some("reel.text"),
        abi_version: 2,
        children: false,
    },
    NodeConstructor {
        name: "text_input",
        type_name: "reel::types::TextInputNode",
        shape: Shape::TextInput,
        saved_kind: Some("reel.text_input"),
        abi_version: 2,
        children: false,
    },
    NodeConstructor {
        name: "text_area",
        type_name: "reel::types::TextInputNode",
        shape: Shape::TextArea,
        saved_kind: Some("reel.text_area"),
        abi_version: 2,
        children: false,
    },
    NodeConstructor {
        name: "image",
        type_name: "reel::types::ImageNode",
        shape: Shape::Image,
        saved_kind: Some("reel.image"),
        abi_version: 3,
        children: false,
    },
    NodeConstructor {
        name: "layered_image",
        type_name: "reel::types::LayeredImageNode",
        shape: Shape::LayeredImage,
        saved_kind: Some("reel.layered_image"),
        abi_version: 4,
        children: false,
    },
    NodeConstructor {
        name: "video",
        type_name: "reel::types::VideoNode",
        shape: Shape::Video,
        saved_kind: Some("reel.video"),
        abi_version: 3,
        children: false,
    },
    NodeConstructor {
        name: "particles",
        type_name: "reel::types::ParticlesNode",
        shape: Shape::Particles,
        saved_kind: None,
        abi_version: 2,
        children: false,
    },
    NodeConstructor {
        name: "row",
        type_name: "reel::types::FlowNode",
        shape: Shape::Row,
        saved_kind: Some("reel.row"),
        abi_version: 2,
        children: true,
    },
    NodeConstructor {
        name: "column",
        type_name: "reel::types::FlowNode",
        shape: Shape::Column,
        saved_kind: Some("reel.column"),
        abi_version: 2,
        children: true,
    },
    NodeConstructor {
        name: "grid",
        type_name: "reel::types::GridNode",
        shape: Shape::Grid,
        saved_kind: Some("reel.grid"),
        abi_version: 2,
        children: true,
    },
    NodeConstructor {
        name: "stack",
        type_name: "reel::types::Node",
        shape: Shape::Stack,
        saved_kind: Some("reel.stack"),
        abi_version: 2,
        children: true,
    },
    NodeConstructor {
        name: "page_stack",
        type_name: "reel::types::PageStackNode",
        shape: Shape::PageStack,
        saved_kind: None,
        abi_version: 3,
        children: false,
    },
    NodeConstructor {
        name: "tab_bar",
        type_name: "reel::types::TabBarNode",
        shape: Shape::TabBar,
        saved_kind: None,
        abi_version: 3,
        children: false,
    },
    NodeConstructor {
        name: "cursor",
        type_name: "reel::types::Node",
        shape: Shape::Cursor,
        saved_kind: Some("reel.cursor"),
        abi_version: 2,
        children: true,
    },
    NodeConstructor {
        name: "button",
        type_name: "reel::types::ButtonNode",
        shape: Shape::Button,
        saved_kind: Some("reel.button"),
        abi_version: 2,
        children: true,
    },
    NodeConstructor {
        name: "input",
        type_name: "reel::types::InputNode",
        shape: Shape::Input,
        saved_kind: Some("reel.input"),
        abi_version: 3,
        children: true,
    },
    NodeConstructor {
        name: "slider",
        type_name: "reel::types::SliderNode",
        shape: Shape::Slider,
        saved_kind: Some("reel.slider"),
        abi_version: 3,
        children: true,
    },
    NodeConstructor {
        name: "progress_bar",
        type_name: "reel::types::ProgressBarNode",
        shape: Shape::ProgressBar,
        saved_kind: Some("reel.progress_bar"),
        abi_version: 2,
        children: true,
    },
    NodeConstructor {
        name: "toggle",
        type_name: "reel::types::ToggleNode",
        shape: Shape::Switch,
        saved_kind: Some("reel.toggle"),
        abi_version: 2,
        children: true,
    },
    NodeConstructor {
        name: "checkbox",
        type_name: "reel::types::ToggleNode",
        shape: Shape::Checkbox,
        saved_kind: Some("reel.checkbox"),
        abi_version: 2,
        children: true,
    },
    NodeConstructor {
        name: "radio",
        type_name: "reel::types::RadioNode",
        shape: Shape::Radio,
        saved_kind: Some("reel.radio"),
        abi_version: 2,
        children: true,
    },
    NodeConstructor {
        name: "scroll",
        type_name: "reel::types::ScrollNode",
        shape: Shape::Scroll,
        saved_kind: Some("reel.scroll"),
        abi_version: 2,
        children: true,
    },
    NodeConstructor {
        name: "scrollbar",
        type_name: "reel::types::ScrollBarNode",
        shape: Shape::ScrollBar,
        saved_kind: None,
        abi_version: 2,
        children: false,
    },
    NodeConstructor {
        name: "popup",
        type_name: "reel::types::PopupNode",
        shape: Shape::Popup,
        saved_kind: Some("reel.popup"),
        abi_version: 2,
        children: true,
    },
    NodeConstructor {
        name: "tooltip",
        type_name: "reel::types::TooltipNode",
        shape: Shape::Tooltip,
        saved_kind: Some("reel.tooltip"),
        abi_version: 2,
        children: true,
    },
    NodeConstructor {
        name: "camera",
        type_name: "reel::types::CameraNode",
        shape: Shape::Camera,
        saved_kind: Some("reel.camera"),
        abi_version: 3,
        children: true,
    },
    NodeConstructor {
        name: "camera_plane",
        type_name: "reel::types::CameraPlaneNode",
        shape: Shape::CameraPlane,
        saved_kind: Some("reel.camera_plane"),
        abi_version: 2,
        children: true,
    },
];

pub(in crate::aside) fn node_constructor(symbol: &str) -> Option<&'static NodeConstructor> {
    let name = symbol.strip_prefix("reel::")?;
    NODE_CONSTRUCTORS.iter().find(|node| node.name == name)
}

pub(in crate::aside) fn is_node_constructor(symbol: &str) -> bool {
    matches!(symbol, "reel::list" | "reel::view") || node_constructor(symbol).is_some()
}

pub(super) fn contracts() -> impl Iterator<Item = NativeContract> {
    NODE_CONSTRUCTORS.iter().map(|node| {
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
