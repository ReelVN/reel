//! Default parameters and cell layout verification.
use super::*;

#[test]
fn rest_name_cannot_be_supplied_through_a_property_bag_tail() {
    let mut p = fixtures::helper_native();
    let rest_name = SymbolId(p.symbols.len() as u32);
    p.symbols.push("rest".into());
    let property_name = SymbolId(p.symbols.len() as u32);
    p.symbols.push("extra".into());
    p.signatures[0].rest = Some(Parameter {
        name: rest_name,
        ty: TypeId(0),
        mutable: false,
        default: None,
    });
    p.signatures[0].property_bag_tail = Some(PropertyBagTail {
        target_parameter: 0,
        capability: None,
        require_writable: true,
        require_animatable: false,
    });
    let f = &mut p.functions[0];
    f.register_count = 3;
    f.source_map.clear();
    f.code = vec![
        Instruction::new(Opcode::LoadConst, 0, 1, 0),
        Instruction::new(Opcode::LoadConst, 1, 1, 0),
        Instruction::new(Opcode::Call, 2, 0, 0),
        Instruction::new(Opcode::Return, 2, 0, 0),
    ];
    f.descriptors = vec![Descriptor::Call(CallDesc {
        contract: None,
        target: CallTarget::Native(NativeId(0)),
        arguments: Arguments::Window(RegWindow {
            start: Reg(0),
            len: 2,
        }),
        names: vec![NamedArg {
            name: property_name,
            offset: 1,
        }],
    })];
    let v = verify(p.clone(), limits()).unwrap();
    let bytes = encode(v.package(), limits()).unwrap();
    assert_eq!(
        &VerifiedProgram::decode(&bytes, limits())
            .unwrap()
            .to_unpacked()
            .unwrap(),
        &v.to_unpacked().unwrap()
    );
    let Descriptor::Call(call) = &mut p.functions[0].descriptors[0] else {
        unreachable!()
    };
    call.names[0].name = rest_name;
    let e = verify(p, limits()).unwrap_err();
    assert_eq!(e.kind, ErrorKind::Signature);
    assert!(e.detail.contains("cannot supply rest"));
}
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
fn forward_readonly_cell_carries_initialization_and_write_contract() {
    let p = verify(fixtures::forward_readonly_cell(), limits()).unwrap();
    let f = &p.package().functions[0];
    assert_eq!(
        f.bindings[0].initialization,
        BindingInitialization::Explicit
    );
    assert!(!f.bindings[0].mutable);
    assert_eq!(
        f.code.instruction(0).unwrap().unwrap(),
        Instruction::new(Opcode::CellNew, 0, 0, 0)
    );
    assert_eq!(
        f.code.iter().map(Result::unwrap).nth(1).unwrap().opcode,
        Opcode::MakeClosure as u16
    );
    assert_eq!(
        f.code.iter().map(Result::unwrap).nth(3).unwrap().opcode,
        Opcode::BindInit as u16
    );
    assert_eq!(
        Opcode::CellNew.spec().operands,
        [
            OperandKind::Binding,
            OperandKind::Unused,
            OperandKind::Unused
        ]
    );
    assert_eq!(
        Opcode::CellRead.spec().semantic_rule,
        SemanticRule::BindingRead
    );
    assert_eq!(
        Opcode::CellWrite.spec().semantic_rule,
        SemanticRule::BindingWrite
    );
    let mut register_access = Vec::new();
    Opcode::CellNew
        .spec()
        .visit_registers(f, &f.code.instruction(0).unwrap().unwrap(), |r, a| {
            register_access.push((r, a))
        })
        .unwrap();
    assert_eq!(
        register_access,
        vec![(Reg(1), Access::Write)],
        "allocating an uninitialized cell reads no value slot"
    );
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
        assert_eq!(
            crate::resume::static_global_function(&program, module, global).unwrap(),
            FunctionId(1)
        );
    }
    let mut missing = p.clone();
    missing.modules[2].exports.clear();
    bad(missing, ErrorKind::Index);
    p.modules[2].imports[0].module = ModuleId(1);
    bad(p, ErrorKind::Index);
}

