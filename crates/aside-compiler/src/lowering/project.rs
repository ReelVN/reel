//! One symbol pool, package and work ledger for the analyzed module graph.
use super::{budget::Budget, build, emit, *};
use crate::{
    hir as h,
    semantic::{ModulePlan, SymbolReference},
};
use std::borrow::Cow;
use std::mem::size_of;

pub(super) struct PackageState {
    pub package: bc::BytecodePackage,
    pub budget: Budget,
}
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(super) struct GlobalTarget {
    pub module: bc::ModuleId,
    pub global: bc::GlobalId,
}
#[derive(Clone, Copy)]
enum Export {
    Local,
    Requested,
    Imported(bc::GlobalId),
}

pub(super) struct ProjectLinks {
    pub module: bc::ModuleId,
    pub imports: Vec<bc::Import>,
    symbols: Vec<Option<GlobalTarget>>,
    nodes: Vec<Option<GlobalTarget>>,
    exports: Vec<Export>,
    pub namespaces: Vec<bool>,
}
impl ProjectLinks {
    pub fn symbol(&self, symbol: h::SymbolId) -> Option<GlobalTarget> {
        self.symbols[symbol.0 as usize]
    }
    pub fn node(&self, node: h::NodeId) -> Option<GlobalTarget> {
        self.nodes[node.0 as usize]
    }
    pub fn export_global(&self, symbol: h::SymbolId) -> Option<bc::GlobalId> {
        match self.exports[symbol.0 as usize] {
            Export::Imported(slot) => Some(slot),
            Export::Local | Export::Requested => None,
        }
    }
    fn release(self, b: &mut Budget) {
        b.release(self.imports);
        b.release(self.symbols);
        b.release(self.nodes);
        b.release(self.exports);
        b.release(self.namespaces);
    }
}

#[derive(Debug)]
pub struct ProjectModule {
    pub module: bc::ModuleId,
    pub source: bc::SourceId,
    pub initializer: bc::FunctionId,
    pub metadata: Metadata,
}
#[derive(Debug)]
pub struct ProjectCompilation {
    pub program: bc::VerifiedProgram,
    /// One stable continuation contract for the fully linked current project.
    pub resume: aside_vm::resume::VerifiedResumeTable,
    pub stats: Stats,
    pub modules: Vec<ProjectModule>,
    pub initializer: bc::FunctionId,
    pub initialization_order: Vec<bc::ModuleId>,
}
#[derive(Debug)]
pub struct ProjectError {
    pub module: String,
    pub error: Box<Error>,
}
impl std::fmt::Display for ProjectError {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        write!(f, "{}: {}", self.module, self.error)
    }
}
impl std::error::Error for ProjectError {}

struct ModuleIndex {
    path: String,
    version: String,
    input: usize,
    module: bc::ModuleId,
}
type BindingIndex = ((u32, u32), GlobalTarget);
struct LinkTables<'a> {
    index: &'a [ModuleIndex],
    bindings: &'a [BindingIndex],
    names: &'a [(&'a str, bc::SymbolId)],
    native_exports: &'a mut Vec<Option<GlobalTarget>>,
    package: &'a mut bc::BytecodePackage,
    seed: &'a bc::VerifiedProgram,
    closure: bc::TypeId,
}

