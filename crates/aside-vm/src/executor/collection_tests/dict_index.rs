use super::*;

fn literal(count: u32, long: bool) -> BytecodePackage {
    let keys = (0..count)
        .chain(std::iter::once(7))
        .map(|i| {
            if long && i == 15 {
                "x".repeat(65)
            } else {
                format!("pose {i}")
            }
        })
        .collect::<Vec<_>>();
    let mut constants = Vec::new();
    let mut code = Vec::new();
    let mut fields = Vec::new();
    for (i, key) in keys.into_iter().enumerate() {
        let register = i as u32 * 2;
        constants.push(Const::Utf8(key.into()));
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

fn execute(vm: &mut Vm, count: u32, work: u64, collect: bool) -> u64 {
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
                    work: work.max(vm.last_usage.required_work),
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
            gc(vm);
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
fn indexed_literals_preserve_duplicate_order_and_small_budget_gc_continuations() {
    for long in [false, true] {
        for work in [1, 64, 4096] {
            let mut vm = load(literal(32, long));
            execute(&mut vm, 32, work, true);
        }
    }
}

#[test]
fn indexed_literals_keep_subquadratic_work_across_budget_yields() {
    let mut indexed = load(literal(63, false));
    let indexed_work = execute(&mut indexed, 63, 4096, false);
    let mut larger = load(literal(126, false));
    let larger_work = execute(&mut larger, 126, 4096, true);
    assert!(
        larger_work * 2 < indexed_work * 5,
        "{indexed_work} -> {larger_work}"
    );
}

#[test]
fn partially_indexed_dict_finishes_with_the_same_order() {
    let mut vm = load(literal(64, false));
    let task = vm
        .start(FunctionId(0), &[], RootOwner(9), Context::Ordinary)
        .unwrap();
    let mut indexed = false;
    for _ in 0..10_000 {
        assert!(matches!(
            vm.run_slice(
                task,
                SliceBudget {
                    instructions: 100_000,
                    work: 512.max(vm.last_usage.required_work),
                    allocation_bytes: (1 << 20).max(vm.last_usage.required_allocation),
                    ..Default::default()
                },
                || 0
            )
            .unwrap(),
            RunOutcome::BudgetYield(_)
        ));
        if let Some(Frame::Script(frame)) = vm.active.frames.data.last()
            && frame.dict_work.is_some()
        {
            let dict = vm.value(frame.env, 1).unwrap();
            if vm.heap.dict_len(dict).unwrap() >= crate::payload::dict::HASH_THRESHOLD {
                indexed = true;
                break;
            }
        }
    }
    assert!(indexed);
    let result = returned(&mut vm, task);
    assert_eq!(vm.heap.dict_len(result).unwrap(), 64);
    for position in 0..64 {
        assert_eq!(
            vm.heap.dict_entry(result, position).unwrap().1.as_int(),
            Some(if position == 7 {
                64
            } else {
                i64::from(position)
            })
        );
    }
}
