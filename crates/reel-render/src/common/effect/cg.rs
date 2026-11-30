//! Native typed-IR emission for Sony Cg. Source textures and framebuffers share
//! top-left coordinates; register interpolation retains float32 TEXCOORD lanes.

use super::*;
use std::fmt::Write;

#[path = "cg/normalized_output.rs"]
mod normalized_output;

const OUTPUT: &str = r#"
float4 reel_output(float4 color, float coverage) {
    float mode = reel_context[1].w;
    if (mode == 0.0) return color;
    float4 stored = color;
    if (mode == 1.0) stored = floor(clamp(color, 0.0, 1.0) * 255.0 + 0.5) / 255.0;
    return stored * coverage * reel_context[2].w;
}
"#;

// Only a proved nonnegative, finite output can eagerly evaluate both legs:
// multiplying an unselected NaN/infinity by zero would change the result.
// Author arithmetic, including signed-zero provenance, stays unchanged. A final
// zero sign from opacity may be lost by selection; GXM's UCHAR4 replacement or
// fixed-function source-over writes both signs to the same UNORM zero byte.
const NORMALIZED_OUTPUT: &str = r#"
float4 reel_output(float4 color, float coverage) {
    float mode = reel_context[1].w;
    float quantize = float(mode == 1.0);
    float terminal = float(mode != 0.0);
    float4 quantized = floor(clamp(color, 0.0, 1.0) * 255.0 + 0.5) / 255.0;
    float4 stored = color * (1.0 - quantize) + quantized * quantize;
    float4 composed = stored * coverage * reel_context[2].w;
    return color * (1.0 - terminal) + composed * terminal;
}
"#;

pub(super) const PIXEL_DISCARD: &str = "if (any(fragment_position.xy < reel_clip_rect.xy) || any(fragment_position.xy >= reel_clip_rect.zw)) discard;";
pub(super) const UV_DISCARD: &str = "if (any(uv < float2(0.0)) || any(uv > float2(1.0))) discard;";
pub(super) const PIXEL_KILL: &str = "clip(0.5 - float(any(fragment_position.xy < reel_clip_rect.xy) || any(fragment_position.xy >= reel_clip_rect.zw)));";
pub(super) const UV_KILL: &str =
    "clip(0.5 - float(any(uv < float2(0.0)) || any(uv > float2(1.0))));";

pub(super) fn compile(
    program: &EffectProgram,
    generated: GeneratedEffect,
    tail: OutputTail,
    coverage: FragmentCoverage,
    limit: usize,
) -> Result<EffectFragment, GenerateError> {
    compile_inner(program, generated, tail, coverage, None, limit)
}

pub(super) fn compile_diagonal(
    program: &EffectProgram,
    generated: GeneratedEffect,
    fixed_axis: u8,
    limit: usize,
) -> Result<EffectFragment, GenerateError> {
    compile_inner(
        program,
        generated,
        OutputTail::Ordinary,
        FragmentCoverage::Local,
        Some(fixed_axis),
        limit,
    )
}

