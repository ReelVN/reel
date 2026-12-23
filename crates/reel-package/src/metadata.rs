use super::{Budget, Error, ErrorKind, Limits, digest, require};
use aside_vm::bytecode as bc;
use serde::{Deserialize, Serialize};
use std::collections::{BTreeMap, BTreeSet};

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct Metadata {
    pub schema_version: u32,
    pub bytecode_blake3: String,
    pub language_version: u32,
    pub bytecode_version: u32,
    pub host_abi_version: u32,
    pub content_version: u64,
    pub modules: Vec<ModuleMetadata>,
    pub initialization_order: Vec<u32>,
    pub initializer: Initializer,
    #[serde(deserialize_with = "required_option")]
    pub game_entry: Option<GameEntry>,
}

/// Indexed only by verified bytecode module IDs. The initializer consumes
/// each source record once after the entry has been checked.
#[derive(Clone, Copy, Default)]
struct ModuleSlot<'a> {
    bindings: usize,
    source: Option<&'a ModuleMetadata>,
}

impl Metadata {
    pub(crate) fn validate(
        &self,
        program: &bc::VerifiedProgram,
        bytecode_hash: blake3::Hash,
        limits: Limits,
        budget: &mut Budget,
    ) -> Result<(), Error> {
        use ErrorKind::Metadata as Invalid;
        let p = program.package();
        require(
            self.schema_version == 1,
            ErrorKind::Version,
            "unsupported metadata schema",
        )?;
        require(
            self.bytecode_blake3 == bytecode_hash.to_hex().as_str(),
            ErrorKind::Integrity,
            "metadata refers to different bytecode",
        )?;
        require(
            self.language_version == p.language_version
                && self.bytecode_version == p.format_version
                && self.host_abi_version == p.host_abi_version
                && self.content_version == p.content_version,
            Invalid,
            "metadata/B01 version mismatch",
        )?;
        require(
            !program.writes_linked_globals(),
            Invalid,
            "linked declaration binding is initialized or written by code",
        )?;
        require(
            !self.modules.is_empty() && self.initialization_order.len() == self.modules.len(),
            Invalid,
            "initialization order does not cover source modules",
        )?;

        budget.charge(p.modules.len())?;
        budget.charge(p.functions.len())?;
        budget.charge(p.sources.len())?;
        let mut modules = vec![ModuleSlot::default(); p.modules.len()];
        for function in &p.functions {
            let slot = &mut modules[function.module.index()];
            slot.bindings = slot
                .bindings
                .checked_add(function.bindings.len())
                .ok_or_else(|| Error::new(ErrorKind::Limit, "module binding count overflow"))?;
        }

        let mut sources = vec![false; p.sources.len()];
        let mut remaining_records = limits.max_metadata_records;
        let mut remaining_symbols = limits.max_source_symbols;
        for module in &self.modules {
            let records = module.record_count()?;
            require(
                records <= remaining_records && module.symbol_count <= remaining_symbols,
                ErrorKind::Limit,
                "project metadata budget exceeded",
            )?;
            remaining_records -= records;
            remaining_symbols -= module.symbol_count;

            let slot = modules
                .get_mut(module.module_id as usize)
                .ok_or_else(|| Error::new(Invalid, "code module is missing"))?;
            require(
                module.module_id != self.initializer.module_id,
                Invalid,
                "project initializer cannot be a source module",
            )?;
            require(
                slot.source.replace(module).is_none(),
                Invalid,
                "duplicate code module metadata",
            )?;
            if let Some(debug) = &module.debug {
                let index = debug.source_id as usize;
                require(
                    index < sources.len() && !sources[index],
                    Invalid,
                    "missing or duplicate source file metadata",
                )?;
                sources[index] = true;
            }
            module.validate(p, budget, records, slot.bindings)?;
        }
        require(
            sources.into_iter().all(|covered| covered),
            Invalid,
            "source files are not covered by debug metadata",
        )?;
        for (index, module) in p.modules.iter().enumerate() {
            require(
                module.initializer.is_none()
                    || index as u32 == self.initializer.module_id
                    || modules[index].source.is_some(),
                Invalid,
                "source module metadata is missing",
            )?;
        }
        if let Some(entry) = &self.game_entry {
            let module = modules
                .get(entry.module_id as usize)
                .and_then(|slot| slot.source)
                .ok_or_else(|| Error::new(Invalid, "entry module metadata missing"))?;
            let declaration = module
                .declarations
                .get(entry.declaration_index as usize)
                .ok_or_else(|| Error::new(Invalid, "entry declaration out of range"))?;
            require(
                entry.function_id == declaration.function_id
                    && entry.function_id != module.initializer.function_id,
                Invalid,
                "game entry mapping mismatch",
            )?;
            let function = &p.functions[entry.function_id as usize];
            let signature = &p.signatures[function.signature.index()];
            require(
                function.kind == bc::FunctionKind::Plain
                    && function.context == bc::Context::Ordinary
                    && function.captures.is_empty()
                    && signature.parameters.iter().all(|p| p.default.is_some()),
                Invalid,
                "game entry requires Ordinary plain, capture-free function with zero required arguments",
            )?;
        }
        self.validate_initializer(p, &mut modules, budget)
    }

