//! Desktop-only diagnostics and their initial resources.
mod fonts;

use crate::{
    player::{InitialView, PlayerOptions},
    session::Game,
};
use reel_core::{
    budget::{BudgetPool, OwnedBytes},
    identity::{AssetKey, ContentVersion, ResourceVersion},
};
use reel_ui::resources::{ResourceLease, ResourceRegistry};
use reel_ui::{
    accesskit::{Node, Role},
    core::*,
    imaging::{Composite, GroupRef, Painter},
    kurbo::{Affine, Axis, Point, Rect, Size},
    layout::{LenReq, Length},
    peniko::{Color, ImageData},
};

#[derive(Clone, Copy)]
pub(super) enum Kind {
    Renderer,
    Session,
}

impl Kind {
    pub(super) fn options(self) -> PlayerOptions {
        let title = match self {
            Self::Renderer => "Reel renderer diagnostic — drag shapes; no Aside session",
            Self::Session => "Reel session diagnostic",
        };
        PlayerOptions {
            title: title.into(),
            logical_size: Some([640, 420]),
            ..Default::default()
        }
    }

    pub(super) fn prepare(self) -> Result<InitialView, super::Error> {
        let pool = &BudgetPool::new(
            reel_core::budget::BudgetCategory::CpuOutput,
            reel_core::budget::QueueLimits {
                max_requests: 2,
                max_bytes: 64 << 20,
            },
        );
        #[cfg(test)]
        let font_path = Some(std::path::Path::new(env!("CARGO_MANIFEST_DIR")).join(
            "../../tests/fixtures/fonts/atkinson-hyperlegible/AtkinsonHyperlegible-Regular.ttf",
        ));
        #[cfg(not(test))]
        let font_path = match self {
            Self::Session => std::env::var_os("REEL_SESSION_FONT")
                .or_else(|| std::env::var_os("REEL_DIAGNOSTIC_FONT")),
            Self::Renderer => std::env::var_os("REEL_DIAGNOSTIC_FONT"),
        }
        .map(std::path::PathBuf::from);
        let font = font_path.map(|path| fonts::load(&path, pool)).transpose()?;
        match self {
            Self::Session => {
                let font = font
                    .ok_or("set REEL_SESSION_FONT to a TTF/OTF file for the session diagnostic")?;
                let reading =
                    reel_engine::Reading::new(reel_engine::SessionId(1), reel_engine::Epoch(1))?;
                let directory =
                    reel_package::resource_target::ResourceTarget::default().directory(".".into());
                let assets = crate::assets::Assets::directory(Default::default(), directory);
                let story = reel_engine::aside::source::compile_story(
                    include_str!("session.aside"),
                    "session",
                    1,
                    "main",
                )?;
                let game = Game::from_compiled(
                    reading,
                    story,
                    "en",
                    Default::default(),
                    assets,
                    Default::default(),
                )?;
                Ok(InitialView::scene(game, Some(font)))
            }
            Self::Renderer => {
                if font.is_none() {
                    eprintln!(
                        "Set REEL_DIAGNOSTIC_FONT to a TTF/OTF file to include real Parley text."
                    );
                }
                let (image, lease) = checker(pool)?;
                let widget = Diagnostic::new(image, font.is_some()).prepare().erased();
                Ok(InitialView::renderer(widget, lease, font))
            }
        }
    }
}

fn checker(pool: &BudgetPool) -> Result<(ImageData, ResourceLease), super::Error> {
    let pixels = vec![
        255, 255, 255, 255, 255, 100, 0, 255, 20, 100, 255, 255, 255, 255, 255, 255,
    ];
    let bytes = OwnedBytes::new(
        pixels,
        pool.reserve(16)
            .map_err(|e| format!("image quota: {e:?}"))?,
    )
    .map_err(|e| format!("pixels: {e:?}"))?;
    let version = ResourceVersion {
        key: AssetKey("diagnostic/checker-v1".into()),
        version: ContentVersion(*blake3::hash(bytes.as_slice()).as_bytes()),
    };
    let mut registry =
        ResourceRegistry::new(1, 64 << 10).map_err(|e| format!("registry: {e:?}"))?;
    let handle = registry
        .register_image(
            version,
            bytes,
            [2, 2],
            reel_ui::peniko::ImageFormat::Rgba8,
            reel_ui::peniko::ImageAlphaType::Alpha,
            reel_ui::resources::ColorEncoding::Srgb,
        )
        .map_err(|e| format!("image: {e:?}"))?;
    let lease = registry
        .acquire(handle)
        .map_err(|e| format!("image lease: {e:?}"))?;
    let descriptor = lease.image_descriptor().expect("diagnostic image");
    let pixels = lease.read_pixels().expect("diagnostic pixels");
    let image = ImageData {
        data: pixels.blob(),
        format: descriptor.format,
        alpha_type: descriptor.alpha_type,
        width: descriptor.width,
        height: descriptor.height,
    };
    Ok((image, lease))
}

