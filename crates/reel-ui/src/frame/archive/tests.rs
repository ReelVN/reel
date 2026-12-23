use super::*;
use reel_core::budget::{BudgetCategory, QueueLimits};

fn pool() -> BudgetPool {
    BudgetPool::new(
        BudgetCategory::Snapshot,
        QueueLimits {
            max_requests: 1024,
            max_bytes: 4 << 20,
        },
    )
}
fn command(op: FrameOp) -> FrameCommand {
    FrameCommand {
        origin: wire::origin(),
        op,
    }
}
fn saved(commands: Vec<FrameCommand>, masks: BTreeMap<u32, Arc<FrameMask>>) -> SavedRetainedScene {
    SavedRetainedScene(Arc::new(Archive {
        nodes: vec![SavedNode {
            drawing: Drawing::Stored(StoredDrawing {
                commands,
                masks,
                capture_exclusions: Vec::new(),
            }),
            resources: Vec::new(),
            transitions: Vec::new(),
        }],
        resources: Vec::new(),
        to_parent: Affine::IDENTITY,
        _ticket: None,
    }))
}
fn restore(value: &SavedRetainedScene) -> Result<RetainedScene, RetainError> {
    let mut work = value.restore_begin(BuildLimits { max_bytes: 2 << 20 }, &pool())?;
    let mut budget = StepBudget {
        max_commands: 2,
        max_units: 128,
        max_bytes: 1024,
    };
    for _ in 0..10000 {
        let progress = work.step(budget)?;
        if progress.build.complete {
            return work.finish();
        }
        budget.max_bytes = budget.max_bytes.max(progress.build.minimum_bytes);
        budget.max_units = budget.max_units.max(progress.build.minimum_units);
    }
    panic!("restore did not make bounded progress");
}
fn group() -> FrameGroup {
    FrameGroup {
        feedback: None,
        image_mask: None,
        effect: None,
        mask_effect: None,
        clip: None,
        mask: None,
        filters: Vec::new(),
        composite: GroupComposite::default(),
        invert: 0.,
        owner: wire::origin().at.owner,
        effect_to_target: Affine::IDENTITY,
        ink_bounds: InkBounds::Empty,
    }
}

#[test]
fn feedback_history_identity_is_cleared_by_in_memory_retained_restore() {
    let lifetime = Arc::new(());
    let mut group = group();
    group.feedback = Some(FrameFeedback {
        lifetime: Arc::downgrade(&lifetime),
        generation: 7,
        tick: 90,
        alpha: 1.,
        bounds: Rect::new(0., 0., 100., 100.),
    });
    let snapshot = saved(
        vec![
            command(FrameOp::PushGroup(group)),
            command(FrameOp::PopGroup),
        ],
        BTreeMap::new(),
    );
    let restored = restore(&snapshot).unwrap();
    let FrameOp::PushGroup(group) = &restored.drawing().commands[0].op else {
        panic!("restored group is absent");
    };
    assert!(group.feedback.is_none());
    assert_eq!(Arc::strong_count(&lifetime), 1);
}

#[test]
fn saved_drawing_rejects_broken_scopes_mask_cycles_and_nonfinite_geometry() {
    for commands in [
        vec![command(FrameOp::PopClip)],
        vec![command(FrameOp::PushGroup(group()))],
        vec![
            command(FrameOp::PushGroup(group())),
            command(FrameOp::PopClip),
        ],
        vec![command(FrameOp::PopContext)],
        vec![
            command(FrameOp::PushContext(FrameContext {
                kind: FrameContextKind::Label,
                value: FrameContextValue::Str(OwnedText(vec![0xff])),
                source: None,
            })),
            command(FrameOp::PopContext),
        ],
    ] {
        assert_eq!(
            restore(&saved(commands, BTreeMap::new())).unwrap_err().kind,
            BuildErrorKind::InvalidRecord
        );
    }
    let mut invalid_group = group();
    invalid_group.mask = Some(MaskUse {
        mask: 1,
        transform: Affine::IDENTITY,
    });
    let commands = vec![
        command(FrameOp::PushGroup(invalid_group)),
        command(FrameOp::PopGroup),
    ];
    let masks = BTreeMap::from([(
        1,
        Arc::new(FrameMask {
            mode: MaskMode::Alpha,
            commands: commands.clone(),
        }),
    )]);
    assert_eq!(
        restore(&saved(commands, masks)).unwrap_err().kind,
        BuildErrorKind::InvalidRecord
    );

    let mut path = BezPath::new();
    path.move_to((f64::NAN, 0.));
    let mut invalid_group = group();
    invalid_group.clip = Some(Clip::Fill {
        transform: Affine::IDENTITY,
        shape: Geometry::Path(path),
        fill_rule: Default::default(),
    });
    assert_eq!(
        restore(&saved(
            vec![
                command(FrameOp::PushGroup(invalid_group)),
                command(FrameOp::PopGroup)
            ],
            BTreeMap::new()
        ))
        .unwrap_err()
        .kind,
        BuildErrorKind::InvalidRecord
    );
}

