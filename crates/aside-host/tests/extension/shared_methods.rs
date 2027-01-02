//! Shared native methods use the ordinary binder and live receiver ownership.
use aside_compiler::{AnalysisOptions, analyze_module, semantic::*};
use aside_host::{CallContext, Error, NativeBinding, native, source::*};
use aside_vm::{
    GcBudget, GcPhase, HeapError, RootOwner, SessionEpoch, Value, bytecode as bc, executor::*,
};

#[native(symbol="sample::make",doc_result=named("sample::types::Base"))]
fn make(
    #[aside(default = 0)] kind: i64,
    #[aside(default = false)] shadow: bool,
    #[aside(default = false)] immutable: bool,
    #[aside(context)] context: &mut CallContext<'_, ()>,
) -> Result<Value, Error> {
    let heap = context.vm.heap_mut();
    let fields = heap.alloc_dict()?;
    if shadow {
        let key = heap.alloc_string("read")?;
        heap.dict_store(fields, 0, key, Value::int(17))?;
    }
    let host = if immutable {
        heap.alloc_immutable_host(fields, &[Value::int(40)])?
    } else {
        heap.alloc_host(fields, &[Value::int(40)], None)?
    };
    let ty = heap.host_type(match kind {
        1 => "sample::types::Inherited",
        2 => "sample::types::Child",
        _ => "sample::types::Base",
    })?;
    heap.set_host_type(host, ty)?;
    assert_eq!(
        heap.dict_len(fields)?,
        u32::from(shadow),
        "constructors store only their own fields"
    );
    Ok(host)
}

#[native(symbol = "sample::read")]
fn read(
    receiver: Value,
    #[aside(default = 0)] extra: i64,
    #[aside(context)] context: &mut CallContext<'_, ()>,
) -> Result<i64, Error> {
    context.vm.heap().host_fields(receiver)?;
    Ok(context
        .vm
        .heap()
        .host_payload(receiver, 0)?
        .as_int()
        .unwrap()
        + extra)
}

#[native(symbol = "sample::child_read")]
fn child_read(
    receiver: Value,
    #[aside(default = 0)] extra: i64,
    #[aside(context)] context: &mut CallContext<'_, ()>,
) -> Result<i64, Error> {
    read(receiver, extra, context).map(|value| value + 2)
}

#[native(symbol="sample::identity",doc_result=named("sample::types::Base"))]
fn identity(receiver: Value) -> Value {
    receiver
}

#[native(symbol="sample::retire",effects=bc::Effects::ALL)]
fn retire(
    receiver: Value,
    #[aside(context)] context: &mut CallContext<'_, ()>,
) -> Result<(), Error> {
    context.vm.heap_mut().retire_host(receiver)?;
    Ok(())
}

struct Fixture {
    program: bc::VerifiedProgram,
    init: bc::FunctionId,
    main: bc::FunctionId,
    bindings: Vec<NativeBinding>,
    support: bc::RuntimeSupport,
}
fn fixture(source: &str) -> Fixture {
    let bindings = vec![
        make::binding(),
        read::binding(),
        child_read::binding(),
        identity::binding(),
        retire::binding(),
    ];
    let contracts: Vec<_> = bindings
        .iter()
        .map(|binding| binding.contract.clone())
        .collect();
    let functions: Vec<_> = bindings
        .iter()
        .map(|binding| {
            let mut declaration = Declaration::native(&binding.contract, binding.documentation);
            declaration.symbol.signature = Some((binding.source_signature)(&binding.contract));
            declaration
        })
        .collect();
    let base = NamedType::new(
        "sample::types::Base",
        "A shared native receiver.",
        vec![
            Member::method(functions[1].clone().bound("read")),
            Member::method(functions[3].clone().bound("identity")),
        ],
    );
    let inherited =
        NamedType::new("sample::types::Inherited", "An inherited receiver.", vec![]).extends(&base);
    let child = NamedType::new(
        "sample::types::Child",
        "An overriding receiver.",
        vec![Member::method(functions[2].clone().bound("read"))],
    )
    .extends(&base);
    let types = vec![base, inherited, child];
    let api = Api {
        modules: vec![ModuleInterface {
            canonical_path: "sample::types".into(),
            version: "1".into(),
            exports: types.iter().map(NamedType::symbol).collect(),
        }],
        globals: functions
            .iter()
            .map(|declaration| declaration.symbol.clone())
            .collect(),
        types,
        functions,
        ..Default::default()
    };
    let registrations = api.registrations();
    let environment = api.environment();
    let module = analyze_module(
        source,
        &AnalysisOptions {
            hosts: environment.globals(),
            ..Default::default()
        },
        &mut environment.resolver(&Default::default()),
    )
    .unwrap()
    .into_module()
    .unwrap();
    let compiled = aside_host::lower(
        &module,
        &contracts,
        &api.functions,
        &registrations,
        &[],
        Default::default(),
    )
    .unwrap();
    let main = super::function(&compiled.program, "main");
    let support =
        aside_host::runtime_support(&compiled.program, &contracts, &registrations, &[]).unwrap();
    Fixture {
        program: compiled.program,
        init: compiled.entry,
        main,
        bindings,
        support,
    }
}

