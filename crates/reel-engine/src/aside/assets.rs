//! Owned asset results reuse the shared result/wait and immutable byte storage.
use super::queue::ChargedQueue;
use super::{AdapterError, HostTicket, Session, results, text};
use crate::assets::AssetLoader;
use aside_vm::{Heap, RootKind, RootToken, Value, executor::Vm};

pub(super) fn describe(api: &mut aside_host::source::Api) {
    use aside_compiler::semantic::TypeHint;
    use aside_host::source::named;
    api.refine(
        "reel::assets::read",
        named("reel::types::AssetRead"),
        &[
            ("path", TypeHint::String),
            ("owner", super::scopes::owner_type()),
        ],
    );
}

enum ReadState {
    New,
    Deferred(u64),
    Waiting(u64),
}

struct Pending {
    root: RootToken,
    state: ReadState,
}

#[derive(Default)]
pub(super) struct AssetReads {
    loader: Option<Box<dyn AssetLoader>>,
    pending: ChargedQueue<Pending>,
}

impl Drop for AssetReads {
    fn drop(&mut self) {
        self.cancel_pending();
    }
}
impl AssetReads {
    pub(super) fn cancel_pending(&mut self) {
        if let Some(loader) = &mut self.loader {
            for pending in self.pending.items() {
                if let ReadState::Waiting(load) = pending.state {
                    loader.cancel(load);
                }
            }
        }
        self.pending = Default::default();
    }
}

impl Session {
    /// Install the host's shared asset adapter before driving source or restored
    /// requests. Replacing an adapter with submitted IO would lose its ownership.
    pub fn set_asset_loader(&mut self, loader: Box<dyn AssetLoader>) -> Result<(), AdapterError> {
        if !self.active() {
            return Err(AdapterError::Input("owner revoked"));
        }
        self.requests.assets.install(loader)
    }

    pub fn asset_reads_pending(&self) -> bool {
        self.active() && self.requests.assets.active()
    }
    /// A submitted read sleeps until its loader has work or a completion.
    pub fn asset_reads_need_work(&self) -> bool {
        self.active() && self.requests.assets.needs_work()
    }

    pub(super) fn dispatch_asset_read(&mut self, ticket: HostTicket) -> Result<(), AdapterError> {
        let args = self.vm.host_arguments(ticket)?;
        let path = args[0];
        if self.vm.heap().info(path)?.kind != aside_vm::ObjectKind::String {
            return Err(AdapterError::Input("asset path requires string"));
        }
        let owner = self.activity_owner(ticket.task, args[1])?;
        self.requests.assets.pending.reserve_one(self.vm.heap())?;
        let result = self.fg.results.create_asset_read(&mut self.vm, owner, path)?;
        let root = self
            .vm
            .heap_mut()
            .add_root(self.fg.root_owner, RootKind::Host, result)?;
        self.requests.assets.pending.push_reserved(Pending {
            root,
            state: ReadState::New,
        });
        self.respond_ready(ticket, result)
    }

    /// Poll at most `work` requests and wake waiters on terminal responses.
    pub fn maintain_asset_reads(&mut self, work: u32) -> Result<bool, AdapterError> {
        self.requests
            .assets
            .maintain(&mut self.vm, &mut self.fg.results, work)
    }
}

impl AssetReads {
    pub fn active(&self) -> bool {
        !self.pending.is_empty()
    }

    fn install(&mut self, loader: Box<dyn AssetLoader>) -> Result<(), AdapterError> {
        if self
            .pending
            .iter()
            .any(|pending| matches!(pending.state, ReadState::Waiting(_)))
        {
            return Err(AdapterError::Input("asset reads already submitted"));
        }
        for pending in self.pending.iter_mut() {
            if matches!(pending.state, ReadState::Deferred(_)) {
                pending.state = ReadState::New;
            }
        }
        self.loader = Some(loader);
        Ok(())
    }

    fn needs_work(&self) -> bool {
        if !self.active() {
            return false;
        }
        let loader = self.loader.as_deref();
        let revision = loader.map(AssetLoader::admission_revision);
        self.pending.iter().any(|pending| match pending.state {
            ReadState::New => true,
            ReadState::Waiting(_) => false,
            ReadState::Deferred(previous) => Some(previous) != revision,
        }) || loader.is_some_and(AssetLoader::needs_poll)
    }

    fn maintain(
        &mut self,
        vm: &mut Vm,
        results: &mut results::Results,
        work: u32,
    ) -> Result<bool, AdapterError> {
        let mut changed = false;
        if work != 0
            && !self.pending.is_empty()
            && let Some(loader) = &mut self.loader
        {
            loader.maintain();
        }
        let heap = vm.heap_mut();
        for _ in 0..(work as usize).min(self.pending.len()) {
            let pending = &mut self.pending[0];
            let result = heap.root_value(pending.root)?;
            let mut keep = results::pending(heap, result)?;
            if keep
                && let Some(input) = pending
                    .step(heap, self.loader.as_deref_mut(), result)
                    .map_err(|error| error.to_string())
                    .transpose()
            {
                results::finish_bytes(heap, result, input)?;
                keep = false;
            }
            changed |= !keep;
            if keep {
                self.pending.rotate_front();
            } else {
                if let ReadState::Waiting(load) = pending.state
                    && let Some(loader) = &mut self.loader
                {
                    loader.cancel(load);
                }
                heap.release_root(pending.root)?;
                self.pending.pop_front();
                results.changed();
            }
        }
        self.pending.release_if_empty();
        Ok(changed)
    }
}

impl Pending {
    fn step(
        &mut self,
        heap: &mut Heap,
        loader: Option<&mut (dyn AssetLoader + 'static)>,
        result: Value,
    ) -> Result<Option<reel_core::budget::OwnedBytes>, AdapterError> {
        let loader = loader.ok_or(AdapterError::Input("asset loader is not installed"))?;
        let id = if let ReadState::Waiting(id) = self.state {
            id
        } else {
            if let ReadState::Deferred(previous) = self.state
                && previous == loader.admission_revision()
            {
                return Ok(None);
            }
            let path = text::read_string(heap, results::asset_path(heap, result)?)?;
            let Some(id) = loader.read(&path).map_err(AdapterError::Asset)? else {
                self.state = ReadState::Deferred(loader.admission_revision());
                return Ok(None);
            };
            self.state = ReadState::Waiting(id);
            id
        };
        let Some(input) = loader.poll(id) else {
            return Ok(None);
        };
        self.state = ReadState::New;
        input.map(Some).map_err(AdapterError::Asset)
    }
}
