use super::*;
use crate::{
    app::RenderRoot,
    core::{Widget, WidgetId, WidgetRef},
    dpi::PhysicalSize,
};
use std::sync::Arc;

fn displayed(root: &RenderRoot, id: WidgetId) -> WidgetRef<'_, Label> {
    root.get_widget(id).unwrap().downcast::<Label>().unwrap()
}

#[test]
fn reveal_fade_ranges_paint_ruby_outline_and_hard_prefix_without_relayout() {
    use crate::core::{RevealFade, RevealFadeRange};
    let font = crate::test_fonts::latin();
    let source = Text::parse("[link=entry][u]A[ruby=XY]BC[/ruby]DE[/u][/link]").unwrap();
    let ranges: Arc<[RevealFadeRange]> = Arc::from([
        RevealFadeRange {
            from: 1,
            to: 3,
            progress: 0.75,
            step: 0.25,
        },
        RevealFadeRange {
            from: 3,
            to: 5,
            progress: 0.625,
            step: 0.25,
        },
    ]);
    let label = Label::new("")
        .with_reveal_fades(ranges.clone())
        .with_rich_text(source)
        .with_style(StyleProperty::FontSize(24.))
        .with_outline(Some(TextOutline {
            width: 1.,
            color: crate::peniko::Color::BLACK,
        }))
        .with_reveal_fade(Some(RevealFade {
            from: 0,
            progress: 0.875,
            step: 0.,
        }))
        .prepare();
    let id = label.id();
    let mut root = crate::test_fonts::root(label, PhysicalSize::new(400, 150), font);
    let (plan, _) = root.redraw();
    let mut ruby = 0;
    let mut outline = 0;
    let mut prefix = 0;
    for layer in &plan.layers {
        if let crate::app::VisualLayerKind::Scene(scene) = &layer.kind {
            for command in scene.commands() {
                if let crate::imaging::record::Command::Draw(draw) = command
                    && let crate::imaging::record::Draw::GlyphRun(run) = scene.draw_op(*draw)
                {
                    assert!([0.875, 0.75, 0.5, 0.625, 0.375].contains(&run.composite.alpha));
                    if run.composite.alpha == 0.875 {
                        prefix += run.glyphs.len();
                    }
                    if run.font_size < 20. {
                        assert_eq!(run.composite.alpha, 0.5);
                        ruby += run.glyphs.len();
                    }
                    if matches!(run.style, crate::peniko::Style::Stroke(_)) {
                        outline += run.glyphs.len();
                    }
                }
            }
        }
    }
    assert!(ruby > 0 && outline > 0);
    assert!(
        prefix > 0,
        "fading the ruby base must not fade its preceding glyph"
    );
    let before = {
        let label = displayed(&root, id);
        assert!(label.link_visible(0));
        (
            label.cache_time,
            label.active_layout,
            label.layouts.len(),
            label.fade_graphemes.as_ptr(),
        )
    };
    for progress in [0., 0.25, 0.75] {
        root.edit_widget(id, |mut widget| {
            Label::set_reveal_fades(
                &mut widget.downcast::<Label>(),
                Arc::from([
                    RevealFadeRange {
                        progress,
                        ..ranges[0]
                    },
                    ranges[1],
                ]),
            );
        });
        root.redraw();
        let label = displayed(&root, id);
        assert_eq!(
            (
                label.cache_time,
                label.active_layout,
                label.layouts.len(),
                label.fade_graphemes.as_ptr()
            ),
            before
        );
        assert_eq!(label.link_visible(0), progress > 0.25);
    }
    root.edit_widget(id, |mut widget| {
        Label::set_visible_bytes(&mut widget.downcast::<Label>(), 0..2);
    });
    let (plan, _) = root.redraw();
    let mut visible_alpha = Vec::new();
    for layer in &plan.layers {
        if let crate::app::VisualLayerKind::Scene(scene) = &layer.kind {
            for command in scene.commands() {
                if let crate::imaging::record::Command::Draw(draw) = command
                    && let crate::imaging::record::Draw::GlyphRun(run) = scene.draw_op(*draw)
                {
                    assert!(
                        run.font_size >= 20.,
                        "partial ruby base must hide its complete note"
                    );
                    assert_eq!(
                        run.glyphs.len(),
                        1,
                        "hard prefix clips the remaining base and text"
                    );
                    visible_alpha.push(run.composite.alpha);
                }
            }
        }
    }
    assert!(visible_alpha.contains(&0.875) && visible_alpha.contains(&0.75));
    assert!(
        visible_alpha
            .iter()
            .all(|alpha| [0.875, 0.75].contains(alpha))
    );
    let label = displayed(&root, id);
    assert!(!label.link_visible(0));
    assert_eq!(
        (
            label.cache_time,
            label.active_layout,
            label.layouts.len(),
            label.fade_graphemes.as_ptr()
        ),
        before
    );
}

