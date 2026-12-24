use super::*;

#[test]
fn call_cursor_commits_once_before_push_and_restores_the_origin_on_failure() {
    for native in [false, true] {
        for fail in [false, true] {
            let mut package = fixtures::helper_native();
            if native {
                let Descriptor::Call(call) = &mut package.functions[0].descriptors[0] else {
                    unreachable!()
                };
                call.target = CallTarget::Native(fixtures::ECHO_NATIVE);
            }
            let mut limits = VmLimits::default();
            if fail {
                limits.max_frames = 1;
            }
            let mut vm = Vm::load(
                verify(package, Limits::default()).unwrap(),
                review_tests::echo_registry(),
                limits,
                SessionEpoch(81),
            )
            .unwrap();
            let task = vm
                .start(fixtures::ENTRY, &[], RootOwner(1), Context::Ordinary)
                .unwrap();
            let budget = SliceBudget {
                instructions: 1,
                work: u64::MAX,
                allocation_bytes: u64::MAX,
                deadline_ns: None,
            };
            assert!(matches!(
                vm.run_slice(task, budget, || 0).unwrap(),
                RunOutcome::BudgetYield(_)
            ));
            let Frame::Script(source) = vm.active.frames.data[0] else {
                unreachable!()
            };
            let (instruction, next) = vm.program.package().functions[source.code.function.index()]
                .code
                .fetch(source.pc.index())
                .unwrap();
            assert_eq!(instruction.opcode, Opcode::Call as u16);
            let mut working = source;
            let mut meter = Meter::new(budget);
            assert!(
                vm.call_step(&mut working, &mut meter, Opcode::Call)
                    .unwrap()
            );
            assert_eq!(meter.usage.instructions, 1);
            assert_eq!(
                postcard::to_allocvec(&vm.active.frames.data[0]).unwrap(),
                postcard::to_allocvec(&Frame::Script(working)).unwrap()
            );
            assert_eq!(vm.value(source.regs, 0).unwrap().as_int(), Some(41));
            if fail {
                assert_eq!(vm.active.frames.data.len(), 1);
                assert_eq!(working.pc, source.pc);
                let ScriptPhase::Exit {
                    origin,
                    reason: ExitReason::Throw(seed),
                    ..
                } = working.phase
                else {
                    panic!("push failure must publish a complete exit")
                };
                assert_eq!(origin, source.pc);
                assert_eq!(seed.kind, FaultKind::Resource);
                assert_eq!(seed.location, vm.loc(source.code, source.pc));
            } else {
                assert_eq!(vm.active.frames.data.len(), 2);
                assert_eq!(working.pc, Pc(next as u32));
                let ret = match vm.active.frames.data[1] {
                    Frame::Script(callee) => {
                        assert!(!native);
                        callee.ret
                    }
                    Frame::Native(callee) => {
                        assert!(native);
                        callee.ret
                    }
                };
                assert!(
                    matches!(ret, ReturnTo::Register { frame, call, .. } if frame == source.id && call == source.pc)
                );
            }
        }
    }
}
