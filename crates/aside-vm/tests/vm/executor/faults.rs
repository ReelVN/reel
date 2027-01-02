//! Exception regions, fault retention and cleanup.
use super::*;

#[test]
fn dynamic_nowait_allows_ready_and_faults_actual_pending_at_original_call() {
    for pending in [false, true] {
        let mut v = vm(fixtures::helper_native());
        v.start(fixtures::ENTRY, &[], OWNER, Context::NoWait)
            .unwrap();
        loop {
            match slice(&mut v) {
                RunOutcome::BudgetYield(_) => {}
                RunOutcome::HostCall(t) => {
                    assert_eq!(t.location.code.function, FunctionId(1));
                    assert_instruction(&v, t.location, 0);
                    if pending {
                        v.respond(t, HostResponse::Pending(t.wait_id())).unwrap();
                    } else {
                        v.respond(t, HostResponse::Ready(Value::int(42))).unwrap();
                    }
                }
                RunOutcome::Returned(id) => {
                    assert!(!pending);
                    assert_eq!(v.delivery_value(id).unwrap().as_int(), Some(42));
                    break;
                }
                RunOutcome::Fault(id) => {
                    assert!(pending);
                    let info = v.delivery_fault(id).unwrap().unwrap();
                    assert_eq!(info.kind, FaultKind::Effect);
                    assert_eq!(info.location.code.function, FunctionId(1));
                    assert_instruction(&v, info.location, 0);
                    break;
                }
                other => panic!("{other:?}"),
            }
        }
    }
}

