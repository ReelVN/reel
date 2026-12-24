//! Reactive stage projection and native property synchronization.
use super::appearance::{ImageField, TextField};
use super::*;
mod index;
pub(super) use index::Index;

#[derive(Clone, Copy)]
pub(in crate::aside) enum ProjectionOrigin {
    Authored,
    Feedback,
}

pub(super) struct Published {
    heap: aside_vm::HeapId,
    epoch: aside_vm::SessionEpoch,
    mutation: u64,
    revision: u64,
    authored: u64,
}

impl Published {
    fn matches(&self, heap: &Heap, scene: &Stage) -> bool {
        self.heap == heap.id()
            && self.epoch == heap.epoch()
            && self.mutation == heap.mutation_revision()
            && self.revision == scene.revision()
    }
}

/// Weak identities for projected node values. These handles never own VM roots.
#[derive(Clone, Copy)]
pub(super) enum NodeSource {
    None,
    /// Compared by bits only. The old option may have been collected.
    Radio(Value),
    Text {
        handle: RootHandle,
        listening: bool,
    },
    TextInput(text_input::Source),
    Image(RootHandle),
    Skin {
        handle: RootHandle,
        selected: Option<RootHandle>,
    },
}

impl NodeSource {
    pub(super) fn initial(
        heap: &Heap,
        shape: shape::Shape,
        fields: Value,
    ) -> Result<Self, HeapError> {
        use shape::Shape;
        let get = |index: usize| {
            heap.dict_entry(fields, index as u32)
                .map(|(_, value)| value)
        };
        Ok(match shape {
            Shape::Radio => Self::Radio(get(controls::RadioField::Option.index())?),
            Shape::Text => {
                let dict = heap.dict_read(fields)?;
                Self::Text {
                    handle: heap.handle(dict.value(TextField::Value.index() as u32)?)?,
                    listening: dict.value(TextField::OnLink.index() as u32)?.tag()
                        != ValueTag::Null,
                }
            }
            Shape::TextInput | Shape::TextArea => {
                let value = get(text_input::TextInputField::Value.index())?;
                Self::TextInput(text_input::Source::displayed(heap.handle(value)?))
            }
            Shape::Image | Shape::Video => {
                let raw = get(ImageField::Source.index())?;
                let handle = heap.handle(raw)?;
                if shape == Shape::Image && image_skin::is_skin(heap, raw) {
                    // Resolve the active variant on the first synchronization.
                    Self::Skin {
                        handle,
                        selected: None,
                    }
                } else {
                    Self::Image(handle)
                }
            }
            _ => Self::None,
        })
    }

    pub(super) fn matches_radio(&self, option: Value) -> bool {
        matches!(self, Self::Radio(previous) if previous.same_bits(option))
    }

    pub(super) fn shows_text(&self, current: RootHandle) -> bool {
        matches!(self, Self::Text { handle, .. } if *handle == current)
    }

    pub(super) fn skin(&self) -> Option<RootHandle> {
        match self {
            Self::Skin { handle, .. } => Some(*handle),
            _ => None,
        }
    }

    fn asset(&self) -> Option<RootHandle> {
        match self {
            Self::Image(handle) => Some(*handle),
            Self::Skin { selected, .. } => *selected,
            _ => None,
        }
    }
}

// Publish displayed identities with the decoded node only after the whole batch succeeds.
struct Update {
    id: NodeId,
    kind: NodeKind,
    props: NodeProps,
    version: u64,
    properties: property_values::PropertyState,
    source: NodeSource,
    warp_source: Option<warp::Stamp>,
}

impl StageBinding {
    pub(super) fn invalidate_projection(&mut self, node: NodeId) {
        if let Some(binding) = self.handles.get_mut(&node) {
            binding.projection_dirty = true;
            self.projection_index.mark_local(&self.scene, node);
        }
    }

    pub(super) fn invalidate_dependencies(&mut self, node: NodeId) {
        self.projection_index.invalid = true;
        self.invalidate_projection(node);
    }

    pub(in crate::aside) fn sync_tree(
        &mut self,
        heap: &mut Heap,
        root: NodeId,
    ) -> Result<(), AdapterError> {
        self.projection_index.invalid = true;
        self.projection_index.pending.clear();
        self.projection_index.push_node(heap, root)?;
        self.sync_nodes(heap, true)
    }

