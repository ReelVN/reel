//! Instance streams use the ordinary bounded pool and completion/remap lifecycle.
use super::*;
use crate::common::quad_instances::{Batch, INDICES, Template};
use wgpu::util::DeviceExt;

impl Cache {
    pub fn upload_instances(
        &self,
        gpu: &Gpu,
        batch: &Batch,
        encoder: &mut wgpu::CommandEncoder,
    ) -> Result<Storage, GpuError> {
        let _timing = reel_core::profile::Scope::new(reel_core::profile::Phase::GeometryUpload);
        let requested = Capacity {
            vertices: (size_of::<Template>() + size_of_val(batch.instances.as_slice())) as u64,
            indices: size_of_val(&INDICES) as u64,
            index_format: crate::common::indices::Format::U16,
        };
        if let Some(storage) =
            self.pool
                .lock()
                .unwrap()
                .take_eligible(requested, |b| b.instances.is_some(), |_| 0)
        {
            storage.storage.upload_instances(encoder, batch)?;
            return Ok(storage);
        }
        let stage_bytes = requested.vertices.next_multiple_of(wgpu::MAP_ALIGNMENT);
        if stage_bytes > gpu.device.limits().max_buffer_size {
            return Err(GpuError::InvalidSize);
        }
        let _timing = reel_core::profile::Scope::new(reel_core::profile::Phase::BufferCreate);
        let create = |label, contents, usage| {
            gpu.device
                .create_buffer_init(&wgpu::util::BufferInitDescriptor {
                    label: Some(label),
                    contents,
                    usage,
                })
        };
        let usage = wgpu::BufferUsages::VERTEX | wgpu::BufferUsages::COPY_DST;
        let vertices = create(
            "reel quad template",
            bytemuck::bytes_of(&batch.template),
            usage,
        );
        let instances = Box::new(create(
            "reel quad instances",
            bytemuck::cast_slice(&batch.instances),
            usage,
        ));
        let indices = create(
            "reel unit quad indices",
            bytemuck::cast_slice(&INDICES),
            wgpu::BufferUsages::INDEX,
        );
        let staging = Staging::new(gpu, stage_bytes, "reel instance upload");
        gpu.check()?;
        reel_core::profile::geometry_upload(requested.bytes());
        Ok(Box::new(Allocation {
            capacity: requested,
            storage: Buffers {
                vertices,
                indices,
                instances: Some(instances),
                staging,
                layout: None,
            },
        }))
    }
}
impl Buffers {
    fn upload_instances(
        &self,
        encoder: &mut wgpu::CommandEncoder,
        batch: &Batch,
    ) -> Result<(), GpuError> {
        let staging = &self.staging;
        let template_bytes = size_of::<Template>() as u64;
        let instance_bytes = size_of_val(batch.instances.as_slice()) as u64;
        {
            let mut mapped = staging
                .buffer
                .slice(..)
                .get_mapped_range_mut()
                .map_err(|e| GpuError::Device(e.to_string()))?;
            mapped
                .slice(0..template_bytes as usize)
                .copy_from_slice(bytemuck::bytes_of(&batch.template));
            mapped
                .slice(template_bytes as usize..(template_bytes + instance_bytes) as usize)
                .copy_from_slice(bytemuck::cast_slice(&batch.instances));
        }
        staging.buffer.unmap();
        encoder.copy_buffer_to_buffer(&staging.buffer, 0, &self.vertices, 0, template_bytes);
        encoder.copy_buffer_to_buffer(
            &staging.buffer,
            template_bytes,
            self.instances.as_deref().unwrap(),
            0,
            instance_bytes,
        );
        staging.remap(encoder);
        reel_core::profile::geometry_upload(template_bytes + instance_bytes);
        Ok(())
    }
}