fn drive(vm: &mut Vm, task: TaskId, fixture: &Fixture, tiny: bool) -> Result<Value, FaultKind> {
    let mut budget = if tiny {
        SliceBudget {
            instructions: 1,
            work: 1,
            allocation_bytes: 0,
            deadline_ns: None,
        }
    } else {
        SliceBudget::default()
    };
    for _ in 0..100_000 {
        match vm.run_slice(task, budget, || 0).unwrap() {
            RunOutcome::BudgetYield(usage) => {
                budget.work = usage.required_work.max(1);
                budget.allocation_bytes = usage.required_allocation;
            }
            RunOutcome::HostCall(ticket) => {
                let result = fixture.bindings[ticket.native.index()].dispatch(&mut (), vm, ticket);
                if let Err(error) = result {
                    let kind = match error {
                        Error::Heap(HeapError::RetiredHost) => FaultKind::InvalidState,
                        other => panic!("unexpected fixture native error: {other}"),
                    };
                    vm.respond_language_error(ticket, kind, Value::NULL)
                        .unwrap();
                }
            }
            RunOutcome::Returned(delivery) => {
                let value = vm.delivery_value(delivery).unwrap();
                vm.discard_delivery(delivery).unwrap();
                return Ok(value);
            }
            RunOutcome::Fault(delivery) => {
                let kind = vm.delivery_fault(delivery).unwrap().unwrap().kind;
                vm.discard_delivery(delivery).unwrap();
                return Err(kind);
            }
            other => panic!("unexpected shared method outcome: {other:?}"),
        }
        if tiny {
            if vm.heap().phase() == GcPhase::Idle {
                vm.begin_collection().unwrap();
            }
            vm.gc_step(GcBudget {
                units: 1,
                ..Default::default()
            })
            .unwrap();
        }
    }
    panic!("shared method execution made no progress");
}

impl Fixture {
    fn initialize(&self, tiny: bool) -> Vm {
        let mut vm = Vm::load(
            self.program.clone(),
            self.support.clone(),
            VmLimits::default(),
            SessionEpoch(1),
        )
        .unwrap();
        let init = vm
            .start(self.init, &[], RootOwner(1), bc::Context::Init)
            .unwrap();
        drive(&mut vm, init, self, tiny).unwrap();
        vm
    }

    fn run(&self, tiny: bool) -> Result<Value, FaultKind> {
        let mut vm = self.initialize(tiny);
        let main = vm
            .start(self.main, &[], RootOwner(1), bc::Context::Ordinary)
            .unwrap();
        drive(&mut vm, main, self, tiny)
    }
}

