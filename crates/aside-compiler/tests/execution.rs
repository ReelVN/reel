//! Source -> analysis -> B01 round trip -> real VM acceptance.
use aside_compiler::{AnalysisOptions, analyze_module, lowering, semantic::NoModules};
use aside_vm::{GcBudget, GcPhase, RootOwner, SessionEpoch, Value, bytecode as bc, executor::*};

#[path = "execution/binding_reads.rs"]
mod binding_reads;
#[path = "execution/control_regressions.rs"]
mod control_regressions;
#[path = "execution/discard.rs"]
mod discard;
#[path = "execution/generators.rs"]
mod generators;
#[path = "execution/numeric_match.rs"]
mod numeric_match;
#[path = "execution/text_match.rs"]
mod text_match;
#[path = "execution/type_regressions.rs"]
mod type_regressions;
#[path = "execution/typed_arrays.rs"]
mod typed_arrays;

#[path = "execution/optional_records.rs"]
mod optional_records;

fn run_to_outcome(vm: &mut Vm, task: TaskId, tiny: bool) -> RunOutcome {
    let mut budget = if tiny {
        SliceBudget {
            instructions: 1,
            work: 1,
            allocation_bytes: 0,
            deadline_ns: None,
        }
    } else {
        SliceBudget::default()
    };
    loop {
        let outcome = vm.run_slice(task, budget, || 0).unwrap();
        if tiny {
            if vm.heap().phase() == GcPhase::Idle {
                vm.begin_collection().unwrap();
            }
            vm.gc_step(GcBudget {
                units: 1,
                ..Default::default()
            })
            .unwrap();
        }
        match outcome {
            RunOutcome::BudgetYield(usage) => {
                budget.work = usage.required_work.max(1);
                budget.allocation_bytes = usage.required_allocation;
            }
            other => return other,
        }
    }
}

fn finish(vm: &mut Vm, task: TaskId, tiny: bool) -> Value {
    match run_to_outcome(vm, task, tiny) {
        RunOutcome::Returned(id) => {
            let value = vm.delivery_value(id).unwrap();
            // These acceptance cases return scalars; no unrooted object escapes.
            assert!(value.as_int().is_some() || value.same_bits(Value::NULL));
            vm.discard_delivery(id).unwrap();
            value
        }
        RunOutcome::Fault(id) => panic!("unexpected source fault: {:?}", vm.delivery_fault(id)),
        other => panic!("unexpected source outcome: {other:?}"),
    }
}

fn with_source_vm(source: &str, check: impl Fn(&mut Vm, bc::FunctionId, bool)) {
    let module = analyze_module(source, &AnalysisOptions::default(), &mut NoModules)
        .unwrap()
        .into_module()
        .unwrap();
    let compiled = lowering::compile(
        &module,
        &lowering::Linkage::default(),
        &[],
        lowering::Options::default(),
    )
    .unwrap();
    let package = compiled.program.package();
    let entry = bc::FunctionId(
        package
            .functions
            .iter()
            .position(|function| package.symbols[function.name.index()] == "main")
            .unwrap() as u32,
    );
    let bytes = bc::encode(package, bc::Limits::default()).unwrap();
    for tiny in [false, true] {
        let program = bc::VerifiedProgram::decode(&bytes, bc::Limits::default()).unwrap();
        let mut vm = Vm::load(
            program,
            bc::RuntimeSupport::default(),
            VmLimits::default(),
            SessionEpoch(1),
        )
        .unwrap();
        let init = vm
            .start(compiled.entry, &[], RootOwner(1), bc::Context::Init)
            .unwrap();
        assert!(finish(&mut vm, init, tiny).same_bits(Value::NULL));
        check(&mut vm, entry, tiny);
        assert!(vm.is_idle());
    }
}

fn assert_source_result(source: &str, expected: i64) {
    with_source_vm(source, |vm, entry, tiny| {
        let task = vm
            .start(entry, &[], RootOwner(1), bc::Context::Ordinary)
            .unwrap();
        assert_eq!(
            finish(vm, task, tiny).as_int(),
            Some(expected),
            "{source}, tiny={tiny}"
        );
    });
}