    fn prepare_nodes(
        &mut self,
        heap: &mut Heap,
        visit_children: bool,
    ) -> Result<Option<Update>, AdapterError> {
        // Keep one update on the stack. Only a batch needs reusable heap storage.
        let mut first_update = None;
        let index = &mut self.projection_index;
        // A full traversal uses the pending vector as a DFS stack. Incremental
        // work is already sorted and closed to new entries during decoding.
        // Keep it intact until acceptance so a rejected batch can be retried.
        let mut next = 0;
        loop {
            let id = if visit_children {
                let Some(id) = index.pending.pop() else {
                    break;
                };
                id
            } else {
                let Some(&id) = index.pending.get(next) else {
                    break;
                };
                next += 1;
                id
            };
            #[cfg(test)]
            {
                self.projection_visits += 1;
            }
            let node = self
                .scene
                .node(id)
                .ok_or(AdapterError::Input("retired stage node"))?;
            if visit_children {
                for &child in &node.children {
                    index.push_node(heap, child)?;
                }
            }
            let binding = self.handles.get_mut(&id).unwrap();
            let value = heap.import_handle(binding.handle)?;
            let fields = heap.host_fields(value)?;
            let version = heap.info(fields)?.content_version;
            let mut selected_skin = None;
            if !matches!(node.kind, NodeKind::ScrollBar(_))
                && !binding.properties_changed(heap, value, version)?
            {
                if warp::pose_changed(heap, binding.warp_source.as_deref())? {
                    // A shared pose changes independently of the image fields.
                    // Reuse the validated fit and properties unless a skin can
                    // also switch the source. Publish with the rest of the batch.
                    if let NodeSource::Image(_) = binding.source {
                        let mut kind = node.kind.clone();
                        if let NodeKind::Image { warp, .. } = &mut kind {
                            let dict = heap.dict_read(fields)?;
                            let (updated, stamp) = warp::project(
                                heap,
                                &self.projection_pool,
                                dict.value(ImageField::Warp.index() as u32)?,
                                dict.value(ImageField::WarpWeight.index() as u32)?,
                                true,
                                warp.as_ref().zip(binding.warp_source.as_deref()),
                            )?;
                            *warp = updated;
                            index.queue_update(
                                heap,
                                &mut first_update,
                                Update {
                                    id,
                                    kind,
                                    props: node.props.clone(),
                                    version,
                                    properties: binding.properties,
                                    source: binding.source,
                                    warp_source: stamp,
                                },
                            )?;
                            continue;
                        }
                    }
                } else {
                    let NodeSource::Skin {
                        handle: skin,
                        selected,
                    } = binding.source
                    else {
                        continue;
                    };
                    let fallback = heap
                        .dict_entry(fields, ImageField::SourceRect.index() as u32)?
                        .1;
                    let selection = image_skin::select(heap, heap.import_handle(skin)?, fallback)?;
                    if selected == Some(heap.handle(selection.0)?)
                        && let NodeKind::Image { source_rect, .. } = &node.kind
                        && *source_rect == read_source_rect(heap, selection.1)?
                    {
                        continue;
                    }
                    selected_skin = Some(selection);
                }
            }
            let mut source_update = NodeSource::None;
            let mut warp_update = None;
            let mut kind = match &node.kind {
                NodeKind::Stack => NodeKind::Stack,
                NodeKind::VirtualList(_) => {
                    NodeKind::VirtualList(super::super::lists::virtualized::project(heap, value)?)
                }
                NodeKind::Input { bindings, .. } => {
                    let state = binding.input.as_mut().unwrap();
                    let bindings = input::replace(heap, value, fields, bindings, state)?;
                    input::kind(heap, fields, bindings)?
                }
                NodeKind::Popup(view) => popup::kind(heap, fields, view.hint)?,
                NodeKind::Radio { revision, .. } => {
                    let option = heap
                        .dict_entry(fields, controls::RadioField::Option.index() as u32)?
                        .1;
                    source_update = NodeSource::Radio(option);
                    let changed = !binding.source.matches_radio(option);
                    controls::radio_kind(heap, fields, revision.wrapping_add(u64::from(changed)))?
                }
                NodeKind::Text(text) => {
                    let dict = heap.dict_read(fields)?;
                    let raw = dict.value(TextField::Value.index() as u32)?;
                    let handle = heap.handle(raw)?;
                    source_update = NodeSource::Text {
                        handle,
                        listening: dict.value(TextField::OnLink.index() as u32)?.tag()
                            != ValueTag::Null,
                    };
                    NodeKind::Text(if binding.source.shows_text(handle) {
                        text.clone()
                    } else {
                        super::super::rich_text::read_or_reuse(heap, raw, text)?
                    })
                }
                NodeKind::TextInput {
                    value: previous,
                    multiline,
                    options,
                } => {
                    let (kind, source) = binding
                        .project_text_input(heap, value, fields, previous, *multiline, options)?;
                    source_update = source;
                    kind
                }
                NodeKind::Particles(batch) => {
                    let mut batch = batch.clone();
                    batch.size_scale = nonnegative(heap, heap.dict_entry(fields, 2)?.1)?;
                    NodeKind::Particles(batch)
                }
                NodeKind::Image {
                    source,
                    origin,
                    corners,
                    warp,
                    ..
                } => {
                    let dict = heap.dict_read(fields)?;
                    let raw_source = dict.value(ImageField::Source.index() as u32)?;
                    let raw_rect = dict.value(ImageField::SourceRect.index() as u32)?;
                    let skin = binding.shape == shape::Shape::Image
                        && image_skin::is_skin(heap, raw_source);
                    let (asset, rect) = if let Some(selection) = selected_skin {
                        selection
                    } else if skin {
                        image_skin::select(heap, raw_source, raw_rect)?
                    } else {
                        (raw_source, raw_rect)
                    };
                    let asset_handle = heap.handle(asset)?;
                    let skin_handle = skin.then(|| heap.handle(raw_source)).transpose()?;
                    let selected_source = if binding.shape == shape::Shape::Video
                        || binding.source.asset() == Some(asset_handle)
                    {
                        source.clone()
                    } else {
                        read_source(heap, asset)?
                    };
                    let (geometry, warp_source) = image::Geometry::read(
                        heap,
                        &dict,
                        &self.projection_pool,
                        corners.as_ref(),
                        warp.as_ref().zip(binding.warp_source.as_deref()),
                    )?;
                    source_update = match skin_handle {
                        Some(handle) => NodeSource::Skin {
                            handle,
                            selected: Some(asset_handle),
                        },
                        None => NodeSource::Image(asset_handle),
                    };
                    warp_update = warp_source;
                    geometry.into_kind(heap, &dict, selected_source, rect, origin.clone())?
                }
                // Stateless controls use the same decoder on construction and updates.
                _ => binding.shape.project_fields(heap, fields)?,
            };
            controls::project_group(heap, value, &mut kind)?;
            let selected = if binding.overrides.is_some() {
                overrides::selection(heap, value)?
            } else {
                Value::NULL
            };
            let (mut props, properties) = read_props(
                heap,
                fields,
                binding.shape.prefix(),
                selected,
                property_values::PropertyContext {
                    previous: Some((&node.props, binding.properties)),
                    appearance_origin: node.props.appearance_origin.clone(),
                    effects: &self.effect_products,
                    effect_projection: &mut self.effect_projection,
                },
            )?;
            if binding.overrides.is_some() {
                overrides::apply_offsets(heap, value, &mut props)?;
            }
            super::super::pages::semantics(binding.shape, &kind, &mut props);
            validate_text_props(&kind, &props)?;
            if matches!(kind, NodeKind::VirtualList(_)) {
                validate_virtual_props(&props)?;
            }
            // A host field can change without changing the stage. Acknowledge
            // that version without retaining an otherwise empty batch of updates.
            if matches!(source_update, NodeSource::None)
                && binding.overrides.is_none()
                && binding.properties == properties
                && node.kind == kind
                && node.props == props
            {
                binding.fields_version = version;
                binding.projection_dirty = false;
                continue;
            }
            let version = if matches!(kind, NodeKind::TextInput { .. }) {
                heap.info(fields)?.content_version
            } else {
                version
            };
            index.queue_update(
                heap,
                &mut first_update,
                Update {
                    id,
                    kind,
                    props,
                    version,
                    properties,
                    source: source_update,
                    warp_source: warp_update,
                },
            )?;
        }
        Ok(first_update)
    }

