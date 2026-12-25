//! Real source graphs, B02 round trips, shared bindings and initialization.
use aside_compiler::{AnalysisOptions, lowering, semantic::*};
use aside_vm::{RootOwner, SessionEpoch, Value, ValueTag, bytecode as bc, executor::*};

fn compile(inputs: &[(&str, &str)]) -> lowering::ProjectCompilation {
    let inputs = inputs
        .iter()
        .map(|&(path, source)| SourceModule {
            canonical_path: path.into(),
            source_path: Some(format!("{path}.aside")),
            version: "1".into(),
            source: source.into(),
        })
        .collect::<Vec<_>>();
    let mut analysis =
        analyze_project(&inputs, &AnalysisOptions::default(), &mut NoModules).unwrap();
    assert!(analysis.is_ok(), "{:?}", analysis.diagnostics);
    let plan = std::mem::take(&mut analysis.plan);
    let modules = analysis.into_modules().unwrap();
    let seed = bc::verify(
        bc::BytecodePackage::<Vec<bc::Instruction>>::default(),
        bc::Limits::default(),
    )
    .unwrap();
    let links = vec![Vec::new(); modules.len()];
    lowering::compile_project(
        modules,
        &plan,
        &seed,
        &[],
        &links,
        &[],
        lowering::Options::default(),
    )
    .unwrap()
}
fn drive(vm: &mut Vm, function: bc::FunctionId) -> RunOutcome {
    let task = vm
        .start(function, &[], RootOwner(1), bc::Context::Ordinary)
        .unwrap();
    for _ in 0..100_000 {
        let outcome = vm
            .run_slice(
                task,
                SliceBudget {
                    instructions: 1,
                    ..Default::default()
                },
                || 0,
            )
            .unwrap();
        if !matches!(outcome, RunOutcome::BudgetYield(_)) {
            return outcome;
        }
    }
    panic!("module execution failed to progress");
}
fn value(vm: &mut Vm, function: bc::FunctionId) -> Value {
    let outcome = drive(vm, function);
    let RunOutcome::Returned(delivery) = outcome else {
        panic!("{outcome:?}")
    };
    let value = vm.delivery_value(delivery).unwrap();
    vm.discard_delivery(delivery).unwrap();
    value
}

#[test]
fn enum_namespaces_import_as_types_and_construct_ordinarily() {
    let compilation = compile(&[
        (
            "shared",
            r#"pub enum Menu { Back, Load(slot: int) }
            pub fn resume() -> Menu { Menu.Load(40) }"#,
        ),
        (
            "main",
            r#"use shared::{Menu as Choice, resume};
            use shared as commands;
            fn slot(choice: Choice) -> int {
                match choice {
                    Choice.Load {slot} => slot,
                    Choice.Back => 0,
                }
            }
            fn main() { slot(resume()) + slot(commands.Menu.Load(slot: 2)) }"#,
        ),
    ]);
    let p = compilation.program.package();
    assert!(
        !p.modules
            .iter()
            .flat_map(|module| &module.globals)
            .any(|global| p.symbols[global.name.index()] == "Menu")
    );
    let main = bc::FunctionId(
        p.functions
            .iter()
            .position(|f| p.symbols[f.name.index()] == "main")
            .unwrap() as u32,
    );
    let encoded = bc::encode(p, bc::Limits::default()).unwrap();
    let program = bc::VerifiedProgram::decode(&encoded, bc::Limits::default()).unwrap();
    let mut vm = Vm::load(
        program,
        bc::RuntimeSupport::default(),
        VmLimits::default(),
        SessionEpoch(1),
    )
    .unwrap();
    value(&mut vm, compilation.initializer);
    assert_eq!(value(&mut vm, main).as_int(), Some(42));
}

