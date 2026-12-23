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
    pub shape: Shape,
    // Only nodes restored without a view factory have a logical save kind.
    saved_kind: Option<&'static str>,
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

// Derive direct lookups from the same declaration as the ordered constructor
// list. Field capture and restoration must not scan the list for every edge.
macro_rules! constructors {
    ($($name:literal => $shape:ident($ty:literal, $abi:literal) $(.$flag:ident())?,)+) => {
        enum ConstructorIndex { $($shape,)+ }

        pub(in crate::aside) const NODE_CONSTRUCTORS: &[NodeConstructor] = &[
            $(NodeConstructor {
                symbol: concat!("reel::", $name),
                shape: Shape::$shape,
                saved_kind: Some(concat!("reel.", $name)),
                abi_version: $abi,
                children: false,
            }$(.$flag())?,)+
        ];

        impl Shape {
            pub(in crate::aside) fn from_constructor(symbol: &str) -> Option<Self> {
                match symbol {
                    $(concat!("reel::", $name) => Some(Self::$shape),)+
                    _ => None,
                }
            }

            pub(in crate::aside) fn type_name(self) -> &'static str {
                match self {
                    $(Self::$shape => concat!("reel::types::", $ty),)+
                    // list(virtual: true) has no separate script constructor.
                    Self::VirtualList => "reel::types::VirtualListNode",
                }
            }

            pub(in crate::aside) fn from_saved_kind(kind: &str) -> Option<Self> {
                let index = match kind {
                    $(concat!("reel.", $name) => ConstructorIndex::$shape,)+
                    _ => return None,
                };
                let node = &NODE_CONSTRUCTORS[index as usize];
                node.saved_kind.map(|_| node.shape)
            }

            pub(in crate::aside) fn saved_kind(self) -> Option<&'static str> {
                let index = match self {
                    $(Shape::$shape => ConstructorIndex::$shape,)+
                    Shape::VirtualList => return None,
                };
                NODE_CONSTRUCTORS[index as usize].saved_kind
            }
        }
    };
}

constructors! {
    "text" => Text("TextNode", 2),
    "text_input" => TextInput("TextInputNode", 2),
    "text_area" => TextArea("TextInputNode", 2),
    "image" => Image("ImageNode", 4),
    "layered_image" => LayeredImage("LayeredImageNode", 5),
    "video" => Video("VideoNode", 4),
    "particles" => Particles("ParticlesNode", 2).unsaved(),
    "row" => Row("FlowNode", 2).with_children(),
    "column" => Column("FlowNode", 2).with_children(),
    "grid" => Grid("GridNode", 2).with_children(),
    "stack" => Stack("Node", 2).with_children(),
    "page_stack" => PageStack("PageStackNode", 3).unsaved(),
    "tab_bar" => TabBar("TabBarNode", 3).unsaved(),
    "cursor" => Cursor("Node", 2).with_children(),
    "button" => Button("ButtonNode", 2).with_children(),
    "input" => Input("InputNode", 3).with_children(),
    "slider" => Slider("SliderNode", 3).with_children(),
    "progress_bar" => ProgressBar("ProgressBarNode", 2).with_children(),
    "toggle" => Switch("ToggleNode", 2).with_children(),
    "checkbox" => Checkbox("ToggleNode", 2).with_children(),
    "radio" => Radio("RadioNode", 2).with_children(),
    "scroll" => Scroll("ScrollNode", 2).with_children(),
    "scrollbar" => ScrollBar("ScrollBarNode", 2).unsaved(),
    "popup" => Popup("PopupNode", 2).with_children(),
    "tooltip" => Tooltip("TooltipNode", 2).with_children(),
    "camera" => Camera("CameraNode", 3).with_children(),
    "camera_plane" => CameraPlane("CameraPlaneNode", 2).with_children(),
}

pub(in crate::aside) fn is_node_constructor(symbol: &str) -> bool {
    matches!(symbol, "reel::list" | "reel::view") || Shape::from_constructor(symbol).is_some()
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