    fn validate_initializer(
        &self,
        p: &bc::RuntimePackage,
        modules: &mut [ModuleSlot<'_>],
        budget: &mut Budget,
    ) -> Result<(), Error> {
        use ErrorKind::Metadata as Invalid;
        let init = p
            .functions
            .get(self.initializer.function_id as usize)
            .ok_or_else(|| Error::new(Invalid, "initializer out of range"))?;
        let root = p
            .modules
            .get(self.initializer.module_id as usize)
            .ok_or_else(|| Error::new(Invalid, "initializer module missing"))?;
        require(
            init.module.0 == self.initializer.module_id
                && root.initializer == Some(bc::FunctionId(self.initializer.function_id))
                && p.symbols[root.path.index()] == "aside::project"
                && root.globals.is_empty()
                && root.imports.is_empty()
                && root.exports.is_empty(),
            Invalid,
            "invalid project initializer module",
        )?;
        require(
            init.code.len() == self.initialization_order.len() + 2
                && init.descriptors.len() == self.initialization_order.len()
                && init.register_count == 1
                && init.bindings.is_empty()
                && init.regions.is_empty(),
            Invalid,
            "invalid project initializer structure",
        )?;
        let mut instructions = init.code.iter();
        for (index, &module) in self.initialization_order.iter().enumerate() {
            budget.charge(1)?;
            // The order has exactly as many entries as there are distinct
            // source modules. Taking each slot rejects repeats and missing IDs.
            let source = modules
                .get_mut(module as usize)
                .and_then(|slot| slot.source.take())
                .ok_or_else(|| {
                    Error::new(
                        Invalid,
                        "initialization order does not cover source modules",
                    )
                })?;
            let target = bc::FunctionId(source.initializer.function_id);
            require(
                instructions.next().transpose()?
                    == Some(bc::Instruction::new(bc::Opcode::Call, 0, index as u32, 0))
                    && init.descriptors[index]
                        == bc::Descriptor::Call(bc::CallDesc {
                            contract: None,
                            target: bc::CallTarget::Function(target),
                            arguments: bc::Arguments::Window(bc::RegWindow {
                                start: bc::Reg(0),
                                len: 0,
                            }),
                            names: Vec::new(),
                        }),
                Invalid,
                "project initializer order differs from metadata",
            )?;
        }
        let load = instructions.next().expect("validated initializer length")?;
        require(
            load.opcode == bc::Opcode::LoadConst as u16
                && load.flags == 0
                && load.operands[0] == 0
                && load.operands[2] == 0
                && p.constants[load.operands[1] as usize] == bc::Const::Null
                && instructions.next().transpose()?
                    == Some(bc::Instruction::new(bc::Opcode::Return, 0, 0, 0)),
            Invalid,
            "project initializer terminal differs",
        )?;
        Ok(())
    }
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct ModuleMetadata {
    pub module_id: u32,
    pub canonical_path: String,
    pub source_version: String,
    #[serde(deserialize_with = "required_option")]
    pub debug: Option<ModuleDebug>,
    pub symbol_count: u32,
    pub initializer: Initializer,
    pub functions: Vec<FunctionMetadata>,
    pub bindings: Vec<BindingIdentity>,
    pub globals: Vec<GlobalIdentity>,
    pub declarations: Vec<Declaration>,
}

/// Optional author locations. Runtime declaration and binding identities stay
/// in ModuleMetadata and are validated with or without this record.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct ModuleDebug {
    pub source_id: u32,
    pub source_blake3: String,
    pub source_span: Span,
    /// Same order as ModuleMetadata::declarations.
    pub declaration_spans: Vec<Span>,
}
fn required_option<'de, D: serde::Deserializer<'de>, T: Deserialize<'de>>(
    d: D,
) -> Result<Option<T>, D::Error> {
    Option::<T>::deserialize(d)
}
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct Span {
    pub start: u32,
    pub end: u32,
}
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct Initializer {
    pub module_id: u32,
    pub function_id: u32,
}
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct GameEntry {
    pub module_id: u32,
    pub declaration_index: u32,
    pub function_id: u32,
}
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct DeclaredContext {
    pub no_wait: bool,
    pub init: bool,
    pub derived: bool,
}
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct FunctionMetadata {
    // Array index is the source FunctionId. Initializer and thunks are excluded.
    pub output: Option<u32>,
    pub declared_context: DeclaredContext,
    pub known_wait: bool,
    pub dynamic_calls: bool,
}
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct BindingIdentity {
    pub function: u32,
    pub binding: u32,
    pub source: u32,
}
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct GlobalIdentity {
    pub global: u32,
    pub source: u32,
}
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct Declaration {
    pub name: String,
    pub source_symbol_id: u32,
    pub source_function_id: u32,
    pub global_id: u32,
    pub function_id: u32,
}