    fn sync_nodes(&mut self, heap: &mut Heap, visit_children: bool) -> Result<(), AdapterError> {
        let first_update = self.prepare_nodes(heap, visit_children);
        // Start draining before propagating errors so a failed batch immediately
        // releases all of its decoded resources without publishing any node.
        let remaining_updates = self.projection_index.updates.drain(..);
        for Update {
            id,
            kind,
            props,
            version,
            properties,
            source,
            warp_source,
        } in first_update?.into_iter().chain(remaining_updates)
        {
            let binding = self.handles.get_mut(&id).unwrap();
            if matches!(source, NodeSource::Image(_) | NodeSource::Skin { .. }) {
                self.projection_index.invalid |= binding.source.skin() != source.skin()
                    || warp::pose(binding.warp_source.as_deref())
                        != warp::pose(warp_source.as_ref());
                match (&mut binding.warp_source, warp_source) {
                    (Some(old), Some(new)) => **old = new,
                    (None, Some(new)) => binding.warp_source = Some(Box::new(new)),
                    (_, None) => binding.warp_source = None,
                }
            }
            if !matches!(source, NodeSource::None) {
                binding.source = source;
            }
            self.scene.update(id, kind, props)?;
            self.projection_index.invalid |=
                binding.properties.effect_handles() != properties.effect_handles();
            binding.properties = properties;
            binding.fields_version = version;
            binding.projection_dirty = false;
            if let Some(cache) = &mut binding.overrides {
                cache.accept(heap, heap.import_handle(binding.handle)?)?;
            }
        }
        Ok(())
    }