#[test]
fn caught_errors_inside_finally_preserve_pending_return_and_throw() {
    for pending_throw in [false, true] {
        for fault in 0..4 {
            let mut v = vm(inner_fault_in_finally(pending_throw, fault));
            let factory = v
                .start(FunctionId(2), &[], OWNER, Context::Ordinary)
                .unwrap();
            let d = task_finish(&mut v, factory);
            let closure = v.delivery_value(d).unwrap();
            let root = v
                .heap_mut()
                .add_root(OWNER, RootKind::Host, closure)
                .unwrap();
            v.discard_delivery(d).unwrap();
            let task = v
                .start(fixtures::ENTRY, &[], OWNER, Context::Ordinary)
                .unwrap();
            let mut entries = 0;
            let mut callbacks = 0;
            let delivery = loop {
                match task_slice(&mut v, task) {
                    RunOutcome::BudgetYield(_) => {}
                    RunOutcome::HostCall(t) => match t.input {
                        NativeInput::Entry => {
                            entries += 1;
                            if fault == 3 {
                                v.respond(
                                    t,
                                    HostResponse::CallScript {
                                        closure,
                                        arguments: &[],
                                        continuation: Continuation {
                                            faults: FaultRetention::Preserve,
                                            version: 1,
                                            stage: 73,
                                            values: &[],
                                        },
                                    },
                                )
                                .unwrap();
                            } else {
                                v.respond(t, HostResponse::Error(NewFault::thrown(Value::int(1))))
                                    .unwrap();
                            }
                        }
                        NativeInput::CallbackFault => {
                            callbacks += 1;
                            assert_eq!(
                                t.continuation,
                                Some(ContinuationState {
                                    version: 1,
                                    stage: 73
                                })
                            );
                            let info = v.host_callback_fault(t).unwrap().unwrap();
                            assert_eq!(info.location.code.function, FunctionId(3));
                            let _value = v.host_resume_value(t).unwrap();
                            v.respond(
                                t,
                                HostResponse::ForwardFault(
                                    v.host_callback_fault(t).unwrap().unwrap().id,
                                ),
                            )
                            .unwrap();
                        }
                        o => panic!("{o:?}"),
                    },
                    RunOutcome::Returned(d) if !pending_throw => break d,
                    RunOutcome::Fault(d) if pending_throw => break d,
                    o => panic!("pending={pending_throw}, fault={fault}: {o:?}"),
                }
            };
            assert_eq!(v.delivery_value(delivery).unwrap().as_int(), Some(41));
            assert_eq!(v.stats().unwinds, 0);
            if pending_throw {
                let info = v.delivery_fault(delivery).unwrap().unwrap();
                assert_eq!(info.kind, FaultKind::Thrown);
                assert_instruction(&v, info.location, 1);
                assert!(
                    v.heap()
                        .fault_causes(info.id)
                        .unwrap()
                        .next(v.heap())
                        .unwrap()
                        .is_none()
                );
            } else {
                assert_eq!(v.delivery_fault(delivery).unwrap(), None);
            }
            assert_eq!(entries, if fault >= 2 { 1 } else { 0 });
            assert_eq!(callbacks, if fault == 3 { 1 } else { 0 });
            v.heap_mut().release_root(root).unwrap();
        }
    }
}
#[test]
fn callback_preparation_resource_failures_are_consumed_faults() {
    let p = with_callback(fixtures::helper_native(), false);
    let registry = support(&p);
    let mut v = Vm::load(
        verify(p, Limits::default()).unwrap(),
        registry,
        VmLimits {
            max_frames: 3,
            ..VmLimits::default()
        },
        SessionEpoch(4),
    )
    .unwrap();
    let f = v
        .start(FunctionId(2), &[], OWNER, Context::Ordinary)
        .unwrap();
    let d = task_finish(&mut v, f);
    let closure = v.delivery_value(d).unwrap();
    let root = v
        .heap_mut()
        .add_root(OWNER, RootKind::Host, closure)
        .unwrap();
    v.discard_delivery(d).unwrap();
    let task = v
        .start(fixtures::ENTRY, &[], OWNER, Context::Ordinary)
        .unwrap();
    let ticket = task_ticket(&mut v, task);
    v.respond(
        ticket,
        HostResponse::CallScript {
            closure,
            arguments: &[],
            continuation: Continuation {
                faults: FaultRetention::Preserve,
                version: 1,
                stage: 99,
                values: &[],
            },
        },
    )
    .unwrap();
    let resume = task_ticket(&mut v, task);
    assert_eq!(resume.input, NativeInput::CallbackFault);
    assert_eq!(resume.continuation.unwrap().stage, 99);
    let fault = v.host_callback_fault(resume).unwrap().unwrap();
    assert_eq!(fault.kind, FaultKind::Resource);
    assert_eq!(fault.location, ticket.location);
    let _value = v.host_resume_value(resume).unwrap();
    v.respond(
        resume,
        HostResponse::ForwardFault(v.host_callback_fault(resume).unwrap().unwrap().id),
    )
    .unwrap();
    let d = task_finish(&mut v, task);
    assert_eq!(
        v.delivery_fault(d).unwrap().unwrap().kind,
        FaultKind::Resource
    );
    assert_eq!(v.stats().native_entries, 1);
    v.heap_mut().release_root(root).unwrap();
}
#[test]
fn rethrow_keeps_original_fault_source_through_nested_catches_and_gc() {
    let mut p = fixtures::exception_regions();
    let f = &mut p.functions[0];
    let i = Instruction::new;
    f.source_map.clear();
    f.register_count = 2;
    f.code = vec![
        i(Opcode::LoadConst, 0, 1, 0),
        i(Opcode::Throw, 0, 0, 0),
        i(Opcode::Rethrow, 0, 0, 0),
        i(Opcode::Rethrow, 0, 0, 0),
    ];
    f.regions = vec![
        ExceptionRegion {
            protected: PcRange {
                start: Pc(0),
                end: Pc(2),
            },
            catch: Some(CatchRegion {
                range: PcRange {
                    start: Pc(2),
                    end: Pc(3),
                },
                exception: Reg(1),
            }),
            finally: None,
        },
        ExceptionRegion {
            protected: PcRange {
                start: Pc(0),
                end: Pc(3),
            },
            catch: Some(CatchRegion {
                range: PcRange {
                    start: Pc(3),
                    end: Pc(4),
                },
                exception: Reg(1),
            }),
            finally: None,
        },
    ];
    let mut v = vm(p);
    let t = v
        .start(fixtures::ENTRY, &[], OWNER, Context::Ordinary)
        .unwrap();
    let d = task_finish(&mut v, t);
    assert_eq!(v.delivery_value(d).unwrap().as_int(), Some(41));
    assert_instruction(&v, v.delivery_fault(d).unwrap().unwrap().location, 1);
}

