//! Focused unit tests for Phase 2A lowering optimizations:
//! lexical register reuse, type-informed lowering, constant folding, and IR peepholes.
use super::*;
use crate::semantic::{AnalysisOptions, NoModules, analyze_module};
use aside_vm::{RootOwner, SessionEpoch, bytecode as bc, executor::*};

fn compile_source(source: &str) -> Compilation {
    let analysis = analyze_module(source, &AnalysisOptions::default(), &mut NoModules)
        .expect("parse/analysis succeeds");
    assert!(
        analysis.is_ok(),
        "semantic errors: {:?}",
        analysis.diagnostics
    );
    compile(
        analysis.module().expect("analyzed module"),
        &Linkage::default(),
        Options::default(),
    )
    .expect("lowering succeeds")
}

fn find_fn<'a>(package: &'a bc::RuntimePackage, name: &str) -> &'a bc::RuntimeFunction {
    package
        .functions
        .iter()
        .find(|f| package.symbols[f.name.index()] == name)
        .unwrap_or_else(|| panic!("function `{name}` not found"))
}

fn find_fn_id(package: &bc::RuntimePackage, name: &str) -> bc::FunctionId {
    let index = package
        .functions
        .iter()
        .position(|f| package.symbols[f.name.index()] == name)
        .unwrap_or_else(|| panic!("function `{name}` not found"));
    bc::FunctionId(index as u32)
}

fn count_op(f: &bc::RuntimeFunction, op: bc::Opcode) -> usize {
    f.code
        .indexed_iter()
        .filter(|(_, instr)| instr.opcode == op as u16)
        .count()
}

fn run_fn_outcome(compiled: Compilation, fn_name: &str) -> (Vm, RunOutcome) {
    let fn_id = find_fn_id(compiled.program.package(), fn_name);
    let entry = compiled.entry;
    let mut vm = Vm::load(
        compiled.program,
        bc::RuntimeSupport::default(),
        VmLimits::default(),
        SessionEpoch(1),
    )
    .expect("vm load");
    let init = vm
        .start(entry, &[], RootOwner(1), bc::Context::Init)
        .expect("start init");
    let init_outcome = vm
        .run_slice(init, SliceBudget::default(), || 0)
        .expect("run init");
    assert!(
        matches!(init_outcome, RunOutcome::Returned(_)),
        "init did not return cleanly: {init_outcome:?}"
    );
    let task = vm
        .start(fn_id, &[], RootOwner(1), bc::Context::Ordinary)
        .expect("start fn");
    let mut outcome = RunOutcome::BudgetYield(SliceUsage {
        instructions: 0,
        work: 0,
        allocation_bytes: 0,
        required_work: 0,
        required_allocation: 0,
    });
    for _ in 0..10_000 {
        outcome = vm
            .run_slice(task, SliceBudget::default(), || 0)
            .expect("run fn");
        if !matches!(outcome, RunOutcome::BudgetYield(_)) {
            break;
        }
    }
    (vm, outcome)
}

fn run_fn_int(source: &str, fn_name: &str) -> i64 {
    let (vm, outcome) = run_fn_outcome(compile_source(source), fn_name);
    match outcome {
        RunOutcome::Returned(id) => {
            let val = vm.delivery_value(id).expect("delivery value");
            vm.heap()
                .as_int(val)
                .unwrap_or_else(|| panic!("expected int, got {val:?}"))
        }
        other => panic!("expected Returned(int), got {other:?}"),
    }
}

fn run_fn_bool(source: &str, fn_name: &str) -> bool {
    let (vm, outcome) = run_fn_outcome(compile_source(source), fn_name);
    match outcome {
        RunOutcome::Returned(id) => {
            let val = vm.delivery_value(id).expect("delivery value");
            val.as_bool()
                .unwrap_or_else(|| panic!("expected bool, got {val:?}"))
        }
        other => panic!("expected Returned(bool), got {other:?}"),
    }
}

fn run_fn_fault(source: &str, fn_name: &str) -> FaultKind {
    let (vm, outcome) = run_fn_outcome(compile_source(source), fn_name);
    match outcome {
        RunOutcome::Fault(id) => {
            vm.delivery_fault(id)
                .expect("delivery fault")
                .expect("fault info")
                .kind
        }
        other => panic!("expected Fault, got {other:?}"),
    }
}

