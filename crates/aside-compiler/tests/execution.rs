//! Source -> analysis -> B02 round trip -> real VM acceptance.
use aside_vm::{RootOwner, SessionEpoch, Value, bytecode as bc, executor::*};
use support::*;

#[path = "execution/binding_reads.rs"]
mod binding_reads;
#[path = "execution/control_regressions.rs"]
mod control_regressions;
#[path = "execution/discard.rs"]
mod discard;
#[path = "execution/generators.rs"]
mod generators;
#[path = "execution/host_awaitables.rs"]
mod host_awaitables;
#[path = "execution/numeric_match.rs"]
mod numeric_match;
#[path = "execution/optional_records.rs"]
mod optional_records;
#[path = "execution/sorting.rs"]
mod sorting;
#[path = "execution/source_contracts.rs"]
mod source_contracts;
#[path = "execution/support.rs"]
mod support;
#[path = "execution/text_match.rs"]
mod text_match;
#[path = "execution/type_regressions.rs"]
mod type_regressions;
#[path = "execution/typed_arrays.rs"]
mod typed_arrays;

#[test]
fn paged_tasks_retry_io_pin_frames_and_reject_a_damaged_reload() {
    use std::sync::{
        Arc,
        atomic::{AtomicUsize, Ordering::Relaxed},
    };
    let mut source =
        String::from("fn parked() { let mut x = 1; try { x += 3; } finally { x += 4; } x }\n");
    for i in 0..64 {
        source.push_str(&format!("fn leaf{i}() {{ {i} }}\n"));
    }
    let compiled = compile_source(&source);
    let id = |name: &str| function_id(compiled.program.package(), name);
    let limits = bc::Limits::default();
    let encoded = compiled.program.encode(limits).unwrap();
    let bytes = encoded.as_bytes().to_vec();
    let reads = Arc::new(AtomicUsize::new(0));
    let counter = reads.clone();
    let program = bc::VerifiedProgram::decode_directory(
        encoded.directory(),
        bytes.len(),
        limits,
        move |at, len| {
            let mut body = bytes[at as usize..][..len].to_vec();
            match counter.fetch_add(1, Relaxed) {
                0 => return Err(std::io::ErrorKind::WouldBlock.into()),
                usize::MAX => body[0] ^= 1,
                _ => (),
            }
            Ok(body)
        },
    )
    .unwrap();
    let mut vm = Vm::load(
        program,
        bc::RuntimeSupport::default(),
        VmLimits {
            function_cache_bytes: 4096,
            ..Default::default()
        },
        SessionEpoch(1),
    )
    .unwrap();
    let start = |vm: &mut Vm, name: &str| {
        vm.start(id(name), &[], RootOwner(1), bc::Context::Ordinary)
            .unwrap()
    };
    let parked = start(&mut vm, "parked");
    assert_eq!(reads.load(Relaxed), 0);
    assert!(
        matches!(run_to_outcome(&mut vm, parked, false), RunOutcome::ResourceBlocked(b) if b.resource == BlockedResource::Program)
    );
    assert!(matches!(
        vm.run_slice(parked, tiny_budget(), || 0).unwrap(),
        RunOutcome::BudgetYield(_)
    ));
    for i in 0..64 {
        let task = start(&mut vm, &format!("leaf{i}"));
        assert_eq!(finish(&mut vm, task, false).as_int(), Some(i));
    }
    let stats = vm.stats();
    assert!(stats.function_evictions > 0 && stats.function_cache_bytes <= 4096);
    reads.store(usize::MAX, Relaxed);
    assert_eq!(finish(&mut vm, parked, true).as_int(), Some(8));
    let evicted = start(&mut vm, "leaf0");
    assert!(matches!(
        vm.run_slice(evicted, SliceBudget::default(), || 0),
        Err(VmError::Format(_))
    ));
}

#[test]
fn task_switches_during_incremental_gc_preserve_both_argument_stacks() {
    let compiled = compile_source("fn hold(x) { x[0] }");
    let hold = function_id(compiled.program.package(), "hold");
    let mut vm = load_initialized(compiled.program, compiled.entry, false);
    let tasks = [11, 22].map(|n| {
        let array = vm.heap_mut().alloc_array(&[Value::int(n)]).unwrap();
        vm.start(hold, &[array], RootOwner(n as u64), bc::Context::Ordinary)
            .unwrap()
    });
    let expired = SliceBudget {
        deadline_ns: Some(0),
        ..Default::default()
    };
    vm.begin_collection().unwrap();
    for task in tasks.into_iter().cycle() {
        // Select the task without running its body or adding any other roots.
        assert!(matches!(
            vm.run_slice(task, expired, || 0).unwrap(),
            RunOutcome::BudgetYield(_)
        ));
        collect_step(&mut vm);
        if vm.heap().phase() == aside_vm::GcPhase::Idle {
            break;
        }
    }
    for (task, n) in tasks.into_iter().zip([11, 22]) {
        assert_eq!(finish(&mut vm, task, false).as_int(), Some(n));
    }
}

