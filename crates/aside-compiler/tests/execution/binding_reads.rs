//! Borrowed lexical roots survive budget yields and GC.
use super::*;

#[test]
fn frame_local_reads_survive_calls_and_later_writes() {
    assert_source_result(
        r#"
        fn touch(log) { log.append(7); 3 }
        fn check(flag) {
            let log = [];
            let mut value = 2;
            if flag { value = 4; }
            let sum = value + touch(log);
            let first = if flag { 7 } else { 5 };
            if sum != first || log.len() != 1 || log[0] != 7 { throw "read across call"; }
            let saved = value + (if true { value = 9; 1 } else { 0 });
            let second = if flag { 5 } else { 3 };
            if saved != second || value != 9 { throw "read before write"; }
            value += (if flag { value = 15; 2 } else { 2 });
            if value != 11 { throw "compound read before write"; }
            let mut left = 0;
            let mut right = 5;
            while right - left > 1 {
                let middle = (left + right) >> 1;
                if middle < 3 { left = middle; } else { right = middle; }
            }
            if left != 2 || right != 3 { throw "loop reads"; }
        }
        fn main() { check(false); check(true); 42 }
        "#,
        42,
    );
}

#[test]
fn shared_cell_read_survives_a_callback_write() {
    assert_source_result(
        r#"
        fn main() {
            let mut value = 2;
            fn update() { value = 9; 3 }
            let saved = value + update();
            if saved != 5 || value != 9 { throw "captured value changed"; }
            42
        }
        "#,
        42,
    );
}

#[test]
fn borrowed_values_keep_exception_and_finally_order() {
    assert_source_result(
        r#"
        fn check(flag) {
            let mut value = 1;
            try {
                value = 2;
                if flag { throw 3; }
                if value != 2 { throw "read before cleanup"; }
            } catch caught {
                if caught != 3 || value != 2 { throw "caught value"; }
            } finally { value += 4; }
            if value != 6 { throw "read after cleanup"; }
        }
        fn main() {
            check(false);
            check(true);
            let mut index = 0;
            let mut total = 0;
            while index < 4 {
                try {
                    index += 1;
                    if index == 2 { continue; }
                    total += index;
                } finally { total += 10; }
            }
            total
        }
        "#,
        48,
    );
}

#[test]
fn argument_order_and_prepared_locations_have_observable_effects() {
    assert_source_result(
        r#"
        let mut log = 0;
        fn mark(n, v) { log = log * 10 + n; v }
        fn sum(a, b, c) { a + b + c }
        fn fail(...values) { throw "unreachable"; }
        fn stop() {
            try { fail(1, ...(if true {return 1;} else {return 2;}), mark(9, 0)); }
            finally { mark(7, 0); }
        }
        fn main() {
            let items = [{x: 8}];
            mark(1, items)[mark(2, 0)].x += mark(3, 4);
            let values = [10];
            let n = sum(mark(4, 4), ...mark(5, values), c: mark(6, 15));
            let done = stop();
            if log != 1234567 { throw log; }
            items[0].x + n + done
        }
        "#,
        42,
    );
}

#[test]
fn leaf_calls_keep_dynamic_receivers_and_return_contracts() {
    assert_source_result(
        r#"
        class Base { let x: int = 2; fn amount(self) -> int { self.x + 1 } }
        class Derived: Base { fn amount(self) -> int { self.x * 10 } }
        class Counter { let mut x: int = 1; fn amount(self) -> int { self.x + 2 } }
        fn dispatch(v: Base) -> int { v.amount() }
        fn promised(n: any) -> int { n }
        fn main() {
            let base = Base();
            let c = Counter();
            let mut result = base.amount() + dispatch(Derived()) + c.amount();
            c.x = 12;
            result += c.amount();
            let wrong: any = "bad";
            try { promised(wrong); } catch err { result += 2; }
            result
        }
        "#,
        42,
    );
}

#[test]
fn immutable_member_receivers_survive_gc_at_every_small_slice() {
    let source = r#"
        class Reading {
            let value: int = 40;
            fn sample(self) { self.value + 2 }
        }
        fn fetch(receiver) { receiver.sample() }
        fn main() { fetch(Reading()) }
    "#;
    let compiled = compile_source(source);
    let bytes = bc::encode(compiled.program.package(), bc::Limits::default()).unwrap();
    let main = function_id(compiled.program.package(), "main");
    let program = bc::VerifiedProgram::decode(&bytes, bc::Limits::default()).unwrap();
    let mut vm = load_initialized(program, compiled.entry, false);
    let task = vm
        .start(main, &[], RootOwner(1), bc::Context::Ordinary)
        .unwrap();
    let mut budget = tiny_budget();
    let mut member_yields = 0;
    for _ in 0..2000 {
        let outcome = vm.run_slice(task, budget, || 0).unwrap();
        collect_step(&mut vm);
        if let RunOutcome::BudgetYield(usage) = outcome {
            budget.work = usage.required_work.max(1);
            budget.allocation_bytes = usage.required_allocation;
            if vm.task_location(task).unwrap().is_some_and(|location| {
                vm.program().package().functions[location.code.function.index()]
                    .code
                    .instruction(location.pc.index())
                    .is_some_and(|instruction| instruction.opcode == bc::Opcode::GetFieldIC as u16)
            }) {
                member_yields += 1;
            }
        }
        match outcome {
            RunOutcome::BudgetYield(_) => {}
            RunOutcome::Returned(delivery) => {
                assert_eq!(vm.delivery_value(delivery).unwrap().as_int(), Some(42));
                assert!(
                    member_yields > 0,
                    "exercise the rewritten receiver across suspension"
                );
                return;
            }
            other => panic!("unexpected outcome: {other:?}"),
        }
    }
    panic!("immutable member reads did not finish");
}
