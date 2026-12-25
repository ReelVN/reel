// Copyright 2026 Reel contributors
// SPDX-License-Identifier: Apache-2.0

//! Preserve ordinary mask DAGs in the shared typed drawing language.
use super::*;
use crate::stage::{MaskChannel, MaskOp, MaskProgram};

struct Builder {
    nodes: Vec<EffectNode>,
}
impl Builder {
    fn node(&mut self, ty: EffectType, op: EffectOp) -> Option<EffectNodeId> {
        let id = EffectNodeId(u32::try_from(self.nodes.len()).ok()?);
        self.nodes.push(EffectNode { ty, op });
        Some(id)
    }
    fn constant(&mut self, bits: u32) -> Option<EffectNodeId> {
        self.node(
            EffectType::Float,
            EffectOp::Constant(EffectValue::Float(bits)),
        )
    }
    fn binary(
        &mut self,
        op: EffectBinary,
        left: EffectNodeId,
        right: EffectNodeId,
    ) -> Option<EffectNodeId> {
        self.node(EffectType::Float, EffectOp::Binary { op, left, right })
    }
}

/// Lower a validated mask graph to the same immutable IR as authored effects.
///
/// The four numeric slots remain `progress`, `softness`, `x`, and `y`; whole-image
/// bindings retain their source order without embedding resource paths. Repeat is
/// applied to each requested coordinate before the existing texel-center clamp.
/// The internal string-mask threshold keeps its dedicated existing path.
pub fn lower_mask(program: &MaskProgram) -> Option<Arc<EffectProgram>> {
    if program.is_image_threshold() {
        return None;
    }
    let parameters = ["progress", "softness", "x", "y"]
        .map(|name| EffectParameter {
            name: name.into(),
            ty: EffectType::Float,
            default: Some(EffectValue::Float(0)),
        })
        .to_vec();
    let textures = (0..program.sources().len())
        .map(|index| EffectTextureParameter {
            name: format!("image_{index}").into(),
        })
        .collect();
    let mut builder = Builder { nodes: Vec::new() };
    let uv = builder.node(EffectType::Vec2, EffectOp::Input(EffectInput::Uv))?;
    let u = builder.node(EffectType::Float, EffectOp::Extract { value: uv, lane: 0 })?;
    let v = builder.node(EffectType::Float, EffectOp::Extract { value: uv, lane: 1 })?;
    let mut lowered: Vec<EffectNodeId> = Vec::with_capacity(program.operations().len());
    for operation in program.operations() {
        let at = |index: u32| lowered.get(index as usize).copied();
        let id = match *operation {
            MaskOp::Constant(bits) => builder.constant(bits)?,
            MaskOp::Parameter(index) => {
                builder.node(EffectType::Float, EffectOp::Parameter(u32::from(index)))?
            }
            MaskOp::Sample {
                image,
                channel,
                coordinates: [x, y, sx, sy],
                repeat,
            } => {
                let xs = builder.binary(EffectBinary::Multiply, u, at(sx)?)?;
                let mut xs = builder.binary(EffectBinary::Add, xs, at(x)?)?;
                let ys = builder.binary(EffectBinary::Multiply, v, at(sy)?)?;
                let mut ys = builder.binary(EffectBinary::Add, ys, at(y)?)?;
                if repeat & 1 != 0 {
                    xs = builder.node(
                        EffectType::Float,
                        EffectOp::Unary {
                            op: EffectUnary::Fract,
                            value: xs,
                        },
                    )?;
                }
                if repeat & 2 != 0 {
                    ys = builder.node(
                        EffectType::Float,
                        EffectOp::Unary {
                            op: EffectUnary::Fract,
                            value: ys,
                        },
                    )?;
                }
                let uv = builder.node(EffectType::Vec2, EffectOp::Vec2([xs, ys]))?;
                builder.node(
                    EffectType::Float,
                    EffectOp::TextureSample {
                        binding: image,
                        uv,
                        channel: match channel {
                            MaskChannel::Alpha => EffectTextureChannel::Alpha,
                            MaskChannel::Gray => EffectTextureChannel::Gray,
                        },
                    },
                )?
            }
            MaskOp::Add(a, b) => builder.binary(EffectBinary::Add, at(a)?, at(b)?)?,
            MaskOp::Subtract(a, b) => builder.binary(EffectBinary::Subtract, at(a)?, at(b)?)?,
            MaskOp::Multiply(a, b) => builder.binary(EffectBinary::Multiply, at(a)?, at(b)?)?,
            MaskOp::Pow(a, bits) => {
                // The mask contract defines x^0 as one even for x=0. Avoid the
                // backend-dependent pow(0,0), retaining the exact positive zero.
                if f32::from_bits(bits) == 0. {
                    builder.constant(1_f32.to_bits())?
                } else {
                    let zero = builder.constant(0)?;
                    let base = builder.binary(EffectBinary::Max, at(a)?, zero)?;
                    let power = builder.constant(bits)?;
                    builder.binary(EffectBinary::Pow, base, power)?
                }
            }
            MaskOp::Clamp(value, low, high) => {
                let low = builder.constant(low)?;
                let high = builder.constant(high)?;
                builder.node(
                    EffectType::Float,
                    EffectOp::Ternary {
                        op: EffectTernary::Clamp,
                        a: at(value)?,
                        b: low,
                        c: high,
                    },
                )?
            }
            MaskOp::Smoothstep(a, b, value) => builder.node(
                EffectType::Float,
                EffectOp::Ternary {
                    op: EffectTernary::Smoothstep,
                    a: at(a)?,
                    b: at(b)?,
                    c: at(value)?,
                },
            )?,
            MaskOp::ImageThreshold { .. } => return None,
        };
        lowered.push(id);
    }
    EffectProgram::with_textures(parameters, textures, builder.nodes, *lowered.last()?).ok()
}

