//! Lower scalar masks to a single image lookup when the graph permits it.
use super::*;
use super::{
    programs::{MaskKind, Target, Values},
    replay::Context,
};
use reel_ui::{
    frame::FrameImageMask,
    kurbo::Affine,
    stage::{MaskChannel, MaskOp, MaskProgram},
};

pub(super) const OPERATION_CAPACITY: usize = 32;

/// A channel, a smooth ramp over that channel, or the image shorthand.
/// Only the sampled rank varies per pixel. Bind its mapping and ramp once.
struct ImageMask {
    mapping: [f32; 4],
    flags: [f32; 4],  // repeat X/Y, gray, reverse
    values: [f32; 4], // edge, inverse width, smooth ramp, multiply by alpha
}
fn image_mask(program: &MaskProgram, params: [f32; 5]) -> Option<ImageMask> {
    if program.is_image_threshold() {
        let [progress, width, _, _, invert] = params;
        // Endpoints cover the entire image independently of sampled alpha.
        let values = if progress <= 0. {
            [-1., 0., 0., 0.]
        } else if progress >= 1. {
            [1., 0., 0., 0.]
        } else if width > 0. {
            [progress * (1. + width), width.recip(), 0., 1.]
        } else {
            [progress, 0., 0., 1.]
        };
        return Some(ImageMask {
            mapping: [0., 0., 1., 1.],
            flags: [0., 0., 1., f32::from(invert != 0.)],
            values,
        });
    }
    let ops = program.operations();
    let mut scalar = [None; OPERATION_CAPACITY];
    for (i, op) in ops.iter().enumerate() {
        let get = |id: u32| scalar[id as usize];
        scalar[i] = match *op {
            MaskOp::Constant(bits) => Some(f32::from_bits(bits)),
            MaskOp::Parameter(p) => Some(params[p as usize]),
            MaskOp::Add(a, b) => get(a).zip(get(b)).map(|(a, b)| a + b),
            MaskOp::Subtract(a, b) => get(a).zip(get(b)).map(|(a, b)| a - b),
            MaskOp::Multiply(a, b) => get(a).zip(get(b)).map(|(a, b)| a * b),
            _ => None,
        };
    }
    let get = |id: u32| scalar[id as usize].filter(|x| x.is_finite());
    let (rank, values) = match *ops.last()? {
        MaskOp::Smoothstep(start, end, x) => {
            let MaskOp::Add(base, width) = ops[end as usize] else {
                return None;
            };
            if base != start {
                return None;
            }
            let width = get(width)?;
            let slope = if width == 0. { 0. } else { width.recip() };
            if !slope.is_finite() {
                return None;
            }
            (start as usize, [get(x)?, slope, 1., 0.])
        }
        _ => (ops.len() - 1, [0., -1., 0., 0.]),
    };
    let (sample, reverse) = match ops[rank] {
        MaskOp::Subtract(one, sample) if get(one) == Some(1.) => (sample as usize, 1.),
        _ => (rank, 0.),
    };
    let MaskOp::Sample {
        image: 0,
        channel,
        coordinates: [x, y, sx, sy],
        repeat,
    } = ops[sample]
    else {
        return None;
    };
    Some(ImageMask {
        mapping: [get(x)?, get(y)?, get(sx)?, get(sy)?],
        flags: [
            f32::from(repeat & 1),
            f32::from(repeat >> 1),
            f32::from(channel == MaskChannel::Gray),
            reverse,
        ],
        values,
    })
}