#[test]
fn sibling_blocks_exceeding_255_locals_compile_and_execute() {
    let mut source = String::from("fn run() -> int { let mut sum: int = 0;\n");
    for i in 0..300 {
        source.push_str(&format!("{{ let x: int = {i}; sum += x; }}\n"));
    }
    source.push_str("sum }\n");
    let compiled = compile_source(&source);
    let f = find_fn(compiled.program.package(), "run");
    assert!(
        f.register_count <= 8,
        "expected sibling scopes to reuse registers, got {}",
        f.register_count
    );
    // Debug local metadata stays complete even when slots are shared.
    assert!(f.bindings.len() >= 301);
    let (vm, outcome) = run_fn_outcome(compiled, "run");
    match outcome {
        RunOutcome::Returned(id) => {
            let val = vm.delivery_value(id).expect("delivery value");
            assert_eq!(vm.heap().as_int(val), Some(44850));
        }
        other => panic!("expected Returned(44850), got {other:?}"),
    }
}

#[test]
fn disjoint_control_flow_scopes_reuse_registers() {
    let source = r#"
fn compute(k: int) -> int {
    let mut acc: int = 0;
    if k > 0 {
        let a = k + 1;
        let b = a + 2;
        let c = b + 3;
        acc += c;
    } else {
        let d = k - 1;
        let e = d - 2;
        let f = e - 3;
        acc += f;
    }
    for i in 0..5 {
        let t = i * 2;
        acc += t;
    }
    acc += match k {
        1 => { let m1 = 10; let m2 = 20; m1 + m2 },
        2 => { let m3 = 30; let m4 = 40; m3 + m4 },
        _ => { let m5 = 50; let m6 = 60; m5 + m6 },
    };
    try {
        let x = 7;
        if k == 2 { throw x; }
    } catch err {
        let y = 3;
        acc += y;
    } finally {
        let z = 1;
        acc += z;
    }
    acc
}
fn main_test() -> int { compute(2) }
"#;
    let compiled = compile_source(source);
    let f = find_fn(compiled.program.package(), "compute");
    // Without lexical reuse, 15+ locals + params + temps would exceed 20 registers.
    assert!(
        f.register_count <= 14,
        "expected compact frame with register reuse, got {}",
        f.register_count
    );
    // if: (2+1+2+3)=8; for: 0+2+4+6+8=20; match(2): 70; catch: +3; finally: +1 => 102
    assert_eq!(run_fn_int(source, "main_test"), 102);
}

#[test]
fn sibling_closures_capturing_mutable_cells_stay_independent() {
    let mut source = String::from("fn test() -> int { let mut chain = || 0;\n");
    for i in 0..20 {
        source.push_str(&format!(
            "{{ let mut x: int = {i}; let prev = chain; chain = || {{ x += 1; prev() + x }}; }}\n"
        ));
    }
    source.push_str("chain() }\n");
    let compiled = compile_source(&source);
    let f = find_fn(compiled.program.package(), "test");
    assert!(
        f.register_count <= 12,
        "expected captured sibling cells to reuse registers, got {}",
        f.register_count
    );
    // Sum of (i + 1) for i in 0..20 = 210
    assert_eq!(run_fn_int(&source, "test"), 210);
}

#[test]
fn reused_catch_and_loop_bindings_reinitialize_cleanly() {
    let source = r#"
fn test() -> int {
    let mut sum: int = 0;
    for i in 0..10 {
        try {
            let v: int = i + 1;
            throw v;
        } catch e {
            let bonus: int = 2;
            sum += bonus;
        }
        {
            let after: int = i;
            sum += after;
        }
    }
    sum
}
"#;
    // 10 * 2 + (0..10 sum = 45) = 65
    assert_eq!(run_fn_int(source, "test"), 65);
}

#[test]
fn await_liveness_keeps_live_local_sharing_register_with_dead_sibling() {
    let source = r#"
fn test(fut) -> int {
    {
        let dead: int = 99;
        dead;
    }
    let live: int = 42;
    await fut;
    live
}
"#;
    let compiled = compile_source(source);
    let f = find_fn(compiled.program.package(), "test");
    let live_reg = f
        .bindings
        .iter()
        .find(|b| compiled.program.package().symbols[b.name.index()] == "live")
        .expect("live binding")
        .storage
        .reg()
        .operand();
    let await_idx = f
        .code
        .indexed_iter()
        .find(|(_, i)| i.opcode == bc::Opcode::Await as u16)
        .map(|(pc, _)| pc)
        .expect("Await opcode");
    let null_id = compiled
        .program
        .package()
        .constants
        .iter()
        .position(|c| matches!(c, bc::Const::Null));
    if let Some(null_id) = null_id {
        for (pc, instr) in f.code.indexed_iter() {
            if pc >= await_idx {
                break;
            }
            if instr.opcode == bc::Opcode::LoadConst as u16
                && instr.operands[0] == live_reg
                && instr.operands[1] == null_id as u32
            {
                panic!("prepare_await clobbered live register {live_reg} with null at pc {pc}");
            }
        }
    }
}

