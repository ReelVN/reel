use super::*;

fn assert_source_fault(source: &str, expected: FaultKind) {
    with_source_vm(source, |vm, entry, tiny| {
        let task = vm
            .start(entry, &[], RootOwner(1), bc::Context::Ordinary)
            .unwrap();
        let outcome = run_to_outcome(vm, task, tiny);
        let RunOutcome::Fault(delivery) = outcome else {
            panic!("expected {expected:?}, got {outcome:?}: {source}");
        };
        assert_eq!(
            vm.delivery_fault(delivery).unwrap().unwrap().kind,
            expected,
            "{source}, tiny={tiny}"
        );
        vm.discard_delivery(delivery).unwrap();
    });
}

#[test]
fn discarded_results_keep_short_circuit_order() {
    assert_source_result(
        r#"
        fn mark(log, value) { log.append(value); value }
        fn main() {
            let log = [];
            mark(log, 1) == 0 && mark(log, 99) == 0;
            mark(log, 2) == 2 || mark(log, 99) == 0;
            mark(log, 3) ?? mark(log, 99);
            null ?? mark(log, 4);
            if mark(log, 5) == 5 && mark(log, 6) == 6 { mark(log, 7); } else { mark(log, 99); }
            let chosen = if (mark(log, 8) == 8 || mark(log, 99) == 0) && mark(log, 9) == 9 {
                mark(log, 10)
            } else { 99 };
            while mark(log, 12) == 12 && false { mark(log, 99); }
            if chosen != 10 || log.len() != 11 || log[10] != 12 { throw "branch result"; }
            for index in 0..10 {
                if log[index] != index + 1 { throw "evaluation order"; }
            }
            42
        }
        "#,
        42,
    );
}

#[test]
fn discarded_evaluated_operands_still_report_faults() {
    for (expression, argument, fault) in [
        ("value && true", "1", FaultKind::Type),
        ("true && value", "1", FaultKind::Type),
        ("value || false", "1", FaultKind::Type),
        ("false || value", "1", FaultKind::Type),
        ("1 / value", "0", FaultKind::DivisionByZero),
        ("value.absent", "({})", FaultKind::MissingKey),
    ] {
        let source =
            format!("fn probe(value) {{ {expression}; }} fn main() {{ probe({argument}); }}");
        assert_source_fault(&source, fault);
    }
    assert_source_result(
        "fn skip(value) { false && value; true || value; } fn main() { skip(1); 42 }",
        42,
    );
}

#[test]
fn discarded_blocks_keep_children_and_cleanup() {
    assert_source_result(
        r#"
        fn gather(children = []) { children }
        fn mark(log, value) { log.append(value); }
        fn done(log) { try { if true { return 3; } } finally { mark(log, 7); } }
        fn main() {
            let log = [];
            let children = gather() {
                mark(log, 1);
                if true { mark(log, 2); } else { mark(log, 99); }
                for value in 3..5 { mark(log, value); }
                try { mark(log, 5); } finally { mark(log, 6); }
            };
            if children.len() != 0 || done(log) != 3 || log.len() != 7 { throw "block result"; }
            for index in 0..7 {
                if log[index] != index + 1 { throw "cleanup order"; }
            }
            42
        }
        "#,
        42,
    );
    assert_source_fault(
        r#"
        fn gather(children = []) { children }
        fn value() { 1 }
        fn main() { gather() { if true { value(); } }; }
        "#,
        FaultKind::Type,
    );
}

#[test]
fn terminal_operands_keep_their_own_exit_and_lazy_edges() {
    assert_source_result(
        r#"
        fn and_or(a, b) {
            if (a && ((if b { return 1; } else { throw 2; }) == null))
                || ((if b { return 3; } else { throw 4; }) == null) { return 5; }
            6
        }
        fn or_and(a, b) {
            if (a || ((if b { return 1; } else { throw 2; }) == null))
                && ((if b { return 3; } else { throw 4; }) == null) { return 5; }
            6
        }
        fn only_no(flag) {
            if flag && ((if flag { return 9; } else { throw 8; }) == null) { return 3; }
            7
        }
        fn only_yes(flag) {
            if flag || ((if flag { return 9; } else { throw 8; }) == null) { return 3; }
            7
        }
        fn loop_no(flag) {
            while flag && ((if flag { return 9; } else { throw 8; }) == null) { let value = 4; }
            7
        }
        fn main() {
            if and_or(true, true) != 1 || and_or(false, true) != 3
                || or_and(false, true) != 1 || or_and(true, true) != 3 {
                throw "wrong return arm";
            }
            if only_no(false) != 7 || only_no(true) != 9 || only_yes(true) != 3
                || loop_no(false) != 7 || loop_no(true) != 9 {
                throw "wrong remaining edge";
            }
            let faults = [];
            try { and_or(true, false); } catch caught { faults.append(caught); }
            try { and_or(false, false); } catch caught { faults.append(caught); }
            try { or_and(false, false); } catch caught { faults.append(caught); }
            try { or_and(true, false); } catch caught { faults.append(caught); }
            try { only_yes(false); } catch caught { faults.append(caught); }
            let expected = [2, 4, 2, 4, 8];
            if faults.len() != expected.len() { throw "fault lost"; }
            for index in 0..expected.len() {
                if faults[index] != expected[index] { throw "wrong throw arm"; }
            }
            42
        }
        "#,
        42,
    );
}