#[test]
fn value_contracts_run_through_bytecode_and_mutable_aliases() {
    let source = r#"
        fn dynamic(value: any) -> any { value }
        fn view(value: any) -> {node: int, caption: "back" | "title"} { value }
        fn menu(value: any) -> "back" | "title" { value }
        fn main() -> int {
            let raw = dynamic({caption: "back", node: 7});
            let result = view(raw);
            if !(result is {caption:"back", node:int}) || result.caption.byte_len() != 4 {
                throw "structural lookup";
            }
            let mut rejected = 0;
            try { let _ = view(dynamic({node: 7, caption:"bad"})); } catch e { rejected += 1; }
            try { let _ = view(dynamic({node: 7, caption:"back", extra:0})); } catch e { rejected += 1; }
            try { let _ = menu(dynamic("bad")); } catch e { rejected += 1; }
            try { result.node = dynamic("wrong"); } catch e { rejected += 1; }
            if result.node != 7 { throw "invalid field write published"; }
            raw.node = "wrong";
            try { let _ = result.node; } catch e { rejected += 1; }
            result.node = 37;
            let {node} = result;
            if !(("ti" + "tle") is "title") || !("" is "") || !("a\0" is "a\0") || (dynamic(7) is "7") {
                throw "string literal type";
            }
            node + rejected
        }
    "#;
    let module = analyze_module(source, &AnalysisOptions::default(), &mut NoModules)
        .unwrap()
        .into_module()
        .unwrap();
    let compiled = lowering::compile(
        &module,
        &lowering::Linkage::default(),
        &[],
        lowering::Options::default(),
    )
    .unwrap();
    let package = compiled.program.package();
    let entry = bc::FunctionId(
        package
            .functions
            .iter()
            .position(|f| package.symbols[f.name.index()] == "main")
            .unwrap() as u32,
    );
    let bytes = bc::encode(package, bc::Limits::default()).unwrap();
    let mut release = package.clone();
    let pool = bc::externalize_text(&mut release).unwrap();
    let release = bc::encode(&release, bc::Limits::default()).unwrap();
    for program in [
        compiled.program,
        bc::VerifiedProgram::decode(&bytes, bc::Limits::default()).unwrap(),
        bc::VerifiedProgram::decode_with_text_pool(&release, bc::Limits::default(), pool).unwrap(),
    ] {
        let mut vm = Vm::load(
            program,
            bc::RuntimeSupport::default(),
            VmLimits::default(),
            SessionEpoch(1),
        )
        .unwrap();
        let init = vm
            .start(compiled.entry, &[], RootOwner(1), bc::Context::Init)
            .unwrap();
        finish(&mut vm, init, false);
        let task = vm
            .start(entry, &[], RootOwner(1), bc::Context::Ordinary)
            .unwrap();
        assert_eq!(finish(&mut vm, task, true).as_int(), Some(42));
    }
}

#[test]
fn bytes_annotations_check_real_values_and_survive_bytecode() {
    let source = r#"
        fn keep(value: Bytes) -> Bytes { value }
        fn invalid(value: any) -> Bytes { value }
        fn main(value: Bytes) -> int {
            let retained: Bytes|null = keep(value);
            if !(retained is Bytes) || retained is string { throw "byte kind"; }
            let wrong: any = "bytes";
            let mut rejected = 0;
            try { keep(wrong); } catch error { rejected += 1; }
            try { invalid(wrong); } catch error { rejected += 1; }
            40 + rejected
        }
    "#;
    let module = analyze_module(source, &AnalysisOptions::default(), &mut NoModules)
        .unwrap()
        .into_module()
        .unwrap();
    let compiled = lowering::compile(
        &module,
        &lowering::Linkage::default(),
        &[],
        lowering::Options::default(),
    )
    .unwrap();
    let package = compiled.program.package();
    assert!(
        package
            .types
            .contains(&bc::TypeDef::Builtin(bc::BuiltinType::Bytes))
    );
    let entry = bc::FunctionId(
        package
            .functions
            .iter()
            .position(|function| package.symbols[function.name.index()] == "main")
            .unwrap() as u32,
    );
    let bytes = bc::encode(package, bc::Limits::default()).unwrap();
    for serialized in [false, true] {
        let program = if serialized {
            bc::VerifiedProgram::decode(&bytes, bc::Limits::default()).unwrap()
        } else {
            compiled.program.clone()
        };
        let mut vm = Vm::load(
            program,
            bc::RuntimeSupport {
                host_types: vec![],
                opcodes: vec![],
                natives: vec![],
                capabilities: vec![],
            },
            VmLimits::default(),
            SessionEpoch(1),
        )
        .unwrap();
        let task = vm
            .start(compiled.entry, &[], RootOwner(1), bc::Context::Init)
            .unwrap();
        finish(&mut vm, task, false);
        let value = vm.heap_mut().alloc_bytes(b"PNG").unwrap();
        let task = vm
            .start(entry, &[value], RootOwner(1), bc::Context::Ordinary)
            .unwrap();
        assert_eq!(
            finish(&mut vm, task, true).as_int(),
            Some(42),
            "serialized={serialized}"
        );
    }
}