impl ModuleMetadata {
    fn record_count(&self) -> Result<usize, Error> {
        [
            self.functions.len(),
            self.bindings.len(),
            self.globals.len(),
            self.declarations.len(),
            self.debug.as_ref().map_or(0, |d| d.declaration_spans.len()),
        ]
        .into_iter()
        .try_fold(0usize, usize::checked_add)
        .ok_or_else(|| Error::new(ErrorKind::Limit, "metadata record count overflow"))
    }

    fn validate(
        &self,
        p: &bc::RuntimePackage,
        budget: &mut Budget,
        records: usize,
        binding_count: usize,
    ) -> Result<(), Error> {
        use ErrorKind::{Limit, Metadata as Invalid};
        // Prepay mapping checks and tree comparisons, including adversarial
        // long common prefixes in declaration names. No all-pairs lookup.
        let log = (usize::BITS - records.max(1).leading_zeros()) as usize + 1;
        let max_name = self
            .declarations
            .iter()
            .map(|d| d.name.len())
            .max()
            .unwrap_or(0);
        let work = records
            .checked_mul(log)
            .and_then(|n| n.checked_mul(16))
            .and_then(|n| {
                self.declarations
                    .len()
                    .checked_mul(max_name + 1)
                    .and_then(|v| v.checked_mul(log))
                    .and_then(|v| n.checked_add(v))
            })
            .ok_or_else(|| Error::new(Limit, "metadata work overflow"))?;
        budget.charge(work)?;
        let module = &p.modules[self.module_id as usize];
        require(
            p.symbols[module.path.index()] == self.canonical_path,
            Invalid,
            "module path mismatch",
        )?;
        require(
            !self.source_version.is_empty(),
            Invalid,
            "source version is empty",
        )?;
        if let Some(debug) = &self.debug {
            let source = &p.sources[debug.source_id as usize];
            budget.charge(source.text.len() + debug.declaration_spans.len())?;
            require(
                debug.source_blake3 == digest(source.text.as_bytes()),
                Invalid,
                "source content mismatch",
            )?;
            require(
                debug.source_span.start == 0 && debug.source_span.end as usize == source.text.len(),
                Invalid,
                "module source span mismatch",
            )?;
            require(
                debug.declaration_spans.len() == self.declarations.len(),
                Invalid,
                "debug locations do not cover declarations",
            )?;
            for &span in &debug.declaration_spans {
                validate_span(span, &source.text)?;
            }
        }
        require(
            self.initializer.module_id == self.module_id
                && module.initializer == Some(bc::FunctionId(self.initializer.function_id)),
            Invalid,
            "initializer mismatch",
        )?;
        let init = p
            .functions
            .get(self.initializer.function_id as usize)
            .ok_or_else(|| Error::new(Invalid, "initializer out of range"))?;
        require(
            init.module.0 == self.module_id
                && init.kind == bc::FunctionKind::Plain
                && init.context == bc::Context::Init
                && init.captures.is_empty(),
            Invalid,
            "invalid initializer contract",
        )?;
        let mut outputs = BTreeSet::new();
        for f in &self.functions {
            let Some(function_id) = f.output else {
                continue;
            };
            let output = p
                .functions
                .get(function_id as usize)
                .ok_or_else(|| Error::new(Invalid, "function mapping out of range"))?;
            let context = &f.declared_context;
            require(
                !(context.derived && context.init),
                Invalid,
                "conflicting declared contexts",
            )?;
            let expected = if context.derived {
                bc::Context::Derived
            } else if context.init {
                bc::Context::Init
            } else if context.no_wait {
                bc::Context::NoWait
            } else {
                bc::Context::Ordinary
            };
            require(
                output.module.0 == self.module_id
                    && output.kind == bc::FunctionKind::Plain
                    && output.context == expected
                    && function_id != self.initializer.function_id
                    && outputs.insert(function_id),
                Invalid,
                "invalid/duplicate function mapping",
            )?;
        }
        require(
            self.globals.len() == module.globals.len(),
            Invalid,
            "incomplete global mappings",
        )?;
        let mut globals = vec![None; module.globals.len()];
        let mut global_sources = BTreeSet::new();
        let mut declaration_count = 0;
        for g in &self.globals {
            let index = g.global as usize;
            require(
                index < globals.len()
                    && g.source < self.symbol_count
                    && globals[index].replace(g.source).is_none()
                    && global_sources.insert(g.source),
                Invalid,
                "invalid/duplicate global mapping",
            )?;
            let global = &module.globals[index];
            let Some(function) = global.linked_function else {
                continue;
            };
            let definition = &p.functions[function.index()];
            if definition.kind != bc::FunctionKind::Plain {
                continue;
            }
            require(
                definition.module.0 == self.module_id
                    && definition.name == global.name
                    && definition.captures.is_empty()
                    && !global.mutable,
                Invalid,
                "invalid linked declaration binding",
            )?;
            declaration_count += 1;
        }
        self.validate_bindings(p, binding_count, &global_sources)?;

        let mut names = BTreeSet::new();
        let mut declaration_functions = BTreeSet::new();
        require(
            declaration_count == self.declarations.len(),
            Invalid,
            "declarations do not cover linked module functions",
        )?;
        for d in &self.declarations {
            let f = self
                .functions
                .get(d.source_function_id as usize)
                .ok_or_else(|| Error::new(Invalid, "declaration source function out of range"))?;
            let global = module
                .globals
                .get(d.global_id as usize)
                .ok_or_else(|| Error::new(Invalid, "declaration global out of range"))?;
            // Every declaration must consume a different mapped global and
            // point to its plain function. Equal totals then prove coverage.
            require(
                f.output == Some(d.function_id)
                    && globals[d.global_id as usize].take() == Some(d.source_symbol_id),
                Invalid,
                "declaration identity mismatch",
            )?;
            require(
                global.linked_function == Some(bc::FunctionId(d.function_id)),
                Invalid,
                "declaration does not match linked B01 global/function binding",
            )?;
            require(
                p.symbols[global.name.index()] == d.name
                    && names.insert(&d.name)
                    && declaration_functions.insert(d.function_id),
                Invalid,
                "declaration/B01 name mismatch or duplicate declaration",
            )?;
        }
        Ok(())
    }

