//! Combine explicit hints with a single prediction from the current navigation
//! or story position. Loading and cancellation belong to the asset service.
use super::{AdapterError, PendingInteractionKind, SessionVm, text};
use crate::Session;
use arrayvec::ArrayVec;
use aside_vm::{
    ObjectKind, Value, ValueTag,
    bytecode::FunctionId,
    executor::{FrameId, TaskId, WaitId},
};

const HINT_LIMIT: usize = 32;
const PATH_LIMIT: usize = 1024;
const PREDICTED_IMAGE_LIMIT: usize = 16;
type Scope = (TaskId, FrameId);
type Paths = Box<[Box<str>]>;

#[derive(PartialEq, Eq)]
struct PredictionKey {
    wait_revision: u64,
    dialogue: Option<WaitId>,
    newest_activity: Option<WaitId>,
    page: Option<FunctionId>,
}

#[derive(Default)]
pub(super) struct Prefetch {
    global: Paths,
    scopes: Vec<(Scope, Paths)>,
    // Hint changes invalidate the key directly. Keep the strings if the merged list is unchanged.
    cached_for: Option<PredictionKey>,
    sources: Paths,
}

impl Prefetch {
    pub(super) fn set_global(&mut self, paths: Paths) {
        if self.global != paths {
            self.global = paths;
            self.cached_for = None;
        }
    }

    pub(super) fn set_scope(&mut self, key: Scope, paths: Paths) {
        if paths.is_empty() {
            self.remove_scope(key);
            return;
        }
        if let Some((_, existing)) = self.scopes.iter_mut().find(|(k, _)| *k == key) {
            if *existing != paths {
                *existing = paths;
                self.cached_for = None;
            }
        } else {
            self.scopes.push((key, paths));
            self.cached_for = None;
        }
    }

    pub(super) fn remove_scope(&mut self, key: Scope) {
        if let Some(index) = self.scopes.iter().position(|(k, _)| *k == key) {
            self.scopes.remove(index);
            self.cached_for = None;
        }
    }
}

pub(super) fn read_sources(
    heap: &aside_vm::Heap,
    value: Value,
    read_limit: usize,
) -> Result<Paths, AdapterError> {
    let read_path = |path, len: u32| {
        if len == 0 {
            return Err(AdapterError::Input("prefetch path must not be empty"));
        }
        if len as usize > PATH_LIMIT {
            return Err(AdapterError::Input("prefetch path exceeds 1024 bytes"));
        }
        text::read_string(heap, path, read_limit).map(String::into_boxed_str)
    };
    if value.tag() == ValueTag::Null {
        return Ok(Box::default());
    }
    let info = heap.info(value)?;
    match info.kind {
        ObjectKind::String => Ok(Box::new([read_path(value, info.len)?])),
        ObjectKind::Array => {
            let len = heap.sequence_len(value)?;
            if len as usize > HINT_LIMIT {
                return Err(AdapterError::Input("prefetch accepts at most 32 paths"));
            }
            let mut paths = Vec::with_capacity(len as usize);
            for index in 0..len {
                let item = heap.sequence_get(value, index)?;
                let info = heap.info(item)?;
                if info.kind != ObjectKind::String {
                    return Err(AdapterError::Input("prefetch path requires string"));
                }
                let path = read_path(item, info.len)?;
                if !paths.contains(&path) {
                    paths.push(path);
                }
            }
            Ok(paths.into_boxed_slice())
        }
        _ => Err(AdapterError::Input(
            "prefetch expects null, string, or array of strings",
        )),
    }
}

impl SessionVm {
    /// Images for the current explicit hints, navigation target, or next story image.
    /// Fast-forward suspends prefetch while the player loads visible art.
    pub fn predicted_images(&mut self, session: &Session) -> &[Box<str>] {
        if session.reading().skipping() {
            self.prefetch.cached_for = None;
            self.prefetch.sources = Box::default();
            return &[];
        }
        let dialogue = self
            .pending
            .as_ref()
            .filter(|pending| {
                matches!(
                    pending.kind,
                    PendingInteractionKind::Reveal | PendingInteractionKind::Advance
                ) && pending.keys.is_none()
                    && self.vm.wait_is_pending(pending.wait)
            })
            .map(|pending| pending.wait);
        let (newest_activity, completions) = self.activities.recent_completion_waits();
        let key = PredictionKey {
            wait_revision: self.vm.wait_revision(),
            dialogue,
            newest_activity,
            page: self.focused_page_factory(),
        };
        let prefetch = &mut self.prefetch;
        if prefetch.cached_for.as_ref() == Some(&key) {
            return &prefetch.sources;
        }

        // A page's images take precedence over story lookahead. Use the first
        // wait with a plan, starting with the dialogue and then recent activities.
        let automatic = self.visual_plan.as_ref().and_then(|plan| {
            let program = self.vm.program();
            key.page
                .and_then(|factory| plan.page_images(program, factory))
                .or_else(|| {
                    dialogue
                        .into_iter()
                        .chain(completions)
                        .find_map(|wait| plan.next_images(program, self.vm.wait_call_sites(wait)))
                })
        });

        let explicit = prefetch
            .scopes
            .iter()
            .rev()
            .flat_map(|(_, paths)| paths.iter())
            .chain(prefetch.global.iter())
            .map(AsRef::as_ref);
        let mut merged = ArrayVec::<&str, PREDICTED_IMAGE_LIMIT>::new();
        for path in explicit.chain(automatic.into_iter().flatten()) {
            if !merged.contains(&path) {
                merged.push(path);
                if merged.is_full() {
                    break;
                }
            }
        }
        if !prefetch
            .sources
            .iter()
            .map(AsRef::as_ref)
            .eq(merged.iter().copied())
        {
            prefetch.sources = merged.into_iter().map(Box::from).collect();
        }
        prefetch.cached_for = Some(key);
        &prefetch.sources
    }
}
