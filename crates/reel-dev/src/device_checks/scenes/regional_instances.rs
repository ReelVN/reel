//! An opaque strip followed by transparency exercises repeated sprite draws.
use super::*;
use reel_ui::{
    core::WindowEvent,
    dpi::PhysicalSize,
    resources::{ResourceLease, ResourceSnapshot},
};

pub(super) struct RegionalInstances {
    image: ResourceLease,
}

impl RegionalInstances {
    pub(super) fn new(
        registry: &mut ResourceRegistry,
        pool: &BudgetPool,
        handles: &mut Vec<ResourceHandle>,
    ) -> Result<Self> {
        let row = (0..384)
            .flat_map(|x| if x < 128 { [255, 0, 0, 255] } else { [0; 4] })
            .collect::<Vec<_>>();
        let bytes = row.repeat(512);
        let version = ResourceVersion {
            key: AssetKey("device-checks-regional-instances".into()),
            version: ContentVersion([213; 32]),
        };
        let handle = registry
            .register_image(
                version,
                OwnedBytes::new(bytes, pool, Domain::Image).map_err(|e| error(e.reason))?,
                [384, 512],
                ImageAlphaType::Alpha,
                ColorEncoding::Srgb,
            )
            .map_err(error)?;
        handles.push(handle);
        Ok(Self {
            image: registry.acquire(handle).map_err(error)?,
        })
    }

    pub(super) fn frame(&self, index: usize, pool: &BudgetPool) -> Result<RenderFrame> {
        let mut scene = Scene::new();
        scene.draw(Draw::Fill {
            transform: Affine::IDENTITY,
            fill_rule: Default::default(),
            brush: Color::from_rgb8(20, 34, 55).into(),
            brush_transform: None,
            shape: Geometry::Rect(Rect::new(0., 0., 960., 544.)),
            composite: Composite::default(),
        });
        let mut widget = r01_fixture::RecordWidget::new(scene);
        widget.clip = false;
        let phase = (index % 120) as f64 / 60.;
        let offset = 16. * if phase <= 1. { phase } else { 2. - phase };
        for i in 0..24 {
            widget.resource_draws.push((
                self.image.clone(),
                Rect::new(0., 0., 384., 512.),
                Affine::translate((
                    20. + (i % 8) as f64 * 112. + offset,
                    20. + (i / 8) as f64 * 160.,
                )) * Affine::scale_non_uniform(190. / 384., 254. / 512.),
                Default::default(),
            ));
        }
        let mut bridge = r01_fixture::widget_bridge(widget, Affine::IDENTITY);
        bridge.handle_window_event(WindowEvent::Resize(PhysicalSize::new(SIZE[0], SIZE[1])));
        bridge
            .record(FrameId(index as u64 + 1))
            .map_err(error)?
            .compile(
                ResourceSnapshot::capture([Ok(self.image.clone())].into_iter()).map_err(error)?,
                FrameInfo {
                    logical_size: SIZE.map(f64::from),
                    physical_size: SIZE,
                },
                &[],
            )
            .map_err(error)
    }
}

pub(super) fn check_pixels(pixels: &[u8]) -> Result {
    if pixels.len() != (SIZE[0] * SIZE[1] * 4) as usize {
        return Err("regional image capture size".into());
    }
    let background = [20_u8, 34, 55].map(|v| {
        let v = f64::from(v) / 255.;
        let linear = if v <= 0.04045 {
            v / 12.92
        } else {
            ((v + 0.055) / 1.055).powf(2.4)
        };
        (linear * 255.).round() as u8
    });
    for (x, y, expected) in [
        (50, 50, [255, 0, 0, 255]),
        (0, 0, [background[0], background[1], background[2], 255]),
        (110, 50, [background[0], background[1], background[2], 255]),
    ] {
        let offset = (y * SIZE[0] + x) as usize * 4;
        if pixels[offset..offset + 4]
            .iter()
            .zip(expected)
            .any(|(a, e)| a.abs_diff(e) > 1)
        {
            return Err(format!(
                "regional instances pixel=({x},{y}) actual={:?} expected={expected:?}",
                &pixels[offset..offset + 4]
            )
            .into());
        }
    }
    Ok(())
}