#[test]
fn shared_methods_cover_dynamic_typed_inherited_and_frozen_receivers() {
    let fixture = fixture(
        r#"
    use sample::types::Base;
    fn erased(value){value}
    fn main(){
        let base:Base=make();
        if base.read(extra:2)!=42 || base.identity()!=base {throw "typed member";}
        let inherited=make(1);
        if inherited["r"+"ead"](extra:2)!=42 {throw "inherited dynamic method";}
        let child=erased(make(2));
        let kept=child["read"];
        if kept()!=42 || child.identity().read()!=42 {throw "bound override";}
        let frozen=make(2,immutable:true);
let read=frozen["read"];
if frozen.read()!=42 || read(extra:0)!=42 {throw "frozen receiver";}
let cleanup=base.identity;
retire(base);
if cleanup()!=base || base.identity()!=base || base["identity"]()!=base {throw "retired method receiver";}
        let shadow=erased(make(shadow:true));
        if shadow.read!=17 {throw "own field priority";}
        shadow.read=19;
        if shadow["read"]!=19 {throw "own field writes";}
        42
    }
"#,
    );
    for tiny in [false, true] {
        assert_eq!(fixture.run(tiny).unwrap().as_int(), Some(42));
    }
}

#[test]
fn missing_readonly_and_retired_methods_report_language_faults() {
    for (operation, expected) in [
        ("object.missing", FaultKind::MissingKey),
        ("object[\"missing\"]", FaultKind::MissingKey),
        ("object[0]", FaultKind::MissingKey),
        ("object.read(receiver:object)", FaultKind::DuplicateArgument),
        ("object.read=1;", FaultKind::ReadOnly),
        ("object[\"read\"]=1;", FaultKind::ReadOnly),
        ("object.missing=1;", FaultKind::MissingKey),
        (
            "let kept=object.read;retire(object);kept()",
            FaultKind::InvalidState,
        ),
        ("retire(object);object.read()", FaultKind::InvalidState),
        ("retire(object);object.missing", FaultKind::InvalidState),
        ("retire(object);object.read=1;", FaultKind::InvalidState),
    ] {
        let fixture = fixture(&format!(
            "fn erased(value){{value}} fn main(){{let object=erased(make());{operation}}}"
        ));
        assert_eq!(fixture.run(true).unwrap_err(), expected, "{operation}");
    }
}

#[test]
fn method_retry_charges_lookup_and_rejects_changed_fields() {
    let fixture = fixture("fn main(object){object.read}");
    let mut vm = fixture.initialize(false);
    for insert in [false, true] {
        let heap = vm.heap_mut();
        let fields = heap.alloc_dict().unwrap();
        let host = heap.alloc_host(fields, &[Value::int(40)], None).unwrap();
        let ty = heap.host_type("sample::types::Base").unwrap();
        heap.set_host_type(host, ty).unwrap();
        let task = vm
            .start(fixture.main, &[host], RootOwner(1), bc::Context::Ordinary)
            .unwrap();
        let blocked = SliceBudget {
            allocation_bytes: 0,
            ..Default::default()
        };
        let RunOutcome::BudgetYield(first) = vm.run_slice(task, blocked, || 0).unwrap() else {
            panic!("method binding requires storage");
        };
        assert!(first.required_allocation > 0);
        let short = SliceBudget {
            work: first.required_work - 1,
            ..Default::default()
        };
        let RunOutcome::BudgetYield(retry) = vm.run_slice(task, short, || 0).unwrap() else {
            panic!("insufficient work advanced the call");
        };
        assert_eq!(retry.instructions, 0);
        assert_eq!(retry.required_work, first.required_work);
        assert!(retry.work > 0 && retry.work < retry.required_work);
        if insert {
            let key = vm.heap_mut().alloc_string("read").unwrap();
            vm.heap_mut()
                .dict_store(fields, 0, key, Value::int(17))
                .unwrap();
        }
        match vm.run_slice(task, SliceBudget::default(), || 0).unwrap() {
            RunOutcome::Fault(d) if insert => {
                assert_eq!(
                    vm.delivery_fault(d).unwrap().unwrap().kind,
                    FaultKind::ConcurrentModification
                );
                vm.discard_delivery(d).unwrap();
            }
            RunOutcome::Returned(d) if !insert => {
                assert_eq!(
                    vm.heap().info(vm.delivery_value(d).unwrap()).unwrap().kind,
                    aside_vm::ObjectKind::BoundNative
                );
                vm.discard_delivery(d).unwrap();
            }
            other => panic!("unexpected result after shadowing={insert}: {other:?}"),
        }
    }
}

