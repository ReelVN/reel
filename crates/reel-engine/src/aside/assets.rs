//! Owned asset results reuse the shared result/wait and immutable byte storage.
use super::budget::transfer_bytes;
use super::queue::ChargedQueue;
use super::{AdapterError, HostTicket, SessionVm, results, text};
use crate::assets::{AssetData, AssetLoader};
use aside_vm::{Heap, RootKind, RootToken, Value};
use reel_core::identity::ContentVersion;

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

aside_host::native_documentation! {
    pub(super) fn documentation {
        /// Read a logical resource through the same loose or packaged asset service
        /// as images and media. Return an awaitable AssetRead; awaiting it yields
        /// immutable Bytes. Repeated awaits share the completed bytes or failure.
        /// `owner` defaults to the current scope or callback owner. Retiring it
        /// cancels pending IO and copying. Cancelling one waiter leaves the shared
        /// request running. Existing resource and VM budgets govern admission.
        /// Failures are raised at the author's await.
        "reel::assets::read";
    }
}

enum ReadState {
    New,
    Deferred(u64),
    Waiting(u64),
    Copying(AssetData),
}

struct Pending {
    root: RootToken,
    state: ReadState,
    offset: usize,
    version: Option<[u8; 32]>,
}

#[derive(Default)]
pub(super) struct AssetReads {
    loader: Option<Box<dyn AssetLoader>>,
    pending: ChargedQueue<Pending>,
}

impl AssetReads {
    pub fn active(&self) -> bool {
        !self.pending.is_empty()
    }

    pub fn close(&mut self) {
        if let Some(loader) = &mut self.loader {
            for pending in self.pending.items() {
                if let ReadState::Waiting(load) = pending.state {
                    loader.cancel(load);
                }
            }
        }
        self.pending = Default::default();
        self.loader = None;
    }
}

impl Drop for AssetReads {
    fn drop(&mut self) {
        self.close();
    }
}

impl SessionVm {
    /// Install the host's shared asset adapter before driving source or restored
    /// requests. Replacing an adapter with submitted IO would lose its ownership.
    pub fn set_asset_loader(&mut self, loader: Box<dyn AssetLoader>) -> Result<(), AdapterError> {
        if !self.phase.active() {
            return Err(AdapterError::Input("owner revoked"));
        }
        if self
            .asset_reads
            .pending
            .iter()
            .any(|pending| matches!(pending.state, ReadState::Waiting(_)))
        {
            return Err(AdapterError::Input("asset reads already submitted"));
        }
        for pending in self.asset_reads.pending.iter_mut() {
            if matches!(pending.state, ReadState::Deferred(_)) {
                pending.state = ReadState::New;
            }
        }
        self.asset_reads.loader = Some(loader);
        Ok(())
    }

    pub fn asset_reads_pending(&self) -> bool {
        self.phase.active() && self.asset_reads.active()
    }
    /// The VM owns submission and incremental copies. Once submitted, only the
    /// loader knows whether the request needs work before the next host wake.
    pub fn asset_reads_need_work(&self) -> bool {
        let reads = &self.asset_reads;
        if !self.asset_reads_pending() {
            return false;
        }
        let loader = reads.loader.as_deref();
        let revision = loader.map(AssetLoader::admission_revision);
        reads.pending.iter().any(|pending| match pending.state {
            ReadState::New | ReadState::Copying(_) => true,
            ReadState::Waiting(_) => false,
            ReadState::Deferred(previous) => Some(previous) != revision,
        }) || loader.is_some_and(AssetLoader::needs_poll)
    }

    pub(super) fn dispatch_asset_read(&mut self, ticket: HostTicket) -> Result<(), AdapterError> {
        let args = self.vm.host_arguments(ticket)?;
        let path = args[0];
        if self.vm.heap().info(path)?.kind != aside_vm::ObjectKind::String {
            return Err(AdapterError::Input("asset path requires string"));
        }
        let owner = self.activity_owner(ticket.task, args[1])?;
        self.asset_reads.pending.reserve_one(self.vm.heap())?;
        let result = self.results.create_asset_read(&mut self.vm, owner, path)?;
        let root = self
            .vm
            .heap_mut()
            .add_root(self.root_owner, RootKind::Host, result)?;
        self.asset_reads.pending.push_reserved(Pending {
            root,
            state: ReadState::New,
            offset: 0,
            version: None,
        });
        self.respond_ready(ticket, result)
    }