#[test]
fn saved_drawing_charges_large_clip_payload_before_copying_and_empty_masks_per_step() {
    let mut path = BezPath::new();
    path.move_to((0., 0.));
    for i in 0..4096 {
        path.line_to((i as f64, 1.));
    }
    let mut value = group();
    value.clip = Some(Clip::Fill {
        transform: Affine::IDENTITY,
        shape: Geometry::Path(path),
        fill_rule: Default::default(),
    });
    let source = saved(
        vec![
            command(FrameOp::PushGroup(value)),
            command(FrameOp::PopGroup),
        ],
        BTreeMap::new(),
    );
    let storage = pool();
    let mut work = source
        .restore_begin(BuildLimits { max_bytes: 2 << 20 }, &storage)
        .unwrap();
    let progress = work
        .step(StepBudget {
            max_commands: 8,
            max_units: 128,
            max_bytes: 4096,
        })
        .unwrap();
    assert!(progress.build.minimum_bytes > 4096 * size_of::<PathEl>() as u64);
    assert!(progress.build.minimum_units > 128);
    assert!(work.building.as_ref().unwrap().commands.is_empty());
    drop(work);
    assert_eq!(storage.usage().bytes, 0);
    assert_eq!(restore(&source).unwrap().drawing().commands().len(), 2);

    let masks = (0..100)
        .map(|id| {
            (
                id,
                Arc::new(FrameMask {
                    mode: MaskMode::Alpha,
                    commands: Vec::new(),
                }),
            )
        })
        .collect();
    let source = saved(Vec::new(), masks);
    let mut work = source
        .restore_begin(BuildLimits { max_bytes: 2 << 20 }, &storage)
        .unwrap();
    let progress = work
        .step(StepBudget {
            max_commands: 2,
            max_units: 1000,
            max_bytes: 4096,
        })
        .unwrap();
    assert!(!progress.build.complete);
    assert_eq!(work.building.as_ref().unwrap().masks.len(), 1);
    assert_eq!(progress.build.commands, 2);
    let mask_bytes = size_of::<FrameMask>() as u64 + 128;
    let remaining = StepBudget {
        max_commands: 100,
        max_units: 100,
        max_bytes: 99 * mask_bytes,
    };
    let paused = work
        .step(StepBudget {
            max_bytes: 0,
            ..remaining
        })
        .unwrap();
    assert_eq!(paused.build.commands, 0);
    assert_eq!(paused.build.minimum_bytes, mask_bytes);
    let resumed = work.step(remaining).unwrap();
    assert!(resumed.build.complete);
    assert_eq!(resumed.build.commands, 100); // 99 empty masks and publication.
    assert_eq!(resumed.build.bytes, remaining.max_bytes);
    assert_eq!(work.finish().unwrap().drawing().masks().len(), 100);
}

