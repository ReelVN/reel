//! Page tasks share the ordinary result and cancellation machinery.
use super::*;

impl SessionVm {
    fn page_task(
        &mut self,
        session: &mut Session,
        root: Value,
        e: Value,
        retry: bool,
    ) -> Result<Value, AdapterError> {
        let task = get(self.vm.heap(), e, E::Task)?;
        if task.tag() != ValueTag::Null
            && (get(self.vm.heap(), e, E::Node)?.tag() != ValueTag::Null
                || field(self.vm.heap(), task, 0)?.as_bool() == Some(true)
                || !retry)
        {
            return Ok(task);
        }
        let function = self
            .natives
            .page_produce
            .ok_or(AdapterError::Input("missing page producer"))?;
        let task = self.results.create_task(&mut self.vm, root)?;
        let request = self.vm.heap_mut().alloc_array(&[root, e, task])?;
        let closure = self.vm.bind_native(request, function)?;
        self.scheduler.start_callback(
            &mut self.vm,
            session,
            CallbackTarget::Result(task),
            closure,
            &[],
            Context::NoWait,
        )?;
        put(self.vm.heap_mut(), e, E::Task, task)?;
        Ok(task)
    }
    pub(super) fn page_operation(
        &mut self,
        session: &mut Session,
        t: HostTicket,
        method: StackMethod,
    ) -> Result<(), AdapterError> {
        let args = self.vm.host_arguments(t)?;
        let (root, key) = (args[0], args[1]);
        self.stage.id(self.vm.heap(), root)?;
        let s = state(self.vm.heap(), root)?;
        if get(self.vm.heap(), s, S::Tag)?.as_int() != Some(PAGE) {
            return Err(AdapterError::Input("expected page stack"));
        }
        let e = find(self.vm.heap(), get(self.vm.heap(), s, S::Sorted)?, key)?
            .ok_or(AdapterError::Input("unknown page key"))?;
        let node = get(self.vm.heap(), e, E::Node)?;
        let response = match method {
            StackMethod::Get => node,
            StackMethod::Ensure => self.page_task(session, root, e, true)?,
            StackMethod::Select => self.select_page(session, root, s, e, key)?,
            StackMethod::Evict => {
                if keys::compare(self.vm.heap(), field(self.vm.heap(), root, 0)?, key)?.is_eq() {
                    let message = self
                        .vm
                        .heap_mut()
                        .alloc_string("cannot evict the selected page")?;
                    return self.respond_language_error(t, FaultKind::InvalidState, message);
                }
                if node.tag() == ValueTag::Null {
                    Value::bool(false)
                } else {
                    let wrapper = get(self.vm.heap(), e, E::Wrapper)?;
                    self.stage.remove_node(self.vm.heap_mut(), wrapper)?;
                    if get(self.vm.heap(), s, S::Selected)?.same_bits(e) {
                        put(self.vm.heap_mut(), s, S::Selected, Value::NULL)?;
                    }
                    for f in [E::Node, E::Wrapper, E::Task] {
                        put(self.vm.heap_mut(), e, f, Value::NULL)?;
                    }
                    Value::bool(true)
                }
            }
        };
        self.respond_ready(t, response)
    }

    fn select_page(
        &mut self,
        session: &mut Session,
        root: Value,
        s: Value,
        e: Value,
        key: Value,
    ) -> Result<Value, AdapterError> {
        let property = PropertyId {
            host: root,
            field: PageField::Value.index() as u32,
        };
        if !self.vm.heap().property_source(property)?.1 {
            return Err(HeapError::ReadOnly.into());
        }
        let commit = self
            .natives
            .commit_page_selection
            .ok_or(AdapterError::Input("missing page selection adapter"))?;
        let serial = Value::int(
            get(self.vm.heap(), s, S::SelectionRequest)?
                .as_int()
                .unwrap()
                .wrapping_add(1),
        );
        let producer = self.page_task(session, root, e, true)?;
        let task = self.results.create_task(&mut self.vm, root)?;
        let request = self
            .vm
            .heap_mut()
            .alloc_array(&[root, key, serial, producer])?;
        let closure = self.vm.bind_native(request, commit)?;
        self.scheduler.start_callback(
            &mut self.vm,
            session,
            CallbackTarget::Result(task),
            closure,
            &[],
            Context::Ordinary,
        )?;
        put(self.vm.heap_mut(), s, S::SelectionRequest, serial)?;
        Ok(task)
    }

