use aside_host::{
    NativeContract,
    aside_compiler::{analyze_module, hir::AnalyzedModule, semantic::*},
    aside_vm::{
        SessionEpoch, bytecode as bc,
        executor::{Vm, VmLimits},
    },
    source::Api,
};
use aside_std::StandardLibrary;

pub struct Resolver {
    modules: MemoryResolver,
    api: &'static Api,
}

pub fn resolver() -> Resolver {
    let api = aside_std::api();
    let mut modules = MemoryResolver::default();
    for module in &api.modules {
        modules.insert(module.clone());
    }
    Resolver { modules, api }
}

impl ModuleResolver for Resolver {
    fn resolve(&mut self, request: &ImportRequest) -> Result<ResolvedImport, ResolveError> {
        self.modules.resolve(request)
    }
    fn resolve_type_member(&mut self, ty: &str, member: &str) -> Option<ExternalMember> {
        self.api.member(ty, member)
    }
    fn is_named_subtype(&self, actual: &str, expected: &str) -> Option<bool> {
        self.api.is_subtype(actual, expected)
    }
}

#[derive(Clone, Copy, Debug)]
pub enum ProgramFormat {
    Direct,
    Asb,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Dispatch {
    Host,
    ReadOnlyLeaves,
}

pub struct Script {
    pub initializer: bc::FunctionId,
    pub contracts: Vec<NativeContract>,
    pub program: bc::VerifiedProgram,
}

impl Script {
    pub fn compile(source: &str) -> Self {
        let module = analyze_module(source, &Default::default(), &mut resolver())
            .unwrap()
            .into_module()
            .unwrap();
        Self::lower(&module)
    }

    pub fn lower(module: &AnalyzedModule) -> Self {
        let contracts = aside_std::contracts();
        let compiled = aside_host::lower(
            module,
            &contracts,
            &aside_std::api().functions,
            aside_std::types(),
            &[],
            Default::default(),
        )
        .unwrap();
        Self {
            initializer: compiled.entry,
            contracts,
            program: compiled.program,
        }
    }

    pub fn load(
        &self,
        format: ProgramFormat,
        dispatch: Dispatch,
        limits: VmLimits,
    ) -> (Vm, StandardLibrary) {
        let program = match format {
            ProgramFormat::Direct => self.program.clone(),
            ProgramFormat::Asb => {
                let bytes = bc::encode(self.program.package(), bc::Limits::default()).unwrap();
                bc::VerifiedProgram::decode(&bytes, bc::Limits::default()).unwrap()
            }
        };
        let mut support =
            aside_host::runtime_support(&program, &self.contracts, aside_std::types(), &[])
                .unwrap();
        if dispatch == Dispatch::Host {
            for native in &mut support.natives {
                native.read_only_leaf = None;
            }
        }
        let library = StandardLibrary::new(&program);
        let vm = Vm::load(program, support, limits, SessionEpoch(1)).unwrap();
        (vm, library)
    }
}

pub fn function_id(program: &bc::VerifiedProgram, name: &str) -> bc::FunctionId {
    let package = program.package();
    let index = package
        .functions
        .iter()
        .position(|function| package.symbols[function.name.index()] == name)
        .unwrap_or_else(|| panic!("missing function {name}"));
    bc::FunctionId(index as u32)
}
