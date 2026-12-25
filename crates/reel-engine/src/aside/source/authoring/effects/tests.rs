use super::*;

fn analyzed(code: &str) -> h::AnalyzedModule {
    let environment = super::super::environment();
    aside_compiler::analyze_module(
        code,
        &aside_compiler::AnalysisOptions {
            module: "game::effects".into(),
            source_path: Some("src/effects.aside".into()),
            version: "1".into(),
            hosts: environment.globals(),
            ..Default::default()
        },
        &mut environment.resolver(&Default::default()),
    )
    .unwrap()
    .into_module()
    .unwrap()
}
fn compile(code: &str) -> Result<CompiledEffect, EffectDiagnostic> {
    let module = analyzed(code);
    let entry = EffectFunction {
        module: 0,
        function: h::FunctionId((module.functions().len() - 1) as u32),
    };
    compile_effect(&[(&module).into()], entry)
}

#[test]
fn typed_source_helpers_loops_and_source_sampling_form_one_program() {
    let code = r#"
use std::math::{sin as wave, atan2, hypot, min, max};
fn rotate(x: float, y: float, time: float) -> float {
    wave(atan2(x: x, y: y) + time) * hypot(y: y, x: x)
}
fn surface(pixel, time: float, strength: float = 0.2) -> (float, float, float, float) {
    let (u, v) = pixel.uv;
    let mut value = rotate(u, v, time);
    for i in 0..5 { value += wave(value + time); }
    if value < 0.0 { return (0.0, 0.0, 0.0, 1.0); }
    let (r, g, b, a) = pixel.sample((u, v));
    (min(r * (1.0 + value * strength), 1.0), max(g, 0.25), b, a)
}
"#;
    let output = compile(code).unwrap();
    assert_eq!(
        output
            .program
            .parameters()
            .iter()
            .map(|p| p.name.as_ref())
            .collect::<Vec<_>>(),
        ["time", "strength"]
    );
    assert_eq!(
        output.program.parameters()[1].default,
        Some(Constant::Float(0.2_f32.to_bits()))
    );
    assert!(matches!(
        output.program.nodes()[output.program.output().0 as usize].op,
        Op::Select { .. }
    ));
    assert_eq!(
        output
            .program
            .nodes()
            .iter()
            .filter(|n| matches!(n.op, Op::SourceSample { .. }))
            .count(),
        1
    );
    assert_eq!(
        output
            .program
            .nodes()
            .iter()
            .filter(|n| matches!(n.op, Op::Unary { op: Unary::Sin, .. }))
            .count(),
        6
    );
    for expected in [Binary::Min, Binary::Max] {
        assert!(
            output
                .program
                .nodes()
                .iter()
                .any(|node| matches!(node.op, Op::Binary { op, .. } if op == expected))
        );
    }
}

#[test]
fn unsupported_effect_state_and_structure_report_original_ranges() {
    for (code, expected) in [
        (
            "use std::math::to_int; fn surface(pixel, time: float) { for i in 0..to_int(time) {} (0.0,0.0,0.0,1.0) }",
            "compile-time constants",
        ),
        (
            "fn recurse(value: float) -> float { recurse(value) } fn surface(pixel, time: float) { (recurse(time),0.0,0.0,1.0) }",
            "cannot recurse",
        ),
        (
            "fn surface(pixel) { await delay(1.0).run(); (0.0,0.0,0.0,1.0) }",
            "cannot wait",
        ),
        (
            "fn surface(pixel) { pixel.uv + (0.1,0.2) }",
            "scalar numbers",
        ),
        (
            "let state = model({value: 1.0}); fn surface(pixel) { (state.value,0.0,0.0,1.0) }",
            "external runtime state",
        ),
        (
            "fn surface(pixel) { if pixel.uv { (0.0,0.0,0.0,1.0) } else { (0.0,0.0,0.0,1.0) } }",
            "bool condition",
        ),
        (
            "fn surface(pixel: float) { (0.0,0.0,0.0,1.0) }",
            "does not satisfy float",
        ),
    ] {
        let error = compile(code).unwrap_err();
        assert!(error.message.contains(expected), "{error:?}");
        assert!(!error.span.is_empty());
        assert!(code.get(aside_compiler::byte_range(error.span)).is_some());
    }
}