fn encode_operation(operation: &MaskOp) -> [f32; 4] {
    match *operation {
        MaskOp::Constant(bits) => [0., f32::from_bits(bits), 0., 0.],
        MaskOp::Parameter(p) => [1., f32::from(p), 0., 0.],
        MaskOp::Sample {
            image,
            channel,
            coordinates: [x, y, sx, sy],
            repeat,
        } => [
            if channel == MaskChannel::Alpha {
                2.
            } else {
                3.
            },
            image as f32,
            // Validated references fit in five bits. These small integers are
            // exact in 32-bit floats and share the otherwise spare lanes.
            x as f32 + 32. * y as f32,
            sx as f32 + 32. * sy as f32 + 1024. * f32::from(repeat),
        ],
        MaskOp::Add(a, b) => [4., a as f32, b as f32, 0.],
        MaskOp::Subtract(a, b) => [5., a as f32, b as f32, 0.],
        MaskOp::Multiply(a, b) => [6., a as f32, b as f32, 0.],
        MaskOp::Pow(a, p) => [7., a as f32, f32::from_bits(p), 0.],
        MaskOp::Clamp(a, min, max) => [8., a as f32, f32::from_bits(min), f32::from_bits(max)],
        MaskOp::Smoothstep(a, b, x) => [9., a as f32, b as f32, x as f32],
        MaskOp::ImageThreshold { .. } => unreachable!("the image shorthand has a single sample"),
    }
}
/// Transition coverage mixes the old and incoming layers directly, without
/// a temporary mask texture or a second fullscreen pass.
#[derive(Clone, Copy)]
pub(super) enum Output<'a> {
    Coverage,
    Over(&'a Target, f32),
    Transition(&'a Target, &'a Target),
}

impl Context<'_> {
    pub fn mask_expression(
        &mut self,
        definition: &FrameImageMask,
        transform: Affine,
    ) -> Result<Target, GpuError> {
        let target = self.coverage_target()?;
        self.draw_mask(&target, definition, transform, Output::Coverage)?;
        Ok(target)
    }

    pub(super) fn draw_mask(
        &mut self,
        target: &Target,
        definition: &FrameImageMask,
        transform: Affine,
        output: Output<'_>,
    ) -> Result<(), GpuError> {
        let at = self.state.at;
        let reject = move |record: &'static str| {
            at.map_or_else(
                || GpuError::Device(record.into()),
                |at| GpuError::Unsupported { at, record },
            )
        };
        if self.state.scissor.empty() {
            return Ok(());
        }
        let Some(uv) = mask_uv(definition, transform) else {
            // An empty transition mask is zero everywhere, exposing only the old layer.
            return match output {
                Output::Transition(old, _) => self.combine(
                    target,
                    old,
                    old,
                    1.,
                    0.,
                    replay::CompositeOperation::Transition(0.),
                ),
                _ => Ok(()),
            };
        };
        let composite = match output {
            Output::Coverage => None,
            Output::Over(source, alpha) => Some((source, source, [alpha, 0., 0., 0.])),
            Output::Transition(old, new) => {
                self.ensure_sampled(&new.view)?;
                Some((old, new, [1., 1., 0., 0.]))
            }
        };
        if let Some((source, _, _)) = composite {
            self.ensure_sampled(&source.view)?;
        }
        self.ensure_target(target)?;
        let image_mask = image_mask(&definition.program, definition.parameters);
        let ops = definition.program.operations();
        let white = self.white()?;
        let mut textures = [&white.storage.planes[0]; 6];
        let mut texels = [[1., 1., 0., 0.]; 4];
        let mut dimensions = [[1., 1., 0., 0.]; 4];
        for (index, handle) in definition.images.iter().enumerate() {
            let image = self
                .images
                .get(handle)
                .ok_or_else(|| reject("mask image is not resident"))?;
            texels[index] = image.texture_metadata()[0];
            dimensions[index] = [
                image.layout.storage_size[0] as f32,
                image.layout.storage_size[1] as f32,
                image.layout.uv_origin()[0] as f32,
                image.layout.uv_origin()[1] as f32,
            ];
            textures[index] = image.texture();
            self.gpu.set_repeat(textures[index], [false; 2])?;
        }
        let (kind, capacity) = match &image_mask {
            Some(m) if m.flags[..2] == [0.; 2] && texels[0][..2] == [1.; 2] => (MaskKind::Image, 0),
            Some(_) => (MaskKind::Region, 0),
            None => match ops.len() {
                0..=8 => (MaskKind::Ops8, 8),
                9..=16 => (MaskKind::Ops16, 16),
                _ => (MaskKind::Ops32, OPERATION_CAPACITY),
            },
        };
        let shader = self.programs.mask(self.gpu, kind, composite.is_some())?;
        let mut operations = [[0.; 4]; OPERATION_CAPACITY];
        let mut values = Values::new();
        for (name, unit) in [
            ("u_image0", 0),
            ("u_image1", 1),
            ("u_image2", 2),
            ("u_image3", 3),
        ] {
            values.extend(shader.int(name, unit));
        }
        if let Some((source, second, params)) = composite {
            textures[4] = &source.view;
            textures[5] = &second.view;
            values.extend(shader.int("u_source", 4));
            values.extend(shader.int("u_mask", 5));
            values.extend(shader.vec4("u_params", params));
            values.extend(shader.vec4("u_source_uv", source.frame_uv(self.state.size)));
            values.extend(shader.vec4("u_mask_uv", second.frame_uv(self.state.size)));
        }
        let [a, b, c, d, e, f] = uv.as_coeffs().map(|v| v as f32);
        values.extend(shader.array("u_texels[0]", &texels));
        values.extend(shader.array("u_dimensions[0]", &dimensions));
        values.extend(shader.vec4("u_uv0", [a, c, e, 0.]));
        values.extend(shader.vec4("u_uv1", [b, d, f, 0.]));
        if let Some(mask) = image_mask {
            values.extend(shader.vec4("u_mapping", mask.mapping));
            values.extend(shader.vec4("u_values", mask.values));
            values.extend(shader.vec4("u_flags", mask.flags));
        } else {
            for (dest, op) in operations.iter_mut().zip(ops) {
                *dest = encode_operation(op);
            }
            values.extend(shader.array("u_ops[0]", &operations[..capacity]));
            values.extend(shader.vec4("u_values", definition.parameters[..4].try_into().unwrap()));
            values.extend(shader.int("u_count", ops.len() as i32));
        }
        self.programs.quad(
            self.gpu,
            programs::Quad {
                target: native::Target::Framebuffer(&target.framebuffer),
                size: self.state.size,
                shader,
                textures: &textures[..if composite.is_some() { 6 } else { 4 }],
                values: &values,
                blend: if matches!(output, Output::Over(..)) {
                    native::Blend::Premultiplied
                } else {
                    native::Blend::Replace
                },
                scissor: self.native_scissor(),
            },
        )
    }
}