#[test]
fn exhausted_unwind_records_preserve_the_complete_fault_until_hard_teardown() {
    // A Leave inside the outer finally must keep the original throw pending.
    let mut p = fixtures::exception_regions();
    let f = &mut p.functions[0];
    let i = Instruction::new;
    f.code = vec![
        i(Opcode::LoadConst, 0, 1, 0),
        i(Opcode::Throw, 0, 0, 0),
        i(Opcode::Leave, 4, 0, 0),
        i(Opcode::EndFinally, 0, 0, 0),
        i(Opcode::EndFinally, 1, 0, 0),
        i(Opcode::Return, 0, 0, 0),
    ];
    let range = |start, end| PcRange {
        start: Pc(start),
        end: Pc(end),
    };
    f.regions = vec![
        ExceptionRegion {
            protected: range(2, 3),
            catch: None,
            finally: Some(range(3, 4)),
        },
        ExceptionRegion {
            protected: range(0, 2),
            catch: None,
            finally: Some(range(2, 5)),
        },
    ];
    // Leave space for the first finally, but not its nested handler.
    let limits = VmLimits {
        max_unwinds: 1,
        ..Default::default()
    };
    let mut v = Vm::load(
        verify(p, Limits::default()).unwrap(),
        RuntimeSupport::default(),
        limits,
        SessionEpoch(4),
    )
    .unwrap();
    let t = v
        .start(fixtures::ENTRY, &[], OWNER, Context::Ordinary)
        .unwrap();
    let blocked = loop {
        match task_slice(&mut v, t) {
            RunOutcome::BudgetYield(_) => {}
            RunOutcome::ResourceBlocked(b) => break b,
            other => panic!("{other:?}"),
        }
    };
    assert_eq!(blocked.resource, BlockedResource::UnwindRecords);
    assert_eq!(v.stats().unwinds, 1);
    v.cancel_task(t).unwrap();
    while !matches!(
        v.run_slice(t, SliceBudget::default(), || 0),
        Err(VmError::Idle)
    ) {}
}

#[test]
fn sequential_catches_reuse_one_activation_and_helpers_observe_only_the_active_chain() {
    let mut p = fixtures::helper_native();
    p.constants.extend([Const::Int(0), Const::Int(1000)]);
    let i = Instruction::new;
    let f = &mut p.functions[0];
    f.source_map.clear();
    f.register_count = 5;
    f.code = vec![
        i(Opcode::LoadConst, 2, 3, 0),
        i(Opcode::LoadConst, 3, 4, 0),
        i(Opcode::LoadConst, 4, 2, 0),
        i(Opcode::LoadConst, 0, 1, 0),
        i(Opcode::Throw, 0, 0, 0),
        i(Opcode::Call, 1, 0, 0),
        i(Opcode::Leave, 7, 0, 0),
        i(Opcode::Add, 2, 2, 4),
        i(Opcode::Ge, 0, 2, 3),
        i(Opcode::BranchBool, 0, 3, 0),
        i(Opcode::Return, 2, 0, 0),
    ];
    let Descriptor::Call(call) = &mut f.descriptors[0] else {
        panic!()
    };
    call.arguments = Arguments::Window(RegWindow {
        start: Reg(1),
        len: 1,
    });
    f.regions = vec![ExceptionRegion {
        protected: PcRange {
            start: Pc(3),
            end: Pc(5),
        },
        catch: Some(CatchRegion {
            range: PcRange {
                start: Pc(5),
                end: Pc(7),
            },
            exception: Reg(1),
        }),
        finally: None,
    }];
    let registry = support(&p);
    let mut v = Vm::load(
        verify(p, Limits::default()).unwrap(),
        registry,
        VmLimits {
            max_unwinds: 1,
            ..VmLimits::default()
        },
        SessionEpoch(4),
    )
    .unwrap();
    let task = v
        .start(fixtures::ENTRY, &[], OWNER, Context::Ordinary)
        .unwrap();
    let mut calls = 0;
    let mut last = None;
    let d = loop {
        match task_slice(&mut v, task) {
            RunOutcome::BudgetYield(_) => {}
            RunOutcome::HostCall(t) => {
                calls += 1;
                let info = v.error_info(task).unwrap().unwrap();
                assert_instruction(&v, info.location, 4);
                assert_eq!(info.location.code.function, FunctionId(0));
                assert_ne!(last, Some(info.id));
                last = Some(info.id);
                v.respond(t, HostResponse::Ready(Value::int(42))).unwrap();
                if calls % 50 == 0 {
                    collect(&mut v);
                }
            }
            RunOutcome::Returned(d) => break d,
            RunOutcome::ResourceBlocked(_) => collect(&mut v),
            other => panic!("{other:?}"),
        }
    };
    assert_eq!(calls, 1000);
    assert_eq!(v.delivery_value(d).unwrap().as_int(), Some(1000));
    assert_eq!(v.error_info(task).unwrap(), None);
    collect(&mut v);
    assert!(v.heap().fault_info(last.unwrap()).is_err());
}

