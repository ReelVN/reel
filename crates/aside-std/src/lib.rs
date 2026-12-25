//! Aside's reusable native library. Embedders use [`api`] for source declarations,
//! register [`contracts`] and [`types`] for linking and admission, and install
//! [`modules`] in their resolver. Use [`StandardLibrary`] for standalone dispatch
//! or link [`StandardNative`] into a host's own per-program table. [`prelude`]
//! may be imported by default.
//! Script values and mutable random state belong to the VM heap, not this adapter.
#![forbid(unsafe_code)]

mod core;
mod curve;
pub use curve::{curve_key, curve_key_count, sample_curve};
mod math;
mod number;
mod random;
pub use random::{allocate_random_resource, random_resource_state};
mod source;
mod time;

use aside_host::aside_compiler::semantic::{ExternalSymbol, ModuleInterface};
use aside_host::aside_vm::{
    FaultCode, HeapError, NewFault,
    bytecode::VerifiedProgram,
    executor::{FaultKind, HostResponse, HostTicket, Vm, VmError},
};
use aside_host::{Error, NativeBinding, NativeContract, NativeHandler};
use std::{
    collections::HashMap,
    sync::{Arc, OnceLock},
};

// One dispatch slice. Ordinary calls cost one unit. Resumable handlers report
// the work done in this slice and keep their continuation in the VM.
struct NativeWork {
    available: u32,
    used: u32,
}

fn bindings() -> Vec<NativeBinding<aside_host::NativeHandler<NativeWork, NativeError>>> {
    let mut bindings = vec![
        random::random::binding(),
        random::int::binding(),
        random::float::binding(),
        random::float_range::binding(),
        random::pick::binding(),
        time::now::binding(),
        time::parts::binding(),
        time::format::binding(),
        number::format::binding(),
    ];
    bindings.extend(math::bindings());
    bindings.push(curve::binding());
    bindings.push(curve::sample::binding());
    bindings.push(core::error_info::binding());
    bindings
}

/// Native declarations with directly callable standard handlers for embedders.
pub fn native_bindings() -> impl Iterator<Item = NativeBinding<StandardNative>> {
    bindings()
        .into_iter()
        .map(|b| b.map_handler(StandardNative))
}

/// The same trusted ABI declarations are used by the compiler and VM admission.
pub fn contracts() -> Vec<NativeContract> {
    bindings()
        .into_iter()
        .map(|binding| binding.contract)
        .collect()
}

/// Query the registered library signatures and their English source documentation.
/// Editor clients match the canonical contract symbol after resolving an import.
pub fn documentation() -> Vec<aside_host::NativeDocumentation> {
    bindings()
        .into_iter()
        .map(NativeBinding::into_documentation)
        .collect()
}

/// Precise standard declarations, nominal types and modules for compiler and editor hosts.
pub fn api() -> &'static aside_host::source::Api {
    source::api()
}

/// Merge standard type declarations into an embedding host's existing native schema.
pub fn describe(target: &mut aside_host::source::Api) {
    target.types.extend(api().types.iter().cloned());
    target.constants.extend(api().constants.iter().cloned());
    for declaration in &api().functions {
        let symbol = aside_host::source::canonical(&declaration.symbol);
        if let Some(existing) = target
            .functions
            .iter_mut()
            .find(|existing| aside_host::source::canonical(&existing.symbol) == symbol)
        {
            *existing = declaration.clone();
        } else {
            target.functions.push(declaration.clone());
        }
    }
}

/// Runtime registrations derived from the same standard nominal declarations.
pub fn types() -> &'static [aside_host::HostTypeSupport] {
    static TYPES: OnceLock<Vec<aside_host::HostTypeSupport>> = OnceLock::new();
    TYPES.get_or_init(|| api().registrations())
}

/// Public names only; bound method implementations are not free functions.
pub fn prelude() -> Arc<[ExternalSymbol]> {
    Arc::clone(&api().globals)
}