#[test]
fn type_aliases_share_structural_contracts_through_reexports_and_bytecode() {
    let compilation = compile(&[
        (
            "types",
            r#"type Mode = "back" | "title";
            type Scene = {label: string, index: int};
            pub type Context = (Scene, int);
            pub type Callback = fn(Mode) -> int;
            pub fn score(input: Context, callback: Callback) -> int {
                let (scene, offset) = input;
                scene.index + offset + callback("back")
            }"#,
        ),
        (
            "api",
            "pub use types::{Context as Request, Callback, score};",
        ),
        (
            "main",
            r#"use api::{Callback as Handler, score};
            use api as types;
            type Request = Forward;
            type Forward = types::Request;
            fn dispatch(input: Request) -> int {
                let callback: Handler = |mode| if mode == "back" { 2 } else { 0 };
                score(input, callback)
            }
            fn main() {
                let type = ({label: "chapter", index: 37}, 3);
                if type is Request { dispatch(type) } else { 0 }
            }"#,
        ),
    ]);
    let package = compilation.program.package();
    for module in &package.modules {
        assert!(module.globals.iter().all(|global| !matches!(
            package.symbols[global.name.index()].as_str(),
            "Mode" | "Scene" | "Context" | "Callback" | "Request" | "Handler" | "Forward"
        )));
    }
    let main = bc::FunctionId(
        package
            .functions
            .iter()
            .position(|function| package.symbols[function.name.index()] == "main")
            .unwrap() as u32,
    );
    let encoded = bc::encode(package, bc::Limits::default()).unwrap();
    let program = bc::VerifiedProgram::decode(&encoded, bc::Limits::default()).unwrap();
    let mut vm = Vm::load(
        program,
        bc::RuntimeSupport::default(),
        VmLimits::default(),
        SessionEpoch(1),
    )
    .unwrap();
    value(&mut vm, compilation.initializer);
    assert_eq!(value(&mut vm, main).as_int(), Some(42));
}

#[test]
fn type_alias_cycles_report_the_reference_in_local_and_imported_sources() {
    let local = aside_compiler::analyze_module(
        "type A = {child: B}; type B = A;",
        &AnalysisOptions::default(),
        &mut NoModules,
    )
    .unwrap();
    let diagnostic = local
        .diagnostics
        .iter()
        .find(|d| d.message == "cyclic type alias")
        .unwrap();
    assert_eq!(diagnostic.range.len(), 1.into());
    let modules = [
        ("left", "use right::Right; pub type Left = (Right, int);"),
        ("right", "use left::Left; pub type Right = Left;"),
    ]
    .map(|(path, source)| SourceModule {
        canonical_path: path.into(),
        source_path: None,
        version: "1".into(),
        source: source.into(),
    });
    let project = analyze_project(&modules, &AnalysisOptions::default(), &mut NoModules).unwrap();
    assert!(!project.is_ok());
    assert!(
        project
            .diagnostics
            .iter()
            .any(|d| d.diagnostic.message == "cyclic type alias" && !d.diagnostic.range.is_empty()),
        "{:?}",
        project.diagnostics
    );
}

#[test]
fn completed_signatures_share_across_modules_without_merging_functions_or_defaults() {
    let compilation = compile(&[
        (
            "shared",
            "pub fn identity(value:int)->int{value} pub fn first(value:int=1)->int{value}",
        ),
        (
            "main",
            "use shared::{identity,first}; fn same(value:int)->int{value+1} fn renamed(other:int)->int{other} fn second(value:int=2)->int{value} fn rest(...values){values.len()} fn main(){identity(value:27)+same(value:0)+renamed(other:1)+first()*10+second()+rest(0)}",
        ),
    ]);
    let p = compilation.program.package();
    let function = |name: &str| {
        p.functions
            .iter()
            .enumerate()
            .find(|(_, f)| p.symbols[f.name.index()] == name)
            .unwrap()
    };
    let (identity, identity_fn) = function("identity");
    let (same, same_fn) = function("same");
    assert_ne!(identity, same);
    assert_eq!(identity_fn.signature, same_fn.signature);
    assert_ne!(identity_fn.signature, function("renamed").1.signature);
    assert_eq!(
        function("first").1.signature,
        function("second").1.signature
    );
    assert!(
        p.signatures
            .iter()
            .enumerate()
            .all(|(index, signature)| !p.signatures[..index].contains(signature))
    );
    let entry = bc::FunctionId(function("main").0 as u32);
    let encoded = bc::encode(p, bc::Limits::default()).unwrap();
    let program = bc::VerifiedProgram::decode(&encoded, bc::Limits::default()).unwrap();
    let mut vm = Vm::load(
        program,
        bc::RuntimeSupport::default(),
        VmLimits::default(),
        SessionEpoch(1),
    )
    .unwrap();
    value(&mut vm, compilation.initializer);
    assert_eq!(value(&mut vm, entry).as_int(), Some(42));
}