#[test]
fn saved_drawing_rejects_a_transition_cut_through_an_open_group() {
    let mut source = saved(
        vec![
            command(FrameOp::PushGroup(group())),
            command(FrameOp::PopGroup),
        ],
        BTreeMap::new(),
    );
    let archive = Arc::get_mut(&mut source.0).unwrap();
    archive.nodes.insert(
        0,
        SavedNode {
            drawing: Drawing::Stored(StoredDrawing {
                capture_exclusions: Vec::new(),
                commands: Vec::new(),
                masks: BTreeMap::new(),
            }),
            resources: Vec::new(),
            transitions: Vec::new(),
        },
    );
    archive.nodes[1].transitions.push(SavedTransition {
        capture_included: true,
        commands: 1..2,
        previous: 0,
        to_parent: Affine::IDENTITY,
        progress: 0.5,
        mask: None,
        parent_to_window: Affine::IDENTITY,
        mask_to_window: Affine::IDENTITY,
    });
    assert_eq!(
        restore(&source).unwrap_err().kind,
        BuildErrorKind::InvalidRecord
    );
    Arc::get_mut(&mut source.0).unwrap().nodes[1].transitions[0].commands = 0..2;
    assert_eq!(restore(&source).unwrap().drawing().transitions().len(), 1);
}

#[test]
fn snapshot_workspace_admits_vec_growth_before_allocation_and_charges_overlap() {
    let pool = BudgetPool::new(
        BudgetCategory::Snapshot,
        QueueLimits {
            max_requests: 4,
            max_bytes: 40,
        },
    );
    let mut ticket = pool.reserve(0).unwrap();
    let mut values = Vec::<u64>::new();
    snapshot_reserve(&mut values, 2, &mut ticket).unwrap();
    values.extend([7, 9]);
    let capacity = values.capacity();
    assert_eq!(
        snapshot_reserve(&mut values, 1, &mut ticket)
            .unwrap_err()
            .kind,
        BuildErrorKind::Bytes
    );
    assert_eq!(
        values.capacity(),
        capacity,
        "failed admission allocated a replacement"
    );
    assert_eq!(values, [7, 9]);
    assert_eq!(pool.usage().bytes, 16);
    drop((values, ticket));
    assert_eq!(pool.usage().bytes, 0);
}

fn retained(
    pool: &BudgetPool,
    leases: Vec<ResourceLease>,
    transitions: Vec<SceneTransition>,
) -> RetainedScene {
    let bytes =
        (size_of::<FrameDrawing>() + transitions.capacity() * size_of::<SceneTransition>()) as u64;
    RetainedScene {
        drawing: Arc::new(FrameDrawing {
            capture_exclusions: Vec::new(),
            recordings: Vec::new(),
            commands: Vec::new(),
            masks: BTreeMap::new(),
            resources: ResourceSnapshot::capture(leases.into_iter().map(Ok), pool).unwrap(),
            transitions,
            feedback_snapshots: None,
            _feedback_capture: None,
            ticket: pool.reserve(bytes).unwrap(),
        }),
        to_parent: Affine::IDENTITY,
        pool: pool.clone(),
    }
}

#[test]
fn accepting_an_asset_pins_its_registry_and_generation() {
    use reel_core::identity::{AssetKey, ContentVersion};
    let pool = pool();
    let font = || {
        let mut registry = ResourceRegistry::new(1, 4096).unwrap();
        let version = ResourceVersion {
            key: AssetKey("caption".into()),
            version: ContentVersion([7; 32]),
        };
        let data = ResourceData::Font(peniko::Blob::new(Arc::new(vec![1])));
        let handle = registry
            .register(version, data, pool.reserve(1).unwrap())
            .unwrap();
        registry.acquire(handle).unwrap()
    };
    let old = font();
    let current = font();
    let scene = retained(&pool, vec![old.clone()], vec![]);
    let saved = scene
        .snapshot(|lease| {
            Some(RetainedAsset {
                version: lease.version().clone(),
                kind: RetainedAssetKind::Font,
            })
        })
        .unwrap();
    let mut work = saved
        .restore_begin(
            BuildLimits {
                max_bytes: 64 << 10,
            },
            &pool,
        )
        .unwrap();
    let step = StepBudget {
        max_commands: 1,
        max_units: 1,
        max_bytes: 4096,
    };
    assert_eq!(work.step(step).unwrap().missing_asset, Some(0));
    work.bind_asset(0, old.clone()).unwrap();
    work.bind_asset(0, current.clone()).unwrap();
    assert_eq!(work.step(step).unwrap().build.commands, 1);
    work.bind_asset(0, current.clone()).unwrap();
    assert_eq!(
        work.bind_asset(0, old).unwrap_err().kind,
        BuildErrorKind::InvalidRecord
    );
    while !work.step(step).unwrap().build.complete {}
    let restored = work.finish().unwrap();
    assert_eq!(
        restored.drawing.resources.leases()[0].handle(),
        current.handle()
    );
}