#[test]
fn shadow_overrides_rich_color_and_reuses_faded_glyphs_and_layout() {
    let font = crate::test_fonts::latin();
    let shadow_color = crate::peniko::Color::from_rgb8(13, 29, 71);
    let label = Label::new("")
        .with_rich_text(Text::parse("[color=#ff0000][u][ruby=xy]AB[/ruby]CD[/u][/color]").unwrap())
        .with_shadow(Some(TextShadow {
            offset: crate::kurbo::Vec2::new(2., 3.),
            color: shadow_color,
        }))
        .with_outline(Some(TextOutline {
            width: 1.,
            color: crate::peniko::Color::BLACK,
        }))
        .with_reveal_fade(Some(crate::core::RevealFade {
            from: 0,
            progress: 0.75,
            step: 0.25,
        }))
        .prepare();
    let id = label.id();
    let mut root = crate::test_fonts::root(label, PhysicalSize::new(400, 150), font);
    let (plan, _) = root.redraw();
    let mut shadow = Vec::new();
    let mut foreground = Vec::new();
    for layer in &plan.layers {
        if let crate::app::VisualLayerKind::Scene(scene) = &layer.kind {
            for command in scene.commands() {
                if let crate::imaging::record::Command::Draw(draw) = command
                    && let crate::imaging::record::Draw::GlyphRun(run) = scene.draw_op(*draw)
                {
                    let key = (
                        run.glyphs.to_vec(),
                        run.font_size,
                        run.composite.alpha,
                        run.style.clone(),
                    );
                    if run.brush == crate::imaging::Brush::Solid(shadow_color) {
                        shadow.push((key, run.transform));
                    } else {
                        foreground.push((key, run.transform));
                    }
                }
            }
        }
    }
    assert!(!shadow.is_empty());
    assert_eq!(shadow.len(), foreground.len());
    for ((a, at), (b, bt)) in shadow.iter().zip(&foreground) {
        assert_eq!(
            a, b,
            "shadow must share glyphs, outline and fade with foreground"
        );
        assert_eq!(*at, Affine::translate((2., 3.)) * *bt);
    }
    let before = {
        let label = displayed(&root, id);
        (label.cache_time, label.active_layout, label.layouts.len())
    };
    root.edit_widget(id, |mut label| {
        Label::set_shadow(
            &mut label.downcast::<Label>(),
            Some(TextShadow {
                offset: crate::kurbo::Vec2::new(2., 3.),
                color: crate::peniko::Color::WHITE,
            }),
        )
    });
    root.redraw();
    let label = displayed(&root, id);
    assert_eq!(
        before,
        (label.cache_time, label.active_layout, label.layouts.len())
    );
}