fn collect(vm: &mut Vm) {
    if vm.heap().phase() == GcPhase::Idle {
        vm.begin_collection().unwrap();
    }
    while vm.heap().phase() != GcPhase::Idle {
        vm.gc_step(GcBudget::default()).unwrap();
    }
}

#[test]
fn weak_method_bindings_reuse_live_values_without_resurrecting_gc_or_retired_receivers() {
    let fixture = fixture("fn main(){make().read()}");
    let mut vm = Vm::load(
        fixture.program,
        fixture.support,
        VmLimits::default(),
        SessionEpoch(1),
    )
    .unwrap();
    let heap = vm.heap_mut();
    let fields = heap.alloc_dict().unwrap();
    let host = heap.alloc_host(fields, &[Value::int(40)], None).unwrap();
    let ty = heap.host_type("sample::types::Base").unwrap();
    heap.set_host_type(host, ty).unwrap();
    let host_root = heap
        .add_root(RootOwner(7), aside_vm::RootKind::Host, host)
        .unwrap();
    let before = heap.stats();
    let first = vm.bind_host_method(host, "read").unwrap().unwrap();
    for _ in 0..512 {
        vm.bind_host_method(host, "read").unwrap().unwrap();
    }
    assert_eq!(vm.heap().stats().live_objects, before.live_objects + 1);

    vm.begin_collection().unwrap();
    while vm.heap().phase() == GcPhase::Mark {
        vm.gc_step(GcBudget {
            units: 1,
            ..Default::default()
        })
        .unwrap();
    }
    assert!(
        vm.heap().info(first).is_err(),
        "weak cache cannot mark a value"
    );
    let replacement = vm.bind_host_method(host, "read").unwrap().unwrap();
    assert!(
        !first.same_bits(replacement),
        "white callable must not revive"
    );
    let bound_root = vm
        .heap_mut()
        .add_root(RootOwner(7), aside_vm::RootKind::Host, replacement)
        .unwrap();
    collect(&mut vm);
    assert!(vm.heap().info(replacement).is_ok());
    vm.heap_mut().release_root(bound_root).unwrap();
    collect(&mut vm);
    assert!(vm.heap().info(replacement).is_err());
    vm.bind_host_method(host, "read").unwrap().unwrap();
    vm.heap_mut().retire_host(host).unwrap();
    assert!(matches!(
        vm.bind_host_method(host, "read"),
        Err(VmError::Heap(HeapError::RetiredHost))
    ));
    vm.heap_mut().release_root(host_root).unwrap();
    collect(&mut vm);
    assert!(vm.heap().info(host).is_err());
    for _ in 0..1024 {
        vm.heap_mut().alloc_dict().unwrap();
    }
    assert!(
        vm.heap().info(host).is_err(),
        "pooled generations stay distinct"
    );
}

#[test]
fn shared_method_tables_are_charged_once_and_add_no_per_object_graph() {
    let fixture = fixture("fn main(){42}");
    let growth = [true, false].map(|methods| {
        let mut support = fixture.support.clone();
        if !methods {
            for ty in &mut support.host_types {
                ty.methods.clear();
            }
        }
        let mut vm = Vm::load(
            fixture.program.clone(),
            support,
            VmLimits::default(),
            SessionEpoch(1),
        )
        .unwrap();
        let ty = vm.heap().host_type("sample::types::Base").unwrap();
        let initial = vm.heap().stats();
        for _ in 0..1000 {
            let heap = vm.heap_mut();
            let fields = heap.alloc_dict().unwrap();
            let object = heap.alloc_host(fields, &[], None).unwrap();
            heap.set_host_type(object, ty).unwrap();
            heap.add_root(RootOwner(1), aside_vm::RootKind::Host, object)
                .unwrap();
        }
        let final_stats = vm.heap().stats();
        assert_eq!(
            final_stats.live_objects - initial.live_objects,
            2000,
            "one fields dictionary and one host per object"
        );
        (
            initial.charged_bytes,
            final_stats.charged_bytes - initial.charged_bytes,
        )
    });
    assert!(
        growth[0].0 > growth[1].0,
        "the shared method table is included in the heap ledger"
    );
    assert_eq!(
        growth[0].1, growth[1].1,
        "object storage growth does not depend on registered methods"
    );
}

