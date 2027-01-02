//! Compile shared action descriptions once and retain their child edges.
//! Admission is iterative and checks parallel ownership before any takeover.
use super::*;
use hashbrown::HashMap;

// Model fields survive reordering, but clear() starts another generation.
// Keep that generation on the description so it also protects delayed actions.
pub(super) fn goal_field(
    heap: &mut Heap,
    target: Value,
    field: u32,
) -> Result<Value, AdapterError> {
    if heap.is_model_dict(target)? {
        return Ok(heap.alloc_property_ref(
            PropertyId {
                host: target,
                field,
            },
            true,
        )?);
    }
    Ok(Value::int(i64::from(field)))
}

pub(super) fn field_id(heap: &Heap, goal: Value) -> Result<u32, HeapError> {
    match goal.as_int() {
        Some(field) => Ok(field as u32),
        None => Ok(heap.property_ref(goal)?.0.field),
    }
}

use action::Kind;
use super::motion::Motion;

pub(super) struct Part {
    pub kind: Kind,
    pub parent: Option<(usize, usize)>,
    pub children: Vec<usize>,
    pub remaining: usize,
    pub times: Option<i64>,
    pub iteration: i64,
    pub duration: f64,
    pub motion: Option<Box<Motion>>,
    pub started: Option<f64>,
    pub active_slot: usize,
    pub event: Option<EventKey>,
}

impl Part {
    fn delay(duration: f64) -> Self {
        Self {
            kind: Kind::Delay,
            duration,
            parent: None,
            children: Vec::new(),
            remaining: 0,
            times: None,
            iteration: 0,
            motion: None,
            started: None,
            active_slot: 0,
            event: None,
        }
    }
}

struct Branch {
    index: usize,
    children: Value,
    len: usize,
}

// One rooted activity traces the immutable descriptions, including custom curves
// and binding references. Concurrent writers are rejected before any takeover,
// so a motion shared by sequential callers needs only one set of samples.
pub(super) struct Build {
    pub parts: Vec<Part>,
    pub paused: Option<f64>,
    pub skip: Option<ReadingId>,
    pub force_finish: bool,
    branches: Vec<Branch>,
    compiled: HashMap<aside_vm::RootHandle, usize>,
}

impl Build {
    pub fn new(paused: Option<f64>, skip: Option<ReadingId>, force_finish: bool) -> Self {
        Self {
            parts: Vec::new(),
            paused,
            skip,
            force_finish,
            branches: Vec::new(),
            compiled: HashMap::new(),
        }
    }

    fn check_parallel(&self, heap: &Heap, children: &[usize]) -> Result<(), AdapterError> {
        let mut writers = HashMap::new();
        let mut visited = hashbrown::HashSet::new();
        let mut pending = Vec::new();
        for (branch, &child) in children.iter().enumerate() {
            visited.clear();
            pending.push(child);
            while let Some(index) = pending.pop() {
                if !visited.insert(index) {
                    continue;
                }
                let part = &self.parts[index];
                pending.extend_from_slice(&part.children);
                if let Some(motion) = &part.motion {
                    for track in &motion.tracks {
                        let source = heap.property_source(track.property)?.0;
                        let key = (heap.handle(source.host)?, source.field);
                        if writers
                            .insert(key, branch)
                            .is_some_and(|prior| prior != branch)
                        {
                            return Err(AdapterError::Input(
                                "parallel branches write the same property",
                            ));
                        }
                    }
                }
            }
        }
        Ok(())
    }

    fn append(
        &mut self,
        heap: &Heap,
        stage: &StageBinding,
        action: Value,
    ) -> Result<usize, AdapterError> {
        let handle = heap.handle(action)?;
        if let Some(&index) = self.compiled.get(&handle) {
            let shared = &self.parts[index];
            if shared.kind != Kind::Delay {
                return Ok(index);
            }
            // Timers may overlap across branches. A silent subtree reduces to
            // one deadline per incoming edge, independent of its expansion.
            self.parts.push(Part::delay(shared.duration));
            return Ok(self.parts.len() - 1);
        }
        let index = self.parts.len();
        self.compiled.insert(handle, index);
        let kind = action::kind(heap, action)?;
        let mut part = Part::delay(action::duration(heap, action)?);
        part.kind = kind;
        if kind == Kind::Clock {
            part.duration = payload(heap, action, action::TIMES)?.as_float().unwrap();
        } else if kind.has_tracks() {
            let motion = Motion::decode(heap, stage, action, kind)?;
            if motion.tracks.is_empty() {
                part.kind = Kind::Delay;
            }
            part.motion = Some(Box::new(motion));
        } else if kind != Kind::Delay {
            if kind == Kind::Repeat {
                part.times = heap.as_int(payload(heap, action, action::TIMES)?);
            }
            let children = payload(heap, action, GOALS)?;
            let len = if part.times == Some(0) {
                0
            } else {
                heap.sequence_len(children)? as usize
            };
            if len == 0 {
                part.kind = Kind::Delay;
            } else {
                part.children = Vec::with_capacity(len);
                self.branches.push(Branch {
                    index,
                    children,
                    len,
                });
            }
        }
        self.parts.push(part);
        Ok(index)
    }

    pub fn step(
        &mut self,
        heap: &Heap,
        stage: &StageBinding,
        activity: Value,
        budget: u32,
    ) -> Result<(bool, u32), AdapterError> {
        let mut work = 0;
        while work < budget {
            if let Some(branch) = self.branches.last() {
                let index = branch.index;
                let child =
                    heap.sequence_get(branch.children, self.parts[index].children.len() as u32)?;
                let child = self.append(heap, stage, child)?;
                self.parts[index].children.push(child);
            } else if self.parts.is_empty() {
                self.append(
                    heap,
                    stage,
                    root_get(heap, activity, RootSlot::Description)?,
                )?;
            } else {
                break;
            }
            while self
                .branches
                .last()
                .is_some_and(|b| self.parts[b.index].children.len() == b.len)
            {
                let index = self.branches.pop().unwrap().index;
                let part = &self.parts[index];
                if part
                    .children
                    .iter()
                    .all(|&child| self.parts[child].kind == Kind::Delay)
                {
                    self.parts[index] = Part::delay(part.duration);
                } else if part.kind == Kind::Parallel && part.children.len() > 1 {
                    self.check_parallel(heap, &part.children)?;
                }
            }
            work += 1;
        }
        Ok((!self.parts.is_empty() && self.branches.is_empty(), work))
    }
}