/// Native links retain the exact analyzed registration identities. Source
/// bindings are resolved internally, including reexports and legal SCCs. Each
/// analyzed module is consumed after its bytecode and declaration metadata are emitted.
pub fn compile_project(
    modules: Vec<h::AnalyzedModule>,
    plan: &ModulePlan,
    seed: &bc::VerifiedProgram,
    host_types: &[bc::HostTypeSupport],
    natives: &[Vec<NativeLink<'_>>],
    expansions: &[Vec<CallExpansion>],
    options: Options,
) -> Result<ProjectCompilation, ProjectError> {
    compile_project_with_progress(
        modules,
        plan,
        seed,
        host_types,
        natives,
        expansions,
        options,
        &mut |_| {},
    )
}

/// Run the same pipeline while reporting completed stages and modules.
#[expect(
    clippy::too_many_arguments,
    reason = "preserve the public progress interface"
)]
pub fn compile_project_with_progress(
    modules: Vec<h::AnalyzedModule>,
    plan: &ModulePlan,
    seed: &bc::VerifiedProgram,
    host_types: &[bc::HostTypeSupport],
    natives: &[Vec<NativeLink<'_>>],
    expansions: &[Vec<CallExpansion>],
    options: Options,
    progress: &mut dyn FnMut(crate::Progress),
) -> Result<ProjectCompilation, ProjectError> {
    let mut current = None;
    let mut resume_source = None;
    let mut index = Vec::new();
    let result = (|| -> Result<ProjectCompilation, Box<Error>> {
        progress(crate::Progress {
            stage: crate::ProgressStage::Lower,
            completed: 0,
            total: modules.len(),
        });
        let mut b = Budget::new(options.limits);
        if modules.len() != natives.len() || modules.is_empty() {
            return Err(b.error(
                ErrorKind::LinkContract,
                "project requires one native-link set per source module",
            ));
        }
        if !expansions.is_empty() && expansions.len() != modules.len() {
            return Err(b.error(
                ErrorKind::LinkContract,
                "project requires one expansion set per source module",
            ));
        }
        if seed.package().content_version != options.content_version {
            return Err(b.error(
                ErrorKind::LinkContract,
                "project and trusted seed content versions differ",
            ));
        }
        let mut package = build::clone_seed(seed, &mut b)?;
        let mut inputs = Vec::new();
        b.reserve(&mut inputs, modules.len())?;
        inputs.extend(modules.into_iter().map(Some));
        let mut modules = inputs;
        let owned_names = names(&modules, seed, expansions, &mut package, &mut b)?;
        let mut names = Vec::new();
        b.reserve(&mut names, owned_names.len())?;
        names.extend(
            owned_names
                .iter()
                .map(|(text, symbol)| (text.as_str(), *symbol)),
        );
        let name = |text: &str, b: &mut Budget| name(&names, text, b);
        for (input, module) in modules.iter().enumerate() {
            let module = module.as_ref().expect("unconsumed source module");
            let path = b.string(module.canonical_path())?;
            let version = b.string(module.version())?;
            b.push(
                &mut index,
                ModuleIndex {
                    path,
                    version,
                    input,
                    module: bc::ModuleId(0),
                },
            )?;
        }
        let sort_work = modules
            .iter()
            .map(|m| m.as_ref().unwrap().canonical_path().len() as u64 + 1)
            .sum::<u64>()
            * (usize::BITS - modules.len().leading_zeros() + 1) as u64
            * 8;
        b.work(sort_work)?;
        index.sort_unstable_by(|a, b| a.path.cmp(&b.path));
        for pair in index.windows(2) {
            if pair[0].path == pair[1].path {
                return Err(b.error(ErrorKind::LinkContract, "duplicate source module identity"));
            }
        }
        let any = builtin(&mut package, bc::BuiltinType::Any, &mut b)?;
        let closure = builtin(&mut package, bc::BuiltinType::Closure, &mut b)?;
        let mut bindings = Vec::new();
        for (position, entry) in index.iter_mut().enumerate() {
            current = Some(position);
            entry.module = bc::ModuleId(package.modules.len() as u32);
            let module = modules[entry.input]
                .as_ref()
                .expect("unconsumed source module");
            let mut globals = Vec::new();
            for (_, symbol) in module.symbols().iter().enumerate().filter(|(slot, s)| {
                s.origin == h::BindingOrigin::ModuleGlobal
                    && !module.type_only_symbol(h::SymbolId(*slot as u32))
            }) {
                let symbol_name = name(module.hir().name(symbol.name), &mut b)?;
                let global = bc::GlobalId(globals.len() as u32);
                b.push(
                    &mut globals,
                    bc::GlobalDef {
                        name: symbol_name,
                        ty: any,
                        mutable: symbol.mutable,
                        linked_function: None,
                    },
                )?;
                b.push(
                    &mut bindings,
                    (
                        (entry.module.0, symbol_name.0),
                        GlobalTarget {
                            module: entry.module,
                            global,
                        },
                    ),
                )?;
            }
            let path = name(&entry.path, &mut b)?;
            b.push(
                &mut package.modules,
                bc::ModuleDef {
                    path,
                    globals,
                    imports: Vec::new(),
                    exports: Vec::new(),
                    initializer: None,
                },
            )?;
        }
        b.work(
            bindings.len() as u64
                * (usize::BITS - bindings.len().max(1).leading_zeros() + 1) as u64
                * 8,
        )?;
        bindings.sort_unstable_by_key(|(key, _)| *key);
        // Materialized registrations and reexports belong to the whole package.
        let mut generated = Vec::new();
        let mut native_exports = Vec::new();
        let mut results = Vec::new();
        let mut state = PackageState { package, budget: b };

        for (position, entry) in index.iter().enumerate() {
            current = Some(position);
            let module = modules[entry.input]
                .take()
                .expect("source module lowered once");
            state.budget.span = module.hir().node(h::NodeId(0)).span;
            let supplied = Linkage {
                package: Some(seed),
                natives: &natives[entry.input],
                expansions: expansions.get(entry.input).map_or(&[], Vec::as_slice),
            };
            supplied.validate_natives(&module, &mut state.budget)?;
            let layout = links(
                &module,
                entry.module,
                LinkTables {
                    index: &index,
                    bindings: &bindings,
                    names: &names,
                    native_exports: &mut native_exports,
                    package: &mut state.package,
                    seed,
                    closure,
                },
                &supplied,
                &mut state.budget,
            )?;
            let mut ir = build::lower_prepared(
                &module,
                &supplied,
                options,
                state,
                Cow::Borrowed(&names),
                Some(&layout),
                &mut generated,
            )?;

            emit::write(&mut ir)?;

            let output = ProjectModule {
                module: ir.module,
                source: ir.source,
                initializer: ir.entry,
                metadata: ir.metadata,
            };
            state = PackageState {
                package: ir.package,
                budget: ir.budget,
            };
            layout.release(&mut state.budget);
            state.budget.push(&mut results, output)?;
            progress(crate::Progress {
                stage: crate::ProgressStage::Lower,
                completed: position + 1,
                total: index.len(),
            });
        }

        state.budget.release(generated);
        state.budget.release(native_exports);
        state.budget.release(modules);
        current = None;
        let mut order = Vec::new();
        for path in &plan.initialization_order {
            if let Ok(position) = index.binary_search_by(|entry| entry.path.as_str().cmp(path)) {
                state.budget.push(&mut order, index[position].module)?;
            }
        }
        if order.len() != results.len() {
            return Err(state.budget.error(
                ErrorKind::LinkContract,
                "initialization plan does not cover source modules",
            ));
        }
        let initializer = initializer(&mut state.package, &order, &names, &mut state.budget)?;

        super::constants::intern(&mut state.package, &mut state.budget)?;

        super::signatures::intern(&mut state.package, &mut state.budget)?;

        super::descriptors::intern(&mut state.package, &mut state.budget)?;

        state.budget.work(index.len() as u64)?;
        for entry in &index {
            state
                .budget
                .release_bytes(entry.path.capacity() + entry.version.capacity());
        }
        state.budget.release(std::mem::take(&mut index));
        state.budget.release(bindings);
        state.budget.release(names);
        state.budget.work(owned_names.len() as u64)?;
        for (text, _) in &owned_names {
            state.budget.release_bytes(text.capacity());
        }
        state.budget.release(owned_names);
        let metadata_bytes = results
            .iter()
            .map(|m| m.metadata.capacity_bytes)
            .sum::<usize>()
            + results.capacity() * size_of::<ProjectModule>()
            + order.capacity() * size_of::<bc::ModuleId>();
        progress(crate::Progress {
            stage: crate::ProgressStage::Verify,
            completed: 0,
            total: 1,
        });
        let program =
            state
                .budget
                .verify(state.package, options.bytecode_limits, metadata_bytes)?;
        let resume = super::resume::build(
            &program,
            &results
                .iter()
                .map(|module| &module.metadata)
                .collect::<Vec<_>>(),
            host_types,
            &mut state.budget,
        )
        .inspect_err(|_| {
            resume_source = state.budget.source.and_then(|source| {
                results
                    .iter()
                    .find(|module| module.source == source)
                    .map(|module| {
                        let package = program.package();
                        package.symbols[package.modules[module.module.index()].path.index()].clone()
                    })
            });
        })?;

        progress(crate::Progress {
            stage: crate::ProgressStage::Verify,
            completed: 1,
            total: 1,
        });
        let stats = state.budget.verified_stats(&program, metadata_bytes)?;
        Ok(ProjectCompilation {
            program,
            resume,
            stats,
            modules: results,
            initializer,
            initialization_order: order,
        })
    })();
    result.map_err(|error| ProjectError {
        module: resume_source
            .or_else(|| {
                current
                    .and_then(|position| index.get(position))
                    .map(|entry| entry.path.clone())
            })
            .unwrap_or_else(|| "<project>".into()),
        error,
    })
}

fn names(
    modules: &[Option<h::AnalyzedModule>],
    seed: &bc::VerifiedProgram,
    expansions: &[Vec<CallExpansion>],
    package: &mut bc::BytecodePackage,
    b: &mut Budget,
) -> Result<Vec<(String, bc::SymbolId)>, Box<Error>> {
    let mut names = Vec::new();
    for (i, name) in seed.package().symbols.iter().enumerate() {
        b.push(&mut names, (name.as_str(), Some(bc::SymbolId(i as u32))))?;
    }
    for module in modules.iter().flatten() {
        for name in &module.hir().names {
            b.push(&mut names, (name.as_str(), None))?;
        }
        for name in [module.canonical_path(), module.source_path()] {
            b.push(&mut names, (name, None))?;
        }
    }
    for expansion in expansions.iter().flatten() {
        for argument in &expansion.arguments {
            b.push(&mut names, (argument.name.as_str(), None))?;
        }
    }
    for name in [
        "$module",
        "$closure",
        "$default",
        "children",
        "aside::project",
        "$initialize",
    ] {
        b.push(&mut names, (name, None))?;
    }
    build::sort_names(&mut names, b)?;
    let mut result = Vec::new();
    for &(text, seed) in &names {
        if result
            .last()
            .is_some_and(|(last, _): &(String, bc::SymbolId)| last == text)
        {
            continue;
        }
        let symbol = if let Some(seed) = seed {
            seed
        } else {
            let symbol = bc::SymbolId(package.symbols.len() as u32);
            let owned = b.string(text)?;
            b.push(&mut package.symbols, owned)?;
            symbol
        };
        let text = b.string(text)?;
        b.push(&mut result, (text, symbol))?;
    }
    b.release(names);
    Ok(result)
}
fn name(
    names: &[(&str, bc::SymbolId)],
    text: &str,
    b: &mut Budget,
) -> Result<bc::SymbolId, Box<Error>> {
    let (mut low, mut high) = (0, names.len());
    while low < high {
        let middle = (low + high) / 2;
        match b.compare(names[middle].0, text)? {
            std::cmp::Ordering::Less => low = middle + 1,
            std::cmp::Ordering::Greater => high = middle,
            std::cmp::Ordering::Equal => return Ok(names[middle].1),
        }
    }
    Err(b.error(ErrorKind::InvalidIr, "project name was not interned"))
}
fn builtin(
    p: &mut bc::BytecodePackage,
    ty: bc::BuiltinType,
    b: &mut Budget,
) -> Result<bc::TypeId, Box<Error>> {
    if let Some(index) = p.types.iter().position(|t| *t == bc::TypeDef::Builtin(ty)) {
        return Ok(bc::TypeId(index as u32));
    }
    let index = bc::TypeId(p.types.len() as u32);
    b.push(&mut p.types, bc::TypeDef::Builtin(ty))?;
    Ok(index)
}

fn links(
    m: &h::AnalyzedModule,
    module: bc::ModuleId,
    mut tables: LinkTables<'_>,
    natives: &Linkage<'_>,
    b: &mut Budget,
) -> Result<ProjectLinks, Box<Error>> {
    let mut out = ProjectLinks {
        module,
        imports: Vec::new(),
        symbols: b.filled(m.symbols().len(), None)?,
        nodes: b.filled(m.hir().nodes.len(), None)?,
        exports: b.filled(m.symbols().len(), Export::Local)?,
        namespaces: b.filled(m.symbols().len(), false)?,
    };
    b.work(m.exports().len() as u64 + m.external_bindings().len() as u64)?;
    for &symbol in m.exports() {
        out.exports[symbol.0 as usize] = Export::Requested;
    }
    for binding in m
        .external_bindings()
        .iter()
        .filter(|binding| binding.kind == h::ExternalBindingKind::Reference)
    {
        let Some(reference) = binding.descriptor.reference.as_deref() else {
            continue;
        };
        if binding.descriptor.namespace.is_some() {
            if let ExternalTarget::Symbol(symbol) = binding.target {
                out.namespaces[symbol.0 as usize] = true;
            }
            continue;
        }
        b.span = binding.target.span(m).expect("analyzed binding");
        let comparisons = usize::BITS - tables.index.len().leading_zeros() + 1;
        b.work((reference.module.len() as u64 + 1) * u64::from(comparisons))?;
        let target = match tables
            .index
            .binary_search_by(|entry| entry.path.as_str().cmp(&reference.module))
        {
            Ok(position) => source_binding(
                reference,
                &tables.index[position],
                tables.bindings,
                tables.names,
                b,
            )?,
            Err(_) => {
                let ExternalTarget::Symbol(symbol) = binding.target else {
                    continue;
                };
                if !matches!(out.exports[symbol.0 as usize], Export::Requested) {
                    continue;
                }
                let native = natives.native(binding.target, b)?.ok_or_else(|| {
                    b.error(
                        ErrorKind::MissingLink,
                        "reexport has no linked source or native",
                    )
                })?;
                tables.native_export(native, b)?
            }
        };
        match binding.target {
            ExternalTarget::Symbol(symbol) => {
                out.symbols[symbol.0 as usize] = Some(target);
                let local_name = name(
                    tables.names,
                    m.hir().name(m.symbols()[symbol.0 as usize].name),
                    b,
                )?;
                let package = &tables.package;
                let target_name =
                    package.modules[target.module.index()].globals[target.global.index()].name;
                let slot = bc::GlobalId(
                    package.modules[module.index()].globals.len() as u32 + out.imports.len() as u32,
                );
                b.push(
                    &mut out.imports,
                    bc::Import {
                        name: local_name,
                        module: target.module,
                        export: target_name,
                        content_version: package.content_version,
                    },
                )?;
                if matches!(out.exports[symbol.0 as usize], Export::Requested) {
                    out.exports[symbol.0 as usize] = Export::Imported(slot);
                }
            }
            ExternalTarget::Node(node) => out.nodes[node.0 as usize] = Some(target),
        }
    }
    Ok(out)
}
impl LinkTables<'_> {
    fn native_export(
        &mut self,
        native: bc::NativeId,
        b: &mut Budget,
    ) -> Result<GlobalTarget, Box<Error>> {
        if self.native_exports.is_empty() {
            *self.native_exports = b.filled(self.package.natives.len(), None)?;
        }
        if let Some(target) = self.native_exports[native.index()] {
            return Ok(target);
        }
        let function = self.seed.native_function(native).ok_or_else(|| {
            b.error(
                ErrorKind::MissingLink,
                "native reexport has no prepared callable",
            )
        })?;
        let module = self.package.functions[function.index()].module;
        let name = self.package.natives[native.index()].symbol;
        let owner = &mut self.package.modules[module.index()];
        let global = bc::GlobalId(owner.globals.len() as u32);
        b.push(
            &mut owner.globals,
            bc::GlobalDef {
                name,
                ty: self.closure,
                mutable: false,
                linked_function: Some(function),
            },
        )?;
        b.push(&mut owner.exports, bc::Export { name, global })?;
        let target = GlobalTarget { module, global };
        self.native_exports[native.index()] = Some(target);
        Ok(target)
    }
}