#[test]
fn numeric_equality_and_symmetric_int_immediates() {
    let source = r#"
fn check(x: int) -> bool {
    let a = x == 42;
    let b = 42 == x;
    let c = x == 42.0;
    let d = (1 + x) + (x + 2) + (2 * x) + (x * 3) + (x - 1) + (x % 5);
    a && b && c && (d < 1000)
}
fn main_test() -> bool { check(42) }
"#;
    let compiled = compile_source(source);
    let f = find_fn(compiled.program.package(), "check");
    assert_eq!(
        count_op(f, bc::Opcode::Eq),
        0,
        "expected EqNumber instead of Eq"
    );
    assert!(count_op(f, bc::Opcode::EqNumber) >= 3);
    assert!(count_op(f, bc::Opcode::AddIntImm) >= 2);
    assert!(count_op(f, bc::Opcode::MulIntImm) >= 2);
    assert!(count_op(f, bc::Opcode::SubIntImm) >= 1);
    assert!(count_op(f, bc::Opcode::RemIntImm) >= 1);
    assert!(run_fn_bool(source, "main_test"));
}

#[test]
fn proven_types_skip_redundant_check_type_and_preserve_dynamic_faults() {
    let typed_source = r#"
enum Msg {
    Pair(a: int, b: string)
}
fn make_typed(n: int, s: string) -> Msg {
    Msg.Pair(n, s)
}
fn write_typed(r: { x: int }, v: int) -> int {
    r.x = v;
    r.x
}
fn main_test() -> int { write_typed({ x: 1 }, 7) }
"#;
    let compiled = compile_source(typed_source);
    let make_typed = find_fn(compiled.program.package(), "make_typed");
    assert_eq!(
        count_op(make_typed, bc::Opcode::CheckType),
        0,
        "proven enum payload arguments should skip CheckType"
    );
    let write_typed = find_fn(compiled.program.package(), "write_typed");
    // Only the read `r.x` checks (record field read); the write `r.x = v` skips CheckType.
    assert!(count_op(write_typed, bc::Opcode::CheckType) <= 1);
    assert_eq!(run_fn_int(typed_source, "main_test"), 7);

    // Dynamic `any` must still emit CheckType and fault on mismatched runtime values.
    let dynamic_enum_fault = r#"
enum Msg {
    Pair(a: int, b: string)
}
fn make_dyn(n, s: string) -> Msg {
    Msg.Pair(n, s)
}
fn main_test() { make_dyn("wrong", "ok"); }
"#;
    assert_eq!(
        run_fn_fault(dynamic_enum_fault, "main_test"),
        FaultKind::Type
    );

    let dynamic_record_fault = r#"
fn write_dyn(r: { x: int }, v) {
    r.x = v;
}
fn main_test() { write_dyn({ x: 1 }, "wrong"); }
"#;
    assert_eq!(
        run_fn_fault(dynamic_record_fault, "main_test"),
        FaultKind::Type
    );
}

#[test]
fn short_circuit_skips_trailing_branch_bool_only_when_rhs_is_proven_bool() {
    let proven_source = r#"
fn both(a: int, b: int) -> bool {
    a > 0 && b > 0
}
fn main_test() -> bool { both(1, 2) }
"#;
    let compiled = compile_source(proven_source);
    let f = find_fn(compiled.program.package(), "both");
    let bool_branches = count_op(f, bc::Opcode::BranchBool) + count_op(f, bc::Opcode::BranchTrue);
    assert_eq!(
        bool_branches, 1,
        "proven bool RHS should skip trailing BranchBool"
    );
    assert!(run_fn_bool(proven_source, "main_test"));

    // Dynamic RHS must still fault when non-bool.
    let dynamic_rhs = r#"
fn check(a: bool, b) -> bool {
    a && b
}
fn main_test() -> bool { check(true, 123) }
"#;
    assert_eq!(run_fn_fault(dynamic_rhs, "main_test"), FaultKind::Type);
}