#[test]
fn value_contracts_run_through_bytecode_and_mutable_aliases() {
    let source = r#"
        fn dynamic(value: any) -> any { value }
        fn view(value: any) -> {node: int, caption: "back" | "title"} { value }
        fn menu(value: any) -> "back" | "title" { value }
        fn main() -> int {
            let raw = dynamic({caption: "back", node: 7});
            let result = view(raw);
            if !(result is {caption:"back", node:int}) || result.caption.byte_len() != 4 {
                throw "structural lookup";
            }
            let mut rejected = 0;
            try { let _ = view(dynamic({node: 7, caption:"bad"})); } catch e { rejected += 1; }
            try { let _ = view(dynamic({node: 7, caption:"back", extra:0})); } catch e { rejected += 1; }
            try { let _ = menu(dynamic("bad")); } catch e { rejected += 1; }
            try { result.node = dynamic("wrong"); } catch e { rejected += 1; }
            if result.node != 7 { throw "invalid field write published"; }
            raw.node = "wrong";
            try { let _ = result.node; } catch e { rejected += 1; }
            result.node = 37;
            let {node} = result;
            if !(("ti" + "tle") is "title") || !("" is "") || !("a\0" is "a\0") || (dynamic(7) is "7") {
                throw "string literal type";
            }
            node + rejected
        }
    "#;
    let compiled = compile_source(source);
    let package = compiled.program.package();
    let entry = function_id(package, "main");
    let bytes = bc::encode(package, bc::Limits::default()).unwrap();
    let mut release = package.clone();
    let pool = bc::externalize_text(&mut release).unwrap();
    let pool = bc::TextPool::new(release.text_pool.unwrap(), move |pos, len| {
        Ok(pool[pos as usize..][..len].to_vec())
    });
    let release = bc::encode(&release, bc::Limits::default()).unwrap();
    for program in [
        compiled.program,
        bc::VerifiedProgram::decode(&bytes, bc::Limits::default()).unwrap(),
        bc::VerifiedProgram::decode(&release, bc::Limits::default())
            .unwrap()
            .bind_text_pool(pool)
            .unwrap(),
    ] {
        let mut vm = load_initialized(program, compiled.entry, false);
        let task = vm
            .start(entry, &[], RootOwner(1), bc::Context::Ordinary)
            .unwrap();
        assert_eq!(finish(&mut vm, task, true).as_int(), Some(42));
    }
}

#[test]
fn editor_builtin_annotations_lower_and_roundtrip() {
    let mut source = String::new();
    for (i, name) in aside_compiler::semantic::BUILTIN_TYPE_NAMES
        .iter()
        .enumerate()
    {
        source.push_str(&format!("fn keep{i}(v: {name}) -> {name} {{ v }}\n"));
    }
    source.push_str("fn main() -> bool { let r: range = 1..3; r is range }");
    let compiled = compile_source(&source);
    let bytes = bc::encode(compiled.program.package(), bc::Limits::default()).unwrap();
    let program = bc::VerifiedProgram::decode(&bytes, bc::Limits::default()).unwrap();
    let entry = function_id(program.package(), "main");
    let mut vm = load_initialized(program, compiled.entry, false);
    let task = vm
        .start(entry, &[], RootOwner(1), bc::Context::Ordinary)
        .unwrap();
    assert_eq!(finish(&mut vm, task, true).as_bool(), Some(true));
}

