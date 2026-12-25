//! Fixed image-threshold pipelines and live scalar-mask structures per quality.
use super::{Gpu, GpuError, Quality, pipeline, targets::Target};
use reel_ui::{
    frame::FrameImageMask,
    kurbo::Affine,
    stage::{MaskChannel, MaskOp, MaskProgram},
};
use std::sync::{Arc, Mutex, Weak};

#[derive(Default)]
pub(super) struct Cache(Mutex<Vec<Entry>>);
#[derive(Clone, Copy, PartialEq, Eq)]
pub(super) enum Pass {
    Transition,
    SourceOver,
    Blend,
}
impl Pass {
    pub(super) fn group(blend: u32) -> Self {
        match blend {
            0 => Self::SourceOver,
            _ => Self::Blend,
        }
    }
}

struct Entry {
    pass: Pass,
    builtin: bool,
    hash: u64,
    operations: Vec<MaskOp>,
    images: usize,
    programs: Vec<Weak<MaskProgram>>,
    pipeline: Arc<Compiled>,
}
pub(super) struct Compiled {
    layout: wgpu::BindGroupLayout,
    render: wgpu::RenderPipeline,
    bindings: super::bindings::Bindings,
}
impl Drop for Compiled {
    fn drop(&mut self) {
        self.bindings.retire_layout(&self.layout);
    }
}
impl Cache {
    pub(super) fn prune(&self) {
        let mut state = self.0.lock().unwrap();
        state.retain_mut(|entry| {
            entry.programs.retain(|p| p.strong_count() != 0);
            entry.builtin || !entry.programs.is_empty()
        });
    }
    #[cfg(all(test, feature = "gpu-tests"))]
    pub(super) fn len(&self) -> usize {
        self.0.lock().unwrap().len()
    }
    pub(super) fn get(
        &self,
        gpu: &Gpu,
        quality: Quality,
        program: &Arc<MaskProgram>,
        pass: Pass,
    ) -> Result<Arc<Compiled>, GpuError> {
        let mut state = self.0.lock().unwrap();
        let hash = program.structure_hash();
        if let Some(entry) = state.iter_mut().find(|entry| {
            entry.hash == hash
                && entry.pass == pass
                && (entry
                    .programs
                    .iter()
                    .any(|p| p.as_ptr() == Arc::as_ptr(program))
                    || entry.operations == program.operations()
                        && entry.images == program.sources().len())
        }) {
            if !entry.builtin
                && !entry
                    .programs
                    .iter()
                    .any(|p| p.as_ptr() == Arc::as_ptr(program))
            {
                entry.programs.push(Arc::downgrade(program));
            }
            return Ok(entry.pipeline.clone());
        }
        let mut code = String::new();
        shader(program, &mut code).unwrap();
        let builtin = program.is_image_threshold();
        let (layout, render) = pipeline::validated(gpu, || {
            let mut bindings = Vec::with_capacity(4 + program.sources().len());
            bindings.extend([
                pipeline::texture(0),
                pipeline::texture(1),
                pipeline::sampler(2),
                pipeline::texture(4),
            ]);
            bindings.extend((0..program.sources().len()).map(|i| pipeline::texture(i as u32 + 5)));
            let layout = gpu
                .device
                .create_bind_group_layout(&wgpu::BindGroupLayoutDescriptor {
                    label: Some("mask expression"),
                    entries: &bindings,
                });
            let shader = pipeline::shader_module(&gpu.device, &code);
            let entry = match pass {
                Pass::Transition => "transition",
                Pass::SourceOver => "fragment",
                Pass::Blend => "backdrop_blend",
            };
            let render = pipeline::pipeline_module(
                &gpu.device,
                quality,
                &layout,
                &shader,
                (pipeline::VertexInput::None, "vertex"),
                pipeline::FragmentOutput {
                    entry,
                    blend: (pass == Pass::SourceOver)
                        .then_some(wgpu::BlendState::PREMULTIPLIED_ALPHA_BLENDING),
                },
            );
            (layout, render)
        })?;
        let compiled = Arc::new(Compiled {
            layout,
            render,
            bindings: gpu.bindings.clone(),
        });
        state.push(Entry {
            pass,
            builtin,
            hash,
            operations: program.operations().to_vec(),
            images: program.sources().len(),
            programs: if builtin {
                Vec::new()
            } else {
                vec![Arc::downgrade(program)]
            },
            pipeline: compiled.clone(),
        });
        Ok(compiled)
    }
    pub(super) fn prepare_builtin(&self, gpu: &Gpu, quality: Quality) -> Result<(), GpuError> {
        if self
            .0
            .lock()
            .unwrap()
            .iter()
            .any(|entry| entry.builtin && entry.pass == Pass::Transition)
        {
            return Ok(());
        }
        self.get(
            gpu,
            quality,
            &MaskProgram::image("image-threshold".into()),
            Pass::Transition,
        )?;
        Ok(())
    }
}

