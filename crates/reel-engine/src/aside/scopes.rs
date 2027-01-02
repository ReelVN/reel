//! Native callback lifetimes share the ordinary host-owner and task protocols.
//! Nominal methods are shared; each handle retains only its lifetime state.
use super::queue::ChargedQueue;
use super::*;

/// Source type for operations that use the same lifetime rules as `validate_owner`.
pub(super) fn owner_type() -> aside_compiler::semantic::TypeHint {
    use aside_compiler::semantic::TypeHint;
    use aside_host::source::{named, nullable};
    nullable(TypeHint::Union(vec![
        named("reel::types::Node"),
        named("reel::types::Scope"),
    ]))
}

pub(super) fn describe(api: &mut aside_host::source::Api) {
    use aside_compiler::semantic::TypeHint;
    use aside_host::source::{Member, NamedType, named, nullable};
    let scope = named("reel::types::Scope");
    let node = named("reel::types::Node");
    api.refine(
        "reel::stage::show",
        TypeHint::Any,
        &[
            ("parent", node.clone()),
            (
                "build",
                TypeHint::Callable(vec![scope.clone()], Box::new(node.clone())),
            ),
        ],
    );
    api.refine(
        "reel::scope",
        TypeHint::Any,
        &[
            ("body", TypeHint::Closure),
            ("owner", nullable(node.clone())),
        ],
    );
    api.refine(
        "reel::reading",
        TypeHint::Any,
        &[
            ("body", TypeHint::Closure),
            ("owner", nullable(node.clone())),
        ],
    );
    for (method, result, parameters) in [
        (
            "spawn",
            named("reel::types::Task"),
            vec![("work", TypeHint::Closure)],
        ),
        (
            "add",
            node.clone(),
            vec![("parent", node.clone()), ("node", node.clone())],
        ),
        (
            "override",
            named("reel::types::Override"),
            vec![("node", node.clone()), ("properties", TypeHint::Dict)],
        ),
        (
            "offset",
            named("reel::types::Override"),
            vec![("node", node)],
        ),
        ("cancel", TypeHint::Bool, Vec::new()),
        ("wait", TypeHint::Null, Vec::new()),
        ("finish", TypeHint::Bool, vec![("value", TypeHint::Any)]),
    ] {
        let mut parameters = parameters;
        parameters.push(("scope", scope.clone()));
        api.refine(&format!("reel::scope::{method}"), result, &parameters);
    }
    api.native_mut("reel::scope::add").returns_parameter("node");
    api.refine(
        "reel::override::remove",
        TypeHint::Null,
        &[("token", named("reel::types::Override"))],
    );
    api.types.push(NamedType::new(
        "reel::types::Scope",
        "A callback lifetime that owns tasks, activities, nodes and property overrides.",
        [
            "spawn", "add", "override", "offset", "cancel", "finish", "wait",
        ]
        .into_iter()
        .map(|method| {
            Member::method(
                api.native(&format!("reel::scope::{method}"))
                    .clone()
                    .bound(method),
            )
        })
        .collect(),
    ));
    api.types.push(NamedType::new(
        "reel::types::Override",
        "A temporary property layer owned by a scope.",
        vec![Member::method(
            api.native("reel::override::remove").clone().bound("remove"),
        )],
    ));
}

use aside_vm::executor::FrameId;
use aside_vm::{Heap, ValueTag};

const TAG: i64 = super::host_tag::HostTag::Scope as i64;
pub(super) fn is_scope(heap: &Heap, value: Value) -> bool {
    heap.host_payload(value, 0)
        .is_ok_and(|tag| tag.as_int() == Some(TAG))
}

#[derive(Clone, Copy)]
pub(super) struct Scope {
    pub task: TaskId,
    pub frame: FrameId,
    pub(super) exit: Option<ScopeExit>,
    root: RootToken,
}

#[derive(Clone, Copy)]
pub(super) enum ScopeExit {
    Cancel,
    Finish,
}