fn compile_inner(
    program: &EffectProgram,
    generated: GeneratedEffect,
    tail: OutputTail,
    coverage: FragmentCoverage,
    fixed_axis: Option<u8>,
    limit: usize,
) -> Result<EffectFragment, GenerateError> {
    // Conditional discard forces otherwise ordinary texture/color programs into
    // per-instance mode on USSE. A kill predicate preserves the same rejection
    // while allowing the compiler to schedule four instances in parallel.
    let parallel_clip = coverage == FragmentCoverage::Local;
    let source_sampler = generated.samples_source || generated.output_type == EffectType::Float;
    let mut source =
        String::from("uniform float4 reel_context[10];\nuniform float4 reel_clip_rect;\n");
    let masked = tail == OutputTail::AlphaCoverage;
    // The ordinary GXM tail has finite coverage/opacity in [0, 1] and modes
    // 0/1/2. Preserve its original quantization and multiplication order while
    // letting the compiler keep a proved normalized program in parallel mode.
    let normalized_output = tail == OutputTail::Ordinary && normalized_output::proven(program);
    source.push_str(&generated.declarations);
    if masked {
        writeln!(
            source,
            "uniform sampler2D reel_composite_mask : TEXUNIT{};",
            program.textures().len() + usize::from(source_sampler)
        )
        .unwrap();
    }
    if source_sampler {
        source.push_str("uniform sampler2D reel_source : TEXUNIT0;\n");
    }
    if generated.samples_source {
        source.push_str(r#"
float4 reel_source_sample(float2 uv) {
    float3 p = float3(clamp(uv, 0.0, 1.0), 1.0);
    float2 q = float2(dot(reel_context[2].xyz, p), dot(reel_context[3].xyz, p));
    float2 half_texel = 0.5 / reel_context[5].zw;
    q = clamp(q, reel_context[6].xy + half_texel, reel_context[6].xy + reel_context[6].zw - half_texel);
    return tex2Dlod(reel_source, float4(q, 0.0, 0.0));
}
"#);
    }
    if let Some(axis) = fixed_axis {
        let (fixed, fixed_row, fixed_extent, varying, varying_row, varying_extent, q) = if axis == 0
        {
            ("x", 2, "z", "y", 3, "w", "float2(fixed_axis, mapped)")
        } else {
            ("y", 3, "w", "x", 2, "z", "float2(mapped, fixed_axis)")
        };
        let fixed_point = if axis == 0 {
            "float3(clamp(uv, 0.0, 1.0), 0.0, 1.0)"
        } else {
            "float3(0.0, clamp(uv, 0.0, 1.0), 1.0)"
        };
        let varying_point = if axis == 0 {
            "float3(0.0, clamp(uv.y, 0.0, 1.0), 1.0)"
        } else {
            "float3(clamp(uv.x, 0.0, 1.0), 0.0, 1.0)"
        };
        // Keep dot3 rather than scalar multiply/add: Sony retains the original
        // dot instruction and its rounding. The finite diagonal mapping makes
        // the omitted coordinate multiply a signed zero. The positive texel
        // center clamp removes its possible zero-sign difference.
        writeln!(source, r#"
float reel_source_fixed_axis(float uv) {{
    float mapped = dot(reel_context[{fixed_row}].xyz, {fixed_point});
    return clamp(mapped, reel_context[6].{fixed} + 0.5 / reel_context[5].{fixed_extent}, reel_context[6].{fixed} + reel_context[6].{fixed_extent} - 0.5 / reel_context[5].{fixed_extent});
}}
float4 reel_source_sample_diagonal(float2 uv, float fixed_axis) {{
    float mapped = dot(reel_context[{varying_row}].xyz, {varying_point});
    mapped = clamp(mapped, reel_context[6].{varying} + 0.5 / reel_context[5].{varying_extent}, reel_context[6].{varying} + reel_context[6].{varying_extent} - 0.5 / reel_context[5].{varying_extent});
    return tex2Dlod(reel_source, float4({q}, 0.0, 0.0));
}}
"#).unwrap();
    }
    source.push_str(if normalized_output {
        NORMALIZED_OUTPUT
    } else {
        OUTPUT
    });
    if masked {
        source = source.replace("return stored * coverage * reel_context[2].w;", "if (reel_context[3].w != 0.0) { stored *= reel_context[2].w; stored = floor(clamp(stored, 0.0, 1.0) * 255.0 + 0.5) / 255.0; return stored * coverage; } return stored * coverage * reel_context[2].w;");
    }
    texture_functions(program, source_sampler, &mut source, limit)?;
    source.push_str(&generated.function);
    source.push_str("\nfloat4 main(float2 v_uv : TEXCOORD0, float4 fragment_position : WPOS");
    if generated.output_type == EffectType::Float {
        source.push_str(", float2 reel_implicit_source_uv : TEXCOORD1");
    }
    if masked {
        source.push_str(", float2 reel_mask_uv : TEXCOORD2");
    }
    source.push_str(") : COLOR {\n");
    if masked {
        source.push_str("float reel_tail_coverage = clamp(tex2D(reel_composite_mask,reel_mask_uv).a,0.0,1.0);\n");
    } else {
        source.push_str("float reel_tail_coverage = 1.0;\n");
    }
    if coverage == FragmentCoverage::Local {
        source.push_str(if parallel_clip {
            PIXEL_KILL
        } else {
            PIXEL_DISCARD
        });
        source.push('\n');
    }
    if generated.output_type == EffectType::Float {
        source.push_str(
            "float4 reel_implicit_source = tex2D(reel_source, reel_implicit_source_uv);\n",
        );
    }
    source.push_str(
        r#"
    float3 p = float3(v_uv * reel_context[5].xy, 1.0);
    float2 uv = float2(dot(reel_context[0].xyz, p), dot(reel_context[1].xyz, p));
"#,
    );
    if coverage == FragmentCoverage::Local {
        source.push_str("    ");
        source.push_str(if parallel_clip { UV_KILL } else { UV_DISCARD });
        source.push('\n');
    } else {
        source.push_str(
            "    if (any(uv < float2(0.0)) || any(uv > float2(1.0))) return float4(0.0);\n",
        );
    }
    source.push_str("    float2 position = reel_context[4].xy + uv * reel_context[4].zw;\n");
    if generated.output_type == EffectType::Float {
        source.push_str("float coverage = clamp(reel_effect(uv, position, reel_context[4].zw), 0.0, 1.0); float mode = reel_context[0].w; if (mode >= 2.0) { coverage = 1.0 - coverage; } if (mode == 1.0 || mode == 2.0) { return reel_output(float4(coverage), reel_tail_coverage); } return reel_output(reel_implicit_source * coverage, reel_tail_coverage);\n}\n");
    } else {
        source.push_str("return reel_output(reel_effect(uv, position, reel_context[4].zw), reel_tail_coverage);\n}\n");
    }
    if source.len() > limit && normalized_output {
        // Drop the optional output specialization when the source budget requires it.
        source = source.replace(NORMALIZED_OUTPUT, OUTPUT);
    }
    if source.len() > limit {
        return Err(GenerateError::SourceLimit { limit });
    }
    Ok(EffectFragment {
        source,
        parameters: generated.parameters,
        output_type: generated.output_type,
        source_sampler,
    })
}

fn texture_functions(
    program: &EffectProgram,
    source_sampler: bool,
    source: &mut String,
    limit: usize,
) -> Result<(), GenerateError> {
    let count = program.textures().len();
    if count == 0 {
        return Ok(());
    }
    if count > limit / 16 {
        return Err(GenerateError::SourceLimit { limit });
    }
    let mut channels = vec![0u8; count];
    for node in program.nodes() {
        if let EffectOp::TextureSample {
            binding, channel, ..
        } = node.op
        {
            channels[binding as usize] |= match channel {
                EffectTextureChannel::Color => 1,
                EffectTextureChannel::Alpha => 2,
                EffectTextureChannel::Gray => 4,
            };
        }
    }
    writeln!(source, "uniform float4 reel_texture_meta[{}];", count * 2).unwrap();
    source.push_str(include_str!("../../gxm/shaders/yuv422.cg"));
    if channels.iter().any(|usage| usage & 4 != 0) {
        source.push_str("float3 reel_texture_encode(float3 x){return lerp(1.055*pow(max(x,float3(0.0)),float3(1.0/2.4))-0.055,12.92*x,step(x,float3(0.0031308)));}\n");
    }
    for (binding, usage) in channels.into_iter().enumerate() {
        if usage == 0 {
            continue;
        }
        writeln!(
            source,
            "uniform sampler2D reel_texture_{binding} : TEXUNIT{};",
            binding + usize::from(source_sampler)
        )
        .unwrap();
        writeln!(source, "float4 reel_texture_{binding}_read(float2 uv){{float4 t=reel_texture_meta[{}];float4 m=reel_texture_meta[{}];float2 h=m.xy,o=m.zw;float2 at=clamp(o+uv*t.xy,o+h,o+t.xy-h);float4 s=tex2Dlod(reel_texture_{binding},float4(reel_yuv422_uv(at,step(4.0,t.w)),0.0,0.0));if(t.w==1.0)s.a=1.0;if(t.w==2.0)s.rgb=min(s.rgb,float3(s.a));if(t.w>=3.0)s=reel_decode_yuv422(s);return s;}}", binding*2,binding*2+1).unwrap();
        if usage & 1 != 0 {
            writeln!(source,"float4 reel_texture_{binding}_color(float2 uv){{return reel_texture_{binding}_read(uv);}}").unwrap();
        }
        if usage & 2 != 0 {
            writeln!(source,"float reel_texture_{binding}_alpha(float2 uv){{return reel_texture_{binding}_read(uv).a;}}").unwrap();
        }
        if usage & 4 != 0 {
            writeln!(source,"float reel_texture_{binding}_gray(float2 uv){{float4 s=reel_texture_{binding}_read(uv);float3 rgb=s.a>0.0?clamp(s.rgb/s.a,0.0,1.0):float3(0.0);if(reel_texture_meta[{}].z==0.0)rgb=reel_texture_encode(rgb);return dot(rgb,float3(0.2126,0.7152,0.0722));}}",binding*2).unwrap();
        }
        if source.len() > limit {
            return Err(GenerateError::SourceLimit { limit });
        }
    }
    Ok(())
}