pub(super) struct Inputs<'a> {
    pub source: &'a wgpu::TextureView,
    pub mask: &'a wgpu::TextureView,
    pub backdrop: &'a wgpu::TextureView,
    pub images: smallvec::SmallVec<[&'a super::resources::Image; 4]>,
}
impl Compiled {
    #[expect(
        clippy::too_many_arguments,
        reason = "the draw call borrows GPU resources and receives per-node mask parameters"
    )]
    pub(super) fn draw(
        &self,
        uniforms: &mut super::uniform::Batch<'_>,
        encoder: &mut wgpu::CommandEncoder,
        target: &Target,
        inputs: Inputs<'_>,
        params: pipeline::CompositeParams,
        mask: &FrameImageMask,
        transform: Affine,
        sampler: &wgpu::Sampler,
    ) -> Result<(), GpuError> {
        let matrix = transform.as_coeffs();
        let header = pipeline::COMPOSITE_WORDS;
        let base_words = header + 16 + inputs.images.len() * 8;
        let mut words = smallvec::SmallVec::<[u32; 84]>::with_capacity(base_words);
        words.resize(base_words, 0);
        words[..header].copy_from_slice(&params.uniform_words(
            target,
            inputs.source,
            inputs.mask,
            inputs.backdrop,
        ));
        words[header..header + 8].copy_from_slice(
            &[
                matrix[0] as f32,
                matrix[2] as f32,
                matrix[4] as f32,
                0.,
                matrix[1] as f32,
                matrix[3] as f32,
                matrix[5] as f32,
                0.,
            ]
            .map(f32::to_bits),
        );
        for (word, value) in words[header + 8..header + 13]
            .iter_mut()
            .zip(mask.parameters)
        {
            *word = value.to_bits();
        }
        for (parameters, image) in words[header + 16..]
            .as_chunks_mut::<4>()
            .0
            .iter_mut()
            .zip(&inputs.images)
        {
            let l = image.layout;
            parameters.copy_from_slice(
                &[
                    l.scaled_size[0] as f32 / l.storage_size[0] as f32,
                    l.scaled_size[1] as f32 / l.storage_size[1] as f32,
                    f32::from(image.encoding == reel_ui::resources::ColorEncoding::Linear),
                    0.,
                ]
                .map(f32::to_bits),
            );
        }
        let origin_start = header + 16 + inputs.images.len() * 4;
        for (parameters, image) in words[origin_start..]
            .as_chunks_mut::<4>()
            .0
            .iter_mut()
            .zip(&inputs.images)
        {
            parameters.copy_from_slice(
                &[
                    image.layout.uv_origin()[0] as f32,
                    image.layout.uv_origin()[1] as f32,
                    0.,
                    0.,
                ]
                .map(f32::to_bits),
            );
        }
        let uniform = uniforms.write(bytemuck::cast_slice(&words))?;
        let mut textures = super::bindings::Textures::new(&self.layout);
        textures
            .texture(0, inputs.source)
            .texture(1, inputs.mask)
            .sampler(2, sampler)
            .texture(4, inputs.backdrop);
        for (i, image) in inputs.images.iter().enumerate() {
            textures.texture(5 + i as u32, &image.view);
        }
        let group = textures.bind(uniforms.gpu);
        let mut pass = encoder.begin_render_pass(&wgpu::RenderPassDescriptor {
            label: Some("masked subtree"),
            color_attachments: &[Some(target.attachment(params.clear))],
            depth_stencil_attachment: None,
            timestamp_writes: None,
            multiview_mask: None,
            occlusion_query_set: None,
        });
        pass.set_viewport(0., 0., target.size[0] as f32, target.size[1] as f32, 0., 1.);
        pass.set_pipeline(&self.render);
        params.scissor.apply(&mut pass);
        uniform.bind(&mut pass, &group);
        pass.draw(0..3, 0..1);
        Ok(())
    }
}

