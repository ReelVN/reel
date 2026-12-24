//! Programmatic positioning and edge navigation own one keyed target per list.
use super::*;
#[repr(u32)]
enum T {
    Key,
    Align,
    Result,
    Navigation,
    Expected,
    Armed,
}
fn field(h: &Heap, t: Value, f: T) -> Result<Value, HeapError> {
    h.sequence_get(t, f as u32)
}

struct ResolvedTarget {
    request: Value,
    result: Value,
    row: Value,
}

/// Validate only this producer when its accepted barrier is about to settle.
pub(in crate::aside) fn presentation_current(
    heap: &mut Heap,
    stage: &stage::StageBinding,
    result: Value,
    owner: Value,
    evaluating: Option<Value>,
) -> Result<bool, AdapterError> {
    if owner.tag() == ValueTag::Null || crate::aside::scopes::is_scope(heap, owner) {
        return Ok(true);
    }
    let id = stage.id(heap, owner)?;
    if !matches!(
        stage.scene.node(id).map(|n| &n.kind),
        Some(NodeKind::VirtualList(_))
    ) {
        return Ok(true);
    }
    let s = state(heap, owner)?;
    let target = get(heap, s, S::Target)?;
    if target.tag() == ValueTag::Null || !field(heap, target, T::Result)?.same_bits(result) {
        return Ok(true);
    }
    if heap.derived_is_current(get(heap, s, S::Window)?, evaluating)? {
        return Ok(true);
    }
    heap.set_field(target, T::Armed as u32, Value::int(-1))?;
    // Rebuild even when an upstream derive publishes the same value, so this
    // invalidated result always gets a new measured window and accepted frame.
    request_window(heap, s)?;
    Ok(false)
}