#[derive(Default)]
pub(super) struct Scopes {
    pub live: ChargedQueue<Scope>,
    checked_retirement: Option<u64>,
    // Only the closing scope scans host roots. No other layer mirrors its progress.
    pub(super) roots: std::ops::Range<u32>,
}

pub(super) struct ScopesSnapshot {
    live: Vec<Scope>,
    checked_retirement: Option<u64>,
    roots: std::ops::Range<u32>,
}

impl Scopes {
    pub(super) fn snapshot(&self) -> ScopesSnapshot {
        ScopesSnapshot {
            live: self.live.to_vec(),
            checked_retirement: self.checked_retirement,
            roots: self.roots.clone(),
        }
    }

    pub(super) fn restore(snapshot: &ScopesSnapshot, heap: &Heap) -> Result<Self, AdapterError> {
        Ok(Self {
            live: ChargedQueue::from_vec(heap, snapshot.live.clone())?,
            checked_retirement: snapshot.checked_retirement,
            roots: snapshot.roots.clone(),
        })
    }

    pub(super) fn clear(&mut self) {
        *self = Self::default();
    }
}

pub(super) fn validate_owner(
    heap: &Heap,
    stage: &stage::StageBinding,
    owner: Value,
) -> Result<(), AdapterError> {
    if owner.tag() != ValueTag::Null && heap.host_payload(owner, 0)?.as_int() != Some(TAG) {
        stage.id(heap, owner)?;
    }
    Ok(())
}

pub(super) fn owner_live(heap: &Heap, owner: Value) -> bool {
    owner.tag() == ValueTag::Null || heap.host_fields(owner).is_ok()
}

impl Session {
    /// Resolve an optional owner before admitting work. A null argument inherits
    /// the current scope, the task's owner, or the session in that order.
    pub(super) fn activity_owner(
        &self,
        task: TaskId,
        requested: Value,
    ) -> Result<Value, AdapterError> {
        let owner = if requested.tag() == ValueTag::Null {
            self.default_activity_owner(task)?
        } else {
            requested
        };
        validate_owner(self.vm.heap(), &self.fg.stage, owner)?;
        Ok(owner)
    }

    pub(super) fn dispatch_scope_wait(&mut self, ticket: HostTicket) -> Result<(), AdapterError> {
        let object = self.vm.host_arguments(ticket)?[0];
        if !self
            .current_scope(ticket.task)?
            .is_some_and(|scope| scope.same_bits(object))
        {
            return Err(AdapterError::Input("wait requires the current scope body"));
        }
        self.park_scope(ticket)
    }

    fn park_scope(&mut self, ticket: HostTicket) -> Result<(), AdapterError> {
        self.respond(ticket, HostResponse::Pending(ticket.wait_id()))
    }

    pub(super) fn current_scope(&self, task: TaskId) -> Result<Option<Value>, AdapterError> {
        self.fg.scopes
            .live
            .iter()
            .rev()
            .find(|s| s.task == task)
            .map(|s| {
                self.vm
                    .heap()
                    .root_value(s.root)
                    .map_err(AdapterError::from)
            })
            .transpose()
    }

    pub(super) fn scopes_pending(&self) -> bool {
        !self.fg.scopes.live.is_empty()
            && self.fg.scopes.checked_retirement != Some(self.vm.heap().host_retirement_revision())
    }

    fn close_scope(&mut self, index: usize) -> Result<(), AdapterError> {
        self.end_reading(self.fg.scopes.live[index].frame)?;
        let root = self.fg.scopes.live[index].root;
        let heap = self.vm.heap_mut();
        let value = heap.root_value(root)?;
        let overrides = heap.host_payload(value, 3)?;
        if overrides.tag() != ValueTag::Null {
            while heap.sequence_len(overrides)? != 0 {
                let token = heap.sequence_get(overrides, heap.sequence_len(overrides)? - 1)?;
                self.fg.stage.remove_layer(heap, token)?;
                heap.array_pop(overrides)?;
            }
        }
        let nodes = heap.host_payload(value, 2)?;
        if nodes.tag() != ValueTag::Null {
            while heap.sequence_len(nodes)? != 0 {
                let node = heap.sequence_get(nodes, heap.sequence_len(nodes)? - 1)?;
                self.fg.stage.remove_node(heap, node)?;
                heap.array_pop(nodes)?;
            }
        }
        heap.retire_host(value)?;
        heap.release_root(root)?;
        self.fg.scopes.live.remove(index);
        self.note_owner_retired();
        Ok(())
    }

