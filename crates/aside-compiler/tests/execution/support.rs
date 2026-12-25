//! Run verified Aside programs with normal slices or a single instruction and GC step per slice.
use aside_compiler::{AnalysisOptions, analyze_module, lowering, semantic::NoModules};
use aside_vm::{
    GcBudget, GcPhase, RootOwner, SessionEpoch, Value, ValueTag, bytecode as bc, executor::*,
};

pub(super) fn compile_source(source: &str) -> lowering::Compilation {
    let analysis = analyze_module(source, &AnalysisOptions::default(), &mut NoModules).unwrap();
    assert!(analysis.is_ok(), "{source}\n{:?}", analysis.diagnostics);
    lowering::compile(
        analysis.module().unwrap(),
        &lowering::Linkage::default(),
        lowering::Options::default(),
    )
    .unwrap()
}

pub(super) fn function_id(package: &bc::RuntimePackage, name: &str) -> bc::FunctionId {
    let index = package
        .functions
        .iter()
        .position(|function| package.symbols[function.name.index()] == name)
        .unwrap_or_else(|| panic!("missing function {name}"));
    bc::FunctionId(index as u32)
}

pub(super) fn load_initialized(
    program: bc::VerifiedProgram,
    entry: bc::FunctionId,
    tiny: bool,
) -> Vm {
    let mut vm = Vm::load(
        program,
        bc::RuntimeSupport::default(),
        VmLimits::default(),
        SessionEpoch(1),
    )
    .unwrap();
    let init = vm
        .start(entry, &[], RootOwner(1), bc::Context::Init)
        .unwrap();
    assert!(finish(&mut vm, init, tiny).same_bits(Value::NULL));
    vm
}

pub(super) fn tiny_budget() -> SliceBudget {
    SliceBudget {
        instructions: 1,
        work: 1,
        allocation_bytes: 0,
        deadline_ns: None,
    }
}

pub(super) fn collect_step(vm: &mut Vm) {
    if vm.heap().phase() == GcPhase::Idle {
        vm.begin_collection().unwrap();
    }
    vm.gc_step(GcBudget {
        units: 1,
        ..vm.heap().gc_budget()
    })
    .unwrap();
}

pub(super) fn run_to_outcome(vm: &mut Vm, task: TaskId, tiny: bool) -> RunOutcome {
    let mut budget = if tiny {
        tiny_budget()
    } else {
        SliceBudget::default()
    };
    for _ in 0..1_000_000 {
        let result = vm.run_slice(task, budget, || 0).unwrap();
        if tiny {
            collect_step(vm);
        }
        match result {
            RunOutcome::BudgetYield(usage) => {
                if tiny {
                    budget.work = usage.required_work.max(1);
                    budget.allocation_bytes = usage.required_allocation;
                } else {
                    budget.work = budget.work.max(usage.required_work);
                    budget.allocation_bytes =
                        budget.allocation_bytes.max(usage.required_allocation);
                }
            }
            _ => return result,
        }
    }
    panic!("source task did not finish after a million slices");
}

pub(super) fn finish(vm: &mut Vm, task: TaskId, tiny: bool) -> Value {
    match run_to_outcome(vm, task, tiny) {
        RunOutcome::Returned(id) => {
            let value = vm.delivery_value(id).unwrap();
            // These acceptance cases return scalars; no unrooted object escapes.
            assert_ne!(value.tag(), ValueTag::Object);
            vm.discard_delivery(id).unwrap();
            value
        }
        RunOutcome::Fault(id) => panic!("unexpected source fault: {:?}", vm.delivery_fault(id)),
        other => panic!("unexpected source outcome: {other:?}"),
    }
}

pub(super) fn with_source_vm(source: &str, check: impl Fn(&mut Vm, bc::FunctionId, bool)) {
    let compiled = compile_source(source);
    let package = compiled.program.package();
    let entry = function_id(package, "main");
    let limits = bc::Limits::default();
    let encoded = compiled.program.encode(limits).unwrap();
    for tiny in [false, true] {
        let program = if tiny {
            let bytes = encoded.as_bytes().to_vec();
            bc::VerifiedProgram::decode_directory(
                encoded.directory(),
                bytes.len(),
                limits,
                move |at, n| Ok(bytes[at as usize..][..n].to_vec()),
            )
            .unwrap()
        } else {
            bc::VerifiedProgram::decode(encoded.as_bytes(), limits).unwrap()
        };
        let mut vm = load_initialized(program, compiled.entry, tiny);
        check(&mut vm, entry, tiny);
        assert!(vm.is_idle());
    }
}

pub(super) fn assert_source_result(source: &str, expected: i64) {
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
