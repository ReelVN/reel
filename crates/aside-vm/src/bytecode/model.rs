macro_rules! indices {
    ($($name:ident),+ $(,)?) => { $(
        #[derive(Clone, Copy, Debug, Default, PartialEq, Eq, PartialOrd, Ord, Hash)]
        #[repr(transparent)]
        #[derive(serde::Serialize, serde::Deserialize)]
        pub struct $name(pub u32);
        impl $name { pub fn index(self) -> usize { self.0 as usize } }
    )+ };
}
indices!(
    SymbolId,
    TypeId,
    ConstId,
    SignatureId,
    NativeId,
    ModuleId,
    FunctionId,
    GlobalId,
    BindingId,
    CaptureId,
    DescriptorId,
    ClassId,
    RegionId,
    SourceId,
    Pc
);

/// Maximum number of registers in one B01 function.
pub const MAX_REGISTERS: u32 = u8::MAX as u32;

/// Register within a verified function. The exclusive end is valid for an empty window.
#[derive(
    Clone,
    Copy,
    Debug,
    Default,
    PartialEq,
    Eq,
    PartialOrd,
    Ord,
    Hash,
    serde::Serialize,
    serde::Deserialize,
)]
#[repr(transparent)]
pub struct Reg(pub u8);
impl Reg {
    /// Index into the current frame.
    pub const fn index(self) -> usize {
        self.0 as usize
    }
    /// Logical operand before word packing.
    pub const fn operand(self) -> u32 {
        self.0 as u32
    }
}

pub const FORMAT_VERSION: u32 = 1;
pub const LANGUAGE_VERSION: u32 = 1;
pub const HOST_ABI_VERSION: u32 = 1;

#[derive(Clone, Debug, PartialEq, Eq)]
pub struct BytecodePackage<C = Vec<Instruction>, S = Vec<SourceMapEntry>> {
    pub format_version: u32,
    pub language_version: u32,
    pub host_abi_version: u32,
    pub content_version: u64,
    pub text_pool: Option<TextPoolDescriptor>,
    pub symbols: Vec<String>,
    pub types: Vec<TypeDef>,
    pub constants: Vec<Const>,
    pub signatures: Vec<Signature>,
    pub natives: Vec<NativeDef>,
    pub modules: Vec<ModuleDef>,
    pub functions: Vec<FunctionDef<C, S>>,
    pub capabilities: Vec<SymbolId>,
    pub sources: Vec<SourceFile>,
}
impl<C, S> Default for BytecodePackage<C, S> {
    fn default() -> Self {
        Self {
            format_version: FORMAT_VERSION,
            language_version: LANGUAGE_VERSION,
            host_abi_version: HOST_ABI_VERSION,
            content_version: 1,
            text_pool: None,
            symbols: Vec::new(),
            types: Vec::new(),
            constants: Vec::new(),
            signatures: Vec::new(),
            natives: Vec::new(),
            modules: Vec::new(),
            functions: Vec::new(),
            capabilities: Vec::new(),
            sources: Vec::new(),
        }
    }
}

#[derive(Clone, Debug, PartialEq, Eq, Hash)]
pub enum Const {
    Null,
    Bool(bool),
    Int(i64),
    FloatBits(u64),
    /// Inline UTF-8 literal, stored without spare capacity.
    Utf8(Box<str>),
    /// Byte range in the package's shared UTF-8 text pool.
    Text {
        offset: u32,
        len: u32,
    },
    /// Inline binary literal.
    Bytes(Box<[u8]>),
    /// Earlier constants in tuple order.
    Tuple(Box<[ConstId]>),
}

impl Const {
    /// Read a numeric constant without materializing a heap value.
    pub(crate) fn numeric_value(&self) -> Option<crate::value::Number> {
        match *self {
            Self::Int(value) => Some(crate::value::Number::Int(value)),
            Self::FloatBits(bits) => Some(crate::value::Number::Float(f64::from_bits(bits))),
            _ => None,
        }
    }
}