#[test]
fn table_remove_preserves_order_results_and_key_contracts_with_gc() {
    let source = r#"fn main() {
        let item={n:42};
        let table={first:1, middle:item, last:null, [(2,"key")]:9};
        let alias=table;
        let remove=table.remove;
        if remove(key:"middle")!=item || alias.has_own("middle") {throw "returned identity";}
        let keys=table.keys(); let values=table.values(); let entries=table.entries();
        if keys.len()!=3 || keys[0]!="first" || keys[1]!="last" || keys[2]!=(2,"key")
            || values[1]!=null || entries[2]!=((2,"key"),9) {throw "retained insertion order";}
        if table.get("middle",default:8)!=8 || table.get("last",default:8)!=null {throw "lookup defaults";}
        if table.remove((2.0,"key"))!=9 {throw "structural key equality";}
        let mut missing=false;
        try {table.remove("absent");} catch error {missing=true;}
        if !missing || table.len()!=2 {throw "missing key";}
        let mut invalid=false;
        try {table.remove([]);} catch error {invalid=true;}
        if !invalid || table.len()!=2 {throw "invalid key";}
        table.middle=item;
        if table.keys()[2]!="middle" {throw "reinsertion order";}
        if table.remove("first")!=1 {throw "first removal";}
        if table.remove("last")!=null || table.remove("middle").n!=42 || table.len()!=0 {throw "last removal";}
        42
    }"#;
    let module = analyze_module(source, &AnalysisOptions::default(), &mut NoModules)
        .unwrap()
        .into_module()
        .unwrap();
    let compiled = lowering::compile(
        &module,
        &lowering::Linkage::default(),
        &[],
        lowering::Options::default(),
    )
    .unwrap();
    let package = compiled.program.package();
    let entry = bc::FunctionId(
        package
            .functions
            .iter()
            .position(|f| package.symbols[f.name.index()] == "main")
            .unwrap() as u32,
    );
    let bytes = bc::encode(package, bc::Limits::default()).unwrap();
    for tiny in [false, true] {
        let program = bc::VerifiedProgram::decode(&bytes, bc::Limits::default()).unwrap();
        let mut vm = Vm::load(
            program,
            bc::RuntimeSupport {
                host_types: Vec::new(),
                opcodes: vec![],
                natives: vec![],
                capabilities: vec![],
            },
            VmLimits::default(),
            SessionEpoch(1),
        )
        .unwrap();
        let init = vm
            .start(compiled.entry, &[], RootOwner(1), bc::Context::Init)
            .unwrap();
        finish(&mut vm, init, tiny);
        let task = vm
            .start(entry, &[], RootOwner(1), bc::Context::Ordinary)
            .unwrap();
        assert_eq!(
            finish(&mut vm, task, tiny).as_int(),
            Some(42),
            "tiny={tiny}"
        );
    }
}

#[path = "execution/sorting.rs"]
mod sorting;
#[path = "execution/source_contracts.rs"]
mod source_contracts;