#[test]
fn snapshot_metadata_refunds_workspace_and_counts_shared_resident_pixels_once() {
    use crate::peniko::{ImageAlphaType, ImageFormat};
    use reel_core::{
        budget::OwnedBytes,
        identity::{AssetKey, ContentVersion},
    };
    let pool = pool();
    let producers = BudgetPool::new(
        BudgetCategory::CpuOutput,
        QueueLimits {
            max_requests: 8,
            max_bytes: 8 << 20,
        },
    );
    let size = 4 << 20;
    let mut registry = ResourceRegistry::new(1, 64 << 10).unwrap();
    let handle = registry
        .register_image(
            ResourceVersion {
                key: AssetKey("ordinary.png".into()),
                version: ContentVersion([7; 32]),
            },
            OwnedBytes::new(vec![128; size], producers.reserve(size as u64).unwrap()).unwrap(),
            [1024, 1024],
            ImageFormat::Rgba8,
            ImageAlphaType::Alpha,
            ColorEncoding::Srgb,
        )
        .unwrap();
    let lease = registry.acquire(handle).unwrap();
    let child = retained(&pool, vec![lease.clone()], Vec::new());
    let scene = retained(
        &pool,
        vec![lease.clone()],
        (0..64)
            .map(|_| SceneTransition {
                capture_included: true,
                commands: 0..0,
                previous: child.clone(),
                progress: 0.5,
                mask: Some(FrameImageMask {
                    program: crate::stage::MaskProgram::image("ordinary.png".into()),
                    images: vec![handle],
                    bounds: Rect::new(0., 0., 1., 1.),
                    parameters: [0.5, 0.06, 0., 0., 0.],
                }),
                parent_to_window: Affine::IDENTITY,
                mask_to_window: Affine::IDENTITY,
            })
            .collect(),
    );
    let baseline = pool.usage().bytes;
    let saved = scene.snapshot(|_| None).unwrap();
    assert_eq!(
        saved.0.nodes.len(),
        2,
        "shared drawing was copied per transition"
    );
    assert_eq!(
        saved.0.resources.len(),
        1,
        "shared pixels were copied per drawing"
    );
    let SavedResourceKind::Inline(InlineResource::Image { image, .. }) = &saved.0.resources[0].kind
    else {
        panic!()
    };
    let original = lease.read_pixels().unwrap();
    assert_eq!(image.data.as_ref().as_ptr(), original.bytes().as_ptr());
    drop(original);
    let metadata = size_of::<Archive>()
        + 2 * size_of::<usize>()
        + saved.0.nodes.capacity() * size_of::<SavedNode>()
        + saved.0.resources.capacity() * size_of::<SavedResource>()
        + saved
            .0
            .nodes
            .iter()
            .map(|node| {
                node.resources.capacity() * size_of::<u32>()
                    + node.transitions.capacity() * size_of::<SavedTransition>()
                    + node
                        .transitions
                        .iter()
                        .map(|t| {
                            t.mask
                                .as_ref()
                                .map_or(0, |m| m.images.capacity() * size_of::<ResourceHandle>())
                        })
                        .sum::<usize>()
            })
            .sum::<usize>();
    assert_eq!(saved.0._ticket.as_ref().unwrap().bytes(), metadata as u64);
    assert_eq!(
        pool.usage().bytes - baseline,
        metadata as u64,
        "temporary ID maps or traversal remain charged"
    );
    assert!(
        pool.usage().peak_bytes > pool.usage().bytes,
        "workspace never entered the budget"
    );
    let retained_bytes: u64 = saved.retained_size_steps().sum();
    assert!(retained_bytes >= size as u64);
    assert!(
        retained_bytes < size as u64 + (128 << 10),
        "shared pixels counted repeatedly: {retained_bytes}"
    );
    drop(saved);
    assert_eq!(pool.usage().bytes, baseline);
    let saved = scene
        .snapshot(|lease| {
            Some(RetainedAsset {
                version: lease.version().clone(),
                kind: RetainedAssetKind::Image,
            })
        })
        .unwrap();
    assert_eq!(saved.assets().count(), 1);
    assert!(
        saved.retained_size_steps().sum::<u64>() >= size as u64,
        "live ordinary asset pixels escaped save-queue admission"
    );
    drop((saved, scene, child, lease, registry));
    assert_eq!(pool.usage().bytes, 0);
    assert_eq!(producers.usage().bytes, 0);
}