/// Identity of the immutable UTF-8 backing supplied by the host, independently
/// of its file/container name or the other resources shipped beside it.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct TextPoolDescriptor {
    pub byte_len: u32,
    pub digest: [u8; 32],
}
macro_rules! builtin_types {
    ($($variant:ident = $name:literal $(=> $kind:ident)?),+ $(,)?) => {
        /// Built-in runtime contracts and their canonical Aside spellings.
        #[derive(Clone, Copy, Debug, PartialEq, Eq, Hash, serde::Serialize, serde::Deserialize)]
        pub enum BuiltinType { $($variant),+ }
        impl BuiltinType {
            /// All built-in annotation names available to source tools.
            pub const NAMES: &'static [&'static str] = &[$($name),+];

            /// Return the script spelling used by diagnostics and host declarations.
            pub const fn name(self) -> &'static str {
                match self { $(Self::$variant => $name),+ }
            }

            /// Match an unqualified source name without accepting legacy aliases.
            pub fn from_name(name: &str) -> Option<Self> {
                match name { $($name => Some(Self::$variant),)+ _ => None }
            }
        }
        impl crate::ObjectKind {
            /// Script-visible type of a heap object, if it has a built-in annotation.
            pub fn builtin_type(self) -> Option<BuiltinType> {
                match self {
                    $($(Self::$kind => Some(BuiltinType::$variant),)?)+
                    Self::BoundBuiltin | Self::BoundNative | Self::BoundScript => Some(BuiltinType::Closure),
                    _ => None,
                }
            }
        }
    };
}
builtin_types! {
    Any = "any",
    Null = "null",
    Bool = "bool",
    Int = "int",
    Float = "float",
    String = "string" => String,
    Bytes = "bytes" => Bytes,
    Array = "array" => Array,
    Dict = "dict" => Dict,
    Tuple = "tuple" => Tuple,
    Class = "class" => Class,
    Instance = "instance" => Instance,
    Closure = "closure" => Closure,
    Generator = "generator" => Generator,
    Thread = "thread" => Thread,
    Future = "future" => Future,
    WeakRef = "weakref" => WeakRef,
    PropertyRef = "binding" => PropertyRef,
    TextBuffer = "text_buffer" => TextBuffer,
    ByteBuffer = "byte_buffer" => ByteBuffer,
    Set = "set" => Set,
    Range = "range" => Range,
    Iterator = "iterator" => Iterator,
}
#[derive(Clone, Debug, PartialEq, Eq, Hash)]
pub enum TypeDef {
    Builtin(BuiltinType),
    Tuple(Vec<TypeId>),
    Union(Vec<TypeId>),
    /// A positional call contract; parameter names belong to the actual callee.
    Function {
        parameters: Vec<TypeId>,
        return_type: TypeId,
    },
    Named {
        module: ModuleId,
        name: SymbolId,
        version: u64,
    },
    /// Type metadata stays inline when the executable's strings use an external pool.
    StringLiteral(String),
    /// The exact own string keys of an ordinary dictionary and their value contracts.
    Record(Vec<RecordFieldType>),
    /// A mutable array carrying the exact element type contract.
    Array(TypeId),
}
#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash)]
pub struct RecordFieldType {
    pub name: SymbolId,
    pub ty: TypeId,
    pub optional: bool,
}
/// A mask of allowed effects, not a promise that a call will actually wait.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub struct Effects(pub u32);
impl Effects {
    pub const ALLOCATE: u32 = 1;
    pub const WRITE: u32 = 2;
    pub const HOST: u32 = 4;
    pub const WAIT: u32 = 8;
    pub const ALL: Self = Self(15);
}
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Parameter {
    pub name: SymbolId,
    pub ty: TypeId,
    /// Rebinding permission. Passing a parameter always uses ordinary value semantics.
    pub mutable: bool,
    pub default: Option<ParameterDefault>,
}
/// How the callee fills a missing argument.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum ParameterDefault {
    /// Load an immutable value from the constant pool.
    Constant(ConstId),
    /// Execute the parameter's initializer in the script function's entry block.
    Inline,
}
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Signature {
    pub parameters: Vec<Parameter>,
    pub rest: Option<Parameter>,
    pub return_type: TypeId,
    pub effects: Effects,
    /// Remaining names are validated against the actual target's host schema.
    pub property_bag_tail: Option<PropertyBagTail>,
}
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct PropertyBagTail {
    pub target_parameter: u32,
    pub capability: Option<SymbolId>,
    pub require_writable: bool,
    pub require_animatable: bool,
}
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct NativeDef {
    pub symbol: SymbolId,
    pub signature: SignatureId,
    pub abi_version: u32,
    pub capabilities: Vec<SymbolId>,
}
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct GlobalDef {
    pub name: SymbolId,
    pub ty: TypeId,
    pub mutable: bool,
    pub linked_function: Option<FunctionId>,
}
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Import {
    pub name: SymbolId,
    pub module: ModuleId,
    pub export: SymbolId,
    pub content_version: u64,
}
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Export {
    pub name: SymbolId,
    /// Module binding index: owned globals followed by imported bindings.
    pub global: GlobalId,
}
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct ModuleDef {
    pub path: SymbolId,
    pub imports: Vec<Import>,
    pub exports: Vec<Export>,
    pub globals: Vec<GlobalDef>,
    pub initializer: Option<FunctionId>,
}
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum FunctionKind {
    Plain,
    Async,
    Generator,
    /// A callable registration, prepared directly as a native frame.
    Native(NativeId),
}
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Context {
    Ordinary,
    NoWait,
    Derived,
    Init,
}
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum CaptureKind {
    Value,
    Cell,
}
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum BindingStorage {
    Value(Reg),
    Cell(Reg),
}
impl BindingStorage {
    pub fn reg(self) -> Reg {
        match self {
            Self::Value(r) | Self::Cell(r) => r,
        }
    }
}
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum BindingInitialization {
    Explicit,
    /// Slot i holds the supplied value or the inline initializer result.
    Parameter(u32),
}
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct BindingDef {
    pub name: SymbolId,
    pub ty: TypeId,
    pub mutable: bool,
    pub storage: BindingStorage,
    /// An explicit binding starts uninitialized. The binder or the function's
    /// entry code initializes a parameter in its declaration slot.
    pub initialization: BindingInitialization,
}
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct FunctionDef<C = Vec<Instruction>, S = Vec<SourceMapEntry>> {
    pub module: ModuleId,
    pub name: SymbolId,
    pub kind: FunctionKind,
    pub signature: SignatureId,
    pub context: Context,
    pub captures: Vec<CaptureKind>,
    pub register_count: u32,
    pub bindings: Vec<BindingDef>,
    /// Definitions referenced by classes that may outlive the creating frame.
    pub classes: Vec<ClassDesc>,
    /// Indexed call sites and operand lists owned by this function.
    pub descriptors: Vec<Descriptor>,
    pub code: C,
    pub regions: Vec<ExceptionRegion>,
    pub source_map: S,
}
/// Editable instruction value. Verified execution stores compact words and
/// reconstructs this value without allocation at the requested instruction PC.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct Instruction {
    pub opcode: u16,
    pub operands: [u32; 3],
}
impl Instruction {
    pub const fn new(op: super::Opcode, a: u32, b: u32, c: u32) -> Self {
        Self {
            opcode: op as u16,
            operands: [a, b, c],
        }
    }
}