    pub(super) fn cancel_task_regions(&mut self, task: TaskId) -> Result<(), AdapterError> {
        self.retire_task_region(task, None)
    }

    fn retire_task_region(
        &mut self,
        task: TaskId,
        after: Option<FrameId>,
    ) -> Result<(), AdapterError> {
        self.cancel_task_transitions(task, after)?;
        if after.is_some() {
            self.fg.activities.cancel_native(self.vm.heap_mut(), task)?;
            self.fg.scheduler.retire_issued(self.vm.heap_mut(), task)?;
            self.cancel_story_wait(task)?;
        }
        self.close_task_scopes(task, after)
    }

    fn close_task_scopes(
        &mut self,
        task: TaskId,
        after: Option<FrameId>,
    ) -> Result<(), AdapterError> {
        for index in (0..self.fg.scopes.live.len()).rev() {
            let scope = &self.fg.scopes.live[index];
            if scope.task == task && after.is_none_or(|frame| scope.frame.0 > frame.0) {
                self.close_scope(index)?;
            }
        }
        Ok(())
    }

    /// Scope and transition revocation use the same native cancellation barrier.
    pub(super) fn cancel_native_region(
        &mut self,
        task: TaskId,
        frame: FrameId,
    ) -> Result<(), AdapterError> {
        self.end_native_region(task, frame, None)
    }

    fn end_native_region(
        &mut self,
        task: TaskId,
        frame: FrameId,
        result: Option<Value>,
    ) -> Result<(), AdapterError> {
        if let Some(value) = result {
            self.vm.finish_host_callback(task, frame, value)?;
        } else {
            self.vm.cancel_host_callback(task, frame)?;
        }
        self.retire_task_region(task, Some(frame))
    }

    pub(super) fn maintain_scopes(&mut self) -> Result<(), AdapterError> {
        if !self.scopes_pending() {
            return Ok(());
        }
        let retirement = self.vm.heap().host_retirement_revision();
        let mut index = 0;
        while index < self.fg.scopes.live.len() {
            let scope = &self.fg.scopes.live[index];
            let object = self.vm.heap().root_value(scope.root)?;
            let owner = self.vm.heap().host_payload(object, 1)?;
            if scope.exit.is_none() && owner_live(self.vm.heap(), owner) {
                index += 1;
                continue;
            }
            let task = scope.task;
            let result = if matches!(scope.exit, Some(ScopeExit::Finish)) {
                Some(self.vm.heap().host_payload(object, 4)?)
            } else {
                None
            };
            self.end_native_region(task, scope.frame, result)?;
            self.close_scope(index)?;
        }
        self.fg.scopes.checked_retirement = Some(retirement);
        Ok(())
    }

    pub(super) fn dispatch_scope_exit(
        &mut self,
        ticket: HostTicket,
        exit: ScopeExit,
    ) -> Result<(), AdapterError> {
        let object = self.vm.host_arguments(ticket)?[0];
        let value = if matches!(exit, ScopeExit::Finish) {
            self.vm.host_arguments(ticket)?[1]
        } else {
            Value::NULL
        };
        match self.vm.heap().host_fields(object) {
            Ok(_) if !is_scope(self.vm.heap(), object) => {
                return Err(AdapterError::Input("scope exit requires a scope"));
            }
            Ok(_) | Err(aside_vm::HeapError::RetiredHost) => {}
            Err(error) => return Err(error.into()),
        }
        let mut requested = false;
        for scope in self.fg.scopes.live.iter_mut() {
            if self.vm.heap().root_value(scope.root)?.same_bits(object) {
                requested = scope.exit.is_none();
                if requested {
                    self.vm.heap_mut().set_host_payload(object, 4, value)?;
                    scope.exit = Some(exit);
                    self.fg.scopes.checked_retirement = None;
                }
                break;
            }
        }
        // Complete this call before maintenance can revoke its own callback region.
        self.respond_ready(ticket, Value::bool(requested))
    }

