use super::*;

fn fonts(font: crate::peniko::Blob<u8>) -> (FontContext, StyleSet) {
    let mut fonts = FontContext {
        collection: reel_text::fontique::Collection::new(reel_text::fontique::CollectionOptions {
            system_fonts: false,
            ..Default::default()
        }),
        source_cache: Default::default(),
    };
    let families = fonts.collection.register_fonts(font, None);
    let family = fonts
        .collection
        .family_name(families[0].0)
        .unwrap()
        .to_owned();
    let mut styles = StyleSet::new(24.);
    default_text_styles(&mut styles);
    styles.insert(StyleProperty::FontFamily(
        reel_text::FontFamily::from(family.as_str()).into_owned(),
    ));
    styles.insert(StyleProperty::FontSize(24.));
    (fonts, styles)
}

fn assert_paragraph(actual: &Paragraph, expected: &Paragraph) {
    let close = |a: f32, b: f32| assert!((a - b).abs() < 0.002, "{a} != {b}");
    assert_eq!(actual.len(), expected.len());
    close(actual.width(), expected.width());
    close(actual.height(), expected.height());
    for (a, b) in actual.lines().zip(expected.lines()) {
        assert_eq!(a.text_range(), b.text_range());
        close(a.metrics().baseline, b.metrics().baseline);
        close(a.metrics().advance, b.metrics().advance);
    }
    for y in (0..actual.height() as usize).step_by(11) {
        let viewport = Some(Rect::new(0., y as f64, 160., y as f64 + 30.));
        assert_eq!(
            actual.visible_lines(viewport, Affine::IDENTITY, None),
            expected.visible_lines(viewport, Affine::IDENTITY, None)
        );
        assert_eq!(actual.hit(31., y as f32), expected.hit(31., y as f32));
    }
    assert_eq!(actual.text_caret(), expected.text_caret());
}

#[test]
fn reflowed_ruby_and_vertical_lines_match_fresh_shaping() {
    let font = crate::test_fonts::shaping();
    let (mut fonts, styles) = fonts(font);
    let mut context = LayoutContext::new();
    let source = Text::parse("[link=entry][ruby=reading][b]Base[/b][/ruby][/link] [size=36]Large[/size] [em]ffi marked text[/em] العربية שלום. ".repeat(8)).unwrap();
    for mode in [
        crate::WritingMode::HorizontalTb,
        crate::WritingMode::VerticalRl,
        crate::WritingMode::VerticalLr,
    ] {
        let mut label = Label::new("")
            .with_rich_text(source.clone())
            .with_writing_mode(mode);
        label.styles = styles.clone();
        for width in [320., 160., 280., 120., 240., 360., 220.] {
            let index = label.build_scaled(&mut fonts, &mut context, Some(width), 1.);
            label.active_layout = index;
            for alignment in [TextAlign::Justify, TextAlign::Center, TextAlign::Start] {
                label.layouts[index].align(alignment, width);
                let mut expected = Paragraph::build(
                    &mut fonts,
                    &mut context,
                    &source,
                    &styles,
                    Some(width),
                    1.,
                    true,
                    mode,
                );
                expected.align(Some(width), alignment, TextAlignOptions::default());
                assert_paragraph(&label.layouts[index].layout, &expected);
            }
            // Leave an aligned paragraph in the cache for the following reflow.
            label.layouts[index].align(TextAlign::Justify, width);
        }
    }
}

fn dialogue(text: Text, styles: &StyleSet) -> Label {
    let mut label = Label::new("")
        .with_rich_text(text)
        .with_text_fit(TextFit::WrapShrink { min_font_size: 20. });
    label.styles = styles.clone();
    label
        .with_style(StyleProperty::FontSize(36.))
        .with_style(StyleProperty::LineHeight(
            reel_text::LineHeight::FontSizeRelative(1.28),
        ))
}

