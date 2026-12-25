//! Small programs isolating particular VM operations, including mock host calls.
use super::runner::{Host, Machine};
use aside_compiler::{AnalysisOptions, analyze_module, semantic::NoModules};
use aside_vm::{
    SessionEpoch, bytecode as bc,
    executor::{Vm, VmLimits},
};

pub const SOURCE: &str = include_str!("kernels.aside");
pub const CASES: &[&str] = &[
    "for_sum",
    "while_sum",
    "arithmetic",
    "while_arith",
    "branch",
    "float_update",
    "inline_step",
    "calls",
    "calls_untyped",
    "plain_fields",
    "plain_methods",
    "fields",
    "named_dicts",
    "polymorphic_dicts",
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
    "reactive_wide_fields",
    "text_compare",
    "string_keys",
];

pub fn oracle(name: &str, n: i64) -> i64 {
    match name {
        "arithmetic" | "while_arith" => (0..n).map(|i| (i * 3 + 1) % 97).sum(),
        "branch" => (0..n).map(|i| if i % 3 == 0 { i } else { -i }).sum(),
        "float_update" => n / 200,
        "inline_step" | "calls" | "calls_untyped" => (0..n).map(|i| i * 3 + 1).sum(),
        "plain_fields" | "plain_methods" | "fields" | "methods" | "retained_method"
        | "named_dicts" | "polymorphic_dicts" | "named_host_fields" => n * 10,
        "host_calls" | "host_methods" | "retained_host_method" | "host_motion_methods" => {
            n * (n - 1) / 2
        }
        "captured_cells" | "for_sum" | "while_sum" => n * (n - 1) / 2,
        "locals" => (0..n).map(|i| i * 16 + 136).sum(),
        "allocation" => (0..n).map(|i| i + 3).sum(),
        "reactive" | "reactive_fields" => (0..n).map(|i| i * 3 + 7).sum(),
        "text_compare" => n * 3,
        "reactive_wide_fields" => n * 36 + n * (n - 1) / 2,
        "string_keys" => n * 7,
        _ => unreachable!(),
    }
}

pub struct Fixture {
    program: bc::VerifiedProgram,
    encoded: Vec<u8>,
    init: bc::FunctionId,
    support: bc::RuntimeSupport,
}

impl Fixture {
    pub fn compile() -> Self {
        // The header declares six host stubs. Bind them before lowering so
        // their placeholder bodies cannot be compiled into any workload.
        use aside_host::{NativeContract, NativeParameter};
        let contracts = [
            ("bench_echo", &["value"][..]),
            ("bench_model", &["value"][..]),
            ("bench_derive", &["callback"][..]),
            ("bench_flush", &[][..]),
            ("bench_host", &["value"][..]),
            ("bench_method", &["receiver", "value"][..]),
        ]
        .map(|(name, params)| NativeContract {
            symbol: format!("benchmark::{name}"),
            abi_version: 1,
            parameters: params
                .iter()
                .map(|name| NativeParameter {
                    name: (*name).into(),
                    ty: bc::BuiltinType::Any,
                    default: None,
                })
                .collect(),
            rest: None,
            result: bc::BuiltinType::Any,
            effects: bc::Effects::ALL,
            required_capabilities: Vec::new(),
            read_only_leaf: None,
        });
        let options = AnalysisOptions {
            hosts: contracts.iter().map(NativeContract::external).collect(),
            ..Default::default()
        };
        let script = &SOURCE[SOURCE.find("class MotionHost").unwrap()..];
        let module = analyze_module(script, &options, &mut NoModules)
            .unwrap()
            .into_module()
            .unwrap();
        let types = [bc::HostTypeSupport {
            await_adapter: None,
            call: None,
            name: "benchmark::Host".into(),
            version: 1,
            bases: Vec::new(),
            methods: vec![bc::HostMethodSupport {
                name: "sample".into(),
                native: "benchmark::bench_method".into(),
                abi_version: 1,
            }],
        }];
        let compiled =
            aside_host::lower(&module, &contracts, &[], &types, &[], Default::default()).unwrap();
        let program = compiled.program;
        let support = aside_host::runtime_support(&program, &contracts, &types, &[]).unwrap();
        let encoded = bc::encode(program.package(), bc::Limits::default()).unwrap();
        Self {
            program,
            encoded,
            init: compiled.entry,
            support,
        }
    }

    pub fn load(&self, encoded: bool) -> Machine {
        let program = if encoded {
            bc::VerifiedProgram::decode(&self.encoded, bc::Limits::default()).unwrap()
        } else {
            self.program.clone()
        };
        let vm = Vm::load(
            program,
            self.support.clone(),
            VmLimits::default(),
            SessionEpoch(1),
        )
        .unwrap();

        Machine::new(vm, Host::Kernels, self.init)
    }
}
