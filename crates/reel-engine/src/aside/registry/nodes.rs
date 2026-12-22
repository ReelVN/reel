//! Node constructors shared by native dispatch, property storage and source tools.
use super::{
    NativeContract, NativeParameter, NodeProperty, nullable, optional, required, stage_command,
};
use crate::aside::stage::shape::Shape;
use aside_host::{Property, PropertySchema};
use aside_vm::bytecode::{BuiltinType, Const};

/// A registered stage constructor and its stable script and save identities.
pub(in crate::aside) struct NodeConstructor {
    pub symbol: &'static str,
    pub type_name: &'static str,
    pub shape: Shape,
    // Only nodes restored without a view factory have a logical save kind.
    pub saved_kind: Option<&'static str>,
    abi_version: u32,
    pub children: bool,
}

impl NodeConstructor {
    const fn with_children(self) -> Self {
        Self {
            children: true,
            ..self
        }
    }

    const fn unsaved(self) -> Self {
        Self {
            saved_kind: None,
            ..self
        }
    }
}

// The same stable name identifies the script symbol and its logical save kind.
// Keep both qualified names static so lookup and capture need no formatting.
macro_rules! node {
    ($name:literal, $shape:ident, $ty:literal, $abi:literal) => {
        NodeConstructor {
            symbol: concat!("reel::", $name),
            type_name: concat!("reel::types::", $ty),
            shape: Shape::$shape,
            saved_kind: Some(concat!("reel.", $name)),
            abi_version: $abi,
            children: false,
        }
    };
}

pub(in crate::aside) const NODE_CONSTRUCTORS: &[NodeConstructor] = &[
    node!("text", Text, "TextNode", 2),
    node!("text_input", TextInput, "TextInputNode", 2),
    node!("text_area", TextArea, "TextInputNode", 2),
    node!("image", Image, "ImageNode", 4),
    node!("layered_image", LayeredImage, "LayeredImageNode", 5),
    node!("video", Video, "VideoNode", 4),
    node!("particles", Particles, "ParticlesNode", 2).unsaved(),
    node!("row", Row, "FlowNode", 2).with_children(),
    node!("column", Column, "FlowNode", 2).with_children(),
    node!("grid", Grid, "GridNode", 2).with_children(),
    node!("stack", Stack, "Node", 2).with_children(),
    node!("page_stack", PageStack, "PageStackNode", 3).unsaved(),
    node!("tab_bar", TabBar, "TabBarNode", 3).unsaved(),
    node!("cursor", Cursor, "Node", 2).with_children(),
    node!("button", Button, "ButtonNode", 2).with_children(),
    node!("input", Input, "InputNode", 3).with_children(),
    node!("slider", Slider, "SliderNode", 3).with_children(),
    node!("progress_bar", ProgressBar, "ProgressBarNode", 2).with_children(),
    node!("toggle", Switch, "ToggleNode", 2).with_children(),
    node!("checkbox", Checkbox, "ToggleNode", 2).with_children(),
    node!("radio", Radio, "RadioNode", 2).with_children(),
    node!("scroll", Scroll, "ScrollNode", 2).with_children(),
    node!("scrollbar", ScrollBar, "ScrollBarNode", 2).unsaved(),
    node!("popup", Popup, "PopupNode", 2).with_children(),
    node!("tooltip", Tooltip, "TooltipNode", 2).with_children(),
    node!("camera", Camera, "CameraNode", 3).with_children(),
    node!("camera_plane", CameraPlane, "CameraPlaneNode", 2).with_children(),
];

pub(in crate::aside) fn node_constructor(symbol: &str) -> Option<&'static NodeConstructor> {
    NODE_CONSTRUCTORS.iter().find(|node| node.symbol == symbol)
}

pub(in crate::aside) fn is_node_constructor(symbol: &str) -> bool {
    matches!(symbol, "reel::list" | "reel::view") || node_constructor(symbol).is_some()
}

// Node properties may be bound to reactive values. Their schemas validate the
// resolved values, so the VM accepts any input type at the call boundary.
fn bound_property(property: &Property) -> NativeParameter {
    NativeParameter {
        ty: BuiltinType::Any,
        ..property.parameter()
    }
}

pub(super) fn factory_contracts() -> [NativeContract; 2] {
    let factory = |symbol: &str, mut parameters: Vec<NativeParameter>| {
        parameters.extend(NodeProperty::PROPERTIES.iter().map(bound_property));
        NativeContract {
            abi_version: 2,
            ..stage_command(symbol, parameters)
        }
    };
    [
        factory(
            "reel::list",
            vec![
                required("items"),
                required("key"),
                required("build"),
                optional("virtual", Const::Bool(false)),
            ],
        ),
        factory("reel::view", vec![required("build")]),
    ]
}

pub(super) fn contracts() -> impl Iterator<Item = NativeContract> {
    NODE_CONSTRUCTORS.iter().map(|node| {
        let properties = node.shape.fields().properties;
        let mut parameters =
            Vec::with_capacity(properties.len() + NodeProperty::PROPERTIES.len() + 1);
        if node.shape == Shape::LayeredImage {
            parameters.push(required("layers"));
        }
        parameters.extend(
            properties
                .iter()
                .chain(NodeProperty::PROPERTIES)
                .map(bound_property),
        );
        for parameter in &mut parameters {
            match (node.shape, parameter.name.as_str()) {
                (Shape::PageStack | Shape::TabBar, "items")
                | (Shape::Text, "value")
                | (Shape::Image | Shape::Video | Shape::Particles, "source") => {
                    parameter.default = None
                }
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
            parameters.push(nullable("children"));
        }
        NativeContract {
            abi_version: node.abi_version,
            ..stage_command(node.symbol, parameters)
        }
    })
}
