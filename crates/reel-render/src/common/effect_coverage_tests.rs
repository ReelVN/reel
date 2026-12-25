//! Full-attachment variants preserve the author body and sampler/parameter ABI.
use super::*;
fn coverage_programs() -> [Arc<EffectProgram>; 4] {
    let mut scalar = Graph::default();
    let scalar_output = scalar.float(0.5);
    let scalar = scalar.finish(scalar_output);
    let mut solid = Graph::default();
    let lane = solid.float(0.5);
    let output = solid.node(EffectType::Vec4, EffectOp::Vec4([lane; 4]));
    [
        sampled_program(),
        sampling_program(30),
        scalar,
        solid.finish(output),
    ]
}

#[test]
fn full_target_keeps_local_bindings_without_discarding_fragments() {
    for language in [Language::Cg, Language::Wgsl] {
        for program in coverage_programs() {
            let local = compile_fragment(&program, language, 1 << 20).unwrap();
            let full = compile_fragment_variant(
                &program,
                language,
                OutputTail::Ordinary,
                FragmentCoverage::FullTarget,
                1 << 20,
            )
            .unwrap();
            let discards = |shader: &str| {
                shader.contains("discard;")
                    || shader.contains(cg::UV_KILL)
                    || shader.contains(cg::PIXEL_KILL)
            };
            assert!(discards(&local.source));
            assert!(!discards(&full.source));
            assert_eq!(full.parameters, local.parameters);
            assert_eq!(full.output_type, local.output_type);
            assert_eq!(full.source_sampler, local.source_sampler);
            #[cfg(feature = "wgpu")]
            if language == Language::Wgsl {
                crate::test_support::validate_wgsl("full target", &full.source);
            }
            assert!(matches!(
                compile_fragment_variant(
                    &program,
                    language,
                    OutputTail::AlphaCoverage,
                    FragmentCoverage::FullTarget,
                    1 << 20
                ),
                Err(GenerateError::UnsupportedTail)
            ));
        }
    }
}

#[test]
#[cfg(feature = "vita-shader-tests")]
fn full_target_cg_fragments_compile_the_actual_entry_points() {
    let compiler = gxp_compiler::Compiler::new().unwrap();
    for program in coverage_programs() {
        let full = compile_fragment_variant(
            &program,
            Language::Cg,
            OutputTail::Ordinary,
            FragmentCoverage::FullTarget,
            16384,
        )
        .unwrap();
        let binary = compiler
            .compile(gxp_compiler::Stage::Fragment, &full.source)
            .unwrap();
        assert_eq!(&binary[..4], b"GXP\0");
    }
}