#[test]
fn direct_method_calls_release_receivers_and_bindings() {
    let fixture = fixture("fn main(){let object=make(2);for i in 0..10000{object.read();}42}");
    let mut vm = fixture.initialize(false);
    let mut retained = None;
    for _ in 0..2 {
        let task = vm
            .start(fixture.main, &[], RootOwner(1), bc::Context::Ordinary)
            .unwrap();
        assert_eq!(
            drive(&mut vm, task, &fixture, false).unwrap().as_int(),
            Some(42)
        );
        collect(&mut vm);
        let stats = vm.heap().stats();
        let live = (stats.live_objects, stats.payload_bytes);
        if let Some(previous) = retained {
            assert_eq!(live, previous, "method calls retained objects or payloads");
        }
        retained = Some(live);
    }
}

#[test]
fn method_admission_checks_native_identity_and_receiver() {
    let fixture = fixture("fn main(){42}");
    for mutation in 0..4 {
        let mut support = fixture.support.clone();
        let method = &mut support.host_types[0].methods[0];
        match mutation {
            0 => method.abi_version += 1,
            1 => method.native = "sample::make".into(), // Its first parameter is an int with a default.
            2 => method.name = "not_in_the_package".into(),
            _ => {
                let method = method.clone();
                support.host_types[0].methods.push(method);
            }
        }
        assert!(
            Vm::load(
                fixture.program.clone(),
                support,
                VmLimits::default(),
                SessionEpoch(1)
            )
            .is_err(),
            "mutation={mutation}"
        );
    }
    // Broad host registries may accompany a package that links no methods.
    let minimal = bc::verify(
        bc::BytecodePackage::<Vec<bc::Instruction>>::default(),
        bc::Limits::default(),
    )
    .unwrap();
    Vm::load(
        minimal,
        bc::RuntimeSupport {
            host_types: fixture.support.host_types,
            ..Default::default()
        },
        VmLimits::default(),
        SessionEpoch(1),
    )
    .unwrap();
}

#[test]
fn host_member_hints_track_structure_version_proposed_values_and_retired_faults() {
    let fixture = fixture("fn main(object){object.a}");
    let mut vm = fixture.initialize(false);
    let fields = vm.heap_mut().alloc_dict().unwrap();
    let key_a = vm.heap_mut().alloc_string("a").unwrap();
    let key_b = vm.heap_mut().alloc_string("b").unwrap();
    vm.heap_mut()
        .dict_store(fields, 0, key_a, Value::int(10))
        .unwrap();
    vm.heap_mut()
        .dict_store(fields, 1, key_b, Value::int(20))
        .unwrap();
    let host = vm
        .heap_mut()
        .alloc_host(fields, &[Value::int(40)], None)
        .unwrap();
    let ty = vm.heap().host_type("sample::types::Base").unwrap();
    vm.heap_mut().set_host_type(host, ty).unwrap();
    vm.heap_mut().observe_host_properties(host, 2, 0).unwrap();
    let root = vm
        .heap_mut()
        .add_root(RootOwner(1), aside_vm::RootKind::Host, host)
        .unwrap();

    // First read populates MemberHints; second read hits the cached slot.
    for _ in 0..2 {
        let task = vm
            .start(fixture.main, &[host], RootOwner(1), bc::Context::Ordinary)
            .unwrap();
        assert_eq!(
            drive(&mut vm, task, &fixture, false).unwrap().as_int(),
            Some(10)
        );
    }

    // Updating host property value via write_host_property must be visible on a MemberHints hit.
    let prop_a = aside_vm::PropertyId { host, field: 0 };
    vm.heap_mut()
        .write_host_property(prop_a, Value::int(77), true)
        .unwrap();
    let task = vm
        .start(fixture.main, &[host], RootOwner(1), bc::Context::Ordinary)
        .unwrap();
    assert_eq!(
        drive(&mut vm, task, &fixture, false).unwrap().as_int(),
        Some(77)
    );

    // Mutate dict structure (clear fields -> structure_version changes): cached hint must invalidate.
    vm.heap_mut().clear_collection(fields).unwrap();
    let task = vm
        .start(fixture.main, &[host], RootOwner(1), bc::Context::Ordinary)
        .unwrap();
    assert_eq!(
        drive(&mut vm, task, &fixture, false).err(),
        Some(FaultKind::MissingKey)
    );

    // Re-insert `b` first and `a` at a different slot (slot 1): MemberHints must resolve the updated slot.
    vm.heap_mut()
        .dict_store(fields, 0, key_b, Value::int(20))
        .unwrap();
    vm.heap_mut()
        .dict_store(fields, 1, key_a, Value::int(99))
        .unwrap();
    let task = vm
        .start(fixture.main, &[host], RootOwner(1), bc::Context::Ordinary)
        .unwrap();
    assert_eq!(
        drive(&mut vm, task, &fixture, false).unwrap().as_int(),
        Some(99)
    );

    // Retired host must fault with InvalidState even on a cached MemberHints site.
    vm.heap_mut().retire_host(host).unwrap();
    let task = vm
        .start(fixture.main, &[host], RootOwner(1), bc::Context::Ordinary)
        .unwrap();
    assert_eq!(
        drive(&mut vm, task, &fixture, false).err(),
        Some(FaultKind::InvalidState)
    );
    vm.heap_mut().release_root(root).unwrap();
}