impl SessionVm {
    pub(super) fn virtual_geometry(
        &self,
        s: Value,
    ) -> Result<Option<ScrollGeometry>, AdapterError> {
        let list = self.stage.id(self.vm.heap(), node(self.vm.heap(), s)?)?;
        Ok(self.stage.virtual_scrolls.geometry(list))
    }
    pub(in crate::aside) fn virtual_scroll_input(
        &mut self,
        scroll: NodeId,
    ) -> Result<(), AdapterError> {
        let Some(lists) = self.stage.virtual_scrolls.get(scroll) else {
            return Ok(());
        };
        for &list in lists.iter() {
            let host = self.stage.value(self.vm.heap(), list)?;
            let s = state(self.vm.heap(), host)?;
            if get(self.vm.heap(), s, S::Target)?.tag() != ValueTag::Null {
                self.virtual_target_cancel(s)?;
                request_window(self.vm.heap_mut(), s)?;
            }
        }
        Ok(())
    }
    /// Called only after the scroll property accepted this layout's requested
    /// offset. A clamp adjusts our prediction; it is not a newer author input.
    pub(in crate::aside) fn virtual_scroll_layout(
        &mut self,
        event: &reel_ui::stage::NodeScroll,
    ) -> Result<(), AdapterError> {
        let Some(lists) = self.stage.virtual_scrolls.get(event.node) else {
            return Ok(());
        };
        for &list in lists.iter() {
            let host = self.stage.value(self.vm.heap(), list)?;
            let s = state(self.vm.heap(), host)?;
            let t = get(self.vm.heap(), s, S::Target)?;
            if t.tag() == ValueTag::Null {
                continue;
            }
            let expected = field(self.vm.heap(), t, T::Expected)?;
            if expected.tag() != ValueTag::Null
                && stage::number(self.vm.heap(), expected)? == event.requested.y
                && event.requested.y != event.offset.y
            {
                self.virtual_target_invalidate(s)?;
                self.vm.heap_mut().set_field(
                    t,
                    T::Expected as u32,
                    Value::float(event.offset.y),
                )?;
            }
        }
        Ok(())
    }
    pub(in crate::aside) fn dispatch_list_scroll_to(
        &mut self,
        ticket: HostTicket,
    ) -> Result<(), AdapterError> {
        if ticket.context.no_wait || ticket.context.init || ticket.context.derived {
            return Err(AdapterError::Vm(aside_vm::executor::VmError::Effect));
        }
        let args = self.vm.host_arguments(ticket)?;
        let (host, key) = (args[0], args[1]);
        let align = match text::read_string(self.vm.heap(), args[2])?.as_str() {
            "nearest" => 0,
            "start" => 1,
            "center" => 2,
            "end" => 3,
            _ => {
                return Err(AdapterError::Input(
                    "scroll_to align must be nearest, start, center or end",
                ));
            }
        };
        let id = self.stage.id(self.vm.heap(), host)?;
        if !matches!(
            self.stage.scene.node(id).unwrap().kind,
            NodeKind::VirtualList(_)
        ) {
            return Err(AdapterError::Input("scroll_to requires a virtual list"));
        }
        let s = state(self.vm.heap(), host)?;
        self.virtual_target_cancel(s)?;
        let result = self
            .results
            .create_presentation(&mut self.vm, self.root_owner, host, None)?;
        let target = self.vm.heap_mut().alloc_array(&[
            key,
            Value::int(align),
            result,
            Value::NULL,
            Value::NULL,
            Value::int(-1),
        ])?;
        put(self.vm.heap_mut(), s, S::Target, target)?;
        request_window(self.vm.heap_mut(), s)?;
        self.respond_ready(ticket, result)
    }
    pub(super) fn virtual_target_cancel(&mut self, s: Value) -> Result<(), AdapterError> {
        if get(self.vm.heap(), s, S::Fault)?.as_int().is_some() {
            put(self.vm.heap_mut(), s, S::Fault, Value::NULL)?;
        }
        let t = get(self.vm.heap(), s, S::Target)?;
        if t.tag() != ValueTag::Null {
            let result = field(self.vm.heap(), t, T::Result)?;
            if result.tag() != ValueTag::Null && results::pending(self.vm.heap_mut(), result)? {
                results::finish_task(self.vm.heap_mut(), result, results::TaskResult::Cancelled)?;
                self.results.changed();
            }
            put(self.vm.heap_mut(), s, S::Target, Value::NULL)?;
            put(self.vm.heap_mut(), s, S::Navigation, Value::NULL)?;
        }
        Ok(())
    }
    pub(in crate::aside) fn virtual_result_cancelled(
        &mut self,
        owner: Value,
        result: Value,
    ) -> Result<(), AdapterError> {
        let Ok(id) = self.stage.id(self.vm.heap(), owner) else {
            return Ok(());
        };
        if !matches!(
            self.stage.scene.node(id).unwrap().kind,
            NodeKind::VirtualList(_)
        ) {
            return Ok(());
        }
        let s = state(self.vm.heap(), owner)?;
        let t = get(self.vm.heap(), s, S::Target)?;
        if t.tag() != ValueTag::Null && field(self.vm.heap(), t, T::Result)?.same_bits(result) {
            self.virtual_target_cancel(s)?;
            request_window(self.vm.heap_mut(), s)?;
        }
        Ok(())
    }
    fn resolve_virtual_target(&mut self, s: Value) -> Result<Option<ResolvedTarget>, AdapterError> {
        let request = get(self.vm.heap(), s, S::Target)?;
        if request.tag() == ValueTag::Null {
            return Ok(None);
        }
        let result = field(self.vm.heap(), request, T::Result)?;
        if result.tag() != ValueTag::Null && !results::pending(self.vm.heap_mut(), result)? {
            self.virtual_target_cancel(s)?;
            return Ok(None);
        }
        let key = field(self.vm.heap(), request, T::Key)?;
        let Some(row) = find(self.vm.heap(), get(self.vm.heap(), s, S::Sorted)?, key)? else {
            self.virtual_target_cancel(s)?;
            return Ok(None);
        };
        Ok(Some(ResolvedTarget {
            request,
            result,
            row,
        }))
    }
    pub(super) fn virtual_target_invalidate(&mut self, s: Value) -> Result<(), AdapterError> {
        let t = get(self.vm.heap(), s, S::Target)?;
        if t.tag() == ValueTag::Null {
            return Ok(());
        }
        let result = field(self.vm.heap(), t, T::Result)?;
        if result.tag() != ValueTag::Null && results::pending(self.vm.heap_mut(), result)? {
            self.results.disarm_presentation(&mut self.vm, result)?;
        }
        self.vm
            .heap_mut()
            .set_field(t, T::Armed as u32, Value::int(-1))?;
        Ok(())
    }
    /// A live target replaces anchor correction. Keep its row in the window
    /// even while waiting for the scroll owner's geometry.
    pub(super) fn virtual_target_position(
        &mut self,
        s: Value,
    ) -> Result<Option<Value>, AdapterError> {
        let Some(target) = self.resolve_virtual_target(s)? else {
            return Ok(None);
        };
        if get(self.vm.heap(), s, S::Fault)?.as_int().is_some() {
            put(self.vm.heap_mut(), s, S::Fault, Value::NULL)?;
        }
        let scroll = get(self.vm.heap(), s, S::Scroll)?;
        let scroll_y = (scroll.tag() != ValueTag::Null).then_some(aside_vm::PropertyId {
            host: scroll,
            field: stage::scroll::ScrollField::Y.index() as u32,
        });
        let geometry = self.virtual_geometry(s)?;
        if scroll_y.is_some() && geometry.is_none() {
            return Ok(Some(target.row));
        }
        let old_offset = num(self.vm.heap(), s, S::Offset)?;
        let expected = field(self.vm.heap(), target.request, T::Expected)?;
        if let Some(property) = scroll_y
            && expected.tag() != ValueTag::Null
        {
            let actual = self.vm.heap().host_property(property)?;
            if stage::number(self.vm.heap(), actual)? != stage::number(self.vm.heap(), expected)? {
                self.virtual_target_cancel(s)?;
                return Ok(None);
            }
        }
        let index = self
            .vm
            .heap()
            .sequence_get(target.row, INDEX)?
            .as_int()
            .unwrap() as u32;
        let top = prefix(self.vm.heap(), s, index)?;
        let row_height = height(self.vm.heap(), s, target.row)?;
        let start = num(self.vm.heap(), s, S::Start)?;
        let viewport = num(self.vm.heap(), s, S::End)? - start;
        let bottom = top + row_height;
        let align = field(self.vm.heap(), target.request, T::Align)?
            .as_int()
            .unwrap();
        let next = match align {
            1 => top,
            2 => top + (row_height - viewport) / 2.,
            3 => bottom - viewport,
            _ if (top >= start && bottom <= start + viewport)
                || (top <= start && bottom >= start + viewport) =>
            {
                start
            }
            _ if (top - start).abs() <= (bottom - viewport - start).abs() => top,
            _ => bottom - viewport,
        };
        let scale = geometry.map_or(1., |geometry| geometry.scale);
        let limit = if scroll_y.is_none() {
            let padding = gap_padding(self.vm.heap(), s)?;
            (total(self.vm.heap(), s)? + padding * 2. - viewport).max(0.)
        } else {
            geometry.unwrap().limit
        };
        if scale.abs() <= 1e-9 && (viewport <= 0. || (next - start).abs() > 0.01) {
            put(self.vm.heap_mut(), s, S::Fault, Value::int(1))?;
            return Ok(Some(target.row));
        }
        let offset = if scale.abs() <= 1e-9 {
            old_offset
        } else {
            (old_offset + (next - start) / scale).clamp(0., limit)
        };
        let next = start + (offset - old_offset) * scale;
        if let Some(property) = scroll_y {
            stage::scroll::OffsetWrite::TakeOver(property).apply(self.vm.heap_mut(), offset)?;
            self.vm.heap_mut().set_field(
                target.request,
                T::Expected as u32,
                Value::float(offset),
            )?;
        }
        put(self.vm.heap_mut(), s, S::Start, Value::float(next))?;
        put(self.vm.heap_mut(), s, S::End, Value::float(next + viewport))?;
        put(self.vm.heap_mut(), s, S::Offset, Value::float(offset))?;
        let nav = field(self.vm.heap(), target.request, T::Navigation)?;
        if nav.tag() != ValueTag::Null {
            let requested = self.vm.heap().sequence_get(nav, 0)?;
            let forward = self.vm.heap().sequence_get(nav, 1)?;
            let serial = self.vm.heap().sequence_get(nav, 2)?;
            let projected = self.vm.heap_mut().alloc_array(&[
                requested,
                forward,
                Value::int(index as i64),
                serial,
                Value::bool(false),
            ])?;
            put(self.vm.heap_mut(), s, S::Navigation, projected)?;
        }
        Ok(Some(target.row))
    }
    pub(super) fn virtual_target_feedback(
        &mut self,
        s: Value,
        event: &NodeVirtualList,
    ) -> Result<bool, AdapterError> {
        let mut changed = false;
        let mut target = get(self.vm.heap(), s, S::Target)?;
        if target.tag() != ValueTag::Null {
            let expected = field(self.vm.heap(), target, T::Expected)?;
            if expected.tag() != ValueTag::Null
                && stage::number(self.vm.heap(), expected)? != event.offset.y
            {
                self.virtual_target_cancel(s)?;
                target = Value::NULL;
                changed = true;
            }
        }
        let old = if target.tag() == ValueTag::Null {
            Value::NULL
        } else {
            field(self.vm.heap(), target, T::Navigation)?
        };
        if let Some(nav) = event.navigation {
            let same = int(self.vm.heap(), s, S::LastNavigation)? as u64 == nav.request;
            if !same && nav.index < count(self.vm.heap(), s)? as usize {
                put(
                    self.vm.heap_mut(),
                    s,
                    S::LastNavigation,
                    Value::int(nav.request as i64),
                )?;
                self.virtual_target_cancel(s)?;
                let e = self
                    .vm
                    .heap()
                    .sequence_get(get(self.vm.heap(), s, S::Order)?, nav.index as u32)?;
                let key = entry(self.vm.heap(), e, Entry::Key)?;
                let nav = self.vm.heap_mut().alloc_array(&[
                    Value::int(nav.index as i64),
                    Value::bool(nav.forward),
                    Value::int(nav.request as i64),
                ])?;
                let t = self.vm.heap_mut().alloc_array(&[
                    key,
                    Value::int(0),
                    Value::NULL,
                    nav,
                    Value::float(event.offset.y),
                    Value::int(-1),
                ])?;
                put(self.vm.heap_mut(), s, S::Target, t)?;
                changed = true;
            }
        } else if old.tag() != ValueTag::Null {
            self.virtual_target_cancel(s)?;
            changed = true;
        }
        Ok(changed)
    }
    pub(super) fn virtual_target_arm(&mut self, s: Value) -> Result<bool, AdapterError> {
        let Some(target) = self.resolve_virtual_target(s)? else {
            return Ok(false);
        };
        if self.virtual_geometry(s)?.is_none() {
            return Ok(false);
        }
        let revision = get(self.vm.heap(), s, S::Revision)?;
        if field(self.vm.heap(), target.request, T::Armed)?.same_bits(revision)
            || !get(self.vm.heap(), s, S::MeasuredRevision)?.same_bits(revision)
            || self.vm.heap().sequence_get(target.row, EPOCH)?.as_int()
                != Some(int(self.vm.heap(), s, S::Epoch)?)
        {
            return Ok(false);
        }
        let window = get(self.vm.heap(), s, S::Window)?;
        if !self.vm.heap_mut().derived_is_current(window, None)? {
            return Ok(false);
        }
        let start = num(self.vm.heap(), s, S::Start)?;
        let end = num(self.vm.heap(), s, S::End)?;
        let index = self
            .vm
            .heap()
            .sequence_get(target.row, INDEX)?
            .as_int()
            .unwrap() as u32;
        let top = prefix(self.vm.heap(), s, index)?;
        let bottom = top + height(self.vm.heap(), s, target.row)?;
        if end <= start {
            return Ok(false);
        }
        if bottom <= start || top >= end {
            put(self.vm.heap_mut(), s, S::Fault, Value::int(2))?;
            request_window(self.vm.heap_mut(), s)?;
            return Ok(true);
        }
        let child = entry(self.vm.heap(), target.row, Entry::Node)?;
        if child.tag() == ValueTag::Null {
            return Ok(false);
        }
        if target.result.tag() == ValueTag::Null {
            let nav = get(self.vm.heap(), s, S::Navigation)?;
            self.vm.heap_mut().set_field(nav, 4, Value::bool(true))?;
            commit_projection(self.vm.heap_mut(), s, false)?;
            let host = node(self.vm.heap(), s)?;
            self.stage.publish_virtual(self.vm.heap(), host)?;
        } else {
            self.results
                .arm_presentation(&mut self.vm, target.result, child)?;
        }
        self.vm
            .heap_mut()
            .set_field(target.request, T::Armed as u32, revision)?;
        Ok(true)
    }
}
fn gap_padding(h: &Heap, s: Value) -> Result<f64, AdapterError> {
    stage::number(
        h,
        h.dict_entry(
            h.host_fields(node(h, s)?)?,
            stage::NodeProperty::Padding.index() as u32,
        )?
        .1,
    )
}
