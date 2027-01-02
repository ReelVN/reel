//! Focused VM hot-path microbenchmarks for before/after performance measurements.
//! Run with: `cargo test --release -p aside-vm --test vm_microbench -- --ignored --nocapture`
use aside_vm::{bytecode::*, executor::*, *};
use std::time::Instant;

const OWNER: RootOwner = RootOwner(99);

fn load_vm(p: BytecodePackage) -> Vm {
    Vm::load(
        verify(p, Limits::default()).unwrap(),
        RuntimeSupport::default(),
        VmLimits::default(),
        SessionEpoch(1),
    )
    .unwrap()
}

fn run_to_completion(vm: &mut Vm, task: TaskId, budget: SliceBudget) -> Value {
    let mut now_calls = 0u64;
    loop {
        match vm
            .run_slice(task, budget, || {
                now_calls += 1;
                0
            })
            .unwrap()
        {
            RunOutcome::BudgetYield(_) => {}
            RunOutcome::Returned(delivery) => {
                let value = vm.delivery_value(delivery).unwrap();
                vm.discard_delivery(delivery).unwrap();
                return value;
            }
            other => panic!("unexpected outcome: {other:?}"),
        }
    }
}

fn intern_sym(p: &mut BytecodePackage, name: &str) -> SymbolId {
    if let Some(pos) = p.symbols.iter().position(|s| s == name) {
        return SymbolId(pos as u32);
    }
    let id = SymbolId(p.symbols.len() as u32);
    p.symbols.push(name.into());
    id
}

fn base_package() -> BytecodePackage {
    let mut p = fixtures::helper_native();
    p.natives.clear();
    p.capabilities.clear();
    p.functions.truncate(1);
    p.signatures = vec![Signature {
        parameters: vec![],
        rest: None,
        return_type: TypeId(0),
        effects: Effects::ALL,
        property_bag_tail: None,
    }];
    p.functions[0].signature = SignatureId(0);
    p.functions[0].descriptors.clear();
    p.functions[0].source_map.clear();
    p.constants.clear();
    p
}

fn large_budget() -> SliceBudget {
    SliceBudget {
        instructions: 100_000,
        work: 1_000_000,
        allocation_bytes: 64 * 1024 * 1024,
        deadline_ns: None,
    }
}