    pub(super) fn dispatch_scope(
        &mut self,
        ticket: HostTicket,
        symbol: &str,
    ) -> Result<(), AdapterError> {
        let show = symbol == "reel::stage::show";
        if ticket.input == NativeInput::Entry {
            if ticket.context.no_wait || ticket.context.init || ticket.context.derived {
                return Err(VmError::Effect.into());
            }
            let args = self.vm.host_arguments(ticket)?;
            let (body, requested_owner) = if show {
                (args[1], args[0])
            } else if symbol == "reel::story::record" {
                (args[1], Value::NULL)
            } else {
                (args[0], args[1])
            };
            let takes_scope = self.vm.callable_has_parameters(body)?;
            if show && !takes_scope {
                return Err(AdapterError::Input(
                    "stage.show builder must accept a scope",
                ));
            }
            // CallScript stores this one scope value in the native continuation.
            // Validate its only configurable response limit before preparation.
            if self.vm.limits().max_continuation_values == 0
                || (takes_scope && self.vm.limits().max_arguments == 0)
            {
                return Err(VmError::Limit.into());
            }
            let owner = if show {
                self.fg.stage.id(self.vm.heap(), requested_owner)?;
                requested_owner
            } else {
                self.activity_owner(ticket.task, requested_owner)?
            };
            self.fg.scopes.live.reserve_one(self.vm.heap())?;
            let heap = self.vm.heap_mut();
            let fields = heap.alloc_dict()?;
            let object = heap.alloc_host(
                fields,
                &[
                    Value::int(TAG),
                    owner,
                    Value::NULL,
                    Value::NULL,
                    Value::NULL,
                ],
                Some(&results::READONLY),
            )?;
            set_host_type(heap, object, "reel::types::Scope")?;
            let root = self
                .vm
                .heap_mut()
                .add_root(self.fg.root_owner, RootKind::Host, object)?;
            if matches!(symbol, "reel::reading" | "reel::story::record")
                && let Err(error) = self.begin_reading(ticket)
            {
                self.vm.heap_mut().release_root(root)?;
                return Err(error);
            }
            // The ticket, callable and native slots remain the ones just checked.
            // CallScript now writes only existing roots; it allocates no storage
            // and cannot reject an author-controlled limit after Reading commits.
            let arguments = if takes_scope {
                std::slice::from_ref(&object)
            } else {
                &[]
            };
            if let Err(error) = self.call_script(ticket, body, arguments, 0, &[object]) {
                self.vm.heap_mut().release_root(root)?;
                return Err(error);
            }
            self.fg.scopes.live.push_reserved(Scope {
                task: ticket.task,
                frame: ticket.frame,
                exit: None,
                root,
            });
            self.fg.scopes.checked_retirement = None;
        } else {
            let live = self
                .fg.scopes
                .live
                .iter()
                .position(|s| s.task == ticket.task && s.frame == ticket.frame);
            // Both a normal builder return and finish(value) resume this native.
            // Only the builder still owns a live scope. Finish already retired it.
            if show
                && ticket.input == NativeInput::CallbackReturned
                && let Some(index) = live
            {
                let page = self.vm.host_continuation(ticket)?[0];
                let parent = self.vm.host_arguments(ticket)?[0];
                let node = self.vm.host_resume_value(ticket)?;
                if let Err(error) = self.add_scope_node(page, parent, node, None) {
                    self.close_scope(index)?;
                    return Err(error);
                }
                return self.park_scope(ticket);
            }
            let response = match ticket.input {
                NativeInput::CallbackReturned => {
                    HostResponse::Ready(self.vm.host_resume_value(ticket)?)
                }
                NativeInput::CallbackFault => {
                    HostResponse::ForwardFault(self.vm.host_callback_fault(ticket)?.unwrap().id)
                }
                NativeInput::CallbackCancelled => HostResponse::Error(aside_vm::NewFault {
                    value: self.vm.heap_mut().alloc_string("ScopeCancelled")?,
                    code: aside_vm::FaultCode::core(FaultKind::Cancelled),
                    cause: None,
                }),
                _ => return Err(AdapterError::Input("unexpected scope continuation")),
            };
            if let Some(index) = live {
                self.close_scope(index)?;
            }
            self.respond(ticket, response)?;
        }
        Ok(())
    }