#[test]
fn styled_ruby_layout_reveal_and_link_hit_geometry_share_one_cached_paragraph() {
    let font = crate::test_fonts::latin();
    let source = Text::parse("[link=entry][ruby=reading][b]Base[/b][/ruby][/link] [size=36]Large[/size] [em]ffi marked text[/em] across several lines").unwrap();
    let label = crate::core::NewWidget::new(
        Label::new("")
            .with_rich_text(source.clone())
            .with_style(StyleProperty::LineHeight(
                crate::reel_text::LineHeight::FontSizeRelative(2.),
            ))
            .with_visible_bytes(0..0),
    )
    .with_props(LineBreaking::WordWrap);
    let id = label.id();
    let mut root = crate::test_fonts::root(label, PhysicalSize::new(210, 400), font);
    root.redraw();
    let snapshot = |root: &RenderRoot| {
        let label = displayed(root, id);
        let layout = &label.layouts[label.active_layout].layout;
        (
            label.cache_time,
            label.active_layout,
            layout.width(),
            layout.height(),
            layout
                .lines()
                .map(|l| (l.text_range(), l.metrics().baseline))
                .collect::<Vec<_>>(),
        )
    };
    let before = snapshot(&root);
    assert!(before.4.len() > 1, "mixed-size paragraph should wrap");
    let final_caret = root
        .get_widget(id)
        .unwrap()
        .downcast::<Label>()
        .unwrap()
        .text_caret()
        .unwrap();
    assert!(final_caret.p1.y > final_caret.p0.y);
    let (point, baseline, ruby_end) = {
        let label = displayed(&root, id);
        assert!(label.text_carets().unwrap().revealed.is_none());
        let layout = &label.layouts[label.active_layout].layout;
        let line = layout.get(0).unwrap();
        let p = line
            .items()
            .find_map(|i| match i {
                crate::reel_text::PositionedLayoutItem::InlineBox(p) => Some(p),
                _ => None,
            })
            .expect("ruby box");
        assert!(p.height > 24. && p.y >= 0. && p.y + p.height <= layout.height());
        let point = Point::new((p.x + p.width / 2.) as f64, (p.y + 2.) as f64);
        assert_eq!(
            label.link_at(point),
            None,
            "hidden text must not be clickable"
        );
        (point, line.metrics().baseline, f64::from(p.x + p.width))
    };
    assert!(baseline > 24., "ruby reserves ascent");
    for end in [1, 3, 4, 10, source.len()] {
        root.edit_widget(id, |mut w| {
            Label::set_visible_bytes(&mut w.downcast::<Label>(), 0..end)
        });
        root.redraw();
        assert_eq!(
            snapshot(&root),
            before,
            "reveal must not reshape or change line breaks"
        );
        let label = displayed(&root, id);
        assert_eq!(label.link_at(point), (end >= 4).then_some(0));
        assert_eq!(
            label.text_caret(),
            Some(final_caret),
            "reveal preserves final line geometry"
        );
        assert_eq!(label.text_end(), Some(final_caret.p1));
        let revealed = label.text_carets().unwrap().revealed.unwrap();
        match end {
            1 | 3 => assert!(revealed.p0.x > 0. && revealed.p0.x < ruby_end),
            4 => assert_eq!(revealed.p0.x, ruby_end),
            n if n == source.len() => assert_eq!(revealed, final_caret),
            _ => {}
        }
    }
    root.edit_widget(id, |mut w| {
        Label::set_rich_text(
            &mut w.downcast::<Label>(),
            Text::parse("[ruby=only]base[/ruby]").unwrap(),
        )
    });
    root.redraw();
    let label = displayed(&root, id);
    let layout = &label.layouts[label.active_layout].layout;
    assert!(
        layout.width() > 0. && layout.height() > 0.,
        "a ruby-only paragraph has real geometry"
    );
    let caret = label.text_caret().unwrap();
    let last_line = layout.lines().last().unwrap();
    let last = last_line.metrics();
    assert_eq!(caret.p0.y, last.min_coord as f64);
    assert_eq!(caret.p1.y, last.max_coord as f64);

    let fitted = Text::parse("[link=entry][ruby=reading]Extraordinary[/ruby][/link] [size=36]possibilities[/size]\nSecond line").unwrap();
    root.edit_widget(id, |mut widget| {
        let mut label = widget.downcast::<Label>();
        Label::set_rich_text(&mut label, fitted.clone());
        Label::set_text_fit(&mut label, TextFit::Shrink { min_font_size: 0. });
        Label::set_visible_bytes(&mut label, 0..fitted.len());
    });
    root.redraw();
    let (fitted_layout, cache_len) = {
        let label = displayed(&root, id);
        let layout = &label.layouts[label.active_layout];
        assert!(layout.layout.scale() < 1.);
        assert!(layout.layout.width() <= 210.01, "{}", layout.layout.width());
        assert_eq!(
            layout.layout.len(),
            2,
            "only explicit newline breaks fitted text"
        );
        let ruby = layout
            .layout
            .get(0)
            .unwrap()
            .items()
            .find_map(|item| match item {
                crate::reel_text::PositionedLayoutItem::InlineBox(p) => Some(p),
                _ => None,
            })
            .unwrap();
        let point = Point::new((ruby.x + ruby.width / 2.) as f64, (ruby.y + 2.) as f64);
        assert_eq!(
            label.link_at(point),
            Some(0),
            "fitted ruby uses fitted link geometry"
        );
        (label.active_layout, label.layouts.len())
    };
    for end in [0, fitted.len()] {
        root.edit_widget(id, |mut widget| {
            let mut label = widget.downcast::<Label>();
            Label::set_visible_bytes(&mut label, 0..end);
            Label::set_outline(
                &mut label,
                Some(TextOutline {
                    width: 2.,
                    color: crate::peniko::Color::BLACK,
                }),
            );
        });
        root.redraw();
        let label = displayed(&root, id);
        assert_eq!(label.active_layout, fitted_layout);
        assert_eq!(
            label.layouts.len(),
            cache_len,
            "outline/reveal reuse shaped layouts"
        );
    }
    root.edit_widget(id, |mut widget| {
        Label::set_text_fit(
            &mut widget.downcast::<Label>(),
            TextFit::Shrink { min_font_size: 24. },
        );
    });
    root.redraw();
    let label = displayed(&root, id);
    let layout = &label.layouts[label.active_layout];
    assert_eq!(
        layout.layout.scale(),
        1.,
        "minimum size cannot enlarge the author's font"
    );
    assert!(
        layout.layout.width() > 210.,
        "minimum-size overflow is explicit"
    );
}

#[test]
fn visible_ranges_keep_utf8_boundaries_bounds_and_empty_range_contract() {
    let text = "aلاe\u{301}";
    for range in [0..0, 1..1, 1..5, 3..5, text.len()..text.len()] {
        let label = Label::new(text).with_visible_bytes(range);
        assert_eq!(label.text().as_ref(), text);
    }
    for range in [
        std::ops::Range { start: 5, end: 1 },
        0..text.len() + 1,
        2..5,
        1..4,
    ] {
        assert!(
            std::panic::catch_unwind(|| Label::new(text).with_visible_bytes(range.clone()))
                .is_err(),
            "invalid visible range must be rejected: {range:?}"
        );
    }
}