#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash)]
pub struct RegWindow {
    pub start: Reg,
    pub len: u32,
}
#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash)]
pub enum CaptureSource {
    Binding(BindingId),
    Capture(CaptureId),
}
#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash)]
pub enum CallTarget {
    Register(Reg),
    Function(FunctionId),
    Native(NativeId),
    /// Resolve the named member on the receiver at the call site.
    Member { receiver: Reg, name: SymbolId },
}
#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash)]
pub enum Arguments {
    Window(RegWindow),
    Packed(Reg),
}
#[derive(Clone, Debug, PartialEq, Eq, Hash)]
pub struct NamedArg {
    pub name: SymbolId,
    pub offset: u32,
}
#[derive(Clone, Debug, PartialEq, Eq, Hash)]
pub struct CallDesc {
    pub target: CallTarget,
    pub arguments: Arguments,
    pub names: Vec<NamedArg>,
    /// Checks positional arguments; CheckType validates the result at the caller.
    pub contract: Option<TypeId>,
}
#[derive(Clone, Debug, PartialEq, Eq, Hash)]
pub struct ClassField {
    pub name: SymbolId,
    pub ty: TypeId,
    pub mutable: bool,
    pub is_static: bool,
    pub initializer: Option<FunctionId>,
    pub captures: Vec<CaptureSource>,
}
#[derive(Clone, Debug, PartialEq, Eq, Hash)]
pub struct ClassMethod {
    pub name: SymbolId,
    pub function: FunctionId,
    pub is_static: bool,
    pub captures: Vec<CaptureSource>,
}
#[derive(Clone, Debug, PartialEq, Eq, Hash)]
pub struct ClassDesc {
    pub nominal: Option<TypeId>,
    pub base: Option<Reg>,
    pub fields: Vec<ClassField>,
    pub methods: Vec<ClassMethod>,
}
/// Pattern nodes form a backwards-referenced DAG; matching uses explicit VM stages.
#[derive(Clone, Debug, PartialEq, Eq, Hash)]
pub enum PatternNode {
    Wildcard,
    Bind {
        name: SymbolId,
        output: Reg,
    },
    Literal(ConstId),
    Tuple {
        items: Vec<u32>,
        rest: Option<u32>,
    },
    Array {
        items: Vec<u32>,
        rest: Option<u32>,
    },
    Object {
        fields: Vec<PatternField>,
        rest: Option<u32>,
    },
    Is {
        node: u32,
        ty: TypeId,
    },
    Or {
        left: u32,
        right: u32,
    },
}
#[derive(Clone, Debug, PartialEq, Eq, Hash)]
pub struct PatternField {
    pub name: SymbolId,
    pub node: u32,
    pub default: Option<FunctionId>,
    pub captures: Vec<CaptureSource>,
}
#[derive(Clone, Debug, PartialEq, Eq, Hash)]
pub struct PatternDesc {
    pub nodes: Vec<PatternNode>,
    pub root: u32,
}
/// One source in the evaluation order of a dictionary literal with spreads.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash)]
pub enum DictSource {
    /// Registers holding a key and its value.
    Pair([Reg; 2]),
    /// Register holding the spread snapshot.
    Spread(Reg),
}
#[derive(Clone, Debug, PartialEq, Eq, Hash)]
pub enum Descriptor {
    Global {
        module: ModuleId,
        global: GlobalId,
    },
    Closure {
        function: FunctionId,
        captures: Vec<CaptureSource>,
    },
    Call(CallDesc),
    Sequence(RegWindow, Option<TypeId>),
    Dict(Vec<[Reg; 2]>),
    DictSources(Vec<DictSource>),
    /// A fresh collection built from scalar constants. Tables use string or integer keys in source order.
    Literal {
        keys: Vec<ConstId>,
        values: Vec<ConstId>,
        item: Option<TypeId>,
    },
    Class(ClassId),
    Super {
        base: Reg,
        member: SymbolId,
    },
    Property {
        key: Reg,
        writable: bool,
    },
    /// A read-only numeric property with coefficients evaluated at the binding site.
    NumericProperty {
        key: Reg,
        scale: Reg,
        offset: Reg,
    },
    Pattern(PatternDesc),
    Spawn {
        call: CallDesc,
        owner: Reg,
    },
}
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum DescriptorKind {
    Global,
    Closure,
    Call,
    Sequence,
    Dict,
    ConstTable,
    ConstArray,
    Class,
    Super,
    Property,
    Pattern,
    Spawn,
}
impl Descriptor {
    pub fn kind(&self) -> DescriptorKind {
        match self {
            Self::Global { .. } => DescriptorKind::Global,
            Self::Closure { .. } => DescriptorKind::Closure,
            Self::Call(_) => DescriptorKind::Call,
            Self::Sequence(..) => DescriptorKind::Sequence,
            Self::Dict(_) | Self::DictSources(_) => DescriptorKind::Dict,
            Self::Literal { keys, .. } if keys.is_empty() => DescriptorKind::ConstArray,
            Self::Literal { .. } => DescriptorKind::ConstTable,
            Self::Class(_) => DescriptorKind::Class,
            Self::Super { .. } => DescriptorKind::Super,
            Self::Property { .. } | Self::NumericProperty { .. } => DescriptorKind::Property,
            Self::Pattern(_) => DescriptorKind::Pattern,
            Self::Spawn { .. } => DescriptorKind::Spawn,
        }
    }
}
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct PcRange {
    pub start: Pc,
    pub end: Pc,
}
impl PcRange {
    pub fn contains(self, pc: Pc) -> bool {
        self.start <= pc && pc < self.end
    }
}
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct CatchRegion {
    pub range: PcRange,
    pub exception: Reg,
}
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct ExceptionRegion {
    pub protected: PcRange,
    pub catch: Option<CatchRegion>,
    pub finally: Option<PcRange>,
}
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct SourceFile {
    pub path: SymbolId,
    pub text: String,
}
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct SourceSpan {
    pub file: SourceId,
    pub start: u32,
    pub end: u32,
}
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct SourceMapEntry {
    pub pc: Pc,
    pub span: SourceSpan,
}

