//! Joint publication keeps its proposed values private until all checks succeed.
//! A suspended host call owns its plan through a single ordinary GC root.
use super::*;
mod commit;
mod index;
mod prepare;

#[cfg(test)]
#[path = "cursor/publication_tests.rs"]
mod publication_tests;

/// A private proposal retained in the calling native's continuation values.
/// The root preserves work across GC. Restoring a snapshot restarts preparation.
#[derive(Clone, Copy, Debug)]
pub struct PropertyBatch(Value);
impl PropertyBatch {
    /// Work admitted before creating a private per-call continuation plan.
    pub const INITIAL_WORK: u64 = 32;
    /// Return the root retained by a native continuation.
    pub fn value(self) -> Value {
        self.0
    }
    /// Resume a batch from a rooted native continuation value.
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

use index::{Records, push};
use PropertyBatchProgress::*;
const ITEM_WORK: u64 = 32;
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

#[derive(Clone, Copy, PartialEq, Eq)]
enum Phase {
    Inputs,
    Resolve,
    Direct,
    Targets,
    Subscribers,
    Validate,
    Graphs,
    Adoptions,
    Prepared,
    Committed,
}

#[derive(Clone, Copy)]
struct Input {
    value: Value,
    source: PropertyId,
    // A writable flag, or a rooted stack of numeric mappings applied in reverse.
    access: Value,
    version: Option<u64>,
}

#[derive(Clone, Copy)]
struct Entry {
    value: Value,
    version: u64,
    reactive: Value,
    reactive_version: u64,
    writable: bool,
    rebound: bool,
    validation: u64,
}

#[derive(Default)]
pub(in crate::heap) struct Assignments(Records<Input>);

impl PropertyWrites for Assignments {
    fn len(&self) -> usize {
        self.0.items.len()
    }
    fn get(&self, index: usize) -> Option<(PropertyId, Value)> {
        self.0
            .items
            .get(index)
            .map(|&(target, input)| (target, input.value))
    }
}
impl Assignments {
    // Existing connections are acyclic. A loop crosses more newly assigned
    // edges than there are assignments, even through an old alias chain.
    pub(in crate::heap) fn binding(
        &self,
        heap: &Heap,
        property: PropertyId,
        changed: &mut u64,
    ) -> Result<Value, HeapError> {
        if let Some(i) = self.0.position(property) {
            let value = self.0.items[i].1.value;
            if heap.is_property_ref(value) {
                *changed += 1;
                if *changed > self.len() as u64 {
                    return Err(HeapError::BindingCycle);
                }
                return Ok(value);
            }
        }
        heap.property_binding(property)
    }
}

pub(crate) struct Batch {
    pub(in crate::heap) script: bool,
    pub(in crate::heap) publication: bool,
    revision: Option<u64>,
    phase: Phase,
    cursor: usize,
    subscriber: u32,
    subscriber_len: u32,
    retained: bool,
    changed_edges: u64,
    commit_work: u64,
    validation_work: u64,
    assignments: Assignments,
    entries: Records<Entry>,
    graphs: Vec<Value>,
    adoptions: Vec<Value>,
}
impl Batch {
    pub(in crate::heap) fn new(script: bool, publication: bool, committed: bool) -> Box<Self> {
        Box::new(Self {
            script,
            publication,
            revision: None,
            phase: if committed {
                Phase::Committed
            } else {
                Phase::Inputs
            },
            cursor: 0,
            subscriber: 0,
            subscriber_len: 0,
            retained: false,
            changed_edges: 0,
            commit_work: ITEM_WORK,
            validation_work: 64,
            assignments: Assignments::default(),
            entries: Records::default(),
            graphs: Vec::new(),
            adoptions: Vec::new(),
        })
    }
    fn reset(&mut self, revision: u64) {
        self.revision = Some(revision);
        self.start(Phase::Inputs);
        self.subscriber = 0;
        self.changed_edges = 0;
        self.commit_work = ITEM_WORK;
        self.validation_work = 64;
        self.assignments.0.clear();
        self.entries.clear();
        self.graphs.clear();
        self.adoptions.clear();
    }
    pub(in crate::heap) fn committed(&self) -> bool {
        self.phase == Phase::Committed
    }
    fn start(&mut self, phase: Phase) {
        self.phase = phase;
        self.cursor = 0;
    }
    pub(crate) fn capacity_bytes(&self) -> u64 {
        size_of::<Self>() as u64
            + self.assignments.0.capacity_bytes()
            + self.entries.capacity_bytes()
            + ((self.graphs.capacity() + self.adoptions.capacity()) * size_of::<Value>()) as u64
    }
    pub(crate) fn edge_count(&self) -> u32 {
        (self.assignments.len() * 4
            + self.entries.items.len() * 3
            + self.graphs.len()
            + self.adoptions.len()) as u32
    }
    pub(crate) fn edge(&self, cursor: u32) -> Option<Value> {
        let mut i = cursor as usize;
        if let Some(&(target, input)) = self.assignments.0.items.get(i / 4) {
            return Some([target.host, input.value, input.source.host, input.access][i % 4]);
        }
        i -= self.assignments.len() * 4;
        if let Some(&(property, entry)) = self.entries.items.get(i / 3) {
            return Some([property.host, entry.value, entry.reactive][i % 3]);
        }
        i -= self.entries.items.len() * 3;
        if let Some(&graph) = self.graphs.get(i) {
            return Some(graph);
        }
        self.adoptions.get(i - self.graphs.len()).copied()
    }
    pub(super) fn read(&self, heap: &Heap, property: PropertyId) -> Result<Value, HeapError> {
        match self.entries.position(property) {
            Some(i) => Ok(self.entries.items[i].1.value),
            None => heap.host_property(property),
        }
    }
    fn restart(&mut self, heap: &Heap, grant: u64) -> PropertyBatchProgress {
        if grant < PropertyBatch::INITIAL_WORK {
            return Preparing {
                work: 0,
                required_work: PropertyBatch::INITIAL_WORK,
            };
        }
        self.reset(heap.binding_revision);
        heap.charge_property_work(PropertyBatch::INITIAL_WORK);
        Preparing {
            work: heap.property_configuration_work(),
            required_work: ITEM_WORK,
        }
    }
}
impl Heap {
    // The native caller borrows all input arguments until completion. A
    // continuation only needs a heap object if preparation actually yields.
    fn new_batch(&mut self, script: bool, publication: bool) -> Result<Box<Batch>, HeapError> {
        let mut plan = if let Some(mut plan) = self.reusable_batch.take() {
            plan.script = script;
            plan.publication = publication;
            plan
        } else {
            self.charge_delta(0, size_of::<Batch>() as u64)?;
            Batch::new(script, publication, false)
        };
        plan.reset(self.binding_revision);
        Ok(plan)
    }
    fn retain_batch(&mut self, plan: Box<Batch>) -> Result<PropertyBatch, HeapError> {
        if let Err(error) = self.ensure_object_slot() {
            self.reusable_batch = Some(plan);
            return Err(error);
        }
        // Its capacity was already charged while preparing the proposal.
        Ok(PropertyBatch(self.allocate(
            ObjectKind::PropertyBatch,
            Payload::Batch(Some(plan)),
            None,
            0,
        )))
    }
    fn with_batch<R>(
        &mut self,
        batch: PropertyBatch,
        run: impl FnOnce(&mut Self, &mut Batch) -> Result<R, HeapError>,
    ) -> Result<R, HeapError> {
        let key = self.key(batch.0)?;
        let Payload::Batch(slot) = &mut self
            .objects
            .get_mut(key)
            .ok_or(HeapError::InvalidHandle)?
            .payload
        else {
            return Err(HeapError::WrongKind);
        };
        let mut plan = slot.take().ok_or(HeapError::WrongKind)?;
        plan.retained = true;
        let result = run(self, &mut plan);
        self.objects.get_mut(key).unwrap().payload = Payload::Batch(Some(plan));
        result
    }
    pub(super) fn property_plan(&self, batch: PropertyBatch) -> Result<&Batch, HeapError> {
        match &self.object(self.key(batch.0)?)?.payload {
            Payload::Batch(Some(plan)) => Ok(plan),
            _ => Err(HeapError::WrongKind),
        }
    }
    /// Begin a private proposal. Root its value while the proposal can resume.
    pub fn begin_property_batch(&mut self, script: bool) -> Result<PropertyBatch, HeapError> {
        let plan = self.new_batch(script, false)?;
        self.retain_batch(plan)
    }
    /// Begin an authoritative update, including read-only service outputs.
    pub fn begin_host_publication(&mut self) -> Result<PropertyBatch, HeapError> {
        let plan = self.new_batch(false, true)?;
        self.retain_batch(plan)
    }
    /// Prepare as many assignments as the grant permits without publishing.
    pub fn step_property_batch(
        &mut self,
        batch: PropertyBatch,
        writes: &dyn PropertyWrites,
        budget: u64,
    ) -> Result<PropertyBatchProgress, HeapError> {
        self.with_batch(batch, |heap, plan| plan.prepare(heap, writes, budget))
    }
    /// Recheck the plan and publish all values and bindings under one grant.
    pub fn commit_property_batch(
        &mut self,
        batch: PropertyBatch,
        budget: u64,
    ) -> Result<PropertyBatchProgress, HeapError> {
        self.with_batch(batch, |heap, plan| plan.commit(heap, budget))
    }
    /// Minimum work needed by the next preparation or publication step.
    pub fn property_batch_required_work(&self, batch: PropertyBatch) -> Result<u64, HeapError> {
        self.property_plan(batch)?.required_work(self)
    }
    /// Configure script properties. Root a returned batch and resume it with
    /// the same evaluated arguments until the whole configuration commits.
    pub fn configure_host_properties(
        &mut self,
        pending: Option<PropertyBatch>,
        writes: &dyn PropertyWrites,
        budget: u64,
    ) -> Result<(Option<PropertyBatch>, PropertyBatchProgress), HeapError> {
        if let Some(batch) = pending {
            let step =
                self.with_batch(batch, |heap, plan| plan.advance(heap, writes, budget, 0))?;
            return Ok(((!matches!(step, Committed { .. })).then_some(batch), step));
        }
        if budget < PropertyBatch::INITIAL_WORK {
            return Ok((
                None,
                Preparing {
                    work: 0,
                    required_work: PropertyBatch::INITIAL_WORK,
                },
            ));
        }
        self.property_work_used.set(PropertyBatch::INITIAL_WORK);
        let mut plan = self.new_batch(true, false)?;
        let result = plan.advance(self, writes, budget, PropertyBatch::INITIAL_WORK);
        if matches!(result, Ok(Preparing { .. } | Prepared { .. })) {
            return Ok((Some(self.retain_batch(plan)?), result?));
        }
        self.reusable_batch = Some(plan);
        Ok((None, result?))
    }
    pub(super) fn apply_host_properties(
        &mut self,
        writes: &dyn PropertyWrites,
        script: bool,
        publication: bool,
    ) -> Result<(), HeapError> {
        let mut plan = self.new_batch(script, publication)?;
        let result = loop {
            match plan.advance(self, writes, u64::MAX, 0) {
                Ok(Committed { .. }) => break Ok(()),
                Err(e) => break Err(e),
                _ => continue,
            }
        };
        self.reusable_batch = Some(plan);
        result
    }
}

impl Batch {
    fn advance(
        &mut self,
        heap: &mut Heap,
        writes: &dyn PropertyWrites,
        budget: u64,
        mut used: u64,
    ) -> Result<PropertyBatchProgress, HeapError> {
        let result = self.prepare(heap, writes, budget - used).and_then(|step| {
            if let Prepared {
                work,
                required_commit_work,
            } = step
                && budget - used - work >= required_commit_work
            {
                used += work;
                self.commit(heap, budget - used)
            } else {
                Ok(step)
            }
        });
        heap.charge_property_work(used);
        let mut progress = result?;
        match &mut progress {
            Preparing { work, .. } | Prepared { work, .. } | Committed { work } => *work += used,
        }
        Ok(progress)
    }
}
