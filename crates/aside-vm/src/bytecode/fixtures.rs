//! Hand-authored bytecode packages shared by lowering and runtime contract tests.
use super::*;

pub const ENTRY: FunctionId = FunctionId(0);
pub const ECHO_NATIVE: NativeId = NativeId(0);
pub const ECHO_ARGUMENT: i64 = 41;
pub const ECHO_RESULT: i64 = 42;
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum EchoCompletion {
    Ready,
    Pending,
}
pub const ECHO_COMPLETIONS: [EchoCompletion; 2] = [EchoCompletion::Ready, EchoCompletion::Pending];

fn instruction(op: Opcode, a: u32, b: u32, c: u32) -> Instruction {
    Instruction::new(op, a, b, c)
}
fn signature(parameters: Vec<Parameter>, return_type: u32, effects: Effects) -> Signature {
    Signature {
        parameters,
        rest: None,
        return_type: TypeId(return_type),
        effects,
        property_bag_tail: None,
    }
}
fn function(name: u32, signature: u32, registers: u32, code: Vec<Instruction>) -> FunctionDef {
    FunctionDef {
        module: ModuleId(0),
        name: SymbolId(name),
        kind: FunctionKind::Plain,
        signature: SignatureId(signature),
        context: Context::Ordinary,
        captures: Vec::new(),
        register_count: registers,
        bindings: Vec::new(),
        classes: Vec::new(),
        descriptors: Vec::new(),
        code,
        regions: Vec::new(),
        source_map: Vec::new(),
    }
}
fn base() -> BytecodePackage {
    BytecodePackage {
        symbols: [
            "game::fixture",
            "main",
            "helper",
            "host::echo",
            "x",
            "host.echo",
            "fixture.aside",
            "outer",
            "increment",
            "count",
            "default_x",
            "nested",
            "first",
            "second",
        ]
        .map(str::to_owned)
        .to_vec(),
        types: vec![
            TypeDef::Builtin(BuiltinType::Any),
            TypeDef::Builtin(BuiltinType::Int),
        ],
        constants: vec![Const::Null, Const::Int(ECHO_ARGUMENT), Const::Int(1)],
        modules: vec![ModuleDef {
            path: SymbolId(0),
            imports: Vec::new(),
            exports: Vec::new(),
            globals: Vec::new(),
            initializer: None,
        }],
        sources: vec![SourceFile {
            path: SymbolId(6),
            text: "fn main() { helper(41) }\nfn helper(x) { host::echo(x) }\n".into(),
        }],
        ..BytecodePackage::default()
    }
}
/// main -> ordinary helper -> native echo. Run the SAME package with each of
/// ECHO_COMPLETIONS. Each native entry consumes 41 exactly once and delivers 42;
/// Pending commits the same return destination after resumption, not a new call.
pub fn helper_native() -> BytecodePackage {
    let mut p = base();
    p.capabilities = vec![SymbolId(5)];
    p.signatures = vec![
        signature(
            vec![Parameter {
                name: SymbolId(4),
                ty: TypeId(1),
                mutable: false,
                default: None,
            }],
            1,
            Effects::ALL,
        ),
        signature(vec![], 1, Effects::ALL),
    ];
    p.natives = vec![NativeDef {
        symbol: SymbolId(3),
        signature: SignatureId(0),
        abi_version: 1,
        capabilities: vec![SymbolId(5)],
    }];
    let mut main = function(
        1,
        1,
        2,
        vec![
            instruction(Opcode::LoadConst, 0, 1, 0),
            instruction(Opcode::Call, 1, 0, 0),
            instruction(Opcode::Return, 1, 0, 0),
        ],
    );
    main.descriptors = vec![Descriptor::Call(CallDesc {
        contract: None,
        target: CallTarget::Function(FunctionId(1)),
        arguments: Arguments::Window(RegWindow {
            start: Reg(0),
            len: 1,
        }),
        names: Vec::new(),
    })];
    main.source_map = vec![
        SourceMapEntry {
            pc: Pc(0),
            span: SourceSpan {
                file: SourceId(0),
                start: 19,
                end: 21,
            },
        },
        SourceMapEntry {
            pc: Pc(1),
            span: SourceSpan {
                file: SourceId(0),
                start: 12,
                end: 22,
            },
        },
    ];
    let mut helper = function(
        2,
        0,
        2,
        vec![
            instruction(Opcode::Call, 1, 0, 0),
            instruction(Opcode::Return, 1, 0, 0),
        ],
    );
    helper.bindings = vec![BindingDef {
        name: SymbolId(4),
        ty: TypeId(1),
        mutable: false,
        storage: BindingStorage::Value(Reg(0)),
        initialization: BindingInitialization::Parameter(0),
    }];
    helper.descriptors = vec![Descriptor::Call(CallDesc {
        contract: None,
        target: CallTarget::Native(ECHO_NATIVE),
        arguments: Arguments::Window(RegWindow {
            start: Reg(0),
            len: 1,
        }),
        names: Vec::new(),
    })];
    helper.source_map = vec![SourceMapEntry {
        pc: Pc(0),
        span: SourceSpan {
            file: SourceId(0),
            start: 39,
            end: 52,
        },
    }];
    p.functions = vec![main, helper];
    p
}
/// Two closures capture the SAME cell. The outer scope also reads that cell.
/// Each increment sees the previous mutation; captures contain no frame address.
pub fn cell_closures() -> BytecodePackage {
    let mut p = base();
    p.signatures = vec![signature(vec![], 0, Effects::ALL)];
    let mut outer = function(
        7,
        0,
        4,
        vec![
            instruction(Opcode::LoadConst, 0, 1, 0),
            instruction(Opcode::CellNew, 0, 0, 0),
            instruction(Opcode::BindInit, 0, 0, 0),
            instruction(Opcode::MakeClosure, 2, 0, 0),
            instruction(Opcode::MakeClosure, 3, 0, 0),
            instruction(Opcode::CellRead, 0, 1, 0),
            instruction(Opcode::Return, 2, 0, 0),
        ],
    );
    outer.bindings = vec![BindingDef {
        name: SymbolId(9),
        ty: TypeId(1),
        mutable: true,
        storage: BindingStorage::Cell(Reg(1)),
        initialization: BindingInitialization::Explicit,
    }];
    outer.descriptors = vec![Descriptor::Closure {
        function: FunctionId(1),
        captures: vec![CaptureSource::Binding(BindingId(0))],
    }];
    let mut inc = function(
        8,
        0,
        4,
        vec![
            instruction(Opcode::CaptureRead, 0, 0, 0),
            instruction(Opcode::CellRead, 1, 0, 0),
            instruction(Opcode::LoadConst, 2, 2, 0),
            instruction(Opcode::Add, 3, 1, 2),
            instruction(Opcode::CellWrite, 0, 3, 0),
            instruction(Opcode::Return, 3, 0, 0),
        ],
    );
    inc.captures = vec![CaptureKind::Cell];
    p.functions = vec![outer, inc];
    p
}
/// Protected 0..2, catch 2..4, finally 4..6. Both normal exits use Leave(6).
/// A new fault in catch routes to finally; a fault in finally skips this region.
pub fn exception_regions() -> BytecodePackage {
    let mut p = base();
    p.signatures = vec![signature(vec![], 0, Effects::ALL)];
    let mut f = function(
        1,
        0,
        2,
        vec![
            instruction(Opcode::LoadConst, 0, 1, 0),
            instruction(Opcode::Throw, 0, 0, 0),
            instruction(Opcode::Move, 0, 1, 0),
            instruction(Opcode::Leave, 6, 0, 0),
            instruction(Opcode::LoadConst, 1, 0, 0),
            instruction(Opcode::EndFinally, 0, 0, 0),
            instruction(Opcode::Return, 0, 0, 0),
        ],
    );
    f.regions = vec![ExceptionRegion {
        protected: PcRange {
            start: Pc(0),
            end: Pc(2),
        },
        catch: Some(CatchRegion {
            range: PcRange {
                start: Pc(2),
                end: Pc(4),
            },
            exception: Reg(1),
        }),
        finally: Some(PcRange {
            start: Pc(4),
            end: Pc(6),
        }),
    }];
    f.source_map = vec![SourceMapEntry {
        pc: Pc(1),
        span: SourceSpan {
            file: SourceId(0),
            start: 0,
            end: 2,
        },
    }];
    p.functions = vec![f];
    p
}