#[test]
fn constant_folding_scalar_expressions_and_comparisons() {
    let source = r#"
fn folded() -> int {
    let a = 1 + 2 * 3 - 4 / 2 + (10 % 3);
    let b = (255 & 15) | (1 << 4) ^ 3;
    let c = ~0 + 1;
    let ok = (1 == 1.0) && (1 < 1.5) && !(true && false) && (2.5 + 1.5 == 4.0);
    if ok { a + b + c } else { -1 }
}
"#;
    let compiled = compile_source(source);
    let f = find_fn(compiled.program.package(), "folded");
    assert_eq!(count_op(f, bc::Opcode::Mul), 0);
    assert_eq!(count_op(f, bc::Opcode::Div), 0);
    assert_eq!(count_op(f, bc::Opcode::Rem), 0);
    assert_eq!(count_op(f, bc::Opcode::BitAnd), 0);
    assert_eq!(count_op(f, bc::Opcode::BitOr), 0);
    assert_eq!(count_op(f, bc::Opcode::BitXor), 0);
    assert_eq!(count_op(f, bc::Opcode::Shl), 0);
    assert_eq!(count_op(f, bc::Opcode::BitNot), 0);
    // a = 1 + 6 - 2 + 1 = 6; b = 15 | (16 ^ 3 = 19) = 31; c = -1 + 1 = 0 => 37
    assert_eq!(run_fn_int(source, "folded"), 37);
}

#[test]
fn constant_folding_preserves_faults_and_negative_zero() {
    assert_eq!(
        run_fn_fault("fn main_test() { 1 / 0 }", "main_test"),
        FaultKind::DivisionByZero
    );
    assert_eq!(
        run_fn_fault("fn main_test() { 1 % 0 }", "main_test"),
        FaultKind::DivisionByZero
    );
    assert_eq!(
        run_fn_fault("fn main_test() { 1.0 / 0.0 }", "main_test"),
        FaultKind::DivisionByZero
    );
    assert_eq!(
        run_fn_fault("fn main_test() { 9223372036854775807 + 1 }", "main_test"),
        FaultKind::Overflow
    );
    assert_eq!(
        run_fn_fault("fn main_test() { 1 << 64 }", "main_test"),
        FaultKind::Type
    );

    // -0.0 must preserve its sign bit.
    let compiled = compile_source("fn main_test() -> float { -(0.0) }");
    let (vm, outcome) = run_fn_outcome(compiled, "main_test");
    match outcome {
        RunOutcome::Returned(id) => {
            let val = vm.delivery_value(id).expect("delivery value");
            assert_eq!(val.as_float().map(f64::to_bits), Some((-0.0_f64).to_bits()));
        }
        other => panic!("expected Returned(-0.0), got {other:?}"),
    }
}

#[test]
fn jump_threading_preserves_protected_entry_before_a_loop() {
    let source = r#"
fn test() -> int {
    let mut result = 0;
    try {
        loop { throw 1; }
    } catch error {
        result = 7;
    }
    result
}
"#;
    assert_eq!(run_fn_int(source, "test"), 7);
}

#[test]
fn constant_loops_and_peepholes_clean_up_bytecode() {
    let source = r#"
fn clean(y: int) -> int {
    while false {
        throw "dead";
    }
    while 1 + 1 == 3 {
        throw "dead2";
    }
    let x = y;
    return x;
}
fn main_test() -> int { clean(77) }
"#;
    let compiled = compile_source(source);
    let f = find_fn(compiled.program.package(), "clean");
    assert_eq!(count_op(f, bc::Opcode::Throw), 0);
    assert_eq!(count_op(f, bc::Opcode::Move), 0);
    assert_eq!(run_fn_int(source, "main_test"), 77);
}

#[test]
fn representative_scripts_compact_metrics() {
    // 1. Sequential lexical scopes (300 sibling blocks)
    let mut seq = String::from("fn run() -> int { let mut sum: int = 0;\n");
    for i in 0..300 {
        seq.push_str(&format!("{{ let x: int = {i}; sum += x; }}\n"));
    }
    seq.push_str("sum }\n");
    let c_seq = compile_source(&seq);
    let f_seq = find_fn(c_seq.program.package(), "run");

    // 2. Typed control-flow + enum + record + numeric predicates + constant folding
    let typed = r#"
enum Event {
    Tick(step: int, label: string)
}
fn step_all(k: int, rec: { total: int }) -> int {
    let scale = (1 + 2 * 3) * (10 - 6);
    if k == 0 || 100 == k {
        return scale;
    }
    let mut acc: int = 0;
    if k > 0 && k < 100 {
        let a = 1 + k;
        let b = 2 * a;
        acc += b;
    } else {
        let c = k - 1;
        let d = c * 3;
        acc += d;
    }
    let ev = Event.Tick(acc, "ok");
    ev;
    rec.total = acc;
    while false {
        throw "dead";
    }
    let out = acc;
    return out;
}
"#;
    let c_typed = compile_source(typed);
    let f_typed = find_fn(c_typed.program.package(), "step_all");

    assert_eq!(f_seq.register_count, 3);
    assert!(f_typed.register_count <= 14);
    assert_eq!(count_op(f_typed, bc::Opcode::CheckType), 0);
    assert_eq!(count_op(f_typed, bc::Opcode::EqNumber), 2);
}
