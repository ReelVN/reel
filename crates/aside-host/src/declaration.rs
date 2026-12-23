use aside_compiler::semantic::{
    CallEffect, ExternalParameter, ExternalSignature, ExternalSymbol, SymbolReference, TypeHint,
};
use aside_vm::bytecode::{
    self as bc, BuiltinType, Effects, NativeSupport, Parameter, RuntimeSupport, Signature, TypeDef,
    TypeId,
};
pub use aside_vm::{HostMethodSupport, HostTypeSupport};
use std::collections::HashMap;

#[cfg(feature = "compiler")]
mod compile;
#[cfg(feature = "compiler")]
pub use compile::*;

/// A trusted native declaration could not be resolved against the compiled package.
#[derive(Clone, Debug, PartialEq, Eq)]
pub enum DeclarationError {
    /// The program's external text constants have not been bound.
    UnboundTextPool,
    /// A host supplied two contracts for the same symbol.
    DuplicateNative(String),
    /// The host lacks the program's requested symbol or ABI version.
    Unavailable {
        symbol: String,
        required: u32,
        available: Option<u32>,
    },
    /// An independently declared name, type or literal could not be resolved.
    Signature {
        symbol: String,
        abi_version: u32,
        detail: String,
    },
}
impl std::fmt::Display for DeclarationError {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        match self {
            Self::UnboundTextPool => f.write_str("native defaults require a bound text pool"),
            Self::DuplicateNative(symbol) => write!(f, "duplicate host native {symbol}"),
            Self::Unavailable {
                symbol,
                required,
                available,
            } => {
                write!(f, "program requires native {symbol}@{required}, ")?;
                match available {
                    Some(version) => write!(f, "host provides {symbol}@{version}"),
                    None => f.write_str("host has no such registration"),
                }
            }
            Self::Signature {
                symbol,
                abi_version,
                detail,
            } => {
                write!(f, "native {symbol}@{abi_version} {detail}")
            }
        }
    }
}
impl std::error::Error for DeclarationError {}
/// A fixed native parameter with an optional literal default.
/// Native defaults share immutable bytecode constants across calls.
#[derive(Clone, Debug)]
pub struct NativeParameter {
    pub name: String,
    pub ty: BuiltinType,
    pub default: Option<bc::Const>,
}

/// The host's independent description of a native function.
/// During loading the VM compares the compiled signature, defaults, effects,
/// and capabilities against this declaration.
#[derive(Clone, Debug)]
pub struct NativeContract {
    /// Fully qualified name such as `sample::add`.
    pub symbol: String,
    pub abi_version: u32,
    pub parameters: Vec<NativeParameter>,
    /// Name of the fresh array containing remaining positional arguments.
    pub rest: Option<String>,
    pub result: BuiltinType,
    pub effects: Effects,
    pub required_capabilities: Vec<String>,
    /// Trusted scalar computation executed within the VM's work budget.
    pub read_only_leaf: Option<bc::ReadOnlyLeaf>,
    /// Opt into the VM's standard scheduled derived-commit continuation.
    /// Uses the atomic host-operation cost documented by `NativeSupport`.
    pub standard_derived_commit: bool,
}

impl NativeContract {
    /// Identify this function by module, exported name, and ABI version.
    pub fn reference(&self) -> SymbolReference {
        reference(&self.symbol, self.abi_version)
    }
    /// Project the runtime contract into a signature for source analysis.
    pub fn external(&self) -> ExternalSymbol {
        let reference = self.reference();
        let pure = self.effects.0 & (Effects::HOST | Effects::WAIT | Effects::WRITE) == 0;
        ExternalSymbol::function(
            reference.export.as_ref().unwrap(),
            ExternalSignature {
                parameters: self
                    .parameters
                    .iter()
                    .map(|p| ExternalParameter {
                        name: p.name.clone(),
                        ty: hint(&p.ty),
                        mutable: false,
                        default: p.default.is_some(),
                        rest: false,
                    })
                    .chain(self.rest.iter().map(|name| ExternalParameter {
                        name: name.clone(),
                        ty: hint(&BuiltinType::Array),
                        mutable: false,
                        default: false,
                        rest: true,
                    }))
                    .collect(),
                result: hint(&self.result),
                result_cases: Vec::new(),
                result_parameter: None,
                effect: if self.effects.0 & Effects::WAIT == 0 {
                    CallEffect::NoWait
                } else {
                    CallEffect::MayWait
                },
                init_safe: Some(pure),
                derived_safe: Some(pure),
            },
        )
        .with_reference(reference)
    }
}