/// Dispatcher/host supplied capabilities. Empty opcodes mean no execution support.
#[derive(Clone, Debug, Default)]
pub struct RuntimeSupport {
    pub opcodes: Vec<super::Opcode>,
    pub capabilities: Vec<String>,
    /// Trusted support for exactly the program's registrations, in NativeId order.
    /// The VM checks each slot's symbol, ABI, signature and capabilities.
    pub natives: Vec<NativeSupport>,
    /// Trusted nominal host declarations, supplied independently of the package.
    pub host_types: Vec<crate::HostTypeSupport>,
}
#[derive(Clone, Debug)]
pub struct NativeSupport {
    pub symbol: String,
    pub abi_version: u32,
    /// Exact signature including parameter mutability and effect contract.
    /// The trusted adapter resolves parameter names and types against this
    /// program's dictionaries using its independent native registration metadata.
    /// Copying an untrusted package signature is not registry validation.
    pub signature: Signature,
    /// Required by the trusted host registration, independent of package claims.
    pub required_capabilities: Vec<String>,
    /// Trusted read-only implementation, independent of bytecode effects.
    pub read_only_leaf: Option<ReadOnlyLeaf>,
}

/// A bounded, allocation-free scalar computation registered by the host.
/// The implementation may read the supplied heap and arguments, but must not
/// access external state, allocate, invoke script, or wait. `Some` returns a
/// scalar Value; `None` delegates error handling to the ordinary native entry.
/// Parameter preparation and return checking remain the VM's responsibility.
/// This metadata is rebuilt from trusted registrations when restoring a VM.
#[derive(Clone, Copy, Debug)]
pub struct ReadOnlyLeaf {
    /// Nonzero work charged to the current VM slice before invocation.
    pub work: u32,
    /// Borrow current rooted arguments for the duration of this computation.
    pub invoke: fn(&crate::Heap, &[crate::Value]) -> Option<crate::Value>,
}
