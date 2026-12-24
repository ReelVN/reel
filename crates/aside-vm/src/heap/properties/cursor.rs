//! Per-call property proposals use ordinary rooted arrays and a byte index.
//! These containers publish neither host values nor subscription edges.
use super::*;
mod commit;
mod index;
mod prepare;

#[cfg(test)]
#[path = "cursor/publication_tests.rs"]
mod publication_tests;

/// A private proposal retained in the calling native's continuation values.
/// Keeping this value rooted preserves its plan across GC and snapshots.
#[derive(Clone, Copy, Debug)]
pub struct PropertyBatch(Value);
impl PropertyBatch {
    /// Work admitted before creating a private per-call continuation plan.
    pub const INITIAL_WORK: u64 = 32;
    pub fn value(self) -> Value {
        self.0
    }
    pub fn from_value(value: Value) -> Self {
        Self(value)
    }
}

#[cfg(test)]
mod tests;

/// Preparation yields without changing author values. A prepared proposal must
/// admit the complete publication cost before it can commit.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum PropertyBatchProgress {
    Preparing {
        work: u64,
        required_work: u64,
    },
    Prepared {
        work: u64,
        required_commit_work: u64,
    },
    Committed {
        work: u64,
    },
}

#[derive(Clone, Copy)]
#[repr(u32)]
enum State {
    Bindings,
    Phase,
    Cursor,
    Subscriber,
    Entries,
    Index,
    Root,
    Script,
    Publication,
    Inputs,
    SourceWalk,
    SourceActive,
    Graphs,
    CommitWork,
    ValidationWork,
    Adoptions,
    Count,
}

// Snapshot slots store the raw phase. Unknown numbers remain readable until
// the driver admits an item and checks its cursor, just like other phases.
#[derive(Clone, Copy, PartialEq, Eq)]
struct Phase(u64);

impl Phase {
    const RESOLVE_SOURCES: Self = Self(0);
    const DIRECT_VALUES: Self = Self(1);
    const TARGET_VALUES: Self = Self(2);
    const SUBSCRIBERS: Self = Self(3);
    const VALIDATE: Self = Self(4);
    const PROPERTY_GRAPHS: Self = Self(5);
    const PREPARED: Self = Self(6);
    const COMMITTED: Self = Self(7);
    const MODEL_ADOPTIONS: Self = Self(8);
}

const FIELDS: u32 = 7;
const INPUT_FIELDS: u32 = 4;
const INPUT_ACCESS: u32 = 2;
const INPUT_VERSION: u32 = 3;
const HOST: u32 = 0;
// A field occupies the low 32 bits; private flags share its integer slot.
const FIELD: u32 = 1;
const VALUE: u32 = 2;
const VERSION: u32 = 3;
const REACTIVE: u32 = 4;
const REACTIVE_VERSION: u32 = 5;
const VALIDATION: u32 = 6;
const REBOUND: i64 = 1 << 32;
const WRITABLE: i64 = 1 << 33;
const EMPTY: u32 = u32::MAX;
const ITEM_WORK: u64 = 32;

struct CursorEntry {
    property: PropertyId,
    value: Value,
    writable: bool,
}

// Preparation and replay store the next grant in different places. Both
// settle the work already spent before deciding whether validation can retry.
fn validation_retry(grant: u64, result: Result<(), HeapError>) -> Result<Option<u64>, HeapError> {
    match result {
        Ok(()) => Ok(None),
        Err(HeapError::OperationLimit { requested, .. }) => {
            Ok(Some(grant.saturating_mul(2).max(requested)))
        }
        Err(error) => Err(error),
    }
}

// Resolved inputs and proposed entries share the same address prefix. The
// high bits of an entry's field word are flags, not part of its field ID.
impl ObjectRead<'_> {
    fn cursor_key(self, offset: u32) -> Result<(PropertyId, i64), HeapError> {
        let host = self.sequence_get(offset + HOST)?;
        let flags = self
            .sequence_get(offset + FIELD)?
            .as_int()
            .ok_or(HeapError::TypeMismatch)?;
        let property = PropertyId {
            host,
            field: flags as u32,
        };
        Ok((property, flags))
    }

    fn cursor_entry(self, index: u32) -> Result<CursorEntry, HeapError> {
        let offset = index * FIELDS;
        let (property, flags) = self.cursor_key(offset)?;
        Ok(CursorEntry {
            property,
            value: self.sequence_get(offset + VALUE)?,
            writable: flags & WRITABLE != 0,
        })
    }
}

