// Copyright 2018 the Xilem Authors and the Druid Authors
// SPDX-License-Identifier: Apache-2.0

use super::*;
use crate::imaging::record::{Command, Draw, Scene};
use crate::peniko::{Blob, Color};
use crate::reel_text::{FontContext, LayoutContext};

#[test]
#[ignore = "requires REEL_SESSION_FONT; shaping clusters and CPU draw records only"]
fn reveal_fade_keeps_ligatures_atomic_in_logical_rtl_order() {
    let source = "لا لا office ffi e\u{301}";
    let layout = layout(source, false);
    let calls = std::cell::RefCell::new(Vec::new());
    let opacity = |range: std::ops::Range<usize>| {
        calls.borrow_mut().push(range.clone());
        (100 - range.end) as f32 / 100.
    };
    let mut ligatures = 0;
    for line in layout.lines() {
        for item in line.items() {
            let PositionedLayoutItem::GlyphRun(glyphs) = item else {
                continue;
            };
            let run = glyphs.run();
            let masks = faded_clusters(run, &(0..source.len()), Some(&opacity));
            assert_eq!(masks.len(), run.visual_clusters().count());
            let mut clusters = run.visual_clusters().peekable();
            while let Some(cluster) = clusters.next() {
                if !cluster.is_ligature_start() {
                    continue;
                }
                let mut bytes = cluster.text_range();
                let mut components = vec![cluster.path().logical_index()];
                while clusters
                    .peek()
                    .is_some_and(|c| c.is_ligature_continuation())
                {
                    let c = clusters.next().unwrap();
                    let range = c.text_range();
                    bytes.start = bytes.start.min(range.start);
                    bytes.end = bytes.end.max(range.end);
                    components.push(c.path().logical_index());
                }
                assert!(components.len() > 1);
                let expected = (100 - bytes.end) as f32 / 100.;
                for component in components {
                    assert_eq!(masks[component], expected);
                }
                assert!(calls.borrow().contains(&bytes));
                ligatures += 1;
            }
        }
    }
    assert!(
        ligatures > 0,
        "test font must shape at least one mandatory Arabic ligature"
    );
}

fn layout(text: &str, styled: bool) -> Layout<BrushIndex> {
    weighted_layout(text, styled, 400.)
}
fn weighted_layout(text: &str, styled: bool, weight: f32) -> Layout<BrushIndex> {
    let bytes = std::fs::read(std::env::var_os("REEL_SESSION_FONT").expect(
        "set REEL_SESSION_FONT to a real font with Latin ligatures and Hebrew/Arabic glyphs",
    ))
    .unwrap();
    let mut fonts = FontContext {
        collection: reel_text::fontique::Collection::new(reel_text::fontique::CollectionOptions {
            system_fonts: false,
            ..Default::default()
        }),
        source_cache: Default::default(),
    };
    let families = fonts.collection.register_fonts(Blob::from(bytes), None);
    let family = fonts
        .collection
        .family_name(families[0].0)
        .unwrap()
        .to_owned();
    let mut context = LayoutContext::new();
    let mut builder = context.ranged_builder(&mut fonts, text, 1., false);
    builder.push_default(reel_text::StyleProperty::FontFamily(family.as_str().into()));
    builder.push_default(reel_text::StyleProperty::FontSize(24.));
    builder.push_default(reel_text::StyleProperty::FontWeight(
        reel_text::FontWeight::new(weight),
    ));
    if styled {
        builder.push_default(reel_text::StyleProperty::Underline(true));
        builder.push_default(reel_text::StyleProperty::Strikethrough(true));
        for (index, (byte, ch)) in text.char_indices().enumerate() {
            builder.push(
                reel_text::StyleProperty::Brush(BrushIndex(index % 2)),
                byte..byte + ch.len_utf8(),
            );
        }
    }
    let mut layout = builder.build(text);
    layout.break_all_lines(Some(230.));
    layout
}
fn painted(layout: &Layout<BrushIndex>, range: Option<std::ops::Range<usize>>) -> Scene {
    let mut scene = Scene::new();
    let mut painter = Painter::new(&mut scene);
    let brushes = [Color::BLACK.into(), Color::WHITE.into()];
    if let Some(range) = range {
        render_text_revealed(
            &mut painter,
            Affine::IDENTITY,
            layout,
            &brushes,
            true,
            range,
            None,
        );
    } else {
        render_text(&mut painter, Affine::IDENTITY, layout, &brushes, true, None);
    }
    scene
}
fn outlined(layout: &Layout<BrushIndex>, range: std::ops::Range<usize>) -> Scene {
    let mut scene = Scene::new();
    let mut painter = Painter::new(&mut scene);
    render_text_revealed(
        &mut painter,
        Affine::IDENTITY,
        layout,
        &[Color::BLACK.into(), Color::WHITE.into()],
        true,
        range,
        Some(TextOutline {
            width: 2.,
            color: Color::from_rgb8(255, 170, 255),
        }),
    );
    scene
}
fn glyphs(scene: &Scene) -> Vec<(Glyph, Brush)> {
    scene
        .commands()
        .iter()
        .filter_map(|command| match command {
            Command::Draw(id) => match scene.draw_op(*id) {
                Draw::GlyphRun(run) => Some(run),
                _ => None,
            },
            _ => None,
        })
        .flat_map(|run| run.glyphs.iter().map(|glyph| (*glyph, run.brush.clone())))
        .collect()
}

