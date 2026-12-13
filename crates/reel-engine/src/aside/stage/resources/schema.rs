//! Logical identities reuse the ordinary constructors' public property schemas.
use super::*;
use shape::Shape;

const SHAPES: &[(Shape, &str, &str)] = &[
    (Shape::Text, "reel.text", "reel::text"),
    (Shape::TextInput, "reel.text_input", "reel::text_input"),
    (Shape::TextArea, "reel.text_area", "reel::text_area"),
    (Shape::Button, "reel.button", "reel::button"),
    (Shape::Slider, "reel.slider", "reel::slider"),
    (
        Shape::ProgressBar,
        "reel.progress_bar",
        "reel::progress_bar",
    ),
    (Shape::Switch, "reel.toggle", "reel::toggle"),
    (Shape::Checkbox, "reel.checkbox", "reel::checkbox"),
    (Shape::Radio, "reel.radio", "reel::radio"),
    (Shape::Input, "reel.input", "reel::input"),
    (Shape::Image, "reel.image", "reel::image"),
    (
        Shape::LayeredImage,
        "reel.layered_image",
        "reel::layered_image",
    ),
    (Shape::Video, "reel.video", "reel::video"),
    (Shape::Camera, "reel.camera", "reel::camera"),
    (
        Shape::CameraPlane,
        "reel.camera_plane",
        "reel::camera_plane",
    ),
    (Shape::Scroll, "reel.scroll", "reel::scroll"),
    (Shape::Row, "reel.row", "reel::row"),
    (Shape::Column, "reel.column", "reel::column"),
    (Shape::Stack, "reel.stack", "reel::stack"),
    (Shape::Cursor, "reel.cursor", "reel::cursor"),
    (Shape::Grid, "reel.grid", "reel::grid"),
    (Shape::Popup, "reel.popup", "reel::popup"),
    (Shape::Tooltip, "reel.tooltip", "reel::tooltip"),
];
pub(super) fn kind(shape: Shape) -> Option<&'static str> {
    SHAPES
        .iter()
        .find(|entry| entry.0 == shape)
        .map(|entry| entry.1)
}
pub(super) fn shape(kind: &str) -> Option<Shape> {
    SHAPES
        .iter()
        .find(|entry| entry.1 == kind)
        .map(|entry| entry.0)
}
pub(super) fn symbol(shape: Shape) -> &'static str {
    SHAPES.iter().find(|entry| entry.0 == shape).unwrap().2
}