/// Resolve trusted declarations into the program's NativeId order. The host may
/// register a superset in any order. The VM independently checks the resulting
/// signatures, effects and capabilities before execution.
pub fn runtime_support(
    program: &bc::VerifiedProgram,
    contracts: &[NativeContract],
    types: &[HostTypeSupport],
    capabilities: &[String],
) -> Result<RuntimeSupport, DeclarationError> {
    program
        .require_text_pool()
        .map_err(|_| DeclarationError::UnboundTextPool)?;
    let mut trusted = HashMap::with_capacity(contracts.len());
    for contract in contracts {
        if trusted.insert(contract.symbol.as_str(), contract).is_some() {
            return Err(DeclarationError::DuplicateNative(contract.symbol.clone()));
        }
    }
    let package = program.package();
    // Preserve the canonical first ID even if the package repeats a builtin.
    let mut builtins = HashMap::new();
    for (index, ty) in package.types.iter().enumerate() {
        if let TypeDef::Builtin(builtin) = ty {
            builtins.entry(*builtin).or_insert(TypeId(index as u32));
        }
    }
    let mut natives = Vec::with_capacity(package.natives.len());
    for (_, symbol, native) in program.natives() {
        let registered = trusted.get(symbol).copied();
        let Some(contract) = registered.filter(|c| c.abi_version == native.abi_version) else {
            return Err(DeclarationError::Unavailable {
                symbol: symbol.to_owned(),
                required: native.abi_version,
                available: registered.map(|c| c.abi_version),
            });
        };
        let declared = &package.signatures[native.signature.index()];
        natives.push(NativeSupport {
            symbol: contract.symbol.clone(),
            abi_version: contract.abi_version,
            standard_derived_commit: contract.standard_derived_commit,
            read_only_leaf: contract.read_only_leaf,
            signature: contract.resolve_signature(program, declared, &builtins)?,
            required_capabilities: contract.required_capabilities.clone(),
        });
    }
    Ok(RuntimeSupport {
        opcodes: Vec::new(),
        capabilities: capabilities.to_vec(),
        natives,
        host_types: types.to_vec(),
    })
}

impl NativeContract {
    fn resolve_signature(
        &self,
        program: &bc::VerifiedProgram,
        declared: &Signature,
        builtins: &HashMap<BuiltinType, TypeId>,
    ) -> Result<Signature, DeclarationError> {
        let mismatch = |detail| DeclarationError::Signature {
            symbol: self.symbol.clone(),
            abi_version: self.abi_version,
            detail,
        };
        let ty = |builtin| {
            builtins
                .get(&builtin)
                .copied()
                .ok_or_else(|| mismatch(format!("requires missing builtin type {builtin:?}")))
        };
        let parameter =
            |name: &str, builtin, default: Option<&bc::Const>, slot: Option<&Parameter>| {
                let slot =
                    slot.ok_or_else(|| mismatch(format!("is missing parameter `{name}`")))?;
                let actual = &program.package().symbols[slot.name.index()];
                if actual != name {
                    return Err(mismatch(format!(
                        "has parameter `{actual}` where the host expects `{name}`"
                    )));
                }
                Ok(Parameter {
                    name: slot.name,
                    ty: ty(builtin)?,
                    mutable: false,
                    default: default
                        .map(|value| default_value(program, slot.default, value))
                        .transpose()
                        .map_err(|reason| mismatch(format!("parameter `{name}` {reason}")))?,
                })
            };
        let mut parameters = Vec::with_capacity(self.parameters.len());
        for (index, expected) in self.parameters.iter().enumerate() {
            parameters.push(parameter(
                &expected.name,
                expected.ty,
                expected.default.as_ref(),
                declared.parameters.get(index),
            )?);
        }
        let rest = self
            .rest
            .as_ref()
            .map(|name| parameter(name, BuiltinType::Array, None, declared.rest.as_ref()))
            .transpose()?;
        Ok(Signature {
            parameters,
            rest,
            return_type: ty(self.result)?,
            effects: self.effects,
            property_bag_tail: None,
        })
    }
}

