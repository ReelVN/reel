use super::{GpuError, Quality};
pub(super) use crate::common::scissor::Scissor;
#[cfg(test)]
pub(super) use crate::common::target_plan::target_pixels;

#[allow(
    unsafe_code,
    reason = "the common proof covers every stored sample before any read"
)]
pub(super) fn overwrite_load(
    _: crate::common::target_writes::FullOverwrite,
) -> wgpu::LoadOp<wgpu::Color> {
    // SAFETY: the caller draws a fullscreen triangle over the entire physical
    // viewport/scissor. Its proven fragment variant never discards, its pipeline
    // has no blending, depth or stencil, and it writes all channels/samples before
    // resolve and store. Shader texture inputs are separate targets.
    wgpu::LoadOp::DontCare(unsafe { wgpu::LoadOpDontCare::enabled() })
}

pub fn target_bytes(size: [u32; 2], quality: Quality) -> Result<u64, GpuError> {
    let bytes = match quality.format {
        wgpu::TextureFormat::Rgba16Float => 8,
        wgpu::TextureFormat::Rgba8Unorm => 4,
        wgpu::TextureFormat::R16Float => 2,
        wgpu::TextureFormat::R8Unorm => 1,
        _ => return Err(GpuError::InvalidSize),
    };
    u64::from(size[0])
        .checked_mul(u64::from(size[1]))
        .and_then(|n| n.checked_mul(bytes))
        .and_then(|n| {
            n.checked_mul(if quality.samples > 1 {
                u64::from(quality.samples) + 1
            } else {
                1
            })
        })
        .ok_or(GpuError::InvalidSize)
}

struct EffectPin {
    allocation: std::sync::Arc<super::target_cache::Allocation>,
    _metadata: reel_core::budget::BudgetTicket,
}
impl Drop for EffectPin {
    fn drop(&mut self) {
        self.allocation.unpin();
    }
}
#[derive(Clone)]
pub struct Target {
    pub(super) slot: usize,
    pub size: [u32; 2],
    pub(super) source_crop: Option<crate::common::source_crop::Crop>,
    pub texture: wgpu::Texture,
    pub view: wgpu::TextureView,
    pub multisample: Option<wgpu::TextureView>,
    pub(super) allocation: Option<std::sync::Weak<super::target_cache::Allocation>>,
    effect_content: Option<crate::common::effect_result::Token>,
    effect_pin: Option<std::sync::Arc<EffectPin>>,
}
impl Target {
    pub(super) fn is_effect_pinned(&self) -> bool {
        self.allocation
            .as_ref()
            .and_then(std::sync::Weak::upgrade)
            .is_some_and(|allocation| allocation.is_pinned())
    }
    pub(super) fn effect_token(&self) -> Option<crate::common::effect_result::Token> {
        self.effect_content
    }
    /// Label the completed pixels of this logical view without retaining them.
    pub(super) fn with_effect_content(
        mut self,
        token: crate::common::effect_result::Token,
    ) -> Self {
        self.effect_content = Some(token);
        self
    }
    /// End the old logical content before this scratch view can be written again.
    pub(super) fn clear_effect_content(&mut self) {
        self.effect_content = None;
    }
    pub(super) fn same_allocation(&self, other: &Self) -> bool {
        self.texture == other.texture
    }
    pub(super) fn pin_effect(
        &self,
        token: crate::common::effect_result::Token,
        pool: &reel_core::budget::BudgetPool,
    ) -> Option<Self> {
        let allocation = self.allocation.as_ref()?.upgrade()?;
        let metadata = pool
            .reserve((size_of::<EffectPin>() + 2 * size_of::<usize>()) as u64)
            .ok()?;
        allocation.pin();
        let mut result = self.clone().with_effect_content(token);
        result.effect_pin = Some(std::sync::Arc::new(EffectPin {
            allocation,
            _metadata: metadata,
        }));
        Some(result)
    }
    /// Mandatory feedback residency uses the same physical pin as effects and
    /// transitions, but never labels recursive output as a reusable effect.
    pub(super) fn pin_feedback(
        &self,
        pool: &reel_core::budget::BudgetPool,
    ) -> Result<Self, GpuError> {
        let allocation = self
            .allocation
            .as_ref()
            .and_then(std::sync::Weak::upgrade)
            .ok_or(GpuError::InvalidSize)?;
        let bytes = (size_of::<EffectPin>() + 2 * size_of::<usize>()) as u64;
        let metadata = pool.reserve(bytes).map_err(|_| GpuError::Pressure {
            domain: "feedback metadata",
            category: Some(pool.category()),
            requested: bytes,
            available: pool.available_bytes(),
        })?;
        allocation.pin();
        let mut result = self.clone();
        result.clear_effect_content();
        result.effect_pin = Some(std::sync::Arc::new(EffectPin {
            allocation,
            _metadata: metadata,
        }));
        Ok(result)
    }
    pub fn storage_size(&self) -> [u32; 2] {
        let size = self.texture.size();
        [size.width, size.height]
    }
    pub fn new(device: &wgpu::Device, size: [u32; 2], quality: Quality) -> Self {
        let _timing = reel_core::profile::Scope::new(reel_core::profile::Phase::TargetCreate);
        let descriptor = wgpu::TextureDescriptor {
            label: Some("reel linear target"),
            size: wgpu::Extent3d {
                width: size[0],
                height: size[1],
                depth_or_array_layers: 1,
            },
            mip_level_count: 1,
            sample_count: 1,
            dimension: wgpu::TextureDimension::D2,
            format: quality.format,
            usage: wgpu::TextureUsages::RENDER_ATTACHMENT
                | wgpu::TextureUsages::TEXTURE_BINDING
                | wgpu::TextureUsages::COPY_SRC
                | wgpu::TextureUsages::COPY_DST,
            texture_binding_view_dimension: None,
            view_formats: &[],
        };
        let texture = device.create_texture(&descriptor);
        let view = texture.create_view(&Default::default());
        let multisample = (quality.samples > 1).then(|| {
            device
                .create_texture(&wgpu::TextureDescriptor {
                    sample_count: quality.samples,
                    usage: wgpu::TextureUsages::RENDER_ATTACHMENT,
                    ..descriptor
                })
                .create_view(&Default::default())
        });
        reel_core::profile::count(reel_core::profile::Phase::TargetCreated);
        Self {
            slot: 0,
            source_crop: None,
            size,
            texture,
            view,
            multisample,
            allocation: None,
            effect_content: None,
            effect_pin: None,
        }
    }
    pub fn attachment(&self, clear: bool) -> wgpu::RenderPassColorAttachment<'_> {
        #[cfg(all(test, feature = "gpu-tests"))]
        pass_trace::record(&self.texture, clear);
        wgpu::RenderPassColorAttachment {
            view: self.multisample.as_ref().unwrap_or(&self.view),
            resolve_target: self.multisample.as_ref().map(|_| &self.view),
            depth_slice: None,
            ops: wgpu::Operations {
                load: if clear {
                    wgpu::LoadOp::Clear(wgpu::Color::TRANSPARENT)
                } else {
                    wgpu::LoadOp::Load
                },
                store: wgpu::StoreOp::Store,
            },
        }
    }
}

