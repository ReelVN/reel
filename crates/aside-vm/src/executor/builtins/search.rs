//! Sequence searches borrow their source and share the ordinary equality walker.
use super::*;

#[derive(Clone, Copy, serde::Serialize, serde::Deserialize)]
pub(in crate::executor) struct SearchWork {
    call: BuiltinCall,
    index: u32,
    len: u32,
    version: u64,
}

impl Vm {
    pub(super) fn start_search(
        &mut self,
        s: &mut ScriptFrame,
        call: BuiltinCall,
    ) -> Result<(), VmError> {
        let receiver = self.value(s.env, 1)?;
        let info = self.heap.info(receiver)?;
        s.pending = Some(Pending::Search(SearchWork {
            call,
            index: 0,
            len: info.len,
            version: info.content_version,
        }));
        Ok(())
    }

    pub(in crate::executor) fn search_step(
        &mut self,
        s: &mut ScriptFrame,
        mut work: SearchWork,
        meter: &mut Meter,
    ) -> Result<bool, VmError> {
        if !meter.take(0, 4, 0) {
            return Ok(false);
        }
        let receiver = self.value(s.env, 1)?;
        if self.heap.info(receiver)?.content_version != work.version {
            self.active.clear_comparison();
            self.builtin_finish(s, work.call, Err(FaultKind::ConcurrentModification))?;
            return Ok(true);
        }
        let contains = matches!(work.call.method, Builtin::Contains);
        if work.index == work.len {
            let result = if contains {
                Value::bool(false)
            } else {
                Value::NULL
            };
            self.builtin_finish(s, work.call, Ok(result))?;
            return Ok(true);
        }
        if self.active.equality_roots.is_empty() {
            let candidate = self.heap.sequence_get(receiver, work.index)?;
            let value = self.builtin_argument(s, work.call, 0)?;
            self.active.push_comparison(candidate, value, 0);
        }
        if let Some(result) = self.compare_next(meter)? {
            match result {
                Ok(false) => work.index += 1,
                other => {
                    let result = other.map(|_| {
                        if contains {
                            Value::bool(true)
                        } else {
                            Value::int(i64::from(work.index))
                        }
                    });
                    self.builtin_finish(s, work.call, result)?;
                    return Ok(true);
                }
            }
        }
        s.pending = Some(Pending::Search(work));
        Ok(true)
    }
}