fn default_value(
    program: &bc::VerifiedProgram,
    default: Option<bc::ParameterDefault>,
    value: &bc::Const,
) -> Result<bc::ParameterDefault, &'static str> {
    let default = default.ok_or("is missing its default")?;
    let bc::ParameterDefault::Constant(id) = default else {
        return Err("requires a literal default");
    };
    let valid = match (program.package().constants.get(id.index()), value) {
        (Some(bc::Const::Utf8(_) | bc::Const::Text { .. }), bc::Const::Utf8(expected)) => {
            program.constant_bytes(id) == Some(expected.as_bytes())
        }
        (actual, _) => actual == Some(value),
    };
    if !valid {
        return Err("has a different default in the host");
    }
    Ok(default)
}

/// Map a runtime type to the source type used by the compiler and editor.
pub fn hint(ty: &bc::BuiltinType) -> TypeHint {
    match ty {
        bc::BuiltinType::Any => TypeHint::Any,
        bc::BuiltinType::Bool => TypeHint::Bool,
        bc::BuiltinType::Null => TypeHint::Null,
        bc::BuiltinType::String => TypeHint::String,
        bc::BuiltinType::Bytes => TypeHint::Named("Bytes".into()),
        bc::BuiltinType::Array => TypeHint::Array,
        bc::BuiltinType::Int => TypeHint::Int,
        bc::BuiltinType::Float => TypeHint::Float,
        bc::BuiltinType::Dict => TypeHint::Dict,
        bc::BuiltinType::Closure => TypeHint::Closure,
        bc::BuiltinType::Future => TypeHint::Future,
        bc::BuiltinType::Generator => TypeHint::Generator,
        bc::BuiltinType::PropertyRef => TypeHint::Named("Binding".into()),
        bc::BuiltinType::Tuple => TypeHint::Named("tuple".into()),
        bc::BuiltinType::Class
        | bc::BuiltinType::Instance
        | bc::BuiltinType::Thread
        | bc::BuiltinType::WeakRef => TypeHint::Any,
    }
}

fn reference(symbol: &str, abi_version: u32) -> SymbolReference {
    let (module, export) = symbol.rsplit_once("::").expect("qualified native symbol");
    SymbolReference {
        module: module.into(),
        version: abi_version.to_string(),
        export: Some(export.into()),
    }
}

