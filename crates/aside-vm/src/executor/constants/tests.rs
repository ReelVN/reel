use super::*;
use crate::executor::review_tests::{collect, gc};

fn package(constants: Vec<Const>, selected: usize) -> BytecodePackage {
    let mut package = fixtures::helper_native();
    package.natives.clear();
    package.capabilities.clear();
    package.signatures.truncate(1);
    package.signatures[0].parameters.clear();
    package.signatures[0].return_type = TypeId(0);
    package.functions.truncate(1);
    package.constants = constants;
    let function = &mut package.functions[0];
    function.signature = SignatureId(0);
    function.register_count = 1;
    function.descriptors.clear();
    function.source_map.clear();
    function.code = vec![
        Instruction::new(Opcode::LoadConst, 0, selected as u32, 0),
        Instruction::new(Opcode::Return, 0, 0, 0),
    ];
    package
}

fn tick(vm: &mut Vm, task: TaskId) -> RunOutcome {
    let result = vm
        .run_slice(
            task,
            SliceBudget {
                instructions: 1,
                work: vm.last_usage.required_work.max(8),
                allocation_bytes: vm.last_usage.required_allocation.max(VALUE_CHUNK_BYTES),
                ..SliceBudget::default()
            },
            || 0,
        )
        .unwrap();
    gc(vm);
    result
}

fn finish(vm: &mut Vm, task: TaskId) -> DeliveryId {
    for _ in 0..20_000 {
        match tick(vm, task) {
            RunOutcome::Returned(delivery) => return delivery,
            RunOutcome::BudgetYield(_) => (),
            result => panic!("{result:?}"),
        }
    }
    panic!("constant construction did not finish")
}

fn external(package: &mut BytecodePackage) -> TextPool {
    let bytes = externalize_text(package).unwrap();
    TextPool::new(package.text_pool.unwrap(), move |at, out| {
        Ok(bytes[at as usize..][..out].to_vec())
    })
}

#[test]
fn text_read_retries_across_a_page_and_the_value_outlives_eviction_until_gc() {
    use std::sync::{
        Arc,
        atomic::{AtomicUsize, Ordering},
    };
    let page = 32 * 1024;
    let mut package = package(
        vec![
            Const::Utf8("a".repeat(page - 1).into()),
            Const::Utf8("😀正文".into()),
            Const::Utf8("x".repeat(page * 6).into()),
        ],
        1,
    );
    let bytes = externalize_text(&mut package).unwrap();
    let reads = Arc::new(AtomicUsize::new(0));
    let count = reads.clone();
    let pool = TextPool::new(package.text_pool.unwrap(), move |at, out| {
        if count.fetch_add(1, Ordering::Relaxed) == 1 {
            return Err(std::io::ErrorKind::WouldBlock.into());
        }
        assert!(out <= 32 * 1024);
        Ok(bytes[at as usize..][..out].to_vec())
    });
    let program = verify(package, Limits::default())
        .unwrap()
        .bind_text_pool(pool.clone())
        .unwrap();
    let mut vm = Vm::load(
        program,
        RuntimeSupport::default(),
        VmLimits::default(),
        SessionEpoch(1),
    )
    .unwrap();
    assert_eq!(reads.load(Ordering::Relaxed), 0);
    let task = vm
        .start(FunctionId(0), &[], RootOwner(1), Context::Ordinary)
        .unwrap();
    loop {
        match tick(&mut vm, task) {
            RunOutcome::BudgetYield(_) => continue,
            RunOutcome::ResourceBlocked(b) if b.resource == BlockedResource::Program => break,
            other => panic!("{other:?}"),
        }
    }
    assert_eq!(vm.last_usage.instructions, 0);
    assert_eq!(reads.load(Ordering::Relaxed), 2);
    let delivery = finish(&mut vm, task);
    assert_eq!(reads.load(Ordering::Relaxed), 3);
    let value = vm.delivery_value(delivery).unwrap();
    for i in 2..7 {
        assert_eq!(pool.text((i * page) as u32, 1).unwrap(), "x");
    }
    assert_eq!(vm.heap.byte_segment(value, 0).unwrap(), "😀正文".as_bytes());
    assert_eq!(vm.heap.stats().payload_bytes, "😀正文".len() as u64);
    vm.discard_delivery(delivery).unwrap();
    collect(&mut vm);
    assert_eq!(vm.heap.stats().payload_bytes, 0);
}

#[test]
fn text_checks_identity_at_bind_and_encoding_on_read() {
    let long = "😀".repeat(32 * 1024);
    let mut package = package(vec![Const::Utf8(long.clone().into())], 0);
    let pool = external(&mut package);
    assert_eq!(pool.text(0, long.len() as u32).unwrap(), long);
    let broken = TextPool::new(package.text_pool.unwrap(), |_, _| {
        Err(std::io::ErrorKind::UnexpectedEof.into())
    });
    assert_eq!(
        broken.text(0, 1).unwrap_err().kind(),
        std::io::ErrorKind::UnexpectedEof
    );
    let program = verify(package.clone(), Limits::default()).unwrap();
    let mut wrong = package.text_pool.unwrap();
    wrong.digest[0] ^= 1;
    assert!(
        program
            .clone()
            .bind_text_pool(TextPool::new(wrong, |_, _| unreachable!()))
            .is_err()
    );
    assert!(program.require_text_pool().is_err());
    assert!(program.bind_text_pool(pool.clone()).is_ok());
    assert_eq!(
        pool.text(1, 2).unwrap_err().kind(),
        std::io::ErrorKind::InvalidData
    );
    package.constants[0] = Const::Text {
        offset: u32::MAX,
        len: 2,
    };
    assert_eq!(
        verify(package, Limits::default()).unwrap_err().kind,
        ErrorKind::Index
    );
}