#[test]
#[ignore = "requires REEL_SESSION_FONT containing a single Regular face"]
fn synthetic_bold_preserves_shaping_and_reveal_in_fill_and_outline() {
    fn runs(scene: &Scene) -> Vec<&crate::imaging::record::GlyphRun> {
        scene
            .commands()
            .iter()
            .filter_map(|command| match command {
                Command::Draw(id) => match scene.draw_op(*id) {
                    Draw::GlyphRun(run) => Some(run),
                    _ => None,
                },
                _ => None,
            })
            .collect()
    }
    let text = "Bold office";
    let regular = weighted_layout(text, false, 400.);
    let bold = weighted_layout(text, false, 700.);
    let regular_scene = painted(&regular, None);
    let bold_scene = painted(&bold, None);
    assert_eq!(
        glyphs(&regular_scene),
        glyphs(&bold_scene),
        "synthetic weight keeps shaping positions"
    );
    assert!(
        runs(&regular_scene)
            .iter()
            .all(|run| run.font_embolden == Vec2::ZERO)
    );
    assert!(!runs(&bold_scene).is_empty());
    assert!(
        runs(&bold_scene)
            .iter()
            .all(|run| run.font_embolden.x > 0. && run.font_embolden.y > 0.)
    );
    for end in [4, text.len()] {
        let revealed = painted(&bold, Some(0..end));
        let outlined = outlined(&bold, 0..end);
        let reveal_runs = runs(&revealed);
        let outlined_runs = runs(&outlined);
        assert!(glyphs(&revealed).len() <= glyphs(&bold_scene).len());
        assert_eq!(outlined_runs.len(), reveal_runs.len() * 2);
        for (plain, pair) in reveal_runs
            .iter()
            .zip(outlined_runs.as_chunks::<2>().0.iter())
        {
            for drawn in pair {
                assert_eq!(drawn.font_embolden, plain.font_embolden);
                assert!(drawn.font_embolden.x > 0.);
                assert_eq!(drawn.glyphs, plain.glyphs);
            }
        }
        if end == text.len() {
            assert_eq!(glyphs(&revealed), glyphs(&bold_scene));
        } else {
            assert!(glyphs(&revealed).len() < glyphs(&bold_scene).len());
        }
    }
}

#[test]
#[ignore = "requires REEL_SESSION_FONT containing a single Bold face"]
fn real_bold_face_does_not_receive_synthetic_weight() {
    let layout = weighted_layout("Real bold", false, 700.);
    let mut count = 0;
    for scene in [painted(&layout, None), outlined(&layout, 0..4)] {
        for command in scene.commands() {
            if let Command::Draw(id) = command
                && let Draw::GlyphRun(run) = scene.draw_op(*id)
            {
                assert_eq!(run.font_embolden, Vec2::ZERO);
                count += 1;
            }
        }
    }
    assert!(count > 0);
}