/// Build shared constant defaults and canonical nominal types from trusted Rust
/// declarations. Runtime loading validates nominal registration relationships.
pub fn seed(
    contracts: &[NativeContract],
    types: &[HostTypeSupport],
    capabilities: &[String],
    content_version: u64,
) -> Result<bc::VerifiedProgram, bc::Error> {
    let mut package = bc::BytecodePackage {
        content_version,
        ..Default::default()
    };
    let mut symbols = HashMap::new();
    let mut defaults = HashMap::new();
    fn symbol<'a>(
        p: &mut bc::BytecodePackage,
        index: &mut HashMap<&'a str, bc::SymbolId>,
        name: &'a str,
    ) -> bc::SymbolId {
        *index.entry(name).or_insert_with(|| {
            let id = bc::SymbolId(p.symbols.len() as u32);
            p.symbols.push(name.into());
            id
        })
    }
    let mut builtins = HashMap::new();
    let mut ty = |package: &mut bc::BytecodePackage, builtin| {
        *builtins.entry(builtin).or_insert_with(|| {
            let id = TypeId(package.types.len() as u32);
            package.types.push(TypeDef::Builtin(builtin));
            id
        })
    };
    let defaults_path = symbol(&mut package, &mut symbols, "aside::host_defaults");
    package.modules.push(bc::ModuleDef {
        path: defaults_path,
        imports: vec![],
        exports: vec![],
        globals: vec![],
        initializer: None,
    });
    let mut modules = HashMap::from([(defaults_path, bc::ModuleId(0))]);
    for declaration in types {
        for method in &declaration.methods {
            symbol(&mut package, &mut symbols, &method.name);
        }
        let (path, name) = declaration.name.rsplit_once("::").ok_or_else(|| {
            bc::Error::new(
                bc::ErrorKind::Signature,
                "host type requires canonical module identity",
            )
        })?;
        let path_symbol = symbol(&mut package, &mut symbols, path);
        let module = *modules.entry(path_symbol).or_insert_with(|| {
            let id = bc::ModuleId(package.modules.len() as u32);
            package.modules.push(bc::ModuleDef {
                path: path_symbol,
                imports: vec![],
                exports: vec![],
                globals: vec![],
                initializer: None,
            });
            id
        });
        let name = symbol(&mut package, &mut symbols, name);
        package.types.push(TypeDef::Named {
            module,
            name,
            version: content_version,
        });
    }
    for contract in contracts {
        if contract
            .symbol
            .rsplit_once("::")
            .is_none_or(|(module, export)| module.is_empty() || export.is_empty())
        {
            return Err(bc::Error::new(
                bc::ErrorKind::Signature,
                format!(
                    "native {} requires a qualified module and export name",
                    contract.symbol
                ),
            ));
        }
        let mut parameters = Vec::with_capacity(contract.parameters.len());
        for parameter in &contract.parameters {
            let parameter_type = ty(&mut package, parameter.ty);
            let default = parameter.default.as_ref().map(|value| {
                bc::ParameterDefault::Constant(crate::literal_defaults::intern(
                    &mut package,
                    &mut defaults,
                    value,
                ))
            });
            parameters.push(bc::Parameter {
                name: symbol(&mut package, &mut symbols, &parameter.name),
                ty: parameter_type,
                mutable: false,
                default,
            });
        }
        let result = ty(&mut package, contract.result);
        let rest = contract.rest.as_ref().map(|name| bc::Parameter {
            name: symbol(&mut package, &mut symbols, name),
            ty: ty(&mut package, BuiltinType::Array),
            mutable: false,
            default: None,
        });
        let signature = bc::SignatureId(package.signatures.len() as u32);
        package.signatures.push(bc::Signature {
            parameters,
            rest,
            return_type: result,
            effects: contract.effects,
            property_bag_tail: None,
        });
        let name = symbol(&mut package, &mut symbols, &contract.symbol);
        let capabilities = contract
            .required_capabilities
            .iter()
            .map(|name| symbol(&mut package, &mut symbols, name))
            .collect();
        // Host objects can bind methods even when source never reads the native
        // name. The compiler reuses these same callable definitions.
        package.functions.push(bc::FunctionDef {
            module: bc::ModuleId(0),
            name,
            kind: bc::FunctionKind::Native(bc::NativeId(package.natives.len() as u32)),
            signature,
            context: bc::Context::Ordinary,
            captures: vec![],
            register_count: 0,
            bindings: vec![],
            descriptors: vec![],
            code: vec![],
            regions: vec![],
            source_map: vec![],
        });
        package.natives.push(bc::NativeDef {
            symbol: name,
            signature,
            abi_version: contract.abi_version,
            capabilities,
        });
    }
    package.capabilities = capabilities
        .iter()
        .map(|name| symbol(&mut package, &mut symbols, name))
        .collect();
    bc::verify(package, bc::Limits::default())
}