    pub(in crate::aside) fn authored_revision(&self) -> u64 {
        let revision = self.scene.revision();
        match &self.last_sync {
            Some(last) if last.revision == revision => last.authored,
            // Native topology updates can reach the scene before projection.
            _ => revision,
        }
    }

    fn projection_current(&self, heap: &Heap) -> bool {
        !self.projection_index.invalid
            && self.projection_index.pending.is_empty()
            && self
                .last_sync
                .as_ref()
                .is_some_and(|last| last.matches(heap, &self.scene))
    }

    /// Inspect pending application writes before applying new interaction state.
    pub(in crate::aside) fn feedback_origin(&self, heap: &Heap, settled: bool) -> ProjectionOrigin {
        if let Some(origin) = self.pending_origin {
            return origin;
        }
        if settled
            && (self.projection_current(heap)
                || self.projection_index.is_current(heap, &self.scene) == Some(true))
        {
            ProjectionOrigin::Feedback
        } else {
            ProjectionOrigin::Authored
        }
    }

    pub(in crate::aside) fn record_change(&mut self, origin: ProjectionOrigin) {
        // Feedback may extend an unfinished batch, but never hide authored work.
        if self.pending_origin.is_none() || matches!(origin, ProjectionOrigin::Authored) {
            self.pending_origin = Some(origin);
        }
    }

    pub fn sync(&mut self, heap: &mut Heap) -> Result<(), AdapterError> {
        self.effect_projection.collect();
        if !self.projection_current(heap) {
            let before = self.scene.revision();
            let authored = self.authored_revision();
            self.project_changes(heap)?;
            let revision = self.scene.revision();
            let feedback = matches!(self.pending_origin, Some(ProjectionOrigin::Feedback));
            self.last_sync = Some(Published {
                heap: heap.id(),
                epoch: heap.epoch(),
                mutation: heap.mutation_revision(),
                revision,
                authored: if revision == before || feedback {
                    authored
                } else {
                    revision
                },
            });
        }
        // Virtual rows can publish their mounted window before all deferred
        // observers settle. Their later slices still belong to the same batch.
        if !heap.derived_pending() {
            self.pending_origin = None;
        }
        Ok(())
    }

    fn project_changes(&mut self, heap: &mut Heap) -> Result<(), AdapterError> {
        #[cfg(test)]
        {
            self.sync_count += 1;
        }
        let incremental =
            self.last_sync.is_some() && self.projection_index.collect(heap, &self.scene)?;
        if incremental {
            self.sync_nodes(heap, false)?;
        } else if let Some(root) = self.scene.root() {
            self.sync_tree(heap, root)?;
        }
        let liveness = (heap.id(), heap.epoch(), heap.collection_liveness_revision());
        if self.checked_detached_roots != Some(liveness) {
            // Every node keeps its component alive. GC can invalidate its weak
            // handle, while explicit removal updates the stage immediately.
            let lost = self
                .scene
                .detached_roots()
                .filter(|id| {
                    #[cfg(test)]
                    {
                        self.detached_root_checks += 1;
                    }
                    heap.import_handle(self.handles[id].handle).is_err()
                })
                .collect::<Vec<_>>();
            for root in lost {
                let retired = self.scene.discard(root)?;
                self.retire(heap, retired)?;
            }
            self.checked_detached_roots = Some(liveness);
        }
        if self.projection_index.invalid || !incremental {
            self.projection_index
                .rebuild(heap, &self.scene, &self.handles)?;
        } else {
            self.projection_index.accept(heap);
        }
        Ok(())
    }
}