#[test]
#[expect(
    clippy::single_range_in_vec_init,
    reason = "fixtures contain command intervals"
)]
fn capture_exclusions_restore_and_reject_unbalanced_intervals() {
    let commands = vec![
        command(FrameOp::PushGroup(group())),
        command(FrameOp::PopGroup),
    ];
    let mut value = saved(commands, BTreeMap::new());
    let Drawing::Stored(drawing) = &mut Arc::get_mut(&mut value.0).unwrap().nodes[0].drawing else {
        unreachable!()
    };
    drawing.capture_exclusions = vec![0..2];
    let result = restore(&value).unwrap();
    assert_eq!(result.drawing().capture_exclusions(), &[0..2]);
    assert_eq!(result.drawing().capture_exclusion_end(0), Some(2));
    assert_eq!(result.drawing().capture_exclusion_end(2), None);
    for invalid in [
        vec![0..1],
        vec![1..2],
        vec![0..3],
        vec![1..1],
        vec![0..2, 1..2],
    ] {
        let Drawing::Stored(drawing) = &mut Arc::get_mut(&mut value.0).unwrap().nodes[0].drawing
        else {
            unreachable!()
        };
        drawing.capture_exclusions = invalid;
        assert_eq!(
            restore(&value).unwrap_err().kind,
            BuildErrorKind::InvalidRecord
        );
    }
}

