//! Stage projection and shaping reuse across motion and opacity changes.
use super::*;
use reel_ui::{
    frame::{BuildLimits, FrameBuild, FrameDraw, FrameInfo, FrameOp, StepBudget},
    resources::{ResourceRegistry, ResourceSnapshot},
};

#[test]
fn animated_scene_reuses_layout_and_retires_portable_frames() {
    let font = reel_ui::peniko::Blob::from(crate::TEST_LATIN_FONT.to_vec());
    let font_pool = BudgetPool::new(
        BudgetCategory::CpuOutput,
        QueueLimits {
            max_requests: 4,
            max_bytes: 16 << 20,
        },
    );
    let mut registry = ResourceRegistry::new(4, 64 << 10).unwrap();
    let font_handle = registry
        .register(
            reel_core::identity::ResourceVersion {
                key: reel_core::identity::AssetKey("probe-font".into()),
                version: reel_core::identity::ContentVersion([1; 32]),
            },
            ResourceData::Font(font.clone()),
            font_pool.reserve(font.len() as u64).unwrap(),
        )
        .unwrap();
    let font_lease = registry.acquire(font_handle).unwrap();
    for button_count in [6, 24] {
        let mut f = Fixture::new(Some(font.clone()));
        let mut stage = Stage::default();
        let mut children = Vec::new();
        for index in 0..4 {
            children.push(
                stage
                    .create(
                        NodeKind::Stack,
                        NodeProps {
                            x: index as f64 * 120.,
                            y: 20.,
                            width: Some(100.),
                            height: Some(220.),
                            background: Some([64, 96, 128, 255]),
                            ..Default::default()
                        },
                        vec![],
                    )
                    .unwrap(),
            );
        }
        let moving = children[0];
        let text = "A conversation keeps the same shaped text while its scenery moves. The next line continues in the same dialogue panel.";
        let dialogue = stage
            .create(
                NodeKind::Text(text.into()),
                NodeProps {
                    x: 30.,
                    y: 270.,
                    width: Some(580.),
                    height: Some(80.),
                    font_size: 18.,
                    ..Default::default()
                },
                vec![],
            )
            .unwrap();
        children.push(dialogue);
        let mut buttons = Vec::new();
        for index in 0..button_count {
            buttons.push(
                stage
                    .create(
                        NodeKind::Button {
                            label: Some(format!("Menu {index}")),
                            listening: true,
                            focus_on_pointer: true,
                            focusable: true,
                        },
                        NodeProps {
                            x: (index % 6) as f64 * 100.,
                            y: (index / 6) as f64 * 28.,
                            width: Some(96.),
                            height: Some(26.),
                            font_size: 16.,
                            ..Default::default()
                        },
                        vec![],
                    )
                    .unwrap(),
            );
        }
        children.push(
            stage
                .create(
                    NodeKind::Stack,
                    NodeProps {
                        y: 350.,
                        ..Default::default()
                    },
                    buttons,
                )
                .unwrap(),
        );
        let root = stage
            .create(
                NodeKind::Stack,
                NodeProps {
                    width: Some(640.),
                    height: Some(420.),
                    ..Default::default()
                },
                children,
            )
            .unwrap();
        stage.replace(root).unwrap();
        f.stage = stage;
        f.root = root;
        let first = f.record();
        f.accept(&first);
        drop(first);
        let initial_layouts = f.layouts();

        let initial_work = f.paint_work();

        let pool = BudgetPool::new(
            BudgetCategory::CpuOutput,
            QueueLimits {
                max_requests: 64,
                max_bytes: 32 << 20,
            },
        );
        for index in 1..=3 {
            f.edit(moving, |props| props.x = index as f64);
            let recorded = f.record();
            f.accept(&recorded);
            let mut build = FrameBuild::new(
                recorded.source,
                ResourceSnapshot::capture([Ok(font_lease.clone())].into_iter(), &pool).unwrap(),
                FrameInfo {
                    logical_size: [640., 420.],
                    physical_size: [960, 544],
                },
                BuildLimits { max_bytes: 8 << 20 },
                &pool,
            )
            .unwrap();
            while !build
                .step(StepBudget {
                    max_commands: 512,
                    max_units: 65536,
                    max_bytes: 1 << 20,
                })
                .unwrap()
                .complete
            {}
            let frame = build.finish().unwrap();
            let glyph_count: usize = frame
                .commands()
                .iter()
                .filter_map(|command| {
                    if let FrameOp::Draw(FrameDraw::GlyphRun(run)) = &command.op {
                        Some(run.glyphs.len())
                    } else {
                        None
                    }
                })
                .sum();
            assert!(
                glyph_count >= text.len(),
                "the frame contains shaped glyphs"
            );
        }
        let work =
            std::array::from_fn::<_, 3, _>(|index| f.paint_work()[index] - initial_work[index]);
        assert_eq!(
            &work[1..],
            &[0, 0],
            "moving scenery preserves local recordings"
        );
        let geometry = f
            .bridge
            .root()
            .capture_presented_geometry(GeometryLimits { max_bytes: 1 << 20 })
            .unwrap();
        assert!(geometry.get(f.widget).is_some());
        assert_eq!(
            f.layouts(),
            initial_layouts,
            "moving scenery must reuse text layout and widget identities"
        );
        assert_eq!(pool.usage().bytes, 0, "retired frames return their storage");
        let stable = f.record();
        f.accept(&stable);
        let records = stable.geometry().records().as_ptr();
        let initial_work = f.paint_work();
        for opacity in [0.5, 0.6, 0.7] {
            f.edit(moving, |props| props.opacity = opacity);
            let frame = f.record();
            assert_eq!(frame.geometry().records().as_ptr(), records);
            f.accept(&frame);
        }
        let work =
            std::array::from_fn::<_, 3, _>(|index| f.paint_work()[index] - initial_work[index]);
        assert_eq!(work, [0, 3, 0], "opacity only changes subtree composition");
    }
}