#[test]
#[ignore]
fn bench_all_hot_paths() {
    let i = Instruction::new;

    // 1. Tight scalar arithmetic + branch loop (5,000,000 iterations)
    {
        let iters: i64 = 5_000_000;
        let mut p = base_package();
        p.constants = vec![Const::Int(0), Const::Int(iters)];
        let f = &mut p.functions[0];
        f.register_count = 4;
        f.code = vec![
            i(Opcode::LoadConst, 0, 0, 0),    // r0 = 0 (i)
            i(Opcode::LoadConst, 1, 0, 0),    // r1 = 0 (acc)
            i(Opcode::LoadConst, 2, 1, 0),    // r2 = iters
            // loop (pc 3):
            i(Opcode::Add, 1, 1, 0),          // acc += i
            i(Opcode::AddIntImm, 0, 0, 1),    // i += 1
            i(Opcode::BranchLt, 0, 3, 2),     // if i < iters goto 3
            i(Opcode::Return, 1, 0, 0),
        ];
        let mut vm = load_vm(p);
        let t0 = Instant::now();
        let task = vm.start(fixtures::ENTRY, &[], OWNER, Context::Ordinary).unwrap();
        let res = run_to_completion(&mut vm, task, large_budget());
        let dt = t0.elapsed();
        assert_eq!(vm.heap().as_int(res), Some(iters * (iters - 1) / 2));
        println!("scalar_loop (5M iters):       {:>8.2} ms", dt.as_secs_f64() * 1000.0);
    }

    // 2. Tight CallFast / Return loop (1,000,000 calls)
    {
        let calls: i64 = 1_000_000;
        let mut p = base_package();
        p.signatures.push(Signature {
            parameters: vec![
                Parameter {
                    name: SymbolId(4),
                    ty: TypeId(1),
                    mutable: false,
                    default: None,
                },
                Parameter {
                    name: SymbolId(5),
                    ty: TypeId(1),
                    mutable: false,
                    default: None,
                },
            ],
            rest: None,
            return_type: TypeId(1),
            effects: Effects::ALL,
            property_bag_tail: None,
        });
        p.constants = vec![Const::Int(0), Const::Int(calls)];
        let helper = FunctionDef {
            name: SymbolId(3),
            module: ModuleId(0),
            kind: FunctionKind::Plain,
            context: Context::Ordinary,
            signature: SignatureId(1),
            register_count: 3,
            captures: vec![],
            bindings: vec![],
            regions: vec![],
            descriptors: vec![],
            classes: vec![],
            code: vec![
                i(Opcode::Add, 2, 0, 1),
                i(Opcode::Return, 2, 0, 0),
            ],
            source_map: vec![],
        };
        p.functions.push(helper);
        let f = &mut p.functions[0];
        f.register_count = 6;
        f.descriptors = vec![Descriptor::Call(CallDesc {
            target: CallTarget::Function(FunctionId(1)),
            arguments: Arguments::Window(RegWindow {
                start: Reg(4),
                len: 2,
            }),
            names: vec![],
            contract: None,
        })];
        f.code = vec![
            i(Opcode::LoadConst, 0, 0, 0),    // r0 = 0 (i)
            i(Opcode::LoadConst, 1, 0, 0),    // r1 = 0 (acc)
            i(Opcode::LoadConst, 2, 1, 0),    // r2 = calls
            // loop (pc 3):
            i(Opcode::Move, 4, 1, 0),         // r4 = acc
            i(Opcode::Move, 5, 0, 0),         // r5 = i
            i(Opcode::CallFast, 1, 0, 0),     // acc = helper(r4, r5)
            i(Opcode::AddIntImm, 0, 0, 1),    // i += 1
            i(Opcode::BranchLt, 0, 3, 2),     // if i < calls goto 3
            i(Opcode::Return, 1, 0, 0),
        ];
        let mut vm = load_vm(p);
        let t0 = Instant::now();
        let task = vm.start(fixtures::ENTRY, &[], OWNER, Context::Ordinary).unwrap();
        let res = run_to_completion(&mut vm, task, large_budget());
        let dt = t0.elapsed();
        assert_eq!(vm.heap().as_int(res), Some(calls * (calls - 1) / 2));
        println!("call_return (1M calls):       {:>8.2} ms", dt.as_secs_f64() * 1000.0);
    }

    // 3. Monomorphic GetFieldIC + SetFieldIC on a single dict (2,000,000 iterations)
    {
        let iters: i64 = 2_000_000;
        let mut p = base_package();
        let sym_x = intern_sym(&mut p, "x");
        let sym_y = intern_sym(&mut p, "y");
        p.constants = vec![Const::Int(0), Const::Int(iters)];
        let f = &mut p.functions[0];
        f.register_count = 7;
        f.descriptors = vec![Descriptor::Dict(vec![
            [Reg(5), Reg(0)],
            [Reg(6), Reg(0)],
        ])];
        p.constants.push(Const::Utf8("x".into()));
        p.constants.push(Const::Utf8("y".into()));
        f.code = vec![
            i(Opcode::LoadConst, 0, 0, 0),             // r0 = 0
            i(Opcode::LoadConst, 1, 1, 0),             // r1 = iters
            i(Opcode::LoadConst, 5, 2, 0),             // r5 = "x"
            i(Opcode::LoadConst, 6, 3, 0),             // r6 = "y"
            i(Opcode::MakeDict, 2, 0, 0),              // r2 = { x: 0, y: 0 }
            // loop (pc 5):
            i(Opcode::GetFieldIC, 3, 2, sym_x.0),      // r3 = d.x
            i(Opcode::AddIntImm, 3, 3, 1),             // r3 += 1
            i(Opcode::SetFieldIC, 2, 3, sym_x.0),      // d.x = r3
            i(Opcode::GetFieldIC, 4, 2, sym_y.0),      // r4 = d.y
            i(Opcode::Add, 4, 4, 3),                   // r4 += r3
            i(Opcode::SetFieldIC, 2, 4, sym_y.0),      // d.y = r4
            i(Opcode::AddIntImm, 0, 0, 1),             // i += 1
            i(Opcode::BranchLt, 0, 5, 1),              // if i < iters goto 5
            i(Opcode::GetFieldIC, 4, 2, sym_y.0),
            i(Opcode::Return, 4, 0, 0),
        ];
        let mut vm = load_vm(p);
        let t0 = Instant::now();
        let task = vm.start(fixtures::ENTRY, &[], OWNER, Context::Ordinary).unwrap();
        let res = run_to_completion(&mut vm, task, large_budget());
        let dt = t0.elapsed();
        assert_eq!(vm.heap().as_int(res), Some(iters * (iters + 1) / 2));
        println!("dict_monomorphic (2M iters):  {:>8.2} ms", dt.as_secs_f64() * 1000.0);
    }

    // 4. Polymorphic/multi-instance GetFieldIC over 1,000 distinct dicts × 1,000 rounds
    {
        let n_dicts: i64 = 1_000;
        let rounds: i64 = 1_000;
        let mut p = base_package();
        let sym_x = intern_sym(&mut p, "x");
        let sym_y = intern_sym(&mut p, "y");
        p.constants = vec![
            Const::Int(0),
            Const::Int(n_dicts),
            Const::Int(rounds),
            Const::Utf8("x".into()),
            Const::Utf8("y".into()),
            Const::Utf8("a".into()),
            Const::Utf8("b".into()),
            Const::Utf8("c".into()),
            Const::Utf8("d".into()),
            Const::Utf8("e".into()),
            Const::Utf8("f".into()),
            Const::Utf8("g".into()),
            Const::Utf8("h".into()),
        ];
        // Build an array of 1,000 dicts (each with 10 keys so hashbrown index is active),
        // then iterate 1,000 rounds reading .x and .y via GetFieldIC.
        let f = &mut p.functions[0];
        f.register_count = 16;
        f.descriptors = vec![
            Descriptor::Sequence(RegWindow { start: Reg(0), len: 0 }, None),
            Descriptor::Dict(vec![
                [Reg(6), Reg(0)],
                [Reg(7), Reg(0)],
                [Reg(8), Reg(0)],
                [Reg(9), Reg(0)],
                [Reg(10), Reg(0)],
                [Reg(11), Reg(0)],
                [Reg(12), Reg(0)],
                [Reg(13), Reg(0)],
                [Reg(4), Reg(1)], // "x": i
                [Reg(5), Reg(1)], // "y": i
            ]),
        ];
        f.code = vec![
            i(Opcode::LoadConst, 0, 0, 0),             // r0 = 0
            i(Opcode::LoadConst, 1, 0, 0),             // r1 = 0 (i)
            i(Opcode::LoadConst, 2, 1, 0),             // r2 = n_dicts
            i(Opcode::LoadConst, 3, 2, 0),             // r3 = rounds
            i(Opcode::LoadConst, 4, 3, 0),             // r4 = "x"
            i(Opcode::LoadConst, 5, 4, 0),             // r5 = "y"
            i(Opcode::LoadConst, 6, 5, 0),             // r6 = "a"
            i(Opcode::LoadConst, 7, 6, 0),             // r7 = "b"
            i(Opcode::LoadConst, 8, 7, 0),             // r8 = "c"
            i(Opcode::LoadConst, 9, 8, 0),             // r9 = "d"
            i(Opcode::LoadConst, 10, 9, 0),            // r10 = "e"
            i(Opcode::LoadConst, 11, 10, 0),           // r11 = "f"
            i(Opcode::LoadConst, 12, 11, 0),           // r12 = "g"
            i(Opcode::LoadConst, 13, 12, 0),           // r13 = "h"
            i(Opcode::MakeArray, 14, 0, 0),            // r14 = []
            // build loop (pc 15):
            i(Opcode::MakeDict, 15, 1, 0),             // r15 = { a..h, x: i, y: i }
            i(Opcode::ArrayPush, 14, 15, 0),           // arr.push(r15)
            i(Opcode::AddIntImm, 1, 1, 1),             // i += 1
            i(Opcode::BranchLt, 1, 15, 2),             // if i < n_dicts goto 15
            // outer loop (pc 19): r6 = round = 0, r7 = sum = 0
            i(Opcode::LoadConst, 6, 0, 0),             // r6 = 0 (round)
            i(Opcode::LoadConst, 7, 0, 0),             // r7 = 0 (sum)
            // round_start (pc 21):
            i(Opcode::LoadConst, 1, 0, 0),             // r1 = 0 (i)
            // inner_start (pc 22):
            i(Opcode::IndexGet, 15, 14, 1),            // r15 = arr[i]
            i(Opcode::GetFieldIC, 8, 15, sym_x.0),     // r8 = item.x
            i(Opcode::GetFieldIC, 9, 15, sym_y.0),     // r9 = item.y
            i(Opcode::Add, 7, 7, 8),                   // sum += r8
            i(Opcode::Add, 7, 7, 9),                   // sum += r9
            i(Opcode::AddIntImm, 1, 1, 1),             // i += 1
            i(Opcode::BranchLt, 1, 22, 2),             // if i < n_dicts goto 22
            i(Opcode::AddIntImm, 6, 6, 1),             // round += 1
            i(Opcode::BranchLt, 6, 21, 3),             // if round < rounds goto 21
            i(Opcode::Return, 7, 0, 0),
        ];
        let mut vm = load_vm(p);
        let t0 = Instant::now();
        let task = vm.start(fixtures::ENTRY, &[], OWNER, Context::Ordinary).unwrap();
        let res = run_to_completion(&mut vm, task, large_budget());
        let dt = t0.elapsed();
        let expected = rounds * 2 * (n_dicts * (n_dicts - 1) / 2);
        assert_eq!(vm.heap().as_int(res), Some(expected));
        println!("dict_poly_1000 (2M reads):    {:>8.2} ms", dt.as_secs_f64() * 1000.0);
    }

    // 5. Small allocations with active soft deadline (100,000 array allocs)
    {
        let iters: i64 = 100_000;
        let mut p = base_package();
        p.constants = vec![Const::Int(0), Const::Int(iters)];
        let f = &mut p.functions[0];
        f.register_count = 4;
        f.descriptors = vec![Descriptor::Sequence(
            RegWindow { start: Reg(0), len: 2 },
            None,
        )];
        f.code = vec![
            i(Opcode::LoadConst, 0, 0, 0),    // r0 = 0 (i)
            i(Opcode::LoadConst, 1, 1, 0),    // r1 = iters
            // loop (pc 2):
            i(Opcode::MakeArray, 2, 0, 0),    // r2 = [r0, r1]
            i(Opcode::AddIntImm, 0, 0, 1),    // i += 1
            i(Opcode::BranchLt, 0, 2, 1),     // if i < iters goto 2
            i(Opcode::Return, 0, 0, 0),
        ];
        let mut vm = load_vm(p);
        let mut now_calls = 0u64;
        let budget = SliceBudget {
            instructions: 100_000,
            work: 1_000_000,
            allocation_bytes: 64 * 1024 * 1024,
            deadline_ns: Some(u64::MAX),
        };
        let t0 = Instant::now();
        let task = vm.start(fixtures::ENTRY, &[], OWNER, Context::Ordinary).unwrap();
        let res = loop {
            match vm
                .run_slice(task, budget, || {
                    now_calls += 1;
                    0
                })
                .unwrap()
            {
                RunOutcome::BudgetYield(_) => {}
                RunOutcome::Returned(delivery) => {
                    let v = vm.delivery_value(delivery).unwrap();
                    vm.discard_delivery(delivery).unwrap();
                    break v;
                }
                RunOutcome::ResourceBlocked(_) => {
                    if vm.heap().phase() == GcPhase::Idle {
                        vm.begin_collection().unwrap();
                    }
                    while vm.heap().phase() != GcPhase::Idle {
                        vm.gc_step(GcBudget::default()).unwrap();
                    }
                }
                other => panic!("unexpected outcome: {other:?}"),
            }
        };
        let dt = t0.elapsed();
        assert_eq!(vm.heap().as_int(res), Some(iters));
        println!(
            "alloc_deadline (100k allocs): {:>8.2} ms  (now() calls: {now_calls})",
            dt.as_secs_f64() * 1000.0
        );
    }
}