#[test]
fn modules_structural_types_rest_schema_and_lexical_initializers_roundtrip() {
    let mut p = gallery(Opcode::MakeClass);
    let module_path = SymbolId(p.symbols.len() as u32);
    p.symbols.push("game::imports".into());
    p.modules[0].globals[0].mutable = false;
    p.modules[0].globals[0].linked_function = Some(FunctionId(1));
    p.modules[0].exports.push(Export {
        name: SymbolId(9),
        global: GlobalId(0),
    });
    p.modules.push(ModuleDef {
        path: module_path,
        imports: vec![Import {
            name: SymbolId(9),
            module: ModuleId(0),
            export: SymbolId(9),
            content_version: p.content_version,
        }],
        exports: vec![],
        globals: vec![],
        initializer: Some(FunctionId(3)),
    });
    p.types.extend([
        TypeDef::Tuple(vec![TypeId(1)]),
        TypeDef::Union(vec![TypeId(0), TypeId(1)]),
        TypeDef::Function {
            parameters: vec![TypeId(1)],
            return_type: TypeId(0),
        },
        TypeDef::Named {
            module: ModuleId(1),
            name: SymbolId(12),
            version: p.content_version,
        },
    ]);
    p.signatures[0].rest = Some(Parameter {
        name: SymbolId(13),
        ty: TypeId(0),
        mutable: true,
        default: None,
    });
    p.signatures[0].property_bag_tail = Some(PropertyBagTail {
        target_parameter: 0,
        capability: Some(SymbolId(5)),
        require_writable: true,
        require_animatable: true,
    });
    let mut init_signature = p.signatures[1].clone();
    init_signature.effects = Effects(Effects::ALLOCATE);
    p.signatures.push(init_signature.clone());
    p.signatures.push(init_signature);
    let mut lexical = p.functions[1].clone();
    lexical.signature = SignatureId(2);
    lexical.context = Context::NoWait;
    lexical.captures = vec![CaptureKind::Value];
    lexical.bindings.clear();
    lexical.descriptors.clear();
    lexical.source_map.clear();
    lexical.code = vec![
        Instruction::new(Opcode::CaptureRead, 0, 0, 0),
        Instruction::new(Opcode::Return, 0, 0, 0),
    ];
    p.functions.push(lexical);
    let mut module_init = p.functions[2].clone();
    module_init.module = ModuleId(1);
    module_init.signature = SignatureId(3);
    module_init.context = Context::Init;
    module_init.captures.clear();
    module_init.code = vec![
        Instruction::new(Opcode::LoadConst, 0, 0, 0),
        Instruction::new(Opcode::Return, 0, 0, 0),
    ];
    p.functions.push(module_init);
    if let Descriptor::Class(class) = &mut p.functions[0].descriptors[5] {
        class.fields[0].initializer = Some(FunctionId(2));
        class.fields[0].captures = vec![CaptureSource::Capture(CaptureId(0))];
        class.methods[0].function = FunctionId(2);
        class.methods[0].captures = vec![CaptureSource::Capture(CaptureId(0))];
    }
    if let Descriptor::Pattern(pattern) = &mut p.functions[0].descriptors[8]
        && let PatternNode::Object { fields, .. } = &mut pattern.nodes[5]
    {
        fields[0].default = Some(FunctionId(2));
        fields[0].captures = vec![CaptureSource::Capture(CaptureId(0))];
    }
    let bytes = encode(&p, limits()).unwrap();
    assert_eq!(
        &VerifiedProgram::decode(&bytes, limits())
            .unwrap()
            .to_unpacked()
            .unwrap(),
        &p
    );
    let mut wrong = p.clone();
    wrong.modules[1].imports[0].content_version = 2;
    bad(wrong, ErrorKind::Version);
    let mut wrong = p.clone();
    wrong.signatures[0]
        .property_bag_tail
        .as_mut()
        .unwrap()
        .target_parameter = 99;
    bad(wrong, ErrorKind::Signature);
    p.types.push(TypeDef::Function {
        parameters: vec![],
        return_type: TypeId(p.types.len() as u32),
    });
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