    /// Poll bounded producer work and copy at most one configured VM mutation
    /// chunk per work unit. Return true after progress that may wake waiters.
    pub fn maintain_asset_reads(&mut self, work: u32) -> Result<bool, AdapterError> {
        let mut changed = false;
        if work != 0
            && !self.asset_reads.pending.is_empty()
            && let Some(loader) = &mut self.asset_reads.loader
        {
            loader.maintain();
        }
        let chunk = transfer_bytes(&self.vm);
        for _ in 0..(work as usize).min(self.asset_reads.pending.len()) {
            let pending = &mut self.asset_reads.pending[0];
            let result = self.vm.heap().root_value(pending.root)?;
            let mut keep = results::pending(self.vm.heap_mut(), result)?;
            if keep {
                let step = pending.step(
                    self.vm.heap_mut(),
                    self.asset_reads.loader.as_deref_mut(),
                    result,
                    chunk,
                );
                match step {
                    Ok(done) => {
                        keep = !done;
                        changed |= done || matches!(pending.state, ReadState::Copying(_));
                    }
                    Err(error) => {
                        let fallback = results::asset_error(self.vm.heap(), result)?;
                        let message = self
                            .vm
                            .heap_mut()
                            .alloc_string(&error.to_string())
                            .unwrap_or(fallback);
                        results::finish_task(
                            self.vm.heap_mut(),
                            result,
                            results::TaskResult::Rejected(message),
                        )?;
                        keep = false;
                        changed = true;
                    }
                }
            } else {
                changed = true;
            }
            if keep {
                self.asset_reads.pending.rotate_front();
            } else {
                if let ReadState::Waiting(load) = pending.state
                    && let Some(loader) = &mut self.asset_reads.loader
                {
                    loader.cancel(load);
                }
                results::attach(self.vm.heap_mut(), result, Value::NULL)?;
                self.vm.heap_mut().release_root(pending.root)?;
                self.asset_reads.pending.pop_front();
                self.results.changed();
            }
        }
        self.asset_reads.pending.release_if_empty();
        Ok(changed)
    }
}

impl Pending {
    fn step(
        &mut self,
        heap: &mut Heap,
        mut loader: Option<&mut (dyn AssetLoader + 'static)>,
        result: Value,
        chunk: usize,
    ) -> Result<bool, AdapterError> {
        if let ReadState::New | ReadState::Deferred(_) = self.state {
            let loader = loader
                .as_deref_mut()
                .ok_or(AdapterError::Input("asset loader is not installed"))?;
            if let ReadState::Deferred(previous) = self.state
                && previous == loader.admission_revision()
            {
                return Ok(false);
            }
            let path = text::read_string(heap, results::asset_path(heap, result)?)?;
            let Some(id) = loader
                .read(&path, self.version.map(ContentVersion))
                .map_err(AdapterError::Asset)?
            else {
                self.state = ReadState::Deferred(loader.admission_revision());
                return Ok(false);
            };
            self.state = ReadState::Waiting(id);
        }
        if let ReadState::Waiting(id) = self.state {
            let loader = loader.expect("waiting reads own a loader");
            let Some(input) = loader.poll(id) else {
                return Ok(false);
            };
            self.state = ReadState::New;
            let input = input.map_err(AdapterError::Asset)?;
            u32::try_from(input.bytes.as_slice().len())
                .map_err(|_| AdapterError::Input("asset exceeds immutable byte representation"))?;
            self.version = Some(input.version.0);
            self.state = ReadState::Copying(input);
            let builder = heap.alloc_byte_buffer(&[])?;
            results::attach(heap, result, builder)?;
        }
        let ReadState::Copying(input) = &self.state else {
            unreachable!()
        };
        let bytes = input.bytes.as_slice();
        let builder = results::attached(heap, result)?;
        let end = bytes.len().min(self.offset.saturating_add(chunk));
        heap.bytes_append(builder, &bytes[self.offset..end])?;
        self.offset = end;
        if end != bytes.len() {
            return Ok(false);
        }
        heap.seal_bytes(builder)?;
        results::finish_task(heap, result, results::TaskResult::Returned(builder))?;
        Ok(true)
    }
}
