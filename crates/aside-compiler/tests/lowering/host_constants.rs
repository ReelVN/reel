use super::*;
use aside_compiler::semantic::{
    CompileConstant, ExternalSymbol, HostEnvironment, HostResolver, ModuleInterface,
};

fn platform(target: &str) -> HostEnvironment {
    let module = ModuleInterface {
        canonical_path: "platform".into(),
        version: "1".into(),
        exports: vec![ExternalSymbol::constant(
            "target",
            CompileConstant::Utf8(target.into()),
        )],
    };
    HostEnvironment::new(Default::default(), [module], Vec::new())
}

fn target(source: &str, target: &str) -> lowering::Compilation {
    compile_with(source, platform(target).resolver(&Default::default()))
}

fn compile_with(source: &str, mut resolver: HostResolver<'_>) -> lowering::Compilation {
    let analysis = analyze_module(source, &AnalysisOptions::default(), &mut resolver).unwrap();
    assert!(analysis.is_ok(), "{:?}", analysis.diagnostics);
    lowering::compile(
        &analysis.into_module().unwrap(),
        &Linkage::default(),
        &[],
        Options::default(),
    )
    .unwrap()
}

#[test]
fn imported_constants_select_branches_and_preserve_shadowing_and_dynamic_conditions() {
    let source = r#"
        use platform;
        use platform::target as selected;
        fn selected_branch() {
            if platform.target == "vita" && !(selected != "vita") { 99117 } else { 99229 }
        }
        fn dynamic(flag: bool) { if flag { 99331 } else { 99443 } }
        fn shadowed() {
            let platform = { target: "desktop" };
            if platform.target == "vita" { 99557 } else { 99661 }
        }
    "#;
    let environment = platform("desktop");
    let aliases = Default::default();
    let mut selected = environment.resolver(&aliases);
    let vita = CompileConstant::Utf8("vita".into());
    assert!(
        selected
            .override_constant("platform", "unknown", vita.clone())
            .is_err()
    );
    assert!(
        selected
            .override_constant("platform", "target", CompileConstant::Int(1))
            .is_err()
    );
    selected
        .override_constant("platform", "target", vita)
        .unwrap();
    for (resolver, present, absent) in [
        (selected, 99117, 99229),
        (environment.resolver(&aliases), 99229, 99117),
    ] {
        let compiled = compile_with(source, resolver);
        let constants = &compiled.program.package().constants;
        assert!(constants.contains(&bc::Const::Int(present)));
        assert!(!constants.contains(&bc::Const::Int(absent)));
        for value in [99331, 99443, 99557, 99661] {
            assert!(constants.contains(&bc::Const::Int(value)));
        }
    }
}

#[test]
fn constant_conditions_keep_boolean_short_circuit_and_float_equality() {
    let compiled = target(
        r#"
        use platform;
        fn fail() { throw "called"; }
        fn main() {
            if (platform.target == "vita" || fail()) && -0.0 == 0.0 { 99773 } else { 99887 }
        }
    "#,
        "vita",
    );
    assert!(
        compiled
            .program
            .package()
            .constants
            .contains(&bc::Const::Int(99773))
    );
    assert!(
        !compiled
            .program
            .package()
            .constants
            .contains(&bc::Const::Int(99887))
    );
}

#[test]
fn unselected_branches_still_have_source_diagnostics() {
    let analysis = analyze_module(
        "fn main() { if false { missing(); } }",
        &AnalysisOptions::default(),
        &mut NoModules,
    )
    .unwrap();
    assert!(!analysis.is_ok());
}

#[test]
fn source_aliases_keep_runtime_initialization_and_reads() {
    let compiled = target(
        r#"
        use platform;
        fn main() {
            let selected = platform.target;
            if selected == "vita" { 9911223 } else { 9933445 }
        }
    "#,
        "vita",
    );
    let constants = &compiled.program.package().constants;
    assert!(constants.contains(&bc::Const::Int(9911223)));
    assert!(constants.contains(&bc::Const::Int(9933445)));
}

#[test]
fn unselected_closures_classes_and_defaults_have_no_executable_or_constant_payload() {
    let compiled = target(
        r#"
        use platform;
        fn main() {
            if platform.target == "vita" {
                let call = || 9911111;
                call()
            } else {
                fn discarded(arg = 9922222) { 9933333 }
                class Unused { fn sample(self) { 9944444 } }
                let closure = || 9955555;
                (discarded(), Unused(), closure())
            }
        }
    "#,
        "vita",
    );
    let package = compiled.program.package();
    assert!(package.constants.contains(&bc::Const::Int(9911111)));
    for value in [9922222, 9933333, 9944444, 9955555] {
        assert!(
            !package.constants.contains(&bc::Const::Int(value)),
            "{value}"
        );
    }
    assert!(
        compiled
            .metadata
            .functions
            .iter()
            .filter(|f| f.output.is_none())
            .count()
            >= 3
    );
}