#[test]
fn direct_host_method_calls_avoid_binding_cache_thrash_above_256_receivers() {
    let fixture = fixture(
        r#"
        fn setup(){
            let items = [];
            for i in 0..300 {
                items.append(make(0));
            }
            items
        }
        fn run(items){
            let mut total = 0;
            for round in 0..2 {
                for i in 0..300 {
                    let h = items[i];
                    total = total + h.read(1);
                    let same = h.identity();
                    total = total + same.read(0);
                }
            }
            total
        }
        fn escaped(items){
            let f = items[0].read;
            f(2)
        }
        fn main(){42}
        "#,
    );
    let mut vm = fixture.initialize(false);
    let setup = super::function(vm.program(), "setup");
    let run = super::function(vm.program(), "run");
    let escaped = super::function(vm.program(), "escaped");

    let task = vm
        .start(setup, &[], RootOwner(1), bc::Context::Ordinary)
        .unwrap();
    let items = drive(&mut vm, task, &fixture, false).unwrap();
    let root = vm
        .heap_mut()
        .add_root(RootOwner(1), aside_vm::RootKind::Host, items)
        .unwrap();

    let stats_before = vm.stats();
    let heap_before = vm.heap().stats();
    let task = vm
        .start(run, &[items], RootOwner(1), bc::Context::Ordinary)
        .unwrap();
    let total = drive(&mut vm, task, &fixture, false).unwrap();
    assert_eq!(total.as_int(), Some(2 * 300 * (41 + 40)));

    let stats_after = vm.stats();
    let heap_after = vm.heap().stats();
    assert_eq!(
        stats_after.native_binding_misses, stats_before.native_binding_misses,
        "direct host method calls must not allocate BoundNative via MethodBindings"
    );
    assert_eq!(
        stats_after.native_binding_hits, stats_before.native_binding_hits,
        "direct host method calls must bypass MethodBindings"
    );
    assert_eq!(
        heap_after.live_objects, heap_before.live_objects,
        "direct host method calls across 300 receivers must allocate zero heap objects"
    );

    // Escaping method value still binds via MethodBindings and works correctly.
    let task = vm
        .start(escaped, &[items], RootOwner(1), bc::Context::Ordinary)
        .unwrap();
    assert_eq!(
        drive(&mut vm, task, &fixture, false).unwrap().as_int(),
        Some(42)
    );
    assert!(vm.stats().native_binding_misses > stats_after.native_binding_misses);
    vm.heap_mut().release_root(root).unwrap();
}