#[test]
fn cooperative_cancel_is_a_complete_catchable_core_error_and_wait_ticket_is_revoked() {
    let mut p = fixtures::helper_native();
    let f = &mut p.functions[1];
    let i = Instruction::new;
    f.source_map.clear();
    f.code = vec![
        i(Opcode::Call, 1, 0, 0),
        i(Opcode::Leave, 4, 0, 0),
        i(Opcode::LoadConst, 1, 2, 0),
        i(Opcode::Return, 1, 0, 0),
        i(Opcode::Return, 1, 0, 0),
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
            exception: Reg(1),
        }),
        finally: None,
    }];
    let mut v = vm(p);
    let task = v
        .start(fixtures::ENTRY, &[], OWNER, Context::Ordinary)
        .unwrap();
    let t = task_ticket(&mut v, task);
    v.respond(t, HostResponse::Pending(t.wait_id())).unwrap();
    v.cancel_cooperatively(task).unwrap();
    let d = task_finish(&mut v, task);
    assert_eq!(v.delivery_fault(d).unwrap(), None);
    assert_eq!(v.delivery_value(d).unwrap().as_int(), Some(1));
    assert!(matches!(
        v.complete(t.wait_id(), Completion::Ready(Value::int(42))),
        Err(VmError::InvalidWait)
    ));
    let mut v = vm(fixtures::helper_native());
    let task = v
        .start(fixtures::ENTRY, &[], OWNER, Context::Ordinary)
        .unwrap();
    let t = task_ticket(&mut v, task);
    v.respond(t, HostResponse::Pending(t.wait_id())).unwrap();
    v.cancel_cooperatively(task).unwrap();
    let d = task_finish(&mut v, task);
    let info = v.delivery_fault(d).unwrap().unwrap();
    let value = v.delivery_value(d).unwrap();
    assert_eq!(info.kind, FaultKind::Cancelled);
    let error = v.heap().core_error_info(value).unwrap();
    assert_eq!(error.code, info.code);
    assert_eq!(error.message, "cooperative cancellation");
    assert_eq!(error.details.tag(), ValueTag::Null);
}