struct Diagnostic {
    x: f64,
    dragging: bool,
    image: ImageData,
    label: Option<WidgetPod<reel_ui::widgets::Label>>,
}
impl Diagnostic {
    fn new(image: ImageData, text: bool) -> Self {
        Self {
            x: 140.,
            dragging: false,
            image,
            label: text.then(|| {
                WidgetPod::new(reel_ui::widgets::Label::new(
                    "Reel: drag to move; scroll to zoom. GPU + Parley diagnostic.",
                ))
            }),
        }
    }
}
impl Widget for Diagnostic {
    type Action = ();
    fn on_pointer_event(
        &mut self,
        ctx: &mut EventCtx<'_>,
        _: &mut PropertiesMut<'_>,
        event: &PointerEvent,
    ) {
        let position = match event {
            PointerEvent::Down(e) => {
                self.dragging = true;
                ctx.capture_pointer();
                Some(e.state.position)
            }
            PointerEvent::Move(e) if self.dragging => Some(e.current.position),
            PointerEvent::Up(_) | PointerEvent::Cancel(_) => {
                self.dragging = false;
                ctx.release_pointer();
                None
            }
            _ => None,
        };
        if let Some(position) = position {
            self.x = ctx.local_position(position).x.clamp(40., 520.);
            ctx.request_paint_only();
            ctx.set_handled();
        }
    }
    fn on_text_event(
        &mut self,
        ctx: &mut EventCtx<'_>,
        _: &mut PropertiesMut<'_>,
        event: &TextEvent,
    ) {
        if matches!(event, TextEvent::WindowFocusChange(false)) {
            self.dragging = false;
            ctx.release_pointer();
        }
    }
    fn register_children(&mut self, ctx: &mut RegisterCtx<'_>) {
        if let Some(label) = &mut self.label {
            ctx.register_child(label);
        }
    }
    fn measure(
        &mut self,
        _: &mut MeasureCtx<'_>,
        _: &PropertiesRef<'_>,
        axis: Axis,
        _: LenReq,
        _: Option<Length>,
    ) -> Length {
        Length::px(if axis == Axis::Horizontal { 640. } else { 420. })
    }
    fn layout(&mut self, ctx: &mut LayoutCtx<'_>, _: &PropertiesRef<'_>, _: Size) {
        if let Some(label) = &mut self.label {
            ctx.run_layout(label, Size::new(560., 50.));
            ctx.place_child(label, Point::new(40., 350.));
        }
    }
    fn paint(&mut self, _: &mut PaintCtx<'_>, _: &PropertiesRef<'_>, painter: &mut Painter<'_>) {
        painter.fill_rect(
            Rect::new(0., 0., 1000., 1000.),
            Color::from_rgb8(18, 23, 35),
        );
        painter.fill_rect(
            Rect::new(40., 195., 560., 205.),
            Color::from_rgb8(100, 120, 140),
        );
        painter.push_fill_clip(Rect::new(40., 40., 560., 330.));
        painter.push_group(GroupRef {
            composite: Composite {
                alpha: 0.65,
                ..Default::default()
            },
            ..Default::default()
        });
        painter.fill_rect(
            Rect::new(self.x - 40., 100., self.x + 100., 260.),
            Color::from_rgb8(240, 60, 60),
        );
        painter.fill_rect(
            Rect::new(self.x + 30., 150., self.x + 170., 290.),
            Color::from_rgb8(40, 100, 240),
        );
        painter.pop_group();
        painter.pop_clip();
        painter.draw_image(
            &self.image,
            Affine::translate((440., 70.)) * Affine::scale(30.),
        );
        painter.fill_rect(Rect::new(30., 340., 610., 405.), Color::WHITE);
        painter.fill_rect(
            Rect::new(self.x - 5., 180., self.x + 5., 220.),
            Color::WHITE,
        );
    }
    fn accessibility_role(&self) -> Role {
        Role::Slider
    }
    fn accessibility(&mut self, _: &mut AccessCtx<'_>, _: &PropertiesRef<'_>, node: &mut Node) {
        node.set_label("Renderer diagnostic: drag to move overlap");
    }
    fn children_ids(&self) -> ChildrenIds {
        self.label.iter().map(|l| l.id()).collect()
    }
    fn accepts_pointer_interaction(&self) -> bool {
        true
    }
}
