//! Image, text and button fields share constructor and source-type declarations.
use super::image;
use aside_compiler::semantic::TypeHint;
use aside_host::{
    Properties, PropertySchema,
    source::{named, nullable, number},
};

fn image_source() -> TypeHint {
    TypeHint::Union(vec![
        TypeHint::String,
        named("Bytes"),
        named("reel::types::ImageSkin"),
    ])
}
fn text_source() -> TypeHint {
    TypeHint::Union(vec![TypeHint::String, named("reel::types::RichText")])
}
fn callback() -> TypeHint {
    nullable(TypeHint::Closure)
}
fn slice() -> TypeHint {
    nullable(TypeHint::Union(vec![
        number(),
        TypeHint::Array,
        TypeHint::Tuple(vec![number(); 4]),
    ]))
}
fn source_rect() -> TypeHint {
    nullable(TypeHint::Tuple(vec![number(); 4]))
}
fn corners() -> TypeHint {
    nullable(TypeHint::Tuple(vec![TypeHint::Tuple(vec![number(); 2]); 4]))
}
fn warp() -> TypeHint {
    nullable(TypeHint::Union(vec![
        TypeHint::Tuple(vec![TypeHint::Int, TypeHint::Int, TypeHint::Array]),
        TypeHint::Tuple(vec![
            TypeHint::Int,
            TypeHint::Int,
            TypeHint::Table,
            TypeHint::Table,
        ]),
    ]))
}
fn colors() -> TypeHint {
    nullable(TypeHint::Union(vec![
        TypeHint::Array,
        TypeHint::Tuple(vec![TypeHint::String; 4]),
    ]))
}
fn rgb() -> TypeHint {
    TypeHint::Union(vec![
        number(),
        TypeHint::Array,
        TypeHint::Tuple(vec![number(); 3]),
    ])
}

#[derive(Properties)]
pub(in crate::aside) enum ImageField {
    /// An asset path, encoded image bytes, or an interaction source from image_skin.
    #[aside(name="source",ty=Any,doc_type=image_source(),validate=image::validate_asset)]
    Source,
    /// Size the source using contain, cover or stretch.
    #[aside(name="fit",ty=String,default="contain",validate=image::validate_fit)]
    Fit,
    /// Nine-slice borders in source pixels; null uses ordinary image fitting.
    #[aside(name="slice",ty=Any,doc_type=slice(),default=null,validate=image::validate_slice)]
    Slice,
    /// Logical border width per source pixel when slicing is enabled.
    #[aside(name="slice_scale",ty=Any,doc_type=number(),default=1,validate=super::validate_nonnegative)]
    SliceScale,
    /// Repeat the source along none, x, y or both axes.
    #[aside(name="repeat",ty=String,default="none",validate=image::validate_repeat)]
    Repeat,
    /// Scale of a repeated source tile.
    #[aside(name="tile_scale",ty=Any,doc_type=number(),default=1,validate=super::validate_positive)]
    TileScale,
    /// Four corner colors for bilinear multiplication; null keeps uniform color.
    #[aside(name="corner_colors",ty=Any,doc_type=colors(),default=null,validate=image::validate_corner_colors)]
    CornerColors,
    /// Draw the center of the nine-slice image.
    #[aside(name="slice_center",ty=Bool,default=true)]
    SliceCenter,
    /// Nonnegative Rec.709 sRGB saturation after tint multiplication; 1 preserves color.
    /// The drawing value must be finite and representable as float32.
    #[aside(name="saturation",ty=Any,doc_type=number(),default=1,validate=image::validate_saturation)]
    Saturation,
    /// Nonnegative sRGB multiplier, as a number or [red, green, blue]; defaults to 1.
    /// Applied after saturation. Components must be finite float32 drawing values.
    #[aside(name="brightness",ty=Any,doc_type=rgb(),default=1,validate=image::validate_brightness)]
    Brightness,
    /// sRGB offset, as a number or [red, green, blue]; defaults to 0.
    /// Applied after brightness and clamped to 0..1. Alpha stays unchanged.
    /// Components must be finite float32 drawing values.
    #[aside(name="color_offset",ty=Any,doc_type=rgb(),default=0,validate=image::validate_color_offset)]
    ColorOffset,
    /// Source-pixel window (x, y, width, height); null selects the whole source.
    /// Components and endpoints must be finite float32 drawing values, with positive dimensions.
    /// Out-of-texture coordinates use edge padding. Fit, slice and repeat use this window.
    /// Sampling stays inside the window without shrinking its pixel mapping.
    /// Image and video share this property and support bindings.
    /// Prepared image tiles retain their sampling gutters at window boundaries.
    ///
    /// ```aside
    /// let frames = [(0, 0, 64, 64), (64, 0, 64, 64)];
    /// let picture = image("images/sheet.png", source_rect: frames[0], width: 64, height: 64);
    /// picture.source_rect = frames[1];
    /// ```
    #[aside(name="source_rect",ty=Any,doc_type=source_rect(),default=null,validate=image::validate_source_rect)]
    SourceRect,
    /// Alpha storage: native preserves resource alpha; top_bottom uses upper-half color
    /// and the lower half's encoded red channel as coverage, before transfer decoding.
    /// The visible height is half the encoded height; source_rect, slice and repeat
    /// use visible color pixels. Image and video support bindings.
    /// Whole images, prepared textures and decoded video frames support top_bottom.
    #[aside(name="alpha_layout",ty=String,default="native",validate=image::validate_alpha_layout)]
    AlphaLayout,
    /// Image filtering: linear blends adjacent texels; nearest preserves pixel edges.
    /// Scaling, source_rect, tiled images and packed alpha use the same source window.
    /// Changing filtering updates paint and shares the existing decoded texture.
    /// A subtree effect receives this rendered image; its own source sampling is linear.
    ///
    /// ```aside
    /// let icon = image("images/icon.png", sampling: "nearest", width: 128, height: 128);
    /// icon.sampling = "linear";
    /// ```
    #[aside(name="sampling",ty=String,default="linear",validate=image::validate_sampling)]
    Sampling,
    /// Local content points ordered top-left, top-right, bottom-right, bottom-left.
    /// Warp the fitted source along the top-left to bottom-right diagonal.
    /// Layout and clipping use the ordinary content box. Use with whole images and ordinary fit.
    ///
    /// ```aside
    /// image("images/card.png", width: 80, height: 100, fit: "stretch",
    ///       corners: ((12, 0), (76, 8), (80, 96), (2, 100)));
    /// ```
    #[aside(name="corners",ty=Any,doc_type=corners(),default=null,validate=image::validate_corners)]
    Corners,
    /// Optional deformation grid (columns, rows, offsets). Each dimension is 1..32 cells.
    /// Supply (columns + 1) * (rows + 1) pairs (dx, dy) in row-major order from the
    /// top left. Offsets range from -2 to 2 in units of the fitted width and height.
    /// Assign a new grid to change the shape. To animate it, tween warp_weight.
    /// For independent motions, use (columns, rows, shapes, pose). Each of up to
    /// eight named shapes supplies its own offset array. The matching numeric
    /// field on a shared model table (up to 64 fields) controls that shape.
    /// Missing fields contribute zero. Each field clamps to -1..1 and summed
    /// offsets clamp to -2..2 before the overall warp_weight is applied.
    /// Replace the grid to edit its shape data. Use motion or keyframes on the
    /// pose to animate several layers without rebuilding arrays in script.
    /// Use ordinary fit on a whole image or prepared texture, without corners, slice
    /// or repeat. Layout, pointer input and the content clip keep the original box.
    ///
    /// ```aside
    /// fn main() {
    ///     let hair = image("hair.png", warp: (1, 1, [(0, 0), (0, 0), (0.05, 0), (0.05, 0)]),
    ///                      warp_weight: 0);
    ///     hair.warp_weight = 0.5;
    ///     stage.replace(hair);
    /// }
    /// ```
    ///
    /// ```aside
    /// fn main() {
    ///     let pose = model({sway: 0.0, lift: 0.0});
    ///     let shapes = {
    ///         sway: [(0, 0), (0, 0), (0.08, 0), (0.08, 0)],
    ///         lift: [(0, 0), (0, 0), (0, -0.03), (0, -0.01)]
    ///     };
    ///     let hair = image("hair.png", warp: (1, 1, shapes, pose));
    ///     stage.replace(hair);
    ///     motion(pose, {sway: 0.5, lift: 0.3}).run(owner: hair);
    /// }
    /// ```
    #[aside(name="warp",ty=Any,doc_type=warp(),default=null,validate=super::warp::validate_grid)]
    Warp,
    /// Signed strength of the image deformation, from -1 to 1. Zero preserves
    /// the fitted geometry, 1 applies the grid, and -1 reverses its displacements.
    #[aside(name="warp_weight",ty=Any,doc_type=number(),default=1,validate=super::warp::validate_weight,animatable)]
    WarpWeight,
}