#[test]
fn native_fault_capacity_retains_pending_source_and_resumes_without_repeating_host_actions() {
    let p = with_callback(fixtures::helper_native(), true);
    let registry = support(&p);
    let mut v = Vm::load(
        verify(p, Limits::default()).unwrap(),
        registry,
        VmLimits {
            max_native_faults: 1,
            ..VmLimits::default()
        },
        SessionEpoch(4),
    )
    .unwrap();
    let factory = v
        .start(FunctionId(2), &[], OWNER, Context::Ordinary)
        .unwrap();
    let d = task_finish(&mut v, factory);
    let closure = v.delivery_value(d).unwrap();
    let root = v
        .heap_mut()
        .add_root(OWNER, RootKind::Host, closure)
        .unwrap();
    v.discard_delivery(d).unwrap();
    let task = v
        .start(fixtures::ENTRY, &[], OWNER, Context::Ordinary)
        .unwrap();
    let mut first = None;
    let mut second = None;
    let mut final_fault = None;
    let mut entries = 0;
    let mut waits = 0;
    let mut callbacks = 0;
    let mut blocks = 0;
    let d = loop {
        match task_slice(&mut v, task) {
            RunOutcome::BudgetYield(_) => {}
            RunOutcome::HostCall(t) => {
                let stage = t.continuation.map_or(0, |c| c.stage);
                match (t.input, stage) {
                    (NativeInput::Entry, 0) => {
                        entries += 1;
                        v.respond(
                            t,
                            HostResponse::CallScript {
                                closure,
                                arguments: &[],
                                continuation: continue_at(1, FaultRetention::Preserve),
                            },
                        )
                        .unwrap();
                    }
                    (NativeInput::CallbackFault, 1) => {
                        callbacks += 1;
                        first = Some(v.host_callback_fault(t).unwrap().unwrap().id);
                        v.respond(
                            t,
                            HostResponse::Continue(continue_at(2, FaultRetention::Preserve)),
                        )
                        .unwrap();
                    }
                    (NativeInput::WaitingFault, 2) => {
                        assert_eq!(v.host_resume_value(t).unwrap().as_int(), Some(41));
                        // Forwarding an already retained fault needs no extra fault slot.
                        assert_eq!(
                            v.host_callback_fault(t).unwrap().unwrap().id,
                            first.unwrap()
                        );
                        assert_eq!(v.host_faults(t).unwrap().len(), 1);
                        v.respond(
                            t,
                            HostResponse::Continue(continue_at(3, FaultRetention::Preserve)),
                        )
                        .unwrap();
                    }
                    (NativeInput::Continue { .. }, 3) => v
                        .respond(
                            t,
                            HostResponse::CallScript {
                                closure,
                                arguments: &[],
                                continuation: continue_at(4, FaultRetention::Preserve),
                            },
                        )
                        .unwrap(),
                    (NativeInput::CallbackFault, 4) => {
                        callbacks += 1;
                        second = Some(v.host_callback_fault(t).unwrap().unwrap().id);
                        assert_ne!(second, first);
                        v.respond(
                            t,
                            HostResponse::Continue(continue_at(5, FaultRetention::Preserve)),
                        )
                        .unwrap();
                    }
                    (NativeInput::Continue { .. }, 2 | 5) => {
                        v.respond(t, HostResponse::Pending(t.wait_id())).unwrap()
                    }
                    (NativeInput::WaitingFault, 5) => {
                        let id = v.host_callback_fault(t).unwrap().unwrap().id;
                        final_fault = Some(id);
                        assert_ne!(Some(id), second);
                        let cause = v
                            .heap()
                            .fault_causes(id)
                            .unwrap()
                            .next(v.heap())
                            .unwrap()
                            .unwrap();
                        assert_eq!(cause.kind, CauseKind::ExplicitCause);
                        assert_eq!(cause.fault, second);
                        v.respond(
                            t,
                            HostResponse::Continue(continue_at(6, FaultRetention::Preserve)),
                        )
                        .unwrap();
                    }
                    (NativeInput::Continue { .. }, 6) => v
                        .respond(t, HostResponse::ForwardFault(final_fault.unwrap()))
                        .unwrap(),
                    other => panic!("{other:?}"),
                }
            }
            RunOutcome::Waiting(w) => {
                waits += 1;
                let result = if waits == 1 {
                    Completion::ForwardFault(first.unwrap())
                } else {
                    Completion::Error(NewFault {
                        value: Value::int(41),
                        code: FaultCode::core(FaultKind::Thrown),
                        cause: second,
                    })
                };
                v.complete(w, result).unwrap();
                assert!(matches!(
                    v.complete(w, Completion::Ready(Value::int(42))),
                    Err(VmError::InvalidWait)
                ));
            }
            RunOutcome::ResourceBlocked(b) => {
                blocks += 1;
                assert_eq!((b.current, b.required), (1, 2));
                let BlockedResource::NativeFaultSlots { frame } = b.resource else {
                    panic!("{b:?}")
                };
                assert_eq!(b.task, task);
                collect(&mut v);
                v.replace_native_faults(task, frame, &[]).unwrap();
                collect(&mut v);
                if blocks == 1 {
                    assert!(v.heap().fault_info(first.unwrap()).is_err());
                } else {
                    // The partially delivered new fault still roots its explicit cause.
                    assert!(v.heap().fault_info(second.unwrap()).is_ok());
                }
            }
            RunOutcome::Fault(d) => break d,
            other => panic!("{other:?}"),
        }
    };
    assert_eq!((entries, callbacks, waits, blocks), (1, 2, 2, 2));
    assert_eq!(
        v.delivery_fault(d).unwrap().unwrap().id,
        final_fault.unwrap()
    );
    assert_eq!(v.delivery_value(d).unwrap().as_int(), Some(41));
    v.discard_delivery(d).unwrap();
    v.heap_mut().release_root(root).unwrap();
    collect(&mut v);
    assert!(v.heap().fault_info(final_fault.unwrap()).is_err());
    assert!(v.heap().fault_info(second.unwrap()).is_err());
}