#[test]
fn wrap_shrink_selects_the_largest_size_and_preserves_overflow_at_the_floor() {
    let (mut fonts, styles) = fonts(crate::test_fonts::shaping());
    let mut context = LayoutContext::new();
    let bounds = TextBounds::wrapped(Some(824.), Some(144.));
    for (source, lines, expected_size) in [
        ("星".repeat(67), 3, 824. / 23.),
        ("星".repeat(90), 4, 144. / (4. * 1.28)),
        ("星\n空\n星\n空".to_string(), 4, 144. / (4. * 1.28)),
        ("ー".repeat(32), 1, 824. / 32.),
        ("W".repeat(44), 1, 824. / (44. * 0.55)),
        ("星\n".repeat(6) + "空", 7, 20.),
        ("星".repeat(300), 8, 20.),
    ] {
        let mut label = dialogue(source.as_str().into(), &styles);
        let index = label.build_and_break(&mut fonts, &mut context, bounds);
        let paragraph = &label.layouts[index].layout;
        let size = paragraph.scale() * 36.;
        assert_eq!(paragraph.len(), lines, "{source} at {size}");
        assert!((size - expected_size).abs() < 0.01, "{source} at {size}");
        assert_eq!(
            paragraph.lines().last().unwrap().text_range().end,
            source.len()
        );
        assert_eq!(bounds.fits(paragraph), expected_size > 20.);
        assert_eq!(label.layouts.len(), 1, "trial layouts are temporary");
        assert_eq!(
            label.build_and_break(&mut fonts, &mut context, bounds),
            index
        );
    }
}

#[test]
fn wrap_shrink_accepts_an_exact_break_during_the_size_search() {
    let (mut fonts, styles) = fonts(crate::test_fonts::shaping());
    let mut context = LayoutContext::new();
    // At the 30 px trial the first line spans exactly 900 px. Rounding the
    // advance twice would reject this trial and miss the larger 29+28 split.
    let mut label = dialogue("星".repeat(57).into(), &styles);
    let bounds = TextBounds::wrapped(Some(900.), Some(90.));
    let index = label.build_and_break(&mut fonts, &mut context, bounds);
    let paragraph = &label.layouts[index].layout;
    assert_eq!(paragraph.len(), 2);
    assert!((paragraph.scale() * 36. - 900. / 29.).abs() < 0.01);
}

#[test]
fn wrap_shrink_caches_both_axes_and_measures_ruby_and_rich_spans() {
    let (mut fonts, styles) = fonts(crate::test_fonts::shaping());
    let mut context = LayoutContext::new();
    let mut label = dialogue(
        Text::parse("[ruby=ほし][size=48]星[/size][/ruby]\n空").unwrap(),
        &styles,
    );
    let natural = TextBounds::wrapped(Some(824.), None);
    let high = TextBounds::wrapped(Some(824.), Some(144.));
    let low = TextBounds::wrapped(Some(824.), Some(100.));
    let first = label.build_and_break(&mut fonts, &mut context, natural);
    let height = label.layouts[first].layout.height();
    assert!((height - (48. + 24. + 36.) * 1.28).abs() < 0.01);
    assert_eq!(label.build_and_break(&mut fonts, &mut context, high), first);
    let reduced = label.build_and_break(&mut fonts, &mut context, low);
    let small = &label.layouts[reduced].layout;
    assert!((small.scale() - 100. / height).abs() < 0.001);
    assert!(low.fits(small));
    let ruby = small
        .get(0)
        .unwrap()
        .items()
        .find_map(|item| match item {
            reel_text::PositionedLayoutItem::InlineBox(b) => Some(b),
            _ => None,
        })
        .unwrap();
    assert!((ruby.width - 48. * small.scale()).abs() < 0.01);
    assert!((ruby.height - 72. * 1.28 * small.scale()).abs() < 0.01);
    assert_eq!(label.build_and_break(&mut fonts, &mut context, high), first);
    assert_eq!(
        label.build_and_break(&mut fonts, &mut context, low),
        reduced
    );
    assert_eq!(label.layouts.len(), 2);
}