    pub(super) fn commit_page_selection(&mut self, t: HostTicket) -> Result<(), AdapterError> {
        let request = self.vm.host_arguments(t)?[0];
        let root = get(self.vm.heap(), request, 0u32)?;
        let s = state(self.vm.heap(), root)?;
        let serial = get(self.vm.heap(), request, 2u32)?;
        if !get(self.vm.heap(), s, S::SelectionRequest)?.same_bits(serial) {
            self.respond_ready(t, Value::NULL)
        } else if t.input == NativeInput::Entry {
            let producer = get(self.vm.heap(), request, 3u32)?;
            let wait = self
                .natives
                .result_await
                .ok_or(AdapterError::Input("missing page task await adapter"))?;
            let closure = self.vm.bind_native(producer, wait)?;
            self.call_script(t, closure, &[], 0, &[])
        } else if t.input == NativeInput::CallbackFault {
            self.forward_host_fault(t)
        } else {
            let node = self.vm.host_resume_value(t)?;
            let key = get(self.vm.heap(), request, 1u32)?;
            self.vm.heap_mut().write_host_property(
                PropertyId {
                    host: root,
                    field: PageField::Value.index() as u32,
                },
                key,
                true,
            )?;
            self.respond_ready(t, node)
        }
    }
    pub(super) fn page_produce(&mut self, t: HostTicket) -> Result<(), AdapterError> {
        let request = self.vm.host_arguments(t)?[0];
        let root = get(self.vm.heap(), request, 0u32)?;
        let e = get(self.vm.heap(), request, 1u32)?;
        self.stage.id(self.vm.heap(), root)?;
        if t.input == NativeInput::Entry {
            let build = get(self.vm.heap(), e, E::Build)?;
            self.call_script(t, build, &[], 0, &[request])
        } else if t.input == NativeInput::CallbackFault {
            self.forward_host_fault(t)
        } else {
            let node = self.vm.host_resume_value(t)?;
            let candidate = self.stage.id(self.vm.heap(), node);
            let unattached = candidate.as_ref().is_ok_and(|id| {
                self.stage
                    .scene
                    .node(*id)
                    .is_some_and(|node| node.parent.is_none())
                    && self.stage.scene.root() != Some(*id)
            });
            if !unattached {
                let id = self.stage.id(self.vm.heap(), root)?;
                let origin = self
                    .stage
                    .scene
                    .node(id)
                    .unwrap()
                    .props
                    .appearance_origin
                    .as_deref();
                let message = origin.map_or_else(
                    || "page factory must return an unattached live Node".to_owned(),
                    |origin| format!("{origin}: page factory must return an unattached live Node"),
                );
                let details = self.vm.heap_mut().alloc_string(&message)?;
                return self.respond_language_error(t, FaultKind::Type, details);
            }
            let mut args = layout(self.vm.heap_mut())?;
            args[stage::NodeProperty::Visible.index()] = Value::bool(false);
            args[stage::NodeProperty::Stretch.index()] = self.vm.heap_mut().alloc_string("both")?;
            let children = self.vm.heap_mut().alloc_array(&[node])?;
            args.push(children);
            let origin = self.stage_origin(t);
            let wrapper = self.stage.create(
                self.vm.heap_mut(),
                stage::shape::Shape::Stack,
                &args,
                origin,
            )?;
            self.stage
                .add_node(self.vm.heap_mut(), root, wrapper, None)?;
            put(self.vm.heap_mut(), e, E::Node, node)?;
            put(self.vm.heap_mut(), e, E::Wrapper, wrapper)?;
            self.respond_ready(t, node)
        }
    }
    pub(super) fn pages_watch(
        &mut self,
        session: &mut Session,
        t: HostTicket,
        output: Value,
        s: Value,
    ) -> Result<(), AdapterError> {
        let (root, selected) =
            self.observe_page_selection(s, PageField::Value.index(), "unknown page key")?;
        let mut ready = true;
        if selected.tag() != ValueTag::Null {
            self.vm.heap_mut().observe_read(selected, None)?;
            let task = self.page_task(session, root, selected, false)?;
            self.vm.heap_mut().observe_read(task, Some(0))?;
            ready = !field(self.vm.heap(), task, 0)?.as_bool().unwrap();
            if ready && get(self.vm.heap(), selected, E::Node)?.tag() == ValueTag::Null {
                self.vm.heap_mut().end_derived(output)?;
                if let Some(VmCompletion::Error(error)) =
                    results::response(self.vm.heap_mut(), task)?
                {
                    return self.respond(t, HostResponse::Error(error));
                }
            }
        }
        if ready {
            let previous = get(self.vm.heap(), s, S::Selected)?;
            if !previous.same_bits(selected) {
                for (entry, visible) in [(previous, false), (selected, true)] {
                    if entry.tag() != ValueTag::Null {
                        let wrapper = get(self.vm.heap(), entry, E::Wrapper)?;
                        self.vm.heap_mut().write_host_property(
                            PropertyId {
                                host: wrapper,
                                field: stage::NodeProperty::Visible.index() as u32,
                            },
                            Value::bool(visible),
                            false,
                        )?;
                    }
                }
                put(self.vm.heap_mut(), s, S::Selected, selected)?;
            }
        }
        put(self.vm.heap_mut(), s, S::Initialized, Value::bool(true))?;
        self.vm.heap_mut().commit_derived(output, root)?;
        self.vm.heap_mut().end_derived(output)?;
        self.respond_ready(t, root)
    }
}

impl stage::StageBinding {
    pub(in crate::aside) fn pages_ready(&self, h: &Heap) -> bool {
        for &id in &self.page_stacks {
            let mut cursor = Some(id);
            let mut mounted = false;
            while let Some(id) = cursor {
                let Some(node) = self.scene.node(id) else {
                    break;
                };
                if !node.props.visible {
                    break;
                }
                if Some(id) == self.scene.root() {
                    mounted = true;
                    break;
                }
                cursor = node.parent;
            }
            if !mounted {
                continue;
            }
            let ready = (|| -> Result<bool, AdapterError> {
                let root = self.value(h, id)?;
                let s = state(h, root)?;
                let key = field(h, root, 0)?;
                let selected = get(h, s, S::Selected)?;
                if key.tag() == ValueTag::Null {
                    return Ok(selected.tag() == ValueTag::Null);
                }
                Ok(selected.tag() != ValueTag::Null
                    && keys::compare(h, key, get(h, selected, E::Key)?)?.is_eq())
            })();
            if !ready.unwrap_or(false) {
                return false;
            }
        }
        true
    }
}