fn mask_uv(definition: &FrameImageMask, transform: Affine) -> Option<Affine> {
    if definition.bounds.width() <= 0.
        || definition.bounds.height() <= 0.
        || transform.determinant() == 0.
    {
        return None;
    }
    Some(
        Affine::scale_non_uniform(
            1. / definition.bounds.width(),
            1. / definition.bounds.height(),
        ) * Affine::translate((-definition.bounds.x0, -definition.bounds.y0))
            * transform.inverse(),
    )
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn packed_sample_references_preserve_coordinates_and_repeat_bits() {
        for repeat in 0..4 {
            for x in 0..32 {
                for y in 0..32 {
                    let sx = 31 - x;
                    let sy = 31 - y;
                    let operation = MaskOp::Sample {
                        image: 3,
                        channel: MaskChannel::Gray,
                        coordinates: [x, y, sx, sy],
                        repeat,
                    };
                    let value = encode_operation(&operation);
                    assert_eq!(value[0..2], [3., 3.]);
                    // Decode with the same floating point operations as the Cg shader.
                    assert_eq!(
                        [value[2] % 32., (value[2] / 32.).floor()],
                        [x as f32, y as f32]
                    );
                    assert_eq!(
                        [value[3] % 32., (value[3] / 32.).floor() % 32.],
                        [sx as f32, sy as f32]
                    );
                    assert_eq!((value[3] / 1024.).floor(), f32::from(repeat));
                }
            }
        }
    }
}
