use super::*;

fn literal(count: u32) -> BytecodePackage {
    let mut constants = Vec::new();
    let mut code = Vec::new();
    let mut fields = Vec::new();
    for (i, key) in (0..count).chain([7]).enumerate() {
        let register = i as u32 * 2;
        constants.push(Const::Utf8(format!("pose {key}").into()));
        constants.push(Const::Int(i as i64));
        code.push(op(Opcode::LoadConst, register, register, 0));
        code.push(op(Opcode::LoadConst, register + 1, register + 1, 0));
        fields.push([Reg(register as u8), Reg((register + 1) as u8)]);
    }
    let result = constants.len() as u32;
    code.push(op(Opcode::MakeDict, result, 0, 0));
    code.push(op(Opcode::Return, result, 0, 0));
    package(constants, code, vec![Descriptor::Dict(fields)], result + 1)
}

fn execute(count: u32, collect: bool) -> u64 {
    let mut vm = load(literal(count));
    let task = vm
        .start(FunctionId(0), &[], RootOwner(1), Context::Ordinary)
        .unwrap();
    let mut total_work = 0;
    let result = loop {
        let out = vm
            .run_slice(
                task,
                SliceBudget {
                    instructions: 100_000,
                    work: 4096.max(vm.last_usage.required_work),
                    allocation_bytes: (16 << 20).max(vm.last_usage.required_allocation),
                    deadline_ns: None,
                },
                || 0,
            )
            .unwrap();
        total_work += vm.last_usage.work;
        if let RunOutcome::Returned(delivery) = out {
            break vm.delivery_value(delivery).unwrap();
        }
        assert!(matches!(out, RunOutcome::BudgetYield(_)), "{out:?}");
        if collect {
            gc(&mut vm);
        }
    };
    assert_eq!(vm.heap.dict_len(result).unwrap(), count);
    for i in 0..count {
        let (_, value) = vm.heap.dict_entry(result, i).unwrap();
        assert_eq!(
            value.as_int(),
            Some(if i == 7 { count as i64 } else { i as i64 })
        );
    }
    total_work
}

#[test]
fn indexed_literals_keep_subquadratic_work_across_budget_yields() {
    let indexed_work = execute(63, false);
    let larger_work = execute(126, true);
    assert!(
        larger_work * 2 < indexed_work * 5,
        "{indexed_work} -> {larger_work}"
    );
}
