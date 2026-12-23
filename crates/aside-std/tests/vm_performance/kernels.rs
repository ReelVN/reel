//! Small programs isolating particular VM operations, including mock host calls.
use super::runner::{Host, Machine};
use aside_compiler::{AnalysisOptions, analyze_module, lowering, semantic::NoModules};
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
        let module = analyze_module(SOURCE, &AnalysisOptions::default(), &mut NoModules)
            .unwrap()
            .into_module()
            .unwrap();
        let compiled = lowering::compile(
            &module,
            &lowering::Linkage::default(),
            &[],
            lowering::Options::default(),
        )
        .unwrap();
        let mut package = compiled.program.to_unpacked().unwrap();
        let any = bc::TypeId(
            package
                .types
                .iter()
                .position(|ty| *ty == bc::TypeDef::Builtin(bc::BuiltinType::Any))
                .unwrap() as u32,
        );
        let mut support = bc::RuntimeSupport::default();
        // The test owns both these explicit host declarations and their source
        // stubs. Conversion uses the shared verifier and ordinary native binder.
        for (index, (name, parameter)) in [
            ("bench_echo", &["value"][..]),
            ("bench_model", &["value"][..]),
            ("bench_derive", &["callback"][..]),
            ("bench_flush", &[][..]),
            ("bench_host", &["value"][..]),
            ("bench_method", &["receiver", "value"][..]),
        ]
        .into_iter()
        .enumerate()
        {
            let function = package
                .functions
                .iter()
                .position(|f| package.symbols[f.name.index()] == name)
                .unwrap();
            let native_symbol = bc::SymbolId(package.symbols.len() as u32);
            let symbol = format!("benchmark::{name}");
            package.symbols.push(symbol.clone());
            let signature = bc::Signature {
                parameters: parameter
                    .iter()
                    .map(|name| bc::Parameter {
                        name: bc::SymbolId(
                            package
                                .symbols
                                .iter()
                                .position(|symbol| symbol == *name)
                                .unwrap() as u32,
                        ),
                        ty: any,
                        mutable: false,
                        default: None,
                    })
                    .collect(),
                rest: None,
                return_type: any,
                effects: bc::Effects::ALL,
                property_bag_tail: None,
            };
            let signature_id = bc::SignatureId(package.signatures.len() as u32);
            package.signatures.push(signature.clone());
            package.natives.push(bc::NativeDef {
                symbol: native_symbol,
                signature: signature_id,
                abi_version: 1,
                capabilities: vec![],
            });
            let f = &mut package.functions[function];
            f.name = native_symbol;
            f.kind = bc::FunctionKind::Native(bc::NativeId(index as u32));
            f.signature = signature_id;
            f.register_count = 0;
            f.bindings.clear();
            f.descriptors.clear();
            f.code.clear();
            f.regions.clear();
            f.source_map.clear();
            support.natives.push(bc::NativeSupport {
                standard_derived_commit: false,
                read_only_leaf: None,
                symbol,
                abi_version: 1,
                signature,
                required_capabilities: vec![],
            });
        }
        support.host_types.push(bc::HostTypeSupport {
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
        });
        let program = bc::verify(package, bc::Limits::default()).unwrap();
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
