//! Cross-check representative VM workloads across loading and scheduling modes.

#[path = "vm_performance/runner.rs"]
mod runner;

use runner::{Fixture, Mode};

const CASES: [&str; 19] = [
    "arithmetic",
    "calls",
    "fields",
    "named_tables",
    "polymorphic_tables",
    "named_host_fields",
    "methods",
    "retained_method",
    "captured_cells",
    "host_calls",
    "host_methods",
    "retained_host_method",
    "host_motion_methods",
    "locals",
    "allocation",
    "reactive",
    "reactive_fields",
    "text_compare",
    "string_keys",
];

const DEADLINE_CASES: [&str; 4] = [
    "fields",
    "reactive_fields",
    "reactive_wide_fields",
    "host_motion_methods",
];

fn oracle(name: &str, n: i64) -> i64 {
    match name {
        "arithmetic" => (0..n).map(|i| (i * 3 + 1) % 97).sum(),
        "calls" => (0..n).map(|i| i * 3 + 1).sum(),
        "fields" | "methods" | "retained_method" | "named_tables" | "polymorphic_tables"
        | "named_host_fields" => n * 10,
        "host_calls" | "host_methods" | "retained_host_method" | "host_motion_methods" => {
            n * (n - 1) / 2
        }
        "captured_cells" => n * (n - 1) / 2,
        "locals" => (0..n).map(|i| i * 16 + 136).sum(),
        "allocation" => (0..n).map(|i| i + 3).sum(),
        "reactive" | "reactive_fields" => (0..n).map(|i| i * 3 + 7).sum(),
        "text_compare" => n * 3,
        "reactive_wide_fields" => n * 36 + n * (n - 1) / 2,
        "string_keys" => n * 7,
        _ => unreachable!(),
    }
}

#[test]
fn deadline_kernels_preserve_oracles_in_encoded_and_unpacked_code() {
    let fixture = Fixture::compile();
    for encoded in [false, true] {
        for name in DEADLINE_CASES {
            let mut vm = fixture.load(encoded);
            let baseline = fixture.run(&mut vm, name, 7, Mode::Batch);
            let row = fixture.run(&mut vm, name, 7, Mode::Deadline);
            assert_eq!(row.value, oracle(name, 7), "{name} encoded={encoded}");
            assert_eq!(row.value, baseline.value);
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
            for name in CASES {
                let result = fixture.run(&mut vm, name, 7, mode);
                assert_eq!(
                    result.value,
                    oracle(name, 7),
                    "{name} {mode:?} encoded={encoded}"
                );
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
