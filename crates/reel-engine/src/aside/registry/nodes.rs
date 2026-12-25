//! Node constructors shared by dispatch, property storage and source tools.
use super::{
    Binding, Kind, Pure, command, NativeContract, NativeParameter, NodeProperty, nullable,
    optional, required, stage_command,
};
use crate::aside::stage::shape::Shape;
use aside_host::{Property, PropertySchema};
use aside_vm::bytecode::{BuiltinType, Const};

/// A registered stage constructor and its stable script and save identities.
pub(in crate::aside) struct NodeConstructor {
    documentation: &'static str,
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
    ($($(#[doc = $line:expr])+ $name:literal => $shape:ident($ty:literal, $abi:literal) $(.$flag:ident())?,)+) => {
        enum ConstructorIndex { $($shape,)+ }

        pub(in crate::aside) const NODE_CONSTRUCTORS: &[NodeConstructor] = &[
            $(NodeConstructor {
                documentation: aside_host::doc_comments!($($line,)+),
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
    /// Create a text node from plain or rich text. Common font, reveal, outline,
    /// shadow and layout properties apply to the same paragraph. `on_link` receives
    /// activated rich link ids; text itself creates no dialogue interaction.
    "text" => Text("TextNode", 2),
    /// Create an editable text control bound to value. `on_change` receives edits;
    /// `on_submit` handles submission. text_input is single-line; text_area is multiline.
    /// Use a writable bind reference to keep an author model synchronized.
    /// placeholder displays an empty-value hint. read_only preserves selection, copying
    /// and submission while preventing user edits. Common outline and shadow styles
    /// reuse the editor layout; selection_color and caret_color customize its marks.
    "text_input" => TextInput("TextInputNode", 2),
    /// Create an editable text control bound to value. `on_change` receives edits;
    /// `on_submit` handles submission. text_input is single-line; text_area is multiline.
    /// Use a writable bind reference to keep an author model synchronized.
    /// placeholder displays an empty-value hint. read_only preserves selection, copying
    /// and submission while preventing user edits. Common outline and shadow styles
    /// reuse the editor layout; selection_color and caret_color customize its marks.
    "text_area" => TextArea("TextInputNode", 2),
    /// Create an image node from an asset path or captured image bytes. Fit, slicing,
    /// repetition and corner colors configure its common image presentation.
    "image" => Image("ImageNode", 4),
    /// Compose a stable container from an array of image descriptors or null slots.
    /// The array, a slot or an individual image property can be a binding.
    /// Array position identifies the slot. Descriptors use image constructor fields.
    /// Reusing a slot updates its existing node. A null slot hides its previous node
    /// while retaining that node and its source; shortening the array retires its tail.
    /// Observable descriptor fields participate in dependency tracking.
    /// Each slot inherits saturation, brightness and color_offset from the container
    /// before blending. A descriptor overrides only the fields it specifies.
    /// Replacing the descriptor without an override reconnects that field.
    /// Update the container by assigning its properties or calling `with`.
    ///
    /// ```aside
    /// fn main() {
    ///     let portrait = layered_image([
    ///         {source: "body.png"},
    ///         {source: "face.png", brightness: 1.1},
    ///     ], saturation: 0);
    ///     portrait.saturation = 1;
    ///     portrait.brightness = [0.8, 0.9, 1];
    ///     portrait.color_offset = 0.05;
    ///     stage.replace(portrait);
    /// }
    /// ```
    "layered_image" => LayeredImage("LayeredImageNode", 5),
    /// Create a video image node. Its play method starts playback and returns an
    /// activity. Common image fit, clipping, transforms and masks apply to decoded
    /// frames; hiding the node leaves playback running.
    "video" => Video("VideoNode", 4),
    /// Create a particle node from an image source and deterministic seed.
    /// Emission batches are started with emit and use the ordinary node transform.
    /// size_scale multiplies every living sprite's size, including its age curve,
    /// while keeping emission positions and motion unchanged. It supports binding
    /// and tween animation through the ordinary node property system.
    "particles" => Particles("ParticlesNode", 2).unsaved(),
    /// Lay out children horizontally with common gap, padding and alignment.
    "row" => Row("FlowNode", 2).with_children(),
    /// Lay out children vertically with common gap, padding and alignment.
    "column" => Column("FlowNode", 2).with_children(),
    /// Lay out equal-width columns in source order. Set columns to the column count;
    /// column_width and row_height choose fixed track sizes. Omitted row_height
    /// follows content, while an omitted column_width shares available width.
    /// column_gap and row_gap inherit gap. Common transforms follow layout.
    "grid" => Grid("GridNode", 2).with_children(),
    /// Overlay children in declaration order. Later children paint above earlier ones.
    "stack" => Stack("Node", 2).with_children(),
    /// Keep lazily constructed pages under a common stage container. `items` is a
    /// fixed array of unique `{key, build}` records; build returns a Node. A non-null value
    /// selects its key; null hides every page. Factories may yield for VM budgets,
    /// but cannot await external work. The previous page stays projected while a
    /// new page is being constructed. Built pages survive selection and visibility
    /// changes until eviction or node retirement. Page visits, audio and previews
    /// use ordinary explicit scopes. Each page's own `visible` binding is preserved.
    /// Share a list of `{key, label, build}` records with `tab_bar` when composing both.
    ///
    /// ```aside
    /// fn main() {
    /// let selected = model({page: "sound"});
    /// let pages = page_stack(value: bind(selected.page), items: [
    ///     {key: "sound", build: || text("Sound")},
    ///     {key: "display", build: || text("Display")}
    /// ]);
    /// stage.replace(pages);
    /// }
    /// ```
    "page_stack" => PageStack("PageStackNode", 3).unsaved(),
    /// Create independently focusable native tabs over fixed unique `{key,label}`
    /// records. A list of `{key, label, build}` records can also feed `page_stack`.
    /// Share value with any page stack or authored view. Each bar has its
    /// own focus group. Horizontal/vertical arrows wrap within the bar; automatic
    /// activation selects on arrows, manual activation selects on confirmation.
    /// With `on_select`, selecting another key calls the handler with that key in
    /// `event.value`. The selected value stays under the handler's control.
    /// The handler can await a page and then assign the shared value.
    /// The optional no-wait `build: fn(TabItem) -> (Node | null)` returns custom
    /// content. A direct `|item|` lambda inherits this signature during source
    /// checking, including member access and result validation. Its read-only
    /// observable fields are `key`, `label`, `selected`, and `control: RadioNode`.
    /// The control exists before the factory runs. Use its ordinary appearance,
    /// hover and focus_visible properties with bind/derive to style custom content.
    /// The native option owns click, focus and
    /// accessibility, including a focus ring for custom manual tabs. All common
    /// node layout and appearance properties apply.
    ///
    /// ```aside
    /// fn main() {
    /// let selected = model({page: "sound"});
    /// let items = [
    ///     {key: "sound", label: "Sound", build: || text("Sound settings")},
    ///     {key: "display", label: "Display", build: || text("Display settings")}
    /// ];
    /// let pages = page_stack(value: bind(selected.page), items: items);
    /// let tabs = tab_bar(value: bind(selected.page), items: items, build: |item| {
    ///     item.control.appearance = appearance(hover: {opacity: 0.8});
    ///     row(gap: 4) {
    ///         text(bind(item.label), opacity: derive(|| if item.selected { 1 } else { 0.5 }));
    ///         text("Focused", visible: bind(item.control.focus_visible));
    ///     }
    /// });
    /// stage.replace(column { tabs; pages; });
    /// }
    /// ```
    "tab_bar" => TabBar("TabBarNode", 3).unsaved(),
    /// Place authored pointer artwork in the cursor layer. It follows the accepted
    /// pointer position, shares node properties and does not intercept input.
    "cursor" => Cursor("Node", 2).with_children(),
    /// Create a button with optional label and on_click callback. Authored children
    /// can supply its appearance; decorated:false disables built-in decoration.
    /// focus_on_pointer:false preserves keyboard focus on pointer presses;
    /// Navigation and explicit focus participation follow focusable.
    /// focusable:false excludes Tab, directional and explicit focus while
    /// preserving pointer hover, press and click interaction.
    /// The callback receives an event with this node as target.
    "button" => Button("ButtonNode", 2).with_children(),
    /// Create an input scope with `actions: {name: {bindings: ["Escape"],
    /// on_release: callback}}` and optional key, pointer or wheel callbacks.
    /// Each action chooses phase handlers or an exclusive `on_action` stream.
    /// Handlers accept zero parameters or one target/action/value/phase event.
    /// Missing handlers create no event or task; held values still update.
    /// An assigned actions dict replaces bindings and handlers together at
    /// stage synchronization; construction installs immediately. Old held actions
    /// cancel through their old handlers. Internal edits after installation do
    /// not update the map: assign a new dict. Input ownership and callback lifetime
    /// follow the node. on_key or keyboard/gamepad bindings enable focus and
    /// unfocused routing. Pointer-only scopes preserve keyboard focus.
    "input" => Input("InputNode", 3).with_children(),
    /// Create a numeric control with min, max and step. Bind value to a writable
    /// property; on_change observes committed value changes.
    "slider" => Slider("SliderNode", 3).with_children(),
    /// Show determinate progress. Bind value or max to track live state. Set the
    /// track with background and the fill with color. Children overlay the bar.
    ///
    /// ```aside
    /// fn main() {
    ///     let state = model({loaded: 3});
    ///     stage.replace(progress_bar(value: bind(state.loaded), max: 8,
    ///         width: 240, height: 20, color: "#70c9ff"));
    /// }
    /// ```
    "progress_bar" => ProgressBar("ProgressBarNode", 2).with_children(),
    /// Create a boolean control with optional label. Bind value to a writable
    /// property, and use on_change for committed changes.
    "toggle" => Switch("ToggleNode", 2).with_children(),
    /// Create a boolean control with optional label. Bind value to a writable
    /// property, and use on_change for committed changes.
    "checkbox" => Checkbox("ToggleNode", 2).with_children(),
    /// Create an option control. Selecting it writes option to the shared value
    /// binding; controls with the same binding share the selected value.
    /// Arrow navigation also discovers matching options in other virtual lists
    /// through their existing measured row requests. An interval of K unknown
    /// rows can require K logical row probes plus ordinary window construction.
    /// Only current windows and interaction pins remain mounted. Selection
    /// waits for an accepted frame.
    "radio" => Radio("RadioNode", 2).with_children(),
    /// Create a scroll viewport. axis selects scroll directions; scroll_x/y are
    /// observable offsets. follow_end follows appended content while at the end.
    /// content_align positions content smaller than the viewport.
    "scroll" => Scroll("ScrollNode", 2).with_children(),
    /// Create a native scrollbar linked to an existing ScrollNode. The bar owns
    /// stable track/thumb content slots; it borrows the viewport. Add artwork to
    /// either slot, using stretch: "both" to fill the available rectangle.
    /// Null thumb_size follows viewport/content proportion; a number fixes its
    /// logical length. Insets reserve space at the ends of its travel track.
    /// Track clicks center the thumb. Dragging follows accepted measurements as
    /// virtual rows refine the scroll range. Arrows,
    /// controller navigation, PageUp/PageDown, Home/End and accessibility range
    /// actions use the same target offset. No per-move script callback is started.
    ///
    /// ```aside
    /// fn main() {
    /// let viewport = scroll(width: 280, height: 120) {
    ///     column() { for i in 0 .. 20 { text(f"Line {i}"); } }
    /// };
    /// let bar = scrollbar(viewport, width: 16, height: 120,
    ///     visible: derive(|| viewport.max_scroll_y > 0));
    /// bar.track.background = "#28303a";
    /// bar.thumb.background = "#9daabe";
    /// stage.replace(row(gap: 8) { viewport; bar; });
    /// }
    /// ```
    "scrollbar" => ScrollBar("ScrollBarNode", 2).unsaved(),
    /// Float ordinary children beside this node's logical parent, above the scene.
    /// The parent anchors placement without measuring the popup in its flow.
    /// The floating layer uses its own opacity, blend, mask and transforms;
    /// ancestor clipping and compositing stay in the underlying layer.
    /// Defaults to modal:true. on_dismiss receives {target, reason}, where reason
    /// is outside or back; removing target closes it. Hiding or disabling an
    /// ancestor withdraws the layer. A popup without a parent stays unpresented.
    /// Dismissal follows the active modal scope.
    /// Hover tooltips use modal:false so their anchor keeps receiving pointer
    /// interaction while the popup is visible.
    ///
    /// ```aside
    /// fn main() {
    ///     let trigger = button("Options", on_click: |event| {
    ///         event.target.add(popup(placement: "bottom-start", offset: 4,
    ///             on_dismiss: |event| event.target.remove()) {
    ///             text("Click outside to close", padding: 12, background: "#303848");
    ///         });
    ///     });
    ///     stage.replace(trigger);
    /// }
    /// ```
    "popup" => Popup("PopupNode", 2).with_children(),
    /// Float passive children beside their parent while it is hovered or visibly
    /// focused. Placement flips to fit the viewport. The parent keeps input.
    ///
    /// ```aside
    /// fn main() {
    ///     stage.replace(button("Music") {
    ///         tooltip(offset: 6) { text("Listen to the soundtrack"); };
    ///     });
    /// }
    /// ```
    "tooltip" => Tooltip("TooltipNode", 2).with_children(),
    /// Create a clipped camera container. camera_x/y select the viewed world point;
    /// zoom and camera_rotation transform its ordinary children. Move camera_z
    /// toward its direct camera_plane children for perspective. Drawing and input
    /// share the transform; the common x/y properties place the viewport.
    "camera" => Camera("CameraNode", 3).with_children(),
    /// A container projected at a distance when it is a direct camera child.
    /// Plane distance and camera motion change scale without reordering children.
    /// Outside a camera the container behaves like an ordinary stack.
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

pub(super) fn factories() -> [Binding; 2] {
    let factory = |symbol: &str, mut parameters: Vec<NativeParameter>| {
        parameters.extend(NodeProperty::PROPERTIES.iter().map(bound_property));
        NativeContract {
            abi_version: 2,
            ..stage_command(symbol, parameters)
        }
    };
    [
        declare!(
            /// Create a keyed list from `items()`, `key(item)` and `build(row)`.
            /// The builder receives observable row fields `value` and `index`. The editor
            /// infers inline callback parameter types from known `items()` elements.
            /// Keys must be unique: scalars preserve their type, strings compare by content, and other
            /// objects compare by identity. Stable keys retain mounted rows through reordering.
            /// With `virtual: true`, mount the nearest enclosing scroll's visible window and
            /// navigation targets through ordinary containers, accounting for their layout,
            /// transforms and clipping. An empty viewport retains only pinned targets.
            /// Retire rows outside that window. Keep persistent row state in the
            /// item model because remounting creates fresh row nodes. The returned
            /// VirtualListNode exposes scroll_to(key, align: "nearest"). Key indexing
            /// and duplicate validation use bounded native continuations, including
            /// long string comparisons. Source changes invalidate the private index.
            Kind::List,
            Pure,
            factory(
                "reel::list",
                vec![
                    required("items"),
                    required("key"),
                    required("build"),
                    optional("virtual", Const::Bool(false)),
                ],
            )
        ),
        declare!(
            /// Create a stable container whose child is built by a non-waiting reactive function.
            /// Return a node or null. Observable dependency changes rerun the builder. Returning
            /// a different child retires the previous subtree and its owned work; returning the
            /// same child preserves it. The builder may construct nodes and start non-waiting
            /// activities; the enclosing container keeps its identity.
            Kind::View,
            Pure,
            factory("reel::view", vec![required("build")])
        ),
    ]
}

pub(super) fn bindings() -> impl Iterator<Item = Binding> {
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
        let contract = NativeContract {
            abi_version: node.abi_version,
            ..stage_command(node.symbol, parameters)
        };
        let handler = match node.shape {
            Shape::PageStack | Shape::TabBar => {
                Kind::Pages(crate::aside::pages::Command::Compose(node.shape))
            }
            Shape::LayeredImage => Kind::LayeredImage,
            _ => Kind::StageConstruct(node.shape),
        };
        command(handler, Pure, contract, node.documentation)
    })
}