    fn validate_bindings(
        &self,
        p: &bc::RuntimePackage,
        binding_count: usize,
        global_sources: &BTreeSet<u32>,
    ) -> Result<(), Error> {
        use ErrorKind::Metadata as Invalid;
        let mut bindings = BTreeSet::new();
        let mut function_symbols = BTreeSet::new();
        let mut symbol_contracts = BTreeMap::new();
        for b in &self.bindings {
            let function = p
                .functions
                .get(b.function as usize)
                .ok_or_else(|| Error::new(Invalid, "binding function out of range"))?;
            require(
                function.module.0 == self.module_id
                    && (b.binding as usize) < function.bindings.len()
                    && b.source < self.symbol_count
                    && bindings.insert((b.function, b.binding))
                    && function_symbols.insert((b.function, b.source))
                    && !global_sources.contains(&b.source),
                Invalid,
                "invalid/duplicate binding mapping",
            )?;
            let def = &function.bindings[b.binding as usize];
            let contract = (def.name, def.ty, def.mutable);
            require(
                symbol_contracts
                    .insert(b.source, contract)
                    .is_none_or(|old| old == contract),
                Invalid,
                "source binding identity changes name/type/mutability across functions",
            )?;
        }
        require(
            bindings.len() == binding_count,
            Invalid,
            "incomplete binding mappings",
        )
    }
}
fn validate_span(span: Span, source: &str) -> Result<(), Error> {
    require(
        span.start <= span.end
            && span.end as usize <= source.len()
            && source.is_char_boundary(span.start as usize)
            && source.is_char_boundary(span.end as usize),
        ErrorKind::Metadata,
        "invalid declaration source span",
    )
}