fn shader(program: &MaskProgram, code: &mut impl std::fmt::Write) -> std::fmt::Result {
    let number = |bits| format!("{:.9e}", f32::from_bits(bits));
    let (before_fields, rest) = include_str!("composite.wgsl")
        .split_once("/*MASK_FIELDS*/")
        .unwrap();
    let (before_coverage, rest) = rest.split_once("/*MASK_COVERAGE*/").unwrap();
    let (_, after_coverage) = rest.split_once("/*END_MASK_COVERAGE*/").unwrap();
    code.write_str(before_fields)?;
    code.write_str(
        ", mask_uv0: vec4<f32>, mask_uv1: vec4<f32>, mask_values: vec4<f32>, mask_flags: vec4<f32>",
    )?;
    if !program.sources().is_empty() {
        write!(
            code,
            ", mask_texels: array<vec4<f32>,{}>, mask_origins: array<vec4<f32>,{}>",
            program.sources().len(),
            program.sources().len()
        )?;
    }
    code.write_str(before_coverage)?;
    code.write_str(after_coverage)?;
    for i in 0..program.sources().len() {
        writeln!(
            code,
            "@group(1) @binding({}) var image_{i}: texture_2d<f32>;",
            i + 5
        )
        .unwrap();
    }
    code.write_str("\nfn mask_smooth(a:f32,b:f32,x:f32)->f32 { if a==b { return select(0.0,1.0,x>=a); } let t=clamp((x-a)/(b-a),0.0,1.0); return t*t*(3.0-2.0*t); }\nfn mask_gray(s:vec4<f32>,encoding:f32)->f32 { if s.a<=0.0 { return 0.0; } var rgb=clamp(s.rgb/s.a,vec3(0.0),vec3(1.0)); if encoding==0.0 { rgb=encoded_srgb(rgb); } return dot(rgb,vec3(0.2126,0.7152,0.0722)); }\nfn expression_coverage(position:vec2<f32>)->f32 { let uv=vec2(dot(params.mask_uv0.xy,position)+params.mask_uv0.z,dot(params.mask_uv1.xy,position)+params.mask_uv1.z); if any(uv<vec2(0.0)) || any(uv>vec2(1.0)) { return 0.0; }\n")?;
    for (i, operation) in program.operations().iter().enumerate() {
        let expression = match *operation {
            MaskOp::Constant(bits) => number(bits),
            MaskOp::Parameter(p) => format!("params.mask_values[{p}]"),
            MaskOp::Sample {
                image,
                channel,
                coordinates: [x, y, sx, sy],
                repeat,
            } => {
                writeln!(code, "var coords_{i}=uv*vec2(n{sx},n{sy})+vec2(n{x},n{y});")?;
                if repeat & 1 != 0 {
                    writeln!(code, "coords_{i}.x=fract(coords_{i}.x);")?;
                }
                if repeat & 2 != 0 {
                    writeln!(code, "coords_{i}.y=fract(coords_{i}.y);")?;
                }
                writeln!(
                    code,
                    "let texels_{i}=params.mask_texels[{image}];let half_{i}=0.5/vec2<f32>(textureDimensions(image_{image}));let origin_{i}=params.mask_origins[{image}].xy;let uv_{i}=clamp(origin_{i}+coords_{i}*texels_{i}.xy,origin_{i}+half_{i},origin_{i}+texels_{i}.xy-half_{i});let edge_{i}=round(saturate(min(uv_{i},1.0-uv_{i})*0.5/half_{i}+0.5)*256.0)/256.0;let sample_{i}=textureSampleLevel(image_{image},linear_sampler,uv_{i},0.0)*(edge_{i}.x*edge_{i}.y);"
                )?;
                match channel {
                    MaskChannel::Alpha => format!("sample_{i}.a"),
                    MaskChannel::Gray => format!("mask_gray(sample_{i},texels_{i}.z)"),
                }
            }
            MaskOp::Add(a, b) => format!("n{a}+n{b}"),
            MaskOp::Subtract(a, b) => format!("n{a}-n{b}"),
            MaskOp::Multiply(a, b) => format!("n{a}*n{b}"),
            MaskOp::Pow(a, p) => {
                if f32::from_bits(p) == 0. {
                    "1.0".into()
                } else {
                    format!("pow(max(n{a},0.0),{})", number(p))
                }
            }
            MaskOp::Clamp(a, min, max) => format!("clamp(n{a},{},{})", number(min), number(max)),
            MaskOp::Smoothstep(a, b, x) => format!("mask_smooth(n{a},n{b},n{x})"),
            MaskOp::ImageThreshold { alpha, gray } => {
                writeln!(code, "if params.mask_values.x<=0.0 {{ return 0.0; }} if params.mask_values.x>=1.0 {{ return 1.0; }} let gray_{i}=select(n{gray},1.0-n{gray},params.mask_flags.x!=0.0); var threshold_{i}=select(0.0,1.0,gray_{i}<=params.mask_values.x); if params.mask_values.y>0.0 {{ threshold_{i}=clamp((params.mask_values.x*(1.0+params.mask_values.y)-gray_{i})/params.mask_values.y,0.0,1.0); }}").unwrap();
                format!("n{alpha}*threshold_{i}")
            }
        };
        writeln!(code, "let n{i}:f32={expression};")?;
    }
    writeln!(
        code,
        "return clamp(n{},0.0,1.0); }}",
        program.operations().len() - 1
    )
}
#[cfg(test)]
mod tests {
    use super::*;

    mod dag_fixture {
        include!(concat!(
            env!("CARGO_MANIFEST_DIR"),
            "/tests/support/mask_dag.rs"
        ));
    }

    #[test]
    fn mask_graphs_compile_to_static_wgsl() {
        for operations in [
            dag_fixture::operations(),
            dag_fixture::compact_operations(),
            vec![MaskOp::Constant(1_f32.to_bits()); 33],
        ] {
            let program = MaskProgram::new(
                operations,
                vec!["a".into(), "b".into(), "c".into(), "d".into()],
            )
            .unwrap();
            let mut source = String::new();
            shader(&program, &mut source).unwrap();
            crate::test_support::validate_wgsl("scalar mask", &source);
        }
    }
}
