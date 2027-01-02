use super::assert_source_result;

#[test]
fn wide_integer_arithmetic_keeps_both_operands_and_reassignments() {
    assert_source_result(
        r#"fn compute(addend: int, factor: int, offset: int) {
            (addend + 1, factor * 256, 5 - offset)
        }
        fn main() {
            let expected = (0x8000_0000, 0x1_0000_0000, 0x8000_0005);
            let literals = (0x7fff_ffff + 1, 0x100_0000 * 256, 5 - -2147483648);
            if literals != expected || compute(0x7fff_ffff, 0x100_0000, -2147483648) != expected {
                throw "integer arithmetic narrowed a value to 32 bits";
            }
            let mut operand = 17;
            operand = -7;
            let positive = 0 < operand;
            if positive { throw "bad comparison"; }
            if positive != false { throw "comparison used after branch"; }
            let factor = 2;
            if operand + factor != -5 || factor != 2 { throw "local used after addition"; }
            let result = operand * operand + operand - -4;
            if operand != -7 || result != 46 || operand - operand != 0 {
                throw "reassignment was lost when computing a new value";
            }
            42
        }"#,
        42,
    );
}

#[test]
fn compound_array_assignment_checks_bounds_without_wrapping() {
    assert_source_result(
        r#"fn main() {
            let inventory = {counts: [17, 23]};
            let mut evaluated = 0;
            fn index(value) { evaluated += 1; value }
            inventory.counts[index(0)] += 2;
            let mut rejected = 0;
            try { inventory.counts[index(-1)] -= 5; } catch error { rejected += 1; }
            try { inventory.counts[index(0x1_0000_0000)] += 5; } catch error { rejected += 1; }
            if evaluated != 3 || rejected != 2 || inventory.counts.len() != 2
                || inventory.counts[0] != 19 || inventory.counts[1] != 23 {
                throw "compound indexed assignment reused an index or changed the array after a fault";
            }
            42
        }"#,
        42,
    );
}

#[test]
fn expression_branches_keep_their_exception_values_and_cleanup() {
    assert_source_result(
        r#"fn calculate(reject: bool) {
            let mut amount = 0;
            let mut finished = 0;
            try {
                amount = if reject { throw {code: 12}; } else {
                    let mut local = 0;
                    try { throw 9; } catch value { local = value; }
                    local
                };
                finished += 2;
            } catch problem {
                amount = problem.code;
            } finally {
                finished += 8;
            }
            amount + finished
        }
        fn main() {
            let mut caught_null = false;
            try { throw null; } catch problem { caught_null = problem == null; }
            if !caught_null || calculate(false) != 19 || calculate(true) != 20 {
                throw "expression value or exception payload was lost";
            }
            42
        }"#,
        42,
    );
}

#[test]
fn optional_calls_keep_grouped_and_indexed_callees() {
    assert_source_result(
        r#"fn main() {
            let mut calls = 0;
            fn index() { calls += 1; 0 }
            fn invoke(operations) { operations?.rows[index()][index()]?() }
            let operations = {rows: [[|| 42]]};
            if invoke(operations) != 42 || invoke(null) != null || calls != 2
                || (((operations.rows[0][0])))() != 42 {
                throw "computed call target or optional chain was evaluated incorrectly";
            }
            42
        }"#,
        42,
    );
}

#[test]
fn nested_loop_closures_keep_fresh_captures_and_shadowed_parameters() {
    assert_source_result(
        r#"fn main() {
            let read = [];
            let replace = [];
            for row in [2, 7] {
                for column in [3, 8] {
                    read.append(|| (row, column));
                    replace.append(|row| (row, column));
                }
            }
            if (read[0](), read[1](), read[2](), read[3]()) != ((2, 3), (2, 8), (7, 3), (7, 8))
                || replace[0](9) != (9, 3) || replace[3](9) != (9, 8) {
                throw "nested loop closures lost a capture or confused a shadowed parameter";
            }
            42
        }"#,
        42,
    );
}

#[test]
fn nested_block_returns_its_last_value_unless_terminated() {
    assert_source_result(
        r#"fn answer() -> int {
            { let n = 41; { let value = n + 1; value } }
        }
        fn discarded() {
            { let n = 7; n };
        }
        fn main() {
            if discarded() != null { throw "terminated block returned a value"; }
            answer()
        }"#,
        42,
    );
}

#[test]
fn while_let_matches_patterns_handles_control_flow_and_per_iteration_captures() {
    assert_source_result(
        r#"enum Step { Next(value: int), Stop }
        fn main() {
            let items = [Step.Next(10), Step.Next(5), Step.Next(20), Step.Next(7), Step.Stop];
            let mut cursor = 0;
            fn next_step() {
                let item = items[cursor];
                cursor += 1;
                item
            }
            let mut sum = 0;
            let readers = [];
            while let Step.Next { value } = next_step() {
                if value == 5 { continue; }
                readers.append(|| value);
                sum += value;
                if sum >= 30 { break; }
            }
            if sum != 30 || readers.len() != 2 || readers[0]() != 10 || readers[1]() != 20 {
                throw "while let enum loop or per-iteration capture failed";
            }

            let pairs = [(1, 2), (3, 4), null];
            let mut index = 0;
            let mut pair_sum = 0;
            while let (a, b) = pairs[index] {
                index += 1;
                pair_sum += a + b;
            }
            if pair_sum != 10 {
                throw "while let tuple loop failed";
            }

            let records = [{n: 2}, null];
            let mut r_index = 0;
            let mut record_sum = 0;
            while let {n} = records[r_index] {
                r_index += 1;
                record_sum += n;
            }
            sum + pair_sum + record_sum
        }"#,
        42,
    );
}