fn source_binding(
    reference: &SymbolReference,
    entry: &ModuleIndex,
    bindings: &[BindingIndex],
    names: &[(&str, bc::SymbolId)],
    b: &mut Budget,
) -> Result<GlobalTarget, Box<Error>> {
    if !b.compare(&reference.version, &entry.version)?.is_eq() {
        return Err(b.error(
            ErrorKind::LinkContract,
            "source import version differs from analyzed module",
        ));
    }
    let export = reference.export.as_deref().ok_or_else(|| {
        b.error(
            ErrorKind::LinkContract,
            "source value has no declaration identity",
        )
    })?;
    let symbol = name(names, export, b)?;
    b.work((usize::BITS - bindings.len().max(1).leading_zeros() + 1) as u64)?;
    bindings
        .binary_search_by_key(&(entry.module.0, symbol.0), |(key, _)| *key)
        .map(|index| bindings[index].1)
        .map_err(|_| {
            b.error(
                ErrorKind::MissingLink,
                "source import has no declared global",
            )
        })
}

fn initializer(
    p: &mut bc::BytecodePackage,
    order: &[bc::ModuleId],
    names: &[(&str, bc::SymbolId)],
    b: &mut Budget,
) -> Result<bc::FunctionId, Box<Error>> {
    let module = bc::ModuleId(p.modules.len() as u32);
    let function = bc::FunctionId(p.functions.len() as u32);
    let ty = builtin(p, bc::BuiltinType::Null, b)?;
    let signature = bc::SignatureId(p.signatures.len() as u32);
    b.push(
        &mut p.signatures,
        bc::Signature {
            parameters: Vec::new(),
            rest: None,
            return_type: ty,
            effects: bc::Effects(bc::Effects::ALL.0 & !bc::Effects::WAIT),
            property_bag_tail: None,
        },
    )?;
    let mut descriptors = Vec::new();
    let mut code = Vec::new();
    for &source in order {
        let initializer = p.modules[source.index()]
            .initializer
            .ok_or_else(|| b.error(ErrorKind::InvalidIr, "source module has no initializer"))?;
        let descriptor = descriptors.len() as u32;
        b.push(
            &mut descriptors,
            bc::Descriptor::Call(bc::CallDesc {
                contract: None,
                target: bc::CallTarget::Function(initializer),
                arguments: bc::Arguments::Window(bc::RegWindow {
                    start: bc::Reg(0),
                    len: 0,
                }),
                names: Vec::new(),
            }),
        )?;
        b.push(
            &mut code,
            bc::Instruction::new(bc::Opcode::Call, 0, descriptor, 0),
        )?;
    }
    let constant = bc::ConstId(p.constants.len() as u32);
    b.push(&mut p.constants, bc::Const::Null)?;
    b.push(
        &mut code,
        bc::Instruction::new(bc::Opcode::LoadConst, 0, constant.0, 0),
    )?;
    b.push(&mut code, bc::Instruction::new(bc::Opcode::Return, 0, 0, 0))?;
    let function_name = name(names, "$initialize", b)?;
    let module_name = name(names, "aside::project", b)?;
    b.push(
        &mut p.functions,
        bc::FunctionDef {
            module,
            name: function_name,
            kind: bc::FunctionKind::Plain,
            signature,
            context: bc::Context::Init,
            captures: Vec::new(),
            register_count: 1,
            bindings: Vec::new(),
            descriptors,
            code,
            regions: Vec::new(),
            source_map: Vec::new(),
        },
    )?;
    b.push(
        &mut p.modules,
        bc::ModuleDef {
            path: module_name,
            imports: Vec::new(),
            exports: Vec::new(),
            globals: Vec::new(),
            initializer: Some(function),
        },
    )?;
    Ok(function)
}