#[test]
fn image_color_appearance_restores_with_one_shared_resource() {
    use crate::peniko::{ImageAlphaType, ImageFormat};
    use reel_core::{
        budget::OwnedBytes,
        identity::{AssetKey, ContentVersion},
    };
    let pool = pool();
    let mut registry = ResourceRegistry::new(1, 64 << 10).unwrap();
    let handle = registry
        .register_image(
            ResourceVersion {
                key: AssetKey("shared.png".into()),
                version: ContentVersion([7; 32]),
            },
            OwnedBytes::new(vec![255; 4], pool.reserve(4).unwrap()).unwrap(),
            [1, 1],
            ImageFormat::Rgba8,
            ImageAlphaType::Alpha,
            ColorEncoding::Srgb,
        )
        .unwrap();
    let adjustment = ImageColorAdjustment {
        saturation: 0.25,
        gain: [1.5, 0.5, 1.],
        offset: [0., 0.1, -0.1],
    };
    let appearance = ImageAppearance::new(
        Some(ImageColorGradient {
            colors: [[0.5; 4]; 4],
            transform: Affine::scale(40.),
        }),
        adjustment,
        Default::default(),
    );
    let mut commands = [None, appearance]
        .into_iter()
        .map(|appearance| {
            command(FrameOp::Draw(FrameDraw::Fill {
                transform: Affine::IDENTITY,
                fill_rule: Default::default(),
                brush: Brush::Image(ImageBrush {
                    image: FrameImage {
                        source_rect: Some(Rect::new(16., 8., 32., 24.)),
                        resource: handle,
                        color: [1.; 4],
                        appearance,
                    },
                    sampler: Default::default(),
                }),
                brush_transform: None,
                shape: Geometry::Rect(Rect::new(0., 0., 40., 40.)),
                composite: Default::default(),
            }))
        })
        .collect::<Vec<_>>();
    let warp = ImageWarp {
        columns: 1,
        rows: 1,
        weight: 0.5,
        offsets: WarpOffsets::new(
            vec![[0., 0.], [0., 0.], [0.1, 0.], [-0.1, 0.]],
            pool.reserve(WarpOffsets::bytes(4)).unwrap(),
        ),
    };
    let mesh = FrameMesh::from_fill(commands[1].op.clone(), &warp).unwrap();
    commands.push(command(FrameOp::Draw(FrameDraw::Mesh(mesh))));
    let bytes = (size_of::<FrameDrawing>()
        + commands.capacity() * size_of::<FrameCommand>()
        + warp.storage_bytes()) as u64;
    let scene = RetainedScene {
        drawing: Arc::new(FrameDrawing {
            commands,
            recordings: Vec::new(),
            capture_exclusions: Vec::new(),
            masks: BTreeMap::new(),
            transitions: Vec::new(),
            feedback_snapshots: None,
            _feedback_capture: None,
            resources: ResourceSnapshot::capture(
                [Ok(registry.acquire(handle).unwrap())].into_iter(),
                &pool,
            )
            .unwrap(),
            ticket: pool.reserve(bytes).unwrap(),
        }),
        to_parent: Affine::IDENTITY,
        pool: pool.clone(),
    };
    let mut saved = scene.snapshot(|_| None).unwrap();
    assert_eq!(saved.0.resources.len(), 1);
    let restored = restore(&saved).unwrap();
    assert_eq!(restored.drawing().resources().leases().len(), 1);
    let FrameOp::Draw(FrameDraw::Mesh(mesh)) = &restored.drawing().commands()[2].op else {
        panic!("lost image mesh after restoring the drawing");
    };
    assert_eq!(mesh.warp, warp);
    assert_eq!(mesh.brush.image.appearance, appearance);
    assert_eq!(
        mesh.brush.image.resource,
        restored.drawing().resources().leases()[0].handle()
    );
    for (command, expected) in restored.drawing().commands().iter().zip([None, appearance]) {
        let FrameOp::Draw(FrameDraw::Fill {
            brush: Brush::Image(image),
            ..
        }) = &command.op
        else {
            panic!()
        };
        assert_eq!(image.image.appearance, expected);
        assert_eq!(image.image.source_rect, Some(Rect::new(16., 8., 32., 24.)));
    }
    // Archive membership alone does not authorize a drawing to use the image.
    Arc::get_mut(&mut saved.0).unwrap().nodes[0]
        .resources
        .clear();
    assert_eq!(
        restore(&saved).unwrap_err().kind,
        BuildErrorKind::InvalidRecord
    );
}

