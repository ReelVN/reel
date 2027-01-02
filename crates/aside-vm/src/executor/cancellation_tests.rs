//! Cancellation before entry bypasses the callee's catch.
use super::*;

#[test]
fn cancellation_while_binding_bypasses_the_callee_catch() {
    let mut p = fixtures::helper_native();
    let f = &mut p.functions[1];
    f.register_count = 4;
    f.bindings[0].storage = BindingStorage::Cell(Reg(0));
    f.descriptors.clear();
    f.source_map.clear();
    let i = Instruction::new;
    f.code = vec![
        i(Opcode::CellRead, 2, 0, 0),
        i(Opcode::Leave, 4, 0, 0),
        i(Opcode::LoadConst, 2, 2, 0),
        i(Opcode::Return, 2, 0, 0),
        i(Opcode::Return, 2, 0, 0),
    ];
    f.regions = vec![ExceptionRegion {
        protected: PcRange {
            start: Pc(0),
            end: Pc(2),
        },
        catch: Some(CatchRegion {
            range: PcRange {
                start: Pc(2),
                end: Pc(4),
            },
            exception: Reg(3),
        }),
        finally: None,
    }];
    let mut vm = Vm::load(
        verify(p, Limits::default()).unwrap(),
        review_tests::echo_registry(),
        VmLimits::default(),
        SessionEpoch(3),
    )
    .unwrap();
    let t = vm
        .start(FunctionId(0), &[], RootOwner(1), Context::Ordinary)
        .unwrap();
    let mut work = 1;
    let mut allocation_bytes = 0;
    let mut reached = false;
    for _ in 0..5000 {
        let out = vm
            .run_slice(
                t,
                SliceBudget {
                    instructions: 1,
                    work,
                    allocation_bytes,
                    ..SliceBudget::default()
                },
                || 0,
            )
            .unwrap();
        if vm.heap().phase() == GcPhase::Idle {
            vm.begin_collection().unwrap();
        }
        vm.gc_step(GcBudget {
            units: 1,
            ..GcBudget::default()
        })
        .unwrap();
        if matches!(vm.active.frames.data.last(), Some(Frame::Script(s)) if s.code.function == FunctionId(1)
            && matches!(s.pending(), Some(Pending::Arguments(_))))
        {
            reached = true;
            break;
        }
        let RunOutcome::BudgetYield(u) = out else {
            panic!("{out:?}")
        };
        work = u.required_work.max(1);
        allocation_bytes = u.required_allocation;
    }
    assert!(reached);
    vm.cancel_cooperatively(t).unwrap();
    let d = loop {
        match vm
            .run_slice(
                t,
                SliceBudget {
                    instructions: 1,
                    ..SliceBudget::default()
                },
                || 0,
            )
            .unwrap()
        {
            RunOutcome::BudgetYield(_) => {}
            RunOutcome::Fault(d) => break d,
            other => panic!("{other:?}"),
        }
    };
    let info = vm.delivery_fault(d).unwrap().unwrap();
    assert_eq!(info.kind, FaultKind::Cancelled);
    assert_eq!(
        (info.location.code.function, info.location.pc),
        (FunctionId(0), test_pc(&vm, 0, 1)),
    );
    assert_eq!(vm.stats().comparison_depth, 0);
    vm.discard_delivery(d).unwrap();
    assert!(vm.is_idle());
}