#[cfg(test)]
mod tests {
    use super::*;

    fn graph(repeat: u8, sources: [&str; 2]) -> Arc<MaskProgram> {
        MaskProgram::new(
            vec![
                MaskOp::Constant(0),
                MaskOp::Constant(1_f32.to_bits()),
                MaskOp::Parameter(2),
                MaskOp::Parameter(3),
                MaskOp::Sample {
                    image: 0,
                    channel: MaskChannel::Alpha,
                    coordinates: [2, 3, 1, 1],
                    repeat,
                },
                // The second texture's offset depends on the first sampled value.
                MaskOp::Sample {
                    image: 1,
                    channel: MaskChannel::Gray,
                    coordinates: [4, 0, 1, 1],
                    repeat: repeat ^ 3,
                },
                MaskOp::Add(4, 5),
                MaskOp::Parameter(0),
                MaskOp::Subtract(6, 7),
                MaskOp::Parameter(1),
                MaskOp::Multiply(8, 9),
                MaskOp::Pow(10, 2_f32.to_bits()),
                MaskOp::Clamp(11, 0, 1_f32.to_bits()),
                MaskOp::Smoothstep(0, 1, 12),
            ],
            sources.map(Arc::from).to_vec(),
        )
        .unwrap()
    }

    #[test]
    fn structure_excludes_paths_and_live_values_while_threshold_keeps_its_fast_path() {
        let a = lower_mask(&graph(3, ["a", "b"])).unwrap();
        let b = lower_mask(&graph(3, ["different-a", "different-b"])).unwrap();
        assert!(a.same_structure(&b));
        assert_eq!(a.structure_hash(), b.structure_hash());
        assert_eq!(
            a.parameters()
                .iter()
                .map(|p| p.name.as_ref())
                .collect::<Vec<_>>(),
            ["progress", "softness", "x", "y"]
        );
        assert!(
            a.parameters()
                .iter()
                .all(|p| p.ty == EffectType::Float && p.default == Some(EffectValue::Float(0)))
        );
        assert_eq!(
            a.textures()
                .iter()
                .map(|p| p.name.as_ref())
                .collect::<Vec<_>>(),
            ["image_0", "image_1"]
        );
        assert!(lower_mask(&MaskProgram::image("a".into())).is_none());
    }
}
