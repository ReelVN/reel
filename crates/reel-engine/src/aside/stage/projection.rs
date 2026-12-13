//! Reactive stage projection and native property synchronization.
use super::*;
mod index;
pub(super) use index::Index;

// Publish source identities with the decoded node, only after the whole batch succeeds.
enum SourceUpdate {
    None,
    Radio(Value),
    Text {
        handle: HeapHandle,
        listening: bool,
    },
    TextInput(HeapHandle),
    Image {
        asset: HeapHandle,
        skin: Option<HeapHandle>,
        warp: Option<warp::Stamp>,
    },
}

struct Update {
    id: NodeId,
    kind: NodeKind,
    props: NodeProps,
    version: u64,
    properties: property_values::PropertyState,
    source: SourceUpdate,
}

impl StageBinding {
    pub(in crate::aside) fn sync_tree(
        &mut self,
        heap: &mut Heap,
        root: NodeId,
        read_limit: usize,
    ) -> Result<(), AdapterError> {
        self.projection_index.invalid = true;
        self.projection_index.pending.clear();
        self.projection_index.push_node(heap, root)?;
        self.sync_nodes(heap, read_limit, true)
    }

    fn prepare_nodes(
        &mut self,
        heap: &mut Heap,
        read_limit: usize,
        visit_children: bool,
    ) -> Result<Option<Update>, AdapterError> {
        // Keep one update on the stack. Only a batch needs reusable heap storage.
        let mut first_update = None;
        let index = &mut self.projection_index;
        while let Some(id) = index.pending.pop() {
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
                    let mut kind = node.kind.clone();
                    if binding.image_skin.is_none()
                        && let Some(asset) = binding.text_source
                        && let NodeKind::Image { warp, .. } = &mut kind
                    {
                        let table = heap.table_read(fields)?;
                        let (updated, stamp) = warp::project(
                            heap,
                            &self.projection_pool,
                            table.value(appearance::ImageField::Warp.index() as u32)?,
                            table.value(appearance::ImageField::WarpWeight.index() as u32)?,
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
                                source: SourceUpdate::Image {
                                    asset,
                                    skin: None,
                                    warp: stamp,
                                },
                            },
                        )?;
                        continue;
                    }
                } else {
                    let Some(skin) = binding.image_skin else {
                        continue;
                    };
                    let fallback = heap
                        .table_entry(fields, appearance::ImageField::SourceRect.index() as u32)?
                        .1;
                    let selection = image_skin::select(heap, heap.import_handle(skin)?, fallback)?;
                    if binding.text_source == Some(heap.handle(selection.0)?)
                        && let NodeKind::Image { source_rect, .. } = &node.kind
                        && *source_rect == read_source_rect(heap, selection.1)?
                    {
                        continue;
                    }
                    selected_skin = Some(selection);
                }
            }
            let mut source_update = SourceUpdate::None;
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
                        .table_entry(fields, controls::RadioField::Option.index() as u32)?
                        .1;
                    source_update = SourceUpdate::Radio(option);
                    let changed = !binding
                        .radio_option
                        .is_some_and(|old| old.same_bits(option));
                    controls::radio_kind(
                        heap,
                        fields,
                        revision.wrapping_add(u64::from(changed)),
                        read_limit,
                    )?
                }
                NodeKind::Text(text) => {
                    let table = heap.table_read(fields)?;
                    let raw = table.value(0)?;
                    let handle = heap.handle(raw)?;
                    source_update = SourceUpdate::Text {
                        handle,
                        listening: table.value(1)?.tag() != ValueTag::Null,
                    };
                    NodeKind::Text(if binding.text_source == Some(handle) {
                        text.clone()
                    } else {
                        super::super::rich_text::read_or_reuse(heap, raw, text, read_limit)?
                    })
                }
                NodeKind::TextInput {
                    value: previous,
                    multiline,
                    options,
                } => {
                    let raw = heap.table_entry(fields, 0)?.1;
                    let handle = heap.handle(raw)?;
                    source_update = SourceUpdate::TextInput(handle);
                    let unchanged = binding.text_source == Some(handle);
                    let projected = if unchanged
                        || binding.text_source.is_none()
                            && text_input::matches_text(heap, raw, previous)?
                    {
                        previous.clone()
                    } else {
                        Arc::from(read_text(heap, raw, read_limit)?)
                    };
                    let reset = match &binding.text_history {
                        Some(history) => {
                            history.state == text_input::HistoryState::Invalidated
                                || history.expected != handle
                        }
                        None => !unchanged,
                    };
                    if reset {
                        let host = value;
                        let text = &projected;
                        let mut selected = text_input::selection(heap, host)?;
                        let boundary = |mut offset: usize| {
                            offset = offset.min(text.len());
                            while !text.is_char_boundary(offset) {
                                offset -= 1;
                            }
                            offset
                        };
                        selected.anchor = boundary(selected.anchor);
                        selected.focus = boundary(selected.focus);
                        let revision = text_input::revision(heap, host)?
                            .checked_add(1)
                            .ok_or(HeapError::IdentityExhausted)?;
                        text_input::publish(heap, host, None, selected, false, false)?;
                        heap.set_host_payload(host, 4, Value::int(revision as i64))?;
                        binding.text_history = None;
                    } else if binding
                        .text_history
                        .as_ref()
                        .is_some_and(|h| h.state == text_input::HistoryState::ResetPublished)
                    {
                        binding.text_history = None;
                    }
                    let mut kind = NodeKind::TextInput {
                        multiline: *multiline,
                        options: text_input::options(heap, fields, Some(options), read_limit)?,
                        value: projected,
                    };
                    text_input::project(heap, value, &mut kind)?;
                    text_input::project_queue(binding.text_history.as_deref(), &mut kind);
                    kind
                }
                NodeKind::Particles(batch) => {
                    let mut batch = batch.clone();
                    batch.size_scale = nonnegative(heap.table_entry(fields, 2)?.1)?;
                    NodeKind::Particles(batch)
                }
                NodeKind::Image {
                    source,
                    origin,
                    corners,
                    warp,
                    ..
                } => {
                    let table = heap.table_read(fields)?;
                    let raw_source = table.value(0)?;
                    let raw_rect = table.value(11)?;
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
                    let mut selected_source = if binding.shape == shape::Shape::Video
                        || binding.text_source == Some(asset_handle)
                    {
                        source.clone()
                    } else {
                        read_source(heap, asset, read_limit)?
                    };
                    selected_source.skin_paths = if skin_handle == binding.image_skin {
                        source.skin_paths.clone()
                    } else if skin {
                        image_skin::paths(heap, raw_source, read_limit)?
                    } else {
                        None
                    };
                    let slice_value = table.value(2)?;
                    let slice = read_slice(heap, slice_value)?;
                    let repeat = read_image_repeat(heap, table.value(4)?, slice_value)?;
                    let corners = property_values::image_corners(
                        heap,
                        table.value(14)?,
                        slice,
                        repeat,
                        corners.as_ref(),
                    )?;
                    let (warp, warp_source) = warp::project(
                        heap,
                        &self.projection_pool,
                        table.value(15)?,
                        table.value(16)?,
                        slice.is_none() && repeat == [false; 2] && corners.is_none(),
                        warp.as_ref().zip(binding.warp_source.as_deref()),
                    )?;
                    source_update = SourceUpdate::Image {
                        asset: asset_handle,
                        skin: skin_handle,
                        warp: warp_source,
                    };
                    NodeKind::Image {
                        source: selected_source,
                        fit: read_fit(heap, table.value(1)?)?,
                        slice,
                        slice_scale: nonnegative(table.value(3)?)?,
                        repeat,
                        tile_scale: positive(table.value(5)?)?,
                        corner_colors: read_corner_colors(heap, table.value(6)?)?,
                        corners,
                        warp,
                        slice_center: boolean(table.value(7)?)?,
                        adjustment: read_image_adjustment(heap, fields)?,
                        source_rect: read_source_rect(heap, rect)?,
                        alpha_layout: read_alpha_layout(heap, table.value(12)?)?,
                        sampling: read_sampling(heap, table.value(13)?)?,
                        origin: origin.clone(),
                    }
                }
                // Stateless controls use the same decoder on construction and updates.
                _ => {
                    binding
                        .shape
                        .project(heap, fields, None, read_limit, &self.projection_pool)?
                        .0
                }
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
                read_limit,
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
            if matches!(source_update, SourceUpdate::None)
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
                },
            )?;
        }
        Ok(first_update)
    }

    fn sync_nodes(
        &mut self,
        heap: &mut Heap,
        read_limit: usize,
        visit_children: bool,
    ) -> Result<(), AdapterError> {
        let first_update = self.prepare_nodes(heap, read_limit, visit_children);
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
        } in first_update?.into_iter().chain(remaining_updates)
        {
            let binding = self.handles.get_mut(&id).unwrap();
            match source {
                SourceUpdate::None => {}
                SourceUpdate::Radio(option) => binding.radio_option = Some(option),
                SourceUpdate::Text { handle, listening } => {
                    binding.text_source = Some(handle);
                    binding.text_listening = listening;
                }
                SourceUpdate::TextInput(handle) => binding.text_source = Some(handle),
                SourceUpdate::Image { asset, skin, warp } => {
                    binding.text_source = Some(asset);
                    self.projection_index.invalid |= binding.image_skin != skin
                        || warp::pose(binding.warp_source.as_deref()) != warp::pose(warp.as_ref());
                    binding.image_skin = skin;
                    match (&mut binding.warp_source, warp) {
                        (Some(old), Some(new)) => **old = new,
                        (None, Some(new)) => binding.warp_source = Some(Box::new(new)),
                        (_, None) => binding.warp_source = None,
                    }
                }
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

    pub fn sync(&mut self, heap: &mut Heap, read_limit: usize) -> Result<(), AdapterError> {
        self.effect_projection.collect();
        let stamp = |heap: &Heap, scene: &Stage| {
            (
                heap.id(),
                heap.epoch(),
                heap.mutation_revision(),
                scene.revision(),
            )
        };
        if self.last_sync == Some(stamp(heap, &self.scene)) {
            return Ok(());
        }
        #[cfg(test)]
        {
            self.sync_count += 1;
        }
        let incremental =
            self.last_sync.is_some() && self.projection_index.collect(heap, &self.scene)?;
        if incremental {
            // Pop the sorted changed set in the same order it was collected.
            self.projection_index.pending.reverse();
            self.sync_nodes(heap, read_limit, false)?;
        } else if let Some(root) = self.scene.root() {
            self.sync_tree(heap, root, read_limit)?;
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
        self.last_sync = Some(stamp(heap, &self.scene));
        Ok(())
    }
}