fn default_package(constants: Vec<Const>, selected: usize) -> (BytecodePackage, RuntimeSupport) {
    let mut package = package(constants, selected);
    let signature = &mut package.signatures[0];
    signature.parameters = vec![Parameter {
        name: SymbolId(4),
        ty: TypeId(0),
        mutable: false,
        default: Some(ParameterDefault::Constant(ConstId(selected as u32))),
    }];
    let function = &mut package.functions[0];
    let mut registered = RuntimeSupport::default();
    function.kind = FunctionKind::Native(NativeId(0));
    function.name = SymbolId(3);
    function.register_count = 0;
    function.code.clear();
    package.natives = vec![NativeDef {
        symbol: SymbolId(3),
        signature: SignatureId(0),
        abi_version: 1,
        capabilities: vec![],
    }];
    registered.natives = vec![NativeSupport {
        read_only_leaf: None,
        symbol: "host::echo".into(),
        abi_version: 1,
        signature: package.signatures[0].clone(),
        required_capabilities: vec![],
    }];
    (package, registered)
}

fn finish_default(vm: &mut Vm, task: TaskId) -> DeliveryId {
    for _ in 0..20000 {
        match tick(vm, task) {
            RunOutcome::Returned(delivery) => return delivery,
            RunOutcome::BudgetYield(_) => {}
            RunOutcome::HostCall(ticket) => {
                let value = vm.host_arguments(ticket).unwrap()[0];
                vm.respond(ticket, HostResponse::Ready(value)).unwrap();
            }
            other => panic!("default construction: {other:?}"),
        }
    }
    panic!("default constant did not settle")
}

fn assert_default_tuple_dag(vm: &Vm, mut value: Value) {
    for _ in 0..60 {
        let info = vm.heap.info(value).unwrap();
        assert_eq!(info.kind, ObjectKind::Tuple);
        assert_eq!(info.len, 2);
        let first = vm.heap.get_field(value, 0).unwrap();
        assert!(
            first.same_bits(vm.heap.get_field(value, 1).unwrap()),
            "the live constant cache shares DAG children"
        );
        value = first;
    }
    assert_eq!(vm.heap.info(value).unwrap().kind, ObjectKind::String);
    assert_eq!(
        vm.heap.byte_segment(value, 0).unwrap(),
        "共用immutable😀".as_bytes()
    );
    assert!(vm.heap.stats().live_objects < 128);
}

#[test]
fn default_tuple_materialization_shares_the_cursor_through_asb_gc_and_cancel() {
    let mut constants = vec![Const::Utf8("共用immutable😀".into())];
    for id in 0..60 {
        constants.push(Const::Tuple(vec![ConstId(id), ConstId(id)].into()));
    }
    let (mut package, support) = default_package(constants, 60);
    let text = externalize_text(&mut package).unwrap();
    let pending = std::sync::atomic::AtomicBool::new(true);
    let pool = TextPool::new(package.text_pool.unwrap(), move |at, n| {
        if pending.swap(false, std::sync::atomic::Ordering::Relaxed) {
            return Err(std::io::ErrorKind::WouldBlock.into());
        }
        Ok(text[at as usize..][..n].to_vec())
    });
    let bytes = encode(&package, Limits::default()).unwrap();
    let program = VerifiedProgram::decode(&bytes, Limits::default())
        .unwrap()
        .bind_text_pool(pool)
        .unwrap();
    let mut live = Vm::load(
        program.clone(),
        support.clone(),
        VmLimits::default(),
        SessionEpoch(1),
    )
    .unwrap();
    let task = live
        .start(FunctionId(0), &[], RootOwner(1), Context::Ordinary)
        .unwrap();
    let blocked = live.run_slice(task, SliceBudget::default(), || 0).unwrap();
    assert!(
        matches!(blocked,RunOutcome::ResourceBlocked(b) if b.resource==BlockedResource::Program)
    );
    collect(&mut live);
    let delivery = finish_default(&mut live, task);
    assert_default_tuple_dag(&live, live.delivery_value(delivery).unwrap());
    live.discard_delivery(delivery).unwrap();
    collect(&mut live);
    // A direct entry does not need a rooted first-class function value.
    assert_eq!(live.heap.stats().live_objects, 0);
    let mut vm = Vm::load(
        program.clone(),
        support.clone(),
        VmLimits::default(),
        SessionEpoch(1),
    )
    .unwrap();
    let task = vm
        .start(FunctionId(0), &[], RootOwner(1), Context::Ordinary)
        .unwrap();
    let paused = |vm: &Vm| {
        matches!(vm.active.frames.data.last(), Some(Frame::Native(n))
        if matches!(n.action, NativeAction::Arguments(CallArguments {
            literal: Some(ConstantWork { id: ConstId(20), index: 1, .. }), ..
        })))
    };
    for _ in 0..2000 {
        if paused(&vm) {
            break;
        }
        assert!(matches!(tick(&mut vm, task), RunOutcome::BudgetYield(_)));
    }
    assert!(paused(&vm));
    vm.cancel_task(task).unwrap();
    loop {
        match vm.run_slice(task, SliceBudget::default(), || 0) {
            Err(VmError::Idle) => break,
            Ok(RunOutcome::BudgetYield(_)) => {}
            other => panic!("{other:?}"),
        }
    }
    collect(&mut vm);
    assert_eq!(vm.heap.stats().live_objects, 0);
}
