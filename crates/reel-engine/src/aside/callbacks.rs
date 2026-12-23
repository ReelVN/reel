//! Translate accepted input and stage feedback into node-owned callbacks.
use super::*;
use aside_vm::ValueTag;
use reel_ui::stage::NodeId;

impl SessionVm {
    pub fn input_wheel(
        &mut self,
        session: &mut Session,
        input: &reel_ui::stage::NodeWheel,
    ) -> Result<bool, AdapterError> {
        self.live(session)?;
        let Some((target, callback)) = self.stage.input_wheel(self.vm.heap(), input)? else {
            return Ok(false);
        };
        self.start_callback_with_event(
            session,
            CallbackTarget::Node(input.node),
            callback,
            |heap| {
                super::observable::record(
                    heap,
                    &[
                        ("target", target),
                        ("x", Value::float(input.position.x)),
                        ("y", Value::float(input.position.y)),
                        ("delta_x", Value::float(input.delta.x)),
                        ("delta_y", Value::float(input.delta.y)),
                    ],
                    &[],
                )
            },
        )
    }
    pub fn input_pointer(
        &mut self,
        session: &mut Session,
        input: &reel_ui::stage::NodePointer,
    ) -> Result<bool, AdapterError> {
        self.live(session)?;
        let Some((target, callback)) = self.stage.input_pointer(self.vm.heap(), input)? else {
            return Ok(false);
        };
        use reel_ui::stage::PointerPhase;
        if input.phase == PointerPhase::Moved
            && let Some((handler, event)) = self.scheduler.pending_move(input.node)
            && handler.same_bits(callback)
        {
            if let Some(event) = event {
                let heap = self.vm.heap_mut();
                super::observable::publish(heap, event, 1, Value::float(input.position.x))?;
                super::observable::publish(heap, event, 2, Value::float(input.position.y))?;
                super::observable::publish(heap, event, 4, Value::bool(input.dragging))?;
            }
            return Ok(true);
        }
        let phase = match input.phase {
            PointerPhase::Pressed => "pressed",
            PointerPhase::Moved => "moved",
            PointerPhase::Released => "released",
            PointerPhase::Cancelled => "cancelled",
        };
        let handler = if input.phase == PointerPhase::Moved {
            CallbackTarget::PointerMove(input.node)
        } else {
            CallbackTarget::Node(input.node)
        };
        self.start_callback_with_event(session, handler, callback, |heap| {
            let phase = heap.alloc_string(phase)?;
            super::observable::record(
                heap,
                &[
                    ("target", target),
                    ("x", Value::float(input.position.x)),
                    ("y", Value::float(input.position.y)),
                    ("phase", phase),
                    ("dragging", Value::bool(input.dragging)),
                ],
                &[],
            )
        })
    }
    pub fn input_key(
        &mut self,
        session: &mut Session,
        input: &reel_ui::stage::NodeKey,
    ) -> Result<bool, AdapterError> {
        self.live(session)?;
        let Some((target, callback)) = self.stage.input_key(self.vm.heap(), input)? else {
            return Ok(false);
        };
        use reel_ui::input::ActionPhase;
        let phase = match input.phase {
            ActionPhase::Pressed => "pressed",
            ActionPhase::Repeated => "repeated",
            ActionPhase::Released => "released",
            ActionPhase::Cancelled => "cancelled",
            ActionPhase::Changed => return Err(AdapterError::Input("invalid key phase")),
        };
        self.start_callback_with_event(
            session,
            CallbackTarget::Node(input.node),
            callback,
            |heap| {
                let event = heap.alloc_dict()?;
                let code = heap.alloc_string(&input.event.code.to_string())?;
                let key = heap.alloc_string(&input.event.key.to_string())?;
                let phase = heap.alloc_string(phase)?;
                let mods = input.event.modifiers;
                for (i, (name, value)) in [
                    ("target", target),
                    ("code", code),
                    ("key", key),
                    ("phase", phase),
                    ("shift", Value::bool(mods.shift())),
                    ("ctrl", Value::bool(mods.ctrl())),
                    ("alt", Value::bool(mods.alt())),
                    ("meta", Value::bool(mods.meta())),
                ]
                .into_iter()
                .enumerate()
                {
                    let key = heap.alloc_string(name)?;
                    heap.dict_store(event, i as u32, key, value)?;
                }
                Ok(event)
            },
        )
    }
    /// Publish control state and dispatch callbacks; stage feedback waits for a settled batch.
    pub fn interactions(
        &mut self,
        session: &mut Session,
        events: &[reel_ui::stage::NodeEvent],
    ) -> Result<bool, AdapterError> {
        self.live(session)?;
        let origin = self.stage.feedback_origin(
            self.vm.heap(),
            self.scheduler.batch_closed() && self.reactive_settled(),
        );
        let mut changed = false;
        let mut callbacks = Vec::new();
        for event in events {
            match event {
                reel_ui::stage::NodeEvent::Interaction(event) => {
                    if self.stage.interaction(self.vm.heap_mut(), event)? {
                        changed = true;
                        if let Some((target, callback)) = self
                            .stage
                            .interaction_callback(self.vm.heap(), event.node)?
                        {
                            callbacks
                                .try_reserve(1)
                                .map_err(|_| AdapterError::Allocation)?;
                            callbacks.push((event.node, target, callback, event.state));
                        }
                    }
                }
                reel_ui::stage::NodeEvent::Scroll(event) => {
                    if event.input {
                        self.virtual_scroll_input(event.node)?;
                    }
                    let (updated, accepted_y) = self.stage.scroll(self.vm.heap_mut(), event)?;
                    changed |= updated;
                    if !event.input && accepted_y {
                        self.virtual_scroll_layout(event)?;
                    }
                }
                reel_ui::stage::NodeEvent::VirtualList(event) => {
                    changed |= self.virtual_feedback(event)?;
                }
                _ => {}
            }
        }
        if changed {
            self.stage.record_change(origin);
            self.sync_stage(session)?;
        }
        // Each callback sees the complete batch's current node state and its
        // own immutable transition. No events or tasks are made without a handler.
        for (node, target, callback, state) in callbacks {
            self.start_callback_with_event(
                session,
                CallbackTarget::Node(node),
                callback,
                |heap| {
                    super::observable::record(
                        heap,
                        &[
                            ("target", target),
                            ("hover", Value::bool(state.hover)),
                            ("pressed", Value::bool(state.pressed)),
                            ("focused", Value::bool(state.focused)),
                            ("disabled", Value::bool(state.disabled)),
                            ("focus_visible", Value::bool(state.focus_visible)),
                        ],
                        &[],
                    )
                },
            )?;
        }
        Ok(changed)
    }

