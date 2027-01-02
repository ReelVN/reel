use super::*;

#[test]
fn typed_arrays_construct_in_context_and_enforce_alias_writes() {
    let source = r#"
        fn checked(xs: array<int> = []) -> array<int> { xs }
        fn add(a: int, b: int) -> int { a + b }
        fn stop_early(bad: any) {
            let mut seen = 0;
            let next = || { seen += 1; seen };
            try {
                let unused: array<int> = [next(), bad, next()];
            } catch e {}
            if seen != 1 { throw "continued after bad element"; }
        }
        fn main() -> int {
            stop_early("wrong");
            let values: array<int> = [3, 1];
            let empty = checked();
            let supplied = checked([2, ...empty]);
            let nested: array<array<int>>=[[]];
            nested[0].append(4);
            let loose: any = values;
            let mut rejected = 0;
            try { loose[0] = "wrong"; } catch e { rejected += 1; }
            try { loose.append("wrong"); } catch e { rejected += 1; }
            try { loose.extend([8, "wrong"]); } catch e { rejected += 1; }
            try { loose.insert(0, "wrong"); } catch e { rejected += 1; }
            try { loose.resize(3, "wrong"); } catch e { rejected += 1; }
            if values.len() != 2 { throw "partially committed array"; }
            values.sort();
            let slice: array<int> = values.slice(0..1);
            let filtered: array<int> = values.filter(|item| item == 3);
            if !(slice is array<int>) || !(filtered is array<int>) || (values is array<float>) {
                throw "array identity";
            }
            if [] is array<int> { throw "untyped literal"; }
            add(...values) + supplied[0] + nested[0][0] + rejected
        }
    "#;
    assert_source_result(source, 15);
}

#[test]
fn nested_elements_do_not_reserve_a_register_per_sibling() {
    for n in [254, 255] {
        let items = vec!["[1]"; n].join(",");
        assert_source_result(
            &format!("fn main() {{ let xs = [{items}]; xs.len() + xs[0][0] }}"),
            n as i64 + 1,
        );
    }
}