// Layered images expose just the color portion of the ordinary image schema.
impl ImageField {
    pub(in crate::aside) const COLORS: std::ops::Range<usize> =
        Self::Saturation.index()..Self::ColorOffset.index() + 1;
    pub(in crate::aside) const COLOR_COUNT: usize = Self::COLORS.end - Self::COLORS.start;
    pub(in crate::aside) const COLOR_PROPERTIES: &'static [aside_host::Property] = Self::PROPERTIES
        .split_at(Self::COLORS.start)
        .1
        .split_at(Self::COLOR_COUNT)
        .0;
    pub(in crate::aside) const COLOR_NAMES: &'static [&'static str] = Self::NAMES
        .split_at(Self::COLORS.start)
        .1
        .split_at(Self::COLOR_COUNT)
        .0;
}

#[derive(Properties)]
pub(in crate::aside) enum TextField {
    /// The plain or rich text displayed by this node.
    #[aside(name="value",ty=Any,doc_type=text_source(),validate=super::property_values::validate_text_source)]
    Value,
    /// Callback for an activated rich-text link.
    #[aside(name="on_link",ty=Any,doc_type=callback(),default=null,validate=super::validate_callback)]
    OnLink,
}
#[derive(Properties)]
#[expect(
    dead_code,
    reason = "The enum variants declare the generated ordered property schema."
)]
pub(in crate::aside) enum ButtonField {
    /// Optional built-in label; children provide an authored appearance.
    #[aside(name="label",ty=Any,doc_type=nullable(TypeHint::String),default=null,validate=super::validate_label)]
    Label,
    /// Callback invoked when an enabled button is confirmed.
    #[aside(name="on_click",ty=Any,doc_type=callback(),default=null,validate=super::validate_callback)]
    OnClick,
    /// Request keyboard focus on a primary pointer press; defaults to true.
    /// Set false for HUD or toolbar clicks that preserve the current focus.
    /// Navigation and explicit focus participation follow focusable.
    #[aside(name="focus_on_pointer",ty=Bool,default=true)]
    FocusOnPointer,
    /// Participate in Tab, directional navigation and explicit stage.focus requests.
    /// Defaults to true. False keeps pointer hover, press and click interaction.
    #[aside(name="focusable",ty=Bool,default=true)]
    Focusable,
}