#[cfg(all(test, feature = "gpu-tests"))]
pub(super) mod pass_trace {
    use std::cell::{Cell, RefCell};
    thread_local! { static TRACE: RefCell<Option<Vec<wgpu::Texture>>> = const { RefCell::new(None) }; static CLEARS: Cell<usize> = const { Cell::new(0) }; }
    pub fn record(texture: &wgpu::Texture, clear: bool) {
        TRACE.with_borrow_mut(|trace| {
            if let Some(trace) = trace {
                if clear {
                    CLEARS.with(|count| count.set(count.get() + 1));
                }
                trace.push(texture.clone());
            }
        });
    }
    pub fn collect_counts<T>(work: impl FnOnce() -> T) -> (T, usize, usize) {
        let (value, passes) = collect(work);
        (value, passes.len(), CLEARS.with(Cell::get))
    }
    pub fn collect<T>(work: impl FnOnce() -> T) -> (T, Vec<wgpu::Texture>) {
        struct Reset;
        impl Drop for Reset {
            fn drop(&mut self) {
                TRACE.with_borrow_mut(|trace| *trace = None);
            }
        }
        CLEARS.with(|count| count.set(0));
        TRACE.with_borrow_mut(|trace| {
            assert!(trace.is_none());
            *trace = Some(Vec::new());
        });
        let reset = Reset;
        let value = work();
        let trace = TRACE.with_borrow_mut(Option::take).unwrap();
        drop(reset);
        (value, trace)
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    #[test]
    fn coverage_formats_keep_precision_and_charge_resolve_and_samples() {
        for (format, bytes) in [
            (wgpu::TextureFormat::R8Unorm, 1),
            (wgpu::TextureFormat::R16Float, 2),
        ] {
            for samples in [1, 4] {
                let quality = Quality {
                    format,
                    samples,
                    degraded: false,
                };
                assert_eq!(
                    target_bytes([321, 127], quality).unwrap(),
                    321 * 127 * bytes * if samples == 1 { 1 } else { 5 }
                );
            }
        }
    }
    #[test]
    fn resolve_and_msaa_are_both_charged() {
        assert_eq!(
            target_bytes(
                [1920, 1080],
                Quality {
                    format: wgpu::TextureFormat::Rgba16Float,
                    samples: 4,
                    degraded: false
                }
            )
            .unwrap(),
            82_944_000
        );
    }
}