/// Public standard module exports, retaining the same precise native and type identities.
pub fn modules() -> Vec<ModuleInterface> {
    api().modules.clone()
}

/// A standalone program's handler table. Each VM owns its state and GC roots.
pub struct StandardLibrary {
    handlers: Box<[Option<StandardNative>]>,
}

impl StandardLibrary {
    /// Link the library once for a specific admitted program.
    pub fn new(program: &VerifiedProgram) -> Self {
        let handlers = program
            .natives()
            .map(|(_, symbol, native)| StandardNative::resolve(symbol, native.abi_version))
            .collect();
        Self { handlers }
    }

    /// Dispatch a ticket from this program. Return the consumed work or
    /// `None` for a native that belongs to another host.
    pub fn dispatch(
        &self,
        vm: &mut Vm,
        ticket: HostTicket,
        work: u32,
    ) -> Result<Option<u32>, Error> {
        let Some(handler) = self.handlers.get(ticket.native.index()).copied().flatten() else {
            return Ok(None);
        };
        let (used, response) = handler.invoke(vm, ticket, work)?;
        if let Some(response) = response {
            vm.respond(ticket, response)?;
        }
        Ok(Some(used))
    }
}

/// A standard handler that an embedder can store in its own NativeId table.
#[derive(Clone, Copy)]
pub struct StandardNative(NativeHandler<NativeWork, NativeError>);

impl StandardNative {
    /// Resolve one admitted symbol and ABI version. VM admission must still
    /// verify the independent signature and required capabilities.
    pub fn resolve(symbol: &str, abi_version: u32) -> Option<Self> {
        static HANDLERS: OnceLock<HashMap<String, (u32, StandardNative)>> = OnceLock::new();
        let handlers = HANDLERS.get_or_init(|| {
            bindings()
                .into_iter()
                .map(|binding| {
                    (
                        binding.contract.symbol,
                        (binding.contract.abi_version, Self(binding.invoke)),
                    )
                })
                .collect()
        });
        let &(version, handler) = handlers.get(symbol)?;
        (abi_version == version).then_some(handler)
    }

    /// Invoke only for the matching ticket in the program that supplied this
    /// registration. Invalid script input becomes a catchable fault at the
    /// native call site. Deliver the terminal response once. None means a
    /// continuation has already consumed this slice's ticket.
    pub fn invoke(
        self,
        vm: &mut Vm,
        ticket: HostTicket,
        work: u32,
    ) -> Result<(u32, Option<HostResponse<'static>>), Error> {
        let mut budget = NativeWork {
            available: work,
            used: 1,
        };
        let error = match (self.0)(&mut budget, vm, ticket) {
            Ok(value) => return Ok((budget.used, value.map(HostResponse::Ready))),
            Err(error) => error,
        };
        let (kind, message) = match error {
            NativeError::ConcurrentModification(message) => {
                (FaultKind::ConcurrentModification, message)
            }
            NativeError::Input(message) => (FaultKind::Type, message),
            NativeError::Message(ref message) => (FaultKind::Type, message.as_str()),
            NativeError::Host(Error::Heap(HeapError::TypeMismatch | HeapError::WrongKind)) => {
                (FaultKind::Type, "invalid argument type")
            }
            NativeError::Host(error) => return Err(error),
        };
        let value = vm.heap_mut().alloc_string(message)?;
        Ok((
            1,
            Some(HostResponse::Error(NewFault {
                value,
                code: FaultCode::core(kind),
                cause: None,
            })),
        ))
    }
}

#[derive(Debug)]
enum NativeError {
    ConcurrentModification(&'static str),
    Host(Error),
    Input(&'static str),
    Message(String),
}
impl From<Error> for NativeError {
    fn from(error: Error) -> Self {
        Self::Host(error)
    }
}
impl From<HeapError> for NativeError {
    fn from(error: HeapError) -> Self {
        Self::Host(error.into())
    }
}
impl From<VmError> for NativeError {
    fn from(error: VmError) -> Self {
        Self::Host(error.into())
    }
}
