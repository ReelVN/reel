use aside_compiler::semantic::{
    CallEffect, ExternalParameter, ExternalSignature, ExternalSymbol, SymbolReference, TypeHint,
};
use aside_vm::bytecode::{
    self as bc, BuiltinType, Effects, NativeSupport, Parameter, RuntimeSupport, Signature,
    SymbolId, TypeDef, TypeId,
};
pub use aside_vm::{HostMethodSupport, HostTypeSupport};
use std::collections::{HashMap, HashSet};

#[cfg(feature = "compiler")]
mod compile;
#[cfg(feature = "compiler")]
pub use compile::*;

/// A trusted native declaration could not be resolved against the compiled package.
#[derive(Clone, Debug, PartialEq, Eq)]
pub enum DeclarationError {
    Invalid(&'static str),
    MissingParameter { native: String, parameter: String },
}
impl std::fmt::Display for DeclarationError {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        match self {
            Self::Invalid(message) => f.write_str(message),
            Self::MissingParameter { native, parameter } => {
                write!(
                    f,
                    "compiled package lacks parameter `{parameter}` required by `{native}`"
                )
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
        reference(self)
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

/// Resolve independently declared names/types into this package's indices.
/// The VM subsequently checks exact metadata, including mutability/defaults,
/// effects and required capabilities, against every NativeDef.
pub fn runtime_support(
    program: &bc::VerifiedProgram,
    contracts: &[NativeContract],
    types: &[HostTypeSupport],
    capabilities: &[String],
) -> Result<RuntimeSupport, DeclarationError> {
    program
        .require_text_pool()
        .map_err(|_| DeclarationError::Invalid("native defaults require a bound text pool"))?;
    let package = program.package();
    let mut package_natives = HashMap::with_capacity(package.natives.len());
    for native in &package.natives {
        let name = package.symbols[native.symbol.index()].as_str();
        package_natives.entry(name).or_insert(native);
    }
    let mut trusted_names = HashSet::with_capacity(contracts.len());
    let mut natives = Vec::new();
    for contract in contracts {
        if !trusted_names.insert(contract.symbol.as_str()) {
            return Err(DeclarationError::Invalid("duplicate trusted native"));
        }
        // Unused host natives need not have names/types in a smaller package.
        let Some(native) = package_natives.get(contract.symbol.as_str()) else {
            continue;
        };
        let declared = &package.signatures[native.signature.index()];
        let symbol = |name: &str, declared: Option<&Parameter>| {
            if let Some(parameter) = declared
                && package.symbols[parameter.name.index()] == name
            {
                return Ok(parameter.name);
            }
            package
                .symbols
                .iter()
                .position(|s| s == name)
                .map(|i| SymbolId(i as u32))
                .ok_or_else(|| DeclarationError::MissingParameter {
                    native: contract.symbol.clone(),
                    parameter: name.to_owned(),
                })
        };
        let ty = |builtin: &BuiltinType| {
            package
                .types
                .iter()
                .position(|t| t == &TypeDef::Builtin(*builtin))
                .map(|i| TypeId(i as u32))
                .ok_or(DeclarationError::Invalid("native builtin type missing"))
        };
        let parameters = contract
            .parameters
            .iter()
            .enumerate()
            .map(|(index, parameter)| {
                Ok(Parameter {
                    name: symbol(&parameter.name, declared.parameters.get(index))?,
                    ty: ty(&parameter.ty)?,
                    mutable: false,
                    default: parameter
                        .default
                        .as_ref()
                        .map(|value| default_value(program, declared, index, value))
                        .transpose()?,
                })
            })
            .collect::<Result<Vec<_>, DeclarationError>>()?;
        natives.push(NativeSupport {
            symbol: contract.symbol.clone(),
            abi_version: contract.abi_version,
            standard_derived_commit: contract.standard_derived_commit,
            read_only_leaf: contract.read_only_leaf,
            signature: Signature {
                parameters,
                rest: contract
                    .rest
                    .as_ref()
                    .map(|name| {
                        Ok(Parameter {
                            name: symbol(name, declared.rest.as_ref())?,
                            ty: ty(&BuiltinType::Array)?,
                            mutable: false,
                            default: None,
                        })
                    })
                    .transpose()?,
                return_type: ty(&contract.result)?,
                effects: contract.effects,
                property_bag_tail: None,
            },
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

fn default_value(
    program: &bc::VerifiedProgram,
    signature: &bc::Signature,
    index: usize,
    value: &bc::Const,
) -> Result<bc::ParameterDefault, DeclarationError> {
    let package = program.package();
    let default = signature
        .parameters
        .get(index)
        .and_then(|p| p.default)
        .ok_or(DeclarationError::Invalid("native default missing"))?;
    let bc::ParameterDefault::Constant(id) = default else {
        return Err(DeclarationError::Invalid(
            "native literal default must reference a constant",
        ));
    };
    let valid = match (package.constants.get(id.index()), value) {
        (Some(bc::Const::Utf8(_) | bc::Const::Text { .. }), bc::Const::Utf8(expected)) => {
            program.constant_bytes(id) == Some(expected.as_bytes())
        }
        (actual, _) => actual == Some(value),
    };
    if !valid {
        return Err(DeclarationError::Invalid(
            "native default differs from registry",
        ));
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
        bc::BuiltinType::Table => TypeHint::Table,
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

/// Split a fully qualified native symbol into its module and export.
pub fn reference(contract: &NativeContract) -> SymbolReference {
    let (module, export) = contract.symbol.rsplit_once("::").unwrap();
    SymbolReference {
        module: module.into(),
        version: contract.abi_version.to_string(),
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
    use std::collections::HashMap;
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
    fn ty(p: &mut bc::BytecodePackage, builtin: &bc::BuiltinType) -> bc::TypeId {
        let ty = bc::TypeDef::Builtin(*builtin);
        let index = p.types.iter().position(|t| t == &ty).unwrap_or_else(|| {
            p.types.push(ty);
            p.types.len() - 1
        });
        bc::TypeId(index as u32)
    }
    let defaults_path = symbol(&mut package, &mut symbols, "aside::host_defaults");
    package.modules.push(bc::ModuleDef {
        path: defaults_path,
        imports: vec![],
        exports: vec![],
        globals: vec![],
        initializer: None,
    });
    for declaration in types {
        for method in &declaration.methods {
            symbol(&mut package, &mut symbols, &method.name);
        }
        let (path, name) = declaration
            .name
            .rsplit_once("::")
            .ok_or_else(|| bc::Error {
                kind: bc::ErrorKind::Signature,
                offset: None,
                function: None,
                pc: None,
                source: None,
                detail: "host type requires canonical module identity".into(),
            })?;
        let path_symbol = symbol(&mut package, &mut symbols, path);
        let module = package
            .modules
            .iter()
            .position(|module| module.path == path_symbol)
            .unwrap_or_else(|| {
                package.modules.push(bc::ModuleDef {
                    path: path_symbol,
                    imports: vec![],
                    exports: vec![],
                    globals: vec![],
                    initializer: None,
                });
                package.modules.len() - 1
            });
        let name = symbol(&mut package, &mut symbols, name);
        package.types.push(TypeDef::Named {
            module: bc::ModuleId(module as u32),
            name,
            version: content_version,
        });
    }
    for contract in contracts {
        let mut parameters: Vec<bc::Parameter> = Vec::new();
        for parameter in &contract.parameters {
            let parameter_type = ty(&mut package, &parameter.ty);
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
        let result = ty(&mut package, &contract.result);
        let rest = contract.rest.as_ref().map(|name| bc::Parameter {
            name: symbol(&mut package, &mut symbols, name),
            ty: ty(&mut package, &BuiltinType::Array),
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
