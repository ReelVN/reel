//! Text editor allocations are counted in this isolated test process.
use reel_ui::{
    app::{RenderRoot, RenderRootOptions, WindowSizePolicy},
    core::{DefaultProperties, NewWidget},
    dpi::PhysicalSize,
    peniko::Blob,
    properties::Dimensions,
    widgets::TextInput,
};
use stats_alloc::{INSTRUMENTED_SYSTEM, Region, StatsAlloc};
use std::{alloc::System, sync::Arc};
#[global_allocator]
static ALLOCATOR: &StatsAlloc<System> = &INSTRUMENTED_SYSTEM;

#[test]
fn text_input_releases_storage_without_reallocating_a_retained_placeholder() {
    let font = Blob::new(Arc::new(
        include_bytes!(concat!(
            env!("CARGO_MANIFEST_DIR"),
            "/../../tests/fixtures/font-weight/400.ttf"
        ))
        .to_vec(),
    ));
    let mut stable_baseline = None;
    for (value, hint) in [("", ""), ("AAA", "AAA"), ("", "AAA")] {
        let region = Region::new(ALLOCATOR);
        let widget = TextInput::new(value);
        let widget = if hint.is_empty() {
            widget
        } else {
            widget.with_placeholder(hint)
        };
        let widget = NewWidget::new(widget).with_props(Dimensions::MAX);
        let mut root = RenderRoot::new(
            widget,
            |_| {},
            RenderRootOptions {
                default_properties: Arc::new(DefaultProperties::new()),
                use_system_fonts: false,
                size_policy: WindowSizePolicy::User,
                size: PhysicalSize::new(280, 60),
                scale_factor: 1.,
                default_font: Some(font.clone()),
            },
        );
        for _ in 0..8 {
            drop(root.redraw());
        }
        let stable = Region::new(ALLOCATOR);
        for _ in 0..8 {
            drop(root.redraw());
        }
        let stable = stable.change();
        drop(root);
        let retired = region.change();
        let allocation = (stable.allocations, stable.bytes_allocated);
        assert_eq!(
            *stable_baseline.get_or_insert(allocation),
            allocation,
            "a retained hint must not add stable-frame allocations"
        );
        assert_eq!(
            retired.bytes_allocated, retired.bytes_deallocated,
            "the retired editor must release its layout and input state"
        );
    }
}
