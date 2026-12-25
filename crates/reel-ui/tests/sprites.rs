#[allow(dead_code)]
#[path = "support/fixture.rs"]
mod fixture;
#[allow(dead_code)]
#[path = "support/r01_fixture.rs"]
mod r01_fixture;
use r01_fixture::*;
use reel_core::{
    budget::{BudgetPool, OwnedBytes},
    identity::{AssetKey, ContentVersion, FrameId, ResourceVersion},
    texture::*,
};
use reel_ui::{
    frame::*,
    imaging::record::Scene,
    kurbo::{Affine, Rect},
    resources::*,
};

fn resource(pool: &BudgetPool) -> (ResourceRegistry, ResourceLease) {
    let mut registry = ResourceRegistry::new(1).unwrap();
    let descriptor = TextureDescriptor {
        storage_layout: TextureStorageLayout::Linear,
        mip_count: 1,
        format: TextureFormat::Rgba8,
        source_encoding: ColorEncoding::Srgb,
        layout: TextureLayout::identity([16, 8]),
    };
    let bytes = descriptor.byte_len().unwrap();
    let handle = registry
        .register_texture(
            ResourceVersion {
                key: AssetKey("sprites".into()),
                version: ContentVersion([1; 32]),
            },
            TexturePayload::new(
                descriptor,
                OwnedBytes::new(
                    vec![255; bytes as usize],
                    &pool,
                    reel_core::budget::Domain::Image,
                )
                .unwrap(),
            )
            .unwrap(),
        )
        .unwrap();
    let lease = registry.acquire(handle).unwrap();
    (registry, lease)
}
fn instances(n: usize) -> SpriteInstances {
    (0..n)
        .map(|i| SpriteInstance {
            position: [i as f64, 20.],
            size: 10. + (i % 4) as f64,
            rotation: i as f64 * 0.1,
            alpha: 0.2 + (i % 4) as f32 * 0.2,
        })
        .collect()
}
fn widget(lease: ResourceLease, data: SpriteInstances) -> RecordWidget {
    let mut w = RecordWidget::new(Scene::new());
    w.opacity = 0.5;
    w.sprite_draws.push((
        lease,
        Rect::new(0., 0., 16., 8.),
        Affine::translate((3., 4.)),
        data,
    ));
    w
}
#[test]
fn sprite_payload_keeps_ownership_and_retained_resource_identity() {
    assert_eq!(std::mem::size_of::<SpriteInstance>(), 40);
    assert_eq!(std::mem::size_of::<FrameSprite>(), 40);
    let pool = pool();
    let (registry, lease) = resource(&pool);
    let data = instances(97);
    let expected: Vec<_> = data
        .iter()
        .map(|s| s.compiled(Rect::new(0., 0., 16., 8.)))
        .collect();
    let mut bridge = widget_bridge(widget(lease.clone(), data), Affine::translate((7., 9.)));
    let source = bridge.record(FrameId(1)).unwrap();
    let snapshots = ResourceSnapshot::capture([Ok(lease.clone())].into_iter()).unwrap();
    let frame = source
        .compile(
            snapshots,
            FrameInfo {
                logical_size: [400., 300.],
                physical_size: [400, 300],
            },
            &[],
        )
        .unwrap();
    let draws: Vec<_> = frame
        .commands()
        .iter()
        .filter_map(|c| {
            if let FrameOp::Draw(FrameDraw::Sprites(s)) = &c.op {
                Some(s)
            } else {
                None
            }
        })
        .collect();
    assert_eq!(draws.len(), 1);
    assert_eq!(draws[0].instances, expected);
    assert_eq!(draws[0].transform, Affine::translate((10., 13.)));
    assert_eq!(draws[0].brush.image.resource, lease.handle());
    assert!(
        frame
            .commands()
            .iter()
            .any(|c| matches!(&c.op,FrameOp::PushGroup(g) if g.composite.alpha==0.5))
    );
    let mut retain = RetainBuild::new(&frame, None).unwrap();
    let mut slice = step_budget();
    for _ in 0..10000 {
        let p = retain.step(slice).unwrap();
        if p.complete {
            break;
        }
        slice.max_units = slice.max_units.max(p.minimum_units);
    }
    let retained = retain.finish().unwrap();
    assert_eq!(
        retained.drawing().resources().leases()[0].handle(),
        lease.handle()
    );
    let saved = retained.snapshot(|_| None).unwrap();
    let mut restore = saved.restore_begin().unwrap();
    let mut slice = step_budget();
    for _ in 0..10000 {
        let p = restore.step(slice).unwrap().build;
        if p.complete {
            break;
        }
        slice.max_units = slice.max_units.max(p.minimum_units);
    }
    let restored = restore.finish().unwrap();
    let batch = restored
        .drawing()
        .commands()
        .iter()
        .find_map(|c| {
            if let FrameOp::Draw(FrameDraw::Sprites(s)) = &c.op {
                Some(s)
            } else {
                None
            }
        })
        .unwrap();
    assert_eq!(batch.instances, expected);
    assert_eq!(
        batch.brush.image.resource,
        restored.drawing().resources().leases()[0].handle()
    );
    drop((saved, restored));
    drop((retained, frame, bridge, registry, lease));
    assert_eq!(pool.usage().bytes, 0);
}
