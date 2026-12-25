//! Default parameters and cell layout verification.
use super::*;

#[test]
fn windows_descriptors_and_call_signature_conflicts_fail() {
    for w in [
        RegWindow {
            start: Reg(u8::MAX),
            len: 2,
        },
        RegWindow {
            start: Reg(1),
            len: 2,
        },
    ] {
        let mut p = fixtures::helper_native();
        if let Descriptor::Call(c) = &mut p.functions[0].descriptors[0] {
            c.arguments = Arguments::Window(w);
        }
        bad(p, ErrorKind::Window);
    }
    let mut p = fixtures::helper_native();
    p.functions[0].code[1].operands[1] = 99;
    bad(p, ErrorKind::Index);
    let mut p = fixtures::helper_native();
    p.functions[0].descriptors[0] = Descriptor::Sequence(
        RegWindow {
            start: Reg(0),
            len: 1,
        },
        None,
    );
    bad(p, ErrorKind::Index);
    let mut p = fixtures::helper_native();
    if let Descriptor::Call(c) = &mut p.functions[0].descriptors[0] {
        c.arguments = Arguments::Window(RegWindow {
            start: Reg(0),
            len: 0,
        });
    }
    bad(p, ErrorKind::Signature);
    let mut p = fixtures::helper_native();
    p.signatures[0].parameters[0].mutable = true;
    bad(p, ErrorKind::Signature);
    let mut p = fixtures::helper_native();
    p.functions[0].code[0] = Instruction::new(Opcode::Jump, 99, 0, 0);
    bad(p, ErrorKind::Index);
}
#[test]
fn cell_capture_contracts_cannot_be_forged() {
    let mut p = fixtures::cell_closures();
    p.functions[1].captures[0] = CaptureKind::Value;
    bad(p, ErrorKind::Capture);
    let mut p = fixtures::cell_closures();
    p.functions[0].bindings[0].storage = BindingStorage::Value(Reg(1));
    bad(p, ErrorKind::Capture);
    let mut p = fixtures::cell_closures();
    p.functions[0].code[1].operands[0] = 99;
    bad(p, ErrorKind::Index);
    let mut p = fixtures::helper_native();
    p.functions[1].bindings[0].initialization = BindingInitialization::Parameter(99);
    bad(p, ErrorKind::Signature);
}
#[test]
fn reexports_resolve_to_one_declaration_and_reject_cycles_at_load() {
    let mut p = gallery(Opcode::MakeClass);
    p.modules[0].globals[0].mutable = false;
    p.modules[0].globals[0].linked_function = Some(FunctionId(1));
    let name = SymbolId(9);
    let global = GlobalId(0);
    p.modules[0].exports.push(Export { name, global });
    for (path, target) in [("game::entry", ModuleId(2)), ("game::relay", ModuleId(0))] {
        let path_id = SymbolId(p.symbols.len() as u32);
        p.symbols.push(path.into());
        p.modules.push(ModuleDef {
            path: path_id,
            imports: vec![Import {
                name,
                module: target,
                export: name,
                content_version: p.content_version,
            }],
            exports: vec![Export { name, global }],
            globals: vec![],
            initializer: None,
        });
    }
    let program = verify(p.clone(), limits()).unwrap();
    let owner = program.global_binding(ModuleId(0), global).unwrap();
    for module in [ModuleId(1), ModuleId(2)] {
        let alias = program.global_binding(module, global).unwrap();
        assert!(alias.imported);
        assert_eq!(alias.offset, owner.offset);
    }
    let mut missing = p.clone();
    missing.modules[2].exports.clear();
    bad(missing, ErrorKind::Index);
    p.modules[2].imports[0].module = ModuleId(1);
    bad(p, ErrorKind::Index);
}

#[test]
fn ordinary_project_loading_scales_under_default_limits() {
    let support = RuntimeSupport {
        host_types: Vec::new(),
        opcodes: INSTRUCTION_SPECS.iter().map(|s| s.opcode).collect(),
        natives: vec![],
        capabilities: vec![],
    };
    let count = 10_000;
    {
        let p = ordinary_large_package(count);
        let bytes = super::super::codec::encode_unverified(&p);
        let loaded = VerifiedProgram::load(&bytes, limits(), &support)
            .expect("ordinary project must load with unchanged default limits");
        assert_eq!(loaded.package().functions.len(), count as usize);
        assert_eq!(encode(loaded.package(), limits()).unwrap(), bytes);
        assert!(loaded.stats().validation_work < count as u64 * 300);
        // A host registry containing repeated entries is normalized once as well.
        loaded
            .require_runtime(&RuntimeSupport {
                host_types: Vec::new(),
                opcodes: [Opcode::LoadConst, Opcode::Return].repeat(5000),
                natives: vec![],
                capabilities: vec![],
            })
            .unwrap();
    }
}

#[test]
fn constant_defaults_validate_pool_indices_and_keep_rest_default_forbidden() {
    let mut p = fixtures::helper_native();
    p.signatures[0].parameters[0].default = Some(ParameterDefault::Constant(ConstId(u32::MAX)));
    bad(p, ErrorKind::Index);

    let mut p = fixtures::helper_native();
    let mut rest = p.signatures[0].parameters[0].clone();
    rest.name = SymbolId(13);
    rest.default = Some(ParameterDefault::Constant(ConstId(0)));
    p.signatures[0].rest = Some(rest);
    bad(p, ErrorKind::Signature);
}