impl Heap {
    fn cursor_state(&self, plan: Value, state: State) -> Result<Value, HeapError> {
        self.sequence_get(plan, state as u32)
    }
    fn cursor_number(&self, plan: Value, state: State) -> Result<u64, HeapError> {
        self.counter(self.cursor_state(plan, state)?)
    }
    fn cursor_set(&mut self, plan: Value, state: State, value: u64) -> Result<(), HeapError> {
        self.set_counter(plan, state as u32, value)
    }
    fn cursor_phase(&self, plan: Value) -> Result<Phase, HeapError> {
        self.cursor_number(plan, State::Phase).map(Phase)
    }
    fn start_property_phase(&mut self, plan: Value, phase: Phase) -> Result<(), HeapError> {
        self.cursor_set(plan, State::Phase, phase.0)?;
        self.cursor_set(plan, State::Cursor, 0)
    }
    fn cursor_entries(&self, plan: Value) -> Result<Value, HeapError> {
        self.cursor_state(plan, State::Entries)
    }

    fn cursor_len(&self, plan: Value) -> Result<u32, HeapError> {
        Ok(self.sequence_len(self.cursor_entries(plan)?)? / FIELDS)
    }

    fn cursor_records(&self, plan: Value) -> Result<ObjectRead<'_>, HeapError> {
        self.read_object(self.cursor_entries(plan)?)
    }

    pub(super) fn cursor_property_read(
        &self,
        plan: Value,
        property: PropertyId,
    ) -> Result<Value, HeapError> {
        if let Some(index) = self.cursor_leaf(plan, property)? {
            let entries = self.cursor_records(plan)?;
            let offset = index * FIELDS;
            if entries.cursor_key(offset)?.0.same(property) {
                return entries.sequence_get(offset + VALUE);
            }
        }
        self.host_property(property)
    }

    fn cursor_push(
        &mut self,
        plan: Value,
        property: PropertyId,
        value: Value,
        proposal: Proposal,
        writable: bool,
    ) -> Result<(), HeapError> {
        let previous = self.cursor_leaf(plan, property)?;
        let entries = self.cursor_entries(plan)?;
        let existing = if let Some(index) = previous {
            let records = self.read_object(entries)?;
            let offset = index * FIELDS;
            let (address, flags) = records.cursor_key(offset)?;
            address.same(property).then_some((records, offset, flags))
        } else {
            None
        };
        if existing.is_some_and(|(_, _, flags)| flags & REBOUND != 0) {
            return Ok(());
        }
        let value = proposal.resolve(self, property, value)?;
        let rebound = proposal.rebound();
        if let Some((records, offset, flags)) = existing {
            let old = records.sequence_get(offset + VALUE)?;
            if !self.same_value(old, value) {
                return Err(HeapError::PropertyConflict);
            }
            if rebound {
                self.set_field(entries, offset + FIELD, Value::int(flags | REBOUND))?;
            }
            return Ok(());
        }
        let count = self.cursor_len(plan)?;
        let version = self
            .info(self.property_fields(property.host)?)?
            .content_version;
        let reactive = self
            .object(self.key(property.host)?)?
            .reactive_subscribers();
        let reactive_version = if reactive.same_bits(Value::NULL) {
            0
        } else {
            self.info(reactive)?.content_version
        };
        for next in [
            property.host,
            Value::int(
                i64::from(property.field)
                    | if rebound { REBOUND } else { 0 }
                    | if writable { WRITABLE } else { 0 },
            ),
            value,
            self.int(version as i64)?,
            reactive,
            self.int(reactive_version as i64)?,
            Value::int(0),
        ] {
            self.array_push(entries, next)?;
        }
        self.insert_cursor_leaf(plan, property, previous, count)
    }

    fn reset_property_batch(&mut self, plan: Value) -> Result<(), HeapError> {
        let entries = self.alloc_array(&[])?;
        self.ensure_object_slot()?;
        let mut bytes = Bytes::default();
        bytes.local_index = true;
        let index = self.allocate(ObjectKind::ByteBuffer, Payload::Bytes(bytes), None, 0);
        let inputs = self.alloc_array(&[])?;
        let graphs = self.alloc_array(&[])?;
        let adoptions = self.alloc_array(&[])?;
        self.cursor_set(plan, State::Bindings, self.binding_revision)?;
        self.start_property_phase(plan, Phase::RESOLVE_SOURCES)?;
        self.cursor_set(plan, State::Subscriber, 0)?;
        self.set_field(plan, State::Entries as u32, entries)?;
        self.set_field(plan, State::Index as u32, index)?;
        self.set_field(plan, State::Inputs as u32, inputs)?;
        self.set_field(plan, State::SourceWalk as u32, Value::NULL)?;
        self.set_field(plan, State::SourceActive as u32, Value::bool(false))?;
        self.set_field(plan, State::Graphs as u32, graphs)?;
        self.set_field(plan, State::Adoptions as u32, adoptions)?;
        self.cursor_set(plan, State::CommitWork, ITEM_WORK)?;
        self.cursor_set(plan, State::ValidationWork, 64)?;
        self.cursor_set(plan, State::Root, u64::from(EMPTY))
    }

    fn property_batch_is_stale(&self, plan: Value) -> Result<bool, HeapError> {
        let index = self.cursor_state(plan, State::Index)?;
        let Payload::Bytes(bytes) = &self.read_object(index)?.object.payload else {
            return Err(HeapError::WrongKind);
        };
        Ok(!bytes.local_index
            || self.cursor_number(plan, State::Bindings)? != self.binding_revision)
    }

    fn try_restart_property_batch(
        &mut self,
        plan: Value,
        work_budget: u64,
    ) -> Result<PropertyBatchProgress, HeapError> {
        if work_budget < PropertyBatch::INITIAL_WORK {
            return Ok(PropertyBatchProgress::Preparing {
                work: 0,
                required_work: PropertyBatch::INITIAL_WORK,
            });
        }
        self.restart_property_batch(plan)
    }

    // Commit has already admitted a restart if a proof fails. Keep the work
    // spent checking proofs and charge the reset only after it succeeds.
    fn restart_property_batch(&mut self, plan: Value) -> Result<PropertyBatchProgress, HeapError> {
        self.reset_property_batch(plan)?;
        let work = self.property_work_used.get() + PropertyBatch::INITIAL_WORK;
        self.property_work_used.set(work);
        Ok(PropertyBatchProgress::Preparing {
            work,
            required_work: ITEM_WORK,
        })
    }

    /// Begin a private, per-call proposal. Retain value() in a native continuation;
    /// cancellation releases it by dropping that ordinary rooted value.
    pub fn begin_property_batch(&mut self, script: bool) -> Result<PropertyBatch, HeapError> {
        self.new_property_batch(script, false)
    }
    /// Begin a bounded authoritative service update, including read-only outputs.
    /// Concrete values may update service fields; replacement bindings retain
    /// ordinary write permissions. Root and advance this plan like a configuration.
    pub fn begin_host_publication(&mut self) -> Result<PropertyBatch, HeapError> {
        self.new_property_batch(false, true)
    }
    fn new_property_batch(
        &mut self,
        script: bool,
        publication: bool,
    ) -> Result<PropertyBatch, HeapError> {
        let plan = self.alloc_array(&[Value::NULL; State::Count as usize])?;
        self.set_field(plan, State::Script as u32, Value::bool(script))?;
        self.set_field(plan, State::Publication as u32, Value::bool(publication))?;
        self.reset_property_batch(plan)?;
        Ok(PropertyBatch(plan))
    }
    /// Prepare bounded graph items without publishing any author value or edge.
    /// Interleaved writes restart the pure plan using the original rooted inputs.
    pub fn step_property_batch(
        &mut self,
        batch: PropertyBatch,
        writes: &dyn PropertyWrites,
        work_budget: u64,
    ) -> Result<PropertyBatchProgress, HeapError> {
        self.property_work_used.set(0);
        let plan = batch.0;
        // Publication can itself change the binding revision. Stepping a
        // committed batch must still report completion.
        let mut phase = self.cursor_phase(plan)?;
        if phase == Phase::COMMITTED {
            return Ok(PropertyBatchProgress::Committed { work: 0 });
        }
        if self.property_batch_is_stale(plan)? {
            return self.try_restart_property_batch(plan, work_budget);
        }
        let mut work = 0;
        while phase != Phase::PREPARED {
            let required = self.property_batch_step_work(plan, phase)?;
            if work_budget.saturating_sub(work) < required {
                return Ok(PropertyBatchProgress::Preparing {
                    work,
                    required_work: required,
                });
            }
            self.property_index_work.set(0);
            let mut item_work = ITEM_WORK;
            let result = self.prepare_property_item(plan, phase, writes, required, &mut item_work);
            // Settle all index accesses before propagating a failed item.
            work += item_work + self.property_index_work.get();
            self.property_work_used.set(work);
            result?;
            phase = self.cursor_phase(plan)?;
        }
        Ok(PropertyBatchProgress::Prepared {
            work,
            required_commit_work: self.cursor_number(plan, State::CommitWork)?,
        })
    }

    /// Query the next step's work from the rooted plan and the current heap.
    /// Only preparation and commit need the original property assignments.
    pub fn property_batch_required_work(&self, batch: PropertyBatch) -> Result<u64, HeapError> {
        let plan = batch.0;
        if self.property_batch_is_stale(plan)? {
            return Ok(PropertyBatch::INITIAL_WORK);
        }
        match self.cursor_phase(plan)? {
            Phase::PREPARED => self.cursor_number(plan, State::CommitWork),
            Phase::COMMITTED => Ok(0),
            phase => self.property_batch_step_work(plan, phase),
        }
    }
}
