pub mod support;
use aside_host::aside_vm::{RootOwner, bytecode as bc, executor::*};
use stats_alloc::{INSTRUMENTED_SYSTEM, Region, StatsAlloc};
use std::{alloc::System, time::Instant};
use support::{Dispatch, ProgramFormat::Asb, Script, function_id};

#[global_allocator]
static GLOBAL: &StatsAlloc<System> = &INSTRUMENTED_SYSTEM;

fn drive(vm: &mut Vm, library: &aside_std::StandardLibrary, task: TaskId) -> DeliveryId {
    loop {
        match vm.run_slice(task, SliceBudget::default(), || 0).unwrap() {
            RunOutcome::HostCall(ticket) => {
                library.dispatch(vm, ticket, 64).unwrap().unwrap();
            }
            RunOutcome::BudgetYield(_) => {}
            RunOutcome::Returned(id) => return id,
            other => panic!("library execution: {other:?}"),
        }
    }
}

#[test]
fn independent_curves_construct_and_sample_without_native_allocations() {
    for count in [4, 33, 128, 4096] {
        let source = format!(
            r#"
        use std::math::curve;
        fn main() {{
            let keys=[];
            for i in 0..{count} {{keys.append({{time:i,value:i*2}});}}
            curve(keys)
        }}
        fn samples(value) {{
            let mut sum=0.0;
            for i in 0..1000 {{sum+=value.sample(i%{count});}}
            sum
        }}"#
        );
        let script = Script::compile(&source);
        for dispatch in [Dispatch::Host, Dispatch::ReadOnlyLeaves] {
            measure(&script, count, dispatch);
        }
    }
}

fn measure(script: &Script, count: u32, dispatch: Dispatch) {
    let (mut vm, library) = script.load(Asb, dispatch, VmLimits::default());
    let main = function_id(vm.program(), "main");
    let samples = function_id(vm.program(), "samples");
    let init = vm
        .start(script.initializer, &[], RootOwner(1), bc::Context::Ordinary)
        .unwrap();
    let delivery = drive(&mut vm, &library, init);
    vm.discard_delivery(delivery).unwrap();
    let main = vm
        .start(main, &[], RootOwner(1), bc::Context::Ordinary)
        .unwrap();
    let mut construction = stats_alloc::Stats::default();
    let construction_budget = 64;
    let mut construction_calls = 0;
    let mut construction_work = 0;
    let mut construction_ns = 0;
    let mut construction_chunks = 0;
    let delivery = loop {
        match vm.run_slice(main, SliceBudget::default(), || 0).unwrap() {
            RunOutcome::HostCall(ticket) => {
                let start = Instant::now();
                let chunks = vm.heap().stats().chunk_allocations;
                let region = Region::new(GLOBAL);
                let used = library
                    .dispatch(&mut vm, ticket, construction_budget)
                    .unwrap()
                    .unwrap();
                let stats = region.change();
                construction.allocations += stats.allocations;
                construction.reallocations += stats.reallocations;
                construction_chunks += vm.heap().stats().chunk_allocations - chunks;
                construction_ns += start.elapsed().as_nanos();
                assert!((1..=construction_budget).contains(&used));
                construction_calls += 1;
                construction_work += used;
            }
            RunOutcome::BudgetYield(_) => {}
            RunOutcome::Returned(id) => break id,
            other => panic!("construct {other:?}"),
        }
    };
    // Each key costs one unit to compile and one to index, including a partial last slice.
    let expected_work = count * 2;
    assert_eq!(construction_work, expected_work);
    assert_eq!(
        construction_calls,
        expected_work.div_ceil(construction_budget)
    );
    let value = vm.delivery_value(delivery).unwrap();
    // Warm the reusable native call window before measuring the complete loop.
    let task = vm
        .start(samples, &[value], RootOwner(1), bc::Context::Ordinary)
        .unwrap();
    let warm = drive(&mut vm, &library, task);
    vm.discard_delivery(warm).unwrap();
    let task = vm
        .start(samples, &[value], RootOwner(1), bc::Context::Ordinary)
        .unwrap();
    let mut sample_allocations = 0;
    let mut sample_reallocations = 0;
    let mut sample_count = 0;
    let chunks = vm.heap().stats().chunk_allocations;
    let whole = Region::new(GLOBAL);
    let start = Instant::now();
    loop {
        match vm.run_slice(task, SliceBudget::default(), || 0).unwrap() {
            RunOutcome::HostCall(ticket) => {
                let region = Region::new(GLOBAL);
                let used = library.dispatch(&mut vm, ticket, 64).unwrap().unwrap();
                let stats = region.change();
                assert_eq!(used, 1);
                sample_allocations += stats.allocations;
                sample_reallocations += stats.reallocations;
                sample_count += 1;
            }
            RunOutcome::BudgetYield(_) => {}
            RunOutcome::Returned(id) => {
                let expected: f64 = (0..1000).map(|i| f64::from(i % count * 2)).sum();
                assert_eq!(vm.delivery_value(id).unwrap().as_float(), Some(expected));
                vm.discard_delivery(id).unwrap();
                break;
            }
            other => panic!("sample {other:?}"),
        }
    }
    let elapsed = start.elapsed();
    let whole = whole.change();
    assert_eq!((sample_allocations, sample_reallocations), (0, 0));
    let leaves = dispatch == Dispatch::ReadOnlyLeaves;
    assert_eq!(sample_count, if leaves { 0 } else { 1000 });
    eprintln!(
        "curve keys={count} leaves={leaves}: construct allocations={} reallocations={} VM_chunks={construction_chunks} native_work={construction_work} calls={construction_calls} ns={construction_ns}; samples=1000 native_allocations={sample_allocations} native_reallocations={sample_reallocations}; complete_loop allocations={} reallocations={} VM_chunks={} elapsed={elapsed:?}",
        construction.allocations,
        construction.reallocations,
        whole.allocations,
        whole.reallocations,
        vm.heap().stats().chunk_allocations - chunks
    );
    vm.discard_delivery(delivery).unwrap();
}
