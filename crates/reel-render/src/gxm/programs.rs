use super::*;
use native::{
    AttributeBinding, Blend, Draw, Framebuffer, IndexBuffer, Program, ShaderCode,
    Target as NativeTarget, Texture, Uniform, UniformValue, VertexAttribute, VertexBuffer,
};
use smallvec::SmallVec;
pub(super) struct Quad<'a> {
    pub target: NativeTarget<'a>,
    pub size: [u32; 2],
    pub shader: &'a Shader,
    pub textures: &'a [&'a Texture],
    pub values: &'a [UniformValue<'a>],
    pub blend: Blend,
    pub scissor: Option<[u32; 4]>,
}

macro_rules! gxm_uniforms {
    ($($variant:ident => $name:literal,)*) => {
        #[repr(usize)]
        #[derive(Clone, Copy)]
        enum UniformSlot {
            $($variant,)*
        }
        const NAMES: &[&str] = &[$($name,)*];
        #[inline(always)]
        fn uniform_index(name: &str) -> usize {
            match name {
                $($name => UniformSlot::$variant as usize,)*
                _ => panic!("known uniform"),
            }
        }
    };
}

gxm_uniforms! {
    Image => "u_image",
    ChromaU => "u_chroma_u",
    ChromaV => "u_chroma_v",
    Dimensions => "u_dimensions",
    OutputSize => "u_output_size",
    Repeat => "u_repeat",
    Appearance => "u_appearance[0]",
    Video => "u_video[0]",
    VideoKind => "u_video_kind",
    ImageFlip => "u_image_flip",
    Coverage => "u_coverage",
    Source => "u_source",
    SourceUv => "u_source_uv",
    MaskUv => "u_mask_uv",
    BackdropUv => "u_backdrop_uv",
    ExpressionUv => "u_expression_uv",
    Mask => "u_mask",
    Backdrop => "u_backdrop",
    Expression => "u_expression",
    Params => "u_params",
    Invert => "u_invert",
    Blend => "u_blend",
    HasExpression => "u_has_expression",
    Ops => "u_ops[0]",
    TexelsArray => "u_texels[0]",
    DimensionsArray => "u_dimensions[0]",
    Uv0 => "u_uv0",
    Uv1 => "u_uv1",
    Values => "u_values",
    Flags => "u_flags",
    Count => "u_count",
    Image0 => "u_image0",
    Image1 => "u_image1",
    Image2 => "u_image2",
    Image3 => "u_image3",
    Texels => "u_texels",
    Coordinates => "u_coordinates",
    SampleFlags => "u_sample_flags",
    Step0 => "u_step0",
    Step1 => "u_step1",
    Step2 => "u_step2",
    Step3 => "u_step3",
    Step4 => "u_step4",
    Step5 => "u_step5",
    Step6 => "u_step6",
    Step7 => "u_step7",
    CoordinatesArray => "u_coordinates[0]",
    FetchesArray => "u_fetches[0]",
    Seed0 => "u_seed0",
    Seed1 => "u_seed1",
    Origin => "u_origin",
    OriginsArray => "u_origins[0]",
    QuadRect => "u_quad_rect",
    QuadScale => "u_quad_scale",
}
pub(super) type Values<'a> = SmallVec<[UniformValue<'a>; 24]>;
#[path = "programs/paint.rs"]
mod paint;
pub(super) use paint::Kind as PaintKind;
pub(super) struct Shader {
    pub program: Program,
    uniforms: [Option<Uniform>; NAMES.len()],
}
impl Shader {
    fn composite(
        context: &super::ownership::Device,
        fragment: ShaderCode<'_>,
    ) -> Result<Self, GpuError> {
        Self::with_clipping(context, shader_code!("composite_vertex"), fragment, false)
    }
    fn new(context: &super::ownership::Device, fragment: ShaderCode<'_>) -> Result<Self, GpuError> {
        Self::with_vertex(context, shader_code!("vertex"), fragment)
    }
    fn with_vertex(
        context: &super::ownership::Device,
        vertex: ShaderCode<'_>,
        fragment: ShaderCode<'_>,
    ) -> Result<Self, GpuError> {
        // These programs only produce numeric mask targets. Preparing unused
        // sRGB output variants would consume the fixed fragment patcher pool.
        let program = create_program_with_output(
            context,
            vertex,
            fragment,
            true,
            false,
            native::FragmentOutput::Patched,
        )?;
        let uniforms = std::array::from_fn(|index| program.uniform(NAMES[index]));
        Ok(Self { program, uniforms })
    }
    fn with_clipping(
        context: &super::ownership::Device,
        vertex: ShaderCode<'_>,
        fragment: ShaderCode<'_>,
        clipped: bool,
    ) -> Result<Self, GpuError> {
        let program = create_program_with_vertex(context, vertex, fragment, clipped, false)?;
        let uniforms = std::array::from_fn(|index| program.uniform(NAMES[index]));
        Ok(Self { program, uniforms })
    }
    fn presentation(context: &super::ownership::Device) -> Result<Self, GpuError> {
        let program = create_program_with_output(
            context,
            shader_code!("vertex"),
            shader_code!("present"),
            false,
            false,
            native::FragmentOutput::Srgb,
        )?;
        let uniforms = std::array::from_fn(|index| program.uniform(NAMES[index]));
        Ok(Self { program, uniforms })
    }
    #[inline(always)]
    fn uniform(&self, name: &str) -> Option<&Uniform> {
        self.uniforms[uniform_index(name)].as_ref()
    }
    #[inline(always)]
    pub fn float<'a>(&'a self, name: &str, value: f32) -> Option<UniformValue<'a>> {
        self.uniform(name).map(|u| UniformValue::Float(u, value))
    }
    #[inline(always)]
    pub fn int<'a>(&'a self, name: &str, value: i32) -> Option<UniformValue<'a>> {
        self.uniform(name).map(|u| UniformValue::Int(u, value))
    }
    #[inline(always)]
    pub fn vec2<'a>(&'a self, name: &str, value: [f32; 2]) -> Option<UniformValue<'a>> {
        self.uniform(name).map(|u| UniformValue::Vec2(u, value))
    }
    #[inline(always)]
    pub fn vec4<'a>(&'a self, name: &str, value: [f32; 4]) -> Option<UniformValue<'a>> {
        self.uniform(name).map(|u| UniformValue::Vec4(u, value))
    }
    #[inline(always)]
    pub fn array<'a>(&'a self, name: &str, value: &'a [[f32; 4]]) -> Option<UniformValue<'a>> {
        self.uniform(name)
            .map(|u| UniformValue::Vec4Array(u, value))
    }
}
pub(super) fn create_program(
    context: &super::ownership::Device,
    fragment: ShaderCode<'_>,
    implicit_source: bool,
    padded: bool,
    clipped: bool,
) -> Result<Program, GpuError> {
    create_program_with_vertex(
        context,
        if padded {
            shader_code!("effect_padded_vertex")
        } else if implicit_source {
            shader_code!("effect_vertex")
        } else {
            shader_code!("vertex")
        },
        fragment,
        clipped,
        false,
    )
}
fn create_program_with_vertex(
    context: &super::ownership::Device,
    vertex: ShaderCode<'_>,
    fragment: ShaderCode<'_>,
    clipped: bool,
    instanced: bool,
) -> Result<Program, GpuError> {
    create_program_with_output(
        context,
        vertex,
        fragment,
        clipped,
        instanced,
        native::FragmentOutput::Adaptive,
    )
}