#[test]
#[ignore = "requires REEL_SESSION_FONT with real Latin ligatures and Hebrew glyphs"]
fn complete_clusters_and_ligatures_keep_original_glyph_positions_including_rtl_and_styles() {
    for text in [
        "e\u{301}x",
        "ffi",
        "office ffi fi",
        "אבג office ffi",
        "styled words wrap across several lines",
    ] {
        for styled in [false, true] {
            let layout = layout(text, styled);
            let original = glyphs(&painted(&layout, None));
            // Each outline reuses precisely the fill glyph positions. A
            // partially revealed ligature cannot leave a hidden outline.
            for end in text.char_indices().map(|(i, _)| i).chain([text.len()]) {
                let ordinary = glyphs(&painted(&layout, Some(0..end)));
                let stroked = outlined(&layout, 0..end);
                let drawn = glyphs(&stroked);
                let fill: Vec<_> = drawn
                    .iter()
                    .filter(|(_, brush)| *brush != Brush::Solid(Color::from_rgb8(255, 170, 255)))
                    .cloned()
                    .collect();
                assert_eq!(fill, ordinary);
                assert_eq!(drawn.len(), ordinary.len() * 2);
                for command in stroked.commands() {
                    if let Command::Draw(id) = command
                        && let Draw::GlyphRun(run) = stroked.draw_op(*id)
                        && run.brush == Brush::Solid(Color::from_rgb8(255, 170, 255))
                    {
                        assert!(
                            matches!(&run.style, peniko::Style::Stroke(stroke) if stroke.width == 4.)
                        );
                    }
                }
            }
            assert!(!original.is_empty(), "real font must shape this case");
            assert_eq!(
                glyphs(&painted(&layout, Some(0..text.len()))),
                original,
                "all-visible paint matches existing text renderer: {text} styled={styled}"
            );
            assert!(glyphs(&painted(&layout, Some(0..0))).is_empty());
            for boundary in text.char_indices().map(|(byte, _)| byte) {
                let partial = glyphs(&painted(&layout, Some(0..boundary)));
                assert!(
                    partial.iter().all(|glyph| original.contains(glyph)),
                    "partial reveal moved or substituted a glyph: {text} at {boundary}"
                );
            }
        }
    }
    let combining = layout("e\u{301}x", false);
    assert!(
        glyphs(&painted(&combining, Some(0..1))).is_empty(),
        "an incomplete combining cluster is hidden"
    );
    assert!(!glyphs(&painted(&combining, Some(0..3))).is_empty());
    let ligature = layout("ffi", false);
    assert!(
        ligature
            .lines()
            .flat_map(|line| line.runs())
            .any(|run| run.clusters().any(|cluster| cluster.is_ligature_start())),
        "test font must have a real ffi ligature"
    );
    assert!(glyphs(&painted(&ligature, Some(0..1))).is_empty());
    assert!(glyphs(&painted(&ligature, Some(0..2))).is_empty());
    assert!(!glyphs(&painted(&ligature, Some(0..3))).is_empty());
}

#[test]
#[ignore = "requires REEL_SESSION_FONT with real Latin and Arabic ligature shaping"]
fn arbitrary_ranges_never_paint_a_partial_ltr_or_rtl_ligature() {
    for (text, rtl, continuations) in [
        ("fi", false, 1),
        ("ffi", false, 2),
        ("لا", true, 1),
        ("ل\u{64e}ا", true, 2),
        ("e\u{301}", false, 1),
    ] {
        for styled in [false, true] {
            let layout = layout(text, styled);
            let runs: Vec<_> = layout.lines().flat_map(|line| line.runs()).collect();
            assert_eq!(runs.len(), 1, "one shaping run: {text} styled={styled}");
            let run = &runs[0];
            assert_eq!(run.is_rtl(), rtl);
            assert_eq!(
                run.clusters().filter(|c| c.is_ligature_start()).count(),
                1,
                "real font must shape one atomic group: {text} styled={styled}"
            );
            assert_eq!(
                run.clusters()
                    .filter(|c| c.is_ligature_continuation())
                    .count(),
                continuations,
                "real single/multiple continuation fixture: {text} styled={styled}"
            );
            let original = glyphs(&painted(&layout, None));
            assert!(!original.is_empty());
            let boundaries: Vec<_> = text
                .char_indices()
                .map(|(byte, _)| byte)
                .chain(std::iter::once(text.len()))
                .collect();
            for (index, &start) in boundaries.iter().enumerate() {
                for &end in &boundaries[index..] {
                    let scene = painted(&layout, Some(start..end));
                    if start == 0 && end == text.len() {
                        assert_eq!(glyphs(&scene), original);
                    } else {
                        assert!(
                            glyphs(&scene).is_empty(),
                            "partial atomic group leaked glyphs: {text} styled={styled} range={start}..{end}"
                        );
                        assert!(
                            scene
                                .commands()
                                .iter()
                                .all(|c| !matches!(c, Command::Draw(_))),
                            "hidden group leaked decorations: {text} styled={styled} range={start}..{end}"
                        );
                    }
                }
            }
            eprintln!(
                "arbitrary-range atomic font case: {text:?}, rtl={rtl}, continuations={continuations}, styled={styled}, glyphs={}",
                original.len()
            );
        }
    }
}