    /// Called after the host routes a control activation through accepted geometry.
    /// Current node liveness, ancestor flags and modal scope are checked before task creation.
    pub fn click(&mut self, session: &mut Session, node: NodeId) -> Result<bool, AdapterError> {
        self.live(session)?;
        let Some((target, closure)) = self.stage.click(self.vm.heap(), node)? else {
            return Ok(false);
        };
        self.start_callback_with_event(session, CallbackTarget::Node(node), closure, |heap| {
            let event = heap.alloc_dict()?;
            let key = heap.alloc_string("target")?;
            heap.dict_store(event, 0, key, target)?;
            Ok(event)
        })
    }

    /// Route a presented popup's close request through its normal node lifetime.
    pub fn dismiss_popup(
        &mut self,
        session: &mut Session,
        input: &reel_ui::stage::NodePopupDismiss,
    ) -> Result<bool, AdapterError> {
        self.live(session)?;
        let Some((target, callback)) = self.stage.dismiss_popup(self.vm.heap(), input.node)? else {
            return Ok(false);
        };
        self.start_callback_with_event(
            session,
            CallbackTarget::Node(input.node),
            callback,
            |heap| {
                let reason = heap.alloc_string(match input.reason {
                    reel_ui::widgets::PopupDismiss::Outside => "outside",
                    reel_ui::widgets::PopupDismiss::Back => "back",
                })?;
                super::observable::record(heap, &[("target", target), ("reason", reason)], &[])
            },
        )
    }

    pub fn text_link(
        &mut self,
        session: &mut Session,
        link: &reel_ui::stage::NodeLink,
    ) -> Result<bool, AdapterError> {
        self.live(session)?;
        let Some((target, callback)) = self.stage.text_link(self.vm.heap(), link)? else {
            return Ok(false);
        };
        self.start_callback_with_event(session, CallbackTarget::Node(link.node), callback, |heap| {
            let id = heap.alloc_string(&link.id)?;
            super::observable::record(heap, &[("target", target), ("id", id)], &[])
        })
    }