fn create_program_with_output(
    context: &super::ownership::Device,
    vertex: ShaderCode<'_>,
    fragment: ShaderCode<'_>,
    clipped: bool,
    instanced: bool,
    output: native::FragmentOutput,
) -> Result<Program, GpuError> {
    let vertex_attributes = super::geometry::vertex_attributes();
    let instance_attributes = super::geometry::instance_attributes();
    let regular_attributes = attributes();
    let program = super::super::create_program(
        context,
        vertex,
        fragment,
        &[
            AttributeBinding {
                location: 0,
                name: if instanced { "a_corner" } else { "a_position" },
            },
            AttributeBinding {
                location: 1,
                name: "a_uv",
            },
            AttributeBinding {
                location: 2,
                name: "a_color",
            },
            AttributeBinding {
                location: 3,
                name: "a_window",
            },
            AttributeBinding {
                location: 4,
                name: "a_positions01",
            },
            AttributeBinding {
                location: 5,
                name: "a_positions23",
            },
        ],
        native::VertexLayout {
            stride: if instanced { 7 } else { 12 },
            attributes: if instanced {
                &vertex_attributes
            } else {
                &regular_attributes
            },
        },
        instanced.then_some(native::VertexLayout {
            stride: 12,
            attributes: &instance_attributes,
        }),
        clipped,
        output,
    )?;
    Ok(program)
}
pub(super) struct Programs {
    pub(super) srgb_output: std::cell::Cell<bool>,
    pub paint: paint::PaintPrograms,
    pub composite: Shader,
    pub extended_blend: Shader,
    transition: [std::cell::OnceCell<Shader>; 2],
    pub source_over: Shader,
    pub effect_resample: Shader,
    pub alpha_mask: Shader,
    pub mask_8: Shader,
    pub mask_16: Shader,
    pub mask_16_compact: Shader,
    pub mask_split_1: Shader,
    pub mask_split_2: Shader,
    pub mask_split_2_alpha: Shader,
    pub mask_32_compact: Shader,
    pub mask: Shader,
    pub mask_sample_chain: Shader,
    pub mask_threshold: Shader,
    pub mask_sample_chain_composite: Shader,
    pub mask_threshold_composite: Shader,
    pub mask_paired: [Shader; 4],
    pub mask_paired_composite: [Shader; 4],
    pub present: Shader,
    pub vertices: VertexBuffer,
    pub indices: IndexBuffer,
}
impl Programs {
    pub fn new(context: &super::ownership::Device) -> Result<Self, GpuError> {
        let attributes = attributes();
        let data = [
            [-1., 1., 0., 0.],
            [1., 1., 1., 0.],
            [1., -1., 1., 1.],
            [-1., -1., 0., 1.],
        ]
        .map(|p| crate::common::mesh::Vertex {
            position: [p[0], p[1]],
            uv: [p[2], p[3]],
            color: [1.; 4],
            source_window: [0.; 4],
        });
        Ok(Self {
            transition: std::array::from_fn(|_| std::cell::OnceCell::new()),
            srgb_output: std::cell::Cell::new(true),
            paint: paint::PaintPrograms::new(),
            composite: Shader::composite(context, shader_code!("composite"))?,
            extended_blend: Shader::composite(context, shader_code!("extended_blend"))?,
            source_over: Shader::composite(context, shader_code!("source_over"))?,
            effect_resample: Shader::composite(context, shader_code!("effect_resample"))?,
            alpha_mask: Shader::composite(context, shader_code!("alpha_mask"))?,
            mask_8: Shader::new(context, shader_code!("mask_8"))?,
            mask_16: Shader::new(context, shader_code!("mask_16"))?,
            mask_16_compact: Shader::new(context, shader_code!("mask_16_compact"))?,
            mask_split_1: Shader::new(context, shader_code!("mask_split_1"))?,
            mask_split_2: Shader::new(context, shader_code!("mask_split_2"))?,
            mask_split_2_alpha: Shader::new(context, shader_code!("mask_split_2_alpha"))?,
            mask_32_compact: Shader::new(context, shader_code!("mask_32_compact"))?,
            mask: Shader::new(context, shader_code!("mask"))?,
            mask_sample_chain: Shader::new(context, shader_code!("mask_sample_chain"))?,
            mask_threshold: Shader::new(context, shader_code!("mask_threshold"))?,
            // Composite quads already end at the integer clip bounds. Keeping
            // discard here would unnecessarily select a feedback pixel program.
            mask_sample_chain_composite: Shader::composite(
                context,
                shader_code!("mask_sample_chain_composite"),
            )?,
            mask_threshold_composite: Shader::composite(
                context,
                shader_code!("mask_threshold_composite"),
            )?,
            mask_paired: [
                Shader::new(context, shader_code!("mask_paired_aa"))?,
                Shader::new(context, shader_code!("mask_paired_ag"))?,
                Shader::new(context, shader_code!("mask_paired_ga"))?,
                Shader::new(context, shader_code!("mask_paired_gg"))?,
            ],
            mask_paired_composite: [
                Shader::composite(context, shader_code!("mask_paired_aa_composite"))?,
                Shader::composite(context, shader_code!("mask_paired_ag_composite"))?,
                Shader::composite(context, shader_code!("mask_paired_ga_composite"))?,
                Shader::composite(context, shader_code!("mask_paired_gg_composite"))?,
            ],
            // The final quad covers the viewport with no narrower scissor.
            // Omitting discard lets GXM schedule the texture fetch independently.
            present: Shader::presentation(context)?,
            vertices: context.vertex_buffer(bytemuck::cast_slice(&data), 12, &attributes)?,
            indices: context.index_buffer_u16(&[0, 1, 2, 0, 2, 3])?,
        })
    }
    pub fn transition(
        &self,
        context: &super::ownership::Device,
        masked: bool,
    ) -> Result<&Shader, GpuError> {
        let slot = &self.transition[usize::from(masked)];
        if slot.get().is_none() {
            let shader = Shader::composite(
                context,
                if masked {
                    shader_code!("masked_transition")
                } else {
                    shader_code!("transition")
                },
            )?;
            assert!(slot.set(shader).is_ok(), "single-threaded program creation");
        }
        Ok(slot.get().unwrap())
    }
    pub fn quad(&self, context: &super::ownership::Device, quad: Quad<'_>) -> Result<(), GpuError> {
        let _timing = reel_core::profile::Scope::new(reel_core::profile::Phase::Draw);
        let Quad {
            target,
            size,
            shader,
            textures,
            values,
            blend,
            scissor,
        } = quad;
        let mut geometry_values = Values::new();
        let mut draw_size = size;
        let mut draw_scissor = scissor;
        let values = if let Some(uniform) = shader.uniform("u_quad_rect") {
            let [x, y, width, height] = scissor.unwrap_or([0, 0, size[0], size[1]]);
            // The cropped quad owns pixel clipping. Use the physical viewport
            // so pooled padding does not request a second fragment clip.
            draw_size = match target {
                NativeTarget::Framebuffer(framebuffer) => framebuffer.size(),
                NativeTarget::Screen => size,
            };
            draw_scissor = None;
            geometry_values.extend_from_slice(values);
            geometry_values.push(UniformValue::Vec4(
                uniform,
                [x as f32, y as f32, width as f32, height as f32],
            ));
            geometry_values.extend(shader.vec4(
                "u_quad_scale",
                [
                    2. / draw_size[0] as f32,
                    -2. / draw_size[1] as f32,
                    1. / size[0] as f32,
                    1. / size[1] as f32,
                ],
            ));
            geometry_values.as_slice()
        } else {
            values
        };
        let draw = Draw {
            target,
            size: draw_size,
            program: &shader.program,
            vertices: &self.vertices,
            instances: None,
            indices: Some(&self.indices),
            range: 0..6,
            textures,
            uniforms: values,
            blend,
            scissor: draw_scissor,
        };
        context.draw(draw)?;
        Ok(())
    }
    pub fn present(
        &self,
        context: &super::ownership::Device,
        target: &resources::Target,
        size: [u32; 2],
    ) -> Result<(), GpuError> {
        // This pass replaces the whole surface. Match WGPU's clear load op so
        // tile renderers need not restore the previous swapchain image first.
        {
            context.clear(NativeTarget::Screen, [0., 0., 0., 1.])?;
        }
        let mut values = Values::new();
        values.extend(self.present.int("u_image", 0));
        self.quad(
            context,
            programs::Quad {
                target: NativeTarget::Screen,
                size,
                shader: &self.present,
                textures: &[&target.view],
                values: &values,
                blend: Blend::Replace,
                scissor: None,
            },
        )
    }
}
pub(super) fn attributes() -> [VertexAttribute; 4] {
    [
        VertexAttribute {
            location: 0,
            components: 2,
            offset: 0,
        },
        VertexAttribute {
            location: 1,
            components: 2,
            offset: 2,
        },
        VertexAttribute {
            location: 2,
            components: 4,
            offset: 4,
        },
        VertexAttribute {
            location: 3,
            components: 4,
            offset: 8,
        },
    ]
}
struct TargetStorage {
    device: super::ownership::Device,
    bytes: u64,
    feedback_pins: std::cell::Cell<usize>,
}
impl TargetStorage {
    fn new(device: &super::ownership::Device, bytes: u64) -> Result<Self, GpuError> {
        device.reserve(Domain::Target, bytes, "offscreen targets")?;
        Ok(Self {
            device: device.clone(),
            bytes,
            feedback_pins: std::cell::Cell::new(0),
        })
    }
}
impl Drop for TargetStorage {
    fn drop(&mut self) {
        self.device.release(Domain::Target, self.bytes);
    }
}
struct FeedbackPin {
    storage: Rc<TargetStorage>,
}
impl Drop for FeedbackPin {
    fn drop(&mut self) {
        self.storage
            .feedback_pins
            .set(self.storage.feedback_pins.get() - 1);
    }
}
#[derive(Clone)]
pub(super) struct Target {
    color_views: Option<Rc<super::target_encoding::Views>>,
    pub slot: usize,
    pub size: [u32; 2],
    pub view: Texture,
    pub framebuffer: Framebuffer,
    _storage: Rc<TargetStorage>,
    feedback_pin: Option<Rc<FeedbackPin>>,
}
impl Target {
    pub(super) fn set_encoding(
        &mut self,
        context: &super::ownership::Device,
        encoding: native::SurfaceEncoding,
    ) -> Result<(), GpuError> {
        if self.framebuffer.encoding() == encoding {
            return Ok(());
        }
        if self.color_views.is_none() {
            self.color_views = Some(Rc::new(super::target_encoding::Views::new(
                self.view.clone(),
                self.framebuffer.clone(),
            )));
        }
        (self.view, self.framebuffer) = self
            .color_views
            .as_ref()
            .unwrap()
            .select(context, encoding)?;
        Ok(())
    }
    pub(super) fn is_pinned(&self) -> bool {
        self._storage.feedback_pins.get() != 0
    }
    pub(super) fn pin_feedback(&self) -> Result<Self, GpuError> {
        let count = self
            ._storage
            .feedback_pins
            .get()
            .checked_add(1)
            .ok_or(GpuError::InvalidSize)?;
        self._storage.feedback_pins.set(count);
        let mut result = self.clone();
        result.feedback_pin = Some(Rc::new(FeedbackPin {
            storage: self._storage.clone(),
        }));
        Ok(result)
    }
    pub fn source_uv(&self, parent: [u32; 2], origin: [i32; 2]) -> [f32; 4] {
        let storage = self.view.size();
        crate::common::source_view::uv_mapping(parent, storage, origin)
    }
    pub fn frame_uv(&self, parent: [u32; 2]) -> [f32; 4] {
        crate::common::source_view::uv_mapping(parent, self.view.size(), [0; 2])
    }
    pub fn same_allocation(&self, other: &Self) -> bool {
        Rc::ptr_eq(&self._storage, &other._storage)
    }
    pub(super) fn allocation_identity(&self) -> usize {
        Rc::as_ptr(&self._storage) as usize
    }
    pub(super) fn cache_only(&self) -> bool {
        Rc::strong_count(&self._storage) == 1
    }
    pub fn new(
        context: &super::ownership::Device,
        size: [u32; 2],
        format: native::TargetFormat,
        target_storage: native::TargetStorage,
    ) -> Result<Self, GpuError> {
        let bytes = target_storage.layout(size, format)?.texture_bytes;
        let storage = TargetStorage::new(context, bytes)?;
        let view = context.create_target_texture_with_storage(size, format, target_storage)?;
        let framebuffer = context.framebuffer(&view)?;
        Ok(Self {
            slot: 0,
            view,
            framebuffer,
            size,
            _storage: Rc::new(storage),
            color_views: None,
            feedback_pin: None,
        })
    }
}
