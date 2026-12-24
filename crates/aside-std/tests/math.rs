pub mod support;
use aside_host::{FromValue, aside_compiler, aside_vm};
use aside_vm::{RootOwner, Value, bytecode as bc, executor::*};
use stats_alloc::{INSTRUMENTED_SYSTEM, Region, StatsAlloc};
use std::alloc::System;
use support::{
    Dispatch::{Host, ReadOnlyLeaves},
    ProgramFormat::{Asb, Direct},
    Script, function_id,
};

#[global_allocator]
static GLOBAL: &StatsAlloc<System> = &INSTRUMENTED_SYSTEM;

const SOURCE: &str = r#"
use std::math::*;
fn main() {
    [sin(0),cos(0),tan(0),asin(0),acos(1),atan(0),atan2(0,1.0),
    sqrt(4),hypot(3.0,4),pow(2,3),exp(0),ln(1),log2(8),log10(100),
    abs(-7),floor(3),ceil(3),round(3),radians(180),degrees(0),
    mix(2,4,0.25),mix(2,4,2),smoothstep(0,1,0.25),smoothstep(1,0,0.25),
    smoothstep(1,1,0.9),smoothstep(1,1,1),modulo(-7,3),modulo(7,-3),modulo(1,0)]
}
fn untyped(value) {value}
fn invalid() {pow(untyped("wrong"),2)}
fn convert(value) -> int {to_int(value)}
fn limit(value, minimum, maximum) {clamp(value, minimum, maximum)}
fn extrema(a, b) { (min(a, b), max(a, b)) }
"#;

fn drive(
    vm: &mut Vm,
    library: &aside_std::StandardLibrary,
    task: TaskId,
    measure: bool,
) -> RunOutcome {
    loop {
        match vm.run_slice(task, SliceBudget::default(), || 0).unwrap() {
            RunOutcome::HostCall(ticket) => {
                let region = Region::new(GLOBAL);
                library.dispatch(vm, ticket, 1).unwrap().unwrap();
                if measure {
                    let stats = region.change();
                    assert_eq!((stats.allocations, stats.reallocations), (0, 0));
                }
            }
            RunOutcome::BudgetYield(_) => {}
            result => return result,
        }
    }
}

