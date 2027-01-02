//! The same page boundaries drive viewport selection and drawing. Layout and
//! input see one node regardless of how many source files the strip spans.
use super::*;
use reel_ui::{kurbo::Affine, peniko::ImageSampler, stage::ImageStrip};
use std::ops::Range;

#[derive(Default)]
pub(crate) struct ImageViewport {
    pub(crate) outside: Vec<NodeId>,
    pub(super) strips: Vec<StripWindow>,
}

pub(super) struct StripWindow {
    pub id: NodeId,
    pub art: Arc<ImageStrip>,
    pub pages: Range<usize>,
    center: f64,
    reverse: bool,
}

impl StripWindow {
    pub(super) fn visible(
        id: NodeId,
        art: &Arc<ImageStrip>,
        content: Rect,
        viewport: Rect,
    ) -> Option<Self> {
        let clip = viewport.intersect(content);
        if clip.width() <= 0. || clip.height() <= 0. {
            return None;
        }
        let (start, end, length) = match art.axis {
            Axis::Horizontal => (clip.x0 - content.x0, clip.x1 - content.x0, content.width()),
            Axis::Vertical => (clip.y0 - content.y0, clip.y1 - content.y0, content.height()),
        };
        let size = art.step * length;
        let first = (start / size).floor() as usize;
        let limit = ((end / size).ceil() as usize).min(art.sources.len());
        (first < limit).then(|| Self {
            id,
            art: art.clone(),
            pages: first..limit,
            center: (start + end) / (2. * length),
            reverse: limit == art.sources.len(),
        })
    }

    pub fn track(&mut self, old: &Self) {
        self.reverse = self.center < old.center || (self.center == old.center && old.reverse);
    }

    pub fn adjacent(&self) -> Option<&str> {
        let index = if self.reverse {
            self.pages.start.checked_sub(1)?
        } else {
            self.pages.end
        };
        self.art.sources.get(index).map(String::as_str)
    }
}

impl SceneWidget {
    pub(super) fn strip_content(&self) -> Rect {
        let padding = self.node.props.padding;
        Rect::from_origin_size((padding.left, padding.top), self.node.inner_size(self.size))
    }
    pub(super) fn paint_strip(
        &self,
        art: &ImageStrip,
        ctx: &mut PaintCtx<'_>,
        painter: &mut Painter<'_>,
    ) {
        let content = self.strip_content();
        if content.width() <= 0. || content.height() <= 0. {
            return;
        }
        ctx.set_image_color(color(self.node.props.color));
        let boundary = |i: usize| {
            if i == art.sources.len() {
                1.
            } else {
                i as f64 * art.step
            }
        };
        for (index, lease) in self.projection.images.strip.iter() {
            let a = boundary(*index);
            let b = boundary(*index + 1);
            let dest = match art.axis {
                Axis::Vertical => Rect::new(
                    content.x0,
                    content.y0 + content.height() * a,
                    content.x1,
                    content.y0 + content.height() * b,
                ),
                Axis::Horizontal => Rect::new(
                    content.x0 + content.width() * a,
                    content.y0,
                    content.x0 + content.width() * b,
                    content.y1,
                ),
            };
            let [w, h] = lease.image_size().expect("image strip page");
            let source = Affine::scale_non_uniform(
                f64::from(w) / dest.width(),
                f64::from(h) / dest.height(),
            ) * Affine::translate((-dest.x0, -dest.y0));
            ctx.draw_resource_image(
                painter,
                lease,
                dest,
                Affine::IDENTITY,
                source,
                ImageSampler::default(),
            );
        }
    }
}