    pub fn input_action(
        &mut self,
        session: &mut Session,
        action: &reel_ui::stage::NodeAction,
    ) -> Result<bool, AdapterError> {
        self.live(session)?;
        let Some(selected) = self.stage.input_action(self.vm.heap_mut(), action)? else {
            return Ok(false);
        };
        use reel_ui::input::ActionPhase;
        let phase = match selected.phase {
            ActionPhase::Pressed => "pressed",
            ActionPhase::Changed => "changed",
            ActionPhase::Repeated => "repeated",
            ActionPhase::Released => "released",
            ActionPhase::Cancelled => "cancelled",
        };
        self.start_callback_with_event(
            session,
            CallbackTarget::Node(action.node),
            selected.closure,
            |heap| {
                let event = heap.alloc_dict()?;
                let name = heap.alloc_string(&action.action)?;
                let phase = heap.alloc_string(phase)?;
                for (i, (name, value)) in [
                    ("target", selected.target),
                    ("action", name),
                    ("value", Value::float(selected.value.into())),
                    ("phase", phase),
                ]
                .into_iter()
                .enumerate()
                {
                    let key = heap.alloc_string(name)?;
                    heap.dict_store(event, i as u32, key, value)?;
                }
                Ok(event)
            },
        )
    }

    /// Apply the user proposal and schedule its node-owned callback.
    pub fn change(
        &mut self,
        session: &mut Session,
        change: &reel_ui::stage::NodeChange,
    ) -> Result<bool, AdapterError> {
        self.live(session)?;
        let Some((target, closure, value)) = self.stage.change(self.vm.heap_mut(), change)? else {
            return Ok(false);
        };
        self.stage.record_change(stage::ProjectionOrigin::Authored);
        self.sync_stage(session)?;
        if closure.tag() != ValueTag::Null {
            self.start_callback_with_event(
                session,
                CallbackTarget::Node(change.node),
                closure,
                |heap| {
                    let event = heap.alloc_dict()?;
                    for (i, (name, value)) in [("target", target), ("value", value)]
                        .into_iter()
                        .enumerate()
                    {
                        let key = heap.alloc_string(name)?;
                        heap.dict_store(event, i as u32, key, value)?;
                    }
                    Ok(event)
                },
            )?;
        }
        Ok(true)
    }

    /// Composition stays in the widget; only committed values enter script state.
    pub fn text_input(
        &mut self,
        session: &mut Session,
        input: &reel_ui::stage::NodeText,
    ) -> Result<bool, AdapterError> {
        self.live(session)?;
        use stage::text_input::InputAction;
        let callback = match self.stage.text_input(self.vm.heap_mut(), input)? {
            InputAction::Ignored => return Ok(false),
            InputAction::Applied => None,
            InputAction::Notify {
                target,
                callback,
                value,
            } => Some((target, callback, value)),
            InputAction::History { target, redo } => {
                let method = self
                    .vm
                    .bind_host_method(target, if redo { "redo" } else { "undo" })?
                    .expect("registered editor method");
                if !self.start_text_operation(session, input, method, &[], Context::Ordinary)? {
                    return Ok(false);
                }
                None
            }
            InputAction::Filter {
                target,
                proposal,
                filter,
            } => {
                let function = self
                    .natives
                    .text_filter
                    .ok_or(AdapterError::Input("missing editor filter adapter"))?;
                let method = self.vm.bind_native(target, function)?;
                if !self.start_text_operation(
                    session,
                    input,
                    method,
                    &[proposal, filter],
                    Context::NoWait,
                )? {
                    return Ok(false);
                }
                None
            }
        };
        self.stage.record_change(stage::ProjectionOrigin::Authored);
        self.sync_stage(session)?;
        if let Some((target, closure, value)) = callback {
            self.start_text_callback(session, input.node, target, closure, value)?;
        }
        Ok(true)
    }

    pub(super) fn start_text_callback(
        &mut self,
        session: &mut Session,
        node: NodeId,
        target: Value,
        closure: Value,
        value: Value,
    ) -> Result<(), AdapterError> {
        if closure.tag() != ValueTag::Null {
            self.start_callback_with_event(session, CallbackTarget::Node(node), closure, |heap| {
                let event = heap.alloc_dict()?;
                for (i, (name, value)) in [("target", target), ("value", value)]
                    .into_iter()
                    .enumerate()
                {
                    let key = heap.alloc_string(name)?;
                    heap.dict_store(event, i as u32, key, value)?;
                }
                Ok(event)
            })?;
        }
        Ok(())
    }

    // Build the input payload only when the callable accepts an argument.
    // Task creation and node ownership follow the same path for every handler.
    fn start_callback_with_event(
        &mut self,
        session: &mut Session,
        target: CallbackTarget,
        closure: Value,
        event: impl FnOnce(&mut aside_vm::Heap) -> Result<Value, AdapterError>,
    ) -> Result<bool, AdapterError> {
        let argument = if self.vm.callable_has_parameters(closure)? {
            Some(event(self.vm.heap_mut())?)
        } else {
            None
        };
        self.scheduler.start_callback(
            &mut self.vm,
            session,
            target,
            closure,
            argument.as_slice(),
            Context::Ordinary,
        )?;
        Ok(true)
    }
}