#[test]
fn cancellation_before_and_after_a_deep_mismatch_releases_the_comparison_roots() {
    for caught in [false, true] {
        for finish_comparison in [false, true] {
            let mut p = binary_program(Opcode::Eq);
            if caught {
                let f = &mut p.functions[0];
                f.register_count = 4;
                f.code[1] = Instruction::new(Opcode::Leave, 3, 0, 0);
                f.code.push(Instruction::new(Opcode::Return, 3, 0, 0));
                f.code.push(Instruction::new(Opcode::Return, 2, 0, 0));
                f.regions = vec![ExceptionRegion {
                    protected: PcRange {
                        start: Pc(0),
                        end: Pc(2),
                    },
                    catch: Some(CatchRegion {
                        range: PcRange {
                            start: Pc(2),
                            end: Pc(3),
                        },
                        exception: Reg(3),
                    }),
                    finally: None,
                }];
            }
            let mut v = vm(p);
            let mut a = v.heap_mut().alloc_string("a").unwrap();
            let mut b = v.heap_mut().alloc_string("b").unwrap();
            let leaf = a;
            for _ in 0..12 {
                a = v.heap_mut().alloc_tuple(&[a]).unwrap();
                b = v.heap_mut().alloc_tuple(&[b]).unwrap();
            }
            let task = v
                .start(fixtures::ENTRY, &[a, b], OWNER, Context::Ordinary)
                .unwrap();
            let mut work = 1;
            loop {
                let out = v
                    .run_slice(
                        task,
                        SliceBudget {
                            instructions: 1,
                            work,
                            ..SliceBudget::default()
                        },
                        || 0,
                    )
                    .unwrap();
                gc(&mut v);
                assert!(matches!(out, RunOutcome::BudgetYield(_)));
                if v.stats().comparison_depth == 13 {
                    break;
                }
                let RunOutcome::BudgetYield(u) = out else {
                    unreachable!()
                };
                work = u.required_work.max(1);
            }
            if finish_comparison {
                let out = v
                    .run_slice(
                        task,
                        SliceBudget {
                            instructions: 1,
                            work: 1,
                            ..SliceBudget::default()
                        },
                        || 0,
                    )
                    .unwrap();
                assert!(matches!(out, RunOutcome::BudgetYield(_)));
                assert_eq!(v.stats().comparison_depth, 0);
            }
            v.cancel_cooperatively(task).unwrap();
            let mut work = 1;
            let mut allocation_bytes = 0;
            let d = loop {
                let out = v
                    .run_slice(
                        task,
                        SliceBudget {
                            instructions: 1,
                            work,
                            allocation_bytes,
                            ..SliceBudget::default()
                        },
                        || 0,
                    )
                    .unwrap();
                gc(&mut v);
                match out {
                    RunOutcome::BudgetYield(u) => {
                        work = u.required_work.max(1);
                        allocation_bytes = u.required_allocation;
                    }
                    RunOutcome::Returned(d) if caught => break d,
                    RunOutcome::Fault(d) if !caught => break d,
                    other => panic!("{other:?}"),
                }
            };
            assert_eq!(
                v.heap()
                    .core_error_info(v.delivery_value(d).unwrap())
                    .unwrap()
                    .code
                    .kind,
                FaultKind::Cancelled
            );
            assert_eq!(v.stats().comparison_depth, 0);
            v.discard_delivery(d).unwrap();
            collect(&mut v);
            assert!(v.heap().info(a).is_err());
            assert!(v.heap().info(b).is_err());
            assert!(v.heap().info(leaf).is_err());
            assert!(v.is_idle());
        }
    }
}

mod retention;