#[test]
fn bytes_annotations_check_real_values_and_survive_bytecode() {
    let source = r#"
        fn keep(value: bytes) -> bytes { value }
        fn invalid(value: any) -> bytes { value }
        fn main(value: bytes) -> int {
            let retained: bytes|null = keep(value);
            if !(retained is bytes) || retained is string { throw "byte kind"; }
            let wrong: any = "bytes";
            let mut rejected = 0;
            try { keep(wrong); } catch error { rejected += 1; }
            try { invalid(wrong); } catch error { rejected += 1; }
            40 + rejected
        }
    "#;
    let compiled = compile_source(source);
    let package = compiled.program.package();
    assert!(
        package
            .types
            .contains(&bc::TypeDef::Builtin(bc::BuiltinType::Bytes))
    );
    let entry = function_id(package, "main");
    let bytes = bc::encode(package, bc::Limits::default()).unwrap();
    for serialized in [false, true] {
        let program = if serialized {
            bc::VerifiedProgram::decode(&bytes, bc::Limits::default()).unwrap()
        } else {
            compiled.program.clone()
        };
        let mut vm = load_initialized(program, compiled.entry, false);
        let value = vm.heap_mut().alloc_bytes(b"PNG").unwrap();
        let task = vm
            .start(entry, &[value], RootOwner(1), bc::Context::Ordinary)
            .unwrap();
        assert_eq!(
            finish(&mut vm, task, true).as_int(),
            Some(42),
            "serialized={serialized}"
        );
    }
}

#[test]
fn large_dictionaries_keep_key_types_spread_order_and_bounded_registers() {
    use std::fmt::Write;
    let mut source =
        String::from("fn inc(n) { n+1 } fn edit(d) { d[5] = 100; 1 } fn main() { let names = {");
    for n in 0..500 {
        write!(source, r#"["k{n}"]:{n},"#).unwrap();
    }
    source.push_str(
        r#"}; let mixed = {[1]:4, ["1"]:5, [1]:6, [9223372036854775807]:7};
        let extra = {[5]:-1,[99]:-2}; let numbers = {"#,
    );
    for n in 0..200 {
        if n == 50 {
            source.push_str("...extra, [500]:edit(extra),");
        }
        write!(source, "[{n}]:{n},").unwrap();
    }
    source.push_str("}; let coords = {");
    for n in 0..140 {
        write!(source, "[({n},0)]:{n},").unwrap();
    }
    source.push_str("}; let methods = {");
    for n in 0..300 {
        write!(source, "fn{n}:inc,").unwrap();
    }
    source.push_str(
        r#"}; if numbers[5] != -1 || numbers[99] != 99 || mixed.len() != 3 { throw 9; }
        if coords[(139,0)] != 139 || extra[5] != 100 || numbers.keys()[50] != 99 { throw 11; }
        methods.fn299(names.k499) + mixed[1] + mixed["1"] + mixed[9223372036854775807] }"#,
    );
    with_source_vm(&source, |vm, entry, tiny| {
        let f = &vm.program().package().functions[entry.index()];
        assert!(f.register_count <= 32);
        if !vm.program().is_paged() {
            assert!(
                f.descriptors.iter().any(
                    |d| matches!(d, bc::Descriptor::Literal { keys, .. } if keys.len() == 500)
                )
            );
        } else {
            assert!(f.descriptors.is_empty() && f.code.is_empty());
        }
        let task = vm
            .start(entry, &[], RootOwner(1), bc::Context::Ordinary)
            .unwrap();
        assert_eq!(finish(vm, task, tiny).as_int(), Some(518));
    });
}

#[test]
fn dict_remove_preserves_order_results_and_key_contracts_with_gc() {
    let source = r#"fn main() {
        let item={n:42};
        let mapping={first:1, middle:item, last:null, [(2,"key")]:9};
        let alias=mapping;
        let remove=mapping.remove;
        if remove(key:"middle")!=item || alias.has_own("middle") {throw "returned identity";}
        let keys=mapping.keys(); let values=mapping.values(); let entries=mapping.entries();
        if keys.len()!=3 || keys[0]!="first" || keys[1]!="last" || keys[2]!=(2,"key")
            || values[1]!=null || entries[2]!=((2,"key"),9) {throw "retained insertion order";}
        if mapping.get("middle",default:8)!=8 || mapping.get("last",default:8)!=null {throw "lookup defaults";}
        if mapping.remove((2.0,"key"))!=9 {throw "structural key equality";}
        let mut missing=false;
        try {mapping.remove("absent");} catch error {missing=true;}
        if !missing || mapping.len()!=2 {throw "missing key";}
        let mut invalid=false;
        try {mapping.remove([]);} catch error {invalid=true;}
        if !invalid || mapping.len()!=2 {throw "invalid key";}
        mapping.middle=item;
        if mapping.keys()[2]!="middle" {throw "reinsertion order";}
        if mapping.remove("first")!=1 {throw "first removal";}
        if mapping.remove("last")!=null || mapping.remove("middle").n!=42 || mapping.len()!=0 {throw "last removal";}
        42
    }"#;
    assert_source_result(source, 42);
}