#[test]
fn repeated_text_is_shared_across_modules_and_defaults_after_roundtrip() {
    let compilation = compile(&[
        ("shared", r#"pub fn word(value = "共同文本") { value }"#),
        (
            "main",
            r#"use shared::word; fn main() { let tuple = ("共同文本", word()); if tuple[0] != tuple[1] { throw "relocation"; } match word() { "共同文本" => true, _ => false } }"#,
        ),
    ]);
    let p = compilation.program.package();
    assert_eq!(
        p.constants
            .iter()
            .filter(|c| matches!(c, bc::Const::Utf8(s) if s.as_ref() == "共同文本"))
            .count(),
        1
    );
    let entry = compilation
        .modules
        .iter()
        .find(|m| m.metadata.canonical_path == "main")
        .unwrap()
        .metadata
        .functions[0]
        .output;
    let encoded = bc::encode(p, bc::Limits::default()).unwrap();
    let program = bc::VerifiedProgram::decode(&encoded, bc::Limits::default()).unwrap();
    let mut vm = Vm::load(
        program,
        bc::RuntimeSupport::default(),
        VmLimits::default(),
        SessionEpoch(1),
    )
    .unwrap();
    value(&mut vm, compilation.initializer);
    assert_eq!(value(&mut vm, entry.unwrap()).as_bool(), Some(true));
}

#[test]
fn imported_classes_keep_nominal_identity_across_aliases_and_inheritance() {
    let compilation = compile(&[
        (
            "types",
            "pub class Word {let score:int;fn init(self,score){self.score=score;}fn value(self){self.score}}",
        ),
        ("other", "pub class Word {let score=0;}"),
        ("facade", "pub use types::{Word as Entry};"),
        (
            "main",
            "use facade::Entry;use other::{Word as Other};use types as t;class PoemWord:Entry{fn value(self){super.value()+2}}fn accepts(word:t::Word)->Entry{word}fn main(){let word:Entry=accepts(PoemWord(40));let mut caught=false;try{accepts(Other());}catch e{caught=true;}if caught{word.value()}else{0}}",
        ),
    ]);
    let p = compilation.program.package();
    let main = bc::FunctionId(
        p.functions
            .iter()
            .position(|f| p.symbols[f.name.index()] == "main")
            .unwrap() as u32,
    );
    let encoded = bc::encode(p, bc::Limits::default()).unwrap();
    let program = bc::VerifiedProgram::decode(&encoded, bc::Limits::default()).unwrap();
    let mut vm = Vm::load(
        program,
        bc::RuntimeSupport::default(),
        VmLimits::default(),
        SessionEpoch(1),
    )
    .unwrap();
    value(&mut vm, compilation.initializer);
    assert_eq!(value(&mut vm, main).as_int(), Some(42));
}

#[test]
fn imported_functions_reexports_and_objects_keep_one_identity_and_private_environment() {
    let compilation = compile(&[
        (
            "main",
            "use facade as api; use facade::{shared,make}; fn main(){ api.bump(); let f=make(4); api.bump(); if shared.n!=2 {throw \"sharing\";} if f()!=6 {throw \"closure\";} shared.n=7; if api.shared.n!=7 {throw \"alias\";} shared.n }",
        ),
        (
            "state",
            "pub let shared={n:0}; pub fn bump(){shared.n+=1;} pub fn make(x){ || {shared.n+=x; shared.n} }",
        ),
        ("facade", "pub use state::{shared,bump,make};"),
    ]);
    let entry = compilation
        .modules
        .iter()
        .find(|m| m.metadata.canonical_path == "main")
        .unwrap()
        .metadata
        .functions[0]
        .output;
    let state = compilation
        .modules
        .iter()
        .find(|module| module.metadata.canonical_path == "state")
        .unwrap();
    let package = compilation.program.package();
    assert_eq!(
        state
            .metadata
            .declarations
            .iter()
            .map(|declaration| package.symbols[declaration.name.index()].as_str())
            .collect::<Vec<_>>(),
        ["bump", "make"]
    );
    for declaration in &state.metadata.declarations {
        let name = &package.symbols[declaration.name.index()];
        assert_eq!(
            &package.sources[state.source.index()].text[declaration.span],
            name
        );
        assert_eq!(
            state.metadata.functions[declaration.source_function.0 as usize].output,
            Some(declaration.output)
        );
        assert_eq!(
            package.modules[state.module.index()].globals[declaration.global.index()].name,
            declaration.name
        );
    }
    assert!(
        compilation
            .modules
            .iter()
            .find(|module| module.metadata.canonical_path == "facade")
            .unwrap()
            .metadata
            .declarations
            .is_empty()
    );
    let encoded = bc::encode(compilation.program.package(), bc::Limits::default()).unwrap();
    for _ in 0..2 {
        let program = bc::VerifiedProgram::decode(&encoded, bc::Limits::default()).unwrap();
        let mut vm = Vm::load(
            program,
            bc::RuntimeSupport::default(),
            VmLimits::default(),
            SessionEpoch(1),
        )
        .unwrap();
        assert_eq!(
            value(&mut vm, compilation.initializer).tag(),
            ValueTag::Null
        );
        assert_eq!(value(&mut vm, entry.unwrap()).as_int(), Some(7));
    }
}

#[test]
fn legal_function_cycles_link_before_scc_initializers() {
    let compilation = compile(&[
        (
            "b",
            "use a as a; pub fn right(n){ if n==0 {20} else {a.left(n-1)} }",
        ),
        ("main", "use a as a; fn main(){a.seed+a.left(4)}"),
        (
            "a",
            "use b as b; pub fn left(n){if n==0 {10} else {b.right(n-1)}} pub let seed=b.right(2);",
        ),
    ]);
    let entry = compilation
        .modules
        .iter()
        .find(|m| m.metadata.canonical_path == "main")
        .unwrap()
        .metadata
        .functions[0]
        .output;
    let order = compilation
        .initialization_order
        .iter()
        .map(|id| {
            let package = compilation.program.package();
            package.symbols[package.modules[id.index()].path.index()].as_str()
        })
        .collect::<Vec<_>>();
    assert_eq!(order, ["a", "b", "main"]);
    let mut vm = Vm::load(
        compilation.program,
        bc::RuntimeSupport::default(),
        VmLimits::default(),
        SessionEpoch(2),
    )
    .unwrap();
    value(&mut vm, compilation.initializer);
    assert_eq!(value(&mut vm, entry.unwrap()).as_int(), Some(30));
}

#[test]
fn initialization_cycle_fault_points_to_the_imported_read_in_its_source_file() {
    let compilation = compile(&[
        ("b", "use a::{a}; pub let b=a;"),
        ("a", "use b::{b}; pub let a=b;"),
    ]);
    let mut vm = Vm::load(
        compilation.program,
        bc::RuntimeSupport::default(),
        VmLimits::default(),
        SessionEpoch(3),
    )
    .unwrap();
    let RunOutcome::Fault(delivery) = drive(&mut vm, compilation.initializer) else {
        panic!("cycle did not fail")
    };
    let fault = vm.delivery_fault(delivery).unwrap().unwrap();
    assert_eq!(fault.kind, FaultKind::ModuleInitializationCycle);
    let span = fault.location.source.unwrap();
    let package = vm.program().package();
    let source = &package.sources[span.file.index()];
    assert_eq!(package.symbols[source.path.index()], "a.aside");
    assert_eq!(&source.text[span.start as usize..span.end as usize], "b");
}

#[test]
fn type_only_import_cycles_allow_inheritance_independent_of_module_names() {
    for base in ["a", "z"] {
        for (import, annotation) in [
            ("use c::Scene;", "Scene"),
            ("use c::{Scene as Context};", "Context"),
            ("use c as types;", "types::Scene"),
        ] {
            let base_source = "use b::accept; pub class Picture {} pub fn check(){accept(null)}";
            let helper = format!("{import} pub fn accept(value:({annotation}|null)){{true}}");
            let scene = format!("use {base}::Picture; pub class Scene:Picture{{}}");
            let main = format!(
                "use {base}::check; use c::Scene; use b::accept; fn main(){{check() && accept(Scene())}}"
            );
            let compilation = compile(&[
                (base, base_source),
                ("b", &helper),
                ("c", &scene),
                ("main", &main),
            ]);
            let p = compilation.program.package();
            let entry = bc::FunctionId(
                p.functions
                    .iter()
                    .position(|f| p.symbols[f.name.index()] == "main")
                    .unwrap() as u32,
            );
            let encoded = bc::encode(p, bc::Limits::default()).unwrap();
            for program in [
                compilation.program,
                bc::VerifiedProgram::decode(&encoded, bc::Limits::default()).unwrap(),
            ] {
                let mut vm = Vm::load(
                    program,
                    bc::RuntimeSupport::default(),
                    VmLimits::default(),
                    SessionEpoch(4),
                )
                .unwrap();
                value(&mut vm, compilation.initializer);
                assert_eq!(value(&mut vm, entry).as_bool(), Some(true));
            }
        }
    }
}