    pub(super) fn dispatch_scope_override(
        &mut self,
        ticket: HostTicket,
    ) -> Result<(), AdapterError> {
        let args = self.vm.host_arguments(ticket)?;
        let [scope, node, properties] = [args[0], args[1], args[2]];
        self.vm.heap().host_fields(scope)?;
        if !is_scope(self.vm.heap(), scope) {
            return Err(AdapterError::Input("override requires a scope"));
        }
        let token = self
            .fg.stage
            .create_override(self.vm.heap_mut(), [scope, node, properties])?;
        self.respond_ready(ticket, token)
    }

    pub(super) fn dispatch_scope_offset(&mut self, ticket: HostTicket) -> Result<(), AdapterError> {
        let args = self.vm.host_arguments(ticket)?;
        let arguments = [args[0], args[1], args[2], args[3]];
        self.vm.heap().host_fields(arguments[0])?;
        if !is_scope(self.vm.heap(), arguments[0]) {
            return Err(AdapterError::Input("offset requires a scope"));
        }
        let token = self.fg.stage.create_offset(self.vm.heap_mut(), arguments)?;
        self.respond_ready(ticket, token)
    }

    pub(super) fn dispatch_override_remove(
        &mut self,
        ticket: HostTicket,
    ) -> Result<(), AdapterError> {
        let token = self.vm.host_arguments(ticket)?[0];
        self.fg.stage.remove_layer(self.vm.heap_mut(), token)?;
        self.fg.activities.after_script();
        self.respond_ready(ticket, Value::NULL)
    }

    pub(super) fn dispatch_scope_add(&mut self, ticket: HostTicket) -> Result<(), AdapterError> {
        let args = self.vm.host_arguments(ticket)?;
        let [scope, parent, node, index] = [args[0], args[1], args[2], args[3]];
        let index = if index.tag() == ValueTag::Null {
            None
        } else {
            Some(
                index
                    .as_int()
                    .ok_or(AdapterError::Input("child index must be an integer"))?,
            )
        };
        if self.vm.heap().host_payload(scope, 0)?.as_int() != Some(TAG) {
            return Err(AdapterError::Input("scope.add requires a scope"));
        }
        self.add_scope_node(scope, parent, node, index)?;
        self.respond_ready(ticket, node)
    }

    fn add_scope_node(
        &mut self,
        scope: Value,
        parent: Value,
        node: Value,
        index: Option<i64>,
    ) -> Result<(), AdapterError> {
        let heap = self.vm.heap_mut();
        let mut nodes = heap.host_payload(scope, 2)?;
        if nodes.tag() == ValueTag::Null {
            nodes = heap.alloc_array(&[])?;
            heap.set_host_payload(scope, 2, nodes)?;
        }
        // Charge and trace registration before mounting; a failed mount keeps
        // the caller's node and the scope's ownership unchanged.
        heap.array_push(nodes, node)?;
        if let Err(error) = self.fg.stage.add_node(heap, parent, node, index) {
            heap.array_pop(nodes)?;
            return Err(error);
        }
        Ok(())
    }
}
