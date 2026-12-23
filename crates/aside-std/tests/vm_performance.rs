//! Cross-check representative VM workloads across loading and scheduling modes.

#[path = "vm_performance/awfy.rs"]
pub mod awfy;
#[path = "vm_performance/kernels.rs"]
pub mod kernels;
#[path = "vm_performance/runner.rs"]
pub mod runner;
pub mod support;

use aside_vm::Value;
use kernels::{CASES, Fixture, oracle};
use runner::Mode;

#[test]
fn awfy_modules_compile_and_initialize_from_bytecode() {
    for program in awfy::PROGRAMS {
        let (mut vm, _) = awfy::load(program.name, program.fragments);
        // Exercise the two driver conventions without timing the large graphs in debug CI.
        if matches!(program.name, "Sieve" | "NBody") {
            vm.run(
                "benchmark",
                program.check,
                Mode::Benchmark,
                Value::bool(true),
            );
        }
    }
}

const DEADLINE_CASES: [&str; 4] = [
    "fields",
    "reactive_fields",
    "reactive_wide_fields",
    "host_motion_methods",
];

#[test]
fn deadline_kernels_preserve_oracles_in_encoded_and_unpacked_code() {
    let fixture = Fixture::compile();
    for encoded in [false, true] {
        for name in DEADLINE_CASES {
            let mut vm = fixture.load(encoded);
            let expected = Value::int(oracle(name, 7));
            vm.run(name, 7, Mode::Batch, expected);
            let row = vm.run(name, 7, Mode::Deadline, expected);
            assert!(row.clock_queries > 0);
        }
    }
}

#[test]
fn kernels_preserve_oracles_across_codec_gc_and_budget_boundaries() {
    let fixture = Fixture::compile();
    for encoded in [false, true] {
        for mode in [Mode::Batch, Mode::Sliced, Mode::IncrementalGc] {
            let mut vm = fixture.load(encoded);
            for &name in CASES {
                let result = vm.run(name, 7, mode, Value::int(oracle(name, 7)));
                assert!(result.instructions > 0);
                #[cfg(feature = "execution-counts")]
                {
                    let counts = result.counts;
                    assert_eq!(counts.instructions, result.instructions);
                    assert_eq!(counts.work, result.work);
                    assert_eq!(counts.slices, result.slices);
                    assert_eq!(counts.native_entries, result.host_entries);
                    assert_eq!(counts.derived_starts, result.derived_starts);
                    assert_eq!(
                        counts.opcode_admissions().map(|(_, n)| n).sum::<u64>(),
                        result.instructions,
                        "{name} {mode:?} encoded={encoded}"
                    );
                    assert!(counts.bytecode_execute_steps <= counts.instructions);
                    assert!(counts.script_entries > 0);
                }
                if mode == Mode::IncrementalGc {
                    assert!(result.gc_units > 0);
                }
                if name == "host_calls" {
                    assert_eq!(result.host_entries, 7);
                }
                if matches!(name, "reactive" | "reactive_fields") {
                    assert!(result.derived_starts >= 6);
                }
            }
        }
    }
}