#[test]
#[ignore = "requires REEL_SESSION_FONT with real Latin and Arabic ligature shaping"]
fn mixed_direction_ranges_paint_only_complete_units_at_original_positions_and_styles() {
    // These units have independently known atomic boundaries. Selection of
    // any strict subrange of fi/ffi/lam-alef/combining clusters must hide that
    // entire unit; spaces and x remain independently paintable.
    let units = [
        "fi",
        " ",
        "ffi",
        " ",
        "لا",
        " ",
        "ل\u{64e}ا",
        " ",
        "e\u{301}",
        "x",
    ];
    let text: String = units.concat();
    for styled in [false, true] {
        let layout = layout(&text, styled);
        let original = glyphs(&painted(&layout, None));
        let mut offset = 0;
        let unit_glyphs: Vec<_> = units
            .iter()
            .map(|unit| {
                let range = offset..offset + unit.len();
                offset = range.end;
                let glyphs = glyphs(&painted(&layout, Some(range.clone())));
                assert!(!glyphs.is_empty(), "real font must paint unit {unit:?}");
                (range, glyphs)
            })
            .collect();
        assert_eq!(
            unit_glyphs.iter().map(|(_, g)| g.len()).sum::<usize>(),
            original.len()
        );
        let boundaries: Vec<_> = text
            .char_indices()
            .map(|(byte, _)| byte)
            .chain(std::iter::once(text.len()))
            .collect();
        for (index, &start) in boundaries.iter().enumerate() {
            for &end in &boundaries[index..] {
                // Filter the original visual sequence; the expected glyphs
                // retain the original position and brush, including styles
                // that split a shaping run into multiple painted glyph runs.
                let expected: Vec<_> = original
                    .iter()
                    .filter(|glyph| {
                        unit_glyphs.iter().any(|(range, glyphs)| {
                            start <= range.start && range.end <= end && glyphs.contains(glyph)
                        })
                    })
                    .cloned()
                    .collect();
                let scene = painted(&layout, Some(start..end));
                assert_eq!(
                    glyphs(&scene),
                    expected,
                    "mixed non-prefix range changed selection/position/style: styled={styled} range={start}..{end}"
                );
                if expected.is_empty() {
                    assert!(
                        scene
                            .commands()
                            .iter()
                            .all(|c| !matches!(c, Command::Draw(_)))
                    );
                }
            }
        }
    }
}

#[test]
#[ignore = "requires REEL_SESSION_FONT with real ligature shaping"]
fn many_ligatures_use_one_visibility_entry_per_logical_cluster() {
    for pattern in ["fi ffi ", "fi ffi لا ل\u{64e}ا "] {
        let text = pattern.repeat(8192);
        let layout = layout(&text, false);
        for visible in [
            0..pattern.len() * 4096,
            pattern.len() * 2048..pattern.len() * 6144,
        ] {
            let mut cluster_count = 0;
            let mut mask_count = 0;
            let mut rtl_clusters = 0;
            for line in layout.lines() {
                for run in line.runs() {
                    cluster_count += run.len();
                    if run.is_rtl() {
                        rtl_clusters += run.len();
                    }
                    mask_count += revealed_clusters(&run, &visible).len();
                }
            }
            assert_eq!(cluster_count, mask_count);
            let partial = glyphs(&painted(&layout, Some(visible.clone())));
            assert!(!partial.is_empty());
            eprintln!(
                "linear reveal projection: {cluster_count} clusters ({rtl_clusters} RTL), {mask_count} masks, {} painted glyphs, range={visible:?}",
                partial.len()
            );
        }
    }
}