#[test]
fn math_preserves_full_precision_immediate_allocation_limits_and_source_errors() {
    let mut resolver = support::resolver();
    assert!(
        aside_compiler::analyze_module(
            "fn strict(value:float){value} fn main(){strict(1);}",
            &Default::default(),
            &mut resolver
        )
        .unwrap()
        .into_module()
        .is_err()
    );
    assert!(
        !aside_compiler::analyze_module(
            "use std::math::pow; fn main(){pow(\"wrong\",2);}",
            &Default::default(),
            &mut resolver,
        )
        .unwrap()
        .is_ok(),
        "known invalid numeric arguments must fail during source analysis"
    );
    let script = Script::compile(SOURCE);
    for (format, dispatch) in [
        (Direct, Host),
        (Direct, ReadOnlyLeaves),
        (Asb, Host),
        (Asb, ReadOnlyLeaves),
    ] {
        let (mut vm, library) = script.load(format, dispatch, VmLimits::default());
        let main = function_id(vm.program(), "main");
        let invalid = function_id(vm.program(), "invalid");
        let convert = function_id(vm.program(), "convert");
        let limit = function_id(vm.program(), "limit");
        let extrema = function_id(vm.program(), "extrema");
        assert_eq!(<f64 as FromValue>::TYPE, bc::BuiltinType::Float);
        assert!(<f64 as FromValue>::from_value(vm.heap(), Value::int(1)).is_err());
        let task = vm
            .start(script.initializer, &[], RootOwner(1), bc::Context::Ordinary)
            .unwrap();
        let RunOutcome::Returned(id) = drive(&mut vm, &library, task, false) else {
            panic!("init")
        };
        vm.discard_delivery(id).unwrap();
        let task = vm
            .start(main, &[], RootOwner(1), bc::Context::Ordinary)
            .unwrap();
        let RunOutcome::Returned(id) = drive(&mut vm, &library, task, true) else {
            panic!("main")
        };
        let values = vm.delivery_value(id).unwrap();
        for (index, expected) in [
            0.,
            1.,
            0.,
            0.,
            0.,
            0.,
            0.,
            2.,
            5.,
            8.,
            1.,
            0.,
            3.,
            2.,
            7.,
            3.,
            3.,
            3.,
            std::f64::consts::PI,
            0.,
            2.5,
            6.,
            0.15625,
            0.84375,
            0.,
            1.,
            2.,
            -2.,
        ]
        .into_iter()
        .enumerate()
        {
            assert_eq!(
                vm.heap()
                    .sequence_get(values, index as u32)
                    .unwrap()
                    .as_float(),
                Some(expected)
            );
        }
        assert!(
            vm.heap()
                .sequence_get(values, 28)
                .unwrap()
                .as_float()
                .unwrap()
                .is_nan()
        );
        vm.discard_delivery(id).unwrap();
        let precise = vm.heap_mut().int(9_007_199_254_740_993).unwrap();
        let rounded = Value::float(9_007_199_254_740_992.);
        let zero = Value::int(0);
        let one = Value::int(1);
        let fraction = Value::float(0.5);
        let nan = Value::float(f64::NAN);
        let negative_zero = Value::float(-0.0);
        for (args, expected) in [
            ([precise, rounded], [rounded, precise]),
            ([zero, negative_zero], [zero, zero]),
            ([negative_zero, zero], [negative_zero, negative_zero]),
            ([nan, one], [one, one]),
            ([one, nan], [one, one]),
        ] {
            let task = vm
                .start(extrema, &args, RootOwner(1), bc::Context::Ordinary)
                .unwrap();
            let RunOutcome::Returned(id) = drive(&mut vm, &library, task, false) else {
                panic!("extrema: {args:?}")
            };
            let values = vm.delivery_value(id).unwrap();
            for (index, expected) in expected.into_iter().enumerate() {
                let value = vm.heap().sequence_get(values, index as u32).unwrap();
                assert!(value.same_bits(expected));
            }
            vm.discard_delivery(id).unwrap();
        }
        for (args, expected) in [
            ([fraction, zero, one], Some(fraction)),
            ([precise, zero, rounded], Some(rounded)),
            (
                [rounded, precise, vm.heap_mut().int(i64::MAX).unwrap()],
                Some(precise),
            ),
            ([nan, zero, one], Some(nan)),
            ([zero, one, zero], None),
            ([zero, nan, one], None),
        ] {
            let task = vm
                .start(limit, &args, RootOwner(1), bc::Context::Ordinary)
                .unwrap();
            let id = match (drive(&mut vm, &library, task, expected.is_some()), expected) {
                (RunOutcome::Returned(id), Some(expected)) => {
                    assert!(vm.delivery_value(id).unwrap().same_bits(expected));
                    id
                }
                (RunOutcome::Fault(id), None) => {
                    assert_eq!(
                        vm.delivery_fault(id).unwrap().unwrap().code,
                        aside_vm::FaultCode::core(FaultKind::Type)
                    );
                    id
                }
                (outcome, expected) => panic!("clamp {args:?}: {outcome:?}, expected {expected:?}"),
            };
            vm.discard_delivery(id).unwrap();
        }
        for (input, expected) in [
            (vm.heap_mut().int(i64::MIN).unwrap(), Some(i64::MIN)),
            (vm.heap_mut().int(i64::MAX).unwrap(), Some(i64::MAX)),
            (
                vm.heap_mut().int(9_007_199_254_740_993).unwrap(),
                Some(9_007_199_254_740_993),
            ),
            (Value::float(2.9), Some(2)),
            (Value::float(-2.9), Some(-2)),
            (Value::float(-0.0), Some(0)),
            (Value::float(i64::MIN as f64), Some(i64::MIN)),
            (
                Value::float(9_223_372_036_854_774_784.0),
                Some(9_223_372_036_854_774_784),
            ),
            (Value::float(i64::MAX as f64), None),
            (
                Value::float(f64::from_bits((i64::MIN as f64).to_bits() + 1)),
                None,
            ),
            (Value::float(f64::NAN), None),
            (Value::float(f64::INFINITY), None),
            (Value::float(f64::NEG_INFINITY), None),
            (Value::bool(true), None),
        ] {
            let task = vm
                .start(convert, &[input], RootOwner(1), bc::Context::Ordinary)
                .unwrap();
            let immediate = expected.is_some_and(|n| Value::try_int(n).is_some());
            let outcome = drive(&mut vm, &library, task, immediate);
            let id = match (outcome, expected) {
                (RunOutcome::Returned(id), Some(expected)) => {
                    assert_eq!(
                        vm.heap().as_int(vm.delivery_value(id).unwrap()),
                        Some(expected)
                    );
                    id
                }
                (RunOutcome::Fault(id), None) => {
                    let fault = vm.delivery_fault(id).unwrap().unwrap();
                    assert_eq!(fault.code, aside_vm::FaultCode::core(FaultKind::Type));
                    let span = fault.location.source.unwrap();
                    assert_eq!(
                        &SOURCE[span.start as usize..span.end as usize],
                        "to_int(value)"
                    );
                    id
                }
                (outcome, expected) => {
                    panic!("conversion {input:?}: {outcome:?}, expected {expected:?}")
                }
            };
            vm.discard_delivery(id).unwrap();
        }
        let task = vm
            .start(invalid, &[], RootOwner(1), bc::Context::Ordinary)
            .unwrap();
        let RunOutcome::Fault(id) = drive(&mut vm, &library, task, false) else {
            panic!("invalid")
        };
        let fault = vm.delivery_fault(id).unwrap().unwrap();
        assert_eq!(fault.code, aside_vm::FaultCode::core(FaultKind::Type));
        let span = fault.location.source.unwrap();
        assert_eq!(
            &SOURCE[span.start as usize..span.end as usize],
            "pow(untyped(\"wrong\"),2)"
        );
        vm.discard_delivery(id).unwrap();
    }
}