#[test]
fn atlas_views_archive_one_page_and_restore_distinct_origins() {
    use reel_core::{
        budget::OwnedBytes,
        identity::{AssetKey, ContentVersion},
        texture::{ImageView, TextureDescriptor, TextureFormat, TextureLayout, TexturePayload},
    };
    let pool = pool();
    let mut registry = ResourceRegistry::new(4, 1 << 20).unwrap();
    let version = |name: &str| ResourceVersion {
        key: AssetKey(name.into()),
        version: ContentVersion([0; 32]),
    };
    let descriptor = TextureDescriptor {
        storage_layout: Default::default(),
        mip_count: 1,
        format: TextureFormat::Rgba8,
        layout: TextureLayout::identity([16, 8]),
        source_encoding: ColorEncoding::Srgb,
    };
    let bytes = vec![255; 16 * 8 * 4];
    let payload = TexturePayload::new(
        descriptor,
        OwnedBytes::new(bytes, pool.reserve(512).unwrap()).unwrap(),
    )
    .unwrap();
    let page_name = "p".repeat(8192);
    let page = registry
        .register_texture(version(&page_name), payload)
        .unwrap();
    let page = registry.acquire(page).unwrap();
    let view = |x| ImageView {
        logical_size: [4, 4],
        content_origin: [x, 2],
        content_size: [4, 4],
    };
    let a = registry
        .register_atlas_view(version("a"), view(1), ColorEncoding::Srgb, page.clone())
        .unwrap();
    let b = registry
        .register_atlas_view(version("b"), view(9), ColorEncoding::Srgb, page.clone())
        .unwrap();
    let scene = retained(
        &pool,
        vec![registry.acquire(a).unwrap(), registry.acquire(b).unwrap()],
        vec![],
    );
    let assets = scene
        .snapshot(|lease| {
            Some(RetainedAsset {
                version: lease.version().clone(),
                kind: RetainedAssetKind::Image,
            })
        })
        .unwrap();
    assert_eq!(assets.0.resources.len(), 2);
    let expected = assets
        .0
        .resources
        .iter()
        .map(|r| {
            512 + match &r.kind {
                SavedResourceKind::Asset(asset) => asset.version.key.0.capacity() as u64,
                _ => 0,
            }
        })
        .sum::<u64>()
        + 512;
    assert_eq!(
        assets.0.resources.iter().map(|r| r.live_bytes).sum::<u64>(),
        expected
    );
    let metadata = |saved: &SavedRetainedScene| {
        size_of::<Archive>()
            + 2 * size_of::<usize>()
            + saved.0.nodes.capacity() * size_of::<SavedNode>()
            + saved.0.resources.capacity() * size_of::<SavedResource>()
            + saved
                .0
                .nodes
                .iter()
                .map(|node| {
                    node.resources.capacity() * size_of::<u32>()
                        + node.transitions.capacity() * size_of::<SavedTransition>()
                })
                .sum::<usize>()
            + saved
                .0
                .resources
                .iter()
                .map(|resource| match &resource.kind {
                    SavedResourceKind::Asset(asset) => asset.version.key.0.capacity(),
                    _ => 0,
                })
                .sum::<usize>()
    };
    let before = pool.usage().bytes;
    let mut described_backing = false;
    let mut asset_backing = scene
        .snapshot(|lease| {
            if lease.handle() != page.handle() {
                return None;
            }
            described_backing = true;
            assert!(
                pool.usage().bytes >= before + page_name.len() as u64,
                "backing name must be admitted before the producer can clone it"
            );
            let mut version = lease.version().clone();
            version.key.0.reserve(128);
            Some(RetainedAsset {
                version,
                kind: RetainedAssetKind::Image,
            })
        })
        .unwrap();
    assert!(described_backing);
    assert_eq!(asset_backing.0.resources.len(), 3);
    assert_eq!(
        asset_backing.0._ticket.as_ref().unwrap().bytes(),
        metadata(&asset_backing) as u64
    );
    assert_eq!(pool.usage().bytes - before, metadata(&asset_backing) as u64);
    // A supplied future page cannot be used before its own slot is accepted.
    {
        let resources = &mut Arc::get_mut(&mut asset_backing.0).unwrap().resources;
        resources.swap(0, 1);
        let SavedResourceKind::InlineView { backing, .. } = &mut resources[0].kind else {
            panic!("expected the first atlas view");
        };
        *backing = 1;
        let mut work = asset_backing
            .restore_begin(
                BuildLimits {
                    max_bytes: 64 << 10,
                },
                &pool,
            )
            .unwrap();
        work.bind_asset(1, page.clone()).unwrap();
        let step = StepBudget {
            max_commands: 1,
            max_units: 1,
            max_bytes: 128,
        };
        assert_eq!(
            work.step(step).unwrap_err().kind,
            BuildErrorKind::InvalidRecord
        );
    }
    drop(asset_backing);
    assert_eq!(pool.usage().bytes, before);
    let saved = scene.snapshot(|_| None).unwrap();
    assert_eq!(
        saved.0._ticket.as_ref().unwrap().bytes(),
        metadata(&saved) as u64
    );
    assert_eq!(pool.usage().bytes - before, metadata(&saved) as u64);
    assert_eq!(saved.0.resources.len(), 3);
    assert_eq!(
        saved
            .0
            .resources
            .iter()
            .filter(|r| matches!(
                r.kind,
                SavedResourceKind::Inline(InlineResource::Texture { .. })
            ))
            .count(),
        1
    );
    let restored = restore(&saved).unwrap();
    let leases = restored.drawing.resources.leases();
    assert_eq!(leases.len(), 2);
    assert_eq!(
        leases[0].image_backing().handle(),
        leases[1].image_backing().handle()
    );
    let mut origins: Vec<_> = leases
        .iter()
        .map(|lease| lease.image_view().unwrap().content_origin)
        .collect();
    origins.sort();
    assert_eq!(origins, [[1, 2], [9, 2]]);
}
