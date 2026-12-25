use crate::{
    app::{RenderRoot, RenderRootOptions, WindowSizePolicy},
    core::{DefaultProperties, NewWidget, Widget},
    dpi::PhysicalSize,
    peniko::Blob,
};
use std::sync::Arc;

pub(crate) fn root(
    widget: NewWidget<impl Widget + ?Sized>,
    size: PhysicalSize<u32>,
    font: Blob<u8>,
) -> RenderRoot {
    RenderRoot::new(
        widget,
        |_| {},
        RenderRootOptions {
            default_properties: Arc::new(DefaultProperties::new()),
            use_system_fonts: false,
            size_policy: WindowSizePolicy::User,
            size,
            scale_factor: 1.,
            default_font: Some(font),
        },
    )
}

pub(crate) fn weight_regular() -> Blob<u8> {
    Blob::from(include_bytes!("../../../tests/fixtures/font-weight/400.ttf").to_vec())
}

pub(crate) fn latin() -> Blob<u8> {
    Blob::from(
        include_bytes!(
            "../../../tests/fixtures/fonts/atkinson-hyperlegible/AtkinsonHyperlegible-Regular.ttf"
        )
        .to_vec(),
    )
}

pub(crate) fn shaping() -> Blob<u8> {
    Blob::from(
        include_bytes!("../../../tests/fixtures/fonts/reel-shaping/ReelShaping-Regular.ttf")
            .to_vec(),
    )
}
